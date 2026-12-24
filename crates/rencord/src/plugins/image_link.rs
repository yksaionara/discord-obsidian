//! Native Rencord port: ImageLink.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "ImageLink";

pub struct ImageLink;

impl Plugin for ImageLink {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Keep standalone image and GIF links visible above their previews.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Media,
        }
    }
}
