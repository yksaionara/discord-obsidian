//! Native Rencord utility: CopyMessageTimestamp.

use crate::{Category, Plugin, PluginMeta, ActionOutcome, Cx, MessageAction};

pub const ID: &str = "CopyMessageTimestamp";

pub struct CopyMessageTimestamp;

impl Plugin for CopyMessageTimestamp {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Copy a message timestamp as Discord full-date markup.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::Utility,
        }
    }

    fn message_actions(&self, _cx: &Cx, msg: &discord::model::Message) -> Vec<MessageAction> {
        if timestamp(msg).is_none() { return Vec::new(); }
        vec![MessageAction { id: "copy", label: "Copy Message Timestamp".into(), danger: false, hover_bar: None }]
    }

    fn run_message_action(&mut self, _cx: &Cx, action: &str, msg: &mut discord::model::Message) -> ActionOutcome {
        if action != "copy" { return ActionOutcome::Nothing; }
        timestamp(msg).map_or(ActionOutcome::Nothing, ActionOutcome::CopyText)
    }
}

fn timestamp(msg: &discord::model::Message) -> Option<String> {
    if msg.id.0 == 0 || msg.meta.pending || msg.meta.failed || msg.meta.deleted { return None; }
    let seconds = chrono::DateTime::parse_from_rfc3339(&msg.timestamp).ok()
        .map(|d| d.timestamp()).unwrap_or((msg.id.timestamp_ms() / 1000) as i64);
    Some(format!("<t:{seconds}:F>"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamp_markup() {
        let msg = discord::model::Message { id: discord::model::Id(42), timestamp: "2025-01-01T00:00:00Z".into(), ..Default::default() };
        assert_eq!(timestamp(&msg).as_deref(), Some("<t:1735689600:F>"));
        assert_eq!(timestamp(&Default::default()), None);
    }
}
