//! Quiet Mode (Settings → Notifications): no notifications, no message
//! sounds and no flashing taskbar button, while your status stays as it is.
//! What Do Not Disturb does on this PC, without anyone being told. Turned on
//! by hand, for a while or until it's turned off, or by itself at set hours.
//!
//! It is looked at when something is about to make itself heard; nothing
//! runs for it in between.

use chrono::{DateTime, Datelike, Duration, Local, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};

/// How many sets of hours can be kept.
pub const MAX_HOURS: usize = 6;
const DAY: u16 = 24 * 60;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Quiet {
    /// Turned on by hand, until `until` (in ms) if that's set.
    pub on: bool,
    pub until: Option<u64>,
    /// Turned off by hand during set hours: they rest until then (in ms).
    pub skip_until: Option<u64>,
    /// The hours it turns itself on.
    pub hours: Vec<Hours>,
    /// Calls ring all the same.
    pub calls: bool,
}

/// "Monday to Friday, 22:00 to 07:00": the days it starts on (bit 0 is
/// Monday) and the minutes of the day it starts and ends. An end before the
/// start is the next morning's; the same minute twice is a whole day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hours {
    pub days: u8,
    pub from: u16,
    pub to: u16,
}

impl Default for Hours {
    fn default() -> Self {
        Hours { days: 0b111_1111, from: 22 * 60, to: 7 * 60 }
    }
}

impl Hours {
    /// When the stretch that `now` lies in ends (None: it lies in none).
    fn end(&self, now: DateTime<Local>) -> Option<DateTime<Local>> {
        let (from, to) = (self.from % DAY, self.to % DAY);
        let minute = (now.hour() * 60 + now.minute()) as u16;
        let today = now.weekday().num_days_from_monday() as u8;
        let starts = |day: u8| self.days & (1 << (day % 7)) != 0;
        // (Started today, or yesterday and over midnight.)
        let days_left = if from < to {
            (starts(today) && (from..to).contains(&minute)).then_some(0)
        } else if starts(today) && minute >= from {
            Some(1)
        } else if starts(today + 6) && minute < to {
            Some(0)
        } else {
            None
        }?;
        let time = NaiveTime::from_hms_opt(u32::from(to / 60), u32::from(to % 60), 0)?;
        let end = (now.date_naive() + Duration::days(days_left)).and_time(time);
        // (A clock change may skip that very minute.)
        end.and_local_timezone(Local).earliest().or_else(|| (end + Duration::hours(1)).and_local_timezone(Local).earliest())
    }
}

impl Quiet {
    /// Until when it is quiet at `now`: None if it isn't, Some(None) for
    /// "until it's turned off".
    pub fn quiet_until(&self, now: DateTime<Local>) -> Option<Option<DateTime<Local>>> {
        let ms = u64::try_from(now.timestamp_millis()).unwrap_or(0);
        if self.on {
            match self.until {
                None => return Some(None),
                Some(until) if ms < until => return Some(DateTime::from_timestamp_millis(until as i64).map(|t| t.with_timezone(&Local))),
                _ => {}
            }
        }
        if self.skip_until.is_some_and(|until| ms < until) {
            return None;
        }
        self.hours.iter().filter_map(|h| h.end(now)).max().map(Some)
    }

    pub fn now(&self) -> bool {
        (self.on || !self.hours.is_empty()) && self.quiet_until(Local::now()).is_some()
    }

    /// On from `now`, for `seconds` (None: until it's turned off).
    pub fn turn_on(&mut self, now: DateTime<Local>, seconds: Option<i64>) {
        self.on = true;
        self.until = seconds.and_then(|s| u64::try_from((now + Duration::seconds(s)).timestamp_millis()).ok());
        self.skip_until = None;
    }

    /// Off: also what is left of the set hours it's in.
    pub fn turn_off(&mut self, now: DateTime<Local>) {
        self.on = false;
        self.until = None;
        self.skip_until = self.hours.iter().filter_map(|h| h.end(now)).max().and_then(|end| u64::try_from(end.timestamp_millis()).ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// A Monday (2026-06-01), `days` on, at `h:m`.
    fn at(days: i64, h: u32, m: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 6, 1, h, m, 0).unwrap() + Duration::days(days)
    }

    #[test]
    fn hours_run_over_midnight_into_the_day_after() {
        let nights = Hours { days: 0b001_1111, from: 22 * 60, to: 7 * 60 };
        assert_eq!(nights.end(at(0, 21, 59)), None);
        assert_eq!(nights.end(at(0, 22, 0)), Some(at(1, 7, 0)));
        assert_eq!(nights.end(at(1, 6, 59)), Some(at(1, 7, 0)));
        assert_eq!(nights.end(at(1, 7, 0)), None);
        // Friday's night ends on Saturday; Saturday has none of its own, and
        // Monday's early morning belongs to Sunday.
        assert_eq!(nights.end(at(5, 3, 0)), Some(at(5, 7, 0)));
        assert_eq!(nights.end(at(5, 23, 0)), None);
        assert_eq!(nights.end(at(7, 3, 0)), None);
    }

    #[test]
    fn hours_of_one_day_and_whole_days() {
        let school = Hours { days: 0b000_0001, from: 8 * 60, to: 13 * 60 + 30 };
        assert_eq!(school.end(at(0, 13, 29)), Some(at(0, 13, 30)));
        assert_eq!(school.end(at(0, 13, 30)), None);
        assert_eq!(school.end(at(1, 9, 0)), None);
        let sunday = Hours { days: 0b100_0000, from: 0, to: 0 };
        assert_eq!(sunday.end(at(6, 0, 0)), Some(at(7, 0, 0)));
        assert_eq!(sunday.end(at(6, 23, 59)), Some(at(7, 0, 0)));
        assert_eq!(sunday.end(at(7, 0, 0)), None);
    }

    #[test]
    fn turned_on_by_hand_it_ends_by_itself() {
        let mut q = Quiet::default();
        assert_eq!(q.quiet_until(at(0, 12, 0)), None);
        q.turn_on(at(0, 12, 0), Some(3600));
        assert_eq!(q.quiet_until(at(0, 12, 59)), Some(Some(at(0, 13, 0))));
        assert_eq!(q.quiet_until(at(0, 13, 0)), None);
        q.turn_on(at(0, 12, 0), None);
        assert_eq!(q.quiet_until(at(40, 0, 0)), Some(None));
        q.turn_off(at(0, 12, 0));
        assert_eq!(q.quiet_until(at(0, 12, 0)), None);
    }

    #[test]
    fn turned_off_during_set_hours_it_is_back_the_next_night() {
        let mut q = Quiet { hours: vec![Hours::default()], ..Default::default() };
        assert!(q.quiet_until(at(0, 23, 0)).is_some());
        q.turn_off(at(0, 23, 0));
        assert_eq!(q.quiet_until(at(1, 2, 0)), None);
        assert_eq!(q.quiet_until(at(1, 22, 30)), Some(Some(at(2, 7, 0))));
    }
}
