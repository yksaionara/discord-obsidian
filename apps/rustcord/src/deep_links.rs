//! `discord://` links: what a browser hands to the system when "Open
//! Discord" on an invite's page is clicked. With the switch in Settings →
//! System on, the system hands them to RustCord, where an invite opens its
//! window (nothing is joined without a click there) and a link to a channel,
//! a message, a profile or an event goes there. Off, whatever the system did
//! with them before is put back.
//!
//! On Windows and Linux a link starts RustCord again (`--url -- <link>`);
//! that launch leaves the link in a file in RustCord's settings folder and
//! has the running RustCord show its window. macOS sends it to the running
//! app itself.

use std::path::PathBuf;
use std::time::Duration;

/// What the system starts RustCord with for a link, before the link.
const FOR_LINK: &str = "--url";

/// How long a link waits for the RustCord it was left for.
const FRESH: Duration = Duration::from_secs(60);

fn made_for_link() -> bool {
    std::env::args().nth(1).is_some_and(|a| a == FOR_LINK)
}

/// Whether this launch was given `flag`. A launch made for a link has none:
/// a link comes from a web page, and nothing in it may give RustCord orders
/// (`discord://x" --logout-all "`).
pub fn flag(flag: &str) -> bool {
    !made_for_link() && std::env::args().any(|a| a == flag)
}

/// The link this launch was made for, as the web address RustCord follows.
/// Some(None): one RustCord doesn't know (its window is shown all the same).
pub fn of_this_launch() -> Option<Option<String>> {
    made_for_link().then(|| std::env::args().skip(2).find(|a| a != "--").and_then(|a| web_link(&a)))
}

/// `discord://-/invite/abc` → `https://discord.com/invite/abc`, for the places
/// RustCord can show; None for anything else.
pub fn web_link(link: &str) -> Option<String> {
    let link = link.trim();
    if link.len() > 512 {
        return None;
    }
    let u = url::Url::parse(link).ok()?;
    if u.scheme() != "discord" {
        return None;
    }
    // (`discord://-/…` and `discord:///…` are Discord's own; some sites
    // write the host out.)
    if !matches!(u.host_str(), None | Some("" | "-" | "discord.com" | "discordapp.com")) {
        return None;
    }
    let query = u.query().map(|q| format!("?{q}")).unwrap_or_default();
    let web = format!("https://discord.com/{}{query}", u.path().trim_matches('/'));
    crate::ui::leaving::in_app(&web).map(|_| web)
}

fn file() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("open-link.txt"))
}

/// Leaves `link` for the RustCord that runs, or for this one once it does.
pub fn leave(link: &str) {
    if let Some(file) = file() {
        if let Err(e) = std::fs::write(file, link) {
            log::warn!("links: couldn't pass a link on ({e})");
        }
    }
}

/// Whether macOS handed a link to this RustCord, whose window may have been
/// in front all along.
pub fn waiting() -> bool {
    #[cfg(target_os = "macos")]
    return mac::waiting();
    #[cfg(not(target_os = "macos"))]
    false
}

/// The link that was left, once. An old one (its RustCord never came to
/// it) is thrown away.
pub fn take() -> Option<String> {
    #[cfg(target_os = "macos")]
    if let Some(link) = mac::take() {
        return web_link(&link);
    }
    let file = file()?;
    let left = std::fs::metadata(&file).ok()?.modified().ok()?;
    let link = std::fs::read_to_string(&file);
    let _ = std::fs::remove_file(&file);
    let fresh = left.elapsed().is_ok_and(|age| age < FRESH);
    // (Checked again: the file is only text in a folder.)
    link.ok().filter(|link| fresh && crate::ui::leaving::in_app(link).is_some())
}

/// Whether this RustCord can ask the system for the links at all.
pub fn available() -> bool {
    #[cfg(target_os = "macos")]
    return mac::bundle().is_some();
    #[cfg(not(target_os = "macos"))]
    // (A Flatpak can't say so for itself: its own app file does.)
    return cfg!(any(windows, target_os = "linux")) && !std::path::Path::new("/.flatpak-info").exists();
}

/// Has the system hand the links to this RustCord, or no longer. `before`
/// is what opened them until then. Whether the system took it.
pub fn set(on: bool, before: &mut Option<String>) -> bool {
    #[cfg(windows)]
    let done = win::set(on, before);
    #[cfg(target_os = "linux")]
    let done = linux::set(on, before);
    #[cfg(target_os = "macos")]
    let done = mac::set(on, before);
    match done {
        true => log::info!("links: discord:// links {}", if on { "open in Discord Obsidian" } else { "no longer open in Discord Obsidian" }),
        false => log::warn!("links: the system didn't take the change for discord:// links"),
    }
    done
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

    const KEY: &str = "Software\\Classes\\discord";
    const COMMAND: &str = "Software\\Classes\\discord\\shell\\open\\command";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn command() -> Option<String> {
        let key = wide(COMMAND);
        let mut buf = vec![0u16; 2048];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: a NUL-terminated name; the buffer and its size in bytes.
        let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), std::ptr::null(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut bytes) };
        let len = buf.iter().position(|&c| c == 0)?;
        (read == 0 && len > 0).then(|| String::from_utf16_lossy(&buf[..len]))
    }

    fn write(key: &str, name: Option<&str>, value: &str) -> bool {
        let (key, name, value) = (wide(key), name.map(wide), wide(value));
        let name = name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
        // SAFETY: NUL-terminated names; `value` is a NUL-terminated string
        // of `len * 2` bytes, as REG_SZ wants.
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name, REG_SZ, value.as_ptr().cast(), (value.len() * 2) as u32) == 0 }
    }

    pub fn set(on: bool, before: &mut Option<String>) -> bool {
        let Ok(exe) = std::env::current_exe() else { return false };
        let exe = exe.to_string_lossy().into_owned();
        let ours = format!("\"{exe}\" {} -- \"%1\"", super::FOR_LINK);
        let now = command();
        if on {
            if now.as_deref() == Some(ours.as_str()) {
                return true;
            }
            // (Another RustCord's, one that moved for instance, isn't worth going back to.)
            *before = now.filter(|c| !c.contains(super::FOR_LINK) || !c.to_lowercase().contains("rustcord"));
            return write(KEY, None, "URL:Discord Protocol") && write(KEY, Some("URL Protocol"), "") && write(&format!("{KEY}\\DefaultIcon"), None, &format!("\"{exe}\",0")) && write(COMMAND, None, &ours);
        }
        if now.is_some_and(|c| c != ours) {
            // Something else took the links meanwhile: they are its own.
            return true;
        }
        match before.take().filter(|c| program(c).is_some_and(|p| std::path::Path::new(p).exists())) {
            Some(command) => {
                let icon = program(&command).map(|p| format!("\"{p}\",-1")).unwrap_or_default();
                write(COMMAND, None, &command) && write(&format!("{KEY}\\DefaultIcon"), None, &icon)
            }
            None => {
                let key = wide(KEY);
                // SAFETY: a NUL-terminated name; the key is the one written above.
                unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) == 0 }
            }
        }
    }

    /// The program a command line starts.
    pub fn program(command: &str) -> Option<&str> {
        let command = command.trim_start();
        match command.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"').map(|(p, _)| p),
            None => command.split(' ').next().filter(|p| !p.is_empty()),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::PathBuf;

    const SCHEME: &str = "x-scheme-handler/discord";
    const ENTRY: &str = "rustcord-links.desktop";

    fn entry_file() -> Option<PathBuf> {
        Some(directories::BaseDirs::new()?.data_local_dir().join("applications").join(ENTRY))
    }

    fn xdg_mime(args: &[&str]) -> Option<String> {
        let out = crate::linux::desktop_command("xdg-mime").args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    pub fn set(on: bool, before: &mut Option<String>) -> bool {
        let Some(file) = entry_file() else { return false };
        if on {
            let Ok(exe) = std::env::current_exe() else { return false };
            // (An AppImage's program is only there while it runs.)
            let exe = std::env::var_os("APPIMAGE").map_or(exe, PathBuf::from);
            let now = xdg_mime(&["query", "default", SCHEME]).filter(|d| !d.is_empty() && d != ENTRY);
            if now.is_some() {
                *before = now;
            }
            let entry = format!(
                "[Desktop Entry]\nType=Application\nName=Discord Obsidian\nExec={} {} -- %u\nIcon=rustcord\nTerminal=false\nNoDisplay=true\nMimeType={SCHEME};\n",
                crate::autostart::exec_word(&exe.to_string_lossy()),
                super::FOR_LINK
            );
            let written = file.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(&file, entry).is_ok();
            return written && xdg_mime(&["default", ENTRY, SCHEME]).is_some();
        }
        if let Some(before) = before.take() {
            let _ = xdg_mime(&["default", &before, SCHEME]);
        }
        match std::fs::remove_file(file) {
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            Ok(()) => true,
        }
    }
}

/// Untried on a real Mac.
#[cfg(target_os = "macos")]
pub mod mac {
    use objc2::rc::Retained;
    use objc2::{define_class, msg_send, sel, AnyThread};
    use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSBundle, NSObject, NSString};
    use std::sync::{Mutex, OnceLock};

    static LEFT: Mutex<Option<String>> = Mutex::new(None);
    static UI: OnceLock<eframe::egui::Context> = OnceLock::new();

    /// `kInternetEventClass` and `kAEGetURL`, both 'GURL'; `keyDirectObject`, '----'.
    const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
    const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        // (NSString is CFString's twin: a pointer to one is a pointer to the other.)
        fn LSSetDefaultHandlerForURLScheme(scheme: *const NSString, bundle: *const NSString) -> i32;
        fn LSCopyDefaultHandlerForURLScheme(scheme: *const NSString) -> *mut NSString;
    }

    define_class!(
        // SAFETY: NSObject may be subclassed, and `LinkListener` has no Drop.
        #[unsafe(super(NSObject))]
        #[name = "RustCordLinkListener"]
        struct LinkListener;

        impl LinkListener {
            #[unsafe(method(openLink:withReply:))]
            fn open_link(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
                // SAFETY: an AEKeyword is a u32; the answer is a descriptor or nil.
                let direct: Option<Retained<NSAppleEventDescriptor>> = unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
                let link = direct.and_then(|d| d.stringValue()).map(|s| s.to_string());
                if let (Some(link), Ok(mut left)) = (link, LEFT.lock()) {
                    *left = Some(link);
                    drop(left);
                    if let Some(ui) = UI.get() {
                        ui.send_viewport_cmd(eframe::egui::ViewportCommand::Focus);
                        ui.request_repaint();
                    }
                }
            }
        }
    );

    /// Before the window opens: macOS sends the link RustCord was started
    /// for as soon as the app runs.
    pub fn listen() {
        let listener: Retained<LinkListener> = unsafe { msg_send![LinkListener::alloc(), init] };
        let events = NSAppleEventManager::sharedAppleEventManager();
        // SAFETY: the method takes the two descriptors AppKit passes, and
        // the listener stays for as long as RustCord runs.
        let _: () = unsafe { msg_send![&*events, setEventHandler: &*listener, andSelector: sel!(openLink:withReply:), forEventClass: GET_URL, andEventID: GET_URL] };
        std::mem::forget(listener);
    }

    pub fn wake(ui: &eframe::egui::Context) {
        let _ = UI.set(ui.clone());
    }

    pub fn take() -> Option<String> {
        LEFT.lock().ok()?.take()
    }

    pub fn waiting() -> bool {
        LEFT.lock().is_ok_and(|left| left.is_some())
    }

    /// RustCord.app's identifier; None for a bare program.
    pub fn bundle() -> Option<Retained<NSString>> {
        NSBundle::mainBundle().bundleIdentifier()
    }

    pub fn set(on: bool, before: &mut Option<String>) -> bool {
        let scheme = NSString::from_str("discord");
        let Some(own) = bundle() else { return false };
        let to = if on {
            // SAFETY: a valid string; the copy it returns is RustCord's to release.
            let now = unsafe { Retained::from_raw(LSCopyDefaultHandlerForURLScheme(&*scheme)) }.map(|b| b.to_string());
            if let Some(now) = now.filter(|b| !b.eq_ignore_ascii_case(&own.to_string())) {
                *before = Some(now);
            }
            own
        } else {
            NSString::from_str(&before.take().unwrap_or_else(|| "com.hnc.Discord".into()))
        };
        // SAFETY: two valid strings.
        unsafe { LSSetDefaultHandlerForURLScheme(&*scheme, &*to) == 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_rustcord_can_show() {
        let to = |l: &str| web_link(l);
        assert_eq!(to("discord://-/invite/rustcord").as_deref(), Some("https://discord.com/invite/rustcord"));
        assert_eq!(to("discord:///invite/abc-DEF?event=5").as_deref(), Some("https://discord.com/invite/abc-DEF?event=5"));
        assert_eq!(to("discord://discord.com/channels/1/2/3/").as_deref(), Some("https://discord.com/channels/1/2/3"));
        assert_eq!(to("discord://-/users/5").as_deref(), Some("https://discord.com/users/5"));
        for no in ["https://discord.com/invite/abc", "discord://-/settings/account", "discord://evil.example/invite/abc", "discord://-/channels/x/y", "discord://", "", "--logout-all", "discord-1234://-/invite/abc"] {
            assert_eq!(to(no), None, "{no}");
        }
        assert_eq!(to(&format!("discord://-/invite/{}", "a".repeat(600))), None);
    }

    #[cfg(windows)]
    #[test]
    fn the_program_in_a_command() {
        assert_eq!(win::program(r#""C:\A b\Discord.exe" --url -- "%1""#), Some(r"C:\A b\Discord.exe"));
        assert_eq!(win::program(r"C:\D\Discord.exe %1"), Some(r"C:\D\Discord.exe"));
        assert_eq!(win::program(""), None);
    }
}
