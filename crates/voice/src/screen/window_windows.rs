//! One window through Windows Graphics Capture, as the earlier Discord Obsidian captured
//! one: what the window draws, games in full screen included, even with other windows over
//! it and nothing of those windows.
//!
//! Its Direct3D device is made on the graphics adapter driving the window's screen. A device
//! on the system's first adapter (what `windows-capture` makes) isn't the GPU drawing the game
//! on a PC with a second adapter or a virtual display driver (as game streaming hosts
//! install), and there games came out black or stuck on one picture.
//!
//! Each picture is copied on the GPU into one reused staging texture as it comes, and the
//! latest goes out when a frame is due. A window that changes size gets a frame pool at its
//! new size; one that's minimized (a game in full screen while another app has the focus)
//! gives no pictures, and the last one stays until it's back.
#![allow(unsafe_code)]

use super::Flags;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::sync_channel,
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
        Foundation::{HMODULE, HWND},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
                D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                ID3D11Texture2D,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
            },
            Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::Interface,
};

/// The highest GPU priority Direct3D lets a process ask for.
pub(super) const GPU_PRIORITY: i32 = 7;
/// Frames the pool keeps: one being read while the next is drawn.
const BUFFERS: i32 = 2;
/// How long [`Window::next`] waits for a picture, so that a stop is noticed soon.
const WAIT: Duration = Duration::from_millis(100);
/// The pause between checks for a new picture.
const POLL: Duration = Duration::from_millis(1);
/// The pause before capturing again after the capture stopped with its device.
const REOPEN_DELAY: Duration = Duration::from_millis(250);

/// Why the window's pictures stopped.
pub(super) enum Error {
    /// The capture stopped with its device (the screen turned off, the graphics driver
    /// reset): opened again, the last picture staying meanwhile.
    Lost,
    /// For good.
    Failed(&'static str),
}

/// A window being captured.
pub(super) struct Window {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// The size the pool's frames are made at.
    size: SizeInt32,
    /// A copy of the latest picture the processor can read, and its size.
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// The staging copy holds a picture not handed on yet.
    dirty: bool,
}

impl Window {
    /// Starts capturing the window `hwnd`. Windows draws no pointer into its pictures where
    /// it can be asked not to (the share draws its own).
    pub(super) fn open(hwnd: usize) -> Result<Self, &'static str> {
        let window = HWND(hwnd as *mut core::ffi::c_void);
        // SAFETY: Direct3D and WinRT calls on interfaces this function holds; every out
        // pointer is a local of the type the call writes, and a window that's gone fails
        // CreateForWindow.
        unsafe {
            let adapter = adapter_of(window).ok_or("no graphics adapter drives the window's screen")?;
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|_| "no Direct3D 11 device")?;
            let (Some(device), Some(context)) = (device, context) else {
                return Err("no Direct3D 11 device");
            };
            let dxgi: IDXGIDevice = device.cast().map_err(|_| "no DXGI device")?;
            // A game keeps the GPU busy; its copies of the window's pictures go first, as OBS
            // asks for its own.
            let _ = dxgi.SetGPUThreadPriority(GPU_PRIORITY);
            let winrt_device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .and_then(|inspectable| inspectable.cast())
                .map_err(|_| "no WinRT Direct3D device")?;
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .map_err(|_| "Windows Graphics Capture is unavailable on this Windows build")?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(window).map_err(|error| {
                super::capture_refusal(error.code().0 as u32)
            })?;
            let size = item.Size().map_err(|_| "the window's size is unavailable")?;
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
            .map_err(|_| "the window's frames could not be set up")?;
            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|_| "the window could not be captured")?;
            // Each is newer than window capture itself: Windows 11 draws no yellow border
            // without being asked, and 24H2 lets frames come faster than 60 a second. Older
            // Windows keeps its defaults.
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 });
            session
                .StartCapture()
                .map_err(|error| super::capture_refusal(error.code().0 as u32))?;
            Ok(Self {
                device,
                context,
                winrt_device,
                pool,
                session,
                size,
                staging: None,
                dirty: false,
            })
        }
    }

    /// Waits up to `wait` for the window to draw, copying the newest picture, and hands the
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
                let taken = self.take(&frame);
                let _ = frame.Close();
                if taken? {
                    self.dirty = true;
                }
            }
            if self.dirty && flags.due() {
                self.dirty = false;
                return self.deliver(flags).map(|()| true);
            }
            if Instant::now() >= deadline {
                // Frames stop coming, without an error, once the device is gone with the
                // screen.
                // SAFETY: a plain call on the device this capture holds.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    return Err(Error::Lost);
                }
                return Ok(false);
            }
            std::thread::sleep(POLL);
        }
    }

    /// Copies `frame`'s picture into the staging texture: whether it had one. A window that
    /// changed size gets a pool at its new size, and its picture comes with the next frame.
    fn take(&mut self, frame: &Direct3D11CaptureFrame) -> Result<bool, Error> {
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
                return Err(Error::Failed("the window's picture format is not BGRA"));
            }
            // Even sides, as codecs want; the pool's texture may be larger than the picture.
            let even = |value: i32, limit: u32| ((value.max(2) as u32) & !1).min(limit & !1).max(2);
            let (width, height) = (even(content.Width, desc.Width), even(content.Height, desc.Height));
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
                        .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                        .map_err(|_| Error::Lost)?;
                    let staging = staging.ok_or(Error::Lost)?;
                    self.staging = Some((staging.clone(), width, height));
                    staging
                }
            };
            let region = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width,
                bottom: height,
                back: 1,
            };
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &texture, 0, Some(&raw const region));
        }
        Ok(true)
    }

    /// Hands the staging picture on.
    fn deliver(&mut self, flags: &mut Flags) -> Result<(), Error> {
        let Some((staging, width, height)) = self.staging.clone() else {
            return Ok(());
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture is the processor-readable one made for this device.
        unsafe {
            self.context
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
        unsafe { self.context.Unmap(&staging, 0) };
        delivered.map_err(Error::Failed)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The graphics adapter driving the screen `window` is on (where it was before it was
/// minimized), or else the first one.
fn adapter_of(window: HWND) -> Option<IDXGIAdapter1> {
    // SAFETY: DXGI enumeration over interfaces this function holds.
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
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

/// A shared window being captured on a thread of its own; dropping it ends the thread.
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

/// Captures the window `hwnd` into `flags`' frames until it's gone or the capture is dropped.
pub(super) fn start(hwnd: usize, flags: Flags) -> Result<Capture, &'static str> {
    let quit = Arc::new(AtomicBool::new(false));
    let thread_quit = quit.clone();
    let (opened, outcome) = sync_channel(1);
    // The capture is made, used and closed on the thread that uses it.
    let thread = std::thread::Builder::new()
        .name("rustcord-window-capture".into())
        .spawn(move || {
            let mut flags = flags;
            let window = match Window::open(hwnd) {
                Ok(window) => window,
                Err(reason) => {
                    let _ = opened.send(Err(reason));
                    return;
                }
            };
            let _ = opened.send(Ok(()));
            run(window, hwnd, &mut flags, &thread_quit);
        })
        .map_err(|_| "no thread could be started")?;
    match outcome.recv() {
        Ok(Ok(())) => Ok(Capture {
            quit,
            thread: Some(thread),
        }),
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

/// Hands on pictures until stopped or the window is gone, capturing again whenever the
/// capture stops with its device.
fn run(mut window: Window, hwnd: usize, flags: &mut Flags, quit: &AtomicBool) {
    let stopped =
        |flags: &Flags| quit.load(Ordering::Acquire) || flags.stop.load(Ordering::Acquire);
    let mut checked = Instant::now();
    while !stopped(flags) {
        if checked.elapsed() >= WAIT {
            checked = Instant::now();
            if !super::window_exists(hwnd) {
                flags.stop.store(true, Ordering::Release);
                return;
            }
        }
        match window.next(flags, WAIT) {
            Ok(sent) => {
                if sent && flags.once {
                    return;
                }
            }
            Err(Error::Failed(reason)) => {
                log::warn!("Go Live: the window can't be shared any more ({reason})");
                flags.stop.store(true, Ordering::Release);
                return;
            }
            Err(Error::Lost) => {
                // A picture that didn't go out frees the encoder's slot for the next one.
                flags.pending.store(false, Ordering::Release);
                log::info!("Go Live: the window's capture stopped; starting it again");
                loop {
                    std::thread::sleep(REOPEN_DELAY);
                    if stopped(flags) {
                        return;
                    }
                    if !super::window_exists(hwnd) {
                        flags.stop.store(true, Ordering::Release);
                        return;
                    }
                    if let Ok(reopened) = Window::open(hwnd) {
                        window = reopened;
                        break;
                    }
                }
            }
        }
    }
}
