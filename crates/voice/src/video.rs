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
// Reserve the original sequence number added by RFC 4588 retransmission.
const MAX_PAYLOAD: usize = MTU - RTP_HEADER - TRANSPORT_OVERHEAD - 2;
pub(crate) const MAX_FRAGMENTS: usize = 2048;
const MAX_DAVE_FRAME: usize = 2 * 1024 * 1024 + 64 * 1024;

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
            let bytes = (RTP_HEADER + packet.payload.len() + TRANSPORT_OVERHEAD) as f64;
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

/// Where a stream's bitrate starts: about Discord's server's first estimate (4.2 Mbit/s).
/// Starting at a 1080p360 stream's cap lost most packets on home connections.
const START_BITRATE: u32 = 4_000_000;
/// The fewest bit/s the control lowers a stream to.
const MIN_BITRATE: u32 = 500_000;
/// Packets a second needs before resend requests say how much was lost.
const LOSS_SAMPLE: u32 = 50;
/// Seconds without loss after which the ceiling heavy loss left rises a tenth, so one burst
/// of loss holds a stream back for half a minute rather than minutes.
const RAISE_CEILING: u32 = 30;
/// The share of that ceiling the bitrate stays under.
const CEILING_HOLD: f64 = 0.9;

/// How a stream's bitrate follows the packets lost on the way, as libwebrtc's loss-based
/// estimate does in Discord's client: from [`START_BITRATE`] it grows 8% a second while
/// under 2% of packets are lost, up to the cap for the stream's quality, holds between 2%
/// and 10%, and above that drops by half the fraction lost. Loss is the larger of what the
/// server's receiver reports count (from their running totals) and the share of packets
/// viewers asked for again, each packet once however many viewers asked or how often.
///
/// It grows only while the encoder uses what it has (at most one and a half times what
/// was sent in the last second), so a calm screen doesn't run its target up and then
/// burst past what the path carries when the picture gets busy.
///
/// Discord's server's estimate (REMB) is not followed: it only grows past what it receives
/// once the sender probes with padding, so following it held 1080p streams near 1.5 Mbit/s
/// on paths that carried far more.
pub(crate) struct Rate {
    pub target: u32,
    maximum: u32,
    at: Instant,
    /// The bitrate heavy loss last came at.
    ceiling: Option<u32>,
    /// Seconds in a row with hardly any loss.
    clear: u32,
    /// Still finding the path's capacity: no loss yet and below the cap. Grows 1.5x a
    /// second meanwhile, as libwebrtc's probes (3x, then 6x the start) take Discord's
    /// client to its cap within seconds rather than a minute.
    starting: bool,
    /// The latest report's fraction lost, used until running totals span a second.
    reported: Option<u8>,
    /// The server's last running totals (packets lost, highest sequence number), and the
    /// packets expected and lost by them since the last tick.
    totals: Option<(u32, u32)>,
    expected: u64,
    lost: u64,
    /// The packets viewers asked for again since the last tick, each once.
    nacked: std::collections::HashSet<u16>,
    sent_packets: u32,
    sent_bytes: u64,
    /// Seconds since the rate was last logged, and the most lost (as a fraction: by the
    /// server's reports, and by viewers' resend requests) and sent (bit/s) meanwhile.
    logged: u32,
    worst_reported: f64,
    worst_requested: f64,
    most_sent: f64,
}
/// Seconds between log lines of where the rate stands.
const LOG_EVERY: u32 = 10;
impl Rate {
    pub fn new(maximum: u32, now: Instant) -> Self {
        Self {
            target: START_BITRATE.min(maximum),
            maximum,
            at: now,
            ceiling: None,
            clear: 0,
            starting: true,
            reported: None,
            totals: None,
            expected: 0,
            lost: 0,
            nacked: std::collections::HashSet::new(),
            sent_packets: 0,
            sent_bytes: 0,
            logged: 0,
            worst_reported: 0.0,
            worst_requested: 0.0,
            most_sent: 0.0,
        }
    }
    /// A receiver report's fraction lost (/256) and running totals, and the packets
    /// `nacks` asked for again.
    pub fn observe(&mut self, loss: Option<u8>, totals: Option<(u32, u32)>, nacks: &[u16]) {
        if let Some(loss) = loss {
            self.reported = Some(self.reported.map_or(loss, |old| old.max(loss)));
        }
        if let Some((lost, highest)) = totals {
            if let Some((before_lost, before_highest)) = self.totals {
                let expected = highest.wrapping_sub(before_highest);
                // Out of order, or the server started counting again.
                if expected < 1 << 20 {
                    self.expected += u64::from(expected);
                    self.lost += u64::from(lost.saturating_sub(before_lost).min(expected));
                }
            }
            self.totals = Some((lost, highest));
        }
        self.nacked.extend(nacks);
    }
    /// A media packet of `bytes` went out.
    pub fn sent(&mut self, bytes: usize) {
        self.sent_packets += 1;
        self.sent_bytes += bytes as u64;
    }
    pub fn tick(&mut self, now: Instant) -> Option<u32> {
        let elapsed = now.duration_since(self.at);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        self.at = now;
        let fraction = self.reported.take().map(|l| f64::from(l) / 256.0);
        let reported = if self.expected >= u64::from(LOSS_SAMPLE) {
            Some(self.lost as f64 / self.expected as f64)
        } else {
            fraction
        };
        self.expected = 0;
        self.lost = 0;
        let nacked = (self.sent_packets >= LOSS_SAMPLE)
            .then(|| (self.nacked.len() as f64 / f64::from(self.sent_packets)).min(1.0));
        let sent_bps = self.sent_bytes as f64 * 8.0 / elapsed.as_secs_f64();
        self.nacked.clear();
        self.sent_packets = 0;
        self.sent_bytes = 0;
        let loss = match (reported, nacked) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.worst_reported = self.worst_reported.max(reported.unwrap_or(0.0));
        self.worst_requested = self.worst_requested.max(nacked.unwrap_or(0.0));
        self.most_sent = self.most_sent.max(sent_bps);
        self.logged += 1;
        if self.logged >= LOG_EVERY {
            // The server's reports count what got lost on the way from here; resend requests
            // also what got lost on the way to a viewer.
            log::info!(
                "video rate: target {} kbit/s, at most {:.0} kbit/s sent and {:.1}% lost a second over the last {} s (server {:.1}%, viewers' resend requests {:.1}%)",
                self.target / 1000,
                self.most_sent / 1000.0,
                self.worst_reported.max(self.worst_requested) * 100.0,
                self.logged,
                self.worst_reported * 100.0,
                self.worst_requested * 100.0,
            );
            self.logged = 0;
            self.worst_reported = 0.0;
            self.worst_requested = 0.0;
            self.most_sent = 0.0;
        }
        let rate = f64::from(self.target);
        let next = match loss {
            Some(loss) if loss > 0.10 => {
                self.ceiling = Some(self.target);
                self.clear = 0;
                self.starting = false;
                rate * (1.0 - 0.5 * loss.min(1.0))
            }
            Some(loss) if loss >= 0.02 => {
                self.clear = 0;
                self.starting = false;
                rate
            }
            Some(_) => {
                self.clear += 1;
                if self.clear >= RAISE_CEILING {
                    self.clear = 0;
                    self.ceiling = self.ceiling.map(|c| c + c / 10).filter(|&c| c < self.maximum);
                }
                let near = self.ceiling.is_some_and(|c| rate >= f64::from(c) * 0.85);
                let mut next = if self.starting {
                    rate * 1.5
                } else if near {
                    rate * 1.01 + 1000.0
                } else {
                    rate * 1.08 + 1000.0
                };
                if let Some(c) = self.ceiling {
                    next = next.min((f64::from(c) * CEILING_HOLD).max(rate));
                }
                next.min((1.5 * sent_bps + 10_000.0).max(rate))
            }
            // Too few packets to tell.
            None => rate,
        };
        let target = (next.round() as u32).clamp(MIN_BITRATE.min(self.maximum), self.maximum);
        if target == self.maximum {
            self.starting = false;
        }
        if target == self.target {
            return None;
        }
        self.target = target;
        Some(target)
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
            let mut header = sent.packet.header;
            header[1] = (header[1] & 0x80) | 102;
            header[2..4].copy_from_slice(&sequence.to_be_bytes());
            header[8..12].copy_from_slice(&ssrc.to_be_bytes());
            *sequence = sequence.wrapping_add(1);
            let mut payload = Vec::with_capacity(sent.packet.payload.len() + 2);
            payload.extend_from_slice(&seq.to_be_bytes());
            payload.extend_from_slice(&sent.packet.payload);
            return Some(Packet { header, payload });
        }
        None
    }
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

    /// Sends a second of `packets` packets of 1200 bytes, `nacks` of them asked for again.
    fn second(rate: &mut Rate, now: &mut Instant, packets: u32, nacks: usize) -> u32 {
        for _ in 0..packets {
            rate.sent(1200);
        }
        let asked: Vec<u16> = (0..nacks as u16).collect();
        rate.observe(None, None, &asked);
        *now += Duration::from_secs(1);
        rate.tick(*now);
        rate.target
    }

    /// A minute of a 1080p stream as Discord's server sees it, second by second: `viewers`
    /// each ask for every lost packet again in every report (20 a second) until it comes,
    /// and the server's receiver reports carry its running totals. Returns the target each
    /// second. Lost packets are spread evenly (`lost_per_mille` of those sent).
    fn stream(viewers: u32, lost_per_mille: u32, seconds: u32) -> Vec<u32> {
        let mut now = Instant::now();
        let mut rate = Rate::new(17_500_000, now);
        let (mut sequence, mut lost_total) = (0u32, 0u32);
        let mut targets = Vec::new();
        // The last five slices' losses, still being asked for.
        let mut asked: VecDeque<Vec<u16>> = VecDeque::new();
        for _ in 0..seconds {
            // The encoder at a constant bitrate sends its target, in 1200-byte packets, in
            // 20 slices of 50 ms.
            let packets = rate.target / (1200 * 8);
            for slice in 0..20 {
                let mut lost = Vec::new();
                for _ in 0..packets / 20 {
                    rate.sent(1200);
                    sequence += 1;
                    if sequence % 1000 < lost_per_mille {
                        lost.push(sequence as u16);
                        lost_total += 1;
                    }
                }
                // Each viewer asks for this slice's losses and the last four slices' again
                // (resends take a while to arrive), one NACK per viewer per report.
                asked.push_back(lost);
                if asked.len() > 5 {
                    asked.pop_front();
                }
                for _ in 0..viewers {
                    for lost in &asked {
                        rate.observe(None, None, lost);
                    }
                }
                if slice % 5 == 0 {
                    rate.observe(Some(0), Some((lost_total, sequence)), &[]);
                }
            }
            now += Duration::from_secs(1);
            rate.tick(now);
            targets.push(rate.target);
        }
        targets
    }

    /// A clean line (0.5% lost) watched by four viewers climbs to the cap in about 20 s and
    /// stays; 20% real loss takes it down. (Counting each viewer's request for a packet
    /// held such a stream at its 0.5 Mbit/s floor.)
    #[test]
    fn a_watched_stream_on_a_clean_line_reaches_its_cap() {
        let clean = stream(4, 5, 60);
        let first_cap = clean.iter().position(|&t| t == 17_500_000).expect("never reached the cap");
        assert!(first_cap <= 25, "reached the cap after {first_cap} s");
        assert!(clean[first_cap..].iter().all(|&t| t == 17_500_000), "fell from the cap");
        let lossy = stream(4, 200, 20);
        assert!(*lossy.last().unwrap() < 4_000_000, "20% lost kept {}", lossy.last().unwrap());
    }

    /// The same lost packets asked for by several viewers, again and again, count once; and
    /// the server's running totals give its loss.
    #[test]
    fn a_packet_asked_for_again_counts_once() {
        let mut now = Instant::now();
        let mut rate = Rate::new(17_500_000, now);
        for _ in 0..1000 {
            rate.sent(1200);
        }
        // Five viewers, ten times each, ask for the same 20 packets: 2% lost, not 100%.
        let asked: Vec<u16> = (0..20).collect();
        for _ in 0..50 {
            rate.observe(None, None, &asked);
        }
        now += Duration::from_secs(1);
        rate.tick(now);
        assert_eq!(rate.target, 4_000_000, "2% holds the rate");

        // Totals: 3 of 1000 lost, though one report's fraction said 50%.
        rate.observe(Some(128), Some((10, 5000)), &[]);
        rate.observe(None, Some((13, 6000)), &[]);
        for _ in 0..1000 {
            rate.sent(1200);
        }
        now += Duration::from_secs(1);
        rate.tick(now);
        assert!(rate.target > 4_000_000, "0.3% lost lets it grow");
    }

    #[test]
    fn the_stream_bitrate_climbs_from_four_megabits_and_halves_loss() {
        let mut now = Instant::now();
        let mut rate = Rate::new(17_500_000, now);
        assert_eq!(rate.target, 4_000_000);
        // A busy picture using what it has: 8% a second up to the cap, REMB or not.
        let mut last = rate.target;
        for _ in 0..30 {
            let busy = last / (1200 * 8) + 1;
            let next = second(&mut rate, &mut now, busy, 0);
            assert!(next >= last);
            last = next;
        }
        assert_eq!(last, 17_500_000);
        // 20% lost: down by a tenth, and the ceiling stays below where loss came.
        let lost = second(&mut rate, &mut now, 1000, 200);
        assert_eq!(lost, 15_750_000);
        for _ in 0..RAISE_CEILING - 1 {
            second(&mut rate, &mut now, 2000, 0);
        }
        assert_eq!(rate.target, 15_750_000, "held under 90% of where loss came");
        // Half a minute without loss: the ceiling rises and the rate finds the path again.
        for _ in 0..3 {
            second(&mut rate, &mut now, 2000, 0);
        }
        assert!(rate.target > 15_750_000, "{}", rate.target);
    }

    /// A busy picture on a clean line reaches Discord's 9 Mbit/s cap in seconds, as its
    /// client's probing does; the first loss ends the quick start.
    #[test]
    fn a_new_stream_finds_its_cap_in_seconds() {
        let mut now = Instant::now();
        let mut rate = Rate::new(9_000_000, now);
        let mut seconds = 0;
        while rate.target < 9_000_000 {
            let busy = rate.target / (1200 * 8) + 1;
            second(&mut rate, &mut now, busy, 0);
            seconds += 1;
            assert!(seconds <= 3, "still at {} after {seconds} s", rate.target);
        }
        let mut rate = Rate::new(9_000_000, now);
        second(&mut rate, &mut now, 1000, 50);
        assert_eq!(rate.target, 4_000_000, "5% lost holds the start");
        let busy = rate.target / (1200 * 8) + 1;
        assert_eq!(second(&mut rate, &mut now, busy, 0), 4_321_000, "then 8% a second");
    }

    #[test]
    fn a_calm_picture_does_not_run_its_target_up() {
        let mut now = Instant::now();
        let mut rate = Rate::new(17_500_000, now);
        for _ in 0..30 {
            // About 1 Mbit/s actually sent.
            second(&mut rate, &mut now, 100, 0);
        }
        assert_eq!(rate.target, 4_000_000);
        // Too few packets and no report: nothing to go by, so it holds.
        assert_eq!(second(&mut rate, &mut now, 10, 0), 4_000_000);
    }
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
