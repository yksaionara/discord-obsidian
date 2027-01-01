//! Go Live: sharing your screen in a voice call, and watching other people's.
//!
//! Discord's flow (main gateway): op 18 STREAM_CREATE asks to stream, op 20
//! STREAM_WATCH asks to watch someone, op 19 STREAM_DELETE stops either. Discord
//! answers with STREAM_CREATE (the stream's `rtc_server_id` / `rtc_channel_id`)
//! and STREAM_SERVER_UPDATE (token, endpoint); with your call's voice session
//! those make a second voice connection that carries the video (the `voice`
//! crate's `start_stream` / `watch_stream`). STREAM_UPDATE lists viewers;
//! STREAM_DELETE ends it. Who is live comes from `self_stream` in voice states.

use crate::app::RustCord;
use crate::backend::Command;
use crate::live_picture::LivePicture;
use crate::style::{icon_font, overlay, Theme};
use crate::ui::button::Button;
use discord::model::Id;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Margin, Order, Rect, RichText, Rounding, Sense, Stroke, Ui};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Segoe Fluent "screen" (share) and full-screen glyphs.
pub const SCREEN: &str = "\u{E7F4}";
pub const FULLSCREEN: &str = "\u{E740}";
pub const EXIT_FULLSCREEN: &str = "\u{E73F}";
/// Discord's LIVE red.
pub const LIVE_RED: Color32 = Color32::from_rgb(0xed, 0x42, 0x45);
/// The picture others see before they watch your stream: when the first is
/// sent, how often after that, and how wide it is.
const STILL_FIRST: Duration = Duration::from_secs(5);
const STILL_EVERY: Duration = Duration::from_secs(300);
const STILL_WIDTH: u32 = 512;
/// The answer to sending it, which only the log wants.
pub const STILL_TAG: &str = "stream-still";
/// How long Discord gets to set a stream up.
const SETUP_TIMEOUT: Duration = Duration::from_secs(25);
/// How many streams you can watch at once (each is its own video connection
/// and decoder, so RustCord keeps it to a few).
pub const MAX_WATCHING: usize = 4;
/// A watched stream whose connection dropped is asked for again after these
/// waits (then every last one), while its streamer is still live in your
/// call, for up to `REWATCH_FOR`: a path to the stream's server that's down
/// for a while (seen for minutes from the UAE) comes back without a click.
const REWATCH_WAITS: [Duration; 4] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(10), Duration::from_secs(20)];
const REWATCH_FOR: Duration = Duration::from_secs(300);
/// A watched stream that's connected but shows no picture for this long is
/// asked for again, which is what gets one going: `BLANK_TRIES` times, each
/// waiting this much longer. Then it's left waiting (a paused stream has no
/// picture until it goes on).
const BLANK_AFTER: Duration = Duration::from_secs(8);
const BLANK_TRIES: u32 = 3;

/// Whether a stream connected for `connected` without a picture, after `tries`
/// at it, is to be asked for again.
fn blank_too_long(connected: Duration, tries: u32) -> bool {
    tries < BLANK_TRIES && connected >= BLANK_AFTER * (tries + 1)
}

/// Stream generations (events of a stopped stream are ignored).
fn next_gen() -> u64 {
    static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// "guild:<guild>:<channel>:<user>", or "call:<channel>:<user>" in a DM call.
pub fn stream_key(guild: Option<Id>, channel: Id, user: Id) -> String {
    match guild {
        Some(g) => format!("guild:{g}:{channel}:{user}"),
        None => format!("call:{channel}:{user}"),
    }
}

/// Discord's STREAM_DELETE reasons, said the way the official app says them.
fn delete_reason(reason: Option<&str>) -> Option<&'static str> {
    Some(crate::i18n::tr(match reason? {
        "stream_full" => "The stream is full.",
        "unauthorized" => "You don't have permission to stream here.",
        "user_requested" => return None,
        "stream_ended" => "The stream ended.",
        "user_moved" | "user_disconnected" => return None,
        _ => "The stream ended.",
    }))
}

/// The second voice connection's credentials, as they arrive.
#[derive(Default)]
struct Setup {
    /// (rtc_server_id, rtc_channel_id) from STREAM_CREATE.
    rtc: Option<(u64, u64)>,
    /// (token, endpoint) from STREAM_SERVER_UPDATE.
    server: Option<(String, String)>,
    started: bool,
    /// Yours: connections lost since one last stayed up for [`STREAM_STABLE`].
    lost: usize,
    /// When to connect again after one was lost.
    again_at: Option<Instant>,
    up_since: Option<Instant>,
}

impl Setup {
    /// The connection ended for `reason`: whether to open it again, as Discord's own app
    /// does, instead of ending the stream. (A stream Discord has ended says so meanwhile:
    /// STREAM_DELETE.)
    fn reconnects(&mut self, reason: &str, now: Instant) -> bool {
        if self.up_since.take().is_some_and(|at| now.duration_since(at) >= STREAM_STABLE) {
            self.lost = 0;
        }
        let Some(wait) = STREAM_BACKOFF.get(self.lost).filter(|_| connection_lost(reason)) else { return false };
        self.lost += 1;
        self.again_at = Some(now + *wait);
        true
    }
}

/// How long to wait before opening a lost stream connection again, each time in a row.
const STREAM_BACKOFF: [Duration; 4] = [Duration::from_millis(500), Duration::from_secs(2), Duration::from_secs(4), Duration::from_secs(8)];
/// A stream up for this long starts over with those.
const STREAM_STABLE: Duration = Duration::from_secs(60);

/// Whether a stream ended because its connection did (rather than what is shared, or
/// something Discord won't change its mind about: a refused encryption or codec, malformed
/// signaling). The reasons are the voice crate's.
fn connection_lost(reason: &str) -> bool {
    const LOST: [&str; 17] = [
        "connection lost",
        "connection closed",
        // (Opening the next connection failed: the network is still away.)
        "connection failed",
        "resume failed",
        "not acknowledged",
        "timed out",
        "signaling disconnected",
        "UDP socket",
        "UDP discovery failed",
        "UDP keepalive failed",
        "UDP receive failed",
        "UDP send failed",
        "RTCP send failed",
        "NACK send failed",
        "retransmission failed",
        "reception report failed",
        "transport feedback failed",
    ];
    LOST.iter().any(|r| reason.contains(r))
}

/// Whether Discord runs the stream without end-to-end encryption.
fn not_end_to_end(reason: &str) -> bool {
    reason.contains("did not negotiate encrypted") || reason.contains("encryption downgrade")
}

/// Why a stream ended, said the way a person reads it.
fn explain_stream(reason: &str) -> String {
    if not_end_to_end(reason) {
        crate::i18n::tr("this stream isn't end-to-end encrypted, and Discord Obsidian only joins encrypted ones.").into()
    } else {
        reason.to_string()
    }
}

/// Your own Go Live.
pub struct GoLive {
    pub key: String,
    pub channel: Id,
    pub source: voice::ScreenSource,
    pub quality: voice::StreamQuality,
    pub audio: bool,
    setup: Setup,
    pub gen: u64,
    pub connected: bool,
    /// Alone in the stream: DAVE has no peer yet, so no frames are sent until someone joins.
    pub waiting: bool,
    pub handle: Option<Arc<voice::StreamHandle>>,
    pub viewers: Vec<Id>,
    requested_at: Instant,
    /// Your own picture on your tile.
    preview: LivePicture,
    /// When the picture others see before they watch is next due.
    still_due: Instant,
    /// That picture was asked of the capture.
    still_asked: bool,
}

impl GoLive {
    /// The share has followed its game to a new window: a new connection and a change of
    /// quality start from that one.
    fn follow_window(&mut self) {
        if let Some(id) = self.handle.as_ref().and_then(|h| h.followed()).filter(|id| *id != self.source.id) {
            log::info!("go live: the game's new window is shared (stream {})", self.gen);
            self.source.id = id;
        }
    }
}

/// Someone's stream you're watching.
pub struct Watching {
    pub key: String,
    pub streamer: Id,
    pub channel: Id,
    setup: Setup,
    pub gen: u64,
    pub connected: bool,
    pub handle: Option<Arc<voice::WatchHandle>>,
    requested_at: Instant,
    pub frame: LivePicture,
    pub size: (u32, u32),
    pub volume: f32,
    /// Discord's Mute Stream: silent without losing the volume.
    pub muted: bool,
    /// How far you've zoomed into the picture, and where.
    pub zoom: Zoom,
    pub fullscreen: bool,
    /// You agreed to watch it without end-to-end encryption.
    plain: bool,
    /// Who else is watching (STREAM_CREATE / STREAM_UPDATE `viewer_ids`).
    pub viewers: Vec<Id>,
    /// Asked for again after a dropped connection: (tries so far, since when).
    retry: Option<(usize, Instant)>,
    /// While it has shown no picture: when it connected, and how often it was
    /// asked for again for that (`BLANK_AFTER`).
    connected_at: Option<Instant>,
    blank: u32,
}

/// The channel list's "Streaming Now" card.
#[derive(Clone, Copy)]
pub struct StreamCard {
    pub streamer: Id,
    pub channel: Id,
    /// Where the card opens.
    pub at: egui::Pos2,
    /// The streamer's row in the channel list.
    pub row: Rect,
    /// When (egui time) the row or the card was last hovered.
    pub seen: f64,
    /// Where the card was drawn last.
    pub shown: Option<Rect>,
}

impl StreamCard {
    /// The pointer is on the card or on the way to it from the row (as tall as both).
    fn holds(&self, card: Rect, pointer: Option<egui::Pos2>) -> bool {
        let row = self.row;
        let between = Rect::from_min_max(pos2(row.right(), row.top().min(card.top())), pos2(card.left(), row.bottom().max(card.bottom())));
        pointer.is_some_and(|p| card.contains(p) || between.contains(p))
    }
}

/// How long the "Streaming Now" card stays once the pointer is off both its row and the card.
const CARD_GRACE: f64 = 0.3;

/// Where the stream popout sits: the window corner it's docked in, and how wide it is.
#[derive(Clone, Copy)]
pub struct PopoutPlace {
    pub right: bool,
    pub bottom: bool,
    pub width: f32,
    /// While it's being dragged: its top-left corner.
    pub dragged: Option<egui::Pos2>,
}

impl Default for PopoutPlace {
    /// Bottom right, Discord's starting place and size.
    fn default() -> Self {
        Self { right: true, bottom: true, width: POPOUT_WIDTH, dragged: None }
    }
}

/// The popout's starting width, the narrowest it gets, and its gap to the window's edges.
const POPOUT_WIDTH: f32 = 320.0;
const POPOUT_MIN_WIDTH: f32 = 224.0;
const POPOUT_MARGIN: f32 = 16.0;

impl PopoutPlace {
    /// Its size in `screen` for a stream `aspect` (height over width): its width, at most
    /// most of the window's and never taller than the window.
    fn size(&self, screen: Rect, aspect: f32) -> (f32, f32) {
        let room = (screen.width() - 2.0 * POPOUT_MARGIN) * 0.75;
        let tall = (screen.height() - 2.0 * POPOUT_MARGIN) * 0.75 / aspect;
        let width = self.width.min(room).min(tall).max(POPOUT_MIN_WIDTH.min(room));
        (width, width * aspect)
    }

    /// Its top-left corner, docked in its corner of `screen`.
    fn docked(&self, screen: Rect, size: egui::Vec2) -> egui::Pos2 {
        let x = if self.right { screen.right() - POPOUT_MARGIN - size.x } else { screen.left() + POPOUT_MARGIN };
        let y = if self.bottom { screen.bottom() - POPOUT_MARGIN - size.y } else { screen.top() + POPOUT_MARGIN };
        pos2(x, y)
    }
}

/// Go Live bits of the UI that aren't a stream themselves.
#[derive(Default)]
pub struct GoLiveUi {
    /// The channel list's "Streaming Now" card.
    pub card: Option<StreamCard>,
    /// Where the stream popout sits.
    pub popout: PopoutPlace,
    /// Stream preview pictures by stream key: (asked at, picture URL).
    pub previews: HashMap<String, (Instant, Option<String>)>,
    /// Watch this person once the call you're joining is up.
    pub pending_watch: Option<(Id, Id)>,
    /// The voice channel's text chat is open beside the call.
    pub chat_open: bool,
    /// The stream on the stage (clicked last), whose volume and full screen
    /// the call bar has; None: the first one.
    pub focused: Option<Id>,
    /// Discord's grid view: no stage, every tile the same size, the streams
    /// you watch playing in theirs.
    pub stream_grid: bool,
    /// How many tiles the call shows, which the room under a stage depends on.
    pub tiles: usize,
    /// The row of tiles under a stage hidden (Discord's participants toggle).
    pub strip_hidden: bool,
    /// Your stream being switched to another source, quality or audio (Change
    /// Stream, Stream Quality, Share Stream Audio): what it becomes, once the
    /// new capture has started.
    changing: Option<std::sync::mpsc::Receiver<Result<(voice::ScreenSource, voice::StreamQuality, bool), &'static str>>>,
    /// Your own stream on the stage (its tile clicked, as in Discord). It
    /// shares the stage, and its full screen, with a focused camera.
    pub own_stage: bool,
    /// The call's "Show New Message Previews".
    pub message_previews: MessagePreviews,
    /// Watched streams whose connection dropped, to be asked for again.
    rewatch: Vec<Rewatch>,
    /// The demo shows the question of [`App::sound_question_ui`].
    pub sound_question: bool,
    /// Windows is asking whether RustCord may restart as administrator: whether it was let.
    pub restarting: Option<std::sync::mpsc::Receiver<bool>>,
    /// Whose stream has no end-to-end encryption, and in which channel: whether to watch it
    /// anyway is asked (see [`App::plain_question_ui`]).
    pub plain_question: Option<(Id, Id)>,
    /// The streams (channel and streamer) you agreed to watch so, until they end.
    pub plain_streams: std::collections::HashSet<(Id, Id)>,
    /// Toggle Screen Share looks for the window of the game you're playing:
    /// the call it was pressed in (its `VoiceSession::gen`), and the answer.
    pub game_window: Option<(u64, std::sync::mpsc::Receiver<Option<voice::ScreenSource>>)>,
}

/// A watched stream to ask for again (`REWATCH_WAITS`).
struct Rewatch {
    streamer: Id,
    channel: Id,
    at: Instant,
    /// Tries so far, and when the first connection dropped.
    tries: usize,
    since: Instant,
    blank: u32,
}

/// Discord's "Show New Message Previews" (its call chat toasts): the newest
/// messages to arrive in the chat of the voice channel you're in, up to three,
/// over the call until 10 s after the last one (and while the pointer is on
/// them). Only what arrives live: nothing is fetched for them (`ui/call.rs`).
#[derive(Default)]
pub struct MessagePreviews {
    pub(crate) channel: Option<Id>,
    /// Oldest first: (message, author's avatar, its first line or what it holds).
    pub(crate) shown: Vec<(Id, String, String)>,
    pub(crate) until: Option<Instant>,
    /// Where they were drawn last (the pointer there keeps them).
    pub(crate) drawn: Option<Rect>,
}

impl MessagePreviews {
    const MAX: usize = 3;
    const LINGER: Duration = Duration::from_secs(10);

    pub fn push(&mut self, m: &discord::model::Message, text: String) {
        if self.channel != Some(m.channel_id) {
            self.shown.clear();
            self.channel = Some(m.channel_id);
        }
        if self.shown.len() == Self::MAX {
            self.shown.remove(0);
        }
        self.shown.push((m.id, m.author.avatar_or_default(64), text));
        self.until = Some(Instant::now() + Self::LINGER);
    }

    pub fn clear(&mut self) {
        self.shown.clear();
        self.until = None;
        self.drawn = None;
    }
}

/// What happened to one stream on the stage this frame.
#[derive(Default)]
struct StreamCell {
    /// Double-clicked, or its full-screen button clicked.
    double_clicked: bool,
    /// Its Mute Stream button clicked.
    mute: bool,
    close: bool,
    menu_at: Option<egui::Pos2>,
}

/// The "Screen Share" picker: monitors and windows with thumbnails, quality, audio.
/// A frame as a small JPEG.
fn still_jpeg(f: &voice::VideoFrame) -> Option<Vec<u8>> {
    let whole = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(f.width, f.height, f.bytes.as_slice())?;
    let width = STILL_WIDTH.min(f.width).max(1);
    let height = (u64::from(f.height) * u64::from(width) / u64::from(f.width.max(1))).max(1) as u32;
    let small = image::DynamicImage::ImageRgba8(image::imageops::thumbnail(&whole, width, height)).into_rgb8();
    let mut jpeg = Vec::new();
    small.write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg).ok()?;
    Some(jpeg)
}

/// `inner` fitted into `outer` keeping its aspect ratio, centred.
pub(crate) fn fit(outer: Rect, w: f32, h: f32) -> Rect {
    let scale = (outer.width() / w.max(1.0)).min(outer.height() / h.max(1.0));
    Rect::from_center_size(outer.center(), vec2(w * scale, h * scale))
}

/// The full-screen button on a stream's picture, bottom-right, for while the
/// pointer is on the picture. True when clicked.
/// A watched stream's zoom: how far in (1 is the whole picture) and which point of the
/// picture (0–1 each way) is in the middle.
#[derive(Clone, Copy)]
pub struct Zoom {
    scale: f32,
    target: f32,
    center: egui::Vec2,
}

impl Default for Zoom {
    fn default() -> Self {
        Self { scale: 1.0, target: 1.0, center: vec2(0.5, 0.5) }
    }
}

/// The furthest a stream zooms in.
const MAX_ZOOM: f32 = 8.0;

impl Zoom {
    /// The wheel over `video` zooms toward the pointer, easing to where it's going as the
    /// app's other animations do; dragging (`drag`) looks around while zoomed in. Gives the
    /// part of the picture to show, as texture coordinates.
    fn update(&mut self, ui: &Ui, video: Rect, hovered: bool, drag: egui::Vec2) -> Rect {
        if hovered {
            let wheel = ui.input(|i| i.raw_scroll_delta.y);
            if wheel != 0.0 {
                self.target = (self.target * (wheel * 0.004).exp()).clamp(1.0, MAX_ZOOM);
            }
        }
        let before = self.scale;
        if (self.target - self.scale).abs() > 0.001 {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            self.scale += (self.target - self.scale) * (1.0 - (-dt * 14.0).exp());
            if (self.target - self.scale).abs() < 0.002 {
                self.scale = self.target;
            }
            ui.ctx().request_repaint();
        }
        let middle = vec2(0.5, 0.5);
        // The point of the picture under the pointer stays under it.
        if self.scale != before {
            if let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| video.contains(*p)) {
                let at = (p - video.min) / video.size();
                let under = self.center + (at - middle) / before;
                self.center = under - (at - middle) / self.scale;
            }
        }
        if self.scale > 1.0 && drag != egui::Vec2::ZERO {
            self.center -= drag / video.size() / self.scale;
        }
        let half = 0.5 / self.scale;
        self.center.x = self.center.x.clamp(half, 1.0 - half);
        self.center.y = self.center.y.clamp(half, 1.0 - half);
        Rect::from_center_size(self.center.to_pos2(), vec2(2.0 * half, 2.0 * half))
    }

    fn zoomed(&self) -> bool {
        self.target > 1.0 || self.scale > 1.0
    }

    fn reset(&mut self) {
        self.target = 1.0;
    }
}

/// While zoomed in: the zoom (as "2.5×") with Reset, at the top middle of `video`.
fn zoom_pill(ui: &mut Ui, video: Rect, id: egui::Id, scale: f32) -> bool {
    let font = FontId::new(13.0, egui::FontFamily::Name(crate::style::BOLD.into()));
    let text = format!("{scale:.1}×   {}", crate::i18n::tr("Reset"));
    let g = ui.painter().layout_no_wrap(text, font, Color32::WHITE);
    let pill = Rect::from_center_size(pos2(video.center().x, video.top() + 26.0), g.size() + vec2(24.0, 12.0));
    let r = ui.interact(pill, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    ui.painter().rect_filled(pill, pill.height() / 2.0, Color32::from_black_alpha(if r.hovered() { 220 } else { 170 }));
    ui.painter().galley(pill.center() - g.size() / 2.0, g, Color32::WHITE);
    r.clicked()
}

/// Seconds a full-screen stream's controls stay after the pointer last moved.
const CONTROLS_LINGER: f32 = 2.5;

/// What was clicked on a stream's control bar.
#[derive(Default, Clone, Copy)]
pub struct StreamControls {
    pub fullscreen: bool,
    pub mute: bool,
}

/// Discord's controls over a watched stream under the pointer: a dark fade along the
/// bottom of `over`, with Mute Stream and (`Some` whether it's on) Full Screen at its
/// right. Shown while the pointer is anywhere on the stream (buttons included); a stream
/// that's only a still has none.
pub fn stream_controls(ui: &mut Ui, over: Rect, id: egui::Id, muted: bool, fullscreen: Option<bool>) -> StreamControls {
    let mut out = StreamControls::default();
    if !ui.rect_contains_pointer(over) || over.width() < 160.0 || over.height() < 90.0 {
        return out;
    }
    let bar = Rect::from_min_max(pos2(over.left(), over.bottom() - 56.0), over.max);
    let p = ui.painter_at(over);
    // The fade: transparent at the top of the bar to dark at the bottom.
    let mut mesh = egui::Mesh::default();
    let (clear, dark) = (Color32::TRANSPARENT, Color32::from_black_alpha(170));
    mesh.colored_vertex(bar.left_top(), clear);
    mesh.colored_vertex(bar.right_top(), clear);
    mesh.colored_vertex(bar.right_bottom(), dark);
    mesh.colored_vertex(bar.left_bottom(), dark);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(egui::Shape::mesh(mesh));
    let button = |ui: &mut Ui, right: f32, key: &str, glyph: &str, tip: &str| {
        let b = Rect::from_center_size(pos2(right - 18.0, bar.bottom() - 26.0), vec2(36.0, 36.0));
        let r = ui.interact(b, id.with(key), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        if r.hovered() {
            ui.painter().rect_filled(b, 8.0, Color32::from_white_alpha(28));
        }
        ui.painter().text(b.center(), Align2::CENTER_CENTER, glyph, icon_font(18.0), Color32::WHITE);
        r.on_hover_text(crate::i18n::tr(tip)).clicked()
    };
    let mut right = bar.right() - 10.0;
    if let Some(on) = fullscreen {
        out.fullscreen = button(ui, right, "fullscreen", if on { EXIT_FULLSCREEN } else { FULLSCREEN }, if on { "Exit Full Screen" } else { "Full Screen" });
        right -= 40.0;
    }
    let mute_glyph = if muted { crate::style::icon::MUTE } else { crate::style::icon::SPEAK };
    out.mute = button(ui, right, "mute", mute_glyph, if muted { "Unmute Stream" } else { "Mute Stream" });
    out
}

/// Discord's "Stream Info" card, top-left of `over`: (label, value) rows,
/// as wide as its longest row needs.
pub(crate) fn stream_info_card(p: &egui::Painter, over: Rect, rows: &[(&str, String)]) {
    let bold = |size: f32| FontId::new(size, egui::FontFamily::Name(crate::style::BOLD.into()));
    let label_color = crate::style::rgba(255, 255, 255, 200);
    let laid: Vec<_> = rows
        .iter()
        .map(|(k, v)| (p.layout_no_wrap(crate::i18n::tr(k).to_string(), FontId::proportional(12.5), label_color), p.layout_no_wrap(v.clone(), bold(13.0), Color32::WHITE)))
        .collect();
    let width = laid.iter().map(|(k, v)| k.size().x + v.size().x + 32.0).fold(210.0_f32, f32::max);
    let card = Rect::from_min_size(over.min + vec2(12.0, 12.0), vec2(width, 12.0 + 19.0 * (rows.len() + 1) as f32));
    p.rect_filled(card, 8.0, Color32::from_black_alpha(185));
    p.text(card.min + vec2(10.0, 8.0), Align2::LEFT_TOP, crate::i18n::tr("Stream Info"), bold(13.0), Color32::WHITE);
    for (i, (k, v)) in laid.into_iter().enumerate() {
        let y = card.top() + 8.0 + 19.0 * (i + 1) as f32;
        p.galley(pos2(card.left() + 10.0, y), k, label_color);
        p.galley(pos2(card.right() - 10.0 - v.size().x, y), v, Color32::WHITE);
    }
}

/// A bitrate as Discord writes it: "18.2 Mbps".
fn mbps(kbps: u32) -> String {
    format!("{:.1} Mbps", kbps as f32 / 1000.0)
}

/// What a stage (a watched stream or a camera, big) leaves for the call's tiles.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stage {
    /// Nothing on the stage: the tiles have the whole area, as a grid.
    Off,
    /// The tiles right under the stage: one row, or as many as show everyone.
    Strip(Rect),
    /// Those hidden: the button that shows it again goes here.
    Hidden(Rect),
}

/// Height of a row of tiles under a stage, and the rows' gap to the stage and
/// each other.
const STRIP_H: f32 = 118.0;
pub const STRIP_GAP: f32 = 8.0;
/// How much of a call's height the tiles under a stage may take when one row
/// can't show everyone.
const STRIP_SHARE: f32 = 0.36;
/// Narrowest a tile under a stage gets (width over height) before the tiles
/// go into another row.
pub const MIN_STRIP_RATIO: f32 = 1.2;
/// A row gets this low to hold more tiles before there is another row.
const MIN_STRIP_H: f32 = 84.0;
/// Room under a stage whose row is hidden, for the button that shows it.
const SHOW_STRIP_H: f32 = 44.0;

/// `n` tiles under a stage, all of them in view: the fewest rows no higher
/// than `row_h` that hold them, `area.y` high at most together. Returns the
/// tiles per row and their size.
pub fn strip_rows(n: usize, area: egui::Vec2, row_h: f32) -> (usize, egui::Vec2) {
    let n = n.max(1);
    let mut rows = 1;
    loop {
        let cols = n.div_ceil(rows);
        let h = row_h.min((area.y - STRIP_GAP * (rows - 1) as f32) / rows as f32).max(1.0);
        let w = ((area.x - STRIP_GAP * (cols - 1) as f32) / cols as f32).min(h * 16.0 / 9.0);
        if w >= h.min(MIN_STRIP_H) * MIN_STRIP_RATIO || cols == 1 {
            return (cols, vec2(w.max(1.0), h.min(w.max(1.0) / MIN_STRIP_RATIO)));
        }
        rows += 1;
    }
}

/// The same for tiles already given `area` by `stage_layout`.
pub fn strip_tiles(n: usize, area: egui::Vec2) -> (usize, egui::Vec2) {
    strip_rows(n, area, STRIP_H.min(area.y))
}

/// Discord's stage: the picture as big as `area` allows at `aspect` (the
/// whole width while the window is taller than the picture), the call's
/// `tiles` right under it, the two centred together. Returns the stage and
/// the rest.
pub fn stage_layout(area: Rect, aspect: f32, strip_hidden: bool, tiles: usize) -> (Rect, Stage) {
    let below = if strip_hidden {
        SHOW_STRIP_H
    } else {
        let (cols, size) = strip_rows(tiles, vec2(area.width(), area.height() * STRIP_SHARE), STRIP_H.min(area.height() * 0.24));
        tiles.max(1).div_ceil(cols) as f32 * (size.y + STRIP_GAP)
    };
    let h = (area.width() / aspect.max(0.1)).min(area.height() - below).max(0.0);
    let top = area.top() + ((area.height() - h - below) / 2.0).max(0.0);
    let stage = Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), h));
    if strip_hidden {
        (stage, Stage::Hidden(Rect::from_min_max(pos2(area.left(), stage.bottom()), pos2(area.right(), stage.bottom() + below))))
    } else {
        (stage, Stage::Strip(Rect::from_min_max(pos2(area.left(), stage.bottom() + STRIP_GAP), pos2(area.right(), stage.bottom() + below))))
    }
}

/// A dark button over a stream or camera, its top right corner at `corner`:
/// `glyph` and, when `named`, its name (a tooltip otherwise). Red under the
/// pointer when it `ends` something. Returns its left side and whether it was
/// clicked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn over_picture(ui: &Ui, corner: egui::Pos2, height: f32, id: egui::Id, glyph: &str, name: &str, named: bool, ends: bool) -> (f32, bool) {
    let name = crate::i18n::tr(name);
    let label = named.then(|| ui.painter().layout_no_wrap(name.into(), crate::style::medium(14.0), Color32::WHITE));
    let width = label.as_ref().map_or(height, |g| height + g.size().x + 10.0);
    let b = Rect::from_min_size(corner - vec2(width, 0.0), vec2(width, height));
    let r = ui.interact(b, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    crate::ui::a11y(&r, egui::WidgetType::Button, name);
    let fill = match (r.hovered(), ends) {
        (true, true) => LIVE_RED,
        (true, false) => Color32::from_black_alpha(220),
        _ => Color32::from_black_alpha(170),
    };
    let p = ui.painter();
    p.rect_filled(b, 8.0, fill);
    p.text(b.left_center() + vec2(height / 2.0, 0.0), Align2::CENTER_CENTER, glyph, icon_font(height * 0.4), Color32::WHITE);
    let r = match label {
        Some(g) => {
            p.galley(pos2(b.left() + height - 2.0, b.center().y - g.size().y / 2.0), g, Color32::WHITE);
            r
        }
        None => r.on_hover_text(name),
    };
    (b.left(), r.clicked())
}

/// The way out of full screen, in its top right corner (Esc does it too).
pub(crate) fn exit_full_screen_button(ui: &Ui, screen: Rect) -> (f32, bool) {
    over_picture(ui, screen.right_top() + vec2(-20.0, 20.0), 36.0, egui::Id::new("exit_full_screen"), EXIT_FULLSCREEN, "Exit Full Screen", true, false)
}

/// Whether what lies over a full-screen picture shows: as the pointer moves
/// and for a moment after, then the pointer goes too.
pub(crate) fn full_screen_controls(ctx: &egui::Context) -> bool {
    const REST: f64 = 3.0;
    let id = egui::Id::new(("full_screen_controls", ctx.viewport_id()));
    let pass = ctx.cumulative_pass_nr();
    let (now, moved) = ctx.input(|i| (i.time, i.pointer.delta() != egui::Vec2::ZERO || i.pointer.any_down()));
    let (last, seen) = ctx.data(|d| d.get_temp::<(f64, u64)>(id)).unwrap_or_default();
    // (Just entered, they show too.)
    let last = if moved || seen + 1 < pass { now } else { last };
    ctx.data_mut(|d| d.insert_temp(id, (last, pass)));
    let left = last + REST - now;
    if left > 0.0 {
        ctx.request_repaint_after(Duration::from_secs_f64(left));
    } else {
        ctx.set_cursor_icon(CursorIcon::None);
    }
    left > 0.0
}

/// Discord's red "LIVE" pill; returns its width.
pub fn paint_live(p: &egui::Painter, left_center: egui::Pos2, size: f32) -> f32 {
    let font = FontId::new(size, egui::FontFamily::Name(crate::style::BOLD.into()));
    let g = p.layout_no_wrap(crate::i18n::tr("LIVE").into(), font, Color32::WHITE);
    let r = Rect::from_min_size(pos2(left_center.x, left_center.y - g.size().y / 2.0 - 2.0), g.size() + vec2(10.0, 4.0));
    p.rect_filled(r, 4.0, LIVE_RED);
    p.galley(r.min + vec2(5.0, 2.0), g, Color32::WHITE);
    r.width()
}

impl RustCord {
    // ---- your stream ------------------------------------------------------------

    /// The call you're in can be shared from (connected, not already live).
    pub fn can_go_live(&self) -> bool {
        self.voice.as_ref().is_some_and(|v| v.connected) && self.go_live.is_none()
    }

    /// Your stream's numbers (Stream Info on your tile, the connection stats,
    /// the game overlay): what is sent, against the frame rate you picked.
    /// None while you're not live. Discord sends no video until someone
    /// watches, so until then there is no frame rate to show.
    pub fn own_stream_info(&self) -> Option<Vec<(&'static str, String)>> {
        let g = self.go_live.as_ref()?;
        let s = g.handle.as_ref().map(|h| h.stats()).unwrap_or_default();
        let sending = s.fps >= 0.5 || !g.viewers.is_empty();
        let fps = if sending { format!("{:.0} / {}", s.fps, g.quality.fps) } else { crate::i18n::tr("No viewers yet").to_string() };
        let mut rows = vec![("FPS:", fps)];
        if s.width > 0 {
            rows.push(("Resolution:", format!("{} x {}", s.width, s.height)));
        }
        if sending {
            rows.push(("Bitrate:", mbps(s.bitrate_kbps)));
        }
        if !s.engine.is_empty() {
            rows.push(("Encoder:", s.engine.to_string()));
        }
        rows.push(("Dropped frames:", s.dropped.to_string()));
        rows.push(("Viewers:", g.viewers.len().to_string()));
        Some(rows)
    }

    /// The same in one line, for the game overlay: "1440p · 143/144 FPS ·
    /// 18.2 Mbps", or that nobody watches yet.
    pub fn own_stream_line(&self) -> Option<String> {
        let g = self.go_live.as_ref()?;
        let s = g.handle.as_ref().map(|h| h.stats()).unwrap_or_default();
        if s.fps < 0.5 && g.viewers.is_empty() {
            return Some(crate::i18n::tr("No viewers yet").to_string());
        }
        let size = if s.height > 0 { format!("{}p · ", s.height) } else { String::new() };
        Some(format!("{size}{:.0}/{} FPS · {}", s.fps, g.quality.fps, mbps(s.bitrate_kbps)))
    }

    /// Your stream's Stream Info over its tile while the pointer is on it.
    pub fn own_stream_info_over(&self, ui: &Ui, rect: Rect) {
        if self.voice_ui.prefs.hide_stream_info || rect.width() < 320.0 || !ui.rect_contains_pointer(rect) {
            return;
        }
        let Some(rows) = self.own_stream_info() else { return };
        stream_info_card(&ui.painter_at(rect), rect, &rows);
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    /// Your stream is up, so what it shows can be changed (one change at a time).
    pub fn can_change_stream(&self) -> bool {
        self.go_live.as_ref().is_some_and(|g| g.connected && g.handle.is_some()) && self.golive_ui.changing.is_none()
    }

    /// Whether the user panel's Share Your Screen lists the streams you watch
    /// (Discord's "Stop Watching — name"): any, unless the only one is on the stage.
    pub fn offers_stop_watching(&self) -> bool {
        let staged = (!self.golive_ui.stream_grid).then(|| self.focused_watch().map(|w| w.streamer)).flatten();
        match self.watching.as_slice() {
            [] => false,
            [only] => staged != Some(only.streamer),
            _ => true,
        }
    }

    /// Those rows: each stream you watch, with whose it is.
    pub fn stop_watching_rows(&self) -> Vec<(Id, String)> {
        if !self.offers_stop_watching() {
            return Vec::new();
        }
        self.watching
            .iter()
            .map(|w| {
                let gid = self.store.channels.get(&w.channel).and_then(|c| c.guild_id);
                let name = self.store.nick_in(gid, Some(w.channel), w.streamer).or_else(|| self.store.users.get(&w.streamer).map(|u| u.display_name().to_string())).unwrap_or_default();
                (w.streamer, name)
            })
            .collect()
    }

    /// Switch your stream to `source` at `quality`, with or without its audio,
    /// without ending it (viewers keep watching). The new capture starts in the
    /// background; until then the stream goes on as it was.
    pub fn change_go_live(&mut self, mut source: voice::ScreenSource, quality: voice::StreamQuality, audio: bool) {
        source.game = self.shares_game(&source.id);
        let Some(g) = self.go_live.as_ref() else { return };
        if g.source == source && g.quality == quality && g.audio == audio {
            return;
        }
        // A camera opens once: at another quality it has to be let go first.
        let same_camera = g.source.id == source.id && source.is_camera();
        let Some(handle) = g.handle.clone().filter(|_| !same_camera) else {
            // Or not connected yet: nobody is watching, so start over with it.
            self.stop_go_live();
            self.start_go_live(source, quality, audio);
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new().name("obsidian-change-stream".into()).spawn(move || {
            let result = handle.change(&source, quality, audio).map(|()| (source, quality, audio));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        if spawned.is_ok() {
            self.golive_ui.changing = Some(rx);
        }
    }

    /// A stream switch that finished: what you share now, or why it couldn't.
    fn poll_change_stream(&mut self) {
        let Some(rx) = self.golive_ui.changing.as_ref() else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("The stream has ended"),
        };
        self.golive_ui.changing = None;
        match result {
            Ok((source, quality, audio)) => {
                self.remember_stream_choice(quality, audio);
                if let Some(g) = self.go_live.as_mut() {
                    log::info!("go live: now sharing {} at {}p{} (audio {audio})", source.name, quality.max_height, quality.fps);
                    (g.source, g.quality, g.audio) = (source, quality, audio);
                }
            }
            // The stream itself ended: that has its own notice.
            Err(_) if self.go_live.is_none() => {}
            Err(e) => self.toast(crate::i18n::trf("Couldn't change the stream: {error}", &[("error", &e)]), true),
        }
    }

    /// What to go live at: the Stream Mode last picked, or its own resolution
    /// and frame rate.
    fn stream_quality_pref(&self) -> voice::StreamQuality {
        self.voice_ui.prefs.stream_mode.quality().unwrap_or_else(|| self.custom_stream_quality())
    }

    /// Custom's resolution and frame rate as last gone live with: ones the
    /// picker offers, or Discord's 1080p60.
    pub(crate) fn custom_stream_quality(&self) -> voice::StreamQuality {
        let p = &self.voice_ui.prefs;
        let max_height = if [720, 1080, 1440, 0].contains(&p.stream_height) { p.stream_height } else { 1080 };
        let fps = if voice::STREAM_FPS.contains(&p.stream_fps) { p.stream_fps } else { 60 };
        voice::StreamQuality { max_height, fps }
    }

    /// Keep the quality and Mute stream audio gone live with for next time. A
    /// quality that isn't the Stream Mode's makes it Custom.
    fn remember_stream_choice(&mut self, quality: voice::StreamQuality, audio: bool) {
        let p = &mut self.voice_ui.prefs;
        p.stream_audio = audio;
        if p.stream_mode.quality() != Some(quality) {
            p.stream_mode = crate::share_picker::StreamMode::Custom;
            (p.stream_height, p.stream_fps) = (quality.max_height, quality.fps);
        }
        self.voice_ui.changed();
    }

    /// Op 18: ask Discord for a stream in the call you're in.
    pub(crate) fn start_go_live(&mut self, mut source: voice::ScreenSource, quality: voice::StreamQuality, audio: bool) {
        self.remember_stream_choice(quality, audio);
        let Some(me) = self.store.me_id() else { return };
        let Some((guild, channel)) = self.voice.as_ref().filter(|v| v.connected).map(|v| (v.guild, v.channel)) else {
            self.toast(crate::i18n::tr("Join a voice channel to stream."), true);
            return;
        };
        source.game = self.shares_game(&source.id);
        let key = stream_key(guild, channel, me);
        log::info!("go live: requesting {key}");
        // As web: the stream asks for the call's own region (a server channel's Region
        // Override, a DM call's region); the backend falls back to the closest measured.
        let region = match guild {
            Some(_) => self.store.channels.get(&channel).and_then(|c| c.rtc_region.clone()),
            None => self.calls.get(&channel).and_then(|c| c.region.clone()),
        };
        self.backend.send(Command::StreamCreate { guild, channel, region });
        self.golive_ui.own_stage = false;
        self.go_live = Some(GoLive {
            key,
            channel,
            source,
            quality,
            audio,
            setup: Setup::default(),
            gen: next_gen(),
            connected: false,
            waiting: false,
            handle: None,
            viewers: Vec::new(),
            requested_at: Instant::now(),
            preview: LivePicture::default(),
            still_due: Instant::now() + STILL_FIRST,
            still_asked: false,
        });
    }

    /// Rencord's StreamerModeOnStream: Streamer Mode comes on as you start
    /// sharing your screen and goes with it. (Only then: switched off in the
    /// middle of a stream, it stays off.)
    pub fn streamer_mode_on_stream_tick(&mut self) {
        let on = self.go_live.is_some() && self.rencord.enabled(rencord::plugins::streamer_mode_on_stream::ID).is_some();
        if on != self.streamer_mode_streaming {
            self.streamer_mode_streaming = on;
            self.prefs.streamer_mode_for_stream = on;
            crate::features::apply_prefs(&self.prefs);
        }
    }

    /// Streamer Mode switched by hand, for the stream that's running too.
    pub fn set_streamer_mode(&mut self, on: bool) {
        self.prefs.streamer_mode = on;
        self.prefs.streamer_mode_for_stream &= on;
        self.save_prefs();
    }

    /// Custom Keybinds' Toggle Screen Share (Discord's TOGGLE_GO_LIVE_STREAMING):
    /// stops your stream; otherwise, in a call you can stream in, streams the
    /// game Discord Obsidian sees you playing, at the quality and audio last
    /// gone live with. Like Discord's, it starts nothing while no game is recognised.
    pub fn toggle_screen_share_key(&mut self) {
        if self.go_live.is_some() {
            self.stop_go_live();
            return;
        }
        // (A search left from an earlier call doesn't hold this one up.)
        let searching = |gen: u64| self.golive_ui.game_window.as_ref().is_some_and(|(g, _)| *g == gen);
        let Some(gen) = self.voice.as_ref().filter(|v| self.can_go_live() && !searching(v.gen)).map(|v| v.gen) else { return };
        let Some(pid) = self.games.playing.as_ref().map(|p| p.pid) else {
            log::info!("go live: Toggle Screen Share pressed, but no game is recognised");
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.ctx.clone();
        // Listing the windows takes a moment: off the UI thread.
        let spawned = std::thread::Builder::new().name("obsidian-game-window".into()).spawn(move || {
            let found = voice::screen_sources().ok().and_then(|list| list.into_iter().find(|s| s.is_window && crate::games::window_pid(&s.id) == Some(pid)));
            let _ = tx.send(found);
            ctx.request_repaint();
        });
        if spawned.is_ok() {
            self.golive_ui.game_window = Some((gen, rx));
        }
    }

    /// Toggle Screen Share's search answered: stream the game's window if
    /// you're still in the same call (not one joined since) and not live yet.
    fn game_window_found(&mut self) {
        let Some(answer) = self.golive_ui.game_window.as_ref().and_then(|(_, rx)| match rx.try_recv() {
            Ok(answer) => Some(answer),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
        }) else {
            return;
        };
        let Some((gen, _)) = self.golive_ui.game_window.take() else { return };
        let Some(source) = answer else {
            log::info!("go live: the game you're playing has no window to stream");
            return;
        };
        if self.go_live.is_some() || !self.can_go_live() || self.voice.as_ref().is_none_or(|v| v.gen != gen) {
            return;
        }
        log::info!("go live: Toggle Screen Share streams the game's window");
        let (quality, audio) = (self.stream_quality_pref(), self.voice_ui.prefs.stream_audio);
        self.start_go_live(source, quality, audio);
    }

    pub fn stop_go_live(&mut self) {
        let Some(g) = self.go_live.take() else { return };
        log::info!("go live: stopping {}", g.key);
        if let Some(h) = &g.handle {
            h.stop();
        }
        self.backend.send(Command::StreamDelete(g.key));
    }

    // ---- watching ---------------------------------------------------------------

    /// The stream that gets the big stage, the call bar's volume and full screen:
    /// the one picked last (or the first one, once that ends).
    pub fn focused_watch(&self) -> Option<&Watching> {
        let focused = self.golive_ui.focused;
        self.watching.iter().find(|w| Some(w.streamer) == focused).or(self.watching.first())
    }

    /// Op 20: watch `streamer`'s stream in the call you're in. The first one
    /// goes on the stage, so it's plain which it is. With two or more others
    /// live in the call the next ones play beside it (up to `MAX_WATCHING`)
    /// and the view stays as it is; otherwise one takes the other's place.
    /// Already watching it: put it on the stage.
    pub fn watch_stream(&mut self, streamer: Id) {
        self.watch_stream_as(streamer, false);
    }

    /// The button beside a stream tile's "Watch": watch `streamer`'s stream
    /// too, beside the ones open, leaving the stage as it is.
    pub fn watch_stream_beside(&mut self, streamer: Id) {
        self.watch_stream_as(streamer, true);
    }

    fn watch_stream_as(&mut self, streamer: Id, beside: bool) {
        self.golive_ui.rewatch.retain(|r| r.streamer != streamer);
        let Some((guild, channel)) = self.voice.as_ref().filter(|v| v.connected).map(|v| (v.guild, v.channel)) else {
            self.toast(crate::i18n::tr("Join the voice channel to watch."), true);
            return;
        };
        let me = self.store.me_id();
        // Watching our own stream would send op 20 for the stream being sent.
        // Use the local preview instead, without opening or deleting a watch.
        if me == Some(streamer) {
            if self.go_live.as_ref().is_some_and(|g| g.channel == channel) {
                self.golive_ui.own_stage = true;
                self.golive_ui.stream_grid = true;
                self.camera.focused = None;
            }
            return;
        }
        if self.watching.iter().any(|w| w.streamer == streamer) {
            if !beside {
                self.focus_stream(Some(streamer));
            }
            return;
        }
        let live = self.store.voice.get(&channel).map_or(0, |users| {
            users.iter().filter(|u| Some(**u) != me && self.store.voice_flags_in(channel, **u).streaming).count()
        });
        let multiple = beside || live >= 2;
        // Streams of a call you've left go first; one stream replaces another.
        let stop: Vec<Id> = self.watching.iter().filter(|w| !multiple || w.channel != channel).map(|w| w.streamer).collect();
        for s in stop {
            self.stop_watch(s);
        }
        if self.watching.len() >= MAX_WATCHING {
            self.toast(crate::i18n::trf("You can watch up to {n} streams at once. Stop one first.", &[("n", &MAX_WATCHING)]), true);
            return;
        }
        let key = stream_key(guild, channel, streamer);
        let max = self.volume_max();
        log::info!("watch: requesting {key}");
        self.backend.send(Command::StreamWatch(key.clone()));
        self.watching.push(Watching {
            key,
            streamer,
            channel,
            setup: Setup::default(),
            gen: next_gen(),
            connected: false,
            handle: None,
            requested_at: Instant::now(),
            frame: LivePicture::default(),
            size: (16, 9),
            volume: self.voice_ui.prefs.stream_volumes.get(&streamer.0).map_or(1.0, |v| v.min(max) / 100.0),
            // Muted last time: their next stream starts muted too.
            muted: self.voice_ui.prefs.stream_mutes.contains(&streamer.0),
            zoom: Zoom::default(),
            fullscreen: false,
            plain: self.golive_ui.plain_streams.contains(&(channel, streamer)),
            viewers: Vec::new(),
            retry: None,
            connected_at: None,
            blank: 0,
        });
        if self.watching.len() == 1 {
            self.focus_stream(Some(streamer));
        }
    }

    /// Developer aid for the demo, with RUSTCORD_DEV_CALL=connected:
    /// RUSTCORD_DEV_STREAM=1920x1080@60 watches a stream that nobody sends.
    pub fn watch_pretend_stream(&mut self) {
        let Ok(kind) = crate::diagnostics::dev_var("RUSTCORD_DEV_STREAM") else { return };
        let numbers: Vec<usize> = kind.split(['x', '@']).filter_map(|n| n.parse().ok()).collect();
        let (&[width, height, fps], true) = (&numbers[..], self.watching.is_empty()) else { return };
        let Some(channel) = self.voice.as_ref().map(|v| v.channel) else { return };
        let people = self.store.voice.get(&channel).into_iter().flatten().copied();
        let Some(streamer) = people.into_iter().find(|u| self.store.voice_flags_in(channel, *u).streaming) else { return };
        self.watch_stream(streamer);
        if let Some(w) = self.watching.last_mut() {
            w.connected = true;
            w.handle = Some(Arc::new(voice::WatchHandle::pretend(width, height, fps as u32, eframe::new_picture)));
        }
    }

    /// Windows doesn't let Discord Obsidian record the program you stream: whether your
    /// viewers are to hear everything this PC plays instead. Discord Obsidian doesn't
    /// decide that by itself: you shared one window, not the rest. (The question
    /// is about this one: it goes away when something else is shared.) If the
    /// program runs as administrator, Discord Obsidian can do so too.
    pub fn sound_question_ui(&mut self, ctx: &egui::Context) {
        match self.golive_ui.restarting.as_ref().map(|told| told.try_recv()) {
            Some(Ok(true)) => {
                log::info!("restarting as administrator");
                return self.quit(ctx);
            }
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) | None => {}
            // (Not let: the question stays.)
            Some(_) => self.golive_ui.restarting = None,
        }
        let handle = self.go_live.as_ref().and_then(|g| g.handle.as_ref());
        let asked = handle.and_then(|h| h.unheard_program());
        let Some(program) = asked.or(self.golive_ui.sound_question.then_some(0)) else { return };
        #[cfg(windows)]
        let above = program == 0 || voice::runs_above(program);
        #[cfg(not(windows))]
        let above = program == 0;
        let text = crate::i18n::tr(if above {
            "This program runs as administrator, so Windows doesn't let Discord Obsidian record it. Discord Obsidian can restart as administrator too, and then offers to reconnect you to the call. Or let your viewers hear everything this PC plays, except the call."
        } else {
            "Windows doesn't let Discord Obsidian record this program. If it runs as administrator, start Discord Obsidian as administrator too. Or let your viewers hear everything this PC plays, except the call."
        });
        let waiting = self.golive_ui.restarting.is_some();
        let mut restart = false;
        let answer = crate::ui::button::Alert::new("stream_sound", crate::i18n::tr("Your stream has no sound"), Button::primary("Share All Sound")).subtitle(text).show(ctx, &self.theme, |ui| {
            if above {
                let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::hover());
                let button = Button::secondary("Restart as Administrator").size(crate::ui::button::Size::Md).loading(waiting);
                restart = button.show_at(ui, &self.theme, row, egui::Id::new("stream_sound_restart")).clicked();
            }
        });
        #[cfg(windows)]
        if restart && !waiting && program != 0 {
            let exe = self.updater.as_ref().map(|u| u.exe()).or_else(|| std::env::current_exe().ok());
            let (tell, told) = std::sync::mpsc::channel();
            let ctx = ctx.clone();
            // (On a thread of its own: Windows' question can stay open for as long as it likes.)
            std::thread::spawn(move || {
                let started = exe.is_some_and(|exe| match crate::app::start_successor_as_administrator(&exe) {
                    Ok(()) => true,
                    Err(e) => {
                        log::warn!("couldn't restart as administrator: {e}");
                        false
                    }
                });
                let _ = tell.send(started);
                ctx.request_repaint();
            });
            self.golive_ui.restarting = Some(told);
        }
        #[cfg(not(windows))]
        let _ = restart;
        if answer.confirm || answer.cancel {
            if let Some(handle) = handle {
                handle.share_all_sound(program, answer.confirm);
            }
            self.golive_ui.sound_question = false;
        }
    }

    /// The stream you wanted to watch has no end-to-end encryption, or no longer has it:
    /// whether to watch it anyway. Discord Obsidian joins no such stream unasked.
    pub fn plain_question_ui(&mut self, ctx: &egui::Context) {
        let Some((streamer, channel)) = self.golive_ui.plain_question else { return };
        // The question goes away with the call or the stream.
        let there = self.voice.as_ref().is_some_and(|v| v.connected && v.channel == channel);
        if !there || !self.store.voice_flags_in(channel, streamer).streaming {
            self.golive_ui.plain_question = None;
            return;
        }
        let text = crate::i18n::tr("The connection to Discord is encrypted, but Discord itself could see and hear this stream. Do you want to watch it anyway?");
        let title = crate::i18n::tr("This stream isn't end-to-end encrypted");
        let answer = crate::ui::button::Alert::new("stream_plain", title, Button::primary("Watch Anyway")).subtitle(text).show(ctx, &self.theme, |_| {});
        if answer.confirm || answer.cancel {
            self.golive_ui.plain_question = None;
        }
        if answer.confirm {
            self.golive_ui.plain_streams.insert((channel, streamer));
            self.watch_stream(streamer);
        }
    }

    /// `streamer`'s stream is over: whether you'd watch their next one without end-to-end
    /// encryption is a new question.
    pub fn plain_stream_ended(&mut self, streamer: Id) {
        self.golive_ui.plain_streams.retain(|(_, who)| *who != streamer);
    }

    /// Takes watch `i` off the list and closes its connection (without telling Discord).
    fn drop_watch(&mut self, i: usize) -> Watching {
        let w = self.watching.remove(i);
        if let Some(h) = &w.handle {
            h.stop();
        }
        if w.fullscreen {
            self.set_call_fullscreen(false);
        }
        if self.golive_ui.focused == Some(w.streamer) {
            self.golive_ui.focused = None;
        }
        w
    }

    /// Whether `streamer` is still live in `channel`, the call you're in.
    fn still_streaming(&self, streamer: Id, channel: Id) -> bool {
        self.voice.as_ref().is_some_and(|v| v.channel == channel && v.connected) && self.store.voice_flags_in(channel, streamer).streaming
    }

    /// A watched stream's connection dropped or never came up: while its
    /// streamer is still live in your call, close it and ask for it again
    /// after a wait (`REWATCH_WAITS`), the first time with a notice. False:
    /// it has had its tries, or the stream is gone; stop watching it.
    fn rewatch_later(&mut self, streamer: Id) -> bool {
        let Some(i) = self.watching.iter().position(|w| w.streamer == streamer) else { return false };
        let channel = self.watching[i].channel;
        let (tries, since) = self.watching[i].retry.unwrap_or((0, Instant::now()));
        if since.elapsed() >= REWATCH_FOR || !self.still_streaming(streamer, channel) {
            return false;
        }
        let w = self.drop_watch(i);
        log::info!("watch: lost {}; asking again in {:?}", w.key, REWATCH_WAITS[tries.min(REWATCH_WAITS.len() - 1)]);
        let blank = w.blank;
        self.backend.send(Command::StreamDelete(w.key));
        let at = Instant::now() + REWATCH_WAITS[tries.min(REWATCH_WAITS.len() - 1)];
        self.golive_ui.rewatch.retain(|r| r.streamer != streamer);
        self.golive_ui.rewatch.push(Rewatch { streamer, channel, at, tries: tries + 1, since, blank });
        if tries == 0 && blank == 0 {
            self.toast(crate::i18n::tr("Lost the stream's connection. Reconnecting…"), false);
        }
        true
    }

    /// Stop watching `streamer`'s stream; the others keep going.
    pub fn stop_watch(&mut self, streamer: Id) {
        self.golive_ui.rewatch.retain(|r| r.streamer != streamer);
        let Some(i) = self.watching.iter().position(|w| w.streamer == streamer) else { return };
        let w = self.drop_watch(i);
        log::info!("watch: stopping {}", w.key);
        self.backend.send(Command::StreamDelete(w.key));
    }

    /// Stop watching every stream.
    pub fn stop_watching(&mut self) {
        let all: Vec<Id> = self.watching.iter().map(|w| w.streamer).collect();
        for s in all {
            self.stop_watch(s);
        }
    }

    /// Leaving or losing the call ends them all.
    pub fn end_streams(&mut self) {
        self.stop_go_live();
        self.stop_watching();
        self.share_picker = None;
        self.golive_ui.game_window = None;
        self.golive_ui.plain_streams.clear();
    }

    // ---- gateway ------------------------------------------------------------------

    /// STREAM_CREATE / STREAM_SERVER_UPDATE / STREAM_UPDATE / STREAM_DELETE.
    pub fn stream_dispatch(&mut self, name: &str, d: &Value) {
        let Some(key) = d["stream_key"].as_str() else { return };
        let mine = self.go_live.as_ref().is_some_and(|g| g.key == key);
        let watched = self.watching.iter().position(|w| w.key == key);
        if !mine && watched.is_none() {
            return;
        }
        match name {
            "STREAM_CREATE" => {
                let id = |k: &str| d[k].as_str().and_then(|s| s.parse::<u64>().ok());
                let Some(server) = id("rtc_server_id") else { return };
                let rtc = (server, id("rtc_channel_id").unwrap_or(server));
                if mine {
                    if let Some(g) = self.go_live.as_mut() {
                        g.setup.rtc = Some(rtc);
                        g.viewers = ids(&d["viewer_ids"]);
                    }
                    // Unpause it (the official app does this right after creating).
                    self.backend.send(Command::StreamSetPaused { key: key.to_string(), paused: false });
                } else if let Some(i) = watched {
                    let w = &mut self.watching[i];
                    w.setup.rtc = Some(rtc);
                    w.viewers = ids(&d["viewer_ids"]);
                }
            }
            "STREAM_SERVER_UPDATE" => {
                // A null endpoint means "wait for the next one".
                let (Some(token), Some(endpoint)) = (d["token"].as_str(), d["endpoint"].as_str()) else { return };
                let server = Some((token.to_string(), endpoint.to_string()));
                if mine {
                    if let Some(g) = self.go_live.as_mut() {
                        g.setup.server = server;
                        g.setup.started = false;
                    }
                } else if let Some(i) = watched {
                    let w = &mut self.watching[i];
                    w.setup.server = server;
                    w.setup.started = false;
                }
            }
            "STREAM_UPDATE" => {
                // Discord's "viewer joined / left" sounds, for streams of up to 25 viewers.
                let mut change = None;
                let mut note = |before: usize, after: usize| {
                    if before != after && before.max(after) <= 25 {
                        change = Some(after > before);
                    }
                };
                if let Some(g) = self.go_live.as_mut().filter(|_| mine) {
                    let before = g.viewers.len();
                    g.viewers = ids(&d["viewer_ids"]);
                    if g.connected {
                        note(before, g.viewers.len());
                    }
                }
                if let Some(i) = watched {
                    let w = &mut self.watching[i];
                    let before = w.viewers.len();
                    w.viewers = ids(&d["viewer_ids"]);
                    if w.connected {
                        note(before, w.viewers.len());
                    }
                }
                if let Some(joined) = change {
                    self.voice_cue(if joined { crate::audio::Cue::StreamUserJoined } else { crate::audio::Cue::StreamUserLeft });
                }
            }
            "STREAM_DELETE" => {
                let why = delete_reason(d["reason"].as_str());
                if mine {
                    if let Some(g) = self.go_live.take() {
                        if let Some(h) = &g.handle {
                            h.stop();
                        }
                    }
                    if let Some(w) = why {
                        self.toast(crate::i18n::trf("Your stream ended: {reason}", &[("reason", &w)]), true);
                    }
                } else if let Some(i) = watched {
                    let ended = self.drop_watch(i);
                    self.plain_stream_ended(ended.streamer);
                    self.toast(why.unwrap_or(crate::i18n::tr("The stream ended.")), false);
                }
                return;
            }
            _ => return,
        }
        self.maybe_connect_streams();
    }

    /// Both halves of a stream's credentials are in: open its connection.
    fn maybe_connect_streams(&mut self) {
        let Some(user) = self.store.me_id() else { return };
        let Some(session_id) = self.voice.as_ref().and_then(|v| v.session_id.clone()) else { return };
        let cfg = |s: &Setup, agreed_plain: bool| -> Option<voice::StreamConfig> {
            let (rtc_server_id, rtc_channel_id) = s.rtc?;
            let (token, endpoint) = s.server.clone()?;
            Some(voice::StreamConfig { user_id: user.0, session_id: session_id.clone(), token, endpoint, rtc_server_id, rtc_channel_id, agreed_plain })
        };
        if let Some(g) = self.go_live.as_mut().filter(|g| !g.setup.started) {
            if let Some(c) = cfg(&g.setup, false) {
                g.setup.started = true;
                g.setup.again_at = None;
                g.follow_window();
                g.gen = next_gen();
                if let Some(h) = g.handle.take() {
                    h.stop();
                }
                log::info!("go live: connecting to {} (stream {})", crate::voice_call::endpoint_name(&c.endpoint), g.gen);
                self.backend.send(Command::GoLiveConnect { gen: g.gen, cfg: c, source: g.source.clone(), quality: g.quality, audio: g.audio });
            }
        }
        for w in self.watching.iter_mut().filter(|w| !w.setup.started) {
            if let Some(c) = cfg(&w.setup, w.plain) {
                w.setup.started = true;
                w.gen = next_gen();
                if let Some(h) = w.handle.take() {
                    h.stop();
                }
                log::info!("watch: connecting (stream {})", w.gen);
                self.backend.send(Command::WatchConnect { gen: w.gen, cfg: c });
            }
        }
    }

    /// The backend started a stream connection: keep its handle.
    pub fn on_stream_handle(&mut self, gen: u64, own: Option<Arc<voice::StreamHandle>>, watch: Option<Arc<voice::WatchHandle>>) {
        match (own, watch) {
            (Some(h), _) => match self.go_live.as_mut().filter(|g| g.gen == gen) {
                Some(g) => g.handle = Some(h),
                None => h.stop(),
            },
            (_, Some(h)) => match self.watching.iter_mut().find(|w| w.gen == gen) {
                Some(w) => {
                    h.set_volume(if w.muted { 0.0 } else { w.volume });
                    w.handle = Some(h);
                }
                None => h.stop(),
            },
            _ => {}
        }
    }

    pub fn on_stream_event(&mut self, gen: u64, e: voice::StreamEvent) {
        let mine = self.go_live.as_ref().is_some_and(|g| g.gen == gen);
        let watched = self.watching.iter().find(|w| w.gen == gen).map(|w| (w.streamer, w.channel, w.plain));
        match e {
            voice::StreamEvent::Connected => {
                if let Some(g) = self.go_live.as_mut().filter(|_| mine) {
                    g.connected = true;
                    g.setup.up_since = Some(Instant::now());
                }
                if let Some(w) = self.watching.iter_mut().find(|w| w.gen == gen) {
                    w.connected = true;
                    w.retry = None;
                    w.connected_at = Some(Instant::now());
                }
            }
            voice::StreamEvent::WaitingForPeer => {
                if let Some(g) = self.go_live.as_mut().filter(|_| mine) {
                    g.waiting = true;
                    log::info!("go live: waiting for another participant to join the stream (stream {gen}); no video is sent until then");
                }
                if self.watching.iter().any(|w| w.gen == gen) {
                    log::info!("watch: waiting for another participant in the stream (stream {gen})");
                }
            }
            voice::StreamEvent::Ready => {
                if let Some(g) = self.go_live.as_mut().filter(|_| mine) {
                    g.waiting = false;
                    log::info!("go live: live (stream {gen})");
                }
                if self.watching.iter().any(|w| w.gen == gen) {
                    log::info!("watch: connected (stream {gen})");
                }
            }
            voice::StreamEvent::Ping(_) => {}
            voice::StreamEvent::Disconnected { reason } => {
                log::info!("stream {gen} ended: {reason:?}");
                let Some(r) = reason else { return };
                // A dropped connection isn't the end of your stream. (One you watch is asked
                // for again below, see `rewatch_later`.)
                let now = Instant::now();
                if let Some(g) = self.go_live.as_mut().filter(|_| mine).and_then(|g| g.setup.reconnects(&r, now).then_some(g)) {
                    (g.connected, g.waiting, g.requested_at) = (false, false, now);
                    return;
                }
                if mine {
                    self.stop_go_live();
                    self.toast(crate::i18n::trf("Your stream stopped: {reason}", &[("reason", &explain_stream(&r))]), true);
                } else if let Some((streamer, channel, plain)) = watched {
                    if not_end_to_end(&r) && !plain {
                        self.stop_watch(streamer);
                        self.golive_ui.plain_question = Some((streamer, channel));
                    } else if !self.rewatch_later(streamer) {
                        self.stop_watch(streamer);
                        self.toast(crate::i18n::trf("Stopped watching: {reason}", &[("reason", &explain_stream(&r))]), true);
                    }
                }
            }
        }
    }

    /// Setup timeouts and new video frames; cheap, every frame.
    pub fn streams_tick(&mut self) {
        self.poll_change_stream();
        self.game_window_found();
        if let Some(g) = &mut self.go_live {
            g.follow_window();
        }
        let now = Instant::now();
        if let Some(setup) = self.go_live.as_mut().map(|g| &mut g.setup) {
            match setup.again_at {
                Some(at) if now >= at => {
                    (setup.again_at, setup.started) = (None, false);
                    self.maybe_connect_streams();
                }
                Some(at) => self.ctx.request_repaint_after(at - now),
                None => {}
            }
        }
        if self.go_live.as_ref().is_some_and(|g| !g.connected && now >= g.requested_at + SETUP_TIMEOUT) {
            self.stop_go_live();
            self.toast(crate::i18n::tr("Discord didn't set up the stream in time. Try again."), true);
        }
        let late: Vec<Id> = self.watching.iter().filter(|w| !w.connected && now >= w.requested_at + SETUP_TIMEOUT).map(|w| w.streamer).collect();
        let late: Vec<Id> = late.into_iter().filter(|s| !self.rewatch_later(*s)).collect();
        if !late.is_empty() {
            for s in late {
                self.stop_watch(s);
            }
            self.toast(crate::i18n::tr("Couldn't connect to the stream. Try again."), true);
        }
        // Connected, but no picture comes: ask for it again.
        let mut blank = Vec::new();
        for w in &mut self.watching {
            let Some(at) = w.connected_at else { continue };
            if w.handle.as_ref().is_some_and(|h| h.latest_frame().is_some()) {
                w.connected_at = None;
                w.blank = 0;
            } else if blank_too_long(now.saturating_duration_since(at), w.blank) {
                log::warn!("watch: no picture from {} in {:?} (try {})", w.key, now.saturating_duration_since(at), w.blank + 1);
                w.connected_at = None;
                w.blank += 1;
                blank.push(w.streamer);
            }
        }
        for streamer in blank {
            self.rewatch_later(streamer);
        }
        // Dropped streams due to be asked for again (`rewatch_later`).
        if let Some(i) = self.golive_ui.rewatch.iter().position(|r| now >= r.at) {
            let r = self.golive_ui.rewatch.remove(i);
            if self.still_streaming(r.streamer, r.channel) && !self.watching.iter().any(|w| w.streamer == r.streamer) {
                log::info!("watch: asking for {}'s stream again (try {})", r.streamer.0, r.tries);
                self.watch_stream(r.streamer);
                if let Some(w) = self.watching.iter_mut().find(|w| w.streamer == r.streamer) {
                    w.retry = Some((r.tries, r.since));
                    w.blank = r.blank;
                }
            }
        }
        if !self.golive_ui.rewatch.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(500));
        }
        // The call went away: so do its streams.
        if self.voice.is_none() && (self.go_live.is_some() || !self.watching.is_empty() || !self.golive_ui.plain_streams.is_empty()) {
            self.end_streams();
        }
        // "Watch Stream" from the channel list joined the call first: now watch.
        if let Some((streamer, channel)) = self.golive_ui.pending_watch {
            match self.voice.as_ref() {
                Some(v) if v.channel == channel && v.connected => {
                    self.golive_ui.pending_watch = None;
                    self.watch_stream(streamer);
                }
                Some(v) if v.channel == channel => self.ctx.request_repaint_after(Duration::from_millis(250)),
                _ => self.golive_ui.pending_watch = None,
            }
        }
        self.send_stream_still();
        if self.go_live.as_ref().and_then(|g| g.handle.as_ref()).is_some_and(|h| h.without_sound()) {
            self.toast(crate::i18n::tr("Your stream has no sound: Discord Obsidian couldn't record what this PC plays. Restarting the PC may help."), true);
        }
        if let Some(why) = self.go_live.as_ref().and_then(|g| g.handle.as_ref()).and_then(|h| h.held_back()) {
            self.toast(match why {
                voice::HeldBack::Service => crate::i18n::tr("Your stream may be choppy: Windows' capture service is off on this PC. Set CaptureService to Manual in Windows' Services app, then restart."),
                voice::HeldBack::Privacy => crate::i18n::tr("Your stream may be choppy: Windows doesn't let apps capture the screen. Allow it in Windows Settings, under Privacy & security."),
            }, true);
        }
        if self.go_live.is_some() || !self.watching.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(500));
            // Every 10 s: what's flowing (for diagnosing quality reports).
            static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
            let due = LAST.lock().map(|mut l| {
                let due = l.is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
                if due {
                    *l = Some(Instant::now());
                }
                due
            });
            if due.unwrap_or(false) {
                let fmt = |s: &voice::StreamStats| {
                    format!("{} {}x{} {:.0}fps {}kbps via {} (dropped {}, keyframe requests {})", s.codec, s.width, s.height, s.fps, s.bitrate_kbps, s.engine, s.dropped, s.keyframe_requests)
                };
                for w in &self.watching {
                    if let Some(h) = &w.handle {
                        log::info!("watch stats ({}): {}", w.streamer, fmt(&h.stats()));
                    }
                }
                if let Some(g) = self.go_live.as_ref().filter(|g| g.handle.is_some()) {
                    let note = if g.waiting { " (waiting for another participant to join; no video is sent until then)" } else { "" };
                    if let Some(h) = &g.handle {
                        let s = h.stats();
                        log::info!("go live stats: {}, keyframes sent {}{note}", fmt(&s), s.keyframes);
                    }
                }
            }
        }
    }

    /// The picture of your stream others see before they watch it, as Discord
    /// sends it, unless Hide stream preview is on.
    fn send_stream_still(&mut self) {
        if self.voice_ui.prefs.hide_stream_preview {
            return;
        }
        let Some(g) = self.go_live.as_mut().filter(|g| g.connected && Instant::now() >= g.still_due) else { return };
        let Some(frame) = g.handle.as_ref().and_then(|h| h.preview()) else { return };
        // (Pictures are only made once asked for: this one may be an old one.)
        if !std::mem::replace(&mut g.still_asked, true) {
            return;
        }
        (g.still_due, g.still_asked) = (Instant::now() + STILL_EVERY, false);
        let path = format!("/streams/{}/preview", g.key);
        if let Some(jpeg) = still_jpeg(&frame) {
            use base64::Engine;
            let picture = format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(jpeg));
            self.api(STILL_TAG, reqwest::Method::POST, path, Some(serde_json::json!({ "thumbnail": picture })));
        }
    }

    /// Fresh pixels for the textures that are on screen.
    fn refresh_frames(&mut self, ctx: &egui::Context) {
        if self.refresh_streams(ctx, |_| true) {
            // (One of them may be laid out already.)
            ctx.request_repaint();
        }
    }

    /// The newest frames into the `wanted` pictures. Says whether one has to
    /// be laid out again.
    fn refresh_streams(&mut self, ctx: &egui::Context, wanted: impl Fn(&LivePicture) -> bool) -> bool {
        let mut more = false;
        for w in self.watching.iter_mut().filter(|w| wanted(&w.frame)) {
            if let Some(f) = w.handle.as_ref().and_then(|h| h.latest_frame()) {
                w.size = (f.width, f.height);
                more |= w.frame.show(ctx, "go-live-watch", &f, false);
            }
        }
        if let Some(g) = self.go_live.as_mut().filter(|g| wanted(&g.preview)) {
            // Your own picture only while the window has focus, as in Discord
            // ("paused to save your resources"): unasked, none is made.
            if !ctx.input(|i| i.focused) {
                g.preview = LivePicture::default();
            } else if let Some(f) = g.handle.as_ref().and_then(|h| h.preview()) {
                more |= g.preview.show(ctx, "go-live-preview", &f, false);
            }
        }
        more
    }

    /// There are new pictures of what plays on screen, and nothing else to do
    /// (see `eframe::new_picture`): they go into the textures the last frame
    /// drew. Where that isn't enough, a whole frame follows.
    pub fn show_live_pictures(&mut self, ctx: &egui::Context) {
        let mut more = self.refresh_streams(ctx, |picture| picture.on_screen(ctx));
        more |= self.refresh_cameras(ctx);
        if let Some(player) = &mut self.video_player {
            more |= player.pump(ctx, &mut self.audio);
        }
        if more {
            ctx.request_repaint();
        }
    }

    // ---- UI ---------------------------------------------------------------------------

    /// Your picture on your own tile while you're live (else None).
    pub fn own_stream_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        self.refresh_frames(ctx);
        self.go_live.as_ref().and_then(|g| g.preview.drawn(ctx))
    }

    /// "1440p 60FPS" for a stream's stats (what Discord's badge says).
    pub fn quality_label(stats: &voice::StreamStats) -> Option<String> {
        if stats.height == 0 {
            return None;
        }
        let p = quality_tier(stats.width, stats.height);
        let fps = quality_fps(stats.fps);
        Some(if fps > 0 { format!("{p}p {fps}FPS") } else { format!("{p}p") })
    }

    /// The focused stream's stats (zeros until it's up).
    pub fn watching_stats(&self) -> voice::StreamStats {
        self.focused_watch().and_then(|w| w.handle.as_ref()).map(|h| h.stats()).unwrap_or_default()
    }

    /// Put a stream you watch on the stage (clicking its tile, as in Discord),
    /// or `None`: Discord's grid view.
    pub fn focus_stream(&mut self, streamer: Option<Id>) {
        self.golive_ui.stream_grid = streamer.is_none();
        if streamer.is_some() {
            self.golive_ui.focused = streamer;
            // The stage holds one picture: the stream takes it from a camera.
            self.camera.focused = None;
            self.golive_ui.own_stage = false;
        }
    }

    /// Your own stream onto the stage, big (clicking its tile, as in Discord),
    /// or back off it. Double-click it there for full screen.
    pub fn focus_own_stream(&mut self) {
        self.golive_ui.own_stage = !self.golive_ui.own_stage && self.go_live.is_some();
        if self.golive_ui.own_stage {
            // The stage holds one picture; a stream you watch plays on in its tile.
            self.camera.focused = None;
            self.golive_ui.stream_grid = true;
        }
    }

    /// The stream on the stage, above a strip of the call's tiles, where the
    /// other streams you watch play in their tiles (see `call_tiles`). In the
    /// grid view there is no stage. Hovering the stream shows Discord's
    /// "Stream Info" (codec, resolution, FPS); double-click for full screen.
    /// Returns what's left for the tiles (`stage_layout`).
    pub fn watching_stage(&mut self, ui: &mut Ui, t: &Theme, area: Rect) -> Stage {
        let ctx = ui.ctx().clone();
        self.refresh_frames(&ctx);
        if self.golive_ui.stream_grid {
            return Stage::Off;
        }
        let Some((focused, size)) = self.focused_watch().map(|w| (w.streamer, w.size)) else { return Stage::Off };
        let (stage, rest) = stage_layout(area, size.0 as f32 / size.1.max(1) as f32, self.golive_ui.strip_hidden, self.golive_ui.tiles);
        let cell = self.paint_stream(ui, t, stage, focused, self.watching.len() > 1);
        if cell.double_clicked {
            self.toggle_watch_fullscreen(focused);
        }
        if cell.mute {
            self.toggle_watch_mute(focused);
        }
        if cell.close {
            self.stop_watch(focused);
        }
        if let Some(at) = cell.menu_at {
            self.toggle_voice_menu(crate::ui::voice_menu::VoiceMenuKind::Stream(focused), Rect::from_min_size(at, vec2(1.0, 1.0)));
        }
        rest
    }

    /// One watched stream in `rect`: its picture (or how far it got), Stream Info
    /// on hover when there's room, whose it is, and with several streams a
    /// close button.
    fn paint_stream(&mut self, ui: &mut Ui, t: &Theme, rect: Rect, streamer: Id, several: bool) -> StreamCell {
        let ctx = ui.ctx().clone();
        let mut out = StreamCell::default();
        let Some(w) = self.watching.iter().find(|w| w.streamer == streamer) else { return out };
        let (connected, size, tex, channel) = (w.connected, w.size, w.frame.drawn(&ctx), w.channel);
        let stats = w.handle.as_ref().map(|h| h.stats()).unwrap_or_default();
        let resp = ui.interact(rect, egui::Id::new(("watch_video", streamer.0)), Sense::click_and_drag());
        let hovered = eframe::pointer_over(ui, rect);
        let p = ui.painter_at(rect.expand(3.0));
        p.rect_filled(rect, 12.0, Color32::BLACK);
        let video = fit(rect, size.0 as f32, size.1 as f32);
        let small = rect.width() < 320.0;
        let drag = if resp.dragged() { resp.drag_delta() } else { egui::Vec2::ZERO };
        let (uv, zoom) = match self.watching.iter_mut().find(|w| w.streamer == streamer) {
            Some(w) if tex.is_some() => (w.zoom.update(ui, video, hovered, drag), w.zoom),
            _ => (Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), Zoom::default()),
        };
        let cursor = if !zoom.zoomed() { CursorIcon::PointingHand } else if resp.dragged() { CursorIcon::Grabbing } else { CursorIcon::Grab };
        let resp = resp.on_hover_cursor(cursor);
        match &tex {
            Some(tex) => {
                // Drawn at its own size when it fits (1:1 pixels are sharpest).
                egui::Image::new((tex.id(), video.size())).uv(uv).rounding(Rounding::same(8.0)).paint_at(ui, video);
                if zoom.zoomed() && hovered && zoom_pill(ui, video, egui::Id::new(("watch_zoom_reset", streamer.0)), zoom.scale) {
                    if let Some(w) = self.watching.iter_mut().find(|w| w.streamer == streamer) {
                        w.zoom.reset();
                    }
                }
            }
            None => {
                let text = if connected { "Waiting for the first frame…" } else { "Connecting to the stream…" };
                let (icon, font) = if small { (20.0, 12.0) } else { (30.0, 14.0) };
                p.text(rect.center() - vec2(0.0, icon * 0.5), Align2::CENTER_CENTER, SCREEN, icon_font(icon), t.text_muted);
                p.text(rect.center() + vec2(0.0, font * 1.6), Align2::CENTER_CENTER, text, FontId::proportional(font), t.text_muted);
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        let bold = |size: f32| FontId::new(size, egui::FontFamily::Name(crate::style::BOLD.into()));
        // Stream Info, top-left, while the pointer is on it.
        if hovered && tex.is_some() && !small && !self.voice_ui.prefs.hide_stream_info {
            let mut rows = vec![
                ("Video Codec:", if stats.codec.is_empty() { "H264".to_string() } else { stats.codec.to_string() }),
                ("Resolution:", if stats.width > 0 { format!("{} x {}", stats.width, stats.height) } else { format!("{} x {}", size.0, size.1) }),
                ("FPS:", if stats.fps > 0.0 { format!("{:.0}", stats.fps) } else { "–".into() }),
            ];
            if stats.bitrate_kbps > 0 {
                rows.push(("Bitrate:", mbps(stats.bitrate_kbps)));
            }
            if !stats.engine.is_empty() {
                rows.push(("Decoder:", stats.engine.to_string()));
            }
            stream_info_card(&p, rect, &rows);
            // Keep the numbers fresh while it's shown.
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        {
            // Whose stream it is, bottom-left.
            let gid = self.store.channels.get(&channel).and_then(|c| c.guild_id);
            let name = self.store.nick_in(gid, Some(channel), streamer).or_else(|| self.store.users.get(&streamer).map(|u| u.display_name().to_string())).unwrap_or_default();
            let g = p.layout_no_wrap(name, bold(if small { 12.5 } else { 14.0 }), Color32::WHITE);
            let label = Rect::from_min_size(pos2(rect.left() + 8.0, rect.bottom() - 8.0 - 26.0), vec2(g.size().x + 38.0, 26.0));
            p.rect_filled(label, 6.0, Color32::from_black_alpha(170));
            p.text(pos2(label.left() + 16.0, label.center().y), Align2::CENTER_CENTER, SCREEN, icon_font(14.0), Color32::WHITE);
            p.galley(pos2(label.left() + 30.0, label.center().y - g.size().y / 2.0), g, Color32::WHITE);
            // Stop watching this one, top-right, while the pointer is on it.
            if several && hovered {
                let b = Rect::from_min_size(pos2(rect.right() - 8.0 - 28.0, rect.top() + 8.0), vec2(28.0, 28.0));
                let r = ui.interact(b, egui::Id::new(("watch_close", streamer.0)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                p.rect_filled(b, 8.0, if r.hovered() { LIVE_RED } else { Color32::from_black_alpha(170) });
                p.text(b.center(), Align2::CENTER_CENTER, crate::style::icon::CLOSE, icon_font(12.0), Color32::WHITE);
                out.close = r.on_hover_text(crate::i18n::tr("Stop Watching")).clicked();
            }
        }
        // Double-click the picture (or the call bar's button): full screen, like Discord.
        // Right-click: the stream's menu.
        let muted = self.watch_is_muted(streamer);
        let controls = if tex.is_some() { stream_controls(ui, video, egui::Id::new(("watch_controls", streamer.0)), muted, None) } else { StreamControls::default() };
        out.double_clicked = resp.double_clicked() || controls.fullscreen;
        out.mute = controls.mute;
        if resp.secondary_clicked() {
            out.menu_at = Some(resp.interact_pointer_pos().unwrap_or(rect.center()));
        }
        out
    }

    /// Discord's Mute Stream: `streamer`'s sound off, or back at its volume.
    /// Mute or unmute `streamer`'s stream; remembered for their next one,
    /// like the volume.
    pub fn toggle_watch_mute(&mut self, streamer: Id) {
        let Some(w) = self.watching.iter_mut().find(|w| w.streamer == streamer) else { return };
        w.muted = !w.muted;
        if let Some(h) = &w.handle {
            h.set_volume(if w.muted { 0.0 } else { w.volume });
        }
        let muted = w.muted;
        let mutes = &mut self.voice_ui.prefs.stream_mutes;
        if muted {
            mutes.insert(streamer.0);
        } else {
            mutes.remove(&streamer.0);
        }
        self.voice_ui.changed();
    }

    pub fn watch_is_muted(&self, streamer: Id) -> bool {
        self.watching.iter().any(|w| w.streamer == streamer && w.muted)
    }

    /// Full screen for `streamer`'s stream (or back); only one stream at a time.
    pub fn toggle_watch_fullscreen(&mut self, streamer: Id) {
        let mut on = false;
        for w in self.watching.iter_mut() {
            w.fullscreen = w.streamer == streamer && !w.fullscreen;
            on |= w.fullscreen;
        }
        if on {
            self.golive_ui.focused = Some(streamer);
        }
        self.set_call_fullscreen(on);
    }

    /// `streamer`'s stream volume (0–2, or past it with VolumeBooster),
    /// applied at once; remembered for that streamer and saved when `save`
    /// (the slider let go).
    pub fn set_watch_volume(&mut self, streamer: Id, v: f32, save: bool) {
        let max = self.volume_max() / 100.0;
        let Some(w) = self.watching.iter_mut().find(|w| w.streamer == streamer) else { return };
        w.volume = v.clamp(0.0, max);
        // Moving the slider unmutes, as in Discord.
        w.muted = false;
        if let Some(h) = &w.handle {
            h.set_volume(w.volume);
        }
        let percent = w.volume * 100.0;
        let unmuted = self.voice_ui.prefs.stream_mutes.remove(&streamer.0);
        let volumes = &mut self.voice_ui.prefs.stream_volumes;
        if (percent - 100.0).abs() < 0.5 {
            volumes.remove(&streamer.0);
        } else {
            volumes.insert(streamer.0, percent);
        }
        if save || unmuted {
            self.voice_ui.changed();
        }
    }

    /// The volume of `streamer`'s stream in percent, while you watch it.
    pub fn watched_stream_volume(&self, streamer: Id) -> Option<f32> {
        self.watching.iter().find(|w| w.streamer == streamer).map(|w| (w.volume * 100.0).clamp(0.0, f32::from(voice::volume_limit())))
    }

    /// Whether `streamer`'s stream is the one shown full screen.
    pub fn watch_is_fullscreen(&self, streamer: Id) -> bool {
        self.watching.iter().any(|w| w.streamer == streamer && w.fullscreen)
    }

    /// Full screen: the picture over everything, Esc (or double-click) to leave.
    pub fn watching_fullscreen_ui(&mut self, ctx: &egui::Context) {
        let Some(w) = self.watching.iter().find(|w| w.fullscreen) else { return };
        let streamer = w.streamer;
        self.refresh_frames(ctx);
        let Some(w) = self.watching.iter().find(|w| w.streamer == streamer) else { return };
        let (tex, size) = (w.frame.drawn(ctx), w.size);
        let mut zoom = w.zoom;
        let screen = ctx.screen_rect();
        // Esc closes an open menu first.
        let menu_open = self.voice_menu_open(crate::ui::voice_menu::VoiceMenuKind::Stream(streamer));
        let mut leave = !menu_open && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut menu_at = None;
        let mut mute = false;
        let muted = w.muted;
        // The controls hide once the pointer rests, as Discord's do.
        let resting = ctx.input(|i| i.pointer.time_since_last_movement());
        if resting < CONTROLS_LINGER {
            ctx.request_repaint_after(Duration::from_secs_f32(CONTROLS_LINGER - resting + 0.05));
        }
        egui::Area::new(egui::Id::new("watch_fullscreen")).order(Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click_and_drag());
            ui.painter().rect_filled(r, 0.0, Color32::BLACK);
            if let Some(tex) = &tex {
                let video = fit(r, size.0 as f32, size.1 as f32);
                let drag = if resp.dragged() { resp.drag_delta() } else { egui::Vec2::ZERO };
                let uv = zoom.update(ui, video, ui.rect_contains_pointer(r), drag);
                egui::Image::new((tex.id(), video.size())).uv(uv).paint_at(ui, video);
                if zoom.zoomed() && resting < CONTROLS_LINGER && zoom_pill(ui, video, egui::Id::new("watch_fullscreen_zoom_reset"), zoom.scale) {
                    zoom.reset();
                }
            }
            if eframe::pointer_over(ui, r) && resting < CONTROLS_LINGER {
                ui.painter().text(pos2(r.right() - 20.0, r.top() + 20.0), Align2::RIGHT_TOP, crate::i18n::tr("Esc to exit full screen"), FontId::proportional(13.0), crate::style::rgba(255, 255, 255, 140));
                let controls = stream_controls(ui, r, egui::Id::new("watch_fullscreen_controls"), muted, Some(true));
                leave |= controls.fullscreen;
                mute = controls.mute;
            }
            leave |= resp.double_clicked();
            if resp.secondary_clicked() {
                menu_at = resp.interact_pointer_pos();
            }
        });
        if let Some(at) = menu_at {
            self.toggle_voice_menu(crate::ui::voice_menu::VoiceMenuKind::Stream(streamer), Rect::from_min_size(at, vec2(1.0, 1.0)));
        }
        if let Some(w) = self.watching.iter_mut().find(|w| w.streamer == streamer) {
            w.zoom = zoom;
        }
        if mute {
            self.toggle_watch_mute(streamer);
        }
        if leave {
            for w in self.watching.iter_mut() {
                w.fullscreen = false;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
    }

    /// Discord's stream popout: while you watch a stream and look at something other than
    /// its call, the stream keeps playing in a small window in a corner of the app. Dragged,
    /// it follows the pointer and, let go, glides to the nearest corner; its inner edges and
    /// corner resize it, keeping the stream's shape. A click goes back to the call, and on
    /// hover it has the stream's controls and Stop Watching. It shows the picture the call
    /// view would, so it costs no more memory.
    pub fn stream_popout_ui(&mut self, ctx: &egui::Context) {
        let Some(w) = self.focused_watch() else { return };
        let (streamer, channel) = (w.streamer, w.channel);
        let on_call = self.showing_call_view() && self.current_channel == Some(channel);
        if on_call || w.fullscreen || self.settings_open {
            self.golive_ui.popout.dragged = None;
            return;
        }
        self.refresh_frames(ctx);
        let Some(w) = self.watching.iter().find(|w| w.streamer == streamer) else { return };
        let Some(tex) = w.frame.drawn(ctx) else { return };
        let (size, muted) = (w.size, w.muted);
        let screen = ctx.screen_rect();
        let mut place = self.golive_ui.popout;
        let aspect = (size.1.max(1) as f32 / size.0.max(1) as f32).clamp(0.25, 2.5);
        let (width, height) = place.size(screen, aspect);
        let docked = place.docked(screen, vec2(width, height));
        let id = egui::Id::new("stream_popout");
        // Glides to its corner once let go; follows the pointer exactly while dragged.
        let glide = if place.dragged.is_some() { 0.0 } else { 0.2 };
        let target = place.dragged.unwrap_or(docked);
        let at = pos2(
            ctx.animate_value_with_time(id.with("x"), target.x, glide),
            ctx.animate_value_with_time(id.with("y"), target.y, glide),
        );
        let mut back = false;
        let mut stop = false;
        let mut mute = false;
        let mut full = false;
        let mut menu_at = None;
        egui::Area::new(id)
            .order(Order::Foreground)
            .fixed_pos(at)
            .constrain(false)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
                let p = ui.painter();
                p.rect_filled(rect.expand(1.0), 9.0, Color32::from_black_alpha(120));
                p.rect_filled(rect, 8.0, Color32::BLACK);
                let video = fit(rect, size.0 as f32, size.1 as f32);
                egui::Image::new((tex.id(), video.size())).rounding(8.0).paint_at(ui, video);
                if resp.drag_started() {
                    place.dragged = Some(rect.min);
                }
                if resp.dragged() {
                    if let Some(d) = place.dragged.as_mut() {
                        *d += resp.drag_delta();
                    }
                }
                if resp.drag_stopped() {
                    if let Some(d) = place.dragged.take() {
                        let center = d + vec2(width, height) / 2.0;
                        place.right = center.x > screen.center().x;
                        place.bottom = center.y > screen.center().y;
                    }
                }
                // The edges and the corner facing the middle of the window resize it; the
                // corner it's docked in stays put.
                let (sx, sy) = (if place.right { -1.0 } else { 1.0 }, if place.bottom { -1.0 } else { 1.0 });
                let inner_x = if place.right { rect.left() } else { rect.right() };
                let inner_y = if place.bottom { rect.top() } else { rect.bottom() };
                let grip = 8.0;
                let handles = [
                    (Rect::from_center_size(pos2(inner_x, inner_y), vec2(2.0 * grip, 2.0 * grip)), sx, sy, if sx * sy > 0.0 { CursorIcon::ResizeNwSe } else { CursorIcon::ResizeNeSw }),
                    (Rect::from_x_y_ranges(inner_x - grip / 2.0..=inner_x + grip / 2.0, rect.y_range()), sx, 0.0, CursorIcon::ResizeHorizontal),
                    (Rect::from_x_y_ranges(rect.x_range(), inner_y - grip / 2.0..=inner_y + grip / 2.0), 0.0, sy, CursorIcon::ResizeVertical),
                ];
                for (index, (handle, hx, hy, cursor)) in handles.into_iter().enumerate() {
                    let r = ui.interact(handle, id.with(("resize", index)), Sense::drag()).on_hover_cursor(cursor);
                    if r.dragged() {
                        let delta = r.drag_delta();
                        let (by_x, by_y) = (hx * delta.x, hy * delta.y / aspect);
                        place.width = width + if by_x.abs() >= by_y.abs() { by_x } else { by_y };
                    }
                }
                if ui.rect_contains_pointer(rect) && place.dragged.is_none() {
                    let gid = self.store.channels.get(&channel).and_then(|c| c.guild_id);
                    let name = self.store.nick_in(gid, Some(channel), streamer).or_else(|| self.store.users.get(&streamer).map(|u| u.display_name().to_string())).unwrap_or_default();
                    let bold = FontId::new(13.0, egui::FontFamily::Name(crate::style::BOLD.into()));
                    let top = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 40.0));
                    ui.painter().rect_filled(top, egui::Rounding { nw: 8.0, ne: 8.0, sw: 0.0, se: 0.0 }, Color32::from_black_alpha(140));
                    let live = paint_live(ui.painter(), pos2(rect.left() + 10.0, top.center().y), 11.0);
                    ui.painter().text(pos2(rect.left() + 18.0 + live, top.center().y), Align2::LEFT_CENTER, name, bold, Color32::WHITE);
                    let x = Rect::from_center_size(pos2(rect.right() - 20.0, top.center().y), vec2(28.0, 28.0));
                    let xr = ui.interact(x, egui::Id::new("stream_popout_close"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    ui.painter().rect_filled(x, 6.0, if xr.hovered() { LIVE_RED } else { Color32::from_black_alpha(120) });
                    ui.painter().text(x.center(), Align2::CENTER_CENTER, crate::style::icon::CLOSE, icon_font(11.0), Color32::WHITE);
                    stop = xr.on_hover_text(crate::i18n::tr("Stop Watching")).clicked();
                    let controls = stream_controls(ui, rect, egui::Id::new("stream_popout_controls"), muted, Some(false));
                    mute = controls.mute;
                    full = controls.fullscreen;
                }
                let resp = if place.dragged.is_some() {
                    resp.on_hover_cursor(CursorIcon::Grabbing)
                } else {
                    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(crate::i18n::tr("Return to Call"))
                };
                back = resp.clicked() && !stop && !mute && !full;
                if resp.secondary_clicked() {
                    menu_at = resp.interact_pointer_pos();
                }
            });
        self.golive_ui.popout = place;
        if stop {
            self.stop_watch(streamer);
        } else if full {
            self.toggle_watch_fullscreen(streamer);
        } else if mute {
            self.toggle_watch_mute(streamer);
        } else if back {
            self.open_call_of(channel);
        }
        if let Some(at) = menu_at {
            self.toggle_voice_menu(crate::ui::voice_menu::VoiceMenuKind::Stream(streamer), Rect::from_min_size(at, vec2(1.0, 1.0)));
        }
    }

    /// Go to `channel`'s call view (its server, then the channel).
    fn open_call_of(&mut self, channel: Id) {
        let guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        if guild.is_some() && self.current_guild != guild {
            self.current_guild = guild;
        }
        self.friends_open = false;
        self.select_channel(Some(channel));
    }

    /// The picture Discord shows for a live stream (refreshed every minute while
    /// something shows it): `GET /streams/<key>/preview` → `{ "url": … }`.
    pub fn stream_preview(&mut self, key: &str) -> Option<String> {
        let tag = format!("stream_preview:{key}");
        if let Some(r) = self.api_take(&tag) {
            let url = r.ok().and_then(|v| v["url"].as_str().map(String::from));
            let at = self.golive_ui.previews.get(key).map(|(at, _)| *at).unwrap_or_else(Instant::now);
            let keep = url.or_else(|| self.golive_ui.previews.get(key).and_then(|(_, u)| u.clone()));
            self.golive_ui.previews.insert(key.to_string(), (at, keep));
        }
        let stale = self.golive_ui.previews.get(key).is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(60));
        if stale && !self.api_busy(&tag) {
            let old = self.golive_ui.previews.get(key).and_then(|(_, u)| u.clone());
            self.golive_ui.previews.insert(key.to_string(), (Instant::now(), old));
            let version = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
            self.api(&tag, reqwest::Method::GET, format!("/streams/{key}/preview?version={version}"), None);
        }
        self.golive_ui.previews.get(key).and_then(|(_, u)| u.clone())
    }

    /// What `user` is doing, for stream cards and the stream header:
    /// (verb, name, picture, started at ms).
    pub fn stream_activity(&self, user: Id) -> Option<(&'static str, String, Option<String>, Option<u64>)> {
        let a = self.store.activities_of(user).iter().find(|a| a.kind != 4)?;
        let verb = match a.kind {
            1 => crate::i18n::tr("Streaming"),
            2 => crate::i18n::tr("Listening to"),
            3 => crate::i18n::tr("Watching"),
            5 => crate::i18n::tr("Competing in"),
            _ => crate::i18n::tr("Playing"),
        };
        let icon = a.large_image_url().or_else(|| a.application_id.and_then(|id| self.apps.get(&id)).and_then(|app| app.icon_url()));
        if let (None, Some(app)) = (&icon, a.application_id) {
            if !self.apps.contains_key(&app) {
                self.apps_wanted.borrow_mut().insert(app);
            }
        }
        Some((verb, a.name.clone(), icon, a.timestamps.as_ref().and_then(|t| t.start)))
    }

    /// "Watch Stream" from the channel list: joins the call first if needed.
    pub fn watch_from_list(&mut self, streamer: Id, channel: Id) {
        if self.voice.as_ref().is_some_and(|v| v.channel == channel && v.connected) {
            self.watch_stream(streamer);
        } else {
            if self.voice.as_ref().is_none_or(|v| v.channel != channel) {
                self.join_voice(channel);
            }
            self.golive_ui.pending_watch = Some((streamer, channel));
        }
        self.open_call_view_for(channel);
    }

    fn open_call_view_for(&mut self, channel: Id) {
        if self.call_popout.is_some() && self.voice.as_ref().is_some_and(|v| v.channel == channel) {
            return;
        }
        if self.call_popout.is_some() && self.voice.as_ref().is_some_and(|v| v.channel == channel) {
            return;
        }
        let guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        self.current_guild = guild;
        self.select_channel(Some(channel));
    }

    /// The channel list's "Streaming Now" card for a hovered streamer: the
    /// stream's picture, what they're doing, and Watch Stream. Stays while the
    /// pointer is on the row, the card or the way between them, and for a moment
    /// after it leaves them, so the pointer can reach the card.
    pub fn stream_card_ui(&mut self, ctx: &egui::Context) {
        let Some(mut card) = self.golive_ui.card else { return };
        let StreamCard { streamer, channel, at, .. } = card;
        let now = ctx.input(|i| i.time);
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        // Checked before closing: a pointer resting on the card makes no new frames, so the
        // next one may come long after the last.
        if card.shown.is_some_and(|shown| card.holds(shown, pointer)) {
            card.seen = now;
        }
        if now - card.seen > CARD_GRACE {
            self.golive_ui.card = None;
            return;
        }
        let t = self.theme.clone();
        let guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        let key = stream_key(guild, channel, streamer);
        let preview = self.stream_preview(&key);
        let watching = self.watching.iter().any(|w| w.streamer == streamer);
        let user = self.store.users.get(&streamer).cloned();
        let name = user.as_ref().map(|u| self.store.name_in(guild, Some(channel), u)).unwrap_or_default();
        let status = self.store.dot_status(streamer).to_string();
        // What they're doing, as the activity card shows it: the picture, the name, the
        // details and state, and the time since it began.
        let doing = self.store.activities_of(streamer).iter().find(|a| a.kind != 4).cloned();
        let icon = doing.as_ref().and_then(|a| a.large_image_url().or_else(|| a.application_id.and_then(|id| self.apps.get(&id)).and_then(|app| app.icon_url())));
        if let Some(app) = doing.as_ref().and_then(|a| a.application_id).filter(|id| icon.is_none() && !self.apps.contains_key(id)) {
            self.apps_wanted.borrow_mut().insert(app);
        }
        let mut watch = false;
        let bold = |size: f32| FontId::new(size, egui::FontFamily::Name(crate::style::BOLD.into()));
        let area = egui::Area::new(egui::Id::new("stream_card")).order(Order::Foreground).fixed_pos(at).constrain(true).show(ctx, |ui| {
            Frame::none()
                .fill(t.bg_floating)
                .rounding(12.0)
                .stroke(Stroke::new(1.0_f32, t.border_subtle))
                .shadow(egui::epaint::Shadow { offset: vec2(0.0, 8.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(140) })
                .inner_margin(Margin::same(12.0))
                .show(ui, |ui| {
                    ui.set_width(256.0);
                    // Discord's header: who is streaming.
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let (av, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                        crate::ui::paint_avatar(ui, av, user.as_ref().map(|u| u.avatar_or_default(64)), &name);
                        crate::ui::paint_status_dot(ui, av.right_bottom() - vec2(5.0, 5.0), 5.0, &status, t.bg_floating);
                        ui.add(egui::Label::new(RichText::new(&name).font(bold(15.0)).color(t.header_primary)).truncate());
                    });
                    ui.add_space(10.0);
                    let rule = ui.available_rect_before_wrap();
                    ui.painter().hline(rule.left() - 12.0..=rule.right() + 12.0, rule.top(), Stroke::new(1.0_f32, t.border_subtle));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(crate::i18n::tr("Streaming Now")).size(13.0).color(t.text_muted));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(40.0, 18.0), Sense::hover());
                            paint_live(ui.painter(), r.left_center(), 11.0);
                        });
                    });
                    ui.add_space(8.0);
                    // The picture watches the stream too, like Discord's (#71). Before
                    // Discord has a still of it: "Stream just started. Get in here!".
                    let (pic, pic_resp) = ui.allocate_exact_size(vec2(256.0, 144.0), if watching { Sense::hover() } else { Sense::click() });
                    watch |= pic_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                    match &preview {
                        Some(u) => {
                            ui.painter().rect_filled(pic, 8.0, Color32::BLACK);
                            egui::Image::new(u.as_str()).rounding(Rounding::same(8.0)).paint_at(ui, pic);
                        }
                        None => {
                            ui.painter().rect_filled(pic, 8.0, overlay(0.08));
                            let text = ui.painter().layout(crate::i18n::tr("Stream just started. Get in here!").to_string(), FontId::proportional(14.0), t.text_normal, pic.width() - 32.0);
                            ui.painter().galley(pic.center() - text.size() / 2.0, text, t.text_normal);
                        }
                    }
                    if let Some(a) = &doing {
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (r, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                            match &icon {
                                Some(u) => egui::Image::new(u.as_str()).rounding(Rounding::same(8.0)).paint_at(ui, r),
                                None => {
                                    ui.painter().rect_filled(r, 8.0, overlay(0.16));
                                    ui.painter().text(r.center(), Align2::CENTER_CENTER, crate::style::icon::GAME_CONTROLLER, icon_font(18.0), t.interactive_normal);
                                }
                            }
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.add(egui::Label::new(RichText::new(&a.name).font(bold(14.0)).color(t.header_primary)).truncate());
                                for line in [&a.details, &a.state].into_iter().flatten() {
                                    ui.add(egui::Label::new(RichText::new(line).size(12.5).color(t.text_muted)).truncate());
                                }
                                if let Some(start) = a.timestamps.as_ref().and_then(|ts| ts.start).or(a.created_at) {
                                    let now = crate::app::now_ms();
                                    let end = a.timestamps.as_ref().and_then(|ts| ts.end);
                                    let green = crate::ui::sidebar::text_positive(&t);
                                    let glyph = match a.kind {
                                        2 => crate::style::icon::MUSIC,
                                        3 => crate::style::icon::TV,
                                        _ => crate::style::icon::GAME_CONTROLLER,
                                    };
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.label(RichText::new(glyph).font(icon_font(12.0)).color(green));
                                        ui.label(RichText::new(crate::ui::profile::elapsed(end.map_or(now, |e| e.min(now)).saturating_sub(start))).size(12.0).color(green));
                                    });
                                    ui.ctx().request_repaint_after(Duration::from_millis(1000 - now % 1000));
                                }
                            });
                        });
                    }
                    ui.add_space(12.0);
                    // Discord's green Watch Stream; greyed while you watch it.
                    let label = crate::i18n::tr(if watching { "Watching Stream" } else { "Watch Stream" });
                    let (b, resp) = ui.allocate_exact_size(vec2(256.0, 36.0), if watching { Sense::hover() } else { Sense::click() });
                    let fill = match (watching, resp.hovered()) {
                        (true, _) => overlay(0.12),
                        (false, true) => Color32::from_rgb(0x1a, 0x65, 0x35),
                        (false, false) => Color32::from_rgb(0x24, 0x80, 0x46),
                    };
                    ui.painter().rect_filled(b, 8.0, fill);
                    let fg = if watching { t.text_muted } else { Color32::WHITE };
                    let text = ui.painter().layout_no_wrap(label.to_string(), bold(14.0), fg);
                    let x = b.center().x - (text.size().x + 24.0) / 2.0;
                    ui.painter().text(pos2(x + 9.0, b.center().y), Align2::CENTER_CENTER, SCREEN, icon_font(17.0), fg);
                    ui.painter().galley(pos2(x + 24.0, b.center().y - text.size().y / 2.0), text, fg);
                    watch |= resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                });
        });
        let shown = area.response.rect;
        card.shown = Some(shown);
        if area.response.hovered() || card.holds(shown, pointer) {
            card.seen = now;
        } else {
            // Nothing else may repaint once the pointer stops: close on time.
            ctx.request_repaint_after(Duration::from_secs_f64((card.seen + CARD_GRACE - now).max(0.0) + 0.01));
        }
        self.golive_ui.card = Some(card);
        if watch {
            self.golive_ui.card = None;
            self.watch_from_list(streamer, channel);
        }
    }
}

/// The "p" number Discord's badge shows for a picture: the standard tier (360, 480, 720,
/// 1080, 1440, 2160) its height is within 5 % of, so a 1920x1072 cropped window or a
/// decoder's 1088-row surface still reads as "1080p"; other heights show as they are.
/// Judged by height only: an ultrawide 2560x1080 share is "1080p", as Discord has it.
pub fn quality_tier(_width: u32, height: u32) -> u32 {
    [360u32, 480, 720, 1080, 1440, 2160].into_iter().find(|tier| height.abs_diff(*tier) * 20 <= *tier).unwrap_or(height)
}

/// Frame rates read as the standard rates when they're within a frame or two of them:
/// a 60 fps stream decoded at 58-59 fps is "60FPS", like Discord shows it.
pub fn quality_fps(fps: f32) -> u32 {
    let rounded = fps.round() as u32;
    [15u32, 24, 30, 60, 120, 144, 240, 360].into_iter().find(|rate| rounded.abs_diff(*rate) <= 2).unwrap_or(rounded)
}

fn ids(v: &Value) -> Vec<Id> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().and_then(|s| s.parse().ok()).map(Id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_without_a_picture_is_asked_for_a_few_times() {
        let seconds = Duration::from_secs;
        assert!(!blank_too_long(seconds(7), 0));
        assert!(blank_too_long(seconds(8), 0));
        assert!(!blank_too_long(seconds(15), 1) && blank_too_long(seconds(16), 1));
        assert!(blank_too_long(seconds(24), 2));
        assert!(!blank_too_long(seconds(3600), 3), "then it's left waiting");
    }

    #[test]
    fn a_dropped_stream_connection_is_opened_again() {
        let start = Instant::now();
        let mut setup = Setup { up_since: Some(start), ..Default::default() };
        let mut now = start + Duration::from_secs(5);
        for wait in STREAM_BACKOFF {
            assert!(setup.reconnects("Discord stream connection lost", now));
            assert_eq!(setup.again_at, Some(now + wait));
            now += wait;
        }
        // Never up in between: the stream ends.
        assert!(!setup.reconnects("Discord stream connection lost", now));
        // Up for a while: the count starts over.
        setup.up_since = Some(now);
        assert!(setup.reconnects("Discord stream heartbeat was not acknowledged", now + STREAM_STABLE));
        // The network is still away, or the way for the video went first.
        for reason in ["Stream connection failed", "Stream resume failed", "Could not connect stream UDP socket", "Voice UDP keepalive failed", "Stream RTCP send failed", "Stream retransmission failed"] {
            assert!(Setup::default().reconnects(reason, now), "{reason}");
        }
        // What is shared ended, or Discord refused the stream: no use trying again.
        for reason in ["Discord voice requires DAVE end-to-end encryption (4017)", "Discord voice: unknown encryption mode (4016)", "Discord did not negotiate encrypted stream media", "Stream DAVE external sender validation failed", "Required stream transport encryption is unavailable", "The selected screen or window stopped sharing", "Discord requested a stream encryption downgrade", "Unsupported stream DAVE version"] {
            assert!(!Setup::default().reconnects(reason, now), "{reason}");
        }
    }

    #[test]
    fn quality_badges_read_like_discords() {
        assert_eq!(quality_tier(2560, 1440), 1440);
        assert_eq!(quality_tier(2560, 1417), 1440, "a cropped 1440p window");
        assert_eq!(quality_tier(1920, 1088), 1080, "a decoder's padded surface");
        assert_eq!(quality_tier(2560, 1080), 1080, "ultrawide is judged by height");
        assert_eq!(quality_tier(1280, 720), 720);
        assert_eq!(quality_tier(1000, 900), 900, "odd sizes show their own height");
        assert_eq!(quality_fps(59.4), 60);
        assert_eq!(quality_fps(29.6), 30);
        assert_eq!(quality_fps(45.0), 45);
        let stats = voice::StreamStats { codec: "H264", width: 2560, height: 1440, fps: 58.7, ..Default::default() };
        assert_eq!(RustCord::quality_label(&stats).as_deref(), Some("1440p 60FPS"));
        assert!(RustCord::quality_label(&voice::StreamStats::default()).is_none());
    }
}

#[cfg(test)]
mod popout_tests {
    use super::*;

    #[test]
    fn the_popout_docks_in_corners_and_keeps_its_size_within_the_window() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 900.0));
        let mut place = PopoutPlace::default();
        let (w, h) = place.size(screen, 9.0 / 16.0);
        assert_eq!((w, h), (320.0, 180.0));
        assert_eq!(place.docked(screen, vec2(w, h)), pos2(1600.0 - 16.0 - 320.0, 900.0 - 16.0 - 180.0));
        place.right = false;
        place.bottom = false;
        assert_eq!(place.docked(screen, vec2(w, h)), pos2(16.0, 16.0));
        // Too small or too large a width is held within bounds.
        place.width = 10.0;
        assert_eq!(place.size(screen, 9.0 / 16.0).0, POPOUT_MIN_WIDTH);
        place.width = 5000.0;
        let (w, h) = place.size(screen, 9.0 / 16.0);
        assert!(w <= (1600.0 - 32.0) * 0.75 && h <= (900.0 - 32.0) * 0.75 + 0.01, "{w}x{h}");
    }
}
