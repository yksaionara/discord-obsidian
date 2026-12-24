//! Native Rencord implementation of NoServerEmojis.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub const ID: &str = "NoServerEmojis";

pub struct NoServerEmojis;

impl Plugin for NoServerEmojis {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Choose which server emoji appear in autocomplete.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("shownEmojis", "Show emoji", "Which custom emoji appear in autocomplete.", "onlyUnicode",
            &[("onlyUnicode", "Unicode only"), ("currentServer", "Unicode and current server"), ("all", "All emoji")])]
    }
}

pub fn allows_server(mode: &str, current: Option<discord::model::Id>, server: discord::model::Id) -> bool {
    match mode {
        "onlyUnicode" => false,
        "currentServer" => current == Some(server),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use discord::model::Id;
    #[test]
    fn filters_server_emoji() {
        assert!(!allows_server("onlyUnicode", Some(Id(1)), Id(1)));
        assert!(allows_server("currentServer", Some(Id(1)), Id(1)));
        assert!(!allows_server("currentServer", Some(Id(1)), Id(2)));
        assert!(!allows_server("currentServer", None, Id(1)));
        assert!(allows_server("all", None, Id(2)));
    }
}
