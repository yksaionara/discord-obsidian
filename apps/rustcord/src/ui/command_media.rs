//! What "/gif" and "/sticker" find for the text typed, in the list above the
//! message box, as in Discord's web client: GIFs side by side in a row that
//! scrolls, stickers one under the other (`slash.rs` draws those). A click or
//! Enter sends one; Tab puts a GIF's link into the message box instead.

use super::expression::{tile_frame, StickerHit, Tile};
use crate::app::RustCord;
use crate::features::{CommandDraft, CommandPick};
use crate::style::{icon, icon_font, medium};
use discord::model::{Gif, Id};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Order, Rect, Sense, Ui};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Discord waits this long after the last letter before it asks.
const PAUSE: Duration = Duration::from_millis(300);
/// The stickers it lists at most.
const STICKERS: usize = 8;
/// A GIF is this high, with this much around it (what lights up when it's
/// the highlighted one).
const PICTURE: f32 = 150.0;
const AROUND: f32 = 8.0;
/// The list's title, as `slash.rs` spaces it.
const TITLE: f32 = 42.7;
const ANSWERS: &str = "command:gifs:";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Media {
    Gif,
    Sticker,
}

/// What was picked from the list.
#[derive(Clone, Debug, PartialEq)]
pub enum MediaPick {
    /// `insert`: its link goes into the message box (Tab) rather than out.
    Gif { url: String, insert: bool },
    Sticker(Id),
}

/// What /gif and /sticker have found.
#[derive(Default)]
pub struct CommandMedia {
    query: String,
    /// When the text last changed, until it has been asked about.
    changed: Option<Instant>,
    /// The answers so far: a text typed again shows its GIFs at once.
    found: HashMap<String, Result<Vec<Gif>, String>>,
    /// The pictures shown (their frames are let go with the row) and the
    /// frame they were last drawn in.
    shown: HashSet<String>,
    drawn: u64,
    /// How far the row is scrolled, and where to.
    at: f32,
    to: f32,
    /// The stickers for a channel and text.
    stickers: Option<(Id, String, Vec<StickerHit>)>,
}

/// The command and the text in it, if `d` is one of the two with some typed.
pub(super) fn asked(d: &CommandDraft) -> Option<(Media, &str)> {
    if d.cmd["builtin"].as_bool() != Some(true) {
        return None;
    }
    let media = match d.cmd["name"].as_str()? {
        "gif" => Media::Gif,
        "sticker" => Media::Sticker,
        _ => return None,
    };
    let text = d.options.iter().find(|o| o.name == "query")?.text.trim();
    (!text.is_empty()).then_some((media, text))
}

/// Where the row has to be scrolled to so that `cell` (its left and right
/// side) is in view, `width` of the row showing from `at`.
fn into_view(at: f32, width: f32, cell: (f32, f32)) -> f32 {
    if cell.0 - AROUND < at {
        cell.0 - AROUND
    } else if cell.1 + AROUND > at + width {
        cell.1 + AROUND - width
    } else {
        at
    }
}

impl RustCord {
    /// The stickers for /sticker (Discord's order, eight at most).
    pub(super) fn command_stickers(&mut self, ch: Id, query: &str) -> Vec<StickerHit> {
        self.ask_sticker_packs();
        if !matches!(&self.compose.command_media.stickers, Some((c, q, _)) if *c == ch && q == query) {
            let mut hits = self.sticker_matches(ch, query);
            hits.truncate(STICKERS);
            // (Discord's own packs may still be on their way.)
            if self.sticker_packs().is_empty() {
                return hits;
            }
            self.compose.command_media.stickers = Some((ch, query.to_string(), hits));
        }
        self.compose.command_media.stickers.as_ref().map(|s| s.2.clone()).unwrap_or_default()
    }

    /// Asks for `query`'s GIFs once the typing rests.
    fn command_gifs_tick(&mut self, query: &str) {
        let m = &mut self.compose.command_media;
        if m.query != query {
            m.query = query.to_string();
            m.changed = Some(Instant::now());
            (m.at, m.to) = (0.0, 0.0);
        }
        let tag = format!("{ANSWERS}{query}");
        if let Some(answer) = self.api_take(&tag) {
            let gifs = answer.map(|v| {
                v.as_array().into_iter().flatten().filter_map(|g| serde_json::from_value::<Gif>(g.clone()).ok()).filter(|g| !g.url.is_empty() && !g.animated().is_empty()).collect()
            });
            self.compose.command_media.found.insert(query.to_string(), gifs);
        }
        let m = &mut self.compose.command_media;
        let Some(changed) = m.changed else { return };
        if let Some(left) = PAUSE.checked_sub(changed.elapsed()).filter(|left| !left.is_zero()) {
            self.ctx.request_repaint_after(left);
            return;
        }
        m.changed = None;
        if !matches!(m.found.get(query), Some(Ok(_))) {
            m.found.remove(query);
            self.api_get_once(&tag, discord::http::gif_command_path(query));
        }
    }

    /// The row of GIFs above the message box while /gif is filled in.
    pub(super) fn command_gifs(&mut self, ui: &mut Ui, query: &str, pick: &mut CommandPick) {
        self.command_gifs_tick(query);
        let Some((_, composer)) = self.compose.composer_rect else { return };
        let bar = self.compose.command_bar_rect.unwrap_or(composer);
        let found = self.compose.command_media.found.get(query);
        let tiles: Vec<Tile> = found.and_then(|f| f.as_ref().ok()).into_iter().flatten().map(Tile::from_gif).collect();
        let note = match found {
            None => None,
            Some(Err(e)) => Some(e.clone()),
            Some(Ok(_)) => Some(crate::i18n::tr("No GIFs found. Try another search.").to_string()),
        }
        .filter(|_| tiles.is_empty());
        let height = match (tiles.is_empty(), &note) {
            (true, None) => 48.0,
            (true, Some(_)) => TITLE + 36.0,
            _ => TITLE + PICTURE + 2.0 * AROUND + 8.0,
        };
        let rect = Rect::from_min_max(pos2(composer.left() + 8.0, bar.top() - 8.0 - height), pos2(composer.right() - 16.0, bar.top() - 8.0));

        // Which one is highlighted: the first, as Discord starts, then the
        // arrow keys.
        pick.rows = tiles.len();
        pick.list = Some(rect);
        let moved = std::mem::take(&mut pick.nav);
        let sel = (!tiles.is_empty()).then(|| (pick.sel.unwrap_or(0) as i64 + moved as i64).rem_euclid(tiles.len() as i64) as usize);
        pick.sel = sel;
        let mut chosen = std::mem::take(&mut pick.pick).then_some(sel).flatten().map(|i| (i, pick.insert));

        // Where each one is in the row, 150 px high and as wide as it is.
        let mut x = AROUND;
        let cells: Vec<(f32, f32)> = tiles
            .iter()
            .map(|g| {
                let wide = if g.w > 0.0 && g.h > 0.0 { PICTURE * (g.w / g.h).clamp(0.2, 5.0) } else { PICTURE };
                let cell = (x, x + wide.round() + 2.0 * AROUND);
                x = cell.1;
                cell
            })
            .collect();
        let end = (x + AROUND - rect.width()).max(0.0);
        let m = &mut self.compose.command_media;
        if moved != 0 {
            if let Some(cell) = sel.map(|i| cells[i]) {
                m.to = into_view(m.to, rect.width(), cell);
            }
        }

        let t = self.theme.clone();
        let still = !super::animating();
        let m = &mut self.compose.command_media;
        m.drawn = ui.ctx().cumulative_pass_nr();
        let mut played = Vec::new();
        let mut hovered = None;
        egui::Area::new(egui::Id::new("command_gifs")).order(Order::Foreground).fixed_pos(rect.min).show(ui.ctx(), |ui| {
            ui.expand_to_include_rect(rect);
            super::slash::list_card(ui.painter(), rect, &t);
            ui.interact(rect, egui::Id::new("command_gifs_bg"), Sense::click());
            let p = ui.painter().with_clip_rect(rect);
            if tiles.is_empty() && note.is_none() {
                ui.put(Rect::from_center_size(rect.center(), vec2(28.0, 28.0)), egui::Spinner::new().size(28.0));
                return;
            }
            let title = crate::i18n::trf("{command} content matching {query}", &[("command", &"Gif"), ("query", &query)]);
            p.text(pos2(rect.left() + 8.0, rect.top() + 21.3), Align2::LEFT_CENTER, title, medium(14.0), t.header_secondary);
            if let Some(note) = &note {
                p.text(pos2(rect.left() + 16.0, rect.top() + TITLE + 10.0), Align2::LEFT_CENTER, note, medium(14.0), t.text_muted);
                return;
            }
            // The wheel moves the row at once; the keys and the buttons in a
            // glide.
            let row = Rect::from_min_max(pos2(rect.left(), rect.top() + TITLE), rect.max);
            let over = ui.rect_contains_pointer(row);
            let (wheel, dt) = ui.input(|i| (i.smooth_scroll_delta, i.stable_dt.min(0.05)));
            if over && wheel != egui::Vec2::ZERO {
                m.to -= wheel.x + wheel.y;
                m.at = m.to;
            }
            m.to = m.to.clamp(0.0, end);
            m.at = m.at.clamp(0.0, end);
            if still || (m.to - m.at).abs() < 0.5 {
                m.at = m.to;
            } else {
                m.at += (m.to - m.at) * (1.0 - (-16.0 * dt).exp());
                ui.ctx().request_repaint();
            }
            let gliding = over && wheel != egui::Vec2::ZERO || m.at != m.to;
            ui.set_clip_rect(rect.shrink(1.0));
            for (i, (tile, cell)) in tiles.iter().zip(&cells).enumerate() {
                let r = Rect::from_min_max(pos2(row.left() + cell.0 - m.at, row.top()), pos2(row.left() + cell.1 - m.at, row.top() + PICTURE + 2.0 * AROUND));
                if !r.intersects(row) {
                    continue;
                }
                let resp = ui.interact(r.intersect(row), egui::Id::new(("command_gif", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                super::a11y(&resp, egui::WidgetType::Button, "GIF");
                if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                    hovered = Some(i);
                }
                if resp.clicked() {
                    chosen = Some((i, false));
                }
                if sel == Some(i) {
                    ui.painter().rect_filled(r, 3.0, t.bg_hover);
                }
                let picture = r.shrink(AROUND);
                ui.painter().rect_filled(picture, 0.0, t.bg_secondary_alt);
                played.push(tile.still.clone());
                // (In High Performance Mode only the one under the pointer.)
                let pointed_at = if still { resp.hovered() } else { sel == Some(i) };
                let frame = if super::gif_plays_now(pointed_at) { tile_frame(ui, picture, &tile.moving, gliding, &mut played) } else { None };
                egui::Image::new(frame.unwrap_or_else(|| tile.still.clone())).show_loading_spinner(false).paint_at(ui, picture);
            }
            // A button at each side that has more.
            let by = rect.width() * 0.8;
            let sides = [
                ("command_gifs_back", row.left() + 24.0, m.at > 1.0, icon::CHEVRON_SMALL_LEFT, "Previous", -by),
                ("command_gifs_on", row.right() - 24.0, m.at < end - 1.0, icon::CHEVRON_SMALL_RIGHT, "Next", by),
            ];
            for (id, x, more, glyph, name, step) in sides {
                let id = egui::Id::new(id);
                let k = if still { f32::from(u8::from(more)) } else { ui.ctx().animate_bool_with_time(id.with("shown"), more, 0.15) };
                if k <= 0.0 {
                    continue;
                }
                let b = Rect::from_center_size(pos2(x, row.top() + AROUND + PICTURE / 2.0), vec2(32.0, 32.0));
                let resp = ui.interact(b, id, if more { Sense::click() } else { Sense::hover() }).on_hover_cursor(CursorIcon::PointingHand);
                super::a11y(&resp, egui::WidgetType::Button, crate::i18n::tr(name));
                ui.painter().rect_filled(b, 8.0, Color32::from_black_alpha(if resp.hovered() { 220 } else { 170 }).gamma_multiply(k));
                ui.painter().text(b.center(), Align2::CENTER_CENTER, glyph, icon_font(18.0), Color32::WHITE.gamma_multiply(k));
                if resp.clicked() {
                    m.to = (m.to + step).clamp(0.0, end);
                    chosen = None;
                    ui.ctx().request_repaint();
                }
            }
        });
        m.shown.extend(played);
        if hovered.is_some() {
            pick.sel = hovered;
        }
        if let Some((i, insert)) = chosen {
            pick.done = tiles.get(i).map(|g| MediaPick::Gif { url: g.send.clone(), insert });
        }
    }

    /// The Send button, or Enter while the list isn't there: the highlighted
    /// result goes, if there is one. False when the command in the box is
    /// another (or has no text yet, which its own check complains about).
    pub(super) fn submit_command_media(&mut self, ch: Id) -> bool {
        let Some(d) = self.compose.command.as_ref().filter(|d| d.channel == ch) else { return false };
        let Some((media, query)) = asked(d) else { return false };
        let query = query.to_string();
        let i = self.compose.command_pick.sel.unwrap_or(0);
        let done = match media {
            Media::Gif => self.compose.command_media.found.get(&query).and_then(|f| f.as_ref().ok()?.get(i)).map(|g| MediaPick::Gif { url: g.url.clone(), insert: false }),
            Media::Sticker => self.command_stickers(ch, &query).get(i).map(|s| MediaPick::Sticker(s.id)),
        };
        if let Some(done) = done.filter(|done| self.command_media_may_go(ch, done)) {
            if let Some(d) = self.compose.command.take() {
                self.command_media_done(&d, done);
            }
        }
        true
    }

    /// Whether what was picked goes now. While slowmode makes you wait, the
    /// command stays in the message box.
    pub(super) fn command_media_may_go(&mut self, ch: Id, picked: &MediaPick) -> bool {
        matches!(picked, MediaPick::Gif { insert: true, .. }) || self.schedules(ch) || !self.slowmode_holds(ch)
    }

    /// Sends what was picked, and the command is over. The other way round for
    /// a link that goes into the message box: that is what comes back.
    pub(super) fn command_media_done(&mut self, d: &CommandDraft, done: MediaPick) -> Option<String> {
        let ch = d.channel;
        let mut text = None;
        match done {
            MediaPick::Gif { url, insert: true } => {
                let composer = egui::Id::new(("composer", ch.0));
                let mut st = egui::TextEdit::load_state(&self.ctx, composer).unwrap_or_default();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(url.chars().count()))));
                st.store(&self.ctx, composer);
                text = Some(url);
            }
            MediaPick::Gif { url, .. } => self.send_picked(ch, url),
            MediaPick::Sticker(id) => self.send_sticker(ch, id),
        }
        self.track_command(&d.cmd, &d.path, ch);
        self.compose.command_auto = Default::default();
        self.compose.command_pick = Default::default();
        self.compose.focus_composer = true;
        text
    }

    /// Lets the pictures go once the row is gone, and the answers with the
    /// command. Runs after the chat, every frame.
    pub(super) fn command_media_tidy(&mut self, ctx: &egui::Context) {
        let over = self.compose.command.is_none();
        let m = &mut self.compose.command_media;
        if (over || m.drawn != ctx.cumulative_pass_nr()) && !m.shown.is_empty() {
            for uri in m.shown.drain() {
                ctx.forget_image(&uri);
            }
            crate::diagnostics::release_unused_memory();
        }
        if over && (!m.found.is_empty() || !m.query.is_empty() || m.stickers.is_some()) {
            *m = CommandMedia::default();
            self.api_results.retain(|tag, _| !tag.starts_with(ANSWERS));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::CommandOption;
    use serde_json::json;

    fn draft(name: &str, builtin: bool, text: &str) -> CommandDraft {
        CommandDraft {
            channel: Id(1),
            cmd: json!({ "name": name, "builtin": builtin }),
            app_name: String::new(),
            app_icon: None,
            path: Vec::new(),
            options: vec![CommandOption { name: "query".into(), text: text.into(), ..Default::default() }],
            tail: String::new(),
            at: Some(0),
            focus: None,
            error: None,
        }
    }

    #[test]
    fn only_the_two_commands_with_some_text_find_pictures() {
        assert_eq!(asked(&draft("gif", true, " crab ")), Some((Media::Gif, "crab")));
        assert_eq!(asked(&draft("sticker", true, "cat")), Some((Media::Sticker, "cat")));
        assert_eq!(asked(&draft("gif", true, "  ")), None);
        assert_eq!(asked(&draft("shrug", true, "crab")), None);
        // An app's own /gif is the app's business.
        assert_eq!(asked(&draft("gif", false, "crab")), None);
    }

    #[test]
    fn the_row_scrolls_only_as_far_as_the_highlighted_gif_needs() {
        // In view already.
        assert_eq!(into_view(100.0, 400.0, (120.0, 300.0)), 100.0);
        // Past the right side, and back past the left one.
        assert_eq!(into_view(0.0, 400.0, (350.0, 600.0)), 608.0 - 400.0);
        assert_eq!(into_view(500.0, 400.0, (350.0, 600.0)), 342.0);
        assert_eq!(into_view(200.0, 400.0, (8.0, 200.0)), 0.0);
    }
}
