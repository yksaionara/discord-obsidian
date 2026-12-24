//! Native Rencord port of StreamerModeOnStream.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "StreamerModeOnStream";

pub struct StreamerModeOnStream;

impl Plugin for StreamerModeOnStream {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Automatically enable Streamer Mode while sharing your own screen in a Discord call.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::PrivacyAndSafety,
        }
    }
}
