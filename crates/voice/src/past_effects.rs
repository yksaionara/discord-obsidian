//! Microphones whose sound gets lost in the effects their maker put into Windows (#743).
//!
//! Some laptops' effects (AISpeech's, on Intel's microphones) hand nothing but zeros to
//! programs they don't know. Windows can also give a microphone without any effects ("raw"),
//! as browsers ask for it. RustCord does so only where it has to, because on every other PC
//! the effects are wanted: a microphone that has been silent, to the last digit, since it was
//! opened is listened to a second time without them. A muted one is silent both ways, and one
//! with a noise gate speaks up by itself when it gets loud. So when only the second one does,
//! the effects are to blame, and the microphone is used without them until RustCord is closed.

use cpal::traits::{DeviceTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// How long a microphone may be silent before it is looked into.
const SILENT: Duration = Duration::from_secs(2);
/// Below this (-80 dBFS) a sample counts as silence: some effects leave a trace of the sound.
const TRACE: f32 = 1e-4;
/// Below this (-140 dBFS) a microphone gives nothing at all, as while it starts or is muted:
/// no room is that quiet, so it says nothing about the background.
const NOTHING: f32 = 1e-7;
/// Somebody talking or a noise nearby (-36 dBFS), not the room.
const LOUD: f32 = 0.016;
/// A loud 10 ms piece must also sit this far above the raw microphone's steady background
/// floor (+8 dB), so a constant fan that a working noise-suppression effect (such as
/// Equalizer APO with RNNoise) silenced isn't mistaken for lost speech.
const ABOVE_FLOOR: f32 = 2.5;
/// How fast the raw background floor rises per 10 ms piece (about 7 dB/s in background,
/// 1.7 dB/s while above it): tracks a ramping or wobbling fan without catching up to a
/// half-second burst of speech.
const FLOOR_RISE: f32 = 1.008;
const FLOOR_RISE_LOUD: f32 = 1.002;
/// Consecutive near-silent 10 ms pieces (100 ms) required before lowering the floor to
/// silence, so brief zero-padded startup buffers or dropouts don't pin it to zero.
const SILENT_PIECES: u8 = 10;
/// How loud it has to get, where 10 ms of loud sound add two and 10 ms of quiet take one
/// back: half a second on end, or a sentence. A keyboard or a door never gets there.
const ENOUGH: u32 = 100;

/// The microphones (their IDs) that are used without their effects.
static WITHOUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn known(device: &cpal::Device) -> bool {
    let Ok(id) = device.id() else { return false };
    WITHOUT.lock().unwrap_or_else(PoisonError::into_inner).contains(&id.to_string())
}

/// Whether a microphone has given any sound since it was opened.
#[derive(Clone, Default)]
pub(crate) struct Heard(Arc<AtomicBool>);

impl Heard {
    /// Called with everything the microphone gives, on its own thread.
    pub fn listen<T: cpal::SizedSample>(&self, data: &[T])
    where
        f32: cpal::FromSample<T>,
    {
        if !self.0.load(Ordering::Relaxed) && data.iter().any(|sample| sample.to_sample::<f32>().abs() > TRACE) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    fn anything(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// `device` as it is to be used: without its effects if they were found to swallow its sound.
pub(crate) fn microphone(device: cpal::Device) -> cpal::Device {
    known(&device).then(|| without_effects(&device)).flatten().unwrap_or(device)
}

#[cfg(windows)]
fn without_effects(device: &cpal::Device) -> Option<cpal::Device> {
    use cpal::platform::DeviceInner;
    match device.as_inner() {
        DeviceInner::Wasapi(device) => Some(DeviceInner::Wasapi(device.without_effects()).into()),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}
#[cfg(not(windows))]
fn without_effects(_: &cpal::Device) -> Option<cpal::Device> {
    None
}

/// The watch over a microphone that was just opened.
pub(crate) struct Watch {
    opened: Instant,
    heard: Heard,
    /// The same microphone without its effects.
    second: Option<Second>,
    /// Nothing more to find out.
    done: bool,
}

/// It is open on a thread of its own, which waits until this is dropped: opening it can take
/// a while, and the call goes on.
struct Second {
    _open: mpsc::Sender<()>,
    /// It got loud [`ENOUGH`].
    loud: Arc<AtomicBool>,
}

impl Watch {
    pub fn new(heard: Heard) -> Self {
        Self { opened: Instant::now(), heard, second: None, done: !cfg!(windows) }
    }

    /// The microphone is closed: so is the second one.
    pub fn stop(&mut self) {
        (self.second, self.done) = (None, true);
    }

    /// Looks after the open microphone (`find` gives it again). True once it turned out that
    /// its effects swallow its sound: opened again, it comes without them.
    pub fn check(&mut self, find: impl FnOnce() -> Option<cpal::Device>) -> bool {
        if self.done {
            return false;
        }
        if self.heard.anything() {
            self.stop();
            return false;
        }
        let Some(second) = &self.second else {
            if self.opened.elapsed() >= SILENT {
                // (One that is used without them already is just quiet.)
                self.second = find().filter(|device| !known(device)).and_then(listen_without_effects);
                self.done = self.second.is_none();
            }
            return false;
        };
        if !second.loud.load(Ordering::Relaxed) {
            return false;
        }
        self.stop();
        let Some(id) = find().and_then(|device| device.id().ok()) else { return false };
        WITHOUT.lock().unwrap_or_else(PoisonError::into_inner).push(id.to_string());
        true
    }
}

/// Listens to `device` without its effects, only for how loud it is.
fn listen_without_effects(device: cpal::Device) -> Option<Second> {
    let bare = without_effects(&device)?;
    let loud = Arc::new(AtomicBool::new(false));
    let (open, over) = mpsc::channel::<()>();
    let heard = loud.clone();
    let listen = move || {
        let _stream = open_bare(&bare, &heard);
        let _ = over.recv();
    };
    std::thread::Builder::new().name("rustcord-microphone-2".into()).spawn(listen).ok()?;
    Some(Second { _open: open, loud })
}

fn open_bare(bare: &cpal::Device, loud: &Arc<AtomicBool>) -> Option<cpal::Stream> {
    let opened = crate::audio::first_that_opens(bare, |config| {
        let meter = Meter::new(config.sample_rate() as usize / 100 * usize::from(config.channels()), loud.clone());
        let stream_config = crate::audio::input_stream_config(bare, config);
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => meter.stream::<f32>(bare, stream_config),
            cpal::SampleFormat::I16 => meter.stream::<i16>(bare, stream_config),
            cpal::SampleFormat::I32 => meter.stream::<i32>(bare, stream_config),
            _ => return Err("its sample format is not supported".into()),
        }?;
        stream.play()?;
        Ok(stream)
    });
    match opened {
        Ok(stream) => {
            log::info!("voice audio: the microphone is silent; listening to it without Windows' sound effects too");
            Some(stream)
        }
        Err(error) => {
            log::info!("voice audio: the microphone is silent, and there is none without sound effects ({error})");
            None
        }
    }
}

/// Hears whether it gets loud above its own steady background, 10 ms at a time.
struct Meter {
    /// So many samples are 10 ms.
    piece: usize,
    min: f32,
    max: f32,
    sum: f64,
    sum_sq: f64,
    finite: usize,
    seen: usize,
    /// Running AC RMS of the raw microphone's steady background.
    floor: Option<f32>,
    silent: u8,
    level: u32,
    loud: Arc<AtomicBool>,
}

impl Meter {
    fn new(piece: usize, loud: Arc<AtomicBool>) -> Self {
        Self {
            piece,
            min: 0.0,
            max: 0.0,
            sum: 0.0,
            sum_sq: 0.0,
            finite: 0,
            seen: 0,
            floor: None,
            silent: 0,
            level: 0,
            loud,
        }
    }

    fn listen<T: cpal::SizedSample>(&mut self, data: &[T])
    where
        f32: cpal::FromSample<T>,
    {
        for sample in data {
            let value = sample.to_sample::<f32>();
            if value.is_finite() {
                let value = value.clamp(-1.0, 1.0);
                if self.finite == 0 {
                    self.min = value;
                    self.max = value;
                } else {
                    self.min = self.min.min(value);
                    self.max = self.max.max(value);
                }
                let v = f64::from(value);
                self.sum += v;
                self.sum_sq += v * v;
                self.finite += 1;
            }
            self.seen += 1;
            if self.seen >= self.piece {
                self.finish_piece();
            }
        }
    }

    fn finish_piece(&mut self) {
        let (rms, ac_peak) = if self.finite > 0 {
            let n = self.finite as f64;
            let mean = self.sum / n;
            let rms = (self.sum_sq / n - mean * mean).max(0.0).sqrt() as f32;
            let mean = mean as f32;
            let ac_peak = (self.max - mean).abs().max((self.min - mean).abs());
            (rms, ac_peak)
        } else {
            (0.0, 0.0)
        };
        let above = if rms <= NOTHING {
            false
        } else if rms <= TRACE {
            self.silent = self.silent.saturating_add(1);
            if self.silent >= SILENT_PIECES {
                self.floor = Some(rms);
            }
            false
        } else {
            self.silent = 0;
            let above = self.floor.is_some_and(|floor| rms >= floor * ABOVE_FLOOR);
            let rise = if above { FLOOR_RISE_LOUD } else { FLOOR_RISE };
            self.floor = Some(self.floor.map_or(rms, |prev| rms.min(prev * rise)));
            above
        };
        self.level = if ac_peak >= LOUD && above { self.level + 2 } else { self.level.saturating_sub(1) };
        if self.level >= ENOUGH {
            self.level = 0;
            self.loud.store(true, Ordering::Relaxed);
        }
        self.min = 0.0;
        self.max = 0.0;
        self.sum = 0.0;
        self.sum_sq = 0.0;
        self.finite = 0;
        self.seen = 0;
    }

    fn stream<T: cpal::SizedSample>(mut self, device: &cpal::Device, config: cpal::StreamConfig) -> Result<cpal::Stream, cpal::Error>
    where
        f32: cpal::FromSample<T>,
    {
        device.build_input_stream(config, move |data: &[T], _| self.listen(data), |_| {}, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_sound_counts_as_heard() {
        let heard = Heard::default();
        heard.listen(&[0.0f32; 480]);
        heard.listen(&[0i16; 480]);
        // What AISpeech's effects leave of it at 16 kHz.
        heard.listen(&[0.00002f32, -0.00002]);
        assert!(!heard.anything());
        heard.listen(&[0i16, 12]);
        assert!(heard.anything());
    }

    #[test]
    fn half_a_second_of_talking_is_loud_and_a_room_or_a_keyboard_is_not() {
        let loud = Arc::new(AtomicBool::new(false));
        let mut meter = Meter::new(480, loud.clone());
        let (quiet, noise) = ([0.004f32, -0.008].repeat(240), [0.0f32, 0.05, -0.03].repeat(160));
        // A quiet room for ten seconds, then a minute of typing in it, eight keys a second.
        for _ in 0..1000 {
            meter.listen(&quiet);
        }
        for _ in 0..500 {
            for piece in 0..12 {
                meter.listen(if piece < 3 { &noise } else { &quiet });
            }
        }
        assert!(!loud.load(Ordering::Relaxed));
        // Talking, in pieces as uneven as devices give them.
        for piece in noise.repeat(50).chunks(441) {
            meter.listen(piece);
        }
        assert!(loud.load(Ordering::Relaxed));
    }

    #[test]
    fn a_steady_loud_fan_or_dc_bias_does_not_bypass_effects_until_speech() {
        let loud = Arc::new(AtomicBool::new(false));
        let mut meter = Meter::new(480, loud.clone());
        let mut seed = 1u32;
        let mut lp = 0.0f32;
        let mut fan_sample = |i: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let w = seed as i32 as f32 / i32::MAX as f32;
            lp += 0.05 * (w - lp);
            let p = std::f32::consts::TAU * 220.0 * i as f32 / 48_000.0;
            // Loud raw laptop fan (~-28 dBFS, peaks well above LOUD = -36 dBFS).
            0.045 * (0.6 * w + 1.8 * lp + 0.4 * p.sin())
        };
        // Zeros while it starts (half a second), then 5 s of steady fan with +/- 3 dB wobble
        // and 200 ms of zeros in between: a working noise-suppression APO stays untouched.
        for _ in 0..50 {
            meter.listen(&[0.0f32; 480]);
        }
        for n in 0..500 {
            let chunk: [f32; 480] = if (200..220).contains(&n) {
                [0.0; 480]
            } else {
                let wobble = 10f32.powf((3.0 * (std::f32::consts::TAU * 0.6 * n as f32 * 0.01).sin()) / 20.0);
                std::array::from_fn(|i| (fan_sample(n * 480 + i) * wobble + 0.08).clamp(-1.0, 1.0))
            };
            meter.listen(&chunk);
        }
        assert!(!loud.load(Ordering::Relaxed), "steady loud fan + DC bias must not trigger raw bypass");
        // Actually talking over that same fan (+12 dB above it) still catches broken effects.
        for n in 500..560 {
            let chunk: [f32; 480] = std::array::from_fn(|i| {
                let idx = n * 480 + i;
                let voice = 0.25 * (std::f32::consts::TAU * 180.0 * idx as f32 / 48_000.0).sin();
                (fan_sample(idx) + voice + 0.08).clamp(-1.0, 1.0)
            });
            meter.listen(&chunk);
        }
        assert!(loud.load(Ordering::Relaxed), "speech over a loud fan must still trigger");
    }

    #[test]
    fn a_microphone_that_was_heard_is_not_looked_into() {
        let heard = Heard::default();
        let mut watch = Watch::new(heard.clone());
        watch.opened = Instant::now().checked_sub(SILENT).unwrap_or_else(Instant::now);
        heard.listen(&[0.1f32]);
        assert!(!watch.check(|| panic!("not to be asked for")));
        assert!(watch.done);
    }

    /// `cargo test -p voice -- --ignored --nocapture without_windows_effects`
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a microphone"]
    fn a_microphone_opens_without_windows_effects() {
        use cpal::traits::HostTrait;
        let host = cpal::default_host();
        for device in host.input_devices().expect("microphones") {
            let name = crate::audio::label(&device);
            let Some(second) = listen_without_effects(device.clone()) else {
                println!("{name}: not without effects");
                continue;
            };
            std::thread::sleep(Duration::from_millis(700));
            // As if it was loud, while the one with the effects gave nothing.
            println!("{name}: loud: {}", second.loud.swap(true, Ordering::Relaxed));
            let mut watch = Watch::new(Heard::default());
            watch.second = Some(second);
            assert!(!known(&device));
            assert!(watch.check(|| Some(device.clone())) && known(&device));
            // Opened again it comes without them, and isn't looked into another time.
            let again = microphone(device.clone());
            let _reopened = crate::audio::first_that_opens(&again, |config| {
                Ok(again.build_input_stream(crate::audio::input_stream_config(&again, config), |_: &[f32], _| {}, |_| {}, None)?)
            })
            .unwrap();
            let mut watch = Watch::new(Heard::default());
            watch.opened = Instant::now().checked_sub(SILENT).unwrap();
            assert!(!watch.check(|| Some(device.clone())) && watch.done);
        }
    }
}
