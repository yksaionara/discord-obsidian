// RustCord addition (not from Serein); MIT OR Apache-2.0 like the rest of the crate.
//! Voice messages: the microphone recorded while a button is held, encoded as it comes in,
//! so only the finished Ogg Opus file is ever kept (never minutes of samples), with the
//! loudness preview Discord shows on the message.
//!
//! Discord documents what its apps upload: one channel at 48 kHz, Opus at 32 kbps, in an
//! Ogg file. RustCord encodes 20 ms packets with libopus in its voice mode. The microphone
//! gets a stream of its own, opened when the recording starts and closed the moment it
//! stops; a call on the same microphone carries on untouched, and nothing recorded goes
//! into it. The recording thread exists only while a recording does.

use crate::Frame;
use crate::ogg_writer::OggOpusWriter;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus2::{Application, Bitrate, Channels, Encoder};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Discord's limit for one voice message (its help centre: up to 20 minutes; its desktop
/// client stops recording at 1,199.5 s, web module 518950).
pub const MAX_LENGTH: Duration = Duration::from_secs(20 * 60);
/// The Opus bitrate Discord's apps record at.
pub const BITRATE: i32 = 32_000;
/// The most values a waveform has (Discord's API documentation).
pub const WAVEFORM_VALUES: usize = 256;

/// 20 ms frames in [`MAX_LENGTH`].
const MAX_FRAMES: u64 = MAX_LENGTH.as_secs() * 50;
/// Microphone frames waiting for the encoder: a second, for a thread that wakes late.
const QUEUE: usize = 50;
/// Samples (at 48 kHz) behind each waveform value: Discord's apps sample the recording at
/// most once per 100 ms.
const LOUDNESS_SAMPLES: usize = 4_800;
/// A recording nobody has looked at for this long is dropped (its button is gone: another
/// channel opened, the window closed) rather than left running.
#[cfg(not(test))]
const ABANDONED: Duration = Duration::from_secs(2);
#[cfg(test)]
const ABANDONED: Duration = Duration::from_millis(300);

/// Where the sound comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    /// The microphone chosen in Voice & Video, or the system default.
    Microphone,
    /// A synthetic tone of this many Hz, rising and falling like speech: for testing
    /// without anyone's microphone.
    Tone(f32),
}

/// A finished voice message.
pub struct Recording {
    /// The Ogg Opus file.
    pub ogg: Vec<u8>,
    /// How long it plays.
    pub duration_secs: f64,
    /// Discord's preview: up to 256 loudness values, 0 (silent) to 255 (full scale).
    pub waveform: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The microphone is being opened.
    Opening,
    Recording,
    /// [`MAX_LENGTH`] is reached: the microphone is closed, and the recording waits to be
    /// finished or discarded.
    Full,
    /// Over: finished (see [`Recorder::take`]), discarded or failed.
    Done,
}

const KEEP_GOING: u8 = 0;
const FINISH: u8 = 1;
const DISCARD: u8 = 2;

struct Shared {
    /// What the person wants: keep going, finish, or discard.
    command: AtomicU8,
    status: AtomicU8,
    /// 20 ms frames recorded.
    frames: AtomicU64,
    /// The latest loudness value (low byte) and how many there have been (the rest).
    loudness: AtomicU32,
    /// When the recording was last looked at, in ms after it started.
    seen_ms: AtomicU64,
    result: Mutex<Option<Result<Recording, &'static str>>>,
}

/// A voice message being recorded on a thread of its own. Dropping it discards it.
pub struct Recorder {
    shared: Arc<Shared>,
    started: Instant,
    thread: std::thread::Thread,
}

impl Recorder {
    /// Start recording from `source`. `wake` is called when the status changes (from the
    /// recording thread): it should repaint the window.
    pub fn start(source: Source, wake: impl Fn() + Send + 'static) -> Result<Self, &'static str> {
        Self::with_limit(source, MAX_FRAMES, wake)
    }

    fn with_limit(source: Source, max_frames: u64, wake: impl Fn() + Send + 'static) -> Result<Self, &'static str> {
        let shared = Arc::new(Shared {
            command: AtomicU8::new(KEEP_GOING),
            status: AtomicU8::new(Status::Opening as u8),
            frames: AtomicU64::new(0),
            loudness: AtomicU32::new(0),
            seen_ms: AtomicU64::new(0),
            result: Mutex::new(None),
        });
        let started = Instant::now();
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("rustcord-voice-message".into())
            .spawn(move || {
                let result = record(&worker, started, source, max_frames, &wake);
                if let Err(error) = &result {
                    log::warn!("voice message: {error}");
                }
                if let Some(recording) = result.transpose() {
                    *worker.result.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(recording);
                }
                worker.status.store(Status::Done as u8, Ordering::Release);
                wake();
            })
            .map_err(|_| "Could not start the recording thread")?;
        Ok(Self { shared, started, thread: thread.thread().clone() })
    }

    pub fn status(&self) -> Status {
        match self.shared.status.load(Ordering::Acquire) {
            0 => Status::Opening,
            1 => Status::Recording,
            2 => Status::Full,
            _ => Status::Done,
        }
    }

    /// How much sound has been recorded.
    pub fn length(&self) -> Duration {
        Duration::from_millis(self.shared.frames.load(Ordering::Acquire) * 20)
    }

    /// The latest loudness value (0 to 255, one per 100 ms) and how many there have been.
    pub fn loudness(&self) -> (u32, u8) {
        let packed = self.shared.loudness.load(Ordering::Acquire);
        (packed >> 8, packed as u8)
    }

    /// The recording is still wanted: call this every frame it is shown, or it stops by
    /// itself after two seconds.
    pub fn keep_alive(&self) {
        self.shared.seen_ms.store(self.started.elapsed().as_millis() as u64, Ordering::Release);
    }

    /// Stop recording and make the file (see [`Recorder::take`]).
    pub fn finish(&self) {
        let _ = self.shared.command.compare_exchange(KEEP_GOING, FINISH, Ordering::AcqRel, Ordering::Acquire);
        self.thread.unpark();
    }

    /// Stop recording and keep nothing.
    pub fn discard(&self) {
        self.shared.command.store(DISCARD, Ordering::Release);
        self.thread.unpark();
    }

    /// The finished file once [`Recorder::finish`] has made it, or why there is none.
    pub fn take(&self) -> Option<Result<Recording, &'static str>> {
        self.shared.result.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.discard();
    }
}

/// The recording thread: `Ok(None)` when discarded.
fn record(shared: &Shared, started: Instant, source: Source, max_frames: u64, wake: &dyn Fn()) -> Result<Option<Recording>, &'static str> {
    let mut encoding = Encoding::new()?;
    let mut input = match source {
        Source::Microphone => Input::Microphone(Microphone::open()?),
        Source::Tone(hz) => Input::Tone(Tone::new(hz)),
    };
    shared.status.store(Status::Recording as u8, Ordering::Release);
    wake();
    let mut frame = [0.0f32; 960];
    loop {
        match shared.command.load(Ordering::Acquire) {
            DISCARD => return Ok(None),
            FINISH => break,
            _ => {}
        }
        let seen = Duration::from_millis(shared.seen_ms.load(Ordering::Acquire));
        if started.elapsed().saturating_sub(seen) > ABANDONED {
            log::info!("voice message: dropped, nothing showed it any more");
            return Ok(None);
        }
        let mut more = false;
        while encoding.frames < max_frames && input.next(&mut frame) {
            encoding.add(&frame, shared);
            more = true;
        }
        if encoding.frames >= max_frames && shared.status.load(Ordering::Acquire) != Status::Full as u8 {
            input.close();
            shared.status.store(Status::Full as u8, Ordering::Release);
            wake();
        }
        if input.failed() {
            return Err("The microphone stopped working");
        }
        if !more {
            std::thread::park_timeout(Duration::from_millis(10));
        }
    }
    // The microphone closes first; what it had already captured is kept.
    input.close();
    while encoding.frames < max_frames && input.next(&mut frame) {
        encoding.add(&frame, shared);
    }
    Ok(Some(encoding.finish()))
}

/// The encoder, the file it fills and the waveform, fed 20 ms at a time.
struct Encoding {
    encoder: Encoder,
    writer: OggOpusWriter,
    loudness: Loudness,
    pre_skip: u16,
    frames: u64,
    packet: [u8; 1275],
}

impl Encoding {
    fn new() -> Result<Self, &'static str> {
        let mut encoder = Encoder::new(crate::OPUS_RATE, Channels::Mono, Application::Voip).map_err(|_| "Could not start the Opus encoder")?;
        encoder.set_bitrate(Bitrate::Bits(BITRATE)).map_err(|_| "Could not set the Opus bitrate")?;
        // The encoder's lookahead is the stream's pre-skip (RFC 7845 section 4.2).
        let pre_skip = encoder.get_lookahead().ok().and_then(|n| u16::try_from(n).ok()).unwrap_or(312);
        let mut serial = [0u8; 4];
        let _ = getrandom::fill(&mut serial);
        Ok(Self { encoder, writer: OggOpusWriter::new(1, pre_skip, u32::from_le_bytes(serial), opus2::version()), loudness: Loudness::default(), pre_skip, frames: 0, packet: [0; 1275] })
    }

    fn add(&mut self, frame: &Frame, shared: &Shared) {
        let mut frame = *frame;
        crate::settings::scale(&mut frame, crate::settings::input_gain());
        if let Some(value) = self.loudness.add(&frame) {
            let count = self.loudness.values.len() as u32;
            shared.loudness.store((count << 8) | u32::from(value), Ordering::Release);
        }
        self.encode(&frame);
        self.frames += 1;
        shared.frames.store(self.frames, Ordering::Release);
    }

    fn encode(&mut self, frame: &Frame) {
        match self.encoder.encode_float(frame, &mut self.packet) {
            Ok(n) => self.writer.push(&self.packet[..n], 960),
            // (Never seen with a 20 ms mono frame; an empty packet keeps the timing.)
            Err(_) => self.writer.push(&[], 960),
        }
    }

    fn finish(mut self) -> Recording {
        let samples = self.frames * 960;
        // One more silent frame pushes the lookahead's worth of sound out of the encoder;
        // the last page's granule position then trims what is past the recording.
        self.encode(&[0.0; 960]);
        Recording { ogg: self.writer.finish(u64::from(self.pre_skip) + samples), duration_secs: samples as f64 / f64::from(crate::OPUS_RATE), waveform: self.loudness.finish() }
    }
}

/// Discord's preview of a voice message: one loudness value per 100 ms of sound.
#[derive(Default)]
struct Loudness {
    energy: f32,
    samples: usize,
    values: Vec<u8>,
}

impl Loudness {
    /// Add 20 ms; the new value once 100 ms are in.
    fn add(&mut self, frame: &Frame) -> Option<u8> {
        self.energy += frame.iter().map(|s| s * s).sum::<f32>();
        self.samples += frame.len();
        (self.samples >= LOUDNESS_SAMPLES).then(|| self.close())
    }

    fn close(&mut self) -> u8 {
        let value = loudness(self.energy / self.samples.max(1) as f32);
        self.values.push(value);
        self.energy = 0.0;
        self.samples = 0;
        value
    }

    /// The waveform: the last, shorter stretch counted too, at most 256 values.
    fn finish(mut self) -> Vec<u8> {
        if self.samples > 0 {
            self.close();
        }
        downsample(&self.values, WAVEFORM_VALUES)
    }
}

/// A stretch's mean square as Discord's 0 to 255: its level in dBFS, from -100 to 0, spread
/// over the byte (`Math.round((clamp(dB, -100, 0) + 100) / 100 * 255)` in Discord's desktop
/// client, web module 198620).
pub fn loudness(mean_square: f32) -> u8 {
    let db = (10.0 * mean_square.max(1e-10).log10()).clamp(-100.0, 0.0);
    ((db + 100.0) / 100.0 * 255.0).round() as u8
}

/// `values` brought down to at most `max`, as Discord's client does it (web module 934581):
/// value `i` is the average of the inputs from `round(i * n)` to `round((i + 1) * n)`, with
/// `n = len / max`, then rounded.
pub fn downsample(values: &[u8], max: usize) -> Vec<u8> {
    if values.len() <= max {
        return values.to_vec();
    }
    let per = values.len() as f64 / max as f64;
    let mut out = Vec::with_capacity(max);
    let mut from = 0;
    while out.len() < max {
        let to = (((out.len() + 1) as f64 * per).round() as usize).min(values.len());
        let stretch = &values[from..to.max(from)];
        let sum: u32 = stretch.iter().map(|&v| u32::from(v)).sum();
        out.push((f64::from(sum) / stretch.len().max(1) as f64).round().min(255.0) as u8);
        from = to;
    }
    out
}

enum Input {
    Microphone(Microphone),
    Tone(Tone),
}

impl Input {
    /// The next 20 ms, if one is ready.
    fn next(&mut self, frame: &mut Frame) -> bool {
        match self {
            Input::Microphone(m) => m.frames.pop().map(|f| *frame = f).is_ok(),
            Input::Tone(t) => t.next(frame),
        }
    }

    /// Stop capturing (frames already captured can still be read).
    fn close(&mut self) {
        match self {
            Input::Microphone(m) => {
                if m.stream.take().is_some() {
                    log::info!("voice message: microphone closed");
                }
            }
            Input::Tone(t) => t.stopped = true,
        }
    }

    fn failed(&self) -> bool {
        matches!(self, Input::Microphone(m) if m.failed.load(Ordering::Acquire))
    }
}

/// The microphone's own stream, for one recording.
struct Microphone {
    stream: Option<cpal::Stream>,
    frames: rtrb::Consumer<Frame>,
    failed: Arc<AtomicBool>,
}

impl Microphone {
    /// The microphone chosen in Voice & Video, or the system default when it is unplugged
    /// or won't open.
    fn open() -> Result<Self, &'static str> {
        let host = cpal::default_host();
        let chosen = crate::settings::wanted_devices().0;
        if let Some(device) = chosen.as_deref().and_then(|id| crate::audio::chosen_device(&host, id, true)) {
            match Self::on(&device) {
                Ok(mic) => return Ok(mic),
                Err(error) => log::warn!("voice message: the chosen microphone didn't open ({error}); trying the default"),
            }
        }
        let device = host.default_input_device().ok_or("No microphone is available")?;
        Self::on(&device)
    }

    fn on(device: &cpal::Device) -> Result<Self, &'static str> {
        let device = &crate::past_effects::microphone(device.clone());
        crate::audio::first_that_opens(device, |config| Self::with(device, config)).map_err(|error| {
            log::warn!("voice message: the microphone didn't open: {error}");
            match error.problem {
                crate::MicrophoneProblem::NotAllowed => "The system doesn't let RustCord use the microphone",
                crate::MicrophoneProblem::Busy => "Another program is using the microphone alone",
                crate::MicrophoneProblem::Missing => "No microphone is available",
                crate::MicrophoneProblem::Failed => "Could not open microphone; check device and microphone permission",
            }
        })
    }

    fn with(device: &cpal::Device, config: &cpal::SupportedStreamConfig) -> Result<Self, crate::audio::InputError> {
        let (write, read) = rtrb::RingBuffer::new(QUEUE);
        let failed = Arc::new(AtomicBool::new(false));
        let channels = usize::from(config.channels());
        let capture = Capture {
            downmix: crate::mic::Downmix::new(channels, config.sample_rate()),
            resampler: crate::mic::Resampler::new(config.sample_rate()),
            framer: Framer { frame: [0.0; 960], index: 0, output: write },
        };
        let stream_config = crate::audio::input_stream_config(device, config);
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => input_stream::<f32>(device, stream_config, capture, failed.clone()),
            cpal::SampleFormat::I16 => input_stream::<i16>(device, stream_config, capture, failed.clone()),
            cpal::SampleFormat::I32 => input_stream::<i32>(device, stream_config, capture, failed.clone()),
            cpal::SampleFormat::U16 => input_stream::<u16>(device, stream_config, capture, failed.clone()),
            _ => return Err("its sample format is not supported".into()),
        }?;
        stream.play()?;
        log::info!("voice message: microphone opened: {} ({} Hz, {} ch)", crate::audio::label(device), config.sample_rate(), channels);
        Ok(Self { stream: Some(stream), frames: read, failed })
    }
}

fn input_stream<T>(device: &cpal::Device, config: cpal::StreamConfig, mut capture: Capture, failed: Arc<AtomicBool>) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = usize::from(config.channels);
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                crate::timer::Realtime::for_this_thread("voice message");
                capture.process(data, channels);
            },
            move |error| {
                if crate::audio::is_fatal_error(&error) && !failed.swap(true, Ordering::AcqRel) {
                    log::warn!("voice message: microphone error: {error}");
                }
            },
            None,
        )
}

/// Device input to 20 ms mono 48 kHz frames, as the calls take it (`audio::Capture`): the
/// channels that carry the voice, resampled when the device runs at another rate. Nothing
/// here allocates.
struct Capture {
    downmix: crate::mic::Downmix,
    resampler: Option<crate::mic::Resampler>,
    framer: Framer,
}

impl Capture {
    fn process<T: cpal::SizedSample>(&mut self, data: &[T], channels: usize)
    where
        f32: cpal::FromSample<T>,
    {
        let mut values = [0.0f32; 8];
        for frame in data.chunks_exact(channels) {
            for (value, sample) in values.iter_mut().zip(frame) {
                *value = crate::audio::sanitize(sample.to_sample::<f32>());
            }
            let mono = self.downmix.mix(&values[..channels.min(8)]);
            match &mut self.resampler {
                Some(resampler) => resampler.process(mono, |sample| self.framer.push(sample)),
                None => self.framer.push(mono),
            }
        }
    }
}

struct Framer {
    frame: Frame,
    index: usize,
    output: rtrb::Producer<Frame>,
}

impl Framer {
    fn push(&mut self, sample: f32) {
        self.frame[self.index] = sample;
        self.index += 1;
        if self.index == 960 {
            // (A full queue, the encoder a second behind, drops the frame.)
            let _ = self.output.push(self.frame);
            self.index = 0;
        }
    }
}

/// A tone in real time: 20 ms every 20 ms, its loudness swelling and fading a few times a
/// second like speech, so the waveform has a shape.
struct Tone {
    hz: f64,
    sample: u64,
    next: Instant,
    stopped: bool,
}

impl Tone {
    fn new(hz: f32) -> Self {
        let hz = if hz.is_finite() && (20.0..=20_000.0).contains(&hz) { f64::from(hz) } else { 440.0 };
        Self { hz, sample: 0, next: Instant::now(), stopped: false }
    }

    fn next(&mut self, frame: &mut Frame) -> bool {
        if self.stopped || Instant::now() < self.next {
            return false;
        }
        self.next += Duration::from_millis(20);
        for (i, out) in frame.iter_mut().enumerate() {
            let t = (self.sample + i as u64) as f64 / 48_000.0;
            let swell = 0.55 + 0.45 * (std::f64::consts::TAU * 1.5 * t).sin();
            *out = (0.3 * swell * (std::f64::consts::TAU * self.hz * t).sin()) as f32;
        }
        self.sample += 960;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loudness_is_discords_decibel_scale() {
        assert_eq!(loudness(0.0), 0, "silence");
        assert_eq!(loudness(f32::NAN), 0);
        assert_eq!(loudness(1.0), 255, "full scale");
        assert_eq!(loudness(4.0), 255, "clipped above full scale");
        // A sine at half scale: mean square 0.125, -9.03 dBFS.
        assert_eq!(loudness(0.125), 232);
        // -50 dBFS: exactly half way, rounded up like Math.round.
        assert_eq!(loudness(1e-5), 128);
        assert_eq!(loudness(1e-12), 0, "below -100 dBFS");
    }

    #[test]
    fn waveforms_are_averaged_down_like_discords() {
        assert_eq!(downsample(&[0, 255, 51, 102], 4), [0, 255, 51, 102], "short enough already");
        assert_eq!(downsample(&[0, 255, 51, 102], 2), [128, 77], "(0 + 255) / 2 = 127.5, (51 + 102) / 2 = 76.5");
        // Three into two: n = 1.5, stretches [0, 2) and [2, 3).
        assert_eq!(downsample(&[10, 20, 90], 2), [15, 90]);
        // 20 minutes of values (one per 100 ms) into 256.
        let long: Vec<u8> = (0..12_000).map(|i| (i % 256) as u8).collect();
        let out = downsample(&long, WAVEFORM_VALUES);
        assert_eq!(out.len(), 256);
        let per = 12_000.0 / 256.0;
        for (i, &v) in out.iter().enumerate() {
            let (from, to) = (((i as f64) * per).round() as usize, (((i + 1) as f64) * per).round() as usize);
            let avg = long[from..to].iter().map(|&v| f64::from(v)).sum::<f64>() / (to - from) as f64;
            assert_eq!(v, avg.round() as u8, "value {i}");
        }
    }

    #[test]
    fn one_value_per_100_ms() {
        let mut l = Loudness::default();
        let frame = [0.5f32; 960];
        let made: Vec<Option<u8>> = (0..12).map(|_| l.add(&frame)).collect();
        assert_eq!(made.iter().filter(|v| v.is_some()).count(), 2, "240 ms: two whole values");
        assert_eq!(made[4], Some(loudness(0.25)));
        assert_eq!(l.finish(), [loudness(0.25); 3], "and the last 40 ms");
    }

    fn wait_until(what: impl Fn() -> bool) {
        let start = Instant::now();
        while !what() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_synthetic_recording_makes_a_playable_file() {
        // (The microphone volume is process-wide: tests that change it take turns.)
        let _serial = crate::settings::test_serial();
        let woken = Arc::new(AtomicU32::new(0));
        let w = woken.clone();
        let r = Recorder::start(Source::Tone(440.0), move || {
            w.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        r.keep_alive();
        wait_until(|| {
            r.keep_alive();
            r.length() >= Duration::from_millis(1_000)
        });
        assert_eq!(r.status(), Status::Recording);
        let (count, _) = r.loudness();
        assert!(count >= 9, "a value per 100 ms while recording: {count}");
        r.finish();
        wait_until(|| r.status() == Status::Done);
        let recording = r.take().expect("finished").expect("no error");
        assert!(woken.load(Ordering::Relaxed) >= 2, "woken when it started and when it was done");
        assert!(recording.duration_secs >= 1.0, "{}", recording.duration_secs);
        assert!(recording.waveform.len() >= 10);
        assert!(recording.waveform.iter().any(|&v| v > 180), "the tone is loud: {:?}", recording.waveform);
        // 32 kbps: about 4 kB a second, headers and page overhead included.
        assert!(recording.ogg.len() < (recording.duration_secs * 5_000.0) as usize, "{} bytes", recording.ogg.len());
        let mut file = crate::OggOpus::new(&recording.ogg).expect("an Ogg Opus file");
        assert!((file.duration().as_secs_f64() - recording.duration_secs).abs() < 1e-9);
        let mut buf = Vec::new();
        let mut samples = 0;
        while file.decode_next(&mut buf) {
            samples += buf.len();
        }
        assert_eq!(samples as u64, (recording.duration_secs * 48_000.0).round() as u64, "every sample recorded");
    }

    #[test]
    fn discarding_keeps_nothing_and_the_limit_stops_recording() {
        let r = Recorder::start(Source::Tone(300.0), || {}).unwrap();
        r.keep_alive();
        wait_until(|| r.status() == Status::Recording);
        r.discard();
        wait_until(|| r.status() == Status::Done);
        assert!(r.take().is_none());

        // A 10-frame limit: recording stops at 200 ms and waits to be finished.
        let r = Recorder::with_limit(Source::Tone(300.0), 10, || {}).unwrap();
        wait_until(|| {
            r.keep_alive();
            r.status() == Status::Full
        });
        std::thread::sleep(Duration::from_millis(100));
        r.keep_alive();
        assert_eq!(r.length(), Duration::from_millis(200));
        r.finish();
        wait_until(|| r.status() == Status::Done);
        assert_eq!(r.take().unwrap().unwrap().duration_secs, 0.2);

        // Nobody looking: it stops by itself.
        let r = Recorder::start(Source::Tone(300.0), || {}).unwrap();
        wait_until(|| r.status() == Status::Done);
        assert!(r.take().is_none());
    }
}
