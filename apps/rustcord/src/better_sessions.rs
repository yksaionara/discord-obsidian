//! Client side of Rencord's BetterSessions: the saved-names file, the
//! optional background `/auth/sessions` check, and the device cards' state.
//! The pure rules and saved data live in `rencord::plugins::better_sessions`.

use crate::app::{RustCord, Screen, SettingsTab};
use discord::model::Id;
use eframe::egui;
use rencord::plugins::better_sessions::{self as plugin, SavedSessions, Session};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Instant;

const CHECK_TAG: &str = "better-sessions:check";
const DEVICES_OPEN: &str = "settings_devices_open";

/// An account's own file: the devices of one say nothing about another's.
fn file(dir: Option<&Path>, account: Option<Id>) -> Option<PathBuf> {
    Some(dir?.join(format!("better-sessions-{}.json", account?)))
}

fn load(dir: Option<&Path>, account: Option<Id>) -> SavedSessions {
    file(dir, account)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save(dir: Option<&Path>, account: Option<Id>, saved: &SavedSessions) {
    let Some(file) = file(dir, account) else { return };
    let Ok(text) = serde_json::to_string_pretty(saved) else {
        return;
    };
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Written whole then renamed, as `last-call.json` is: a crash never
    // leaves half a file.
    let tmp = file.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

/// The exact last-used time Discord sent for a session, in RustCord's
/// language and clock.
pub(crate) fn format_timestamp(dev: &Value) -> Option<String> {
    let iso = dev["approx_last_used_time"].as_str()?;
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(at) => Some(crate::dates::format(
            &at.with_timezone(&chrono::Local),
            crate::dates::Format::DateTimeSeconds,
        )),
        Err(_) => Some(iso.to_string()),
    }
}

#[derive(Default)]
pub struct BetterSessions {
    saved: SavedSessions,
    /// Whose they are.
    loaded: Option<Id>,
    active_account: Option<Id>,
    next_check: Option<Instant>,
    /// The session whose custom name is being edited, and what's typed.
    pub editing: Option<String>,
    pub rename: String,
    /// Whether the Logged-in Devices list was shown last frame.
    devices_visible: bool,
}

impl BetterSessions {
    pub(crate) fn saved(&self) -> &SavedSessions {
        &self.saved
    }
}

impl RustCord {
    fn better_sessions_on(&self) -> bool {
        self.rencord.enabled(plugin::ID).is_some()
    }

    pub(crate) fn better_sessions_ensure_loaded(&mut self) {
        if self.better_sessions.loaded == self.account {
            return;
        }
        self.better_sessions.saved = load(self.config_dir.as_deref(), self.account);
        self.better_sessions.loaded = self.account;
    }

    fn better_sessions_save(&mut self) {
        save(self.config_dir.as_deref(), self.better_sessions.loaded, &self.better_sessions.saved);
    }

    /// Store a custom name for a session and dismiss its NEW badge.
    pub(crate) fn better_sessions_rename(&mut self, hash: &str, name: &str) {
        self.better_sessions_ensure_loaded();
        if self.better_sessions.saved.rename(hash, name) {
            self.better_sessions_save();
        }
        self.better_sessions.editing = None;
        self.better_sessions.rename.clear();
    }

    fn better_sessions_reset(&mut self) {
        self.better_sessions.active_account = None;
        self.better_sessions.next_check = None;
        self.better_sessions.editing = None;
        self.better_sessions.rename.clear();
        let _ = self.api_take(CHECK_TAG);
    }

    /// Sessions from the Account page's `/auth/sessions` answer, if it has
    /// arrived.
    fn better_sessions_fetched(&self) -> Vec<Session> {
        let Some(Ok(v)) = self.api_results.get("us:sessions") else {
            return Vec::new();
        };
        v["user_sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Session::from_json)
            .collect()
    }

    /// A background check came back: remember new sessions, say so with a
    /// desktop notification, and save.
    fn better_sessions_received(&mut self, v: &Value) {
        // (The device list, if it was opened before, shows the same.)
        if let Some(shown) = self.api_results.get_mut("us:sessions") {
            *shown = Ok(v.clone());
        }
        let sessions: Vec<Session> = v["user_sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Session::from_json)
            .collect();
        let fresh = self.better_sessions.saved.note_new_sessions(&sessions);
        if fresh.is_empty() {
            return;
        }
        self.better_sessions_save();
        for session in fresh {
            crate::tray::notify(crate::tray::Notification {
                title: plugin::ID.to_string(),
                text: plugin::notification_text(&session),
                avatar: None,
                target: None,
            });
        }
    }

    /// Each frame: run the background check on its interval while the plugin
    /// is on and an account is logged in. Nothing is polled otherwise.
    pub(crate) fn better_sessions_tick(&mut self, ctx: &egui::Context) {
        let Some(settings) = self.rencord.enabled(plugin::ID).map(|p| {
            (
                plugin::background_check(&p.settings),
                plugin::check_interval(&p.settings),
            )
        }) else {
            self.better_sessions_reset();
            return;
        };
        let (background, interval) = settings;
        let active = self.account.is_some()
            && self.store.me.is_some()
            && self.screen == Screen::Main
            && !self.demo;
        if !active {
            self.better_sessions_reset();
            return;
        }
        if self.better_sessions.active_account != self.account {
            self.better_sessions.active_account = self.account;
            self.better_sessions.next_check = None;
            self.better_sessions.editing = None;
            let _ = self.api_take(CHECK_TAG);
        }
        if !background {
            let _ = self.api_take(CHECK_TAG);
            self.better_sessions.next_check = None;
            return;
        }
        self.better_sessions_ensure_loaded();
        let now = Instant::now();
        if let Some(result) = self.api_take(CHECK_TAG) {
            match result {
                Ok(v) => self.better_sessions_received(&v),
                Err(e) => log::warn!("BetterSessions: couldn't check sessions: {e}"),
            }
            self.better_sessions.next_check = Some(now + interval);
        }
        let due = self.better_sessions.next_check.is_none_or(|at| at <= now);
        if due && !self.api_busy(CHECK_TAG) {
            // The answer sets the next check, so a slow request doesn't
            // bunch up further ones.
            self.better_sessions.next_check = None;
            self.api(CHECK_TAG, reqwest::Method::GET, "/auth/sessions", None);
        }
        if let Some(at) = self.better_sessions.next_check {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
    }

    /// Save custom names for the sessions still on the account, forget
    /// sessions that logged out and dismiss NEW badges.
    fn better_sessions_sync_view(&mut self) {
        if !self.better_sessions_on() {
            self.better_sessions.devices_visible = false;
            return;
        }
        self.better_sessions_ensure_loaded();
        let sessions = self.better_sessions_fetched();
        if self.better_sessions.saved.sync_view(&sessions) {
            self.better_sessions_save();
        }
    }

    /// Vencord clears NEW when the settings form closes: here that is when
    /// the Logged-in Devices list is left (collapsed, another settings page
    /// or Settings closed).
    pub(crate) fn better_sessions_view_tick(&mut self, ctx: &egui::Context) {
        let visible = self.settings_open
            && self.settings_tab == SettingsTab::Account
            && self.better_sessions_on()
            && ctx.data(|d| {
                d.get_temp::<bool>(egui::Id::new(DEVICES_OPEN))
                    .unwrap_or(false)
            });
        if self.better_sessions.devices_visible && !visible {
            self.better_sessions_sync_view();
        }
        self.better_sessions.devices_visible = visible;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timestamps_fall_back_to_what_discord_sent() {
        assert_eq!(
            format_timestamp(&json!({ "approx_last_used_time": "not a date" })),
            Some("not a date".into())
        );
        assert!(format_timestamp(&json!({})).is_none());
        assert!(
            format_timestamp(&json!({ "approx_last_used_time": "2026-12-24T10:00:00+00:00" }))
                .is_some()
        );
    }

    #[test]
    fn the_file_round_trips_through_a_temporary_folder() {
        let dir =
            std::env::temp_dir().join(format!("rustcord-better-sessions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut saved = SavedSessions::default();
        saved.rename("abc", "My desktop");
        save(Some(&dir), Some(Id(1)), &saved);
        assert_eq!(load(Some(&dir), Some(Id(1))), saved);
        assert_eq!(load(Some(&dir), Some(Id(2))), SavedSessions::default());
        assert_eq!(load(Some(&dir), None), SavedSessions::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
