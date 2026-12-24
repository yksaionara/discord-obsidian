//! Native Rencord utility: CopyAttachmentLinks.

use crate::{Category, Plugin, PluginMeta, ActionOutcome, Cx, MessageAction};

pub const ID: &str = "CopyAttachmentLinks";

pub struct CopyAttachmentLinks;

impl Plugin for CopyAttachmentLinks {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Copy non-spoiler HTTPS attachment links from a message.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::Media,
        }
    }

    fn message_actions(&self, _cx: &Cx, msg: &discord::model::Message) -> Vec<MessageAction> {
        if links(msg).is_none() { return Vec::new(); }
        vec![MessageAction { id: "copy", label: "Copy Attachment Links".into(), danger: false, hover_bar: None }]
    }

    fn run_message_action(&mut self, _cx: &Cx, action: &str, msg: &mut discord::model::Message) -> ActionOutcome {
        if action != "copy" { return ActionOutcome::Nothing; }
        links(msg).map_or(ActionOutcome::Nothing, ActionOutcome::CopyText)
    }
}

fn links(msg: &discord::model::Message) -> Option<String> {
    if msg.meta.pending || msg.meta.failed || msg.meta.deleted { return None; }
    let links: Vec<&str> = msg.attachments.iter()
        .filter(|a| !a.filename.starts_with("SPOILER_") && a.flags & 8 == 0
            && a.url.starts_with("https://") && !a.url.chars().any(char::is_whitespace))
        .map(|a| a.url.as_str()).collect();
    (!links.is_empty()).then(|| links.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn excludes_spoilers_and_untrusted_schemes() {
        use discord::model::{Attachment, Message};
        let msg = Message { attachments: vec![
            Attachment { filename: "a.png".into(), url: "https://example.com/a.png".into(), ..Default::default() },
            Attachment { filename: "SPOILER_b.png".into(), url: "https://example.com/b.png".into(), ..Default::default() },
            Attachment { flags: 8, url: "https://example.com/c.png".into(), ..Default::default() },
            Attachment { url: "file:///private".into(), ..Default::default() },
        ], ..Default::default() };
        assert_eq!(links(&msg).as_deref(), Some("https://example.com/a.png"));
    }
}
