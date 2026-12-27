//! Translate's button over a chat: the whole conversation, and in its
//! right-click menu what to do in this channel from now on. Those two choices
//! are the plugin's settings, by account.

use super::guild_menu::{draw_menu, Row};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::icon;
use discord::model::Id;
use eframe::egui::{self, pos2, Pos2, Rect, Ui};
use rencord::{plugins::translate as plugin, SettingValue};

/// The menu's choices for a channel: what others write, and what you do.
#[derive(Clone, Copy)]
enum Choice {
    Read,
    Write,
}

impl RustCord {
    pub(super) fn translation_header(&mut self, ui: &mut Ui, ch: Id) {
        let Some((index, settings)) = self.translate_plugin() else { return };
        let Some(me) = self.store.me_id() else { return };
        let incoming = format!("always_{me}_{ch}");
        let outgoing = format!("outgoing_{me}_{ch}");
        let mut always = settings.bool(&incoming);
        let mut send = settings.bool(&outgoing);
        let online = plugin::online(settings);
        let c = &mut self.translator.conversation;
        if !c.watching(ch) {
            c.leave();
            c.channel = Some(ch);
            c.toggle(always);
            c.send = send;
        }
        let label = if c.active { tr("Show originals") } else { tr("Translate conversation") };
        let language = c.language.map(|tag| tr(crate::translate::name(tag))).unwrap_or_else(|| tr("Unknown"));
        let mut tip = trf("{action} · Main language: {language}\nRight-click for channel settings", &[("action", &label), ("language", &language)]);
        if online {
            tip.push('\n');
            tip.push_str(tr("Visible messages are sent to MyMemory or Google for translation."));
        }
        let button = super::chat::header_icon(ui, &self.theme, icon::LANGUAGE, c.active, &tip);
        if button.clicked() {
            c.toggle(!c.active);
        }
        let menu = egui::Id::new("translation_menu");
        let ctx = ui.ctx().clone();
        let mut at: Option<Pos2> = ctx.data(|d| d.get_temp(menu));
        let opened = button.secondary_clicked();
        if opened {
            at = Some(pos2(button.rect.left(), button.rect.bottom() + 4.0));
        }
        let Some(pos) = at else { return };
        let rows = [
            Row::Check { glyph: None, label: tr("Always Translate This Channel").into(), on: always, act: Choice::Read },
            Row::Check { glyph: None, label: tr("Translate What I Write").into(), on: send, act: Choice::Write },
        ];
        let (mut picked, mut rects) = (None, Vec::new());
        draw_menu(&ctx, &self.theme, menu, pos, &rows, 0, &mut picked, &mut rects);
        let away = !opened && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rects.iter().any(|r: &Rect| r.contains(p))));
        match picked {
            Some(Choice::Read) => {
                always = !always;
                self.rencord.set_setting(index, &incoming, SettingValue::Bool(always));
                c.toggle(always);
            }
            Some(Choice::Write) => {
                send = !send;
                self.rencord.set_setting(index, &outgoing, SettingValue::Bool(send));
                c.send = send;
                self.translator.forget_outgoing(ch);
            }
            None => {}
        }
        if picked.is_some() || away || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            ctx.data_mut(|d| d.remove::<Pos2>(menu));
        } else {
            ctx.data_mut(|d| d.insert_temp(menu, pos));
        }
    }

    pub(super) fn translate_visible(&mut self, ch: Id, ids: Vec<Id>) {
        let Some(entry) = self.rencord.enabled(plugin::ID) else { return };
        let c = &mut self.translator.conversation;
        if !c.watching(ch) || !c.ready(&self.ctx, ids) { return; }
        c.detect(&self.store, ch);
        self.translator.next_visible(&self.ctx, &self.store, ch, &entry.settings);
    }
}
