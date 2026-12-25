//! Port of Vencord's BetterSessions: exact last-used times, custom names and
//! NEW badges for logged-in devices, plus optional background checks that
//! notify about sessions not seen before. The client draws the devices list
//! and talks to Discord; the saved-name store and its rules live here so
//! they can be tested on their own.

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub const ID: &str = "BetterSessions";
/// Vencord's default checkInterval, in minutes.
pub const DEFAULT_CHECK_MINUTES: f64 = 20.0;
pub const MIN_CHECK_MINUTES: f64 = 1.0;
/// A day: Vencord leaves the number open, the slider needs a top end.
pub const MAX_CHECK_MINUTES: f64 = 1440.0;

pub struct BetterSessions;

impl Plugin for BetterSessions {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Enhances the sessions (devices) menu: exact last-used times, custom names for each device and notifications for new sessions.",
            authors: &["RustCord", "MattiaPARRINELLO"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Utility,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool(
                "backgroundCheck",
                "Background check",
                "Check for new sessions in the background and show a notification when one appears.",
                false,
            ),
            SettingDef::number(
                "checkInterval",
                "Check every (minutes)",
                "How often to check for new sessions in the background, in minutes.",
                DEFAULT_CHECK_MINUTES,
                MIN_CHECK_MINUTES,
                MAX_CHECK_MINUTES,
            ),
        ]
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientInfo {
    pub os: String,
    pub platform: String,
    pub location: String,
}

/// The fields of a `/auth/sessions` entry BetterSessions uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub id_hash: String,
    pub client_info: ClientInfo,
}

impl Session {
    pub fn from_json(v: &Value) -> Option<Self> {
        let id_hash = v["id_hash"].as_str()?.trim();
        if id_hash.is_empty() {
            return None;
        }
        let info = &v["client_info"];
        let text = |key: &str| info[key].as_str().unwrap_or("").to_string();
        Some(Self {
            id_hash: id_hash.to_string(),
            client_info: ClientInfo {
                os: text("os"),
                platform: text("platform"),
                location: text("location"),
            },
        })
    }
}

/// Vencord's getDefaultName: OS and platform, with no stray separator when
/// Discord leaves the platform empty.
pub fn default_name(info: &ClientInfo) -> String {
    if info.platform.is_empty() {
        info.os.clone()
    } else {
        format!("{} · {}", info.os, info.platform)
    }
}

pub fn notification_text(session: &Session) -> String {
    let info = &session.client_info;
    format!(
        "New session: {} · {} · {}",
        info.os, info.platform, info.location
    )
}

pub fn background_check(settings: &PluginSettings) -> bool {
    settings.bool("backgroundCheck")
}

pub fn check_interval(settings: &PluginSettings) -> Duration {
    let minutes = settings.number("checkInterval");
    let minutes = if minutes.is_finite() {
        minutes.clamp(MIN_CHECK_MINUTES, MAX_CHECK_MINUTES)
    } else {
        DEFAULT_CHECK_MINUTES
    };
    Duration::from_secs((minutes * 60.0).round() as u64)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedSession {
    pub name: String,
    pub is_new: bool,
}

/// Custom names and NEW flags by session `id_hash`, as Vencord's DataStore
/// holds them for one account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SavedSessions {
    entries: BTreeMap<String, SavedSession>,
}

impl SavedSessions {
    pub fn get(&self, hash: &str) -> Option<&SavedSession> {
        self.entries.get(hash)
    }

    pub fn entries(&self) -> &BTreeMap<String, SavedSession> {
        &self.entries
    }

    /// Vencord shows NEW for a saved session flagged new and for one not
    /// saved yet.
    pub fn is_new(&self, hash: &str) -> bool {
        self.entries.get(hash).is_none_or(|saved| saved.is_new)
    }

    /// Vencord's renderName: a custom name with a trailing `*`, or OS and
    /// platform.
    pub fn display_name(&self, session: &Session) -> String {
        match self.entries.get(&session.id_hash) {
            Some(saved) if !saved.name.is_empty() => format!("{}*", saved.name),
            _ => default_name(&session.client_info),
        }
    }

    /// Vencord's checkNewSessions: save every session not seen before as
    /// NEW and return it so the client can notify about it.
    pub fn note_new_sessions(&mut self, sessions: &[Session]) -> Vec<Session> {
        let mut fresh = Vec::new();
        for session in sessions {
            if session.id_hash.is_empty() || self.entries.contains_key(&session.id_hash) {
                continue;
            }
            self.entries.insert(
                session.id_hash.clone(),
                SavedSession {
                    name: String::new(),
                    is_new: true,
                },
            );
            fresh.push(session.clone());
        }
        fresh
    }

    /// Vencord's USER_SETTINGS_ACCOUNT_RESET_AND_CLOSE_FORM handler: keep
    /// saved names for sessions still there, add unknown sessions as not new,
    /// forget removed ones when the list is known, and dismiss every NEW
    /// badge.
    pub fn sync_view(&mut self, sessions: &[Session]) -> bool {
        let before = self.entries.clone();
        for session in sessions {
            if session.id_hash.is_empty() {
                continue;
            }
            self.entries
                .entry(session.id_hash.clone())
                .or_insert_with(|| SavedSession {
                    name: String::new(),
                    is_new: false,
                });
        }
        if !sessions.is_empty() {
            let seen: BTreeSet<&str> = sessions.iter().map(|s| s.id_hash.as_str()).collect();
            self.entries.retain(|hash, _| seen.contains(hash.as_str()));
        }
        for saved in self.entries.values_mut() {
            saved.is_new = false;
        }
        self.entries != before
    }

    /// Save a custom name (empty resets to the default name) and dismiss its
    /// NEW badge, as Vencord's RenameModal does.
    pub fn rename(&mut self, hash: &str, name: &str) -> bool {
        if hash.is_empty() {
            return false;
        }
        let next = SavedSession {
            name: name.to_string(),
            is_new: false,
        };
        if self.entries.get(hash) == Some(&next) {
            return false;
        }
        self.entries.insert(hash.to_string(), next);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PluginSettings, SettingValue};
    use serde_json::json;

    fn session(hash: &str, os: &str, platform: &str, location: &str) -> Session {
        Session {
            id_hash: hash.into(),
            client_info: ClientInfo {
                os: os.into(),
                platform: platform.into(),
                location: location.into(),
            },
        }
    }

    #[test]
    fn settings_default_like_vencord() {
        let mut s = PluginSettings::new(BetterSessions.settings(), Default::default());
        assert!(!background_check(&s));
        assert_eq!(check_interval(&s), Duration::from_secs(20 * 60));
        let names: Vec<&str> = BetterSessions.settings().iter().map(|d| d.key).collect();
        assert_eq!(names, ["backgroundCheck", "checkInterval"]);

        s.set("backgroundCheck", SettingValue::Bool(true));
        assert!(background_check(&s));
        s.set("checkInterval", SettingValue::Number(0.0));
        assert_eq!(check_interval(&s), Duration::from_secs(60));
        s.set("checkInterval", SettingValue::Number(9999.0));
        assert_eq!(check_interval(&s), Duration::from_secs(1440 * 60));
        s.set("checkInterval", SettingValue::Number(f64::NAN));
        assert_eq!(check_interval(&s), Duration::from_secs(20 * 60));
    }

    #[test]
    fn a_session_reads_from_discord_json() {
        let v = json!({
            "id_hash": "abc",
            "approx_last_used_time": "2026-12-24T10:00:00+00:00",
            "client_info": { "os": "Linux", "platform": "Chrome", "location": "Paris" }
        });
        let s = Session::from_json(&v).unwrap();
        assert_eq!(s.id_hash, "abc");
        assert_eq!(
            s.client_info,
            ClientInfo {
                os: "Linux".into(),
                platform: "Chrome".into(),
                location: "Paris".into()
            }
        );
        assert_eq!(notification_text(&s), "New session: Linux · Chrome · Paris");
        assert!(Session::from_json(&json!({ "client_info": {} })).is_none());
        assert!(Session::from_json(&json!({ "id_hash": "  " })).is_none());
        let bare = Session::from_json(&json!({ "id_hash": "x" })).unwrap();
        assert_eq!(default_name(&bare.client_info), "");
    }

    #[test]
    fn new_sessions_are_saved_once_and_shown_new_until_viewed() {
        let a = session("a", "Linux", "Chrome", "Paris");
        let b = session("b", "Windows", "Discord Client", "Lyon");
        let mut saved = SavedSessions::default();
        assert!(saved.is_new("a"), "an unsaved session shows NEW");
        assert_eq!(saved.display_name(&a), "Linux · Chrome");

        assert_eq!(
            saved.note_new_sessions(&[a.clone(), b.clone()]),
            vec![a.clone(), b.clone()]
        );
        assert!(saved.is_new("a"));
        assert!(
            saved.note_new_sessions(&[a.clone(), b.clone()]).is_empty(),
            "already known"
        );

        saved.rename("a", "My desktop");
        assert!(!saved.is_new("a"));
        assert_eq!(saved.display_name(&a), "My desktop*");
        saved.rename("a", "");
        assert_eq!(saved.display_name(&a), "Linux · Chrome");

        assert!(
            saved.sync_view(&[a.clone(), b.clone()]),
            "NEW badges cleared"
        );
        assert!(!saved.is_new("a"));
        assert!(
            !saved.sync_view(&[a.clone(), b.clone()]),
            "nothing changes the second time"
        );
        assert_eq!(saved.display_name(&a), "Linux · Chrome");
    }

    #[test]
    fn leaving_the_view_forgets_removed_sessions_only_with_a_list() {
        let a = session("a", "Linux", "Chrome", "Paris");
        let b = session("b", "Windows", "Discord Client", "Lyon");
        let mut saved = SavedSessions::default();
        saved.note_new_sessions(&[a.clone(), b.clone()]);
        // An empty list (sessions never fetched) only clears NEW badges.
        assert!(saved.sync_view(&[]));
        assert!(saved.get("a").is_some());
        assert!(saved.get("b").is_some());
        // A real list drops the session that logged out.
        saved.rename("b", "Work PC");
        assert!(saved.sync_view(std::slice::from_ref(&a)));
        assert!(saved.get("b").is_none());
        assert_eq!(saved.display_name(&a), "Linux · Chrome");
    }

    #[test]
    fn saved_sessions_round_trip_as_json() {
        let mut saved = SavedSessions::default();
        saved.note_new_sessions(&[session("abc", "Linux", "Chrome", "Paris")]);
        let text = serde_json::to_string(&saved).unwrap();
        assert_eq!(text, r#"{"abc":{"name":"","isNew":true}}"#);
        assert_eq!(serde_json::from_str::<SavedSessions>(&text).unwrap(), saved);
        let partial: SavedSessions = serde_json::from_str(r#"{"x":{"isNew":true}}"#).unwrap();
        assert_eq!(
            partial.get("x"),
            Some(&SavedSession {
                name: String::new(),
                is_new: true
            })
        );
    }
}
