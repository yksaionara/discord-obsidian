//! ServerDetails, after the BetterDiscord plugin by DevilBro: more about a
//! server in its server-list tooltip. RustCord draws it from what Discord
//! already sent; nothing is fetched.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "ServerDetails";

pub struct ServerDetails;

impl Plugin for ServerDetails {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "ServerDetails",
            description: "Adds a server's owner, its age, when you joined, and its channels, roles, boosts and language to its tooltip in the server list.",
            authors: &["RustCord", "EpicSkydex"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::ServersAndChannels,
        }
    }
}
