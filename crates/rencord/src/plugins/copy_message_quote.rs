//! Native Rencord utility: CopyMessageQuote.

use crate::{Category, Plugin, PluginMeta, ActionOutcome, Cx, MessageAction};

pub const ID: &str = "CopyMessageQuote";

pub struct CopyMessageQuote;

impl Plugin for CopyMessageQuote {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Copy message text as a Markdown blockquote without sending anything.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn message_actions(&self, _cx: &Cx, msg: &discord::model::Message) -> Vec<MessageAction> {
        if quote(msg).is_none() { return Vec::new(); }
        vec![MessageAction { id: "copy", label: "Copy as Quote".into(), danger: false, hover_bar: None }]
    }

    fn run_message_action(&mut self, _cx: &Cx, action: &str, msg: &mut discord::model::Message) -> ActionOutcome {
        if action != "copy" { return ActionOutcome::Nothing; }
        quote(msg).map_or(ActionOutcome::Nothing, ActionOutcome::CopyText)
    }
}

fn quote(msg: &discord::model::Message) -> Option<String> {
    if msg.content.trim().is_empty() || msg.meta.pending || msg.meta.failed || msg.meta.deleted { return None; }
    Some(msg.content.split('\n').map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_every_line() {
        let msg = discord::model::Message { content: "One\n\nTwo".into(), ..Default::default() };
        assert_eq!(quote(&msg).as_deref(), Some("> One\n> \n> Two"));
        assert_eq!(quote(&Default::default()), None);
    }
}
