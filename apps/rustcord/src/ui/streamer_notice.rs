//! Discord's Streamer Mode notice (its STREAMER_MODE nagbar): "Streamer Mode
//! is enabled. Usernames have been truncated." in Twitch purple, with a
//! Disable button and a close cross.
//!
//! As in Discord, closing it lasts for this session only, and it comes back
//! the next time Streamer Mode is turned on.

use crate::app::RustCord;
use eframe::egui::{self, Color32};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Discord's `--platform-twitch` (the notice's `colorStreamerMode`).
const TWITCH: Color32 = Color32::from_rgb(0x91, 0x47, 0xff);
const MESSAGE: &str = "Streamer Mode is enabled. Usernames have been truncated.";

/// Closed this session (Discord forgets it once Streamer Mode is off).
static DISMISSED: AtomicBool = AtomicBool::new(false);

impl RustCord {
    /// The bar across the top of the channel list and chat, unless another
    /// notice is already up (Discord shows one notice at a time, and the
    /// voice, preview and view-as-role ones come first). Returns whether it
    /// showed.
    pub fn streamer_notice_ui(&mut self, ctx: &egui::Context, other_notice: bool) -> bool {
        if !self.prefs.streamer_mode {
            DISMISSED.store(false, Relaxed);
            return false;
        }
        if other_notice || DISMISSED.load(Relaxed) {
            return false;
        }
        let t = self.theme.clone();
        let answer = super::voice_notice::nagbar(ctx, &t, "streamer_notice", (TWITCH, Color32::WHITE), Color32::from_white_alpha(30), crate::i18n::tr(MESSAGE), crate::i18n::tr("Disable"));
        if answer.action {
            self.prefs.streamer_mode = false;
            self.save_prefs();
        } else if answer.dismiss {
            DISMISSED.store(true, Relaxed);
        }
        true
    }
}
