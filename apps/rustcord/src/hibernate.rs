//! Game Mode and the tray's memory saving (Settings > System, both off until chosen).
//!
//! - Game Mode: while a game is open, RustCord's window is blank, or shows one chat as plain
//!   text (`ui/game_mode.rs`).
//! - Tray: [`TRAY_GRACE`] after RustCord is minimized or hidden, its pictures, GIFs and
//!   videos are let go.
//!
//! Either way nothing animates. Calls, messages, sounds, notifications and Rich Presence keep
//! running, and the next frame draws everything again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long after being minimized or hidden RustCord lets its pictures go, so that a quick
/// trip to the tray doesn't.
pub const TRAY_GRACE: Duration = Duration::from_secs(15);

/// Whether the ordinary interface is put away right now (read wherever something animates).
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub(crate) fn set_active(on: bool) {
    ACTIVE.store(on, Ordering::Relaxed);
}

/// What RustCord's window does while a game is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameMode {
    /// Nothing changes.
    #[default]
    Off,
    /// Blank while the game is in front.
    Blank,
    /// One chat as plain text until the game closes.
    Text,
}

/// Game Mode for one game, in place of the choice for every game.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForGame {
    /// Its program's file name, lower case ("mygame.exe").
    pub exe: String,
    pub name: String,
    pub mode: GameMode,
}

/// Game Mode for the game `exe`: its own choice, or the one for `every` game.
pub fn mode_for(exe: Option<&str>, own: &[ForGame], every: GameMode) -> GameMode {
    own.iter().find(|g| Some(g.exe.as_str()) == exe).map_or(every, |g| g.mode)
}

/// What RustCord's window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Full,
    Blank,
    Text,
}

/// The settings, and what is seen this frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Now {
    pub mode: GameMode,
    /// Pictures are let go in the tray.
    pub tray: bool,
    /// The window is minimized or hidden.
    pub minimized: bool,
    /// The game in front.
    pub game: Option<isize>,
}

/// What one look decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update {
    pub view: View,
    /// It was another view until now.
    pub changed: bool,
    /// When [`TRAY_GRACE`] ends, while it runs: a frame is due then.
    pub deadline: Option<Instant>,
}

#[derive(Default)]
pub struct State {
    view: View,
    tray_since: Option<Instant>,
    /// The game Game Mode is on for.
    game: Option<isize>,
    /// The game in front at the last look.
    front: Option<isize>,
    /// "Open RustCord" was clicked: the full window stays until a game comes to the front again.
    opened: bool,
}

impl State {
    pub fn view(&self) -> View {
        self.view
    }

    /// Show all of RustCord until a game comes to the front again.
    pub fn open(&mut self) {
        self.opened = true;
    }

    /// `running`: whether a game seen before is still open.
    pub fn update(&mut self, now: Now, running: impl Fn(isize) -> bool, at: Instant) -> Update {
        if now.game.is_some() && self.front.is_none() {
            self.opened = false;
        }
        self.front = now.game;
        let known = now.game.or_else(|| self.game.filter(|game| running(*game)));
        self.game = known.filter(|_| now.mode != GameMode::Off && !self.opened);
        let playing = match now.mode {
            GameMode::Off => View::Full,
            // (Blank only behind the game: RustCord or another app in front shows it again.)
            GameMode::Blank if self.game.is_some() && now.game.is_some() => View::Blank,
            GameMode::Text if self.game.is_some() => View::Text,
            GameMode::Blank | GameMode::Text => View::Full,
        };
        self.tray_since = (now.tray && now.minimized).then(|| self.tray_since.unwrap_or(at));
        let due = self.tray_since.map(|since| since + TRAY_GRACE);
        let view = if due.is_some_and(|due| at >= due) { View::Blank } else { playing };
        Update { view, changed: std::mem::replace(&mut self.view, view) != view, deadline: due.filter(|due| at < *due) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: Option<isize> = Some(7);

    #[test]
    fn a_games_own_choice_comes_first() {
        let own = [ForGame { exe: "chess.exe".into(), name: "Chess".into(), mode: GameMode::Off }];
        assert_eq!(mode_for(Some("chess.exe"), &own, GameMode::Blank), GameMode::Off);
        assert_eq!(mode_for(Some("shooter.exe"), &own, GameMode::Blank), GameMode::Blank);
        assert_eq!(mode_for(None, &own, GameMode::Text), GameMode::Text);
    }

    fn look(state: &mut State, mode: GameMode, game: Option<isize>, open: bool) -> View {
        state.update(Now { mode, game, ..Default::default() }, |_| open, Instant::now()).view
    }

    #[test]
    fn the_tray_lets_pictures_go_after_the_grace_period() {
        let start = Instant::now();
        let mut state = State::default();
        let tray = Now { tray: true, minimized: true, ..Default::default() };
        let secs = |s| start + Duration::from_secs(s);
        assert_eq!(state.update(tray, |_| false, start), Update { view: View::Full, changed: false, deadline: Some(start + TRAY_GRACE) });
        assert_eq!(state.update(tray, |_| false, secs(14)).view, View::Full);
        assert_eq!(state.update(tray, |_| false, secs(15)), Update { view: View::Blank, changed: true, deadline: None });
        assert!(!state.update(tray, |_| false, secs(16)).changed);
        // Shown again: everything is back at once, and the next trip waits again.
        assert_eq!(state.update(Now { minimized: false, ..tray }, |_| false, secs(17)), Update { view: View::Full, changed: true, deadline: None });
        assert_eq!(state.update(tray, |_| false, secs(30)).deadline, Some(secs(45)));
        // Off: never.
        assert_eq!(state.update(Now { tray: false, ..tray }, |_| false, secs(90)), Update { view: View::Full, changed: false, deadline: None });
    }

    #[test]
    fn blank_only_while_the_game_is_in_front() {
        let mut state = State::default();
        assert_eq!(look(&mut state, GameMode::Off, GAME, true), View::Full);
        assert_eq!(look(&mut state, GameMode::Blank, GAME, true), View::Blank);
        assert_eq!(look(&mut state, GameMode::Blank, None, true), View::Full);
        assert_eq!(look(&mut state, GameMode::Blank, GAME, true), View::Blank);
    }

    #[test]
    fn the_text_chat_stays_until_the_game_closes() {
        let mut state = State::default();
        assert_eq!(look(&mut state, GameMode::Text, None, true), View::Full, "no game yet");
        assert_eq!(look(&mut state, GameMode::Text, GAME, true), View::Text);
        assert_eq!(look(&mut state, GameMode::Text, None, true), View::Text, "typing in RustCord, the game still open");
        assert_eq!(look(&mut state, GameMode::Text, None, false), View::Full, "the game closed");
        assert_eq!(look(&mut state, GameMode::Text, None, true), View::Full, "and is forgotten");
    }

    #[test]
    fn opening_rustcord_lasts_until_the_game_is_back_in_front() {
        for mode in [GameMode::Text, GameMode::Blank] {
            let mut state = State::default();
            assert_ne!(look(&mut state, mode, GAME, true), View::Full);
            state.open();
            // (The click arrives before the system says the game left the front.)
            assert_eq!(look(&mut state, mode, GAME, true), View::Full);
            assert_eq!(look(&mut state, mode, None, true), View::Full);
            assert_ne!(look(&mut state, mode, GAME, true), View::Full);
        }
    }

    #[test]
    fn the_tray_goes_before_the_text_chat() {
        let start = Instant::now();
        let mut state = State::default();
        let now = Now { mode: GameMode::Text, tray: true, minimized: true, game: GAME };
        assert_eq!(state.update(now, |_| true, start).view, View::Text);
        assert_eq!(state.update(now, |_| true, start + TRAY_GRACE).view, View::Blank);
        assert_eq!(state.update(Now { minimized: false, ..now }, |_| true, start + TRAY_GRACE).view, View::Text);
    }
}
