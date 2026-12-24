//! Native Rencord implementation of CopyUserURLs.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "CopyUserURLs";

pub struct CopyUserURLs;

impl Plugin for CopyUserURLs {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Copy a user profile link from their context menu.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::FriendsAndProfiles,
        }
    }
}

pub fn profile_url(user: discord::model::Id) -> String {
    format!("https://discord.com/users/{user}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_url_uses_user_id() {
        assert_eq!(profile_url(discord::model::Id(42)), "https://discord.com/users/42");
    }
}
