//! Which app in front is a game, on every system: Registered Games and the
//! game detected now decide first, then where the program is installed,
//! its name, and whether its window fills the screen without a frame.

/// Which programs are games for the overlay, from Registered Games and game
/// detection (file names, lower case, as `games.rs` names them).
#[derive(Default, PartialEq)]
pub struct Rules {
    /// Games: the ones registered and the one detected now.
    pub games: Vec<String>,
    /// Games the overlay is off for ("Overlay: Off"), or not detected at all.
    pub off: Vec<String>,
}

impl Rules {
    /// What the rules say about a program: a game, not one, or no rule.
    pub fn say(&self, exe: &str) -> Option<bool> {
        if self.off.iter().any(|g| g == exe) {
            Some(false)
        } else if self.games.iter().any(|g| g == exe) {
            Some(true)
        } else {
            None
        }
    }
}

/// A program's file name from its path (lower case, `\` or `/` between folders).
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Apps that are no games, even fullscreen: browsers, editors, players,
/// chat, game launchers and the desktop's own (file names without ".exe").
const NOT_GAMES: &[&str] = &[
    // Windows
    "explorer",
    "discord",
    "discordptb",
    "discordcanary",
    "chrome",
    "msedge",
    "firefox",
    "brave",
    "opera",
    "opera_gx",
    "vivaldi",
    "arc",
    "code",
    "devenv",
    "cursor",
    "telegram",
    "whatsapp",
    "slack",
    "teams",
    "ms-teams",
    "zoom",
    "spotify",
    "vlc",
    "mpv",
    "mpc-hc64",
    "mpc-be64",
    "potplayermini64",
    "wmplayer",
    "powerpnt",
    "obs64",
    "steam",
    "steamwebhelper",
    "epicgameslauncher",
    "riotclientux",
    "battle.net",
    "galaxyclient",
    "upc",
    "eadesktop",
    "taskmgr",
    "cmd",
    "powershell",
    "pwsh",
    "windowsterminal",
    "applicationframehost",
    "lockapp",
    // (Wallpapers and desktop widgets: Steam's folder is a game's, and a
    // right click on the desktop brings them to the front.)
    "wallpaper32",
    "wallpaper64",
    "wallpaperservice32",
    "lively",
    "rainmeter",
    "snippingtool",
    "nvidia overlay",
    // Linux
    "chromium",
    "chromium-browser",
    "google-chrome",
    "brave-browser",
    "vivaldi-bin",
    "electron",
    "vesktop",
    "obs",
    "totem",
    "celluloid",
    "lutris",
    "heroic",
    "gnome-shell",
    "plasmashell",
    "kwin_x11",
    "kwin_wayland",
    "xfce4-panel",
    "nautilus",
    "dolphin",
    "konsole",
    "gnome-terminal-server",
    "alacritty",
    "kitty",
    "wezterm-gui",
    "libreoffice",
    "soffice.bin",
    // macOS
    "finder",
    "safari",
    "google chrome",
    "microsoft edge",
    "terminal",
    "iterm2",
    "steam_osx",
    "zoom.us",
    "iina",
    "quicktime player",
    "keynote",
    "loginwindow",
];

/// Folders games are installed in (lower case, `/` between folders).
const GAME_FOLDERS: &[&str] = &[
    "/steamapps/",
    "/epic games/",
    "/riot games/",
    "/xboxgames/",
    "/gog galaxy/games/",
    "/ubisoft game launcher/games/",
    "/ea games/",
    "/origin games/",
    "/roblox/versions/",
    "/bloxstrap/versions/",
    "/.minecraft/",
    "/hoyoplay/games/",
    "/wargaming.net/",
    "/games/",
    // Linux launchers' own folders.
    "/lutris/",
    "/itch/apps/",
];

/// Games known by their program (file names without ".exe").
const GAME_EXES: &[&str] =
    &["javaw", "robloxplayerbeta", "geometrydash", "cs2", "dota2", "osu!", "minecraft.windows", "gta5", "r5apex", "eldenring", "overwatch", "hl2", "tf_win64", "hl2_linux", "tf_linux64"];

/// Apps that are never games: the ones in [`NOT_GAMES`] and Windows' own
/// programs (menus, search and the like are hosted in windows that fill the
/// screen). `path`: lower case, `/` between folders.
fn no_game(path: Option<&str>) -> bool {
    let exe = path.map(file_name).unwrap_or("");
    path.and_then(|p| p.get(1..)).is_some_and(|p| p.starts_with(":/windows/")) || NOT_GAMES.contains(&exe.strip_suffix(".exe").unwrap_or(exe))
}

/// Whether the app in front is a game, from its program's path (lower
/// case; `None` when the system won't say, as for some anti-cheat protected
/// games) and whether its window fills the screen without a frame.
pub fn classify(path: Option<&str>, fills_screen: bool) -> bool {
    let form = path.map(|p| p.to_lowercase().replace('\\', "/"));
    let exe = form.as_deref().map(file_name).unwrap_or("");
    let bare = exe.strip_suffix(".exe").unwrap_or(exe);
    if no_game(form.as_deref()) {
        return false;
    }
    form.as_deref().is_some_and(|p| GAME_FOLDERS.iter().any(|d| p.contains(d))) || GAME_EXES.contains(&bare) || fills_screen
}

/// Whether a program is a game for certain, so that a share of its window may
/// go on in the window it opens next (another app's could be another
/// document): one the person registered or RustCord detects (`listed`), a
/// game engine's window (`engine`), or a game's folder or program. Java runs
/// anything: Minecraft is known by its window.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn surely(path: Option<&str>, listed: bool, engine: bool) -> bool {
    let form = path.map(|p| p.to_lowercase().replace('\\', "/"));
    let java = form.as_deref().map(file_name).is_some_and(|exe| matches!(exe, "javaw.exe" | "java.exe"));
    !no_game(form.as_deref()) && (listed || engine || (!java && classify(path, false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_are_told_from_other_apps() {
        assert!(!classify(Some(r"c:\program files\google\chrome\application\chrome.exe"), true));
        assert!(!classify(Some(r"c:\program files (x86)\steam\steam.exe"), true));
        assert!(!classify(Some(r"c:\windows\notepad.exe"), false));
        // A right click on the desktop, with an animated wallpaper or without.
        assert!(!classify(Some(r"C:\Windows\SystemApps\ShellExperienceHost_cw5n1h2txyewy\ShellExperienceHost.exe"), true));
        assert!(!classify(Some(r"d:\steamlibrary\steamapps\common\wallpaper_engine\wallpaper64.exe"), true));
        assert!(classify(Some(r"d:\steamlibrary\steamapps\common\game\game.exe"), false));
        assert!(classify(Some(r"d:\games\mygame\game.exe"), false));
        assert!(classify(Some(r"c:\users\u\appdata\local\roblox\versions\v1\robloxplayerbeta.exe"), false));
        // Linux and macOS paths.
        assert!(classify(Some("/home/u/.local/share/steam/steamapps/common/game/game.x86_64"), false));
        assert!(!classify(Some("/usr/lib/firefox/firefox"), true));
        assert!(!classify(Some("/applications/safari.app/contents/macos/safari"), true));
        // Anti-cheat protected: only a window filling the screen tells.
        assert!(classify(None, true));
        assert!(!classify(None, false));
    }

    #[test]
    fn a_share_follows_what_is_a_game_for_certain() {
        assert!(surely(Some(r"d:\steamlibrary\steamapps\common\game\game.exe"), false, false));
        assert!(surely(Some(r"d:\elsewhere\game.exe"), true, false));
        // Java: a game by its window only.
        assert!(surely(Some(r"c:\java\bin\javaw.exe"), false, true));
        assert!(!surely(Some(r"c:\java\bin\javaw.exe"), false, false));
        // Never a browser, an editor or Windows' own, whatever says so.
        assert!(!surely(Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), true, true));
        assert!(!surely(Some(r"C:\Windows\System32\notepad.exe"), true, false));
        assert!(!surely(Some(r"d:\elsewhere\app.exe"), false, false));
        assert!(!surely(None, false, false));
    }

    #[test]
    fn registered_games_decide_first() {
        let rules = Rules { games: vec!["mygame.exe".into()], off: vec!["noisy.exe".into()] };
        assert_eq!(rules.say("mygame.exe"), Some(true));
        // "Overlay: Off" wins over everything else.
        assert_eq!(rules.say("noisy.exe"), Some(false));
        assert_eq!(rules.say("notepad.exe"), None);
    }
}
