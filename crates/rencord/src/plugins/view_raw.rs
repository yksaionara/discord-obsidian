//! Native Rencord port: ViewRaw. A message's text and data as Discord sent
//! them: a "<>" button on the message, a window, and rows in the menus.

use crate::{ActionIcon, ActionOutcome, Category, Cx, MessageAction, Plugin, PluginMeta};

pub const ID: &str = "ViewRaw";

pub struct ViewRaw;

impl Plugin for ViewRaw {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Shows a message's text and data as Discord sent them, and copies a message's, channel's or server's data from their menus.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Utility,
        }
    }

    fn message_actions(&self, _cx: &Cx, msg: &discord::model::Message) -> Vec<MessageAction> {
        if !eligible(msg) { return Vec::new(); }
        vec![
            MessageAction { id: "view", label: "View Raw".into(), danger: false, hover_bar: Some(ActionIcon::Raw) },
            MessageAction { id: "copy", label: "Copy Message JSON".into(), danger: false, hover_bar: None },
        ]
    }

    fn run_message_action(&mut self, _cx: &Cx, action: &str, msg: &mut discord::model::Message) -> ActionOutcome {
        match action {
            "copy" => message_json(msg).map_or(ActionOutcome::Nothing, ActionOutcome::CopyText),
            "view" => message_json(msg).map_or(ActionOutcome::Nothing, |data| ActionOutcome::ShowRaw { text: msg.content.clone(), data }),
            _ => ActionOutcome::Nothing,
        }
    }
}

fn eligible(msg: &discord::model::Message) -> bool {
    !msg.meta.pending && !msg.meta.failed && !msg.meta.deleted
}

fn message_json(msg: &discord::model::Message) -> Option<String> {
    if !eligible(msg) { return None; }
    serde_json::to_string_pretty(msg).ok()
}
