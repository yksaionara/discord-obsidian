//! The line under a name in the DM, friends and member lists, as Discord web
//! draws it (its `ActivityStatus`, read 2026-11-22 and 2026-12-28): what
//! someone is doing (sharing their screen, else their first activity, else
//! being in voice), "+N" for what else there is, then "•" and their custom
//! status. Where the line is small, what they're doing shrinks to its icon
//! beside a custom status with text.

use super::{elide_text_emoji, paint_text_emoji, status_color};
use crate::i18n::tr;
use crate::store::Store;
use crate::style::{icon, icon_font, medium};
use discord::model::{channel_kind, Activity, Id, Presence, User};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Response, RichText, Ui};
use std::borrow::Cow;

/// Where someone is in voice, and whether they share their screen there.
#[derive(Clone, Debug, PartialEq)]
pub struct InVoice {
    pub channel: Id,
    glyph: &'static str,
    words: &'static str,
    /// A server's channel by name (a call in a DM needs none).
    place: Option<String>,
    sharing: bool,
}

impl InVoice {
    /// Where `user` is seen in voice; with `guild`, in that server only.
    pub fn of(store: &Store, user: Id, guild: Option<Id>) -> Option<InVoice> {
        let (c, flags) = store.seen_in_voice(user, guild)?;
        let call = c.guild_id.is_none();
        let (glyph, words) = match c.kind {
            _ if call => (icon::PHONE_CALL, "In a call"),
            channel_kind::GUILD_STAGE_VOICE => (icon::STAGE, "In a stage"),
            _ => (if store.draws_lock(c) { icon::VOICE_LOCK } else { icon::VOICE }, "In voice"),
        };
        Some(InVoice { channel: c.id, glyph, words, place: (!call).then(|| Store::channel_label(c)), sharing: flags.streaming })
    }
}

/// One thing someone is doing.
#[derive(Clone, Debug, PartialEq)]
pub struct Doing {
    /// Its icon, "" for none.
    pub glyph: &'static str,
    pub text: String,
    /// The voice channel it happens in, which pointing at it names.
    pub place: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SubLine {
    Status {
        /// What they're doing: the first shows, "+N" stands for the others.
        doing: Vec<Doing>,
        /// Custom status: emoji image URL and text.
        custom: Option<(Option<String>, String)>,
    },
    Text(String),
}

/// How large a line is drawn: its text, its icon and its emoji.
#[derive(Clone, Copy, Debug)]
pub struct Size {
    text: f32,
    icon: f32,
    emoji: f32,
}

impl Size {
    /// Under a name in the DM and member lists.
    pub const SMALL: Size = Size { text: 12.0, icon: 12.0, emoji: 14.0 };
    /// In the friends list and beside a DM's title.
    pub const LARGE: Size = Size { text: 14.0, icon: 14.0, emoji: 16.0 };

    fn is_small(self) -> bool {
        self.text < Size::LARGE.text
    }
}

/// Between the line's pieces, and between an icon alone and its "+N".
const GAP: f32 = 4.0;
const TIGHT: f32 = 1.0;

/// What `a` says for itself: the line its app picked, else the artists on
/// Spotify, a stream's title and any other activity's name.
fn said(a: &Activity) -> String {
    let some = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
    let line = a.picked_line().map(str::to_string).or_else(|| match a.kind {
        2 if a.name == "Spotify" => some(&a.state),
        1 => some(&a.details),
        _ => None,
    });
    match line {
        // (Spotify sends "A; B" for two artists.)
        Some(line) if a.name == "Spotify" => line.replace("; ", ", "),
        Some(line) => line,
        None => a.name.clone(),
    }
}

/// The icon before an activity: an app played inside a call (flag 256), or
/// the "Conjuring" placeholder, has the apps icon; playing and competing the
/// game controller (Rich Presence games too); listening a music note;
/// watching and streaming a TV. Anything else has none.
fn icon_of(a: &Activity) -> &'static str {
    if a.flags & 256 != 0 || (a.kind == 0 && a.name == "Conjuring" && a.application_id.is_none()) {
        return icon::APPS;
    }
    match a.kind {
        0 | 5 => icon::GAME_CONTROLLER,
        2 => icon::MUSIC,
        1 | 3 => icon::TV,
        _ => "",
    }
}

/// What someone with these activities, in `voice`, is doing: custom status
/// and "hang" aside, one per app or name.
fn doing(activities: &[Activity], bot: bool, voice: Option<InVoice>) -> Vec<Doing> {
    let mut out = Vec::new();
    let mut seen: Vec<&Activity> = Vec::new();
    let shared = voice.as_ref().filter(|v| v.sharing);
    // The game they're showing: named with the shared screen, not again.
    let game = shared.and_then(|_| activities.iter().find(|a| a.kind == 0));
    if let Some(v) = shared {
        let text = game.map_or_else(|| tr("Sharing their screen").to_string(), |g| g.name.clone());
        out.push(Doing { glyph: icon::TV, text, place: v.place.clone() });
    }
    for a in activities.iter().filter(|a| a.kind != 4 && a.kind != 6 && game.is_none_or(|g| g.name != a.name)) {
        let same = |b: &&Activity| (a.application_id.is_some() && a.application_id == b.application_id) || (!a.name.is_empty() && a.name == b.name);
        if !seen.iter().any(same) {
            seen.push(a);
            out.push(Doing { glyph: icon_of(a), text: said(a), place: None });
        }
    }
    // (A bot's line is only what it does first, in words.)
    if bot {
        out.truncate(1);
        out.iter_mut().for_each(|d| d.glyph = "");
    }
    if let Some(v) = voice.filter(|v| !v.sharing && !(bot && !out.is_empty())) {
        out.push(Doing { glyph: v.glyph, text: tr(v.words).to_string(), place: v.place });
    }
    out
}

impl SubLine {
    /// The line under `user`'s name for this presence of theirs. In a
    /// server's member list (`guild`) only its own voice channels count.
    pub fn under(store: &Store, user: &User, p: &Presence, guild: Option<Id>) -> Option<SubLine> {
        let shunned = store.relationships.get(&user.id).is_some_and(|r| r.kind == 2 || r.user_ignored);
        if shunned || matches!(p.status.as_str(), "offline" | "invisible") {
            return None;
        }
        Self::of(p, user.bot, InVoice::of(store, user.id, guild))
    }

    fn of(p: &Presence, bot: bool, voice: Option<InVoice>) -> Option<SubLine> {
        let custom = p.custom_status().and_then(|cs| {
            let text = cs.state.as_deref().map(str::trim).unwrap_or_default().to_string();
            let emoji = cs.emoji.as_ref().and_then(|e| match (e.id, &e.name) {
                (Some(id), _) => Some(super::emoji_img(id, e.animated, 32)),
                (None, Some(n)) => Some(crate::emoji::twemoji_url(n)),
                _ => None,
            });
            (emoji.is_some() || !text.is_empty()).then_some((emoji, text))
        });
        let doing = doing(&p.activities, bot, voice);
        (!doing.is_empty() || custom.is_some()).then_some(SubLine::Status { doing, custom })
    }

    /// The line under your own name, like Discord's: what you're doing, then
    /// your custom status (its emoji's image URL and its text). None when
    /// you're doing nothing: the account panel then shows your custom status
    /// or "Online" itself.
    pub fn own(activities: &[Activity], voice: Option<InVoice>, emoji: Option<String>, text: &str) -> Option<SubLine> {
        let doing = doing(activities, false, voice);
        let text = text.trim();
        let custom = (emoji.is_some() || !text.is_empty()).then(|| (emoji, text.to_string()));
        (!doing.is_empty()).then_some(SubLine::Status { doing, custom })
    }

    /// Whether what they're doing shows as its icon alone, beside the custom
    /// status's text.
    fn shrinks(&self, size: Size) -> bool {
        matches!(self, SubLine::Status { custom: Some((_, text)), .. } if !text.is_empty() && size.is_small())
    }

    /// The line with its text cut with "…" to fit `max_w` (Discord's
    /// `text-overflow: ellipsis`): the custom status's when it has one, what
    /// they're doing otherwise. The room is what `paint` leaves the text
    /// beside the line's other pieces.
    fn fit(mut self, ui: &Ui, max_w: f32, size: Size) -> SubLine {
        let font = medium(size.text);
        let wide = |text: &str| ui.fonts(|f| f.layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE).size().x) + GAP;
        let shrinks = self.shrinks(size);
        let SubLine::Status { doing, custom } = &mut self else { return self };
        let mut room = max_w;
        if let Some(first) = doing.first() {
            room -= if first.glyph.is_empty() { 0.0 } else { size.icon + GAP };
            room -= if doing.len() > 1 { wide(&format!("+{}", doing.len() - 1)) } else { 0.0 };
            room -= if custom.is_some() { wide("•") } else { 0.0 };
        }
        if custom.as_ref().is_some_and(|(emoji, _)| emoji.is_some()) {
            room -= size.emoji + GAP;
        }
        let cut = |text: &mut String, room: f32| {
            if let Cow::Owned(cut) = elide_text_emoji(ui, text, &font, room.max(0.0)) {
                *text = cut;
            }
        };
        match (doing.first_mut(), custom.as_mut().filter(|(_, text)| !text.is_empty())) {
            (Some(first), Some((_, text))) => {
                if !shrinks {
                    // (What they're doing keeps its room, up to the whole.)
                    cut(&mut first.text, room);
                    room -= wide(&first.text);
                }
                cut(text, room);
            }
            (None, Some((_, text))) => cut(text, room),
            (Some(first), None) => cut(&mut first.text, room),
            (None, None) => {}
        }
        self
    }

    /// Paints it no wider than `max_w`, with its left edge at `pos`
    /// (vertically centred on `pos.y`). Where what they're doing stands, for
    /// [`SubLine::tip`].
    pub fn paint_within(&self, ui: &Ui, painter: &egui::Painter, pos: egui::Pos2, max_w: f32, color: Color32, size: Size) -> Rect {
        self.clone().fit(ui, max_w, size).paint(ui, painter, pos, color, size)
    }

    fn paint(&self, ui: &Ui, painter: &egui::Painter, pos: egui::Pos2, color: Color32, size: Size) -> Rect {
        let font = medium(size.text);
        let nowhere = Rect::from_min_size(pos, vec2(0.0, 0.0));
        let write = |x: f32, text: &str, color: Color32| paint_text_emoji(ui, painter, pos2(x, pos.y), text, font.clone(), color).right();
        let SubLine::Status { doing, custom } = self else {
            if let SubLine::Text(text) = self {
                write(pos.x, text, color);
            }
            return nowhere;
        };
        let mut x = pos.x;
        let mut place = nowhere;
        if let Some(first) = doing.first() {
            let shrinks = self.shrinks(size);
            let green = status_color("online");
            if !first.glyph.is_empty() {
                painter.text(pos2(x + size.icon / 2.0, pos.y), Align2::CENTER_CENTER, first.glyph, icon_font(size.icon), green);
                x += size.icon + if shrinks && doing.len() > 1 { TIGHT } else { GAP };
            }
            if !shrinks {
                x = write(x, &first.text, color) + GAP;
            }
            if doing.len() > 1 {
                let color = if custom.as_ref().is_some_and(|(_, text)| !text.is_empty()) { green } else { color };
                x = painter.text(pos2(x, pos.y), Align2::LEFT_CENTER, format!("+{}", doing.len() - 1), font.clone(), color).right() + GAP;
            }
            place = Rect::from_x_y_ranges(pos.x..=x - GAP, pos.y - size.text * 0.7..=pos.y + size.text * 0.7);
            if custom.is_some() {
                x = painter.text(pos2(x, pos.y), Align2::LEFT_CENTER, "•", FontId::proportional(size.text), color).right() + GAP;
            }
        }
        if let Some((emoji, text)) = custom {
            if let Some(url) = emoji {
                paint_line_emoji(ui, painter, url, pos2(x + size.emoji / 2.0, pos.y), size.emoji);
                x += size.emoji + GAP;
            }
            write(x, text, color);
        }
        place
    }

    /// Pointing at what they're doing (`place`, from [`SubLine::paint_within`])
    /// names the voice channel, or lists it all where more is going on than
    /// shows. `row`: what the line is part of.
    pub fn tip(&self, ui: &Ui, place: Rect, row: &Response) {
        let SubLine::Status { doing, .. } = self else { return };
        if !eframe::pointer_over(ui, place) {
            return;
        }
        match &doing[..] {
            [Doing { place: Some(name), .. }] => {
                row.clone().on_hover_text(name);
            }
            [_, _, ..] => {
                row.clone().on_hover_ui(|ui| {
                    ui.spacing_mut().item_spacing = vec2(GAP, GAP);
                    for d in doing {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), egui::Sense::hover());
                            ui.painter().text(r.center(), Align2::CENTER_CENTER, d.glyph, icon_font(14.0), status_color("online"));
                            let text = d.place.as_ref().map_or(Cow::Borrowed(d.text.as_str()), |place| format!("{} ({place})", d.text).into());
                            ui.label(RichText::new(text).font(medium(14.0)));
                        });
                    }
                });
            }
            _ => {}
        }
    }
}

/// The line as words, for a screen reader: what they're doing first, then
/// the custom status's text.
impl std::fmt::Display for SubLine {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            SubLine::Status { doing, custom } => {
                let doing = doing.first().map_or("", |d| d.text.as_str());
                let custom = custom.as_ref().map_or("", |(_, text)| text.as_str());
                let between = if doing.is_empty() || custom.is_empty() { "" } else { ", " };
                write!(f, "{doing}{between}{custom}")
            }
            SubLine::Text(text) => f.write_str(text),
        }
    }
}

/// A status line's emoji, `size` px, centred on `center`, painted by
/// `painter` so that its clip cuts the picture where the line slides out of
/// it (the account panel's, on hover) instead of leaving it out.
pub fn paint_line_emoji(ui: &Ui, painter: &egui::Painter, url: &str, center: egui::Pos2, size: f32) {
    let r = Rect::from_center_size(center, vec2(size, size));
    if !painter.clip_rect().intersects(r) {
        return;
    }
    if let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(url).load_for_size(ui.ctx(), r.size()) {
        painter.image(texture.id, super::contained(r, texture.size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(kind: u8, name: &str, state: Option<&str>) -> Activity {
        Activity { kind, name: name.into(), state: state.map(Into::into), ..Default::default() }
    }

    fn does(glyph: &'static str, text: &str) -> Doing {
        Doing { glyph, text: text.into(), place: None }
    }

    fn voice(sharing: bool) -> InVoice {
        InVoice { channel: Id(5), glyph: icon::VOICE, words: "In voice", place: Some("Lounge".into()), sharing }
    }

    fn line(doing: Vec<Doing>, custom: Option<(Option<String>, String)>) -> SubLine {
        SubLine::Status { doing, custom }
    }

    /// Like Discord: the account panel's line under your name is what you're
    /// listening to (a music note and the artists), not your status.
    #[test]
    fn what_you_listen_to_is_your_line() {
        let own = SubLine::own(&[activity(2, "Spotify", Some("David Lee Roth; Steve Vai"))], None, None, "");
        assert_eq!(own, Some(line(vec![does(icon::MUSIC, "David Lee Roth, Steve Vai")], None)));
    }

    /// An app says which of its lines goes under a name (#692): its name, its
    /// state or its details. Without a word on it, or with that line empty,
    /// nothing changes.
    #[test]
    fn an_app_picks_the_line_shown() {
        let text = |json: serde_json::Value| said(&serde_json::from_value(json).unwrap());
        let song = |kind: u8, shown: serde_json::Value| serde_json::json!({ "type": kind, "name": "The Cosmos", "details": "Starlight", "state": "Muse", "status_display_type": shown });
        assert_eq!(text(song(2, 2.into())), "Starlight");
        assert_eq!(text(song(2, 1.into())), "Muse");
        assert_eq!(text(song(0, 2.into())), "Starlight");
        for unsaid in [serde_json::Value::Null, 0.into(), 9.into(), "odd".into()] {
            assert_eq!(text(song(2, unsaid)), "The Cosmos");
        }
        assert_eq!(text(serde_json::json!({ "type": 2, "name": "The Cosmos", "details": "", "status_display_type": 2 })), "The Cosmos");
        // Spotify: the artists, as before, or the song when it asks for it.
        let spotify = |shown: serde_json::Value| serde_json::json!({ "type": 2, "name": "Spotify", "details": "Yankee Rose", "state": "David Lee Roth; Steve Vai", "status_display_type": shown });
        assert_eq!(text(spotify(serde_json::Value::Null)), "David Lee Roth, Steve Vai");
        assert_eq!(text(spotify(1.into())), "David Lee Roth, Steve Vai");
        assert_eq!(text(spotify(2.into())), "Yankee Rose");
    }

    /// Your custom status follows the activity, as it does in the member
    /// list: its text without the spaces around it, or its emoji alone.
    #[test]
    fn your_custom_status_follows_the_activity() {
        let activities = [activity(4, "Custom Status", Some("brb")), activity(0, "Project Zomboid", None)];
        let game = vec![does(icon::GAME_CONTROLLER, "Project Zomboid")];
        assert_eq!(SubLine::own(&activities, None, None, " brb "), Some(line(game.clone(), Some((None, "brb".into())))));
        let emoji = Some("https://cdn.discordapp.com/emojis/1.webp".to_string());
        assert_eq!(SubLine::own(&activities, None, emoji.clone(), ""), Some(line(game, Some((emoji, String::new())))));
    }

    /// Doing nothing, the panel keeps its own line (your custom status, or
    /// "Online"): a custom status alone is no activity. Being in voice is.
    #[test]
    fn no_activity_no_line() {
        assert_eq!(SubLine::own(&[], None, None, ""), None);
        assert_eq!(SubLine::own(&[activity(4, "Custom Status", Some("brb"))], None, None, "brb"), None);
        assert_eq!(SubLine::own(&[], Some(voice(false)), None, "").unwrap().to_string(), "In voice");
    }

    /// Being in voice comes after what someone plays; a shared screen comes
    /// first, named after the game it shows.
    #[test]
    fn voice_comes_last_and_a_shared_screen_first() {
        let texts = |activities: &[Activity], bot: bool, voice: InVoice| doing(activities, bot, Some(voice)).into_iter().map(|d| (d.glyph, d.text)).collect::<Vec<_>>();
        let (game, song) = (activity(0, "Celeste", None), activity(2, "Tidal", None));
        let both = [game.clone(), song.clone()];
        assert_eq!(texts(&[], false, voice(false)), [(icon::VOICE, "In voice".to_string())]);
        assert_eq!(texts(&both, false, voice(false)).last().unwrap().1, "In voice");
        assert_eq!(texts(&both, false, voice(true)), [(icon::TV, "Celeste".to_string()), (icon::MUSIC, "Tidal".into())]);
        assert_eq!(texts(&[song.clone()], false, voice(true)), [(icon::TV, "Sharing their screen".to_string()), (icon::MUSIC, "Tidal".into())]);
        // A bot: one thing, without its icon.
        assert_eq!(texts(&both, true, voice(false)), [("", "Celeste".to_string())]);
        assert_eq!(texts(&[], true, voice(false)), [(icon::VOICE, "In voice".to_string())]);
    }

    /// Where the line has an end, the text that doesn't fit ends in "…", as
    /// Discord's does: what they're doing, or the custom status when it has
    /// text (the activity is only its icon then). A line that fits stays as
    /// it is.
    #[test]
    fn a_long_line_ends_in_an_ellipsis() {
        let ctx = egui::Context::default();
        crate::style::install_fonts(&ctx);
        let _ = ctx.run(Default::default(), |_| {});
        let song = vec![does(icon::MUSIC, "David Lee Roth, Steve Vai, Billy Sheehan")];
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let width = |text: &str, size: f32| ui.fonts(|f| f.layout_no_wrap(text.to_string(), medium(size), Color32::WHITE).size().x);
                let SubLine::Status { doing, .. } = line(song.clone(), None).fit(ui, 100.0, Size::SMALL) else { panic!("an activity") };
                let cut = &doing[0].text;
                assert!(cut.starts_with("David Lee") && cut.ends_with('…'), "{cut}");
                // The music note takes 16 px of the 100.
                assert!(width(cut, 12.0) <= 84.5, "{cut}: {}", width(cut, 12.0));
                assert_eq!(line(song.clone(), None).fit(ui, 1000.0, Size::SMALL), line(song.clone(), None));
                let status = || Some((None, "be right back, getting something to eat".to_string()));
                let SubLine::Status { doing, custom: Some((None, cut)) } = line(song.clone(), status()).fit(ui, 100.0, Size::SMALL) else { panic!("a custom status") };
                assert_eq!(doing, song);
                assert!(cut.starts_with("be right") && cut.ends_with('…'), "{cut}");
                // The larger line shows both, as far as there's room.
                let SubLine::Status { doing, custom: Some((None, cut)) } = line(song.clone(), status()).fit(ui, 400.0, Size::LARGE) else { panic!("a custom status") };
                assert_eq!(doing, song);
                assert!(cut.ends_with('…'), "{cut}");
                assert!(width(&doing[0].text, 14.0) + width(&cut, 14.0) < 400.0);
            });
        });
    }

    /// A screen reader hears what the line shows: the activity, then the
    /// custom status's text.
    #[test]
    fn the_line_as_words() {
        let song = vec![does(icon::MUSIC, "David Lee Roth")];
        assert_eq!(line(song.clone(), None).to_string(), "David Lee Roth");
        assert_eq!(line(song, Some((None, "brb".into()))).to_string(), "David Lee Roth, brb");
        assert_eq!(SubLine::Text("3 Members".into()).to_string(), "3 Members");
    }

    /// Only a channel you can see, in the server the list is of, and not when
    /// they keep it to themselves.
    #[test]
    fn someone_in_voice_is_seen_where_you_may_see_them() {
        use serde_json::json;
        let mut s = Store::default();
        let (here, there) = (Id(100), Id(200));
        for (id, guild) in [(5, here), (6, there)] {
            let c = json!({ "id": id.to_string(), "type": 2, "guild_id": guild.to_string(), "name": "Lounge" });
            s.channels.insert(Id(id), serde_json::from_value(c).unwrap());
        }
        let state = |guild: Id, channel: Option<u64>, sharing: bool, discoverable: bool| json!({ "guild_id": guild.to_string(), "user_id": "7", "channel_id": channel.map(|c| c.to_string()), "self_stream": sharing, "discoverable": discoverable });
        s.voice_state_update(&state(here, Some(5), true, true));
        let seen = |s: &Store, guild| InVoice::of(s, Id(7), guild).map(|v| (v.channel, v.sharing));
        assert_eq!(seen(&s, None), Some((Id(5), true)));
        assert_eq!(seen(&s, Some(here)), Some((Id(5), true)));
        assert_eq!(seen(&s, Some(there)), None);
        s.voice_state_update(&state(here, Some(5), false, false));
        assert_eq!(seen(&s, None), None, "kept to themselves");
        // In another server too, as bots are.
        s.voice_state_update(&state(there, Some(6), false, true));
        assert_eq!(seen(&s, None), Some((Id(6), false)));
        s.voice_state_update(&state(there, None, false, true));
        assert_eq!(seen(&s, None), None);
        assert_eq!(s.voice_channel_of(Id(7)), Some(Id(5)));
    }
}
