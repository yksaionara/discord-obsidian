//! The message box's right-click menu (Discord's textarea menu, with
//! Vencord's additions) and the buttons its plugins put in the box:
//! SilentTyping, SilentMessageToggle and PreviewMessage.

use super::guild_menu::{draw_menu, sub_path_id, Row};
use crate::app::RustCord;
use crate::i18n::tr;
use crate::style::{icon, icon_font};
use discord::model::{Id, Message};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, Key, Pos2, Rect, Sense, Stroke, TextEdit, Ui,
};
use rencord::plugins::{preview_message, silent_message_toggle, silent_typing};
use rencord::SettingValue;

/// Discord's KeyboardIcon (24 × 24).
const KEYBOARD_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="#fff" fill-rule="evenodd" d="M4 4a3 3 0 0 0-3 3v10a3 3 0 0 0 3 3h16a3 3 0 0 0 3-3V7a3 3 0 0 0-3-3H4Zm-.5 3a.5.5 0 0 0-.5.5v1c0 .28.22.5.5.5h1a.5.5 0 0 0 .5-.5v-1a.5.5 0 0 0-.5-.5h-1Zm4 0a.5.5 0 0 0-.5.5v1c0 .28.22.5.5.5h1a.5.5 0 0 0 .5-.5v-1a.5.5 0 0 0-.5-.5h-1ZM7 11.5c0-.28.22-.5.5-.5h1c.28 0 .5.22.5.5v1a.5.5 0 0 1-.5.5h-1a.5.5 0 0 1-.5-.5v-1ZM3.5 11a.5.5 0 0 0-.5.5v1c0 .28.22.5.5.5h1a.5.5 0 0 0 .5-.5v-1a.5.5 0 0 0-.5-.5h-1ZM11 7.5c0-.28.22-.5.5-.5h1c.28 0 .5.22.5.5v1a.5.5 0 0 1-.5.5h-1a.5.5 0 0 1-.5-.5v-1Zm.5 3.5a.5.5 0 0 0-.5.5v1c0 .28.22.5.5.5h1a.5.5 0 0 0 .5-.5v-1a.5.5 0 0 0-.5-.5h-1ZM15 7.5c0-.28.22-.5.5-.5h1c.28 0 .5.22.5.5v1a.5.5 0 0 1-.5.5h-1a.5.5 0 0 1-.5-.5v-1Zm.5 3.5a.5.5 0 0 0-.5.5v1c0 .28.22.5.5.5h1a.5.5 0 0 0 .5-.5v-1a.5.5 0 0 0-.5-.5h-1ZM19 7.5c0-.28.22-.5.5-.5h1c.28 0 .5.22.5.5v1a.5.5 0 0 1-.5.5h-1a.5.5 0 0 1-.5-.5v-1Zm.5 3.5a.5.5 0 0 0-.5.5v1c0 .28.22.5.5.5h1a.5.5 0 0 0 .5-.5v-1a.5.5 0 0 0-.5-.5h-1ZM7 15.5c0-.28.22-.5.5-.5h9c.28 0 .5.22.5.5v1a.5.5 0 0 1-.5.5h-9a.5.5 0 0 1-.5-.5v-1Z"/></svg>"##;
/// Discord's BellZIcon, on silent messages.
const BELL_Z_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="#fff" d="M22.07 3.29 18.68 7h2.82c.28 0 .5.23.5.5v1a.5.5 0 0 1-.5.5h-5.33a.5.5 0 0 1-.5-.5v-1a1 1 0 0 1 .21-.63l1.1-1.38 1.99-2.5H16.5a.5.5 0 0 1-.5-.5V1.5c0-.28.22-.5.5-.5h5.33c.28 0 .5.22.5.5v1.11a1 1 0 0 1-.26.68Z"/><path fill="#fff" d="M19 11.5a.5.5 0 0 0-.5-.5h-2.33a2.5 2.5 0 0 1-2.5-2.5v-1a3 3 0 0 1 .65-1.87l.48-.6c.18-.23.12-.57-.08-.78a2.5 2.5 0 0 1-.7-1.49.94.94 0 0 0-.07-.24 2 2 0 0 0-3.87-.07.62.62 0 0 1-.39.44A7 7 0 0 0 5 9.5v2.09a.5.5 0 0 1-.13.33l-1.1 1.22A3 3 0 0 0 3 15.15v.28c0 .67.34 1.29.95 1.56 1.31.6 4 1.51 8.05 1.51 4.05 0 6.74-.91 8.05-1.5.61-.28.95-.9.95-1.57v-.28a3 3 0 0 0-.77-2l-1.1-1.23a.5.5 0 0 1-.13-.33v-.09ZM9.18 19.84A.16.16 0 0 0 9 20a3 3 0 1 0 6 0c0-.1-.09-.17-.18-.16a24.84 24.84 0 0 1-5.64 0Z"/></svg>"##;

/// What a row of the message box's menu does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    /// Put this correction in the misspelled word's place.
    Fix(usize),
    AddWord,
    Button(BoxButton),
    SendButton,
    SilentTyping,
    SilentMessages,
    Spellcheck,
    Cut,
    Copy,
    Paste,
    PastePlain,
}

impl Act {
    /// A switch, which leaves the menu open (as Discord's checkboxes do).
    fn stays(self) -> bool {
        matches!(
            self,
            Act::Button(_) | Act::SendButton | Act::SilentTyping | Act::SilentMessages | Act::Spellcheck
        )
    }
}

/// The buttons that can be hidden, under "Buttons".
#[derive(Clone, Copy, PartialEq, Debug)]
enum BoxButton {
    Gift,
    Gif,
    Sticker,
    Emoji,
    Apps,
    SilentTyping,
}

/// A shortcut as the system writes it: "Ctrl+X", "⌘X".
fn shortcut(key: char) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

/// The bell Discord puts after a silent message's time.
pub(super) fn silent_bell(ui: &mut Ui, color: Color32) {
    let (r, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    egui::Image::from_bytes("bytes://bell-z.svg", BELL_Z_SVG).tint(color).paint_at(ui, r);
    resp.on_hover_text(tr("This is a @silent message."));
}

impl RustCord {
    /// The message box's right-click menu.
    pub(super) fn composer_menu(&mut self, ctx: &egui::Context, ch: Id, id: egui::Id, draft: &mut String) {
        let Some((menu_ch, pos, opened)) = self.compose.text_menu else { return };
        if menu_ch != ch {
            return;
        }
        let state = TextEdit::load_state(ctx, id);
        let end = draft.chars().count();
        let (a, b) = state.as_ref().and_then(|s| s.cursor.char_range()).map_or((end, end), |r| {
            let (from, to) = (r.primary.index, r.secondary.index);
            (from.min(to).min(end), from.max(to).min(end))
        });
        // (The word must still be where it was when the menu opened.)
        let word = self.compose.text_menu_word.clone().filter(|(r, w)| draft.get(r.clone()) == Some(w.as_str()));
        let fixes = word.as_ref().and_then(|(_, w)| crate::spellcheck::suggestions(w));
        let rows = self.composer_menu_rows(word.is_some(), fixes.as_deref(), a != b);
        let t = self.theme.clone();
        let (mut picked, mut rects) = (None, Vec::new());
        draw_menu(ctx, &t, egui::Id::new("composer_text_menu"), pos, &rows, 0, &mut picked, &mut rects);

        let byte = |s: &str, at: usize| s.char_indices().nth(at).map_or(s.len(), |(i, _)| i);
        let selection = byte(draft, a)..byte(draft, b);
        let mut caret = None;
        match picked {
            Some(Act::Cut) => {
                ctx.copy_text(draft[selection.clone()].to_string());
                draft.replace_range(selection, "");
                caret = Some(a);
            }
            Some(Act::Copy) => ctx.copy_text(draft[selection].to_string()),
            Some(Act::AddWord) => {
                if let Some((_, w)) = &word {
                    crate::spellcheck::add_to_dictionary(w);
                }
            }
            Some(Act::Fix(n)) => {
                if let (Some((r, _)), Some(fix)) = (&word, fixes.as_ref().and_then(|f| f.get(n))) {
                    let before = draft[..r.start].chars().count();
                    draft.replace_range(r.clone(), fix);
                    caret = Some(before + fix.chars().count());
                }
            }
            Some(act @ (Act::Paste | Act::PastePlain)) => {
                use crate::clipboard::{read, read_text, Clip};
                let clip = if act == Act::PastePlain { read_text().map(Clip::Text) } else { read() };
                match clip {
                    Some(Clip::Text(text)) if super::chat::pasted_as_file(&text) && self.may_attach(ch) => {
                        self.add_upload_bytes(ch, "message.txt".into(), text.into_bytes());
                    }
                    Some(Clip::Text(text)) => {
                        draft.replace_range(selection, &text);
                        caret = Some(a + text.chars().count());
                    }
                    Some(clip) => self.add_clip(ch, clip),
                    None => {}
                }
            }
            Some(act) => self.composer_switch(act),
            None => {}
        }
        if let Some(c) = caret {
            let mut st = state.unwrap_or_default();
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(c))));
            st.store(ctx, id);
        }
        let outside = ctx.cumulative_pass_nr() > opened + 1
            && ctx.input(|i| {
                let at = i.pointer.interact_pos();
                i.pointer.any_pressed() && at.is_some_and(|p| !rects.iter().any(|r: &Rect| r.contains(p)))
            });
        if picked.is_some_and(|act| !act.stays()) || outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.compose.text_menu = None;
            self.compose.text_menu_word = None;
            ctx.data_mut(|d| d.remove::<Vec<usize>>(sub_path_id()));
            if !outside {
                ctx.memory_mut(|m| m.request_focus(id));
            }
        }
        if picked.is_some() {
            ctx.request_repaint();
        }
    }

    /// The menu's rows. `word`: it opened on a misspelled word, with these
    /// corrections (None: still being looked up).
    fn composer_menu_rows(&self, word: bool, fixes: Option<&[String]>, selected: bool) -> Vec<Row<Act>> {
        let item = |label: &str, act, enabled| Row::Item { glyph: None, label: label.into(), sub: None, act, danger: false, enabled };
        let check = |label: &str, on, act| Row::Check { glyph: None, label: label.into(), on, act };
        let mut rows = Vec::new();
        if word {
            match fixes {
                Some([]) => rows.push(item("No suggestions", Act::AddWord, false)),
                Some(list) => rows.extend(list.iter().enumerate().map(|(n, fix)| item(fix, Act::Fix(n), true))),
                None => rows.push(item("Checking…", Act::AddWord, false)),
            }
            rows.push(Row::Sep);
            rows.push(item("Add to Dictionary", Act::AddWord, true));
            rows.push(Row::Sep);
        }

        let shown = self.prefs.box_buttons;
        let mut buttons = vec![
            check("Gift", shown.gift, Act::Button(BoxButton::Gift)),
            check("GIF", shown.gif, Act::Button(BoxButton::Gif)),
            check("Stickers", shown.sticker, Act::Button(BoxButton::Sticker)),
            check("Emoji", shown.emoji, Act::Button(BoxButton::Emoji)),
            check("Apps", shown.apps, Act::Button(BoxButton::Apps)),
        ];
        let typing = self.rencord.enabled(silent_typing::ID).map(|e| &e.settings);
        if let Some(s) = typing {
            buttons.push(check("Silent Typing", s.bool(silent_typing::SHOW_BUTTON), Act::Button(BoxButton::SilentTyping)));
        }
        rows.push(Row::Sub { glyph: None, label: "Buttons".into(), sub: None, rows: buttons });
        rows.push(check("Send Message Button", self.prefs.send_button, Act::SendButton));
        if let Some(s) = typing {
            rows.push(check("Enable Silent Typing", s.bool(silent_typing::ON), Act::SilentTyping));
        }
        if let Some(e) = self.rencord.enabled(silent_message_toggle::ID) {
            rows.push(check("Send Messages Silently", e.settings.bool(silent_message_toggle::ON), Act::SilentMessages));
        }
        rows.push(Row::Sep);
        rows.push(check("Spellcheck", self.prefs.spellcheck, Act::Spellcheck));
        rows.push(Row::Sep);
        // (Discord leaves Cut and Copy out without a selection.)
        if selected {
            rows.push(Row::Key { label: "Cut".into(), keys: shortcut('X'), act: Act::Cut });
            rows.push(Row::Key { label: "Copy".into(), keys: shortcut('C'), act: Act::Copy });
        }
        rows.push(Row::Key { label: "Paste".into(), keys: shortcut('V'), act: Act::Paste });
        rows.push(item("Paste as Plain Text", Act::PastePlain, true));
        rows
    }

    /// One of the menu's switches.
    fn composer_switch(&mut self, act: Act) {
        let buttons = &mut self.prefs.box_buttons;
        match act {
            Act::Button(BoxButton::Gift) => buttons.gift = !buttons.gift,
            Act::Button(BoxButton::Gif) => buttons.gif = !buttons.gif,
            Act::Button(BoxButton::Sticker) => buttons.sticker = !buttons.sticker,
            Act::Button(BoxButton::Emoji) => buttons.emoji = !buttons.emoji,
            Act::Button(BoxButton::Apps) => buttons.apps = !buttons.apps,
            Act::SendButton => self.prefs.send_button = !self.prefs.send_button,
            Act::Spellcheck => self.prefs.spellcheck = !self.prefs.spellcheck,
            Act::Button(BoxButton::SilentTyping) => return self.flip_plugin_setting(silent_typing::ID, silent_typing::SHOW_BUTTON),
            Act::SilentTyping => return self.flip_plugin_setting(silent_typing::ID, silent_typing::ON),
            Act::SilentMessages => return self.flip_plugin_setting(silent_message_toggle::ID, silent_message_toggle::ON),
            _ => return,
        }
        self.save_prefs();
    }

    /// Turn one of a plugin's switches the other way (nothing while the
    /// plugin is off).
    fn flip_plugin_setting(&mut self, id: &str, key: &str) {
        let found = self.rencord.entries().iter().position(|e| e.enabled && e.meta.id == id);
        if let Some(i) = found {
            let on = self.rencord.entries()[i].settings.bool(key);
            self.rencord.set_setting(i, key, SettingValue::Bool(!on));
        }
    }

    /// Which of the plugins' buttons this box shows, in order.
    pub(super) fn plugin_buttons(&self, draft: &str) -> Vec<PluginButton> {
        let mut out = Vec::new();
        if self.rencord.enabled(preview_message::ID).is_some() && !draft.trim().is_empty() {
            out.push(PluginButton::Preview);
        }
        if let Some(e) = self.rencord.enabled(silent_typing::ID).filter(|e| e.settings.bool(silent_typing::SHOW_BUTTON)) {
            out.push(PluginButton::SilentTyping(e.settings.bool(silent_typing::ON)));
        }
        if let Some(e) = self.rencord.enabled(silent_message_toggle::ID) {
            out.push(PluginButton::SilentMessages(e.settings.bool(silent_message_toggle::ON)));
        }
        out
    }

    /// One of them: 32 px wide and the row tall, 8 px to the next.
    pub(super) fn plugin_button(&mut self, ui: &mut Ui, ch: Id, button: PluginButton, draft: &str) {
        let (r, b) = ui.allocate_exact_size(vec2(32.0, 56.0), Sense::click());
        ui.add_space(8.0);
        let b = b.on_hover_cursor(CursorIcon::PointingHand);
        let color = if b.hovered() { self.theme.interactive_hover } else { self.theme.interactive_normal };
        let glyph = |glyph: &str, color| {
            ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, icon_font(20.0), color);
        };
        // (In Discord's words, as Vencord's buttons are.)
        let label = match button {
            PluginButton::Preview => {
                glyph(icon::EYE, color);
                "Preview Message"
            }
            PluginButton::SilentTyping(on) => {
                let box_ = Rect::from_center_size(r.center(), vec2(20.0, 20.0));
                egui::Image::from_bytes("bytes://keyboard.svg", KEYBOARD_SVG).tint(color).paint_at(ui, box_);
                if on {
                    strike(ui, r.center(), self.theme.danger, self.theme.input_bg);
                }
                if on { "Disable Silent Typing" } else { "Enable Silent Typing" }
            }
            PluginButton::SilentMessages(true) => {
                glyph(icon::BELL_SLASH, self.theme.danger);
                "Disable Silent Messages"
            }
            PluginButton::SilentMessages(false) => {
                glyph(icon::BELL, color);
                "Enable Silent Messages"
            }
        };
        super::a11y(&b, egui::WidgetType::Button, tr(label));
        if !b.on_hover_text(tr(label)).clicked() {
            return;
        }
        match button {
            PluginButton::Preview => self.preview_message(ch, draft),
            PluginButton::SilentTyping(_) => self.flip_plugin_setting(silent_typing::ID, silent_typing::ON),
            PluginButton::SilentMessages(_) => self.flip_plugin_setting(silent_message_toggle::ID, silent_message_toggle::ON),
        }
    }

    /// PreviewMessage: the draft as a message only you see (Discord's
    /// "Only you can see this", with its Dismiss).
    fn preview_message(&mut self, channel: Id, draft: &str) {
        let Some(me) = self.store.me.clone() else { return };
        let content = self.outgoing_text(draft.trim(), channel);
        // (Back from old messages first: a new one doesn't go under those.)
        self.scroll_to_present(channel);
        self.only_you_see(channel, me, content);
    }

    /// A message of this computer's own at the end of a chat: "Only you can
    /// see this", with its Dismiss. (Nothing of it goes to Discord, nor
    /// counts as unread.)
    pub(crate) fn only_you_see(&mut self, channel: Id, author: discord::model::User, content: String) {
        let now = Id::from_timestamp_ms(chrono::Utc::now().timestamp_millis().max(0) as u64);
        let last = self.store.messages.get(&channel).and_then(|c| c.list.last()).map_or(now, |m| Id(m.id.0 + 1));
        const EPHEMERAL: u64 = 1 << 6;
        let message = Message {
            id: now.max(last),
            channel_id: channel,
            guild_id: self.store.channels.get(&channel).and_then(|c| c.guild_id),
            author,
            content,
            timestamp: chrono::Utc::now().to_rfc3339(),
            flags: EPHEMERAL,
            ..Default::default()
        };
        self.store.insert_note(message);
    }

    /// SilentMessageToggle's "Only the next message": back to normal ones
    /// after a silent message went out.
    pub(crate) fn after_silent_send(&mut self) {
        let once = self
            .rencord
            .enabled(silent_message_toggle::ID)
            .is_some_and(|e| e.settings.bool(silent_message_toggle::ON) && e.settings.bool(silent_message_toggle::ONCE));
        if once {
            self.flip_plugin_setting(silent_message_toggle::ID, silent_message_toggle::ON);
        }
    }
}

/// A plugin's button in the message box; the switches know whether they're on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum PluginButton {
    Preview,
    SilentTyping(bool),
    SilentMessages(bool),
}

/// A line struck through a 20 px icon, set off from it by the box's colour.
fn strike(ui: &Ui, c: Pos2, color: Color32, behind: Color32) {
    let ends = [c + vec2(-9.0, 9.0), c + vec2(9.0, -9.0)];
    ui.painter().line_segment(ends.map(|p| pos2(p.x + 1.4, p.y + 1.4)), Stroke::new(2.0_f32, behind));
    ui.painter().line_segment(ends, Stroke::new(2.0_f32, color));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_keep_the_menu_open() {
        for act in [Act::Button(BoxButton::Gif), Act::SendButton, Act::SilentTyping, Act::SilentMessages, Act::Spellcheck] {
            assert!(act.stays(), "{act:?}");
        }
        for act in [Act::Fix(0), Act::AddWord, Act::Cut, Act::Copy, Act::Paste, Act::PastePlain] {
            assert!(!act.stays(), "{act:?}");
        }
    }
}
