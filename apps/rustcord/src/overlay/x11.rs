//! The overlay on Linux: under X11, and over games under XWayland in a
//! Wayland session (most games run there, Wine's and Proton's included).
//! A native Wayland app in front can't be told about or covered by another
//! app's window, so the overlay doesn't show over one.
//!
//! - The watch: a thread asleep on an X connection of its own until the
//!   active window changes (`_NET_ACTIVE_WINDOW` on the root window).
//! - The overlay's thread: override-redirect windows with a 32-bit visual,
//!   see-through where a compositor runs (without one the overlay stays
//!   off: it would cover the game in black). Clicks go through them (an
//!   empty input shape) unless the overlay is unlocked or a widget is
//!   clickable in game. Each shows a pixmap, so the X server redraws it.
//! - The lock shortcut: a key grab on the root window while a game is in front.
//! - The message box: the input focus on the overlay's window, given back
//!   to the window that had it.
//!
//! Untested on a real Linux desktop so far (built and checked only).

use super::detect::{self, Rules};
use super::thread::{Cmd, Core, Event, Layer, Platform, Screen, Slot};
use eframe::egui::{self, vec2};
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self as xp, AtomEnum, ConnectionExt as _, EventMask, Window};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;
use x11rb::{CURRENT_TIME, NONE};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_ACTIVE_WINDOW,
        _NET_WM_PID,
        _NET_WM_NAME,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        UTF8_STRING,
        _RUSTCORD_WAKE,
        _RUSTCORD_LOOK,
    }
}

/// An X connection, and the unmapped window its thread is woken through.
struct Link {
    conn: RustConnection,
    root: Window,
    screen: usize,
    window: Window,
    atoms: Atoms,
    quit: AtomicBool,
}

impl Link {
    fn open() -> Option<Self> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| log::info!("overlay: no X display ({e}); it shows under X11 and XWayland")).ok()?;
        let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let window = conn.generate_id().ok()?;
        conn.create_window(0, window, root, 0, 0, 1, 1, 0, xp::WindowClass::INPUT_ONLY, 0, &xp::CreateWindowAux::new()).ok()?;
        Some(Self { conn, root, screen, window, atoms, quit: AtomicBool::new(false) })
    }

    /// Wakes the thread asleep on the connection (from any thread).
    fn poke(&self, kind: xp::Atom) {
        let event = xp::ClientMessageEvent::new(32, self.window, kind, [0u32; 5]);
        // (With no event mask, the event goes to the window's own client: this one.)
        let _ = self.conn.send_event(false, self.window, EventMask::NO_EVENT, event);
        let _ = self.conn.flush();
    }
}

// ---- The window in front ------------------------------------------------------------

/// The game window in front, or 0, as the watch last saw it.
static FRONT_GAME: AtomicIsize = AtomicIsize::new(0);
/// RustCord's context, woken when the game in front changes.
static WAKE: OnceLock<egui::Context> = OnceLock::new();
static RULES: Mutex<Rules> = Mutex::new(Rules { games: Vec::new(), off: Vec::new() });
/// The game in front: (its window, its program's file name, its title).
static INFO: Mutex<Option<(isize, String, String)>> = Mutex::new(None);

/// The watch on the window in front; dropping it ends its thread.
pub struct Watch {
    link: Arc<Link>,
}

impl Watch {
    /// `None` (logged) without an X display: the overlay then stays off.
    pub fn start(ctx: &egui::Context) -> Option<Self> {
        let _ = WAKE.set(ctx.clone());
        let link = Arc::new(Link::open()?);
        link.conn.change_window_attributes(link.root, &xp::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE)).ok()?;
        link.conn.flush().ok()?;
        let theirs = link.clone();
        std::thread::Builder::new().name("obsidian-overlay-watch".into()).spawn(move || watch(&theirs)).map_err(|e| log::warn!("overlay: couldn't watch the window in front: {e}")).ok()?;
        Some(Self { link })
    }

    /// The game window in front, if a game is in front.
    pub fn game(&self) -> Option<isize> {
        super::thread::dev_game().or(Some(FRONT_GAME.load(SeqCst)).filter(|w| *w != 0))
    }

    /// Whether the window of a game seen before is still there.
    pub fn running(&self, game: isize) -> bool {
        self.link.conn.get_window_attributes(game as Window).is_ok_and(|asked| asked.reply().is_ok())
    }

    /// Registered Games or the detected game changed: the window in front is looked at again.
    pub fn set_rules(&self, rules: Rules) {
        if let Ok(mut r) = RULES.lock() {
            *r = rules;
        }
        self.link.poke(self.link.atoms._RUSTCORD_LOOK);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.link.quit.store(true, SeqCst);
        self.link.poke(self.link.atoms._RUSTCORD_WAKE);
        FRONT_GAME.store(0, SeqCst);
    }
}

fn watch(link: &Link) {
    look(link);
    loop {
        match link.conn.wait_for_event() {
            Ok(XEvent::PropertyNotify(e)) if e.window == link.root && e.atom == link.atoms._NET_ACTIVE_WINDOW => look(link),
            Ok(XEvent::ClientMessage(e)) if e.window == link.window => {
                if link.quit.load(SeqCst) {
                    break;
                }
                look(link);
            }
            Ok(_) => {}
            Err(e) => {
                log::info!("overlay: lost the X display: {e}");
                break;
            }
        }
    }
    FRONT_GAME.store(0, SeqCst);
}

/// The active window changed: RustCord's frame is woken only when that
/// changes which game (if any) is in front.
fn look(link: &Link) {
    let window = property32(&link.conn, link.root, link.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW.into()).and_then(|v| v.first().copied()).unwrap_or(NONE);
    let info = if window == NONE { None } else { game(link, window) };
    let game = info.as_ref().map_or(0, |_| window as isize);
    if let Ok(mut slot) = INFO.lock() {
        *slot = info.map(|(exe, title)| (game, exe, title));
    }
    if FRONT_GAME.swap(game, SeqCst) != game {
        if let Some(ctx) = WAKE.get() {
            ctx.request_repaint();
        }
    }
}

/// The window's program and title, if it's a game's.
fn game(link: &Link, window: Window) -> Option<(String, String)> {
    let conn = &link.conn;
    let pid = property32(conn, window, link.atoms._NET_WM_PID, AtomEnum::CARDINAL.into()).and_then(|v| v.first().copied());
    // RustCord itself isn't a game, and neither is the desktop or a panel.
    if pid == Some(std::process::id()) {
        return None;
    }
    let kinds = property32(conn, window, link.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM.into()).unwrap_or_default();
    if kinds.first().is_some_and(|k| *k != link.atoms._NET_WM_WINDOW_TYPE_NORMAL) {
        return None;
    }
    let program = pid.and_then(crate::games::program_of);
    let exe = program.as_ref().map(|(name, _)| name.clone()).unwrap_or_default();
    let class = property8(conn, window, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into()).map(|v| String::from_utf8_lossy(&v).to_lowercase()).unwrap_or_default();
    let is = match RULES.lock().ok().and_then(|r| r.say(&exe)) {
        Some(said) => said,
        // Steam names the windows of games it runs with Proton steam_app_<id>.
        None => class.starts_with("steam_app_") || detect::classify(program.as_ref().map(|(_, path)| path.as_str()), fills_screen(link, window)),
    };
    is.then(|| (exe, title(link, window)))
}

fn title(link: &Link, window: Window) -> String {
    let utf8 = property8(&link.conn, window, link.atoms._NET_WM_NAME, link.atoms.UTF8_STRING);
    let name = utf8.or_else(|| property8(&link.conn, window, AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()));
    name.map(|v| String::from_utf8_lossy(&v).trim().to_string()).unwrap_or_default()
}

/// A fullscreen window, or one that covers its whole monitor.
fn fills_screen(link: &Link, window: Window) -> bool {
    let states = property32(&link.conn, window, link.atoms._NET_WM_STATE, AtomEnum::ATOM.into()).unwrap_or_default();
    if states.contains(&link.atoms._NET_WM_STATE_FULLSCREEN) {
        return true;
    }
    let Some(r) = window_rect(&link.conn, window, link.root) else { return false };
    monitors(&link.conn, link.root).iter().any(|(m, _)| r[0] <= m[0] + 2 && r[1] <= m[1] + 2 && r[0] + r[2] >= m[0] + m[2] - 2 && r[1] + r[3] >= m[1] + m[3] - 2)
}

/// The game in front, for Settings > Game Overlay > Games: its program's
/// file name (lower case) and its window's title.
pub fn game_info(window: isize) -> Option<(String, String)> {
    let info = INFO.lock().ok()?;
    info.as_ref().filter(|(w, ..)| *w == window).map(|(_, exe, title)| (exe.clone(), title.clone()))
}

fn property32(conn: &RustConnection, window: Window, property: xp::Atom, kind: xp::Atom) -> Option<Vec<u32>> {
    let reply = conn.get_property(false, window, property, kind, 0, 64).ok()?.reply().ok()?;
    let values = reply.value32()?.collect();
    Some(values)
}

fn property8(conn: &RustConnection, window: Window, property: xp::Atom, kind: xp::Atom) -> Option<Vec<u8>> {
    let reply = conn.get_property(false, window, property, kind, 0, 1024).ok()?.reply().ok()?;
    (reply.format == 8 && !reply.value.is_empty()).then_some(reply.value)
}

/// A window's place on the root window: [x, y, width, height].
fn window_rect(conn: &RustConnection, window: Window, root: Window) -> Option<[i32; 4]> {
    let g = conn.get_geometry(window).ok()?.reply().ok()?;
    let at = conn.translate_coordinates(window, root, 0, 0).ok()?.reply().ok()?;
    Some([at.dst_x.into(), at.dst_y.into(), g.width.into(), g.height.into()])
}

/// The monitors: ([x, y, width, height], primary).
fn monitors(conn: &RustConnection, root: Window) -> Vec<([i32; 4], bool)> {
    let Some(reply) = conn.randr_get_monitors(root, true).ok().and_then(|c| c.reply().ok()) else { return Vec::new() };
    reply.monitors.iter().map(|m| ([m.x.into(), m.y.into(), m.width.into(), m.height.into()], m.primary)).collect()
}

// ---- The overlay's thread --------------------------------------------------------

/// RustCord's end: dropping it closes the windows and ends the thread.
pub struct Handle {
    commands: Sender<Cmd>,
    pub events: Receiver<Event>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    /// The thread's connection, once it's open.
    link: OnceLock<Arc<Link>>,
    /// Asked to close (maybe before the connection was open).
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
            self.wake();
        }
    }

    fn wake(&self) {
        if let Some(link) = self.shared.link.get() {
            link.poke(link.atoms._RUSTCORD_WAKE);
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.quit.store(true, SeqCst);
        self.wake();
    }
}

fn run(main: egui::Context, commands: Receiver<Cmd>, events: Sender<Event>, shared: &Shared) {
    let Some(link) = Link::open() else { return };
    let Some(x11) = X11::new(Arc::new(link)) else { return };
    let link = x11.link.clone();
    let _ = shared.link.set(link.clone());
    let mut core = Core::new(x11, main, events);
    log::info!("overlay: started");
    let conn = &link.conn;
    while !shared.quit.load(SeqCst) {
        while let Ok(Some(event)) = conn.poll_for_event() {
            handle(&mut core, event);
        }
        while let Ok(cmd) = commands.try_recv() {
            core.command(cmd);
        }
        if core.platform.follow_at.is_some_and(|t| t <= Instant::now()) {
            core.platform.follow_at = Some(Instant::now() + super::thread::FOLLOW);
            core.follow();
        }
        if core.frame_due() || core.platform.timer.is_some_and(|t| t <= Instant::now()) {
            core.frame();
        }
        if conn.flush().is_err() {
            log::info!("overlay: lost the X display");
            break;
        }
        // (Replies read while drawing may have brought events along.)
        if let Ok(Some(event)) = conn.poll_for_event() {
            handle(&mut core, event);
            continue;
        }
        if core.frame_due() {
            continue;
        }
        // Asleep until the X server or RustCord says something, egui's time
        // comes or the game's window is due a look.
        let next = [core.platform.timer, core.platform.follow_at].into_iter().flatten().min();
        let timeout = next.map_or(-1, |t| t.saturating_duration_since(Instant::now()).as_millis().min(60_000) as i32);
        let mut fd = libc::pollfd { fd: conn.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd, for a socket the connection keeps open.
        unsafe { libc::poll(&mut fd, 1, timeout) };
    }
    core.close();
    let _ = conn.flush();
    log::info!("overlay: closed");
}

fn handle(core: &mut Core<X11>, event: XEvent) {
    match event {
        XEvent::ButtonPress(e) | XEvent::ButtonRelease(e) => {
            core.platform.state = e.state.into();
            let pressed = e.response_type & 0x7f == xp::BUTTON_PRESS_EVENT;
            let (x, y) = (e.event_x.into(), e.event_y.into());
            match e.detail {
                1 => core.pointer(e.event.into(), x, y, Some((egui::PointerButton::Primary, pressed))),
                2 => core.pointer(e.event.into(), x, y, Some((egui::PointerButton::Middle, pressed))),
                3 => core.pointer(e.event.into(), x, y, Some((egui::PointerButton::Secondary, pressed))),
                // The wheel: a press per notch (4 up, 5 down, 6 left, 7 right).
                4..=7 if pressed => {
                    core.pointer(e.event.into(), x, y, None);
                    let lines = match e.detail {
                        4 => vec2(0.0, 1.0),
                        5 => vec2(0.0, -1.0),
                        6 => vec2(1.0, 0.0),
                        _ => vec2(-1.0, 0.0),
                    };
                    core.wheel(lines, egui::MouseWheelUnit::Line);
                }
                _ => {}
            }
        }
        XEvent::MotionNotify(e) => {
            core.platform.state = e.state.into();
            core.pointer(e.event.into(), e.event_x.into(), e.event_y.into(), None);
        }
        XEvent::LeaveNotify(e) if e.mode == xp::NotifyMode::NORMAL && core.is_layer(e.event.into()) => core.pointer_gone(),
        XEvent::KeyPress(e) | XEvent::KeyRelease(e) => {
            let pressed = e.response_type & 0x7f == xp::KEY_PRESS_EVENT;
            key(core, &e, pressed);
        }
        XEvent::FocusOut(e) if e.mode == xp::NotifyMode::NORMAL && core.platform.keyboard.is_some_and(|(w, _)| w == e.event) => {
            core.platform.keyboard = None;
            core.keyboard_lost();
        }
        XEvent::Expose(e) if e.count == 0 && core.is_layer(e.window.into()) => core.request_frame(),
        // The game's window moved.
        XEvent::ConfigureNotify(e) if core.platform.followed == Some(e.window) => core.follow(),
        XEvent::MappingNotify(_) => {
            if let Some(keymap) = Keymap::load(&core.platform.link.conn) {
                core.platform.keymap = keymap;
            }
        }
        _ => {}
    }
}

fn key(core: &mut Core<X11>, e: &xp::KeyPressEvent, pressed: bool) {
    let state: u16 = e.state.into();
    core.platform.state = state;
    // A held key repeats as a release and a press at the same time.
    let repeat = pressed && core.platform.released == Some((e.detail, e.time));
    if !pressed {
        core.platform.released = Some((e.detail, e.time));
    }
    // The lock shortcut, grabbed on the root window.
    if e.event == core.platform.link.root {
        if pressed && !repeat && core.platform.hotkey.is_some_and(|(code, mods)| code == e.detail && state & MODS == mods) {
            core.toggle();
        }
        return;
    }
    if !core.has_keyboard() {
        return;
    }
    let sym = core.platform.keymap.keysym(e.detail, state);
    if let Some(key) = egui_key(sym) {
        core.key(key, pressed, repeat);
    }
    if pressed && state & (CONTROL | ALT) == 0 {
        if let Some(c) = xkeysym::Keysym::new(sym).key_char() {
            core.text(c.encode_utf8(&mut [0; 4]));
        }
    }
}

const SHIFT: u16 = 1;
const LOCK: u16 = 1 << 1;
const CONTROL: u16 = 1 << 2;
/// Mod1: Alt.
const ALT: u16 = 1 << 3;
/// Mod2: Num Lock.
const NUM_LOCK: u16 = 1 << 4;
/// Mod5: AltGr (ISO_Level3_Shift).
const ALT_GR: u16 = 1 << 7;
/// The modifiers a shortcut is made of.
const MODS: u16 = SHIFT | CONTROL | ALT;

/// What the overlay's thread asks of the X server.
struct X11 {
    link: Arc<Link>,
    visual: xp::Visualid,
    colormap: xp::Colormap,
    /// Pixels per point: Xft.dpi / 96, as RustCord's own window has it.
    ppp: f32,
    /// The server takes pixels most significant byte first.
    msb: bool,
    keymap: Keymap,
    /// The modifiers and buttons as of the last event.
    state: u16,
    /// The last key released, and when (to tell a held key's repeats).
    released: Option<(u8, xp::Timestamp)>,
    /// The lock shortcut as grabbed: (keycode, modifiers).
    hotkey: Option<(u8, u16)>,
    /// The message box has the keyboard: (the overlay's window, the window
    /// that had the input focus before).
    keyboard: Option<(Window, Window)>,
    /// When egui wants its next frame.
    timer: Option<Instant>,
    /// When the game's window is looked at next (while there is one), and
    /// that window, whose moves the server tells.
    follow_at: Option<Instant>,
    followed: Option<Window>,
    cursor_font: Option<xp::Font>,
    cursors: HashMap<u16, xp::Cursor>,
}

impl X11 {
    fn new(link: Arc<Link>) -> Option<Self> {
        let conn = &link.conn;
        let setup = conn.setup();
        let screen = setup.roots.get(link.screen)?;
        let visual = screen.allowed_depths.iter().filter(|d| d.depth == 32).flat_map(|d| &d.visuals).find(|v| v.class == xp::VisualClass::TRUE_COLOR)?.visual_id;
        // See-through windows need a compositor (`_NET_WM_CM_S<screen>` held).
        let cm = conn.intern_atom(false, format!("_NET_WM_CM_S{}", link.screen).as_bytes()).ok()?.reply().ok()?.atom;
        if conn.get_selection_owner(cm).ok()?.reply().ok()?.owner == NONE {
            log::info!("overlay: no compositor is running, so it couldn't be see-through; it stays off");
            return None;
        }
        if conn.extension_information(shape::X11_EXTENSION_NAME).ok().flatten().is_none() {
            log::info!("overlay: the X server has no SHAPE extension, so clicks couldn't go through; it stays off");
            return None;
        }
        let colormap = conn.generate_id().ok()?;
        conn.create_colormap(xp::ColormapAlloc::NONE, colormap, screen.root, visual).ok()?;
        let ppp = xft_dpi(conn, screen.root).map_or(1.0, |dpi| (dpi / 96.0).clamp(0.5, 4.0));
        let msb = setup.image_byte_order == xp::ImageOrder::MSB_FIRST;
        let keymap = Keymap::load(conn)?;
        Some(Self { link, visual, colormap, ppp, msb, keymap, state: 0, released: None, hotkey: None, keyboard: None, timer: None, follow_at: None, followed: None, cursor_font: None, cursors: HashMap::new() })
    }

    /// One of the cursor font's glyphs, made once.
    fn cursor(&mut self, glyph: u16) -> Option<xp::Cursor> {
        if let Some(c) = self.cursors.get(&glyph) {
            return Some(*c);
        }
        let conn = &self.link.conn;
        let font = match self.cursor_font {
            Some(f) => f,
            None => {
                let f = conn.generate_id().ok()?;
                conn.open_font(f, b"cursor").ok()?;
                *self.cursor_font.insert(f)
            }
        };
        let c = conn.generate_id().ok()?;
        conn.create_glyph_cursor(c, font, font, glyph, glyph + 1, 0, 0, 0, 0xffff, 0xffff, 0xffff).ok()?;
        self.cursors.insert(glyph, c);
        Some(c)
    }
}

impl Platform for X11 {
    type Layer = XLayer;

    fn layer(&mut self) -> Option<XLayer> {
        let conn = &self.link.conn;
        let window = conn.generate_id().ok()?;
        let mask = EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::LEAVE_WINDOW
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::FOCUS_CHANGE
            | EventMask::EXPOSURE;
        let aux = xp::CreateWindowAux::new().background_pixel(0).border_pixel(0).override_redirect(1).colormap(self.colormap).event_mask(mask);
        conn.create_window(32, window, self.link.root, 0, 0, 1, 1, 0, xp::WindowClass::INPUT_OUTPUT, self.visual, &aux).ok()?.check().ok()?;
        // Clicks go through until it's made clickable.
        conn.shape_rectangles(shape::SO::SET, shape::SK::INPUT, xp::ClipOrdering::UNSORTED, window, 0, 0, &[]).ok()?;
        let gc = conn.generate_id().ok()?;
        conn.create_gc(gc, window, &xp::CreateGCAux::new()).ok()?;
        Some(XLayer { link: self.link.clone(), window, gc, pixmap: None, pixels: Vec::new(), size: (0, 0), visible: false, msb: self.msb })
    }

    fn screen(&self, game: isize) -> Option<Screen> {
        let conn = &self.link.conn;
        let monitors = monitors(conn, self.link.root);
        let point = super::thread::dev_screen_point().or_else(|| {
            let r = window_rect(conn, Window::try_from(game).ok().filter(|w| *w != NONE)?, self.link.root)?;
            Some((r[0] + r[2] / 2, r[1] + r[3] / 2))
        });
        let inside = |m: &[i32; 4], (x, y): (i32, i32)| x >= m[0] && y >= m[1] && x < m[0] + m[2] && y < m[1] + m[3];
        let found = point.and_then(|p| monitors.iter().find(|(m, _)| inside(m, p))).or_else(|| monitors.iter().find(|(_, primary)| *primary)).or(monitors.first());
        let [x, y, w, h] = match found {
            Some((m, _)) => *m,
            None => {
                let s = conn.setup().roots.get(self.link.screen)?;
                [0, 0, s.width_in_pixels.into(), s.height_in_pixels.into()]
            }
        };
        let screen = Screen { origin: [x, y], size: [w, h], ppp: self.ppp };
        // (A windowed game: over its window, not the whole monitor.)
        let window = Window::try_from(game).ok().filter(|w| *w != NONE && super::thread::dev_screen_point().is_none());
        let window = window.and_then(|w| window_rect(conn, w, self.link.root)).map(|r| [r[0], r[1], r[0] + r[2], r[1] + r[3]]);
        Some(screen.over(window))
    }

    fn fills_screen(&self, game: isize) -> bool {
        Window::try_from(game).is_ok_and(|w| fills_screen(&self.link, w))
    }

    fn grab_shortcut(&mut self, combo: Option<(u32, u32)>) -> bool {
        let conn = &self.link.conn;
        let root = self.link.root;
        if let Some((code, mods)) = self.hotkey.take() {
            for extra in [0, LOCK, NUM_LOCK, LOCK | NUM_LOCK] {
                let _ = conn.ungrab_key(code, root, (mods | extra).into());
            }
        }
        let Some((vk, m)) = combo else { return true };
        let Some(code) = vk_keysym(vk).and_then(|sym| self.keymap.keycode(sym)) else { return false };
        let mods = [(super::MOD_SHIFT, SHIFT), (super::MOD_CONTROL, CONTROL), (super::MOD_ALT, ALT)].into_iter().filter(|(bit, _)| m & bit != 0).fold(0, |all, (_, x)| all | x);
        // (Grabs are for exact modifiers: also with Caps Lock and Num Lock on.)
        let mut ok = true;
        for extra in [0, LOCK, NUM_LOCK, LOCK | NUM_LOCK] {
            let grabbed = conn.grab_key(false, root, (mods | extra).into(), code, xp::GrabMode::ASYNC, xp::GrabMode::ASYNC).map_err(drop).and_then(|c| c.check().map_err(drop));
            ok &= grabbed.is_ok();
        }
        self.hotkey = Some((code, mods));
        if !ok {
            self.grab_shortcut(None);
        }
        ok
    }

    fn take_keyboard(&mut self, layer: &XLayer) -> bool {
        let conn = &self.link.conn;
        let Some(before) = conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus) else { return false };
        if conn.set_input_focus(xp::InputFocus::PARENT, layer.window, CURRENT_TIME).is_err() {
            return false;
        }
        let now = conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus);
        if now != Some(layer.window) {
            return false;
        }
        self.keyboard = Some((layer.window, before));
        true
    }

    fn give_back_keyboard(&mut self) {
        let Some((window, before)) = self.keyboard.take() else { return };
        let conn = &self.link.conn;
        let focus = conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus);
        // (1 is PointerRoot: the focus follows the pointer.)
        if focus == Some(window) && before > 1 {
            let _ = conn.set_input_focus(xp::InputFocus::PARENT, before, CURRENT_TIME);
        }
    }

    fn set_cursor(&mut self, icon: egui::CursorIcon, layers: &[Slot<XLayer>]) {
        use egui::CursorIcon as C;
        // The cursor font's glyphs: hand2, xterm, fleur, crossed_circle, left_ptr.
        let glyph = match icon {
            C::PointingHand => 60,
            C::Text => 152,
            C::Grab | C::Grabbing | C::Move | C::AllScroll => 52,
            C::NotAllowed | C::NoDrop => 32,
            _ => 68,
        };
        let Some(cursor) = self.cursor(glyph) else { return };
        for slot in layers.iter().filter(|s| s.shown && s.clickable) {
            let _ = self.link.conn.change_window_attributes(slot.layer.window, &xp::ChangeWindowAttributesAux::new().cursor(cursor));
        }
    }

    fn modifiers(&self) -> egui::Modifiers {
        let ctrl = self.state & CONTROL != 0;
        egui::Modifiers { alt: self.state & ALT != 0, ctrl, shift: self.state & SHIFT != 0, mac_cmd: false, command: ctrl }
    }

    fn frame_in(&mut self, delay: Option<Duration>) {
        self.timer = delay.map(|d| Instant::now() + d);
    }

    fn follow(&mut self, game: Option<isize>) {
        self.follow_at = game.map(|_| Instant::now() + super::thread::FOLLOW);
        let game = game.and_then(|g| Window::try_from(g).ok());
        for (window, mask) in [(self.followed.filter(|w| Some(*w) != game), EventMask::NO_EVENT), (game.filter(|w| Some(*w) != self.followed), EventMask::STRUCTURE_NOTIFY)] {
            if let Some(w) = window {
                let _ = self.link.conn.change_window_attributes(w, &xp::ChangeWindowAttributesAux::new().event_mask(mask));
            }
        }
        self.followed = game;
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        let conn = &self.link.conn;
        for c in self.cursors.values() {
            let _ = conn.free_cursor(*c);
        }
        if let Some(f) = self.cursor_font {
            let _ = conn.close_font(f);
        }
        let _ = conn.free_colormap(self.colormap);
        let _ = conn.flush();
    }
}

/// One override-redirect window: the whole screen while unlocked, else a widget.
struct XLayer {
    link: Arc<Link>,
    window: Window,
    gc: xp::Gcontext,
    /// What it shows (the server draws it again whenever it needs to).
    pixmap: Option<(xp::Pixmap, (usize, usize))>,
    pixels: Vec<u8>,
    size: (usize, usize),
    visible: bool,
    msb: bool,
}

impl Layer for XLayer {
    fn id(&self) -> u64 {
        self.window.into()
    }

    fn pixels(&mut self, width: usize, height: usize) -> Option<&mut [u8]> {
        if self.size != (width, height) {
            self.size = (width, height);
            self.pixels = vec![0; width * height * 4];
        }
        Some(&mut self.pixels)
    }

    fn show(&mut self, screen: &Screen, rect: [i32; 4], part: Option<[i32; 4]>) {
        let conn = &self.link.conn;
        let (w, h) = self.size;
        if w == 0 || h == 0 {
            return;
        }
        // The rows that are new.
        let part = part.filter(|_| self.visible && self.pixmap.is_some_and(|(_, size)| size == (w, h)));
        let (top, bottom) = part.map_or((0, h), |[_, t, _, b]| ((t.max(0) as usize).min(h), (b.max(0) as usize).min(h)));
        if top >= bottom {
            return;
        }
        if self.pixmap.is_none_or(|(_, size)| size != (w, h)) {
            if let Some((old, _)) = self.pixmap.take() {
                let _ = conn.free_pixmap(old);
            }
            let Ok(p) = conn.generate_id() else { return };
            if conn.create_pixmap(32, p, self.window, w as u16, h as u16).is_err() {
                return;
            }
            self.pixmap = Some((p, (w, h)));
            let _ = conn.change_window_attributes(self.window, &xp::ChangeWindowAttributesAux::new().background_pixmap(p));
        }
        let Some((pixmap, _)) = self.pixmap else { return };
        let row = w * 4;
        let new = &mut self.pixels[top * row..bottom * row];
        if self.msb {
            // ARGB from the most significant byte: each pixel's bytes the other way round.
            new.chunks_exact_mut(4).for_each(<[u8]>::reverse);
        }
        // In strips the server takes in one request each.
        let rows = (conn.maximum_request_bytes().saturating_sub(64) / row).max(1);
        for (i, strip) in new.chunks(rows * row).enumerate() {
            let _ = conn.put_image(xp::ImageFormat::Z_PIXMAP, pixmap, self.gc, w as u16, (strip.len() / row) as u16, 0, (top + i * rows) as i16, 0, 32, strip);
        }
        if self.msb {
            // (The next frame may draw over a part of it.)
            new.chunks_exact_mut(4).for_each(<[u8]>::reverse);
        }
        if part.is_some() {
            let _ = conn.clear_area(false, self.window, 0, top as i16, 0, (bottom - top) as u16);
            return;
        }
        let place = xp::ConfigureWindowAux::new().x(screen.origin[0] + rect[0]).y(screen.origin[1] + rect[1]).width(w as u32).height(h as u32).stack_mode(xp::StackMode::ABOVE);
        let _ = conn.configure_window(self.window, &place);
        if !self.visible {
            self.visible = true;
            let _ = conn.map_window(self.window);
        }
        let _ = conn.clear_area(false, self.window, 0, 0, 0, 0);
    }

    fn hide(&mut self) {
        if self.visible {
            self.visible = false;
            let _ = self.link.conn.unmap_window(self.window);
        }
    }

    fn set_mode(&mut self, clickable: bool, _: bool) {
        let conn = &self.link.conn;
        let _ = if clickable {
            // (No mask: the whole window takes the pointer.)
            conn.shape_mask(shape::SO::SET, shape::SK::INPUT, self.window, 0, 0, NONE)
        } else {
            conn.shape_rectangles(shape::SO::SET, shape::SK::INPUT, xp::ClipOrdering::UNSORTED, self.window, 0, 0, &[])
        };
    }
}

impl Drop for XLayer {
    fn drop(&mut self) {
        let conn = &self.link.conn;
        if let Some((p, _)) = self.pixmap {
            let _ = conn.free_pixmap(p);
        }
        let _ = conn.free_gc(self.gc);
        let _ = conn.destroy_window(self.window);
    }
}

/// The keyboard's keysyms, by keycode.
struct Keymap {
    min: u8,
    per: usize,
    syms: Vec<u32>,
}

impl Keymap {
    fn load(conn: &RustConnection) -> Option<Self> {
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let reply = conn.get_keyboard_mapping(min, max.saturating_sub(min).saturating_add(1)).ok()?.reply().ok()?;
        Some(Self { min, per: reply.keysyms_per_keycode.into(), syms: reply.keysyms })
    }

    /// What a key types with the modifiers held (Shift, Caps Lock, AltGr).
    fn keysym(&self, code: u8, state: u16) -> u32 {
        let at = usize::from(code.saturating_sub(self.min)) * self.per;
        let sym = |i: usize| self.syms.get(at + i).copied().filter(|s| *s != 0);
        // (AltGr's levels come after both groups' first two.)
        let (low, high) = if state & ALT_GR != 0 && self.per > 4 { (4, 5) } else { (0, 1) };
        let Some(base) = sym(low).or(sym(0)) else { return 0 };
        let letter = xkeysym::Keysym::new(base).key_char().is_some_and(char::is_alphabetic);
        let shifted = (state & SHIFT != 0) ^ (letter && state & LOCK != 0);
        if !shifted {
            return base;
        }
        sym(high).unwrap_or_else(|| xkeysym::Keysym::new(base).key_char().and_then(|c| c.to_uppercase().next()).map_or(base, |c| u32::from(c)))
    }

    /// The first key that types `sym`.
    fn keycode(&self, sym: u32) -> Option<u8> {
        let per = self.per.max(1);
        let i = self.syms.chunks(per).position(|k| k.iter().take(2).any(|s| *s == sym))?;
        u8::try_from(i).ok()?.checked_add(self.min)
    }
}

/// Windows' virtual keys (as shortcuts are saved) to X keysyms.
fn vk_keysym(vk: u32) -> Option<u32> {
    Some(match vk {
        // Letters (lower case) and digits.
        0x41..=0x5a => vk + 0x20,
        0x30..=0x39 => vk,
        // F1 to F24.
        0x70..=0x87 => 0xffbe + (vk - 0x70),
        0x08 => 0xff08,
        0x09 => 0xff09,
        0x0d => 0xff0d,
        0x13 => 0xff13,
        0x1b => 0xff1b,
        0x20 => 0x20,
        0x21 => 0xff55,
        0x22 => 0xff56,
        0x23 => 0xff57,
        0x24 => 0xff50,
        0x25 => 0xff51,
        0x26 => 0xff52,
        0x27 => 0xff53,
        0x28 => 0xff54,
        0x2d => 0xff63,
        0x2e => 0xffff,
        // The number pad's digits.
        0x60..=0x69 => 0xffb0 + (vk - 0x60),
        0x91 => 0xff14,
        // ; = , - . / ` [ \ ] '
        0xba => 0x3b,
        0xbb => 0x3d,
        0xbc => 0x2c,
        0xbd => 0x2d,
        0xbe => 0x2e,
        0xbf => 0x2f,
        0xc0 => 0x60,
        0xdb => 0x5b,
        0xdc => 0x5c,
        0xdd => 0x5d,
        0xde => 0x27,
        _ => return None,
    })
}

/// The keys the message box uses, from X keysyms.
fn egui_key(sym: u32) -> Option<egui::Key> {
    use egui::Key as K;
    Some(match sym {
        0xff08 => K::Backspace,
        0xff09 | 0xfe20 => K::Tab,
        0xff0d | 0xff8d => K::Enter,
        0xff1b => K::Escape,
        0x20 => K::Space,
        0xff55 => K::PageUp,
        0xff56 => K::PageDown,
        0xff57 => K::End,
        0xff50 => K::Home,
        0xff51 => K::ArrowLeft,
        0xff52 => K::ArrowUp,
        0xff53 => K::ArrowRight,
        0xff54 => K::ArrowDown,
        0xff63 => K::Insert,
        0xffff => K::Delete,
        // With Ctrl: select all, copy, paste, cut, redo and undo.
        0x61 | 0x41 => K::A,
        0x63 | 0x43 => K::C,
        0x76 | 0x56 => K::V,
        0x78 | 0x58 => K::X,
        0x79 | 0x59 => K::Y,
        0x7a | 0x5a => K::Z,
        _ => return None,
    })
}

/// The screen's DPI, from the X resources (`Xft.dpi`).
fn xft_dpi(conn: &RustConnection, root: Window) -> Option<f32> {
    let reply = conn.get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 100_000).ok()?.reply().ok()?;
    let text = String::from_utf8_lossy(&reply.value);
    text.lines().find_map(|l| l.strip_prefix("Xft.dpi:")).and_then(|v| v.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_find_their_keys() {
        // Shift + ` (Discord's) and F11 (test windows').
        assert_eq!(vk_keysym(0xc0), Some(0x60));
        assert_eq!(vk_keysym(0x7a), Some(0xffc8));
        assert_eq!(vk_keysym(0x4f), Some(0x6f));
        // A keyboard with ` on keycode 49 (with ~ shifted) and o on 32.
        let mut syms = vec![0; (60 - 8) * 2];
        syms[(49 - 8) * 2] = 0x60;
        syms[(49 - 8) * 2 + 1] = 0x7e;
        syms[(32 - 8) * 2] = 0x6f;
        syms[(32 - 8) * 2 + 1] = 0x4f;
        let map = Keymap { min: 8, per: 2, syms };
        assert_eq!(map.keycode(0x60), Some(49));
        assert_eq!(map.keysym(49, SHIFT), 0x7e);
        assert_eq!(map.keysym(32, 0), 0x6f);
        assert_eq!(map.keysym(32, LOCK), 0x4f);
        assert_eq!(map.keysym(32, SHIFT | LOCK), 0x6f);
    }
}
