//! Native Rencord port: ViewRaw.

use crate::{Category, Plugin, PluginMeta, ActionOutcome, Cx, MessageAction};

pub const ID: &str = "ViewRaw";

pub struct ViewRaw;

impl Plugin for ViewRaw {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Copy locally cached message, channel and server JSON from context menus.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Utility,
        }
    }

    fn message_actions(&self, _cx: &Cx, msg: &discord::model::Message) -> Vec<MessageAction> {
        if !eligible(msg) { return Vec::new(); }
        vec![MessageAction { id: "copy", label: "Copy Message JSON".into(), danger: false, hover_bar: None }]
    }

    fn run_message_action(&mut self, _cx: &Cx, action: &str, msg: &mut discord::model::Message) -> ActionOutcome {
        if action != "copy" { return ActionOutcome::Nothing; }
        message_json(msg).map_or(ActionOutcome::Nothing, ActionOutcome::CopyText)
    }
}

fn eligible(msg: &discord::model::Message) -> bool {
    !msg.meta.pending && !msg.meta.failed && !msg.meta.deleted
}

fn message_json(msg: &discord::model::Message) -> Option<String> {
    if !eligible(msg) { return None; }
    serde_json::to_string_pretty(msg).ok()
}
