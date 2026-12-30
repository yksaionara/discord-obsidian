//! SilentMessageToggle: a bell in the message box. While it's off, your
//! messages go out silently, like starting them with Discord's "@silent":
//! they arrive without a notification sound or push.

use crate::{Category, Cx, Plugin, PluginMeta, SettingDef};
use discord::model::OutgoingMessage;

pub const ID: &str = "SilentMessageToggle";
/// Whether messages go out silently now (the bell's switch).
pub const ON: &str = "silent";
/// Back to normal messages after one silent one.
pub const ONCE: &str = "autoDisable";

pub struct SilentMessageToggle;

/// Discord's SUPPRESS_NOTIFICATIONS message flag (what "@silent" sets).
const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;

impl Plugin for SilentMessageToggle {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Adds a bell to the message box that sends your messages silently, like \"@silent\": no notification sound or push for anyone.",
            authors: &["RustCord", "MidnightKingg"],
            vencord_equivalent: Some("SilentMessageToggle"),
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            // (On at first: switching the plugin on used to be the toggle.)
            SettingDef::bool(ON, "Send messages silently", "Also the bell in the message box.", true),
            SettingDef::bool(ONCE, "Only the next message", "Goes back to normal messages after sending one silently.", false),
        ]
    }

    fn before_send(&mut self, cx: &Cx, msg: &mut OutgoingMessage) -> bool {
        if cx.settings.bool(ON) {
            msg.flags |= SUPPRESS_NOTIFICATIONS;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Plugin, PluginSettings, SettingValue};

    #[test]
    fn messages_go_out_silently() {
        let mut settings = PluginSettings::new(SilentMessageToggle.settings(), Default::default());
        let send = |settings: &PluginSettings| {
            let mut msg = OutgoingMessage { content: "hi".into(), flags: 4, ..Default::default() };
            assert!(SilentMessageToggle.before_send(&Cx { me: None, settings }, &mut msg));
            msg.flags
        };
        assert_eq!(send(&settings), 4 | SUPPRESS_NOTIFICATIONS, "other flags stay");
        settings.set(ON, SettingValue::Bool(false));
        assert_eq!(send(&settings), 4, "the bell is back on");
    }
}
