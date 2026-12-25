//! Discord's share window: Applications, Entire Screen and Devices with a
//! picture of each, and the gear's menu (Stream Mode, Screen Resolution,
//! Frame Rate, audio). A click on an application or a screen shares it; a
//! camera is selected first, then streamed.

use crate::app::RustCord;
use crate::golive::{fit, SCREEN};
use crate::live_picture::LivePicture;
use crate::style::{bold_font, icon, icon_font, medium, overlay, Theme};
use discord::settings_proto::Leaf;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Order, Pos2, Rect, Rounding, Sense, Stroke, Ui};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// Discord's window, in points, where the app's own has the room.
const SIZE: egui::Vec2 = vec2(960.0, 660.0);
/// From the window's edge to its content.
const EDGE: f32 = 24.0;
/// Between the two columns.
const GAP: f32 = 16.0;
/// A tile's name and the space to the row below it.
const NAME: f32 = 50.0;
/// How wide the stills are: a tile's width.
const STILL: u32 = 448;
/// The pictures shown are taken again this often.
const REFRESH: Duration = Duration::from_secs(2);
/// Notify my friends in the server (Discord's `notify_friends_on_go_live`).
const NOTIFY_FRIENDS: [u64; 2] = [7, 2];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Tab {
    Applications,
    Screens,
    Devices,
}

impl Tab {
    fn of(source: &voice::ScreenSource) -> Tab {
        match () {
            _ if source.is_camera() => Tab::Devices,
            _ if source.is_window => Tab::Applications,
            _ => Tab::Screens,
        }
    }
}

/// Discord's Stream Mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum StreamMode {
    /// Smoother video: 1440p at 60.
    Gaming,
    /// Clearer text: the source's resolution at 15.
    Screenshare,
    /// The resolution and frame rate picked.
    #[default]
    Custom,
}

impl StreamMode {
    /// What the mode streams at; `None` for Custom.
    pub fn quality(self) -> Option<voice::StreamQuality> {
        match self {
            StreamMode::Gaming => Some(voice::StreamQuality { max_height: 1440, fps: 60 }),
            StreamMode::Screenshare => Some(voice::StreamQuality { max_height: 0, fps: 15 }),
            StreamMode::Custom => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            StreamMode::Gaming => "Gaming",
            StreamMode::Screenshare => "Screenshare",
            StreamMode::Custom => "Custom",
        }
    }
}

/// The gear menu's submenus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sub {
    Resolution,
    FrameRate,
    AudioDevice,
    Advanced,
}

pub struct SharePicker {
    /// Screens and windows, in the order they were first seen (Windows lists
    /// windows front to back: they would change places with every click).
    sources: Option<Result<Vec<voice::ScreenSource>, String>>,
    cameras: Option<Vec<voice::ScreenSource>>,
    microphones: Vec<voice::AudioDevice>,
    default_microphone: Option<String>,
    rx: Receiver<Msg>,
    /// Each source's picture, and each window's program's icon, by source id.
    stills: HashMap<String, LivePicture>,
    icons: HashMap<String, egui::TextureHandle>,
    tab: Tab,
    /// The tab, for the thread that takes the pictures: it ends once this is gone.
    looking_at: Arc<AtomicU8>,
    /// The camera selected.
    camera: Option<String>,
    /// The microphone picked for a camera; until then the camera's own.
    microphone: Option<String>,
    mode: StreamMode,
    custom: voice::StreamQuality,
    audio: bool,
    menu: bool,
    sub: Option<Sub>,
    opened: u64,
    /// Change Stream: picking switches the stream you're live with.
    changing: bool,
}

enum Msg {
    Sources(Result<Vec<voice::ScreenSource>, String>),
    Devices(Vec<voice::ScreenSource>, voice::AudioDevices),
    Still(String, voice::VideoFrame),
    Icon(String, egui::ColorImage),
}

impl SharePicker {
    /// What the stream would be sent at.
    fn quality(&self) -> voice::StreamQuality {
        self.mode_here().quality().unwrap_or(self.custom)
    }

    /// The mode in this tab: cameras have no Screenshare, as in Discord.
    fn mode_here(&self) -> StreamMode {
        if self.tab == Tab::Devices && self.mode == StreamMode::Screenshare {
            StreamMode::Custom
        } else {
            self.mode
        }
    }

    /// The microphone that goes with the camera: the one picked, else the
    /// camera's own ("Microphone (UGREEN Camera)"), else the system's.
    fn microphone_here(&self) -> Option<&voice::AudioDevice> {
        let picked = self.microphone.as_ref().and_then(|id| self.microphones.iter().find(|m| &m.id == id));
        let own = || {
            let camera = self.cameras.iter().flatten().find(|c| Some(&c.id) == self.camera.as_ref())?;
            self.microphones.iter().find(|m| m.name.contains(&camera.name))
        };
        let system = || self.microphones.iter().find(|m| Some(&m.name) == self.default_microphone.as_ref());
        picked.or_else(own).or_else(system)
    }

    fn tab_sources(&self) -> Vec<&voice::ScreenSource> {
        match self.tab {
            Tab::Devices => self.cameras.iter().flatten().collect(),
            tab => self.sources.iter().flatten().flatten().filter(|s| Tab::of(s) == tab).collect(),
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Sources(new) => {
                    let known: Vec<String> = self.sources.iter().flatten().flatten().map(|s| s.id.clone()).collect();
                    self.sources = Some(new.map(|list| in_known_order(&known, list)));
                    let there: HashSet<&str> = self.sources.iter().flatten().flatten().chain(self.cameras.iter().flatten()).map(|s| s.id.as_str()).collect();
                    self.stills.retain(|id, _| there.contains(id.as_str()));
                    self.icons.retain(|id, _| there.contains(id.as_str()));
                }
                Msg::Devices(cameras, audio) => {
                    self.cameras = Some(cameras);
                    self.microphones = audio.inputs;
                    self.default_microphone = audio.default_input;
                }
                Msg::Still(id, f) => {
                    self.stills.entry(id).or_default().show(ctx, "share-still", &f, false);
                }
                Msg::Icon(id, image) => {
                    let texture = ctx.load_texture(format!("share-icon-{id}"), image, egui::TextureOptions::LINEAR);
                    self.icons.insert(id, texture);
                }
            }
        }
    }
}

/// `list` with the sources already shown where they were, and new ones after.
fn in_known_order(known: &[String], mut list: Vec<voice::ScreenSource>) -> Vec<voice::ScreenSource> {
    list.sort_by_key(|s| known.iter().position(|id| *id == s.id).unwrap_or(known.len()));
    list
}

/// Lists what can be shared and takes the shown tab's pictures, again and
/// again until the window closes. A camera is opened once, for one picture:
/// its light would blink all the time.
fn look(tab: Weak<AtomicU8>, tx: Sender<Msg>, ctx: egui::Context) {
    let now = || tab.upgrade().map(|t| t.load(Relaxed));
    let send = |msg| {
        let _ = tx.send(msg);
        ctx.request_repaint();
    };
    let mut icons: HashSet<String> = HashSet::new();
    let mut devices = false;
    while let Some(shown) = now() {
        if shown == Tab::Devices as u8 {
            if !std::mem::replace(&mut devices, true) {
                let cameras: Vec<voice::ScreenSource> =
                    voice::cameras().into_iter().map(|c| voice::ScreenSource { id: c.id, name: c.name, is_window: false, microphone: None, game: false }).collect();
                send(Msg::Devices(cameras.clone(), voice::audio_devices()));
                for camera in cameras {
                    if now() != Some(shown) {
                        // Left before every camera had its picture: the rest next time.
                        devices = false;
                        break;
                    }
                    if let Some(f) = voice::camera_still(&camera.id) {
                        send(Msg::Still(camera.id, blurred(&f)));
                    }
                }
            }
        } else {
            let sources = voice::screen_sources();
            let list = sources.clone().unwrap_or_default();
            send(Msg::Sources(sources));
            for source in list.iter().filter(|s| Tab::of(s) as u8 == shown) {
                if now() != Some(shown) {
                    break;
                }
                if source.is_window && icons.insert(source.id.clone()) {
                    if let Some(image) = crate::games::window_icon(&source.id) {
                        send(Msg::Icon(source.id.clone(), image));
                    }
                }
                if let Some(f) = voice::screen_thumbnail(source, STILL) {
                    send(Msg::Still(source.id.clone(), f));
                }
            }
        }
        let until = std::time::Instant::now() + REFRESH;
        while std::time::Instant::now() < until && now() == Some(shown) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A camera's picture as Discord shows it before it's streamed: so few pixels
/// that only its colours are left.
fn blurred(f: &voice::VideoFrame) -> voice::VideoFrame {
    const W: usize = 16;
    const H: usize = 9;
    let (w, h) = (f.width as usize, f.height as usize);
    if w < W || h < H || f.bytes.len() < w * h * 4 {
        return voice::VideoFrame { width: 1, height: 1, layout: voice::PixelLayout::Rgba, bytes: Arc::new(vec![0, 0, 0, 255]), seq: f.seq };
    }
    let mut out = Vec::with_capacity(W * H * 4);
    for y in 0..H {
        for x in 0..W {
            let mut sum = [0u32; 3];
            let mut n = 0;
            for py in (y * h / H..(y + 1) * h / H).step_by(4) {
                for px in (x * w / W..(x + 1) * w / W).step_by(4) {
                    let at = (py * w + px) * 4;
                    for (sum, value) in sum.iter_mut().zip(&f.bytes[at..at + 3]) {
                        *sum += u32::from(*value);
                    }
                    n += 1;
                }
            }
            out.extend(sum.map(|s| (s / n) as u8));
            out.push(255);
        }
    }
    voice::VideoFrame { width: W as u32, height: H as u32, layout: voice::PixelLayout::Rgba, bytes: Arc::new(out), seq: f.seq }
}

/// "720p", or "Source".
fn resolution(height: u32) -> String {
    if height == 0 {
        crate::i18n::tr("Source").to_string()
    } else {
        format!("{height}p")
    }
}

/// One row of the gear's menu.
enum Row {
    Title(&'static str),
    Separator,
    Radio { label: String, sub: String, on: bool, act: Act },
    Check { label: &'static str, on: bool, act: Act },
    More { label: &'static str, sub: Sub },
}

#[derive(Clone)]
enum Act {
    Mode(StreamMode),
    Resolution(u32),
    FrameRate(u32),
    Microphone(String),
    MuteAudio,
    HidePreview,
    NotifyFriends,
}

impl Row {
    fn height(&self) -> f32 {
        match self {
            Row::Separator => 17.0,
            Row::Radio { sub, .. } if !sub.is_empty() => 52.0,
            _ => 36.0,
        }
    }

    /// The width its text wants, with the margins and the mark at the end.
    fn width(&self, ui: &Ui) -> f32 {
        let text = |s: &str, font| ui.painter().layout_no_wrap(s.to_string(), font, Color32::WHITE).size().x;
        let wide = match self {
            Row::Separator => 0.0,
            Row::Radio { label, sub, .. } => text(label, medium(14.0)).max(text(sub, FontId::proportional(12.0))),
            Row::Title(label) | Row::Check { label, .. } | Row::More { label, .. } => text(crate::i18n::tr(label), medium(14.0)),
        };
        wide + 62.0
    }
}

/// `text` cut to `width` with an ellipsis, left-aligned at `at` (its middle's height).
fn line(ui: &Ui, at: Pos2, text: &str, font: FontId, color: Color32, width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    let g = ui.painter().layout_job(job);
    ui.painter().galley(pos2(at.x, at.y - g.size().y / 2.0), g, color);
}

/// How tall a menu with these rows is.
fn menu_height(rows: &[Row]) -> f32 {
    16.0 + rows.iter().map(Row::height).sum::<f32>()
}

fn menu_width(ui: &Ui, rows: &[Row], least: f32) -> f32 {
    rows.iter().map(|r| r.width(ui)).fold(least, f32::max).min(320.0).round()
}

/// What the pointer did in a menu.
#[derive(Default)]
struct Menu {
    act: Option<Act>,
    /// The row pointed at: its submenu, if it has one, and its top.
    over: Option<Option<Sub>>,
    /// Where the open submenu's row starts.
    open_at: Option<f32>,
}

fn menu(ui: &mut Ui, t: &Theme, rect: Rect, rows: Vec<Row>, open: Option<Sub>) -> Menu {
    let mut out = Menu::default();
    let shadow = egui::epaint::Shadow { offset: vec2(0.0, 12.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(61) };
    ui.painter().add(shadow.as_shape(rect, 8.0));
    ui.painter().rect(rect, 8.0, t.bg_floating, Stroke::new(1.0_f32, crate::ui::ctx_menu_border(t)));
    // (Clicks between the rows stop here.)
    ui.interact(rect, ui.id().with(("share-menu", rect.left() as i32)), Sense::click());
    let mut y = rect.top() + 8.0;
    for (i, row) in rows.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + 8.0, y), vec2(rect.width() - 16.0, row.height()));
        y = r.bottom();
        let left = r.left() + 8.0;
        let mark = pos2(r.right() - 18.0, r.center().y);
        let room = r.width() - 46.0;
        let id = ui.id().with(("share-menu", rect.left() as i32, i));
        let press = |ui: &mut Ui, label: &str, held: bool| {
            let resp = ui.interact(r, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            crate::ui::a11y(&resp, egui::WidgetType::Button, label);
            if resp.hovered() || held {
                ui.painter().rect_filled(r, 4.0, overlay(0.08));
            }
            (resp.clicked(), resp.hovered())
        };
        match row {
            Row::Title(label) => line(ui, pos2(left, r.center().y), crate::i18n::tr(label), medium(14.0), t.text_muted, r.width() - 16.0),
            Row::Separator => {
                ui.painter().hline(r.x_range(), r.top() + 8.0, Stroke::new(1.0_f32, t.border_subtle));
            }
            Row::Radio { label, sub, on, act } => {
                let (clicked, hovered) = press(ui, &label, false);
                if sub.is_empty() {
                    line(ui, pos2(left, r.center().y), &label, medium(14.0), t.header_primary, room);
                } else {
                    line(ui, pos2(left, r.top() + 17.0), &label, medium(14.0), t.header_primary, room);
                    line(ui, pos2(left, r.top() + 36.0), &sub, FontId::proportional(12.0), t.text_muted, room);
                }
                if on {
                    ui.painter().circle_filled(mark, 10.0, t.accent);
                    ui.painter().circle_filled(mark, 4.0, Color32::WHITE);
                } else {
                    ui.painter().circle_stroke(mark, 9.5, Stroke::new(1.0_f32, t.interactive_normal));
                }
                out.act = out.act.or(clicked.then_some(act));
                out.over = out.over.or(hovered.then_some(None));
            }
            Row::Check { label, on, act } => {
                let label = crate::i18n::tr(label);
                let (clicked, hovered) = press(ui, label, false);
                line(ui, pos2(left, r.center().y), label, medium(14.0), t.header_primary, room);
                let b = Rect::from_center_size(mark, vec2(20.0, 20.0));
                if on {
                    ui.painter().rect_filled(b, 4.0, t.accent);
                    ui.painter().text(b.center(), Align2::CENTER_CENTER, icon::CHECK, icon_font(12.0), Color32::WHITE);
                } else {
                    ui.painter().rect_stroke(b.shrink(0.5), 4.0, Stroke::new(1.0_f32, t.interactive_normal));
                }
                out.act = out.act.or(clicked.then_some(act));
                out.over = out.over.or(hovered.then_some(None));
            }
            Row::More { label, sub } => {
                let label = crate::i18n::tr(label);
                let held = open == Some(sub);
                let (clicked, hovered) = press(ui, label, held);
                line(ui, pos2(left, r.center().y), label, medium(14.0), t.header_primary, room);
                ui.painter().text(mark, Align2::CENTER_CENTER, icon::CHEVRON_SMALL_RIGHT, icon_font(18.0), if held { t.header_primary } else { t.interactive_normal });
                out.over = out.over.or((clicked || hovered).then_some(Some(sub)));
                if held {
                    out.open_at = Some(r.top());
                }
            }
        }
    }
    out
}

/// Discord's window icon on the Applications tab: a filled window with three dots.
fn window_glyph(ui: &Ui, c: Pos2, color: Color32, behind: Color32) {
    let r = Rect::from_center_size(c, vec2(16.0, 13.0));
    ui.painter().rect_filled(r, 2.5, color);
    for i in 0..3 {
        ui.painter().circle_filled(pos2(r.left() + 3.0 + i as f32 * 2.6, r.top() + 2.8), 0.8, behind);
    }
}

impl RustCord {
    pub fn open_share_picker(&mut self) {
        self.open_share_picker_for(false);
    }

    /// Discord's "Change Stream": the picker, on what you share now, switching
    /// your stream to what you pick without ending it.
    pub fn open_change_stream(&mut self) {
        self.open_share_picker_for(true);
    }

    fn open_share_picker_for(&mut self, changing: bool) {
        let current = self.go_live.as_ref().map(|g| (g.source.clone(), g.quality, g.audio));
        if changing != current.is_some() || (!changing && !self.can_go_live()) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let tab = current.as_ref().map_or(Tab::Applications, |(source, ..)| Tab::of(source));
        let looking_at = Arc::new(AtomicU8::new(tab as u8));
        let (watched, ctx) = (Arc::downgrade(&looking_at), self.ctx.clone());
        // Listing windows and taking a picture of each takes a moment: off the UI thread.
        let _ = std::thread::Builder::new().name("obsidian-share-sources".into()).spawn(move || look(watched, tx, ctx));
        // As shared now, or as last gone live with (Discord's 1080p60 the first time).
        let mode = self.voice_ui.prefs.stream_mode;
        let (mode, custom) = match &current {
            Some((_, q, _)) if mode.quality() != Some(*q) => (StreamMode::Custom, *q),
            _ => (mode, self.custom_stream_quality()),
        };
        let camera = current.as_ref().map(|(source, ..)| source).filter(|s| s.is_camera());
        self.share_picker = Some(SharePicker {
            sources: None,
            cameras: None,
            microphones: Vec::new(),
            default_microphone: None,
            rx,
            stills: HashMap::new(),
            icons: HashMap::new(),
            tab,
            looking_at,
            camera: camera.map(|s| s.id.clone()),
            microphone: camera.and_then(|s| s.microphone.clone()),
            mode,
            custom,
            audio: current.as_ref().map_or(self.voice_ui.prefs.stream_audio, |(_, _, a)| *a),
            menu: false,
            sub: None,
            opened: self.ctx.cumulative_pass_nr(),
            changing,
        });
    }

    /// Developer aid for screenshots of the demo: the picker as RUSTCORD_DEV_SHARE
    /// names it (screens | devices | menu | resolution | rate | audio | advanced).
    #[cfg(debug_assertions)]
    pub fn dev_share_picker(&mut self, what: &str) {
        self.open_share_picker();
        let Some(pk) = self.share_picker.as_mut() else { return };
        let (tab, menu, sub) = match what {
            "screens" => (Tab::Screens, false, None),
            "devices" => (Tab::Devices, false, None),
            "menu" => (Tab::Applications, true, None),
            "resolution" => (Tab::Applications, true, Some(Sub::Resolution)),
            "rate" => (Tab::Applications, true, Some(Sub::FrameRate)),
            "audio" => (Tab::Devices, true, Some(Sub::AudioDevice)),
            "advanced" => (Tab::Applications, true, Some(Sub::Advanced)),
            _ => (Tab::Applications, false, None),
        };
        (pk.tab, pk.menu, pk.sub) = (tab, menu, sub);
        pk.looking_at.store(tab as u8, Relaxed);
    }

    pub fn share_picker_ui(&mut self, ctx: &egui::Context) {
        let Some(mut pk) = self.share_picker.take() else { return };
        pk.receive(ctx);
        let t = self.theme.clone();
        let mut close = false;
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            // The menu first, then the window.
            close = !std::mem::take(&mut pk.menu);
        }
        let dim = crate::style::backdrop(ctx, "share_picker_dim", Order::Foreground, 160);
        close |= dim.clicked() && ctx.cumulative_pass_nr() > pk.opened + 1;
        let screen = ctx.screen_rect();
        let size = SIZE.min(screen.size() - vec2(32.0, 32.0)).max(vec2(320.0, 260.0));
        let card = Rect::from_center_size(screen.center(), size).translate(vec2(0.5, 0.5));
        let card = Rect::from_min_size(card.min.floor(), size.floor());
        let mut go = None;
        let gear = Rect::from_min_size(card.right_bottom() - vec2(EDGE + 40.0, 58.0), vec2(40.0, 40.0));
        egui::Area::new(egui::Id::new("share_picker")).order(Order::Foreground).fixed_pos(card.min).show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            ui.allocate_exact_size(card.size(), Sense::click());
            let shadow = egui::epaint::Shadow { offset: vec2(0.0, 10.0), blur: 30.0, spread: 0.0, color: Color32::from_black_alpha(150) };
            ui.painter().add(shadow.as_shape(card, 12.0));
            ui.painter().rect(card, 12.0, t.surface_high, Stroke::new(1.0_f32, t.border_subtle));
            tabs(ui, &t, &mut pk, card);
            go = tiles(ui, &t, &mut pk, card);
            go = footer(ui, &t, &mut pk, card, gear).or(go.take());
        });
        if pk.menu {
            let act = self.share_menu(ctx, &t, &mut pk, gear);
            self.share_menu_act(&mut pk, act);
        }
        if let Some(source) = go {
            let (quality, audio) = (pk.quality(), pk.audio);
            self.voice_ui.prefs.stream_mode = pk.mode_here();
            if pk.changing {
                self.change_go_live(source, quality, audio);
            } else {
                self.start_go_live(source, quality, audio);
            }
        } else if !close {
            self.share_picker = Some(pk);
        }
    }

    /// The gear's menu and its open submenu; what was picked in them.
    fn share_menu(&self, ctx: &egui::Context, t: &Theme, pk: &mut SharePicker, gear: Rect) -> Option<Act> {
        let quality = pk.quality();
        let mode = pk.mode_here();
        let devices = pk.tab == Tab::Devices;
        let radio = |label: String, on, act| Row::Radio { label, sub: String::new(), on, act };
        let preset = |of: StreamMode, text: &'static str| {
            let q = of.quality().unwrap_or(quality);
            let sub = crate::i18n::trf(text, &[("resolution", &resolution(q.max_height)), ("fps", &q.fps)]);
            Row::Radio { label: crate::i18n::tr(of.label()).to_string(), sub, on: mode == of, act: Act::Mode(of) }
        };
        let mut rows = vec![Row::Title("Stream Mode"), preset(StreamMode::Gaming, "Smoother video ({resolution}, {fps}fps)")];
        if !devices {
            rows.push(preset(StreamMode::Screenshare, "Clearer text ({resolution}, {fps}fps)"));
        }
        rows.extend([
            radio(crate::i18n::tr("Custom").to_string(), mode == StreamMode::Custom, Act::Mode(StreamMode::Custom)),
            Row::Separator,
            Row::More { label: "Screen Resolution", sub: Sub::Resolution },
            Row::More { label: "Frame Rate", sub: Sub::FrameRate },
            Row::Separator,
            Row::Check { label: "Mute stream audio", on: !pk.audio, act: Act::MuteAudio },
        ]);
        if devices {
            rows.push(Row::More { label: "Audio Device", sub: Sub::AudioDevice });
        }
        rows.push(Row::More { label: "Advanced", sub: Sub::Advanced });
        let sub_rows: Vec<Row> = match pk.sub {
            None => Vec::new(),
            Some(Sub::Resolution) => [720, 1080, 1440, 0].into_iter().map(|h| radio(resolution(h), quality.max_height == h, Act::Resolution(h))).collect(),
            // Past Discord's 60, up to 360, whatever the account's Nitro.
            Some(Sub::FrameRate) => voice::STREAM_FPS.into_iter().map(|fps| radio(format!("{fps}fps"), quality.fps == fps, Act::FrameRate(fps))).collect(),
            Some(Sub::AudioDevice) => {
                let here = pk.microphone_here().map(|m| m.id.clone());
                pk.microphones.iter().map(|m| radio(m.name.clone(), here.as_ref() == Some(&m.id), Act::Microphone(m.id.clone()))).collect()
            }
            Some(Sub::Advanced) => {
                let mut rows = vec![Row::Check { label: "Hide stream preview", on: self.voice_ui.prefs.hide_stream_preview, act: Act::HidePreview }];
                // (An account setting: once the account's have arrived.)
                if self.demo || !self.account_proto.is_empty() {
                    let on = self.account_proto.bool(&NOTIFY_FRIENDS).unwrap_or(false);
                    rows.push(Row::Check { label: "Notify my friends in the server", on, act: Act::NotifyFriends });
                }
                rows
            }
        };
        let screen = ctx.screen_rect();
        let mut act = None;
        egui::Area::new(egui::Id::new("share_picker_menu")).order(Order::Tooltip).fixed_pos(screen.min).show(ctx, |ui| {
            // A click off the menu only closes it: it shares nothing beneath.
            let (_, off) = ui.allocate_exact_size(screen.size(), Sense::click());
            if off.clicked() {
                pk.menu = false;
                pk.sub = None;
            }
            let size = vec2(menu_width(ui, &rows, 219.0), menu_height(&rows));
            let rect = Rect::from_min_size(pos2(gear.right() - 1.0 - size.x, (gear.top() - 8.0 - size.y).max(screen.top() + 8.0)), size);
            let main = menu(ui, t, rect, rows, pk.sub);
            act = main.act;
            if let (Some(top), false) = (main.open_at, sub_rows.is_empty()) {
                let size = vec2(menu_width(ui, &sub_rows, 188.0), menu_height(&sub_rows));
                let top = (top - 8.0).min(screen.bottom() - 8.0 - size.y).max(screen.top() + 8.0);
                let rect = Rect::from_min_size(pos2((rect.left() + 4.0 - size.x).max(screen.left() + 8.0), top), size);
                act = menu(ui, t, rect, sub_rows, None).act.or(act.take());
            }
            if let Some(over) = main.over {
                pk.sub = over;
            }
        });
        act
    }

    fn share_menu_act(&mut self, pk: &mut SharePicker, act: Option<Act>) {
        let now = pk.quality();
        match act {
            None => {}
            Some(Act::Mode(mode)) => pk.mode = mode,
            // From what the mode showed, as Custom.
            Some(Act::Resolution(max_height)) => (pk.mode, pk.custom) = (StreamMode::Custom, voice::StreamQuality { max_height, ..now }),
            Some(Act::FrameRate(fps)) => (pk.mode, pk.custom) = (StreamMode::Custom, voice::StreamQuality { fps, ..now }),
            Some(Act::Microphone(id)) => pk.microphone = Some(id),
            Some(Act::MuteAudio) => pk.audio = !pk.audio,
            Some(Act::HidePreview) => {
                let p = &mut self.voice_ui.prefs;
                p.hide_stream_preview = !p.hide_stream_preview;
                self.voice_ui.changed();
            }
            Some(Act::NotifyFriends) => {
                let on = self.account_proto.bool(&NOTIFY_FRIENDS).unwrap_or(false);
                self.set_proto(&NOTIFY_FRIENDS, Leaf::BoolValue(!on));
            }
        }
    }
}

/// Applications | Entire Screen | Devices.
fn tabs(ui: &mut Ui, t: &Theme, pk: &mut SharePicker, card: Rect) {
    let bar = Rect::from_min_max(card.min + vec2(EDGE + 1.0, EDGE), pos2(card.right() - EDGE, card.top() + EDGE + 42.0));
    ui.painter().rect_filled(bar, 12.0, t.bg_tertiary);
    let inner = bar.shrink(4.0);
    let width = inner.width() / 3.0;
    for (i, (tab, label)) in [(Tab::Applications, "Applications"), (Tab::Screens, "Entire Screen"), (Tab::Devices, "Devices")].into_iter().enumerate() {
        let r = Rect::from_min_size(inner.min + vec2(width * i as f32, 0.0), vec2(width, inner.height()));
        let label = crate::i18n::tr(label);
        let resp = ui.interact(r, ui.id().with(("share-tab", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        crate::ui::a11y(&resp, egui::WidgetType::Button, label);
        let on = pk.tab == tab;
        if on {
            ui.painter().rect_filled(r, 8.0, t.surface_high);
        }
        let color = if on { t.header_primary } else if resp.hovered() { t.interactive_hover } else { t.interactive_normal };
        let g = ui.painter().layout_no_wrap(label.to_string(), medium(14.0), color);
        let left = r.center().x - (g.size().x + 24.0) / 2.0;
        let at = pos2(left + 8.0, r.center().y);
        match tab {
            Tab::Applications => window_glyph(ui, at, t.interactive_normal, if on { t.surface_high } else { t.bg_tertiary }),
            Tab::Screens => drop(ui.painter().text(at, Align2::CENTER_CENTER, SCREEN, icon_font(16.0), t.interactive_normal)),
            Tab::Devices => drop(ui.painter().text(at, Align2::CENTER_CENTER, crate::camera::CAMERA, icon_font(16.0), t.interactive_normal)),
        }
        ui.painter().galley(pos2(left + 24.0, r.center().y - g.size().y / 2.0), g, color);
        if resp.clicked() {
            pk.tab = tab;
            pk.looking_at.store(tab as u8, Relaxed);
        }
    }
}

/// The tab's pictures, two to a row. The one to share, when clicked.
fn tiles(ui: &mut Ui, t: &Theme, pk: &mut SharePicker, card: Rect) -> Option<voice::ScreenSource> {
    let view = Rect::from_min_max(pos2(card.left() + EDGE - 5.0, card.top() + 84.0), pos2(card.right() - 2.0, card.bottom() - 74.0));
    let mut ui = ui.new_child(egui::UiBuilder::new().id_salt(("share-tiles", pk.tab as u8)).max_rect(view));
    let ui = &mut ui;
    let note = |ui: &Ui, text: &str| {
        ui.painter().text(view.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.0), t.text_muted);
    };
    let ready = if pk.tab == Tab::Devices { pk.cameras.is_some() } else { pk.sources.is_some() };
    if !ready {
        ui.put(Rect::from_center_size(view.center(), vec2(32.0, 32.0)), egui::Spinner::new().size(28.0));
        return None;
    }
    if let (Some(Err(e)), true) = (&pk.sources, pk.tab != Tab::Devices) {
        note(ui, &crate::i18n::trf("Screen sharing isn't available: {e}", &[("e", e)]));
        return None;
    }
    let shown = pk.tab_sources();
    if shown.is_empty() {
        note(ui, crate::i18n::tr(if pk.tab == Tab::Devices { "No camera found" } else { "Nothing to share here." }));
        return None;
    }
    let mut clicked = None;
    crate::ui::scroll::vertical().auto_shrink(false).show(ui, |ui| {
        let width = ((card.width() - 2.0 * EDGE - 1.0 - GAP) / 2.0).floor();
        let picture = vec2(width, (width * 9.0 / 16.0).round());
        let pitch = picture.y + NAME;
        let rows = shown.len().div_ceil(2);
        let (all, _) = ui.allocate_exact_size(vec2(view.width() - 12.0, 6.0 + pitch * rows as f32), Sense::hover());
        for (i, source) in shown.iter().enumerate() {
            let at = all.min + vec2(6.0 + (i % 2) as f32 * (width + GAP), 6.0 + (i / 2) as f32 * pitch);
            let r = Rect::from_min_size(at, picture);
            if !ui.is_rect_visible(r.expand2(vec2(0.0, NAME))) {
                continue;
            }
            let name = match pk.tab {
                Tab::Screens => crate::i18n::trf("Screen {n}", &[("n", &(i + 1))]),
                _ => source.name.clone(),
            };
            let resp = ui.interact(r, ui.id().with(("share-tile", &source.id)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            crate::ui::a11y(&resp, egui::WidgetType::Button, &name);
            ui.painter().rect_filled(r, 8.0, Color32::BLACK);
            match pk.stills.get(&source.id).and_then(|s| s.drawn(ui.ctx())).as_ref() {
                Some(still) => {
                    let whole = still.size_vec2();
                    let shown = if pk.tab == Tab::Devices { r } else { fit(r, whole.x, whole.y) };
                    // Rounded where the picture reaches the tile's corners.
                    let rounding = if shown.width() > r.width() - 8.0 && shown.height() > r.height() - 8.0 { 8.0 } else { 0.0 };
                    egui::Image::new((still.id(), shown.size())).rounding(Rounding::same(rounding)).paint_at(ui, shown);
                }
                None => {
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, if pk.tab == Tab::Devices { crate::camera::CAMERA } else { SCREEN }, icon_font(28.0), t.text_muted);
                }
            }
            let selected = pk.tab == Tab::Devices && pk.camera.as_ref() == Some(&source.id);
            if resp.hovered() {
                ui.painter().rect_filled(r, 8.0, Color32::from_black_alpha(128));
                let label = crate::i18n::tr(if pk.tab == Tab::Devices { "Select" } else { "Share Screen" });
                let g = ui.painter().layout_no_wrap(label.to_string(), medium(14.0), Color32::BLACK);
                let b = Rect::from_center_size(r.center(), vec2(g.size().x + 48.0, 42.0));
                ui.painter().rect_filled(b, 8.0, Color32::WHITE);
                ui.painter().galley(b.center() - g.size() / 2.0, g, Color32::BLACK);
            }
            if resp.hovered() || selected {
                ui.painter().rect_stroke(r.expand(3.0), 11.0, Stroke::new(2.0_f32, if selected { t.accent } else { overlay(0.2) }));
            }
            let middle = r.bottom() + 17.0;
            let mark = pos2(r.left() + 8.0, middle);
            match (pk.tab, pk.icons.get(&source.id)) {
                (Tab::Applications, Some(texture)) => egui::Image::new((texture.id(), vec2(16.0, 16.0))).paint_at(ui, Rect::from_center_size(mark, vec2(16.0, 16.0))),
                (Tab::Applications, None) => window_glyph(ui, mark, t.interactive_normal, t.surface_high),
                (Tab::Screens, _) => drop(ui.painter().text(mark, Align2::CENTER_CENTER, SCREEN, icon_font(16.0), t.text_normal)),
                (Tab::Devices, _) => drop(ui.painter().text(mark, Align2::CENTER_CENTER, crate::camera::CAMERA, icon_font(16.0), t.text_normal)),
            }
            line(ui, pos2(r.left() + 24.0, middle), &name, medium(14.0), t.header_primary, r.width() - 24.0);
            if resp.clicked() {
                clicked = Some((*source).clone());
            }
        }
    });
    if pk.tab == Tab::Devices {
        if let Some(camera) = clicked.take() {
            pk.camera = Some(camera.id);
        }
    }
    clicked
}

/// The mode with its resolution and frame rate, Stream for a camera, and the
/// gear. The camera to share, when Stream is clicked.
fn footer(ui: &mut Ui, t: &Theme, pk: &mut SharePicker, card: Rect, gear: Rect) -> Option<voice::ScreenSource> {
    let mut go = None;
    let mut right = gear.left() - 8.0;
    let resp = ui.interact(gear, ui.id().with("share-gear"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    crate::ui::a11y(&resp, egui::WidgetType::Button, crate::i18n::tr("Stream Settings"));
    ui.painter().rect(gear, 8.0, overlay(if resp.hovered() || pk.menu { 0.16 } else { 0.08 }), Stroke::new(1.0_f32, t.border_subtle));
    ui.painter().text(gear.center(), Align2::CENTER_CENTER, icon::SETTINGS, icon_font(20.0), t.header_primary);
    if resp.clicked() {
        pk.menu = true;
        pk.sub = None;
    }
    if pk.tab == Tab::Devices {
        let camera = pk.cameras.iter().flatten().find(|c| Some(&c.id) == pk.camera.as_ref());
        let on = camera.is_some();
        let label = crate::i18n::tr("Stream");
        let g = ui.painter().layout_no_wrap(label.to_string(), medium(16.0), Color32::PLACEHOLDER);
        let b = Rect::from_min_max(pos2(right - g.size().x - 50.0, gear.top()), pos2(right, gear.bottom()));
        right = b.left() - 8.0;
        let resp = ui.interact(b, ui.id().with("share-stream"), if on { Sense::click() } else { Sense::hover() });
        crate::ui::a11y(&resp, egui::WidgetType::Button, label);
        let dimmed = if on { 1.0 } else { 0.5 };
        let fill = if on && resp.hovered() { t.accent.lerp_to_gamma(Color32::BLACK, 0.12) } else { t.accent };
        ui.painter().rect_filled(b, 8.0, fill.gamma_multiply(dimmed));
        ui.painter().galley(b.center() - g.size() / 2.0, g, Color32::WHITE.gamma_multiply(dimmed));
        if on && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            go = camera.map(|c| voice::ScreenSource { microphone: pk.microphone_here().map(|m| m.id.clone()), ..c.clone() });
        }
    }
    let left = card.left() + EDGE + 1.0;
    line(ui, pos2(left, card.bottom() - 47.0), crate::i18n::tr(pk.mode_here().label()), bold_font(16.0), t.header_primary, right - left);
    let q = pk.quality();
    let mut parts = vec![resolution(q.max_height), format!("{}fps", q.fps)];
    if let Some(m) = pk.microphone_here().filter(|_| pk.tab == Tab::Devices && pk.audio) {
        parts.push(m.name.clone());
    }
    let y = card.bottom() - 27.0;
    let mut x = left + 2.0;
    for part in parts {
        ui.painter().circle_filled(pos2(x, y), 1.0, t.text_muted.gamma_multiply(0.5));
        let mut job = egui::text::LayoutJob::simple_singleline(part, FontId::proportional(12.0), t.text_muted);
        job.wrap = egui::text::TextWrapping::truncate_at_width((right - x - 10.0).max(0.0));
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(x + 9.0, y - g.size().y / 2.0), g.clone(), t.text_muted);
        x += 9.0 + g.size().x + 10.0;
    }
    go
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: &str) -> voice::ScreenSource {
        voice::ScreenSource { id: id.into(), name: id.into(), is_window: id.starts_with("window"), microphone: None, game: false }
    }

    #[test]
    fn tiles_keep_their_places_while_windows_change_order() {
        let known = ["window:1".to_string(), "window:2".into(), "window:3".into()];
        let ids = |list: Vec<voice::ScreenSource>| list.into_iter().map(|s| s.id).collect::<Vec<_>>();
        let list = ["window:9", "window:3", "window:1"].map(source).to_vec();
        assert_eq!(ids(in_known_order(&known, list)), ["window:1", "window:3", "window:9"]);
    }

    #[test]
    fn every_source_has_its_tab() {
        assert_eq!(["window:1", "display:1", "camera:1"].map(|id| Tab::of(&source(id))), [Tab::Applications, Tab::Screens, Tab::Devices]);
    }

    #[test]
    fn a_cameras_picture_keeps_only_its_colours() {
        let half = |x: usize| if x < 64 { [200, 0, 0, 255] } else { [0, 0, 200, 255] };
        let rgba: Vec<u8> = (0..72).flat_map(|_| (0..128).flat_map(half)).collect();
        let f = blurred(&voice::VideoFrame { width: 128, height: 72, layout: voice::PixelLayout::Rgba, bytes: Arc::new(rgba), seq: 1 });
        assert_eq!((f.width, f.height, f.bytes.len()), (16, 9, 16 * 9 * 4));
        assert_eq!((&f.bytes[..4], &f.bytes[60..64]), (&[200, 0, 0, 255][..], &[0, 0, 200, 255][..]));
        // An odd little picture is a black one, not a crash.
        assert_eq!(blurred(&voice::VideoFrame { width: 2, height: 2, layout: voice::PixelLayout::Rgba, bytes: Arc::new(vec![9; 16]), seq: 1 }).bytes.len(), 4);
    }
}
