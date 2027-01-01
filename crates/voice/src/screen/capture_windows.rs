// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/screen/capture_windows.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: RustCord's source list (cloaked and desktop windows skipped), frame
// buffers recycled from the encoder, one-frame thumbnails, a failed system-audio loopback
// no longer ends the share, the pointer is drawn into frames instead of by Windows, and the
// capture itself is Discord Obsidian's own (graphics_windows.rs, duplication_windows.rs,
// gdi_windows.rs), on the graphics card up to the encoder (gpu_windows.rs).
//! Screen sharing on Windows: screens and windows through Windows Graphics Capture, with
//! Desktop Duplication and GDI behind it, as in Discord's client (ways.rs says when each).
use super::{AudioChunk, NativeSource, RawFrame, Settings, SourceId};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    mpsc::{Receiver, SyncSender},
};
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::HWND, Graphics::Gdi::HMONITOR};
use windows_capture::{graphics_capture_api::GraphicsCaptureApi, monitor::Monitor, window::Window};

#[path = "audio_windows.rs"]
mod audio;
#[path = "cursor_windows.rs"]
mod cursor;
#[path = "duplication_windows.rs"]
mod duplication;
#[path = "follow_windows.rs"]
mod follow;
#[path = "gdi_windows.rs"]
mod gdi;
#[path = "gpu_windows.rs"]
pub(crate) mod gpu;
#[path = "graphics_windows.rs"]
mod graphics;
#[path = "hdr_windows.rs"]
mod hdr;
#[path = "ways.rs"]
mod ways;

pub(crate) use audio::{playing as playing_apps, OneApp};
pub use audio::{note_what_started_this, runs_above, tell_successor};
use graphics::Source;
use ways::{Way, Ways};

const MAX_SOURCES: usize = 64;
const MAX_NAME_BYTES: usize = 256;
const MAX_SOURCE_WIDTH: u32 = 7680;
const MAX_SOURCE_HEIGHT: u32 = 4320;
const MAX_FRAME_WIDTH: u32 = 3840;
const MAX_FRAME_HEIGHT: u32 = 2160;
const MAX_RAW_BYTES: usize = MAX_FRAME_WIDTH as usize * MAX_FRAME_HEIGHT as usize * 4;

fn bounded_name(mut name: String) -> String {
    if name.len() > MAX_NAME_BYTES {
        let mut end = MAX_NAME_BYTES;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
        name.shrink_to_fit();
    }
    name
}

fn monitor_id(monitor: &Monitor) -> u64 {
    u64::try_from(monitor.as_raw_hmonitor() as usize).unwrap_or(0)
}

fn window_id(window: &Window) -> u64 {
    u64::try_from(window.as_raw_hwnd() as usize).unwrap_or(0)
}

/// Suspended Store apps and other cloaked windows are "visible" but never drawn.
#[allow(unsafe_code)]
fn cloaked(window: &Window) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut cloaked = 0u32;
    // SAFETY: DWM writes at most `size_of::<u32>()` bytes into the local it is given; an
    // invalid (already destroyed) window handle only returns an error.
    let result = unsafe {
        DwmGetWindowAttribute(
            HWND(window.as_raw_hwnd()),
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    result.is_ok() && cloaked != 0
}

/// The window's size, or for a minimized one the size it comes back at: a minimized window
/// measures 160x28, and a fullscreen game picked from RustCord is minimized by the switch
/// to RustCord, so a share sized from that would stay 160x28 once the game is back (#409).
fn window_size(window: &Window) -> Option<(u32, u32)> {
    if minimized(window) {
        return restored_size(window);
    }
    let (Ok(width), Ok(height)) = (window.width(), window.height()) else {
        return None;
    };
    u32::try_from(width).ok().zip(u32::try_from(height).ok())
}

#[allow(unsafe_code)]
fn minimized(window: &Window) -> bool {
    // SAFETY: a destroyed window's handle only makes the call return false.
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(HWND(window.as_raw_hwnd())) }
        .as_bool()
}

/// A minimized window's restored size: its normal placement, or the work area of its
/// monitor when it comes back maximized.
#[allow(unsafe_code)]
fn restored_size(window: &Window) -> Option<(u32, u32)> {
    use windows::Win32::{
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        },
        UI::WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED},
    };
    let hwnd = HWND(window.as_raw_hwnd());
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `placement` is a correctly sized WINDOWPLACEMENT; a stale handle only fails.
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let normal = dimensions(placement.rcNormalPosition);
    // SAFETY: the monitor query writes only to the sized local MONITORINFO.
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) }
        .as_bool()
    {
        return normal;
    }
    restored_dimensions(
        normal,
        placement.flags.contains(WPF_RESTORETOMAXIMIZED),
        dimensions(info.rcMonitor),
        dimensions(info.rcWork),
    )
}

fn restored_dimensions(
    normal: Option<(u32, u32)>,
    maximised: bool,
    monitor: Option<(u32, u32)>,
    work: Option<(u32, u32)>,
) -> Option<(u32, u32)> {
    // Placement has no exclusive-mode flag. Recognise the full monitor, including
    // the temporary extra row used to unfreeze capture, before estimating from work.
    if let (Some((w, h)), Some((width, height))) = (normal, monitor)
        && w == width && (h == height || h.checked_sub(1) == Some(height))
    {
        return monitor;
    }
    if maximised { work.or(normal) } else { normal }
}

fn dimensions(rect: windows::Win32::Foundation::RECT) -> Option<(u32, u32)> {
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    (width > 0 && height > 0).then_some((width as u32, height as u32))
}

/// Monitors first, then visible titled windows, as Windows enumerates them.
pub(crate) fn sources() -> Result<Vec<NativeSource>, &'static str> {
    let mut sources = Vec::with_capacity(16);
    for monitor in Monitor::enumerate().map_err(|_| "Displays could not be enumerated")? {
        let (Ok(width), Ok(height)) = (monitor.width(), monitor.height()) else {
            continue;
        };
        if width == 0 || height == 0 || width > MAX_SOURCE_WIDTH || height > MAX_SOURCE_HEIGHT {
            continue;
        }
        let name = monitor
            .name()
            .or_else(|_| monitor.device_string())
            .unwrap_or_else(|_| "Display".to_owned());
        sources.push(NativeSource {
            id: SourceId::Display(monitor_id(&monitor)),
            name: bounded_name(name),
        });
        if sources.len() == MAX_SOURCES {
            return Ok(sources);
        }
    }

    for window in Window::enumerate().map_err(|_| "Windows could not be enumerated")? {
        let Ok(title) = window.title() else {
            continue;
        };
        let Some((width, height)) = window_size(&window) else {
            continue;
        };
        if title.trim().is_empty()
            // The desktop itself (Explorer's shell window) is not an application window.
            || title == "Program Manager"
            || width == 0
            || height == 0
            || width > MAX_SOURCE_WIDTH
            || height > MAX_SOURCE_HEIGHT
            || cloaked(&window)
            || click_through(&window)
        {
            continue;
        }
        sources.push(NativeSource {
            id: SourceId::Window(window_id(&window)),
            name: bounded_name(title),
        });
        if sources.len() == MAX_SOURCES {
            break;
        }
    }
    Ok(sources)
}

/// Whether clicks go through the window to what's behind it: a layer some program draws over
/// the screen, not an application window.
#[allow(unsafe_code)]
fn click_through(window: &Window) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_LAYERED, WS_EX_TRANSPARENT};
    // SAFETY: reads the window's style; one that's gone gives 0.
    let style = unsafe { GetWindowLongPtrW(as_hwnd(window.as_raw_hwnd() as usize), GWL_EXSTYLE) } as u32;
    let both = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
    style & both == both
}

/// Why a window that keeps itself out of capture isn't shared.
const HIDDEN: &str = "This window hides itself from screen capture (some games' anti-cheat does), so viewers would only see what's behind it";

/// Whether the window asked Windows to keep it out of screen capture
/// (`SetWindowDisplayAffinity`), as VALORANT's does. Desktop Duplication then gives the screen
/// without it, showing the desktop behind, and Windows Graphics Capture gives no picture of it.
/// Only the window's own process can change that, and it can at any time: a game can be
/// captured for its first minutes and hidden from then on.
#[allow(unsafe_code)]
fn hidden_from_capture(hwnd: usize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowDisplayAffinity, WDA_NONE};
    let mut affinity = WDA_NONE.0;
    // SAFETY: writes one value into the local; a window that's gone fails the call.
    unsafe { GetWindowDisplayAffinity(as_hwnd(hwnd), &mut affinity) }.is_ok()
        && affinity != WDA_NONE.0
}

/// The current native size of a source, or why it cannot be shared.
pub(crate) fn source_size(id: SourceId) -> Result<(u32, u32), &'static str> {
    let size = match id {
        SourceId::Display(id) => {
            let monitor = find_monitor(id)?;
            monitor.width().ok().zip(monitor.height().ok())
        }
        SourceId::Window(id) => {
            if usize::try_from(id).is_ok_and(hidden_from_capture) {
                return Err(HIDDEN);
            }
            window_share_size(&find_window(id)?)
        }
        SourceId::Camera(_) => None,
    };
    size.filter(|&(width, height)| width > 0 && height > 0)
        .ok_or("Selected source dimensions are unavailable")
}

/// The size a window share is sent at: its screen's while it's minimized or fills the
/// screen (a game in full screen, minimized while another app has the focus measures 160 by
/// 28 and would be sent at that), else the window's own.
#[allow(unsafe_code)]
fn window_share_size(window: &Window) -> Option<(u32, u32)> {
    use windows::Win32::{
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        UI::WindowsAndMessaging::IsIconic,
    };
    let hwnd = window.as_raw_hwnd() as usize;
    // SAFETY: reads the window's state and its screen's size into a local of the type the
    // call writes; a minimized window's screen is the one it was on.
    let minimized = unsafe { IsIconic(as_hwnd(hwnd)).as_bool() };
    if minimized || filled_screen(hwnd).is_some() {
        let screen = unsafe {
            let monitor = MonitorFromWindow(as_hwnd(hwnd), MONITOR_DEFAULTTONEAREST);
            let mut info =
                MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(monitor, &mut info).as_bool().then_some(info.rcMonitor)
        };
        if let Some(screen) = screen {
            let size = (screen.right - screen.left, screen.bottom - screen.top);
            if let (Ok(width), Ok(height)) = (u32::try_from(size.0), u32::try_from(size.1)) {
                return Some((width, height));
            }
        }
    }
    window_size(window)
}

/// Whether the source is a minimized window, which Windows sends no frames for until it is
/// restored.
#[allow(unsafe_code)]
pub(crate) fn source_minimized(id: SourceId) -> bool {
    let SourceId::Window(id) = id else { return false };
    let Ok(handle) = usize::try_from(id) else { return false };
    // SAFETY: IsIconic returns false for a destroyed HWND. Query just this
    // handle, without enumerating the desktop while waiting for the first frame.
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(HWND(handle as *mut _)) }.as_bool()
}

fn find_monitor(id: u64) -> Result<Monitor, &'static str> {
    Monitor::enumerate()
        .map_err(|_| "Displays could not be enumerated")?
        .into_iter()
        .find(|monitor| monitor_id(monitor) == id)
        .ok_or("Selected display is no longer available")
}

fn find_window(id: u64) -> Result<Window, &'static str> {
    Window::enumerate()
        .map_err(|_| "Windows could not be enumerated")?
        .into_iter()
        .find(|window| window_id(window) == id)
        .ok_or("Selected window is no longer available")
}

struct Flags {
    frames: SyncSender<RawFrame>,
    /// Buffers the encoder no longer needs, reused instead of allocating per frame (shared
    /// by the captures a window share moves between).
    recycle: Option<Arc<Mutex<Receiver<Vec<u8>>>>>,
    /// Ends this capture; set by it too, when it can't go on.
    stop: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    /// The share has sent a picture, by this capture or one before it.
    sent: Arc<AtomicBool>,
    /// Pictures Windows gave this capture.
    arrived: Arc<AtomicU64>,
    next_frame: Instant,
    interval: Duration,
    /// Thumbnails stop after their first frame.
    once: bool,
    /// Draws the mouse pointer into frames, where Windows does not.
    pointer: Option<cursor::Pointer>,
    /// The share's size, for pictures converted on the graphics card; None to read them back
    /// as they are.
    fit: Option<(u32, u32)>,
}

impl Flags {
    /// Whether a picture that just arrived should go out: the frame rate allows it and the
    /// encoder took the last one. A `true` holds the encoder's slot until `deliver`.
    fn due(&mut self) -> bool {
        let now = Instant::now();
        if now + Duration::from_millis(2) < self.next_frame
            || self.pending.swap(true, Ordering::AcqRel)
        {
            return false;
        }
        self.next_frame = (self.next_frame + self.interval).max(now + self.interval / 2);
        true
    }

    /// Whether `due` would say yes now, without holding the encoder's slot.
    fn ready(&self) -> bool {
        Instant::now() + Duration::from_millis(2) >= self.next_frame
            && !self.pending.load(Ordering::Acquire)
    }

    /// Whether a still picture should go out again for its pointer, which moved since.
    fn pointer_moved(&mut self) -> bool {
        self.ready() && self.pointer.as_mut().is_some_and(|pointer| pointer.moved())
    }

    /// Hands a picture on, in the slot `due` held.
    fn send(&mut self, frame: RawFrame) {
        if self.frames.try_send(frame).is_ok() {
            self.sent.store(true, Ordering::Release);
        } else {
            self.pending.store(false, Ordering::Release);
        }
    }

    /// Hands on a BGRA picture whose rows lie `stride` bytes apart, with the pointer drawn
    /// in. An error ends the capture.
    fn deliver(
        &mut self,
        source: &[u8],
        stride: usize,
        width: u32,
        height: u32,
    ) -> Result<(), &'static str> {
        let delivered = self.copy_out(source, stride, width, height);
        if delivered.is_err() {
            self.stop.store(true, Ordering::Release);
        }
        delivered
    }

    fn copy_out(
        &mut self,
        source: &[u8],
        stride: usize,
        width: u32,
        height: u32,
    ) -> Result<(), &'static str> {
        let (row_bytes, data_len) = frame_bytes(width, height)?;
        let source_len = stride
            .checked_mul(height as usize)
            .ok_or("Captured frame stride is invalid")?;
        if stride < row_bytes || source_len > MAX_RAW_BYTES {
            return Err("Captured frame stride exceeds the 4K limit");
        }
        if source.len() < source_len {
            return Err("Captured frame buffer is incomplete");
        }
        let mut data = self
            .recycle
            .as_ref()
            .and_then(|recycle| recycle.lock().ok()?.try_recv().ok())
            .unwrap_or_default();
        data.clear();
        data.reserve_exact(data_len);
        for row in source[..source_len].chunks_exact(stride) {
            data.extend_from_slice(&row[..row_bytes]);
        }
        if let Some(pointer) = &mut self.pointer {
            pointer.draw(&mut data, width, height);
        }
        self.send(RawFrame { width, height, stride: row_bytes, data, gpu: None });
        Ok(())
    }
}

/// A frame's row length and size in bytes, within the 4K limit.
fn frame_bytes(width: u32, height: u32) -> Result<(usize, usize), &'static str> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or("Captured frame dimensions are invalid")?;
    let data_len = row_bytes
        .checked_mul(height as usize)
        .ok_or("Captured frame dimensions are invalid")?;
    // 4K's pixels in any shape: a screen turned to portrait is taller than 2160.
    if width == 0 || height == 0 || data_len > MAX_RAW_BYTES {
        return Err("Captured frame exceeds the 4K limit");
    }
    Ok((row_bytes, data_len))
}

pub(crate) struct Capture {
    audio: Option<audio::Audio>,
    _share: Watcher,
}

/// What one capture session needs besides its settings.
pub(crate) struct Outputs {
    pub frames: SyncSender<RawFrame>,
    pub recycle: Receiver<Vec<u8>>,
    pub audio: Option<tokio::sync::mpsc::Sender<AudioChunk>>,
    /// Set by capture when the source closes or fails.
    pub stop: Arc<AtomicBool>,
    /// Secure stream media (gates system audio).
    pub ready: Arc<AtomicBool>,
    pub audio_epoch: Arc<AtomicU64>,
    /// A frame the encoder has not taken yet; capture skips frames meanwhile.
    pub pending: Arc<AtomicBool>,
    /// The worker's cancellation: a stopped share gives up a pending consent wait.
    pub cancel: Arc<AtomicBool>,
    /// Given the window the share goes on in when a game replaces its own.
    pub followed: Arc<AtomicU64>,
    /// The share's statistics: what it goes without on this PC is noted there.
    pub stats: Arc<crate::stats::Counters>,
}

impl Capture {
    pub(crate) fn start(settings: Settings, outputs: Outputs) -> Result<Self, &'static str> {
        if settings.width == 0
            || settings.height == 0
            || settings.width > MAX_FRAME_WIDTH
            || settings.height > MAX_FRAME_HEIGHT
            || settings.fps == 0
        {
            return Err("Invalid screen capture settings");
        }
        let Outputs {
            frames,
            recycle,
            audio,
            stop,
            ready,
            audio_epoch,
            pending,
            cancel,
            followed,
            stats,
        } = outputs;
        let parts = Parts {
            frames,
            recycle: Arc::new(Mutex::new(recycle)),
            stop,
            pending,
            sent: Arc::new(AtomicBool::new(false)),
            interval: Duration::from_secs_f64(1.0 / f64::from(settings.fps)),
            fit: crate::settings::video_hardware_acceleration()
                .then_some((settings.width, settings.height)),
            cursor: settings.cursor,
            stats: stats.clone(),
        };
        let mut shared = audio::Shared::Screen;
        let share = match settings.source {
            SourceId::Display(id) => start_display(find_monitor(id)?, parts, cancel),
            SourceId::Window(id) => {
                let window = find_window(id)?;
                shared = audio::Shared::Window(audio::app_of(HWND(window.as_raw_hwnd())));
                start_window(window, parts, cancel, settings.follow.then_some(followed))
            }
            SourceId::Camera(_) => Err("A camera is not a screen source"),
        }?;
        // System audio is best effort: without it (older Windows, no output device) the
        // video share continues and the transport sends no soundshare packets.
        let audio = audio.and_then(|send| {
            let sound = stats.sound.clone();
            sound.anew();
            audio::Audio::start(send, ready, audio_epoch, shared, sound.clone())
                .inspect_err(|error| {
                    log::warn!("Go Live: sharing without system audio ({error})");
                    sound.silent();
                })
                .ok()
        });
        Ok(Capture { audio, _share: share })
    }
}

/// Whether VALORANT is open. While Desktop Duplication runs beside it, its window hides itself
/// from every capture about 12 minutes after it starts, and stays hidden; Windows Graphics
/// Capture of the screen it's on keeps showing it for hours. Found by its window's title: the
/// game's process isn't opened, which its anti-cheat takes badly.
#[allow(unsafe_code)]
fn valorant_open() -> bool {
    use windows::{Win32::UI::WindowsAndMessaging::FindWindowW, core::w};
    // The game's own title ends in two spaces.
    [w!("VALORANT  "), w!("VALORANT")]
        .into_iter()
        // SAFETY: looks a window up by a constant title.
        .any(|title| unsafe { FindWindowW(None, title) }.is_ok_and(|window| !window.is_invalid()))
}

/// A running capture; dropping it ends its thread.
enum Started {
    Graphics { _capture: graphics::Capture },
    Duplication { _capture: duplication::Duplication },
    Gdi { _capture: gdi::Capture },
}

/// The capture a share's watcher runs at the moment.
struct Running {
    source: Source,
    way: Way,
    since: Instant,
    /// Set when it ends by itself, which only ends this capture: the watcher starts another.
    ended: Arc<AtomicBool>,
    /// Pictures Windows gave it.
    arrived: Arc<AtomicU64>,
    _started: Started,
}

impl Running {
    fn start(source: Source, way: Way, parts: &Parts, cancel: &AtomicBool) -> Result<Self, &'static str> {
        let ended = Arc::new(AtomicBool::new(false));
        let arrived = Arc::new(AtomicU64::new(0));
        let mut flags = parts.flags(ended.clone(), arrived.clone());
        let target = match source {
            Source::Screen(monitor) => cursor::Target::Display(HMONITOR(monitor as *mut _)),
            Source::Window(hwnd) => cursor::Target::Window(as_hwnd(hwnd)),
        };
        // Windows' own pointer is missing from games that present through independent flip, so
        // it's drawn into the pictures instead. Windows before the cursor setting always draws
        // it into Windows Graphics Capture's, and a second pointer would cancel out the
        // inverting text cursor.
        let draws = way != Way::Graphics
            || GraphicsCaptureApi::is_cursor_settings_supported().unwrap_or(false);
        flags.pointer = (parts.cursor && draws).then(|| cursor::Pointer::new(target));
        let started = match (way, source) {
            (Way::Graphics, _) => {
                // Windows 11 keeps a per-application consent; asking shows its prompt once and
                // lists the app in Settings. The answer isn't final (see `request_access`).
                request_access(cancel)?;
                Started::Graphics { _capture: graphics::start(source, flags)? }
            }
            (Way::Duplication, Source::Screen(monitor)) => Started::Duplication {
                _capture: duplication::start(HMONITOR(monitor as *mut _), flags)?,
            },
            (Way::Duplication, Source::Window(_)) => {
                return Err("Desktop Duplication only gives whole screens");
            }
            (Way::Gdi, _) => Started::Gdi { _capture: gdi::start(source, flags)? },
        };
        Ok(Self { source, way, since: Instant::now(), ended, arrived, _started: started })
    }
}

/// The capture of one share, as it moves between sources (a shared window and the screen it
/// fills) and between ways of capturing each (ways.rs).
struct Route {
    parts: Parts,
    cancel: Arc<AtomicBool>,
    screen: Ways,
    window: Ways,
    current: Option<Running>,
    /// Why the last way that refused did.
    refusal: &'static str,
}

impl Route {
    fn new(parts: Parts, cancel: Arc<AtomicBool>) -> Self {
        let now = Instant::now();
        Self {
            parts,
            cancel,
            screen: Ways::screen(now),
            window: Ways::window(now),
            current: None,
            refusal: "Selected source is no longer available",
        }
    }

    /// Keeps `source` captured, with the window `front` filling the screen in front (if one
    /// does), through the best way that works: whether one does now. Without one the last
    /// picture stays, and they're tried again a little later.
    fn follow(&mut self, source: Source, front: Option<usize>) -> bool {
        let valorant = valorant_open();
        let ways = match source {
            Source::Screen(_) => &mut self.screen,
            Source::Window(_) => &mut self.window,
        };
        if let Some(ended) = self.current.take_if(|running| running.ended.load(Ordering::Acquire)) {
            log::info!("Go Live: {} of the share ended; starting it again", ended.way.name());
            // One that keeps ending leaves its place to the next way, unless it was the source
            // that went (a screen that changed its mode).
            if ended.source == source && ended.source.exists() && ended.since.elapsed() < SOON {
                ways.refuse(ended.way, Instant::now());
            }
        }
        if let Some(running) = &self.current
            && (running.source, running.way) == (source, Way::Graphics)
            && ways.went_quiet(Instant::now(), running.arrived.load(Ordering::Relaxed), valorant)
        {
            log::info!("Go Live: Windows Graphics Capture gives no new pictures with a game in front");
        }
        while !self.cancel.load(Ordering::Acquire) {
            let Some(way) = ways.choose(Instant::now(), front, valorant) else {
                self.current = None;
                return false;
            };
            if self.current.as_ref().is_some_and(|running| (running.source, running.way) == (source, way)) {
                return true;
            }
            self.current = None;
            // A picture the old capture held frees the encoder's slot.
            self.parts.pending.store(false, Ordering::Release);
            match Running::start(source, way, &self.parts, &self.cancel) {
                Ok(running) => {
                    log::info!("Go Live: sharing {source:?} through {}", way.name());
                    ways.started(running.since);
                    self.current = Some(running);
                    return true;
                }
                Err(reason) => {
                    log::info!("Go Live: {} can't share {source:?} now ({reason})", way.name());
                    match reason {
                        DENIED => self.parts.stats.held_back.found(crate::HeldBack::Privacy),
                        NO_SERVICE => self.parts.stats.held_back.found(crate::HeldBack::Service),
                        _ => {}
                    }
                    // (The first way's reason names the setting to change.)
                    if way == Way::Graphics || self.refusal != DENIED {
                        self.refusal = reason;
                    }
                    ways.refuse(way, Instant::now());
                }
            }
        }
        false
    }
}

/// The screen as it is now: a game in full screen changing its mode changes its handle, not
/// its name.
fn monitor_now(monitor: Monitor, name: Option<&str>) -> Monitor {
    let Some(name) = name else { return monitor };
    Monitor::enumerate()
        .ok()
        .and_then(|all| all.into_iter().find(|m| m.device_name().is_ok_and(|n| n == name)))
        .unwrap_or(monitor)
}

/// A whole screen, kept captured by a watcher through the best way that works (ways.rs).
fn start_display(
    monitor: Monitor,
    parts: Parts,
    cancel: Arc<AtomicBool>,
) -> Result<Watcher, &'static str> {
    let Some((width, height)) = monitor.width().ok().zip(monitor.height().ok()) else {
        return Err("Selected source dimensions are unavailable");
    };
    if width == 0 || height == 0 || width > MAX_SOURCE_WIDTH || height > MAX_SOURCE_HEIGHT {
        return Err("Selected source exceeds the capture limit");
    }
    let name = monitor.device_name().ok();
    let mut screen = Source::Screen(monitor.as_raw_hmonitor() as usize);
    watch("obsidian-screen-share", move |quit, opened| {
        let stop = parts.stop.clone();
        let mut route = Route::new(parts, cancel);
        let mut opened = Some(opened);
        while !quit.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
            if !screen.exists() {
                screen = Source::Screen(monitor_now(monitor, name.as_deref()).as_raw_hmonitor() as usize);
            }
            let front = match screen {
                Source::Screen(monitor) => front_window_filling(monitor),
                Source::Window(_) => None,
            };
            let captured = route.follow(screen, front);
            if let Some(opened) = opened.take() {
                let _ = opened.send(if captured { Ok(()) } else { Err(route.refusal) });
                if !captured {
                    return;
                }
            }
            std::thread::sleep(FRONT_CHECK);
        }
    })
}

/// A shared window. While it fills its screen in front, as a game being played does, that
/// screen is captured: Windows Graphics Capture of a game's window gives far fewer pictures
/// than it does of the game's screen (around 70 to 100 a second, whatever the share asks for).
/// Otherwise the window itself is, so nothing in front of it shows. A watcher moves between
/// the two every [`FRONT_CHECK`]. A game minimized while another app has the focus keeps its
/// last picture until it's back, and the share only fails at the start for an ordinary window
/// that can't be captured. With `followed` (a game's window) a window the game opens in place of
/// this one is shared from then on, and named there; meanwhile the last picture stays.
fn start_window(
    window: Window,
    parts: Parts,
    cancel: Arc<AtomicBool>,
    followed: Option<Arc<AtomicU64>>,
) -> Result<Watcher, &'static str> {
    let mut hwnd = window.as_raw_hwnd() as usize;
    watch("obsidian-window-share", move |quit, opened| {
        let mut game = followed.and_then(|followed| Some((follow::Followed::new(hwnd as u64)?, followed)));
        let mut gone: Option<Instant> = None;
        let stop = parts.stop.clone();
        let mut route = Route::new(parts, cancel);
        let mut opened = Some(opened);
        let mut was_hidden = false;
        while !quit.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
            if window_exists(hwnd) {
                gone = None;
                if let Some((window, _)) = &mut game {
                    window.tick();
                }
            } else {
                let since = *gone.get_or_insert_with(Instant::now);
                let Some((window, followed)) = game.as_mut().filter(|(window, _)| {
                    since.elapsed() < if window.is_game() { HANDED_OVER_WITHIN } else { REPLACED_WITHIN }
                }) else {
                    stop.store(true, Ordering::Release);
                    break;
                };
                if let Some((id, now)) = window.successor().and_then(|id| Some((id, follow::Followed::new(id)?))) {
                    log::info!("Go Live: the game opened another window after {} ms; sharing that one", since.elapsed().as_millis());
                    (hwnd, *window) = (id as usize, now);
                    followed.store(id, Ordering::Release);
                    // What the old window refused says nothing about this one.
                    route.window = Ways::window(Instant::now());
                } else {
                    std::thread::sleep(FRONT_CHECK);
                }
                continue;
            }
            // (A window that hid itself from capture since the share started keeps its last
            // picture: its screen would show the desktop behind it.)
            let hidden = hidden_from_capture(hwnd);
            if hidden && !was_hidden {
                log::info!("Go Live: the shared window hides itself from screen capture");
            }
            was_hidden = hidden;
            let screen = if hidden { None } else { fronted_screen(hwnd) };
            // A screen no way captures now: the window itself meanwhile.
            let captured = screen.is_some_and(|screen| route.follow(Source::Screen(screen), Some(hwnd)))
                || route.follow(Source::Window(hwnd), None);
            if let Some(opened) = opened.take() {
                let failed = !captured && !minimized_or_filling(hwnd);
                let _ = opened.send(if failed { Err(route.refusal) } else { Ok(()) });
                if failed {
                    break;
                }
            }
            std::thread::sleep(FRONT_CHECK);
        }
    })
}

/// Runs a share's watcher on a thread of its own, where every capture of it is made, used and
/// stopped; `run` answers once through the sender whether the share could start.
fn watch(
    name: &str,
    run: impl FnOnce(&AtomicBool, SyncSender<Result<(), &'static str>>) + Send + 'static,
) -> Result<Watcher, &'static str> {
    let quit = Arc::new(AtomicBool::new(false));
    let thread_quit = quit.clone();
    let (opened, outcome) = std::sync::mpsc::sync_channel::<Result<(), &'static str>>(1);
    let thread = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || run(&thread_quit, opened))
        .map_err(|_| "no thread could be started")?;
    match outcome.recv() {
        Ok(Ok(())) => Ok(Watcher { quit, thread: Some(thread) }),
        Ok(Err(reason)) => {
            let _ = thread.join();
            Err(reason)
        }
        Err(_) => {
            let _ = thread.join();
            Err("Selected source is no longer available")
        }
    }
}

/// What every capture of one share writes into; a share makes fresh [`Flags`] from it each
/// time it moves to another way of capturing.
struct Parts {
    frames: SyncSender<RawFrame>,
    recycle: Arc<Mutex<Receiver<Vec<u8>>>>,
    /// Ends the share.
    stop: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    sent: Arc<AtomicBool>,
    interval: Duration,
    fit: Option<(u32, u32)>,
    /// The pointer shows in the share.
    cursor: bool,
    /// Where it's noted that the share does without Windows Graphics Capture, and why.
    stats: Arc<crate::stats::Counters>,
}

impl Parts {
    fn flags(&self, stop: Arc<AtomicBool>, arrived: Arc<AtomicU64>) -> Flags {
        Flags {
            frames: self.frames.clone(),
            recycle: Some(self.recycle.clone()),
            stop,
            pending: self.pending.clone(),
            sent: self.sent.clone(),
            arrived,
            next_frame: Instant::now(),
            interval: self.interval,
            once: false,
            pointer: None,
            fit: self.fit,
        }
    }
}

/// How often a share is checked for needing another way of capturing.
const FRONT_CHECK: Duration = Duration::from_millis(250);
/// How long a game has to open another window in place of the one it closed.
const REPLACED_WITHIN: Duration = Duration::from_secs(6);
/// How long an installed game has: its launcher comes back some seconds after a match.
const HANDED_OVER_WITHIN: Duration = Duration::from_secs(15);
/// A capture that ends by itself this soon after it started doesn't work.
const SOON: Duration = Duration::from_secs(5);

/// A share's watcher thread; dropping it ends the share's capture.
struct Watcher {
    quit: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Whether the window `hwnd` is still there.
#[allow(unsafe_code)]
fn window_exists(hwnd: usize) -> bool {
    let mut rect = windows::Win32::Foundation::RECT::default();
    // SAFETY: reads where the window is; a window that's gone fails the call.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(as_hwnd(hwnd), &mut rect) }.is_ok()
}

fn as_hwnd(hwnd: usize) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void)
}

/// The screen the window fills, covering it edge to edge (a game in full screen or
/// borderless), if it's visible and not minimized.
#[allow(unsafe_code)]
fn filled_screen(hwnd: usize) -> Option<usize> {
    use windows::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow},
        UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindowVisible},
    };
    let window = as_hwnd(hwnd);
    // SAFETY: reads where a window and its screen are; a window that's gone fails each call.
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let screen = info.rcMonitor;
        (rect.left <= screen.left
            && rect.top <= screen.top
            && rect.right >= screen.right
            && rect.bottom >= screen.bottom)
            .then_some(monitor.0 as usize)
    }
}

/// The window filling the screen `monitor` (an `HMONITOR`, as a number) in front: a game
/// being played on it. None for one hidden from capture, whose own capture gives no pictures.
#[allow(unsafe_code)]
fn front_window_filling(monitor: usize) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetForegroundWindow};
    // SAFETY: reads which window is in front; none gives a null handle.
    let front = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    if front.is_invalid() {
        return None;
    }
    let front = front.0 as usize;
    if filled_screen(front) != Some(monitor) {
        return None;
    }
    if hidden_from_capture(front) {
        // Once per window, so the log says why the share doesn't show it.
        static LAST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if LAST.swap(front, Ordering::Relaxed) != front {
            log::info!(
                "Go Live: the game in front hides itself from screen capture; the screen shows what's behind it"
            );
        }
        return None;
    }
    Some(front)
}

/// The screen the window fills in front of every other, whose pictures then
/// show the window and nothing else. (A borderless game alt-tabbed away from still
/// fills its screen, behind the windows now in front.)
#[allow(unsafe_code)]
fn fronted_screen(hwnd: usize) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetForegroundWindow};
    // SAFETY: reads which window is in front; a window that's gone has a null root.
    let in_front = unsafe {
        let front = GetForegroundWindow();
        !front.is_invalid() && GetAncestor(front, GA_ROOT) == GetAncestor(as_hwnd(hwnd), GA_ROOT)
    };
    in_front.then(|| filled_screen(hwnd)).flatten()
}

/// A game's window as a game shows: minimized, as one in full screen is while another app
/// has the focus, or filling its screen.
#[allow(unsafe_code)]
fn minimized_or_filling(hwnd: usize) -> bool {
    // SAFETY: reads the window's state.
    let minimized = unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(as_hwnd(hwnd)).as_bool() };
    minimized || filled_screen(hwnd).is_some()
}

/// A copy of a screen as it shows now (GDI's screen copy, BGRA): Desktop Duplication's first
/// picture of a screen that isn't changing comes back black, so the picker's stills of
/// screens come from here.
#[allow(unsafe_code)]
fn screen_still(monitor: &Monitor) -> Option<RawFrame> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
        GetMonitorInfoW, HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
    };
    let screen = HMONITOR(monitor.as_raw_hmonitor());
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: GDI calls on the screen's device context and objects made here, each released
    // before returning; GetDIBits writes into a buffer of exactly width * height * 4 bytes.
    unsafe {
        if !GetMonitorInfoW(screen, &mut info).as_bool() {
            return None;
        }
        let r = info.rcMonitor;
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        if width <= 0 || height <= 0 {
            return None;
        }
        let desktop = GetDC(None);
        let memory = CreateCompatibleDC(Some(desktop));
        let bitmap = CreateCompatibleBitmap(desktop, width, height);
        let old = SelectObject(memory, bitmap.into());
        let copied = BitBlt(memory, 0, 0, width, height, Some(desktop), r.left, r.top, SRCCOPY | CAPTUREBLT).is_ok();
        SelectObject(memory, old);
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut data = vec![0u8; width as usize * height as usize * 4];
        let rows = copied.then(|| GetDIBits(memory, bitmap, 0, height as u32, Some(data.as_mut_ptr().cast()), &mut header, DIB_RGB_COLORS));
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, desktop);
        if rows != Some(height) {
            return None;
        }
        Some(RawFrame { width: width as u32, height: height as u32, stride: width as usize * 4, data, gpu: None })
    }
}

/// One still of a source: a screen as it shows, a window's first captured frame (within
/// half a second).
pub(crate) fn thumbnail(id: SourceId) -> Option<RawFrame> {
    if let SourceId::Display(id) = id {
        return screen_still(&find_monitor(id).ok()?);
    }
    let (send, frames) = std::sync::mpsc::sync_channel(1);
    let flags = Flags {
        frames: send,
        recycle: None,
        stop: Arc::default(),
        pending: Arc::new(AtomicBool::new(false)),
        sent: Arc::default(),
        arrived: Arc::default(),
        next_frame: Instant::now(),
        interval: Duration::from_millis(1),
        once: true,
        pointer: None,
        fit: None,
    };
    let cancel = AtomicBool::new(false);
    let SourceId::Window(id) = id else { return None };
    request_access(&cancel).ok()?;
    let hwnd = find_window(id).ok()?.as_raw_hwnd() as usize;
    let capture = graphics::start(Source::Window(hwnd), flags).ok()?;
    let frame = frames.recv_timeout(Duration::from_millis(500)).ok();
    drop(capture);
    frame
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Before the share's captures.
        self.audio.take();
    }
}

/// `E_ACCESSDENIED`; Windows 11's "Screenshots and screen recording" privacy setting returns it.
const ACCESS_DENIED: u32 = 0x8007_0005;
/// Windows 11 blocks programmatic capture for applications the owner has not allowed.
const DENIED: &str = "Windows blocked screen capture for this app; allow it in Settings, Privacy & security, Screenshots and screen recording";
/// How often a pending consent wait checks whether the share was cancelled.
const CONSENT_POLL: Duration = Duration::from_millis(50);
/// The longest it waits: without an answer (nobody saw the prompt, or none came up) the capture
/// is tried anyway.
const CONSENT_WAIT: Duration = Duration::from_secs(30);

/// Asks Windows for the programmatic capture consent, once per process.
///
/// The call shows the system prompt where Windows has one and lists the app on the Settings
/// page; the wait stays cancellable so a share stopped while the prompt is open releases the
/// worker at once. Its answer is only advice: an unpackaged executable can be told it is denied
/// (by its own switch or the whole PC's) while Windows still lets it capture, and Discord shares
/// without asking at all. So a share only stops when the capture item or session itself is
/// refused, and that refusal still names the setting.
fn request_access(stop: &AtomicBool) -> Result<(), &'static str> {
    use windows::Graphics::Capture::{GraphicsCaptureAccess, GraphicsCaptureAccessKind};
    use windows_future::AsyncStatus;
    static ASKED: OnceLock<()> = OnceLock::new();
    if ASKED.get().is_some() {
        return Ok(());
    }
    // SAFETY: a plain call; its cookie, for undoing it, isn't needed. The process keeps a
    // multithreaded apartment from here on: WinRT needs one, and what the `windows` crate
    // caches of it dangles once the last thread that had one ends (a share's), which crashed
    // the next share.
    #[allow(unsafe_code)]
    unsafe {
        let _ = windows::Win32::System::Com::CoIncrementMTAUsage();
    }
    // Builds without the consent API report their decision through the capture item instead.
    if let Ok(operation) =
        GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Programmatic)
    {
        let asked = Instant::now();
        while operation.Status() == Ok(AsyncStatus::Started) && asked.elapsed() < CONSENT_WAIT {
            if stop.load(Ordering::Acquire) {
                return Err("Screen sharing was cancelled");
            }
            std::thread::sleep(CONSENT_POLL);
        }
    }
    let _ = ASKED.set(());
    Ok(())
}

/// `ERROR_SERVICE_DISABLED` and `ERROR_SERVICE_DOES_NOT_EXIST`.
const SERVICE_OFF: [u32; 2] = [0x8007_0422, 0x8007_0424];
/// Windows Graphics Capture goes through this service, which some "debloated" Windows installs
/// have turned off or taken out.
const NO_SERVICE: &str = "Windows' capture service (CaptureService) is turned off on this PC";

/// Why Windows wouldn't capture. The item conversion is the first place it reports the privacy
/// decision. The log gets the code, once for each: it is asked again with every window that
/// comes to the front.
fn capture_refusal(asked: &str, code: u32) -> &'static str {
    static SAID: AtomicU32 = AtomicU32::new(0);
    let service = service_start();
    if SAID.swap(code, Ordering::Relaxed) != code {
        log::warn!(
            "Go Live: Windows Graphics Capture refused {asked} (0x{code:08x}); its service {}",
            match service {
                Some(4) => "is disabled",
                Some(_) => "is there and not disabled",
                None => "is missing",
            }
        );
    }
    match code {
        ACCESS_DENIED => DENIED,
        code if SERVICE_OFF.contains(&code) || matches!(service, None | Some(4)) => NO_SERVICE,
        _ => "Windows refused its screen capture",
    }
}

/// How Windows starts its capture service (4: never), or `None` when it has none.
#[allow(unsafe_code)]
fn service_start() -> Option<u32> {
    use windows::{
        Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW},
        core::w,
    };
    let (mut start, mut size) = (0_u32, size_of::<u32>() as u32);
    // SAFETY: reads one number into a local of its size.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Services\\CaptureService"),
            w!("Start"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut start).cast()),
            Some(&raw mut size),
        )
    };
    read.is_ok().then_some(start)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn test_flags(
        once: bool,
        fps: u32,
    ) -> (Flags, Receiver<RawFrame>, Arc<AtomicBool>) {
        let (frames, received) = std::sync::mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let flags = Flags {
            frames,
            recycle: None,
            stop: stop.clone(),
            pending: Arc::new(AtomicBool::new(false)),
            sent: Arc::default(),
            arrived: Arc::default(),
            next_frame: Instant::now(),
            interval: Duration::from_secs(1) / fps,
            once,
            pointer: None,
            fit: None,
        };
        (flags, received, stop)
    }

    /// A 300x200 window of one colour in the main screen's corner, over everything, taking no
    /// focus; destroyed when dropped.
    pub(crate) struct Swatch(HWND);

    #[allow(unsafe_code)]
    impl Swatch {
        /// `style`: `SS_BLACKRECT` (4) or `SS_WHITERECT` (6).
        pub(crate) fn new(style: u32) -> Self {
            Self::titled(style, windows::core::w!("Discord Obsidian capture test"))
        }

        fn titled(style: u32, title: windows::core::PCWSTR) -> Self {
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, WINDOW_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP, WS_VISIBLE,
            };
            // SAFETY: a plain window of the system's STATIC class, owned by this test's thread.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    windows::core::w!("STATIC"),
                    title,
                    WS_POPUP | WS_VISIBLE | WINDOW_STYLE(style),
                    0,
                    0,
                    300,
                    200,
                    None,
                    None,
                    None,
                    None,
                )
            };
            Self(hwnd.unwrap())
        }

        /// Moves it a pixel along (back to the corner every 200) and handles its messages.
        pub(crate) fn step(&self, step: i32) {
            use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SET_WINDOW_POS_FLAGS, SetWindowPos};
            // SAFETY: this thread's own window.
            unsafe {
                let _ = SetWindowPos(self.0, Some(HWND_TOPMOST), step % 200, 0, 300, 200, SET_WINDOW_POS_FLAGS(0x10));
            }
            pump();
        }

        fn hide_from_capture(&self) {
            use windows::Win32::UI::WindowsAndMessaging::{
                SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
            };
            // SAFETY: this thread's own window.
            unsafe { SetWindowDisplayAffinity(self.0, WDA_EXCLUDEFROMCAPTURE) }.unwrap();
        }
    }

    #[allow(unsafe_code)]
    impl Drop for Swatch {
        fn drop(&mut self) {
            // SAFETY: this thread's own window, destroyed once.
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
        }
    }

    /// A window that hides itself from capture (VALORANT) is refused with the reason, rather
    /// than shared as the desktop behind it.
    #[test]
    fn a_window_hidden_from_capture_is_refused() {
        let window = Swatch::new(6);
        let id = window.0.0 as usize;
        assert!(!hidden_from_capture(id));
        window.hide_from_capture();
        assert!(hidden_from_capture(id));
        assert_eq!(source_size(SourceId::Window(id as u64)), Err(HIDDEN));
        assert!(!hidden_from_capture(0), "no window");
    }

    /// A shared game that closes its window and opens another goes on in that one; a share of
    /// anything else ends. (The windows are another program's: one's own are never listed.)
    #[test]
    #[ignore = "opens windows on the screen for a few seconds"]
    fn a_share_goes_on_in_the_window_a_game_opens_in_place_of_its_own() {
        const GAME: &str = "Add-Type -AssemblyName System.Windows.Forms
            function Open-Game { $f = New-Object Windows.Forms.Form; $f.Text = 'Obsidian follow test'; $f.Show(); $f }
            function Wait-Game($ms) { $w = [Diagnostics.Stopwatch]::StartNew(); while ($w.ElapsedMilliseconds -lt $ms) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 20 } }
            $f = Open-Game; Wait-Game 5000; $f.Close(); $f.Dispose(); Wait-Game 1000; $f = Open-Game; Wait-Game 6000";
        let find = || {
            let window = Window::enumerate().ok()?.into_iter().find(|w| w.title().is_ok_and(|t| t == "Obsidian follow test"))?;
            Some(window_id(&window))
        };
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let since = Instant::now();
            while !done() {
                assert!(since.elapsed() < Duration::from_secs(15), "{what}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        for game in [true, false] {
            let mut program = std::process::Command::new("powershell").args(["-NoProfile", "-Command", GAME]).spawn().unwrap();
            wait("the first window opens", &|| find().is_some());
            let first = find().unwrap();
            let (parts, received) = test_parts(30, None);
            let (stop, pending) = (parts.stop.clone(), parts.pending.clone());
            let followed = Arc::new(AtomicU64::new(0));
            let share = start_window(find_window(first).unwrap(), parts, Arc::default(), game.then(|| followed.clone())).unwrap();
            if game {
                wait("the share moves to the new window", &|| {
                    pending.store(false, Ordering::Release);
                    let _ = received.try_recv();
                    followed.load(Ordering::Acquire) != 0
                });
                let second = followed.load(Ordering::Acquire);
                assert!(second != first && find() == Some(second));
                while received.try_recv().is_ok() {}
                pending.store(false, Ordering::Release);
                assert!(received.recv_timeout(Duration::from_secs(3)).is_ok(), "pictures of the new window");
                assert!(!stop.load(Ordering::Acquire));
            } else {
                wait("the share ends", &|| stop.load(Ordering::Acquire));
                assert_eq!(followed.load(Ordering::Acquire), 0);
            }
            drop(share);
            let _ = program.kill();
            let _ = program.wait();
        }
    }

    fn test_parts(fps: u32, fit: Option<(u32, u32)>) -> (Parts, Receiver<RawFrame>) {
        let (frames, received) = std::sync::mpsc::sync_channel(1);
        let (_, recycle) = std::sync::mpsc::channel();
        let parts = Parts {
            frames,
            recycle: Arc::new(Mutex::new(recycle)),
            stop: Arc::default(),
            pending: Arc::default(),
            sent: Arc::default(),
            interval: Duration::from_secs(1) / fps,
            fit,
            cursor: true,
            stats: Arc::default(),
        };
        (parts, received)
    }

    fn main_screen() -> (Source, (u32, u32)) {
        let monitor = Monitor::primary().unwrap();
        let size = (monitor.width().unwrap() & !1, monitor.height().unwrap() & !1);
        (Source::Screen(monitor.as_raw_hmonitor() as usize), size)
    }

    /// Handles this thread's window messages.
    #[allow(unsafe_code)]
    fn pump() {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
        let mut message = MSG::default();
        // SAFETY: this thread's own messages.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
    }

    /// Pictures a second over two seconds, after a half to settle, while `window` moves.
    fn rate(window: &Swatch, received: &Receiver<RawFrame>, pending: &AtomicBool, mut each: impl FnMut(RawFrame)) -> u32 {
        let from = Instant::now();
        let (mut count, mut step) = (0, 0);
        while from.elapsed() < Duration::from_millis(2500) {
            step += 1;
            window.step(step);
            if let Ok(frame) = received.recv_timeout(Duration::from_millis(1)) {
                pending.store(false, Ordering::Release);
                count += u32::from(from.elapsed() > Duration::from_millis(500));
                each(frame);
            }
        }
        count / 2
    }

    /// How many pictures a second each way gives of this PC's main screen while a window moves
    /// on it, converted on the graphics card and read back:
    /// `cargo test --release -p voice --lib -- --ignored --nocapture how_fast_each_way_is`.
    #[test]
    #[ignore = "captures the screen"]
    fn how_fast_each_way_is() {
        let (screen, size) = main_screen();
        let window = Swatch::new(6);
        for (way, fit) in [
            (Way::Graphics, Some(size)),
            (Way::Graphics, None),
            (Way::Duplication, Some(size)),
            (Way::Duplication, None),
            (Way::Gdi, None),
        ] {
            let (parts, received) = test_parts(360, fit);
            let running = Running::start(screen, way, &parts, &AtomicBool::new(false)).unwrap();
            let mut on_card = 0;
            let pictures = rate(&window, &received, &parts.pending, |frame| on_card += u32::from(frame.gpu.is_some()));
            println!("{}, {}: {pictures} pictures a second", way.name(), if fit.is_some() { "on the graphics card" } else { "read back" });
            assert!(pictures > 15);
            assert_eq!(on_card > 0, fit.is_some());
            assert!(!running.ended.load(Ordering::Acquire));
        }
    }

    /// A shared screen starts through Windows Graphics Capture, and with VALORANT open (a
    /// stand-in with its title) goes to GDI, never Desktop Duplication, when that's refused:
    /// `cargo test -p voice --lib -- --ignored --nocapture off_duplication`.
    #[test]
    #[ignore = "captures the screen"]
    fn a_screen_stays_off_duplication_while_valorant_is_open() {
        assert!(!valorant_open(), "close VALORANT first");
        let (screen, size) = main_screen();
        let (parts, received) = test_parts(240, Some(size));
        let pending = parts.pending.clone();
        let mut route = Route::new(parts, Arc::default());
        let way = |route: &Route| route.current.as_ref().map(|running| running.way);
        let window = Swatch::new(6);
        assert!(route.follow(screen, None));
        assert_eq!(way(&route), Some(Way::Graphics));
        assert!(rate(&window, &received, &pending, drop) > 20);
        route.screen.refuse(Way::Graphics, Instant::now());
        assert!(route.follow(screen, None));
        assert_eq!(way(&route), Some(Way::Duplication));
        assert!(rate(&window, &received, &pending, drop) > 20);
        let game = Swatch::titled(4, windows::core::w!("VALORANT  "));
        assert!(valorant_open());
        assert!(route.follow(screen, None));
        assert_eq!(way(&route), Some(Way::Gdi));
        assert!(rate(&window, &received, &pending, drop) > 15);
        drop(game);
        assert!(route.follow(screen, None));
        assert_eq!(way(&route), Some(Way::Duplication));
    }

    /// What Windows gives for such a window: the screen's picture without it, showing what's
    /// behind. Shows two small windows on the main screen for about a second:
    /// `cargo test -p voice --lib -- --ignored --nocapture shows_what_is_behind`.
    #[test]
    #[ignore]
    fn a_screen_shows_what_is_behind_a_hidden_window() {
        let (Source::Screen(screen), _) = main_screen() else { unreachable!() };
        let (flags, received, _) = test_flags(false, 30);
        let pending = flags.pending.clone();
        let _duplication = duplication::start(HMONITOR(screen as *mut _), flags).unwrap();
        // The windows' corner as the running capture last gave it, half a second on.
        let mut last = None;
        let mut corner = || {
            let until = Instant::now() + Duration::from_millis(500);
            while Instant::now() < until {
                pump();
                if let Ok(frame) = received.recv_timeout(Duration::from_millis(10)) {
                    let at = 100 * frame.stride + 150 * 4;
                    last = Some([frame.data[at], frame.data[at + 1], frame.data[at + 2]]);
                    pending.store(false, Ordering::Release);
                }
            }
            last.unwrap()
        };
        let _behind = Swatch::new(4);
        let behind = corner();
        println!("behind: {behind:?}");
        let front = Swatch::new(6);
        assert_eq!(corner(), [255, 255, 255], "the window itself");
        assert_ne!(behind, [255, 255, 255]);
        front.hide_from_capture();
        assert_eq!(corner(), behind, "the window behind it");
    }

    /// Every way gives the same picture of every screen, a turned one included (on Windows 10,
    /// Windows draws its capture border around it for a moment):
    /// `cargo test -p voice --lib -- --ignored --nocapture every_way_gives_the_same_picture`.
    #[test]
    #[ignore = "captures the screen"]
    fn every_way_gives_the_same_picture() {
        for monitor in Monitor::enumerate().unwrap() {
            same_picture(&monitor, Way::Duplication);
            same_picture(&monitor, Way::Gdi);
        }
        let gone = HMONITOR(std::ptr::dangling_mut());
        let (flags, _received, _) = test_flags(true, 30);
        assert_eq!(duplication::start(gone, flags).err(), Some("the screen is gone"));

        // Stopping is quick.
        let (screen, _) = main_screen();
        let (parts, received) = test_parts(30, None);
        for way in [Way::Graphics, Way::Duplication, Way::Gdi] {
            let running = Running::start(screen, way, &parts, &AtomicBool::new(false)).unwrap();
            let _ = received.recv_timeout(Duration::from_millis(500));
            let stopping = Instant::now();
            drop(running);
            println!("{} stopped in {:?}", way.name(), stopping.elapsed());
            assert!(stopping.elapsed() < Duration::from_millis(500));
            parts.pending.store(false, Ordering::Release);
        }
    }

    /// `way` and Windows Graphics Capture of `monitor`, both at once, compared picture by
    /// picture: whatever moves on the screen (a video, a clock) differs between two taken
    /// apart, so the closest pair counts.
    fn same_picture(monitor: &Monitor, way: Way) {
        let screen = Source::Screen(monitor.as_raw_hmonitor() as usize);
        let differing = |a: &RawFrame, b: &RawFrame| {
            let n = (a.data.as_chunks::<4>().0.iter())
                .zip(b.data.as_chunks::<4>().0)
                .filter(|(x, y)| x[..3].iter().zip(&y[..3]).any(|(p, q)| p.abs_diff(*q) > 8))
                .count();
            n as f64 / f64::from(a.width * a.height)
        };
        let captures = [way, Way::Graphics].map(|way| {
            let (mut parts, received) = test_parts(10, None);
            parts.cursor = false;
            let running = Running::start(screen, way, &parts, &AtomicBool::new(false)).unwrap();
            (parts, received, running)
        });
        let mut last: [Option<RawFrame>; 2] = [None, None];
        let mut closest = f64::MAX;
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            let mut new = false;
            for ((parts, received, _), last) in captures.iter().zip(&mut last) {
                if let Ok(frame) = received.recv_timeout(Duration::from_millis(5)) {
                    *last = Some(frame);
                    parts.pending.store(false, Ordering::Release);
                    new = true;
                }
            }
            if let (true, [Some(a), Some(b)]) = (new, &last) {
                assert_eq!((a.width, a.height), (b.width, b.height));
                closest = closest.min(differing(a, b));
            }
        }
        let [Some(picture), Some(_)] = last else { panic!("no picture") };
        assert_eq!((picture.width, picture.height), (monitor.width().unwrap(), monitor.height().unwrap()));
        assert!(picture.data.as_chunks::<4>().0.iter().any(|p| p[..3] != [0, 0, 0]), "a black picture");
        println!(
            "{} of {}x{}: the closest pair differs in {:.3}% of pixels",
            way.name(),
            picture.width,
            picture.height,
            closest * 100.0
        );
        assert!(closest < 0.02);
    }

    #[test]
    fn restored_size_respects_fullscreen_workaround() {
        let full = Some((1920, 1080));
        let work = Some((1920, 1040));
        let normal = Some((800, 600));
        assert_eq!(restored_dimensions(normal, false, full, work), normal);
        assert_eq!(restored_dimensions(normal, true, full, work), work);
        assert_eq!(restored_dimensions(full, true, full, work), full);
        assert_eq!(restored_dimensions(Some((1920, 1081)), false, full, work), full);
    }

    #[test]
    fn restored_dimensions_reject_invalid_rectangles() {
        use windows::Win32::Foundation::RECT;
        let mut rect = RECT { left: -1920, top: -20, right: 0, bottom: 1060 };
        assert_eq!(dimensions(rect), Some((1920, 1080)));
        rect.left = i32::MIN;
        assert_eq!(dimensions(rect), None);
        rect.left = 0;
        assert_eq!(dimensions(rect), None);
    }

    /// A minimized window is shared at the size it comes back at, not at its 160x28 icon.
    #[test]
    #[allow(unsafe_code)]
    #[ignore = "opens a desktop window"]
    fn a_minimized_window_keeps_its_restored_size() {
        use windows::Win32::{
            Graphics::Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, SW_SHOWMAXIMIZED, SW_SHOWMINNOACTIVE, ShowWindow,
                WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
            },
        };
        // SAFETY: a plain window of the system's STATIC class, owned by this test's thread
        // and destroyed at its end.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                windows::core::w!("RustCord minimized window test"),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let window = Window::from_raw_hwnd(hwnd.0);
        // SAFETY: the window above, still alive.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
        }
        assert!(minimized(&window));
        assert_ne!(
            window.width().unwrap(),
            800,
            "Windows measures the minimized window's icon"
        );
        assert_eq!(window_size(&window), Some((800, 600)));

        // Maximized, then minimized: it comes back filling its monitor's work area.
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: the window above; `info` is a correctly sized MONITORINFO.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWMAXIMIZED);
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            assert!(
                GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info)
                    .as_bool()
            );
        }
        let work = info.rcWork;
        let expected = (
            (work.right - work.left) as u32,
            (work.bottom - work.top) as u32,
        );
        assert_eq!(window_size(&window), Some(expected));
        // SAFETY: the window above, destroyed once.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn source_names_end_on_utf8_boundaries() {
        let name = bounded_name(format!("{}é", "a".repeat(MAX_NAME_BYTES - 1)));
        assert_eq!(name.len(), MAX_NAME_BYTES - 1);
    }
}
