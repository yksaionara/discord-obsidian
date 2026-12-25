//! Spotify links in chat, shown as Discord shows them: Spotify's own player
//! (`open.spotify.com/embed/…`) in the colours Spotify picked for the cover,
//! with the title, the artist, and an album's, playlist's or artist's tracks.
//!
//! Discord loads that player for every Spotify link on screen. RustCord draws
//! it natively instead, from the facts on the player's page (its
//! `__NEXT_DATA__`): the page is fetched once per link, without its scripts,
//! pictures or sound. Pressing play loads the real player in the card's
//! place, so a link costs one small download until you listen to it.
//! High Performance Mode skips the download (the plain card shows instead).

use super::chat::UiAction;
use crate::app::RustCord;
use crate::style::bold_font;
use discord::model::Embed;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Rounding, Sense, Stroke, Ui};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// What a Spotify player page says about its link.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    pub title: String,
    /// The artists (a track), the owner (a playlist or an album), "Top
    /// tracks" (an artist) or the show (an episode).
    pub subtitle: String,
    pub explicit: bool,
    /// An artist's page: "Follow" where the others have "Save on Spotify".
    pub artist: bool,
    pub colors: Option<Colors>,
    pub tracks: Vec<Track>,
}

/// The colours Spotify picked for the cover.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub background: Color32,
    /// Under the track list.
    pub tinted: Color32,
    pub text: Color32,
    pub subdued: Color32,
}

/// Spotify's own colours, for a page without any (and until it's here).
const PLAIN: Colors = Colors {
    background: Color32::from_rgb(0x28, 0x28, 0x28),
    tinted: Color32::from_rgb(0x1f, 0x1f, 0x1f),
    text: Color32::WHITE,
    subdued: Color32::from_rgb(0xb3, 0xb3, 0xb3),
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub title: String,
    pub subtitle: String,
    pub duration_ms: u64,
    pub explicit: bool,
}

/// The most tracks kept from a page (a playlist's page lists 50).
const TRACKS: usize = 50;

/// The player page's facts, from its `__NEXT_DATA__` script.
pub fn parse(html: &str) -> Result<Details, String> {
    const START: &str = r#"<script id="__NEXT_DATA__" type="application/json">"#;
    let at = html.find(START).ok_or("no player data on the page")? + START.len();
    let end = html[at..].find("</script>").ok_or("the player data is cut off")? + at;
    let data: Value = serde_json::from_str(&html[at..end]).map_err(|e| e.to_string())?;
    let e = &data["props"]["pageProps"]["state"]["data"]["entity"];
    // (Spotify puts no-break spaces between artists.)
    let text = |v: &Value| v.as_str().map(|s| s.replace('\u{a0}', " "));
    let title = text(&e["title"]).or_else(|| text(&e["name"])).ok_or("no title on the page")?;
    let subtitle = text(&e["subtitle"]).unwrap_or_else(|| {
        let artists = e["artists"].as_array().into_iter().flatten().filter_map(|a| text(&a["name"]));
        artists.collect::<Vec<_>>().join(", ")
    });
    let color = |key: &str| {
        let c = &e["visualIdentity"][key];
        let part = |k: &str| c[k].as_u64().and_then(|v| u8::try_from(v).ok());
        Some(Color32::from_rgb(part("red")?, part("green")?, part("blue")?))
    };
    let colors = (|| Some(Colors { background: color("backgroundBase")?, tinted: color("backgroundTintedBase")?, text: color("textBase")?, subdued: color("textSubdued")? }))();
    let tracks = e["trackList"].as_array().into_iter().flatten().take(TRACKS);
    let tracks = tracks
        .filter_map(|t| {
            Some(Track {
                title: text(&t["title"])?,
                subtitle: text(&t["subtitle"]).unwrap_or_default(),
                duration_ms: t["duration"].as_u64().unwrap_or(0),
                explicit: t["isExplicit"].as_bool().unwrap_or(false),
            })
        })
        .collect();
    Ok(Details { title, subtitle, explicit: e["isExplicit"].as_bool().unwrap_or(false), artist: e["type"] == "artist", colors, tracks })
}

enum Page {
    Pending,
    Ready(Arc<Details>),
    Failed,
}

/// Player pages fetched this session, by player address.
#[derive(Default)]
pub struct SpotifyPages {
    pages: HashMap<String, Page>,
    /// The ones that arrived, oldest first.
    order: VecDeque<String>,
}

/// Pages kept (a few KB each).
const KEPT: usize = 64;

impl SpotifyPages {
    /// Whether `src` needs fetching (and remember that it's on its way).
    pub fn want(&mut self, src: &str) -> bool {
        if self.pages.contains_key(src) {
            return false;
        }
        self.pages.insert(src.to_string(), Page::Pending);
        true
    }

    pub fn finish(&mut self, src: String, result: Result<Details, String>) {
        let page = match result {
            Ok(d) => Page::Ready(Arc::new(d)),
            Err(e) => {
                log::info!("spotify: no player page for a link: {e}");
                Page::Failed
            }
        };
        self.pages.insert(src.clone(), page);
        self.order.push_back(src);
        while self.order.len() > KEPT {
            if let Some(old) = self.order.pop_front() {
                self.pages.remove(&old);
            }
        }
    }
}

/// `text` on one line from `left_center`, cut with "…" past `max_w`;
/// returns its width.
fn line(ui: &Ui, painter: &egui::Painter, left_center: Pos2, text: &str, font: FontId, color: Color32, max_w: f32) -> f32 {
    if max_w < 8.0 || text.is_empty() {
        return 0.0;
    }
    let mut job = egui::text::LayoutJob::single_section(text.to_string(), egui::TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping { max_width: max_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = ui.fonts(|f| f.layout_job(job));
    let size = galley.size();
    painter.galley(pos2(left_center.x, left_center.y - size.y / 2.0), galley, color);
    size.x
}

/// A track's length as Spotify writes it ("03:18").
fn duration(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}", s / 60, s % 60)
}

/// Spotify's "E" for explicit before `left_center`; returns the room it takes.
fn explicit_badge(painter: &egui::Painter, left_center: Pos2, c: &Colors) -> f32 {
    let r = Rect::from_min_size(pos2(left_center.x, left_center.y - 6.5), vec2(13.0, 13.0));
    painter.rect_filled(r, 2.0, c.subdued);
    painter.text(r.center(), Align2::CENTER_CENTER, "E", bold_font(9.0), c.background);
    r.width() + 4.0
}

/// One of the player's tags ("Preview", the track's "E") at `min`, in the
/// cover's darker colour; returns its width.
fn tag(ui: &Ui, painter: &egui::Painter, min: Pos2, text: &str, min_w: f32, c: &Colors) -> f32 {
    let galley = ui.fonts(|f| f.layout_no_wrap(text.to_string(), bold_font(10.0), c.text));
    let r = Rect::from_min_size(min, vec2((galley.size().x + 12.0).max(min_w), 16.0));
    painter.rect_filled(r, 2.0, c.tinted);
    painter.galley(r.center() - galley.size() / 2.0, galley, c.text);
    r.width()
}

/// The "Preview" tag (a 30-second preview plays without a Spotify sign-in);
/// returns its width.
fn preview_badge(ui: &Ui, painter: &egui::Painter, min: Pos2, c: &Colors) -> f32 {
    tag(ui, painter, min, crate::i18n::tr("Preview"), 0.0, c)
}

/// The round white play button, its triangle cut out of it.
fn play_button(painter: &egui::Painter, c: Pos2, radius: f32, hovered: bool, colors: &Colors) {
    painter.circle_filled(c, if hovered { radius * 1.04 } else { radius }, Color32::WHITE);
    super::embeds::play_triangle(painter, c + vec2(radius * 0.04, 0.0), radius * 1.1, colors.background);
}

/// Spotify's "…" (more).
fn dots(painter: &egui::Painter, c: Pos2, color: Color32) {
    for dx in [-6.0, 0.0, 6.0] {
        painter.circle_filled(c + vec2(dx, 0.0), 1.6, color);
    }
}

/// The ⊕ of "Save on Spotify".
fn add_icon(painter: &egui::Painter, c: Pos2, radius: f32, color: Color32) {
    painter.circle_stroke(c, radius, Stroke::new(1.5_f32, color));
    let arm = radius * 0.5;
    painter.line_segment([c - vec2(arm, 0.0), c + vec2(arm, 0.0)], Stroke::new(1.5_f32, color));
    painter.line_segment([c - vec2(0.0, arm), c + vec2(0.0, arm)], Stroke::new(1.5_f32, color));
}

fn icon(ui: &Ui, key: &str, svg: &'static [u8], center: Pos2, size: f32) {
    egui::Image::new(super::add_server::tinted_svg(key, svg, Color32::WHITE)).paint_at(ui, Rect::from_center_size(center, vec2(size, size)));
}

impl RustCord {
    /// A Spotify link's player as Spotify draws it, in `rect` (the size
    /// Discord gives the player: 80 a track, 232 an episode, 352 a list).
    /// `None` when there's nothing to draw it from (the page failed, or High
    /// Performance Mode): the plain card shows then. Otherwise whether a link
    /// button (the logo, Save / Follow) was clicked, and the background the
    /// real player should load on.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spotify_player_card(&self, ui: &mut Ui, rect: Rect, key: crate::embed_view::Key, e: &Embed, cover: &dyn Fn(f32) -> Option<String>, src: &str, actions: &mut Vec<UiAction>) -> Option<(bool, Color32)> {
        if super::high_performance() {
            return None;
        }
        let details = match self.spotify_pages.pages.get(src) {
            Some(Page::Failed) => return None,
            Some(Page::Ready(d)) => d.clone(),
            pending => {
                if pending.is_none() {
                    actions.push(UiAction::FetchSpotifyPage(src.to_string()));
                }
                // Until the page is here: what Discord knows of the link
                // ("Rick Astley · Whenever You Need Somebody · Song · 1987").
                let subtitle = e.description.as_deref().and_then(|d| d.split(" · ").next()).unwrap_or("").to_string();
                Arc::new(Details { title: e.title.clone().unwrap_or_default(), subtitle, ..Default::default() })
            }
        };
        let c = details.colors.unwrap_or(PLAIN);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 12.0, c.background);
        let (o, right) = (rect.min, rect.right());
        let over = |r: Rect| eframe::pointer_over(ui, r);
        let art = |size: f32, at: Pos2, rounding: f32| {
            let r = Rect::from_min_size(at, vec2(size, size));
            painter.rect_filled(r, rounding, crate::style::rgba(255, 255, 255, 20));
            if let Some(uri) = cover(size) {
                super::paint_cover(ui, r, &uri, Rounding::same(rounding));
            }
        };
        // Spotify's logo (top right) opens the link.
        let logo_at = |c: Pos2, size: f32| {
            let r = Rect::from_center_size(c, vec2(size, size));
            let resp = ui.interact(r, ui.id().with(("spotify_logo", key)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            icon(ui, "spotify-logo", super::spotify_player::SPOTIFY, c, size);
            resp.on_hover_text(crate::i18n::tr("Open in Spotify")).clicked()
        };
        let mut link = false;
        let h = rect.height();
        if h <= 100.0 {
            // A track: cover, title, artist, and the buttons on the right.
            art(64.0, o + vec2(8.0, 8.0), 4.0);
            link |= logo_at(pos2(right - 16.0, o.y + 16.0), 20.0);
            let x = o.x + if rect.width() >= 360.0 { 88.0 } else { 80.0 };
            line(ui, &painter, pos2(x, o.y + 22.0), &details.title, bold_font(14.0), c.text, right - 36.0 - x);
            line(ui, &painter, pos2(x, o.y + 40.0), &details.subtitle, FontId::proportional(13.0), c.subdued, right - 16.0 - x);
            // (The player's "E" is a tag after "Preview".)
            let w = preview_badge(ui, &painter, pos2(x, o.y + 56.0), &c);
            if details.explicit {
                tag(ui, &painter, pos2(x + w + 4.0, o.y + 56.0), "E", 15.0, &c);
            }
            let play = pos2(right - 27.0, o.y + 56.0);
            play_button(&painter, play, 16.0, over(Rect::from_center_size(play, vec2(32.0, 32.0))), &c);
            dots(&painter, pos2(right - 70.0, o.y + 58.0), c.text);
            let add = pos2(right - 108.0, o.y + 58.0);
            add_icon(&painter, add, 10.0, c.text);
            let add_resp = ui.interact(Rect::from_center_size(add, vec2(24.0, 24.0)), ui.id().with(("spotify_save", key)), Sense::click());
            link |= add_resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(crate::i18n::tr("Save on Spotify")).clicked();
        } else if h <= 260.0 {
            // An episode: a big cover, its title and show, Save on Spotify.
            art(160.0, o + vec2(16.0, 16.0), 8.0);
            link |= logo_at(pos2(right - 28.0, o.y + 28.0), 24.0);
            let x = o.x + 192.0;
            line(ui, &painter, pos2(x, o.y + 81.0), &details.title, bold_font(22.0), c.text, right - 16.0 - x);
            preview_badge(ui, &painter, pos2(x, o.y + 105.0), &c);
            line(ui, &painter, pos2(x + 54.0, o.y + 113.0), &details.subtitle, FontId::proportional(12.0), c.subdued, right - 16.0 - x - 54.0);
            link |= self.save_button(ui, &painter, pos2(x, o.y + 146.0), key, &c);
            play_button(&painter, pos2(right - 34.0, o.y + 199.0), 15.0, over(Rect::from_center_size(pos2(right - 34.0, o.y + 199.0), vec2(30.0, 30.0))), &c);
            dots(&painter, pos2(right - 80.0, o.y + 199.0), c.text);
        } else {
            // An album, playlist or artist: the header, then the tracks.
            const HEAD: f32 = 200.0;
            const ROW: f32 = 51.0;
            let list = Rect::from_min_max(pos2(o.x, o.y + HEAD), rect.max);
            painter.rect_filled(list, Rounding { nw: 0.0, ne: 0.0, sw: 12.0, se: 12.0 }, c.tinted);
            art(112.0, o + vec2(16.0, 16.0), 8.0);
            link |= logo_at(pos2(right - 28.0, o.y + 27.0), 24.0);
            let x = o.x + 144.0;
            line(ui, &painter, pos2(x, o.y + 62.0), &details.title, bold_font(24.0), c.text, right - 16.0 - x);
            line(ui, &painter, pos2(x, o.y + 91.0), &details.subtitle, FontId::proportional(14.0), c.subdued, right - 16.0 - x);
            if details.artist {
                let r = Rect::from_min_size(pos2(x, o.y + 108.0), vec2(77.0, 25.0));
                painter.rect_stroke(r, 4.0, Stroke::new(1.0_f32, c.subdued));
                painter.text(r.center(), Align2::CENTER_CENTER, crate::i18n::tr("Follow"), bold_font(14.0), c.text);
                let resp = ui.interact(r, ui.id().with(("spotify_follow", key)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                link |= resp.clicked();
            } else {
                link |= self.save_button(ui, &painter, pos2(x, o.y + 121.0), key, &c);
            }
            preview_badge(ui, &painter, o + vec2(16.0, 168.0), &c);
            icon(ui, "spotify-previous", super::spotify_player::PREVIOUS, pos2(right - 160.0, o.y + 166.0), 16.0);
            icon(ui, "spotify-next", super::spotify_player::NEXT, pos2(right - 128.0, o.y + 166.0), 16.0);
            dots(&painter, pos2(right - 93.0, o.y + 166.0), c.text);
            let play = pos2(right - 40.0, o.y + 162.0);
            play_button(&painter, play, 22.0, over(Rect::from_center_size(play, vec2(44.0, 44.0))), &c);
            // The tracks scroll inside the card, as in Spotify's player.
            if !details.tracks.is_empty() {
                let inner = Rect::from_min_max(pos2(list.left(), list.top() + 8.0), pos2(list.right(), list.bottom() - 4.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
                child.set_clip_rect(inner.intersect(ui.clip_rect()));
                child.spacing_mut().item_spacing = vec2(0.0, 0.0);
                super::scroll::vertical().id_salt(("spotify_tracks", key)).auto_shrink([false, false]).show_rows(&mut child, ROW, details.tracks.len(), |ui, range| {
                    for i in range {
                        let t = &details.tracks[i];
                        let (row, _) = ui.allocate_exact_size(vec2(inner.width(), ROW), Sense::hover());
                        let p = ui.painter();
                        if eframe::pointer_over(ui, row) {
                            p.rect_filled(row.shrink2(vec2(8.0, 0.0)), 4.0, crate::style::rgba(255, 255, 255, 18));
                        }
                        p.text(pos2(row.left() + 28.0, row.top() + 26.0), Align2::CENTER_CENTER, (i + 1).to_string(), FontId::proportional(14.0), c.subdued);
                        let time = duration(t.duration_ms);
                        let time_w = ui.fonts(|f| f.layout_no_wrap(time.clone(), FontId::proportional(14.0), c.text).size().x);
                        p.text(pos2(row.right() - 24.0, row.top() + 26.0), Align2::RIGHT_CENTER, time, FontId::proportional(14.0), c.text);
                        let x = row.left() + 40.0;
                        let max_w = row.right() - 40.0 - time_w - x;
                        line(ui, p, pos2(x, row.top() + 19.0), &t.title, FontId::proportional(14.0), c.text, max_w);
                        let badge = if t.explicit { explicit_badge(p, pos2(x, row.top() + 36.0), &c) } else { 0.0 };
                        line(ui, p, pos2(x + badge, row.top() + 36.0), &t.subtitle, FontId::proportional(12.0), c.subdued, max_w - badge);
                    }
                });
            }
        }
        Some((link, c.background))
    }

    /// "⊕ Save on Spotify" from `left_center`; whether it was clicked.
    fn save_button(&self, ui: &Ui, painter: &egui::Painter, left_center: Pos2, key: crate::embed_view::Key, c: &Colors) -> bool {
        add_icon(painter, left_center + vec2(12.0, 0.0), 9.5, c.text);
        let w = line(ui, painter, left_center + vec2(36.0, 0.0), crate::i18n::tr("Save on Spotify"), FontId::proportional(14.0), c.text, 200.0);
        let r = Rect::from_min_size(pos2(left_center.x, left_center.y - 12.0), vec2(36.0 + w, 24.0));
        ui.interact(r, ui.id().with(("spotify_save", key)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).clicked()
    }

    /// The colour a Spotify link's card is drawn in (the real player loads
    /// on it), once its page is here.
    pub(super) fn spotify_card_background(&self, src: &str) -> Option<Color32> {
        match self.spotify_pages.pages.get(src) {
            Some(Page::Ready(d)) if !super::high_performance() => Some(d.colors.unwrap_or(PLAIN).background),
            _ => None,
        }
    }

    /// A Spotify player page arrived.
    pub(crate) fn spotify_page_finished(&mut self, src: String, result: Result<Details, String>) {
        self.spotify_pages.finish(src, result);
        self.ctx.request_repaint();
    }

    /// Fetch a Spotify player page, once.
    pub(super) fn fetch_spotify_page(&mut self, src: String) {
        if self.spotify_pages.want(&src) {
            self.backend.send(crate::backend::Command::FetchSpotifyPage(src));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(entity: Value) -> String {
        let data = serde_json::json!({ "props": { "pageProps": { "state": { "data": { "entity": entity } } } } });
        format!(r#"<html><head></head><body><script id="__NEXT_DATA__" type="application/json">{data}</script><script>x()</script></body></html>"#)
    }

    #[test]
    fn a_track_page_gives_its_artists_and_colours() {
        let html = page(serde_json::json!({
            "type": "track", "name": "Never Gonna Give You Up", "title": "Never Gonna Give You Up",
            "artists": [{ "name": "Rick Astley" }, { "name": "Someone\u{a0}Else" }], "isExplicit": false,
            "visualIdentity": {
                "backgroundBase": { "red": 0, "green": 89, "blue": 119 }, "backgroundTintedBase": { "red": 0, "green": 53, "blue": 81 },
                "textBase": { "red": 255, "green": 255, "blue": 255 }, "textSubdued": { "red": 125, "green": 217, "blue": 251 }
            }
        }));
        let d = parse(&html).unwrap();
        assert_eq!(d.title, "Never Gonna Give You Up");
        assert_eq!(d.subtitle, "Rick Astley, Someone Else");
        assert_eq!(d.colors.unwrap().background, Color32::from_rgb(0, 89, 119));
        assert!(d.tracks.is_empty() && !d.artist);
    }

    #[test]
    fn a_list_page_gives_its_tracks() {
        let tracks: Vec<Value> = (0..60).map(|i| serde_json::json!({ "title": format!("Song {i}"), "subtitle": "Band", "duration": 198_840, "isExplicit": i == 0 })).collect();
        let d = parse(&page(serde_json::json!({ "type": "artist", "title": "Band", "subtitle": "Top tracks", "trackList": tracks }))).unwrap();
        assert_eq!(d.tracks.len(), TRACKS);
        assert!(d.tracks[0].explicit && d.artist && d.colors.is_none());
        assert_eq!(duration(d.tracks[0].duration_ms), "03:18");
        assert!(parse("<html>no data</html>").is_err());
    }

    #[test]
    fn pages_are_fetched_once_and_the_oldest_go() {
        let mut pages = SpotifyPages::default();
        assert!(pages.want("a") && !pages.want("a"));
        pages.finish("a".into(), Err("gone".into()));
        assert!(!pages.want("a"), "a page that failed isn't asked for again");
        for i in 0..KEPT {
            pages.finish(i.to_string(), Ok(Details::default()));
        }
        assert!(pages.want("a"), "the oldest went");
    }
}
