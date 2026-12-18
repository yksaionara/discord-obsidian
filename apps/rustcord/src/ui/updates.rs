//! The update that is ready (see `crate::updater`): Discord's green download
//! button in the title bar ("Update Ready!") restarts into it, after Discord's
//! "Briefly leave voice?" when you're in a call.

use crate::app::RustCord;
use super::button::{Alert, Button};
use crate::style::{bold_font as strong, icon, icon_font, medium, overlay, rgba};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Rect, Sense, Stroke};

/// Discord's `GREEN_360`, the button's colour (Discord web, 2026-12-03).
pub const GREEN: Color32 = Color32::from_rgb(0x3d, 0x9e, 0x60);

/// Discord's strings (its desktop app's, in its web client), with RustCord
/// for Discord.
pub const READY: &str = "Update Ready!";
pub const DOWNLOADING: &str = "Downloading Update";
const LEAVE_TITLE: &str = "Briefly leave voice?";
const LEAVE_BODY: &str = "Updating Discord Obsidian while in a voice channel will cause you to leave briefly. You\u{2019}re probably going to update anyway but, you know, just warning you.";
const LEAVE_CONFIRM: &str = "Update anyway!";

impl RustCord {
    /// The title bar button or Settings' "Restart": restart into the update,
    /// asking first during a call.
    pub fn install_update(&mut self, ctx: &egui::Context) {
        if self.voice.is_some() || self.go_live.is_some() || !self.watching.is_empty() {
            self.update_confirm = true;
        } else {
            self.run_update(ctx);
        }
    }

    /// Close for the installer, which starts the new version once it's in.
    pub fn run_update(&mut self, ctx: &egui::Context) {
        if self.updater.as_ref().is_some_and(|u| u.install()) {
            self.quit(ctx);
        } else {
            log::warn!("updater: no update to install; restarting as it is");
            self.restart(ctx);
        }
    }

    /// The layer the update's card and question go on: above Settings while it's open (it
    /// raises itself over everything else in the foreground, and you restart from its About
    /// page too).
    fn over_settings(&self) -> egui::Order {
        if self.settings_open { egui::Order::Tooltip } else { egui::Order::Foreground }
    }

    /// The card that says an update is ready, beside the top of the server list, over
    /// whatever you're doing (a call or a stream included), until you restart into it or
    /// pick Later; the rail's green button stays either way.
    pub fn update_ready_ui(&mut self, ctx: &egui::Context) {
        let Some(crate::updater::Status::Ready(version)) = self.updater.as_ref().map(|u| u.status()) else { return };
        let later_id = egui::Id::new("update_ready_later");
        if ctx.data(|d| d.get_temp::<String>(later_id)).as_deref() == Some(version.as_str()) || self.update_confirm {
            return;
        }
        let t = self.theme.clone();
        const W: f32 = 300.0;
        let at = pos2(80.0, ctx.screen_rect().top() + 40.0);
        let (mut later, mut restart) = (false, false);
        egui::Area::new(egui::Id::new("update_ready")).order(self.over_settings()).fixed_pos(at).show(ctx, |ui| {
            let body = crate::i18n::trf("Discord Obsidian {version} is downloaded. Restart to update.", &[("version", &version)]);
            let mut job = egui::text::LayoutJob::single_section(body, egui::TextFormat { font_id: FontId::proportional(14.0), color: t.header_secondary, line_height: Some(18.0), ..Default::default() });
            job.wrap.max_width = W - 32.0 - 36.0;
            let body = ui.fonts(|f| f.layout_job(job));
            let h = 16.0 + 20.0 + 4.0 + body.size().y + 14.0 + 32.0 + 16.0;
            let (r, _) = ui.allocate_exact_size(vec2(W, h), Sense::hover());
            let p = ui.painter();
            p.add(egui::Shape::rect_filled(r.translate(vec2(0.0, 4.0)).expand(2.0), 10.0, Color32::from_black_alpha(60)));
            p.rect(r, 10.0, t.bg_floating, Stroke::new(1.0_f32, rgba(151, 151, 159, 30)));
            let badge = Rect::from_min_size(pos2(r.left() + 16.0, r.top() + 16.0), vec2(28.0, 28.0));
            p.circle_filled(badge.center(), 14.0, GREEN);
            p.text(badge.center(), Align2::CENTER_CENTER, icon::DOWNLOAD, icon_font(14.0), Color32::WHITE);
            let x0 = badge.right() + 10.0;
            p.text(pos2(x0, r.top() + 26.0), Align2::LEFT_CENTER, crate::i18n::tr(READY), strong(16.0), t.header_primary);
            p.galley(pos2(x0, r.top() + 40.0), body, t.header_secondary);
            let bw = 96.0;
            let yes = Rect::from_min_size(pos2(r.right() - 16.0 - bw, r.bottom() - 16.0 - 32.0), vec2(bw, 32.0));
            let no = yes.translate(vec2(-bw - 8.0, 0.0));
            let nr = ui.interact(no, egui::Id::new("update_ready_no"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().rect_filled(no, 8.0, overlay(if nr.hovered() { 0.2 } else { 0.12 }));
            ui.painter().text(no.center(), Align2::CENTER_CENTER, crate::i18n::tr("Later"), medium(14.0), t.header_primary);
            let yr = ui.interact(yes, egui::Id::new("update_ready_yes"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().rect_filled(yes, 8.0, if yr.hovered() { GREEN.gamma_multiply(1.15) } else { GREEN });
            ui.painter().text(yes.center(), Align2::CENTER_CENTER, crate::i18n::tr("Restart"), medium(14.0), Color32::WHITE);
            later = nr.clicked();
            restart = yr.clicked();
        });
        if later {
            ctx.data_mut(|d| d.insert_temp(later_id, version));
        } else if restart {
            self.install_update(ctx);
        }
    }

    /// "Briefly leave voice?", laid out as Discord's other confirmations
    /// (see `stranger_confirm_ui`), with its red confirm button. Enter
    /// updates; Esc, ✕ or a click on the dimmed window cancels.
    pub fn update_confirm_ui(&mut self, ctx: &egui::Context) {
        if !self.update_confirm {
            return;
        }
        let t = self.theme.clone();
        let answer = Alert::new("update_confirm", crate::i18n::tr(LEAVE_TITLE), Button::critical(LEAVE_CONFIRM)).subtitle(crate::i18n::tr(LEAVE_BODY)).enter_confirms().order(self.over_settings()).show(ctx, &t, |_| {});
        let confirm = answer.confirm;
        if confirm || answer.cancel {
            self.update_confirm = false;
        }
        if confirm && crate::diagnostics::dev_var("RUSTCORD_DEV_VIEW").as_deref() == Ok("update-confirm") {
            self.toast(crate::i18n::tr("Update anyway (test): nothing restarted."), false);
        } else if confirm {
            log::info!("updater: leaving the call to restart into the new version");
            self.leave_voice();
            self.run_update(ctx);
        }
    }
}
