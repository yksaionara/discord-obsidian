//! New Year 2027: a countdown in the last minute of 2026, and a greeting once
//! it is midnight by this PC's clock, so in everybody's own time zone.
//!
//! The greeting comes once per install, the first time the window is in front
//! from 1 to 7 January. At midnight people are busy writing to each other, so
//! it waits until nothing was typed for a few seconds and no other window is
//! open, and it leaves the keyboard where it is. Until then a pill under the
//! title bar says it, which takes no click either. Nothing is sent or fetched
//! for any of this.

use super::button::{Alert, Button};
use super::call::gradient_rrect;
use crate::app::{RustCord, Screen};
use crate::i18n::tr;
use crate::style::bold_font;
use chrono::{NaiveDate, NaiveDateTime, TimeDelta};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Event, FontId, Painter, Pos2, Rect, Rounding, Sense, Stroke, Ui};
use std::f32::consts::TAU;
use std::time::Duration;

/// The countdown, in milliseconds.
const COUNTDOWN: i64 = 60_000;
/// The greeting is due for so many milliseconds: a week.
const SEASON: i64 = 7 * 86_400_000;
/// It opens once so many seconds went by without a key.
const PAUSE: f64 = 4.0;
/// While it waits, the pill says it for so many milliseconds after midnight.
const PILL_STAYS: i64 = 60_000;
/// A window nothing happens in draws a frame every four seconds: any closer
/// to the countdown, it asks for one on time.
const HEARTBEAT: i64 = 5_000;

/// The picture at the top of the card.
const SCENE_H: f32 = 190.0;
/// The fireworks, in seconds: a rocket's way up, its burst, one rocket after
/// the other, and all of them. (They end: the window may stay open on a PC
/// whose owner is out celebrating.)
const RISE: f64 = 0.7;
const BURST: f64 = 1.7;
const APART: f64 = 0.5;
const ROCKETS: usize = 80;
/// The moment shown when nothing moves (Reduced Motion, another window in
/// front): several bursts are open in it.
const STILL: f64 = 3.35;
const SPARKS: usize = 33;

const GOLD: Color32 = Color32::from_rgb(255, 200, 87);
const COLORS: [Color32; 5] = [GOLD, Color32::from_rgb(247, 98, 40), Color32::from_rgb(110, 180, 255), Color32::from_rgb(255, 244, 214), Color32::from_rgb(242, 84, 91)];
const NIGHT: Color32 = Color32::from_rgb(9, 13, 32);
const HOUSES: Color32 = Color32::from_rgb(5, 7, 16);

/// Where the clock is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Moment {
    /// The countdown starts in so many milliseconds.
    Before(i64),
    /// So many milliseconds are left of the old year.
    Countdown(i64),
    /// The new one began so many milliseconds ago.
    Begun(i64),
    Over,
}

fn midnight() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2027, 1, 1).unwrap_or_default().and_time(Default::default())
}

fn moment(now: NaiveDateTime) -> Moment {
    match (midnight() - now).num_milliseconds() {
        left if left > COUNTDOWN => Moment::Before(left - COUNTDOWN),
        left if left > 0 => Moment::Countdown(left),
        left if -left < SEASON => Moment::Begun(-left),
        _ => Moment::Over,
    }
}

/// `RUSTCORD_DEV_NEW_YEAR=20`: a debug build starts 20 seconds before midnight.
fn pretended() -> Option<i64> {
    crate::diagnostics::dev_var("RUSTCORD_DEV_NEW_YEAR").ok()?.parse().ok()
}

/// This PC's clock, in its time zone.
fn clock() -> NaiveDateTime {
    static AHEAD: std::sync::OnceLock<TimeDelta> = std::sync::OnceLock::new();
    let now = chrono::Local::now().naive_local();
    let ahead = *AHEAD.get_or_init(|| pretended().and_then(TimeDelta::try_seconds).map_or(TimeDelta::zero(), |left| midnight() - now - left));
    now.checked_add_signed(ahead).unwrap_or(now)
}

/// The greeting and what it waits for (moments on egui's clock).
#[derive(Default)]
pub struct NewYear {
    /// It is up since then.
    since: Option<f64>,
    /// When a key was last pressed.
    typed: Option<f64>,
}

impl NewYear {
    pub fn up(&self) -> bool {
        self.since.is_some()
    }

    /// `RUSTCORD_DEV_VIEW=new-year`.
    pub fn open(&mut self, now: f64) {
        self.since = Some(now);
    }

    /// How many seconds without a key are still missing.
    fn pause_left(&self, now: f64) -> Option<f64> {
        self.typed.map(|at| at + PAUSE - now).filter(|left| *left > 0.0)
    }
}

/// A number between 0 and 1 for `i`, spread without a pattern (the R2
/// sequence: `which` 0 and 1 are independent of each other).
fn spread(i: usize, which: usize) -> f64 {
    (0.5 + i as f64 * [0.754_877_666, 0.569_840_291][which % 2]).fract()
}

/// Rocket `k`: when it starts, where it bursts (0-1 across and down the
/// picture), how wide in points, and its colour.
fn rocket(k: usize) -> (f64, f32, f32, f32, Color32) {
    if k == 0 {
        // Behind the year, as its last digit turns.
        return (0.05, 0.5, 0.40, 104.0, GOLD);
    }
    let (x, y) = (spread(k, 0) as f32, spread(k, 1) as f32);
    (0.9 + APART * k as f64 + 0.25 * spread(k, 1), 0.1 + 0.8 * x, 0.16 + 0.34 * y, 44.0 + 30.0 * ((x + y) % 1.0), COLORS[k % COLORS.len()])
}

/// The fireworks `secs` after the card opened.
fn fireworks(p: &Painter, sky: Rect, secs: f64) {
    for k in 0..ROCKETS {
        let (start, x, y, size, color) = rocket(k);
        let age = secs - start;
        if !(0.0..RISE + BURST).contains(&age) {
            continue;
        }
        let top = sky.min + vec2(x * sky.width(), y * sky.height());
        if age < RISE {
            let up = |age: f64| {
                let left = (1.0 - age.max(0.0) / RISE) as f32;
                pos2(top.x, top.y + (sky.bottom() - top.y) * left * left)
            };
            p.line_segment([up(age - 0.08), up(age)], Stroke::new(1.6_f32, color.gamma_multiply(0.8)));
            continue;
        }
        let q = ((age - RISE) / BURST) as f32;
        let fade = (1.0 - q).powf(1.3);
        if q < 0.12 {
            p.circle_filled(top, size * 0.3 * (1.0 - q / 0.12), Color32::from_white_alpha(50));
        }
        for i in 0..SPARKS {
            let angle = (i as f32 / SPARKS as f32 + 0.11 * k as f32) * TAU;
            // (Every third one belongs to a smaller, whiter ring inside.)
            let inner = i % 3 == 0;
            let far = size * if inner { 0.5 } else { 0.86 + 0.14 * spread(i, 0) as f32 };
            let at = |q: f32| top + vec2(angle.cos(), angle.sin()) * far * (1.0 - (1.0 - q).powi(3)) + vec2(0.0, 20.0 * q * q);
            let c = if inner { Color32::from_rgb(255, 244, 214) } else { color };
            p.line_segment([at((q - 0.09).max(0.0)), at(q)], Stroke::new(0.6 + 1.4 * fade, c.gamma_multiply(fade)));
        }
    }
}

/// A row of houses along the bottom, lights on in some windows.
fn skyline(p: &Painter, sky: Rect) {
    let (mut x, mut i) = (sky.left(), 0);
    while x < sky.right() {
        let height = 14.0 + 36.0 * (spread(i, 1) as f32).powi(2);
        let mut right = x + 18.0 + 18.0 * spread(i, 0) as f32;
        if sky.right() - right < 12.0 {
            right = sky.right();
        }
        let house = Rect::from_min_max(pos2(x, sky.bottom() - height), pos2(right, sky.bottom()));
        // (The picture's round corners stay round.)
        let corner = |outer: bool| if outer { 8.0 } else { 0.0 };
        p.rect_filled(house, Rounding { sw: corner(i == 0), se: corner(right == sky.right()), ..Default::default() }, HOUSES);
        let (columns, rows) = (((house.width() - 6.0) / 6.0) as usize, ((height - 5.0) / 7.0) as usize);
        for (c, r) in (0..columns).flat_map(|c| (0..rows).map(move |r| (c, r))) {
            if (i * 7 + c * 3 + r * 5) % 4 == 0 {
                let at = house.min + vec2(5.0 + 6.0 * c as f32, 5.0 + 7.0 * r as f32);
                p.rect_filled(Rect::from_min_size(at, vec2(2.0, 3.0)), 0.0, Color32::from_rgba_unmultiplied(255, 205, 120, 170));
            }
        }
        (x, i) = (right, i + 1);
    }
}

/// "2027", its last digit turning over from 6 in the first second.
fn year(p: &Painter, sky: Rect, secs: f64) {
    let text = |s: &str| p.layout_no_wrap(s.to_owned(), bold_font(76.0), Color32::WHITE);
    let (front, old, new) = (text("202"), text("6"), text("7"));
    let h = front.size().y;
    let at = pos2(sky.center().x - (front.size().x + new.size().x) / 2.0, sky.top() + 0.42 * sky.height() - h / 2.0);
    let draw = |p: &Painter, at: Pos2, galley: &std::sync::Arc<egui::Galley>| {
        p.galley_with_override_text_color(at + vec2(0.0, 3.0), galley.clone(), NIGHT.gamma_multiply(0.75));
        p.galley(at, galley.clone(), Color32::WHITE);
    };
    draw(p, at, &front);
    let turned = ((secs - 0.2) / 0.55).clamp(0.0, 1.0) as f32;
    let turned = turned * turned * (3.0 - 2.0 * turned);
    let digit = at + vec2(front.size().x, 0.0);
    let cell = Rect::from_min_size(digit, vec2(old.size().x.max(new.size().x), h)).expand(3.0);
    let inside = p.with_clip_rect(cell.intersect(p.clip_rect()));
    if turned < 1.0 {
        draw(&inside, digit - vec2(0.0, h * turned), &old);
    }
    draw(&inside, digit + vec2(0.0, h * (1.0 - turned)), &new);
}

/// Fireworks over a town at night, around the new year.
fn scene(ui: &mut Ui, since: f64) {
    let (sky, _) = ui.allocate_exact_size(vec2(ui.available_width(), SCENE_H), Sense::hover());
    let p = ui.painter().with_clip_rect(sky.intersect(ui.clip_rect()));
    gradient_rrect(&p, sky, 8.0, NIGHT, Color32::from_rgb(38, 54, 98));
    for i in 0..46 {
        let at = sky.min + vec2(spread(i, 0) as f32 * sky.width(), spread(i, 1) as f32 * sky.height() * 0.8);
        p.circle_filled(at, 0.5 + 0.5 * (i % 3) as f32 / 2.0, Color32::from_white_alpha(70 + 30 * (i % 4) as u8));
    }
    let moving = super::animating();
    let secs = if moving { ui.input(|i| i.time) - since } else { STILL };
    fireworks(&p, sky, secs);
    skyline(&p, sky);
    year(&p, sky, secs);
    if moving && secs < rocket(ROCKETS - 1).0 + RISE + BURST {
        ui.ctx().request_repaint_after(Duration::from_millis(16));
    }
}

/// The pill under the title bar: a small burst, `text`, and what is left of
/// the year (drawn `scale` times as large). It takes no click.
fn pill(ctx: &egui::Context, text: &str, left: Option<(i64, f32)>) {
    let top = super::TITLE_BAR + 12.0;
    egui::Area::new(egui::Id::new("new_year_pill")).order(egui::Order::Tooltip).interactable(false).anchor(Align2::CENTER_TOP, vec2(0.0, top)).show(ctx, |ui| {
        let p = ui.painter().clone();
        let text = p.layout_no_wrap(text.to_owned(), bold_font(16.0), Color32::WHITE);
        // (Room for "0:00", so that the pill keeps its width.)
        let clock = if left.is_some() { 46.0 } else { 0.0 };
        let (r, _) = ui.allocate_exact_size(vec2(16.0 + 18.0 + 8.0 + text.size().x + clock + 16.0, 40.0), Sense::hover());
        p.rect(r, 20.0, NIGHT, Stroke::new(1.0_f32, Color32::from_white_alpha(38)));
        let burst = pos2(r.left() + 16.0 + 9.0, r.center().y);
        for i in 0..10 {
            let way = egui::Vec2::angled(i as f32 / 10.0 * TAU);
            p.line_segment([burst + way * 3.5, burst + way * if i % 2 == 0 { 9.0 } else { 6.5 }], Stroke::new(1.6_f32, COLORS[i % 2]));
        }
        let x = r.left() + 16.0 + 18.0 + 8.0;
        let after = x + text.size().x;
        p.galley(pos2(x, r.center().y - text.size().y / 2.0), text, Color32::WHITE);
        if let Some((secs, scale)) = left {
            p.text(pos2(after + 8.0 + 19.0, r.center().y), Align2::CENTER_CENTER, format!("{}:{:02}", secs / 60, secs % 60), bold_font(16.0 * scale), GOLD);
        }
    });
}

impl RustCord {
    /// The countdown or the greeting, while one is up or due.
    pub(super) fn new_year_ui(&mut self, ctx: &egui::Context) {
        let due = !self.new_year.up() && self.new_year_due(ctx);
        let since = match self.new_year.since {
            Some(since) => since,
            None if due => *self.new_year.since.insert(ctx.input(|i| i.time)),
            None => return,
        };
        let t = self.theme.clone();
        let answer = Alert::new("new_year", tr("Happy New Year!"), Button::primary("Thanks!")).alone().show(ctx, &t, |ui| {
            scene(ui, since);
            ui.add_space(16.0);
            let text = tr("Thank you for using Discord Obsidian, and for every report, idea and contribution. May 2027 be a good year for you and the people you love!");
            ui.add(egui::Label::new(egui::RichText::new(text).font(FontId::proportional(16.0)).color(t.text_normal)).wrap().selectable(false));
        });
        if answer.confirm || answer.cancel {
            self.new_year = Default::default();
            self.prefs.new_year_2027_seen = true;
            self.save_prefs();
        }
    }

    /// Whether the greeting opens now. Before that, the pill.
    fn new_year_due(&mut self, ctx: &egui::Context) -> bool {
        if self.prefs.new_year_2027_seen || (self.demo && pretended().is_none()) || self.screen != Screen::Main || self.store.me.is_none() {
            return false;
        }
        let moment = moment(clock());
        let wake = |ms: i64| ctx.request_repaint_after(Duration::from_millis(ms.max(1) as u64));
        match moment {
            Moment::Over => return false,
            Moment::Before(ms) => {
                if ms < HEARTBEAT {
                    wake(ms);
                }
                return false;
            }
            Moment::Countdown(_) | Moment::Begun(_) => {}
        }
        let (now, front, typing) = ctx.input(|i| (i.time, i.focused, i.events.iter().any(|e| matches!(e, Event::Text(_) | Event::Ime(_) | Event::Key { pressed: true, .. }))));
        if typing {
            self.new_year.typed = Some(now);
        }
        // (Nothing over Settings, another card or a stream in full screen.)
        let free = front && !super::shortcuts::other_dialog_up(ctx);
        match moment {
            Moment::Countdown(left) => {
                let into = 999 - (left - 1) % 1000;
                wake(1000 - into);
                if free {
                    let secs = (left + 999) / 1000;
                    // The last ten jump.
                    let jump = if secs <= 10 && super::animating() { (1.0 - into as f32 / 250.0).max(0.0) } else { 0.0 };
                    if jump > 0.0 {
                        wake(16);
                    }
                    pill(ctx, "2027", Some((secs, 1.0 + 0.4 * jump)));
                }
                false
            }
            Moment::Begun(ago) => match self.new_year.pause_left(now) {
                _ if !free => false,
                None => true,
                Some(left) => {
                    wake((left * 1000.0) as i64 + 1);
                    if ago < PILL_STAYS {
                        pill(ctx, tr("Happy New Year!"), None);
                    }
                    false
                }
            },
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> Moment {
        moment(NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, min, s).unwrap())
    }

    #[test]
    fn it_follows_the_clock_on_the_wall() {
        assert_eq!(at(2026, 12, 31, 23, 58, 0), Moment::Before(60_000));
        assert_eq!(at(2026, 12, 31, 23, 59, 0), Moment::Countdown(60_000));
        assert_eq!(at(2026, 12, 31, 23, 59, 59), Moment::Countdown(1_000));
        assert_eq!(at(2027, 1, 1, 0, 0, 0), Moment::Begun(0));
        assert!(matches!(at(2027, 1, 7, 23, 59, 59), Moment::Begun(_)));
        assert_eq!(at(2027, 1, 8, 0, 0, 0), Moment::Over);
        assert_eq!(at(2028, 1, 1, 0, 0, 0), Moment::Over);
        assert!(matches!(at(2026, 6, 1, 12, 0, 0), Moment::Before(_)));
    }

    #[test]
    fn it_waits_for_a_pause_in_typing() {
        let mut card = NewYear::default();
        assert_eq!(card.pause_left(100.0), None, "nothing typed");
        card.typed = Some(100.0);
        assert_eq!(card.pause_left(101.0), Some(3.0));
        assert_eq!(card.pause_left(100.0 + PAUSE), None);
        assert!(!card.up());
    }

    #[test]
    fn rockets_burst_inside_the_picture_and_come_to_an_end() {
        let mut last = 0.0;
        for k in 0..ROCKETS {
            let (start, x, y, size, _) = rocket(k);
            assert!(start > last - APART && (0.0..60.0).contains(&start), "{k}");
            assert!((0.1..=0.9).contains(&x) && (0.1..=0.55).contains(&y) && (40.0..110.0).contains(&size), "{k}");
            last = start;
        }
        // Without motion, some are open.
        let open = (0..ROCKETS).filter(|k| (rocket(*k).0 + RISE..rocket(*k).0 + RISE + 0.6 * BURST).contains(&STILL)).count();
        assert!(open >= 2, "{open}");
    }
}
