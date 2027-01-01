// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// files `crates/discord-voice/src/screen.rs` and `crates/client-core/src/screen.rs`
// (`Settings`).
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: screen capture on Windows only (macOS/Linux capture removed; other
// platforms report that sharing is unsupported); cameras on Windows and, experimentally,
// macOS; RustCord's quality presets and Discord-like bitrates; a
// downscaled (1280 wide), demand-driven preview instead of a full-size one; raw frame
// buffers recycled between capture and encoder; 5 s keyframe interval; statistics.
// Pacing, keyframe handling, bitrate adaptation and the encoder fallback follow Serein.
//! Explicitly selected, memory-only screen capture and H.264 encoding for Go Live.
use crate::{
    stats::{Counters, Engine},
    video_receive::{Publisher, VideoSink},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

#[cfg(target_os = "windows")]
#[path = "screen/camera_windows.rs"]
pub(crate) mod camera;
#[cfg(target_os = "macos")]
#[path = "screen/camera_macos.rs"]
pub(crate) mod camera;
#[cfg(target_os = "windows")]
#[path = "screen/camera_dshow_windows.rs"]
mod camera_dshow;
#[cfg(target_os = "windows")]
#[path = "screen/capture_windows.rs"]
mod capture;
#[cfg(target_os = "windows")]
pub use capture::{note_what_started_this, runs_above, tell_successor};
#[cfg(any(windows, test))]
#[path = "screen/whole_output_windows.rs"]
pub(crate) mod whole_output_windows;
#[cfg(any(test, target_os = "windows", target_os = "macos"))]
#[path = "screen/convert.rs"]
mod convert;
#[cfg(any(test, target_os = "windows"))]
#[path = "screen/follow_key.rs"]
mod follow_key;
#[cfg(any(test, target_os = "windows", target_os = "macos"))]
#[path = "screen/rows.rs"]
mod rows;
#[cfg(any(test, target_os = "windows", target_os = "macos"))]
#[path = "screen/device_audio.rs"]
mod device_audio;
#[cfg(target_os = "windows")]
#[path = "video_encode_windows.rs"]
pub(crate) mod hardware;
#[cfg(target_os = "windows")]
#[path = "nvenc_windows.rs"]
pub(crate) mod nvenc;

pub(crate) const MAX_RAW_BYTES: usize = 3840 * 2160 * 4;

/// Whether a share can be sent as AV1: NVIDIA's encoder takes it here (an RTX 40 or later),
/// with video hardware acceleration on. Blocks the first time (it opens the encoder once).
pub(crate) fn av1_encoding_available() -> bool {
    #[cfg(target_os = "windows")]
    return crate::settings::video_hardware_acceleration() && nvenc::av1_available();
    #[cfg(not(target_os = "windows"))]
    false
}
pub(crate) const MAX_ENCODED_BYTES: usize = 2 * 1024 * 1024;
/// Widest local preview handed to the application: sharp on a large tile, yet a quarter of
/// a 1440p frame's pixels.
pub(crate) const PREVIEW_WIDTH: usize = 1280;
/// Seconds between periodic keyframes. Viewers that lose a picture or join late ask for
/// one (PLI); the periodic ones only bound recovery if such a request gets lost. Each IDR
/// costs many predicted frames' worth of bits, and at a capped bitrate the frames around it
/// go soft, so they are a minute apart, as the earlier Discord Obsidian's streams were.
pub(crate) const KEYFRAME_SECONDS: u32 = 60;

/// How long the encoder is kept while nobody can be sent to (a key change takes a moment).
const ENCODER_IDLE: std::time::Duration = std::time::Duration::from_secs(10);

/// How far back the pictures a second are counted, for what the GPU encoder is given.
const DELIVERED_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);
/// The preview refreshes at most this often, and only while the application reads it.
const PREVIEW_INTERVAL: std::time::Duration = std::time::Duration::from_millis(66);
/// Longest system-audio chunk accepted from the OS: 100 ms of 48 kHz stereo.
pub(crate) const MAX_AUDIO_SAMPLES: usize = 4800 * 2;
pub(crate) const MAX_SHARE_WIDTH: u32 = 3840;
pub(crate) const MAX_SHARE_HEIGHT: u32 = 2160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceId {
    Display(u64),
    Window(u64),
    /// RustCord: a webcam (see `screen/camera_windows.rs` and `screen/camera_macos.rs`).
    Camera(u64),
}
impl SourceId {
    pub fn encode(self) -> String {
        match self {
            Self::Display(id) => format!("display:{id}"),
            Self::Window(id) => format!("window:{id}"),
            Self::Camera(id) => format!("camera:{id}"),
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        let (kind, id) = text.split_once(':')?;
        let id = id.parse().ok().filter(|id| *id != 0)?;
        match kind {
            "display" => Some(Self::Display(id)),
            "window" => Some(Self::Window(id)),
            "camera" => Some(Self::Camera(id)),
            _ => None,
        }
    }
}

/// A camera's id from the system's stable name for it (FNV-1a; never zero, which is "no
/// source").
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn camera_id(link: &str) -> u64 {
    link.bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
        .max(1)
}

/// One shareable monitor or window as the platform reports it.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) struct NativeSource {
    pub id: SourceId,
    pub name: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    pub source: SourceId,
    /// Encoded picture size; the source is scaled (letterboxed) into it.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub cursor: bool,
    /// Share system audio with the screen; call microphone settings are independent.
    pub audio: bool,
    /// The window is a game's: when the game replaces it, its new one is shared
    /// ([`crate::ScreenSource::game`]).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub follow: bool,
}
impl Settings {
    /// The encoded size for a source and a quality: at most `max_height` tall (0 keeps the
    /// source height), the source's aspect ratio, even dimensions, never above 4K.
    pub fn new(
        source: SourceId,
        (source_width, source_height): (u32, u32),
        quality: crate::StreamQuality,
        audio: bool,
    ) -> Result<Self, &'static str> {
        if source_width < 2 || source_height < 2 {
            return Err("Selected source dimensions are unavailable");
        }
        let (sw, sh) = (u64::from(source_width), u64::from(source_height));
        let mut height = if quality.max_height == 0 {
            sh
        } else {
            sh.min(u64::from(quality.max_height.max(2)))
        };
        let mut width = (sw * height + sh / 2) / sh;
        // Fit inside 3840x2160 (an ultrawide or 5K source at "source" quality).
        if width > u64::from(MAX_SHARE_WIDTH) {
            height = height * u64::from(MAX_SHARE_WIDTH) / width;
            width = u64::from(MAX_SHARE_WIDTH);
        }
        if height > u64::from(MAX_SHARE_HEIGHT) {
            width = width * u64::from(MAX_SHARE_HEIGHT) / height;
            height = u64::from(MAX_SHARE_HEIGHT);
        }
        let even = |value: u64| u32::try_from(value & !1).unwrap_or(0).max(2);
        let settings = Self {
            source,
            width: even(width),
            height: even(height),
            fps: stream_fps(quality.fps),
            cursor: true,
            audio,
            follow: false,
        };
        if !settings.valid() {
            return Err("Screen sharing is unavailable for these settings");
        }
        Ok(settings)
    }

    pub fn valid(self) -> bool {
        !matches!(
            self.source,
            SourceId::Display(0) | SourceId::Window(0) | SourceId::Camera(0)
        ) && self.width >= 2
            && self.height >= 2
            && self.width <= MAX_SHARE_WIDTH
            && self.height <= MAX_SHARE_HEIGHT
            && self.width.is_multiple_of(2)
            && self.height.is_multiple_of(2)
            && crate::STREAM_FPS.contains(&self.fps)
    }

    /// The most a stream sends, as Discord's client sets it (`setDesktopEncodingOptions`):
    /// 9 Mbit/s above 720p or above 30 fps, 3.5 Mbit/s otherwise.
    pub fn bit_rate(self) -> u32 {
        if self.height > 720 || self.fps > 30 { 9_000_000 } else { 3_500_000 }
    }
}

/// The rate a stream asked for `fps` runs at: the highest of
/// [`crate::STREAM_FPS`] that isn't more (15 for less than 15).
fn stream_fps(fps: u32) -> u32 {
    crate::STREAM_FPS.into_iter().rev().find(|rate| *rate <= fps).unwrap_or(15)
}

/// One captured picture: BGRA rows `stride` bytes apart, or on the graphics card, already at
/// the share's size and in the encoder's format (`data` is then empty).
pub(crate) struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: Vec<u8>,
    pub gpu: Option<GpuPicture>,
}

#[cfg(target_os = "windows")]
pub(crate) type GpuPicture = Arc<capture::gpu::Picture>;
/// Pictures stay on the graphics card on Windows only.
#[cfg(not(target_os = "windows"))]
pub(crate) type GpuPicture = std::convert::Infallible;

/// What the screen encoder gave for one picture.
struct Encoded {
    /// H.264 access unit or AV1 temporal unit; empty when the picture was dropped.
    data: Vec<u8>,
    keyframe: bool,
    /// AV1 (NVIDIA's encoder only) rather than H.264.
    av1: bool,
    /// A keyframe was asked for with this picture.
    forced: bool,
    /// When its picture was captured, for the stream's timestamp.
    captured: std::time::Instant,
}

/// One clock for every stream this run, so a stream whose capture is swapped (another
/// source or quality) keeps its timestamps going forward.
fn stream_clock() -> std::time::Instant {
    static CLOCK: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *CLOCK.get_or_init(std::time::Instant::now)
}

/// A picture's RTP timestamp (90 kHz) from when it was captured.
fn rtp_timestamp(captured: std::time::Instant) -> u32 {
    (captured.saturating_duration_since(stream_clock()).as_micros() * 90 / 1000) as u32
}

/// The bitrate to give the GPU encoder so a share sends `target`: it gives each picture
/// `bitrate / fps` whatever the pictures' times say, so a screen that delivers fewer pictures
/// than the share asks for (a 240 fps share of a 144 Hz screen, a game running slower) would
/// send that much less, and the rate control, which only grows while it's used, never climbs.
/// `delivered` is the pictures a second lately, counted as no fewer than a third of the
/// share's (in AV1 [`FEWEST_DELIVERED`], if that's less): a still screen's few pictures
/// don't get a second's bits each.
fn compensated_bitrate(target: u32, fps: u32, delivered: u32, av1: bool) -> u32 {
    let fewest = fps.div_ceil(3).clamp(1, if av1 { FEWEST_DELIVERED } else { u32::MAX });
    let delivered = delivered.clamp(fewest, fps.max(1));
    u32::try_from(u64::from(target) * u64::from(fps) / u64::from(delivered)).unwrap_or(u32::MAX)
}

/// A game in a 360 fps share may run at 60: in AV1 it still gets the whole target. Not fewer,
/// nor in H.264: the first pictures of a screen speeding up are made for the slower rate, and
/// would wait up to a third of a second to be sent (`nvenc_speeding_up` measures it).
const FEWEST_DELIVERED: u32 = 60;

/// The pictures a second lately, from when the pictures over the last `DELIVERED_WINDOW`
/// were encoded, oldest first: over the whole window, or over the last
/// [`RECENT_PICTURES`] if they came faster. A screen speeding up (a 60 fps video in Chrome
/// whose page redraws at 120 for a moment) is caught within those pictures, before each
/// picture's larger share, meant for the slower rate, sends far more than the share and the
/// pictures behind it are dropped; slowing down counts over the whole window.
fn delivered_rate(encoded_at: &std::collections::VecDeque<std::time::Instant>) -> f64 {
    let (Some(first), Some(last)) = (encoded_at.front(), encoded_at.back()) else { return 0.0 };
    let long = encoded_at.len() as f64 / last.duration_since(*first).as_secs_f64().max(1e-3);
    let Some(earlier) = encoded_at.len().checked_sub(RECENT_PICTURES).and_then(|at| encoded_at.get(at)) else {
        return long;
    };
    let recent = (RECENT_PICTURES - 1) as f64 / last.duration_since(*earlier).as_secs_f64().max(1e-3);
    long.max(recent)
}

/// A screen that stops changing is sent again as small additions to its last picture, which
/// come out sharper each time (`nvenc_still_text` measures it): small text is readable within
/// half a second. Without them viewers see no picture coming, ask for keyframes, and each one
/// starts over blurred. This many a second at first.
const REFINES_PER_SECOND: u32 = 10;
/// How many go out at that rate before only enough to show the stream is alive.
const REFINES: u32 = 20;

/// How long after the last picture a still screen is sent again, `refined` times already.
fn refine_wait(refined: u32) -> std::time::Duration {
    if refined < REFINES { std::time::Duration::from_secs(1) / REFINES_PER_SECOND } else { std::time::Duration::from_millis(500) }
}

/// The bitrate to give NVIDIA's encoder for a still screen's pictures: each may take its part
/// of a second in which only [`REFINES_PER_SECOND`] are sent.
pub(crate) fn refining_bitrate(target: u32, fps: u32) -> u32 {
    u32::try_from(u64::from(target) * u64::from(fps.max(REFINES_PER_SECOND)) / u64::from(REFINES_PER_SECOND)).unwrap_or(u32::MAX)
}

/// How many of the latest pictures [`delivered_rate`] looks at for a screen speeding up.
const RECENT_PICTURES: usize = 8;

pub(crate) struct EncodedFrame {
    pub data: Vec<u8>,
    pub timestamp: u32,
    /// When `timestamp` was, on this computer's clock.
    pub captured: std::time::Instant,
    pub keyframe: bool,
    /// AV1 rather than H.264.
    pub av1: bool,
}

#[derive(Debug)]
pub(crate) struct AudioChunk {
    pub samples: Vec<f32>,
    /// Capture generation; old buffers must not cross an encryption transition.
    pub epoch: u64,
}

/// The transport's side of one share.
pub(crate) struct Video {
    pub settings: Settings,
    pub frames: tokio::sync::mpsc::Receiver<EncodedFrame>,
    pub ready: Arc<AtomicBool>,
    pub keyframe: Arc<AtomicBool>,
    /// Transport feedback target in bits per second, bounded by the selected quality.
    pub bitrate: Arc<AtomicU32>,
    /// Discord's server picked AV1 for the share (offered only with NVIDIA's encoder).
    pub av1: Arc<AtomicBool>,
    /// Interleaved 48 kHz stereo system audio, present only when the share requested it.
    pub audio: Option<tokio::sync::mpsc::Receiver<AudioChunk>>,
    pub audio_epoch: Arc<AtomicU64>,
    /// Why capture ended, set before `frames` closes.
    pub failure: Arc<std::sync::OnceLock<&'static str>>,
    /// The share's statistics, also written by the capture/encode worker.
    pub stats: Arc<Counters>,
}

/// Monitors first, then windows.
pub(crate) fn sources() -> Result<Vec<NativeSource>, &'static str> {
    #[cfg(target_os = "windows")]
    return capture::sources();
    #[cfg(not(target_os = "windows"))]
    Err("Screen sharing is available on Windows only")
}

/// The other applications playing sound now, by name (Windows; elsewhere empty).
pub(crate) fn audio_apps() -> Vec<String> {
    #[cfg(target_os = "windows")]
    return capture::playing_apps();
    #[cfg(not(target_os = "windows"))]
    Vec::new()
}

/// One application's live playback for the MicSoundboard plugin (Windows). Dropping it stops
/// the capture.
pub(crate) struct AppAudioWorker {
    #[cfg(target_os = "windows")]
    _inner: capture::OneApp,
}

/// Start capturing only the application named `app` (as [`audio_apps`] lists it), streaming
/// 48 kHz stereo chunks to `send`. Windows; elsewhere an error.
pub(crate) fn start_app_audio(
    app: &str,
    send: tokio::sync::mpsc::Sender<AudioChunk>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
) -> Result<AppAudioWorker, &'static str> {
    #[cfg(target_os = "windows")]
    return capture::OneApp::start(app, send, stop, ready, epoch).map(|_inner| AppAudioWorker { _inner });
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, send, stop, ready, epoch);
        Err("Application audio capture is available on Windows only")
    }
}

/// One still of a source, at most `max_width` wide, as RGBA.
pub(crate) fn thumbnail(id: SourceId, max_width: usize) -> Option<(usize, usize, Vec<u8>)> {
    #[cfg(target_os = "windows")]
    {
        // A fresh thread gives WinRT its own apartment whatever the caller's thread uses.
        let frame = std::thread::Builder::new()
            .name("obsidian-thumbnail".into())
            .spawn(move || capture::thumbnail(id))
            .ok()?
            .join()
            .ok()??;
        let (width, height) = preview_size(frame.width as usize, frame.height as usize, max_width);
        let mut rgba = vec![0; width * height * 4];
        downscale_bgra(&frame, width, height, &mut rgba).ok()?;
        Some((width, height, rgba))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (id, max_width);
        None
    }
}

/// The size a source has when shared at `quality`: a screen's or window's own, and the
/// camera's picture closest to it (a camera has several).
pub(crate) fn share_size(id: SourceId, quality: crate::StreamQuality) -> Result<(u32, u32), &'static str> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    if let SourceId::Camera(camera) = id {
        let height = if quality.max_height == 0 { MAX_SHARE_HEIGHT } else { quality.max_height };
        // The last to use it (its still in the picker, the share this one replaces) may
        // need a moment to let go.
        let mut tries = 0;
        return loop {
            match camera::size(camera, (height * 16 / 9, height)) {
                Err(_) if tries < 5 => tries += 1,
                size => break size,
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        };
    }
    let _ = quality;
    source_size(id)
}

/// The source's current native size.
pub(crate) fn source_size(id: SourceId) -> Result<(u32, u32), &'static str> {
    #[cfg(target_os = "windows")]
    return capture::source_size(id);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = id;
        Err("Screen sharing is available on Windows only")
    }
}

/// The capture/encode worker of one share. Dropping it stops capture.
pub(crate) struct Worker {
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    followed: Arc<AtomicU64>,
}

impl Worker {
    /// Start capturing. Previews go to `preview` (whose wake tells the application), one
    /// each time `preview_wanted` is set, at most every 66 ms. `microphone` is the one a
    /// camera shared with audio brings (`None`: the system's default).
    pub fn start(
        settings: Settings,
        microphone: Option<String>,
        preview: VideoSink,
        preview_wanted: Arc<AtomicBool>,
    ) -> Result<(Self, Video), &'static str> {
        // macOS: cameras only (experimental), no screens.
        let supported = cfg!(target_os = "windows")
            || (cfg!(target_os = "macos") && matches!(settings.source, SourceId::Camera(_)));
        if !settings.valid() || !supported {
            return Err("Screen sharing is unavailable for these settings or this platform");
        }
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let audio_epoch = Arc::new(AtomicU64::new(0));
        let keyframe = Arc::new(AtomicBool::new(true));
        let bitrate = Arc::new(AtomicU32::new(settings.bit_rate()));
        let av1 = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(std::sync::OnceLock::new());
        let followed = Arc::new(AtomicU64::new(0));
        let stats = preview.stats.clone();
        stats.set_size(settings.width as usize, settings.height as usize);
        let (send, frames) = tokio::sync::mpsc::channel(send_queue_pictures(settings.fps));
        let (audio_send, audio) = if settings.audio {
            let (send, receive) = tokio::sync::mpsc::channel(4);
            (Some(send), Some(receive))
        } else {
            (None, None)
        };
        let shared = Shared {
            settings,
            stop: stop.clone(),
            ready: ready.clone(),
            keyframe: keyframe.clone(),
            bitrate: bitrate.clone(),
            av1: av1.clone(),
            audio_epoch: audio_epoch.clone(),
            microphone,
            preview,
            preview_wanted,
            followed: followed.clone(),
        };
        let worker_failure = failure.clone();
        std::thread::Builder::new()
            .name("obsidian-screen".into())
            .spawn(move || {
                // The MFT event poll naps a tenth of a millisecond, capture pacing about one.
                let _resolution = crate::timer::Resolution::acquire();
                // Ahead of a game that keeps every core busy (#43).
                let _priority = crate::timer::Realtime::capture("screen encoding");
                let result = encode_loop(&shared, &send, audio_send);
                shared.ready.store(false, Ordering::Release);
                if let Err(reason) = result {
                    let _ = worker_failure.set(reason);
                    // No picture will wake the application any more: this tells it to look.
                    (shared.preview.wake)();
                }
                // Closing the frame queue tells the transport capture ended.
                drop(send);
            })
            .map_err(|_| "Could not start screen capture worker")?;
        Ok((
            Self {
                stop,
                ready: ready.clone(),
                followed,
            },
            Video {
                settings,
                frames,
                ready,
                keyframe,
                bitrate,
                av1,
                audio,
                audio_epoch,
                failure,
                stats,
            },
        ))
    }

    /// The window the share goes on in, once its game has replaced the one that was picked
    /// (else 0).
    pub fn followed(&self) -> u64 {
        self.followed.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.ready.store(false, Ordering::Release);
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The worker thread's view of the share.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
struct Shared {
    settings: Settings,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    bitrate: Arc<AtomicU32>,
    av1: Arc<AtomicBool>,
    audio_epoch: Arc<AtomicU64>,
    /// The microphone a shared camera brings.
    microphone: Option<String>,
    preview: VideoSink,
    preview_wanted: Arc<AtomicBool>,
    /// The window a share of a game went on in (see [`Worker::followed`]).
    followed: Arc<AtomicU64>,
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn encode_loop(
    _shared: &Shared,
    _send: &tokio::sync::mpsc::Sender<EncodedFrame>,
    _audio: Option<tokio::sync::mpsc::Sender<AudioChunk>>,
) -> Result<(), &'static str> {
    Err("Screen sharing is available on Windows only")
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn encode_loop(
    shared: &Shared,
    send: &tokio::sync::mpsc::Sender<EncodedFrame>,
    audio: Option<tokio::sync::mpsc::Sender<AudioChunk>>,
) -> Result<(), &'static str> {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    let stats = shared.preview.stats.clone();
    let Shared {
        settings,
        stop,
        ready,
        keyframe,
        bitrate,
        av1,
        audio_epoch,
        microphone,
        preview,
        preview_wanted,
        followed,
    } = shared;
    let settings = *settings;
    if stop.load(Ordering::Acquire) || send.is_closed() {
        return Ok(());
    }
    stream_clock();
    let (raw_send, raw) = mpsc::sync_channel(1);
    let (recycle_send, recycle) = mpsc::sync_channel::<Vec<u8>>(2);
    let capture_stop = Arc::new(AtomicBool::new(false));
    let raw_pending = Arc::new(AtomicBool::new(false));
    // Kept alive for the loop: dropping it stops capture.
    let _capture: Box<dyn std::any::Any> = match settings.source {
        SourceId::Camera(id) => {
            let camera = camera::Camera::start(
                id,
                (settings.width, settings.height),
                camera::Outputs {
                    frames: raw_send,
                    recycle,
                    stop: capture_stop.clone(),
                    pending: raw_pending.clone(),
                    cancel: stop.clone(),
                },
            )?;
            // Best effort, like a screen's sound: without it the camera is shared silent.
            let sound = audio.and_then(|send| {
                device_audio::start(microphone.as_deref(), send, ready.clone(), audio_epoch.clone())
                    .inspect_err(|error| log::warn!("Go Live: sharing the camera without sound ({error})"))
                    .ok()
            });
            Box::new((camera, sound))
        }
        #[cfg(target_os = "windows")]
        _ => Box::new(capture::Capture::start(
            settings,
            capture::Outputs {
                frames: raw_send,
                recycle,
                audio,
                stop: capture_stop.clone(),
                ready: ready.clone(),
                audio_epoch: audio_epoch.clone(),
                pending: raw_pending.clone(),
                cancel: stop.clone(),
                followed: followed.clone(),
                stats: stats.clone(),
            },
        )?),
        #[cfg(not(target_os = "windows"))]
        _ => {
            let _ = (audio, audio_epoch, microphone, followed);
            return Err("Screen sharing is available on Windows only");
        }
    };
    let mut encoding: Option<ScreenEncoder> = None;
    // The newest picture hasn't been encoded yet (it came before its slot, or the transport
    // was behind): it goes out at the next slot even if no other picture follows, so a still
    // screen doesn't keep showing viewers the picture before its last change.
    let mut unsent = false;
    // When the newest picture was captured.
    let mut latest_at = Instant::now();
    // Since when the stream hasn't been secure (a viewer joining or leaving changes the
    // keys): the encoder is kept meanwhile, opening another takes half a second.
    let mut not_ready_since: Option<Instant> = None;
    // When the last pictures were encoded, over `DELIVERED_WINDOW`, and the bitrate the GPU
    // encoder was last given.
    let mut encoded_at: std::collections::VecDeque<Instant> = std::collections::VecDeque::new();
    let mut given = 0u32;
    // And the rate-control buffer, for NVIDIA's encoder called directly.
    let mut buffer_bits = 0u32;
    // When the unchanged picture is due to be sent again, and how often it has been.
    let (mut refine_at, mut refined) = (None::<Instant>, 0u32);
    // When the last picture encoded was captured.
    let mut last_captured = Instant::now();
    // A game minimized while the share starts draws nothing until it's back in front.
    let first_wait = if matches!(settings.source, SourceId::Window(_)) { 120 } else { 15 };
    let mut first_frame_deadline = Some(Instant::now() + Duration::from_secs(first_wait));
    let mut next_frame = Instant::now();
    let mut latest_frame: Option<RawFrame> = None;
    let mut publisher = Publisher::new(preview.clone());
    // Pictures encoded since `timed_since` and the time handing them to the encoder took
    // (converting each, then waiting for the one before), for a log line every ten seconds.
    let (mut timed, mut encode_time, mut encode_longest) = (0u32, Duration::ZERO, Duration::ZERO);
    let mut timed_since = Instant::now();
    let mut last_preview: Option<Instant> = None;
    // Pictures are encoded `interval` apart: the share's rate, whatever the bitrate.
    let interval = Duration::from_secs_f64(1.0 / f64::from(settings.fps));
    // Sends what the encoder gave for one picture.
    let deliver = |encoded: Encoded| {
        if encoded.forced && (encoded.data.is_empty() || !encoded.keyframe) {
            keyframe.store(true, Ordering::Release);
        }
        if encoded.data.is_empty() {
            preview.stats.dropped(1);
            return;
        }
        if !ready.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
            return;
        }
        let frame = EncodedFrame {
            data: encoded.data,
            timestamp: rtp_timestamp(encoded.captured),
            captured: encoded.captured,
            keyframe: encoded.keyframe,
            av1: encoded.av1,
        };
        if send.try_send(frame).is_err() {
            preview.stats.dropped(1);
            keyframe.store(true, Ordering::Release);
        }
    };

    while !stop.load(Ordering::Acquire) && !send.is_closed() {
        if capture_stop.load(Ordering::Acquire) {
            return Err(if matches!(settings.source, SourceId::Camera(_)) {
                "The camera stopped; it may have been unplugged"
            } else {
                "The selected screen or window stopped sharing"
            });
        }
        // With a picture still in the encoder, no longer than a frame: on a still screen no
        // next picture comes to push it out.
        let encoding_now = encoding.as_ref().is_some_and(ScreenEncoder::pending);
        let mut wait = if encoding_now { interval } else { Duration::from_millis(100) };
        if unsent {
            wait = wait.min(next_frame.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        }
        if let Some(at) = refine_at {
            wait = wait.min(at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        }
        let frame = match raw.recv_timeout(wait) {
            Ok(frame) => {
                raw_pending.store(false, Ordering::Release);
                Some(frame)
            }
            Err(_) if stop.load(Ordering::Acquire) || send.is_closed() => break,
            // The capture has just ended by itself: seen to above.
            Err(mpsc::RecvTimeoutError::Disconnected) if capture_stop.load(Ordering::Acquire) => {
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout)
                if first_frame_deadline.is_none_or(|deadline| Instant::now() < deadline) =>
            {
                None
            }
            // A game picked from RustCord is minimized until the switch back to it.
            #[cfg(target_os = "windows")]
            Err(mpsc::RecvTimeoutError::Timeout) if capture::source_minimized(settings.source) => {
                first_frame_deadline = Some(Instant::now() + Duration::from_secs(15));
                None
            }
            Err(_) => {
                return Err(
                    "No screen frames received; check the selected source and screen recording permission",
                );
            }
        };
        if stop.load(Ordering::Acquire) || send.is_closed() {
            break;
        }
        if frame.is_none()
            && let Some(encoder) = encoding.as_mut().filter(|encoder| encoder.pending())
            && let Some(encoded) = encoder.finish()?
        {
            deliver(encoded);
        }
        let now = Instant::now();
        if let Some(frame) = &frame {
            first_frame_deadline = None;
            latest_at = now;
            if last_preview.is_none_or(|at| now.duration_since(at) >= PREVIEW_INTERVAL)
                && preview_wanted.swap(false, Ordering::AcqRel)
            {
                last_preview = Some(now);
                let (width, height) =
                    preview_size(frame.width as usize, frame.height as usize, PREVIEW_WIDTH);
                let mut result = Ok(());
                publisher.publish(width, height, |out| {
                    result = scaled_preview(frame, width, height, out);
                })?;
                result?;
            }
        }
        let previous = latest_frame.take();
        let fresh = frame.is_some();
        let encode = retain_screen_frame(
            &mut latest_frame,
            previous,
            frame,
            ready.load(Ordering::Acquire),
            keyframe.load(Ordering::Acquire),
            &recycle_send,
        )?;
        // Local capture remains available while alone; only secure media is encoded or queued.
        if !ready.load(Ordering::Acquire) {
            // The picture still in the encoder was for before; the next one is a keyframe.
            if let Some(encoder) = encoding.as_mut().filter(|encoder| encoder.pending()) {
                let _ = encoder.finish()?;
            }
            // Kept through a key change, let go once nobody has watched for a while.
            let since = *not_ready_since.get_or_insert(now);
            if now.duration_since(since) >= ENCODER_IDLE {
                encoding = None;
            }
            keyframe.store(true, Ordering::Release);
            unsent = latest_frame.is_some();
            refine_at = None;
            continue;
        }
        not_ready_since = None;
        let refine = refine_at.is_some_and(|at| now >= at);
        if !encode && !((unsent || refine) && latest_frame.is_some()) {
            continue;
        }
        // Nothing new to show: the picture sent before, again.
        let still = !fresh && !unsent;
        let target = bitrate
            .load(Ordering::Acquire)
            .clamp(250_000, settings.bit_rate());
        // Pace on an accumulating schedule with a little tolerance: capture timing jitter must
        // not skip every other frame, and a stalled encoder resumes from now instead of bursting.
        if now + Duration::from_millis(2) < next_frame {
            unsent = true;
            continue;
        }
        next_frame = (next_frame + interval).max(now + interval / 2);
        // Drop before encoding while the transport is behind, so the encoder never references
        // a picture the receiver did not get.
        if send.capacity() == 0 {
            preview.stats.dropped(1);
            unsent = true;
            refine_at = None;
            continue;
        }
        unsent = false;
        // Discord's server picked another codec (a viewer who can't decode AV1 joined, or
        // left): the encoder opens again in it, the picture still in the old one dropped.
        let wants_av1 = av1.load(Ordering::Acquire);
        if encoding.as_ref().is_some_and(|encoder| encoder.av1_asked() != wants_av1) {
            if let Some(encoder) = encoding.as_mut().filter(|encoder| encoder.pending()) {
                let _ = encoder.finish()?;
            }
            log::info!("Go Live: Discord's server picked {} for the share", if wants_av1 { "AV1" } else { "H.264" });
            encoding = None;
        }
        if encoding.is_none() {
            encoding = Some(ScreenEncoder::new(settings, target, wants_av1, latest_frame.as_ref())?);
            given = target;
            buffer_bits = direct_buffer_bits(target);
        }
        let encoder = encoding.as_mut().expect("secure screen encoder");
        // What the GPU encoder is given makes up for pictures the screen doesn't deliver.
        while encoded_at.front().is_some_and(|at| now.duration_since(*at) > DELIVERED_WINDOW) {
            encoded_at.pop_front();
        }
        encoded_at.push_back(now);
        let span = now.duration_since(*encoded_at.front().expect("just pushed"));
        let wanted = if still && encoder.engine() == Engine::Nvenc {
            refining_bitrate(target, settings.fps)
        } else if matches!(encoder.engine(), Engine::MediaFoundationHardware | Engine::Nvenc) && span >= DELIVERED_WINDOW / 2 {
            // Over the last second, or the last quarter if it's faster: a still screen that
            // starts moving gets its per-picture share back within a quarter second.
            compensated_bitrate(target, settings.fps, delivered_rate(&encoded_at).round() as u32, encoder.av1_asked())
        } else {
            target
        };
        // Not for every small wobble: a tenth either way.
        if wanted.abs_diff(given) > given / 10 || (wanted == target && given != target) {
            given = wanted;
            buffer_bits = direct_buffer_bits(target);
        }
        if encoder.set_bitrate(given, buffer_bits)? {
            keyframe.store(true, Ordering::Release);
        }
        // Retain one current source snapshot, never encoded media, for a viewer's keyframe
        // request on an unchanged desktop.
        let force_keyframe = keyframe.swap(false, Ordering::AcqRel);
        refined = if still && !force_keyframe { refined.saturating_add(1) } else { 0 };
        refine_at = Some(now + refine_wait(refined));
        // A picture sent before and encoded again (a keyframe for a viewer) is stamped now.
        let captured = if latest_at > last_captured { latest_at } else { now };
        last_captured = captured;
        let encoding_started = Instant::now();
        let encoded = encoder.encode(
            latest_frame.as_ref().expect("latest screen frame"),
            force_keyframe,
            captured,
        )?;
        let took = encoding_started.elapsed();
        (timed, encode_time, encode_longest) = (timed + 1, encode_time + took, encode_longest.max(took));
        if timed_since.elapsed() >= Duration::from_secs(10) {
            log::info!(
                "Go Live: encoded {:.0} pictures a second; handing each to the encoder took {:.1} ms on average, {:.1} at most",
                f64::from(timed) / timed_since.elapsed().as_secs_f64(),
                encode_time.as_secs_f64() * 1000.0 / f64::from(timed),
                encode_longest.as_secs_f64() * 1000.0,
            );
            (timed, encode_time, encode_longest) = (0, Duration::ZERO, Duration::ZERO);
            timed_since = Instant::now();
        }
        preview.stats.set_engine(encoder.engine());
        if let Some(encoded) = encoded {
            deliver(encoded);
        }
    }
    capture_stop.store(true, Ordering::Release);
    Ok(())
}

/// Keep the newest captured picture (returning the replaced buffer to capture) and decide
/// whether to encode now: fresh pictures always, the retained one for a keyframe request.
fn retain_screen_frame(
    latest: &mut Option<RawFrame>,
    previous: Option<RawFrame>,
    frame: Option<RawFrame>,
    ready: bool,
    keyframe: bool,
    recycle: &std::sync::mpsc::SyncSender<Vec<u8>>,
) -> Result<bool, &'static str> {
    let fresh = frame.is_some();
    match frame {
        Some(frame) => {
            if let Err(error) = validate_frame(&frame) {
                *latest = previous;
                return Err(error);
            }
            if let Some(previous) = previous.filter(|previous| previous.gpu.is_none()) {
                let _ = recycle.try_send(previous.data);
            }
            *latest = Some(frame);
        }
        None => *latest = previous,
    }
    Ok(ready && latest.is_some() && (fresh || keyframe))
}

/// The GPU encoder a share runs on.
#[cfg(target_os = "windows")]
enum Gpu {
    /// NVIDIA's, called directly with Discord's settings.
    Nvenc(nvenc::Encoder),
    /// Any graphics card's, through Media Foundation.
    MediaFoundation(hardware::Encoder),
}

#[cfg(target_os = "windows")]
impl Gpu {
    fn submit(
        &mut self,
        length: usize,
        force_keyframe: bool,
        fill: impl FnOnce(&mut [u8]) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        match self {
            Self::Nvenc(encoder) => encoder.submit(length, force_keyframe, fill),
            Self::MediaFoundation(encoder) => encoder.submit(length, force_keyframe, fill),
        }
    }


    fn take(&mut self, wait: bool) -> Result<Option<hardware::Output>, &'static str> {
        match self {
            Self::Nvenc(encoder) => encoder.take(wait),
            Self::MediaFoundation(encoder) => encoder.take(wait),
        }
    }

    fn in_flight(&self) -> usize {
        match self {
            Self::Nvenc(encoder) => encoder.in_flight(),
            Self::MediaFoundation(encoder) => encoder.in_flight(),
        }
    }

    /// The bitrate, and the rate-control buffer where the encoder takes a new one (NVIDIA's
    /// called directly; Media Foundation keeps its opening size).
    fn set_rate(&mut self, bitrate: u32, buffer_bits: u32) -> Result<(), &'static str> {
        match self {
            Self::Nvenc(encoder) => encoder.set_rate(bitrate, buffer_bits),
            Self::MediaFoundation(encoder) => encoder.set_bitrate(bitrate),
        }
    }
}

/// Screen encoder preferring NVIDIA's encoder called directly, then the Media Foundation
/// hardware H.264 encoder, and falling back to OpenH264 when neither is available or the
/// GPU fails mid-stream.
#[cfg(target_os = "windows")]
struct ScreenEncoder {
    software: Option<openh264::encoder::Encoder>,
    /// Reused I420 picture for OpenH264.
    i420: Vec<u8>,
    hardware: Option<Gpu>,
    /// The GPU encoder refused the tuned setup (or failed with it), and runs the plain one.
    plain: bool,
    /// NVIDIA's encoder may be tried (it wasn't refused, and didn't fail during this share).
    direct: bool,
    /// Discord's server picked AV1: NVIDIA's encoder is opened in it.
    av1_asked: bool,
    settings: Settings,
    /// The graphics card's device the pictures come on, which NVIDIA's encoder is opened on
    /// to take them as they are.
    device: Option<Arc<capture::gpu::Device>>,
    bitrate: u32,
    /// The rate-control buffer given with `bitrate`.
    buffer_bits: u32,
    /// The previous picture was dropped after encoding: the next one must be a keyframe.
    restart: bool,
    /// A picture was dropped after encoding: pictures up to the next keyframe are too.
    skipping: bool,
    /// Whether a keyframe was asked for with each picture in the GPU encoder, oldest first,
    /// and when it was captured.
    forced: std::collections::VecDeque<(bool, std::time::Instant)>,
}

/// The GPU encoder's setup for a share, at a constant bitrate: tuned (quality by frame rate,
/// keyframes a minute apart) unless `plain` (the encoder's own quality, keyframes 5 s apart).
#[cfg(target_os = "windows")]
fn hardware_config(settings: Settings, bitrate: u32, plain: bool) -> hardware::Config {
    hardware::Config {
        width: settings.width,
        height: settings.height,
        fps: settings.fps,
        bit_rate: bitrate,
        max_bytes: MAX_ENCODED_BYTES,
        keyframe_interval: settings.fps * if plain { 5 } else { KEYFRAME_SECONDS },
        buffer_bits: rate_buffer_bits(settings),
        tuned: !plain,
    }
}

/// The GPU encoder's rate-control buffer: four frames at the quality's top bitrate, at most
/// an eighth of a second. What it sends then stays within about a tenth of its target in any
/// tenth of a second, and a scene change after a calm picture (a game's menu, then a round)
/// comes out a little softer for a few frames instead of as one frame of half a megabyte,
/// which the network loses. The encoder keeps its opening size as the bitrate moves, so it's
/// sized for the top: four frames there, a few more while the rate control is lower.
/// (`gpu_encoder_buffers` measures the alternatives on this PC's GPU.)
#[cfg(target_os = "windows")]
fn rate_buffer_bits(settings: Settings) -> u32 {
    let bits = u64::from(settings.bit_rate()) * 4 / u64::from(settings.fps.max(32));
    u32::try_from(bits).unwrap_or(u32::MAX)
}

/// The pictures the send queue holds: half a second's, at least eight. With NVIDIA's encoder
/// called directly a busy picture can take a quarter second's bits (`direct_buffer_bits`);
/// the pacer, sending at one and a half times the bitrate, catches up within half a second,
/// and the pictures behind it wait instead of being skipped (each skip is a stutter).
fn send_queue_pictures(fps: u32) -> usize {
    (fps as usize / 2).max(8)
}

#[cfg(target_os = "windows")]
/// NVIDIA's encoder's rate-control buffer for a share sending `target`: a quarter second, as
/// Discord's client sets it ("vbv buffer size: 2250000" at 9 Mbit/s), so a busy picture takes
/// the bits it needs. Called directly the encoder keeps to it (`nvenc_buffers` measures it),
/// and takes a new one with each bitrate. In the encoder's own terms too: given more than
/// `target` for a screen delivering fewer pictures than the share asks for, it gives each
/// picture that much more, and the same bits are still a quarter second of the screen's.
fn direct_buffer_bits(target: u32) -> u32 {
    target / 4
}

#[cfg(target_os = "windows")]
impl ScreenEncoder {
    /// For pictures like `frame`.
    fn new(settings: Settings, bitrate: u32, av1: bool, frame: Option<&RawFrame>) -> Result<Self, &'static str> {
        let device = frame.and_then(|frame| frame.gpu.as_ref()).map(|picture| picture.device.clone());
        Self::with(settings, bitrate, false, true, av1, device)
    }

    /// The codec Discord's server picked when this encoder opened.
    fn av1_asked(&self) -> bool {
        self.av1_asked
    }

    /// The encoder is NVIDIA's, encoding AV1.
    fn av1(&self) -> bool {
        matches!(&self.hardware, Some(Gpu::Nvenc(encoder)) if encoder.av1)
    }

    /// The GPU encoder: NVIDIA's called directly if `direct`, else (or if it's refused)
    /// through Media Foundation, tuned unless `plain`; a refusal of the tuned setup tries the
    /// plain one (what every GPU encoder takes) before OpenH264, which can't keep up with a
    /// fast 1080p share.
    fn with(
        settings: Settings,
        bitrate: u32,
        mut plain: bool,
        mut direct: bool,
        av1: bool,
        device: Option<Arc<capture::gpu::Device>>,
    ) -> Result<Self, &'static str> {
        let mut hardware = None;
        let buffer_bits = direct_buffer_bits(bitrate);
        if crate::settings::video_hardware_acceleration() && direct && !plain {
            let config = hardware::Config { buffer_bits, ..hardware_config(settings, bitrate, false) };
            if av1 {
                match nvenc::Encoder::new(config, true, device.as_ref()) {
                    Ok(encoder) => hardware = Some(Gpu::Nvenc(encoder)),
                    // Viewers expect AV1 now: H.264 from here on shows them nothing until
                    // the server picks it again.
                    Err(reason) => log::warn!("Go Live: NVIDIA's encoder refused AV1 ({reason}); sending H.264"),
                }
            }
            if hardware.is_none() {
                match nvenc::Encoder::new(config, false, device.as_ref()) {
                    Ok(encoder) => hardware = Some(Gpu::Nvenc(encoder)),
                    Err(reason) => {
                        log::info!("Go Live: not encoding on NVIDIA's encoder directly ({reason})");
                        direct = false;
                    }
                }
            }
        }
        if crate::settings::video_hardware_acceleration() && hardware.is_none() {
            loop {
                match hardware::Encoder::new(hardware_config(settings, bitrate, plain)) {
                    Ok(encoder) => {
                        hardware = Some(Gpu::MediaFoundation(encoder));
                        break;
                    }
                    Err(reason) => {
                        log::warn!(
                            "Go Live: the GPU's H.264 encoder refused the {} setup ({reason})",
                            if plain { "plain" } else { "tuned" }
                        );
                        if plain {
                            break;
                        }
                        plain = true;
                    }
                }
            }
        } else if hardware.is_none() {
            log::info!("Go Live: encoding on the CPU (video hardware acceleration is off)");
        }
        let software = if hardware.is_none() {
            Some(encoder(settings, bitrate)?)
        } else {
            None
        };
        Ok(Self {
            software,
            i420: Vec::new(),
            hardware,
            plain,
            direct,
            av1_asked: av1,
            settings,
            device,
            bitrate,
            buffer_bits,
            restart: false,
            skipping: false,
            forced: std::collections::VecDeque::with_capacity(2),
        })
    }

    /// A picture is still in the GPU encoder.
    fn pending(&self) -> bool {
        self.hardware.as_ref().is_some_and(|encoder| encoder.in_flight() > 0)
    }

    /// Waits for the picture still in the GPU encoder.
    fn finish(&mut self) -> Result<Option<Encoded>, &'static str> {
        match self.take(true) {
            Ok(encoded) => Ok(encoded),
            Err(hardware::LATE) => Ok(None),
            Err(reason) => {
                // The next picture restarts the stream on whatever encoder takes over.
                self.hardware_failed(reason)?;
                Ok(None)
            }
        }
    }

    /// The oldest picture's output from the GPU encoder, unless it's still encoding and
    /// `wait` isn't asked.
    fn take(&mut self, wait: bool) -> Result<Option<Encoded>, &'static str> {
        let av1 = self.av1();
        let Some(hardware) = self.hardware.as_mut() else { return Ok(None) };
        let output = hardware.take(wait)?;
        Ok(output.map(|output| {
            let (forced, captured) = self.forced.pop_front().unwrap_or((false, std::time::Instant::now()));
            match output {
                // The picture after a dropped one was already submitted, referencing it:
                // dropped too, up to the keyframe the drop asked for.
                hardware::Output::Picture(_, false) if self.skipping => {
                    Encoded { data: Vec::new(), keyframe: false, av1, forced, captured }
                }
                hardware::Output::Picture(data, keyframe) => {
                    self.skipping = false;
                    Encoded { data, keyframe, av1, forced, captured }
                }
                // One picture over the transport limit is dropped, not a broken encoder.
                // Later pictures would reference it, so the next one is a keyframe.
                hardware::Output::Oversized => {
                    self.restart = true;
                    self.skipping = true;
                    Encoded { data: Vec::new(), keyframe: false, av1, forced, captured }
                }
            }
        }))
    }

    /// The GPU encoder failed: NVIDIA's called directly gives way to Media Foundation's
    /// tuned setup, the tuned one to the plain setup, the plain one to OpenH264, and the next
    /// picture is a keyframe each time.
    fn hardware_failed(&mut self, reason: &'static str) -> Result<(), &'static str> {
        let direct = matches!(self.hardware, Some(Gpu::Nvenc(_)));
        log::warn!(
            "Go Live: the GPU's H.264 encoder failed with the {} setup ({reason})",
            if direct { "direct NVIDIA" } else if self.plain { "plain" } else { "tuned" }
        );
        self.hardware = None;
        let device = self.device.take();
        if direct {
            *self = Self::with(self.settings, self.bitrate, false, false, self.av1_asked, device)?;
        } else if self.plain {
            self.software = Some(encoder(self.settings, self.bitrate)?);
        } else {
            *self = Self::with(self.settings, self.bitrate, true, false, self.av1_asked, device)?;
        }
        self.forced.clear();
        self.restart = true;
        self.skipping = false;
        Ok(())
    }

    /// The bitrate, and for NVIDIA's encoder called directly its rate-control buffer; `true`
    /// when the encoder was opened again (the next picture is a keyframe).
    fn set_bitrate(&mut self, bitrate: u32, buffer_bits: u32) -> Result<bool, &'static str> {
        if (self.bitrate, self.buffer_bits) == (bitrate, buffer_bits) {
            return Ok(false);
        }
        if self
            .hardware
            .as_mut()
            .is_some_and(|encoder| encoder.set_rate(bitrate, buffer_bits).is_ok())
        {
            (self.bitrate, self.buffer_bits) = (bitrate, buffer_bits);
            return Ok(false);
        }
        if self.hardware.is_none() {
            // OpenH264 exposes no safe runtime bitrate setter, and a restart costs an IDR:
            // follow only large moves so gradual recovery cannot cause a keyframe per second.
            if !software_rate_change(self.bitrate, bitrate) {
                return Ok(false);
            }
            self.software = Some(encoder(self.settings, bitrate)?);
            self.bitrate = bitrate;
        } else {
            // Reopen native encoders that refuse a live rate change at the target rate.
            // Release scarce hardware sessions before requesting their replacement.
            self.hardware = None;
            let device = self.device.take();
            *self = Self::with(self.settings, bitrate, self.plain, self.direct, self.av1_asked, device)?;
        }
        Ok(true)
    }

    fn engine(&self) -> Engine {
        match self.hardware {
            Some(Gpu::Nvenc(_)) => Engine::Nvenc,
            Some(Gpu::MediaFoundation(_)) => Engine::MediaFoundationHardware,
            None => Engine::OpenH264,
        }
    }

    /// Opens NVIDIA's encoder again on the device `frame` came on, when that's another (the
    /// graphics driver was reset, or the share moved to a screen on another card).
    fn move_to(&mut self, frame: &RawFrame) -> Result<(), &'static str> {
        let Some(picture) = &frame.gpu else { return Ok(()) };
        if self.device.as_ref().is_some_and(|device| Arc::ptr_eq(device, &picture.device)) {
            return Ok(());
        }
        self.device = Some(picture.device.clone());
        if matches!(self.hardware, Some(Gpu::Nvenc(_))) {
            log::info!("Go Live: the share's pictures come on another device; opening the encoder on it");
            self.hardware = None;
            *self = Self::with(self.settings, self.bitrate, false, true, self.av1_asked, self.device.take())?;
            self.restart = true;
        }
        Ok(())
    }

    /// Encodes `frame`. On the GPU, a picture encodes while the next is prepared, so what
    /// comes back is the one before (None while it isn't done).
    fn encode(
        &mut self,
        frame: &RawFrame,
        force_keyframe: bool,
        captured: std::time::Instant,
    ) -> Result<Option<Encoded>, &'static str> {
        let (width, height) = (self.settings.width as usize, self.settings.height as usize);
        self.move_to(frame)?;
        let force_keyframe = force_keyframe || self.restart;
        // A busy graphics card left two pictures in the encoder: this one waits for room, or
        // is left out.
        let mut older = None;
        if self.hardware.as_ref().is_some_and(|encoder| encoder.in_flight() > 1) {
            match self.take(true) {
                Ok(encoded) => older = encoded,
                Err(hardware::LATE) => {
                    self.restart = force_keyframe;
                    return Ok(None);
                }
                Err(reason) => self.hardware_failed(reason)?,
            }
        }
        let force_keyframe = force_keyframe || self.restart;
        if let Some(hardware) = self.hardware.as_mut() {
            let submitted = match (&mut *hardware, &frame.gpu) {
                (Gpu::Nvenc(encoder), Some(picture)) if encoder.on(&picture.device) => {
                    encoder.submit_picture(picture, force_keyframe)
                }
                (hardware, _) => hardware.submit(width * height * 3 / 2, force_keyframe, |out| {
                    yuv420(frame, width, height, convert::Chroma::Interleaved, out)
                }),
            };
            let taken = submitted.and_then(|()| {
                self.restart = false;
                self.forced.push_back((force_keyframe, captured));
                // One picture stays in the encoder; any older one is waited for.
                if older.is_some() {
                    return Ok(older.take());
                }
                let wait = self.hardware.as_ref().is_some_and(|encoder| encoder.in_flight() > 1);
                match self.take(wait) {
                    // (It comes with a later picture.)
                    Err(hardware::LATE) => Ok(None),
                    taken => taken,
                }
            });
            match taken {
                Ok(encoded) => return Ok(encoded),
                // The encoder never saw this picture, so the next one follows the last it did.
                Err(hardware::LATE) => {
                    self.restart = force_keyframe;
                    return Ok(older);
                }
                Err(reason) => self.hardware_failed(reason)?,
            }
            if self.hardware.is_some() {
                return self.encode(frame, true, captured);
            }
        }
        let (data, keyframe) = encode_bgra(
            self.software.as_mut().expect("software screen encoder"),
            &mut self.i420,
            frame,
            (width, height),
            force_keyframe,
        )?;
        self.restart = false;
        Ok(Some(Encoded { data, keyframe, av1: false, forced: force_keyframe, captured }))
    }
}

/// macOS (cameras only, experimental): OpenH264, without a hardware encoder yet.
#[cfg(target_os = "macos")]
struct ScreenEncoder {
    software: openh264::encoder::Encoder,
    /// Reused I420 picture.
    i420: Vec<u8>,
    settings: Settings,
    bitrate: u32,
}

#[cfg(target_os = "macos")]
impl ScreenEncoder {
    fn new(settings: Settings, bitrate: u32, _av1: bool, _frame: Option<&RawFrame>) -> Result<Self, &'static str> {
        Ok(Self {
            software: encoder(settings, bitrate)?,
            i420: Vec::new(),
            settings,
            bitrate,
        })
    }

    /// As on Windows without a hardware encoder: a restart (and a keyframe) only for
    /// large moves.
    fn set_bitrate(&mut self, bitrate: u32) -> Result<bool, &'static str> {
        if !software_rate_change(self.bitrate, bitrate) {
            return Ok(false);
        }
        self.software = encoder(self.settings, bitrate)?;
        self.bitrate = bitrate;
        Ok(true)
    }

    fn engine(&self) -> Engine {
        Engine::OpenH264
    }

    /// H.264 only.
    fn av1_asked(&self) -> bool {
        false
    }

    fn encode(
        &mut self,
        frame: &RawFrame,
        force_keyframe: bool,
        captured: std::time::Instant,
    ) -> Result<Option<Encoded>, &'static str> {
        let size = (self.settings.width as usize, self.settings.height as usize);
        let (data, keyframe) =
            encode_bgra(&mut self.software, &mut self.i420, frame, size, force_keyframe)?;
        Ok(Some(Encoded { data, keyframe, av1: false, forced: force_keyframe, captured }))
    }

    fn pending(&self) -> bool {
        false
    }

    fn finish(&mut self) -> Result<Option<Encoded>, &'static str> {
        Ok(None)
    }
}

/// `frame` as the encoder's picture: scaled and converted, or read back from the graphics
/// card, where it already was.
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn yuv420(
    frame: &RawFrame,
    width: usize,
    height: usize,
    chroma: convert::Chroma,
    out: &mut [u8],
) -> Result<(), &'static str> {
    #[cfg(target_os = "windows")]
    if let Some(picture) = &frame.gpu {
        picture.read(out)?;
        if chroma == convert::Chroma::Planar {
            let planes = &mut out[width * height..];
            let pairs = planes.to_vec();
            let (u, v) = planes.split_at_mut(width * height / 4);
            for ((pair, u), v) in pairs.as_chunks::<2>().0.iter().zip(u).zip(v) {
                (*u, *v) = (pair[0], pair[1]);
            }
        }
        return Ok(());
    }
    convert::bgra_to_yuv420(frame, width, height, chroma, out)
}

/// Scale `frame` into a reused I420 picture of `width` x `height` and encode it with
/// OpenH264.
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn encode_bgra(
    encoder: &mut openh264::encoder::Encoder,
    i420: &mut Vec<u8>,
    frame: &RawFrame,
    (width, height): (usize, usize),
    force_keyframe: bool,
) -> Result<(Vec<u8>, bool), &'static str> {
    i420.resize(width * height * 3 / 2, 0);
    yuv420(frame, width, height, convert::Chroma::Planar, i420)?;
    let (y, chroma) = i420.split_at(width * height);
    let (u, v) = chroma.split_at(width * height / 4);
    encode_yuv(
        encoder,
        &openh264::formats::YUVSlices::new(
            (y, u, v),
            (width, height),
            (width, width / 2, width / 2),
        ),
        force_keyframe,
    )
}

/// Whether a software encoder should restart for a new transport target.
pub(crate) fn software_rate_change(current: u32, target: u32) -> bool {
    // Always honor congestion cuts of at least 15%; grow in 25% steps.
    u64::from(target) * 100 <= u64::from(current) * 85
        || u64::from(target) * 100 >= u64::from(current) * 125
}

#[cfg(test)]
pub(crate) fn i420_to_nv12(
    y: &[u8],
    u: &[u8],
    v: &[u8],
    output: &mut [u8],
) -> Result<(), &'static str> {
    if u.len() != v.len() || y.len() != u.len() * 4 || output.len() != y.len() + u.len() + v.len() {
        return Err("Invalid screen encoder color planes");
    }
    output[..y.len()].copy_from_slice(y);
    for (pair, (&u, &v)) in output[y.len()..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(u.iter().zip(v))
    {
        pair.copy_from_slice(&[u, v]);
    }
    Ok(())
}

pub(crate) fn encoder(
    settings: Settings,
    bitrate: u32,
) -> Result<openh264::encoder::Encoder, &'static str> {
    use openh264::{
        OpenH264API,
        encoder::{
            BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod,
            RateControlMode, UsageType,
        },
    };
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(
            bitrate.clamp(250_000, settings.bit_rate()),
        ))
        .max_frame_rate(FrameRate::from_hz(settings.fps as f32))
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Bitrate)
        .complexity(Complexity::Low)
        // RustCord: under a tight bitrate (Discord caps streams without Nitro near 4 Mbit/s)
        // OpenH264 kept the picture sharp by skipping frames, so 1080p60 fell to about 17 fps.
        // The frame rate asked for is kept; the picture is coarser instead.
        .skip_frames(false)
        .num_threads(encoder_threads())
        .intra_frame_period(IntraFramePeriod::from_num_frames(
            settings.fps * KEYFRAME_SECONDS,
        ));
    Encoder::with_api_config(OpenH264API::from_source(), config)
        .map_err(|_| "Screen video encoder is unavailable")
}

fn encoder_threads() -> u16 {
    std::thread::available_parallelism().map_or(2, |count| count.get().clamp(2, 8) as u16)
}

fn encode_yuv(
    encoder: &mut openh264::encoder::Encoder,
    yuv: &impl openh264::formats::YUVSource,
    force_keyframe: bool,
) -> Result<(Vec<u8>, bool), &'static str> {
    if force_keyframe {
        encoder.force_intra_frame();
    }
    let encoded = encoder
        .encode(yuv)
        .map_err(|_| "Screen video encoding failed")?;
    let is_keyframe = matches!(encoded.frame_type(), openh264::encoder::FrameType::IDR);
    let mut encoded_len = 0usize;
    for layer_index in 0..encoded.num_layers() {
        let layer = encoded
            .layer(layer_index)
            .ok_or("Screen video encoder returned an invalid layer")?;
        for nal_index in 0..layer.nal_count() {
            encoded_len = encoded_len
                .checked_add(
                    layer
                        .nal_unit(nal_index)
                        .ok_or("Screen video encoder returned an invalid NAL")?
                        .len(),
                )
                .filter(|length| *length <= MAX_ENCODED_BYTES)
                .ok_or("Encoded screen frame exceeds the sharing limit; choose a lower quality")?;
        }
    }
    let mut data = Vec::with_capacity(encoded_len);
    encoded.write_vec(&mut data);
    Ok((data, is_keyframe))
}

fn validate_frame(frame: &RawFrame) -> Result<(usize, usize), &'static str> {
    if frame.gpu.is_some() {
        return Ok((0, 0));
    }
    let row_bytes = (frame.width as usize)
        .checked_mul(4)
        .ok_or("Screen capture returned an unsupported frame size")?;
    let required = frame
        .stride
        .checked_mul(frame.height as usize)
        .ok_or("Screen capture returned an unsupported frame size")?;
    // A pixel budget, not 3840 wide by 2160 tall: a portrait or ultrawide screen fits it too.
    if frame.width == 0
        || frame.height == 0
        || frame.data.len() > MAX_RAW_BYTES
        || frame.stride < row_bytes
        || required > frame.data.len()
    {
        return Err("Screen capture returned an unsupported frame size");
    }

    Ok((row_bytes, required))
}

/// A preview size at most `max_width` wide with the source's aspect ratio.
pub(crate) fn preview_size(width: usize, height: usize, max_width: usize) -> (usize, usize) {
    let max_width = max_width.max(1);
    if width <= max_width {
        return (width.max(1), height.max(1));
    }
    (max_width, ((height * max_width + width / 2) / width).max(1))
}

/// `frame` scaled into the RGBA preview.
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn scaled_preview(
    frame: &RawFrame,
    width: usize,
    height: usize,
    out: &mut [u8],
) -> Result<(), &'static str> {
    #[cfg(target_os = "windows")]
    if let Some(picture) = &frame.gpu {
        let (source_width, source_height) = (frame.width as usize, frame.height as usize);
        let mut nv12 = vec![0; source_width * source_height * 3 / 2];
        picture.read(&mut nv12)?;
        return downscale_nv12(&nv12, (source_width, source_height), width, height, out);
    }
    downscale_bgra(frame, width, height, out)
}

/// Scale an NV12 picture into RGBA (opaque): the average of a 2x2 tap footprint's luma, as
/// [`downscale_bgra`] takes it, and the chroma at its corner.
#[cfg(target_os = "windows")]
fn downscale_nv12(
    nv12: &[u8],
    (source_width, source_height): (usize, usize),
    width: usize,
    height: usize,
    out: &mut [u8],
) -> Result<(), &'static str> {
    if width == 0
        || height == 0
        || out.len() != width * height * 4
        || nv12.len() != source_width * source_height * 3 / 2
    {
        return Err("Invalid screen preview size");
    }
    let (luma, chroma) = nv12.split_at(source_width * source_height);
    let (step_x, step_y) = (source_width / width / 2, source_height / height / 2);
    crate::video_rgba::for_each_band(out, width * 4, width * height, |first, rows| {
        for (index, line) in rows.chunks_exact_mut(width * 4).enumerate() {
            let y = (first + index) * source_height / height;
            let top = &luma[y * source_width..][..source_width];
            let bottom = &luma[(y + step_y).min(source_height - 1) * source_width..][..source_width];
            let uv = &chroma[y / 2 * source_width..][..source_width];
            for (x, pixel) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let left = x * source_width / width;
                let right = (left + step_x).min(source_width - 1);
                let sum = [top[left], top[right], bottom[left], bottom[right]].map(u16::from).iter().sum::<u16>();
                let [r, g, b] = crate::video_rgba::rgb(((sum + 2) / 4) as u8, uv[left & !1], uv[left | 1]);
                *pixel = [r, g, b, 255];
            }
        }
    });
    Ok(())
}

/// Scale a BGRA capture into RGBA (opaque), averaging a 2x2 tap footprint per pixel, in
/// parallel row bands (a 1280-wide preview of a 1440p capture is ~1M pixels).
pub(crate) fn downscale_bgra(
    frame: &RawFrame,
    width: usize,
    height: usize,
    out: &mut [u8],
) -> Result<(), &'static str> {
    validate_frame(frame)?;
    if width == 0 || height == 0 || out.len() != width * height * 4 {
        return Err("Invalid screen preview size");
    }
    let (source_width, source_height) = (frame.width as usize, frame.height as usize);
    // Half a destination pixel apart, so a 4:1 reduction still averages spread-out samples.
    let step_x = (source_width / width / 2).min(source_width - 1);
    let step_y = (source_height / height / 2).min(source_height - 1);
    crate::video_rgba::for_each_band(out, width * 4, width * height, |first, rows| {
        for (index, line) in rows.chunks_exact_mut(width * 4).enumerate() {
            let y = first + index;
            let top = (y * source_height / height).min(source_height - 1);
            let bottom = (top + step_y).min(source_height - 1);
            let (top, bottom) = (
                &frame.data[top * frame.stride..],
                &frame.data[bottom * frame.stride..],
            );
            for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
                let left = (x * source_width / width).min(source_width - 1);
                let right = (left + step_x).min(source_width - 1);
                let (left, right) = (left * 4, right * 4);
                for (channel, byte) in [2usize, 1, 0].into_iter().enumerate() {
                    let sum = u16::from(top[left + byte])
                        + u16::from(top[right + byte])
                        + u16::from(bottom[left + byte])
                        + u16::from(bottom[right + byte]);
                    pixel[channel] = ((sum + 2) / 4) as u8;
                }
                pixel[3] = 255;
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quality(max_height: u32, fps: u32) -> crate::StreamQuality {
        crate::StreamQuality { max_height, fps }
    }

    /// Watchers of a still screen get pictures often enough not to ask for keyframes (after a
    /// second in earlier versions), and its pictures share the stream's bitrate.
    #[test]
    fn a_still_screen_is_refined_then_kept_alive() {
        let first: std::time::Duration = (0..REFINES).map(refine_wait).sum();
        assert_eq!(first, std::time::Duration::from_secs(2));
        assert!((0..1000).all(|n| refine_wait(n) < std::time::Duration::from_secs(1)));
        assert_eq!(refining_bitrate(9_000_000, 120) / 120 * REFINES_PER_SECOND, 9_000_000);
        assert_eq!(refining_bitrate(9_000_000, 5), 9_000_000);
    }

    #[test]
    fn streams_run_up_to_360_fps() {
        let source = SourceId::Display(7);
        // 480p: small enough for 9 Mbit/s to keep 360 pictures a second sharp.
        for fps in crate::STREAM_FPS {
            let settings = Settings::new(source, (854, 480), quality(480, fps), false).unwrap();
            assert_eq!(settings.fps, fps);
            assert!(settings.valid());
        }
        assert_eq!(stream_fps(100), 60);
        assert_eq!(stream_fps(165), 144);
        assert_eq!(stream_fps(500), 360);
        assert_eq!(stream_fps(5), 15);
        let max = Settings::new(source, (2560, 1440), quality(1440, 360), false).unwrap();
        assert_eq!(max.bit_rate(), 9_000_000, "Discord's cap");
    }

    #[test]
    fn quality_presets_keep_aspect_ratio_even_sizes_and_discords_bitrates() {
        let source = SourceId::Display(7);
        let hd = Settings::new(source, (1920, 1080), quality(720, 30), false).unwrap();
        assert_eq!((hd.width, hd.height, hd.fps), (1280, 720, 30));
        assert_eq!(hd.bit_rate(), 3_500_000);
        let full = Settings::new(source, (2560, 1440), quality(1080, 60), true).unwrap();
        assert_eq!((full.width, full.height, full.fps), (1920, 1080, 60));
        assert_eq!(full.bit_rate(), 9_000_000);
        let qhd30 = Settings::new(source, (3840, 2160), quality(1440, 30), false).unwrap();
        assert_eq!((qhd30.width, qhd30.height, qhd30.bit_rate()), (2560, 1440, 9_000_000));
        // Discord's two ceilings: above 720p or 30 fps, and the rest.
        for (size, fps, expected) in [
            ((1280, 720), 60, 9_000_000),
            ((1280, 720), 15, 3_500_000),
            ((3840, 2160), 60, 9_000_000),
            ((640, 360), 30, 3_500_000),
        ] {
            let settings = Settings::new(source, size, quality(0, fps), false).unwrap();
            assert_eq!(settings.bit_rate(), expected, "{size:?}@{fps}");
        }
        let ultrawide = Settings::new(source, (3440, 1440), quality(720, 15), false).unwrap();
        assert_eq!(
            (ultrawide.width, ultrawide.height, ultrawide.fps),
            (1720, 720, 15)
        );
        // A small window is never upscaled; odd sizes become even.
        let window =
            Settings::new(SourceId::Window(9), (801, 601), quality(1080, 30), false).unwrap();
        assert_eq!((window.width, window.height), (800, 600));
        // "Source" keeps the native size, capped at 4K.
        let native = Settings::new(source, (5120, 2880), quality(0, 30), false).unwrap();
        assert_eq!((native.width, native.height), (3840, 2160));
        let super_wide = Settings::new(source, (7680, 2160), quality(0, 30), false).unwrap();
        assert_eq!((super_wide.width, super_wide.height), (3840, 1080));
        assert!(Settings::new(source, (1, 1), quality(720, 30), false).is_err());
        assert!(Settings::new(SourceId::Window(0), (1280, 720), quality(720, 30), false).is_err());
    }

    #[test]
    fn a_screen_slower_than_the_share_still_gets_the_bitrate() {
        // A 360 fps share of a 144 Hz screen: each picture gets 2.5 times the share.
        assert_eq!(compensated_bitrate(4_000_000, 360, 144, true), 10_000_000);
        // Delivering what it asks for, or more, changes nothing.
        assert_eq!(compensated_bitrate(4_000_000, 240, 240, true), 4_000_000);
        assert_eq!(compensated_bitrate(4_000_000, 240, 300, true), 4_000_000);
        // A game at 60 in a 360 fps share gets the whole target too.
        assert_eq!(compensated_bitrate(4_000_000, 360, 60, true), 24_000_000);
        // In H.264 no more than three times.
        assert_eq!(compensated_bitrate(4_000_000, 360, 60, false), 12_000_000);
        // A still screen delivering a few pictures counts as 60, or a third of a slower share's.
        assert_eq!(compensated_bitrate(4_000_000, 360, 2, true), 24_000_000);
        assert_eq!(compensated_bitrate(4_000_000, 240, 2, true), 16_000_000);
        assert_eq!(compensated_bitrate(4_000_000, 60, 2, true), 12_000_000);
        assert_eq!(compensated_bitrate(u32::MAX, 240, 80, true), u32::MAX);
    }

    /// The rate picked is the rate sent, at every size: the bitrate makes the pictures softer,
    /// never fewer.
    #[test]
    fn a_share_runs_at_the_rate_picked() {
        let source = SourceId::Display(7);
        for size in [(1280, 720), (1568, 1080), (1920, 1080), (2560, 1440), (3840, 2160)] {
            for fps in crate::STREAM_FPS {
                let settings = Settings::new(source, size, quality(0, fps), false).unwrap();
                assert_eq!((settings.width, settings.height, settings.fps), (size.0, size.1, fps));
            }
        }
    }

    #[test]
    fn a_screen_speeding_up_is_caught_within_a_few_pictures() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut encoded_at = std::collections::VecDeque::new();
        // A second of a 60 fps video, then its page redrawing at 120.
        let mut at = start;
        for _ in 0..60 {
            encoded_at.push_back(at);
            at += Duration::from_micros(16_667);
        }
        assert!((delivered_rate(&encoded_at) - 60.0).abs() < 2.0);
        for _ in 0..RECENT_PICTURES {
            at += Duration::from_micros(8_333);
            encoded_at.push_back(at);
        }
        assert!(delivered_rate(&encoded_at) > 115.0, "{}", delivered_rate(&encoded_at));
        // Slowing down again counts over the whole window: still above 60 a few pictures on.
        for _ in 0..RECENT_PICTURES {
            at += Duration::from_micros(16_667);
            encoded_at.push_back(at);
        }
        assert!(delivered_rate(&encoded_at) > 60.0);
        assert_eq!(delivered_rate(&std::collections::VecDeque::new()), 0.0);
    }

    #[test]
    fn the_send_queue_holds_half_a_second_of_pictures() {
        assert_eq!(send_queue_pictures(144), 72);
        assert_eq!(send_queue_pictures(360), 180);
        assert_eq!(send_queue_pictures(15), 8);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn nvidias_buffer_is_a_quarter_second_as_discords() {
        // Discord's client at 9 Mbit/s: "vbv buffer size: 2250000".
        assert_eq!(direct_buffer_bits(9_000_000), 2_250_000);
        assert_eq!(direct_buffer_bits(3_500_000), 875_000);
    }

    #[test]
    fn stream_timestamps_follow_capture_on_one_clock() {
        // The clock starts on first use: start it first, or `start` comes before it and
        // its timestamp is 0 whenever the runner is slow enough to tick in between.
        stream_clock();
        let start = std::time::Instant::now();
        let first = rtp_timestamp(start);
        let later = rtp_timestamp(start + std::time::Duration::from_millis(100));
        // 90 kHz, give or take the rounding of each.
        assert!(later.wrapping_sub(first).abs_diff(9000) <= 1);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_encoders_buffer_holds_four_frames_at_the_top_bitrate() {
        let source = SourceId::Display(7);
        // 540p, which 9 Mbit/s keeps sharp at 240 fps.
        let fast = Settings::new(source, (1920, 1080), quality(540, 240), false).unwrap();
        assert_eq!(fast.fps, 240);
        assert_eq!(rate_buffer_bits(fast), fast.bit_rate() / 60, "four frames at 240 fps");
        let slow = Settings::new(source, (1920, 1080), quality(720, 30), false).unwrap();
        assert_eq!(rate_buffer_bits(slow), slow.bit_rate() / 8, "an eighth of a second at 30 fps");
    }

    #[test]
    fn source_ids_round_trip_and_reject_garbage() {
        for id in [SourceId::Display(42), SourceId::Window(u64::MAX)] {
            assert_eq!(SourceId::parse(&id.encode()), Some(id));
        }
        for bad in ["", "display", "display:", "display:0", "window:x", "tab:3"] {
            assert_eq!(SourceId::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn idle_screen_keyframe_uses_latest_snapshot_only_when_ready() {
        let frame = |value| RawFrame {
            width: 2,
            height: 2,
            stride: 8,
            data: vec![value; 16],
            gpu: None,
        };
        let (recycle, returned) = std::sync::mpsc::sync_channel(2);
        let mut latest = None;
        let step = |latest: &mut Option<RawFrame>, frame, ready, keyframe| {
            let previous = latest.take();
            retain_screen_frame(latest, previous, frame, ready, keyframe, &recycle)
        };
        assert!(!step(&mut latest, None, true, true).unwrap());
        assert!(step(&mut latest, Some(frame(1)), true, false).unwrap());
        assert!(!step(&mut latest, None, true, false).unwrap());
        assert!(step(&mut latest, None, true, true).unwrap());
        // A security pause keeps tracking the source without encoding. Its newest snapshot
        // can be freshly encoded after readiness, even if no further capture event arrives.
        assert!(!step(&mut latest, Some(frame(2)), false, true).unwrap());
        assert_eq!(
            returned.try_recv().unwrap(),
            vec![1; 16],
            "replaced buffer reused"
        );
        assert!(!step(&mut latest, None, false, true).unwrap());
        assert!(step(&mut latest, None, true, true).unwrap());
        assert_eq!(latest.as_ref().unwrap().data, vec![2; 16]);
        let mut oversized = frame(3);
        oversized.width = 3841;
        assert!(step(&mut latest, Some(oversized), true, true).is_err());
        assert_eq!(latest.unwrap().data, vec![2; 16]);
    }

    #[test]
    fn a_portrait_or_ultrawide_screen_is_shared() {
        // A 3840x1100 display turned to portrait: taller than 4K, yet fewer pixels.
        let tall = RawFrame {
            width: 1100,
            height: 3840,
            stride: 1100 * 4,
            data: vec![0; 1100 * 3840 * 4],
            gpu: None,
        };
        assert!(validate_frame(&tall).is_ok());
        let wide = RawFrame {
            width: 5120,
            height: 1440,
            stride: 5120 * 4,
            data: vec![0; 5120 * 1440 * 4],
            gpu: None,
        };
        assert!(validate_frame(&wide).is_ok());
        // More pixels than 4K stays refused.
        let big = RawFrame {
            width: 5120,
            height: 2160,
            stride: 5120 * 4,
            data: vec![0; 5120 * 2160 * 4],
            gpu: None,
        };
        assert!(validate_frame(&big).is_err());
        let source = SourceId::Display(1);
        let portrait = Settings::new(source, (1100, 3840), quality(1080, 30), false).unwrap();
        assert_eq!((portrait.width, portrait.height), (308, 1080));
    }

    #[test]
    fn preview_is_bounded_and_converts_padded_bgra() {
        let frame = RawFrame {
            width: 1,
            height: 2,
            stride: 8,
            data: vec![1, 2, 3, 0, 9, 9, 9, 9, 4, 5, 6, 0, 9, 9, 9, 9],
            gpu: None,
        };
        let mut out = [0; 8];
        downscale_bgra(&frame, 1, 2, &mut out).unwrap();
        assert_eq!(out, [3, 2, 1, 255, 6, 5, 4, 255]);
        assert_eq!(preview_size(3840, 2160, 640), (640, 360));
        assert_eq!(preview_size(320, 200, 640), (320, 200));
        assert_eq!(preview_size(2560, 1440, PREVIEW_WIDTH), (1280, 720));
        // A 4:1 reduction averages its taps.
        let wide = RawFrame {
            width: 4,
            height: 1,
            stride: 16,
            data: vec![0, 0, 0, 0, 0, 0, 0, 0, 200, 200, 200, 0, 200, 200, 200, 0],
            gpu: None,
        };
        let mut out = [0; 4];
        downscale_bgra(&wide, 1, 1, &mut out).unwrap();
        assert_eq!(out, [100, 100, 100, 255]);
        assert!(
            downscale_bgra(
                &RawFrame {
                    width: 2,
                    height: 2,
                    stride: 4,
                    data: vec![0; 8],
                    gpu: None,
                },
                1,
                1,
                &mut out
            )
            .is_err()
        );
    }

    #[test]
    fn synthetic_frame_encodes_a_bounded_keyframe() {
        let settings =
            Settings::new(SourceId::Display(1), (1280, 720), quality(720, 30), false).unwrap();
        let frame = RawFrame {
            width: 64,
            height: 36,
            stride: 64 * 4 + 12,
            data: vec![255; (64 * 4 + 12) * 36],
            gpu: None,
        };
        let mut encoder = encoder(settings, settings.bit_rate()).unwrap();
        let (width, height) = (1280, 720);
        let mut i420 = vec![0; width * height * 3 / 2];
        convert::bgra_to_yuv420(&frame, width, height, convert::Chroma::Planar, &mut i420).unwrap();
        let (y, chroma) = i420.split_at(width * height);
        let (u, v) = chroma.split_at(width * height / 4);
        let (encoded, keyframe) = encode_yuv(
            &mut encoder,
            &openh264::formats::YUVSlices::new(
                (y, u, v),
                (width, height),
                (width, width / 2, width / 2),
            ),
            true,
        )
        .unwrap();
        assert!(keyframe);
        assert!(!encoded.is_empty() && encoded.len() <= MAX_ENCODED_BYTES);
        assert!(crate::video_codec::is_keyframe(&encoded));
        assert!(software_rate_change(4_000_000, 3_400_000));
        assert!(!software_rate_change(4_000_000, 3_500_000));
        assert!(software_rate_change(4_000_000, 5_000_000));
    }

    #[test]
    fn interleaves_i420_chroma_for_windows_nv12() {
        let mut nv12 = [0; 12];
        i420_to_nv12(&[1, 2, 3, 4, 5, 6, 7, 8], &[9, 10], &[11, 12], &mut nv12).unwrap();
        assert_eq!(nv12, [1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 10, 12]);
        assert!(i420_to_nv12(&[0; 4], &[0; 2], &[0; 2], &mut [0; 8]).is_err());
    }

    /// The real encoder path (Media Foundation where the GPU offers it, else OpenH264) on a
    /// synthetic picture: no capture, window or network.
    #[cfg(target_os = "windows")]
    #[test]
    fn screen_encoder_produces_bounded_h264_keyframes_on_request() {
        let settings =
            Settings::new(SourceId::Display(1), (1920, 1080), quality(720, 30), false).unwrap();
        let mut encoder = ScreenEncoder::new(settings, settings.bit_rate(), false, None).unwrap();
        eprintln!("GPU encoder: {}", encoder.engine().name());
        let mut data = vec![0u8; 1920 * 4 * 1080];
        for (index, pixel) in data.chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(&[(index % 251) as u8, (index / 1920 % 255) as u8, 90, 255]);
        }
        let frame = RawFrame {
            width: 1920,
            height: 1080,
            stride: 1920 * 4,
            data,
            gpu: None,
        };
        let mut keyframes = 0;
        let mut outputs = Vec::new();
        for index in 0..6 {
            outputs.extend(encoder.encode(&frame, index == 0 || index == 4, std::time::Instant::now()).unwrap());
        }
        // The GPU encoder still holds the last picture.
        while encoder.pending() {
            outputs.extend(encoder.finish().unwrap());
        }
        assert_eq!(outputs.len(), 6, "a picture went missing in the encoder");
        for Encoded { data: encoded, keyframe, .. } in outputs {
            if encoded.is_empty() {
                continue;
            }
            assert!(encoded.len() <= MAX_ENCODED_BYTES);
            assert_eq!(keyframe, crate::video_codec::is_keyframe(&encoded));
            if keyframe {
                keyframes += 1;
                assert!(crate::video_codec::has_parameter_sets(&encoded));
                // The SPS rewrite DAVE relies on accepts what this encoder produces, and the
                // viewer's decoder reads it at the stream size.
                let normalized = crate::video_sps::normalize(&encoded).unwrap();
                let mut decoder = openh264::decoder::Decoder::new().unwrap();
                let picture = decoder.decode(&normalized).unwrap().unwrap();
                use openh264::formats::YUVSource;
                assert_eq!(picture.dimensions(), (1280, 720));
            }
        }
        assert!(keyframes >= 1, "a requested keyframe never arrived");
        // A large bitrate change is applied (hardware live, software by restarting).
        encoder.set_bitrate(1_000_000, direct_buffer_bits(1_000_000)).unwrap();
        let encoded = encoder.encode(&frame, true, std::time::Instant::now()).unwrap();
        assert!(encoded.is_some_and(|encoded| !encoded.data.is_empty()) || encoder.hardware.is_some());
    }

    /// OpenH264 from a BGRA picture (the fallback on Windows, the only encoder on macOS):
    /// scaled into the stream's size, a keyframe on request, decodable by viewers.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn software_encoder_scales_bgra_into_the_stream_size() {
        let settings =
            Settings::new(SourceId::Camera(1), (1920, 1080), quality(720, 30), false).unwrap();
        let mut software = encoder(settings, settings.bit_rate()).unwrap();
        let frame = RawFrame {
            width: 1920,
            height: 1080,
            stride: 1920 * 4,
            data: (0..1920 * 1080 * 4)
                .map(|index| (index % 251) as u8)
                .collect(),
            gpu: None,
        };
        let size = (settings.width as usize, settings.height as usize);
        let (encoded, keyframe) =
            encode_bgra(&mut software, &mut Vec::new(), &frame, size, true).unwrap();
        assert!(keyframe && !encoded.is_empty());
        let normalized = crate::video_sps::normalize(&encoded).unwrap();
        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        let picture = decoder.decode(&normalized).unwrap().unwrap();
        use openh264::formats::YUVSource;
        assert_eq!(picture.dimensions(), (1280, 720));
    }

    /// Synthetic 1440p screen content: a scrolling page of glyph-like 1-px detail, a
    /// playing "video" tile and a moving window, so both intra and inter coding work hard.
    #[cfg(target_os = "windows")]
    fn draw_screen(data: &mut [u8], width: usize, height: usize, index: usize) {
        let hash = |mut value: u32| {
            value ^= value >> 16;
            value = value.wrapping_mul(0x7feb_352d);
            value ^= value >> 15;
            value = value.wrapping_mul(0x846c_a68b);
            value ^ (value >> 16)
        };
        let scroll = index * 3;
        let window = (200 + index * 9 % 900, 900 + index * 5 % 300);
        for (y, row) in data.chunks_exact_mut(width * 4).take(height).enumerate() {
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let mut bgr = [240u8, 240, 240];
                if (60..1700).contains(&x) && (60..1380).contains(&y) {
                    // Text: 8x16 cells, 7x12 glyphs, ~1/6 spaces, stable as it scrolls.
                    let doc = (y - 60 + scroll) as u32;
                    let (line, cell_y) = (doc / 16, doc % 16);
                    let (column, cell_x) = ((x - 60) as u32 / 8, (x - 60) as u32 % 8);
                    let glyph = hash(line * 4099 + column);
                    if cell_y < 12
                        && cell_x < 7
                        && glyph % 6 != 0
                        && hash(glyph ^ (cell_y * 8 + cell_x)) & 3 == 0
                    {
                        bgr = [30, 30, 30];
                    }
                } else if (1800..2440).contains(&x) && (120..480).contains(&y) {
                    // A video tile: smooth moving colour.
                    let t = index as u32 * 4;
                    bgr = [
                        ((x as u32 + t) % 256) as u8,
                        ((y as u32 * 2 + t) % 256) as u8,
                        (((x + y) as u32 + t * 2) % 256) as u8,
                    ];
                }
                if (window.0..window.0 + 600).contains(&x)
                    && (window.1..window.1 + 340).contains(&y)
                {
                    bgr = if y < window.1 + 30 {
                        [200, 120, 40]
                    } else {
                        [250, 250, 250]
                    };
                }
                *pixel = [bgr[0], bgr[1], bgr[2], 255];
            }
        }
    }

    /// Serein's (pre-change) scalar I420 downscale to 1920 wide, kept here as the baseline.
    #[cfg(target_os = "windows")]
    fn old_scale_i420(
        planes: &crate::video_rgba::Planes<'_>,
        (width, height): (usize, usize),
        out: &mut [u8],
    ) {
        let crate::video_rgba::Chroma::Planar {
            u,
            v,
            u_stride,
            v_stride,
        } = &planes.chroma
        else {
            panic!("OpenH264 pictures are I420");
        };
        let (source_width, source_height) = (planes.width, planes.height);
        let columns: Vec<usize> = (0..width)
            .map(|x| (x * source_width / width).min(source_width - 1))
            .collect();
        for (row, line) in out.chunks_exact_mut(width * 4).take(height).enumerate() {
            let sy = (row * source_height / height).min(source_height - 1);
            let sy2 = (sy + 1).min(source_height - 1);
            let (top, bottom) = (
                &planes.y[sy * planes.y_stride..],
                &planes.y[sy2 * planes.y_stride..],
            );
            let (u_row, v_row) = (&u[(sy / 2) * u_stride..], &v[(sy / 2) * v_stride..]);
            for (pixel, &sx) in line.chunks_exact_mut(4).zip(columns.iter()) {
                let sx2 = (sx + 1).min(source_width - 1);
                let luma = (u16::from(top[sx])
                    + u16::from(top[sx2])
                    + u16::from(bottom[sx])
                    + u16::from(bottom[sx2])
                    + 2)
                    / 4;
                let [r, g, b] = crate::video_rgba::rgb(luma as u8, u_row[sx / 2], v_row[sx / 2]);
                pixel.copy_from_slice(&[r, g, b, 255]);
            }
        }
    }

    /// Go Live 1440p60 benchmark (run by hand, in release):
    /// `cargo test -p voice --lib --release -- --ignored --nocapture go_live_1440p`
    /// Encodes synthetic screen content with the real share encoder, then decodes the
    /// stream with each decoder and converts it for display, reporting ms per frame.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn go_live_1440p_encode_decode_benchmark() {
        use crate::video_rgba::{Planes, to_rgba};
        use std::time::{Duration, Instant};
        const FRAMES: usize = 120;
        let (width, height) = (2560usize, 1440usize);
        let settings =
            Settings::new(SourceId::Display(1), (2560, 1440), quality(1440, 60), false).unwrap();
        let mut frame = RawFrame {
            width: 2560,
            height: 1440,
            stride: width * 4,
            data: vec![0; width * height * 4],
            gpu: None,
        };
        // Sender side: capture-format conversion, preview, encoding.
        let mut encoder = ScreenEncoder::new(settings, settings.bit_rate(), false, None).unwrap();
        eprintln!(
            "encoder: {} at {} kbit/s, {}x{}@{}",
            encoder.engine().name(),
            settings.bit_rate() / 1000,
            settings.width,
            settings.height,
            settings.fps
        );
        let mut stream = Vec::new();
        let (mut encode_time, mut nv12_time, mut preview_time) =
            (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        let mut nv12 = vec![0; width * height * 3 / 2];
        let (preview_width, preview_height) = preview_size(width, height, PREVIEW_WIDTH);
        let mut preview = vec![0; preview_width * preview_height * 4];
        for index in 0..FRAMES {
            draw_screen(&mut frame.data, width, height, index);
            let started = Instant::now();
            convert::bgra_to_yuv420(
                &frame,
                width,
                height,
                convert::Chroma::Interleaved,
                &mut nv12,
            )
            .unwrap();
            nv12_time += started.elapsed();
            let started = Instant::now();
            downscale_bgra(&frame, preview_width, preview_height, &mut preview).unwrap();
            preview_time += started.elapsed();
            let started = Instant::now();
            let encoded = encoder.encode(&frame, index == 0, std::time::Instant::now()).unwrap();
            encode_time += started.elapsed();
            stream.extend(encoded.filter(|e| !e.data.is_empty()).map(|e| (e.data, e.keyframe)));
        }
        while encoder.pending() {
            let encoded = encoder.finish().unwrap();
            stream.extend(encoded.filter(|e| !e.data.is_empty()).map(|e| (e.data, e.keyframe)));
        }
        let bytes: usize = stream.iter().map(|(data, _)| data.len()).sum();
        eprintln!(
            "sender: BGRA->NV12 {:.2} ms, 1280 preview {:.2} ms, encode (incl. NV12) {:.2} ms per frame; {} pictures, keyframe {} kB, average {:.1} Mbit/s at 60 fps",
            nv12_time.as_secs_f64() * 1000.0 / FRAMES as f64,
            preview_time.as_secs_f64() * 1000.0 / FRAMES as f64,
            encode_time.as_secs_f64() * 1000.0 / FRAMES as f64,
            stream.len(),
            stream[0].0.len() / 1000,
            bytes as f64 * 8.0 * 60.0 / stream.len() as f64 / 1e6
        );
        assert!(stream[0].1, "the first picture is a keyframe");

        type Deliver<'a> = dyn FnMut(&Planes<'_>) -> Result<(), &'static str> + 'a;
        type Decode<'a> = dyn FnMut(&[u8], bool, &mut Deliver<'_>) -> Result<(), &'static str> + 'a;
        /// Decode the whole stream; conversion runs inside the decoder's callback. Returns
        /// the last picture's full-size RGBA for a cross-decoder comparison.
        fn run(
            name: &str,
            stream: &[(Vec<u8>, bool)],
            old_conversion: bool,
            decode: &mut Decode<'_>,
        ) -> Vec<u8> {
            let mut columns = Vec::new();
            let mut out = Vec::new();
            let mut last = Vec::new();
            let mut totals = Vec::new();
            let mut conversions = Vec::new();
            for (index, (data, keyframe)) in stream.iter().enumerate() {
                let mut converting = Duration::ZERO;
                let started = Instant::now();
                decode(data, *keyframe, &mut |planes| {
                    let begun = Instant::now();
                    let size = if old_conversion {
                        (1920, 1080)
                    } else {
                        crate::video_receive::output_size(planes.width, planes.height)
                    };
                    out.resize(size.0 * size.1 * 4, 0);
                    if old_conversion {
                        old_scale_i420(planes, size, &mut out);
                    } else {
                        to_rgba(planes, size.0, size.1, &mut columns, &mut out)?;
                    }
                    converting += begun.elapsed();
                    if index + 1 == stream.len() {
                        last.resize(planes.width * planes.height * 4, 0);
                        to_rgba(planes, planes.width, planes.height, &mut columns, &mut last)?;
                    }
                    Ok(())
                })
                .unwrap();
                if index > 0 {
                    // The first (keyframe + setup) picture is reported apart.
                    totals.push(started.elapsed());
                    conversions.push(converting);
                } else {
                    eprintln!(
                        "  {name}: first picture {:.1} ms",
                        started.elapsed().as_secs_f64() * 1000.0
                    );
                }
            }
            let ms = |value: &Duration| value.as_secs_f64() * 1000.0;
            let mut sorted: Vec<f64> = totals.iter().map(ms).collect();
            sorted.sort_by(f64::total_cmp);
            let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
            let p95 = sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)];
            let convert = conversions.iter().map(ms).sum::<f64>() / conversions.len() as f64;
            eprintln!(
                "{name}: {mean:.2} ms per 1440p frame (p95 {p95:.2}) = decode {:.2} + convert {convert:.2}",
                mean - convert
            );
            last
        }
        fn openh264_decode(
            decoder: &mut openh264::decoder::Decoder,
            data: &[u8],
            deliver: &mut Deliver<'_>,
        ) -> Result<(), &'static str> {
            use openh264::formats::YUVSource;
            match decoder.decode(data).map_err(|_| "OpenH264 failed")? {
                Some(picture) => {
                    let (width, height) = picture.dimensions();
                    let (y_stride, u_stride, v_stride) = picture.strides();
                    deliver(&Planes {
                        width,
                        height,
                        y: picture.y(),
                        y_stride,
                        chroma: crate::video_rgba::Chroma::Planar {
                            u: picture.u(),
                            v: picture.v(),
                            u_stride,
                            v_stride,
                        },
                    })
                }
                None => Ok(()),
            }
        }

        let mut openh264 = openh264::decoder::Decoder::new().unwrap();
        let reference = run(
            "before: OpenH264 + scalar downscale to 1920x1080",
            &stream,
            true,
            &mut |data, _, deliver| openh264_decode(&mut openh264, data, deliver),
        );
        let mut openh264 = openh264::decoder::Decoder::new().unwrap();
        run(
            "fallback: OpenH264 + parallel 2560x1440 RGBA",
            &stream,
            false,
            &mut |data, _, deliver| openh264_decode(&mut openh264, data, deliver),
        );
        for hardware in [false, true] {
            let mut decoder = crate::video_decode_windows::Decoder::new(crate::video_codec::Codec::H264, hardware).unwrap();
            let name = if hardware {
                "after: Media Foundation DXVA + parallel 2560x1440 RGBA"
            } else {
                "after: Media Foundation software + parallel 2560x1440 RGBA"
            };
            let last = run(name, &stream, false, &mut |data, keyframe, deliver| {
                decoder.decode(data, keyframe, deliver)
            });
            eprintln!(
                "  (DXVA set up: {}, pictures from the GPU: {}, staging read-back: {})",
                decoder.accelerated(),
                decoder.hardware_output(),
                decoder.staged()
            );
            // H.264 decoding is exact: every decoder must reproduce OpenH264's picture.
            let differing = last.iter().zip(&reference).filter(|(a, b)| a != b).count();
            eprintln!("  last picture differs from OpenH264's in {differing} bytes");
            assert_eq!(last.len(), reference.len());
            assert!(differing * 1000 < last.len(), "{differing} bytes differ");
        }
    }

    /// Real shares of this PC's main screen while a white window moves in its corner, at
    /// nearly the rate asked for (on a screen that refreshes as fast), with nothing but the transport left out; what viewers decode shows the
    /// window. By hand, in release:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture share_keeps_its_frame_rate`
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn share_keeps_its_frame_rate() {
        for (height, fps) in [(1080, 144), (1080, 240), (1440, 240), (1080, 360)] {
            share_runs(height, fps, false);
        }
    }

    /// The same as AV1, on an RTX 40 or later.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn av1_share_keeps_its_frame_rate() {
        assert!(av1_encoding_available());
        for (height, fps) in [(1080, 144), (1080, 240), (1440, 240), (1080, 360)] {
            share_runs(height, fps, true);
        }
    }

    /// A camera shared from the picker's Devices, with the system's microphone as its sound.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "opens every connected camera and the microphone"]
    fn a_camera_is_shared_with_its_microphone() {
        use std::time::{Duration, Instant};
        for device in camera::devices().unwrap() {
            let (id, quality) = (SourceId::Camera(device.id), quality(1080, 60));
            let settings = Settings::new(id, share_size(id, quality).unwrap(), quality, true).unwrap();
            let preview = crate::video_receive::Output::new(|| {});
            let (_worker, mut video) = Worker::start(settings, None, preview, Arc::new(AtomicBool::new(false))).unwrap();
            video.ready.store(true, Ordering::Release);
            let mut audio = video.audio.take().unwrap();
            let (mut pictures, mut samples) = (0, 0);
            let until = Instant::now() + Duration::from_secs(4);
            while Instant::now() < until {
                while video.frames.try_recv().is_ok() {
                    pictures += 1;
                }
                while let Ok(chunk) = audio.try_recv() {
                    samples += chunk.samples.len() / 2;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            println!("{}: {}x{}, {pictures} pictures, {samples} samples a side, {:?}", device.name, settings.width, settings.height, video.failure.get());
            assert!(pictures > 20 && samples > 48_000);
        }
    }

    /// A window that never changes is still sent, refined at first, and only the first picture
    /// is a keyframe.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "needs a desktop session and a graphics card"]
    fn a_still_window_is_shared_without_new_keyframes() {
        use std::time::{Duration, Instant};
        // Another program's: one's own are never shared.
        const STILL: &str = "Add-Type -AssemblyName System.Windows.Forms
            $f = New-Object Windows.Forms.Form; $f.Text = 'Obsidian still test'; $f.ShowInTaskbar = $false
            $l = New-Object Windows.Forms.Label; $l.Dock = 'Fill'; $l.Text = 'Small text that stays as it is. ' * 40; $f.Controls.Add($l); $f.ShowDialog()";
        let mut program = std::process::Command::new("powershell").args(["-NoProfile", "-Command", STILL]).spawn().unwrap();
        let opened = Instant::now();
        let id = loop {
            if let Some(source) = sources().unwrap().into_iter().find(|source| source.name.contains("Obsidian still test")) {
                break source.id;
            }
            assert!(opened.elapsed() < Duration::from_secs(15), "the window opens");
            std::thread::sleep(Duration::from_millis(100));
        };
        std::thread::sleep(Duration::from_secs(1));
        let settings = Settings::new(id, source_size(id).unwrap(), quality(1080, 120), false).unwrap();
        let preview = crate::video_receive::Output::new(|| {});
        let (worker, mut video) = Worker::start(settings, None, preview, Arc::new(AtomicBool::new(false))).unwrap();
        video.ready.store(true, Ordering::Release);
        let started = Instant::now();
        let (mut at, mut keyframes) = (Vec::new(), 0);
        while started.elapsed() < Duration::from_secs(5) {
            while let Ok(frame) = video.frames.try_recv() {
                at.push(Instant::now());
                keyframes += u32::from(frame.keyframe);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let longest = at.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap();
        println!("{} pictures, {keyframes} keyframe(s), at most {longest:?} apart", at.len());
        drop(worker);
        let _ = program.kill();
        let _ = program.wait();
        assert_eq!((keyframes, video.failure.get()), (1, None));
        assert!(at.len() >= 15 && longest < Duration::from_millis(800));
    }

    #[cfg(target_os = "windows")]
    fn share_runs(height: u32, fps: u32, av1: bool) {
        use crate::video_codec::Codec;
        use std::time::{Duration, Instant};
        let id = sources()
            .unwrap()
            .into_iter()
            .map(|source| source.id)
            .find(|id| matches!(id, SourceId::Display(_)))
            .unwrap();
        let settings = Settings::new(id, source_size(id).unwrap(), quality(height, fps), false).unwrap();
        let preview = crate::video_receive::Output::new(|| {});
        let (worker, mut video) =
            Worker::start(settings, None, preview, Arc::new(AtomicBool::new(false))).unwrap();
        video.av1.store(av1, Ordering::Release);
        video.ready.store(true, Ordering::Release);
        let until = Instant::now() + Duration::from_secs(5);
        let (mut frames, mut bytes, mut keyframes) = (0u32, 0usize, 0u32);
        let mut first = None;
        let window = capture::tests::Swatch::new(6);
        let codec = if av1 { Codec::Av1 } else { Codec::H264 };
        let mut decoder = crate::video_decode_windows::Decoder::new(codec, true).unwrap();
        let (mut step, mut seen) = (0, 0);
        while Instant::now() < until {
            match video.frames.try_recv() {
                Ok(frame) => {
                    if frames < 60 {
                        assert_eq!(frame.av1, av1);
                        decoder
                            .decode(&frame.data, frame.keyframe, &mut |picture| {
                                // Where the window always is, as it moves.
                                let at = settings.height as usize * 5 / 100 * picture.y_stride + settings.width as usize * 7 / 100;
                                seen += u32::from(picture.y[at].abs_diff(235) <= 6);
                                Ok(())
                            })
                            .unwrap();
                    }
                    first.get_or_insert_with(Instant::now);
                    frames += 1;
                    bytes += frame.data.len();
                    keyframes += u32::from(frame.keyframe);
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    step += 1;
                    window.step(step);
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
        let seconds = first.map_or(1.0, |first| first.elapsed().as_secs_f64());
        eprintln!(
            "{codec:?} {}x{}@{}: {:.0} fps, {:.1} Mbit/s, {keyframes} keyframes, {} dropped, on {}",
            settings.width,
            settings.height,
            settings.fps,
            f64::from(frames) / seconds,
            bytes as f64 * 8.0 / seconds / 1e6,
            video.stats.snapshot().dropped,
            video.stats.engine().name(),
        );
        drop(worker);
        assert!(video.failure.get().is_none(), "{:?}", video.failure.get());
        assert!(f64::from(frames) / seconds > f64::from(fps) * 0.9);
        assert!(seen > 30, "the window shows in {seen} of the first 60 pictures");
    }

    /// Enumeration only (no capture): names are bounded and IDs round-trip.
    #[cfg(target_os = "windows")]
    #[test]
    fn source_enumeration_lists_parseable_ids() {
        let listed = sources().unwrap();
        for source in &listed {
            assert!(source.name.len() <= 256);
            assert_eq!(SourceId::parse(&source.id.encode()), Some(source.id));
        }
        let displays = listed
            .iter()
            .take_while(|source| matches!(source.id, SourceId::Display(_)))
            .count();
        assert!(
            listed[displays..]
                .iter()
                .all(|source| matches!(source.id, SourceId::Window(_))),
            "monitors come first"
        );
    }
}
