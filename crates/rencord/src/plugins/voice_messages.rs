//! Port of Vencord's VoiceMessages: send voice messages, as Discord's mobile apps do. A
//! microphone button sits in the message box beside the emoji picker; hold it to record,
//! let go to send, drag away (or press Escape) to cancel.
//!
//! Vencord's version records in a dialog opened from the upload button's menu. RustCord's
//! follows Discord's mobile apps instead (hold to record, release to send) and does the
//! work in the client: the recording in `voice::VoiceMessageRecorder`, the button and the
//! recording strip in `ui::voice_message`, the sending in `voice_message.rs`. Everyone sees
//! an ordinary voice message: the same file, flag and waveform Discord's apps send.

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "VoiceMessages";

pub struct VoiceMessages;

impl Plugin for VoiceMessages {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "VoiceMessages",
            description: "Allows you to send voice messages like on mobile. Hold the microphone button in the message box to record, release to send, drag away or press Escape to cancel.",
            authors: &["RustCord"],
            vencord_equivalent: Some("VoiceMessages"),
            default_enabled: false,
            category: Category::VoiceAndVideo,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_until_switched_on() {
        let meta = VoiceMessages.meta();
        assert_eq!(meta.id, "VoiceMessages");
        assert_eq!(meta.vencord_equivalent, Some("VoiceMessages"));
        assert!(!meta.default_enabled, "it records your microphone: opt in only");
        assert!(crate::plugins::builtin().iter().any(|p| p.meta().id == ID), "registered");
    }
}
