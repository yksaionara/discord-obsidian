//! Native Rencord implementation of BetterRoleDot.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub const ID: &str = "BetterRoleDot";

pub struct BetterRoleDot;

impl Plugin for BetterRoleDot {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Copy role colours and optionally show both dots and coloured names.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Appearance,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("bothStyles", "Both styles", "Show coloured names and role dots together.", false),
            SettingDef::bool("copyRoleColorInProfilePopout", "Copy profile role colour", "Click a role dot in a profile to copy its hex colour.", false),
        ]
    }
}

pub fn hex_colour(colour: u32) -> String {
    format!("#{:06X}", colour & 0xFFFFFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats_rgb() {
        assert_eq!(hex_colour(0x12), "#000012");
        assert_eq!(hex_colour(0xabcdef), "#ABCDEF");
    }
}
