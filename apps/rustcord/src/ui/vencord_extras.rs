//! What the plugins of `rencord::plugins::more_vencord` do in RustCord:
//! IrcColors, MessageClickActions, RevealAllSpoilers, UserVoiceShow,
//! VcNarrator, CustomIdle, GifPaste, QuickReply, BlurNSFW,
//! RoleColorEverywhere and SortFriendRequests (FavoriteEmojiFirst is a line
//! in `mentions.rs`).

use super::chat::UiAction;
use crate::app::RustCord;
use crate::style::{icon, icon_font, Theme};
use discord::model::{Id, Message};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Key, Modifiers, PointerButton, Rect, Response, Ui};
use rencord::plugins::more_vencord as more;
use std::sync::atomic::{AtomicBool, Ordering};

/// BlurNSFW: the pictures being drawn now are blurred until pointed at.
static BLUR: AtomicBool = AtomicBool::new(false);

/// BlurNSFW: when the picture at `rect` is blurred right now, that's drawn
/// instead of it: Discord's tiny preview (`placeholder`), or grey without one.
pub(super) fn cover_blurred(ui: &Ui, rect: Rect, rounding: impl Into<egui::Rounding>, placeholder: Option<&str>) -> bool {
    if !BLUR.load(Ordering::Relaxed) || eframe::pointer_over(ui, rect) {
        return false;
    }
    let rounding = rounding.into();
    ui.painter().rect_filled(rect, rounding, Color32::from_gray(58));
    ui.painter().add(super::media_stand_in(ui.ctx(), rect, rounding, placeholder));
    true
}

/// The room UserVoiceShow's speaker takes after a name.
pub(super) const SPEAKER: f32 = 19.0;

impl RustCord {
    /// Each frame: the settings kept outside the window, and lines to say.
    pub fn vencord_extras_tick(&mut self) {
        crate::presence::set_idle_after(self.rencord.enabled(more::CUSTOM_IDLE_ID).map(|p| p.settings.number("idleTimeout")));
        while let Some((sound, volume)) = self.narrator.ready() {
            self.audio.say(sound, volume * self.voice_ui.prefs.output_volume / 100.0);
        }
    }

    /// IrcColors: the colour of `user`'s name, if it gives them one.
    /// `coloured`: they have a role colour.
    pub(super) fn irc_color(&self, user: Id, coloured: bool, dm: bool, member_list: bool) -> Option<Color32> {
        let settings = &self.rencord.enabled(more::IRC_COLORS_ID)?.settings;
        more::irc_color(settings, user.0, coloured, dm, member_list).map(|[r, g, b]| Color32::from_rgb(r, g, b))
    }

    /// MessageClickActions: a click on the message `m`, whose row is `hovered`.
    pub(super) fn message_click(&self, ui: &Ui, m: &Message, hovered: bool, actions: &mut Vec<UiAction>) {
        let Some(plugin) = self.rencord.enabled(more::MESSAGE_CLICK_ACTIONS_ID).filter(|_| hovered && !self.picking) else { return };
        let (clicked, double, backspace, modifier) = ui.input(|i| {
            let p = &i.pointer;
            (p.button_clicked(PointerButton::Primary), p.button_double_clicked(PointerButton::Primary), i.key_down(Key::Backspace), i.modifiers.command || i.modifiers.shift)
        });
        if !clicked || m.meta.deleted || m.meta.pending || m.meta.failed || m.meta.fake || super::chat::is_system(m) {
            return;
        }
        let mine = Some(m.author.id) == self.store.me_id();
        let deletable = mine || self.can_manage_messages(m.channel_id);
        let (channel, msg) = (m.channel_id, m.id);
        actions.extend(more::click(&plugin.settings, mine, deletable, double, backspace, modifier).map(|c| match c {
            more::Click::Reply => UiAction::Reply { channel, msg },
            more::Click::Edit => UiAction::StartEdit { channel, msg },
            more::Click::Delete => UiAction::Delete { channel, msg },
        }));
    }

    /// RevealAllSpoilers, after the spoiler (`id`, `k`) was opened: with Ctrl
    /// held the others in its message too, with Shift as well the chat's.
    pub(super) fn reveal_others(&mut self, id: Id, k: usize) {
        let held = self.ctx.input(|i| i.modifiers);
        if !held.command || k >= super::sensitive::LOCKED || self.rencord.enabled(more::REVEAL_ALL_SPOILERS_ID).is_none() {
            return;
        }
        let Some(list) = self.current_channel.and_then(|ch| self.store.messages.get(&ch)).map(|cm| &cm.list) else { return };
        for m in list.iter().filter(|m| held.shift || m.id == id || m.attachments.iter().any(|a| a.id == id)) {
            // (Every spoiler in a text has two bars on each side.)
            self.revealed.extend((0..m.content.matches("||").count().div_ceil(2)).map(|k| (m.id, k)));
            self.revealed.extend(m.attachments.iter().filter(|a| a.filename.starts_with("SPOILER_")).map(|a| (a.id, 0)));
            self.revealed.extend((0..m.embeds.len()).map(|i| (m.id, super::embeds::SPOILER_KEY + i)));
        }
    }

    /// UserVoiceShow: the voice channel `user` is in, if you can see it.
    /// `list`: the setting of the list it is for.
    pub(super) fn shown_voice(&self, user: Id, list: &str) -> Option<Id> {
        self.rencord.enabled(more::USER_VOICE_SHOW_ID).filter(|p| p.settings.bool(list))?;
        let channel = self.store.voice_channel_of(user)?;
        self.store.channels.get(&channel).filter(|c| self.store.can_view(c)).map(|c| c.id)
    }

    /// Its speaker, `x` its left edge. `row`: the row's response, for the tooltip.
    pub(super) fn paint_speaker(&self, ui: &Ui, painter: &egui::Painter, x: f32, y: f32, channel: Id, t: &Theme, row: &Response) {
        let rect = Rect::from_center_size(pos2(x + 7.0, y), vec2(14.0, 14.0));
        painter.text(rect.center(), Align2::CENTER_CENTER, icon::VOICE, icon_font(14.0), t.text_muted);
        if eframe::pointer_over(ui, rect.expand(2.0)) {
            let name = self.store.channel_name(channel);
            let guild = self.store.channels.get(&channel).and_then(|c| c.guild_id).and_then(|g| self.store.guilds.get(&g)).map(|g| g.guild.name.clone());
            row.clone().on_hover_text(match guild {
                Some(guild) => crate::i18n::trf("In voice: {channel} ({server})", &[("channel", &name), ("server", &guild)]),
                None => crate::i18n::tr("In voice").to_string(),
            });
        }
    }

    /// VcNarrator: `user` joined or left the call you're in.
    pub(crate) fn narrate(&mut self, channel: Id, user: Id, joined: bool) {
        let Some(plugin) = self.rencord.enabled(more::VC_NARRATOR_ID) else { return };
        if self.self_deaf || Some(user) == self.store.me_id() {
            return;
        }
        let guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        let name = self.store.nick_in(guild, Some(channel), user).or_else(|| self.store.users.get(&user).map(|u| crate::streamer::name(u).into_owned())).unwrap_or_default();
        let volume = (plugin.settings.number("volume") / 100.0).clamp(0.0, 1.0) as f32;
        if let Some(line) = more::narration(&plugin.settings.text(if joined { "joinMessage" } else { "leaveMessage" }), &name) {
            self.narrator.say(&self.ctx, line, self.prefs.tts_rate, volume);
        }
    }

    /// GifPaste: puts the GIF's link in the message box, if it's on.
    pub(crate) fn paste_gif(&mut self, channel: Id, url: &str) -> bool {
        if self.rencord.enabled(more::GIF_PASTE_ID).is_none() {
            return false;
        }
        let draft = self.drafts.entry(channel).or_default();
        if !draft.is_empty() && !draft.ends_with(char::is_whitespace) {
            draft.push(' ');
        }
        draft.push_str(url);
        draft.push(' ');
        // The caret after it.
        let end = eframe::egui::text::CCursor::new(draft.chars().count());
        let id = eframe::egui::Id::new(("composer", channel.0));
        let mut state = eframe::egui::TextEdit::load_state(&self.ctx, id).unwrap_or_default();
        state.cursor.set_char_range(Some(eframe::egui::text::CCursorRange::one(end)));
        state.store(&self.ctx, id);
        self.compose.focus_composer = true;
        true
    }

    /// QuickReply: Ctrl + Up and Ctrl + Down in `ch`'s message box, which has
    /// the keyboard.
    pub(super) fn quick_reply_keys(&mut self, ui: &Ui, ch: Id) {
        if self.rencord.enabled(more::QUICK_REPLY_ID).is_none() {
            return;
        }
        let (up, down) = ui.input_mut(|i| (i.consume_key(Modifiers::COMMAND, Key::ArrowUp), i.consume_key(Modifiers::COMMAND, Key::ArrowDown)));
        if !up && !down {
            return;
        }
        let Some(cm) = self.store.messages.get(&ch) else { return };
        let answerable = |m: &&Message| !m.meta.deleted && !m.meta.pending && !m.meta.failed && !m.is_ephemeral() && !super::chat::is_system(m);
        let now = self.reply.as_ref().filter(|r| r.channel == ch).map(|r| r.msg);
        let next = match now {
            Some(now) if up => cm.list.iter().rev().filter(answerable).find(|m| m.id < now),
            Some(now) => cm.list.iter().filter(answerable).find(|m| m.id > now),
            None if up => cm.list.iter().rev().find(answerable),
            None => return,
        }
        .map(|m| m.id);
        match next {
            Some(msg) => self.start_reply(ch, msg),
            // (Below the newest: no reply any more. At the top it stays.)
            None if down => self.reply = None,
            None => {}
        }
    }

    /// BlurNSFW, before the messages of `ch` are drawn (None: after them).
    pub(super) fn blur_pictures(&self, ch: Option<Id>) {
        let on = ch.is_some_and(|ch| {
            let Some(plugin) = self.rencord.enabled(more::BLUR_NSFW_ID) else { return false };
            let of = |id: Id| self.store.channels.get(&id);
            // (A thread is as age-restricted as its channel.)
            plugin.settings.bool("blurAllChannels") || of(ch).is_some_and(|c| c.nsfw || c.parent_id.and_then(of).is_some_and(|p| p.nsfw))
        });
        BLUR.store(on, Ordering::Relaxed);
    }

    /// RoleColorEverywhere: `user`'s role colour in `guild`, for `place` (its setting).
    pub(super) fn role_color_in(&self, guild: Option<Id>, user: Id, place: &str) -> Option<Color32> {
        self.rencord.enabled(more::ROLE_COLOR_EVERYWHERE_ID).filter(|p| p.settings.bool(place))?;
        let roles = &self.store.members.get(&(guild?, user))?.roles;
        self.store.role_color(guild, roles).map(crate::style::rgb)
    }

    /// SortFriendRequests: when the request with `user` came, for sorting the
    /// newest first ("" without the plugin: by name, as Discord does).
    pub(super) fn request_age(&self, user: Id) -> std::cmp::Reverse<&str> {
        let on = self.rencord.enabled(more::SORT_FRIEND_REQUESTS_ID).is_some();
        std::cmp::Reverse(self.store.relationships.get(&user).filter(|r| on && r.kind != 1).and_then(|r| r.since.as_deref()).unwrap_or(""))
    }
}
