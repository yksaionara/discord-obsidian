//! Automatic updates, for a Discord Obsidian installed with Discord-Setup.exe
//! on Windows: the Inno Setup installer Discord Obsidian always had, with its
//! app ID and folder (`%LOCALAPPDATA%\Programs\Discord Obsidian`), so this app
//! arrived as an update to it, and updates the same way.
//!
//! A minute after it starts, and every 5 minutes after that, it asks GitHub
//! for the latest release of yksaionara/discord-obsidian, with the last
//! answer's ETag (an unchanged release is a short 304, though without a login
//! GitHub still counts it against its 60 requests an hour). A newer version's
//! `Discord-Setup.exe` is downloaded into the cache's `update` folder and
//! checked against the SHA-256 digest GitHub lists for it. A green button at
//! the top of the server list fills as it downloads, then says "Update
//! Ready!" (the title bar shows one too, and a message says so, in a call or
//! not). Those buttons, Settings' Restart, or the next start runs it silently: it closes the app, installs
//! over it with the choices made the first time, and starts it again.
//!
//! Whether it does this is one registry value, `HKCU\Software\RustCord\
//! AutoUpdate` (0 = off, missing = on), set in Settings → About. "Check for
//! Updates" there works either way. Copies that weren't installed
//! (development builds, the Linux and macOS builds) never check.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The latest published (not draft, not pre-release) release.
const LATEST: &str = "https://api.github.com/repos/yksaionara/discord-obsidian/releases/latest";
/// Where installers are downloaded from (nothing else is run).
const DOWNLOADS: &str = "https://github.com/yksaionara/discord-obsidian/releases/download/";
pub const RELEASES_PAGE: &str = "https://github.com/yksaionara/discord-obsidian/releases";
/// The project's GitHub page (Settings → About → GitHub).
pub const REPO_PAGE: &str = "https://github.com/yksaionara/discord-obsidian";
const FIRST_CHECK: Duration = Duration::from_secs(60);
/// How often GitHub is asked after that. GitHub allows 60 unauthenticated
/// requests an hour from one IP address, and an unchanged answer (304)
/// counts too without a login: checking every minute used all of them,
/// and anything else on the network asking GitHub got the check refused
/// (403) for the rest of the hour.
const EVERY: Duration = Duration::from_secs(5 * 60);
/// The installed program, and Inno Setup's uninstaller beside it.
const EXE: &str = "Discord Obsidian.exe";
const UNINSTALLER: &str = "unins000.exe";
/// The installer's name in each release.
const INSTALLER: &str = "Discord-Setup.exe";

#[derive(Clone, PartialEq)]
pub enum Status {
    /// Not checked yet.
    Idle,
    Checking,
    /// Nothing newer, as of then.
    UpToDate(chrono::DateTime<chrono::Local>),
    Downloading { version: String, done: u64, total: u64 },
    /// Downloaded: it installs on the next start, or now from "Update Ready!".
    Ready(String),
    Failed(String),
}

impl Status {
    /// Checking, downloading or installing.
    pub fn busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Downloading { .. })
    }
}

pub struct Updater {
    status: Arc<Mutex<Status>>,
    enabled: bool,
    check_now: Sender<()>,
    dir: PathBuf,
}

impl Updater {
    /// Start checking in the background, if this copy was installed (the
    /// uninstaller sits beside it). None otherwise.
    pub fn start(ctx: &eframe::egui::Context) -> Option<Self> {
        if !cfg!(windows) {
            return None;
        }
        // Dev aid (`RUSTCORD_DEV_UPDATE_FROM=<version>`): a development build
        // acts as the installed copy at that version, checking right away,
        // so an update can be tried from start to end (it goes to the real
        // install, in %LOCALAPPDATA%\Programs\Discord Obsidian).
        let pretend = crate::diagnostics::dev_var("RUSTCORD_DEV_UPDATE_FROM").ok();
        let dir = if pretend.is_some() {
            let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join("Discord Obsidian");
            dir.join(UNINSTALLER).exists().then_some(dir)?
        } else {
            installed_exe()?.parent()?.to_path_buf()
        };
        let first = if pretend.is_some() { Duration::from_secs(5) } else { FIRST_CHECK };
        let version = pretend.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        let status = Arc::new(Mutex::new(Status::Idle));
        let (check_now, wake) = std::sync::mpsc::channel();
        let (shared, ctx) = (status.clone(), ctx.clone());
        std::thread::Builder::new().name("updater".into()).spawn(move || run(&shared, &wake, &ctx, version, first)).ok()?;
        Some(Self { status, enabled: enabled(), check_now, dir })
    }

    /// For `RUSTCORD_DEV_VIEW`: an updater that only shows an update, ready or half
    /// downloaded.
    pub fn preview(ready: bool) -> Self {
        let version = "9.9.9".to_string();
        let status = if ready { Status::Ready(version) } else { Status::Downloading { version, done: 45, total: 100 } };
        Self { status: Arc::new(Mutex::new(status)), enabled: true, check_now: std::sync::mpsc::channel().0, dir: PathBuf::new() }
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or(Status::Idle)
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Turn automatic updates on or off (turning them on checks right away).
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        set_enabled(on);
        log::info!("updater: automatic updates turned {}", if on { "on" } else { "off" });
        if on && !self.status().busy() {
            let _ = self.check_now.send(());
        }
    }

    /// "Check for Updates": also installs what it finds, when updates are off.
    pub fn check_now(&self) {
        if !self.status().busy() {
            let _ = self.check_now.send(());
        }
    }

    /// The title bar's button: Some(true) when an update is ready, Some(false)
    /// while one is being fetched.
    pub fn title_bar_button(&self) -> Option<bool> {
        match self.status() {
            Status::Ready(_) => Some(true),
            Status::Downloading { .. } => Some(false),
            _ => None,
        }
    }

    /// The installed program.
    pub fn exe(&self) -> PathBuf {
        self.dir.join(EXE)
    }

    /// Start installing the update that is ready: true when its installer
    /// started, and the app should now close for it.
    pub fn install(&self) -> bool {
        match pending() {
            Some((version, installer)) => run_installer(&installer, &version),
            None => false,
        }
    }
}

/// This program, when Discord-Setup.exe installed it (the uninstaller sits
/// beside it); None for a copy run from anywhere else.
pub fn installed_exe() -> Option<&'static Path> {
    static INSTALLED: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    INSTALLED
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let named = exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case(EXE));
            (cfg!(windows) && named && exe.parent()?.join(UNINSTALLER).exists()).then_some(exe)
        })
        .as_deref()
}

/// Where downloaded installers wait to be run.
fn folder() -> Option<PathBuf> {
    crate::paths::cache_dir().map(|dir| dir.join("update"))
}

/// The downloaded installer of the newest version after this one, if there
/// is one: (version, path). Installers for this version or older are deleted.
pub fn pending() -> Option<(String, PathBuf)> {
    let ours = env!("CARGO_PKG_VERSION");
    let mut best: Option<(String, PathBuf)> = None;
    for entry in std::fs::read_dir(folder()?).ok()?.flatten() {
        let path = entry.path();
        let Some(version) = installer_version(&path) else { continue };
        if !newer(&version, ours) {
            let _ = std::fs::remove_file(&path);
        } else if best.as_ref().is_none_or(|(v, _)| newer(&version, v)) {
            best = Some((version, path));
        }
    }
    best
}

/// `Discord-Setup-1.2.3.exe`'s version.
fn installer_version(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let version = name.strip_prefix("Discord-Setup-")?.strip_suffix(".exe")?;
    (!version.is_empty()).then(|| version.to_string())
}

/// Run a downloaded installer silently. Inno Setup closes this app, installs
/// over it and starts it again with this start's arguments (`/LAUNCH=`), so
/// one started at sign-in goes back to the notification area.
fn run_installer(installer: &Path, version: &str) -> bool {
    let mut setup = std::process::Command::new(installer);
    setup.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]);
    if crate::autostart::started_minimized() {
        setup.arg("/LAUNCH=--background");
    }
    match setup.spawn() {
        Ok(_) => {
            log::info!("updater: installing Discord Obsidian {version}");
            true
        }
        Err(e) => {
            log::warn!("updater: couldn't start Discord Obsidian {version}'s installer: {e}");
            false
        }
    }
}

/// At start, before any window: an update downloaded last time is installed
/// now. True when its installer started, and this start should end.
pub fn install_pending_at_start() -> bool {
    if !cfg!(windows) || crate::diagnostics::dev_var("RUSTCORD_DEV_UPDATE_FROM").is_ok() {
        return false;
    }
    let installed = std::env::current_exe().ok().is_some_and(|exe| {
        exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case(EXE)) && exe.parent().is_some_and(|dir| dir.join(UNINSTALLER).exists())
    });
    installed && enabled() && pending().is_some_and(|(version, installer)| run_installer(&installer, &version))
}

/// The background thread: `installed` is the running version, and the first
/// check comes after `first`.
fn run(status: &Mutex<Status>, wake: &Receiver<()>, ctx: &eframe::egui::Context, mut installed: String, first: Duration) {
    let set = |s: Status| {
        if let Ok(mut current) = status.lock() {
            *current = s;
        }
        ctx.request_repaint();
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    let Ok(client) = reqwest::Client::builder().timeout(Duration::from_secs(60)).user_agent("DiscordObsidian").build() else { return };
    let mut next = Instant::now() + first;
    // The latest release's ETag, and the version it named.
    let mut seen: Option<String> = None;
    loop {
        let asked = match wake.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if !asked {
            next = Instant::now() + EVERY;
            if !enabled() {
                continue;
            }
        }
        let ready = status.lock().ok().and_then(|s| if let Status::Ready(v) = &*s { Some(v.clone()) } else { None });
        set(Status::Checking);
        match runtime.block_on(update(&client, &installed, &set, &mut seen)) {
            Ok(Some(version)) => {
                log::info!("updater: Discord Obsidian {version} is downloaded and installs next time");
                installed = version.clone();
                set(Status::Ready(version));
            }
            // (An update that is ready stays ready.)
            Ok(None) => set(ready.map_or_else(|| Status::UpToDate(chrono::Local::now()), Status::Ready)),
            Err(e) => {
                log::warn!("updater: {e}");
                set(ready.map_or(Status::Failed(e), Status::Ready));
            }
        }
    }
}

/// Install the latest release if it is newer than `installed`: its version
/// when it was.
async fn update(client: &reqwest::Client, installed: &str, set: &impl Fn(Status), etag: &mut Option<String>) -> Result<Option<String>, String> {
    let offline = |e: reqwest::Error| crate::i18n::trf("Couldn't reach GitHub ({e})", &[("e", &e)]);
    let mut ask = client.get(LATEST).header("Accept", "application/vnd.github+json");
    if let Some(tag) = etag.as_deref() {
        ask = ask.header("If-None-Match", tag);
    }
    let answer = ask.send().await.map_err(offline)?;
    // The same release as last time, which was already dealt with.
    if answer.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    let answer = answer.error_for_status().map_err(offline)?;
    let tag = answer.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_string);
    let release: serde_json::Value = answer.json().await.map_err(offline)?;
    let version = release["tag_name"].as_str().map(|t| t.trim_start_matches('v').to_string()).ok_or_else(|| crate::i18n::tr("GitHub's answer had no version in it").to_string())?;
    if !newer(&version, installed) {
        *etag = tag;
        return Ok(None);
    }
    if pending().is_some_and(|(ready, _)| !newer(&version, &ready)) {
        *etag = tag;
        return Ok(Some(version));
    }
    let asset = release["assets"].as_array().into_iter().flatten().find(|a| a["name"] == INSTALLER);
    let Some((url, size, digest)) = asset.and_then(|a| Some((a["browser_download_url"].as_str()?.to_string(), a["size"].as_u64().unwrap_or(0), a["digest"].as_str()))) else {
        return Err(crate::i18n::trf("Discord Obsidian {version} has no Windows installer yet", &[("version", &version)]));
    };
    if !url.starts_with(DOWNLOADS) {
        return Err(crate::i18n::trf("Discord Obsidian {version}'s installer isn't on Discord Obsidian's release page", &[("version", &version)]));
    }
    // GitHub's digest of the file, "sha256:<hex>".
    let expected = digest
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64)
        .ok_or_else(|| crate::i18n::trf("Discord Obsidian {version}'s checksum file is unreadable", &[("version", &version)]))?
        .to_ascii_lowercase();
    let failed = |e: reqwest::Error| crate::i18n::trf("Couldn't download Discord Obsidian {version} ({e})", &[("version", &version), ("e", &e)]);

    log::info!("updater: downloading Discord Obsidian {version}");
    let save_failed = |e: std::io::Error| crate::i18n::trf("Couldn't save the download ({e})", &[("e", &e)]);
    let folder = folder().ok_or_else(|| crate::i18n::trf("Couldn't save the download ({e})", &[("e", &"no cache folder")]))?;
    std::fs::create_dir_all(&folder).map_err(save_failed)?;
    let file = folder.join(format!("Discord-Setup-{version}.exe"));
    let partial = file.with_extension("part");
    let mut response = client.get(&url).timeout(Duration::from_secs(30 * 60)).send().await.and_then(|r| r.error_for_status()).map_err(failed)?;
    let total = response.content_length().unwrap_or(size);
    let downloaded = async {
        use sha2::Digest;
        use std::io::Write;
        let mut out = std::fs::File::create(&partial).map_err(save_failed)?;
        let mut hash = sha2::Sha256::new();
        let mut done = 0u64;
        let mut shown = u64::MAX;
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            out.write_all(&chunk).map_err(save_failed)?;
            hash.update(&chunk);
            done += chunk.len() as u64;
            // (The page shows whole percents: no repaint for less.)
            let percent = done * 100 / total.max(1);
            if percent != shown {
                shown = percent;
                set(Status::Downloading { version: version.clone(), done, total });
            }
        }
        out.flush().map_err(save_failed)?;
        let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != expected {
            return Err(crate::i18n::trf("Discord Obsidian {version}'s download was damaged (its checksum doesn't match)", &[("version", &version)]));
        }
        std::fs::rename(&partial, &file).map_err(save_failed)
    }
    .await;
    if let Err(e) = downloaded {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    // (Only a release dealt with is skipped next time: a failed download is tried again.)
    *etag = tag;
    Ok(Some(version))
}

/// A version's own release page.
pub fn release_page(version: &str) -> String {
    format!("{RELEASES_PAGE}/tag/v{version}")
}

/// Is version `a` newer than `b`? ("0.10.0" is newer than "0.9.2".) A
/// pre-release comes before its version, as semver orders them:
/// "0.4.49" < "0.4.50-beta.1" < "0.4.50-beta.2" < "0.4.50". So a pre-release
/// install isn't "updated" back to the last release, and does update to the
/// release it was a preview of.
pub fn newer(a: &str, b: &str) -> bool {
    compare_versions(a, b) == std::cmp::Ordering::Greater
}

fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // "1.2.3-beta.1+build" → ("1.2.3", Some("beta.1")); the build part doesn't count.
    let split = |v: &str| {
        let v = v.trim().trim_start_matches('v');
        let v = v.split('+').next().unwrap_or(v);
        match v.split_once('-') {
            Some((core, pre)) => (core.to_string(), Some(pre.to_string())),
            None => (v.to_string(), None),
        }
    };
    let ((a_core, a_pre), (b_core, b_pre)) = (split(a), split(b));
    let parts = |v: &str| v.split('.').map(|p| p.trim().parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (mut a_num, mut b_num) = (parts(&a_core), parts(&b_core));
    let len = a_num.len().max(b_num.len());
    a_num.resize(len, 0);
    b_num.resize(len, 0);
    a_num.cmp(&b_num).then_with(|| match (&a_pre, &b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        // Numbers by value, below words; words by their letters; more parts wins.
        (Some(a), Some(b)) => {
            let ident = |s: &str| match s.parse::<u64>() {
                Ok(n) => (0, n, String::new()),
                Err(_) => (1, 0, s.to_string()),
            };
            a.split('.').map(ident).cmp(b.split('.').map(ident))
        }
    })
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
fn registry_names() -> (Vec<u16>, Vec<u16>) {
    (wide("Software\\Discord Obsidian"), wide("AutoUpdate"))
}

/// Where versions before the rename kept the setting.
#[cfg(windows)]
const RUSTCORD_KEY: &str = "Software\\RustCord";

/// The setting under `key`, if it's there.
#[cfg(windows)]
fn read_setting(key: &[u16], name: &[u16]) -> Option<bool> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value = 1u32;
    let mut size = 4u32;
    // SAFETY: NUL-terminated names; a DWORD and its size in bytes.
    let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut value as *mut u32).cast(), &mut size) };
    (read == 0).then_some(value != 0)
}

/// Automatic updates are on (the installer's choice, or Settings'). A choice
/// saved under the old "RustCord" key moves to the new one.
#[cfg(windows)]
fn enabled() -> bool {
    let (key, name) = registry_names();
    if let Some(on) = read_setting(&key, &name) {
        return on;
    }
    let old = wide(RUSTCORD_KEY);
    let Some(on) = read_setting(&old, &name) else { return true };
    set_enabled(on);
    // SAFETY: a NUL-terminated key name under HKCU.
    unsafe { windows_sys::Win32::System::Registry::RegDeleteTreeW(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, old.as_ptr()) };
    on
}

#[cfg(windows)]
fn set_enabled(on: bool) {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
    let (key, name) = registry_names();
    let value = u32::from(on);
    // SAFETY: NUL-terminated names; a DWORD and its size in bytes.
    let written = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_DWORD, (&value as *const u32).cast(), 4) };
    if written != 0 {
        log::warn!("updater: couldn't save the setting (error {written})");
    }
}

#[cfg(not(windows))]
fn enabled() -> bool {
    false
}

#[cfg(not(windows))]
fn set_enabled(_on: bool) {}

#[cfg(test)]
mod tests {
    use super::{installer_version, newer};
    use std::path::Path;

    #[test]
    fn installers_are_named_by_version() {
        assert_eq!(installer_version(Path::new("Discord-Setup-0.6.0.exe")).as_deref(), Some("0.6.0"));
        assert_eq!(installer_version(Path::new("Discord-Setup-0.6.0.part")), None);
        assert_eq!(installer_version(Path::new("Discord-Setup.exe")), None);
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.4.39", "0.4.38"));
        assert!(newer("0.10.0", "0.9.2"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("0.4.38", "0.4.38"));
        assert!(!newer("0.4.38", "0.4.39"));
        assert!(!newer("0.4", "0.4.0"));
        assert!(newer("0.4.50", "0.4.50-beta.2") && newer("0.4.50-beta.2", "0.4.50-beta.1"));
    }
}
