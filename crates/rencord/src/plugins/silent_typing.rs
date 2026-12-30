//! Port of Vencord's SilentTyping: stops sending typing indicators when you
//! compose messages. It can be switched on and off from the message box's
//! right-click menu, or with a button of its own in the box.

use crate::{Category, Cx, Plugin, PluginMeta, SettingDef};
use discord::model::Id;

pub const ID: &str = "SilentTyping";
/// Whether typing stays silent now (the menu's and the button's switch).
pub const ON: &str = "isEnabled";
/// The button in the message box.
pub const SHOW_BUTTON: &str = "showIcon";

pub struct SilentTyping;

impl Plugin for SilentTyping {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Prevents sending typing indicators so others don't see when you're typing.",
            authors: &["RustCord", "DevModee"],
            vencord_equivalent: Some("SilentTyping"),
            default_enabled: false,
            category: Category::PrivacyAndSafety,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool(ON, "Type silently", "Also in the message box's right-click menu.", true),
            SettingDef::bool(SHOW_BUTTON, "Show a button in the message box", "Switches silent typing on and off.", false),
            SettingDef::text(
                "ignoreChannels",
                "Ignored channels",
                "Channel IDs to still send typing indicators in, comma separated.",
                "123456789012345678, …",
                false,
            ),
        ]
    }

    fn typing(&mut self, cx: &Cx, channel: Id) -> bool {
        if !cx.settings.bool(ON) {
            return true;
        }
        let ch = channel.to_string();
        cx.settings.list("ignoreChannels").iter().any(|x| x == &ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PluginSettings, Rencord, SettingValue};

    fn settings() -> PluginSettings {
        PluginSettings::new(SilentTyping.settings(), Default::default())
    }

    #[test]
    fn metadata_matches_spec() {
        let meta = SilentTyping.meta();
        assert_eq!(meta.id, "SilentTyping");
        assert_eq!(meta.name, "SilentTyping");
        assert_eq!(meta.vencord_equivalent, Some("SilentTyping"));
        assert!(!meta.default_enabled);
    }

    #[test]
    fn suppresses_typing_by_default() {
        let s = settings();
        let cx = Cx { me: None, settings: &s };
        assert!(!SilentTyping.typing(&cx, Id(123456)));
    }

    #[test]
    fn typing_shows_while_switched_off() {
        let mut s = settings();
        s.set(ON, SettingValue::Bool(false));
        let cx = Cx { me: None, settings: &s };
        assert!(SilentTyping.typing(&cx, Id(123456)));
    }

    #[test]
    fn allows_typing_in_ignored_channels() {
        let mut s = settings();
        s.set("ignoreChannels", SettingValue::Text("111, 222\n333".into()));
        let cx = Cx { me: None, settings: &s };
        assert!(SilentTyping.typing(&cx, Id(111)));
        assert!(SilentTyping.typing(&cx, Id(222)));
        assert!(SilentTyping.typing(&cx, Id(333)));
        assert!(!SilentTyping.typing(&cx, Id(444)));
    }

    #[test]
    fn works_through_rencord_manager() {
        let mut r = Rencord::load(None);
        let idx = r
            .entries()
            .iter()
            .position(|e| e.meta.id == "SilentTyping")
            .expect("SilentTyping registered");
        assert!(!r.entries()[idx].enabled);
        assert!(r.typing(Id(99)));

        r.set_enabled(idx, true);
        assert!(!r.typing(Id(99)));

        r.set_setting(idx, "ignoreChannels", SettingValue::Text("99".into()));
        assert!(r.typing(Id(99)));
        assert!(!r.typing(Id(100)));
    }
}
