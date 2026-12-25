//! Port of Vencord's CustomRPC: a Rich Presence activity built from the
//! user's settings instead of from a running game.
//!
//! The client builds the activity with [`activity`] when the plugin's
//! settings change, resolves its pictures through Discord's application
//! asset endpoints (see `apps/rustcord/src/backend.rs`), and puts it in the
//! gateway presence beside the other activities.

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};
use serde_json::{json, Map, Value};

pub const ID: &str = "CustomRPC";

pub const ENABLE_PRESENCE: &str = "enablePresence";
pub const TYPE: &str = "type";
pub const APP_ID: &str = "appID";
pub const APP_NAME: &str = "appName";
pub const DETAILS: &str = "details";
pub const DETAILS_URL: &str = "detailsURL";
pub const STATE: &str = "state";
pub const STATE_URL: &str = "stateURL";
pub const STREAM_LINK: &str = "streamLink";
pub const PARTY_SIZE: &str = "partySize";
pub const PARTY_MAX_SIZE: &str = "partyMaxSize";
pub const IMAGE_BIG: &str = "imageBig";
pub const IMAGE_BIG_TOOLTIP: &str = "imageBigTooltip";
pub const IMAGE_BIG_URL: &str = "imageBigURL";
pub const IMAGE_SMALL: &str = "imageSmall";
pub const IMAGE_SMALL_TOOLTIP: &str = "imageSmallTooltip";
pub const IMAGE_SMALL_URL: &str = "imageSmallURL";
pub const BUTTON_ONE_TEXT: &str = "buttonOneText";
pub const BUTTON_ONE_URL: &str = "buttonOneURL";
pub const BUTTON_TWO_TEXT: &str = "buttonTwoText";
pub const BUTTON_TWO_URL: &str = "buttonTwoURL";
pub const TIMESTAMP_MODE: &str = "timestampMode";
pub const START_TIME: &str = "startTime";
pub const END_TIME: &str = "endTime";

/// Vencord's limits for activity texts and button labels.
const MAX_TEXT: usize = 128;
const MAX_BUTTON_TEXT: usize = 31;
const MAX_STREAM_LINK: usize = 512;

pub struct CustomRpc;

impl Plugin for CustomRpc {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description:
                "Add a fully customisable Rich Presence (Game status) to your Discord profile.",
            authors: &["RustCord", "MattiaPARRINELLO", "captain", "AutumnVN", "nin0dev", "c0nnorgg"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Utility,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool(
                ENABLE_PRESENCE,
                "Show presence",
                "Show the custom activity while this plugin is on.",
                true,
            ),
            SettingDef::select(
                TYPE,
                "Activity type",
                "What the activity says you are doing.",
                "playing",
                &[
                    ("playing", "Playing"),
                    ("streaming", "Streaming"),
                    ("listening", "Listening"),
                    ("watching", "Watching"),
                    ("competing", "Competing"),
                ],
            ),
            SettingDef::text(
                APP_ID,
                "Application ID (optional)",
                "16 to 21 digits. Leave empty for 0; pictures need an application.",
                "123456789012345678",
                false,
            ),
            SettingDef::text(
                APP_NAME,
                "Application name",
                "Required. Up to 128 characters.",
                "My Rich Presence",
                false,
            ),
            SettingDef::text(
                DETAILS,
                "Detail (line 1)",
                "Up to 128 characters.",
                "Playing with friends",
                false,
            ),
            SettingDef::text(
                DETAILS_URL,
                "Detail URL",
                "Opens when line 1 is clicked. Must start with http:// or https://.",
                "https://example.com",
                false,
            ),
            SettingDef::text(
                STATE,
                "State (line 2)",
                "Up to 128 characters.",
                "In a lobby",
                false,
            ),
            SettingDef::text(
                STATE_URL,
                "State URL",
                "Opens when line 2 is clicked. Must start with http:// or https://.",
                "https://example.com",
                false,
            ),
            SettingDef::text(
                STREAM_LINK,
                "Stream link",
                "Twitch or YouTube URL, up to 512 characters. Only shown when Streaming.",
                "https://twitch.tv/channel",
                false,
            ),
            SettingDef::text(
                PARTY_SIZE,
                "Party size",
                "How many are in the party. Only shown when Playing; set both party fields.",
                "1",
                false,
            ),
            SettingDef::text(
                PARTY_MAX_SIZE,
                "Maximum party size",
                "The most the party holds. Only shown when Playing; set both party fields.",
                "5",
                false,
            ),
            SettingDef::text(
                IMAGE_BIG,
                "Large image key or URL",
                "Uploaded asset key, or a direct http(s) image URL.",
                "Asset key or https://i.imgur.com/...",
                false,
            ),
            SettingDef::text(
                IMAGE_BIG_TOOLTIP,
                "Large image text",
                "Hover text for the large image. Up to 128 characters.",
                "Map",
                false,
            ),
            SettingDef::text(
                IMAGE_BIG_URL,
                "Large image click URL",
                "Opens when the large image is clicked. Must start with http:// or https://.",
                "https://example.com",
                false,
            ),
            SettingDef::text(
                IMAGE_SMALL,
                "Small image key or URL",
                "Uploaded asset key, or a direct http(s) image URL.",
                "Asset key or https://i.imgur.com/...",
                false,
            ),
            SettingDef::text(
                IMAGE_SMALL_TOOLTIP,
                "Small image text",
                "Hover text for the small image. Up to 128 characters.",
                "Status",
                false,
            ),
            SettingDef::text(
                IMAGE_SMALL_URL,
                "Small image click URL",
                "Opens when the small image is clicked. Must start with http:// or https://.",
                "https://example.com",
                false,
            ),
            SettingDef::text(
                BUTTON_ONE_TEXT,
                "Button 1 text",
                "Up to 31 characters. Needs a URL to show.",
                "Button text",
                false,
            ),
            SettingDef::text(
                BUTTON_ONE_URL,
                "Button 1 URL",
                "Must start with http:// or https://.",
                "https://example.com",
                false,
            ),
            SettingDef::text(
                BUTTON_TWO_TEXT,
                "Button 2 text",
                "Up to 31 characters. Needs a URL to show.",
                "Button text",
                false,
            ),
            SettingDef::text(
                BUTTON_TWO_URL,
                "Button 2 URL",
                "Must start with http:// or https://.",
                "https://example.com",
                false,
            ),
            SettingDef::select(
                TIMESTAMP_MODE,
                "Timestamp mode",
                "The elapsed time under the activity.",
                "none",
                &[
                    ("none", "None"),
                    ("now", "Since Discord open"),
                    ("time", "Same as your current time (not reset after 24h)"),
                    ("custom", "Custom"),
                ],
            ),
            SettingDef::text(
                START_TIME,
                "Start timestamp (milliseconds)",
                "Unix time in milliseconds. Only used in Custom mode.",
                "1700000000000",
                false,
            ),
            SettingDef::text(
                END_TIME,
                "End timestamp (milliseconds)",
                "Unix time in milliseconds. Only used in Custom mode.",
                "1700003600000",
                false,
            ),
        ]
    }
}

/// Vencord's local Activity shape for the current settings, or `None` when
/// the plugin should show nothing (presence off, or no application name).
/// Pictures stay as the key or URL the user entered until the client
/// resolves them with Discord.
pub fn activity(settings: &PluginSettings, now_ms: u64) -> Option<Value> {
    if !settings.bool(ENABLE_PRESENCE) {
        return None;
    }
    let name = field(settings, APP_NAME, MAX_TEXT)?;
    let kind = activity_type(&settings.text(TYPE));
    let mut out = Map::new();
    out.insert("application_id".into(), json!(app_id(settings)));
    out.insert("name".into(), json!(name));
    out.insert("type".into(), json!(kind));
    // Discord's own client sends this flag for local activities.
    out.insert("flags".into(), json!(1));
    if let Some(details) = field(settings, DETAILS, MAX_TEXT) {
        out.insert("details".into(), json!(details));
    }
    if let Some(url) = url_field(settings, DETAILS_URL) {
        out.insert("details_url".into(), json!(url));
    }
    if let Some(state) = field(settings, STATE, MAX_TEXT) {
        out.insert("state".into(), json!(state));
    }
    if let Some(url) = url_field(settings, STATE_URL) {
        out.insert("state_url".into(), json!(url));
    }
    if kind == 1 {
        if let Some(url) = stream_link(raw_field(settings, STREAM_LINK).as_deref()) {
            out.insert("url".into(), json!(url));
        }
    }
    if let Some(timestamps) = timestamps(settings, now_ms) {
        out.insert("timestamps".into(), timestamps);
    }
    if let Some(images) = images(settings) {
        out.insert("assets".into(), images);
    }
    let (labels, urls) = buttons(settings);
    if !labels.is_empty() {
        out.insert("buttons".into(), json!(labels));
        out.insert("metadata".into(), json!({ "button_urls": urls }));
    }
    if let (Some(size), Some(max)) = (
        positive(&settings.text(PARTY_SIZE)),
        positive(&settings.text(PARTY_MAX_SIZE)),
    ) {
        out.insert("party".into(), json!({ "size": [size, max] }));
    }
    Some(Value::Object(out))
}

fn field(settings: &PluginSettings, key: &str, max: usize) -> Option<String> {
    let text = settings.text(key);
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(text.chars().take(max).collect())
}

fn raw_field(settings: &PluginSettings, key: &str) -> Option<String> {
    let text = settings.text(key);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn app_id(settings: &PluginSettings) -> String {
    let text = settings.text(APP_ID);
    let id = text.trim();
    let valid = (16..=21).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
    if valid {
        id.to_string()
    } else {
        "0".to_string()
    }
}

fn activity_type(mode: &str) -> u64 {
    match mode.trim() {
        "streaming" | "1" => 1,
        "listening" | "2" => 2,
        "watching" | "3" => 3,
        "competing" | "5" => 5,
        _ => 0,
    }
}

fn http_url(text: &str) -> Option<String> {
    let url = url::Url::parse(text).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    Some(text.to_string())
}

fn url_field(settings: &PluginSettings, key: &str) -> Option<String> {
    http_url(&raw_field(settings, key)?)
}

fn stream_link(text: Option<&str>) -> Option<String> {
    let text = text?;
    if text.chars().count() > MAX_STREAM_LINK {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    if !matches!(
        host,
        "twitch.tv" | "www.twitch.tv" | "youtube.com" | "www.youtube.com"
    ) {
        return None;
    }
    let first = url.path_segments()?.next()?;
    let starts_word = first
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    starts_word.then(|| text.to_string())
}

fn positive(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok().filter(|n| *n > 0)
}

fn image_source(settings: &PluginSettings, key: &str) -> Option<String> {
    let text = raw_field(settings, key)?;
    if !(text.starts_with("http://") || text.starts_with("https://")) {
        return Some(text);
    }
    let url = url::Url::parse(&text).ok()?;
    let host = url.host_str()?;
    // Vencord asks for direct image URLs: no Discord CDN links, and for
    // Imgur and Tenor only the direct media host.
    let bad_discord = matches!(
        host,
        "cdn.discordapp.com"
            | "media.discordapp.com"
            | "cdn.discordapp.net"
            | "media.discordapp.net"
    );
    let bad_imgur = host == "imgur.com" || host == "www.imgur.com";
    let bad_tenor = host == "tenor.com" || host == "www.tenor.com";
    (!bad_discord && !bad_imgur && !bad_tenor).then_some(text)
}

fn images(settings: &PluginSettings) -> Option<Value> {
    let mut assets = Map::new();
    if let Some(image) = image_source(settings, IMAGE_BIG) {
        assets.insert("large_image".into(), json!(image));
        if let Some(text) = field(settings, IMAGE_BIG_TOOLTIP, MAX_TEXT) {
            assets.insert("large_text".into(), json!(text));
        }
        if let Some(url) = url_field(settings, IMAGE_BIG_URL) {
            assets.insert("large_url".into(), json!(url));
        }
    }
    if let Some(image) = image_source(settings, IMAGE_SMALL) {
        assets.insert("small_image".into(), json!(image));
        if let Some(text) = field(settings, IMAGE_SMALL_TOOLTIP, MAX_TEXT) {
            assets.insert("small_text".into(), json!(text));
        }
        if let Some(url) = url_field(settings, IMAGE_SMALL_URL) {
            assets.insert("small_url".into(), json!(url));
        }
    }
    if assets.is_empty() { None } else { Some(Value::Object(assets)) }
}

/// Complete button pairs only: Discord needs a text and a URL for each.
fn buttons(settings: &PluginSettings) -> (Vec<String>, Vec<String>) {
    let mut labels = Vec::new();
    let mut urls = Vec::new();
    for (text_key, url_key) in [
        (BUTTON_ONE_TEXT, BUTTON_ONE_URL),
        (BUTTON_TWO_TEXT, BUTTON_TWO_URL),
    ] {
        let Some(label) = field(settings, text_key, MAX_BUTTON_TEXT) else {
            continue;
        };
        let Some(url) = url_field(settings, url_key) else {
            continue;
        };
        labels.push(label);
        urls.push(url);
    }
    (labels, urls)
}

fn timestamps(settings: &PluginSettings, now_ms: u64) -> Option<Value> {
    let mode = settings.text(TIMESTAMP_MODE);
    let (start, end) = match mode.trim() {
        "now" => (Some(now_ms), None),
        "time" => (
            Some(now_ms.saturating_sub(local_seconds(now_ms) * 1000)),
            None,
        ),
        "custom" => (
            positive(&settings.text(START_TIME)),
            positive(&settings.text(END_TIME)),
        ),
        _ => (None, None),
    };
    let mut out = Map::new();
    if let Some(start) = start {
        out.insert("start".into(), json!(start));
    }
    if let Some(end) = end {
        out.insert("end".into(), json!(end));
    }
    if out.is_empty() { None } else { Some(Value::Object(out)) }
}

fn local_seconds(now_ms: u64) -> u64 {
    use chrono::{Local, TimeZone, Timelike};
    let Ok(ms) = i64::try_from(now_ms) else {
        return 0;
    };
    let Some(now) = Local.timestamp_millis_opt(ms).single() else {
        return 0;
    };
    u64::from(now.hour()) * 3600 + u64::from(now.minute()) * 60 + u64::from(now.second())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PluginSettings;
    use std::collections::BTreeMap;

    fn with(values: &[(&str, &str)]) -> PluginSettings {
        let mut map = BTreeMap::new();
        for (key, value) in values {
            map.insert(
                key.to_string(),
                crate::SettingValue::Text(value.to_string()),
            );
        }
        PluginSettings::new(CustomRpc.settings(), map)
    }

    #[test]
    fn metadata_matches_spec() {
        let meta = CustomRpc.meta();
        assert_eq!(meta.id, ID);
        assert_eq!(meta.name, ID);
        assert_eq!(meta.vencord_equivalent, Some(ID));
        assert!(!meta.default_enabled);
        assert!(meta.authors.contains(&"MattiaPARRINELLO"));
    }

    #[test]
    fn minimal_activity_has_the_application_defaults() {
        let s = with(&[(APP_NAME, "My App")]);
        let a = activity(&s, 1_000).unwrap();
        assert_eq!(
            a,
            json!({ "application_id": "0", "name": "My App", "type": 0, "flags": 1 })
        );
        assert!(activity(&with(&[(ENABLE_PRESENCE, "x")]), 1_000).is_none());
        // No application name, or presence switched off: nothing to show.
        assert!(activity(&with(&[]), 1_000).is_none());
        let mut off = with(&[(APP_NAME, "My App")]);
        off.set(ENABLE_PRESENCE, crate::SettingValue::Bool(false));
        assert!(activity(&off, 1_000).is_none());
    }

    #[test]
    fn every_activity_field_is_built_like_vencord() {
        let s = with(&[
            (APP_ID, "123456789012345678"),
            (APP_NAME, "My App"),
            (TYPE, "streaming"),
            (DETAILS, "Line 1"),
            (DETAILS_URL, "https://example.com/one"),
            (STATE, "Line 2"),
            (STATE_URL, "https://example.com/two"),
            (STREAM_LINK, "https://twitch.tv/channel"),
            (TIMESTAMP_MODE, "custom"),
            (START_TIME, "1700000000000"),
            (END_TIME, "1700003600000"),
            (IMAGE_BIG, "big_asset"),
            (IMAGE_BIG_TOOLTIP, "Large"),
            (IMAGE_BIG_URL, "https://example.com/big"),
            (IMAGE_SMALL, "https://i.imgur.com/abc.png"),
            (IMAGE_SMALL_TOOLTIP, "Small"),
            (IMAGE_SMALL_URL, "https://example.com/small"),
            (BUTTON_ONE_TEXT, "One"),
            (BUTTON_ONE_URL, "https://example.com/button1"),
            (BUTTON_TWO_TEXT, "Two"),
            (BUTTON_TWO_URL, "https://example.com/button2"),
            (PARTY_SIZE, "2"),
            (PARTY_MAX_SIZE, "5"),
        ]);
        let a = activity(&s, 42).unwrap();
        assert_eq!(
            a,
            json!({
                "application_id": "123456789012345678",
                "name": "My App",
                "type": 1,
                "flags": 1,
                "details": "Line 1",
                "details_url": "https://example.com/one",
                "state": "Line 2",
                "state_url": "https://example.com/two",
                "url": "https://twitch.tv/channel",
                "timestamps": { "start": 1_700_000_000_000u64, "end": 1_700_003_600_000u64 },
                "assets": {
                    "large_image": "big_asset",
                    "large_text": "Large",
                    "large_url": "https://example.com/big",
                    "small_image": "https://i.imgur.com/abc.png",
                    "small_text": "Small",
                    "small_url": "https://example.com/small",
                },
                "buttons": ["One", "Two"],
                "metadata": { "button_urls": ["https://example.com/button1", "https://example.com/button2"] },
                "party": { "size": [2, 5] },
            })
        );
    }

    #[test]
    fn limits_and_invalid_fields_are_handled_like_vencord() {
        let long = "a".repeat(200);
        let button = "b".repeat(50);
        let s = with(&[
            (APP_ID, "12345"),
            (APP_NAME, &long),
            (TYPE, "watching"),
            (DETAILS, &long),
            (DETAILS_URL, "ftp://example.com"),
            (STATE, "   "),
            (STREAM_LINK, "https://twitch.tv/channel"),
            (IMAGE_BIG, "https://cdn.discordapp.com/x.png"),
            (IMAGE_BIG_TOOLTIP, &long),
            (IMAGE_SMALL, "small"),
            (IMAGE_SMALL_TOOLTIP, &long),
            (BUTTON_ONE_TEXT, &button),
            (BUTTON_ONE_URL, "not a url"),
            (BUTTON_TWO_TEXT, "Two"),
            (BUTTON_TWO_URL, "https://example.com/two"),
            (PARTY_SIZE, "3"),
            (PARTY_MAX_SIZE, "0"),
        ]);
        let a = activity(&s, 0).unwrap();
        assert_eq!(
            a["application_id"], "0",
            "a bad application ID falls back to 0"
        );
        assert_eq!(a["type"], 3);
        assert_eq!(a["name"].as_str().unwrap().chars().count(), MAX_TEXT);
        assert_eq!(a["details"].as_str().unwrap().chars().count(), MAX_TEXT);
        assert!(a["details_url"].is_null());
        assert!(a["state"].is_null());
        assert!(a["url"].is_null(), "stream link only shows for Streaming");
        assert!(
            a["assets"]["large_image"].is_null(),
            "Discord CDN links aren't direct image URLs"
        );
        // The first button lacked a URL, so the second takes its place; text is capped at 31.
        assert_eq!(a["buttons"], json!(["Two"]));
        assert_eq!(
            a["metadata"]["button_urls"],
            json!(["https://example.com/two"])
        );
        assert!(
            a["assets"]["large_text"].is_null(),
            "tooltips only show with their image"
        );
        assert_eq!(a["assets"]["small_image"], "small");
        assert_eq!(
            a["assets"]["small_text"].as_str().unwrap().chars().count(),
            MAX_TEXT
        );
        assert!(a["party"].is_null(), "a party needs both sizes");
        assert_eq!(a["type"], activity_type("watching"));
        assert_eq!(activity_type("listening"), 2);
        assert_eq!(activity_type("competing"), 5);
        assert_eq!(activity_type("something else"), 0);
    }

    #[test]
    fn timestamps_follow_the_four_modes() {
        let base = with(&[(APP_NAME, "App")]);
        assert!(activity(&base, 1_000).unwrap()["timestamps"].is_null());

        let now = activity(&with(&[(APP_NAME, "App"), (TIMESTAMP_MODE, "now")]), 1_000).unwrap();
        assert_eq!(now["timestamps"], json!({ "start": 1_000 }));

        let day = activity(
            &with(&[(APP_NAME, "App"), (TIMESTAMP_MODE, "time")]),
            1_700_000_000_000,
        )
        .unwrap();
        let start = day["timestamps"]["start"].as_u64().unwrap();
        let expected = 1_700_000_000_000 - local_seconds(1_700_000_000_000) * 1000;
        assert_eq!(start, expected);
        assert!(start <= 1_700_000_000_000);

        let custom = activity(
            &with(&[
                (APP_NAME, "App"),
                (TIMESTAMP_MODE, "custom"),
                (START_TIME, "10"),
                (END_TIME, "20"),
            ]),
            1_000,
        )
        .unwrap();
        assert_eq!(custom["timestamps"], json!({ "start": 10, "end": 20 }));
        let only_end = activity(
            &with(&[
                (APP_NAME, "App"),
                (TIMESTAMP_MODE, "custom"),
                (END_TIME, "20"),
            ]),
            1_000,
        )
        .unwrap();
        assert_eq!(only_end["timestamps"], json!({ "end": 20 }));
        let zero = activity(
            &with(&[
                (APP_NAME, "App"),
                (TIMESTAMP_MODE, "custom"),
                (START_TIME, "0"),
            ]),
            1_000,
        )
        .unwrap();
        assert!(zero["timestamps"].is_null());
    }

    #[test]
    fn stream_links_must_be_twitch_or_youtube() {
        assert_eq!(
            stream_link(Some("https://twitch.tv/abc")).as_deref(),
            Some("https://twitch.tv/abc")
        );
        assert_eq!(
            stream_link(Some("https://www.youtube.com/watch?v=abc")).as_deref(),
            Some("https://www.youtube.com/watch?v=abc")
        );
        assert!(stream_link(Some("https://example.com/abc")).is_none());
        assert!(stream_link(Some("not a url")).is_none());
        assert!(stream_link(Some(&format!("https://twitch.tv/{}", "a".repeat(500)))).is_none());
    }
}
