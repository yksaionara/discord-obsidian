//! Spotify through its Web API, with the access token Discord keeps for your
//! Spotify connection (what Discord's own Listen Along uses): what's playing
//! (for your status), Listen Along, your playlists, and the controller in
//! Settings → Experimental, which drives the Spotify app on your PC (or any
//! of your devices) the way Spotify Connect does. Nothing plays in RustCord.
//!
//! The token is asked of Discord once and kept for 45 minutes (it lasts an
//! hour), so controlling Spotify adds almost nothing to Discord's traffic.
//! Whether Spotify is connected at all is known from READY, as on Discord's
//! website: without it nothing is asked.

use crate::http::{ApiError, Http};
use crate::reqlog;
use anyhow::{anyhow, Result};
use reqwest::Method;
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const API: &str = "https://api.spotify.com/v1";
/// A cached token is used this long (Spotify's last an hour).
const TOKEN_FOR: Duration = Duration::from_secs(45 * 60);
/// Spotify refusing one this soon after Discord gave it out is [`Trouble`].
const JUST_GIVEN: Duration = Duration::from_secs(60);
/// How long Discord isn't asked for another when that wouldn't help.
const PAUSE: Duration = Duration::from_secs(10 * 60);

/// What went wrong with the last token.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Trouble {
    /// Spotify refused it as soon as it came. Discord hands out the one it
    /// has, so it may just have been about to run out: the next one tells.
    Refused,
    /// The next one was refused too, or Discord had none to give: nothing is
    /// asked for a while from then on.
    Paused(Instant),
}

/// What is kept of your Spotify connection, in memory only.
#[derive(Default)]
pub(crate) struct TokenCache {
    /// Your Spotify account ID and Discord's token for it, and when it came.
    token: Mutex<Option<(String, String, Instant)>>,
    /// Whether the last one was any good.
    trouble: Mutex<Option<Trouble>>,
    /// Your linked accounts as Discord listed them last (`None`: not known,
    /// or changed since), and how often it has told of them.
    linked: Mutex<(Option<Value>, u64)>,
    /// One look at a time: your status and the controller both want the token
    /// at a start, and one request is enough for the two.
    turn: tokio::sync::Mutex<()>,
}

/// Something to tell your Spotify to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Next,
    Previous,
    /// Jump to this point of the track.
    Seek(u64),
    Shuffle(bool),
    /// "off", "context" (the playlist / album) or "track".
    Repeat(String),
    Volume(u8),
    /// Play a playlist (or album) by its `spotify:` URI.
    PlayContext(String),
    /// Move playback to this device (and keep it paused).
    Transfer(String),
}

/// What your Spotify is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Player {
    pub playing: bool,
    pub track: String,
    pub artists: String,
    /// The album cover (the ~64 px one).
    pub art: Option<String>,
    pub progress_ms: u64,
    pub duration_ms: u64,
    pub shuffle: bool,
    pub repeat: String,
    pub volume: Option<u8>,
    /// The device playing ("DESKTOP-ABC", "iPhone").
    pub device: Option<String>,
    /// The track's page on open.spotify.com.
    pub link: Option<String>,
}

/// One of your devices Spotify knows about.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// "Computer", "Smartphone", "Speaker"…
    pub kind: String,
    pub active: bool,
}

/// A playlist: name, `spotify:` URI, cover.
#[derive(Clone, Debug, PartialEq)]
pub struct Playlist {
    pub name: String,
    pub uri: String,
    pub image: Option<String>,
    pub link: String,
}

/// The Spotify connection among your linked accounts.
fn spotify_of(linked: &Value) -> Option<&Value> {
    linked.as_array()?.iter().find(|c| c["type"] == "spotify")
}

fn player_from(v: &Value) -> Option<Player> {
    let item = &v["item"];
    if item.is_null() {
        return None;
    }
    let artists = item["artists"].as_array().map(|a| a.iter().filter_map(|x| x["name"].as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    // (Episodes have their show instead of artists.)
    let artists = if artists.is_empty() { item["show"]["name"].as_str().unwrap_or_default().to_string() } else { artists };
    let images = item["album"]["images"].as_array().or_else(|| item["images"].as_array());
    let art = images.and_then(|imgs| imgs.iter().filter_map(|i| i["url"].as_str().map(|u| (i["width"].as_u64().unwrap_or(0), u))).min_by_key(|(w, _)| w.abs_diff(64)).map(|(_, u)| u.to_string()));
    Some(Player {
        playing: v["is_playing"].as_bool().unwrap_or(false),
        track: item["name"].as_str().unwrap_or_default().to_string(),
        artists,
        art,
        progress_ms: v["progress_ms"].as_u64().unwrap_or(0),
        duration_ms: item["duration_ms"].as_u64().unwrap_or(0),
        shuffle: v["shuffle_state"].as_bool().unwrap_or(false),
        repeat: v["repeat_state"].as_str().unwrap_or("off").to_string(),
        // Devices that don't take volume changes (phones, some speakers) say so.
        volume: v["device"]["volume_percent"].as_u64().filter(|_| v["device"]["supports_volume"].as_bool() != Some(false)).map(|p| p.min(100) as u8),
        device: v["device"]["name"].as_str().map(String::from),
        link: item["external_urls"]["spotify"].as_str().map(String::from),
    })
}

impl Command {
    /// Spotify's endpoint for it: method, path (under /v1/me/player), body.
    fn request(&self) -> (Method, String, Option<Value>) {
        match self {
            Command::Play => (Method::PUT, "/play".into(), None),
            Command::Pause => (Method::PUT, "/pause".into(), None),
            Command::Next => (Method::POST, "/next".into(), None),
            Command::Previous => (Method::POST, "/previous".into(), None),
            Command::Seek(ms) => (Method::PUT, format!("/seek?position_ms={ms}"), None),
            Command::Shuffle(on) => (Method::PUT, format!("/shuffle?state={on}"), None),
            Command::Repeat(mode) => {
                let mode = if matches!(mode.as_str(), "track" | "context") { mode.as_str() } else { "off" };
                (Method::PUT, format!("/repeat?state={mode}"), None)
            }
            Command::Volume(v) => (Method::PUT, format!("/volume?volume_percent={}", v.min(&100)), None),
            Command::PlayContext(uri) => (Method::PUT, "/play".into(), Some(json!({ "context_uri": uri }))),
            Command::Transfer(id) => (Method::PUT, String::new(), Some(json!({ "device_ids": [id], "play": false }))),
        }
    }
}

/// Why Spotify refused to be controlled (a 403), from its answer. Free
/// accounts get one, but so does a Premium account whose active device takes
/// no orders from other apps.
fn refused(answer: Option<&Value>) -> String {
    let error = answer.map(|v| &v["error"]);
    let text = |key: &str| error.and_then(|e| e[key].as_str()).unwrap_or_default();
    let (reason, message) = (text("reason"), text("message"));
    log::info!("spotify: refused to be controlled (reason {reason:?}, message {message:?})");
    if reason == "PREMIUM_REQUIRED" || message.to_ascii_lowercase().contains("premium") {
        return "Spotify only lets Premium accounts be controlled from other apps.".into();
    }
    let why = if message.is_empty() { String::new() } else { format!(" ({message})") };
    format!("Spotify doesn't let other apps control the device you're listening on{why}. Try with the Spotify app.")
}

impl Http {
    /// Your linked accounts, as READY lists them (where Discord web has them
    /// from). `None`: they changed (USER_CONNECTIONS_UPDATE), so they are
    /// asked for when next needed, and the token may be another account's.
    pub fn know_connections(&self, list: Option<Value>) {
        let list = list.filter(Value::is_array);
        // (Or of one that was unlinked while RustCord was offline.)
        let linked = |id: &str| list.as_ref().and_then(spotify_of).is_some_and(|c| c["id"] == id);
        if list.is_none() || self.spotify.token.lock().is_ok_and(|t| t.as_ref().is_some_and(|(id, ..)| !linked(id))) {
            self.forget_spotify_token();
        }
        if let Ok(mut linked) = self.spotify.linked.lock() {
            *linked = (list, linked.1 + 1);
        }
    }

    /// Your Spotify connection, if you have one. (Callers hold `turn`.)
    async fn spotify_connection(&self) -> Result<Option<Value>> {
        let (known, told) = self.spotify.linked.lock().map(|l| l.clone()).unwrap_or_default();
        let list = match known {
            Some(list) => list,
            None => {
                let list = self.request(Method::GET, "/users/@me/connections", None).await?;
                // (Unless they changed again meanwhile.)
                if self.spotify.linked.lock().is_ok_and(|l| l.1 == told) {
                    self.know_connections(Some(list.clone()));
                }
                list
            }
        };
        Ok(spotify_of(&list).cloned())
    }

    /// Your Spotify account ID and Discord's token for it (cached).
    async fn spotify_token(&self) -> Result<(String, String)> {
        let _turn = self.spotify.turn.lock().await;
        if let Some((id, token, at)) = self.spotify.token.lock().ok().and_then(|c| c.clone()) {
            if at.elapsed() < TOKEN_FOR {
                return Ok((id, token));
            }
            // (It did its time: what was wrong with one before it is over.)
            self.forget_spotify_token();
        }
        if self.spotify.trouble.lock().is_ok_and(|t| matches!(*t, Some(Trouble::Paused(since)) if since.elapsed() < PAUSE)) {
            return Err(anyhow!("Spotify didn't accept the token. Reconnect Spotify in Settings → Connections."));
        }
        let spotify = self
            .spotify_connection()
            .await?
            .ok_or_else(|| anyhow!("Connect Spotify to your account first (Settings → Connections)."))?;
        let id = spotify["id"].as_str().unwrap_or_default().to_string();
        let answer = self.request(Method::GET, &format!("/users/@me/connections/spotify/{id}/access-token"), None).await;
        // (Not a word from Discord, or trouble of its own: the next look asks again.)
        let refused = answer.as_ref().map_or_else(|e| e.downcast_ref::<ApiError>().is_some_and(|e| e.status < 500), |_| true);
        let given = answer.ok().and_then(|v| v["access_token"].as_str().map(String::from));
        // (Either is kept only while its connection is still linked.)
        let linked = self.spotify.linked.lock();
        let keep = linked.as_ref().is_ok_and(|l| l.0.as_ref().and_then(spotify_of).is_some_and(|c| c["id"] == id));
        let Some(token) = given.or_else(|| spotify["access_token"].as_str().map(String::from)) else {
            if let (true, Ok(mut trouble)) = (refused && keep, self.spotify.trouble.lock()) {
                *trouble = Some(Trouble::Paused(Instant::now()));
            }
            return Err(anyhow!("Discord didn't give a Spotify token. Reconnect Spotify in Settings → Connections."));
        };
        if let (true, Ok(mut c)) = (keep, self.spotify.token.lock()) {
            *c = Some((id.clone(), token.clone(), Instant::now()));
        }
        Ok((id, token))
    }

    fn forget_spotify_token(&self) {
        if let Ok(mut c) = self.spotify.token.lock() {
            *c = None;
        }
        if let Ok(mut trouble) = self.spotify.trouble.lock() {
            *trouble = None;
        }
    }

    /// Spotify answered `token` with 401: the next look asks Discord for
    /// another, unless that didn't help the last time. (It always did: a
    /// connection Spotify no longer took cost Discord a request each five
    /// seconds.)
    fn spotify_refused(&self, token: &str) {
        // (If another has come meanwhile, that one is used.)
        let refused = self.spotify.token.lock().ok().and_then(|mut c| c.take_if(|(_, t, _)| t == token));
        if let (Some((_, _, given)), Ok(mut trouble)) = (refused, self.spotify.trouble.lock()) {
            *trouble = match *trouble {
                _ if given.elapsed() >= JUST_GIVEN => None,
                None => Some(Trouble::Refused),
                Some(_) => Some(Trouble::Paused(Instant::now())),
            };
        }
    }

    /// One Spotify Web API call: (status, JSON body if any). A 401 (the
    /// token ran out) is tried once more with a fresh token.
    async fn spotify_call(&self, method: Method, url: &str, body: Option<&Value>) -> Result<(u16, Option<Value>)> {
        for _ in 0..2 {
            let (_, token) = self.spotify_token().await?;
            let mut req = self.plain_client().request(method.clone(), url).bearer_auth(&token);
            req = match body {
                Some(b) => req.json(b),
                None if method != Method::GET => req.header("Content-Length", "0"),
                None => req,
            };
            let sent = Instant::now();
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    reqlog::record_media(method.as_str(), url, sent, None, 0, Some("couldn't reach Spotify".into()));
                    return Err(anyhow!("couldn't reach Spotify ({})", e.without_url()));
                }
            };
            let status = resp.status().as_u16();
            if status == 401 {
                reqlog::record_media(method.as_str(), url, sent, Some(401), 0, Some("the token wasn't accepted".into()));
                self.spotify_refused(&token);
                continue;
            }
            let text = resp.text().await.unwrap_or_default();
            reqlog::record_media(method.as_str(), url, sent, Some(status), text.len() as u64, None);
            return Ok((status, serde_json::from_str(&text).ok()));
        }
        Err(anyhow!("Spotify didn't accept the token. Reconnect Spotify in Settings → Connections."))
    }

    /// Listen Along, the way Discord does it: play `track` from `position_ms`
    /// on your active Spotify device.
    pub async fn spotify_play(&self, track: &str, position_ms: u64) -> Result<()> {
        let body = json!({ "uris": [format!("spotify:track:{track}")], "position_ms": position_ms });
        let (status, answer) = self.spotify_call(Method::PUT, &format!("{API}/me/player/play"), Some(&body)).await?;
        match status {
            200..=299 => Ok(()),
            404 => Err(anyhow!("Open Spotify on one of your devices first, then try again.")),
            403 => Err(anyhow!(refused(answer.as_ref()))),
            s => Err(anyhow!("Spotify returned {s}")),
        }
    }

    /// The token for showing what you listen to: `None` when Spotify isn't connected or
    /// its connection has "Display Spotify as your status" switched off.
    pub async fn spotify_status_token(&self) -> Result<Option<String>> {
        let found = {
            let _turn = self.spotify.turn.lock().await;
            self.spotify_connection().await?
        };
        let Some(spotify) = found else { return Ok(None) };
        if spotify["show_activity"].as_bool() == Some(false) || spotify["revoked"].as_bool() == Some(true) {
            return Ok(None);
        }
        self.spotify_token().await.map(|(_, token)| Some(token))
    }

    /// What your Spotify is playing right now (Spotify's Web API "currently playing"
    /// object), `None` when nothing is. `Err` carries the HTTP status as text ("401": the
    /// token has expired).
    pub async fn spotify_playing(&self, token: &str) -> Result<Option<Value>> {
        let url = format!("{API}/me/player/currently-playing");
        let sent = Instant::now();
        let resp = self.plain_client().get(&url).bearer_auth(token).send().await.map_err(|e| anyhow!("couldn't reach Spotify ({})", e.without_url()))?;
        let status = resp.status().as_u16();
        reqlog::record_media("GET", &url, sent, Some(status), 0, None);
        match status {
            200 => Ok(resp.json::<Value>().await.ok()),
            202 | 204 => Ok(None),
            401 => {
                self.spotify_refused(token);
                Err(anyhow!("401"))
            }
            s => Err(anyhow!("{s}")),
        }
    }

    /// The playlists on your Spotify profile, as (name, link): what
    /// `/spotify playlist` offers. Public ones only (the ones your profile
    /// shows), so nothing private gets pasted into a chat.
    pub async fn spotify_playlists(&self) -> Result<Vec<(String, String)>> {
        let (id, _) = self.spotify_token().await?;
        let (status, v) = self.spotify_call(Method::GET, &format!("{API}/users/{id}/playlists?limit=50"), None).await?;
        if !(200..300).contains(&status) {
            return Err(anyhow!("Spotify returned {status}"));
        }
        Ok(playlists_from(&v.unwrap_or_default()).into_iter().filter(|p| p.1).map(|(p, _)| (p.name, p.link)).collect())
    }

    // ---- the controller ----

    /// What your Spotify is doing now (`None`: nothing is playing anywhere),
    /// and your devices when nothing is (to offer "play on this PC").
    pub async fn spotify_player(&self) -> Result<(Option<Player>, Vec<Device>)> {
        let (status, v) = self.spotify_call(Method::GET, &format!("{API}/me/player?additional_types=episode"), None).await?;
        let player = match status {
            200 => v.as_ref().and_then(player_from),
            204 => None,
            // Without permission to read the player: what's playing, at least.
            403 => {
                let (status, v) = self.spotify_call(Method::GET, &format!("{API}/me/player/currently-playing"), None).await?;
                if status == 200 { v.as_ref().and_then(player_from) } else { None }
            }
            429 => return Err(anyhow!("Spotify asked Discord Obsidian to slow down; trying again shortly.")),
            s => return Err(anyhow!("Spotify returned {s}")),
        };
        let devices = if player.is_none() { self.spotify_devices().await.unwrap_or_default() } else { Vec::new() };
        Ok((player, devices))
    }

    pub async fn spotify_devices(&self) -> Result<Vec<Device>> {
        let (_, v) = self.spotify_call(Method::GET, &format!("{API}/me/player/devices"), None).await?;
        Ok(v.and_then(|v| v["devices"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|d| {
                Some(Device {
                    id: d["id"].as_str()?.to_string(),
                    name: d["name"].as_str().unwrap_or_default().to_string(),
                    kind: d["type"].as_str().unwrap_or_default().to_string(),
                    active: d["is_active"].as_bool().unwrap_or(false),
                })
            })
            .collect())
    }

    /// Do `cmd` on your Spotify.
    pub async fn spotify_command(&self, cmd: &Command) -> Result<()> {
        let (method, path, body) = cmd.request();
        let (status, answer) = self.spotify_call(method, &format!("{API}/me/player{path}"), body.as_ref()).await?;
        match status {
            200..=299 => Ok(()),
            404 => Err(anyhow!("Spotify isn't open on any of your devices. Open the Spotify app on your PC, then try again.")),
            403 => Err(anyhow!(refused(answer.as_ref()))),
            429 => Err(anyhow!("Spotify asked Discord Obsidian to slow down. Try again in a moment.")),
            s => Err(anyhow!("Spotify returned {s}")),
        }
    }

    /// Your playlists, private ones included when Discord's token may read
    /// them (else the public ones on your profile).
    pub async fn spotify_my_playlists(&self) -> Result<Vec<Playlist>> {
        let (status, v) = self.spotify_call(Method::GET, &format!("{API}/me/playlists?limit=50"), None).await?;
        let v = if (200..300).contains(&status) {
            v.unwrap_or_default()
        } else {
            let (id, _) = self.spotify_token().await?;
            let (status, v) = self.spotify_call(Method::GET, &format!("{API}/users/{id}/playlists?limit=50"), None).await?;
            if !(200..300).contains(&status) {
                return Err(anyhow!("Spotify returned {status}"));
            }
            v.unwrap_or_default()
        };
        Ok(playlists_from(&v).into_iter().map(|(p, _)| p).collect())
    }
}

/// Playlists in a Spotify list answer, each with whether it is public.
fn playlists_from(v: &Value) -> Vec<(Playlist, bool)> {
    v["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let name = p["name"].as_str().filter(|n| !n.trim().is_empty())?.to_string();
            let id = p["id"].as_str()?;
            let uri = p["uri"].as_str().map(String::from).unwrap_or_else(|| format!("spotify:playlist:{id}"));
            let link = p["external_urls"]["spotify"].as_str().map(String::from).unwrap_or_else(|| format!("https://open.spotify.com/playlist/{id}"));
            let image = p["images"].as_array().and_then(|i| i.last()).and_then(|i| i["url"].as_str()).map(String::from);
            Some((Playlist { name, uri, image, link }, p["public"].as_bool() != Some(false)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection Spotify refuses doesn't have Discord asked for a new token
    /// at every look, until your linked accounts change.
    #[tokio::test]
    async fn a_refused_connection_is_left_alone() {
        let http = Http::new(None);
        let given = |at: Instant| *http.spotify.token.lock().unwrap() = Some(("me".into(), "TOKEN".into(), at));
        let kept = || http.spotify.token.lock().unwrap().is_some();
        let trouble = || *http.spotify.trouble.lock().unwrap();
        given(Instant::now());
        http.spotify_refused("AN OLDER ONE");
        assert_eq!(http.spotify_token().await.unwrap(), ("me".to_string(), "TOKEN".to_string()));
        // One may have been about to run out.
        http.spotify_refused("TOKEN");
        assert_eq!((kept(), trouble()), (false, Some(Trouble::Refused)));
        given(Instant::now());
        http.spotify_refused("TOKEN");
        assert!(matches!(trouble(), Some(Trouble::Paused(_))));
        assert!(http.spotify_token().await.unwrap_err().to_string().starts_with("Spotify didn't accept the token."));
        // One that was in use for a while had run out, as they do.
        if let Some(before) = Instant::now().checked_sub(JUST_GIVEN) {
            given(before);
            http.spotify_refused("TOKEN");
            assert_eq!((kept(), trouble()), (false, None));
        }
        // So had one that did its time before it was refused.
        if let Some(before) = Instant::now().checked_sub(TOKEN_FOR) {
            given(before);
            http.spotify.trouble.lock().unwrap().replace(Trouble::Refused);
            http.know_connections(Some(json!([{ "type": "spotify", "id": "me" }])));
            http.login_over();
            assert!(http.spotify_token().await.is_err());
            assert!(!kept() && trouble() != Some(Trouble::Refused));
            http.know_connections(None);
        }
        // It goes with its connection, and what was wrong with it does too.
        given(Instant::now());
        http.know_connections(Some(json!([{ "type": "spotify", "id": "me" }])));
        assert!(kept());
        http.know_connections(Some(json!([{ "type": "steam", "id": "me" }])));
        assert!(!kept());
        http.spotify.trouble.lock().unwrap().replace(Trouble::Refused);
        http.know_connections(None);
        assert_eq!(trouble(), None);
    }

    /// Where Discord has no token to give, it isn't asked for one at every look.
    #[tokio::test]
    async fn a_token_discord_does_not_have_is_not_asked_for_again() {
        let http = Http::new(Some("TOKEN".into()));
        http.know_connections(Some(json!([{ "type": "spotify", "id": "me" }])));
        // (What Discord answers any request with once the login is over, and
        // RustCord by itself from then on.)
        http.login_over();
        assert!(http.spotify_token().await.unwrap_err().to_string().starts_with("Discord didn't give a Spotify token."));
        assert!(matches!(*http.spotify.trouble.lock().unwrap(), Some(Trouble::Paused(_))));
        assert!(http.spotify_token().await.unwrap_err().to_string().starts_with("Spotify didn't accept the token."));
    }

    /// READY says whether Spotify is connected: nothing is asked for it.
    #[tokio::test]
    async fn linked_accounts_come_from_ready() {
        let http = Http::new(None);
        http.know_connections(Some(json!([{ "type": "twitch", "id": "1" }])));
        assert!(http.spotify_connection().await.unwrap().is_none());
        assert_eq!(http.spotify_status_token().await.unwrap(), None);
        // "Display Spotify as your status" is off, or the link has ended: no token is wanted.
        for off in [json!({ "type": "spotify", "id": "me", "show_activity": false }), json!({ "type": "spotify", "id": "me", "show_activity": true, "revoked": true })] {
            http.know_connections(Some(json!([{ "type": "twitch", "id": "1" }, off])));
            assert_eq!(http.spotify_connection().await.unwrap().unwrap()["id"], "me");
            assert_eq!(http.spotify_status_token().await.unwrap(), None);
        }
        // A token that is kept serves both; it goes when the accounts change.
        *http.spotify.token.lock().unwrap() = Some(("me".into(), "secret".into(), Instant::now()));
        http.know_connections(Some(json!([{ "type": "spotify", "id": "me", "show_activity": true }])));
        assert_eq!(http.spotify_status_token().await.unwrap().as_deref(), Some("secret"));
        http.know_connections(None);
        assert!(http.spotify.token.lock().unwrap().is_none() && http.spotify.linked.lock().unwrap().0.is_none());
    }

    #[test]
    fn a_refusal_blames_premium_only_when_spotify_does() {
        let answer = |reason: &str, message: &str| json!({ "error": { "status": 403, "message": message, "reason": reason } });
        let free = refused(Some(&answer("PREMIUM_REQUIRED", "Player command failed: Premium required")));
        assert!(free.contains("Premium"), "{free}");
        let device = refused(Some(&answer("UNKNOWN", "Player command failed: Restriction violated")));
        assert!(!device.contains("Premium") && device.contains("Restriction violated"), "{device}");
        // (Its answer isn't always JSON.)
        assert!(!refused(None).contains("Premium"));
    }

    #[test]
    fn reads_spotifys_player_answer() {
        let v = json!({
            "is_playing": true, "progress_ms": 61000, "shuffle_state": true, "repeat_state": "context",
            "device": { "name": "DESKTOP", "volume_percent": 55 },
            "item": { "name": "Song", "duration_ms": 200000, "artists": [{ "name": "A" }, { "name": "B" }],
                      "album": { "images": [{ "url": "big", "width": 640 }, { "url": "small", "width": 64 }] },
                      "external_urls": { "spotify": "https://open.spotify.com/track/x" } }
        });
        let p = player_from(&v).unwrap();
        assert_eq!((p.track.as_str(), p.artists.as_str(), p.art.as_deref()), ("Song", "A, B", Some("small")));
        assert!(p.playing && p.shuffle && p.repeat == "context" && p.volume == Some(55));
        assert!(player_from(&json!({ "is_playing": false, "item": null })).is_none());
    }

    #[test]
    fn commands_map_to_spotifys_endpoints() {
        assert_eq!(Command::Seek(1500).request().1, "/seek?position_ms=1500");
        assert_eq!(Command::Repeat("nonsense".into()).request().1, "/repeat?state=off");
        assert_eq!(Command::Volume(250).request().1, "/volume?volume_percent=100");
        assert_eq!(Command::Transfer("d".into()).request().1, "");
    }
}
