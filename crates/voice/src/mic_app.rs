// RustCord addition (not from Serein); MIT OR Apache-2.0 like the rest of the crate.
//! Live playback from another application, played into your own outgoing voice
//! (RustCord's MicSoundboard plugin). The capture reuses the per-application isolation of
//! Go Live's system audio (`screen/audio_windows.rs`): the
//! application's own playback is recorded, mixed to mono at 48 kHz, scaled by the plugin's
//! application volume and handed to the call's audio worker through the live ring in
//! `mic_sound.rs`. Off Windows capture is unavailable and starting it returns an error.
use crate::Shared;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc,
};

/// Capture another application's audio into `shared`'s call, at `volume` (0.0 to 2.0).
/// The capture runs until the returned handle is dropped (or the call ends).
pub(crate) fn start(shared: Arc<Shared>, app: &str, volume: f32) -> Result<AppAudio, String> {
    let app = app.trim();
    if app.is_empty() {
        return Err("Choose an application whose audio to send through your mic".into());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let volume = Arc::new(AtomicU32::new(clamp_volume(volume).to_bits()));
    let ready = Arc::new(AtomicBool::new(true));
    let epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
    // Enough for 80 ms of 10 ms stereo chunks; the capture drops chunks it can't fit.
    let (send, mut chunks) = tokio::sync::mpsc::channel(8);
    let worker = crate::screen::start_app_audio(app, send, stop.clone(), ready, epoch)?;
    let thread_volume = volume.clone();
    let thread = std::thread::Builder::new()
        .name("rustcord-mic-app".into())
        .spawn(move || {
            let _worker = worker;
            let mut mono = Vec::with_capacity(crate::screen::MAX_AUDIO_SAMPLES / 2);
            while let Some(chunk) = chunks.blocking_recv() {
                let gain = f32::from_bits(thread_volume.load(Ordering::Relaxed));
                // (A quiet application isn't sent: its silence would keep your voice on air.)
                if gain <= 0.0 || chunk.samples.iter().all(|s| s.abs() < 1e-4) {
                    continue;
                }
                downmix(&chunk.samples, gain, &mut mono);
                let _ = shared.push_mic_samples(&mono);
            }
        })
        .map_err(|_| "Could not start the application audio thread".to_string())?;
    Ok(AppAudio {
        stop,
        volume,
        thread: Some(thread),
    })
}

/// The running capture of one application's playback into your outgoing voice.
/// Dropping it stops the capture.
pub struct AppAudio {
    stop: Arc<AtomicBool>,
    volume: Arc<AtomicU32>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AppAudio {
    /// Change how loud the application's audio goes through your mic, `0.0..=2.0`
    /// (1.0 is unchanged). Non-finite values are ignored.
    pub fn set_volume(&self, volume: f32) {
        if volume.is_finite() {
            self.volume
                .store(clamp_volume(volume).to_bits(), Ordering::Relaxed);
        }
    }
}

impl Drop for AppAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 2.0)
    } else {
        1.0
    }
}

/// 48 kHz stereo interleaved samples to mono, with `gain` applied and each sample kept
/// within full scale. An odd trailing sample is ignored.
fn downmix(stereo: &[f32], gain: f32, out: &mut Vec<f32>) {
    out.clear();
    for pair in stereo.as_chunks::<2>().0 {
        let sample = ((pair[0] + pair[1]) * 0.5 * gain).clamp(-1.0, 1.0);
        out.push(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_is_averaged_into_mono_with_the_volume_and_kept_in_range() {
        let mut out = Vec::new();
        downmix(&[0.5, 0.1, -0.5, 0.5, 0.8, 0.4], 1.0, &mut out);
        assert_eq!(out.len(), 3);
        assert!((out[0] - 0.3).abs() < 1e-6);
        assert!((out[1] - 0.0).abs() < 1e-6);
        assert!((out[2] - 0.6).abs() < 1e-6);
        downmix(&[1.0, 1.0, -1.0, -1.0], 2.0, &mut out);
        assert_eq!(out.as_slice(), &[1.0, -1.0], "boosted audio is clamped");
        downmix(&[0.5, 0.5], 0.5, &mut out);
        assert_eq!(out.as_slice(), &[0.25]);
        downmix(&[], 1.0, &mut out);
        assert!(out.is_empty());
        // An odd trailing sample (not a stereo pair) is dropped.
        downmix(&[0.2, 0.2, 0.9], 1.0, &mut out);
        assert_eq!(out.as_slice(), &[0.2]);
    }

    #[test]
    fn non_finite_volumes_fall_back_to_full_volume() {
        assert_eq!(clamp_volume(f32::NAN), 1.0);
        assert_eq!(clamp_volume(-1.0), 0.0);
        assert_eq!(clamp_volume(3.0), 2.0);
        assert_eq!(clamp_volume(0.5), 0.5);
    }
}
