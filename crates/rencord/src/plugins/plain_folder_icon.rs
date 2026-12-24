//! Native Rencord implementation of PlainFolderIcon.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "PlainFolderIcon";

pub struct PlainFolderIcon;

impl Plugin for PlainFolderIcon {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Use a plain folder icon instead of miniature server icons.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Appearance,
        }
    }
}
