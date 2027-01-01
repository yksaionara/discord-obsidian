//! "Listening to SoundCloud" in your presence, as "Listening to Spotify" is
//! for a connected Spotify account: the track, its artist, its cover and how
//! far in, on Windows, Linux and macOS.
//!
//! SoundCloud plays in a browser tab, and the browser hands the system's media
//! controls what plays (`nowplaying`: title, artist, playlist, cover, position)
//! as it changes, but not which site it comes from. What tells SoundCloud apart:
//! - its tab's title, while a track plays: "<title> by <artist>" ("<title> in
//!   <playlist>" in a playlist), the very title and artist it hands the
//!   browser, in a browser window's title on screen;
//! - the page's address, where the system is told it (some Linux players);
//! - after either, the same player playing on: the next tracks of the queue,
//!   with the tab in the background, unless something says otherwise.
//!
//! Only then is SoundCloud itself asked about the track (title and uploader,
//! from this PC, without cookies): its page, artist page, exact length and
//! cover. The cover the browser shows must match the one SoundCloud has (a
//! 64-bit picture fingerprint), so a track played next on another site in
//! the same browser is never taken for SoundCloud's. Nothing is polled: the
//! system says when the song changes (a window that comes to the front with
//! a SoundCloud title is looked for every 15 seconds while an unrecognised
//! song plays in a browser).
//!
//! The pictures, the links and the "Listen on SoundCloud" button belong to
//! a Discord application of RustCord's (`APP_ID`).

use crate::presence::Shared as Presence;
use nowplaying::{Cover, Player, Watcher};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

/// The Discord application the status's pictures and button belong to (an
/// activity can only carry those of an application): RustCord's "SoundCloud".
/// None would leave the status its text and time bar.
const APP_ID: Option<&str> = Some("1583616718948012064");

/// What the backend tells the SoundCloud task.
pub enum Msg {
    /// Whether to share (online, sharing your activity, the setting on), and
    /// the account's connection to Discord (for the pictures). Sent when it
    /// changes and after every new session, which starts with a bare presence.
    Share { on: bool, http: discord::Http },
}

/// Runs for as long as RustCord does: listens to the system's players while
/// sharing, and keeps your presence's SoundCloud activity up to date.
pub async fn run(mut rx: UnboundedReceiver<Msg>, presence: Presence) {
    let changed = Arc::new(tokio::sync::Notify::new());
    let mut watcher: Option<Arc<Watcher>> = None;
    let mut http: Option<discord::Http> = None;
    let mut looker = Looker::default();
    let mut again: Option<tokio::time::Instant> = None;
    // The first change since the last look.
    let mut unseen: Option<tokio::time::Instant> = None;
    // A message that came during a look (and cut it short).
    let mut early: Option<Option<Msg>> = None;
    loop {
        let msg = match early.take() {
            Some(msg) => Some(msg),
            None => tokio::select! {
                msg = rx.recv() => Some(msg),
                () = changed.notified() => {
                    let now = tokio::time::Instant::now();
                    again = Some(settled(*unseen.get_or_insert(now), now));
                    continue;
                }
                () = async { tokio::time::sleep_until(again.unwrap_or_else(tokio::time::Instant::now)).await }, if again.is_some() => None,
            },
        };
        unseen = None;
        match msg {
            Some(None) => break,
            Some(Some(Msg::Share { on, http: h })) => {
                http = Some(h);
                if on && watcher.is_none() {
                    let c = changed.clone();
                    watcher = tokio::task::spawn_blocking(move || Watcher::start(move || c.notify_one())).await.ok().flatten().map(Arc::new);
                    if watcher.is_none() {
                        log::info!("soundcloud: this system doesn't say what plays");
                    }
                } else if !on {
                    watcher = None;
                    looker.lock = None;
                }
            }
            None => {}
        }
        // Sharing turned off or another account mid-look: what it found is
        // dropped, and the message handled first.
        let (now, next) = match (&watcher, &http) {
            (Some(w), Some(h)) => tokio::select! {
                found = looker.look(w, h) => found,
                msg = rx.recv() => {
                    early = Some(msg);
                    continue;
                }
            },
            _ => (None, None),
        };
        again = next.map(|d| tokio::time::Instant::now() + d);
        if let Ok(mut p) = presence.lock() {
            // (Told to stop just now: what it found isn't shown any more.)
            match rx.try_recv() {
                Ok(msg) => early = Some(Some(msg)),
                Err(_) => p.set_soundcloud(now),
            }
        }
    }
}

/// When to look at what plays after a change at `now`, the first one since the
/// last look having come at `first`.
fn settled(first: tokio::time::Instant, now: tokio::time::Instant) -> tokio::time::Instant {
    (now + SETTLE).min(first + SETTLED)
}

/// SoundCloud's "by" and "in" in the languages it comes in.
const BY: &[&str] = &["by", "von", "par", "de", "di", "door", "por", "av", "od", "przez"];
const IN: &[&str] = &["in", "dans", "en", "em", "på", "w"];

/// Whether a window title is SoundCloud's tab title for `p`, the browser's
/// own ending (" - Google Chrome", " and 3 more pages - Microsoft Edge"…)
/// aside.
fn soundcloud_title(window: &str, p: &Player) -> bool {
    let window = window.trim_start_matches("▶ ");
    let Some(rest) = window.strip_prefix(p.title.as_str()).and_then(|r| r.strip_prefix(' ')) else { return false };
    let named = |words: &[&str], name: &str| {
        !name.is_empty()
            && words.iter().any(|w| {
                rest.strip_prefix(w).and_then(|r| r.strip_prefix(' ')).and_then(|r| r.strip_prefix(name)).is_some_and(|end| end.is_empty() || end.starts_with(' '))
            })
    };
    named(BY, &p.artist) || named(IN, &p.album)
}

/// Whether a window shows `p`'s title as some other site's ("<title> -
/// YouTube - Google Chrome").
fn other_site(window: &str, p: &Player) -> bool {
    window.trim_start_matches("▶ ").strip_prefix(p.title.as_str()).is_some_and(|rest| rest.starts_with(" - ") || rest.starts_with(" | ") || rest.starts_with(" — ")) && !soundcloud_title(window, p)
}

/// Whether a page address is SoundCloud's.
fn soundcloud_url(url: &str) -> bool {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| h == "soundcloud.com" || h.ends_with(".soundcloud.com"))).unwrap_or(false)
}

/// A pause longer than this ends it (a SoundCloud tab paused and left).
const PAUSED_FOR: Duration = Duration::from_secs(30 * 60);
/// How often a browser song nothing says is SoundCloud's is looked at again
/// (its tab may come to the front).
const RECHECK: Duration = Duration::from_secs(15);
/// How long it stays quiet after a change before the song is looked at: whoever
/// skips through a queue passes over songs nobody needs to hear of, and each
/// asked SoundCloud for its track and Discord for its cover, until Discord
/// answered "too many requests" (2026-12-31).
const SETTLE: Duration = Duration::from_secs(2);
/// The longest a player that never stays quiet is waited for.
const SETTLED: Duration = Duration::from_secs(10);
/// How often Discord is asked for a cover at most: once the first few are used
/// up it takes one every 4 seconds.
const PICTURES_EVERY: Duration = Duration::from_secs(5);
/// How many tracks are remembered (replays ask SoundCloud nothing).
const KEPT: usize = 64;

/// A track as SoundCloud describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub title: String,
    /// The artist (the label's name for it, else the uploader's).
    pub artist: String,
    /// The uploader's name: what the browser is told as the artist.
    pub uploader: String,
    pub url: String,
    pub artist_url: String,
    /// The cover (else the uploader's picture), at SoundCloud's "-large" size.
    pub artwork: Option<String>,
    pub duration_ms: Option<u64>,
    pub album: Option<String>,
}

impl Track {
    /// The tracks in a search answer.
    fn all(v: &Value) -> Vec<Track> {
        let text = |v: &Value| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        v["collection"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                let uploader = text(&t["user"]["username"])?;
                Some(Track {
                    title: text(&t["title"])?,
                    artist: text(&t["publisher_metadata"]["artist"]).unwrap_or_else(|| uploader.clone()),
                    url: text(&t["permalink_url"]).filter(|u| soundcloud_url(u))?,
                    artist_url: text(&t["user"]["permalink_url"]).filter(|u| soundcloud_url(u)).unwrap_or_default(),
                    artwork: text(&t["artwork_url"]).or_else(|| text(&t["user"]["avatar_url"])).filter(|u| u.starts_with("https://")),
                    duration_ms: t["duration"].as_u64().filter(|d| *d > 0),
                    album: text(&t["publisher_metadata"]["album_title"]),
                    uploader,
                })
            })
            .collect()
    }

    /// Whether this is the track a player names.
    fn is(&self, p: &Player) -> bool {
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        same(&self.title, &p.title) && (same(&self.uploader, &p.artist) || same(&self.artist, &p.artist))
    }

    /// The cover at `size` ("t500x500", "large"…).
    fn artwork_at(&self, size: &str) -> Option<String> {
        self.artwork.as_ref().map(|u| u.replacen("-large.", &format!("-{size}."), 1))
    }
}

/// A 64-bit fingerprint of a picture (a difference hash): the same picture
/// at another size or compression gives nearly the same bits.
fn fingerprint(bytes: &[u8]) -> Option<u64> {
    let grey = image::load_from_memory(bytes).ok()?.into_luma8();
    let small = image::imageops::resize(&grey, 9, 8, image::imageops::FilterType::Triangle);
    let mut bits = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            bits = (bits << 1) | u64::from(small.get_pixel(x, y)[0] > small.get_pixel(x + 1, y)[0]);
        }
    }
    Some(bits)
}

/// Whether two fingerprints are of the same picture.
fn alike(a: u64, b: u64) -> bool {
    (a ^ b).count_ones() <= 10
}

/// Why a player is taken for SoundCloud's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Evidence {
    /// Its tab's title or page says so.
    Seen,
    /// It played SoundCloud's last track and plays on.
    Followed,
}

/// The SoundCloud player, from one look to the next.
struct Lock {
    player: String,
    song: (String, String),
    /// When this song was first seen playing (for a player that gives no position).
    since_ms: u64,
    paused_at: Option<Instant>,
    track: Option<Arc<Track>>,
}

/// What SoundCloud said about a song.
#[derive(Clone)]
struct Known {
    /// Its track (None: SoundCloud has none by that title and uploader).
    track: Option<Arc<Track>>,
    /// The fingerprint of the track's cover, when the player's matched it:
    /// a player out of sight must show it again to be taken for SoundCloud's.
    cover: Option<u64>,
}

/// SoundCloud's web client ID (what its own pages send), and its logo.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Site {
    client_id: String,
    logo: Option<String>,
}

#[derive(Default)]
struct Looker {
    lock: Option<Lock>,
    /// What SoundCloud said about each song asked about.
    known: HashMap<(String, String), Known>,
    order: VecDeque<(String, String)>,
    site: Option<Site>,
    /// When asking SoundCloud last failed (asked again a minute later).
    failed_at: Option<Instant>,
    /// Picture URL → Discord's `mp:` path for it ("": Discord refused it).
    assets: HashMap<String, String>,
    /// When asking Discord for pictures last failed (asked again a minute later).
    assets_failed_at: Option<Instant>,
    /// When Discord was last asked for pictures.
    assets_asked_at: Option<Instant>,
}

impl Looker {
    /// The activity for what plays now (None: nothing of SoundCloud's), and
    /// when to look again without being told.
    async fn look(&mut self, w: &Arc<Watcher>, http: &discord::Http) -> (Option<Value>, Option<Duration>) {
        let players: Vec<Player> = w.players().into_iter().filter(|p| p.browser && !p.title.is_empty()).collect();
        let unknown_playing = |players: &[Player]| players.iter().any(|p| p.playing).then_some(RECHECK);
        if players.is_empty() {
            self.lock = None;
            return (None, None);
        }
        // A pause long enough ends it, noticed or not (a PC asleep).
        if self.lock.as_ref().is_some_and(|l| l.paused_at.is_some_and(|at| at.elapsed() > PAUSED_FOR)) {
            self.lock = None;
        }
        let titles = tokio::task::spawn_blocking(nowplaying::window_titles).await.unwrap_or_default();
        let seen = |p: &Player| p.url.as_deref().is_some_and(soundcloud_url) || titles.iter().any(|t| soundcloud_title(t, p));
        // Another site's page, or a window showing its title as another site's.
        let elsewhere = |p: &Player| p.url.as_deref().is_some_and(|u| !soundcloud_url(u)) || titles.iter().any(|t| other_site(t, p));
        let locked = self.lock.as_ref().and_then(|l| players.iter().find(|p| p.id == l.player)).filter(|p| !elsewhere(p));
        let (p, evidence) = match (players.iter().find(|p| p.playing && seen(p)).or_else(|| players.iter().find(|p| seen(p))), locked) {
            (Some(p), _) => (p.clone(), Evidence::Seen),
            (None, Some(p)) => (p.clone(), Evidence::Followed),
            (None, None) => {
                self.lock = None;
                return (None, unknown_playing(&players));
            }
        };
        let song = (p.title.clone(), p.artist.clone());
        let now_ms = now_ms();
        let same_song = self.lock.as_ref().is_some_and(|l| l.player == p.id && l.song == song);
        if !same_song {
            let Some(track) = self.identify(w, &p, evidence).await else {
                self.lock = None;
                return (None, unknown_playing(&players));
            };
            self.lock = Some(Lock { player: p.id.clone(), song, since_ms: now_ms, paused_at: None, track });
        }
        let lock = self.lock.as_mut().expect("just set");
        // Paused: still on your status, without its time bar (Spotify's goes);
        // looked at again when the pause has gone on long enough to end it.
        let again = if p.playing {
            lock.paused_at = None;
            None
        } else {
            let paused = lock.paused_at.get_or_insert_with(Instant::now).elapsed();
            Some(PAUSED_FOR.saturating_sub(paused) + Duration::from_secs(1))
        };
        let (track, since_ms) = (lock.track.clone(), lock.since_ms);
        let (assets, rest_in) = match (&track, APP_ID) {
            (Some(t), Some(app)) => self.pictures(http, app, t).await,
            _ => Default::default(),
        };
        let again = [again, rest_in].into_iter().flatten().min();
        (Some(activity(&p, track.as_deref(), since_ms, now_ms, &assets, self.site.as_ref().and_then(|s| s.logo.as_deref()))), again)
    }

    /// Whether `p` plays SoundCloud's track: Some(its track, or None when
    /// SoundCloud couldn't say which), None when it isn't SoundCloud's.
    async fn identify(&mut self, w: &Arc<Watcher>, p: &Player, evidence: Evidence) -> Option<Option<Arc<Track>>> {
        let song = (p.title.clone(), p.artist.clone());
        if let Some(known) = self.known.get(&song).cloned() {
            return match (known.track, evidence) {
                (track, Evidence::Seen) => Some(track),
                // Out of sight: only with the cover SoundCloud's track has
                // (the same song can play on another site next).
                (Some(t), Evidence::Followed) => {
                    let theirs = self.cover(w, p).await.as_deref().and_then(fingerprint);
                    matches!((theirs, known.cover), (Some(a), Some(b)) if alike(a, b)).then_some(Some(t))
                }
                (None, Evidence::Followed) => None,
            };
        }
        let cover = self.cover(w, p).await;
        let answer = match self.search(p).await {
            Ok(tracks) => tracks,
            Err(e) => {
                log::info!("soundcloud: couldn't ask SoundCloud about the track: {e}");
                // Unasked: only a title or page that says SoundCloud's is enough.
                return (evidence == Evidence::Seen).then_some(None);
            }
        };
        let theirs = cover.as_deref().and_then(fingerprint);
        let mut first = None;
        let mut matched = None;
        for t in answer.into_iter().filter(|t| t.is(p)) {
            let t = Arc::new(t);
            first.get_or_insert_with(|| t.clone());
            if let (Some(theirs), Some(url)) = (theirs, t.artwork_at("large")) {
                if let Some(ours) = self.fetch_fingerprint(&url).await.filter(|ours| alike(*ours, theirs)) {
                    matched = Some((t, ours));
                    break;
                }
            }
        }
        let known = match (matched, evidence) {
            (Some((t, ours)), _) => Known { track: Some(t), cover: Some(ours) },
            // Out of sight, only a cover that matches says SoundCloud's.
            (None, Evidence::Followed) => return None,
            // The title says SoundCloud's: the track named like it, if any.
            (None, Evidence::Seen) => Known { track: first, cover: None },
        };
        let found = known.track.clone();
        self.remember(song, known);
        Some(found)
    }

    fn remember(&mut self, song: (String, String), known: Known) {
        if self.known.insert(song.clone(), known).is_none() {
            self.order.push_back(song);
        }
        while self.order.len() > KEPT {
            if let Some(old) = self.order.pop_front() {
                self.known.remove(&old);
            }
        }
    }

    /// The cover the player shows, as bytes.
    async fn cover(&self, w: &Arc<Watcher>, p: &Player) -> Option<Vec<u8>> {
        let (w, id) = (w.clone(), p.id.clone());
        match tokio::task::spawn_blocking(move || w.cover(&id)).await.ok().flatten()? {
            Cover::Bytes(b) => Some(b),
            Cover::Url(url) => fetch(&url, nowplaying::MAX_COVER).await.ok(),
        }
    }

    async fn fetch_fingerprint(&self, url: &str) -> Option<u64> {
        let bytes = fetch(url, nowplaying::MAX_COVER).await.ok()?;
        fingerprint(&bytes)
    }

    /// SoundCloud's tracks named like `p`'s.
    async fn search(&mut self, p: &Player) -> Result<Vec<Track>, String> {
        if self.failed_at.is_some_and(|at| at.elapsed() < Duration::from_secs(60)) {
            return Err("asked again in a minute".into());
        }
        let result = self.search_once(p).await;
        self.failed_at = result.is_err().then(Instant::now);
        result
    }

    async fn search_once(&mut self, p: &Player) -> Result<Vec<Track>, String> {
        let mut fresh = false;
        if self.site.is_none() {
            self.site = load_site();
        }
        if self.site.is_none() {
            self.site = Some(find_site().await?);
            fresh = true;
        }
        loop {
            let site = self.site.clone().unwrap_or_default();
            let q = format!("{} {}", p.title, p.artist);
            let url = url::Url::parse_with_params("https://api-v2.soundcloud.com/search/tracks", &[("q", q.as_str()), ("limit", "10"), ("client_id", site.client_id.as_str())]).map_err(|e| e.to_string())?;
            match fetch(url.as_str(), 1024 * 1024).await {
                Ok(bytes) => {
                    if fresh {
                        save_site(&site);
                    }
                    let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                    return Ok(Track::all(&v));
                }
                // An old client ID: SoundCloud's pages have a new one.
                Err(e) if !fresh && (e.contains("401") || e.contains("403")) => {
                    self.site = Some(find_site().await?);
                    fresh = true;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// SoundCloud's logo, the pause badge and the cover as Discord pictures
    /// (`mp:` paths), asked for once each, two at a time (Discord's most per
    /// ask). The logo and badge go first: they're asked for once a session.
    /// With those it has, in how long the others can be asked for.
    async fn pictures(&mut self, http: &discord::Http, app: &str, t: &Track) -> (HashMap<String, String>, Option<Duration>) {
        let urls: Vec<String> = self.site.as_ref().and_then(|s| s.logo.clone()).into_iter().chain([pause_badge()]).chain(t.artwork_at("t500x500")).collect();
        let wanted: Vec<String> = urls.iter().filter(|u| !self.assets.contains_key(*u)).cloned().collect();
        // (A failed ask, unlike a refusal, is tried again a minute later.)
        let due = !wanted.is_empty() && self.assets_failed_at.is_none_or(|at| at.elapsed() > Duration::from_secs(60));
        let rest_in = if due { self.assets_asked_at.and_then(|at| PICTURES_EVERY.checked_sub(at.elapsed())) } else { None };
        if due && rest_in.is_none() {
            (self.assets_failed_at, self.assets_asked_at) = (None, Some(Instant::now()));
            for pair in wanted.chunks(2) {
                match http.request(reqwest::Method::POST, &format!("/applications/{app}/external-assets"), Some(json!({ "urls": pair }))).await {
                    Ok(v) => {
                        for item in v.as_array().into_iter().flatten() {
                            if let (Some(url), Some(path)) = (item["url"].as_str(), item["external_asset_path"].as_str()) {
                                self.assets.insert(url.to_string(), format!("mp:{path}"));
                            }
                        }
                        // (One Discord didn't give back stays out, not asked again.)
                        for u in pair {
                            self.assets.entry(u.clone()).or_default();
                        }
                    }
                    Err(e) => {
                        log::info!("soundcloud: Discord didn't take the pictures: {e:#}");
                        self.assets_failed_at = Some(Instant::now());
                        break;
                    }
                }
            }
            if self.assets.len() > 4 * KEPT {
                self.assets.clear();
            }
        }
        let have = urls.iter().filter_map(|u| self.assets.get(u).filter(|p| !p.is_empty()).map(|p| (u.clone(), p.clone()))).collect();
        (have, rest_in)
    }
}

/// Fetches `url` (at most `max` bytes), without cookies.
async fn fetch(url: &str, max: usize) -> Result<Vec<u8>, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(|| discord::trust::client().timeout(Duration::from_secs(20)).user_agent("Mozilla/5.0").build().unwrap_or_default());
    let mut resp = client.get(url).send().await.map_err(|e| e.without_url().to_string())?;
    if !resp.status().is_success() {
        return Err(format!("answered {}", resp.status().as_u16()));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        if out.len() + chunk.len() > max {
            return Err("too long".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// The client ID SoundCloud's own pages use, from its home page's scripts
/// (the last ones hold it), and its logo.
async fn find_site() -> Result<Site, String> {
    let home = String::from_utf8_lossy(&fetch("https://soundcloud.com/", 4 * 1024 * 1024).await?).into_owned();
    let logo = between(&home, "<link href=\"", "\" rel=\"apple-touch-icon\"").filter(|u| u.starts_with("https://a-v2.sndcdn.com/")).map(String::from);
    let scripts: Vec<&str> = home.split("src=\"").skip(1).filter_map(|s| s.split('"').next()).filter(|s| s.starts_with("https://a-v2.sndcdn.com/assets/") && s.ends_with(".js")).collect();
    for script in scripts.iter().rev().take(8) {
        let js = String::from_utf8_lossy(&fetch(script, 16 * 1024 * 1024).await?).into_owned();
        if let Some(id) = client_id(&js) {
            log::info!("soundcloud: found SoundCloud's client ID");
            return Ok(Site { client_id: id, logo });
        }
    }
    Err("no client ID in SoundCloud's pages".into())
}

/// `client_id:"<32 letters and digits>"` in a script.
fn client_id(js: &str) -> Option<String> {
    js.match_indices("client_id:\"").find_map(|(at, m)| {
        let id: String = js[at + m.len()..].chars().take_while(char::is_ascii_alphanumeric).collect();
        (id.len() == 32 && js[at + m.len() + 32..].starts_with('"')).then_some(id)
    })
}

/// The text between `start` and the next `end` in `s`.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = s.find(end)?;
    let before = &s[..i];
    Some(&before[before.rfind(start)? + start.len()..])
}

fn site_file() -> Option<std::path::PathBuf> {
    Some(crate::paths::config_dir()?.join("soundcloud.json"))
}

fn load_site() -> Option<Site> {
    serde_json::from_slice(&std::fs::read(site_file()?).ok()?).ok().filter(|s: &Site| s.client_id.len() == 32)
}

fn save_site(site: &Site) {
    if let (Some(path), Ok(bytes)) = (site_file(), serde_json::to_vec(site)) {
        let _ = std::fs::write(path, bytes);
    }
}

/// Unix ms now.
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Discord's limit on an activity's texts.
fn cut(s: &str) -> String {
    s.chars().take(128).collect()
}

/// The small picture on the cover while a song is paused: the ⏸ emoji
/// (Twemoji's, as RustCord draws emoji).
fn pause_badge() -> String {
    crate::emoji::twemoji_png("\u{23F8}")
}

/// The presence activity: "Listening to SoundCloud", the title (linked to
/// its page), the artist (linked to theirs), the time bar, and with the
/// application the cover, SoundCloud's logo on it and "Listen on
/// SoundCloud". Paused: no time bar, and ⏸ ("Paused") instead of the logo
/// (the logo still, if Discord didn't take the ⏸ picture).
fn activity(p: &Player, track: Option<&Track>, since_ms: u64, now_ms: u64, assets: &HashMap<String, String>, logo: Option<&str>) -> Value {
    let title = track.map_or(p.title.as_str(), |t| t.title.as_str());
    let artist = track.map_or(p.artist.as_str(), |t| t.artist.as_str());
    let length = p.duration_ms.filter(|d| *d > 0).or_else(|| track.and_then(|t| t.duration_ms));
    let timestamps = match (p.playing, p.position_at(now_ms), length) {
        (false, ..) => None,
        (true, Some(at), Some(length)) => {
            let start = now_ms.saturating_sub(at.min(length));
            Some(json!({ "start": start, "end": start + length }))
        }
        (true, ..) => Some(json!({ "start": since_ms })),
    };
    let (Some(app), Some(t)) = (APP_ID, track) else {
        let mut a = json!({ "type": 2, "name": "SoundCloud", "details": cut(title), "state": cut(artist) });
        if let Some(ts) = timestamps {
            a["timestamps"] = ts;
        }
        return a;
    };
    let mut pictures = json!({ "large_text": cut(t.album.as_deref().unwrap_or(title)), "large_url": t.url });
    if let Some(cover) = t.artwork_at("t500x500") {
        pictures["large_image"] = json!(cover);
    }
    let pause = pause_badge();
    let badge = if p.playing { logo.map(|l| (l, "SoundCloud")) } else { assets.contains_key(&pause).then_some((pause.as_str(), "Paused")).or(logo.map(|l| (l, "Paused"))) };
    if let Some((image, text)) = badge {
        pictures["small_image"] = json!(image);
        pictures["small_text"] = json!(text);
    }
    let mut a = json!({
        "type": 2, "details": cut(title), "state": cut(artist), "details_url": t.url,
        "assets": pictures, "buttons": [{ "label": "Listen on SoundCloud", "url": t.url }],
    });
    if let Some(ts) = timestamps {
        a["timestamps"] = ts;
    }
    if !t.artist_url.is_empty() {
        a["state_url"] = json!(t.artist_url);
    }
    crate::rpc::to_gateway(app, "SoundCloud", &a, assets, crate::rpc::JoinPrivacy::default())
}

/// Is `b` the same as `a` (same track and pictures, started within three
/// seconds)? A look's position jitters by a second or so; a seek, a pause
/// or a new track is a change.
pub fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a["details"] == b["details"]
                && a["state"] == b["state"]
                && a["assets"] == b["assets"]
                && a.get("timestamps").is_some() == b.get("timestamps").is_some()
                && a["timestamps"]["end"].is_null() == b["timestamps"]["end"].is_null()
                && {
                    let start = |v: &Value| v["timestamps"]["start"].as_u64().unwrap_or(0);
                    start(a).abs_diff(start(b)) < 3000
                }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chrome(title: &str, artist: &str, album: &str, playing: bool) -> Player {
        Player { id: "Chrome".into(), browser: true, title: title.into(), artist: artist.into(), album: album.into(), playing, ..Default::default() }
    }

    /// Songs skipped over aren't looked at, only the one that stays; and one
    /// that never stays quiet is, after a while.
    #[test]
    fn a_song_is_looked_at_once_it_stays() {
        let t0 = tokio::time::Instant::now();
        let after = |ms: u64| t0 + Duration::from_millis(ms);
        assert_eq!(settled(t0, t0), after(2000));
        assert_eq!(settled(t0, after(600)), after(2600));
        assert_eq!(settled(t0, after(7900)), after(9900));
        assert_eq!(settled(t0, after(9000)), after(10_000));
        assert_eq!(settled(t0, after(60_000)), after(10_000));
    }

    /// A cover isn't asked for right after the last one. It says when it can
    /// be, and until then the status goes without it.
    #[tokio::test]
    async fn covers_are_asked_for_now_and_then() {
        let track = |cover: &str| Track { title: "Night".into(), artwork: Some(format!("https://i1.sndcdn.com/{cover}-large.jpg")), ..Default::default() };
        let mut looker = Looker { assets_asked_at: Some(Instant::now()), ..Default::default() };
        looker.assets.insert(pause_badge(), "mp:pause".into());
        looker.assets.insert("https://i1.sndcdn.com/known-t500x500.jpg".into(), "mp:known".into());
        // (Nothing goes out: `http` has no login, and an ask would fail.)
        let http = discord::Http::new(None);
        let (have, rest_in) = looker.pictures(&http, "1", &track("new")).await;
        assert_eq!(have.len(), 1);
        assert!(rest_in.is_some_and(|d| d > Duration::from_secs(4) && d <= PICTURES_EVERY), "{rest_in:?}");
        assert!(looker.assets_failed_at.is_none());
        // One it has costs nothing.
        let (have, rest_in) = looker.pictures(&http, "1", &track("known")).await;
        assert_eq!((have.len(), rest_in), (2, None));
    }

    #[test]
    fn soundcloud_is_known_by_its_tab_title() {
        let s = chrome("Midnight City", "M83", "", true);
        assert!(soundcloud_title("Midnight City by M83 - Google Chrome", &s));
        assert!(soundcloud_title("Midnight City by M83 and 3 more pages - Personal - Microsoft\u{200b} Edge", &s));
        assert!(soundcloud_title("▶ Midnight City by M83", &s));
        assert!(soundcloud_title("Midnight City von M83 — Mozilla Firefox", &s));
        assert!(soundcloud_title("Midnight City in Night Drive - Google Chrome", &chrome("Midnight City", "M83", "Night Drive", true)));
        assert!(!soundcloud_title("Midnight City - YouTube - Google Chrome", &s));
        assert!(!soundcloud_title("Midnight City by M83X - Google Chrome", &s), "another artist");
        assert!(other_site("Midnight City - YouTube - Google Chrome", &s));
        assert!(!other_site("Midnight City by M83 - Google Chrome", &s));
        assert!(soundcloud_url("https://soundcloud.com/m83/midnight-city"));
        assert!(soundcloud_url("https://m.soundcloud.com/m83"));
        assert!(!soundcloud_url("https://soundcloud.com.example.net/m83"));
        assert!(!soundcloud_url("https://www.youtube.com/watch?v=1"));
    }

    #[test]
    fn a_search_answer_gives_the_tracks_and_finds_the_one_playing() {
        let v = json!({ "collection": [
            { "title": "Midnight City", "permalink_url": "https://soundcloud.com/m83/midnight-city", "duration": 243_000,
              "artwork_url": "https://i1.sndcdn.com/artworks-1-large.jpg",
              "user": { "username": "M83", "permalink_url": "https://soundcloud.com/m83", "avatar_url": "https://i1.sndcdn.com/avatars-1-large.jpg" },
              "publisher_metadata": { "artist": "M83", "album_title": "Hurry Up, We're Dreaming" } },
            { "title": "Midnight City (cover)", "permalink_url": "https://soundcloud.com/x/cover", "user": { "username": "someone" } },
            { "title": "No page", "user": { "username": "x" } },
            { "title": "Elsewhere", "permalink_url": "https://evil.example/x", "user": { "username": "x" } }
        ]});
        let tracks = Track::all(&v);
        assert_eq!(tracks.len(), 2, "tracks without a SoundCloud page are left out");
        let t = &tracks[0];
        assert_eq!((t.duration_ms, t.album.as_deref()), (Some(243_000), Some("Hurry Up, We're Dreaming")));
        assert_eq!(t.artwork_at("t500x500").as_deref(), Some("https://i1.sndcdn.com/artworks-1-t500x500.jpg"));
        assert!(t.is(&chrome("midnight city ", "m83", "", true)));
        assert!(!tracks[1].is(&chrome("Midnight City", "M83", "", true)));
        // No cover: the uploader's picture.
        let v = json!({ "collection": [{ "title": "A", "permalink_url": "https://soundcloud.com/u/a", "user": { "username": "u", "avatar_url": "https://i1.sndcdn.com/avatars-9-large.jpg" } }] });
        assert_eq!(Track::all(&v)[0].artwork.as_deref(), Some("https://i1.sndcdn.com/avatars-9-large.jpg"));
    }

    #[test]
    fn the_client_id_and_logo_are_found_in_soundcloud_pages() {
        let js = r#"a={x:1},b={client_id:"short"},c={client_id:"wWpjnJprPZHR7iMxKjkXiVEcOEGPrC6t",env:"production"}"#;
        assert_eq!(client_id(js).as_deref(), Some("wWpjnJprPZHR7iMxKjkXiVEcOEGPrC6t"));
        assert_eq!(client_id(r#"client_id:"wWpjnJprPZHR7iMxKjkXiVEcOEGPrC6tTOOLONG""#), None);
        let html = r#"<link rel="icon" href="https://a-v2.sndcdn.com/f.ico"><link href="https://a-v2.sndcdn.com/assets/images/sc-icons/ios-a62dfc8fe7.png" rel="apple-touch-icon">"#;
        assert_eq!(between(html, "<link href=\"", "\" rel=\"apple-touch-icon\""), Some("https://a-v2.sndcdn.com/assets/images/sc-icons/ios-a62dfc8fe7.png"));
    }

    #[test]
    fn the_same_picture_at_another_size_has_the_same_fingerprint() {
        let picture = image::RgbImage::from_fn(120, 120, |x, y| image::Rgb([(x * 2) as u8, (y * 2) as u8, ((x + y) % 256) as u8]));
        let other = image::RgbImage::from_fn(120, 120, |x, y| image::Rgb([(255 - x * 2) as u8, (y * 2) as u8, 40]));
        let encode = |img: &image::RgbImage, size: u32| {
            let img = image::imageops::resize(img, size, size, image::imageops::FilterType::Triangle);
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(img).write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let (a, b, c) = (fingerprint(&encode(&picture, 100)).unwrap(), fingerprint(&encode(&picture, 500)).unwrap(), fingerprint(&encode(&other, 100)).unwrap());
        assert!(alike(a, b));
        assert!(!alike(a, c));
        assert_eq!(fingerprint(b"not a picture"), None);
    }

    #[test]
    fn a_track_with_its_length_gets_a_time_bar() {
        let mut p = chrome("Midnight City", "M83", "", true);
        let none = HashMap::new();
        assert_eq!(activity(&p, None, 500, 10_000, &none, None)["timestamps"], json!({ "start": 500 }));
        (p.position_ms, p.duration_ms, p.at_ms) = (Some(4000), Some(240_000), 10_000);
        let a = activity(&p, None, 500, 10_000, &none, None);
        assert_eq!(a["timestamps"], json!({ "start": 6000, "end": 246_000 }));
        assert_eq!((a["type"].as_u64(), a["name"].as_str(), a["details"].as_str()), (Some(2), Some("SoundCloud"), Some("Midnight City")));
        // A second on, as the player last said: the same.
        assert!(same(Some(&a), Some(&activity(&p, None, 500, 11_000, &none, None))));
        p.title = "Outro".into();
        assert!(!same(Some(&a), Some(&activity(&p, None, 500, 11_000, &none, None))));
        // Paused: still there, without a time bar.
        p.playing = false;
        let paused = activity(&p, None, 500, 11_000, &none, None);
        assert_eq!((paused["details"].as_str(), paused.get("timestamps")), (Some("Outro"), None));
        assert!(!same(Some(&a), Some(&paused)));
    }

    #[test]
    fn a_paused_song_shows_the_pause_badge_instead_of_the_logo() {
        let mut p = chrome("Midnight City", "M83", "", true);
        let t = Track { title: "Midnight City".into(), artist: "M83".into(), url: "https://soundcloud.com/m83/midnight-city".into(), ..Default::default() };
        let logo = "https://a-v2.sndcdn.com/logo.png";
        let mut assets = HashMap::from([(logo.to_string(), "mp:external/logo".to_string())]);
        let badge = |p: &Player, assets: &HashMap<String, String>| {
            let a = activity(p, Some(&t), 0, 1000, assets, Some(logo));
            (a["assets"]["small_image"].as_str().map(String::from), a["assets"]["small_text"].as_str().map(String::from))
        };
        assert_eq!(badge(&p, &assets), (Some("mp:external/logo".into()), Some("SoundCloud".into())));
        // Paused, and Discord didn't take the ⏸ picture: the logo, saying so.
        p.playing = false;
        assert_eq!(badge(&p, &assets), (Some("mp:external/logo".into()), Some("Paused".into())));
        assets.insert(pause_badge(), "mp:external/pause".into());
        assert_eq!(badge(&p, &assets), (Some("mp:external/pause".into()), Some("Paused".into())));
    }
}
