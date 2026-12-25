//! Rencord's port of the FakeMessage plugin: fake Discord messages, call
//! logs and incoming-call screens drawn only on this PC.
//!
//! Everything stays local: fakes are stored in the plugin's own state (never
//! the message store), shown by the client merged into the channel's history,
//! and nothing is sent to Discord.

use crate::{
    ActionOutcome, Category, Cx, MessageAction, Plugin, PluginMeta, SettingDef, SettingValue,
};
use discord::model::{Id, Message, MessageCall, User};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub const ID: &str = "FakeMessage";

pub const PERSIST: &str = "persist";
pub const SHOW_CHAT_BUTTON: &str = "showChatButton";
pub const SHOW_CALL_BUTTON: &str = "showCallButton";
pub const SHOW_INCOMING_BUTTON: &str = "showIncomingButton";
pub const CLEAR_ALL: &str = "clearAll";

/// Most fake entries one channel may hold, as in the original plugin.
pub const MAX_FAKES_PER_CHANNEL: usize = 50;

/// A fake call log's duration and whether it was missed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FakeCall {
    pub duration_seconds: u64,
    #[serde(default)]
    pub missed: bool,
}

/// One stored fake entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fake {
    pub id: Id,
    pub channel_id: Id,
    pub author: User,
    #[serde(default)]
    pub content: String,
    pub timestamp_ms: i64,
    #[serde(default)]
    pub call: Option<FakeCall>,
}

/// A parsed `/fakemessage` or `/fakecall` typed in the message box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeCommand {
    Message {
        user: String,
        content: String,
        minutes_ago: i64,
    },
    Call {
        user: String,
        duration: String,
        missed: bool,
        minutes_ago: i64,
    },
}

static NEXT_SALT: AtomicU64 = AtomicU64::new(1);

pub struct FakeMessage {
    fakes: Mutex<Vec<Fake>>,
}

impl Default for FakeMessage {
    fn default() -> Self {
        Self {
            fakes: Mutex::new(Vec::new()),
        }
    }
}

impl FakeMessage {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Fake>> {
        self.fakes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Add a fake text message in `channel` as `author`, `minutes_ago` in the
    /// past. Returns the fake's id, or a plain reason it wasn't added.
    pub fn add_message(
        &self,
        channel: Id,
        author: &User,
        content: &str,
        minutes_ago: i64,
    ) -> Result<Id, String> {
        let text = content.trim();
        if text.is_empty() {
            return Err("Write some content first".into());
        }
        let ts = timestamp_ms(minutes_ago);
        let id = new_id(ts);
        let mut fakes = self.lock();
        if fakes.iter().filter(|f| f.channel_id == channel).count() >= MAX_FAKES_PER_CHANNEL {
            return Err(format!("Too many fake messages in this channel (max {MAX_FAKES_PER_CHANNEL}). Clear some first."));
        }
        fakes.push(Fake {
            id,
            channel_id: channel,
            author: author.clone(),
            content: text.to_string(),
            timestamp_ms: ts,
            call: None,
        });
        Ok(id)
    }

    /// Add a fake call log entry in `channel` with `author`.
    pub fn add_call(
        &self,
        channel: Id,
        author: &User,
        duration_seconds: u64,
        minutes_ago: i64,
        missed: bool,
    ) -> Result<Id, String> {
        let ts = timestamp_ms(minutes_ago);
        let id = new_id(ts);
        let mut fakes = self.lock();
        if fakes.iter().filter(|f| f.channel_id == channel).count() >= MAX_FAKES_PER_CHANNEL {
            return Err(format!("Too many fake messages in this channel (max {MAX_FAKES_PER_CHANNEL}). Clear some first."));
        }
        fakes.push(Fake {
            id,
            channel_id: channel,
            author: author.clone(),
            content: String::new(),
            timestamp_ms: ts,
            call: Some(FakeCall {
                duration_seconds,
                missed,
            }),
        });
        Ok(id)
    }

    pub fn remove(&self, id: Id) -> bool {
        let mut fakes = self.lock();
        let before = fakes.len();
        fakes.retain(|f| f.id != id);
        fakes.len() != before
    }

    pub fn clear(&self) -> bool {
        let mut fakes = self.lock();
        let had = !fakes.is_empty();
        fakes.clear();
        had
    }

    /// How many fake entries `channel` has.
    pub fn count_in(&self, channel: Id) -> usize {
        self.lock()
            .iter()
            .filter(|f| f.channel_id == channel)
            .count()
    }

    /// The fakes stored overall (for tests and the client's incoming screen).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fake entries rendered as Discord messages for `channel`, oldest first.
    pub fn messages_for(&self, channel: Id, me: Option<Id>) -> Vec<Message> {
        let mut out: Vec<Message> = self
            .lock()
            .iter()
            .filter(|f| f.channel_id == channel)
            .map(|f| build_message(f, me))
            .collect();
        out.sort_by_key(|m| m.id);
        out
    }
}

/// Midnight-free "now` minus `minutes_ago`", in Unix milliseconds.
fn timestamp_ms(minutes_ago: i64) -> i64 {
    let now = chrono::Utc::now().timestamp_millis();
    now.saturating_sub(minutes_ago.max(0).saturating_mul(60_000))
}

/// A fresh snowflake at `ts_ms` (its low bits unique per call, even within
/// the same millisecond) so the client's id ordering matches time ordering.
fn new_id(ts_ms: i64) -> Id {
    let salt = (NEXT_SALT.fetch_add(1, Ordering::Relaxed) & ((1 << 22) - 1)) | 1;
    Id(Id::from_timestamp_ms(ts_ms.max(0) as u64).0 | salt)
}

fn rfc3339(ms: i64) -> String {
    let Some(dt) = chrono::DateTime::from_timestamp_millis(ms) else {
        return chrono::DateTime::<chrono::Utc>::from_timestamp_millis(0)
            .unwrap_or_default()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    };
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Build the client-side `Message` a fake renders as. A call log is a type-3
/// system message whose `call` record says who took part and for how long.
pub fn build_message(fake: &Fake, me: Option<Id>) -> Message {
    let ts = rfc3339(fake.timestamp_ms);
    let mut m = Message {
        id: fake.id,
        channel_id: fake.channel_id,
        author: fake.author.clone(),
        content: fake.content.clone(),
        timestamp: ts.clone(),
        kind: 0,
        ..Default::default()
    };
    if let Some(call) = &fake.call {
        let mut participants = vec![fake.author.id];
        if !call.missed {
            if let Some(me) = me.filter(|me| *me != fake.author.id) {
                participants.push(me);
            }
        }
        let ended = rfc3339(
            fake.timestamp_ms
                .saturating_add((call.duration_seconds as i64).saturating_mul(1000)),
        );
        m.kind = 3;
        m.content.clear();
        m.call = Some(MessageCall {
            participants,
            ended_timestamp: Some(ended),
        });
    }
    m.meta.fake = true;
    m
}

/// Parse "mm:ss" or plain minutes into seconds (capped at one hour), as the
/// fake call dialog and `/fakecall` accept.
pub fn parse_duration(input: &str) -> u64 {
    let t = input.trim();
    if t.is_empty() {
        return 0;
    }
    let seconds = if let Some((minutes, secs)) = t.split_once(':') {
        let m = minutes.trim().parse::<i64>().unwrap_or(0).max(0);
        let s = secs.trim().parse::<i64>().unwrap_or(0).max(0);
        m.saturating_mul(60).saturating_add(s)
    } else {
        let n = t.parse::<i64>().unwrap_or(0).max(0);
        n.saturating_mul(60)
    };
    seconds.clamp(0, 3600) as u64
}

/// A user option from a command (`<@123>`, `<@!123>`, `@123` or a bare id).
pub fn user_token_id(token: &str) -> Option<Id> {
    let t = token.trim();
    let inner = if let Some(rest) = t.strip_prefix("<@") {
        rest.strip_suffix('>')
            .map(|r| r.strip_prefix('!').unwrap_or(r))
    } else {
        Some(t.strip_prefix('@').unwrap_or(t))
    }?;
    inner.trim().parse::<u64>().ok().filter(|n| *n != 0).map(Id)
}

fn command_keys(call: bool) -> &'static [&'static str] {
    if call {
        &["user", "duration", "missed", "minutes-ago"]
    } else {
        &["user", "content", "minutes-ago"]
    }
}

/// The key at the start of `s` (`"user:"` and so on), with what follows.
fn match_key<'a>(s: &'a str, keys: &[&'static str]) -> Option<(&'static str, &'a str)> {
    for key in keys {
        if let Some(rest) = s.strip_prefix(*key).and_then(|r| r.strip_prefix(':')) {
            return Some((*key, rest));
        }
    }
    None
}

/// Where the next known `key:` starts after whitespace (the end of the
/// current value), if any.
fn next_key(text: &str, keys: &[&'static str]) -> Option<usize> {
    let bytes = text.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if !b.is_ascii_whitespace() {
            continue;
        }
        let mut j = i;
        while j < text.len() && text.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if match_key(&text[j..], keys).is_some() {
            return Some(i);
        }
    }
    None
}

fn parse_bool(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

fn parse_options(text: &str, keys: &[&'static str]) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let Some((key, after)) = match_key(rest, keys) else {
            // Unknown word before the first option: skip it.
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            rest = &rest[end..];
            continue;
        };
        let after = after.trim_start();
        let (value, tail) = match next_key(after, keys) {
            Some(end) => (&after[..end], &after[end..]),
            None => (after, ""),
        };
        out.push((key, value.trim().to_string()));
        rest = tail;
    }
    out
}

fn option<'a>(opts: &'a [(&str, String)], key: &str) -> Option<&'a str> {
    opts.iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.as_str())
}

/// Whether `text` is one of these commands, or looks like the start of one (or a misspelt
/// one): with the plugin on, none of it may reach Discord.
pub fn looks_like_command(text: &str) -> bool {
    text.trim_start().get(..5).is_some_and(|start| start.eq_ignore_ascii_case("/fake"))
}

/// Parse `/fakemessage ...` or `/fakecall ...` typed in the chat box.
pub fn parse_command(text: &str) -> Option<FakeCommand> {
    let text = text.trim();
    let (name, rest) = text
        .split_once(char::is_whitespace)
        .map_or((text, ""), |(n, r)| (n, r));
    let call = match name.to_ascii_lowercase().as_str() {
        "/fakemessage" => false,
        "/fakecall" => true,
        _ => return None,
    };
    let opts = parse_options(rest, command_keys(call));
    let user = option(&opts, "user").unwrap_or("").trim().to_string();
    if user.is_empty() {
        return Some(if call {
            FakeCommand::Call {
                user,
                duration: String::new(),
                missed: false,
                minutes_ago: 0,
            }
        } else {
            FakeCommand::Message {
                user,
                content: String::new(),
                minutes_ago: 0,
            }
        });
    }
    let minutes_ago = option(&opts, "minutes-ago")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    if call {
        let mut missed = option(&opts, "missed").is_some_and(parse_bool);
        let mut duration = option(&opts, "duration")
            .unwrap_or("5:00")
            .trim()
            .to_string();
        if duration.eq_ignore_ascii_case("missed") {
            missed = true;
            duration = "0:00".into();
        }
        Some(FakeCommand::Call {
            user,
            duration,
            missed,
            minutes_ago,
        })
    } else {
        let content = option(&opts, "content").unwrap_or("").trim().to_string();
        Some(FakeCommand::Message {
            user,
            content,
            minutes_ago,
        })
    }
}

impl Plugin for FakeMessage {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "FakeMessage",
            description: "Fake messages, call logs and incoming-call screens that only you see.",
            authors: &["RustCord", "Elioflex", "MattiaPARRINELLO"],
            vencord_equivalent: Some("FakeMessage"),
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool(
                PERSIST,
                "Persist fake messages",
                "Keep fake messages after restarting Discord Obsidian",
                true,
            ),
            SettingDef::bool(
                SHOW_CHAT_BUTTON,
                "Show fake message button",
                "Show the fake message button in the message box",
                true,
            ),
            SettingDef::bool(
                SHOW_CALL_BUTTON,
                "Show fake call button",
                "Show the fake call button in the message box",
                true,
            ),
            SettingDef::bool(
                SHOW_INCOMING_BUTTON,
                "Show incoming call button",
                "Show the fake incoming-call button in the message box",
                true,
            ),
            SettingDef::button(
                CLEAR_ALL,
                "Clear all fake messages",
                "Remove every fake message and fake call on this PC",
            ),
        ]
    }

    fn load_state(&mut self, state: &str, cx: &Cx) {
        if !cx.settings.bool(PERSIST) {
            return;
        }
        match serde_json::from_str::<Vec<Fake>>(state) {
            Ok(list) => *self.lock() = list,
            Err(e) => log::warn!("FakeMessage: couldn't read saved fakes: {e}"),
        }
    }

    fn save_state(&self, cx: &Cx) -> Option<String> {
        if !cx.settings.bool(PERSIST) {
            return None;
        }
        serde_json::to_string(&*self.lock()).ok()
    }

    fn setting_changed(&mut self, _cx: &Cx, key: &str, value: &SettingValue) {
        if key == CLEAR_ALL && matches!(value, SettingValue::Bool(true)) {
            self.clear();
        }
    }

    fn fake_messages(&self, cx: &Cx, channel: Id) -> Vec<Message> {
        self.messages_for(channel, cx.me)
    }

    fn message_actions(&self, _cx: &Cx, msg: &Message) -> Vec<MessageAction> {
        if !msg.meta.fake {
            return Vec::new();
        }
        let label = if msg.call.is_some() {
            "Remove Fake Call"
        } else {
            "Remove Fake Message"
        };
        vec![MessageAction {
            id: "remove",
            label: label.into(),
            danger: true,
            hover_bar: None,
        }]
    }

    fn run_message_action(&mut self, _cx: &Cx, action: &str, msg: &mut Message) -> ActionOutcome {
        if action == "remove" && msg.meta.fake {
            self.remove(msg.id);
        }
        ActionOutcome::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PluginSettings;

    fn user(id: u64, name: &str) -> User {
        User {
            id: Id(id),
            username: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn durations_accept_mm_ss_and_minutes_up_to_an_hour() {
        assert_eq!(parse_duration("5:12"), 312);
        assert_eq!(parse_duration("5"), 300);
        assert_eq!(parse_duration("0:00"), 0);
        assert_eq!(parse_duration("75"), 3600);
        assert_eq!(parse_duration("-3"), 0);
        assert_eq!(parse_duration(""), 0);
    }

    #[test]
    fn user_tokens_take_mentions_and_ids() {
        assert_eq!(user_token_id("<@123>"), Some(Id(123)));
        assert_eq!(user_token_id("<@!456>"), Some(Id(456)));
        assert_eq!(user_token_id("@789"), Some(Id(789)));
        assert_eq!(user_token_id("42"), Some(Id(42)));
        assert_eq!(user_token_id("@bob"), None);
        assert_eq!(user_token_id("0"), None);
    }

    #[test]
    fn slash_commands_parse_their_options() {
        assert_eq!(
            parse_command("/fakemessage user: <@123> content: hey check this out minutes-ago: 30"),
            Some(FakeCommand::Message {
                user: "<@123>".into(),
                content: "hey check this out".into(),
                minutes_ago: 30
            })
        );
        assert_eq!(
            parse_command("/fakemessage user: @bob content: hello world"),
            Some(FakeCommand::Message {
                user: "@bob".into(),
                content: "hello world".into(),
                minutes_ago: 0
            })
        );
        assert_eq!(
            parse_command("/fakecall user: 5 duration: 5:12"),
            Some(FakeCommand::Call {
                user: "5".into(),
                duration: "5:12".into(),
                missed: false,
                minutes_ago: 0
            })
        );
        assert_eq!(
            parse_command("/fakecall user: 5 missed: true minutes-ago: 30"),
            Some(FakeCommand::Call {
                user: "5".into(),
                duration: "5:00".into(),
                missed: true,
                minutes_ago: 30
            })
        );
        assert_eq!(parse_command("hello"), None);
    }

    #[test]
    fn a_fake_message_marks_itself_and_keeps_its_fields() {
        let store = FakeMessage::new();
        let id = store
            .add_message(Id(10), &user(7, "bob"), "  hi **there**  ", 5)
            .unwrap();
        let list = store.messages_for(Id(10), Some(Id(1)));
        assert_eq!(list.len(), 1);
        let m = &list[0];
        assert_eq!(m.id, id);
        assert_eq!(m.channel_id, Id(10));
        assert_eq!(m.author.id, Id(7));
        assert_eq!(m.content, "hi **there**");
        assert_eq!(m.kind, 0);
        assert!(m.meta.fake);
        assert!(m.call.is_none());
        assert!(m.timestamp.contains('T'));
        assert!(store
            .add_message(Id(10), &user(7, "bob"), "   ", 0)
            .is_err());
    }

    #[test]
    fn a_fake_call_is_a_type_three_system_message() {
        let store = FakeMessage::new();
        store
            .add_call(Id(10), &user(7, "bob"), 312, 0, false)
            .unwrap();
        let m = &store.messages_for(Id(10), Some(Id(1)))[0];
        assert_eq!(m.kind, 3);
        assert!(m.content.is_empty());
        assert!(m.meta.fake);
        let call = m.call.as_ref().unwrap();
        assert_eq!(call.participants, vec![Id(7), Id(1)]);
        let start = chrono::DateTime::parse_from_rfc3339(&m.timestamp).unwrap();
        let end =
            chrono::DateTime::parse_from_rfc3339(call.ended_timestamp.as_deref().unwrap()).unwrap();
        assert_eq!((end - start).num_seconds(), 312);

        store.add_call(Id(10), &user(7, "bob"), 0, 0, true).unwrap();
        let missed = store
            .messages_for(Id(10), Some(Id(1)))
            .into_iter()
            .find(|m| {
                m.call
                    .as_ref()
                    .is_some_and(|c| c.ended_timestamp.as_deref() == Some(m.timestamp.as_str()))
            })
            .unwrap();
        assert_eq!(missed.call.unwrap().participants, vec![Id(7)]);
    }

    #[test]
    fn only_the_channel_gets_its_fakes_and_there_is_a_cap() {
        let store = FakeMessage::new();
        for i in 0..MAX_FAKES_PER_CHANNEL {
            store
                .add_message(Id(10), &user(7, "bob"), &format!("m{i}"), 0)
                .unwrap();
        }
        assert!(store
            .add_message(Id(10), &user(7, "bob"), "one too many", 0)
            .is_err());
        store
            .add_message(Id(11), &user(7, "bob"), "other channel", 0)
            .unwrap();
        assert_eq!(
            store.messages_for(Id(10), None).len(),
            MAX_FAKES_PER_CHANNEL
        );
        assert_eq!(store.messages_for(Id(11), None).len(), 1);
    }

    #[test]
    fn remove_and_clear_take_fakes_away() {
        let store = FakeMessage::new();
        let id = store.add_message(Id(10), &user(7, "bob"), "hi", 0).unwrap();
        assert!(store.remove(id));
        assert!(!store.remove(id));
        store.add_message(Id(10), &user(7, "bob"), "a", 0).unwrap();
        store
            .add_call(Id(11), &user(8, "ann"), 60, 0, false)
            .unwrap();
        assert!(store.clear());
        assert!(store.is_empty());
    }

    #[test]
    fn plugin_registers_off_by_default_and_serves_fakes_through_rencord() {
        let mut r = crate::Rencord::load(None);
        let i = r
            .entries()
            .iter()
            .position(|e| e.meta.id == ID)
            .expect("FakeMessage registered");
        assert!(!r.entries()[i].enabled);
        assert_eq!(r.entries()[i].meta.vencord_equivalent, Some("FakeMessage"));
        let fake = FakeMessage::new();
        let id = fake
            .add_message(Id(5), &user(2, "bob"), "hello", 0)
            .unwrap();
        // Inactive plugin: no fakes reach the client.
        assert!(r.fake_messages(Id(5)).is_empty());
        r.set_enabled(i, true);
        let plugin = r
            .plugin_mut::<FakeMessage>(ID)
            .expect("enabled FakeMessage");
        plugin
            .add_message(Id(5), &user(2, "bob"), "hello", 0)
            .unwrap();
        let shown = r.fake_messages(Id(5));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].content, "hello");
        assert!(r.fake_message(Id(5), shown[0].id).is_some());
        let _ = id;
    }

    #[test]
    fn state_survives_a_save_and_reload_only_while_persist_is_on() {
        let path = std::env::temp_dir().join(format!(
            "rencord-fakemessage-test-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        {
            let mut r = crate::Rencord::load(Some(path.clone()));
            let i = r.entries().iter().position(|e| e.meta.id == ID).unwrap();
            r.set_enabled(i, true);
            r.plugin_mut::<FakeMessage>(ID)
                .unwrap()
                .add_call(Id(9), &user(3, "cara"), 75, 10, false)
                .unwrap();
            r.save();
        }
        {
            let r = crate::Rencord::load(Some(path.clone()));
            let fakes = r.fake_messages(Id(9));
            assert_eq!(fakes.len(), 1);
            assert_eq!(fakes[0].author.username, "cara");
            let call = fakes[0].call.as_ref().unwrap();
            let start = chrono::DateTime::parse_from_rfc3339(&fakes[0].timestamp).unwrap();
            let end =
                chrono::DateTime::parse_from_rfc3339(call.ended_timestamp.as_deref().unwrap())
                    .unwrap();
            assert_eq!((end - start).num_seconds(), 75);
        }
        {
            let mut r = crate::Rencord::load(Some(path.clone()));
            let i = r.entries().iter().position(|e| e.meta.id == ID).unwrap();
            r.set_setting(i, PERSIST, SettingValue::Bool(false));
            r.save();
        }
        {
            let r = crate::Rencord::load(Some(path.clone()));
            assert!(r.fake_messages(Id(9)).is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn commands_are_known_however_they_are_typed() {
        for text in ["/fakemessage user: bob content: hi", "  /FakeCall", "/fakemesage oops", "/FAKE"] {
            assert!(looks_like_command(text), "{text}");
        }
        for text in ["/fak", "fake", "hello /fakemessage", "", "/fàke"] {
            assert!(!looks_like_command(text), "{text}");
        }
    }

    #[test]
    fn clear_all_setting_and_message_action_remove_fakes() {
        let mut r = crate::Rencord::load(None);
        let i = r.entries().iter().position(|e| e.meta.id == ID).unwrap();
        r.set_enabled(i, true);
        let id = r
            .plugin_mut::<FakeMessage>(ID)
            .unwrap()
            .add_message(Id(5), &user(2, "bob"), "hello", 0)
            .unwrap();
        let m = r.fake_message(Id(5), id).unwrap();
        assert_eq!(
            r.entries()[i]
                .plugin
                .message_actions(
                    &Cx {
                        me: None,
                        settings: &r.entries()[i].settings
                    },
                    &m
                )
                .len(),
            1
        );
        {
            let plugin = r.plugin_mut::<FakeMessage>(ID).unwrap();
            let mut m2 = m.clone();
            let _ = plugin.run_message_action(
                &Cx {
                    me: None,
                    settings: &PluginSettings::default(),
                },
                "remove",
                &mut m2,
            );
        }
        assert!(r.fake_messages(Id(5)).is_empty());
        r.plugin_mut::<FakeMessage>(ID)
            .unwrap()
            .add_message(Id(5), &user(2, "bob"), "again", 0)
            .unwrap();
        r.set_setting(i, CLEAR_ALL, SettingValue::Bool(true));
        assert!(r.fake_messages(Id(5)).is_empty());
    }
}
