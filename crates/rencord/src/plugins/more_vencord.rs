//! More Vencord plugins the client does the work for (see
//! [`super::ui_plugins`] for the pattern): RustCord looks each up by its
//! `*_ID`; the switch, the settings and the small rules live here.

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};

pub const IRC_COLORS_ID: &str = "IrcColors";
pub const MESSAGE_CLICK_ACTIONS_ID: &str = "MessageClickActions";
pub const REVEAL_ALL_SPOILERS_ID: &str = "RevealAllSpoilers";
pub const USER_VOICE_SHOW_ID: &str = "UserVoiceShow";
pub const VC_NARRATOR_ID: &str = "VcNarrator";
pub const CUSTOM_IDLE_ID: &str = "CustomIdle";
pub const GIF_PASTE_ID: &str = "GifPaste";
pub const QUICK_REPLY_ID: &str = "QuickReply";
pub const BLUR_NSFW_ID: &str = "BlurNSFW";
pub const ROLE_COLOR_EVERYWHERE_ID: &str = "RoleColorEverywhere";
pub const FAVORITE_EMOJI_FIRST_ID: &str = "FavoriteEmojiFirst";
pub const SORT_FRIEND_REQUESTS_ID: &str = "SortFriendRequests";

fn meta(id: &'static str, category: Category, description: &'static str) -> PluginMeta {
    PluginMeta { id, name: id, description, authors: &["RustCord"], vencord_equivalent: Some(id), default_enabled: false, category }
}

/// Vencord's IrcColors: every name in a colour of its own, as in IRC clients.
pub struct IrcColors;

impl Plugin for IrcColors {
    fn meta(&self) -> PluginMeta {
        meta(IRC_COLORS_ID, Category::Appearance, "Gives everyone's name in chat a colour of its own, always the same one, as IRC clients do.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::number("lightness", "Lightness", "How light the colours are, in percent.", 70.0, 0.0, 100.0),
            SettingDef::bool("memberListColors", "In the member list too", "Colour the names in the member list as well.", true),
            SettingDef::bool("applyColorOnlyToUsersWithoutColor", "Only people without a role colour", "Names with a role colour keep it.", false),
            SettingDef::bool("applyColorOnlyInDms", "Only in DMs", "Leave the names in servers alone.", false),
        ]
    }
}

/// The colour IrcColors gives the account `id`, or None where its settings
/// leave the name alone. `coloured`: it has a role colour.
pub fn irc_color(settings: &PluginSettings, id: u64, coloured: bool, dm: bool, member_list: bool) -> Option<[u8; 3]> {
    if (member_list && !settings.bool("memberListColors")) || (coloured && settings.bool("applyColorOnlyToUsersWithoutColor")) || (!dm && settings.bool("applyColorOnlyInDms")) {
        return None;
    }
    // (IDs made one after the other are close together: mixed first.)
    let mut mixed = id.wrapping_add(0x9e37_79b9_7f4a_7c15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^= mixed >> 31;
    Some(hue((mixed % 360) as f64, (settings.number("lightness") / 100.0).clamp(0.0, 1.0)))
}

/// CSS `hsl(hue, 100%, lightness)`.
fn hue(hue: f64, lightness: f64) -> [u8; 3] {
    let spread = lightness.min(1.0 - lightness);
    [0.0, 8.0, 4.0].map(|n: f64| {
        let k = (n + hue / 30.0) % 12.0;
        let level = lightness - spread * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
        (level * 255.0).round() as u8
    })
}

/// Vencord's MessageClickActions.
pub struct MessageClickActions;

impl Plugin for MessageClickActions {
    fn meta(&self) -> PluginMeta {
        meta(MESSAGE_CLICK_ACTIONS_ID, Category::Chat, "Double-click a message to reply to it, or to edit it when it's yours. Hold Backspace and click one to delete it.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("enableDoubleClickToReply", "Double click replies", "Double-click someone's message to reply to it.", true),
            SettingDef::bool("enableDoubleClickToEdit", "Double click edits", "Double-click your own message to edit it.", true),
            SettingDef::bool("enableDeleteOnClick", "Backspace and click deletes", "Hold Backspace and click a message to delete it. It isn't asked first.", true),
            SettingDef::bool("requireModifier", "Only with Ctrl or Shift", "Double clicks do nothing unless Ctrl or Shift is held.", false),
        ]
    }
}

/// What a click on a message does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Reply,
    Edit,
    Delete,
}

/// `double`: the click was the second of a double click; `deletable`: you may
/// delete the message.
pub fn click(settings: &PluginSettings, mine: bool, deletable: bool, double: bool, backspace: bool, modifier: bool) -> Option<Click> {
    if backspace {
        return (deletable && settings.bool("enableDeleteOnClick")).then_some(Click::Delete);
    }
    if !double || (settings.bool("requireModifier") && !modifier) {
        return None;
    }
    if mine && settings.bool("enableDoubleClickToEdit") {
        return Some(Click::Edit);
    }
    settings.bool("enableDoubleClickToReply").then_some(Click::Reply)
}

/// Vencord's RevealAllSpoilers.
pub struct RevealAllSpoilers;

impl Plugin for RevealAllSpoilers {
    fn meta(&self) -> PluginMeta {
        meta(REVEAL_ALL_SPOILERS_ID, Category::Chat, "Ctrl-click a spoiler to open every spoiler in its message, or Ctrl + Shift-click one to open all of them in the chat.")
    }
}

/// Vencord's UserVoiceShow.
pub struct UserVoiceShow;

impl Plugin for UserVoiceShow {
    fn meta(&self) -> PluginMeta {
        meta(USER_VOICE_SHOW_ID, Category::VoiceAndVideo, "A speaker beside the names of people who are in a voice channel you can see; the channel is in its tooltip.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("showInMemberList", "Member list", "Show it in the member list.", true),
            SettingDef::bool("showInDms", "Direct messages", "Show it in the list of direct messages.", true),
        ]
    }
}

/// Vencord's VcNarrator.
pub struct VcNarrator;

impl Plugin for VcNarrator {
    fn meta(&self) -> PluginMeta {
        meta(VC_NARRATOR_ID, Category::VoiceAndVideo, "Says aloud who joins and who leaves the voice channel you're in, with your system's voice. Only you hear it.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::text_with_default("joinMessage", "When someone joins", "{user} is their name. Leave it empty to say nothing.", "{user} joined", "{user} joined", false),
            SettingDef::text_with_default("leaveMessage", "When someone leaves", "{user} is their name. Leave it empty to say nothing.", "{user} left", "{user} left", false),
            SettingDef::number("volume", "Volume", "How loud it speaks, in percent.", 100.0, 0.0, 100.0),
        ]
    }
}

/// The line VcNarrator says for `name`: None for none. Emoji and ornaments in
/// a name aren't read out.
pub fn narration(template: &str, name: &str) -> Option<String> {
    if template.trim().is_empty() {
        return None;
    }
    let plain: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '\'' | '.' | '-') { c } else { ' ' }).collect();
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(template.replace("{user}", if plain.is_empty() { "Someone" } else { &plain }))
}

/// Vencord's CustomIdle.
pub struct CustomIdle;

impl Plugin for CustomIdle {
    fn meta(&self) -> PluginMeta {
        meta(CUSTOM_IDLE_ID, Category::FriendsAndProfiles, "Choose how long it takes until your status turns to Idle by itself, or turn that off.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::number("idleTimeout", "Minutes until Idle", "Discord waits 10 minutes. 0 never turns it to Idle.", 10.0, 0.0, 60.0)]
    }
}

/// Vencord's GifPaste.
pub struct GifPaste;

impl Plugin for GifPaste {
    fn meta(&self) -> PluginMeta {
        meta(GIF_PASTE_ID, Category::Chat, "Picking a GIF puts its link in the message box instead of sending it straight away.")
    }
}

/// Vencord's QuickReply.
pub struct QuickReply;

impl Plugin for QuickReply {
    fn meta(&self) -> PluginMeta {
        meta(QUICK_REPLY_ID, Category::Chat, "Ctrl + Up in the message box replies to the newest message, and to the one above it with each press; Ctrl + Down goes back.")
    }
}

/// Vencord's BlurNSFW.
pub struct BlurNsfw;

impl Plugin for BlurNsfw {
    fn meta(&self) -> PluginMeta {
        meta(BLUR_NSFW_ID, Category::Media, "Pictures in age-restricted channels are blurred until you point at them.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::bool("blurAllChannels", "In every channel", "Blur the pictures in all channels, not only the age-restricted ones.", false)]
    }
}

/// Vencord's RoleColorEverywhere.
pub struct RoleColorEverywhere;

impl Plugin for RoleColorEverywhere {
    fn meta(&self) -> PluginMeta {
        meta(ROLE_COLOR_EVERYWHERE_ID, Category::Appearance, "Role colours for mentions in chat and for the people in voice channels too.")
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("chatMentions", "Mentions", "Mentions of people take their role colour.", true),
            SettingDef::bool("voiceUsers", "Voice channels", "The people listed under a voice channel take theirs.", true),
        ]
    }
}

/// Vencord's FavoriteEmojiFirst.
pub struct FavoriteEmojiFirst;

impl Plugin for FavoriteEmojiFirst {
    fn meta(&self) -> PluginMeta {
        meta(FAVORITE_EMOJI_FIRST_ID, Category::Chat, "Your favourite emoji come first in the list that opens when you type a colon.")
    }
}

/// Vencord's SortFriendRequests.
pub struct SortFriendRequests;

impl Plugin for SortFriendRequests {
    fn meta(&self) -> PluginMeta {
        meta(SORT_FRIEND_REQUESTS_ID, Category::FriendsAndProfiles, "Friend requests are sorted by when they came, the newest first.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SettingValue;

    fn settings(of: &dyn Plugin) -> PluginSettings {
        PluginSettings::new(of.settings(), Default::default())
    }

    #[test]
    fn irc_colours_stay_the_same_and_follow_the_settings() {
        let mut s = settings(&IrcColors);
        let one = irc_color(&s, 1_578_413_456_925_663_434, false, false, false);
        assert!(one.is_some());
        assert_eq!(one, irc_color(&s, 1_578_413_456_925_663_434, true, true, true));
        assert_ne!(one, irc_color(&s, 1_578_413_456_925_663_435, false, false, false));
        s.set("memberListColors", SettingValue::Bool(false));
        assert_eq!(irc_color(&s, 1, false, false, true), None);
        s.set("applyColorOnlyToUsersWithoutColor", SettingValue::Bool(true));
        assert_eq!(irc_color(&s, 1, true, false, false), None);
        s.set("applyColorOnlyInDms", SettingValue::Bool(true));
        assert_eq!(irc_color(&s, 1, false, false, false), None);
        assert!(irc_color(&s, 1, false, true, false).is_some());
    }

    #[test]
    fn hues_are_css_ones() {
        assert_eq!(hue(0.0, 0.5), [255, 0, 0]);
        assert_eq!(hue(120.0, 0.5), [0, 255, 0]);
        assert_eq!(hue(240.0, 0.5), [0, 0, 255]);
        assert_eq!(hue(60.0, 1.0), [255, 255, 255]);
        assert_eq!(hue(200.0, 0.7), [102, 204, 255]);
    }

    #[test]
    fn clicks_do_what_the_settings_say() {
        let mut s = settings(&MessageClickActions);
        assert_eq!(click(&s, false, false, true, false, false), Some(Click::Reply));
        assert_eq!(click(&s, true, true, true, false, false), Some(Click::Edit));
        assert_eq!(click(&s, true, true, false, false, false), None, "one click");
        assert_eq!(click(&s, true, true, false, true, false), Some(Click::Delete));
        assert_eq!(click(&s, false, false, true, true, false), None, "someone else's");
        s.set("requireModifier", SettingValue::Bool(true));
        assert_eq!(click(&s, false, false, true, false, false), None);
        assert_eq!(click(&s, false, false, true, false, true), Some(Click::Reply));
        s.set("enableDoubleClickToEdit", SettingValue::Bool(false));
        assert_eq!(click(&s, true, true, true, false, true), Some(Click::Reply));
    }

    #[test]
    fn names_are_read_without_their_ornaments() {
        assert_eq!(narration("{user} joined", "✨ Corro ✨").as_deref(), Some("Corro joined"));
        assert_eq!(narration("{user} left", "🦀🦀").as_deref(), Some("Someone left"));
        assert_eq!(narration("  ", "Corro"), None);
    }
}
