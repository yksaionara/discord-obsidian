//! Discord Obsidian's two folders: config (settings, saved accounts, the log)
//! and cache (account snapshots, pictures, sounds). Nothing else asks the
//! system where they are.
//!
//! Versions before the rename kept them under "RustCord"; the first start
//! after the update moves them here (see [`adopt_rustcord`]).
//!
//! Unit tests get neither: whatever a test reaches that would read or write
//! one finds none, so `cargo test` never touches the files of the Discord
//! Obsidian in use. (A test that needs a folder passes a temporary one.)
//!
//! A test window (started with `RUSTCORD_KEEP_OTHERS`, beside the Discord
//! Obsidian in use) gets a config folder of its own, so it never rewrites
//! that one's settings.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn project() -> Option<directories::ProjectDirs> {
    if cfg!(test) {
        return None;
    }
    directories::ProjectDirs::from("", "", crate::APP_NAME)
}

/// Where versions before the rename kept the folders.
fn rustcord_project() -> Option<directories::ProjectDirs> {
    if cfg!(test) {
        return None;
    }
    directories::ProjectDirs::from("dev", "RustCord", "RustCord")
}

/// `%APPDATA%\Discord Obsidian\config` on Windows, `~/.config/discordobsidian`
/// on Linux, `~/Library/Application Support/Discord-Obsidian` on macOS.
/// A test window's is beside it, with `-test` added (see [`test_window_config`]),
/// or the folder `RUSTCORD_DEV_CONFIG` names, for measuring from the same
/// settings every time.
pub fn config_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let config = project()?.config_dir().to_path_buf();
        if let Some(old) = rustcord_project() {
            adopt_rustcord(old.config_dir(), &config, true);
            rename_rustcord_logs(&config);
        }
        if std::env::var_os("RUSTCORD_KEEP_OTHERS").is_none() {
            return Some(config);
        }
        Some(crate::diagnostics::dev_var("RUSTCORD_DEV_CONFIG").map_or_else(|_| test_window_config(&config), PathBuf::from))
    })
    .clone()
}

/// Move a folder of a version from before the rename to its new place, once:
/// only while the new one doesn't exist yet. A move is instant (same drive);
/// a folder that can't be moved (a file in it still open) is copied instead
/// when `copy` (the config: settings and saved accounts), else left to be
/// filled again (the cache). The emptied "RustCord" folders above it go.
fn adopt_rustcord(old: &Path, new: &Path, copy: bool) {
    if new.exists() || !old.is_dir() {
        return;
    }
    if let Some(parent) = new.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::rename(old, new).is_err() {
        if !copy {
            return;
        }
        let partial = new.with_file_name(format!("{}.partial", new.file_name().map_or_else(Default::default, |n| n.to_string_lossy())));
        let _ = std::fs::remove_dir_all(&partial);
        if copy_tree(old, &partial).is_err() || std::fs::rename(&partial, new).is_err() {
            let _ = std::fs::remove_dir_all(&partial);
            return;
        }
        let _ = std::fs::remove_dir_all(old);
    }
    // `RustCord\RustCord` and `RustCord` (left alone if anything else is in them).
    let mut up = old.parent();
    while let Some(dir) = up.filter(|d| d.file_name().is_some_and(|n| n == "RustCord")) {
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        up = dir.parent();
    }
}

/// Everything in `from`, into a new `to`.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            copy_tree(&path, &to.join(entry.file_name()))?;
        } else {
            std::fs::copy(&path, to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// The logs a version from before the rename left in the moved folder: its
/// last run's becomes this name's (the next start keeps it as the previous
/// run's), the rest go.
fn rename_rustcord_logs(config: &Path) {
    let last = config.join("rustcord.log");
    if last.exists() && !config.join(crate::diagnostics::LOG_FILE).exists() {
        let _ = std::fs::rename(&last, config.join(crate::diagnostics::LOG_FILE));
    }
    for name in ["rustcord.log", "rustcord-2.log", "rustcord-previous.log", "rustcord-test.log"] {
        let _ = std::fs::remove_file(config.join(name));
    }
}

/// A test window's config folder: `config-test` beside `config`. The first
/// test window copies `config` into it, so test windows start with its
/// settings and saved accounts (the logins themselves stay in the OS
/// credential store) and keep their own changes from then on. Delete the
/// folder to start again from the current settings.
fn test_window_config(config: &Path) -> PathBuf {
    let name = config.file_name().map_or_else(|| "config".into(), |n| n.to_string_lossy().into_owned());
    let dir = config.with_file_name(format!("{name}-test"));
    if !dir.exists() {
        // Copied whole, then renamed into place: a crash, or two test windows
        // starting at once, never leave half a copy.
        let partial = dir.with_file_name(format!("{name}-test.{}.partial", std::process::id()));
        if copy_settings(config, &partial).is_err() || std::fs::rename(&partial, &dir).is_err() {
            let _ = std::fs::remove_dir_all(&partial);
        }
    }
    dir
}

/// Copy a config folder's settings: everything but the logs and the
/// `RUSTCORD_DUMP_API` hook's saved answers. A file the RustCord in use is
/// replacing at that moment is left out rather than failing the copy.
fn copy_settings(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        if path.is_dir() {
            if name != "api-dump" {
                copy_settings(&path, &to.join(&name))?;
            }
        } else if !path.extension().is_some_and(|x| x == "log") {
            let _ = std::fs::copy(&path, to.join(&name));
        }
    }
    Ok(())
}

/// `%LOCALAPPDATA%\Discord Obsidian\cache` on Windows, `~/.cache/discordobsidian`
/// on Linux, `~/Library/Caches/Discord-Obsidian` on macOS.
pub fn cache_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let cache = project()?.cache_dir().to_path_buf();
        if let Some(old) = rustcord_project() {
            adopt_rustcord(old.cache_dir(), &cache, false);
        }
        Some(cache)
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// No folder for tests, and no other way to find the real ones: a module
    /// that asked `directories` itself would hand a test the user's files.
    #[test]
    fn tests_never_reach_the_real_folders() {
        assert_eq!((super::config_dir(), super::cache_dir()), (None, None));
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let this = src.join("paths.rs");
        let mut dirs = vec![src];
        let mut asking: Vec<PathBuf> = Vec::new();
        while let Some(dir) = dirs.pop() {
            for path in std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()) {
                if path.is_dir() {
                    dirs.push(path);
                } else if path != this && path.extension().is_some_and(|x| x == "rs") && std::fs::read_to_string(&path).unwrap().contains("ProjectDirs") {
                    asking.push(path);
                }
            }
        }
        assert!(asking.is_empty(), "these find Discord Obsidian's folders without crate::paths: {asking:?}");
    }

    /// The first start after the rename moves the RustCord folder into its
    /// new place, with its last log renamed, and removes the emptied
    /// "RustCord" folders; a later start leaves both alone.
    #[test]
    fn the_rustcord_folder_moves_once() {
        let root = std::env::temp_dir().join(format!("obsidian-adopt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old = root.join("RustCord").join("RustCord").join("config");
        let new = root.join("Discord Obsidian").join("config");
        std::fs::create_dir_all(old.join("accounts").join("1")).unwrap();
        for (file, text) in [("prefs.json", "{}"), ("accounts/1/nav.json", "{}"), ("rustcord.log", "last"), ("rustcord-previous.log", "older")] {
            std::fs::write(old.join(file), text).unwrap();
        }

        super::adopt_rustcord(&old, &new, true);
        super::rename_rustcord_logs(&new);
        let moved = |file: &str| new.join(file).exists();
        let log = std::fs::read_to_string(new.join(crate::diagnostics::LOG_FILE)).unwrap_or_default();
        let result = (moved("prefs.json"), moved("accounts/1/nav.json"), log, moved("rustcord.log"), moved("rustcord-previous.log"), root.join("RustCord").exists());

        // Later starts: a RustCord folder that came back is left where it is.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("prefs.json"), r#"{"zoom":2}"#).unwrap();
        super::adopt_rustcord(&old, &new, true);
        let kept = std::fs::read_to_string(new.join("prefs.json")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(result, (true, true, "last".into(), false, false, false));
        assert_eq!(kept, "{}");
    }

    /// A test window's folder starts as a copy of the settings, then stays
    /// its own: a second test window doesn't copy over what the first changed.
    #[test]
    fn a_test_window_gets_its_own_copy_of_the_settings() {
        let root = std::env::temp_dir().join(format!("obsidian-test-window-config-{}", std::process::id()));
        let config = root.join("config");
        std::fs::create_dir_all(config.join("accounts").join("1")).unwrap();
        std::fs::create_dir_all(config.join("api-dump")).unwrap();
        for (file, text) in [("prefs.json", "{}"), ("accounts.json", "[]"), ("accounts/1/nav.json", "{}"), ("discord-obsidian.log", "log"), ("api-dump/0.json", "{}")] {
            std::fs::write(config.join(file), text).unwrap();
        }

        let dir = super::test_window_config(&config);
        assert_eq!(dir, root.join("config-test"));
        let copied = |file: &str| dir.join(file).exists();
        assert!(copied("prefs.json") && copied("accounts.json") && copied("accounts/1/nav.json"));
        assert!(!copied("discord-obsidian.log") && !copied("api-dump"));

        std::fs::write(dir.join("prefs.json"), r#"{"zoom":1.5}"#).unwrap();
        assert_eq!(super::test_window_config(&config), dir);
        let prefs = std::fs::read_to_string(dir.join("prefs.json")).unwrap();
        let config_prefs = std::fs::read_to_string(config.join("prefs.json")).unwrap();
        let leftovers = std::fs::read_dir(&root).unwrap().count();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!((prefs.as_str(), config_prefs.as_str(), leftovers), (r#"{"zoom":1.5}"#, "{}", 2));
    }
}
