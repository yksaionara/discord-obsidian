//! Gift links in messages (`discord.gift/<code>`), as Discord web shows and
//! claims them (read 2026-12-25).
//!
//! Finding them: the links web's gift parser counts (module 45938):
//! `discord.gift/`, `discord.com/gifts/` and `discordapp.com/gifts/`, then
//! promotion links, three to a message at most. `invites` reads a message's
//! text once for both kinds of link.
//!
//! Looking them up: `GET /entitlements/gift-codes/<code>`, once per code, for
//! the loaded messages of the open channel and the thread beside it. Web asks
//! for every link at once; here a few at a time, none while Discord has said
//! "slow down", and none once 30 codes in an hour turned out not to exist, so
//! a wall of made-up links can't make the account look like it's guessing.
//!
//! Claiming one is `ui::gift_card`'s: from the card, asked first.

use crate::invites::Answer;
use discord::model::{Id, Message};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// A gift Discord sends with a message and an emoji of the giver's: its code
/// is in an embed, not in the text.
pub const CUSTOM_GIFT: u8 = 41;
/// "Unknown gift code": taken back by the giver.
pub const UNKNOWN_GIFT_CODE: u64 = 10038;
/// Every copy is claimed.
const GIFT_EXHAUSTED: u64 = 50050;
/// Only a newer client can show this gift.
const CLIENT_OUTDATED: u64 = 50283;

// ---- finding gifts in text ---------------------------------------------------

/// Most gifts of a message that become cards.
const MOST_PER_MESSAGE: usize = 3;
const GIFT_LINKS: [&str; 3] = [
    "discord.gift/",
    "discordapp.com/gifts/",
    "discord.com/gifts/",
];
const PROMOTION_LINKS: [&str; 2] = ["discord.com/billing/promotions", "promos.discord.gg"];

/// The gift codes in a message, in web's order: gift links, then promotion
/// links; without repeats, three at most.
pub fn codes_of(m: &Message) -> Vec<String> {
    match m.embeds.as_slice() {
        [e] if m.kind == CUSTOM_GIFT && e.kind.as_deref() == Some("gift") => {
            codes_in(e.url.as_deref().unwrap_or_default())
        }
        _ => codes_in(&m.content),
    }
}

fn codes_in(text: &str) -> Vec<String> {
    let mut codes = Vec::new();
    // ("gift" is in every gift link; most messages stop here.)
    if find_ci(text, "gift", 0).is_some() {
        collect(text, &GIFT_LINKS, Some, &mut codes);
    }
    if find_ci(text, "promo", 0).is_some() {
        // `(/|(/)?\?code=)<code>`
        let after = |rest: &'_ str| -> Option<usize> {
            ["/?code=", "?code=", "/"]
                .iter()
                .find(|p| starts_ci(rest, p))
                .map(|p| p.len())
        };
        collect(
            text,
            &PROMOTION_LINKS,
            |rest| after(rest).map(|n| &rest[n..]),
            &mut codes,
        );
    }
    codes
}

/// Every `<link><code>` in `text` that starts it, or follows a space or
/// `http(s)://` (`code_at`: where the code starts in what follows the link).
fn collect<'a>(
    text: &'a str,
    links: &[&str],
    code_at: impl Fn(&'a str) -> Option<&'a str>,
    codes: &mut Vec<String>,
) {
    let mut at = 0;
    while codes.len() < MOST_PER_MESSAGE {
        let Some((start, len)) = links
            .iter()
            .filter_map(|l| find_ci(text, l, at).map(|i| (i, l.len())))
            .min()
        else {
            return;
        };
        at = start + len;
        let before = &text[..start];
        if !(before.is_empty()
            || before.ends_with(' ')
            || ends_ci(before, "http://")
            || ends_ci(before, "https://"))
        {
            continue;
        }
        let Some(rest) = code_at(&text[at..]) else {
            continue;
        };
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(rest.len());
        // (Dashes are for reading: Discord takes the code without them.)
        let code: String = rest[..end]
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        if !code.is_empty() && !codes.contains(&code) {
            codes.push(code);
        }
    }
}

/// Where the ASCII `needle` is in `hay` from `from` on, whatever its case.
fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    hay.as_bytes()
        .get(from..)?
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
        .map(|i| from + i)
}

fn starts_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn ends_ci(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

// ---- what Discord says about a gift --------------------------------------------

/// A gift as Discord answered its lookup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gift {
    /// Who gives it, when Discord says so.
    pub giver: Option<(Id, String)>,
    /// What it is ("Nitro").
    pub name: String,
    pub sku: Option<Id>,
    pub application: Option<Id>,
    /// The store picture's file ("123.webp").
    pub picture: Option<String>,
    pub uses: u64,
    pub max_uses: u64,
    /// You claimed it.
    pub redeemed: bool,
    /// When it runs out (Unix seconds).
    pub expires: Option<i64>,
    /// A subscription's length: how many, and years rather than months.
    pub plan: Option<(u64, bool)>,
    pub subscription: bool,
    /// Wrapped in one of Discord's animated boxes.
    pub boxed: bool,
    /// Flag 2: not for someone who has a subscription already.
    pub new_subscribers_only: bool,
    /// Flag 4: not for the giver.
    pub not_for_giver: bool,
    /// A promotion's code, claimed on Discord's website.
    pub promotion: bool,
}

impl Gift {
    pub fn from_json(v: &Value) -> Option<Self> {
        v["code"].as_str()?;
        let id = |v: &Value| Id::from_value(v);
        let (sku, plan, flags) = (
            &v["store_listing"]["sku"],
            &v["subscription_plan"],
            v["flags"].as_u64().unwrap_or(0),
        );
        let picture = &v["store_listing"]["thumbnail"];
        Some(Gift {
            giver: id(&v["user"]["id"]).map(|i| {
                (
                    i,
                    v["user"]["username"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )
            }),
            name: sku["name"]
                .as_str()
                .or(plan["name"].as_str())
                .unwrap_or_default()
                .to_string(),
            sku: id(&v["sku_id"]),
            application: id(&sku["application_id"]).or_else(|| id(&v["application_id"])),
            picture: id(&picture["id"])
                .filter(|_| {
                    picture["mime_type"]
                        .as_str()
                        .is_none_or(|m| !m.starts_with("video/"))
                })
                .map(|i| {
                    format!(
                        "{i}.{}",
                        if picture["mime_type"] == "image/gif" {
                            "gif"
                        } else {
                            "webp"
                        }
                    )
                }),
            uses: v["uses"].as_u64().unwrap_or(0),
            max_uses: v["max_uses"].as_u64().unwrap_or(1),
            redeemed: v["redeemed"].as_bool().unwrap_or(false),
            expires: v["expires_at"]
                .as_str()
                .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok())
                .map(|e| e.timestamp()),
            plan: plan["interval"]
                .as_u64()
                .map(|i| (plan["interval_count"].as_u64().unwrap_or(1), i == 2)),
            subscription: plan.is_object() || id(&v["subscription_plan_id"]).is_some(),
            boxed: v["gift_style"].is_u64(),
            new_subscribers_only: flags & 2 != 0,
            not_for_giver: flags & 4 != 0,
            promotion: v["promotion"].is_object(),
        })
    }

    /// Every copy is claimed.
    pub fn gone(&self) -> bool {
        self.uses >= self.max_uses
    }

    /// Whether `me` can claim it (Discord web's `isAcceptDisabled`, the other
    /// way round).
    pub fn claimable(&self, me: Claimer) -> bool {
        !(self.redeemed
            || self.gone()
            || self.promotion
            || (self.not_for_giver && me.gave_it)
            || (self.new_subscribers_only && me.subscriber)
            || !me.verified)
    }
}

/// Who would claim a gift.
#[derive(Clone, Copy, Debug)]
pub struct Claimer {
    /// It's their own gift.
    pub gave_it: bool,
    pub subscriber: bool,
    /// Their email address is verified.
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Resolving,
    Known(Box<Gift>),
    /// No such gift, or taken back. `outdated`: only a newer client can show it.
    Gone {
        outdated: bool,
    },
}

// ---- looking gifts up ------------------------------------------------------------

/// A gift link in a loaded message.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub code: String,
    pub channel: Id,
    pub author: Id,
    /// Sent as a gift with a message of its own ([`CUSTOM_GIFT`]).
    pub custom: bool,
}

const AT_ONCE: usize = 3;
/// Lookups started per window.
const PER_WINDOW: u32 = 10;
const WINDOW: Duration = Duration::from_secs(2);
/// Codes that may turn out not to exist within the hour.
const MOST_MISSING: usize = 30;
const HOUR: Duration = Duration::from_secs(3600);
/// How long lookups wait after one got no answer: twice as long each time in
/// a row, up to an hour.
const NO_ANSWER_WAIT: Duration = Duration::from_secs(30);

/// The gift window: what's being claimed, and how far that is.
#[derive(Clone, Debug)]
pub struct Window {
    pub code: String,
    pub channel: Id,
    /// With a message of the giver's ([`CUSTOM_GIFT`]).
    pub custom: bool,
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Confirm,
    Claimed,
    /// It didn't work: why, and whether the browser may do better (a captcha).
    Failed {
        why: String,
        browser: bool,
    },
}

/// Everything about gifts in messages.
#[derive(Default)]
pub struct Gifts {
    known: HashMap<String, State>,
    /// The open channel's gifts (and its thread's), in order.
    pub here: Vec<Seen>,
    in_flight: HashSet<String>,
    /// When the current two-second window started, and how many started in it.
    started: Option<(Instant, u32)>,
    paused_until: Option<Instant>,
    /// How often in a row there was no answer.
    unanswered: u32,
    /// When codes turned out not to exist, oldest first.
    missing: VecDeque<Instant>,
    /// The codes being claimed now.
    pub claiming: HashSet<String>,
    pub window: Option<Window>,
}

impl Gifts {
    pub fn state(&self, code: &str) -> Option<&State> {
        self.known.get(code)
    }

    /// A lookup is on its way, or about to be: not for a gift outside the open
    /// chat, nor while lookups have stopped.
    pub fn pending(&self, code: &str, now: Instant) -> bool {
        self.missing.len() < MOST_MISSING
            && self.paused_until.is_none_or(|u| u <= now)
            && self.here.iter().any(|s| s.code == code)
    }

    /// Lookups that may start now, and when to ask again if some still wait.
    pub fn due(&mut self, now: Instant) -> (Vec<Seen>, Option<Duration>) {
        let mut start = Vec::new();
        if self.here.iter().all(|s| self.known.contains_key(&s.code)) {
            return (start, None);
        }
        if let Some(until) = self.paused_until.filter(|u| *u > now) {
            return (start, Some(until - now));
        }
        while self
            .missing
            .front()
            .is_some_and(|t| now.duration_since(*t) >= HOUR)
        {
            self.missing.pop_front();
        }
        for s in &self.here {
            if self.known.contains_key(&s.code) {
                continue;
            }
            if let Some(oldest) = self
                .missing
                .front()
                .filter(|_| self.missing.len() >= MOST_MISSING)
            {
                return (
                    start,
                    Some(HOUR.saturating_sub(now.duration_since(*oldest))),
                );
            }
            if self.in_flight.len() >= AT_ONCE {
                // (One finishing makes room.)
                break;
            }
            let (since, n) = self
                .started
                .filter(|(at, _)| now.duration_since(*at) < WINDOW)
                .unwrap_or((now, 0));
            if n >= PER_WINDOW {
                return (start, Some(WINDOW - now.duration_since(since)));
            }
            self.started = Some((since, n + 1));
            self.in_flight.insert(s.code.clone());
            self.known.insert(s.code.clone(), State::Resolving);
            start.push(s.clone());
        }
        (start, None)
    }

    /// Discord's answer to a lookup.
    pub fn answered(&mut self, code: &str, answer: &Answer, now: Instant) {
        self.in_flight.remove(code);
        let state = match answer {
            Answer::Status {
                status: 200..=299,
                body,
                ..
            } => Gift::from_json(body).map(|g| State::Known(Box::new(g))),
            Answer::Status {
                status: 429 | 500..,
                ..
            }
            | Answer::Held
            | Answer::Failed(_) => None,
            Answer::Status { body, .. } => {
                self.missing.push_back(now);
                Some(State::Gone {
                    outdated: body["code"].as_u64() == Some(CLIENT_OUTDATED),
                })
            }
        };
        match state {
            Some(state) => {
                self.unanswered = 0;
                self.known.insert(code.to_string(), state);
            }
            None => {
                // No answer to go by: asked again after a while. (The ones
                // asked together count once.)
                if self.paused_until.is_none_or(|until| until <= now) {
                    self.unanswered += 1;
                }
                let doubled = self.unanswered.saturating_sub(1).min(7);
                let mut wait = (NO_ANSWER_WAIT * (1 << doubled)).min(HOUR);
                if let Answer::Status {
                    retry_after: Some(s),
                    ..
                } = answer
                {
                    if s.is_finite() && *s > 0.0 {
                        wait = wait.max(Duration::from_secs_f64(s.min(3600.0)));
                    }
                }
                // (Discord may have asked one of them to wait longer.)
                self.paused_until = self.paused_until.max(Some(now + wait));
                self.known.remove(code);
            }
        }
    }

    /// You claimed it.
    pub fn claimed(&mut self, code: &str) {
        if let Some(State::Known(g)) = self.known.get_mut(code) {
            g.redeemed = true;
            g.uses += 1;
        }
    }

    /// Claiming it failed with Discord's error `error`.
    pub fn refused(&mut self, code: &str, error: Option<u64>) {
        match (error, self.known.get_mut(code)) {
            (Some(UNKNOWN_GIFT_CODE), Some(state)) => *state = State::Gone { outdated: false },
            (Some(GIFT_EXHAUSTED), Some(State::Known(g))) => g.uses = g.max_uses,
            _ => {}
        }
    }

    /// Someone claimed a copy (GIFT_CODE_UPDATE).
    pub fn updated(&mut self, d: &Value) {
        if let (Some(State::Known(g)), Some(uses)) = (
            d["code"].as_str().and_then(|c| self.known.get_mut(c)),
            d["uses"].as_u64(),
        ) {
            g.uses = g.uses.max(uses);
        }
    }

    /// Another account: what's known was the last one's (what it claimed).
    pub fn forget(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn nitro(code: &str) -> Value {
        json!({
            "code": code, "sku_id": "521847234246082599", "application_id": "521842831262875670", "uses": 0, "max_uses": 1, "redeemed": false,
            "expires_at": "2026-12-27T12:00:00.000000+00:00", "gift_style": 4, "flags": 0, "user": { "id": "7", "username": "ferris" },
            "store_listing": { "id": "9", "sku": { "id": "521847234246082599", "name": "Nitro", "application_id": "521842831262875670" }, "thumbnail": { "id": "55", "mime_type": "image/png" } },
            "subscription_plan": { "id": "511651880837840896", "name": "Nitro Monthly", "interval": 1, "interval_count": 1 },
        })
    }

    fn ok(body: Value) -> Answer {
        Answer::Status {
            status: 200,
            body,
            retry_after: None,
        }
    }

    fn seen(code: &str) -> Seen {
        Seen {
            code: code.into(),
            channel: Id(1),
            author: Id(7),
            custom: false,
        }
    }

    const ME: Claimer = Claimer {
        gave_it: false,
        subscriber: false,
        verified: true,
    };

    #[test]
    fn finds_what_web_finds() {
        assert_eq!(
            codes_in("here https://discord.gift/AbCd1234efGH enjoy"),
            ["AbCd1234efGH"]
        );
        assert_eq!(
            codes_in("discord.gift/abc and discord.com/gifts/def"),
            ["abc", "def"]
        );
        assert_eq!(codes_in("HTTPS://DISCORD.GIFT/aB-cD-12"), ["aBcD12"]);
        assert_eq!(codes_in("<https://discordapp.com/gifts/abc>"), ["abc"]);
        // Once each, and three at most.
        assert_eq!(
            codes_in("discord.gift/a discord.gift/a discord.gift/b discord.gift/c discord.gift/d"),
            ["a", "b", "c"]
        );
        assert_eq!(codes_in("https://promos.discord.gg/xyz https://discord.com/billing/promotions?code=q1 https://discord.com/billing/promotions/?code=q2"), ["xyz", "q1", "q2"]);
        // Someone else's site, or no code.
        for no in [
            "notdiscord.gift/abc",
            "https://evil.example/discord.gift/abc",
            "discord.gift/",
            "discord.gift",
            "a gift 🎁 discord.gifts/abc",
            "promo discord.com/billing/promotions",
        ] {
            assert!(codes_in(no).is_empty(), "{no}");
        }
        assert!(codes_in("🎁é").is_empty());
    }

    #[test]
    fn a_gift_with_a_message_has_its_code_in_the_embed() {
        let embed = discord::model::Embed {
            kind: Some("gift".into()),
            url: Some("https://discord.gift/abc".into()),
            ..Default::default()
        };
        let mut m = Message {
            kind: CUSTOM_GIFT,
            content: "Happy birthday! discord.gift/zzz".into(),
            embeds: vec![embed],
            ..Default::default()
        };
        assert_eq!(codes_of(&m), ["abc"]);
        m.kind = 0;
        assert_eq!(codes_of(&m), ["zzz"]);
    }

    #[test]
    fn reads_discords_answer() {
        let g = Gift::from_json(&nitro("abc")).unwrap();
        assert_eq!(
            (g.name.as_str(), g.plan, g.subscription, g.boxed),
            ("Nitro", Some((1, false)), true, true)
        );
        assert_eq!(
            (
                g.picture.as_deref(),
                g.giver.as_ref().map(|(i, n)| (i.0, n.as_str()))
            ),
            (Some("55.webp"), Some((7, "ferris")))
        );
        assert!(Gift::from_json(&json!({ "message": "Unknown" })).is_none());
    }

    #[test]
    fn only_what_you_can_have_is_claimable() {
        let g = Gift::from_json(&nitro("abc")).unwrap();
        assert!(g.claimable(ME));
        assert!(!g.claimable(Claimer {
            verified: false,
            ..ME
        }));
        assert!(!Gift {
            redeemed: true,
            ..g.clone()
        }
        .claimable(ME));
        assert!(!Gift {
            uses: 1,
            ..g.clone()
        }
        .claimable(ME));
        assert!(!Gift {
            promotion: true,
            ..g.clone()
        }
        .claimable(ME));
        assert!(!Gift {
            not_for_giver: true,
            ..g.clone()
        }
        .claimable(Claimer {
            gave_it: true,
            ..ME
        }));
        assert!(!Gift {
            new_subscribers_only: true,
            ..g
        }
        .claimable(Claimer {
            subscriber: true,
            ..ME
        }));
    }

    #[test]
    fn looks_each_up_once_and_at_a_pace() {
        let mut gifts = Gifts {
            here: (0..12).map(|i| seen(&format!("c{i}"))).collect(),
            ..Default::default()
        };
        let t = Instant::now();
        let mut asked = 0;
        for _ in 0..12 {
            let (start, _) = gifts.due(t);
            assert!(start.len() <= AT_ONCE);
            asked += start.len();
            for s in start {
                gifts.answered(&s.code, &ok(nitro(&s.code)), t);
            }
        }
        assert_eq!(asked as u32, PER_WINDOW);
        assert_eq!(gifts.due(t), (vec![], Some(WINDOW)));
        assert_eq!(gifts.due(t + WINDOW).0.len(), 2);
    }

    #[test]
    fn slow_down_and_no_answer_are_asked_again_later() {
        let mut gifts = Gifts {
            here: vec![seen("a")],
            ..Default::default()
        };
        let t = Instant::now();
        assert_eq!(gifts.due(t).0.len(), 1);
        gifts.answered(
            "a",
            &Answer::Status {
                status: 429,
                body: json!({}),
                retry_after: Some(90.0),
            },
            t,
        );
        assert_eq!(gifts.state("a"), None);
        assert_eq!(
            gifts.due(t + Duration::from_secs(60)),
            (vec![], Some(Duration::from_secs(30)))
        );
        assert_eq!(gifts.due(t + Duration::from_secs(91)).0.len(), 1);
        // One asked with it that got no answer doesn't cut the wait short.
        gifts.answered("a", &Answer::Held, t + Duration::from_secs(1));
        assert_eq!(
            gifts.due(t + Duration::from_secs(60)).1,
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn lookups_without_an_answer_get_rarer() {
        let mut gifts = Gifts {
            here: vec![seen("a"), seen("b")],
            ..Default::default()
        };
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..9 {
            assert_eq!(gifts.due(now).0.len(), 2);
            gifts.answered("a", &Answer::Held, now);
            gifts.answered("b", &Answer::Held, now);
            let wait = gifts.due(now).1.unwrap();
            waits.push(wait.as_secs());
            now += wait;
        }
        assert_eq!(waits, [30, 60, 120, 240, 480, 960, 1920, 3600, 3600]);
        // Discord answers again: the next silence starts over.
        assert_eq!(gifts.due(now).0.len(), 2);
        gifts.answered("a", &ok(nitro("a")), now);
        gifts.answered("b", &Answer::Held, now);
        assert_eq!(gifts.due(now).1, Some(NO_ANSWER_WAIT));
    }

    #[test]
    fn made_up_codes_stop_the_lookups() {
        let mut gifts = Gifts::default();
        let t = Instant::now();
        for i in 0..MOST_MISSING {
            gifts.answered(
                &format!("x{i}"),
                &Answer::Status {
                    status: 404,
                    body: json!({ "code": UNKNOWN_GIFT_CODE }),
                    retry_after: None,
                },
                t,
            );
        }
        assert_eq!(gifts.state("x0"), Some(&State::Gone { outdated: false }));
        gifts.here = vec![seen("real")];
        assert_eq!(gifts.due(t), (vec![], Some(HOUR)));
        assert_eq!(gifts.due(t + HOUR).0.len(), 1);
    }

    #[test]
    fn a_gift_others_claimed_is_gone() {
        let mut gifts = Gifts { here: vec![seen("a"), seen("b")], ..Default::default() };
        for c in ["a", "b"] {
            gifts.answered(c, &ok(nitro(c)), Instant::now());
        }
        gifts.refused("a", Some(GIFT_EXHAUSTED));
        assert!(matches!(gifts.state("a"), Some(State::Known(g)) if g.gone() && !g.redeemed));
        gifts.updated(&json!({ "code": "b", "uses": 1 }));
        assert!(matches!(gifts.state("b"), Some(State::Known(g)) if !g.claimable(ME)));
    }
}
