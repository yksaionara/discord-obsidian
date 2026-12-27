//! The search box's filters and the list of suggestions under it, as Discord
//! web has them (measured 2026-12-04). Filters are typed among the words:
//! `from:name`, `in:channel`, `has:image`, `mentions:name`, `before:`,
//! `during:` and `after:` with a date, `pinned:true`, `authorType:bot`.

mod filters;

pub use filters::SearchFilters;

use crate::app::RustCord;
use discord::http::{SearchQuery, SearchSort};
use discord::model::{Id, Message, User, DISCORD_EPOCH};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Key, Modifiers, Order, Rect, Sense, Stroke};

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

impl SearchSuggest {
    // Discord batches gateway member queries after 200 ms of quiet.
    fn member_delay(&mut self, guild: Id, value: &str, now: std::time::Instant) -> Option<std::time::Duration> {
        if self.asked.as_ref().is_some_and(|(g, q)| *g == guild && q == value) {
            self.pending = None;
            return None;
        }
        let delay = std::time::Duration::from_millis(200);
        if let Some((g, q, at)) = &self.pending {
            if *g == guild && q == value {
                let left = delay.saturating_sub(now.duration_since(*at));
                if left.is_zero() {
                    self.asked = self.pending.take().map(|(g, q, _)| (g, q));
                }
                return Some(left);
            }
        }
        self.pending = Some((guild, value.to_owned(), now));
        Some(delay)
    }
}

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
        self.send_search(SearchSent { guild, channel, dms, filters, total: None, gallery: None }, query);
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
    pub(crate) fn search_result_left(&mut self, query: String, filters: &SearchQuery, result: Result<(u64, Vec<Message>), String>) {
        let waiting = |s: &&mut SearchLeft| {
            s.results.as_ref().is_some_and(|(q, r)| *q == query && r.is_none()) && s.sent.as_ref().is_some_and(|s| s.filters == *filters)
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
}

impl Filter {
    const ALL: [Filter; 9] =
        [Filter::From, Filter::In, Filter::Has, Filter::Mentions, Filter::Before, Filter::During, Filter::After, Filter::Pinned, Filter::AuthorType];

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
        }
    }

    /// The filter a word starts with (case aside), and the rest of it.
    fn split(word: &str) -> Option<(Filter, &str)> {
        Filter::ALL.into_iter().find_map(|f| {
            let k = f.key();
            let head = word.get(..k.len())?;
            head.eq_ignore_ascii_case(k).then(|| (f, &word[k.len()..]))
        })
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

/// Walk the same token boundaries for submission and autocomplete. Keep
/// offsets into the input so replacing a suggestion preserves its prefix.
fn tokens(text: &str) -> impl Iterator<Item = (usize, Option<Filter>, &str)> {
    let mut it = text.split_whitespace().peekable();
    let offset = |word: &str| word.as_ptr() as usize - text.as_ptr() as usize;
    std::iter::from_fn(move || {
        let word = it.next()?;
        let start = offset(word);
        let Some((filter, mut value)) = Filter::split(word) else { return Some((start, None, word)) };
        if value.is_empty() {
            if let Some(next) = it.next_if(|next| Filter::split(next).is_none()) {
                value = next;
            }
        }
        if value.starts_with('"') {
            let begin = offset(value);
            while !(value.len() > 1 && value.ends_with('"')) {
                let Some(next) = it.next() else {
                    value = &text[begin..];
                    break;
                };
                value = &text[begin..offset(next) + next.len()];
            }
        }
        Some((start, Some(filter), value))
    })
}

fn words(text: &str) -> Vec<(Option<Filter>, String)> {
    tokens(text).map(|(_, filter, value)| {
        let value = if filter.is_some() && value.starts_with('"') {
            value.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches('"').to_owned()
        } else {
            value.to_owned()
        };
        (filter, value)
    }).collect()
}

/// A name as a filter value: in quotes when it has spaces.
fn filter_value(name: &str) -> String {
    if name.contains(char::is_whitespace) {
        format!("\"{name}\"")
    } else {
        name.to_string()
    }
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn parse_date(v: &str) -> Option<chrono::NaiveDate> {
    ["%Y-%m-%d", "%Y/%m/%d"].iter().find_map(|f| chrono::NaiveDate::parse_from_str(v, f).ok())
}

/// The first message ID of `day`, from your local midnight, as Discord web
/// works it out for `before:` / `during:` / `after:`.
fn day_start(day: chrono::NaiveDate) -> Option<Id> {
    let t = day.and_hms_opt(0, 0, 0)?.and_local_timezone(chrono::Local).earliest()?;
    let ms = u64::try_from(t.timestamp_millis()).ok()?.checked_sub(DISCORD_EPOCH)?;
    Some(Id(ms << 22))
}

/// Prefix to retain, filter and value currently being typed.
fn current(text: &str) -> (&str, Option<Filter>, &str) {
    let Some((start, filter, value)) = tokens(text).last() else { return (text, None, "") };
    if !value.is_empty() && text.ends_with(char::is_whitespace) && !value.ends_with(char::is_whitespace) {
        return (text, None, "");
    }
    let value = if filter.is_some() && value.starts_with('"') { value.trim_matches('"') } else { value };
    (&text[..start], filter, value)
}

/// One row of the list.
enum Row {
    /// A filter to start: icon, what it does, its key, what follows the key.
    Filter { filter: Option<Filter>, icon: Option<&'static str>, title: &'static str, key: &'static str, hint: &'static str },
    User(User, Option<String>),
    Channel(String),
    Value(String),
    /// A search made here before (Discord web's "History").
    History(String),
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

/// The list's state between frames.
#[derive(Default)]
pub struct SearchSuggest {
    pub open: bool,
    /// The row chosen with the arrow keys.
    highlight: Option<usize>,
    /// Rows shown last frame (for the arrow keys).
    len: usize,
    /// Where the list was last frame: a press there keeps it open.
    rect: Option<Rect>,
    /// The member search last asked of the gateway for `from:` / `mentions:`.
    asked: Option<(Id, String)>,
    pending: Option<(Id, String, std::time::Instant)>,
    /// A search picked from the history: run it.
    pub run: bool,
}

/// Adds a filter's value once: Discord refuses a search that names one
/// twice (400, "The set already contains this value"), as `from:a from:a` did.
fn once<T: PartialEq>(values: &mut Vec<T>, value: T) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// The list: 356 px wide, its right edge 4 px inside the box's and its top
/// 8 px under it; 44 px filter rows 4 px apart, 12 px / 8 px padding.
const LIST_W: f32 = 356.0;
const FILTER_ROW_H: f32 = 44.0;
const VALUE_ROW_H: f32 = 36.0;
const MAX_VALUES: usize = 10;

impl RustCord {
    /// What the search box's text asks Discord for, or what in it can't be
    /// asked ("Couldn't find …").
    pub(super) fn search_query(&self, ch: Id, text: &str) -> Result<SearchQuery, String> {
        let mut q = SearchQuery::default();
        let mut content = Vec::new();
        for (filter, v) in words(text) {
            let Some(filter) = filter else {
                content.push(v);
                continue;
            };
            if v.is_empty() {
                continue;
            }
            match filter {
                Filter::From | Filter::Mentions => {
                    let id = self.search_user(ch, &v).ok_or_else(|| crate::i18n::trf("Couldn't find anyone called \"{name}\".", &[("name", &v)]))?;
                    if filter == Filter::From {
                        once(&mut q.author_id, id);
                    } else {
                        once(&mut q.mentions, id);
                    }
                }
                Filter::In if self.cross_dm_search(ch) => {
                    let id = self.dm_pool().into_iter().find(|(_, n)| same(n, &v)).map(|(id, _)| id);
                    once(&mut q.channel_id, id.ok_or_else(|| crate::i18n::trf("Couldn't find a DM called \"{name}\".", &[("name", &v)]))?);
                }
                Filter::In => {
                    let name = v.trim_start_matches('#');
                    let id = self.channel_pool(ch).into_iter().find(|c| c.name.as_deref().is_some_and(|n| same(n, name))).map(|c| c.id);
                    once(&mut q.channel_id, id.ok_or_else(|| crate::i18n::trf("Couldn't find a channel called \"{name}\".", &[("name", &name)]))?);
                }
                Filter::Has => {
                    let api = HAS.iter().find(|(typed, _)| same(typed, &v)).map(|(_, api)| api.to_string());
                    once(&mut q.has, api.ok_or_else(|| format!("has: can be {}.", HAS.map(|(t, _)| t).join(", ")))?);
                }
                Filter::Before | Filter::During | Filter::After => {
                    let today = chrono::Local::now().date_naive().format("%Y-%m-%d");
                    let day = parse_date(&v).ok_or_else(|| format!("\"{v}\" isn't a date. Dates look like {today}."))?;
                    let (start, next) = (day_start(day), day.succ_opt().and_then(day_start));
                    // Several dates narrow it down, as on Discord.
                    let earlier = |a: Option<Id>, b: Option<Id>| a.into_iter().chain(b).min();
                    let later = |a: Option<Id>, b: Option<Id>| a.into_iter().chain(b).max();
                    match filter {
                        Filter::Before => q.max_id = earlier(q.max_id, start),
                        Filter::After => q.min_id = later(q.min_id, next),
                        _ => {
                            q.min_id = later(q.min_id, start);
                            q.max_id = earlier(q.max_id, next);
                        }
                    }
                }
                Filter::Pinned => {
                    let pinned = match v.to_lowercase().as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err("pinned: is true or false.".into()),
                    };
                    // Discord keeps "true" if both are given.
                    q.pinned = Some(q.pinned.unwrap_or(false) || pinned);
                }
                Filter::AuthorType => {
                    let kind = AUTHOR_TYPES.iter().find(|t| same(t, &v)).ok_or_else(|| "authorType: is user, bot or webhook.".to_string())?;
                    once(&mut q.author_type, kind.to_string());
                }
            }
        }
        q.content = content.join(" ");
        Ok(q)
    }

    /// Someone named in `from:` / `mentions:`: by username, then by display
    /// name or server nickname.
    fn search_user(&self, ch: Id, name: &str) -> Option<Id> {
        let name = name.trim_start_matches('@');
        let pool = self.mention_pool(ch);
        let by_username = pool.iter().find(|(u, _)| same(&u.username, name)).map(|(u, _)| u.id);
        let by_name = || {
            pool.iter()
                .find(|(u, nick)| u.global_name.as_deref().is_some_and(|g| same(g, name)) || nick.as_deref().is_some_and(|n| same(n, name)))
                .map(|(u, _)| u.id)
        };
        let anyone = || self.store.users.values().find(|u| same(&u.username, name)).map(|u| u.id);
        by_username.or_else(by_name).or_else(anyone)
    }

    /// Whether a search from `ch` looks through all your DMs: from a DM,
    /// with Discord's "By default, searching in DMs..." set to all of them
    /// (kept in your account, so Discord's apps do the same).
    pub fn cross_dm_search(&self, ch: Id) -> bool {
        self.store.channels.get(&ch).is_some_and(|c| c.guild_id.is_none()) && self.account_proto.bool(&[6, 36]).unwrap_or(false)
    }

    /// The DMs `in:` can name in a search across all DMs, by the names
    /// Discord takes: a DM by the other person's username, a group by its
    /// name.
    fn dm_pool(&self) -> Vec<(Id, String)> {
        let name = |id: Id| {
            let c = self.store.channels.get(&id)?;
            match c.kind {
                discord::model::channel_kind::DM => c.recipients.first().map(|u| u.username.clone()),
                _ => Some(crate::store::Store::channel_label(c)),
            }
        };
        self.store.dm_list().iter().copied().filter_map(|id| Some((id, name(id)?))).collect()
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

    /// The list's rows for the search box's text.
    fn search_rows(&self, ch: Id, text: &str) -> Vec<Row> {
        // Streamer Mode hiding personal information takes away what names
        // people and DMs, as Discord's search does: no from: or mentions:,
        // no in: across DMs, and no history.
        let hiding = crate::streamer::hides_personal();
        let in_guild = self.store.channels.get(&ch).is_some_and(|c| c.guild_id.is_some()) || (self.cross_dm_search(ch) && !hiding);
        let (_, filter, value) = current(text);
        let q = value.to_lowercase();
        let Some(filter) = filter else {
            // Discord's "Filters", narrowed to the keys a word starts.
            let row = |filter: Filter, icon: Option<&'static str>, title: &'static str, hint: &'static str| Row::Filter {
                filter: Some(filter),
                icon,
                title,
                key: filter.key(),
                hint,
            };
            let mut rows = Vec::new();
            if !hiding {
                rows.push(row(Filter::From, Some("account"), "From a specific user", "user"));
            }
            if in_guild {
                rows.push(row(Filter::In, Some("#"), "Sent in a specific channel", "channel"));
            }
            rows.push(row(Filter::Has, Some("search-has"), "Includes a specific type of data", "link, embed or file"));
            if !hiding {
                rows.push(row(Filter::Mentions, Some("search-at"), "Mentions a specific user", "user"));
            }
            let more = [
                row(Filter::Before, None, "When the message was sent", "specific date"),
                row(Filter::During, None, "When the message was sent", "specific date"),
                row(Filter::After, None, "When the message was sent", "specific date"),
                row(Filter::Pinned, None, "If the message is pinned or not", "true or false"),
                row(Filter::AuthorType, None, "Sent by any of the selected types of author", "user, bot or webhook"),
            ];
            if !q.is_empty() {
                // "be" → before:. Words that start no filter get no list.
                rows.extend(more);
                rows.retain(|r| matches!(r, Row::Filter { key, .. } if key.to_lowercase().starts_with(&q)));
            } else {
                rows.push(Row::Filter { filter: None, icon: Some("search-more"), title: "More filters", key: "", hint: "dates, author type, and more" });
            }
            // Nothing typed yet: your last searches here come first.
            if text.trim().is_empty() && !hiding {
                let history = self.search_history(ch).iter().map(|q| Row::History(q.clone()));
                rows.splice(0..0, history);
            }
            return rows;
        };
        match filter {
            // (Streamer Mode: no people to pick, and no DMs.)
            Filter::From | Filter::Mentions if hiding => Vec::new(),
            Filter::In if hiding && !in_guild => Vec::new(),
            Filter::From | Filter::Mentions => {
                let q = q.trim_start_matches('@');
                let rank = |u: &User, nick: &Option<String>| -> Option<u8> {
                    let names = [Some(u.username.as_str()), u.global_name.as_deref(), nick.as_deref()];
                    let names = names.iter().flatten().map(|n| n.to_lowercase());
                    let names: Vec<String> = names.collect();
                    if names.iter().any(|n| n.starts_with(q)) {
                        Some(0)
                    } else if names.iter().any(|n| n.contains(q)) {
                        Some(1)
                    } else {
                        None
                    }
                };
                let mut users: Vec<(u8, User, Option<String>)> =
                    self.mention_pool(ch).into_iter().filter_map(|(u, nick)| Some((rank(&u, &nick)?, u, nick))).collect();
                users.sort_by_key(|(r, _, _)| *r);
                users.into_iter().take(MAX_VALUES).map(|(_, u, nick)| Row::User(u, nick)).collect()
            }
            Filter::In if self.cross_dm_search(ch) => {
                let names = self.dm_pool().into_iter().map(|(_, n)| n).filter(|n| n.to_lowercase().contains(&q));
                names.take(MAX_VALUES).map(Row::Channel).collect()
            }
            Filter::In => {
                let q = q.trim_start_matches('#');
                let pool = self.channel_pool(ch);
                let names = pool.iter().filter_map(|c| c.name.clone()).filter(|n| n.to_lowercase().contains(q));
                names.take(MAX_VALUES).map(Row::Channel).collect()
            }
            Filter::Has => HAS.iter().filter(|(t, _)| t.starts_with(&q)).map(|(t, _)| Row::Value(t.to_string())).collect(),
            Filter::Pinned => ["true", "false"].iter().filter(|v| v.starts_with(&q)).map(|v| Row::Value(v.to_string())).collect(),
            Filter::AuthorType => AUTHOR_TYPES.iter().filter(|v| v.starts_with(&q)).map(|v| Row::Value(v.to_string())).collect(),
            Filter::Before | Filter::During | Filter::After => {
                // Today and yesterday, written the way a date is typed.
                let today = chrono::Local::now().date_naive();
                let days = [Some(today), today.pred_opt()];
                let dates = days.into_iter().flatten().map(|d| d.format("%Y-%m-%d").to_string());
                dates.filter(|d| d.starts_with(&q)).map(Row::Value).collect()
            }
        }
    }

    /// Arrow keys, Enter and Tab for the list, taken before the search box
    /// sees them. The row picked with Enter or Tab, if any, and whether
    /// Enter picked it: that searches with it at once, as on Discord.
    pub(super) fn search_keys(&mut self, ctx: &egui::Context, box_id: egui::Id) -> Option<(usize, bool)> {
        let s = &mut self.search_suggest;
        if !s.open || s.len == 0 || !ctx.memory(|m| m.has_focus(box_id)) {
            return None;
        }
        let (down, up, enter, tab) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                s.highlight.is_some() && i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Tab),
            )
        });
        if down {
            s.highlight = Some(s.highlight.map_or(0, |h| (h + 1) % s.len));
        }
        if up {
            s.highlight = Some(s.highlight.map_or(s.len - 1, |h| (h + s.len - 1) % s.len));
        }
        if enter {
            return s.highlight.map(|h| (h, true));
        }
        tab.then(|| (s.highlight.unwrap_or(0), false))
    }

    /// The list under the search box (`bar`), while the box is in use.
    /// `picked`: a row chosen with the keyboard this frame.
    pub(super) fn search_suggest_ui(&mut self, ctx: &egui::Context, bar: Rect, ch: Id, box_id: egui::Id, picked: Option<(usize, bool)>) {
        let focused = ctx.memory(|m| m.has_focus(box_id));
        let s = &mut self.search_suggest;
        if focused {
            s.open = true;
        } else if s.open {
            // A press on the list takes the focus from the box: stay open for it.
            let pressed_off = ctx.input(|i| i.pointer.any_pressed() && i.pointer.press_origin().is_some_and(|p| !s.rect.is_some_and(|r| r.contains(p))));
            let escape = ctx.input(|i| i.key_pressed(Key::Escape));
            if pressed_off || escape || !ctx.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
                s.open = false;
            }
        }
        if !s.open {
            *s = SearchSuggest { asked: s.asked.take(), ..Default::default() };
            return;
        }
        let text = &self.search_input;
        let query = match current(text) {
            (_, Some(Filter::From | Filter::Mentions), value) => value.trim_start_matches('@'),
            _ => "",
        };
        if let Some(guild) = self.store.channels.get(&ch).and_then(|c| c.guild_id).filter(|_| !query.is_empty()) {
            if let Some(delay) = s.member_delay(guild, query, std::time::Instant::now()) {
                if delay.is_zero() {
                    self.backend.send(crate::backend::Command::SearchMembers { guild, query: query.to_owned() });
                } else {
                    ctx.request_repaint_after(delay);
                }
            }
        } else {
            s.pending = None;
        }
        let rows = self.search_rows(ch, text);
        self.search_suggest.len = rows.len();
        if self.search_suggest.highlight.is_some_and(|h| h >= rows.len()) {
            self.search_suggest.highlight = None;
        }
        // Naming someone, a channel or a value: the first match is chosen,
        // so Enter takes it (as on Discord). The filter list waits for the arrows.
        if self.search_suggest.highlight.is_none() && current(text).1.is_some() && !current(text).2.is_empty() && !rows.is_empty() {
            self.search_suggest.highlight = Some(0);
        }
        if rows.is_empty() {
            self.search_suggest.rect = None;
            return;
        }
        let t = self.theme.clone();
        let highlight = self.search_suggest.highlight;
        let mut clicked = None;
        let (mut clear_history, mut forget) = (false, None);
        let pos = pos2(bar.right() - 4.0 - LIST_W, bar.bottom() + 8.0);
        let area = egui::Area::new(egui::Id::new("search_suggest")).order(Order::Foreground).fixed_pos(pos).constrain(true).show(ctx, |ui| {
            egui::Frame::none()
                .fill(t.bg_floating)
                .stroke(Stroke::new(1.0_f32, t.border_subtle))
                .rounding(8.0)
                .shadow(egui::epaint::Shadow { offset: vec2(0.0, 12.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(61) })
                .inner_margin(egui::Margin::symmetric(8.0, 12.0))
                .show(ui, |ui| {
                    ui.set_width(LIST_W - 18.0);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let heading = |ui: &mut egui::Ui, title: &str| -> Rect {
                        // 12 px semibold, 8 px in, 10 px above the rows.
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 23.0), Sense::hover());
                        ui.painter().text(pos2(r.left() + 8.0, r.top() + 15.0), Align2::LEFT_CENTER, crate::i18n::tr(title), crate::style::bold_font(12.0), t.text_muted);
                        ui.add_space(2.0);
                        r
                    };
                    let history = rows.iter().take_while(|r| matches!(r, Row::History(_))).count();
                    if history > 0 {
                        // "History", with Discord's trash button to clear it.
                        let r = heading(ui, "History");
                        let bin = Rect::from_center_size(pos2(r.right() - 12.0, r.top() + 15.0), vec2(20.0, 20.0));
                        let b = ui.interact(bin, egui::Id::new("search_history_clear"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                        let c = if b.hovered() { t.interactive_hover } else { t.interactive_normal };
                        super::paint_icon(ui.painter(), Rect::from_center_size(bin.center(), vec2(16.0, 16.0)), crate::style::icon::DELETE, c);
                        clear_history = b.on_hover_text(crate::i18n::tr("Clear Search History")).clicked();
                    }
                    let mut filters_heading = false;
                    for (i, row) in rows.iter().enumerate() {
                        if matches!(row, Row::Filter { .. }) && !filters_heading {
                            filters_heading = true;
                            if i > 0 {
                                ui.add_space(4.0);
                            }
                            heading(ui, "Filters");
                        }
                        let h = if matches!(row, Row::Filter { .. }) { FILTER_ROW_H } else { VALUE_ROW_H };
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        // (Pointed at isn't chosen: Enter searches for what's
                        // typed, wherever the pointer happens to be.)
                        if resp.hovered() || highlight == Some(i) {
                            ui.painter().rect_filled(r, 8.0, t.bg_hover);
                        }
                        // A past search: an × to take it out (Discord's
                        // "Remove from Search History").
                        let mut on_x = false;
                        if let (Row::History(q), true) = (row, resp.hovered() || highlight == Some(i)) {
                            let x = Rect::from_center_size(pos2(r.right() - 16.0, r.center().y), vec2(20.0, 20.0));
                            let xr = ui.interact(x, egui::Id::new(("search_history_x", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                            on_x = xr.hovered();
                            let c = if on_x { t.interactive_hover } else { t.interactive_normal };
                            super::paint_icon(ui.painter(), Rect::from_center_size(x.center(), vec2(16.0, 16.0)), crate::style::icon::CLOSE, c);
                            if xr.on_hover_text(crate::i18n::tr("Remove from Search History")).clicked() {
                                forget = Some(q.clone());
                            }
                        }
                        if resp.clicked() && !on_x {
                            clicked = Some(i);
                        }
                        paint_row(ui, &t, r, row);
                    }
                });
        });
        self.search_suggest.rect = Some(area.response.rect);
        if clear_history || forget.is_some() {
            self.edit_search_history(ch, forget.as_deref());
            ctx.memory_mut(|m| m.request_focus(box_id));
            return;
        }
        let Some(row) = clicked.or(picked.map(|p| p.0)).and_then(|i| rows.get(i)) else { return };
        let (before, filter, _) = current(&text);
        let key = filter.map_or("", |f| f.key());
        let new_text = match row {
            // Discord's Filters window, on what's typed so far.
            Row::Filter { filter: None, .. } => {
                self.search_suggest = Default::default();
                self.open_search_filters(ch);
                ctx.memory_mut(|m| m.surrender_focus(box_id));
                return;
            }
            Row::Filter { key, .. } => format!("{before}{key}"),
            Row::User(u, _) => format!("{before}{key}{} ", u.username),
            Row::Channel(name) => format!("{before}{key}{} ", filter_value(name)),
            Row::Value(v) => format!("{before}{key}{v} "),
            // (Run at once, as on Discord.)
            Row::History(q) => {
                self.search_suggest.run = true;
                q.clone()
            }
        };
        // A person, channel or value taken with Enter finishes the search.
        if clicked.is_none() && picked.is_some_and(|p| p.1) && !matches!(row, Row::Filter { .. }) {
            self.search_suggest.run = true;
        }
        self.search_suggest.highlight = None;
        self.search_input = new_text;
        // Back to the box, typing at the end.
        ctx.memory_mut(|m| m.request_focus(box_id));
        if let Some(mut state) = egui::text_edit::TextEditState::load(ctx, box_id) {
            let end = egui::text::CCursor::new(self.search_input.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ctx, box_id);
        }
    }
}

/// A row's contents: a filter (icon, title, `key` hint), a person (avatar,
/// name, username), a channel or a value.
fn paint_row(ui: &egui::Ui, t: &crate::style::Theme, r: Rect, row: &Row) {
    let p = ui.painter_at(r);
    let semibold = crate::style::bold_font(14.0);
    let medium = crate::style::medium(14.0);
    match row {
        Row::Filter { icon, title, key, hint, .. } => {
            let icon_r = Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(20.0, 20.0));
            match *icon {
                Some("#") => {
                    p.text(icon_r.center(), Align2::CENTER_CENTER, crate::style::icon::HASH, crate::style::icon_font(20.0), t.text_muted);
                }
                Some(name) => {
                    if let Some(src) = super::settings_icons::icon(name, t.text_muted) {
                        egui::Image::new(src).paint_at(ui, icon_r);
                    }
                }
                None => {}
            }
            p.text(pos2(r.left() + 36.0, r.top() + 13.0), Align2::LEFT_CENTER, *title, medium.clone(), t.text_normal);
            let mut x = r.left() + 36.0;
            if !key.is_empty() {
                let g = p.layout_no_wrap(key.to_string(), semibold, t.text_muted);
                let w = g.size().x;
                p.galley(pos2(x, r.top() + 31.0 - g.size().y / 2.0), g, t.text_muted);
                x += w + 4.0;
            }
            p.text(pos2(x, r.top() + 31.0), Align2::LEFT_CENTER, *hint, medium, t.channel_default);
        }
        Row::User(u, nick) => {
            let av = Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), vec2(24.0, 24.0));
            let name = nick.clone().unwrap_or_else(|| u.display_name().to_string());
            super::paint_avatar(ui, av, Some(super::avatar_uri(u, 32, false)), &name);
            let g = p.layout_no_wrap(name, medium.clone(), t.text_normal);
            let w = g.size().x;
            p.galley(pos2(r.left() + 40.0, r.center().y - g.size().y / 2.0), g, t.text_normal);
            p.text(pos2(r.left() + 40.0 + w + 6.0, r.center().y), Align2::LEFT_CENTER, &u.username, medium, t.text_muted);
        }
        Row::Channel(name) => {
            let icon_r = Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(20.0, 20.0));
            p.text(icon_r.center(), Align2::CENTER_CENTER, crate::style::icon::HASH, crate::style::icon_font(18.0), t.text_muted);
            p.text(pos2(r.left() + 36.0, r.center().y), Align2::LEFT_CENTER, name, medium, t.text_normal);
        }
        Row::Value(v) => {
            p.text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, v, medium, t.text_normal);
        }
        Row::History(q) => {
            let icon_r = Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(16.0, 16.0));
            // (Discord's clock, the picker's Frequently Used glyph.)
            super::paint_icon(&p, icon_r, "\u{E823}", t.text_muted);
            let clip = p.with_clip_rect(r.with_max_x(r.right() - 32.0).intersect(p.clip_rect()));
            clip.text(pos2(r.left() + 36.0, r.center().y), Align2::LEFT_CENTER, q, semibold, t.text_normal);
        }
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
        let w = words("hello from: vr has:IMAGE world in:#general pinned:");
        assert_eq!(
            w,
            vec![
                (None, "hello".into()),
                (Some(Filter::From), "vr".into()),
                (Some(Filter::Has), "IMAGE".into()),
                (None, "world".into()),
                (Some(Filter::In), "#general".into()),
                (Some(Filter::Pinned), "".into()),
            ]
        );
        // A key straight after a key is a key, not the first one's value.
        assert_eq!(words("from: has:link"), vec![(Some(Filter::From), "".into()), (Some(Filter::Has), "link".into())]);
        assert_eq!(Filter::split("AUTHORTYPE:bot"), Some((Filter::AuthorType, "bot")));
        // A name with spaces in quotes, as a pick from the list writes it.
        assert_eq!(words(&format!("in:{} hi", filter_value("Road Trip"))), vec![(Some(Filter::In), "Road Trip".into()), (None, "hi".into())]);
        assert_eq!(words("in: \"a b\""), vec![(Some(Filter::In), "a b".into())]);
    }

    #[test]
    fn member_queries_wait_for_quiet_and_deduplicate() {
        use std::time::{Duration, Instant};
        let mut state = SearchSuggest::default();
        let start = Instant::now();
        let delay = Duration::from_millis(200);
        assert_eq!(state.member_delay(Id(1), "a", start), Some(delay));
        assert_eq!(state.member_delay(Id(1), "ab", start + delay), Some(delay));
        assert_eq!(state.member_delay(Id(1), "ab", start + delay * 2), Some(Duration::ZERO));
        assert_eq!(state.member_delay(Id(1), "ab", start + delay * 3), None);
        assert_eq!(state.member_delay(Id(2), "ab", start + delay * 3), Some(delay));
    }

    #[test]
    fn suggestions_keep_the_whole_quoted_filter_value() {
        assert_eq!(current(r#"in:"Road from:""#), ("", Some(Filter::In), "Road from:"));
        assert_eq!(current(r#"in:"Road "#), ("", Some(Filter::In), "Road "));
        assert_eq!(current(r#"hi in:"Road Tr"#), ("hi ", Some(Filter::In), "Road Tr"));
        assert_eq!(current(r#"hi in: "Road Trip""#), ("hi ", Some(Filter::In), "Road Trip"));
        assert_eq!(current(r#"from:"Jane D"#), ("", Some(Filter::From), "Jane D"));
        assert_eq!(current(r#"in:"Road Trip" has:im"#), (r#"in:"Road Trip" "#, Some(Filter::Has), "im"));
        assert_eq!(current(r#"in:"Road Trip" "#), (r#"in:"Road Trip" "#, None, ""));
    }

    #[test]
    fn the_part_being_typed_is_found() {
        assert_eq!(current(""), ("", None, ""));
        assert_eq!(current("hello "), ("hello ", None, ""));
        assert_eq!(current("hello fr"), ("hello ", None, "fr"));
        assert_eq!(current("hello from:"), ("hello ", Some(Filter::From), ""));
        assert_eq!(current("hello from: "), ("hello ", Some(Filter::From), ""));
        assert_eq!(current("hello from:v"), ("hello ", Some(Filter::From), "v"));
        assert_eq!(current("hello from: vr"), ("hello ", Some(Filter::From), "vr"));
        assert_eq!(current("from:vr "), ("from:vr ", None, ""));
        // A no-break space (two bytes) between words, as pasted from a web page.
        assert_eq!(current("hello\u{a0}world"), ("hello\u{a0}", None, "world"));
        assert_eq!(current("hello\u{a0}from:\u{a0}vr"), ("hello\u{a0}", Some(Filter::From), "vr"));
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
}
