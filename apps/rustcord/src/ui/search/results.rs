//! What a search found, as Discord web shows it (its module 695438): under
//! the chat's header, where the member list was, one group for each channel
//! and in it the messages as the chat draws them. A click opens one.

use crate::app::RustCord;
use crate::store::Store;
use crate::style::{bold_font, icon, medium, overlay, Theme};
use crate::ui::button::{icon_button, Button, Size};
use crate::ui::chat::UiAction;
use crate::ui::{elide_text_emoji, paint_icon, paint_text_emoji, text_emoji_width};
use discord::http::SearchSort;
use discord::model::{channel_kind, Channel, Id, Message};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CursorIcon, FontId, Frame, Margin, Rangef, Rect, Sense, Stroke, Ui};

/// Results on a page.
const PAGE: u32 = discord::http::SEARCH_PAGE;
/// How wide the panel is.
pub(in crate::ui) const WIDTH: f32 = 418.0;
/// The most results Discord web pages through (400 pages).
pub(in crate::ui) const SEARCH_MAX_RESULTS: u64 = 10_000;
/// The space between the panel's edge and what's in it.
const PAD: f32 = 16.0;
/// How high [`pager_dock`] is.
pub(in crate::ui) const PAGER_H: f32 = 45.0;

/// What was clicked in the panel, done once it is drawn.
#[derive(Default)]
struct Clicked {
    filters: bool,
    /// The Sort button and the cog, for the menus under them.
    sort: Option<Rect>,
    cog: Option<Rect>,
    page: Option<u32>,
    /// Show (or hide again) what people you blocked or ignore wrote.
    hidden: bool,
    channel: Option<Id>,
    message: Option<(Id, Id)>,
    actions: Vec<UiAction>,
}

/// The results from one channel that follow each other.
struct Group<'a> {
    channel: &'a Channel,
    messages: Vec<&'a Message>,
}

/// The results by channel, as Discord groups them (those of a channel it
/// can't name are left out), without the ones of people you `hide`; and how
/// many those are: (from people you blocked, from people you ignore).
fn groups<'a>(store: &'a Store, found: &'a [Message], hide: bool) -> (Vec<Group<'a>>, (usize, usize)) {
    let mut groups: Vec<Group> = Vec::new();
    let mut hidden = (0, 0);
    for m in found {
        let (blocked, ignored) = store.shunned(m.author.id);
        hidden.0 += usize::from(blocked);
        hidden.1 += usize::from(ignored && !blocked);
        if hide && (blocked || ignored) {
            continue;
        }
        let Some(channel) = store.known_channel(m.channel_id) else { continue };
        match groups.last_mut().filter(|g| g.channel.id == channel.id) {
            Some(g) => g.messages.push(m),
            None => groups.push(Group { channel, messages: vec![m] }),
        }
    }
    (groups, hidden)
}

/// The box under the results of people you blocked or ignore: Discord's
/// words for `(blocked, ignored)` of them.
fn hidden_text((blocked, ignored): (usize, usize), shown: bool) -> String {
    let (text, count) = match (shown, blocked > 0, ignored > 0) {
        (false, true, true) => ("We've hidden {count} messages from users you've blocked and ignored.", blocked + ignored),
        (false, true, false) => ("We've hidden {count} results from users you've blocked.", blocked),
        (false, false, _) => ("We've hidden {count} results from users you've ignored.", ignored),
        (true, true, true) => ("Hide {count} messages from blocked and ignored users", blocked + ignored),
        (true, true, false) => ("Hide {count} messages from blocked users", blocked),
        (true, false, _) => ("Hide {count} messages from ignored users", ignored),
    };
    crate::i18n::trf(text, &[("count", &count)])
}

/// The icon Discord puts before a channel's name here. (None: a DM's "@".)
fn channel_glyph(store: &Store, c: &Channel) -> Option<&'static str> {
    let post = channel_kind::is_thread(c.kind) && c.parent_id.and_then(|p| store.channels.get(&p)).is_some_and(|p| channel_kind::is_forum(p.kind));
    Some(match c.kind {
        channel_kind::DM | channel_kind::GROUP_DM => return None,
        channel_kind::GUILD_CATEGORY => icon::FOLDER,
        _ if post => icon::CHAT,
        kind => {
            let glyph = crate::ui::channel_icon(kind);
            if store.draws_lock(c) { crate::ui::locked_icon(glyph) } else { glyph }
        }
    })
}

/// `glyph` in `rect`, or the "@" of a DM.
fn paint_channel_glyph(ui: &Ui, rect: Rect, glyph: Option<&str>, color: Color32) {
    match glyph {
        Some(glyph) => paint_icon(ui.painter(), rect, glyph, color),
        None => {
            ui.painter().text(rect.center() - vec2(0.0, 1.0), Align2::CENTER_CENTER, "@", medium(rect.height()), color);
        }
    }
}

/// A picture and a line under it, in the middle of the panel: nothing found,
/// or the search failed (then with what went wrong).
fn picture_page(ui: &mut Ui, t: &Theme, picture: &str, text: &str, width: f32, detail: Option<&str>) {
    let line = |ui: &Ui, text: &str, font: FontId, color: Color32, height: f32| {
        let format = egui::TextFormat { font_id: font, color, line_height: Some(height), ..Default::default() };
        let mut job = egui::text::LayoutJob::single_section(text.to_owned(), format);
        job.wrap.max_width = width;
        job.halign = Align::Center;
        ui.fonts(|f| f.layout_job(job))
    };
    let words = line(ui, text, medium(16.0), t.text_normal, 24.0);
    let detail = detail.map(|d| line(ui, d, FontId::proportional(14.0), t.text_muted, 18.0));
    let height = 160.0 + 40.0 + words.size().y + detail.as_ref().map_or(0.0, |d| 8.0 + d.size().y);
    let (room, _) = ui.allocate_exact_size(vec2(ui.available_width(), ui.available_height().max(height + 80.0)), Sense::hover());
    // (Discord's sits 20 px above the middle.)
    let mut at = pos2(room.center().x, room.center().y - 20.0 - height / 2.0);
    egui::Image::new(picture).paint_at(ui, Rect::from_min_size(at - vec2(80.0, 0.0), vec2(160.0, 160.0)));
    at.y += 200.0;
    let below = words.size().y + 8.0;
    ui.painter().galley(at, words, t.text_normal);
    if let Some(d) = detail {
        ui.painter().galley(at + vec2(0.0, below), d, t.text_muted);
    }
}

/// "Jump" at the top right of a message's card while the pointer is on the
/// card. True when clicked.
pub(in crate::ui) fn jump_pill(ui: &mut Ui, t: &Theme, card: Rect, id: impl std::hash::Hash) -> bool {
    if !eframe::pointer_over(ui, card) {
        return false;
    }
    let galley = ui.painter().layout_no_wrap(crate::i18n::tr("Jump").into(), FontId::proportional(16.0), t.text_normal);
    let r = Rect::from_min_size(pos2(card.right() - 8.0 - galley.size().x - 8.0, card.top() + 8.0), vec2(galley.size().x + 8.0, 24.0));
    let resp = ui.interact(r, ui.id().with(id), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    crate::ui::a11y(&resp, egui::WidgetType::Button, crate::i18n::tr("Jump"));
    let color = if resp.hovered() { t.interactive_hover } else { t.text_normal };
    // (Opaque underneath: a name or the time may run below it.)
    ui.painter().rect_filled(r, 3.0, t.bg_secondary);
    ui.painter().galley_with_override_text_color(pos2(r.left() + 4.0, r.center().y - galley.size().y / 2.0), galley, color);
    resp.clicked()
}

impl RustCord {
    /// What the search found, or the pictures and files of the channel (they
    /// use the same panel).
    pub(in crate::ui) fn search_panel(&mut self, ui: &mut Ui) {
        if let Some((sent, tab)) = self.search_sent.as_ref().and_then(|s| Some((s.clone(), s.gallery?))) {
            self.gallery_panel(ui, sent, tab);
            return;
        }
        let t = self.theme.clone();
        let mut clicked = Clicked::default();
        crate::ui::gray_text(ui, true);
        self.results_ui(ui, &t, &mut clicked);
        crate::ui::gray_text(ui, false);

        let Clicked { filters, sort: sort_button, cog, page, hidden, channel, mut message, actions } = clicked;
        for mut a in actions {
            match &mut a {
                // (A reply's quote, "View Poll": the message may be of any
                // channel.)
                UiAction::JumpTo { channel, msg } => {
                    message = Some((*channel, *msg));
                    continue;
                }
                // A provider's player closes when you leave its channel: a
                // result's belongs to the one the search is open over.
                UiAction::PlayEmbed { channel, .. } => *channel = self.current_channel.unwrap_or(*channel),
                _ => {}
            }
            self.apply_action(a);
        }
        self.dm_search_menu(ui.ctx(), &t, cog, self.searching_dms());
        let (sort, _) = self.results_place();
        let new_sort = sort_menu(ui.ctx(), &t, sort_button, sort);
        if let Some(ch) = self.current_channel.filter(|_| filters) {
            self.open_search_filters(ch);
        }
        if let Some(sent) = self.search_sent.as_mut().filter(|_| hidden) {
            sent.show_hidden = !sent.show_hidden;
            if sent.show_hidden {
                ui.data_mut(|d| d.insert_temp(to_bottom(), true));
            }
            ui.ctx().request_repaint();
        }
        if let Some(s) = new_sort {
            self.search_again(s, 0);
        } else if let Some(p) = page {
            self.search_again(sort, (p - 1) * PAGE);
        }
        if let Some((channel, msg)) = message {
            self.jump_to(channel, msg);
        } else if let Some(c) = channel.filter(|c| self.current_channel != Some(*c)) {
            self.open_found_channel(c);
        }
    }

    /// The order the results are in, and how far into them the page starts.
    fn results_place(&self) -> (SearchSort, u32) {
        self.search_sent.as_ref().map_or((self.search_sort, 0), |s| (s.filters.sort, s.filters.offset))
    }

    /// Whether the search is of a DM (or of all of them).
    fn searching_dms(&self) -> bool {
        self.current_channel.and_then(|c| self.store.channels.get(&c)).is_some_and(|c| c.guild_id.is_none())
    }

    fn open_found_channel(&mut self, channel: Id) {
        if let Some(user) = self.store.closed_dm_with(channel) {
            self.open_dm_with(user, String::new());
            return;
        }
        self.current_guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        self.select_channel(Some(channel));
    }

    fn results_ui(&self, ui: &mut Ui, t: &Theme, out: &mut Clicked) {
        let Some((query, result)) = &self.search else { return };
        let sent = self.search_sent.as_ref();
        let (sort, offset) = self.results_place();
        // Discord web's pager: pages of 25, at most 10,000 results (400 pages).
        let total = match result {
            Some(Ok((total, _))) => Some(*total),
            // (It stays while another page loads.)
            None => sent.and_then(|s| s.total),
            Some(Err(_)) => None,
        };
        let limited = total.is_some_and(|n| n > SEARCH_MAX_RESULTS);
        let pages = total.map_or(0, |n| n.min(SEARCH_MAX_RESULTS).div_ceil(PAGE as u64) as u32);
        let page = offset / PAGE + 1;
        self.results_bar(ui, t, result, out);
        let pager_h = if pages > 1 { PAGER_H } else { 0.0 };
        let list_h = (ui.available_height() - pager_h).max(0.0);
        // (Another search, page or order starts at the top.)
        let list = crate::ui::scroll::vertical().id_salt(("search_results", query, sort as u8, offset)).max_height(list_h).auto_shrink([false, false]);
        list.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            Frame::none().inner_margin(Margin { left: PAD, right: PAD, top: PAD, bottom: 0.0 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Discord's notice on the last page it can show.
                if limited && page >= pages && result.is_some() {
                    crate::ui::interactions::warning_notice(ui, t, &most_pages(pages));
                    ui.add_space(16.0);
                }
                let picture = |dark: &str, light: &str| format!("https://discord.com/assets/{}.svg", if t.light { light } else { dark });
                match result {
                    None => {
                        // Stand-in messages until the results arrive.
                        let h = (list_h - PAD).max(240.0);
                        crate::ui::chat_placeholder::message_block(ui, egui::Id::new(query).value(), h, t.text_normal);
                    }
                    Some(Err(e)) => {
                        let text = crate::i18n::tr("We dropped the magnifying glass. Can you try searching again?");
                        picture_page(ui, t, &picture("c451b132a4f69f5b", "5153f8efac26047f"), text, 300.0, Some(e));
                    }
                    Some(Ok((_, found))) => {
                        let shown = sent.is_some_and(|s| s.show_hidden);
                        let (groups, hidden) = groups(&self.store, found, !shown);
                        if groups.is_empty() && hidden == (0, 0) {
                            let text = crate::i18n::tr("We searched far and wide. Unfortunately, no results were found.");
                            picture_page(ui, t, &picture("0dfcd735f1a5349c", "1fa1021e7db304e1"), text, 280.0, None);
                            return;
                        }
                        self.result_groups(ui, t, &groups, out);
                        if hidden != (0, 0) {
                            let face = picture("abbc14555963e723", "3f044af39abb8630");
                            out.hidden |= hidden_box(ui, t, &face, &hidden_text(hidden, shown));
                            ui.add_space(PAD);
                        }
                    }
                }
            });
            // (Just shown: they're at the end.)
            if ui.data_mut(|d| d.remove_temp::<bool>(to_bottom())).is_some() {
                ui.scroll_to_cursor(Some(Align::Max));
            }
        });
        if pages > 1 {
            out.page = pager_dock(ui, t, page, pages, limited);
        }
    }

    /// The bar over the results: how many there are; Filters, Sort and, in a
    /// DM, where DM searches look.
    fn results_bar(&self, ui: &mut Ui, t: &Theme, result: &Option<Result<(u64, Vec<Message>), String>>, out: &mut Clicked) {
        let dms = self.search_sent.as_ref().filter(|s| s.dms);
        // Across DMs, Discord says which.
        let place = dms.map(|s| match s.filters.channel_id.len() {
            0 => crate::i18n::tr("in all Direct Messages").to_owned(),
            n => crate::i18n::trf("in {filterCount} DMs", &[("filterCount", &n)]),
        });
        let height = if place.is_some() && result.is_some() { 58.0 } else { 49.0 };
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
        let inside = Rect::from_min_max(bar.min + vec2(PAD, 0.0), bar.max - vec2(PAD, 1.0));
        let y = inside.center().y;
        let mut buttons = ui.new_child(egui::UiBuilder::new().max_rect(inside).layout(egui::Layout::right_to_left(Align::Center)));
        buttons.spacing_mut().item_spacing.x = 8.0;
        if self.searching_dms() {
            let cog = icon_button(&mut buttons, t, icon::SETTINGS, Size::Sm, "Settings");
            out.cog = cog.clicked().then_some(cog.rect);
        }
        let sort = Button::secondary("Sort").size(Size::Sm).icon(icon::ARROWS_UP_DOWN).show(&mut buttons, t);
        out.sort = sort.clicked().then_some(sort.rect);
        let n = self.search_filter_count();
        let label = if n == 0 { crate::i18n::tr("Filters").to_owned() } else { crate::i18n::trf("Filters ({filterCount})", &[("filterCount", &n)]) };
        out.filters = Button::secondary(&label).size(Size::Sm).icon(icon::FILTERS).show(&mut buttons, t).clicked();
        let room = buttons.min_rect().left() - 8.0 - inside.left();

        let font = medium(16.0);
        let Some(result) = result else {
            let text = elide_text_emoji(ui, crate::i18n::tr("Searching…"), &font, room - 24.0);
            let r = ui.painter().text(pos2(inside.left(), y), Align2::LEFT_CENTER, text, font, t.text_normal);
            egui::Spinner::new().size(16.0).color(t.text_normal).paint_at(ui, Rect::from_center_size(pos2(r.right() + 16.0, y), vec2(16.0, 16.0)));
            return;
        };
        let title = match result {
            Ok((total, _)) => crate::i18n::trf("{total} Results", &[("total", &crate::ui::popups::group_digits(*total))]),
            Err(_) => crate::i18n::tr("Search failed").to_owned(),
        };
        let shift = if place.is_some() { 9.0 } else { 0.0 };
        ui.painter().text(pos2(inside.left(), y - shift), Align2::LEFT_CENTER, elide_text_emoji(ui, &title, &font, room), font, t.header_primary);
        if let Some(place) = place {
            let small = medium(12.0);
            ui.painter().text(pos2(inside.left(), y + 11.0), Align2::LEFT_CENTER, elide_text_emoji(ui, &place, &small, room), small, t.text_muted);
        }
    }

    fn result_groups(&self, ui: &mut Ui, t: &Theme, groups: &[Group], out: &mut Clicked) {
        // Results out of sight keep the room they took and aren't drawn.
        let heights = ui.id().with("result_heights");
        let before: std::sync::Arc<Vec<(Id, f32)>> = ui.data(|d| d.get_temp(heights)).unwrap_or_default();
        let mut now = Vec::with_capacity(before.len());
        let near = ui.clip_rect().expand2(vec2(0.0, 400.0));
        for (i, g) in groups.iter().enumerate() {
            ui.push_id(("result_group", i), |ui| self.group_heading(ui, t, g.channel, out));
            ui.add_space(8.0);
            for m in &g.messages {
                let known = before.iter().find(|(id, _)| *id == m.id).map(|(_, h)| *h);
                let far = known.filter(|h| !near.intersects(Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), *h))));
                let height = match far {
                    Some(h) => {
                        ui.push_id(m.id.0, |ui| ui.allocate_space(vec2(ui.available_width(), h)));
                        h
                    }
                    None => ui.push_id(m.id.0, |ui| self.result_card(ui, t, m, out)).inner,
                };
                now.push((m.id, height));
                ui.add_space(8.0);
            }
            ui.add_space(24.0);
        }
        if *before != now {
            ui.data_mut(|d| d.insert_temp(heights, std::sync::Arc::new(now)));
        }
    }

    /// Over a group: its channel (a click opens it) and, on the right, the
    /// category it's in or the channel a thread is in.
    fn group_heading(&self, ui: &mut Ui, t: &Theme, c: &Channel, out: &mut Clicked) {
        let (row, whole) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::click());
        let whole = whole.on_hover_cursor(CursorIcon::PointingHand);
        let y = row.center().y;
        let mut right = row.right();
        if let Some(parent) = c.parent_id.and_then(|p| self.store.channels.get(&p)) {
            let font = medium(12.0);
            let name = self.store.label(parent);
            let shown = elide_text_emoji(ui, &name, &font, 240.0 - 20.0);
            let r = Rect::from_min_max(pos2(right - 16.0 - text_emoji_width(ui, &shown, &font), row.top()), row.max);
            let mark = Rect::from_center_size(pos2(r.left() + 6.0, y), vec2(12.0, 12.0));
            paint_channel_glyph(ui, mark, channel_glyph(&self.store, parent), t.text_normal);
            let text = paint_text_emoji(ui, ui.painter(), pos2(r.left() + 16.0, y), &shown, font, t.text_normal);
            // (A thread's channel opens, a category doesn't.)
            if channel_kind::is_thread(c.kind) {
                let open = ui.interact(r, ui.id().with("parent"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                crate::ui::a11y(&open, egui::WidgetType::Button, &name);
                if open.hovered() {
                    ui.painter().hline(text.x_range(), y + 7.0, Stroke::new(1.0_f32, t.text_normal));
                }
                if open.clicked() {
                    out.channel = Some(parent.id);
                }
            }
            right = r.left() - 4.0;
        }
        let font = medium(16.0);
        let name = self.store.label(c);
        crate::ui::a11y(&whole, egui::WidgetType::Button, &name);
        let left = row.left() + 20.0;
        let shown = elide_text_emoji(ui, &name, &font, right - left);
        let cut = shown.len() != name.len();
        paint_channel_glyph(ui, Rect::from_center_size(pos2(row.left() + 8.0, y), vec2(16.0, 16.0)), channel_glyph(&self.store, c), t.header_primary);
        let text = paint_text_emoji(ui, ui.painter(), pos2(left, y), &shown, font, t.header_primary);
        if eframe::pointer_over(ui, text) {
            ui.painter().hline(text.x_range(), y + 9.0, Stroke::new(1.0_f32, t.header_primary));
        }
        if whole.clicked() && out.channel.is_none() {
            out.channel = Some(c.id);
        }
        if cut {
            whole.on_hover_text(name);
        }
    }

    /// A message as the chat draws it, in a card.
    pub(in crate::ui) fn message_card(&self, ui: &mut Ui, t: &Theme, m: &Message, actions: &mut Vec<UiAction>) -> Rect {
        // (The chat's own copy if it has one: with what happened to it since.)
        let m = self.store.message(m.channel_id, m.id).unwrap_or(m);
        Frame::none()
            .fill(t.bg_primary)
            .stroke(Stroke::new(1.0_f32, t.border_subtle))
            .rounding(8.0)
            .inner_margin(Margin::symmetric(0.0, 8.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 3.0;
                // (Wider than the card, it's cut at the card's edge.)
                let clip = Rect::from_x_y_ranges(ui.max_rect().x_range(), Rangef::EVERYTHING).intersect(ui.clip_rect());
                ui.set_clip_rect(clip);
                self.message_shown(ui, m, false, false, &mut None, actions);
            })
            .response
            .rect
    }

    /// A result: a click on its card opens the message. Returns its height.
    fn result_card(&self, ui: &mut Ui, t: &Theme, m: &Message, out: &mut Clicked) -> f32 {
        let before = out.actions.len();
        let card = self.message_card(ui, t, m, &mut out.actions);
        if jump_pill(ui, t, card, "jump") {
            out.message = Some((m.channel_id, m.id));
        } else if eframe::pointer_over(ui, card) {
            // The rest of the card opens the message too, but not what takes
            // clicks itself (links, buttons, names, pictures: the pointing
            // hand), nor the end of selecting text.
            let free = ui.ctx().output(|o| o.cursor_icon) != CursorIcon::PointingHand;
            if free {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let (left, right, at) = ui.input(|i| (i.pointer.primary_clicked(), i.pointer.secondary_clicked(), i.pointer.interact_pos()));
            if left && free && out.actions.len() == before {
                out.message = Some((m.channel_id, m.id));
            }
            if right && !out.actions[before..].iter().any(|a| matches!(a, UiAction::MemberMenu { .. } | UiAction::ThreadMenu(..))) {
                crate::ui::members::open_result_menu(ui.ctx(), m, at.unwrap_or(card.center()));
            }
        }
        card.height()
    }

    /// The results' cog in a DM: Discord's "By default…" choice between this
    /// DM and all of them. A pick changes the setting (kept in your account)
    /// and searches again. `toggled`: the cog's rect when it was clicked this
    /// frame.
    fn dm_search_menu(&mut self, ctx: &egui::Context, t: &Theme, toggled: Option<Rect>, shown: bool) {
        use crate::ui::guild_menu::Row;
        let all = self.account_proto.bool(&[6, 36]).unwrap_or(false);
        let rows = vec![
            Row::Label(crate::i18n::tr("By default…").into()),
            Row::Radio { label: crate::i18n::tr("Search this DM").into(), sub: None, on: !all, act: false },
            Row::Radio { label: crate::i18n::tr("Search all DMs").into(), sub: None, on: all, act: true },
        ];
        let picked = bar_menu(ctx, t, "dm_search_menu", toggled, shown, rows);
        if let Some(on) = picked.filter(|on| *on != all) {
            self.set_proto(&[6, 36], discord::settings_proto::Leaf::BoolValue(on));
            // (The search goes on to the place it's now kept for.)
            self.search_at = self.current_channel.map(|c| self.search_place(c));
            self.searches_left.retain(|s| Some(s.place) != self.search_at);
            // The same search again, now looking where the setting says.
            if let Some((q, _)) = self.search.as_ref() {
                if self.search_input.trim().is_empty() {
                    self.search_input = q.clone();
                }
                self.search_suggest.run = true;
                ctx.request_repaint();
            }
        }
    }
}

/// The Sort menu, as Discord's: Newest, Oldest, Most Relevant. Returns an
/// order picked that isn't the one `now`. (`toggled`: see [`bar_menu`].)
fn sort_menu(ctx: &egui::Context, t: &Theme, toggled: Option<Rect>, now: SearchSort) -> Option<SearchSort> {
    use crate::ui::guild_menu::Row;
    let rows = [(SearchSort::Newest, "Newest"), (SearchSort::Oldest, "Oldest"), (SearchSort::Relevant, "Most Relevant")]
        .into_iter()
        .map(|(s, label)| Row::Radio { label: crate::i18n::tr(label).into(), sub: None, on: s == now, act: s })
        .collect();
    bar_menu(ctx, t, "search_sort_menu", toggled, true, rows).filter(|s| *s != now)
}

/// Set for the frame after the hidden results are shown: scroll to them.
fn to_bottom() -> egui::Id {
    egui::Id::new("search_results_to_bottom")
}

/// A menu under one of the bar's buttons, its right edge at the button's.
/// `toggled`: the button's rect when it was clicked this frame. Returns what
/// was picked.
fn bar_menu<A: Copy>(ctx: &egui::Context, t: &Theme, name: &str, toggled: Option<Rect>, shown: bool, rows: Vec<crate::ui::guild_menu::Row<A>>) -> Option<A> {
    let id = egui::Id::new(name);
    let now = ctx.cumulative_pass_nr();
    // (Its top right corner, and the pass it opened on.)
    let mut open: Option<(egui::Pos2, u64)> = ctx.data(|d| d.get_temp(id));
    if let Some(r) = toggled {
        open = if open.is_some() { None } else { Some((pos2(r.right(), r.bottom() + 8.0), now)) };
    }
    let Some((corner, opened)) = open.filter(|_| shown) else {
        ctx.data_mut(|d| d.remove::<(egui::Pos2, u64)>(id));
        return None;
    };
    let width = ctx.data(|d| d.get_temp::<f32>(id.with("w"))).unwrap_or(200.0);
    let (mut picked, mut rects) = (None, Vec::new());
    crate::ui::guild_menu::draw_menu(ctx, t, id.with("area"), pos2(corner.x - width, corner.y), &rows, 0, &mut picked, &mut rects);
    if let Some(r) = rects.first() {
        ctx.data_mut(|d| d.insert_temp(id.with("w"), r.width()));
    }
    let outside = now > opened + 1 && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rects.iter().any(|r: &Rect| r.contains(p))));
    if picked.is_some() || outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        ctx.data_mut(|d| d.remove::<(egui::Pos2, u64)>(id));
    } else {
        ctx.data_mut(|d| d.insert_temp(id, (corner, opened)));
    }
    picked
}

/// Discord's box about results it hid; a click shows or hides them.
fn hidden_box(ui: &mut Ui, t: &Theme, face: &str, text: &str) -> bool {
    let width = ui.available_width();
    let room = width - 2.0 * 18.0 - 32.0 - 20.0;
    let id = ui.id().with("hidden_results");
    // (Last frame's hover: the text is laid out before the box is.)
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let color = if hovered { t.text_normal } else { t.text_muted };
    let galley = ui.painter().layout(text.to_owned(), FontId::proportional(14.0), color, room);
    let (_, r) = ui.allocate_space(vec2(width, galley.size().y.max(32.0) + 14.0));
    let click = ui.interact(r, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    crate::ui::a11y(&click, egui::WidgetType::Button, text);
    ui.painter().rect(r, 3.0, overlay(0.12), Stroke::new(1.0_f32, t.bg_secondary));
    egui::Image::new(face).paint_at(ui, Rect::from_center_size(pos2(r.left() + 18.0 + 16.0, r.center().y), vec2(32.0, 32.0)));
    ui.painter().galley(pos2(r.left() + 18.0 + 52.0, r.center().y - galley.size().y / 2.0), galley, color);
    click.clicked()
}

/// Discord's words for a search with more results than it can page through.
fn most_pages(pages: u32) -> String {
    crate::i18n::trf("We can only return up to {maxPages} pages of results. Try making your search more specific!", &[("maxPages", &pages)])
}

/// The pager under a panel's list, a line between them. Returns the page
/// picked.
pub(in crate::ui) fn pager_dock(ui: &mut Ui, t: &Theme, page: u32, pages: u32, limited: bool) -> Option<u32> {
    let line = ui.cursor().top() + 0.5;
    ui.painter().hline(ui.max_rect().x_range(), line, Stroke::new(1.0_f32, t.border_subtle));
    ui.add_space(5.0);
    pager(ui, t, page, pages, limited)
}

/// Discord's pager (its Paginator with 5 pages in view): Previous, the
/// first page, a gap, the pages round this one, a gap, the last page, Next.
/// A gap can be clicked to type a page. Returns the page picked.
fn pager(ui: &mut Ui, t: &Theme, page: u32, pages: u32, limited: bool) -> Option<u32> {
    let mut picked = None;
    let gap_id = egui::Id::new("search_pager_gap");
    let items = pager_items(page, pages);
    // Its width, to centre it: 28 px pages and gaps with 4 px either side,
    // Previous and Next at their text's width.
    let prev = crate::i18n::tr("Previous");
    let next = crate::i18n::tr("Next");
    let measure = ui.painter().clone();
    let text_w = |s: &str| measure.layout_no_wrap(s.to_string(), medium(14.0), Color32::WHITE).size().x;
    let end_w = |s: &str| text_w(s) + 4.0 + 16.0 + 8.0 + 12.0;
    // A gap being typed into: (its place, the text, whether it opened this frame).
    let typing: Option<(usize, String, bool)> = ui.ctx().data(|d| d.get_temp(gap_id));
    let item_w = |i: usize, p: &PagerItem| match p {
        PagerItem::Page(n) => (28.0_f32).max(text_w(&n.to_string()) + 12.0) + 8.0,
        PagerItem::Gap if typing.as_ref().is_some_and(|(at, _, _)| *at == i) => 50.0 + 8.0,
        PagerItem::Gap => 28.0 + 8.0,
    };
    let width = end_w(prev) + end_w(next) + 8.0 + items.iter().enumerate().map(|(i, p)| item_w(i, p)).sum::<f32>();
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    let mut x = (row.center().x - width / 2.0).max(row.left());
    let y = row.center().y;
    let end_button = |ui: &mut Ui, x: &mut f32, label: &str, left: bool, enabled: bool| -> bool {
        let w = end_w(label);
        let r = Rect::from_center_size(pos2(*x + 4.0 + w / 2.0, y), vec2(w, 28.0));
        *x += w + 8.0;
        let b = ui.interact(r, egui::Id::new(("search_pager_end", left)), if enabled { Sense::click() } else { Sense::hover() });
        let fade = if enabled { 1.0 } else { 0.5 };
        if enabled && b.hovered() {
            ui.painter().rect_filled(r, 4.0, t.bg_hover);
        }
        let c = (if enabled && b.hovered() { t.header_primary } else { t.text_normal }).gamma_multiply(fade);
        let tw = text_w(label);
        let (icon_x, text_x) = if left { (r.left() + 8.0, r.left() + 8.0 + 16.0 + 4.0) } else { (r.right() - 8.0 - 16.0, r.right() - 8.0 - 16.0 - 4.0 - tw) };
        let glyph = if left { icon::CHEVRON_SMALL_LEFT } else { icon::CHEVRON_SMALL_RIGHT };
        paint_icon(ui.painter(), Rect::from_min_size(pos2(icon_x, y - 8.0), vec2(16.0, 16.0)), glyph, c);
        ui.painter().text(pos2(text_x, y), Align2::LEFT_CENTER, label, medium(14.0), c);
        enabled && b.on_hover_cursor(CursorIcon::PointingHand).clicked()
    };
    if end_button(ui, &mut x, prev, true, page > 1) {
        picked = Some(page - 1);
    }
    for (i, item) in items.iter().enumerate() {
        let w = item_w(i, item) - 8.0;
        let r = Rect::from_center_size(pos2(x + 4.0 + w / 2.0, y), vec2(w, 28.0));
        x += w + 8.0;
        match *item {
            PagerItem::Page(n) => {
                let b = ui.interact(r, egui::Id::new(("search_pager_page", n)), Sense::click());
                let here = n == page;
                if here {
                    ui.painter().rect_filled(r, 14.0, t.accent);
                } else if b.hovered() {
                    ui.painter().rect_filled(r, 14.0, t.bg_hover);
                }
                let c = if here { Color32::WHITE } else { t.header_primary };
                ui.painter().text(r.center(), Align2::CENTER_CENTER, n.to_string(), bold_font(14.0), c);
                let mut b = b.on_hover_cursor(CursorIcon::PointingHand);
                if limited && n == pages {
                    b = b.on_hover_text(most_pages(pages));
                }
                if b.clicked() && !here {
                    picked = Some(n);
                }
            }
            PagerItem::Gap => {
                if let Some((_, mut text, fresh)) = typing.clone().filter(|(at, _, _)| *at == i) {
                    let edit = ui.put(r, egui::TextEdit::singleline(&mut text).font(bold_font(14.0)).horizontal_align(Align::Center).char_limit(3));
                    if fresh {
                        edit.request_focus();
                    }
                    text.retain(|c| c.is_ascii_digit());
                    // Enter on a page that exists goes there; anything else closes it.
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        picked = text.parse::<u32>().ok().filter(|n| (1..=pages).contains(n) && *n != page);
                        ui.ctx().data_mut(|d| d.remove::<(usize, String, bool)>(gap_id));
                    } else if !fresh && !edit.has_focus() {
                        ui.ctx().data_mut(|d| d.remove::<(usize, String, bool)>(gap_id));
                    } else {
                        ui.ctx().data_mut(|d| d.insert_temp(gap_id, (i, text, false)));
                    }
                } else {
                    let b = ui.interact(r, egui::Id::new(("search_pager_gap", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    if b.hovered() {
                        ui.painter().rect_filled(r, 14.0, t.bg_hover);
                    }
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, "…", bold_font(14.0), t.text_normal);
                    if b.clicked() {
                        ui.ctx().data_mut(|d| d.insert_temp(gap_id, (i, String::new(), true)));
                    }
                }
            }
        }
    }
    if end_button(ui, &mut x, next, false, page < pages) {
        picked = Some(page + 1);
    }
    if picked.is_some() {
        ui.ctx().data_mut(|d| d.remove::<(usize, String, bool)>(gap_id));
    }
    picked
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PagerItem {
    Page(u32),
    Gap,
}

/// The pages Discord's Paginator lists with 5 in view (its getPageList).
fn pager_items(page: u32, pages: u32) -> Vec<PagerItem> {
    const VISIBLE: u32 = 5;
    let (up, down) = (VISIBLE.div_ceil(2), VISIBLE / 2);
    let (lo, hi) = if page <= up {
        (1, VISIBLE as i64)
    } else if page as i64 > pages as i64 - down as i64 {
        (pages as i64 - VISIBLE as i64 + 1, pages as i64)
    } else {
        (page as i64 - up as i64 + 1, (page + down) as i64)
    };
    let (mut lo, mut hi) = (lo.max(1), hi.min(pages as i64));
    let mut out = Vec::new();
    if lo > 1 {
        out.extend([PagerItem::Page(1), PagerItem::Gap]);
        lo += 2;
    }
    let mut tail = Vec::new();
    if hi < pages as i64 {
        tail.extend([PagerItem::Gap, PagerItem::Page(pages)]);
        hi -= 2;
    }
    out.extend((lo..=hi).map(|n| PagerItem::Page(n as u32)));
    out.extend(tail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    /// A server with a channel, somebody you blocked (8) and somebody you
    /// ignore (9).
    fn store() -> Store {
        let mut s = Store::default();
        s.upsert_channel(&json!({ "id": "20", "type": 0, "name": "general", "guild_id": "10" }));
        s.upsert_channel(&json!({ "id": "21", "type": 0, "name": "rust", "guild_id": "10" }));
        for (id, kind, ignored) in [(8, 2, false), (9, 0, true)] {
            let r = json!({ "id": id.to_string(), "type": kind, "user_ignored": ignored });
            s.relationships.insert(Id(id), Deserialize::deserialize(&r).unwrap());
        }
        s
    }

    fn found(at: &[(u64, u64, u64)]) -> Vec<Message> {
        let one = |&(id, channel, author): &(u64, u64, u64)| Message {
            id: Id(id),
            channel_id: Id(channel),
            author: discord::model::User { id: Id(author), ..Default::default() },
            ..Default::default()
        };
        at.iter().map(one).collect()
    }

    #[test]
    fn results_of_a_channel_that_follow_each_other_are_one_group() {
        let s = store();
        // (Channel 99 isn't one you can see.)
        let hits = found(&[(1, 20, 5), (2, 20, 8), (3, 20, 6), (4, 99, 5), (5, 21, 9), (6, 21, 5), (7, 20, 5)]);
        let shape = |hide: bool| {
            let (groups, hidden) = groups(&s, &hits, hide);
            let ids = |g: &Group| g.messages.iter().map(|m| m.id.0).collect::<Vec<_>>();
            (groups.iter().map(|g| (g.channel.name.clone().unwrap_or_default(), ids(g))).collect::<Vec<_>>(), hidden)
        };
        let group = |name: &str, ids: &[u64]| (name.to_owned(), ids.to_vec());
        assert_eq!(shape(true), (vec![group("general", &[1, 3]), group("rust", &[6]), group("general", &[7])], (1, 1)));
        assert_eq!(shape(false), (vec![group("general", &[1, 2, 3]), group("rust", &[5, 6]), group("general", &[7])], (1, 1)));
    }

    #[test]
    fn a_dm_you_closed_has_its_results_too() {
        let mut s = store();
        let hits = found(&[(1, 30, 5)]);
        assert!(groups(&s, &hits, true).0.is_empty());
        let dm = json!({ "id": "30", "type": 1, "recipients": [{ "id": "5", "username": "pat" }] });
        s.learn_found(vec![Channel::deserialize(&dm).unwrap()]);
        let (groups, _) = groups(&s, &hits, true);
        assert_eq!(groups[0].channel.id, Id(30));
        assert_eq!(channel_glyph(&s, groups[0].channel), None);
    }

    #[test]
    fn the_box_says_whose_results_are_hidden() {
        assert_eq!(hidden_text((2, 3), false), "We've hidden 5 messages from users you've blocked and ignored.");
        assert_eq!(hidden_text((2, 0), false), "We've hidden 2 results from users you've blocked.");
        assert_eq!(hidden_text((0, 3), false), "We've hidden 3 results from users you've ignored.");
        assert_eq!(hidden_text((2, 3), true), "Hide 5 messages from blocked and ignored users");
        assert_eq!(hidden_text((2, 0), true), "Hide 2 messages from blocked users");
        assert_eq!(hidden_text((0, 3), true), "Hide 3 messages from ignored users");
    }

    /// Pages as Discord's Paginator lists them: 0 for a gap.
    fn list(page: u32, pages: u32) -> Vec<u32> {
        pager_items(page, pages).into_iter().map(|p| if let PagerItem::Page(n) = p { n } else { 0 }).collect()
    }

    #[test]
    fn the_pager_lists_pages_as_discord_web_does() {
        assert_eq!(list(1, 2), [1, 2]);
        assert_eq!(list(2, 5), [1, 2, 3, 4, 5]);
        assert_eq!(list(1, 10), [1, 2, 3, 0, 10]);
        assert_eq!(list(3, 10), [1, 2, 3, 0, 10]);
        assert_eq!(list(4, 10), [1, 0, 4, 0, 10]);
        assert_eq!(list(9, 10), [1, 0, 8, 9, 10]);
        assert_eq!(list(10, 10), [1, 0, 8, 9, 10]);
        assert_eq!(list(400, 400), [1, 0, 398, 399, 400]);
    }
}
