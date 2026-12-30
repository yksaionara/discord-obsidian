//! Port of Vencord's MessageLogger: keeps deleted messages (drawn in red) and
//! the edit history of messages visible.

use crate::{ActionOutcome, Category, Cx, DeleteAction, MessageAction, Plugin, PluginMeta, SettingDef};
use discord::model::{DeletedStyle, Id, Message, PastEdit};

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Default)]
pub struct MessageLogger {
    records: VecDeque<Record>,
}

#[derive(Serialize, Deserialize)]
pub struct Record {
    pub account: Id,
    pub channel: Id,
    pub message: Id,
    pub author: String,
    pub text: String,
    pub deleted: bool,
    pub time: u64,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn cutoff(settings: &crate::PluginSettings) -> u64 {
    let days = match settings.text("retention").as_str() {
        "1" => 1, "7" => 7, "30" => 30, _ => return 0,
    };
    now().saturating_sub(days * 86400)
}

pub fn persistent(settings: &crate::PluginSettings) -> bool {
    matches!(settings.text("retention").as_str(), "1" | "7" | "30" | "forever")
}

impl MessageLogger {
    fn trim(&mut self, settings: &crate::PluginSettings) {
        let oldest = cutoff(settings);
        let max = settings.number("limit").clamp(1.0, 2000.0) as usize;
        while self.records.front().is_some_and(|r| r.time < oldest || self.records.len() > max) {
            self.records.pop_front();
        }
    }

    fn record(&mut self, cx: &Cx, m: &Message, deleted: bool) {
        let Some(account) = cx.me else { return };
        let author = match &m.author.global_name {
            Some(name) => format!("{name} (@{})", m.author.username),
            None => m.author.username.clone(),
        };
        self.records.push_back(Record {
            account, channel: m.channel_id, message: m.id, deleted, time: now(),
            author: author.chars().take(160).collect(), text: m.content.chars().take(4000).collect(),
        });
        self.trim(cx.settings);
    }

    pub fn records(&self, account: Id, settings: &crate::PluginSettings) -> impl Iterator<Item = &Record> {
        let oldest = cutoff(settings);
        self.records.iter().rev().filter(move |r| r.account == account && r.time >= oldest)
    }

    pub fn has_channel(&self, account: Id, channel: Id) -> bool {
        self.records.iter().any(|r| r.account == account && r.channel == channel)
    }

    /// Everything logged in one channel goes ("Clear Message Log").
    pub fn clear_channel(&mut self, account: Id, channel: Id) {
        self.records.retain(|r| r.account != account || r.channel != channel);
    }
}

const DELETE_STYLES: &[(&str, &str)] = &[("text", "Red text"), ("overlay", "Red overlay")];

impl MessageLogger {
    fn ignored(cx: &Cx, msg: &Message) -> bool {
        let s = cx.settings;
        if s.bool("ignoreBots") && msg.author.bot {
            return true;
        }
        if s.bool("ignoreSelf") && Some(msg.author.id) == cx.me {
            return true;
        }
        let listed = |key: &str, id: Option<Id>| {
            id.is_some_and(|id| s.list(key).iter().any(|x| *x == id.to_string()))
        };
        listed("ignoreUsers", Some(msg.author.id))
            || listed("ignoreChannels", Some(msg.channel_id))
            || listed("ignoreGuilds", msg.guild_id)
    }
}

impl Plugin for MessageLogger {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "MessageLogger",
            name: "MessageLogger",
            description: "Keeps deleted messages visible (in red) and logs the edit history of messages.",
            authors: &["RustCord"],
            vencord_equivalent: Some("MessageLogger"),
            default_enabled: true,
            category: Category::Chat,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::select("retention", "Keep entries in the log window", "Choosing a duration saves message text and authors in plain text in the Rencord config file on this PC. Choose until close to remove the saved log.", "session",
                &[("session", "Until Discord Obsidian closes"), ("1", "1 day"), ("7", "7 days"), ("30", "30 days"), ("forever", "Forever")]),
            SettingDef::number("limit", "Maximum log entries", "Older entries leave the log first. This does not change the messages shown in chat.", 500.0, 1.0, 2000.0),
            SettingDef::select("deleteStyle", "Deleted message style", "How deleted messages are shown.", "text", DELETE_STYLES),
            SettingDef::bool("logDeletes", "Log deleted messages", "Keep messages after they're deleted.", true),
            SettingDef::bool("logEdits", "Log edits", "Remember the previous versions of edited messages.", true),
            SettingDef::bool("inlineEdits", "Show edits inline", "Show old versions above the message. When off, hover \"(edited)\" to see them.", true),
            SettingDef::bool("ignoreBots", "Ignore bots", "Don't log messages from bots.", false),
            SettingDef::bool("ignoreSelf", "Ignore yourself", "Don't log your own messages.", true),
            SettingDef::text("ignoreUsers", "Ignored users", "User IDs to ignore, comma separated.", "123456789012345678, …", false),
            SettingDef::text("ignoreChannels", "Ignored channels", "Channel IDs to ignore, comma separated.", "", false),
            SettingDef::text("ignoreGuilds", "Ignored servers", "Server IDs to ignore, comma separated.", "", false),
        ]
    }

    fn load_state(&mut self, state: &str, cx: &Cx) {
        if persistent(cx.settings) && state.len() <= 8 * 1024 * 1024 {
            self.records = serde_json::from_str(state).unwrap_or_default();
            let oldest = cutoff(cx.settings);
            self.records.retain(|r| r.time >= oldest && r.time <= now());
            self.trim(cx.settings);
        }
    }

    fn save_state(&self, cx: &Cx) -> Option<String> {
        if !persistent(cx.settings) { return None; }
        let oldest = cutoff(cx.settings);
        let mut saved = VecDeque::new();
        let mut bytes = 2;
        for r in self.records.iter().rev().filter(|r| r.time >= oldest) {
            let row = serde_json::to_string(r).ok()?;
            bytes += row.len() + 1;
            if bytes > 8 * 1024 * 1024 { break; }
            saved.push_front(row);
        }
        Some(format!("[{}]", saved.make_contiguous().join(",")))
    }

    fn setting_changed(&mut self, cx: &Cx, _: &str, _: &crate::SettingValue) {
        self.trim(cx.settings);
    }

    fn message_delete(&mut self, cx: &Cx, msg: &mut Message) -> DeleteAction {
        if !cx.settings.bool("logDeletes") || msg.meta.pending || Self::ignored(cx, msg) {
            return DeleteAction::Remove;
        }
        if !msg.meta.deleted { self.record(cx, msg, true); }
        msg.meta.deleted = true;
        msg.meta.deleted_style = if cx.settings.text("deleteStyle") == "overlay" {
            DeletedStyle::Overlay
        } else {
            DeletedStyle::Text
        };
        DeleteAction::Keep
    }

    fn message_update(&mut self, cx: &Cx, old: &Message, new: &mut Message) {
        new.meta.edits_inline = cx.settings.bool("inlineEdits");
        if !cx.settings.bool("logEdits") || Self::ignored(cx, old) || old.content == new.content {
            return;
        }
        self.record(cx, old, false);
        new.meta.edit_history.push(PastEdit {
            content: old.content.clone(),
            timestamp: old.edited_timestamp.clone().or_else(|| Some(old.timestamp.clone())),
        });
    }

    fn message_actions(&self, _cx: &Cx, msg: &Message) -> Vec<MessageAction> {
        let mut actions = Vec::new();
        if msg.meta.deleted {
            actions.push(MessageAction { id: "remove", label: "Remove deleted message".into(), danger: true, hover_bar: None });
        }
        if !msg.meta.edit_history.is_empty() {
            actions.push(MessageAction { id: "clear-history", label: "Clear edit history".into(), danger: false, hover_bar: None });
        }
        actions
    }

    fn run_message_action(&mut self, cx: &Cx, action: &str, msg: &mut Message) -> ActionOutcome {
        if matches!(action, "remove" | "clear-history") {
            self.records.retain(|r| Some(r.account) != cx.me || r.message != msg.id || (action == "clear-history" && r.deleted));
        }
        match action {
            "remove" => ActionOutcome::RemoveMessage,
            "clear-history" => {
                msg.meta.edit_history.clear();
                ActionOutcome::Nothing
            }
            _ => ActionOutcome::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PluginSettings, SettingValue};

    fn msg(author: u64, content: &str) -> Message {
        let mut m = Message { id: Id(1), channel_id: Id(2), content: content.into(), ..Default::default() };
        m.author.id = Id(author);
        m
    }

    fn settings() -> PluginSettings {
        PluginSettings::new(MessageLogger::default().settings(), Default::default())
    }

    #[test]
    fn log_is_bounded_private_and_opt_in() {
        let mut s = settings();
        let mut log = MessageLogger::default();
        s.set("limit", crate::SettingValue::Number(1.0));
        let cx = Cx { me: Some(Id(10)), settings: &s };
        log.record(&cx, &msg(2, "old"), false);
        log.record(&cx, &msg(2, "latest"), true);
        assert!(log.save_state(&cx).is_none());
        assert_eq!(log.records(Id(10), &s).count(), 1);
        assert_eq!(log.records(Id(11), &s).count(), 0);
        s.set("retention", crate::SettingValue::Text("1".into()));
        let cx = Cx { me: Some(Id(10)), settings: &s };
        let mut copy = MessageLogger::default();
        copy.load_state(&log.save_state(&cx).unwrap(), &cx);
        assert_eq!(copy.records(Id(10), &s).next().unwrap().text, "latest");
        copy.records.front_mut().unwrap().time = 1;
        assert_eq!(copy.records(Id(10), &s).count(), 0);
    }

    #[test]
    fn a_channels_log_is_cleared_alone() {
        let s = settings();
        let mut log = MessageLogger::default();
        for me in [10, 11] {
            let cx = Cx { me: Some(Id(me)), settings: &s };
            log.record(&cx, &msg(5, "here"), true);
            log.record(&cx, &Message { channel_id: Id(3), ..msg(5, "elsewhere") }, true);
        }
        log.clear_channel(Id(10), Id(2));
        assert!(!log.has_channel(Id(10), Id(2)));
        assert!(log.has_channel(Id(10), Id(3)));
        assert!(log.has_channel(Id(11), Id(2)), "another account's log");
    }

    #[test]
    fn keeps_deleted_messages() {
        let s = settings();
        let cx = Cx { me: Some(Id(9)), settings: &s };
        let mut m = msg(5, "hello");
        assert_eq!(MessageLogger::default().message_delete(&cx, &mut m), DeleteAction::Keep);
        assert!(m.meta.deleted);
    }

    #[test]
    fn records_edit_history() {
        let s = settings();
        let cx = Cx { me: Some(Id(9)), settings: &s };
        let old = msg(5, "teh");
        let mut new = old.clone();
        new.content = "the".into();
        MessageLogger::default().message_update(&cx, &old, &mut new);
        assert_eq!(new.meta.edit_history.len(), 1);
        assert_eq!(new.meta.edit_history[0].content, "teh");
    }

    /// #498: your own edit looked like the message sent twice.
    #[test]
    fn your_own_edits_leave_no_old_version_unless_you_ask() {
        let mut s = settings();
        let edit = |s: &PluginSettings| {
            let old = msg(9, "teh");
            let mut new = Message { content: "the".into(), ..old.clone() };
            MessageLogger::default().message_update(&Cx { me: Some(Id(9)), settings: s }, &old, &mut new);
            new.meta.edit_history.len()
        };
        assert_eq!(edit(&s), 0);
        s.set("ignoreSelf", SettingValue::Bool(false));
        assert_eq!(edit(&s), 1);
    }

    #[test]
    fn respects_ignore_lists() {
        let mut s = settings();
        s.set("ignoreUsers", SettingValue::Text("5, 6".into()));
        let cx = Cx { me: Some(Id(9)), settings: &s };
        let mut m = msg(5, "hello");
        assert_eq!(MessageLogger::default().message_delete(&cx, &mut m), DeleteAction::Remove);

        s.set("ignoreUsers", SettingValue::Text(String::new()));
        s.set("ignoreSelf", SettingValue::Bool(true));
        let cx = Cx { me: Some(Id(5)), settings: &s };
        assert_eq!(MessageLogger::default().message_delete(&cx, &mut m), DeleteAction::Remove);
    }

    #[test]
    fn pending_local_messages_are_removed() {
        let s = settings();
        let cx = Cx { me: None, settings: &s };
        let mut m = msg(5, "sending");
        m.meta.pending = true;
        assert_eq!(MessageLogger::default().message_delete(&cx, &mut m), DeleteAction::Remove);
    }
}
