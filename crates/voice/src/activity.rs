// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/activity.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//! Display activity, microphone levels and the send gate.
/// The level (dBFS) [`hold`] shows someone as speaking above.
pub(crate) const SPEAKING_DB: i16 = -45;

// (A -45 dBFS level threshold detects sound, not speech: steady noise above it shows as talking.)
pub(crate) fn hold(energy: f32, previous: u8) -> u8 {
    if energy.is_finite() && energy > 960.0 * 0.000_031_623 {
        10 // 200 ms at the transport's 20 ms cadence.
    } else {
        previous.saturating_sub(1)
    }
}

/// Finite RMS level for the local preview meter, clamped to its display range.
pub(crate) fn level_db(frame: &[f32; 960]) -> f32 {
    let energy: f32 = frame
        .iter()
        .filter(|s| s.is_finite())
        .map(|s| s.clamp(-1.0, 1.0).powi(2))
        .sum();
    (10.0 * (energy / 960.0).max(1e-10).log10()).clamp(-100.0, 0.0)
}

/// Frames the gate keeps from before it opens. With Voice Isolation it opens on the first
/// voiced frame, and a word's unvoiced start ("s", "f", a "t") can come up to 60 ms before it.
const KEPT: usize = 3;

/// Manual sensitivity with 3 dB hysteresis, 200 ms release and a 5 ms click-free ramp.
///
/// The gate decides per 20 ms frame, so the soft start of a word ("h", "f", "s") usually
/// sits in the frame before the one loud enough to open it. That frame is kept, and when
/// the gate opens it goes out first ([`InputGate::take_lead`]), so words are not clipped;
/// each burst of speech is sent 20 ms later for it. With Voice Isolation the last three
/// frames go out first (60 ms later), because there only a voice opens the gate.
pub(crate) struct InputGate {
    effects: crate::effects::Processor,
    remaining: u8,
    gain: f32,
    /// The last frames the gate dropped, oldest first; the newest `kept` of them count.
    previous: [[f32; 960]; KEPT],
    kept: usize,
    /// How many of those (the newest), ramped in, go out before the frame the gate has
    /// just opened on.
    lead: usize,
}
impl Default for InputGate {
    fn default() -> Self {
        Self { effects: Default::default(), remaining: 0, gain: 0.0, previous: [[0.0; 960]; KEPT], kept: 0, lead: 0 }
    }
}
impl InputGate {
    /// `threshold`: dBFS, or `i16::MIN` for Push to Talk held and `i16::MAX` released;
    /// `None` sends everything. `speech` is Voice Isolation's verdict on the frame (`None`
    /// while it is off): with it, only speech above the threshold opens the gate or keeps
    /// it open, and once open, a voice up to 15 dB below the threshold does. Typing and
    /// breathing in a pause stay home, while anything within 300 ms of a voice goes out with
    /// it, so sentences come through whole.
    pub fn apply(&mut self, frame: &mut [f32; 960], threshold: Option<i16>, speech: Option<bool>) -> bool {
        self.lead = 0;
        let Some(threshold) = threshold else {
            self.gain = 1.0;
            self.remaining = 0;
            self.forget();
            return true;
        };
        let closing = self.remaining > 0;
        let held = threshold == i16::MIN;
        // Voice Isolation leaves nothing but the voice, so the quiet end of a sentence can
        // hold the gate open where it would otherwise be the room.
        let (slack, release) = if speech.is_some() { (15.0, 15) } else { (3.0, 10) };
        // Push to Talk let go: closed at once, without the gate's release (its release
        // delay has run out by now).
        let shut = threshold == i16::MAX;
        // (Never under the quietest level there is, or digital silence would hold it open.)
        let threshold = (f32::from(threshold.clamp(-100, 0)) - if closing { slack } else { 0.0 }).max(-100.0);
        if shut {
            self.remaining = 0;
        } else if speech != Some(false) && level_db(frame) > threshold {
            self.remaining = release;
        } else {
            self.remaining = self.remaining.saturating_sub(1);
        }
        let open = self.remaining > 0;
        if shut && self.gain == 0.0 {
            // (Nor is any of it kept: it must not go out as a lead-in once the key is held.)
            self.forget();
            frame.fill(0.0);
            self.effects.reset();
            return false;
        }
        if !open && self.gain == 0.0 {
            self.previous.copy_within(1.., 0);
            self.previous[KEPT - 1] = *frame;
            self.kept = (self.kept + 1).min(KEPT);
            frame.fill(0.0);
            self.effects.reset();
            return false;
        }
        // Opening from silence: the ramp goes on the lead-in. Push to Talk sends nothing
        // from before the key went down.
        if self.gain == 0.0 && !held {
            let lead = self.kept.min(if speech.is_some() { KEPT } else { 1 });
            for kept in &mut self.previous[KEPT - lead..] {
                ramp(&mut self.gain, kept, 1.0 / 240.0);
            }
            self.lead = lead;
        }
        self.kept = 0;
        ramp(&mut self.gain, frame, if open { 1.0 / 240.0 } else { -1.0 / 240.0 });
        // Never put closed-gate speech into an echo or pitch delay. Apply
        // the same effects to the lead-in, before adding soundboard audio.
        self.effects.apply(&mut self.previous[KEPT - self.lead..], frame);
        true
    }
    /// The lead-in frames, oldest first, to send before the one [`InputGate::apply`] just
    /// opened on (none on any other frame).
    pub fn take_lead(&mut self) -> &[[f32; 960]] {
        let lead = std::mem::take(&mut self.lead);
        &self.previous[KEPT - lead..]
    }
    /// Drop the kept frames, for when the audio after them is not continuous (muted, a reset).
    pub fn forget(&mut self) {
        self.kept = 0;
        self.lead = 0;
    }
}

fn ramp(gain: &mut f32, frame: &mut [f32; 960], step: f32) {
    for sample in frame {
        *gain = (*gain + step).clamp(0.0, 1.0);
        *sample *= *gain;
    }
}

pub(crate) fn hold_at(energy: f32, previous: u8, threshold: i16) -> u8 {
    if energy.is_finite()
        && energy > 960.0 * 10.0_f32.powf(f32::from(threshold.clamp(-100, 0)) / 10.0)
    {
        10
    } else {
        previous.saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Device-free part of Serein's `audio::debug_processing_check`.
    #[test]
    fn energy_gate_opens_ramps_and_releases_after_200ms() {
        let mut gate = InputGate::default();
        let mut quiet = [0.0001; 960];
        assert!(!gate.apply(&mut quiet, Some(-55), None) && quiet == [0.0; 960]);
        let mut speech = [0.1; 960];
        assert!(gate.apply(&mut speech, Some(-55), None));
        let lead = gate.take_lead()[0];
        assert!(lead[0] < lead[959], "opening ramps instead of clicking");
        for _ in 0..11 {
            gate.apply(&mut [0.0; 960], Some(-55), None);
        }
        assert!(!gate.apply(&mut [0.0; 960], Some(-55), None));
        let mut quiet = [0.0001; 960];
        assert!(gate.apply(&mut quiet, None, None) && quiet == [0.0001; 960]);
        assert!(level_db(&[0.0; 960]) <= -100.0);
        assert!((level_db(&[1.0; 960])).abs() < 0.001);
        assert!(level_db(&[f32::NAN; 960]).is_finite());
    }

    #[test]
    fn a_key_let_go_closes_the_gate_at_once_and_leaves_nothing_behind() {
        for before in [i16::MIN, -55] {
            let mut gate = InputGate::default();
            assert!(gate.apply(&mut [0.1; 960], Some(before), None));
            // The frame the key changes on fades out in 5 ms, and that was it.
            let mut last = [0.1; 960];
            assert!(gate.apply(&mut last, Some(i16::MAX), None));
            assert!(last[0] > 0.09 && last[240..] == [0.0; 720]);
            let mut cough = [0.5; 960];
            assert!(!gate.apply(&mut cough, Some(i16::MAX), Some(true)) && cough == [0.0; 960]);
            // Back to voice activity: the cough isn't sent as the next word's start.
            assert!(gate.apply(&mut [0.1; 960], Some(-55), None) && gate.take_lead().is_empty());
        }
    }

    #[test]
    fn isolation_opens_on_a_voice_with_its_start_and_holds_through_the_pause() {
        let mut gate = InputGate::default();
        // Loud, but not speech (a key strike, a breath): it stays home.
        assert!(!gate.apply(&mut [0.1; 960], Some(-55), Some(false)));
        // A voice under the manual sensitivity doesn't open the gate either.
        assert!(!gate.apply(&mut [0.000_5; 960], Some(-55), Some(true)));
        // A word's unvoiced start, then its vowel: the 60 ms before the vowel go out first.
        for level in [0.01, 0.02, 0.03] {
            assert!(!gate.apply(&mut [level; 960], Some(-55), Some(false)));
        }
        let mut vowel = [0.1; 960];
        assert!(gate.apply(&mut vowel, Some(-55), Some(true)));
        let lead = gate.take_lead();
        assert_eq!(lead.len(), 3);
        assert!((lead[0][0] - 0.01 / 240.0).abs() < 1e-9, "the ramp is on the oldest");
        assert_eq!((lead[0][959], lead[1], lead[2]), (0.01, [0.02; 960], [0.03; 960]));
        assert_eq!(vowel, [0.1; 960]);
        assert!(gate.take_lead().is_empty());
        // Whatever comes in the next 300 ms goes out with the voice, then the gate fades.
        for _ in 0..14 {
            let mut pause = [0.1; 960];
            assert!(gate.apply(&mut pause, Some(-55), Some(false)) && pause == [0.1; 960]);
        }
        let mut tail = [0.1; 960];
        assert!(gate.apply(&mut tail, Some(-55), Some(false)));
        assert!(tail[0] > 0.09 && tail[959] == 0.0);
        assert!(!gate.apply(&mut [0.1; 960], Some(-55), Some(false)));
    }

    #[test]
    fn isolation_lets_a_sentence_trail_off() {
        let mut gate = InputGate::default();
        assert!(gate.apply(&mut [0.01; 960], Some(-50), Some(true)));
        // The quiet end of a sentence, at -60 dBFS, for half a second.
        for _ in 0..25 {
            assert!(gate.apply(&mut [0.001; 960], Some(-50), Some(true)));
        }
        // It would not have opened the gate, and without Voice Isolation it may be the room.
        assert!(!InputGate::default().apply(&mut [0.001; 960], Some(-50), Some(true)));
    }

    #[test]
    fn opening_sends_the_word_start_first() {
        let mut gate = InputGate::default();
        let mut onset = [0.0005; 960]; // -66 dBFS: below the gate, but part of the word.
        assert!(!gate.apply(&mut [0.0001; 960], Some(-55), None));
        assert!(!gate.apply(&mut onset, Some(-55), None));
        assert!(gate.take_lead().is_empty());
        let mut speech = [0.1; 960];
        assert!(gate.apply(&mut speech, Some(-55), None));
        let lead = gate.take_lead();
        assert_eq!(lead.len(), 1, "one frame without Voice Isolation");
        assert!((lead[0][0] - 0.0005 / 240.0).abs() < 1e-9, "the ramp is on the lead-in");
        assert_eq!(lead[0][959], 0.0005);
        assert!(speech.iter().all(|s| *s == 0.1), "the opening frame at full level");
        assert!(gate.take_lead().is_empty());
        // While open, nothing extra is sent.
        assert!(gate.apply(&mut [0.1; 960], Some(-55), None) && gate.take_lead().is_empty());
        // Push to Talk: nothing from before the key went down.
        let mut gate = InputGate::default();
        assert!(!gate.apply(&mut [0.1; 960], Some(i16::MAX), None));
        assert!(gate.apply(&mut [0.1; 960], Some(i16::MIN), None) && gate.take_lead().is_empty());
        // A muted stretch in between drops the kept frame.
        let mut gate = InputGate::default();
        assert!(!gate.apply(&mut [0.0005; 960], Some(-55), None));
        gate.forget();
        assert!(gate.apply(&mut [0.1; 960], Some(-55), None) && gate.take_lead().is_empty());
    }

    #[test]
    fn the_lowest_sensitivity_lets_a_whisper_through_but_not_silence() {
        let mut gate = InputGate::default();
        // -90 dBFS: under the old -80 floor.
        let whisper = [10f32.powf(-90.0 / 20.0); 960];
        assert!(!gate.apply(&mut { whisper }, Some(-80), None));
        assert!(gate.apply(&mut { whisper }, Some(-100), None));
        let sent = (0..20).filter(|_| gate.apply(&mut [0.0; 960], Some(-100), None)).count();
        assert_eq!(sent, 10, "digital silence closes it after 200 ms");
        assert_eq!(hold_at(whisper.iter().map(|s| s * s).sum(), 0, -100), 10);
        assert_eq!(hold_at(whisper.iter().map(|s| s * s).sum(), 0, -80), 0);
    }

    #[test]
    fn activity_holds_for_ten_ticks() {
        let loud = 960.0 * 0.01;
        assert_eq!(hold(loud, 0), 10);
        assert_eq!(hold(0.0, 10), 9);
        assert_eq!(hold(f32::NAN, 1), 0);
        assert_eq!(hold_at(loud, 0, -55), 10);
        assert_eq!(hold_at(960.0 * 1e-7, 3, -55), 2);
    }
}
