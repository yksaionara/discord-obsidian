//! Native Rencord port of OnePingPerDM.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub const ID: &str = "OnePingPerDM";

pub struct OnePingPerDM;

impl Plugin for OnePingPerDM {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Play only one notification sound per unread DM or group DM, with optional mention exceptions.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::select("channelToAffect", "Affected conversations", "Choose which DMs have limited notification sounds.", "both_dms", &[
                ("both_dms", "Both"), ("user_dm", "User DMs"), ("group_dm", "Group DMs"),
            ]),
            SettingDef::bool("allowMentions", "Allow direct mentions", "Don't silence a message that directly mentions you.", false),
            SettingDef::bool("allowEveryone", "Allow everyone mentions", "Don't silence @everyone or @here in group DMs.", false),
        ]
    }
}

/// Called before the incoming message updates the read state.
pub fn suppress(kind: u8, was_unread: bool, direct: bool, everyone: bool, settings: &crate::PluginSettings) -> bool {
    use discord::model::channel_kind::{DM, GROUP_DM};
    if !was_unread || !matches!(kind, DM | GROUP_DM) { return false; }
    let scope = settings.text("channelToAffect");
    if (scope == "user_dm" && kind != DM) || (scope == "group_dm" && kind != GROUP_DM) { return false; }
    if direct && settings.bool("allowMentions") { return false; }
    if kind == GROUP_DM && everyone && settings.bool("allowEveryone") { return false; }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PluginSettings, SettingValue};
    use discord::model::channel_kind::{DM, GROUP_DM, GUILD_TEXT};

    #[test]
    fn first_message_and_other_channels_pass() {
        let s = PluginSettings::new(OnePingPerDM.settings(), Default::default());
        assert!(!suppress(DM, false, false, false, &s));
        assert!(suppress(DM, true, false, false, &s));
        assert!(suppress(GROUP_DM, true, false, false, &s));
        assert!(!suppress(GUILD_TEXT, true, false, false, &s));
    }

    #[test]
    fn scope_and_mentions() {
        let s = PluginSettings::new(OnePingPerDM.settings(), [
            ("channelToAffect".into(), SettingValue::Text("group_dm".into())),
            ("allowMentions".into(), SettingValue::Bool(true)),
            ("allowEveryone".into(), SettingValue::Bool(true)),
        ].into_iter().collect());
        assert!(!suppress(DM, true, false, false, &s));
        assert!(suppress(GROUP_DM, true, false, false, &s));
        assert!(!suppress(GROUP_DM, true, true, false, &s));
        assert!(!suppress(GROUP_DM, true, false, true, &s));
    }
}
