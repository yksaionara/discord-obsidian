//! Native Rencord implementation of AlwaysExpandRoles.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "AlwaysExpandRoles";

pub struct AlwaysExpandRoles;

impl Plugin for AlwaysExpandRoles {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Show all roles in profile popouts without expanding the list.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::FriendsAndProfiles,
        }
    }
}
