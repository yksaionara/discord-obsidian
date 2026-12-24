//! Native Rencord implementation of CopyEmojiMarkdown.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub const ID: &str = "CopyEmojiMarkdown";

pub struct CopyEmojiMarkdown;

impl Plugin for CopyEmojiMarkdown {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Copy the markup of custom emoji from the emoji picker.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Media,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::bool("copyUnicode", "Copy Unicode", "Copy the Unicode character instead of its name.", true)]
    }
}

pub fn custom(name: &str, id: discord::model::Id, animated: bool) -> String {
    let kind = if animated { "a" } else { "" };
    format!("<{kind}:{name}:{id}>")
}

pub fn standard(name: &str, emoji: &str, unicode: bool) -> String {
    if unicode { emoji.to_owned() } else { format!(":{name}:") }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emoji_markup() {
        assert_eq!(custom("wave", discord::model::Id(42), false), "<:wave:42>");
        assert_eq!(custom("wave", discord::model::Id(42), true), "<a:wave:42>");
        assert_eq!(standard("wave", "👋", false), ":wave:");
        assert_eq!(standard("wave", "👋", true), "👋");
    }
}
