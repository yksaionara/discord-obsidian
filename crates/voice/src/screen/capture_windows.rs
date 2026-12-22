// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/screen/capture_windows.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: RustCord's source list (cloaked and desktop windows skipped), frame
// buffers recycled from the encoder, one-frame thumbnails, a failed system-audio loopback
// no longer ends the share, the pointer is drawn into frames instead of by Windows, whole
// screens go through Desktop Duplication (duplication_windows.rs), and windows through the
// earlier Discord Obsidian's own capture (window_windows.rs).
//! Screen sharing on Windows: whole screens through Desktop Duplication (Windows Graphics
//! Capture via `windows-capture` where it can't be used), windows through Windows Graphics
//! Capture on the adapter drawing them.
use super::{AudioChunk, NativeSource, RawFrame, Settings, SourceId};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{Receiver, SyncSender},
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings as NativeSettings,
    },
    window::Window,
};
// windows-capture's own `windows` (a later version than the crate's), whose
// Direct3D 11 objects its frames come in.
use windows_capture_d3d::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    ID3D11Texture2D,
};

#[path = "audio_windows.rs"]
mod audio;
#[path = "cursor_windows.rs"]
mod cursor;
#[path = "duplication_windows.rs"]
mod duplication;
#[path = "hdr_windows.rs"]
mod hdr;
#[path = "window_windows.rs"]
mod window;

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

/// The current native size of a source, or why it cannot be shared.
pub(crate) fn source_size(id: SourceId) -> Result<(u32, u32), &'static str> {
    let size = match id {
        SourceId::Display(id) => {
            let monitor = find_monitor(id)?;
            monitor.width().ok().zip(monitor.height().ok())
        }
        SourceId::Window(id) => window_share_size(&find_window(id)?),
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
    stop: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    next_frame: Instant,
    interval: Duration,
    /// Thumbnails stop after their first frame.
    once: bool,
    /// Draws the mouse pointer into frames, where Windows does not.
    pointer: Option<cursor::Pointer>,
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
        if self
            .frames
            .try_send(RawFrame {
                width,
                height,
                stride: row_bytes,
                data,
            })
            .is_err()
        {
            self.pending.store(false, Ordering::Release);
        }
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

struct Handler {
    flags: Flags,
    /// The processor-readable copy of the frames, kept while they keep their size and
    /// format: `Frame::buffer` makes one the size of the frame for every frame (8 MB at
    /// 1080p, 33 MB at 4K) and drops it, and Direct3D 11 frees what is dropped only
    /// later (#276). The Desktop Duplication path keeps one the same way.
    staging: Option<Staging>,
}

struct Staging {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: i32,
}

impl Handler {
    /// Copies the frame into the staging texture and hands it on.
    #[allow(unsafe_code)] // Direct3D 11 calls on the frame's own device and context.
    fn read(&mut self, frame: &Frame, width: u32, height: u32) -> Result<(), &'static str> {
        const UNREADABLE: &str = "Captured frame could not be read";
        let format = frame.desc().Format.0;
        let reusable = self.staging.as_ref().is_some_and(|staging| {
            (staging.width, staging.height, staging.format) == (width, height, format)
        });
        if !reusable {
            self.staging = None;
            let mut desc = *frame.desc();
            desc.MipLevels = 1;
            desc.ArraySize = 1;
            desc.SampleDesc.Count = 1;
            desc.SampleDesc.Quality = 0;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            let mut texture = None;
            // SAFETY: a plain staging texture description, for the frame's own device.
            unsafe { frame.device().CreateTexture2D(&desc, None, Some(&mut texture)) }
                .map_err(|_| UNREADABLE)?;
            let texture = texture.ok_or(UNREADABLE)?;
            self.staging = Some(Staging {
                texture,
                width,
                height,
                format,
            });
        }
        let staging = &self.staging.as_ref().ok_or(UNREADABLE)?.texture;
        let context = frame.device_context();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures are the frame's device's, of the same size and format, and
        // the staging one isn't mapped (each Map below has its Unmap).
        unsafe {
            context.CopyResource(staging, frame.as_raw_texture());
            context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|_| UNREADABLE)?;
        let stride = mapped.RowPitch as usize;
        let delivered = if mapped.pData.is_null() {
            Err(UNREADABLE)
        } else {
            // SAFETY: Map gives `RowPitch` readable bytes for each of the texture's rows,
            // until the Unmap below.
            let source = unsafe {
                std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * height as usize)
            };
            self.flags.deliver(source, stride, width, height)
        };
        // SAFETY: mapped above. Then the work is sent on (Direct3D 11 frees what was
        // released only when its context is flushed).
        unsafe {
            context.Unmap(staging, 0);
            context.Flush();
        }
        delivered
    }
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = &'static str;

    fn new(context: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self {
            flags: context.flags,
            staging: None,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        if self.flags.stop.load(Ordering::Acquire) {
            control.stop();
            return Ok(());
        }
        if !self.flags.due() {
            return Ok(());
        }
        let (width, height) = (frame.width(), frame.height());
        if let Err(error) = frame_bytes(width, height) {
            self.flags.stop.store(true, Ordering::Release);
            control.stop();
            return Err(error);
        }
        if let Err(error) = self.read(frame, width, height) {
            self.flags.stop.store(true, Ordering::Release);
            return Err(error);
        }
        if self.flags.once {
            control.stop();
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.flags.stop.store(true, Ordering::Release);
        Ok(())
    }
}

pub(crate) struct Capture {
    started: Option<Started>,
    audio: Option<audio::Audio>,
}

/// A running capture, through either of Windows' two ways.
enum Started {
    Graphics(CaptureControl<Handler, &'static str>),
    Duplication(duplication::Duplication),
    /// A shared window's capture (see [`start_window`]).
    Window(window::Capture),
    /// A shared window, moving between screen and window (see [`start_window`]).
    Share(WindowShare),
}

impl Started {
    fn stop(self) {
        match self {
            Started::Graphics(control) => {
                let _ = control.stop();
            }
            // Dropping it ends its thread.
            Started::Duplication(duplication) => drop(duplication),
            Started::Window(capture) => drop(capture),
            Started::Share(share) => drop(share),
        }
    }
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
        } = outputs;
        let flags = Flags {
            frames,
            recycle: Some(Arc::new(Mutex::new(recycle))),
            stop,
            pending,
            next_frame: Instant::now(),
            interval: Duration::from_secs_f64(1.0 / f64::from(settings.fps)),
            once: false,
            pointer: None,
        };
        let mut app = None;
        let started = match settings.source {
            SourceId::Display(id) => {
                start_display(find_monitor(id)?, settings.cursor, flags, &cancel)
            }
            SourceId::Window(id) => {
                let window = find_window(id)?;
                app = audio::app_of(HWND(window.as_raw_hwnd()));
                let parts = Parts {
                    frames: flags.frames,
                    recycle: flags.recycle.expect("a share's recycled buffers"),
                    stop: flags.stop,
                    pending: flags.pending,
                    interval: flags.interval,
                };
                start_window(window, settings.cursor, parts, cancel.clone())
            }
            SourceId::Camera(_) => Err("A camera is not a screen source"),
        }?;
        // System audio is best effort: without it (older Windows, no output device) the
        // video share continues and the transport sends no soundshare packets.
        let audio = audio.and_then(|send| {
            audio::Audio::start(send, ready, audio_epoch, app)
                .inspect_err(|error| log::warn!("Go Live: sharing without system audio ({error})"))
                .ok()
        });
        Ok(Capture {
            started: Some(started),
            audio,
        })
    }
}

trait Item:
    TryInto<windows_capture::settings::GraphicsCaptureItemType> + Send + Copy + 'static
{
    fn dimensions(&self) -> Option<(u32, u32)>;
    /// Converts the source once, so Windows can answer with its permission decision.
    fn probe(&self) -> Result<(), &'static str>;
    fn pointer_target(&self) -> cursor::Target;
}

impl Item for Monitor {
    fn dimensions(&self) -> Option<(u32, u32)> {
        self.width().ok().zip(self.height().ok())
    }
    fn probe(&self) -> Result<(), &'static str> {
        <Monitor as TryInto<windows_capture::settings::GraphicsCaptureItemType>>::try_into(*self)
            .map(|_| ())
            .map_err(|error| capture_refusal(error.code().0 as u32))
    }
    fn pointer_target(&self) -> cursor::Target {
        cursor::Target::Display(windows::Win32::Graphics::Gdi::HMONITOR(self.as_raw_hmonitor()))
    }
}

/// A whole screen. On Windows 10 it goes through Desktop Duplication, as Windows Graphics
/// Capture draws a border around it there that nothing turns off, and so does a share past
/// 60 fps anywhere: Desktop Duplication gives every frame the screen presents, up to its
/// refresh rate, where Windows Graphics Capture of a screen gives about 60. Windows Graphics
/// Capture takes over where Desktop Duplication can't be used.
fn start_display(
    monitor: Monitor,
    cursor: bool,
    mut flags: Flags,
    cancel: &AtomicBool,
) -> Result<Started, &'static str> {
    // Always Desktop Duplication first, as the earlier Discord Obsidian (and WebRTC's screen
    // capturer, which Discord's client uses) did: it keeps seeing a game in full screen,
    // which Windows Graphics Capture of a screen stops getting pictures from once the game
    // takes the display over (the share froze on its first picture).
    {
        let Some((width, height)) = monitor.dimensions() else {
            return Err("Selected source dimensions are unavailable");
        };
        if width == 0 || height == 0 || width > MAX_SOURCE_WIDTH || height > MAX_SOURCE_HEIGHT {
            return Err("Selected source exceeds the capture limit");
        }
        flags.pointer = cursor.then(|| cursor::Pointer::new(monitor.pointer_target()));
        let screen = windows::Win32::Graphics::Gdi::HMONITOR(monitor.as_raw_hmonitor());
        match duplication::start(screen, flags) {
            Ok(duplication) => return Ok(Started::Duplication(duplication)),
            Err(refused) => {
                let (reason, returned) = *refused;
                log::info!(
                    "Go Live: Desktop Duplication unavailable ({reason}), using Windows Graphics Capture"
                );
                flags = returned;
                flags.pointer = None;
            }
        }
    }
    start_item(monitor, cursor, flags, cancel).map(Started::Graphics)
}

/// What every capture of one share writes into; a window share makes fresh [`Flags`] from
/// it each time it moves between screen and window.
#[derive(Clone)]
struct Parts {
    frames: SyncSender<RawFrame>,
    recycle: Arc<Mutex<Receiver<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    interval: Duration,
}

impl Parts {
    fn flags(&self) -> Flags {
        Flags {
            frames: self.frames.clone(),
            recycle: Some(self.recycle.clone()),
            stop: self.stop.clone(),
            pending: self.pending.clone(),
            next_frame: Instant::now(),
            interval: self.interval,
            once: false,
            pointer: None,
        }
    }
}

/// How often a shared window is checked for filling its screen in front.
const FRONT_CHECK: Duration = Duration::from_millis(250);
/// How long a way of capturing that refused is left before it's tried again.
const RETRY: Duration = Duration::from_secs(3);

/// A shared window's watcher thread; dropping it ends the share's capture.
struct WindowShare {
    quit: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for WindowShare {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// The screen (an `HMONITOR`, as a number) the window fills in front.
    Screen(usize),
    Window,
}

/// A shared window. While it fills its screen in front, as a game being played does, that
/// screen goes through Desktop Duplication, which gives every frame the screen shows (Windows
/// Graphics Capture of a game's window gives far fewer, around 70 to 100 a second, whatever
/// the share asks for). Otherwise the window itself goes through Windows Graphics Capture on
/// the adapter drawing it, as the earlier Discord Obsidian captured one (window_windows.rs),
/// so nothing in front of it shows. A watcher moves between the two every [`FRONT_CHECK`]. A
/// game minimized while another app has the focus keeps its last picture until it's back,
/// and the share only fails at the start for an ordinary window that can't be captured.
fn start_window(
    window: Window,
    cursor: bool,
    parts: Parts,
    cancel: Arc<AtomicBool>,
) -> Result<Started, &'static str> {
    let hwnd = window.as_raw_hwnd() as usize;
    let quit = Arc::new(AtomicBool::new(false));
    let thread_quit = quit.clone();
    let (opened, outcome) = std::sync::mpsc::sync_channel::<Result<(), &'static str>>(1);
    // Every capture is made, used and stopped on this thread.
    let thread = std::thread::Builder::new()
        .name("obsidian-window-share".into())
        .spawn(move || {
            let mut current: Option<(Mode, Started)> = None;
            let mut refused: Option<(Mode, Instant, &'static str)> = None;
            let mut first = Some(opened);
            while !thread_quit.load(Ordering::Acquire) && !parts.stop.load(Ordering::Acquire) {
                if !window_exists(hwnd) {
                    parts.stop.store(true, Ordering::Release);
                    break;
                }
                let blocked = |mode: Mode| {
                    refused.is_some_and(|(m, at, _)| m == mode && at.elapsed() < RETRY)
                };
                let mut want = fronted_screen(hwnd).map_or(Mode::Window, Mode::Screen);
                // A screen that just refused: the window itself meanwhile.
                if matches!(want, Mode::Screen(_)) && blocked(want) {
                    want = Mode::Window;
                }
                if current.as_ref().map(|(mode, _)| *mode) != Some(want) && !blocked(want) {
                    if let Some((_, started)) = current.take() {
                        started.stop();
                    }
                    // A picture the old capture held frees the encoder's slot.
                    parts.pending.store(false, Ordering::Release);
                    match open_window_mode(want, window, cursor, &parts, &cancel) {
                        Ok(started) => {
                            log::info!("Go Live: sharing the window through {want:?}");
                            current = Some((want, started));
                        }
                        Err(reason) => {
                            log::info!("Go Live: the window can't be shared through {want:?} now ({reason})");
                            refused = Some((want, Instant::now(), reason));
                        }
                    }
                }
                if let Some(opened) = first.take() {
                    let result = match refused {
                        Some((_, _, reason)) if current.is_none() && !minimized_or_filling(hwnd) => Err(reason),
                        _ => Ok(()),
                    };
                    let failed = result.is_err();
                    let _ = opened.send(result);
                    if failed {
                        break;
                    }
                }
                std::thread::sleep(FRONT_CHECK);
            }
            if let Some((_, started)) = current {
                started.stop();
            }
        })
        .map_err(|_| "no thread could be started")?;
    match outcome.recv() {
        Ok(Ok(())) => Ok(Started::Share(WindowShare {
            quit,
            thread: Some(thread),
        })),
        Ok(Err(reason)) => {
            let _ = thread.join();
            Err(reason)
        }
        Err(_) => {
            let _ = thread.join();
            Err("Selected window is no longer available")
        }
    }
}

fn open_window_mode(
    mode: Mode,
    window: Window,
    cursor: bool,
    parts: &Parts,
    cancel: &AtomicBool,
) -> Result<Started, &'static str> {
    match mode {
        Mode::Screen(screen) => {
            let monitor = windows::Win32::Graphics::Gdi::HMONITOR(screen as *mut _);
            let mut flags = parts.flags();
            flags.pointer = cursor.then(|| cursor::Pointer::new(cursor::Target::Display(monitor)));
            duplication::start(monitor, flags)
                .map(Started::Duplication)
                .map_err(|refused| refused.0)
        }
        Mode::Window => {
            request_access(cancel)?;
            let mut flags = parts.flags();
            // Windows' own pointer is missing from games that present through independent
            // flip, so it's drawn into frames where Windows can be told not to draw it.
            if GraphicsCaptureApi::is_cursor_settings_supported().unwrap_or(false) {
                flags.pointer = cursor.then(|| {
                    cursor::Pointer::new(cursor::Target::Window(as_hwnd(window.as_raw_hwnd() as usize)))
                });
            }
            window::start(window.as_raw_hwnd() as usize, flags).map(Started::Window)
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
/// being played on it.
#[allow(unsafe_code)]
fn front_window_filling(monitor: usize) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetForegroundWindow};
    // SAFETY: reads which window is in front; none gives a null handle.
    let front = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    if front.is_invalid() {
        return None;
    }
    let front = front.0 as usize;
    (filled_screen(front) == Some(monitor)).then_some(front)
}

/// screen show the window and nothing else. (A borderless game alt-tabbed away from still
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


fn start_item<T: Item>(
    item: T,
    cursor: bool,
    mut flags: Flags,
    cancel: &AtomicBool,
) -> Result<CaptureControl<Handler, &'static str>, &'static str> {
    let Some((width, height)) = item.dimensions() else {
        return Err("Selected source dimensions are unavailable");
    };
    if width == 0 || height == 0 || width > MAX_SOURCE_WIDTH || height > MAX_SOURCE_HEIGHT {
        return Err("Selected source exceeds the capture limit");
    }
    // Windows 11 keeps a per-application consent; asking shows its prompt once and lists the app
    // in Settings. The answer isn't final (see `request_access`): the item and session below are.
    request_access(cancel)?;
    // The item conversion can still refuse the source (a protected window, for example).
    item.probe()?;
    // Windows' own pointer is missing from games that present through independent flip, so
    // the pointer is drawn into frames instead. Windows before the cursor setting always draw
    // it themselves, and a second pointer would cancel out the inverting text cursor.
    let cursor = if !GraphicsCaptureApi::is_cursor_settings_supported().unwrap_or(false) {
        CursorCaptureSettings::Default
    } else {
        flags.pointer = cursor.then(|| cursor::Pointer::new(item.pointer_target()));
        CursorCaptureSettings::WithoutCursor
    };
    // An unset interval lets Windows batch pointer-only updates away from the frame rate.
    let minimum_update =
        if GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false) {
            MinimumUpdateIntervalSettings::Custom(Duration::from_millis(1))
        } else {
            MinimumUpdateIntervalSettings::Default
        };
    let native = NativeSettings::new(
        item,
        cursor,
        // Hide the border where supported; older Windows must keep the system default.
        if GraphicsCaptureApi::is_border_settings_supported().unwrap_or(false) {
            DrawBorderSettings::WithoutBorder
        } else {
            DrawBorderSettings::Default
        },
        SecondaryWindowSettings::Default,
        minimum_update,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        flags,
    );
    Handler::start_free_threaded(native).map_err(|error| start_failure(&error))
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
        Some(RawFrame { width: width as u32, height: height as u32, stride: width as usize * 4, data })
    }
}

/// One still of a source: a screen as it shows, a window's first captured frame (within
/// half a second).
pub(crate) fn thumbnail(id: SourceId) -> Option<RawFrame> {
    if let SourceId::Display(id) = id {
        return screen_still(&find_monitor(id).ok()?);
    }
    let (send, frames) = std::sync::mpsc::sync_channel(1);
    let stop = Arc::new(AtomicBool::new(false));
    let flags = Flags {
        frames: send,
        recycle: None,
        stop: stop.clone(),
        pending: Arc::new(AtomicBool::new(false)),
        next_frame: Instant::now(),
        interval: Duration::from_millis(1),
        once: true,
        pointer: None,
    };
    let cancel = AtomicBool::new(false);
    let started = match id {
        SourceId::Display(_) => return None,
        SourceId::Window(id) => {
            request_access(&cancel).ok()?;
            let hwnd = find_window(id).ok()?.as_raw_hwnd() as usize;
            window::start(hwnd, flags).map(Started::Window)
        }
        SourceId::Camera(_) => return None,
    }
    .ok()?;
    let frame = frames.recv_timeout(Duration::from_millis(500)).ok();
    stop.store(true, Ordering::Release);
    started.stop();
    frame
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.audio.take();
        if let Some(started) = self.started.take() {
            started.stop();
        }
    }
}

/// `E_ACCESSDENIED`; Windows 11's "Screenshots and screen recording" privacy setting returns it.
const ACCESS_DENIED: u32 = 0x8007_0005;
/// Windows 11 blocks programmatic capture for applications the owner has not allowed.
const DENIED: &str = "Windows blocked screen capture for this app; allow it in Settings, Privacy & security, Screenshots and screen recording";
/// How often a pending consent wait checks whether the share was cancelled.
const CONSENT_POLL: Duration = Duration::from_millis(50);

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
    // SAFETY: WinRT activation needs an initialized apartment on this worker thread; an
    // already-initialized mode is harmless, since nothing here depends on the consent's answer.
    #[allow(unsafe_code)]
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        );
    }
    // Builds without the consent API report their decision through the capture item instead.
    if let Ok(operation) =
        GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Programmatic)
    {
        while operation.Status() == Ok(AsyncStatus::Started) {
            if stop.load(Ordering::Acquire) {
                return Err("Screen sharing was cancelled");
            }
            std::thread::sleep(CONSENT_POLL);
        }
    }
    let _ = ASKED.set(());
    Ok(())
}

/// The item conversion is the first place Windows reports the privacy decision.
fn capture_refusal(code: u32) -> &'static str {
    if code == ACCESS_DENIED {
        DENIED
    } else {
        "Screen capture could not be started"
    }
}

fn start_failure(
    error: &windows_capture::capture::GraphicsCaptureApiError<&'static str>,
) -> &'static str {
    use windows_capture::{capture::GraphicsCaptureApiError as Error, graphics_capture_api};
    match error {
        Error::GraphicsCaptureApiError(graphics_capture_api::Error::WindowsError(windows))
            if windows.code().0 as u32 == ACCESS_DENIED =>
        {
            DENIED
        }
        Error::DirectXError(_) => "The graphics driver could not start screen capture",
        Error::FailedToInitWinRT
        | Error::FailedToCreateDispatcherQueueController
        | Error::FailedToShutdownDispatcherQueue
        | Error::FailedToSetDispatcherQueueCompletedHandler
        | Error::FailedToRunMessageLoop
        | Error::FailedToStartCaptureThread
        | Error::FailedToJoinThread => "Windows could not start its screen-capture service",
        Error::ItemConvertFailed => "The selected screen or window cannot be captured",
        Error::GraphicsCaptureApiError(graphics_capture_api::Error::Unsupported) => {
            "Windows Graphics Capture is unavailable on this Windows build"
        }
        Error::GraphicsCaptureApiError(_) => "Windows refused to start screen capture",
        Error::NewHandlerError(_) | Error::FrameHandlerError(_) => {
            "Screen capture could not be started"
        }
    }
}

#[cfg(test)]
mod tests {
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
            next_frame: Instant::now(),
            interval: Duration::from_secs(1) / fps,
            once,
            pointer: None,
        };
        (flags, received, stop)
    }

    /// Desktop Duplication (Windows 10's way for a whole screen) against Windows Graphics
    /// Capture, on this PC's main screen (on Windows 10, Windows draws its capture border
    /// around it for a moment):
    /// `cargo test -p voice --lib -- --ignored --nocapture desktop_duplication`.
    #[test]
    #[ignore]
    fn desktop_duplication_matches_graphics_capture() {
        // Every screen, a turned one included, comes out as Windows Graphics Capture sees it.
        for monitor in Monitor::enumerate().unwrap() {
            duplication_matches(monitor);
        }
        let monitor = Monitor::primary().unwrap();
        let screen = windows::Win32::Graphics::Gdi::HMONITOR(monitor.as_raw_hmonitor());

        // A thumbnail: one picture, then the thread ends by itself.
        let (flags, received, _) = test_flags(true, 30);
        let duplication = duplication::start(screen, flags).map_err(|refused| refused.0).unwrap();
        assert!(received.recv_timeout(Duration::from_millis(500)).is_ok());
        let ending = Instant::now();
        drop(duplication);
        assert!(ending.elapsed() < Duration::from_millis(200));

        // A screen that can't be duplicated hands the flags back, and Windows Graphics
        // Capture shares with them instead.
        let (flags, received, _) = test_flags(true, 30);
        let gone = windows::Win32::Graphics::Gdi::HMONITOR(std::ptr::dangling_mut());
        let Err(refused) = duplication::start(gone, flags) else {
            panic!("a screen that doesn't exist was duplicated");
        };
        let (reason, flags) = *refused;
        assert_eq!(reason, "the screen is gone");
        let control = start_item(monitor, false, flags, &AtomicBool::new(false)).unwrap();
        assert!(received.recv_timeout(Duration::from_secs(1)).is_ok());
        let _ = control.stop();

        // A running share: pictures keep coming at the frame rate while the screen changes,
        // the pointer is drawn in, and stopping is quick.
        let (mut flags, received, stop) = test_flags(false, 30);
        flags.pointer = Some(cursor::Pointer::new(monitor.pointer_target()));
        let pending = flags.pending.clone();
        let duplication = duplication::start(screen, flags).map_err(|refused| refused.0).unwrap();
        let mut count = 0;
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            if received.recv_timeout(Duration::from_millis(50)).is_ok() {
                count += 1;
                pending.store(false, Ordering::Release);
            }
        }
        let stopping = Instant::now();
        drop(duplication);
        println!("{count} pictures in 2 s; stopped in {:?}", stopping.elapsed());
        assert!(count >= 1);
        assert!(stopping.elapsed() < Duration::from_millis(500));
        assert!(!stop.load(Ordering::Acquire), "the share ended by itself");
    }

    /// Desktop Duplication and Windows Graphics Capture of `monitor` at once give the same
    /// picture.
    fn duplication_matches(monitor: Monitor) {
        let screen = windows::Win32::Graphics::Gdi::HMONITOR(monitor.as_raw_hmonitor());
        // Both ways at once, compared frame by frame: whatever moves on the screen (a video, a
        // clock) differs between two pictures taken apart, so the closest pair counts.
        let differing = |a: &RawFrame, b: &RawFrame| {
            let n = (a.data.as_chunks::<4>().0.iter())
                .zip(b.data.as_chunks::<4>().0)
                .filter(|(x, y)| x[..3].iter().zip(&y[..3]).any(|(p, q)| p.abs_diff(*q) > 8))
                .count();
            n as f64 / f64::from(a.width * a.height)
        };
        let (flags, duplicated, _) = test_flags(false, 10);
        let duplicated_pending = flags.pending.clone();
        let started = Instant::now();
        let duplication = duplication::start(screen, flags).map_err(|refused| refused.0).unwrap();
        let (flags, captured, _) = test_flags(false, 10);
        let captured_pending = flags.pending.clone();
        let control = start_item(monitor, false, flags, &AtomicBool::new(false)).unwrap();
        let mut last_duplicated: Option<RawFrame> = None;
        let mut last_captured: Option<RawFrame> = None;
        let mut closest = f64::MAX;
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            let mut new = false;
            if let Ok(frame) = duplicated.recv_timeout(Duration::from_millis(5)) {
                if last_duplicated.is_none() {
                    println!("first duplicated picture after {:?}", started.elapsed());
                }
                last_duplicated = Some(frame);
                duplicated_pending.store(false, Ordering::Release);
                new = true;
            }
            if let Ok(frame) = captured.try_recv() {
                last_captured = Some(frame);
                captured_pending.store(false, Ordering::Release);
                new = true;
            }
            if let (true, Some(a), Some(b)) = (new, &last_duplicated, &last_captured) {
                assert_eq!((a.width, a.height), (b.width, b.height));
                closest = closest.min(differing(a, b));
            }
        }
        drop(duplication);
        let _ = control.stop();
        let picture = last_duplicated.expect("no duplicated picture");
        let size = (monitor.width().unwrap(), monitor.height().unwrap());
        assert_eq!((picture.width, picture.height), size);
        let lit = picture.data.as_chunks::<4>().0.iter().any(|p| p[..3] != [0, 0, 0]);
        assert!(lit, "a black picture");
        println!(
            "{}x{}: closest pair differs in {:.3}% of pixels",
            picture.width,
            picture.height,
            closest * 100.0
        );
        assert!(closest < 0.02, "the pictures differ in {:.1}% of pixels", closest * 100.0);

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
