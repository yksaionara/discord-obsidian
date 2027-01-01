//! A message on one line, as Discord writes it in a reply's quote and on a
//! forum post's card: bold, code, mentions and emoji look as they do in the
//! message, a spoiler stays covered, and what doesn't fit ends in "…".

use std::sync::Arc;

use discord::model::Message;
use eframe::egui::{
    self, pos2,
    text::{LayoutJob, TextFormat},
    vec2, Align2, Color32, CursorIcon, FontFamily, FontId, Galley, Image, Pos2, Rect, Response, Sense, Stroke, Ui, WidgetType,
};

use super::add_server::tinted_svg;
use super::chat::{code_fill, mask_invites, reply_placeholder, spoiler_colors, LinkPiece};
use crate::app::RustCord;
use crate::i18n::tr;
use crate::markdown::{self, Block, Inline, LineKind, Style};
use crate::style::{icon, icon_font, markup_family, medium, rgba, Theme};

/// More of a message than any line shows.
const MOST: usize = 400;

/// How a line is written where it stands.
pub(super) struct Look {
    pub size: f32,
    pub color: Color32,
    /// The face of ordinary text.
    pub face: FontFamily,
    /// How large an emoji is.
    pub emoji: f32,
    /// Mentions and links stand out as in the message. (On a forum post's
    /// card they are words like the others.)
    pub marked: bool,
    /// All of the message is on the line; a reply quotes only its first one.
    pub whole: bool,
}

/// What lies behind a stretch of the line.
#[derive(Clone, Copy, PartialEq)]
enum Back {
    Nothing,
    Code,
    /// A mention or a time.
    Chip(Color32),
    /// A spoiler that was opened for good (Settings → Chat → Spoiler Content).
    Open(Color32),
    /// A spoiler: nothing of it is drawn.
    Hidden(Color32),
}

impl Back {
    fn pad(self) -> f32 {
        match self {
            Back::Code => 3.0,
            Back::Chip(_) => 2.0,
            _ => 0.0,
        }
    }
}

enum Part {
    Text(String, TextFormat),
    /// Its picture, and the emoji as the message has it.
    Emoji(String, String),
}

/// A stretch of the line with one background.
struct Span {
    parts: Vec<Part>,
    back: Back,
}

/// A line laid out, to be drawn from its left middle.
pub(super) struct Line {
    pub width: f32,
    /// The message in words, for screen readers.
    pub words: String,
    drawn: Vec<Drawn>,
    emoji: f32,
}

enum Drawn {
    Back { x: f32, width: f32, height: f32, back: Back },
    Text(f32, Arc<Galley>),
    Emoji(f32, String),
    /// A line of plain text and emoji: a poll's question, or one with
    /// right-to-left text, which can't be set piece by piece.
    Plain(String, FontId, Color32),
}

/// A picture, a voice message or a command (Discord's SlashBoxIcon).
const PICTURE: &str = "\u{E8B9}";
const SLASH_BOX: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="currentColor" fill-rule="evenodd" d="M5 2a3 3 0 0 0-3 3v14a3 3 0 0 0 3 3h14a3 3 0 0 0 3-3V5a3 3 0 0 0-3-3H5Zm12.79 3.37a.25.25 0 0 0-.22-.37h-3.13a.75.75 0 0 0-.66.38L6.21 18.63c-.1.16.03.37.22.37h3.13c.27 0 .52-.14.66-.38l7.57-13.25Z" clip-rule="evenodd"/></svg>"##;

/// The arrow in [`reply_badge`].
const REPLY_ARROW: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="8" viewBox="0 0 12 8"><path fill="currentColor" d="M0.81 3.6L5.13 0.47C5.17 0.43 5.23 0.41 5.3 0.4C5.36 0.4 5.42 0.41 5.48 0.43C5.53 0.46 5.58 0.5 5.61 0.55C5.64 0.6 5.66 0.66 5.66 0.72V2.37C10.36 2.37 11.25 5.52 11.4 7.21C11.4 7.28 11.38 7.35 11.35 7.4C11.31 7.46 11.26 7.5 11.19 7.53C11.13 7.56 11.05 7.56 10.99 7.55C10.92 7.53 10.86 7.5 10.81 7.45C8.72 5.09 5.66 5.63 5.66 5.63V7.28C5.66 7.34 5.64 7.4 5.61 7.45C5.58 7.5 5.53 7.54 5.48 7.57C5.42 7.59 5.36 7.6 5.3 7.6C5.24 7.59 5.18 7.57 5.13 7.54L0.81 4.41C0.74 4.36 0.69 4.3 0.66 4.23C0.62 4.16 0.6 4.08 0.6 4C0.6 3.92 0.62 3.85 0.66 3.78C0.69 3.71 0.74 3.64 0.81 3.6Z"/></svg>"##;

/// Discord's round mark in place of the avatar of a quoted message that is
/// gone or that someone you blocked wrote.
pub(super) fn reply_badge(ui: &mut Ui, t: &Theme) {
    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 8.0, t.bg_tertiary);
    Image::new(tinted_svg("reply-badge", REPLY_ARROW, t.text_normal)).paint_at(ui, Rect::from_center_size(r.center(), vec2(10.8, 7.2)));
}

/// The message a quote shows: of a forwarded one, what was forwarded.
pub(super) fn inside(m: &Message) -> &Message {
    if m.is_forward() { &m.message_snapshots[0].message } else { m }
}

impl RustCord {
    /// `m` as a reply quotes it: its first line, or what else it is, with an
    /// icon for what came with it.
    pub(super) fn reply_quote(&self, ui: &mut Ui, m: &Message) -> Response {
        let t = &self.theme;
        let inner = inside(m);
        let note = match self.store.shunned(m.author.id) {
            (true, _) => Some(tr("Blocked message")),
            (_, true) => Some(tr("Ignored message")),
            _ => reply_placeholder(inner),
        };
        // (Brighter under the pointer, as on Discord.)
        let hovered = eframe::pointer_over(ui, ui.available_rect_before_wrap().with_max_y(ui.cursor().top() + 20.0));
        let color = if hovered { t.header_primary } else { t.text_normal };
        let command = inner.interaction_metadata.is_some();
        let after = if !inner.sticker_items.is_empty() {
            Some(icon::STICKER_SMALL)
        } else if inner.is_voice_message() {
            Some(icon::MIC)
        } else {
            (command || !inner.attachments.is_empty() || !inner.embeds.is_empty()).then_some(PICTURE)
        };
        let room = ui.available_width() - 24.0 * (u8::from(m.is_forward()) + u8::from(after.is_some())) as f32;
        let line = match note {
            Some(note) => {
                let font = FontId::new(14.0, markup_family(false, true));
                let galley = ui.fonts(|f| f.layout_job(LayoutJob { wrap: egui::text::TextWrapping::truncate_at_width(room), ..LayoutJob::simple_singleline(note.into(), font, color) }));
                Line { width: galley.size().x + 2.0, words: note.into(), drawn: vec![Drawn::Text(0.0, galley)], emoji: 0.0 }
            }
            None => self.quote_line(ui, m, room, &Look { size: 14.0, color, face: FontFamily::Proportional, emoji: 17.5, marked: true, whole: false }),
        };
        let lead = if m.is_forward() { 24.0 } else { 0.0 };
        let trail = if after.is_some() { 24.0 } else { 0.0 };
        let (rect, resp) = ui.allocate_exact_size(vec2(lead + line.width + trail, 18.0), Sense::click());
        if ui.is_rect_visible(rect) {
            let glyph = |x: f32, glyph: &str| ui.painter().text(pos2(x, rect.center().y), Align2::CENTER_CENTER, glyph, icon_font(20.0), color);
            if m.is_forward() {
                glyph(rect.left() + 10.0, icon::FORWARD);
            }
            line.paint(ui, ui.painter(), pos2(rect.left() + lead, rect.center().y));
            let x = rect.right() - 10.0;
            match after {
                Some(PICTURE) if command => Image::new(tinted_svg("slash-box", SLASH_BOX, color)).paint_at(ui, Rect::from_center_size(pos2(x, rect.center().y), vec2(20.0, 20.0))),
                Some(after) => {
                    glyph(x, after);
                }
                None => {}
            }
        }
        super::a11y(&resp, WidgetType::Link, line.words);
        resp.on_hover_cursor(CursorIcon::PointingHand)
    }

    /// `m`'s text on one line at most `room` wide.
    pub(super) fn quote_line(&self, ui: &Ui, m: &Message, room: f32, look: &Look) -> Line {
        let inner = inside(m);
        let question = inner.poll.as_ref().filter(|_| inner.content.trim().is_empty()).and_then(|p| p.question.text.clone());
        let (spans, more) = if question.is_some() { (Vec::new(), false) } else { self.quote_spans(m, look) };
        let plain = question.is_some();
        let words = question.unwrap_or_else(|| words(&spans));
        if plain || egui::epaint::text::bidi_levels(&words).is_some() {
            let font = FontId::new(look.size, look.face.clone());
            let shown = super::elide_emoji_line(ui, &words, &font, room, true).into_owned();
            let chars: Vec<char> = shown.chars().collect();
            let width = ui.fonts(|f| super::text_emoji_layout(f, &chars, &font, true, |_, _, _| {}));
            return Line { width, words, drawn: vec![Drawn::Plain(shown, font, look.color)], emoji: look.emoji };
        }
        lay_out(ui, &spans, words, room, more, look)
    }

    /// `m`'s text without its marks, for a place that can't draw them.
    pub(super) fn quote_words(&self, m: &Message) -> String {
        let look = Look { size: 14.0, color: Color32::WHITE, face: FontFamily::Proportional, emoji: 0.0, marked: false, whole: true };
        words(&self.quote_spans(m, &look).0)
    }

    /// The pieces of the line, and whether the message goes on after it.
    fn quote_spans(&self, m: &Message, look: &Look) -> (Vec<Span>, bool) {
        let content = &inside(m).content;
        let masked = super::HIDE_INVITES.load(std::sync::atomic::Ordering::Relaxed).then(|| mask_invites(content));
        let blocks = self.chat_cache.borrow_mut().blocks(m.id, masked.as_deref().unwrap_or(content));
        let plain = Style::default();
        let mut spans = Vec::new();
        let mut length = 0;
        for (n, block) in blocks.iter().enumerate() {
            if length > MOST {
                return (spans, true);
            }
            let (kind, inlines) = match block {
                Block::Line { inlines, .. } if inlines.is_empty() => continue,
                Block::Line { kind, inlines, .. } => (*kind, inlines),
                Block::Code { code, spoiler, .. } => {
                    let code = if look.whole { code.split_whitespace().collect::<Vec<_>>().join(" ") } else { code.lines().next().unwrap_or_default().trim().to_string() };
                    length += code.len();
                    spans.push(self.text_span(code, &Style { code: true, spoiler: *spoiler, ..plain.clone() }, look));
                    if !look.whole {
                        return (spans, true);
                    }
                    spans.push(gap(look));
                    continue;
                }
            };
            // (Discord keeps headings, items and small text on the line with
            // what comes after them.)
            let heading = matches!(kind, LineKind::Heading(_));
            match kind {
                LineKind::Bullet(_) => spans.push(self.text_span("• ".into(), &plain, look)),
                LineKind::Numbered(n, _) => spans.push(self.text_span(format!("{n}. "), &plain, look)),
                _ => {}
            }
            for inline in inlines {
                let before = spans.len();
                self.inline_spans(m, inline, heading, look, &mut spans);
                length += spans[before..].iter().flat_map(|s| &s.parts).map(|p| if let Part::Text(t, _) = p { t.len() } else { 1 }).sum::<usize>();
                if length > MOST {
                    return (spans, true);
                }
            }
            if !look.whole && kind == LineKind::Normal {
                return (spans, blocks[n + 1..].iter().any(|b| !matches!(b, Block::Line { inlines, .. } if inlines.is_empty())));
            }
            spans.push(gap(look));
        }
        // (What is between two lines isn't after the last.)
        spans.pop();
        (spans, false)
    }

    fn text_span(&self, text: String, st: &Style, look: &Look) -> Span {
        let font = match (st.code, st.bold || st.italic) {
            (true, _) => FontId::monospace((look.size * 0.85).round()),
            (false, true) => FontId::new(look.size, markup_family(st.bold, st.italic)),
            (false, false) => FontId::new(look.size, look.face.clone()),
        };
        let line = |on: bool| if on { Stroke::new(1.0_f32, look.color) } else { Stroke::NONE };
        let format = TextFormat { font_id: font, color: look.color, underline: line(st.underline), strikethrough: line(st.strike), ..Default::default() };
        let back = self.spoiler_back(st.spoiler).unwrap_or(if st.code { Back::Code } else { Back::Nothing });
        Span { parts: vec![Part::Text(text.replace(['\u{FE0E}', '\u{FE0F}'], ""), format)], back }
    }

    /// What a spoiler has behind it. It isn't opened here, only by "Show
    /// spoiler content".
    fn spoiler_back(&self, spoiler: Option<usize>) -> Option<Back> {
        let (hidden, _, open) = spoiler_colors(&self.theme);
        spoiler.map(|_| if self.spoilers_open() { Back::Open(open) } else { Back::Hidden(hidden) })
    }

    fn inline_spans(&self, m: &Message, inline: &Inline, heading: bool, look: &Look, out: &mut Vec<Span>) {
        let t = &self.theme;
        let guild = self.guild_of(m);
        let fill = |c: Color32, alpha: f32| rgba(c.r(), c.g(), c.b(), (alpha * 255.0).round() as u8);
        let mention = mention_color(t);
        let plain = Style { bold: heading, ..Default::default() };
        // A mention: its icon, its name, and its colours when it stands out.
        let chip = |glyph: Option<&str>, name: String, role: Option<Color32>| {
            if !look.marked {
                return self.text_span(if glyph.is_some() { format!("#{name}") } else { name }, &plain, look);
            }
            let color = role.unwrap_or(mention);
            let format = |font: FontId| TextFormat { font_id: font, color, ..Default::default() };
            let mut parts = Vec::with_capacity(2);
            if let Some(glyph) = glyph {
                parts.push(Part::Text(glyph.into(), format(icon_font(look.size * 0.9))));
                parts.push(Part::Text(" ".into(), format(FontId::proportional(look.size * 0.5))));
            }
            parts.push(Part::Text(name, format(medium(look.size))));
            Span { parts, back: Back::Chip(role.map_or(fill(t.accent, 0.24), |c| fill(c, 0.1))) }
        };
        let span = match inline {
            Inline::Covered(k, inner) => {
                let from = out.len();
                self.inline_spans(m, inner, heading, look, out);
                if let Some(back) = self.spoiler_back(Some(*k)) {
                    for span in &mut out[from..] {
                        if matches!(back, Back::Hidden(_)) || span.back == Back::Nothing {
                            span.back = back;
                        }
                    }
                }
                return;
            }
            Inline::Text(text, st) => self.text_span(text.clone(), &Style { bold: st.bold || heading, ..st.clone() }, look),
            Inline::Link { text, style, .. } => {
                let mut span = self.text_span(text.clone(), &Style { bold: style.bold || heading, ..style.clone() }, look);
                if let (true, Some(Part::Text(_, format))) = (look.marked, span.parts.first_mut()) {
                    format.color = t.text_link;
                }
                span
            }
            Inline::User(id) => chip(None, format!("@{}", self.user_name(m, *id)), self.role_color_in(guild, *id, "chatMentions")),
            Inline::Role(id) => {
                let color = self.store.role_color(guild, &[*id]).filter(|c| *c != 0).map(|c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8));
                chip(None, format!("@{}", self.store.role_name(guild, *id).unwrap_or_else(|| "deleted-role".into())), color)
            }
            Inline::Channel(id) => {
                let glyph = self.store.channels.get(id).map_or(icon::HASH, |c| super::channel_icon(c.kind));
                chip(Some(glyph), self.store.channel_name(*id), None)
            }
            Inline::Game(id) => chip(None, format!("@{}", self.game_named(m, *id).0), None),
            Inline::Everyone(word) => chip(None, word.to_string(), None),
            Inline::Command(name) => chip(None, format!("/{name}"), None),
            Inline::Nav(page) => chip(None, crate::i18n::tr(page).to_string(), None),
            Inline::ChannelLink { guild: g, channel, message, url } => {
                let Some(pieces) = self.link_pieces(m, *g, *channel, *message) else {
                    return self.inline_spans(m, &Inline::Link { text: url.clone(), url: url.clone(), style: plain.clone() }, false, look, out);
                };
                let names: Vec<String> = pieces
                    .into_iter()
                    .filter_map(|p| match p {
                        LinkPiece::Server(_, name) => Some(name),
                        LinkPiece::Channel(_, name, _) => Some(format!("#{name}")),
                        LinkPiece::Message => None,
                    })
                    .collect();
                chip(None, names.join(" › "), None)
            }
            Inline::Emoji { name, id, animated } => {
                let source = format!("<{}:{name}:{}>", if *animated { "a" } else { "" }, id.0);
                Span { parts: vec![Part::Emoji(super::emoji_img(*id, *animated, 48), source)], back: Back::Nothing }
            }
            Inline::Unicode { seq, style } => Span { parts: vec![Part::Emoji(crate::emoji::twemoji_url(seq), seq.clone())], back: self.spoiler_back(style.spoiler).unwrap_or(Back::Nothing) },
            Inline::Timestamp { unix, style } => {
                let mut span = self.text_span(super::format_unix(*unix, *style).to_string(), &plain, look);
                span.back = Back::Chip(rgba(151, 151, 159, 31));
                span
            }
        };
        out.push(span);
    }
}

/// The colour of a mention.
fn mention_color(t: &Theme) -> Color32 {
    t.brand_shade(if t.gradient.is_some() { Color32::from_rgb(187, 200, 255) } else { Color32::from_rgb(169, 187, 255) })
}

/// What stands between two lines of the message that share this one.
fn gap(look: &Look) -> Span {
    Span { parts: vec![Part::Text(" ".into(), TextFormat { font_id: FontId::new(look.size, look.face.clone()), color: look.color, ..Default::default() })], back: Back::Nothing }
}

/// The line as text: emoji as the message has them, spoilers only named.
fn words(spans: &[Span]) -> String {
    let mut out = String::new();
    let mut hidden = false;
    for span in spans {
        let was_hidden = std::mem::replace(&mut hidden, matches!(span.back, Back::Hidden(_)));
        if hidden {
            if !was_hidden {
                out.push_str(&markdown::spoiler_word());
            }
            continue;
        }
        for part in &span.parts {
            match part {
                Part::Text(text, _) => out.push_str(text),
                Part::Emoji(_, source) => out.push_str(source),
            }
        }
    }
    out
}

/// Sets `spans` from left to right, cut with "…" when they're wider than
/// `room` or there is `more` than them.
fn lay_out(ui: &Ui, spans: &[Span], words: String, room: f32, more: bool, look: &Look) -> Line {
    let set = |text: &str, format: &TextFormat| ui.fonts(|f| f.layout_job(LayoutJob { wrap: egui::text::TextWrapping::no_max_width(), ..LayoutJob::single_section(text.to_string(), format.clone()) }));
    let width = |part: &Part| match part {
        Part::Text(text, format) => set(text, format).size().x,
        Part::Emoji(..) => look.emoji,
    };
    let dots = set("…", &TextFormat { font_id: FontId::new(look.size, look.face.clone()), color: look.color, ..Default::default() });
    let mut whole = 0.0;
    for span in spans {
        whole += span.back.pad() * 2.0 + span.parts.iter().map(width).sum::<f32>();
        if whole > room {
            break;
        }
    }
    let cut = more || whole > room;
    let end = if cut { room - dots.size().x } else { room };

    let mut drawn: Vec<Drawn> = Vec::new();
    // The box of the spoiler the last stretch was in: it goes on over the next.
    let mut spoiler: Option<(usize, Back)> = None;
    let mut x = 0.0;
    'line: for span in spans {
        let from = x;
        let behind = drawn.len();
        x += span.back.pad();
        let end = end - span.back.pad();
        let hidden = matches!(span.back, Back::Hidden(_));
        let mut height: f32 = 0.0;
        let mut full = false;
        for part in &span.parts {
            match part {
                Part::Text(text, format) => {
                    let mut galley = set(text, format);
                    if x + galley.size().x > end + 0.5 {
                        // As many of its letters as there is room for.
                        let fits = galley.rows.first().map_or(0, |row| row.glyphs.iter().take_while(|g| x + g.max_x().ceil() <= end).count());
                        galley = set(text.chars().take(fits).collect::<String>().trim_end(), format);
                        full = true;
                    }
                    height = height.max(galley.size().y);
                    let w = galley.size().x;
                    if !hidden {
                        drawn.push(Drawn::Text(x, galley));
                    }
                    x += w;
                }
                Part::Emoji(url, _) => {
                    if x + look.emoji > end + 0.5 {
                        full = true;
                    } else {
                        if !hidden {
                            drawn.push(Drawn::Emoji(x, url.clone()));
                        }
                        height = height.max(look.emoji);
                        x += look.emoji;
                    }
                }
            }
            if full {
                break;
            }
        }
        x += span.back.pad();
        let before = spoiler.take().filter(|(_, back)| *back == span.back);
        if span.back != Back::Nothing && x - from > span.back.pad() * 2.0 {
            let at = before.map_or(behind, |(at, _)| at);
            match drawn.get_mut(at) {
                Some(Drawn::Back { x: start, width, height: tallest, .. }) if before.is_some() => {
                    *width = x - *start;
                    *tallest = tallest.max(height);
                }
                _ => drawn.insert(behind, Drawn::Back { x: from, width: x - from, height, back: span.back }),
            }
            spoiler = matches!(span.back, Back::Hidden(_) | Back::Open(_)).then_some((at, span.back));
        }
        if full {
            break 'line;
        }
    }
    if cut {
        let w = dots.size().x;
        drawn.push(Drawn::Text(x, dots));
        x += w;
    }
    Line { width: x, words, drawn, emoji: look.emoji }
}

impl Line {
    pub(super) fn paint(&self, ui: &Ui, painter: &egui::Painter, at: Pos2) {
        for piece in &self.drawn {
            match piece {
                Drawn::Back { x, width, height, back } => {
                    let r = |h: f32| Rect::from_min_size(pos2(at.x + x, at.y - h / 2.0), vec2(*width, h));
                    match back {
                        Back::Nothing => {}
                        Back::Code => {
                            painter.rect(r(height + 2.0), 4.0, code_fill(), Stroke::new(1.0_f32, crate::style::overlay(0.2)));
                        }
                        Back::Chip(fill) => {
                            painter.rect_filled(r(height.min(18.0)), 3.0, *fill);
                        }
                        Back::Open(fill) | Back::Hidden(fill) => {
                            painter.rect_filled(r(height.min(18.0)), 4.0, *fill);
                        }
                    }
                }
                Drawn::Text(x, galley) => {
                    painter.galley(pos2(at.x + x, at.y - galley.size().y / 2.0), galley.clone(), Color32::PLACEHOLDER);
                }
                Drawn::Emoji(x, url) => {
                    let r = Rect::from_min_size(pos2(at.x + x, at.y - self.emoji / 2.0), vec2(self.emoji, self.emoji));
                    if painter.clip_rect().intersects(r) {
                        super::paint_contained(ui, r, egui::Image::new(url.clone()));
                    }
                }
                Drawn::Plain(text, font, color) => {
                    super::paint_emoji_line(ui, painter, at, text, font.clone(), *color, true, None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, back: Back) -> Span {
        Span { parts: vec![Part::Text(text.into(), TextFormat { font_id: FontId::proportional(14.0), ..Default::default() })], back }
    }

    fn set(spans: &[Span], room: f32, more: bool) -> Line {
        let look = Look { size: 14.0, color: Color32::WHITE, face: FontFamily::Proportional, emoji: 18.0, marked: true, whole: true };
        let mut line = None;
        let _ = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| line = Some(lay_out(ui, spans, words(spans), room, more, &look)));
        });
        line.unwrap()
    }

    fn written(line: &Line) -> String {
        line.drawn.iter().filter_map(|d| if let Drawn::Text(_, galley) = d { Some(galley.text()) } else { None }).collect()
    }

    #[test]
    fn what_a_spoiler_covers_is_never_written() {
        let hidden = Back::Hidden(Color32::BLACK);
        let emoji = Span { parts: vec![Part::Emoji("https://e".into(), "<:cry:1>".into())], back: hidden };
        let line = set(&[span("the end: ", Back::Nothing), span("he", hidden), emoji, span(" wow", Back::Nothing)], 1000.0, false);
        assert_eq!(written(&line), "the end:  wow");
        assert!(!line.drawn.iter().any(|d| matches!(d, Drawn::Emoji(..))));
        // One box over all of it.
        assert_eq!(line.drawn.iter().filter(|d| matches!(d, Drawn::Back { .. })).count(), 1);
        assert_eq!(line.words, "the end: <spoiler> wow");
    }

    #[test]
    fn a_line_that_goes_on_ends_in_dots() {
        let text = [span("a line of words ", Back::Nothing), span("that goes on", Back::Code)];
        assert_eq!(written(&set(&text, 1000.0, false)), "a line of words that goes on");
        assert_eq!(written(&set(&text, 1000.0, true)), "a line of words that goes on…");
        for room in [150.0, 100.0, 40.0, 12.0] {
            let line = set(&text, room, false);
            assert!(line.width <= room.max(20.0) + 0.5, "{room}: {}", line.width);
            assert!(written(&line).ends_with('…') && line.words == "a line of words that goes on");
        }
    }
}
