//! Safe Mode: RustCord as it comes, for one start, when something you added
//! keeps it from working. Your plugins, theme, QuickCSS, own colours and
//! background and the see-through window stay off, and stay saved: they are
//! back the next time RustCord starts normally. Settings → System has a button
//! for it; `--safe-mode` or holding Shift while RustCord starts does the same.

use crate::i18n::tr;
use eframe::egui::{self, Color32};
use std::sync::OnceLock;

/// Starts RustCord in Safe Mode.
pub const FLAG: &str = "--safe-mode";

/// Whether this RustCord runs in Safe Mode, decided when it's first asked.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::deep_links::flag(FLAG) || (opened_by_hand() && shift_held());
        if on {
            log::info!("safe mode: plugins, themes and the see-through window are off this time");
        }
        on
    })
}

/// Opened by you: not at sign-in, for a link, or by a RustCord that restarts
/// (Shift may be held for something else then).
fn opened_by_hand() -> bool {
    !crate::autostart::started_minimized() && crate::deep_links::of_this_launch().is_none() && !crate::deep_links::flag(crate::app::REPLACE_RUNNING)
}

impl crate::app::RustCord {
    /// The bar that says so, with the way out of it. Whether it showed.
    pub fn safe_mode_notice_ui(&mut self, ctx: &egui::Context) -> bool {
        let closed = egui::Id::new("safe_mode_notice_closed");
        if !on() || ctx.data(|d| d.get_temp::<bool>(closed)).unwrap_or(false) {
            return false;
        }
        let t = self.theme.clone();
        let text = tr("Safe Mode: your plugins, themes and custom look are off until you restart Discord Obsidian.");
        let answer = crate::ui::voice_notice::nagbar(ctx, &t, "safe_mode_notice", (t.accent, Color32::WHITE), crate::style::rgba(255, 255, 255, 40), text, Some(tr("Restart")));
        if answer.action {
            self.restart(ctx);
        }
        if answer.dismiss {
            ctx.data_mut(|d| d.insert_temp(closed, true));
        }
        true
    }
}

#[cfg(windows)]
fn shift_held() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
    // SAFETY: a plain query; the top bit says the key is down now.
    unsafe { GetAsyncKeyState(i32::from(VK_SHIFT)) < 0 }
}

/// (Untried on a real Mac.)
#[cfg(target_os = "macos")]
fn shift_held() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventSourceFlagsState(state: i32) -> u64;
    }
    // (`kCGEventSourceStateCombinedSessionState` and `kCGEventFlagMaskShift`.)
    const SESSION: i32 = 0;
    const SHIFT: u64 = 0x0002_0000;
    // SAFETY: a plain query.
    unsafe { CGEventSourceFlagsState(SESSION) & SHIFT != 0 }
}

/// (No desktop tells a program that before it has a window.)
#[cfg(not(any(windows, target_os = "macos")))]
fn shift_held() -> bool {
    false
}
