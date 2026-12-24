//! Native Rencord implementation of QuickMention.

use crate::{Category, Plugin, PluginMeta, ActionIcon, ActionOutcome, Cx, MessageAction};

pub const ID: &str = "QuickMention";

pub struct QuickMention;

impl Plugin for QuickMention {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Insert a mention of the message author into the composer.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn message_actions(&self, cx: &Cx, msg: &discord::model::Message) -> Vec<MessageAction> {
        if !can_mention(cx, msg) { return Vec::new(); }
        vec![MessageAction { id: "mention", label: "Quick Mention".into(), danger: false, hover_bar: Some(ActionIcon::Mention) }]
    }

    fn run_message_action(&mut self, cx: &Cx, action: &str, msg: &mut discord::model::Message) -> ActionOutcome {
        if action == "mention" && can_mention(cx, msg) {
            ActionOutcome::InsertMention(msg.author.id)
        } else {
            ActionOutcome::Nothing
        }
    }
}

fn can_mention(cx: &Cx, msg: &discord::model::Message) -> bool {
    matches!(msg.kind, 0 | 19) && msg.author.id.0 != 0 && !msg.author.system
        && cx.me != Some(msg.author.id) && !msg.meta.deleted && !msg.meta.pending && !msg.meta.failed
}

/// Keep the existing draft intact and add a space before the mention if needed.
pub fn append(draft: &mut String, user: discord::model::Id) {
    if draft.chars().last().is_some_and(|c| !c.is_whitespace()) { draft.push(' '); }
    draft.push_str(&format!("<@{user}> "));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_draft() {
        let mut draft = "hello".to_owned();
        append(&mut draft, discord::model::Id(42));
        assert_eq!(draft, "hello <@42> ");
    }
}
