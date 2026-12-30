//! Port of Vencord's PreviewMessage: a button in the message box that shows
//! your message as it will look, only to you, before you send it. (The app
//! draws the button and makes the message.)

use crate::{Category, Plugin, PluginMeta};

pub const ID: &str = "PreviewMessage";

pub struct PreviewMessage;

impl Plugin for PreviewMessage {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Adds an eye to the message box that shows your message as it will look, only to you, before you send it.",
            authors: &["RustCord"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Chat,
        }
    }
}
