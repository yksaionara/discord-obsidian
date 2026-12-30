//! Which installed game a program belongs to, so a share can follow it when a launcher closes
//! and the game opens its own window (League of Legends' launcher to its client, #711).

/// The installed game a program belongs to, as far as its folder tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Game {
    folder: String,
    /// A library (Steam, Riot…) made the folder for this game: nothing else is in it.
    library: bool,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl Game {
    pub fn is_none(&self) -> bool {
        self.folder.is_empty()
    }
    /// Whether nothing but this game lies where both programs do.
    pub fn sure(&self, other: &Self) -> bool {
        self.library && other.library && self.folder == other.folder
    }
    /// Whether both may belong to one game: they share its folder, or the folder of one (the
    /// launcher) holds the other's. Outside a library that folder can hold other programs too.
    pub fn may_be(&self, other: &Self) -> bool {
        let inside = |outer: &str, inner: &str| {
            inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        !self.is_none()
            && !other.is_none()
            && (inside(&self.folder, &other.folder) || inside(&other.folder, &self.folder))
    }
}

/// The game of a program's path, or `None` when its folder says nothing.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn game_key(path: &str) -> Option<Game> {
    /// Folders whose next folder is a game's own.
    const MARKERS: &[&str] = &[
        "/steamapps/common/",
        "/epic games/",
        "/riot games/",
        "/xboxgames/",
        "/gog galaxy/games/",
        "/ubisoft game launcher/games/",
        "/ea games/",
        "/origin games/",
        "/hoyoplay/games/",
        "/wargaming.net/",
        "/lutris/",
        "/itch/apps/",
        ANYONES,
    ];
    /// This one people make themselves, and put anything into.
    const ANYONES: &str = "/games/";
    let form = path.to_lowercase().replace('\\', "/");
    let (folder, program) = form.rsplit_once('/')?;
    // (Java runs anything: its folder says nothing about the game.)
    if matches!(program, "" | "java.exe" | "javaw.exe") {
        return None;
    }
    for marker in MARKERS {
        if let Some(at) = form.find(marker) {
            let rest = &form[at + marker.len()..];
            if let Some(end) = rest.find('/').filter(|end| *end > 0) {
                return Some(Game {
                    folder: form[..at + marker.len() + end].to_string(),
                    library: *marker != ANYONES,
                });
            }
        }
    }
    (!everyones(folder)).then(|| Game {
        folder: folder.to_string(),
        library: false,
    })
}

/// Whether unrelated programs lie side by side in `folder`.
fn everyones(folder: &str) -> bool {
    const NAMES: &[&str] = &[
        "desktop",
        "downloads",
        "documents",
        "program files",
        "program files (x86)",
        "programs",
        "temp",
        "games",
    ];
    // (Without a slash: a drive's own folder.)
    folder.contains(":/windows/")
        || folder.ends_with(":/windows")
        || folder
            .rsplit_once('/')
            .is_none_or(|(_, name)| NAMES.contains(&name))
}

#[cfg(test)]
mod tests {
    use super::game_key;

    #[test]
    fn a_launcher_and_its_game_share_a_folder() {
        let launcher = game_key(r"C:\Riot Games\League of Legends\LeagueClientUx.exe").unwrap();
        let game = game_key(r"C:\Riot Games\League of Legends\Game\League of Legends.exe").unwrap();
        assert_eq!(launcher.folder, "c:/riot games/league of legends");
        assert_eq!(launcher, game);
        let other = game_key(r"C:\Riot Games\VALORANT\live\VALORANT.exe").unwrap();
        assert!(launcher.sure(&game) && !launcher.sure(&other) && !launcher.may_be(&other));
        // Outside a library: the game lies in the launcher's folder.
        let launcher = game_key(r"D:\League of Legends\LeagueClientUx.exe").unwrap();
        let game = game_key(r"D:\League of Legends\Game\League of Legends.exe").unwrap();
        assert!(launcher.may_be(&game) && game.may_be(&launcher));
        // (Which any program there could: see `started_together`.)
        assert!(!launcher.sure(&game) && !launcher.sure(&launcher));
        let other = game_key(r"D:\League of Legends PBE\LeagueClientUx.exe").unwrap();
        assert!(!launcher.may_be(&other));
        let none = super::Game::default();
        assert!(!launcher.may_be(&none) && !none.may_be(&none));
    }

    #[test]
    fn a_game_in_a_library_keeps_its_own_folder() {
        let game = game_key(r"D:\SteamLibrary\steamapps\common\Some Game\bin\game.exe").unwrap();
        assert_eq!(game.folder, "d:/steamlibrary/steamapps/common/some game");
        assert!(game.library);
        assert_ne!(
            game_key(r"D:\SteamLibrary\steamapps\common\Other Game\game.exe"),
            Some(game)
        );
        let elsewhere = game_key("/opt/elsewhere/game.exe").unwrap();
        assert_eq!((elsewhere.folder.as_str(), elsewhere.library), ("/opt/elsewhere", false));
        // A folder called Games holds whatever its owner puts there.
        let own = game_key(r"D:\Games\Portable\game.exe").unwrap();
        assert_eq!((own.folder.as_str(), own.library), ("d:/games/portable", false));
        assert_eq!(game_key("game.exe"), None);
    }

    #[test]
    fn programs_that_only_lie_side_by_side_are_no_game() {
        for path in [
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\explorer.exe",
            r"C:\Users\me\Downloads\game.exe",
            r"C:\Users\me\Desktop\game.exe",
            r"D:\game.exe",
            r"D:\Games\game.exe",
            r"C:\Program Files\Java\jre-21\bin\javaw.exe",
        ] {
            assert_eq!(game_key(path), None, "{path}");
        }
    }
}
