//! StaffTag, after the BetterDiscord plugin by DevilBro: a crown beside the
//! names of the people who run a server. RustCord draws it; who gets which
//! is decided here.

use crate::{Category, Plugin, PluginMeta};
use discord::model::permissions;

pub const ID: &str = "StaffTag";

pub struct StaffTag;

impl Plugin for StaffTag {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "StaffTag",
            description: "Shows a crown beside the names of a server's owner, administrators and moderators, and of a thread's or group's owner, in chat, the member list, voice channels and profiles.",
            authors: &["RustCord", "EpicSkydex"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::Appearance,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staff {
    ServerOwner,
    GroupOwner,
    /// Whoever started the thread or forum post being looked at.
    ThreadOwner,
    Administrator,
    Moderator,
}

impl Staff {
    /// What someone's permissions in a server make them.
    pub fn of_permissions(bits: u64) -> Option<Self> {
        const KICK_MEMBERS: u64 = 1 << 1;
        const BAN_MEMBERS: u64 = 1 << 2;
        const MANAGE_MESSAGES: u64 = 1 << 13;
        const MANAGE_EVENTS: u64 = 1 << 33;
        const MODERATE_MEMBERS: u64 = 1 << 40;
        const MODERATOR: u64 = KICK_MEMBERS
            | BAN_MEMBERS
            | permissions::MANAGE_CHANNELS
            | permissions::MANAGE_GUILD
            | MANAGE_MESSAGES
            | permissions::MUTE_MEMBERS
            | permissions::DEAFEN_MEMBERS
            | permissions::MOVE_MEMBERS
            | permissions::MANAGE_ROLES
            | MANAGE_EVENTS
            | permissions::MANAGE_THREADS
            | MODERATE_MEMBERS;
        if bits & permissions::ADMINISTRATOR != 0 {
            Some(Self::Administrator)
        } else {
            (bits & MODERATOR != 0).then_some(Self::Moderator)
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ServerOwner => "Server Owner",
            Self::GroupOwner => "Group Owner",
            Self::ThreadOwner => "Original Poster",
            Self::Administrator => "Administrator",
            Self::Moderator => "Moderator",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_decide_the_tag() {
        assert!(!StaffTag.meta().default_enabled);
        assert_eq!(Staff::of_permissions(0), None);
        assert_eq!(Staff::of_permissions(permissions::VIEW_CHANNEL | permissions::SEND_MESSAGES), None);
        assert_eq!(Staff::of_permissions(permissions::MANAGE_THREADS), Some(Staff::Moderator));
        assert_eq!(Staff::of_permissions(permissions::MANAGE_ROLES | permissions::ADMINISTRATOR), Some(Staff::Administrator));
    }
}
