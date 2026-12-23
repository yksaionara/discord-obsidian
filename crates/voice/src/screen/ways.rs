//! Which of Windows' ways a share's pictures come through, in the order Discord's client tries
//! them: Windows Graphics Capture, then Desktop Duplication, then GDI's copy of the screen.
//!
//! A way that's refused, or ends as soon as it starts, gives way to the next. Windows Graphics
//! Capture of a screen can also go quiet without saying so, when a game in full screen takes
//! the display over: Desktop Duplication then takes its place until that game leaves the
//! front. While VALORANT is open Desktop Duplication isn't used at all (`valorant_open` in
//! capture_windows.rs says why).
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Way {
    Graphics,
    Duplication,
    Gdi,
}

impl Way {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Graphics => "Windows Graphics Capture",
            Self::Duplication => "Desktop Duplication",
            Self::Gdi => "GDI",
        }
    }
}

/// How long a screen with a game in front may give no picture before it counts as quiet.
const QUIET: Duration = Duration::from_secs(3);
/// With every way refused, they're all tried again after this long.
const REST: Duration = Duration::from_secs(3);
/// A refused way is tried again after this long, once another window comes to the front.
const FORGIVEN: Duration = Duration::from_secs(30);

pub(super) struct Ways {
    /// The ways this source can go through, best first.
    order: &'static [Way],
    refused: Vec<(Way, Instant)>,
    /// The window in front when Windows Graphics Capture went quiet.
    quiet_with: Option<usize>,
    /// Pictures Windows gave so far, and since when no more came.
    pictures: (u64, Instant),
    front: Option<usize>,
}

impl Ways {
    pub(super) fn screen(now: Instant) -> Self {
        Self::of(&[Way::Graphics, Way::Duplication, Way::Gdi], now)
    }

    /// One window (Desktop Duplication only gives whole screens).
    pub(super) fn window(now: Instant) -> Self {
        Self::of(&[Way::Graphics, Way::Gdi], now)
    }

    fn of(order: &'static [Way], now: Instant) -> Self {
        Self { order, refused: Vec::new(), quiet_with: None, pictures: (0, now), front: None }
    }

    /// The way to go through now, with the window `front` filling the screen in front (if one
    /// does); None while every way is refused.
    pub(super) fn choose(&mut self, now: Instant, front: Option<usize>, valorant: bool) -> Option<Way> {
        if front != self.front {
            self.front = front;
            self.pictures.1 = now;
            self.refused.retain(|(_, at)| now.duration_since(*at) < FORGIVEN);
        }
        if self.quiet_with.is_some() && self.quiet_with != front {
            self.quiet_with = None;
        }
        let best = self.best(valorant);
        if best.is_none() && self.refused.iter().all(|(_, at)| now.duration_since(*at) >= REST) {
            self.refused.clear();
            return self.best(valorant);
        }
        best
    }

    fn best(&self, valorant: bool) -> Option<Way> {
        let usable = |way: Way| {
            self.order.contains(&way)
                && !self.refused.iter().any(|(refused, _)| *refused == way)
                && !(way == Way::Duplication && valorant)
        };
        // Quiet or not, it's what there is when Desktop Duplication can't take its place.
        let quiet = self.quiet_with.is_some() && usable(Way::Duplication);
        self.order.iter().copied().find(|&way| usable(way) && !(quiet && way == Way::Graphics))
    }

    pub(super) fn refuse(&mut self, way: Way, now: Instant) {
        self.refused.retain(|(refused, _)| *refused != way);
        self.refused.push((way, now));
    }

    /// A capture just started: its pictures are counted from 0.
    pub(super) fn started(&mut self, now: Instant) {
        self.pictures = (0, now);
    }

    /// Windows Graphics Capture has given `pictures` so far; true when it just turned out to be
    /// quiet (and the next [`Ways::choose`] says what takes its place). A still picture can't be
    /// told from one Windows stopped sending, so the first costs a needless change of ways, once
    /// per window in front. With VALORANT open nothing better takes over, so it's left alone.
    pub(super) fn went_quiet(&mut self, now: Instant, pictures: u64, valorant: bool) -> bool {
        if pictures != self.pictures.0 {
            self.pictures = (pictures, now);
        }
        let quiet = !valorant
            && self.front.is_some()
            && self.quiet_with != self.front
            && !self.refused.iter().any(|(way, _)| *way == Way::Duplication)
            && self.order.contains(&Way::Duplication)
            && now.duration_since(self.pictures.1) >= QUIET;
        if quiet {
            self.quiet_with = self.front;
        }
        quiet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ways_are_tried_in_discords_order() {
        let now = Instant::now();
        let mut ways = Ways::screen(now);
        assert_eq!(ways.choose(now, None, false), Some(Way::Graphics));
        ways.refuse(Way::Graphics, now);
        assert_eq!(ways.choose(now, None, false), Some(Way::Duplication));
        assert_eq!(ways.choose(now, None, true), Some(Way::Gdi), "never Desktop Duplication with VALORANT");
        ways.refuse(Way::Duplication, now);
        assert_eq!(ways.choose(now, None, false), Some(Way::Gdi));
        ways.refuse(Way::Gdi, now);
        assert_eq!(ways.choose(now, None, false), None);
        assert_eq!(ways.choose(now + REST, None, false), Some(Way::Graphics), "all of them again");

        let mut window = Ways::window(now);
        window.refuse(Way::Graphics, now);
        assert_eq!(window.choose(now, None, false), Some(Way::Gdi));
    }

    /// A refused way is tried again when another window comes to the front, not sooner than
    /// half a minute on.
    #[test]
    fn a_refused_way_gets_another_chance() {
        let start = Instant::now();
        let mut ways = Ways::screen(start);
        ways.refuse(Way::Graphics, start);
        let soon = start + Duration::from_secs(5);
        assert_eq!(ways.choose(soon, Some(1), false), Some(Way::Duplication));
        let later = start + FORGIVEN;
        assert_eq!(ways.choose(later, Some(1), false), Some(Way::Duplication), "nothing changed");
        assert_eq!(ways.choose(later, Some(2), false), Some(Way::Graphics));
    }

    #[test]
    fn a_quiet_screen_gives_way_until_the_game_leaves_the_front() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut ways = Ways::screen(start);
        assert_eq!(ways.choose(start, None, false), Some(Way::Graphics));
        assert!(!ways.went_quiet(at(60), 5, false), "a still desktop is only still");
        assert_eq!(ways.choose(at(60), Some(7), false), Some(Way::Graphics));
        assert!(!ways.went_quiet(at(62), 6, false));
        assert!(!ways.went_quiet(at(64), 6, false));
        assert!(ways.went_quiet(at(65), 6, false));
        assert_eq!(ways.choose(at(65), Some(7), false), Some(Way::Duplication));
        assert_eq!(ways.choose(at(90), Some(7), false), Some(Way::Duplication));
        assert_eq!(ways.choose(at(91), None, false), Some(Way::Graphics));
        // Desktop Duplication refused: back to what there is.
        assert_eq!(ways.choose(at(91), Some(8), false), Some(Way::Graphics));
        assert!(ways.went_quiet(at(95), 6, false));
        ways.refuse(Way::Duplication, at(95));
        assert_eq!(ways.choose(at(95), Some(8), false), Some(Way::Graphics));
        // VALORANT keeps Windows Graphics Capture, however long its picture stands still.
        assert_eq!(ways.choose(at(92), Some(7), true), Some(Way::Graphics));
        assert!(!ways.went_quiet(at(200), 6, true));
    }
}
