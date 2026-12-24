//! Native Rencord implementation of VoiceDownload.

use crate::{Category, Plugin, PluginMeta, ActionOutcome, Cx, MessageAction};

pub const ID: &str = "VoiceDownload";

pub struct VoiceDownload;

impl Plugin for VoiceDownload {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Open the audio file of a voice message in your browser.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::VoiceAndVideo,
        }
    }

    fn message_actions(&self, _: &Cx, msg: &discord::model::Message) -> Vec<MessageAction> {
        if recording(msg).is_none() { return Vec::new(); }
        vec![MessageAction { id: "open", label: "Open Voice Recording in Browser".into(), danger: false, hover_bar: None }]
    }

    fn run_message_action(&mut self, _: &Cx, action: &str, msg: &mut discord::model::Message) -> ActionOutcome {
        match (action, recording(msg)) {
            ("open", Some(link)) => ActionOutcome::OpenUrl(link.to_owned()),
            _ => ActionOutcome::Nothing,
        }
    }
}

fn recording(msg: &discord::model::Message) -> Option<&str> {
    if !msg.is_voice_message() || msg.meta.deleted || msg.meta.pending || msg.meta.failed { return None; }
    let link = msg.attachments.first()?.url.as_str();
    let url = url::Url::parse(link).ok()?;
    let allowed = matches!(url.host_str(), Some("cdn.discordapp.com" | "media.discordapp.net"));
    (url.scheme() == "https" && allowed).then_some(link)
}

#[cfg(test)]
mod tests {
    use super::*;
    use discord::model::{Message, Attachment};
    #[test]
    fn only_voice_attachments_on_discord_cdn() {
        let mut msg = Message::default();
        msg.attachments.push(Attachment { url: "https://cdn.discordapp.com/voice.ogg".into(), ..Default::default() });
        assert_eq!(recording(&msg), None);
        msg.flags = 1 << 13;
        assert!(recording(&msg).is_some());
        msg.attachments[0].url = "https://example.com/voice.ogg".into();
        assert_eq!(recording(&msg), None);
    }
}
