//! The overlay on Windows: its thread's message loop and layered windows,
//! and the watch on the window in front that decides when they exist.
//!
//! The watch is a WinEvent hook on RustCord's main thread (out of context:
//! nothing is loaded into other programs): no thread, window, timer or
//! polling of its own. Only when a game comes to the front does RustCord
//! start the overlay's thread, which ends, its windows destroyed, when the
//! game leaves the front.
//!
//! The thread sleeps in its message loop, woken when RustCord sends what the
//! overlay shows and for the pointer over the overlay (`thread.rs` draws).
//! Locked, its windows never come to the front or take the keyboard.
//! Unlocked, the overlay comes to the front of the game: a game in front
//! reads the mouse and the keys itself, whatever window they're for, so it
//! would also get what's clicked and typed in the overlay. Locked again, the
//! game is back in front. (Not over a game in exclusive fullscreen, or one
//! that minimised itself for it: there only a click in the overlay chat's
//! message box takes the keyboard, until the message is sent or Esc is
//! pressed.)
//!
//! While a game is in front, the Toggle Overlay Lock shortcut is the
//! overlay's alone (RegisterHotKey: the game doesn't get that one combination,
//! as with Discord's). Elsewhere, or if another app holds it, the key thread
//! reads it without taking it (`hotkey.rs`).

use super::detect::{self, Rules};
use super::thread::{Cmd, Core, Event, Layer, Platform, Screen, Slot};
use eframe::egui::{self, vec2};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, UnregisterHotKey, MOD_NOREPEAT, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// "Commands are waiting" (posted by RustCord's frame).
const WM_COMMANDS: u32 = WM_APP + 1;
/// The lock shortcut was pressed (posted by the key thread, see [`lock_key_pressed`]).
const WM_TOGGLE: u32 = WM_APP + 2;
/// Draw a frame.
const WM_FRAME: u32 = WM_APP + 3;
/// Close everything and end the thread.
const WM_QUIT_OVERLAY: u32 = WM_APP + 4;
/// egui asked for a frame later (a tooltip, a notification running out).
const FRAME_TIMER: usize = 1;
/// The game's window may have moved.
const FOLLOW_TIMER: usize = 2;
/// The Toggle Overlay Lock shortcut, while registered.
const HOTKEY_ID: i32 = 1;
const EX_STYLE: u32 = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
const LAYER_CLASS: &str = "DiscordObsidianOverlay";
const HOST_CLASS: &str = "DiscordObsidianOverlayHost";

/// The thread's message window, for the key thread.
static HOST: AtomicIsize = AtomicIsize::new(0);

/// The lock shortcut was pressed (called on the key thread).
pub fn lock_key_pressed() {
    let host = HOST.load(SeqCst);
    if host != 0 {
        unsafe { PostMessageW(host as HWND, WM_TOGGLE, 0, 0) };
    }
}

/// RustCord's end: dropping it closes the windows and ends the thread.
pub struct Handle {
    commands: Sender<Cmd>,
    pub events: Receiver<Event>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    /// The message window, once it exists.
    host: AtomicIsize,
    /// Asked to close (maybe before the window existed).
    quit: AtomicBool,
}

impl Handle {
    pub fn start(main: egui::Context) -> Self {
        let (commands, inbox) = mpsc::channel();
        let (outbox, events) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        if let Err(e) = std::thread::Builder::new().name("obsidian-overlay".into()).spawn(move || run(main, inbox, outbox, &theirs)) {
            log::warn!("overlay: couldn't start: {e}");
        }
        Self { commands, events, shared }
    }

    pub fn send(&self, cmd: Cmd) {
        if self.commands.send(cmd).is_ok() {
            self.post(WM_COMMANDS);
        }
    }

    /// (Before the window exists, nothing is posted: the thread reads its
    /// commands once it has made the window.)
    fn post(&self, msg: u32) {
        let host = self.shared.host.load(SeqCst);
        if host != 0 {
            unsafe { PostMessageW(host as HWND, msg, 0, 0) };
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.quit.store(true, SeqCst);
        self.post(WM_QUIT_OVERLAY);
    }
}

/// The overlay's thread: the shared part, and RustCord's commands.
struct Thread {
    core: Core<Win>,
    commands: Receiver<Cmd>,
}

impl Thread {
    fn commands(&mut self) {
        while let Ok(cmd) = self.commands.try_recv() {
            self.core.command(cmd);
        }
    }
}

thread_local! {
    static THREAD: RefCell<Option<Thread>> = const { RefCell::new(None) };
}

/// The thread's state, from its window procedures. (A call made while it's
/// in use, by Windows calling back in, is left to Windows.)
fn with<R>(f: impl FnOnce(&mut Thread) -> R) -> Option<R> {
    THREAD.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn run(main: egui::Context, commands: Receiver<Cmd>, events: Sender<Event>, shared: &Shared) {
    let Some(host) = create_host() else {
        log::warn!("overlay: couldn't create its window");
        return;
    };
    let win = Win { host, keyboard: None, surrogate: None, moves: null_mut() };
    THREAD.with(|t| *t.borrow_mut() = Some(Thread { core: Core::new(win, main, events), commands }));
    shared.host.store(host as isize, SeqCst);
    HOST.store(host as isize, SeqCst);
    if shared.quit.load(SeqCst) {
        unsafe { DestroyWindow(host) };
    } else {
        log::info!("overlay: started");
        with(Thread::commands);
        let mut msg: MSG = unsafe { zeroed() };
        while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
            unsafe {
                // (Typed characters for the message box.)
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        log::info!("overlay: closed");
    }
    HOST.store(0, SeqCst);
    crate::hotkey::set_overlay_lock_key(None);
    THREAD.with(|t| t.borrow_mut().take());
}

fn register_class(name: &[u16], proc_: WNDPROC) {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: proc_,
            hInstance: GetModuleHandleW(null()),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: name.as_ptr(),
            ..zeroed()
        };
        // (Fails harmlessly when an earlier thread registered it.)
        RegisterClassExW(&wc);
    }
}

fn create_host() -> Option<HWND> {
    let class = wide(HOST_CLASS);
    register_class(&class, Some(host_proc));
    let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), GetModuleHandleW(null()), null()) };
    (!hwnd.is_null()).then_some(hwnd)
}

/// What the overlay's thread asks of Windows.
struct Win {
    host: HWND,
    /// The message box has the keyboard: (the overlay's window, the window
    /// that had the keyboard before, to give it back to).
    keyboard: Option<(HWND, HWND)>,
    /// The first half of a character typed as two UTF-16 units.
    surrogate: Option<u16>,
    /// Tells of the game's window being moved (null: not followed).
    moves: HWINEVENTHOOK,
}

impl Win {
    fn stop_moves(&mut self) {
        if !self.moves.is_null() {
            unsafe { UnhookWinEvent(self.moves) };
            self.moves = null_mut();
        }
    }
}

impl Drop for Win {
    fn drop(&mut self) {
        self.stop_moves();
    }
}

impl Platform for Win {
    type Layer = WinLayer;

    fn layer(&mut self) -> Option<WinLayer> {
        let class = wide(LAYER_CLASS);
        register_class(&class, Some(layer_proc));
        let hwnd = unsafe { CreateWindowExW(EX_STYLE | WS_EX_TRANSPARENT, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), GetModuleHandleW(null()), null()) };
        (!hwnd.is_null()).then_some(WinLayer { hwnd, bitmap: None, visible: false, tracking: false })
    }

    fn screen(&self, game: isize) -> Option<Screen> {
        let monitor = match super::thread::dev_screen_point() {
            Some((x, y)) => unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) },
            None if game != 0 => unsafe { MonitorFromWindow(game as HWND, MONITOR_DEFAULTTONEAREST) },
            None => unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) },
        };
        let r = monitor_rect(monitor)?;
        let (mut dx, mut dy) = (96u32, 96u32);
        let ppp = if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } == 0 { dx as f32 / 96.0 } else { 1.0 };
        let screen = Screen { origin: [r.left, r.top], size: [r.right - r.left, r.bottom - r.top], ppp };
        let over_game = game != 0 && super::thread::dev_screen_point().is_none();
        Some(if over_game { screen.over(client_rect(game as HWND)) } else { screen })
    }

    fn fills_screen(&self, game: isize) -> bool {
        fills_screen(game as HWND)
    }

    fn grab_shortcut(&mut self, combo: Option<(u32, u32)>) -> bool {
        unsafe { UnregisterHotKey(self.host, HOTKEY_ID) };
        combo.is_none_or(|(key, mods)| unsafe { RegisterHotKey(self.host, HOTKEY_ID, mods | MOD_NOREPEAT, key) } != 0)
    }

    /// Brings the unlocked overlay's window to the front for the message box
    /// (Windows allows it: the click on the box was RustCord's input).
    fn take_keyboard(&mut self, layer: &WinLayer) -> bool {
        let window = layer.hwnd;
        unsafe {
            let before = GetForegroundWindow();
            SetForegroundWindow(window);
            if GetForegroundWindow() != window {
                return false;
            }
            SetFocus(window);
            self.keyboard = Some((window, before));
        }
        true
    }

    /// The keyboard goes back to the window that had it (the game), if the
    /// overlay still has it; a game that minimised itself is restored.
    fn give_back_keyboard(&mut self) {
        self.surrogate = None;
        let Some((window, before)) = self.keyboard.take() else { return };
        unsafe {
            if GetForegroundWindow() == window && !before.is_null() && IsWindow(before) != 0 {
                if IsIconic(before) != 0 {
                    ShowWindow(before, SW_RESTORE);
                }
                SetForegroundWindow(before);
            }
        }
    }

    /// (A game in exclusive fullscreen would minimise itself.)
    fn comes_to_front(&self, _: isize) -> bool {
        let mut state = 0;
        // (Never for a test window: whoever is at the computer keeps the keyboard.)
        super::thread::dev_game().is_none() && unsafe { SHQueryUserNotificationState(&mut state) != 0 || state != QUNS_RUNNING_D3D_FULL_SCREEN }
    }

    fn minimized(&self, game: isize) -> bool {
        unsafe { IsIconic(game as HWND) != 0 }
    }

    fn release_pointer(&mut self) {
        unsafe { ReleaseCapture() };
    }

    fn set_cursor(&mut self, icon: egui::CursorIcon, _: &[Slot<WinLayer>]) {
        set_cursor(icon);
    }

    fn modifiers(&self) -> egui::Modifiers {
        modifiers()
    }

    fn frame_soon(&mut self) {
        unsafe { PostMessageW(self.host, WM_FRAME, 0, 0) };
    }

    fn frame_in(&mut self, delay: Option<Duration>) {
        unsafe {
            match delay {
                Some(d) => SetTimer(self.host, FRAME_TIMER, (d.as_millis() as u32).max(1), None),
                None => KillTimer(self.host, FRAME_TIMER) as usize,
            };
        }
    }

    /// (Windows tells of every move of the game's window, from outside the
    /// game; the timer is for what isn't a move.)
    fn follow(&mut self, game: Option<isize>) {
        self.stop_moves();
        unsafe {
            let Some(game) = game else {
                KillTimer(self.host, FOLLOW_TIMER);
                return;
            };
            SetTimer(self.host, FOLLOW_TIMER, super::thread::FOLLOW.as_millis() as u32, None);
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(game as HWND, &mut pid);
            // (0 would mean every program's windows.)
            if thread != 0 && pid != 0 {
                self.moves = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, null_mut(), Some(on_moved), pid, thread, WINEVENT_OUTOFCONTEXT);
            }
        }
    }
}

/// A window's pixels, kept in a DIB for UpdateLayeredWindow.
struct Bitmap {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Bitmap {
    fn new(width: i32, height: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // (Negative: rows top down.)
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..zeroed()
                },
                ..zeroed()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            Some(Self { dc, bitmap, old, bits: bits.cast(), width, height })
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.width * self.height * 4) as usize) }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// One layered window: the whole screen while unlocked, else a widget.
struct WinLayer {
    hwnd: HWND,
    bitmap: Option<Bitmap>,
    visible: bool,
    /// Windows tells it when the pointer leaves.
    tracking: bool,
}

impl Layer for WinLayer {
    fn id(&self) -> u64 {
        self.hwnd as u64
    }

    fn pixels(&mut self, width: usize, height: usize) -> Option<&mut [u8]> {
        let size = (width as i32, height as i32);
        if self.bitmap.as_ref().is_none_or(|b| (b.width, b.height) != size) {
            self.bitmap = Bitmap::new(size.0, size.1);
        }
        self.bitmap.as_mut().map(Bitmap::pixels)
    }

    fn show(&mut self, screen: &Screen, rect: [i32; 4], part: Option<[i32; 4]>) {
        let Some(b) = &self.bitmap else { return };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let at = POINT { x: screen.origin[0] + rect[0], y: screen.origin[1] + rect[1] };
        let size = SIZE { cx: rect[2] - rect[0], cy: rect[3] - rect[1] };
        let dirty = part.map(|[l, t, r, b]| RECT { left: l.max(0), top: t.max(0), right: r.min(size.cx), bottom: b.min(size.cy) });
        let update = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: null_mut(),
            pptDst: &at,
            psize: &size,
            hdcSrc: b.dc,
            pptSrc: &POINT { x: 0, y: 0 },
            crKey: 0,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: dirty.as_ref().map_or(null(), |d| d as *const RECT),
        };
        let ok = unsafe { UpdateLayeredWindowIndirect(self.hwnd, &update) } != 0;
        if !ok {
            log::warn!("overlay: UpdateLayeredWindow failed");
        }
        if !self.visible {
            self.visible = true;
            unsafe {
                ShowWindow(self.hwnd, SW_SHOWNA);
                SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            }
        }
    }

    fn hide(&mut self) {
        if self.visible {
            self.visible = false;
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    fn set_mode(&mut self, clickable: bool, _: bool) {
        let ex = if clickable { EX_STYLE } else { EX_STYLE | WS_EX_TRANSPARENT };
        unsafe {
            SetWindowLongW(self.hwnd, GWL_EXSTYLE, ex as i32);
            SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
        }
    }
}

impl Drop for WinLayer {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

/// The keys the message box uses, from Windows' virtual keys.
fn egui_key(vk: u32) -> Option<egui::Key> {
    use egui::Key as K;
    Some(match vk {
        0x08 => K::Backspace,
        0x09 => K::Tab,
        0x0d => K::Enter,
        0x1b => K::Escape,
        0x20 => K::Space,
        0x21 => K::PageUp,
        0x22 => K::PageDown,
        0x23 => K::End,
        0x24 => K::Home,
        0x25 => K::ArrowLeft,
        0x26 => K::ArrowUp,
        0x27 => K::ArrowRight,
        0x28 => K::ArrowDown,
        0x2d => K::Insert,
        0x2e => K::Delete,
        // With Ctrl: select all, copy, paste, cut, redo and undo.
        0x41 => K::A,
        0x43 => K::C,
        0x56 => K::V,
        0x58 => K::X,
        0x59 => K::Y,
        0x5a => K::Z,
        _ => return None,
    })
}

fn set_cursor(icon: egui::CursorIcon) {
    use egui::CursorIcon as C;
    let id = match icon {
        C::PointingHand => IDC_HAND,
        C::Text => IDC_IBEAM,
        C::Grab | C::Grabbing | C::Move | C::AllScroll => IDC_SIZEALL,
        C::NotAllowed | C::NoDrop => IDC_NO,
        _ => IDC_ARROW,
    };
    unsafe { SetCursor(LoadCursorW(null_mut(), id)) };
}

/// The modifiers held right now, as `MOD_*` bits.
fn held_modifiers() -> u32 {
    // (Asked of the keyboard itself: the overlay never has the focus.)
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } < 0;
    [(0x12, super::MOD_ALT), (0x11, super::MOD_CONTROL), (0x10, super::MOD_SHIFT)].into_iter().filter(|(vk, _)| down(*vk)).fold(0, |m, (_, bit)| m | bit)
}

fn modifiers() -> egui::Modifiers {
    let m = held_modifiers();
    let ctrl = m & super::MOD_CONTROL != 0;
    egui::Modifiers { alt: m & super::MOD_ALT != 0, ctrl, shift: m & super::MOD_SHIFT != 0, mac_cmd: false, command: ctrl }
}

/// Hands out the mouse and the keys that are waiting. Windows gives a thread
/// its posted messages first: while one frame asks for the next (a widget
/// being dragged), the pointer's moves and the button's release would never
/// come, and the overlay stood still until it was closed.
fn input_first() {
    let mut msg: MSG = unsafe { zeroed() };
    unsafe {
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE | (QS_INPUT << 16)) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The game's window moved (on the overlay's thread).
unsafe extern "system" fn on_moved(_: HWINEVENTHOOK, _: u32, window: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW && child == 0 {
        with(|t| {
            if t.core.target() == window as isize {
                t.core.follow();
            }
        });
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_FRAME {
        input_first();
    }
    let handled = match msg {
        WM_COMMANDS => with(Thread::commands).is_some(),
        WM_TOGGLE => with(|t| t.core.toggle()).is_some(),
        WM_HOTKEY if wp == HOTKEY_ID as usize => with(|t| t.core.toggle()).is_some(),
        // (Unless a timer's frame came first.)
        WM_FRAME => with(|t| {
            if t.core.frame_due() {
                t.core.frame();
            }
        })
        .is_some(),
        WM_TIMER if wp == FRAME_TIMER => with(|t| t.core.frame()).is_some(),
        WM_TIMER if wp == FOLLOW_TIMER => with(|t| t.core.follow()).is_some(),
        WM_QUIT_OVERLAY => {
            with(|t| t.core.close());
            unsafe { DestroyWindow(hwnd) };
            true
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            true
        }
        _ => false,
    };
    if handled {
        0
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
}

unsafe extern "system" fn layer_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32);
    let handled = match msg {
        // A click never brings the overlay to the front: the game keeps the keyboard.
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_SETCURSOR if (lp & 0xffff) as u32 == HTCLIENT => with(|t| set_cursor(t.core.cursor)).is_some(),
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => with(|t| mouse(&mut t.core, hwnd, msg, x, y)).is_some(),
        WM_MOUSELEAVE => with(|t| {
            if let Some(layer) = t.core.layer_mut(hwnd as u64) {
                layer.tracking = false;
            }
            t.core.pointer_gone();
        })
        .is_some(),
        WM_MOUSEWHEEL => with(|t| t.core.wheel(vec2(0.0, f32::from(((wp >> 16) & 0xffff) as i16) / WHEEL_DELTA as f32), egui::MouseWheelUnit::Line)).is_some(),
        // The message box's keys, and Esc (only while the overlay has the keyboard).
        WM_KEYDOWN | WM_KEYUP => with(|t| {
            if let Some(key) = egui_key(wp as u32) {
                t.core.key(key, msg == WM_KEYDOWN, (lp >> 30) & 1 != 0);
            }
        })
        .is_some(),
        WM_CHAR => with(|t| typed(&mut t.core, wp as u16)).is_some(),
        WM_ACTIVATE if (wp & 0xffff) as u32 == WA_INACTIVE => {
            with(|t| {
                if t.core.platform.keyboard.is_some_and(|(w, _)| w == hwnd) {
                    (t.core.platform.keyboard, t.core.platform.surrogate) = (None, None);
                    t.core.keyboard_lost();
                }
            });
            false
        }
        // (Alt + F4 never closes it.)
        WM_CLOSE => true,
        _ => false,
    };
    match (handled, msg) {
        (true, WM_SETCURSOR) => 1,
        (true, _) => 0,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn mouse(core: &mut Core<Win>, hwnd: HWND, msg: u32, x: i32, y: i32) {
    let Some(layer) = core.layer_mut(hwnd as u64) else { return };
    if !layer.tracking {
        let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
        layer.tracking = unsafe { TrackMouseEvent(&mut track) } != 0;
    }
    let button = match msg {
        WM_LBUTTONDOWN | WM_LBUTTONUP => Some(egui::PointerButton::Primary),
        WM_RBUTTONDOWN | WM_RBUTTONUP => Some(egui::PointerButton::Secondary),
        WM_MBUTTONDOWN | WM_MBUTTONUP => Some(egui::PointerButton::Middle),
        _ => None,
    };
    let pressed = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
    if button.is_some() {
        unsafe {
            if pressed {
                SetCapture(hwnd);
            } else {
                ReleaseCapture();
            }
        }
    }
    core.pointer(hwnd as u64, x, y, button.map(|b| (b, pressed)));
}

/// A typed character (one UTF-16 unit: two make some characters).
fn typed(core: &mut Core<Win>, unit: u16) {
    if !core.has_keyboard() {
        return;
    }
    let text = match unit {
        0xd800..=0xdbff => {
            core.platform.surrogate = Some(unit);
            return;
        }
        0xdc00..=0xdfff => core.platform.surrogate.take().and_then(|high| String::from_utf16(&[high, unit]).ok()),
        _ => char::from_u32(u32::from(unit)).map(String::from),
    };
    if let Some(text) = text {
        core.text(&text);
    }
}

/// The game in front, for Settings > Game Overlay > Games: its program's
/// file name (lower case) and its window's title. Called on RustCord's main
/// thread when the game in front changes.
pub fn game_info(window: isize) -> Option<(String, String)> {
    let window = window as HWND;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    let path = program(window, pid)?;
    let exe = detect::file_name(&path).to_string();
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(window, buf.as_mut_ptr(), buf.len() as i32) };
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string();
    Some((exe, title))
}

fn monitor_rect(monitor: HMONITOR) -> Option<RECT> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..unsafe { zeroed() } };
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info.rcMonitor)
}

/// A window's picture without its frame and title bar, as [left, top, right,
/// bottom] on the desktop.
fn client_rect(window: HWND) -> Option<[i32; 4]> {
    let mut r: RECT = unsafe { zeroed() };
    let mut at = POINT { x: 0, y: 0 };
    let ok = unsafe { IsIconic(window) == 0 && GetClientRect(window, &mut r) != 0 && ClientToScreen(window, &mut at) != 0 };
    ok.then_some([at.x, at.y, at.x + r.right, at.y + r.bottom])
}

fn window_class(window: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(window, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// A window that covers its whole screen without a frame (fullscreen or
/// borderless), and isn't just a maximized app. (Some borderless games are
/// maximized too, but without any frame or title.)
fn fills_screen(window: HWND) -> bool {
    let mut r: RECT = unsafe { zeroed() };
    if unsafe { GetWindowRect(window, &mut r) } == 0 {
        return false;
    }
    let style = unsafe { GetWindowLongW(window, GWL_STYLE) } as u32;
    let (sized, titled) = (style & WS_THICKFRAME != 0, style & WS_CAPTION == WS_CAPTION);
    let framed = (sized && style & WS_CAPTION != 0) || (unsafe { IsZoomed(window) } != 0 && (sized || titled));
    let Some(m) = monitor_rect(unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) }) else { return false };
    !framed && r.left <= m.left + 2 && r.top <= m.top + 2 && r.right >= m.right - 2 && r.bottom >= m.bottom - 2
}

/// A process's program path, in lower case. (Only "limited information"
/// is asked for, which Windows gives about any process.)
fn program_path(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } != 0;
    unsafe { CloseHandle(process) };
    (ok && len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]).to_lowercase())
}

// ---- The window in front (on RustCord's main thread) -------------------------------

/// The game window in front, or 0, as the watch last saw it.
static FRONT_GAME: AtomicIsize = AtomicIsize::new(0);
/// RustCord's context, woken when the game in front changes.
static WAKE: OnceLock<egui::Context> = OnceLock::new();
static RULES: Mutex<Rules> = Mutex::new(Rules { games: Vec::new(), off: Vec::new() });

/// A window that came to the front: ((window, process), its program's lower-case path).
type Program = ((isize, u32), Option<String>);

thread_local! {
    static PROGRAMS: RefCell<Vec<Program>> = const { RefCell::new(Vec::new()) };
}

/// The watch on the window in front: WinEvent hooks on RustCord's main
/// thread, whose message loop delivers them. Dropping it removes them.
pub struct Watch {
    hook: HWINEVENTHOOK,
    /// Alt + Tab let go, and windows no longer minimised.
    back: HWINEVENTHOOK,
}

impl Watch {
    /// Starts watching (on RustCord's main thread); `None` (logged) when
    /// Windows refuses, and the overlay then stays off.
    pub fn start(ctx: &egui::Context) -> Option<Self> {
        let _ = WAKE.set(ctx.clone());
        let hook = unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, null_mut(), Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT) };
        if hook.is_null() {
            log::warn!("overlay: couldn't watch the window in front; the overlay stays off");
            return None;
        }
        let back = unsafe { SetWinEventHook(EVENT_SYSTEM_SWITCHEND, EVENT_SYSTEM_MINIMIZEEND, null_mut(), Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT) };
        look(unsafe { GetForegroundWindow() });
        Some(Self { hook, back })
    }

    /// The game window in front, if a game is in front.
    pub fn game(&self) -> Option<isize> {
        let pretend = super::thread::dev_game().filter(|w| unsafe { IsWindow(*w as HWND) } != 0);
        pretend.or(Some(FRONT_GAME.load(SeqCst)).filter(|w| *w != 0))
    }

    /// Whether the window of a game seen before is still there.
    pub fn running(&self, game: isize) -> bool {
        unsafe { IsWindow(game as HWND) != 0 }
    }

    /// Registered Games or the detected game changed: the window in front is looked at again.
    pub fn set_rules(&self, rules: Rules) {
        if let Ok(mut r) = RULES.lock() {
            *r = rules;
        }
        look(unsafe { GetForegroundWindow() });
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            UnhookWinEvent(self.hook);
            if !self.back.is_null() {
                UnhookWinEvent(self.back);
            }
        }
        FRONT_GAME.store(0, SeqCst);
        PROGRAMS.with(|p| p.borrow_mut().clear());
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, event: u32, window: HWND, _: i32, _: i32, _: u32, _: u32) {
    // (The others say that something changed: what's in front now?)
    let window = if event == EVENT_SYSTEM_FOREGROUND { window } else { unsafe { GetForegroundWindow() } };
    look(window);
    // A game that Alt + Tab brings back comes to the front while it's still
    // minimised: it's looked at again once it's there.
    if !window.is_null() && unsafe { IsIconic(window) != 0 || IsWindowVisible(window) == 0 } {
        unsafe { SetTimer(null_mut(), 0, 500, Some(look_again)) };
    }
}

unsafe extern "system" fn look_again(_: HWND, _: u32, timer: usize, _: u32) {
    unsafe {
        KillTimer(null_mut(), timer);
        look(GetForegroundWindow());
    }
}

/// A window came to the front: RustCord's frame is woken only when that
/// changes which game (if any) is in front.
fn look(window: HWND) {
    // (The overlay's own windows never come to the front; this is in case.)
    if !window.is_null() && matches!(window_class(window).as_str(), LAYER_CLASS | HOST_CLASS) {
        return;
    }
    let game = if is_game(window) { window as isize } else { 0 };
    if FRONT_GAME.swap(game, SeqCst) != game {
        if let Some(ctx) = WAKE.get() {
            ctx.request_repaint();
        }
    }
}

fn is_game(window: HWND) -> bool {
    if window.is_null() {
        return false;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    // RustCord itself (its window, the login page) isn't a game.
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } || unsafe { IsWindowVisible(window) == 0 || IsIconic(window) != 0 } {
        return false;
    }
    let class = window_class(window);
    if SHELL_CLASSES.contains(&class.as_str()) {
        return false;
    }
    let path = program(window, pid);
    let exe = path.as_deref().map(detect::file_name).unwrap_or("");
    // (Busy only if Windows calls in while the rules are being set: no rule then.)
    if let Some(said) = RULES.try_lock().ok().and_then(|r| r.say(exe)) {
        return said;
    }
    // A game engine's window, else a game's folder or program, or a window
    // filling the screen without a frame.
    GAME_CLASSES.contains(&class.as_str()) || detect::classify(path.as_deref(), fills_screen(window))
}

/// Whether a window (in front or not) is a game's for certain (see
/// [`detect::surely`]). `games`: the registered ones and the one detected now.
pub fn is_game_window(window: isize, games: &[String]) -> bool {
    let window = window as HWND;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return false;
    }
    let path = program(window, pid);
    let exe = path.as_deref().map(detect::file_name).unwrap_or("");
    detect::surely(path.as_deref(), games.iter().any(|g| g == exe), GAME_CLASSES.contains(&window_class(window).as_str()))
}

/// The program behind a window, looked up once per window.
fn program(window: HWND, pid: u32) -> Option<String> {
    PROGRAMS.with(|p| {
        let mut programs = p.borrow_mut();
        let key = (window as isize, pid);
        if let Some((_, path)) = programs.iter().find(|(k, _)| *k == key) {
            return path.clone();
        }
        if programs.len() >= 16 {
            programs.remove(0);
        }
        let path = program_path(pid);
        programs.push((key, path.clone()));
        path
    })
}

/// The desktop, the taskbar and the like.
const SHELL_CLASSES: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "NotifyIconOverflowWindow", "Windows.UI.Core.CoreWindow"];

/// Windows of game engines.
const GAME_CLASSES: &[&str] = &[
    "SDL_app",
    "UnityWndClass",
    "UnrealWindow",
    "GLFW30",
    "LWJGL",
    "Valve001",
    "RiotWindowClass",
    "CryENGINE",
    "grcWindow",
    "RobloxWin",
    "Cocos2dx",
    // Path of Exile 1 and 2, World of Warcraft, Overwatch, Apex Legends.
    "POEWindowClass",
    "GxWindowClass",
    "TankWindowClass",
    "Respawn001",
];
