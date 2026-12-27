//! A profile contains only declared preferences, never plugin state, button
//! presses or private data such as DM groups. Files use a stricter allow-list:
//! arbitrary text (URLs, notes, credentials) stays on the machine.

use crate::{ConfigFile, Entry, Rencord, SettingDef, SettingKind, SettingValue};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type Profile = BTreeMap<String, Preferences>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    enabled: bool,
    settings: BTreeMap<String, SettingValue>,
}

/// Whether a setting of this name may hold a key or another secret.
fn secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["key", "token", "password", "secret", "credential", "cookie", "webhook", "auth"].iter().any(|s| name.contains(s))
}

/// `rencord.json` for a backup of RustCord's settings: without API keys and
/// other secrets, and without what plugins recorded.
pub fn for_backup(file: &[u8]) -> Option<Vec<u8>> {
    let mut config: ConfigFile = serde_json::from_slice(file).ok()?;
    for p in config.plugins.values_mut() {
        p.state = None;
        p.settings.retain(|k, _| !secret(k));
    }
    for p in config.profiles.values_mut().flat_map(|p| p.values_mut()) {
        p.settings.retain(|k, _| !secret(k));
    }
    serde_json::to_vec_pretty(&config).ok()
}

/// `rencord.json` from such a backup, with the secrets and the records of the
/// one it replaces, and the plugins the backup doesn't know as they are there.
pub fn restored(backup: &[u8], current: &[u8]) -> Option<Vec<u8>> {
    use std::collections::btree_map::Entry::{Occupied, Vacant};
    let mut config: ConfigFile = serde_json::from_slice(backup).ok()?;
    let current: ConfigFile = serde_json::from_slice(current).ok()?;
    for (id, now) in current.plugins {
        match config.plugins.entry(id) {
            Vacant(place) => {
                place.insert(now);
            }
            Occupied(mut p) => {
                let p = p.get_mut();
                p.state = now.state;
                p.settings.extend(now.settings.into_iter().filter(|(k, _)| secret(k)));
            }
        }
    }
    serde_json::to_vec_pretty(&config).ok()
}

fn allowed(d: &SettingDef, value: &SettingValue, file: bool) -> bool {
    if secret(d.key) || secret(d.label) { return false; }
    match (&d.kind, value) {
        (SettingKind::Bool { .. }, SettingValue::Bool(_)) => true,
        (SettingKind::Number { min, max, .. }, SettingValue::Number(n)) => n.is_finite() && n >= min && n <= max,
        (SettingKind::Select { options, .. }, SettingValue::Text(s)) => options.iter().any(|(v, _)| *v == s),
        (SettingKind::Text { .. }, SettingValue::Text(s)) => !file && s.len() <= 64 * 1024,
        _ => false,
    }
}

fn preferences(e: &Entry, source: Option<&Preferences>, file: bool) -> Preferences {
    let settings = e.settings.defs().iter().filter_map(|d| {
        let v = match source {
            Some(p) => p.settings.get(d.key)?.clone(),
            None => e.settings.get(d.key),
        };
        allowed(d, &v, file).then(|| (d.key.to_owned(), v))
    }).collect();
    Preferences { enabled: source.map_or(e.on(), |p| p.enabled), settings }
}

impl Rencord {
    pub fn snapshot(&self) -> Profile {
        self.entries.iter().map(|e| (e.meta.id.to_owned(), preferences(e, None, false))).collect()
    }

    fn validated(&self, profile: &Profile, file: bool) -> Profile {
        self.entries.iter().filter_map(|e| {
            let p = profile.get(e.meta.id)?;
            Some((e.meta.id.to_owned(), preferences(e, Some(p), file)))
        }).collect()
    }

    pub fn export_profile(&self, profile: &Profile) -> Option<Vec<u8>> {
        serde_json::to_vec_pretty(&self.validated(profile, true)).ok()
    }

    pub fn import_profile(&self, bytes: &[u8]) -> Option<Profile> {
        if bytes.len() > 512 * 1024 { return None; }
        let parsed = serde_json::from_slice(bytes).ok()?;
        let safe = self.validated(&parsed, true);
        (!safe.is_empty()).then_some(safe)
    }

    pub fn apply_profile(&mut self, profile: &Profile) {
        let paused = self.paused;
        for (id, p) in self.validated(profile, false) {
            let Some(e) = self.entries.iter_mut().find(|e| e.meta.id == id) else { continue };
            if e.enabled && !p.enabled {
                e.guarded(self.me, (), |plugin, cx| plugin.stop(cx));
                e.enabled = false;
            }
            let changed: Vec<_> = p.settings.into_iter().filter(|(k, v)| e.settings.get(k) != *v).collect();
            for (key, v) in &changed { e.settings.set(key, v.clone()); }
            for (key, v) in &changed {
                e.guarded(self.me, (), |plugin, cx| plugin.setting_changed(cx, key, v));
            }
            if paused {
                // (Safe Mode starts none: the profile's are on from the next start.)
                e.paused = p.enabled;
            } else if p.enabled && !e.enabled && e.crashed.is_none() {
                e.enabled = true;
                e.guarded(self.me, (), |plugin, cx| plugin.start(cx));
            }
        }
        self.save();
    }
}

#[test]
fn files_cannot_transfer_secrets_state_or_unrecognised_values() {
    let mut r = Rencord::load(None);
    let i = r.entries.iter().position(|e| e.meta.id == "MusicRichPresence").unwrap();
    for key in ["apiKey", "username", "private"] {
        r.set_setting(i, key, SettingValue::Text("sensitive".into()));
    }
    let profile = r.snapshot();
    let bytes = r.export_profile(&profile).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("sensitive"));
    assert!(r.import_profile(&bytes).is_some());
    assert!(r.import_profile(br#"{"Unknown":{"enabled":true,"settings":{}}}"#).is_none());
    r.set_enabled(i, true);
    r.apply_profile(&profile);
    assert!(!r.entries[i].enabled);
    assert_eq!(r.entries[i].settings.text("apiKey"), "sensitive");
}

#[test]
fn a_backup_leaves_the_plugins_it_does_not_know() {
    let backup = br#"{"plugins":{"Old":{"enabled":false,"settings":{"size":2.0}}}}"#;
    let now = br#"{"plugins":{"Old":{"enabled":true,"settings":{"size":1.0,"apiKey":"mine"},"state":"kept"},"New":{"enabled":true,"settings":{"size":3.0},"state":"its own"}}}"#;
    let config: ConfigFile = serde_json::from_slice(&restored(backup, now).unwrap()).unwrap();
    let (old, new) = (&config.plugins["Old"], &config.plugins["New"]);
    assert!(!old.enabled && old.state.as_deref() == Some("kept"));
    assert_eq!((old.settings.get("size"), old.settings.get("apiKey")), (Some(&SettingValue::Number(2.0)), Some(&SettingValue::Text("mine".into()))));
    assert!(new.enabled && new.state.as_deref() == Some("its own"));
    assert_eq!(new.settings.get("size"), Some(&SettingValue::Number(3.0)));
}

#[test]
fn a_profile_starts_no_plugin_in_safe_mode() {
    let mut r = Rencord::load(None);
    let i = r.entries.iter().position(|e| e.meta.id == "MusicRichPresence").unwrap();
    r.set_enabled(i, true);
    let profile = r.snapshot();
    let mut safe = Rencord::load_as(None, true);
    safe.apply_profile(&profile);
    assert!(!safe.entries[i].enabled && safe.entries[i].on());
    r.set_enabled(i, false);
    safe.apply_profile(&r.snapshot());
    assert!(!safe.entries[i].on());
}
