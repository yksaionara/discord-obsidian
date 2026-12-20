//! What the computer plays: the song a browser tab or a music app hands the
//! system's media controls, read as it changes (nothing is polled):
//!
//! - Windows: the media sessions behind the volume pop-up
//!   (`GlobalSystemMediaTransportControlsSessionManager`), `windows.rs`.
//! - Linux: the MPRIS players on the session bus, `linux.rs`.
//! - macOS: Now Playing (MediaRemote), `macos.rs`.
//!
//! And the titles of the windows on screen (`window_titles`), which tell
//! which site a browser plays from where the system shows them.

use std::sync::{Arc, Mutex};

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(any(windows, target_os = "linux", target_os = "macos")), path = "none.rs")]
mod imp;

/// One player the system knows of (a browser, a music app) and what it plays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Player {
    /// Which player: Windows' AppUserModelID ("Chrome", "MSEdge"), the MPRIS
    /// bus name ("org.mpris.MediaPlayer2.firefox.instance_1_23"), the macOS
    /// bundle ID ("com.google.Chrome").
    pub id: String,
    /// A web browser (where web players such as SoundCloud's play).
    pub browser: bool,
    pub title: String,
    pub artist: String,
    /// The album, or the playlist it plays from; may be empty.
    pub album: String,
    pub playing: bool,
    /// How far in it was at `at_ms`, and how long it is, when the player says.
    pub position_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    /// When `position_ms` was true (Unix ms).
    pub at_ms: u64,
    /// The page it plays on, where the system is told (some MPRIS players).
    pub url: Option<String>,
}

impl Player {
    /// How far in it is at `now_ms` (Unix ms): the position it last gave,
    /// moved on while it plays.
    pub fn position_at(&self, now_ms: u64) -> Option<u64> {
        let ran = if self.playing { now_ms.saturating_sub(self.at_ms) } else { 0 };
        let at = self.position_ms?.saturating_add(ran);
        Some(self.duration_ms.filter(|d| *d > 0).map_or(at, |d| at.min(d)))
    }
}

/// A player's cover picture: its bytes, or where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cover {
    Bytes(Vec<u8>),
    /// An http(s) address, for the caller to fetch.
    Url(String),
}

/// The biggest cover read (they're small pictures).
pub const MAX_COVER: usize = 4 * 1024 * 1024;

/// Listens to the system's players until dropped.
pub struct Watcher {
    _imp: imp::Watcher,
    notify: Arc<Notify>,
}

impl Watcher {
    /// Starts listening. `changed` is called (on a thread of the watcher's)
    /// each time what `players` gives has changed. None where the system has
    /// no such service (or it couldn't be reached).
    pub fn start(changed: impl Fn() + Send + Sync + 'static) -> Option<Watcher> {
        let notify = Arc::new(Notify { players: Mutex::default(), changed: Box::new(changed) });
        let imp = imp::Watcher::start(notify.clone())?;
        Some(Watcher { _imp: imp, notify })
    }

    /// The players as last read.
    pub fn players(&self) -> Vec<Player> {
        self.notify.players.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The cover `player` (a `Player::id`) shows now; may wait on the
    /// player, so not on a thread that mustn't wait.
    pub fn cover(&self, player: &str) -> Option<Cover> {
        self._imp.cover(player)
    }
}

/// What a backend hands its readings to.
pub(crate) struct Notify {
    players: Mutex<Vec<Player>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

impl Notify {
    /// The players as just read: kept, and `changed` called, if they differ.
    pub(crate) fn set(&self, players: Vec<Player>) {
        let differ = {
            let mut now = self.players.lock().unwrap_or_else(|e| e.into_inner());
            let differ = !same(&now, &players, now_ms());
            if differ {
                *now = players;
            }
            differ
        };
        if differ {
            (self.changed)();
        }
    }
}

/// Whether two readings say the same at `now_ms`: a player read again with
/// a new `at_ms` but at the same place in its track (after a volume change,
/// say) is no change.
fn same(a: &[Player], b: &[Player], now_ms: u64) -> bool {
    let bare = |p: &Player| Player { position_ms: None, at_ms: 0, ..p.clone() };
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            bare(a) == bare(b)
                && match (a.position_at(now_ms), b.position_at(now_ms)) {
                    (Some(x), Some(y)) => x.abs_diff(y) < 1500,
                    (x, y) => x == y,
                }
        })
}

/// The titles of the windows on screen, where the system shows them (a
/// browser's is its tab's: "<title> by <artist> - Google Chrome").
pub fn window_titles() -> Vec<String> {
    imp::window_titles()
}

/// Whether a player (a `Player::id`) is a web browser.
pub fn is_browser(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    // Names no other app's ID carries.
    const NAMES: [&str; 18] = [
        "chrome", "chromium", "msedge", "edgemac", "brave", "opera", "vivaldi", "firefox", "librewolf", "waterfox", "floorp", "thorium", "yandex", "safari", "webkit",
        "epiphany", "falkon", "browser",
    ];
    // Short ones, only as a whole word ("org.mpris.MediaPlayer2.edge.instance1").
    const WORDS: [&str; 3] = ["edge", "arc", "zen"];
    // Firefox's AppUserModelID on Windows is a hash of where it's installed:
    // 16 hex digits.
    let mozilla = id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit());
    mozilla || NAMES.iter().any(|n| id.contains(n)) || id.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| WORDS.contains(&w))
}

/// Unix ms now.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsers_are_told_apart_from_music_apps() {
        for id in [
            "Chrome",
            "MSEdge",
            "Chrome._crx_abcdef",
            "308046B0AF4A39CB",
            "org.mpris.MediaPlayer2.chromium.instance1234",
            "org.mpris.MediaPlayer2.firefox.instance_1_23",
            "org.mpris.MediaPlayer2.plasma-browser-integration",
            "org.mpris.MediaPlayer2.edge.instance5",
            "com.google.Chrome",
            "com.apple.Safari",
            "org.mozilla.firefox",
            "company.thebrowser.Browser",
            "app.zen-browser.zen",
        ] {
            assert!(is_browser(id), "{id}");
        }
        for id in ["Spotify.exe", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", "org.mpris.MediaPlayer2.spotify", "com.apple.Music", "org.mpris.MediaPlayer2.vlc", "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"] {
            assert!(!is_browser(id), "{id}");
        }
    }

    #[test]
    fn the_position_moves_on_while_playing() {
        let mut p = Player { position_ms: Some(10_000), duration_ms: Some(60_000), at_ms: 1_000, playing: true, ..Default::default() };
        assert_eq!(p.position_at(4_000), Some(13_000));
        assert_eq!(p.position_at(900_000), Some(60_000), "never past the end");
        p.playing = false;
        assert_eq!(p.position_at(4_000), Some(10_000));
        p.position_ms = None;
        assert_eq!(p.position_at(4_000), None);
    }

    #[test]
    fn a_player_read_again_at_the_same_place_is_no_change() {
        let p = Player { title: "A".into(), position_ms: Some(10_000), duration_ms: Some(60_000), at_ms: 1_000, playing: true, ..Default::default() };
        let one = std::slice::from_ref(&p);
        assert!(same(one, &[Player { position_ms: Some(13_000), at_ms: 4_000, ..p.clone() }], 5_000), "playing on");
        let paused = Player { playing: false, ..p.clone() };
        assert!(same(std::slice::from_ref(&paused), &[Player { at_ms: 9_000, ..paused.clone() }], 9_000), "paused, read again");
        assert!(!same(one, &[Player { position_ms: Some(40_000), ..p.clone() }], 5_000), "a seek");
        assert!(!same(one, &[Player { title: "B".into(), ..p.clone() }], 5_000));
        assert!(!same(one, &[], 5_000));
    }
}
