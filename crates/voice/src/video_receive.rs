// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/video_receive.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: decoding uses Media Foundation (DXVA hardware, else its software
// decoder) on Windows with OpenH264 as H.264's fallback, straight to bounded RGBA
// pictures published for the UI (no I420 sink, no diagnostics); a decoder is replaced only
// when it fails, never because of queueing; a backlog is decoded without being shown;
// keyframe requests are at least a second apart per source; statistics for the app. What
// comes through the retransmission stream is told apart from the video itself. RTP
// reassembly, keyframe gating and decoder lifetimes follow Serein.
//! Incoming Go Live video: bounded RTP reassembly per remote SSRC and decoding on a
//! dedicated thread. Frames stay bounded (4K) and no video is ever written to disk.
//! Discord's video signaling is unofficial; live interoperability is unverified.
use crate::{
    PixelLayout,
    stats::{Counters, Engine},
    video_rgba::{Chroma, Planes},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

/// Users whose decoder hit undecodable data; the transport turns these into keyframe requests.
pub(crate) type Lost = Arc<Mutex<Vec<u64>>>;

/// Largest reassembled (still DAVE-encrypted) access unit accepted from one remote sender.
pub(crate) const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024 + 64 * 1024;
/// Remote video senders tracked per transport; Discord forwards at most a few at once.
pub(crate) const MAX_SOURCES: usize = 16;
/// Decoders kept alive at once; each holds reference pictures for one remote user.
const MAX_DECODERS: usize = 4;
const QUEUE_BYTES: usize = 16 * 1024 * 1024;
/// Pictures handed to the decoder at once, when there is somewhere else to wait.
const EASY_QUEUE: usize = 8;
const START_CODE: [u8; 4] = [0, 0, 0, 1];
/// A prediction that waited this long for the decoder is skipped, and the rest until a
/// keyframe: the decoder cannot keep up. Shorter backlogs are decoded but not shown.
const FAR_BEHIND: Duration = Duration::from_millis(300);
/// Pictures that may wait for the decoder: more than the fastest stream (360 fps) sends in
/// `FAR_BEHIND`, which is what bounds how old they get. Opening a decoder takes a few tens of
/// milliseconds, and a picture that doesn't fit costs everything up to the next keyframe.
const DECODER_QUEUE: usize = 128;
/// While catching up on a backlog, still show a picture at least this often.
const MAX_UNSHOWN: Duration = Duration::from_millis(100);
/// Keyframe requests (PLI) per source are at least this far apart. Each one costs the
/// sender a large IDR and every viewer a quality dip, so recovery must not spam them.
const PLI_INTERVAL: Duration = Duration::from_secs(1);
/// After this many unanswered ones they get rarer: nobody may be sending at all.
const PLI_EAGER: u32 = 5;
/// A missing packet that froze the video this long is unlikely to come any more: a
/// keyframe is asked for as well, and whichever comes first is used.
const FROZEN: Duration = Duration::from_millis(500);
/// The time until a repair can arrive, before it was ever measured (WebRTC's guess).
const ROUND_TRIP: Duration = Duration::from_millis(100);
/// Widest picture handed to the application: 1440p is shown 1:1, 4K is downscaled.
pub(crate) const MAX_OUTPUT_WIDTH: usize = 2560;
/// Live reception accepts UHD or portrait/ultrawide pictures within the same pixel budget.
const MAX_LIVE_DIMENSION: usize = 3840;
const MAX_LIVE_PIXELS: usize = 3840 * 2160;

#[path = "video_reorder.rs"]
mod reorder;

use crate::video_codec::Codec;
#[cfg(test)]
use crate::video_codec::is_keyframe;

/// Where decoded pictures go: the newest one, shared with the application.
pub(crate) struct Output {
    pub latest: Mutex<Option<crate::VideoFrame>>,
    pub wake: Box<dyn Fn() + Send + Sync>,
    /// The stream's statistics (watching: decoder and receiver; streaming: encoder and
    /// sender), read through `WatchHandle::stats` / `StreamHandle::stats`.
    pub stats: Arc<Counters>,
}
impl Output {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            latest: Mutex::new(None),
            wake: Box::new(wake),
            stats: Arc::default(),
        })
    }
    pub fn latest(&self) -> Option<crate::VideoFrame> {
        self.latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
pub(crate) type VideoSink = Arc<Output>;

pub(crate) struct DecoderQueue {
    send: SyncSender<Decode>,
    #[cfg(test)]
    worker: Option<(std::thread::JoinHandle<()>, Receiver<()>)>,
    bytes: Arc<tokio::sync::Semaphore>,
    /// Frames queued and not yet taken by the decoder thread.
    pending: Arc<AtomicUsize>,
    // One cancellable lifetime per user; queued frames keep the old lifetime on restart.
    // This table has at most MAX_SOURCES entries. Old tokens survive only in the
    // bounded frame queue/worker, never an accumulating tombstone list.
    active: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    /// Decoded pictures and decode timing, read by the transport.
    pub counters: Arc<DecoderCounters>,
}

impl DecoderQueue {
    /// Whether the next picture would be decoded soon.
    pub fn has_room(&self) -> bool {
        self.pending.load(Ordering::Acquire) < EASY_QUEUE && self.bytes.available_permits() >= MAX_FRAME_BYTES
    }
}

#[cfg(test)]
impl Drop for DecoderQueue {
    fn drop(&mut self) {
        let Some((worker, completed)) = self.worker.take() else {
            return;
        };
        // Close the queue before waiting: the native decoder is owned by this worker.
        drop(std::mem::replace(&mut self.send, sync_channel(0).0));
        assert!(
            !matches!(
                completed.recv_timeout(Duration::from_secs(5)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ),
            "Video decoder did not terminate after its queue closed"
        );
        worker.join().expect("Video decoder worker panicked");
    }
}

#[derive(Default)]
pub(crate) struct DecoderCounters {
    pub pictures: AtomicU64,
    pub errors: AtomicU64,
    pub stale: AtomicU64,
    pub decode_us: AtomicU64,
}

/// A cleartext picture handed to the decoder thread: an Annex-B access unit, or for AV1 a
/// temporal unit whose OBUs all have their size.
pub(crate) struct Encoded {
    pub user: u64,
    pub codec: Codec,
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// Quarter turns clockwise to show the picture upright.
    pub rotation: u8,
}

enum Decode {
    Frame(
        Encoded,
        tokio::sync::OwnedSemaphorePermit,
        Instant,
        Arc<AtomicBool>,
    ),
    Wake,
    #[cfg(test)]
    Barrier(SyncSender<()>),
}

/// True when the cleartext Annex-B access unit carries both an SPS and a PPS, so a freshly
/// created decoder can start from it.
#[cfg(test)]
pub(crate) fn has_parameter_sets(frame: &[u8]) -> bool {
    crate::video_codec::has_parameter_sets(frame)
}

/// Reassembles RTP payloads of one SSRC into encrypted pictures: Annex-B access units for
/// H.264 (single NAL, STAP-A, FU-A) and H.265 (single NAL, AP, FU), OBUs for AV1.
#[derive(Default)]
pub(crate) struct Assembler {
    codec: Codec,
    obus: crate::video_av1::Fragments,
    timestamp: u32,
    next_sequence: Option<u16>,
    frame: Vec<u8>,
    fragmenting: bool,
    broken: bool,
    started: bool,
    // Preserve loss across frame resets until Receivers schedules recovery.
    lost: bool,
}
impl Assembler {
    /// Start over after a loss, in `codec`.
    fn after_loss(codec: Codec) -> Self {
        Self { codec, lost: true, ..Self::default() }
    }
    fn push(
        &mut self,
        sequence: u16,
        timestamp: u32,
        marker: bool,
        payload: &[u8],
    ) -> Option<Vec<u8>> {
        // Empty RTP payloads are padding/keepalives, not pictures. They
        // consume a sequence number but have no picture timestamp or marker semantics.
        if payload.is_empty() {
            if self
                .next_sequence
                .is_some_and(|expected| expected != sequence)
            {
                self.broken = true;
                self.lost = true;
            }
            self.next_sequence = Some(sequence.wrapping_add(1));
            return None;
        }
        if self.started && timestamp != self.timestamp {
            // A new picture started before the previous marker arrived: drop the partial one.
            self.lost = true;
            self.reset_frame();
            self.timestamp = timestamp;
        }
        if !self.started {
            self.started = true;
            self.timestamp = timestamp;
        }
        if self
            .next_sequence
            .is_some_and(|expected| expected != sequence)
        {
            self.broken = true;
        }
        self.next_sequence = Some(sequence.wrapping_add(1));
        let appended = match self.codec {
            _ if self.broken => Ok(()),
            Codec::H264 => self.append(payload),
            Codec::H265 => self.append_h265(payload),
            Codec::Av1 => self.obus.append(payload, marker, &mut self.frame),
        };
        if appended.is_err() {
            self.broken = true;
        }
        self.lost |= self.broken;
        if !marker {
            return None;
        }
        let complete = (!self.broken && !self.fragmenting && !self.frame.is_empty())
            .then(|| std::mem::take(&mut self.frame));
        self.lost |= complete.is_none();
        self.reset_frame();
        self.started = false;
        complete
    }
    fn reset_frame(&mut self) {
        self.frame.clear();
        if self.frame.capacity() > 256 * 1024 {
            self.frame = Vec::new();
        }
        self.fragmenting = false;
        self.broken = false;
        self.obus.clear();
    }
    /// RFC 7798: the two-byte NAL header, then a NAL, an aggregation packet (48) or a
    /// fragmentation unit (49). WebRTC never sends the optional decoding order numbers.
    fn append_h265(&mut self, payload: &[u8]) -> Result<(), ()> {
        let (&[first, second], body) = payload.split_first_chunk().ok_or(())?;
        let kind = first >> 1 & 63;
        if self.fragmenting && kind != 49 {
            return Err(());
        }
        match kind {
            0..=47 if !body.is_empty() => self.extend(&[&START_CODE, payload]),
            48 => self.aggregate(body),
            49 => {
                let (&header, body) = body.split_first().ok_or(())?;
                let start = header & 0x80 != 0;
                if start == self.fragmenting || body.is_empty() {
                    return Err(());
                }
                if start {
                    self.extend(&[&START_CODE, &[first & 0x81 | (header & 63) << 1, second], body])?;
                } else {
                    self.extend(&[body])?;
                }
                self.fragmenting = header & 0x40 == 0;
                Ok(())
            }
            _ => Err(()),
        }
    }
    /// The NALs of an aggregation packet, each after its 16-bit size.
    fn aggregate(&mut self, mut nals: &[u8]) -> Result<(), ()> {
        while !nals.is_empty() {
            let (size, rest) = nals.split_first_chunk().ok_or(())?;
            let size = usize::from(u16::from_be_bytes(*size));
            if size == 0 || size > rest.len() {
                return Err(());
            }
            let (nal, rest) = rest.split_at(size);
            self.extend(&[&START_CODE, nal])?;
            nals = rest;
        }
        Ok(())
    }
    fn extend(&mut self, parts: &[&[u8]]) -> Result<(), ()> {
        let total: usize = parts.iter().map(|part| part.len()).sum();
        if self.frame.len() + total > MAX_FRAME_BYTES {
            return Err(());
        }
        if self.frame.len() + total > self.frame.capacity()
            && self.frame.capacity().saturating_mul(2) > MAX_FRAME_BYTES
        {
            self.frame.reserve_exact(MAX_FRAME_BYTES - self.frame.len());
        }
        for part in parts {
            self.frame.extend_from_slice(part);
        }
        Ok(())
    }
    fn append(&mut self, payload: &[u8]) -> Result<(), ()> {
        let Some(&indicator) = payload.first() else {
            return Err(());
        };
        match indicator & 0x1f {
            1..=23 => {
                if self.fragmenting {
                    return Err(());
                }
                self.extend(&[&START_CODE, payload])
            }
            24 => {
                if self.fragmenting {
                    return Err(());
                }
                self.aggregate(&payload[1..])
            }
            28 => {
                if payload.len() < 2 {
                    return Err(());
                }
                let header = payload[1];
                let start = header & 0x80 != 0;
                let end = header & 0x40 != 0;
                if start == self.fragmenting {
                    return Err(());
                }
                if start {
                    let nal_header = (indicator & 0xe0) | (header & 0x1f);
                    self.extend(&[&START_CODE, &[nal_header], &payload[2..]])?;
                } else {
                    self.extend(&[&payload[2..]])?;
                }
                self.fragmenting = !end;
                Ok(())
            }
            _ => Err(()),
        }
    }
}

/// Remote video SSRC ownership and per-source reassembly for one media transport.
#[derive(Default)]
struct Source {
    assembler: Assembler,
    window: reorder::Window,
    /// When video last came for it. Duplicates and repairs don't count: they must not
    /// steal another layer's recovery.
    active: Option<Instant>,
    last_pli: Option<Instant>,
    /// Keyframe requests since then.
    asked: u32,
    /// Quarter turns clockwise to show the picture upright, as last announced.
    rotation: u8,
}

pub(crate) struct Receivers {
    sources: Vec<(u32, u64, Source)>,
    rtx: Vec<(u32, u32)>,
    /// Users whose decoder lost a reference picture; only a keyframe restarts their video.
    awaiting_keyframe: Vec<u64>,
    /// Users asked for a fresh keyframe while their reference chain is still intact (video
    /// went quiet with nothing lost): their pictures keep being decoded meanwhile.
    refresh: Vec<u64>,
    /// How long a request takes to be answered; missing packets are asked for that often.
    round_trip: Duration,
    /// Depacketizer outcomes since the last `take_stats`.
    stats: ReceiveStats,
}

impl Default for Receivers {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            rtx: Vec::new(),
            awaiting_keyframe: Vec::new(),
            refresh: Vec::new(),
            round_trip: ROUND_TRIP,
            stats: ReceiveStats::default(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ReceiveStats {
    pub unknown_ssrc: u64,
    pub incomplete: u64,
    pub complete: u64,
    pub repaired: u64,
    pub padding_packets: u64,
    /// Packets given up on (their picture was incomplete).
    pub lost_packets: u64,
    /// Packets that had no place in the video: duplicates, probes, stray numbers.
    pub ignored: u64,
    /// How often the video went on somewhere else in its numbering.
    pub restarts: u64,
    /// Complete predicted pictures refused while a keyframe was owed.
    pub refused: u64,
}
/// One complete encrypted access unit, retaining its source's 90 kHz RTP clock.
pub(crate) struct Received {
    pub user: u64,
    pub codec: Codec,
    pub source: u32,
    pub timestamp: u32,
    pub rotation: u8,
    pub data: Vec<u8>,
}
impl Receivers {
    /// Bind an announced video SSRC to a user; zero clears that user's sources.
    pub fn announce(&mut self, user: u64, ssrc: u32) -> Result<(), &'static str> {
        if ssrc == 0 {
            self.remove(user);
            return Ok(());
        }
        if let Some(entry) = self.sources.iter_mut().find(|(s, _, _)| *s == ssrc) {
            if entry.1 != user {
                entry.1 = user;
                entry.2 = Source::default();
                self.rtx.retain(|(_, media)| *media != ssrc);
            }
            return Ok(());
        }
        if self.sources.len() >= MAX_SOURCES {
            return Err("Voice channel announces more video sources than supported");
        }
        self.sources.push((ssrc, user, Source::default()));
        self.require_keyframe(user);
        Ok(())
    }
    pub fn remove(&mut self, user: u64) {
        self.retain_user_sources(user, &[]);
    }
    /// Reconcile a complete stream announcement without resetting unchanged assemblers.
    pub fn retain_user_sources(&mut self, user: u64, keep: &[u32]) {
        self.sources
            .retain(|(ssrc, owner, _)| *owner != user || keep.contains(ssrc));
        self.rtx
            .retain(|(_, media)| self.sources.iter().any(|(ssrc, _, _)| ssrc == media));
        if !self.sources.iter().any(|(_, owner, _)| *owner == user) {
            self.awaiting_keyframe.retain(|u| *u != user);
            self.refresh.retain(|u| *u != user);
        }
    }
    pub fn announce_rtx(&mut self, media: u32, rtx: u32) -> Result<(), &'static str> {
        if media == 0 || rtx == 0 {
            self.rtx.retain(|(_, source)| *source != media);
            return Ok(());
        }
        if !self.sources.iter().any(|(ssrc, _, _)| *ssrc == media)
            || self.sources.iter().any(|(ssrc, _, _)| *ssrc == rtx)
            || self
                .rtx
                .iter()
                .any(|(known, source)| *known == rtx && *source != media)
        {
            return Err("Invalid video retransmission SSRC");
        }
        self.rtx.retain(|(_, source)| *source != media);
        if self.rtx.len() >= MAX_SOURCES {
            return Err("Too many video retransmission sources");
        }
        self.rtx.push((rtx, media));
        Ok(())
    }
    /// No retransmission SSRC was announced: Discord's is then the one after the video's.
    pub fn assume_rtx(&mut self, media: u32) {
        if !self.rtx.iter().any(|(_, known)| *known == media) {
            let _ = self.announce_rtx(media, media.wrapping_add(1));
        }
    }
    /// RFC 4588: RTX payload starts with the original sequence number.
    pub fn restore_rtx(&self, ssrc: u32, payload: &mut Vec<u8>) -> Option<(u32, u16)> {
        let (_, media) = self.rtx.iter().find(|(rtx, _)| *rtx == ssrc)?;
        if payload.len() < 3 {
            return None;
        }
        let sequence = u16::from_be_bytes([payload[0], payload[1]]);
        payload.drain(..2);
        Some((*media, sequence))
    }
    /// A dropped or undecodable picture invalidates every later prediction until an IDR.
    pub fn require_keyframe(&mut self, user: u64) {
        if !self.awaiting_keyframe.contains(&user) {
            self.awaiting_keyframe.push(user);
        }
    }
    /// No keyframe is owed for `user` any more: their camera isn't decoded
    /// (hidden on this screen). Shown again, the decoder asks anew.
    pub fn forget_keyframe(&mut self, user: u64) {
        self.awaiting_keyframe.retain(|u| *u != user);
        self.refresh.retain(|u| *u != user);
    }
    /// Adopt decoder-side losses so a keyframe gets requested for them too.
    pub fn absorb(&mut self, lost: &Lost) {
        if let Ok(mut lost) = lost.try_lock() {
            for user in lost.drain(..) {
                self.require_keyframe(user);
            }
        }
    }
    /// Recover the source actually receiving media, falling back to announcement order
    /// before the first packet. Announced but idle simulcast layers need no refresh.
    pub fn keyframe_requests(&self) -> impl Iterator<Item = u32> + '_ {
        let refresh = self.refresh.iter().filter(|user| !self.awaiting_keyframe.contains(user));
        self.awaiting_keyframe.iter().chain(refresh).filter_map(|user| {
            self.sources
                .iter()
                .filter(|(_, u, _)| u == user)
                .min_by_key(|(_, _, source)| std::cmp::Reverse(source.active))
                .map(|(ssrc, _, _)| *ssrc)
        })
    }
    /// Cooldowns start only when a request is issued, independently per source. Idle
    /// ticks cannot postpone a fresh loss; retries remain capped at one per second, and
    /// at one in eight seconds once nothing seems to be sent at all.
    pub fn take_keyframe_requests(&mut self, now: Instant) -> Vec<u32> {
        let pending: Vec<_> = self.keyframe_requests().collect();
        // A refresh is asked for once; the stall watch asks again while video stays quiet.
        self.refresh.clear();
        pending
            .into_iter()
            .filter(|ssrc| {
                let Some((_, _, source)) =
                    self.sources.iter_mut().find(|(known, _, _)| known == ssrc)
                else {
                    return false;
                };
                let interval = PLI_INTERVAL * (1 << source.asked.saturating_sub(PLI_EAGER).min(3));
                if source
                    .last_pli
                    .is_some_and(|at| now.saturating_duration_since(at) < interval)
                {
                    return false;
                }
                source.last_pli = Some(now);
                source.asked += 1;
                true
            })
            .collect()
    }
    /// Whether any sender still owes this receiver a keyframe.
    #[cfg(test)]
    pub fn awaiting(&self) -> bool {
        !self.awaiting_keyframe.is_empty()
    }
    /// Whether any video source has been announced for this connection.
    pub fn has_sources(&self) -> bool {
        !self.sources.is_empty()
    }
    pub fn media_sources(&self) -> impl Iterator<Item = u32> + '_ {
        self.sources.iter().map(|(ssrc, _, _)| *ssrc)
    }
    /// The video SSRCs announced for `user`.
    pub fn sources_of(&self, user: u64) -> impl Iterator<Item = u32> + '_ {
        self.sources.iter().filter(move |(_, u, _)| *u == user).map(|(ssrc, _, _)| *ssrc)
    }
    /// Everyone with an announced video source.
    pub fn users(&self) -> Vec<u64> {
        let mut users: Vec<u64> = self.sources.iter().map(|(_, user, _)| *user).collect();
        users.dedup();
        users
    }
    pub fn has_source(&self, ssrc: u32) -> bool {
        self.sources.iter().any(|(known, _, _)| *known == ssrc)
    }
    pub fn owner(&self, ssrc: u32) -> Option<u64> {
        self.sources
            .iter()
            .find(|(known, _, _)| *known == ssrc)
            .map(|(_, user, _)| *user)
    }
    /// Every announced sender owes a keyframe and later predictions are refused until
    /// it comes: what was queued for decoding was thrown away.
    pub fn require_all_keyframes(&mut self) {
        for index in 0..self.sources.len() {
            self.require_keyframe(self.sources[index].1);
        }
    }
    /// Ask every announced sender for a keyframe without refusing the pictures that keep
    /// arriving. Used when video stops without the depacketizer seeing loss, which no
    /// per-picture signal would ever reveal. Refusing them here (as RustCord did until
    /// 0.4.50) re-armed the wait while a requested keyframe sat in playout, so every
    /// picture after it was dropped and video ran at one keyframe a second.
    pub fn request_refresh_all(&mut self) {
        for index in 0..self.sources.len() {
            let user = self.sources[index].1;
            if !self.refresh.contains(&user) {
                self.refresh.push(user);
            }
        }
    }
    /// Drains the depacketizer counters.
    pub fn take_stats(&mut self) -> ReceiveStats {
        std::mem::take(&mut self.stats)
    }
    /// Whether a decoded access unit may be decoded: keyframes always, predictions only
    /// while the reference chain is intact.
    pub fn accept(&mut self, user: u64, keyframe: bool) -> bool {
        if keyframe {
            self.awaiting_keyframe.retain(|u| *u != user);
            self.refresh.retain(|u| *u != user);
            return true;
        }
        let refused = self.awaiting_keyframe.contains(&user);
        self.stats.refused += u64::from(refused);
        !refused
    }
    /// Queue RTP and return the first ready access unit. Call `pop` afterwards: filling
    /// one hole can release several pictures, including later RTP timestamps.
    #[cfg(test)]
    pub fn push(
        &mut self,
        ssrc: u32,
        sequence: u16,
        timestamp: u32,
        marker: bool,
        payload: &[u8],
    ) -> Option<(u64, Vec<u8>)> {
        self.push_timed(ssrc, sequence, timestamp, marker, payload)
            .map(|frame| (frame.user, frame.data))
    }
    #[cfg(test)]
    pub fn push_timed(
        &mut self,
        ssrc: u32,
        sequence: u16,
        timestamp: u32,
        marker: bool,
        payload: &[u8],
    ) -> Option<Received> {
        self.receive(crate::crypto::Rtp::video(ssrc, sequence, timestamp, marker, payload))
    }
    pub fn receive(&mut self, rtp: crate::crypto::Rtp) -> Option<Received> {
        let Some((_, _, source)) = self.sources.iter_mut().find(|(s, _, _)| *s == rtp.ssrc) else {
            self.stats.unknown_ssrc += 1;
            return None;
        };
        let now = Instant::now();
        let picture = !rtp.payload.is_empty();
        self.stats.padding_packets += u64::from(!picture);
        let recovered = rtp.recovered;
        let packet_codec = Codec::of_payload(rtp.payload_type).map_or(source.assembler.codec, |(codec, _)| codec);
        let packet = reorder::Packet {
            codec: packet_codec,
            sequence: rtp.sequence,
            timestamp: rtp.timestamp,
            marker: rtp.marker,
            rotation: rtp.rotation,
            payload: rtp.payload,
        };
        let taken = source.window.push(packet, recovered, now);
        match taken {
            reorder::Taken::Queued => {}
            reorder::Taken::Ignored => self.stats.ignored += 1,
            reorder::Taken::Restarted => {
                self.stats.restarts += 1;
                source.assembler = Assembler::after_loss(packet_codec);
            }
        }
        // Padding keeps no source active: it says nothing about its pictures.
        if taken != reorder::Taken::Ignored && !recovered && picture {
            source.active = Some(now);
            source.asked = 0;
        }
        self.pop_timed_at(now)
    }
    /// Also called on transport ticks so a missing packet cannot hold video forever.
    #[cfg(test)]
    pub fn pop(&mut self) -> Option<(u64, Vec<u8>)> {
        self.pop_at(Instant::now())
    }
    #[cfg(test)]
    fn pop_at(&mut self, now: Instant) -> Option<(u64, Vec<u8>)> {
        self.pop_timed_at(now).map(|frame| (frame.user, frame.data))
    }
    pub fn pop_timed(&mut self) -> Option<Received> {
        self.pop_timed_at(Instant::now())
    }
    fn pop_timed_at(&mut self, now: Instant) -> Option<Received> {
        for index in 0..self.sources.len() {
            let (ssrc, user, source) = &mut self.sources[index];
            let ssrc = *ssrc;
            let user = *user;
            let mut frame = None;
            loop {
                let (packet, expired) = source.window.pop(now);
                if expired {
                    source.assembler = Assembler::after_loss(source.assembler.codec);
                }
                let Some(packet) = packet else {
                    break;
                };
                // A sender changes codec at a keyframe, with its numbers going on.
                if packet.codec != source.assembler.codec && !packet.payload.is_empty() {
                    source.assembler = Assembler::after_loss(packet.codec);
                }
                // Senders repeat it on keyframes and changes only: it holds until the next.
                source.rotation = packet.rotation.unwrap_or(source.rotation);
                frame = source.assembler.push(
                    packet.sequence,
                    packet.timestamp,
                    packet.marker,
                    &packet.payload,
                );
                if frame.is_some() {
                    break;
                }
            }
            let lost = std::mem::take(&mut source.assembler.lost);
            let timestamp = source.assembler.timestamp;
            let codec = source.assembler.codec;
            let rotation = source.rotation;
            let frozen = source.window.held_back(now) >= FROZEN;
            self.stats.repaired += std::mem::take(&mut source.window.repaired);
            self.stats.lost_packets += std::mem::take(&mut source.window.expired_packets);
            self.stats.incomplete += u64::from(lost);
            self.stats.complete += u64::from(frame.is_some());
            if lost {
                self.require_keyframe(user);
            }
            if frozen && !self.refresh.contains(&user) {
                self.refresh.push(user);
            }
            if let Some(frame) = frame {
                return Some(Received {
                    user,
                    codec,
                    source: ssrc,
                    timestamp,
                    rotation,
                    data: frame,
                });
            }
        }
        None
    }
    /// How long the media server takes to answer, as last measured.
    pub fn set_round_trip(&mut self, round_trip: Duration) {
        self.round_trip = round_trip.clamp(Duration::from_millis(20), Duration::from_millis(500));
    }
    /// Requests for missing packets. Source removal drops all pending packets and feedback;
    /// source ownership changes cannot inherit another user's holes.
    pub fn nacks(&mut self, sender: u32, now: Instant) -> Vec<([u8; 8], Vec<u8>)> {
        // The media server's timers and RustCord's own add to the round trip.
        let retry = self.round_trip + Duration::from_millis(20);
        self.sources
            .iter_mut()
            .filter_map(|(ssrc, _, source)| source.window.nack(sender, *ssrc, retry, now))
            .collect()
    }
    /// Whether part of a picture is waiting for the rest of it.
    pub fn unfinished(&self) -> bool {
        self.sources
            .iter()
            .any(|(_, _, source)| !source.assembler.frame.is_empty() || !source.window.held_back(Instant::now()).is_zero())
    }
    /// Whether a picture is coming in with nothing missing from it so far.
    pub fn arriving(&self) -> bool {
        self.sources.iter().any(|(_, _, source)| {
            let picture = &source.assembler;
            !picture.frame.is_empty() && !picture.broken && source.window.held_back(Instant::now()).is_zero()
        })
    }
    /// Start over with every source, as closing and opening the stream again would. Nothing
    /// known needs this; it ends a freeze whose cause isn't known.
    pub fn start_over(&mut self) {
        for (_, _, source) in &mut self.sources {
            *source = Source {
                rotation: source.rotation,
                ..Source::default()
            };
        }
        self.require_all_keyframes();
    }
}

/// Decoder thread: cleartext access units in, bounded RGBA frames out through `sink`.
/// Dropping the returned queue ends the thread and releases every decoder.
pub(crate) fn spawn_decoder(sink: VideoSink) -> Result<(DecoderQueue, Lost), &'static str> {
    // Room for the pictures that waited for a late packet. (A decoder that can't keep up
    // skips to a fresh keyframe instead, see `FAR_BEHIND`.)
    let (send, receive) = sync_channel(DECODER_QUEUE);
    let lost: Lost = Arc::new(Mutex::new(Vec::new()));
    let report = lost.clone();
    let counters = Arc::new(DecoderCounters::default());
    let thread_counters = counters.clone();
    let pending = Arc::new(AtomicUsize::new(0));
    let thread_pending = pending.clone();
    #[cfg(test)]
    let (completed, completion) = sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("obsidian-video-decode".into())
        .spawn(move || {
            decode_loop(receive, &sink, &report, &thread_counters, &thread_pending);
            // Signal only after every decoder has been released.
            #[cfg(test)]
            let _ = completed.send(());
        })
        .map_err(|_| "Could not start the video decoder thread")?;
    #[cfg(not(test))]
    drop(worker);
    Ok((
        DecoderQueue {
            send,
            #[cfg(test)]
            worker: Some((worker, completion)),
            bytes: Arc::new(tokio::sync::Semaphore::new(QUEUE_BYTES)),
            pending,
            active: Mutex::new(HashMap::new()),
            counters,
        },
        lost,
    ))
}

/// RFC 4585 Picture Loss Indication asking the media server for a fresh keyframe.
pub(crate) fn pli(sender: u32, media: u32) -> ([u8; 8], [u8; 4]) {
    let mut header = [0x81, 206, 0, 2, 0, 0, 0, 0];
    header[4..].copy_from_slice(&sender.to_be_bytes());
    (header, media.to_be_bytes())
}

/// Queue a frame without blocking the transport. `Ok(false)` means the queue was full and
/// the frame dropped, so the caller must wait for the next keyframe.
pub(crate) fn offer(sender: &DecoderQueue, frame: Encoded) -> Result<bool, &'static str> {
    if frame.data.len() > MAX_FRAME_BYTES || frame.data.capacity() > QUEUE_BYTES {
        return Ok(false);
    }
    let Ok(permit) = sender
        .bytes
        .clone()
        .try_acquire_many_owned(frame.data.capacity() as u32)
    else {
        return Ok(false);
    };
    let active = {
        let mut users = sender
            .active
            .lock()
            .map_err(|_| "Video decoder state unavailable")?;
        if !users.contains_key(&frame.user) && users.len() >= MAX_SOURCES {
            return Ok(false);
        }
        users
            .entry(frame.user)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)))
            .clone()
    };
    // Counted before sending, so the decoder thread never sees the count go negative.
    sender.pending.fetch_add(1, Ordering::AcqRel);
    let result = sender
        .send
        .try_send(Decode::Frame(frame, permit, Instant::now(), active));
    if result.is_err() {
        sender.pending.fetch_sub(1, Ordering::AcqRel);
    }
    match result {
        Ok(()) => Ok(true),
        Err(TrySendError::Full(_)) => Ok(false),
        Err(TrySendError::Disconnected(_)) => Err("Video decoder stopped"),
    }
}

/// Release one participant's decoder without blocking the media transport.
pub(crate) fn remove(sender: &DecoderQueue, user: u64) {
    if let Ok(mut users) = sender.active.lock()
        && let Some(active) = users.remove(&user)
    {
        active.store(false, Ordering::Release);
    }
    // A full queue already wakes the worker; cancellation lives outside that queue.
    let _ = sender.send.try_send(Decode::Wake);
}

/// Drop decoders whose final SSRC disappeared, including SSRCs reassigned to another user.
pub(crate) fn retain_sources(sender: &DecoderQueue, receivers: &Receivers) {
    let mut cancelled = false;
    if let Ok(mut users) = sender.active.lock() {
        users.retain(|user, active| {
            let retained = receivers.sources.iter().any(|(_, owner, _)| owner == user);
            if !retained {
                active.store(false, Ordering::Release);
                cancelled = true;
            }
            retained
        });
    }
    if cancelled {
        let _ = sender.send.try_send(Decode::Wake);
    }
}

/// Skip a user's predictions until a keyframe and report the loss so a PLI gets sent.
fn mark_broken(user: u64, broken: &mut Vec<u64>, lost: &Lost) {
    if !broken.contains(&user) && broken.len() < MAX_SOURCES {
        broken.push(user);
    }
    if let Ok(mut lost) = lost.lock()
        && !lost.contains(&user)
        && lost.len() < MAX_SOURCES
    {
        lost.push(user);
    }
}

/// A slowly decaying maximum of the decode time; only the decoder thread writes it.
fn record_decode_time(counters: &DecoderCounters, elapsed: Duration) {
    let value = elapsed.as_micros().min(100_000) as u64;
    let old = counters.decode_us.load(Ordering::Relaxed);
    counters
        .decode_us
        .store(value.max(old.saturating_mul(99) / 100), Ordering::Relaxed);
}

fn bounded(width: usize, height: usize) -> bool {
    width > 0
        && height > 0
        && width <= MAX_LIVE_DIMENSION
        && height <= MAX_LIVE_DIMENSION
        && width * height <= MAX_LIVE_PIXELS
}

/// The size a decoded picture is published at: unchanged up to `MAX_OUTPUT_WIDTH`, wider
/// pictures scaled to that width with the aspect ratio kept.
pub(crate) fn output_size(width: usize, height: usize) -> (usize, usize) {
    if width <= MAX_OUTPUT_WIDTH {
        return (width, height);
    }
    let scaled = (height * MAX_OUTPUT_WIDTH + width / 2) / width;
    (MAX_OUTPUT_WIDTH, scaled.max(1))
}

/// Publishes pictures into the shared slot, reusing the previous picture's allocation once
/// the application has let go of it.
pub(crate) struct Publisher {
    sink: VideoSink,
    spare: Option<Arc<Vec<u8>>>,
    seq: u64,
}
impl Publisher {
    pub fn new(sink: VideoSink) -> Self {
        Self {
            sink,
            spare: None,
            seq: 0,
        }
    }
    /// Fill a `width`x`height` RGBA picture and make it the latest one.
    pub fn publish(
        &mut self,
        width: usize,
        height: usize,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<(), &'static str> {
        self.publish_as(PixelLayout::Rgba, width, height, fill)
    }
    fn publish_as(
        &mut self,
        layout: PixelLayout,
        width: usize,
        height: usize,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<(), &'static str> {
        let length = width
            .checked_mul(height)
            .and_then(|pixels| match layout {
                PixelLayout::Rgba => pixels.checked_mul(4),
                PixelLayout::Nv12 => pixels.checked_add(pixels / 2),
            })
            .ok_or("Invalid video picture size")?;
        // Keep the allocation unless a much smaller picture would pin a 4K buffer.
        let reusable = self
            .spare
            .as_mut()
            .and_then(Arc::get_mut)
            .is_some_and(|buffer| buffer.capacity() <= length.saturating_mul(2));
        let mut pixels = match self.spare.take() {
            Some(spare) if reusable => spare,
            _ => Arc::new(Vec::with_capacity(length)),
        };
        let buffer = Arc::get_mut(&mut pixels).ok_or("Video picture buffer is shared")?;
        buffer.resize(length, 0);
        fill(buffer);
        self.seq += 1;
        let frame = crate::VideoFrame {
            width: u32::try_from(width).map_err(|_| "Invalid video picture size")?,
            height: u32::try_from(height).map_err(|_| "Invalid video picture size")?,
            layout,
            bytes: pixels,
            seq: self.seq,
        };
        let previous = self
            .sink
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(frame);
        self.spare = previous.map(|frame| frame.bytes);
        (self.sink.wake)();
        Ok(())
    }
}

/// Makes the pictures of a decoder the latest ones: upright and at most
/// [`MAX_OUTPUT_WIDTH`] wide.
pub(crate) struct Presenter {
    publisher: Publisher,
    columns: Vec<usize>,
    /// The picture before it is turned; unused while cameras are upright.
    upright: Vec<u8>,
}
impl Presenter {
    pub fn new(sink: VideoSink) -> Self {
        Self {
            publisher: Publisher::new(sink),
            columns: Vec::new(),
            upright: Vec::new(),
        }
    }
    /// `rotation` in quarter turns. With `nv12`, a picture that needs neither turning nor
    /// scaling stays the way it was decoded.
    pub fn show(&mut self, planes: &Planes<'_>, rotation: u8, nv12: bool) -> Result<(), &'static str> {
        // Sideways pictures are bounded by their width as shown.
        let sideways = rotation % 2 == 1;
        let (width, height) = if sideways {
            let (shown_width, shown_height) = output_size(planes.height, planes.width);
            (shown_height, shown_width)
        } else {
            output_size(planes.width, planes.height)
        };
        let mut converted = Ok(());
        if nv12 && rotation == 0 && (width, height) == (planes.width, planes.height) && width % 2 == 0 && height % 2 == 0 {
            self.publisher.publish_as(PixelLayout::Nv12, width, height, |out| {
                converted = crate::video_rgba::to_nv12(planes, out);
            })?;
            return converted;
        }
        let (columns, upright) = (&mut self.columns, &mut self.upright);
        let (shown_width, shown_height) = if sideways { (height, width) } else { (width, height) };
        self.publisher.publish(shown_width, shown_height, |out| {
            if rotation == 0 {
                converted = crate::video_rgba::to_rgba(planes, width, height, columns, out);
                return;
            }
            upright.resize(out.len(), 0);
            converted = crate::video_rgba::to_rgba(planes, width, height, columns, upright);
            crate::video_rgba::rotate(upright, width, height, rotation, out);
        })?;
        converted
    }
}

/// Decoder preference for one sender, lowered when a decoder fails on intact data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier {
    /// Media Foundation with DXVA (Windows; software inside the same transform when the GPU
    /// path is unavailable).
    Hardware,
    /// Media Foundation without a GPU device (Windows).
    MediaFoundation,
    OpenH264,
}
impl Tier {
    /// Where a new decoder starts: on the GPU unless Video Hardware Acceleration is off.
    fn first() -> Self {
        if !cfg!(target_os = "windows") {
            Self::OpenH264
        } else if crate::settings::video_hardware_acceleration() {
            Self::Hardware
        } else {
            Self::MediaFoundation
        }
    }
    fn next(self, codec: Codec) -> Option<Self> {
        match self {
            Self::Hardware => Some(Self::MediaFoundation),
            Self::MediaFoundation if codec == Codec::H264 => Some(Self::OpenH264),
            Self::MediaFoundation | Self::OpenH264 => None,
        }
    }
}

/// One sender's decoder.
enum Backend {
    #[cfg(target_os = "windows")]
    MediaFoundation(crate::video_decode_windows::Decoder),
    OpenH264(openh264::decoder::Decoder),
}
impl Backend {
    fn new(tier: Tier, codec: Codec) -> Result<Self, &'static str> {
        match tier {
            #[cfg(target_os = "windows")]
            Tier::Hardware | Tier::MediaFoundation => {
                crate::video_decode_windows::Decoder::new(codec, tier == Tier::Hardware)
                    .map(Self::MediaFoundation)
            }
            #[cfg(not(target_os = "windows"))]
            Tier::Hardware | Tier::MediaFoundation => Err("Media Foundation is Windows-only"),
            Tier::OpenH264 if codec != Codec::H264 => Err("OpenH264 only decodes H.264"),
            Tier::OpenH264 => openh264::decoder::Decoder::new()
                .map(Self::OpenH264)
                .map_err(|_| "OpenH264 decoder is unavailable"),
        }
    }
    fn engine(&self) -> Engine {
        match self {
            #[cfg(target_os = "windows")]
            Self::MediaFoundation(decoder) if decoder.hardware_output() => {
                Engine::MediaFoundationHardware
            }
            #[cfg(target_os = "windows")]
            Self::MediaFoundation(_) => Engine::MediaFoundation,
            Self::OpenH264(_) => Engine::OpenH264,
        }
    }
    /// Decode one access unit, handing each released picture to `deliver`.
    fn decode(
        &mut self,
        data: &[u8],
        keyframe: bool,
        deliver: &mut dyn FnMut(&Planes<'_>) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        match self {
            #[cfg(target_os = "windows")]
            Self::MediaFoundation(decoder) => decoder.decode(data, keyframe, deliver),
            Self::OpenH264(decoder) => {
                use openh264::formats::YUVSource;
                let _ = keyframe;
                match decoder.decode(&crate::video_sps::in_order(data)) {
                    Ok(Some(picture)) => {
                        let (width, height) = picture.dimensions();
                        let (y_stride, u_stride, v_stride) = picture.strides();
                        deliver(&Planes {
                            width,
                            height,
                            y: picture.y(),
                            y_stride,
                            chroma: Chroma::Planar {
                                u: picture.u(),
                                v: picture.v(),
                                u_stride,
                                v_stride,
                            },
                        })
                    }
                    Ok(None) => Ok(()),
                    Err(_) => Err("OpenH264 could not decode the picture"),
                }
            }
        }
    }
}

/// A demoted sender gets its preferred decoder back at a keyframe after this long, so a
/// transient GPU failure does not leave a 1440p stream on a slow software decoder.
const TIER_RETRY: Duration = Duration::from_secs(30);
/// A fresh decoder that took this many access units without releasing a picture is
/// treated as failed (low-latency decoding returns one picture per access unit).
const SILENT_LIMIT: u32 = 10;

struct Decoding {
    backend: Backend,
    codec: Codec,
    tier: Tier,
    /// Whether this decoder has produced a picture, i.e. it can handle the stream.
    decoded: bool,
    silent: u32,
}

/// The kind of decoder to try after `tier`; `Err` when none is left. A codec no decoder here
/// takes isn't offered for the streams watched from now on.
fn next_tier(tier: Tier, codec: Codec) -> Result<Tier, ()> {
    tier.next(codec).ok_or_else(|| {
        #[cfg(target_os = "windows")]
        crate::video_decode_windows::failed(codec);
    })
}

/// Decode `frame` with its sender's decoder, creating one if needed. A keyframe a decoder
/// fails on is retried at once: on a fresh decoder of the same kind if the old one had
/// worked, else on the next tier (DXVA, Media Foundation software, OpenH264). Failed
/// predictions are not retried; the caller waits for a keyframe. `Ok(None)`: no decoder
/// slot is free for this sender.
fn decode_frame(
    frame: &Encoded,
    decoders: &mut HashMap<u64, Decoding>,
    tiers: &mut HashMap<u64, (Tier, Instant)>,
    counters: &DecoderCounters,
    deliver: &mut dyn FnMut(&Planes<'_>) -> Result<(), &'static str>,
) -> Result<Option<Engine>, ()> {
    let user = frame.user;
    let now = Instant::now();
    if frame.keyframe
        && tiers
            .get(&user)
            .is_some_and(|(_, since)| now.saturating_duration_since(*since) >= TIER_RETRY)
    {
        tiers.remove(&user);
        if decoders
            .get(&user)
            .is_some_and(|decoding| decoding.tier != Tier::first())
        {
            decoders.remove(&user);
        }
    }
    // The stream changed codec: a new decoder, from its best kind.
    if decoders.get(&user).is_some_and(|decoding| decoding.codec != frame.codec) {
        decoders.remove(&user);
        tiers.remove(&user);
    }
    let mut retried = false;
    for _ in 0..6 {
        let tier = tiers.get(&user).map_or_else(Tier::first, |(tier, _)| *tier);
        if !decoders.contains_key(&user) {
            if decoders.len() >= MAX_DECODERS {
                return Ok(None);
            }
            match Backend::new(tier, frame.codec) {
                Ok(backend) => {
                    decoders.insert(
                        user,
                        Decoding {
                            backend,
                            codec: frame.codec,
                            tier,
                            decoded: false,
                            silent: 0,
                        },
                    );
                }
                Err(_) => {
                    tiers.insert(user, (next_tier(tier, frame.codec)?, now));
                    continue;
                }
            }
        }
        let decoding = decoders.get_mut(&user).expect("decoder inserted");
        let mut pictures = 0;
        let result = decoding
            .backend
            .decode(&frame.data, frame.keyframe, &mut |planes| {
                pictures += 1;
                deliver(planes)
            });
        if result.is_ok() {
            if pictures > 0 {
                decoding.decoded = true;
            } else if !decoding.decoded {
                decoding.silent += 1;
            }
            if decoding.decoded || decoding.silent < SILENT_LIMIT {
                return Ok(Some(decoding.backend.engine()));
            }
        }
        counters.errors.fetch_add(1, Ordering::Relaxed);
        let worked = decoders.remove(&user).is_some_and(|old| old.decoded);
        if worked && frame.keyframe && !retried {
            retried = true;
            continue;
        }
        if !worked {
            // This kind of decoder cannot handle the stream (or the GPU went away).
            tiers.insert(user, (next_tier(tier, frame.codec)?, now));
        }
        if !frame.keyframe {
            return Err(());
        }
    }
    Err(())
}

fn decode_loop(
    receive: Receiver<Decode>,
    sink: &VideoSink,
    lost: &Lost,
    counters: &DecoderCounters,
    pending: &AtomicUsize,
) {
    let stats = &sink.stats;
    // Thread-affine: Media Foundation decoders live and die on this thread.
    let mut decoders: HashMap<u64, Decoding> = HashMap::new();
    let mut tiers: HashMap<u64, (Tier, Instant)> = HashMap::new();
    let mut active: HashMap<u64, Arc<AtomicBool>> = HashMap::new();
    // After a decode error, predictions are skipped until a keyframe rebuilds the references.
    let mut broken: Vec<u64> = Vec::new();
    let mut presenter = Presenter::new(sink.clone());
    let mut shown_at: Option<Instant> = None;
    while let Ok(message) = receive.recv() {
        active.retain(|user, lifetime| {
            let retained = lifetime.load(Ordering::Acquire);
            if !retained {
                decoders.remove(user);
                tiers.remove(user);
                broken.retain(|known| known != user);
            }
            retained
        });
        let (frame, _permit, queued, lifetime) = match message {
            Decode::Frame(frame, permit, queued, lifetime) => {
                pending.fetch_sub(1, Ordering::AcqRel);
                (frame, permit, queued, lifetime)
            }
            Decode::Wake => continue,
            #[cfg(test)]
            Decode::Barrier(done) => {
                let _ = done.send(());
                continue;
            }
        };
        if !lifetime.load(Ordering::Acquire) || frame.data.len() > MAX_FRAME_BYTES {
            continue;
        }
        let user = frame.user;
        active.insert(user, lifetime.clone());
        // Hopelessly behind: skip to the next keyframe, but keep the (working) decoder.
        if !frame.keyframe && queued.elapsed() > FAR_BEHIND {
            counters.stale.fetch_add(1, Ordering::Relaxed);
            stats.dropped(1);
            mark_broken(user, &mut broken, lost);
            continue;
        }
        if frame.keyframe {
            broken.retain(|known| *known != user);
        } else if broken.contains(&user) {
            stats.dropped(1);
            continue;
        }
        // Behind but catching up: every picture is decoded (later ones reference it), only
        // the newest is converted and shown.
        let show = pending.load(Ordering::Acquire) == 0
            || shown_at.is_none_or(|at| at.elapsed() >= MAX_UNSHOWN);
        let started = Instant::now();
        let mut deliver = |planes: &Planes<'_>| -> Result<(), &'static str> {
            if !bounded(planes.width, planes.height) {
                return Err("Video picture exceeds the supported size");
            }
            planes.validate()?;
            counters.pictures.fetch_add(1, Ordering::Relaxed);
            stats.frame();
            stats.set_size(planes.width, planes.height);
            if !show || !lifetime.load(Ordering::Acquire) {
                return Ok(());
            }
            let shown = presenter.show(planes, frame.rotation, crate::settings::takes_nv12());
            shown_at = Some(Instant::now());
            shown
        };
        let decoded = decode_frame(&frame, &mut decoders, &mut tiers, counters, &mut deliver);
        record_decode_time(counters, started.elapsed());
        match decoded {
            Ok(Some(engine)) => {
                stats.set_engine(engine);
                stats.set_codec(frame.codec);
            }
            Ok(None) => {}
            Err(()) => {
                // Corrupt data or no decoder that can handle it: wait for a keyframe.
                stats.dropped(1);
                mark_broken(user, &mut broken, lost);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Rtp;

    /// Longer than a picture waits for its missing packets.
    const GIVEN_UP: Duration = Duration::from_millis(1501);

    #[test]
    #[cfg(target_os = "windows")]
    fn new_decoders_follow_video_hardware_acceleration() {
        assert_eq!(Tier::first(), Tier::Hardware);
        crate::settings::set_video_hardware_acceleration(false);
        let software = Tier::first();
        crate::settings::set_video_hardware_acceleration(true);
        assert_eq!(software, Tier::MediaFoundation);
    }

    fn keyframe(width: usize, height: usize) -> Vec<u8> {
        use openh264::{
            OpenH264API,
            encoder::{Encoder, EncoderConfig},
            formats::YUVBuffer,
        };
        let mut encoder =
            Encoder::with_api_config(OpenH264API::from_source(), EncoderConfig::new()).unwrap();
        let mut data = Vec::new();
        encoder
            .encode(&YUVBuffer::new(width, height))
            .unwrap()
            .write_vec(&mut data);
        data
    }
    /// Eight pictures as the encoder of an Intel Mac makes them, which OpenH264's decoder only
    /// shows four of when it is left to itself (see `video_sps::in_order`).
    #[test]
    fn openh264_shows_every_picture_of_an_intel_mac() {
        let mut pictures: Vec<Vec<u8>> = vec![Vec::new()];
        let mut sliced = false;
        for nal in crate::video_codec::nals(include_bytes!("../testdata/intel-mac.h264")) {
            let slice = matches!(nal[0] & 31, 1 | 5);
            if sliced && !slice {
                pictures.push(Vec::new());
            }
            sliced = slice;
            let picture = pictures.last_mut().unwrap();
            picture.extend([0, 0, 0, 1]);
            picture.extend_from_slice(nal);
        }
        assert_eq!(pictures.len(), 8);
        let mut decoder = Backend::new(Tier::OpenH264, Codec::H264).unwrap();
        for (index, picture) in pictures.iter().enumerate() {
            let mut shown = 0;
            decoder
                .decode(picture, index == 0, &mut |planes| {
                    assert_eq!((planes.width, planes.height), (640, 360));
                    shown += 1;
                    Ok(())
                })
                .unwrap_or_else(|error| panic!("picture {index}: {error}"));
            assert_eq!(shown, 1, "picture {index}");
        }
    }

    #[test]
    fn openh264_shows_every_picture_of_any_profile() {
        use openh264::{
            OpenH264API,
            encoder::{Encoder, EncoderConfig, Profile},
            formats::YUVBuffer,
        };
        for profile in [Profile::Baseline, Profile::Main, Profile::High] {
            let config = EncoderConfig::new().profile(profile).skip_frames(false);
            let mut encoder =
                Encoder::with_api_config(OpenH264API::from_source(), config).unwrap();
            let mut decoder = Backend::new(Tier::OpenH264, Codec::H264).unwrap();
            for index in 0..30u8 {
                let luma = 40 + 5 * index;
                let mut picture = vec![luma; 320 * 240];
                picture.resize(320 * 240 * 3 / 2, 128);
                let mut data = Vec::new();
                encoder
                    .encode(&YUVBuffer::from_vec(picture, 320, 240))
                    .unwrap()
                    .write_vec(&mut data);
                let mut seen = Vec::new();
                decoder
                    .decode(&data, index == 0, &mut |planes| {
                        seen.push(planes.y[planes.y_stride * 120 + 160]);
                        Ok(())
                    })
                    .unwrap_or_else(|error| panic!("{profile:?}, picture {index}: {error}"));
                assert_eq!(seen.len(), 1, "{profile:?}, picture {index}");
                assert!(seen[0].abs_diff(luma) < 4, "{profile:?}, {seen:?} instead of {luma}");
            }
        }
    }

    fn sync(queue: &DecoderQueue) {
        let (send, receive) = sync_channel(1);
        assert!(queue.send.send(Decode::Barrier(send)).is_ok());
        receive.recv_timeout(Duration::from_secs(10)).unwrap();
    }

    #[test]
    fn parameter_set_detection_needs_both_sps_and_pps() {
        assert!(has_parameter_sets(&[
            0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3
        ]));
        assert!(!has_parameter_sets(&[
            0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x65, 3
        ]));
        assert!(!has_parameter_sets(&[0, 0, 0, 1, 0x65, 3]));
        assert!(!has_parameter_sets(&[]));
    }

    #[test]
    fn single_stap_and_fragmented_nal_units_rebuild_annex_b() {
        let mut assembler = Assembler::default();
        // SPS + PPS aggregated, then a fragmented IDR slice, all in one picture.
        let stap = [24, 0, 2, 0x67, 0xaa, 0, 1, 0x68];
        assert!(assembler.push(10, 900, false, &stap).is_none());
        let start = [0x7c, 0x85, 1, 2, 3];
        let middle = [0x7c, 0x05, 4, 5];
        let end = [0x7c, 0x45, 6];
        assert!(assembler.push(11, 900, false, &start).is_none());
        assert!(assembler.push(12, 900, false, &middle).is_none());
        let frame = assembler.push(13, 900, true, &end).unwrap();
        assert_eq!(
            frame,
            vec![
                0, 0, 0, 1, 0x67, 0xaa, 0, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 1, 2, 3, 4, 5, 6
            ]
        );
        // A single NAL picture after a lost packet is dropped, the next intact one is kept.
        assert!(assembler.push(15, 1800, true, &[0x41, 9]).is_none());
        assert_eq!(
            assembler.push(16, 2700, true, &[0x41, 9]).unwrap(),
            vec![0, 0, 0, 1, 0x41, 9]
        );
        // Unknown NAL types and oversized frames never complete.
        assert!(assembler.push(17, 3600, true, &[29, 1]).is_none());
        let mut huge = Assembler::default();
        let chunk = vec![7u8; 1200];
        let mut sequence = 0u16;
        for _ in 0..(MAX_FRAME_BYTES / 1200 + 2) {
            assert!(huge.push(sequence, 1, false, &chunk).is_none());
            sequence = sequence.wrapping_add(1);
        }
        assert!(huge.push(sequence, 1, true, &chunk).is_none());
    }

    /// A sender or server that starts its numbering over, behind where it was, goes on being
    /// watched: a log showed 2190 packets in 10 s with not one picture, lost or late.
    #[test]
    fn numbering_that_starts_over_is_followed() {
        for (sequence, timestamp) in [(100u16, 903_000u32), (59_000, 903_000), (100, 50)] {
            let mut receivers = Receivers::default();
            receivers.announce(7, 700).unwrap();
            for n in 0..300u16 {
                assert!(receivers.push(700, 60_000 + n, 3_000 * u32::from(n), true, &[0x65, 1]).is_some());
            }
            assert!(receivers.accept(7, true));
            // (With a clock that says "older", it takes 32 packets to tell it from repeats.)
            let mut pictures = 0;
            for n in 0..50u16 {
                let mut next = receivers.push(700, sequence + n, timestamp + 3_000 * u32::from(n), true, &[0x65, 1]);
                while next.is_some() {
                    pictures += 1;
                    next = receivers.pop();
                }
            }
            assert!(pictures >= 45, "{pictures} of 50 pictures from {sequence}, {timestamp}");
            assert_eq!(receivers.take_keyframe_requests(Instant::now()), vec![700], "what it predicts from is gone");
        }
    }

    /// Packets sent again (repairs, and a paused sender's probes) are not a new start.
    #[test]
    fn repeats_do_not_start_over() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        for n in 0..300u16 {
            receivers.push(700, n, 3_000 * u32::from(n), true, &[0x65, 1]);
        }
        assert!(receivers.accept(7, true));
        for _ in 0..20 {
            for n in 270..300u16 {
                assert!(receivers.push(700, n, 3_000 * u32::from(n), true, &[0x65, 1]).is_none());
            }
        }
        assert!(!receivers.awaiting());
        assert!(receivers.push(700, 300, 900_000, true, &[0x65, 1]).is_some(), "and it goes on");
    }

    #[test]
    fn a_stall_refresh_asks_for_a_keyframe_but_keeps_decoding_predictions() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        assert!(receivers.accept(7, true));
        let now = Instant::now();
        // The stall watch asks on every tick; the sender hears it at most once a second.
        receivers.request_refresh_all();
        receivers.request_refresh_all();
        assert_eq!(receivers.take_keyframe_requests(now), vec![700]);
        receivers.request_refresh_all();
        assert!(receivers.take_keyframe_requests(now + Duration::from_millis(20)).is_empty());
        // Pictures that arrive meanwhile are still decodable: the chain isn't broken.
        assert!(!receivers.awaiting());
        assert!(receivers.accept(7, false));
        // The keyframe ends the refresh; nothing more is asked.
        receivers.request_refresh_all();
        assert!(receivers.accept(7, true));
        assert!(receivers.take_keyframe_requests(now + Duration::from_secs(2)).is_empty());
        // A real loss still refuses predictions until the keyframe.
        receivers.require_keyframe(7);
        receivers.request_refresh_all();
        assert_eq!(receivers.keyframe_requests().collect::<Vec<_>>(), vec![700]);
        assert!(!receivers.accept(7, false));
    }

    #[test]
    fn packet_loss_requests_a_keyframe_before_accepting_predictions() {
        for missing_marker in [false, true] {
            let mut receivers = Receivers::default();
            receivers.announce(7, 700).unwrap();
            assert!(receivers.push(700, 1, 900, true, &[0x65, 1]).is_some());
            assert!(receivers.accept(7, true));
            assert!(receivers.keyframe_requests().next().is_none());
            if missing_marker {
                assert!(receivers.push(700, 2, 1800, false, &[0x41, 1]).is_none());
                // A new timestamp exposes an unfinished prior picture even without a sequence gap.
                assert!(receivers.push(700, 3, 2700, true, &[0x41, 2]).is_some());
            } else {
                assert!(receivers.push(700, 3, 1800, true, &[0x41, 1]).is_none());
                // Give RTX a bounded chance before breaking the reference chain.
                assert!(!receivers.awaiting());
                assert!(
                    receivers
                        .pop_at(Instant::now() + GIVEN_UP)
                        .is_some()
                );
            }
            assert_eq!(receivers.keyframe_requests().collect::<Vec<_>>(), vec![700]);
            assert!(!receivers.accept(7, false));
            assert!(receivers.push(700, 4, 3600, true, &[0x41, 3]).is_some());
            assert!(!receivers.accept(7, false));
            assert!(receivers.push(700, 5, 4500, true, &[0x65, 4]).is_some());
            assert!(receivers.accept(7, true));
            assert!(receivers.keyframe_requests().next().is_none());
            assert!(receivers.accept(7, false));
        }

        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        assert!(receivers.push(999, 1, 900, true, &[0x65, 1]).is_none());
        assert!(receivers.push(700, 1, 900, true, &[0x65, 1]).is_some());
        assert!(receivers.push(700, 3, 1800, true, &[0x41, 1]).is_none());
        assert!(
            receivers
                .pop_at(Instant::now() + GIVEN_UP)
                .is_some()
        );
        let stats = receivers.take_stats();
        assert_eq!(
            (stats.unknown_ssrc, stats.incomplete, stats.complete),
            (1, 1, 2)
        );
        assert!(receivers.awaiting());
    }

    /// What froze streams from phones: once in a while one packet carries a number that is
    /// hundreds ahead. It is no picture, and the ones after it go on as before.
    #[test]
    fn a_phones_stray_packet_number_costs_no_picture() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        receivers.assume_rtx(700);
        assert!(receivers.push(700, 65_000, 900, true, &[0x65, 1]).is_some());
        assert!(receivers.accept(7, true));
        let mut sequence = 65_000u16;
        for picture in 1..2_000u32 {
            let timestamp = 900 + picture * 3_000;
            for (marker, payload) in [(false, [0x61, 0x80]), (true, [0x41, 2])] {
                sequence = sequence.wrapping_add(1);
                let done = receivers.push(700, sequence, timestamp, marker, &payload);
                assert_eq!(done.is_some(), marker, "picture {picture}");
            }
            assert!(receivers.accept(7, false), "picture {picture}");
            if picture % 90 == 0 {
                assert!(receivers.push(700, sequence.wrapping_add(738), timestamp, false, &[0x41, 9]).is_none());
                assert!(receivers.nacks(1, Instant::now() + Duration::from_millis(100)).is_empty());
            }
        }
        assert!(receivers.keyframe_requests().next().is_none() && !receivers.awaiting());
        let stats = receivers.take_stats();
        assert_eq!((stats.complete, stats.incomplete, stats.lost_packets, stats.ignored), (2_000, 0, 0, 22));
    }

    #[test]
    fn rtx_repairs_an_earlier_picture_and_releases_successors_without_a_keyframe() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        receivers.announce_rtx(700, 701).unwrap();
        assert!(receivers.push(700, 1, 900, true, &[0x65, 1]).is_some());
        assert!(receivers.accept(7, true));
        assert!(
            receivers
                .push(700, 2, 1800, false, &[0x7c, 0x81, 2])
                .is_none()
        );
        assert!(receivers.push(700, 4, 2700, true, &[0x41, 4]).is_none());
        assert!(!receivers.awaiting());
        let requests = receivers.nacks(99, Instant::now() + Duration::from_millis(20));
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].1, [0, 0, 2, 188, 0, 3, 0, 0]);
        let mut rtx = vec![0, 3, 0x7c, 0x41, 3];
        let (ssrc, sequence) = receivers.restore_rtx(701, &mut rtx).unwrap();
        let mut rtp = Rtp::video(ssrc, sequence, 1800, true, &rtx);
        rtp.recovered = true;
        assert_eq!(receivers.receive(rtp).unwrap().data, [0, 0, 0, 1, 0x61, 2, 3]);
        assert!(receivers.accept(7, false));
        assert_eq!(receivers.pop(), Some((7, vec![0, 0, 0, 1, 0x41, 4])));
        assert!(receivers.accept(7, false));
        assert!(receivers.pop().is_none());
        assert!(
            receivers
                .nacks(99, Instant::now() + Duration::from_millis(60))
                .is_empty()
        );
        let stats = receivers.take_stats();
        assert_eq!(
            (stats.complete, stats.incomplete, stats.repaired),
            (3, 0, 1)
        );
        // Source retirement must cancel feedback and discard withheld media.
        assert!(receivers.push(700, 6, 3600, true, &[0x41, 6]).is_none());
        receivers.remove(7);
        assert!(receivers.pop().is_none());
        assert!(
            receivers
                .nacks(99, Instant::now() + Duration::from_millis(20))
                .is_empty()
        );
    }

    #[test]
    fn completed_pictures_retain_their_source_timestamp_after_cross_picture_repair() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        assert!(
            receivers
                .push_timed(700, 1, u32::MAX - 2999, false, &[0x7c, 0x85, 1])
                .is_none()
        );
        assert!(receivers.push_timed(700, 3, 0, true, &[0x41, 3]).is_none());
        let repaired = receivers
            .push_timed(700, 2, u32::MAX - 2999, true, &[0x7c, 0x45, 2])
            .unwrap();
        assert_eq!(
            (repaired.user, repaired.source, repaired.timestamp),
            (7, 700, u32::MAX - 2999)
        );
        assert_eq!(repaired.data, [0, 0, 0, 1, 0x65, 1, 2]);
        let next = receivers.pop_timed().unwrap();
        assert_eq!((next.user, next.source, next.timestamp), (7, 700, 0));
    }

    #[test]
    fn empty_keepalives_between_fragments_preserve_the_picture_and_reference_chain() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        assert!(
            receivers
                .push(700, 1, 900, false, &[0x7c, 0x85, 1])
                .is_none()
        );
        // Padding timestamps/markers must not close or replace the unfinished picture.
        assert!(receivers.push(700, 2, 0, true, &[]).is_none());
        assert_eq!(
            receivers.push(700, 3, 900, true, &[0x7c, 0x45, 2]),
            Some((7, vec![0, 0, 0, 1, 0x65, 1, 2]))
        );
        receivers.accept(7, true);
        assert!(receivers.push(700, 4, 0, false, &[]).is_none());
        assert!(receivers.push(700, 5, 1800, true, &[0x41, 3]).is_some());
        assert!(receivers.accept(7, false));
        let stats = receivers.take_stats();
        assert_eq!(
            (stats.incomplete, stats.complete, stats.padding_packets),
            (0, 2, 2)
        );
    }

    #[test]
    fn reordered_padding_repairs_a_sequence_hole_but_real_missing_media_still_needs_recovery() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        assert!(receivers.push(700, 65534, 900, true, &[0x65, 1]).is_some());
        receivers.accept(7, true);
        assert!(receivers.push(700, 0, 1800, true, &[0x41, 2]).is_none());
        assert!(receivers.push(700, 65535, 0, true, &[]).is_some());
        assert!(receivers.accept(7, false));
        let stats = receivers.take_stats();
        assert_eq!(
            (stats.incomplete, stats.repaired, stats.padding_packets),
            (0, 1, 1)
        );
        assert!(receivers.push(700, 2, 2700, true, &[0x41, 3]).is_none());
        assert!(
            receivers
                .pop_at(Instant::now() + GIVEN_UP)
                .is_some()
        );
        assert!(!receivers.accept(7, false));
        assert_eq!(receivers.take_stats().incomplete, 1);
    }

    #[test]
    fn long_padding_runs_do_not_hide_or_invent_media_activity() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        receivers.announce(7, 710).unwrap();
        assert!(receivers.push(700, 1, 900, true, &[0x65, 1]).is_some());
        assert!(receivers.push(710, 1, 900, true, &[0x65, 2]).is_some());
        for sequence in 2..=32770 {
            assert!(receivers.push(700, sequence, 0, false, &[]).is_none());
        }
        assert_eq!(receivers.keyframe_requests().collect::<Vec<_>>(), [710]);
        assert!(receivers.push(700, 32771, 1800, true, &[0x65, 3]).is_some());
        assert_eq!(receivers.keyframe_requests().collect::<Vec<_>>(), [700]);
        assert_eq!(receivers.take_stats().incomplete, 0);
    }

    #[test]
    fn keyframe_cooldowns_begin_with_real_requests_and_are_independent_per_source() {
        let now = Instant::now();
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        assert!(receivers.accept(7, true));
        for ms in [0, 200, 400] {
            assert!(
                receivers
                    .take_keyframe_requests(now + Duration::from_millis(ms))
                    .is_empty()
            );
        }
        receivers.require_keyframe(7);
        let first = now + Duration::from_millis(490);
        assert_eq!(receivers.take_keyframe_requests(first), [700]);
        assert!(
            receivers
                .take_keyframe_requests(first + PLI_INTERVAL - Duration::from_millis(1))
                .is_empty()
        );
        // A second sender's first request does not inherit the first sender's cooldown.
        receivers.announce(8, 800).unwrap();
        assert_eq!(
            receivers.take_keyframe_requests(first + Duration::from_millis(10)),
            [800]
        );
        assert_eq!(
            receivers.take_keyframe_requests(first + PLI_INTERVAL),
            [700]
        );
        receivers.accept(7, true);
        assert_eq!(
            receivers.take_keyframe_requests(first + PLI_INTERVAL + Duration::from_millis(10)),
            [800]
        );
        receivers.remove(8);
        assert!(
            receivers
                .take_keyframe_requests(first + PLI_INTERVAL * 3)
                .is_empty()
        );
    }

    #[test]
    fn recovery_targets_forward_media_activity_instead_of_idle_layers_or_old_rtx() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        receivers.announce(7, 710).unwrap();
        assert_eq!(receivers.keyframe_requests().collect::<Vec<_>>(), [700]);
        assert!(receivers.push(700, 1, 900, true, &[0x65, 1]).is_some());
        receivers.accept(7, true);
        assert!(receivers.push(710, 5, 900, true, &[0x65, 2]).is_some());
        assert!(receivers.push(700, 1, 900, true, &[0x65, 1]).is_none()); // Old duplicate.
        let lost: Lost = Arc::new(Mutex::new(vec![7]));
        receivers.absorb(&lost);
        assert!(lost.lock().unwrap().is_empty());
        assert_eq!(receivers.keyframe_requests().collect::<Vec<_>>(), [710]);
        let now = Instant::now();
        assert_eq!(receivers.take_keyframe_requests(now), [710]);
        // Pruning the active layer also retires its feedback/cooldown state.
        receivers.retain_user_sources(7, &[700]);
        assert_eq!(receivers.take_keyframe_requests(now), [700]);
        receivers.remove(7);
        assert!(!receivers.awaiting());
    }

    #[test]
    fn receivers_bind_ssrcs_to_users_within_the_source_limit() {
        let mut receivers = Receivers::default();
        receivers.announce(5, 100).unwrap();
        receivers.announce(5, 101).unwrap();
        assert_eq!(
            receivers.push(100, 1, 1, true, &[0x41, 1]).unwrap(),
            (5, vec![0, 0, 0, 1, 0x41, 1])
        );
        assert!(receivers.push(999, 1, 1, true, &[0x41, 1]).is_none());
        receivers.announce(5, 0).unwrap();
        assert!(receivers.push(100, 2, 2, true, &[0x41, 1]).is_none());
        for ssrc in 1..=MAX_SOURCES as u32 {
            receivers.announce(u64::from(ssrc), ssrc).unwrap();
        }
        assert!(receivers.announce(99, 4242).is_err());
        // Predictions are gated until the first keyframe, and again after a drop.
        let mut gated = Receivers::default();
        gated.announce(7, 700).unwrap();
        assert!(!gated.accept(7, false));
        assert!(gated.accept(7, true));
        assert!(gated.accept(7, false));
        gated.require_keyframe(7);
        assert!(!gated.accept(7, false));
        assert!(is_keyframe(&[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 2]));
        assert!(!is_keyframe(&[0, 0, 0, 1, 0x41, 9]));
    }

    #[test]
    fn decoder_publishes_rgba_reuses_buffers_and_reports_garbage() {
        let woken = Arc::new(AtomicU64::new(0));
        let counted = woken.clone();
        let sink = Output::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        });
        let (queue, lost) = spawn_decoder(sink.clone()).unwrap();
        let data = keyframe(64, 48);
        assert!(crate::video_codec::has_parameter_sets(&data) && is_keyframe(&data));
        for _ in 0..3 {
            assert!(
                offer(
                    &queue,
                    Encoded {
                        user: 1,
                    codec: Codec::H264,
                        data: data.clone(),
                        keyframe: true,
                        rotation: 0,
                    },
                )
                .unwrap()
            );
            sync(&queue);
        }
        let frame = sink.latest().unwrap();
        assert_eq!((frame.width, frame.height), (64, 48));
        assert_eq!(frame.bytes.len(), 64 * 48 * 4);
        // An all-zero YUV picture is dark green in BT.601; alpha is opaque.
        assert_eq!(frame.bytes[3], 255);
        assert!(frame.seq >= 1);
        let pictures = queue.counters.pictures.load(Ordering::Relaxed);
        assert!(pictures >= 1, "{pictures}");
        assert_eq!(woken.load(Ordering::Relaxed), pictures);
        drop(frame);
        // Garbage is a decode failure the transport learns about through `lost`.
        assert!(
            offer(
                &queue,
                Encoded {
                    user: 2,
                    codec: Codec::H264,
                    data: vec![0, 0, 0, 1, 0x65, 1, 2, 3],
                    keyframe: true,
                    rotation: 0,
                },
            )
            .unwrap()
        );
        sync(&queue);
        let mut receivers = Receivers::default();
        receivers.announce(2, 100).unwrap();
        receivers.accept(2, true);
        receivers.absorb(&lost);
        let requested: Vec<_> = receivers.keyframe_requests().collect();
        assert!(requested.is_empty() || requested == [100]);
        // Removing the user cancels its decoder; the queue still accepts others.
        remove(&queue, 1);
        sync(&queue);
        drop(queue);
        let (header, body) = pli(7, 100);
        assert_eq!(header, [0x81, 206, 0, 2, 0, 0, 0, 7]);
        assert_eq!(body, 100u32.to_be_bytes());
    }

    #[test]
    fn each_source_remembers_its_latest_orientation() {
        let mut receivers = Receivers::default();
        receivers.announce(7, 700).unwrap();
        receivers.announce(8, 800).unwrap();
        let mut send = |ssrc, sequence: u16, rotation| {
            let mut rtp = Rtp::video(ssrc, sequence, u32::from(sequence), true, &[0x65, 1]);
            rtp.rotation = rotation;
            receivers.receive(rtp).map(|picture| picture.rotation)
        };
        assert_eq!(send(700, 1, None), Some(0));
        assert_eq!(send(700, 2, Some(1)), Some(1));
        // Packets without the extension keep it, and it is one source's alone.
        assert_eq!(send(700, 3, None), Some(1));
        assert_eq!(send(800, 1, None), Some(0));
        // Pictures are turned in their order, whichever way their packets came.
        assert_eq!(send(700, 5, Some(0)), None);
        assert_eq!(send(700, 4, Some(2)), Some(2));
        assert_eq!(receivers.pop_timed().unwrap().rotation, 0);
        // A late duplicate from before the last change does not undo it.
        let mut late = Rtp::video(700, 2, 2, true, &[0x65, 1]);
        late.rotation = Some(1);
        assert!(receivers.receive(late).is_none());
        assert_eq!(receivers.push_timed(700, 6, 6, true, &[0x65, 1]).unwrap().rotation, 0);
    }

    #[test]
    fn decoder_turns_pictures_the_way_the_camera_is_held() {
        let sink = Output::new(|| {});
        let (queue, _lost) = spawn_decoder(sink.clone()).unwrap();
        let data = keyframe(96, 64);
        for (rotation, size) in [(1, (64, 96)), (2, (96, 64)), (3, (64, 96)), (0, (96, 64))] {
            // Windows' decoder can hand a picture over late, with the next one: the same one is
            // sent again until it shows, as often as a decoder may stay silent.
            for _ in 0..SILENT_LIMIT {
                assert!(offer(&queue, Encoded { user: 1, codec: Codec::H264, data: data.clone(), keyframe: true, rotation }).unwrap());
                sync(&queue);
                if sink.latest().is_some_and(|frame| (frame.width, frame.height) == size) {
                    break;
                }
            }
            let frame = sink.latest().unwrap();
            assert_eq!((frame.width, frame.height), size, "{rotation} quarter turns");
            assert_eq!(frame.bytes.len(), 96 * 64 * 4);
        }
    }

    #[test]
    fn wide_pictures_are_downscaled_with_their_aspect_ratio() {
        assert_eq!(output_size(1280, 720), (1280, 720));
        assert_eq!(output_size(1920, 1080), (1920, 1080));
        // 1440p is shown 1:1; 4K and ultrawide sources are scaled to 2560 wide.
        assert_eq!(output_size(2560, 1440), (2560, 1440));
        assert_eq!(output_size(3840, 2160), (2560, 1440));
        assert_eq!(output_size(3440, 1440), (2560, 1072));
        assert_eq!(output_size(2160, 3840), (2160, 3840));
    }

    /// A frame that waited past `FAR_BEHIND` skips to the next keyframe without losing
    /// the working decoder; a backlog is decoded, and statistics follow the stream.
    #[test]
    fn stale_predictions_wait_for_a_keyframe_but_keep_the_decoder() {
        use openh264::{
            OpenH264API,
            encoder::{Encoder, EncoderConfig},
            formats::YUVBuffer,
        };
        let sink = Output::new(|| {});
        let (queue, lost) = spawn_decoder(sink.clone()).unwrap();
        let mut encoder =
            Encoder::with_api_config(OpenH264API::from_source(), EncoderConfig::new()).unwrap();
        let mut frames = Vec::new();
        for _ in 0..3 {
            let mut data = Vec::new();
            encoder
                .encode(&YUVBuffer::new(96, 64))
                .unwrap()
                .write_vec(&mut data);
            frames.push(data);
        }
        assert!(is_keyframe(&frames[0]) && !is_keyframe(&frames[1]));
        let send = |data: &Vec<u8>, waited: Duration| {
            let permit = queue
                .bytes
                .clone()
                .try_acquire_many_owned(data.capacity() as u32)
                .unwrap();
            queue.pending.fetch_add(1, Ordering::AcqRel);
            queue
                .send
                .send(Decode::Frame(
                    Encoded {
                        user: 3,
                    codec: Codec::H264,
                        data: data.clone(),
                        keyframe: is_keyframe(data),
                        rotation: 0,
                    },
                    permit,
                    Instant::now() - waited,
                    Arc::new(AtomicBool::new(true)),
                ))
                .unwrap();
            sync(&queue);
        };
        send(&frames[0], Duration::ZERO);
        send(&frames[1], Duration::ZERO);
        // (Windows' decoder can hand the last picture over late, with the next one.)
        let pictures = || queue.counters.pictures.load(Ordering::Relaxed);
        let before = pictures();
        assert!((1..=2).contains(&before), "{before}");
        // (A GPU that rejects this tiny stream already moved it to another decoder.)
        let errors = queue.counters.errors.load(Ordering::Relaxed);
        send(&frames[2], FAR_BEHIND + Duration::from_millis(50));
        assert_eq!(queue.counters.stale.load(Ordering::Relaxed), 1);
        assert_eq!(*lost.lock().unwrap(), [3]);
        // Predictions stay skipped until the next keyframe, which decodes at once.
        send(&frames[1], Duration::ZERO);
        assert_eq!(pictures(), before);
        for _ in 0..SILENT_LIMIT {
            send(&frames[0], Duration::ZERO);
            if pictures() > before {
                break;
            }
        }
        assert!(pictures() > before);
        assert_eq!(queue.counters.errors.load(Ordering::Relaxed), errors);
        let stats = sink.stats.snapshot();
        assert_eq!((stats.width, stats.height, stats.dropped), (96, 64, 2));
        assert!(!stats.engine.is_empty(), "{stats:?}");
        assert_eq!(queue.pending.load(Ordering::Relaxed), 0);
        let frame = sink.latest().unwrap();
        assert_eq!((frame.width, frame.height, frame.seq), (96, 64, pictures()));
    }

    #[test]
    fn publisher_reuses_the_previous_allocation_once_released() {
        let sink = Output::new(|| {});
        let mut publisher = Publisher::new(sink.clone());
        publisher.publish(2, 2, |out| out.fill(1)).unwrap();
        publisher.publish(2, 2, |out| out.fill(2)).unwrap();
        let first = Arc::as_ptr(publisher.spare.as_ref().unwrap());
        publisher.publish(2, 2, |out| out.fill(3)).unwrap();
        let latest = sink.latest().unwrap();
        assert_eq!((latest.seq, latest.bytes[0]), (3, 3));
        assert_eq!(Arc::as_ptr(&latest.bytes), first, "released buffer reused");
        // A picture the application still holds is never overwritten.
        let held = sink.latest().unwrap();
        publisher.publish(2, 2, |out| out.fill(4)).unwrap();
        publisher.publish(2, 2, |out| out.fill(5)).unwrap();
        assert_eq!(held.bytes[0], 3);
        assert_eq!(sink.latest().unwrap().bytes[0], 5);
    }

    #[test]
    fn a_decoded_picture_stays_nv12_where_it_can() {
        let sink = Output::new(|| {});
        let mut presenter = Presenter::new(sink.clone());
        let mut shown = |(width, height): (usize, usize), rotation, nv12| {
            let (y, uv) = (vec![90; width * height], vec![128; width.div_ceil(2) * 2 * height.div_ceil(2)]);
            let chroma = Chroma::Interleaved { uv: &uv, stride: width.div_ceil(2) * 2 };
            let planes = Planes { width, height, y: &y, y_stride: width, chroma };
            presenter.show(&planes, rotation, nv12).unwrap();
            let frame = sink.latest().unwrap();
            ((frame.width, frame.height), frame.layout, frame.bytes.len())
        };
        assert_eq!(shown((8, 4), 0, true), ((8, 4), PixelLayout::Nv12, 48));
        assert_eq!(shown((8, 4), 0, false), ((8, 4), PixelLayout::Rgba, 128));
        assert_eq!(shown((8, 4), 1, true), ((4, 8), PixelLayout::Rgba, 128));
        assert_eq!(shown((7, 4), 0, true), ((7, 4), PixelLayout::Rgba, 112));
        assert_eq!(shown((3840, 2160), 0, true), ((2560, 1440), PixelLayout::Rgba, 2560 * 1440 * 4));
    }

    /// How many pictures of a fast 1440p AV1 stream are shown, and how evenly, arriving at
    /// their rate and in clumps of four:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture fast_stream_shown`.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "needs an NVIDIA RTX 40 or later"]
    fn fast_stream_shown() {
        for size in [(1568, 1080), (2560, 1440)] {
            let pictures = crate::screen::nvenc::tests::moving_pictures(true, size, 360, 4_000_000, 1_000_000, 500);
            for (fps, clump) in [(60u32, 1u32), (120, 1), (250, 1), (250, 4), (340, 1), (340, 4)] {
                let shown = Arc::new(Mutex::new(Vec::new()));
                let sink = Output::new({
                    let shown = shown.clone();
                    move || shown.lock().unwrap().push(Instant::now())
                });
                let (queue, lost) = spawn_decoder(sink).unwrap();
                let count = (fps * 3 / 2).min(500);
                let started = Instant::now();
                let mut full = 0;
                for (n, (data, keyframe)) in pictures.iter().take(count as usize).enumerate() {
                    let at = started + Duration::from_secs(1) * (n as u32 / clump * clump) / fps;
                    while Instant::now() < at {
                        std::hint::spin_loop();
                    }
                    let data = crate::video_av1::for_decoder(data).unwrap();
                    full += u32::from(!offer(&queue, Encoded { user: 7, codec: Codec::Av1, data, keyframe: *keyframe, rotation: 0 }).unwrap());
                }
                std::thread::sleep(Duration::from_millis(200));
                let shown = shown.lock().unwrap();
                let mut gaps: Vec<_> = shown.windows(2).skip(shown.len() / 4).map(|pair| (pair[1] - pair[0]).as_secs_f64() * 1000.0).collect();
                gaps.sort_by(f64::total_cmp);
                eprintln!(
                    "{}x{} {fps} fps in clumps of {clump}: {count} sent, {full} refused, {} decoded, {} shown; gaps median {:.1} ms, 99% {:.1}, longest {:.1}; decode up to {:.1} ms, lost {}",
                    size.0, size.1,
                    queue.counters.pictures.load(Ordering::Relaxed),
                    shown.len(),
                    gaps[gaps.len() / 2],
                    gaps[gaps.len() * 99 / 100],
                    gaps[gaps.len() - 1],
                    queue.counters.decode_us.load(Ordering::Relaxed) as f64 / 1000.0,
                    lost.lock().unwrap().len(),
                );
            }
        }
    }
}
