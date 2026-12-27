// RustCord addition (not from Serein); MIT OR Apache-2.0 like the rest of the crate.
//! "Echo Cancellation": what the speakers play is taken back out of the microphone, so the
//! others in the call don't hear themselves. This is WebRTC's AEC3, the canceller behind
//! Discord's own setting, through sonora, a pure-Rust port of WebRTC's audio processing.
//!
//! The reference is what the speaker callback actually played (the call, Go Live audio and
//! "Listen to Microphone", after the speaker volume), 20 ms at a time (`audio.rs`). The
//! worker hands over each turn's played frames before that turn's microphone frames, the
//! order the devices produced them in. AEC3 finds the delay between the two streams itself
//! (device buffers, Bluetooth: up to about 450 ms) and follows it when it changes.
//!
//! It works on 10 ms at 48 kHz, split into three bands as WebRTC does on desktop, and adds
//! about 9 ms to the microphone path.
//!
//! AEC3 turns the microphone down whenever the others talk until it has learned an echo, and
//! on headphones there is none to learn: talking over someone, a voice lost words. So its
//! result is only used while an echo may be there ([`Leak`]), or once AEC3 is taking one out:
//! the sound can move to speakers, or get louder, after a headset was all there was.
use crate::Frame;
use sonora::config::{EchoCanceller, MaxProcessingRate, Pipeline};
use sonora::{AudioProcessing, Config, StreamConfig};

/// 10 ms at 48 kHz: the canceller's frame.
const HOP: usize = 480;

pub(crate) struct Canceller {
    apm: AudioProcessing,
    /// The 10 ms being processed: sonora reads and writes separate buffers.
    scratch: [f32; HOP],
    leak: Leak,
    found: Found,
    /// The microphone as it came in, as late as the canceller makes it.
    late: [f32; DELAY],
    /// How much of the canceller's result is used: 1 or 0, ramped over a frame.
    used: f32,
}

/// Samples the canceller adds (its band filters).
const DELAY: usize = 461;

/// Whether AEC3 is taking an echo out, by its echo return loss enhancement: how much of the
/// played sound it removes. That stays near 0 without an echo, whoever talks, and stands
/// still when there is nothing to remove any more, so it only counts while it moves.
#[derive(Default)]
struct Found {
    enhancement: f64,
    /// Frames of others talking until it no longer counts.
    left: u16,
}
impl Found {
    const LEAST_DB: f64 = 6.0;
    /// What one move adds: a chance one isn't enough.
    const MOVE: u16 = 25;
    const ENOUGH: u16 = 50;
    /// Four seconds more than enough: longer than a microphone shuts itself between words.
    const MOST: u16 = 250;

    /// After the next frame, while others talk or not.
    fn still(&mut self, enhancement: f64, talking: bool) -> bool {
        if enhancement != self.enhancement && enhancement > Self::LEAST_DB {
            self.left = (self.left + Self::MOVE).min(Self::MOST);
        } else if talking {
            self.left = self.left.saturating_sub(1);
        }
        self.enhancement = enhancement;
        self.left > Self::ENOUGH
    }
}

/// The most of what the speakers play that can be coming back through the microphone.
///
/// An echo of something loud has to show up within half a second, so a second in which the
/// microphone stays quiet while someone else talks tells: an echo is no louder than what was
/// heard. If all that was heard is a steady room, it has to be far below even that, or the
/// room would get louder and quieter with their voice. The second that says most counts, and
/// wears off in half a minute or so of others talking, in case the sound moved to speakers.
struct Leak {
    /// Power of the last frames, the newest last.
    played: [f32; Leak::SECOND + Leak::LATEST],
    heard: [f32; Leak::SECOND],
    /// The loudest frame played since the last one from the microphone.
    playing: f32,
    /// dB below what is played.
    most: f32,
}
impl Default for Leak {
    fn default() -> Self {
        Self { played: [0.0; _], heard: [0.0; _], playing: 0.0, most: 0.0 }
    }
}
impl Leak {
    /// In 20 ms frames.
    const SECOND: usize = 50;
    /// The latest an echo comes back.
    const LATEST: usize = 25;
    /// Quieter than this (-50 dBFS), what is played says nothing.
    const LOUD: f32 = 1e-5;
    /// Quieter than this (-90 dBFS), the microphone is switched off and says nothing.
    const OFF: f32 = 1e-9;
    /// An echo this far down is no longer noticed.
    const UNHEARD_DB: f32 = -40.0;
    /// Nothing is known better than this, so that all of it wears off.
    const SURE_DB: f32 = -55.0;
    /// Half a dB a second.
    const WEARS_OFF_DB: f32 = 0.01;

    fn played(&mut self, frame: &Frame) {
        self.playing = self.playing.max(power(frame));
    }
    /// Whether an echo may be in the microphone, after its next frame.
    fn heard(&mut self, frame: &Frame) -> bool {
        self.played.copy_within(1.., 0);
        self.heard.copy_within(1.., 0);
        self.played[Self::SECOND + Self::LATEST - 1] = std::mem::take(&mut self.playing);
        self.heard[Self::SECOND - 1] = power(frame);
        let loudest = |powers: &[f32]| powers.iter().fold(0.0f32, |a, b| a.max(*b));
        // What was played in the first half of the second has come back by its end.
        let played = loudest(&self.played[Self::LATEST..Self::SECOND]);
        let heard = loudest(&self.heard);
        if played > Self::LOUD {
            self.most = (self.most + Self::WEARS_OFF_DB).min(0.0);
            if heard > Self::OFF {
                let most = (heard / played).min(self.in_a_steady_room(heard).unwrap_or(f32::MAX));
                self.most = self.most.min((10.0 * most.log10()).max(Self::SURE_DB));
            }
        }
        self.most > Self::UNHEARD_DB && self.talking()
    }
    /// Whether something was played that may still be coming back.
    fn talking(&self) -> bool {
        self.played[Self::LATEST..].iter().any(|power| *power > Self::LOUD)
    }
    /// The most echo that can hide in a second of steady sound (none if it isn't): how far
    /// the microphone's power follows the played one, for the delay at which it does most,
    /// and three standard errors more.
    fn in_a_steady_room(&self, loudest: f32) -> Option<f32> {
        const N: f32 = Leak::SECOND as f32;
        let mean = self.heard.iter().sum::<f32>() / N;
        if loudest > 2.0 * mean {
            return None;
        }
        let spread = self.heard.iter().map(|heard| (heard - mean).powi(2)).sum::<f32>();
        self.played.windows(Self::SECOND).map(|played| {
            let average = played.iter().sum::<f32>() / N;
            let (mut varies, mut together) = (0.0, 0.0);
            for (played, heard) in played.iter().zip(&self.heard) {
                varies += (played - average).powi(2);
                together += (played - average) * (heard - mean);
            }
            let follows = together / varies;
            let error = ((spread - follows * together).max(0.0) / (N - 2.0) / varies).sqrt();
            let most = follows + 3.0 * error;
            // (Nothing or something steady played says nothing.)
            if most.is_finite() { most.max(0.0) } else { f32::MAX }
        }).reduce(f32::max)
    }
}

fn power(frame: &Frame) -> f32 {
    frame.iter().map(|sample| sample * sample).sum::<f32>() / frame.len() as f32
}

impl Default for Canceller {
    fn default() -> Self {
        let config = Config {
            pipeline: Pipeline {
                // The call's own rate: no resampling inside (32 kHz cost more).
                maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                multi_channel_render: false,
                multi_channel_capture: false,
                ..Pipeline::default()
            },
            // Includes the high-pass filter on the microphone that AEC3 expects.
            echo_canceller: Some(EchoCanceller::default()),
            ..Config::default()
        };
        let mono = StreamConfig::new(48_000, 1);
        Self {
            apm: AudioProcessing::builder()
                .config(config)
                .capture_config(mono)
                .render_config(mono)
                .build(),
            scratch: [0.0; HOP],
            leak: Leak::default(),
            found: Found::default(),
            late: [0.0; DELAY],
            used: 1.0,
        }
    }
}
impl Canceller {
    /// For the same devices again: what `known` had found out about an echo between them.
    pub fn knowing(known: f32) -> Self {
        Self { leak: Leak { most: known, ..Leak::default() }, ..Self::default() }
    }
    /// The most echo there can be, in dB below what is played.
    pub fn known(&self) -> f32 {
        self.leak.most
    }
    /// 20 ms the speakers played.
    pub fn played(&mut self, frame: &Frame) {
        self.leak.played(frame);
        for hop in frame.chunks_exact(HOP) {
            // Nothing changes the played audio, so its copy is discarded. (Only an invalid
            // stream format fails, and this one is fixed.)
            let _ = self.apm.process_render_f32(&[hop], &mut [&mut self.scratch]);
        }
    }
    /// 20 ms of microphone, with the echo taken out in place if there is one.
    pub fn capture(&mut self, frame: &mut Frame) {
        let mut echo = self.leak.heard(frame);
        let enhancement = self.apm.statistics().echo_return_loss_enhancement.unwrap_or(0.0);
        if self.found.still(enhancement, self.leak.talking()) {
            // Whatever a quiet second said: the microphone was shut, or the sound has moved.
            self.leak.most = 0.0;
            echo = true;
        }
        let step = if echo { 1.0 } else { -1.0 } / frame.len() as f32;
        let mut raw = [0.0; DELAY + 960];
        raw[..DELAY].copy_from_slice(&self.late);
        raw[DELAY..].copy_from_slice(frame);
        self.late.copy_from_slice(&raw[960..]);
        for hop in frame.chunks_exact_mut(HOP) {
            self.scratch.copy_from_slice(hop);
            let _ = self.apm.process_capture_f32(&[&self.scratch], &mut [hop]);
        }
        for (sample, raw) in frame.iter_mut().zip(&raw) {
            self.used = (self.used + step).clamp(0.0, 1.0);
            *sample = raw + (*sample - raw) * self.used;
        }
    }
}

/// A test call: `seconds` of something like speech from the far end (noise through a 500 Hz
/// resonance, in syllable-rate bursts) and its echo `delay_ms` later, through a speaker,
/// room and microphone path with two reflections.
#[cfg(test)]
pub(crate) fn test_call(seconds: usize, delay_ms: usize) -> (Vec<f32>, Vec<f32>) {
    let total = 48_000 * seconds;
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    };
    let (radius, angle) = (0.98f32, 2.0 * std::f32::consts::PI * 500.0 / 48_000.0);
    let (mut y1, mut y2) = (0.0f32, 0.0f32);
    let far: Vec<f32> = (0..total)
        .map(|n| {
            let y = noise() + 2.0 * radius * angle.cos() * y1 - radius * radius * y2;
            (y2, y1) = (y1, y);
            let syllables = 0.5 + 0.5 * (n as f32 * 2.0 * std::f32::consts::PI * 4.0 / 48_000.0).sin();
            y * 0.02 * syllables * syllables
        })
        .collect();
    let delay = 48 * delay_ms;
    let at = |n: usize, back: usize| n.checked_sub(back).map_or(0.0, |i| far[i]);
    let echo = (0..total)
        .map(|n| 0.1 * (at(n, delay) + 0.4 * at(n, delay + 48 * 7) + 0.1 * at(n, delay + 48 * 23)))
        .collect();
    (far, echo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(samples: &[f32], k: usize) -> Frame {
        samples[k * 960..(k + 1) * 960].try_into().unwrap()
    }
    fn energy_db(samples: &[f32]) -> f64 {
        let energy: f64 = samples.iter().map(|s| f64::from(*s).powi(2)).sum();
        10.0 * (energy / samples.len() as f64).max(1e-20).log10()
    }

    #[test]
    fn removes_the_echo_and_keeps_your_voice() {
        // Four seconds of the far end talking, then one of you talking alone (a 1 kHz tone).
        let (far, echo) = test_call(5, 80);
        let voice = |n: usize| 0.05 * (2.0 * std::f32::consts::PI * 1_000.0 * n as f32 / 48_000.0).sin();
        let mic: Vec<f32> = (0..far.len()).map(|n| if n < 4 * 48_000 { echo[n] } else { voice(n) }).collect();
        let mut canceller = Canceller::default();
        let mut out = Vec::with_capacity(mic.len());
        for k in 0..far.len() / 960 {
            let played = if k < 200 { frame(&far, k) } else { [0.0; 960] };
            canceller.played(&played);
            let mut heard = frame(&mic, k);
            canceller.capture(&mut heard);
            out.extend_from_slice(&heard);
        }
        let second = 3 * 48_000..4 * 48_000;
        let removed = energy_db(&mic[second.clone()]) - energy_db(&out[second]);
        assert!(removed > 25.0, "the echo is only {removed:.1} dB quieter");
        let alone = 4 * 48_000 + 4_800..5 * 48_000;
        let kept = energy_db(&out[alone.clone()]) - energy_db(&mic[alone]);
        assert!(kept.abs() < 1.0, "your voice changed by {kept:.1} dB");
    }

    /// Talking over a friend on a headset, in a room at -60 dBFS: nothing comes back, so
    /// nothing may be turned down once a pause has shown that, nor in the next call.
    #[test]
    fn a_headset_keeps_your_voice_whole_while_others_talk() {
        let (far, _) = test_call(6, 80);
        let mut seed = 1u32;
        let mic: Vec<f32> = (0..far.len())
            .map(|n| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let t = n as f32 / 48_000.0;
                let syllables = (t * 3.0 * std::f32::consts::TAU).sin().max(0.0);
                let voice = if t < 2.0 { 0.0 } else { 0.05 * syllables * (t * 300.0 * std::f32::consts::TAU).sin() };
                voice + seed as i32 as f32 / i32::MAX as f32 * 0.0017
            })
            .collect();
        let call = |mut canceller: Canceller, from: usize| {
            let mut most = 0.0f64;
            for k in from..far.len() / 960 {
                canceller.played(&frame(&far, k));
                let mut out = frame(&mic, k);
                canceller.capture(&mut out);
                // (The first half second ramps in from nothing.)
                if k >= 105.max(from + 25) {
                    let due = &mic[k * 960 - DELAY..(k + 1) * 960 - DELAY];
                    most = most.max((energy_db(&out) - energy_db(due)).abs());
                }
            }
            (most, canceller.known())
        };
        let (changed, known) = call(Canceller::default(), 0);
        assert!(changed < 0.5, "your voice changed by up to {changed:.1} dB");
        let (changed, _) = call(Canceller::knowing(known), 100);
        assert!(changed < 0.5, "and by {changed:.1} dB in the next call");
    }

    /// How far the echo is taken down in each second of `mic`, by a canceller that took these
    /// devices for a headset.
    fn removed_each_second(far: &[f32], mic: &[f32], known: f32) -> Vec<f64> {
        let mut canceller = Canceller::knowing(known);
        let mut out = Vec::with_capacity(mic.len());
        for k in 0..far.len() / 960 {
            canceller.played(&frame(far, k));
            let mut heard = frame(mic, k);
            canceller.capture(&mut heard);
            out.extend_from_slice(&heard);
        }
        out.chunks(48_000).zip(mic.chunks(48_000)).map(|(out, mic)| energy_db(mic) - energy_db(out)).collect()
    }

    /// The headset is taken off and the sound moved to speakers under the same device name.
    #[test]
    fn an_echo_where_there_was_none_is_cancelled() {
        let (far, echo) = test_call(12, 80);
        let removed = removed_each_second(&far, &echo, Leak::SURE_DB);
        assert!(removed[4..].iter().all(|removed| *removed > 20.0), "{removed:.0?}");
    }

    /// The volume is turned up during the call.
    #[test]
    fn an_echo_that_gets_louder_is_cancelled() {
        let (far, echo) = test_call(16, 80);
        let mic: Vec<f32> = echo.iter().enumerate().map(|(n, s)| if n < 4 * 48_000 { s * 0.003 } else { *s }).collect();
        let removed = removed_each_second(&far, &mic, 0.0);
        assert!(removed[8..].iter().all(|removed| *removed > 20.0), "{removed:.0?}");
    }

    /// A microphone with noise suppression of its own shuts now and then, which says nothing
    /// about the echo it lets through when open.
    #[test]
    fn a_microphone_that_shuts_itself_does_not_hide_the_echo() {
        let (far, echo) = test_call(24, 80);
        let mic: Vec<f32> = echo.iter().enumerate().map(|(n, s)| if n / 48_000 % 6 < 2 { s * 0.001 } else { *s }).collect();
        let removed = removed_each_second(&far, &mic, 0.0);
        let open: Vec<f64> = (12..24).filter(|n| n % 6 >= 3).map(|n| removed[n]).collect();
        assert!(open.iter().all(|removed| *removed > 20.0), "{open:.0?}");
    }

    /// Nor while you talk over it at length, when AEC3 can't tell how well it does.
    #[test]
    fn talking_over_an_echo_does_not_let_it_through() {
        let (far, echo) = test_call(30, 80);
        let mut canceller = Canceller::default();
        for k in 0..far.len() / 960 {
            let second = k / 50;
            let mut heard = frame(&echo, k);
            for (n, sample) in heard.iter_mut().enumerate() {
                let t = (k * 960 + n) as f32 / 48_000.0;
                if second < 18 && second % 6 < 2 {
                    *sample *= 0.001;
                } else if second >= 18 {
                    *sample += 0.2 * (t * 3.0 * std::f32::consts::TAU).sin().max(0.0) * (t * 300.0 * std::f32::consts::TAU).sin();
                }
            }
            canceller.played(&frame(&far, k));
            canceller.capture(&mut heard);
            assert!(second < 16 || canceller.used == 1.0, "let through after {second} s");
            assert!(second < 16 || canceller.known() > Leak::UNHEARD_DB, "nor forgotten for the next call");
        }
    }

    /// Back on the headset under the same device name: your voice is left alone again, once
    /// a pause has shown that nothing comes back.
    #[test]
    fn an_echo_that_ends_lets_your_voice_be() {
        let (far, echo) = test_call(24, 80);
        let mut seed = 1u32;
        let mic: Vec<f32> = echo.iter().enumerate().map(|(n, echo)| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let t = n as f32 / 48_000.0;
            let voice = 0.05 * (t * 3.0 * std::f32::consts::TAU).sin().max(0.0) * (t * 300.0 * std::f32::consts::TAU).sin();
            (if t < 6.0 { *echo } else if (12.0..14.0).contains(&t) { 0.0 } else { voice }) + seed as i32 as f32 / i32::MAX as f32 * 0.0017
        }).collect();
        let removed = removed_each_second(&far, &mic, 0.0);
        assert!(removed[3..6].iter().all(|removed| *removed > 15.0), "{removed:.1?}");
        assert!(removed[14..].iter().all(|removed| removed.abs() < 0.5), "{removed:.1?}");
    }

    #[test]
    fn finds_a_long_echo_delay() {
        // A Bluetooth headset: the echo comes back 300 ms later.
        let (far, echo) = test_call(4, 300);
        let mut canceller = Canceller::default();
        let mut out = Vec::with_capacity(echo.len());
        for k in 0..far.len() / 960 {
            canceller.played(&frame(&far, k));
            let mut heard = frame(&echo, k);
            canceller.capture(&mut heard);
            out.extend_from_slice(&heard);
        }
        let second = 3 * 48_000..4 * 48_000;
        let removed = energy_db(&echo[second.clone()]) - energy_db(&out[second]);
        assert!(removed > 25.0, "the echo is only {removed:.1} dB quieter");
    }
}
