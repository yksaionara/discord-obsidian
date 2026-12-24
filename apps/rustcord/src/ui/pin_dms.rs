//! Rencord's PinDMs in the DM list: your own groups above "Direct Messages",
//! each under a header in its colour that opens and closes it. What's in them
//! is kept by the plugin (`rencord::plugins::pin_dms`).

use super::button::{Alert, Button};
use super::guild_menu::{draw_menu, Row};
use super::server_settings::{swatch, ROLE_COLORS};
use crate::app::RustCord;
use crate::i18n::tr;
use crate::style::{icon, icon_font, medium, Theme};
use discord::model::Id;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Key, Pos2, Rect, Sense, Stroke, TextEdit, Ui};
use rencord::plugins::pin_dms::{self, Group};
use std::collections::HashMap;

const MAX_NAME: usize = 40;

/// One thing in the DM list, from the top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Entry {
    /// A group's header.
    Group(usize),
    /// The "Direct Messages" header, over everything in no group.
    DirectMessages,
    Dm(Id),
}

/// What of it is open.
#[derive(Default)]
pub struct PinDms {
    /// A group's right-click menu: which, where, and the frame it opened on.
    menu: Option<(usize, Pos2, u64)>,
    dialog: Option<Dialog>,
}

/// "New group" or "Edit group".
struct Dialog {
    /// The group being edited; None for a new one.
    group: Option<usize>,
    /// The direct message a new group starts with.
    first: Option<Id>,
    name: String,
    color: u32,
}

/// The DM menu's rows of this plugin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum DmAct {
    New,
    Into(usize),
    Out,
    Up,
    Down,
    Import,
}

#[derive(Clone, Copy)]
enum GroupAct {
    Edit,
    Up,
    Down,
    Delete,
}

/// The list's entries: each group with its messages (`shown_closed` picks the
/// ones a closed group still shows), then everything else. `list` is every
/// direct message, newest first; `own_order` keeps the order in the groups.
fn entries(groups: &[Group], list: &[Id], own_order: bool, shown_closed: impl Fn(Id) -> bool) -> Vec<Entry> {
    let mut out = Vec::with_capacity(list.len() + groups.len() + 1);
    // Where each grouped message is: which group, and its place in it.
    let mut places: HashMap<Id, (usize, usize)> = HashMap::new();
    for (i, g) in groups.iter().enumerate() {
        for (at, c) in g.channels.iter().enumerate() {
            places.entry(*c).or_insert((i, at));
        }
    }
    let mut inside: Vec<Vec<(usize, Id)>> = vec![Vec::new(); groups.len()];
    let mut rest = Vec::new();
    for c in list {
        match places.get(c) {
            Some(&(i, at)) if !groups[i].collapsed || shown_closed(*c) => inside[i].push((at, *c)),
            Some(_) => {}
            None => rest.push(Entry::Dm(*c)),
        }
    }
    for (i, mut dms) in inside.into_iter().enumerate() {
        if own_order {
            dms.sort_unstable_by_key(|(at, _)| *at);
        }
        out.push(Entry::Group(i));
        out.extend(dms.into_iter().map(|(_, c)| Entry::Dm(c)));
    }
    out.push(Entry::DirectMessages);
    out.append(&mut rest);
    out
}

impl RustCord {
    /// Your groups, or None with the plugin off.
    pub(super) fn dm_groups(&self) -> Option<Vec<Group>> {
        let plugin = self.rencord.enabled(pin_dms::ID)?;
        Some(pin_dms::groups(&plugin.settings, self.store.me_id()?))
    }

    fn save_dm_groups(&mut self, groups: &[Group]) {
        let Some(me) = self.store.me_id() else { return };
        let Some(index) = self.rencord.entries().iter().position(|e| e.meta.id == pin_dms::ID) else { return };
        let (key, value) = pin_dms::stored(me, groups);
        self.rencord.set_setting(index, &key, value);
    }

    /// The DM list in order: Discord's pinned ones first under "Direct
    /// Messages", as without the plugin.
    pub(super) fn dm_entries(&self, groups: &[Group]) -> Vec<Entry> {
        let mut list = self.store.dm_list().to_vec();
        list.sort_by_key(|id| !self.store.pinned_dms.contains(id));
        let own_order = self.rencord.enabled(pin_dms::ID).is_some_and(|p| pin_dms::own_order(&p.settings));
        let open = self.current_channel.filter(|_| !self.friends_open);
        entries(groups, &list, own_order, |c| Some(c) == open || self.store.mentions(c) > 0)
    }

    /// The direct messages the list shows, from the top.
    pub(super) fn dms_shown(&self) -> Vec<Id> {
        let entries = self.dm_entries(&self.dm_groups().unwrap_or_default());
        entries.into_iter().filter_map(|e| if let Entry::Dm(id) = e { Some(id) } else { None }).collect()
    }

    /// Group `i`'s header. A click opens or closes it, a right-click has its menu.
    pub(super) fn dm_group_header(&mut self, ui: &mut Ui, t: &Theme, i: usize, groups: &[Group]) {
        let Some(g) = groups.get(i) else { return };
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        super::a11y(&resp, egui::WidgetType::CollapsingHeader, &g.name);
        let color = if g.color == 0 { t.channel_default } else { Color32::from_rgb((g.color >> 16) as u8, (g.color >> 8) as u8, g.color as u8) };
        let color = if resp.hovered() { color.lerp_to_gamma(t.header_primary, 0.35) } else { color };
        let y = rect.center().y + 2.0;
        let arrow = if g.collapsed { icon::CHEVRON } else { icon::CHEVRON_DOWN };
        ui.painter().text(pos2(rect.right() - 24.0, y), Align2::CENTER_CENTER, arrow, icon_font(12.0), color);
        let name = super::elide_text_emoji(ui, &g.name, &medium(14.0), rect.width() - 16.0 - 40.0);
        super::paint_text_emoji(ui, ui.painter(), pos2(rect.left() + 16.0, y), &name, medium(14.0), color);
        if resp.secondary_clicked() {
            let at = resp.interact_pointer_pos().unwrap_or(rect.center());
            self.dm_menu = None;
            self.pin_dms.menu = Some((i, at, ui.ctx().cumulative_pass_nr()));
        } else if resp.clicked() {
            let mut groups = groups.to_vec();
            groups[i].collapsed ^= true;
            self.save_dm_groups(&groups);
        }
    }

    /// The DM menu's "Pin DMs" row for `channel`; None with the plugin off.
    pub(super) fn dm_group_rows<A: Copy>(&self, channel: Id, act: impl Fn(DmAct) -> A) -> Option<Row<A>> {
        let groups = self.dm_groups()?;
        let row = |label: String, what: DmAct, enabled: bool| Row::Item { glyph: None, label, sub: None, act: act(what), danger: false, enabled };
        let mut rows = vec![row(tr("New Group").into(), DmAct::New, true)];
        let inside = pin_dms::group_of(&groups, channel);
        rows.extend(groups.iter().enumerate().map(|(i, g)| row(g.name.clone(), DmAct::Into(i), Some(i) != inside)));
        if let Some(i) = inside {
            rows.push(Row::Sep);
            if self.rencord.enabled(pin_dms::ID).is_some_and(|p| pin_dms::own_order(&p.settings)) {
                let at = groups[i].channels.iter().position(|c| *c == channel).unwrap_or(0);
                rows.push(row(tr("Move Up").into(), DmAct::Up, at > 0));
                rows.push(row(tr("Move Down").into(), DmAct::Down, at + 1 < groups[i].channels.len()));
            }
            rows.push(row(tr("Remove From Group").into(), DmAct::Out, true));
        }
        if groups.is_empty() {
            rows.push(Row::Sep);
            rows.push(row(tr("Import from Vencord…").into(), DmAct::Import, true));
        }
        Some(Row::Sub { glyph: None, label: tr("Pin DMs").into(), sub: None, rows })
    }

    pub(super) fn dm_group_act(&mut self, channel: Id, act: DmAct) {
        let Some(mut groups) = self.dm_groups() else { return };
        match act {
            DmAct::New => {
                self.pin_dms.dialog = Some(Dialog { group: None, first: Some(channel), name: String::new(), color: pin_dms::COLORS[groups.len() % pin_dms::COLORS.len()] });
                return;
            }
            DmAct::Import => return self.import_dm_groups(),
            DmAct::Into(i) => pin_dms::put(&mut groups, channel, Some(i)),
            DmAct::Out => pin_dms::put(&mut groups, channel, None),
            DmAct::Up | DmAct::Down => {
                let Some(g) = pin_dms::group_of(&groups, channel).map(|i| &mut groups[i]) else { return };
                let at = g.channels.iter().position(|c| *c == channel).unwrap_or(0);
                pin_dms::shift(&mut g.channels, at, act == DmAct::Up);
            }
        }
        self.save_dm_groups(&groups);
    }

    /// Take the groups over from Vencord's settings (its backup file).
    fn import_dm_groups(&mut self) {
        let Some(me) = self.store.me_id() else { return };
        let Some(path) = rfd::FileDialog::new().set_title(tr("Import from Vencord…")).add_filter("JSON", &["json"]).pick_file() else { return };
        let groups = std::fs::read_to_string(&path).ok().and_then(|text| pin_dms::from_vencord(&text, me));
        match groups {
            Some(groups) => {
                self.save_dm_groups(&groups);
                self.toast_success(tr("Imported your pinned DMs.").to_owned());
            }
            None => self.toast(tr("That file has no pinned DMs from Vencord."), true),
        }
    }

    /// A group's menu and its dialog.
    pub(super) fn pin_dms_ui(&mut self, ctx: &egui::Context) {
        if self.pin_dms.menu.is_none() && self.pin_dms.dialog.is_none() {
            return;
        }
        let Some(mut groups) = self.dm_groups() else {
            self.pin_dms = PinDms::default();
            return;
        };
        let t = self.theme.clone();
        if let Some((i, at, opened)) = self.pin_dms.menu.filter(|(i, ..)| *i < groups.len()) {
            let row = |label: &str, act: GroupAct, danger: bool, enabled: bool| Row::Item { glyph: None, label: tr(label).into(), sub: None, act, danger, enabled };
            let rows = [
                row("Edit Group", GroupAct::Edit, false, true),
                row("Move Up", GroupAct::Up, false, i > 0),
                row("Move Down", GroupAct::Down, false, i + 1 < groups.len()),
                Row::Sep,
                row("Delete Group", GroupAct::Delete, true, true),
            ];
            let (mut pick, mut rects) = (None, Vec::new());
            draw_menu(ctx, &t, egui::Id::new("pin_dms_menu"), at, &rows, 0, &mut pick, &mut rects);
            let outside = ctx.cumulative_pass_nr() > opened + 1 && ctx.input(|input| input.pointer.any_pressed() && input.pointer.interact_pos().is_some_and(|p| !rects.iter().any(|r: &Rect| r.contains(p))));
            if pick.is_some() || outside || ctx.input(|input| input.key_pressed(Key::Escape)) {
                self.pin_dms.menu = None;
            }
            match pick {
                Some(GroupAct::Edit) => self.pin_dms.dialog = Some(Dialog { group: Some(i), first: None, name: groups[i].name.clone(), color: groups[i].color }),
                Some(act @ (GroupAct::Up | GroupAct::Down)) => {
                    pin_dms::shift(&mut groups, i, matches!(act, GroupAct::Up));
                    self.save_dm_groups(&groups);
                }
                // (Its messages go back to the rest of the list.)
                Some(GroupAct::Delete) => {
                    groups.remove(i);
                    self.save_dm_groups(&groups);
                }
                None => {}
            }
        }
        self.dm_group_dialog(ctx, &t, groups);
    }

    fn dm_group_dialog(&mut self, ctx: &egui::Context, t: &Theme, mut groups: Vec<Group>) {
        let Some(dialog) = self.pin_dms.dialog.as_mut() else { return };
        let title = tr(if dialog.group.is_some() { "Edit Group" } else { "New Group" });
        let field_id = egui::Id::new("pin_dms_name");
        let mut entered = false;
        let named = !dialog.name.trim().is_empty();
        let answer = Alert::new("pin_dms_dialog", title, Button::primary(if dialog.group.is_some() { "Save" } else { "Create" }).enabled(named)).show(ctx, t, |ui| {
            ui.add_space(8.0);
            let (field, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            let fresh = ui.data(|d| d.get_temp::<bool>(field_id)).is_none();
            let focused = ui.memory(|m| m.has_focus(field_id));
            ui.painter().rect(field, 8.0, t.input_bg, Stroke::new(1.0_f32, if focused { t.text_link } else { t.border_subtle }));
            let edit = TextEdit::singleline(&mut dialog.name).id(field_id).frame(false).margin(egui::Margin::ZERO).hint_text(tr("Group Name")).char_limit(MAX_NAME).font(FontId::proportional(16.0)).text_color(t.text_normal).vertical_align(egui::Align::Center);
            let resp = ui.put(field.shrink2(vec2(12.0, 1.0)), edit);
            if fresh {
                resp.request_focus();
                ui.data_mut(|d| d.insert_temp(field_id, true));
            }
            entered = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.add_space(12.0);
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for row in ROLE_COLORS.chunks(10) {
                ui.horizontal(|ui| {
                    for &c in row {
                        if swatch(ui, c, vec2(26.0, 26.0), dialog.color == c).clicked() {
                            dialog.color = c;
                        }
                    }
                });
            }
            ui.add_space(8.0);
        });
        if !(answer.cancel || (named && (answer.confirm || entered))) {
            return;
        }
        ctx.data_mut(|d| d.remove::<bool>(field_id));
        let Some(dialog) = self.pin_dms.dialog.take().filter(|_| !answer.cancel) else { return };
        let name = dialog.name.trim().to_owned();
        match dialog.group.and_then(|i| groups.get_mut(i)) {
            Some(g) => (g.name, g.color) = (name, dialog.color),
            None => {
                groups.push(Group { name, color: dialog.color, ..Default::default() });
                if let Some(channel) = dialog.first {
                    let last = groups.len() - 1;
                    pin_dms::put(&mut groups, channel, Some(last));
                }
            }
        }
        self.save_dm_groups(&groups);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(channels: &[u64], collapsed: bool) -> Group {
        Group { name: "Friends".into(), channels: channels.iter().map(|c| Id(*c)).collect(), collapsed, ..Default::default() }
    }

    #[test]
    fn groups_come_first_and_nothing_is_listed_twice() {
        let list = [Id(1), Id(2), Id(3), Id(4)];
        // (9 is a direct message that has been closed.)
        let groups = [group(&[4, 9, 2], false)];
        use Entry::*;
        assert_eq!(entries(&groups, &list, false, |_| false), [Group(0), Dm(Id(2)), Dm(Id(4)), DirectMessages, Dm(Id(1)), Dm(Id(3))]);
        assert_eq!(entries(&groups, &list, true, |_| false)[1..3], [Dm(Id(4)), Dm(Id(2))]);
        assert_eq!(entries(&[], &list, false, |_| false).len(), 5);
    }

    #[test]
    fn a_closed_group_still_shows_what_needs_you() {
        let list = [Id(1), Id(2)];
        use Entry::*;
        assert_eq!(entries(&[group(&[1, 2], true)], &list, false, |c| c == Id(2)), [Group(0), Dm(Id(2)), DirectMessages]);
    }
}
