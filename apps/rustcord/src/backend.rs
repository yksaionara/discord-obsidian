//! Background tokio runtime that owns all networking. The UI thread talks to it
//! with [`Command`]s and receives [`Event`]s.

use discord::gateway::{self, GatewayCommand, GatewayEvent};
use discord::model::{Id, Message, OutgoingMessage, ReactionEmoji, UserProfile};
use discord::Http;
use eframe::egui;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

/// What the Spotify controller asks for.
#[derive(Clone, Debug)]
pub enum SpotifyRequest {
    State,
    Playlists,
    Do(discord::spotify::Command),
}

/// Where a reaction was clicked, in Discord web's words (sent with it).
pub mod react_from {
    /// A reaction under the message.
    pub const INLINE: &str = "Message Inline Button";
    /// The quick reactions on the hover bar.
    pub const HOVER_BAR: &str = "Message Hover Bar";
    pub const PICKER: &str = "Message Reaction Picker";
    pub const CONTEXT_MENU: &str = "Message Context Menu";
    /// Discord's default: the "+:name:" shortcut.
    pub const MESSAGE: &str = "Message";
    /// A forum post's bar under its first message.
    pub const FORUM_TOOLBAR: &str = "Forum Toolbar";
}

/// A request to Discord that can be sent again: `Command::Api`, or
/// `Command::ApiContext` with its `context`.
pub struct ApiRequest {
    pub tag: String,
    pub method: reqwest::Method,
    pub path: String,
    pub body: Option<serde_json::Value>,
    pub context: Option<serde_json::Value>,
}

pub enum Command {
    /// Start a session (at launch, on a switch of account, on Ctrl+R),
    /// replacing the one before. Its events carry `session`, so the app can
    /// ignore what a replaced session still sends.
    Login { session: u64, account: Option<Id>, token: String },
    /// Discord replaced the session's login token: requests use this one now.
    Token(String),
    /// Log out: the session is ended at Discord too (as its own client does), so
    /// the token is worth nothing afterwards. `done` hears when Discord has
    /// answered (or couldn't be reached), for a caller about to close the app.
    Logout { done: Option<std::sync::mpsc::Sender<()>> },
    /// The app is closing: end the call and close the gateway connection
    /// (what came before this, a last voice state, goes out first). `done`
    /// hears when the connection has closed, or after 1.2 s at most.
    Quit { done: std::sync::mpsc::Sender<()> },
    /// Discord's gateway ended the login (4004): what ran for it stops
    /// (presence, the registry's hellos) without a logout call, which would
    /// only be refused.
    SessionOver,
    /// End another saved account's session at Discord (it logged out from
    /// Manage Accounts while not the active one).
    EndSession { token: String, done: Option<std::sync::mpsc::Sender<()>> },
    /// `size` messages of a channel's history ([`crate::store::Page::size`]).
    /// `request`: the answer's number ([`crate::store::Store::page_asked`]).
    FetchMessages { channel: Id, page: crate::store::Page, size: usize, request: u64 },
    /// Read a channel's saved history from disk for the UI (off its thread).
    LoadCachedMessages { account: Id, channel: Id },
    /// Messages around one (paced like history), answered as `Event::Api`.
    FetchAround { tag: String, channel: Id, around: Id, limit: u8 },
    Send(OutgoingMessage),
    /// Hand a message to Discord's scheduler, to be sent at `at` (an ISO
    /// time); answered as `Event::Api`.
    Schedule { tag: String, message: OutgoingMessage, at: String },
    /// `mentions`: whom it may ping, when not everyone its text names.
    Edit { channel: Id, id: Id, content: String, mentions: Option<discord::model::AllowedMentions> },
    Delete { channel: Id, id: Id },
    Typing(Id),
    /// `burst`: a Super Reaction; `location`: where it was clicked, in
    /// Discord web's words (see `react_from`).
    React { channel: Id, msg: Id, emoji: ReactionEmoji, add: bool, burst: bool, location: &'static str },
    Pin { channel: Id, msg: Id, pinned: bool },
    /// `ask`: what the place that shows it needs (`ProfilePlace::asks`).
    FetchProfile { user: Id, guild: Option<Id>, ask: discord::http::ProfileAsk },
    OpenDm(Id),
    /// Download a file (audio attachments).
    FetchBytes(String),
    /// A file card's Download: ask where (the save dialog), then stream the
    /// attachment there.
    SaveAttachment { url: String, name: String },
    /// Change status / custom status live (op 3) and save it to the account.
    /// `emoji`: the custom status's emoji as presence carries it
    /// (`presence::status_emoji`). `current`: the account's settings, if known.
    SetStatus { status: String, custom: Option<discord::settings_proto::CustomStatus>, emoji: serde_json::Value, current: Option<discord::settings_proto::RawSettings> },
    /// The account's status settings changed elsewhere (another device): your
    /// presence follows, as Discord web's does.
    PresenceSettings(crate::presence::Settings),
    /// Mark read up to `msg`, as Discord's web client does: three seconds
    /// after the first unread message, with whatever is the newest by then
    /// (so a busy chat you're reading is one request, not one per message).
    /// `at_once`: without the wait, as it does for "Mark As Read" in a menu
    /// and for a channel you were mentioned in. `viewed`, `flags`: see
    /// `Http::ack`.
    Ack { channel: Id, msg: Id, viewed: Option<u16>, flags: Option<u8>, at_once: bool },
    /// The mark still waiting for `channel` isn't needed: you wrote there,
    /// which marks it read.
    AckDrop(Id),
    /// Mark unread from `msg`.
    AckManual { channel: Id, msg: Id, mentions: u32 },
    /// Accept/add (true) or remove/decline (false) a relationship.
    /// `location`: where the click was, as Discord's client names it
    /// ("Friends", "User Profile", "DM Channel", "Context Menu").
    /// Friend-list changes go out one at a time, paced (see `relationship_queue`).
    Relationship { user: Id, add: bool, location: &'static str },
    /// Accept a stranger's friend request once you've confirmed it (Discord's
    /// "Accept friend request?" pop-up).
    AcceptStranger { user: Id },
    /// Friends → Suggestions' Accept: a friend request marked as from a suggestion.
    AcceptSuggestion { user: Id },
    /// Add a friend again, with the captcha the person solved for it
    /// (`stranger`: the request was confirmed as a stranger's).
    AddFriendSolved { user: Id, captcha: discord::model::CaptchaAnswer, request: discord::http::FriendRequest },
    /// Block someone, or unblock them, in the friend-list queue like the rest.
    /// Answered as `Event::Api` under `tag`; `location` as in `Relationship`.
    Block { tag: String, user: Id, on: bool, location: &'static str },
    /// Subscribe to a server's member list for a channel (op 37), first
    /// `windows` × 100 rows.
    SubscribeMembers { guild: Id, channel: Id, windows: usize },
    /// Ask for a server's events as they happen without opening it (the
    /// server of the call you're in): see `guild_subscription`.
    SubscribeGuild(Id),
    /// A page of a channel's pins: the newest, or those pinned `before`
    /// the given `pinned_at`.
    FetchPins { channel: Id, before: Option<String> },
    /// Tell Discord you've seen a channel's newest pins.
    AckPins(Id),
    /// The server card behind a server tag.
    FetchGuildProfile(Id),
    EditChannel { channel: Id, patch: serde_json::Value },
    DeleteChannel(Id),
    CreateChannel { guild: Id, body: serde_json::Value },
    /// "Add a Server": create one or join one by invite (with a solved
    /// captcha when Discord asked for one). Answered as `Event::AddServer`.
    AddServer { request: crate::features::AddServerRequest, captcha: Option<discord::model::CaptchaAnswer> },
    /// Look up the invite under `key` (`invites::lookup_path`), once, for a
    /// message's card (`card`: not sent while the route is held) or a
    /// clicked link. Answered as `Event::InviteLookedUp`.
    LookupInvite { key: String, path: String, card: bool },
    /// Look up the gift `code`, once, for a card; `agreement`: ask for its
    /// subscription's terms too (your own gifts and ones with a message, as
    /// web does). Answered as `Event::GiftLookedUp`.
    LookupGift { code: String, agreement: bool },
    /// Claim the gift `code`, found in `channel`. Answered as `Event::GiftClaimed`.
    ClaimGift { code: String, channel: Id },
    /// An invite to a channel: expiry in seconds (0 = never), uses (0 = no
    /// limit), and "Invite a Guest" (temporary membership).
    /// `location`: what web's client calls the place it's made from.
    /// `to`: whom the answer is for, when it's sent to someone as it comes.
    CreateInvite { channel: Id, to: Option<Id>, invite: discord::http::InviteRequest, location: &'static str },
    /// The invite modal's per-friend "Invite": the link sent as a message to
    /// their DM (opened first when there isn't one yet), like Discord does.
    /// `location`: what web's client calls the place it's sent from.
    SendInvite { user: Id, dm: Option<Id>, content: String, nonce: String, location: &'static str },
    /// Changes to your own settings for servers: `{server id: change}`;
    /// `notify`: the server whose notification change this carries (shown
    /// already, so it hears back either way).
    GuildSettings { guilds: serde_json::Value, notify: Option<Id> },
    LeaveGuild(Id),
    /// Leave a group DM (or close a DM); `silent` suppresses the system leave message.
    LeaveGroup { channel: Id, silent: bool },
    /// Accept (true) / ignore a message request.
    AnswerRequest { channel: Id, accept: bool },
    FetchRequestPreviews(Vec<Id>),
    /// A friend request by username (Friends → Add Friend), with the answer
    /// to the captcha Discord asked for on the first try.
    /// `note`: Add Friend's optional message (it shows in your DM if they accept).
    SendFriendRequest { name: String, note: Option<String>, captcha: Option<discord::model::CaptchaAnswer> },
    /// Game names / icons for Game Collection.
    FetchApps(Vec<Id>),
    /// Ignore someone (Discord's "Ignore"), or stop ignoring them.
    /// `location` as in `Relationship`.
    Ignore { user: Id, on: bool, location: &'static str },
    /// Op 8: member info (roles, nickname) for these users in a server, and
    /// (with `presences`) whether they're online.
    RequestMembers { guild: Id, users: Vec<Id>, presences: bool },
    /// `query` is the search box's text (it names the results); `filters`
    /// what it asks Discord for.
    /// `dms`: across all your DMs rather than in `guild` or `channel`.
    Search { guild: Option<Id>, channel: Id, dms: bool, query: String, filters: discord::http::SearchQuery },
    /// Recent mentions for the inbox: 25 before `before`, in `guild` (or
    /// every server), with @role / @everyone ones or not.
    FetchMentions { before: Option<Id>, guild: Option<Id>, roles: bool, everyone: bool },
    /// Take a mention off the Inbox's list (its Mark As Read).
    DeleteMention(Id),
    /// Trending GIFs (None) or a GIF search.
    FetchGifs(Option<String>),
    FetchTheme(String),
    /// The `@import`s of a local theme file (`quick`: of QuickCSS), for the
    /// theme or QuickCSS loaded as `generation`.
    FetchThemeImports { quick: bool, generation: u64, css: String },
    /// The picture a theme lays behind everything, with the theme's blur
    /// and tone (`backdrop`) baked in for a window of `view` points.
    FetchWallpaper { url: String, backdrop: rencord::theme::Backdrop, view: [f32; 2] },
    /// A text attachment's first 50 KB, for its preview.
    FetchTextPreview(String),
    /// A Spotify player page (`open.spotify.com/embed/…`), for a link's card.
    FetchSpotifyPage(String),
    /// USRBG's public list of user banners (the USRBG plugin).
    FetchUsrbg,
    /// Quests + Orbs balance.
    FetchQuests,
    /// Accept a quest (with its sealed traffic metadata), then refresh.
    EnrollQuest { quest: Id, sealed: Option<String> },
    FetchShop,
    /// Ask the gateway to put you in (or take you out of: `channel` None) a
    /// voice channel: op 4.
    VoiceState { guild: Option<Id>, channel: Option<Id>, mute: bool, deaf: bool },
    /// Ask the gateway whether its connection still answers: a call that dropped
    /// often means that the network changed.
    CheckConnection,
    /// Somebody moved you to this voice channel: later voice state updates name it.
    VoiceMoved(Id),
    /// Both halves of the voice credentials arrived: start the call.
    /// `gen` tags the call's events, so a replaced call's late events are ignored.
    VoiceConnect { gen: u64, user: Id, session_id: String, token: String, endpoint: String, server: Id, channel: Id, stage: bool, encrypted_before: bool },
    /// End the call (the op 4 to leave is sent separately).
    VoiceDisconnect,
    /// Mute / deafen changed: applied to the running call and sent as one voice state.
    VoiceSelfState { mute: bool, deaf: bool },
    /// You're in a Stage's audience (suppressed): nothing is sent from the
    /// mic, whatever your own mute says. Not a voice state: Discord sets it.
    VoiceSuppress(bool),
    /// A soundboard sound for your outgoing voice (the MicSoundboard plugin):
    /// mono 48 kHz samples, volume applied, for the call `gen` in `channel` only.
    VoiceMicSound { gen: u64, channel: Id, sound: std::sync::Arc<[f32]> },
    /// Live application audio for your outgoing voice (the MicSoundboard plugin):
    /// capture `app` at `volume`, or stop with `None`, for the call `gen` in `channel`.
    VoiceMicApp { gen: u64, channel: Id, app: Option<String>, volume: f32 },
    /// Look at what your Spotify is playing and put it in (or take it out of) your
    /// presence (when the Spotify connection's "Display Spotify as your status" is on).
    SpotifyPoll(Id),
    /// Take every activity out of your presence, the ones being looked up too.
    HideActivities,
    /// "Listening to SoundCloud" (`crate::soundcloud`): `share` is whether
    /// to (online, sharing activity, the switch on). Sent when that changes
    /// and after each new session; the system says when the song changes.
    SoundCloud { share: bool },
    /// MusicRichPresence (Rencord): poll this scrobbler and put what plays in
    /// your presence; `config` None stops polling and clears it.
    MusicRichPresence { config: Option<rencord::plugins::music_rich_presence::Config> },
    /// Turn the camera on (this device id; "" = the first camera) or off, in the running call.
    Camera(Option<String>),
    /// Send a raw gateway payload (e.g. op 31, the soundboard sounds request).
    GatewaySend(serde_json::Value),
    /// Who READY tells Rich Presence programs they talk to. They can connect
    /// from then on; `Null` closes the pipe again.
    RpcUser(serde_json::Value),
    /// The games' Rich Presence activities now (application ID, RPC activity), and your
    /// settings for who may join their parties: resolved (name, images) and put in your
    /// presence. Empty clears them.
    RpcActivities(Vec<(String, serde_json::Value)>, crate::rpc::JoinPrivacy),
    /// CustomRPC's activity (Vencord's local Activity shape): its pictures
    /// are resolved and put in your presence; None clears it.
    CustomActivity(Option<serde_json::Value>),
    /// The game detected running (`crate::games`) as a presence activity; None clears it.
    DetectedGame(Option<serde_json::Value>),
    /// Download Discord's list of detectable games (sending the saved list's ETag) and save it.
    FetchDetectables(Option<String>),
    /// Is this site on Discord's list of harmful ones (see `bad_domains`)?
    CheckDomain(String),
    /// How loud one person plays (0.0–5.0; 0 for a local mute), `None` at the default
    /// volume. Kept for later calls too.
    VoiceUserVolume { user: Id, volume: Option<f32> },
    /// How loud everyone without a volume of their own plays (0.0–2.0). Kept likewise.
    VoiceDefaultVolume(f32),
    /// The call's outgoing voice bitrate (bit/s), from its channel.
    VoiceBitrate(u32),
    CompareRegions(std::sync::mpsc::Sender<Vec<(String, Option<std::time::Duration>)>>),
    /// Any REST call (settings screens use this): the answer comes back as
    /// `Event::Api` with the same `tag`.
    Api { tag: String, method: reqwest::Method, path: String, body: Option<serde_json::Value> },
    /// "Mark as Read": Discord's bulk acks (each `read_states` list up to 100),
    /// sent one after another so the rate limiter can pace them; answered as
    /// `Api` with the tag "gm:ack".
    AckBulk(Vec<serde_json::Value>),
    /// GETs of (tag, path) one after another, 50–250 ms apart, as Discord web
    /// asks for a server's event counts; each answer comes back as `Event::Api`.
    ApiGetsPaced(Vec<(String, String)>),
    /// A REST call answered whatever its status, as `Ok({"status", "body"})`
    /// (pages that read fields of an error, like the domain proof).
    ApiRaw { tag: String, method: reqwest::Method, path: String, body: Option<serde_json::Value> },
    /// `Api` with an audit-log reason (`X-Audit-Log-Reason`, as Discord's
    /// client sends with kicks, bans and timeouts).
    ApiReason { tag: String, method: reqwest::Method, path: String, body: Option<serde_json::Value>, reason: String },
    /// `Api` with Discord's `X-Context-Properties` (`context` as base64
    /// JSON), as Discord's client sends with joining a server.
    ApiContext { tag: String, method: reqwest::Method, path: String, body: Option<serde_json::Value>, context: serde_json::Value },
    /// [`Command::Api`] or [`Command::ApiContext`] again, with the captcha the
    /// person solved for it (see [`Event::ApiCaptcha`]).
    ApiSolved { request: Box<ApiRequest>, captcha: discord::model::CaptchaAnswer },
    /// A multipart POST (stickers, soundboard sounds): text fields plus one
    /// file (name, bytes, MIME type). Answered as `Event::Api`.
    ApiUpload { tag: String, path: String, fields: Vec<(String, String)>, file: (String, Vec<u8>, String) },
    /// Files put in Discord's storage the way a message's are (a bot form's
    /// file fields): answered as `Event::Api` with their `attachments` entries.
    StoreFiles { tag: String, channel: Id, uploads: Vec<discord::model::Upload> },
    /// An account change (username, email, password, logging a device out).
    /// Discord may answer "verify it's you": that comes back as
    /// `Ok({"__mfa": {ticket, methods}})`; send it again with `mfa` =
    /// (ticket, method, the code or password). Bodies are never logged.
    Account { tag: String, method: reqwest::Method, path: String, body: Option<serde_json::Value>, mfa: Option<(String, String, String)> },

    /// Listen Along: play this Spotify track from `position_ms`.
    SpotifyPlay { track: String, position_ms: u64 },
    /// `/spotify playlist`: your public playlists, answered as `Event::Api`
    /// under "spotify:playlists" (an array of `[name, link]`).
    SpotifyPlaylists,
    /// The Spotify controller (Settings → Experimental): what's playing, your
    /// playlists, or something to do. Answered as `Event::Spotify*`.
    Spotify(SpotifyRequest),
    /// (Re)start the RustCord registry loop for this account: say hello and
    /// keep saying it (`share` off: ask to be hidden instead; `invisible`:
    /// say you're away, so you don't show as on RustCord right now).
    Registry { me: Id, share: bool, invisible: bool },
    /// Ask the registry whether these users are on RustCord (profiles being drawn).
    RegistryLookup(Vec<Id>),
    /// Op 8 by name: members whose username / nickname starts with `query`,
    /// `limit` at most.
    SearchMembers { guild: Id, query: String, limit: u16 },
    /// Go Live, op 18: ask to stream in this call.
    /// `region`: the channel's Region Override, or the DM call's region.
    StreamCreate { guild: Option<Id>, channel: Id, region: Option<String> },
    /// Op 20: ask to watch this stream.
    StreamWatch(String),
    /// Op 19: stop streaming / watching this stream.
    StreamDelete(String),
    /// Op 22.
    StreamSetPaused { key: String, paused: bool },
    /// Open your stream's media connection (needs the running call).
    GoLiveConnect { gen: u64, cfg: voice::StreamConfig, source: voice::ScreenSource, quality: voice::StreamQuality, audio: bool },
    /// Open a watched stream's media connection.
    WatchConnect { gen: u64, cfg: voice::StreamConfig },
    /// A request of the login page to Discord's API, made on RustCord's own
    /// connection (see `discord::http::page_request`) unless `wanted` is
    /// cleared first (the login is RustCord's, or the page is gone); `reply`
    /// gets the answer.
    PageRequest { request: discord::http::PageRequest, wanted: std::sync::Arc<std::sync::atomic::AtomicBool>, reply: PageReply },
}

/// Where a login page's answer goes (on the network thread).
pub type PageReply = Box<dyn FnOnce(Result<discord::http::PageAnswer, String>) + Send>;

/// Make a login page's request and hand its answer on (the same in the demo:
/// the login page is Discord's real one).
pub fn page_request(request: discord::http::PageRequest, wanted: std::sync::Arc<std::sync::atomic::AtomicBool>, reply: PageReply) {
    tokio::spawn(async move {
        if !wanted.load(std::sync::atomic::Ordering::Relaxed) {
            return reply(Err("no longer wanted".into()));
        }
        reply(discord::http::page_request(&request).await.map_err(|e| e.to_string()))
    });
}

/// Why Discord refused a request: its status and error code (None: no answer).
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    pub status: Option<u16>,
    pub code: Option<u64>,
    pub message: String,
}

/// A lookup's outcome, as the cards read it.
fn looked_up<E: std::fmt::Display>(result: Result<discord::http::InviteLookup, E>) -> crate::invites::Answer {
    use crate::invites::Answer;
    match result {
        Ok(discord::http::InviteLookup::Answered { status, body }) => {
            let retry_after = body["retry_after"].as_f64();
            Answer::Status { status, body, retry_after }
        }
        Ok(discord::http::InviteLookup::Held(_)) => Answer::Held,
        Err(e) => Answer::Failed(format!("{e:#}")),
    }
}

pub enum Event {
    Gateway(GatewayEvent),
    /// Discord refused the login on a request: the session is over, as
    /// with the gateway's `AuthFailed` (see `Http::login_refused`).
    LoginRefused,
    Messages { channel: Id, page: crate::store::Page, size: usize, request: u64, result: Result<Vec<Message>, String> },
    /// A channel's saved history read from disk (`None` if there is none).
    CachedMessages { channel: Id, list: Option<Vec<Message>> },
    /// A message Discord didn't take; its files come back to be sent again.
    SendFailed { channel: Id, nonce: String, error: String, uploads: Vec<discord::model::Upload> },
    /// Discord wants a captcha solved before it takes this friend request.
    FriendCaptcha { user: Id, challenge: crate::captcha_view::Challenge, request: discord::http::FriendRequest },
    /// Discord wants a captcha solved before it takes this friend request by username.
    FriendRequestCaptcha { name: String, note: Option<String>, challenge: crate::captcha_view::Challenge },
    /// Accepting this person's friend request needs confirming: you share
    /// no friends or small servers with them.
    FriendStranger { user: Id },
    /// A queued friend-list change for this person has been sent (`ok`:
    /// Discord made it) or dropped.
    RelationshipDone { user: Id, ok: bool },
    /// Your status change was saved on Discord, or why not.
    StatusSaved { error: Option<String> },
    /// A server's notification change was saved on Discord, or why not.
    GuildSettingsSaved { guild: Id, error: Option<String> },
    /// Discord wants a captcha solved before it takes this message.
    SendCaptcha { msg: Box<discord::model::OutgoingMessage>, challenge: crate::captcha_view::Challenge },
    /// Discord wants a captcha solved before it takes this request. Its tag
    /// has no answer yet: that comes once it is solved or given up.
    ApiCaptcha { request: Box<ApiRequest>, challenge: crate::captcha_view::Challenge },
    /// "Add a Server" answered: the server's ID, or why not (with the
    /// captcha Discord wants solved first, if that's why).
    /// `code`: Discord's error code, when it refused.
    AddServer { request: crate::features::AddServerRequest, result: Result<Id, String>, captcha: Option<crate::captcha_view::Challenge>, code: Option<u64> },
    /// What looking up an invite came to.
    InviteLookedUp { key: String, answer: crate::invites::Answer },
    GiftLookedUp { code: String, answer: crate::invites::Answer },
    GiftClaimed { code: String, result: Result<(), Refusal> },
    /// An invite accepted into a server's application rather than the
    /// server: Discord's whole answer (`join_request`, `guild`, `show_verification_form`).
    InviteApplication { key: String, invite: serde_json::Value },
    /// The Spotify controller: what your Spotify is doing (and your devices
    /// when nothing is playing).
    SpotifyPlayer(Result<(Option<discord::spotify::Player>, Vec<discord::spotify::Device>), String>),
    SpotifyMyPlaylists(Result<Vec<discord::spotify::Playlist>, String>),
    /// A controller action Spotify refused.
    SpotifyFailed(String),
    Error(String),
    /// A theme from a link, and the first of its `@import`s that couldn't
    /// be loaded (its link and why), if any.
    Theme { source: String, result: Result<String, String>, failed: Option<(String, String)> },
    /// What [`Command::FetchThemeImports`] brought in (empty: nothing), and
    /// the first import that couldn't be loaded.
    ThemeImports { quick: bool, generation: u64, css: String, failed: Option<(String, String)> },
    /// The wallpaper with `backdrop` baked in, and its average colour.
    Wallpaper { url: String, backdrop: rencord::theme::Backdrop, result: Result<(egui::ColorImage, [u8; 3]), String> },
    /// A text attachment's start, and how many bytes of it weren't fetched.
    TextPreview { url: String, result: Result<(String, u64), String> },
    /// A Spotify player page's facts, by player address.
    SpotifyPage { src: String, result: Result<crate::ui::spotify_card::Details, String> },
    /// USRBG's public list of user banners, for the USRBG plugin.
    Usrbg { result: Result<rencord::plugins::usrbg::Data, String> },
    Profile { user: Id, guild: Option<Id>, result: Result<UserProfile, String> },
    /// A DM channel object to switch to.
    DmOpened(serde_json::Value),
    Bytes { url: String, result: Result<std::sync::Arc<[u8]>, String> },
    /// Discord's list of detectable games was saved (how many games it has here).
    DetectablesSaved(Result<usize, String>),
    /// What [`Command::CheckDomain`] asked.
    DomainChecked { host: String, harmful: bool },
    /// Account settings (folders, status, custom status) from settings-proto.
    Settings(discord::settings_proto::UserSettings),
    /// A page of pins (`before`: which page it answers).
    Pins { channel: Id, before: Option<String>, result: Result<discord::http::PinsPage, String> },
    /// Discord refused a pin / unpin (`pinned` is what was asked for): the
    /// message goes back to what it was.
    PinFailed { channel: Id, msg: Id, pinned: bool, error: String },
    /// Discord refused a reaction RustCord already shows (`add`: what was
    /// asked for): it goes back to what it was.
    ReactFailed { channel: Id, msg: Id, emoji: ReactionEmoji, add: bool, burst: bool, error: String },
    /// Your message is out, as Discord has it: slowmode counts from here.
    MessageSent(Box<Message>),
    /// `channel`'s slowmode keeps you from writing for another `ms` (Discord
    /// says so when it is told that you're typing).
    Cooldown { channel: Id, ms: u64 },
    /// Discord's answer to an edit or delete RustCord already shows: on an
    /// error the message goes back to what it was.
    MessageChanged { channel: Id, msg: Id, deleted: bool, error: Option<String> },
    /// A search's answer: `filters` as asked (its page and order).
    /// `channels`: the threads and DMs of what was found.
    /// `place`: see [`search_place`].
    Search { place: Option<Id>, query: String, filters: discord::http::SearchQuery, result: Result<(u64, Vec<Message>), String>, channels: Vec<discord::model::Channel> },
    /// A page of recent mentions (`before`: the one asked before, None for the first).
    Mentions { before: Option<Id>, result: Result<Vec<Message>, String> },
    GuildProfile { guild: Id, result: Result<discord::model::GuildProfile, String> },
    /// An invite link was made (for this channel, and `to` this person).
    Invite { channel: Id, to: Option<Id>, result: Result<String, String> },
    /// The invite modal's "Invite" to someone went out (or didn't).
    InviteSent { user: Id, result: Result<(), String> },
    /// Ignoring someone (or stopping) worked, or didn't.
    Ignored { user: Id, on: bool, result: Result<(), String> },
    /// Something worked: tell the user.
    Info(String),
    /// Left a group DM (REST succeeded; gateway `CHANNEL_DELETE` may also follow).
    GroupLeft(Id),
    /// First message of each message request.
    RequestPreviews(Vec<(Id, Message)>),
    /// A friend request by username: Ok(name) or why not.
    FriendRequest(Result<String, String>),
    Apps(Vec<discord::model::AppInfo>),
    Gifs { query: Option<String>, result: Result<Vec<discord::model::Gif>, String> },
    /// Quests and the Orbs balance (None if that call failed).
    Quests(Result<(discord::commerce::QuestList, Option<u64>), String>),
    Shop(Result<discord::commerce::Shop, String>),
    /// Answer to `Command::Api`.
    Api { tag: String, result: Result<serde_json::Value, String> },
    /// Something happened in the voice call (with its `VoiceConnect` generation).
    Voice(u64, voice::VoiceEvent),
    /// A call started: where its participants' camera pictures can be read.
    CameraFeeds(std::sync::Arc<voice::CameraFeeds>),
    /// The camera: on (its handle, for the preview), off, or why it couldn't start.
    Camera(Result<Option<std::sync::Arc<voice::Camera>>, String>),
    /// A Go Live connection (yours or one you watch) changed, with its generation.
    Stream(u64, voice::StreamEvent),
    /// A Go Live connection started: its handle (yours, or the one you watch).
    StreamHandle(u64, Option<std::sync::Arc<voice::StreamHandle>>, Option<std::sync::Arc<voice::WatchHandle>>),
    /// The account as of the last session (from disk), to show while the
    /// gateway connects. Ignored once the real READY has arrived.
    CachedReady(crate::cache::Snapshot),
    /// A game set or cleared its Rich Presence (local RPC).
    Rpc(crate::rpc::RpcEvent),
    /// Whether some users are on RustCord, as of now (the RustCord badge).
    Registry(crate::registry::Answer),
    /// Your custom status ran out: it's to be cleared from the account's
    /// settings, as Discord web does then.
    CustomStatusExpired,
}

/// Most 100-member windows a member list grows to. Discord's own client
/// never subscribes to more than 3 ranges of a channel; 5 got the session
/// closed with 4002 (and again after every reconnect).
pub const MAX_MEMBER_WINDOWS: usize = 3;

/// Where a search looks: a server, a DM, or None for all DMs at once.
pub fn search_place(guild: Option<Id>, channel: Id, dms: bool) -> Option<Id> {
    (!dms).then_some(guild.unwrap_or(channel))
}

/// Op 37: lazy guild subscription (member list + typing) for one channel.
pub fn member_subscription(guild: Id, channel: Id, windows: usize) -> serde_json::Value {
    let ranges: Vec<[usize; 2]> = (0..windows.clamp(1, MAX_MEMBER_WINDOWS)).map(|i| [i * 100, i * 100 + 99]).collect();
    serde_json::json!({
        "op": 37,
        "d": { "subscriptions": { guild.to_string(): {
            "typing": true, "threads": true, "activities": true, "member_updates": false,
            "members": [], "channels": { channel.to_string(): ranges }, "thread_member_lists": [],
        } } }
    })
}

/// Op 37 for a server as a whole: its typing, activities and threads, and
/// with them its events one by one. A server that isn't subscribed to is only
/// summarised now and then (PASSIVE_UPDATE_V2), too slowly for the list of
/// people in a call. Discord's client keeps the call's server subscribed too.
pub fn guild_subscription(guild: Id) -> serde_json::Value {
    serde_json::json!({
        "op": 37,
        "d": { "subscriptions": { guild.to_string(): { "typing": true, "threads": true, "activities": true } } }
    })
}

/// How long events wait for a frame they can share with others.
const TOGETHER: Duration = Duration::from_millis(100);

/// The channel that is open in the window (0: none).
static OPEN_CHANNEL: AtomicU64 = AtomicU64::new(0);

/// Tells the network thread which channel is open in the window: what happens
/// there is shown at once.
pub fn set_open_channel(channel: Option<Id>) {
    OPEN_CHANNEL.store(channel.map_or(0, |c| c.0), Relaxed);
}

/// How long something in the open channel waits for its frame: not at all,
/// unless the last one is less than [`TOGETHER`] ago. `planned` is when that
/// is, or was.
fn soon(planned: &mut Option<Instant>, now: Instant) -> Duration {
    let at = planned.map_or(now, |at| if at < now { now.max(at + TOGETHER) } else { at });
    *planned = Some(at);
    at - now
}

/// Sends events to the app. Events of a session carry its number
/// (see `Command::Login`); the rest (Rich Presence) none.
#[derive(Clone)]
pub struct Emitter {
    tx: std::sync::mpsc::Sender<(Option<u64>, Event)>,
    /// The window's context, once there is a window (the backend starts
    /// before it, so a launch's login is under way while it is made).
    ctx: std::sync::Arc<std::sync::OnceLock<egui::Context>>,
    session: Option<u64>,
}

impl Emitter {
    pub fn ctx(&self) -> Option<&egui::Context> {
        self.ctx.get()
    }

    /// This emitter for one session's events.
    pub fn for_session(&self, session: u64) -> Self {
        Self { session: Some(session), ..self.clone() }
    }

    pub fn emit(&self, e: Event) {
        // Every redraw lays out and paints the whole window, so gateway
        // traffic (constant on a big account: presence changes from every
        // server, member list churn…) mustn't each cost one. Events that
        // change something you're likely looking at are drawn within
        // 100 ms, the open channel's sooner; the rest wait for the regular
        // once-a-second frame. Replies to things you did still show
        // immediately.
        let delay = match &e {
            Event::Gateway(GatewayEvent::Dispatch { name, data }) => match name.as_str() {
                "READY" | "READY_SUPPLEMENTAL" | "RESUMED" | "VOICE_CHANNEL_EFFECT_SEND" | "APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE" => Some(Duration::ZERO),
                "MESSAGE_CREATE" | "MESSAGE_UPDATE" | "MESSAGE_DELETE" | "MESSAGE_DELETE_BULK" | "MESSAGE_ACK"
                | "TYPING_START" | "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "CHANNEL_DELETE" | "CHANNEL_RECIPIENT_ADD" | "CHANNEL_RECIPIENT_REMOVE" | "THREAD_CREATE" | "THREAD_UPDATE" | "THREAD_DELETE" | "CHANNEL_PINS_UPDATE" | "CHANNEL_PINS_ACK"
                | "GUILD_CREATE" | "GUILD_DELETE" | "GUILD_MEMBERS_CHUNK" | "GUILD_MEMBER_LIST_UPDATE"
                | "VOICE_STATE_UPDATE" | "VOICE_SERVER_UPDATE" | "CALL_CREATE" | "CALL_UPDATE" | "CALL_DELETE"
                | "STREAM_CREATE" | "STREAM_SERVER_UPDATE" | "STREAM_UPDATE" | "STREAM_DELETE"
                | "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE"
                | "RELATIONSHIP_REMOVE" | "INTERACTION_FAILURE" | "MESSAGE_POLL_VOTE_ADD" | "MESSAGE_POLL_VOTE_REMOVE"
                | "SAVED_MESSAGE_CREATE" | "SAVED_MESSAGE_DELETE" => Some(Self::wait(data)),
                n if n.starts_with("MESSAGE_REACTION") => Some(Self::wait(data)),
                // PRESENCE_UPDATE, GUILD_MEMBER_UPDATE, SESSIONS_REPLACE,
                // settings, role and emoji changes…
                _ => None,
            },
            _ => Some(Duration::ZERO),
        };
        let _ = self.tx.send((self.session, e));
        // (Before the window exists, its first frame picks the events up.)
        if let (Some(ctx), Some(delay)) = (self.ctx.get(), delay) {
            ctx.request_repaint_after(delay);
        }
    }

    /// How long an event that may show in the window waits for its frame.
    fn wait(data: &Value) -> Duration {
        static PLANNED: Mutex<Option<Instant>> = Mutex::new(None);
        let open = OPEN_CHANNEL.load(Relaxed);
        match PLANNED.lock() {
            // (No less than a moment: asked for one right now, egui draws two.)
            Ok(mut planned) if open != 0 && Id::from_value(&data["channel_id"]) == Some(Id(open)) => soon(&mut planned, Instant::now()).max(Duration::from_millis(1)),
            _ => TOGETHER,
        }
    }
}

pub struct Backend {
    tx: UnboundedSender<Command>,
    pub rx: std::sync::mpsc::Receiver<(Option<u64>, Event)>,
    ctx: std::sync::Arc<std::sync::OnceLock<egui::Context>>,
}

impl Backend {
    /// Start the networking thread (before the window: see [`Backend::attach`]).
    pub fn spawn(demo: bool) -> Self {
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let ctx = std::sync::Arc::new(std::sync::OnceLock::new());
        let emitter = Emitter { tx: ev_tx, ctx: ctx.clone(), session: None };
        std::thread::Builder::new()
            .name("obsidian-net".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    // (See `net_images`: no bursts of blocking threads.)
                    .max_blocking_threads(4)
                    .on_thread_park(crate::diagnostics::release_this_threads_memory)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                // Desktop notifications ride on this runtime (src/tray.rs).
                #[cfg(target_os = "linux")]
                crate::tray::set_notify_runtime(rt.handle().clone());
                rt.block_on(async move {
                    #[cfg(target_os = "linux")]
                    tokio::spawn(crate::tray::watch_appearance(emitter.clone()));
                    if demo {
                        crate::demo::run(cmd_rx, emitter).await
                    } else {
                        run(cmd_rx, emitter).await
                    }
                });
            })
            .expect("spawn network thread");
        Self { tx: cmd_tx, rx: ev_rx, ctx }
    }

    /// The window is up: events from now on ask it for frames.
    pub fn attach(&self, ctx: egui::Context) {
        let _ = self.ctx.set(ctx);
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }

    /// A sender of commands for another part of the app (the login page).
    pub fn commands(&self) -> UnboundedSender<Command> {
        self.tx.clone()
    }
}

/// One session's read marks: each channel's waits a moment (see
/// [`Command::Ack`]), and bulk acks (Mark as Read, Read All) go one at a time.
#[derive(Default)]
struct AckQueue {
    /// When Discord answered the last bulk ack.
    last: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    /// The session is over: what still waits isn't sent.
    ended: std::sync::atomic::AtomicBool,
    /// The channels' marks still waiting.
    waiting: Mutex<HashMap<Id, WaitingMark>>,
    /// Channels whose mark wasn't wanted any more: what had its turn before
    /// this one doesn't wait again.
    dropped: Mutex<HashMap<Id, u64>>,
    turns: AtomicU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WaitingMark {
    /// Which wait sends it.
    turn: u64,
    msg: Id,
    viewed: Option<u16>,
    flags: Option<u8>,
}

impl AckQueue {
    /// `channel` is read up to `msg`: the turn to wait for and [`take`] it
    /// with. None: a mark for it waits already, and names this message then.
    ///
    /// [`take`]: Self::take
    fn wait(&self, channel: Id, msg: Id, viewed: Option<u16>, flags: Option<u8>) -> Option<u64> {
        let mut waiting = self.waiting.lock().ok()?;
        if let Some(mark) = waiting.get_mut(&channel) {
            *mark = WaitingMark { turn: mark.turn, msg, viewed, flags };
            return None;
        }
        let turn = self.turns.fetch_add(1, Relaxed);
        waiting.insert(channel, WaitingMark { turn, msg, viewed, flags });
        Some(turn)
    }

    /// The mark to send now that its wait is over, unless it was let go
    /// meanwhile or the session has ended.
    fn take(&self, channel: Id, turn: u64) -> Option<WaitingMark> {
        let mut waiting = self.waiting.lock().ok()?;
        waiting.get(&channel).filter(|m| m.turn == turn && !self.ended.load(Relaxed))?;
        waiting.remove(&channel)
    }

    /// `mark` couldn't be sent yet: the new turn to wait for. None: another
    /// one waits already (the later message counts), or the channel's was let
    /// go meanwhile.
    fn put_back(&self, channel: Id, mark: WaitingMark) -> Option<u64> {
        let mut waiting = self.waiting.lock().ok()?;
        if self.dropped.lock().ok()?.get(&channel).is_some_and(|turn| mark.turn < *turn) {
            return None;
        }
        if let Some(other) = waiting.get_mut(&channel) {
            if other.msg < mark.msg {
                *other = WaitingMark { turn: other.turn, ..mark };
            }
            return None;
        }
        let turn = self.turns.fetch_add(1, Relaxed);
        waiting.insert(channel, WaitingMark { turn, ..mark });
        Some(turn)
    }

    /// The mark waiting for `channel`, or being sent, isn't wanted any more.
    fn let_go(&self, channel: Id) {
        if let (Ok(mut waiting), Ok(mut dropped)) = (self.waiting.lock(), self.dropped.lock()) {
            waiting.remove(&channel);
            dropped.insert(channel, self.turns.load(Relaxed));
        }
    }
}

/// A new session starts with its own ack queue and no ack token: the last
/// session's waiting acks are dropped, and its token isn't this one's.
fn new_ack_session(queue: &mut std::sync::Arc<AckQueue>, token: &mut std::sync::Arc<tokio::sync::Mutex<Option<String>>>) {
    queue.ended.store(true, std::sync::atomic::Ordering::Relaxed);
    *queue = Default::default();
    *token = Default::default();
}

/// One friend-list change waiting its turn in [`relationship_queue`].
struct RelJob {
    http: Http,
    /// The emitter of the session that asked: what Discord answers (a
    /// stranger's request to confirm, a captcha) is that account's, and the
    /// app drops it once another account has taken over.
    em: Emitter,
    user: Id,
    op: RelOp,
    /// Where it was clicked (None: a follow-up of an earlier change for the
    /// same person, which keeps that one's location).
    location: Option<&'static str>,
}

enum RelOp {
    /// Accept or send a request (again with a solved captcha, if it has one).
    Add { request: discord::http::FriendRequest, captcha: Option<discord::model::CaptchaAnswer> },
    Remove,
    /// Block or unblock, answered under `tag`.
    Block { tag: String, on: bool },
}

impl RelOp {
    /// Tell the app what became of a change to `user`.
    fn done(self, em: &Emitter, user: Id, result: Result<(), String>) {
        match self {
            RelOp::Block { tag, .. } => em.emit(Event::Api { tag, result: result.map(|()| serde_json::Value::Null) }),
            RelOp::Add { .. } | RelOp::Remove => em.emit(Event::RelationshipDone { user, ok: result.is_ok() }),
        }
    }
}

/// Gap between two friend-list changes: a person clicking through a list.
const REL_GAP: std::time::Duration = std::time::Duration::from_millis(1500);
/// After `REL_BURST` changes within `REL_WINDOW`, the gap grows to this.
const REL_SLOW_GAP: std::time::Duration = std::time::Duration::from_secs(8);
const REL_BURST: usize = 5;
const REL_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
/// Discord said "slow down" (429) during a change: nothing more for this long.
const REL_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);

/// Friend-list changes (accept, add, decline, remove, block) go out one at a time,
/// paced like a person clicking, never all at once. Accepting many requests
/// in a burst (each its own parallel request, none saying where it was
/// clicked) got an account locked by Discord until its password was reset.
/// A captcha or an account error drops the rest of the queue.
async fn relationship_queue(mut rx: UnboundedReceiver<RelJob>) {
    let mut recent: VecDeque<Instant> = VecDeque::new();
    let mut last: Option<Instant> = None;
    let mut backoff_until: Option<Instant> = None;
    // Where each person's last change was clicked (for the follow-ups).
    let mut locations: std::collections::HashMap<Id, &'static str> = std::collections::HashMap::new();
    // Another session's changes, set aside when one session's were dropped.
    let mut kept: VecDeque<RelJob> = VecDeque::new();
    while let Some(job) = match kept.pop_front() {
        Some(job) => Some(job),
        None => rx.recv().await,
    } {
        let now = Instant::now();
        while recent.front().is_some_and(|t| now.duration_since(*t) > REL_WINDOW) {
            recent.pop_front();
        }
        let gap = if recent.len() >= REL_BURST { REL_SLOW_GAP } else { REL_GAP };
        // Not a metronome: 0-40 % on top.
        let gap = gap.mul_f64(1.0 + rand::random::<f64>() * 0.4);
        let mut ready = last.map_or(now, |l| l + gap);
        if let Some(b) = backoff_until {
            ready = ready.max(b);
        }
        if ready > now {
            log::info!("friends: next friend-list change in {:.1}s ({} queued)", (ready - now).as_secs_f32(), rx.len() + kept.len() + 1);
            tokio::time::sleep_until(tokio::time::Instant::from_std(ready)).await;
        }

        let RelJob { http, em, user, op, location } = job;
        let location = match location {
            Some(l) => {
                locations.insert(user, l);
                l
            }
            None => locations.get(&user).copied().unwrap_or("Friends"),
        };
        let limited = discord::http::rate_limit_count();
        let result = match &op {
            RelOp::Add { request, captcha } => http.add_friend(user, *request, captcha.as_ref(), location).await,
            RelOp::Block { on: true, .. } => http.block(user, location).await,
            RelOp::Remove | RelOp::Block { on: false, .. } => http.remove_relationship(user, location).await,
        };
        let sent = Instant::now();
        last = Some(sent);
        recent.push_back(sent);
        if discord::http::rate_limit_count() != limited {
            log::warn!("friends: Discord rate-limited a friend-list change; waiting {}s before the next", REL_BACKOFF.as_secs());
            backoff_until = Some(sent + REL_BACKOFF);
        }

        let mut stop = None;
        let mut answer = result.as_ref().map(|_| ()).map_err(|e| format!("{e:#}"));
        if let Err(e) = result {
            let error = format!("{e:#}");
            let code = discord::http::ApiError::code_of(&e);
            let status = e.downcast_ref::<discord::http::ApiError>().map(|a| a.status);
            let captcha = crate::captcha_view::Challenge::from_error(&error);
            let needs_confirming = code == Some(discord::http::STRANGER_REQUEST_NEEDS_CONFIRMATION);
            match &op {
                // A stranger's request: Discord asks you to confirm (like its client does).
                RelOp::Add { request, .. } if needs_confirming && !request.stranger => {
                    log::info!("friends: accepting {user}'s request needs confirming (no mutual friends or small servers)");
                    em.emit(Event::FriendStranger { user });
                }
                RelOp::Add { captcha: Some(_), .. } => {
                    let error = if captcha.is_some() { crate::i18n::tr("Discord didn't accept the captcha. Try again.").to_string() } else { error };
                    em.emit(Event::Error(crate::i18n::trf("Couldn't add friend: {error}", &[("error", &error)])));
                    stop = Some("Discord wanted a captcha");
                }
                RelOp::Add { request, captcha: None } if captcha.is_some() => {
                    if let Some(challenge) = captcha {
                        em.emit(Event::FriendCaptcha { user, challenge, request: *request });
                    }
                    stop = Some("Discord wanted a captcha");
                }
                op => {
                    // (Only friend requests can be sent again with one solved.)
                    let error = if captcha.is_some() {
                        stop = Some("Discord wanted a captcha");
                        crate::i18n::tr("Discord wanted a captcha").to_string()
                    } else {
                        error
                    };
                    match op {
                        // (Whoever asked for a block says why it failed.)
                        RelOp::Block { .. } => answer = Err(error),
                        RelOp::Add { request, .. } if request.stranger => em.emit(Event::Error(crate::i18n::trf("Couldn't accept the friend request: {error}", &[("error", &error)]))),
                        _ => em.emit(Event::Error(crate::i18n::trf("Couldn't update friend: {error}", &[("error", &error)]))),
                    }
                    // Signed out, locked or asked to verify: don't keep going.
                    if matches!(status, Some(401 | 403)) || code == Some(40002) {
                        stop = Some("Discord refused the change");
                    }
                }
            }
        }
        op.done(&em, user, answer);
        if let Some(why) = stop {
            let mut dropped = 0;
            let mut waiting = std::mem::take(&mut kept);
            while let Ok(j) = rx.try_recv() {
                waiting.push_back(j);
            }
            for j in waiting {
                // (It was this account's change Discord stopped, not another's.)
                if j.em.session != em.session {
                    kept.push_back(j);
                    continue;
                }
                // (A block says so itself.)
                dropped += usize::from(!matches!(j.op, RelOp::Block { .. }));
                j.op.done(&j.em, j.user, Err(crate::i18n::tr(why).to_string()));
            }
            if dropped > 0 {
                log::warn!("friends: {why}; dropped {dropped} queued friend-list changes");
                let template = if dropped == 1 { "{why}, so the other 1 friend request change weren't sent. Try them again later." } else { "{why}, so the other {dropped} friend request changes weren't sent. Try them again later." };
                em.emit(Event::Error(crate::i18n::trf(template, &[("why", &crate::i18n::tr(why)), ("dropped", &dropped)])));
            }
        }
    }
}

/// A message waiting its turn in [`send_queue`], with the emitter of the
/// session that sent it.
struct SendJob {
    http: Http,
    em: Emitter,
    kind: SendKind,
}

enum SendKind {
    Message(OutgoingMessage),
    /// "Invite" in the invite dialog: open the DM if there's none, then send the link.
    Invite { user: Id, dm: Option<Id>, content: String, nonce: String, location: &'static str },
}

/// Least time between two invites from the invite dialog (plus 0-50 %): a
/// person going down a list of friends, not a script mailing out a link.
const INVITE_GAP: std::time::Duration = std::time::Duration::from_millis(1200);

/// Messages go out one at a time, in the order they were written, like
/// Discord's own client (its message queue). Messages typed in quick
/// succession were parallel requests racing each other, a burst no person
/// makes (and they could arrive out of order). Messages with files skip the
/// queue (see `Command::Send`), so a big upload doesn't hold up the chat.
async fn send_queue(mut rx: UnboundedReceiver<SendJob>) {
    let mut last_invite: Option<Instant> = None;
    while let Some(SendJob { http, em, kind }) = rx.recv().await {
        match kind {
            SendKind::Message(msg) => send_message(&http, msg, &em).await,
            SendKind::Invite { user, dm, content, nonce, location } => {
                if let Some(last) = last_invite {
                    let ready = last + INVITE_GAP.mul_f64(1.0 + rand::random::<f64>() * 0.5);
                    tokio::time::sleep_until(tokio::time::Instant::from_std(ready)).await;
                }
                // (The new DM itself arrives over the gateway: CHANNEL_CREATE.)
                let result = async {
                    let channel = match dm {
                        Some(c) => c,
                        None => {
                            let v = http.ensure_dm(user).await.map_err(|e| format!("{e:#}"))?;
                            Id::from_value(&v["id"]).ok_or("Discord didn't return the DM")?
                        }
                    };
                    let msg = OutgoingMessage { channel_id: channel, content, nonce, location: Some(location), ..Default::default() };
                    http.send_message(&msg).await.map(|_| ()).map_err(|e| format!("{e:#}"))
                }
                .await;
                last_invite = Some(Instant::now());
                em.emit(Event::InviteSent { user, result });
            }
        }
    }
}

/// Send one request, with the answer to the captcha Discord wanted for it if
/// this is its second time. A captcha Discord demands goes to the person,
/// whatever the request is, as in Discord's client.
async fn api_request(http: Http, em: Emitter, request: Box<ApiRequest>, captcha: Option<discord::model::CaptchaAnswer>) {
    use base64::Engine;
    let mut headers = discord::http::captcha_headers(captcha.as_ref());
    if let Some(context) = &request.context {
        headers.push(("X-Context-Properties", base64::engine::general_purpose::STANDARD.encode(context.to_string())));
    }
    let result = http.request_with(request.method.clone(), &request.path, request.body.clone(), &headers).await.map_err(|e| format!("{e:#}"));
    let result = match result {
        Err(error) if crate::captcha_view::wanted(&error) => {
            // Asked once: a second challenge means the answer wasn't taken.
            match crate::captcha_view::Challenge::from_error(&error) {
                Some(challenge) if captcha.is_none() => return em.emit(Event::ApiCaptcha { request, challenge }),
                _ if captcha.is_some() => Err(crate::i18n::tr("Discord didn't accept the captcha. Try again.").to_string()),
                _ => Err(crate::i18n::tr("Discord wanted a captcha").to_string()),
            }
        }
        result => result,
    };
    em.emit(Event::Api { tag: request.tag, result });
}

/// Send one message; a captcha Discord demands for it goes to the person.
async fn send_message(http: &Http, msg: OutgoingMessage, em: &Emitter) {
    let e = match http.send_message(&msg).await {
        Ok(sent) => return em.emit(Event::MessageSent(Box::new(sent))),
        Err(e) => e,
    };
    let error = format!("{e:#}");
    match crate::captcha_view::Challenge::from_error(&error) {
        Some(challenge) if msg.captcha.is_none() => em.emit(Event::SendCaptcha { msg: Box::new(msg), challenge }),
        Some(_) => em.emit(Event::SendFailed { channel: msg.channel_id, nonce: msg.nonce, error: crate::i18n::tr("Discord wants a captcha for this message, and Discord Obsidian couldn't complete it. Try again, or send it once from Discord itself.").into(), uploads: msg.uploads }),
        None => em.emit(Event::SendFailed { channel: msg.channel_id, nonce: msg.nonce, error, uploads: msg.uploads }),
    }
}

/// READY carries the account settings (your folders and theme, and the status
/// you have now, which another device may have changed since last time): the
/// session's presence opens with them, and the app gets them. Should a READY
/// come without them, they are read from the API instead.
fn settings_from_ready(ready: &serde_json::Value, presence: &crate::presence::Shared, http: &Http, em: &Emitter) {
    use discord::settings_proto::UserSettings;
    // (The custom status's emoji, looked up in your servers as READY lists them.)
    let settings = |s: &UserSettings, emojis: &[discord::model::GuildEmoji]| crate::presence::Settings {
        status: s.status.clone(),
        custom: s.custom_status.clone(),
        emoji: s.custom_status.as_ref().map_or(serde_json::Value::Null, |cs| crate::presence::status_emoji(cs, |id| emojis.iter().find(|e| e.id == Some(id)).cloned())),
        afk_timeout: Some(s.afk_timeout()),
    };
    match ready["user_settings_proto"].as_str().and_then(|b| discord::settings_proto::decode(b).ok()) {
        Some(s) => {
            let mine = s.custom_status.as_ref().and_then(|c| c.emoji_id).map_or_else(Vec::new, |id| ready_emojis(ready, Some(id)));
            if let Ok(mut p) = presence.lock() {
                p.opened(Some(settings(&s, &mine)));
            }
            em.emit(Event::Settings(s));
        }
        None => {
            if let Ok(mut p) = presence.lock() {
                p.opened(None);
            }
            // (Every custom emoji READY has, for whichever the settings name.)
            let all = ready_emojis(ready, None);
            let (http, presence, em) = (http.clone(), presence.clone(), em.clone());
            tokio::spawn(async move {
                match http.settings_proto().await {
                    Ok(s) => {
                        if let Ok(mut p) = presence.lock() {
                            p.set_settings(settings(&s, &all));
                        }
                        em.emit(Event::Settings(s));
                    }
                    Err(e) => log::warn!("settings: couldn't read account settings: {e}"),
                }
            });
        }
    }
}

/// The custom emojis of READY's servers (only the one with `id`, if given).
fn ready_emojis(ready: &serde_json::Value, id: Option<Id>) -> Vec<discord::model::GuildEmoji> {
    let id = id.map(|i| i.to_string());
    let all = ready["guilds"].as_array().into_iter().flatten().flat_map(|g| g["emojis"].as_array().or_else(|| g["properties"]["emojis"].as_array()).into_iter().flatten());
    all.filter(|e| id.as_deref().is_none_or(|id| e["id"].as_str() == Some(id))).filter_map(|e| serde_json::from_value(e.clone()).ok()).collect()
}

/// Where the last looked-up web client build number is kept between runs.
fn client_build_file() -> Option<std::path::PathBuf> {
    crate::paths::config_dir().map(|d| d.join("client-build.json"))
}

/// Look the web client's build number up again after this long.
const BUILD_CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(12 * 3600);

/// Bring the identity RustCord presents up to date before the first request
/// (see `discord::fingerprint`): the Chrome version of this PC's WebView2,
/// and the web client build number last looked up. A lookup older than
/// [`BUILD_CHECK_EVERY`] is redone in the background, for the next start:
/// the identity never changes mid-session.
fn load_client_identity() {
    #[cfg(windows)]
    match wry::webview_version() {
        Ok(v) => discord::fingerprint::set_chrome_version(&v),
        Err(e) => log::info!("identity: no WebView2 version ({e}); using the built-in Chrome version"),
    }
    voice::set_user_agent(discord::fingerprint::user_agent());
    crate::browser_locale::load();

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let saved = client_build_file().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let (build, checked) = saved.map_or((0, 0), |v| (v["build"].as_u64().unwrap_or(0), v["checked"].as_u64().unwrap_or(0)));
    discord::fingerprint::set_client_build_number(build);
    log::info!("identity: {} {}, web build {}", discord::fingerprint::browser(), discord::fingerprint::browser_version(), discord::fingerprint::client_build_number());
    if now.saturating_sub(checked) < BUILD_CHECK_EVERY.as_secs() {
        return;
    }
    tokio::spawn(async move {
        match discord::fingerprint::fetch_client_build_number().await {
            Ok(latest) => {
                log::info!("identity: the web client is on build {latest} (used from the next start)");
                if let Some(f) = client_build_file() {
                    let _ = std::fs::write(f, serde_json::json!({ "build": latest, "checked": now }).to_string());
                }
            }
            Err(e) => log::info!("identity: couldn't look up the web client's build ({e:#}); keeping {}", discord::fingerprint::client_build_number()),
        }
    });
}

/// Log a session out at Discord, as its own client does, so its token is
/// worth nothing afterwards. `done` hears when Discord has answered (or
/// couldn't be reached).
/// Stops the registry loop; the account it said hello for, if it did.
fn stop_registry(registry: &mut Option<JoinHandle<()>>, hello: &mut Option<Id>) -> Option<Id> {
    if let Some(h) = registry.take() {
        h.abort();
    }
    hello.take()
}

async fn end_session(http: Http, done: Option<std::sync::mpsc::Sender<()>>) {
    // (No READY comes any more for what still waits for one.)
    http.stop_waiting();
    match tokio::time::timeout(std::time::Duration::from_secs(8), http.logout()).await {
        _ if http.login_refused() => log::info!("logout: Discord had already ended this login"),
        Ok(Ok(())) => log::info!("logout: the session was ended at Discord"),
        Ok(Err(e)) => log::warn!("logout: Discord didn't end the session ({e:#}); it stays listed under Devices until it is logged out there"),
        Err(_) => log::warn!("logout: no answer from Discord; the session stays listed under Devices until it is logged out there"),
    }
    if let Some(done) = done {
        let _ = done.send(());
    }
}

// Keep the first click responsive, then send only the latest state in each
// interval. The timer holds no channel or flags that could go stale.
#[derive(Default)]
struct VoiceToggles {
    next: Option<tokio::time::Instant>,
    pending: bool,
}

impl VoiceToggles {
    fn send_now(&mut self, now: tokio::time::Instant) -> bool {
        self.pending = self.next.is_some_and(|at| now < at);
        if !self.pending {
            self.next = Some(now + std::time::Duration::from_millis(750));
        }
        !self.pending
    }

    fn deadline(&self) -> Option<tokio::time::Instant> {
        self.next.filter(|_| self.pending)
    }
}

/// When the member searches of "@" lists, pickers and the search box go to
/// the gateway: as Discord web's, once nothing new was typed for a moment,
/// and the same one again only after a minute. The gateway ends a session
/// that sends more than 120 messages a minute, so they keep apart, too.
#[derive(Default)]
struct MemberSearch {
    /// The one waiting to go: what it asks, when, and its task.
    waiting: Option<((Id, String), tokio::time::Instant, Option<tokio::task::AbortHandle>)>,
    /// When the last one went.
    went: Option<tokio::time::Instant>,
    asked: HashMap<(Id, String), tokio::time::Instant>,
}

impl MemberSearch {
    const QUIET: std::time::Duration = std::time::Duration::from_millis(200);
    /// (Leaves room for everything else that goes there.)
    const GAP: std::time::Duration = std::time::Duration::from_millis(750);
    const KEPT: std::time::Duration = std::time::Duration::from_secs(60);

    /// When a search for `what` goes, asked for at `now` (the one waiting
    /// gives way to it). None: it went already, or needn't.
    fn at(&mut self, what: (Id, String), now: tokio::time::Instant) -> Option<tokio::time::Instant> {
        if let Some((what, at, task)) = self.waiting.take() {
            if at > now {
                self.asked.remove(&what);
                if let Some(task) = task {
                    task.abort();
                }
            } else {
                self.went = Some(at);
            }
        }
        self.asked.retain(|_, at| now.saturating_duration_since(*at) < Self::KEPT);
        if self.asked.contains_key(&what) {
            return None;
        }
        let at = self.went.map_or(now, |went| went + Self::GAP).max(now + Self::QUIET);
        self.asked.insert(what.clone(), at);
        self.waiting = Some((what, at, None));
        Some(at)
    }
}

/// The MicSoundboard plugin's live application audio in the running call.
struct MicAppAudio {
    gen: u64,
    channel: Id,
    app: String,
    audio: voice::AppAudio,
}

/// Start capturing `app` for the mic, reporting a failure as a toast.
fn start_mic_app(call: Option<&voice::VoiceHandle>, gen: u64, channel: Id, app: String, volume: f32, em: &Emitter) -> Option<MicAppAudio> {
    let call = call?;
    match call.start_app_audio(&app, volume) {
        Ok(audio) => Some(MicAppAudio { gen, channel, app, audio }),
        Err(e) => {
            log::warn!("voice: couldn't capture '{app}' for the mic: {e}");
            em.emit(Event::Error(crate::i18n::trf("Couldn't capture audio from {app}: {e}", &[("app", &app), ("e", &e)])));
            None
        }
    }
}

async fn run(mut rx: UnboundedReceiver<Command>, base: Emitter) {
    load_client_identity();
    #[cfg(windows)]
    tokio::task::spawn_blocking(crate::login_view::remove_old_data);
    // Dev aids: RUSTCORD_CAPABILITIES=<number|none> picks what IDENTIFY sends;
    // RUSTCORD_DUMP_SHAPES=<folder> records the shape of gateway events there.
    if let Ok(c) = crate::diagnostics::dev_var("RUSTCORD_CAPABILITIES") {
        gateway::set_capabilities(c.parse().ok());
    }
    if let Ok(dir) = crate::diagnostics::dev_var("RUSTCORD_DUMP_SHAPES") {
        discord::shape::record_to(dir.into());
    }
    // Replaced by the session's own emitter at each login.
    let mut em = base.clone();
    let mut http = Http::new(None);
    let mut gateway: Option<UnboundedSender<GatewayCommand>> = None;
    // The gateway connection's task, to know when it has closed (quitting).
    let mut gateway_task: Option<JoinHandle<()>> = None;
    let mut member_search = MemberSearch::default();
    let mut registry: Option<JoinHandle<()>> = None;
    // The account the registry loop says hello for (sharing, not Invisible).
    let mut registry_hello: Option<Id> = None;
    // Each place's search still under way.
    let mut searching: HashMap<Option<Id>, JoinHandle<()>> = HashMap::new();
    // The voice call, and where you are (to resend op 4 on mute / deafen).
    let mut call: Option<voice::VoiceHandle> = None;
    // Which call that is, as the app counts them.
    let mut call_gen = 0;
    let mut voice_where: Option<(Option<Id>, Id, bool, bool)> = None;
    // MicSoundboard's live application audio: the running capture and what was last asked for.
    let mut mic_app: Option<MicAppAudio> = None;
    let mut mic_app_wanted: Option<(u64, Id, String, f32)> = None;
    let mut suppressed = false;
    // Your camera is on in the call (voice states say so: `self_video`).
    let mut video_on = false;
    // The voice regions nearest you, fastest first (measured at each gateway connection).
    let rtc_regions: crate::rtc_regions::Shared = Default::default();
    let regions = rtc_regions.clone();
    let voice_state = move |guild: Option<Id>, channel: Option<Id>, mute: bool, deaf: bool, video: bool| {
        let mut state = serde_json::json!({
            "op": 4,
            "d": {
                "guild_id": guild.map(|g| g.to_string()),
                "channel_id": channel.map(|c| c.to_string()),
                "self_mute": mute,
                "self_deaf": deaf,
                "self_video": video,
            }
        });
        crate::rtc_regions::add_to(&regions, &mut state["d"]);
        state
    };
    // Per-person volumes (and local mutes as 0), applied to every call.
    let mut user_volumes: std::collections::HashMap<u64, f32> = std::collections::HashMap::new();
    let mut default_volume = 1.0;
    // The voice channel's bitrate, applied to every call (64 kbit/s until the app says).
    let mut voice_bitrate: Option<u32> = None;
    // Discord hands back a token with each ack; the next ack sends it.
    let mut ack_token: std::sync::Arc<tokio::sync::Mutex<Option<String>>> = Default::default();
    let mut ack_queue: std::sync::Arc<AckQueue> = Default::default();
    // Your presence, and the check of whether you're away (see `presence`).
    let presence: crate::presence::Shared = Default::default();
    tokio::spawn(crate::presence::watch(presence.clone()));
    // Rich Presence: the local discord-ipc pipe, and the games' activities as
    // they go into your presence (with a generation so a slow lookup can't
    // overwrite a newer update).
    let rpc_user: crate::rpc::SharedUser = std::sync::Arc::new(std::sync::Mutex::new(serde_json::Value::Null));
    // "Listening to Spotify" (beside the games' activities), the token it is read with
    // (None: Spotify isn't connected or doesn't show as status; looked up again later)
    // and whether a look is under way.
    let spotify_now: std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>> = Default::default();
    let spotify_token: std::sync::Arc<std::sync::Mutex<Option<(Option<String>, std::time::Instant)>>> = Default::default();
    let spotify_busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // "Listening to SoundCloud": a task of its own, told whether to share.
    let (soundcloud, soundcloud_rx) = unbounded_channel();
    tokio::spawn(crate::soundcloud::run(soundcloud_rx, presence.clone()));
    // MusicRichPresence (Rencord): polled only while its config says so.
    let (music_presence, music_presence_rx) = unbounded_channel();
    tokio::spawn(crate::music_rich_presence::run(music_presence_rx, presence.clone()));
    // Bumped by every login, and when its connections change: a look started
    // before doesn't put its token or its track into what comes after.
    let spotify_login = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let rpc_gen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    // CustomRPC's own generation: its activity takes the same asset maps as
    // games' Rich Presence, but resolving one must not cancel the other.
    let custom_gen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    // Your status is saved one change at a time, and only the newest of those
    // waiting: (how many were asked for, whose turn it is).
    let mut status_saves: std::sync::Arc<(std::sync::atomic::AtomicU64, tokio::sync::Mutex<()>)> = Default::default();
    /// How many games' names are looked up (see `Command::RpcActivities`).
    const MAX_RPC_APPS: usize = 32;
    let rpc_names: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> = Default::default();
    let rpc_assets: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> = Default::default();
    // Each application's uploaded pictures (asset key → ID), looked up once.
    let rpc_asset_ids: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, std::collections::HashMap<String, String>>>> = Default::default();
    // Picture URLs Discord didn't take as external assets: not asked for again
    // (a game repeating them would otherwise repeat the request each update).
    let rpc_assets_failed: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>> = Default::default();
    let mut rpc_server: Option<tokio::task::JoinHandle<()>> = None;

    // Friend-list changes, one at a time and paced (see `relationship_queue`).
    let rel_queue = {
        let (tx, rx) = unbounded_channel::<RelJob>();
        tokio::spawn(relationship_queue(rx));
        tx
    };
    // Messages, one at a time and in order (see `send_queue`). Every login has
    // a queue of its own: none waits behind what the last account still sends.
    let new_send_queue = || {
        let (tx, rx) = unbounded_channel::<SendJob>();
        tokio::spawn(self::send_queue(rx));
        tx
    };
    let mut send_queue = new_send_queue();

    let mut toggles = VoiceToggles::default();
    loop {
        let cmd = if let Some(at) = toggles.deadline() {
            match tokio::time::timeout_at(at, rx.recv()).await {
                Ok(cmd) => cmd,
                Err(_) => {
                    toggles.send_now(tokio::time::Instant::now());
                    if let (Some((guild, channel, mute, deaf)), Some(g)) = (voice_where, &gateway) {
                        let _ = g.send(GatewayCommand::Send(voice_state(guild, Some(channel), mute, deaf, video_on)));
                    }
                    continue;
                }
            }
        } else {
            rx.recv().await
        };
        let Some(cmd) = cmd else { break };
        // (This thread's share of the allocator, now and then.)
        crate::diagnostics::release_this_threads_memory();
        match cmd {
            Command::Login { session, account, token } => {
                toggles = VoiceToggles::default();
                if let Some(g) = gateway.take() {
                    let _ = g.send(GatewayCommand::Shutdown);
                }
                // (The account that said hello says it's away: no longer on it.)
                if let Some(me) = stop_registry(&mut registry, &mut registry_hello) {
                    tokio::spawn(crate::registry::away(me, std::time::Duration::from_secs(10)));
                }
                em = base.for_session(session);
                http = Http::for_session(token.clone());
                send_queue = new_send_queue();
                new_ack_session(&mut ack_queue, &mut ack_token);
                status_saves = Default::default();
                // The last account's Spotify token and track aren't this one's,
                // nor are the games' activities still being looked up for it.
                spotify_login.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                rpc_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                custom_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Ok(mut c) = spotify_token.lock() {
                    *c = None;
                }
                if let Ok(mut s) = spotify_now.lock() {
                    *s = None;
                }
                // Discord refusing the login on a request ends the session
                // here as its gateway refusing it does (#153).
                let refused = em.clone();
                http.on_login_refused(move || refused.emit(Event::LoginRefused));
                // Show the account as it was last time while the gateway
                // connects (READY for a big account takes a few seconds).
                if let Some(account) = account {
                    let em = em.clone();
                    crate::cache::show_ready(account, move |snapshot| em.emit(Event::CachedReady(snapshot)));
                }
                // Dev aid: RUSTCORD_DUMP_API="/a|/b" saves those GET responses
                // as JSON next to the log (for studying Discord's API shapes),
                // once READY has had time to arrive: web asks nothing before it.
                // More can follow while the window runs: paths written one per
                // line to `rustcord-dev-api.txt` in the temp folder. One every
                // four seconds, a person's pace.
                if let Ok(paths) = crate::diagnostics::dev_var("RUSTCORD_DUMP_API") {
                    let http = http.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                        let dir = crate::paths::config_dir().map(|d| d.join("api-dump"));
                        let Some(dir) = dir else { return };
                        let _ = std::fs::create_dir_all(&dir);
                        let more = std::env::temp_dir().join("rustcord-dev-api.txt");
                        let mut queue: std::collections::VecDeque<String> = paths.split('|').filter(|p| !p.is_empty()).map(String::from).collect();
                        let mut i = 0;
                        loop {
                            if let Ok(text) = std::fs::read_to_string(&more) {
                                let _ = std::fs::remove_file(&more);
                                queue.extend(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
                            }
                            if let Some(path) = queue.pop_front() {
                                let body = match http.request(reqwest::Method::GET, &path, None).await {
                                    Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                                    Err(e) => format!("error: {e:#}"),
                                };
                                let _ = std::fs::write(dir.join(format!("{i}.json")), body);
                                log::info!("api dump {i}: {path}");
                                i += 1;
                            }
                            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                        }
                    });
                }
                let (gtx, grx) = unbounded_channel();
                // Connect as a fresh Discord web page does: with the status
                // "unknown", so Discord keeps the account's own (an invisible
                // account stays invisible); READY's settings follow. Nothing
                // is asked of the API before READY: web doesn't, and a fresh
                // login's first API request was where Discord ended it (#153).
                let start = {
                    let em = em.clone();
                    presence.lock().map(|mut p| p.start(gtx.clone(), move || em.emit(Event::CustomStatusExpired))).unwrap_or_default()
                };
                let (em2, http2, presence2, regions2) = (em.clone(), http.clone(), presence.clone(), rtc_regions.clone());
                let (spotify2, looks2) = (spotify_token.clone(), spotify_login.clone());
                gateway_task = Some(tokio::spawn(async move {
                    log::info!("gateway: connecting");
                    let emit = move |mut e: GatewayEvent| {
                        // Discord retires the old login as it hands over the new
                        // one: every request from here on sends the new one, not
                        // only those after the app has heard of it.
                        match &e {
                            GatewayEvent::TokenRefreshed(token) => http2.set_token(token.clone()),
                            GatewayEvent::Connected => http2.set_session_live(true),
                            GatewayEvent::Connecting | GatewayEvent::Disconnected { .. } | GatewayEvent::Fatal(_) => http2.set_session_live(false),
                            GatewayEvent::AuthFailed => {
                                http2.set_session_live(false);
                                http2.login_over();
                            }
                            GatewayEvent::Dispatch { .. } => {}
                        }
                        if let GatewayEvent::Dispatch { name, data } = &mut e {
                            match name.as_str() {
                                "READY" => {
                                    // (Taken out: they hold tokens, and the app
                                    // keeps READY on disk for the next start.)
                                    http2.know_connections(data.as_object_mut().and_then(|d| d.remove("connected_accounts")));
                                    settings_from_ready(data, &presence2, &http2, &em2);
                                    crate::rtc_regions::refresh(&regions2);
                                }
                                // An account was linked, unlinked or changed
                                // (such as "Display Spotify as your status").
                                "USER_CONNECTIONS_UPDATE" => http2.know_connections(None),
                                _ => {}
                            }
                            // Your status looks Spotify up anew with them.
                            if matches!(name.as_str(), "READY" | "USER_CONNECTIONS_UPDATE") {
                                looks2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                if let Ok(mut c) = spotify2.lock() {
                                    *c = None;
                                }
                            }
                        }
                        em2.emit(Event::Gateway(e));
                    };
                    gateway::run(token, start, grx, emit).await;
                }));
                gateway = Some(gtx);
            }
            Command::Token(token) => http.set_token(token),
            Command::SetStatus { status, custom, emoji, current } => {
                if let Ok(mut p) = presence.lock() {
                    p.set_settings(crate::presence::Settings { status: status.clone(), custom: custom.clone(), emoji, afk_timeout: None });
                }
                let (http, em, saves) = (http.clone(), em.clone(), status_saves.clone());
                let mine = saves.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                tokio::spawn(async move {
                    let _turn = saves.1.lock().await;
                    let error = match saves.0.load(std::sync::atomic::Ordering::SeqCst) == mine {
                        true => http.save_status(&status, custom.as_ref(), current).await.err().map(|e| format!("{e:#}")),
                        false => None,
                    };
                    em.emit(Event::StatusSaved { error });
                });
            }
            Command::PresenceSettings(s) => {
                if let Ok(mut p) = presence.lock() {
                    p.set_settings(s);
                }
            }
            Command::Ack { channel, msg, viewed, flags, at_once } => {
                let Some(mut turn) = ack_queue.wait(channel, msg, viewed, flags) else { continue };
                let (http, tok, queue) = (http.clone(), ack_token.clone(), ack_queue.clone());
                tokio::spawn(async move {
                    let mut wait = if at_once { Duration::ZERO } else { Duration::from_secs(3) };
                    loop {
                        tokio::time::sleep(wait).await;
                        let Some(mark) = queue.take(channel, turn) else { return };
                        let sent = {
                            let mut token = tok.lock().await;
                            let sent = http.ack(channel, mark.msg, token.clone(), mark.viewed, mark.flags).await;
                            sent.map(|next| *token = next)
                        };
                        // Discord wants a long pause: the channel is told to be read after
                        // that, up to where it is read by then.
                        let Some(held) = sent.err().as_ref().and_then(discord::http::ApiError::held) else { return };
                        let Some(again) = queue.put_back(channel, mark) else { return };
                        (turn, wait) = (again, held);
                    }
                });
            }
            Command::AckDrop(channel) => ack_queue.let_go(channel),
            Command::AckManual { channel, msg, mentions } => {
                ack_queue.let_go(channel);
                let http = http.clone();
                tokio::spawn(async move {
                    let _ = http.ack_manual(channel, msg, mentions).await;
                });
            }
            Command::SubscribeMembers { guild, channel, windows } => {
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Send(member_subscription(guild, channel, windows)));
                }
            }
            Command::SubscribeGuild(guild) => {
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Send(guild_subscription(guild)));
                }
            }
            Command::EditChannel { channel, patch } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    // Only a failure is told: the channel list shows the
                    // change, as on Discord (the same for the two below).
                    if let Err(e) = http.edit_channel(channel, patch).await {
                        em.emit(Event::Error(crate::i18n::trf("Couldn't save the channel: {e}", &[("e", &format!("{e:#}"))])));
                    }
                });
            }
            Command::DeleteChannel(channel) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Err(e) = http.delete_channel(channel).await {
                        em.emit(Event::Error(crate::i18n::trf("Couldn't delete the channel: {e}", &[("e", &format!("{e:#}"))])));
                    }
                });
            }
            Command::CreateChannel { guild, body } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Err(e) = http.create_channel(guild, body).await {
                        em.emit(Event::Error(crate::i18n::trf("Couldn't create it: {e}", &[("e", &format!("{e:#}"))])));
                    }
                });
            }
            Command::AddServer { request, captcha } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    use crate::features::AddServerRequest as R;
                    // Discord's error code, and the error as text.
                    let refused = |e| (discord::http::ApiError::code_of(&e), format!("{e:#}"));
                    let result = match &request {
                        R::Create(body) => http.create_guild(body, captcha.as_ref()).await.map_err(refused),
                        R::Join { code, input, session } => http.join_invite(code, input, session.as_deref(), captcha.as_ref()).await.map_err(refused),
                        R::Accept { key, session, instance, context } => {
                            let context: Vec<(&str, serde_json::Value)> = context.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                            let id = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse().ok()).map(Id);
                            // The server joined, or (a group DM's invite) the channel.
                            http.accept_invite(crate::invites::base_code(key), session.as_deref(), instance.as_deref(), &context, captcha.as_ref())
                                .await
                                .map_err(refused)
                                .inspect(|v| {
                                    // A server that takes applications: you
                                    // aren't in it yet, your application is.
                                    if v["join_request"].is_object() {
                                        em.emit(Event::InviteApplication { key: key.clone(), invite: v.clone() });
                                    }
                                })
                                .and_then(|v| id(&v["guild"]["id"]).or_else(|| id(&v["guild_id"])).or_else(|| id(&v["channel"]["id"])).ok_or((None, "Discord didn't say what was joined".to_string())))
                        }
                    };
                    let code = result.as_ref().err().and_then(|(code, _)| *code);
                    let result = result.map_err(|(_, e)| e);
                    let captcha = result.as_ref().err().and_then(|e| crate::captcha_view::Challenge::from_error(e));
                    // Discord's own words, without "Discord returned 400:".
                    let result = result.map_err(|e| e.split_once(": ").filter(|(head, _)| head.starts_with("Discord returned")).map_or(e.clone(), |(_, why)| why.to_string()));
                    em.emit(Event::AddServer { request, result, captcha, code });
                });
            }
            Command::LookupInvite { key, path, card } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let answer = looked_up(http.lookup_invite(&path, card).await);
                    em.emit(Event::InviteLookedUp { key, answer });
                });
            }
            Command::LookupGift { code, agreement } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let answer = looked_up(http.lookup_gift(&code, agreement).await);
                    em.emit(Event::GiftLookedUp { code, answer });
                });
            }
            Command::ClaimGift { code, channel } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.claim_gift(&code, Some(channel)).await.map(|_| ()).map_err(|e| {
                        let refused = e.downcast_ref::<discord::http::ApiError>();
                        // (Sent again after each "slow down", until it gave up.)
                        let status = refused.map(|a| a.status).or(format!("{e}").starts_with("rate limited").then_some(429));
                        Refusal { status, code: refused.and_then(|a| a.code), message: format!("{e:#}") }
                    });
                    em.emit(Event::GiftClaimed { code, result });
                });
            }
            Command::CreateInvite { channel, to, invite, location } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.create_invite(channel, invite, location).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Invite { channel, to, result });
                });
            }
            Command::SendInvite { user, dm, content, nonce, location } => {
                let kind = SendKind::Invite { user, dm, content, nonce, location };
                let _ = send_queue.send(SendJob { http: http.clone(), em: em.clone(), kind });
            }
            Command::GuildSettings { guilds, notify } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let error = http.guild_settings(guilds).await.err().map(|e| format!("{e:#}"));
                    match (notify, error) {
                        (Some(guild), error) => em.emit(Event::GuildSettingsSaved { guild, error }),
                        (None, Some(e)) => em.emit(Event::Error(crate::i18n::trf("Couldn't save the server setting: {e}", &[("e", &e)]))),
                        (None, None) => {}
                    }
                });
            }
            Command::AnswerRequest { channel, accept } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Err(e) = http.answer_message_request(channel, accept).await {
                        em.emit(Event::Error(crate::i18n::trf("Couldn't answer the message request: {e}", &[("e", &format!("{e:#}"))])));
                    }
                });
            }
            Command::FetchRequestPreviews(ids) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    for chunk in ids.chunks(25) {
                        match http.message_request_previews(chunk).await {
                            Ok(p) => em.emit(Event::RequestPreviews(p)),
                            Err(e) => log::warn!("message request previews: {e:#}"),
                        }
                    }
                });
            }
            Command::Ignore { user, on, location } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.set_ignored(user, on, location).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Ignored { user, on, result });
                });
            }
            Command::FetchApps(ids) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    for chunk in ids.chunks(20) {
                        let mut apps = http.apps_public(chunk).await.unwrap_or_else(|e| {
                            log::warn!("game info: {e:#}");
                            Vec::new()
                        });
                        // Box art comes from Discord's game database.
                        match http.games(chunk).await {
                            Ok(games) => {
                                for game in games {
                                    match apps.iter_mut().find(|a| a.id == game.id) {
                                        Some(app) => app.game_cover = game.game_cover,
                                        None => apps.push(game),
                                    }
                                }
                            }
                            Err(e) => log::debug!("game covers: {e:#}"),
                        }
                        if !apps.is_empty() {
                            em.emit(Event::Apps(apps));
                        }
                    }
                });
            }
            Command::SendFriendRequest { name, note, captcha } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let Err(e) = http.send_friend_request(&name, note.as_deref(), captcha.as_ref()).await else {
                        em.emit(Event::FriendRequest(Ok(name)));
                        return;
                    };
                    let error = format!("{e:#}");
                    // Asked once: a second challenge means the answer wasn't taken.
                    match crate::captcha_view::Challenge::from_error(&error) {
                        Some(challenge) if captcha.is_none() => em.emit(Event::FriendRequestCaptcha { name, note, challenge }),
                        Some(_) => em.emit(Event::FriendRequest(Err(crate::i18n::tr("Discord didn't accept the captcha. Try again.").into()))),
                        None => em.emit(Event::FriendRequest(Err(friend_request_error(e.downcast_ref(), &error, &name)))),
                    }
                });
            }
            Command::FetchQuests => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let (quests, orbs) = tokio::join!(http.quests(), http.orb_balance());
                    em.emit(Event::Quests(quests.map(|q| (q, orbs.ok())).map_err(|e| format!("{e:#}"))));
                });
            }
            Command::EnrollQuest { quest, sealed } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    match http.enroll_quest(quest, sealed.as_deref()).await {
                        Ok(()) => {
                            // (The quest's card shows it's accepted.)
                            let (quests, orbs) = tokio::join!(http.quests(), http.orb_balance());
                            em.emit(Event::Quests(quests.map(|q| (q, orbs.ok())).map_err(|e| format!("{e:#}"))));
                        }
                        Err(e) => em.emit(Event::Error(crate::i18n::trf("Couldn't accept the quest: {e}", &[("e", &format!("{e:#}"))]))),
                    }
                });
            }
            Command::FetchShop => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    em.emit(Event::Shop(http.collectibles_shop().await.map_err(|e| format!("{e:#}"))));
                });
            }
            Command::VoiceState { guild, channel, mute, deaf } => {
                toggles = VoiceToggles::default();
                voice_where = channel.map(|c| (guild, c, mute, deaf));
                // (Joining, leaving and rejoining all start without the camera: the
                // call that was sending it is over.)
                if std::mem::take(&mut video_on) {
                    em.emit(Event::Camera(Ok(None)));
                }
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Send(voice_state(guild, channel, mute, deaf, false)));
                }
            }
            Command::CheckConnection => {
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Check);
                }
            }
            Command::VoiceMoved(channel) => {
                if let Some((guild, at, mute, deaf)) = voice_where.as_mut() {
                    *at = channel;
                    // The new channel's call starts without the camera.
                    if std::mem::take(&mut video_on) {
                        em.emit(Event::Camera(Ok(None)));
                        if let Some(g) = &gateway {
                            let _ = g.send(GatewayCommand::Send(voice_state(*guild, Some(channel), *mute, *deaf, false)));
                        }
                    }
                }
            }
            Command::VoiceConnect { gen, user, session_id, token, endpoint, server, channel, stage, encrypted_before } => {
                let cfg = voice::VoiceConfig { user_id: user.0, session_id, token, endpoint, server_id: server.0, channel_id: channel.0, stage, encrypted_before };
                let em2 = em.clone();
                let on_event = move |e| em2.emit(Event::Voice(gen, e));
                let rt = tokio::runtime::Handle::current();
                // A call still running here was moved to another voice server: the
                // streams being watched keep playing through the new one.
                let handle = match call.take() {
                    Some(old) => {
                        // The camera's pictures went to the old call: it stops,
                        // rather than show as on while nothing is sent.
                        if std::mem::take(&mut video_on) {
                            em.emit(Event::Camera(Ok(None)));
                            if let (Some(g), Some((guild, channel, mute, deaf))) = (&gateway, &voice_where) {
                                let _ = g.send(GatewayCommand::Send(voice_state(*guild, Some(*channel), *mute, *deaf, false)));
                            }
                        }
                        old.reconnect(cfg, rt, on_event)
                    }
                    None => voice::VoiceHandle::connect(cfg, rt, on_event),
                };
                if let Some((_, _, mute, deaf)) = voice_where {
                    handle.set_self_mute(mute || suppressed);
                    handle.set_self_deaf(deaf);
                }
                handle.set_default_volume(default_volume);
                for (user, volume) in &user_volumes {
                    handle.set_user_volume(*user, Some(*volume));
                }
                if let Some(bitrate) = voice_bitrate {
                    handle.set_bitrate(bitrate);
                }
                // Other people's cameras: the app reads their pictures from here.
                let feeds = handle.camera_feeds();
                feeds.set_wake(eframe::new_picture);
                em.emit(Event::CameraFeeds(feeds));
                call = Some(handle);
                call_gen = gen;
                mic_app = None;
                if let Some((g, ch, app, volume)) = mic_app_wanted.clone() {
                    if g == gen && voice_where.is_some_and(|w| w.1 == ch) {
                        mic_app = start_mic_app(call.as_ref(), g, ch, app, volume, &em);
                    }
                }
            }
            Command::RpcUser(user) => {
                if user.is_null() {
                    if let Some(server) = rpc_server.take() {
                        server.abort();
                    }
                } else if rpc_server.is_none() {
                    // (It outlives the session it's started in.)
                    let (user, em) = (rpc_user.clone(), base.clone());
                    rpc_server = Some(tokio::spawn(crate::rpc::serve(user, move |e| em.emit(Event::Rpc(e)))));
                }
                if let Ok(mut u) = rpc_user.lock() {
                    *u = user;
                }
            }
            Command::RpcActivities(list, join) => {
                let gen = rpc_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let (http, presence) = (http.clone(), presence.clone());
                let (gen_now, names, assets) = (rpc_gen.clone(), rpc_names.clone(), rpc_assets.clone());
                let (asset_ids, failed) = (rpc_asset_ids.clone(), rpc_assets_failed.clone());
                tokio::spawn(async move {
                    let mut out = Vec::new();
                    for (client_id, activity) in &list {
                        // The application's name ("Playing <name>"), looked up once,
                        // for a few dozen applications at most (any program on the
                        // PC can connect, each with an ID of its choosing).
                        let (known, full) = names.lock().map(|n| (n.get(client_id).cloned(), n.len() >= MAX_RPC_APPS)).unwrap_or((None, true));
                        let name = match known {
                            Some(n) => n,
                            None if full => "a game".to_string(),
                            None => {
                                let n = http
                                    .request(reqwest::Method::GET, &format!("/oauth2/applications/{client_id}/rpc"), None)
                                    .await
                                    .ok()
                                    .and_then(|v| v["name"].as_str().map(String::from))
                                    .unwrap_or_else(|| "a game".to_string());
                                if let Ok(mut m) = names.lock() {
                                    m.insert(client_id.clone(), n.clone());
                                }
                                n
                            }
                        };
                        // Image URLs become Discord "external assets" (mp:external/…),
                        // and picture keys the application's asset IDs.
                        let map = resolve_rpc_assets(&http, client_id, activity, &assets, &asset_ids, &failed).await;
                        out.push(crate::rpc::to_gateway(client_id, &name, activity, &map, join));
                    }
                    // (Checked under the lock a login's fresh presence takes: a
                    // newer list, or another account, has taken over.)
                    if let Ok(mut p) = presence.lock() {
                        if gen_now.load(std::sync::atomic::Ordering::SeqCst) != gen {
                            return;
                        }
                        log::info!("rpc: {} game activit{} in presence", out.len(), if out.len() == 1 { "y" } else { "ies" });
                        p.set_games(out);
                    }
                });
            }
            Command::CustomActivity(activity) => {
                use std::sync::atomic::Ordering::SeqCst;
                let gen = custom_gen.fetch_add(1, SeqCst) + 1;
                let Some(activity) = activity else {
                    if let Ok(mut p) = presence.lock() {
                        p.set_custom_rpc(None);
                    }
                    continue;
                };
                let (http, presence) = (http.clone(), presence.clone());
                let (gen_now, assets, asset_ids, failed) = (custom_gen.clone(), rpc_assets.clone(), rpc_asset_ids.clone(), rpc_assets_failed.clone());
                tokio::spawn(async move {
                    let client_id = activity["application_id"].as_str().unwrap_or("0").to_string();
                    let map = resolve_rpc_assets(&http, &client_id, &activity, &assets, &asset_ids, &failed).await;
                    let out = crate::rpc::custom_to_gateway(&activity, &map);
                    if let Ok(mut p) = presence.lock() {
                        if gen_now.load(SeqCst) != gen {
                            return;
                        }
                        p.set_custom_rpc(Some(out));
                    }
                });
            }
            Command::GatewaySend(payload) => {
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Send(payload));
                }
            }
            Command::CompareRegions(reply) => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::rtc_regions::compare().await);
                });
            }
            Command::VoiceBitrate(bitrate) => {
                log::info!("voice: sending at the channel's {} kbit/s", bitrate / 1000);
                voice_bitrate = Some(bitrate);
                if let Some(c) = &call {
                    c.set_bitrate(bitrate);
                }
            }
            Command::VoiceUserVolume { user, volume } => {
                match volume {
                    Some(volume) => user_volumes.insert(user.0, volume),
                    None => user_volumes.remove(&user.0),
                };
                if let Some(c) = &call {
                    c.set_user_volume(user.0, volume);
                }
            }
            Command::VoiceDefaultVolume(volume) => {
                default_volume = volume;
                if let Some(c) = &call {
                    c.set_default_volume(volume);
                }
            }
            Command::VoiceDisconnect => {
                toggles = VoiceToggles::default();
                mic_app = None;
                mic_app_wanted = None;
                if let Some(c) = call.take() {
                    c.disconnect();
                }
                if std::mem::take(&mut video_on) {
                    em.emit(Event::Camera(Ok(None)));
                }
            }
            Command::SoundCloud { share } => {
                let _ = soundcloud.send(crate::soundcloud::Msg::Share { on: share, http: http.clone() });
            }
            Command::MusicRichPresence { config } => {
                let _ = music_presence.send(crate::music_rich_presence::Msg { config, http: http.clone() });
            }
            Command::HideActivities => {
                spotify_login.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                rpc_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                custom_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Ok(mut s) = spotify_now.lock() {
                    *s = None;
                }
                // (Before the lock: a track found at this moment is then
                // dropped, see `soundcloud::run`.)
                let _ = soundcloud.send(crate::soundcloud::Msg::Share { on: false, http: http.clone() });
                let _ = music_presence.send(crate::music_rich_presence::Msg { config: None, http: http.clone() });
                if let Ok(mut p) = presence.lock() {
                    p.hide_activities();
                }
            }
            Command::SpotifyPoll(user) => {
                use std::sync::atomic::Ordering::SeqCst;
                if spotify_busy.swap(true, SeqCst) {
                    continue;
                }
                let (http, presence, busy) = (http.clone(), presence.clone(), spotify_busy.clone());
                let (slot, cache) = (spotify_now.clone(), spotify_token.clone());
                let (login, started) = (spotify_login.clone(), spotify_login.load(SeqCst));
                let same_login = move || login.load(SeqCst) == started;
                tokio::spawn(async move {
                    let now = async {
                        // The token lasts an hour; "no Spotify here" is asked again every ten minutes.
                        let cached = cache.lock().ok().and_then(|c| c.clone()).filter(|(token, at)| at.elapsed().as_secs() < if token.is_some() { 45 * 60 } else { 10 * 60 });
                        let token = match cached {
                            Some((token, _)) => token,
                            None => {
                                let token = match http.spotify_status_token().await {
                                    Ok(Some(token)) => {
                                        log::info!("spotify: connected; watching what it plays");
                                        Some(token)
                                    }
                                    Ok(None) => {
                                        log::info!("spotify: not connected to this account, or \"Display Spotify as your status\" is off");
                                        None
                                    }
                                    Err(e) => {
                                        log::warn!("spotify: couldn't get the connection's token: {e:#}");
                                        None
                                    }
                                };
                                if let Ok(mut c) = cache.lock() {
                                    if same_login() {
                                        *c = Some((token.clone(), std::time::Instant::now()));
                                    }
                                }
                                token
                            }
                        }?;
                        match http.spotify_playing(&token).await {
                            Ok(playing) => {
                                let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
                                playing.and_then(|p| crate::rpc::spotify_activity(&p, user.0, now_ms))
                            }
                            Err(e) => {
                                // An expired token is fetched again on the next look; anything
                                // else (offline, rate limit) keeps what was showing.
                                if e.to_string() == "401" {
                                    if let Ok(mut c) = cache.lock() {
                                        *c = None;
                                    }
                                } else {
                                    log::debug!("spotify: currently-playing answered {e:#}");
                                }
                                slot.lock().ok().and_then(|s| s.clone())
                            }
                        }
                    }
                    .await;
                    let changed = match slot.lock() {
                        // Another account logged in meanwhile: not its track.
                        Ok(_) if !same_login() => false,
                        Ok(mut s) => {
                            let changed = !crate::rpc::spotify_same(s.as_ref(), now.as_ref());
                            if changed {
                                *s = now.clone();
                            }
                            changed
                        }
                        Err(_) => false,
                    };
                    if changed {
                        match &now {
                            Some(a) => log::info!("spotify: listening to a track ({} ms long) in presence", a["timestamps"]["end"].as_u64().unwrap_or(0).saturating_sub(a["timestamps"]["start"].as_u64().unwrap_or(0))),
                            None => log::info!("spotify: nothing playing; removed from presence"),
                        }
                        // (Checked again under the lock a login's fresh presence takes.)
                        if let Ok(mut p) = presence.lock() {
                            if same_login() {
                                p.set_spotify(now);
                            }
                        }
                    }
                    busy.store(false, SeqCst);
                });
            }
            Command::Camera(device) => {
                let was_on = video_on;
                let result = match device {
                    None => {
                        if let Some(c) = &call {
                            c.set_camera(None);
                        }
                        video_on = false;
                        Ok(None)
                    }
                    Some(device) => {
                        // Opening a camera takes up to a second: off the async threads. A camera
                        // another preview just let go of can need a moment, hence the retries.
                        let opened = tokio::task::spawn_blocking(move || {
                            let device = if device.is_empty() {
                                voice::cameras().into_iter().next().map(|c| c.id).ok_or_else(|| "no camera is connected".to_string())?
                            } else {
                                device
                            };
                            let mut last = String::new();
                            for attempt in 0..3 {
                                if attempt > 0 {
                                    std::thread::sleep(std::time::Duration::from_millis(400));
                                }
                                match voice::Camera::open(&device, eframe::new_picture) {
                                    Ok(camera) => return Ok(camera),
                                    Err(e) => last = e,
                                }
                            }
                            Err(last)
                        })
                        .await
                        .unwrap_or_else(|_| Err("the camera could not be started".into()));
                        match (opened, &call) {
                            (Ok(camera), Some(c)) => {
                                if c.set_camera(Some(&camera)) {
                                    video_on = true;
                                    Ok(Some(std::sync::Arc::new(camera)))
                                } else {
                                    Err("the call has ended".to_string())
                                }
                            }
                            (Ok(_), None) => Err("you're not connected to voice".to_string()),
                            (Err(e), _) => Err(e),
                        }
                    }
                };
                if video_on != was_on {
                    if let (Some((guild, channel, mute, deaf)), Some(g)) = (voice_where, &gateway) {
                        let _ = g.send(GatewayCommand::Send(voice_state(guild, Some(channel), mute, deaf, video_on)));
                    }
                }
                em.emit(Event::Camera(result));
            }
            Command::VoiceSuppress(on) => {
                suppressed = on;
                if let Some(c) = &call {
                    c.set_self_mute(voice_where.is_some_and(|w| w.2) || on);
                }
            }
            Command::VoiceMicSound { gen, channel, sound } => {
                let there = gen == call_gen && voice_where.is_some_and(|w| w.1 == channel);
                if !there || !call.as_ref().is_some_and(|c| c.play_mic_sound(sound)) {
                    log::info!("voice: a soundboard sound for the mic was dropped (another call, no call audio, or too many waiting)");
                }
            }
            Command::VoiceMicApp { gen, channel, app, volume } => {
                let app = app.map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
                mic_app_wanted = app.map(|app| (gen, channel, app, volume));
                let wanted = mic_app_wanted
                    .as_ref()
                    .filter(|(g, c, ..)| *g == call_gen && voice_where.is_some_and(|w| w.1 == *c));
                let same = match (&mic_app, wanted) {
                    (Some(running), Some((g, c, app, _))) => running.gen == *g && running.channel == *c && running.app == *app,
                    _ => false,
                };
                if same {
                    if let (Some(running), Some((_, _, _, volume))) = (mic_app.as_ref(), wanted) {
                        running.audio.set_volume(*volume);
                    }
                } else {
                    mic_app = None;
                    if let Some((g, c, app, volume)) = wanted.cloned() {
                        mic_app = start_mic_app(call.as_ref(), g, c, app, volume, &em);
                    }
                }
            }
            Command::VoiceSelfState { mute, deaf } => {
                // The device gates first (what you hear and send changes at once), then one
                // voice state update tells Discord and everyone else.
                if let Some(c) = &call {
                    c.set_self_mute(mute || suppressed);
                    c.set_self_deaf(deaf);
                }
                if let (Some((guild, channel, _, _)), Some(g)) = (voice_where, &gateway) {
                    voice_where = Some((guild, channel, mute, deaf));
                    if toggles.send_now(tokio::time::Instant::now()) {
                        let _ = g.send(GatewayCommand::Send(voice_state(guild, Some(channel), mute, deaf, video_on)));
                    }
                } else {
                    log::warn!("voice: mute/deafen changed but no voice channel is known to the backend");
                }
            }
            Command::SpotifyPlay { track, position_ms } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Err(e) = http.spotify_play(&track, position_ms).await {
                        em.emit(Event::Error(crate::i18n::trf("Listen Along: {e}", &[("e", &format!("{e:#}"))])));
                    }
                });
            }
            Command::SpotifyPlaylists => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http
                        .spotify_playlists()
                        .await
                        .map(|list| serde_json::Value::Array(list.into_iter().map(|(n, u)| serde_json::json!([n, u])).collect()))
                        .map_err(|e| format!("{e:#}"));
                    em.emit(Event::Api { tag: "spotify:playlists".into(), result });
                });
            }
            Command::Spotify(request) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    match request {
                        SpotifyRequest::State => em.emit(Event::SpotifyPlayer(http.spotify_player().await.map_err(|e| format!("{e:#}")))),
                        SpotifyRequest::Playlists => em.emit(Event::SpotifyMyPlaylists(http.spotify_my_playlists().await.map_err(|e| format!("{e:#}")))),
                        SpotifyRequest::Do(cmd) => match http.spotify_command(&cmd).await {
                            Ok(()) => {
                                // Spotify takes a moment to show the change.
                                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                                em.emit(Event::SpotifyPlayer(http.spotify_player().await.map_err(|e| format!("{e:#}"))));
                            }
                            Err(e) => em.emit(Event::SpotifyFailed(format!("{e:#}"))),
                        },
                    }
                });
            }
            Command::Registry { me, share, invisible } => {
                stop_registry(&mut registry, &mut registry_hello);
                // Invisible: away, not a hello (it would say you're online), nor
                // a bye (that would take your badge away).
                let say = match (share, invisible) {
                    (false, _) => crate::registry::Say::Bye,
                    (true, true) => crate::registry::Say::Away,
                    (true, false) => crate::registry::Say::Hello,
                };
                registry_hello = (say == crate::registry::Say::Hello).then_some(me);
                registry = Some(tokio::spawn(crate::registry::run(em.clone(), me, say)));
            }
            Command::RegistryLookup(users) => {
                tokio::spawn(crate::registry::ask(em.clone(), users));
            }
            Command::Api { tag, method, path, body } => {
                let request = ApiRequest { tag, method, path, body, context: None };
                tokio::spawn(api_request(http.clone(), em.clone(), Box::new(request), None));
            }
            Command::ApiGetsPaced(gets) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    for (tag, path) in gets {
                        let result = http.request(reqwest::Method::GET, &path, None).await.map_err(|e| format!("{e:#}"));
                        em.emit(Event::Api { tag, result });
                        tokio::time::sleep(std::time::Duration::from_millis(50 + rand::random::<u64>() % 200)).await;
                    }
                });
            }
            Command::ApiSolved { request, captcha } => {
                tokio::spawn(api_request(http.clone(), em.clone(), request, Some(captcha)));
            }
            Command::AckBulk(lists) => {
                let (http, em, queue) = (http.clone(), em.clone(), ack_queue.clone());
                tokio::spawn(async move {
                    // (All at once, Discord answered "too many requests" to the later ones.)
                    // Back to back as well: this route has a limit its headers don't show
                    // (429s 1.2 s apart, each asking to wait ~0.7 s). So every bulk ack,
                    // from this Mark as Read or another one clicked meanwhile, takes its
                    // turn and goes a second after the last one was answered, as on
                    // Discord web.
                    for read_states in lists {
                        let mut last = queue.last.lock().await;
                        if let Some(at) = *last {
                            tokio::time::sleep_until(at + std::time::Duration::from_secs(1)).await;
                        }
                        if queue.ended.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        let body = serde_json::json!({ "read_states": read_states });
                        let result = http.request(reqwest::Method::POST, "/read-states/ack-bulk", Some(body)).await.map_err(|e| format!("{e:#}"));
                        *last = Some(tokio::time::Instant::now());
                        drop(last);
                        let failed = result.is_err();
                        em.emit(Event::Api { tag: "gm:ack".into(), result });
                        if failed {
                            break;
                        }
                    }
                });
            }
            Command::ApiReason { tag, method, path, body, reason } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    // Header values must be visible ASCII: percent-encode the rest, like Discord's client.
                    let reason: String = reason
                        .bytes()
                        .map(|b| if (0x20..0x7f).contains(&b) && b != b'%' { (b as char).to_string() } else { format!("%{b:02X}") })
                        .collect();
                    let result = http.request_with(method, &path, body, &[("X-Audit-Log-Reason", reason)]).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Api { tag, result });
                });
            }
            Command::ApiContext { tag, method, path, body, context } => {
                let request = ApiRequest { tag, method, path, body, context: Some(context) };
                tokio::spawn(api_request(http.clone(), em.clone(), Box::new(request), None));
            }
            Command::ApiUpload { tag, path, fields, file } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.upload_form(&path, &fields, file).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Api { tag, result });
                });
            }
            Command::Schedule { tag, message, at } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.schedule_message(&message, &at).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Api { tag, result });
                });
            }
            Command::StoreFiles { tag, channel, uploads } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.store_files(channel, &uploads, None).await.map(serde_json::Value::Array).map_err(|e| format!("{e:#}"));
                    em.emit(Event::Api { tag, result });
                });
            }
            Command::ApiRaw { tag, method, path, body } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http
                        .request_raw(method, &path, body, &[])
                        .await
                        .map(|(status, body)| serde_json::json!({ "status": status, "body": body }))
                        .map_err(|e| format!("{e:#}"));
                    em.emit(Event::Api { tag, result });
                });
            }
            Command::Account { tag, method, path, body, mfa } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = account_request(&http, method, &path, body, mfa).await;
                    em.emit(Event::Api { tag, result });
                });
            }

            Command::LeaveGuild(guild) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Err(e) = http.leave_guild(guild).await {
                        em.emit(Event::Error(crate::i18n::trf("Couldn't leave the server: {e}", &[("e", &format!("{e:#}"))])));
                    }
                });
            }
            Command::LeaveGroup { channel, silent } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    match http.leave_group(channel, silent).await {
                        Ok(()) => em.emit(Event::GroupLeft(channel)),
                        Err(e) => em.emit(Event::Error(crate::i18n::trf("Couldn't leave the group: {e}", &[("e", &format!("{e:#}"))]))),
                    }
                });
            }
            Command::FetchGuildProfile(guild) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.guild_profile(guild).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::GuildProfile { guild, result });
                });
            }
            Command::StreamCreate { guild, channel, region } => {
                if let Some(g) = &gateway {
                    let kind = if guild.is_some() { "guild" } else { "call" };
                    // As web's STREAM_START: the channel's Region Override (or the DM call's
                    // region), else the measured closest region.
                    let region = region.or_else(|| crate::rtc_regions::nearest(&rtc_regions));
                    let _ = g.send(GatewayCommand::Send(serde_json::json!({
                        "op": 18,
                        "d": { "type": kind, "guild_id": guild.map(|g| g.to_string()), "channel_id": channel.to_string(), "preferred_region": region }
                    })));
                }
            }
            Command::StreamWatch(key) => {
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Send(serde_json::json!({ "op": 20, "d": { "stream_key": key } })));
                }
            }
            Command::StreamDelete(key) => {
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Send(serde_json::json!({ "op": 19, "d": { "stream_key": key } })));
                }
            }
            Command::StreamSetPaused { key, paused } => {
                if let Some(g) = &gateway {
                    let _ = g.send(GatewayCommand::Send(serde_json::json!({ "op": 22, "d": { "stream_key": key, "paused": paused } })));
                }
            }
            Command::GoLiveConnect { gen, cfg, source, quality, audio } => {
                let em2 = em.clone();
                match &call {
                    Some(c) => {
                        let h = c.start_stream(cfg, source, quality, audio, tokio::runtime::Handle::current(), eframe::new_picture, move |e| em2.emit(Event::Stream(gen, e)));
                        em.emit(Event::StreamHandle(gen, Some(std::sync::Arc::new(h)), None));
                    }
                    None => em.emit(Event::Stream(gen, voice::StreamEvent::Disconnected { reason: Some("you're not connected to voice".into()) })),
                }
            }
            Command::WatchConnect { gen, cfg } => {
                let em2 = em.clone();
                match &call {
                    Some(c) => {
                        let h = c.watch_stream(cfg, tokio::runtime::Handle::current(), eframe::new_picture, move |e| em2.emit(Event::Stream(gen, e)));
                        em.emit(Event::StreamHandle(gen, None, Some(std::sync::Arc::new(h))));
                    }
                    None => em.emit(Event::Stream(gen, voice::StreamEvent::Disconnected { reason: Some("you're not connected to voice".into()) })),
                }
            }
            Command::SearchMembers { guild, query, limit } => {
                let query = query.to_lowercase();
                if let Some((g, at)) = gateway.as_ref().and_then(|g| Some((g.clone(), member_search.at((guild, query.clone()), tokio::time::Instant::now())?))) {
                    // (Server Settings' lists, which ask for 200, go without
                    // who is online, as Discord web's.)
                    let search = GatewayCommand::Send(serde_json::json!({
                        "op": 8,
                        "d": { "guild_id": [guild.to_string()], "query": query, "limit": limit, "presences": limit < 200 }
                    }));
                    let wait = tokio::spawn(async move {
                        tokio::time::sleep_until(at).await;
                        let _ = g.send(search);
                    });
                    if let Some((.., task)) = &mut member_search.waiting {
                        *task = Some(wait.abort_handle());
                    }
                }
            }
            Command::RequestMembers { guild, users, presences } => {
                if let Some(g) = &gateway {
                    let ids: Vec<String> = users.iter().map(|u| u.to_string()).collect();
                    let _ = g.send(GatewayCommand::Send(serde_json::json!({
                        "op": 8,
                        "d": { "guild_id": [guild.to_string()], "user_ids": ids, "presences": presences }
                    })));
                }
            }
            Command::FetchPins { channel, before } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.pins(channel, before.as_deref()).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Pins { channel, before, result });
                });
            }
            Command::AckPins(channel) => {
                let http = http.clone();
                tokio::spawn(async move {
                    if let Err(e) = http.ack_pins(channel).await {
                        log::warn!("pins of {channel} not marked as seen: {e:#}");
                    }
                });
            }
            Command::Search { guild, channel, dms, query, filters } => {
                let (http, em) = (http.clone(), em.clone());
                // (The one before in the same place isn't waited for any more.)
                let place = search_place(guild, channel, dms);
                if let Some(before) = searching.remove(&place) {
                    before.abort();
                }
                let search = tokio::spawn(async move {
                    let found = if dms { http.search_dms(&filters).await } else { http.search(guild, channel, &filters).await };
                    let (result, channels) = match found {
                        Ok(found) => (Ok((found.total, found.hits)), found.channels),
                        Err(e) => (Err(format!("{e:#}")), Vec::new()),
                    };
                    em.emit(Event::Search { place, query, filters, result, channels });
                });
                searching.insert(place, search);
            }
            Command::FetchMentions { before, guild, roles, everyone } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    em.emit(Event::Mentions { before, result: http.mentions(before, guild, roles, everyone).await.map_err(|e| format!("{e:#}")) });
                });
            }
            Command::DeleteMention(message) => {
                let http = http.clone();
                tokio::spawn(async move {
                    if let Err(e) = http.delete_mention(message).await {
                        log::warn!("inbox: couldn't take the mention off the list: {e:#}");
                    }
                });
            }
            Command::FetchGifs(query) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.gifs(query.as_deref()).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Gifs { query, result });
                });
            }
            Command::Relationship { user, add, location } => {
                let op = if add { RelOp::Add { request: Default::default(), captcha: None } } else { RelOp::Remove };
                let _ = rel_queue.send(RelJob { http: http.clone(), em: em.clone(), user, op, location: Some(location) });
            }
            Command::AcceptSuggestion { user } => {
                let request = discord::http::FriendRequest { suggested: true, stranger: false };
                let _ = rel_queue.send(RelJob { http: http.clone(), em: em.clone(), user, op: RelOp::Add { request, captcha: None }, location: Some("Friends") });
            }
            Command::AcceptStranger { user } => {
                let request = discord::http::FriendRequest { suggested: false, stranger: true };
                let _ = rel_queue.send(RelJob { http: http.clone(), em: em.clone(), user, op: RelOp::Add { request, captcha: None }, location: None });
            }
            Command::AddFriendSolved { user, captcha, request } => {
                let _ = rel_queue.send(RelJob { http: http.clone(), em: em.clone(), user, op: RelOp::Add { request, captcha: Some(captcha) }, location: None });
            }
            Command::Block { tag, user, on, location } => {
                let _ = rel_queue.send(RelJob { http: http.clone(), em: em.clone(), user, op: RelOp::Block { tag, on }, location: Some(location) });
            }
            Command::PageRequest { request, wanted, reply } => page_request(request, wanted, reply),
            Command::Quit { done } => {
                if let Some(c) = call.take() {
                    c.disconnect();
                }
                if let Some(g) = gateway.take() {
                    let _ = g.send(GatewayCommand::Shutdown);
                }
                let task = gateway_task.take();
                // Off the registry too, in the same 1.2 s: the badge stops saying
                // you're on it now.
                let away = stop_registry(&mut registry, &mut registry_hello);
                tokio::spawn(async move {
                    let closed = async {
                        if let Some(task) = task {
                            let _ = tokio::time::timeout(std::time::Duration::from_millis(1200), task).await;
                        }
                    };
                    let said = async {
                        if let Some(me) = away {
                            crate::registry::away(me, std::time::Duration::from_millis(1200)).await;
                        }
                    };
                    tokio::join!(closed, said);
                    let _ = done.send(());
                });
            }
            Command::Logout { done } => {
                toggles = VoiceToggles::default();
                if let Some(g) = gateway.take() {
                    let _ = g.send(GatewayCommand::Shutdown);
                }
                if let Ok(mut p) = presence.lock() {
                    p.stop();
                }
                tokio::spawn(end_session(std::mem::replace(&mut http, Http::new(None)), done));
                new_ack_session(&mut ack_queue, &mut ack_token);
                // (The account that said hello says it's away: no longer on it.)
                if let Some(me) = stop_registry(&mut registry, &mut registry_hello) {
                    tokio::spawn(crate::registry::away(me, std::time::Duration::from_secs(10)));
                }
            }
            Command::SessionOver => {
                toggles = VoiceToggles::default();
                if let Some(g) = gateway.take() {
                    let _ = g.send(GatewayCommand::Shutdown);
                }
                if let Ok(mut p) = presence.lock() {
                    p.stop();
                }
                http = Http::new(None);
                new_ack_session(&mut ack_queue, &mut ack_token);
                // (The account that said hello says it's away: no longer on it.)
                if let Some(me) = stop_registry(&mut registry, &mut registry_hello) {
                    tokio::spawn(crate::registry::away(me, std::time::Duration::from_secs(10)));
                }
            }
            Command::EndSession { token, done } => {
                tokio::spawn(end_session(Http::new(Some(token)), done));
            }
            Command::FetchAround { tag, channel, around, limit } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.messages_around(channel, around, limit).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Api { tag, result });
                });
            }
            Command::FetchMessages { channel, page, size, request } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    use crate::store::Page;
                    let limit = size as u8;
                    let result = match page {
                        Page::Latest => http.messages(channel, None, limit).await,
                        Page::Before(b) => http.messages(channel, Some(b), limit).await,
                        Page::After(a) => http.messages_after(channel, a, limit).await,
                        Page::Around(m) => http.messages_around(channel, m, limit).await.map(|v| discord::model::read_list(&v).unwrap_or_default()),
                    };
                    em.emit(Event::Messages { channel, page, size, request, result: result.map_err(|e| format!("{e:#}")) });
                });
            }
            Command::LoadCachedMessages { account, channel } => {
                let em = em.clone();
                tokio::spawn(async move {
                    let list = tokio::task::spawn_blocking(move || crate::cache::load_messages(account, channel)).await.ok().flatten();
                    em.emit(Event::CachedMessages { channel, list });
                });
            }
            Command::Send(msg) if !msg.uploads.is_empty() => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move { send_message(&http, msg, &em).await });
            }
            Command::Send(msg) => {
                let _ = send_queue.send(SendJob { http: http.clone(), em: em.clone(), kind: SendKind::Message(msg) });
            }
            Command::Edit { channel, id, content, mentions } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let error = http.edit_message(channel, id, &content, mentions.as_ref()).await.err().map(|e| format!("{e:#}"));
                    em.emit(Event::MessageChanged { channel, msg: id, deleted: false, error });
                });
            }
            Command::Delete { channel, id } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let error = http.delete_message(channel, id).await.err().map(|e| format!("{e:#}"));
                    em.emit(Event::MessageChanged { channel, msg: id, deleted: true, error });
                });
            }
            Command::Typing(channel) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Ok(Some(ms)) = http.trigger_typing(channel).await {
                        em.emit(Event::Cooldown { channel, ms });
                    }
                });
            }
            Command::React { channel, msg, emoji, add, burst, location } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Err(e) = http.react(channel, msg, &emoji, add, burst, location).await {
                        em.emit(Event::ReactFailed { channel, msg, emoji, add, burst, error: format!("{e:#}") });
                    }
                });
            }
            Command::Pin { channel, msg, pinned } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    if let Err(e) = http.set_pinned(channel, msg, pinned).await {
                        em.emit(Event::PinFailed { channel, msg, pinned, error: format!("{e:#}") });
                    }
                });
            }
            Command::FetchProfile { user, guild, ask } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    let result = http.user_profile(user, guild, ask).await.map_err(|e| format!("{e:#}"));
                    em.emit(Event::Profile { user, guild, result });
                });
            }
            Command::OpenDm(user) => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    match http.open_dm(user).await {
                        Ok(v) => em.emit(Event::DmOpened(v)),
                        Err(e) => em.emit(Event::Error(crate::i18n::trf("Couldn't open DM: {e}", &[("e", &e)]))),
                    }
                });
            }
            Command::SaveAttachment { url, name } => {
                let (http, em) = (http.clone(), em.clone());
                tokio::spawn(async move {
                    // (The dialog waits on a thread of its own, not the network's.)
                    let title = crate::i18n::tr("Save File").to_string();
                    let picked = tokio::task::spawn_blocking(move || rfd::FileDialog::new().set_title(title).set_file_name(name).save_file()).await.ok().flatten();
                    let Some(path) = picked else { return };
                    let shown = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    match http.download_to(&url, &path).await {
                        Ok(_) => em.emit(Event::Info(crate::i18n::trf("Saved {name}.", &[("name", &shown)]))),
                        Err(e) => em.emit(Event::Error(crate::i18n::trf("Couldn't download {name}: {e}", &[("name", &shown), ("e", &format!("{e:#}"))]))),
                    }
                });
            }
            Command::FetchBytes(url) => {
                let (client, em) = (http.plain_client().clone(), em.clone());
                tokio::spawn(async move {
                    let result = async {
                        let resp = client.get(&url).send().await?.error_for_status()?;
                        Ok::<_, reqwest::Error>(resp.bytes().await?)
                    }
                    .await
                    .map(|b| std::sync::Arc::<[u8]>::from(b.to_vec()))
                    .map_err(|e| e.without_url().to_string());
                    em.emit(Event::Bytes { url, result });
                });
            }
            Command::FetchTheme(url) => spawn_theme_fetch(http.plain_client().clone(), url, em.clone()),
            Command::FetchThemeImports { quick, generation, css } => spawn_theme_imports(http.plain_client().clone(), quick, generation, css, em.clone()),
            Command::FetchWallpaper { url, backdrop, view } => spawn_wallpaper_fetch(http.plain_client().clone(), url, backdrop, view, em.clone()),
            Command::FetchTextPreview(url) => {
                let (client, em) = (http.plain_client().clone(), em.clone());
                tokio::spawn(async move {
                    let result = fetch_text_preview(&client, &url).await;
                    em.emit(Event::TextPreview { url, result });
                });
            }
            Command::FetchSpotifyPage(src) => spawn_spotify_page(http.plain_client().clone(), src, em.clone()),
            Command::FetchUsrbg => spawn_usrbg_fetch(http.plain_client().clone(), em.clone()),
            Command::DetectedGame(game) => {
                if let Ok(mut p) = presence.lock() {
                    p.set_detected(game);
                }
            }
            Command::FetchDetectables(etag) => {
                let (client, em) = (http.plain_client().clone(), em.clone());
                tokio::spawn(async move {
                    let result = fetch_detectables(&client, etag).await;
                    if let Err(e) = &result {
                        log::warn!("games: Discord's list of games didn't arrive: {e}");
                    }
                    em.emit(Event::DetectablesSaved(result));
                });
            }
            Command::CheckDomain(host) => {
                let (client, em) = (http.plain_client().clone(), em.clone());
                tokio::spawn(async move {
                    let harmful = harmful_site(&client, host.clone()).await;
                    em.emit(Event::DomainChecked { host, harmful });
                });
            }
        }
    }
}

/// Resolve an RPC activity's pictures for the gateway: image URLs become
/// Discord external assets at `/applications/{id}/external-assets` (cached,
/// and failures aren't asked for again), and asset keys become the
/// application's asset IDs from `/oauth2/applications/{id}/assets`. Shared by
/// games' Rich Presence and CustomRPC.
async fn resolve_rpc_assets(
    http: &discord::Http,
    client_id: &str,
    activity: &serde_json::Value,
    assets: &std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
    asset_ids: &std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, std::collections::HashMap<String, String>>>>,
    failed: &std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
) -> std::collections::HashMap<String, String> {
    let asked = |u: &String| assets.lock().map(|a| a.contains_key(u)).unwrap_or(true) || failed.lock().map(|f| f.contains(u)).unwrap_or(true);
    let wanted: Vec<String> = crate::rpc::image_urls(activity).into_iter().filter(|u| !asked(u)).collect();
    if !wanted.is_empty() {
        let body = serde_json::json!({ "urls": wanted });
        let answer = http.request(reqwest::Method::POST, &format!("/applications/{client_id}/external-assets"), Some(body)).await;
        if let (Ok(v), Ok(mut a)) = (&answer, assets.lock()) {
            for item in v.as_array().into_iter().flatten() {
                if let (Some(url), Some(path)) = (item["url"].as_str(), item["external_asset_path"].as_str()) {
                    a.insert(url.to_string(), format!("mp:{path}"));
                }
            }
        }
        let resolved = assets.lock().map(|a| a.clone()).unwrap_or_default();
        if let Ok(mut f) = failed.lock() {
            f.extend(wanted.into_iter().filter(|u| !resolved.contains_key(u)));
        }
    }
    let mut map = assets.lock().map(|a| a.clone()).unwrap_or_default();
    // Pictures named by key ("map_forest"): the gateway wants the asset's ID,
    // from the application's asset list.
    if crate::rpc::names_asset_keys(activity) {
        let known = asset_ids.lock().ok().and_then(|m| m.get(client_id).cloned());
        let ids = match known {
            Some(ids) => ids,
            None => match http.request(reqwest::Method::GET, &format!("/oauth2/applications/{client_id}/assets"), None).await {
                Ok(v) => {
                    let ids = crate::rpc::asset_ids(&v);
                    if let Ok(mut m) = asset_ids.lock() {
                        m.insert(client_id.to_string(), ids.clone());
                    }
                    ids
                }
                Err(e) => {
                    log::warn!("rpc: couldn't list application {client_id}'s assets: {e:#}");
                    // (Not asked again: none, from now on.)
                    if let Ok(mut m) = asset_ids.lock() {
                        m.insert(client_id.to_string(), Default::default());
                    }
                    Default::default()
                }
            },
        };
        map.extend(ids);
    }
    map
}

/// Discord's list of detectable games, as Discord's apps ask for it (with
/// the saved list's ETag), read and saved off the async threads.
async fn fetch_detectables(client: &reqwest::Client, etag: Option<String>) -> Result<usize, String> {
    let list = fetch_list(client, crate::games::LIST_URL, etag, crate::games::LIST_MAX_BYTES).await?;
    let save = move || crate::games::save_list(list.as_ref().map(|(body, etag)| (body.as_slice(), etag.as_deref())));
    tokio::task::spawn_blocking(save).await.map_err(|e| e.to_string())?
}

/// Whether Discord's list of harmful sites names `host`. The list is asked for
/// first when the saved one is a day old; if it doesn't come, the old one has to do.
async fn harmful_site(client: &reqwest::Client, host: String) -> bool {
    use crate::bad_domains as sites;
    let (etag, old) = tokio::task::spawn_blocking(sites::saved).await.unwrap_or((None, true));
    if old {
        let saved = match fetch_list(client, sites::LIST_URL, etag, sites::LIST_MAX_BYTES).await {
            Ok(list) => tokio::task::spawn_blocking(move || sites::save(list.as_ref().map(|(body, etag)| (body.as_slice(), etag.as_deref())))).await.unwrap_or_else(|e| Err(e.to_string())),
            Err(e) => Err(e),
        };
        if let Err(e) = saved {
            log::warn!("links: Discord's list of harmful sites didn't arrive: {e}");
        }
    }
    tokio::task::spawn_blocking(move || sites::lists(&host)).await.unwrap_or(false)
}

/// A list from Discord's CDN with its ETag, at most `most` bytes long; None
/// when the one saved with `etag` is still the newest.
async fn fetch_list(client: &reqwest::Client, url: &str, etag: Option<String>, most: usize) -> Result<Option<(Vec<u8>, Option<String>)>, String> {
    let sent = std::time::Instant::now();
    let mut req = client.get(url);
    if let Some(etag) = &etag {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag.as_str());
    }
    let mut resp = req.send().await.map_err(|e| e.without_url().to_string())?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_MODIFIED {
        discord::reqlog::record_media("GET", url, sent, Some(304), 0, None);
        return Ok(None);
    }
    if !status.is_success() {
        discord::reqlog::record_media("GET", url, sent, Some(status.as_u16()), 0, None);
        return Err(format!("Discord answered {status}"));
    }
    let new_etag = resp.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(String::from);
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        if body.len() + chunk.len() > most {
            discord::reqlog::record_media("GET", url, sent, Some(status.as_u16()), body.len() as u64, Some("too big; not read".into()));
            return Err("the list is too big".into());
        }
        body.extend_from_slice(&chunk);
    }
    discord::reqlog::record_media("GET", url, sent, Some(status.as_u16()), body.len() as u64, None);
    Ok(Some((body, new_etag)))
}

/// Why Discord refused a friend request, in its Add Friend form's words
/// (web modules 237309, 125233 and the error codes it knows). `api` is
/// Discord's answer, if it gave one; `error` the whole story, for the log.
fn friend_request_error(api: Option<&discord::http::ApiError>, error: &str, name: &str) -> String {
    use crate::i18n::{tr, trf};
    log::warn!("friend request to {name} refused: {error}");
    let Some(api) = api else {
        return tr("A network error has occurred.").into();
    };
    if api.status >= 500 {
        return tr("An internal server error has occurred, please try again.").into();
    }
    // A refused note: the form's errors name its field.
    if api.message.contains("note") {
        return tr("Notes can only contain plain text and must be under 120 characters.").into();
    }
    let text = match api.code {
        Some(80000) => return trf("{name} is not accepting friend requests. They'll have to add you to become friends.", &[("name", &name)]),
        Some(30002) => "You've maxed out your friend list. Welcome to the elite 1,000 friends club!",
        Some(80007) => "You're already friends with that user!",
        Some(40068 | 340007) => "Your account has limited access",
        Some(30059) => "You've maxed out your block list.",
        Some(30078) => "You've maxed out your pending outgoing friend requests.",
        _ => "Hm, that didn't work. Double-check that the username is correct.",
    };
    tr(text).into()
}

pub fn spawn_theme_fetch(client: reqwest::Client, url: String, em: Emitter) {
    tokio::spawn(async move {
        let (result, failed) = match fetch_theme(&client, &url).await {
            Ok((css, failed)) => (Ok(css), failed),
            Err(e) => (Err(e), None),
        };
        em.emit(Event::Theme { source: url, result, failed });
    });
}

/// The start of a text attachment as Discord web asks for it (bytes 0–50000,
/// as text/plain), and how much of the file is left after it.
async fn fetch_text_preview(client: &reqwest::Client, url: &str) -> Result<(String, u64), String> {
    use crate::ui::text_preview::PREVIEW_BYTES;
    if !url.starts_with("https://") {
        return Err("only https:// links are loaded".into());
    }
    let sent = std::time::Instant::now();
    let range = format!("bytes=0-{}", PREVIEW_BYTES - 1);
    let resp = client.get(url).header(reqwest::header::RANGE, range).header(reqwest::header::ACCEPT, "text/plain").send().await.map_err(|e| e.without_url().to_string())?;
    let mut resp = resp.error_for_status().map_err(|e| e.without_url().to_string())?;
    let status = resp.status().as_u16();
    // "bytes 0-50000/123456": the file's whole size.
    let total = resp.headers().get(reqwest::header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(|r| r.rsplit('/').next()?.parse::<u64>().ok());
    let length = resp.content_length();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        body.extend_from_slice(&chunk);
        // (A server that ignores the range sends it all: only the start is read.)
        if body.len() >= PREVIEW_BYTES {
            body.truncate(PREVIEW_BYTES);
            break;
        }
    }
    discord::reqlog::record_media("GET", url, sent, Some(status), body.len() as u64, None);
    let left = total.or(length).unwrap_or(0).saturating_sub(body.len() as u64);
    let text = tokio::task::spawn_blocking(move || crate::ui::text_preview::decode(&body, left > 0)).await.map_err(|e| e.to_string())?;
    Ok((text, left))
}

/// GitHub "blob" page URLs → raw file URLs.
fn normalize_theme_url(url: &str) -> String {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = rest.splitn(4, '/').collect();
        if parts.len() == 4 && parts[2] == "blob" {
            return format!("https://raw.githubusercontent.com/{}/{}/{}", parts[0], parts[1], parts[3]);
        }
    }
    url.to_string()
}

/// A theme file over this size isn't a theme (and isn't read further).
const THEME_MAX_BYTES: usize = 2 * 1024 * 1024;

async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    if !url.starts_with("https://") {
        return Err("only https:// links are loaded".into());
    }
    let mut resp = client.get(url).send().await.map_err(|e| e.without_url().to_string())?;
    let status = resp.status();
    let mut body = Vec::new();
    // (An error's page isn't read: its status says enough.)
    while status.is_success() {
        let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? else { break };
        body.extend_from_slice(&chunk);
        if body.len() > THEME_MAX_BYTES {
            return Err(format!("the file is over {} MB, too big for a theme", THEME_MAX_BYTES / (1024 * 1024)));
        }
    }
    if let Some(why) = not_a_theme(status, &body) {
        return Err(why);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Why a fetched file is no theme: the link answered with an error (GitHub
/// answers a mistyped one with 404 and a page of its own), or with a web
/// page instead of CSS (a repository's page rather than the file).
fn not_a_theme(status: reqwest::StatusCode, body: &[u8]) -> Option<String> {
    if !status.is_success() {
        return Some(crate::i18n::trf("the link answered {status}", &[("status", &status)]));
    }
    let text = body.strip_prefix(b"\xEF\xBB\xBF".as_slice()).unwrap_or(body).trim_ascii_start();
    // (CSS never starts with a tag; `<!--` is CSS's own old comment marker.)
    (text.starts_with(b"<") && !text.starts_with(b"<!--")).then(|| "that link opens a web page, not a .css file (use the theme's download or \"raw\" link)".into())
}

/// Fetch a theme and (up to a few levels of) its `@import`s, and the first
/// import that couldn't be loaded. Imports come first so the theme's own
/// variables override them.
async fn fetch_theme(client: &reqwest::Client, url: &str) -> Result<(String, Option<(String, String)>), String> {
    let root = fetch_text(client, &normalize_theme_url(url)).await?;
    let (imported, failed) = fetch_imports(client, &root).await;
    Ok((if imported.is_empty() { root } else { format!("{imported}\n{root}") }, failed))
}

/// The CSS that `css`'s `@import`s (https:// only) bring in, up to a few
/// levels and a dozen files, joined in the order they apply, and the first
/// one that couldn't be loaded (its link and why). Google Fonts are skipped
/// (RustCord uses the fonts installed on the PC).
async fn fetch_imports(client: &reqwest::Client, css: &str) -> (String, Option<(String, String)>) {
    let mut queue: VecDeque<(String, u8)> = rencord::theme::extract_imports(css).into_iter().map(|u| (u, 1)).collect();
    let mut imported = Vec::new();
    let mut failed = None;
    while let Some((u, depth)) = queue.pop_front() {
        if imported.len() >= 12 || u.contains("fonts.googleapis.com") {
            continue;
        }
        match fetch_text(client, &normalize_theme_url(&u)).await {
            Ok(css) => {
                if depth < 3 {
                    queue.extend(rencord::theme::extract_imports(&css).into_iter().map(|x| (x, depth + 1)));
                }
                imported.push(css);
            }
            Err(e) => {
                log::info!("theme: an import wasn't loaded: {e}");
                if failed.is_none() {
                    failed = Some((u, e));
                }
            }
        }
    }
    imported.reverse();
    (imported.join("\n"), failed)
}

pub fn spawn_theme_imports(client: reqwest::Client, quick: bool, generation: u64, css: String, em: Emitter) {
    tokio::spawn(async move {
        let (css, failed) = fetch_imports(&client, &css).await;
        em.emit(Event::ThemeImports { quick, generation, css, failed });
    });
}

/// A wallpaper file over this size isn't fetched (a 4K JPEG is a few MB).
const WALLPAPER_MAX_BYTES: usize = 24 * 1024 * 1024;
/// The largest a wallpaper is kept, in pixels: bigger ones are scaled down
/// to fit (a screen shows no more, and each pixel is 4 bytes on the GPU).
const WALLPAPER_MAX_SIZE: (u32, u32) = (2560, 1600);

/// The theme's wallpaper (see `rencord::theme::Translation::wallpaper`),
/// decoded off the UI thread and fitted into [`WALLPAPER_MAX_SIZE`]. The
/// file is kept in the cache folder, so a restart shows it without asking
/// the theme's site again; only the newest one is kept.
/// A Spotify player page is at most this big (a playlist's is ~90 KB).
const SPOTIFY_PAGE_MAX: usize = 1024 * 1024;

/// Fetch a Spotify player page and read its facts (`ui::spotify_card`).
pub fn spawn_spotify_page(client: reqwest::Client, src: String, em: Emitter) {
    tokio::spawn(async move {
        let result = fetch_spotify_page(&client, &src).await;
        em.emit(Event::SpotifyPage { src, result });
    });
}

async fn fetch_spotify_page(client: &reqwest::Client, src: &str) -> Result<crate::ui::spotify_card::Details, String> {
    // (Only Spotify's player pages: `embed_view::spotify_embed` makes these.)
    if !src.starts_with("https://open.spotify.com/embed/") {
        return Err("not a Spotify player".into());
    }
    let sent = std::time::Instant::now();
    let mut resp = client.get(src).header(reqwest::header::ACCEPT, "text/html").send().await.map_err(|e| e.without_url().to_string())?;
    let status = resp.status();
    let mut body = Vec::new();
    while status.is_success() {
        let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? else { break };
        body.extend_from_slice(&chunk);
        if body.len() > SPOTIFY_PAGE_MAX {
            return Err("the page is too big".into());
        }
    }
    discord::reqlog::record_media("GET", src, sent, Some(status.as_u16()), body.len() as u64, None);
    if !status.is_success() {
        return Err(format!("the page answered {status}"));
    }
    crate::ui::spotify_card::parse(&String::from_utf8_lossy(&body))
}

/// USRBG's banner list is about 6 MB today; a larger answer is refused.
const USRBG_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Fetch USRBG's public banner list for the USRBG plugin. The plain client
/// carries no Discord token or headers; only USRBG's documented host is asked.
pub fn spawn_usrbg_fetch(client: reqwest::Client, em: Emitter) {
    tokio::spawn(async move {
        let result = fetch_usrbg(&client).await;
        em.emit(Event::Usrbg { result });
    });
}

async fn fetch_usrbg(client: &reqwest::Client) -> Result<rencord::plugins::usrbg::Data, String> {
    let url = rencord::plugins::usrbg::API_URL;
    let mut resp = client
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("USRBG answered {status}"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        body.extend_from_slice(&chunk);
        if body.len() > USRBG_MAX_BYTES {
            return Err("USRBG's banner list is too large".into());
        }
    }
    let text = String::from_utf8(body).map_err(|_| "USRBG's banner list isn't UTF-8".to_string())?;
    rencord::plugins::usrbg::Data::parse(&text)
}

pub fn spawn_wallpaper_fetch(client: reqwest::Client, url: String, backdrop: rencord::theme::Backdrop, view: [f32; 2], em: Emitter) {
    tokio::spawn(async move {
        let result = fetch_wallpaper(&client, &url, backdrop, view).await;
        em.emit(Event::Wallpaper { url, backdrop, result });
    });
}

async fn fetch_wallpaper(client: &reqwest::Client, url: &str, backdrop: rencord::theme::Backdrop, view: [f32; 2]) -> Result<(egui::ColorImage, [u8; 3]), String> {
    if let Some(own) = crate::ui::own_look::file_of(url) {
        let bytes = tokio::fs::read(own).await.map_err(|e| e.to_string())?;
        return prepare_wallpaper(bytes, backdrop, view).await;
    }
    // (A picture the theme carries in itself.)
    if let Some((_, inline)) = url.strip_prefix("data:image/").and_then(|data| data.split_once(";base64,")) {
        use base64::Engine;
        let text: String = inline.split_whitespace().collect();
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(text.trim_end_matches('=')).map_err(|e| e.to_string())?;
        return prepare_wallpaper(bytes, backdrop, view).await;
    }
    if !url.starts_with("https://") {
        return Err("only https:// pictures are loaded".into());
    }
    let dir = crate::paths::cache_dir().map(|d| d.join("theme-wallpaper"));
    let file = dir.as_ref().map(|d| d.join(format!("{:016x}", wallpaper_key(url))));
    let cached = match &file {
        Some(f) => tokio::fs::read(f).await.ok(),
        None => None,
    };
    let bytes = match cached {
        Some(bytes) => bytes,
        None => {
            let sent = std::time::Instant::now();
            // What Discord web's picture request sends: some hosts
            // (4kwallpapers.com) refuse one without a browser's user agent and
            // a Referer.
            let resp = client
                .get(url)
                .header(reqwest::header::USER_AGENT, discord::fingerprint::user_agent())
                .header(reqwest::header::REFERER, "https://discord.com/")
                .header(reqwest::header::ACCEPT, "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8")
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            let mut resp = resp.error_for_status().map_err(|e| e.without_url().to_string())?;
            let status = resp.status().as_u16();
            let mut body = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
                if body.len() + chunk.len() > WALLPAPER_MAX_BYTES {
                    discord::reqlog::record_media("GET", url, sent, Some(status), body.len() as u64, Some("too big; not read".into()));
                    return Err(format!("the picture is over {} MB", WALLPAPER_MAX_BYTES / (1024 * 1024)));
                }
                body.extend_from_slice(&chunk);
            }
            discord::reqlog::record_media("GET", url, sent, Some(status), body.len() as u64, None);
            if let (Some(dir), Some(file)) = (&dir, &file) {
                // (Only the newest wallpaper is kept.)
                if let Ok(mut old) = tokio::fs::read_dir(dir).await {
                    while let Ok(Some(entry)) = old.next_entry().await {
                        let _ = tokio::fs::remove_file(entry.path()).await;
                    }
                }
                if tokio::fs::create_dir_all(dir).await.is_ok() {
                    let _ = tokio::fs::write(file, &body).await;
                }
            }
            body
        }
    };
    prepare_wallpaper(bytes, backdrop, view).await
}

/// Decoded, fitted into [`WALLPAPER_MAX_SIZE`] and with `backdrop` applied,
/// off the UI thread.
async fn prepare_wallpaper(bytes: Vec<u8>, backdrop: rencord::theme::Backdrop, view: [f32; 2]) -> Result<(egui::ColorImage, [u8; 3]), String> {
    tokio::task::spawn_blocking(move || {
        crate::net_images::survive_panic("wallpaper", || {
            let picture = crate::net_images::decode_limited(&bytes).map_err(|e| format!("not a picture Discord Obsidian can show ({e})"))?;
            let (w, h) = WALLPAPER_MAX_SIZE;
            let texture = crate::wallpaper_filter::is_texture(picture.width(), picture.height());
            let picture = if !texture && (picture.width() > w || picture.height() > h) { picture.resize(w, h, image::imageops::FilterType::Triangle) } else { picture };
            let rgba = picture.into_rgba8();
            let rgba = if texture { crate::wallpaper_filter::tiled(&rgba, view.map(|side| side as u32), (w, h)) } else { rgba };
            // (The theme's blur, once here rather than on every frame.)
            let rgba = crate::wallpaper_filter::apply(rgba, backdrop, view);
            let average = crate::wallpaper_filter::average(&rgba);
            let size = [rgba.width() as usize, rgba.height() as usize];
            Ok((crate::net_images::rgba_into_image(size, rgba.into_raw()), average))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The cache file's name for a wallpaper link (FNV-1a).
fn wallpaper_key(url: &str) -> u64 {
    url.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// An account change; see [`Command::Account`].
async fn account_request(http: &Http, method: reqwest::Method, path: &str, body: Option<serde_json::Value>, mfa: Option<(String, String, String)>) -> Result<serde_json::Value, String> {
    use serde_json::json;
    let mut extra: Vec<(&str, String)> = Vec::new();
    if let Some((ticket, kind, data)) = mfa {
        let (status, v) = http
            .request_raw(reqwest::Method::POST, "/mfa/finish", Some(json!({ "ticket": ticket, "mfa_type": kind, "data": data })), &[])
            .await
            .map_err(|e| format!("{e:#}"))?;
        match v["token"].as_str() {
            Some(token) if status < 300 => extra.push(("X-Discord-MFA-Authorization", token.to_string())),
            _ => return Err(Http::error_message(&v)),
        }
    }
    let (status, v) = http.request_raw(method, path, body, &extra).await.map_err(|e| format!("{e:#}"))?;
    if status < 300 {
        return Ok(v);
    }
    if v["code"].as_u64() == Some(60003) && v["mfa"]["ticket"].is_string() {
        return Ok(json!({ "__mfa": v["mfa"] }));
    }
    Err(Http::error_message(&v))
}

#[cfg(test)]
mod tests {
    use super::{new_ack_session, not_a_theme, AckQueue, Id};
    use reqwest::StatusCode;

    #[test]
    fn voice_toggle_burst() {
        let mut toggles = super::VoiceToggles::default();
        let start = tokio::time::Instant::now();
        assert!(toggles.send_now(start));
        assert_eq!(toggles.deadline(), None);
        for _ in 0..101 {
            assert!(!toggles.send_now(start));
        }
        let at = toggles.deadline().unwrap();
        assert!(toggles.send_now(at));
        assert_eq!(toggles.deadline(), None);
    }

    #[test]
    fn the_open_channel_s_events_share_frames_only_when_they_come_fast() {
        let start = std::time::Instant::now();
        let mut planned = None;
        let mut waits = |ms| super::soon(&mut planned, start + std::time::Duration::from_millis(ms)).as_millis();
        assert_eq!(waits(0), 0, "the first shows at once");
        assert_eq!([10, 50, 100].map(&mut waits), [90, 50, 0], "those right after it, together");
        assert_eq!([101, 150].map(&mut waits), [99, 50], "and so on");
        assert_eq!(waits(400), 0, "until it is quiet for a while");
    }

    #[test]
    fn member_searches_never_outrun_the_gateway() {
        let mut search = super::MemberSearch::default();
        let start = tokio::time::Instant::now();
        let ms = |ms: u64| start + std::time::Duration::from_millis(ms);
        let mut at = |typed: &str, now: u64| search.at((Id(1), typed.into()), ms(now)).map(|at| (at - start).as_millis());
        assert_eq!(at("l", 0), Some(200), "after a moment without typing");
        assert_eq!(at("la", 100), Some(300), "a letter more: that one instead");
        // "la" went; the next keeps its distance.
        assert_eq!(at("lar", 400), Some(1050));
        assert_eq!(at("lars", 500), Some(1050));
        assert_eq!(at("la", 600), None, "asked a moment ago");
        assert_eq!(at("lar", 5_000), Some(5_200), "that one never went");
        assert_eq!(at("la", 61_000), Some(61_200), "a minute later it may have changed");
    }

    /// The start of what GitHub Pages answers for a mistyped link.
    const GITHUB_404: &[u8] = b"\n\n\n\n\n<!DOCTYPE html>\n<html>\n  <head>\n    <meta http-equiv=\"Content-type\" content=\"text/html; charset=utf-8\">\n    <title>Page not found &middot; GitHub Pages</title>";

    #[test]
    fn a_new_session_drops_the_last_ones_acks_and_token() {
        use std::sync::atomic::Ordering::Relaxed;
        let mut queue: std::sync::Arc<AckQueue> = Default::default();
        let mut token = std::sync::Arc::new(tokio::sync::Mutex::new(Some("last".to_string())));
        let (old_queue, old_token) = (queue.clone(), token.clone());
        new_ack_session(&mut queue, &mut token);
        // The old session's waiting lists stop; the new session starts clean.
        assert!(old_queue.ended.load(Relaxed));
        assert!(!queue.ended.load(Relaxed));
        assert!(token.try_lock().unwrap().is_none());
        assert_eq!(old_token.try_lock().unwrap().as_deref(), Some("last"));
    }

    #[test]
    fn a_channels_read_mark_waits_and_names_the_newest_message() {
        let queue = AckQueue::default();
        let turn = queue.wait(Id(1), Id(10), Some(4000), None).expect("the first one waits");
        assert_eq!(queue.wait(Id(1), Id(11), Some(4000), None), None, "the next ones join it");
        let other = queue.wait(Id(2), Id(20), None, Some(1)).expect("another channel has its own");
        assert_eq!(queue.take(Id(1), turn).map(|m| m.msg), Some(Id(11)));
        assert_eq!(queue.take(Id(1), turn), None, "sent once");
        // You wrote there, or marked it unread: not sent, and the next message
        // waits its own three seconds.
        queue.let_go(Id(2));
        let again = queue.wait(Id(2), Id(21), None, Some(1)).expect("a new wait");
        assert_eq!(queue.take(Id(2), other), None);
        assert_eq!(queue.take(Id(2), again).map(|m| m.msg), Some(Id(21)));
        // Discord wants a long pause: it waits again, and the next ones join it.
        let turn = queue.wait(Id(4), Id(40), None, None).unwrap();
        let mark = queue.take(Id(4), turn).unwrap();
        let again = queue.put_back(Id(4), mark).expect("it waits again");
        assert_eq!(queue.wait(Id(4), Id(41), None, None), None);
        let mark = queue.take(Id(4), again).unwrap();
        assert_eq!(mark.msg, Id(41));
        // (A newer one that waits already is enough.)
        let newer = queue.wait(Id(4), Id(42), None, None).unwrap();
        assert_eq!(queue.put_back(Id(4), mark), None);
        let newer = queue.take(Id(4), newer).unwrap();
        assert_eq!(newer.msg, Id(42));
        // Neither could be sent, and the older one was put back first.
        let again = queue.put_back(Id(4), mark).unwrap();
        assert_eq!(queue.put_back(Id(4), newer), None);
        let mark = queue.take(Id(4), again).unwrap();
        assert_eq!(mark.msg, Id(42));
        // Marked unread while one was being sent: it isn't sent again.
        queue.let_go(Id(4));
        assert_eq!(queue.put_back(Id(4), mark), None);
        let turn = queue.wait(Id(4), Id(43), None, None).unwrap();
        let mark = queue.take(Id(4), turn).unwrap();
        assert!(queue.put_back(Id(4), mark).is_some());
        // Signed out meanwhile.
        let last = queue.wait(Id(3), Id(30), None, None).unwrap();
        queue.ended.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(queue.take(Id(3), last), None);
    }

    #[test]
    fn a_theme_link_that_failed_is_no_theme() {
        let why = not_a_theme(StatusCode::NOT_FOUND, GITHUB_404).expect("a 404 is no theme");
        assert_eq!(why, "the link answered 404 Not Found");
        assert!(not_a_theme(StatusCode::INTERNAL_SERVER_ERROR, b":root{--a:#fff}").is_some());
        // (A web page is no theme even when the link answered 200.)
        assert!(not_a_theme(StatusCode::OK, GITHUB_404).unwrap().contains("web page"));
        assert!(not_a_theme(StatusCode::OK, b"\xEF\xBB\xBF  <html><body>").is_some());
    }

    #[test]
    fn css_is_a_theme() {
        assert_eq!(not_a_theme(StatusCode::OK, b"@import url(https://a.example/b.css);\n:root{--a:#fff}"), None);
        assert_eq!(not_a_theme(StatusCode::OK, b"\xEF\xBB\xBF/* a comment */ .x{}"), None);
        assert_eq!(not_a_theme(StatusCode::OK, b"<!-- .x{color:red} -->"), None);
        assert_eq!(not_a_theme(StatusCode::OK, b""), None);
    }
}
