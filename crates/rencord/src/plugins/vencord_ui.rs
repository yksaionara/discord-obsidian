//! More Vencord plugins drawn by the client itself (see [`super::ui_plugins`]
//! for the pattern): RustCord looks each up by its `*_ID`; the switch, the
//! settings and the small rules live here.

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};

pub const CHARACTER_COUNTER_ID: &str = "CharacterCounter";
pub const COPY_FILE_CONTENTS_ID: &str = "CopyFileContents";
pub const FRIENDS_SINCE_ID: &str = "FriendsSince";
pub const IMAGE_FILENAME_ID: &str = "ImageFilename";
pub const RELATIONSHIP_NOTIFIER_ID: &str = "RelationshipNotifier";
pub const REPLY_TIMESTAMP_ID: &str = "ReplyTimestamp";
pub const SERVER_LIST_INDICATORS_ID: &str = "ServerListIndicators";
pub const SHOW_TIMEOUT_DURATION_ID: &str = "ShowTimeoutDuration";

fn meta(id: &'static str, category: Category, description: &'static str) -> PluginMeta {
    PluginMeta { id, name: id, description, authors: &["RustCord", "EpicSkydex"], vencord_equivalent: Some(id), default_enabled: false, category }
}

pub struct CharacterCounter;

impl Plugin for CharacterCounter {
    fn meta(&self) -> PluginMeta {
        meta(CHARACTER_COUNTER_ID, Category::Chat, "Shows how many characters your message has, and how many Discord allows, above the message box.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::bool("colorEffects", "Colour effects", "Turn the counter yellow, orange and red as you get close to the limit.", true)]
    }
}

/// How close a message is to the limit (Vencord's steps: 50, 75 and 90 %).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Low,
    Half,
    High,
    Full,
}

pub fn fill(len: usize, limit: usize) -> Fill {
    match len * 100 / limit.max(1) {
        0..=49 => Fill::Low,
        50..=74 => Fill::Half,
        75..=89 => Fill::High,
        _ => Fill::Full,
    }
}

pub struct CopyFileContents;

impl Plugin for CopyFileContents {
    fn meta(&self) -> PluginMeta {
        meta(COPY_FILE_CONTENTS_ID, Category::Utility, "Adds a button to text file previews that copies the file's contents (the first 50 KB of a bigger file).")
    }
}

pub struct FriendsSince;

impl Plugin for FriendsSince {
    fn meta(&self) -> PluginMeta {
        meta(FRIENDS_SINCE_ID, Category::FriendsAndProfiles, "Shows when you became friends in a friend's small profile and beside their DM, not only in the full profile.")
    }
}

pub struct ImageFilename;

impl Plugin for ImageFilename {
    fn meta(&self) -> PluginMeta {
        meta(IMAGE_FILENAME_ID, Category::Media, "Shows a picture's file name when you hover over it.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::bool("showFullUrl", "Show the full address", "Show the picture's whole address instead of its file name.", false)]
    }
}

pub struct RelationshipNotifier;

impl Plugin for RelationshipNotifier {
    fn meta(&self) -> PluginMeta {
        meta(RELATIONSHIP_NOTIFIER_ID, Category::FriendsAndProfiles, "Tells you when a friend, a group or a server is gone from your account.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("offlineRemovals", "Changes while you were away", "Also tell you at start what went since Discord Obsidian last ran. Changes you made in another client count too.", true),
            SettingDef::bool("friends", "Friends", "Tell you when someone is no longer your friend.", true),
            SettingDef::bool("friendRequestCancels", "Friend requests", "Tell you when someone takes back a friend request.", true),
            SettingDef::bool("servers", "Servers", "Tell you when you are no longer in a server.", true),
            SettingDef::bool("groups", "Groups", "Tell you when you are no longer in a group.", true),
        ]
    }
}

pub struct ReplyTimestamp;

impl Plugin for ReplyTimestamp {
    fn meta(&self) -> PluginMeta {
        meta(REPLY_TIMESTAMP_ID, Category::Chat, "Shows when the message someone replied to was sent, in the line above the reply.")
    }
}

pub struct ServerListIndicators;

impl Plugin for ServerListIndicators {
    fn meta(&self) -> PluginMeta {
        meta(SERVER_LIST_INDICATORS_ID, Category::Appearance, "Shows how many friends are online, or how many servers you are in, under Home in the server list.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select(
            "mode",
            "Show",
            "What to count.",
            "friends",
            &[("friends", "Online friends"), ("servers", "Servers"), ("both", "Online friends and servers")],
        )]
    }
}

/// (friends, servers): which counts ServerListIndicators shows.
pub fn indicators(settings: &PluginSettings) -> (bool, bool) {
    match settings.text("mode").as_str() {
        "servers" => (false, true),
        "both" => (true, true),
        _ => (true, false),
    }
}

pub struct ShowTimeoutDuration;

impl Plugin for ShowTimeoutDuration {
    fn meta(&self) -> PluginMeta {
        meta(SHOW_TIMEOUT_DURATION_ID, Category::ServersAndChannels, "Marks people in a timeout in chat, with how long it still lasts.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("displayStyle", "Show the time", "Where the remaining time is.", "inline", &[("inline", "Beside the name"), ("tooltip", "On hover only")])]
    }
}

/// A timeout's remaining time: "6d 23h", "1h 5m", "4m 10s", "9s".
pub fn time_left(secs: i64) -> String {
    let s = secs.max(0);
    let (d, h, m) = (s / 86_400, s / 3600 % 24, s / 60 % 60);
    match (d, h, m) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{m}m {}s", s % 60),
        (0, _, _) => format!("{h}h {m}m"),
        _ => format!("{d}d {h}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Rencord, SettingValue};

    const IDS: [&str; 8] = [
        CHARACTER_COUNTER_ID,
        COPY_FILE_CONTENTS_ID,
        FRIENDS_SINCE_ID,
        IMAGE_FILENAME_ID,
        RELATIONSHIP_NOTIFIER_ID,
        REPLY_TIMESTAMP_ID,
        SERVER_LIST_INDICATORS_ID,
        SHOW_TIMEOUT_DURATION_ID,
    ];

    #[test]
    fn every_port_is_registered_once_and_starts_switched_off() {
        let mut r = Rencord::load(None);
        for id in IDS {
            let found: Vec<usize> = r.entries().iter().enumerate().filter(|(_, e)| e.meta.id == id).map(|(i, _)| i).collect();
            assert_eq!(found.len(), 1, "{id}");
            assert!(r.enabled(id).is_none(), "{id}");
            r.set_enabled(found[0], true);
            assert!(r.enabled(id).is_some(), "{id}");
        }
    }

    #[test]
    fn the_counter_changes_colour_near_the_limit() {
        assert_eq!(fill(0, 2000), Fill::Low);
        assert_eq!(fill(999, 2000), Fill::Low);
        assert_eq!(fill(1000, 2000), Fill::Half);
        assert_eq!(fill(1500, 2000), Fill::High);
        assert_eq!(fill(1800, 2000), Fill::Full);
        assert_eq!(fill(5000, 2000), Fill::Full);
    }

    #[test]
    fn a_timeout_reads_in_its_two_largest_units() {
        assert_eq!(time_left(-5), "0s");
        assert_eq!(time_left(9), "9s");
        assert_eq!(time_left(250), "4m 10s");
        assert_eq!(time_left(3900), "1h 5m");
        assert_eq!(time_left(7 * 86_400 - 1), "6d 23h");
    }

    #[test]
    fn the_indicators_follow_their_setting() {
        let mut s = PluginSettings::new(ServerListIndicators.settings(), Default::default());
        assert_eq!(indicators(&s), (true, false));
        s.set("mode", SettingValue::Text("servers".into()));
        assert_eq!(indicators(&s), (false, true));
        s.set("mode", SettingValue::Text("both".into()));
        assert_eq!(indicators(&s), (true, true));
    }
}
