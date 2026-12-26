// RustCord addition (not from Serein); MIT OR Apache-2.0 like the rest of the crate.
//! "Automatic Gain Control", as Discord's: WebRTC's AGC2 (through sonora, the pure-Rust
//! port of WebRTC's audio processing that `echo.rs` also uses), with its adaptive digital
//! gain, its own speech detector and its limiter, at WebRTC's defaults except that the gain
//! moves twice as fast: a faint microphone is as loud as the others within a few words.
//!
//! It runs after noise suppression, where WebRTC runs it: the gain follows the speech
//! level and stops climbing in the pauses, so room noise is not pumped up between words.
//! It works on 10 ms at 48 kHz.
use crate::Frame;
use sonora::config::{AdaptiveDigital, GainController2, MaxProcessingRate, Pipeline};
use sonora::{AudioProcessing, Config, StreamConfig};

/// 10 ms at 48 kHz: AGC2's frame.
const HOP: usize = 480;

pub(crate) struct Agc {
    apm: AudioProcessing,
    scratch: [f32; HOP],
}

impl Default for Agc {
    fn default() -> Self {
        let config = Config {
            pipeline: Pipeline {
                maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                multi_channel_render: false,
                multi_channel_capture: false,
                ..Pipeline::default()
            },
            gain_controller2: Some(GainController2 {
                input_volume_controller: false,
                adaptive_digital: Some(AdaptiveDigital {
                    max_gain_change_db_per_second: 12.0,
                    ..AdaptiveDigital::default()
                }),
                ..GainController2::default()
            }),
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
        }
    }
}

impl Agc {
    /// Adjusts `frame` in place; returns how much louder it came out, in dB (what the send
    /// gate discounts, so the input sensitivity keeps meaning the microphone's own level).
    pub fn apply(&mut self, frame: &mut Frame) -> f32 {
        let before = crate::activity::level_db(frame);
        for hop in frame.chunks_exact_mut(HOP) {
            self.scratch.copy_from_slice(hop);
            // (Only an invalid stream format fails, and this one is fixed.)
            let _ = self.apm.process_capture_f32(&[&self.scratch], &mut [hop]);
        }
        for sample in frame.iter_mut() {
            if !sample.is_finite() {
                *sample = 0.0;
            }
        }
        if before <= -99.0 {
            return 0.0;
        }
        (crate::activity::level_db(frame) - before).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech-like test sound: noise through a 500 Hz resonance in syllable-rate bursts,
    /// at about `level_db` RMS while voiced.
    fn speech(seconds: usize, level_db: f32) -> Vec<f32> {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
        };
        let (mut y1, mut y2) = (0.0f32, 0.0f32);
        let r = 0.995f32;
        let w = 2.0 * std::f32::consts::PI * 500.0 / 48_000.0;
        let mut out: Vec<f32> = (0..48_000 * seconds)
            .map(|i| {
                let y = noise() + 2.0 * r * w.cos() * y1 - r * r * y2;
                y2 = y1;
                y1 = y;
                // About four syllables a second.
                let envelope = ((i as f32 / 48_000.0 * 4.0 * std::f32::consts::PI).sin()).max(0.0);
                y * envelope
            })
            .collect();
        let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
        let scale = 10f32.powf(level_db / 20.0) / rms.max(1e-9);
        out.iter_mut().for_each(|s| *s *= scale);
        out
    }

    fn level(samples: &[f32]) -> f32 {
        let energy = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
        10.0 * energy.max(1e-10).log10()
    }

    #[test]
    fn quiet_speech_is_raised_and_stays_under_full_scale() {
        let input = speech(8, -45.0);
        let mut agc = Agc::default();
        let mut output = Vec::with_capacity(input.len());
        for chunk in input.chunks_exact(960) {
            let mut frame: Frame = chunk.try_into().unwrap();
            agc.apply(&mut frame);
            output.extend_from_slice(&frame);
        }
        let tail = output.len() - 48_000 * 2;
        let raised = level(&output[tail..]) - level(&input[tail..]);
        assert!(raised > 6.0, "quiet speech raised: {raised} dB");
        assert!(output.iter().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn a_faint_voice_is_soon_as_loud_as_a_normal_one() {
        let after_four_seconds = |quieter_db: f32| {
            let mut agc = Agc::default();
            let gain = 10f32.powf(-quieter_db / 20.0);
            let mut output: Vec<f32> = (0..5 * 48_000).map(|i| crate::settings::deep_voice(i) * gain).collect();
            for frame in output.as_chunks_mut::<960>().0 {
                agc.apply(frame);
            }
            level(&output[4 * 48_000..])
        };
        let (faint, normal) = (after_four_seconds(26.0), after_four_seconds(6.0));
        assert!(normal - faint < 8.0, "a faint voice at {faint:.1} dB, a normal one at {normal:.1} dB");
    }

    #[test]
    fn silence_stays_silent() {
        let mut agc = Agc::default();
        for _ in 0..100 {
            let mut frame = [0.0; 960];
            assert_eq!(agc.apply(&mut frame), 0.0);
            assert!(frame.iter().all(|s| s.abs() < 1e-6));
        }
    }
}
