// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/video_encode_windows.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: screen sharing only (the camera's Baseline profile and I420 entry
// point removed); `Config` moved here from `video_encode.rs`; the keyframe interval comes
// from the caller; a half-second rate-control buffer bounds keyframe size; a picture over
// the transport limit is reported as `OVERSIZED` (dropped) instead of a failed encoder;
// every hardware encoder Windows lists is tried, the screen's graphics card's first; a
// picture is handed in (`submit`) and its output taken (`take`) separately, so the next
// picture is converted while the GPU encodes the last; a busy graphics card only delays a
// picture (`LATE`); an encoder that still has one inside is closed once that is out.
//! Bounded Media Foundation hardware H.264 encoder for Windows screen sharing.
// Media Foundation is a COM API: every call below goes through the `windows` crate's
// unsafe bindings. Each block states the invariant it relies on.
#![allow(unsafe_code)]

use std::{
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{CO_MTA_USAGE_COOKIE, CoDecrementMTAUsage, CoIncrementMTAUsage, CoTaskMemFree},
        System::Variant::VARIANT,
    },
    core::Interface,
};

const UNAVAILABLE: &str = "Windows hardware video encoding is unavailable";
const FAILED: &str = "Windows hardware video encoding failed";
const REFUSED_OUTPUT: &str = "the GPU encoder refused the stream's H.264 settings";
const REFUSED_INPUT: &str = "the GPU encoder refused the stream's picture format";
const NOT_STARTED: &str = "the GPU encoder didn't start";
/// One encoded picture exceeded `Config::max_bytes`; the encoder itself is fine.
pub(crate) const OVERSIZED: &str = "Encoded screen frame exceeds the sharing limit";

/// The graphics card is busy and the encoder hasn't answered yet; it is fine otherwise.
pub(crate) const LATE: &str = "The graphics card is too busy to encode a picture in time";

/// How long a picture may take before the next one is due.
pub(crate) const PATIENCE: Duration = Duration::from_millis(250);
/// How long an encoder that worked may stay silent before it counts as broken: a graphics card
/// can be busy for a while when a game loads or changes the display mode.
const SILENT_FOR: Duration = Duration::from_secs(3);
/// The same for one that hasn't encoded anything yet.
const FIRST_WITHIN: Duration = Duration::from_secs(1);
/// How long an encoder with a picture inside is waited for before it is left open for good.
pub(crate) const CLOSE_WITHIN: Duration = Duration::from_secs(20);
/// With so many waiting to be closed, or left open, no new one is opened: each keeps memory, and
/// one of the few encoders a graphics card runs at once.
const MOST_CLOSING: u32 = 3;

/// How many encoders are waiting to be closed, or were left open.
static CLOSING: AtomicU32 = AtomicU32::new(0);

/// Whether another encoder may be opened.
pub(crate) fn may_open() -> bool {
    CLOSING.load(Ordering::Relaxed) < MOST_CLOSING
}

/// Closes an encoder once the pictures inside are out (`finish` waits for them, and says
/// whether they came), on a thread of its own: NVIDIA's encoder works on them in the
/// background, and takes the whole application down with it when it gets done with nothing
/// there any more. One that never does stays open.
pub(crate) fn close_later<T: Send + 'static>(open: T, finish: impl FnOnce(&mut T) -> bool + Send + 'static) {
    CLOSING.fetch_add(1, Ordering::Relaxed);
    let mut open = ManuallyDrop::new(open);
    let closing = std::thread::Builder::new().name("obsidian-encoder-closing".into()).spawn(move || {
        if !finish(&mut open) {
            log::warn!("Go Live: the graphics card's encoder didn't finish its last picture");
            return;
        }
        // (And it is out of its own code again.)
        std::thread::sleep(Duration::from_millis(100));
        drop(ManuallyDrop::into_inner(open));
        CLOSING.fetch_sub(1, Ordering::Relaxed);
    });
    if closing.is_err() {
        log::warn!("Go Live: nothing is there to close the graphics card's encoder");
    }
}

/// How long an encoder has kept the share waiting.
#[derive(Default)]
pub(crate) struct Silence {
    since: Option<Instant>,
    /// Whether anything has come out of it yet.
    proven: bool,
}

impl Silence {
    /// What to make of nothing having come between `asked` and `now`: `LATE`, or `broken` once
    /// it has been too long.
    pub(crate) fn verdict(&mut self, asked: Instant, now: Instant, broken: &'static str) -> &'static str {
        let most = if self.proven { SILENT_FOR } else { FIRST_WITHIN };
        let since = *self.since.get_or_insert(asked);
        if now.duration_since(since) < most { LATE } else { broken }
    }

    /// It answered; `picture`: with an encoded one.
    pub(crate) fn over(&mut self, picture: bool) {
        self.since = None;
        self.proven |= picture;
    }
}

/// Media Foundation, and the multithreaded apartment of COM that it needs, for whichever thread
/// has this.
struct Runtime(CO_MTA_USAGE_COOKIE);

// SAFETY: Both are counted for the whole process, not for a thread.
unsafe impl Send for Runtime {}

impl Runtime {
    fn open() -> Result<Self, &'static str> {
        // SAFETY: `drop` gives back what is taken here.
        unsafe {
            let apartment = CoIncrementMTAUsage().map_err(|_| UNAVAILABLE)?;
            if MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_err() {
                let _ = CoDecrementMTAUsage(apartment);
                return Err(UNAVAILABLE);
            }
            Ok(Self(apartment))
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: Taken by `Runtime::open`, and given back once.
        unsafe {
            let _ = MFShutdown();
            let _ = CoDecrementMTAUsage(self.0);
        }
    }
}

/// One hardware encoder's output format.
#[derive(Clone, Copy)]
pub(crate) struct Config {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bit_rate: u32,
    /// Largest encoded access unit the transport accepts.
    pub max_bytes: usize,
    /// Pictures between periodic keyframes (GOP length).
    pub keyframe_interval: u32,
    /// The rate control's buffer, in bits. The encoder keeps the size it opened with when
    /// the bitrate changes later.
    pub buffer_bits: u32,
    /// Quality-for-speed by frame rate; without, the encoder's own quality, which every
    /// hardware encoder takes.
    pub tuned: bool,
}

/// A graphics card's encoder; dropping it closes it once the pictures inside are out.
pub(crate) struct Encoder(ManuallyDrop<Open>);

impl Deref for Encoder {
    type Target = Open;
    fn deref(&self) -> &Open {
        &self.0
    }
}

impl DerefMut for Encoder {
    fn deref_mut(&mut self) -> &mut Open {
        &mut self.0
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: Taken only here, and not used any more.
        let open = unsafe { ManuallyDrop::take(&mut self.0) };
        if open.in_flight > open.ready.len() {
            close_later(open, Open::finish);
        }
    }
}

/// An open encoder.
pub(crate) struct Open {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _activate: Activated,
    _runtime: Runtime,
    frame: i64,
    duration: i64,
    need_input: usize,
    /// Pictures handed in whose output hasn't been taken by `take` yet.
    in_flight: usize,
    /// Outputs the encoder gave, oldest first, for `take`.
    ready: std::collections::VecDeque<Output>,
    silence: Silence,
    provides_samples: bool,
    max_bytes: usize,
    max_buffer_bytes: usize,
}

// SAFETY: An asynchronous MFT may be called from every thread of the multithreaded apartment,
// and all that have one are in it. One at a time has it.
unsafe impl Send for Open {}

/// What the encoder made of one picture.
pub(crate) enum Output {
    /// An H.264 access unit, and whether it's a keyframe.
    Picture(Vec<u8>, bool),
    /// Over `Config::max_bytes`, dropped; the encoder itself is fine.
    Oversized,
}

struct Activated(IMFActivate);

impl Drop for Activated {
    fn drop(&mut self) {
        // SAFETY: The activation and its object stay on the Media Foundation worker.
        unsafe {
            let _ = self.0.ShutdownObject();
        }
    }
}

impl Encoder {
    /// The first of the GPU encoders Windows lists that takes `config`, those of the graphics
    /// card driving a screen first. A PC can list encoders that don't start: an AMD one left
    /// registered by a processor's switched-off graphics came first on an NVIDIA PC, and
    /// taking only the first sent every share to OpenH264.
    pub(crate) fn new(config: Config) -> Result<Self, &'static str> {
        if !may_open() {
            return Err(UNAVAILABLE);
        }
        let mut runtime = Some(Runtime::open()?);
        let mut refused = UNAVAILABLE;
        // SAFETY: each candidate is a COM object Media Foundation handed out; it is set up or
        // shut down (Activated's Drop) before the next is tried.
        for (activate, name) in unsafe { hardware_encoders()? } {
            let Some(held) = runtime.take() else { break };
            match unsafe { Open::open(Activated(activate), config, held) } {
                Ok(open) => {
                    log::info!("Go Live: encoding on {name}");
                    return Ok(Self(ManuallyDrop::new(open)));
                }
                Err((error, held)) => {
                    log::info!("Go Live: {name} refused the share ({error})");
                    refused = error;
                    runtime = Some(held);
                }
            }
        }
        Err(refused)
    }
}

impl Open {
    /// Sets one encoder up for `config`; a refusal hands the runtime back for the next.
    unsafe fn open(
        activate: Activated,
        config: Config,
        runtime: Runtime,
    ) -> Result<Self, (&'static str, Runtime)> {
        // SAFETY: as `new` says.
        match unsafe { Self::setup(&activate, config) } {
            Ok((transform, codec, events, provides_samples, max_buffer_bytes)) => Ok(Self {
                transform,
                events,
                codec,
                _activate: activate,
                _runtime: runtime,
                frame: 0,
                duration: 10_000_000 / i64::from(config.fps),
                max_bytes: config.max_bytes,
                max_buffer_bytes,
                need_input: 0,
                in_flight: 0,
                ready: std::collections::VecDeque::with_capacity(2),
                silence: Silence::default(),
                provides_samples,
            }),
            Err(error) => {
                drop(activate);
                Err((error, runtime))
            }
        }
    }

    #[allow(clippy::type_complexity)]
    unsafe fn setup(
        activate: &Activated,
        config: Config,
    ) -> Result<(IMFTransform, ICodecAPI, IMFMediaEventGenerator, bool, usize), &'static str> {
        // SAFETY: Media Foundation owns returned COM objects, used on this thread only.
        unsafe {
            let transform: IMFTransform = activate.0.ActivateObject().map_err(|_| NOT_STARTED)?;
            let attributes = transform.GetAttributes().map_err(|_| UNAVAILABLE)?;
            if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
                return Err(UNAVAILABLE);
            }
            attributes
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(|_| UNAVAILABLE)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            let codec: ICodecAPI = transform.cast().map_err(|_| UNAVAILABLE)?;
            let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            // Constant bitrate: a calm picture (a game's menu) gets the bits too and stays
            // sharp, and what's sent tracks the rate control's target, which only grows
            // while the encoder uses what it has.
            let _ = codec.SetValue(
                &CODECAPI_AVEncCommonRateControlMode,
                &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
            );
            let _ = codec.SetValue(
                &CODECAPI_AVEncCommonMeanBitRate,
                &VARIANT::from(config.bit_rate),
            );
            if config.tuned {
                // How hard the encoder works on a frame, as the old NVENC presets were chosen:
                // the best up to 60 fps, less as frames come faster so each is still done in
                // time.
                let quality: u32 = match config.fps {
                    0..=60 => 100,
                    61..=120 => 75,
                    121..=240 => 50,
                    _ => 33,
                };
                let _ = codec.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &VARIANT::from(quality));
            }
            let _ = codec.SetValue(
                &CODECAPI_AVEncCommonBufferSize,
                &VARIANT::from(config.buffer_bits.max(1)),
            );
            let _ = codec.SetValue(
                &CODECAPI_AVEncMPVDefaultBPictureCount,
                &VARIANT::from(0_u32),
            );
            let _ = codec.SetValue(
                &CODECAPI_AVEncMPVGOPSize,
                &VARIANT::from(config.keyframe_interval.max(1)),
            );

            let output = video_type(config, MFVideoFormat_H264)?;
            output
                .SetUINT32(&MF_MT_AVG_BITRATE, config.bit_rate)
                .map_err(|_| UNAVAILABLE)?;
            // Advisory: an encoder that rejects the attribute keeps its own default profile.
            let _ = output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32);
            transform
                .SetOutputType(0, &output, 0)
                .map_err(|_| REFUSED_OUTPUT)?;

            let input = video_type(config, MFVideoFormat_NV12)?;
            input
                .SetUINT32(&MF_MT_DEFAULT_STRIDE, config.width)
                .map_err(|_| UNAVAILABLE)?;
            transform
                .SetInputType(0, &input, 0)
                .map_err(|_| REFUSED_INPUT)?;

            let info = transform.GetOutputStreamInfo(0).map_err(|_| UNAVAILABLE)?;
            // cbSize is minimum output-buffer capacity, not the encoded sample length.
            // Permit a bounded raw-picture-sized allocation while keeping the transport's
            // compressed frame cap enforced by sample_bytes after ProcessOutput.
            let max_buffer_bytes = (config.width as usize)
                .checked_mul(config.height as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                .filter(|bytes| *bytes <= crate::screen::MAX_RAW_BYTES)
                .ok_or(UNAVAILABLE)?
                .max(config.max_bytes);
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
                    | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)
                != 0;
            if !provides_samples {
                output_buffer_size(&info, max_buffer_bytes)?;
            }
            let events = transform.cast().map_err(|_| UNAVAILABLE)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|_| NOT_STARTED)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|_| NOT_STARTED)?;
            Ok((transform, codec, events, provides_samples, max_buffer_bytes))
        }
    }

    pub(crate) fn set_bitrate(&mut self, bitrate: u32) -> Result<(), &'static str> {
        // SAFETY: Dynamic codec control stays on the encoder's owning worker.
        unsafe {
            self.codec
                .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate))
                .map_err(|_| FAILED)
        }
    }

    /// Hands in one `length`-byte NV12 picture that `fill` writes into the native buffer. Its
    /// output comes from `take`: the GPU encodes it while the next picture is prepared.
    pub(crate) fn submit(
        &mut self,
        length: usize,
        force_keyframe: bool,
        fill: impl FnOnce(&mut [u8]) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        // SAFETY: The allocation is exactly the validated NV12 size; Lock is balanced by Unlock.
        let sample = unsafe {
            let native_length = u32::try_from(length).map_err(|_| FAILED)?;
            let buffer = MFCreateMemoryBuffer(native_length).map_err(|_| FAILED)?;
            let mut data = std::ptr::null_mut();
            let mut capacity = 0;
            buffer
                .Lock(&mut data, Some(&mut capacity), None)
                .map_err(|_| FAILED)?;
            if data.is_null() || capacity < native_length {
                let _ = buffer.Unlock();
                return Err(FAILED);
            }
            // Filled (the conversion of the captured picture) while the GPU still encodes
            // the one before: the encoder asks for the next picture only once it's done.
            let destination = std::slice::from_raw_parts_mut(data, length);
            if fill(destination).is_err() {
                let _ = buffer.Unlock();
                return Err(FAILED);
            }
            buffer.Unlock().map_err(|_| FAILED)?;
            buffer.SetCurrentLength(native_length).map_err(|_| FAILED)?;
            let sample = MFCreateSample().map_err(|_| FAILED)?;
            sample.AddBuffer(&buffer).map_err(|_| FAILED)?;
            sample
                .SetSampleTime(self.frame * self.duration)
                .map_err(|_| FAILED)?;
            sample
                .SetSampleDuration(self.duration)
                .map_err(|_| FAILED)?;
            sample
        };
        self.pump(|encoder| encoder.need_input != 0, true)?;
        self.need_input -= 1;
        // SAFETY: Codec control and input stay on the owning worker; the keyframe command
        // goes just before the sample it's for.
        unsafe {
            if force_keyframe {
                self.codec
                    // Microsoft specifies ULONG (VT_UI4), not VARIANT_BOOL. A rejected
                    // command otherwise silently sends camera and screen share to software.
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &force_keyframe_value())
                    .map_err(|_| FAILED)?;
            }
            self.frame += 1;
            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|_| FAILED)?;
        }
        self.in_flight += 1;
        Ok(())
    }

    /// The oldest picture's output: None while it's still being encoded, unless `wait`.
    pub(crate) fn take(&mut self, wait: bool) -> Result<Option<Output>, &'static str> {
        if self.in_flight == 0 {
            return Ok(None);
        }
        self.pump(|encoder| !encoder.ready.is_empty(), wait)?;
        let output = self.ready.pop_front();
        if output.is_some() {
            self.in_flight -= 1;
        }
        Ok(output)
    }

    /// Pictures handed in whose output hasn't been taken yet.
    pub(crate) fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// Answers the encoder's events (an output is taken as soon as it's there) until `done`;
    /// without `wait`, only those already in. Kept waiting for longer than `PATIENCE`, it is
    /// `LATE`, and broken once that goes on.
    fn pump(&mut self, done: impl Fn(&Self) -> bool, wait: bool) -> Result<(), &'static str> {
        let asked = Instant::now();
        while !done(self) {
            // SAFETY: Event polling stays on the worker that owns this MFT.
            let event = unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) };
            match event {
                Ok(event) => unsafe {
                    if event.GetStatus().map_err(|_| FAILED)?.is_err() {
                        return Err(FAILED);
                    }
                    match event.GetType().map_err(|_| FAILED)? as i32 {
                        kind if kind == METransformNeedInput.0 => self.need_input += 1,
                        kind if kind == METransformHaveOutput.0 => {
                            let output = match self.take_output() {
                                Ok((data, keyframe)) => Output::Picture(data, keyframe),
                                Err(OVERSIZED) => Output::Oversized,
                                Err(error) => return Err(error),
                            };
                            self.ready.push_back(output);
                            self.silence.over(true);
                        }
                        kind if kind == MEError.0 => return Err(FAILED),
                        _ => {}
                    }
                },
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if !wait {
                        return Ok(());
                    }
                    let now = Instant::now();
                    if now.duration_since(asked) >= PATIENCE {
                        return Err(self.silence.verdict(asked, now, FAILED));
                    }
                    // A frame takes the GPU a couple of milliseconds: a short nap answers
                    // within a tenth of one, where a millisecond's added most of one a frame.
                    std::thread::sleep(Duration::from_micros(100));
                }
                Err(_) => return Err(FAILED),
            }
        }
        if wait {
            self.silence.over(false);
        }
        Ok(())
    }

    /// Waits for the pictures inside. False if they don't come out.
    fn finish(&mut self) -> bool {
        let asked = Instant::now();
        while self.ready.len() < self.in_flight {
            match self.pump(|open| open.ready.len() >= open.in_flight, false) {
                Ok(()) if self.ready.len() >= self.in_flight => return true,
                Ok(()) if asked.elapsed() < CLOSE_WITHIN => std::thread::sleep(Duration::from_millis(5)),
                Ok(()) | Err(_) => return false,
            }
        }
        true
    }

    fn take_output(&self) -> Result<(Vec<u8>, bool), &'static str> {
        // SAFETY: The output struct is fully initialized. RustCord takes ownership of either the
        // transform-provided sample or RustCord's cloned sample before releasing its native fields.
        unsafe {
            let own = if self.provides_samples {
                None
            } else {
                let info = self.transform.GetOutputStreamInfo(0).map_err(|_| FAILED)?;
                let size = output_buffer_size(&info, self.max_buffer_bytes)?;
                let buffer = MFCreateMemoryBuffer(size).map_err(|_| FAILED)?;
                let sample = MFCreateSample().map_err(|_| FAILED)?;
                sample.AddBuffer(&buffer).map_err(|_| FAILED)?;
                Some(sample)
            };
            let mut output = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(own.clone()),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            };
            let mut status = 0;
            let result =
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut output), &mut status);
            let sample = std::mem::ManuallyDrop::into_inner(output.pSample).or(own);
            drop(std::mem::ManuallyDrop::into_inner(output.pEvents));
            result.map_err(|_| FAILED)?;
            let sample = sample.ok_or(FAILED)?;
            let data = sample_bytes(&sample, self.max_bytes)?;
            crate::video::validate_source(&data).map_err(|_| FAILED)?;
            let keyframe = crate::video_codec::is_keyframe(&data);
            Ok((data, keyframe))
        }
    }
}

fn force_keyframe_value() -> VARIANT {
    VARIANT::from(1_u32)
}

fn output_buffer_size(info: &MFT_OUTPUT_STREAM_INFO, limit: usize) -> Result<u32, &'static str> {
    if info.cbSize == 0 || info.cbSize as usize > limit {
        return Err(FAILED);
    }
    Ok(info.cbSize)
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: Stop immediately; unsent video is disposable and flushing avoids blocking teardown.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

/// Every hardware H.264 encoder Windows lists, with its name: those whose vendor makes a
/// graphics card driving a screen first, in Windows' order otherwise.
unsafe fn hardware_encoders() -> Result<Vec<(IMFActivate, String)>, &'static str> {
    let screens = display_vendors();
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut entries = std::ptr::null_mut();
        let mut count = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut entries,
            &mut count,
        )
        .map_err(|_| UNAVAILABLE)?;
        if entries.is_null() {
            return Err(UNAVAILABLE);
        }
        let listed = std::slice::from_raw_parts_mut(entries, count as usize);
        let mut found: Vec<(IMFActivate, String)> = listed
            .iter_mut()
            .filter_map(Option::take)
            .map(|activate| {
                let name = attribute_text(&activate, &MFT_FRIENDLY_NAME_Attribute)
                    .unwrap_or_else(|| "the GPU's H.264 encoder".to_owned());
                (activate, name)
            })
            .collect();
        CoTaskMemFree(Some(entries.cast()));
        // A stable sort: Windows' order stays within each group.
        found.sort_by_key(|(activate, _)| {
            let vendor = attribute_text(activate, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute);
            !vendor.is_some_and(|vendor| screens.iter().any(|id| vendor_matches(&vendor, *id)))
        });
        if found.is_empty() { Err(UNAVAILABLE) } else { Ok(found) }
    }
}

/// An encoder's vendor attribute ("VEN_10DE") names the PCI vendor `id`.
fn vendor_matches(vendor: &str, id: u32) -> bool {
    vendor
        .trim()
        .to_ascii_uppercase()
        .strip_prefix("VEN_")
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        == Some(id)
}

/// The PCI vendors of the graphics cards with a screen attached.
fn display_vendors() -> Vec<u32> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let mut vendors = Vec::new();
    // SAFETY: DXGI calls on a factory this function holds; descriptions are plain values.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return vendors };
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            index += 1;
            if adapter.EnumOutputs(0).is_ok()
                && let Ok(desc) = adapter.GetDesc1()
            {
                vendors.push(desc.VendorId);
            }
        }
    }
    vendors
}

/// A string attribute of an encoder's listing.
fn attribute_text(activate: &IMFActivate, key: &windows::core::GUID) -> Option<String> {
    let mut text = [0u16; 128];
    let mut length = 0;
    // SAFETY: the buffer and its length are this function's; the call writes within them.
    unsafe { activate.GetString(key, &mut text, Some(&mut length)) }.ok()?;
    Some(String::from_utf16_lossy(text.get(..length as usize)?))
}

unsafe fn video_type(
    config: Config,
    subtype: windows::core::GUID,
) -> Result<IMFMediaType, &'static str> {
    unsafe {
        let media_type = MFCreateMediaType().map_err(|_| UNAVAILABLE)?;
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|_| UNAVAILABLE)?;
        media_type
            .SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|_| UNAVAILABLE)?;
        media_type
            .SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(config.width) << 32) | u64::from(config.height),
            )
            .map_err(|_| UNAVAILABLE)?;
        media_type
            .SetUINT64(&MF_MT_FRAME_RATE, u64::from(config.fps) << 32 | 1)
            .map_err(|_| UNAVAILABLE)?;
        media_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1_u64 << 32 | 1)
            .map_err(|_| UNAVAILABLE)?;
        media_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|_| UNAVAILABLE)?;
        Ok(media_type)
    }
}

fn sample_bytes(sample: &IMFSample, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
    // SAFETY: Length is bounded before allocation; Lock's pointer is borrowed until Unlock.
    unsafe {
        if sample.GetTotalLength().map_err(|_| FAILED)? as usize > max_bytes {
            return Err(OVERSIZED);
        }
        let buffer = sample.ConvertToContiguousBuffer().map_err(|_| FAILED)?;
        let mut data = std::ptr::null_mut();
        let mut capacity = 0;
        let mut length = 0;
        buffer
            .Lock(&mut data, Some(&mut capacity), Some(&mut length))
            .map_err(|_| FAILED)?;
        let result = if data.is_null() || length > capacity || length as usize > max_bytes {
            Err(FAILED)
        } else {
            Ok(std::slice::from_raw_parts(data, length as usize).to_vec())
        };
        buffer.Unlock().map_err(|_| FAILED)?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_graphics_card_is_late_before_it_is_broken() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut silence = Silence::default();
        assert_eq!(silence.verdict(start, at(250), FAILED), LATE);
        assert_eq!(silence.verdict(at(750), at(1000), FAILED), FAILED, "it never worked");
        silence.over(true);
        assert_eq!(silence.verdict(at(1000), at(1250), FAILED), LATE, "counted afresh");
        assert_eq!(silence.verdict(at(3700), at(3950), FAILED), LATE);
        assert_eq!(silence.verdict(at(3800), at(4050), FAILED), FAILED);
    }

    /// Closing waits for the pictures inside, and not on the thread that drops the encoder.
    #[test]
    fn an_encoder_is_closed_once_its_pictures_are_out() {
        struct Busy(std::sync::mpsc::Sender<&'static str>);
        impl Drop for Busy {
            fn drop(&mut self) {
                let _ = self.0.send("closed");
            }
        }
        let (tell, told) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        close_later(Busy(tell), move |busy| {
            let out = finished.recv().is_ok();
            let _ = busy.0.send("out");
            out
        });
        assert!(told.try_recv().is_err());
        finish.send(()).unwrap();
        let wait = Duration::from_secs(10);
        assert_eq!((told.recv_timeout(wait), told.recv_timeout(wait)), (Ok("out"), Ok("closed")));
    }

    #[test]
    fn encoder_vendors_match_graphics_cards() {
        assert!(vendor_matches("VEN_10DE", 0x10de));
        assert!(vendor_matches("ven_1002", 0x1002));
        assert!(!vendor_matches("VEN_1002", 0x10de));
        assert!(!vendor_matches("", 0x10de));
    }

    /// The share's encoder opens on this PC's GPU, whichever encoders Windows lists first:
    /// `cargo test -p voice --lib -- --ignored --nocapture gpu_encoder_opens`.
    #[test]
    #[ignore = "needs a GPU with an H.264 encoder"]
    fn gpu_encoder_opens() {
        for (activate, name) in unsafe { hardware_encoders().unwrap() } {
            let vendor = attribute_text(&activate, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute);
            eprintln!("listed: {name} ({vendor:?})");
        }
        let config = Config {
            width: 1920,
            height: 1080,
            fps: 240,
            bit_rate: 17_500_000,
            max_bytes: crate::screen::MAX_ENCODED_BYTES,
            keyframe_interval: 240 * 60,
            buffer_bits: 17_500_000 * 4 / 240,
            tuned: true,
        };
        Encoder::new(config).unwrap();
    }


    /// Encoders closed with a picture still inside, NVIDIA's called directly and Windows':
    /// `cargo test -p voice --lib -- --ignored --nocapture encoders_close_with_a_picture_inside`.
    #[test]
    #[ignore = "needs a GPU with an H.264 encoder"]
    fn encoders_close_with_a_picture_inside() {
        let (width, height) = (2560u32, 1440u32);
        let config = Config {
            width,
            height,
            fps: 240,
            bit_rate: 17_500_000,
            max_bytes: crate::screen::MAX_ENCODED_BYTES,
            keyframe_interval: 240 * 60,
            buffer_bits: 17_500_000 / 4,
            tuned: true,
        };
        let length = (width * height * 3 / 2) as usize;
        let grey = |nv12: &mut [u8]| {
            nv12.fill(128);
            Ok(())
        };
        let mut late = 0;
        for round in 0..20 {
            while !may_open() {
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Ok(mut encoder) = crate::screen::nvenc::Encoder::new(config, false, None) {
                encoder.submit(length, true, grey).unwrap();
            } else if round == 0 {
                eprintln!("no NVIDIA encoder here");
            }
            late = late.max(CLOSING.load(Ordering::Relaxed));
            while !may_open() {
                std::thread::sleep(Duration::from_millis(5));
            }
            let mut encoder = Encoder::new(config).unwrap();
            encoder.submit(length, true, grey).unwrap();
            drop(encoder);
            late = late.max(CLOSING.load(Ordering::Relaxed));
        }
        eprintln!("up to {late} were closed later");
        let asked = Instant::now();
        while CLOSING.load(Ordering::Relaxed) > 0 {
            assert!(asked.elapsed() < CLOSE_WITHIN, "one was left open");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(late > 0, "none had a picture inside");
    }

    /// How fast the GPU encoder takes a share's frames:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture gpu_encoder_speed`.
    #[test]
    #[ignore = "needs a GPU with an H.264 encoder"]
    fn gpu_encoder_speed() {
        for (width, height) in [(1920u32, 1080u32), (2560, 1440)] {
            let config = Config {
                width,
                height,
                fps: 240,
                bit_rate: 17_500_000,
                max_bytes: crate::screen::MAX_ENCODED_BYTES,
                keyframe_interval: 240 * 60,
                buffer_bits: 17_500_000 * 4 / 240,
                tuned: true,
            };
            let mut encoder = Encoder::new(config).unwrap();
            let length = (width * height * 3 / 2) as usize;
            let frames = 480u32;
            let (mut bytes, mut pictures) = (0usize, 0u32);
            let started = Instant::now();
            let mut count = |output: Option<Output>| {
                if let Some(Output::Picture(data, _)) = output {
                    pictures += 1;
                    bytes += data.len();
                }
            };
            // As a share runs: one picture encodes while the next is prepared.
            for frame in 0..frames {
                encoder
                    .submit(length, frame == 0, |nv12| {
                        // A game-like picture: smooth shading that pans, with a sharp-edged
                        // box moving across it (filled a row at a time, as a conversion is).
                        let (luma, chroma) = nv12.split_at_mut((width * height) as usize);
                        for (y, row) in luma.chunks_exact_mut(width as usize).enumerate() {
                            let base = y as u32 / 6 + frame * 6 / 8;
                            for (x, value) in row.iter_mut().enumerate() {
                                *value = ((base + x as u32 / 8) % 200) as u8 + 16;
                            }
                            if y % 400 < 200 {
                                let left = (frame * 9 % width) as usize;
                                let right = (left + 200).min(width as usize);
                                row[left..right].fill(235);
                            }
                        }
                        chroma.fill(128);
                        Ok(())
                    })
                    .unwrap();
                let wait = encoder.in_flight() > 1;
                count(encoder.take(wait).unwrap());
            }
            while encoder.in_flight() > 0 {
                count(encoder.take(true).unwrap());
            }
            let each = started.elapsed() / frames;
            eprintln!(
                "{width}x{height}: {each:?} a frame ({:.0} fps), {pictures} pictures, {:.1} Mbit/s at 240 fps",
                1.0 / each.as_secs_f64(),
                bytes as f64 * 8.0 * 240.0 / f64::from(pictures.max(1)) / 1e6
            );
        }
    }

    /// What the GPU encoder sends with each rate-control buffer, on a picture that is calm for
    /// two seconds and then moves (a game's menu, then a round), at 9 Mbit/s:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture gpu_encoder_buffers`.
    /// Per buffer: the busiest second and 100 ms, the largest frame, and the longest a frame
    /// waits behind a pacer sending 1.5 times the bitrate.
    #[test]
    #[ignore = "needs a GPU with an H.264 encoder"]
    fn gpu_encoder_buffers() {
        let (width, height, bit_rate) = (1920u32, 1080u32, 9_000_000u32);
        for fps in [144u32, 240] {
            for (label, buffer_bits) in [
                ("four frames", bit_rate * 4 / fps),
                ("an eighth of a second", bit_rate / 8),
                ("a quarter second (Discord's)", bit_rate / 4),
            ] {
                let config = Config {
                    width,
                    height,
                    fps,
                    bit_rate,
                    max_bytes: crate::screen::MAX_ENCODED_BYTES,
                    keyframe_interval: fps * 60,
                    buffer_bits,
                    tuned: true,
                };
                let mut encoder = Encoder::new(config).unwrap();
                let length = (width * height * 3 / 2) as usize;
                let frames = fps * 6;
                let mut sizes = Vec::with_capacity(frames as usize);
                let mut count = |output: Option<Output>| {
                    if let Some(Output::Picture(data, _)) = output {
                        sizes.push(data.len());
                    }
                };
                for frame in 0..frames {
                    // Still for two seconds, then moving.
                    let moving = if frame < fps * 2 { 0 } else { frame };
                    encoder
                        .submit(length, frame == 0, |nv12| {
                            let (luma, chroma) = nv12.split_at_mut((width * height) as usize);
                            for (y, row) in luma.chunks_exact_mut(width as usize).enumerate() {
                                let base = y as u32 / 6 + moving * 6 / 8;
                                for (x, value) in row.iter_mut().enumerate() {
                                    // Shading with fine detail, so motion costs bits.
                                    let detail = ((x as u32 * 7 + y as u32 * 13 + moving * 5) % 23) as u8;
                                    *value = ((base + x as u32 / 8) % 180) as u8 + 16 + detail;
                                }
                                if y % 400 < 200 {
                                    let left = (moving * 9 % width) as usize;
                                    let right = (left + 200).min(width as usize);
                                    row[left..right].fill(235);
                                }
                            }
                            chroma.fill(128);
                            Ok(())
                        })
                        .unwrap();
                    let wait = encoder.in_flight() > 1;
                    count(encoder.take(wait).unwrap());
                }
                while encoder.in_flight() > 0 {
                    count(encoder.take(true).unwrap());
                }
                let bits: Vec<f64> = sizes.iter().map(|&size| size as f64 * 8.0).collect();
                let window = |n: usize| bits.windows(n.min(bits.len())).map(|w| w.iter().sum::<f64>()).fold(0.0, f64::max);
                let second = window(fps as usize) / 1e6;
                let tenth = window((fps / 10) as usize) * 10.0 / 1e6;
                let largest = sizes.iter().copied().max().unwrap_or(0);
                // Frames arrive every 1/fps; the pacer sends 1.5x the bitrate.
                let (mut backlog, mut longest) = (0.0f64, 0.0f64);
                let drained = f64::from(bit_rate) * 1.5 / f64::from(fps);
                for &frame in &bits {
                    backlog = (backlog + frame - drained).max(0.0);
                    longest = longest.max(backlog / (f64::from(bit_rate) * 1.5));
                }
                eprintln!(
                    "{fps} fps, {label}: busiest second {second:.1} Mbit/s, busiest 100 ms {tenth:.1} Mbit/s, largest frame {} KB, longest wait {:.0} ms",
                    largest / 1024,
                    longest * 1000.0,
                );
            }
        }
    }

    #[test]
    fn larger_native_buffer_does_not_relax_encoded_sample_limit() {
        let _runtime = Runtime::open().unwrap();
        let limit = 64 * 1024;
        // Synthetic memory only: no transform, GPU, capture device or transport.
        unsafe {
            let capacity = 640 * 480 * 3 / 2;
            assert!(capacity > limit);
            let buffer = MFCreateMemoryBuffer(capacity as u32).unwrap();
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None).unwrap();
            std::ptr::write_bytes(data, 0x2a, capacity);
            buffer.Unlock().unwrap();
            buffer.SetCurrentLength(limit as u32).unwrap();
            let sample = MFCreateSample().unwrap();
            sample.AddBuffer(&buffer).unwrap();
            let encoded = sample_bytes(&sample, limit).unwrap();
            assert_eq!(encoded.len(), limit);
            assert!(encoded.iter().all(|&byte| byte == 0x2a));
            buffer.SetCurrentLength(limit as u32 + 1).unwrap();
            assert!(sample_bytes(&sample, limit).is_err());
        }

        {
            let mut info = MFT_OUTPUT_STREAM_INFO {
                dwFlags: 0,
                cbSize: 1280 * 720 * 3 / 2,
                cbAlignment: 0,
            };
            assert!(info.cbSize as usize > 64 * 1024);
            assert_eq!(
                output_buffer_size(&info, 1280 * 720 * 4).unwrap(),
                info.cbSize
            );
            assert!(output_buffer_size(&info, 1024).is_err());
            info.cbSize = 0;
            assert!(output_buffer_size(&info, 1280 * 720 * 4).is_err());
            info.cbSize = u32::MAX;
            assert!(output_buffer_size(&info, 1280 * 720 * 4).is_err());
        }

        {
            let value = force_keyframe_value();
            assert_eq!(value.vt(), windows::Win32::System::Variant::VT_UI4);
            assert_eq!(u32::try_from(&value).unwrap(), 1);
        }
    }
}
