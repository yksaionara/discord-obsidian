//! Settings → System → Backup: saving RustCord's settings to a file and
//! putting them back (see `crate::backup` for what goes into one).

use super::button::Button;
use super::guild_menu;
use super::settings::{button_row, ButtonKind};
use crate::app::RustCord;
use crate::backup;
use crate::i18n::{tr, trf};
use crate::style::Theme;
use eframe::egui::Ui;

impl RustCord {
    pub(super) fn backup_ui(&mut self, ui: &mut Ui, t: &Theme) {
        let desc = "Save Discord Obsidian's settings to a file: how it looks and behaves, keybinds, plugins, themes, and your own pictures, sounds and words. Your logins, API keys and logged messages aren't in it.";
        if button_row(ui, t, "Back Up Settings", desc, "Save File…", ButtonKind::Secondary) {
            self.save_backup();
        }
        let desc = "Replace Discord Obsidian's settings with the ones in such a file. Discord Obsidian restarts, and you stay logged in.";
        if button_row(ui, t, "Restore Settings", desc, "Choose File…", ButtonKind::Secondary) {
            if let Some(path) = crate::file_dialog::new().set_title(tr("Restore Settings")).add_filter("JSON", &["json"]).pick_file() {
                match backup::read(&path) {
                    Ok(backup) => self.restoring = Some(backup),
                    Err(e) => self.toast(e, true),
                }
            }
        }
        let Some(version) = self.restoring.as_ref().map(|b| b.version.clone()) else { return };
        let (mut restore, mut cancel) = (false, false);
        let about = trf("This backup was made with Discord Obsidian {version}. Your settings are replaced and Discord Obsidian restarts.", &[("version", &version)]);
        cancel |= guild_menu::dialog(ui.ctx(), t, "Restore these settings?", Some(&about), 400.0, |ui| {
            guild_menu::footer(ui, |ui| {
                restore = Button::primary("Restore").show(ui, t).clicked();
                cancel |= guild_menu::secondary(ui, t, "Cancel").clicked();
            });
        });
        if restore {
            let backup = self.restoring.take().unwrap_or_default();
            match self.config_dir.as_deref().map(|dir| backup::leave(dir, &backup)) {
                Some(Ok(())) => self.restart(ui.ctx()),
                Some(Err(e)) => self.toast(trf("Couldn't restore the settings: {error}", &[("error", &e)]), true),
                None => {}
            }
        } else if cancel {
            self.restoring = None;
        }
    }

    fn save_backup(&mut self) {
        self.save_prefs();
        self.rencord.save();
        let Some(bytes) = self.config_dir.as_deref().and_then(backup::make) else { return };
        let name = format!("Discord Obsidian settings {}.json", chrono::Local::now().format("%Y-%m-%d"));
        let Some(path) = crate::file_dialog::new().set_title(tr("Back Up Settings")).add_filter("JSON", &["json"]).set_file_name(name).save_file() else { return };
        match std::fs::write(&path, bytes) {
            Ok(()) => self.toast_success(tr("Settings saved to the file.")),
            Err(e) => self.toast(trf("Couldn't save the file: {error}", &[("error", &e)]), true),
        }
    }
}
