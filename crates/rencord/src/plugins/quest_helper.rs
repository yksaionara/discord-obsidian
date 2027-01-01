//! QuestHelper: "Watch All" on the Quests page plays every video quest, one
//! after the other, and finished quests are claimed by themselves. The
//! playing, telling Discord and claiming are the client's (its Quests page
//! does the same by hand); this plugin only switches them on.
//!
//! It fakes nothing: a video counts while it really plays in front of you,
//! and a quest to play or stream a game is played for real, with Discord's
//! desktop app. Discord takes Quests, or the account, away from who fakes
//! them.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub const ID: &str = "QuestHelper";
/// The setting: finished quests are claimed by themselves.
pub const CLAIM: &str = "claim";

pub struct QuestHelper;

impl Plugin for QuestHelper {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Does the clicking for Quests: \"Watch All\" on the Quests page plays all your video quests one after the other, and finished quests are claimed by themselves. It fakes nothing, because Discord takes Quests away from accounts that do. Discord doesn't allow automating an account, so using this is at your own risk.",
            authors: &["RustCord"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::Utility,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::bool(CLAIM, "Claim finished quests", "After a quest's video, and when you open Quests.", true)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_you_turn_it_on() {
        let mut found = crate::plugins::builtin()
            .into_iter()
            .map(|p| p.meta())
            .filter(|m| m.id == ID);
        assert!(!found.next().expect("registered").default_enabled);
        assert!(found.next().is_none());
    }
}
