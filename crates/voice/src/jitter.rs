// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/jitter.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//! A bounded reorder window for 2.5-120 ms Opus packets, with a playout delay that adapts
//! to the network.
//!
//! RustCord: the window holds 32 packets (640 ms of 20 ms speech) instead of eight. When
//! the media thread wakes late, everything that arrived meanwhile is pushed at once; an
//! eight-packet window treated the ninth as a jump and threw the speech before it away.
//! A window that stays deeper than `DEEP` of audio is shortened by one packet every half
//! second, so that delay does not stay.
//!
//! RustCord: the delay adapts, as WebRTC's NetEq (Discord's) does. Serein's was a fixed
//! 40 ms, so on a path whose packets vary by more than that every late packet was
//! concealed and then thrown away when it came, and the voice crackled for the whole call.
//! Now a packet that arrives just after its turn was concealed is still played (everything
//! after it one turn later), and each talk spurt starts with a delay grown by how late
//! packets came, up to 200 ms; 15 s without a late packet takes it down a step. The end of
//! a talk spurt (the sender's silence frames, then nothing) is no longer "concealed".
const SLOTS: usize = 32;
/// Playout starts early once this many packets wait and hold more than the delay (a late
/// wake-up delivered them at once)...
const START: usize = 8;
/// ...or once the window is this full: another 20 ms of 2.5 ms packets would overflow it
/// and reset it.
const NEARLY_FULL: usize = SLOTS - 8;
/// More waiting audio than this (48 kHz samples: 160 ms) is delay worth shedding, unless
/// the adapted delay itself is about that deep.
const DEEP: usize = 7_680;
/// Startup delay of a talk spurt, in 20 ms pops: 40 ms, up to 200 ms on a jittery path.
const MIN_TARGET: u8 = 2;
const MAX_TARGET: u8 = 10;
/// Played time (48 kHz samples) without a late packet before the delay comes down a step:
/// 15 s.
const CALM: u32 = 720_000;

/// How much audio an Opus packet holds, in 48 kHz samples, from its TOC byte (RFC 6716
/// section 3.1). An unreadable packet counts as the usual 20 ms.
fn duration(opus: &[u8]) -> usize {
    let Some(&toc) = opus.first() else { return 960 };
    let frame = match toc >> 3 {
        config @ 0..=11 => [480, 960, 1_920, 2_880][usize::from(config % 4)],
        config @ 12..=15 => [480, 960][usize::from(config % 2)],
        config => [120, 240, 480, 960][usize::from(config % 4)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(opus.get(1).copied().unwrap_or(1) & 0x3f).max(1),
    };
    (frame * frames).min(5_760)
}
/// Whether a packet can carry Opus in-band FEC for the one before it: only SILK and
/// hybrid packets (TOC configurations 0-15) have room for the redundant copy.
pub(crate) fn may_carry_fec(opus: &[u8]) -> bool {
    opus.first().is_some_and(|toc| toc >> 3 < 16)
}
#[derive(Default)]
pub(crate) struct Jitter {
    packets: Vec<(u16, Vec<u8>)>,
    next: Option<u16>,
    wait: u8,
    missing: u8,
    /// Consecutive pops that left the window deeper than `DEEP`.
    deep: u8,
    /// The last packet played was the sender's silence frame: a gap after it is the end
    /// of a talk spurt, not loss.
    after_silence: bool,
    /// The adapted startup delay (0 until it first grows: `MIN_TARGET`), and how much
    /// time went by since a packet last came late. Both outlive `clear`.
    target: u8,
    calm: u32,
    /// The lost packet just rebuilt from the next one's FEC: its own late copy isn't
    /// played on top of that.
    rebuilt: Option<u16>,
}
impl Jitter {
    /// Forgets the queued packets; the delay learned for this speaker stays.
    pub fn clear(&mut self) {
        *self = Self { target: self.target, calm: self.calm, ..Self::default() };
    }
    fn target(&self) -> u8 {
        self.target.max(MIN_TARGET)
    }
    /// A packet came `behind` turns late: the next talk spurt starts with more delay.
    fn grow(&mut self, behind: u16) {
        self.target = (u16::from(self.target()) + behind).min(u16::from(MAX_TARGET)) as u8;
        self.calm = 0;
    }
    /// The adapted startup delay, in 20 ms steps (for the tests and the health line).
    #[cfg(test)]
    pub fn delay_steps(&self) -> u8 {
        self.target()
    }
    pub fn push(&mut self, sequence: u16, opus: Vec<u8>) {
        if opus.len() > 1275 {
            return;
        }
        if self.next.is_none() {
            self.next = Some(sequence);
            self.wait = self.target();
        }
        let next = self.next.unwrap();
        let distance = sequence.wrapping_sub(next);
        if distance >= 32768 {
            // Behind: it came after its turn. If its turn was concealed in the run of
            // misses just played, play it now and the rest one turn later; either way the
            // next talk spurt starts with more delay.
            let behind = next.wrapping_sub(sequence);
            if self.rebuilt == Some(sequence) {
                // Already played, rebuilt from the packet after it.
                self.rebuilt = None;
                self.grow(behind);
            } else if self.missing > 0 && behind <= u16::from(self.missing) && !self.packets.iter().any(|(id, _)| *id == sequence) {
                crate::health::count(&crate::health::JITTER_LATE);
                self.grow(behind);
                self.next = Some(sequence);
                self.missing = 0;
                if self.packets.len() < SLOTS {
                    self.packets.push((sequence, opus));
                }
            }
            return;
        }
        if distance >= SLOTS as u16 {
            if !self.packets.is_empty() {
                crate::health::count(&crate::health::JITTER_RESETS);
            }
            self.packets.clear();
            self.next = Some(sequence);
            self.wait = self.target();
            self.missing = 0;
        }
        if self.packets.len() < SLOTS && !self.packets.iter().any(|(id, _)| *id == sequence) {
            self.packets.push((sequence, opus));
        }
    }
    /// The packet due next, if it is already here.
    fn peek_next(&self) -> Option<&[u8]> {
        let next = self.next?;
        self.packets.iter().find(|(id, _)| *id == next).map(|(_, opus)| opus.as_slice())
    }
    /// Right after `pop` returned a concealed turn: the packet due next, when it is already
    /// here and can carry a redundant copy of the lost one (Opus in-band FEC) for the
    /// decoder to rebuild it from. The lost turn then counts as played. It stays queued
    /// to be decoded in its own turn.
    pub fn fec_source(&mut self) -> Option<&[u8]> {
        let next = self.next?;
        if !self.peek_next().is_some_and(may_carry_fec) {
            return None;
        }
        self.rebuilt = Some(next.wrapping_sub(1));
        self.missing = 0;
        self.peek_next()
    }
    /// An empty packet requests Opus packet-loss concealment, at most three consecutive packets.
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        let packet = self.next_turn();
        // Each pop plays a packet's worth of time, or one 20 ms mixer tick.
        let played = match &packet {
            Some(opus) if !opus.is_empty() => duration(opus),
            _ => 960,
        };
        self.calm = self.calm.saturating_add(played as u32);
        if self.calm >= CALM {
            self.calm = 0;
            self.target = self.target().saturating_sub(1).max(MIN_TARGET);
        }
        packet
    }
    fn next_turn(&mut self) -> Option<Vec<u8>> {
        if self.wait > 0 {
            let queued: usize = self.packets.iter().map(|(_, opus)| duration(opus)).sum();
            let burst = self.packets.len() >= START && queued > usize::from(self.target()) * 960;
            if !burst && self.packets.len() < NEARLY_FULL {
                self.wait -= 1;
                return None;
            }
            self.wait = 0;
        }
        let next = self.next?;
        if !self.packets.iter().any(|(id, _)| *id == next) && self.after_silence && self.packets.is_empty() {
            // The talk spurt ended with the sender's silence frames: nothing was lost. The
            // next spurt starts over with the startup delay.
            self.clear();
            return None;
        }
        self.next = Some(next.wrapping_add(1));
        if let Some(index) = self.packets.iter().position(|(id, _)| *id == next) {
            self.missing = 0;
            self.rebuilt = None;
            let packet = self.packets.swap_remove(index).1;
            self.after_silence = packet == davey::OPUS_SILENCE_PACKET;
            let deep = DEEP.max((usize::from(self.target()) + 3) * 960);
            if self.packets.iter().map(|(_, opus)| duration(opus)).sum::<usize>() > deep {
                self.deep += 1;
                // Half a second too deep: skip the packet after this one (20 ms of delay).
                if self.deep >= 25 {
                    self.deep = 0;
                    let skipped = next.wrapping_add(1);
                    if let Some(index) = self.packets.iter().position(|(id, _)| *id == skipped) {
                        self.packets.swap_remove(index);
                        self.next = Some(skipped.wrapping_add(1));
                        crate::health::count(&crate::health::JITTER_TRIMMED);
                    }
                }
            } else {
                self.deep = 0;
            }
            return Some(packet);
        }
        self.missing += 1;
        if self.missing > 3 {
            // Stop concealing the gap, but retain speech that already arrived after it.
            if let Some((index, (sequence, _))) = self
                .packets
                .iter()
                .enumerate()
                .min_by_key(|(_, (sequence, _))| sequence.wrapping_sub(next))
            {
                self.next = Some(sequence.wrapping_add(1));
                self.missing = 0;
                let packet = self.packets.swap_remove(index).1;
                self.after_silence = packet == davey::OPUS_SILENCE_PACKET;
                return Some(packet);
            }
            self.clear();
            return None;
        }
        crate::health::count(&crate::health::CONCEALED);
        Some(Vec::new())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// Pops until the first packet plays; returns how many pops waited.
    fn start(jitter: &mut Jitter) -> usize {
        let mut waited = 0;
        while jitter.pop().is_none() {
            waited += 1;
            assert!(waited < 20);
        }
        waited
    }
    #[test]
    fn a_late_packet_is_played_and_the_next_spurt_waits_longer() {
        let mut jitter = Jitter::default();
        for sequence in 0..3u16 {
            jitter.push(sequence, vec![0x78, sequence as u8]);
        }
        assert_eq!(start(&mut jitter), 2);
        assert_eq!(jitter.pop(), Some(vec![0x78, 1]));
        assert_eq!(jitter.pop(), Some(vec![0x78, 2]));
        // Packet 3 is late: its turn is concealed, then it comes and still plays.
        assert_eq!(jitter.pop(), Some(vec![]));
        jitter.push(3, vec![0x78, 3]);
        jitter.push(4, vec![0x78, 4]);
        assert_eq!(jitter.pop(), Some(vec![0x78, 3]));
        assert_eq!(jitter.pop(), Some(vec![0x78, 4]));
        assert_eq!(jitter.delay_steps(), 3);
        // The spurt ends; the next one starts with the grown delay.
        jitter.clear();
        jitter.push(100, vec![0x78, 100]);
        assert_eq!(start(&mut jitter), 3);
        // A packet from long before is not "late", it is old: dropped, delay unchanged.
        jitter.push(50, vec![0x78, 50]);
        assert_eq!(jitter.delay_steps(), 3);
        // Late packets can't grow the delay past 200 ms.
        for _ in 0..20 {
            assert_eq!(jitter.pop(), Some(vec![]));
            let next = jitter.next.unwrap();
            jitter.push(next.wrapping_sub(1), vec![0x78]);
            jitter.pop();
        }
        assert_eq!(jitter.delay_steps(), MAX_TARGET);
    }
    #[test]
    fn a_calm_network_brings_the_delay_back_down() {
        // 15 s of mixer ticks with nothing to play.
        let ticks = (CALM / 960) as usize;
        let mut jitter = Jitter { target: 5, ..Jitter::default() };
        for _ in 1..ticks {
            jitter.pop();
        }
        assert_eq!(jitter.delay_steps(), 5);
        jitter.pop();
        assert_eq!(jitter.delay_steps(), 4);
        for _ in 0..10 * ticks {
            jitter.pop();
        }
        assert_eq!(jitter.delay_steps(), MIN_TARGET);
        // Calm is played time, not packets: 15 s of 2.5 ms packets is 6,000 of them.
        let mut jitter = Jitter { target: 5, ..Jitter::default() };
        let mut played = 0;
        for sequence in 0..7_000u16 {
            jitter.push(sequence, vec![0x80]);
            played += usize::from(jitter.pop().is_some_and(|opus| !opus.is_empty()));
        }
        assert!(played > 6_000);
        assert_eq!(jitter.delay_steps(), 4);
    }
    #[test]
    fn a_grown_delay_holds_the_whole_time_at_20_ms_a_packet() {
        let mut jitter = Jitter { target: MAX_TARGET, ..Jitter::default() };
        let mut waited = 0;
        for sequence in 0..20u16 {
            jitter.push(sequence, vec![0x78, sequence as u8]);
            if jitter.pop().is_some() {
                break;
            }
            waited += 1;
        }
        assert_eq!(waited, usize::from(MAX_TARGET));
        // A burst of more than the delay starts at once.
        let mut jitter = Jitter { target: 3, ..Jitter::default() };
        for sequence in 0..START as u16 {
            jitter.push(sequence, vec![0x78, sequence as u8]);
        }
        assert_eq!(jitter.pop(), Some(vec![0x78, 0]));
    }
    #[test]
    fn a_packet_rebuilt_from_fec_is_not_played_again_when_it_comes_late() {
        let mut jitter = Jitter::default();
        jitter.push(0, vec![0x78, 0]);
        jitter.push(1, vec![0x78, 1]);
        assert_eq!(start(&mut jitter), 2);
        assert_eq!(jitter.pop(), Some(vec![0x78, 1]));
        // 2 is lost; 3 is here and carries its copy.
        jitter.push(3, vec![0x78, 3]);
        assert_eq!(jitter.pop(), Some(vec![]));
        assert_eq!(jitter.fec_source(), Some(&[0x78, 3][..]));
        // The original 2 comes late: not played on top of its rebuilt copy, but the next
        // spurt waits longer.
        jitter.push(2, vec![0x78, 2]);
        assert_eq!(jitter.pop(), Some(vec![0x78, 3]));
        assert_eq!(jitter.pop(), Some(vec![]));
        assert_eq!(jitter.delay_steps(), 3);
        // A CELT packet has no room for a copy: plain concealment.
        jitter.push(6, vec![0x80]);
        assert_eq!(jitter.pop(), Some(vec![]));
        assert_eq!(jitter.fec_source(), None);
    }
    #[test]
    fn the_end_of_a_talk_spurt_is_not_concealed() {
        let mut jitter = Jitter::default();
        jitter.push(0, vec![0x78, 0]);
        jitter.push(1, davey::OPUS_SILENCE_PACKET.to_vec());
        assert_eq!(start(&mut jitter), 2);
        assert_eq!(jitter.pop(), Some(davey::OPUS_SILENCE_PACKET.to_vec()));
        // Nothing after the silence frame: the spurt is over, nothing is concealed.
        assert_eq!(jitter.pop(), None);
        assert!(jitter.next.is_none());
        // Speech that stops without one is concealed as before.
        let mut jitter = Jitter::default();
        jitter.push(0, vec![0x78, 0]);
        assert_eq!(start(&mut jitter), 2);
        assert_eq!(jitter.pop(), Some(vec![]));
        assert!(may_carry_fec(&[0x08]) && may_carry_fec(&[0x78]) && !may_carry_fec(&[0x80]) && !may_carry_fec(&[]));
        // What the decoder can rebuild the next lost packet from: the one due next.
        assert_eq!(jitter.fec_source(), None);
        jitter.push(3, vec![0x78, 3]);
        assert_eq!(jitter.fec_source(), None);
        jitter.push(2, vec![0x78, 2]);
        assert_eq!(jitter.fec_source(), Some(&[0x78, 2][..]));
    }
    #[test]
    fn burst_loss_preserves_buffered_recovery_and_resets_on_far_jump() {
        for first in [0u16, u16::MAX - 2] {
            let mut jitter = Jitter::default();
            jitter.push(first, vec![0]);
            for offset in [7, 5, 6] {
                jitter.push(first.wrapping_add(offset), vec![offset as u8]);
            }
            assert!(jitter.pop().is_none());
            assert!(jitter.pop().is_none());
            assert_eq!(jitter.pop(), Some(vec![0]));
            for _ in 0..3 {
                assert_eq!(jitter.pop(), Some(vec![]));
            }
            for offset in [5, 6, 7] {
                assert_eq!(jitter.pop(), Some(vec![offset]));
            }
            for _ in 0..2 {
                assert_eq!(jitter.pop(), Some(vec![]));
            }
            jitter.push(first.wrapping_add(100), vec![100]);
            assert_eq!(jitter.missing, 0);
            assert!(jitter.pop().is_none());
            assert!(jitter.pop().is_none());
            assert_eq!(jitter.pop(), Some(vec![100]));
        }
    }
    #[test]
    fn bounded_reordering_loss_duplicates_and_wrap() {
        let mut jitter = Jitter::default();
        jitter.push(u16::MAX, vec![1]);
        jitter.push(1, vec![3]);
        jitter.push(0, vec![2]);
        jitter.push(0, vec![9]);
        assert!(jitter.pop().is_none());
        assert!(jitter.pop().is_none());
        assert_eq!(jitter.pop(), Some(vec![1]));
        assert_eq!(jitter.pop(), Some(vec![2]));
        assert_eq!(jitter.pop(), Some(vec![3]));
        for _ in 0..3 {
            assert_eq!(jitter.pop(), Some(vec![]));
        }
        assert!(jitter.pop().is_none());
        assert!(jitter.pop().is_none());
        for sequence in 0..1000 {
            jitter.push(sequence, vec![1; 1275]);
            assert!(jitter.packets.len() <= SLOTS);
        }
        // A late wake-up delivers 300 ms of speech at once: all of it is kept and played
        // in order, and the extra depth is then shed one packet at a time.
        let mut jitter = Jitter::default();
        for sequence in 0..15u16 {
            jitter.push(sequence, vec![sequence as u8]);
        }
        for sequence in 0..15u8 {
            assert_eq!(jitter.pop(), Some(vec![sequence]));
        }
        let mut jitter = Jitter::default();
        let mut played = Vec::new();
        for sequence in 0..200u16 {
            // 0x78: a 20 ms CELT fullband packet.
            jitter.push(sequence, vec![0x78, sequence as u8]);
            // Twelve packets (240 ms) of standing depth: the pop runs that far behind.
            if sequence >= 12 {
                played.extend(jitter.pop());
            }
        }
        assert!(jitter.packets.len() <= 9, "{}", jitter.packets.len());
        assert!(played.len() > 150);
        assert_eq!(duration(&[0x78]), 960);
        assert_eq!(duration(&[0x80]), 120);
        assert_eq!(duration(&[0x0b, 2]), 1_920);
        assert_eq!(duration(&[0x79]), 1_920);
        assert_eq!(duration(&[]), 960);
        jitter.push(1000, vec![0; 1276]);
        assert!(jitter.packets.len() <= SLOTS);
    }
}
