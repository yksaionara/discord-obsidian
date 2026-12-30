//! A screen or one window through Windows Graphics Capture, the way every share tries first:
//! what the screen shows, or what the window draws, even with other windows over it and
//! nothing of those windows.
//!
//! Its Direct3D device is made on the graphics adapter driving the source's screen (gpu_windows.rs).
//! A device on the system's first adapter isn't the GPU drawing the game on a PC with a second
//! adapter or a virtual display driver (as game streaming hosts install), and there games came
//! out black or stuck on one picture.
//!
//! Each picture is copied on the GPU into one reused texture as it comes, and the latest goes
//! out when a frame is due, converted on the GPU too; where that can't be, it's read back. A
//! source that changes size gets a frame pool at its new size; a window that's minimized (a
//! game in full screen while another app has the focus) gives no pictures, and the last one
//! stays until it's back.
#![allow(unsafe_code)]

use super::{
    Flags,
    gpu::{Device, Held},
};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
    mpsc::{RecvTimeoutError, sync_channel},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::{
    Foundation::TimeSpan,
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::{
                D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
            },
            Gdi::{
                GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            },
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::Interface,
};

/// Frames the pool keeps: one being read while the next is drawn.
const BUFFERS: i32 = 2;
/// How long [`Graphics::next`] waits for a picture, so that a stop is noticed soon.
const WAIT: Duration = Duration::from_millis(100);
/// The pause between checks for a new picture.
const POLL: Duration = Duration::from_millis(1);
/// The pause before capturing again after the capture stopped with its device.
const REOPEN_DELAY: Duration = Duration::from_millis(250);
/// How long Windows may take to answer; it takes well under a second. Its capture has hung for
/// good on some PCs, until they were restarted.
const ANSWER_WAIT: Duration = Duration::from_secs(4);
/// It isn't asked again this long after it gave no answer.
const HUNG_FOR: Duration = Duration::from_secs(30);
/// How many times in a row it may be refused then, before another way of capturing is left to
/// take over.
const REOPEN_TRIES: u32 = 8;

/// Why the source's pictures stopped.
pub(super) enum Error {
    /// The capture stopped with its device (the screen turned off, the graphics driver
    /// reset): opened again, the last picture staying meanwhile.
    Lost,
    /// For good.
    Failed(&'static str),
}

/// What's captured: a window (an `HWND`) or a whole screen (an `HMONITOR`), as a number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Source {
    Window(usize),
    Screen(usize),
}

impl Source {
    pub(super) fn exists(self) -> bool {
        match self {
            Self::Window(hwnd) => super::window_exists(hwnd),
            Self::Screen(monitor) => {
                let mut info =
                    MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                // SAFETY: writes into the sized local; a screen that's gone fails the call.
                unsafe { GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info) }.as_bool()
            }
        }
    }

    /// The screen it is, or is on (for a minimized window, where it was).
    fn monitor(self) -> HMONITOR {
        match self {
            // SAFETY: a window that's gone gives the nearest screen, or none.
            Self::Window(hwnd) => unsafe {
                MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST)
            },
            Self::Screen(monitor) => HMONITOR(monitor as *mut _),
        }
    }
}

/// A screen or window being captured.
pub(super) struct Graphics {
    device: Arc<Device>,
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// The size the pool's frames are made at.
    size: SizeInt32,
    /// The latest picture on the graphics card, on its way to the encoder.
    held: Option<Held>,
    /// Without that, a copy of it the processor can read, and its size.
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// The staging copy holds a picture not handed on yet.
    dirty: bool,
    /// Pictures Windows gave and pictures handed on since `counted`, for a log line every ten
    /// seconds.
    given: u32,
    handed: u32,
    counted: Instant,
}

impl Graphics {
    /// Starts capturing `source`. Windows draws no pointer into its pictures where it can be
    /// asked not to (the share draws its own).
    pub(super) fn open(source: Source) -> Result<Self, &'static str> {
        // SAFETY: Direct3D and WinRT calls on interfaces this function holds; every out
        // pointer is a local of the type the call writes, and a source that's gone fails
        // the call that makes its item.
        unsafe {
            let adapter = adapter_of(source.monitor())
                .ok_or("no graphics adapter drives the source's screen")?;
            let device = Device::on(&adapter)?;
            let dxgi: IDXGIDevice = device.device.cast().map_err(|_| "no DXGI device")?;
            let winrt_device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .and_then(|inspectable| inspectable.cast())
                .map_err(|_| "no WinRT Direct3D device")?;
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .map_err(|_| "Windows Graphics Capture is unavailable on this Windows build")?;
            let item: GraphicsCaptureItem = match source {
                Source::Window(hwnd) => interop.CreateForWindow(HWND(hwnd as *mut _)),
                Source::Screen(monitor) => interop.CreateForMonitor(HMONITOR(monitor as *mut _)),
            }
            .map_err(|error| super::capture_refusal("the source", error.code().0 as u32))?;
            let size = item.Size().map_err(|_| "the source's size is unavailable")?;
            let size = SizeInt32 {
                Width: size.Width.max(2),
                Height: size.Height.max(2),
            };
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                BUFFERS,
                size,
            )
            .map_err(|_| "the source's frames could not be set up")?;
            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|_| "the source could not be captured")?;
            // Each is newer than window capture itself: Windows 11 draws no yellow border
            // without being asked, and 24H2 lets frames come faster than 60 a second. Older
            // Windows keeps its defaults.
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 });
            session
                .StartCapture()
                .map_err(|error| super::capture_refusal("the start", error.code().0 as u32))?;
            Ok(Self {
                device,
                winrt_device,
                pool,
                session,
                size,
                held: None,
                staging: None,
                dirty: false,
                given: 0,
                handed: 0,
                counted: Instant::now(),
            })
        }
    }

    /// Waits up to `wait` for the source to draw, copying the newest picture, and hands the
    /// latest one on when a frame is due: `true` once one went out.
    pub(super) fn next(&mut self, flags: &mut Flags, wait: Duration) -> Result<bool, Error> {
        let deadline = Instant::now() + wait;
        loop {
            let mut newest = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                if let Some(older) = newest.replace(frame) {
                    let _ = older.Close();
                }
            }
            if let Some(frame) = newest {
                let taken = self.take(&frame, flags);
                let _ = frame.Close();
                if taken? {
                    self.dirty = true;
                    self.given += 1;
                    flags.arrived.fetch_add(1, Ordering::Relaxed);
                }
            }
            // Windows gives no picture for a pointer moving over a still source: the last one
            // goes out again with the pointer where it is now.
            if !self.dirty && (self.held.is_some() || self.staging.is_some()) {
                self.dirty = flags.pointer_moved();
            }
            if self.dirty && flags.due() {
                self.dirty = false;
                self.handed += 1;
                self.count();
                return self.deliver(flags).map(|()| true);
            }
            if Instant::now() >= deadline {
                // Frames stop coming, without an error, once the device is gone with the
                // screen.
                // SAFETY: a plain call on the device this capture holds.
                if unsafe { self.device.device.GetDeviceRemovedReason() }.is_err() {
                    return Err(Error::Lost);
                }
                return Ok(false);
            }
            std::thread::sleep(POLL);
        }
    }

    fn count(&mut self) {
        let seconds = self.counted.elapsed().as_secs_f64();
        if seconds < 10.0 {
            return;
        }
        log::info!(
            "Go Live: Windows Graphics Capture gave {:.0} pictures a second, {:.0} went on, {}",
            f64::from(self.given) / seconds,
            f64::from(self.handed) / seconds,
            if self.held.is_some() { "kept on the graphics card" } else { "read back" },
        );
        (self.given, self.handed, self.counted) = (0, 0, Instant::now());
    }

    /// Copies `frame`'s picture into this capture's texture: whether it had one. A source that
    /// changed size gets a pool at its new size, and its picture comes with the next frame.
    fn take(&mut self, frame: &Direct3D11CaptureFrame, flags: &mut Flags) -> Result<bool, Error> {
        let content = frame.ContentSize().map_err(|_| Error::Lost)?;
        if content.Width <= 0 || content.Height <= 0 {
            return Ok(false);
        }
        if (content.Width, content.Height) != (self.size.Width, self.size.Height) {
            self.size = content;
            self.pool
                .Recreate(
                    &self.winrt_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    BUFFERS,
                    content,
                )
                .map_err(|_| Error::Lost)?;
            return Ok(false);
        }
        // SAFETY: Direct3D calls on textures of this capture's device; every out pointer is a
        // local of the type the call writes.
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess =
                frame.Surface().and_then(|surface| surface.cast()).map_err(|_| Error::Lost)?;
            let texture: ID3D11Texture2D = access.GetInterface().map_err(|_| Error::Lost)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(Error::Failed("the picture format is not BGRA"));
            }
            // Even sides, as codecs want; the pool's texture may be larger than the picture.
            let even = |value: i32, limit: u32| ((value.max(2) as u32) & !1).min(limit & !1).max(2);
            let (width, height) = (even(content.Width, desc.Width), even(content.Height, desc.Height));
            let region = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width,
                bottom: height,
                back: 1,
            };
            if Held::take(&mut self.held, &self.device, flags, &texture, (width, height)) {
                self.staging = None;
                return Ok(true);
            }
            let staging = match &self.staging {
                Some((staging, w, h)) if (*w, *h) == (width, height) => staging.clone(),
                _ => {
                    let staging_desc = D3D11_TEXTURE2D_DESC {
                        Width: width,
                        Height: height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut staging = None;
                    // (A device gone with a driver reset fails here too: opened again.)
                    self.device
                        .device
                        .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                        .map_err(|_| Error::Lost)?;
                    let staging = staging.ok_or(Error::Lost)?;
                    self.staging = Some((staging.clone(), width, height));
                    staging
                }
            };
            self.device
                .context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &texture, 0, Some(&raw const region));
        }
        Ok(true)
    }

    /// Hands the latest picture on.
    fn deliver(&mut self, flags: &mut Flags) -> Result<(), Error> {
        if let Some(held) = &mut self.held {
            return if held.deliver(flags, 0) { Ok(()) } else { Err(Error::Lost) };
        }
        let Some((staging, width, height)) = self.staging.clone() else {
            return Ok(());
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture is the processor-readable one made for this device.
        unsafe {
            self.device
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|_| Error::Lost)?;
        let stride = mapped.RowPitch as usize;
        // SAFETY: a mapped texture's memory holds `RowPitch` bytes for each of its rows, and
        // stays mapped until the Unmap below.
        let picture =
            unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * height as usize) };
        let delivered = flags.deliver(picture, stride, width, height);
        // SAFETY: mapped above.
        unsafe { self.device.context.Unmap(&staging, 0) };
        delivered.map_err(Error::Failed)
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The graphics adapter driving the screen `monitor`, or else the first one.
fn adapter_of(monitor: HMONITOR) -> Option<IDXGIAdapter1> {
    // SAFETY: DXGI enumeration over interfaces this function holds.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            adapter_index += 1;
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                output_index += 1;
                if output.GetDesc().is_ok_and(|desc| desc.Monitor == monitor) {
                    return Some(adapter);
                }
            }
        }
        factory.EnumAdapters1(0).ok()
    }
}

/// A source being captured on a thread of its own; dropping it ends the thread.
pub(super) struct Capture {
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Captures `source` into `flags`' frames until it's gone or the capture is dropped.
pub(super) fn start(source: Source, flags: Flags) -> Result<Capture, &'static str> {
    const HUNG: &str = "Windows' screen capture isn't responding";
    static HUNG_AT: Mutex<Option<Instant>> = Mutex::new(None);
    let hung = || HUNG_AT.lock().unwrap_or_else(PoisonError::into_inner);
    if hung().is_some_and(|at| at.elapsed() < HUNG_FOR) {
        return Err(HUNG);
    }
    let quit = Arc::new(AtomicBool::new(false));
    let thread_quit = quit.clone();
    let (opened, outcome) = sync_channel(1);
    // The capture is made, used and closed on the thread that uses it.
    let thread = std::thread::Builder::new()
        .name("obsidian-graphics-capture".into())
        .spawn(move || {
            let mut flags = flags;
            let graphics = match Graphics::open(source) {
                Ok(graphics) => graphics,
                Err(reason) => {
                    let _ = opened.send(Err(reason));
                    return;
                }
            };
            // (Nobody waits for it any more when Windows took too long.)
            if opened.send(Ok(())).is_ok() {
                run(graphics, source, &mut flags, &thread_quit);
            }
        })
        .map_err(|_| "no thread could be started")?;
    match outcome.recv_timeout(ANSWER_WAIT) {
        Err(RecvTimeoutError::Timeout) => {
            // The thread stays behind in Windows' call, and ends if that ever returns.
            quit.store(true, Ordering::Release);
            *hung() = Some(Instant::now());
            Err(HUNG)
        }
        Ok(Ok(())) => Ok(Capture {
            quit,
            thread: Some(thread),
        }),
        Ok(Err(reason)) => {
            let _ = thread.join();
            Err(reason)
        }
        Err(RecvTimeoutError::Disconnected) => {
            let _ = thread.join();
            Err("Selected source is no longer available")
        }
    }
}

/// Hands on pictures until stopped or the source is gone, capturing again whenever the
/// capture stops with its device.
fn run(mut graphics: Graphics, source: Source, flags: &mut Flags, quit: &AtomicBool) {
    let stopped =
        |flags: &Flags| quit.load(Ordering::Acquire) || flags.stop.load(Ordering::Acquire);
    let mut checked = Instant::now();
    while !stopped(flags) {
        if checked.elapsed() >= WAIT {
            checked = Instant::now();
            if !source.exists() {
                flags.stop.store(true, Ordering::Release);
                return;
            }
        }
        match graphics.next(flags, WAIT) {
            Ok(sent) => {
                if sent && flags.once {
                    return;
                }
            }
            Err(Error::Failed(reason)) => {
                log::warn!("Go Live: the source can't be captured any more ({reason})");
                flags.stop.store(true, Ordering::Release);
                return;
            }
            Err(Error::Lost) => {
                // A picture that didn't go out frees the encoder's slot for the next one.
                flags.pending.store(false, Ordering::Release);
                log::info!("Go Live: the capture stopped; starting it again");
                let mut tries = 0;
                loop {
                    std::thread::sleep(REOPEN_DELAY);
                    if stopped(flags) {
                        return;
                    }
                    if !source.exists() {
                        flags.stop.store(true, Ordering::Release);
                        return;
                    }
                    match Graphics::open(source) {
                        Ok(reopened) => {
                            graphics = reopened;
                            break;
                        }
                        Err(reason) => {
                            tries += 1;
                            if tries >= REOPEN_TRIES {
                                log::info!("Go Live: the capture can't be started again ({reason})");
                                flags.stop.store(true, Ordering::Release);
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}
