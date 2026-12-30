//! The list under the search box, as Discord web's (read 2026-12-28): with
//! nothing typed the filters and the searches made here before; while words
//! are typed the people and channels they may mean, by ID too; while a
//! filter's value is typed what it can be, or a calendar for a date.

use super::days::{self, calendar};
use super::field::{box_id, caret_in, put_caret, Tag};
use super::names::{Cannot, Look, Person, Piece, Place, Room};
use super::parts::{asks, pasted_id, unquoted, Asks};
use super::{asks_something, date_span, today, Filter, AUTHOR_TYPES, HAS};
use crate::app::RustCord;
use crate::backend::Command;
use crate::store::Store;
use crate::style::{bold_font, icon, icon_font, medium, Theme};
use chrono::NaiveDate;
use discord::model::{channel_kind, Id};
use eframe::egui::{self, pos2, vec2, Align2, CursorIcon, Order, Pos2, Rect, Sense, Shape, Stroke, Ui};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The list: 356 px wide, its right edge 4 px inside the box's and its top
/// 8 px under it, 12 px / 8 px in.
const LIST_W: f32 = 356.0;
/// People offered for a filter's value, and while words are typed.
const VALUES: usize = 10;
const EACH: usize = 3;
/// The longest a name can be: longer texts aren't looked up as one.
const NAME_LEN: usize = 32;
/// How long a search waits for Discord to say who someone is.
const LOOKUP: Duration = Duration::from_millis(2500);

/// What the store held when something was worked out from it: that stands
/// until this changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Held {
    ch: Id,
    dms: bool,
    hiding: bool,
    counts: [usize; 4],
}

/// The list's state between frames.
#[derive(Default)]
pub struct SearchSuggest {
    /// A search was sent: the list stays away until the box is used again.
    shut: bool,
    /// Where the list was last frame: a press there keeps it open.
    rect: Option<Rect>,
    /// What shows, and the text, caret and store it's for.
    shown: Option<((String, usize, Held), Rc<List>)>,
    chosen: Option<usize>,
    /// The arrow keys moved: the chosen row comes into view.
    moved: bool,
    /// The row to take, from the keyboard.
    pub(super) take: Option<usize>,
    pub(super) tags: RefCell<Option<(String, Held, Rc<[Tag]>)>>,
    /// The month the calendar shows.
    month: Option<NaiveDate>,
    /// Who Discord was last asked about here.
    asked: Option<(Id, String)>,
    /// A search that waits for Discord to say who someone in it is.
    waits: Option<Waits>,
    /// A search to send: one picked from the list or the Filters window.
    pub run: bool,
}

struct Waits {
    ch: Id,
    text: String,
    until: Instant,
    members: usize,
}

impl SearchSuggest {
    /// The box is in use (again): the list shows, nothing chosen yet.
    pub(super) fn reopen(&mut self) {
        self.shut = false;
    }

    fn list(&self) -> Option<&List> {
        self.shown.as_ref().map(|(_, list)| &**list)
    }

    /// How many rows the list has.
    pub(super) fn rows(&self) -> usize {
        self.list().map_or(0, |l| l.rows().count())
    }

    /// The row the arrow keys are on.
    pub(super) fn chosen(&self) -> Option<usize> {
        self.chosen.filter(|_| self.shown.is_some())
    }

    /// The row Tab takes: the chosen one, or the first person, channel or
    /// value there is.
    pub(super) fn offered(&self) -> Option<usize> {
        self.chosen().or_else(|| self.list()?.rows().position(|r| matches!(r, Row::Person(..) | Row::Room(..) | Row::Value(_))))
    }

    pub(super) fn offers(&self) -> bool {
        self.offered().is_some()
    }

    /// One row down or up, round the ends.
    pub(super) fn step(&mut self, down: bool) {
        let n = self.rows();
        if n > 0 {
            self.chosen = Some(match self.chosen {
                Some(at) => (at + if down { 1 } else { n - 1 }) % n,
                None if down => 0,
                None => n - 1,
            });
            self.moved = true;
        }
    }
}

enum Row {
    /// Searches for what's typed.
    AsTyped(Vec<Piece>),
    /// Searches in the open DM (from a search across them all).
    Here(Room),
    /// Starts a filter.
    Start(Filter),
    /// The Filters window: "Add search filters", or "More filters".
    Window { more: bool },
    /// A filter's value.
    Person(Filter, Person),
    Room(Filter, Room),
    Value(String),
    /// A search made here before.
    History(String, Vec<Piece>),
}

struct Group {
    title: Option<&'static str>,
    rows: Vec<Row>,
}

/// What the list shows for a text.
#[derive(Default)]
struct List {
    groups: Vec<Group>,
    /// Where a pick goes in the text (bytes).
    from: usize,
    to: usize,
    /// The filter whose value is being typed: a pick completes the search,
    /// and the first row is chosen from the start.
    filter: Option<Filter>,
    /// The day being typed (or today): a calendar shows, and no rows.
    day: Option<NaiveDate>,
    /// Who Discord may know that RustCord doesn't.
    ask: Option<String>,
}

impl List {
    fn rows(&self) -> impl Iterator<Item = &Row> {
        self.groups.iter().flat_map(|g| &g.rows)
    }

    fn push(&mut self, title: Option<&'static str>, rows: impl IntoIterator<Item = Row>) {
        let rows: Vec<Row> = rows.into_iter().collect();
        if !rows.is_empty() {
            self.groups.push(Group { title, rows });
        }
    }
}

/// The filters a word is the beginning of ("be" → "before:").
fn begun(words: &str) -> impl Iterator<Item = Filter> + '_ {
    let word = words.split_whitespace().last().filter(|w| w.len() >= 2).unwrap_or("\0").to_lowercase();
    let offered = Filter::ALL.into_iter().filter(|f| !matches!(f, Filter::LinkFrom | Filter::FileType | Filter::FileName));
    offered.filter(move |f| f.key().to_lowercase().starts_with(&word))
}

impl Place<'_> {
    /// Whether `filter` means anything here. Streamer Mode hiding personal
    /// information takes away what names people and DMs, as on Discord.
    fn takes(&self, filter: Filter, hiding: bool) -> bool {
        match filter {
            Filter::From | Filter::Mentions => !hiding,
            Filter::In => self.guild.is_some() || (self.dms && !hiding),
            Filter::AuthorType => self.guild.is_some(),
            _ => true,
        }
    }

    /// The list for `text` with the caret at `caret`.
    fn list(&self, text: &str, caret: usize, history: &[String], hiding: bool) -> List {
        let mut list = List::default();
        let start = |filters: &[Filter]| -> Vec<Row> { filters.iter().filter(|f| self.takes(**f, hiding)).map(|f| Row::Start(*f)).collect() };
        const FIRST: [Filter; 4] = [Filter::From, Filter::In, Filter::Has, Filter::Mentions];
        match asks(text, caret, |f, v| self.stands(f, v)) {
            Asks::Nothing => {
                if self.dms && !hiding {
                    list.push(None, self.this_room().map(Row::Here));
                }
                let mut filters = start(&FIRST);
                filters.push(Row::Window { more: true });
                list.push(Some("Filters"), filters);
                if !hiding {
                    list.push(Some("History"), history.iter().map(|q| Row::History(q.clone(), self.pieces(q))));
                }
            }
            Asks::Words { words, from, to } => {
                (list.from, list.to) = (from, to);
                list.push(None, [Row::AsTyped(self.pieces(text))]);
                let (mut from_user, mut in_channel, mut mentions) = (Vec::new(), Vec::new(), Vec::new());
                if !words.is_empty() && words.chars().count() <= 2 * NAME_LEN {
                    if self.takes(Filter::From, hiding) {
                        let people = self.people_like(words, EACH);
                        mentions = people.iter().cloned().map(|p| Row::Person(Filter::Mentions, p)).collect();
                        from_user = people.into_iter().map(|p| Row::Person(Filter::From, p)).collect();
                        list.ask = Some(words.to_string());
                    }
                    if self.takes(Filter::In, hiding) {
                        in_channel = self.rooms_like(words, EACH).into_iter().map(|r| Row::Room(Filter::In, r)).collect();
                    }
                }
                let begun: Vec<Filter> = begun(words).collect();
                if from_user.is_empty() && in_channel.is_empty() {
                    let mut filters = start(&begun);
                    filters.extend(start(&FIRST).into_iter().filter(|r| !matches!(r, Row::Start(f) if begun.contains(f))));
                    filters.push(Row::Window { more: true });
                    list.push(Some("Filters"), filters);
                } else {
                    if let Some(first) = list.groups.first_mut() {
                        first.rows.push(Row::Window { more: false });
                    }
                    list.push(Some("From User"), from_user);
                    list.push(Some("In Channel"), in_channel);
                    list.push(Some("Mentions User"), mentions);
                    list.push(Some("Filters"), start(&begun));
                }
            }
            Asks::Value { filter, value, from, to } => {
                (list.from, list.to, list.filter) = (from, to, Some(filter));
                if !self.takes(filter, hiding) {
                    return list;
                }
                let typed = unquoted(value);
                let few = |values: &mut dyn Iterator<Item = &'static str>| -> Vec<Row> {
                    let (not, typed) = typed.strip_prefix('-').map_or(("", typed.as_str()), |rest| ("-", rest));
                    let typed = typed.to_lowercase();
                    values.filter(|v| v.to_lowercase().starts_with(&typed)).map(|v| Row::Value(format!("{not}{v}"))).collect()
                };
                match filter {
                    Filter::From | Filter::Mentions => {
                        let title = if filter == Filter::From { "From User" } else { "Mentions User" };
                        list.push(Some(title), self.people_like(&typed, VALUES).into_iter().map(|p| Row::Person(filter, p)));
                        list.ask = Some(typed).filter(|t| !t.is_empty());
                    }
                    Filter::In => list.push(Some("In Channel"), self.rooms_like(&typed, VALUES).into_iter().map(|r| Row::Room(filter, r))),
                    Filter::Has => list.push(Some("Message Contains"), few(&mut HAS.iter().map(|(v, _)| *v))),
                    Filter::Pinned => list.push(Some("Pinned"), few(&mut ["true", "false"].into_iter())),
                    Filter::AuthorType => list.push(Some("Author Type"), few(&mut AUTHOR_TYPES.into_iter())),
                    Filter::Before | Filter::During | Filter::After => list.day = Some(date_span(&typed, today()).map_or_else(today, |(first, _)| first)),
                    Filter::LinkFrom | Filter::FileType | Filter::FileName => {}
                }
            }
        }
        list
    }
}

/// `text` with `put` in place of `from..to`, a space on either side of it,
/// and where the caret goes: after it.
fn written(text: &str, from: usize, to: usize, put: &str) -> (String, usize) {
    let (before, after) = (&text[..from], &text[to..]);
    let gap = if before.is_empty() || before.ends_with(char::is_whitespace) { "" } else { " " };
    let start = format!("{before}{gap}{put} ");
    let after = after.trim_start();
    (format!("{start}{after}"), start.len())
}

/// The text a pick of `row` makes, and where the caret goes. None: it
/// doesn't write anything.
fn picked(text: &str, list: &List, row: &Row) -> Option<(String, usize)> {
    let value = |filter: Filter, value: &str| match list.filter {
        Some(_) => written(text, list.from, list.to, value),
        None => written(text, list.from, list.to, &format!("{} {value}", filter.key())),
    };
    Some(match row {
        Row::Person(filter, p) => value(*filter, &p.written),
        Row::Room(filter, r) => value(*filter, &r.written),
        Row::Value(v) => written(text, list.from, list.to, v),
        Row::Here(r) => value(Filter::In, &r.written),
        Row::History(q, _) => (q.clone(), q.len()),
        // After what's typed, unless that's the beginning of its name.
        Row::Start(filter) => {
            let words = text[list.from..list.to].trim_end();
            let word = words.split_whitespace().last().filter(|w| filter.key().to_lowercase().starts_with(&w.to_lowercase()));
            let from = word.map_or(list.to, |w| list.from + words.len() - w.len());
            written(text, from, list.to, filter.key())
        }
        Row::AsTyped(_) | Row::Window { .. } => return None,
    })
}

/// What was clicked in the list.
enum Act {
    Take(usize),
    Forget(String),
    ForgetAll,
    Day(NaiveDate),
}

impl RustCord {
    /// What the store holds for a search from `ch`, for `Held`'s users.
    pub(super) fn search_held(&self, ch: Id) -> Held {
        let s = &self.store;
        Held { ch, dms: self.cross_dm_search(ch), hiding: crate::streamer::hides_personal(), counts: [s.members.len(), s.users.len(), s.channels.len(), s.absent.len()] }
    }

    /// The list under the search box (`bar`), while the box is in use.
    pub(in crate::ui) fn search_suggest_ui(&mut self, ctx: &egui::Context, bar: Rect, ch: Id) {
        self.search_wait(ctx);
        let id = box_id();
        let s = &mut self.search_suggest;
        let take = s.take.take();
        // A press on the list took the focus from the box: it's given back,
        // so the list stays for the click.
        let pressed = ctx.input(|i| i.pointer.interact_pos().filter(|_| i.pointer.any_pressed()));
        if s.rect.zip(pressed).is_some_and(|(list, p)| list.contains(p)) {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        let left = !ctx.memory(|m| m.has_focus(id));
        if s.shut || left {
            let listed = s.shown.take().is_some();
            (s.rect, s.chosen, s.month) = (None, None, None);
            // (Leaving the box empty closes the results, as on Discord.)
            if left && listed && self.search_input.is_empty() && self.search.is_some() {
                self.clear_search();
            }
            return;
        }
        let caret = caret_in(ctx, id, &self.search_input).unwrap_or(self.search_input.len());
        let held = self.search_held(ch);
        let same = |(text, at, when): &(String, usize, Held)| *text == self.search_input && *at == caret && *when == held;
        let list = match &self.search_suggest.shown {
            Some((of, list)) if same(of) => list.clone(),
            before => {
                let typed = before.as_ref().is_none_or(|((text, at, _), _)| *text != self.search_input || *at != caret);
                let list = Rc::new(self.search_from(ch).list(&self.search_input, caret, self.search_history(ch), held.hiding));
                let s = &mut self.search_suggest;
                let rows = list.rows().count();
                // Typing starts the choice afresh: a value's first row, or none.
                if typed || s.chosen.is_some_and(|c| c >= rows) {
                    s.chosen = (list.filter.is_some() && rows > 0).then_some(0);
                    s.month = None;
                }
                s.shown = Some(((self.search_input.clone(), caret, held), list.clone()));
                list
            }
        };
        if let Some(ask) = &list.ask {
            self.search_lookup(ch, ask);
        }
        let act = take.map(Act::Take).or_else(|| self.search_list_ui(ctx, bar, &list));
        match act {
            Some(Act::Take(row)) => {
                if let Some(row) = list.rows().nth(row) {
                    self.search_take(ctx, ch, &list, row);
                }
            }
            Some(Act::Day(day)) => {
                let (text, caret) = written(&self.search_input, list.from, list.to, &day.format("%Y-%m-%d").to_string());
                self.search_write(ctx, text, caret);
                self.search_suggest.run = true;
            }
            Some(Act::Forget(q)) => {
                self.edit_search_history(ch, Some(&q));
                self.search_suggest.shown = None;
                ctx.memory_mut(|m| m.request_focus(id));
            }
            Some(Act::ForgetAll) => {
                self.edit_search_history(ch, None);
                self.search_suggest.shown = None;
                ctx.memory_mut(|m| m.request_focus(id));
            }
            None => {}
        }
    }

    /// Draws the list. What was clicked in it, if anything.
    fn search_list_ui(&mut self, ctx: &egui::Context, bar: Rect, list: &List) -> Option<Act> {
        let t = self.theme.clone();
        let (chosen, moved) = (self.search_suggest.chosen, std::mem::take(&mut self.search_suggest.moved));
        if list.rows().next().is_none() && list.day.is_none() {
            self.search_suggest.rect = None;
            return None;
        }
        let at = pos2(bar.right() - 4.0 - LIST_W, bar.bottom() + 8.0);
        let room = (ctx.screen_rect().bottom() - at.y - 16.0).max(120.0);
        let (store, mut month) = (&self.store, self.search_suggest.month.or(list.day));
        let area = egui::Area::new(egui::Id::new("search_suggest")).order(Order::Foreground).fixed_pos(at).constrain(true).show(ctx, |ui| {
            egui::Frame::none().fill(t.surface_high).stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(8.0).shadow(t.toast.shadow).show(ui, |ui| {
                ui.set_width(LIST_W);
                // (As tall as its rows need, whatever showed before.)
                ui.set_max_height(room);
                if let (Some(day), Some(month)) = (list.day, &mut month) {
                    ui.add_space(1.0);
                    let inside = ui.available_rect_before_wrap().with_min_x(ui.min_rect().left() + (LIST_W - days::SIZE.x) / 2.0);
                    return ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inside), |ui| calendar(ui, &t, egui::Id::new("search_days"), month, day)).inner.map(Act::Day);
                }
                let scroll = crate::ui::scroll::vertical().id_salt("search_list").max_height(room).auto_shrink([false, true]);
                scroll.show(ui, |ui| list_rows(ui, &t, store, list, chosen, moved)).inner
            })
        });
        self.search_suggest.month = month;
        self.search_suggest.rect = Some(area.response.rect);
        area.inner.inner
    }

    /// Takes a row of the list: it's written in the box, opens the Filters
    /// window, or is searched for.
    fn search_take(&mut self, ctx: &egui::Context, ch: Id, list: &List, row: &Row) {
        if let Row::Window { .. } = row {
            self.open_search_filters(ch);
            ctx.memory_mut(|m| m.surrender_focus(box_id()));
            return;
        }
        if let Some((text, caret)) = picked(&self.search_input, list, row) {
            self.search_write(ctx, text, caret);
        }
        // A filter's value completes the search, as on Discord; a person or
        // channel found from words doesn't: there may be more to add.
        self.search_suggest.run = list.filter.is_some() || matches!(row, Row::AsTyped(_) | Row::Here(_) | Row::History(..));
    }

    /// Puts `text` in the box with the caret at `caret`, ready to type on.
    fn search_write(&mut self, ctx: &egui::Context, text: String, caret: usize) {
        self.search_input = text;
        put_caret(ctx, box_id(), &self.search_input, caret);
        ctx.memory_mut(|m| m.request_focus(box_id()));
        self.search_suggest.reopen();
        self.search_suggest.chosen = None;
        ctx.request_repaint();
    }

    /// Asks Discord for the members `ask`, a name or an ID being typed, may
    /// mean: once each time it changes.
    pub(super) fn search_lookup(&mut self, ch: Id, ask: &str) {
        let Some(guild) = self.store.channels.get(&ch).and_then(|c| c.guild_id) else { return };
        let asked = &mut self.search_suggest.asked;
        if ask.is_empty() || asked.as_ref().is_some_and(|(g, a)| *g == guild && a == ask) {
            return;
        }
        *asked = Some((guild, ask.to_string()));
        if pasted_id(ask).is_some() {
            // (By ID there is no guessing: they're in the server or not.)
            if let Some(id) = self.search_from(ch).unknown_id(ask) {
                self.backend.send(Command::RequestMembers { guild, users: vec![id], presences: true });
            }
        } else if ask.chars().count() <= NAME_LEN {
            let query = ask.trim_start_matches('@').to_string();
            self.backend.send(Command::SearchMembers { guild, query, limit: VALUES as u16 });
        }
    }

    /// Sends the box's search. A name RustCord doesn't know in the server (a
    /// search from the history, say) is looked up at Discord first.
    pub(in crate::ui) fn search_now(&mut self, ch: Id) {
        let text = self.search_input.trim().to_string();
        if !asks_something(&text) {
            return;
        }
        self.add_search_history(ch, &text);
        self.search_suggest.shut = true;
        self.search_suggest.waits = None;
        let guild = self.store.channels.get(&ch).and_then(|c| c.guild_id);
        let query = self.search_from(ch).query(&text);
        match (query, guild) {
            (Ok(filters), _) => self.run_search(guild, ch, self.cross_dm_search(ch), text, filters),
            (Err(Cannot::NoPerson(name)), Some(guild)) => {
                self.backend.send(Command::SearchMembers { guild, query: name.trim_start_matches('@').to_string(), limit: VALUES as u16 });
                self.stop_search_players();
                self.search = Some((text.clone(), None));
                self.search_sent = None;
                self.search_suggest.waits = Some(Waits { ch, text, until: Instant::now() + LOOKUP, members: self.store.members.len() });
            }
            // What it couldn't make out is said in the results panel.
            (Err(why), _) => {
                self.stop_search_players();
                self.search = Some((text, Some(Err(why.say()))));
            }
        }
    }

    /// A search that waits to learn who someone is: sent once they're known,
    /// given up on after a moment.
    fn search_wait(&mut self, ctx: &egui::Context) {
        let Some(w) = &mut self.search_suggest.waits else { return };
        // (Another search took its place.)
        if !matches!(&self.search, Some((q, None)) if *q == w.text) {
            self.search_suggest.waits = None;
            return;
        }
        let left = w.until.saturating_duration_since(Instant::now());
        if self.store.members.len() == w.members && !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        w.members = self.store.members.len();
        let (ch, text) = (w.ch, w.text.clone());
        match self.search_from(ch).query(&text) {
            Ok(filters) => {
                self.search_suggest.waits = None;
                let guild = self.store.channels.get(&ch).and_then(|c| c.guild_id);
                self.run_search(guild, ch, self.cross_dm_search(ch), text, filters);
            }
            Err(why) if left.is_zero() => {
                self.search_suggest.waits = None;
                self.search = Some((text, Some(Err(why.say()))));
            }
            Err(_) => ctx.request_repaint_after(left),
        }
    }

    /// The place is being left: a search still waiting to be sent ends here.
    pub(super) fn search_stop_waiting(&mut self) {
        if let Some(w) = self.search_suggest.waits.take() {
            if let Err(why) = self.search_from(w.ch).query(&w.text) {
                self.search = Some((w.text, Some(Err(why.say()))));
            }
        }
    }
}

/// How tall a row is: two 18 px lines, tags, or one line, 4 px in.
fn row_height(list: &List, row: &Row) -> f32 {
    match row {
        Row::Start(_) | Row::Window { more: true } => 44.0,
        Row::Person(..) if list.filter.is_none() => 44.0,
        Row::AsTyped(_) | Row::History(..) => 32.0,
        _ => 28.0,
    }
}

/// The list's groups, from the top of `ui`. What was clicked, if anything.
fn list_rows(ui: &mut Ui, t: &Theme, store: &Store, list: &List, chosen: Option<usize>, moved: bool) -> Option<Act> {
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let mut act = None;
    let mut i = 0;
    ui.add_space(12.0);
    for group in &list.groups {
        if i > 0 && group.title.is_some() {
            let (r, _) = ui.allocate_exact_size(vec2(LIST_W, 17.0), Sense::hover());
            ui.painter().hline(r.x_range(), r.top() + 8.5, Stroke::new(1.0_f32, t.border_subtle));
        }
        if let Some(title) = group.title {
            let (r, _) = ui.allocate_exact_size(vec2(LIST_W, 29.0), Sense::hover());
            let r = r.shrink2(vec2(16.0, 4.0));
            ui.painter().text(r.left_center(), Align2::LEFT_CENTER, crate::i18n::tr(title), bold_font(12.0), t.interactive_normal);
            if title == "History" {
                // Discord's bin, which clears it.
                let bin = Rect::from_center_size(pos2(r.right() - 8.0, r.center().y), vec2(24.0, 24.0));
                let b = ui.interact(bin, egui::Id::new("search_history_clear"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                crate::ui::a11y(&b, egui::WidgetType::Button, crate::i18n::tr("Clear Search History"));
                let color = if b.hovered() { t.interactive_hover } else { t.interactive_normal };
                crate::ui::paint_icon(ui.painter(), Rect::from_center_size(bin.center(), vec2(18.0, 18.0)), icon::DELETE, color);
                if b.on_hover_text(crate::i18n::tr("Clear Search History")).clicked() {
                    act = Some(Act::ForgetAll);
                }
            }
        }
        for (n, row) in group.rows.iter().enumerate() {
            if n > 0 && group.title.is_some() {
                ui.add_space(4.0);
            }
            let (r, resp) = ui.allocate_exact_size(vec2(LIST_W, row_height(list, row)), Sense::click());
            let r = r.shrink2(vec2(8.0, 0.0));
            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
            crate::ui::a11y(&resp, egui::WidgetType::SelectableLabel, spoken(row));
            // (Pointed at isn't chosen: Enter searches for what's typed,
            // wherever the pointer happens to be.)
            let lit = resp.hovered() || chosen == Some(i);
            if lit {
                ui.painter().rect_filled(r, 8.0, t.bg_hover);
            }
            if moved && chosen == Some(i) {
                // (The first and the last bring what's above and below along.)
                let more = if i == 0 { 60.0 } else { 12.0 };
                ui.scroll_to_rect(r.expand2(vec2(0.0, more)), None);
            }
            let mut forget = false;
            let inside = r.shrink2(vec2(8.0, 4.0));
            let inside = if let (Row::History(q, _), true) = (row, lit) {
                // An × takes one out (Discord's "Remove from Search History").
                let x = Rect::from_center_size(pos2(r.right() - 16.0, r.center().y), vec2(24.0, 24.0));
                let b = ui.interact(x, egui::Id::new(("search_history_x", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                crate::ui::a11y(&b, egui::WidgetType::Button, crate::i18n::tr("Remove from Search History"));
                let color = if b.hovered() { t.interactive_hover } else { t.interactive_normal };
                crate::ui::paint_icon(ui.painter(), Rect::from_center_size(x.center(), vec2(16.0, 16.0)), icon::CLOSE, color);
                forget = b.hovered();
                if b.on_hover_text(crate::i18n::tr("Remove from Search History")).clicked() {
                    act = Some(Act::Forget(q.clone()));
                }
                inside.with_max_x(x.left() - 4.0)
            } else {
                inside
            };
            paint_row(ui, t, store, inside, list, row);
            if resp.clicked() && !forget {
                act = Some(Act::Take(i));
            }
            i += 1;
        }
    }
    ui.add_space(12.0);
    act
}

/// A filter's icon, what it does, and what follows its name.
fn described(filter: Filter) -> (&'static str, &'static str, &'static str) {
    match filter {
        Filter::From => ("account", "From a specific user", "user"),
        Filter::In => ("#", "Sent in a specific channel", "channel"),
        Filter::Has => ("search-has", "Includes a specific type of data", "link, embed or file"),
        Filter::Mentions => ("search-at", "Mentions a specific user", "user"),
        Filter::Before | Filter::During | Filter::After => ("calendar", "When the message was sent", "specific date"),
        Filter::Pinned => ("pin", "If the message is pinned or not", "true or false"),
        _ => ("account", "Sent by any of the selected types of author", "user, bot or webhook"),
    }
}

/// `row` for a screen reader.
fn spoken(row: &Row) -> String {
    let pieces = |p: &[Piece]| p.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join(" ");
    match row {
        Row::AsTyped(p) => crate::i18n::trf("Search for {value}", &[("value", &pieces(p))]),
        Row::Here(r) => crate::i18n::trf("Find in {channelName}", &[("channelName", &r.name)]),
        Row::Start(f) => crate::i18n::tr(described(*f).1).to_string(),
        Row::Window { more: true } => crate::i18n::tr("More filters").to_string(),
        Row::Window { more: false } => crate::i18n::tr("Add search filters").to_string(),
        Row::Person(f, p) => format!("{} {} {}", f.key(), p.name, p.user.username),
        Row::Room(f, r) => format!("{} {}", f.key(), r.name),
        Row::Value(v) => v.clone(),
        Row::History(_, p) => pieces(p),
    }
}

/// Draws a 20 px icon at `at`: one of the settings' drawings, or a glyph.
fn paint_mark(ui: &Ui, t: &Theme, at: Rect, name: &str) {
    match name {
        "#" => crate::ui::paint_icon(ui.painter(), at, icon::HASH, t.text_muted),
        "calendar" => crate::ui::paint_icon(ui.painter(), at, icon::CALENDAR, t.text_muted),
        "pin" => crate::ui::paint_icon(ui.painter(), at, icon::PIN, t.text_muted),
        "find" => {
            ui.painter().text(at.center(), Align2::CENTER_CENTER, icon::SEARCH, icon_font(15.0), t.text_muted);
        }
        name => {
            if let Some(src) = crate::ui::settings_icons::icon(name, t.text_muted) {
                egui::Image::new(src).paint_at(ui, at);
            }
        }
    }
}

/// `text` from `at` (its left end and middle), cut to end before `end`.
/// Where it ends.
fn paint_text(ui: &Ui, at: Pos2, text: &str, font: egui::FontId, color: egui::Color32, end: f32) -> f32 {
    let shown = crate::ui::elide_text_emoji(ui, text, &font, (end - at.x).max(0.0));
    crate::ui::paint_text_emoji(ui, ui.painter(), at, &shown, font, color).right()
}

/// A channel's picture in `at`: a DM's or group's face, or the kind's icon.
pub(super) fn paint_room(ui: &Ui, t: &Theme, store: &Store, id: Id, at: Rect) {
    let Some(c) = store.channels.get(&id) else { return crate::ui::paint_icon(ui.painter(), at, icon::HASH, t.text_muted) };
    match c.kind {
        channel_kind::DM | channel_kind::GROUP_DM => {
            let url = match c.recipients.first().filter(|_| c.kind == channel_kind::DM) {
                Some(u) => crate::ui::avatar_uri(u, 32, false),
                None => crate::ui::group_dm_icon(ui.ctx(), c, 32),
            };
            crate::ui::paint_avatar(ui, at, Some(url), "");
        }
        kind => crate::ui::paint_icon(ui.painter(), at, crate::ui::channel_icon(kind), t.text_muted),
    }
}

/// A row's contents in `r`: a 20 px icon, and what it says 8 px after it.
fn paint_row(ui: &Ui, t: &Theme, store: &Store, r: Rect, list: &List, row: &Row) {
    let mark = Rect::from_center_size(pos2(r.left() + 10.0, r.center().y), vec2(20.0, 20.0));
    let left = r.left() + 28.0;
    let one = pos2(left, r.center().y);
    let (first, second) = (pos2(left, r.top() + 9.0), pos2(left, r.top() + 27.0));
    let two_lines = |icon: &str, title: &str, key: &str, hint: &str| {
        paint_mark(ui, t, mark, icon);
        paint_text(ui, first, title, medium(14.0), t.header_primary, r.right());
        let after = if key.is_empty() { left } else { paint_text(ui, second, key, bold_font(14.0), t.interactive_normal, r.right()) + 4.0 };
        paint_text(ui, pos2(after, second.y), hint, medium(14.0), t.text_muted, r.right());
    };
    // A sentence with something drawn in its place.
    let around = |text: &str, hole: &str| text.split_once(hole).map_or((text.to_string(), String::new()), |(a, b)| (a.to_string(), b.to_string()));
    match row {
        Row::AsTyped(pieces) => {
            paint_mark(ui, t, mark, "find");
            let (before, after) = around(crate::i18n::tr("Search for {value}"), "{value}");
            let x = if before.is_empty() { left } else { paint_text(ui, one, before.trim_end(), medium(14.0), t.header_primary, r.right()) + 8.0 };
            let x = paint_pieces(ui, t, store, pos2(x, one.y), pieces, r.right());
            paint_text(ui, pos2(x, one.y), after.trim_start(), medium(14.0), t.header_primary, r.right());
        }
        Row::History(_, pieces) => {
            paint_mark(ui, t, mark, "find");
            paint_pieces(ui, t, store, one, pieces, r.right());
        }
        Row::Here(room) => {
            paint_mark(ui, t, mark, "find");
            let (before, after) = around(crate::i18n::tr("Find in {channelName}"), "{channelName}");
            let x = if before.is_empty() { left } else { paint_text(ui, one, before.trim_end(), medium(14.0), t.header_primary, r.right()) + 4.0 };
            paint_room(ui, t, store, room.id, Rect::from_center_size(pos2(x + 8.0, one.y), vec2(16.0, 16.0)));
            let x = paint_text(ui, pos2(x + 20.0, one.y), &room.name, bold_font(14.0), t.header_primary, r.right()) + 4.0;
            paint_text(ui, pos2(x, one.y), after.trim_start(), medium(14.0), t.header_primary, r.right());
        }
        Row::Start(filter) => {
            let (icon, title, hint) = described(*filter);
            two_lines(icon, crate::i18n::tr(title), filter.key(), crate::i18n::tr(hint));
        }
        Row::Window { more: true } => two_lines("search-more", crate::i18n::tr("More filters"), "", crate::i18n::tr("dates, author type, and more")),
        Row::Window { more: false } => {
            paint_mark(ui, t, mark, "search-more");
            paint_text(ui, one, crate::i18n::tr("Add search filters"), medium(14.0), t.header_primary, r.right());
        }
        Row::Person(filter, p) => {
            let face = Some(crate::ui::avatar_uri(&p.user, 32, false));
            if list.filter.is_some() {
                crate::ui::paint_avatar(ui, mark, face, &p.name);
                let x = paint_text(ui, one, &p.name, bold_font(14.0), t.text_normal, r.right());
                paint_text(ui, pos2(x + 4.0, one.y), &p.user.username, medium(14.0), t.interactive_normal, r.right());
                return;
            }
            paint_mark(ui, t, mark, if *filter == Filter::Mentions { "search-at" } else { "account" });
            crate::ui::paint_avatar(ui, Rect::from_center_size(pos2(left + 8.0, first.y), vec2(16.0, 16.0)), face, &p.name);
            paint_text(ui, pos2(left + 20.0, first.y), &p.name, bold_font(14.0), t.text_normal, r.right());
            let x = paint_text(ui, second, filter.key(), bold_font(14.0), t.interactive_normal, r.right());
            paint_text(ui, pos2(x + 4.0, second.y), &p.user.username, medium(14.0), t.text_muted, r.right());
        }
        Row::Room(filter, room) => {
            if list.filter.is_some() {
                paint_room(ui, t, store, room.id, mark);
                paint_text(ui, one, &room.name, bold_font(14.0), t.header_primary, r.right());
                return;
            }
            paint_mark(ui, t, mark, "#");
            let x = paint_text(ui, one, filter.key(), medium(14.0), t.header_primary, r.right()) + 4.0;
            paint_room(ui, t, store, room.id, Rect::from_center_size(pos2(x + 8.0, one.y), vec2(16.0, 16.0)));
            paint_text(ui, pos2(x + 20.0, one.y), &room.name, bold_font(14.0), t.header_primary, r.right());
        }
        Row::Value(v) => {
            let glyph = match list.filter {
                Some(Filter::Has) => Some(super::filters::has_glyph(v)),
                Some(Filter::AuthorType) => Some(super::filters::author_glyph(v)),
                _ => None,
            };
            let at = match glyph {
                Some(g) => {
                    ui.painter().text(mark.center(), Align2::CENTER_CENTER, g, icon_font(17.0), t.text_muted);
                    one
                }
                None => pos2(r.left(), one.y),
            };
            paint_text(ui, at, v, medium(14.0), t.header_primary, r.right());
        }
    }
}

/// A search's parts from `at` (left, middle): each on a grey tag, a filter
/// and its value as one. Where the next thing goes.
fn paint_pieces(ui: &Ui, t: &Theme, store: &Store, at: Pos2, pieces: &[Piece], end: f32) -> f32 {
    let mut x = at.x;
    for p in pieces {
        if x + 20.0 > end {
            break;
        }
        // (6 px in, 2 px where a filter and its value touch.)
        let (before, after) = match p.look {
            Look::Words => (6.0, 6.0),
            Look::Filter => (6.0, 2.0),
            _ => (2.0, 6.0),
        };
        let below = ui.painter().add(Shape::Noop);
        let mut to = x + before;
        let face = Rect::from_center_size(pos2(to + 8.0, at.y), vec2(16.0, 16.0));
        match &p.look {
            Look::Person(u) => crate::ui::paint_avatar(ui, face, Some(crate::ui::avatar_uri(u, 32, false)), &u.username),
            Look::Room(id) => paint_room(ui, t, store, *id, face),
            _ => {}
        }
        if matches!(p.look, Look::Person(_) | Look::Room(_)) {
            to += 20.0;
        }
        let right = paint_text(ui, pos2(to, at.y), &p.text, bold_font(14.0), t.header_primary, end - after) + after;
        let (first, last) = (!matches!(p.look, Look::Words | Look::Filter), matches!(p.look, Look::Filter));
        let round = |square: bool| if square { 0.0 } else { 4.0 };
        let rounding = egui::Rounding { nw: round(first), sw: round(first), ne: round(last), se: round(last) };
        ui.painter().set(below, Shape::rect_filled(Rect::from_x_y_ranges(x..=right, at.y - 12.0..=at.y + 12.0), rounding, t.controls.active));
        x = right + if last { 0.0 } else { 8.0 };
    }
    x
}

#[cfg(test)]
mod tests {
    use super::super::names::tests::{store, LARS};
    use super::*;

    /// The list for `text`, its caret at the end: titles, and what each row
    /// writes or stands for.
    fn shown(store: &Store, text: &str) -> Vec<(Option<&'static str>, Vec<String>)> {
        let list = Place::new(store, Id(200), false).list(text, text.len(), &["from: lars_holm cat".into()], false);
        list.groups.iter().map(|g| (g.title, g.rows.iter().map(|r| said(text, &list, r)).collect())).collect()
    }

    fn said(text: &str, list: &List, row: &Row) -> String {
        match row {
            Row::AsTyped(_) => "as typed".into(),
            Row::Window { more } => if *more { "more filters" } else { "add filters" }.into(),
            _ => picked(text, list, row).unwrap().0,
        }
    }

    fn group(title: &'static str, rows: &[&str]) -> (Option<&'static str>, Vec<String>) {
        (Some(title).filter(|t| !t.is_empty()), rows.iter().map(|r| r.to_string()).collect())
    }

    #[test]
    fn an_empty_box_offers_filters_and_past_searches() {
        let filters = ["from: ", "in: ", "has: ", "mentions: ", "more filters"];
        assert_eq!(shown(&store(), ""), [group("Filters", &filters), group("History", &["from: lars_holm cat"])]);
    }

    /// An ID pasted in the box is offered as the person it belongs to, with
    /// their username filled in.
    #[test]
    fn a_pasted_id_is_offered_as_its_person() {
        let id = LARS.to_string();
        let expected = [group("", &["as typed", "add filters"]), group("From User", &["from: lars_holm "]), group("Mentions User", &["mentions: lars_holm "])];
        assert_eq!(shown(&store(), &id), expected);
        // Only the ID is replaced.
        let text = format!("cats has: image {id}");
        assert_eq!(shown(&store(), &text)[1], group("From User", &["cats has: image from: lars_holm "]));
        // As a filter's value it's filled in too.
        assert_eq!(shown(&store(), &format!("from: {id}")), [group("From User", &["from: lars_holm "])]);
    }

    #[test]
    fn words_offer_who_and_where_they_may_mean() {
        let s = store();
        let list = shown(&s, "gen");
        assert_eq!(list[0], group("", &["as typed", "add filters"]));
        assert_eq!(list.last().unwrap(), &group("In Channel", &["in: general ", "in: general~1 ", "in: general "]));
        // Nothing goes by that name: the filters.
        assert_eq!(shown(&s, "xyz"), [group("", &["as typed"]), group("Filters", &["xyz from: ", "xyz in: ", "xyz has: ", "xyz mentions: ", "more filters"])]);
        // On the way to a filter's name.
        assert_eq!(shown(&s, "cat dur").last().unwrap().1[0], "cat during: ");
        // After a finished filter: what's typed so far, and more filters.
        assert_eq!(shown(&s, "from: lars_holm ")[1].1[1], "from: lars_holm in: ");
    }

    #[test]
    fn a_filters_values_are_offered() {
        let s = store();
        assert_eq!(shown(&s, "in: road"), [group("In Channel", &["in: \"Road Trip\" "])]);
        assert_eq!(shown(&s, "has: e"), [group("Message Contains", &["has: embed "])]);
        assert_eq!(shown(&s, "has:-im"), [group("Message Contains", &["has: -image "])]);
        assert_eq!(shown(&s, "pinned: "), [group("Pinned", &["pinned: true ", "pinned: false "])]);
        assert_eq!(shown(&s, "authorType: w"), [group("Author Type", &["authorType: webhook "])]);
        // A date: the calendar, on what's typed so far or today.
        let day = |text: &str| Place::new(&s, Id(200), false).list(text, text.len(), &[], false).day;
        assert_eq!(day("before: 2026-01-02"), NaiveDate::from_ymd_opt(2026, 1, 2));
        assert_eq!(day("during: "), Some(today()));
        assert_eq!(day("cats"), None);
    }

    /// Streamer Mode: nobody is named, and no searches made before.
    #[test]
    fn hiding_names_offers_none() {
        let s = store();
        let place = Place::new(&s, Id(200), false);
        let titles = |text: &str| place.list(text, text.len(), &["cat".into()], true).groups.iter().filter_map(|g| g.title).collect::<Vec<_>>();
        assert_eq!(titles(""), ["Filters"]);
        assert_eq!(titles(&LARS.to_string()), ["Filters"]);
        assert_eq!(titles("from: la"), [""; 0]);
        assert!(!place.list("", 0, &[], true).rows().any(|r| matches!(r, Row::Start(Filter::From | Filter::Mentions))));
    }

    #[test]
    fn a_pick_goes_where_its_part_was() {
        let put = |text: &str, from, to, what| written(text, from, to, what);
        assert_eq!(put("", 0, 0, "from:"), ("from: ".into(), 6));
        assert_eq!(put("from:lar has: link", 5, 8, "lars_holm"), ("from: lars_holm has: link".into(), 16));
        assert_eq!(put("cats", 4, 4, "from:"), ("cats from: ".into(), 11));
        assert_eq!(put("from: vr 964", 8, 12, "in: general"), ("from: vr in: general ".into(), 21));
    }

    #[test]
    fn the_arrow_keys_go_round_the_list() {
        let s = store();
        let mut suggest = SearchSuggest::default();
        suggest.step(true);
        assert_eq!(suggest.chosen(), None, "no list, no row");
        let text = LARS.to_string();
        let list = Place::new(&s, Id(200), false).list(&text, text.len(), &[], false);
        suggest.shown = Some(((text, 18, Held::default()), Rc::new(list)));
        assert_eq!((suggest.rows(), suggest.offered()), (4, Some(2)), "Tab takes the person");
        suggest.step(false);
        assert_eq!(suggest.chosen(), Some(3));
        suggest.step(true);
        assert_eq!(suggest.chosen(), Some(0));
    }
}
