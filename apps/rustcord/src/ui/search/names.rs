//! Who and what a search can name: the people and channels of the place it's
//! made from, by name or by ID, ranked as Discord web ranks them (its search
//! autocompletions, read 2026-12-28).

use super::parts::{pasted_id, tokens, unquoted};
use super::{date_span, day_start, filter_value, known_value, once, same, today, words, Filter, AUTHOR_TYPES, HAS};
use crate::store::{ListItem, Store};
use crate::ui::mentions::user_tag;
use discord::http::SearchQuery;
use discord::model::{channel_kind, Channel, Id, Message, User};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

/// `c` (lower case) without its accent.
fn unaccented(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' | 'ǎ' | '\u{1ea1}'..='\u{1eb7}' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | '\u{1eb9}'..='\u{1ec7}' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | '\u{1ec9}'..='\u{1ecb}' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | '\u{1ecd}'..='\u{1ee3}' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | '\u{1ee5}'..='\u{1ef1}' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' | '\u{1ef3}'..='\u{1ef9}' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

/// `text` as names are compared: lower case, without accents.
pub(in crate::ui) fn plain(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).filter(|c| !('\u{300}'..='\u{36f}').contains(c)).map(unaccented).collect()
}

/// How a name answers what's typed, the better the later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    /// It has the letters, in this order.
    Letters,
    /// It has every word.
    Words,
    Inside,
    Starts,
    Whole,
}

/// How `name` answers `typed` ([`plain`] already).
fn answers(name: &str, typed: &str) -> Option<Match> {
    let name = plain(name);
    if let Some(rest) = name.strip_prefix(typed) {
        return Some(if rest.is_empty() { Match::Whole } else { Match::Starts });
    }
    if name.contains(typed) {
        return Some(Match::Inside);
    }
    if typed.split_whitespace().all(|w| name.contains(w)) {
        return Some(Match::Words);
    }
    let mut letters = name.chars();
    typed.chars().all(|c| letters.any(|n| n == c)).then_some(Match::Letters)
}

/// Someone the list offers.
#[derive(Clone, Debug)]
pub(super) struct Person {
    pub user: User,
    /// What they go by where the search is made.
    pub name: String,
    /// What a pick writes for them.
    pub written: String,
}

/// A channel (or DM) the list offers.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Room {
    pub id: Id,
    pub name: String,
    pub written: String,
}

/// Why a search can't be made as it's written.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Cannot {
    /// Nobody RustCord knows here is called this: Discord may know them.
    NoPerson(String),
    Other(String),
}

impl Cannot {
    pub fn say(&self) -> String {
        match self {
            Cannot::NoPerson(name) => crate::i18n::trf("Couldn't find anyone called \"{name}\".", &[("name", name)]),
            Cannot::Other(why) => why.clone(),
        }
    }
}

/// A user with what they go by in the place.
type Known<'a> = (&'a User, Option<&'a str>);

/// The place a search is made from, and who and what it can name there.
pub(super) struct Place<'a> {
    pub store: &'a Store,
    pub ch: Id,
    pub guild: Option<Id>,
    /// Across all your DMs, rather than in one.
    pub dms: bool,
    people: OnceCell<Vec<Known<'a>>>,
    channels: OnceCell<Vec<(&'a Channel, String)>>,
}

impl<'a> Place<'a> {
    pub fn new(store: &'a Store, ch: Id, dms: bool) -> Self {
        let guild = store.channels.get(&ch).and_then(|c| c.guild_id);
        Place { store, ch, guild, dms, people: OnceCell::new(), channels: OnceCell::new() }
    }

    /// Everyone a search can name here: in a server those who wrote lately
    /// (the newest first), then the other members RustCord knows; in a DM
    /// the people in it; across your DMs everyone RustCord knows.
    fn people(&self) -> &[Known<'a>] {
        self.people.get_or_init(|| {
            let store = self.store;
            let Some(channel) = store.channels.get(&self.ch) else { return Vec::new() };
            let mut seen: HashSet<Id> = HashSet::new();
            let Some(guild) = self.guild else {
                let mut people: Vec<&User> = channel.recipients.iter().chain(store.me.as_ref()).collect();
                if self.dms {
                    people.extend(store.users.values());
                }
                people.retain(|u| seen.insert(u.id));
                return people.into_iter().map(|u| (u, None)).collect();
            };
            let nick = |id: Id| store.members.get(&(guild, id)).and_then(|m| m.nick.as_deref()).filter(|n| !n.is_empty());
            let mut out: Vec<Known> = Vec::new();
            for m in self.recent_messages(guild) {
                if seen.insert(m.author.id) {
                    out.push((&m.author, nick(m.author.id).or_else(|| m.member.as_ref().and_then(|p| p.nick.as_deref()))));
                }
            }
            let list = store.list_id_for(self.ch).and_then(|key| store.member_lists.get(&key));
            for item in list.into_iter().flat_map(|l| l.items.iter().flatten()) {
                if let ListItem::Member { user, nick, .. } = item {
                    if seen.insert(user.id) {
                        out.push((user, nick.as_deref()));
                    }
                }
            }
            let mut known = |u: &'a User| {
                if seen.insert(u.id) {
                    out.push((u, nick(u.id)));
                }
            };
            store.members.keys().filter(|(g, _)| *g == guild).filter_map(|(_, id)| store.users.get(id)).for_each(&mut known);
            store.me.as_ref().map(known);
            out
        })
    }

    /// The server's loaded messages, the newest first: the open channel's,
    /// then the others'. (Webhooks post under made-up accounts.)
    fn recent_messages(&self, guild: Id) -> impl Iterator<Item = &'a Message> {
        let store = self.store;
        let mut others: Vec<&Message> = Vec::new();
        for (id, list) in &store.messages {
            if *id != self.ch && store.channels.get(id).is_some_and(|c| c.guild_id == Some(guild)) {
                others.extend(&list.list);
            }
        }
        others.sort_by_key(|m| std::cmp::Reverse(m.id));
        let here = store.messages.get(&self.ch).into_iter().flat_map(|c| c.list.iter().rev());
        here.chain(others).filter(|m| m.webhook_id.is_none())
    }

    /// Someone named in `from:` / `mentions:`: by ID, "@me", their username
    /// (with an old tag's number, or without), then by the name they go by.
    pub fn person(&self, name: &str) -> Option<Id> {
        if let Some(id) = pasted_id(name) {
            return Some(id);
        }
        if name.eq_ignore_ascii_case("@me") {
            return self.store.me_id();
        }
        let name = name.strip_prefix('@').unwrap_or(name);
        let find = |fits: &dyn Fn(&Known) -> bool| self.people().iter().find(|p| fits(p)).map(|(u, _)| u.id);
        find(&|(u, _)| same(&user_tag(u), name))
            .or_else(|| find(&|(u, _)| same(&u.username, name)))
            .or_else(|| find(&|(u, nick)| u.global_name.as_deref().is_some_and(|g| same(g, name)) || nick.is_some_and(|n| same(n, name))))
            .or_else(|| self.store.users.values().find(|u| same(&user_tag(u), name)).map(|u| u.id))
    }

    /// Someone named in `from:` / `mentions:`, as the list offers them.
    pub fn named(&self, name: &str) -> Option<Person> {
        let id = self.person(name)?;
        let known = self.people().iter().map(|(u, _)| *u).find(|u| u.id == id);
        known.or_else(|| self.store.users.get(&id)).map(|u| self.offer(u))
    }

    /// `u` as the list offers them.
    fn offer(&self, u: &User) -> Person {
        // (A name with a space has to be in quotes to read back, unless an
        // old tag's number ends it.)
        let tag = user_tag(u);
        let whole = |v: &str| words(&format!("from: {v} x")).first().is_some_and(|(_, read)| *read == tag);
        let written = if whole(&tag) { tag.clone() } else { filter_value(&tag) };
        // Someone who can't be told by their name is written by their ID.
        let written = if whole(&written) && self.person(&tag) == Some(u.id) { written } else { u.id.to_string() };
        Person { user: u.clone(), name: self.store.name_in(self.guild, Some(self.ch), u), written }
    }

    /// Whether `id` is something else of the server's: nobody's.
    fn names_a_thing(&self, id: Id) -> bool {
        let role = |g: Id| self.store.guilds.get(&g).is_some_and(|g| g.guild.id == id || g.guild.roles.iter().any(|r| r.id == id));
        self.store.channels.contains_key(&id) || self.guild.is_some_and(role)
    }

    /// Whose ID `id` is. Someone only Discord could know, who isn't in the
    /// server (it said so), goes by the ID itself: what they wrote before
    /// they left is still there to be found.
    fn person_by_id(&self, id: Id) -> Option<Person> {
        if let Some((u, _)) = self.people().iter().find(|(u, _)| u.id == id) {
            return Some(self.offer(u));
        }
        let guild = self.guild.filter(|_| !self.names_a_thing(id))?;
        if let Some(u) = self.store.users.get(&id) {
            return Some(self.offer(u));
        }
        let gone = || User { id, username: id.to_string(), ..Default::default() };
        self.store.absent.contains(&(guild, id)).then(|| self.offer(&gone()))
    }

    /// The ID in `typed` whose person RustCord doesn't know here yet:
    /// Discord is asked for them.
    pub fn unknown_id(&self, typed: &str) -> Option<Id> {
        let (guild, id) = (self.guild?, pasted_id(typed)?);
        let known = self.store.members.contains_key(&(guild, id)) && self.store.users.contains_key(&id);
        (!known && !self.names_a_thing(id) && !self.store.absent.contains(&(guild, id))).then_some(id)
    }

    /// The people `typed` may mean, the likeliest first: a name (username,
    /// display name, nickname, your own name for a friend) that starts with
    /// it, then one that has it inside, then one with its letters in order;
    /// friends and people you have a DM with before others. With nothing
    /// typed: those who wrote lately.
    pub fn people_like(&self, typed: &str, most: usize) -> Vec<Person> {
        if let Some(id) = pasted_id(typed) {
            return self.person_by_id(id).into_iter().collect();
        }
        let store = self.store;
        let mut out = Vec::new();
        // "@me", or on the way there: you.
        let me = store.me.as_ref().filter(|_| !typed.is_empty() && ["@me", "me"].iter().any(|m| m.starts_with(&typed.to_lowercase())));
        if let Some(me) = me {
            out.push(Person { written: "@me".into(), ..self.offer(me) });
        }
        let others = || self.people().iter().filter(|(u, _)| me.is_none_or(|me| me.id != u.id));
        let room = most.saturating_sub(out.len());
        let q = plain(typed.strip_prefix('@').unwrap_or(typed));
        if q.is_empty() {
            let shunned = |u: &User| store.relationships.get(&u.id).is_some_and(|r| r.kind == 2 || r.user_ignored);
            out.extend(others().filter(|(u, _)| !shunned(u)).take(room).map(|(u, _)| self.offer(u)));
            return out;
        }
        let dms: HashSet<Id> = store.dm_list().iter().filter_map(|id| store.channels.get(id)).filter(|c| c.kind == channel_kind::DM).flat_map(|c| &c.recipients).map(|u| u.id).collect();
        let points = |(u, nick): &Known| -> Option<u32> {
            let tag = q.contains('#').then(|| user_tag(u));
            let names = [Some(u.username.as_str()), u.global_name.as_deref(), *nick, store.friend_nickname(u.id), tag.as_deref()];
            let points = match names.into_iter().flatten().filter_map(|n| answers(n, &q)).max()? {
                Match::Whole | Match::Starts => 100,
                Match::Inside => 50,
                Match::Words | Match::Letters => 10,
            };
            let friend = store.relationships.get(&u.id).is_some_and(|r| r.kind == 1);
            Some(points * (10 + 2 * u32::from(friend) + u32::from(dms.contains(&u.id))))
        };
        let mut found: Vec<(u32, &User)> = others().filter_map(|p| Some((points(p)?, p.0))).collect();
        found.sort_by(|(a, u), (b, v)| b.cmp(a).then_with(|| u.username.cmp(&v.username)));
        out.extend(found.into_iter().take(room).map(|(_, u)| self.offer(u)));
        out
    }

    /// The channels `in:` can name in the server, by the names it takes (as
    /// Discord's, a second text channel called "general" is "general~1"):
    /// text channels in the sidebar's order, voice channels, threads.
    fn channels(&self) -> &[(&'a Channel, String)] {
        self.channels.get_or_init(|| {
            let Some(guild) = self.guild else { return Vec::new() };
            let store = self.store;
            let parent = |c: &Channel| c.parent_id.and_then(|p| store.channels.get(&p));
            // A thread is seen by whoever sees its channel.
            let seen = |c: &Channel| if channel_kind::is_thread(c.kind) { parent(c).is_some_and(|p| store.can_view(p)) } else { store.can_view(c) };
            let part = |c: &Channel| if channel_kind::is_thread(c.kind) { 2 } else { u8::from(channel_kind::is_voice(c.kind)) };
            let mut all: Vec<&Channel> = store.channels.values().filter(|c| c.guild_id == Some(guild) && c.kind != channel_kind::GUILD_CATEGORY).collect();
            all.retain(|c| c.name.as_deref().is_some_and(|n| !n.is_empty()) && seen(c));
            all.sort_by_key(|c| (part(c), parent(c).map_or(-1, |p| p.position), c.position, c.id));
            let mut called: HashMap<&str, usize> = HashMap::new();
            let named = |c: &'a Channel| {
                let name = c.name.as_deref().unwrap_or_default();
                if part(c) != 0 {
                    return (c, name.to_string());
                }
                let before = called.entry(name).or_default();
                *before += 1;
                (c, if *before == 1 { name.to_string() } else { format!("{name}~{}", *before - 1) })
            };
            all.into_iter().map(named).collect()
        })
    }

    /// The DMs `in:` can name in a search across them all, with what they
    /// show and the names Discord takes: a DM by the other person's
    /// username, a group by its name.
    fn dm_rooms(&self) -> Vec<Room> {
        let room = |id: &Id| {
            let c = self.store.channels.get(id)?;
            let takes = match c.kind {
                channel_kind::DM => c.recipients.first().map(user_tag)?,
                _ => Store::channel_label(c),
            };
            Some(Room { id: *id, name: self.store.label(c), written: filter_value(&takes) })
        };
        self.store.dm_list().iter().filter_map(room).collect()
    }

    /// What `in:` names: a channel's ID, or every channel with that name (in
    /// a search across your DMs, a DM).
    pub fn rooms(&self, name: &str) -> Vec<Id> {
        if let Some(id) = pasted_id(name) {
            return vec![id];
        }
        if self.dms {
            return self.dm_rooms().into_iter().filter(|r| same(&unquoted(&r.written), name)).map(|r| r.id).collect();
        }
        let name = name.strip_prefix('#').unwrap_or(name);
        self.channels().iter().filter(|(_, n)| same(n, name)).map(|(c, _)| c.id).collect()
    }

    /// The open channel as `in:` takes it.
    pub fn this_room(&self) -> Option<Room> {
        if self.guild.is_none() {
            return self.dm_rooms().into_iter().find(|r| r.id == self.ch);
        }
        self.channels().iter().find(|(c, _)| c.id == self.ch).map(room_of)
    }

    /// The channels `typed` may mean, the likeliest first: exactly that
    /// name, then one that starts with it, has it inside, has all its words,
    /// or its letters in order. With nothing typed: the open one, then the
    /// others in the sidebar's order.
    pub fn rooms_like(&self, typed: &str, most: usize) -> Vec<Room> {
        let q = plain(typed.strip_prefix('#').unwrap_or(typed));
        let points = |m: Match| match m {
            Match::Whole => 10,
            Match::Starts => 7,
            Match::Inside => 5,
            Match::Words => 3,
            Match::Letters => 1,
        };
        if self.guild.is_none() {
            let mut all = if self.dms { self.dm_rooms() } else { Vec::new() };
            if let Some(id) = pasted_id(typed) {
                // (A DM's ID, or the ID of who it's with.)
                let with = |r: &Room| self.store.channels.get(&r.id).is_some_and(|c| c.kind == channel_kind::DM && c.recipients.iter().any(|u| u.id == id));
                all.retain(|r| r.id == id || with(r));
            } else if !q.is_empty() {
                let mut found: Vec<(i32, Room)> = all.into_iter().filter_map(|r| Some((points([&r.name, &r.written].into_iter().filter_map(|n| answers(n, &q)).max()?), r))).collect();
                found.sort_by_key(|(p, _)| -p);
                all = found.into_iter().map(|(_, r)| r).collect();
            }
            all.truncate(most);
            return all;
        }
        let all = self.channels();
        if let Some(id) = pasted_id(typed) {
            return all.iter().filter(|(c, _)| c.id == id).map(room_of).collect();
        }
        if q.is_empty() {
            let here = all.iter().filter(|(c, _)| c.id == self.ch);
            return here.chain(all.iter().filter(|(c, _)| c.id != self.ch)).take(most).map(room_of).collect();
        }
        let mut found: Vec<(bool, i32, &(&Channel, String))> = Vec::new();
        for c in all {
            let Some(m) = answers(&c.1, &q) else { continue };
            let thread = channel_kind::is_thread(c.0.kind);
            let away = if thread && c.0.archived() { 3 } else { 0 } + if thread && !self.store.joined_threads.contains(&c.0.id) { 5 } else { 0 };
            found.push((!thread && channel_kind::is_voice(c.0.kind), points(m) - away, c));
        }
        // Voice channels come after everything that is mainly for reading.
        found.sort_by_key(|(voice, points, _)| (*voice, -points));
        found.into_iter().take(most).map(|(_, _, c)| room_of(c)).collect()
    }

    /// Whether `filter` can use `value` (as typed).
    pub fn stands(&self, filter: Filter, value: &str) -> bool {
        let v = unquoted(value);
        match filter {
            Filter::From | Filter::Mentions => self.person(&v).is_some(),
            Filter::In => !self.rooms(&v).is_empty(),
            Filter::Has => known_value(&v, HAS).is_some(),
            Filter::AuthorType => known_value(&v, AUTHOR_TYPES.map(|t| (t, t))).is_some(),
            Filter::Pinned => same(&v, "true") || same(&v, "false"),
            Filter::Before | Filter::During | Filter::After => date_span(&v, today()).is_some(),
            Filter::LinkFrom | Filter::FileType | Filter::FileName => !v.is_empty(),
        }
    }

    /// What `text` asks Discord for, or what in it can't be asked.
    pub fn query(&self, text: &str) -> Result<SearchQuery, Cannot> {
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
                    // (Someone's ID is asked for as it is: messages of those
                    // who left can be looked for too.)
                    let id = self.person(&v).ok_or_else(|| Cannot::NoPerson(v.clone()))?;
                    if filter == Filter::From {
                        once(&mut q.author_id, id);
                    } else {
                        once(&mut q.mentions, id);
                    }
                }
                Filter::In => {
                    let found = self.rooms(&v);
                    if found.is_empty() {
                        let say = if self.dms { "Couldn't find a DM called \"{name}\"." } else { "Couldn't find a channel called \"{name}\"." };
                        return Err(Cannot::Other(crate::i18n::trf(say, &[("name", &v.trim_start_matches('#'))])));
                    }
                    for id in found {
                        once(&mut q.channel_id, id);
                    }
                }
                Filter::Has => {
                    let api = known_value(&v, HAS);
                    once(&mut q.has, api.ok_or_else(|| Cannot::Other(crate::i18n::tr("has: can be {}.").replace("{}", &HAS.map(|(t, _)| t).join(", "))))?);
                }
                Filter::Before | Filter::During | Filter::After => {
                    let today = today();
                    let (first, after) = date_span(&v, today).ok_or_else(|| Cannot::Other(crate::i18n::trf("\"{v}\" isn't a date. Dates look like {today}.", &[("v", &v), ("today", &today.format("%Y-%m-%d"))])))?;
                    let (start, next) = (day_start(first), day_start(after));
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
                        _ => return Err(Cannot::Other("pinned: is true or false.".into())),
                    };
                    // Discord keeps "true" if both are given.
                    q.pinned = Some(q.pinned.unwrap_or(false) || pinned);
                }
                Filter::AuthorType => {
                    let kind = known_value(&v, AUTHOR_TYPES.map(|t| (t, t)));
                    once(&mut q.author_type, kind.ok_or_else(|| Cannot::Other("authorType: is user, bot or webhook.".into()))?);
                }
                Filter::LinkFrom => once(&mut q.link_hostname, v),
                Filter::FileType => once(&mut q.attachment_extension, v.trim_start_matches('.').to_string()),
                Filter::FileName => once(&mut q.attachment_filename, v),
            }
        }
        q.content = content.join(" ");
        Ok(q)
    }

    /// `text` as the list shows a search: filters as tags, people and
    /// channels with their pictures.
    pub fn pieces(&self, text: &str) -> Vec<Piece> {
        let mut out: Vec<Piece> = Vec::new();
        let plain = |out: &mut Vec<Piece>, word: &str| match out.last_mut() {
            Some(Piece { look: Look::Words, text }) => {
                text.push(' ');
                text.push_str(word);
            }
            _ => out.push(Piece { text: word.to_string(), look: Look::Words }),
        };
        for t in tokens(text) {
            let Some(filter) = t.filter else {
                plain(&mut out, t.value);
                continue;
            };
            if t.value.is_empty() || !self.stands(filter, t.value) {
                for word in [&text[t.start..t.named], t.value] {
                    if !word.is_empty() {
                        plain(&mut out, word);
                    }
                }
                continue;
            }
            out.push(Piece { text: text[t.start..t.named].to_string(), look: Look::Filter });
            let v = unquoted(t.value);
            let look = match filter {
                Filter::From | Filter::Mentions => self.named(&v).map(|p| Look::Person(Box::new(p.user))),
                Filter::In => self.rooms(&v).first().filter(|id| self.store.channels.contains_key(id)).map(|id| Look::Room(*id)),
                _ => None,
            };
            let text = match &look {
                Some(Look::Person(u)) => u.username.clone(),
                Some(Look::Room(id)) => self.store.channels.get(id).map(Store::channel_label).unwrap_or(v),
                _ => v,
            };
            out.push(Piece { text, look: look.unwrap_or(Look::Value) });
        }
        out
    }
}

fn room_of((c, name): &(&Channel, String)) -> Room {
    Room { id: c.id, name: c.name.clone().unwrap_or_default(), written: filter_value(name) }
}

/// A part of a search as the list shows it.
#[derive(Clone, Debug)]
pub(super) struct Piece {
    pub text: String,
    pub look: Look,
}

#[derive(Clone, Debug)]
pub(super) enum Look {
    Words,
    /// A filter's name, and its value, which touch.
    Filter,
    Value,
    Person(Box<User>),
    Room(Id),
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub(in crate::ui::search) const SERVER: Id = Id(100);
    pub(in crate::ui::search) const LARS: Id = Id(900000000000000555);
    const JANE: Id = Id(900000000000000556);
    const BOT: Id = Id(900000000000000557);
    /// Known from elsewhere, not in the server.
    const FRIEND: Id = Id(900000000000000558);

    /// A server with two channels called general, a voice channel and three
    /// members: Lars, "Jané D" and a bot with an old tag.
    pub(in crate::ui::search) fn store() -> Store {
        let mut s = Store::default();
        let user = |id: Id, username: &str, global: Option<&str>| User { id, username: username.into(), global_name: global.map(String::from), ..Default::default() };
        s.me = Some(user(Id(1), "vr", None));
        s.users.insert(Id(1), user(Id(1), "vr", None));
        for (u, nick) in [
            (user(LARS, "lars_holm", Some("Lars")), None),
            (user(JANE, "jane", Some("Jané D")), Some("Boss")),
            (User { discriminator: Some("1234".into()), bot: true, ..user(BOT, "Carl Bot", None) }, None),
        ] {
            s.remember_member(SERVER, &json!({ "user": { "id": u.id.to_string() }, "nick": nick, "roles": [] }));
            s.users.insert(u.id, u);
        }
        s.users.insert(FRIEND, user(FRIEND, "far_away", Some("Lara")));
        let channel = |id: u64, kind: u8, name: &str, position: i32| -> Channel { serde_json::from_value(json!({ "id": id.to_string(), "type": kind, "guild_id": SERVER.to_string(), "name": name, "position": position })).unwrap() };
        for c in [channel(200, 0, "general", 0), channel(201, 0, "general", 1), channel(202, 2, "general", 2), channel(203, 0, "Road Trip", 3)] {
            s.channels.insert(c.id, c);
        }
        s
    }

    fn names(people: Vec<Person>) -> Vec<String> {
        people.into_iter().map(|p| p.written).collect()
    }

    #[test]
    fn names_are_compared_without_case_or_accents() {
        assert_eq!(plain("Jané ÅNGSTRÖM"), "jane angstrom");
        assert_eq!(plain("e\u{301}"), "e");
        assert_eq!(answers("Jané", "jane"), Some(Match::Whole));
        assert_eq!(answers("lars_holm", "lars"), Some(Match::Starts));
        assert_eq!(answers("lars_holm", "holm"), Some(Match::Inside));
        assert_eq!(answers("road-trip-plans", "plans road"), Some(Match::Words));
        assert_eq!(answers("lars_holm", "lhm"), Some(Match::Letters));
        assert_eq!(answers("lars_holm", "mlh"), None);
    }

    /// Someone's ID, and there they are.
    #[test]
    fn a_pasted_id_finds_its_person() {
        let mut s = store();
        let id = |id: Id| id.to_string();
        let found = |s: &Store, typed: &str| names(Place::new(s, Id(200), false).people_like(typed, 3));
        assert_eq!(found(&s, &id(LARS)), ["lars_holm"]);
        assert_eq!(found(&s, &format!("<@{LARS}>")), ["lars_holm"]);
        // Known from another server or a DM, not a member here.
        assert_eq!(found(&s, &id(FRIEND)), ["far_away"]);
        // Nobody RustCord knows: Discord is asked, and if they aren't in the
        // server their ID stands for them.
        let nobody = Id(900000000000009999);
        assert_eq!(found(&s, &id(nobody)), [String::new(); 0]);
        assert_eq!(Place::new(&s, Id(200), false).unknown_id(&id(nobody)), Some(nobody));
        assert_eq!(Place::new(&s, Id(200), false).unknown_id(&id(LARS)), None);
        s.absent.insert((SERVER, nobody));
        assert_eq!(found(&s, &id(nobody)), [id(nobody)]);
        assert_eq!(Place::new(&s, Id(200), false).unknown_id(&id(nobody)), None);
    }

    #[test]
    fn people_are_found_by_every_name_they_have() {
        let s = store();
        let place = Place::new(&s, Id(200), false);
        let found = |typed: &str| names(place.people_like(typed, 3));
        assert_eq!(found("lar"), ["lars_holm"]);
        assert_eq!(found("boss"), ["jane"]);
        assert_eq!(found("Jane D"), ["jane"]);
        assert_eq!(found("carl bot#12"), ["Carl Bot#1234"]);
        // You, on the way to "@me"; under your own name, that.
        assert_eq!(found("@")[0], "@me");
        assert_eq!(found("me")[0], "@me");
        assert_eq!(found("vr"), ["vr"]);
        assert_eq!(found("nobody"), [String::new(); 0]);
        assert_eq!(place.person("carl bot#1234"), Some(BOT));
        assert_eq!(place.person("Boss"), Some(JANE));
        assert_eq!(place.person("@me"), Some(Id(1)));
    }

    #[test]
    fn channels_are_told_apart_as_discord_does() {
        let s = store();
        let place = Place::new(&s, Id(201), false);
        let written = |typed: &str| place.rooms_like(typed, 10).into_iter().map(|r| r.written).collect::<Vec<_>>();
        assert_eq!(written("gen"), ["general", "general~1", "general"]);
        // The open one first when nothing is typed.
        assert_eq!(written(""), ["general~1", "general", "\"Road Trip\"", "general"]);
        assert_eq!(written("#trip road"), ["\"Road Trip\""]);
        assert_eq!(place.rooms("general"), [Id(200), Id(202)]);
        assert_eq!(place.rooms("#general~1"), [Id(201)]);
    }

    #[test]
    fn a_search_reads_back_what_a_pick_wrote() {
        let s = store();
        let place = Place::new(&s, Id(200), false);
        for typed in [LARS.to_string(), JANE.to_string(), BOT.to_string()] {
            let p = &place.people_like(&typed, 1)[0];
            let q = place.query(&format!("from: {} hello", p.written)).unwrap();
            assert_eq!((q.author_id, q.content), (vec![p.user.id], "hello".into()), "{}", p.written);
        }
        assert_eq!(place.query("from: stranger hi"), Err(Cannot::NoPerson("stranger".into())));
        assert!(matches!(place.query("in: nowhere"), Err(Cannot::Other(_))));
    }
}
