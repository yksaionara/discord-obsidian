//! The call view: what the main area shows for a voice channel. In the call,
//! a grid of participant tiles (avatar on the person's profile colour or
//! banner, a green ring while they talk) over a control bar; otherwise who's
//! there and a Join button. Discord's layout, with calmer colours, rounder
//! tiles and no Activities.

use super::{paint_avatar, paint_cover, paint_text_emoji, speaking_ring, HEADER};
use crate::app::RustCord;
use crate::golive::Stage;
use crate::style::{bold_font, icon, icon_font, overlay, rgb, rgba, Theme};
use crate::voice_call::{HANG_UP, VOICE_GREEN};
use discord::model::{permissions, Id, User};
use std::rc::Rc;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Order, Rect, Rounding, Sense, Stroke, Ui, Vec2};

const MIC_OFF: &str = "\u{F781}";
const SPEAKER_OFF: &str = "\u{E74F}";
const ADD_PERSON: &str = "\u{E8FA}";
const CHEVRON_UP: &str = "\u{E70E}";
/// Tiles never get wider than this (one person shouldn't fill a 4K screen).
const MAX_TILE_W: f32 = 880.0;
/// Below this the grid scrolls instead of shrinking further (well over a
/// hundred people in a small window).
const MIN_TILE_W: f32 = 72.0;
const TILE_GAP: f32 = 12.0;
/// Lower tiles than this have a smaller name pill.
const SMALL_TILE_H: f32 = 110.0;
/// Under this height the button on a stream shows at the pointer only.
const WATCH_TILE_H: f32 = 84.0;
/// Under this height a tile has no name pill; the name shows at the pointer.
const TINY_TILE_H: f32 = 56.0;
/// What a call's "Ignore" does.
const IGNORE_HINT: &str = "Stops the ringing here. The caller isn't told.";
/// The text chat beside a call is at least this wide.
const CHAT_MIN_W: f32 = 300.0;
/// Tile colours for people without a profile colour: deep, calm tones that
/// keep white text readable (picked by user ID, so they stay put).
const TILE_COLORS: [u32; 8] = [0x3d4f9f, 0x2e7470, 0x6d3f86, 0x8a5130, 0x2f6497, 0x5d6e2e, 0x96405f, 0x4b5470];

/// Who a tile shows. A live person's own tile and their stream's share it.
struct Person {
    user: Option<User>,
    name: String,
    color: Color32,
    banner: Option<String>,
}

/// One person in the call (or their stream), as a tile shows them.
struct Tile {
    id: Id,
    person: Rc<Person>,
    muted: bool,
    deafened: bool,
    /// Muted / deafened by a moderator.
    server: bool,
    speaking: bool,
    /// Their stream's tile, not their own: a LIVE badge, and "Watch Stream" on others'.
    screen: bool,
    /// Discord's preview thumbnail URL for a live stream.
    stream_preview: Option<String>,
    /// The tile's live picture: a camera, or a stream.
    preview: Option<egui::TextureHandle>,
    /// This is you.
    me: bool,
    /// What it shows is on the stage, big.
    staged: bool,
    /// Being rung (DM calls): Discord's dimmed tile with a pulsing outline.
    ringing: bool,
    /// Your own stream while the window isn't focused: Discord's paused preview.
    paused: bool,
    /// Your own stream's quality ("1080P 60FPS"), beside its LIVE.
    badge: Option<String>,
    /// USRBG banner behind the person's tile, when the plugin supplies one.
    background: Option<String>,
}

/// What every tile drawn this frame shares.
struct TileCtx<'a> {
    channel: Id,
    /// The streams you watch in this call, and their pictures.
    watched: &'a [(Id, Option<egui::TextureHandle>)],
    on_stage: Option<Id>,
    /// Streams you've muted.
    muted: &'a [Id],
    /// Unwatched streams offer "Watch Alongside".
    multi: bool,
}

/// What the pointer did to the tiles this frame.
#[derive(Default)]
struct TileHits {
    clicked: Option<(usize, egui::Pos2)>,
    /// Right-clicked: (whose, their stream's tile, yours, where).
    menu: Option<(Id, bool, bool, egui::Pos2)>,
    fullscreen: Option<Id>,
    mute: Option<Id>,
    /// "Watch Alongside": this stream too, beside what you watch.
    beside: Option<Id>,
}

/// A person's tile, followed by their stream's own while they're live, as in Discord.
fn tiles_of(person: Tile, live: bool) -> impl Iterator<Item = Tile> {
    let stream = live.then(|| Tile {
        id: person.id,
        person: Rc::clone(&person.person),
        muted: false,
        deafened: false,
        server: false,
        speaking: false,
        screen: true,
        stream_preview: None,
        preview: None,
        me: person.me,
        staged: false,
        ringing: person.ringing,
        paused: false,
        badge: None,
            background: None,
    });
    std::iter::once(person).chain(stream)
}

/// What clicking a tile does.
#[derive(Debug, PartialEq)]
enum TileClick {
    /// A stream you watch goes onto the stage.
    Stage,
    Watch,
    /// Your own stream: onto the stage, or back off it.
    OwnStream,
    Camera,
    Profile,
}

fn tile_click(screen: bool, watched: bool, me: bool, picture: bool) -> TileClick {
    match screen {
        true if watched => TileClick::Stage,
        true if !me => TileClick::Watch,
        true => TileClick::OwnStream,
        false if picture => TileClick::Camera,
        false => TileClick::Profile,
    }
}

/// "12:34" or "1:02:03".
pub(super) fn elapsed(d: std::time::Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Columns and tile size that make `n` 16:9 tiles as big as possible in `area`.
fn tile_grid(n: usize, area: Vec2, gap: f32) -> (usize, Vec2) {
    let mut best = (1, Vec2::ZERO);
    for cols in 1..=n.max(1) {
        let rows = n.max(1).div_ceil(cols);
        let w = (area.x - gap * (cols - 1) as f32) / cols as f32;
        let h = (area.y - gap * (rows - 1) as f32) / rows as f32;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let size = if w / h > 16.0 / 9.0 { vec2(h * 16.0 / 9.0, h) } else { vec2(w, w * 9.0 / 16.0) };
        if size.x > best.1.x {
            best = (cols, size);
        }
    }
    let scale = (MAX_TILE_W / best.1.x.max(1.0)).min(1.0);
    (best.0, best.1 * scale)
}

/// Where tile `i` of `n` goes in rows of `cols` from `top` down, each row
/// (the last, shorter one too) centred on `center`.
fn row_tile(i: usize, n: usize, cols: usize, size: Vec2, gap: f32, center: f32, top: f32) -> Rect {
    let (row, col) = (i / cols, i % cols);
    let in_row = (n - row * cols).min(cols) as f32;
    let row_w = in_row * size.x + (in_row - 1.0) * gap;
    Rect::from_min_size(pos2(center - row_w / 2.0 + col as f32 * (size.x + gap), top + row as f32 * (size.y + gap)), size)
}

/// A rounded rectangle with a vertical gradient: a fan mesh over the rounded
/// outline (the tile's 1px edge stroke smooths the mesh's unfeathered rim).
pub(super) fn gradient_rrect(p: &egui::Painter, rect: Rect, r: f32, top: Color32, bottom: Color32) {
    let r = r.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let at = |y: f32| top.lerp_to_gamma(bottom, ((y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0));
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.center(), at(rect.center().y));
    // Corners clockwise from bottom-right (screen y points down).
    let corners = [
        (pos2(rect.right() - r, rect.bottom() - r), 0.0_f32),
        (pos2(rect.left() + r, rect.bottom() - r), 90.0),
        (pos2(rect.left() + r, rect.top() + r), 180.0),
        (pos2(rect.right() - r, rect.top() + r), 270.0),
    ];
    const STEPS: usize = 8;
    for (c, start) in corners {
        for i in 0..=STEPS {
            let a = (start + 90.0 * i as f32 / STEPS as f32).to_radians();
            let pt = pos2(c.x + r * a.cos(), c.y + r * a.sin());
            mesh.colored_vertex(pt, at(pt.y));
        }
    }
    let n = mesh.vertices.len() as u32;
    for i in 1..n - 1 {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, n - 1, 1);
    p.add(egui::Shape::mesh(mesh));
}

/// A rounded button face: fill, hover state and an icon. Returns the response.
fn round_button(ui: &mut Ui, rect: Rect, id: egui::Id, fill: Color32, hover: Color32, glyph: &str, size: f32, color: Color32, tip: &str) -> egui::Response {
    let tip = crate::i18n::tr(tip);
    let resp = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    ui.painter().rect_filled(rect, 12.0, if resp.hovered() { hover } else { fill });
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, icon_font(size), color);
    resp.on_hover_text(tip)
}

impl RustCord {

    /// A server voice channel is selected: the main area shows its call view.
    pub fn showing_call_view(&self) -> bool {
        self.current_guild.is_some() && self.current_channel.and_then(|c| self.store.channels.get(&c)).is_some_and(|c| discord::model::channel_kind::is_voice(c.kind))
    }

    /// The main area for a voice channel (see the module docs).
    pub fn call_view_ui(&mut self, ui: &mut Ui, channel: Id) {
        let t = self.theme.clone();
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, t.bg_tertiary);
        let gid = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        let name = self.store.channels.get(&channel).and_then(|c| c.name.clone()).unwrap_or_default();
        let in_call = self.voice.as_ref().is_some_and(|v| v.channel == channel);
        if in_call && self.call_popout.is_some() && ui.ctx().viewport_id() == egui::ViewportId::ROOT {
            self.call_placeholder(ui, full);
            return;
        }
        let can_invite = gid.is_some_and(|g| self.store.has_perm(g, permissions::CREATE_INSTANT_INVITE));
        let mut invite = false;

        // Header: channel, call timer (or the stream you watch: who, what
        // they're doing, viewers, quality), voice chat, invite.
        let header = Rect::from_min_size(full.min, vec2(full.width(), HEADER));
        let cy = header.center().y;
        let p = ui.painter_at(header);
        let stage = self.is_stage(channel);
        p.text(pos2(header.left() + 24.0, cy), Align2::CENTER_CENTER, if stage { icon::STAGE } else { icon::SPEAK }, icon_font(18.0), t.interactive_normal);
        let title = paint_text_emoji(ui, &p, pos2(header.left() + 42.0, cy), &name, bold_font(16.0), t.header_primary);
        let watching = self.focused_watch().filter(|w| w.channel == channel).map(|w| (w.streamer, w.viewers.clone()));
        let mut right = header.right() - 12.0;
        let mut header_button = |ui: &mut Ui, id: &str, glyph: &str, on: bool, tip: &str| -> bool {
            let b = Rect::from_center_size(pos2(right - 17.0, cy), vec2(34.0, 34.0));
            right -= 40.0;
            let r = ui.interact(b, egui::Id::new(id), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            if r.hovered() || on {
                ui.painter().rect_filled(b, 8.0, t.bg_hover);
            }
            ui.painter().text(b.center(), Align2::CENTER_CENTER, glyph, icon_font(18.0), if r.hovered() || on { t.header_primary } else { t.interactive_normal });
            r.on_hover_text(crate::i18n::tr(tip)).clicked()
        };
        if can_invite {
            invite |= header_button(ui, "call_header_invite", ADD_PERSON, false, "Invite to Voice");
        }
        let chat_on = self.golive_ui.chat_open;
        if header_button(ui, "call_header_chat", crate::style::icon::MESSAGE, chat_on, if chat_on { "Hide Chat" } else { "Show Chat" }) {
            self.golive_ui.chat_open = !chat_on;
        }
        // (A server's call only: the window closes with any other.)
        if in_call && gid.is_some() && ui.ctx().viewport_id() == egui::ViewportId::ROOT && header_button(ui, "call_header_popout", icon::WINDOW_LAUNCH, false, "Pop Out") {
            self.open_call_popout(channel);
        }
        if let Some((streamer, viewers)) = &watching {
            self.paint_watching_header(ui, &p, &t, channel, gid, *streamer, viewers, title.right(), right, cy, true);
        } else if in_call {
            let (text, color) = match self.voice.as_ref().and_then(|v| v.connected_at) {
                Some(at) => (elapsed(at.elapsed()), VOICE_GREEN),
                None => (
                    match self.voice.as_ref().map(|v| v.phase) {
                        Some("securing") => crate::i18n::tr("Securing…").to_string(),
                        Some("discovering") => crate::i18n::tr("Connecting (network)…").to_string(),
                        _ => crate::i18n::tr("Connecting…").to_string(),
                    },
                    t.text_muted,
                ),
            };
            p.circle_filled(pos2(title.right() + 12.0, cy), 2.0, t.text_muted);
            let timer = p.text(pos2(title.right() + 22.0, cy), Align2::LEFT_CENTER, text, FontId::proportional(13.0), color);
            // A live Stage's topic follows.
            if stage {
                self.stage_header_topic(ui, &t, timer.right(), cy, right - 8.0, channel);
            }
        }
        ui.painter().hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));

        let bar_h: f32 = if in_call { 88.0 } else { 0.0 };
        // The voice channel's text chat, on the right.
        // (As wide as it was last dragged, but never more than half the call.)
        let chat_max = (full.width() / 2.0).max(CHAT_MIN_W);
        let chat_w = if self.golive_ui.chat_open { self.prefs.call_chat_width.clamp(CHAT_MIN_W, chat_max).round() } else { 0.0 };
        let main_right = full.right() - chat_w;
        let body = Rect::from_min_max(pos2(full.left() + 16.0, header.bottom() + 16.0), pos2(main_right - 16.0, full.bottom() - bar_h.max(16.0)));
        if in_call && stage && !self.store.stage_instances.contains_key(&channel) {
            self.stage_waiting(ui, &t, body, channel);
            self.call_controls(ui, &t, Rect::from_min_max(pos2(full.left(), full.bottom() - bar_h), pos2(main_right, full.bottom())), can_invite);
            self.stage_tray(ui, &t, Rect::from_min_max(pos2(full.left(), full.bottom() - bar_h), pos2(main_right, full.bottom())), channel);
        } else if in_call {
            // A Stage: the audience along the bottom, the speakers' tiles above.
            let body = if stage {
                let used = self.stage_audience(ui, &t, body, channel);
                body.with_max_y(body.bottom() - if used > 0.0 { used + 12.0 } else { 0.0 })
            } else {
                body
            };
            invite |= self.stage_and_tiles(ui, &t, body, channel, gid, can_invite && watching.is_none(), watching.is_some());
            self.call_controls(ui, &t, Rect::from_min_max(pos2(full.left(), full.bottom() - bar_h), pos2(main_right, full.bottom())), can_invite);
            if stage {
                self.stage_tray(ui, &t, Rect::from_min_max(pos2(full.left(), full.bottom() - bar_h), pos2(main_right, full.bottom())), channel);
            }
            if chat_w == 0.0 {
                let area = Rect::from_min_max(pos2(full.left() + 16.0, body.top()), pos2(main_right - 16.0, full.bottom() - bar_h - 8.0));
                if self.message_previews_ui(ui, area, channel) {
                    self.golive_ui.chat_open = true;
                }
            }
        } else {
            self.call_lobby(ui, &t, body, channel, &name);
        }
        if chat_w > 0.0 {
            let panel = Rect::from_min_max(pos2(main_right, header.bottom()), full.max);
            ui.painter().vline(panel.left(), panel.y_range(), Stroke::new(1.0_f32, t.border_subtle));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(panel).layout(egui::Layout::top_down(egui::Align::Min)));
            if self.voice_chat_panel(&mut child, channel) {
                self.golive_ui.chat_open = false;
            }
            // Its left edge is dragged for more or less room, as in Discord.
            let grab = ui.style().interaction.resize_grab_radius_side;
            let edge = Rect::from_x_y_ranges(panel.left() - grab..=panel.left() + grab, panel.y_range());
            let grip = ui.interact(edge, egui::Id::new("call_chat_grip"), Sense::drag()).on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
            if let Some(at) = grip.interact_pointer_pos().filter(|_| grip.dragged()) {
                self.prefs.call_chat_width = (full.right() - at.x).clamp(CHAT_MIN_W, chat_max).round();
            }
            if grip.drag_stopped() {
                self.save_prefs();
            }
        }
        if invite {
            self.open_invite(channel, "Voice Channel UI Invite Button");
        }
    }

    /// Streamer name, activity, viewer faces, quality badge and LIVE pill for a watched stream.
    #[allow(clippy::too_many_arguments)]
    fn paint_watching_header(&self, ui: &mut Ui, p: &egui::Painter, t: &Theme, channel: Id, gid: Option<Id>, streamer: Id, viewers: &[Id], left_start: f32, right_start: f32, cy: f32, show_chevron: bool) {
        let mut right = right_start;
        let stats = self.watching_stats();
        // LIVE, then the quality ("1440p 60FPS").
        let pg = p.layout_no_wrap(crate::i18n::tr("LIVE").into(), bold_font(11.0), Color32::WHITE);
        let live = Rect::from_min_max(pos2(right - pg.size().x - 12.0, cy - 10.0), pos2(right - 2.0, cy + 10.0));
        p.rect_filled(live, Rounding { nw: 0.0, sw: 0.0, ne: 6.0, se: 6.0 }, crate::golive::LIVE_RED);
        p.galley(live.center() - pg.size() / 2.0, pg, Color32::WHITE);
        right = live.left();
        if let Some(q) = crate::app::RustCord::quality_label(&stats) {
            let qg = p.layout_no_wrap(format!("{}  {q}", crate::golive::SCREEN), icon_font(12.0), Color32::WHITE);
            let badge = Rect::from_min_max(pos2(right - qg.size().x - 14.0, cy - 10.0), pos2(right, cy + 10.0));
            p.rect_filled(badge, Rounding { nw: 6.0, sw: 6.0, ne: 0.0, se: 0.0 }, Color32::from_black_alpha(170));
            p.galley(pos2(badge.left() + 7.0, cy - qg.size().y / 2.0), qg, Color32::WHITE);
            let tip = if crate::golive::quality_tier(stats.width, stats.height) > 720 || crate::golive::quality_fps(stats.fps) > 30 { "Nitro streaming quality" } else { "Streaming quality" };
            ui.interact(badge, egui::Id::new("call_quality_badge"), Sense::hover()).on_hover_text(crate::i18n::tr(tip));
            right = badge.left();
        }
        // Viewers: up to four faces, then "+N".
        if !viewers.is_empty() {
            right -= 10.0;
            let extra = viewers.len().saturating_sub(4);
            if extra > 0 {
                let g = p.layout_no_wrap(format!("+{extra}"), bold_font(12.0), t.header_primary);
                let r = Rect::from_center_size(pos2(right - 13.0, cy), vec2(26.0, 22.0));
                p.rect_filled(r, 11.0, overlay(0.2));
                p.galley(r.center() - g.size() / 2.0, g, t.header_primary);
                right = r.left() + 6.0;
            }
            let names: Vec<String> = viewers.iter().filter_map(|v| self.store.users.get(v).map(|u| crate::streamer::name(u).into_owned())).collect();
            let first = right;
            for v in viewers.iter().take(4).rev() {
                let user = self.store.users.get(v);
                let av = Rect::from_center_size(pos2(right - 11.0, cy), vec2(22.0, 22.0));
                p.circle_filled(av.center(), 12.5, t.bg_tertiary);
                paint_avatar(ui, av, user.map(|u| u.avatar_or_default(48)), user.map_or("?", |u| u.display_name()));
                right -= 16.0;
            }
            let spectators = Rect::from_min_max(pos2(right, cy - 12.0), pos2(first, cy + 12.0));
            ui.interact(spectators, egui::Id::new("call_spectators"), Sense::hover()).on_hover_text(crate::i18n::trf("Watching: {names}", &[("names", &names.join(", "))]));
        }
        let mut x = left_start;
        if show_chevron {
            p.text(pos2(x + 12.0, cy), Align2::CENTER_CENTER, crate::style::icon::CHEVRON, icon_font(10.0), t.text_muted);
            x += 24.0;
        }
        let left_clip = ui.painter_at(Rect::from_min_max(pos2(x, cy - 16.0), pos2((right - 8.0).max(x), cy + 16.0)));
        let user = self.store.users.get(&streamer).cloned();
        let av = Rect::from_center_size(pos2(x + 11.0, cy), vec2(22.0, 22.0));
        paint_avatar(ui, av, user.as_ref().map(|u| u.avatar_or_default(48)), user.as_ref().map_or("?", |u| u.display_name()));
        x = av.right() + 8.0;
        let nick = self.store.nick_in(gid, Some(channel), streamer);
        let shown = nick.or_else(|| user.as_ref().map(|u| crate::streamer::name(u).into_owned())).unwrap_or_default();
        let handle = user.as_ref().map(|u| format!(" (@{})", crate::streamer::username(u))).unwrap_or_default();
        let r = paint_text_emoji(ui, &left_clip, pos2(x, cy), &format!("{shown}{handle}"), bold_font(14.5), t.header_primary);
        x = r.right();
        if let Some((verb, what, _, _)) = self.stream_activity(streamer) {
            left_clip.text(pos2(x + 6.0, cy), Align2::LEFT_CENTER, format!("{verb} {what}"), FontId::proportional(14.0), t.text_muted);
        }
    }

    /// Everyone in `channel` (you first when you're in it, even before the gateway confirms).
    fn call_tile_data(&self, channel: Id, gid: Option<Id>) -> Vec<Tile> {
        let me = self.store.me_id();
        let in_call = self.voice.as_ref().is_some_and(|v| v.channel == channel);
        let mut ids = self.store.voice.get(&channel).cloned().unwrap_or_default();
        // A Stage's tiles are its speakers (the audience is listed below them).
        if self.is_stage(channel) {
            ids.retain(|u| !self.store.voice_flags_in(channel, *u).suppress);
        }
        if let Some(me) = me {
            if in_call && (!self.is_stage(channel) || ids.contains(&me)) {
                ids.retain(|u| *u != me);
                ids.insert(0, me);
            }
        }
        // A DM call's people being rung have a tile too, as in Discord (and
        // people who are neither there nor rung have none).
        let ringing: Vec<Id> = match gid {
            None => self.calls.get(&channel).map(|c| c.ringing.iter().filter(|u| !ids.contains(u)).copied().collect()).unwrap_or_default(),
            Some(_) => Vec::new(),
        };
        let mut tiles = ids
            .into_iter()
            .map(|id| (id, false))
            .chain(ringing.into_iter().map(|id| (id, true)))
            .flat_map(|(id, ringing)| {
                let user = if Some(id) == me { self.store.me.clone() } else { self.store.users.get(&id).cloned() };
                let nick = self.store.nick_in(gid, Some(channel), id);
                // (Empty until their name arrives: the tile shows a stand-in bar.)
                let name = nick.or_else(|| user.as_ref().map(|u| crate::streamer::name(u).into_owned())).unwrap_or_default();
                let profile = self.profiles.get(&(id, gid)).or_else(|| self.profiles.get(&(id, None))).and_then(|r| r.as_ref().ok());
                let color = profile
                    .and_then(|p| p.theme_colors().map(|(a, _)| a).or_else(|| p.accent_color()))
                    .or_else(|| user.as_ref().and_then(|u| u.accent_color))
                    .map(rgb)
                    .unwrap_or_else(|| rgb(TILE_COLORS[(id.0 >> 22) as usize % TILE_COLORS.len()]));
                // Animated banners stay still here: a call can run for hours.
                let banner = profile.and_then(|p| p.banner_url()).map(|u| u.replace(".gif", ".png"));
                let flags = self.store.voice_flags_in(channel, id);
                let (muted, deafened) = if Some(id) == me { (self.mic_off(), self.self_deaf) } else { (flags.muted, flags.deafened) };
                let me_tile = Some(id) == me;
                let live = !ringing && if me_tile { self.go_live.as_ref().is_some_and(|g| g.channel == channel) } else { flags.streaming || self.watching.iter().any(|w| w.channel == channel && w.streamer == id) };
                let speaking = !ringing && self.is_speaking(id);
                let person = Rc::new(Person { user, name, color, banner });
                let background = self.usrbg_voice_background(id);
                tiles_of(Tile { id, person, muted, deafened, server: flags.server_muted, speaking, screen: false, stream_preview: None, preview: None, me: me_tile, staged: false, ringing, paused: false, badge: None, background }, live)
            })
            .collect::<Vec<_>>();
        // The streams first, then the people, as in Discord.
        tiles.sort_by_key(|t| !t.screen);
        tiles
    }

    /// "Focus This Person" on someone without a camera picture: their tile, big,
    /// on the stage (they keep their small tile in the strip). Click it to
    /// unfocus, right-click for their menu. False once they've left the call.
    pub(crate) fn person_stage(&mut self, ui: &mut Ui, stage: Rect, user: Id) -> bool {
        let Some(channel) = self.voice.as_ref().map(|v| v.channel) else { return false };
        let gid = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        let Some(tile) = self.call_tile_data(channel, gid).into_iter().find(|t| t.id == user && !t.screen && !t.ringing) else { return false };
        let t = self.theme.clone();
        let (resp, _) = paint_tile(ui, &t, stage, &tile, false, false);
        self.call_effects(ui, channel, user, stage, false, false);
        if resp.clicked() {
            self.camera.focused = None;
        }
        if resp.secondary_clicked() {
            let at = resp.interact_pointer_pos().unwrap_or(stage.center());
            self.toggle_voice_menu(super::voice_menu::VoiceMenuKind::User(user, channel), Rect::from_min_size(at, vec2(1.0, 1.0)));
        }
        true
    }

    /// Someone in `channel` has their camera on (Discord's "has video": what
    /// "Focus This Person" needs).
    pub(crate) fn call_has_camera(&self, channel: Id) -> bool {
        let in_call = self.voice.as_ref().is_some_and(|v| v.channel == channel);
        (in_call && self.camera.on.is_some()) || self.store.voice.get(&channel).is_some_and(|users| users.iter().any(|id| self.store.voice_flags_in(channel, *id).video))
    }

    /// The stage (a watched stream, else a focused camera) with the call's
    /// tiles under it, or with nothing on the stage the tiles as a grid.
    /// `watching`: a stream you watch in this call may have the stage. Returns
    /// true if "Invite to Voice" was clicked.
    #[allow(clippy::too_many_arguments)]
    fn stage_and_tiles(&mut self, ui: &mut Ui, t: &Theme, area: Rect, channel: Id, gid: Option<Id>, can_invite: bool, watching: bool) -> bool {
        let mut stage = if watching { self.watching_stage(ui, t, area) } else { Stage::Off };
        if stage == Stage::Off {
            stage = self.camera_stage(ui, area);
        }
        let invite = match stage {
            Stage::Off => self.call_tiles(ui, t, area, channel, gid, can_invite, false),
            Stage::Strip(row) => self.call_tiles(ui, t, row, channel, gid, false, true),
            Stage::Hidden(_) => false,
        };
        self.strip_toggle(ui, stage, area);
        invite
    }

    /// Discord's participants toggle: at the top of the row under a stage while
    /// the pointer is on the call (hides the row), or under a stage whose row
    /// is hidden (shows it again).
    fn strip_toggle(&mut self, ui: &mut Ui, stage: Stage, area: Rect) {
        let (center, hidden) = match stage {
            Stage::Strip(row) => (pos2(row.center().x, row.top() + 18.0), false),
            Stage::Hidden(room) => (room.center(), true),
            Stage::Off => return,
        };
        if !hidden && !ui.rect_contains_pointer(area) {
            return;
        }
        let b = Rect::from_center_size(center, vec2(58.0, 30.0));
        let resp = ui.interact(b, egui::Id::new("call_strip_toggle"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let p = ui.painter();
        p.rect_filled(b, 15.0, Color32::from_black_alpha(if resp.hovered() { 235 } else { 190 }));
        p.text(pos2(b.left() + 19.0, b.center().y), Align2::CENTER_CENTER, if hidden { CHEVRON_UP } else { icon::CHEVRON_DOWN }, icon_font(12.0), Color32::WHITE);
        p.text(pos2(b.right() - 20.0, b.center().y), Align2::CENTER_CENTER, icon::PEOPLE, icon_font(16.0), Color32::WHITE);
        if resp.on_hover_text(crate::i18n::tr(if hidden { "Show Participants" } else { "Hide Participants" })).clicked() {
            self.golive_ui.strip_hidden = !hidden;
        }
    }

    /// The participant tiles in `area`, all of them in view: a grid, or with
    /// `strip` the rows under a stage.
    /// Returns true if "Invite to Voice" was clicked.
    #[allow(clippy::too_many_arguments)]
    fn call_tiles(&mut self, ui: &mut Ui, t: &Theme, area: Rect, channel: Id, gid: Option<Id>, can_invite: bool, strip: bool) -> bool {
        let mut tiles = self.call_tile_data(channel, gid);
        let ctx = ui.ctx().clone();
        // Your own stream's picture only while the window has focus (`refresh_frames`).
        let focused = ctx.input(|i| i.focused);
        let own_stream = self.own_stream_texture(&ctx);
        let own_badge = self.go_live.as_ref().and_then(|g| g.handle.as_ref()).and_then(|h| crate::app::RustCord::quality_label(&h.stats())).map(|q| q.to_uppercase());
        // The streams you watch play in their tiles, but for the one on the stage.
        let on_stage = (!self.golive_ui.stream_grid).then(|| self.focused_watch().map(|w| w.streamer)).flatten();
        let watched: Vec<(Id, Option<egui::TextureHandle>)> =
            self.watching.iter().filter(|w| w.channel == channel).map(|w| (w.streamer, w.frame.drawn(&ctx))).collect();
        let in_this_call = self.voice.as_ref().is_some_and(|v| v.channel == channel);
        for tile in tiles.iter_mut() {
            if !tile.screen {
                if tile.me || in_this_call {
                    tile.preview = self.camera_picture(&ctx, tile.id);
                }
            } else if tile.me {
                tile.paused = !focused;
                tile.preview = own_stream.clone().filter(|_| focused);
                tile.badge = own_badge.clone();
            } else if let Some((_, frame)) = watched.iter().find(|(s, _)| *s == tile.id) {
                // Until its first picture: Discord's preview of it, as the tile had before.
                if frame.is_none() {
                    tile.stream_preview = self.stream_preview(&crate::golive::stream_key(gid, channel, tile.id));
                }
                // The stage's stream has its sound and options in the bar.
                if Some(tile.id) != on_stage {
                    tile.preview = frame.clone();
                }
            } else {
                let key = crate::golive::stream_key(gid, channel, tile.id);
                tile.stream_preview = self.stream_preview(&key);
            }
        }
        // "Show Non-Video Participants" off: only people sharing video.
        let hidden = if self.voice_ui.prefs.show_non_video { 0 } else { tiles.len() - tiles.iter().filter(|t| t.screen || t.preview.is_some()).count() };
        if hidden > 0 {
            tiles.retain(|t| t.screen || t.preview.is_some());
        }
        if std::mem::replace(&mut self.golive_ui.tiles, tiles.len()) != tiles.len() {
            // The stage above was laid out for fewer or more.
            ctx.request_repaint();
        }
        if tiles.is_empty() {
            if strip {
                return false;
            }
            let c = area.center();
            ui.painter().text(c - vec2(0.0, 22.0), Align2::CENTER_CENTER, crate::i18n::tr("No one is sharing video"), bold_font(18.0), t.header_primary);
            ui.painter().text(c + vec2(0.0, 4.0), Align2::CENTER_CENTER, crate::i18n::trf(if hidden == 1 { "{n} non-video participant hidden" } else { "{n} non-video participants hidden" }, &[("n", &hidden)]), FontId::proportional(14.0), t.text_muted);
            let b = Rect::from_center_size(c + vec2(0.0, 44.0), vec2(150.0, 36.0));
            let r = ui.interact(b, egui::Id::new("call_show_all"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().rect_filled(b, 8.0, if r.hovered() { overlay(0.24) } else { overlay(0.16) });
            ui.painter().text(b.center(), Align2::CENTER_CENTER, crate::i18n::tr("Show Everyone"), bold_font(14.0), t.header_primary);
            if r.clicked() {
                self.voice_ui.prefs.show_non_video = true;
                self.voice_ui.changed();
            }
            return false;
        }
        let muted_now: Vec<Id> = self.watching.iter().filter(|w| w.muted).map(|w| w.streamer).collect();
        // Something already in view (a stream you watch, or yours): unwatched
        // streams offer to play beside it.
        let live_here = self.go_live.as_ref().is_some_and(|g| g.channel == channel);
        let multi = (live_here || !watched.is_empty()) && self.watching.len() < crate::golive::MAX_WATCHING;
        let staged = match (strip, on_stage) {
            (false, _) => None,
            (_, Some(streamer)) => Some((streamer, true)),
            _ if self.golive_ui.own_stage => self.store.me_id().map(|me| (me, true)),
            _ => self.camera.focused.map(|user| (user, false)),
        };
        if let Some(tile) = tiles.iter_mut().find(|t| staged == Some((t.id, t.screen))) {
            tile.staged = true;
        }
        let cx = TileCtx { channel, watched: &watched, on_stage, muted: &muted_now, multi };
        let mut hits = TileHits::default();
        let alone = !strip && tiles.iter().filter(|t| !t.screen).count() <= 1;
        // Room under a lone tile for "Invite to Voice".
        let below = if alone && can_invite { 64.0 } else { 0.0 };
        let n = tiles.len().max(1);
        let mut grid_bottom = area.bottom() - below;
        if strip {
            let (cols, size) = crate::golive::strip_tiles(n, area.size());
            for (i, tile) in tiles.iter().enumerate() {
                self.tile_ui(ui, t, row_tile(i, n, cols, size, crate::golive::STRIP_GAP, area.center().x, area.top()), i, tile, &cx, &mut hits);
            }
        } else {
            let grid = area.with_max_y(area.bottom() - below);
            let gap = if n > 9 { crate::golive::STRIP_GAP } else { TILE_GAP };
            let (cols, size) = tile_grid(n, grid.size(), gap);
            if size.x >= MIN_TILE_W {
                let rows = n.div_ceil(cols);
                let total_h = rows as f32 * size.y + (rows - 1) as f32 * gap;
                let top = area.center().y - (total_h + below) / 2.0;
                grid_bottom = top + total_h;
                for (i, tile) in tiles.iter().enumerate() {
                    self.tile_ui(ui, t, row_tile(i, n, cols, size, gap, grid.center().x, top), i, tile, &cx, &mut hits);
                }
            } else {
                // Many people: fixed-size tiles that scroll.
                let size = vec2(MIN_TILE_W, MIN_TILE_W * 9.0 / 16.0);
                let cols = (((area.width() + TILE_GAP) / (size.x + TILE_GAP)).floor() as usize).max(1);
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
                crate::ui::scroll::vertical().id_salt("call_tiles").auto_shrink([false, false]).show(&mut child, |ui| {
                    let rows = n.div_ceil(cols);
                    let row_w = cols as f32 * size.x + (cols - 1) as f32 * TILE_GAP;
                    let (space, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows as f32 * (size.y + TILE_GAP)), Sense::hover());
                    let left = space.center().x - row_w / 2.0;
                    for (i, tile) in tiles.iter().enumerate() {
                        let min = pos2(left + (i % cols) as f32 * (size.x + TILE_GAP), space.top() + (i / cols) as f32 * (size.y + TILE_GAP));
                        self.tile_ui(ui, t, Rect::from_min_size(min, size), i, tile, &cx, &mut hits);
                    }
                });
            }
        }
        if let Some((uid, screen, me, at)) = hits.menu {
            use super::voice_menu::VoiceMenuKind;
            // A stream's tile has the stream's menu, not its streamer's: yours
            // the call bar's stream options, someone else's its volume and the rest.
            let kind = match (screen, me) {
                (true, true) => VoiceMenuKind::GoLive,
                (true, false) => VoiceMenuKind::Stream(uid),
                (false, _) => VoiceMenuKind::User(uid, channel),
            };
            self.toggle_voice_menu(kind, Rect::from_min_size(at, vec2(1.0, 1.0)));
        }
        if let Some(streamer) = hits.mute {
            self.toggle_watch_mute(streamer);
        }
        if let Some(streamer) = hits.fullscreen {
            self.toggle_watch_fullscreen(streamer);
        }
        if let Some(streamer) = hits.beside {
            self.watch_stream_beside(streamer);
        } else if let Some((i, at)) = hits.clicked {
            let tile = &tiles[i];
            match tile_click(tile.screen, watched.iter().any(|(s, _)| *s == tile.id), tile.me, tile.preview.is_some()) {
                TileClick::Stage => self.focus_stream(Some(tile.id)),
                TileClick::Watch => {
                    self.watch_from_list(tile.id, channel);
                    // Picked from the row under the stage: it takes the stage.
                    if strip && self.watching.iter().any(|w| w.streamer == tile.id) {
                        self.focus_stream(Some(tile.id));
                    }
                }
                // A camera: onto the stage, as in Discord (its menu still has Profile).
                TileClick::Camera => self.focus_camera(tile.id),
                TileClick::Profile => {
                    if let Some(user) = tile.person.user.clone() {
                        self.open_profile(user, gid, at + vec2(12.0, -60.0));
                    }
                }
                TileClick::OwnStream => self.focus_own_stream(),
            }
        }
        if alone && can_invite {
            let b = Rect::from_center_size(pos2(area.center().x, grid_bottom + 20.0 + 16.0), vec2(168.0, 40.0));
            let r = ui.interact(b, egui::Id::new("call_invite"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().rect_filled(b, 10.0, if r.hovered() { overlay(0.28) } else { overlay(0.18) });
            ui.painter().text(pos2(b.left() + 26.0, b.center().y), Align2::CENTER_CENTER, ADD_PERSON, icon_font(16.0), t.header_primary);
            ui.painter().text(pos2(b.left() + 44.0, b.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Invite to Voice"), FontId::proportional(14.0), t.header_primary);
            return r.clicked();
        }
        false
    }

    /// One tile at `rect`, and what the pointer did to it.
    #[allow(clippy::too_many_arguments)]
    fn tile_ui(&self, ui: &mut Ui, t: &Theme, rect: Rect, i: usize, tile: &Tile, cx: &TileCtx, hits: &mut TileHits) {
        let watched = tile.screen && cx.watched.iter().any(|(s, _)| *s == tile.id);
        // A stream you watch playing in its tile: full screen from its own button.
        let playing = tile.screen && Some(tile.id) != cx.on_stage && cx.watched.iter().any(|(s, frame)| *s == tile.id && frame.is_some());
        let (resp, beside) = paint_tile(ui, t, rect, tile, watched, cx.multi);
        if !tile.screen {
            self.call_effects(ui, cx.channel, tile.id, rect, false, false);
        }
        if tile.me && tile.screen && !tile.paused {
            self.own_stream_info_over(ui, resp.rect);
        }
        let controls = if playing { crate::golive::stream_controls(ui, resp.rect, egui::Id::new(("tile_controls", tile.id.0)), cx.muted.contains(&tile.id), Some(false)) } else { Default::default() };
        if controls.mute {
            hits.mute = Some(tile.id);
        }
        if beside {
            hits.beside = Some(tile.id);
        } else if playing && (controls.fullscreen || resp.double_clicked()) {
            hits.fullscreen = Some(tile.id);
        } else if resp.clicked() {
            hits.clicked = Some((i, resp.interact_pointer_pos().unwrap_or(rect.min)));
        }
        if resp.secondary_clicked() {
            hits.menu = Some((tile.id, tile.screen, tile.me, resp.interact_pointer_pos().unwrap_or(rect.min)));
        }
    }

    /// A message that just arrived: kept for "Show New Message Previews" when
    /// it's in the chat of the server voice channel you're in.
    pub(crate) fn offer_message_preview(&mut self, msg: &discord::model::Message) {
        let channel = msg.channel_id;
        if !self.voice.as_ref().is_some_and(|v| v.connected && v.channel == channel) || msg.guild_id.is_none() {
            return;
        }
        let ephemeral = msg.flags & (1 << 6) != 0;
        let blocked = self.store.relationships.get(&msg.author.id).is_some_and(|r| r.kind == 2 || r.user_ignored);
        if ephemeral || blocked || self.voice_ui.prefs.message_previews_off.contains(&channel.0) {
            return;
        }
        let text = match super::chat::reply_placeholder(msg) {
            Some(placeholder) => placeholder.to_string(),
            None => self.readable_mentions(msg.guild_id, channel, &msg.content).lines().find(|l| !l.trim().is_empty()).unwrap_or_default().to_string(),
        };
        self.golive_ui.message_previews.push(msg, text);
    }

    /// The chat's new messages, bottom-left over the call while its chat is
    /// closed, newest lowest. True when one was clicked (open the chat).
    fn message_previews_ui(&mut self, ui: &mut Ui, area: Rect, channel: Id) -> bool {
        let previews = &self.golive_ui.message_previews;
        if previews.channel != Some(channel) || previews.shown.is_empty() || self.voice_ui.prefs.message_previews_off.contains(&channel.0) {
            return false;
        }
        let held = previews.drawn.is_some_and(|r| eframe::pointer_over(ui, r));
        let left = previews.until.map(|u| u.saturating_duration_since(std::time::Instant::now()));
        if left.is_none_or(|d| d.is_zero()) && !held {
            self.golive_ui.message_previews.clear();
            return false;
        }
        if let Some(d) = left.filter(|d| !d.is_zero()) {
            // Gone on time, with nothing else repainting.
            ui.ctx().request_repaint_after(d);
        }
        let (w, h) = (area.width().min(360.0), 40.0);
        let mut bottom = area.bottom();
        let mut drawn = Rect::NOTHING;
        let mut open = false;
        for (id, avatar, text) in previews.shown.iter().rev() {
            let r = Rect::from_min_size(pos2(area.left(), bottom - h), vec2(w, h));
            bottom -= h + 8.0;
            drawn = drawn.union(r);
            let resp = ui.interact(r, egui::Id::new(("call_message_preview", id.0)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            // (Discord draws them in its dark theme whatever yours is.)
            ui.painter().rect(r, 8.0, Color32::from_rgb(0x24, 0x24, 0x29).gamma_multiply(if resp.hovered() { 1.0 } else { 0.94 }), Stroke::new(1.0_f32, rgba(151, 151, 159, if resp.hovered() { 61 } else { 31 })));
            paint_avatar(ui, Rect::from_min_size(r.min + vec2(8.0, 8.0), vec2(24.0, 24.0)), Some(avatar.clone()), "");
            let clip = ui.painter_at(r.with_min_x(r.left() + 40.0).with_max_x(r.right() - 10.0));
            paint_text_emoji(ui, &clip, pos2(r.left() + 40.0, r.center().y), text, FontId::proportional(14.0), Color32::from_rgb(0xdb, 0xde, 0xe1));
            open |= resp.clicked();
        }
        self.golive_ui.message_previews.drawn = Some(drawn);
        if open {
            self.golive_ui.message_previews.clear();
        }
        open
    }

    /// Discord's "Are you sure?" before "Show My Own Camera" goes off: hiding
    /// your camera from yourself doesn't turn it off for the others. "Don't ask
    /// again" (kept in voice.json) skips it from then on. Okay hides it; Cancel,
    /// Esc or a click outside leaves it shown.
    pub fn hide_own_video_alert_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dont_ask) = self.voice_ui.hide_own_video_alert else { return };
        let t = self.theme.clone();
        const W: f32 = 478.0;
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut okay = false;
        close |= super::guild_pages::modal_frame(ctx, &t, "hide_own_video_alert", W, |ui| {
            let mut job = egui::text::LayoutJob::single_section(
                crate::i18n::tr("Unchecking \"Show My Own Camera\" doesn’t end your video, it just hides it from your own personal view. Others in this voice channel will still see your camera. If that’s what you wanted, confirm below.").into(),
                egui::TextFormat { font_id: FontId::proportional(16.0), color: t.header_secondary, line_height: Some(20.0), ..Default::default() },
            );
            job.wrap.max_width = W - 48.0;
            let text = ui.fonts(|f| f.layout_job(job));
            let text_h = text.size().y;
            let (r, _) = ui.allocate_exact_size(vec2(W, 24.0 + 24.0 + 8.0 + text_h + 24.0 + 40.0 + 24.0), Sense::hover());
            let left = r.left() + 24.0;
            ui.painter().text(pos2(left, r.top() + 36.0), Align2::LEFT_CENTER, crate::i18n::tr("Are you sure?"), bold_font(20.0), t.header_primary);
            ui.painter().galley(pos2(left, r.top() + 56.0), text, t.header_secondary);
            let row = r.top() + 56.0 + text_h + 24.0;
            // "Don't ask again", left; Cancel and Okay, right.
            let label = ui.painter().layout_no_wrap(crate::i18n::tr("Don't ask again").into(), FontId::proportional(14.0), t.text_muted);
            let check = Rect::from_min_size(pos2(left, row + 10.0), vec2(28.0 + label.size().x, 20.0));
            let cr = ui.interact(check, egui::Id::new("hide_own_video_dont_ask"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            let b = Rect::from_min_size(check.min, vec2(20.0, 20.0));
            if dont_ask {
                ui.painter().rect_filled(b, 5.0, t.accent);
                ui.painter().text(b.center(), Align2::CENTER_CENTER, icon::CHECK, icon_font(11.0), Color32::WHITE);
            } else {
                ui.painter().rect_stroke(b, 5.0, Stroke::new(1.5_f32, if cr.hovered() { t.interactive_hover } else { t.interactive_normal }));
            }
            ui.painter().galley(pos2(b.right() + 8.0, b.center().y - label.size().y / 2.0), label, t.text_muted);
            dont_ask ^= cr.clicked();
            let yes = Rect::from_min_size(pos2(r.right() - 24.0 - 96.0, row), vec2(96.0, 40.0));
            let no = yes.translate(vec2(-96.0 - 8.0, 0.0));
            let nr = ui.interact(no, egui::Id::new("hide_own_video_cancel"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().rect(no, 8.0, overlay(if nr.hovered() { 0.2 } else { 0.12 }), Stroke::new(1.0_f32, rgba(151, 151, 159, 41)));
            ui.painter().text(no.center(), Align2::CENTER_CENTER, crate::i18n::tr("Cancel"), crate::style::medium(16.0), t.header_primary);
            close |= nr.clicked();
            let yr = ui.interact(yes, egui::Id::new("hide_own_video_okay"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().rect(yes, 8.0, if yr.hovered() { t.accent_hover() } else { t.accent }, Stroke::new(1.0_f32, rgba(255, 255, 255, 20)));
            ui.painter().text(yes.center(), Align2::CENTER_CENTER, crate::i18n::tr("Okay"), crate::style::medium(16.0), Color32::WHITE);
            okay = yr.clicked();
        });
        if okay {
            self.voice_ui.hide_own_video_alert = None;
            self.voice_ui.prefs.skip_hide_own_video_alert = dont_ask;
            // (Saved along with the hidden camera.)
            if let Some(me) = self.store.me_id().filter(|me| !self.voice_ui.video_disabled(*me)) {
                self.toggle_user_video(me);
            } else {
                self.voice_ui.changed();
            }
        } else if close {
            self.voice_ui.hide_own_video_alert = None;
        } else {
            self.voice_ui.hide_own_video_alert = Some(dont_ask);
        }
    }

    /// Not in this call: who's here and a Join button.
    fn call_lobby(&mut self, ui: &mut Ui, t: &Theme, area: Rect, channel: Id, name: &str) {
        let users = self.store.voice.get(&channel).cloned().unwrap_or_default();
        let c = area.center();
        let p = ui.painter_at(area);
        let ring = pos2(c.x, c.y - 96.0);
        p.circle_filled(ring, 38.0, overlay(0.14));
        p.text(ring, Align2::CENTER_CENTER, icon::SPEAK, icon_font(30.0), t.header_primary);
        let font = bold_font(24.0);
        let w = p.layout_no_wrap(name.to_string(), font.clone(), t.header_primary).size().x;
        paint_text_emoji(ui, &p, pos2(c.x - w / 2.0, c.y - 32.0), name, font, t.header_primary);
        let sub = match users.len() {
            0 => crate::i18n::tr("No one is in voice right now.").to_string(),
            1 => crate::i18n::tr("1 person is in voice").to_string(),
            n => crate::i18n::trf("{n} people are in voice", &[("n", &n)]),
        };
        p.text(pos2(c.x, c.y + 2.0), Align2::CENTER_CENTER, sub, FontId::proportional(15.0), t.text_muted);
        let mut y = c.y + 30.0;
        if !users.is_empty() {
            // Up to eight faces, then "+N".
            let shown = users.len().min(8);
            let extra = users.len() - shown;
            let step = 30.0;
            let row_w = (shown - 1) as f32 * step + 36.0 + if extra > 0 { 40.0 } else { 0.0 };
            let mut x = c.x - row_w / 2.0 + 18.0;
            for uid in users.iter().take(shown) {
                let user = self.store.users.get(uid);
                let av = Rect::from_center_size(pos2(x, y + 18.0), vec2(36.0, 36.0));
                p.circle_filled(av.center(), 20.0, t.bg_tertiary);
                paint_avatar(ui, av, user.map(|u| u.avatar_or_default(64)), user.map_or("?", |u| u.display_name()));
                x += step;
            }
            if extra > 0 {
                p.text(pos2(x + 8.0, y + 18.0), Align2::LEFT_CENTER, format!("+{extra}"), FontId::proportional(14.0), t.text_muted);
            }
            y += 56.0;
        }
        let b = Rect::from_center_size(pos2(c.x, y + 24.0), vec2(156.0, 42.0));
        let r = ui.interact(b, egui::Id::new("call_join"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let fill = if r.hovered() { VOICE_GREEN.lerp_to_gamma(Color32::WHITE, 0.1) } else { VOICE_GREEN };
        ui.painter().rect_filled(b, 10.0, fill);
        ui.painter().text(b.center(), Align2::CENTER_CENTER, crate::i18n::tr(if self.is_stage(channel) { "Join Stage" } else { "Join Voice" }), bold_font(15.0), Color32::WHITE);
        if let Some(other) = self.voice.as_ref().map(|v| v.channel).filter(|c| *c != channel) {
            let other = self.store.channels.get(&other).and_then(|c| c.name.clone()).unwrap_or_default();
            p.text(pos2(c.x, b.bottom() + 16.0), Align2::CENTER_CENTER, crate::i18n::trf("You'll leave {other}.", &[("other", &other)]), FontId::proportional(13.0), t.text_muted);
        }
        if r.clicked() {
            self.join_voice(channel);
        }
    }

    /// Discord's control bar: [mic | chevron] · [share screen, camera, soundboard, reactions, …] ·
    /// hang up, centred; Invite on the left; stream volume and full screen on
    /// the right while you watch a stream.
    fn call_controls(&mut self, ui: &mut Ui, t: &Theme, bar: Rect, can_invite: bool) {
        use super::voice_menu::{chevron, left_half, right_half, VoiceMenuKind, MUTED_RED};
        self.voice_ui.menu_drawn = ui.ctx().cumulative_pass_nr();
        let server_mute = self.server_muted_me().0;
        let muted = self.mic_off() || server_mute;
        let cy = bar.center().y;
        let compact = bar.width() < if self.watching.is_empty() { 460.0 } else { 610.0 };
        let (btn, gap, pad) = if compact { (32.0, 4.0, 2.0) } else { (40.0, 8.0, 4.0) };
        let group1_w = btn + 1.0 + 20.0 + pad * 2.0;
        let group2_w = btn * 5.0 + gap * 4.0 + pad * 2.0;
        let hang_w = 66.0;
        let total = group1_w + 12.0 + group2_w + 12.0 + hang_w;
        // (Left of the stream's buttons in a narrow window.)
        let room = if self.watching.is_empty() { bar.right() } else { bar.right() - 156.0 };
        let mut x = (bar.center().x - total / 2.0).min(room - total).max(bar.left());
        let group_bg = Color32::from_black_alpha(150);
        let group = |ui: &mut Ui, r: Rect| {
            ui.painter().rect_filled(r, 12.0, group_bg);
            ui.painter().rect_stroke(r, 12.0, Stroke::new(1.0_f32, overlay(0.16)));
        };
        // Mic and its options chevron.
        let g1 = Rect::from_min_size(pos2(x, cy - 25.0), vec2(group1_w, 50.0));
        group(ui, g1);
        let mic = Rect::from_min_size(pos2(g1.left() + pad, cy - btn / 2.0), vec2(btn, btn));
        let nub = Rect::from_min_size(pos2(mic.right() + 1.0, cy - btn / 2.0), vec2(20.0, btn));
        let mr = ui.interact(mic, egui::Id::new("call_mic"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let nr = ui.interact(nub, egui::Id::new("call_mic_more"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let open = self.voice_menu_open(VoiceMenuKind::CallMic);
        let fill = |hovered: bool| match (muted, hovered) {
            (true, false) => rgba(210, 45, 57, 31),
            (true, true) => rgba(210, 45, 57, 56),
            (false, true) => overlay(0.16),
            (false, false) => Color32::TRANSPARENT,
        };
        ui.painter().rect_filled(mic, left_half(8.0), fill(mr.hovered()));
        ui.painter().rect_filled(nub, right_half(8.0), fill(nr.hovered() || open));
        let color = if muted { MUTED_RED } else { Color32::WHITE };
        ui.painter().text(mic.center(), Align2::CENTER_CENTER, if muted { MIC_OFF } else { icon::MIC }, icon_font(20.0), color);
        ui.painter().text(nub.center(), Align2::CENTER_CENTER, chevron(open), icon_font(10.0), color);
        if mr.on_hover_text(crate::i18n::tr(self.mic_button_tip())).clicked() {
            self.toggle_self_mute();
        }
        let group_rect = mic.union(nub);
        self.voice_menu_anchor(VoiceMenuKind::CallMic, group_rect);
        let nr = if open { nr } else { nr.on_hover_text(crate::i18n::tr("More Microphone Options")) };
        if nr.clicked() {
            self.toggle_voice_menu(VoiceMenuKind::CallMic, group_rect);
        }
        x = g1.right() + 12.0;

        // Share screen, camera, soundboard, more.
        let g2 = Rect::from_min_size(pos2(x, cy - 25.0), vec2(group2_w, 50.0));
        group(ui, g2);
        let slot = |i: usize| Rect::from_min_size(pos2(g2.left() + pad + i as f32 * (btn + gap), cy - btn / 2.0), vec2(btn, btn));
        // Camera.
        let cam_on = self.camera.on.is_some();
        let connected = self.voice.as_ref().is_some_and(|v| v.connected);
        let (fill, hover, tip) = if cam_on {
            (VOICE_GREEN, VOICE_GREEN.lerp_to_gamma(Color32::BLACK, 0.15), "Turn Off Camera")
        } else if self.camera.pending {
            (overlay(0.2), overlay(0.2), "Starting your camera…")
        } else {
            (Color32::TRANSPARENT, overlay(0.16), if connected { "Turn On Camera" } else { "Turn On Camera (once you're connected)" })
        };
        let cr = square_button(ui, slot(1), egui::Id::new("call_camera"), fill, hover, crate::camera::CAMERA, if connected { Color32::WHITE } else { t.text_muted }, tip);
        if cr.clicked() && connected {
            self.toggle_camera();
        }
        let live = self.go_live.is_some();
        // A stream you watch on the stage: Discord's button is "Stop Watching" then.
        let staged = (!self.golive_ui.stream_grid).then(|| self.focused_watch().map(|w| w.streamer)).flatten();
        let can_share = live || staged.is_some() || self.can_go_live();
        let (fill, hover, tip) = if live {
            (crate::golive::LIVE_RED, crate::golive::LIVE_RED.lerp_to_gamma(Color32::BLACK, 0.15), "Stream options")
        } else {
            let tip = if can_share {
                "Share Your Screen"
            } else {
                "Share Your Screen (once you're connected)"
            };
            (Color32::TRANSPARENT, overlay(0.16), tip)
        };
        let sr = square_button(ui, slot(0), egui::Id::new("call_share"), fill, hover, crate::golive::SCREEN, if can_share { Color32::WHITE } else { t.text_muted }, tip);
        if sr.clicked() {
            if live {
                self.toggle_voice_menu(VoiceMenuKind::GoLive, sr.rect);
            } else {
                self.open_share_picker();
            }
        }
        let sb_open = self.soundboard_open();
        let sb = slot(2);
        let br = square_button(ui, sb, egui::Id::new("call_soundboard"), if sb_open { overlay(0.2) } else { Color32::TRANSPARENT }, overlay(0.16), crate::ui::soundboard::SOUNDBOARD, Color32::WHITE, "Open Soundboard");
        self.soundboard_anchor(sb);
        if br.clicked() {
            self.toggle_soundboard(sb);
        }
        let react = square_button(ui, slot(3), egui::Id::new("call_reactions"), Color32::TRANSPARENT, overlay(0.16), icon::EMOJI, Color32::WHITE, "Send Reaction");
        self.reaction_bar(ui, &react);
        let more = slot(4);
        let more_open = self.voice_menu_open(VoiceMenuKind::CallMore);
        let mo = square_button(ui, more, egui::Id::new("call_more"), if more_open { overlay(0.2) } else { Color32::TRANSPARENT }, overlay(0.16), icon::MORE, Color32::WHITE, "More Options");
        self.voice_menu_anchor(VoiceMenuKind::CallMore, more);
        if mo.clicked() {
            self.toggle_voice_menu(VoiceMenuKind::CallMore, more);
        }
        x = g2.right() + 12.0;

        // Hang up: Disconnect, also while you watch a stream, as in Discord (Stop
        // Watching is in Share Your Screen's menu and in the stream's own).
        let end = Rect::from_min_size(pos2(x, cy - 25.0), vec2(hang_w, 50.0));
        let red = Color32::from_rgb(210, 45, 57);
        // The focused stream gets the bar's volume and full screen.
        let focused = self.focused_watch().map(|w| (w.streamer, w.volume, w.fullscreen, w.muted));
        if focused.is_some() {
            if round_button(ui, end, egui::Id::new("call_stop_watching"), red, red.lerp_to_gamma(Color32::BLACK, 0.15), crate::style::icon::CLOSE, 18.0, Color32::WHITE, "Stop Watching").clicked() {
                self.stop_watching();
            }
        } else if round_button(ui, end, egui::Id::new("call_hang_up"), red, red.lerp_to_gamma(Color32::BLACK, 0.15), HANG_UP, 22.0, Color32::WHITE, "Disconnect").clicked() && !self.stage_disconnect_prompt() {
            self.leave_voice();
        }

        // Left tray: Invite.
        if can_invite {
            let inv = Rect::from_center_size(pos2(bar.left() + 28.0, cy), vec2(32.0, 32.0));
            let r = ui.interact(inv, egui::Id::new("call_tray_invite"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            if r.hovered() {
                ui.painter().rect_filled(inv, 8.0, overlay(0.16));
            }
            ui.painter().text(inv.center(), Align2::CENTER_CENTER, ADD_PERSON, icon_font(19.0), if r.hovered() { Color32::WHITE } else { t.interactive_normal });
            if r.on_hover_text(crate::i18n::tr("Invite")).clicked() {
                if let Some(c) = self.voice.as_ref().map(|v| v.channel) {
                    self.open_invite(c, "Voice Channel UI Invite Button");
                }
            }
        }
        if self.camera.focused.is_some() {
            // A camera on the stage: full screen, and back to the grid.
            let full = Rect::from_center_size(pos2(bar.right() - 34.0, cy), vec2(40.0, 40.0));
            let on = self.camera.fullscreen;
            let (glyph, tip) = if on { (crate::golive::EXIT_FULLSCREEN, "Exit Full Screen") } else { (crate::golive::FULLSCREEN, "Full Screen") };
            if round_button(ui, full, egui::Id::new("call_camera_fullscreen"), Color32::TRANSPARENT, overlay(0.16), glyph, 17.0, t.header_primary, tip).clicked() {
                self.toggle_camera_fullscreen();
            }
            let lay = Rect::from_center_size(pos2(bar.right() - 80.0, cy), vec2(40.0, 40.0));
            if round_button(ui, lay, egui::Id::new("call_camera_grid"), Color32::TRANSPARENT, overlay(0.16), "", 17.0, t.header_primary, "Grid View").clicked() {
                self.camera.focused = None;
            }
            let icon = super::add_server::tinted_svg("grid-square", include_bytes!("../../assets/call/grid-square.svg"), t.header_primary);
            egui::Image::new(icon).fit_to_exact_size(vec2(20.0, 20.0)).paint_at(ui, Rect::from_center_size(lay.center(), vec2(20.0, 20.0)));
        } else if let Some((streamer, volume, fullscreen, muted)) = focused {
            // Right end: stream volume (click for the slider), full screen and,
            // while a stream is on the stage, Discord's grid view.
            let full = Rect::from_center_size(pos2(bar.right() - 34.0, cy), vec2(40.0, 40.0));
            let vol = Rect::from_center_size(pos2(bar.right() - 80.0, cy), vec2(40.0, 40.0));
            if round_button(ui, full, egui::Id::new("call_fullscreen"), Color32::TRANSPARENT, overlay(0.16), if fullscreen { crate::golive::EXIT_FULLSCREEN } else { crate::golive::FULLSCREEN }, 17.0, t.header_primary, if fullscreen { "Exit Full Screen" } else { "Full Screen" }).clicked() {
                self.toggle_watch_fullscreen(streamer);
            }
            if !self.golive_ui.stream_grid {
                let lay = Rect::from_center_size(pos2(bar.right() - 126.0, cy), vec2(40.0, 40.0));
                if round_button(ui, lay, egui::Id::new("call_grid_view"), Color32::TRANSPARENT, overlay(0.16), "", 17.0, t.header_primary, "Grid View").clicked() {
                    self.focus_stream(None);
                }
                let icon = super::add_server::tinted_svg("grid-square", include_bytes!("../../assets/call/grid-square.svg"), t.header_primary);
                egui::Image::new(icon).fit_to_exact_size(vec2(20.0, 20.0)).paint_at(ui, Rect::from_center_size(lay.center(), vec2(20.0, 20.0)));
            }
            let glyph = if muted || volume <= 0.001 { SPEAKER_OFF } else { crate::style::icon::SPEAK };
            let vr = round_button(ui, vol, egui::Id::new("call_stream_volume"), Color32::TRANSPARENT, overlay(0.16), glyph, 17.0, t.header_primary, "Stream Volume");
            let open_id = egui::Id::new(("call_stream_volume_open", ui.ctx().viewport_id()));
            let mut open = ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
            if vr.clicked() {
                open = !open;
            }
            if open {
                let top = self.volume_max() / 100.0;
                let pop = Rect::from_min_size(pos2(vol.center().x - 30.0, vol.top() - 168.0), vec2(60.0, 156.0));
                let resp = egui::Area::new(egui::Id::new("call_stream_volume_pop")).order(Order::Foreground).fixed_pos(pop.min).show(ui.ctx(), |ui| {
                    let (r, _) = ui.allocate_exact_size(pop.size(), Sense::hover());
                    ui.painter().rect_filled(r, 10.0, t.bg_floating);
                    ui.painter().rect_stroke(r, 10.0, Stroke::new(1.0_f32, t.border_subtle));
                    let track = Rect::from_center_size(pos2(r.center().x, r.top() + 72.0), vec2(6.0, 110.0));
                    let tr = ui.interact(track.expand2(vec2(18.0, 8.0)), egui::Id::new("call_stream_volume_track"), Sense::click_and_drag());
                    let mut v = volume;
                    if let Some(pos) = tr.interact_pointer_pos().filter(|_| tr.dragged() || tr.clicked()) {
                        v = ((track.bottom() - pos.y) / track.height()).clamp(0.0, 1.0) * top;
                    }
                    ui.painter().rect_filled(track, 3.0, overlay(0.2));
                    let fill_h = track.height() * (v / top).min(1.0);
                    ui.painter().rect_filled(Rect::from_min_max(pos2(track.left(), track.bottom() - fill_h), track.max), 3.0, t.accent);
                    ui.painter().circle_filled(pos2(track.center().x, track.bottom() - fill_h), 8.0, Color32::WHITE);
                    ui.painter().text(pos2(r.center().x, r.bottom() - 16.0), Align2::CENTER_CENTER, format!("{:.0}%", v * 100.0), FontId::proportional(12.0), t.text_normal);
                    (v, tr.drag_stopped() || tr.clicked())
                });
                let (v, done) = resp.inner;
                if (v - volume).abs() > f32::EPSILON || done {
                    // Like Discord's: turning a muted stream up unmutes it.
                    if muted && v > 0.0 {
                        self.toggle_watch_mute(streamer);
                    }
                    self.set_watch_volume(streamer, v, done);
                }
                let outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !resp.response.rect.contains(p) && !vol.contains(p)));
                if outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    open = false;
                }
            }
            ui.data_mut(|d| d.insert_temp(open_id, open));
        }
    }
}

/// A 40 px call-bar button (Discord's rounded square). Returns the response.
#[allow(clippy::too_many_arguments)]
fn square_button(ui: &mut Ui, rect: Rect, id: egui::Id, fill: Color32, hover: Color32, glyph: &str, color: Color32, tip: &str) -> egui::Response {
    let tip = crate::i18n::tr(tip);
    let resp = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    super::a11y(&resp, egui::WidgetType::Button, tip);
    ui.painter().rect_filled(rect, 8.0, if resp.hovered() { hover } else { fill });
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, icon_font(20.0), color);
    resp.on_hover_text(tip)
}

/// Where a stream tile's "Watch Stream" goes, the "Watch Alongside" button
/// beside it (with `beside`), and whether they're the compact ones. Centred
/// on the tile, as in Discord.
fn watch_button_rect(rect: Rect, beside: bool) -> (Rect, Option<Rect>, bool) {
    let compact = rect.height() < 130.0;
    let (w, h, gap) = if compact { (64.0, 28.0, 6.0) } else { (142.0, 36.0, 8.0) };
    let total = w + if beside { gap + h } else { 0.0 };
    let left = rect.center().x - total / 2.0;
    let watch = Rect::from_min_size(pos2(left, rect.center().y - h / 2.0), vec2(w, h));
    let side = beside.then(|| Rect::from_min_size(pos2(watch.right() + gap, watch.top()), vec2(h, h)));
    (watch, side, compact)
}

/// One participant: colour or banner, avatar (green ring while talking),
/// name pill with mute / deafen marks. Returns the tile's response, and
/// whether its "Watch Alongside" (`multi`) was clicked.
fn paint_tile(ui: &mut Ui, t: &Theme, rect: Rect, tile: &Tile, watched: bool, multi: bool) -> (egui::Response, bool) {
    if !tile.ringing {
        return paint_tile_body(ui, t, rect, tile, watched, multi);
    }
    // Discord's ringing tile: the whole tile at 30 %, and around it a 3 px
    // outline that pulses twice every 2.5 s, growing 2.5 % as it fades.
    let mut dim = ui.new_child(egui::UiBuilder::new().max_rect(rect.expand(rect.width().max(rect.height()) * 0.0125 + 4.0)));
    dim.multiply_opacity(0.3);
    let out = paint_tile_body(&mut dim, t, rect, tile, watched, multi);
    let outline = |grow: f32, alpha: f32| {
        let r = Rect::from_center_size(rect.center(), rect.size() * grow).expand(1.5);
        dim.painter().rect_stroke(r, 15.5, Stroke::new(3.0_f32, Color32::WHITE.gamma_multiply(alpha)));
    };
    if super::REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed) {
        outline(1.0, 1.0);
    } else {
        let phase = (ui.input(|i| i.time) / 2.5).fract() as f32;
        // Two pulses: at 0 (fading in over the first 11.56 %) and at 39.04 %,
        // each gone by 39.02 % / 66.48 %.
        let pulse = |start: f32, end: f32, fade_in: f32| {
            let k = (phase - start) / (end - start);
            (0.0..=1.0).contains(&k).then(|| {
                let alpha = if phase < fade_in { (phase - start) / (fade_in - start) } else { 1.0 - (phase - fade_in) / (end - fade_in) };
                (1.0 + 0.025 * k, alpha.clamp(0.0, 1.0))
            })
        };
        if let Some((grow, alpha)) = pulse(0.0, 0.3902, 0.1156).or_else(|| pulse(0.3904, 0.6648, 0.3904)) {
            outline(grow, alpha);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }
    out
}

fn paint_tile_body(ui: &mut Ui, t: &Theme, rect: Rect, tile: &Tile, watched: bool, multi: bool) -> (egui::Response, bool) {
    let resp = ui.interact(rect, egui::Id::new(("call_tile", tile.id.0, tile.screen)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let r = 14.0;
    let p = ui.painter_at(rect.expand(2.0));
    let person = &tile.person;
    if tile.screen {
        // A stream's tile is dark under its picture, as in Discord.
        p.rect_filled(rect, r, Color32::from_rgb(0x18, 0x19, 0x1c));
    } else {
        gradient_rrect(&p, rect, r, person.color.lerp_to_gamma(Color32::BLACK, 0.32), person.color.lerp_to_gamma(Color32::BLACK, 0.62));
    }
    if let Some(url) = &tile.background {
        paint_cover(ui, rect, &super::anim(url), Rounding::same(r));
    }
    if let Some(url) = &tile.stream_preview {
        paint_cover(ui, rect, url, Rounding::same(r));
        p.rect_filled(rect, r, Color32::from_black_alpha(95));
    } else if let (false, Some(url)) = (tile.screen, &person.banner) {
        paint_cover(ui, rect, url, Rounding::same(r));
        p.rect_filled(rect, r, Color32::from_black_alpha(120));
    }
    if resp.hovered() {
        p.rect_filled(rect, r, rgba(255, 255, 255, 10));
    }
    // Speaking fades in and out; nothing animates while nobody talks.
    let s = if super::REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed) {
        f32::from(u8::from(tile.speaking))
    } else {
        ui.ctx().animate_bool_with_time(egui::Id::new(("call_speaking", tile.id.0, tile.screen)), tile.speaking, 0.16)
    };
    let (small, tiny) = (rect.height() < SMALL_TILE_H, rect.height() < TINY_TILE_H);
    // The middle of what the name pill leaves free on a small tile.
    let middle = if small && !tiny { rect.center() - vec2(0.0, 12.0) } else { rect.center() - vec2(0.0, rect.height() * 0.03) };
    let offers_watch = tile.screen && !tile.me && !watched && (rect.height() >= WATCH_TILE_H || resp.hovered());
    if tile.paused {
        // Your own stream while the window isn't focused: no preview is made.
        let small = rect.height() < 130.0;
        let mut job = egui::text::LayoutJob::simple(
            crate::i18n::tr("We've paused this preview to save your resources.").to_string(),
            FontId::proportional(if small { 11.5 } else { 14.0 }),
            Color32::from_gray(225),
            (rect.width() - 28.0).max(40.0),
        );
        job.halign = egui::Align::Center;
        let g = ui.fonts(|f| f.layout_job(job));
        let icon_h = if small { 0.0 } else { 34.0 };
        let top = rect.center().y - (g.size().y + icon_h) / 2.0;
        if !small {
            p.text(pos2(rect.center().x, top + 12.0), Align2::CENTER_CENTER, icon::PAUSE, icon_font(22.0), Color32::WHITE);
        }
        p.galley(pos2(rect.center().x, top + icon_h), g, Color32::WHITE);
    } else if tile.screen {
        // A stream with no picture here (the one on the stage, or not in yet):
        // Discord's screen, unless "Watch Stream" sits there.
        if tile.staged && !tile.me && !tiny {
            let font = bold_font(if small { 11.5 } else { 13.0 });
            let g = p.layout(crate::i18n::tr("You're watching").into(), font, Color32::WHITE, rect.width() - 12.0);
            p.galley(middle - g.size() / 2.0, g, Color32::WHITE);
        } else if tiny && tile.preview.is_none() && !offers_watch {
            // No room for a name: whose stream it is by their avatar.
            let av = Rect::from_center_size(rect.center() - vec2(rect.width() * 0.14, -3.0), Vec2::splat(rect.height() * 0.5));
            paint_avatar(ui, av, person.user.as_ref().map(|u| u.avatar_or_default(128)), &person.name);
        } else if tile.preview.is_none() && tile.stream_preview.is_none() && !offers_watch {
            let size = (rect.height() * 0.24).clamp(18.0, 44.0);
            p.text(if small { middle } else { rect.center() - vec2(0.0, rect.height() * 0.06) }, Align2::CENTER_CENTER, crate::golive::SCREEN, icon_font(size), Color32::WHITE);
        }
    } else if tile.preview.is_none() {
        let size = (rect.width().min(rect.height() * 1.6) * 0.22).clamp(40.0, 112.0).min(if small && !tiny { rect.height() - 32.0 } else { rect.height() * 0.5 });
        let av = Rect::from_center_size(middle, vec2(size, size));
        if s > 0.0 {
            speaking_ring::halo(&p, av.center(), size / 2.0 + 4.0 + 6.0 * s, s);
        }
        // A thin dark ring keeps light avatars off light tiles.
        p.circle_filled(av.center(), size / 2.0 + 3.0, Color32::from_black_alpha(70));
        paint_avatar(ui, av, person.user.as_ref().map(|u| u.avatar_or_default(if size > 64.0 { 256 } else { 128 })), &person.name);
        if s > 0.0 {
            speaking_ring::circle(&p, av.center(), size / 2.0 + 1.5, 3.0, s);
        }
    }
    // The camera or stream.
    if let Some(tex) = &tile.preview {
        let sz = tex.size_vec2();
        let scale = (rect.width() / sz.x.max(1.0)).min(rect.height() / sz.y.max(1.0));
        let pic = Rect::from_center_size(rect.center(), sz * scale);
        p.rect_filled(rect, r, Color32::BLACK);
        egui::Image::new((tex.id(), pic.size())).rounding(Rounding::same(r)).paint_at(ui, pic);
    }
    p.rect_stroke(rect, r, Stroke::new(1.0_f32, rgba(255, 255, 255, 16)));
    if s > 0.0 {
        speaking_ring::tile(&p, rect, r, 2.0, s);
    }
    if tile.staged || (watched && tile.preview.is_some()) {
        // What you're watching: outlined, the one on the stage more so.
        p.rect_stroke(rect, r, Stroke::new(if tile.staged { 3.0_f32 } else { 2.0 }, t.accent));
    }
    let mut beside = false;
    if tile.screen {
        // LIVE top-right, your own stream's quality before it.
        let live_size = if tiny { 9.0 } else { 11.0 };
        let bold = FontId::new(live_size, egui::FontFamily::Name(crate::style::BOLD.into()));
        let live_w = p.layout_no_wrap(crate::i18n::tr("LIVE").into(), bold.clone(), Color32::WHITE).size().x + 10.0;
        let inset = if small { 5.0 } else { 10.0 };
        let (x, y) = (rect.right() - inset - live_w, rect.top() + inset + 8.0);
        if !(tile.staged && small && !tiny) {
            // (There "You're watching" needs the width.)
            crate::golive::paint_live(&p, pos2(x, y), live_size);
        }
        if let Some(q) = tile.badge.as_ref().filter(|_| rect.width() >= 240.0) {
            let g = p.layout_no_wrap(q.clone(), bold, Color32::WHITE);
            let b = Rect::from_min_size(pos2(x - 4.0 - g.size().x - 12.0, y - g.size().y / 2.0 - 2.0), g.size() + vec2(12.0, 4.0));
            p.rect_filled(b, 4.0, Color32::from_black_alpha(170));
            p.galley(b.min + vec2(6.0, 2.0), g, Color32::WHITE);
        }
        // Someone else's stream you don't watch: "Watch Stream", and beside it
        // "Watch Alongside" while something else is already in view.
        if offers_watch {
            let (b, side, compact) = watch_button_rect(rect, multi && rect.width() >= 110.0);
            let side_resp = side.map(|s| ui.interact(s, egui::Id::new(("call_watch_beside", tile.id.0)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand));
            let button = |r: Rect, hot: bool| {
                p.rect_filled(r, 8.0, Color32::from_black_alpha(if hot { 225 } else { 175 }));
                p.rect_stroke(r, 8.0, Stroke::new(1.0_f32, rgba(255, 255, 255, if hot { 70 } else { 28 })));
            };
            button(b, resp.hovered());
            p.text(
                b.center(),
                Align2::CENTER_CENTER,
                crate::i18n::tr(if compact { "Watch" } else { "Watch Stream" }),
                FontId::new(if compact { 12.0 } else { 14.0 }, egui::FontFamily::Name(crate::style::BOLD.into())),
                Color32::WHITE,
            );
            if let (Some(s), Some(sr)) = (side, side_resp) {
                button(s, sr.hovered());
                p.text(s.center(), Align2::CENTER_CENTER, icon::ADD, icon_font(if compact { 12.0 } else { 15.0 }), Color32::WHITE);
                beside = sr.on_hover_text(crate::i18n::tr("Watch Alongside")).clicked();
            }
        }
    }
    // Name pill, bottom-left: a stream's has Discord's screen mark.
    if tiny {
        // No room for it: a mark if they're muted, the name at the pointer.
        if !tile.screen && (tile.muted || tile.deafened) {
            let at = rect.right_bottom() - vec2(11.0, 11.0);
            p.circle_filled(at, 8.0, Color32::from_black_alpha(190));
            p.text(at, Align2::CENTER_CENTER, if tile.deafened { crate::style::icon::DEAFENED } else { MIC_OFF }, icon_font(10.0), Color32::from_rgb(0xff, 0x6b, 0x6e));
        }
        return (resp.on_hover_text_at_pointer(&person.name), beside);
    }
    let font = FontId::proportional(if small { 11.5 } else { 13.0 });
    let red = if tile.server { t.danger } else { Color32::from_rgb(0xff, 0x6b, 0x6e) };
    let mark = if tile.screen {
        Some((crate::golive::SCREEN, Color32::WHITE))
    } else if tile.deafened {
        Some((crate::style::icon::DEAFENED, red))
    } else if tile.muted {
        Some((MIC_OFF, red))
    } else {
        None
    };
    let name_w = if person.name.is_empty() { 64.0 } else { p.layout_no_wrap(person.name.clone(), font.clone(), Color32::WHITE).size().x };
    // (A small tile's reaches closer to its edges.)
    let (edge, high) = if small { (5.0, 19.0) } else { (10.0, 24.0) };
    let (pill_w, cut) = name_pill(name_w, mark.is_some(), rect.width() + 20.0 - 2.0 * edge);
    let pill = Rect::from_min_size(pos2(rect.left() + edge, rect.bottom() - edge - high), vec2(pill_w, high));
    p.rect_filled(pill, if small { 6.0 } else { 8.0 }, Color32::from_black_alpha(150));
    let mut x = pill.left() + 10.0;
    if let Some((glyph, c)) = mark {
        p.text(pos2(x + 7.0, pill.center().y), Align2::CENTER_CENTER, glyph, icon_font(13.0), c);
        x += 20.0;
    }
    if person.name.is_empty() {
        super::chat_placeholder::name_bar(ui, pos2(x, pill.center().y), name_w, Color32::WHITE);
        return (resp, beside);
    }
    let clip = ui.painter_at(pill.shrink2(vec2(6.0, 0.0)));
    paint_text_emoji(ui, &clip, pos2(x, pill.center().y), &person.name, font, Color32::WHITE);
    // The whole name at the pointer, only where the pill cuts it off (a
    // tooltip of the tile went under it, a second name tag below the grid).
    let resp = if cut && resp.hover_pos().is_some_and(|at| pill.contains(at)) { resp.on_hover_text_at_pointer(&person.name) } else { resp };
    (resp, beside)
}

/// A tile's name pill: as wide as the name (`name_w`) and its mark need,
/// stopping 10 px short of each edge of a tile `tile_w` wide. Its width, and
/// whether that cuts the name off.
fn name_pill(name_w: f32, mark: bool, tile_w: f32) -> (f32, bool) {
    let wanted = name_w + 20.0 + if mark { 20.0 } else { 0.0 };
    let room = tile_w - 20.0;
    (wanted.min(room), wanted > room)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_fills_the_area_with_16_9_tiles() {
        let (cols, size) = tile_grid(1, vec2(1600.0, 900.0), TILE_GAP);
        assert_eq!(cols, 1);
        assert!((size.x - MAX_TILE_W).abs() < 0.1, "a lone tile is capped");
        let (cols, size) = tile_grid(4, vec2(1000.0, 600.0), TILE_GAP);
        assert_eq!(cols, 2);
        assert!((size.x / size.y - 16.0 / 9.0).abs() < 0.01);
        let (cols, _) = tile_grid(3, vec2(1600.0, 300.0), TILE_GAP);
        assert_eq!(cols, 3, "wide areas put people side by side");
        // A full call in a small window still fits without scrolling.
        let (_, size) = tile_grid(50, vec2(700.0, 450.0), 8.0);
        assert!(size.x >= MIN_TILE_W, "{size:?}");
        assert_eq!(elapsed(std::time::Duration::from_secs(75)), "1:15");
        assert_eq!(elapsed(std::time::Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn everyone_shows_under_a_stage() {
        use crate::golive::{strip_tiles, MIN_STRIP_RATIO};
        // Few people: one row, 16:9.
        let (cols, size) = strip_tiles(2, vec2(1600.0, 118.0));
        assert_eq!(cols, 2);
        assert!((size.x / size.y - 16.0 / 9.0).abs() < 0.01);
        // Five in Discord's narrow window: still one row, narrower tiles.
        let (cols, size) = strip_tiles(5, vec2(720.0, 110.0));
        assert_eq!(cols, 5);
        assert!(size.x >= 110.0 * MIN_STRIP_RATIO && size.x < 110.0 * 16.0 / 9.0);
        // However many there are, every tile is inside the room under the
        // stage, none over another, and the stage keeps most of the call.
        for (w, h) in [(420.0, 380.0), (720.0, 560.0), (1100.0, 700.0), (1900.0, 950.0), (600.0, 1400.0)] {
            let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(w, h));
            for n in 1..=60 {
                let (stage, rest) = crate::golive::stage_layout(area, 16.0 / 9.0, false, n);
                let Stage::Strip(room) = rest else { panic!("tiles under the stage") };
                assert!(area.expand(0.1).contains_rect(room) && room.top() >= stage.bottom());
                assert!(stage.height() >= (h * 0.6).min(w * 9.0 / 16.0) - 0.1, "{n} in {w}x{h}: stage {stage:?}");
                let (cols, size) = strip_tiles(n, room.size());
                let tiles: Vec<Rect> = (0..n).map(|i| row_tile(i, n, cols, size, crate::golive::STRIP_GAP, room.center().x, room.top())).collect();
                for (i, a) in tiles.iter().enumerate() {
                    assert!(room.expand(0.1).contains_rect(*a), "tile {i} of {n} in {w}x{h}: {a:?} outside {room:?}");
                    assert!(tiles[..i].iter().all(|b| !a.shrink(0.1).intersects(b.shrink(0.1))));
                }
            }
        }
    }

    #[test]
    fn the_stage_and_its_row_are_centred_together() {
        // A tall, narrow call: the stream the whole width, the row right under it.
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 1600.0));
        let (stage, rest) = crate::golive::stage_layout(area, 16.0 / 9.0, false, 4);
        assert!((stage.width() - 720.0).abs() < 0.01 && (stage.height() - 405.0).abs() < 0.01);
        let Stage::Strip(row) = rest else { panic!("a row under the stage") };
        assert!((row.top() - stage.bottom() - 8.0).abs() < 0.01);
        assert!(((stage.top() - area.top()) - (area.bottom() - row.bottom())).abs() < 0.01, "centred together");
        // A wide one: the stage takes the height left over.
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(2000.0, 800.0));
        let (stage, rest) = crate::golive::stage_layout(area, 16.0 / 9.0, false, 4);
        let Stage::Strip(row) = rest else { panic!() };
        assert!((row.bottom() - 800.0).abs() < 0.01 && stage.top().abs() < 0.01);
        // The row hidden: the stage grows, the show button goes under it.
        let (bigger, rest) = crate::golive::stage_layout(area, 16.0 / 9.0, true, 4);
        assert!(bigger.height() > stage.height());
        assert!(matches!(rest, Stage::Hidden(r) if r.top() >= bigger.bottom() - 0.01));
    }

    #[test]
    fn a_live_person_has_a_camera_tile_and_a_stream_tile() {
        let person = Rc::new(Person { user: None, name: "a".into(), color: Color32::BLACK, banner: None });
        let tile = || Tile { id: Id(5), person: person.clone(), muted: true, deafened: false, server: true, speaking: true, screen: false, stream_preview: None, preview: None, me: false, staged: false, ringing: false, paused: false, badge: None, background: None };
        assert_eq!(tiles_of(tile(), false).count(), 1);
        let tiles: Vec<Tile> = tiles_of(tile(), true).collect();
        assert_eq!(tiles.iter().map(|t| t.screen).collect::<Vec<_>>(), [false, true]);
        assert!(tiles[0].muted && tiles[0].speaking);
        assert!(!tiles[1].muted && !tiles[1].server && !tiles[1].speaking, "the stream's tile has no voice marks");
        assert!(Rc::ptr_eq(&tiles[0].person, &tiles[1].person), "one copy of who they are");
    }

    #[test]
    fn camera_and_stream_tiles_click_apart() {
        use TileClick::{Camera, OwnStream, Profile, Stage, Watch};
        // (stream tile, watched, yours, has a picture)
        assert_eq!(tile_click(false, true, false, true), Camera, "their camera, while you watch their stream");
        assert_eq!(tile_click(false, false, false, true), Camera, "their camera, while they're live");
        assert_eq!(tile_click(false, false, true, true), Camera);
        assert_eq!(tile_click(false, false, false, false), Profile);
        assert_eq!(tile_click(true, true, false, true), Stage);
        assert_eq!(tile_click(true, false, false, false), Watch);
        assert_eq!(tile_click(true, false, true, true), OwnStream);
    }

    #[test]
    fn a_dm_call_shows_who_is_in_it_and_who_is_rung_not_the_rest() {
        let (me, ferris, corro, clippy, bot, gone) = (Id(1), Id(2), Id(3), Id(4), Id(5), Id(9));
        let group = [ferris, corro, clippy, bot];
        // #382: you, Ferris and Corro in it, the bot rung; Clippy isn't shown.
        let people = dm_call_people(Some(me), true, &group, &[ferris, corro], &[bot]);
        assert_eq!(people, [(me, Presence::InCall), (ferris, Presence::InCall), (corro, Presence::InCall), (bot, Presence::Ringing)]);
        // Not in it yourself: the others, and you only while it rings you.
        assert_eq!(dm_call_people(Some(me), false, &group, &[ferris], &[]), [(ferris, Presence::InCall)]);
        assert_eq!(dm_call_people(Some(me), false, &group, &[ferris], &[me]), [(me, Presence::Ringing), (ferris, Presence::InCall)]);
        // Someone in the call who has left the group still shows.
        assert_eq!(dm_call_people(Some(me), true, &group, &[gone], &[]), [(me, Presence::InCall), (gone, Presence::InCall)]);
    }

    #[test]
    fn the_dm_call_area_keeps_the_height_it_was_dragged_to_within_reason() {
        assert_eq!(dm_call_height(None, 250.0, 900.0), 250.0);
        assert_eq!(dm_call_height(Some(420.0), 250.0, 900.0), 420.0);
        // Room is left for the messages, and it never gets smaller than Discord's.
        assert_eq!(dm_call_height(Some(880.0), 250.0, 900.0), 900.0 - DM_CALL_LEAVES);
        assert_eq!(dm_call_height(Some(20.0), 250.0, 900.0), DM_CALL_MIN);
        assert_eq!(dm_call_height(Some(420.0), 250.0, 200.0), DM_CALL_MIN);
    }

    #[test]
    fn dm_avatars_fit_narrow_calls() {
        let (size, gap) = dm_avatar_layout(500.0, 200.0, 4);
        assert_eq!(size, 80.0);
        assert_eq!(gap, 32.0);
        let (size_tight, gap_tight) = dm_avatar_layout(300.0, 200.0, 8);
        assert!(8.0 * size_tight + 7.0 * gap_tight <= 276.0 + 0.01);
    }

    #[test]
    fn a_name_pill_is_cut_only_when_the_tile_is_too_narrow() {
        // "hiro" with a mute mark on a big tile: all of it shows.
        assert_eq!(name_pill(30.0, true, 600.0), (70.0, false));
        // A long name on a small tile: the pill stops 10 px from each edge.
        assert_eq!(name_pill(200.0, false, 160.0), (140.0, true));
    }

    /// Whether the pointer resting at `at` on a 400 x 225 tile of `name` at
    /// the window's corner brings up a tooltip.
    fn tooltip_over_tile(name: &str, at: egui::Pos2) -> bool {
        use eframe::egui::{Context, Event, RawInput};
        let ctx = Context::default();
        crate::style::install_fonts(&ctx);
        ctx.style_mut(|s| s.interaction.tooltip_delay = 0.0);
        let t = Theme::default();
        let person = Rc::new(Person { user: None, name: name.into(), color: Color32::BLACK, banner: None });
        let tile = Tile { id: Id(5), person, muted: false, deafened: false, server: false, speaking: false, screen: false, stream_preview: None, preview: None, me: false, staged: false, ringing: false, paused: false, badge: None, background: None };
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 225.0));
        let mut shown = false;
        for frame in 0..4 {
            let events = if frame == 0 { vec![Event::PointerMoved(at)] } else { Vec::new() };
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))), time: Some(frame as f64), events, ..Default::default() };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
                    let _ = paint_tile(ui, &t, rect, &tile, false, false);
                });
            });
            shown |= ctx.memory(|m| m.areas().visible_layer_ids().iter().any(|l| l.order == egui::Order::Tooltip));
        }
        shown
    }

    #[test]
    fn a_tile_shows_its_name_once_unless_it_is_cut_off() {
        let (middle, pill) = (pos2(200.0, 112.0), pos2(30.0, 203.0));
        assert!(!tooltip_over_tile("hiro", middle), "no second name tag under the tile");
        assert!(!tooltip_over_tile("hiro", pill));
        let long = "a name far too long for any call tile to show all of it".repeat(2);
        assert!(tooltip_over_tile(&long, pill), "the whole name over its cut-off pill");
        assert!(!tooltip_over_tile(&long, middle));
    }
}

// ---- DM calls ------------------------------------------------------------------------

/// Avatar size and spacing that keep `count` participants centred inside `avail_w`.
fn dm_avatar_layout(avail_w: f32, height: f32, count: usize) -> (f32, f32) {
    let count = count.max(1);
    let usable = (avail_w - 24.0).max(32.0);
    let min_gap = 8.0_f32;
    let (base_size, max_gap) = ((height * 0.5).clamp(48.0, 80.0), 32.0);
    let max_size = ((usable - (count - 1) as f32 * min_gap) / count as f32).max(24.0);
    let size = base_size.min(max_size);
    let gap = if count > 1 { ((usable - count as f32 * size) / (count - 1) as f32).clamp(min_gap, max_gap) } else { max_gap };
    (size, gap)
}

/// How a DM participant shows in the call area.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Presence {
    InCall,
    Ringing,
}

/// The DM call area is never dragged smaller than this, and leaves the
/// messages at least [`DM_CALL_LEAVES`] under it.
pub(crate) const DM_CALL_MIN: f32 = 200.0;
pub(crate) const DM_CALL_LEAVES: f32 = 150.0;

/// Who a DM call shows, in order (you, then the DM's members, then anyone in
/// the call who has left it): those in the call and those being rung. The
/// DM's other members aren't shown (#382), as in Discord.
fn dm_call_people(me: Option<Id>, in_call: bool, recipients: &[Id], there: &[Id], ringing: &[Id]) -> Vec<(Id, Presence)> {
    let mut people: Vec<Id> = me.into_iter().chain(recipients.iter().copied().filter(|id| Some(*id) != me)).collect();
    people.extend(there.iter().copied().filter(|id| Some(*id) != me && !recipients.contains(id)));
    people
        .into_iter()
        .filter_map(|id| {
            let presence = if (Some(id) == me && in_call) || (Some(id) != me && there.contains(&id)) {
                Presence::InCall
            } else if ringing.contains(&id) {
                Presence::Ringing
            } else {
                return None;
            };
            Some((id, presence))
        })
        .collect()
}

/// The DM call area's height: the one you dragged it to (`saved`), else
/// `default`, kept between [`DM_CALL_MIN`] and what leaves the messages room.
pub(crate) fn dm_call_height(saved: Option<f32>, default: f32, available: f32) -> f32 {
    saved.unwrap_or(default).clamp(DM_CALL_MIN, (available - DM_CALL_LEAVES).max(DM_CALL_MIN))
}

/// Discord's ringing animation: two rings growing out of the avatar and fading.
fn paint_ringing(ui: &Ui, p: &egui::Painter, center: egui::Pos2, radius: f32) {
    if super::REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed) {
        p.circle_stroke(center, radius + 6.0, Stroke::new(2.0_f32, rgba(255, 255, 255, 60)));
        return;
    }
    let time = ui.input(|i| i.time);
    for k in 0..2 {
        let phase = ((time / 1.6 + f64::from(k) * 0.5) % 1.0) as f32;
        p.circle_stroke(center, radius + 2.0 + 22.0 * phase, Stroke::new(2.0_f32, Color32::WHITE.gamma_multiply(0.45 * (1.0 - phase))));
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

impl RustCord {
    /// Whether this DM / group DM call currently has any video, Go Live stream,
    /// or watched stream (used to switch the DM call panel into grid / stage mode).
    pub fn dm_call_has_video(&self, channel: Id) -> bool {
        let in_call = self.voice.as_ref().is_some_and(|v| v.channel == channel);
        if in_call && (self.watching.iter().any(|w| w.channel == channel) || self.go_live.as_ref().is_some_and(|g| g.channel == channel) || self.camera.on.is_some()) {
            return true;
        }
        self.store.voice.get(&channel).is_some_and(|users| {
            users.iter().any(|id| {
                let f = self.store.voice_flags_in(channel, *id);
                f.streaming || f.video
            })
        })
    }

    /// Discord's call area above a DM's messages: those in the call and those being
    /// rung, with absent recipients below. Video tiles show when someone streams or uses
    /// camera, then the call controls, or "Join Call" while you're not in it.
    pub fn dm_call_panel(&mut self, ui: &mut Ui, channel: Id) {
        let t = self.theme.clone();
        let area = ui.max_rect();
        let me = self.store.me_id();
        let in_call = self.voice.as_ref().is_some_and(|v| v.channel == channel);
        let connected = self.voice.as_ref().is_some_and(|v| v.channel == channel && v.connected);
        let there = self.store.voice.get(&channel).cloned().unwrap_or_default();
        let ringing = self.calls.get(&channel).map(|c| c.ringing.clone()).unwrap_or_default();
        // Keep absent members out of the participant grid (#382), but leave
        // their avatars within reach after ringing stops.
        let mut bar_h = 76.0;
        if in_call {
            let mut menu = None;
            let mut x = area.left() + 8.0;
            if let Some(ch) = self.store.channels.get(&channel) {
                for user in &ch.recipients {
                    if Some(user.id) == me || there.contains(&user.id) || ringing.contains(&user.id) {
                        continue;
                    }
                    bar_h = 108.0;
                    let av = Rect::from_min_size(pos2(x, area.bottom() - 104.0), vec2(24.0, 24.0));
                    paint_avatar(ui, av, Some(user.avatar_or_default(48)), user.display_name());
                    let resp = ui.interact(av, egui::Id::new(("dm_ring", channel, user.id)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    if resp.secondary_clicked() || resp.clicked() {
                        menu = Some((user.id, av));
                    }
                    resp.on_hover_text(crate::streamer::name(user).into_owned());
                    x += 28.0;
                }
            }
            if let Some((user, av)) = menu {
                self.toggle_voice_menu(super::voice_menu::VoiceMenuKind::User(user, channel), av);
            }
        }
        let stage = Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - bar_h));
        let watched = in_call.then(|| self.focused_watch().filter(|w| w.channel == channel).map(|w| (w.streamer, w.viewers.clone()))).flatten();
        if self.dm_call_has_video(channel) {
            if let Some((streamer, viewers)) = watched {
                let hdr = Rect::from_min_size(stage.min, vec2(stage.width(), 32.0));
                let hp = ui.painter_at(hdr);
                self.paint_watching_header(ui, &hp, &t, channel, None, streamer, &viewers, hdr.left() + 12.0, hdr.right() - 12.0, hdr.center().y, false);
                hp.hline(hdr.x_range(), hdr.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
                let stage_body = stage.with_min_y(hdr.bottom()).shrink2(vec2(12.0, 4.0));
                self.stage_and_tiles(ui, &t, stage_body, channel, None, false, true);
            } else {
                self.stage_and_tiles(ui, &t, stage.shrink2(vec2(12.0, 8.0)), channel, None, false, false);
            }
        } else {
            // Voice-only call: centred circular avatars, speaking rings and status text,
            // for those in the call and those being rung.
            let recipients: Vec<User> = self.store.channels.get(&channel).map(|c| c.recipients.clone()).unwrap_or_default();
            let ids: Vec<Id> = recipients.iter().map(|u| u.id).collect();
            let people: Vec<(Id, Option<User>, Presence)> = dm_call_people(me, in_call, &ids, &there, &ringing)
                .into_iter()
                .map(|(id, presence)| {
                    let user = if Some(id) == me { self.store.me.clone() } else { recipients.iter().find(|u| u.id == id).cloned().or_else(|| self.store.users.get(&id).cloned()) };
                    (id, user, presence)
                })
                .collect();
            let (size, gap) = dm_avatar_layout(stage.width(), stage.height(), people.len());
            let row_w = people.len() as f32 * size + people.len().saturating_sub(1) as f32 * gap;
            let mut x = stage.center().x - row_w / 2.0;
            let p = ui.painter_at(area);
            let mut open: Option<(User, egui::Pos2)> = None;
            let mut menu: Option<(Id, egui::Pos2)> = None;
            for &(ref id, ref user, presence) in &people {
                let is_me = Some(*id) == me;
                let av = Rect::from_min_size(pos2(x, stage.center().y - size / 2.0), vec2(size, size));
                x += size + gap;
                let name = user.as_ref().map_or_else(|| "?".to_string(), |u| crate::streamer::name(u).into_owned());
                if presence == Presence::Ringing {
                    paint_ringing(ui, &p, av.center(), size / 2.0);
                }
                paint_avatar(ui, av, user.as_ref().map(|u| u.avatar_or_default(256)), &name);
                if presence == Presence::Ringing {
                    // Not in the call yet: dimmed, as in Discord.
                    p.circle_filled(av.center(), size / 2.0 + 0.5, Color32::from_black_alpha(110));
                }
                let speaking = presence == Presence::InCall && self.is_speaking(*id);
                let s = if super::REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed) {
                    f32::from(u8::from(speaking))
                } else {
                    ui.ctx().animate_bool_with_time(egui::Id::new(("dm_call_speaking", id.0)), speaking, 0.12)
                };
                if s > 0.0 {
                    // Discord's speaking ring: 2 px of green, 2 px out from the avatar.
                    speaking_ring::circle(&p, av.center(), size / 2.0 + 2.0, 2.0, s);
                }
                if presence == Presence::InCall {
                    self.call_effects(ui, channel, *id, av, true, false);
                    let flags = self.store.voice_flags_in(channel, *id);
                    let (muted, deafened) = if is_me { (self.mic_off(), self.self_deaf) } else { (flags.muted, flags.deafened) };
                    if muted || deafened {
                        let badge = pos2(av.right() - 8.0, av.bottom() - 8.0);
                        p.circle_filled(badge, 12.0, Color32::BLACK);
                        p.circle_filled(badge, 10.0, Color32::from_rgb(0x2b, 0x2d, 0x31));
                        p.text(badge, Align2::CENTER_CENTER, if deafened { crate::style::icon::DEAFENED } else { MIC_OFF }, icon_font(11.0), Color32::from_rgb(0xf2, 0x3f, 0x43));
                    }
                }
                let resp = ui.interact(av, egui::Id::new(("dm_call_person", id.0)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                if let (true, Some(user)) = (resp.clicked(), user) {
                    open = Some((user.clone(), av.right_top()));
                }
                if resp.secondary_clicked() && (in_call || presence == Presence::InCall) {
                    menu = Some((*id, resp.interact_pointer_pos().unwrap_or(av.center())));
                }
                resp.on_hover_text(match presence {
                    Presence::InCall => name,
                    Presence::Ringing => crate::i18n::trf("{name} (ringing…)", &[("name", &name)]),
                });
            }
            // What the call is doing, under the faces.
            let status = if in_call && !connected {
                Some(crate::i18n::tr("Connecting…").to_string())
            } else if in_call && ringing.iter().any(|r| Some(*r) != me) && there.iter().filter(|u| Some(**u) != me).count() == 0 {
                Some(crate::i18n::tr("Calling…").to_string())
            } else if in_call {
                self.voice.as_ref().and_then(|v| v.connected_at).map(|at| elapsed(at.elapsed()))
            } else if me.is_some_and(|m| ringing.contains(&m)) {
                Some(crate::i18n::tr("Incoming Call…").to_string())
            } else {
                None
            };
            if let Some(status) = status {
                p.text(pos2(stage.center().x, stage.center().y + size / 2.0 + 22.0), Align2::CENTER_CENTER, status, FontId::proportional(13.0), rgba(255, 255, 255, 170));
            }
            if let Some((uid, at)) = menu {
                self.toggle_voice_menu(super::voice_menu::VoiceMenuKind::User(uid, channel), Rect::from_min_size(at, vec2(1.0, 1.0)));
            } else if let Some((user, at)) = open {
                self.open_profile(user, None, at + vec2(12.0, 0.0));
            }
        }
        let bar = Rect::from_min_max(pos2(area.left(), area.bottom() - 76.0), area.max);
        if in_call {
            self.call_controls(ui, &t, bar, false);
        } else {
            // Join Call (and Decline and Ignore while it rings you).
            let rings_me = me.is_some_and(|m| ringing.contains(&m)) && !self.dismissed_calls.contains(&channel);
            let bold = bold_font(14.0);
            let (w, h, gap) = (112.0, 38.0, 12.0);
            let total = if rings_me { w * 3.0 + gap * 2.0 } else { w };
            let join = Rect::from_min_size(pos2(bar.center().x - total / 2.0, bar.center().y - h / 2.0), vec2(w, h));
            let jr = ui.interact(join, egui::Id::new("dm_call_join"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().rect_filled(join, 8.0, if jr.hovered() { VOICE_GREEN.lerp_to_gamma(Color32::BLACK, 0.12) } else { VOICE_GREEN });
            ui.painter().text(join.center(), Align2::CENTER_CENTER, crate::i18n::tr("Join Call"), bold.clone(), Color32::WHITE);
            if jr.clicked() {
                self.accept_call(channel);
            }
            if rings_me {
                let red = Color32::from_rgb(210, 45, 57);
                let dec = Rect::from_min_size(pos2(join.right() + gap, join.top()), vec2(w, h));
                let dr = ui.interact(dec, egui::Id::new("dm_call_decline"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                ui.painter().rect_filled(dec, 8.0, if dr.hovered() { red.lerp_to_gamma(Color32::BLACK, 0.15) } else { red });
                ui.painter().text(dec.center(), Align2::CENTER_CENTER, crate::i18n::tr("Decline"), bold.clone(), Color32::WHITE);
                if dr.clicked() {
                    self.decline_call(channel);
                }
                let ignore = dec.translate(vec2(w + gap, 0.0));
                let ir = ui.interact(ignore, egui::Id::new("dm_call_ignore"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                ui.painter().rect_filled(ignore, 8.0, if ir.hovered() { rgba(255, 255, 255, 50) } else { rgba(255, 255, 255, 30) });
                ui.painter().text(ignore.center(), Align2::CENTER_CENTER, crate::i18n::tr("Ignore"), bold, Color32::WHITE);
                if ir.on_hover_text(crate::i18n::tr(IGNORE_HINT)).clicked() {
                    self.ignore_call(channel);
                }
            }
        }
        ui.painter().hline(area.x_range(), area.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
    }

    /// Discord's incoming call box: who is calling, "Incoming Call…", decline and accept, and
    /// RustCord's own "Ignore" under them. Shown over everything unless that DM (with its own
    /// call area) is what's open.
    pub fn incoming_call_ui(&mut self, ctx: &egui::Context) {
        let Some(channel) = self.incoming_call() else { return };
        if self.current_guild.is_none() && self.current_channel == Some(channel) && !self.friends_open {
            return;
        }
        let t = self.theme.clone();
        let chan = self.store.channels.get(&channel).cloned();
        let caller = chan.as_ref().and_then(|c| {
            // Whoever is in the call already; in a 1:1 DM, the other person.
            let there = self.store.voice.get(&channel).cloned().unwrap_or_default();
            c.recipients.iter().find(|u| there.contains(&u.id)).or(c.recipients.first()).cloned()
        });
        let name = chan.as_ref().map(|c| self.store.label(c)).unwrap_or_else(|| crate::i18n::tr("Unknown").into());
        let (mut accept, mut decline, mut ignore) = (false, false, false);
        egui::Area::new(egui::Id::new("incoming_call")).order(Order::Foreground).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            egui::Frame::none()
                .fill(t.bg_floating)
                .rounding(12.0)
                .stroke(Stroke::new(1.0_f32, t.border_subtle))
                .shadow(egui::epaint::Shadow { offset: vec2(0.0, 8.0), blur: 28.0, spread: 0.0, color: Color32::from_black_alpha(140) })
                .show(ui, |ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(232.0, 314.0), Sense::hover());
                    let p = ui.painter_at(rect);
                    let av = Rect::from_center_size(pos2(rect.center().x, rect.top() + 80.0), vec2(80.0, 80.0));
                    paint_ringing(ui, &p, av.center(), 40.0);
                    paint_avatar(ui, av, caller.as_ref().map(|u| u.avatar_or_default(256)), &name);
                    let clip = ui.painter_at(rect.shrink2(vec2(12.0, 0.0)));
                    let w = clip.layout_no_wrap(name.clone(), bold_font(20.0), t.header_primary).size().x.min(rect.width() - 24.0);
                    paint_text_emoji(ui, &clip, pos2(rect.center().x - w / 2.0, av.bottom() + 34.0), &name, bold_font(20.0), t.header_primary);
                    p.text(pos2(rect.center().x, av.bottom() + 60.0), Align2::CENTER_CENTER, crate::i18n::tr("Incoming Call…"), FontId::proportional(14.0), t.text_muted);
                    let y = rect.bottom() - 76.0;
                    let red = Color32::from_rgb(210, 45, 57);
                    let no = Rect::from_center_size(pos2(rect.center().x - 40.0, y), vec2(56.0, 56.0));
                    let yes = Rect::from_center_size(pos2(rect.center().x + 40.0, y), vec2(56.0, 56.0));
                    let nr = ui.interact(no, egui::Id::new("incoming_call_decline"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    let yr = ui.interact(yes, egui::Id::new("incoming_call_accept"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    p.circle_filled(no.center(), 28.0, if nr.hovered() { red.lerp_to_gamma(Color32::BLACK, 0.15) } else { red });
                    p.text(no.center(), Align2::CENTER_CENTER, crate::style::icon::CLOSE, icon_font(20.0), Color32::WHITE);
                    p.circle_filled(yes.center(), 28.0, if yr.hovered() { VOICE_GREEN.lerp_to_gamma(Color32::BLACK, 0.12) } else { VOICE_GREEN });
                    p.text(yes.center(), Align2::CENTER_CENTER, crate::style::icon::PHONE_CALL, icon_font(24.0), Color32::WHITE);
                    decline = nr.on_hover_text(crate::i18n::tr("Decline")).clicked();
                    accept = yr.on_hover_text(crate::i18n::tr("Join Call")).clicked();
                    let label = |color| p.layout_no_wrap(crate::i18n::tr("Ignore").into(), FontId::proportional(14.0), color);
                    let link = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - 24.0), label(t.text_muted).size() + vec2(24.0, 12.0));
                    let ir = ui.interact(link, egui::Id::new("incoming_call_ignore"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    let text = label(if ir.hovered() { t.header_primary } else { t.text_muted });
                    p.galley(link.center() - text.size() / 2.0, text, t.text_muted);
                    ignore = ir.on_hover_text(crate::i18n::tr(IGNORE_HINT)).clicked();
                });
        });
        // Discord's Esc declines (and Ctrl + Enter answers, in shortcuts.rs).
        decline |= ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if accept {
            self.accept_call(channel);
        } else if decline {
            self.decline_call(channel);
        } else if ignore {
            self.ignore_call(channel);
        }
    }
}
