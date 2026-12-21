//! The RustCord user registry: who uses RustCord, since when, and whether
//! they're on it right now. It's what the RustCord badge on profiles reads.
//!
//! A small service (see `server/` at the repository root) keeps one row per
//! user in a private database: a key, the day they first showed up, and when
//! they were last seen. The key is a SHA-256 of the Discord user ID: the
//! service stores no ID, though anyone who already has an ID can work out its
//! key (that is how lookups work). Its rows can't be listed: a client can
//! only ask about users whose IDs it already has.
//!
//! While you're logged in, RustCord says hello every half hour (that both
//! registers you and marks you as online). Quitting, logging out or going
//! Invisible says it's away (`/v1/away`), so it stops showing you on it at
//! once rather than when two hellos have been missed. When a profile is drawn
//! it asks whether that user is on RustCord (`lookup`), and remembers the
//! answer for as long. The service can ask for a longer wait in any answer,
//! so it can take fewer requests without a new RustCord. With "Show that I
//! use RustCord" off it asks the service to hide your row instead of saying
//! hello.
//!
//! Hellos and byes carry a secret of this RustCord's ([`secret`]): the first
//! one the service sees claims your row, and from then on nobody else can say
//! hello for it or hide it.

use crate::backend::{Emitter, Event};
use discord::model::Id;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// The service's address, given when RustCord is built: the
/// `RUSTCORD_REGISTRY_URL` environment variable (`server/README.md`). A build
/// without one has no registry, and nobody gets a badge in it.
const BUILT_IN_URL: Option<&str> = option_env!("RUSTCORD_REGISTRY_URL");

/// Seconds between hellos, and how long an answer about someone is kept before
/// asking again, until the service says otherwise (`every` in its answers).
pub const DEFAULT_EVERY: u64 = 1800;
/// Most users one lookup asks about (the service's limit).
pub const MAX_LOOKUP: usize = 50;

/// Where the registry lives: `RUSTCORD_REGISTRY_URL` when running (to try a
/// registry of your own), else the address RustCord was built with. None =
/// off. Only https, or http on this PC (`node server/dev.mjs`).
pub fn url() -> Option<String> {
    let url = std::env::var("RUSTCORD_REGISTRY_URL").ok().or_else(|| BUILT_IN_URL.map(String::from))?;
    let url = url.trim().trim_end_matches('/');
    allowed(url).then(|| url.to_string())
}

/// Whether `url` may be the registry: https, or http only when the host is
/// exactly this PC, and never with a user name or password in it
/// (`http://127.0.0.1:1@host.example` goes to host.example).
fn allowed(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match u.scheme() {
        "https" => u.host().is_some(),
        "http" => matches!(u.host_str(), Some("127.0.0.1" | "localhost")),
        _ => false,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A user's row key: the hex SHA-256 of "rustcord-user:<id>".
pub fn key(user: Id) -> String {
    hex(&Sha256::digest(format!("rustcord-user:{user}").as_bytes()))
}

/// This account's secret for its row (see `server/registry.mjs`): worked out
/// from one random secret per install, `registry-secret` in the config
/// folder, so it outlives logging out and back in, and two accounts on one
/// PC send secrets that can't be matched up. None without a config folder
/// (unit tests): then none is sent, as by RustCord versions before secrets.
fn secret(me: Id) -> Option<String> {
    let install = install_secret(&crate::paths::config_dir()?.join("registry-secret"))?;
    Some(account_secret(&install, me))
}

fn account_secret(install: &[u8; 32], me: Id) -> String {
    hex(&Sha256::new().chain_update(b"rustcord-registry-secret:").chain_update(install).chain_update(me.to_string()).finalize())
}

/// The install's secret, made the first time it's needed.
fn install_secret(path: &Path) -> Option<[u8; 32]> {
    use rand::RngCore;
    use std::io::Write;
    let read = || -> Option<[u8; 32]> {
        let text = std::fs::read_to_string(path).ok()?;
        let text = text.trim();
        let mut bytes = [0u8; 32];
        if text.len() != 64 {
            return None;
        }
        for (b, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
            *b = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(bytes)
    };
    if let Some(bytes) = read() {
        return Some(bytes);
    }
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let _ = std::fs::create_dir_all(path.parent()?);
    // Never over an existing one (two RustCords starting at once keep the same).
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(hex(&bytes).as_bytes()).ok().map(|()| bytes),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read(),
        Err(e) => {
            log::warn!("registry: couldn't keep its secret: {e}");
            None
        }
    }
}

/// What the service has on one user (its clock's Unix seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub joined: u64,
    /// Their last hello.
    pub seen: u64,
    /// They said they're away since (quit, logged out or went Invisible).
    pub away: bool,
}

impl Row {
    /// Whether they're on it at `now`, with `every` seconds between hellos: a
    /// hello within the last two, and not away since.
    pub fn online_at(&self, now: u64, every: u64) -> bool {
        !self.away && now.saturating_sub(self.seen) <= online_for(every)
    }
}

/// The seconds between hellos the service asked for, kept between 5 minutes
/// and a day so a broken answer can neither flood it nor stop the hellos.
pub fn every(asked: Option<u64>) -> u64 {
    asked.unwrap_or(DEFAULT_EVERY).clamp(300, 86_400)
}

/// How long after their last hello someone still counts as "using RustCord
/// right now": two missed hellos, and a minute for the network.
pub fn online_for(every: u64) -> u64 {
    2 * every + 60
}

/// How long "no badge" stays a good answer. Someone gets a badge only by
/// installing RustCord and turning it on, so the profiles opened of people
/// without one (most of them) are asked about once a day.
pub const NO_BADGE_FRESH: u64 = 86_400;
/// Answers kept on disk between runs (the newest).
pub const ANSWERS_KEPT: usize = 2_000;

/// How long an answer about someone stays good: a RustCord user's is asked
/// for again after a hello's time, for "Using RustCord right now" (their
/// badge shows from the old answer meanwhile); "no badge" for a day.
pub fn fresh_for(has_badge: bool, every: u64) -> u64 {
    if has_badge {
        every
    } else {
        NO_BADGE_FRESH
    }
}

/// An answer as RustCord keeps it: the row of a RustCord user, the
/// service's clock then, and when it came (this computer's Unix seconds).
pub type Known = (Option<Row>, u64, u64);

/// The answers worth keeping on disk (`now`: this computer's Unix seconds):
/// the newest, each a badge or a "no badge" that is still good.
pub fn encode_known(known: &HashMap<Id, Known>, now: u64) -> Vec<u8> {
    let mut rows: Vec<(&Id, &Known)> = known.iter().filter(|(_, (row, _, at))| row.is_some() || now.saturating_sub(*at) < NO_BADGE_FRESH).collect();
    rows.sort_unstable_by_key(|(_, (_, _, at))| std::cmp::Reverse(*at));
    rows.truncate(ANSWERS_KEPT);
    let list: Vec<Value> = rows.into_iter().map(|(id, (row, then, at))| json!([id.0.to_string(), row.map(|r| r.joined), row.map(|r| r.seen), then, at, row.is_some_and(|r| r.away)])).collect();
    serde_json::to_vec(&list).unwrap_or_default()
}

/// Answers kept by [`encode_known`] (nothing for anything else).
pub fn decode_known(bytes: &[u8]) -> HashMap<Id, Known> {
    let Ok(Value::Array(list)) = serde_json::from_slice::<Value>(bytes) else { return HashMap::new() };
    let entry = |e: &Value| -> Option<(Id, Known)> {
        let id = Id(e.get(0)?.as_str()?.parse().ok()?);
        let away = e.get(5).and_then(Value::as_bool) == Some(true);
        let row = e.get(1)?.as_u64().zip(e.get(2)?.as_u64()).map(|(joined, seen)| Row { joined, seen, away });
        Some((id, (row, e.get(3)?.as_u64()?, e.get(4)?.as_u64()?)))
    };
    list.iter().take(ANSWERS_KEPT).filter_map(entry).collect()
}

/// The service's answer about some users.
#[derive(Clone, Debug, Default)]
pub struct Answer {
    /// The service's clock when it answered (Unix seconds).
    pub now: u64,
    /// Seconds between hellos the service asks for (None: it didn't say).
    pub every: Option<u64>,
    /// Everyone asked about: their row, for RustCord users.
    pub users: Vec<(Id, Option<Row>)>,
}

impl Answer {
    /// Read the service's reply for the users it was asked about: each a
    /// `[joined, seen]`, with a third entry, 1, when they're away.
    pub fn parse(v: &Value, asked: &[Id]) -> Option<Answer> {
        let row = |e: &Value| Some(Row { joined: e.get(0)?.as_u64()?, seen: e.get(1)?.as_u64()?, away: e.get(2).and_then(Value::as_u64) == Some(1) });
        let rows: HashMap<&str, Row> = v["users"].as_object()?.iter().filter_map(|(k, e)| Some((k.as_str(), row(e)?))).collect();
        let users = asked.iter().map(|id| (*id, rows.get(key(*id).as_str()).copied())).collect();
        Some(Answer { now: v["now"].as_u64()?, every: v["every"].as_u64(), users })
    }
}

/// Whether Discord's live presence lets the badge say someone is on RustCord
/// right now: not while Discord shows them offline (or Invisible), and, when
/// it says which apps they're on, only while one is a web session, which is
/// how RustCord connects (as Chrome, or Safari on macOS). A presence Discord
/// hasn't sent (someone you share no loaded list with) leaves it to the registry.
pub fn presence_allows(presence: Option<&discord::model::Presence>) -> bool {
    let Some(p) = presence else { return true };
    let c = &p.client_status;
    if p.status == "offline" {
        return false;
    }
    let says = c.desktop.is_some() || c.mobile.is_some() || c.web.is_some() || c.embedded.is_some();
    !says || c.web.is_some()
}

/// What a profile shows for one user.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Membership {
    /// Unix seconds.
    pub joined: u64,
    pub online: bool,
}

/// The longest answer that is read. 50 keys answer in about 5 KB, so anything
/// near this isn't the registry's.
const MAX_ANSWER: usize = 64 * 1024;

fn client() -> Result<reqwest::Client, String> {
    // The registry never redirects; following one could send the request to
    // another host, or over plain http.
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("DiscordObsidian")
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())
}

async fn post(client: &reqwest::Client, url: String, body: Value, asked: &[Id]) -> Result<Answer, String> {
    let mut resp = client.post(url).json(&body).send().await.map_err(|e| e.to_string())?;
    if resp.status() == reqwest::StatusCode::FORBIDDEN {
        return Err("another Discord Obsidian (a reinstall, or another PC) has claimed this account's row; \
                    it's free again 30 days after that one's last hello"
            .to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("the registry answered {}", resp.status()));
    }
    let too_long = || "the registry's answer is too long".to_string();
    if resp.content_length().is_some_and(|n| n > MAX_ANSWER as u64) {
        return Err(too_long());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > MAX_ANSWER {
            return Err(too_long());
        }
        bytes.extend_from_slice(&chunk);
    }
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    Answer::parse(&v, asked).ok_or_else(|| "the registry sent something unreadable".to_string())
}

/// What a call to the service about yourself says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Say {
    /// You're on it (and registered, the first time).
    Hello,
    /// "Show that I use RustCord" is off: hide your row.
    Bye,
    /// You're not on it for now (quit, logged out, Invisible).
    Away,
}

/// Say hello, bye or away; the answer is about you.
async fn hello(client: &reqwest::Client, base: &str, me: Id, secret: Option<&str>, say: Say) -> Result<Answer, String> {
    let path = match say {
        Say::Hello => "hello",
        Say::Bye => "bye",
        Say::Away => "away",
    };
    let mut body = json!({ "key": key(me) });
    if let Some(secret) = secret {
        body["secret"] = json!(secret);
    }
    post(client, format!("{base}/v1/{path}"), body, &[me]).await
}

/// Ask whether these users are on RustCord.
async fn lookup(client: &reqwest::Client, base: &str, users: &[Id]) -> Result<Answer, String> {
    let mut answer = Answer::default();
    for chunk in users.chunks(MAX_LOOKUP) {
        let keys: Vec<String> = chunk.iter().map(|u| key(*u)).collect();
        let part = post(client, format!("{base}/v1/lookup"), json!({ "keys": keys }), chunk).await?;
        answer.now = part.now;
        answer.every = part.every;
        answer.users.extend(part.users);
    }
    Ok(answer)
}

/// Runs for as long as you're logged in (the backend aborts it on logout or
/// when the setting changes): hellos while `say` is [`Say::Hello`]; a bye or
/// an away is said once (retried until it gets through).
pub async fn run(em: Emitter, me: Id, say: Say) {
    let Some(base) = url() else { return };
    let client = match client() {
        Ok(c) => c,
        Err(e) => {
            log::warn!("registry: no HTTP client: {e}");
            return;
        }
    };
    let secret = secret(me);
    let mut failures = 0u32;
    let mut wait_secs = DEFAULT_EVERY;
    loop {
        match hello(&client, &base, me, secret.as_deref(), say).await {
            Ok(a) => {
                failures = 0;
                wait_secs = every(a.every);
                em.emit(Event::Registry(a));
            }
            Err(e) => {
                failures += 1;
                // Once per outage is enough in the log.
                if failures == 1 {
                    log::warn!("registry: {e}");
                }
            }
        }
        // A bye or an away has nothing to keep fresh.
        if say != Say::Hello && failures == 0 {
            return;
        }
        // A failed hello is retried after 1, 2, 4… minutes, at most an hour
        // apart: the service may be down for the day (Cloudflare's daily
        // limit), and retrying faster would only use up tomorrow's sooner.
        let wait = if failures == 0 { wait_secs } else { (60u64 << (failures - 1).min(6)).min(3600) };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// Say you're away now, waiting at most `within` (quitting doesn't wait on a
/// slow network for long). Only while sharing: with the setting off the
/// service isn't contacted.
pub async fn away(me: Id, within: Duration) {
    let Some(base) = url() else { return };
    let Ok(client) = client() else { return };
    match tokio::time::timeout(within, hello(&client, &base, me, secret(me).as_deref(), Say::Away)).await {
        Ok(Ok(_)) => log::info!("registry: away"),
        Ok(Err(e)) => log::warn!("registry: away: {e}"),
        Err(_) => log::warn!("registry: away took too long"),
    }
}

/// One lookup for the profiles being drawn. A failure answers nothing, so
/// they're asked about again once the app's own wait is over.
pub async fn ask(em: Emitter, users: Vec<Id>) {
    let Some(base) = url() else { return };
    let result = match client() {
        Ok(c) => lookup(&c, &base, &users).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(a) => em.emit(Event::Registry(a)),
        Err(e) => log::warn!("registry: lookup failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_kept_on_disk_come_back_but_old_no_badges_dont() {
        let now = 1_000_000;
        let known: HashMap<Id, Known> = [
            (Id(1), (Some(Row { joined: 100, seen: 200, away: true }), 300, now - 10 * NO_BADGE_FRESH)),
            (Id(2), (None, 300, now - 60)),
            (Id(3), (None, 300, now - NO_BADGE_FRESH)),
        ]
        .into();
        let back = decode_known(&encode_known(&known, now));
        // A badge is kept however old (only "right now" needs a new answer).
        assert_eq!(back.get(&Id(1)), known.get(&Id(1)));
        assert_eq!(back.get(&Id(2)), known.get(&Id(2)));
        assert!(!back.contains_key(&Id(3)));
        assert!(decode_known(b"not json").is_empty());
        assert_eq!(fresh_for(true, 1800), 1800);
        assert_eq!(fresh_for(false, 1800), NO_BADGE_FRESH);
    }

    #[test]
    fn the_service_sets_the_wait_within_bounds() {
        assert_eq!(every(None), DEFAULT_EVERY);
        assert_eq!(every(Some(3600)), 3600);
        assert_eq!(every(Some(0)), 300);
        assert_eq!(every(Some(u64::MAX)), 86_400);
        assert_eq!(online_for(300), 660);
        let v = json!({ "now": 5, "every": 900, "users": {} });
        assert_eq!(Answer::parse(&v, &[]).unwrap().every, Some(900));
        assert_eq!(Answer::parse(&json!({ "now": 5, "users": {} }), &[]).unwrap().every, None);
    }

    #[test]
    fn keys_hide_the_id_and_stay_stable() {
        let k = key(Id(1000));
        assert_eq!(k.len(), 64);
        assert!(!k.contains("1000"));
        assert_eq!(k, key(Id(1000)));
        assert_ne!(k, key(Id(1001)));
        assert!(k.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn only_https_or_http_on_this_pc() {
        for ok in ["https://registry.example", "http://127.0.0.1:8787", "http://localhost:8787"] {
            assert!(allowed(ok), "{ok}");
        }
        for bad in [
            "http://127.0.0.1:1@host.example",
            "http://localhost.evil.example",
            "http://example.com",
            "https://user:pw@registry.example",
            "ftp://registry.example",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
    }

    /// Against a running registry (`node server/dev.mjs`, then
    /// `RUSTCORD_REGISTRY_URL=http://127.0.0.1:8787 cargo test -- --ignored registry`).
    #[tokio::test]
    #[ignore]
    async fn talks_to_a_running_registry() {
        let base = url().expect("set RUSTCORD_REGISTRY_URL");
        let client = client().unwrap();
        // Fresh IDs each run, so a registry that keeps its rows works too.
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let (a, b, nobody) = (Id(seed), Id(seed + 1), Id(seed + 2));
        let (mine, theirs) = (account_secret(&[1; 32], a), account_secret(&[2; 32], a));
        let first = hello(&client, &base, a, Some(&mine), Say::Hello).await.unwrap();
        let joined = first.users[0].1.expect("hello answers about yourself").joined;
        assert!(joined <= first.now);
        hello(&client, &base, b, Some(&account_secret(&[1; 32], b)), Say::Hello).await.unwrap();
        // Asking about three people answers about exactly those three.
        let seen = lookup(&client, &base, &[a, b, nobody]).await.unwrap();
        assert_eq!(seen.users.len(), 3);
        assert_eq!(seen.users[0].1.map(|r| r.joined), Some(joined));
        assert!(seen.users[1].1.is_some());
        assert_eq!(seen.users[2], (nobody, None));
        // Another RustCord can't take the row, or take it down.
        assert!(hello(&client, &base, a, Some(&theirs), Say::Hello).await.is_err());
        assert!(hello(&client, &base, a, Some(&theirs), Say::Bye).await.is_err());
        assert!(hello(&client, &base, a, Some(&theirs), Say::Away).await.is_err());
        // Away: still a user, no longer on it, until the next hello.
        let away = hello(&client, &base, a, Some(&mine), Say::Away).await.unwrap().users[0].1.unwrap();
        assert!(away.away && !away.online_at(away.seen, DEFAULT_EVERY));
        assert!(hello(&client, &base, a, Some(&mine), Say::Hello).await.unwrap().users[0].1.is_some_and(|r| !r.away));
        // The setting off: hidden for everyone.
        assert_eq!(hello(&client, &base, a, Some(&mine), Say::Bye).await.unwrap().users[0].1, None);
        assert_eq!(lookup(&client, &base, &[a]).await.unwrap().users[0].1, None);
        // And back on, with the same join date.
        assert_eq!(hello(&client, &base, a, Some(&mine), Say::Hello).await.unwrap().users[0].1.map(|r| r.joined), Some(joined));
    }

    #[test]
    fn each_install_and_account_has_its_own_secret() {
        let dir = std::env::temp_dir().join(format!("obsidian-registry-secret-{}", std::process::id()));
        let path = dir.join("registry-secret");
        let _ = std::fs::remove_dir_all(&dir);
        let made = install_secret(&path).expect("made");
        assert_eq!(install_secret(&path), Some(made), "kept, not made again");
        let mine = account_secret(&made, Id(1));
        assert_eq!(mine.len(), 64);
        assert!(mine.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(mine, account_secret(&made, Id(2)));
        assert_ne!(mine, account_secret(&[0; 32], Id(1)));
        assert!(!mine.contains(&hex(&made)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_cover_everyone_asked() {
        let (a, b) = (Id(1), Id(2));
        let (c, d) = (Id(3), Id(4));
        let v = json!({ "now": 1_800_000_000u64, "users": {
            key(a): [1_700_000_000u64, 1_799_999_900u64],
            key(c): [1_700_000_000u64, 1_799_999_900u64, 1],
            "junk": ["x"],
        } });
        let s = Answer::parse(&v, &[a, b, c, d]).unwrap();
        assert_eq!(s.now, 1_800_000_000);
        let row = |away| Some(Row { joined: 1_700_000_000, seen: 1_799_999_900, away });
        assert_eq!(s.users, vec![(a, row(false)), (b, None), (c, row(true)), (d, None)]);
    }

    #[test]
    fn discords_presence_must_agree_that_they_are_on_it() {
        use discord::model::{ClientStatus, Presence};
        let on = |status: &str, client_status: ClientStatus| presence_allows(Some(&Presence { status: status.into(), client_status, ..Default::default() }));
        let web = ClientStatus { web: Some("online".into()), ..Default::default() };
        let desktop_only = ClientStatus { desktop: Some("online".into()), ..Default::default() };
        let phone_and_web = ClientStatus { mobile: Some("idle".into()), web: Some("idle".into()), ..Default::default() };
        assert!(presence_allows(None), "nothing from Discord: the registry decides");
        assert!(on("online", web.clone()));
        assert!(on("idle", phone_and_web));
        assert!(on("dnd", ClientStatus::default()), "a presence without its apps");
        assert!(!on("offline", ClientStatus::default()), "offline, or Invisible");
        assert!(!on("offline", web));
        assert!(!on("online", desktop_only), "only on Discord's own app now");
    }

    #[test]
    fn on_it_now_means_a_recent_hello_and_not_away() {
        let row = Row { joined: 0, seen: 10_000, away: false };
        assert!(row.online_at(10_000, 300));
        assert!(row.online_at(10_000 + online_for(300), 300));
        assert!(!row.online_at(10_001 + online_for(300), 300), "two hellos missed");
        assert!(!Row { away: true, ..row }.online_at(10_000, 300), "quit a moment ago");
    }
}
