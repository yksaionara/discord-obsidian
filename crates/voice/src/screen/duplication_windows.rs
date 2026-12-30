//! A whole screen through DXGI Desktop Duplication, which takes over when Windows Graphics
//! Capture is refused or goes quiet (ways.rs), except while VALORANT is open
//! (`valorant_open` in capture_windows.rs says why).
//!
//! It keeps seeing a game in full screen, exclusive or borderless, where Windows Graphics
//! Capture of a screen gets no new pictures once the game takes the display over; it gives
//! every frame the screen shows (360 fps on a 360 Hz screen), and draws no border. A screen
//! turned to portrait comes out of it unturned, and is turned back here.
//!
//! It always hands over 8-bit BGRA. A screen in HDR (Windows' "Use HDR", or a game in full
//! screen showing HDR) gives some pictures in half floats, turned into BGRA on the graphics
//! card as Windows turns the others (hdr_windows.rs); a picture in any other format is treated as the
//! screen being taken away, never as the end of the capture.
//!
//! The screen is found by its name (`\\.\DISPLAY1`), as the earlier Discord Obsidian did:
//! its monitor handle changes when a game in full screen changes its mode.
//!
//! While the screen shows nothing new with a game filling it in front, or Windows keeps taking
//! it away (a game in full screen that bypasses the desktop), the game's window is captured
//! through Windows Graphics Capture instead (graphics_windows.rs), which keeps getting such a
//! game's pictures, so the share shows the game rather than the last desktop picture. It
//! stays until the game leaves the front or the screen shows pictures steadily again
//! (stand_in.rs decides). A game that hides itself from capture is left out of both:
//! the share stays on the screen, which shows what's behind the game.
#![allow(unsafe_code)]

#[path = "stand_in.rs"]
mod stand_in;

use super::{
    Flags,
    gpu::{Device, Held},
    graphics::{Error as WindowError, Graphics, Source},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{RecvTimeoutError, sync_channel},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::E_ACCESSDENIED,
    Graphics::{
        Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
            D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
        },
        Dxgi::{
            Common::{
                DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE90,
                DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
            },
            CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_ERROR_WAS_STILL_DRAWING,
            DXGI_OUTDUPL_FRAME_INFO, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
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
/// How often the screen is tried again while the game's window stands in for it.
const STAND_IN_RETRY: Duration = Duration::from_secs(2);
/// How often the window in front is looked up.
const FRONT_CHECK: Duration = Duration::from_millis(100);
/// How many times, [`OPEN_RETRY`] apart, a share's start asks a screen that refuses: a screen
/// between modes refuses for a moment, as one does while a game in full screen takes it.
const OPEN_TRIES: u32 = 20;
const OPEN_RETRY: Duration = Duration::from_millis(100);
/// How long all that may take: Windows can leave a call unanswered for good.
const ANSWER_WAIT: Duration = Duration::from_secs(6);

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

/// Duplicates `monitor` into `flags`' frames until it can't be any more or is dropped.
pub(super) fn start(monitor: HMONITOR, mut flags: Flags) -> Result<Duplication, &'static str> {
    let quit = Arc::new(AtomicBool::new(false));
    let (opened, outcome) = sync_channel(1);
    // (As a number: the handle only names the screen, and the thread must be sendable.)
    let screen_id = monitor.0 as usize;
    let thread_quit = quit.clone();
    // The screen is opened on the thread that uses it.
    let thread = std::thread::Builder::new()
        .name("obsidian-screen-duplication".into())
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
            // (Nobody waits for it any more when Windows took too long.)
            if opened.send(Ok(())).is_ok() {
                run(screen, target, &mut flags, &thread_quit);
            }
        })
        .map_err(|_| "no thread could be started")?;
    match outcome.recv_timeout(ANSWER_WAIT) {
        Err(RecvTimeoutError::Timeout) => {
            // The thread stays behind in Windows' call, and ends if that ever returns.
            quit.store(true, Ordering::Release);
            Err("Windows isn't responding")
        }
        Ok(Ok(())) => Ok(Duplication { quit, thread: Some(thread) }),
        refused => {
            let _ = thread.join();
            Err(refused.map_or("the duplication thread ended", |opened| opened.err().unwrap_or_default()))
        }
    }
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
/// the picture itself ends the capture.
///
/// A game in full screen can keep taking the screen away the moment it's opened again, or
/// leave it without new pictures without Windows saying so. Its window is then captured in
/// the screen's place ([`stand_in`] says when, and when the screen takes over again). While it
/// stands in, the screen's copies are let go; it's only glanced at for new pictures between
/// the window's (tried again every [`STAND_IN_RETRY`] if it was lost), and not at all once it
/// can't take over before the game leaves the front: the share never stops to look.
fn run(screen: Screen, mut target: Target, flags: &mut Flags, quit: &AtomicBool) {
    use stand_in::{Step, Why};
    let stopped =
        |flags: &Flags| quit.load(Ordering::Acquire) || flags.stop.load(Ordering::Acquire);
    let mut screen = Some(screen);
    // Times in a row the screen was lost or refused, without a picture between.
    let mut losses = 0u32;
    let mut backoff = REOPEN_FIRST;
    let mut retry_at = Instant::now();
    let mut policy = stand_in::StandIn::new(Instant::now());
    let mut game_window: Option<Graphics> = None;
    // The window filling the screen in front (while one stands in: that one, while it still
    // fills a screen in front), and when to look again.
    let mut front = None;
    let mut front_at = Instant::now();
    // The last window that couldn't be captured, said once.
    let mut refused = None;
    while !stopped(flags) {
        let now = Instant::now();
        if now >= front_at {
            front = match policy.window() {
                Some(hwnd) => super::fronted_screen(hwnd).map(|_| hwnd),
                None => super::front_window_filling(target.monitor.0 as usize),
            };
            front_at = now + FRONT_CHECK;
        }
        match policy.step(now, front, screen.is_some(), losses) {
            Step::Stay => {}
            Step::Open(hwnd) => match Graphics::open(Source::Window(hwnd)) {
                Ok(window) => {
                    let stays = policy.opened(now, hwnd);
                    if stays {
                        log::info!(
                            "Go Live: the screen went quiet again; capturing the game's window until it leaves the front"
                        );
                    } else if screen.is_some() {
                        log::info!(
                            "Go Live: the screen shows nothing new while a game is in front; capturing the game's window instead"
                        );
                    } else {
                        log::info!(
                            "Go Live: Windows keeps taking the screen away; capturing the game's window instead"
                        );
                    }
                    // A picture the screen held frees the encoder's slot for the window's.
                    flags.pending.store(false, Ordering::Release);
                    if stays {
                        screen = None;
                    } else if let Some(current) = &mut screen {
                        current.forget();
                    }
                    game_window = Some(window);
                    front_at = now;
                }
                Err(reason) => {
                    if refused.replace(hwnd) != Some(hwnd) {
                        log::info!(
                            "Go Live: the game in front can't be captured either ({reason})"
                        );
                    }
                    policy.refused(now);
                }
            },
            Step::Return(why) => {
                match why {
                    Why::LeftFront => {
                        log::info!("Go Live: the game left the front; back to the screen")
                    }
                    Why::ScreenBack => {
                        log::info!("Go Live: the screen shows new pictures again; back to it")
                    }
                }
                policy.ended(now, Some(why));
                game_window = None;
                flags.pending.store(false, Ordering::Release);
                (losses, backoff, retry_at) = (0, REOPEN_FIRST, now);
                front_at = now;
            }
        }
        let standing_in = game_window.is_some();
        if let Some(current) = &mut screen {
            // With the game's window standing in, only a glance for a new picture between its
            // pictures, none handed on.
            let looked = if standing_in {
                current.watch(STAND_IN_GLANCE_MS).map(|()| false)
            } else {
                current.next(flags, WAIT_MS)
            };
            match looked {
                Ok(sent) => {
                    if current.presented() {
                        policy.screen_picture(Instant::now());
                    }
                    if sent && !standing_in {
                        if losses > 0 {
                            log::info!("Go Live: the screen is back");
                        }
                        losses = 0;
                        backoff = REOPEN_FIRST;
                        if flags.once {
                            return;
                        }
                    }
                }
                Err(Error::Failed(reason)) => {
                    log::warn!("Go Live: the screen can't be shared any more ({reason})");
                    flags.stop.store(true, Ordering::Release);
                    return;
                }
                Err(Error::Lost) => {
                    screen = None;
                    losses += 1;
                    if !standing_in {
                        // A picture that didn't go out frees the encoder's slot for the next one.
                        flags.pending.store(false, Ordering::Release);
                        if losses == 1 {
                            log::info!("Go Live: Windows took the screen away; opening it again");
                        }
                    }
                    retry_at = Instant::now() + retry_delay(standing_in, &mut backoff);
                }
            }
        }
        if let Some(window) = &mut game_window {
            // Waits for the window's next picture: briefly while the screen is open too, else
            // until the screen is tried again.
            let wait = if screen.is_some() {
                Duration::from_millis(u64::from(STAND_IN_GLANCE_MS))
            } else if policy.watching() {
                retry_at
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(u64::from(WAIT_MS)))
            } else {
                Duration::from_millis(u64::from(WAIT_MS))
            };
            match window.next(flags, wait) {
                Ok(sent) => {
                    if sent && flags.once {
                        return;
                    }
                }
                Err(error) => {
                    if let WindowError::Failed(reason) = error {
                        log::info!(
                            "Go Live: the game's window can't be captured any more ({reason}); back to the screen"
                        );
                    }
                    flags.pending.store(false, Ordering::Release);
                    game_window = None;
                    policy.ended(Instant::now(), None);
                    if screen.is_none() {
                        (backoff, retry_at) = (REOPEN_FIRST, Instant::now());
                    }
                    front_at = Instant::now();
                }
            }
        }
        // The screen stays closed while the window stays in front whatever it shows.
        if screen.is_some() || (game_window.is_some() && !policy.watching()) {
            continue;
        }
        let left = retry_at.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            if game_window.is_none() {
                std::thread::sleep(left.min(Duration::from_millis(u64::from(WAIT_MS))));
            }
            continue;
        }
        match Screen::open(&target) {
            Ok(reopened) => {
                // The handle it has now, for finding the game in front of it.
                target.monitor = reopened.monitor;
                screen = Some(reopened);
                policy.screen_opened(Instant::now());
            }
            Err(error) => {
                losses += 1;
                if losses == 2 && game_window.is_none() {
                    log::info!("Go Live: the screen isn't back yet ({})", error.reason());
                }
                retry_at = Instant::now() + retry_delay(game_window.is_some(), &mut backoff);
            }
        }
    }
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
    device: Arc<Device>,
    duplication: IDXGIOutputDuplication,
    /// The half-float pictures' conversion, once one came (the screen is in HDR).
    hdr: Option<super::hdr::Hdr>,
    /// The latest picture on the graphics card, on its way to the encoder, and whether it
    /// hasn't been handed on yet.
    held: Option<Held>,
    fresh: bool,
    /// Without that, two copies the processor can read, remade when the size changes. A picture is copied
    /// into one while the other, copied a picture earlier, is read: reading the one just
    /// copied waits for the GPU, behind whatever a game has queued, and held a 285 fps game's
    /// share of a 1440p screen to about 190.
    staging: [Option<(ID3D11Texture2D, u32, u32)>; 2],
    /// The copy holding the latest picture not handed on yet, and the one holding the picture
    /// before it if that wasn't handed on either.
    newest: Option<usize>,
    previous: Option<usize>,
    /// A picture the screen presented (more than the pointer moving) came since last asked.
    presented: bool,
    /// One came since the screen was opened.
    seen: bool,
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
                    let device = Device::on(&adapter).map_err(Error::Failed)?;
                    let output: IDXGIOutput1 = output
                        .cast()
                        .map_err(|_| Error::Failed("Desktop Duplication is unavailable"))?;
                    let duplication = output.DuplicateOutput(&device.device).map_err(|error| {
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
                        hdr: None,
                        rotation: desc.Rotation,
                        desktop,
                        turned: Vec::new(),
                        device,
                        duplication,
                        held: None,
                        fresh: false,
                        staging: [None, None],
                        newest: None,
                        previous: None,
                        presented: false,
                        seen: false,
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
    fn next(&mut self, flags: &mut Flags, longest: u32) -> Result<bool, Error> {
        // With a picture waiting, only until it's due.
        let wait = if self.newest.is_some() || self.fresh {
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
                self.presented |= info.LastPresentTime != 0;
                // (No present: only the pointer moved, over the picture the screen had. Before
                // the first one that picture can be black, so a share that has sent others
                // keeps its last instead.)
                self.seen |= info.LastPresentTime != 0;
                let skip = !self.seen && flags.sent.load(Ordering::Acquire);
                let copied = if skip {
                    Ok(None)
                } else {
                    self.copy(resource, flags).map(Some)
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
                flags.arrived.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if self.newest.is_none() && !self.fresh {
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
        if self.fresh && self.held.is_some() {
            if !flags.due() {
                return Ok(false);
            }
            self.fresh = false;
            self.handed += 1;
            self.count();
            let held = self.held.as_mut().ok_or(Error::Lost)?;
            let quarters = quarter_turns(self.rotation, held.size(), self.desktop);
            return if held.deliver(flags, quarters) { Ok(true) } else { Err(Error::Lost) };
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
            unsafe { self.device.context.Unmap(&staging, 0) };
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
        self.count();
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
        unsafe { self.device.context.Unmap(&staging, 0) };
        delivered.map(|()| true).map_err(Error::Failed)
    }

    fn count(&mut self) {
        if self.counted.elapsed() >= Duration::from_secs(10) {
            let seconds = self.counted.elapsed().as_secs_f64();
            log::info!(
                "Go Live: the screen gave {:.0} pictures a second, {:.0} went on; reading each back waited {:.1} ms on average, {:.1} at most{}",
                f64::from(self.acquired) / seconds,
                f64::from(self.handed) / seconds,
                self.read_wait.as_secs_f64() * 1000.0 / f64::from(self.handed.max(1)),
                self.read_longest.as_secs_f64() * 1000.0,
                if self.held.is_some() { " (kept on the graphics card)" } else { "" },
            );
            (self.acquired, self.handed, self.read_wait, self.read_longest) = (0, 0, Duration::ZERO, Duration::ZERO);
            self.counted = Instant::now();
        }
    }

    /// Whether the screen presented a new picture (more than the pointer moving) since last
    /// asked.
    fn presented(&mut self) -> bool {
        std::mem::take(&mut self.presented)
    }

    /// Waits up to `longest` ms for the screen to change, without copying or handing on what it
    /// shows ([`Screen::presented`] says whether it presented a picture): the glance while the
    /// game's window stands in.
    fn watch(&mut self, longest: u32) -> Result<(), Error> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: both out pointers are locals of the types the call writes.
        match unsafe {
            self.duplication
                .AcquireNextFrame(longest, &mut info, &mut resource)
        } {
            Ok(()) => {
                drop(resource);
                self.presented |= info.LastPresentTime != 0;
                // SAFETY: a picture was acquired above.
                unsafe { self.duplication.ReleaseFrame() }.map_err(|_| Error::Lost)
            }
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(()),
            Err(_) => Err(Error::Lost),
        }
    }

    /// Lets go of the copies and the turned picture while the game's window stands in: their
    /// memory is free meanwhile, and no picture from before goes out once the screen takes over
    /// again.
    fn forget(&mut self) {
        (self.held, self.fresh) = (None, false);
        self.staging = [None, None];
        (self.newest, self.previous) = (None, None);
        self.turned = Vec::new();
        self.presented = false;
    }

    /// Copies the acquired picture into this screen's texture.
    fn copy(&mut self, resource: Option<IDXGIResource>, flags: &mut Flags) -> Result<(), Error> {
        let mut picture: ID3D11Texture2D = resource
            .and_then(|resource| resource.cast().ok())
            .ok_or(Error::Lost)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is the description type the call fills in.
        unsafe { picture.GetDesc(&mut desc) };
        // A screen in HDR (pictures where only the pointer moved, on a desktop): drawn as BGRA
        // first, as Windows draws the others.
        if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            if self.hdr.is_none() {
                self.hdr = super::hdr::Hdr::new(&self.device.device);
            }
            let hdr = self.hdr.as_mut().ok_or(Error::Lost)?;
            let _lock = self.device.lock();
            picture = hdr
                .convert(&self.device.device, &self.device.context, &picture, (desc.Width, desc.Height))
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
        if Held::take(&mut self.held, &self.device, flags, &picture, (width, height)) {
            self.staging = [None, None];
            (self.newest, self.previous) = (None, None);
            self.fresh = true;
            return Ok(());
        }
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
                        .device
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
        unsafe { self.device.context.CopyResource(&staging, &picture) };
        // A picture of another size in the other copy can't go out any more.
        let other = self.newest.filter(|&other| {
            self.staging[other].as_ref().is_some_and(|(_, w, h)| (*w, *h) == (width, height))
        });
        (self.previous, self.newest) = (other, Some(slot));
        Ok(())
    }

    /// Maps copy `slot` for reading: `None` while the GPU hasn't finished copying into it,
    /// unless `wait`.
    fn map(&self, slot: usize, wait: bool) -> Result<Option<D3D11_MAPPED_SUBRESOURCE>, Error> {
        let Some((staging, _, _)) = &self.staging[slot] else { return Ok(None) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let flags = if wait { 0 } else { D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32 };
        // SAFETY: the staging texture is the processor-readable one made for this device.
        match unsafe { self.device.context.Map(staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) } {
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
