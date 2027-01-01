//! Discord REST client with 429 handling.
//!
//! Discord's API is reached over a connection shaped like the browser RustCord
//! names (see `fingerprint::browser_emulation`); everything else goes through
//! an ordinary client.

use crate::checks::{News, Next, Passing, Request, Wanted};
use crate::model::{read, read_list, AllowedMentions, Channel, Gif, GuildProfile, Id, Message, OutgoingMessage, ReactionEmoji, Upload, UploadData, User, UserProfile, VoiceMessageMeta};
use crate::ratelimit::{self, Limits};
use crate::{guard, reqlog};
use anyhow::{anyhow, Result};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};
use wreq::cookie::{CookieStore, Jar};

/// The API version Discord's web client speaks (`GLOBAL_ENV.API_VERSION`).
/// v10 also refuses some of its calls (ringing: "Missing Permissions").
pub const API_BASE: &str = "https://discord.com/api/v9";
/// Discord's answer when a file is over what this account may upload here.
const FILE_TOO_LARGE: u64 = 40005;

/// Discord's answer to accepting a friend request from a stranger (no mutual
/// friends or small mutual servers): it wants that confirmed first
/// (RELATIONSHIP_INVALID_NO_CONFIRMATION).
pub const STRANGER_REQUEST_NEEDS_CONFIRMATION: u64 = 80013;

/// A request Discord refused. Shown as "Discord returned 400: why"; `code`
/// is Discord's JSON error code, for callers that act on a particular one.
pub struct ApiError {
    pub status: u16,
    pub code: Option<u64>,
    pub message: String,
    /// How long until Discord would take it (slowmode).
    pub retry_after: Option<Duration>,
    /// All it answered.
    pub answer: Box<Value>,
}

/// Discord's code for a message the channel's slowmode holds back.
const SLOWMODE: u64 = 20016;
/// Its code for a published message edited too often.
const PUBLISHED_EDITS: u64 = 20022;

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Discord returned {}: {}", self.status, self.message)
    }
}

/// (Without the answer: a captcha's or a verification's tickets can be in it.)
impl std::fmt::Debug for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ApiError({self}, code {:?})", self.code)
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// What Discord said instead of doing it.
    fn refusal(status: StatusCode, text: String) -> ApiError {
        let answer = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
        // (What it says without a message can be a captcha's or a verification's
        // tickets, and errors are shown and logged. So can half an answer.)
        let message = match &answer {
            // (It calls that "internal network error", or sends a whole web page.)
            Value::Object(_) if the_edges(status, &text) => TURNED_AWAY.into(),
            Value::Object(_) => Http::error_message(&answer),
            _ if text.trim_start().starts_with(['{', '[', '"']) => "its answer can't be read".into(),
            _ if text.trim_start().starts_with('<') => TURNED_AWAY.into(),
            _ => text,
        };
        ApiError { status: status.as_u16(), code: answer["code"].as_u64(), message, retry_after: None, answer: answer.into() }
    }

    /// A request that isn't sent: Discord wants none like it for `wait`.
    fn held_back(wait: Duration) -> ApiError {
        ApiError { status: 429, code: None, message: "You are being rate limited.".into(), retry_after: Some(wait), answer: Default::default() }
    }

    /// How long the request behind `e` would have had to wait, if it wasn't
    /// sent because of that.
    pub fn held(e: &anyhow::Error) -> Option<Duration> {
        e.downcast_ref::<ApiError>().filter(|a| a.status == 429 && a.code.is_none())?.retry_after
    }

    /// Discord's error code behind `e`, if Discord refused the request.
    pub fn code_of(e: &anyhow::Error) -> Option<u64> {
        e.downcast_ref::<ApiError>().and_then(|a| a.code)
    }

    /// How long the channel's slowmode still keeps you from writing, if that
    /// is why Discord refused the message.
    pub fn slowmode(e: &anyhow::Error) -> Option<Duration> {
        e.downcast_ref::<ApiError>().filter(|a| a.code == Some(SLOWMODE)).map(|a| a.retry_after.unwrap_or_default())
    }

    /// The refusals among the 429s that are about this one message rather
    /// than the pace of requests: nothing else waits for them, and the
    /// message isn't sent again by itself, as in Discord's client.
    fn final_429(answer: &Value) -> Option<ApiError> {
        let code = answer["code"].as_u64().filter(|c| [SLOWMODE, PUBLISHED_EDITS].contains(c))?;
        Some(ApiError {
            status: 429,
            code: Some(code),
            message: answer["message"].as_str().unwrap_or("too soon").to_string(),
            retry_after: answer["retry_after"].as_f64().filter(|s| s.is_finite() && *s > 0.0).map(|s| Duration::from_secs_f64(s.min(604_800.0))),
            answer: answer.clone().into(),
        })
    }
}

#[derive(Clone)]
pub struct Http {
    /// Where Discord's API is ([`API_BASE`]; the tests bring their own).
    base: std::sync::Arc<str>,
    /// Talks to discord.com with the web client's headers, over the
    /// browser's TLS handshake (see [`discord_client`]).
    line: Arc<Line>,
    /// Plain client for everything else (CDN downloads, themes): no Discord headers.
    plain: reqwest::Client,
    /// The login token, shared by every copy of this client: when Discord
    /// replaces it (READY's `auth_token`), the copies that tasks already hold
    /// send the new one too, never the one Discord has just retired.
    token: std::sync::Arc<std::sync::RwLock<Option<String>>>,
    /// Whether Discord still takes the login (see [`Http::login_refused`]).
    login: std::sync::Arc<LoginState>,
    /// What it may still ask, and when.
    limits: std::sync::Arc<Limits>,
    /// Discord's token for your Spotify connection, kept a while (see `spotify`).
    pub(crate) spotify: std::sync::Arc<crate::spotify::TokenCache>,
}

/// What a client knows about its login, shared by its copies.
#[derive(Default)]
struct LoginState {
    /// The gateway session is up (READY or RESUMED, and not dropped since):
    /// any new login token Discord had for it has been taken by then.
    live: std::sync::atomic::AtomicBool,
    /// Discord refused the login: nothing more is sent with it.
    refused: std::sync::atomic::AtomicBool,
    /// Told once, when that happens.
    on_refused: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Shows what Discord wants before it takes a request (see [`Http::on_check`]).
    checks: std::sync::OnceLock<Box<dyn Fn(News) + Send + Sync>>,
    /// Requests wait for the session's READY (see [`Http::for_session`]).
    waiting: std::sync::atomic::AtomicBool,
    /// It came, or isn't waited for any more.
    ready: tokio::sync::Notify,
}

/// How long a new session's requests wait for the gateway's READY.
const READY_WITHIN: Duration = Duration::from_secs(10);

/// Discord's answer to a login it no longer takes: 401 with error code 0
/// (`{"message": "401: Unauthorized", "code": 0}`). Other 401s ask for
/// something first (a 2FA code: 60003) and leave the login as it is.
fn is_dead_login(status: StatusCode, code: Option<u64>) -> bool {
    status == StatusCode::UNAUTHORIZED && code == Some(0)
}

/// Percent-encode a query-string value.
/// A message search, as Discord web's search box sends it: the words, then
/// what its filters (`from:`, `has:`, `before:`, ...) turned into.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub content: String,
    /// `from:`
    pub author_id: Vec<Id>,
    /// `mentions:`
    pub mentions: Vec<Id>,
    /// `has:`, by the API's names (`forward` is `snapshot`).
    pub has: Vec<String>,
    /// `in:`
    pub channel_id: Vec<Id>,
    /// `before:` / `during:` / `after:`, as message IDs at local midnights.
    pub max_id: Option<Id>,
    pub min_id: Option<Id>,
    /// `pinned:`
    pub pinned: Option<bool>,
    /// `authorType:` (user, bot, webhook)
    pub author_type: Vec<String>,
    /// `linkFrom:`, a website's address.
    pub link_hostname: Vec<String>,
    /// `fileType:` (also Mod View's Media: Discord's list of picture, video
    /// and sound extensions).
    pub attachment_extension: Vec<String>,
    /// `fileName:`
    pub attachment_filename: Vec<String>,
    /// The results' order (Discord's Sort menu).
    pub sort: SearchSort,
    /// How many results come before this page (pages of [`SEARCH_PAGE`]).
    pub offset: u32,
}

/// Results a search page holds, as on Discord web.
pub const SEARCH_PAGE: u32 = 25;

/// Discord's search orders: Newest (its default), Oldest, Most Relevant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchSort {
    #[default]
    Newest,
    Oldest,
    Relevant,
}

impl SearchSort {
    /// `sort_by` and `sort_order`, as Discord web sends them.
    pub const fn api(self) -> (&'static str, &'static str) {
        match self {
            SearchSort::Newest => ("timestamp", "desc"),
            SearchSort::Oldest => ("timestamp", "asc"),
            SearchSort::Relevant => ("relevance", "desc"),
        }
    }
}

impl SearchQuery {
    /// The URL query, in the order Discord web writes it (read from its
    /// requests, 2026-12-04), ending in the order and the page.
    pub fn to_query_string(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        if !self.content.is_empty() {
            out.push(format!("content={}", url_encode(&self.content)));
        }
        out.extend(self.author_id.iter().map(|id| format!("author_id={id}")));
        out.extend(self.mentions.iter().map(|id| format!("mentions={id}")));
        out.extend(self.has.iter().map(|h| format!("has={}", url_encode(h))));
        out.extend(self.link_hostname.iter().map(|h| format!("link_hostname={}", url_encode(h))));
        out.extend(self.attachment_extension.iter().map(|e| format!("attachment_extension={}", url_encode(e))));
        out.extend(self.attachment_filename.iter().map(|n| format!("attachment_filename={}", url_encode(n))));
        out.extend(self.channel_id.iter().map(|id| format!("channel_id={id}")));
        out.extend(self.max_id.map(|id| format!("max_id={id}")));
        out.extend(self.min_id.map(|id| format!("min_id={id}")));
        out.extend(self.pinned.map(|p| format!("pinned={p}")));
        out.extend(self.author_type.iter().map(|t| format!("author_type={}", url_encode(t))));
        let (by, order) = self.sort.api();
        out.push(format!("sort_by={by}&sort_order={order}&offset={}", self.offset));
        out.join("&")
    }

    /// The body of a search across all your DMs, as Discord web sends it to
    /// `/users/@me/messages/search/tabs`: its "messages" tab, a page of 25
    /// results in the chosen order, with an exact total. `in:` goes in
    /// `channel_ids`.
    pub fn to_dm_tabs_body(&self) -> Value {
        let ids = |v: &[Id]| Value::from(v.iter().map(|i| i.to_string()).collect::<Vec<_>>());
        let mut tab = serde_json::Map::new();
        let (by, order) = self.sort.api();
        tab.insert("sort_by".into(), json!(by));
        tab.insert("sort_order".into(), json!(order));
        if !self.content.is_empty() {
            tab.insert("content".into(), json!(self.content));
        }
        if !self.author_id.is_empty() {
            tab.insert("author_id".into(), ids(&self.author_id));
        }
        if !self.mentions.is_empty() {
            tab.insert("mentions".into(), ids(&self.mentions));
        }
        if !self.has.is_empty() {
            tab.insert("has".into(), json!(self.has));
        }
        for (key, values) in [("link_hostname", &self.link_hostname), ("attachment_extension", &self.attachment_extension), ("attachment_filename", &self.attachment_filename)] {
            if !values.is_empty() {
                tab.insert(key.into(), json!(values));
            }
        }
        if let Some(id) = self.max_id {
            tab.insert("max_id".into(), json!(id.to_string()));
        }
        if let Some(id) = self.min_id {
            tab.insert("min_id".into(), json!(id.to_string()));
        }
        if let Some(p) = self.pinned {
            tab.insert("pinned".into(), json!(p));
        }
        if !self.author_type.is_empty() {
            tab.insert("author_type".into(), json!(self.author_type));
        }
        tab.insert("offset".into(), json!(self.offset));
        tab.insert("limit".into(), json!(SEARCH_PAGE));
        let mut body = serde_json::Map::new();
        if !self.channel_id.is_empty() {
            body.insert("channel_ids".into(), ids(&self.channel_id));
        }
        body.insert("tabs".into(), json!({ "messages": tab }));
        body.insert("track_exact_total_hits".into(), json!(true));
        Value::Object(body)
    }
}

/// What a search found.
#[derive(Debug, Default)]
pub struct Found {
    pub total: u64,
    /// One page of it.
    pub hits: Vec<Message>,
    /// The threads and DMs these messages are in or started. Archived threads
    /// and closed DMs come with nothing else.
    pub channels: Vec<Channel>,
}

/// What a search response holds: each result is a group of messages (the hit
/// and, from older APIs, its neighbours) or the hit alone.
fn search_hits(v: &Value) -> Found {
    let total = v["total_results"].as_u64().unwrap_or(0);
    let mut hits: Vec<Message> = v["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| match group.as_array() {
            Some(arr) => arr.iter().find(|m| m["hit"].as_bool() == Some(true)).or_else(|| arr.first()),
            None => Some(group),
        })
        .filter_map(read::<Message>)
        .collect();
    let named = [&v["threads"], &v["channels"]];
    let mut channels: Vec<Channel> = named.into_iter().filter_map(Value::as_array).flatten().filter_map(read).collect();
    channels.extend(hits.iter_mut().filter_map(|m| m.thread.take()).map(|t| *t));
    Found { total, hits, channels }
}

/// JavaScript's `encodeURIComponent`, which Discord web's query values go
/// through: `!*'()` stay as they are. (In a query, the URL parser then turns
/// `'` into `%27`, in a browser and in reqwest alike.)
pub fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'!' | b'*' | b'\'' | b'(' | b')' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// Only Windows and Linux can decode MP4 clips and their poster frames.
// The image decoder handles GIFs on every platform.
#[cfg(any(windows, target_os = "linux"))]
const GIF_FORMAT: &str = "mp4";
#[cfg(not(any(windows, target_os = "linux")))]
const GIF_FORMAT: &str = "gif";

/// The GIF picker's first page, the way Discord web asks for it when the
/// picker opens: its categories, and in `gifs[0]` the clip on the "Trending
/// GIFs" tile.
pub fn gif_categories_path() -> String {
    gif_path(GifList::FirstPage, &gif_locale())
}

/// What Discord web asks when "/gif" is filled in: twenty GIFs, as pictures.
pub fn gif_command_path(query: &str) -> String {
    format!("/gifs/search?q={}&media_format=webp&locale={}&limit=20", url_encode(query), url_encode(&gif_locale()))
}

/// The lists the GIF picker asks Discord for.
enum GifList<'a> {
    /// Categories and the "Trending GIFs" tile's clip.
    FirstPage,
    /// The "Trending GIFs" page.
    Trending,
    /// A search, or a category (its name is the query).
    Search(&'a str),
}

/// A GIF list's request, path and parameter order as Discord web's (read
/// 2026-12-06). No `provider`: Discord picks it (Klipy now).
fn gif_path(list: GifList, locale: &str) -> String {
    let locale = url_encode(locale);
    match list {
        GifList::FirstPage => format!("/gifs/trending?locale={locale}&media_format={GIF_FORMAT}"),
        GifList::Trending => format!("/gifs/trending-gifs?media_format={GIF_FORMAT}&locale={locale}"),
        GifList::Search(q) => format!("/gifs/search?q={}&media_format={GIF_FORMAT}&locale={locale}", url_encode(q)),
    }
}

/// The language GIF results come in: the account's, as in Discord web.
fn gif_locale() -> String {
    account_locale().unwrap_or_else(|| crate::fingerprint::discord_locale().into())
}

/// A path as it may be logged: without its query string (search text, IDs).
fn log_path(path: &str) -> &str {
    path.split('?').next().unwrap_or(path)
}

/// A path as the log names it: no query string, IDs as ":id", and anything
/// that isn't a route's own word (lower case, as Discord names its routes,
/// or a small number such as a settings type) as "…": invite and gift
/// codes, tickets, keys. What follows a word that a code follows is "…"
/// even when it looks like a word (a vanity invite).
pub(crate) fn path_shape(path: &str) -> String {
    const BEFORE_A_CODE: [&str; 5] = ["invites", "invite", "gift-codes", "gifts", "templates"];
    fn part(p: &str) -> &str {
        let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        let word = p.len() <= 32 && p.bytes().enumerate().all(|(i, b)| b.is_ascii_lowercase() || (i > 0 && (b.is_ascii_digit() || b == b'-' || b == b'_')) || (i == 0 && b == b'@'));
        if digits && p.len() > 6 {
            ":id"
        } else if digits || word {
            p
        } else {
            "…"
        }
    }
    let mut code_next = false;
    let mut out = Vec::new();
    for p in log_path(path).split('/') {
        out.push(if code_next && !p.is_empty() { "…" } else { part(p) });
        code_next = BEFORE_A_CODE.contains(&p);
    }
    out.join("/")
}

/// Log the first few 401s of a run: which request Discord refused the login
/// on, and when (a login Discord ends shows here first). The line is written
/// when the answer comes, so it says how long before that the request went
/// out: whether it left before or after the gateway was closed. IDs are left out.
fn note_unauthorized(method: &Method, path: &str, message: &str, sent: Instant) {
    static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
        log::warn!("http: Discord refused the login on {method} {}: {message} (sent {} ms earlier)", path_shape(path), sent.elapsed().as_millis());
    }
}

/// Endpoint path for closing a DM or leaving a group DM.
pub fn leave_group_path(channel: Id, silent: bool) -> String {
    format!("/channels/{channel}?silent={silent}")
}

/// The first `size` bytes of a file on disk (the size Discord was told) as a request body,
/// read a piece at a time while it is sent. A file still being written to (a log) sends
/// what it held when it was picked, as Discord's client uploads its snapshot of a file:
/// more than the length given up front, and the storage service answers 400.
fn file_body(path: std::path::PathBuf, size: u64) -> reqwest::Body {
    use tokio::io::AsyncReadExt;
    let pieces = futures_util::stream::try_unfold((None::<tokio::fs::File>, size), move |(file, left)| {
        let path = path.clone();
        async move {
            if left == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            let mut file = match file {
                Some(f) => f,
                None => tokio::fs::File::open(&path).await?,
            };
            let mut buf = vec![0u8; (256 * 1024).min(left as usize)];
            let n = file.read(&mut buf).await?;
            if n == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the file got shorter while it was sent"));
            }
            buf.truncate(n);
            Ok(Some((bytes::Bytes::from(buf), (Some(file), left - n as u64))))
        }
    });
    reqwest::Body::wrap_stream(pieces)
}

/// A failed request as text: "error sending request: operation timed out"
/// instead of just the first line, and without the address it went to (which
/// can carry a query string or a signed upload link).
fn net_error(e: reqwest::Error) -> String {
    error_chain(&e.without_url())
}

/// [`net_error`] for a request to Discord's API.
fn api_error(e: wreq::Error) -> String {
    error_chain(&e.without_uri())
}

fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        out.push_str(": ");
        out.push_str(&s.to_string());
        source = s.source();
    }
    out
}

/// The field messages in an error's `errors` tree
/// (`{"name": {"_errors": [{"message": "…"}]}}` → "name: …").
fn form_errors(v: &Value, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(map) = v.as_object() else { return out };
    for e in map.get("_errors").and_then(Value::as_array).into_iter().flatten() {
        if let Some(m) = e.get("message").and_then(Value::as_str) {
            out.push(if path.is_empty() { m.to_string() } else { format!("{path}: {m}") });
        }
    }
    for (k, child) in map.iter().filter(|(k, _)| k.as_str() != "_errors") {
        let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
        out.extend(form_errors(child, &p));
    }
    out
}

/// Your account's language ("en-GB"): Discord's web client sends it as
/// `X-Discord-Locale` on every request, and the API answers in it (badge
/// labels like "Subscriber since 03/09/2025" are formatted server-side).
static ACCOUNT_LOCALE: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Use the account's language for API requests (from READY's user object or
/// a changed Language setting). Ignores anything that isn't a locale tag.
pub fn set_account_locale(locale: &str) {
    let ok = (2..=10).contains(&locale.len()) && locale.chars().all(|c| c.is_ascii_alphabetic() || c == '-');
    if ok {
        if let Ok(mut l) = ACCOUNT_LOCALE.write() {
            *l = Some(locale.to_string());
        }
    }
}

/// `X-Context-Properties`: Discord's client sends `{"location": …}` (as
/// base64 JSON) with every friend request it accepts, sends, declines or
/// removes, and with every block, ignore and their undoing, naming the part
/// of the app the click came from. Relationship writes without it look like a
/// script to Discord's anti-spam.
pub fn context_header(location: &str) -> (&'static str, String) {
    context(&[("location", json!(location))])
}

/// `X-Context-Properties` with these fields, in this order. (Without any,
/// `{}`: what web's client sends where it has a context but no location in it.)
pub fn context(fields: &[(&str, Value)]) -> (&'static str, String) {
    use base64::Engine;
    (CONTEXT, base64::engine::general_purpose::STANDARD.encode(ordered_json(fields)))
}

const CONTEXT: &str = "X-Context-Properties";

/// What Discord's web client puts in every request that posts something in a
/// chat, added here so that no part of RustCord can leave it out: a new
/// message's body as it writes one ([`message_body`]), and the place it was
/// written in (a location for [`context_header`]; None: not such a request).
/// Messages without these stood out from everyone else's, on the one request
/// people reported their account being locked right after.
fn posted_in_chat(method: &Method, path: &str, body: Option<Value>) -> (Option<Value>, Option<&'static str>) {
    let what = path.strip_prefix("/channels/").and_then(|p| p.split_once('/')).map(|(_, what)| what);
    match (what, body) {
        (Some("messages"), Some(body)) if *method == Method::POST => {
            let place = message_location(&body);
            (Some(message_body(body)), Some(place))
        }
        (Some("greet"), body) if *method == Method::POST => (body, Some("greet")),
        (_, body) => (body, None),
    }
}

/// Where a message was written, as web's client calls it, for one whose
/// sender didn't say ([`OutgoingMessage::location`]).
fn message_location(body: &Value) -> &'static str {
    const IS_VOICE_MESSAGE: u64 = 1 << 13;
    if body.get("poll").is_some() {
        "poll_creation"
    } else if body["message_reference"]["type"] == 1 {
        "forwarding"
    } else if body["flags"].as_u64().is_some_and(|f| f & IS_VOICE_MESSAGE != 0) {
        "voice_message"
    } else if body.get("activity").is_some() {
        "activity_share"
    } else {
        "chat_input"
    }
}

/// A new message as web's client writes it (its message queue's
/// `handleSend`): the kind of network first ("unknown" in a browser on a
/// computer), then the fields in its order, `content`, `tts` and `flags`
/// always among them.
fn message_body(given: Value) -> Value {
    const FIELDS: [&str; 12] =
        ["content", "nonce", "tts", "message_reference", "allowed_mentions", "flags", "components", "application_id", "activity", "poll", "sticker_ids", "attachments"];
    let Value::Object(mut given) = given else { return given };
    let mut body = serde_json::Map::new();
    body.insert("mobile_network_type".into(), "unknown".into());
    for field in FIELDS {
        let value = given.remove(field).or_else(|| match field {
            "content" => Some("".into()),
            "tts" => Some(false.into()),
            "flags" => Some(0.into()),
            _ => None,
        });
        if let Some(value) = value {
            body.insert(field.into(), value);
        }
    }
    body.extend(given);
    Value::Object(body)
}

/// A message for Discord's scheduler, as web's client writes it.
fn scheduled_body(msg: &OutgoingMessage, at: &str, files: Vec<Value>) -> Result<Value> {
    let mut body = json!({
        "channel_id": msg.channel_id,
        "content": msg.content,
        "scheduled_timestamp": at,
        "flags": msg.flags,
    });
    if let Some(replied) = &msg.message_reference {
        body["message_reference"] = serde_json::to_value(replied)?;
    }
    if let Some(allowed) = &msg.allowed_mentions {
        body["allowed_mentions"] = serde_json::to_value(allowed)?;
    }
    if !msg.stickers.is_empty() {
        body["sticker_ids"] = json!(msg.stickers);
    }
    body["attachments"] = files.into();
    Ok(body)
}

/// A friend request by user id (`PUT /users/@me/relationships/{id}`): what
/// Discord's client puts in its body. The same request sent again with a
/// solved captcha has the same body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FriendRequest {
    /// Someone Discord suggested (Friends → Suggestions).
    pub suggested: bool,
    /// You've confirmed accepting a request from someone you share no friends
    /// or small servers with (Discord's "Accept friend request?").
    pub stranger: bool,
}

impl FriendRequest {
    fn body(self) -> Value {
        let mut body = serde_json::Map::new();
        if self.suggested {
            body.insert("from_friend_suggestion".into(), true.into());
        }
        if self.stranger {
            body.insert("confirm_stranger_request".into(), true.into());
        }
        Value::Object(body)
    }
}

/// Where someone's profile is about to be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfilePlace {
    /// The card over a name or a picture.
    Card,
    /// The panel beside a DM.
    Panel,
    /// The start of a DM, which shows the servers you share.
    DmStart,
    /// The full profile.
    Full,
    /// Your own account's menu.
    Account,
    /// Anywhere that only needs what the person set themselves (your profile's
    /// editor, Nitro's page).
    Plain,
}

impl ProfilePlace {
    /// What web's client asks for with a profile there: the card and the panel
    /// draw the friends you share, the full profile their number (its tab
    /// loads the list), your own card neither.
    pub fn asks(self, own: bool, bot: bool) -> ProfileAsk {
        let (kind, guilds, friends, friend_count) = match self {
            ProfilePlace::Card => (Some("popout"), !own, !own && !bot, false),
            ProfilePlace::Panel => (Some("sidebar"), true, !bot, false),
            ProfilePlace::DmStart => (None, true, false, false),
            ProfilePlace::Full => (Some("modal"), true, false, !bot),
            ProfilePlace::Account => (Some("account_popout"), false, false, false),
            ProfilePlace::Plain => (None, false, false, false),
        };
        ProfileAsk { kind, guilds, friends, friend_count }
    }
}

/// What a profile is fetched with (`GET /users/{id}/profile`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileAsk {
    kind: Option<&'static str>,
    pub guilds: bool,
    pub friends: bool,
    pub friend_count: bool,
}

impl ProfileAsk {
    fn path(self, user: Id, guild: Option<Id>) -> String {
        let kind = self.kind.map(|k| format!("type={k}&")).unwrap_or_default();
        let guild = guild.map(|g| format!("&guild_id={g}")).unwrap_or_default();
        let ProfileAsk { guilds, friends, friend_count, .. } = self;
        format!("/users/{user}/profile?{kind}with_mutual_guilds={guilds}&with_mutual_friends={friends}&with_mutual_friends_count={friend_count}{guild}")
    }
}

/// What an invite is asked to be (`POST /channels/{id}/invites`), by the part
/// of web's client that asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteRequest {
    /// The invite window: seconds until it expires (0: never), how often it
    /// can be used (0: any number of times) and whether whoever joins with it
    /// stays only for the visit. `opening`: the window just opened, and would
    /// take an invite that is still good; else "Generate a New Link".
    Window { max_age: u32, max_uses: u32, temporary: bool, opening: bool },
    /// "Invite to Server" in someone's menu: for them alone.
    ForOne,
}

impl InviteRequest {
    fn body(self) -> Value {
        match self {
            Self::Window { max_age, max_uses, temporary, opening: true } => json!({ "validate": null, "max_age": max_age, "max_uses": max_uses, "temporary": temporary, "flags": 0 }),
            Self::Window { max_age, max_uses, temporary, opening: false } => json!({ "max_age": max_age, "max_uses": max_uses, "temporary": temporary, "flags": 0 }),
            Self::ForOne => json!({ "max_uses": 1, "unique": true }),
        }
    }
}

/// Whether `url` is a Discord attachment link that has expired (or is
/// about to, within a minute) and must be renewed before it's fetched.
fn attachment_link_expired(url: &str, now: u64) -> bool {
    let attachment = ["https://cdn.discordapp.com/attachments/", "https://media.discordapp.net/attachments/"].iter().any(|p| url.starts_with(p));
    if !attachment {
        return false;
    }
    let query = url.split_once('?').map_or("", |(_, q)| q.split('#').next().unwrap_or(q));
    match query.split('&').find_map(|p| p.strip_prefix("ex=")).and_then(|h| u64::from_str_radix(h, 16).ok()) {
        Some(ex) => ex <= now + 60,
        // Unsigned (from before Discord signed its links): it needs a signature.
        None => true,
    }
}

/// The code in an invite as typed: "hTKzmak", "discord.gg/hTKzmak",
/// "https://discord.com/invite/hTKzmak?event=1". `None` unless it is only
/// the characters a code is made of (it goes into the request's path).
pub fn invite_code(input: &str) -> Option<String> {
    let s = input.trim();
    let s = s.split(['?', '#']).next().unwrap_or(s).trim_end_matches('/');
    let code = s.rsplit('/').next().unwrap_or(s);
    let ok = !code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ok.then(|| code.to_string())
}

/// What a lookup for a message's invite card came to.
#[derive(Debug)]
pub enum InviteLookup {
    /// Discord's answer, whatever its status (429 included).
    Answered { status: u16, body: Value },
    /// Not sent: its route (or the whole API) is held after a 429, for this
    /// long. Discord web's resolver doesn't send one then either
    /// (`failImmediatelyWhenRateLimited`).
    Held(Duration),
}

/// `{"a":1,"b":2}` with the keys in this order, as JavaScript's
/// `JSON.stringify` writes an object (a field it would leave out, being
/// `undefined`, is left out of `fields`).
pub fn ordered_json(fields: &[(&str, Value)]) -> String {
    let mut out = String::from("{");
    for (k, v) in fields {
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&Value::from(*k).to_string());
        out.push(':');
        out.push_str(&v.to_string());
    }
    out.push('}');
    out
}

/// The lookup Discord web sends for an invite in a message (its
/// `resolveInvite`): the code, then the event, channel and message the link
/// named. `None` unless `code` is only the characters a code is made of.
pub fn invite_lookup_path(code: &str, event: Option<Id>, channel: Option<Id>, message: Option<Id>) -> Option<String> {
    let ok = !code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !ok {
        return None;
    }
    let mut path = format!("/invites/{code}?with_counts=true&with_expiration=true");
    for (name, id) in [("guild_scheduled_event_id", event), ("target_channel_id", channel), ("target_message_id", message)] {
        if let Some(id) = id {
            path.push_str(&format!("&{name}={id}"));
        }
    }
    path.push_str("&with_permissions=true");
    Some(path)
}

/// A gift code's path, or None for text that can't be one.
fn gift_path(code: &str) -> Option<String> {
    (!code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| format!("/entitlements/gift-codes/{code}"))
}

/// A snowflake sent as a JSON string.
fn id_field(v: &Value) -> Option<Id> {
    v.as_str()?.parse().ok().map(Id)
}

/// How many times Discord has answered "slow down" (429) since start. The
/// friend-request queue watches it to back off further.
static RATE_LIMITED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn rate_limit_count() -> u64 {
    RATE_LIMITED.load(std::sync::atomic::Ordering::Relaxed)
}

/// A 429: count it, and hold its route (or, for Discord's global limit, every
/// request) for as long as Discord asks; the caller then tries again. Says
/// what Discord asked for, or gives the error of a message it won't take
/// ([`ApiError::final_429`]).
async fn rate_limited(limits: &Limits, route: &str, resp: wreq::Response) -> std::result::Result<String, ApiError> {
    let header = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<f64>().ok());
    // Whose limit it is: this account's ("user") or one all share ("shared").
    let whose = resp.headers().get("x-ratelimit-scope").and_then(|v| v.to_str().ok()).map_or_else(String::new, |s| format!(" ({s} limit)"));
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if let Some(refused) = ApiError::final_429(&v) {
        return Err(refused);
    }
    // A 429 without Discord's JSON comes from the network in front of it
    // (Cloudflare), which limits by address: everything waits, and without a
    // `Retry-After` for a good while, since pressing on is what gets banned.
    let from_discord = v.get("retry_after").is_some();
    let secs = v.get("retry_after").and_then(Value::as_f64).or(header).unwrap_or(if from_discord { 1.0 } else { 30.0 });
    let global = v.get("global").and_then(Value::as_bool).unwrap_or(!from_discord);
    RATE_LIMITED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    guard::rate_limited(route);
    log::warn!("rate limited{} on {route}, retrying in {secs}s{whose}", if global { " (global)" } else { "" });
    limits.limited(route, secs, global);
    Ok(format!("rate limited{}: retry in {secs:.1} s", if global { " (everything)" } else { "" }))
}

/// The answer to a request whose route is held for `wait`, as Discord gives it.
fn too_soon(wait: Duration) -> (u16, Value) {
    let held = ApiError::held_back(wait);
    (held.status, json!({ "message": held.message, "retry_after": wait.as_secs_f64() }))
}

/// How many requests are out to discord.com at the same time. Over HTTP/1.1
/// each has a connection of its own until its answer is here, and a browser
/// opens six to one site at most. Over HTTP/2 they share one, which would take
/// a hundred; but dozens at once are a script's, and six are plenty.
const AT_ONCE: usize = 6;
static CONNECTIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(AT_ONCE);
/// [`Http::logout`]'s route.
const LOGOUT: &str = "POST/auth/logout";
/// Held for as long as a request is out.
pub(crate) type Connection = tokio::sync::SemaphorePermit<'static>;

pub(crate) async fn connection() -> Connection {
    CONNECTIONS.acquire().await.expect("never closed")
}

/// Wait until `route` may take a request and there is a connection for it, or
/// say how long the route is held. Logging out opens one more if it has to:
/// RustCord may be about to close, and answers that take long would leave the
/// login open.
async fn turn(limits: &Limits, route: &str) -> std::result::Result<Option<Connection>, ApiError> {
    limits.acquire(route).await.map_err(ApiError::held_back)?;
    if route == LOGOUT {
        return Ok(CONNECTIONS.try_acquire().ok());
    }
    loop {
        let connection = connection().await;
        if limits.stopped(route).is_zero() {
            return Ok(Some(connection));
        }
        // Discord asked for a pause while this one waited for its connection.
        drop(connection);
        limits.acquire(route).await.map_err(ApiError::held_back)?;
    }
}

/// Send `req` and read its answer, noting both in the Request Log. A 429
/// holds the route and gives `None`: send it again.
async fn answer(limits: &Limits, req: wreq::RequestBuilder, route: &str, trace: &mut Option<Sent>) -> Result<Option<(StatusCode, String)>> {
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let e = api_error(e);
            Sent::done(trace, None, 0, Some(e.clone()));
            return Err(anyhow!("couldn't reach Discord ({e})"));
        }
    };
    let status = resp.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let limited = rate_limited(limits, route, resp).await;
        Sent::done(trace, Some(429), 0, Some(limited.as_ref().map_or_else(ToString::to_string, Clone::clone)));
        limited?;
        return Ok(None);
    }
    limits.update(route, resp.headers());
    match resp.text().await {
        Ok(text) => {
            Sent::done(trace, Some(status.as_u16()), text.len(), None);
            Ok(Some((status, text)))
        }
        Err(e) => {
            let e = api_error(e);
            Sent::done(trace, Some(status.as_u16()), 0, Some(e.clone()));
            Err(anyhow!("couldn't read Discord's answer ({e})"))
        }
    }
}

/// An API request on its way, for the Request Log (`None` while it's off).
struct Sent {
    entry: reqlog::Entry,
}

impl Sent {
    fn start(method: &Method, path: &str, held: Duration) -> Option<Self> {
        if !reqlog::enabled() {
            return None;
        }
        let target = path.to_string();
        Some(Self {
            entry: reqlog::Entry {
                seq: 0,
                kind: reqlog::Kind::Api,
                at: std::time::SystemTime::now(),
                sent: Instant::now(),
                method: method.to_string(),
                target,
                status: None,
                took: Duration::ZERO,
                held,
                bytes: 0,
                note: None,
            },
        })
    }

    /// The answer came (or didn't): record it, once.
    fn done(trace: &mut Option<Self>, status: Option<u16>, bytes: usize, note: Option<String>) {
        let Some(Sent { mut entry }) = trace.take() else { return };
        entry.status = status;
        entry.took = entry.sent.elapsed();
        entry.bytes = bytes as u64;
        entry.note = note;
        reqlog::record(entry);
    }
}

/// The account's language as last set ("en-GB"), for dates and spellings.
pub fn account_locale() -> Option<String> {
    ACCOUNT_LOCALE.read().ok().and_then(|l| l.clone())
}

/// Redirects for clients that fetch addresses from elsewhere (images, theme
/// files, uploads): those are checked to be https before the request, so a
/// redirect may not lead to plain http either. Otherwise reqwest's usual limit
/// of 10.
pub fn https_only_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.url().scheme() != "https" {
            attempt.error("redirected to an address that isn't https")
        } else if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    })
}

fn discord_headers() -> reqwest::header::HeaderMap {
    use reqwest::header::{HeaderMap, HeaderValue};
    let mut h = HeaderMap::new();
    let mut put = |name: &'static str, value: String| {
        if let Ok(v) = HeaderValue::from_str(&value) {
            h.insert(name, v);
        }
    };
    put("x-super-properties", crate::fingerprint::super_properties());
    // The account's language once it is known; until then the one web picks
    // for the browser's.
    put("x-discord-locale", account_locale().unwrap_or_else(|| crate::fingerprint::discord_locale().into()));
    if let Some(zone) = crate::fingerprint::timezone() {
        put("x-discord-timezone", zone);
    }
    put("x-debug-options", crate::fingerprint::DEBUG_OPTIONS.into());
    put("accept", "*/*".into());
    put("accept-language", crate::fingerprint::accept_language());
    // What the browser asks for (and the client unpacks).
    put("accept-encoding", crate::fingerprint::accept_encoding().into());
    put("referer", referer(&PAGE.read().map(|p| p.clone()).unwrap_or_default()));
    // What the browser adds to a page's own API calls (the web client's are
    // XMLHttpRequests from discord.com to discord.com).
    for (name, value) in crate::fingerprint::client_hints().into_iter().flatten() {
        put(name, value);
    }
    put("sec-fetch-dest", "empty".into());
    put("sec-fetch-mode", "cors".into());
    put("sec-fetch-site", "same-origin".into());
    h
}

/// Log, once per run, which HTTP version Discord's API answers over (see
/// [`Line`]).
fn note_http_version(version: reqwest::Version) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        log::info!("http: Discord's API answers over {version:?}");
    }
}

/// A browser names the page's origin on same-origin requests that change
/// something, not on reads.
fn sends_origin(method: &Method) -> bool {
    *method != Method::GET && *method != Method::HEAD
}

/// A request on a [`Line`] with `headers` (the identity's, and whatever the
/// caller adds), the user agent, for a write the origin, and what a browser
/// says about the connection or the request's urgency.
fn identified((client, wire): &On, method: Method, url: &str, headers: reqwest::header::HeaderMap) -> wreq::RequestBuilder {
    let origin = sends_origin(&method);
    let mut req = client.request(method, url).headers(headers).header("user-agent", crate::fingerprint::user_agent());
    if origin {
        req = req.header("origin", "https://discord.com");
    }
    // (On macOS RustCord says it is Safari, which writes these differently.)
    match wire {
        _ if cfg!(target_os = "macos") => req,
        Wire::Http1 => req.header("connection", "keep-alive"),
        Wire::Http2 => req.header("priority", "u=1, i"),
    }
}

/// `req` without a body. A write says that it is empty, as a browser's does
/// and as Discord wants it: over HTTP/1.1 the library leaves that out.
fn bodyless(req: wreq::RequestBuilder, method: &Method) -> wreq::RequestBuilder {
    if *method == Method::PUT || *method == Method::POST {
        req.header("content-length", "0")
    } else {
        req
    }
}

/// `req` with its JSON `body`, if it has one.
fn with_body(req: wreq::RequestBuilder, method: &Method, body: Option<&Value>) -> wreq::RequestBuilder {
    match body {
        Some(body) => req.json(body),
        None => bodyless(req, method),
    }
}

/// The page of Discord you have open, as its address on discord.com ("" until
/// there is one).
static PAGE: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

/// You went to another page: its address on discord.com, as web's client has
/// it ("/channels/@me", "/channels/{server}/{channel}"). A browser names the
/// open page with every request it makes for it (`Referer`).
pub fn set_page(path: String) {
    if let Ok(mut page) = PAGE.write() {
        *page = path;
    }
}

/// The `Referer` for a request made while `page` is open.
fn referer(page: &str) -> String {
    format!("https://discord.com{}", if page.is_empty() { "/channels/@me" } else { page })
}

/// The HTTP version of a request to discord.com. What differs between the two
/// is written differently as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wire {
    Http1,
    Http2,
}

/// What a request goes out on, and how it is written there.
pub(crate) type On = (wreq::Client, Wire);

/// What a refusal of Discord's edge is shown as.
const TURNED_AWAY: &str = "its network turned the request away";

/// Whether Discord's edge gave this answer, before Discord saw the request.
/// (Discord's own refusals are JSON with another code.) It means to: the same
/// request isn't sent again by itself, as in Discord's client.
fn the_edges(status: StatusCode, answer: &str) -> bool {
    const INTERNAL_NETWORK_ERROR: u64 = 40333;
    status == StatusCode::FORBIDDEN && !answer.is_empty() && serde_json::from_str::<Value>(answer).ok().is_none_or(|v| v["code"] == INTERNAL_NETWORK_ERROR)
}

/// The connection to discord.com: over HTTP/2, as every browser's is, until
/// Discord's edge turns that away; from then on over HTTP/1.1.
///
/// Cloudflare in front of Discord answered 403 "internal network error" (code
/// 40333) to everything over HTTP/2 from 2026-12-23 on, because the handshake
/// was one no current browser makes, and served the same handshake over
/// HTTP/1.1. It is a current one again (see `fingerprint::browser_emulation`),
/// but if that is refused one day too, RustCord goes on working.
pub(crate) struct Line {
    make: fn(Wire) -> wreq::Client,
    http2: wreq::Client,
    http1: OnceLock<wreq::Client>,
    /// HTTP/2 is turned away and HTTP/1.1 isn't.
    over_http1: AtomicBool,
    /// When a request was last turned away over both.
    over_neither: std::sync::Mutex<Option<Instant>>,
}

impl Line {
    fn new(make: fn(Wire) -> wreq::Client) -> Self {
        Self { make, http2: make(Wire::Http2), http1: OnceLock::new(), over_http1: AtomicBool::new(false), over_neither: Default::default() }
    }

    fn http1(&self) -> On {
        (self.http1.get_or_init(|| (self.make)(Wire::Http1)).clone(), Wire::Http1)
    }

    /// What the next request goes out on.
    pub(crate) fn now(&self) -> On {
        if self.over_http1.load(Relaxed) {
            self.http1()
        } else {
            (self.http2.clone(), Wire::Http2)
        }
    }

    /// Looks at the answer to a request sent on `wire`. If the edge turned it
    /// away over HTTP/2, before Discord saw it, this is what to send it on
    /// again. Only when that brings a better answer does everything else
    /// follow: a request can be turned away for what is in it, and HTTP/1.1
    /// is what no browser speaks to discord.com.
    pub(crate) fn turned_away(&self, wire: Wire, status: StatusCode, answer: &str) -> Option<On> {
        /// How long after both were turned away HTTP/2 is all that is tried.
        const PAUSE: Duration = Duration::from_secs(600);
        // (Nearly always.)
        if self.over_http1.load(Relaxed) && wire == Wire::Http1 || wire == Wire::Http2 && status != StatusCode::FORBIDDEN {
            return None;
        }
        let said = serde_json::from_str::<Value>(answer).ok();
        let edges = the_edges(status, answer);
        let mut over_neither = self.over_neither.lock().unwrap_or_else(|e| e.into_inner());
        match wire {
            Wire::Http2 if edges && over_neither.is_none_or(|at| at.elapsed() > PAUSE) => return Some(self.http1()),
            Wire::Http1 if edges => *over_neither = Some(Instant::now()),
            Wire::Http1 if (status.is_success() || said.is_some()) && !self.over_http1.swap(true, Relaxed) => {
                log::warn!("http: Discord's edge turns HTTP/2 away; using HTTP/1.1 until RustCord is started again");
            }
            _ => {}
        }
        None
    }
}

/// The line to discord.com: one for the whole run, as a browser tab has one.
/// Every session's requests and the login page's (see [`page_request`]) go
/// out on it, and with its cookies, which it keeps the way a browser does for
/// the site (see [`Cookies`]). So the login Discord hands out and the client
/// that uses it are one and the same (#153). The headers are added to each
/// request, because the identity is only complete once the login page has
/// said what it reports.
pub(crate) fn discord_line() -> &'static Arc<Line> {
    static LINE: LazyLock<Arc<Line>> = LazyLock::new(|| Arc::new(Line::new(|wire| browser_client(wire).cookie_provider(COOKIES.clone()).build().expect("failed to build HTTP client"))));
    &LINE
}

static COOKIES: LazyLock<Arc<Cookies>> = LazyLock::new(Default::default);

/// discord.com's cookies. Those with a date on them outlive the run: the two
/// IDs Discord knows a device by, for five years. Without them every start
/// looked like a new device that had come by a login.
#[derive(Default)]
struct Cookies {
    jar: Jar,
    /// Told what lasts whenever that changes.
    keep: OnceLock<fn(String)>,
}

impl Cookies {
    /// The ones that last, a line each as Discord set them.
    fn lasting(&self) -> String {
        self.jar.get_all().filter(|cookie| cookie.expires().is_some()).map(|cookie| cookie.to_string()).collect::<Vec<_>>().join("\n")
    }

    fn restore(&self, kept: &str) {
        for cookie in kept.lines() {
            self.jar.add(cookie, "https://discord.com/");
        }
    }
}

impl CookieStore for Cookies {
    fn set_cookies(&self, set: &mut dyn Iterator<Item = &wreq::header::HeaderValue>, uri: &wreq::Uri) {
        let before = self.lasting();
        self.jar.set_cookies(set, uri);
        let lasting = self.lasting();
        if let (true, Some(keep)) = (lasting != before, self.keep.get()) {
            keep(lasting);
        }
    }

    fn cookies(&self, uri: &wreq::Uri, version: wreq::Version) -> wreq::cookie::Cookies {
        self.jar.cookies(uri, version)
    }
}

/// Take back the cookies `keep` was told last, and tell it when they change.
/// Call before the first request.
pub fn keep_cookies(kept: &str, keep: fn(String)) {
    COOKIES.restore(kept);
    let _ = COOKIES.keep.set(keep);
}

/// A client that connects and writes its requests as the browser does.
pub(crate) fn browser_client(wire: Wire) -> wreq::ClientBuilder {
    let mut builder = wreq::Client::builder().emulation(crate::fingerprint::browser_emulation(wire));
    // (Safari's order isn't known.)
    if !cfg!(target_os = "macos") {
        builder = builder.orig_headers(crate::fingerprint::header_order(&crate::fingerprint::REQUEST_HEADER_ORDER));
    }
    if wire == Wire::Http1 {
        builder = builder.http1_only();
    }
    if let Some(store) = crate::trust::store() {
        builder = builder.tls_cert_store(store);
    }
    builder
        // (As before: a request that is redirected isn't followed.)
        .redirect(wreq::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        // An unused connection stays open for as long as Chrome keeps one.
        .pool_idle_timeout(Duration::from_secs(300))
}

/// A request Discord's login page makes to Discord's API (RustCord's login
/// page passes them on: see `login-handoff.js` in the app).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PageRequest {
    pub method: String,
    pub url: String,
    /// The headers the page set, in its order.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: Option<String>,
    /// The page's address (the `Referer` a browser sends with it).
    #[serde(default)]
    pub referrer: Option<String>,
}

/// Discord's answer to a [`PageRequest`], as the page reads it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PageAnswer {
    pub status: u16,
    #[serde(rename = "statusText")]
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    /// The body as text, or base64 when it isn't UTF-8.
    pub body: String,
    pub base64: bool,
}

/// The login a sign-in answer hands out, and what comes with it.
#[derive(Debug, Clone, PartialEq)]
pub struct PageLogin {
    pub token: String,
    /// The account's language, which its requests carry from then on.
    pub locale: Option<String>,
    /// What Discord wants done before the account is used normally (such as
    /// `update_password`): names only.
    pub required_actions: Vec<String>,
}

impl PageAnswer {
    /// The login in Discord's answer to the page's request to `url`, if it is
    /// a sign-in (password, 2FA, passkey, registration) and carries one. (A
    /// suspended account's answer, and a QR code's encrypted one, don't.)
    pub fn login(&self, url: &str) -> Option<PageLogin> {
        if !sign_in_route(url) || !(200..300).contains(&self.status) || self.base64 {
            return None;
        }
        let v = browser_json(&self.body)?;
        let token = v["token"].as_str().filter(|t| (16..=2048).contains(&t.len()) && !t.contains(char::is_whitespace))?;
        let names = v["required_actions"].as_array().into_iter().flatten().filter_map(Value::as_str);
        Some(PageLogin {
            token: token.to_string(),
            locale: v["user_settings"]["locale"].as_str().map(String::from),
            required_actions: names.filter(|a| a.len() <= 48 && a.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_')).map(String::from).collect(),
        })
    }

    /// Whether this refuses a sign-in until the account's password is
    /// changed: the login form's error is then
    /// `ACCOUNT_COMPROMISED_RESET_PASSWORD` rather than `INVALID_LOGIN`.
    pub fn wants_new_password(&self, url: &str) -> bool {
        if !sign_in_route(url) || !(400..500).contains(&self.status) || self.base64 {
            return false;
        }
        let Some(v) = browser_json(&self.body) else { return false };
        let fields = v["errors"].as_object().into_iter().flat_map(|e| e.values());
        let mut errors = fields.flat_map(|f| f["_errors"].as_array().into_iter().flatten());
        errors.any(|e| e["code"] == "ACCOUNT_COMPROMISED_RESET_PASSWORD")
    }

    /// The answer as the page may have it, when [`PageAnswer::login`] found
    /// no login in it: a login one carries anyway (a refusal, or one RustCord
    /// wouldn't take) is taken out, so the page never holds one. A body on a
    /// sign-in route that RustCord can't read reaches the page empty (its
    /// status stays): what it can't read, it can't check.
    pub fn for_page(mut self, url: &str) -> Self {
        if !sign_in_route(url) || self.body.trim().is_empty() {
            return self;
        }
        match (self.base64, browser_json(&self.body)) {
            (false, Some(Value::Object(mut fields))) => {
                if fields.remove("token").is_some() {
                    self.body = Value::Object(fields).to_string();
                }
            }
            (false, Some(_)) => {}
            _ => {
                self.body.clear();
                self.base64 = false;
            }
        }
        self
    }
}

/// A body as JSON, read as a browser reads it: a leading byte order mark
/// is skipped.
fn browser_json(body: &str) -> Option<Value> {
    serde_json::from_str(body.strip_prefix('\u{feff}').unwrap_or(body)).ok()
}

/// Discord's sign-in routes, whose answers can carry a login: password, 2FA,
/// passkey, one-time login, sign-up and the QR code's ticket.
fn sign_in_route(url: &str) -> bool {
    let Some(u) = api_url(url) else { return false };
    let route = u.path().strip_prefix("/api/v").unwrap_or("");
    let route = route.find('/').map_or("", |at| &route[at..]);
    route.starts_with("/auth/") || route.starts_with("/users/@me/remote-auth/login")
}

/// The biggest answer a page's request may get (Discord's experiments, the
/// biggest the login page asks for, are a few hundred KB).
const MAX_PAGE_ANSWER: usize = 8 << 20;

/// An address of Discord's API (`https://discord.com/api/v9/…`), and no other.
fn api_url(url: &str) -> Option<reqwest::Url> {
    let u = reqwest::Url::parse(url).ok()?;
    let version = u.path().strip_prefix("/api/v")?;
    let digits = version.find('/')?;
    let plain = u.scheme() == "https" && u.host_str() == Some("discord.com") && u.port().is_none() && u.username().is_empty() && u.password().is_none();
    (plain && digits > 0 && version[..digits].bytes().all(|b| b.is_ascii_digit())).then_some(u)
}

/// Whether a page's header goes along: not those a browser sets itself (the
/// forbidden header names: the user agent, cookies, the connection's own,
/// `Sec-*`), nor the client's identity, which is RustCord's own here as on
/// every other request.
fn page_may_set(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let browsers = matches!(
        n.as_str(),
        "host" | "connection" | "content-length" | "cookie" | "cookie2" | "user-agent" | "origin" | "referer" | "accept-encoding" | "accept-language" | "accept-charset" | "te" | "trailer"
            | "transfer-encoding" | "upgrade" | "via" | "keep-alive" | "expect" | "date" | "dnt" | "priority" | "access-control-request-headers" | "access-control-request-method"
    );
    let overrides = matches!(n.as_str(), "x-http-method-override" | "x-http-method" | "x-method-override");
    !(browsers || overrides || n.starts_with("sec-") || n.starts_with("proxy-") || n == "x-super-properties")
}

/// The headers a page's request goes out with: the identity's, the page's
/// own on top (its language and time zone are the ones RustCord reports
/// anyway; the rest is what the request is about: the login form's
/// fingerprint, a captcha's answer, the content type), the page as referer,
/// and the content type a browser gives a text body.
fn page_headers(req: &PageRequest, mut headers: reqwest::header::HeaderMap) -> reqwest::header::HeaderMap {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, REFERER};
    if let Some(page) = req.referrer.as_deref().filter(|r| r.starts_with("https://discord.com/")) {
        if let Ok(v) = HeaderValue::from_str(page) {
            headers.insert(REFERER, v);
        }
    }
    let mut own = HeaderMap::new();
    for (name, value) in req.headers.iter().filter(|(n, _)| page_may_set(n)) {
        if let (Ok(n), Ok(v)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) {
            own.append(n, v);
        }
    }
    for name in own.keys() {
        headers.remove(name);
    }
    if req.body.is_some() && !own.contains_key(CONTENT_TYPE) {
        own.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain;charset=UTF-8"));
    }
    for (name, value) in own.iter() {
        headers.append(name.clone(), value.clone());
    }
    headers
}

/// Make a request of RustCord's login page (Discord's own page) from
/// RustCord's own connection, as RustCord, and give the page Discord's
/// answer as it came.
///
/// Discord watches which client uses a login once it exists. A login the
/// page's browser engine made and RustCord's client used a second later is
/// a login changing hands: another TLS handshake, other cookies, and another
/// browser in its properties (the page's code names its engine by its client
/// hints and vendor: "Edge" in WebView2, "Safari" in WebKitGTK, where RustCord
/// says Chrome). Discord ended such logins moments after they started
/// (#153). Made here, a login is RustCord's from its first request: one
/// connection, one set of cookies and one identity sign in and then use it,
/// as in a browser tab. Nothing is retried or paced: the page does that, as
/// it would in a browser. The page never has a login to send (the one it
/// signs in with goes to RustCord), so a request carrying one is refused.
pub async fn page_request(req: &PageRequest) -> Result<PageAnswer> {
    let url = api_url(&req.url).ok_or_else(|| anyhow!("not an address of Discord's API"))?;
    let method = Method::from_bytes(req.method.to_ascii_uppercase().as_bytes())?;
    if !matches!(method, Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::PATCH | Method::DELETE | Method::OPTIONS) {
        return Err(anyhow!("a page can't send {method}"));
    }
    if req.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization")) {
        return Err(anyhow!("the page sent a login of its own"));
    }
    let _connection = connection().await;
    let mut on = discord_line().now();
    loop {
        let answer = page_request_once(req, &method, &url, &on).await?;
        match StatusCode::from_u16(answer.status).ok().and_then(|status| discord_line().turned_away(on.1, status, &answer.body)) {
            Some(other) => on = other,
            None => return Ok(answer),
        }
    }
}

async fn page_request_once(req: &PageRequest, method: &Method, url: &reqwest::Url, on: &On) -> Result<PageAnswer> {
    let path = url.path();
    let mut trace = Sent::start(method, &path_shape(path), Duration::ZERO);
    let started = Instant::now();
    let builder = identified(on, method.clone(), url.as_str(), page_headers(req, discord_headers()));
    let builder = match req.body.as_ref().filter(|body| !body.is_empty()) {
        Some(body) => builder.body(body.clone()),
        None => bodyless(builder, method),
    };
    let resp = match builder.send().await {
        Ok(r) => r,
        Err(e) => {
            let e = api_error(e);
            Sent::done(&mut trace, None, 0, Some(e.clone()));
            log::info!("login page: {method} {} couldn't reach Discord ({e})", path_shape(path));
            return Err(anyhow!("couldn't reach Discord ({e})"));
        }
    };
    let status = resp.status();
    // Over HTTP/2 there is no reason phrase, and a browser's statusText is "".
    let status_text = if resp.version() == reqwest::Version::HTTP_2 { "" } else { status.canonical_reason().unwrap_or("") };
    let headers = resp
        .headers()
        .iter()
        // (A page never sees the cookies an answer sets, and it gets the body
        // unpacked already.)
        .filter(|(name, _)| !matches!(name.as_str(), "set-cookie" | "set-cookie2" | "content-encoding" | "content-length" | "transfer-encoding"))
        .filter_map(|(name, value)| value.to_str().ok().map(|v| (name.as_str().to_string(), v.to_string())))
        .collect();
    let mut bytes = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
        let problem = match chunk {
            Ok(c) if bytes.len() + c.len() <= MAX_PAGE_ANSWER => {
                bytes.extend_from_slice(&c);
                continue;
            }
            Ok(_) => format!("over {} MB", MAX_PAGE_ANSWER >> 20),
            Err(e) => api_error(e),
        };
        Sent::done(&mut trace, Some(status.as_u16()), bytes.len(), Some(problem.clone()));
        log::info!("login page: {method} {}: couldn't read Discord's answer ({problem})", path_shape(path));
        return Err(anyhow!("couldn't read Discord's answer ({problem})"));
    }
    Sent::done(&mut trace, Some(status.as_u16()), bytes.len(), None);
    log::info!("login page: {method} {} answered {} ({} ms)", path_shape(path), status.as_u16(), started.elapsed().as_millis());
    let (body, base64) = match String::from_utf8(bytes) {
        Ok(text) => (text, false),
        Err(e) => {
            use base64::Engine;
            (base64::engine::general_purpose::STANDARD.encode(e.as_bytes()), true)
        }
    };
    Ok(PageAnswer { status: status.as_u16(), status_text: status_text.to_string(), headers, body, base64 })
}

impl Http {
    pub fn new(token: Option<String>) -> Self {
        let plain = crate::trust::client()
            .user_agent(concat!("DiscordObsidian/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(60))
            .redirect(https_only_redirects())
            .build()
            .expect("failed to build HTTP client");
        Self { base: API_BASE.into(), line: discord_line().clone(), plain, token: std::sync::Arc::new(std::sync::RwLock::new(token)), login: Default::default(), limits: Default::default(), spotify: Default::default() }
    }

    /// A client of a Discord on this PC.
    #[cfg(test)]
    pub(crate) fn at(base: String, token: &str) -> Self {
        let line = Line::new(|wire| browser_client(wire).no_proxy().build().unwrap());
        Self { base: base.into(), line: Arc::new(line), ..Self::new(Some(token.into())) }
    }

    /// The client of a session whose gateway is about to connect. As on
    /// Discord's website, nothing is asked of the API before its READY, which
    /// may bring a new login token too: a request made sooner (the chat that
    /// was open last time is on screen at once) goes out with it. A gateway
    /// that can't be reached holds them up for [`READY_WITHIN`] at most.
    pub fn for_session(token: String) -> Self {
        let http = Self::new(Some(token));
        http.login.waiting.store(true, std::sync::atomic::Ordering::SeqCst);
        http
    }

    /// Wait for READY, where that is wanted (see [`Http::for_session`]).
    async fn until_ready(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if !self.login.waiting.load(SeqCst) {
            return;
        }
        let ready = self.login.ready.notified();
        tokio::pin!(ready);
        // (Listening before the second look: a READY in between isn't missed.)
        ready.as_mut().enable();
        if self.login.waiting.load(SeqCst) && tokio::time::timeout(READY_WITHIN, ready).await.is_err() {
            log::info!("http: no READY within {} s; requests go out without it", READY_WITHIN.as_secs());
            self.stop_waiting();
        }
    }

    /// Requests don't wait for READY any more (see [`Http::for_session`]).
    pub fn stop_waiting(&self) {
        if self.login.waiting.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.login.ready.notify_waiters();
        }
    }

    /// Discord replaced the login token (see the gateway's `TokenRefreshed`):
    /// this client and every copy of it send the new one from now on.
    pub fn set_token(&self, token: String) {
        *self.token.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(token);
    }

    fn token(&self) -> Option<String> {
        self.token.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The gateway session went up (READY, RESUMED) or down. Only a refusal
    /// of a request sent while it was up counts: until READY, a 401 can just
    /// mean Discord has retired the token READY is bringing a new one for.
    pub fn set_session_live(&self, live: bool) {
        self.login.live.store(live, std::sync::atomic::Ordering::Relaxed);
        if live {
            self.stop_waiting();
        }
    }

    /// The gateway refused the login: this client sends nothing more with it,
    /// and what still waited for READY fails at once.
    pub fn login_over(&self) {
        self.login.refused.store(true, std::sync::atomic::Ordering::Relaxed);
        self.stop_waiting();
    }

    /// `f` runs once, when Discord refuses this client's login.
    pub fn on_login_refused(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.login.on_refused.set(Box::new(f));
    }

    /// `f` shows the person what Discord wants before it takes a request, and
    /// the request waits for that (see [`crate::checks`]). Without it, it is
    /// refused like any other.
    pub fn on_check(&self, f: impl Fn(News) + Send + Sync + 'static) {
        let _ = self.login.checks.set(Box::new(f));
    }

    pub(crate) fn checks(&self) -> Option<&(dyn Fn(News) + Send + Sync)> {
        self.login.checks.get().map(Box::as_ref)
    }

    /// Discord refused the login on a request (a plain 401): it has ended
    /// the session, as it does after a logout elsewhere or a password
    /// change. Discord web takes such a 401 the same way (its gateway closes
    /// as on 4004). From then on this client sends nothing more with it:
    /// requests fail at once, the way Discord would have answered them.
    pub fn login_refused(&self) -> bool {
        self.login.refused.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The `Authorization` value for a request about to be sent, and whether
    /// the session was live then (see [`Http::set_session_live`]).
    fn authorization(&self) -> Result<(Option<String>, bool)> {
        if self.login_refused() {
            return Err(ApiError { status: 401, code: Some(0), message: "401: Unauthorized".into(), retry_after: None, answer: Default::default() }.into());
        }
        Ok((self.token(), self.login.live.load(std::sync::atomic::Ordering::Relaxed)))
    }

    /// A request sent with `sent` (while the session was `live`) got Discord's
    /// "401: Unauthorized". The login is over if it is still the one in use.
    fn refused_with(&self, sent: Option<&str>, live: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        if !live || sent.is_none() || self.token().as_deref() != sent {
            return;
        }
        if !self.login.refused.swap(true, Relaxed) {
            log::warn!("http: Discord no longer takes this login; nothing more is sent with it");
            guard::log_trail();
            if let Some(f) = self.login.on_refused.get() {
                f();
            }
        }
    }

    /// Client for non-Discord requests (themes, CDN files). Sends no token
    /// and none of the Discord headers: the only client that may be pointed
    /// at an address that came from someone else.
    pub fn plain_client(&self) -> &reqwest::Client {
        &self.plain
    }

    /// A request to Discord's API, with the web client's headers and those a
    /// browser adds for it.
    fn discord_request(&self, on: &On, method: Method, url: &str) -> wreq::RequestBuilder {
        identified(on, method, url, discord_headers())
    }

    pub async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.request_with(method, path, body, &[]).await
    }

    /// `request` with extra headers.
    pub async fn request_with(&self, method: Method, path: &str, body: Option<Value>, extra: &[(&'static str, String)]) -> Result<Value> {
        self.send_json(method, path, body, extra, Duration::ZERO).await
    }

    /// The request behind `request_with`; `held` is how long the caller
    /// already waited before it (history pacing), for the Request Log.
    async fn send_json(&self, method: Method, path: &str, body: Option<Value>, extra: &[(&'static str, String)], held: Duration) -> Result<Value> {
        let asked = Instant::now();
        self.until_ready().await;
        let mut held = held + asked.elapsed();
        let (body, place) = posted_in_chat(&method, path, body);
        let place = place.filter(|_| !extra.iter().any(|(name, _)| *name == CONTEXT)).map(context_header);
        guard::note(&method, path, body.as_ref());
        let mut passing = Passing::new(self, Request { method, path: path.into(), body }, extra.iter().cloned().chain(place).collect());
        loop {
            let answer = self.send_json_once(&passing.request, &passing.headers, std::mem::take(&mut held)).await;
            if let Some(answer) = passing.passed(answer).await {
                return answer;
            }
        }
    }

    async fn send_json_once(&self, Request { method, path, body }: &Request, extra: &[(&'static str, String)], mut held: Duration) -> Result<Value> {
        let url = format!("{}{path}", self.base);
        let route = ratelimit::route_key(method, path);
        let mut unreached = 0;
        let mut on = self.line.now();
        for attempt in 0..5 {
            let waiting = Instant::now();
            let connection = turn(&self.limits, &route).await?;
            let (token, live) = self.authorization()?;
            let mut trace = Sent::start(method, path, held + waiting.elapsed());
            held = Duration::ZERO;
            let mut req = self.discord_request(&on, method.clone(), &url);
            if let Some(token) = &token {
                req = req.header("Authorization", token);
            }
            for (name, value) in extra {
                req = req.header(*name, value);
            }
            // (Discord's client counts its tries that got no answer.)
            if unreached > 0 {
                req = req.header("X-Failed-Requests", unreached.to_string());
            }
            let sent = Instant::now();
            let resp = match with_body(req, method, body.as_ref()).send().await {
                Ok(r) => r,
                // Connection hiccup: retry reads once or twice, report writes.
                Err(e) if *method == Method::GET && attempt < 2 => {
                    let e = api_error(e);
                    Sent::done(&mut trace, None, 0, Some(e.clone()));
                    log::warn!("GET {} failed ({e}), retrying", path_shape(path));
                    unreached += 1;
                    drop(connection);
                    tokio::time::sleep(Duration::from_millis(500 * (attempt as u64 + 1))).await;
                    continue;
                }
                Err(e) => {
                    let e = api_error(e);
                    Sent::done(&mut trace, None, 0, Some(e.clone()));
                    return Err(anyhow!("couldn't reach Discord ({e})"));
                }
            };
            let status = resp.status();
            note_http_version(resp.version());
            if status == StatusCode::TOO_MANY_REQUESTS {
                let limited = rate_limited(&self.limits, &route, resp).await;
                Sent::done(&mut trace, Some(429), 0, Some(limited.as_ref().map_or_else(ToString::to_string, Clone::clone)));
                limited?;
                continue;
            }
            self.limits.update(&route, resp.headers());
            if status == StatusCode::NO_CONTENT {
                Sent::done(&mut trace, Some(204), 0, None);
                self.line.turned_away(on.1, status, "");
                return Ok(Value::Null);
            }

            let text = match resp.text().await {
                Ok(t) => t,
                Err(e) => {
                    let e = api_error(e);
                    Sent::done(&mut trace, Some(status.as_u16()), 0, Some(e.clone()));
                    return Err(anyhow!("couldn't read Discord's answer ({e})"));
                }
            };
            Sent::done(&mut trace, Some(status.as_u16()), text.len(), None);
            if let Some(other) = self.line.turned_away(on.1, status, &text) {
                on = other;
                continue;
            }
            // (So that the log of somebody it happens to says it.)
            if the_edges(status, &text) {
                log::warn!("{method} {}: Discord's network turned it away", path_shape(path));
            }
            if !status.is_success() {
                let refusal = ApiError::refusal(status, text);
                if status == StatusCode::UNAUTHORIZED && Wanted::read(401, &refusal.answer).is_none() {
                    note_unauthorized(method, path, &refusal.message, sent);
                }
                if is_dead_login(status, refusal.code) {
                    self.refused_with(token.as_deref(), live);
                }
                return Err(refusal.into());
            }
            return Ok(if text.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&text)?
            });
        }
        Err(anyhow!("rate limited too many times on {}", path_shape(path)))
    }

    /// A multipart form POST (sticker and soundboard uploads): text `fields`
    /// plus one file part named `file`.
    pub async fn upload_form(&self, path: &str, fields: &[(String, String)], file: (String, Vec<u8>, String)) -> Result<Value> {
        self.until_ready().await;
        guard::note(&Method::POST, path, None);
        let mut passing = Passing::new(self, Request { method: Method::POST, path: path.into(), body: None }, Vec::new());
        loop {
            let answer = self.upload_form_once(path, fields, &file, &passing.headers).await;
            if let Some(answer) = passing.passed(answer).await {
                return answer;
            }
        }
    }

    async fn upload_form_once(&self, path: &str, fields: &[(String, String)], file: &(String, Vec<u8>, String), extra: &[(&'static str, String)]) -> Result<Value> {
        use wreq::multipart::{Form, Part};
        let url = format!("{}{path}", self.base);
        let route = ratelimit::route_key(&Method::POST, path);
        let mut on = self.line.now();
        for _ in 0..3 {
            let waiting = Instant::now();
            let _connection = turn(&self.limits, &route).await?;
            let mut trace = Sent::start(&Method::POST, path, waiting.elapsed());
            let mut form = Form::new();
            for (k, v) in fields {
                form = form.text(k.clone(), v.clone());
            }
            let (name, bytes, mime) = file;
            form = form.part("file", Part::bytes(bytes.clone()).file_name(name.clone()).mime_str(mime)?);
            let (token, live) = self.authorization()?;
            let mut req = self.discord_request(&on, Method::POST, &url).multipart(form).timeout(Duration::from_secs(120));
            if let Some(token) = &token {
                req = req.header("Authorization", token);
            }
            for (name, value) in extra {
                req = req.header(*name, value);
            }
            let (status, text) = match answer(&self.limits, req, &route, &mut trace).await? {
                Some(answer) => answer,
                None => continue,
            };
            if let Some(other) = self.line.turned_away(on.1, status, &text) {
                on = other;
                continue;
            }
            if !status.is_success() {
                let refusal = ApiError::refusal(status, text);
                if is_dead_login(status, refusal.code) {
                    self.refused_with(token.as_deref(), live);
                }
                return Err(refusal.into());
            }
            return Ok(if text.is_empty() { Value::Null } else { serde_json::from_str(&text)? });
        }
        Err(anyhow!("rate limited too many times while uploading"))
    }

    /// One request, no retries, answered whatever the status: (status, body).
    /// It isn't sent if its route is held for long: Discord's answer is known
    /// then.
    pub async fn request_raw(&self, method: Method, path: &str, body: Option<Value>, extra: &[(&'static str, String)]) -> Result<(u16, Value)> {
        match self.limits.acquire(&ratelimit::route_key(&method, path)).await {
            Ok(()) => self.send_raw(method, path, body, extra).await,
            Err(wait) => Ok(too_soon(wait)),
        }
    }

    /// The request behind [`Http::request_raw`], for callers whose turn it is.
    async fn send_raw(&self, method: Method, path: &str, body: Option<Value>, extra: &[(&'static str, String)]) -> Result<(u16, Value)> {
        self.until_ready().await;
        guard::note(&method, path, body.as_ref());
        let mut passing = Passing::new(self, Request { method, path: path.into(), body }, extra.to_vec());
        loop {
            let (status, answer) = self.send_raw_once(&passing.request, &passing.headers).await?;
            match passing.after(status, &answer).await {
                Next::Done => return Ok((status, answer)),
                Next::Again => {}
                Next::GivenUp(e) => return Err(e.into()),
            }
            // (Its first turn is long over.)
            if let Err(wait) = self.limits.acquire(&ratelimit::route_key(&passing.request.method, &passing.request.path)).await {
                return Ok(too_soon(wait));
            }
        }
    }

    /// [`Http::request_raw`] for a request of Discord's checks themselves.
    pub(crate) async fn request_once(&self, request: &Request, extra: &[(&'static str, String)]) -> Result<(u16, Value)> {
        match self.limits.acquire(&ratelimit::route_key(&request.method, &request.path)).await {
            Ok(()) => self.send_raw_once(request, extra).await,
            Err(wait) => Ok(too_soon(wait)),
        }
    }

    async fn send_raw_once(&self, Request { method, path, body }: &Request, extra: &[(&'static str, String)]) -> Result<(u16, Value)> {
        let (token, live) = self.authorization()?;
        let url = format!("{}{path}", self.base);
        let route = ratelimit::route_key(method, path);
        let _connection = connection().await;
        let mut on = self.line.now();
        loop {
            let mut req = self.discord_request(&on, method.clone(), &url);
            if let Some(token) = &token {
                req = req.header("Authorization", token);
            }
            for (name, value) in extra {
                req = req.header(*name, value);
            }
            let req = with_body(req, method, body.as_ref());
            let stopped = self.limits.stopped(&route);
            if !stopped.is_zero() {
                return Ok(too_soon(stopped));
            }
            let mut trace = Sent::start(method, path, Duration::ZERO);
            let Some((status, text)) = answer(&self.limits, req, &route, &mut trace).await? else {
                return Ok(too_soon(self.limits.held(&route)));
            };
            if let Some(other) = self.line.turned_away(on.1, status, &text) {
                on = other;
                continue;
            }
            let body = serde_json::from_str(&text).unwrap_or(Value::Null);
            if is_dead_login(status, body["code"].as_u64()) {
                self.refused_with(token.as_deref(), live);
            }
            return Ok((status.as_u16(), body));
        }
    }

    /// What an error body says, with the fields it complains about.
    pub fn error_message(body: &Value) -> String {
        let mut message = body.get("message").and_then(Value::as_str).unwrap_or("Discord refused that.").to_string();
        let fields = form_errors(&body["errors"], "");
        if !fields.is_empty() {
            message = format!("{message} ({})", fields.join("; "));
        }
        message
    }

    pub async fn current_user(&self) -> Result<User> {
        Ok(serde_json::from_value(
            self.request(Method::GET, "/users/@me", None).await?,
        )?)
    }

    /// Newest-first page of messages, like the API returns. Older pages
    /// (`before`) wait their turn (see `ratelimit::history_page`).
    pub async fn messages(&self, channel: Id, before: Option<Id>, limit: u8) -> Result<Vec<Message>> {
        let held = match before {
            Some(_) => ratelimit::history_page().await,
            None => Duration::ZERO,
        };
        message_page(&self.send_json(Method::GET, &messages_path(channel, before, None, None, limit), None, &[], held).await?)
    }

    /// A page of messages after `after` (newer than the history a jump
    /// loaded), paced like history.
    pub async fn messages_after(&self, channel: Id, after: Id, limit: u8) -> Result<Vec<Message>> {
        let held = ratelimit::history_page().await;
        message_page(&self.send_json(Method::GET, &messages_path(channel, None, Some(after), None, limit), None, &[], held).await?)
    }

    /// A page of messages around `around` (a jump, and the Inbox's unread
    /// previews, which Discord web loads around your last read message),
    /// paced like history.
    pub async fn messages_around(&self, channel: Id, around: Id, limit: u8) -> Result<Value> {
        let held = ratelimit::history_page().await;
        self.send_json(Method::GET, &messages_path(channel, None, None, Some(around), limit), None, &[], held).await
    }

    pub async fn send_message(&self, msg: &OutgoingMessage) -> Result<Message> {
        let body = serde_json::to_value(msg)?;
        let path = format!("/channels/{}/messages", msg.channel_id);
        // Files go the way the official client sends them: straight to
        // Discord's storage, then the message names them.
        if !msg.uploads.is_empty() {
            return self.send_with_stored_files(&path, body, msg).await;
        }
        let extra: Vec<_> = msg.location.map(context_header).into_iter().collect();
        sent_message(&self.request_with(Method::POST, &path, Some(body), &extra).await?)
    }

    /// `url` as it can be fetched now. Discord's attachment links are signed
    /// and expire (`ex=`, a hex Unix time, about a day out); one past it, or
    /// an old unsigned one, is renewed with `POST /attachments/refresh-urls`
    /// as Discord's client does. Anything else, or a failed renewal, is
    /// returned as it was.
    pub async fn fresh_attachment_url(&self, url: &str) -> String {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if !attachment_link_expired(url, now) {
            return url.to_string();
        }
        match self.request(Method::POST, "/attachments/refresh-urls", Some(json!({ "attachment_urls": [url] }))).await {
            Ok(v) => match v["refreshed_urls"][0]["refreshed"].as_str().filter(|u| u.starts_with("https://")) {
                Some(fresh) => fresh.to_string(),
                None => url.to_string(),
            },
            Err(e) => {
                log::warn!("http: couldn't renew an attachment link: {e:#}");
                url.to_string()
            }
        }
    }

    /// Download an attachment to `path` (a file card's Download): streamed
    /// into `<name>.part` beside it, never all in memory, and renamed once
    /// whole, so a failed download leaves no half file under the real name.
    /// Returns the bytes written.
    pub async fn download_to(&self, url: &str, path: &std::path::Path) -> Result<u64> {
        use tokio::io::AsyncWriteExt;
        let url = self.fresh_attachment_url(url).await;
        let sent = Instant::now();
        // (Hours, not the plain client's minute: a big file on a slow line.)
        let mut resp = self.plain.get(&url).timeout(Duration::from_secs(6 * 3600)).send().await.map_err(|e| anyhow!(net_error(e)))?;
        if !resp.status().is_success() {
            reqlog::record_media("GET", &url, sent, Some(resp.status().as_u16()), 0, None);
            return Err(anyhow!("the server answered {}", resp.status().as_u16()));
        }
        let mut part = path.as_os_str().to_owned();
        part.push(".part");
        let part = std::path::PathBuf::from(part);
        let mut file = tokio::fs::File::create(&part).await?;
        let mut total = 0u64;
        let written = async {
            while let Some(chunk) = resp.chunk().await.map_err(|e| anyhow!(net_error(e)))? {
                file.write_all(&chunk).await?;
                total += chunk.len() as u64;
            }
            file.flush().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop(file);
        reqlog::record_media("GET", &url, sent, Some(200), total, written.as_ref().err().map(|e| format!("{e:#}")));
        if let Err(e) = written {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
        tokio::fs::rename(&part, path).await?;
        Ok(total)
    }

    /// Send a message whose files go to Discord's storage first.
    async fn send_with_stored_files(&self, path: &str, mut payload: Value, msg: &OutgoingMessage) -> Result<Message> {
        payload["attachments"] = Value::Array(self.store_files(msg.channel_id, &msg.uploads, msg.voice.as_ref()).await?);
        let extra: Vec<_> = msg.location.map(context_header).into_iter().collect();
        let message = self.request_with(Method::POST, path, Some(payload), &extra).await?;
        if msg.voice.is_some() {
            log_voice_message(&message);
        }
        sent_message(&message)
    }

    /// Hand a message to Discord's scheduler, to be sent at `at` (an ISO time).
    pub async fn schedule_message(&self, msg: &OutgoingMessage, at: &str) -> Result<Value> {
        let files = if msg.uploads.is_empty() { Vec::new() } else { self.store_files(msg.channel_id, &msg.uploads, None).await? };
        self.request(Method::POST, "/users/@me/scheduled-messages", Some(scheduled_body(msg, at, files)?)).await
    }

    /// Ask for an upload address per file (`/attachments`, one request each,
    /// as web's client asks) and PUT each file there: the `attachments`
    /// entries naming the stored files, in order (ids "0", "1", …), for a
    /// message or a bot form. Discord checks the sizes against this account's
    /// limit in this channel when it hands out the addresses, before any file
    /// is sent. `voice`: the first file is a voice message's recording.
    pub async fn store_files(&self, channel: Id, uploads: &[Upload], voice: Option<&VoiceMessageMeta>) -> Result<Vec<Value>> {
        let mut sizes = Vec::with_capacity(uploads.len());
        for u in uploads {
            sizes.push(match &u.data {
                UploadData::Memory(b) => b.len() as u64,
                UploadData::Disk(p) => std::fs::metadata(p).map_err(|e| anyhow!("couldn't read {}: {e}", u.filename))?.len(),
                UploadData::Temporary(f) => std::fs::metadata(f.path()).map_err(|e| anyhow!("couldn't read {}: {e}", u.filename))?.len(),
            });
        }
        let mut slots = Vec::with_capacity(uploads.len());
        for (u, size) in uploads.iter().zip(&sizes) {
            let slot = match self.request(Method::POST, &format!("/channels/{channel}/attachments"), Some(json!({ "files": [upload_request(u, *size)] }))).await {
                Ok(v) => v["attachments"][0].clone(),
                Err(e) if ApiError::code_of(&e) == Some(FILE_TOO_LARGE) => {
                    let said = e.downcast_ref::<ApiError>().map(|a| a.message.clone()).unwrap_or_default();
                    return Err(anyhow!("Discord won't take a file this big from you here ({said})"));
                }
                Err(e) => return Err(e),
            };
            if slot.is_null() {
                return Err(anyhow!("Discord didn't accept the upload"));
            }
            slots.push(slot);
        }
        let mut attachments = Vec::new();
        for (i, ((u, slot), size)) in uploads.iter().zip(&slots).zip(&sizes).enumerate() {
            let (Some(url), Some(stored)) = (slot["upload_url"].as_str(), slot["upload_filename"].as_str()) else {
                return Err(anyhow!("Discord didn't say where to upload {}", u.filename));
            };
            if !url.starts_with("https://") {
                return Err(anyhow!("Discord's upload address for {} isn't secure (https)", u.filename));
            }
            // (No token: this goes to the storage service, not to Discord's API.
            // The address is a signed link, so it stays out of the error.)
            let sent = Instant::now();
            // The file is streamed (never all in memory); the length is the
            // size Discord was told, so the storage service knows when it's done.
            let body = match &u.data {
                UploadData::Memory(b) => reqwest::Body::from(bytes::Bytes::from_owner(b.clone())),
                UploadData::Disk(p) => file_body(p.clone(), *size),
                UploadData::Temporary(f) => file_body(f.path().to_path_buf(), *size),
            };
            let resp = self
                .plain
                .put(url)
                .header("Content-Type", "application/octet-stream")
                .header("Content-Length", size.to_string())
                .body(body)
                .timeout(Duration::from_secs(1800))
                .send()
                .await;
            let resp = match resp {
                Ok(r) => r,
                Err(e) => {
                    let e = net_error(e);
                    reqlog::record_media("PUT", url, sent, None, 0, Some(e.clone()));
                    return Err(anyhow!("uploading {} failed ({e})", u.filename));
                }
            };
            reqlog::record_media("PUT", url, sent, Some(resp.status().as_u16()), 0, Some(format!("{:.1} MB sent", *size as f64 / 1_048_576.0)));
            log::info!("upload {}/{}: storage answered {} ({size} bytes)", i + 1, uploads.len(), resp.status().as_u16());
            if !resp.status().is_success() {
                return Err(anyhow!("uploading {} failed ({})", u.filename, resp.status().as_u16()));
            }
            attachments.push(stored_attachment(i, u, stored, voice.filter(|_| i == 0)));
        }
        Ok(attachments)
    }

    pub async fn user_profile(&self, user: Id, guild: Option<Id>, ask: ProfileAsk) -> Result<UserProfile> {
        let v = self.request(Method::GET, &ask.path(user, guild), None).await?;
        // Once per run: which profile sections Discord sends (names only).
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let keys = |o: &Value| o.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>().join(",")).unwrap_or_default();
            log::debug!("profile sections: [{}] user_profile: [{}]", keys(&v), keys(&v["user_profile"]));
        }
        Ok(serde_json::from_value(v)?)
    }

    /// Open (or fetch) the DM channel with a user, with the context web's
    /// `openPrivateChannel` sends from a profile or the friends list: one that
    /// names no location. Returns the channel object.
    pub async fn open_dm(&self, user: Id) -> Result<Value> {
        self.request_with(Method::POST, "/users/@me/channels", Some(json!({ "recipients": [user] })), &[context(&[])]).await
    }

    /// The same without going there, to send something in it: web's
    /// `ensurePrivateChannel`, which sends no context.
    pub async fn ensure_dm(&self, user: Id) -> Result<Value> {
        self.request(Method::POST, "/users/@me/channels", Some(json!({ "recipients": [user] }))).await
    }

    /// A page of pinned messages, newest pin first, as Discord web asks for
    /// them: 25 at a time (`/messages/pins`, `{items: [{message, pinned_at}],
    /// has_more}`), the next page `before` the last one's `pinned_at`.
    pub async fn pins(&self, channel: Id, before: Option<&str>) -> Result<PinsPage> {
        let mut path = format!("/channels/{channel}/messages/pins?limit=25");
        if let Some(b) = before {
            path.push_str("&before=");
            path.push_str(&js_iso(b).replace(':', "%3A"));
        }
        let page = self.request(Method::GET, &path, None).await?;
        let items = page["items"].as_array().map(Vec::as_slice).unwrap_or_default();
        Ok(PinsPage {
            messages: items.iter().filter_map(|i| read(&i["message"])).collect(),
            last_pinned_at: items.last().and_then(|i| i["pinned_at"].as_str()).map(str::to_string),
            has_more: page["has_more"].as_bool().unwrap_or(false),
        })
    }

    /// You've seen `channel`'s pins: its "new pins" mark goes, everywhere.
    pub async fn ack_pins(&self, channel: Id) -> Result<()> {
        self.request(Method::POST, &format!("/channels/{channel}/pins/ack"), None).await?;
        Ok(())
    }

    /// Edit a channel (name, topic, slowmode, NSFW…).
    pub async fn edit_channel(&self, channel: Id, patch: Value) -> Result<()> {
        self.request(Method::PATCH, &format!("/channels/{channel}"), Some(patch)).await?;
        Ok(())
    }

    pub async fn delete_channel(&self, channel: Id) -> Result<()> {
        self.request(Method::DELETE, &format!("/channels/{channel}"), None).await?;
        Ok(())
    }

    /// Close a DM or leave a group DM (`silent`: suppress the leave system message).
    pub async fn leave_group(&self, channel: Id, silent: bool) -> Result<()> {
        self.request(Method::DELETE, &leave_group_path(channel, silent), None).await?;
        Ok(())
    }

    /// Create a channel or category (`kind` 0 text, 2 voice, 4 category).
    pub async fn create_channel(&self, guild: Id, body: Value) -> Result<Value> {
        self.request(Method::POST, &format!("/guilds/{guild}/channels"), Some(body)).await
    }

    /// A new invite to `channel`, as `invite` asks for it. `location`: where
    /// in the client that was, as web's client names it (see
    /// [`context_header`]).
    pub async fn create_invite(&self, channel: Id, invite: InviteRequest, location: &str) -> Result<String> {
        let v = self.request_with(Method::POST, &format!("/channels/{channel}/invites"), Some(invite.body()), &[context_header(location)]).await?;
        v["code"].as_str().map(|c| format!("https://discord.gg/{c}")).ok_or_else(|| anyhow!("Discord didn't return an invite code"))
    }

    /// Accept (`true`) or ignore a message request.
    pub async fn answer_message_request(&self, channel: Id, accept: bool) -> Result<()> {
        let path = format!("/channels/{channel}/recipients/@me");
        if accept {
            self.request(Method::PUT, &path, Some(json!({ "consent_status": 2 }))).await?;
        } else {
            self.request(Method::DELETE, &path, None).await?;
        }
        Ok(())
    }

    /// The message that started each request (up to 25 channels).
    pub async fn message_request_previews(&self, channels: &[Id]) -> Result<Vec<(Id, Message)>> {
        let q: Vec<String> = channels.iter().take(25).map(|c| format!("channel_ids={c}")).collect();
        let v = self.request(Method::GET, &format!("/users/@me/message-requests/supplemental-data?{}", q.join("&")), None).await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| Some((Id::from_value(&e["channel_id"])?, serde_json::from_value(e["message_preview"].clone()).ok()?)))
            .collect())
    }

    /// Add Friend by username, with the optional note Discord web sends
    /// (left out when there's none, as web leaves it).
    pub async fn send_friend_request(&self, username: &str, note: Option<&str>) -> Result<()> {
        let mut body = json!({ "username": username, "discriminator": null });
        if let Some(note) = note {
            body["note"] = json!(note);
        }
        self.request_with(Method::POST, "/users/@me/relationships", Some(body), &[context_header("Add Friend")]).await?;
        Ok(())
    }

    pub async fn leave_guild(&self, guild: Id) -> Result<()> {
        self.request(Method::DELETE, &format!("/users/@me/guilds/{guild}"), Some(json!({ "lurking": false }))).await?;
        Ok(())
    }

    /// Your own settings for servers (mutes, notifications, folded
    /// categories…): `guilds` maps server ids to changes. One request for
    /// all of them, as Discord's web client sends even a single change.
    pub async fn guild_settings(&self, guilds: Value) -> Result<()> {
        self.request(Method::PATCH, "/users/@me/guilds/settings", Some(json!({ "guilds": guilds }))).await?;
        Ok(())
    }

    /// Names and icons of games (applications), for Game Collection.
    pub async fn apps_public(&self, ids: &[Id]) -> Result<Vec<crate::model::AppInfo>> {
        let q: Vec<String> = ids.iter().take(25).map(|i| format!("application_ids={i}")).collect();
        let v = self.request(Method::GET, &format!("/applications/public?{}", q.join("&")), None).await?;
        Ok(v.as_array().into_iter().flatten().filter_map(|a| serde_json::from_value(a.clone()).ok()).collect())
    }

    /// Ignore someone, or stop: Discord's `PUT` / `DELETE
    /// /users/@me/relationships/{id}/ignore`, with where it was clicked as
    /// the context, like its client.
    pub async fn set_ignored(&self, user: Id, on: bool, location: &str) -> Result<()> {
        let method = if on { Method::PUT } else { Method::DELETE };
        self.request_with(method, &format!("/users/@me/relationships/{user}/ignore"), None, &[context_header(location)]).await?;
        Ok(())
    }

    /// Discord's game database entries for these ids (box art for the Board):
    /// `GET /games?game_ids=…`, twenty at a time like the web client.
    pub async fn games(&self, ids: &[Id]) -> Result<Vec<crate::model::AppInfo>> {
        let q: Vec<String> = ids.iter().take(20).map(|i| format!("game_ids={i}")).collect();
        let v = self.request(Method::GET, &format!("/games?{}", q.join("&")), None).await?;
        Ok(v.as_array().into_iter().flatten().filter_map(crate::model::AppInfo::from_game).collect())
    }

    /// The still picture others see of your stream `key` before they join it,
    /// a JPEG in a `data:` address.
    pub async fn stream_still(&self, key: &str, thumbnail: &str) -> Result<()> {
        self.request(Method::POST, &format!("/streams/{key}/preview"), Some(json!({ "thumbnail": thumbnail }))).await?;
        Ok(())
    }

    /// The server card behind a server tag.
    pub async fn guild_profile(&self, guild: Id) -> Result<GuildProfile> {
        let v = self.request(Method::GET, &format!("/guilds/{guild}/profile"), None).await?;
        log::debug!("guild profile {guild}: traits {} features {}", v["traits"], v["features"]);
        Ok(serde_json::from_value(v)?)
    }

    /// Recent mentions (the inbox), newest first: 25 before `before`, in
    /// one server or all of them, with or without @role and @everyone ones,
    /// asked in the order Discord web asks.
    pub async fn mentions(&self, before: Option<Id>, guild: Option<Id>, roles: bool, everyone: bool) -> Result<Vec<Message>> {
        let mut path = String::from("/users/@me/mentions?");
        if let Some(b) = before {
            path.push_str(&format!("before={b}&"));
        }
        path.push_str("limit=25");
        if let Some(g) = guild {
            path.push_str(&format!("&guild_id={g}"));
        }
        path.push_str(&format!("&roles={roles}&everyone={everyone}"));
        message_page(&self.request(Method::GET, &path, None).await?)
    }

    /// "Mark As Read" on a mention in the Inbox: it leaves the list.
    pub async fn delete_mention(&self, message: Id) -> Result<()> {
        self.request(Method::DELETE, &format!("/users/@me/mentions/{message}"), None).await?;
        Ok(())
    }

    /// Click a bot's button or pick from its select menu (`values`), the way
    /// the official client does: an interaction of type 3.
    #[allow(clippy::too_many_arguments)]
    pub async fn component_interaction(
        &self,
        application: Id,
        guild: Option<Id>,
        channel: Id,
        message: Id,
        message_flags: u64,
        session_id: &str,
        component_type: u8,
        custom_id: &str,
        values: Option<Vec<String>>,
    ) -> Result<()> {
        let mut data = json!({ "component_type": component_type, "custom_id": custom_id });
        if let Some(v) = values {
            data["type"] = json!(component_type);
            data["values"] = json!(v);
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let nonce = crate::model::Id::from_timestamp_ms(now).0.to_string();
        let body = json!({
            "type": 3,
            "nonce": nonce,
            "guild_id": guild.map(|g| g.to_string()),
            "channel_id": channel.to_string(),
            "message_flags": message_flags,
            "message_id": message.to_string(),
            "application_id": application.to_string(),
            "session_id": session_id,
            "data": data,
        });
        self.request(Method::POST, "/interactions", Some(body)).await?;
        Ok(())
    }

    // ---- Quests, Shop, Nitro ------------------------------------------------

    pub async fn quests(&self) -> Result<crate::commerce::QuestList> {
        Ok(crate::commerce::QuestList::read(self.request(Method::GET, "/quests/@me", None).await?))
    }

    /// Your Orbs (Discord's quest currency).
    pub async fn orb_balance(&self) -> Result<u64> {
        let v = self.request(Method::GET, "/users/@me/virtual-currency/balance", None).await?;
        Ok(v["balance"].as_u64().unwrap_or(0))
    }

    /// The collectibles Shop's home tab (featured categories and products).
    pub async fn collectibles_shop(&self) -> Result<crate::commerce::Shop> {
        let path = "/collectibles-shop?tab=home&include_bundles=true&include_dynamic_blocks=true&variants_return_style=2&skip_num_categories=0";
        let v = self.request(Method::GET, path, None).await?;
        Ok(serde_json::from_value(v)?)
    }

    /// A GIF search, or the "Trending GIFs" page (no query), as MP4 clips
    /// (`src` and `preview`): Discord's own picker asks for video too (webm).
    /// A clip is a fraction of the GIF file's size, and Windows decodes it on
    /// the GPU.
    pub async fn gifs(&self, query: Option<&str>) -> Result<Vec<Gif>> {
        let list = query.map_or(GifList::Trending, GifList::Search);
        let v = self.request(Method::GET, &gif_path(list, &gif_locale()), None).await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|g| serde_json::from_value::<Gif>(g.clone()).ok())
            .filter(|g| !g.url.is_empty() && !g.src.is_empty())
            .collect())
    }

    /// A search's answer (`done` knows one). While Discord is still indexing
    /// the messages it says when to ask again: that's done as web does it, five
    /// times at most. None: it is still at it.
    async fn indexed(&self, method: Method, path: &str, body: Option<Value>, done: fn(&Value) -> bool) -> Result<Option<Value>> {
        const AGAIN: u32 = 5;
        for tried in 0..=AGAIN {
            let answer = self.request(method.clone(), path, body.clone()).await?;
            if done(&answer) {
                return Ok(Some(answer));
            }
            if tried < AGAIN {
                let wait = answer["retry_after"].as_f64().filter(|s| *s > 0.0).unwrap_or(5.0);
                tokio::time::sleep(Duration::from_secs_f64(wait.min(60.0))).await;
            }
        }
        Ok(None)
    }

    /// Message search in a server (or a DM channel).
    pub async fn search(&self, guild: Option<Id>, channel: Id, query: &SearchQuery) -> Result<Found> {
        let q = query.to_query_string();
        let path = match guild {
            Some(g) => format!("/guilds/{g}/messages/search?{q}"),
            None => format!("/channels/{channel}/messages/search?{q}"),
        };
        let found = self.indexed(Method::GET, &path, None, |v| v.get("messages").is_some()).await?;
        let found = found.ok_or_else(|| anyhow!("Discord is still indexing this server's messages. Try again in a few seconds."))?;
        Ok(search_hits(&found))
    }

    /// Message search across all your DMs (Discord's "Search all DMs").
    pub async fn search_dms(&self, query: &SearchQuery) -> Result<Found> {
        let path = "/users/@me/messages/search/tabs";
        let found = self.indexed(Method::POST, path, Some(query.to_dm_tabs_body()), |v| v["tabs"]["messages"].get("messages").is_some()).await?;
        let found = found.ok_or_else(|| anyhow!("Before searching, Discord needs to index your messages. Try again in a few seconds."))?;
        Ok(search_hits(&found["tabs"]["messages"]))
    }

    /// Mark a channel read up to `message`. `viewed`: the day you last had it
    /// open ([`viewed_day`]); `flags`: what kind of channel it is, where
    /// Discord doesn't have that noted yet. Returns the ack token to send next
    /// time.
    pub async fn ack(&self, channel: Id, message: Id, token: Option<String>, viewed: Option<u16>, flags: Option<u8>) -> Result<Option<String>> {
        let path = format!("/channels/{channel}/messages/{message}/ack");
        let v = self.request(Method::POST, &path, Some(ack_body(token.as_deref(), viewed, flags))).await?;
        Ok(v.get("token").and_then(Value::as_str).map(String::from))
    }

    /// "Mark Unread": move the read marker back to just before `message`.
    pub async fn ack_manual(&self, channel: Id, message: Id, mention_count: u32) -> Result<()> {
        let path = format!("/channels/{channel}/messages/{message}/ack");
        self.request(Method::POST, &path, Some(json!({ "manual": true, "mention_count": mention_count }))).await?;
        Ok(())
    }

    pub async fn settings_proto(&self) -> Result<crate::settings_proto::UserSettings> {
        let v = self.request(Method::GET, "/users/@me/settings-proto/1", None).await?;
        let b64 = v.get("settings").and_then(Value::as_str).unwrap_or_default();
        Ok(crate::settings_proto::decode(b64)?)
    }

    /// Save a status and custom status, over what your account's settings
    /// hold (`current`; without them, they're read first).
    pub async fn save_status(&self, status: &str, custom: Option<&crate::settings_proto::CustomStatus>, current: Option<crate::settings_proto::RawSettings>) -> Result<()> {
        let current = match current {
            Some(settings) => settings,
            None => self.settings_proto().await?.raw,
        };
        let patch = current.status_patch(status, custom)?;
        self.request(Method::PATCH, "/users/@me/settings-proto/1", Some(json!({ "settings": patch }))).await?;
        Ok(())
    }

    /// Accept a friend request (or send one) by user id. `location`: where in
    /// the client it was clicked, as Discord's own client names it ("Friends",
    /// "User Profile", "DM Channel", "Context Menu"); see [`context_header`].
    pub async fn add_friend(&self, user: Id, request: FriendRequest, location: &str) -> Result<()> {
        self.request_with(Method::PUT, &format!("/users/@me/relationships/{user}"), Some(request.body()), &[context_header(location)]).await?;
        Ok(())
    }

    /// Block someone (`location` as in [`Http::add_friend`]; from a menu it is
    /// web's "ContextMenu"). [`Http::remove_relationship`] unblocks them.
    pub async fn block(&self, user: Id, location: &str) -> Result<()> {
        self.request_with(Method::PUT, &format!("/users/@me/relationships/{user}"), Some(json!({ "type": 2 })), &[context_header(location)]).await?;
        Ok(())
    }

    /// Remove a friend / decline or cancel a request / unblock (`location` as
    /// in [`Http::add_friend`]).
    pub async fn remove_relationship(&self, user: Id, location: &str) -> Result<()> {
        self.request_with(Method::DELETE, &format!("/users/@me/relationships/{user}"), None, &[context_header(location)]).await?;
        Ok(())
    }

    /// "Create Your Server": `body` is Discord's (name, icon, the template's
    /// channels, `guild_template_code`). Returns the new server's ID; the
    /// server itself arrives over the gateway (GUILD_CREATE).
    pub async fn create_guild(&self, body: &Value) -> Result<Id> {
        let v = self.request(Method::POST, "/guilds", Some(body.clone())).await?;
        id_field(&v["id"]).ok_or_else(|| anyhow!("Discord didn't say which server it made"))
    }

    /// "Join a Server": look the invite up, then accept it the way Discord's
    /// client does (gateway `session` in the body, "Join Guild" as the
    /// context). `input` is what was typed; Discord sends it along. Returns
    /// the server's ID.
    pub async fn join_invite(&self, code: &str, input: &str, session: Option<&str>) -> Result<Id> {
        let lookup = format!("/invites/{code}?inputValue={}&with_counts=true&with_expiration=true&with_permissions=true", url_encode(input));
        let invite = match self.request(Method::GET, &lookup, None).await {
            Ok(v) => v,
            Err(e) if e.downcast_ref::<ApiError>().is_some_and(|a| a.status == 404) => {
                return Err(anyhow!("The invite is invalid or has expired."));
            }
            Err(e) => return Err(e),
        };
        let guild = id_field(&invite["guild"]["id"]).or_else(|| id_field(&invite["guild_id"])).ok_or_else(|| anyhow!("That invite isn't to a server."))?;
        let context = json!({
            "location": "Join Guild",
            "location_guild_id": guild.to_string(),
            "location_channel_id": invite["channel"]["id"],
            "location_channel_type": invite["channel"]["type"],
        });
        let extra = [("X-Context-Properties", {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(context.to_string())
        })];
        let body = match session {
            Some(s) => json!({ "session_id": s }),
            None => json!({}),
        };
        self.request_with(Method::POST, &format!("/invites/{code}"), Some(body), &extra).await?;
        Ok(guild)
    }

    /// Look an invite up (`path` from [`invite_lookup_path`]), once: the
    /// caller paces and retries the way Discord web's resolver does. For a
    /// message's card (`card`) it isn't sent at all while its route is held
    /// after a 429, as web's isn't (`failImmediatelyWhenRateLimited`); a
    /// clicked link's waits its turn. A 429's body says how long the route is
    /// held (`retry_after`, seconds).
    pub async fn lookup_invite(&self, path: &str, card: bool) -> Result<InviteLookup> {
        let route = ratelimit::route_key(&Method::GET, path);
        let turn = if card { self.limits.try_acquire(&route) } else { self.limits.acquire(&route).await };
        let (status, body) = match turn {
            Ok(()) => self.send_raw(Method::GET, path, None, &[]).await?,
            Err(wait) if card => return Ok(InviteLookup::Held(wait)),
            Err(wait) => too_soon(wait),
        };
        Ok(InviteLookup::Answered { status, body })
    }

    /// Look a gift up for its card, once and not while its route is held
    /// (like [`Http::lookup_invite`]).
    pub async fn lookup_gift(&self, code: &str, agreement: bool) -> Result<InviteLookup> {
        let path = gift_path(code).ok_or_else(|| anyhow!("That isn't a gift code."))?;
        self.lookup_invite(&format!("{path}?with_application=false&with_subscription_plan=true&with_gift_subscription_agreement={agreement}"), true).await
    }

    /// Claim a gift, found in `channel` if it was in a message.
    pub async fn claim_gift(&self, code: &str, channel: Option<Id>) -> Result<Value> {
        let path = gift_path(code).ok_or_else(|| anyhow!("That isn't a gift code."))?;
        self.request(Method::POST, &format!("{path}/redeem"), Some(json!({ "channel_id": channel.map(|c| c.to_string()), "gateway_checkout_context": null }))).await
    }

    /// Accept an invite the way Discord web does from a message's invite
    /// card or its invite window: `POST /invites/{code}` with the gateway
    /// session (and the card's `invite_instance_id`) in the body, and where
    /// the click came from (`context`, Discord's field order) as
    /// `X-Context-Properties`. Returns Discord's answer: the invite, with
    /// its `guild` and `channel`.
    pub async fn accept_invite(&self, code: &str, session: Option<&str>, instance: Option<&str>, context: &[(&str, Value)]) -> Result<Value> {
        let code = invite_code(code).ok_or_else(|| anyhow!("That isn't an invite."))?;
        let extra = [("X-Context-Properties", {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(ordered_json(context))
        })];
        let mut body = serde_json::Map::new();
        if let Some(s) = session {
            body.insert("session_id".into(), s.into());
        }
        if let Some(i) = instance {
            body.insert("invite_instance_id".into(), i.into());
        }
        self.request_with(Method::POST, &format!("/invites/{code}"), Some(Value::Object(body)), &extra).await
    }

    pub async fn set_pinned(&self, channel: Id, id: Id, pinned: bool) -> Result<()> {
        let path = format!("/channels/{channel}/messages/pins/{id}");
        let method = if pinned { Method::PUT } else { Method::DELETE };
        self.request(method, &path, None).await?;
        Ok(())
    }

    pub async fn edit_message(&self, channel: Id, id: Id, content: &str, mentions: Option<&AllowedMentions>) -> Result<Message> {
        let path = format!("/channels/{channel}/messages/{id}");
        let mut body = json!({ "content": content });
        if let Some(mentions) = mentions {
            body["allowed_mentions"] = json!(mentions);
        }
        sent_message(&self.request(Method::PATCH, &path, Some(body)).await?)
    }

    pub async fn delete_message(&self, channel: Id, id: Id) -> Result<()> {
        let path = format!("/channels/{channel}/messages/{id}");
        self.request(Method::DELETE, &path, None).await?;
        Ok(())
    }

    /// Say you're typing in `channel`, once: while Discord holds that route it
    /// is dropped, not kept for later, when it would be out of date (and the
    /// retries themselves were more "too many requests").
    ///
    /// In a channel with slowmode Discord may answer how long you have to wait
    /// before your next message there (milliseconds).
    pub async fn trigger_typing(&self, channel: Id) -> Result<Option<u64>> {
        let path = format!("/channels/{channel}/typing");
        if self.limits.try_acquire(&ratelimit::route_key(&Method::POST, &path)).is_err() {
            return Ok(None);
        }
        let (status, body) = self.send_raw(Method::POST, &path, None, &[]).await?;
        Ok(body["message_send_cooldown_ms"].as_u64().filter(|ms| status == 200 && *ms > 0))
    }

    /// Add (`add = true`) or remove your reaction, or (`burst`) your Super
    /// Reaction, as Discord web asks: with where it was clicked
    /// (`location`, e.g. "Message Inline Button") and its type.
    pub async fn react(&self, channel: Id, message: Id, emoji: &ReactionEmoji, add: bool, burst: bool, location: &str) -> Result<()> {
        let (e, loc, kind) = (emoji.api_path(), url_encode(location), u8::from(burst));
        let path = if add {
            format!("/channels/{channel}/messages/{message}/reactions/{e}/@me?location={loc}&type={kind}")
        } else {
            format!("/channels/{channel}/messages/{message}/reactions/{e}/{kind}/@me?location={loc}&burst={burst}")
        };
        let method = if add { Method::PUT } else { Method::DELETE };
        self.request(method, &path, None).await?;
        Ok(())
    }

    /// End this session at Discord, the way its own client logs out: the token
    /// stops working everywhere. Nothing to do without a token.
    pub async fn logout(&self) -> Result<()> {
        // (A login Discord refused is over already.)
        if self.token().is_none() || self.login_refused() {
            return Ok(());
        }
        self.request(Method::POST, "/auth/logout", Some(json!({ "provider": null, "voip_provider": null }))).await?;
        Ok(())
    }
}

/// A page of messages. One with a field that can't be read keeps the rest
/// (see [`read`]), instead of the chat showing an error.
fn message_page(v: &Value) -> Result<Vec<Message>> {
    read_list(v).ok_or_else(|| anyhow!("Discord sent no list of messages"))
}

/// The message Discord answers a sent or edited one with.
fn sent_message(v: &Value) -> Result<Message> {
    read(v).ok_or_else(|| anyhow!("Discord sent no message back"))
}

/// A page of a channel's messages, its limits in the order web's client
/// writes them.
fn messages_path(channel: Id, before: Option<Id>, after: Option<Id>, around: Option<Id>, limit: u8) -> String {
    let mut path = format!("/channels/{channel}/messages?");
    for (name, id) in [("before", before), ("after", after)] {
        if let Some(id) = id {
            path.push_str(&format!("{name}={id}&"));
        }
    }
    path.push_str(&format!("limit={limit}"));
    if let Some(id) = around {
        path.push_str(&format!("&around={id}"));
    }
    path
}

/// A read mark's body as web's client writes it: a field it doesn't know is
/// left out, the token is null until Discord has handed one out.
fn ack_body(token: Option<&str>, viewed: Option<u16>, flags: Option<u8>) -> Value {
    let mut body = json!({ "token": token });
    if let Some(day) = viewed {
        body["last_viewed"] = json!(day);
    }
    if let Some(flags) = flags {
        body["flags"] = json!(flags);
    }
    body
}

/// The day a channel was last opened, as Discord's read marks count it: days
/// since the start of 2015, a started one whole.
pub fn viewed_day(now_ms: u64) -> u16 {
    const DISCORD_EPOCH: u64 = 1_420_070_400_000;
    u16::try_from(now_ms.saturating_sub(DISCORD_EPOCH).div_ceil(86_400_000)).unwrap_or(u16::MAX)
}

/// One file in a request for an upload address, as web's client describes it
/// (its ids count up from one file to the next, all through the run).
fn upload_request(upload: &Upload, size: u64) -> Value {
    static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    json!({ "filename": upload.filename, "file_size": size, "id": id.to_string(), "is_clip": false, "original_content_type": file_type(&upload.filename) })
}

/// A stored file's entry in the message's `attachments`, in web's order. A
/// voice message's one file carries its length and waveform too.
fn stored_attachment(index: usize, upload: &Upload, stored: &str, voice: Option<&VoiceMessageMeta>) -> Value {
    let mut entry = json!({ "id": index.to_string() });
    if let Some(description) = &upload.description {
        entry["description"] = json!(description);
    }
    entry["filename"] = json!(upload.filename);
    entry["uploaded_filename"] = json!(stored);
    if upload.filename.starts_with("SPOILER_") {
        entry["is_spoiler"] = json!(true);
    }
    if let Some(voice) = voice {
        entry["duration_secs"] = json!(voice.duration_secs);
        entry["waveform"] = json!(voice.waveform);
    }
    entry["original_content_type"] = json!(file_type(&upload.filename));
    entry
}

/// What a browser calls a file's type, by its name (`File.type`): "" for a
/// kind it doesn't know.
fn file_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jfif" | "pjpeg" | "pjp" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "apng" => "image/apng",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "avi" => "video/avi",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/x-m4a",
        "aac" => "audio/aac",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "text/xml",
        "zip" if cfg!(windows) => "application/x-zip-compressed",
        "zip" => "application/zip",
        "exe" | "dll" if cfg!(windows) => "application/x-msdownload",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "",
    }
}

/// What Discord made of a voice message it accepted, for checking one (ids and the
/// attachment's description; nothing secret).
fn log_voice_message(message: &Value) {
    let file = &message["attachments"][0];
    log::info!(
        "voice message: Discord accepted message {} (flags {}, {} attachment(s)): content_type {}, duration_secs {}, waveform {}",
        message["id"],
        message["flags"],
        message["attachments"].as_array().map_or(0, Vec::len),
        file["content_type"],
        file["duration_secs"],
        file["waveform"]
    );
}

#[cfg(test)]
mod tests {
    /// Slowmode's 429 is the end of that message (and says how long to
    /// wait); the pace of requests' 429 is only a pause.
    #[test]
    fn a_message_slowmode_refuses_is_not_sent_again() {
        let slowmode = json!({ "message": "This action cannot be performed due to slowmode rate limit.", "code": 20016, "retry_after": 7.5, "global": false });
        let e: anyhow::Error = ApiError::final_429(&slowmode).expect("final").into();
        assert_eq!(ApiError::slowmode(&e), Some(Duration::from_millis(7500)));
        assert_eq!(e.to_string(), "Discord returned 429: This action cannot be performed due to slowmode rate limit.");
        let edits: anyhow::Error = ApiError::final_429(&json!({ "message": "Too many edits", "code": 20022, "retry_after": 3.0 })).expect("final").into();
        assert_eq!(ApiError::slowmode(&edits), None);
        assert!(ApiError::final_429(&json!({ "message": "You are being rate limited.", "retry_after": 0.3, "global": false })).is_none());
        assert!(ApiError::final_429(&Value::Null).is_none());
    }

    use super::*;

    #[test]
    fn only_expired_attachment_links_are_renewed() {
        let now = 0x6760_0000;
        let link = |ex: u64| format!("https://cdn.discordapp.com/attachments/1/2/a.zip?ex={ex:x}&is=1&hm=ab&");
        assert!(!attachment_link_expired(&link(now + 3600), now));
        assert!(attachment_link_expired(&link(now - 1), now));
        // (Within a minute counts: it could run out on the way.)
        assert!(attachment_link_expired(&link(now + 30), now));
        assert!(attachment_link_expired("https://cdn.discordapp.com/attachments/1/2/old.png", now));
        assert!(attachment_link_expired(&link(now - 1).replace("cdn.discordapp.com", "media.discordapp.net"), now));
        // Not an attachment: left alone.
        assert!(!attachment_link_expired("https://cdn.discordapp.com/avatars/1/abc.png", now));
        assert!(!attachment_link_expired("https://example.com/attachments/a.zip", now));
    }

    #[test]
    fn dm_search_body_is_discord_webs() {
        let q = SearchQuery { content: "hi".into(), author_id: vec![Id(5)], channel_id: vec![Id(9)], pinned: Some(true), ..Default::default() };
        let body = q.to_dm_tabs_body();
        assert_eq!(body, json!({
            "channel_ids": ["9"],
            "tabs": { "messages": { "sort_by": "timestamp", "sort_order": "desc", "content": "hi", "author_id": ["5"], "pinned": true, "offset": 0, "limit": 25 } },
            "track_exact_total_hits": true,
        }));
        // Without in:, no channel_ids at all.
        assert!(SearchQuery::default().to_dm_tabs_body().get("channel_ids").is_none());
        // Discord web's Oldest, page 3.
        let q = SearchQuery { content: "hi".into(), sort: SearchSort::Oldest, offset: 50, ..Default::default() };
        assert_eq!(q.to_dm_tabs_body()["tabs"]["messages"], json!({ "sort_by": "timestamp", "sort_order": "asc", "content": "hi", "offset": 50, "limit": 25 }));
    }

    #[test]
    fn search_orders_and_pages_are_discord_webs() {
        let q = |sort, offset| SearchQuery { content: "crab".into(), sort, offset, ..Default::default() }.to_query_string();
        assert_eq!(q(SearchSort::Newest, 0), "content=crab&sort_by=timestamp&sort_order=desc&offset=0");
        assert_eq!(q(SearchSort::Oldest, 25), "content=crab&sort_by=timestamp&sort_order=asc&offset=25");
        assert_eq!(q(SearchSort::Relevant, 9975), "content=crab&sort_by=relevance&sort_order=desc&offset=9975");
    }

    #[test]
    fn search_hits_take_groups_or_messages() {
        let m = |id: u64, hit: bool| json!({"id": id.to_string(), "channel_id": "1", "content": "", "timestamp": "2026-12-14T00:00:00+00:00", "author": {"id": "2", "username": "a"}, "hit": hit});
        let found = search_hits(&json!({"total_results": 3, "messages": [[m(7, false), m(8, true)], m(9, false)]}));
        assert_eq!(found.total, 3);
        assert_eq!(found.hits.iter().map(|h| h.id.0).collect::<Vec<_>>(), vec![8, 9]);
        assert!(found.channels.is_empty());
    }

    #[test]
    fn a_search_brings_the_threads_and_dms_of_what_it_found() {
        let mut started = json!({"id": "7", "channel_id": "1", "content": "", "timestamp": "2026-12-14T00:00:00+00:00", "author": {"id": "2", "username": "a"}});
        started["thread"] = json!({"id": "7", "type": 11, "name": "from a message", "guild_id": "5", "parent_id": "1"});
        let found = search_hits(&json!({
            "total_results": 1, "messages": [[started]],
            "threads": [{"id": "30", "type": 11, "name": "archived", "guild_id": "5", "parent_id": "1"}],
            "channels": [{"id": "40", "type": 1, "recipients": [{"id": "6", "username": "ferris"}]}, {"id": "not one"}],
        }));
        assert_eq!(found.channels.iter().map(|c| c.id.0).collect::<Vec<_>>(), vec![30, 40, 7]);
        assert!(found.hits[0].thread.is_none());
    }

    #[test]
    fn stored_attachments_include_only_supplied_metadata() {
        let mut file = Upload {
            filename: "cat.png".into(), description: None,
            data: UploadData::Disk("original.png".into()), anonymise: None,
        };
        assert_eq!(stored_attachment(0, &file, "cloud/key", None).to_string(), r#"{"id":"0","filename":"cat.png","uploaded_filename":"cloud/key","original_content_type":"image/png"}"#);
        file.filename = "SPOILER_cat.png".into();
        file.description = Some("A sleeping cat".into());
        assert_eq!(
            stored_attachment(1, &file, "cloud/key", None).to_string(),
            r#"{"id":"1","description":"A sleeping cat","filename":"SPOILER_cat.png","uploaded_filename":"cloud/key","is_spoiler":true,"original_content_type":"image/png"}"#
        );
        // The address is asked for with the file's size and type.
        let asked = upload_request(&file, 42);
        assert_eq!((&asked["filename"], &asked["file_size"], &asked["is_clip"], &asked["original_content_type"]), (&json!("SPOILER_cat.png"), &json!(42), &json!(false), &json!("image/png")));
        assert_ne!(asked["id"], upload_request(&file, 42)["id"], "every file's own");
        assert_eq!((file_type("notes.TXT"), file_type("Makefile"), file_type("a.b.webm")), ("text/plain", "", "video/webm"));
    }

    /// A voice message is Discord's: no text, the voice message flag, and the one
    /// file's length and waveform beside the stored file's name.
    #[test]
    fn voice_messages_are_sent_like_discords() {
        let msg = OutgoingMessage {
            channel_id: Id(7),
            nonce: "1450000000000000000".into(),
            flags: 1 << 13,
            voice: Some(VoiceMessageMeta { duration_secs: 3.48, waveform: "AAB/".into() }),
            ..Default::default()
        };
        let file = Upload { filename: "voice-message.ogg".into(), description: None, data: UploadData::Memory(vec![1u8, 2].into()), anonymise: None };
        let mut body = serde_json::to_value(&msg).unwrap();
        body["attachments"] = json!([stored_attachment(0, &file, "cloud/voice-message.ogg", msg.voice.as_ref())]);
        let (body, place) = posted_in_chat(&Method::POST, "/channels/7/messages", Some(body));
        assert_eq!(place, Some("voice_message"));
        assert_eq!(
            body.unwrap().to_string(),
            r#"{"mobile_network_type":"unknown","content":"","nonce":"1450000000000000000","tts":false,"flags":8192,"attachments":[{"id":"0","filename":"voice-message.ogg","uploaded_filename":"cloud/voice-message.ogg","duration_secs":3.48,"waveform":"AAB/","original_content_type":"audio/ogg"}]}"#
        );
    }

    /// A message goes out the way Discord's web client writes it, field for
    /// field, whichever part of RustCord sends it.
    #[test]
    fn messages_are_written_like_discord_webs() {
        let sent = |path: &str, body: Value| {
            let (body, place) = posted_in_chat(&Method::POST, path, Some(body));
            (body.unwrap().to_string(), place)
        };
        // Typed in the message box.
        let typed = OutgoingMessage { channel_id: Id(7), content: "hi".into(), nonce: "145".into(), ..Default::default() };
        assert_eq!(
            sent("/channels/7/messages", serde_json::to_value(&typed).unwrap()),
            (r#"{"mobile_network_type":"unknown","content":"hi","nonce":"145","tts":false,"flags":0}"#.into(), Some("chat_input"))
        );
        // A reply without a ping.
        let reply = OutgoingMessage {
            message_reference: Some(crate::MessageReference { guild_id: Some(Id(1)), channel_id: Id(7), message_id: Id(9), ..Default::default() }),
            allowed_mentions: Some(AllowedMentions::all_but_reply()),
            ..typed.clone()
        };
        assert_eq!(
            sent("/channels/7/messages", serde_json::to_value(&reply).unwrap()).0,
            r#"{"mobile_network_type":"unknown","content":"hi","nonce":"145","tts":false,"message_reference":{"guild_id":"1","channel_id":"7","message_id":"9"},"allowed_mentions":{"parse":["users","roles","everyone"],"replied_user":false},"flags":0}"#
        );
        // A sticker, which another part of RustCord builds by hand: what is
        // missing is filled in, and what is out of order is put in order.
        assert_eq!(
            sent("/channels/7/messages", json!({ "sticker_ids": ["5"], "nonce": "145", "content": "" })),
            (r#"{"mobile_network_type":"unknown","content":"","nonce":"145","tts":false,"flags":0,"sticker_ids":["5"]}"#.into(), Some("chat_input"))
        );
        // The place by what is sent.
        let place = |body: Value| sent("/channels/7/messages", body).1;
        assert_eq!(place(json!({ "poll": {} })), Some("poll_creation"));
        assert_eq!(place(json!({ "message_reference": { "type": 1 } })), Some("forwarding"));
        assert_eq!(place(json!({ "activity": { "type": 1 } })), Some("activity_share"));
        assert_eq!(sent("/channels/7/greet", json!({ "sticker_ids": ["5"] })), (r#"{"sticker_ids":["5"]}"#.into(), Some("greet")));
        // Everything else is left as it is.
        for (method, path) in [
            (Method::POST, "/channels/7/messages/9/ack"),
            (Method::POST, "/channels/7/typing"),
            (Method::PATCH, "/channels/7/messages/9"),
            (Method::POST, "/guilds/7/messages"),
            (Method::GET, "/channels/7/messages"),
        ] {
            assert_eq!(posted_in_chat(&method, path, Some(json!({ "content": "x" }))), (Some(json!({ "content": "x" })), None), "{method} {path}");
        }
    }

    /// A read mark carries what web's does, and the day you last had the
    /// channel open only when RustCord knows it.
    #[test]
    fn read_marks_are_written_like_discord_webs() {
        assert_eq!(ack_body(None, Some(4378), Some(1)).to_string(), r#"{"token":null,"last_viewed":4378,"flags":1}"#);
        assert_eq!(ack_body(Some("t"), Some(4378), None).to_string(), r#"{"token":"t","last_viewed":4378}"#);
        assert_eq!(ack_body(None, None, None).to_string(), r#"{"token":null}"#);
        // The first day is the one after Discord's epoch; a day counts from its first moment.
        assert_eq!((viewed_day(1_420_070_400_001), viewed_day(1_420_070_400_000 + 86_400_000), viewed_day(1_420_070_400_000 + 86_400_001)), (1, 1, 2));
    }

    /// The page a request names is the one that's open.
    #[test]
    fn requests_name_the_open_page() {
        assert_eq!(referer(""), "https://discord.com/channels/@me");
        assert_eq!(referer("/channels/1/2"), "https://discord.com/channels/1/2");
    }

    /// Give the next request to `listener` this answer; how it was written.
    async fn answer_one(listener: &tokio::net::TcpListener, answer: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.windows(4).any(|end| end == b"\r\n\r\n") {
            assert_ne!(socket.read_buf(&mut head).await.unwrap(), 0);
        }
        socket.write_all(answer.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&head).into_owned()
    }

    /// Over HTTP/1.1 a request is written as a browser writes it: the host
    /// first, the names in its order and spelling, and an empty write saying
    /// that it is one.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn requests_are_written_as_a_browser_writes_them() {
        use crate::fingerprint::REQUEST_HEADER_ORDER;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v9/channels/1/messages", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..5 {
                let head = answer_one(&listener, "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await;
                let lines = head.lines().skip(1).take_while(|line| !line.is_empty()).filter_map(|line| line.split_once(": "));
                seen.push(lines.map(|(name, value)| (name.to_string(), value.to_string())).collect::<Vec<_>>());
            }
            seen
        });
        let on = (browser_client(Wire::Http1).no_proxy().build().unwrap(), Wire::Http1);
        // (One copy for all: a test beside this one changes the time zone.)
        let mut headers = discord_headers();
        headers.insert("x-discord-timezone", "Etc/UTC".parse().unwrap());
        let start = |method| identified(&on, method, &url, headers.clone()).header("Authorization", "TOKEN");
        let send = |req: wreq::RequestBuilder, method: Method, body: Option<Value>| with_body(req, &method, body.as_ref()).send();
        send(start(Method::GET), Method::GET, None).await.unwrap();
        // Typing, a reaction taken back, a message, and everything a request
        // can carry at once.
        send(start(Method::POST), Method::POST, None).await.unwrap();
        send(start(Method::DELETE), Method::DELETE, None).await.unwrap();
        let (context, value) = context_header("chat_input");
        send(start(Method::POST).header(context, value), Method::POST, Some(json!({ "content": "hi" }))).await.unwrap();
        let mut all = start(Method::POST);
        for name in REQUEST_HEADER_ORDER.into_iter().filter(|name| (name.starts_with("X-") && !headers.contains_key(*name)) || *name == "Cookie") {
            all = all.header(name, "x=y");
        }
        send(all, Method::POST, Some(json!({ "content": "hi" }))).await.unwrap();

        let seen = tokio::time::timeout(Duration::from_secs(20), server).await.expect("every request reached the listener").unwrap();
        let get = [
            "Host", "Connection", "sec-ch-ua-platform", "Authorization", "X-Debug-Options", "sec-ch-ua", "sec-ch-ua-mobile", "X-Discord-Timezone", "X-Super-Properties",
            "X-Discord-Locale", "User-Agent", "Accept", "Sec-Fetch-Site", "Sec-Fetch-Mode", "Sec-Fetch-Dest", "Referer", "Accept-Encoding", "Accept-Language",
        ];
        // What a request has beyond a GET's, each at its place in the order.
        let with = |more: &[&str]| REQUEST_HEADER_ORDER.into_iter().filter(|name| get.contains(name) || more.contains(name)).collect::<Vec<_>>();
        let names = |i: usize| seen[i].iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>();
        let value = |i: usize, name: &str| seen[i].iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str());
        assert_eq!(names(0), get);
        assert_eq!(names(1), with(&["Content-Length", "Origin"]));
        assert_eq!(names(2), with(&["Origin"]));
        assert_eq!(names(3), with(&["Content-Length", "X-Context-Properties", "Content-Type", "Origin"]));
        // (`Priority` is HTTP/2's.)
        assert_eq!(names(4), REQUEST_HEADER_ORDER[..31]);
        assert_eq!((value(0, "Connection"), value(0, "Authorization")), (Some("keep-alive"), Some("TOKEN")));
        assert_eq!((value(1, "Content-Length"), value(3, "Content-Length")), (Some("0"), Some("16")));
        assert_eq!((value(3, "Content-Type"), value(3, "Origin")), (Some("application/json"), Some("https://discord.com")));
    }

    /// Over HTTP/2 the order is the same, without what only HTTP/1.1 has;
    /// every cookie is a header of its own, and the urgency comes last.
    /// (As recorded from Chromium 159 on 2026-12-31.)
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn over_http2_requests_are_written_as_a_browser_writes_them() {
        use crate::fingerprint::{page_load, REQUEST_HEADER_ORDER};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            let mut on = http2::server::handshake(listener.accept().await.unwrap().0).await.unwrap();
            let mut seen = Vec::new();
            while seen.len() < 5 {
                let (request, mut answer) = on.accept().await.unwrap().unwrap();
                seen.push(request.headers().iter().map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string())).collect::<Vec<_>>());
                let done = http::Response::builder().status(204).header("set-cookie", "a=1; Path=/").header("set-cookie", "b=2; Path=/");
                answer.send_response(done.body(()).unwrap(), true).unwrap();
            }
            // (Until the last answer is out.)
            on.graceful_shutdown();
            while on.accept().await.is_some() {}
            seen
        };
        let on = (browser_client(Wire::Http2).http2_only().no_proxy().cookie_provider(Arc::new(Cookies::default())).build().unwrap(), Wire::Http2);
        let url = format!("{site}/api/v9/channels/1/messages");
        let start = |method| identified(&on, method, &url, discord_headers()).header("Authorization", "TOKEN");
        let asks = async {
            page_load(&on, &site, None).send().await.unwrap();
            page_load(&on, &site, Some(&site)).send().await.unwrap();
            start(Method::GET).send().await.unwrap();
            with_body(start(Method::POST), &Method::POST, None).send().await.unwrap();
            let (context, value) = context_header("chat_input");
            with_body(start(Method::POST).header(context, value), &Method::POST, Some(&json!({ "content": "hi" }))).send().await.unwrap();
        };
        let (seen, ()) = tokio::time::timeout(Duration::from_secs(20), async { tokio::join!(server, asks) }).await.expect("every request is answered");
        let names = |i: usize| seen[i].iter().map(|(name, _)| name.as_str()).filter(|name| *name != "x-discord-timezone").collect::<Vec<_>>();
        let value = |i: usize, name: &str| seen[i].iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str());
        assert_eq!(names(0), [
            "sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform", "upgrade-insecure-requests", "user-agent", "accept", "sec-fetch-site", "sec-fetch-mode", "sec-fetch-user",
            "sec-fetch-dest", "accept-encoding", "accept-language", "priority",
        ]);
        assert_eq!(names(1), [
            "sec-ch-ua-platform", "user-agent", "sec-ch-ua", "sec-ch-ua-mobile", "accept", "sec-fetch-site", "sec-fetch-mode", "sec-fetch-dest", "referer", "accept-encoding",
            "accept-language", "cookie", "cookie",
        ]);
        assert_eq!(names(2), [
            "sec-ch-ua-platform", "authorization", "x-debug-options", "sec-ch-ua", "sec-ch-ua-mobile", "x-super-properties", "x-discord-locale", "user-agent", "accept",
            "sec-fetch-site", "sec-fetch-mode", "sec-fetch-dest", "referer", "accept-encoding", "accept-language", "cookie", "cookie", "priority",
        ]);
        assert_eq!((names(3)[0], value(3, "content-length"), value(4, "content-length")), ("content-length", Some("0"), Some("16")));
        assert_eq!((value(0, "priority"), value(2, "priority"), value(4, "priority")), (Some("u=0, i"), Some("u=1, i"), Some("u=1, i")));
        let known = REQUEST_HEADER_ORDER.map(str::to_ascii_lowercase);
        let place = |name: &&str| known.iter().position(|n| n == name).unwrap_or_else(|| panic!("{name} has no place in the order"));
        for i in 2..5 {
            assert!(names(i).iter().map(place).is_sorted(), "{:?}", names(i));
        }
    }

    /// A connection over HTTP/2 begins with the same frames as Chromium 159's
    /// (2026-12-31): its settings, how much it takes at once, and a request
    /// with a priority and the method, host, scheme and path in that order.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn http2_begins_as_in_a_browser() {
        use tokio::io::AsyncReadExt;
        let mut begins = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        begins.extend([0, 0, 24, 4, 0, 0, 0, 0, 0]);
        for (setting, value) in [(1u16, 65536u32), (2, 0), (4, 6_291_456), (6, 262_144)] {
            begins.extend(setting.to_be_bytes());
            begins.extend(value.to_be_bytes());
        }
        begins.extend([0, 0, 4, 8, 0, 0, 0, 0, 0]);
        begins.extend(15_663_105u32.to_be_bytes());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = browser_client(Wire::Http2).http2_only().no_proxy().build().unwrap();
        let ask = client.get(format!("http://{}/", listener.local_addr().unwrap())).send();
        let read = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0; begins.len() + 16];
            socket.read_exact(&mut bytes).await.unwrap();
            bytes
        };
        let bytes = tokio::select! { bytes = read => bytes, _ = ask => panic!("nobody answered it") };
        let (start, request) = bytes.split_at(begins.len());
        assert_eq!(start, begins);
        // HEADERS, over with this frame, with a priority: after nothing else, alone, as heavy as a request of a page's code.
        assert_eq!((request[3], request[4], &request[5..9], &request[9..14]), (1, 0x25, &[0, 0, 0, 1][..], &[0x80, 0, 0, 0, 219][..]));
        assert_eq!(&request[14..16], [0x82, 0x41], "GET, then the host");
    }

    /// When Discord's edge won't have HTTP/2, what it turned away is asked
    /// again over HTTP/1.1, and so is everything after it. Discord's own
    /// refusals change nothing.
    #[tokio::test]
    async fn a_refused_connection_makes_way_for_another() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Http::at(format!("http://{}/api/v9", listener.local_addr().unwrap()), "TOKEN");
        let answer = |status: &str, body: Value| format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n{body}");
        let forbidden = |code: u64| answer("403 Forbidden", json!({ "message": "no", "code": code }));
        let ask = |n: u8| http.request(Method::GET, if n == 0 { "/a" } else { "/b" }, None);
        let old = |head: &str| head.to_ascii_lowercase().contains("connection: keep-alive");

        let discords = forbidden(50001);
        let (refused, head) = tokio::join!(ask(0), answer_one(&listener, &discords));
        assert_eq!(refused.unwrap_err().downcast_ref::<ApiError>().and_then(|e| e.code), Some(50001));
        assert_eq!(http.line.now().1, Wire::Http2);
        assert!(!old(&head));

        let answers = async {
            let first = answer_one(&listener, &forbidden(40333)).await;
            (first, answer_one(&listener, &answer("200 OK", json!({ "id": "1" }))).await)
        };
        let (taken, (first, second)) = tokio::join!(ask(0), answers);
        assert_eq!(taken.unwrap()["id"], "1");
        assert_eq!(http.line.now().1, Wire::Http1);
        let next = answer("200 OK", json!({}));
        let (_, third) = tokio::join!(ask(1), answer_one(&listener, &next));
        if !cfg!(target_os = "macos") {
            assert_eq!((old(&first), old(&second), old(&third)), (false, true, true));
        }
        // A page of Cloudflare's says the same.
        let new = || Line::new(|wire| browser_client(wire).no_proxy().build().unwrap());
        let over = |line: &Line, wire, status, text: &str| line.turned_away(wire, status, text).map(|on| on.1);
        let line = new();
        assert_eq!(over(&line, Wire::Http2, StatusCode::FORBIDDEN, ""), None);
        assert_eq!(over(&line, Wire::Http2, StatusCode::BAD_GATEWAY, "<html>"), None);
        assert_eq!(over(&line, Wire::Http2, StatusCode::FORBIDDEN, "<html>"), Some(Wire::Http1));
        assert_eq!(over(&line, Wire::Http1, StatusCode::BAD_GATEWAY, "<html>"), None);
        assert_eq!(line.now().1, Wire::Http2, "until HTTP/1.1 is known to be better");
        assert_eq!(over(&line, Wire::Http1, StatusCode::NOT_FOUND, "{}"), None);
        assert_eq!(line.now().1, Wire::Http1);
        assert_eq!(over(&line, Wire::Http2, StatusCode::FORBIDDEN, "<html>"), Some(Wire::Http1), "one that was still on its way");
        assert_eq!(over(&line, Wire::Http1, StatusCode::FORBIDDEN, "<html>"), None);
        assert_eq!(line.now().1, Wire::Http1);
        // What is turned away over both is turned away for something else.
        let line = new();
        assert_eq!(over(&line, Wire::Http2, StatusCode::FORBIDDEN, "<html>"), Some(Wire::Http1));
        assert_eq!(over(&line, Wire::Http1, StatusCode::FORBIDDEN, "<html>"), None);
        assert_eq!(line.now().1, Wire::Http2);
        assert_eq!(over(&line, Wire::Http2, StatusCode::FORBIDDEN, "<html>"), None, "not every time");
    }

    /// What Discord's edge or Discord itself refuses stays refused: a message
    /// goes out over the other way once, and never again by itself.
    #[tokio::test]
    async fn a_refused_message_is_not_sent_again() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Http::at(format!("http://{}/api/v9", listener.local_addr().unwrap()), "TOKEN");
        let sent = std::cell::RefCell::new(Vec::new());
        let refuse = |answer: &str| format!("HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n{answer}");
        let (edge, page, own) = (r#"{"message":"internal network error","code":40333}"#, "<!DOCTYPE html>", r#"{"message":"Missing Permissions","code":50013}"#);
        let answers = async {
            // (The first is tried both ways. After that both are known not to help.)
            for answer in [edge, edge, edge, page, own] {
                let head = answer_one(&listener, &refuse(answer)).await;
                sent.borrow_mut().push(head.split(' ').nth(1).unwrap_or_default().rsplit('/').next().unwrap_or_default().to_string());
            }
            // Anything more would be one too many.
            let head = answer_one(&listener, "").await;
            panic!("sent again: {head}");
        };
        let messages = async {
            for (path, says) in [("/1", TURNED_AWAY), ("/2", TURNED_AWAY), ("/3", TURNED_AWAY), ("/4", "Missing Permissions")] {
                let refused = http.request(Method::POST, path, Some(json!({ "content": "hi" }))).await.unwrap_err();
                assert_eq!(refused.to_string(), format!("Discord returned 403: {says}"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        tokio::select! { _ = answers => {}, _ = messages => {} }
        assert_eq!(*sent.borrow(), ["1", "1", "2", "3", "4"]);
    }

    /// So are the page and the script of it that the build number is looked up in.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn the_page_is_asked_for_as_a_browser_opens_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let page = format!("http://{}/app", listener.local_addr().unwrap());
        let on = (browser_client(Wire::Http1).no_proxy().build().unwrap(), Wire::Http1);
        let mut heads = Vec::new();
        for of in [None, Some(page.as_str())] {
            let ask = crate::fingerprint::page_load(&on, &page, of).send();
            let (answer, head) = tokio::join!(ask, answer_one(&listener, "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"));
            answer.unwrap();
            heads.push(head);
        }
        let names = |head: &str| head.lines().skip(1).filter_map(|line| line.split_once(": ").map(|(name, _)| name.to_string())).collect::<Vec<_>>();
        // (As recorded from Chromium 159 on 2026-12-30.)
        assert_eq!(names(&heads[0]), [
            "Host", "Connection", "sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform", "Upgrade-Insecure-Requests", "User-Agent", "Accept", "Sec-Fetch-Site",
            "Sec-Fetch-Mode", "Sec-Fetch-User", "Sec-Fetch-Dest", "Accept-Encoding", "Accept-Language",
        ]);
        assert_eq!(names(&heads[1]), [
            "Host", "Connection", "sec-ch-ua-platform", "User-Agent", "sec-ch-ua", "sec-ch-ua-mobile", "Accept", "Sec-Fetch-Site", "Sec-Fetch-Mode", "Sec-Fetch-Dest",
            "Referer", "Accept-Encoding", "Accept-Language",
        ]);
        assert!(heads[0].contains("Sec-Fetch-Dest: document\r\n") && heads[1].contains("Sec-Fetch-Dest: script\r\n"));
        assert!(heads[1].contains(&format!("Referer: {page}\r\n")));
    }

    /// A few requests are out to Discord at a time, not dozens.
    #[tokio::test]
    async fn requests_wait_for_a_connection() {
        let limits = Limits::default();
        let mut out = Vec::new();
        for _ in 0..AT_ONCE {
            out.push(turn(&limits, "GET/a").await.unwrap());
        }
        let short = Duration::from_millis(50);
        assert!(tokio::time::timeout(short, turn(&limits, "GET/b")).await.is_err());
        // Only logging out doesn't.
        assert_eq!(ratelimit::route_key(&Method::POST, "/auth/logout"), LOGOUT);
        assert!(matches!(tokio::time::timeout(short, turn(&limits, LOGOUT)).await, Ok(Ok(None))));
        // Discord asks for a pause meanwhile: the next one minds that too.
        let next = async { (turn(&limits, "GET/b").await.map(drop), Instant::now()) };
        let pause = async {
            tokio::time::sleep(short).await;
            limits.limited("GET/b", 0.2, false);
            out.pop();
            Instant::now()
        };
        let ((went, at), paused) = tokio::join!(next, pause);
        assert!(went.is_ok() && at - paused >= Duration::from_millis(200));
    }

    /// Nothing goes out while its route is held, not an account change either.
    #[tokio::test]
    async fn a_held_route_takes_no_request() {
        let http = Http::new(Some("TOKEN".into()));
        // (With its login over, what does get past a hold stops here.)
        http.login_over();
        http.limits.limited("PATCH/users/@me", 600.0, false);
        let (status, body) = http.clone().request_raw(Method::PATCH, "/users/@me", Some(json!({})), &[]).await.unwrap();
        assert_eq!((status, body["message"].as_str()), (429, Some("You are being rate limited.")));
        assert!(body["retry_after"].as_f64().is_some_and(|s| s > 590.0 && s <= 601.0), "{body}");
        let refused = http.request(Method::PATCH, "/users/@me", Some(json!({}))).await.unwrap_err();
        let refused = refused.downcast_ref::<ApiError>().unwrap();
        assert!(refused.status == 429 && refused.retry_after.is_some_and(|wait| wait > Duration::from_secs(590)));
        // A short hold is waited out.
        http.limits.limited("POST/mfa/finish", 0.1, false);
        let asked = Instant::now();
        let went = http.request_raw(Method::POST, "/mfa/finish", None, &[]).await.unwrap_err();
        assert_eq!(went.downcast_ref::<ApiError>().map(|e| e.status), Some(401));
        assert!(asked.elapsed() >= Duration::from_millis(100));
        // The next account's requests are its own.
        assert!(Http::new(Some("OTHER".into())).limits.held("PATCH/users/@me").is_zero());
    }

    /// A 429 holds its route for as long as its answer says, and one that is
    /// about a single message holds nothing, whatever the headers count.
    #[tokio::test]
    async fn a_refusal_says_itself_what_it_holds() {
        let limits = Limits::default();
        let client = browser_client(Wire::Http1).no_proxy().build().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let refuse = |body: Value| {
            let answer = format!("HTTP/1.1 429 Too Many Requests\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset-After: 900\r\nConnection: close\r\n\r\n{body}");
            let (limits, listener, req) = (&limits, &listener, client.post(&url));
            async move {
                let mut trace = None;
                tokio::join!(super::answer(limits, req, "POST/a", &mut trace), answer_one(listener, &answer)).0
            }
        };
        let slowmode = refuse(json!({ "message": "Slowmode", "code": SLOWMODE, "retry_after": 900.0 })).await.unwrap_err();
        assert!(ApiError::slowmode(&slowmode).is_some());
        assert!(limits.held("POST/a").is_zero());
        assert_eq!(refuse(json!({ "message": "You are being rate limited.", "retry_after": 30.0, "global": false })).await.unwrap(), None);
        assert!(limits.held("POST/a") > Duration::from_secs(25) && limits.held("POST/a") <= Duration::from_secs(31));
    }

    /// Discord's IDs for this device are kept when it sets them and are there
    /// again after a restart; its other cookies aren't.
    #[test]
    fn lasting_cookies_outlive_the_run() {
        static KEPT: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let uri = wreq::Uri::from_static("https://discord.com/api/v9/users/@me");
        let sent = |cookies: &Cookies| match cookies.cookies(&uri, wreq::Version::HTTP_11) {
            wreq::cookie::Cookies::Compressed(all) => all.to_str().unwrap().to_owned(),
            _ => String::new(),
        };
        let set = |cookies: &Cookies, lines: &[&'static str]| {
            let lines: Vec<_> = lines.iter().map(|line| wreq::header::HeaderValue::from_static(line)).collect();
            cookies.set_cookies(&mut lines.iter(), &uri);
        };
        let run = Cookies::default();
        run.keep.set(|lasting| KEPT.lock().unwrap().push(lasting)).unwrap();
        set(&run, &[
            "__dcfduid=one; Expires=Sat, 27-Dec-2031 21:58:58 GMT; Max-Age=157680000; Secure; HttpOnly; Path=/; SameSite=Lax",
            "__sdcfduid=two; Max-Age=157680000; Secure; HttpOnly; Path=/; SameSite=Lax",
        ]);
        set(&run, &["_cfuvid=run; HttpOnly; SameSite=None; Secure; Path=/; Domain=discord.com"]);
        assert_eq!(sent(&run), "__dcfduid=one; __sdcfduid=two; _cfuvid=run");
        let kept = KEPT.lock().unwrap().clone();
        assert_eq!(kept.len(), 1, "told once, when they came: {kept:?}");
        let next = Cookies::default();
        next.restore(&kept[0]);
        assert_eq!(sent(&next), "__dcfduid=one; __sdcfduid=two");
        assert_eq!(next.lasting(), kept[0]);
        // Out of date, or not cookies at all: nothing comes of it.
        let other = Cookies::default();
        other.restore("not a cookie\n__dcfduid=old; Expires=Sat, 27-Dec-2020 21:58:58 GMT; Path=/");
        assert_eq!(sent(&other), "");
    }

    /// Discord takes the connection and its headers as they are: one question,
    /// without an account. For after a change to either, and for when Discord
    /// answers everything with 403 "internal network error":
    /// `cargo test -p discord --lib -- --ignored`.
    #[tokio::test]
    #[ignore = "asks Discord"]
    async fn discord_takes_the_connection() {
        for wire in [Wire::Http2, Wire::Http1] {
            let on = (browser_client(wire).build().unwrap(), wire);
            let answer = identified(&on, Method::GET, &format!("{API_BASE}/experiments"), discord_headers()).send().await.unwrap();
            println!("{:?} {}", answer.version(), answer.status());
            assert_eq!((answer.status(), answer.version() == wreq::Version::HTTP_2), (StatusCode::OK, wire == Wire::Http2));
        }
    }

    /// Requests carry what a browser adds to a page's own API calls, and the
    /// origin only on writes.
    #[test]
    fn requests_carry_a_browsers_headers() {
        let h = discord_headers();
        let get = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).map(String::from);
        assert_eq!(get("sec-fetch-site").as_deref(), Some("same-origin"));
        assert_eq!(get("sec-fetch-mode").as_deref(), Some("cors"));
        assert_eq!(get("sec-fetch-dest").as_deref(), Some("empty"));
        assert!(get("origin").is_none());
        if cfg!(windows) {
            assert_eq!(get("sec-ch-ua-platform").as_deref(), Some("\"Windows\""));
            assert_eq!(get("sec-ch-ua-mobile").as_deref(), Some("?0"));
            assert!(get("sec-ch-ua").is_some_and(|v| v.contains("\"Google Chrome\";v=\"")));
        }
        assert!(sends_origin(&Method::POST) && sends_origin(&Method::PATCH) && sends_origin(&Method::DELETE));
        assert!(!sends_origin(&Method::GET) && !sends_origin(&Method::HEAD));
    }

    /// The login page may only reach Discord's API, over https and by name.
    #[test]
    fn the_login_page_reaches_only_discords_api() {
        assert!(api_url("https://discord.com/api/v9/auth/login").is_some());
        assert!(api_url("https://discord.com/api/v10/experiments?with_guild_experiments=true").is_some());
        for wrong in [
            "http://discord.com/api/v9/auth/login",
            "https://discord.com.evil.example/api/v9/auth/login",
            "https://evil.example/api/v9/auth/login",
            "https://discord.com:8443/api/v9/auth/login",
            "https://user@discord.com/api/v9/auth/login",
            "https://discord.com/api/auth/login",
            "https://discord.com/api/v/auth/login",
            "https://discord.com/apiv9/auth/login",
            "https://discord.com/login",
            "https://cdn.discordapp.com/api/v9/x",
            "not a url",
        ] {
            assert!(api_url(wrong).is_none(), "{wrong} was let through");
        }
    }

    /// The page says what its request is about; who sends it, from where and
    /// over what is RustCord's to say, as a browser's is the browser's.
    #[test]
    fn the_login_pages_headers_are_its_own_but_not_the_identity() {
        let _turn = crate::fingerprint::identity_turn();
        let page = PageRequest {
            method: "POST".into(),
            url: "https://discord.com/api/v9/auth/login".into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("X-Fingerprint".into(), "123.abc".into()),
                ("X-Captcha-Key".into(), "answer".into()),
                ("X-Super-Properties".into(), "the page's".into()),
                ("X-Discord-Locale".into(), "de".into()),
                ("User-Agent".into(), "the page's".into()),
                ("Cookie".into(), "a=b".into()),
                ("Sec-Ch-Ua".into(), "the page's".into()),
                ("Accept-Language".into(), "xx".into()),
                ("Host".into(), "evil.example".into()),
                ("X-HTTP-Method-Override".into(), "DELETE".into()),
            ],
            body: Some("{}".into()),
            referrer: Some("https://discord.com/login".into()),
        };
        let h = page_headers(&page, discord_headers());
        let all = |name: &str| h.get_all(name).iter().map(|v| v.to_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
        assert_eq!(all("content-type"), ["application/json"]);
        assert_eq!(all("x-fingerprint"), ["123.abc"]);
        assert_eq!(all("x-captcha-key"), ["answer"]);
        // The page's language is the one RustCord reports from then on anyway,
        // and it is sent once.
        assert_eq!(all("x-discord-locale"), ["de"]);
        assert_eq!(all("x-super-properties"), [crate::fingerprint::super_properties()]);
        assert_eq!(all("accept-language"), [crate::fingerprint::accept_language()]);
        assert_eq!(all("referer"), ["https://discord.com/login"]);
        for theirs in ["user-agent", "cookie", "host", "x-http-method-override"] {
            assert!(h.get(theirs).is_none(), "the page set {theirs}");
        }
        assert!(all("sec-ch-ua").iter().all(|v| v != "the page's"));

        // A text body without a type goes out as a browser types it; an
        // address elsewhere is no referer.
        let bare = PageRequest { headers: vec![], referrer: Some("https://evil.example/".into()), ..page };
        let h = page_headers(&bare, discord_headers());
        assert_eq!(h.get("content-type").and_then(|v| v.to_str().ok()), Some("text/plain;charset=UTF-8"));
        assert_eq!(h.get("referer").and_then(|v| v.to_str().ok()), Some("https://discord.com/channels/@me"));
        assert!(page_headers(&PageRequest { body: None, ..bare }, discord_headers()).get("content-type").is_none());
    }

    /// Paths in the log leave out what could tell an account or a code.
    #[test]
    fn logged_paths_name_no_ids_or_codes() {
        assert_eq!(path_shape("/api/v9/users/123456789012345678/profile?with_mutual_guilds=true"), "/api/v9/users/:id/profile");
        assert_eq!(path_shape("/api/v9/users/@me/remote-auth/login"), "/api/v9/users/@me/remote-auth/login");
        assert_eq!(path_shape("/api/v9/users/@me/settings-proto/1"), "/api/v9/users/@me/settings-proto/1");
        assert_eq!(path_shape("/api/v9/auth/verify/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), "/api/v9/auth/verify/…");
        assert_eq!(path_shape("/api/v9/invites/TgKP2PYwc8"), "/api/v9/invites/…");
        assert_eq!(path_shape("/api/v9/entitlements/gift-codes/Ab3dEf"), "/api/v9/entitlements/gift-codes/…");
        // Codes that look like route words.
        assert_eq!(path_shape("/api/v9/invites/friends123?with_counts=true"), "/api/v9/invites/…");
        assert_eq!(path_shape("/api/v9/guilds/templates/hangout"), "/api/v9/guilds/templates/…");
        assert_eq!(path_shape("/api/v9/channels/123456789012345678/invites"), "/api/v9/channels/:id/invites");
    }

    /// A sign-in's login is taken from Discord's answer, and nothing else is.
    #[test]
    fn the_login_is_read_from_sign_in_answers_only() {
        let answer = |status: u16, body: &str| PageAnswer { status, status_text: String::new(), headers: vec![], body: body.into(), base64: false };
        let signed_in = answer(200, r#"{"user_id":"1","token":"mfa.aaaaaaaaaaaaaaaaaaaa","user_settings":{"locale":"pt-BR","theme":"dark"},"required_actions":["update_password","<b>"]}"#);
        let login = signed_in.login("https://discord.com/api/v9/auth/login").unwrap();
        assert_eq!(login.token, "mfa.aaaaaaaaaaaaaaaaaaaa");
        assert_eq!(login.locale.as_deref(), Some("pt-BR"));
        assert_eq!(login.required_actions, ["update_password"]);
        assert!(signed_in.login("https://discord.com/api/v9/auth/mfa/totp").is_some());
        // Not a sign-in, not a success, or no login in it.
        assert!(signed_in.login("https://discord.com/api/v9/users/@me").is_none());
        assert!(signed_in.login("https://evil.example/api/v9/auth/login").is_none());
        assert!(answer(400, r#"{"token":"mfa.aaaaaaaaaaaaaaaaaaaa"}"#).login("https://discord.com/api/v9/auth/login").is_none());
        assert!(answer(200, r#"{"suspended_user_token":"aaaaaaaaaaaaaaaaaaaaaa"}"#).login("https://discord.com/api/v9/auth/login").is_none());
        assert!(answer(200, r#"{"encrypted_token":"aaaaaaaaaaaaaaaaaaaaaa"}"#).login("https://discord.com/api/v9/users/@me/remote-auth/login").is_none());
        assert!(answer(200, r#"{"mfa":true,"ticket":"t"}"#).login("https://discord.com/api/v9/auth/login").is_none());
        assert!(answer(200, r#"{"token":"short"}"#).login("https://discord.com/api/v9/auth/login").is_none());
    }

    /// What the page gets of a sign-in route's answer never holds a login.
    #[test]
    fn a_login_in_an_answer_that_doesnt_sign_in_is_taken_out() {
        let answer = |status: u16, body: &str| PageAnswer { status, status_text: String::new(), headers: vec![], body: body.into(), base64: false };
        let login = "https://discord.com/api/v9/auth/login";
        let refused = answer(400, r#"{"message":"x","token":"aaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#).for_page(login);
        let body: Value = serde_json::from_str(&refused.body).unwrap();
        assert_eq!(body, json!({ "message": "x" }));
        // Nothing else changes: other routes, and answers without one.
        let captcha = r#"{"captcha_key":["captcha-required"],"captcha_rqtoken":"r"}"#;
        assert_eq!(answer(400, captcha).for_page(login).body, captcha);
        let elsewhere = r#"{"token":"aaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
        assert_eq!(answer(200, elsewhere).for_page("https://discord.com/api/v9/experiments").body, elsewhere);
        // Read as a browser reads it: past a byte order mark.
        let marked = answer(200, "\u{feff}{\"token\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}");
        assert_eq!(marked.login(login).map(|l| l.token).as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert_eq!(answer(401, "\u{feff}{\"token\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"code\":0}").for_page(login).body, r#"{"code":0}"#);
        // What can't be read can't be checked: it reaches the page empty.
        let unreadable = answer(503, "<html>token aaaaaaaaaaaaaaaaaaaaaaaaaaaa</html>").for_page(login);
        assert_eq!((unreadable.status, unreadable.body.as_str()), (503, ""));
        let mut binary = answer(200, "AAEC");
        binary.base64 = true;
        let binary = binary.for_page(login);
        assert!(binary.body.is_empty() && !binary.base64);
        assert_eq!(answer(204, "").for_page(login).body, "");
    }

    /// The page has no login of its own to send, and RustCord's is never added.
    #[tokio::test]
    async fn a_page_request_with_a_login_is_refused() {
        let req = PageRequest {
            method: "GET".into(),
            url: "https://discord.com/api/v9/users/@me".into(),
            headers: vec![("authorization".into(), "someone's".into())],
            body: None,
            referrer: None,
        };
        assert!(page_request(&req).await.unwrap_err().to_string().contains("login of its own"));
        let elsewhere = PageRequest { url: "https://example.com/api/v9/users/@me".into(), headers: vec![], ..req };
        assert!(page_request(&elsewhere).await.is_err());
    }

    /// A token Discord replaced reaches the copies tasks already hold.
    #[test]
    fn replaced_token_reaches_every_copy() {
        let http = Http::new(Some("old".into()));
        let held = http.clone();
        http.set_token("new".into());
        assert_eq!(held.token().as_deref(), Some("new"));
        // Another session's client keeps its own.
        assert_eq!(Http::new(Some("other".into())).token().as_deref(), Some("other"));
    }

    /// As on Discord's website, a new session's requests wait for READY, and
    /// go out with the login token it brought.
    #[tokio::test(start_paused = true)]
    async fn a_new_sessions_requests_wait_for_ready() {
        let http = Http::for_session("old".into());
        let early = {
            let http = http.clone();
            tokio::spawn(async move {
                http.until_ready().await;
                http.token()
            })
        };
        tokio::time::sleep(READY_WITHIN / 2).await;
        assert!(!early.is_finished());
        http.set_token("new".into());
        http.set_session_live(true);
        assert_eq!(early.await.unwrap().as_deref(), Some("new"));

        // Once is enough: nothing waits while the gateway reconnects, and
        // clients without a gateway never do.
        let start = tokio::time::Instant::now();
        http.set_session_live(false);
        http.until_ready().await;
        Http::new(Some("other".into())).until_ready().await;
        assert_eq!(start.elapsed(), Duration::ZERO);

        // A gateway that can't be reached holds them up only so long.
        let http = Http::for_session("tok".into());
        http.until_ready().await;
        assert_eq!(start.elapsed(), READY_WITHIN);
        http.until_ready().await;
        assert_eq!(start.elapsed(), READY_WITHIN);

        // A login the gateway refuses isn't used for what waited.
        let http = Http::for_session("dead".into());
        http.login_over();
        http.until_ready().await;
        assert!(http.authorization().is_err());
        assert_eq!(start.elapsed(), READY_WITHIN);
    }

    /// Discord's plain 401 ends the login once the session is up, and from
    /// then on nothing is sent with it (#153).
    #[test]
    fn a_refused_login_is_not_used_again() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let http = Http::new(Some("tok".into()));
        let told = std::sync::Arc::new(AtomicU32::new(0));
        let count = told.clone();
        http.on_login_refused(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        // Before READY: a retired token READY may be replacing. Not acted on.
        let (sent, live) = http.authorization().unwrap();
        http.refused_with(sent.as_deref(), live);
        assert!(!http.login_refused());
        // Sent with a token that has since been replaced: not this login's.
        http.set_session_live(true);
        http.refused_with(Some("older"), true);
        assert!(!http.login_refused());
        // Sent with this login while the session was up: it's over, once.
        let (sent, live) = http.clone().authorization().unwrap();
        http.refused_with(sent.as_deref(), live);
        http.refused_with(sent.as_deref(), live);
        assert!(http.login_refused() && http.clone().login_refused());
        assert_eq!(told.load(Ordering::Relaxed), 1);
        let e = http.authorization().unwrap_err();
        assert_eq!(e.downcast_ref::<ApiError>().map(|a| (a.status, a.code)), Some((401, Some(0))));
        // Only the plain 401 counts: a 2FA prompt leaves the login alone.
        assert!(is_dead_login(StatusCode::UNAUTHORIZED, Some(0)));
        assert!(!is_dead_login(StatusCode::UNAUTHORIZED, Some(60003)) && !is_dead_login(StatusCode::UNAUTHORIZED, None));
        assert!(!is_dead_login(StatusCode::FORBIDDEN, Some(0)));
    }

    /// The request Discord web made for `hello has:forward has:sound
    /// before:2026-12-01 after:2026-11-01 during:2026-11-15 pinned:false
    /// authorType:bot` (2026-12-04).
    #[test]
    fn a_search_asks_like_discord_web() {
        let q = SearchQuery {
            content: "hello".into(),
            has: vec!["snapshot".into(), "sound".into()],
            max_id: Some(Id(1571676173107200000)),
            min_id: Some(Id(1571313785241600000)),
            pinned: Some(false),
            author_type: vec!["bot".into()],
            ..Default::default()
        };
        assert_eq!(
            q.to_query_string(),
            "content=hello&has=snapshot&has=sound&max_id=1571676173107200000&min_id=1571313785241600000&pinned=false&author_type=bot&sort_by=timestamp&sort_order=desc&offset=0"
        );
    }

    /// Discord web's GIF picker requests (2026-12-06), apart from the clip
    /// format (`webm` there).
    #[test]
    fn gif_requests_ask_like_discord_web() {
        let format = match std::env::consts::OS {
            "windows" | "linux" => "mp4",
            _ => "gif",
        };
        assert_eq!(gif_path(GifList::FirstPage, "en-US"), format!("/gifs/trending?locale=en-US&media_format={format}"));
        assert_eq!(gif_path(GifList::Trending, "en-GB"), format!("/gifs/trending-gifs?media_format={format}&locale=en-GB"));
        assert_eq!(gif_path(GifList::Search("hello"), "en-US"), format!("/gifs/search?q=hello&media_format={format}&locale=en-US"));
        // What web put on the wire for `it's ok!*()~é`.
        let path = gif_path(GifList::Search("it's ok!*()~é"), "en-US");
        let url = reqwest::Url::parse(&format!("{API_BASE}{path}")).unwrap();
        assert_eq!(url.query().unwrap(), format!("q=it%27s%20ok!*()~%C3%A9&media_format={format}&locale=en-US"));
    }

    /// A file from disk goes out whole, with the length given up front
    /// (storage upload links want Content-Length, not chunks). One that grew
    /// after its size was taken (the app's own log) sends what it held then.
    #[test]
    fn a_file_on_disk_is_sent_whole_with_its_length() {
        use std::io::{Read, Write};
        let data: Vec<u8> = (0..700_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let path = std::env::temp_dir().join(format!("obsidian-upload-test-{}.bin", std::process::id()));
        std::fs::write(&path, &data).unwrap();
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"a line logged since").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 65536];
            let body_at = loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&got[..body_at]).to_lowercase();
            let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().trim().parse().unwrap();
            while got.len() < body_at + len {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
            s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").unwrap();
            (head, got[body_at..].to_vec())
        });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let status = rt.block_on(async {
            reqwest::Client::new()
                .put(format!("http://127.0.0.1:{port}/upload"))
                .header("Content-Length", data.len().to_string())
                .body(file_body(path.clone(), data.len() as u64))
                .send()
                .await
                .unwrap()
                .status()
        });
        let (head, body) = server.join().unwrap();
        std::fs::remove_file(&path).ok();
        assert!(status.is_success());
        assert!(!head.contains("transfer-encoding"), "sent in chunks: {head}");
        assert!(body == data, "the file arrived changed");
    }

    #[test]
    fn invite_codes_from_what_people_paste() {
        assert_eq!(invite_code("hTKzmak").as_deref(), Some("hTKzmak"));
        assert_eq!(invite_code(" https://discord.gg/hTKzmak ").as_deref(), Some("hTKzmak"));
        assert_eq!(invite_code("https://discord.com/invite/wumpus-friends?event=1").as_deref(), Some("wumpus-friends"));
        assert_eq!(invite_code("discord.gg/abc/").as_deref(), Some("abc"));
        assert_eq!(invite_code("../../users/@me"), None);
        assert_eq!(invite_code(""), None);
    }

    #[test]
    fn logged_paths_have_no_query() {
        assert_eq!(log_path("/guilds/1/messages/search?content=private%20words"), "/guilds/1/messages/search");
        assert_eq!(log_path("/users/@me"), "/users/@me");
    }

    #[test]
    fn leave_group_path_formats_silent_flag() {
        assert_eq!(leave_group_path(Id(42), false), "/channels/42?silent=false");
        assert_eq!(leave_group_path(Id(42), true), "/channels/42?silent=true");
    }

    #[test]
    fn invite_lookups_are_web_shaped() {
        assert_eq!(invite_lookup_path("rust", None, None, None).as_deref(), Some("/invites/rust?with_counts=true&with_expiration=true&with_permissions=true"));
        assert_eq!(
            invite_lookup_path("a-B9", Some(Id(1)), Some(Id(2)), Some(Id(3))).as_deref(),
            Some("/invites/a-B9?with_counts=true&with_expiration=true&guild_scheduled_event_id=1&target_channel_id=2&target_message_id=3&with_permissions=true")
        );
        assert_eq!(invite_lookup_path("../users/@me", None, None, None), None);
        assert_eq!(invite_lookup_path("", None, None, None), None);
        assert_eq!(gift_path("Ab3dEf").as_deref(), Some("/entitlements/gift-codes/Ab3dEf"));
        assert_eq!((gift_path("../../users/@me"), gift_path("")), (None, None));
    }

    /// What web's client sends with a click on a person: where it was, and for
    /// a friend request the marks it carries, the same again after a captcha.
    #[test]
    fn clicks_on_people_say_where_they_were() {
        use base64::Engine;
        let read = |header: (&str, String)| {
            assert_eq!(header.0, "X-Context-Properties");
            String::from_utf8(base64::engine::general_purpose::STANDARD.decode(header.1).unwrap()).unwrap()
        };
        assert_eq!(read(context_header("ContextMenu")), r#"{"location":"ContextMenu"}"#);
        assert_eq!(context(&[]).1, "e30=");
        assert_eq!(FriendRequest::default().body(), json!({}));
        assert_eq!(FriendRequest { suggested: true, stranger: false }.body(), json!({ "from_friend_suggestion": true }));
        assert_eq!(FriendRequest { suggested: false, stranger: true }.body(), json!({ "confirm_stranger_request": true }));
    }

    #[test]
    fn invites_are_asked_for_like_discord_webs() {
        let window = |opening| InviteRequest::Window { max_age: 604_800, max_uses: 0, temporary: false, opening }.body().to_string();
        assert_eq!(window(true), r#"{"validate":null,"max_age":604800,"max_uses":0,"temporary":false,"flags":0}"#);
        assert_eq!(window(false), r#"{"max_age":604800,"max_uses":0,"temporary":false,"flags":0}"#);
        assert_eq!(InviteRequest::ForOne.body().to_string(), r#"{"max_uses":1,"unique":true}"#);
    }

    #[test]
    fn a_locked_account_is_told_from_a_wrong_password() {
        let answer = |status: u16, body: &str| PageAnswer { status, status_text: String::new(), headers: vec![], body: body.into(), base64: false };
        let login = "https://discord.com/api/v9/auth/login";
        let refused = |code: &str| format!(r#"{{"code":50035,"message":"Invalid Form Body","errors":{{"login":{{"_errors":[{{"code":"{code}","message":"x"}}]}}}}}}"#);
        assert!(answer(400, &refused("ACCOUNT_COMPROMISED_RESET_PASSWORD")).wants_new_password(login));
        assert!(!answer(400, &refused("INVALID_LOGIN")).wants_new_password(login));
        // Only a sign-in's refusal says so.
        assert!(!answer(400, &refused("ACCOUNT_COMPROMISED_RESET_PASSWORD")).wants_new_password("https://discord.com/api/v9/experiments"));
        assert!(!answer(200, &refused("ACCOUNT_COMPROMISED_RESET_PASSWORD")).wants_new_password(login));
        assert!(!answer(503, "<html>").wants_new_password(login));
    }

    #[test]
    fn ordered_json_keeps_the_order() {
        let s = ordered_json(&[("location", json!("Invite Button Embed")), ("location_guild_id", Value::Null), ("location_channel_id", json!("5")), ("location_channel_type", json!(1))]);
        assert_eq!(s, r#"{"location":"Invite Button Embed","location_guild_id":null,"location_channel_id":"5","location_channel_type":1}"#);
        assert_eq!(ordered_json(&[]), "{}");
    }

    #[test]
    fn api_errors_keep_their_text_and_code() {
        let e: anyhow::Error = ApiError { status: 400, code: Some(STRANGER_REQUEST_NEEDS_CONFIRMATION), message: "Confirm it".into(), retry_after: None, answer: Default::default() }.into();
        assert_eq!(ApiError::code_of(&e), Some(80013));
        assert_eq!(format!("{e:#}"), "Discord returned 400: Confirm it");
        // Through added context too.
        let e = e.context("adding a friend");
        assert_eq!(ApiError::code_of(&e), Some(80013));
        assert_eq!(ApiError::code_of(&anyhow!("couldn't reach Discord")), None);
    }
}

/// One page of a channel's pins (see [`Http::pins`]).
#[derive(Debug, Clone, Default)]
pub struct PinsPage {
    pub messages: Vec<Message>,
    /// The page's last pin time: where the next page starts.
    pub last_pinned_at: Option<String>,
    pub has_more: bool,
}

/// Discord's `pinned_at` (`2026-12-14T18:48:00.123456+00:00`) as JavaScript's
/// `Date.toISOString()` writes it, which is how Discord web sends `before`:
/// milliseconds and a `Z`. Other shapes are kept as they are.
fn js_iso(ts: &str) -> String {
    let Some(base) = ts.strip_suffix("+00:00").or_else(|| ts.strip_suffix('Z')) else { return ts.to_string() };
    let (secs, frac) = base.split_once('.').unwrap_or((base, ""));
    let ms: String = frac.chars().chain(std::iter::repeat('0')).take(3).collect();
    format!("{secs}.{ms}Z")
}

#[test]
fn pin_times_read_like_javascript() {
    assert_eq!(js_iso("2026-12-14T18:48:00.123456+00:00"), "2026-12-14T18:48:00.123Z");
    assert_eq!(js_iso("2026-12-14T18:48:00+00:00"), "2026-12-14T18:48:00.000Z");
    assert_eq!(js_iso("2026-12-14T18:48:00.5Z"), "2026-12-14T18:48:00.500Z");
    assert_eq!(js_iso("2026-12-14T19:48:00+01:00"), "2026-12-14T19:48:00+01:00");
}

