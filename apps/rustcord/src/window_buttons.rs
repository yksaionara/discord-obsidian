//! Whether RustCord's title bar has its own Minimize, Maximize and Close.
//!
//! On Linux the window has no frame of the desktop's (see main.rs), so the
//! buttons are RustCord's. A tiling window manager (i3, sway, Hyprland and
//! the like) arranges windows itself: there is nothing to minimize or
//! maximize, and its own windows carry no such buttons, so RustCord leaves
//! them out there. Settings → System → Show Window Buttons decides instead
//! once switched (`LocalPrefs::window_buttons`).
//!
//! The window manager is found once, from the environment the session
//! started with, then (X11, XWayland included) from the window manager's own
//! name on the root window.

#[cfg(any(target_os = "linux", test))]
use std::ffi::OsString;

/// Whether the buttons show, given the saved choice (None: not chosen).
/// Always true off Linux: Windows' title bar setting and macOS' traffic
/// lights are handled where the buttons are drawn.
pub fn shown(choice: Option<bool>) -> bool {
    choice.unwrap_or_else(|| !cfg!(target_os = "linux") || !tiling_window_manager())
}

/// A tiling window manager arranges RustCord's window (Linux; asked once).
pub fn tiling_window_manager() -> bool {
    #[cfg(target_os = "linux")]
    {
        static TILING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *TILING.get_or_init(|| {
            let tiling = match from_environment(|key| std::env::var_os(key)) {
                Some(tiling) => tiling,
                None => x11_window_manager().is_some_and(|name| is_tiling(&name)),
            };
            log::info!("window: {} window manager", if tiling { "a tiling" } else { "a stacking" });
            tiling
        })
    }
    #[cfg(not(target_os = "linux"))]
    false
}

/// What the session's environment says: Some(true) for a tiling window
/// manager, Some(false) for a desktop that isn't one, None when it names
/// neither.
#[cfg(any(target_os = "linux", test))]
fn from_environment(var: impl Fn(&str) -> Option<OsString>) -> Option<bool> {
    // Set by the window manager for the programs it starts.
    if ["HYPRLAND_INSTANCE_SIGNATURE", "SWAYSOCK", "I3SOCK", "NIRI_SOCKET"].iter().any(|key| var(key).is_some_and(|v| !v.is_empty())) {
        return Some(true);
    }
    let mut named = false;
    for key in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "DESKTOP_SESSION"] {
        let Some(value) = var(key) else { continue };
        let value = value.to_string_lossy().to_lowercase();
        // A list ("ubuntu:GNOME"), a session file's path, or "none+i3".
        for name in value.split([':', '+']).map(|part| part.rsplit('/').next().unwrap_or(part).trim()) {
            if name.is_empty() || name == "none" || name == "default" {
                continue;
            }
            if is_tiling(name) {
                return Some(true);
            }
            named = true;
        }
    }
    named.then_some(false)
}

/// Window managers that tile, by the names their sessions and their root
/// windows give (lowercase or not).
#[cfg(any(target_os = "linux", test))]
fn is_tiling(name: &str) -> bool {
    const TILING: &[&str] = &[
        "hyprland",
        "sway",
        "i3",
        "i3-with-shmlog",
        "niri",
        "river",
        "dwl",
        "bspwm",
        "dwm",
        "awesome",
        "xmonad",
        "qtile",
        "herbstluftwm",
        "leftwm",
        "spectrwm",
        "ratpoison",
        "stumpwm",
        "notion",
        "exwm",
        "wmii",
    ];
    let name = name.trim().to_lowercase();
    TILING.contains(&name.as_str())
}

/// The X11 window manager's name (`_NET_WM_NAME` of the window that
/// `_NET_SUPPORTING_WM_CHECK` names), as EWMH has every window manager
/// publish it.
#[cfg(target_os = "linux")]
fn x11_window_manager() -> Option<String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let atom = |name: &[u8]| conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom);
    let (check, wm_name, utf8) = (atom(b"_NET_SUPPORTING_WM_CHECK")?, atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
    let wm = conn.get_property(false, root, check, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?.value32()?.next()?;
    let name = conn.get_property(false, wm, wm_name, utf8, 0, 64).ok()?.reply().ok()?;
    String::from_utf8(name.value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| OsString::from(v))
    }

    #[test]
    fn tiling_window_managers_are_told_apart_from_desktops() {
        assert_eq!(from_environment(env(&[("SWAYSOCK", "/run/user/1000/sway-ipc.sock")])), Some(true));
        assert_eq!(from_environment(env(&[("XDG_CURRENT_DESKTOP", "Hyprland")])), Some(true));
        assert_eq!(from_environment(env(&[("DESKTOP_SESSION", "/usr/share/xsessions/bspwm")])), Some(true));
        assert_eq!(from_environment(env(&[("XDG_SESSION_DESKTOP", "none+i3")])), Some(true));
        assert_eq!(from_environment(env(&[("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")])), Some(false));
        assert_eq!(from_environment(env(&[("XDG_CURRENT_DESKTOP", "KDE"), ("DESKTOP_SESSION", "plasma")])), Some(false));
        // Nothing to go by: the X11 window manager's name decides.
        assert_eq!(from_environment(env(&[("SWAYSOCK", "")])), None);
        assert_eq!(from_environment(env(&[])), None);
        assert!(!is_tiling("LG3D") && is_tiling("dwm") && is_tiling("Qtile"));
    }

    #[test]
    fn a_choice_wins_over_the_window_manager() {
        assert!(shown(Some(true)));
        assert!(!shown(Some(false)));
        if !cfg!(target_os = "linux") {
            assert!(shown(None));
        }
    }
}
