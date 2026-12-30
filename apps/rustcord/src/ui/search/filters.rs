//! Discord web's search Filters window (its SearchFiltersModal, read from
//! Discord web 2026-12-14): every filter of the search box as a form. It's
//! filled from the text in the box, and Apply writes the text back the way
//! Discord does ("from: name in: channel … words") and runs the search.
//!
//! The window is Mana's medium modal: 480 px, 12 px corners, a 20 px
//! semibold title 16 px from the top; fields 20 px apart, each a 16/20
//! label, a 14/18 subtle line under it and a 40 px box; "Clear Filters" on
//! the left of the footer, Cancel and Apply Filters on the right.

use super::days::{self, calendar};
use super::names::{Person, Place};
use super::parts::unquoted;
use super::suggest::Held;
use super::{filter_value, known_value, parse_date, same, today, words, Filter, AUTHOR_TYPES, HAS};
use crate::app::RustCord;
use crate::store::Store;
use crate::style::{icon, icon_font, Theme};
use chrono::NaiveDate;
use discord::model::{Id, User};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Frame, Key, Margin, Order, Rect, Sense, Stroke, Ui};
use std::rc::Rc;

/// What a date filter asks: Discord's Before, After and During.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum When {
    Before,
    After,
    During,
}

impl When {
    const ALL: [When; 3] = [When::Before, When::After, When::During];

    fn filter(self) -> Filter {
        match self {
            When::Before => Filter::Before,
            When::After => Filter::After,
            When::During => Filter::During,
        }
    }

    fn label(self) -> &'static str {
        match self {
            When::Before => "Before",
            When::After => "After",
            When::During => "During",
        }
    }
}

/// A box in the window whose list can be open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    From,
    Mentions,
    In,
    Has,
    /// The Before / After / During of date row `n`, and its day.
    When(usize),
    Day(usize),
    Author,
    Pinned,
}

/// Discord lets a search name up to four dates.
const MAX_DATES: usize = 4;
const W: f32 = 480.0;
const PAD: f32 = 24.0;
const ROW_H: f32 = 40.0;
const LIST_MAX_H: f32 = 320.0;
const MAX_OPTIONS: usize = 25;

/// The window's state while it's open.
pub struct SearchFilters {
    ch: Id,
    from: Vec<String>,
    mentions: Vec<String>,
    in_: Vec<String>,
    has: Vec<String>,
    dates: Vec<(When, NaiveDate)>,
    author: Vec<String>,
    pinned: Option<bool>,
    /// The words (and filters the window has no field for), kept as they are.
    rest: String,
    /// The filters as they were opened: Apply waits for a change.
    start: String,
    open: Option<Field>,
    /// What's typed into the open box, narrowing its list.
    typed: String,
    /// The option Enter takes: the first of what's typed, or the one the
    /// arrow keys are on.
    chosen: Option<usize>,
    /// The month the open calendar shows.
    month: Option<NaiveDate>,
    shown: Option<Rc<Shown>>,
}

impl SearchFilters {
    /// The window for a search from `ch`, filled in from `text`.
    pub fn new(ch: Id, text: &str) -> Self {
        let mut f = SearchFilters {
            ch,
            from: Vec::new(),
            mentions: Vec::new(),
            in_: Vec::new(),
            has: Vec::new(),
            dates: Vec::new(),
            author: Vec::new(),
            pinned: None,
            rest: String::new(),
            start: String::new(),
            open: None,
            typed: String::new(),
            chosen: None,
            month: None,
            shown: None,
        };
        let mut rest = Vec::new();
        let push = |list: &mut Vec<String>, v: String| {
            if !v.is_empty() && !list.iter().any(|x| same(x, &v)) {
                list.push(v);
            }
        };
        for (filter, v) in words(text) {
            match filter {
                None => rest.push(v),
                Some(Filter::From) => push(&mut f.from, v.trim_start_matches('@').to_string()),
                Some(Filter::Mentions) => push(&mut f.mentions, v.trim_start_matches('@').to_string()),
                Some(Filter::In) => push(&mut f.in_, v.trim_start_matches('#').to_string()),
                Some(Filter::Has) => {
                    if known_value(&v, HAS).is_some() {
                        push(&mut f.has, v.to_lowercase());
                    }
                }
                Some(Filter::AuthorType) => {
                    if known_value(&v, AUTHOR_TYPES.map(|t| (t, t))).is_some() {
                        push(&mut f.author, v.to_lowercase());
                    }
                }
                Some(Filter::Pinned) => match v.to_lowercase().as_str() {
                    "true" => f.pinned = Some(true),
                    "false" => f.pinned = f.pinned.or(Some(false)),
                    _ => {}
                },
                Some(date @ (Filter::Before | Filter::After | Filter::During)) => {
                    let when = When::ALL.into_iter().find(|w| w.filter() == date).unwrap_or(When::Before);
                    if let Some(day) = parse_date(&v).filter(|_| f.dates.len() < MAX_DATES) {
                        f.dates.push((when, day));
                    }
                }
                Some(other @ (Filter::LinkFrom | Filter::FileType | Filter::FileName)) => rest.push(format!("{} {}", other.key(), filter_value(&v))),
            }
        }
        f.rest = rest.join(" ");
        f.start = f.filter_text();
        f
    }

    /// How many filters are set (the "Filters (N)" of Discord's button).
    pub fn count(&self) -> usize {
        self.from.len() + self.mentions.len() + self.in_.len() + self.has.len() + self.dates.len() + self.author.len() + usize::from(self.pinned.is_some())
    }

    /// The filters as search-box text, in Discord's order: from, mentions,
    /// in, has, the dates, pinned, author type.
    fn filter_text(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        let mut put = |f: Filter, v: &str| out.push(format!("{} {}", f.key(), filter_value(v)));
        for v in &self.from {
            put(Filter::From, v);
        }
        for v in &self.mentions {
            put(Filter::Mentions, v);
        }
        for v in &self.in_ {
            put(Filter::In, v);
        }
        for v in &self.has {
            put(Filter::Has, v);
        }
        for (when, day) in &self.dates {
            put(when.filter(), &day.format("%Y-%m-%d").to_string());
        }
        if let Some(p) = self.pinned {
            put(Filter::Pinned, if p { "true" } else { "false" });
        }
        for v in &self.author {
            put(Filter::AuthorType, v);
        }
        out.join(" ")
    }

    /// The whole search as Apply writes it: the filters, then the words.
    fn query(&self) -> String {
        format!("{} {}", self.filter_text(), self.rest).trim().to_string()
    }

    fn clear(&mut self) {
        self.from.clear();
        self.mentions.clear();
        self.in_.clear();
        self.has.clear();
        self.dates.clear();
        self.author.clear();
        self.pinned = None;
        self.close_list();
    }

    fn open_list(&mut self, field: Field) {
        self.close_list();
        self.open = Some(field);
    }

    fn close_list(&mut self) {
        (self.open, self.chosen, self.month) = (None, None, None);
        self.typed.clear();
    }

    fn values(&mut self, field: Field) -> Option<&mut Vec<String>> {
        Some(match field {
            Field::From => &mut self.from,
            Field::Mentions => &mut self.mentions,
            Field::In => &mut self.in_,
            Field::Has => &mut self.has,
            Field::Author => &mut self.author,
            Field::Pinned | Field::When(_) | Field::Day(_) => return None,
        })
    }

    fn picked(&self, field: Field, value: &str) -> bool {
        match field {
            Field::From => self.from.iter().any(|v| same(v, value)),
            Field::Mentions => self.mentions.iter().any(|v| same(v, value)),
            Field::In => self.in_.iter().any(|v| same(v, value)),
            Field::Has => self.has.iter().any(|v| v == value),
            Field::Author => self.author.iter().any(|v| v == value),
            Field::Pinned => self.pinned.is_some_and(|p| (if p { "true" } else { "false" }) == value),
            Field::When(i) => self.dates.get(i).is_some_and(|(w, _)| w.label() == value),
            Field::Day(_) => false,
        }
    }

    /// An option of `field` clicked: a list toggles it, one-choice boxes
    /// take it and close.
    fn pick(&mut self, field: Field, value: &str) {
        match field {
            Field::Pinned => {
                self.pinned = Some(value == "true");
                self.close_list();
            }
            Field::When(i) => {
                if let (Some(row), Some(when)) = (self.dates.get_mut(i), When::ALL.into_iter().find(|w| w.label() == value)) {
                    row.0 = when;
                }
                self.close_list();
            }
            _ => {
                let Some(list) = self.values(field) else { return };
                if let Some(at) = list.iter().position(|v| same(v, value)) {
                    list.remove(at);
                } else {
                    list.push(value.to_string());
                }
                self.typed.clear();
                self.chosen = None;
            }
        }
    }
}

/// What leads an option or a tag.
#[derive(Clone)]
enum Lead {
    None,
    Avatar(Box<User>),
    /// A channel, or a DM.
    Room(Id),
    Glyph(&'static str),
}

/// One option of a box's list.
struct Opt {
    value: String,
    label: String,
    /// A username after the name, in the muted colour.
    trailing: Option<String>,
    lead: Lead,
}

/// A value chosen, as its box shows it.
struct Tag {
    value: String,
    label: String,
    lead: Lead,
}

/// The tags and options the window shows, for what's in it and what the
/// store holds: worked out when one of them changes.
struct Shown {
    of: (Held, String, Option<Field>, String),
    from: Vec<Tag>,
    mentions: Vec<Tag>,
    in_: Vec<Tag>,
    has: Vec<Tag>,
    author: Vec<Tag>,
    options: Vec<Opt>,
}

/// Discord's icon for a `has:` value (with or without a "-" in front).
pub(super) fn has_glyph(v: &str) -> &'static str {
    match v.trim_start_matches('-') {
        "image" => "\u{E8B9}",
        "video" => "\u{E714}",
        "link" => icon::LINK,
        "file" => icon::FILE,
        "embed" => icon::EMBED,
        "sound" => "\u{E995}",
        "poll" => icon::POLLS,
        "sticker" => icon::STICKER,
        _ => icon::FORWARD,
    }
}

pub(super) fn author_glyph(v: &str) -> &'static str {
    match v.trim_start_matches('-') {
        "bot" => icon::ROBOT,
        "webhook" => icon::WEBHOOK,
        _ => icon::USER,
    }
}

/// A box's fill and edge (Discord's --input-background, --input-border).
fn box_colors(t: &Theme, open: bool, hovered: bool) -> (Color32, Color32) {
    let edge = if open {
        t.accent
    } else if hovered {
        t.interactive_muted
    } else {
        t.border_subtle
    };
    (t.input_bg, edge)
}

/// What `search_filters_ui` was asked to do this frame.
enum Done {
    Keep,
    Close,
    Apply(String),
}

impl RustCord {
    /// Opens the Filters window on what's in the search box.
    pub(crate) fn open_search_filters(&mut self, ch: Id) {
        self.search_suggest = Default::default();
        self.search_filters = Some(SearchFilters::new(ch, &self.search_input));
    }

    /// How many filters the search box's text names.
    pub(crate) fn search_filter_count(&self) -> usize {
        words(&self.search_input).iter().filter(|(f, v)| f.is_some() && !v.is_empty()).count()
    }

    /// The Filters window, while it's open.
    pub(crate) fn search_filters_ui(&mut self, ctx: &egui::Context) {
        let Some(mut form) = self.search_filters.take() else { return };
        match self.filters_window(ctx, &mut form) {
            Done::Keep => self.search_filters = Some(form),
            Done::Close => {}
            Done::Apply(query) => {
                if query.is_empty() {
                    // Nothing left to look for: the results close, as on Discord.
                    self.clear_search();
                } else {
                    self.search_input = query;
                    self.search_suggest.run = true;
                }
            }
        }
    }

    fn filters_window(&mut self, ctx: &egui::Context, f: &mut SearchFilters) -> Done {
        let t = self.theme.clone();
        let ch = f.ch;
        let in_guild = self.store.channels.get(&ch).is_some_and(|c| c.guild_id.is_some());
        // Streamer Mode hiding personal information: no fields that name
        // people or DMs (Discord's eligible filters leave them out).
        let people = !crate::streamer::hides_personal();
        let show_in = in_guild || (self.cross_dm_search(ch) && people);
        // Members not met yet: Discord is asked for those matching what's typed.
        if matches!(f.open, Some(Field::From | Field::Mentions)) {
            self.search_lookup(ch, f.typed.trim());
        }
        let shown = self.filters_shown(f);
        let me = self.store.me.as_ref().map(|u| u.username.clone()).unwrap_or_else(|| "username".into());
        let here = self.store.channels.get(&ch).and_then(|c| c.name.clone()).filter(|_| in_guild).unwrap_or_else(|| "general".into());
        let mut done = Done::Keep;
        let mut list_at: Option<Rect> = None;
        let escape = ctx.input(|i| i.key_pressed(Key::Escape));
        if escape {
            if f.open.is_some() {
                f.close_list();
            } else {
                return Done::Close;
            }
        }
        let inner = W - 2.0 - 2.0 * PAD;
        let mut closed = false;
        let dimmed = super::super::guild_pages::modal_frame(ctx, &t, "search_filters", W - 2.0, |ui| {
            // The title 24 px down, Discord's 40 px close button 8 px from
            // the corner, then a line 16 px under the header.
            let (head, _) = ui.allocate_exact_size(vec2(W - 2.0, 56.0), Sense::hover());
            ui.painter().text(pos2(head.left() + PAD, head.top() + 24.0 + 12.0), Align2::LEFT_CENTER, crate::i18n::tr("Filters"), crate::style::bold_font(20.0), t.header_primary);
            let x = Rect::from_min_size(pos2(head.right() - 8.0 - 40.0, head.top() + 8.0), vec2(40.0, 40.0));
            let xr = ui.interact(x, egui::Id::new("search_filters_close"), Sense::click());
            super::super::a11y(&xr, egui::WidgetType::Button, crate::i18n::tr("Close"));
            if xr.hovered() {
                ui.painter().rect_filled(x, 8.0, t.bg_hover);
            }
            ui.painter().text(x.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(16.0), if xr.hovered() { t.header_primary } else { t.interactive_normal });
            closed = xr.on_hover_cursor(CursorIcon::PointingHand).clicked();
            ui.add_space(16.0);
            let y = ui.cursor().top() + 0.5;
            ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, crate::style::overlay(0.12)));
            ui.add_space(1.0);
            let max_h = (ctx.screen_rect().height() - 260.0).max(200.0);
            crate::ui::scroll::vertical().id_salt("search_filters_body").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                Frame::none().inner_margin(Margin { left: PAD, right: PAD, top: 24.0, bottom: 20.0 }).show(ui, |ui| {
                    ui.set_width(inner);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut gap = false;
                    let mut section = |ui: &mut Ui, label: &str, sub: &str| {
                        // 20 px between sections, as Discord web draws them.
                        if gap {
                            ui.add_space(20.0);
                        }
                        gap = true;
                        heading(ui, &t, label, sub);
                    };
                    let field = |ui: &mut Ui, f: &mut SearchFilters, field: Field, placeholder: &str, opts_rect: &mut Option<Rect>| {
                        let tags: &[Tag] = match field {
                            Field::From => &shown.from,
                            Field::Mentions => &shown.mentions,
                            Field::In => &shown.in_,
                            Field::Has => &shown.has,
                            _ => &shown.author,
                        };
                        let r = multi_box(ui, &t, &self.store, f, field, tags, placeholder);
                        if f.open == Some(field) {
                            *opts_rect = Some(r);
                        }
                    };
                    if people {
                        section(ui, "From", "Sent by any of the selected users");
                        field(ui, f, Field::From, &crate::i18n::trf("ex. {username}", &[("username", &me)]), &mut list_at);
                    }
                    if show_in {
                        let sub = if in_guild { "Sent in any of the selected channels" } else { "Sent in any of the selected DMs" };
                        section(ui, "In", sub);
                        field(ui, f, Field::In, &crate::i18n::trf("ex. {channelName}", &[("channelName", &here)]), &mut list_at);
                    }
                    section(ui, "Has", "Includes any of the selected types of data");
                    field(ui, f, Field::Has, crate::i18n::tr("Any content"), &mut list_at);
                    if people {
                        section(ui, "Mentions", "Mentions any of the selected users");
                        field(ui, f, Field::Mentions, &crate::i18n::trf("ex. {username}", &[("username", &me)]), &mut list_at);
                    }
                    section(ui, "Date", "When the message was sent");
                    if let Some(r) = date_rows(ui, &t, f) {
                        list_at = Some(r);
                    }
                    if in_guild {
                        section(ui, "Author Type", "Sent by any of the selected types of author");
                        field(ui, f, Field::Author, crate::i18n::tr("ex. Bot"), &mut list_at);
                    }
                    section(ui, "Pinned", "If the message is pinned or not");
                    if let Some(r) = pinned_box(ui, &t, f) {
                        list_at = Some(r);
                    }
                });
            });
            // Footer: Clear Filters on the left; Cancel and Apply on the right.
            Frame::none().inner_margin(Margin { left: PAD, right: PAD, top: 16.0, bottom: 24.0 }).show(ui, |ui| {
                ui.set_width(inner);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let n = f.count();
                    let clear = if n == 0 { crate::i18n::tr("Clear Filters").to_string() } else { format!("{} ({n})", crate::i18n::tr("Clear Filters")) };
                    let (r, resp) = ui.allocate_exact_size(vec2(0.0, ROW_H), Sense::hover());
                    let g = ui.painter().layout_no_wrap(clear, crate::style::medium(16.0), t.text_link);
                    let hit = Rect::from_min_size(pos2(r.left(), r.center().y - g.size().y / 2.0), g.size());
                    let link = ui.interact(hit, egui::Id::new("search_filters_clear"), if n > 0 { Sense::click() } else { Sense::hover() });
                    let color = if n == 0 { t.text_muted } else { t.text_link };
                    ui.painter().galley(hit.min, g, color);
                    if n > 0 && link.hovered() {
                        ui.painter().hline(hit.x_range(), hit.bottom() - 1.0, Stroke::new(1.0_f32, color));
                    }
                    let _ = resp;
                    if link.on_hover_cursor(if n > 0 { CursorIcon::PointingHand } else { CursorIcon::Default }).clicked() {
                        f.clear();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let changed = f.filter_text() != f.start;
                        if super::super::button::Button::primary("Apply Filters").enabled(changed).show(ui, &t).clicked() {
                            done = Done::Apply(f.query());
                        }
                        if super::super::button::Button::secondary("Cancel").show(ui, &t).clicked() {
                            done = Done::Close;
                        }
                    });
                });
            });
        });
        let mut enter = ctx.input(|i| i.key_pressed(Key::Enter));
        if let (Some(field), Some(at)) = (f.open, list_at) {
            if let Field::Day(row) = field {
                if let Some(day) = day_list(ctx, &t, f, row, at) {
                    f.dates[row].1 = day;
                    f.close_list();
                }
            } else {
                let mut picked = options_list(ctx, &t, &self.store, f, field, at, &shown.options);
                if enter && picked.is_none() {
                    picked = f.chosen.and_then(|i| shown.options.get(i)).map(|o| o.value.clone());
                    enter = picked.is_none();
                }
                if let Some(v) = picked {
                    f.pick(field, &v);
                }
            }
            // A press anywhere but the box and its list closes the list.
            let list_rect = ctx.memory(|m| m.area_rect(egui::Id::new("search_filters_list")));
            let pressed_off = ctx.input(|i| i.pointer.any_pressed() && i.pointer.press_origin().is_some_and(|p| !at.contains(p) && !list_rect.is_some_and(|r| r.contains(p))));
            if pressed_off && f.open == Some(field) {
                f.close_list();
            }
        } else if f.open.is_some() && list_at.is_none() {
            f.close_list();
        }
        if closed || dimmed && f.open.is_none() {
            return Done::Close;
        }
        // Enter with nothing left to pick applies what's set (a button the
        // Tab key is on takes it itself).
        if enter && f.filter_text() != f.start && ctx.memory(|m| m.focused()).is_none() {
            return Done::Apply(f.query());
        }
        done
    }

    /// What the window shows for the values in `f`.
    fn filters_shown(&self, f: &mut SearchFilters) -> Rc<Shown> {
        let of = (self.search_held(f.ch), f.filter_text(), f.open, f.typed.clone());
        if let Some(shown) = f.shown.as_ref().filter(|s| s.of == of) {
            return shown.clone();
        }
        let place = self.search_from(f.ch);
        let tags = |values: &[String], looks: &dyn Fn(&str) -> Option<(String, Lead)>| -> Vec<Tag> {
            let tag = |v: &String| {
                let (label, lead) = looks(v).unwrap_or_else(|| (v.clone(), Lead::None));
                Tag { value: v.clone(), label, lead }
            };
            values.iter().map(tag).collect()
        };
        let person = |v: &str| place.named(v).map(|p| (p.name, Lead::Avatar(Box::new(p.user))));
        let room = |v: &str| place.rooms(v).first().and_then(|id| self.store.channels.get(id)).map(|c| (self.store.label(c), Lead::Room(c.id)));
        let shown = Rc::new(Shown {
            from: tags(&f.from, &person),
            mentions: tags(&f.mentions, &person),
            in_: tags(&f.in_, &room),
            has: tags(&f.has, &|v| Some((v.to_string(), Lead::Glyph(has_glyph(v))))),
            author: tags(&f.author, &|v| Some((v.to_string(), Lead::Glyph(author_glyph(v))))),
            options: f.open.map(|field| Self::filter_options(&place, f, field)).unwrap_or_default(),
            of,
        });
        f.shown = Some(shown.clone());
        shown
    }

    /// The options of `field`'s list, narrowed to what's typed.
    fn filter_options(place: &Place, f: &SearchFilters, field: Field) -> Vec<Opt> {
        let q = f.typed.trim().to_lowercase();
        let plain = |v: &str, lead: Lead| Opt { value: v.to_string(), label: v.to_string(), trailing: None, lead };
        match field {
            Field::From | Field::Mentions => {
                let person = |p: Person| Opt { value: unquoted(&p.written), label: p.name, trailing: Some(p.user.username.clone()), lead: Lead::Avatar(Box::new(p.user)) };
                place.people_like(f.typed.trim(), MAX_OPTIONS).into_iter().map(person).collect()
            }
            Field::In => place.rooms_like(f.typed.trim(), MAX_OPTIONS).into_iter().map(|r| Opt { value: unquoted(&r.written), label: r.name, trailing: None, lead: Lead::Room(r.id) }).collect(),
            Field::Has => HAS.iter().map(|(v, _)| *v).filter(|v| v.contains(&q)).map(|v| plain(v, Lead::Glyph(has_glyph(v)))).collect(),
            Field::Author => AUTHOR_TYPES.iter().filter(|v| v.contains(&q)).map(|v| plain(v, Lead::Glyph(author_glyph(v)))).collect(),
            Field::Pinned => ["true", "false"].iter().map(|v| plain(v, Lead::None)).collect(),
            Field::When(_) => When::ALL.iter().map(|w| Opt { value: w.label().into(), label: crate::i18n::tr(w.label()).into(), trailing: None, lead: Lead::None }).collect(),
            Field::Day(_) => Vec::new(),
        }
    }
}

/// A field's label and the line under it.
fn heading(ui: &mut Ui, t: &Theme, label: &str, sub: &str) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
    ui.painter().text(r.left_center(), Align2::LEFT_CENTER, crate::i18n::tr(label), crate::style::medium(16.0), t.header_primary);
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
    ui.painter().text(r.left_center(), Align2::LEFT_CENTER, crate::i18n::tr(sub), egui::FontId::proportional(14.0), t.interactive_normal);
    ui.add_space(8.0);
}

/// Paints what leads an option or a tag, `size` px, centred at `at`.
fn paint_lead(ui: &Ui, t: &Theme, store: &Store, lead: &Lead, at: egui::Pos2, size: f32, name: &str) {
    match lead {
        Lead::None => {}
        Lead::Avatar(u) => super::super::paint_avatar(ui, Rect::from_center_size(at, vec2(size, size)), Some(super::super::avatar_uri(u, 32, false)), name),
        Lead::Room(id) => super::suggest::paint_room(ui, t, store, *id, Rect::from_center_size(at, vec2(size, size))),
        Lead::Glyph(g) => {
            ui.painter().text(at, Align2::CENTER_CENTER, *g, icon_font(size * 0.85), t.interactive_normal);
        }
    }
}

/// A box of chosen values (tags), what's being typed, and a chevron; a
/// click opens its list. Returns the box.
fn multi_box(ui: &mut Ui, t: &Theme, store: &Store, f: &mut SearchFilters, field: Field, tags: &[Tag], placeholder: &str) -> Rect {
    let open = f.open == Some(field);
    let w = ui.available_width();
    let id = egui::Id::new(("search_filters_box", format!("{field:?}")));
    let edit_id = id.with("edit");
    // The box itself is under what's in it, so that takes the clicks meant
    // for it (as tall as it was last frame).
    let tall = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(ROW_H);
    let resp = ui.interact(Rect::from_min_size(pos2(ui.max_rect().left(), ui.cursor().top()), vec2(w, tall)), id, Sense::click());
    let mut remove: Option<String> = None;
    // Laid out first to learn its height, then painted under.
    let bg = ui.painter().add(egui::Shape::Noop);
    let inner = Frame::none().inner_margin(Margin { left: if tags.is_empty() { 12.0 } else { 4.0 }, right: 40.0, top: 4.0, bottom: 4.0 }).show(ui, |ui| {
        ui.set_width(w - if tags.is_empty() { 52.0 } else { 44.0 });
        ui.set_min_height(ROW_H - 8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for Tag { value, label, lead } in tags {
                let g = ui.painter().layout_no_wrap(label.clone(), crate::style::medium(14.0), t.text_normal);
                let lead_w = if matches!(lead, Lead::None) { 0.0 } else { 20.0 };
                let tw = 8.0 + lead_w + g.size().x + 4.0 + 16.0 + 4.0;
                let (r, _) = ui.allocate_exact_size(vec2(tw, 30.0), Sense::hover());
                ui.painter().rect_filled(r, 4.0, crate::style::overlay(0.12));
                paint_lead(ui, t, store, lead, pos2(r.left() + 8.0 + 8.0, r.center().y), 16.0, label);
                let gh = g.size().y;
                ui.painter().galley(pos2(r.left() + 8.0 + lead_w, r.center().y - gh / 2.0), g, t.text_normal);
                let x = Rect::from_center_size(pos2(r.right() - 4.0 - 8.0, r.center().y), vec2(16.0, 16.0));
                let xr = ui.interact(x, id.with(("x", value)), Sense::click());
                super::super::a11y(&xr, egui::WidgetType::Button, crate::i18n::tr("Remove"));
                ui.painter().text(x.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(10.0), if xr.hovered() { t.header_primary } else { t.interactive_normal });
                if xr.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    remove = Some(value.clone());
                }
            }
            let room = (ui.available_width()).max(60.0);
            let hint = if tags.is_empty() { placeholder } else { "" };
            if open {
                let edit = egui::TextEdit::singleline(&mut f.typed)
                    .id(edit_id)
                    .frame(false)
                    .hint_text(egui::RichText::new(hint).color(t.text_muted))
                    .font(egui::FontId::proportional(16.0))
                    .text_color(t.text_normal)
                    .desired_width(room)
                    .margin(vec2(4.0, 5.0));
                let resp = ui.add(edit);
                if !resp.has_focus() && !resp.lost_focus() {
                    resp.request_focus();
                }
                if resp.changed() {
                    f.chosen = (!f.typed.trim().is_empty()).then_some(0);
                }
                // Backspace in an empty box takes off the last tag.
                if resp.has_focus() && f.typed.is_empty() && ui.input(|i| i.key_pressed(Key::Backspace)) {
                    remove = tags.last().map(|tag| tag.value.clone());
                }
            } else if tags.is_empty() {
                let (r, _) = ui.allocate_exact_size(vec2(room, ROW_H - 8.0), Sense::hover());
                ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, hint, egui::FontId::proportional(16.0), t.text_muted);
            }
        });
    });
    let r = inner.response.rect.with_min_x(ui.max_rect().left()).with_max_x(ui.max_rect().left() + w);
    ui.data_mut(|d| d.insert_temp(id, r.height()));
    let (fill, edge) = box_colors(t, open, resp.hovered());
    ui.painter().set(bg, egui::Shape::rect_filled(r, 8.0, fill));
    ui.painter().rect_stroke(r.shrink(0.5), 8.0, Stroke::new(1.0_f32, edge));
    let chevron = Rect::from_center_size(pos2(r.right() - 20.0, r.top() + ROW_H / 2.0), vec2(20.0, 20.0));
    ui.painter().text(chevron.center(), Align2::CENTER_CENTER, icon::CHEVRON_DOWN, icon_font(14.0), t.interactive_normal);
    let on_chevron = resp.hover_pos().is_some_and(|p| p.x >= r.right() - 40.0);
    if resp.on_hover_cursor(if on_chevron { CursorIcon::PointingHand } else { CursorIcon::Text }).clicked() {
        if !open {
            f.open_list(field);
        } else if on_chevron {
            f.close_list();
        }
    }
    if let Some(v) = remove {
        if let Some(list) = f.values(field) {
            list.retain(|x| x != &v);
        }
    }
    r
}

/// A one-choice box: `label` (or the placeholder), a × to clear it when
/// `clearable`, and a chevron. Returns the box and whether × was clicked.
fn single_box(ui: &mut Ui, t: &Theme, f: &mut SearchFilters, field: Field, w: f32, label: Option<&str>, placeholder: &str, clearable: bool) -> (Rect, bool) {
    let mark = if matches!(field, Field::Day(_)) { icon::CALENDAR } else { icon::CHEVRON_DOWN };
    let open = f.open == Some(field);
    let id = egui::Id::new(("search_filters_box", format!("{field:?}")));
    let (r, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click());
    let (fill, edge) = box_colors(t, open, resp.hovered());
    ui.painter().rect_filled(r, 8.0, fill);
    ui.painter().rect_stroke(r.shrink(0.5), 8.0, Stroke::new(1.0_f32, edge));
    let (text, color) = match label {
        Some(l) => (l, t.text_normal),
        None => (placeholder, t.text_muted),
    };
    let clip = ui.painter().with_clip_rect(r.shrink2(vec2(12.0, 0.0)).with_max_x(r.right() - 40.0));
    clip.text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, text, egui::FontId::proportional(16.0), color);
    let mut cleared = false;
    if clearable && label.is_some() {
        let x = Rect::from_center_size(pos2(r.right() - 44.0, r.center().y), vec2(20.0, 20.0));
        let xr = ui.interact(x, id.with("clear"), Sense::click());
        super::super::a11y(&xr, egui::WidgetType::Button, crate::i18n::tr("Clear"));
        ui.painter().text(x.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(11.0), if xr.hovered() { t.header_primary } else { t.interactive_normal });
        cleared = xr.on_hover_cursor(CursorIcon::PointingHand).clicked();
    }
    ui.painter().text(pos2(r.right() - 20.0, r.center().y), Align2::CENTER_CENTER, mark, icon_font(14.0), t.interactive_normal);
    if !cleared && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        if open {
            f.close_list();
        } else {
            f.open_list(field);
        }
    }
    (r, cleared)
}

fn pinned_box(ui: &mut Ui, t: &Theme, f: &mut SearchFilters) -> Option<Rect> {
    let label = f.pinned.map(|p| if p { "true" } else { "false" });
    let w = ui.available_width();
    let (r, cleared) = single_box(ui, t, f, Field::Pinned, w, label, crate::i18n::tr("ex. True"), true);
    if cleared {
        f.pinned = None;
        f.close_list();
    }
    (f.open == Some(Field::Pinned)).then_some(r)
}

/// The date rows (Before / After / During, a day, a bin) and "Add date".
/// Returns the one of their boxes that is open, if any.
fn date_rows(ui: &mut Ui, t: &Theme, f: &mut SearchFilters) -> Option<Rect> {
    let w = ui.available_width();
    let mut open_at = None;
    let mut remove = None;
    for i in 0..f.dates.len() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let when = crate::i18n::tr(f.dates[i].0.label()).to_string();
            let (r, _) = single_box(ui, t, f, Field::When(i), 136.0, Some(&when), "", false);
            if f.open == Some(Field::When(i)) {
                open_at = Some(r);
            }
            let day_w = w - 136.0 - 8.0 - ROW_H - 8.0;
            let day = crate::dates::format(&f.dates[i].1.and_time(chrono::NaiveTime::MIN), crate::dates::Format::ShortMonthDate);
            let (r, _) = single_box(ui, t, f, Field::Day(i), day_w, Some(&day), "", false);
            if f.open == Some(Field::Day(i)) {
                open_at = Some(r);
            }
            let (bin, resp) = ui.allocate_exact_size(vec2(ROW_H, ROW_H), Sense::click());
            super::super::a11y(&resp, egui::WidgetType::Button, crate::i18n::tr("Delete"));
            if resp.hovered() {
                ui.painter().rect_filled(bin, 8.0, t.bg_hover);
            }
            ui.painter().text(bin.center(), Align2::CENTER_CENTER, icon::DELETE, icon_font(18.0), if resp.hovered() { t.danger } else { t.interactive_normal });
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                remove = Some(i);
            }
        });
        ui.add_space(8.0);
    }
    if let Some(i) = remove {
        f.dates.remove(i);
        f.close_list();
        open_at = None;
    }
    if f.dates.len() < MAX_DATES {
        let add = super::super::button::Button::secondary("Add date").icon(icon::ADD).width(w).show(ui, t);
        if add.clicked() {
            f.dates.push((When::Before, today()));
        }
    }
    open_at
}

/// Where something `h` tall goes that belongs to the box `at`: under it, or
/// above it when there's no room.
fn beside(ctx: &egui::Context, at: Rect, h: f32) -> f32 {
    let below = at.bottom() + 4.0 + h <= ctx.screen_rect().bottom() - 8.0;
    if below {
        at.bottom() + 4.0
    } else {
        at.top() - 4.0 - h
    }
}

/// The calendar of date row `row`, whose box is `at`. The day clicked, if any.
fn day_list(ctx: &egui::Context, t: &Theme, f: &mut SearchFilters, row: usize, at: Rect) -> Option<NaiveDate> {
    let day = f.dates.get(row)?.1;
    let mut month = f.month.unwrap_or(day);
    let top = beside(ctx, at, days::SIZE.y + 2.0);
    let area = egui::Area::new(egui::Id::new("search_filters_list")).order(Order::Tooltip).fixed_pos(pos2(at.right() - days::SIZE.x - 2.0, top)).show(ctx, |ui| {
        let look = Frame::none().fill(t.bg_floating).rounding(8.0).stroke(Stroke::new(1.0_f32, crate::style::overlay(0.12))).shadow(t.toast.shadow);
        look.show(ui, |ui| calendar(ui, t, egui::Id::new(("search_filters_days", row)), &mut month, day)).inner
    });
    ctx.move_to_top(area.response.layer_id);
    f.month = Some(month);
    area.inner
}

/// The open box's list under it (above it when there's no room): Mana's
/// listbox, 4 px in, 40 px options with 4 px corners, a checkbox on the
/// right of a list's options. The option clicked, if any.
fn options_list(ctx: &egui::Context, t: &Theme, store: &Store, f: &mut SearchFilters, field: Field, at: Rect, options: &[Opt]) -> Option<String> {
    let multi = !matches!(field, Field::Pinned | Field::When(_));
    let h = (options.len().max(1) as f32 * ROW_H + 8.0).min(LIST_MAX_H);
    let top = beside(ctx, at, h);
    let (down, up) = ctx.input(|i| (i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowUp)));
    let moved = (down || up) && !options.is_empty();
    if moved {
        let n = options.len();
        f.chosen = Some(match f.chosen {
            Some(at) => (at + if down { 1 } else { n - 1 }) % n,
            None if down => 0,
            None => n - 1,
        });
    }
    let mut picked = None;
    let area = egui::Area::new(egui::Id::new("search_filters_list")).order(Order::Tooltip).fixed_pos(pos2(at.left(), top)).show(ctx, |ui| {
        let shadow = egui::epaint::Shadow { offset: vec2(0.0, 2.0), blur: 8.0, spread: 0.0, color: Color32::from_black_alpha(41) };
        Frame::none().fill(t.bg_floating).rounding(8.0).stroke(Stroke::new(1.0_f32, crate::style::overlay(0.12))).shadow(shadow).inner_margin(4.0).show(ui, |ui| {
            ui.set_width(at.width() - 8.0);
            // (As tall as its options need, whatever showed before.)
            ui.set_max_height(h - 8.0);
            if options.is_empty() {
                let (r, _) = ui.allocate_exact_size(vec2(at.width() - 8.0, ROW_H), Sense::hover());
                ui.painter().text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr("No results found"), egui::FontId::proportional(14.0), t.text_muted);
                return;
            }
            crate::ui::scroll::vertical().max_height(LIST_MAX_H - 8.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, o) in options.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(at.width() - 8.0, ROW_H), Sense::click());
                    let on = f.picked(field, &o.value);
                    super::super::a11y(&resp, egui::WidgetType::SelectableLabel, &o.label);
                    if resp.hovered() || f.chosen == Some(i) {
                        ui.painter().rect_filled(r, 4.0, crate::style::overlay(0.16));
                    }
                    if moved && f.chosen == Some(i) {
                        ui.scroll_to_rect(r, None);
                    }
                    // A 32 px leading slot (a 24 px avatar or a 20 px icon), the
                    // label 4 px after it, the checkbox 4 px from the end.
                    let mut x = r.left() + 8.0;
                    if !matches!(o.lead, Lead::None) {
                        paint_lead(ui, t, store, &o.lead, pos2(r.left() + 16.0, r.center().y), if matches!(o.lead, Lead::Avatar(_)) { 24.0 } else { 20.0 }, &o.label);
                        x = r.left() + 36.0;
                    }
                    let right = r.right() - if multi { 32.0 } else { 12.0 };
                    let clip = ui.painter().with_clip_rect(r.with_max_x(right));
                    let g = clip.layout_no_wrap(o.label.clone(), egui::FontId::proportional(16.0), t.text_normal);
                    let gw = g.size().x;
                    let gh = g.size().y;
                    clip.galley(pos2(x, r.center().y - gh / 2.0), g, t.text_normal);
                    if let Some(tr) = &o.trailing {
                        clip.text(pos2(x + gw + 6.0, r.center().y), Align2::LEFT_CENTER, tr, egui::FontId::proportional(14.0), t.text_muted);
                    }
                    if multi {
                        let b = Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(20.0, 20.0));
                        super::super::guild_menu::paint_check(ui, t, b, on);
                    } else if on {
                        ui.painter().text(pos2(r.right() - 18.0, r.center().y), Align2::CENTER_CENTER, icon::CHECK, icon_font(14.0), t.accent);
                    }
                    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        picked = Some(o.value.clone());
                    }
                }
            });
        });
    });
    ctx.move_to_top(area.response.layer_id);
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_reads_and_writes_the_search_text() {
        let f = SearchFilters::new(Id(1), "hello from: vr has:image in:\"Road Trip\" before: 2026-01-02 pinned:true world authorType:bot");
        assert_eq!(f.from, ["vr"]);
        assert_eq!(f.has, ["image"]);
        assert_eq!(f.in_, ["Road Trip"]);
        assert_eq!(f.dates, [(When::Before, chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap())]);
        assert_eq!(f.pinned, Some(true));
        assert_eq!(f.author, ["bot"]);
        assert_eq!(f.rest, "hello world");
        assert_eq!(f.count(), 6);
        assert_eq!(f.query(), "from: vr in: \"Road Trip\" has: image before: 2026-01-02 pinned: true authorType: bot hello world");
        // What it writes reads back the same.
        let again = SearchFilters::new(Id(1), &f.query());
        assert_eq!(again.filter_text(), f.filter_text());
        assert_eq!(again.rest, f.rest);
    }

    #[test]
    fn picking_toggles_and_clearing_keeps_the_words() {
        // (What the window has no field for is one of the words.)
        let f = SearchFilters::new(Id(1), "cats filetype:pdf has:-link");
        assert_eq!((f.query().as_str(), f.count()), ("has: -link cats fileType: pdf", 1));
        let mut f = SearchFilters::new(Id(1), "cats has:link");
        f.pick(Field::Has, "video");
        f.pick(Field::Has, "link");
        assert_eq!(f.has, ["video"]);
        f.pick(Field::Pinned, "false");
        assert_eq!(f.pinned, Some(false));
        assert_ne!(f.filter_text(), f.start);
        f.clear();
        assert_eq!(f.count(), 0);
        assert_eq!(f.query(), "cats");
    }
}
