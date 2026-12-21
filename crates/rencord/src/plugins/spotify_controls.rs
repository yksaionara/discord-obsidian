//! Vencord's SpotifyControls: a Spotify player above the account panel. The
//! player itself is the app's (it talks to Spotify through Discord's
//! Spotify connection); this plugin only switches it on and off.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "SpotifyControls";

pub struct SpotifyControls;

impl Plugin for SpotifyControls {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "SpotifyControls",
            description: "Adds a Spotify player above the account panel: play and pause, next and previous, shuffle, repeat, \
                          the seek bar, volume and your playlists. The music still plays in Spotify. Needs Spotify connected \
                          to your Discord account (Settings → Connections) and Spotify Premium, which Spotify requires for \
                          being controlled from other apps.",
            authors: &["RustCord"],
            vencord_equivalent: Some("SpotifyControls"),
            default_enabled: false,
            category: Category::Media,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_matches_spec() {
        let meta = SpotifyControls.meta();
        assert_eq!(meta.id, ID);
        assert_eq!(meta.vencord_equivalent, Some("SpotifyControls"));
        assert!(!meta.default_enabled);
    }
}
