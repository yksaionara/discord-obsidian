//! A whole screen through DXGI Desktop Duplication: every shared screen, and a shared window
//! while it fills its screen in front (a game being played).
//!
//! It is what WebRTC's screen capturer (Discord's client), OBS's display capture and the
//! earlier Discord Obsidian use. It keeps seeing a game in full screen, exclusive or
//! borderless, anti-cheat-protected ones included, where Windows Graphics Capture of a
//! screen gets no new pictures once the game takes the display over; it gives every frame
//! the screen shows (360 fps on a 360 Hz screen), and draws no border. Where it can't be used
//! (a screen turned to portrait, a refusal), Windows Graphics Capture shares the screen.
//!
//! While Windows keeps taking the screen away (a game in full screen that bypasses the
//! desktop), the game's window itself is captured meanwhile (window_windows.rs), so the share
//! shows the game rather than the last desktop picture.
#![allow(unsafe_code)]

use super::Flags;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::sync_channel,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{E_ACCESSDENIED, HMODULE},
    Graphics::{
        Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
        Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
            D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        },
        Dxgi::{
            Common::{
                DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY,
                DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
            },
            CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
            DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
            IDXGIResource,
        },
        Gdi::HMONITOR,
    },
};
use windows::core::Interface;

/// How long one wait for a new picture lasts, so that a stop is noticed soon.
const WAIT_MS: u32 = 100;
/// The pause before opening the screen again after Windows took it away.
const REOPEN_DELAY: Duration = Duration::from_millis(250);
/// Losses in a row before the window filling the screen is captured meanwhile.
const STAND_IN_AFTER: u32 = 3;
/// How often the screen is tried again while the game's window stands in for it.
const STAND_IN_RETRY: Duration = Duration::from_secs(2);
/// How long a screen with a game in front may give no picture before the game's window is
/// captured instead (a game renders continuously; a still desktop doesn't count).
const QUIET_GAME: Duration = Duration::from_secs(1);
/// As long for a screen opened again while the game's window stands in.
const QUIET_RETRY: Duration = Duration::from_millis(200);
/// How many times, [`OPEN_RETRY`] apart, a share's start asks a screen that refuses: a screen
/// between modes refuses for a moment, as one does while a game in full screen takes it.
const OPEN_TRIES: u32 = 20;
const OPEN_RETRY: Duration = Duration::from_millis(100);

/// Why the screen can't be duplicated (now).
enum Error {
    /// Windows took it away: the display mode changed (a game in full screen taking the
    /// screen or handing it back), the secure desktop (a UAC prompt, Ctrl+Alt+Del) is up,
    /// the graphics driver reset. The last picture stays while it's opened again.
    Lost,
    /// For good: the screen is turned, its pictures can't be read, or Windows refuses.
    Failed(&'static str),
}

/// Why a screen couldn't be duplicated, with the flags for Windows Graphics Capture.
pub(super) type Refused = (&'static str, Flags);

/// A screen being duplicated on a thread of its own; dropping it ends the thread.
pub(super) struct Duplication {
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Duplication {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Duplicate `monitor` into `flags`' frames. When it can't be, the flags come back with the
/// reason, for Windows Graphics Capture to use instead.
pub(super) fn start(monitor: HMONITOR, flags: Flags) -> Result<Duplication, Box<Refused>> {
    let quit = Arc::new(AtomicBool::new(false));
    let (opened, outcome) = sync_channel(1);
    let (hand_over, handed) = sync_channel::<Flags>(1);
    // (As a number: the handle only names the screen, and the thread must be sendable.)
    let screen_id = monitor.0 as usize;
    let thread_quit = quit.clone();
    // The screen is opened on the thread that uses it (Direct3D objects stay on one thread);
    // the flags follow once it's open, so a refusal leaves them here.
    let spawned = std::thread::Builder::new()
        .name("rustcord-screen-duplication".into())
        .spawn(move || {
            let monitor = HMONITOR(screen_id as *mut _);
            let mut tries = 1;
            let screen = loop {
                match Screen::open(monitor) {
                    Ok(screen) => break screen,
                    Err(error) if tries < OPEN_TRIES && !thread_quit.load(Ordering::Acquire) => {
                        tries += 1;
                        log::debug!("Go Live: the screen isn't ready to duplicate yet ({})", error.reason());
                        std::thread::sleep(OPEN_RETRY);
                    }
                    Err(error) => {
                        let _ = opened.send(Err(error.reason()));
                        return;
                    }
                }
            };
            let _ = opened.send(Ok(()));
            if let Ok(mut flags) = handed.recv() {
                run(screen, monitor, &mut flags, &thread_quit);
            }
        });
    let Ok(thread) = spawned else {
        return Err(Box::new(("no thread could be started", flags)));
    };
    let refused = match outcome.recv() {
        Ok(Ok(())) => match hand_over.send(flags) {
            Ok(()) => {
                return Ok(Duplication {
                    quit,
                    thread: Some(thread),
                });
            }
            Err(returned) => ("the duplication thread ended", returned.0),
        },
        Ok(Err(reason)) => (reason, flags),
        Err(_) => ("the duplication thread ended", flags),
    };
    let _ = thread.join();
    Err(Box::new(refused))
}

impl Error {
    fn reason(&self) -> &'static str {
        match self {
            Error::Lost => "the screen is not available right now",
            Error::Failed(reason) => reason,
        }
    }
}

/// Hands on pictures until stopped, opening the screen again whenever Windows takes it away
/// (as the earlier Discord Obsidian did: the last picture stays meanwhile, however long it
/// takes). Only a failure of the picture itself ends the share.
///
/// A game in full screen can keep taking the screen away the moment it's opened again, three
/// or four times a second; after [`STAND_IN_AFTER`] such losses without a picture between,
/// the window filling the screen in front is captured instead, and the screen is only tried
/// again every [`STAND_IN_RETRY`].
fn run(screen: Screen, monitor: HMONITOR, flags: &mut Flags, quit: &AtomicBool) {
    let stopped =
        |flags: &Flags| quit.load(Ordering::Acquire) || flags.stop.load(Ordering::Acquire);
    let mut screen = Some(screen);
    // Times in a row the screen was lost or refused, without a picture between.
    let mut losses = 0u32;
    let mut stand_in: Option<super::window::Window> = None;
    let mut retry_at = Instant::now();
    // When the screen last gave a picture, or was opened.
    let mut last_picture = Instant::now();
    while !stopped(flags) {
        if let Some(current) = &mut screen {
            match current.next(flags) {
                Ok(true) => {
                    if losses > 0 {
                        log::info!("Go Live: the screen is back");
                    }
                    losses = 0;
                    stand_in = None;
                    last_picture = Instant::now();
                    if flags.once {
                        return;
                    }
                }
                // No picture for a while: a game that bypasses the desktop shows nothing on
                // it, without Windows saying so. Its window is captured instead.
                Ok(false) => {
                    // With the game's window standing in, a screen opened again to see whether
                    // it's back gets a moment, not a second of the share stalling.
                    let quiet = if stand_in.is_some() { QUIET_RETRY } else { QUIET_GAME };
                    if last_picture.elapsed() >= quiet
                        && (stand_in.is_some()
                            || super::front_window_filling(monitor.0 as usize).is_some())
                    {
                        if stand_in.is_none() {
                            log::info!("Go Live: the screen shows nothing new while a game is in front");
                        }
                        screen = None;
                        losses = losses.max(STAND_IN_AFTER);
                        retry_at = Instant::now() + STAND_IN_RETRY;
                    }
                }
                Err(Error::Failed(reason)) => {
                    log::warn!("Go Live: the screen can't be shared any more ({reason})");
                    flags.stop.store(true, Ordering::Release);
                    return;
                }
                Err(Error::Lost) => {
                    screen = None;
                    // A picture that didn't go out frees the encoder's slot for the next one.
                    flags.pending.store(false, Ordering::Release);
                    losses += 1;
                    if losses == 1 {
                        log::info!("Go Live: Windows took the screen away; opening it again");
                    }
                    retry_at = Instant::now() + retry_delay(stand_in.is_some());
                }
            }
            continue;
        }
        if stand_in.is_none() && losses >= STAND_IN_AFTER {
            if let Some(hwnd) = super::front_window_filling(monitor.0 as usize) {
                match super::window::Window::open(hwnd) {
                    Ok(window) => {
                        log::info!(
                            "Go Live: Windows keeps taking the screen away; capturing the game in front instead"
                        );
                        stand_in = Some(window);
                        retry_at = Instant::now() + STAND_IN_RETRY;
                    }
                    Err(reason) => {
                        if losses == STAND_IN_AFTER {
                            log::info!("Go Live: the game in front can't be captured either ({reason})");
                        }
                    }
                }
            }
        }
        let left = retry_at.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            match &mut stand_in {
                Some(window) => {
                    if window.next(flags, left.min(Duration::from_millis(u64::from(WAIT_MS)))).is_err() {
                        flags.pending.store(false, Ordering::Release);
                        stand_in = None;
                    }
                }
                None => std::thread::sleep(left.min(Duration::from_millis(u64::from(WAIT_MS)))),
            }
            continue;
        }
        match Screen::open(monitor) {
            Ok(reopened) => {
                screen = Some(reopened);
                last_picture = Instant::now();
            }
            Err(error) => {
                losses += 1;
                if losses == 2 {
                    log::info!("Go Live: the screen isn't back yet ({})", error.reason());
                }
                retry_at = Instant::now() + retry_delay(stand_in.is_some());
            }
        }
    }
}

/// How long until the screen is opened again: soon, unless a stand-in is showing the game.
fn retry_delay(standing_in: bool) -> Duration {
    if standing_in { STAND_IN_RETRY } else { REOPEN_DELAY }
}

/// One screen's duplication and the Direct3D device it copies pictures with.
struct Screen {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// A copy of the picture the processor can read, remade when the size changes.
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// The staging copy holds a picture not handed on yet (it came before a frame was due).
    dirty: bool,
}

impl Screen {
    fn open(monitor: HMONITOR) -> Result<Self, Error> {
        // SAFETY: DXGI and Direct3D 11 calls on interfaces this function holds; every out
        // pointer is a local of the type the call writes.
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|_| Error::Failed("DXGI is unavailable"))?;
            let mut adapter_index = 0;
            // Each graphics adapter's screens; the end of the list means the screen is gone.
            while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
                adapter_index += 1;
                let mut output_index = 0;
                while let Ok(output) = adapter.EnumOutputs(output_index) {
                    output_index += 1;
                    let Ok(desc) = output.GetDesc() else { continue };
                    if desc.Monitor != monitor {
                        continue;
                    }
                    // A turned screen's picture comes out unturned.
                    if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                        && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED
                    {
                        return Err(Error::Failed("the screen is turned"));
                    }
                    // On the adapter that drives the screen: Windows refuses any other.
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
                    .map_err(|_| Error::Failed("no Direct3D 11 device"))?;
                    let (Some(device), Some(context)) = (device, context) else {
                        return Err(Error::Failed("no Direct3D 11 device"));
                    };
                    // A game keeps the GPU busy; the copies of the screen's pictures go first,
                    // as OBS asks for its own.
                    if let Ok(dxgi) = device.cast::<IDXGIDevice>() {
                        let _ = dxgi.SetGPUThreadPriority(super::window::GPU_PRIORITY);
                    }
                    let output: IDXGIOutput1 = output
                        .cast()
                        .map_err(|_| Error::Failed("Desktop Duplication is unavailable"))?;
                    let duplication = output.DuplicateOutput(&device).map_err(|error| {
                        // Once per kind of refusal, so the log says what Windows answered.
                        static LAST: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
                        if LAST.swap(error.code().0, Ordering::Relaxed) != error.code().0 {
                            log::info!("Go Live: Windows refused to duplicate the screen ({error})");
                        }
                        // The secure desktop is up, or another switch is under way.
                        if error.code() == E_ACCESSDENIED || error.code() == DXGI_ERROR_ACCESS_LOST
                        {
                            Error::Lost
                        } else {
                            Error::Failed("Windows refused to duplicate the screen")
                        }
                    })?;
                    return Ok(Self {
                        device,
                        context,
                        duplication,
                        staging: None,
                        dirty: false,
                    });
                }
            }
            Err(Error::Failed("the screen is gone"))
        }
    }

    /// Waits a moment for a new picture and hands on the latest one when a frame is due.
    /// Each new picture is copied (on the GPU) as it comes, so one that came just before a
    /// frame was due still goes out then, not only once the screen changes again. `true`
    /// once a frame went out.
    fn next(&mut self, flags: &mut Flags) -> Result<bool, Error> {
        // With a picture waiting, only until it's due.
        let wait = if self.dirty {
            let until = flags.next_frame.saturating_duration_since(std::time::Instant::now());
            (until.as_millis() as u32).clamp(2, WAIT_MS)
        } else {
            WAIT_MS
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: both out pointers are locals of the types the call writes.
        match unsafe { self.duplication.AcquireNextFrame(wait, &mut info, &mut resource) } {
            Ok(()) => {
                let copied = self.copy(resource);
                // SAFETY: a picture was acquired above; it goes back as soon as it is copied.
                let released = unsafe { self.duplication.ReleaseFrame() };
                copied?;
                if released.is_err() {
                    return Err(Error::Lost);
                }
                self.dirty = true;
            }
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if !self.dirty {
                    return Ok(false);
                }
            }
            // Any failure of the screen's own (lost, a mode change, a driver reset): open it
            // again, keeping the last picture.
            Err(error) => {
                if error.code() != DXGI_ERROR_ACCESS_LOST {
                    log::debug!("Go Live: the screen's duplication stopped ({error})");
                }
                return Err(Error::Lost);
            }
        }
        if !flags.due() {
            return Ok(false);
        }
        self.dirty = false;
        let Some((staging, width, height)) = self.staging.clone() else {
            return Ok(false);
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
        let picture = unsafe {
            std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * height as usize)
        };
        let delivered = flags.deliver(picture, stride, width, height);
        // SAFETY: mapped above.
        unsafe { self.context.Unmap(&staging, 0) };
        delivered.map(|()| true).map_err(Error::Failed)
    }

    /// Copies the acquired picture into the staging texture; its size comes with it.
    fn copy(
        &mut self,
        resource: Option<IDXGIResource>,
    ) -> Result<(ID3D11Texture2D, u32, u32), Error> {
        let picture: ID3D11Texture2D = resource
            .and_then(|resource| resource.cast().ok())
            .ok_or(Error::Lost)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is the description type the call fills in.
        unsafe { picture.GetDesc(&mut desc) };
        // Desktop Duplication always hands out 8-bit BGRA, whatever the display mode.
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(Error::Failed("the screen's picture format is not BGRA"));
        }
        let (width, height) = (desc.Width, desc.Height);
        let staging = match &self.staging {
            Some((texture, w, h)) if (*w, *h) == (width, height) => texture.clone(),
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
                let mut texture = None;
                // SAFETY: a valid description and a local for the new texture.
                unsafe {
                    self.device
                        .CreateTexture2D(&staging_desc, None, Some(&mut texture))
                }
                // (A device gone with a driver reset fails here too: opened again.)
                .map_err(|_| Error::Lost)?;
                let texture = texture.ok_or(Error::Lost)?;
                self.staging = Some((texture.clone(), width, height));
                texture
            }
        };
        // SAFETY: two textures of the same size and format on this device.
        unsafe { self.context.CopyResource(&staging, &picture) };
        Ok((staging, width, height))
    }
}
