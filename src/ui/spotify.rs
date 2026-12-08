//! The Spotify Controls add-on's bar above the account panel, and Listen
//! Along on a Spotify song's activity card. While the add-on is on, one timer
//! ticks once a second: the bar's progress moves on with the song, and every
//! tenth tick asks Spotify what it plays. Off, nothing runs.

use std::{cell::RefCell, rc::Rc, time::Duration};

use obsidian_core::{application::Action, chat::SpotifyControl};
use slint::{ComponentHandle, Timer, TimerMode};

use super::{Adapter, ObsidianWindow, Spotify};

/// Ticks between asking Spotify what it plays.
const ASK_EVERY: u32 = 10;

#[derive(Default)]
pub(super) struct SpotifyTicker {
    on: bool,
    timer: Timer,
}

impl Adapter {
    /// Shows what this account's Spotify plays, and starts or stops the
    /// timer with the add-on.
    pub(super) fn show_spotify(&mut self, window: &ObsidianWindow) {
        let state = &self.app.state;
        let on = state.addons.spotify_controls && !state.preview;
        window.set_spotify_shown(on && (state.spotify.is_some() || state.spotify_error.is_some()));
        window.set_spotify_error(
            state
                .spotify_error
                .as_deref()
                .filter(|_| state.spotify.is_none())
                .unwrap_or_default()
                .into(),
        );
        if let Some(player) = &state.spotify {
            window.set_spotify_track(player.track.as_str().into());
            window.set_spotify_artists(player.artists.as_str().into());
            window.set_spotify_art(player.art.as_deref().unwrap_or_default().into());
            window.set_spotify_playing(player.playing);
            window.set_spotify_duration(millis(player.duration_ms));
        }
        window.set_spotify_progress(progress(state));
        if on == self.spotify.on {
            return;
        }
        self.spotify.on = on;
        if !on {
            self.spotify.timer.stop();
            return;
        }
        // The first tick asks at once.
        let mut ticks = ASK_EVERY - 1;
        let (adapter, weak) = (self.weak.clone(), window.as_weak());
        self.spotify
            .timer
            .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                let (Some(adapter), Some(window)) = (adapter.upgrade(), weak.upgrade()) else {
                    return;
                };
                ticks += 1;
                if ticks >= ASK_EVERY {
                    ticks = 0;
                    adapter.borrow_mut().action(&window, Action::SpotifyRefresh);
                } else if let Ok(adapter) = adapter.try_borrow() {
                    window.set_spotify_progress(progress(&adapter.app.state));
                }
            });
    }
}

/// How far the song has got: as far as Spotify last said, and on from then
/// while it plays.
fn progress(state: &obsidian_core::application::AppState) -> i32 {
    let Some(player) = &state.spotify else {
        return 0;
    };
    let since = state.spotify_at.filter(|_| player.playing).map_or(0, |at| {
        u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)
    });
    millis(
        player
            .progress_ms
            .saturating_add(since)
            .min(player.duration_ms),
    )
}

fn millis(ms: u64) -> i32 {
    i32::try_from(ms).unwrap_or(i32::MAX)
}

pub(super) fn bind(window: &ObsidianWindow, adapter: &Rc<RefCell<Adapter>>) {
    macro_rules! act {
        ($on:expr, $callback:ident($($arg:ident),*) => $action:expr) => {{
            let state = adapter.clone();
            let weak = window.as_weak();
            $on.$callback(move |$($arg),*| {
                if let Some(window) = weak.upgrade() {
                    state.borrow_mut().action(&window, $action);
                }
            });
        }};
    }
    act!(window, on_spotify_control(what) => Action::Spotify(match what {
        0 => SpotifyControl::Play,
        1 => SpotifyControl::Pause,
        2 => SpotifyControl::Next,
        _ => SpotifyControl::Previous,
    }));
    act!(window, on_spotify_seek(at) => Action::Spotify(SpotifyControl::Seek(
        u64::try_from(at).unwrap_or(0)
    )));
    act!(window.global::<Spotify>(), on_listen_along(link, seconds) => Action::ListenAlong {
        link: link.into(),
        position_ms: u64::try_from(seconds).unwrap_or(0) * 1000,
    });
    let state = adapter.clone();
    window.on_spotify_open(move || {
        let link = state
            .borrow()
            .app
            .state
            .spotify
            .as_ref()
            .and_then(|player| player.link.clone());
        if let Some(link) = link.filter(|link| link.starts_with("https://open.spotify.com/")) {
            super::browser::open(&link);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_song_moves_on_while_it_plays() {
        let mut state = obsidian_core::application::AppState::default();
        assert_eq!(progress(&state), 0);
        state.spotify = Some(obsidian_core::chat::SpotifyPlayer {
            playing: false,
            progress_ms: 5_000,
            duration_ms: 10_000,
            ..Default::default()
        });
        state.spotify_at = Some(std::time::Instant::now() - Duration::from_secs(3));
        assert_eq!(progress(&state), 5_000, "paused");
        state.spotify.as_mut().unwrap().playing = true;
        assert!((8_000..8_500).contains(&progress(&state)));
        state.spotify_at = Some(std::time::Instant::now() - Duration::from_secs(30));
        assert_eq!(progress(&state), 10_000, "no further than its end");
    }
}
