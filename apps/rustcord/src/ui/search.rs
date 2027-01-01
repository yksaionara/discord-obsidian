//! Searching messages: the search box (`field`), the list under it
//! (`suggest`), the Filters window, what was found (`results`), and what's
//! typed as a search. Filters
//! are typed among the words, as on Discord web: `from:name`, `in:channel`,
//! `has:image`, `mentions:name`, `before:`, `during:` and `after:` with a
//! date, `pinned:true`, `authorType:bot`. People and channels can also be
//! named by their ID.

mod days;
mod field;
mod filters;
mod names;
mod parts;
mod results;
mod suggest;

pub use filters::SearchFilters;
use names::Place;
use parts::{tokens, unquoted};
pub(super) use results::{jump_pill, pager_dock, PAGER_H, SEARCH_MAX_RESULTS, WIDTH as RESULTS_WIDTH};
pub use suggest::SearchSuggest;

use crate::app::RustCord;
use chrono::{Datelike, Days, Months, NaiveDate, TimeZone};
use discord::http::{SearchQuery, SearchSort};
use discord::model::{Id, Message, DISCORD_EPOCH};

/// A search as it was sent, so a page or another order can ask again.
#[derive(Clone)]
pub struct SearchSent {
    pub(super) gallery: Option<super::gallery::Tab>,
    pub guild: Option<Id>,
    pub channel: Id,
    /// Across all your DMs.
    pub dms: bool,
    pub filters: SearchQuery,
    /// The last total Discord gave for it: the pager stays while a page loads.
    pub total: Option<u64>,
    /// Show what people you blocked or ignore wrote, too.
    pub(super) show_hidden: bool,
}

impl SearchSent {
    pub(crate) fn place(&self) -> Option<Id> {
        crate::backend::search_place(self.guild, self.channel, self.dms)
    }
}

/// The search of a server or DM that was left: what's in the box, the
/// results and what was asked for them. Discord keeps one per server and DM.
pub struct SearchLeft {
    place: Id,
    input: String,
    results: Option<(String, Option<Result<(u64, Vec<Message>), String>>)>,
    sent: Option<SearchSent>,
}

/// How many places keep their search (a page of results each).
const SEARCHES_LEFT: usize = 8;

/// Is `url` a video or audio file of this message's (attached, or an embed's file)?
fn plays(m: &Message, url: &str) -> bool {
    m.attachments.iter().any(|a| a.url == url) || m.embeds.iter().filter_map(|e| e.video.as_ref()).any(|v| v.proxy_url.as_deref() == Some(url))
}

impl RustCord {
    /// Sends a search from its first page, in the order picked last (Discord
    /// web keeps it from one search to the next).
    pub(crate) fn run_search(&mut self, guild: Option<Id>, channel: Id, dms: bool, query: String, mut filters: SearchQuery) {
        filters.sort = self.search_sort;
        filters.offset = 0;
        self.send_search(SearchSent { guild, channel, dms, filters, total: None, gallery: None, show_hidden: false }, query);
    }

    /// The search showing, again: `offset` results in, in the order `sort`.
    pub(crate) fn search_again(&mut self, sort: SearchSort, offset: u32) {
        let (Some(mut sent), Some((query, _))) = (self.search_sent.clone(), self.search.clone()) else { return };
        if sent.filters.sort != sort {
            sent.total = None;
        }
        self.search_sort = sort;
        sent.filters.sort = sort;
        sent.filters.offset = offset;
        sent.show_hidden = false;
        self.send_search(sent, query);
    }

    /// Stops a video, audio file or voice message playing in a result, before
    /// the results go, unless the open channel's chat has the message too:
    /// nothing else could stop it.
    pub(crate) fn stop_search_players(&mut self) {
        let Some((_, Some(Ok((_, hits))))) = &self.search else { return };
        let playing = self.embed_view.as_ref().and_then(|v| v.playing).map(|((msg, _), _)| msg);
        let url = self.video_player.as_ref().map(|p| p.url.as_str());
        let chat = self.current_channel.and_then(|c| self.store.messages.get(&c)).map_or(&[][..], |c| &c.list[..]);
        let only_here = |plays: &dyn Fn(&Message) -> bool| hits.iter().any(plays) && !chat.iter().any(plays);
        let embed = playing.is_some_and(|id| only_here(&|m| m.id == id));
        let video = url.is_some_and(|url| only_here(&|m| plays(m, url)));
        let audio = self.audio.current.as_ref().is_some_and(|p| only_here(&|m| plays(m, &p.url)));
        // (Clicked, still downloading: it would start with nothing to stop it.)
        let audio_soon = self.audio.waiting_for.as_ref().is_some_and(|url| only_here(&|m| plays(m, url)));
        if let Some(v) = self.embed_view.as_mut().filter(|_| embed) {
            v.stop();
        }
        if video {
            self.video_player = None;
        }
        if audio {
            self.audio.current = None;
        }
        if audio_soon {
            self.audio.waiting_for = None;
        }
    }

    /// The search box and its results go with the server or DM you're in:
    /// leaving one puts its search away, coming back brings it back, as on
    /// Discord. (On Friends and the like there is no box: put away too.)
    pub(crate) fn search_follow(&mut self, channel: Option<Id>) {
        let place = channel.map(|c| self.search_place(c));
        if place == self.search_at {
            return;
        }
        if self.search.is_some() {
            self.stop_search_players();
        }
        self.search_filters = None;
        self.search_stop_waiting();
        self.search_suggest = Default::default();
        let (input, results, sent) = (std::mem::take(&mut self.search_input), self.search.take(), self.search_sent.take());
        if let Some(left) = self.search_at.filter(|_| !input.trim().is_empty() || results.is_some()) {
            self.searches_left.retain(|s| s.place != left);
            self.searches_left.push(SearchLeft { place: left, input, results, sent });
            if self.searches_left.len() > SEARCHES_LEFT {
                self.searches_left.remove(0);
            }
        }
        self.search_at = place;
        if let Some(i) = place.and_then(|p| self.searches_left.iter().position(|s| s.place == p)) {
            let back = self.searches_left.remove(i);
            (self.search_input, self.search, self.search_sent) = (back.input, back.results, back.sent);
        }
    }

    /// Results for a search whose server or DM was left before they came.
    pub(crate) fn search_result_left(&mut self, place: Option<Id>, query: String, filters: &SearchQuery, result: Result<(u64, Vec<Message>), String>) {
        let waiting = |s: &&mut SearchLeft| {
            s.results.as_ref().is_some_and(|(q, r)| *q == query && r.is_none()) && s.sent.as_ref().is_some_and(|s| s.place() == place && s.filters == *filters)
        };
        let Some(left) = self.searches_left.iter_mut().find(waiting) else { return };
        if let (Some(sent), Ok((total, _))) = (left.sent.as_mut(), &result) {
            sent.total = Some(*total);
        }
        left.results = Some((query, Some(result)));
    }

    /// Another account: no search of this one stays.
    pub(crate) fn forget_searches(&mut self) {
        self.search = None;
        self.search_sent = None;
        self.search_filters = None;
        self.search_input.clear();
        self.search_at = None;
        self.searches_left.clear();
    }

    pub(super) fn send_search(&mut self, sent: SearchSent, query: String) {
        self.stop_search_players();
        self.search = Some((query.clone(), None));
        self.backend.send(crate::backend::Command::Search { guild: sent.guild, channel: sent.channel, dms: sent.dms, query, filters: sent.filters.clone() });
        self.search_sent = Some(sent);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    From,
    In,
    Has,
    Mentions,
    Before,
    During,
    After,
    Pinned,
    AuthorType,
    /// Links to a website, attachments by their ending or name: Discord
    /// takes these three and offers them nowhere.
    LinkFrom,
    FileType,
    FileName,
}

impl Filter {
    const ALL: [Filter; 12] = [
        Filter::From,
        Filter::In,
        Filter::Has,
        Filter::Mentions,
        Filter::Before,
        Filter::During,
        Filter::After,
        Filter::Pinned,
        Filter::AuthorType,
        Filter::LinkFrom,
        Filter::FileType,
        Filter::FileName,
    ];

    fn key(self) -> &'static str {
        match self {
            Filter::From => "from:",
            Filter::In => "in:",
            Filter::Has => "has:",
            Filter::Mentions => "mentions:",
            Filter::Before => "before:",
            Filter::During => "during:",
            Filter::After => "after:",
            Filter::Pinned => "pinned:",
            Filter::AuthorType => "authorType:",
            Filter::LinkFrom => "linkFrom:",
            Filter::FileType => "fileType:",
            Filter::FileName => "fileName:",
        }
    }

    /// The filter a word starts with (case aside), and how long its name is.
    fn split(word: &str) -> Option<(Filter, usize)> {
        let starts = |key: &str| word.get(..key.len()).is_some_and(|head| head.eq_ignore_ascii_case(key));
        // ("on:" is another way to write "during:".)
        let on = starts("on:").then_some((Filter::During, 3));
        Filter::ALL.into_iter().find(|f| starts(f.key())).map(|f| (f, f.key().len())).or(on)
    }
}

/// `has:` as typed, in Discord's order, and as the API names it.
const HAS: [(&str, &str); 9] = [
    ("image", "image"),
    ("video", "video"),
    ("link", "link"),
    ("file", "file"),
    ("embed", "embed"),
    ("sound", "sound"),
    ("poll", "poll"),
    ("sticker", "sticker"),
    ("forward", "snapshot"),
];
const AUTHOR_TYPES: [&str; 3] = ["user", "bot", "webhook"];

/// `has:` or `authorType:`'s value as the API names it; with a "-" in front,
/// messages without it.
fn known_value<'a>(typed: &str, known: impl IntoIterator<Item = (&'a str, &'a str)>) -> Option<String> {
    let (not, name) = typed.strip_prefix('-').map_or(("", typed), |rest| ("-", rest));
    known.into_iter().find(|(n, _)| same(n, name)).map(|(_, api)| format!("{not}{api}"))
}

/// The filters and words of the box's text, values without their quotes.
fn words(text: &str) -> Vec<(Option<Filter>, String)> {
    tokens(text).into_iter().map(|t| (t.filter, if t.filter.is_some() { unquoted(t.value) } else { t.value.to_string() })).collect()
}

/// A name as a filter value: in quotes when it has spaces (or quotes).
fn filter_value(name: &str) -> String {
    if name.contains(|c: char| c.is_whitespace() || c == '"' || c == '\\') {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_string()
    }
}

fn same(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
const WEEKDAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

/// The days a date filter's value names: the first, and the one after the
/// last. Besides a day Discord takes a month, a year (2015 on), "today",
/// "yesterday", "week", "month", "year", and the name of a month (of this
/// year) or of a weekday (the last one there was).
fn date_span(v: &str, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    let day = |d: NaiveDate| Some((d, d.succ_opt()?));
    let month = |d: NaiveDate| Some((d, d.checked_add_months(Months::new(1))?));
    let year = |y: i32| Some((NaiveDate::from_ymd_opt(y, 1, 1)?, NaiveDate::from_ymd_opt(y + 1, 1, 1)?));
    let v = v.to_lowercase();
    if let Some(m) = MONTHS.iter().position(|m| *m == v) {
        return month(NaiveDate::from_ymd_opt(today.year(), m as u32 + 1, 1)?);
    }
    let weekday = today.weekday().num_days_from_sunday() as usize;
    if let Some(d) = WEEKDAYS.iter().position(|d| *d == v) {
        return day(today.checked_sub_days(Days::new(((weekday + 7 - d) % 7) as u64))?);
    }
    match v.as_str() {
        "today" => return day(today),
        "yesterday" => return day(today.pred_opt()?),
        "week" => {
            let first = today.checked_sub_days(Days::new(weekday as u64))?;
            return Some((first, first.checked_add_days(Days::new(7))?));
        }
        "month" => return month(today.with_day(1)?),
        "year" => return year(today.year()),
        _ => {}
    }
    if let Some(d) = ["%Y-%m-%d", "%Y/%m/%d"].iter().find_map(|f| NaiveDate::parse_from_str(&v, f).ok()) {
        return day(d);
    }
    if let Some(d) = NaiveDate::parse_from_str(&format!("{v}-1"), "%Y-%m-%d").ok().filter(|_| v.contains('-')) {
        return month(d);
    }
    v.parse().ok().filter(|y| (2015..=today.year()).contains(y)).and_then(year)
}

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// The first day of what a date filter names.
fn parse_date(v: &str) -> Option<NaiveDate> {
    date_span(v, today()).map(|(first, _)| first)
}

/// The first message ID of `day`, from your local midnight, as Discord web
/// works it out for `before:` / `during:` / `after:`.
fn day_start(day: NaiveDate) -> Option<Id> {
    let t = first_local_minute(day, |local| chrono::Local.from_local_datetime(&local).earliest())?;
    let ms = u64::try_from(t.timestamp_millis()).ok()?.checked_sub(DISCORD_EPOCH)?;
    Some(Id(ms << 22))
}

/// The first instant of `day` that `at` gives a local time for: midnight,
/// or the first minute after it when a daylight-saving jump skips midnight (as
/// it does in Santiago, Havana and Beirut). A date skipped whole (Samoa,
/// 2011-12-30) starts at the next day's midnight.
fn first_local_minute<T>(day: NaiveDate, at: impl Fn(chrono::NaiveDateTime) -> Option<T>) -> Option<T> {
    let midnight = day.and_hms_opt(0, 0, 0)?;
    (0..=24 * 60).find_map(|minute| at(midnight.checked_add_signed(chrono::Duration::minutes(minute))?))
}

/// Discord web keeps five searches per place (a server, or a DM).
const HISTORY_LEN: usize = 5;

/// Discord web's SEARCH_HISTORY_WEB_ADD_ITEM: `query` goes first; one that
/// only adds to the newest (typed on from it) replaces that one.
pub fn remember_search(history: &mut Vec<String>, query: &str) {
    let query = query.trim();
    if query.is_empty() {
        return;
    }
    if let Some(i) = history.iter().position(|q| q == query) {
        let q = history.remove(i);
        history.insert(0, q);
    } else if history.first().is_some_and(|first| !first.is_empty() && query.starts_with(first.as_str())) {
        history[0] = query.to_string();
    } else {
        history.insert(0, query.to_string());
    }
    history.truncate(HISTORY_LEN);
}

/// Whether the box's text asks for anything: `from:` alone doesn't yet.
pub(super) fn asks_something(text: &str) -> bool {
    words(text).iter().any(|(_, v)| !v.is_empty())
}

/// Adds a filter's value once: Discord refuses a search that names one
/// twice (400, "The set already contains this value"), as `from:a from:a` did.
fn once<T: PartialEq>(values: &mut Vec<T>, value: T) {
    if !values.contains(&value) {
        values.push(value);
    }
}

impl RustCord {
    /// The place a search from `ch` is made from.
    fn search_from(&self, ch: Id) -> Place<'_> {
        Place::new(&self.store, ch, self.cross_dm_search(ch))
    }

    /// Whether a search from `ch` looks through all your DMs: from a DM,
    /// with Discord's "By default, searching in DMs..." set to all of them
    /// (kept in your account, so Discord's apps do the same).
    pub fn cross_dm_search(&self, ch: Id) -> bool {
        self.store.channels.get(&ch).is_some_and(|c| c.guild_id.is_none()) && self.account_proto.bool(&[6, 36]).unwrap_or(false)
    }

    /// Where searches from `ch` are remembered: its server, the DM, or (a
    /// search across all DMs) one place for every DM, as on Discord.
    pub fn search_place(&self, ch: Id) -> Id {
        if self.cross_dm_search(ch) {
            return Id(0);
        }
        self.store.channels.get(&ch).and_then(|c| c.guild_id).unwrap_or(ch)
    }

    /// The searches made from `ch`'s server or DM, newest first.
    fn search_history(&self, ch: Id) -> &[String] {
        let place = self.search_place(ch);
        self.search_history.iter().find(|(p, _)| *p == place).map_or(&[], |(_, h)| h.as_slice())
    }

    /// Remember a search made from `ch` (kept with where you were, in nav.json).
    pub fn add_search_history(&mut self, ch: Id, query: &str) {
        let place = self.search_place(ch);
        let i = match self.search_history.iter().position(|(p, _)| *p == place) {
            Some(i) => i,
            None => {
                self.search_history.push((place, Vec::new()));
                self.search_history.len() - 1
            }
        };
        remember_search(&mut self.search_history[i].1, query);
        self.nav_dirty.set(Some(std::time::Instant::now()));
    }

    fn edit_search_history(&mut self, ch: Id, remove: Option<&str>) {
        let place = self.search_place(ch);
        if let (Some(q), Some((_, h))) = (remove, self.search_history.iter_mut().find(|(p, _)| *p == place)) {
            h.retain(|x| x != q);
        }
        // Cleared, or emptied: the place goes (as Discord deletes its entry).
        self.search_history.retain(|(p, h)| *p != place || (remove.is_some() && !h.is_empty()));
        self.nav_dirty.set(Some(std::time::Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_results_video_is_found_by_its_address() {
        let m: Message = serde_json::from_value(serde_json::json!({
            "id": "1", "channel_id": "2", "author": { "id": "3", "username": "a" }, "content": "", "timestamp": "2026-01-01T00:00:00+00:00",
            "attachments": [{ "id": "4", "filename": "a.mp4", "size": 1, "url": "https://x/a.mp4", "proxy_url": "https://p/a.mp4" }],
            "embeds": [{ "type": "video", "video": { "url": "https://x/b.mp4", "proxy_url": "https://p/b.mp4" } }],
        }))
        .unwrap();
        // An attachment plays from its own address, an embed's from Discord's copy.
        assert!(plays(&m, "https://x/a.mp4") && plays(&m, "https://p/b.mp4"));
        assert!(!plays(&m, "https://p/a.mp4") && !plays(&m, "https://x/b.mp4"));
    }

    #[test]
    fn search_history_is_kept_like_discords() {
        let mut h = Vec::new();
        for q in ["he", "hello", "cat", " dog ", "cat", "a", "b", "c"] {
            remember_search(&mut h, q);
        }
        // "hello" replaced "he"; "cat" moved up; five at most.
        assert_eq!(h, ["c", "b", "a", "cat", "dog"]);
        remember_search(&mut h, "   ");
        assert_eq!(h.len(), 5);
    }

    /// `from:a from:a` asks for a once: Discord refuses a set with a repeat.
    #[test]
    fn a_filter_value_is_sent_once() {
        let mut ids = Vec::new();
        for id in [Id(1), Id(2), Id(1)] {
            once(&mut ids, id);
        }
        assert_eq!(ids, [Id(1), Id(2)]);
        let q = SearchQuery { author_id: ids, ..Default::default() };
        assert!(q.to_query_string().starts_with("author_id=1&author_id=2&"));
    }

    #[test]
    fn filters_are_read_among_the_words() {
        // (How the text is cut up: see parts.rs.)
        assert_eq!(
            words("hello from: vr has:IMAGE world in:#general pinned:"),
            [
                (None, "hello".into()),
                (Some(Filter::From), "vr".into()),
                (Some(Filter::Has), "IMAGE".into()),
                (None, "world".into()),
                (Some(Filter::In), "#general".into()),
                (Some(Filter::Pinned), String::new()),
            ]
        );
        assert_eq!(Filter::split("AUTHORTYPE:bot"), Some((Filter::AuthorType, 11)));
        assert_eq!(Filter::split("on:today"), Some((Filter::During, 3)));
        // A name with spaces or quotes in it reads back as it was written.
        for name in ["Road Trip", r#"The "best" one"#, r"back\slash", "general"] {
            assert_eq!(words(&format!("in: {} hi", filter_value(name))), [(Some(Filter::In), name.to_string()), (None, "hi".into())]);
        }
    }

    #[test]
    fn a_value_can_be_left_out_too() {
        assert_eq!(known_value("Forward", HAS).as_deref(), Some("snapshot"));
        assert_eq!(known_value("-image", HAS).as_deref(), Some("-image"));
        assert_eq!(known_value("images", HAS), None);
    }

    #[test]
    fn dates_are_days_months_years_and_words() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        // A Monday.
        let today = day(2026, 12, 28);
        let span = |v: &str| date_span(v, today);
        assert_eq!(span("2026-01-02"), Some((day(2026, 1, 2), day(2026, 1, 3))));
        assert_eq!(span("2026/1/2"), Some((day(2026, 1, 2), day(2026, 1, 3))));
        assert_eq!(span("2026-11"), Some((day(2026, 11, 1), day(2026, 12, 1))));
        assert_eq!(span("2025"), Some((day(2025, 1, 1), day(2026, 1, 1))));
        assert_eq!(span("Today"), Some((today, day(2026, 12, 29))));
        assert_eq!(span("yesterday"), Some((day(2026, 12, 27), today)));
        assert_eq!(span("week"), Some((day(2026, 12, 27), day(2027, 1, 3))));
        assert_eq!(span("month"), Some((day(2026, 12, 1), day(2027, 1, 1))));
        assert_eq!(span("year"), Some((day(2026, 1, 1), day(2027, 1, 1))));
        assert_eq!(span("march"), Some((day(2026, 3, 1), day(2026, 4, 1))));
        // The last Friday there was, and today when it's a Monday.
        assert_eq!(span("friday"), Some((day(2026, 12, 25), day(2026, 12, 26))));
        assert_eq!(span("monday"), Some((today, day(2026, 12, 29))));
        for not in ["", "2014", "2027", "soon", "2026-13-01", "12"] {
            assert_eq!(span(not), None, "{not}");
        }
    }

    #[test]
    fn a_day_starts_at_local_midnight() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let id = day_start(day).unwrap();
        let ms = (id.0 >> 22) + DISCORD_EPOCH;
        let back = chrono::DateTime::from_timestamp_millis(ms as i64).unwrap().with_timezone(&chrono::Local);
        assert_eq!(back.date_naive(), day);
        assert_eq!(back.format("%H:%M:%S").to_string(), "00:00:00");
        assert_eq!(id.0 & ((1 << 22) - 1), 0);
    }

    #[test]
    fn a_day_whose_midnight_is_skipped_starts_at_the_first_minute_after() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        let midnight = day.and_hms_opt(0, 0, 0).unwrap();
        // A timezone that jumps from 23:59 the night before to 01:00, as Havana
        // (8 March 2026), Santiago (6 September 2026) and Beirut (29 March 2026) do.
        let skips_midnight = |local: chrono::NaiveDateTime| (local.time() >= midnight.time() + chrono::Duration::hours(1)).then_some(local);
        assert_eq!(first_local_minute(day, skips_midnight), day.and_hms_opt(1, 0, 0));
        // A normal day still starts at midnight.
        assert_eq!(first_local_minute(day, Some), Some(midnight));
        // A date skipped whole, as Samoa skipped 30 December 2011, starts the next day.
        let skipped_day = chrono::NaiveDate::from_ymd_opt(2011, 12, 30).unwrap();
        let after_skip = skipped_day.and_hms_opt(0, 0, 0).unwrap() + chrono::Duration::days(1);
        assert_eq!(first_local_minute(skipped_day, |local| (local >= after_skip).then_some(local)), Some(after_skip));
    }
}
