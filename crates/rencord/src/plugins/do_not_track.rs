//! DoNotTrack, after the BetterDiscord plugin by Zerebos. RustCord has no
//! telemetry to block; what is left is looking at the programs you run and
//! telling others about it, and this switches all of that off at once.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "DoNotTrack";

pub struct DoNotTrack;

impl Plugin for DoNotTrack {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "DoNotTrack",
            description: "One switch for no activity at all: Discord Obsidian doesn't look for games, take their Rich Presence, share what you play or listen to, or use the Discord Obsidian badge. Automatic Streamer Mode needs game detection, so it pauses too. The game overlay, if you turned it on, still knows which game is in front.",
            authors: &["RustCord", "EpicSkydex"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::PrivacyAndSafety,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_unless_switched_on() {
        let meta = DoNotTrack.meta();
        assert_eq!(meta.id, ID);
        assert!(!meta.default_enabled);
        assert!(crate::Rencord::load(None).enabled(ID).is_none());
    }
}
