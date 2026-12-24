//! Native Rencord port: MessageLatency.

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};

pub const ID: &str = "MessageLatency";

pub struct MessageLatency;

impl Plugin for MessageLatency {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Show estimated send delays when messages have a usable timestamp nonce.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::number("latency", "Minimum delay (seconds)", "Only show estimates at or above this delay.", 2.0, 0.0, 120.0),
            SettingDef::bool("showMillis", "Show milliseconds", "Show the delay in milliseconds instead of seconds.", false),
            SettingDef::bool("ignoreSelf", "Ignore my messages", "Don't show estimates for your own messages.", false),
        ]
    }
}

use discord::model::{Id, Message};

fn estimate(id: Id, nonce: Id) -> Option<u64> {
    if id.0 == 0 || nonce.0 == 0 { return None; }
    let delta = id.timestamp_ms().checked_sub(nonce.timestamp_ms())?;
    (delta <= 120_000).then_some(delta)
}

pub fn delay(msg: &Message, me: Option<Id>, settings: &PluginSettings) -> Option<u64> {
    if msg.meta.pending || msg.meta.failed || msg.meta.deleted || msg.author.bot || msg.webhook_id.is_some()
        || (settings.bool("ignoreSelf") && me == Some(msg.author.id)) { return None; }
    let nonce = Id(msg.nonce_string()?.parse().ok()?);
    let ms = estimate(msg.id, nonce)?;
    (ms as f64 >= settings.number("latency") * 1000.0).then_some(ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unusable_nonces() {
        let sent = Id::from_timestamp_ms(1_735_689_600_000);
        let later = Id::from_timestamp_ms(1_735_689_602_500);
        assert_eq!(estimate(later, sent), Some(2500));
        assert_eq!(estimate(sent, later), None);
        assert_eq!(estimate(later, Id(42)), None);
        assert_eq!(estimate(later, Id(0)), None);
    }
}
