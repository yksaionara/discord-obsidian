//! Port of Vencord's MusicRichPresence: what Last.fm or ListenBrainz says
//! you are playing goes into your Discord status. The client polls the
//! scrobbler and builds the activity (`apps/rustcord/src/music_rich_presence.rs`).

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};

pub const ID: &str = "MusicRichPresence";

/// The scrobbler services the plugin can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    LastFm,
    ListenBrainz,
    ListenBrainzCompatible,
}

impl Backend {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "listenbrainz" => Self::ListenBrainz,
            "listenbrainz-compatible" => Self::ListenBrainzCompatible,
            _ => Self::LastFm,
        }
    }

    /// Last.fm's short name, also the key of its uploaded pictures.
    pub fn id(self) -> &'static str {
        match self {
            Self::LastFm => "lastfm",
            Self::ListenBrainz | Self::ListenBrainzCompatible => "listenbrainz",
        }
    }

    /// The name shown on the profile button.
    pub fn name(self) -> &'static str {
        match self {
            Self::LastFm => "Last.FM",
            Self::ListenBrainz | Self::ListenBrainzCompatible => "ListenBrainz",
        }
    }
}

/// Vencord's `statusDisplayType` values, as Discord's enum numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusDisplay {
    Off,
    Artist,
    Track,
}

impl StatusDisplay {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "track" => Self::Track,
            "off" => Self::Off,
            _ => Self::Artist,
        }
    }

    pub fn number(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Artist => 1,
            Self::Track => 2,
        }
    }
}

/// Vencord's `nameFormat` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameFormat {
    StatusName,
    ServiceName,
    ArtistFirst,
    SongFirst,
    ArtistOnly,
    SongOnly,
    AlbumName,
}

impl NameFormat {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "service-name" => Self::ServiceName,
            "artist-first" => Self::ArtistFirst,
            "song-first" => Self::SongFirst,
            "artist" => Self::ArtistOnly,
            "song" => Self::SongOnly,
            "album" => Self::AlbumName,
            _ => Self::StatusName,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingArt {
    Logo,
    Placeholder,
}

impl MissingArt {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "placeholder" => Self::Placeholder,
            _ => Self::Logo,
        }
    }
}

/// Everything the scrobbler poller needs, taken from the plugin's settings.
/// It holds the Last.fm key, so it is deliberately not `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub backend: Backend,
    pub username: String,
    pub api_key: Option<String>,
    pub instance_base_url: Option<String>,
    pub instance_api_base_url: Option<String>,
    pub share_username: bool,
    pub clickable_links: bool,
    pub hide_with_spotify: bool,
    pub hide_with_activity: bool,
    pub status_name: String,
    pub status_display: StatusDisplay,
    pub name_format: NameFormat,
    pub use_listening_status: bool,
    pub missing_art: MissingArt,
    pub show_logo: bool,
    pub show_album_cover: bool,
}

impl Config {
    pub fn listenbrainz_base(&self) -> &str {
        self.instance_base_url
            .as_deref()
            .unwrap_or("https://listenbrainz.org")
    }

    pub fn listenbrainz_api(&self) -> &str {
        self.instance_api_base_url
            .as_deref()
            .unwrap_or("https://api.listenbrainz.org")
    }
}

/// The plugin's settings as a poller config. None when no username is set, when Last.fm has no
/// API key, or when a self-hosted ListenBrainz instance is missing either URL (or either URL is
/// not http/https).
pub fn config(settings: &PluginSettings) -> Option<Config> {
    let username = settings.text("username").trim().to_string();
    if username.is_empty() {
        return None;
    }
    let backend = Backend::from_setting(&settings.text("scrobblerBackend"));
    let (instance_base_url, instance_api_base_url) = match backend {
        Backend::ListenBrainzCompatible => {
            let base = normalize_url(&settings.text("instanceBaseURL"))?;
            let api = normalize_url(&settings.text("instanceAPIBaseUrl"))?;
            (Some(base), Some(api))
        }
        _ => (None, None),
    };
    let api_key = settings.text("apiKey").trim().to_string();
    if backend == Backend::LastFm && api_key.is_empty() {
        return None;
    }
    Some(Config {
        backend,
        username,
        api_key: (!api_key.is_empty()).then_some(api_key),
        instance_base_url,
        instance_api_base_url,
        share_username: settings.bool("shareUsername"),
        clickable_links: settings.bool("clickableLinks"),
        hide_with_spotify: settings.bool("hideWithSpotify"),
        hide_with_activity: settings.bool("hideWithActivity"),
        status_name: settings.text("statusName"),
        status_display: StatusDisplay::from_setting(&settings.text("statusDisplayType")),
        name_format: NameFormat::from_setting(&settings.text("nameFormat")),
        use_listening_status: settings.bool("useListeningStatus"),
        missing_art: MissingArt::from_setting(&settings.text("missingArt")),
        show_logo: settings.bool("showLogo"),
        show_album_cover: settings.bool("showAlbumCover"),
    })
}

/// A base URL without its trailing slash, only if it is http(s) and has a host.
fn normalize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let url = url::Url::parse(trimmed).ok()?;
    let ok = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.query().is_none()
        && url.fragment().is_none();
    ok.then(|| trimmed.to_string())
}

pub struct MusicRichPresence;

impl Plugin for MusicRichPresence {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Rich Presence for Last.FM/Listenbrainz",
            authors: &[
                "RustCord",
                "MattiaPARRINELLO",
                "Rini",
                "Ven",
                "angelcube",
                "RuiNtD",
                "blahajZip",
                "archeruwu",
            ],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Media,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::select(
                "scrobblerBackend",
                "Scrobbler backend",
                "The scrobbler backend to use.",
                "lastfm",
                &[
                    ("lastfm", "Last.FM"),
                    ("listenbrainz", "ListenBrainz"),
                    ("listenbrainz-compatible", "ListenBrainz Compatible (self-hosted)"),
                ],
            ),
            SettingDef::text("instanceBaseURL", "Instance base URL", "The base url of your ListenBrainz instance.", "https://example.org", false),
            SettingDef::text("instanceAPIBaseUrl", "Instance API base URL", "The base url of your ListenBrainz API.", "https://api.example.org", false),
            SettingDef::text("apiKey", "API Key", "Needed for Last.fm: your own key from last.fm/api. Last.fm may ask for a Pro account.", "", false),
            SettingDef::text("username", "Username", "Username", "", false),
            SettingDef::bool("shareUsername", "Show link to scrobbler profile", "Show link to scrobbler profile", false),
            SettingDef::bool("clickableLinks", "Clickable links", "Make track, artist and album names clickable links", true),
            SettingDef::bool("hideWithSpotify", "Hide with Spotify", "Hide presence if Spotify is running", true),
            SettingDef::bool("hideWithActivity", "Hide with other presence", "Hide presence if you have any other presence", false),
            SettingDef::text_with_default(
                "statusName",
                "Custom status text",
                "Custom status text. You can use the following variables: {artist} | {album} | {title}",
                "some music",
                "",
                false,
            ),
            SettingDef::select(
                "statusDisplayType",
                "Member list name",
                "Show the track / artist name in the member list",
                "artist",
                &[
                    ("off", "Don't show (shows generic listening message)"),
                    ("artist", "Show artist name"),
                    ("track", "Show track name"),
                ],
            ),
            SettingDef::select(
                "nameFormat",
                "Status name format",
                "Show name of song and artist in status name",
                "status-name",
                &[
                    ("status-name", "Use custom status name"),
                    ("service-name", "Use music service name (falls back to custom status text)"),
                    ("artist-first", "Use format 'artist - song'"),
                    ("song-first", "Use format 'song - artist'"),
                    ("artist", "Use artist name only"),
                    ("song", "Use song name only"),
                    ("album", "Use album name (falls back to custom status text if song has no album)"),
                ],
            ),
            SettingDef::bool("useListeningStatus", "Listening status", "Show \"Listening to\" status instead of \"Playing\"", false),
            SettingDef::select(
                "missingArt",
                "Missing art",
                "When album or album art is missing",
                "logo",
                &[("logo", "Use large scrobbler logo"), ("placeholder", "Use generic placeholder")],
            ),
            SettingDef::bool("showLogo", "Show Scrobbler Logo", "Show the scrobbler service logo by the album cover", true),
            SettingDef::bool(
                "showAlbumCover",
                "Show album cover",
                "Show album cover. Disabling this will display a placeholder. Useful if your music has inappropriate art",
                true,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SettingValue;

    fn with(values: &[(&str, &str)]) -> PluginSettings {
        let values = values
            .iter()
            .map(|(k, v)| (k.to_string(), SettingValue::Text(v.to_string())))
            .collect();
        PluginSettings::new(MusicRichPresence.settings(), values)
    }

    #[test]
    fn settings_match_vencord_defaults() {
        let settings = PluginSettings::new(MusicRichPresence.settings(), Default::default());
        assert_eq!(settings.text("scrobblerBackend"), "lastfm");
        assert_eq!(settings.text("statusName"), "some music");
        assert_eq!(settings.text("statusDisplayType"), "artist");
        assert_eq!(settings.text("nameFormat"), "status-name");
        assert_eq!(settings.text("missingArt"), "logo");
        assert!(settings.bool("clickableLinks"));
        assert!(settings.bool("hideWithSpotify"));
        assert!(settings.bool("showLogo"));
        assert!(settings.bool("showAlbumCover"));
        assert!(!settings.bool("shareUsername"));
        assert!(!settings.bool("hideWithActivity"));
        assert!(!settings.bool("useListeningStatus"));
        assert!(config(&settings).is_none(), "no username yet");
    }

    #[test]
    fn config_needs_a_username_and_both_valid_instance_urls() {
        assert!(config(&with(&[("username", "someone")])).is_none(), "Last.fm needs a key");
        let settings = with(&[("username", " someone "), ("apiKey", " key ")]);
        let cfg = config(&settings).expect("configured");
        assert_eq!(cfg.username, "someone");
        assert_eq!(cfg.backend, Backend::LastFm);
        assert_eq!(cfg.api_key.as_deref(), Some("key"));
        assert_eq!(cfg.listenbrainz_base(), "https://listenbrainz.org");
        assert_eq!(cfg.listenbrainz_api(), "https://api.listenbrainz.org");

        let compatible = with(&[
            ("username", "someone"),
            ("scrobblerBackend", "listenbrainz-compatible"),
        ]);
        assert!(config(&compatible).is_none(), "both URLs are needed");
        let one = with(&[
            ("username", "someone"),
            ("scrobblerBackend", "listenbrainz-compatible"),
            ("instanceBaseURL", "https://music.example"),
        ]);
        assert!(config(&one).is_none());
        let bad = with(&[
            ("username", "someone"),
            ("scrobblerBackend", "listenbrainz-compatible"),
            ("instanceBaseURL", "ftp://music.example"),
            ("instanceAPIBaseUrl", "https://api.example"),
        ]);
        assert!(config(&bad).is_none());
        let good = with(&[
            ("username", "someone"),
            ("scrobblerBackend", "listenbrainz-compatible"),
            ("instanceBaseURL", "https://music.example/"),
            ("instanceAPIBaseUrl", "https://api.example/"),
        ]);
        let cfg = config(&good).expect("configured");
        assert_eq!(cfg.listenbrainz_base(), "https://music.example");
        assert_eq!(cfg.listenbrainz_api(), "https://api.example");
    }

    #[test]
    fn the_port_credits_its_author() {
        let meta = MusicRichPresence.meta();
        assert!(meta.authors.contains(&"RustCord"));
        assert!(meta.authors.contains(&"MattiaPARRINELLO"));
    }
}
