//! Native Rencord port: NoMosaic.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "NoMosaic";

pub struct NoMosaic;

impl Plugin for NoMosaic {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Show multiple image and video attachments separately instead of as a mosaic.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Media,
        }
    }
}
