//! The overlay's thread, the same on every system: what RustCord sends it,
//! the overlay's own egui, and a frame drawn on the CPU whenever something
//! in it changed: unlocked into one window over the whole screen, locked
//! into a small click-through window per pinned widget.
//!
//! The system's part ([`Platform`]: `win.rs`, `x11.rs`, `mac.rs`) makes those
//! windows, runs the thread's loop, and hands it the pointer and the keys.

use super::model::{Action, ImageKey, Model};
use super::raster::{self, Textures};
use super::ui;
use eframe::egui::{self, pos2, vec2, Pos2, Rect, Vec2};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the overlay's thread needs from the settings.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The lock shortcut: a Windows virtual key and `MOD_*` modifiers.
    pub key: u32,
    pub mods: u32,
}

pub enum Cmd {
    Config(Config),
    /// The game the overlay is over (its screen is the overlay's); 0: none.
    Target(isize),
    Model(Arc<Model>),
    /// A picture, sent once (premultiplied, round where it should be).
    Image(ImageKey, Arc<egui::ColorImage>),
    Unlock(bool),
}

/// What the overlay tells RustCord.
pub enum Event {
    Unlocked(bool),
    Actions(Vec<Action>),
}

/// The screen the overlay is on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    /// Its top left corner on the desktop and its size, in pixels (on
    /// macOS the origin is its bottom left corner, in AppKit's points).
    pub origin: [i32; 2],
    pub size: [i32; 2],
    /// Pixels per point (its scale).
    pub ppp: f32,
}

impl Screen {
    /// The part of it a game's window covers (`window`: [left, top, right,
    /// bottom] on the desktop), so the overlay is on the game and not in the
    /// screen's corners around it. A window too small for the overlay's
    /// parts leaves it on the whole screen.
    pub fn over(self, window: Option<[i32; 4]>) -> Self {
        const LEAST: [f32; 2] = [480.0, 270.0];
        let Some([left, top, right, bottom]) = window else { return self };
        let ([x, y], [w, h]) = (self.origin, self.size);
        let (left, top, right, bottom) = (left.max(x), top.max(y), right.min(x + w), bottom.min(y + h));
        let size = [right - left, bottom - top];
        if size.iter().zip(LEAST).any(|(px, least)| (*px as f32) < least * self.ppp) {
            return self;
        }
        Self { origin: [left, top], size, ppp: self.ppp }
    }
}

/// How often a game's window is looked at, to follow it when it moves.
#[cfg(any(windows, target_os = "linux"))]
pub const FOLLOW: Duration = Duration::from_millis(200);

/// One of the system's see-through, always-on-top windows.
pub trait Layer {
    /// What tells it from the others (its window's handle).
    fn id(&self) -> u64;
    /// Its picture: `width` × `height` premultiplied BGRA pixels, rows top
    /// down, kept between frames (`None` if it couldn't be made).
    fn pixels(&mut self, width: usize, height: usize) -> Option<&mut [u8]>;
    /// Puts its picture at `rect` (pixels from the screen's top left) and
    /// shows it. `part`: only this part of the picture is new, and the window
    /// is where it was.
    fn show(&mut self, screen: &Screen, rect: [i32; 4], part: Option<[i32; 4]>);
    fn hide(&mut self);
    /// Takes the pointer (else clicks go through to the game); `shell`: the
    /// unlocked overlay's whole-screen window.
    fn set_mode(&mut self, clickable: bool, shell: bool);
}

/// What the overlay's thread asks of the system.
pub trait Platform {
    type Layer: Layer;
    fn layer(&mut self) -> Option<Self::Layer>;
    /// Where the overlay goes: the window of `game` on its screen (0: none, the
    /// main screen), or the screen a debug build's test window asks for.
    fn screen(&self, game: isize) -> Option<Screen>;
    /// The game covers its whole screen without a frame (it may be in exclusive fullscreen).
    fn fills_screen(&self, game: isize) -> bool;
    /// Takes the lock shortcut from the game, or lets it go (`None`): false
    /// when another app holds it.
    fn grab_shortcut(&mut self, combo: Option<(u32, u32)>) -> bool;
    /// Gives the message box the keyboard, in `layer` (the whole-screen
    /// window): false when the system wouldn't.
    fn take_keyboard(&mut self, layer: &Self::Layer) -> bool;
    /// The keyboard goes back to the window that had it (the game).
    fn give_back_keyboard(&mut self);
    /// Whether the unlocked overlay comes to the front of `game` (Windows: a
    /// game in front reads the mouse and the keys itself, also what's clicked
    /// in the overlay).
    fn comes_to_front(&self, _game: isize) -> bool {
        false
    }
    /// The game's window is minimised.
    fn minimized(&self, _game: isize) -> bool {
        false
    }
    /// The pointer goes back to the game (the overlay locked mid-drag).
    fn release_pointer(&mut self) {}
    fn set_cursor(&mut self, icon: egui::CursorIcon, layers: &[Slot<Self::Layer>]);
    /// The modifiers held now.
    fn modifiers(&self) -> egui::Modifiers;
    /// A frame is due: wakes the thread's loop for it, where that loop doesn't look by itself.
    fn frame_soon(&mut self) {}
    /// egui wants a frame after `delay`; `None` cancels it.
    fn frame_in(&mut self, delay: Option<Duration>);
    /// Calls [`Core::follow`] when the game's window moves, and every
    /// `FOLLOW`, until told of another one or `None` (where a game's window
    /// is followed).
    fn follow(&mut self, _game: Option<isize>) {}
}

/// A window and what it shows.
pub struct Slot<L> {
    pub layer: L,
    /// Where it is, in the screen's pixels (from its top left), and that screen.
    pub rect: [i32; 4],
    screen: Option<Screen>,
    pub clickable: bool,
    pub shell: bool,
    pub shown: bool,
}

/// The overlay's egui, kept while it is active.
struct Gui {
    ctx: egui::Context,
    state: ui::State,
    textures: Textures,
    images: Rc<RefCell<HashMap<ImageKey, egui::TextureHandle>>>,
    start: Instant,
    events: Vec<egui::Event>,
}

impl Gui {
    fn new() -> Self {
        let ctx = egui::Context::default();
        crate::style::install_fonts(&ctx);
        ctx.style_mut(|s| {
            s.visuals = egui::Visuals::dark();
            s.visuals.text_cursor.blink = false;
            s.visuals.selection.bg_fill = egui::Color32::from_rgb(0x58, 0x65, 0xf2).gamma_multiply(0.6);
            s.visuals.window_fill = egui::Color32::from_rgb(0x12, 0x12, 0x14);
            s.visuals.window_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(20));
            s.visuals.window_rounding = 8.0.into();
            s.visuals.menu_rounding = 8.0.into();
            s.interaction.selectable_labels = false;
            s.animation_time = 0.08;
        });
        // RustCord's GL painter draws rounded shapes itself (epaint's GPU
        // shapes); the CPU needs them as triangles. A feathering of exactly
        // one pixel is what turns GPU shapes on.
        ctx.tessellation_options_mut(|o| o.feathering_size_in_pixels = 1.0 - 1.0e-6);
        // The emoji in names and messages: the pictures RustCord sent for them
        // (its window's textures aren't this context's).
        let images: Rc<RefCell<HashMap<ImageKey, egui::TextureHandle>>> = Default::default();
        let pictures = Rc::downgrade(&images);
        egui::epaint::emoji::set_source_here(Some(Box::new(move |emoji| {
            let pictures = pictures.upgrade()?;
            let picture = pictures.borrow().get(&super::emoji_key(emoji)).map(egui::TextureHandle::id);
            picture
        })));
        Self { ctx, state: ui::State::default(), textures: Textures::default(), images, start: Instant::now(), events: Vec::new() }
    }

    fn add_image(&mut self, key: ImageKey, image: &Arc<egui::ColorImage>) {
        let handle = self.ctx.load_texture(format!("overlay-{key:x}"), egui::ImageData::Color(image.clone()), egui::TextureOptions::LINEAR);
        self.images.borrow_mut().insert(key, handle);
    }
}

/// The thread's state.
pub struct Core<P: Platform> {
    pub platform: P,
    main: egui::Context,
    events: Sender<Event>,
    config: Option<Config>,
    model: Option<Arc<Model>>,
    /// Pictures RustCord sent, kept while the thread runs.
    pictures: HashMap<ImageKey, Arc<egui::ColorImage>>,
    unlocked: bool,
    /// The game the overlay is over (0 over the desktop).
    target: isize,
    screen: Option<Screen>,
    gui: Option<Gui>,
    layers: Vec<Slot<P::Layer>>,
    /// A frame is asked for.
    frame_due: bool,
    /// The lock shortcut as handed to the key thread, and as taken from the game.
    lock_key: Option<(u32, u32)>,
    hotkey: Option<(u32, u32)>,
    /// The game fills its screen (it may be in exclusive fullscreen).
    fullscreen: bool,
    /// The overlay has the keyboard: for its message box, or because it's in front.
    keyboard: bool,
    /// The message box is being typed in.
    typing: bool,
    /// Unlocked, it came to the front of the game (see [`Platform::comes_to_front`]).
    front: bool,
    /// Tried already since it was unlocked, or clicked.
    front_tried: bool,
    /// A game that minimised itself when the overlay came to the front: it
    /// stays in front from then on.
    stays: Option<isize>,
    /// The system wouldn't give the overlay the keyboard (until it locks).
    refused: bool,
    /// The last frame drawn while unlocked.
    drawn: Option<Vec<egui::ClippedPrimitive>>,
    /// The pointer's egui cursor, as the last frame wanted it.
    pub cursor: egui::CursorIcon,
}

impl<P: Platform> Core<P> {
    pub fn new(platform: P, main: egui::Context, events: Sender<Event>) -> Self {
        Self {
            platform,
            main,
            events,
            config: None,
            model: None,
            pictures: HashMap::new(),
            unlocked: false,
            target: 0,
            screen: None,
            gui: None,
            layers: Vec::new(),
            frame_due: false,
            lock_key: None,
            hotkey: None,
            fullscreen: false,
            keyboard: false,
            typing: false,
            front: false,
            front_tried: false,
            stays: None,
            refused: false,
            drawn: None,
            cursor: egui::CursorIcon::Default,
        }
    }

    fn emit(&self, event: Event) {
        if self.events.send(event).is_ok() {
            self.main.request_repaint();
        }
    }

    pub fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Config(c) => {
                self.config = Some(c);
                self.update_shortcut();
            }
            Cmd::Target(game) => {
                self.target = game;
                self.fullscreen = game != 0 && self.platform.fills_screen(game);
                self.update_shortcut();
                self.follow();
                self.platform.follow((game != 0).then_some(game));
            }
            Cmd::Model(m) => {
                self.model = Some(m);
                self.request_frame();
            }
            Cmd::Image(key, image) => {
                if self.pictures.len() >= 512 {
                    self.pictures.clear();
                }
                if let Some(gui) = &mut self.gui {
                    gui.add_image(key, &image);
                }
                self.pictures.insert(key, image);
                self.request_frame();
            }
            Cmd::Unlock(on) => self.set_unlocked(on),
        }
    }

    /// The game's window may have moved, or gone fullscreen.
    pub fn follow(&mut self) {
        if self.front && self.platform.minimized(self.target) {
            self.stays = Some(self.target);
            self.give_back_keyboard();
        }
        let fullscreen = self.target != 0 && self.platform.fills_screen(self.target);
        let screen = self.platform.screen(self.target);
        if screen != self.screen || fullscreen != self.fullscreen {
            (self.screen, self.fullscreen) = (screen, fullscreen);
            self.request_frame();
        }
    }

    /// The lock shortcut: taken from the game while one is in front, else
    /// read by the key thread without taking it (Windows; `hotkey.rs`), also
    /// if it is of keys a game needs itself.
    fn update_shortcut(&mut self) {
        let combo = self.config.map(|c| (c.key, c.mods));
        let wanted = combo.filter(|combo| self.target != 0 && crate::hotkey::taken_from_game(*combo));
        if wanted != self.hotkey {
            if self.hotkey.take().is_some() {
                self.platform.grab_shortcut(None);
            }
            if wanted.is_some() {
                if self.platform.grab_shortcut(wanted) {
                    self.hotkey = wanted;
                } else {
                    log::info!("overlay: another app holds the lock shortcut");
                }
            }
        }
        let polled = if self.hotkey.is_some() { None } else { combo };
        if polled != self.lock_key {
            self.lock_key = polled;
            crate::hotkey::set_overlay_lock_key(polled);
        }
    }

    pub fn request_frame(&mut self) {
        if !self.frame_due {
            self.frame_due = true;
            self.platform.frame_soon();
        }
    }

    pub fn frame_due(&self) -> bool {
        self.frame_due
    }

    /// The game the overlay is over (0: none).
    #[cfg(windows)]
    pub fn target(&self) -> isize {
        self.target
    }

    pub fn toggle(&mut self) {
        self.set_unlocked(!self.unlocked);
    }

    /// Unlocked, the overlay covers the screen and takes the pointer; locked,
    /// clicks go to the game again, and so does the keyboard if the message
    /// box had it.
    pub fn set_unlocked(&mut self, on: bool) {
        if on == self.unlocked {
            return;
        }
        self.unlocked = on;
        if !on {
            self.platform.release_pointer();
            self.give_back_keyboard();
            (self.refused, self.front_tried, self.typing) = (false, false, false);
        }
        self.emit(Event::Unlocked(on));
        self.request_frame();
    }

    /// Draws a frame: egui's, then into the windows that show it.
    pub fn frame(&mut self) {
        self.frame_due = false;
        self.platform.frame_in(None);
        let (Some(model), Some(screen)) = (self.model.clone(), self.screen) else {
            self.hide_all();
            return;
        };
        if self.gui.is_none() {
            let mut gui = Gui::new();
            for (key, image) in &self.pictures {
                gui.add_image(*key, image);
            }
            self.gui = Some(gui);
        }
        let unlocked = self.unlocked;
        let modifiers = self.platform.modifiers();
        let Some(gui) = &mut self.gui else { return };
        let [w, h] = screen.size;
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32) / screen.ppp)),
            time: Some(gui.start.elapsed().as_secs_f64()),
            events: std::mem::take(&mut gui.events),
            modifiers,
            focused: self.keyboard,
            max_texture_side: Some(8192),
            ..Default::default()
        };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(screen.ppp);
        let now = Instant::now();
        let mut out = ui::Output::default();
        let Gui { ctx, state, images, .. } = gui;
        let image = |key: ImageKey| images.borrow().get(&key).map(egui::TextureHandle::id);
        let input = ui::Input { model: &model, unlocked, image: &image, now, refused: self.refused, fullscreen: self.fullscreen };
        let full = ctx.run(raw, |ctx| out = ui::show(ctx, state, &input));
        // (Glyphs added to the font's texture change no picture; a texture made anew might.)
        let redraw = full.textures_delta.set.iter().any(|(_, d)| d.pos.is_none());
        gui.textures.set(&full.textures_delta);
        let primitives = gui.ctx.tessellate(full.shapes, full.pixels_per_point);
        // Unlocked, the picture is the whole screen: only what changed is drawn.
        let part = self.drawn.take().filter(|_| unlocked && !redraw).and_then(|old| raster::changed(&old, &primitives, full.pixels_per_point));
        self.cursor = full.platform_output.cursor_icon;

        // Where the picture goes, in the screen's pixels.
        let rects: Vec<([i32; 4], bool, bool)> = if unlocked {
            vec![([0, 0, w, h], true, true)]
        } else {
            out.islands.iter().map(|(r, clickable)| (pixel_rect(*r, screen.ppp, (w, h)), *clickable, false)).filter(|(r, _, _)| r[2] > r[0] && r[3] > r[1]).collect()
        };
        while self.layers.len() < rects.len() {
            match self.platform.layer() {
                Some(layer) => self.layers.push(Slot { layer, rect: [0; 4], screen: None, clickable: false, shell: false, shown: false }),
                None => {
                    // (Nothing shows; the game is left alone.)
                    log::warn!("overlay: couldn't create a window");
                    break;
                }
            }
        }
        for (i, slot) in self.layers.iter_mut().enumerate() {
            let Some(&(rect, clickable, shell)) = rects.get(i) else {
                hide(slot);
                continue;
            };
            if (clickable, shell) != (slot.clickable, slot.shell) {
                (slot.clickable, slot.shell) = (clickable, shell);
                slot.layer.set_mode(clickable, shell);
            }
            let part = part.filter(|_| shell && slot.shown && slot.rect == rect && slot.screen == Some(screen));
            if part == Some([0; 4]) {
                continue;
            }
            let (pw, ph) = ((rect[2] - rect[0]) as usize, (rect[3] - rect[1]) as usize);
            let Some(pixels) = slot.layer.pixels(pw, ph) else { continue };
            raster::draw(&primitives, &gui.textures, full.pixels_per_point, &mut raster::Target { bgra: pixels, width: pw, height: ph, origin: [rect[0], rect[1]], part });
            slot.layer.show(&screen, rect, part);
            (slot.rect, slot.screen, slot.shown) = (rect, Some(screen), true);
        }
        self.drawn = unlocked.then_some(primitives);
        // (Layers beyond what's on screen go; one stays for the next frame.)
        let keep = rects.len().max(1);
        if self.layers.len() > keep {
            self.layers.truncate(keep);
        }
        gui.textures.free(&full.textures_delta);
        self.platform.set_cursor(self.cursor, &self.layers);
        if !full.platform_output.copied_text.is_empty() {
            set_clipboard(&full.platform_output.copied_text);
        }

        let delay = full.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay);
        if out.lock {
            self.set_unlocked(false);
        }
        if !out.actions.is_empty() {
            self.emit(Event::Actions(out.actions));
        }
        // Unlocked over a game: to the front, so that nothing clicked or typed
        // in the overlay also happens in the game.
        if self.unlocked && self.target != 0 && !self.keyboard && !self.front_tried {
            self.front_tried = true;
            if self.stays != Some(self.target) && self.platform.comes_to_front(self.target) {
                self.front = self.take_keyboard();
            }
        }
        // The message box was clicked: it takes the keyboard. Sent, Esc,
        // clicked away or locked: the keyboard goes back.
        let typing = out.typing && self.unlocked;
        self.typing = typing;
        if typing && !self.keyboard && !self.refused {
            if !self.take_keyboard() {
                log::info!("overlay: the system didn't give the message box the keyboard");
                self.refused = true;
                self.release_box();
            }
        } else if !typing && self.keyboard && !self.front {
            self.give_back_keyboard();
        }
        if delay.is_zero() {
            self.request_frame();
        } else if delay < Duration::from_secs(60) {
            self.platform.frame_in(Some(delay));
        }
    }

    fn hide_all(&mut self) {
        self.layers.iter_mut().for_each(hide);
    }

    /// Only ever for a click in the message box, or to come to the front.
    fn take_keyboard(&mut self) -> bool {
        let Some(slot) = self.layers.iter().find(|s| s.shell && s.shown) else { return false };
        self.keyboard = self.platform.take_keyboard(&slot.layer);
        self.keyboard
    }

    fn give_back_keyboard(&mut self) {
        self.front = false;
        if std::mem::take(&mut self.keyboard) {
            self.platform.give_back_keyboard();
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub fn has_keyboard(&self) -> bool {
        self.keyboard
    }

    /// Another window took the keyboard (the game was clicked): the message
    /// box lets go, and nothing is given back.
    pub fn keyboard_lost(&mut self) {
        self.front = false;
        if std::mem::take(&mut self.keyboard) {
            self.release_box();
        }
    }

    /// The message box loses egui's focus on the next frame.
    fn release_box(&mut self) {
        if let Some(gui) = &mut self.gui {
            gui.state.release = true;
        }
        self.request_frame();
    }

    /// A key went down or up while the overlay has the keyboard.
    pub fn key(&mut self, key: egui::Key, pressed: bool, repeat: bool) {
        if !self.keyboard {
            return;
        }
        // In front with nothing being typed: Esc locks it, back to the game.
        if key == egui::Key::Escape && self.front && !self.typing {
            if pressed && !repeat {
                self.set_unlocked(false);
            }
            return;
        }
        let modifiers = self.platform.modifiers();
        if pressed && modifiers.command && !modifiers.alt {
            match key {
                egui::Key::C => return self.input(egui::Event::Copy),
                egui::Key::X => return self.input(egui::Event::Cut),
                egui::Key::V => {
                    if let Some(text) = clipboard_text() {
                        self.input(egui::Event::Paste(text));
                    }
                    return;
                }
                _ => {}
            }
        }
        self.input(egui::Event::Key { key, physical_key: None, pressed, repeat, modifiers });
    }

    /// Text typed while the message box has the keyboard (Enter, Tab,
    /// Backspace and the shortcuts come as keys).
    pub fn text(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if self.keyboard && !text.is_empty() {
            self.input(egui::Event::Text(text));
        }
    }

    /// A pointer or key event for egui (a frame follows).
    fn input(&mut self, event: egui::Event) {
        if let Some(gui) = &mut self.gui {
            gui.events.push(event);
            self.request_frame();
        }
    }

    #[cfg(windows)]
    pub fn layer_mut(&mut self, id: u64) -> Option<&mut P::Layer> {
        self.layers.iter_mut().find(|s| s.layer.id() == id).map(|s| &mut s.layer)
    }

    /// (Elsewhere a window's events come with its layer.)
    #[cfg(target_os = "linux")]
    pub fn is_layer(&self, id: u64) -> bool {
        self.layers.iter().any(|s| s.layer.id() == id)
    }

    /// The pointer at (`x`, `y`) in a window (its pixels), with a button
    /// that went down or up.
    pub fn pointer(&mut self, layer: u64, x: i32, y: i32, button: Option<(egui::PointerButton, bool)>) {
        let (Some(screen), Some(slot)) = (self.screen, self.layers.iter().find(|s| s.layer.id() == layer)) else { return };
        let pos = pos2((slot.rect[0] + x) as f32, (slot.rect[1] + y) as f32) / screen.ppp;
        self.input(egui::Event::PointerMoved(pos));
        if let Some((button, pressed)) = button {
            // (Windows lets a program come to the front once it's clicked.)
            self.front_tried &= !pressed;
            let modifiers = self.platform.modifiers();
            self.input(egui::Event::PointerButton { pos, button, pressed, modifiers });
        }
    }

    pub fn pointer_gone(&mut self) {
        self.input(egui::Event::PointerGone);
    }

    /// The wheel turned, in lines, or in points for a touchpad's precise
    /// scrolling (positive: away from you, or to the right).
    pub fn wheel(&mut self, delta: Vec2, unit: egui::MouseWheelUnit) {
        let modifiers = self.platform.modifiers();
        self.input(egui::Event::MouseWheel { unit, delta, modifiers });
    }

    pub fn close(&mut self) {
        self.give_back_keyboard();
        self.platform.frame_in(None);
        if self.hotkey.take().is_some() {
            self.platform.grab_shortcut(None);
        }
        self.layers.clear();
        self.gui = None;
        self.drawn = None;
        crate::hotkey::set_overlay_lock_key(None);
    }
}

fn hide<L: Layer>(slot: &mut Slot<L>) {
    if slot.shown {
        slot.shown = false;
        slot.layer.hide();
    }
}

/// A widget's rectangle in the screen's pixels, a pixel wider all round
/// (for antialiased edges), kept on the screen.
fn pixel_rect(r: Rect, ppp: f32, (w, h): (i32, i32)) -> [i32; 4] {
    [((r.min.x * ppp).floor() as i32 - 1).max(0), ((r.min.y * ppp).floor() as i32 - 1).max(0), ((r.max.x * ppp).ceil() as i32 + 1).min(w), ((r.max.y * ppp).ceil() as i32 + 1).min(h)]
}

fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok()
}

fn set_clipboard(text: &str) {
    if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
        log::warn!("overlay: couldn't copy: {e}");
    }
}

/// A debug build's test window treats this window as the game in front
/// (RUSTCORD_DEV_OVERLAY_GAME=<window handle>; on macOS, a process id)
/// without it coming to the front, which would take the keyboard from
/// whoever is using the computer.
pub fn dev_game() -> Option<isize> {
    static GAME: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();
    *GAME.get_or_init(|| crate::diagnostics::dev_var("RUSTCORD_DEV_OVERLAY_GAME").ok()?.trim().parse().ok())
}

/// A debug build's test window puts the overlay on the screen holding this
/// point (RUSTCORD_DEV_OVERLAY_SCREEN="x,y"), never over the screen in use.
pub fn dev_screen_point() -> Option<(i32, i32)> {
    let v = crate::diagnostics::dev_var("RUSTCORD_DEV_OVERLAY_SCREEN").ok()?;
    let (x, y) = v.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #improve-rustcord: over a windowed Roblox the overlay went to the
    /// screen's corners.
    #[test]
    fn the_overlay_covers_a_windowed_game_and_not_the_screen() {
        let screen = Screen { origin: [1920, 0], size: [1920, 1080], ppp: 1.0 };
        let on = |window| screen.over(window);
        assert_eq!(on(Some([2000, 100, 2800, 700])), Screen { origin: [2000, 100], size: [800, 600], ppp: 1.0 });
        // Fullscreen, or partly off the screen.
        assert_eq!(on(Some([1920, 0, 3840, 1080])), screen);
        assert_eq!(on(Some([1600, 200, 2800, 1200])), Screen { origin: [1920, 200], size: [880, 880], ppp: 1.0 });
        // Too small for the overlay, not on this screen, or unknown.
        assert_eq!(on(Some([2000, 100, 2200, 200])), screen);
        assert_eq!(on(Some([0, 0, 1000, 1000])), screen);
        assert_eq!(on(None), screen);
    }

    #[test]
    fn widgets_get_whole_pixels_on_the_screen() {
        let r = Rect::from_min_max(pos2(10.2, 20.0), pos2(110.0, 60.5));
        assert_eq!(pixel_rect(r, 1.25, (1920, 1080)), [11, 24, 139, 77]);
        // Kept on the screen.
        let edge = Rect::from_min_max(pos2(-4.0, 1000.0), pos2(40.0, 1200.0));
        assert_eq!(pixel_rect(edge, 1.0, (1920, 1080)), [0, 999, 41, 1080]);
    }
}
