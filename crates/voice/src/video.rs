// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/video.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: none apart from the header.
//! Small Annex-B H.264 packetizer for a single Go Live video stream.
use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

const MTU: usize = 1200;
const RTP_HEADER: usize = 12;
// XChaCha20-Poly1305 tag plus the rtpsize nonce trailer.
const TRANSPORT_OVERHEAD: usize = 20;
/// The header extensions on every video packet (crypto.rs `seal_video`): the four-byte
/// preamble and at most 12 bytes of elements. Discord's `max_packet_size: 1200` counts them.
const EXTENSIONS: usize = 16;
/// A packet's bytes on the wire besides its payload.
pub(crate) const WIRE_OVERHEAD: usize = RTP_HEADER + EXTENSIONS + TRANSPORT_OVERHEAD;
// Reserve the original sequence number added by RFC 4588 retransmission.
pub(crate) const MAX_PAYLOAD: usize = MTU - WIRE_OVERHEAD - 2;
pub(crate) const MAX_FRAGMENTS: usize = 2048;
const MAX_DAVE_FRAME: usize = 2 * 1024 * 1024 + 64 * 1024;

/// The RTP header of a padding packet on the retransmission SSRC (probes and the minimum
/// send rate's fill while no video packet is in [`History`] to resend; the padding bit is set
/// where it is sealed), with the payload type of the codec's retransmissions.
pub(crate) fn padding_header(sequence: u16, timestamp: u32, ssrc: u32, payload_type: u8) -> [u8; RTP_HEADER] {
    let mut header = [0u8; RTP_HEADER];
    header[0] = 0x80;
    header[1] = payload_type;
    header[2..4].copy_from_slice(&sequence.to_be_bytes());
    header[4..8].copy_from_slice(&timestamp.to_be_bytes());
    header[8..12].copy_from_slice(&ssrc.to_be_bytes());
    header
}

pub(crate) struct Packet {
    pub header: [u8; RTP_HEADER],
    pub payload: Vec<u8>,
}

/// The pacer drains at one and a half times the encoder target: an average frame leaves well
/// within its frame interval and a keyframe over a few tens of milliseconds, with room for
/// resends (which share the budget), but nothing goes out in a burst a home uplink drops.
/// Discord's client was measured pacing at about 1.25x. At libwebrtc's 2.5x, a 1080p240
/// stream at 15 Mbit/s went out at up to 37 Mbit/s and lost close to half its packets in a
/// second, after which the rate control held it a third lower for minutes.
const PACING_FACTOR: f64 = 1.5;
/// Longest sleep the pacer accounts for. A coarse OS timer (Windows' 15.6 ms default tick)
/// or a delayed task sends proportionally more on its next wake instead of losing frames.
const MAX_CATCH_UP: Duration = Duration::from_millis(100);
/// Budget a fresh access unit may send before the first pacing sleep.
const INITIAL_BURST: f64 = (4 * MTU) as f64;

/// One bounded access unit, paced by elapsed time against the encoder target.
pub(crate) struct Pacer {
    packets: std::vec::IntoIter<Packet>,
    credit: f64,
    repair_credit: f64,
    updated: Instant,
    progress: Instant,
    pub deadline: Instant,
}
impl Pacer {
    pub fn new() -> Self {
        Self {
            packets: Vec::new().into_iter(),
            credit: INITIAL_BURST,
            repair_credit: 0.0,
            updated: Instant::now(),
            progress: Instant::now(),
            deadline: Instant::now(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.packets.len() == 0
    }
    pub fn clear(&mut self) {
        self.packets = Vec::new().into_iter();
    }
    pub fn stale(&self, now: Instant) -> bool {
        !self.is_empty() && now.duration_since(self.progress) >= Duration::from_millis(500)
    }
    pub fn queue(&mut self, packets: Vec<Packet>, now: Instant) {
        // Idle time is not banked into a burst; only the small initial allowance carries over.
        self.credit = self.credit.min(INITIAL_BURST);
        self.updated = now;
        self.packets = packets.into_iter();
        self.deadline = now;
        self.progress = now;
    }
    fn refill(&mut self, now: Instant, bitrate: u32) {
        let elapsed = now
            .saturating_duration_since(self.updated)
            .min(MAX_CATCH_UP)
            .as_secs_f64();
        self.updated = now;
        let target = f64::from(bitrate) / 8.0;
        let added = elapsed * target * PACING_FACTOR;
        // Keep a 5 ms bucket on precise timers; a longer wake may spend what it accrued.
        let limit = (target * PACING_FACTOR * 0.005)
            .max(INITIAL_BURST)
            .max(added);
        self.credit = (self.credit + added).min(limit);
        self.repair_credit = (self.repair_credit + elapsed * target * 0.20).min((2 * MTU) as f64);
    }
    pub fn allow_repair(&mut self, now: Instant, bitrate: u32) -> bool {
        self.refill(now, bitrate);
        if self.credit < MTU as f64 || self.repair_credit < MTU as f64 {
            return false;
        }
        self.credit -= MTU as f64;
        self.repair_credit -= MTU as f64;
        true
    }
    pub fn next_batch(&mut self, now: Instant, bitrate: u32) -> impl Iterator<Item = Packet> + '_ {
        self.refill(now, bitrate);
        let mut count = 0;
        let mut shortfall = 0.0;
        for packet in self.packets.as_slice() {
            let bytes = (WIRE_OVERHEAD + packet.payload.len()) as f64;
            if bytes > self.credit {
                shortfall = bytes - self.credit;
                break;
            }
            self.credit -= bytes;
            count += 1;
        }
        // Sleep until the next media packet, or else a pending repair, is affordable.
        let target = f64::from(bitrate.max(1)) / 8.0;
        let wait = if count < self.packets.len() {
            shortfall / (target * PACING_FACTOR)
        } else {
            ((MTU as f64 - self.repair_credit) / (target * 0.20))
                .max((MTU as f64 - self.credit) / (target * PACING_FACTOR))
                .max(0.0)
        };
        self.deadline = now + Duration::from_secs_f64(wait.min(0.1)).max(Duration::from_millis(1));
        // A large IDR at a reduced bitrate needs time to drain. Only a lack of
        // progress expires it, otherwise every replacement IDR could be cut off too.
        if count > 0 {
            self.progress = now;
        }
        self.packets.by_ref().take(count)
    }
}

/// The least time between two keyframes made for viewers' requests. A viewer whose decoder
/// can't keep up, or can't decode the stream at all, asks again every second however many
/// keyframes come, and each keyframe costs many pictures' bits, so the pictures around it go
/// soft: at most one a second, as WebRTC senders bound PLI and FIR. A request in between is
/// kept for when the second is up, not dropped (another viewer may be waiting on it).
pub(crate) const KEYFRAME_INTERVAL: Duration = Duration::from_secs(1);

/// Viewers' requests for a keyframe (PLI, or a lost packet nothing can resend), at most one
/// keyframe each [`KEYFRAME_INTERVAL`].
pub(crate) struct KeyframeGate {
    next: Instant,
    owed: bool,
}
impl KeyframeGate {
    pub fn new(now: Instant) -> Self {
        Self {
            next: now,
            owed: false,
        }
    }
    /// A viewer asked for a keyframe: `true` if the encoder should make one now; otherwise
    /// it's owed for when the interval since the last one is up.
    pub fn request(&mut self, now: Instant) -> bool {
        if now >= self.next {
            self.next = now + KEYFRAME_INTERVAL;
            self.owed = false;
            true
        } else {
            self.owed = true;
            false
        }
    }
    /// `true`, once, when an owed keyframe's interval is up and the encoder should make it.
    pub fn due(&mut self, now: Instant) -> bool {
        if !self.owed || now < self.next {
            return false;
        }
        self.owed = false;
        self.next = now + KEYFRAME_INTERVAL;
        true
    }
}

const HISTORY_PACKETS: usize = 2048;
const HISTORY_BYTES: usize = 2 * 1024 * 1024;
const HISTORY_AGE: Duration = Duration::from_secs(1);
/// How long the newest keyframe's first sequence number says which lost packets it made
/// moot: far longer than any resend request takes to arrive, far shorter than the time
/// sequence numbers take to come round (half of them at 9 Mbit/s is over half a minute).
const KEYFRAME_MEMORY: Duration = Duration::from_secs(10);
struct Sent {
    packet: Packet,
    at: Instant,
    retries: u8,
    last_retry: Option<Instant>,
}
impl Sent {
    fn bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.packet.payload.capacity()
    }
}

/// DAVE ciphertext only, cleared across every encryption transition.
#[derive(Default)]
pub(crate) struct History {
    packets: VecDeque<Sent>,
    bytes: usize,
    pending: VecDeque<u16>,
    /// The first sequence number of the newest keyframe sent, and when (kept across clears).
    keyframe: Option<(u16, Instant)>,
}
impl History {
    /// A keyframe whose first packet has sequence number `first` was queued: a packet lost
    /// before it needs no other keyframe.
    pub fn keyframe(&mut self, first: u16, now: Instant) {
        self.keyframe = Some((first, now));
    }
    /// `sequence` was sent before the newest keyframe, which replaces what it carried.
    fn superseded(&self, sequence: u16, now: Instant) -> bool {
        self.keyframe.is_some_and(|(first, at)| {
            let behind = first.wrapping_sub(sequence);
            now.duration_since(at) < KEYFRAME_MEMORY && behind != 0 && behind < 1 << 15
        })
    }
    pub fn clear(&mut self) {
        self.packets.clear();
        self.pending.clear();
        self.bytes = 0;
    }
    pub fn expire(&mut self, now: Instant) {
        while self
            .packets
            .front()
            .is_some_and(|sent| now.duration_since(sent.at) >= HISTORY_AGE)
        {
            self.bytes -= self.packets.pop_front().unwrap().bytes();
        }
        if self.packets.is_empty() {
            self.pending.clear();
        }
    }
    pub fn remember(&mut self, packet: Packet, now: Instant) {
        self.expire(now);
        let sent = Sent {
            packet,
            at: now,
            retries: 0,
            last_retry: None,
        };
        let bytes = sent.bytes();
        if bytes > HISTORY_BYTES {
            return;
        }
        while self.packets.len() >= HISTORY_PACKETS || self.bytes + bytes > HISTORY_BYTES {
            self.bytes -= self.packets.pop_front().unwrap().bytes();
        }
        self.bytes += bytes;
        self.packets.push_back(sent);
    }
    /// Queue the packets a NACK asks for again (RTX), each at most twice. `true` when one of
    /// them can't be resent (it left the history, or was resent twice already) and was sent
    /// after the newest keyframe: only a keyframe repairs that. A packet from before the
    /// newest keyframe doesn't: the receiver's NACKs for it go on until that keyframe reaches
    /// it, and each would otherwise ask for one more.
    pub fn request(&mut self, sequences: &[u16], now: Instant) -> bool {
        self.expire(now);
        let mut missing = false;
        for &seq in sequences.iter().take(128) {
            let Some(sent) = self
                .packets
                .iter()
                .find(|sent| sent.packet.header[2..4] == seq.to_be_bytes())
            else {
                missing |= !self.superseded(seq, now);
                continue;
            };
            if sent.retries >= 2 {
                missing |= !self.superseded(seq, now);
                continue;
            }
            if self.pending.len() < 128
                && !self.pending.contains(&seq)
                && sent
                    .last_retry
                    .is_none_or(|at| now.duration_since(at) >= Duration::from_millis(50))
            {
                self.pending.push_back(seq);
            }
        }
        missing
    }
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }
    pub fn repair(&mut self, ssrc: u32, sequence: &mut u16, now: Instant) -> Option<Packet> {
        self.expire(now);
        if ssrc == 0 {
            return None;
        }
        // Drain stale requests in this bounded pass, rather than charging an MTU
        // of repair budget for each one and blocking newer useful retransmissions.
        while let Some(seq) = self.pending.pop_front() {
            let Some(sent) = self
                .packets
                .iter_mut()
                .find(|sent| sent.packet.header[2..4] == seq.to_be_bytes())
            else {
                continue;
            };
            if sent.retries >= 2 {
                continue;
            }
            sent.retries += 1;
            sent.last_retry = Some(now);
            return Some(rtx(&sent.packet, ssrc, sequence));
        }
        None
    }
    /// The latest packet sent, again on the retransmission SSRC, as a probe's or the minimum
    /// send rate's padding (libwebrtc's payload padding, which Discord's client sends): a
    /// receiver that has it already drops the copy. `None` with nothing sent in the last
    /// [`HISTORY_AGE`]. Resends for NACKs are counted apart.
    pub fn padding(&mut self, ssrc: u32, sequence: &mut u16, now: Instant) -> Option<Packet> {
        self.expire(now);
        if ssrc == 0 {
            return None;
        }
        Some(rtx(&self.packets.back()?.packet, ssrc, sequence))
    }
}

/// `packet` as RFC 4588 retransmission: on `ssrc` at the next of its `sequence` numbers,
/// the original sequence number before the payload. Each codec's retransmissions use the
/// payload type after its own (H.264 101 and 102, AV1 105 and 106).
fn rtx(packet: &Packet, ssrc: u32, sequence: &mut u16) -> Packet {
    let mut header = packet.header;
    header[1] = (header[1] & 0x80) | ((header[1] & 0x7f) + 1);
    header[2..4].copy_from_slice(&sequence.to_be_bytes());
    header[8..12].copy_from_slice(&ssrc.to_be_bytes());
    *sequence = sequence.wrapping_add(1);
    let mut payload = Vec::with_capacity(packet.payload.len() + 2);
    payload.extend_from_slice(&packet.header[2..4]);
    payload.extend_from_slice(&packet.payload);
    Packet { header, payload }
}

/// Packetize an already DAVE-encrypted Annex-B H.264 frame as RFC 6184 NAL/FU-A RTP.
pub(crate) fn packetize(
    frame: &[u8],
    sequence: &mut u16,
    timestamp: u32,
    ssrc: u32,
) -> Result<Vec<Packet>, &'static str> {
    if frame.len() > MAX_DAVE_FRAME {
        return Err("DAVE H264 frame exceeds the sharing limit");
    }
    let nalus = nalus(frame)?;
    let mut packets = Vec::new();
    for (index, nalu) in nalus.iter().enumerate() {
        if nalu.is_empty() {
            continue;
        }
        let last_nalu = index + 1 == nalus.len();
        if nalu.len() <= MAX_PAYLOAD {
            push(
                &mut packets,
                sequence,
                timestamp,
                ssrc,
                nalu.to_vec(),
                last_nalu,
            )?;
            continue;
        }
        if nalu.len() < 2 {
            return Err("Invalid H264 NAL unit");
        }
        let indicator = (nalu[0] & 0xe0) | 28;
        let kind = nalu[0] & 0x1f;
        let mut offset = 1;
        while offset < nalu.len() {
            let take = (nalu.len() - offset).min(MAX_PAYLOAD - 2);
            let mut payload = Vec::with_capacity(take + 2);
            payload.push(indicator);
            payload.push(
                kind | if offset == 1 { 0x80 } else { 0 }
                    | if offset + take == nalu.len() { 0x40 } else { 0 },
            );
            payload.extend_from_slice(&nalu[offset..offset + take]);
            let last = last_nalu && offset + take == nalu.len();
            push(&mut packets, sequence, timestamp, ssrc, payload, last)?;
            offset += take;
        }
    }
    if packets.is_empty() {
        return Err("H264 frame has no NAL units");
    }
    Ok(packets)
}

pub(crate) fn validate_source(frame: &[u8]) -> Result<(), &'static str> {
    if frame.len() > 2 * 1024 * 1024 {
        return Err("H264 frame exceeds the sharing limit");
    }
    nalus(frame).map(|_| ())
}

fn push(
    packets: &mut Vec<Packet>,
    sequence: &mut u16,
    timestamp: u32,
    ssrc: u32,
    payload: Vec<u8>,
    marker: bool,
) -> Result<(), &'static str> {
    if packets.len() == MAX_FRAGMENTS {
        return Err("H264 frame exceeds fragment limit");
    }
    let mut header = [0; RTP_HEADER];
    header[0] = 0x80;
    header[1] = 101 | u8::from(marker) << 7;
    header[2..4].copy_from_slice(&sequence.to_be_bytes());
    header[4..8].copy_from_slice(&timestamp.to_be_bytes());
    header[8..12].copy_from_slice(&ssrc.to_be_bytes());
    *sequence = sequence.wrapping_add(1);
    packets.push(Packet { header, payload });
    Ok(())
}

fn nalus(frame: &[u8]) -> Result<Vec<&[u8]>, &'static str> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= frame.len() {
        let size = if frame[at..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if frame[at..].starts_with(&[0, 0, 1]) {
            3
        } else {
            at += 1;
            continue;
        };
        if starts.len() == MAX_FRAGMENTS {
            return Err("H264 frame exceeds fragment limit");
        }
        starts.push((at, size));
        at += size;
    }
    if starts.is_empty() || starts[0].0 != 0 {
        return Err("H264 frame is not Annex-B");
    }
    let mut out = Vec::with_capacity(starts.len());
    for (index, (start, size)) in starts.iter().enumerate() {
        let end = starts.get(index + 1).map_or(frame.len(), |next| next.0);
        if start + size >= end {
            return Err("H264 frame contains an empty NAL unit");
        }
        out.push(&frame[start + size..end]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{crypto::Dave, test_mls::Delivery};

    /// A viewer whose decoder can't keep up asks for a keyframe every 100 ms for five
    /// seconds (the log's viewers asked every second, for hours): five keyframes, one a
    /// second, where the half-second throttle before made one for every second request.
    /// A request inside the second is kept and honoured when it's up.
    #[test]
    fn keyframe_requests_get_at_most_one_keyframe_a_second() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut gate = KeyframeGate::new(start);
        let made: Vec<u64> = (0..5000)
            .step_by(100)
            .filter(|&ms| gate.request(at(ms)))
            .collect();
        assert_eq!(made, [0, 1000, 2000, 3000, 4000]);
        // One request 300 ms after a keyframe: owed, made when the second is up, once.
        let mut gate = KeyframeGate::new(start);
        assert!(gate.request(at(0)));
        assert!(!gate.request(at(300)));
        assert!(!gate.due(at(999)));
        assert!(gate.due(at(1000)));
        assert!(!gate.due(at(1100)));
        assert!(
            !gate.request(at(1500)),
            "the owed keyframe started the next second"
        );
        assert!(gate.due(at(2000)));
        // Nothing owed, nothing due.
        assert!(!KeyframeGate::new(start).due(at(5000)));
    }

    /// A packet one byte of payload long, with sequence number `sequence`.
    fn packet(sequence: u16) -> Packet {
        let mut next = sequence;
        packetize(&[0, 0, 0, 1, 0x41, 7], &mut next, 0, 11)
            .unwrap()
            .pop()
            .unwrap()
    }

    /// The receiver goes on asking for a packet lost before a keyframe until that keyframe
    /// reaches it, 20 times a second; nothing can resend it (it left the history), and the
    /// keyframe already replaces it. Before, each of those NACKs was one more keyframe
    /// request. A packet lost after the keyframe is resent (RTX), twice at most, and only
    /// then needs a keyframe; so does one nothing remembers.
    #[test]
    fn a_lost_packet_is_resent_and_one_before_the_last_keyframe_asks_for_nothing() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut history = History::default();
        let mut rtx = 0u16;
        for sequence in 900..1000 {
            history.remember(packet(sequence), start);
        }
        // A keyframe from 1000 on, a second and a half later: 900..1000 are forgotten.
        for sequence in 1000..1010 {
            history.remember(packet(sequence), at(1500));
        }
        history.keyframe(1000, at(1500));
        // 1005, lost after it: resent twice, then a keyframe.
        assert!(!history.request(&[1005], at(1600)));
        assert!(history.repair(42, &mut rtx, at(1600)).is_some());
        assert!(!history.request(&[1005], at(1700)));
        assert!(history.repair(42, &mut rtx, at(1700)).is_some());
        assert!(
            history.request(&[1005], at(1800)),
            "resent twice and still lost"
        );
        // Unknown and after the keyframe: only a keyframe repairs it.
        assert!(history.request(&[1200], at(1800)));
        // 990, lost before it, asked for 20 times a second for two seconds.
        let requests = (1800..3800)
            .step_by(50)
            .filter(|&ms| history.request(&[990], at(ms)))
            .count();
        assert_eq!(requests, 0, "a loss before the keyframe asked for one");
        assert!(!history.has_pending());
        // Across the sequence numbers' wrap: 65530 came before a keyframe at 10.
        history.keyframe(10, at(4000));
        assert!(!history.request(&[65530], at(4000)));
        assert!(history.request(&[20], at(4000)));
        // A keyframe long ago says nothing about sequence numbers that came round since.
        assert!(history.request(&[65530], at(4000) + KEYFRAME_MEMORY));
        // Clearing the history (a key change) forgets packets, not the keyframe.
        history.keyframe(5000, at(15_000));
        history.clear();
        assert!(!history.request(&[4999], at(15_000)));
        assert!(history.request(&[5001], at(15_000)));
    }

    /// Padding resends the latest packet as RTX (original sequence number first, the
    /// retransmission payload type) without using up its resends for NACKs, and there is
    /// none once nothing was sent for a second.
    #[test]
    fn padding_resends_the_latest_packet_apart_from_nack_resends() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut history = History::default();
        let mut rtx = 7u16;
        history.remember(packet(1000), start);
        history.remember(packet(1001), start);
        for _ in 0..3 {
            let copy = history.padding(42, &mut rtx, at(10)).unwrap();
            assert_eq!(copy.payload[..2], 1001u16.to_be_bytes());
            assert_eq!(copy.payload[2..], packet(1001).payload[..]);
            assert_eq!(copy.header[1] & 0x7f, (packet(1001).header[1] & 0x7f) + 1);
            assert_eq!(copy.header[8..12], 42u32.to_be_bytes());
        }
        assert_eq!(rtx, 10);
        assert!(!history.request(&[1001], at(20)));
        assert!(history.repair(42, &mut rtx, at(20)).is_some());
        assert!(history.padding(0, &mut rtx, at(30)).is_none());
        assert!(history.padding(42, &mut rtx, at(1000)).is_none());
    }

    /// The log's stream for ten seconds, as the stream's loop handles feedback: one viewer's
    /// PLI every second, a second viewer's every 300 ms, and the server's NACKs for a packet
    /// lost before the stream's last keyframe 20 times a second. Ten keyframes in ten
    /// seconds, each answering requests already made; before, 20 (every PLI past half a
    /// second) and every NACK counted as a request.
    #[test]
    fn a_stream_asked_for_keyframes_from_all_sides_sends_one_a_second() {
        let start = Instant::now();
        let mut history = History::default();
        let mut gate = KeyframeGate::new(start);
        history.keyframe(1000, start);
        let (mut requested, mut made) = (0, 0);
        for ms in (0..10_000u64).step_by(50) {
            let now = start + Duration::from_millis(ms);
            let pli = ms % 1000 == 0 || ms % 300 == 0;
            let missing = history.request(&[990], now);
            if pli || missing {
                requested += 1;
                made += u32::from(gate.request(now));
            }
            made += u32::from(gate.due(now));
        }
        assert_eq!(requested, 40);
        assert_eq!(made, 10);
    }

    fn depacketize(packets: &[Packet]) -> Vec<u8> {
        let mut frame = Vec::new();
        let mut fragmented = false;
        for packet in packets {
            if packet.payload[0] & 0x1f == 28 {
                if packet.payload[1] & 0x80 != 0 {
                    assert!(!fragmented);
                    frame.extend([0, 0, 0, 1]);
                    frame.push((packet.payload[0] & 0xe0) | (packet.payload[1] & 0x1f));
                    fragmented = true;
                } else {
                    assert!(fragmented);
                }
                frame.extend_from_slice(&packet.payload[2..]);
                if packet.payload[1] & 0x40 != 0 {
                    fragmented = false;
                }
            } else {
                assert!(!fragmented);
                frame.extend([0, 0, 0, 1]);
                frame.extend_from_slice(&packet.payload);
            }
        }
        assert!(!fragmented);
        frame
    }
    #[test]
    fn fragments_annex_b_h264_with_a_final_marker() {
        assert!(validate_source(&[0, 0, 0, 1, 0x65, 1, 0, 0, 1]).is_err());
        let mut frame = vec![0, 0, 0, 1, 0x65];
        frame.resize(frame.len() + MAX_PAYLOAD * 2, 7);
        frame.extend([0, 0, 1, 0x41, 9]);
        let mut sequence = 7;
        let packets = packetize(&frame, &mut sequence, 90_000, 11).unwrap();
        assert!(packets.len() > 2 && packets.len() <= MAX_FRAGMENTS);
        assert!(
            packets[..packets.len() - 1]
                .iter()
                .all(|packet| packet.header[1] & 0x80 == 0)
        );
        assert_eq!(packets.last().unwrap().header[1], 101 | 0x80);
        assert!(
            packets
                .iter()
                .all(
                    |packet| packet.header.len() + packet.payload.len() + TRANSPORT_OVERHEAD <= MTU
                )
        );
        assert_eq!(packets[0].payload[0] & 0x1f, 28);
        assert_ne!(packets[0].payload[1] & 0x80, 0);
        let mut rebuilt = Vec::new();
        for packet in packets
            .iter()
            .take_while(|packet| packet.payload[0] & 0x1f == 28)
        {
            if packet.payload[1] & 0x80 != 0 {
                rebuilt.push((packet.payload[0] & 0xe0) | (packet.payload[1] & 0x1f));
            }
            rebuilt.extend_from_slice(&packet.payload[2..]);
        }
        assert_eq!(rebuilt, frame[4..5 + MAX_PAYLOAD * 2]);
    }
    #[test]
    fn dave_h264_ciphertext_packetizes_without_extra_start_codes() {
        let server = Delivery::new();
        let mut alice = Dave::new(1, Some(2), 3).unwrap();
        let mut bob = Dave::new(2, Some(1), 3).unwrap();
        alice.session.set_external_sender(&server.external).unwrap();
        bob.session.set_external_sender(&server.external).unwrap();
        let (commit, welcome) = server.add(&mut alice, &bob.key_package().unwrap());
        let mut committed = vec![0, 5];
        committed.extend(commit);
        let mut welcomed = vec![0, 5];
        welcomed.extend(welcome);
        assert_eq!(alice.group_changed(29, &committed).unwrap(), 5);
        assert_eq!(bob.group_changed(30, &welcomed).unwrap(), 5);
        alice.execute(5).unwrap();
        bob.execute(5).unwrap();

        let mut original = vec![0, 0, 0, 1, 0x67, 0x64, 0, 0x1f, 0xac, 0xd9, 0x40];
        original.extend([0, 0, 0, 1, 0x65, 0x88]);
        original.resize(original.len() + MAX_PAYLOAD * 2, 7);
        let encrypted = alice
            .session
            .encrypt(davey::MediaType::VIDEO, davey::Codec::H264, &original)
            .unwrap()
            .into_owned();
        assert_eq!(nalus(&encrypted).unwrap().len(), 2);
        let mut sequence = 0;
        let packets = packetize(&encrypted, &mut sequence, 90_000, 11).unwrap();
        let restored = depacketize(&packets);
        assert_eq!(restored, encrypted);
        assert_eq!(
            bob.session
                .decrypt(1, davey::MediaType::VIDEO, &restored)
                .unwrap(),
            original
        );
    }
}
