//! A line of text too long for its place, going through it in a loop so that
//! all of it can be read, as a car radio shows a song's title.
//!
//! It stands still at its beginning, moves left until it has come round, and
//! starts over. Lines with the same `id` (a song's title and its artist) set
//! off together, and the shorter ones wait for the longest. Text that fits
//! never moves; and where nothing does (another window is in front, Reduced
//! Motion, High Performance Mode), it ends in "…" with all of it under the
//! pointer.
//!
//! Each step is one pixel, and only a step asks for a new frame.

use super::media_viewer::elided;
use eframe::egui::{pos2, vec2, Color32, FontId, Galley, Id, Rect, Response, Sense, Ui};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

/// How long the text stands still at its beginning.
const REST: f64 = 2.5;
/// How far it moves in a second.
const SPEED: f64 = 30.0;
/// Between its end and its beginning, coming round again.
const GAP: f32 = 48.0;
/// The text fades out over this much at the sides, in so many steps.
const FADE: f32 = 8.0;
const FADES: usize = 4;

/// Where the lines of one `id` are in their loop.
#[derive(Clone, Copy, Default)]
struct Turn {
    /// When it began.
    since: f64,
    /// The pass they were last drawn in.
    pass: u64,
    /// What they say (a hash) and how far the longest goes, as far as this
    /// pass knows, and as the one before knew.
    now: (u64, f32),
    before: (u64, f32),
}

impl Turn {
    /// A line that says `text` and goes `lap` far is drawn in `pass`.
    fn line(&mut self, pass: u64, time: f64, text: u64, lap: f32) {
        if self.pass != pass {
            // New here, or it said something else: from the beginning.
            if self.pass + 1 != pass || self.now.0 != self.before.0 {
                self.since = time;
            }
            (self.before, self.now, self.pass) = (self.now, (0, 0.0), pass);
        }
        self.now = (self.now.0.rotate_left(5) ^ text, self.now.1.max(lap));
    }

    /// How far a line that goes `lap` has gone at `time`, in whole steps of
    /// `step`, and in how many seconds the next step is due.
    fn at(&self, time: f64, lap: f32, step: f32) -> (f32, f64) {
        let longest = self.now.1.max(self.before.1).max(lap) as f64;
        let moving = (time - self.since).max(0.0) % (REST + longest / SPEED) - REST;
        if moving < 0.0 {
            return (0.0, -moving);
        }
        let (gone, step) = (moving * SPEED, step as f64);
        let steps = (gone / step).floor();
        // (Round again: it is where it began, and waits for the others.)
        let shown = if gone >= lap as f64 { 0.0 } else { steps * step };
        (shown as f32, ((steps + 1.0) * step - gone) / SPEED)
    }
}

/// One line of `text`, as wide as it is but no wider than `room`. See the top
/// of this file.
pub(super) fn line(ui: &mut Ui, id: Id, text: &str, font: FontId, color: Color32, room: f32) -> Response {
    let whole = ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::PLACEHOLDER);
    let (rect, resp) = ui.allocate_exact_size(vec2(whole.size().x.min(room), whole.size().y), Sense::hover());
    draw(ui, id, rect, text, font, color, whole);
    resp
}

/// [`line`] in `rect`, centred between its top and bottom.
pub(super) fn paint(ui: &Ui, id: Id, rect: Rect, text: &str, font: FontId, color: Color32) {
    let whole = ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::PLACEHOLDER);
    draw(ui, id, rect, text, font, color, whole);
}

fn draw(ui: &Ui, id: Id, rect: Rect, text: &str, font: FontId, color: Color32, whole: Arc<Galley>) {
    let y = rect.center().y - whole.size().y / 2.0;
    // (Half a point over is no reason to move.)
    if whole.size().x <= rect.width() + 0.5 {
        ui.painter().galley(pos2(rect.left(), y), whole, color);
        return;
    }
    if !super::animating() {
        let cut = elided(ui, text, font, color, rect.width());
        ui.painter().galley(pos2(rect.left(), y), cut, color);
        ui.interact(rect, id.with(("all", text)), Sense::hover()).on_hover_text(text);
        return;
    }
    if !ui.is_rect_visible(rect) {
        return;
    }

    let lap = whole.size().x + GAP;
    let step = 1.0 / ui.ctx().pixels_per_point();
    let (time, pass) = (ui.input(|i| i.time), ui.ctx().cumulative_pass_nr());
    let mut hash = std::hash::DefaultHasher::new();
    text.hash(&mut hash);
    let turn = ui.data_mut(|d| {
        let turn = d.get_temp_mut_or_default::<Turn>(id.with("marquee"));
        turn.line(pass, time, hash.finish(), lap);
        *turn
    });
    let (gone, next) = turn.at(time, lap, step);
    ui.ctx().request_repaint_after(Duration::from_secs_f64(next));

    let part = |from: f32, to: f32, strength: f32| {
        let clip = Rect::from_x_y_ranges(rect.left() + from..=rect.left() + to, rect.y_range());
        let p = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
        for x in [-gone, lap - gone] {
            if x < to {
                p.galley(pos2(rect.left() + x, y), whole.clone(), color.gamma_multiply(strength));
            }
        }
    };
    // (At its beginning nothing is missing on the left: no fade there.)
    let (w, one) = (rect.width(), FADE / FADES as f32);
    let left = if gone > 0.0 { FADE } else { 0.0 };
    part(left, w - FADE, 1.0);
    for i in 0..FADES {
        let strength = (i as f32 + 0.5) / FADES as f32;
        let from = i as f32 * one;
        if left > 0.0 {
            part(from, from + one, strength);
        }
        part(w - from - one, w - from, strength);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line's turn, `after` seconds from its first pass.
    fn turn(laps: &[f32]) -> Turn {
        let mut t = Turn::default();
        for pass in 10..13 {
            for (i, lap) in laps.iter().enumerate() {
                t.line(pass, 100.0, i as u64, *lap);
            }
        }
        t
    }

    #[test]
    fn it_rests_then_goes_round_and_starts_over() {
        let t = turn(&[300.0]);
        assert_eq!(t.at(100.0, 300.0, 1.0), (0.0, REST));
        assert_eq!(t.at(101.0, 300.0, 1.0), (0.0, REST - 1.0));
        // A second's way after the rest; whole steps only, and the next one
        // when it's due.
        let (gone, next) = t.at(100.0 + REST + 1.01, 300.0, 1.0);
        assert_eq!(gone, 30.0);
        assert!((next - (31.0 / SPEED - 1.01)).abs() < 1e-6, "{next}");
        assert_eq!(t.at(100.0 + REST + 1.03, 300.0, 0.5).0, 30.5);
        // 300 points take 10 s: then it's back, and rests again.
        assert_eq!(t.at(100.0 + REST + 10.5, 300.0, 1.0).0, 0.0);
        assert_eq!(t.at(100.0 + 2.0 * REST + 11.01, 300.0, 1.0).0, 30.0);
    }

    #[test]
    fn a_shorter_line_waits_for_the_longest() {
        let t = turn(&[300.0, 90.0]);
        assert_eq!(t.at(100.0 + REST + 2.01, 90.0, 1.0).0, 60.0);
        // Round after 3 s, and still there when the other one is on its way.
        assert_eq!(t.at(100.0 + REST + 5.0, 90.0, 1.0).0, 0.0);
        assert_eq!(t.at(100.0 + REST + 5.01, 300.0, 1.0).0, 150.0);
        // Off together again.
        assert_eq!(t.at(100.0 + 2.0 * REST + 11.01, 90.0, 1.0).0, 30.0);
    }

    #[test]
    fn another_text_or_coming_back_starts_from_the_beginning() {
        let mut t = turn(&[300.0]);
        t.line(13, 107.0, 0, 300.0);
        assert_eq!(t.since, 100.0);
        // The next song.
        t.line(14, 108.0, 77, 200.0);
        t.line(15, 108.1, 77, 200.0);
        assert_eq!(t.since, 108.1);
        t.line(16, 109.0, 77, 200.0);
        assert_eq!(t.since, 108.1);
        // Not drawn for a while (its card was closed).
        t.line(40, 130.0, 77, 200.0);
        assert_eq!(t.since, 130.0);
    }
}
