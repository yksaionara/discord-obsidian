//! A microphone as the sound of a shared camera (Discord's Audio Device for a stream from
//! Devices): a capture card's sound with its picture, say. It is the stream's own, apart from
//! the call's microphone, its mute and its processing.
use super::{AudioChunk, MAX_AUDIO_SAMPLES};
use crate::mic::Resampler;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::mpsc::Sender;

/// Capture `wanted` (an [`crate::AudioDevice::id`]; `None`: the system's default) until the
/// stream returned is dropped. A chosen microphone that is gone is an error: another one is
/// never opened in its place.
pub(super) fn start(
    wanted: Option<&str>,
    send: Sender<AudioChunk>,
    ready: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
) -> Result<cpal::Stream, &'static str> {
    let host = cpal::default_host();
    let device = match wanted {
        Some(id) => crate::audio::chosen_device(&host, id, true).ok_or("The chosen audio device is not connected")?,
        None => host.default_input_device().ok_or("No default microphone is available")?,
    };
    let config = crate::audio::input_config(&device).map_err(|error| {
        log::warn!("Go Live: the stream's audio device can't be used ({error})");
        "Could not open the audio device"
    })?;
    let feed = Feed::new(usize::from(config.channels()), config.sample_rate(), send, ready, epoch);
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => open::<f32>(&device, &config, feed),
        cpal::SampleFormat::I16 => open::<i16>(&device, &config, feed),
        cpal::SampleFormat::I32 => open::<i32>(&device, &config, feed),
        cpal::SampleFormat::U16 => open::<u16>(&device, &config, feed),
        _ => Err("Microphone sample format is not supported"),
    }?;
    stream.play().map_err(|_| "Could not start the audio device")?;
    Ok(stream)
}

fn open<T>(device: &cpal::Device, config: &cpal::SupportedStreamConfig, mut feed: Feed) -> Result<cpal::Stream, &'static str>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    device
        .build_input_stream(
            crate::audio::input_stream_config(device, config),
            move |data: &[T], _| feed.take(data),
            |error| {
                if crate::audio::is_fatal_error(&error) {
                    log::warn!("Go Live: the stream's audio device stopped ({error})");
                }
            },
            None,
        )
        .map_err(|_| "Could not open the audio device")
}

/// The device's sound on its way to the stream: its first two channels (one goes to both
/// sides) at 48 kHz.
struct Feed {
    channels: usize,
    /// One per side; `None` at 48 kHz.
    resample: Option<[Resampler; 2]>,
    sides: [Vec<f32>; 2],
    send: Sender<AudioChunk>,
    ready: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
}
impl Feed {
    fn new(channels: usize, rate: u32, send: Sender<AudioChunk>, ready: Arc<AtomicBool>, epoch: Arc<AtomicU64>) -> Self {
        Self {
            channels: channels.max(1),
            resample: Resampler::new(rate).zip(Resampler::new(rate)).map(|(left, right)| [left, right]),
            sides: [Vec::new(), Vec::new()],
            send,
            ready,
            epoch,
        }
    }

    fn take<T: Copy>(&mut self, data: &[T])
    where
        f32: cpal::FromSample<T>,
    {
        // Nothing leaves before the stream is encrypted.
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        let sample = |value: T| {
            let value = <f32 as cpal::FromSample<T>>::from_sample_(value);
            if value.is_finite() { value.clamp(-1.0, 1.0) } else { 0.0 }
        };
        let [left, right] = &mut self.sides;
        left.clear();
        right.clear();
        for frame in data.chunks_exact(self.channels) {
            let (l, r) = (sample(frame[0]), sample(frame[usize::from(self.channels > 1)]));
            match &mut self.resample {
                Some([a, b]) => {
                    a.process(l, |s| left.push(s));
                    b.process(r, |s| right.push(s));
                }
                None => {
                    left.push(l);
                    right.push(r);
                }
            }
        }
        for (left, right) in left.chunks(MAX_AUDIO_SAMPLES / 2).zip(right.chunks(MAX_AUDIO_SAMPLES / 2)) {
            // Reserve first: a stalled transport must not allocate for dropped sound.
            let Ok(permit) = self.send.try_reserve() else { return };
            let samples = left.iter().zip(right).flat_map(|(l, r)| [*l, *r]).collect();
            permit.send(AudioChunk { samples, epoch });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(channels: usize, rate: u32) -> (Feed, tokio::sync::mpsc::Receiver<AudioChunk>, Arc<AtomicBool>) {
        let (send, receive) = tokio::sync::mpsc::channel(4);
        let ready = Arc::new(AtomicBool::new(true));
        (Feed::new(channels, rate, send, ready.clone(), Arc::new(AtomicU64::new(7))), receive, ready)
    }

    #[test]
    fn a_microphone_plays_on_both_sides_and_stereo_stays_stereo() {
        let (mut mono, mut heard, _) = feed(1, 48_000);
        mono.take(&[0.25f32, -0.5]);
        let chunk = heard.try_recv().unwrap();
        assert_eq!((chunk.samples, chunk.epoch), (vec![0.25, 0.25, -0.5, -0.5], 7));
        let (mut stereo, mut heard, _) = feed(2, 48_000);
        stereo.take(&[0.25f32, -0.5, 0.1, 0.2]);
        assert_eq!(heard.try_recv().unwrap().samples, [0.25, -0.5, 0.1, 0.2]);
    }

    #[test]
    fn other_rates_arrive_at_48_khz() {
        let (mut feed, mut heard, _) = feed(2, 16_000);
        feed.take(&[0.5f32; 160 * 2]);
        assert_eq!(heard.try_recv().unwrap().samples.len(), 480 * 2);
    }

    #[test]
    fn nothing_is_sent_before_the_stream_is_secure() {
        let (mut feed, mut heard, ready) = feed(1, 48_000);
        ready.store(false, Ordering::Release);
        feed.take(&[0.5f32; 480]);
        assert!(heard.try_recv().is_err());
    }
}
