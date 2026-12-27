//! Friends → Online and All in another order, or cut down to some of them,
//! and labels of your own to group friends by ("Family", "Raid team"). The
//! order and the labels are kept on this PC, the filter until RustCord
//! closes. Nobody else sees any of it, and none of it asks Discord anything.

use super::guild_menu::{item, Row};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{icon, icon_font, medium, Theme};
use discord::model::{ClientStatus, Id};
use eframe::egui::{self, pos2, vec2, Align2, Key, Rect, Sense, Ui};
use serde::{Deserialize, Serialize};

const MAX_LABELS: usize = 40;
const MAX_NAME: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FriendOrder {
    #[default]
    Name,
    /// Online, Idle, Do Not Disturb, Offline.
    Status,
    /// The latest direct message first.
    Recent,
}

const ORDERS: [(FriendOrder, &str); 3] = [(FriendOrder::Name, "Name"), (FriendOrder::Status, "Status"), (FriendOrder::Recent, "Latest message")];

/// Which friends the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FriendFilter {
    #[default]
    Everyone,
    InVoice,
    Playing,
    Desktop,
    Mobile,
    Web,
    /// One of `LocalPrefs::friend_labels`, by its place there.
    Label(usize),
}

const FILTERS: [(FriendFilter, &str); 6] = [
    (FriendFilter::Everyone, "Everyone"),
    (FriendFilter::InVoice, "In a voice channel"),
    (FriendFilter::Playing, "Playing a game"),
    (FriendFilter::Desktop, "On the desktop app"),
    (FriendFilter::Mobile, "On a phone"),
    (FriendFilter::Web, "In a browser"),
];

/// A label of yours and the friends who have it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FriendLabel {
    pub name: String,
    pub friends: Vec<Id>,
}

/// What the list's menu can do.
#[derive(Clone, Copy)]
pub(super) enum ListAct {
    Order(FriendOrder),
    Show(FriendFilter),
    New,
    Delete(usize),
}

/// The dialog for a new label, and the friend it's given to at once.
#[derive(Clone, Default)]
pub struct NewLabel {
    name: String,
    friend: Option<Id>,
}

fn status_rank(status: &str) -> u8 {
    match status {
        "online" | "streaming" => 0,
        "idle" => 1,
        "dnd" => 2,
        _ => 3,
    }
}

fn on(clients: &ClientStatus, filter: FriendFilter) -> bool {
    match filter {
        FriendFilter::Desktop => clients.desktop.is_some(),
        FriendFilter::Mobile => clients.mobile.is_some(),
        FriendFilter::Web => clients.web.is_some(),
        _ => true,
    }
}

impl RustCord {
    /// Whether the friends list shows `user` with the filter that's on.
    pub(super) fn friend_shown(&self, user: Id) -> bool {
        let presence = || self.store.presences.get(&user).filter(|p| p.status != "offline");
        match self.friend_filter {
            FriendFilter::Everyone => true,
            FriendFilter::InVoice => self.store.voice_channel_of(user).is_some(),
            FriendFilter::Playing => presence().is_some_and(|p| p.activities.iter().any(|a| a.kind == 0)),
            FriendFilter::Label(i) => self.prefs.friend_labels.get(i).is_some_and(|l| l.friends.contains(&user)),
            f => presence().is_some_and(|p| on(&p.client_status, f)),
        }
    }

    /// Where `user` goes in the friends list, before their name decides.
    pub(super) fn friend_rank(&self, user: Id) -> (u8, u64) {
        match self.prefs.friend_order {
            FriendOrder::Name => (0, 0),
            FriendOrder::Status => (status_rank(self.store.status_of(user)), 0),
            FriendOrder::Recent => {
                let dm = self.store.channels.private().find(|c| c.kind == discord::model::channel_kind::DM && c.recipients.first().is_some_and(|u| u.id == user));
                (0, u64::MAX - dm.and_then(|c| c.last_message_id).map_or(0, |m| m.0))
            }
        }
    }

    /// The button at the list's header, `right` its right end: which order
    /// and filter are on, and the menu to change them.
    pub(super) fn friend_list_button(&mut self, ui: &mut Ui, t: &Theme, right: egui::Pos2) {
        let filter = match self.friend_filter {
            FriendFilter::Label(i) => self.prefs.friend_labels.get(i).map(|l| l.name.clone()),
            f => FILTERS.iter().find(|(x, _)| *x == f && f != FriendFilter::Everyone).map(|(_, name)| tr(name).to_string()),
        };
        let filtered = filter.is_some();
        let text = filter.unwrap_or_else(|| tr("Sort and filter").to_string());
        let color = |hovered: bool| if filtered { t.accent } else if hovered { t.header_primary } else { t.text_muted };
        let galley = ui.painter().layout_no_wrap(text.clone(), medium(14.0), egui::Color32::PLACEHOLDER);
        let r = Rect::from_min_max(pos2(right.x - galley.size().x - 32.0, right.y - 14.0), pos2(right.x, right.y + 14.0));
        let resp = ui.interact(r, egui::Id::new("friend_list_tools"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        super::a11y(&resp, egui::WidgetType::Button, &text);
        let open = self.friend_list_menu.is_some();
        if resp.hovered() || open {
            ui.painter().rect_filled(r, 6.0, t.bg_hover);
        }
        let color = color(resp.hovered() || open);
        ui.painter().galley_with_override_text_color(pos2(r.left() + 8.0, r.center().y - galley.size().y / 2.0), galley, color);
        ui.painter().text(pos2(r.right() - 12.0, r.center().y), Align2::CENTER_CENTER, icon::CHEVRON_DOWN, icon_font(12.0), color);
        if resp.clicked() {
            self.friend_list_menu = if open { None } else { Some((r.left_bottom() + vec2(0.0, 4.0), ui.ctx().cumulative_pass_nr())) };
            ui.data_mut(|d| d.remove::<Vec<usize>>(super::guild_menu::sub_path_id()));
        }
    }

    pub(super) fn friend_list_menu_ui(&mut self, ctx: &egui::Context) {
        if let Some((at, opened)) = self.friend_list_menu {
            let t = self.theme.clone();
            let mut rows = vec![Row::Label("Sort by".into())];
            rows.extend(ORDERS.iter().map(|&(o, name)| Row::Radio { label: name.into(), sub: None, on: self.prefs.friend_order == o, act: ListAct::Order(o) }));
            rows.push(Row::Sep);
            rows.push(Row::Label("Show".into()));
            rows.extend(FILTERS.iter().map(|&(f, name)| Row::Radio { label: name.into(), sub: None, on: self.friend_filter == f, act: ListAct::Show(f) }));
            rows.push(Row::Sep);
            rows.push(Row::Label("Your labels".into()));
            for (i, l) in self.prefs.friend_labels.iter().enumerate() {
                let f = FriendFilter::Label(i);
                rows.push(Row::Radio { label: l.name.clone(), sub: Some(l.friends.len().to_string()), on: self.friend_filter == f, act: ListAct::Show(f) });
            }
            rows.push(item(None, "New Label…", ListAct::New));
            if let FriendFilter::Label(i) = self.friend_filter {
                if let Some(l) = self.prefs.friend_labels.get(i) {
                    let label = trf("Delete “{name}”", &[("name", &l.name)]);
                    rows.push(Row::Item { glyph: None, label, sub: None, act: ListAct::Delete(i), danger: true, enabled: true });
                }
            }
            let (mut picked, mut rects) = (None, Vec::new());
            super::guild_menu::draw_menu(ctx, &t, egui::Id::new("friend_list_menu"), at, &rows, 0, &mut picked, &mut rects);
            let outside = ctx.cumulative_pass_nr() > opened + 1 && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rects.iter().any(|r: &Rect| r.contains(p))));
            if picked.is_some() || outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.friend_list_menu = None;
            }
            match picked {
                Some(ListAct::Order(o)) => {
                    self.prefs.friend_order = o;
                    self.save_prefs();
                }
                Some(ListAct::Show(f)) => self.friend_filter = f,
                Some(ListAct::New) => self.new_friend_label = Some(NewLabel::default()),
                Some(ListAct::Delete(i)) => {
                    self.prefs.friend_labels.remove(i);
                    self.friend_filter = FriendFilter::Everyone;
                    self.save_prefs();
                }
                None => {}
            }
        }
        self.new_friend_label_ui(ctx);
    }

    /// Their labels, for the friend menu: each on or off.
    pub(super) fn friend_label_states(&self, user: Id) -> Vec<(String, bool)> {
        self.prefs.friend_labels.iter().map(|l| (l.name.clone(), l.friends.contains(&user))).collect()
    }

    pub(super) fn toggle_friend_label(&mut self, i: usize, user: Id) {
        let Some(l) = self.prefs.friend_labels.get_mut(i) else { return };
        if !l.friends.contains(&user) {
            l.friends.push(user);
        } else {
            l.friends.retain(|f| *f != user);
        }
        self.save_prefs();
    }

    pub(super) fn open_new_friend_label(&mut self, friend: Id) {
        self.new_friend_label = Some(NewLabel { name: String::new(), friend: Some(friend) });
    }

    fn new_friend_label_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.new_friend_label.take() else { return };
        let t = self.theme.clone();
        let taken = |name: &str| self.prefs.friend_labels.iter().any(|l| l.name.eq_ignore_ascii_case(name));
        let mut create = false;
        let mut cancel = ctx.input(|i| i.key_pressed(Key::Escape));
        let out = super::guild_menu::dialog(ctx, &t, tr("New Label"), Some(tr("Groups friends in your list. Only you see it, on this PC.")), 440.0, |ui| {
            let r = super::compose_tools::form_input(ui, &t, &mut dialog.name, tr("Name"), MAX_NAME, egui::Id::new("friend_label_name"));
            if ui.memory(|m| m.focused().is_none()) {
                r.request_focus();
            }
            let name = dialog.name.trim();
            let ok = !name.is_empty() && !taken(name) && self.prefs.friend_labels.len() < MAX_LABELS;
            if !name.is_empty() && taken(name) {
                ui.add_space(4.0);
                ui.colored_label(t.danger, tr("You already have a label with this name."));
            }
            ui.add_space(20.0);
            super::guild_menu::footer(ui, |ui| {
                create = ui.add_enabled_ui(ok, |ui| super::guild_menu::primary(ui, &t, "Create").clicked()).inner || (ok && ui.input(|i| i.key_pressed(Key::Enter)));
                cancel |= super::guild_menu::secondary(ui, &t, "Cancel").clicked();
            });
        });
        if create {
            self.prefs.friend_labels.push(FriendLabel { name: dialog.name.trim().to_string(), friends: dialog.friend.into_iter().collect() });
            self.save_prefs();
        } else if !cancel && !out {
            self.new_friend_label = Some(dialog);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_on_what() {
        let clients = ClientStatus { mobile: Some("online".into()), ..Default::default() };
        assert!(on(&clients, FriendFilter::Mobile) && on(&clients, FriendFilter::Everyone));
        assert!(!on(&clients, FriendFilter::Desktop) && !on(&clients, FriendFilter::Web));
        assert!(status_rank("online") < status_rank("idle") && status_rank("dnd") < status_rank("offline"));
    }

    #[test]
    fn labels_are_kept_as_plain_names() {
        let labels: Vec<FriendLabel> = serde_json::from_str(r#"[{"name": "Family", "friends": ["12", "13"]}, {}]"#).unwrap();
        assert_eq!(labels[0], FriendLabel { name: "Family".into(), friends: vec![Id(12), Id(13)] });
        let order: FriendOrder = serde_json::from_str("\"recent\"").unwrap();
        assert_eq!(order, FriendOrder::Recent);
    }
}
