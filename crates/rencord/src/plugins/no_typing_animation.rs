//! Native Rencord implementation of NoTypingAnimation.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "NoTypingAnimation";

pub struct NoTypingAnimation;

impl Plugin for NoTypingAnimation {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Keep typing indicator dots still without disabling typing indicators.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Appearance,
        }
    }
}
