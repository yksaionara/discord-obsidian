// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/transport.rs` (`run_stream_inner`, `StreamAudio`,
// `announce_video`, `stream_video_packet`, `decrypt_video`, `receive_stream_video`,
// `VideoWatch`, `invalidate_stream`) and its test module `test_stream.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: sending is H.264, or AV1 on NVIDIA's encoder; send-side bandwidth estimation (bwe.rs); diagnostics removed; heartbeat
// round trips reported; capture failures end the stream with their reason; RustCord's TLS
// connector and DAVE group helper; larger UDP socket buffers; statistics for the app.
// Signaling order, pacing, RTX/NACK, PLI, receiver and transport-wide feedback, sink wants
// and A/V sync follow Serein.
//! One Go Live connection (sending your screen or watching someone's) on its own voice
//! gateway, sharing the call's DAVE identity. Discord's stream signaling is unofficial.
use crate::{
    PlaybackFrame,
    crypto::{Dave, Encryption, Identity, MAX_PACKET, MODE, RTX_PAYLOAD_TYPE},
    transport::{
        PEER_GRACE, UdpFailures, UdpPing, acknowledges, connect, discovery, discovery_request, id,
        json_send, negotiation_timeout, number, public_ip, resumable_close, send, tls_connector,
        transient_receive, transition, udp_keepalive,
    },
    video_codec::Codec,
    video_receive::{
        DecoderQueue, Encoded, Receivers, VideoSink, pli, remove as remove_decoder, retain_sources,
        spawn_decoder,
    },
};
use futures_util::StreamExt;
use opus2::{Application, Bitrate, Channels, Encoder};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{Instant, MissedTickBehavior},
};
use tokio_tungstenite::tungstenite::Message;
use zeroize::Zeroizing;

/// Go Live credentials: STREAM_CREATE's RTC server, STREAM_SERVER_UPDATE's token and your
/// call session. The session ID and token are zeroized when dropped.
pub(crate) struct StreamCredentials {
    pub user: u64,
    /// Identify `server_id`: STREAM_CREATE `rtc_server_id`.
    pub server: u64,
    pub session: Zeroizing<String>,
    pub token: Zeroizing<String>,
    /// Somebody agreed to watch it without end-to-end encryption, should Discord run it that
    /// way. (What RustCord sends always has it.)
    pub agreed_plain: bool,
}

/// Progress of one stream connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamStatus {
    Connecting,
    Discovering,
    Securing,
    /// Joined and secured, but nobody else is in the stream yet.
    WaitingForPeer,
    /// Media flows: RustCord's first keyframe went out, or it subscribed as a viewer.
    Ready,
    Ping(u32),
}

/// Unofficial: the stream's MLS group is `rtc_server_id - 1` (Serein's mapping, from
/// discord-native-voice's stream client).
pub(crate) fn dave_group(rtc_server: u64) -> Result<u64, &'static str> {
    rtc_server
        .checked_sub(1)
        .filter(|id| *id != 0)
        .ok_or("Unsupported Discord stream media-session identifier")
}

/// Discord runs the stream without end-to-end encryption, and nobody agreed to watch it so.
/// (The application knows these two by their words, see `golive.rs`.)
const NOT_END_TO_END: &str = "Discord did not negotiate encrypted stream media";
/// It had it until now.
const NO_LONGER_END_TO_END: &str = "Discord requested a stream encryption downgrade";
/// It has it from now on: a new connection starts with it.
const END_TO_END_NOW: &str = "Stream connection closed, as it is end-to-end encrypted from now on";

/// Video stops that no loss explains still need a keyframe request, so recovery cannot depend
/// on the depacketizer noticing a gap. Ask again after this long without a decoded picture.
const VIDEO_STALL: Duration = Duration::from_secs(1);
/// As above, when no packets come either (WebRTC's longest wait for a picture). Each request
/// that changes nothing doubles it.
const VIDEO_QUIET: Duration = Duration::from_secs(3);
/// Packets without a picture for this long: receiving starts over, as if the stream had been
/// closed and opened again.
const VIDEO_STUCK: Duration = Duration::from_secs(4);
/// Not while one large picture is still coming in, unless it takes this long.
const VIDEO_LARGE: Duration = Duration::from_secs(10);
/// Discord stops forwarding video when a viewer's sink wants lapse, so refresh them while
/// watching, and sooner while video is stalled.
const SINK_WANTS_INTERVAL: Duration = Duration::from_secs(5);
const SINK_WANTS_STALLED_INTERVAL: Duration = Duration::from_secs(1);
/// UDP receive buffer. A 1440p/4K keyframe arrives as hundreds of packets in a few
/// milliseconds; Windows' 64 KiB default overflows whenever this media thread is briefly
/// busy, and every kernel drop becomes a NACK, a keyframe request and, through
/// transport-wide feedback, apparent congestion that makes the sender lower its quality.
const RECEIVE_BUFFER: usize = 4 * 1024 * 1024;
/// UDP send buffer: paced 20 Mbit/s keyframe bursts must not fail `try_send`.
const SEND_BUFFER: usize = 1024 * 1024;

/// Best effort: the OS may cap the sizes (Linux `rmem_max`), which only keeps its default.
/// The memory is only used while datagrams wait.
pub(crate) fn enlarge_buffers(socket: &UdpSocket) {
    let socket = socket2::SockRef::from(socket);
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    let _ = socket.set_send_buffer_size(SEND_BUFFER);
}

struct StreamReady(Arc<AtomicBool>);
impl StreamReady {
    fn new(ready: Arc<AtomicBool>) -> Self {
        ready.store(false, Ordering::Release);
        Self(ready)
    }
}
impl Drop for StreamReady {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
pub(crate) const STREAM_AUDIO_FRAME: usize = 1920;
// 100 ms stereo PCM, reserved once (38,400 bytes); trim before extending.
const STREAM_AUDIO_PENDING: usize = STREAM_AUDIO_FRAME * 5;
/// Sound that always waits longer than this, 10 ms, only makes the share's sound late.
const STREAM_AUDIO_SPARE: usize = STREAM_AUDIO_FRAME / 2;
/// How long the wait is watched before anything is done about it: 50 frames, one second.
const STREAM_AUDIO_WATCHED: u8 = 50;
/// Samples taken on top of a frame's 960 while catching up: 5 ms every second, too little
/// to hear.
const STREAM_AUDIO_CATCH_UP: usize = 5;

struct StreamAudio {
    encoder: Encoder,
    pending: Vec<f32>,
    speaking: bool,
    last_tick: Instant,
    /// How long ago the first sample of the last frame was captured.
    age: Duration,
    /// The least that waited behind a frame lately, over how many frames.
    waited: (usize, u8),
    catching_up: bool,
    /// The capture `pending` is from.
    epoch: u64,
}
impl StreamAudio {
    fn clear(&mut self) {
        self.pending.clear();
        self.speaking = false;
        self.waited = (usize::MAX, 0);
        self.catching_up = false;
    }
    /// The next frame of what waits. As much sound comes in as goes out, so what a hiccup
    /// left waiting would make the sound late until the share ends: a frame then takes in
    /// slightly more than it lasts, until nothing waits.
    fn frame(&mut self) -> Option<[f32; STREAM_AUDIO_FRAME]> {
        if self.pending.len() < STREAM_AUDIO_FRAME {
            return None;
        }
        self.age = Duration::from_micros(self.pending.len() as u64 / 2 * 1000 / 48);
        let more = STREAM_AUDIO_FRAME + 2 * STREAM_AUDIO_CATCH_UP;
        let taken = if self.catching_up && self.pending.len() >= more { more } else { STREAM_AUDIO_FRAME };
        let step = (taken / 2 - 1) as f32 / (STREAM_AUDIO_FRAME / 2 - 1) as f32;
        let frame = std::array::from_fn(|i| {
            if taken == STREAM_AUDIO_FRAME {
                return self.pending[i];
            }
            let at = (i / 2) as f32 * step;
            let (sample, side) = (at as usize, i % 2);
            let next = (sample + 1).min(taken / 2 - 1);
            let (a, b) = (self.pending[sample * 2 + side], self.pending[next * 2 + side]);
            a + (b - a) * at.fract()
        });
        self.pending.drain(..taken);
        let (least, frames) = self.waited;
        let least = least.min(self.pending.len());
        self.waited = (least, frames + 1);
        if least <= STREAM_AUDIO_SPARE {
            self.catching_up = false;
        }
        if self.waited.1 == STREAM_AUDIO_WATCHED {
            self.catching_up = least > STREAM_AUDIO_SPARE;
            self.waited = (usize::MAX, 0);
        }
        Some(frame)
    }
    fn next(
        &mut self,
        source: &mut tokio::sync::mpsc::Receiver<crate::screen::AudioChunk>,
        epoch: u64,
        secure: bool,
        now: Instant,
    ) -> Option<[f32; STREAM_AUDIO_FRAME]> {
        let enabled = secure && now.duration_since(self.last_tick) < Duration::from_millis(100);
        self.last_tick = now;
        // Another source, or another key: what waits from before isn't sent any more.
        if !enabled || epoch != self.epoch {
            self.clear();
            self.epoch = epoch;
        }
        // Snapshot the queue length: a busy capture producer cannot starve signaling.
        for _ in 0..source.len().min(source.max_capacity()) {
            let Ok(chunk) = source.try_recv() else { break };
            if chunk.epoch != epoch {
                continue;
            }
            let chunk = chunk.samples;
            if !enabled
                || chunk.is_empty()
                || chunk.len() > crate::screen::MAX_AUDIO_SAMPLES
                || !chunk.len().is_multiple_of(2)
                || !chunk.iter().all(|sample| sample.is_finite())
            {
                continue;
            }
            let chunk = &chunk[chunk.len().saturating_sub(STREAM_AUDIO_PENDING)..];
            let excess = (self.pending.len() + chunk.len()).saturating_sub(STREAM_AUDIO_PENDING);
            self.pending.drain(..excess);
            self.pending
                .extend(chunk.iter().map(|sample| sample.clamp(-1.0, 1.0)));
        }
        self.frame()
    }
}

/// Shared system audio's encoder, for a share that sends it: 20 ms stereo Opus frames
/// on the stream's own audio SSRC.
fn share_audio_for(video: Option<&crate::screen::Video>) -> Result<Option<StreamAudio>, &'static str> {
    share_encoder(video.is_some_and(|video| video.audio.is_some()))
}

fn share_encoder(audio: bool) -> Result<Option<StreamAudio>, &'static str> {
    if !audio {
        return Ok(None);
    }
    let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Audio)
        .map_err(|_| "Stream audio encoder initialization failed")?;
    encoder
        .set_bitrate(Bitrate::Bits(128_000))
        .map_err(|_| "Stream audio bitrate configuration failed")?;
    Ok(Some(StreamAudio {
        encoder,
        pending: Vec::with_capacity(STREAM_AUDIO_PENDING),
        speaking: false,
        last_tick: Instant::now(),
        age: Duration::ZERO,
        waited: (usize::MAX, 0),
        catching_up: false,
        epoch: 0,
    }))
}

/// Put `next` in the place of the share being sent: its own readiness, bitrate ceiling
/// and system audio, re-announced (op 12 with its size and rate, then a keyframe) on the
/// next tick as after a rekey.
#[allow(clippy::too_many_arguments)]
fn swap_video(
    video: &mut Option<crate::screen::Video>,
    next: crate::screen::Video,
    ready: &mut Option<StreamReady>,
    share_audio: &mut Option<StreamAudio>,
    bwe: &mut crate::bwe::Estimator,
    av1: bool,
    announced: &mut bool,
    awaiting_keyframe: &mut bool,
) -> Result<(), &'static str> {
    // The new capture waits, unsent, until it is announced.
    *ready = Some(StreamReady::new(next.ready.clone()));
    if next.audio.is_none() {
        *share_audio = None;
    } else if share_audio.is_none() {
        *share_audio = share_audio_for(Some(&next))?;
    }
    // Another quality changes the cap, not what the path carries.
    bwe.set_maximum(next.settings.bit_rate());
    next.bitrate.store(bwe.target, Ordering::Release);
    next.av1.store(av1, Ordering::Release);
    *video = Some(next);
    *announced = false;
    *awaiting_keyframe = true;
    Ok(())
}

fn soundshare_announcement(audio: &mut Option<StreamAudio>, ssrc: u32) -> Option<Value> {
    let audio = audio.as_mut()?;
    audio.speaking = true;
    Some(json!({"op":5,"d":{"speaking":2,"delay":0,"ssrc":ssrc}}))
}

/// Unofficial Go Live codec signaling; payload assignments are chosen by this client. A
/// share NVIDIA's encoder can send as AV1 offers it first, as Discord's client does (its
/// list: AV1, H265, H264, VP8; lower priority first); the server picks AV1 while every
/// viewer can decode it, H.264 otherwise. Watching offers what this PC decodes (`watchable`).
fn stream_codecs(sending: bool, watched: &[Codec], av1: bool) -> Vec<Value> {
    if !sending {
        return std::iter::once(json!({"name":"opus","type":"audio","priority":1000,"payload_type":120}))
            .chain(watched.iter().enumerate().map(|(i, codec)| {
                let (video, rtx) = codec.payload_types();
                json!({"name":codec.name(),"type":"video","priority":1000 * (i + 1),"payload_type":video,"rtx_payload_type":rtx,"encode":false,"decode":true})
            }))
            .collect();
    }
    let mut codecs = vec![json!({"name":"opus","type":"audio","priority":1000,"payload_type":120})];
    if av1 {
        codecs.push(json!({"name":"AV1","type":"video","priority":1000,"payload_type":crate::video_av1::AV1_PAYLOAD_TYPE,"rtx_payload_type":crate::video_av1::AV1_RTX_PAYLOAD_TYPE,"encode":true,"decode":false}));
    }
    codecs.push(json!({"name":"H264","type":"video","priority":if av1 { 2000 } else { 1000 },"payload_type":101,"rtx_payload_type":102,"encode":true,"decode":false}));
    codecs
}
/// The codec Discord's server picked, if it's one there is a name for here.
fn selected_codec(data: &Value) -> Option<Codec> {
    data["video_codec"].as_str().and_then(Codec::named)
}
/// Checks the server's pick against what was offered: H.264 always, else one of `offered`.
fn picked_codec(data: &Value, offered: &[Codec]) -> Result<Codec, &'static str> {
    selected_codec(data).filter(|codec| *codec == Codec::H264 || offered.contains(codec)).ok_or_else(|| {
        log::warn!("Go Live: Discord picked {}, which wasn't offered", data["video_codec"]);
        "Discord selected an unavailable stream codec"
    })
}
/// The codecs a watched stream may come in here, best first.
fn watchable() -> Vec<Codec> {
    #[cfg(target_os = "windows")]
    let available = crate::video_decode_windows::available;
    #[cfg(not(target_os = "windows"))]
    let available = |codec| codec == Codec::H264;
    Codec::PREFERRED.into_iter().filter(|codec| available(*codec)).collect()
}

/// Route authenticated video by RustCord's advertised receive payload assignments; RTX restores
/// the original SSRC and sequence (RFC 4588).
pub(crate) fn stream_video_packet(
    receivers: &mut Receivers,
    mut rtp: crate::crypto::Rtp,
) -> Option<crate::crypto::Rtp> {
    let (codec, repair) = Codec::of_payload(rtp.payload_type)?;
    if repair {
        let (media, sequence) = receivers.restore_rtx(rtp.ssrc, &mut rtp.payload)?;
        rtp.ssrc = media;
        rtp.sequence = sequence;
        rtp.payload_type = codec.payload_types().0;
        rtp.recovered = true;
    }
    Some(rtp)
}

/// Request each announced media SSRC explicitly. Keep the wildcard for sources
/// that have not been announced yet. RTX follows its primary subscription.
fn stream_sink_wants(receivers: &Receivers) -> Value {
    let mut wants = json!({"any":100});
    for source in receivers.media_sources() {
        wants[source.to_string()] = json!(100);
    }
    json!({"op":15,"d":wants})
}

/// Bind every video SSRC of a client announcement (opcode 12) to its user; zero clears them.
fn announce_video(
    receivers: &mut Receivers,
    decoder: &DecoderQueue,
    user: u64,
    data: &Value,
) -> Result<(), &'static str> {
    let ssrc = |value: &Value| value.as_u64().and_then(|v| u32::try_from(v).ok());
    let streams = data
        .get("streams")
        .map(|value| value.as_array().ok_or("Invalid video stream announcement"))
        .transpose()?;
    let primary = data
        .get("video_ssrc")
        .map(|value| ssrc(value).ok_or("Invalid video SSRC"))
        .transpose()?;
    let mut sources = Vec::with_capacity(5);
    if let Some(primary) = primary.filter(|value| *value != 0) {
        sources.push((primary, ssrc(&data["rtx_ssrc"])));
    }
    for stream in streams.into_iter().flatten().take(4) {
        if (stream.get("type").is_none() || stream["type"] == "video")
            && let Some(value) = ssrc(&stream["ssrc"]).filter(|v| *v != 0)
        {
            sources.push((value, ssrc(&stream["rtx_ssrc"])));
        }
    }
    if streams.is_some() {
        // A present list is the current snapshot; absent lists are partial updates.
        let keep: Vec<_> = sources.iter().map(|(ssrc, _)| *ssrc).collect();
        receivers.retain_user_sources(user, &keep);
    } else if primary == Some(0) {
        receivers.remove(user);
    }
    for (ssrc, rtx) in sources {
        receivers.announce(user, ssrc)?;
        match rtx.filter(|rtx| *rtx != 0) {
            Some(rtx) => receivers.announce_rtx(ssrc, rtx)?,
            None => receivers.assume_rtx(ssrc),
        }
    }
    retain_sources(decoder, receivers);
    Ok(())
}

/// Announcements of who sends which media (opcodes 5 and 12) that came before their sender
/// was known as a participant (opcode 11). Discord sends each only once, so one that was
/// left out would leave the viewer waiting for its first picture until the share restarts.
#[derive(Default)]
struct Early(Vec<(u64, u64, Value)>);
impl Early {
    /// Keep the sender's latest of each kind, for a few senders.
    fn keep(&mut self, op: u64, user: u64, data: Value) {
        self.0.retain(|(known, sender, _)| (*known, *sender) != (op, user));
        if self.0.len() < 2 * crate::video_receive::MAX_SOURCES {
            log::info!("stream: media announced before its sender joined (opcode {op}); kept");
            self.0.push((op, user, data));
        }
    }
    fn forget(&mut self, user: u64) {
        self.0.retain(|(_, sender, _)| *sender != user);
    }
    /// Those whose senders have joined since.
    fn joined(&mut self, dave: &Dave) -> Vec<(u64, u64, Value)> {
        self.0.extract_if(.., |(_, user, _)| dave.contains(*user)).collect()
    }
}

/// Take in one announcement (opcode 5 or 12) of a participant's media. True when the video
/// sources changed, so they have to be asked for.
fn announce_media(
    op: u64,
    user: u64,
    data: &Value,
    receivers: &mut Receivers,
    decoder: Option<&DecoderQueue>,
    mixer: Option<&mut crate::stream_audio_receive::Audio>,
) -> Result<bool, &'static str> {
    if op == 5 {
        if let Some(mixer) = mixer {
            mixer.announce(user, u32::try_from(number(data, "ssrc")?).map_err(|_| "Invalid stream SSRC")?)?;
        }
        return Ok(false);
    }
    let mut changed = false;
    if let Some(decoder) = decoder {
        let previous: Vec<_> = receivers.media_sources().collect();
        announce_video(receivers, decoder, user, data)?;
        // A sender can appear after the initial wildcard subscription.
        changed = receivers.media_sources().ne(previous);
    }
    if let Some(mixer) = mixer
        && let Some(value) = data["audio_ssrc"].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v != 0)
    {
        mixer.announce(user, value)?;
    }
    Ok(changed)
}

/// Authenticate a complete picture and enforce keyframe recovery before queuing it.
/// An existing camera decoder may try predictions while the receiver still requests an IDR.
pub(crate) fn decrypt_video(
    receivers: &mut Receivers,
    dave: &mut Dave,
    received: &crate::video_receive::Received,
    allow_prediction_during_recovery: bool,
) -> Option<Encoded> {
    let user = received.user;
    if !dave.contains(user) {
        return None;
    }
    let Some(data) = dave.decrypt(user, davey::MediaType::VIDEO, &received.data) else {
        receivers.require_keyframe(user);
        return None;
    };
    let keyframe = received.codec.is_keyframe(&data);
    if !receivers.accept(user, keyframe) && !allow_prediction_during_recovery {
        return None;
    }
    let data = if received.codec == Codec::Av1 {
        let Some(data) = crate::video_av1::for_decoder(&data) else {
            receivers.require_keyframe(user);
            return None;
        };
        data
    } else {
        data
    };
    Some(Encoded {
        user,
        codec: received.codec,
        data,
        keyframe,
        rotation: received.rotation,
    })
}

/// Moves complete pictures into playout; returns how many were dropped on the way (no
/// DAVE key, waiting for a keyframe, unschedulable).
fn receive_stream_video(
    receivers: &mut Receivers,
    playout: &mut crate::video_playout::Playout,
    sync: &mut crate::stream_sync::Sync,
    dave: &mut Dave,
    mut first: Option<crate::video_receive::Received>,
) -> u64 {
    let mut dropped = 0;
    while let Some(received) = first.take().or_else(|| receivers.pop_timed()) {
        let Some(frame) = decrypt_video(receivers, dave, &received, false) else {
            dropped += 1;
            continue;
        };
        let timed = crate::video_playout::Timed {
            frame,
            source: received.source,
        };
        let now = std::time::Instant::now();
        let deadline = sync.deadline(
            received.user,
            received.source,
            90_000,
            received.timestamp,
            now,
        );
        let Some(presentation) = sync.presentation(received.user, deadline) else {
            dropped += 1;
            receivers.require_keyframe(received.user);
            continue;
        };
        if let Err(user) = playout.push_presented(timed, now, presentation) {
            dropped += 1;
            receivers.require_keyframe(user);
        }
    }
    dropped
}

/// Notices video that stopped without observable loss. Packets that make no picture mean
/// something is wrong here. No packets at all mostly mean a still picture (phones send nothing
/// for one), where every request would only cost the streamer another keyframe.
struct VideoWatch {
    pictures: u64,
    last_picture_at: Instant,
    /// Video packets since then, the first and the last of them.
    packets: u32,
    first_packet_at: Instant,
    last_packet_at: Instant,
    /// Pictures since the last request.
    answers: u64,
    /// Requests in a row that brought a single picture at most.
    fruitless: u32,
    next_ask: Instant,
    next_restart: Instant,
    restarts: u32,
}
impl VideoWatch {
    fn new(now: Instant) -> Self {
        Self {
            pictures: 0,
            last_picture_at: now,
            packets: 0,
            first_packet_at: now,
            last_packet_at: now,
            answers: 0,
            fruitless: 0,
            next_ask: now,
            next_restart: now + VIDEO_STUCK,
            restarts: 0,
        }
    }
    fn packet(&mut self, now: Instant) {
        if self.packets == 0 {
            self.first_packet_at = now;
        }
        self.packets = self.packets.saturating_add(1);
        self.last_packet_at = now;
    }
    /// Starting over didn't help either: only a new connection is left, which the application
    /// makes when this one ends. (Before the first picture it decides itself how long to wait.)
    fn lost(&self) -> bool {
        self.pictures > 0 && self.restarts > 1
    }
    /// Returns true while video is stalled: packets keep coming (or never came at all), but
    /// no picture did for a while. Pictures that do arrive meanwhile are still decoded.
    fn tick(&mut self, receivers: &mut Receivers, decoder: &DecoderQueue, now: Instant) -> bool {
        let pictures = decoder.counters.pictures.load(Ordering::Relaxed);
        if pictures != self.pictures || !receivers.has_sources() {
            self.answers += pictures.wrapping_sub(self.pictures);
            if self.answers > 2 {
                self.fruitless = 0;
                self.next_ask = now;
            }
            self.pictures = pictures;
            self.last_picture_at = now;
            self.packets = 0;
            self.next_restart = now + VIDEO_STUCK;
            self.restarts = 0;
            return false;
        }
        let quiet = now.saturating_duration_since(self.last_picture_at);
        if self.packets >= 5 && now.saturating_duration_since(self.last_packet_at) < VIDEO_STALL {
            // (After a still picture, the packets of the next one are only just coming.)
            let quiet = now.saturating_duration_since(self.first_packet_at);
            // A sharp picture takes its time over a slow connection. As long as all of it comes,
            // asking for another or starting over would only throw it away.
            let coming = quiet < VIDEO_LARGE && receivers.arriving();
            // (One request a second at most, see `take_keyframe_requests`.)
            if quiet >= VIDEO_STALL && !coming {
                receivers.request_refresh_all();
            }
            if now >= self.next_restart && !coming {
                self.restarts += 1;
                self.next_restart = now + VIDEO_STUCK;
                log::warn!("Go Live: {} packets and no picture for {} s, starting over", self.packets, quiet.as_secs());
                receivers.start_over();
                for user in receivers.users() {
                    remove_decoder(decoder, user);
                }
            }
            return quiet >= VIDEO_STALL;
        }
        self.next_restart = now + VIDEO_STUCK;
        let patience = if receivers.unfinished() { VIDEO_STALL } else { VIDEO_QUIET } * (1 << self.fruitless.min(4));
        if quiet >= patience && now >= self.next_ask {
            receivers.request_refresh_all();
            self.next_ask = now + patience;
            self.fruitless += 1;
            self.answers = 0;
        }
        self.pictures == 0 && quiet >= VIDEO_STALL
    }
}

fn invalidate_stream(video: &mut Option<crate::screen::Video>, audio: &mut Option<StreamAudio>) {
    if let Some(audio) = audio {
        audio.clear();
    }
    if let Some(video) = video {
        video.ready.store(false, Ordering::Release);
        video.audio_epoch.fetch_add(1, Ordering::AcqRel);
        video.keyframe.store(true, Ordering::Release);
        for _ in 0..video.frames.len() {
            let _ = video.frames.try_recv();
        }
        if let Some(source) = &mut video.audio {
            for _ in 0..source.len() {
                let _ = source.try_recv();
            }
        }
    }
}

/// Send your screen (`video`) or watch a stream (`sink`, `audio`) until stopped or failed.
///
/// While sending, a capture that arrives on `swaps` replaces `video` without ending the
/// stream (another source, quality or system audio): it is announced to Discord as a
/// fresh share, so viewers keep watching. The old capture's queue closing after its
/// replacement arrived is that handover, not the end of the share.
///
/// `credentials.server` is the stream RTC server ID. Discord has not documented the
/// stream MLS group mapping; the `rtc_server_id - 1` mapping is implementation evidence only.
#[allow(clippy::too_many_arguments)] // Media inputs plus the loopback-only test endpoint.
pub(crate) async fn run_stream(
    credentials: StreamCredentials,
    identity: Arc<Identity>,
    mut video: Option<crate::screen::Video>,
    mut swaps: Option<tokio::sync::mpsc::UnboundedReceiver<crate::screen::Video>>,
    sink: Option<VideoSink>,
    audio: Option<SyncSender<PlaybackFrame>>,
    emit: impl Fn(StreamStatus),
    url: String,
    allow_loopback: bool,
) -> Result<(), &'static str> {
    // Statistics: what RustCord receives (watching) or sends (streaming).
    let stats = sink
        .as_ref()
        .map(|sink| sink.stats.clone())
        .or_else(|| video.as_ref().map(|video| video.stats.clone()))
        .unwrap_or_default();
    let (decoder, lost) = match sink.map(spawn_decoder).transpose()? {
        Some((decoder, lost)) => (Some(decoder), Some(lost)),
        None => (None, None),
    };
    let mut receivers = Receivers::default();
    // Viewers' keyframe requests, at most one keyframe a second; one asked for sooner is
    // sent when the second is up, not forgotten (one viewer's request could otherwise
    // swallow another's, who then waits up to a minute).
    let mut keyframes = crate::video::KeyframeGate::new(Instant::now());
    let mut mixer = crate::stream_audio_receive::Audio::default();
    let mut sync = crate::stream_sync::Sync::default();
    let mut next_sink_wants = Instant::now();
    let mut next_receive_stats = Instant::now() + Duration::from_secs(10);
    let mut rejected_video = 0u64;
    let mut routed_video = 0u64;
    let mut next_receive_report = Instant::now();
    let mut next_transport_feedback = Instant::now();
    let mut transport_feedback =
        crate::transport_feedback::TransportFeedback::new(Instant::now().into_std());
    let mut receive_reports = crate::video_feedback::ReceiveReports::new(Instant::now().into_std());
    let mut watch = VideoWatch::new(Instant::now());
    let mut receive_tick = Instant::now();
    let mut share_audio = share_audio_for(video.as_ref())?;
    // Audio has its own RTP sequence space; the video SSRC keeps `sequence`.
    let mut audio_encoded = [0u8; 1275];
    getrandom::fill(&mut audio_encoded[..2]).map_err(|_| "Stream random initialization failed")?;
    let mut audio_sequence = u16::from_be_bytes([audio_encoded[0], audio_encoded[1]]);
    let mut audio_timestamp = 0u32;
    // What was sent when, reported to those watching so sound and picture stay together.
    let clock = crate::sent_clock::WallClock::new();
    let mut sent_audio = crate::sent_clock::SentClock::new(48_000);
    let mut sent_video = crate::sent_clock::SentClock::new(90_000);
    let mut next_clock_report = Instant::now();
    let group = dave_group(credentials.server)?;
    let mut _ready = video
        .as_ref()
        .map(|video| StreamReady::new(video.ready.clone()));
    let tls = tls_connector()?;
    emit(StreamStatus::Connecting);
    let mut ws = connect(&url, &tls, false, "Stream connection failed", "Stream connection timed out").await?;
    // Only stream-scoped credentials go to this validated endpoint.
    json_send(
        &mut ws,
        json!({"op":0,"d":{
            "server_id":credentials.server.to_string(),"user_id":credentials.user.to_string(),
            "session_id":credentials.session.as_str(),"token":credentials.token.as_str(),
            "video":true,"streams":if video.is_some(){vec![json!({"type":"video","rid":"100","quality":100})]}else{vec![]},
            "max_dave_protocol_version":1
        }}),
    )
    .await?;
    let mut dave = Dave::with_identity(credentials.user, None, group, identity)?
        .agreed_plain(credentials.agreed_plain && video.is_none());
    let mut encryption: Option<Encryption> = None;
    let mut secured_at: Option<Instant> = None;
    let mut udp: Option<UdpSocket> = None;
    let mut next_udp_ping = Instant::now();
    let mut udp_ping_sequence = 0;
    let mut udp_ping = UdpPing::default();
    let mut udp_failures = UdpFailures::default();
    let mut discovering = false;
    let mut discovery_deadline = Instant::now();
    let mut next_discovery_probe = Instant::now();
    let mut audio_ssrc = 0u32;
    let mut video_ssrc = 0u32;
    let mut rtx_ssrc = 0u32;
    let mut random = [0; 4];
    getrandom::fill(&mut random).map_err(|_| "Stream random initialization failed")?;
    let mut sequence = u16::from_be_bytes([random[0], random[1]]);
    let mut rtx_sequence = u16::from_be_bytes([random[2], random[3]]);
    let mut history = crate::video::History::default();
    let mut bwe = crate::bwe::Estimator::new(
        video
            .as_ref()
            .map_or(250_000, |video| video.settings.bit_rate()),
        Instant::now(),
    );
    // The encoder starts where the estimate does, not at the quality's cap.
    if let Some(video) = &video {
        video.bitrate.store(bwe.target, Ordering::Release);
    }
    // The last picture's RTP timestamp, for padding on the retransmission SSRC.
    let mut video_timestamp = 0u32;
    // A share NVIDIA's encoder can send as AV1 offers it; whether the server picked it.
    let av1_offered = video.is_some() && tokio::task::spawn_blocking(crate::screen::av1_encoding_available).await.unwrap_or(false);
    let mut av1 = false;
    // What a watched stream may come in.
    let watched = if decoder.is_some() {
        tokio::task::spawn_blocking(watchable).await.unwrap_or_else(|_| vec![Codec::H264])
    } else {
        Vec::new()
    };
    let offered = if av1_offered { vec![Codec::Av1] } else { watched.clone() };
    let mut early = Early::default();
    let mut wrong_codec = 0u32;
    let mut heartbeat_ms = None;
    let mut heartbeat_at = Instant::now();
    let mut heartbeat_sent = Instant::now();
    let mut heartbeat_nonce = 0u64;
    let mut missed_acks = 0u8;
    let mut awaiting_ack = None;
    let mut seq_ack = -1i64;
    // As in a call: a signaling socket that dies or goes silent is resumed (opcode 7) on
    // a new one, keeping the stream's UDP, keys and DAVE group, instead of ending the
    // share or the watch. Two resumes in a row without a healthy heartbeat end it.
    let mut reconnect: Option<&'static str> = None;
    let mut resuming = false;
    let mut resume_attempts = 0u8;
    let mut deadline = Some(Instant::now() + Duration::from_secs(90));
    let mut announced = false;
    let mut waiting_announced = false;
    let mut awaiting_keyframe = true;
    let mut outgoing = crate::video::Pacer::new();
    let mut playout = crate::video_playout::Playout::default();
    let mut outgoing_keyframe = false;
    let mut signal_window = Instant::now();
    let mut signal_count = 0u16;
    let mut packet = [0u8; MAX_PACKET + 1];
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        if let Some(reason) = reconnect.take() {
            if encryption.is_none() || resume_attempts >= 2 {
                return Err(reason);
            }
            resume_attempts += 1;
            resuming = true;
            log::info!("stream: {reason}; resuming (attempt {resume_attempts})");
            deadline = Some(Instant::now() + Duration::from_secs(30));
            heartbeat_ms = None;
            awaiting_ack = None;
            missed_acks = 0;
            ws = connect(&url, &tls, false, "Stream resume failed", "Stream resume timed out").await?;
            json_send(
                &mut ws,
                json!({"op":7,"d":{
                    "server_id":credentials.server.to_string(),"session_id":credentials.session.as_str(),
                    "token":credentials.token.as_str(),"seq_ack":seq_ack
                }}),
            )
            .await?;
        }
        // A transition must discard the rest of an access unit encrypted with the old
        // epoch before any further packet is sent, including between paced batches.
        if !announced
            || !dave.can_send()
            || video
                .as_ref()
                .is_none_or(|video| !video.ready.load(Ordering::Acquire))
        {
            outgoing.clear();
            history.clear();
            outgoing_keyframe = false;
        }
        if !announced || !dave.can_send() {
            mixer.clear();
            sync.clear();
            if playout.clear() {
                receivers.require_all_keyframes();
            }
        }
        if outgoing.stale(Instant::now()) {
            outgoing.clear();
            history.clear();
            outgoing_keyframe = false;
            awaiting_keyframe = true;
            stats.dropped(1);
            if let Some(video) = &mut video {
                for _ in 0..video.frames.len() {
                    if video.frames.try_recv().is_ok() {
                        stats.dropped(1);
                    }
                }
                video.keyframe.store(true, Ordering::Release);
            }
        }
        if let Some(decoder) = &decoder {
            playout.set_decode_lead(Duration::from_micros(
                decoder.counters.decode_us.load(Ordering::Relaxed) + 3000,
            ));
        }
        let busy = decoder.as_ref().is_some_and(|decoder| !decoder.has_room());
        // Probe clusters and the minimum send rate's padding, once the share is announced.
        let padding_at = if announced && rtx_ssrc != 0 && video.is_some() && encryption.is_some() && udp.is_some() {
            bwe.padding_at(Instant::now())
        } else {
            None
        };
        tokio::select! {
            _ = async {
                match padding_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                let crypto = encryption.as_mut().ok_or("Missing stream transport key")?;
                let socket = udp.as_ref().ok_or("Missing stream UDP socket")?;
                let now = Instant::now();
                let (budget, kind) = bwe.padding_due(now);
                let mut sent = 0;
                while sent < budget {
                    // The latest video packet again (as Discord's client pads), else padding alone.
                    let sealed = if let Some(packet) = history.padding(rtx_ssrc, &mut rtx_sequence, now) {
                        let bytes = crate::video::WIRE_OVERHEAD + packet.payload.len();
                        sent += bytes;
                        crypto.seal_video(&packet.header, bwe.send(now, bytes, kind), &packet.payload, 0)?
                    } else {
                        let rtx_type = if av1 { crate::video_av1::AV1_RTX_PAYLOAD_TYPE } else { RTX_PAYLOAD_TYPE };
                        let header = crate::video::padding_header(rtx_sequence, video_timestamp, rtx_ssrc, rtx_type);
                        rtx_sequence = rtx_sequence.wrapping_add(1);
                        sent += crate::bwe::PADDING_WIRE;
                        crypto.seal_video(&header, bwe.send(now, crate::bwe::PADDING_WIRE, kind), &[], crate::bwe::PADDING)?
                    };
                    udp_failures.send(socket, &sealed, "Stream padding failed")?;
                    stats.bytes(sealed.len());
                }
            }
            _ = tokio::time::sleep_until(outgoing.deadline), if !outgoing.is_empty() || history.has_pending() => {
                let crypto = encryption.as_mut().ok_or("Missing stream transport key")?;
                let socket = udp.as_ref().ok_or("Missing stream UDP socket")?;
                let now = Instant::now();
                if history.has_pending()
                    && outgoing.allow_repair(now, bwe.target)
                    && let Some(packet) = history.repair(rtx_ssrc, &mut rtx_sequence, now)
                {
                    // The original DAVE ciphertext is reused; the transport nonce is always fresh.
                    let extensions = bwe.send(now, crate::video::WIRE_OVERHEAD + packet.payload.len(), crate::bwe::Kind::Repair);
                    let sealed = crypto.seal_video(&packet.header, extensions, &packet.payload, 0)?;
                    udp_failures.send(socket, &sealed, "Stream retransmission failed")?;
                    stats.bytes(sealed.len());
                }
                let target = bwe.target;
                for packet in outgoing.next_batch(now, target) {
                    let extensions = bwe.send(now, crate::video::WIRE_OVERHEAD + packet.payload.len(), crate::bwe::Kind::Media);
                    let sealed = crypto.seal_video(&packet.header, extensions, &packet.payload, 0)?;
                    if udp_failures.send(socket, &sealed, "Stream UDP send failed")? {
                        stats.bytes(sealed.len());
                        sent_video.sent(packet.payload.len());
                    }
                    if rtx_ssrc != 0 {
                        history.remember(packet, now);
                    }
                }
                if outgoing.is_empty() && outgoing_keyframe {
                    if awaiting_keyframe {
                        emit(StreamStatus::Ready);
                    }
                    awaiting_keyframe = false;
                }
            }
            _ = async {
                match playout.deadline() {
                    Some(deadline) => {
                        let earliest = Instant::now() + if busy { Duration::from_millis(4) } else { Duration::ZERO };
                        tokio::time::sleep_until(earliest.max(Instant::from_std(deadline))).await
                    }
                    None => std::future::pending().await,
                }
            } => {
                // Pictures that waited for a late packet come all at once: what the decoder
                // can't take yet waits on, instead of breaking the chain of pictures.
                if decoder.as_ref().is_some_and(|decoder| !decoder.has_room()) {
                    continue;
                }
                if !announced || !dave.ready || dave.transitioning() || encryption.is_none() {
                    if playout.clear() {
                        receivers.require_all_keyframes();
                    }
                    continue;
                }
                match playout.pop_timed(std::time::Instant::now()) {
                    Ok(Some((frame, _presentation))) => {
                        let user = frame.user;
                        if !dave.contains(user) {
                            playout.clear();
                            continue;
                        }
                        if let Some(decoder) = &decoder && !crate::video_receive::offer(decoder, frame)? {
                            stats.dropped(1);
                            playout.clear();
                            receivers.require_keyframe(user);
                        }
                    }
                    Err(user) => receivers.require_keyframe(user),
                    Ok(None) => {}
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                history.expire(now);
                if deadline.is_some_and(|at| now >= at) {
                    return Err(negotiation_timeout(heartbeat_ms.is_some(), udp.is_some(), encryption.is_some(), &dave, false));
                }
                if discovering {
                    if now >= discovery_deadline {
                        return Err("Discord stream UDP discovery timed out");
                    }
                    // UDP is lossy: repeat the probe until the reply arrives.
                    if now >= next_discovery_probe && let Some(socket) = &udp {
                        let _ = socket.try_send(&discovery_request(audio_ssrc));
                        next_discovery_probe = now + crate::transport::DISCOVERY_RETRY;
                    }
                }
                if !discovering && now >= next_udp_ping && let Some(socket) = &udp {
                    udp_keepalive(socket, &mut udp_failures, &mut udp_ping_sequence)?;
                    udp_ping.sent(Instant::now(), udp_ping_sequence);
                    next_udp_ping = now + Duration::from_secs(5);
                }
                if let Some(interval) = heartbeat_ms && now >= heartbeat_at {
                    if awaiting_ack.is_some() {
                        missed_acks += 1;
                        if missed_acks >= 2 {
                            reconnect = Some("Discord stream heartbeat was not acknowledged");
                            continue;
                        }
                    }
                    heartbeat_nonce = heartbeat_nonce.wrapping_add(1);
                    if json_send(&mut ws, json!({"op":3,"d":{"t":heartbeat_nonce,"seq_ack":seq_ack}})).await.is_err() {
                        reconnect = Some("Discord stream connection lost");
                        continue;
                    }
                    awaiting_ack = Some(heartbeat_nonce);
                    heartbeat_sent = now;
                    heartbeat_at = now + Duration::from_millis(interval);
                }
                if secured_at.is_some_and(|at| now >= at + PEER_GRACE) && !discovering && dave.should_wait_for_peer() {
                    dave.enter_sole_member_waiting()?;
                }
                let waiting = dave.waiting && !dave.transitioning() && encryption.is_some() && !discovering;
                if waiting {
                    deadline = None;
                }
                if waiting != waiting_announced {
                    emit(if waiting { StreamStatus::WaitingForPeer } else { StreamStatus::Securing });
                    waiting_announced = waiting;
                }
                let secure = dave.can_send() && encryption.is_some() && !discovering;
                // A rekey can begin after initial readiness cleared the allocation deadline.
                if !secure && !waiting {
                    deadline.get_or_insert(now + Duration::from_secs(30));
                }
                if secure && let Some(video) = &video {
                    bwe.tick(now);
                    video.bitrate.store(bwe.target, Ordering::Release);
                }
                if let Some(video) = &video && keyframes.due(now) && secure {
                    video.keyframe.store(true, Ordering::Release);
                }
                if secure && !announced {
                    invalidate_stream(&mut video, &mut share_audio);
                    if let Some(video) = &video {
                        if let Some(event) = soundshare_announcement(&mut share_audio, audio_ssrc) {
                            json_send(&mut ws, event).await?;
                        }
                        let streams = json!([{"type":"video","rid":"100","ssrc":video_ssrc,"active":true,"quality":100,"rtx_ssrc":rtx_ssrc,"max_bitrate":video.settings.bit_rate(),"max_framerate":video.settings.fps,"max_resolution":{"type":"fixed","width":video.settings.width,"height":video.settings.height}}]);
                        json_send(&mut ws, json!({"op":12,"d":{"audio_ssrc":audio_ssrc,"video_ssrc":video_ssrc,"rtx_ssrc":rtx_ssrc,"streams":streams}})).await?;
                        awaiting_keyframe = true;
                        video.keyframe.store(true, Ordering::Release);
                        video.ready.store(true, Ordering::Release);
                    } else {
                        json_send(&mut ws, json!({"op":12,"d":{"audio_ssrc":audio_ssrc,"video_ssrc":0,"rtx_ssrc":0,"streams":[]}})).await?;
                        json_send(&mut ws, stream_sink_wants(&receivers)).await?;
                        next_sink_wants = now + SINK_WANTS_INTERVAL;
                        emit(StreamStatus::Ready);
                    }
                    announced = true;
                    deadline = None;
                }
                if !secure && announced {
                    announced = false;
                    awaiting_keyframe = true;
                    invalidate_stream(&mut video, &mut share_audio);
                    emit(StreamStatus::Securing);
                }
                if let Some(audio) = &audio {
                    // The loop woke late: the stream's audio restarts on a fresh clock.
                    // Queued video stays: it is intact, and dropping it broke the picture
                    // chain until a keyframe came (a stale clock only retimes it).
                    if now.saturating_duration_since(receive_tick) >= Duration::from_millis(80) {
                        mixer.clear();
                        sync.clear();
                    }
                    receive_tick = now;
                    if secure {
                        if let Some(frame) = mixer.pop_timed(&mut sync, now.into_std()) {
                            // A full call queue drops this frame rather than stalling the clock.
                            let _ = audio.try_send(frame);
                        }
                    } else {
                        mixer.clear();
                        sync.clear();
                    }
                }
                if !secure {
                    sync.clear();
                }
                sync.retain(|user, source, rate| dave.contains(user) && if rate == 48_000 {
                    mixer.user(source) == Some(user)
                } else {
                    receivers.owner(source) == Some(user)
                });
                if secure && decoder.is_some() {
                    stats.dropped(receive_stream_video(&mut receivers, &mut playout, &mut sync, &mut dave, None));
                } else if playout.clear() {
                    receivers.require_all_keyframes();
                }
                stats.dropped(playout.take_discarded());
                if secure && let Some(crypto) = encryption.as_mut() && let Some(socket) = &udp {
                    for (header, body) in receivers.nacks(audio_ssrc, now.into_std()) {
                        udp_failures.send(socket, &crypto.seal_rtcp(&header, &body)?, "Stream NACK send failed")?;
                    }
                }
                let stalled = decoder.as_ref().is_some_and(|decoder| watch.tick(&mut receivers, decoder, now));
                if secure && watch.lost() {
                    return Err("The stream's video stopped arriving whole");
                }
                if decoder.is_some() && now >= next_receive_stats {
                    let outcomes = receivers.take_stats();
                    let late = playout.take_late();
                    stats.late(late);
                    // Why pictures went missing, when any did: lost packets, pictures refused
                    // until a keyframe, late decodes, a video that moved in its numbering.
                    if outcomes.incomplete + outcomes.refused + outcomes.lost_packets + outcomes.restarts + late > 0 {
                        log::info!("Go Live receive (10 s): {} pictures complete, {} incomplete; packets {} repaired, {} lost, {} ignored, {} jumps; {} pictures waited for a keyframe, {late} decoded late",
                            outcomes.complete, outcomes.incomplete, outcomes.repaired, outcomes.lost_packets, outcomes.ignored, outcomes.restarts, outcomes.refused);
                    }
                    if secure && stalled {
                        log::warn!("Go Live video stalled in the last 10 s: {} video source(s) announced, {rejected_video} rejected video packets, {routed_video} routed packets ({} unknown SSRC, {} padding), {} incomplete pictures, {} complete before DAVE",
                            receivers.media_sources().count(),
                            outcomes.unknown_ssrc, outcomes.padding_packets, outcomes.incomplete, outcomes.complete);
                    }
                    rejected_video = 0;
                    routed_video = 0;
                    next_receive_stats = now + Duration::from_secs(10);
                }
                // A viewer's subscription lapses silently and video stops with no loss to
                // observe; refresh the sink wants while watching, and sooner while stalled.
                if secure && announced && video.is_none() && now >= next_sink_wants {
                    json_send(&mut ws, stream_sink_wants(&receivers)).await?;
                    next_sink_wants = now + if stalled { SINK_WANTS_STALLED_INTERVAL } else { SINK_WANTS_INTERVAL };
                }
                if secure && announced && video.is_none() && now >= next_receive_report {
                    receive_reports.retain(|source| receivers.has_source(source));
                    let (header, body) = receive_reports.report(audio_ssrc, now.into_std());
                    let crypto = encryption.as_mut().ok_or("Missing stream transport key")?;
                    let socket = udp.as_ref().ok_or("Missing stream UDP socket")?;
                    udp_failures.send(socket, &crypto.seal_rtcp(&header, &body)?, "Stream reception report failed")?;
                    next_receive_report = now + Duration::from_secs(1);
                }
                if secure && announced && video.is_none() && now >= next_transport_feedback {
                    let crypto = encryption.as_mut().ok_or("Missing stream transport key")?;
                    let socket = udp.as_ref().ok_or("Missing stream UDP socket")?;
                    // Bound feedback rate, datagram size and work per media-loop tick.
                    for _ in 0..2 {
                        let Some(report) = transport_feedback.report(audio_ssrc, now.into_std()) else {
                            break;
                        };
                        udp_failures.send(socket, &crypto.seal_rtcp(&report.header, &report.body)?, "Stream transport feedback failed")?;
                    }
                    next_transport_feedback = now + Duration::from_millis(100);
                }
                if secure && let Some(lost) = &lost && let Some(crypto) = encryption.as_mut() && let Some(socket) = &udp {
                    receivers.absorb(lost);
                    for media in receivers.take_keyframe_requests(now.into_std()) {
                        let (header, body) = pli(audio_ssrc, media);
                        udp_failures.send(socket, &crypto.seal_rtcp(&header, &body)?, "Stream RTCP send failed")?;
                        stats.keyframe_request();
                    }
                }
                if let Some(shared) = &mut share_audio
                    && let Some(video) = video.as_mut()
                    && let Some(source) = video.audio.as_mut()
                    && let Some(frame) = shared.next(source, video.audio_epoch.load(Ordering::Acquire), secure && video.ready.load(Ordering::Acquire), Instant::now())
                {
                    if !shared.speaking {
                        shared.encoder.reset_state().map_err(|_| "Stream audio encoder reset failed")?;
                        json_send(&mut ws, json!({"op":5,"d":{"speaking":2,"delay":0,"ssrc":audio_ssrc}})).await?;
                        shared.speaking = true;
                    }
                    let length = shared.encoder.encode_float(&frame, &mut audio_encoded).map_err(|_| "Stream audio encoding failed")?;
                    let data = dave.session.encrypt_opus(&audio_encoded[..length]).map_err(|_| "DAVE stream audio encryption failed")?.into_owned();
                    let header = crate::crypto::rtp_header(audio_sequence, audio_timestamp, audio_ssrc);
                    let crypto = encryption.as_mut().ok_or("Missing stream transport key")?;
                    let socket = udp.as_ref().ok_or("Missing stream UDP socket")?;
                    if udp_failures.send(socket, &crypto.seal_soundshare(&header, &data)?, "Stream audio UDP send failed")? {
                        sent_audio.captured((now - shared.age).into_std(), audio_timestamp);
                        sent_audio.sent(data.len());
                    }
                    audio_sequence = audio_sequence.wrapping_add(1);
                }
                if secure && announced && video.is_some() && now >= next_clock_report
                    && let Some(crypto) = encryption.as_mut() && let Some(socket) = &udp
                {
                    for (sent, ssrc) in [(&sent_audio, audio_ssrc), (&sent_video, video_ssrc)] {
                        if let Some((header, body)) = sent.report(ssrc, &clock, now.into_std()) {
                            udp_failures.send(socket, &crypto.seal_rtcp(&header, &body)?, "Stream clock report failed")?;
                            next_clock_report = now + crate::sent_clock::INTERVAL;
                        }
                    }
                }
                audio_timestamp = audio_timestamp.wrapping_add(960);
            }
            Some(next) = async {
                match swaps.as_mut() {
                    Some(swaps) => swaps.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                swap_video(&mut video, next, &mut _ready, &mut share_audio, &mut bwe, av1, &mut announced, &mut awaiting_keyframe)?;
            }
            frame = async {
                match video.as_mut() {
                    Some(video) => video.frames.recv().await,
                    None => std::future::pending().await,
                }
            }, if outgoing.is_empty() => {
                let Some(frame) = frame else {
                    // The capture being replaced closes its queue once its successor is queued.
                    if let Some(next) = swaps.as_mut().and_then(|swaps| swaps.try_recv().ok()) {
                        swap_video(&mut video, next, &mut _ready, &mut share_audio, &mut bwe, av1, &mut announced, &mut awaiting_keyframe)?;
                        continue;
                    }
                    // Capture ended; its reason was recorded before the queue closed.
                    let failure = video.as_ref().and_then(|video| video.failure.get().copied());
                    return Err(failure.unwrap_or("Screen capture stopped"));
                };
                if frame.data.len() > 2 * 1024 * 1024 {
                    return Err("Encoded stream frame exceeds the sharing limit");
                }
                let secure = announced && dave.ready && dave.session.is_ready() && !dave.transitioning() && encryption.is_some() && !discovering && video.as_ref().is_some_and(|video| video.ready.load(Ordering::Acquire));
                if !secure {
                    stats.dropped(1);
                    awaiting_keyframe = true;
                    invalidate_stream(&mut video, &mut share_audio);
                    continue;
                }
                if awaiting_keyframe && !frame.keyframe {
                    stats.dropped(1);
                    continue;
                }
                // A picture from before the server changed codec, or one NVIDIA's encoder
                // couldn't make in the codec picked, shows viewers nothing: not sent.
                if frame.av1 != av1 {
                    wrong_codec += 1;
                    if wrong_codec == 1 || wrong_codec.is_multiple_of(600) {
                        log::warn!("Go Live: {wrong_codec} picture(s) not in the codec Discord's server picked ({}) left out", if av1 { "AV1" } else { "H.264" });
                    }
                    continue;
                }
                let first = sequence;
                let packets = if frame.av1 {
                    let encrypted = dave.session.encrypt(davey::MediaType::VIDEO, davey::Codec::AV1, &frame.data).map_err(|_| "DAVE AV1 encryption failed")?;
                    crate::video_av1::packetize(&encrypted, &mut sequence, frame.timestamp, video_ssrc, crate::video::MAX_PAYLOAD)?
                } else {
                    let normalized = crate::video_sps::normalize(&frame.data)?;
                    let encrypted = dave.session.encrypt(davey::MediaType::VIDEO, davey::Codec::H264, &normalized).map_err(|_| "DAVE H264 encryption failed")?;
                    crate::video::packetize(&encrypted, &mut sequence, frame.timestamp, video_ssrc)?
                };
                video_timestamp = frame.timestamp;
                outgoing.queue(packets, Instant::now());
                sent_video.captured(frame.captured, frame.timestamp);
                outgoing_keyframe = frame.keyframe;
                stats.set_codec(if frame.av1 { Codec::Av1 } else { Codec::H264 });
                stats.frame();
                if frame.keyframe {
                    history.keyframe(first, Instant::now());
                    stats.keyframe();
                }
            }
            result = async {
                match &udp {
                    Some(socket) => socket.recv(&mut packet).await,
                    None => std::future::pending().await,
                }
            } => {
                let length = match result {
                    Ok(length) => length,
                    Err(error) if transient_receive(&error) => continue,
                    Err(_) => return Err("Stream UDP receive failed"),
                };
                let received_at = Instant::now().into_std();
                if discovering {
                    // A stray or duplicate datagram before the reply is not the reply.
                    let Ok((address, port)) = discovery(&packet[..length], audio_ssrc) else {
                        continue;
                    };
                    json_send(&mut ws, json!({"op":1,"d":{"protocol":"udp","data":{"address":address.to_string(),"port":port,"mode":MODE},"codecs":stream_codecs(video.is_some(),&watched,av1_offered)}})).await?;
                    discovering = false;
                    continue;
                }
                if length > MAX_PACKET {
                    continue;
                }
                if let Some(ms) = udp_ping.arrived(Instant::now(), &packet[..length]) {
                    receivers.set_round_trip(Duration::from_millis(ms.into()));
                    emit(StreamStatus::Ping(ms));
                    continue;
                }
                let Some(crypto) = &encryption else { continue };
                if let Some(video) = &video && let Some(feedback) = crypto.feedback(&packet[..length], video_ssrc) {
                    let now = Instant::now();
                    for arrivals in &feedback.arrivals {
                        bwe.arrivals(arrivals, now);
                    }
                    if let Some(remb) = feedback.bitrate {
                        bwe.remb(remb);
                    }
                    if announced && dave.ready && !dave.transitioning() && video.ready.load(Ordering::Acquire) {
                        bwe.receiver_report(feedback.loss, feedback.totals);
                        // Lost packets are resent (RTX); only a PLI, or a loss since the last
                        // keyframe that can't be resent, asks for a keyframe.
                        let missing = if rtx_ssrc != 0 {
                            history.request(&feedback.nacks, now)
                        } else {
                            !feedback.nacks.is_empty()
                        };
                        if feedback.keyframe || missing {
                            stats.keyframe_request();
                            if keyframes.request(now) {
                                video.keyframe.store(true, Ordering::Release);
                            }
                        }
                    }
                    continue;
                }
                if video.is_none() && let Some(control) = crypto.open_rtcp(&packet[..length]) {
                    let now = Instant::now().into_std();
                    for report in receive_reports.sender_reports(&control, now) {
                        sync.sender_report(report, now);
                    }
                    continue;
                }
                let Some(rtp) = crypto.open(&packet[..length]) else {
                    if decoder.is_some() && length >= 12 && Codec::of_payload(packet[1] & 0x7f).is_some() {
                        rejected_video += 1;
                    }
                    continue;
                };
                // Transport-wide feedback reports every authenticated arrival whatever the
                // DAVE state: a packet that arrived during an epoch change or re-announcement
                // still arrived, and reporting it missing looks like congestion to the
                // sender's bandwidth estimate (which then lowers the stream's quality).
                if video.is_none() && let Some(sequence) = rtp.transport_sequence {
                    transport_feedback.receive(sequence, received_at);
                }
                if !dave.ready {
                    continue;
                }
                // Authenticated network probes never reach media decoding.
                if rtp.payload_type == crate::crypto::PROBE_PAYLOAD_TYPE {
                    continue;
                }
                if rtp.payload_type == crate::crypto::OPUS_PAYLOAD_TYPE {
                    if audio.is_none() {
                        continue;
                    }
                    let Some(user) = mixer.user(rtp.ssrc) else { continue };
                    if !dave.contains(user) {
                        continue;
                    }
                    let Some(opus) = dave.decrypt(user, davey::MediaType::AUDIO, &rtp.payload) else {
                        continue;
                    };
                    mixer.push(rtp.ssrc, rtp.sequence, rtp.timestamp, opus, &mut sync, Instant::now().into_std());
                    continue;
                }
                if decoder.is_none() {
                    continue;
                }
                let Some(rtp) = stream_video_packet(&mut receivers, rtp) else { continue };
                routed_video += 1;
                if receivers.has_source(rtp.ssrc) {
                    stats.bytes(length);
                    // A repair doesn't undo the loss it repairs, and the number it carries
                    // says nothing about the packets between.
                    if !rtp.recovered {
                        receive_reports.receive(rtp.ssrc, rtp.sequence, rtp.timestamp, received_at);
                        if !rtp.payload.is_empty() {
                            watch.packet(Instant::now());
                        }
                    }
                }
                let first = receivers.receive(rtp);
                stats.dropped(receive_stream_video(&mut receivers, &mut playout, &mut sync, &mut dave, first));
            }
            event = ws.next() => {
                let event = match event {
                    // A server restart, a crash (4015) or a closure without a code keeps
                    // the stream session; the voice-range codes end it.
                    Some(Ok(Message::Close(frame))) => match frame.map(|frame| u16::from(frame.code)) {
                        Some(code) if !resumable_close(code) => {
                            log::info!("stream: Discord closed the connection ({code})");
                            return Err("Discord stream connection closed");
                        }
                        _ => {
                            reconnect = Some("Discord stream connection closed");
                            continue;
                        }
                    },
                    Some(Ok(event)) => event,
                    _ => {
                        reconnect = Some("Discord stream connection lost");
                        continue;
                    }
                };
                if signal_window.elapsed() > Duration::from_secs(1) {
                    signal_window = Instant::now();
                    signal_count = 0;
                }
                signal_count += 1;
                if signal_count > 256 {
                    return Err("Stream signaling exceeded the bounded processing rate");
                }
                match event {
                    Message::Text(text) => {
                        let mut event: Value = serde_json::from_str(&text).map_err(|_| "Invalid stream JSON")?;
                        if let Some(seq) = event["seq"].as_i64() {
                            seq_ack = seq;
                        }
                        let op = number(&event, "op")?;
                        let data = &mut event["d"];
                        match op {
                            8 => {
                                let interval = data["heartbeat_interval"].as_f64().filter(|v| v.is_finite() && *v >= 100. && *v <= 120_000.).ok_or("Invalid stream heartbeat")? as u64;
                                heartbeat_ms = Some(interval.min(5000));
                                heartbeat_at = Instant::now();
                            }
                            6 => {
                                let nonce = data["t"].as_u64();
                                if acknowledges(awaiting_ack, missed_acks, nonce) {
                                    if nonce == awaiting_ack && !udp_ping.fresh(Instant::now()) {
                                        let rtt = Instant::now().saturating_duration_since(heartbeat_sent);
                                        receivers.set_round_trip(rtt);
                                        emit(StreamStatus::Ping(u32::try_from(rtt.as_millis()).unwrap_or(u32::MAX)));
                                    }
                                    awaiting_ack = None;
                                    missed_acks = 0;
                                    // A healthy resumed socket renews the resume budget.
                                    if !resuming {
                                        resume_attempts = 0;
                                    }
                                }
                            }
                            // Resumed: everything else carries on as it was.
                            9 => {
                                if !resuming {
                                    return Err("Unexpected stream resumption");
                                }
                                log::info!("stream: resumed");
                                resuming = false;
                                deadline = None;
                            }
                            2 => {
                                if udp.is_some() {
                                    return Err("Unexpected stream transport replacement");
                                }
                                audio_ssrc = u32::try_from(number(data, "ssrc")?).ok().filter(|ssrc| *ssrc != 0).ok_or("Invalid stream SSRC")?;
                                if video.is_some() {
                                    let stream = data["streams"].as_array().and_then(|v| v.first()).ok_or("Discord did not assign a stream SSRC")?;
                                    video_ssrc = u32::try_from(number(stream, "ssrc")?).map_err(|_| "Invalid stream video SSRC")?;
                                    rtx_ssrc = stream.get("rtx_ssrc").map(|value| value.as_u64().and_then(|value| u32::try_from(value).ok()).ok_or("Invalid stream retransmission SSRC")).transpose()?.unwrap_or(0);
                                    if video_ssrc == 0 || video_ssrc == audio_ssrc || (rtx_ssrc != 0 && (rtx_ssrc == video_ssrc || rtx_ssrc == audio_ssrc)) {
                                        return Err("Invalid stream video SSRC assignment");
                                    }
                                }
                                let address: IpAddr = data["ip"].as_str().ok_or("Missing stream server address")?.parse().map_err(|_| "Invalid stream server address")?;
                                if !public_ip(address) && !(cfg!(test) && allow_loopback && address.is_loopback()) {
                                    return Err("Stream server advertised a nonpublic address");
                                }
                                let port = u16::try_from(number(data, "port")?).ok().filter(|port| *port > 0).ok_or("Invalid stream server port")?;
                                if !data["modes"].as_array().is_some_and(|m| m.iter().any(|mode| mode.as_str() == Some(MODE))) {
                                    return Err("Required stream transport encryption is unavailable");
                                }
                                let socket = UdpSocket::bind(if address.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await.map_err(|_| "Could not bind stream UDP socket")?;
                                enlarge_buffers(&socket);
                                socket.connect(SocketAddr::new(address, port)).await.map_err(|_| "Could not connect stream UDP socket")?;
                                crate::transport::send_preamble(&socket, address).await;
                                socket.send(&discovery_request(audio_ssrc)).await.map_err(|_| "Stream UDP discovery failed")?;
                                udp = Some(socket);
                                discovering = true;
                                discovery_deadline = Instant::now() + Duration::from_secs(8);
                                next_discovery_probe = Instant::now() + crate::transport::DISCOVERY_RETRY;
                                emit(StreamStatus::Discovering);
                            }
                            4 => {
                                if encryption.is_some() || udp.is_none() || discovering {
                                    return Err("Unexpected stream session description");
                                }
                                av1 = picked_codec(data, &offered)? == Codec::Av1;
                                if let Some(video) = &video {
                                    video.av1.store(av1, Ordering::Release);
                                }
                                if data["mode"].as_str() != Some(MODE) {
                                    return Err("Required stream transport encryption is unavailable");
                                }
                                match data["dave_protocol_version"].as_u64() {
                                    Some(1) => {}
                                    // (The viewer is asked, and may connect again.)
                                    Some(0) | None => dave.enter_transport_only().map_err(|_| NOT_END_TO_END)?,
                                    Some(_) => return Err("Unsupported stream DAVE version"),
                                }
                                let values = data["secret_key"].take();
                                let values = values.as_array().ok_or("Missing stream transport key")?;
                                if values.len() != 32 {
                                    return Err("Invalid stream transport key");
                                }
                                let mut key = Zeroizing::new([0; 32]);
                                for (out, value) in key.iter_mut().zip(values) {
                                    *out = value.as_u64().and_then(|value| u8::try_from(value).ok()).ok_or("Invalid stream transport key")?;
                                }
                                encryption = Some(Encryption::new(&key));
                                secured_at = Some(Instant::now());
                                if !dave.transport_only() {
                                    send(&mut ws, Message::Binary(dave.key_package()?.into())).await?;
                                }
                                emit(StreamStatus::Securing);
                            }
                            14 => {
                                if encryption.is_none() {
                                    return Err("Stream codec update preceded session description");
                                }
                                if data.get("video_codec").is_some() {
                                    // (A watched stream's packets say themselves what they are.)
                                    let picked = picked_codec(data, &offered)? == Codec::Av1;
                                    if picked != av1 {
                                        // The encoder opens again in the new codec; its first
                                        // picture is a keyframe.
                                        av1 = picked;
                                        if let Some(video) = &video {
                                            video.av1.store(av1, Ordering::Release);
                                            video.keyframe.store(true, Ordering::Release);
                                        }
                                    }
                                }
                            }
                            11 => {
                                let ids = data["user_ids"].as_array().ok_or("Missing stream participants")?;
                                if ids.len() > crate::crypto::MAX_PARTICIPANTS {
                                    return Err("Too many stream participants");
                                }
                                let ids = ids.iter().map(|value| value.as_str().and_then(|value| value.parse().ok()).filter(|id| *id != 0).ok_or("Malformed stream participant")).collect::<Result<Vec<_>, _>>()?;
                                let was_ready = dave.ready;
                                if dave.connect(&ids)? {
                                    if was_ready {
                                        dave.ready = true;
                                    } else {
                                        deadline = Some(Instant::now() + Duration::from_secs(90));
                                        announced = false;
                                        awaiting_keyframe = true;
                                        invalidate_stream(&mut video, &mut share_audio);
                                    }
                                }
                                for (op, user, data) in early.joined(&dave) {
                                    if announce_media(op, user, &data, &mut receivers, decoder.as_ref(), audio.is_some().then_some(&mut mixer))? {
                                        next_sink_wants = Instant::now();
                                    }
                                }
                            }
                            5 | 12 => {
                                let user = id(data, "user_id")?;
                                if user == credentials.user {
                                    continue;
                                }
                                if !dave.contains(user) {
                                    if decoder.is_some() {
                                        early.keep(op, user, data.take());
                                    }
                                } else if announce_media(op, user, data, &mut receivers, decoder.as_ref(), audio.is_some().then_some(&mut mixer))? {
                                    next_sink_wants = Instant::now();
                                }
                            }
                            13 => {
                                let user = id(data, "user_id")?;
                                early.forget(user);
                                receivers.remove(user);
                                if let Some(decoder) = decoder.as_ref() {
                                    remove_decoder(decoder, user);
                                }
                                mixer.remove(user);
                                let was_group_member = dave.is_group_member(user);
                                let was_ready = dave.ready;
                                if dave.disconnect(user)? {
                                    if dave.alone() {
                                        announced = false;
                                        awaiting_keyframe = true;
                                        invalidate_stream(&mut video, &mut share_audio);
                                        dave.enter_sole_member_waiting()?;
                                        deadline = None;
                                    } else if was_group_member {
                                        deadline = Some(Instant::now() + Duration::from_secs(30));
                                        announced = false;
                                        awaiting_keyframe = true;
                                        invalidate_stream(&mut video, &mut share_audio);
                                    } else if was_ready {
                                        dave.ready = true;
                                        deadline = None;
                                    }
                                }
                            }
                            // (Without DAVE there is no group to change.)
                            21 | 24 if dave.transport_only() => {
                                if number(data, "protocol_version")? != 0 {
                                    return Err(END_TO_END_NOW);
                                }
                                if op == 21 && transition(data)? != 0 {
                                    json_send(&mut ws, json!({"op":23,"d":{"transition_id":transition(data)?}})).await?;
                                }
                            }
                            22 if dave.transport_only() => {}
                            21 => {
                                if number(data, "protocol_version")? != 1 {
                                    return Err(NO_LONGER_END_TO_END);
                                }
                                announced = false;
                                awaiting_keyframe = true;
                                invalidate_stream(&mut video, &mut share_audio);
                                let id = transition(data)?;
                                dave.prepare_protocol(id);
                                if id == 0 {
                                    if dave.session.is_ready() {
                                        dave.execute(0)?;
                                    } else if dave.alone() {
                                        dave.enter_sole_member_waiting()?;
                                        deadline = None;
                                    } else {
                                        dave.pending_protocol = None;
                                        dave.ready = false;
                                    }
                                } else {
                                    json_send(&mut ws, json!({"op":23,"d":{"transition_id":id}})).await?;
                                }
                            }
                            22 => dave.execute(transition(data)?)?,
                            24 => {
                                if number(data, "protocol_version")? != 1 {
                                    return Err("Unsupported stream DAVE version");
                                }
                                if number(data, "epoch")? == 1 {
                                    announced = false;
                                    awaiting_keyframe = true;
                                    invalidate_stream(&mut video, &mut share_audio);
                                    dave.reinitialize()?;
                                    send(&mut ws, Message::Binary(dave.key_package()?.into())).await?;
                                }
                            }
                            // Watching a stream receives signaling the sender never does; unknown
                            // opcodes are ignored under the bounded rate above, never fatal.
                            _ => {}
                        }
                    }
                    Message::Binary(bytes) => {
                        if bytes.len() < 3 {
                            return Err("Truncated stream DAVE signaling");
                        }
                        seq_ack = i64::from(u16::from_be_bytes([bytes[0], bytes[1]]));
                        // Group messages mean nothing without a group.
                        if dave.transport_only() {
                            continue;
                        }
                        match bytes[2] {
                            25 => dave.session.set_external_sender(&bytes[3..]).map_err(|_| "Stream DAVE external sender validation failed")?,
                            27 => {
                                if let Some(response) = dave.proposals(&bytes[3..])? {
                                    send(&mut ws, Message::Binary(response.into())).await?;
                                }
                            }
                            29 | 30 => {
                                announced = false;
                                awaiting_keyframe = true;
                                invalidate_stream(&mut video, &mut share_audio);
                                match dave.group_changed(bytes[2], &bytes[3..]) {
                                    Ok(id) => {
                                        if id != 0 {
                                            json_send(&mut ws, json!({"op":23,"d":{"transition_id":id}})).await?;
                                        }
                                    }
                                    Err(_) => {
                                        if bytes.len() < 5 {
                                            return Err("Truncated stream DAVE transition");
                                        }
                                        let id = u16::from_be_bytes([bytes[3], bytes[4]]);
                                        json_send(&mut ws, json!({"op":31,"d":{"transition_id":id}})).await?;
                                        dave.reset()?;
                                        send(&mut ws, Message::Binary(dave.key_package()?.into())).await?;
                                    }
                                }
                            }
                            _ => return Err("Unsupported stream DAVE opcode"),
                        }
                    }
                    Message::Ping(data) => send(&mut ws, Message::Pong(data)).await?,
                    // (Codes a new connection would only get again are named.)
                    Message::Close(Some(frame)) if matches!(u16::from(frame.code), 4004 | 4012 | 4016 | 4017 | 4020) => {
                        return Err(crate::transport::close_reason(u16::from(frame.code)));
                    }
                    Message::Close(_) => return Err("Discord stream connection closed"),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
