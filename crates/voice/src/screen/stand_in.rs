//! When a shared screen's game window is captured in its place, and when the screen takes
//! over again (duplication_windows.rs runs it; times and the window in front come in, so it's
//! tested without a screen).
//!
//! A game that bypasses the desktop (independent flip, an overlay plane) can leave Desktop
//! Duplication without new pictures while it's in front. After [`QUIET`] without one while a
//! window fills the screen in front, or [`LOSSES`] losses of the screen in a row, that window
//! is captured through Windows Graphics Capture instead, and stays so while it's in front.
//!
//! Starting that capture makes Windows compose the game again for a moment, and the screen
//! shows a few new pictures right then: those prove nothing, and taking them for the screen
//! being back made the share drop the window at once, go quiet again a second later and show
//! about one picture a second. So the screen takes over again only once the game leaves the
//! front, or once it has shown new pictures steadily (no gap over [`STEADY_GAP`]) for
//! [`STEADY_FOR`], those of the first [`SETTLE`] not counting. A screen that goes quiet again
//! within [`RELAPSE`] of taking over leaves the window in place until the game leaves the
//! front.

use std::time::{Duration, Instant};

/// How long a screen with a window filling it in front may show no new picture before that
/// window is captured instead (a game renders continuously; a still desktop doesn't count).
/// Discord's client gives a capture source the same half second before it falls back to
/// another ("stale timeout 500ms" in its log).
pub(super) const QUIET: Duration = Duration::from_millis(500);
/// Losses of the screen in a row, without a picture between, before the window filling it in
/// front is captured instead.
pub(super) const LOSSES: u32 = 3;
/// How long after the window's capture starts the screen's pictures don't count.
pub(super) const SETTLE: Duration = Duration::from_millis(500);
/// The longest gap between the screen's pictures that still counts as showing them steadily.
pub(super) const STEADY_GAP: Duration = Duration::from_millis(250);
/// How long the screen shows pictures steadily before it takes over again.
pub(super) const STEADY_FOR: Duration = Duration::from_secs(2);
/// A screen that goes quiet again this soon after taking over from the same window leaves it
/// in place while it's in front.
pub(super) const RELAPSE: Duration = Duration::from_secs(10);
/// How long a window that couldn't be captured is left before it's tried again.
pub(super) const REFUSED_PAUSE: Duration = Duration::from_secs(2);

/// What to do now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Step {
    Stay,
    /// Capture this window (an `HWND`, as a number) in the screen's place.
    Open(usize),
    /// Back to the screen.
    Return(Why),
}

/// Why the screen takes over again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Why {
    /// The window no longer fills the screen in front (alt-tabbed, minimized, closed).
    LeftFront,
    /// The screen has shown new pictures steadily.
    ScreenBack,
}

/// The window standing in for the screen.
#[derive(Clone, Copy, Debug)]
struct Standing {
    hwnd: usize,
    since: Instant,
    /// Stays while the window is in front, whatever the screen shows.
    stays: bool,
    /// The screen's latest picture counted, and since when it has shown them steadily.
    last_picture: Option<Instant>,
    steady_since: Option<Instant>,
}

/// The decision's state.
#[derive(Debug)]
pub(super) struct StandIn {
    standing: Option<Standing>,
    /// When the screen last showed a new picture or was opened.
    last_picture: Instant,
    /// No window is tried before then (one just couldn't be captured).
    paused_until: Option<Instant>,
    /// The window the screen last took over from because it was back, and when.
    took_over: Option<(usize, Instant)>,
}

impl StandIn {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            standing: None,
            last_picture: now,
            paused_until: None,
            took_over: None,
        }
    }

    /// The window standing in for the screen.
    pub(super) fn window(&self) -> Option<usize> {
        self.standing.map(|standing| standing.hwnd)
    }

    /// Whether the screen's pictures can still end the stand-in (else the screen needn't be
    /// open meanwhile).
    pub(super) fn watching(&self) -> bool {
        self.standing.is_some_and(|standing| !standing.stays)
    }

    /// The screen showed a new picture.
    pub(super) fn screen_picture(&mut self, now: Instant) {
        self.last_picture = now;
        let Some(standing) = &mut self.standing else {
            return;
        };
        if now < standing.since + SETTLE {
            return;
        }
        let steady = standing
            .last_picture
            .is_some_and(|last| now.saturating_duration_since(last) <= STEADY_GAP);
        if !steady {
            standing.steady_since = Some(now);
        }
        standing.last_picture = Some(now);
    }

    /// The screen was opened (again): it gets [`QUIET`] to show a picture.
    pub(super) fn screen_opened(&mut self, now: Instant) {
        self.last_picture = now;
    }

    /// What to do, given the window filling the screen in front (while one stands in: that
    /// window, if it's still in front), whether the screen is open, and its losses in a row.
    pub(super) fn step(
        &self,
        now: Instant,
        front: Option<usize>,
        screen_open: bool,
        losses: u32,
    ) -> Step {
        if let Some(standing) = &self.standing {
            if front != Some(standing.hwnd) {
                return Step::Return(Why::LeftFront);
            }
            let steady = standing
                .last_picture
                .is_some_and(|last| now.saturating_duration_since(last) <= STEADY_GAP)
                && standing
                    .steady_since
                    .is_some_and(|since| now.saturating_duration_since(since) >= STEADY_FOR);
            if !standing.stays && steady {
                return Step::Return(Why::ScreenBack);
            }
            return Step::Stay;
        }
        let Some(hwnd) = front else { return Step::Stay };
        if self.paused_until.is_some_and(|until| now < until) {
            return Step::Stay;
        }
        let quiet = screen_open && now.saturating_duration_since(self.last_picture) >= QUIET;
        let lost = !screen_open && losses >= LOSSES;
        if quiet || lost {
            Step::Open(hwnd)
        } else {
            Step::Stay
        }
    }

    /// The window `hwnd` is being captured in the screen's place: whether it stays while it's
    /// in front, as the screen went quiet again soon after taking over from it.
    pub(super) fn opened(&mut self, now: Instant, hwnd: usize) -> bool {
        let stays = self.took_over.is_some_and(|(window, at)| {
            window == hwnd && now.saturating_duration_since(at) < RELAPSE
        });
        self.standing = Some(Standing {
            hwnd,
            since: now,
            stays,
            last_picture: None,
            steady_since: None,
        });
        stays
    }

    /// The window couldn't be captured: not tried again for [`REFUSED_PAUSE`].
    pub(super) fn refused(&mut self, now: Instant) {
        self.paused_until = Some(now + REFUSED_PAUSE);
    }

    /// The screen takes over again, for `why`; or, with `None`, because the window's capture
    /// stopped (it's tried again like a refused one).
    pub(super) fn ended(&mut self, now: Instant, why: Option<Why>) {
        let Some(standing) = self.standing.take() else {
            return;
        };
        self.last_picture = now;
        match why {
            Some(Why::ScreenBack) => self.took_over = Some((standing.hwnd, now)),
            Some(Why::LeftFront) => self.took_over = None,
            None => self.refused(now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: usize = 0x1234;
    const OTHER: usize = 0x5678;

    fn ms(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    /// The screen showing a picture every `every` ms from `from` to `to`.
    fn pictures(policy: &mut StandIn, start: Instant, from: u64, to: u64, every: u64) {
        let mut at = from;
        while at <= to {
            policy.screen_picture(ms(start, at));
            at += every;
        }
    }

    /// A still desktop, or a game the screen keeps showing, never brings the window in.
    #[test]
    fn a_screen_showing_pictures_or_nothing_in_front_stays_the_screen() {
        let start = Instant::now();
        let mut policy = StandIn::new(start);
        assert_eq!(policy.step(ms(start, 5000), None, true, 0), Step::Stay);
        pictures(&mut policy, start, 5000, 9000, 4);
        assert_eq!(
            policy.step(ms(start, 9000), Some(GAME), true, 0),
            Step::Stay
        );
        assert_eq!(
            policy.step(ms(start, 9499), Some(GAME), true, 0),
            Step::Stay
        );
        // A screen lost twice in a row is only opened again.
        assert_eq!(
            policy.step(ms(start, 9499), Some(GAME), false, 2),
            Step::Stay
        );
    }

    /// Half a second without a new picture while a game fills the screen in front, or three
    /// losses in a row, bring the game's window in.
    #[test]
    fn a_quiet_or_lost_screen_with_a_game_in_front_brings_its_window_in() {
        let start = Instant::now();
        let mut policy = StandIn::new(start);
        policy.screen_picture(ms(start, 100));
        assert_eq!(
            policy.step(ms(start, 599), Some(GAME), true, 0),
            Step::Stay
        );
        assert_eq!(
            policy.step(ms(start, 600), Some(GAME), true, 0),
            Step::Open(GAME)
        );
        assert_eq!(
            policy.step(ms(start, 200), Some(GAME), false, 3),
            Step::Open(GAME)
        );
    }

    /// The pictures the screen shows as the window's capture starts don't end it: the share
    /// showed about one picture a second when they did.
    #[test]
    fn the_burst_as_the_capture_starts_keeps_the_window() {
        let start = Instant::now();
        let mut policy = StandIn::new(start);
        assert_eq!(
            policy.step(ms(start, 1000), Some(GAME), true, 0),
            Step::Open(GAME)
        );
        assert!(!policy.opened(ms(start, 1000), GAME));
        assert!(policy.watching());
        // Three pictures within 60 ms of the start, then nothing, as the log showed.
        pictures(&mut policy, start, 1040, 1080, 20);
        for at in [1100, 1600, 3000, 10_000, 60_000] {
            assert_eq!(
                policy.step(ms(start, at), Some(GAME), true, 0),
                Step::Stay,
                "at {at} ms"
            );
        }
        // A few pictures later, with gaps, aren't steady either.
        pictures(&mut policy, start, 60_000, 61_500, 300);
        assert_eq!(
            policy.step(ms(start, 61_500), Some(GAME), true, 0),
            Step::Stay
        );
        assert_eq!(policy.window(), Some(GAME));
    }

    /// The screen takes over again once the game leaves the front, at once.
    #[test]
    fn the_screen_takes_over_when_the_game_leaves_the_front() {
        let start = Instant::now();
        let mut policy = StandIn::new(start);
        policy.opened(ms(start, 1000), GAME);
        assert_eq!(
            policy.step(ms(start, 1100), None, true, 0),
            Step::Return(Why::LeftFront)
        );
        assert_eq!(
            policy.step(ms(start, 1100), Some(OTHER), true, 0),
            Step::Return(Why::LeftFront)
        );
        policy.ended(ms(start, 1100), Some(Why::LeftFront));
        assert_eq!(policy.window(), None);
        // The screen gets half a second again before another window comes in.
        assert_eq!(
            policy.step(ms(start, 1599), Some(OTHER), true, 0),
            Step::Stay
        );
        assert_eq!(
            policy.step(ms(start, 1600), Some(OTHER), true, 0),
            Step::Open(OTHER)
        );
    }

    /// A screen showing pictures steadily for two seconds (a game back from a loading screen
    /// that Desktop Duplication sees) takes over again.
    #[test]
    fn a_screen_back_for_two_seconds_takes_over() {
        let start = Instant::now();
        let mut policy = StandIn::new(start);
        policy.opened(ms(start, 1000), GAME);
        // From 5 s, 60 pictures a second.
        pictures(&mut policy, start, 5000, 6990, 16);
        assert_eq!(
            policy.step(ms(start, 6990), Some(GAME), true, 0),
            Step::Stay
        );
        pictures(&mut policy, start, 6992, 7008, 16);
        assert_eq!(
            policy.step(ms(start, 7008), Some(GAME), true, 0),
            Step::Return(Why::ScreenBack)
        );
        // But not once the pictures stopped.
        assert_eq!(
            policy.step(ms(start, 7300), Some(GAME), true, 0),
            Step::Stay
        );
    }

    /// A screen that goes quiet again soon after taking over leaves the window in place while
    /// the game is in front; it's watched again once the game has left the front.
    #[test]
    fn a_screen_quiet_again_soon_leaves_the_window_in_place() {
        let start = Instant::now();
        let mut policy = StandIn::new(start);
        policy.opened(ms(start, 1000), GAME);
        pictures(&mut policy, start, 2000, 4100, 10);
        assert_eq!(
            policy.step(ms(start, 4100), Some(GAME), true, 0),
            Step::Return(Why::ScreenBack)
        );
        policy.ended(ms(start, 4100), Some(Why::ScreenBack));
        assert_eq!(
            policy.step(ms(start, 5100), Some(GAME), true, 0),
            Step::Open(GAME)
        );
        assert!(policy.opened(ms(start, 5100), GAME));
        assert!(!policy.watching());
        pictures(&mut policy, start, 6000, 20_000, 10);
        assert_eq!(
            policy.step(ms(start, 20_000), Some(GAME), true, 0),
            Step::Stay
        );
        assert_eq!(
            policy.step(ms(start, 20_100), None, true, 0),
            Step::Return(Why::LeftFront)
        );
        policy.ended(ms(start, 20_100), Some(Why::LeftFront));
        // Back in front later, it's watched again.
        assert!(!policy.opened(ms(start, 21_500), GAME));
        assert!(policy.watching());
        // So is the same window once the relapse window has passed.
        let mut policy = StandIn::new(start);
        policy.opened(ms(start, 1000), GAME);
        policy.ended(ms(start, 4000), Some(Why::ScreenBack));
        assert!(!policy.opened(ms(start, 14_000), GAME));
    }

    /// A window that can't be captured, or whose capture stopped, is left for a while.
    #[test]
    fn a_refused_window_is_tried_again_later() {
        let start = Instant::now();
        let mut policy = StandIn::new(start);
        assert_eq!(
            policy.step(ms(start, 1000), Some(GAME), true, 0),
            Step::Open(GAME)
        );
        policy.refused(ms(start, 1000));
        assert_eq!(
            policy.step(ms(start, 2999), Some(GAME), true, 0),
            Step::Stay
        );
        assert_eq!(
            policy.step(ms(start, 3000), Some(GAME), true, 0),
            Step::Open(GAME)
        );
        policy.opened(ms(start, 3000), GAME);
        policy.ended(ms(start, 4000), None);
        assert_eq!(policy.window(), None);
        assert_eq!(
            policy.step(ms(start, 5999), Some(GAME), true, 0),
            Step::Stay
        );
        assert_eq!(
            policy.step(ms(start, 6000), Some(GAME), true, 0),
            Step::Open(GAME)
        );
    }
}
