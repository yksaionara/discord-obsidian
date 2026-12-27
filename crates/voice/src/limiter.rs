//! Leave headroom until all voices, streams and the output gain have been
//! added. With VolumeBooster off, keep the original limits at each stage.

use std::sync::atomic::{AtomicU16, Ordering};

static LIMIT: AtomicU16 = AtomicU16::new(200);

/// Set the local playback ceiling for people and watched streams.
pub fn set_volume_limit(percent: u16) {
    LIMIT.store(percent.clamp(200, (crate::MAX_VOLUME * 100.0) as u16), Ordering::Relaxed);
}

pub fn volume_limit() -> u16 {
    LIMIT.load(Ordering::Relaxed)
}

/// Unity slope up to the knee and on both sides of it. The last fifth
/// approaches full scale smoothly, with no lookahead or buffered delay.
pub(crate) fn soft(sample: f32) -> f32 {
    let level = sample.abs();
    if !sample.is_finite() {
        0.0
    } else if level <= 0.8 {
        sample
    } else {
        (1.0 - 0.04 / (level - 0.6)).copysign(sample)
    }
}

#[test]
fn quiet_samples_pass_and_peaks_roll_off_symmetrically() {
    assert_eq!(soft(0.8), 0.8);
    assert_eq!(soft(0.1), 0.1);
    assert_eq!(soft(f32::NAN), 0.0);
    assert_eq!(soft(f32::INFINITY), 0.0);
    let mut last = 0.0;
    for i in 1..=1600 {
        let x = i as f32 / 100.0;
        let y = soft(x);
        assert!(y > last && y < 1.0);
        assert_eq!(soft(-x), -y);
        last = y;
    }
}
