//! What a message's notification says, in Discord's words (web's
//! NotificationTextUtils), and what's picked on one besides opening it.

use super::emoji_frecency::QuickPlace;
use super::system_lines::WHO;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::tray::{MessagePick, Notification, NotificationTarget, Offers};
use discord::model::{channel_kind, Id, Message, ReactionEmoji};

/// The kinds of message that say more than their text.
const THREAD_STARTED: u8 = 18;
const POLL_CLOSED: u8 = 46;

impl RustCord {
    /// The notification for `m`.
    pub(crate) fn notification_about(&self, m: &Message) -> Notification {
        let channel = self.store.channels.get(&m.channel_id);
        let place = match m.guild_id.and_then(|g| self.store.guilds.get(&g)) {
            Some(g) => Some(format!("#{}, {}", self.store.channel_name(m.channel_id), g.guild.name)),
            None => channel.filter(|c| c.kind == channel_kind::GROUP_DM).map(|c| self.store.channel_name(c.id)),
        };
        let react = channel.filter(|c| self.store.can_add_reactions(c)).and_then(|c| {
            let quick = self.quick_reactions(c.id, QuickPlace::HoverBar);
            // (A server's emoji is a picture, which a button can't show.)
            quick.iter().find(|q| q.emoji.id.is_none()).and_then(|q| q.emoji.name.clone())
        });
        Notification {
            title: self.author_name(m),
            place,
            text: self.alert_text(m),
            avatar: Some(m.author.avatar_or_default(128)),
            target: Some(NotificationTarget { account: self.account, guild: m.guild_id, channel: m.channel_id }),
            offers: Some(Offers { message: m.id, reply: self.can_reply(m.channel_id), react }),
        }
    }

    /// What `m` says in one: its text, or what it is when it has none.
    fn alert_text(&self, m: &Message) -> String {
        // (Someone accepting your friend request: the text is your own note,
        // so it says what happened instead.)
        if m.kind == 67 {
            return tr("Accepted your friend request.").to_string();
        }
        if let Some(line) = self.system_line(m) {
            return line.replace(WHO, &self.author_name(m));
        }
        without_words(m).unwrap_or_else(|| {
            let words = if m.content.trim().is_empty() { instead_of_words(m) } else { m.content.clone() };
            self.readable_mentions(m.guild_id, m.channel_id, &words)
        })
    }

    /// The notifications about channels read since are taken away, as
    /// Discord's are.
    pub(crate) fn close_read_notifications(&mut self) {
        let store = &self.store;
        self.notified.retain(|channel, was_unread| {
            let unread = store.is_unread(*channel);
            if *was_unread && !unread {
                crate::tray::close_notification(*channel);
                return false;
            }
            *was_unread |= unread;
            true
        });
    }

    /// What was picked on a message's notification. The window stays where
    /// it is.
    pub(crate) fn message_picked(&mut self, ctx: &eframe::egui::Context, target: NotificationTarget, message: Id, pick: MessagePick) {
        // (Only for the account it came to.)
        let Some((_, channel)) = target.open_in(self.account, |c| self.store.channels.contains_key(&c)) else { return };
        match pick {
            MessagePick::Read => self.mark_read_from_menu(channel),
            MessagePick::React(emoji) => self.add_reaction(channel, message, ReactionEmoji::unicode(&emoji), crate::backend::react_from::MESSAGE, false),
            MessagePick::Reply(text) => self.send_from_outside(ctx, channel, text),
        }
    }
}

/// What `m` is, when that's said instead of its text.
fn without_words(m: &Message) -> Option<String> {
    if m.kind == THREAD_STARTED {
        // (Its text is the thread's name.)
        Some(format!("{}{}", tr(" started a thread: ").trim_start(), m.content))
    } else if m.kind == POLL_CLOSED {
        let question = m.embeds.iter().flat_map(|e| &e.fields).find(|f| f.name == "poll_question_text")?;
        Some(trf("The poll {question} has closed", &[("question", &question.value)]))
    } else if m.is_forward() {
        Some(tr("Forwarded a message").to_string())
    } else if let Some(sticker) = m.sticker_items.first() {
        Some(trf("Sent a sticker: {stickerName}", &[("stickerName", &sticker.name)]))
    } else {
        m.poll.as_ref().map(|poll| trf("[poll] {question}", &[("question", &poll.question.text.as_deref().unwrap_or_default())]))
    }
}

/// What a message without a word of text is: its embed's words, a voice
/// message, or its first file.
fn instead_of_words(m: &Message) -> String {
    if let Some(e) = m.embeds.first() {
        let words: Vec<&str> = [e.title.as_deref(), e.description.as_deref()].into_iter().flatten().filter(|t| !t.is_empty()).collect();
        if !words.is_empty() {
            return words.join(" ");
        }
        if let Some(f) = e.fields.first() {
            return format!("{} {}", f.name, f.value);
        }
    }
    if m.is_voice_message() {
        return tr("Sent a voice message").to_string();
    }
    m.attachments.first().map_or_else(String::new, |a| trf("Uploaded {filename}", &[("filename", &a.filename)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(v: serde_json::Value) -> Message {
        serde_json::from_value(v).expect("a message")
    }

    /// Discord's order: what the message is comes before its text, and its
    /// text before its embed and its files.
    #[test]
    fn a_message_without_words_says_what_it_is() {
        let sticker = message(json!({ "content": "look", "sticker_items": [{ "id": "1", "name": "Wave", "format_type": 1 }] }));
        assert_eq!(without_words(&sticker).as_deref(), Some("Sent a sticker: Wave"));
        let poll = message(json!({ "poll": { "question": { "text": "Pizza?" }, "answers": [] } }));
        assert_eq!(without_words(&poll).as_deref(), Some("[poll] Pizza?"));
        let forward = message(json!({ "message_reference": { "type": 1, "channel_id": "2", "message_id": "3" }, "message_snapshots": [{ "message": { "content": "from there" } }] }));
        assert_eq!(without_words(&forward).as_deref(), Some("Forwarded a message"));

        let closed = message(json!({ "type": 46, "embeds": [{ "type": "poll_result", "fields": [{ "name": "poll_question_text", "value": "Pizza?" }, { "name": "total_votes", "value": "3" }] }] }));
        assert_eq!(without_words(&closed).as_deref(), Some("The poll Pizza? has closed"));
        let thread = message(json!({ "type": 18, "content": "Borrow checker help" }));
        assert_eq!(without_words(&thread).as_deref(), Some("started a thread: Borrow checker help"));

        let file = message(json!({ "attachments": [{ "id": "1", "filename": "crab.png", "url": "", "proxy_url": "", "size": 1 }] }));
        assert_eq!((without_words(&file), instead_of_words(&file).as_str()), (None, "Uploaded crab.png"));
        let embed = message(json!({ "embeds": [{ "title": "Build", "description": "passed" }] }));
        assert_eq!(instead_of_words(&embed), "Build passed");
        let voice = message(json!({ "flags": 1 << 13, "attachments": [{ "id": "1", "filename": "voice-message.ogg", "url": "", "proxy_url": "", "size": 1 }] }));
        assert_eq!(instead_of_words(&voice), "Sent a voice message");
        assert_eq!(instead_of_words(&message(json!({}))), "");
    }
}
