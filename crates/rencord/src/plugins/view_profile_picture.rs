//! ViewProfilePicture, after the BetterDiscord plugin by Skamt: buttons in a
//! profile's banner that open the avatar and the banner at full size.
//! RustCord draws them.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "ViewProfilePicture";

pub struct ViewProfilePicture;

impl Plugin for ViewProfilePicture {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "ViewProfilePicture",
            description: "Adds buttons to profiles that open the avatar and the banner at full size.",
            authors: &["RustCord", "EpicSkydex"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::FriendsAndProfiles,
        }
    }
}
