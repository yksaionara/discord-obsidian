//! The one-time notice that offers the RustCord badge.
//!
//! "Show that I use RustCord" (Settings → Data & Privacy) is off until you
//! switch it on, because it contacts RustCord's own server. Tucked at the end
//! of that page, most people never found it, and with it off they see nobody's
//! badge either. So, once, a notice asks; either answer puts it away for good.

use crate::app::{RustCord, Screen};
use eframe::egui::{self, Color32};

impl RustCord {
    /// Whether the notice is up: logged in, the badge off and never offered,
    /// in a build that has the registry.
    pub fn badge_notice_shown(&self) -> bool {
        self.screen == Screen::Main
            && self.store.me.is_some()
            && !self.prefs.share_rustcord
            && !self.do_not_track()
            && !self.prefs.badge_offered
            && (self.demo || crate::registry::url().is_some())
    }

    /// The notice, in Discord's brand colour (its notices that offer something).
    pub fn badge_notice_ui(&mut self, ctx: &egui::Context) {
        if !self.badge_notice_shown() {
            return;
        }
        let t = self.theme.clone();
        let answer = super::voice_notice::nagbar(
            ctx,
            &t,
            "badge_notice",
            (t.accent, Color32::WHITE),
            Color32::from_white_alpha(30),
            crate::i18n::tr("Get the Discord Obsidian badge: show other Discord Obsidian users that you use Discord Obsidian, and see theirs."),
            Some(crate::i18n::tr("Turn On")),
        );
        if !answer.action && !answer.dismiss {
            return;
        }
        self.prefs.badge_offered = true;
        if answer.action {
            self.prefs.share_rustcord = true;
            self.start_registry(true);
            self.toast_success(crate::i18n::tr("Discord Obsidian badge on. Settings → Data & Privacy turns it off."));
        }
        self.save_prefs();
    }
}
