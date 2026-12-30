//! The overlay on macOS.
//!
//! - The watch: AppKit's word that another app came to the front
//!   (`NSWorkspaceDidActivateApplicationNotification`, on the main thread).
//! - The overlay's thread draws; AppKit's windows belong to the main thread,
//!   so each picture goes to them through the main dispatch queue (as a
//!   `CGImage`, their layer's contents). They're panels that never bring
//!   RustCord to the front: borderless, see-through, above games on every
//!   Space (fullscreen ones too), clicks going through them unless the
//!   overlay is unlocked or a widget is clickable in game.
//! - The lock shortcut: a Carbon hot key while a game is in front (it needs
//!   no Accessibility permission).
//! - The message box: the unlocked overlay's panel becomes the key window (a
//!   non-activating panel takes the keys without RustCord coming to the
//!   front), and hands the keys back when done.
//!
//! Untested on a real Mac so far (built and checked only).

use super::detect::{self, Rules};
use super::thread::{Cmd, Core, Event, Layer, Platform, Screen, Slot};
use block2::RcBlock;
use dispatch2::{run_on_main, DispatchQueue};
use eframe::egui::{self, vec2};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSCursor, NSEvent, NSEventModifierFlags, NSEventType, NSPanel, NSResponder, NSRunningApplication, NSScreen, NSScreenSaverWindowLevel, NSTrackingArea,
    NSTrackingAreaOptions, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace, NSWorkspaceDidActivateApplicationNotification,
};
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::{kCGColorSpaceSRGB, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo};
use objc2_foundation::{NSBundle, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicIsize, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---- The app in front -------------------------------------------------------------

/// The game in front (its process id), or 0, as the watch last saw it.
static FRONT_GAME: AtomicIsize = AtomicIsize::new(0);
/// RustCord's context, woken when the game in front changes.
static WAKE: OnceLock<egui::Context> = OnceLock::new();
static RULES: Mutex<Rules> = Mutex::new(Rules { games: Vec::new(), off: Vec::new() });
/// The game in front: (its process id, its program's file name, its name).
static INFO: Mutex<Option<(isize, String, String)>> = Mutex::new(None);

/// The watch on the app in front; dropping it stops watching.
pub struct Watch {
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Watch {
    /// On the main thread (RustCord's frame), where AppKit tells about apps.
    pub fn start(ctx: &egui::Context) -> Option<Self> {
        let _ = WAKE.set(ctx.clone());
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let handler = RcBlock::new(|_: NonNull<NSNotification>| look());
        // SAFETY: AppKit's own name, from any sender; the center copies the
        // block, and the observer is removed in Drop.
        let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceDidActivateApplicationNotification), None, None, &handler) };
        look();
        Some(Self { observer })
    }

    /// The game in front (its process id), if a game is in front.
    pub fn game(&self) -> Option<isize> {
        super::thread::dev_game().or(Some(FRONT_GAME.load(SeqCst)).filter(|pid| *pid != 0))
    }

    /// Whether a game seen before is still running.
    pub fn running(&self, game: isize) -> bool {
        NSRunningApplication::runningApplicationWithProcessIdentifier(game as i32).is_some()
    }

    /// Registered Games or the detected game changed: the app in front is looked at again.
    pub fn set_rules(&self, rules: Rules) {
        if let Ok(mut r) = RULES.lock() {
            *r = rules;
        }
        look();
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: An observer this center returned.
        unsafe { NSWorkspace::sharedWorkspace().notificationCenter().removeObserver(self.observer.as_ref()) };
        FRONT_GAME.store(0, SeqCst);
    }
}

/// Another app came to the front: RustCord's frame is woken only when that
/// changes which game (if any) is in front.
fn look() {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication();
    let info = app.as_deref().and_then(game);
    let pid = info.as_ref().map_or(0, |(pid, ..)| *pid);
    if let Ok(mut slot) = INFO.lock() {
        *slot = info;
    }
    if FRONT_GAME.swap(pid, SeqCst) != pid {
        if let Some(ctx) = WAKE.get() {
            ctx.request_repaint();
        }
    }
}

/// The app's process id, program and name, if it's a game.
fn game(app: &NSRunningApplication) -> Option<(isize, String, String)> {
    let pid = app.processIdentifier();
    // RustCord itself isn't a game.
    if pid <= 0 || pid as u32 == std::process::id() {
        return None;
    }
    let program = crate::games::program_of(pid as u32);
    let exe = program.as_ref().map(|(name, _)| name.clone()).unwrap_or_default();
    let is = match RULES.lock().ok().and_then(|r| r.say(&exe)) {
        Some(said) => said,
        // (A game in the App Store's Games category counts as one, unless
        // it's among the apps that are no games.)
        None => detect::classify(program.as_ref().map(|(_, path)| path.as_str()), in_games_category(app)),
    };
    let name = app.localizedName().map(|n| n.to_string()).unwrap_or_default();
    is.then(|| (pid as isize, exe, name))
}

/// The app's bundle files it under Games (`LSApplicationCategoryType`:
/// public.app-category.games, or one of its kinds such as action-games).
fn in_games_category(app: &NSRunningApplication) -> bool {
    let Some(bundle) = app.bundleURL().and_then(|url| NSBundle::bundleWithURL(&url)) else { return false };
    let category = bundle.objectForInfoDictionaryKey(&NSString::from_str("LSApplicationCategoryType"));
    category.and_then(|c| c.downcast::<NSString>().ok()).is_some_and(|c| c.to_string().contains("games"))
}

/// The game in front, for Settings > Game Overlay > Games: its program's
/// file name (lower case) and the app's name.
pub fn game_info(pid: isize) -> Option<(String, String)> {
    let info = INFO.lock().ok()?;
    info.as_ref().filter(|(p, ..)| *p == pid).map(|(_, exe, name)| (exe.clone(), name.clone()))
}

// ---- The overlay's thread --------------------------------------------------------

/// What the overlay's thread is told: RustCord's commands, and the input
/// AppKit hands the panels on the main thread.
enum Msg {
    Cmd(Cmd),
    Pointer {
        layer: u64,
        x: i32,
        y: i32,
        button: Option<(egui::PointerButton, bool)>,
    },
    Gone,
    Wheel(egui::Vec2, egui::MouseWheelUnit),
    Key {
        key: egui::Key,
        pressed: bool,
        repeat: bool,
    },
    Text(String),
    /// The panel with the keyboard lost it (the game was clicked).
    KeyboardLost,
    /// The lock shortcut.
    Toggle,
    Quit,
}

/// The running thread's inbox, for the main thread's callbacks: (which
/// start it is, its sender).
static INBOX: Mutex<Option<(u64, Sender<Msg>)>> = Mutex::new(None);
static STARTS: AtomicU64 = AtomicU64::new(0);
/// The modifier keys (`NSEventModifierFlags`) as of the panels' last event.
static FLAGS: AtomicUsize = AtomicUsize::new(0);
/// The last layer's number.
static LAYERS: AtomicU64 = AtomicU64::new(0);

fn post(msg: Msg) {
    if let Ok(inbox) = INBOX.lock() {
        if let Some((_, sender)) = inbox.as_ref() {
            let _ = sender.send(msg);
        }
    }
}

/// RustCord's end: dropping it closes the panels and ends the thread.
pub struct Handle {
    inbox: Sender<Msg>,
    pub events: Receiver<Event>,
    start: u64,
}

impl Handle {
    pub fn start(main: egui::Context) -> Self {
        let (inbox, messages) = mpsc::channel();
        let (outbox, events) = mpsc::channel();
        let start = STARTS.fetch_add(1, SeqCst) + 1;
        if let Ok(mut slot) = INBOX.lock() {
            *slot = Some((start, inbox.clone()));
        }
        if let Err(e) = std::thread::Builder::new().name("obsidian-overlay".into()).spawn(move || run(main, &messages, outbox)) {
            log::warn!("overlay: couldn't start: {e}");
        }
        Self { inbox, events, start }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.inbox.send(Msg::Cmd(cmd));
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Ok(mut slot) = INBOX.lock() {
            if slot.as_ref().is_some_and(|(start, _)| *start == self.start) {
                *slot = None;
            }
        }
        // (Not waited for: the thread asks the main thread for things.)
        let _ = self.inbox.send(Msg::Quit);
    }
}

fn run(main: egui::Context, messages: &Receiver<Msg>, events: Sender<Event>) {
    let mut core = Core::new(Mac { timer: None, keyboard: None, cursor: egui::CursorIcon::Default }, main, events);
    log::info!("overlay: started");
    'run: loop {
        // Asleep until RustCord or AppKit says something, or egui's time comes.
        let wait = if core.frame_due() { Duration::ZERO } else { core.platform.timer.map_or(Duration::from_secs(60), |t| t.saturating_duration_since(Instant::now())) };
        let mut next = match messages.recv_timeout(wait) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while let Some(msg) = next.take().or_else(|| messages.try_recv().ok()) {
            if matches!(msg, Msg::Quit) {
                break 'run;
            }
            handle(&mut core, msg);
        }
        if core.frame_due() || core.platform.timer.is_some_and(|t| t <= Instant::now()) {
            core.frame();
        }
    }
    core.close();
    log::info!("overlay: closed");
}

fn handle(core: &mut Core<Mac>, msg: Msg) {
    match msg {
        Msg::Cmd(cmd) => core.command(cmd),
        Msg::Pointer { layer, x, y, button } => core.pointer(layer, x, y, button),
        Msg::Gone => core.pointer_gone(),
        Msg::Wheel(delta, unit) => core.wheel(delta, unit),
        Msg::Key { key, pressed, repeat } => core.key(key, pressed, repeat),
        Msg::Text(text) => core.text(&text),
        Msg::KeyboardLost => {
            if core.platform.keyboard.take().is_some() {
                core.keyboard_lost();
            }
        }
        Msg::Toggle => core.toggle(),
        Msg::Quit => {}
    }
}

/// What the overlay's thread asks of AppKit.
struct Mac {
    /// When egui wants its next frame.
    timer: Option<Instant>,
    /// The layer whose panel has the keyboard.
    keyboard: Option<u64>,
    /// The pointer's cursor as last set.
    cursor: egui::CursorIcon,
}

impl Platform for Mac {
    type Layer = MacLayer;

    fn layer(&mut self) -> Option<MacLayer> {
        let id = LAYERS.fetch_add(1, SeqCst) + 1;
        DispatchQueue::main().exec_async(move || {
            // SAFETY: The main queue runs on the main thread.
            let mtm = unsafe { MainThreadMarker::new_unchecked() };
            if let Some(panel) = Panel::new(mtm, id) {
                PANELS.with(|all| all.borrow_mut().insert(id, panel));
            } else {
                log::warn!("overlay: couldn't create a window");
            }
        });
        Some(MacLayer { id, pixels: Vec::new(), size: (0, 0), visible: false })
    }

    /// The screen the game's in front on (the main screen holds the key
    /// window), or the one a debug build's test window asks for.
    fn screen(&self, _: isize) -> Option<Screen> {
        let point = super::thread::dev_screen_point();
        run_on_main(move |mtm| {
            let inside = |s: &NSScreen, (x, y): (i32, i32)| {
                let f = s.frame();
                let (x, y) = (f64::from(x), f64::from(y));
                x >= f.origin.x && y >= f.origin.y && x < f.origin.x + f.size.width && y < f.origin.y + f.size.height
            };
            let asked = point.and_then(|p| NSScreen::screens(mtm).to_vec().into_iter().find(|s| inside(&**s, p)));
            let screen = asked.or_else(|| NSScreen::mainScreen(mtm))?;
            let (f, scale) = (screen.frame(), screen.backingScaleFactor());
            Some(Screen { origin: [f.origin.x as i32, f.origin.y as i32], size: [(f.size.width * scale).round() as i32, (f.size.height * scale).round() as i32], ppp: scale as f32 })
        })
    }

    /// (macOS has no exclusive fullscreen: a fullscreen game is a window on
    /// a Space of its own, which the panels join.)
    fn fills_screen(&self, _: isize) -> bool {
        false
    }

    fn grab_shortcut(&mut self, combo: Option<(u32, u32)>) -> bool {
        run_on_main(move |_| hotkey::set(combo))
    }

    fn take_keyboard(&mut self, layer: &MacLayer) -> bool {
        let id = layer.id;
        let taken = run_on_main(move |_| {
            with_panel(id, |p| {
                let wants = &p.window.ivars().wants_keys;
                wants.set(true);
                p.window.makeKeyWindow();
                wants.set(p.window.isKeyWindow());
                wants.get()
            })
            .unwrap_or(false)
        });
        if taken {
            self.keyboard = Some(id);
        }
        taken
    }

    fn give_back_keyboard(&mut self) {
        let Some(id) = self.keyboard.take() else { return };
        DispatchQueue::main().exec_async(move || {
            with_panel(id, |p| {
                p.window.ivars().wants_keys.set(false);
                if p.window.isKeyWindow() {
                    // (Ordered out, the panel hands the keys back to the app
                    // in front; and it's shown again at once.)
                    p.window.orderOut(None);
                    p.window.orderFrontRegardless();
                }
            });
        });
    }

    fn set_cursor(&mut self, icon: egui::CursorIcon, layers: &[Slot<MacLayer>]) {
        // (Over the game, the game's cursor is left alone.)
        let icon = if layers.iter().any(|s| s.shown && s.clickable) { icon } else { egui::CursorIcon::Default };
        if icon == self.cursor {
            return;
        }
        self.cursor = icon;
        DispatchQueue::main().exec_async(move || {
            use egui::CursorIcon as C;
            let cursor = match icon {
                C::PointingHand => NSCursor::pointingHandCursor(),
                C::Text => NSCursor::IBeamCursor(),
                C::Grab | C::Move | C::AllScroll => NSCursor::openHandCursor(),
                C::Grabbing => NSCursor::closedHandCursor(),
                C::NotAllowed | C::NoDrop => NSCursor::operationNotAllowedCursor(),
                _ => NSCursor::arrowCursor(),
            };
            cursor.set();
        });
    }

    fn modifiers(&self) -> egui::Modifiers {
        let flags = NSEventModifierFlags(FLAGS.load(SeqCst));
        let command = flags.contains(NSEventModifierFlags::Command);
        egui::Modifiers {
            alt: flags.contains(NSEventModifierFlags::Option),
            ctrl: flags.contains(NSEventModifierFlags::Control),
            shift: flags.contains(NSEventModifierFlags::Shift),
            mac_cmd: command,
            command,
        }
    }

    fn frame_in(&mut self, delay: Option<Duration>) {
        self.timer = delay.map(|d| Instant::now() + d);
    }
}

/// One of the panels, as the overlay's thread knows it: the whole screen
/// while unlocked, else a widget.
struct MacLayer {
    id: u64,
    pixels: Vec<u8>,
    size: (usize, usize),
    visible: bool,
}

impl Layer for MacLayer {
    fn id(&self) -> u64 {
        self.id
    }

    fn pixels(&mut self, width: usize, height: usize) -> Option<&mut [u8]> {
        if self.size != (width, height) {
            self.size = (width, height);
            self.pixels = vec![0; width * height * 4];
        }
        Some(&mut self.pixels)
    }

    fn show(&mut self, screen: &Screen, rect: [i32; 4], _: Option<[i32; 4]>) {
        let (w, h) = self.size;
        let Some(image) = image(&self.pixels, w, h) else { return };
        // From the screen's pixels (top down) to AppKit's points (bottom up).
        let p = f64::from(screen.ppp);
        let top = f64::from(screen.origin[1]) + f64::from(screen.size[1]) / p;
        let frame = NSRect::new(NSPoint::new(f64::from(screen.origin[0]) + f64::from(rect[0]) / p, top - f64::from(rect[3]) / p), NSSize::new(w as f64 / p, h as f64 / p));
        let (id, first) = (self.id, !self.visible);
        self.visible = true;
        DispatchQueue::main().exec_async(move || {
            with_panel(id, |panel| panel.show(frame, &image, p, first));
        });
    }

    fn hide(&mut self) {
        if self.visible {
            self.visible = false;
            let id = self.id;
            DispatchQueue::main().exec_async(move || {
                with_panel(id, |p| p.window.orderOut(None));
            });
        }
    }

    fn set_mode(&mut self, clickable: bool, _: bool) {
        let id = self.id;
        DispatchQueue::main().exec_async(move || {
            with_panel(id, |p| p.window.setIgnoresMouseEvents(!clickable));
        });
    }
}

impl Drop for MacLayer {
    fn drop(&mut self) {
        let id = self.id;
        DispatchQueue::main().exec_async(move || {
            if let Some(panel) = PANELS.with(|all| all.borrow_mut().remove(&id)) {
                panel.window.orderOut(None);
                panel.window.close();
            }
        });
    }
}

/// The picture as a `CGImage`: premultiplied BGRA, as the overlay draws it.
fn image(pixels: &[u8], width: usize, height: usize) -> Option<CFRetained<CGImage>> {
    if width == 0 || height == 0 || pixels.len() < width * height * 4 {
        return None;
    }
    let data = CFData::from_bytes(pixels);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    // SAFETY: An immutable constant.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let info = CGBitmapInfo(CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0);
    // SAFETY: `height` rows of `width` 4-byte pixels; no decode array.
    unsafe { CGImage::new(width, height, 8, 32, width * 4, Some(&space), info, Some(&provider), std::ptr::null(), false, CGColorRenderingIntent::RenderingIntentDefault) }
}

// ---- The panels (on the main thread) ----------------------------------------------

thread_local! {
    static PANELS: RefCell<HashMap<u64, Panel>> = RefCell::new(HashMap::new());
}

/// A layer's panel, if it's there.
fn with_panel<R>(id: u64, f: impl FnOnce(&Panel) -> R) -> Option<R> {
    PANELS.with(|all| all.borrow().get(&id).map(f))
}

struct PanelIvars {
    /// Its layer's number.
    id: u64,
    /// The message box asked for the keyboard: only then may it be the key window.
    wants_keys: Cell<bool>,
}

define_class!(
    // SAFETY: NSPanel may be subclassed; the overrides below call through to
    // it, and `OverlayPanel` has no Drop.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiscordObsidianOverlayPanel"]
    #[ivars = PanelIvars]
    struct OverlayPanel;

    unsafe impl NSObjectProtocol for OverlayPanel {}

    impl OverlayPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            self.ivars().wants_keys.get()
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if !forward(self, event) {
                // SAFETY: NSWindow's own handling of the event.
                unsafe { msg_send![super(self), sendEvent: event] }
            }
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // (Cmd+C, Cmd+V and the like come here first, before the Edit menu.)
            if self.ivars().wants_keys.get() && forward(self, event) {
                true
            } else {
                // SAFETY: NSWindow's own.
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            if self.ivars().wants_keys.replace(false) {
                post(Msg::KeyboardLost);
            }
            // SAFETY: NSWindow's own.
            unsafe { msg_send![super(self), resignKeyWindow] }
        }
    }
);

/// A see-through panel above games, and the layer that shows its picture.
struct Panel {
    window: Retained<OverlayPanel>,
    layer: Retained<AnyObject>,
}

impl Panel {
    fn new(mtm: MainThreadMarker, id: u64) -> Option<Self> {
        let this = OverlayPanel::alloc(mtm).set_ivars(PanelIvars { id, wants_keys: Cell::new(false) });
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0));
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: NSPanel's designated initializer.
        let window: Retained<OverlayPanel> = unsafe { msg_send![super(this), initWithContentRect: rect, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] };
        // SAFETY: The Retained keeps it; closing it mustn't release it as well.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setLevel(NSScreenSaverWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setHidesOnDeactivate(false);
        window.setIgnoresMouseEvents(true);
        window.setAcceptsMouseMovedEvents(true);
        let view = window.contentView()?;
        // A layer of its own (layer-hosting), whose contents AppKit leaves alone.
        let class = AnyClass::get(c"CALayer")?;
        // SAFETY: CALayer's `new`, and NSView's `setLayer:` before `setWantsLayer:`.
        let layer: Retained<AnyObject> = unsafe { msg_send![class, new] };
        let _: () = unsafe { msg_send![&*view, setLayer: &*layer] };
        view.setWantsLayer(true);
        // The pointer's moves while another app is in front.
        let options = NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::MouseMoved | NSTrackingAreaOptions::ActiveAlways | NSTrackingAreaOptions::InVisibleRect;
        let owner: &AnyObject = &view;
        // SAFETY: The view owns the area (and keeps it); no user info.
        let area = unsafe { NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), view.bounds(), options, Some(owner), None) };
        view.addTrackingArea(&area);
        Some(Self { window, layer })
    }

    fn show(&self, frame: NSRect, image: &CGImage, scale: f64, order_front: bool) {
        without_animation(|| {
            self.window.setFrame_display(frame, false);
            let contents: *const AnyObject = (image as *const CGImage).cast();
            // SAFETY: A CALayer's contents take a CGImage (and retain it).
            unsafe {
                let _: () = msg_send![&*self.layer, setContents: contents];
                let _: () = msg_send![&*self.layer, setContentsScale: scale];
            }
        });
        if order_front {
            self.window.orderFrontRegardless();
        }
    }
}

/// (Core Animation would fade each new picture in.)
fn without_animation(change: impl FnOnce()) {
    let transaction = AnyClass::get(c"CATransaction");
    if let Some(t) = transaction {
        // SAFETY: CATransaction's class methods, on the main thread.
        unsafe {
            let _: () = msg_send![t, begin];
            let _: () = msg_send![t, setDisableActions: true];
        }
    }
    change();
    if let Some(t) = transaction {
        // SAFETY: As above.
        let _: () = unsafe { msg_send![t, commit] };
    }
}

/// Hands a panel's event to the overlay's thread: true when it was the
/// overlay's alone (the keys, while the message box has them).
fn forward(panel: &OverlayPanel, event: &NSEvent) -> bool {
    let kind = event.r#type();
    FLAGS.store(event.modifierFlags().0, SeqCst);
    let layer = panel.ivars().id;
    // Where the pointer is, in the panel's pixels from its top left.
    let at = || {
        let (frame, scale, p) = (panel.frame(), panel.backingScaleFactor(), event.locationInWindow());
        ((p.x * scale).round() as i32, ((frame.size.height - p.y) * scale).round() as i32)
    };
    let pointer = |button| {
        let (x, y) = at();
        post(Msg::Pointer { layer, x, y, button });
    };
    match kind {
        NSEventType::LeftMouseDown | NSEventType::LeftMouseUp => pointer(Some((egui::PointerButton::Primary, kind == NSEventType::LeftMouseDown))),
        NSEventType::RightMouseDown | NSEventType::RightMouseUp => pointer(Some((egui::PointerButton::Secondary, kind == NSEventType::RightMouseDown))),
        NSEventType::OtherMouseDown | NSEventType::OtherMouseUp if event.buttonNumber() == 2 => pointer(Some((egui::PointerButton::Middle, kind == NSEventType::OtherMouseDown))),
        NSEventType::MouseMoved | NSEventType::MouseEntered | NSEventType::LeftMouseDragged | NSEventType::RightMouseDragged | NSEventType::OtherMouseDragged => pointer(None),
        NSEventType::MouseExited => post(Msg::Gone),
        NSEventType::ScrollWheel => {
            pointer(None);
            let delta = vec2(event.scrollingDeltaX() as f32, event.scrollingDeltaY() as f32);
            // (A touchpad's or Magic Mouse's scrolling comes in points.)
            let unit = if event.hasPreciseScrollingDeltas() { egui::MouseWheelUnit::Point } else { egui::MouseWheelUnit::Line };
            post(Msg::Wheel(delta, unit));
        }
        NSEventType::KeyDown | NSEventType::KeyUp if panel.ivars().wants_keys.get() => {
            let pressed = kind == NSEventType::KeyDown;
            if let Some(key) = egui_key(event.keyCode()) {
                post(Msg::Key { key, pressed, repeat: pressed && event.isARepeat() });
            }
            if pressed && !event.modifierFlags().intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control) {
                // (The arrows and function keys type Unicode's private use characters.)
                let text: String = event.characters().map(|t| t.to_string()).unwrap_or_default().chars().filter(|c| !('\u{f700}'..='\u{f8ff}').contains(c)).collect();
                if !text.is_empty() {
                    post(Msg::Text(text));
                }
            }
            return true;
        }
        _ => {}
    }
    false
}

/// The lock shortcut as a Carbon hot key, on the main thread.
mod hotkey {
    use super::{post, Msg};
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::ptr;

    #[repr(C)]
    struct EventTypeSpec {
        class: u32,
        kind: u32,
    }

    #[repr(C)]
    struct EventHotKeyId {
        signature: u32,
        id: u32,
    }

    type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetApplicationEventTarget() -> *mut c_void;
        fn InstallEventHandler(target: *mut c_void, handler: Handler, count: usize, types: *const EventTypeSpec, data: *mut c_void, out: *mut *mut c_void) -> i32;
        fn RegisterEventHotKey(code: u32, modifiers: u32, id: EventHotKeyId, target: *mut c_void, options: u32, out: *mut *mut c_void) -> i32;
        fn UnregisterEventHotKey(key: *mut c_void) -> i32;
    }

    /// kEventClassKeyboard, kEventHotKeyPressed.
    const KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
    const HOT_KEY_PRESSED: u32 = 5;
    /// Carbon's shiftKey, optionKey and controlKey.
    const SHIFT: u32 = 1 << 9;
    const OPTION: u32 = 1 << 11;
    const CONTROL: u32 = 1 << 12;

    thread_local! {
        static HANDLER: Cell<bool> = const { Cell::new(false) };
        static KEY: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    }

    extern "C" fn pressed(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
        post(Msg::Toggle);
        0
    }

    /// Takes the shortcut (a Windows virtual key and `MOD_*`), or lets it
    /// go: false when it couldn't be taken.
    pub fn set(combo: Option<(u32, u32)>) -> bool {
        let old = KEY.replace(ptr::null_mut());
        if !old.is_null() {
            // SAFETY: A hot key registered below.
            unsafe { UnregisterEventHotKey(old) };
        }
        let Some((vk, mods)) = combo else { return true };
        let Some(code) = super::mac_keycode(vk) else { return false };
        let modifiers =
            [(super::super::MOD_SHIFT, SHIFT), (super::super::MOD_CONTROL, CONTROL), (super::super::MOD_ALT, OPTION)].into_iter().filter(|(bit, _)| mods & bit != 0).fold(0, |all, (_, m)| all | m);
        // SAFETY: The application's event target, on the main thread; the
        // handler stays for as long as RustCord runs.
        unsafe {
            let target = GetApplicationEventTarget();
            if !HANDLER.get() {
                let spec = EventTypeSpec { class: KEYBOARD, kind: HOT_KEY_PRESSED };
                if InstallEventHandler(target, pressed, 1, &spec, ptr::null_mut(), ptr::null_mut()) != 0 {
                    return false;
                }
                HANDLER.set(true);
            }
            let mut key = ptr::null_mut();
            let id = EventHotKeyId { signature: u32::from_be_bytes(*b"RCov"), id: 1 };
            if RegisterEventHotKey(code.into(), modifiers, id, target, 0, &mut key) != 0 {
                return false;
            }
            KEY.set(key);
        }
        true
    }
}

/// Windows' virtual keys (as shortcuts are saved) and the Mac's key codes
/// (`kVK_*`: the key's place on a US keyboard).
const KEYS: &[(u32, u16)] = &[
    // A to Z.
    (0x41, 0x00),
    (0x42, 0x0b),
    (0x43, 0x08),
    (0x44, 0x02),
    (0x45, 0x0e),
    (0x46, 0x03),
    (0x47, 0x05),
    (0x48, 0x04),
    (0x49, 0x22),
    (0x4a, 0x26),
    (0x4b, 0x28),
    (0x4c, 0x25),
    (0x4d, 0x2e),
    (0x4e, 0x2d),
    (0x4f, 0x1f),
    (0x50, 0x23),
    (0x51, 0x0c),
    (0x52, 0x0f),
    (0x53, 0x01),
    (0x54, 0x11),
    (0x55, 0x20),
    (0x56, 0x09),
    (0x57, 0x0d),
    (0x58, 0x07),
    (0x59, 0x10),
    (0x5a, 0x06),
    // 0 to 9.
    (0x30, 0x1d),
    (0x31, 0x12),
    (0x32, 0x13),
    (0x33, 0x14),
    (0x34, 0x15),
    (0x35, 0x17),
    (0x36, 0x16),
    (0x37, 0x1a),
    (0x38, 0x1c),
    (0x39, 0x19),
    // F1 to F20.
    (0x70, 0x7a),
    (0x71, 0x78),
    (0x72, 0x63),
    (0x73, 0x76),
    (0x74, 0x60),
    (0x75, 0x61),
    (0x76, 0x62),
    (0x77, 0x64),
    (0x78, 0x65),
    (0x79, 0x6d),
    (0x7a, 0x67),
    (0x7b, 0x6f),
    (0x7c, 0x69),
    (0x7d, 0x6b),
    (0x7e, 0x71),
    (0x7f, 0x6a),
    (0x80, 0x40),
    (0x81, 0x4f),
    (0x82, 0x50),
    (0x83, 0x5a),
    // Backspace, Tab, Enter, Esc, Space, Page Up, Page Down, End, Home, the
    // arrows, Insert (Help) and Delete.
    (0x08, 0x33),
    (0x09, 0x30),
    (0x0d, 0x24),
    (0x1b, 0x35),
    (0x20, 0x31),
    (0x21, 0x74),
    (0x22, 0x79),
    (0x23, 0x77),
    (0x24, 0x73),
    (0x25, 0x7b),
    (0x26, 0x7e),
    (0x27, 0x7c),
    (0x28, 0x7d),
    (0x2d, 0x72),
    (0x2e, 0x75),
    // The number pad's digits.
    (0x60, 0x52),
    (0x61, 0x53),
    (0x62, 0x54),
    (0x63, 0x55),
    (0x64, 0x56),
    (0x65, 0x57),
    (0x66, 0x58),
    (0x67, 0x59),
    (0x68, 0x5b),
    (0x69, 0x5c),
    // ; = , - . / ` [ \ ] '
    (0xba, 0x29),
    (0xbb, 0x18),
    (0xbc, 0x2b),
    (0xbd, 0x1b),
    (0xbe, 0x2f),
    (0xbf, 0x2c),
    (0xc0, 0x32),
    (0xdb, 0x21),
    (0xdc, 0x2a),
    (0xdd, 0x1e),
    (0xde, 0x27),
];

fn mac_keycode(vk: u32) -> Option<u16> {
    KEYS.iter().find(|(v, _)| *v == vk).map(|(_, code)| *code)
}

/// The keys the message box uses, from the Mac's key codes.
fn egui_key(code: u16) -> Option<egui::Key> {
    use egui::Key as K;
    Some(match code {
        0x33 => K::Backspace,
        0x30 => K::Tab,
        0x24 | 0x4c => K::Enter,
        0x35 => K::Escape,
        0x31 => K::Space,
        0x74 => K::PageUp,
        0x79 => K::PageDown,
        0x77 => K::End,
        0x73 => K::Home,
        0x7b => K::ArrowLeft,
        0x7e => K::ArrowUp,
        0x7c => K::ArrowRight,
        0x7d => K::ArrowDown,
        0x75 => K::Delete,
        // With Cmd: select all, copy, paste, cut, redo and undo.
        0x00 => K::A,
        0x08 => K::C,
        0x09 => K::V,
        0x07 => K::X,
        0x10 => K::Y,
        0x06 => K::Z,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_find_their_keys() {
        // Shift + ` (Discord's), F11 (test windows') and O.
        assert_eq!(mac_keycode(0xc0), Some(0x32));
        assert_eq!(mac_keycode(0x7a), Some(0x67));
        assert_eq!(mac_keycode(0x4f), Some(0x1f));
        // Every key once.
        let mut vks: Vec<u32> = KEYS.iter().map(|(vk, _)| *vk).collect();
        vks.sort_unstable();
        vks.dedup();
        assert_eq!(vks.len(), KEYS.len());
        assert_eq!(egui_key(mac_keycode(0x43).unwrap_or(0xff)), Some(egui::Key::C));
    }
}
