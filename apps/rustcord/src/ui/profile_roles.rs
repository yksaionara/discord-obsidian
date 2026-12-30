//! The roles on a profile, as Discord lists them (its web client's profile
//! modules, read 2026-12-28): pills on at most two lines of a small card with
//! "+N" for the others, all of them on the full profile; and the + with its
//! little window, a search over the roles you may give.
//!
//! One thing of RustCord's own: a click on a role opens who else has it, the
//! list that its mention in a message opens.

use super::media_viewer::elided;
use super::profile::subtle;
use super::{icon, paint_icon};
use crate::app::RustCord;
use crate::i18n::tr;
use crate::store::RoleRank;
use crate::style::{icon_font, overlay, rgb, Theme};
use discord::model::{permissions, Id, Role};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Key, Modifiers, Order, Rect, Response, RichText, Sense, Stroke, TextEdit, Ui, Vec2, WidgetType,
};

/// A pill's height, and the room between two.
const PILL: f32 = 24.0;
const GAP: f32 = 4.0;
/// The window under the +: its content's width, the search box and the rows
/// (at most five show), as in Discord's.
const W: f32 = 250.0;
const ROW: f32 = 40.0;
const ROWS: usize = 5;

/// What was clicked in a card's list of roles.
pub(super) enum Click {
    /// A role (where it is): who else has it.
    Open(Id, Rect),
    /// A role's ×.
    Remove(Id),
    /// The +, which is here.
    Add(Rect),
}

/// The open + window.
pub struct AddRole {
    guild: Id,
    user: Id,
    /// The + it hangs from.
    anchor: Rect,
    /// The frame it opened (that click doesn't close it).
    opened: u64,
    query: String,
    /// The role the arrow keys are on.
    at: Option<Id>,
}

/// One role as it will be drawn.
struct Pill<'a> {
    role: &'a Role,
    /// Ends in a × that takes it away.
    removable: bool,
    picture: Option<String>,
    /// How wide its name is.
    name: f32,
}

impl<'a> Pill<'a> {
    fn new(ui: &Ui, role: &'a Role, removable: bool) -> Self {
        let picture = role.icon_url().or_else(|| role.unicode_emoji.as_deref().map(crate::emoji::twemoji_url));
        let name = ui.painter().layout_no_wrap(role.name.clone(), FontId::proportional(12.0), Color32::PLACEHOLDER).size().x;
        Self { role, removable, picture, name }
    }

    /// Everything but the name: the edge and 2 px, a 20 px slot with the dot
    /// in it, the linked role's sign, the role's picture, and 8 px or the ×.
    fn around(&self) -> f32 {
        let sign = if self.role.is_linked() { 16.0 } else { 0.0 };
        let picture = if self.picture.is_some() { 16.0 } else { 0.0 };
        23.0 + sign + picture + if self.removable { 24.0 } else { 9.0 }
    }

    fn width(&self) -> f32 {
        self.around() + self.name
    }

    fn show(&self, ui: &Ui, t: &Theme, rect: Rect, look: &Look) -> Option<Click> {
        let r = self.role;
        let id = egui::Id::new(("profile_role", look.user.0, r.id.0));
        let resp = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        super::a11y(&resp, WidgetType::Button, &r.name);
        let p = ui.painter();
        p.rect(rect.shrink(0.5), 8.0, if resp.hovered() { overlay(0.08) } else { Color32::TRANSPARENT }, Stroke::new(1.0_f32, look.edge));
        let dot = pos2(rect.left() + 13.0, rect.center().y);
        p.circle_filled(dot, 6.0, dot_colour(t, r));
        let mut x = rect.left() + 23.0;
        if r.is_linked() {
            paint_icon(p, Rect::from_center_size(pos2(x + 6.0, dot.y), vec2(12.0, 12.0)), icon::LINK, t.interactive_normal);
            x += 16.0;
        }
        let name = elided(ui, &r.name, FontId::proportional(12.0), t.text_normal, (rect.width() - self.around() + 0.5).max(8.0));
        let (cut, end) = (name.elided, x + name.size().x);
        p.galley(pos2(x, dot.y - name.size().y / 2.0), name, t.text_normal);
        if let Some(u) = &self.picture {
            egui::Image::new(u.as_str()).paint_at(ui, Rect::from_center_size(pos2(end + 10.0, dot.y), vec2(12.0, 12.0)));
        }
        let mut click = resp.clicked().then_some(Click::Open(r.id, rect));
        if look.copy_id && resp.secondary_clicked() {
            let at = resp.interact_pointer_pos().unwrap_or(dot);
            let menu = RoleMenu { role: r.id, at, opened: ui.ctx().cumulative_pass_nr(), window: ui.ctx().viewport_id() };
            ui.data_mut(|d| d.insert_temp(menu_id(), menu));
        }
        // (Discord names it under the pointer where the pill couldn't.)
        if cut {
            resp.on_hover_text(&r.name);
        }
        if look.copy_colour && r.color != 0 {
            let hit = ui.interact(Rect::from_center_size(dot, vec2(12.0, 12.0)), id.with("colour"), Sense::click());
            if hit.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr("Copy role colour")).clicked() {
                ui.ctx().copy_text(rencord::plugins::better_role_dot::hex_colour(r.color));
            }
        }
        if self.removable {
            let slot = Rect::from_min_max(pos2(rect.right() - 24.0, rect.top()), rect.max);
            let x = ui.interact(slot, id.with("x"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            super::a11y(&x, WidgetType::Button, format!("{} {}", tr("Remove Role"), r.name));
            ui.painter().text(slot.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(8.0), if x.hovered() { t.header_primary } else { subtle(t) });
            if x.on_hover_text(tr("Remove Role")).clicked() {
                click = Some(Click::Remove(r.id));
            }
        }
        click
    }
}

/// A role's colour; without one, Discord's grey.
fn dot_colour(t: &Theme, r: &Role) -> Color32 {
    match r.shown_color() {
        0 => t.interactive_normal,
        c => rgb(c),
    }
}

/// How a card lists its roles.
struct Look {
    user: Id,
    /// The pills' 1 px edge.
    edge: Color32,
    /// Two lines, and "+N" for the rest.
    short: bool,
    /// Whether there's a +.
    add: bool,
    /// The window of the + is open.
    adding: bool,
    /// BetterRoleDot: a click on the dot copies its colour.
    copy_colour: bool,
    /// Developer Mode: "Copy Role ID" on a right-click.
    copy_id: bool,
}

/// How many pills this wide show on two lines of `room`, the second of which
/// keeps `buttons` free at its end; and how wide the last one shown may be.
fn two_lines(pills: &[f32], room: f32, buttons: f32) -> (usize, f32) {
    let second = room - buttons;
    let mut n = 0;
    for line in [room, second] {
        let mut x = 0.0;
        while let Some(w) = pills.get(n).map(|w| w.min(line)) {
            if x + w > line {
                break;
            }
            x += w + GAP;
            n += 1;
        }
    }
    (n, second)
}

/// Where boxes of these widths go, one after the other on lines `room` wide.
fn flow(widths: &[f32], room: f32) -> Vec<Vec2> {
    let mut at = vec2(0.0, 0.0);
    let place = |w: &f32| {
        if at.x > 0.0 && at.x + w > room + 0.01 {
            at = vec2(0.0, at.y + PILL + GAP);
        }
        let here = at;
        at.x += w + GAP;
        here
    };
    widths.iter().map(place).collect()
}

/// "+N", or the arrow that folds the list again.
fn more_button(ui: &Ui, t: &Theme, rect: Rect, look: &Look, hidden: Option<usize>) -> bool {
    let resp = ui.interact(rect, egui::Id::new(("profile_roles_more", look.user.0)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let colour = if resp.hovered() { t.header_primary } else { subtle(t) };
    ui.painter().rect(rect.shrink(0.5), 8.0, if resp.hovered() { overlay(0.08) } else { Color32::TRANSPARENT }, Stroke::new(1.0_f32, look.edge));
    let tip = match hidden {
        Some(n) => {
            ui.painter().text(pos2(rect.left() + 7.0, rect.center().y), Align2::LEFT_CENTER, format!("+{n}"), FontId::proportional(12.0), colour);
            tr("View All Roles")
        }
        None => {
            paint_icon(ui.painter(), Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), icon::CHEVRON_SMALL_LEFT, colour);
            tr("Collapse Roles")
        }
    };
    super::a11y(&resp, WidgetType::Button, tip);
    resp.on_hover_text(tip).clicked()
}

fn more_width(ui: &Ui, hidden: usize) -> f32 {
    (ui.painter().layout_no_wrap(format!("+{hidden}"), FontId::proportional(12.0), Color32::PLACEHOLDER).size().x + 16.0).max(PILL)
}

/// The +; with `label`, "Add role" beside it (someone without any).
fn add_button(ui: &Ui, t: &Theme, rect: Rect, look: &Look, label: bool) -> Response {
    let resp = ui.interact(rect, egui::Id::new(("profile_roles_add", look.user.0)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let colour = if resp.hovered() { t.header_primary } else { t.interactive_normal };
    let plus = if label { rect.left() + 9.0 } else { rect.center().x };
    ui.painter().text(pos2(plus, rect.center().y), Align2::CENTER_CENTER, icon::ADD, icon_font(11.0), colour);
    super::a11y(&resp, WidgetType::Button, tr("Add role"));
    if label {
        ui.painter().text(pos2(rect.left() + 20.0, rect.center().y), Align2::LEFT_CENTER, tr("Add role"), FontId::proportional(12.0), colour);
        return resp;
    }
    // (Its window covers the place the tooltip would take.)
    if look.adding {
        return resp;
    }
    resp.on_hover_text(tr("Add role"))
}

fn add_width(ui: &Ui, label: bool) -> f32 {
    match label {
        true => 24.0 + ui.painter().layout_no_wrap(tr("Add role").to_string(), FontId::proportional(12.0), Color32::PLACEHOLDER).size().x,
        false => PILL,
    }
}

/// The list: `roles`, the highest first, each with whether you may take it
/// away. What was clicked.
fn list(ui: &mut Ui, t: &Theme, roles: &[(Role, bool)], look: &Look) -> Option<Click> {
    let room = ui.available_width();
    let pills: Vec<Pill> = roles.iter().map(|(r, removable)| Pill::new(ui, r, *removable)).collect();
    let mut widths: Vec<f32> = pills.iter().map(|p| p.width().min(room)).collect();
    let add = look.add.then(|| add_width(ui, roles.is_empty()));

    // Two lines: as many as there's room for beside the buttons. ("+N" is
    // only there when some don't fit, and takes room itself.)
    let plus = add.map_or(0.0, |w| w + GAP);
    let (mut shown, mut last) = if look.short { two_lines(&widths, room, plus) } else { (pills.len(), room) };
    let folds = shown < pills.len();
    for _ in 0..3 {
        if !folds {
            break;
        }
        let (n, room_left) = two_lines(&widths, room, plus + more_width(ui, pills.len() - shown) + GAP);
        last = room_left;
        if n == shown {
            break;
        }
        shown = n;
    }
    // Opened by "+N", until the card closes.
    let key = egui::Id::new(("profile_roles_open", look.user.0));
    let pass = ui.ctx().cumulative_pass_nr();
    let open = folds && ui.data(|d| d.get_temp::<(bool, u64)>(key)).is_some_and(|(open, at)| open && at + 1 >= pass);
    if open {
        shown = pills.len();
    } else if let Some(w) = shown.checked_sub(1).and_then(|i| widths.get_mut(i)) {
        *w = w.min(last);
    }

    widths.truncate(shown);
    let hidden = pills.len() - shown;
    if folds {
        widths.push(if open { 26.0 } else { more_width(ui, hidden) });
    }
    widths.extend(add);
    let places = flow(&widths, room);
    let height = places.last().map_or(0.0, |at| at.y + PILL);
    let (rect, _) = ui.allocate_exact_size(vec2(room, height), Sense::hover());
    let mut slots = places.iter().zip(&widths).map(|(at, w)| Rect::from_min_size(rect.min + *at, vec2(*w, PILL)));

    let mut click = None;
    for (pill, slot) in pills[..shown].iter().zip(slots.by_ref()) {
        click = pill.show(ui, t, slot, look).or(click);
    }
    if folds {
        let turned = slots.next().is_some_and(|slot| more_button(ui, t, slot, look, (!open).then_some(hidden)));
        ui.data_mut(|d| d.insert_temp(key, (open != turned, pass)));
    }
    if let Some(slot) = slots.next() {
        if add_button(ui, t, slot, look, roles.is_empty()).clicked() {
            click = Some(Click::Add(slot));
        }
    }
    click
}

/// Whether `text` has the letters of `typed` in this order, as Discord's
/// search in the window goes ("mdr" finds "Moderator").
fn has_letters(text: &str, typed: &str) -> bool {
    let mut text = text.chars();
    typed.chars().all(|c| text.any(|t| t == c))
}

/// Right-clicking a role (Developer Mode): its menu.
#[derive(Clone, Copy)]
struct RoleMenu {
    role: Id,
    at: egui::Pos2,
    opened: u64,
    /// (A popped-out call has profiles of its own.)
    window: egui::ViewportId,
}

impl RoleMenu {
    /// The one open in the window being drawn.
    fn open(ctx: &egui::Context) -> Option<Self> {
        let window = ctx.viewport_id();
        ctx.data(|d| d.get_temp::<Self>(menu_id())).filter(|menu| menu.window == window)
    }
}

fn menu_id() -> egui::Id {
    egui::Id::new("profile_role_menu")
}

impl RustCord {
    /// `user`'s roles in `guild`, the highest first: as they are now (the
    /// gateway keeps RustCord's members current), else as `profile` has them.
    pub(super) fn profile_roles(&self, guild: Id, user: Id, profile: &[Id]) -> Vec<Role> {
        let theirs = self.store.members.get(&(guild, user)).map_or(profile, |m| &m.roles);
        let Some(gs) = self.store.guilds.get(&guild) else { return Vec::new() };
        let mut roles: Vec<Role> = gs.guild.roles.iter().filter(|r| r.id != guild && theirs.contains(&r.id)).cloned().collect();
        roles.sort_by_key(|r| std::cmp::Reverse(RoleRank::of(r)));
        roles
    }

    /// Whether you may take `role` from `user`. A linked role is everyone's
    /// own to leave, and nobody else's to take.
    fn can_take_role(&self, guild: Id, user: Id, role: &Role) -> bool {
        if role.is_linked() {
            Some(user) == self.store.me_id()
        } else {
            self.mod_can_give(guild, role)
        }
    }

    /// The list of `roles` on `user`'s card, `short` on the small ones; what
    /// was clicked in it.
    pub(super) fn role_list(&self, ui: &mut Ui, t: &Theme, guild: Id, user: Id, roles: Vec<Role>, short: bool, edge: Color32) -> Option<Click> {
        let look = Look {
            user,
            edge,
            short: short && self.rencord.enabled(rencord::plugins::always_expand_roles::ID).is_none(),
            add: self.store.has_perm(guild, permissions::MANAGE_ROLES),
            adding: self.add_role.as_ref().is_some_and(|open| open.user == user),
            copy_colour: self.rencord.enabled(rencord::plugins::better_role_dot::ID).is_some_and(|p| p.settings.bool("copyRoleColorInProfilePopout")),
            copy_id: self.developer_mode(),
        };
        let roles: Vec<(Role, bool)> = roles.into_iter().map(|r| (self.can_take_role(guild, user, &r), r)).map(|(may, r)| (r, may)).collect();
        list(ui, t, &roles, &look)
    }

    /// Does what a click in `user`'s roles asks for.
    pub(super) fn role_click(&mut self, guild: Id, user: Id, click: Click) {
        match click {
            Click::Open(role, at) => {
                self.open_role_popout(guild, Some(role), at);
                if let Some(p) = self.role_popout.as_mut() {
                    p.on_card = true;
                }
            }
            Click::Remove(role) => self.mod_set_role(guild, user, role, false),
            Click::Add(anchor) => {
                self.add_role = match self.add_role.take() {
                    Some(open) if open.user == user => None,
                    _ => Some(AddRole { guild, user, anchor, opened: self.ctx.cumulative_pass_nr(), query: String::new(), at: None }),
                };
            }
        }
    }

    /// Whether something small is open over a card that takes the click or
    /// Escape which would close the card.
    pub(super) fn role_windows_open(&self) -> bool {
        self.add_role.is_some() || self.role_popout.as_ref().is_some_and(|p| p.on_card) || RoleMenu::open(&self.ctx).is_some()
    }

    /// The window under a card's +: the roles you may give them, with a
    /// search. A click (or the arrow keys and Enter) gives one and closes it.
    pub fn add_role_ui(&mut self, ctx: &egui::Context) {
        self.role_menu_ui(ctx);
        let Some(mut p) = self.add_role.take() else { return };
        // (It goes with its card.)
        let on = |user: Option<Id>| user == Some(p.user);
        if !on(self.profile.as_ref().map(|c| c.user.id)) && !on(self.full_profile.as_ref().map(|c| c.user.id)) {
            return;
        }
        let Some(gs) = self.store.guilds.get(&p.guild) else { return };
        let t = self.theme.clone();
        let has = self.store.members.get(&(p.guild, p.user)).map_or(&[][..], |m| &m.roles);
        let mut roles: Vec<&Role> = gs.guild.roles.iter().filter(|r| !has.contains(&r.id) && self.mod_can_give(p.guild, r)).collect();
        roles.sort_by_key(|r| std::cmp::Reverse(RoleRank::of(r)));
        let none = roles.is_empty();
        if !p.query.trim().is_empty() {
            let typed = p.query.to_lowercase();
            roles.retain(|r| has_letters(&r.name.to_lowercase(), &typed));
        }

        // The keys, before the search box sees them. As Discord's: nothing is
        // picked until an arrow key says so.
        let mut moved = false;
        let mut pick = None;
        ctx.input_mut(|i| {
            let mut step = |key: Key, to: &dyn Fn(Option<usize>, usize) -> usize| {
                if i.consume_key(Modifiers::NONE, key) {
                    if let Some(last) = roles.len().checked_sub(1) {
                        let row = roles.iter().position(|r| Some(r.id) == p.at);
                        p.at = Some(roles[to(row, last).min(last)].id);
                        moved = true;
                    }
                }
            };
            step(Key::ArrowDown, &|at, _| at.map_or(0, |at| at + 1));
            step(Key::PageDown, &|at, _| at.map_or(0, |at| at + 10));
            step(Key::ArrowUp, &|at, _| at.map_or(0, |at| at.saturating_sub(1)));
            step(Key::PageUp, &|at, _| at.map_or(0, |at| at.saturating_sub(10)));
            step(Key::Home, &|_, _| 0);
            step(Key::End, &|_, last| last);
            if i.consume_key(Modifiers::NONE, Key::Enter) {
                pick = p.at.filter(|at| roles.iter().any(|r| r.id == *at));
            }
        });

        let rows = roles.len().clamp(1, ROWS) as f32;
        let size = vec2(W + 18.0, 18.0 + ROW + 8.0 + rows * ROW);
        // Under the +, centred on it; above it where the window ends.
        let screen = ctx.screen_rect().shrink(8.0);
        let left = p.anchor.center().x - size.x / 2.0;
        let below = p.anchor.bottom() + size.y <= screen.bottom() || p.anchor.top() - size.y < screen.top();
        let top = if below { p.anchor.bottom() } else { p.anchor.top() - size.y };
        let frame = ctx.cumulative_pass_nr();
        let area = egui::Area::new(egui::Id::new("add_role")).order(Order::Foreground).fixed_pos(pos2(left, top)).constrain_to(screen).show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            Frame::none().fill(t.surface_high).stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(8.0).shadow(super::popups::popup_shadow()).inner_margin(9.0).show(ui, |ui| {
                ui.set_width(W);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if search_box(ui, &t, &mut p.query, frame <= p.opened + 1) {
                    p.at = None;
                }
                ui.add_space(4.0);
                super::scroll::vertical().max_height(ROWS as f32 * ROW).auto_shrink([false, true]).show(ui, |ui| {
                    ui.set_width(W);
                    if roles.is_empty() {
                        let (r, _) = ui.allocate_exact_size(vec2(W, ROW), Sense::hover());
                        let text = tr(if none { "No roles you can add." } else { "No results found" });
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.0), t.text_muted);
                    }
                    for role in &roles {
                        let picked = p.at == Some(role.id);
                        let resp = role_row(ui, &t, role, picked);
                        if moved && picked {
                            // (Rows count as in sight up to this far outside.)
                            ui.scroll_to_rect(resp.rect.expand(ui.visuals().clip_rect_margin), None);
                        }
                        if resp.clicked() {
                            pick = Some(role.id);
                        }
                    }
                });
                ui.add_space(4.0);
            });
        });
        let shut = ctx.input(|i| i.key_pressed(Key::Escape)) || (area.response.clicked_elsewhere() && frame > p.opened + 1);
        match pick {
            Some(role) => self.mod_set_role(p.guild, p.user, role, true),
            None if !shut => self.add_role = Some(p),
            None => {}
        }
    }

    /// Right-clicking a role with Developer Mode on: "Copy Role ID".
    fn role_menu_ui(&mut self, ctx: &egui::Context) {
        let Some(menu) = RoleMenu::open(ctx) else { return };
        let t = self.theme.clone();
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape)) || (self.profile.is_none() && self.full_profile.is_none());
        let area = egui::Area::new(menu_id()).order(Order::Foreground).fixed_pos(menu.at).constrain(true).show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            super::ctx_menu_frame(&t).show(ui, |ui| {
                ui.set_width(152.0);
                if super::ctx_row(ui, &t, None, "Copy Role ID", None, false, true).clicked() {
                    ui.ctx().copy_text(menu.role.to_string());
                    close = true;
                }
            });
        });
        if close || (area.response.clicked_elsewhere() && ctx.cumulative_pass_nr() > menu.opened + 1) {
            ctx.data_mut(|d| d.remove::<RoleMenu>(menu_id()));
        }
    }
}

/// The window's search box, which has the keyboard while it's open. Whether
/// something was typed.
fn search_box(ui: &mut Ui, t: &Theme, query: &mut String, opening: bool) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(W, ROW), Sense::hover());
    ui.painter().rect_filled(rect, 8.0, super::select::field_fill(t));
    let id = egui::Id::new("add_role_search");
    let focused = ui.memory(|m| m.has_focus(id));
    let (edge, width) = if focused { (t.accent, 2.0) } else { (overlay(0.2), 1.0) };
    ui.painter().rect_stroke(rect.shrink(width / 2.0), 8.0 - width / 2.0, Stroke::new(width, edge));
    let inner = Rect::from_min_max(rect.min + vec2(12.0, 0.0), rect.max - vec2(8.0, 0.0));
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let edit = TextEdit::singleline(query).id(id).frame(false).margin(Vec2::ZERO).desired_width(inner.width());
    let resp = ui.add(edit.hint_text(RichText::new(tr("Role")).color(t.text_muted)).font(FontId::proportional(16.0)).text_color(t.text_normal));
    if opening || ui.memory(|m| m.focused().is_none()) {
        resp.request_focus();
    }
    resp.changed()
}

/// A role in the window: its dot in a 32 px slot, its name after it.
fn role_row(ui: &mut Ui, t: &Theme, role: &Role, picked: bool) -> Response {
    let (_, row) = ui.allocate_space(vec2(ui.available_width(), ROW));
    let resp = ui.interact(row, egui::Id::new(("add_role_row", role.id.0)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    if !ui.is_rect_visible(row) {
        return resp;
    }
    super::a11y(&resp, WidgetType::Button, &role.name);
    let row = row.shrink2(vec2(4.0, 0.0));
    if resp.hovered() || picked {
        ui.painter().rect_filled(row, 4.0, t.bg_selected);
    }
    ui.painter().circle_filled(pos2(row.left() + 14.0, row.center().y), 6.0, dot_colour(t, role));
    let name = elided(ui, &role.name, FontId::proportional(16.0), t.header_primary, row.width() - 36.0 - 8.0);
    ui.painter().galley(pos2(row.left() + 36.0, row.center().y - name.size().y / 2.0), name, t.header_primary);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_many_roles_as_fit_on_two_lines_beside_the_buttons() {
        // All of them fit: 3 on the first line, 1 on the second.
        assert_eq!(two_lines(&[80.0, 80.0, 80.0, 80.0], 268.0, 28.0).0, 4);
        // The second line keeps the buttons' room free.
        assert_eq!(two_lines(&[130.0; 6], 268.0, 60.0), (3, 208.0));
        assert_eq!(two_lines(&[130.0; 6], 268.0, 0.0), (4, 268.0));
        // A long name takes a line of its own, cut to what is there.
        assert_eq!(two_lines(&[400.0, 400.0, 50.0], 268.0, 60.0).0, 2);
        assert_eq!(two_lines(&[], 268.0, 28.0).0, 0);
    }

    #[test]
    fn boxes_go_on_to_the_next_line_when_one_is_full() {
        assert_eq!(flow(&[100.0, 100.0, 100.0, 24.0], 268.0), [vec2(0.0, 0.0), vec2(104.0, 0.0), vec2(0.0, 28.0), vec2(104.0, 28.0)]);
        // (One wider than the line still gets one.)
        assert_eq!(flow(&[300.0, 24.0], 268.0), [vec2(0.0, 0.0), vec2(0.0, 28.0)]);
        assert!(flow(&[], 268.0).is_empty());
    }

    #[test]
    fn the_search_finds_letters_in_order() {
        assert!(has_letters("moderator", "mdr"));
        assert!(has_letters("moderator", ""));
        assert!(!has_letters("moderator", "rm"));
        assert!(has_letters("verified member", "d m"));
    }
}
