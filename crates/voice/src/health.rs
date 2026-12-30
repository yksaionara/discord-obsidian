// RustCord's own (MIT OR Apache-2.0). See crates/voice/NOTICE.md.
//! What went wrong with a call's audio, counted lock-free on the media and device threads
//! and written to the log twice a minute while anything is non-zero. A call that "paused
//! and came back" leaves a line saying whether the network lost packets, the media thread
//! woke late (a game using every core) or a device queue overflowed.
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

macro_rules! counters {
    ($($name:ident: $label:literal),* $(,)?) => {
        $(pub(crate) static $name: AtomicU32 = AtomicU32::new(0);)*
        /// Everything counted since the last report, as "label N" pairs; `None` when quiet.
        fn drain() -> Option<String> {
            let mut out = String::new();
            $(
                let value = $name.swap(0, Ordering::Relaxed);
                if value != 0 && $label != "" {
                    if !out.is_empty() { out.push_str(", "); }
                    out.push_str(&format!("{} {}", $label, value));
                }
            )*
            (!out.is_empty()).then_some(out)
        }
    };
}

counters! {
    PACKETS: "",
    // Network: packets that never arrived (concealed by Opus) and reorder-window resets.
    CONCEALED: "packets concealed",
    JITTER_RESETS: "jitter resets",
    JITTER_TRIMMED: "late packets trimmed",
    // Packets that came after their turn (still played; the delay grew), and lost packets
    // rebuilt from the next one's FEC copy instead of guessed.
    JITTER_LATE: "late packets played",
    FEC_REBUILT: "lost packets decoded with FEC",
    // Scheduling: the 20 ms media tick woke late and caught up, or stalled outright.
    LATE_TICKS: "late ticks",
    CATCH_UP_TICKS: "catch-up ticks",
    STALLS: "stalls (audio flushed)",
    // Speakers: speech interrupted at the device, latency shed, queue overflow.
    PLAYBACK_GAPS: "playback gaps",
    PLAYBACK_TRIMMED: "playback frames trimmed",
    PLAYBACK_DROPPED: "playback frames dropped",
    // Microphone: frames lost before they could be sent.
    CAPTURE_OVERRUNS: "microphone overruns",
    CAPTURE_DROPPED: "microphone frames dropped",
    // Sound the system lost before RustCord could read it.
    CAPTURE_GAPS: "microphone gaps",
}
/// The worst lateness of a media tick since the last report, in milliseconds.
pub(crate) static WORST_LATE_MS: AtomicU32 = AtomicU32::new(0);

/// The microphone's way to the call, in 20 ms frames: heard from the device while not
/// muted, of those loud enough to be speech (over [`LOUD_DB`]), let through by the send
/// gate (sensitivity, push to talk, automatic sensitivity), and sent as Opus. Where the
/// numbers stop says why nobody hears you; summed for the call, logged when it ends.
pub(crate) static MIC_HEARD: AtomicU32 = AtomicU32::new(0);
pub(crate) static MIC_LOUD: AtomicU32 = AtomicU32::new(0);
pub(crate) static MIC_PASSED: AtomicU32 = AtomicU32::new(0);
pub(crate) static MIC_SENT: AtomicU32 = AtomicU32::new(0);
/// A frame this loud (dBFS, the microphone's own level) is someone talking, not a quiet room.
pub(crate) const LOUD_DB: f32 = -45.0;
/// Your voice's level over the frames sent, in tenths of a decibel below full scale: as the
/// microphone gave it, and as it went out after the automatic gain. A voice others find
/// too quiet is so already in the first, or only in the second.
static VOICE_IN: AtomicU32 = AtomicU32::new(0);
static VOICE_OUT: AtomicU32 = AtomicU32::new(0);
static VOICE_FRAMES: AtomicU32 = AtomicU32::new(0);
/// Speech sent at less than this (dBFS) is hard to hear beside others.
const QUIET_DB: f32 = -38.0;

/// A frame of your voice goes out: its level at the microphone and after the gain, in dBFS.
pub(crate) fn voice_sent(microphone: f32, sent: f32) {
    // (The pauses between words that the gate holds open for aren't the voice.)
    if sent < -60.0 {
        return;
    }
    let tenths = |db: f32| (db.clamp(-100.0, 0.0) * -10.0) as u32;
    VOICE_IN.fetch_add(tenths(microphone), Ordering::Relaxed);
    VOICE_OUT.fetch_add(tenths(sent), Ordering::Relaxed);
    VOICE_FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// Loud frames in half a minute with nothing sent that say the microphone is heard and
/// held back: 3 s of speech.
const HELD_BACK_FRAMES: u32 = 150;

/// The microphone counts since `since`, and the counts now.
#[derive(Clone, Copy, Default)]
struct Mic {
    heard: u32,
    loud: u32,
    passed: u32,
    sent: u32,
    voice: Voice,
}
/// Sums over `frames` frames (see [`VOICE_IN`]).
#[derive(Clone, Copy, Default)]
struct Voice {
    frames: u32,
    microphone: u32,
    sent: u32,
}
impl Voice {
    /// The average levels, in dBFS, of at least a second of speech.
    fn levels(self) -> Option<(f32, f32)> {
        let average = |sum: u32| -(sum as f32) / self.frames as f32 / 10.0;
        (self.frames >= 50).then(|| (average(self.microphone), average(self.sent)))
    }
}
impl Mic {
    fn now() -> Self {
        Self {
            heard: MIC_HEARD.load(Ordering::Relaxed),
            loud: MIC_LOUD.load(Ordering::Relaxed),
            passed: MIC_PASSED.load(Ordering::Relaxed),
            sent: MIC_SENT.load(Ordering::Relaxed),
            voice: Voice {
                frames: VOICE_FRAMES.load(Ordering::Relaxed),
                microphone: VOICE_IN.load(Ordering::Relaxed),
                sent: VOICE_OUT.load(Ordering::Relaxed),
            },
        }
    }
    fn since(self, before: Self) -> Self {
        Self {
            heard: self.heard.wrapping_sub(before.heard),
            loud: self.loud.wrapping_sub(before.loud),
            passed: self.passed.wrapping_sub(before.passed),
            sent: self.sent.wrapping_sub(before.sent),
            voice: Voice {
                frames: self.voice.frames.wrapping_sub(before.voice.frames),
                microphone: self.voice.microphone.wrapping_sub(before.voice.microphone),
                sent: self.voice.sent.wrapping_sub(before.voice.sent),
            },
        }
    }
    fn describe(self) -> String {
        let voice = self.voice.levels().map_or_else(String::new, |(microphone, sent)| {
            format!("; your voice {microphone:.0} dB at the microphone, {sent:.0} dB sent")
        });
        format!(
            "{} frames heard, {} loud, {} let through, {} sent{voice}",
            self.heard, self.loud, self.passed, self.sent
        )
    }
    /// Where loud speech stopped, if it did.
    fn held_back(self) -> Option<&'static str> {
        if self.loud < HELD_BACK_FRAMES || self.sent > 0 {
            return None;
        }
        Some(if self.passed == 0 {
            "the send gate let none of it through (input sensitivity, automatic sensitivity or push to talk)"
        } else {
            "frames passed the send gate but none went out (the call isn't sending)"
        })
    }
}

pub(crate) fn count(counter: &AtomicU32) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Logs the counters every 30 s from the media loop.
pub(crate) struct Reporter {
    next: Instant,
    /// The microphone counts when the call began and at the last report.
    call: Mic,
    last: Mic,
}
impl Default for Reporter {
    fn default() -> Self {
        // A previous call's leftovers are not this call's.
        let _ = drain();
        WORST_LATE_MS.store(0, Ordering::Relaxed);
        let mic = Mic::now();
        Self { next: Instant::now() + Duration::from_secs(30), call: mic, last: mic }
    }
}
impl Reporter {
    pub(crate) fn tick(&mut self, now: Instant) {
        if now < self.next {
            return;
        }
        self.next = now + Duration::from_secs(30);
        let mic = Mic::now();
        let window = mic.since(self.last);
        self.last = mic;
        if let Some(why) = window.held_back() {
            log::warn!("voice: the microphone hears you but nothing is sent: {why} ({})", window.describe());
        }
        if let Some((microphone, sent)) = window.voice.levels().filter(|(_, sent)| *sent < QUIET_DB) {
            log::warn!("voice: you are quiet to others: your voice {microphone:.0} dB at the microphone, {sent:.0} dB sent");
        }
        let packets = PACKETS.load(Ordering::Relaxed);
        let worst = WORST_LATE_MS.swap(0, Ordering::Relaxed);
        if let Some(summary) = drain() {
            log::warn!("voice health (30 s, {packets} packets received): {summary}; worst tick delay {worst} ms");
        } else {
            PACKETS.store(0, Ordering::Relaxed);
        }
    }
}
impl Drop for Reporter {
    fn drop(&mut self) {
        log::info!("voice: microphone this call: {}", Mic::now().since(self.call).describe());
        let packets = PACKETS.load(Ordering::Relaxed);
        let worst = WORST_LATE_MS.swap(0, Ordering::Relaxed);
        if let Some(summary) = drain() {
            log::warn!("voice health (end of call, {packets} packets received): {summary}; worst tick delay {worst} ms");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counters_drain_to_a_summary_once() {
        // Other tests count too (the counters are process-wide): only presence is checked.
        count(&CONCEALED);
        count(&STALLS);
        count(&PACKETS);
        let summary = drain().unwrap();
        assert!(summary.contains("packets concealed ") && summary.contains("stalls (audio flushed) "), "{summary}");
        assert!(!summary.contains("  "));
    }

    #[test]
    fn your_voices_level_is_told_once_there_is_a_second_of_it() {
        let voice = |frames| Voice { frames, microphone: frames * 420, sent: frames * 213 };
        assert_eq!(voice(49).levels(), None);
        assert_eq!(voice(500).levels(), Some((-42.0, -21.3)));
        let mic = Mic { voice: voice(500), heard: 1500, loud: 600, passed: 500, sent: 500 };
        assert!(mic.describe().ends_with("500 sent; your voice -42 dB at the microphone, -21 dB sent"));
    }

    #[test]
    fn loud_speech_that_never_goes_out_says_where_it_stopped() {
        let quiet = Mic { voice: Voice::default(), heard: 1500, loud: 20, passed: 0, sent: 0 };
        assert_eq!(quiet.held_back(), None, "a quiet room isn't held back");
        let gated = Mic { voice: Voice::default(), heard: 1500, loud: 600, passed: 0, sent: 0 };
        assert!(gated.held_back().unwrap().contains("send gate"));
        let stuck = Mic { voice: Voice::default(), heard: 1500, loud: 600, passed: 590, sent: 0 };
        assert!(stuck.held_back().unwrap().contains("isn't sending"));
        let fine = Mic { voice: Voice::default(), heard: 1500, loud: 600, passed: 590, sent: 590 };
        assert_eq!(fine.held_back(), None);
    }
}
