//! Switching accounts, like Discord's: the account menu's "Switch Accounts"
//! flyout (each saved account, then "Manage Accounts"), the "Manage Accounts"
//! window (switch, log out, add an account), and "Choose an account" on the
//! login screen.

use super::guild_pages::{close_button, modal_frame};
use super::paint_avatar;
use crate::accounts::Account;
use crate::app::RustCord;
use crate::style::{bold_font, icon, overlay, Theme};
use discord::model::Id;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Frame, Margin, Order, Pos2, Rect, Sense, Stroke, Ui};

/// --text-feedback-positive ("Active account").
const POSITIVE_TEXT: Color32 = Color32::from_rgb(94, 180, 121);
/// Width of the "Manage Accounts" window and of the flyout.
const WINDOW_W: f32 = 480.0;
/// Heights of an account's row and of "Add an account".
const ROW: f32 = 64.0;
const BUTTON: f32 = 40.0;
/// Room around what "Choose an account" holds.
const CHOOSE_PAD: f32 = 32.0;
pub const FLYOUT_W: f32 = 220.0;

/// The "Manage Accounts" window, or "Choose an account".
#[derive(Default)]
pub struct ManageAccounts {
    /// An account's "…" menu, open under its button.
    menu: Option<(Id, Pos2)>,
}

/// Text in the middle of its line, wrapped at `width`.
fn centred(text: &str, font: FontId, color: Color32, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple(text.into(), font, color, width);
    job.halign = egui::Align::Center;
    job
}

/// What was picked in the flyout.
pub enum FlyoutPick {
    Switch(Id),
    Manage,
}

/// Discord's "active" check: a white tick in a brand circle, 18 px.
fn paint_active_check(painter: &egui::Painter, t: &Theme, center: Pos2) {
    painter.circle_filled(center, 8.25, t.accent);
    // The middle of the 24 px icon's tick (2 px thick), scaled to 18 px.
    let points = [vec2(-5.0, 1.0), vec2(-2.35, 3.65), vec2(5.0, -3.0)].map(|v| center + v * 0.75);
    painter.add(egui::Shape::line(points.to_vec(), Stroke::new(1.5_f32, Color32::WHITE)));
}

/// The accounts to list: the saved ones, or (the demo, which saves none) the
/// running one alone.
pub fn listed_accounts(app: &RustCord) -> Vec<Account> {
    if !app.accounts.list.is_empty() {
        return app.accounts.list.clone();
    }
    app.store.me.as_ref().map(|me| Account { id: me.id, username: me.username.clone(), global_name: me.global_name.clone(), avatar: me.avatar.clone() }).into_iter().collect()
}

/// The flyout's rows (inside its 8 px padding): each account (24 px avatar,
/// username, the check on the active one), a separator, "Manage Accounts".
pub fn flyout_rows(ui: &mut Ui, t: &Theme, accounts: &[Account], active: Option<Id>) -> Option<FlyoutPick> {
    let mut pick = None;
    let width = FLYOUT_W - 2.0 - 16.0;
    for a in accounts {
        let (r, resp) = ui.allocate_exact_size(vec2(width, 40.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 4.0, overlay(0.16));
        }
        let av = Rect::from_min_size(pos2(r.left() + 8.0, r.center().y - 12.0), vec2(24.0, 24.0));
        let user = a.user();
        paint_avatar(ui, av, Some(user.avatar_or_default(64)), user.display_name());
        // (A long name is cut with "…" before the edge, and the active
        // account's check.)
        let font = FontId::proportional(14.0);
        let room = r.right() - 8.0 - (av.right() + 8.0) - if active == Some(a.id) { 8.0 + 18.0 } else { 0.0 };
        let shown = super::elide_text_emoji(ui, &a.username, &font, room);
        let name = ui.painter().text(pos2(av.right() + 8.0, r.center().y), Align2::LEFT_CENTER, shown, font, t.header_primary);
        if active == Some(a.id) {
            paint_active_check(ui.painter(), t, pos2(name.right() + 8.0 + 9.0, r.center().y));
        } else if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            pick = Some(FlyoutPick::Switch(a.id));
        }
    }
    ui.add_space(8.0);
    let y = ui.cursor().top() + 0.5;
    ui.painter().hline(egui::Rangef::new(ui.cursor().left(), ui.cursor().left() + width), y, Stroke::new(1.0_f32, t.border_subtle));
    ui.add_space(9.0);
    let (r, resp) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 4.0, overlay(0.16));
    }
    ui.painter().text(pos2(r.left() + 8.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Manage Accounts"), crate::style::medium(14.0), t.header_primary);
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        pick = Some(FlyoutPick::Manage);
    }
    pick
}

enum Action {
    Switch(Id),
    OpenMenu(Id, Pos2),
    LogOut(Id),
    Add,
    Close,
}

/// The accounts in one rounded list: 64 px each, a 40 px avatar, the name
/// ("Active account" under the running one's), and the ⋯ button.
fn account_list(ui: &mut Ui, t: &Theme, accounts: &[Account], active: Option<Id>, menu: Option<(Id, Pos2)>, width: f32) -> Option<Action> {
    let mut action = None;
    Frame::none().fill(overlay(0.12)).rounding(8.0).show(ui, |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 0.0;
        for (i, a) in accounts.iter().enumerate() {
            if i > 0 {
                let x = ui.max_rect().x_range();
                ui.painter().hline(egui::Rangef::new(x.min + 16.0, x.max - 16.0), ui.cursor().top(), Stroke::new(1.0_f32, t.border_subtle));
            }
            let (r, resp) = ui.allocate_exact_size(vec2(width, ROW), Sense::click());
            let is_active = active == Some(a.id);
            let more = Rect::from_center_size(pos2(r.right() - 36.0, r.center().y), vec2(40.0, 40.0));
            let more_resp = ui.interact(more, egui::Id::new(("manage_accounts_more", a.id)), Sense::click());
            if !is_active && resp.hovered() && !more_resp.hovered() {
                ui.painter().rect_filled(r, 8.0, overlay(0.06));
            }
            let av = Rect::from_min_size(pos2(r.left() + 16.0, r.center().y - 20.0), vec2(40.0, 40.0));
            let user = a.user();
            paint_avatar(ui, av, Some(user.avatar_or_default(80)), user.display_name());
            let x = av.right() + 8.0;
            // (Cut with "…" before the ⋯ button.)
            let name = super::elide_text_emoji(ui, &a.username, &bold_font(16.0), more.left() - 8.0 - x);
            if is_active {
                ui.painter().text(pos2(x, r.center().y - 9.0), Align2::LEFT_CENTER, name, bold_font(16.0), t.header_primary);
                ui.painter().text(pos2(x, r.center().y + 10.0), Align2::LEFT_CENTER, crate::i18n::tr("Active account"), bold_font(14.0), POSITIVE_TEXT);
            } else {
                ui.painter().text(pos2(x, r.center().y), Align2::LEFT_CENTER, name, bold_font(16.0), t.header_primary);
            }
            if more_resp.hovered() || menu.is_some_and(|(id, _)| id == a.id) {
                ui.painter().rect_filled(more, 8.0, overlay(0.12));
            }
            let tint = if more_resp.hovered() { t.interactive_hover } else { t.interactive_normal };
            super::paint_icon(ui.painter(), Rect::from_center_size(more.center(), vec2(20.0, 20.0)), icon::MORE, tint);
            if more_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                action = Some(Action::OpenMenu(a.id, more.left_bottom() + vec2(20.0, 4.0)));
            } else if !is_active && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                action = Some(Action::Switch(a.id));
            }
        }
    });
    action
}

/// "Add an account".
fn add_button(ui: &mut Ui, t: &Theme, width: f32) -> Option<Action> {
    let (r, resp) = ui.allocate_exact_size(vec2(width, BUTTON), Sense::click());
    ui.painter().rect_filled(r, 8.0, overlay(if resp.hovered() { 0.2 } else { 0.12 }));
    ui.painter().rect_stroke(r.shrink(0.5), 8.0, Stroke::new(1.0_f32, overlay(0.04)));
    ui.painter().text(r.center(), Align2::CENTER_CENTER, crate::i18n::tr("Add an account"), crate::style::medium(16.0), t.header_primary);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked().then_some(Action::Add)
}

/// An account's open menu: "Log out". Second: a click went past it.
fn log_out_menu(ctx: &egui::Context, t: &Theme, menu: Option<(Id, Pos2)>) -> (Option<Action>, bool) {
    let Some((id, at)) = menu else { return (None, false) };
    let area = egui::Area::new(egui::Id::new("manage_accounts_menu")).order(Order::Tooltip).pivot(Align2::RIGHT_TOP).fixed_pos(at).constrain(true).show(ctx, |ui| {
        Frame::none()
            .fill(t.bg_floating)
            .rounding(8.0)
            .stroke(Stroke::new(1.0_f32, t.border_subtle))
            .inner_margin(8.0)
            .show(ui, |ui| {
                let (r, resp) = ui.allocate_exact_size(vec2(126.0, 34.0), Sense::click());
                let hovered = resp.hovered();
                if hovered {
                    ui.painter().rect_filled(r, 4.0, t.danger);
                }
                ui.painter().text(pos2(r.left() + 8.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Log out"), crate::style::medium(14.0), if hovered { Color32::WHITE } else { t.danger });
                resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
            })
            .inner
    });
    let rect = area.response.rect;
    let past = ctx.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p)));
    (area.inner.then_some(Action::LogOut(id)), past)
}

impl RustCord {
    /// "Choose an account" in `area` of the login screen: the saved accounts,
    /// and "Add an account" for Discord's login page. Nothing connects until
    /// one is picked.
    pub(super) fn choose_account_ui(&mut self, ui: &mut Ui, area: Rect) {
        let Some(state) = &self.login.choose else { return };
        let menu = state.menu;
        let t = self.theme.clone();
        let accounts = self.accounts.list.clone();
        let width = WINDOW_W.min(area.width() - 32.0);
        let inner = width - 2.0 * CHOOSE_PAD;
        let line = |text: &'static str, font: FontId, color| ui.fonts(|f| f.layout_job(centred(crate::i18n::tr(text), font, color, inner)));
        let title = line("Choose an account", bold_font(24.0), t.header_primary);
        let about = line("Select an account to log in with or add a new one.", FontId::proportional(16.0), t.header_secondary);
        let height = 2.0 * CHOOSE_PAD + title.size().y + 8.0 + about.size().y + 20.0 + accounts.len() as f32 * ROW + 16.0 + BUTTON;
        let mut action = None;
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(area), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(((area.height() - height) / 2.0).max(16.0));
                let left = area.center().x - width / 2.0;
                let card = Rect::from_min_size(pos2(left, ui.cursor().top()), vec2(width, height));
                ui.painter().rect_filled(card, 12.0, t.surface_high);
                ui.painter().rect_stroke(card.shrink(0.5), 12.0, Stroke::new(1.0_f32, t.border_subtle));
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(card.shrink(CHOOSE_PAD)), |ui| {
                    for (text, gap) in [(title, 8.0), (about, 20.0)] {
                        let (r, _) = ui.allocate_exact_size(vec2(inner, text.size().y), Sense::hover());
                        ui.painter().galley(pos2(r.center().x, r.top()), text, t.header_primary);
                        ui.add_space(gap);
                    }
                    action = account_list(ui, &t, &accounts, None, menu, inner);
                    ui.add_space(16.0);
                    action = add_button(ui, &t, inner).or(action.take());
                    ui.add_space(CHOOSE_PAD + 16.0);
                });
            });
        });
        let (log_out, past) = log_out_menu(ui.ctx(), &t, menu);
        match log_out.or(action) {
            Some(Action::Switch(id)) => self.switch_account(id),
            Some(Action::OpenMenu(id, at)) => {
                if let Some(s) = self.login.choose.as_mut() {
                    s.menu = if menu.is_some_and(|(m, _)| m == id) { None } else { Some((id, at)) };
                }
            }
            Some(Action::LogOut(id)) => {
                self.logout_other(id);
                self.choose_account();
            }
            Some(Action::Add) => self.open_add_account(),
            Some(Action::Close) => {}
            None if past || ui.input(|i| i.key_pressed(egui::Key::Escape)) => {
                if let Some(s) = self.login.choose.as_mut() {
                    s.menu = None;
                }
            }
            None => {}
        }
    }

    pub fn open_manage_accounts(&mut self) {
        self.account_menu = None;
        self.manage_accounts = Some(ManageAccounts::default());
    }

    pub fn manage_accounts_ui(&mut self, ctx: &egui::Context) {
        let Some(state) = &self.manage_accounts else { return };
        let menu = state.menu;
        let t = self.theme.clone();
        let accounts = listed_accounts(self);
        let active = self.account.or(self.store.me_id());
        let mut action = None;

        let dim_clicked = modal_frame(ctx, &t, "manage_accounts", WINDOW_W, |ui| {
            // Header: 16 / 24 / 8, title 20/24 semibold, subtitle 16/20.
            let top = ui.cursor().top();
            Frame::none().inner_margin(Margin { left: 24.0, right: 24.0, top: 16.0, bottom: 8.0 }).show(ui, |ui| {
                ui.set_width(WINDOW_W - 48.0);
                let (r, _) = ui.allocate_exact_size(vec2(WINDOW_W - 48.0, 52.0), Sense::hover());
                ui.painter().text(pos2(r.left(), r.top() + 12.0), Align2::LEFT_CENTER, crate::i18n::tr("Manage Accounts"), bold_font(20.0), t.header_primary);
                ui.painter().text(pos2(r.left(), r.top() + 42.0), Align2::LEFT_CENTER, crate::i18n::tr("Switch accounts, sign in, sign out, go wild."), FontId::proportional(16.0), t.header_secondary);
            });
            let right = ui.max_rect().right();
            if close_button(ui, &t, pos2(right - 28.0, top + 29.0), "manage_accounts") {
                action = Some(Action::Close);
            }

            // The accounts, in one rounded list.
            ui.add_space(16.0);
            Frame::none().inner_margin(Margin { left: 24.0, right: 24.0, top: 0.0, bottom: 0.0 }).show(ui, |ui| {
                action = account_list(ui, &t, &accounts, active, menu, WINDOW_W - 48.0).or(action.take());
            });

            // "Add an account": a secondary button the width of the list.
            ui.add_space(8.0);
            Frame::none().inner_margin(Margin { left: 24.0, right: 24.0, top: 16.0, bottom: 16.0 }).show(ui, |ui| {
                action = add_button(ui, &t, WINDOW_W - 48.0).or(action.take());
            });
        });

        let (log_out, clicked_off_menu) = log_out_menu(ctx, &t, menu);
        action = log_out.or(action);

        match action {
            Some(Action::Close) => self.manage_accounts = None,
            Some(Action::Switch(id)) => {
                self.manage_accounts = None;
                self.switch_account(id);
            }
            Some(Action::OpenMenu(id, at)) => {
                if let Some(s) = self.manage_accounts.as_mut() {
                    s.menu = if menu.is_some_and(|(m, _)| m == id) { None } else { Some((id, at)) };
                }
            }
            Some(Action::LogOut(id)) => {
                if active == Some(id) {
                    self.manage_accounts = None;
                    self.logout();
                } else {
                    self.logout_other(id);
                    if let Some(s) = self.manage_accounts.as_mut() {
                        s.menu = None;
                    }
                }
            }
            Some(Action::Add) => self.open_add_account(),
            None if ctx.input(|i| i.key_pressed(egui::Key::Escape)) => match self.manage_accounts.as_mut() {
                Some(s) if s.menu.is_some() => s.menu = None,
                _ => self.manage_accounts = None,
            },
            None if clicked_off_menu => {
                if let Some(s) = self.manage_accounts.as_mut() {
                    s.menu = None;
                }
            }
            None if dim_clicked => self.manage_accounts = None,
            None => {}
        }
    }
}
