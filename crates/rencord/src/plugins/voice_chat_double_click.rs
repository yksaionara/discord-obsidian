//! Port of Vencord's VoiceChatDoubleClick: a voice channel in the channel
//! list is joined with a double click, so a stray click doesn't connect you.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "VoiceChatDoubleClick";

pub struct VoiceChatDoubleClick;

impl Plugin for VoiceChatDoubleClick {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "VoiceChatDoubleClick",
            description: "Join voice channels in the channel list with a double click instead of a single one.",
            authors: &["RustCord", "EpicSkydex"],
            vencord_equivalent: Some("VoiceChatDoubleClick"),
            default_enabled: false,
            category: Category::VoiceAndVideo,
        }
    }
}

/// How far apart (in seconds) two clicks may be, as Windows has it. (egui's
/// own double click allows 0.3.)
const DOUBLE_CLICK: f64 = 0.5;

/// Whether a click at `now` (seconds) is the second one, after a first at `last`.
pub fn is_second(last: Option<f64>, now: f64) -> bool {
    last.is_some_and(|at| now - at <= DOUBLE_CLICK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_clicks_close_together_count() {
        assert!(!VoiceChatDoubleClick.meta().default_enabled);
        assert!(!is_second(None, 10.0));
        assert!(is_second(Some(10.0), 10.5));
        assert!(!is_second(Some(10.0), 10.6));
    }
}
