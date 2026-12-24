//! Christmas 2026: a greeting to everyone who uses RustCord.
//!
//! One card, once per install, the first time the window is in front between
//! Christmas Eve and New Year's Eve. Any way of closing it puts it away for
//! good. Nothing is sent or fetched for it but the three emoji, which come
//! from where every emoji does.

use super::button::{Alert, Button};
use crate::app::{RustCord, Screen};
use crate::i18n::tr;
use chrono::NaiveDate;
use eframe::egui::{self, pos2, vec2, Color32, FontId, Rect, Rounding, Sense, Ui};

/// The picture at the top of the card.
const SCENE_H: f32 = 132.0;
const SNOWFLAKES: usize = 44;

/// 24 to 31 December 2026, by this PC's calendar.
fn in_season(day: NaiveDate) -> bool {
    let date = |d| NaiveDate::from_ymd_opt(2026, 12, d);
    date(24).is_some_and(|first| day >= first) && date(31).is_some_and(|last| day <= last)
}

/// Where snowflake `i` is after `secs` (0–1 across and down the picture), and
/// its radius. The bigger ones are nearer, so they fall faster.
fn snowflake(i: usize, secs: f64) -> (f32, f32, f32) {
    // (The golden ratio and its square spread them without a pattern.)
    let (a, b) = ((i as f64 * 0.618_034).fract(), (i as f64 * 0.381_966 + 0.17 * (i % 5) as f64).fract());
    let near = (i % 4) as f64 / 3.0;
    let down = (b + secs * (0.05 + 0.05 * near)).fract();
    let across = (a + 0.012 * (secs * 0.8 + i as f64).sin()).rem_euclid(1.0);
    (across as f32, down as f32, (0.9 + 1.1 * near) as f32)
}

/// A snowman, a tree and a present on a snowy night.
fn scene(ui: &mut Ui) {
    let (sky, _) = ui.allocate_exact_size(vec2(ui.available_width(), SCENE_H), Sense::hover());
    let p = ui.painter().with_clip_rect(sky.intersect(ui.clip_rect()));
    p.rect_filled(sky, 8.0, Color32::from_rgb(20, 38, 74));
    let ground = Rect::from_min_max(pos2(sky.left(), sky.bottom() - 28.0), sky.max);
    p.rect_filled(ground, Rounding { sw: 8.0, se: 8.0, ..Default::default() }, Color32::from_rgb(226, 236, 248));
    for (emoji, x, size) in [("\u{26C4}", -92.0, 48.0), ("\u{1F384}", 0.0, 88.0), ("\u{1F381}", 86.0, 40.0)] {
        let foot = pos2(sky.center().x + x, ground.top() + 12.0);
        egui::Image::new(crate::emoji::twemoji_url(emoji)).paint_at(ui, Rect::from_min_max(foot - vec2(size / 2.0, size), foot + vec2(size / 2.0, 0.0)));
    }
    let moving = super::animating();
    let secs = if moving { ui.input(|i| i.time) } else { 0.0 };
    for i in 0..SNOWFLAKES {
        let (x, y, r) = snowflake(i, secs);
        p.circle_filled(sky.min + vec2(x * sky.width(), y * sky.height()), r, Color32::from_white_alpha(210));
    }
    if moving {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }
}

impl RustCord {
    /// The greeting, while it's up or due.
    pub(super) fn christmas_ui(&mut self, ctx: &egui::Context) {
        if !self.christmas {
            let due = !self.prefs.christmas_2026_seen
                && !self.demo
                && self.screen == Screen::Main
                && self.store.me.is_some()
                && ctx.input(|i| i.focused)
                && in_season(chrono::Local::now().date_naive());
            if !due {
                return;
            }
            self.christmas = true;
        }
        let t = self.theme.clone();
        let answer = Alert::new("christmas", tr("Merry Christmas!"), Button::primary("Thanks!")).alone().enter_confirms().show(ctx, &t, |ui| {
            scene(ui);
            ui.add_space(16.0);
            let text = tr("Thank you for using Discord Obsidian, and for every report, idea and contribution. Happy holidays to you and the people you love!");
            ui.add(egui::Label::new(egui::RichText::new(text).font(FontId::proportional(16.0)).color(t.text_normal)).wrap().selectable(false));
        });
        if answer.confirm || answer.cancel {
            self.christmas = false;
            self.prefs.christmas_2026_seen = true;
            self.save_prefs();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_over_christmas_2026() {
        let on = |y, m, d| in_season(NaiveDate::from_ymd_opt(y, m, d).unwrap());
        assert!(on(2026, 12, 24) && on(2026, 12, 25) && on(2026, 12, 31));
        assert!(!on(2026, 12, 23) && !on(2027, 1, 1) && !on(2027, 12, 25) && !on(2025, 12, 25));
    }

    #[test]
    fn snow_stays_in_the_picture() {
        for i in 0..SNOWFLAKES {
            for secs in [0.0, 0.5, 17.3, 86_400.0] {
                let (x, y, r) = snowflake(i, secs);
                assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) && r > 0.0 && r < 3.0);
            }
        }
    }
}
