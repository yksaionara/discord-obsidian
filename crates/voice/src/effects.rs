//! Microphone effects at 48 kHz. Everything runs sample by sample on the
//! audio worker. Only pitch shifting needs to delay the dry signal.

use crate::Frame;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct VoiceEffects {
    pub eq: [i8; 3],
    pub pitch: i8,
    pub echo: u8,
    pub robot: bool,
    pub radio: bool,
}

// A single load gives the worker a consistent preset, with no lock.
static CURRENT: AtomicU64 = AtomicU64::new(0);

pub fn set_voice_effects(effects: VoiceEffects) {
    let [a, b, c] = effects.eq;
    CURRENT.store(u64::from_le_bytes([a as u8, b as u8, c as u8, effects.pitch as u8,
        effects.echo, effects.robot as u8, effects.radio as u8, 0]), Ordering::Relaxed);
}

#[derive(Default)]
pub(crate) struct Processor {
    key: u64,
    filter: Option<Filter>,
}

impl Processor {
    pub fn reset(&mut self) {
        if self.key != 0 {
            *self = Self::default();
        }
    }

    pub fn apply(&mut self, lead: &mut [Frame], frame: &mut Frame) {
        let key = CURRENT.load(Ordering::Relaxed);
        if self.key != key {
            self.key = key;
            let [a, b, c, pitch, echo, robot, radio, _] = key.to_le_bytes();
            self.filter = (key != 0).then(|| Filter::new(VoiceEffects {
                eq: [a as i8, b as i8, c as i8], pitch: pitch as i8,
                echo, robot: robot != 0, radio: radio != 0,
            }));
        }
        if let Some(filter) = &mut self.filter {
            for sample in lead.as_flattened_mut().iter_mut().chain(frame) {
                *sample = filter.process(*sample);
            }
        }
    }
}

struct Filter {
    gains: [f32; 3],
    low: f32,
    high: f32,
    shift: Option<Shift>,
    echo: Vec<f32>,
    depth: f32,
    cursor: usize,
    robot: bool,
    phase: f32,
    radio: bool,
}

impl Filter {
    fn new(options: VoiceEffects) -> Self {
        Self {
            gains: options.eq.map(|db| 10.0f32.powf(f32::from(db.clamp(-12, 12)) / 20.0)),
            low: 0.0, high: 0.0,
            shift: (options.pitch != 0).then(|| Shift::new(options.pitch)),
            echo: if options.echo == 0 { Vec::new() } else { vec![0.0; 7200] },
            depth: f32::from(options.echo.min(100)) * 0.006,
            cursor: 0, robot: options.robot, phase: 0.0, radio: options.radio,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let x = if x.is_finite() { x.clamp(-1.0, 1.0) } else { 0.0 };
        // Complementary bands at 250 Hz and 3.4 kHz. At unity they sum to x.
        self.low += 0.0322 * (x - self.low);
        self.high += 0.3592 * (x - self.high);
        let mid = self.high - self.low;
        let mut y = if self.radio {
            (mid * self.gains[1] * 4.0).tanh() * 0.7
        } else {
            self.low * self.gains[0] + mid * self.gains[1] + (x - self.high) * self.gains[2]
        };
        if let Some(shift) = &mut self.shift {
            y = shift.next(y);
        }
        if self.robot {
            y *= (self.phase * std::f32::consts::TAU).sin();
            self.phase = (self.phase + 55.0 / 48_000.0).fract();
        }
        if !self.echo.is_empty() {
            let delayed = self.echo[self.cursor];
            self.echo[self.cursor] = y + 0.3 * delayed;
            self.cursor = (self.cursor + 1) % self.echo.len();
            y += self.depth * delayed;
        }
        crate::limiter::soft(y)
    }
}

// Two fractional read heads crossfade half a cycle apart, so each wraps
// only at zero weight. A 32 ms sweep keeps the pitch delay bounded.
struct Shift {
    samples: Vec<f32>,
    cursor: usize,
    phase: f32,
    step: f32,
}

impl Shift {
    const SWEEP: f32 = 1536.0;
    fn new(semitones: i8) -> Self {
        let ratio = 2.0f32.powf(f32::from(semitones.clamp(-12, 12)) / 12.0);
        Self { samples: vec![0.0; 2048], cursor: 0, phase: 0.0, step: (1.0 - ratio) / Self::SWEEP }
    }
    fn read(&self, phase: f32) -> f32 {
        let delay = phase * Self::SWEEP;
        let i = self.cursor.wrapping_sub(delay as usize) & 2047;
        let a = self.samples[i];
        a + (self.samples[i.wrapping_sub(1) & 2047] - a) * delay.fract()
    }
    fn next(&mut self, x: f32) -> f32 {
        self.samples[self.cursor] = x;
        let weight = 1.0 - (2.0 * self.phase - 1.0).abs();
        let y = self.read(self.phase) * weight + self.read((self.phase + 0.5).fract()) * (1.0 - weight);
        self.phase = (self.phase + self.step).rem_euclid(1.0);
        self.cursor = (self.cursor + 1) & 2047;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_has_an_immediate_dry_signal_and_a_quieter_repeat() {
        let mut f = Filter::new(VoiceEffects { echo: 50, ..Default::default() });
        assert!((f.process(0.5) - 0.5).abs() < 0.001);
        for _ in 1..7200 {
            assert!(f.process(0.0).abs() < 0.001);
        }
        assert!((f.process(0.0) - 0.15).abs() < 0.001);
    }

    #[test]
    fn pitch_moves_a_tone_up_and_down_an_octave() {
        for (pitch, expected) in [(12, 1000), (-12, 250)] {
            let mut shift = Shift::new(pitch);
            let mut previous = 0.0;
            let mut count = 0i32;
            for n in 0..50_400 {
                let y = shift.next((std::f32::consts::TAU * n as f32 / 96.0).sin());
                if n >= 2400 && previous <= 0.0 && y > 0.0 {
                    count += 1;
                }
                previous = y;
            }
            assert!((count - expected).abs() <= 2, "{count}");
        }
    }

    #[test]
    fn loud_effects_stay_finite() {
        let mut f = Filter::new(VoiceEffects { eq: [12; 3], pitch: 5, echo: 100, robot: true, radio: true });
        for n in 0..24_000 {
            let y = f.process(if n == 0 { f32::NAN } else { (n as f32).sin() });
            assert!(y.abs() <= 1.0);
        }
    }
}
