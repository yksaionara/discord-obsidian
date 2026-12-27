//! The picked app icon (Settings → Appearance → App Icon) where the desktop
//! shows RustCord by itself, not by its window:
//!
//! - **Windows:** RustCord's shortcuts, on the desktop, in the Start menu and
//!   pinned to the taskbar. A pinned button shows its shortcut's icon even
//!   while RustCord runs, whatever icon the window has.
//! - **Linux:** `rustcord` in your own icon theme folder, the name RustCord's
//!   app menu entry gives its icon. The dock and the app menu look there first.
//! - **macOS:** nothing. An app's own icon is part of its signed bundle; the
//!   Dock's while RustCord runs is `tray::set_app_icon`'s.
//!
//! An installer may put the usual icon back, so this is done at each start
//! too, while another icon than the default one is picked. What already is as
//! it should be isn't written again. As long as the default one isn't back
//! everywhere, a file in the config folder says so ([`marker`]): the next start
//! sees to it, however this one ended.

use crate::ui::app_icon::AppIconSpec;
use std::path::PathBuf;
use std::sync::Mutex;

/// There while the desktop shows, or may show, another icon than the default one.
fn marker() -> Option<PathBuf> {
    crate::paths::config_dir().map(|dir| dir.join("app-icon-changed"))
}

/// As RustCord starts, with `icon` picked: nothing to do for the default one,
/// unless another one is still there.
pub fn at_start(icon: &'static AppIconSpec) {
    if !icon.is_default() || marker().is_some_and(|m| m.exists()) {
        apply(icon);
    }
}

/// Shows `icon` there from now on. On a thread of its own: this reads and
/// writes files.
pub fn apply(icon: &'static AppIconSpec) {
    // A test window beside the RustCord in use leaves that one's icon alone.
    if cfg!(not(any(windows, target_os = "linux"))) || std::env::var_os("RUSTCORD_KEEP_OTHERS").is_some() {
        return;
    }
    // Picked quickly one after the other: whichever thread comes last does the last one.
    static WANTED: Mutex<Option<&'static AppIconSpec>> = Mutex::new(None);
    static WORKING: Mutex<()> = Mutex::new(());
    if let Ok(mut wanted) = WANTED.lock() {
        *wanted = Some(icon);
    }
    let work = || {
        let _one_at_a_time = WORKING.lock();
        let wanted = WANTED.lock().ok().and_then(|mut w| w.take());
        if let Some(icon) = wanted {
            let marker = marker();
            let changed_before = marker.as_ref().is_some_and(|m| m.exists());
            if let (Some(marker), false, false) = (&marker, icon.is_default(), changed_before) {
                if let Err(e) = std::fs::write(marker, "") {
                    log::warn!("app icon: couldn't note that it changed ({e})");
                }
            }
            if show(icon, changed_before) {
                if icon.is_default() && changed_before {
                    let _ = marker.map(std::fs::remove_file);
                }
                crate::ui::own_icon::forget_others(icon.id);
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("app-icon".into()).spawn(work) {
        log::warn!("app icon: couldn't start a thread ({e})");
    }
}

/// Shows `icon` everywhere; `changed_before`: the desktop doesn't show the
/// usual one now, but one put there by an earlier call. Whether all went well.
#[cfg(not(any(windows, target_os = "linux")))]
fn show(_: &'static AppIconSpec, _changed_before: bool) -> bool {
    true
}

#[cfg(windows)]
fn show(icon: &'static AppIconSpec, _changed_before: bool) -> bool {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut all = true;
    // SAFETY: COM is started and ended on this thread, around the calls that
    // use it; the notification has no item lists.
    unsafe {
        let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mut changed = 0;
        for link in shortcuts::of_rustcord() {
            match shortcuts::set_icon(&link, &exe, icon.file.map(std::path::Path::new).unwrap_or(&exe), icon.shortcut_index()) {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(e) => {
                    log::warn!("app icon: a shortcut keeps its icon ({e})");
                    all = false;
                }
            }
        }
        if changed > 0 {
            log::info!("app icon: {} is on {changed} shortcuts now", icon.id);
            // The taskbar only looks at a pinned shortcut's icon again when told that icons changed.
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
        if started {
            CoUninitialize();
        }
    }
    all
}

#[cfg(windows)]
mod shortcuts {
    use std::path::{Path, PathBuf};
    use windows::core::{Interface, Result, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READWRITE};
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_UserPinned, IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT};

    /// The shortcuts named after RustCord where its installer and Windows
    /// ("Pin to taskbar") put them: your own ones, never another user's.
    pub(super) fn of_rustcord() -> Vec<PathBuf> {
        let folder = |id| {
            // SAFETY: the path Windows returns is read, then freed as documented.
            unsafe {
                let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
                let text = path.to_string().ok();
                CoTaskMemFree(Some(path.0.cast_const().cast()));
                text.map(PathBuf::from)
            }
        };
        let pinned = folder(&FOLDERID_UserPinned);
        [folder(&FOLDERID_Programs), folder(&FOLDERID_Desktop), pinned.as_ref().map(|p| p.join("TaskBar")), pinned.map(|p| p.join("StartMenu"))]
            .into_iter()
            .flatten()
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flat_map(|entries| entries.flatten())
            .map(|entry| entry.path())
            .filter(|path| {
                let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                name.starts_with("discord obsidian") && name.ends_with(".lnk")
            })
            .collect()
    }

    /// Gives the shortcut `link` icon `index` of the file `from`, if `exe` is
    /// what it starts. Whether it had another one; the rest of it stays as it is.
    pub(super) fn set_icon(link: &Path, exe: &Path, from: &Path, index: i32) -> Result<bool> {
        let text = |buf: &[u16]| PathBuf::from(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]));
        let same = |a: &Path, b: &Path| a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
        // SAFETY: plain COM calls with NUL-terminated strings and buffers of the lengths passed.
        unsafe {
            let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let file: IPersistFile = shortcut.cast()?;
            file.Load(&HSTRING::from(link.as_os_str()), STGM_READWRITE)?;
            let mut buf = [0u16; 1024];
            shortcut.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
            if !same(&text(&buf), exe) {
                return Ok(false);
            }
            let mut now = 0;
            buf = [0; 1024];
            shortcut.GetIconLocation(&mut buf, &mut now)?;
            if now == index && same(&text(&buf), from) {
                return Ok(false);
            }
            shortcut.SetIconLocation(&HSTRING::from(from.as_os_str()), index)?;
            file.Save(None, true)?;
            Ok(true)
        }
    }
}

#[cfg(target_os = "linux")]
fn show(icon: &'static AppIconSpec, changed_before: bool) -> bool {
    // (A Flatpak's icon comes with the Flatpak, and the desktop doesn't look in its folders.)
    if std::path::Path::new("/.flatpak-info").exists() {
        return true;
    }
    let Some(data) = directories::BaseDirs::new().map(|d| d.data_dir().to_path_buf()) else { return false };
    let picture = (!icon.is_default()).then_some(icon.bytes);
    match set_theme_icon(&data.join("icons").join("hicolor"), picture, changed_before) {
        Ok(false) => true,
        Ok(true) => {
            log::info!("app icon: {} is in the icon theme now", icon.id);
            // KDE's desktop keeps the icons it has loaded until this signal; the others see the folder's new time.
            let told = zbus::blocking::Connection::session().and_then(|bus| bus.emit_signal(None::<&str>, "/KIconLoader", "org.kde.KIconLoader", "iconChanged", &(0i32,)));
            if let Err(e) = told {
                log::info!("app icon: the desktop wasn't told ({e})");
            }
            true
        }
        Err(e) => {
            log::warn!("app icon: couldn't change it in the icon theme ({e})");
            false
        }
    }
}

/// Makes `picture` the icon `rustcord` of the icon theme folder `theme`, or
/// with none puts back what was there before (`changed_before`: it is there
/// already changed): install.sh's, one you put there yourself, or nothing, and
/// then another package's copy of the icon, elsewhere, is found again.
/// Whether anything changed.
#[cfg(any(target_os = "linux", test))]
fn set_theme_icon(theme: &std::path::Path, picture: Option<&[u8]>, changed_before: bool) -> std::io::Result<bool> {
    let dir = theme.join("256x256").join("apps");
    let (file, usual) = (dir.join("rustcord.png"), dir.join(".rustcord.png.usual"));
    match picture {
        Some(picture) => {
            if std::fs::read(&file).is_ok_and(|now| now == picture) {
                return Ok(false);
            }
            std::fs::create_dir_all(&dir)?;
            if !changed_before && file.exists() {
                std::fs::copy(&file, &usual)?;
            }
            // Beside it first, so that nobody ever reads half a picture.
            let new = dir.join(".rustcord.png.new");
            std::fs::write(&new, picture)?;
            std::fs::rename(&new, &file)?;
        }
        None if !changed_before => return Ok(false),
        None if usual.exists() => std::fs::rename(&usual, &file)?,
        None if file.exists() => std::fs::remove_file(&file)?,
        None => return Ok(false),
    }
    // The icon theme's rules: whoever changes an icon gives the theme's folder a new time.
    #[cfg(target_os = "linux")]
    std::fs::File::open(theme)?.set_modified(std::time::SystemTime::now())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_icon_theme_gets_the_picked_icon_and_loses_it_again() {
        let theme = std::env::temp_dir().join(format!("rustcord-icon-theme-{}", std::process::id()));
        let file = theme.join("256x256").join("apps").join("rustcord.png");
        let set = |picture: Option<&[u8]>, changed_before| super::set_theme_icon(&theme, picture, changed_before).expect("written");
        let now = || std::fs::read(&file).ok();
        assert!(!set(None, false), "nothing there, nothing to take away");
        assert!(set(Some(b"one"), false));
        assert!(!set(Some(b"one"), true), "already there");
        assert!(set(Some(b"two"), true));
        assert_eq!(now().as_deref(), Some(&b"two"[..]));
        assert!(set(None, true));
        assert_eq!(now(), None);
        // An icon that was there comes back, and isn't touched while the default one is picked.
        std::fs::write(&file, b"usual").expect("written");
        assert!(!set(None, false));
        assert!(set(Some(b"one"), false) && set(Some(b"two"), true) && set(None, true));
        assert_eq!(now().as_deref(), Some(&b"usual"[..]));
        assert!(set(Some(b"one"), false) && set(None, true));
        assert_eq!(now().as_deref(), Some(&b"usual"[..]));
        let _ = std::fs::remove_dir_all(&theme);
    }

    #[cfg(windows)]
    #[test]
    fn a_shortcut_of_rustcord_gets_the_picked_icon() {
        use windows::core::{Interface, HSTRING};
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        let dir = std::env::temp_dir().join(format!("rustcord-shortcut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let (link, exe) = (dir.join("RustCord.lnk"), std::env::current_exe().expect("this test"));
        // SAFETY: COM on this test's own thread, a shortcut in its own folder.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let made: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).expect("a shortcut");
            made.SetPath(&HSTRING::from(exe.as_os_str())).expect("a target");
            made.SetArguments(&HSTRING::from("--kept")).expect("arguments");
            made.cast::<IPersistFile>().expect("a file").Save(&HSTRING::from(link.as_os_str()), true).expect("saved");
        }
        let set = |exe: &std::path::Path, index| super::shortcuts::set_icon(&link, exe, exe, index).expect("read");
        let own = dir.join("own.ico");
        std::fs::write(&own, "").expect("written");
        assert!(super::shortcuts::set_icon(&link, &exe, &own, 0).expect("read"));
        assert!(!super::shortcuts::set_icon(&link, &exe, &own, 0).expect("read"), "already has it");
        assert!(set(&exe, -101));
        assert!(!set(&exe, -101), "already has it");
        assert!(set(&exe, 0));
        assert!(!set(&dir.join("another.exe"), -101), "not that program's shortcut");
        // SAFETY: as above.
        unsafe {
            let file: IPersistFile = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).expect("a shortcut");
            file.Load(&HSTRING::from(link.as_os_str()), Default::default()).expect("read");
            let mut buf = [0u16; 64];
            file.cast::<IShellLinkW>().expect("a shortcut").GetArguments(&mut buf).expect("arguments");
            assert!(String::from_utf16_lossy(&buf).starts_with("--kept"), "the rest of it stays");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
