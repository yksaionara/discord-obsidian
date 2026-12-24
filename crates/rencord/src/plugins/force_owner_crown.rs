//! Native Rencord implementation of ForceOwnerCrown.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "ForceOwnerCrown";

pub struct ForceOwnerCrown;

/// Only mark the actual owner from the cached guild, not administrators.
pub fn is_owner(owner: Option<discord::model::Id>, user: discord::model::Id) -> bool {
    user.0 != 0 && owner == Some(user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use discord::model::Id;

    #[test]
    fn actual_owner_only() {
        assert!(is_owner(Some(Id(42)), Id(42)));
        assert!(!is_owner(Some(Id(42)), Id(43)));
        assert!(!is_owner(None, Id(42)));
        assert!(!is_owner(Some(Id(0)), Id(0)));
    }
}

impl Plugin for ForceOwnerCrown {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Show the actual server owner crown in chat, member lists and profiles, independently of StaffTag.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::ServersAndChannels,
        }
    }
}
