//! A last resort for Windows 10 machines where no process loopback delivers audio.
//! The reference is what RustCord sent to the speakers, including microphone monitoring.
//! Videos, notifications and other sounds played outside the call can remain in the mix.

#[cfg(target_os = "windows")]
pub(crate) use device::{Tap, run};

type Frame = [f32; 2];
const RATE: usize = 48_000;
/// A decision covers 40 ms, handed on in four ordinary mixer ticks.
const BLOCK: usize = RATE / 25;
const SEARCH: usize = 5 * BLOCK;
const MAX_DELAY: usize = RATE * 2 / 5;
const TAPS: usize = 32;
const HISTORY: usize = MAX_DELAY + SEARCH + TAPS;
const QUIET: f32 = 1e-10;
/// Everything is compared with its low tones turned down so far (a first difference): games,
/// music and voices are loudest there, and any two of them look alike for 40 ms.
const FLAT: f32 = 0.97;
/// How many samples one of a block's low tones covers: up to about 600 Hz, of which flattened
/// sound shows little (see [`Filter::copy_in_low_tones`]).
const LOW: usize = 40;
/// As much of the copy may be left in them, and so many times what is likely by chance.
const LOW_COPY: f32 = 0.1;
const LOW_CHANCE: f32 = 1.4;
/// The copy is looked for anew when more blocks than this look wrong in a row (or more than every
/// third one for a while). Each of them stays silent.
const DOUBTS: u8 = 3;

/// Independent partial sums let the compiler vectorise the correlations.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    debug_assert!(a.len().is_multiple_of(8));
    let mut sums = [0.0; 8];
    for (x, y) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
        for i in 0..8 {
            sums[i] += x[i] * y[i];
        }
    }
    sums.iter().sum()
}

/// Finds the strongest positive normalised cross-correlation. Both ends of an
/// interval must have appreciable energy for a coincidental match to count.
fn peak(reference: &[f32], mix: &[f32], from: usize, to: usize) -> Option<usize> {
    let end = reference.len() - mix.len();
    let energy = dot(mix, mix);
    if energy <= QUIET * mix.len() as f32 {
        return None;
    }
    let mut best = 0.0;
    let mut delay = None;
    for lag in from..=to {
        let x = &reference[end - lag..reference.len() - lag];
        let power = dot(x, x);
        if power > QUIET * x.len() as f32 {
            let score = dot(x, mix) / (power * energy).sqrt();
            if score > best {
                best = score;
                delay = Some(lag);
            }
        }
    }
    delay.filter(|_| best > 0.16)
}

/// Search first at 6 kHz, then at individual samples near that peak. A full
/// search runs at most five times a second and stops as soon as playback is found.
/// (Each pair is a sound as it was and the same one flattened.)
fn delay(reference: (&[f32], &[f32]), mix: (&[f32], &[f32])) -> Option<usize> {
    let mut x = [0.0; (MAX_DELAY + SEARCH) / 8];
    let mut y = [0.0; SEARCH / 8];
    coarser(&reference.0[TAPS..], &mut x);
    coarser(mix.0, &mut y);
    let coarse = peak(&x, &y, 0, MAX_DELAY / 8)? * 8;
    peak(
        reference.1,
        mix.1,
        coarse.saturating_sub(8),
        (coarse + 8).min(MAX_DELAY),
    )
}

/// A block's low tones alone, in one sample for every [`LOW`].
fn low_tones(sound: &[f32; BLOCK]) -> [f32; BLOCK / LOW] {
    std::array::from_fn(|i| sound[i * LOW..][..LOW].iter().sum())
}

/// One sample for every eight, flattened as far as is right for so few of them.
fn coarser(sound: &[f32], out: &mut [f32]) {
    let mut before = 0.0;
    for (out, input) in out.iter_mut().zip(sound.chunks_exact(8)) {
        let mean = input.iter().sum::<f32>() / 8.0;
        *out = mean - 0.8 * before;
        before = mean;
    }
}

/// Exponentially weighted normal equations for one side of the device. The
/// impulse response can extend to either side of the strongest correlation.
struct Filter {
    gram: [[f64; TAPS]; TAPS],
    cross: [f64; TAPS],
    energy: f64,
    samples: f64,
    taps: [f32; TAPS],
    /// Signed residual correlation over several decisions catches smaller
    /// volume changes hidden by louder game audio in any single block.
    bias: f32,
    weight: f32,
    background: f32,
    /// The same three of the low tones alone, over a second. A deep voice whose volume changes
    /// would go unnoticed behind a bright game: flattened sound shows mostly the game then.
    low: [f32; 3],
    /// It has held on sound loud enough to tell (see [`Filter::holds`]).
    proven: bool,
}

impl Filter {
    fn new() -> Self {
        Self {
            gram: [[0.0; TAPS]; TAPS],
            cross: [0.0; TAPS],
            energy: 0.0,
            samples: 0.0,
            taps: [0.0; TAPS],
            bias: 0.0,
            weight: 0.0,
            background: 0.0,
            low: [0.0; 3],
            proven: false,
        }
    }

    /// Accumulate X'X and X'y. Adjacent entries along a diagonal share all
    /// but two products. This costs two correlations per tap, not one per pair.
    fn learn(&mut self, x: &[f32], y: &[f32], main: usize) -> bool {
        let n = y.len();
        let start = TAPS - 1;
        let keep = 0.98; // About two seconds at 40 ms per update.
        self.energy = keep * self.energy + f64::from(dot(y, y));
        self.samples = keep * self.samples + n as f64;
        for d in 0..TAPS {
            let shifted = &x[start - d..start - d + n];
            self.cross[d] = keep * self.cross[d] + f64::from(dot(shifted, y));
            let mut sum = f64::from(dot(shifted, &x[start..]));
            for j in 0..TAPS - d {
                let i = j + d;
                if j != 0 {
                    let k = start - j;
                    sum += f64::from(x[k] * x[k - d] - x[k + n] * x[k + n - d]);
                }
                self.gram[i][j] = keep * self.gram[i][j] + sum;
            }
        }
        self.solve(main)
    }

    /// Solve by Cholesky decomposition. A small diagonal load keeps a tone
    /// (or nearly identical adjacent samples) from producing enormous gains.
    fn solve(&mut self, main: usize) -> bool {
        let power = self.gram[main][main];
        if power <= self.samples * f64::from(QUIET) {
            return false;
        }
        let mut lower = self.gram;
        let mut b = self.cross;
        for i in 0..TAPS {
            lower[i][i] += power * 0.0001;
            for j in 0..=i {
                let mut v = lower[i][j];
                for k in 0..j {
                    v -= lower[i][k] * lower[j][k];
                }
                if i == j {
                    if v <= 0.0 {
                        return false;
                    }
                    lower[i][j] = v.sqrt();
                } else {
                    lower[i][j] = v / lower[j][j];
                    b[i] -= lower[i][j] * b[j];
                }
            }
            b[i] /= lower[i][i];
        }
        for i in (0..TAPS).rev() {
            for j in i + 1..TAPS {
                b[i] -= lower[j][i] * b[j];
            }
            b[i] /= lower[i][i];
        }
        // A plain volume adjustment is usual. Keep just that one coefficient
        // unless the others explain more than a chance fit to the game would.
        let gain = self.cross[main] / power;
        let scalar = self.cross[main] * gain;
        let full: f64 = self.cross.iter().zip(b).map(|(x, h)| x * h).sum();
        let noise = (self.energy - full).max(0.0);
        if full - scalar <= noise * (4 * TAPS) as f64 / self.samples {
            self.taps.fill(0.0);
            self.taps[main] = gain as f32;
        } else {
            self.taps = b.map(|v| v as f32);
        }
        gain > 0.001 && self.taps.iter().all(|h| h.is_finite() && h.abs() < 4.0)
    }

    /// `y` without the copy of `x` in it, and that copy.
    fn split(&self, x: &[f32], y: &[f32]) -> ([f32; BLOCK], [f32; BLOCK]) {
        let mut copy = [0.0; BLOCK];
        for (i, &gain) in self.taps.iter().enumerate() {
            if gain != 0.0 {
                let start = TAPS - 1 - i;
                for (v, &sample) in copy.iter_mut().zip(&x[start..start + BLOCK]) {
                    *v += sample * gain;
                }
            }
        }
        (std::array::from_fn(|i| y[i] - copy[i]), copy)
    }

    /// Whether the low tones of what is left still have some of the copy in them. (Few of them
    /// fit into a block, and any two alike by chance: only many blocks together tell.)
    fn copy_in_low_tones(&mut self, rest: &[f32; BLOCK], copy: &[f32; BLOCK]) -> bool {
        let (rest, copy) = (low_tones(rest), low_tones(copy));
        let power = dot(&copy, &copy);
        let keep = 0.95_f32;
        let [bias, weight, background] = &mut self.low;
        *bias = keep * *bias + dot(&copy, &rest);
        *weight = keep * *weight + power;
        *background = keep * keep * *background + power * dot(&rest, &rest);
        bias.abs() > LOW_COPY * *weight + LOW_CHANCE * background.sqrt()
    }

    /// Check on fresh data (flattened, see [`FLAT`]) before adding it to the
    /// fit, so the fit cannot confirm itself. `None` if it no longer holds,
    /// else whether there is something to learn from here.
    fn holds(&mut self, x: &[f32], y: &[f32]) -> Option<bool> {
        let (out, predicted) = self.split(x, y);
        let power = dot(&predicted, &predicted);
        let rest = dot(&out, &out);
        // A level step or a slipped clock leaves a copy of the prediction in
        // the residual (inverted if too much was taken out). Allow for chance
        // correlation with unrelated sound, but require a measurable copy.
        let residual = dot(&predicted, &out);
        self.bias = 0.8 * self.bias + residual;
        self.weight = 0.8 * self.weight + power;
        self.background = 0.64 * self.background + power * rest;
        // A call far below everything else (14 dB) can't show that this is the right copy. Once
        // that has been seen it needn't: what a small change leaves of it is lower still.
        let clear = power > 0.04 * rest;
        if !(clear || self.proven)
            || residual.abs() > 0.025 * power + 0.10 * (power * rest).sqrt()
            || self.bias.abs() > 0.025 * self.weight + 0.10 * self.background.sqrt()
        {
            return None;
        }
        // A change partway through the block can disappear in the average.
        let holds = predicted
            .chunks_exact(BLOCK / 4)
            .zip(out.chunks_exact(BLOCK / 4))
            .all(|(p, r)| {
                let power = dot(p, p);
                dot(p, r).abs() <= 0.025 * power + 0.22 * (power * dot(r, r)).sqrt()
            });
        self.proven |= holds && clear;
        holds.then_some(clear)
    }
}

/// What a block says about the copy that was found.
enum Verdict {
    Right,
    Wrong,
    /// Nothing, as the call should be silent in it.
    Untold,
}

struct Removal {
    reference: [Vec<f32>; 2],
    mix: [Vec<f32>; 2],
    /// Both once more, flattened (see [`FLAT`]).
    flat_reference: [Vec<f32>; 2],
    flat_mix: [Vec<f32>; 2],
    filters: [Filter; 2],
    lag: Option<usize>,
    locked: bool,
    /// Two for each block that looked wrong, less one for each that was right.
    doubts: u8,
    /// The last block with the call in it looked wrong.
    doubted: bool,
    collected: usize,
}

impl Removal {
    fn new() -> Self {
        Self {
            reference: std::array::from_fn(|_| vec![0.0; HISTORY]),
            mix: std::array::from_fn(|_| vec![0.0; SEARCH]),
            flat_reference: std::array::from_fn(|_| vec![0.0; HISTORY]),
            flat_mix: std::array::from_fn(|_| vec![0.0; SEARCH]),
            filters: std::array::from_fn(|_| Filter::new()),
            lag: None,
            locked: false,
            doubts: 0,
            doubted: false,
            collected: 0,
        }
    }

    fn lose(&mut self) {
        if self.locked {
            log::info!("Go Live: lost RustCord's sound in the output");
        }
        self.locked = false;
        self.lag = None;
        self.doubts = 0;
        self.doubted = false;
        self.collected = 0;
    }

    /// A discontinuity invalidates even the recent history used for acquisition.
    fn reset(&mut self) {
        self.lose();
        let flat = self.flat_reference.iter_mut().chain(&mut self.flat_mix);
        for channel in self.reference.iter_mut().chain(&mut self.mix).chain(flat) {
            channel.fill(0.0);
        }
    }

    /// Both inputs contain one block of 48 kHz stereo. Silence in the reference
    /// needs no cancellation. An audible but unverified copy must stay private.
    fn process(&mut self, reference: &[Frame], mix: &mut [Frame]) {
        for side in 0..2 {
            let (x, y) = (&mut self.reference[side], &mut self.mix[side]);
            x.copy_within(BLOCK.., 0);
            y.copy_within(BLOCK.., 0);
            for i in 0..BLOCK {
                x[HISTORY - BLOCK + i] = reference[i][side];
                y[SEARCH - BLOCK + i] = mix[i][side];
            }
            for (flat, new) in [(&mut self.flat_reference[side], &*x), (&mut self.flat_mix[side], &*y)] {
                flat.copy_within(BLOCK.., 0);
                for i in new.len() - BLOCK..new.len() {
                    flat[i] = new[i] - FLAT * new[i - 1];
                }
            }
        }
        let energy = self.reference.each_ref().map(|x| dot(x, x));
        let side = usize::from(energy[1] > energy[0]);
        // Whether some of the call can be in this block, whatever its delay.
        let possible = energy[side] > QUIET * BLOCK as f32;
        if let Some(lag) = self.lag {
            match self.remove(lag, mix) {
                Verdict::Right => {
                    self.doubts = self.doubts.saturating_sub(1);
                    self.doubted = false;
                }
                // (If its delay is another one by now, the call is in just those blocks.)
                Verdict::Untold if self.doubted && possible => mix.fill([0.0; 2]),
                Verdict::Untold => {}
                // It can look wrong by chance, so a copy that was found isn't dropped at once.
                Verdict::Wrong => {
                    mix.fill([0.0; 2]);
                    self.doubts += 2;
                    self.doubted = true;
                    if !self.locked || self.doubts > 2 * DOUBTS {
                        self.lose();
                    }
                }
            }
            return;
        }
        self.collected = (self.collected + BLOCK).min(SEARCH);
        if !possible {
            return;
        }
        mix.fill([0.0; 2]);
        if self.collected >= SEARCH {
            self.collected = 0;
            let reference = (&self.reference[side][..], &self.flat_reference[side][..]);
            if let Some(lag) = delay(reference, (&self.mix[side], &self.flat_mix[side])) {
                let main = lag.min(TAPS / 2 - 1);
                for channel in 0..2 {
                    let x = window(&self.flat_reference[channel], lag - main, SEARCH);
                    self.filters[channel] = Filter::new();
                    if !self.filters[channel].learn(x, &self.flat_mix[channel], main) && channel == side
                    {
                        return;
                    }
                }
                self.lag = Some(lag);
            }
        }
    }

    fn remove(&mut self, lag: usize, mix: &mut [Frame]) -> Verdict {
        let main = lag.min(TAPS / 2 - 1);
        let mut audible = false;
        for side in 0..2 {
            let x = window(&self.reference[side], lag - main, BLOCK);
            let filter = &mut self.filters[side];
            let aligned = TAPS - 1 - main;
            if x[aligned..aligned + BLOCK].iter().all(|s| s.abs() < 1e-5)
                && (filter
                    .taps
                    .iter()
                    .enumerate()
                    .all(|(i, h)| i == main || *h == 0.0)
                    || x.iter().all(|s| s.abs() < 1e-5))
            {
                continue;
            }
            // (The taps are the same for both.)
            let (out, copy) = filter.split(x, &self.mix[side][SEARCH - BLOCK..]);
            let flat = (window(&self.flat_reference[side], lag - main, BLOCK), &self.flat_mix[side][SEARCH - BLOCK..]);
            let left = filter.copy_in_low_tones(&out, &copy);
            let Some(clear) = filter.holds(flat.0, flat.1).filter(|_| !left) else { return Verdict::Wrong };
            if clear && !filter.learn(flat.0, flat.1, main) {
                return Verdict::Wrong;
            }
            for (frame, v) in mix.iter_mut().zip(out) {
                frame[side] = v;
            }
            audible = true;
        }
        if audible && !self.locked {
            self.locked = true;
            let gain = self
                .filters
                .iter()
                .map(|f| f.taps.iter().sum::<f32>())
                .fold(0.0, f32::max);
            log::info!(
                "Go Live: found RustCord's sound in the output ({} ms, gain {gain:.3})",
                lag / 48
            );
        }
        match (self.locked, audible) {
            // (Nothing has shown yet that it is the right one.)
            (false, _) => Verdict::Wrong,
            (true, true) => Verdict::Right,
            (true, false) => Verdict::Untold,
        }
    }
}

/// Includes the preceding samples needed by the last tap.
fn window(x: &[f32], lag: usize, n: usize) -> &[f32] {
    let end = x.len() - lag;
    &x[end - n - (TAPS - 1)..end]
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod device {
    use super::*;
    use crate::mic::Resampler;
    use std::{
        collections::VecDeque,
        sync::{
            Arc, Mutex, PoisonError,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::E_FAIL,
            Media::{
                Audio::*,
                MediaFoundation::{MFAudioFormat_Float, MFAudioFormat_PCM},
            },
            System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
        },
        core::Result,
    };

    const TICK: usize = RATE / 100;
    const PERIOD: Duration = Duration::from_millis(10);
    const CAPACITY: usize = RATE / 4;

    static RECORDING: AtomicBool = AtomicBool::new(false);
    static READERS: Mutex<Vec<Reader>> = Mutex::new(Vec::new());

    /// Only the speaker opener and capture worker touch the list. The real-time
    /// callback never needs to wait for either one.
    pub(crate) struct Tap {
        write: rtrb::Producer<Frame>,
        overflow: Arc<AtomicBool>,
    }

    struct Reader {
        read: rtrb::Consumer<Frame>,
        overflow: Arc<AtomicBool>,
        rate: u32,
        device: Option<cpal::DeviceId>,
    }

    impl Tap {
        pub(crate) fn new(rate: u32, device: Option<cpal::DeviceId>) -> Self {
            let (write, read) = rtrb::RingBuffer::new(rate as usize / 4);
            let overflow = Arc::new(AtomicBool::new(false));
            let mut readers = READERS.lock().unwrap_or_else(PoisonError::into_inner);
            readers.retain(|r| !r.read.is_abandoned());
            readers.push(Reader {
                read,
                overflow: overflow.clone(),
                rate,
                device,
            });
            Self { write, overflow }
        }

        /// Copy the final speaker buffer, including silent callbacks and the
        /// device's own quantisation. Mono speakers play both sides together.
        pub(crate) fn played<T: cpal::SizedSample>(&mut self, data: &[T], channels: usize)
        where
            f32: cpal::FromSample<T>,
        {
            if !RECORDING.load(Ordering::Acquire) {
                return;
            }
            let frames = data.chunks_exact(channels);
            if let Ok(chunk) = self.write.write_chunk_uninit(frames.len()) {
                chunk.fill_from_iter(frames.map(|f| {
                    let left = f[0].to_sample::<f32>();
                    [left, f.get(1).map_or(left, |r| r.to_sample::<f32>())]
                }));
            } else {
                self.overflow.store(true, Ordering::Release);
            }
        }
    }

    struct Recording;

    impl Drop for Recording {
        fn drop(&mut self) {
            RECORDING.store(false, Ordering::Release);
        }
    }

    /// Run on the share's COM thread. A new endpoint, playback stream or
    /// encryption generation starts with empty queues and a fresh fit.
    pub(crate) fn run(
        stopped: impl Fn() -> bool,
        generation: impl Fn() -> (u64, bool),
        send: impl Fn(&[f32], u64),
    ) -> Result<()> {
        run_on(default_output, stopped, generation, send)
    }

    fn run_on(
        output: impl Fn(&IMMDeviceEnumerator) -> Result<(IMMDevice, String)>,
        stopped: impl Fn() -> bool,
        generation: impl Fn() -> (u64, bool),
        send: impl Fn(&[f32], u64),
    ) -> Result<()> {
        RECORDING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| E_FAIL)?;
        let _recording = Recording;
        // SAFETY: the worker has already entered the multithreaded apartment.
        let devices: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let mut failures = 0;
        while !stopped() {
            let (epoch, ready) = generation();
            if !ready {
                std::thread::sleep(PERIOD);
                continue;
            }
            let result = record(
                || output(&devices),
                || stopped() || generation() != (epoch, true),
                |frame| {
                    failures = 0;
                    send(frame, epoch);
                },
            );
            if let Err(error) = result {
                failures += 1;
                if failures >= 8 {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        Ok(())
    }

    fn default_output(devices: &IMMDeviceEnumerator) -> Result<(IMMDevice, String)> {
        // SAFETY: the endpoint owns a valid id. GetId gives the caller a COM
        // allocation, released here even if conversion fails.
        unsafe {
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let raw = device.GetId()?;
            let id = raw.to_string();
            CoTaskMemFree(Some(raw.0.cast()));
            Ok((device, id?))
        }
    }

    struct Format {
        rate: u32,
        channels: usize,
        bytes: usize,
        float: bool,
    }

    impl Format {
        /// Accept the shared mix itself, including the extensible form in
        /// which Windows normally describes floating point speakers.
        fn open(client: &IAudioClient) -> Result<Self> {
            // SAFETY: GetMixFormat returns a COM allocation containing the
            // header followed by cbSize bytes. Initialize copies the format.
            unsafe {
                let raw = client.GetMixFormat()?;
                let format = *raw;
                let tag = if format.wFormatTag == 0xfffe && format.cbSize >= 22 {
                    let kind = (*raw.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat;
                    if kind == MFAudioFormat_Float {
                        3
                    } else if kind == MFAudioFormat_PCM {
                        1
                    } else {
                        0
                    }
                } else {
                    format.wFormatTag
                };
                let rate = format.nSamplesPerSec;
                let channels = usize::from(format.nChannels);
                let bytes = usize::from(format.wBitsPerSample) / 8;
                let valid = matches!((tag, format.wBitsPerSample), (3, 32) | (1, 16 | 24 | 32))
                    && (1..=64).contains(&channels)
                    && (8000..=768_000).contains(&rate)
                    && usize::from(format.nBlockAlign) == channels * bytes;
                let opened = if valid {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        1_000_000,
                        0,
                        raw,
                        None,
                    )
                } else {
                    Err(E_FAIL.into())
                };
                CoTaskMemFree(Some(raw.cast()));
                opened?;
                Ok(Self {
                    rate,
                    channels,
                    bytes,
                    float: tag == 3,
                })
            }
        }

        fn sample(&self, bytes: &[u8]) -> f32 {
            if self.float {
                let v = f32::from_le_bytes(bytes[..4].try_into().unwrap());
                return if v.is_finite() { v } else { 0.0 };
            }
            // Left-align signed PCM, including packed 24-bit samples.
            let mut data = [0; 4];
            data[4 - self.bytes..].copy_from_slice(&bytes[..self.bytes]);
            i32::from_le_bytes(data) as f32 / 2147483648.0
        }

        /// Copy each packet before releasing it. On surround devices the
        /// first pair is front left and right, as in Playback::render.
        fn drain(&self, capture: &IAudioCaptureClient, mix: &mut Queue) -> Result<bool> {
            let mut gap = false;
            for _ in 0..32 {
                // SAFETY: the capture client stays on its owning thread. Every
                // successful GetBuffer is paired with one ReleaseBuffer.
                unsafe {
                    if capture.GetNextPacketSize()? == 0 {
                        break;
                    }
                    let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                    let valid = frames <= self.rate / 4 && (silent || !data.is_null());
                    if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                        gap = true;
                        mix.clear();
                    }
                    if valid && frames != 0 {
                        if silent {
                            for _ in 0..frames {
                                mix.push([0.0; 2]);
                            }
                        } else {
                            let stride = self.bytes * self.channels;
                            let packet = std::slice::from_raw_parts(data, frames as usize * stride);
                            for f in packet.chunks_exact(stride) {
                                let left = self.sample(f);
                                let right = if self.channels == 1 {
                                    left
                                } else {
                                    self.sample(&f[self.bytes..])
                                };
                                mix.push([left, right]);
                            }
                        }
                    }
                    capture.ReleaseBuffer(frames)?;
                    if !valid {
                        return Err(E_FAIL.into());
                    }
                }
            }
            Ok(gap)
        }
    }

    /// The two clocks are the same device clock, but callbacks and packets
    /// arrive in different sized bursts. Never advance either by a wall-clock
    /// tick when it has delivered nothing.
    struct Queue {
        frames: VecDeque<Frame>,
        convert: [Option<Resampler>; 2],
        overflow: bool,
    }

    impl Queue {
        fn new(rate: u32) -> Self {
            Self {
                frames: VecDeque::with_capacity(CAPACITY),
                convert: std::array::from_fn(|_| Resampler::new(rate)),
                overflow: false,
            }
        }

        fn clear(&mut self) {
            self.frames.clear();
            self.overflow = false;
            for r in self.convert.iter_mut().flatten() {
                r.reset();
            }
        }

        fn push(&mut self, frame: Frame) {
            if self.frames.len() + 6 > CAPACITY {
                self.overflow = true;
                return;
            }
            if let [Some(left), Some(right)] = &mut self.convert {
                // At most six outputs for one input at the lowest rate (8 kHz).
                let mut waiting = [0.0; 6];
                let mut n = 0;
                left.process(frame[0], |v| {
                    waiting[n] = v;
                    n += 1;
                });
                let mut l = waiting.into_iter();
                right.process(frame[1], |v| self.frames.push_back([l.next().unwrap(), v]));
            } else {
                self.frames.push_back(frame);
            }
        }

        fn take(&mut self, block: &mut [Frame]) {
            for (v, f) in block.iter_mut().zip(self.frames.drain(..BLOCK)) {
                *v = f;
            }
        }
    }

    struct Stream {
        mix: Queue,
        reference: Queue,
        source: Option<Arc<AtomicBool>>,
        removal: Removal,
        output: Vec<Frame>,
        offset: usize,
        guard: usize,
    }

    impl Stream {
        fn new(rate: u32) -> Self {
            Self {
                mix: Queue::new(rate),
                reference: Queue::new(48_000),
                source: None,
                removal: Removal::new(),
                output: vec![[0.0; 2]; BLOCK],
                offset: BLOCK,
                guard: MAX_DELAY,
            }
        }

        /// Discard both timelines together. Audio already queued at the
        /// speakers before the tap started can still contain the call.
        fn reset(&mut self) {
            self.removal.reset();
            self.mix.clear();
            self.reference.clear();
            self.offset = BLOCK;
            self.guard = MAX_DELAY;
            // Leave room for a callback that was already in flight at reset.
            if self.source.is_some() {
                self.mix.frames.resize(2 * TICK, [0.0; 2]);
            }
        }

        /// Match the CPAL WASAPI id to the actual endpoint being recorded.
        /// With two overlapping speaker streams, neither alone proves safety.
        fn read(&mut self, id: &str) -> bool {
            let mut readers = READERS.lock().unwrap_or_else(PoisonError::into_inner);
            readers.retain(|r| !r.read.is_abandoned());
            let mut same = readers.iter_mut().filter(|r| {
                r.device
                    .as_ref()
                    .is_none_or(|d| d.id().eq_ignore_ascii_case(id))
            });
            let Some(reader) = same.next() else {
                if self.source.take().is_some() {
                    self.reset();
                }
                return true;
            };
            if same.next().is_some() {
                return false;
            }
            let changed = self
                .source
                .as_ref()
                .is_none_or(|s| !Arc::ptr_eq(s, &reader.overflow));
            let overflow = reader.overflow.swap(false, Ordering::AcqRel);
            if changed {
                self.source = Some(reader.overflow.clone());
                self.reference = Queue::new(reader.rate);
            }
            if changed || overflow {
                self.reset();
            }
            let count = reader.read.slots();
            if let Ok(chunk) = reader.read.read_chunk(count) {
                if !changed && !overflow {
                    let (a, b) = chunk.as_slices();
                    for &f in a.iter().chain(b) {
                        self.reference.push(f);
                    }
                }
                chunk.commit_all();
            }
            true
        }

        /// An idle endpoint need not send silent packets. Keep the handoff
        /// clock running without inserting made-up samples into either fit.
        fn tick(&mut self, send: &mut impl FnMut(&[f32])) {
            if self.mix.overflow || self.reference.overflow {
                self.reset();
            }
            if self.offset == BLOCK
                && self.mix.frames.len() >= BLOCK
                && (self.source.is_none() || self.reference.frames.len() >= BLOCK)
            {
                self.mix.take(&mut self.output);
                if self.source.is_some() {
                    let mut reference = [[0.0; 2]; BLOCK];
                    self.reference.take(&mut reference);
                    self.removal.process(&reference, &mut self.output);
                }
                self.offset = 0;
            }
            if self.offset == BLOCK {
                if self.source.is_none() && self.mix.frames.is_empty() {
                    self.guard = self.guard.saturating_sub(TICK);
                }
                send(&[0.0; 2 * TICK]);
            } else {
                let tick = &self.output[self.offset..self.offset + TICK];
                if self.guard != 0 {
                    self.guard -= TICK;
                    send(&[0.0; 2 * TICK]);
                } else {
                    send(tick.as_flattened());
                }
                self.offset += TICK;
            }
        }
    }

    fn record(
        output: impl Fn() -> Result<(IMMDevice, String)>,
        stopped: impl Fn() -> bool,
        mut send: impl FnMut(&[f32]),
    ) -> Result<()> {
        let (device, id) = output()?;
        // SAFETY: the client and its services stay on this worker until Stop.
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let format = Format::open(&client)?;
        let mut stream = Stream::new(format.rate);
        // SAFETY: the client was initialised for loopback on this endpoint.
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        // SAFETY: the initialised client is stopped on every exit below.
        unsafe { client.Start()? };
        let result = (|| {
            let mut next = Instant::now();
            let mut check = next + Duration::from_secs(1);
            while !stopped() {
                let now = Instant::now();
                if now >= check {
                    if output()?.1 != id {
                        break;
                    }
                    check = now + Duration::from_secs(1);
                }
                if now > next + Duration::from_millis(100) {
                    stream.reset();
                    next = now;
                }
                let gap = format.drain(&capture, &mut stream.mix)?;
                if !stream.read(&id) || (gap && stream.source.is_some()) {
                    stream.reset();
                }
                stream.tick(&mut send);
                next += PERIOD;
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
            Ok(())
        })();
        if !stopped() {
            stream.removal.lose();
        }
        // SAFETY: Start succeeded and the capture service is still alive.
        let stop = unsafe { client.Stop() };
        result.and(stop)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn stereo_rate_conversion_and_idle_ticks() {
            let mut stream = Stream::new(44_100);
            let mut sent = 0;
            for _ in 0..MAX_DELAY / TICK {
                stream.tick(&mut |frame| {
                    assert_eq!(frame, &[0.0; TICK * 2]);
                    sent += 1;
                });
            }
            assert_eq!(sent, MAX_DELAY / TICK);
            for _ in 0..1764 {
                stream.mix.push([0.4, -0.2]);
            }
            assert_eq!(stream.mix.frames.len(), BLOCK);
            for _ in 0..4 {
                stream.tick(&mut |frame| {
                    assert_eq!(frame.len(), TICK * 2);
                    for pair in frame.chunks_exact(2) {
                        assert!((pair[0] - 0.4).abs() < 1e-5 && (pair[1] + 0.2).abs() < 1e-5);
                    }
                });
            }
            stream.reset();
            assert!(stream.mix.frames.is_empty());
            assert_eq!(stream.offset, BLOCK);
        }

        /// The whole way on a real output. RUSTCORD_OUTPUT is part of the name of one that
        /// nobody hears, such as a virtual cable's. The call is noise, the game a tone.
        #[test]
        #[ignore = "plays on the output that RUSTCORD_OUTPUT names"]
        fn keeps_the_game_and_removes_the_call_on_a_real_output() {
            use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
            use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
            const LEVEL: f32 = 0.02;
            const PITCH: f32 = 730.0;
            let name = std::env::var("RUSTCORD_OUTPUT").expect("RUSTCORD_OUTPUT isn't set");
            let output = cpal::default_host()
                .output_devices()
                .unwrap()
                .find(|d| d.description().is_ok_and(|d| d.to_string().contains(&name)))
                .expect("no such output");
            let config = output.default_output_config().unwrap().config();
            let (rate, channels) = (config.sample_rate as f32, usize::from(config.channels));
            println!("{rate} Hz, {channels} channels");
            let play = |mut fill: Box<dyn FnMut(&mut [f32]) + Send>| {
                let stream = output.build_output_stream(config, move |data: &mut [f32], _| fill(data), |_| {}, None).unwrap();
                stream.play().unwrap();
                stream
            };
            let mut tap = Tap::new(config.sample_rate, output.id().ok());
            let mut seed = 5;
            let call = play(Box::new(move |data| {
                for frame in data.chunks_exact_mut(channels) {
                    frame.fill(super::super::tests::noise(&mut seed) * LEVEL);
                }
                tap.played(data, channels);
            }));
            let mut n = 0;
            let game = play(Box::new(move |data| {
                for frame in data.chunks_exact_mut(channels) {
                    frame.fill((std::f32::consts::TAU * PITCH * n as f32 / rate).sin() * LEVEL);
                    n = (n + 1) % rate as usize;
                }
            }));
            let id = output.id().unwrap().id().to_string();
            let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
            let record = move || {
                // SAFETY: the thread uses COM until it ends.
                unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
                let heard = Mutex::new(Vec::new());
                let start = Instant::now();
                run_on(
                    // SAFETY: `wide` ends with a zero and outlives the call.
                    |devices| Ok((unsafe { devices.GetDevice(windows::core::PCWSTR(wide.as_ptr()))? }, id.clone())),
                    || start.elapsed() >= Duration::from_secs(6),
                    || (1, true),
                    |frame, _| heard.lock().unwrap().extend(frame.chunks_exact(2).map(|f| f[0])),
                )
                .unwrap();
                heard.into_inner().unwrap()
            };
            let heard: Vec<f32> = std::thread::spawn(record).join().unwrap();
            drop((call, game));
            let last = &heard[heard.len() - 2 * RATE..];
            let (mut sine, mut cosine) = (0.0, 0.0);
            let angle = |i: usize| std::f64::consts::TAU * f64::from(PITCH) * i as f64 / RATE as f64;
            for (i, &v) in last.iter().enumerate() {
                sine += f64::from(v) * angle(i).sin() * 2.0 / last.len() as f64;
                cosine += f64::from(v) * angle(i).cos() * 2.0 / last.len() as f64;
            }
            let rest = last.iter().enumerate().map(|(i, &v)| (f64::from(v) - sine * angle(i).sin() - cosine * angle(i).cos()).powi(2)).sum::<f64>() / last.len() as f64;
            let call = f64::from(LEVEL).powi(2) / 3.0;
            println!("the game at {:.5} of {LEVEL}, the call {:.1} dB lower", sine.hypot(cosine), 10.0 * (call / rest).log10());
            assert!((sine.hypot(cosine) / f64::from(LEVEL) - 1.0).abs() < 0.05);
            assert!(rest < call * 0.01);
        }

        #[test]
        fn signed_mix_samples() {
            for bytes in 2..=4 {
                let format = Format {
                    rate: 48_000,
                    channels: 2,
                    bytes,
                    float: false,
                };
                assert_eq!(
                    format.sample(&(-1073741824_i32).to_le_bytes()[4 - bytes..]),
                    -0.5
                );
                assert_eq!(
                    format.sample(&1073741824_i32.to_le_bytes()[4 - bytes..]),
                    0.5
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (*seed as i32) as f32 / i32::MAX as f32
    }

    /// Independent stereo playback and game audio, with optional pauses.
    struct Scene {
        removal: Removal,
        seed: u32,
        past: Vec<Frame>,
        time: usize,
        /// The game's sound by the time and a random sample.
        game: fn(f32, f32) -> f32,
    }

    impl Scene {
        fn new() -> Self {
            Self {
                removal: Removal::new(),
                seed: 47,
                past: vec![[0.0; 2]; MAX_DELAY + BLOCK + TAPS],
                time: 0,
                game: |t, sample| sample + tone(730.0, t),
            }
        }

        /// Returns the error relative to the game and to the voice, in power.
        /// A muted block scores poorly here too, even if the voice is gone.
        fn play(
            &mut self,
            lag: usize,
            impulse: &[f32],
            reference: impl Fn(f32, f32) -> f32,
            level: f32,
            blocks: usize,
        ) -> (f64, f64) {
            let mut error = 0.0;
            let mut voice = 0.0;
            let mut game = 0.0;
            let mut mix = vec![[0.0; 2]; BLOCK];
            let mut expected = mix.clone();
            for _ in 0..blocks {
                self.past.copy_within(BLOCK.., 0);
                let start = self.past.len() - BLOCK;
                for i in 0..BLOCK {
                    for side in 0..2 {
                        let t = (self.time + i) as f32 / RATE as f32;
                        self.past[start + i][side] = reference(t, noise(&mut self.seed));
                        let other = level * (self.game)(t, noise(&mut self.seed));
                        let own = impulse
                            .iter()
                            .enumerate()
                            .map(|(j, h)| h * self.past[start + i - lag - j][side])
                            .sum::<f32>()
                            * [1.0, 0.8][side];
                        voice += f64::from(own * own);
                        game += f64::from(other * other);
                        mix[i][side] = other + own;
                        expected[i][side] = other;
                    }
                }
                self.time += BLOCK;
                self.removal.process(&self.past[start..], &mut mix);
                for (got, want) in mix.as_flattened().iter().zip(expected.as_flattened()) {
                    error += f64::from((got - want).powi(2));
                }
            }
            (error / game.max(1e-20), error / voice.max(1e-20))
        }

        fn check(&self, (game, voice): (f64, f64)) {
            assert!(self.removal.locked);
            assert!(
                voice < 0.001,
                "less than 30 dB removed: {voice}, game error {game}"
            );
            assert!(game < 0.001, "game changed: {game}");
        }
    }

    fn speaking(_: f32, sample: f32) -> f32 {
        sample * 0.4
    }

    fn tone(pitch: f32, t: f32) -> f32 {
        (std::f32::consts::TAU * pitch * t).sin()
    }

    #[test]
    fn delay_and_volume() {
        for (lag, gain) in [(0, 1.0), (193, 0.5), (4817, 0.2), (14_400, 0.05)] {
            let mut s = Scene::new();
            let level = if gain == 0.05 { 0.025 } else { gain * 0.1 };
            s.play(lag, &[gain], speaking, level, 25);
            let error = s.play(lag, &[gain], speaking, level, 50);
            s.check(error);
            assert_eq!(s.removal.lag, Some(lag));
        }
    }

    /// Somebody speaks softly while the game is loud: the game goes on, and what is left of the
    /// voice stays 30 dB below it.
    #[test]
    fn a_call_far_below_the_game_does_not_cut_the_sound() {
        let mut s = Scene::new();
        s.play(960, &[0.5], speaking, 0.1, 50);
        assert!(s.removal.locked);
        for (volume, blocks) in [(0.05, 100), (0.01, 1500), (0.4, 100)] {
            let (game, _) = s.play(960, &[0.5], |_, x| x * volume, 0.4, blocks);
            assert!(s.removal.locked, "lost at {volume}");
            assert!(game < 0.001, "game changed at {volume}: {game}");
        }
    }

    /// The bass of a game and the low tones of a voice look alike for 40 ms. That doesn't cut the
    /// game either.
    #[test]
    fn a_game_with_bass_goes_on_while_people_talk() {
        const LAG: usize = 967;
        let mut removal = Removal::new();
        let mut voice = vec![0.0; LAG + BLOCK];
        let (mut seed, mut tone, mut rumble) = (99, 0.0, [0.0; 2]);
        let mut cut = 0;
        for block in 0..500 {
            voice.copy_within(BLOCK.., 0);
            let mut mix = vec![[0.0; 2]; BLOCK];
            for i in 0..BLOCK {
                let t = (block * BLOCK + i) as f32 / RATE as f32;
                // A throat's 125 pulses a second, dulled, in syllables.
                tone = 0.93 * tone + f32::from((block * BLOCK + i) % 384 == 0) + 0.01 * noise(&mut seed);
                voice[LAG + i] = 0.2 * tone * (t * 12.0).sin().max(0.0);
                for side in 0..2 {
                    rumble[side] = 0.995 * rumble[side] + 0.05 * noise(&mut seed);
                    let beat = (-6.0 * (t * 2.0).fract()).exp();
                    let bass = 0.5 * beat * (std::f32::consts::TAU * 55.0 * t).sin();
                    mix[i][side] = 0.1 * (rumble[side] + bass) + 0.6 * voice[i];
                }
            }
            let reference: Vec<Frame> = voice[LAG..].iter().map(|&v| [v; 2]).collect();
            removal.process(&reference, &mut mix);
            cut += usize::from(mix.iter().all(|f| *f == [0.0; 2]));
        }
        assert!(cut < 15, "{cut} of 500 blocks are silent");
    }

    #[test]
    fn filtered_playback() {
        let mut s = Scene::new();
        let taps = [
            0.68, 0.21, 0.12, -0.16, 0.15, 0.04, 0.03, -0.05, 0.08, -0.04, 0.06, 0.09, -0.06, 0.02,
            0.04, 0.05,
        ];
        s.play(2731, &taps, speaking, 0.05, 40);
        let error = s.play(2731, &taps, speaking, 0.05, 75);
        s.check(error);
    }

    #[test]
    fn level_and_delay_changes_fail_closed_and_recover() {
        let mut s = Scene::new();
        for (lag, gain) in [(713, 0.8), (713, 0.16), (10004, 0.16), (17, 0.7)] {
            let first = s.play(lag, &[gain], speaking, 0.02, 1);
            assert!((first.0 - 1.0).abs() < 1e-6, "unverified audio got through");
            s.play(lag, &[gain], speaking, 0.02, 23);
            let error = s.play(lag, &[gain], speaking, 0.02, 20);
            s.check(error);
        }
        s.removal.reset();
        assert!(!s.removal.locked);
    }

    /// A deep voice shows only in the low tones, however bright the game is: when its volume
    /// changes there, that is noticed too.
    #[test]
    fn a_deep_voice_behind_a_bright_game_is_noticed() {
        let deep = |t: f32, _: f32| 0.1 * tone(200.0, t);
        let mut s = Scene::new();
        s.play(967, &[0.5], speaking, 0.02, 40);
        s.game = |t, _| tone(4000.0, t);
        let error = s.play(967, &[0.5], deep, 0.15, 60);
        s.check(error);
        s.play(967, &[1.0], deep, 0.15, 20);
        assert!(!s.removal.locked);
    }

    /// Single short sounds, after the way to the speakers has become longer or shorter: they are
    /// in just those blocks in which the call seems to be quiet, and aren't let through there.
    #[test]
    fn short_sounds_with_another_delay_stay_private() {
        for (lag, next) in [(967, 967 + BLOCK), (967 + BLOCK, 967), (967, 967 + 3 * BLOCK)] {
            for gap in [4, 8, 12] {
                let mut s = Scene::new();
                s.play(lag, &[0.5], speaking, 0.02, 40);
                assert!(s.removal.locked);
                let short = |t: f32, sample: f32| {
                    let block = (t * RATE as f32).round() as usize / BLOCK;
                    if block % gap == 0 { speaking(t, sample) } else { 0.0 }
                };
                // (The game is so quiet that what is left is the voice.)
                let left = s.play(next, &[0.5], short, 0.002, 100).1;
                assert!(left < 0.01, "{left} of the voice left with one sound in {gap} blocks, {lag} -> {next}");
            }
        }
    }

    #[test]
    fn late_volume_change_discards_the_block() {
        let mut s = Scene::new();
        s.play(0, &[0.5], speaking, 0.02, 25);
        assert!(s.removal.locked);
        let mut reference = vec![[0.0; 2]; BLOCK];
        let mut mix = reference.clone();
        for i in 0..BLOCK {
            reference[i] = [noise(&mut s.seed) * 0.4; 2];
            let gain = if i < BLOCK - 80 { 0.5 } else { 0.1 };
            mix[i] = reference[i].map(|v| v * gain);
            mix[i][1] *= 0.8;
        }
        s.removal.process(&reference, &mut mix);
        assert!(mix.iter().all(|f| *f == [0.0; 2]));
    }

    #[test]
    fn tone_and_speech_bursts() {
        for tone in [false, true] {
            let source = |t: f32, x: f32| {
                let phase = t * std::f32::consts::TAU;
                if tone {
                    0.32 * (phase * 440.0).sin()
                } else if (t * 5.0) as usize % 4 == 3 {
                    0.0
                } else {
                    0.15 * ((phase * 160.0).sin() + (phase * 320.0).sin() + x)
                }
            };
            let mut s = Scene::new();
            s.play(960, &[0.7], source, 0.025, 30);
            let error = s.play(960, &[0.7], source, 0.025, 60);
            s.check(error);
        }
    }

    #[test]
    fn silence_and_no_match() {
        let mut s = Scene::new();
        let quiet = |_: f32, _: f32| 0.0;
        assert_eq!(s.play(0, &[], quiet, 0.0, 20), (0.0, 0.0));
        assert_eq!(s.play(0, &[], quiet, 0.1, 20), (0.0, 0.0));
        let unmatched = s.play(0, &[], speaking, 0.1, 25);
        assert!(!s.removal.locked);
        assert!((unmatched.0 - 1.0).abs() < 1e-6);
        s.play(0, &[0.5], speaking, 0.04, 25);
        assert!(s.removal.locked);
        s.play(0, &[0.5], quiet, 0.04, 12);
        assert_eq!(s.play(0, &[0.5], quiet, 0.04, 25), (0.0, 0.0));
        let error = s.play(0, &[0.5], speaking, 0.04, 20);
        s.check(error);
    }
}
