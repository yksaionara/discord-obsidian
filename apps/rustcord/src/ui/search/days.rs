//! Discord's calendar, which the search box and the Filters window pick a day
//! from (its CalendarPicker, read from Discord web 2026-12-28): the month
//! between two arrows, a line, the weekdays, and six weeks of 40 px days.

use crate::style::{icon, icon_font, Theme};
use chrono::{Datelike, Days, Months, NaiveDate};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Rect, Sense, Stroke, Ui};

/// The first day it offers: Discord's launch. (The last is today.)
pub(super) fn first_day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2015, 5, 15).unwrap_or_default()
}

const DAY: f32 = 40.0;
/// Round the month: 20 px, and 17 px more at its sides.
const PAD: f32 = 20.0;
const HEAD_H: f32 = 82.0;
/// Its size on the page.
pub(super) const SIZE: egui::Vec2 = vec2(2.0 * (PAD + 17.0) + 7.0 * DAY, 2.0 * PAD + HEAD_H + 6.0 * DAY);

/// The first of `day`'s month.
fn first_of(day: NaiveDate) -> NaiveDate {
    day.with_day(1).unwrap_or(day)
}

/// The six weeks shown for `month` start on this day.
fn sheet_starts(month: NaiveDate, sunday_first: bool) -> NaiveDate {
    let first = first_of(month);
    let into_week = if sunday_first { first.weekday().num_days_from_sunday() } else { first.weekday().num_days_from_monday() };
    first.checked_sub_days(Days::new(into_week.into())).unwrap_or(first)
}

/// The calendar at the top left of `ui`, on the month of the day in
/// `month`, with `chosen` marked. The day clicked, if one was.
pub(super) fn calendar(ui: &mut Ui, t: &Theme, id: egui::Id, month: &mut NaiveDate, chosen: NaiveDate) -> Option<NaiveDate> {
    let today = super::today();
    let first = first_of(*month);
    let (r, _) = ui.allocate_exact_size(SIZE, Sense::hover());
    let left = r.left() + PAD + 17.0;
    let across = left..=left + 7.0 * DAY;
    // The month, and the arrows to the ones beside it that have days to pick.
    let title = crate::dates::month_title(first).to_uppercase();
    ui.painter().text(pos2(r.center().x, r.top() + PAD + 10.0), Align2::CENTER_CENTER, title, crate::style::bold_font(13.0), t.header_primary);
    let line = Stroke::new(1.0_f32, t.border_subtle);
    ui.painter().hline(across, r.top() + PAD + 40.5, line);
    let before = first.pred_opt().filter(|d| *d >= first_day());
    let after = first.checked_add_months(Months::new(1)).filter(|d| *d <= today);
    for (to, x, glyph, name) in [(before, r.left() + PAD + 9.0, icon::CHEVRON_SMALL_LEFT, "Previous Month"), (after, r.right() - PAD - 9.0, icon::CHEVRON_SMALL_RIGHT, "Next Month")] {
        let Some(to) = to else { continue };
        let b = Rect::from_center_size(pos2(x, r.top() + PAD + 9.0), vec2(18.0, 18.0));
        let resp = ui.interact(b.expand(4.0), id.with(name), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        crate::ui::a11y(&resp, egui::WidgetType::Button, crate::i18n::tr(name));
        ui.painter().rect_stroke(b.shrink(0.5), 2.0, line);
        ui.painter().text(b.center(), Align2::CENTER_CENTER, glyph, icon_font(16.0), if resp.hovered() { t.interactive_hover } else { t.interactive_normal });
        if resp.clicked() {
            *month = to;
        }
    }
    let sunday_first = crate::ui::mentions::sunday_first();
    for column in 0..7 {
        let name = crate::dates::weekday_letters((column + usize::from(!sunday_first)) % 7).to_uppercase();
        let at = pos2(left + (column as f32 + 0.5) * DAY, r.top() + PAD + 57.5);
        ui.painter().text(at, Align2::CENTER_CENTER, name, crate::style::medium(13.0), t.text_muted);
    }
    let sheet = Rect::from_min_size(pos2(left, r.top() + PAD + HEAD_H), vec2(7.0 * DAY, 6.0 * DAY));
    let mut picked = None;
    for (i, day) in sheet_starts(first, sunday_first).iter_days().take(42).enumerate() {
        let (column, week) = (i % 7, i / 7);
        let cell = Rect::from_min_size(sheet.min + vec2(column as f32 * DAY, week as f32 * DAY), vec2(DAY, DAY));
        let open = (first_day()..=today).contains(&day);
        let here = day.month() == first.month();
        let resp = ui.interact(cell, id.with(day), if open { Sense::click() } else { Sense::hover() });
        crate::ui::a11y(&resp, egui::WidgetType::Button, day.format("%Y-%m-%d"));
        let over = open && resp.hovered();
        if over {
            ui.painter().rect_filled(cell, 0.0, t.accent);
        } else if !open {
            ui.painter().rect_filled(cell, 0.0, crate::style::overlay(0.06));
        }
        let color = match (over, open && here) {
            (true, _) => Color32::WHITE,
            (_, true) => t.header_primary,
            _ => t.header_primary.gamma_multiply(0.3),
        };
        ui.painter().text(cell.center(), Align2::CENTER_CENTER, day.day(), crate::style::medium(13.0), color);
        if day == chosen && !over {
            ui.painter().rect_filled(cell.with_min_y(cell.bottom() - 3.0), 0.0, t.accent);
        }
        if open && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            picked = Some(day);
        }
    }
    // One line between two days, and round the sheet.
    for column in 0..=7 {
        ui.painter().vline((sheet.left() + column as f32 * DAY).floor() + 0.5, sheet.y_range(), line);
    }
    for week in 0..=6 {
        ui.painter().hline(sheet.x_range(), (sheet.top() + week as f32 * DAY).floor() + 0.5, line);
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_months_sheet_starts_on_the_weeks_first_day() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        // December 2026 starts on a Tuesday, and November on a Sunday.
        assert_eq!(sheet_starts(day(2026, 12, 28), true), day(2026, 11, 29));
        assert_eq!(sheet_starts(day(2026, 12, 28), false), day(2026, 11, 30));
        assert_eq!(sheet_starts(day(2026, 11, 3), true), day(2026, 11, 1));
        assert_eq!(sheet_starts(day(2026, 11, 3), false), day(2026, 10, 26));
        // Six weeks hold every month.
        for month in 1..=12 {
            for sunday_first in [true, false] {
                let last = day(2026, month, 1).checked_add_months(Months::new(1)).unwrap().pred_opt().unwrap();
                assert!((last - sheet_starts(last, sunday_first)).num_days() < 42);
            }
        }
    }
}
