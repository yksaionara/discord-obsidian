//! Vencord plugins that change what RustCord draws. Like MessageSelect,
//! the client does the work (it looks each up by its `*_ID`); the plugin
//! carries the switch, the settings and the small rules below.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub const READ_ALL_ID: &str = "ReadAllNotificationsButton";
pub const SHOW_ME_YOUR_NAME_ID: &str = "ShowMeYourName";
pub const TYPING_INDICATOR_ID: &str = "TypingIndicator";
pub const TYPING_TWEAKS_ID: &str = "TypingTweaks";
pub const CALL_TIMER_ID: &str = "CallTimer";
pub const WHOS_WATCHING_ID: &str = "WhosWatching";
pub const VOLUME_BOOSTER_ID: &str = "VolumeBooster";
pub const DOCK_ID: &str = "Dock";

fn meta(id: &'static str, category: Category, description: &'static str) -> PluginMeta {
    PluginMeta { id, name: id, description, authors: &["RustCord", "MidnightKingg"], vencord_equivalent: Some(id), default_enabled: false, category }
}

/// Vencord's ReadAllNotificationsButton: "Read All" under Home in the server
/// list, marking every server read at once.
pub struct ReadAllNotificationsButton;

impl Plugin for ReadAllNotificationsButton {
    fn meta(&self) -> PluginMeta {
        meta(READ_ALL_ID, Category::ServersAndChannels, "Adds a \"Read All\" button under Home in the server list: it marks every server as read at once.")
    }
}

/// Vencord's ShowMeYourName: a member's username beside their nickname in chat.
pub struct ShowMeYourName;

impl Plugin for ShowMeYourName {
    fn meta(&self) -> PluginMeta {
        meta(SHOW_ME_YOUR_NAME_ID, Category::Appearance, "Shows people's usernames in chat beside (or instead of) their nicknames.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select(
            "mode",
            "Show",
            "Which names a message's author shows.",
            "user-nick",
            &[("user-nick", "Username (Nickname)"), ("nick-user", "Nickname (Username)"), ("user", "Username only")],
        )]
    }
}

/// The name a message shows and the one in brackets after it, for `mode`
/// ("user-nick", "nick-user" or "user"). The same name twice shows once.
pub fn shown_names(mode: &str, nick: &str, username: &str) -> (String, Option<String>) {
    if username.is_empty() || nick.eq_ignore_ascii_case(username) {
        return (nick.to_string(), None);
    }
    match mode {
        "nick-user" => (nick.to_string(), Some(username.to_string())),
        "user" => (username.to_string(), None),
        _ => (username.to_string(), Some(nick.to_string())),
    }
}

/// Vencord's TypingIndicator: dots beside a channel in the list while
/// someone types in it.
pub struct TypingIndicator;

impl Plugin for TypingIndicator {
    fn meta(&self) -> PluginMeta {
        meta(TYPING_INDICATOR_ID, Category::Appearance, "Shows typing dots beside a channel in the channel list while someone is typing in it.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("includeMutedChannels", "Muted channels too", "Show the dots on channels you've muted.", false),
            SettingDef::bool("includeCurrentChannel", "The open channel too", "Show the dots on the channel you're looking at.", true),
        ]
    }
}

/// Vencord's TypingTweaks: avatars and role colours in the "… is typing…"
/// line above the message box, and a longer line when several people type.
pub struct TypingTweaks;

impl Plugin for TypingTweaks {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            authors: &["RustCord", "MattiaPARRINELLO"],
            ..meta(TYPING_TWEAKS_ID, Category::Appearance, "Show avatars and role colours in the typing indicator.")
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("showAvatars", "Show avatars", "Show avatars in the typing indicator.", true),
            SettingDef::bool("showRoleColors", "Show role colours", "Show role colours in the typing indicator.", true),
            SettingDef::bool("alternativeFormatting", "Alternative formatting", "Show who is typing when several people are typing.", true),
        ]
    }
}

/// Vencord's CallTimer: "Connected for 1:02:03" under the channel in the
/// Voice Connected panel.
pub struct CallTimer;

impl Plugin for CallTimer {
    fn meta(&self) -> PluginMeta {
        meta(CALL_TIMER_ID, Category::VoiceAndVideo, "Shows how long you've been in the call, under the channel in the Voice Connected panel.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("format", "Format", "How the time reads.", "stopwatch", &[("stopwatch", "Stopwatch (1:02:03)"), ("human", "Words (1h 2m 3s)")])]
    }
}

/// Equicord's WhosWatching: who is watching your Go Live, in a tooltip on
/// your own row in the channel list and, with `showPanel`, as faces under
/// the Voice Connected panel.
pub struct WhosWatching;

impl Plugin for WhosWatching {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            authors: &["RustCord", "Fres", "thororen"],
            ..meta(WHOS_WATCHING_ID, Category::VoiceAndVideo, "Shows who is watching your stream: hover your name in the voice channel, or see them under the Voice Connected panel.")
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::bool("showPanel", "Show under the Voice Connected panel", "Show your stream's spectators under the Voice Connected panel while you're live.", true)]
    }
}

/// Equicord's VolumeBooster: the User Volume and Stream Volume sliders go past
/// 200%, to 200% times `multiplier` (up to 1000%).
pub struct VolumeBooster;

impl Plugin for VolumeBooster {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            authors: &["RustCord", "Nuckyz", "sadan"],
            ..meta(VOLUME_BOOSTER_ID, Category::VoiceAndVideo, "Allows you to set the user and stream volume above the default maximum.")
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::number("multiplier", "Volume Multiplier", "The User Volume and Stream Volume sliders reach 200% times this.", 2.0, 1.0, 5.0)]
    }
}

/// VolumeBooster's slider top in percent for `multiplier`, which sticks to
/// Equicord's markers (1 to 5 in halves).
pub fn boosted_volume_max(multiplier: f64) -> f32 {
    let multiplier = if multiplier.is_finite() { (multiplier * 2.0).round() / 2.0 } else { 2.0 };
    200.0 * multiplier.clamp(1.0, 5.0) as f32
}

/// The most faces WhosWatching's panel shows, as Equicord's (UserSummaryItem's max).
pub const SPECTATOR_FACES: usize = 12;

/// How many of `viewers` faces to draw in a row with room for `fit`, and
/// the "+N" after them: when they don't all fit, the "+N" takes the last place.
pub fn spectator_faces(viewers: usize, fit: usize) -> (usize, usize) {
    let fit = fit.min(SPECTATOR_FACES);
    if viewers <= fit {
        (viewers, 0)
    } else {
        let shown = fit.saturating_sub(1);
        (shown, viewers - shown)
    }
}

/// The macOS UI theme's Dock on its own: the server list magnifies under
/// the pointer whatever the UI theme. RustCord's own, no Vencord plugin.
pub struct Dock;

impl Plugin for Dock {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: DOCK_ID,
            name: DOCK_ID,
            description: "Magnifies the server list under the pointer like macOS's Dock, in any UI theme. The macOS UI theme has it on already.",
            authors: &["RustCord"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::Appearance,
        }
    }
}

/// A call's length for CallTimer, as a stopwatch or in words.
pub fn call_time(secs: u64, words: bool) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (words, h) {
        (true, 0) if m == 0 => format!("{s}s"),
        (true, 0) => format!("{m}m {s}s"),
        (true, _) => format!("{h}h {m}m {s}s"),
        (false, 0) => format!("{m}:{s:02}"),
        (false, _) => format!("{h}:{m:02}:{s:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_me_your_name_picks_the_names_like_vencord() {
        assert_eq!(shown_names("user-nick", "Boss", "deadlyskull"), ("deadlyskull".into(), Some("Boss".into())));
        assert_eq!(shown_names("nick-user", "Boss", "deadlyskull"), ("Boss".into(), Some("deadlyskull".into())));
        assert_eq!(shown_names("user", "Boss", "deadlyskull"), ("deadlyskull".into(), None));
        assert_eq!(shown_names("user-nick", "Deadlyskull", "deadlyskull"), ("Deadlyskull".into(), None), "the same name shows once");
    }

    #[test]
    fn the_call_timer_reads_as_a_stopwatch_or_in_words() {
        assert_eq!(call_time(65, false), "1:05");
        assert_eq!(call_time(3723, false), "1:02:03");
        assert_eq!(call_time(42, true), "42s");
        assert_eq!(call_time(3723, true), "1h 2m 3s");
    }

    #[test]
    fn volume_booster_raises_the_top_in_equicords_steps() {
        assert_eq!(boosted_volume_max(2.0), 400.0);
        assert_eq!(boosted_volume_max(2.3), 500.0, "sticks to the half markers");
        assert_eq!(boosted_volume_max(9.0), 1000.0);
        assert_eq!(boosted_volume_max(0.0), 200.0);
        assert_eq!(boosted_volume_max(f64::NAN), 400.0);
    }

    #[test]
    fn whos_watching_shows_the_faces_that_fit_then_the_rest_as_a_count() {
        assert_eq!(spectator_faces(0, 8), (0, 0));
        assert_eq!(spectator_faces(8, 8), (8, 0), "all fit: no count");
        assert_eq!(spectator_faces(9, 8), (7, 2), "the count takes the last place");
        assert_eq!(spectator_faces(30, 40), (11, 19), "never more than twelve places");
        assert_eq!(spectator_faces(3, 0), (0, 3));
    }
}
