//! MicSoundboard: where Discord's soundboard can't be used in a call (the
//! server switched it off, you lack the permission, the sound is another
//! server's, Discord refused it), a sound you click plays into your own
//! outgoing voice instead, so the others in the call hear it as your voice.
//! Where Discord's soundboard works, sounds still go through Discord.
//! It can also play another application's live audio (on Windows and Linux) through
//! your mic, with its own volume, mixed with the microphone and sounds.
//!
//! RustCord does the work in the client (the picker, decoding the sound,
//! capturing the application, mixing it into the microphone after noise
//! suppression); this file holds the settings and the decisions, so they
//! can be tested on their own. Nothing here unmutes you: muted, deafened,
//! server muted or unable to speak, nothing goes through the microphone.

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};

pub const ID: &str = "MicSoundboard";

/// Discord's SPEAK permission.
pub const SPEAK: u64 = 1 << 21;
/// Discord's USE_SOUNDBOARD permission: what a server takes away to switch
/// its soundboard off.
pub const USE_SOUNDBOARD: u64 = 1 << 42;
/// Discord's USE_EXTERNAL_SOUNDS: other servers' sounds in this server's calls.
pub const USE_EXTERNAL_SOUNDS: u64 = 1 << 45;

pub struct MicSoundboard;

impl Plugin for MicSoundboard {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "MicSoundboard",
            description: "Where Discord's soundboard can't be used (switched off in the server, no permission, another server's sound), sounds play through your microphone instead, so the others in the call hear them as your voice. Also plays another application's live audio through your mic, with its own volume.",
            authors: &["RustCord"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::VoiceAndVideo,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::number("micVolume", "Mic volume", "How loud sounds sent through your mic are, in percent. The sound's own volume and your Soundboard Volume apply too.", 100.0, 0.0, 200.0),
            SettingDef::bool("alwaysMic", "Always send through the mic", "Send every sound through your mic, even where Discord's soundboard would play it.", false),
            SettingDef::text("appSource", "Application audio", "Play another application's live audio through your mic, by the name it plays under here (for example Spotify). Not available on macOS. Leave empty to turn it off.", "Spotify", false),
            SettingDef::number("appVolume", "Application volume", "How loud the application's audio sent through your mic is, in percent.", 100.0, 0.0, 200.0),
        ]
    }
}

/// The plugin's settings, read once.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// The mic volume, 0 to 2 (200 %).
    pub volume: f32,
    pub always_mic: bool,
    /// Another application whose live audio goes through the mic, by name.
    pub app: Option<String>,
    /// The application audio volume, 0 to 2 (200 %).
    pub app_volume: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self { volume: 1.0, always_mic: false, app: None, app_volume: 1.0 }
    }
}

impl Options {
    pub fn new(s: &PluginSettings) -> Self {
        let percent = s.number("micVolume");
        let volume = if percent.is_finite() { (percent / 100.0).clamp(0.0, 2.0) as f32 } else { 1.0 };
        let app = Some(s.text("appSource").trim().to_string()).filter(|app| !app.is_empty());
        let app_percent = s.number("appVolume");
        let app_volume = if app_percent.is_finite() { (app_percent / 100.0).clamp(0.0, 2.0) as f32 } else { 1.0 };
        Self { volume, always_mic: s.bool("alwaysMic"), app, app_volume }
    }

    /// How loud a sound goes through the mic: its own volume (0 to 1, as
    /// Discord stores it) times the Soundboard Volume (percent) times the mic
    /// volume.
    pub fn gain(&self, sound_volume: f32, soundboard_percent: f32) -> f32 {
        let unit = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        unit(sound_volume) * unit(soundboard_percent / 100.0) * self.volume
    }
}

/// What decides where a sound goes, for one sound in the call you're in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// The call is in a server (its permissions apply), not a DM or group call.
    pub in_server: bool,
    /// Your permissions in the call's channel; `None` while unknown, taken as
    /// allowed (Discord's answer still decides).
    pub perms: Option<u64>,
    /// One of Discord's own sounds, or the call's server's.
    pub own_sound: bool,
    /// Discord's `available`: false once a server lost the boosts for it.
    pub available: bool,
    pub nitro: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub server_mute: bool,
    pub server_deaf: bool,
    /// A Stage's audience, or the AFK channel.
    pub suppress: bool,
}

impl Facts {
    /// Every permission in `perms` (a DM or group call has none to check).
    fn has(&self, perms: u64) -> bool {
        !self.in_server || self.perms.is_none_or(|p| p & perms == perms)
    }
}

/// Where a click on a sound goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Discord's soundboard, as without the plugin.
    Discord,
    /// Into your outgoing voice.
    Mic,
    /// Nowhere: a short note says why.
    Blocked(Blocked),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    Deafened,
    Muted,
    ServerMuted,
    /// No SPEAK permission, or suppressed (a Stage's audience, the AFK channel).
    CantSpeak,
}

/// Whether Discord's soundboard takes the sound, leaving your voice state
/// aside (Discord's Send Soundboard Sound): SPEAK and USE_SOUNDBOARD in a
/// server; another server's sound also needs Nitro and, in a server,
/// USE_EXTERNAL_SOUNDS; a sound a server lost the boosts for can't play.
pub fn discord_allows(f: &Facts) -> bool {
    let external = f.own_sound || (f.nitro && f.has(USE_EXTERNAL_SOUNDS));
    f.available && f.has(SPEAK | USE_SOUNDBOARD) && external
}

/// Where a click on the sound goes. Discord also refuses a sound while you
/// are deafened, server muted or suppressed (but not self-muted); the mic
/// sends nothing while you're muted in any way, and never unmutes you.
pub fn route(f: &Facts, always_mic: bool) -> Route {
    if f.self_deaf || f.server_deaf {
        return Route::Blocked(Blocked::Deafened);
    }
    let discord = discord_allows(f) && !f.server_mute && !f.suppress;
    if discord && !always_mic {
        return Route::Discord;
    }
    if f.server_mute {
        Route::Blocked(Blocked::ServerMuted)
    } else if f.suppress || !f.has(SPEAK) {
        Route::Blocked(Blocked::CantSpeak)
    } else if f.self_mute {
        Route::Blocked(Blocked::Muted)
    } else {
        Route::Mic
    }
}

/// Where live application audio goes in the call you're in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppRoute {
    /// No application chosen.
    Off,
    /// Into your outgoing voice.
    Mic,
    /// Nowhere: a short note says why.
    Blocked(Blocked),
}

/// Live application audio only ever goes through the mic, so it follows the same
/// rules as a sound sent through the mic: nothing while deafened, muted, server
/// muted or unable to speak.
pub fn app_route(f: &Facts, app: Option<&str>) -> AppRoute {
    if !app.is_some_and(|app| !app.trim().is_empty()) {
        return AppRoute::Off;
    }
    match route(f, true) {
        Route::Mic => AppRoute::Mic,
        Route::Blocked(why) => AppRoute::Blocked(why),
        Route::Discord => AppRoute::Off,
    }
}

/// Whether Discord's answer (an HTTP status) to Send Soundboard Sound means
/// it won't play the sound there, so the mic can: any refusal but a logged-out
/// session (401) and its rate limit (429), which the mic mustn't get round.
pub fn refused(status: u16) -> bool {
    (400..500).contains(&status) && status != 401 && status != 429
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In a server call with every permission, your server's sound, no Nitro.
    fn base() -> Facts {
        Facts { in_server: true, perms: Some(u64::MAX), own_sound: true, available: true, ..Facts::default() }
    }

    #[test]
    fn sounds_go_through_discord_where_its_soundboard_works() {
        assert_eq!(route(&base(), false), Route::Discord);
        // Self-muted: Discord still plays it (its API only refuses deaf, mute and suppress).
        assert_eq!(route(&Facts { self_mute: true, ..base() }, false), Route::Discord);
        // Another server's sound with Nitro and USE_EXTERNAL_SOUNDS.
        assert_eq!(route(&Facts { own_sound: false, nitro: true, ..base() }, false), Route::Discord);
        // A DM or group call: no permissions, Discord's and (with Nitro) servers' sounds.
        let dm = Facts { in_server: false, perms: None, ..base() };
        assert_eq!(route(&dm, false), Route::Discord);
        assert_eq!(route(&Facts { own_sound: false, nitro: true, ..dm }, false), Route::Discord);
        // Permissions not known yet: Discord decides (a refusal falls back to the mic).
        assert_eq!(route(&Facts { perms: None, ..base() }, false), Route::Discord);
    }

    #[test]
    fn sounds_go_through_the_mic_where_discord_refuses_them() {
        // The server switched the soundboard off (no USE_SOUNDBOARD).
        assert_eq!(route(&Facts { perms: Some(!USE_SOUNDBOARD), ..base() }, false), Route::Mic);
        // Another server's sound without Nitro, or without USE_EXTERNAL_SOUNDS.
        assert_eq!(route(&Facts { own_sound: false, ..base() }, false), Route::Mic);
        let no_external = Facts { own_sound: false, nitro: true, perms: Some(!USE_EXTERNAL_SOUNDS), ..base() };
        assert_eq!(route(&no_external, false), Route::Mic);
        // In a DM call, another server's sound without Nitro.
        assert_eq!(route(&Facts { in_server: false, perms: None, own_sound: false, ..base() }, false), Route::Mic);
        // A sound the server lost the boosts for.
        assert_eq!(route(&Facts { available: false, ..base() }, false), Route::Mic);
        // "Always send through the mic".
        assert_eq!(route(&base(), true), Route::Mic);
    }

    #[test]
    fn nothing_goes_through_the_mic_while_you_cant_be_heard() {
        let off = Facts { perms: Some(!USE_SOUNDBOARD), ..base() };
        assert_eq!(route(&Facts { self_mute: true, ..off }, false), Route::Blocked(Blocked::Muted));
        assert_eq!(route(&Facts { self_mute: true, ..base() }, true), Route::Blocked(Blocked::Muted), "always the mic: muted is muted");
        assert_eq!(route(&Facts { server_mute: true, ..off }, false), Route::Blocked(Blocked::ServerMuted));
        assert_eq!(route(&Facts { server_mute: true, ..base() }, false), Route::Blocked(Blocked::ServerMuted), "Discord refuses it too");
        assert_eq!(route(&Facts { suppress: true, ..base() }, false), Route::Blocked(Blocked::CantSpeak));
        assert_eq!(route(&Facts { perms: Some(!SPEAK), ..base() }, false), Route::Blocked(Blocked::CantSpeak));
        assert_eq!(route(&Facts { self_deaf: true, ..base() }, false), Route::Blocked(Blocked::Deafened));
        assert_eq!(route(&Facts { server_deaf: true, ..off }, true), Route::Blocked(Blocked::Deafened));
    }

    #[test]
    fn discord_allows_follows_its_permissions() {
        assert!(discord_allows(&base()));
        assert!(!discord_allows(&Facts { perms: Some(0), ..base() }));
        assert!(!discord_allows(&Facts { perms: Some(SPEAK), ..base() }));
        assert!(discord_allows(&Facts { perms: Some(SPEAK | USE_SOUNDBOARD), ..base() }));
        assert!(!discord_allows(&Facts { perms: Some(SPEAK | USE_SOUNDBOARD), own_sound: false, nitro: true, ..base() }));
        assert!(discord_allows(&Facts { perms: Some(SPEAK | USE_SOUNDBOARD | USE_EXTERNAL_SOUNDS), own_sound: false, nitro: true, ..base() }));
        // Voice state isn't part of it.
        assert!(discord_allows(&Facts { server_mute: true, self_deaf: true, ..base() }));
    }

    #[test]
    fn discords_refusals_but_not_its_rate_limit() {
        for status in [400, 403, 404] {
            assert!(refused(status), "{status}");
        }
        for status in [200, 204, 401, 429, 500, 502] {
            assert!(!refused(status), "{status}");
        }
    }

    #[test]
    fn the_mic_volume_multiplies_the_sounds_and_the_soundboards() {
        let o = Options::default();
        assert_eq!(o.gain(1.0, 100.0), 1.0);
        assert_eq!(o.gain(0.5, 50.0), 0.25);
        assert_eq!(Options { volume: 2.0, ..o.clone() }.gain(0.5, 100.0), 1.0);
        assert_eq!(o.gain(1.5, 150.0), 1.0, "each part capped at full");
        assert_eq!(o.gain(f32::NAN, 100.0), 0.0);
        assert_eq!(o.gain(1.0, 0.0), 0.0);
    }

    #[test]
    fn settings_are_read_with_their_defaults() {
        let defs = MicSoundboard.settings();
        let s = PluginSettings::new(defs.clone(), Default::default());
        assert_eq!(Options::new(&s), Options::default());
        let mut s = PluginSettings::new(defs, Default::default());
        s.set("micVolume", crate::SettingValue::Number(250.0));
        s.set("alwaysMic", crate::SettingValue::Bool(true));
        s.set("appSource", crate::SettingValue::Text("  Spotify  ".into()));
        s.set("appVolume", crate::SettingValue::Number(150.0));
        assert_eq!(Options::new(&s), Options { volume: 2.0, always_mic: true, app: Some("Spotify".into()), app_volume: 1.5 });
        s.set("appSource", crate::SettingValue::Text("   ".into()));
        s.set("appVolume", crate::SettingValue::Number(f64::NAN));
        assert_eq!(Options::new(&s), Options { volume: 2.0, always_mic: true, app: None, app_volume: 1.0 });
        assert!(!MicSoundboard.meta().default_enabled, "off unless turned on");
    }

    #[test]
    fn live_application_audio_follows_the_mic_rules() {
        assert_eq!(app_route(&base(), None), AppRoute::Off);
        assert_eq!(app_route(&base(), Some("  ")), AppRoute::Off);
        assert_eq!(app_route(&base(), Some("Spotify")), AppRoute::Mic);
        // Always the mic, even where Discord's soundboard would play sounds.
        assert_eq!(app_route(&Facts { perms: Some(u64::MAX), ..base() }, Some("Spotify")), AppRoute::Mic);
        assert_eq!(app_route(&Facts { self_mute: true, ..base() }, Some("Spotify")), AppRoute::Blocked(Blocked::Muted));
        assert_eq!(app_route(&Facts { self_deaf: true, ..base() }, Some("Spotify")), AppRoute::Blocked(Blocked::Deafened));
        assert_eq!(app_route(&Facts { server_mute: true, ..base() }, Some("Spotify")), AppRoute::Blocked(Blocked::ServerMuted));
        assert_eq!(app_route(&Facts { perms: Some(!SPEAK), ..base() }, Some("Spotify")), AppRoute::Blocked(Blocked::CantSpeak));
        assert_eq!(app_route(&Facts { suppress: true, ..base() }, Some("Spotify")), AppRoute::Blocked(Blocked::CantSpeak));
    }
}
