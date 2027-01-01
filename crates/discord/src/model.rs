//! Typed Discord entities.
//!
//! Every struct is lenient (`#[serde(default)]`) because user-account payloads
//! vary between API revisions and partial objects are common.

use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::fmt;

/// First second of 2015, the epoch Discord snowflakes count from.
pub const DISCORD_EPOCH: u64 = 1_420_070_400_000;

/// A Discord snowflake. Serialized as a string, accepts strings or numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(pub u64);

impl Id {
    pub fn timestamp_ms(self) -> u64 {
        (self.0 >> 22) + DISCORD_EPOCH
    }

    pub fn from_timestamp_ms(ms: u64) -> Self {
        Id(ms.saturating_sub(DISCORD_EPOCH) << 22)
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        match v {
            Value::String(s) => s.parse().ok().map(Id),
            Value::Number(n) => n.as_u64().map(Id),
            _ => None,
        }
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Serialize for Id {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> de::Visitor<'de> for V {
            type Value = Id;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a snowflake id")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Id, E> {
                v.parse().map(Id).map_err(E::custom)
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Id, E> {
                Ok(Id(v))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Id, E> {
                Ok(Id(v as u64))
            }
        }
        d.deserialize_any(V)
    }
}

pub mod channel_kind {
    pub const GUILD_TEXT: u8 = 0;
    pub const DM: u8 = 1;
    pub const GUILD_VOICE: u8 = 2;
    pub const GROUP_DM: u8 = 3;
    pub const GUILD_CATEGORY: u8 = 4;
    pub const GUILD_ANNOUNCEMENT: u8 = 5;
    pub const ANNOUNCEMENT_THREAD: u8 = 10;
    pub const PUBLIC_THREAD: u8 = 11;
    pub const PRIVATE_THREAD: u8 = 12;
    pub const GUILD_STAGE_VOICE: u8 = 13;
    pub const GUILD_DIRECTORY: u8 = 14;
    pub const GUILD_FORUM: u8 = 15;
    pub const GUILD_MEDIA: u8 = 16;
    pub const MEDIA_THREAD: u8 = 19;
    /// Discord's "server hub" (Guild Space): a page of widgets, not a channel
    /// you read. Every server has one; Discord's channel list leaves it out.
    pub const GUILD_SPACE: u8 = 20;
    pub const GUILD_APP: u8 = 21;

    pub fn is_thread(k: u8) -> bool {
        matches!(k, ANNOUNCEMENT_THREAD | PUBLIC_THREAD | PRIVATE_THREAD | MEDIA_THREAD)
    }
    /// Thread-only channels: forum and media channels, whose content is posts.
    pub fn is_forum(k: u8) -> bool {
        matches!(k, GUILD_FORUM | GUILD_MEDIA)
    }
    /// Kinds Discord's channel list shows (Guild Space, lobbies and kinds
    /// newer than RustCord are left out, as Discord leaves out what it
    /// doesn't know).
    pub fn is_listed(k: u8) -> bool {
        matches!(
            k,
            GUILD_TEXT | GUILD_VOICE | GUILD_CATEGORY | GUILD_ANNOUNCEMENT | GUILD_STAGE_VOICE | GUILD_DIRECTORY | GUILD_FORUM | GUILD_MEDIA | GUILD_APP
        )
    }
    pub fn is_voice(k: u8) -> bool {
        matches!(k, GUILD_VOICE | GUILD_STAGE_VOICE)
    }
    /// Channels whose message history RustCord can show.
    pub fn is_text(k: u8) -> bool {
        matches!(k, GUILD_TEXT | DM | GROUP_DM | GUILD_ANNOUNCEMENT) || is_thread(k)
    }
}

pub mod permissions {
    pub const CREATE_INSTANT_INVITE: u64 = 1 << 0;
    pub const ADMINISTRATOR: u64 = 1 << 3;
    pub const MANAGE_CHANNELS: u64 = 1 << 4;
    pub const MANAGE_GUILD: u64 = 1 << 5;
    pub const ADD_REACTIONS: u64 = 1 << 6;
    pub const VIEW_CHANNEL: u64 = 1 << 10;
    pub const SEND_MESSAGES: u64 = 1 << 11;
    pub const EMBED_LINKS: u64 = 1 << 14;
    pub const ATTACH_FILES: u64 = 1 << 15;
    pub const USE_EXTERNAL_EMOJIS: u64 = 1 << 18;
    pub const CONNECT: u64 = 1 << 20;
    pub const MUTE_MEMBERS: u64 = 1 << 22;
    pub const DEAFEN_MEMBERS: u64 = 1 << 23;
    pub const MOVE_MEMBERS: u64 = 1 << 24;
    pub const CHANGE_NICKNAME: u64 = 1 << 26;
    pub const MANAGE_ROLES: u64 = 1 << 28;
    pub const MANAGE_GUILD_EXPRESSIONS: u64 = 1 << 30;
    pub const MANAGE_THREADS: u64 = 1 << 34;
    pub const USE_EXTERNAL_STICKERS: u64 = 1 << 37;
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ActivityEmoji {
    pub name: Option<String>,
    pub id: Option<Id>,
    pub animated: bool,
}

/// A rich presence / custom status entry.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct Activity {
    /// 0 playing, 1 streaming, 2 listening, 3 watching, 4 custom, 5 competing
    #[serde(rename = "type")]
    pub kind: u8,
    pub name: String,
    pub state: Option<String>,
    pub details: Option<String>,
    pub emoji: Option<ActivityEmoji>,
    pub application_id: Option<Id>,
    pub timestamps: Option<ActivityTimestamps>,
    pub assets: Option<ActivityAssets>,
    /// Spotify: the track ID (for Listen Along).
    pub sync_id: Option<String>,
    /// Spotify: `spotify:<user id>` party (Listen Along joins it).
    pub party: Option<ActivityParty>,
    /// Activity flags (2: others can ask to join, 16: others can listen or
    /// watch along, 256: an embedded activity, played inside a call).
    pub flags: u32,
    /// The platforms the game can be played on (`supported_platforms`), as
    /// [`platform`] bits: a game invite's card lists them. Read only.
    #[serde(deserialize_with = "platform_bits", skip_serializing)]
    pub supported_platforms: u8,
    /// The session it comes from (an invite to it names it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The game's own buttons (at most two), by label: their links aren't in anyone's
    /// presence but the owner's, and are asked for when one is clicked.
    #[serde(deserialize_with = "labels", skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<String>,
    /// Links the details and state lines open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_url: Option<String>,
    /// When it began (Unix milliseconds): the elapsed time's start without a start time.
    #[serde(deserialize_with = "lenient_u64", skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
    /// Which line its app wants under your name in lists: 0 the name,
    /// 1 `state`, 2 `details` (see [`Activity::picked_line`]).
    #[serde(deserialize_with = "lenient_u8", skip_serializing_if = "Option::is_none")]
    pub status_display_type: Option<u8>,
}

/// Button labels: the strings of a list (anything else in it, or a list that isn't one,
/// leaves no button rather than the presence unread).
fn labels<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let Value::Array(list) = Value::deserialize(d)? else { return Ok(Vec::new()) };
    Ok(list.into_iter().filter_map(|v| match v {
        Value::String(s) => Some(s),
        _ => None,
    }).collect())
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ActivityParty {
    pub id: Option<String>,
    /// [in it now, room for], when the game says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Vec<i64>>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ActivityTimestamps {
    /// Unix milliseconds (some clients send them as strings).
    #[serde(deserialize_with = "lenient_u64")]
    pub start: Option<u64>,
    #[serde(deserialize_with = "lenient_u64")]
    pub end: Option<u64>,
}

/// `null` (as well as a missing field) reads as the type's default.
/// A date and time as Discord writes one, in ms since 1970 (0: none).
fn moment<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    Ok(moment_ms(&Value::deserialize(d)?))
}

/// See [`moment`].
pub fn moment_ms(v: &Value) -> u64 {
    v.as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).and_then(|t| t.timestamp_millis().try_into().ok()).unwrap_or(0)
}

fn null_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// A list whose unreadable items are left out, so that a piece Discord adds
/// later doesn't cost the whole message. Null is empty.
fn readable_items<'de, D: Deserializer<'de>, T: de::DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    let items = Option::<Vec<serde_json::Value>>::deserialize(d)?.unwrap_or_default();
    Ok(items.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

/// `v` as a `T` (one of the records here, whose every field may be missing).
/// What can't be read in it (null where there was always a number, a kind of
/// value Discord added since) counts as missing: one odd field of one role
/// cost a server all its channels before. `None` without a readable `id`.
pub fn read<T: de::DeserializeOwned>(v: &Value) -> Option<T> {
    if let Ok(t) = T::deserialize(v) {
        return Some(t);
    }
    if !v.is_object() {
        return None;
    }
    let kind = std::any::type_name::<T>().rsplit("::").next().unwrap_or_default();
    let mut gone = Vec::new();
    let kept = readable(v, kind, &mut gone, &|v| T::deserialize(v).is_ok());
    log::warn!("{kind}: couldn't read {}", gone.join(", "));
    T::deserialize(&kept.filter(|k| k.get("id").is_some() || v.get("id").is_none())?).ok()
}

/// What of `v` (called `name`) can be read: a list without the items that
/// can't, an object without the fields that can't, however deep they sit.
/// `gone` gets the names and kinds of what is left out, never its contents.
fn readable(v: &Value, name: &str, gone: &mut Vec<String>, reads: &dyn Fn(&Value) -> bool) -> Option<Value> {
    if reads(v) {
        return Some(v.clone());
    }
    let (what, kept) = match v {
        Value::Array(items) => {
            let mut kept = Vec::new();
            for item in items {
                kept.extend(readable(item, name, gone, &|i| reads(&json!([i]))));
            }
            ("a list", Value::Array(kept))
        }
        Value::Object(fields) => {
            let mut kept = serde_json::Map::new();
            for (key, field) in fields {
                if let Some(field) = readable(field, key, gone, &|f| reads(&json!({ key: f }))) {
                    kept.insert(key.clone(), field);
                }
            }
            ("an object", Value::Object(kept))
        }
        Value::Null => ("null", Value::Null),
        Value::Bool(_) => ("true or false", Value::Null),
        Value::Number(_) => ("a number", Value::Null),
        Value::String(_) => ("text", Value::Null),
    };
    if !kept.is_null() && reads(&kept) {
        return Some(kept);
    }
    gone.push(format!("{name} ({what})"));
    None
}

/// A list of records, each read as [`read`] reads it. `None` when it's no list.
pub fn read_list<T: de::DeserializeOwned>(v: &Value) -> Option<Vec<T>> {
    Some(v.as_array()?.iter().filter_map(read).collect())
}

/// A list given as itself, or as its JSON text. READY's servers keep their
/// channels, roles, emoji and stickers as the text they arrived in (see
/// `gateway::ready_lite`) and are read from it straight into these records:
/// as a `Value` tree first, they took ten times the memory (53 MB for 130
/// servers, twice per start: the saved copy and the live one). Null is empty;
/// an item goes through [`read`] when it can't be read as it is.
fn list_or_text<'de, D: Deserializer<'de>, T: de::DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    struct ListOrText<T>(std::marker::PhantomData<T>);
    impl<'de, T: de::DeserializeOwned> de::Visitor<'de> for ListOrText<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list, or its JSON text")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1024));
            while let Some(v) = seq.next_element::<Value>()? {
                items.extend(read(&v));
            }
            Ok(items)
        }
        fn visit_str<E: de::Error>(self, text: &str) -> Result<Vec<T>, E> {
            if let Ok(items) = serde_json::from_str(text) {
                return Ok(items);
            }
            let items: Vec<&serde_json::value::RawValue> = serde_json::from_str(text).map_err(E::custom)?;
            let one = |item: &serde_json::value::RawValue| match serde_json::from_str(item.get()) {
                Ok(t) => Some(t),
                Err(_) => read(&serde_json::from_str(item.get()).ok()?),
            };
            Ok(items.into_iter().filter_map(one).collect())
        }
        fn visit_unit<E: de::Error>(self) -> Result<Vec<T>, E> {
            Ok(Vec::new())
        }
    }
    d.deserialize_any(ListOrText(std::marker::PhantomData))
}

/// The platforms an activity's game is on, one bit each (Discord's
/// `supported_platforms`: "android", "ios", "ps4"/"ps5", "xbox", "desktop",
/// "meta_quest"; the others, like "embedded", have no icon and are left out).
pub mod platform {
    pub const ANDROID: u8 = 1;
    pub const IOS: u8 = 2;
    pub const PLAYSTATION: u8 = 4;
    pub const XBOX: u8 = 8;
    pub const DESKTOP: u8 = 16;
    pub const VR: u8 = 32;
}

fn platform_bits<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let Value::Array(list) = Value::deserialize(d)? else { return Ok(0) };
    Ok(list.iter().fold(0, |bits, p| {
        bits | match p.as_str() {
            Some("android") => platform::ANDROID,
            Some("ios") => platform::IOS,
            Some("ps4" | "ps5") => platform::PLAYSTATION,
            Some("xbox") => platform::XBOX,
            Some("desktop") => platform::DESKTOP,
            Some("meta_quest") => platform::VR,
            _ => 0,
        }
    }))
}

fn lenient_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

/// A small number; anything else is left out rather than costing the activity.
fn lenient_u8<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    Ok(lenient_u64(d)?.and_then(|n| n.try_into().ok()))
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ActivityAssets {
    pub large_image: Option<String>,
    pub large_text: Option<String>,
    pub small_image: Option<String>,
    pub small_text: Option<String>,
    /// The picture across the top of this game's invites in chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite_cover_image: Option<String>,
    /// Links the large picture's text opens (shown as a line for songs and the like).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub large_url: Option<String>,
}

impl Activity {
    /// The state or details its app picked to show under a name, if it did
    /// and there is one. None: the usual text for its kind.
    pub fn picked_line(&self) -> Option<&str> {
        match self.status_display_type? {
            1 => self.state.as_deref(),
            2 => self.details.as_deref(),
            _ => None,
        }
        .filter(|s| !s.is_empty())
    }

    /// URL for a rich-presence asset key: an app asset ID, an `mp:` media
    /// proxy path, or one of the platforms Discord knows by prefix (Spotify
    /// album art, a Twitch stream's preview, a YouTube thumbnail). Never a
    /// bare web address: Discord sends outside pictures through its own proxy
    /// (`mp:external/…`), and loading one straight from wherever someone
    /// pointed their status would give that server your IP address.
    pub fn asset_url(&self, key: &str) -> Option<String> {
        if let Some(rest) = key.strip_prefix("mp:") {
            return Some(format!("https://media.discordapp.net/{rest}"));
        }
        if let Some(rest) = key.strip_prefix("spotify:") {
            return Some(format!("https://i.scdn.co/image/{rest}"));
        }
        if let Some(rest) = key.strip_prefix("twitch:") {
            return Some(format!("https://static-cdn.jtvnw.net/previews-ttv/live_user_{rest}-640x360.jpg"));
        }
        if let Some(rest) = key.strip_prefix("youtube:") {
            return Some(format!("https://i.ytimg.com/vi/{rest}/hqdefault_live.jpg"));
        }
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(format!("https://cdn.discordapp.com/app-assets/{}/{key}.png?size=160", self.application_id?))
    }

    pub fn large_image_url(&self) -> Option<String> {
        self.asset_url(self.assets.as_ref()?.large_image.as_deref()?)
    }

    /// The small picture Discord puts on the large one's corner.
    pub fn small_image_url(&self) -> Option<String> {
        self.asset_url(self.assets.as_ref()?.small_image.as_deref()?)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Presence {
    /// "online" | "idle" | "dnd" | "offline"
    pub status: String,
    pub activities: Vec<Activity>,
    /// Which apps they're on: (desktop, mobile, web), each a status or None.
    pub client_status: ClientStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ClientStatus {
    pub desktop: Option<String>,
    pub mobile: Option<String>,
    pub web: Option<String>,
    pub embedded: Option<String>,
}

impl Presence {
    /// Online only on their phone: Discord draws a phone instead of a dot.
    pub fn on_mobile(&self) -> bool {
        self.status == "online"
            && self.client_status.mobile.as_deref() == Some("online")
            && self.client_status.desktop.is_none()
            && self.client_status.web.is_none()
    }

    pub fn custom_status(&self) -> Option<&Activity> {
        self.activities.iter().find(|a| a.kind == 4)
    }

    /// First game (or other non-custom activity) and how many more there are,
    /// for Discord's "🎮 Project Zomboid +1".
    pub fn game(&self) -> Option<(String, usize)> {
        let games: Vec<&Activity> = self.activities.iter().filter(|a| a.kind != 4).collect();
        let first = games.first()?;
        Some((first.name.clone(), games.len() - 1))
    }

    /// "Playing ROBLOX" style line, for the first non-custom activity.
    pub fn activity_line(&self) -> Option<String> {
        let a = self.activities.iter().find(|a| a.kind != 4)?;
        Some(match a.kind {
            1 => format!("Streaming {}", a.name),
            2 => format!("Listening to {}", a.name),
            3 => format!("Watching {}", a.name),
            5 => format!("Competing in {}", a.name),
            _ => format!("Playing {}", a.name),
        })
    }
}

/// `GET /guilds/{id}/profile`: the card shown when you click a server tag.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GuildProfile {
    pub id: Id,
    pub name: String,
    pub icon_hash: Option<String>,
    pub member_count: u64,
    pub online_count: u64,
    #[serde(deserialize_with = "null_default")]
    pub description: String,
    pub brand_color_primary: Option<String>,
    pub tag: Option<String>,
    pub badge_hash: Option<String>,
    pub custom_banner_hash: Option<String>,
    pub traits: Vec<GuildTrait>,
    /// The games the server plays (Server Profile → Games, at most 20).
    pub game_application_ids: Vec<Id>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GuildTrait {
    pub emoji_id: Option<Id>,
    pub emoji_name: Option<String>,
    pub emoji_animated: bool,
    pub label: String,
}

/// Discord's CDN image extension for a hash: GIF for animated hashes (`a_...`),
/// PNG for still ones.
pub fn image_extension(hash: &str) -> &'static str {
    if hash.starts_with("a_") { "gif" } else { "png" }
}

impl GuildProfile {
    pub fn icon_url(&self) -> Option<String> {
        let h = self.icon_hash.as_deref()?;
        Some(format!("https://cdn.discordapp.com/icons/{}/{h}.{}?size=128", self.id, image_extension(h)))
    }

    pub fn badge_url(&self) -> Option<String> {
        Some(format!("https://cdn.discordapp.com/guild-tag-badges/{}/{}.png?size=32", self.id, self.badge_hash.as_deref()?))
    }

    pub fn banner_url(&self) -> Option<String> {
        let h = self.custom_banner_hash.as_deref()?;
        Some(format!("https://cdn.discordapp.com/discovery-splashes/{}/{h}.{}?size=600", self.id, image_extension(h)))
    }

    /// Brand colour as 0xRRGGBB.
    pub fn brand_color(&self) -> Option<u32> {
        u32::from_str_radix(self.brand_color_primary.as_deref()?.trim_start_matches('#'), 16).ok()
    }
}

/// One result from Discord's GIF picker (Klipy behind Discord's API, Tenor
/// before).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Gif {
    /// The GIF's page link (klipy.com): what gets sent, Discord embeds it.
    pub url: String,
    /// The animated GIF.
    pub src: String,
    pub gif_src: Option<String>,
    /// Still frame (cheap to show in a grid).
    pub preview: Option<String>,
    pub width: f32,
    pub height: f32,
}

impl Gif {
    /// What a picker tile plays: the MP4 clip asked for (`src`), else the GIF.
    pub fn animated(&self) -> &str {
        if self.src.is_empty() {
            self.gif_src.as_deref().unwrap_or_default()
        } else {
            &self.src
        }
    }

    /// Image for the grid tile (still frame if Discord gave one).
    pub fn still(&self) -> &str {
        self.preview.as_deref().filter(|s| !s.is_empty()).unwrap_or_else(|| self.animated())
    }
}

/// 1 friend, 2 blocked, 3 incoming request, 4 outgoing request.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Relationship {
    pub id: Id,
    #[serde(rename = "type")]
    pub kind: u8,
    /// You ignore this person (Discord's "Ignore", separate from blocking).
    #[serde(default)]
    pub user_ignored: bool,
    /// Discord takes their request for spam.
    pub is_spam_request: bool,
    pub nickname: Option<String>,
    pub user: Option<User>,
    /// When you became friends (ISO-8601).
    pub since: Option<String>,
}

impl Relationship {
    /// A friend request Discord keeps apart ("Other requests"), uncounted:
    /// it looks like spam, or is from someone you ignore.
    pub fn is_other_request(&self) -> bool {
        self.kind == 3 && (self.is_spam_request || self.user_ignored)
    }
}

/// A user's server tag (the small badge + text after their name).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PrimaryGuild {
    pub identity_guild_id: Option<Id>,
    pub identity_enabled: Option<bool>,
    pub tag: Option<String>,
    pub badge: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AvatarDecoration {
    pub asset: String,
    pub sku_id: Option<Id>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct User {
    pub id: Id,
    pub username: String,
    pub global_name: Option<String>,
    pub discriminator: Option<String>,
    pub avatar: Option<String>,
    pub bot: bool,
    // (Boxed, as most have none: there is a user in every message.)
    pub primary_guild: Option<Box<PrimaryGuild>>,
    /// Older name for `primary_guild`.
    pub clan: Option<Box<PrimaryGuild>>,
    pub avatar_decoration_data: Option<AvatarDecoration>,
    /// Nitro tier (only sent for your own account): 0 none, 1 Classic,
    /// 2 Nitro, 3 Basic.
    pub premium_type: Option<u8>,
    pub banner: Option<String>,
    pub accent_color: Option<u32>,
    pub bio: Option<String>,
    /// Discord's own system account ("OFFICIAL").
    pub system: bool,
    pub public_flags: u64,
    /// Shop cosmetics (nameplate).
    pub collectibles: Option<Box<Collectibles>>,
    /// Nitro display name style (font, effect, colours).
    pub display_name_styles: Option<DisplayNameStyle>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Collectibles {
    pub nameplate: Option<Nameplate>,
}

/// The picture behind a name in the member list, DM list and user panel.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Nameplate {
    pub asset: String,
    pub palette: Option<String>,
    pub label: Option<String>,
    /// The shop item it is.
    pub sku_id: Option<Id>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DisplayNameStyle {
    pub font_id: u32,
    pub effect_id: u32,
    pub colors: Vec<u32>,
}

/// Clyde, under whose name Discord's own apps write notes that only you see.
pub const CLYDE: Id = Id(1);
/// Clyde's picture (no account's: Discord calls it "clyde", and it's among the
/// website's own files).
const CLYDE_PICTURE: &str = "https://discord.com/assets/21780237ddb5a32a.png";

impl User {
    /// [`CLYDE`], as the author of such a note.
    pub fn clyde() -> Self {
        Self { id: CLYDE, username: "Clyde".into(), discriminator: Some("0000".into()), avatar: Some("clyde".into()), bot: true, public_flags: 1 << 16, ..Self::default() }
    }

    /// Verified app (bot) badge.
    pub fn verified_bot(&self) -> bool {
        self.bot && self.public_flags & (1 << 16) != 0
    }

    /// Still image of the user's nameplate, if they have one.
    pub fn nameplate_url(&self) -> Option<String> {
        self.nameplate_file("static.png")
    }

    /// The nameplate as it moves: an animated PNG.
    pub fn nameplate_animated_url(&self) -> Option<String> {
        self.nameplate_file("img.png")
    }

    fn nameplate_file(&self, name: &str) -> Option<String> {
        let np = self.collectibles.as_ref()?.nameplate.as_ref().filter(|n| !n.asset.is_empty())?;
        Some(format!("https://cdn.discordapp.com/assets/collectibles/{}/{name}", np.asset.trim_end_matches('/')))
    }

    /// The nameplate's palette colour (Discord's dark-theme background, 0xRRGGBB):
    /// the tint behind the picture and the plated buttons' hover.
    pub fn nameplate_color(&self) -> Option<u32> {
        let np = self.collectibles.as_ref()?.nameplate.as_ref().filter(|n| !n.asset.is_empty())?;
        Some(match np.palette.as_deref()? {
            "crimson" => 0x900007,
            "berry" => 0x893A99,
            "sky" => 0x0080B7,
            "teal" => 0x086460,
            "forest" => 0x2D5401,
            "bubble_gum" => 0xDC3E97,
            "violet" => 0x730BC8,
            "cobalt" => 0x0131C2,
            "clover" => 0x047B20,
            "lemon" => 0xF6CD12,
            "white" => 0xFFFFFF,
            "black" => 0x000000,
            _ => return None,
        })
    }

    /// Colours of a Nitro display name style (gradient when there are two).
    pub fn name_colors(&self) -> Option<&[u32]> {
        self.display_name_styles.as_ref().map(|s| s.colors.as_slice()).filter(|c| !c.is_empty())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileBadge {
    pub id: String,
    pub description: String,
    pub icon: String,
    pub link: Option<String>,
}

impl ProfileBadge {
    pub fn icon_url(&self) -> String {
        format!("https://cdn.discordapp.com/badge-icons/{}.png", self.icon)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileMeta {
    pub bio: Option<String>,
    pub pronouns: Option<String>,
    pub banner: Option<String>,
    pub accent_color: Option<u32>,
    pub theme_colors: Option<Vec<u32>>,
    pub profile_effect: Option<ProfileEffectRef>,
    /// The collectibles the profile wears (its effect and frame).
    pub collectibles: Option<Vec<ProfileCollectible>>,
}

/// One of a profile's collectibles: the shop item and its kind (1 an effect,
/// 3 a frame).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileCollectible {
    pub sku_id: Id,
    #[serde(rename = "type")]
    pub kind: u32,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileEffectRef {
    pub id: Id,
    /// The shop product the effect is (what its pictures are looked up by).
    pub sku_id: Option<Id>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileMember {
    pub nick: Option<String>,
    pub roles: Vec<Id>,
    pub joined_at: Option<String>,
    /// The display name style they set for this server (replaces their own there).
    pub display_name_styles: Option<DisplayNameStyle>,
    /// Their picture and decoration for this server.
    pub avatar: Option<String>,
    pub avatar_decoration_data: Option<AvatarDecoration>,
}

impl ProfileMember {
    /// This member with a member update's fields (GUILD_MEMBER_UPDATE): the
    /// ones it carries replace these, an explicit `null` or `[]` included;
    /// the ones it leaves out stay.
    pub fn updated(&self, update: &Value) -> Self {
        let Ok(Value::Object(mut fields)) = serde_json::to_value(self) else { return self.clone() };
        for (key, value) in update.as_object().into_iter().flatten() {
            if let Some(field) = fields.get_mut(key) {
                *field = value.clone();
            }
        }
        Self::deserialize(Value::Object(fields)).unwrap_or_else(|_| self.clone())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MutualGuild {
    pub id: Id,
    pub nick: Option<String>,
}

/// A linked account shown on a profile (Steam, Spotify, GitHub…).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ConnectedAccount {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    pub name: String,
    pub verified: bool,
    /// Extra facts some platforms share (Steam games, X followers…).
    pub metadata: Option<Value>,
}

impl ConnectedAccount {
    /// Where the account lives, when Discord links it: its platform list's
    /// `getPlatformUserUrl` (web module 573648, read 2026-11-27). Xbox,
    /// PlayStation, Battle.net, Epic, Riot, PayPal and the like have none.
    pub fn link(&self) -> Option<String> {
        let (n, id) = (crate::http::url_encode(&self.name), crate::http::url_encode(&self.id));
        Some(match self.kind.as_str() {
            "twitch" => format!("https://www.twitch.tv/{n}"),
            "youtube" => format!("https://www.youtube.com/channel/{id}"),
            // (A DID such as did:plc:…, its colons kept.)
            "bluesky" => format!("https://bsky.app/profile/{}", id.replace("%3A", ":")),
            "steam" => format!("https://steamcommunity.com/profiles/{id}"),
            "reddit" => format!("https://www.reddit.com/u/{n}"),
            "twitter" => format!("https://x.com/{n}"),
            "spotify" => format!("https://open.spotify.com/user/{id}"),
            "github" => format!("https://github.com/{n}"),
            "roblox" => format!("https://roblox.com/users/{id}/profile"),
            "ebay" => format!("https://www.ebay.com/usr/{n}"),
            "tiktok" => format!("https://www.tiktok.com/@{n}"),
            "instagram" => format!("https://www.instagram.com/{n}"),
            "letterboxd" => format!("https://letterboxd.com/{n}/"),
            "domain" => format!("https://{}/", self.id),
            _ => return None,
        })
    }
}

/// `GET /users/{id}/profile`
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct UserProfile {
    pub user: User,
    pub user_profile: Option<ProfileMeta>,
    pub guild_member_profile: Option<ProfileMeta>,
    pub guild_member: Option<ProfileMember>,
    pub badges: Vec<ProfileBadge>,
    pub guild_badges: Vec<ProfileBadge>,
    pub premium_since: Option<String>,
    /// Servers and friends you share: None where they weren't asked for
    /// (`http::ProfilePlace`).
    pub mutual_guilds: Option<Vec<MutualGuild>>,
    pub mutual_friends: Option<Vec<User>>,
    pub mutual_friends_count: Option<u32>,
    pub connected_accounts: Vec<ConnectedAccount>,
    /// Profile widgets (favourite / current / played games: "Game Collection").
    pub widgets: Vec<ProfileWidget>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub wishlist_settings: Value,
    #[serde(default)]
    pub private: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileWidget {
    pub data: ProfileWidgetData,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileWidgetData {
    #[serde(rename = "type")]
    pub kind: String,
    pub games: Vec<ProfileGame>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileGame {
    pub game_id: Id,
    /// The user's note on a favourite game ("2016-2025 :)").
    pub comment: Option<String>,
    /// Chips under a favourite game ("Obsessed", "Open to play").
    pub tags: Vec<String>,
}

/// A game (application) as Discord's public application info gives it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AppInfo {
    pub id: Id,
    pub name: String,
    pub icon: Option<String>,
    /// Store-page cover art.
    pub cover_image: Option<String>,
    /// Box art from Discord's game database (the Board's covers), a full URL.
    pub game_cover: Option<String>,
}

impl AppInfo {
    pub fn icon_url(&self) -> Option<String> {
        Some(format!("https://cdn.discordapp.com/app-icons/{}/{}.png?size=64", self.id, self.icon.as_deref()?))
    }

    /// Cover art if the app has one, else its icon (larger).
    /// One entry of `GET /games`: its name, icon and box art.
    pub fn from_game(game: &serde_json::Value) -> Option<Self> {
        let media = &game["media"];
        let cover = media["cover_url"].as_str().or_else(|| media["cover"]["value"].as_str().filter(|_| media["cover"]["type"] == "url"));
        Some(Self {
            id: Id::from_value(&game["id"])?,
            name: game["name"].as_str().unwrap_or_default().to_string(),
            icon: media["icon"]["value"].as_str().filter(|_| media["icon"]["type"] == "hash").map(str::to_string),
            cover_image: None,
            game_cover: cover.map(str::to_string),
        })
    }

    /// Box art (as Discord's Board asks for it) if the game has any, else the
    /// app's store cover, else its icon (larger).
    pub fn cover_url(&self) -> Option<String> {
        if let Some(art) = &self.game_cover {
            return Some(format!("{art}?keep_aspect_ratio=true&format=webp"));
        }
        match self.cover_image.as_deref() {
            Some(c) => Some(format!("https://cdn.discordapp.com/app-icons/{}/{c}.png?size=256", self.id)),
            None => Some(format!("https://cdn.discordapp.com/app-icons/{}/{}.png?size=256", self.id, self.icon.as_deref()?)),
        }
    }
}

impl UserProfile {
    fn pick<'a>(&'a self, f: impl Fn(&'a ProfileMeta) -> Option<&'a String>) -> Option<&'a str> {
        let nonempty = |s: Option<&'a String>| s.map(String::as_str).filter(|s| !s.trim().is_empty());
        nonempty(self.guild_member_profile.as_ref().and_then(&f))
            .or_else(|| nonempty(self.user_profile.as_ref().and_then(&f)))
    }

    pub fn bio(&self) -> Option<&str> {
        self.pick(|m| m.bio.as_ref())
            .or_else(|| self.user.bio.as_deref().filter(|s| !s.trim().is_empty()))
    }

    pub fn pronouns(&self) -> Option<&str> {
        self.pick(|m| m.pronouns.as_ref())
    }

    pub fn banner_url(&self) -> Option<String> {
        let hash = self
            .user_profile
            .as_ref()
            .and_then(|p| p.banner.clone())
            .or_else(|| self.user.banner.clone())?;
        Some(format!("https://cdn.discordapp.com/banners/{}/{hash}.{}?size=600", self.user.id, image_extension(&hash)))
    }

    pub fn accent_color(&self) -> Option<u32> {
        self.user_profile.as_ref().and_then(|p| p.accent_color).or(self.user.accent_color)
    }

    /// The servers you share, as far as they are known.
    pub fn shared_guilds(&self) -> &[MutualGuild] {
        self.mutual_guilds.as_deref().unwrap_or_default()
    }

    /// The friends you share, as far as they are known.
    pub fn shared_friends(&self) -> &[User] {
        self.mutual_friends.as_deref().unwrap_or_default()
    }

    /// How many friends you share (known without the list, for the full profile).
    pub fn shared_friend_count(&self) -> usize {
        self.mutual_friends_count.map_or(self.shared_friends().len(), |n| n as usize)
    }

    /// Fetched again, perhaps for a place that asks for less: what this answer
    /// leaves out stays as it was in the one before.
    pub fn completed_with(&mut self, before: Option<&UserProfile>) {
        if let Some(friends) = &self.mutual_friends {
            self.mutual_friends_count = Some(friends.len() as u32);
        }
        if let Some(before) = before {
            self.mutual_guilds = self.mutual_guilds.take().or_else(|| before.mutual_guilds.clone());
            self.mutual_friends = self.mutual_friends.take().or_else(|| before.mutual_friends.clone());
            self.mutual_friends_count = self.mutual_friends_count.or(before.mutual_friends_count);
        }
    }

    /// Nitro profile theme (primary, accent).
    pub fn theme_colors(&self) -> Option<(u32, u32)> {
        let c = self
            .guild_member_profile
            .as_ref()
            .and_then(|p| p.theme_colors.clone())
            .or_else(|| self.user_profile.as_ref().and_then(|p| p.theme_colors.clone()))?;
        Some((*c.first()?, *c.get(1).or(c.first())?))
    }

    /// "Game Collection": favourite games first, then current, then played.
    pub fn game_ids(&self) -> Vec<Id> {
        let mut out = Vec::new();
        for kind in ["favorite_games", "current_games", "played_games"] {
            for w in self.widgets.iter().filter(|w| w.data.kind == kind) {
                for g in &w.data.games {
                    if g.game_id.0 != 0 && !out.contains(&g.game_id) {
                        out.push(g.game_id);
                    }
                }
            }
        }
        out
    }

    /// Nitro profile effect (the animated overlay on the card).
    pub fn profile_effect(&self) -> Option<Id> {
        self.guild_member_profile
            .as_ref()
            .and_then(|p| p.profile_effect.as_ref())
            .or_else(|| self.user_profile.as_ref().and_then(|p| p.profile_effect.as_ref()))
            .map(|e| e.sku_id.unwrap_or(e.id))
            .filter(|id| id.0 != 0)
    }

    /// The frame around the profile card (the server's own, or the usual one).
    pub fn profile_frame(&self) -> Option<Id> {
        const FRAME: u32 = 3;
        [&self.guild_member_profile, &self.user_profile]
            .into_iter()
            .find_map(|p| p.as_ref()?.collectibles.as_ref()?.iter().find(|c| c.kind == FRAME))
            .map(|c| c.sku_id)
            .filter(|id| id.0 != 0)
    }
}

impl User {
    /// (tag text, badge image URL) if the user shows a server tag.
    /// The server the user's tag belongs to.
    pub fn server_tag_guild(&self) -> Option<Id> {
        let pg = self.primary_guild.as_ref().or(self.clan.as_ref())?;
        pg.identity_guild_id.filter(|_| pg.identity_enabled != Some(false) && pg.tag.as_deref().is_some_and(|t| !t.is_empty()))
    }

    pub fn server_tag(&self) -> Option<(String, Option<String>)> {
        let pg = self.primary_guild.as_ref().or(self.clan.as_ref())?;
        if pg.identity_enabled == Some(false) {
            return None;
        }
        let tag = pg.tag.clone().filter(|t| !t.is_empty())?;
        let badge = match (pg.identity_guild_id, &pg.badge) {
            (Some(g), Some(b)) => Some(format!("https://cdn.discordapp.com/guild-tag-badges/{g}/{b}.png?size=32")),
            _ => None,
        };
        Some((tag, badge))
    }

    pub fn decoration_url(&self) -> Option<String> {
        self.avatar_decoration_data.as_ref().filter(|d| !d.asset.is_empty()).map(|d| {
            format!("https://cdn.discordapp.com/avatar-decoration-presets/{}.png?size=96&passthrough=false", d.asset)
        })
    }

    /// What they go by: the name you gave them here ([`crate::looks`]), else theirs.
    pub fn display_name(&self) -> &str {
        crate::looks::name(self.id).unwrap_or_else(|| self.real_name())
    }

    /// Their display name on Discord, whatever they are called here.
    pub fn real_name(&self) -> &str {
        self.global_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.username)
    }

    /// Their picture: the one you gave them here ([`crate::looks`]), else theirs.
    pub fn avatar_url(&self, size: u32) -> Option<String> {
        crate::looks::picture(self.id).map(String::from).or_else(|| self.real_avatar_url(size))
    }

    fn real_avatar_url(&self, size: u32) -> Option<String> {
        self.avatar.as_ref().map(|hash| {
            if hash == "clyde" {
                return CLYDE_PICTURE.into();
            }
            format!(
                "https://cdn.discordapp.com/avatars/{}/{}.png?size={}",
                self.id, hash, size
            )
        })
    }

    /// The user's avatar, or Discord's default avatar for them.
    pub fn avatar_or_default(&self, size: u32) -> String {
        crate::looks::picture(self.id).map_or_else(|| self.real_avatar(size), String::from)
    }

    /// [`Self::avatar_or_default`] as Discord has it, whatever picture they have here.
    pub fn real_avatar(&self, size: u32) -> String {
        self.real_avatar_url(size).unwrap_or_else(|| {
            let legacy = self
                .discriminator
                .as_deref()
                .and_then(|d| d.parse::<u64>().ok())
                .filter(|d| *d != 0);
            let index = match legacy {
                Some(d) => d % 5,
                None => (self.id.0 >> 22) % 6,
            };
            format!("https://cdn.discordapp.com/embed/avatars/{index}.png")
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Role {
    pub id: Id,
    pub name: String,
    pub color: u32,
    /// Enhanced Role Styles: a gradient or holographic colour (Discord
    /// sends `color` too, the same as its first colour).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colors: Option<RoleColors>,
    pub position: i32,
    pub permissions: String,
    pub icon: Option<String>,
    pub unicode_emoji: Option<String>,
    /// "Display role members separately": its own group in the member list.
    pub hoist: bool,
    /// Bot / booster roles: Discord assigns these, nobody can by hand.
    pub managed: bool,
    /// Anyone may @mention it (otherwise only with Mention Everyone).
    pub mentionable: bool,
    /// What kind of managed role it is (`tags`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<RoleTags>,
}

/// A role's `colors`: a solid colour (only `primary_color`), a gradient (with
/// `secondary_color`) or Discord's holographic style (with `tertiary_color`
/// as well, always the same three colours).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct RoleColors {
    #[serde(deserialize_with = "null_default")]
    pub primary_color: u32,
    pub secondary_color: Option<u32>,
    pub tertiary_color: Option<u32>,
}

impl RoleColors {
    /// Just one colour (Discord's "Solid").
    pub const fn solid(color: u32) -> Self {
        Self { primary_color: color, secondary_color: None, tertiary_color: None }
    }

    /// A gradient or holographic style: more than one colour.
    pub fn is_gradient(&self) -> bool {
        self.secondary_color.is_some()
    }
}

/// A role's `tags`: only whether it's the server's booster role or a linked
/// role (one people get by connecting an account), which Discord marks with a
/// `premium_subscriber` / `guild_connections` key that is present and null.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoleTags {
    pub premium_subscriber: bool,
    pub guild_connections: bool,
}

impl Serialize for RoleTags {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = serde_json::Map::new();
        for (key, on) in [("premium_subscriber", self.premium_subscriber), ("guild_connections", self.guild_connections)] {
            if on {
                m.insert(key.into(), Value::Null);
            }
        }
        m.serialize(s)
    }
}

impl<'de> Deserialize<'de> for RoleTags {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Ok(RoleTags { premium_subscriber: v.get("premium_subscriber").is_some(), guild_connections: v.get("guild_connections").is_some() })
    }
}

impl Role {
    /// The role Discord gives to people boosting the server.
    pub fn is_booster_role(&self) -> bool {
        self.tags.is_some_and(|t| t.premium_subscriber)
    }

    /// A linked role: people get it by connecting an account, nobody can give
    /// it to them.
    pub fn is_linked(&self) -> bool {
        self.tags.is_some_and(|t| t.guild_connections)
    }

    pub fn permission_bits(&self) -> u64 {
        self.permissions.parse().unwrap_or(0)
    }

    /// The colour its name shows in: `color`, else the first of `colors`
    /// (Discord sends both, the same; a role with only `colors` still counts).
    pub fn shown_color(&self) -> u32 {
        if self.color != 0 {
            self.color
        } else {
            self.colors.map_or(0, |c| c.primary_color)
        }
    }

    /// Its gradient or holographic colours, if it has them (whether names
    /// show them depends on the server: see Enhanced Role Styles).
    pub fn gradient(&self) -> Option<RoleColors> {
        self.colors.filter(RoleColors::is_gradient)
    }

    pub fn icon_url(&self) -> Option<String> {
        self.icon.as_deref().map(|h| role_icon_url(self.id, h))
    }
}

/// CDN URL of role `role`'s icon image `hash`.
pub fn role_icon_url(role: Id, hash: &str) -> String {
    format!("https://cdn.discordapp.com/role-icons/{role}/{hash}.png?size=40")
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GuildEmoji {
    pub id: Option<Id>,
    pub name: Option<String>,
    pub animated: bool,
    pub available: Option<bool>,
    /// Added by an integration (Twitch, YouTube): usable in other servers
    /// without Nitro.
    pub managed: bool,
}

impl GuildEmoji {
    pub fn url(&self) -> Option<String> {
        self.id.map(|id| emoji_url(id, self.animated, 48))
    }
}

/// CDN URL of a custom emoji (`.gif` when animated).
pub fn emoji_url(id: Id, animated: bool, size: u32) -> String {
    format!("https://cdn.discordapp.com/emojis/{id}.{}?size={size}", if animated { "gif" } else { "png" })
}

impl User {
    /// Animated avatar (`a_` hash) as a GIF, else the normal one.
    pub fn avatar_animated(&self, size: u32) -> String {
        crate::looks::picture(self.id).map_or_else(|| self.real_avatar_animated(size), String::from)
    }

    /// [`Self::avatar_animated`] as Discord has it: what a link to it leads to.
    pub fn real_avatar_animated(&self, size: u32) -> String {
        match self.avatar.as_deref() {
            Some(h) if h.starts_with("a_") => format!("https://cdn.discordapp.com/avatars/{}/{h}.gif?size={size}", self.id),
            _ => self.real_avatar(size),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PermissionOverwrite {
    pub id: Id,
    /// 0 / "role" for roles, 1 / "member" for members.
    #[serde(rename = "type")]
    pub kind: Value,
    pub allow: String,
    pub deny: String,
}

impl PermissionOverwrite {
    pub fn is_member(&self) -> bool {
        self.kind.as_u64() == Some(1) || self.kind.as_str() == Some("member")
    }
    pub fn allow_bits(&self) -> u64 {
        self.allow.parse().unwrap_or(0)
    }
    pub fn deny_bits(&self) -> u64 {
        self.deny.parse().unwrap_or(0)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Guild {
    pub id: Id,
    pub name: String,
    pub icon: Option<String>,
    pub owner_id: Option<Id>,
    #[serde(deserialize_with = "list_or_text")]
    pub roles: Vec<Role>,
    #[serde(deserialize_with = "list_or_text")]
    pub emojis: Vec<GuildEmoji>,
    #[serde(deserialize_with = "list_or_text")]
    pub stickers: Vec<Sticker>,
    #[serde(deserialize_with = "list_or_text")]
    pub channels: Vec<Channel>,
    pub unavailable: bool,
    /// Banner hash (shown at the top of the channel list).
    pub banner: Option<String>,
    /// Invite splash hash (behind onboarding and its blocked page).
    pub splash: Option<String>,
    pub preferred_locale: Option<String>,
    /// Boost level 0-3.
    pub premium_tier: Option<u8>,
    pub premium_subscription_count: Option<u32>,
    /// Show the "Boost Goal" bar in the channel list.
    pub premium_progress_bar_enabled: Option<bool>,
    pub features: Option<Vec<String>>,
    /// Features the server bought with Boosts (`premium_features.features`:
    /// GUILD_TAGS, ENHANCED_ROLE_COLORS, …); None when Discord didn't say.
    pub boost_features: Option<Vec<String>>,
    /// The server's tag (`profile` on the guild object): None without one.
    pub profile: Option<GuildTag>,
    /// Everyone in the server (`member_count` on READY and GUILD_CREATE
    /// guilds); None until Discord says.
    pub member_count: Option<u64>,
    /// What members need before they can talk (0 none, 1 a verified email,
    /// 2 also an account over 5 minutes old, 3 also a member for over 10
    /// minutes, 4 a verified phone).
    pub verification_level: u8,
    /// The role members need before they can talk, if the server set one.
    pub verification_role_id: Option<Id>,
    /// Server Guide links to this channel from "Read the rules".
    pub rules_channel_id: Option<Id>,
    /// The voice channel inactive members are moved to.
    pub afk_channel_id: Option<Id>,
    /// Which messages Discord posts about the server (bits of what's off;
    /// 8: "Wave to say hi" under a join message).
    pub system_channel_flags: u64,
}

/// A server's own tag: the letters and the badge image hash.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GuildTag {
    pub tag: Option<String>,
    pub badge: Option<String>,
}

impl Guild {
    /// Take the banner / boost fields from a guild object, READY's
    /// `properties` or GUILD_UPDATE (only the keys that are present).
    pub fn apply_extras(&mut self, v: &Value) {
        if let Some(locale) = v["preferred_locale"].as_str() {
            self.preferred_locale = Some(locale.to_string());
        }
        if v.get("banner").is_some() {
            self.banner = v["banner"].as_str().map(String::from);
        }
        if v.get("splash").is_some() {
            self.splash = v["splash"].as_str().map(String::from);
        }
        if let Some(n) = v["premium_tier"].as_u64() {
            self.premium_tier = Some(n as u8);
        }
        if let Some(n) = v["premium_subscription_count"].as_u64() {
            self.premium_subscription_count = Some(n as u32);
        }
        if let Some(b) = v["premium_progress_bar_enabled"].as_bool() {
            self.premium_progress_bar_enabled = Some(b);
        }
        if let Some(f) = v["features"].as_array() {
            self.features = Some(f.iter().filter_map(|s| s.as_str().map(String::from)).collect());
        }
        if let Some(f) = v["premium_features"]["features"].as_array() {
            self.boost_features = Some(f.iter().filter_map(|s| s.as_str().map(String::from)).collect());
        }
        if v.get("profile").is_some() {
            self.profile = Option::<GuildTag>::deserialize(&v["profile"]).ok().flatten();
        }
        if let Some(n) = v["verification_level"].as_u64() {
            self.verification_level = n.min(4) as u8;
        }
        if let Some(flags) = v["system_channel_flags"].as_u64() {
            self.system_channel_flags = flags;
        }
        if v.get("rules_channel_id").is_some() {
            self.rules_channel_id = Id::from_value(&v["rules_channel_id"]);
        }
        if v.get("afk_channel_id").is_some() {
            self.afk_channel_id = Id::from_value(&v["afk_channel_id"]);
        }
        if v.get("verification_role_id").is_some() {
            self.verification_role_id = Id::from_value(&v["verification_role_id"]);
        }
    }

    /// Whether `features` lists `name` (COMMUNITY, MEMBER_VERIFICATION_GATE_ENABLED…).
    pub fn has_feature(&self, name: &str) -> bool {
        self.features.as_ref().is_some_and(|f| f.iter().any(|f| f == name))
    }

    /// (letters, badge image URL) of the tag members can wear: Discord
    /// offers it only with the GUILD_TAGS feature and letters set.
    pub fn tag(&self) -> Option<(&str, Option<String>)> {
        if !self.features.as_ref().is_some_and(|f| f.iter().any(|f| f == "GUILD_TAGS")) {
            return None;
        }
        let p = self.profile.as_ref()?;
        let tag = p.tag.as_deref().filter(|t| !t.is_empty())?;
        let badge = p.badge.as_ref().map(|b| format!("https://cdn.discordapp.com/guild-tag-badges/{}/{b}.png?size=32", self.id));
        Some((tag, badge))
    }
}

/// A server's sticker (or one from Discord's packs).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Sticker {
    pub id: Id,
    pub name: String,
    pub description: Option<String>,
    pub tags: String,
    /// 1 PNG, 2 APNG, 3 Lottie, 4 GIF.
    pub format_type: u8,
    pub available: Option<bool>,
    pub guild_id: Option<Id>,
}

impl Sticker {
    /// The still picture (Discord web's rules). An APNG's first frame comes
    /// from the media proxy with `passthrough=false`; a GIF's file shows as
    /// its first frame. Lottie stickers have no raster form: None (they are
    /// drawn from [`Sticker::animated_url`]'s JSON).
    pub fn image_url(id: Id, format_type: u8, size: u32) -> Option<String> {
        match format_type {
            1 => Some(format!("https://media.discordapp.net/stickers/{id}.png?size={size}")),
            2 => Some(format!("https://media.discordapp.net/stickers/{id}.png?size={size}&passthrough=false")),
            4 => Some(format!("https://media.discordapp.net/stickers/{id}.gif?size={size}")),
            _ => None,
        }
    }

    /// The file that animates: the APNG itself, the GIF, or the Lottie JSON
    /// (`discord.com/stickers/{id}.json`, which redirects to the CDN: asked
    /// there directly). None for a plain PNG.
    pub fn animated_url(id: Id, format_type: u8, size: u32) -> Option<String> {
        match format_type {
            2 => Some(format!("https://media.discordapp.net/stickers/{id}.png?size={size}")),
            3 => Some(format!("https://cdn.discordapp.com/stickers/{id}.json")),
            4 => Some(format!("https://media.discordapp.net/stickers/{id}.gif?size={size}")),
            _ => None,
        }
    }
}

impl Guild {
    /// The server's still icon, at `size` px.
    pub fn icon_url(&self, size: u32) -> Option<String> {
        self.icon.as_ref().map(|hash| {
            format!(
                "https://cdn.discordapp.com/icons/{}/{}.png?size={}",
                self.id, hash, size
            )
        })
    }

    /// The server's animated icon (`.gif` for an `a_` hash), else its still
    /// icon, at `size` px.
    pub fn icon_animated_url(&self, size: u32) -> Option<String> {
        let hash = self.icon.as_deref()?;
        Some(format!(
            "https://cdn.discordapp.com/icons/{}/{}.{}?size={}",
            self.id,
            hash,
            image_extension(hash),
            size
        ))
    }

    /// The server's banner (`.gif` for an `a_` hash, else `.png`), at `size`
    /// px, when it has one.
    pub fn banner_url(&self, size: u32) -> Option<String> {
        let hash = self.banner.as_deref()?;
        Some(format!(
            "https://cdn.discordapp.com/banners/{}/{}.{}?size={}",
            self.id,
            hash,
            image_extension(hash),
            size
        ))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Channel {
    pub id: Id,
    #[serde(rename = "type")]
    pub kind: u8,
    pub guild_id: Option<Id>,
    pub name: Option<String>,
    pub topic: Option<String>,
    /// Voice channels: the bitrate (bit/s) members' voices are encoded at.
    pub bitrate: Option<u32>,
    /// Voice channels: how many people may be in it at once (0 = no limit).
    #[serde(deserialize_with = "null_default")]
    pub user_limit: u32,
    /// Voice channels: the Region Override (`None`: Discord picks, "Automatic").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtc_region: Option<String>,
    pub position: i32,
    pub parent_id: Option<Id>,
    pub recipients: Vec<User>,
    /// Group DMs: the group's picture (`channel-icons/{id}/{icon}`).
    pub icon: Option<String>,
    pub permission_overwrites: Vec<PermissionOverwrite>,
    pub last_message_id: Option<Id>,
    /// When a message was last pinned here, in ms (0: never).
    #[serde(rename = "last_pin_timestamp", deserialize_with = "moment", skip_serializing)]
    pub last_pin: u64,
    /// Threads: how many messages they hold.
    pub message_count: Option<u32>,
    pub nsfw: bool,
    /// Slowmode, in seconds.
    pub rate_limit_per_user: u32,
    /// DMs from people you share no friendship with, awaiting approval.
    pub is_message_request: bool,
    pub is_message_request_timestamp: Option<String>,
    /// A message request Discord filed as spam.
    pub is_spam: bool,
    /// Channel flags: threads 2 = pinned post; any 131072 = a channel you may
    /// not see, sent with its name blanked.
    #[serde(deserialize_with = "null_default")]
    pub flags: u32,
    /// Threads: who started it. Group DMs: the group's owner.
    pub owner_id: Option<Id>,
    /// Threads: archived / locked.
    pub thread_metadata: Option<ThreadMetadata>,
    /// Forum posts: the tags put on it.
    #[serde(deserialize_with = "null_default")]
    pub applied_tags: Vec<Id>,
    /// Forum channels: the tags posts can carry.
    #[serde(deserialize_with = "null_default")]
    pub available_tags: Vec<ForumTag>,
    /// Forum channels: 0 latest activity, 1 creation date.
    pub default_sort_order: Option<u8>,
    /// Forum channels: the reaction offered on every post.
    pub default_reaction_emoji: Option<DefaultReaction>,
    /// Forum channels: 0 not set, 1 list, 2 gallery.
    pub default_forum_layout: Option<u8>,
    /// Forum channels: how the tag filter matches, "match_some" or "match_all".
    pub default_tag_setting: Option<String>,
    /// Forum channels: slowmode, in seconds, for messages in new posts.
    pub default_thread_rate_limit_per_user: Option<u32>,
    /// Minutes without activity after which new threads and posts leave the
    /// channel list (60, 1440, 4320 or 10080).
    pub default_auto_archive_duration: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct DefaultReaction {
    pub emoji_id: Option<Id>,
    pub emoji_name: Option<String>,
}

impl Channel {
    pub const FLAG_PINNED: u32 = 1 << 1;
    pub const FLAG_REQUIRE_TAG: u32 = 1 << 4;
    /// Media channels: no download button on the media.
    pub const FLAG_HIDE_MEDIA_DOWNLOADS: u32 = 1 << 15;
    pub const FLAG_OBFUSCATED: u32 = 1 << 17;
    /// "Spoiler Channel": its content stays hidden until you choose to view it.
    pub const FLAG_SPOILER: u32 = 1 << 21;

    /// A thread that has been archived (it leaves the channel list).
    pub fn archived(&self) -> bool {
        self.thread_metadata.as_ref().is_some_and(|m| m.archived)
    }
    pub fn locked(&self) -> bool {
        self.thread_metadata.as_ref().is_some_and(|m| m.locked)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ThreadMetadata {
    pub auto_archive_duration: Option<u32>,
    pub archived: bool,
    pub locked: bool,
    pub create_timestamp: Option<String>,
    /// Private threads: whether members who aren't moderators may add people.
    pub invitable: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ForumTag {
    pub id: Id,
    pub name: String,
    /// Only moderators may put it on a post.
    #[serde(deserialize_with = "null_default")]
    pub moderated: bool,
    pub emoji_id: Option<Id>,
    pub emoji_name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PartialMember {
    pub nick: Option<String>,
    pub roles: Vec<Id>,
    pub display_name_styles: Option<DisplayNameStyle>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Attachment {
    pub id: Id,
    pub filename: String,
    pub url: String,
    pub proxy_url: String,
    pub content_type: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub size: u64,
    /// Discord's tiny blurred preview of the picture (a base64 ThumbHash), shown while
    /// the real one loads.
    pub placeholder: Option<String>,
    /// The picture's description (alt text), when its sender wrote one.
    #[serde(default)]
    pub description: Option<String>,
    /// A voice message's length.
    pub duration_secs: Option<f32>,
    /// A voice message's loudness over time: up to 256 bytes, base64.
    pub waveform: Option<String>,
    /// Discord's attachment flags (8 spoiler, 16 explicit, 32 animated, 64 gore…).
    #[serde(deserialize_with = "null_default")]
    pub flags: u64,
    /// The version of Discord's sensitive-media scan that looked at it: none
    /// yet, or -1 once RustCord stopped waiting for one (as Discord web does).
    pub content_scan_version: Option<i64>,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        match &self.content_type {
            Some(ct) => ct.starts_with("image/"),
            None => {
                let f = self.filename.to_ascii_lowercase();
                [".png", ".jpg", ".jpeg", ".gif", ".webp"]
                    .iter()
                    .any(|ext| f.ends_with(ext))
            }
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct EmbedMedia {
    pub url: String,
    pub proxy_url: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Discord's tiny blurred preview (a base64 ThumbHash).
    pub placeholder: Option<String>,
    /// Discord's embed media flags (32: an animated picture).
    #[serde(deserialize_with = "null_default")]
    pub flags: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct EmbedNamed {
    pub name: String,
    pub url: Option<String>,
    pub icon_url: Option<String>,
    pub proxy_icon_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct EmbedFooter {
    pub text: String,
    pub icon_url: Option<String>,
    pub proxy_icon_url: Option<String>,
}

/// Message components: action rows, buttons and selects, plus the
/// "Components V2" layout pieces (containers, sections, text, media…).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Component {
    /// 1 action row, 2 button, 3/5/6/7/8 selects, 9 section, 10 text,
    /// 11 thumbnail, 12 media gallery, 13 file, 14 separator, 17 container.
    #[serde(rename = "type")]
    pub kind: u8,
    pub custom_id: Option<String>,
    /// Buttons: 1 primary, 2 secondary, 3 success, 4 danger, 5 link, 6 premium.
    pub style: Option<u8>,
    pub label: Option<String>,
    pub emoji: Option<ReactionEmoji>,
    pub url: Option<String>,
    pub disabled: bool,
    pub placeholder: Option<String>,
    pub options: Vec<SelectOption>,
    pub components: Vec<Component>,
    /// Text display.
    pub content: Option<String>,
    /// Section's thumbnail or button on the right.
    pub accessory: Option<Box<Component>>,
    /// Thumbnail / file media.
    pub media: Option<UnfurledMedia>,
    pub file: Option<UnfurledMedia>,
    pub items: Vec<MediaItem>,
    pub description: Option<String>,
    /// Separator: draw a line? 1 small / 2 large gap.
    pub divider: Option<bool>,
    pub spacing: Option<u8>,
    /// Container.
    pub accent_color: Option<u32>,
    pub spoiler: bool,
    /// Form (modal) pieces: a text input's (type 4) starting text and
    /// limits, a select's pick limits, and a label's (type 18) one child.
    pub value: Option<String>,
    pub required: Option<bool>,
    pub min_length: Option<u32>,
    pub max_length: Option<u32>,
    pub min_values: Option<u32>,
    pub max_values: Option<u32>,
    pub component: Option<Box<Component>>,
    /// Channel menus: the kinds of channel they offer (empty: any).
    #[serde(deserialize_with = "null_default")]
    pub channel_types: Vec<u8>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SelectOption {
    pub label: String,
    pub value: String,
    pub description: Option<String>,
    pub emoji: Option<ReactionEmoji>,
    pub default: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct UnfurledMedia {
    pub url: String,
    pub proxy_url: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub content_type: Option<String>,
    /// Discord's tiny blurred preview (a base64 ThumbHash).
    pub placeholder: Option<String>,
    /// 1: an animated picture.
    #[serde(deserialize_with = "null_default")]
    pub flags: u64,
    /// What Discord's sensitive-media scan found (flags 1 explicit, 2 gore).
    pub content_scan_metadata: Option<ScanMetadata>,
}

/// A component media item's scan result.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ScanMetadata {
    pub version: i64,
    #[serde(deserialize_with = "null_default")]
    pub flags: u64,
}

impl UnfurledMedia {
    pub fn best_url(&self) -> String {
        self.proxy_url.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| self.url.clone())
    }

    /// Whether this component media is a video (by its `content_type`, or by
    /// file extension when Discord omitted it).
    pub fn is_video(&self) -> bool {
        if let Some(ct) = self.content_type.as_deref() {
            let mime = ct.split(';').next().unwrap_or(ct).trim().to_ascii_lowercase();
            if mime.starts_with("video/") {
                return true;
            }
            if mime.starts_with("image/") {
                return false;
            }
        }
        let has_video_ext = |u: &str| {
            let path = u.split(['?', '#']).next().unwrap_or(u).to_ascii_lowercase();
            [".mp4", ".mov", ".webm", ".m4v"].iter().any(|ext| path.ends_with(ext))
        };
        has_video_ext(&self.url) || self.proxy_url.as_deref().is_some_and(has_video_ext)
    }

    /// The address to play a video component from: Discord's own CDN file for
    /// attachments, otherwise Discord's media proxy (or `url` if unproxied).
    pub fn playback_url(&self) -> String {
        if self.url.starts_with("https://cdn.discordapp.com/") {
            self.url.clone()
        } else {
            self.best_url()
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MediaItem {
    pub media: UnfurledMedia,
    pub description: Option<String>,
    pub spoiler: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct EmbedField {
    pub name: String,
    pub value: String,
    pub inline: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Embed {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub url: Option<String>,
    pub color: Option<u32>,
    pub author: Option<EmbedNamed>,
    pub provider: Option<EmbedNamed>,
    pub image: Option<EmbedMedia>,
    pub thumbnail: Option<EmbedMedia>,
    pub video: Option<EmbedMedia>,
    pub fields: Vec<EmbedField>,
    pub footer: Option<EmbedFooter>,
    /// ISO-8601, shown after the footer text.
    pub timestamp: Option<String>,
    /// Discord's embed flags (16 explicit, 64 gore…) and the scan version
    /// behind them, as on attachments.
    #[serde(deserialize_with = "null_default")]
    pub flags: u64,
    pub content_scan_version: Option<i64>,
    /// A link preview built from Components V2 pieces (type "components"):
    /// these are the whole of it, the fields above are empty.
    #[serde(deserialize_with = "readable_items", skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
}

fn has_extension(url: &str, extension: &str) -> bool {
    url.split(['?', '#']).next().is_some_and(|p| p.to_ascii_lowercase().ends_with(&format!(".{extension}")))
}

/// A GIF file among an embed's media: its proxy copy, else its own link.
fn gif_file(m: &EmbedMedia) -> Option<String> {
    let proxied = m.proxy_url.as_ref().filter(|p| !p.is_empty());
    (has_extension(&m.url, "gif") || proxied.is_some_and(|p| has_extension(p, "gif"))).then(|| proxied.unwrap_or(&m.url).clone())
}

/// Asks Discord's image proxy for all the frames of an animated WebP, once.
fn animated_webp(url: &str) -> String {
    let already = url.split(['?', '#']).nth(1).is_some_and(|q| q.split('&').any(|p| p.eq_ignore_ascii_case("animated=true")));
    if already {
        url.to_string()
    } else {
        format!("{url}{}animated=true", if url.contains('?') { '&' } else { '?' })
    }
}

impl Embed {
    /// A moving picture among the embed's media, if there is one: a GIF file,
    /// or the WebP a GIF from Klipy comes with beside its clip (Discord's
    /// proxy only sends all of its frames when asked to). A GIF file wins
    /// over a WebP poster that may be still (issue #659).
    pub fn gif_url(&self) -> Option<String> {
        let media = [self.image.as_ref(), self.thumbnail.as_ref()];
        if let Some(gif) = media.iter().flatten().find_map(|m| gif_file(m)) {
            return Some(gif);
        }
        if self.kind.as_deref() != Some("gifv") {
            return None;
        }
        media.iter().flatten().find_map(|m| {
            let proxied = m.proxy_url.as_ref().filter(|p| !p.is_empty())?;
            (has_extension(&m.url, "webp") || has_extension(proxied, "webp")).then(|| animated_webp(proxied))
        })
    }

    /// The clip of a GIF embed (`gifv` is an MP4 that Discord loops),
    /// through Discord's media proxy like the official client.
    pub fn video_url(&self) -> Option<String> {
        let v = self.video.as_ref()?;
        Some(v.proxy_url.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| v.url.clone()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ReactionEmoji {
    /// Set for custom emoji.
    pub id: Option<Id>,
    /// The Unicode emoji, or the custom emoji's name.
    pub name: Option<String>,
    pub animated: bool,
}

impl ReactionEmoji {
    pub fn unicode(s: &str) -> Self {
        Self { id: None, name: Some(s.to_string()), animated: false }
    }

    /// Same emoji? Custom emoji compare by id, Unicode ones by name.
    pub fn same(&self, other: &ReactionEmoji) -> bool {
        match (self.id, other.id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.name == other.name,
            _ => false,
        }
    }

    /// Path segment for the reactions endpoint: `name:id` or the
    /// percent-encoded Unicode emoji.
    pub fn api_path(&self) -> String {
        let raw = match self.id {
            Some(id) => format!("{}:{}", self.name.as_deref().unwrap_or("_"), id),
            None => self.name.clone().unwrap_or_default(),
        };
        raw.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Reaction {
    pub count: u32,
    pub count_details: ReactionCounts,
    pub me: bool,
    pub me_burst: bool,
    pub emoji: ReactionEmoji,
    /// A Super Reaction's colours (hex), from the emoji, for its chip.
    pub burst_colors: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ReactionCounts {
    pub normal: u32,
    pub burst: u32,
}

impl Reaction {
    /// Older cached messages have only the combined count.
    pub fn normal_count(&self) -> u32 {
        self.count.saturating_sub(self.count_details.burst)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct StickerItem {
    pub id: Id,
    pub name: String,
    pub format_type: u8,
}

/// How a message deleted while MessageLogger is active should be drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeletedStyle {
    #[default]
    Text,
    Overlay,
}

#[derive(Clone, Debug)]
pub struct PastEdit {
    pub content: String,
    pub timestamp: Option<String>,
}

/// Client-side state attached to a message. Never sent to Discord; Rencord
/// plugins write to it and the UI renders it.
#[derive(Clone, Debug, Default)]
pub struct LocalMeta {
    pub command_failed: bool,
    pub deleted: bool,
    pub deleted_style: DeletedStyle,
    pub edit_history: Vec<PastEdit>,
    pub edits_inline: bool,
    /// Optimistically inserted, waiting for the gateway echo.
    pub pending: bool,
    pub failed: bool,
    /// Only Discord's answer to sending it has told of it, not the gateway
    /// (yet): others may be missing before it.
    pub answered: bool,
    /// Original send, including any uploads, until a gateway echo replaces the row.
    pub outgoing: Option<std::sync::Arc<OutgoingMessage>>,
    /// Number of files being uploaded with this (pending) message.
    pub uploading: usize,
    /// A fake message drawn only on this client (Rencord's FakeMessage).
    pub fake: bool,
    /// What a forward holds, not a message of its own.
    pub snapshot: bool,
}

/// The call a type-3 system message is about.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MessageCall {
    pub participants: Vec<Id>,
    /// `None` while the call is still running.
    pub ended_timestamp: Option<String>,
}

// (`remote`: the derived readers are `Message`'s own, for the two below.)
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, remote = "Self")]
pub struct Message {
    pub id: Id,
    pub channel_id: Id,
    pub guild_id: Option<Id>,
    pub author: User,
    pub member: Option<PartialMember>,
    pub content: String,
    /// Sent with /tts: read aloud to everyone viewing the channel.
    pub tts: bool,
    /// A DM call's system message (type 3): who took part, and when it ended.
    pub call: Option<MessageCall>,
    pub timestamp: String,
    pub edited_timestamp: Option<String>,
    pub attachments: Vec<Attachment>,
    pub embeds: Vec<Embed>,
    pub mentions: Vec<User>,
    pub mention_roles: Vec<Id>,
    pub mention_everyone: bool,
    /// The games its `<@$id>` mentions name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mention_games: Vec<GameMention>,
    pub referenced_message: Option<Box<Message>>,
    #[serde(rename = "type")]
    pub kind: u8,
    pub nonce: Option<Value>,
    pub sticker_items: Vec<StickerItem>,
    pub reactions: Vec<Reaction>,
    pub pinned: bool,
    pub message_reference: Option<IncomingReference>,
    /// Forwarded message contents.
    pub message_snapshots: Vec<MessageSnapshot>,
    /// Buttons, selects and Components V2 layout.
    pub components: Vec<Component>,
    /// The bot that sent it (for button interactions).
    pub application_id: Option<Id>,
    pub webhook_id: Option<Id>,
    pub flags: u64,
    /// "used /command" header on slash-command replies.
    pub interaction_metadata: Option<Box<InteractionMetadata>>,
    pub poll: Option<Box<Poll>>,
    /// An invite to someone's game or Spotify ("Listen Along"). (Boxed, as
    /// most messages have none: a pointer's room in each one.)
    pub activity: Option<Box<MessageActivity>>,
    /// The game such an invite is for.
    pub application: Option<Box<AppInfo>>,
    /// The thread started from this message (flag 32): the store keeps it
    /// with the other channels (same id as the message).
    pub thread: Option<Box<Channel>>,
    /// What a system message is about, for the types whose sentence needs
    /// more than names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_subscription_data: Option<Box<RoleSubscription>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purchase_notification: Option<Box<PurchaseNotification>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guild_space_data: Option<Box<SpaceNews>>,
    #[serde(skip)]
    pub meta: LocalMeta,
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut m = Self::deserialize(deserializer)?;
        // What a forward holds comes without an ID, a channel or an author:
        // it's drawn as part of the message it came in.
        for held in &mut m.message_snapshots {
            let held = &mut *held.message;
            (held.id, held.channel_id, held.guild_id) = (m.id, m.channel_id, m.guild_id);
            held.author = m.author.clone();
            held.meta.snapshot = true;
        }
        Ok(m)
    }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

impl Message {
    /// A thread's first message is an empty one that points at the message
    /// the thread was started from.
    pub const THREAD_STARTER: u8 = 21;

    /// Put the message a thread was started from in the place of the empty
    /// one that points at it: Discord shows its author, time and contents.
    pub fn show_thread_starter(&mut self) {
        if self.kind != Self::THREAD_STARTER {
            return;
        }
        let Some(original) = self.referenced_message.take() else { return };
        self.author = original.author;
        self.member = original.member;
        self.timestamp = original.timestamp;
        self.edited_timestamp = original.edited_timestamp;
        self.content = original.content;
        self.attachments = original.attachments;
        self.embeds = original.embeds;
        self.mentions = original.mentions;
        self.mention_roles = original.mention_roles;
        self.sticker_items = original.sticker_items;
        self.components = original.components;
        self.message_snapshots = original.message_snapshots;
        self.poll = original.poll;
    }
}

/// A server subscription taken or renewed (message type 25).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RoleSubscription {
    pub tier_name: String,
    pub total_months_subscribed: u32,
    pub is_renewal: bool,
}

/// Something bought in a server's shop (message type 44).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PurchaseNotification {
    pub guild_product_purchase: Option<ProductPurchase>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProductPurchase {
    pub product_name: String,
}

/// News from a server's hub (message type 69): its game leaderboard, or the
/// music its members play most.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SpaceNews {
    pub leaderboard: Option<LeaderboardNews>,
    pub music: Option<MusicNews>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct LeaderboardNews {
    /// 1 the week was won, 2 a new week began, 3 someone took the lead.
    pub event: u8,
    /// What it counts: 1 time played (ms), 2 days, 3 different games.
    pub stat: u8,
    pub user_id: Option<Id>,
    /// Whoever led before.
    pub secondary_user_id: Option<Id>,
    pub value: f64,
    /// The time played (ms), when `value` counts something else.
    pub secondary_value: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MusicNews {
    /// 1 a new top song, 2 a new top artist, 3 a new top listener.
    pub event: u8,
    pub track_title: Option<String>,
    pub artist_name: Option<String>,
    pub user_id: Option<Id>,
}

/// A game a message mentions (`<@$id>`): its name and icon.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GameMention {
    pub id: Id,
    pub name: String,
    pub icon: Option<String>,
}

impl GameMention {
    /// Discord's game icon, at `size` px.
    pub fn icon_url(&self, size: u32) -> Option<String> {
        self.icon.as_ref().map(|h| format!("https://cdn.discordapp.com/app-icons/{}/{h}.png?size={size}&keep_aspect_ratio=false", self.id))
    }
}

/// What a message invites to: 1 join a game, 3 listen along on Spotify,
/// 5 ask to join a game (and the party it's for: `spotify:<user id>` for
/// Spotify).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MessageActivity {
    #[serde(rename = "type")]
    pub kind: u8,
    pub party_id: Option<String>,
    /// The game's name and icon (an app asset) for this invite only.
    pub name_override: Option<String>,
    pub icon_override: Option<String>,
}

pub mod message_activity {
    pub const JOIN: u8 = 1;
    pub const LISTEN: u8 = 3;
    pub const WATCH: u8 = 4;
    pub const JOIN_REQUEST: u8 = 5;
}

/// A poll on a message: question, answers, and the vote counts so far.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Poll {
    pub question: PollMedia,
    pub answers: Vec<PollAnswer>,
    /// When voting closes (ISO 8601).
    pub expiry: Option<String>,
    pub allow_multiselect: bool,
    pub layout_type: u8,
    pub results: Option<PollResults>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PollMedia {
    pub text: Option<String>,
    pub emoji: Option<ReactionEmoji>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PollAnswer {
    pub answer_id: u32,
    pub poll_media: PollMedia,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PollResults {
    pub is_finalized: bool,
    pub answer_counts: Vec<PollAnswerCount>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PollAnswerCount {
    pub id: u32,
    pub count: u32,
    pub me_voted: bool,
}

impl Poll {
    /// (votes, whether you voted) for one answer.
    pub fn votes(&self, answer: u32) -> (u32, bool) {
        self.results
            .as_ref()
            .and_then(|r| r.answer_counts.iter().find(|c| c.id == answer))
            .map_or((0, false), |c| (c.count, c.me_voted))
    }

    pub fn total_votes(&self) -> u32 {
        self.results.as_ref().map_or(0, |r| r.answer_counts.iter().map(|c| c.count).sum())
    }

    pub fn voted(&self) -> bool {
        self.results.as_ref().is_some_and(|r| r.answer_counts.iter().any(|c| c.me_voted))
    }

    pub fn finalized(&self) -> bool {
        self.results.as_ref().is_some_and(|r| r.is_finalized)
    }

    /// A vote came in (or was taken back) over the gateway.
    pub fn apply_vote(&mut self, answer: u32, add: bool, mine: bool) {
        let results = self.results.get_or_insert_with(Default::default);
        let i = match results.answer_counts.iter().position(|c| c.id == answer) {
            Some(i) => i,
            None => {
                results.answer_counts.push(PollAnswerCount { id: answer, count: 0, me_voted: false });
                results.answer_counts.len() - 1
            }
        };
        let c = &mut results.answer_counts[i];
        // Your own vote is applied optimistically; the echo mustn't count twice.
        if mine && c.me_voted == add {
            return;
        }
        c.count = if add { c.count + 1 } else { c.count.saturating_sub(1) };
        if mine {
            c.me_voted = add;
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct InteractionMetadata {
    pub id: Option<Id>,
    /// 2 = slash command, 3 = component.
    #[serde(rename = "type")]
    pub kind: u8,
    pub name: Option<String>,
    pub user: Option<User>,
}

impl Message {
    /// Components V2 messages (flag 1 << 15) are laid out entirely by
    /// their components (no content / embeds).
    pub fn is_components_v2(&self) -> bool {
        self.flags & (1 << 15) != 0
    }

    /// What "Copy Text" copies, as on Discord: the text, for a forward that
    /// of the message it holds, and for one laid out by its components that
    /// of their text pieces. None without any, such as for a bot's embed.
    pub fn text_to_copy(&self) -> Option<String> {
        fn pieces<'a>(of: &'a [Component], out: &mut Vec<&'a str>) {
            for piece in of {
                out.extend(piece.content.as_deref().filter(|_| piece.kind == 10));
                pieces(&piece.components, out);
                pieces(piece.accessory.as_deref().map(std::slice::from_ref).unwrap_or_default(), out);
            }
        }
        let held = self.message_snapshots.first().filter(|_| self.is_forward()).map_or(self, |held| &held.message);
        let text = if held.is_components_v2() {
            let mut all = Vec::new();
            pieces(&held.components, &mut all);
            all.join("\n")
        } else {
            held.content.clone()
        };
        (!text.is_empty()).then_some(text)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct IncomingReference {
    /// 0 = reply, 1 = forward.
    #[serde(rename = "type")]
    pub kind: u8,
    pub message_id: Option<Id>,
    pub channel_id: Option<Id>,
    pub guild_id: Option<Id>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MessageSnapshot {
    pub message: Box<Message>,
}

impl Message {
    pub fn is_forward(&self) -> bool {
        self.message_reference.as_ref().is_some_and(|r| r.kind == 1) && !self.message_snapshots.is_empty()
    }

    pub fn link(&self) -> String {
        let guild = self.guild_id.map(|g| g.to_string()).unwrap_or_else(|| "@me".into());
        format!("https://discord.com/channels/{guild}/{}/{}", self.channel_id, self.id)
    }
}

impl Message {
    pub fn display_name(&self) -> &str {
        self.member
            .as_ref()
            .and_then(|m| m.nick.as_deref())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.author.display_name())
    }

    /// Discord's IS_VOICE_MESSAGE flag: one audio attachment with a waveform, and no text.
    pub fn is_voice_message(&self) -> bool {
        self.flags & (1 << 13) != 0
    }

    /// Discord's EPHEMERAL flag: a reply only the person who asked can see.
    pub fn is_ephemeral(&self) -> bool {
        self.flags & (1 << 6) != 0
    }

    /// Whether it can be answered, reacted to, edited, forwarded or pinned:
    /// not while it's on its way, once it failed or was deleted, nor when
    /// only you can see it (Discord doesn't know those).
    pub fn is_live(&self) -> bool {
        self.in_history() && !self.meta.deleted
    }

    /// Whether it is, or before it was deleted was, part of the channel's
    /// history on Discord, so its id marks a place there.
    pub fn in_history(&self) -> bool {
        !self.meta.pending && !self.meta.failed && !self.meta.fake && !self.is_ephemeral()
    }

    /// An answer an app has announced and still works on ("… is thinking").
    pub fn loading(&self) -> bool {
        self.flags & (1 << 7) != 0
    }

    pub fn nonce_string(&self) -> Option<String> {
        match self.nonce.as_ref()? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    /// Apply a (possibly partial) MESSAGE_UPDATE payload.
    pub fn apply_partial(&mut self, v: &Value) {
        if let Some(poll) = v.get("poll") {
            if let Ok(poll) = Option::<Box<Poll>>::deserialize(poll) {
                self.poll = poll;
            }
        }
        if let Some(c) = v.get("content").and_then(Value::as_str) {
            self.content = c.to_string();
        }
        if let Some(t) = v.get("edited_timestamp") {
            self.edited_timestamp = t.as_str().map(String::from);
        }
        if let Some(a) = v.get("attachments") {
            if let Ok(x) = Vec::<Attachment>::deserialize(a) {
                self.attachments = x;
            }
        }
        if let Some(e) = v.get("embeds") {
            if let Ok(x) = Vec::<Embed>::deserialize(e) {
                self.embeds = x;
            }
        }
        if let Some(p) = v.get("pinned").and_then(Value::as_bool) {
            self.pinned = p;
        }
        if let Some(c) = v.get("components") {
            if let Ok(x) = Vec::<Component>::deserialize(c) {
                self.components = x;
            }
        }
        if let Some(f) = v.get("flags").and_then(Value::as_u64) {
            self.flags = f;
        }
        if let Some(m) = v.get("mentions") {
            if let Ok(x) = Vec::<User>::deserialize(m) {
                self.mentions = x;
            }
        }
    }
}

/// In Discord web's key order: a reply's `{guild_id, channel_id,
/// message_id}`, a forward's with `type` and `forward_only` after them.
#[derive(Clone, Debug, Default, Serialize)]
pub struct MessageReference {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guild_id: Option<Id>,
    pub channel_id: Id,
    pub message_id: Id,
    /// 0 = reply, 1 = forward.
    #[serde(rename = "type", skip_serializing_if = "is_zero_u8")]
    pub kind: u8,
    /// A forward of only some of the message (the media viewer's Forward:
    /// one picture).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forward_only: Option<ForwardOnly>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ForwardOnly {
    pub attachment_ids: Vec<Id>,
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

/// A local file to upload with a message.
#[derive(Clone, Debug)]
pub struct Upload {
    pub filename: String,
    pub description: Option<String>,
    pub data: UploadData,
    /// The attachment's own AnonymiseFileNames choice (rename it or keep its
    /// name); None: the plugin's default.
    pub anonymise: Option<bool>,
}

/// Where an upload's bytes are: in memory (a pasted picture, a preview
/// already loaded) or still on disk (read while it is sent).
#[derive(Clone, Debug)]
pub enum UploadData {
    Memory(std::sync::Arc<[u8]>),
    Disk(std::path::PathBuf),
    /// A file RustCord made for the upload (a compressed copy), deleted once
    /// the message box and any retry of the message let go of it.
    Temporary(std::sync::Arc<TempFile>),
}

/// A file that is deleted when this is dropped.
#[derive(Debug)]
pub struct TempFile(std::path::PathBuf);

impl TempFile {
    /// Takes charge of the file at `path`: it goes when this does.
    pub fn new(path: std::path::PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Upload {
    /// The whole file, read now (the demo serves uploads back from memory).
    pub fn read_all(&self) -> std::io::Result<std::sync::Arc<[u8]>> {
        match &self.data {
            UploadData::Memory(b) => Ok(b.clone()),
            UploadData::Disk(p) => std::fs::read(p).map(Into::into),
            UploadData::Temporary(f) => std::fs::read(f.path()).map(Into::into),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AllowedMentions {
    pub parse: Vec<String>,
    pub replied_user: bool,
}

impl AllowedMentions {
    /// A reply that doesn't ping its author (whoever its text names is still pinged).
    pub fn all_but_reply() -> Self {
        Self { parse: vec!["users".into(), "roles".into(), "everyone".into()], replied_user: false }
    }
}

/// A message about to be sent. Rencord `before_send` hooks may rewrite it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct OutgoingMessage {
    #[serde(skip)]
    pub channel_id: Id,
    pub content: String,
    pub nonce: String,
    pub tts: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub flags: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_reference: Option<MessageReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_mentions: Option<AllowedMentions>,
    #[serde(skip)]
    pub uploads: Vec<Upload>,
    /// The stickers of a message for Discord's scheduler (one sent now has a request of its
    /// own).
    #[serde(skip)]
    pub stickers: Vec<Id>,
    /// An invite to your game or Spotify: `{type, session_id, party_id}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_id: Option<Id>,
    /// Set on a voice message: the length and waveform Discord shows for its one audio
    /// file, sent with that file's `attachments` entry.
    #[serde(skip)]
    pub voice: Option<VoiceMessageMeta>,
    /// Where it was written, as web's client names it ("explicit_retry", "user_profile"),
    /// when that can't be told from the message itself (see `http::message_location`).
    #[serde(skip)]
    pub location: Option<&'static str>,
}

/// Discord's SUPPRESS_NOTIFICATIONS message flag: no sound and no push for it.
pub const SILENT_MESSAGE: u64 = 1 << 12;

/// "@silent see you there": a message to send without a notification, as
/// Discord's own clients read it. What it says after that.
pub fn silent_text(text: &str) -> Option<&str> {
    let said = text.strip_prefix("@silent")?;
    (said.is_empty() || said.starts_with(char::is_whitespace)).then(|| said.trim())
}

/// `text` as it goes out, and the flags it goes with (see [`silent_text`]).
pub fn message_text(text: &str) -> (&str, u64) {
    silent_text(text).map_or((text, 0), |said| (said, SILENT_MESSAGE))
}

/// What a voice message says about its recording, besides the file itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VoiceMessageMeta {
    pub duration_secs: f64,
    /// Base64 of up to 256 loudness bytes, 0 (silent) to 255.
    pub waveform: String,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[cfg(test)]
mod read_tests {
    use super::*;

    /// Null, text and numbers where RustCord expects something else, in the
    /// server itself, in each of its lists and inside one of their items.
    fn odd_server() -> Value {
        json!({
            "id": "1", "name": "g", "premium_tier": "three", "member_count": 12,
            "channels": [
                { "id": "2", "name": "general", "type": 0, "nsfw": null, "rate_limit_per_user": null, "position": 4 },
                { "id": "3", "name": "rules", "type": 0, "permission_overwrites": [
                    { "id": "8", "type": 0, "allow": "1024", "deny": "0" },
                    { "id": "9", "type": 1, "allow": "0", "deny": null },
                    "neither a role nor a person",
                ] },
                { "id": {}, "name": "nobody can open this one" },
                7,
            ],
            "roles": [
                { "id": "1", "name": "@everyone", "permissions": "1024" },
                { "id": "5", "name": "Admin", "color": null, "permissions": "8", "hoist": true },
            ],
            "emojis": [{ "id": "6", "name": "wave", "animated": true, "managed": null }],
            "stickers": [{ "id": "7", "name": "hi", "tags": null, "format_type": 1 }],
        })
    }

    #[test]
    fn an_odd_field_costs_only_itself() {
        let lists = odd_server();
        let mut texts = lists.clone();
        for key in ["channels", "roles", "emojis", "stickers"] {
            texts[key] = Value::String(lists[key].to_string());
        }
        for server in [lists, texts] {
            assert!(Guild::deserialize(&server).is_err(), "the server's own odd field");
            let g = read::<Guild>(&server).unwrap();
            assert_eq!((g.id, g.name.as_str(), g.premium_tier, g.member_count), (Id(1), "g", None, Some(12)));
            let channels: Vec<_> = g.channels.iter().map(|c| (c.id.0, c.name.as_deref().unwrap_or(""), c.position)).collect();
            assert_eq!(channels, [(2, "general", 4), (3, "rules", 0)]);
            let overwrites: Vec<_> = g.channels[1].permission_overwrites.iter().map(|o| (o.id.0, o.allow.as_str())).collect();
            assert_eq!(overwrites, [(8, "1024"), (9, "0")]);
            let roles: Vec<_> = g.roles.iter().map(|r| (r.id.0, r.permissions.as_str(), r.hoist)).collect();
            assert_eq!(roles, [(1, "1024", false), (5, "8", true)]);
            assert_eq!((g.emojis[0].name.as_deref(), g.emojis[0].animated), (Some("wave"), true));
            assert_eq!(g.stickers[0].name, "hi");
        }
    }

    #[test]
    fn an_odd_message_keeps_its_words_and_writer() {
        let m = json!({
            "id": "1", "channel_id": "2", "content": "hello",
            "author": { "id": "3", "username": "ferris", "bot": "no" },
            "mentions": [{ "id": "4", "username": "corro" }, 5],
        });
        let page = read_list::<Message>(&json!([m, null])).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!((page[0].content.as_str(), page[0].author.username.as_str(), page[0].mentions.len()), ("hello", "ferris", 1));
        assert!(read_list::<Message>(&json!({ "message": "Missing Access" })).is_none());
    }

    #[test]
    fn what_is_left_out_is_named_without_its_contents() {
        let mut gone = Vec::new();
        let v = json!({ "id": "3", "username": 5, "avatar": "kept", "bot": "a secret" });
        let kept = readable(&v, "User", &mut gone, &|v| User::deserialize(v).is_ok()).unwrap();
        assert_eq!(kept, json!({ "id": "3", "avatar": "kept" }));
        assert_eq!(gone, ["username (a number)", "bot (text)"]);
    }
}

#[cfg(test)]
mod member_tests {
    use super::*;

    #[test]
    fn a_member_update_keeps_what_it_leaves_out() {
        let m = ProfileMember { nick: Some("Nick".into()), roles: vec![Id(1)], joined_at: Some("2020".into()), avatar: Some("abc".into()), ..Default::default() };
        let u = m.updated(&serde_json::json!({ "guild_id": "9", "user": { "id": "5" }, "roles": ["2", "3"], "nick": null }));
        assert_eq!(u.roles, vec![Id(2), Id(3)]);
        assert_eq!(u.nick, None, "an explicit null clears");
        assert_eq!((u.joined_at.as_deref(), u.avatar.as_deref()), (Some("2020"), Some("abc")), "left out: kept");
        assert!(m.updated(&serde_json::json!({ "roles": [] })).roles.is_empty());
    }
}

#[cfg(test)]
mod poll_tests {
    use super::*;

    #[test]
    fn a_nameplate_has_a_still_and_a_moving_picture() {
        let mut user: User = serde_json::from_value(serde_json::json!({
            "id": "1", "username": "ferris",
            "collectibles": { "nameplate": { "asset": "nameplates/nameplates/cityscape/", "palette": "violet" } }
        }))
        .unwrap();
        let file = |name: &str| Some(format!("https://cdn.discordapp.com/assets/collectibles/nameplates/nameplates/cityscape/{name}"));
        assert_eq!(user.nameplate_url(), file("static.png"));
        assert_eq!(user.nameplate_animated_url(), file("img.png"));
        user.collectibles = None;
        assert_eq!(user.nameplate_animated_url(), None);
    }

    #[test]
    fn own_vote_echo_counts_once() {
        let mut p = Poll::default();
        p.apply_vote(1, true, true); // optimistic
        p.apply_vote(1, true, true); // gateway echo
        p.apply_vote(1, true, false); // someone else
        assert_eq!(p.votes(1), (2, true));
        p.apply_vote(1, false, true);
        p.apply_vote(1, false, true);
        assert_eq!(p.votes(1), (1, false));
        assert_eq!(p.total_votes(), 1);
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;

    #[test]
    fn a_role_says_where_it_comes_from() {
        // Discord marks them with a key that is present and null.
        let role = |tags: Value| -> Role { serde_json::from_value(serde_json::json!({ "id": "1", "name": "r", "tags": tags })).unwrap() };
        let linked = role(serde_json::json!({ "guild_connections": null }));
        assert!(linked.is_linked() && !linked.is_booster_role());
        let booster = role(serde_json::json!({ "premium_subscriber": null }));
        assert!(booster.is_booster_role() && !booster.is_linked());
        for plain in [serde_json::json!({}), Value::Null, serde_json::json!({ "bot_id": "9" })] {
            let r = role(plain);
            assert!(!r.is_linked() && !r.is_booster_role());
        }
        // And it's the same after RustCord has saved and read it again.
        let again: Role = serde_json::from_value(serde_json::to_value(&linked).unwrap()).unwrap();
        assert!(again.is_linked());
    }

    #[test]
    fn role_styles_come_with_their_colours() {
        let gradient: Role = serde_json::from_value(serde_json::json!({
            "id": "1", "color": 10382335,
            "colors": { "primary_color": 10382335, "secondary_color": 10469887, "tertiary_color": null }
        }))
        .unwrap();
        assert_eq!(gradient.color, 0x9e6bff);
        assert_eq!(gradient.gradient(), Some(RoleColors { primary_color: 0x9e6bff, secondary_color: Some(0x9fc1ff), tertiary_color: None }));
        let holographic: Role = serde_json::from_value(serde_json::json!({
            "id": "2", "color": 11127295,
            "colors": { "primary_color": 11127295, "secondary_color": 16759788, "tertiary_color": 16761760 }
        }))
        .unwrap();
        assert_eq!(holographic.gradient().and_then(|c| c.tertiary_color), Some(0xffc3a0));
        // A solid colour in `colors` is no gradient.
        let solid: Role = serde_json::from_value(serde_json::json!({
            "id": "3", "color": 3447003, "colors": { "primary_color": 3447003, "secondary_color": null, "tertiary_color": null }
        }))
        .unwrap();
        assert_eq!(solid.colors, Some(RoleColors::solid(0x3498db)));
        assert_eq!(solid.gradient(), None);
    }

    #[test]
    fn roles_without_colors_still_load() {
        // Older caches and fixtures have only `color`; a null primary reads as 0.
        let old: Role = serde_json::from_value(serde_json::json!({ "id": "4", "color": 5, "colors": null })).unwrap();
        assert_eq!((old.color, old.colors), (5, None));
        let odd: Role = serde_json::from_value(serde_json::json!({ "id": "5", "colors": { "primary_color": null } })).unwrap();
        assert_eq!(odd.colors, Some(RoleColors::solid(0)));
        // Saved without `colors` when it has none, and read back the same.
        let saved = serde_json::to_value(&old).unwrap();
        assert!(saved.get("colors").is_none());
        let g = serde_json::json!({ "id": "6", "colors": { "primary_color": 1, "secondary_color": 2 } });
        let back: Role = serde_json::from_value(serde_json::to_value(serde_json::from_value::<Role>(g).unwrap()).unwrap()).unwrap();
        assert_eq!(back.gradient(), Some(RoleColors { primary_color: 1, secondary_color: Some(2), tertiary_color: None }));
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;

    #[test]
    fn what_a_forward_holds_belongs_to_its_message() {
        let m: Message = serde_json::from_value(serde_json::json!({
            "id": "7", "channel_id": "8", "guild_id": "9", "author": { "id": "5", "username": "ferris" },
            "message_reference": { "type": 1, "channel_id": "3", "message_id": "4" },
            "message_snapshots": [{ "message": { "content": "hi", "embeds": [{ "type": "rich", "title": "News" }] } }]
        }))
        .unwrap();
        let held = &m.message_snapshots[0].message;
        assert_eq!((held.id, held.channel_id, held.guild_id, held.author.id), (Id(7), Id(8), Some(Id(9)), Id(5)));
        assert!(m.is_forward() && held.meta.snapshot && !m.meta.snapshot && held.embeds.len() == 1);
        // Written and read again, it is the same.
        let again: Message = serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
        assert_eq!((again.id, again.message_snapshots[0].message.content.as_str()), (Id(7), "hi"));
        assert_eq!(m.text_to_copy().as_deref(), Some("hi"));
    }

    #[test]
    fn only_a_message_with_text_has_text_to_copy() {
        let copied = |m: serde_json::Value| serde_json::from_value::<Message>(m).unwrap().text_to_copy();
        assert_eq!(copied(serde_json::json!({ "content": "**hi**" })).as_deref(), Some("**hi**"));
        assert_eq!(copied(serde_json::json!({ "embeds": [{ "type": "rich", "description": "a card" }] })), None);
        let laid_out = serde_json::json!({ "flags": 1 << 15, "components": [
            { "type": 10, "content": "# News" },
            { "type": 17, "components": [{ "type": 9, "components": [{ "type": 10, "content": "one" }], "accessory": { "type": 2, "label": "Open" } }, { "type": 14 }] },
        ] });
        assert_eq!(copied(laid_out).as_deref(), Some("# News\none"));
        assert_eq!(copied(serde_json::json!({ "flags": 1 << 15, "components": [{ "type": 14 }] })), None);
    }

    #[test]
    fn a_voice_message_carries_its_length_and_waveform() {
        let m: Message = serde_json::from_value(serde_json::json!({
            "flags": 8192,
            "attachments": [{ "id": "1", "filename": "voice-message.ogg", "content_type": "audio/ogg", "duration_secs": 4.5, "waveform": "AP8=" }]
        }))
        .unwrap();
        assert!(m.is_voice_message());
        assert_eq!(m.attachments[0].duration_secs, Some(4.5));
        assert_eq!(m.attachments[0].waveform.as_deref(), Some("AP8="));
        assert!(!Message::default().is_voice_message());
    }

    #[test]
    fn the_ephemeral_flag_marks_ephemeral_messages_only() {
        let ephemeral: Message = serde_json::from_value(serde_json::json!({ "flags": 64 })).unwrap();
        assert!(ephemeral.is_ephemeral());
        // Clyde, whose notes are like that: an app with the tick, and a picture
        // that isn't one of the CDN's.
        assert!(User::clyde().verified_bot());
        assert_eq!(User::clyde().avatar_or_default(80), CLYDE_PICTURE);
        let other: Message = serde_json::from_value(serde_json::json!({ "flags": 8192 })).unwrap();
        assert!(!other.is_ephemeral());
        assert!(!Message::default().is_ephemeral());
        // Only what Discord knows can be answered, reacted to or edited.
        assert!(other.is_live() && !ephemeral.is_live());
        let local = |change: fn(&mut LocalMeta)| {
            let mut m = Message::default();
            change(&mut m.meta);
            m
        };
        for m in [local(|l| l.pending = true), local(|l| l.failed = true), local(|l| l.deleted = true), local(|l| l.fake = true)] {
            assert!(!m.is_live());
        }
    }

    #[test]
    fn activity_pictures_only_come_through_known_places() {
        let a = Activity { application_id: Some(Id(7)), ..Default::default() };
        assert_eq!(a.asset_url("mp:external/abc/x.png").as_deref(), Some("https://media.discordapp.net/external/abc/x.png"));
        assert_eq!(a.asset_url("123").as_deref(), Some("https://cdn.discordapp.com/app-assets/7/123.png?size=160"));
        assert_eq!(a.asset_url("https://ip-logger.example/pixel.png"), None);
        assert_eq!(a.asset_url("http://ip-logger.example/pixel.png"), None);
    }
}

#[cfg(test)]
mod guild_image_tests {
    use super::*;

    #[test]
    fn guild_icons_and_banners_pick_gif_for_animated_hashes() {
        let mut guild = Guild {
            id: Id(42),
            ..Default::default()
        };
        assert_eq!(guild.icon_url(128), None);
        assert_eq!(guild.icon_animated_url(128), None);
        assert_eq!(guild.banner_url(480), None);
        guild.icon = Some("abc".into());
        guild.banner = Some("def".into());
        assert_eq!(
            guild.icon_url(128).as_deref(),
            Some("https://cdn.discordapp.com/icons/42/abc.png?size=128")
        );
        assert_eq!(
            guild.icon_animated_url(128).as_deref(),
            Some("https://cdn.discordapp.com/icons/42/abc.png?size=128")
        );
        assert_eq!(
            guild.banner_url(480).as_deref(),
            Some("https://cdn.discordapp.com/banners/42/def.png?size=480")
        );
        guild.icon = Some("a_abc".into());
        guild.banner = Some("a_def".into());
        assert_eq!(
            guild.icon_url(128).as_deref(),
            Some("https://cdn.discordapp.com/icons/42/a_abc.png?size=128"),
            "the still URL stays PNG for contexts that do not animate"
        );
        assert_eq!(
            guild.icon_animated_url(128).as_deref(),
            Some("https://cdn.discordapp.com/icons/42/a_abc.gif?size=128")
        );
        assert_eq!(
            guild.banner_url(480).as_deref(),
            Some("https://cdn.discordapp.com/banners/42/a_def.gif?size=480")
        );
    }

    #[test]
    fn guild_profile_images_match_animated_hashes() {
        let mut profile = GuildProfile {
            id: Id(7),
            ..Default::default()
        };
        assert_eq!(profile.icon_url(), None);
        assert_eq!(profile.banner_url(), None);
        profile.icon_hash = Some("a_icon".into());
        profile.custom_banner_hash = Some("a_banner".into());
        assert_eq!(
            profile.icon_url().as_deref(),
            Some("https://cdn.discordapp.com/icons/7/a_icon.gif?size=128")
        );
        assert_eq!(
            profile.banner_url().as_deref(),
            Some("https://cdn.discordapp.com/discovery-splashes/7/a_banner.gif?size=600")
        );
    }

    #[test]
    fn image_extension_follows_the_animated_prefix() {
        assert_eq!(image_extension("a_123"), "gif");
        assert_eq!(image_extension("123"), "png");
    }
}

#[cfg(test)]
mod unfurled_media_tests {
    use super::*;

    #[test]
    fn unfurled_media_distinguishes_videos_from_images() {
        // Explicit video MIME type, even with an extensionless proxy URL (e.g. Instagram Reels).
        let reel: UnfurledMedia = serde_json::from_value(serde_json::json!({
            "url": "https://scontent.cdninstagram.com/o1/v/t16/f2/m86/reel",
            "proxy_url": "https://images-ext-1.discordapp.net/external/abc/https/scontent.cdninstagram.com/o1/v/t16/f2/m86/reel",
            "content_type": "video/mp4",
            "width": 720,
            "height": 1280
        }))
        .unwrap();
        assert!(reel.is_video());

        // MIME type with parameters and uppercase.
        let webm = UnfurledMedia { content_type: Some("VIDEO/WEBM; codecs=vp9".into()), ..Default::default() };
        assert!(webm.is_video());

        // Missing content_type falls back to URL path extension (ignoring query/fragment).
        let signed_mp4 = UnfurledMedia {
            url: "https://cdn.discordapp.com/attachments/1/2/clip.mp4?ex=1&is=2&hm=3".into(),
            ..Default::default()
        };
        assert!(signed_mp4.is_video());

        let mov_frag = UnfurledMedia {
            proxy_url: Some("https://media.discordapp.net/attachments/1/2/clip.MOV#t=1".into()),
            ..Default::default()
        };
        assert!(mov_frag.is_video());

        // Explicit image MIME type is never treated as a video, even with .mp4 in the URL.
        let poster = UnfurledMedia {
            url: "https://media.discordapp.net/attachments/1/2/clip.mp4?format=webp".into(),
            content_type: Some("image/webp".into()),
            ..Default::default()
        };
        assert!(!poster.is_video());

        let photo = UnfurledMedia {
            url: "https://cdn.discordapp.com/attachments/1/2/photo.jpg?ex=1".into(),
            ..Default::default()
        };
        assert!(!photo.is_video());
    }

    #[test]
    fn unfurled_media_playback_url_uses_cdn_for_attachments_and_proxy_for_external() {
        let attachment = UnfurledMedia {
            url: "https://cdn.discordapp.com/attachments/1/2/reel.mp4?ex=1".into(),
            proxy_url: Some("https://media.discordapp.net/attachments/1/2/reel.mp4?ex=1".into()),
            ..Default::default()
        };
        assert_eq!(attachment.playback_url(), "https://cdn.discordapp.com/attachments/1/2/reel.mp4?ex=1");

        let external = UnfurledMedia {
            url: "https://scontent.cdninstagram.com/reel.mp4".into(),
            proxy_url: Some("https://images-ext-1.discordapp.net/external/h/https/scontent.cdninstagram.com/reel.mp4".into()),
            ..Default::default()
        };
        assert_eq!(external.playback_url(), "https://images-ext-1.discordapp.net/external/h/https/scontent.cdninstagram.com/reel.mp4");

        let unproxied = UnfurledMedia {
            url: "https://cdn.example.com/reel.mp4".into(),
            proxy_url: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(unproxied.playback_url(), "https://cdn.example.com/reel.mp4");
    }

    #[test]
    fn unfurled_media_deserializes_placeholder_and_flags() {
        let m: UnfurledMedia = serde_json::from_value(serde_json::json!({
            "url": "https://cdn.discordapp.com/attachments/1/2/anim.webp",
            "placeholder": "dGVzdA==",
            "flags": 32
        }))
        .unwrap();
        assert_eq!(m.placeholder.as_deref(), Some("dGVzdA=="));
        assert_eq!(m.flags, 32);

        let null_flags: UnfurledMedia = serde_json::from_value(serde_json::json!({
            "url": "https://example.com/a.png",
            "flags": null
        }))
        .unwrap();
        assert_eq!(null_flags.flags, 0);
    }
}
