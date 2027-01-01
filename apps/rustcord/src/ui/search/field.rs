//! The search box in the chat's header, as Discord web's (read 2026-12-28):
//! filters drawn as tags while they're typed, keys that go to the list
//! under it, and an × to empty it.

use super::parts::tokens;
use super::{Filter, Place};
use crate::app::RustCord;
use crate::style::{icon, icon_font, Theme};
use discord::model::Id;
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CursorIcon, Key, Modifiers, Rect, Sense, Shape, Stroke, TextEdit, Ui};
use std::rc::Rc;

/// The most letters the box takes.
const LONGEST: usize = 512;
/// A tag's room inside its edge, and the gap after it.
const TAG_PAD: f32 = 5.0;
const TAG_GAP: f32 = 2.0;
const TAG_H: f32 = 22.0;

pub(in crate::ui) fn box_id() -> egui::Id {
    egui::Id::new("chat_search_input")
}

/// A filter in the text (bytes `start..named`), with its value up to `end`
/// once that is one it can use.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Tag {
    start: usize,
    named: usize,
    end: usize,
}

/// `text`'s filters, `stands` saying whether a filter can use a value.
fn tags(text: &str, stands: impl Fn(Filter, &str) -> bool) -> Rc<[Tag]> {
    let tag = |t: super::parts::Token| {
        let filter = t.filter?;
        let stands = !t.value.is_empty() && stands(filter, t.value);
        Some(Tag { start: t.start, named: t.named, end: if stands { t.end() } else { t.named } })
    };
    tokens(text).into_iter().filter_map(tag).collect()
}

/// The part of `text` a Backspace at `caret` takes out whole, as on Discord:
/// a filter's name, or a value that is one of a few ("image").
fn whole_at(text: &str, caret: usize) -> Option<(usize, usize)> {
    tokens(text).into_iter().find_map(|t| {
        let filter = t.filter?;
        if t.start < caret && caret <= t.named {
            return Some((t.start, t.named));
        }
        let picked = matches!(filter, Filter::Has | Filter::Pinned | Filter::AuthorType);
        let (start, end) = (t.from, t.end());
        let few = || super::known_value(t.value, super::HAS).is_some() || ["true", "false"].contains(&t.value) || super::AUTHOR_TYPES.contains(&t.value);
        (picked && start < caret && caret <= end && few()).then_some((start, end))
    })
}

/// The text laid out: room for the tags' edges, their names in semibold.
fn layout(t: &Theme, text: &str, tags: &[Tag]) -> egui::text::LayoutJob {
    let words = egui::TextFormat { font_id: crate::style::medium(14.0), color: t.text_normal, ..Default::default() };
    let name = egui::TextFormat { font_id: crate::style::bold_font(14.0), color: t.header_primary, ..words.clone() };
    let mut job = egui::text::LayoutJob { break_on_newline: false, ..Default::default() };
    let (mut at, mut gap) = (0, 0.0);
    for tag in tags {
        if at < tag.start {
            job.append(&text[at..tag.start], std::mem::take(&mut gap), words.clone());
        }
        job.append(&text[tag.start..tag.named], gap + TAG_PAD, name.clone());
        if tag.named < tag.end {
            job.append(&text[tag.named..tag.end], 0.0, words.clone());
        }
        (at, gap) = (tag.end, TAG_PAD + TAG_GAP);
    }
    // (An empty box too: its caret is as tall as the letters to come.)
    if at < text.len() || text.is_empty() {
        job.append(&text[at..], gap, words);
    }
    job
}

/// What the keys pressed in the box ask for.
pub(super) enum Pressed {
    Nothing,
    /// The list's row.
    Pick(usize),
    /// What's typed, as it is.
    Search,
}

fn channel_filter(name: &str) -> String {
    format!("in: {} ", super::filter_value(&format!("#{name}")))
}

impl RustCord {
    pub(in crate::ui) fn focus_channel_search(&mut self, ctx: &egui::Context, ch: Id, prefill: bool) {
        let id = box_id();
        if prefill && self.search_input.is_empty() && self.store.channels.get(&ch).is_some_and(|c| c.guild_id.is_some()) {
            if let Some(room) = self.search_from(ch).this_room() {
                self.search_input = channel_filter(&super::parts::unquoted(&room.written));
                self.search_suggest.reopen();
                put_caret(ctx, id, &self.search_input, self.search_input.len());
            }
        }
        ctx.memory_mut(|m| m.request_focus(id));
    }

    /// The tags of the box's `text`, worked out when it changes.
    fn search_tags(&self, ch: Id, text: &str) -> Rc<[Tag]> {
        let held = self.search_held(ch);
        let mut kept = self.search_suggest.tags.borrow_mut();
        match &*kept {
            Some((of, when, tags)) if of == text && *when == held => tags.clone(),
            _ => {
                let place: Place = self.search_from(ch);
                let tags = tags(text, |f, v| place.stands(f, v));
                *kept = Some((text.to_string(), held, tags.clone()));
                tags
            }
        }
    }

    /// The box, filling `r`, for a search from `ch`; `hint` shows while it's
    /// empty. Whether Enter asks for the search.
    pub(in crate::ui) fn search_field(&mut self, ui: &mut Ui, r: Rect, ch: Id, hint: &str) -> bool {
        let t = self.theme.clone();
        let id = box_id();
        let pressed = self.search_keys(ui.ctx(), id);
        ui.painter().rect_stroke(r, 8.0, Stroke::new(1.0_f32, crate::style::rgba(145, 145, 150, 51)));
        let end = Rect::from_min_size(pos2(r.right() - 28.0, r.top() + 4.0), vec2(24.0, 24.0));
        let room = Rect::from_min_max(pos2(r.left() + 7.0, r.top() + 1.0), pos2(end.left() - 2.0, r.bottom() - 1.0));
        // "Search A Long Server Na…": cut to fit, like Discord.
        let hint_color = Color32::from_rgb(166, 166, 174);
        let hint = crate::ui::elide_text_emoji(ui, hint, &crate::style::medium(14.0), room.width() - 2.0).into_owned();
        let edges = ui.painter().add(Shape::Noop);
        let mut text = std::mem::take(&mut self.search_input);
        let mut lay_out = |ui: &Ui, text: &str, _: f32| {
            let job = layout(&t, text, &self.search_tags(ch, text));
            ui.fonts(|f| f.layout_job(job))
        };
        let field = TextEdit::singleline(&mut text)
            .id(id)
            .frame(false)
            .font(crate::style::medium(14.0))
            .hint_text(egui::RichText::new(hint).font(crate::style::medium(14.0)).color(hint_color))
            .desired_width(room.width())
            .vertical_align(Align::Center)
            .char_limit(LONGEST)
            .layouter(&mut lay_out)
            .margin(vec2(0.0, 0.0));
        let at = egui::UiBuilder::new().max_rect(room).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown));
        let out = ui.allocate_new_ui(at, |ui| field.show(ui)).inner;
        // The tags' edges, under the text.
        let row = out.galley.rows.first();
        let edge = |tag: &Tag| {
            let glyph = |byte: usize| text[..byte].chars().count();
            let glyphs = &row?.glyphs.get(glyph(tag.start)..glyph(tag.end))?;
            let (first, last) = (glyphs.first()?, glyphs.last()?);
            let x = out.galley_pos.x + first.pos.x - TAG_PAD..=out.galley_pos.x + last.pos.x + last.advance_width + TAG_PAD;
            let tag = Rect::from_x_y_ranges(x, r.center().y - TAG_H / 2.0..=r.center().y + TAG_H / 2.0);
            Some(Shape::Rect(egui::epaint::RectShape::new(tag, 4.0, t.toast.surface, Stroke::new(1.0_f32, t.border_subtle))))
        };
        let edges_now: Vec<Shape> = self.search_tags(ch, &text).iter().filter_map(edge).collect();
        if !edges_now.is_empty() {
            ui.painter().with_clip_rect(room.expand2(vec2(TAG_PAD, 0.0)).intersect(ui.clip_rect())).set(edges, Shape::Vec(edges_now));
        }
        self.search_input = text;
        let field = out.response;
        if field.changed() || field.gained_focus() || field.clicked() {
            self.search_suggest.reopen();
        }
        // egui takes the focus from a box on Escape and Tab before the page
        // runs: this one uses Escape itself, and Tab while there's something
        // in the list to take.
        let keys = egui::EventFilter { tab: self.search_suggest.offers(), horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|m| m.set_focus_lock_filter(id, keys));
        // The magnifier, or an × once there's something to clear.
        if self.search_input.is_empty() && self.search.is_none() {
            ui.painter().text(end.center(), Align2::CENTER_CENTER, icon::SEARCH, icon_font(14.0), t.interactive_normal);
        } else {
            let x = ui.interact(end, id.with("clear"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            crate::ui::a11y(&x, egui::WidgetType::Button, crate::i18n::tr("Clear"));
            let color = if x.hovered() { t.interactive_hover } else { t.interactive_normal };
            ui.painter().text(end.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(12.0), color);
            // (The press took the focus from the box: it keeps it.)
            if x.is_pointer_button_down_on() && field.lost_focus() {
                ui.memory_mut(|m| m.request_focus(id));
            }
            if x.clicked() {
                self.clear_search();
            }
        }
        if let Pressed::Pick(row) = pressed {
            self.search_suggest.take = Some(row);
        }
        matches!(pressed, Pressed::Search)
    }

    /// The keys the box takes before its text does: the arrows move through
    /// the list, Enter and Tab take a row, Enter with none searches, Escape
    /// empties the box and then leaves it, and Backspace takes out a
    /// filter's name whole.
    fn search_keys(&mut self, ctx: &egui::Context, id: egui::Id) -> Pressed {
        if !ctx.memory(|m| m.has_focus(id)) {
            return Pressed::Nothing;
        }
        let s = &mut self.search_suggest;
        let (rows, tab) = (s.rows(), s.offers());
        let [down, up, enter, tab, escape] = ctx.input_mut(|i| {
            [
                rows > 0 && i.consume_key(Modifiers::NONE, Key::ArrowDown),
                rows > 0 && i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
                tab && i.consume_key(Modifiers::NONE, Key::Tab),
                i.consume_key(Modifiers::NONE, Key::Escape),
            ]
        });
        if down || up {
            s.step(down);
        }
        if escape {
            if self.search_input.is_empty() {
                ctx.memory_mut(|m| m.surrender_focus(id));
            } else {
                self.search_input.clear();
                self.search_suggest.reopen();
            }
            return Pressed::Nothing;
        }
        if enter {
            return s.chosen().map_or(Pressed::Search, Pressed::Pick);
        }
        if tab {
            return s.offered().map_or(Pressed::Nothing, Pressed::Pick);
        }
        self.search_backspace(ctx, id);
        Pressed::Nothing
    }

    /// Backspace right after a filter's name (or a value from a short list)
    /// takes it out whole.
    fn search_backspace(&mut self, ctx: &egui::Context, id: egui::Id) {
        let Some(caret) = caret_in(ctx, id, &self.search_input) else { return };
        let Some((from, to)) = whole_at(&self.search_input, caret) else { return };
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace)) {
            self.search_input.replace_range(from..to, "");
            put_caret(ctx, id, &self.search_input, from);
            self.search_suggest.reopen();
        }
    }

    /// Empties the box, and its results go.
    pub(super) fn clear_search(&mut self) {
        self.stop_search_players();
        self.search_input.clear();
        self.search = None;
        self.search_sent = None;
        self.search_suggest = Default::default();
    }
}

/// Where the caret is in `text` (a byte), with nothing selected.
pub(super) fn caret_in(ctx: &egui::Context, id: egui::Id, text: &str) -> Option<usize> {
    let range = egui::text_edit::TextEditState::load(ctx, id)?.cursor.char_range()?;
    let at = |chars: usize| text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i);
    (range.primary.index == range.secondary.index).then(|| at(range.primary.index))
}

/// Puts the caret at the byte `at` of `text`.
pub(super) fn put_caret(ctx: &egui::Context, id: egui::Id, text: &str, at: usize) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    let caret = egui::text::CCursor::new(text[..at].chars().count());
    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(caret)));
    state.store(ctx, id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_prefill_leaves_room_for_words() {
        assert_eq!(channel_filter("general~1"), "in: #general~1 ");
        assert_eq!(channel_filter("Road Trip"), "in: \"#Road Trip\" ");
    }

    #[test]
    fn a_filter_and_the_value_it_can_use_are_one_tag() {
        let known = |_: Filter, v: &str| v == "vr" || v == "\"Road Trip\"";
        let text = "hi from: vr in:\"Road Trip\" from: v has:";
        let cut: Vec<&str> = tags(text, known).iter().map(|t| &text[t.start..t.end]).collect();
        assert_eq!(cut, ["from: vr", "in:\"Road Trip\"", "from:", "has:"]);
        // With no value yet (typed, so not where "" would be in memory).
        for text in ["before:", "before: ", "from: before: hi", "has:  "].map(String::from) {
            let cut: Vec<&str> = tags(&text, known).iter().map(|t| &text[t.start..t.end]).collect();
            assert!(cut.iter().all(|t| t.ends_with(':')), "{text:?}: {cut:?}");
            assert!((0..=text.len()).all(|caret| whole_at(&text, caret).is_none_or(|(from, to)| from < to && to <= text.len())));
        }
    }

    #[test]
    fn the_layout_keeps_every_letter_and_makes_room_for_the_tags() {
        let t = Theme::preset("dark");
        let text = "hi from: vr x";
        let job = layout(&t, text, &tags(text, |_, _| true));
        assert_eq!(job.text, text);
        let gaps: Vec<f32> = job.sections.iter().map(|s| s.leading_space).collect();
        assert_eq!(gaps, [0.0, TAG_PAD, 0.0, TAG_PAD + TAG_GAP]);
        assert_eq!(layout(&t, "", &[]).text, "");
    }

    #[test]
    fn backspace_takes_a_filters_name_out_whole() {
        let text = "hi from: vr has: image";
        assert_eq!(whole_at(text, 8), Some((3, 8)));
        assert_eq!(whole_at(text, 5), Some((3, 8)));
        // Its value, letter by letter, unless it comes from a short list.
        assert_eq!(whole_at(text, 11), None);
        assert_eq!(whole_at(text, 22), Some((17, 22)));
        assert_eq!(whole_at("has: ima", 8), None);
        // In front of a filter, and in words: nothing special.
        assert_eq!(whole_at(text, 3), None);
        assert_eq!(whole_at(text, 2), None);
    }
}
