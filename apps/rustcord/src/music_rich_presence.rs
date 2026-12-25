//! The Rencord MusicRichPresence plugin's poller: Last.fm, ListenBrainz and
//! self-hosted ListenBrainz-compatible servers say what plays now, and the
//! track becomes a presence activity through `presence::set_music_rich_presence`.
//!
//! The plugin's settings decide when to poll: nothing is asked while the
//! plugin is off, has no username, a custom instance is incomplete, sharing
//! is off, or the client is offline. A failed lookup clears the activity (as
//! Vencord does) and backs off before asking again; a 429 honors Retry-After.

use crate::presence::Shared as Presence;
use discord::Http;
use rencord::plugins::music_rich_presence::{Backend, Config, MissingArt, NameFormat};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

/// Vencord's MusicRichPresence Discord application (its uploaded pictures
/// and the name Discord shows for the activity).
const APP_ID: &str = "1108588077900898414";
const LASTFM_PLACEHOLDER_IMAGE_HASH: &str = "2a96cbd8b46e442fc41c2b86b821562f";
const POLL_EVERY: Duration = Duration::from_secs(16);
const ERROR_BACKOFF_START: Duration = Duration::from_secs(30);
const ERROR_BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);
/// (A server may ask for more than an error's wait.)
const RATE_LIMIT_MAX: Duration = Duration::from_secs(24 * 60 * 60);
const RATE_LIMIT_FALLBACK: Duration = Duration::from_secs(60);
const CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const ASSET_RETRY: Duration = Duration::from_secs(60);
const MUSICBRAINZ_UA: &str = concat!("DiscordObsidian/", env!("CARGO_PKG_VERSION"), " (https://github.com/yksaionara/discord-obsidian)");

/// A settings change or logout from the client. `config` None clears the
/// activity and stops polling.
pub struct Msg {
    pub config: Option<Config>,
    pub http: Http,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TrackData {
    name: String,
    album: String,
    artist: String,
    track_url: Option<String>,
    artist_url: Option<String>,
    album_url: Option<String>,
    image_url: Option<String>,
    service_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AdditionalInfo {
    recording_mbid: Option<String>,
    release_group_mbid: Option<String>,
    release_mbid: Option<String>,
    artist_mbids: Vec<String>,
    origin_url: Option<String>,
    isrc: Option<String>,
    release_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ListenBrainzPlaying {
    name: String,
    artist: String,
    album: String,
    release_name: Option<String>,
    service_name: Option<String>,
    additional: AdditionalInfo,
}

/// What MusicBrainz / Cover Art Archive added to a ListenBrainz listen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Urls {
    image_url: Option<String>,
    track_url: Option<String>,
    artist_url: Option<String>,
    album_url: Option<String>,
    album: Option<String>,
}

struct Ttl<V> {
    entries: HashMap<String, (Instant, V)>,
}

impl<V> Default for Ttl<V> {
    fn default() -> Self {
        Self { entries: HashMap::new() }
    }
}

impl<V: Clone> Ttl<V> {
    fn get(&self, key: &str) -> Option<V> {
        let (at, value) = self.entries.get(key)?;
        (at.elapsed() < CACHE_TTL).then(|| value.clone())
    }

    fn set(&mut self, key: String, value: V) {
        self.entries.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        self.entries.insert(key, (Instant::now(), value));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Default)]
struct State {
    lastfm_unusable_key: Option<String>,
    cover_cache: Ttl<Option<String>>,
    metadata_cache: Ttl<Option<Urls>>,
    uploaded_assets: HashMap<String, String>,
    uploaded_assets_loaded: bool,
    uploaded_assets_failed_at: Option<Instant>,
    external_assets: HashMap<String, String>,
    external_failed_at: Option<Instant>,
}

enum FetchError {
    RateLimited(Option<Duration>),
    Failed(String),
}

enum PollOutcome {
    Track(Option<Value>),
    RateLimited(Option<Duration>),
    Failed(String),
}

/// Runs for as long as RustCord does: polls the configured scrobbler while
/// the plugin is on and configured, and keeps the presence activity current.
pub async fn run(mut rx: UnboundedReceiver<Msg>, presence: Presence) {
    let mut state = State::default();
    let mut config: Option<Config> = None;
    let mut http: Option<Http> = None;
    let mut again: Option<tokio::time::Instant> = None;
    let mut errors = 0u32;
    let mut early: Option<Option<Msg>> = None;

    enum Wake {
        Timer,
        Msg(Option<Msg>),
    }

    loop {
        let wake = match early.take() {
            Some(msg) => Wake::Msg(msg),
            None if again.is_some_and(|at| at <= tokio::time::Instant::now()) => Wake::Timer,
            None => match again {
                Some(at) => tokio::select! {
                    msg = rx.recv() => Wake::Msg(msg),
                    () = tokio::time::sleep_until(at) => Wake::Timer,
                },
                None => Wake::Msg(rx.recv().await),
            },
        };

        if let Wake::Msg(msg) = wake {
            let Some(msg) = msg else { break };
            let old = config.take();
            let url_key = |c: &Config| (c.backend, c.listenbrainz_base().to_string(), c.listenbrainz_api().to_string());
            let urls_changed = old.as_ref().map(url_key) != msg.config.as_ref().map(url_key);
            let key_changed = old.as_ref().and_then(|c| c.api_key.as_deref()) != msg.config.as_ref().and_then(|c| c.api_key.as_deref());
            config = msg.config;
            http = config.is_some().then_some(msg.http);
            errors = 0;
            if key_changed {
                state.lastfm_unusable_key = None;
            }
            if urls_changed {
                state.cover_cache.clear();
                state.metadata_cache.clear();
            }
            if let Ok(mut p) = presence.lock() {
                p.set_music_rich_presence(None);
            }
            again = config.as_ref().map(|_| tokio::time::Instant::now());
            continue;
        }

        let (Some(cfg), Some(h)) = (config.as_ref(), http.as_ref()) else {
            again = None;
            continue;
        };

        // Vencord checks these before asking the scrobbler, so no request
        // goes out while Spotify (or any other activity) should hide it.
        let hidden = presence.lock().map(|p| p.music_hidden(cfg.hide_with_spotify, cfg.hide_with_activity)).unwrap_or(true);
        if hidden {
            publish(&presence, cfg, None);
            again = Some(tokio::time::Instant::now() + POLL_EVERY);
            continue;
        }

        let poll = poll_once(&mut state, cfg, h);
        tokio::pin!(poll);
        let outcome = tokio::select! {
            r = &mut poll => Some(r),
            msg = rx.recv() => {
                early = Some(msg);
                None
            }
        };
        let Some(outcome) = outcome else { continue };

        let wait = match outcome {
            PollOutcome::Track(activity) => {
                errors = 0;
                publish(&presence, cfg, activity);
                POLL_EVERY
            }
            PollOutcome::RateLimited(retry_after) => {
                publish(&presence, cfg, None);
                retry_after.unwrap_or(RATE_LIMIT_FALLBACK).clamp(POLL_EVERY, RATE_LIMIT_MAX)
            }
            PollOutcome::Failed(why) => {
                errors = errors.saturating_add(1);
                log::info!("music rich presence: {why}");
                publish(&presence, cfg, None);
                backoff(errors)
            }
        };
        again = Some(tokio::time::Instant::now() + wait);
    }
}

fn publish(presence: &Presence, cfg: &Config, activity: Option<Value>) {
    if let Ok(mut p) = presence.lock() {
        let activity = activity.filter(|_| !p.music_hidden(cfg.hide_with_spotify, cfg.hide_with_activity));
        p.set_music_rich_presence(activity);
    }
}

fn backoff(errors: u32) -> Duration {
    let shift = errors.saturating_sub(1).min(4);
    (ERROR_BACKOFF_START * 2u32.pow(shift)).min(ERROR_BACKOFF_MAX)
}

async fn poll_once(state: &mut State, cfg: &Config, http: &Http) -> PollOutcome {
    let fetched = match cfg.backend {
        Backend::LastFm => fetch_lastfm(state, cfg, http).await,
        Backend::ListenBrainz | Backend::ListenBrainzCompatible => fetch_listenbrainz(state, cfg, http).await,
    };
    let track = match fetched {
        Ok(track) => track,
        Err(FetchError::RateLimited(wait)) => return PollOutcome::RateLimited(wait),
        Err(FetchError::Failed(why)) => return PollOutcome::Failed(why),
    };
    let Some(track) = track else { return PollOutcome::Track(None) };
    let activity = build_activity(state, cfg, http, &track).await;
    PollOutcome::Track(Some(activity))
}

// ---- Last.fm -------------------------------------------------------------------

/// What plays now, from Last.fm's API with the user's own key. A key Last.fm refused isn't
/// tried again until it changes.
async fn fetch_lastfm(state: &mut State, cfg: &Config, http: &Http) -> Result<Option<TrackData>, FetchError> {
    let Some(key) = cfg.api_key.as_deref().filter(|&key| state.lastfm_unusable_key.as_deref() != Some(key)) else {
        return Ok(None);
    };
    let resp = http
        .plain_client()
        .get(lastfm_api_url(key, &cfg.username))
        .send()
        .await
        .map_err(|e| FetchError::Failed(e.without_url().to_string()))?;
    let status = resp.status().as_u16();
    if status == 429 {
        return Err(FetchError::RateLimited(retry_after(&resp)));
    }
    if status == 403 {
        // Error 17: the user hides what they play. Anything else: the key is no good.
        if resp.json::<Value>().await.ok().and_then(|v| v["error"].as_i64()) != Some(17) {
            log::warn!("music presence: Last.fm refused the API key");
            state.lastfm_unusable_key = Some(key.to_string());
        }
        return Ok(None);
    }
    if !(200..=299).contains(&status) {
        return Err(FetchError::Failed(format!("Last.fm answered {status}")));
    }
    let json = resp.json::<Value>().await.map_err(|e| FetchError::Failed(e.without_url().to_string()))?;
    if json["error"].as_i64() == Some(17) {
        return Ok(None);
    }
    parse_lastfm_recent(&json).map_err(FetchError::Failed)
}

fn lastfm_api_url(api_key: &str, username: &str) -> String {
    let mut url = url::Url::parse("https://ws.audioscrobbler.com/2.0/").expect("Last.fm URL");
    url.query_pairs_mut()
        .append_pair("method", "user.getrecenttracks")
        .append_pair("api_key", api_key)
        .append_pair("user", username)
        .append_pair("limit", "1")
        .append_pair("format", "json");
    url.to_string()
}

fn parse_lastfm_recent(json: &Value) -> Result<Option<TrackData>, String> {
    if let Some(code) = json["error"].as_i64() {
        let message = json["message"].as_str().filter(|m| !m.is_empty()).map(|m| format!(": {m}")).unwrap_or_default();
        return Err(format!("Last.fm API error {code}{message}"));
    }
    let track = &json["recenttracks"]["track"][0];
    if !track.is_object() {
        return Ok(None);
    }
    let now_playing = track["@attr"]["nowplaying"].as_str() == Some("true") || track["@attr"]["nowplaying"].as_bool() == Some(true);
    if !now_playing {
        return Ok(None);
    }
    let raw_artist = track["artist"]["#text"].as_str().or_else(|| track["artist"].as_str()).unwrap_or("");
    let raw_album = track["album"]["#text"].as_str().or_else(|| track["album"].as_str()).unwrap_or("");
    let name = track["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Unknown").to_string();
    let artist = if raw_artist.is_empty() { "Unknown".to_string() } else { raw_artist.to_string() };
    let track_url = track["url"].as_str().filter(|s| !s.is_empty()).map(String::from);
    let artist_url = (!raw_artist.is_empty()).then(|| format!("https://www.last.fm/music/{}", encode_uri_component(raw_artist)));
    let album_url = Some(format!(
        "https://www.last.fm/music/{}/{}",
        encode_uri_component(raw_artist),
        encode_uri_component(raw_album)
    ));
    let image_url = track["image"]
        .as_array()
        .and_then(|list| list.iter().find(|image| image["size"].as_str() == Some("large")))
        .and_then(|image| image["#text"].as_str())
        .filter(|url| !url.is_empty())
        .map(String::from);
    Ok(Some(TrackData {
        name,
        album: raw_album.to_string(),
        artist,
        track_url,
        artist_url,
        album_url,
        image_url,
        service_name: None,
    }))
}

// ---- ListenBrainz --------------------------------------------------------------

async fn fetch_listenbrainz(state: &mut State, cfg: &Config, http: &Http) -> Result<Option<TrackData>, FetchError> {
    let client = http.plain_client();
    let url = format!("{}/1/user/{}/playing-now", cfg.listenbrainz_api(), encode_uri_component(&cfg.username));
    let json = get_json(client, &url).await?;
    let Some(playing) = parse_listenbrainz_playing(&json) else { return Ok(None) };
    let urls = resolve_listenbrainz(state, cfg, &playing, client).await?;
    let album = urls.album.unwrap_or(playing.album);
    Ok(Some(TrackData {
        name: playing.name,
        album,
        artist: playing.artist,
        track_url: urls.track_url,
        artist_url: urls.artist_url,
        album_url: urls.album_url,
        image_url: urls.image_url,
        service_name: playing.service_name,
    }))
}

fn parse_listenbrainz_playing(json: &Value) -> Option<ListenBrainzPlaying> {
    let listen = json["payload"]["listens"].as_array()?.first()?;
    if listen["playing_now"].as_bool() != Some(true) {
        return None;
    }
    let metadata = &listen["track_metadata"];
    if !metadata.is_object() {
        return None;
    }
    let name = metadata["track_name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Unknown").to_string();
    let artist = metadata["artist_name"].as_str().unwrap_or("").to_string();
    let release_name = metadata["release_name"].as_str().filter(|s| !s.is_empty()).map(String::from);
    let album = release_name.clone().unwrap_or_else(|| "Unknown".into());
    let info = &metadata["additional_info"];
    let opt = |key: &str| info[key].as_str().filter(|s| !s.is_empty()).map(String::from);
    let artist_mbids = info["artist_mbids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let service_name = opt("music_service_name").or_else(|| opt("submission_client"));
    let additional = AdditionalInfo {
        recording_mbid: opt("recording_mbid"),
        release_group_mbid: opt("release_group_mbid"),
        release_mbid: opt("release_mbid"),
        artist_mbids,
        origin_url: opt("origin_url"),
        isrc: opt("isrc"),
        release_name: opt("release_name"),
    };
    Some(ListenBrainzPlaying { name, artist, album, release_name, service_name, additional })
}

fn listenbrainz_url(cfg: &Config, path: &str) -> String {
    format!("{}{path}", cfg.listenbrainz_base())
}

fn listenbrainz_queries(playing: &ListenBrainzPlaying) -> Vec<String> {
    let release = playing
        .release_name
        .as_deref()
        .map(|name| format!(" AND release:\"{name}\""))
        .unwrap_or_default();
    let raw = format!("artist:\"{}\" AND recording:\"{}\"{}", playing.artist, playing.name, release);
    let name_query = escape_musicbrainz_query(&encode_uri_component(&raw));
    let mut queries = Vec::new();
    if let Some(isrc) = playing.additional.isrc.as_deref() {
        queries.push(encode_uri_component(&format!("isrc:{isrc}")));
    }
    queries.push(name_query);
    queries
}

fn escape_musicbrainz_query(encoded: &str) -> String {
    let mut out = String::new();
    for c in encoded.chars() {
        if matches!(c, '!' | '(' | ')' | '*' | '-' | '~') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

async fn resolve_listenbrainz(state: &mut State, cfg: &Config, playing: &ListenBrainzPlaying, client: &reqwest::Client) -> Result<Urls, FetchError> {
    let info = &playing.additional;
    if let Some(recording_mbid) = info.recording_mbid.as_deref() {
        let image_url = fetch_cover(state, client, info.release_mbid.as_deref(), info.release_group_mbid.as_deref(), info.origin_url.as_deref()).await;
        return Ok(Urls {
            image_url,
            track_url: Some(listenbrainz_url(cfg, &format!("/track/{recording_mbid}"))),
            artist_url: info.artist_mbids.first().map(|id| listenbrainz_url(cfg, &format!("/artist/{id}"))),
            album_url: info
                .release_mbid
                .as_deref()
                .map(|id| listenbrainz_url(cfg, &format!("/release/{id}")))
                .or_else(|| info.release_group_mbid.as_deref().map(|id| listenbrainz_url(cfg, &format!("/release-group/{id}")))),
            album: None,
        });
    }

    let queries = listenbrainz_queries(playing);
    for query in &queries {
        if let Some(cached) = state.metadata_cache.get(query) {
            return Ok(cached.unwrap_or_default());
        }
        let Some(metadata) = try_lookup(client, query).await? else { continue };
        let urls = metadata_from_musicbrainz(state, cfg, playing, &metadata, client).await;
        state.metadata_cache.set(query.clone(), Some(urls.clone()));
        return Ok(urls);
    }
    let fallback = Urls {
        image_url: info.origin_url.as_deref().and_then(fallback_to_youtube_thumbnail),
        ..Default::default()
    };
    if let Some(last) = queries.last() {
        state.metadata_cache.set(last.clone(), Some(fallback.clone()));
    }
    Ok(fallback)
}

async fn metadata_from_musicbrainz(state: &mut State, cfg: &Config, playing: &ListenBrainzPlaying, metadata: &Value, client: &reqwest::Client) -> Urls {
    let artist_id = metadata["artist-credit"][0]["artist"]["id"].as_str();
    let release_name = playing.release_name.as_deref();
    let releases = metadata["releases"].as_array();
    let release = releases
        .and_then(|list| list.iter().find(|release| release["title"].as_str() == release_name).or_else(|| list.first()));
    let release_id = release.and_then(|release| release["id"].as_str());
    let group_id = release.and_then(|release| release["release-group"]["id"].as_str());
    let image_url = fetch_cover(state, client, release_id, group_id, playing.additional.origin_url.as_deref()).await;
    let track_url = metadata["id"].as_str().map(|id| listenbrainz_url(cfg, &format!("/track/{id}/")));
    let album_url = release_id
        .map(|id| listenbrainz_url(cfg, &format!("/release/{id}/")))
        .or_else(|| group_id.map(|id| listenbrainz_url(cfg, &format!("/release-group/{id}/"))));
    let artist_url = artist_id.map(|id| listenbrainz_url(cfg, &format!("/artist/{id}/")));
    let album = playing
        .additional
        .release_name
        .clone()
        .or_else(|| release.and_then(|release| release["title"].as_str()).map(String::from))
        .unwrap_or_else(|| "Unknown".into());
    Urls { image_url, track_url, artist_url, album_url, album: Some(album) }
}

async fn try_lookup(client: &reqwest::Client, query: &str) -> Result<Option<Value>, FetchError> {
    let url = format!("https://musicbrainz.org/ws/2/recording/?fmt=json&limit=1&query={query}");
    let json = get_json_with(client, &url, Some(MUSICBRAINZ_UA)).await?;
    Ok(json["recordings"].as_array().and_then(|list| list.first()).cloned())
}

async fn fetch_cover(state: &mut State, client: &reqwest::Client, release_id: Option<&str>, group_id: Option<&str>, origin_url: Option<&str>) -> Option<String> {
    if let Some(id) = release_id.filter(|id| !id.is_empty()) {
        if let Some(url) = fetch_cover_archive(state, client, "release", id).await {
            return Some(url);
        }
    }
    if let Some(id) = group_id.filter(|id| !id.is_empty()) {
        if let Some(url) = fetch_cover_archive(state, client, "release-group", id).await {
            return Some(url);
        }
    }
    origin_url.and_then(fallback_to_youtube_thumbnail)
}

async fn fetch_cover_archive(state: &mut State, client: &reqwest::Client, kind: &str, id: &str) -> Option<String> {
    let key = format!("{kind}:{id}");
    if let Some(cached) = state.cover_cache.get(&key) {
        return cached;
    }
    let url = format!("https://coverartarchive.org/{kind}/{id}");
    let found = match get_json(client, &url).await {
        Ok(json) => json["images"][0]["thumbnails"]["large"].as_str().filter(|s| !s.is_empty()).map(String::from),
        Err(_) => None,
    };
    state.cover_cache.set(key, found.clone());
    found
}

fn youtube_video_id(link: &str) -> Option<String> {
    let url = url::Url::parse(link).ok()?;
    let host = url.host_str()?.trim_start_matches("www.").trim_start_matches("m.");
    let is_youtube = matches!(host, "youtube.com" | "youtube-nocookie.com" | "youtu.be");
    if !is_youtube {
        return None;
    }
    let id = if host == "youtu.be" {
        url.path().trim_matches('/').split('/').next()?.to_string()
    } else if url.path() == "/watch" {
        url.query_pairs().find(|(key, _)| key == "v").map(|(_, value)| value.into_owned())?
    } else {
        let mut segments = url.path().trim_matches('/').split('/');
        match segments.next()? {
            "embed" | "live" | "v" => segments.next()?.to_string(),
            other => other.to_string(),
        }
    };
    let valid = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then_some(id)
}

fn fallback_to_youtube_thumbnail(link: &str) -> Option<String> {
    let id = youtube_video_id(link)?;
    Some(format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"))
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, FetchError> {
    get_json_with(client, url, None).await
}

async fn get_json_with(client: &reqwest::Client, url: &str, user_agent: Option<&str>) -> Result<Value, FetchError> {
    let mut req = client.get(url);
    if let Some(user_agent) = user_agent {
        req = req.header(reqwest::header::USER_AGENT, user_agent);
    }
    let resp = req.send().await.map_err(|e| FetchError::Failed(e.without_url().to_string()))?;
    let status = resp.status().as_u16();
    if status == 429 {
        return Err(FetchError::RateLimited(retry_after(&resp)));
    }
    if !(200..=299).contains(&status) {
        return Err(FetchError::Failed(format!("HTTP {status}")));
    }
    resp.json::<Value>().await.map_err(|e| FetchError::Failed(e.without_url().to_string()))
}

fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

// ---- activity ------------------------------------------------------------------

fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn profile_url(cfg: &Config, username: &str) -> String {
    match cfg.backend {
        Backend::LastFm => format!("https://www.last.fm/user/{}", encode_uri_component(username)),
        Backend::ListenBrainz | Backend::ListenBrainzCompatible => {
            format!("{}/user/{}", cfg.listenbrainz_base(), encode_uri_component(username))
        }
    }
}

fn cut(text: &str) -> String {
    text.chars().take(128).collect()
}

/// `template` with the track's names in it, each written once: a name that itself has
/// "{title}" in it stays as it is.
fn fill(template: &str, track: &TrackData) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let names = [("{artist}", &track.artist), ("{album}", &track.album), ("{title}", &track.name)];
        let (len, text) = names.iter().find(|(key, _)| rest.starts_with(key)).map_or((1, "{"), |(key, name)| (key.len(), name.as_str()));
        out.push_str(text);
        rest = &rest[len..];
    }
    out + rest
}

fn status_name(track: &TrackData, cfg: &Config) -> String {
    let custom = || fill(&cfg.status_name, track);
    match cfg.name_format {
        NameFormat::ArtistFirst => format!("{} - {}", track.artist, track.name),
        NameFormat::SongFirst => format!("{} - {}", track.name, track.artist),
        NameFormat::ArtistOnly => track.artist.clone(),
        NameFormat::SongOnly => track.name.clone(),
        NameFormat::AlbumName => if track.album.is_empty() { custom() } else { track.album.clone() },
        NameFormat::ServiceName => track
            .service_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(String::from)
            .unwrap_or_else(custom),
        NameFormat::StatusName => custom(),
    }
}

fn activity_json(track: &TrackData, cfg: &Config) -> (String, Value) {
    let cover_url = track
        .image_url
        .as_deref()
        .filter(|url| cfg.show_album_cover && !url.contains(LASTFM_PLACEHOLDER_IMAGE_HASH));
    let mut assets = serde_json::Map::new();
    if let Some(url) = cover_url {
        assets.insert("large_image".into(), json!(url));
        if !track.album.is_empty() {
            assets.insert("large_text".into(), json!(cut(&track.album)));
        }
        if cfg.show_logo {
            assets.insert("small_image".into(), json!(format!("{}-small", cfg.backend.id())));
            assets.insert("small_text".into(), json!(cfg.backend.id()));
        }
    } else {
        let key = match cfg.missing_art {
            MissingArt::Placeholder => "placeholder".to_string(),
            MissingArt::Logo => format!("{}-large", cfg.backend.id()),
        };
        assets.insert("large_image".into(), json!(key));
        if !track.album.is_empty() {
            assets.insert("large_text".into(), json!(cut(&track.album)));
        }
    }

    let name = cut(&status_name(track, cfg));
    let mut activity = json!({
        "details": cut(&track.name),
        "status_display_type": cfg.status_display.number(),
        "assets": assets,
        "type": if cfg.use_listening_status { 2 } else { 0 },
        "instance": true,
    });
    if !track.artist.is_empty() {
        activity["state"] = json!(cut(&track.artist));
    }
    if cfg.clickable_links {
        if let Some(url) = &track.track_url {
            activity["details_url"] = json!(url);
        }
        if let Some(url) = &track.artist_url {
            activity["state_url"] = json!(url);
        }
        if let Some(url) = track.album_url.as_ref().filter(|_| !track.album.is_empty()) {
            activity["assets"]["large_url"] = json!(url);
        }
    }
    if cfg.share_username && !cfg.username.is_empty() {
        activity["buttons"] = json!([{
            "label": format!("{} Profile", cfg.backend.name()),
            "url": profile_url(cfg, &cfg.username),
        }]);
    }
    (name, activity)
}

/// The activity Discord's gateway takes: Vencord's fields through RustCord's
/// RPC conversion, which resolves uploaded keys and `mp:` picture paths.
fn gateway_activity(track: &TrackData, cfg: &Config, assets: &HashMap<String, String>) -> Value {
    let (name, raw) = activity_json(track, cfg);
    crate::rpc::to_gateway(APP_ID, &name, &raw, assets, Default::default())
}

async fn build_activity(state: &mut State, cfg: &Config, http: &Http, track: &TrackData) -> Value {
    let cover_url = track
        .image_url
        .as_deref()
        .filter(|url| cfg.show_album_cover && !url.contains(LASTFM_PLACEHOLDER_IMAGE_HASH));
    let mut assets = HashMap::new();
    if cover_url.is_none() || cfg.show_logo {
        assets.extend(state.uploaded_assets(http).await);
    }
    if let Some(url) = cover_url {
        state.resolve_external(http, url).await;
        for (key, value) in &state.external_assets {
            if !value.is_empty() {
                assets.insert(key.clone(), value.clone());
            }
        }
    }
    gateway_activity(track, cfg, &assets)
}

impl State {
    async fn uploaded_assets(&mut self, http: &Http) -> HashMap<String, String> {
        if !self.uploaded_assets_loaded && self.uploaded_assets_failed_at.is_none_or(|at| at.elapsed() >= ASSET_RETRY) {
            self.uploaded_assets_failed_at = None;
            match http.request(reqwest::Method::GET, &format!("/oauth2/applications/{APP_ID}/assets"), None).await {
                Ok(value) => {
                    self.uploaded_assets = crate::rpc::asset_ids(&value);
                    self.uploaded_assets_loaded = true;
                }
                Err(e) => {
                    log::info!("music rich presence: couldn't list the application's pictures: {e:#}");
                    self.uploaded_assets_failed_at = Some(Instant::now());
                }
            }
        }
        self.uploaded_assets.clone()
    }

    async fn resolve_external(&mut self, http: &Http, url: &str) {
        if self.external_assets.contains_key(url) || self.external_failed_at.is_some_and(|at| at.elapsed() < ASSET_RETRY) {
            return;
        }
        if self.external_assets.len() >= 256 {
            self.external_assets.clear();
        }
        self.external_failed_at = None;
        let answer = http
            .request(reqwest::Method::POST, &format!("/applications/{APP_ID}/external-assets"), Some(json!({ "urls": [url] })))
            .await;
        match answer {
            Ok(value) => {
                for item in value.as_array().into_iter().flatten() {
                    if let (Some(url), Some(path)) = (item["url"].as_str(), item["external_asset_path"].as_str()) {
                        self.external_assets.insert(url.to_string(), format!("mp:{path}"));
                    }
                }
                self.external_assets.entry(url.to_string()).or_default();
            }
            Err(e) => {
                log::info!("music rich presence: Discord didn't take the cover picture: {e:#}");
                self.external_failed_at = Some(Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rencord::{Plugin, PluginSettings};

    fn test_config(overrides: &[(&str, rencord::SettingValue)]) -> Config {
        let mut settings = PluginSettings::new(rencord::plugins::music_rich_presence::MusicRichPresence.settings(), Default::default());
        settings.set("username", rencord::SettingValue::Text("listener".into()));
        settings.set("apiKey", rencord::SettingValue::Text("key".into()));
        for (key, value) in overrides {
            settings.set(key, value.clone());
        }
        rencord::plugins::music_rich_presence::config(&settings).expect("test config")
    }

    fn track() -> TrackData {
        TrackData {
            name: "Song".into(),
            album: "Album".into(),
            artist: "Artist".into(),
            track_url: Some("https://www.last.fm/music/Artist/_/Song".into()),
            artist_url: Some("https://www.last.fm/music/Artist".into()),
            album_url: Some("https://www.last.fm/music/Artist/Album".into()),
            image_url: Some("https://lastfm.freetls.fastly.net/i/u/174s/cover.jpg".into()),
            service_name: None,
        }
    }

    #[test]
    fn lastfm_now_playing_is_parsed() {
        let json = json!({
            "recenttracks": { "track": [{
                "@attr": { "nowplaying": "true" },
                "name": "Song",
                "artist": { "#text": "Artist" },
                "album": { "#text": "Album" },
                "url": "https://www.last.fm/music/Artist/_/Song",
                "image": [
                    { "size": "small", "#text": "https://img/small.jpg" },
                    { "size": "large", "#text": "https://img/large.jpg" }
                ]
            }] }
        });
        let data = parse_lastfm_recent(&json).unwrap().expect("playing");
        assert_eq!(data.name, "Song");
        assert_eq!(data.artist, "Artist");
        assert_eq!(data.album, "Album");
        assert_eq!(data.track_url.as_deref(), Some("https://www.last.fm/music/Artist/_/Song"));
        assert_eq!(data.artist_url.as_deref(), Some("https://www.last.fm/music/Artist"));
        assert_eq!(data.album_url.as_deref(), Some("https://www.last.fm/music/Artist/Album"));
        assert_eq!(data.image_url.as_deref(), Some("https://img/large.jpg"));

        let mut recent = json.clone();
        recent["recenttracks"]["track"][0]["@attr"]["nowplaying"] = json!("false");
        assert!(parse_lastfm_recent(&recent).unwrap().is_none(), "recent but not playing now");
        assert!(parse_lastfm_recent(&json!({ "error": 6, "message": "User not found" })).is_err());
    }

    #[test]
    fn listenbrainz_playing_now_is_parsed() {
        let json = json!({
            "payload": { "listens": [{
                "playing_now": true,
                "track_metadata": {
                    "track_name": "Song",
                    "artist_name": "Artist",
                    "release_name": "Album",
                    "additional_info": {
                        "recording_mbid": "rec-1",
                        "release_mbid": "rel-1",
                        "release_group_mbid": "grp-1",
                        "artist_mbids": ["art-1"],
                        "submission_client": "client"
                    }
                }
            }] }
        });
        let playing = parse_listenbrainz_playing(&json).expect("playing");
        assert_eq!(playing.name, "Song");
        assert_eq!(playing.artist, "Artist");
        assert_eq!(playing.album, "Album");
        assert_eq!(playing.service_name.as_deref(), Some("client"));
        assert_eq!(playing.additional.recording_mbid.as_deref(), Some("rec-1"));
        assert_eq!(playing.additional.artist_mbids, vec!["art-1".to_string()]);

        let mut service = json.clone();
        service["payload"]["listens"][0]["track_metadata"]["additional_info"]["music_service_name"] = json!("Spotify");
        assert_eq!(parse_listenbrainz_playing(&service).unwrap().service_name.as_deref(), Some("Spotify"));
        let mut stopped = json.clone();
        stopped["payload"]["listens"][0]["playing_now"] = json!(false);
        assert!(parse_listenbrainz_playing(&stopped).is_none());
        assert!(parse_listenbrainz_playing(&json!({ "payload": {} })).is_none());
    }

    #[test]
    fn listenbrainz_queries_and_youtube_fallback_match_vencord() {
        let playing = ListenBrainzPlaying {
            name: "Song".into(),
            artist: "A-B".into(),
            album: "Album".into(),
            release_name: Some("Album".into()),
            service_name: None,
            additional: AdditionalInfo { isrc: Some("US-123".into()), ..Default::default() },
        };
        let queries = listenbrainz_queries(&playing);
        assert_eq!(queries[0], "isrc%3AUS-123");
        assert_eq!(queries[1], "artist%3A%22A\\-B%22%20AND%20recording%3A%22Song%22%20AND%20release%3A%22Album%22");
        assert_eq!(fallback_to_youtube_thumbnail("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(), Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg"));
        assert_eq!(fallback_to_youtube_thumbnail("https://youtu.be/dQw4w9WgXcQ?si=x").as_deref(), Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg"));
        assert_eq!(fallback_to_youtube_thumbnail("https://www.youtube-nocookie.com/embed/abc_123").as_deref(), Some("https://i.ytimg.com/vi/abc_123/maxresdefault.jpg"));
        assert!(fallback_to_youtube_thumbnail("https://example.com/watch?v=dQw4w9WgXcQ").is_none());
    }

    #[test]
    fn activity_matches_vencord_fields() {
        let cfg = test_config(&[
            ("shareUsername", rencord::SettingValue::Bool(true)),
            ("clickableLinks", rencord::SettingValue::Bool(true)),
        ]);
        let mut assets = HashMap::new();
        assets.insert("lastfm-small".into(), "111".into());
        assets.insert("lastfm-large".into(), "222".into());
        assets.insert("https://lastfm.freetls.fastly.net/i/u/174s/cover.jpg".into(), "mp:external/abc".into());
        let activity = gateway_activity(&track(), &cfg, &assets);
        assert_eq!(activity["application_id"], APP_ID);
        assert_eq!(activity["name"], "some music");
        assert_eq!(activity["details"], "Song");
        assert_eq!(activity["state"], "Artist");
        assert_eq!(activity["status_display_type"], 1);
        assert_eq!(activity["type"], 0);
        assert_eq!(activity["flags"], 1);
        assert_eq!(activity["assets"]["large_image"], "mp:external/abc");
        assert_eq!(activity["assets"]["large_text"], "Album");
        assert_eq!(activity["assets"]["large_url"], "https://www.last.fm/music/Artist/Album");
        assert_eq!(activity["assets"]["small_image"], "111");
        assert_eq!(activity["assets"]["small_text"], "lastfm");
        assert_eq!(activity["details_url"], "https://www.last.fm/music/Artist/_/Song");
        assert_eq!(activity["state_url"], "https://www.last.fm/music/Artist");
        assert_eq!(activity["buttons"], json!(["Last.FM Profile"]));
        assert_eq!(activity["metadata"]["button_urls"], json!(["https://www.last.fm/user/listener"]));

        let listening = test_config(&[
            ("useListeningStatus", rencord::SettingValue::Bool(true)),
            ("nameFormat", rencord::SettingValue::Text("artist-first".into())),
            ("statusDisplayType", rencord::SettingValue::Text("track".into())),
            ("clickableLinks", rencord::SettingValue::Bool(false)),
            ("showLogo", rencord::SettingValue::Bool(false)),
            ("showAlbumCover", rencord::SettingValue::Bool(false)),
            ("missingArt", rencord::SettingValue::Text("placeholder".into())),
            ("statusName", rencord::SettingValue::Text("{title} by {artist} ({album})".into())),
        ]);
        let mut no_cover = track();
        no_cover.image_url = None;
        let mut assets = HashMap::new();
        assets.insert("placeholder".into(), "333".into());
        let activity = gateway_activity(&no_cover, &listening, &assets);
        assert_eq!(activity["type"], 2);
        assert_eq!(activity["name"], "Artist - Song");
        assert_eq!(activity["status_display_type"], 2);
        assert_eq!(activity["assets"]["large_image"], "333");
        assert!(activity["assets"]["small_image"].is_null());
        assert!(activity["details_url"].is_null());
        assert!(activity["state_url"].is_null());
        assert!(activity["buttons"].is_null());
        assert_eq!(status_name(&no_cover, &listening), "Artist - Song");

        let custom = test_config(&[("statusName", rencord::SettingValue::Text("{title} by {artist} ({album})".into()))]);
        assert_eq!(status_name(&track(), &custom), "Song by Artist (Album)");
        let song = test_config(&[("nameFormat", rencord::SettingValue::Text("song-first".into()))]);
        assert_eq!(status_name(&track(), &song), "Song - Artist");
        let album_fallback = test_config(&[("nameFormat", rencord::SettingValue::Text("album".into())), ("statusName", rencord::SettingValue::Text("fallback".into()))]);
        let mut albumless = track();
        albumless.album.clear();
        assert_eq!(status_name(&albumless, &album_fallback), "fallback");
        let service = test_config(&[("nameFormat", rencord::SettingValue::Text("service-name".into()))]);
        let mut with_service = track();
        with_service.service_name = Some("Spotify".into());
        assert_eq!(status_name(&with_service, &service), "Spotify");
        assert_eq!(status_name(&track(), &service), "some music");
    }

    #[test]
    fn placeholder_art_is_not_used_as_cover() {
        let cfg = test_config(&[]);
        let mut placeholder = track();
        placeholder.image_url = Some(format!("https://lastfm.freetls.fastly.net/i/u/174s/{LASTFM_PLACEHOLDER_IMAGE_HASH}.jpg"));
        let mut assets = HashMap::new();
        assets.insert("lastfm-large".into(), "222".into());
        assets.insert("lastfm-small".into(), "111".into());
        let activity = gateway_activity(&placeholder, &cfg, &assets);
        assert_eq!(activity["assets"]["large_image"], "222", "falls back to the scrobbler logo");
        assert!(activity["assets"]["small_image"].is_null(), "Vencord only shows the small logo with a cover");
        let placeholder_cfg = test_config(&[("missingArt", rencord::SettingValue::Text("placeholder".into()))]);
        let mut assets = HashMap::new();
        assets.insert("placeholder".into(), "333".into());
        let activity = gateway_activity(&placeholder, &placeholder_cfg, &assets);
        assert_eq!(activity["assets"]["large_image"], "333");
    }

    #[test]
    fn names_go_into_the_status_once() {
        let odd = TrackData { artist: "{album}{album}".into(), album: "{title}".into(), ..track() };
        assert_eq!(fill("{artist} on {album}, {title} {x}{", &odd), "{album}{album} on {title}, Song {x}{");
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(30));
        assert_eq!(backoff(2), Duration::from_secs(60));
        assert_eq!(backoff(10), ERROR_BACKOFF_MAX);
        assert_eq!(Duration::from_secs(5000).clamp(POLL_EVERY, ERROR_BACKOFF_MAX), ERROR_BACKOFF_MAX);
    }
}
