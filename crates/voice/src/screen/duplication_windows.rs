//! A whole screen through DXGI Desktop Duplication: every shared screen, and a shared window
//! while it fills its screen in front (a game being played).
//!
//! It is what WebRTC's screen capturer (Discord's client), OBS's display capture and the
//! earlier Discord Obsidian use. It keeps seeing a game in full screen, exclusive or
//! borderless, anti-cheat-protected ones included, where Windows Graphics Capture of a
//! screen gets no new pictures once the game takes the display over; it gives every frame
//! the screen shows (360 fps on a 360 Hz screen), and draws no border. A screen turned to
//! portrait comes out of it unturned, and is turned back here. Where it can't be used (a
//! refusal), Windows Graphics Capture shares the screen.
//!
//! It always hands over 8-bit BGRA. A screen in HDR (Windows' "Use HDR", or a game in full
//! screen showing HDR) comes in half floats and is turned into SDR on the graphics card
//! (hdr_windows.rs); a picture in any other format is treated as the screen being taken away,
//! never as the end of the share.
//!
//! The screen is found by its name (`\\.\DISPLAY1`), as the earlier Discord Obsidian did:
//! its monitor handle changes when a game in full screen changes its mode.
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
            D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_FLAG_DO_NOT_WAIT,
            D3D11_MAP_READ,
            D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        },
        Dxgi::{
            Common::{
                DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE90,
                DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
            },
            CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_ERROR_WAS_STILL_DRAWING,
            DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
            IDXGIResource,
        },
        Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO, MONITORINFOEXW},
    },
};
use windows::core::Interface;

/// How long one wait for a new picture lasts, so that a stop is noticed soon.
const WAIT_MS: u32 = 100;
/// The pause before opening the screen again after Windows took it away, and the longest
/// while it stays away (the earlier Discord Obsidian's).
const REOPEN_FIRST: Duration = Duration::from_millis(50);
const REOPEN_MOST: Duration = Duration::from_secs(1);
/// How long a look at the screen lasts while the game's window stands in for it.
const STAND_IN_GLANCE_MS: u32 = 2;
/// Losses in a row before the window filling the screen is captured meanwhile.
const STAND_IN_AFTER: u32 = 3;
/// How often the screen is tried again while the game's window stands in for it.
const STAND_IN_RETRY: Duration = Duration::from_secs(2);
/// How long a screen with a game in front may give no picture before the game's window is
/// captured instead (a game renders continuously; a still desktop doesn't count).
const QUIET_GAME: Duration = Duration::from_secs(1);
/// How many times, [`OPEN_RETRY`] apart, a share's start asks a screen that refuses: a screen
/// between modes refuses for a moment, as one does while a game in full screen takes it.
const OPEN_TRIES: u32 = 20;
const OPEN_RETRY: Duration = Duration::from_millis(100);

/// Why the screen can't be duplicated (now).
enum Error {
    /// Windows took it away: the display mode changed (a game in full screen taking the
    /// screen or handing it back), the secure desktop (a UAC prompt, Ctrl+Alt+Del) is up,
    /// the graphics driver reset, a picture came in a format other than BGRA. The last
    /// picture stays while it's opened again.
    Lost,
    /// For good: its pictures can't be read, or Windows refuses.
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
            let target = Target { monitor, name: screen_name(monitor) };
            let mut tries = 1;
            let screen = loop {
                match Screen::open(&target) {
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
                run(screen, target, &mut flags, &thread_quit);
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

/// Hands on pictures until stopped, opening the screen again whenever Windows takes it away,
/// as the earlier Discord Obsidian did: soon at first ([`REOPEN_FIRST`]), less often while it
/// stays away (up to [`REOPEN_MOST`]), the last picture staying meanwhile. Only a failure of
/// the picture itself ends the share.
///
/// A game in full screen can keep taking the screen away the moment it's opened again, or
/// leave it without new pictures without Windows saying so. After [`STAND_IN_AFTER`] losses
/// without a picture between, or a second without one while a game fills the screen in front,
/// the game's window is captured meanwhile. The screen is still tried in the background (every
/// [`STAND_IN_RETRY`]) while the window goes on being shared, and takes over again with its
/// first picture: the share never stops to look.
fn run(screen: Screen, mut target: Target, flags: &mut Flags, quit: &AtomicBool) {
    let stopped =
        |flags: &Flags| quit.load(Ordering::Acquire) || flags.stop.load(Ordering::Acquire);
    let mut screen = Some(screen);
    // Times in a row the screen was lost or refused, without a picture between.
    let mut losses = 0u32;
    let mut backoff = REOPEN_FIRST;
    let mut stand_in: Option<super::window::Window> = None;
    let mut retry_at = Instant::now();
    // When the screen last gave a picture, or was opened.
    let mut last_picture = Instant::now();
    while !stopped(flags) {
        if let Some(current) = &mut screen {
            // With the game's window standing in, only a glance at the screen between its
            // pictures.
            let wait = if stand_in.is_some() { STAND_IN_GLANCE_MS } else { WAIT_MS };
            match current.next(flags, wait, stand_in.is_some()) {
                Ok(true) => {
                    if losses > 0 || stand_in.is_some() {
                        log::info!("Go Live: the screen is back");
                    }
                    losses = 0;
                    backoff = REOPEN_FIRST;
                    stand_in = None;
                    last_picture = Instant::now();
                    if flags.once {
                        return;
                    }
                }
                // No picture for a while: a game that bypasses the desktop shows nothing on
                // it, without Windows saying so. Its window is captured meanwhile, the screen
                // staying open for its next picture.
                Ok(false) => {
                    if stand_in.is_none()
                        && last_picture.elapsed() >= QUIET_GAME
                        && let Some(hwnd) = super::front_window_filling(target.monitor.0 as usize)
                    {
                        log::info!("Go Live: the screen shows nothing new while a game is in front");
                        stand_in = open_stand_in(hwnd);
                        // Not again for a while if the window can't be captured either.
                        last_picture = Instant::now();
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
                    retry_at = Instant::now() + retry_delay(stand_in.is_some(), &mut backoff);
                }
            }
        }
        if screen.is_none()
            && stand_in.is_none()
            && losses >= STAND_IN_AFTER
            && let Some(hwnd) = super::front_window_filling(target.monitor.0 as usize)
        {
            log::info!("Go Live: Windows keeps taking the screen away; capturing the game in front meanwhile");
            stand_in = open_stand_in(hwnd);
            retry_at = Instant::now() + STAND_IN_RETRY;
        }
        if let Some(window) = &mut stand_in {
            // Waits for the window's next picture: briefly while the screen is open too, else
            // until the screen is tried again.
            let wait = if screen.is_some() {
                Duration::from_millis(u64::from(STAND_IN_GLANCE_MS))
            } else {
                retry_at.saturating_duration_since(Instant::now()).min(Duration::from_millis(u64::from(WAIT_MS)))
            };
            if window.next(flags, wait).is_err() {
                flags.pending.store(false, Ordering::Release);
                stand_in = None;
            }
        }
        if screen.is_some() {
            continue;
        }
        let left = retry_at.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            if stand_in.is_none() {
                std::thread::sleep(left.min(Duration::from_millis(u64::from(WAIT_MS))));
            }
            continue;
        }
        match Screen::open(&target) {
            Ok(reopened) => {
                // The handle it has now, for finding the game in front of it.
                target.monitor = reopened.monitor;
                screen = Some(reopened);
                last_picture = Instant::now();
            }
            Err(error) => {
                losses += 1;
                if losses == 2 {
                    log::info!("Go Live: the screen isn't back yet ({})", error.reason());
                }
                retry_at = Instant::now() + retry_delay(stand_in.is_some(), &mut backoff);
            }
        }
    }
}

/// The game window `hwnd` captured while the screen can't be, if Windows lets it be.
fn open_stand_in(hwnd: usize) -> Option<super::window::Window> {
    super::window::Window::open(hwnd)
        .inspect_err(|reason| log::info!("Go Live: the game in front can't be captured either ({reason})"))
        .ok()
}

/// How long until the screen is tried again: every [`STAND_IN_RETRY`] while the game's window
/// stands in, else soon, then less often while it stays away.
fn retry_delay(standing_in: bool, backoff: &mut Duration) -> Duration {
    if standing_in {
        return STAND_IN_RETRY;
    }
    let delay = *backoff;
    *backoff = (*backoff * 2).min(REOPEN_MOST);
    delay
}

/// The screen being shared: by name, or by its handle while it has no name.
struct Target {
    monitor: HMONITOR,
    name: Option<[u16; 32]>,
}

/// A screen's name (`\\.\DISPLAY1`), which stays while its handle changes.
fn screen_name(monitor: HMONITOR) -> Option<[u16; 32]> {
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO { cbSize: size_of::<MONITORINFOEXW>() as u32, ..Default::default() },
        ..Default::default()
    };
    // SAFETY: `info` is a MONITORINFOEXW whose size says so; a stale handle only fails.
    unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) }
        .as_bool()
        .then_some(info.szDevice)
}

/// One screen's duplication and the Direct3D device it copies pictures with.
struct Screen {
    /// The screen's handle as of opening.
    monitor: HMONITOR,
    /// How Windows turns the duplicated picture to show it, and the desktop's size of the
    /// screen: a picture with width and height swapped against it is turned back.
    rotation: DXGI_MODE_ROTATION,
    desktop: (u32, u32),
    /// The turned picture, reused.
    turned: Vec<u8>,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// The screen's name, for its SDR brightness, and the HDR picture's conversion once one came.
    name: [u16; 32],
    hdr: Option<super::hdr::Hdr>,
    /// Two copies the processor can read, remade when the size changes. A picture is copied
    /// into one while the other, copied a picture earlier, is read: reading the one just
    /// copied waits for the GPU, behind whatever a game has queued, and held a 285 fps game's
    /// share of a 1440p screen to about 190.
    staging: [Option<(ID3D11Texture2D, u32, u32)>; 2],
    /// The copy holding the latest picture not handed on yet, and the one holding the picture
    /// before it if that wasn't handed on either.
    newest: Option<usize>,
    previous: Option<usize>,
    /// Pictures Windows gave and pictures handed on since `counted`, and the time spent
    /// waiting to read them back (total, longest), for a log line every ten seconds.
    acquired: u32,
    handed: u32,
    read_wait: Duration,
    read_longest: Duration,
    counted: Instant,
}

impl Screen {
    fn open(target: &Target) -> Result<Self, Error> {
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
                    let same = match &target.name {
                        Some(name) => desc.DeviceName == *name,
                        None => desc.Monitor == target.monitor,
                    };
                    if !same {
                        continue;
                    }
                    let area = desc.DesktopCoordinates;
                    let desktop = (
                        u32::try_from(area.right - area.left).unwrap_or(0),
                        u32::try_from(area.bottom - area.top).unwrap_or(0),
                    );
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
                        monitor: desc.Monitor,
                        name: desc.DeviceName,
                        hdr: None,
                        rotation: desc.Rotation,
                        desktop,
                        turned: Vec::new(),
                        device,
                        context,
                        duplication,
                        staging: [None, None],
                        newest: None,
                        previous: None,
                        acquired: 0,
                        handed: 0,
                        read_wait: Duration::ZERO,
                        read_longest: Duration::ZERO,
                        counted: Instant::now(),
                    });
                }
            }
            Err(Error::Failed("the screen is gone"))
        }
    }

    /// Waits up to `longest` ms for a new picture and hands on the latest one when a frame is due.
    /// Each new picture is copied (on the GPU) as it comes, so one that came just before a
    /// frame was due still goes out then, not only once the screen changes again. `true`
    /// once a frame went out.
    /// With `pictures_only`, a moved pointer over an unchanged picture doesn't count.
    fn next(&mut self, flags: &mut Flags, longest: u32, pictures_only: bool) -> Result<bool, Error> {
        // With a picture waiting, only until it's due.
        let wait = if self.newest.is_some() {
            let until = flags.next_frame.saturating_duration_since(std::time::Instant::now());
            (until.as_millis() as u32).clamp(2, longest.max(2))
        } else {
            longest
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: both out pointers are locals of the types the call writes.
        match unsafe { self.duplication.AcquireNextFrame(wait, &mut info, &mut resource) } {
            Ok(()) => {
                // (No present: only the pointer moved, over the picture the screen had.)
                let copied = if pictures_only && info.LastPresentTime == 0 {
                    Ok(None)
                } else {
                    self.copy(resource).map(Some)
                };
                // SAFETY: a picture was acquired above; it goes back as soon as it is copied.
                let released = unsafe { self.duplication.ReleaseFrame() };
                if copied?.is_none() {
                    return if released.is_err() { Err(Error::Lost) } else { Ok(false) };
                }
                if released.is_err() {
                    return Err(Error::Lost);
                }
                self.acquired += 1;
            }
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if self.newest.is_none() {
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
        let Some(newest) = self.newest else { return Ok(false) };
        if !flags.ready() {
            return Ok(false);
        }
        // The latest picture if its copy is done, else the one before it; with neither,
        // the next turn looks again (a new picture may come meanwhile).
        let reading = Instant::now();
        let (slot, mapped) = match self.map(newest, false)? {
            Some(mapped) => (newest, mapped),
            None => match self.previous {
                Some(previous) => match self.map(previous, true)? {
                    Some(mapped) => (previous, mapped),
                    None => return Ok(false),
                },
                None => return Ok(false),
            },
        };
        let Some((staging, width, height)) = self.staging[slot].clone() else {
            return Ok(false);
        };
        if !flags.due() {
            // SAFETY: mapped above.
            unsafe { self.context.Unmap(&staging, 0) };
            return Ok(false);
        }
        if slot == newest {
            (self.newest, self.previous) = (None, None);
        } else {
            self.previous = None;
        }
        let waited = reading.elapsed();
        self.read_wait += waited;
        self.read_longest = self.read_longest.max(waited);
        self.handed += 1;
        if self.counted.elapsed() >= Duration::from_secs(10) {
            let seconds = self.counted.elapsed().as_secs_f64();
            log::info!(
                "Go Live: the screen gave {:.0} pictures a second, {:.0} went on; reading each back waited {:.1} ms on average, {:.1} at most",
                f64::from(self.acquired) / seconds,
                f64::from(self.handed) / seconds,
                self.read_wait.as_secs_f64() * 1000.0 / f64::from(self.handed.max(1)),
                self.read_longest.as_secs_f64() * 1000.0,
            );
            (self.acquired, self.handed, self.read_wait, self.read_longest) = (0, 0, Duration::ZERO, Duration::ZERO);
            self.counted = Instant::now();
        }
        let stride = mapped.RowPitch as usize;
        // SAFETY: a mapped texture's memory holds `RowPitch` bytes for each of its rows, and
        // stays mapped until the Unmap below.
        let picture = unsafe {
            std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * height as usize)
        };
        let quarters = quarter_turns(self.rotation, (width, height), self.desktop);
        let delivered = if quarters == 0 {
            flags.deliver(picture, stride, width, height)
        } else {
            let (turned_width, turned_height) =
                turn(picture, stride, width, height, quarters, &mut self.turned);
            flags.deliver(&self.turned, turned_width as usize * 4, turned_width, turned_height)
        };
        // SAFETY: mapped above.
        unsafe { self.context.Unmap(&staging, 0) };
        delivered.map(|()| true).map_err(Error::Failed)
    }

    /// Copies the acquired picture into the staging texture; its size comes with it.
    fn copy(
        &mut self,
        resource: Option<IDXGIResource>,
    ) -> Result<(ID3D11Texture2D, u32, u32), Error> {
        let mut picture: ID3D11Texture2D = resource
            .and_then(|resource| resource.cast().ok())
            .ok_or(Error::Lost)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is the description type the call fills in.
        unsafe { picture.GetDesc(&mut desc) };
        // A screen in HDR, whatever it's asked for: drawn as BGRA first.
        if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            if self.hdr.is_none() {
                self.hdr = super::hdr::Hdr::new(&self.device, super::hdr::sdr_white(&self.name));
            }
            let hdr = self.hdr.as_mut().ok_or(Error::Lost)?;
            picture = hdr
                .convert(&self.device, &self.context, &picture, (desc.Width, desc.Height))
                .ok_or(Error::Lost)?;
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        }
        // Any other format: opened again, the game's window standing in if it keeps coming
        // (`run`).
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            // Once per format, so the log says which.
            static LAST: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
            if LAST.swap(desc.Format.0, Ordering::Relaxed) != desc.Format.0 {
                log::info!("Go Live: the screen gave a picture in DXGI format {}, not BGRA; opening it again", desc.Format.0);
            }
            return Err(Error::Lost);
        }
        let (width, height) = (desc.Width, desc.Height);
        let slot = self.newest.map_or(0, |newest| 1 - newest);
        let staging = match &self.staging[slot] {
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
                self.staging[slot] = Some((texture.clone(), width, height));
                texture
            }
        };
        // SAFETY: two textures of the same size and format on this device.
        unsafe { self.context.CopyResource(&staging, &picture) };
        // A picture of another size in the other copy can't go out any more.
        let other = self.newest.filter(|&other| {
            self.staging[other].as_ref().is_some_and(|(_, w, h)| (*w, *h) == (width, height))
        });
        (self.previous, self.newest) = (other, Some(slot));
        Ok((staging, width, height))
    }

    /// Maps copy `slot` for reading: `None` while the GPU hasn't finished copying into it,
    /// unless `wait`.
    fn map(&self, slot: usize, wait: bool) -> Result<Option<D3D11_MAPPED_SUBRESOURCE>, Error> {
        let Some((staging, _, _)) = &self.staging[slot] else { return Ok(None) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let flags = if wait { 0 } else { D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32 };
        // SAFETY: the staging texture is the processor-readable one made for this device.
        match unsafe { self.context.Map(staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) } {
            Ok(()) => Ok(Some(mapped)),
            Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(None),
            Err(_) => Err(Error::Lost),
        }
    }
}

/// Quarter turns clockwise that bring a duplicated picture of `size` to how the screen shows
/// it. Desktop Duplication gives a turned screen's picture as the panel scans it; a turn of a
/// quarter shows as width and height swapped against the desktop's, so a picture that already
/// has the desktop's shape (Windows doesn't always say true) stays as it is.
fn quarter_turns(rotation: DXGI_MODE_ROTATION, size: (u32, u32), desktop: (u32, u32)) -> u8 {
    let swapped = size == (desktop.1, desktop.0) && size.0 != size.1;
    match rotation {
        DXGI_MODE_ROTATION_ROTATE90 if swapped => 1,
        DXGI_MODE_ROTATION_ROTATE180 => 2,
        DXGI_MODE_ROTATION_ROTATE270 if swapped => 3,
        _ => 0,
    }
}

/// Turns a BGRA picture whose rows lie `stride` bytes apart by `quarters` clockwise quarter
/// turns into `out` (tightly packed), and gives its new size.
fn turn(source: &[u8], stride: usize, width: u32, height: u32, quarters: u8, out: &mut Vec<u8>) -> (u32, u32) {
    let (w, h) = (width as usize, height as usize);
    let (turned_width, turned_height) = if quarters % 2 == 1 { (h, w) } else { (w, h) };
    out.clear();
    out.resize(w * h * 4, 0);
    for (y, row) in out.chunks_exact_mut(turned_width * 4).enumerate() {
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (sx, sy) = match quarters {
                1 => (y, h - 1 - x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            let at = sy * stride + sx * 4;
            pixel.copy_from_slice(&source[at..at + 4]);
        }
    }
    (turned_width as u32, turned_height as u32)
}

#[cfg(test)]
mod tests {
    use super::*;


    /// A lost screen is opened again soon, then less often while it stays away, as the
    /// earlier Discord Obsidian did; with the game's window standing in, every 2 s.
    #[test]
    fn a_lost_screen_is_tried_soon_then_less_often() {
        let mut backoff = REOPEN_FIRST;
        let delays: Vec<u64> = (0..7).map(|_| retry_delay(false, &mut backoff).as_millis() as u64).collect();
        assert_eq!(delays, [50, 100, 200, 400, 800, 1000, 1000]);
        assert_eq!(retry_delay(true, &mut backoff), STAND_IN_RETRY);
    }

    /// A 3x2 picture whose pixels are numbered, turned each way.
    #[test]
    fn turned_screens_come_out_upright() {
        let source: Vec<u8> = (0..6u8).flat_map(|n| [n, 0, 0, 255]).collect();
        let numbers = |out: &[u8]| out.as_chunks::<4>().0.iter().map(|p| p[0]).collect::<Vec<_>>();
        let mut out = Vec::new();
        // 0 1 2      a quarter turn clockwise of the panel's picture:  3 0
        // 3 4 5                                                        4 1
        //                                                              5 2
        assert_eq!(turn(&source, 12, 3, 2, 1, &mut out), (2, 3));
        assert_eq!(numbers(&out), [3, 0, 4, 1, 5, 2]);
        assert_eq!(turn(&source, 12, 3, 2, 2, &mut out), (3, 2));
        assert_eq!(numbers(&out), [5, 4, 3, 2, 1, 0]);
        assert_eq!(turn(&source, 12, 3, 2, 3, &mut out), (2, 3));
        assert_eq!(numbers(&out), [2, 5, 1, 4, 0, 3]);

        // Only a picture whose shape is the desktop's turned is turned a quarter.
        let portrait = (1080, 1920);
        assert_eq!(quarter_turns(DXGI_MODE_ROTATION_ROTATE90, (1920, 1080), portrait), 1);
        assert_eq!(quarter_turns(DXGI_MODE_ROTATION_ROTATE270, (1920, 1080), portrait), 3);
        assert_eq!(quarter_turns(DXGI_MODE_ROTATION_ROTATE90, (1080, 1920), portrait), 0);
        assert_eq!(quarter_turns(DXGI_MODE_ROTATION_ROTATE180, (2560, 1440), (2560, 1440)), 2);
        assert_eq!(quarter_turns(DXGI_MODE_ROTATION(1), (2560, 1440), (2560, 1440)), 0);
    }
}
