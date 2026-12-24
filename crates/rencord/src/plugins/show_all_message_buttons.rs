//! Native Rencord port: ShowAllMessageButtons.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "ShowAllMessageButtons";

pub struct ShowAllMessageButtons;

impl Plugin for ShowAllMessageButtons {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Expand the message hover toolbar without holding Shift, keeping the More menu.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Chat,
        }
    }
}
