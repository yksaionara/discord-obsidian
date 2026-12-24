//! The clock reports (RTCP sender reports, RFC 3550 section 6.4.1) that go out with what
//! RustCord sends. Sound and picture each count time on a clock of their own; a report says
//! what time it was at one point of each, which is how the people watching play them
//! together. Without them their Discord plays each as it arrives, and the sound of a share
//! comes late. Discord's own clients send the same reports.
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often each track is reported.
pub(crate) const INTERVAL: Duration = Duration::from_secs(1);
/// A track that sent nothing for this long isn't reported: its clock says nothing new.
const FRESH: Duration = Duration::from_secs(3);
/// Seconds from 1900, where these clocks start, to 1970.
const NTP_TO_UNIX: u64 = 2_208_988_800;

/// The time of day at one moment, read once: a clock set forward or back during a share
/// can't move sound and picture apart.
pub(crate) struct WallClock {
    at: Instant,
    since_1970: Duration,
}
impl WallClock {
    pub fn new() -> Self {
        Self {
            at: Instant::now(),
            since_1970: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default(),
        }
    }
    /// 32.32 fixed-point seconds since 1900.
    fn ntp(&self, now: Instant) -> u64 {
        let time = self.since_1970 + now.saturating_duration_since(self.at);
        let fraction = (u64::from(time.subsec_nanos()) << 32) / 1_000_000_000;
        // (The seconds wrap in 2036, as the format does.)
        time.as_secs().wrapping_add(NTP_TO_UNIX) << 32 | fraction
    }
}

/// What was sent on one track.
pub(crate) struct SentClock {
    /// RTP timestamps a second.
    rate: u32,
    /// When the last thing sent was captured, and its RTP timestamp.
    last: Option<(Instant, u32)>,
    packets: u32,
    bytes: u32,
}
impl SentClock {
    pub fn new(rate: u32) -> Self {
        Self { rate, last: None, packets: 0, bytes: 0 }
    }
    /// The sound or picture stamped `timestamp` was captured at `captured`.
    pub fn captured(&mut self, captured: Instant, timestamp: u32) {
        self.last = Some((captured, timestamp));
    }
    /// Something else is sent on this track from here on (another camera), counting time
    /// from a start of its own: nothing is reported until its first picture.
    pub fn restarted(&mut self) {
        self.last = None;
    }
    /// One packet went out, with `payload` bytes after its header.
    pub fn sent(&mut self, payload: usize) {
        self.packets = self.packets.wrapping_add(1);
        self.bytes = self.bytes.wrapping_add(payload as u32);
    }
    /// The report for `ssrc` at `now`: its clear header and the rest. None before the first
    /// packet, and while the track is silent.
    pub fn report(&self, ssrc: u32, clock: &WallClock, now: Instant) -> Option<([u8; 8], [u8; 20])> {
        let (captured, timestamp) = self.last?;
        let since = now.saturating_duration_since(captured);
        if ssrc == 0 || self.packets == 0 || since > FRESH {
            return None;
        }
        let ticks = (since.as_micros() * u128::from(self.rate) / 1_000_000) as u32;
        let mut header = [0x80, 200, 0, 6, 0, 0, 0, 0];
        header[4..].copy_from_slice(&ssrc.to_be_bytes());
        let mut body = [0; 20];
        body[..8].copy_from_slice(&clock.ntp(now).to_be_bytes());
        body[8..12].copy_from_slice(&timestamp.wrapping_add(ticks).to_be_bytes());
        body[12..16].copy_from_slice(&self.packets.to_be_bytes());
        body[16..].copy_from_slice(&self.bytes.to_be_bytes());
        Some((header, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0, |all, byte| all << 8 | u64::from(*byte))
    }

    #[test]
    fn a_report_says_what_time_a_timestamp_was() {
        let start = Instant::now();
        let clock = WallClock { at: start, since_1970: Duration::from_millis(1_500) };
        let mut sound = SentClock::new(48_000);
        assert!(sound.report(7, &clock, start).is_none(), "nothing captured");
        sound.captured(start, u32::MAX - 959);
        assert!(sound.report(7, &clock, start).is_none(), "nothing sent");
        sound.sent(100);
        sound.sent(60);
        assert!(sound.report(0, &clock, start).is_none(), "no track");
        let (header, body) = sound.report(7, &clock, start + Duration::from_millis(250)).unwrap();
        assert_eq!(header, [0x80, 200, 0, 6, 0, 0, 0, 7]);
        // A quarter of a second later: 12,000 samples on, past the wrap, at 1.75 s.
        assert_eq!(number(&body[..4]), NTP_TO_UNIX + 1);
        assert_eq!(number(&body[4..8]), 3 << 30);
        assert_eq!(number(&body[8..12]), 12_000 - 960);
        assert_eq!((number(&body[12..16]), number(&body[16..])), (2, 160));
        assert!(sound.report(7, &clock, start + FRESH + Duration::from_millis(1)).is_none(), "silent for a while");
        sound.restarted();
        assert!(sound.report(7, &clock, start).is_none(), "another source, nothing of it sent");
    }

    /// What a viewer reads from two reports puts a sound and a picture captured together at
    /// the same time, however late either was sent.
    #[test]
    fn sound_and_picture_captured_together_line_up() {
        let start = Instant::now();
        let clock = WallClock::new();
        let captured = start + Duration::from_millis(400);
        let (mut sound, mut picture) = (SentClock::new(48_000), SentClock::new(90_000));
        sound.captured(captured, 5_000);
        picture.captured(captured, 77_000);
        sound.sent(1);
        picture.sent(1);
        let mut reports = crate::video_feedback::ReceiveReports::new(start);
        let mut time_of = |clock_of: &SentClock, ssrc: u32, rate: i64, timestamp: u32, sent: u64| {
            let (header, body) = clock_of.report(ssrc, &clock, captured + Duration::from_millis(sent)).unwrap();
            let read = reports.sender_reports(&[&header[..], &body[..]].concat(), start);
            assert_eq!((read.len(), read[0].ssrc), (1, ssrc));
            // The time of day of `timestamp`, in microseconds.
            (read[0].ntp as i128 * 1_000_000 >> 32) as i64 + i64::from(timestamp.wrapping_sub(read[0].rtp) as i32) * 1_000_000 / rate
        };
        let sound_at = time_of(&sound, 1, 48_000, 5_000, 130);
        let picture_at = time_of(&picture, 2, 90_000, 77_000, 15);
        assert!((sound_at - picture_at).abs() < 100, "{sound_at} {picture_at}");
    }
}
