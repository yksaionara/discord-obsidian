//! Discord's system messages in words: the notices a server or a DM writes by
//! itself ("X joined the party.", "X changed the channel name: …"). The
//! wording is Discord's own, one sentence per message type.
//!
//! A thread being started (18), a poll's result (46) and an accepted friend
//! request (67) have more to them than a sentence: `chat.rs` draws those.

use discord::model::{channel_kind, Id, Message};

use crate::dates::{Format, Shown};
use crate::i18n::{tr, trf};

/// Stands for the author's name in a line, so whoever draws it can put a name
/// you can click there wherever the language wants it.
pub(super) const WHO: char = '\u{E000}';

/// What a line needs to know of where its message is.
pub(super) struct Place<'a> {
    pub server: &'a str,
    /// The channel's kind (`discord::model::channel_kind`).
    pub channel: Option<u8>,
    /// Someone's name here.
    pub name_of: &'a dyn Fn(Id) -> String,
}

/// The line for `m`, with [`WHO`] where the author's name goes. None for
/// messages that aren't notices.
pub(super) fn line(m: &Message, at: &Place) -> Option<String> {
    let who = WHO;
    let content = m.content.trim();
    let server = at.server;
    let app = || m.application.as_ref().map(|a| a.name.as_str()).filter(|n| !n.is_empty());
    let mentioned = || m.mentions.first().map(|u| (at.name_of)(u.id));
    Some(match m.kind {
        1 => match mentioned() {
            Some(other) => trf("{who} added {other} to the group.", &[("who", &who), ("other", &other)]),
            None => trf("{who} added someone to the group.", &[("who", &who)]),
        },
        2 => match m.mentions.first() {
            Some(u) if u.id != m.author.id => trf("{who} removed {other} from the group.", &[("who", &who), ("other", &(at.name_of)(u.id))]),
            _ => trf("{who} left the group.", &[("who", &who)]),
        },
        3 => trf("{who} started a call.", &[("who", &who)]),
        4 => renamed(at.channel, content),
        5 => trf("{who} changed the group icon.", &[("who", &who)]),
        6 => trf("{who} pinned a message to this channel.", &[("who", &who)]),
        7 if m.author.bot => trf("{who} was added to the server.", &[("who", &who)]),
        7 => trf(JOINED[(m.id.timestamp_ms() % JOINED.len() as u64) as usize], &[("who", &who)]),
        8..=11 => boosted(server, content, m.kind - 8),
        12 => trf("{who} has added {name} to this channel. Its most important updates will show up here.", &[("who", &who), ("name", &content)]),
        14 => tr("This server has been removed from Discovery.").into(),
        15 => tr("This server is eligible for Server Discovery again and has been automatically relisted!").into(),
        16 => tr("This server has failed Discovery activity requirements for 1 week. If this server fails for 4 weeks in a row, it will be automatically removed from Discovery.").into(),
        17 => tr("This server has failed Discovery activity requirements for 3 weeks in a row. If this server fails for 1 more week, it will be removed from Discovery.").into(),
        21 if content.is_empty() => tr("Couldn't load the first message in this thread.").into(),
        22 => tr("Wondering who to invite? Start by inviting anyone who can help you build the server!").into(),
        25 => subscribed(m, server)?,
        27 => trf("{who} started {topic}", &[("who", &who), ("topic", &content)]),
        28 => trf("{who} ended {topic}", &[("who", &who), ("topic", &content)]),
        29 => trf("{who} is now a speaker.", &[("who", &who)]),
        30 => trf("{who} requested to speak.", &[("who", &who)]),
        31 => trf("{who} changed the Stage topic: {topic}", &[("who", &who), ("topic", &content)]),
        32 => match app() {
            Some(app) => trf("{who} upgraded {app} to premium for this server. 🎉", &[("who", &who), ("app", &app)]),
            None => trf("{who} upgraded a deleted application to premium for this server. 🎉", &[("who", &who)]),
        },
        33 => trf("{who} added the {app} app.", &[("who", &who), ("app", &app()?)]),
        34 => trf("{who} removed the {app} app.", &[("who", &who), ("app", &app()?)]),
        36 => {
            let time = crate::dates::cached_iso(content, Shown::Format(Format::Time));
            trf("{who} enabled security actions for {server} until {time}", &[("who", &who), ("server", &server), ("time", &time)])
        }
        37 => trf("{who} disabled security actions for {server}", &[("who", &who), ("server", &server)]),
        38 => trf("{who} reported a raid in {server}", &[("who", &who), ("server", &server)]),
        39 => trf("{who} resolved an Activity Alert in {server}.", &[("who", &who), ("server", &server)]),
        44 => trf("{who} has purchased {name}!", &[("who", &who), ("name", &m.purchase_notification.as_ref()?.guild_product_purchase.as_ref()?.product_name)]),
        49 => trf("{who} has linked this channel to {app}. Messages are now syncing.", &[("who", &who), ("app", &app()?)]),
        52 => trf("{who}'s application to {server} was approved! Welcome!", &[("who", &who), ("server", &server)]),
        53 => trf("{who}'s application to {server} was rejected.", &[("who", &who), ("server", &server)]),
        54 => trf("{who}'s application to {server} has been withdrawn.", &[("who", &who), ("server", &server)]),
        69 => space_news(m, at)?,
        _ => return None,
    })
}

/// The line with the author's name in it.
pub(super) fn spoken(line: &str, who: &str) -> String {
    line.replace(WHO, who)
}

/// Discord's greetings for someone new; the message's time picks one, so
/// everybody reads the same.
const JOINED: [&str; 13] = [
    "{who} joined the party.",
    "{who} is here.",
    "Welcome, {who}. We hope you brought pizza.",
    "A wild {who} appeared.",
    "{who} just landed.",
    "{who} just slid into the server.",
    "{who} just showed up!",
    "Welcome {who}. Say hi!",
    "{who} hopped into the server.",
    "Everyone welcome {who}!",
    "Glad you're here, {who}.",
    "Good to see you, {who}.",
    "Yay you made it, {who}!",
];

fn renamed(channel: Option<u8>, name: &str) -> String {
    let who = WHO;
    let template = match channel {
        Some(channel_kind::GROUP_DM) if name.is_empty() => return trf("{who} removed the custom group name.", &[("who", &who)]),
        _ if name.is_empty() => return trf("{who} changed the channel name.", &[("who", &who)]),
        Some(channel_kind::GROUP_DM) => "{who} changed the group name: {name}",
        Some(k) if channel_kind::is_thread(k) => "{who} changed the thread name: {name}",
        _ => "{who} changed the channel name: {name}",
    };
    trf(template, &[("who", &who), ("name", &name)])
}

/// A boost: `count` is how many at once ("" for one), `level` the one the
/// server reached with it (0 for none).
fn boosted(server: &str, count: &str, level: u8) -> String {
    let who = WHO;
    let count = count.parse::<u32>().ok().filter(|n| *n > 1);
    let level = (level > 0).then(|| trf("Level {n}", &[("n", &level)]));
    match (count, level) {
        (None, None) => trf("{who} just boosted the server!", &[("who", &who)]),
        (Some(n), None) => trf("{who} just boosted the server {n} times!", &[("who", &who), ("n", &n)]),
        (None, Some(level)) => trf("{who} just boosted the server! {server} has achieved {level}!", &[("who", &who), ("server", &server), ("level", &level)]),
        (Some(n), Some(level)) => {
            trf("{who} just boosted the server {n} times! {server} has achieved {level}!", &[("who", &who), ("n", &n), ("server", &server), ("level", &level)])
        }
    }
}

/// Someone took or renewed a server subscription.
fn subscribed(m: &Message, server: &str) -> Option<String> {
    let s = m.role_subscription_data.as_ref()?;
    let template = if s.is_renewal {
        "{who} renewed {tier} and has been a subscriber of {server} for {months} months."
    } else {
        "{who} joined {tier} and has been a subscriber of {server} for {months} months."
    };
    Some(trf(template, &[("who", &WHO), ("tier", &s.tier_name), ("server", &server), ("months", &s.total_months_subscribed)]))
}

/// News from a server's game leaderboard, or its most played music.
fn space_news(m: &Message, at: &Place) -> Option<String> {
    let news = m.guild_space_data.as_ref()?;
    if let Some(song) = &news.music {
        let title = song.track_title.as_deref().filter(|s| !s.is_empty());
        let artist = song.artist_name.as_deref().filter(|s| !s.is_empty());
        return Some(match (song.event, title, artist, song.user_id) {
            (1, Some(title), _, _) => trf("{name} is the new top song!", &[("name", &title)]),
            (1, None, _, _) => tr("There’s a new top song in Popular Music.").into(),
            (2, _, Some(artist), _) => trf("{name} is the new top artist!", &[("name", &artist)]),
            (2, _, None, _) => tr("There’s a new top artist in Popular Music.").into(),
            (3, _, _, Some(user)) => trf("{name} is the new top listener!", &[("name", &(at.name_of)(user))]),
            (3, _, _, None) => tr("There’s a new top listener in Popular Music.").into(),
            _ => return None,
        });
    }
    let board = news.leaderboard.as_ref()?;
    let name = (at.name_of)(board.user_id?);
    let previous = board.secondary_user_id.map(at.name_of).unwrap_or_default();
    // The game time is the value itself on a board that counts hours.
    let ms = board.secondary_value.filter(|v| *v > 0.0).unwrap_or(board.value).max(0.0);
    let (hours, minutes) = ((ms / 3_600_000.0) as u64, (ms / 60_000.0) as u64 % 60);
    let time = match hours {
        0 => trf("{minutes}m", &[("minutes", &minutes)]),
        _ => trf("{hours}h {minutes}m", &[("hours", &hours), ("minutes", &minutes)]),
    };
    let n = board.value.max(0.0) as u64;
    // What happened (won, begun, a new leader), and what the board counts
    // (hours, days, different games).
    let template = match (board.event, board.stat) {
        (1, 1) => "{name} won this week’s competition with {time} of game time.",
        (1, 2) => "{name} won this week’s competition with {n} game days and {time} of game time.",
        (1, 3) => "{name} won this week’s competition with {n} unique games and {time} of game time.",
        (2, 1) => "A new leaderboard begins! Who will be this week’s winner with the most game time? So far {name} is in the lead.",
        (2, 2) => "A new leaderboard begins! Who will be this week’s winner with the most game days? So far {name} is in the lead.",
        (2, 3) => "A new leaderboard begins! Who will be this week’s winner with the most unique games played? So far {name} is in the lead.",
        (3, 1) => "{name} took 1st Place from {previous} on the leaderboard with {time} of game time.",
        (3, 2) => "{name} took 1st Place from {previous} on the leaderboard with {n} game days and {time} of game time.",
        (3, 3) => "{name} took 1st Place from {previous} on the leaderboard with {n} unique games and {time} of game time.",
        _ => return None,
    };
    Some(trf(template, &[("name", &name), ("previous", &previous), ("n", &n), ("time", &time)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(json: serde_json::Value) -> Message {
        serde_json::from_value(json).expect("a message")
    }

    fn said(json: serde_json::Value) -> Option<String> {
        let names = |id: Id| match id.0 {
            2 => "Ada".to_owned(),
            3 => "Grace".to_owned(),
            _ => "someone".to_owned(),
        };
        let place = Place { server: "The Lab", channel: Some(channel_kind::GUILD_TEXT), name_of: &names };
        line(&message(json), &place).map(|l| spoken(&l, "Linus"))
    }

    #[test]
    fn a_leaderboard_says_who_leads_and_with_how_much() {
        let board = |event: u8, stat: u8| {
            serde_json::json!({"id": "9", "type": 69, "guild_space_data": {"leaderboard": {
                "event": event, "stat": stat, "user_id": "2", "secondary_user_id": "3", "value": 4, "secondary_value": 7_500_000}}})
        };
        assert_eq!(said(board(2, 1)).unwrap(), "A new leaderboard begins! Who will be this week’s winner with the most game time? So far Ada is in the lead.");
        assert_eq!(said(board(3, 3)).unwrap(), "Ada took 1st Place from Grace on the leaderboard with 4 unique games and 2h 5m of game time.");
        assert_eq!(said(board(9, 1)), None);
        // Without the board's numbers there is nothing to say.
        assert_eq!(said(serde_json::json!({"id": "9", "type": 69})), None);
    }

    #[test]
    fn boosts_count_and_name_the_level_reached() {
        let boost = |kind: u8, content: &str| said(serde_json::json!({"id": "9", "type": kind, "content": content})).unwrap();
        assert_eq!(boost(8, ""), "Linus just boosted the server!");
        assert_eq!(boost(8, "3"), "Linus just boosted the server 3 times!");
        assert_eq!(boost(10, ""), "Linus just boosted the server! The Lab has achieved Level 2!");
        assert_eq!(boost(9, "2"), "Linus just boosted the server 2 times! The Lab has achieved Level 1!");
    }

    #[test]
    fn leaving_a_group_is_not_being_removed() {
        let gone = |who: &str| said(serde_json::json!({"id": "9", "type": 2, "author": {"id": "3"}, "mentions": [{"id": who}]})).unwrap();
        assert_eq!(gone("3"), "Linus left the group.");
        assert_eq!(gone("2"), "Linus removed Ada from the group.");
    }

    #[test]
    fn every_greeting_names_the_newcomer_once() {
        for g in JOINED {
            assert_eq!(trf(g, &[("who", &WHO)]).matches(WHO).count(), 1, "{g}");
        }
    }
}
