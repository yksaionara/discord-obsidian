//! Settings → System → Backup: RustCord's settings in one file, to keep or to
//! take to another computer.
//!
//! Only what's listed here goes in: how RustCord looks and behaves, plugins
//! with their settings, themes, and your own pictures, sounds and words. Never
//! the saved accounts and their logins, API keys, the log, what a plugin
//! recorded, or plugin files (a backup from someone else can't bring programs).
//!
//! (The page itself is `ui/backup.rs`.) Restoring checks the file, leaves its contents in a folder beside the
//! settings and restarts RustCord, which moves them into place before it reads
//! anything: a RustCord that's running would save its own over them.

use crate::i18n::tr;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// What a backup may hold: these files,
const FILES: [&str; 8] = ["prefs.json", "rencord.json", "voice.json", "open-folders.json", "frequent-emoji.json", "recent-stickers.json", "dictionary.txt", "games.json"];
/// and in these folders files of these kinds.
const FOLDERS: [&str; 5] = ["themes", "background", "app-icon", "looks", "notification-sounds"];
const KINDS: [&str; 15] = ["css", "png", "jpg", "jpeg", "webp", "gif", "bmp", "ico", "mp3", "ogg", "wav", "flac", "m4a", "aac", "txt"];
/// Preferences about this computer alone: they stay as they are here.
const HERE: [&str; 3] = ["discord_links", "discord_links_before", "call_window"];
/// Where a checked backup waits for the restart.
const WAITING: &str = "restore";
const NEWEST: u32 = 1;
/// Settings with many pictures and sounds of yours stay well below this; a
/// file that doesn't isn't read at all.
const LARGEST: u64 = 1024 * 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
pub struct Backup {
    /// The file's own version.
    rustcord_backup: u32,
    /// The RustCord that made it.
    pub version: String,
    /// Each file by its place in the config folder, in base64.
    files: BTreeMap<String, String>,
}

/// Whether a file of this name (as in [`Backup::files`]) belongs in a backup.
/// The name is a file's or a folder's and a file's, with no way out of them.
fn allowed(name: &str) -> bool {
    let Some((folder, file)) = name.split_once('/') else { return FILES.contains(&name) };
    let kind = file.rsplit_once('.').map(|(_, kind)| kind.to_ascii_lowercase());
    // (Your background picture is kept under a number, with no ending.)
    let numbered = folder == "background" && file.len() == 16 && file.chars().all(|c| c.is_ascii_hexdigit());
    FOLDERS.contains(&folder)
        && file.len() <= 200
        && !file.starts_with('.')
        && !file.chars().any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
        && (numbered || kind.is_some_and(|k| KINDS.contains(&k.as_str())))
}

/// A settings file as it goes into a backup.
fn cleaned(name: &str, bytes: Vec<u8>) -> Option<Vec<u8>> {
    match name {
        "prefs.json" => {
            let mut prefs: Value = serde_json::from_slice(&bytes).ok()?;
            let map = prefs.as_object_mut()?;
            for key in HERE {
                map.remove(key);
            }
            serde_json::to_vec_pretty(&prefs).ok()
        }
        "rencord.json" => rencord::for_backup(&bytes),
        _ => Some(bytes),
    }
}

/// A backup of the settings in `dir`, as it's saved.
pub fn make(dir: &Path) -> Option<Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut add = |name: String, path: &Path| {
        if let Some(bytes) = std::fs::read(path).ok().and_then(|b| cleaned(&name, b)) {
            files.insert(name, base64::engine::general_purpose::STANDARD.encode(bytes));
        }
    };
    for name in FILES {
        add(name.to_string(), &dir.join(name));
    }
    for folder in FOLDERS {
        for file in std::fs::read_dir(dir.join(folder)).into_iter().flatten().flatten() {
            let name = format!("{folder}/{}", file.file_name().to_string_lossy());
            if allowed(&name) && file.file_type().is_ok_and(|t| t.is_file()) {
                add(name, &file.path());
            }
        }
    }
    serde_json::to_vec(&Backup { rustcord_backup: NEWEST, version: env!("CARGO_PKG_VERSION").into(), files }).ok()
}

/// Read a backup, keeping only what may be in one and can be read.
pub fn read(path: &Path) -> Result<Backup, String> {
    let wrong = || tr("This isn't a backup of Discord Obsidian's settings.").to_string();
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() > LARGEST {
        return Err(wrong());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    checked(&bytes).ok_or_else(wrong)
}

fn checked(bytes: &[u8]) -> Option<Backup> {
    let mut backup: Backup = serde_json::from_slice(bytes).ok()?;
    backup.files.retain(|name, data| {
        let Some(bytes) = allowed(name).then(|| base64::engine::general_purpose::STANDARD.decode(data.as_bytes()).ok()).flatten() else { return false };
        if !name.ends_with(".json") {
            return true;
        }
        let Ok(json) = serde_json::from_slice::<Value>(&bytes) else { return false };
        // (One this RustCord can't read, damaged or a much newer one's, would
        // reset the settings it replaces. An empty list reads as all defaults.)
        match name.as_str() {
            "prefs.json" => json.is_object() && serde_json::from_value::<crate::features::LocalPrefs>(json).is_ok(),
            "voice.json" => json.is_object() && serde_json::from_value::<crate::voice_call::VoicePrefs>(json).is_ok(),
            "rencord.json" => json.is_object() && rencord::for_backup(&bytes).is_some(),
            _ => true,
        }
    });
    ((1..=NEWEST).contains(&backup.rustcord_backup) && !backup.files.is_empty()).then_some(backup)
}

/// Leave the backup's files for the next start to put into place.
pub fn leave(dir: &Path, backup: &Backup) -> std::io::Result<()> {
    let (partial, waiting) = (dir.join("restore.partial"), dir.join(WAITING));
    for old in [&partial, &waiting] {
        if old.exists() {
            std::fs::remove_dir_all(old)?;
        }
    }
    for (name, data) in &backup.files {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) else { continue };
        let file = partial.join(name);
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(file, bytes)?;
    }
    // (Whole or not at all: a crash halfway leaves nothing to restore.)
    std::fs::rename(partial, waiting)
}

/// At the start, before any setting is read: a backup that waits goes into
/// place. What this computer has and the backup doesn't stays (more themes,
/// API keys, what plugins recorded).
pub fn put_back() {
    let Some(dir) = crate::paths::config_dir() else { return };
    if !dir.join(WAITING).is_dir() {
        return;
    }
    match put_back_in(&dir) {
        Ok(n) => log::info!("backup: put back {n} files"),
        Err(e) => log::warn!("backup: couldn't put everything back: {e}"),
    }
}

/// What the file holds, None if there is none.
fn current(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn put_back_in(dir: &Path) -> std::io::Result<usize> {
    let waiting = dir.join(WAITING);
    let mut files: Vec<String> = FILES.iter().map(|f| f.to_string()).collect();
    for folder in FOLDERS {
        let inside = std::fs::read_dir(waiting.join(folder)).into_iter().flatten().flatten();
        files.extend(inside.map(|f| format!("{folder}/{}", f.file_name().to_string_lossy())));
    }
    let mut done = 0;
    for name in files.iter().filter(|n| allowed(n)) {
        let (from, to) = (waiting.join(name), dir.join(name));
        if !from.is_file() {
            continue;
        }
        if let Some(folder) = to.parent() {
            std::fs::create_dir_all(folder)?;
        }
        // (With what stays: written into the waiting file first, so that the
        // settings in use are replaced in one go. If those can't be read, say
        // because another program has them open, the rest waits for the next
        // start, or API keys would be lost.)
        let merged = match name.as_str() {
            "prefs.json" => with_own(&std::fs::read(&from)?, current(&to)?.as_deref()),
            "rencord.json" => current(&to)?.and_then(|now| rencord::restored(&std::fs::read(&from).ok()?, &now)),
            _ => None,
        };
        if let Some(merged) = merged {
            std::fs::write(&from, merged)?;
        }
        std::fs::rename(&from, &to)?;
        done += 1;
    }
    std::fs::remove_dir_all(waiting)?;
    Ok(done)
}

/// Restored preferences with this computer's own from `now`.
fn with_own(restored: &[u8], now: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut restored: Value = serde_json::from_slice(restored).ok()?;
    let now: Value = now.and_then(|n| serde_json::from_slice(n).ok()).unwrap_or_default();
    let map = restored.as_object_mut()?;
    for key in HERE {
        map.remove(key);
        if let Some(v) = now.get(key) {
            map.insert(key.into(), v.clone());
        }
    }
    serde_json::to_vec_pretty(&restored).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rustcord-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        dir
    }

    #[test]
    fn only_settings_have_a_place_in_a_backup() {
        for name in ["prefs.json", "themes/My theme.theme.css", "background/a1.webp", "background/0123456789abcdef", "looks/42-1798340000000.png", "notification-sounds/x.MP3"] {
            assert!(allowed(name), "{name}");
        }
        for name in ["accounts.json", "registry-secret", "rustcord.log", "themes/../prefs.json", "themes/..\\x.css", "themes/a/b.css", "themes/run.exe", "plugins/x.wasm", "looks/run", "themes/0123456789abcdef", "app-icon/c:x.ico", "themes/.css", "/prefs.json", "accounts/1/nav.json"] {
            assert!(!allowed(name), "{name}");
        }
    }

    /// To another computer: its own settings are replaced, what's its own stays.
    #[test]
    fn settings_travel_and_secrets_stay() {
        let (from, to) = (folder("from"), folder("to"));
        std::fs::write(from.join("prefs.json"), r#"{"zoom":1.5,"discord_links":true}"#).unwrap();
        std::fs::write(from.join("rencord.json"), r#"{"plugins":{"MusicRichPresence":{"enabled":true,"settings":{"apiKey":"hush","username":"me"}},"MessageLogger":{"enabled":true,"state":"a deleted message"}}}"#).unwrap();
        std::fs::write(from.join("accounts.json"), r#"{"list":[]}"#).unwrap();
        std::fs::write(from.join("themes").join("mine.css"), ":root{}").unwrap();
        let bytes = make(&from).unwrap();
        let backup = checked(&bytes).unwrap();
        assert_eq!(backup.files.keys().map(String::as_str).collect::<Vec<_>>(), ["prefs.json", "rencord.json", "themes/mine.css"]);
        let plugins = base64::engine::general_purpose::STANDARD.decode(&backup.files["rencord.json"]).unwrap();
        let plugins = String::from_utf8(plugins).unwrap();
        assert!(!plugins.contains("hush") && !plugins.contains("deleted message") && plugins.contains("\"me\""));

        std::fs::write(to.join("prefs.json"), r#"{"zoom":1.0,"discord_links_before":"other"}"#).unwrap();
        std::fs::write(to.join("rencord.json"), r#"{"plugins":{"MusicRichPresence":{"enabled":false,"settings":{"apiKey":"its own"}},"MessageLogger":{"enabled":true,"state":"kept"}}}"#).unwrap();
        std::fs::write(to.join("themes").join("theirs.css"), ":root{}").unwrap();
        leave(&to, &backup).unwrap();
        assert_eq!(put_back_in(&to).unwrap(), 3);
        let prefs: Value = serde_json::from_slice(&std::fs::read(to.join("prefs.json")).unwrap()).unwrap();
        assert_eq!((&prefs["zoom"], &prefs["discord_links"], &prefs["discord_links_before"]), (&Value::from(1.5), &Value::Null, &Value::from("other")));
        let plugins = std::fs::read_to_string(to.join("rencord.json")).unwrap();
        assert!(plugins.contains("its own") && plugins.contains("kept") && plugins.contains("\"me\""));
        assert!(to.join("themes/mine.css").is_file() && to.join("themes/theirs.css").is_file() && !to.join(WAITING).exists());
        for dir in [from, to] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn other_files_are_refused() {
        assert!(checked(b"hello").is_none());
        assert!(checked(br#"{"rustcord_backup":1,"version":"","files":{}}"#).is_none());
        assert!(checked(br#"{"rustcord_backup":2,"version":"","files":{"dictionary.txt":"YQ=="}}"#).is_none());
        // (A settings file that can't be read would reset the settings.)
        assert!(checked(br#"{"rustcord_backup":1,"version":"","files":{"prefs.json":"YQ==","../x.css":"YQ=="}}"#).is_none());
        assert!(checked(br#"{"rustcord_backup":1,"version":"","files":{"dictionary.txt":"YQ=="}}"#).is_some());
        for (name, bad) in [("prefs.json", "[]"), ("prefs.json", r#"{"zoom":"big"}"#), ("voice.json", r#"{"input_volume":[]}"#), ("rencord.json", r#"{"plugins":[]}"#), ("rencord.json", "[]")] {
            let files = |json: &str| BTreeMap::from([(name.to_string(), base64::engine::general_purpose::STANDARD.encode(json))]);
            let backup = |json| serde_json::to_vec(&Backup { rustcord_backup: 1, version: String::new(), files: files(json) }).unwrap();
            assert!(checked(&backup(bad)).is_none(), "{name}: {bad}");
            assert!(checked(&backup("{}")).is_some(), "{name}");
        }
    }
}
