//! What was played on this computer, while Settings → Registered Games'
//! detection is on: when each game was last played, and for how long on each of
//! the last [`DAYS_KEPT`] days. The detection thread (`crate::games`) keeps it
//! in a small file in the config folder; it never leaves the computer.
//! Registered Games shows it, and Recent Activity on your own profile.
//!
//! [`Reports`] is Discord's side of the same thing, with a switch of its own
//! there (off at first): Discord's desktop app tells Discord which game runs as
//! it starts, every half hour and as it ends, and Recent Activity, as others
//! see it on your profile, is made from that.

use crate::games::Playing;
use chrono::{DateTime, Datelike, Local};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

/// The config folder's play times.
const TIMES_FILE: &str = "play-time.json";
/// The config folder's games Discord was told are running.
const REPORTS_FILE: &str = "play-reports.json";
/// How many days' times are kept apart, today being one of them.
pub const DAYS_KEPT: i32 = 14;
/// The most games remembered: beyond them the longest not played goes.
const GAMES_KEPT: usize = 300;

/// A game played here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Played {
    pub name: String,
    /// Discord's ID for it, when it's in Discord's list.
    pub application_id: Option<String>,
    /// The program's file name, lowercase.
    pub exe: String,
    /// When it was last seen running (Unix seconds).
    pub last: i64,
    /// Seconds played in all.
    pub total: u64,
    /// Seconds played on each of the last days (the day's number, see
    /// [`day`]), the newest last.
    pub days: Vec<(i32, u32)>,
}

impl Played {
    /// A game in Discord's list is known by its ID there, another by its program.
    pub fn is(&self, application_id: Option<&str>, exe: &str) -> bool {
        self.application_id.as_deref() == application_id && (application_id.is_some() || self.exe == exe)
    }

    /// Seconds played in the last `days` days, `today` being one of them.
    pub fn over(&self, days: i32, today: i32) -> u64 {
        self.days.iter().filter(|(day, _)| (today - days + 1..=today).contains(day)).map(|(_, secs)| u64::from(*secs)).sum()
    }
}

/// The number of a day, as it is on this computer's clock.
pub fn day(at: DateTime<Local>) -> i32 {
    at.date_naive().num_days_from_ce()
}

/// A play time in Discord's short form ("45m", "5.2h", "12h"), for a badge.
pub fn short(secs: u64) -> String {
    let hours = secs as f64 / 3600.0;
    match secs {
        0..3570 => crate::i18n::trf("{n}m", &[("n", &((secs as f64 / 60.0).round() as u64))]),
        3570..35_820 => crate::i18n::trf("{n}h", &[("n", &format!("{hours:.1}").trim_end_matches(".0"))]),
        _ => crate::i18n::trf("{n}h", &[("n", &(hours.round() as u64))]),
    }
}

/// The games played here.
#[derive(Debug, Default)]
pub struct PlayTime {
    games: Vec<Played>,
}

impl PlayTime {
    pub fn load() -> Self {
        Self { games: read(TIMES_FILE) }
    }

    pub fn save(&self) {
        write(TIMES_FILE, &self.games);
    }

    /// `game` ran for `time` more, until `now` (just started: no time yet).
    pub fn played(&mut self, game: &Playing, time: Duration, now: DateTime<Local>) {
        let id = game.application_id.as_deref();
        let at = self.games.iter().position(|g| g.is(id, &game.exe)).unwrap_or_else(|| {
            self.games.push(Played { application_id: game.application_id.clone(), ..Default::default() });
            self.games.len() - 1
        });
        let today = day(now);
        let secs = time.as_secs_f64().round() as u32;
        let Some(played) = self.games.get_mut(at) else { return };
        (played.name, played.exe) = (game.name.clone(), game.exe.clone());
        played.last = now.timestamp();
        played.total += u64::from(secs);
        match played.days.last_mut() {
            Some((day, so_far)) if *day == today => *so_far += secs,
            _ if secs > 0 => played.days.push((today, secs)),
            _ => {}
        }
        // (A clock set back leaves days ahead of today: they go too.)
        played.days.retain(|(day, _)| (today - DAYS_KEPT + 1..=today).contains(day));
        if self.games.len() > GAMES_KEPT {
            self.games.sort_by_key(|g| std::cmp::Reverse(g.last));
            self.games.truncate(GAMES_KEPT);
        }
    }

    pub fn find(&self, application_id: Option<&str>, exe: &str) -> Option<&Played> {
        self.games.iter().find(|g| g.is(application_id, exe))
    }

    /// Every game, the last played first.
    pub fn latest(&self) -> Vec<Played> {
        let mut games = self.games.clone();
        games.sort_by_key(|g| std::cmp::Reverse(g.last));
        games
    }

    pub fn forget(&mut self, application_id: Option<&str>, exe: &str) {
        self.games.retain(|g| !g.is(application_id, exe));
    }
}

// ---- Told to Discord --------------------------------------------------------

/// What the requests are filed under, before the game's ID.
pub const REPORT_TAG: &str = "play-report:";
/// Discord hears of a running game this often.
const REPORT_EVERY: i64 = 30 * 60 * 1000;
/// A longer gap than this since the last time isn't counted as played.
const REPORT_LATE: i64 = REPORT_EVERY + 5 * 60 * 1000;

/// A running game Discord was told of.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    /// The account that told it.
    account: u64,
    application_id: String,
    exe_path: String,
    /// Until when its time was told (Unix ms); None after a failed request.
    told: Option<i64>,
    /// Discord's answer to the last one, sent along with the next.
    token: Option<String>,
    /// When it was last told, in this run of RustCord.
    #[serde(skip)]
    sent: i64,
}

/// What a report says besides its game.
pub struct Around {
    /// "Share my activity" is on, and you aren't invisible.
    pub share: bool,
    pub voice_channel: Option<String>,
    pub session: Option<String>,
}

/// The games Discord was told are running, as its desktop app keeps them
/// (`ActivityTrackingStore`).
#[derive(Debug, Default)]
pub struct Reports {
    open: Vec<Session>,
    /// The ones left from RustCord's last run were read.
    read: bool,
}

impl Reports {
    /// The `POST /activities` bodies `account` is to send now, each with its
    /// game's ID. `around` is only asked when there are some.
    pub fn due(&mut self, account: u64, playing: Option<&Playing>, now: i64, around: impl Fn() -> Around) -> Vec<(String, Value)> {
        let first = !std::mem::replace(&mut self.read, true);
        if first {
            self.open = read(REPORTS_FILE);
        }
        self.step(account, playing, now, first, around).inspect(|_| write(REPORTS_FILE, &self.open)).unwrap_or_default()
    }

    /// Drops what another account told: that isn't this one's to go on with.
    fn only(&mut self, account: u64) {
        self.open.retain(|s| s.account == account);
    }

    /// [`Self::due`] without its file: None when there is nothing to tell.
    fn step(&mut self, account: u64, playing: Option<&Playing>, now: i64, first: bool, around: impl Fn() -> Around) -> Option<Vec<(String, Value)>> {
        self.only(account);
        let game = playing.and_then(|p| Some((p.application_id.as_deref()?, p)));
        let runs = |s: &Session| game.is_some_and(|(id, _)| s.application_id == id);
        // (A game only known by its Steam number has no path to tell.)
        let new = game.filter(|(id, p)| !p.exe_path.is_empty() && !self.open.iter().any(|s| s.application_id == *id));
        if new.is_none() && self.open.iter().all(|s| runs(s) && !first && now - s.sent < REPORT_EVERY) {
            return None;
        }
        let around = around();
        let mut out = Vec::new();
        if first {
            // The time until RustCord was closed. A game that ended since is
            // then dropped without another word.
            out.extend(self.open.iter_mut().map(|s| s.report(now, false, &around)));
        }
        self.open.retain_mut(|s| {
            let still = runs(s);
            if !still && !first {
                out.push(s.report(now, true, &around));
            }
            still
        });
        out.extend(self.open.iter_mut().filter(|s| now - s.sent >= REPORT_EVERY).map(|s| s.report(now, false, &around)));
        if let Some((id, p)) = new {
            let mut session = Session { account, application_id: id.to_string(), exe_path: p.exe_path.clone(), told: Some(now), ..Default::default() };
            out.push(session.report(now, false, &around));
            self.open.push(session);
        }
        Some(out)
    }

    /// Discord's answer to a report. (After one that failed, the next counts
    /// its time from there.)
    pub fn answered(&mut self, application_id: &str, answer: &Result<Value, String>) {
        let Some(s) = self.open.iter_mut().find(|s| s.application_id == application_id) else { return };
        s.token = answer.as_ref().ok().and_then(|a| a["token"].as_str().map(String::from));
        if answer.is_err() {
            s.told = None;
        }
        write(REPORTS_FILE, &self.open);
    }

    /// Whether Discord was told of a running game.
    pub fn any(&self) -> bool {
        !self.open.is_empty()
    }

    /// Switched off: the ones running are closed.
    pub fn stop(&mut self, account: u64, now: i64, around: impl Fn() -> Around) -> Vec<(String, Value)> {
        self.only(account);
        let open = std::mem::take(self).open;
        if open.is_empty() {
            return Vec::new();
        }
        write::<Session>(REPORTS_FILE, &[]);
        let around = around();
        open.into_iter().map(|mut s| s.report(now, true, &around)).collect()
    }
}

impl Session {
    fn report(&mut self, now: i64, closed: bool, around: &Around) -> (String, Value) {
        let played = self.told.map_or(0, |told| now - told);
        let played = if (0..=REPORT_LATE).contains(&played) { played } else { 0 };
        let body = json!({
            "application_id": self.application_id,
            "token": self.token,
            "duration": played / 1000,
            "share_activity": around.share,
            "distributor": null,
            "closed": closed,
            "exePath": self.exe_path,
            "voice_channel_id": around.voice_channel,
            "session_id": around.session,
            "media_session_id": null,
        });
        (self.told, self.sent) = (Some(now), now);
        (self.application_id.clone(), body)
    }
}

// ---- Files --------------------------------------------------------------------

fn read<T: serde::de::DeserializeOwned>(file: &str) -> Vec<T> {
    let path = crate::paths::config_dir().map(|dir| dir.join(file));
    path.and_then(|path| std::fs::read(path).ok()).and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default()
}

fn write<T: Serialize>(file: &str, entries: &[T]) {
    // (The tests' games aren't the person's.)
    if cfg!(test) {
        return;
    }
    let Some(dir) = crate::paths::config_dir() else { return };
    if let Ok(json) = serde_json::to_vec(entries) {
        let _ = crate::games::write_replacing(&dir.join(file), &json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn game(id: Option<&str>, name: &str) -> Playing {
        Playing {
            name: name.into(),
            application_id: id.map(String::from),
            exe: format!("{name}.exe"),
            exe_path: format!("bin/{name}.exe"),
            pid: 1,
            since_ms: 0,
        }
    }

    fn at(day: u32, hour: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, day, hour, 0, 0).single().expect("a time")
    }

    const HOUR: Duration = Duration::from_secs(3600);

    /// Time adds up per day, and the last 7 and 14 days count today.
    #[test]
    fn play_time_is_kept_per_day() {
        let mut times = PlayTime::default();
        let solo = game(Some("1"), "solo");
        for (day, hours) in [(1, 5), (10, 1), (18, 2), (20, 3)] {
            times.played(&solo, Duration::ZERO, at(day, 8));
            for _ in 0..hours {
                times.played(&solo, HOUR, at(day, 12));
            }
        }
        let played = times.find(Some("1"), "").expect("the game");
        let today = day(at(20, 23));
        // (The 13th is seven days ago when today is the 20th.)
        assert_eq!([1, 7, 14].map(|days| played.over(days, today) / 3600), [3, 5, 6]);
        assert_eq!((played.total / 3600, played.last), (11, at(20, 12).timestamp()));
        assert_eq!(played.days.len(), 3, "the 1st is over 14 days ago: {:?}", played.days);
        // Not played for a while: nothing in the last days, still known.
        assert_eq!(played.over(14, today + 30), 0);
    }

    /// A game added by hand is known by its program, one in Discord's list by
    /// its ID; the last played comes first, and a forgotten one is gone.
    #[test]
    fn games_are_told_apart() {
        let mut times = PlayTime::default();
        times.played(&game(Some("1"), "solo"), HOUR, at(2, 9));
        times.played(&game(None, "solo"), HOUR, at(3, 9));
        times.played(&Playing { exe: "renamed.exe".into(), ..game(Some("1"), "solo") }, HOUR, at(4, 9));
        let names = |t: &PlayTime| t.latest().iter().map(|g| (g.application_id.is_some(), g.total / 3600)).collect::<Vec<_>>();
        assert_eq!(names(&times), [(true, 2), (false, 1)]);
        assert!(times.find(None, "other.exe").is_none());
        times.forget(Some("1"), "whatever.exe");
        assert_eq!(names(&times), [(false, 1)]);
    }

    #[test]
    fn times_read_short() {
        let read = [0, 90, 45 * 60, 3599, 3600, 5 * 3600 + 720, 12 * 3600 + 900].map(short);
        assert_eq!(read, ["0m", "2m", "45m", "1h", "1h", "5.2h", "12h"]);
    }

    /// Discord hears of a game as it starts, every half hour with the time
    /// since, and as it ends, with the token of its last answer.
    #[test]
    fn discord_hears_of_a_game_as_from_its_own_app() {
        const MINUTE: i64 = 60_000;
        let around = || Around { share: true, voice_channel: None, session: Some("s".into()) };
        let solo = game(Some("1"), "solo");
        let mut reports = Reports { read: true, ..Default::default() };
        assert_eq!(reports.step(7, None, 0, false, around), None);
        assert_eq!(reports.step(7, Some(&game(None, "by-hand")), 0, false, around), None, "Discord doesn't know it");
        let brief = |r: Option<Vec<(String, Value)>>| {
            r.map(|all| all.iter().map(|(id, b)| (id.clone(), b["duration"].as_i64(), b["closed"].as_bool(), b["token"].as_str().map(String::from))).collect::<Vec<_>>())
        };
        let start = reports.step(7, Some(&solo), 1000, false, around).expect("a report");
        assert_eq!(
            start[0].1,
            json!({"application_id": "1", "token": null, "duration": 0, "share_activity": true, "distributor": null, "closed": false, "exePath": "bin/solo.exe", "voice_channel_id": null, "session_id": "s", "media_session_id": null})
        );
        reports.answered("1", &Ok(json!({ "token": "t1" })));
        assert_eq!(reports.step(7, Some(&solo), 1000 + 29 * MINUTE, false, around), None);
        let half = brief(reports.step(7, Some(&solo), 1000 + 30 * MINUTE, false, around));
        assert_eq!(half, Some(vec![("1".into(), Some(1800), Some(false), Some("t1".into()))]));
        // It failed: the next one starts counting afresh.
        reports.answered("1", &Err("no connection".into()));
        let failed = brief(reports.step(7, Some(&solo), 1000 + 60 * MINUTE, false, around));
        assert_eq!(failed, Some(vec![("1".into(), Some(0), Some(false), None)]));
        reports.answered("1", &Ok(json!({ "token": "t2" })));
        // Another game takes its place.
        let next = brief(reports.step(7, Some(&game(Some("2"), "deep")), 1000 + 70 * MINUTE, false, around));
        assert_eq!(next, Some(vec![("1".into(), Some(600), Some(true), Some("t2".into())), ("2".into(), Some(0), Some(false), None)]));
        // Another account: it starts anew there, with nothing of the first one's.
        reports.answered("2", &Ok(json!({ "token": "t3" })));
        let other = brief(reports.step(8, Some(&game(Some("2"), "deep")), 1000 + 71 * MINUTE, false, around));
        assert_eq!(other, Some(vec![("2".into(), Some(0), Some(false), None)]));
        assert_eq!(brief(reports.step(7, None, 1000 + 72 * MINUTE, false, around)), None, "nor does the first one end it");
    }

    /// Games left from RustCord's last run are told once more (a long gap
    /// isn't played time) and dropped unless they still run.
    #[test]
    fn sessions_from_before_are_picked_up() {
        let around = || Around { share: false, voice_channel: Some("5".into()), session: None };
        let kept = |id: &str, told| Session { account: 7, application_id: id.into(), told: Some(told), token: Some(format!("t{id}")), ..Default::default() };
        let now = 100 * 60_000;
        let mut reports = Reports { open: vec![kept("1", now - 10 * 60_000), kept("2", 0)], read: true };
        let told = reports.step(7, Some(&game(Some("1"), "solo")), now, true, around).expect("reports");
        let durations: Vec<_> = told.iter().map(|(id, b)| (id.as_str(), b["duration"].as_i64(), b["closed"].as_bool())).collect();
        assert_eq!(durations, [("1", Some(600), Some(false)), ("2", Some(0), Some(false))]);
        assert_eq!(told[0].1["voice_channel_id"], "5");
        assert_eq!(reports.open.iter().map(|s| s.application_id.as_str()).collect::<Vec<_>>(), ["1"]);
        let closed = reports.stop(7, now + 60_000, around);
        assert_eq!((closed.len(), &closed[0].1["closed"], &closed[0].1["duration"]), (1, &json!(true), &json!(60)));
        assert!(reports.open.is_empty() && reports.stop(7, now, around).is_empty());
    }
}
