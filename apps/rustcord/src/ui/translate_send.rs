//! The Translate plugin's Auto Translate, in the message box, as Vencord
//! has it: a translate button first among the box's buttons (a click opens
//! the Translate settings, a right-click or Shift+click turns Auto Translate
//! on or off, and it's green while it's on), and while it's on your
//! messages are translated before they're sent.
//!
//! Vencord swaps the text as it goes out, unseen. RustCord shows it first:
//! Enter puts the translation in the box in place of your text, with a bar
//! over the box saying what it is (and Undo), and the next Enter sends what
//! the box then shows. While the translation is on its way Enter does
//! nothing, and a failure keeps your text in the box and says why: nothing
//! goes out untranslated by accident. Slash commands, "+:emoji:" and
//! "s/old/new/" shortcuts, and text with no words in it (links, emoji,
//! mentions, code) go as they are.

use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{bold_font, icon, icon_font};
use crate::translate::{Outgoing, Settle, State};
use discord::model::Id;
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Margin, Rect, RichText, Rounding,
    Sense, Stroke, Ui,
};
use rencord::plugins::translate as plugin;
use rencord::{PluginSettings, SettingValue};
use std::ops::Range;

/// The button's colour while Auto Translate is on (Vencord's
/// `.vc-trans-auto-translate`: --green-360, Discord's `GREEN_360: "#23a55a"`).
const ON: Color32 = Color32::from_rgb(0x23, 0xa5, 0x5a);

/// The Translate settings' width.
const MODAL_W: f32 = 440.0;

/// What Enter does with the message box's text while Auto Translate is on.
#[derive(Debug, PartialEq)]
enum OnSend {
    /// It goes as it is.
    Send,
    /// Its translation goes in the box first.
    Translate,
    /// Its translation is on its way: nothing yet.
    Wait,
}

/// What Enter does with the box's `text` (trimmed), its mentions `kept`,
/// given its translation so far.
fn on_send(outgoing: Option<&Outgoing>, text: &str, kept: &[Range<usize>]) -> OnSend {
    let as_is = text.is_empty()
        || text.starts_with('/')
        || super::typed_shortcuts::reaction_name(text).is_some()
        || super::typed_shortcuts::replace_parts(text).is_some()
        || !crate::translate::has_prose(text, kept);
    match outgoing {
        _ if as_is => OnSend::Send,
        Some(o) if o.ready(text) => OnSend::Send,
        // (Its translation shown only just now: not yet.)
        Some(o) if o.translating(text) || o.holds(text) => OnSend::Wait,
        _ => OnSend::Translate,
    }
}

/// Whether this frame's Enter is only a held key repeating: that sends
/// nothing a translation brought in.
fn enter_held(ctx: &egui::Context) -> bool {
    ctx.input(|i| {
        let enters = || i.events.iter().filter_map(|e| match e {
            egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat, .. } => Some(*repeat),
            _ => None,
        });
        enters().next().is_some() && enters().all(|repeat| repeat)
    })
}

/// The message box's id, as `composer` makes it.
pub(super) fn composer_id(ch: Id) -> egui::Id {
    egui::Id::new(("composer", ch.0))
}

fn modal_id() -> egui::Id {
    egui::Id::new("translate_settings")
}

/// Whether the Translate settings are open (the message box leaves the
/// keyboard to them).
pub(super) fn modal_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(modal_id()))
        .unwrap_or(false)
}

fn set_modal(ctx: &egui::Context, open: bool) {
    ctx.data_mut(|d| d.insert_temp(modal_id(), open));
}

/// Put `text` in the message box, the caret after it.
fn put_in_box(
    ctx: &egui::Context,
    drafts: &mut std::collections::HashMap<Id, String>,
    ch: Id,
    text: String,
) {
    let chars = text.chars().count();
    drafts.insert(ch, text);
    if let Some(mut state) = egui::TextEdit::load_state(ctx, composer_id(ch)) {
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(chars),
            )));
        state.store(ctx, composer_id(ch));
    }
}

/// A language's name, in RustCord's language.
fn language(tag: &str) -> &'static str {
    tr(crate::translate::name(tag))
}

/// What the bar over the message box offers.
enum BarAction {
    Undo,
    Close,
}

impl RustCord {
    /// The Translate plugin's place and settings, while it's on.
    pub(super) fn translate_plugin(&self) -> Option<(usize, &PluginSettings)> {
        let mut entries = self.rencord.entries().iter().enumerate();
        entries
            .find(|(_, e)| e.enabled && e.meta.id == plugin::ID)
            .map(|(i, e)| (i, &e.settings))
    }

    fn auto_translate(&self) -> bool {
        self.translate_plugin()
            .is_some_and(|(_, s)| s.bool(plugin::AUTO_TRANSLATE))
    }

    /// Each frame: translating online stops with the plugin or its setting,
    /// and with the account.
    pub(crate) fn translate_online_tick(&mut self) {
        let account = self.rencord.enabled(plugin::ID).filter(|p| plugin::online(&p.settings)).and_then(|_| self.store.me_id());
        self.translator.online_for(account);
        if self.translator.conversation.channel.is_some()
            && (self.rencord.enabled(plugin::ID).is_none() || self.current_channel != self.translator.conversation.channel) {
            self.translator.conversation.leave();
        }
        self.translator.conversation.check_engine(account.is_some());
    }

    /// Whether the message box has the translate button.
    pub(super) fn translate_button_shown(&self) -> bool {
        self.translate_plugin()
            .is_some_and(|(_, s)| s.bool(plugin::CHAT_BAR_BUTTON))
    }

    /// The translate button, before the gift: 32 px, and 8 px after it.
    pub(super) fn translate_button(&mut self, ui: &mut Ui, ch: Id) {
        let on = self.auto_translate();
        let (r, b) = ui.allocate_exact_size(vec2(32.0, 56.0), Sense::click());
        ui.add_space(8.0);
        let b = b.on_hover_cursor(CursorIcon::PointingHand);
        let color = if on {
            ON
        } else if b.hovered() || modal_open(ui.ctx()) {
            self.theme.interactive_hover
        } else {
            self.theme.interactive_normal
        };
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            icon::LANGUAGE,
            icon_font(20.0),
            color,
        );
        super::a11y(&b, egui::WidgetType::Button, tr("Translate"));
        // (The tooltip's text is only made while it can show.)
        let b = if !b.hovered() {
            b
        } else if on {
            let to = self
                .translate_plugin()
                .map(|(_, s)| plugin::send_languages(s).1)
                .unwrap_or_default();
            b.on_hover_text(trf(
                "Auto Translate into {language} is on",
                &[("language", &language(&to))],
            ))
        } else {
            b.on_hover_text(tr("Translate"))
        };
        if b.secondary_clicked() || (b.clicked() && ui.input(|i| i.modifiers.shift)) {
            self.set_auto_translate(!on);
        } else if b.clicked() {
            set_modal(ui.ctx(), true);
            ui.memory_mut(|m| m.surrender_focus(composer_id(ch)));
        }
    }

    /// Turn Auto Translate on or off (Vencord asks once in an alert; a
    /// toast says it here).
    fn set_auto_translate(&mut self, on: bool) {
        let Some((index, settings)) = self.translate_plugin() else {
            return;
        };
        let to = plugin::send_languages(settings).1;
        self.rencord
            .set_setting(index, plugin::AUTO_TRANSLATE, SettingValue::Bool(on));
        if on {
            let text = trf("Auto Translate is on: your messages are translated into {language} before they're sent", &[("language", &language(&to))]);
            self.toast(text, false);
        } else {
            // (What was on its way stays out of the boxes.)
            self.translator.forget_all_outgoing();
            self.toast(tr("Auto Translate is off"), false);
        }
    }

    /// Enter (or the send button) with the message box's `text` (trimmed):
    /// true when Auto Translate holds it back, to put its translation in the
    /// box first or while that's on its way.
    pub(super) fn hold_for_translation(&mut self, ch: Id, text: &str) -> bool {
        let Some((_, settings)) = self
            .translate_plugin()
            .filter(|(_, s)| s.bool(plugin::AUTO_TRANSLATE) || self.translator.conversation.outgoing(ch))
        else {
            return false;
        };
        let (from, mut to) = plugin::send_languages(settings);
        if self.translator.conversation.outgoing(ch) {
            let Some(lang) = self.translator.conversation.language else {
                self.toast(tr("Couldn't tell which language this is in"), true);
                return true;
            };
            to = lang.to_owned();
        }
        let online = plugin::online(settings);
        let kept = self.mention_spans(text, ch);
        match on_send(self.translator.outgoing(ch), text, &kept) {
            OnSend::Send => self.translator.outgoing(ch).is_some_and(|o| o.holds(text)) && enter_held(&self.ctx),
            OnSend::Wait => true,
            OnSend::Translate => {
                self.translator
                    .translate_outgoing(&self.ctx, ch, text, kept, from.as_deref(), &to, online);
                true
            }
        }
    }

    /// The bar over the message box while its text is translated, and then
    /// what the box holds: Discord's reply bar's look, 32 px. It also puts a
    /// translation that has come in the box, while the box still has the
    /// text it was made from.
    pub(super) fn translate_bar(&mut self, ui: &mut Ui, ch: Id) {
        if self.translator.outgoing(ch).is_none() {
            return;
        }
        // (Turned off, in Settings too, or the plugin with it: what was on
        // its way stays out of the boxes.)
        if !self.auto_translate() && !self.translator.conversation.outgoing(ch) {
            self.translator.forget_outgoing(ch);
            return;
        }
        let Some(outgoing) = self.translator.outgoing_mut(ch) else {
            return;
        };
        match outgoing.settle(self.drafts.get(&ch).map_or("", |d| d.trim())) {
            Settle::Keep => {}
            Settle::Forget => {
                self.translator.forget_outgoing(ch);
                return;
            }
            Settle::Put(translation) => put_in_box(ui.ctx(), &mut self.drafts, ch, translation),
        }
        let Some(o) = self.translator.outgoing(ch) else {
            return;
        };
        let t = &self.theme;
        let (text, color, action) = match &o.state {
            State::Working => (
                trf(
                    "Translating into {language}…",
                    &[("language", &language(o.to))],
                ),
                t.text_normal,
                Some(BarAction::Close),
            ),
            State::Downloading {
                language: l,
                done,
                total,
            } => {
                let mb = |b: &u64| format!("{:.1}", *b as f64 / 1_048_576.0);
                let text = trf(
                    "Downloading {language} ({done} of {total} MB, once)…",
                    &[
                        ("language", &language(l)),
                        ("done", &mb(done)),
                        ("total", &mb(total)),
                    ],
                );
                (text, t.text_normal, Some(BarAction::Close))
            }
            State::Done { from, .. } => {
                let text = trf(
                    "Translated from {from} into {to}. Press Enter to send it.",
                    &[("from", &language(from)), ("to", &language(o.to))],
                );
                (text, t.text_normal, Some(BarAction::Undo))
            }
            State::Same(tag) => (
                trf(
                    "Already in {language}. Press Enter to send it as it is.",
                    &[("language", &language(tag))],
                ),
                t.text_normal,
                None,
            ),
            State::Failed(e) => (
                trf("Couldn't translate it: {e}. Nothing was sent.", &[("e", e)]),
                t.danger,
                Some(BarAction::Close),
            ),
        };
        let working = matches!(o.state, State::Working | State::Downloading { .. });

        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
        let p = ui.painter().clone();
        p.rect_filled(
            bar,
            Rounding {
                nw: 8.0,
                ne: 8.0,
                sw: 0.0,
                se: 0.0,
            },
            t.bg_secondary,
        );
        let mid = bar.center().y;
        // On the left: a spinner while it works, else the translate icon.
        let mark = Rect::from_center_size(pos2(bar.left() + 16.0 + 8.0, mid), vec2(16.0, 16.0));
        if working {
            egui::Spinner::new()
                .size(14.0)
                .color(t.text_muted)
                .paint_at(ui, mark);
        } else {
            p.text(
                mark.center(),
                Align2::CENTER_CENTER,
                icon::LANGUAGE,
                icon_font(16.0),
                if color == t.danger {
                    color
                } else {
                    t.text_muted
                },
            );
        }
        // On the right: Undo, or the reply bar's round ✕.
        let mut text_right = bar.right() - 16.0;
        let mut clicked = None;
        match action {
            Some(BarAction::Undo) => {
                let galley = p.layout_no_wrap(tr("Undo").to_string(), bold_font(14.0), t.text_link);
                let w = galley.size().x + 32.0;
                let r = Rect::from_min_size(pos2(bar.right() - w, bar.top()), vec2(w, 32.0));
                let resp = ui
                    .interact(r, egui::Id::new(("translate_undo", ch.0)), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                let at = pos2(
                    r.center().x - galley.size().x / 2.0,
                    mid - galley.size().y / 2.0,
                );
                if resp.hovered() {
                    p.hline(
                        at.x..=at.x + galley.size().x,
                        at.y + galley.size().y,
                        Stroke::new(1.0_f32, t.text_link),
                    );
                }
                p.galley(at, galley, t.text_link);
                if resp.on_hover_text(tr("Put back what you wrote")).clicked() {
                    clicked = Some(BarAction::Undo);
                }
                text_right = r.left();
            }
            Some(BarAction::Close) => {
                let close =
                    Rect::from_min_size(pos2(bar.right() - 44.0, bar.top()), vec2(40.0, 32.0));
                let resp = ui
                    .interact(
                        close,
                        egui::Id::new(("translate_close", ch.0)),
                        Sense::click(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                p.circle_filled(
                    close.center(),
                    8.0,
                    if resp.hovered() {
                        t.interactive_hover
                    } else {
                        t.header_secondary
                    },
                );
                let x = Stroke::new(1.6_f32, t.bg_secondary);
                p.line_segment(
                    [
                        close.center() + vec2(-3.0, -3.0),
                        close.center() + vec2(3.0, 3.0),
                    ],
                    x,
                );
                p.line_segment(
                    [
                        close.center() + vec2(-3.0, 3.0),
                        close.center() + vec2(3.0, -3.0),
                    ],
                    x,
                );
                if resp
                    .on_hover_text(tr(if working { "Cancel" } else { "Dismiss" }))
                    .clicked()
                {
                    clicked = Some(BarAction::Close);
                }
                text_right = close.left();
            }
            None => {}
        }
        let clip = Rect::from_min_max(bar.min, pos2(text_right - 8.0, bar.bottom()))
            .intersect(p.clip_rect());
        p.with_clip_rect(clip).text(
            pos2(mark.right() + 8.0, mid),
            Align2::LEFT_CENTER,
            text,
            FontId::proportional(14.0),
            color,
        );

        match clicked {
            Some(BarAction::Undo) => {
                let original = o.original.clone();
                self.translator.forget_outgoing(ch);
                put_in_box(ui.ctx(), &mut self.drafts, ch, original);
            }
            // (A translation still on its way is dropped when it comes.)
            Some(BarAction::Close) => self.translator.forget_outgoing(ch),
            None => {}
        }
    }

    /// Vencord's Translate modal: the languages messages are translated
    /// from and into, both ways, then the Auto Translate switch.
    pub(super) fn translate_modal_ui(&mut self, ctx: &egui::Context) {
        // (Auto Translate turned off anywhere, the plugin with it: what was
        // on its way stays out of every box, shown or not.)
        if self.translator.any_outgoing() && !self.auto_translate() && !self.translator.conversation.send {
            self.translator.forget_all_outgoing();
        }
        if !modal_open(ctx) {
            return;
        }
        let Some((index, settings)) = self.translate_plugin() else {
            set_modal(ctx, false);
            return;
        };
        let current = |key: &str| settings.text(key);
        let rows = [
            (
                "source",
                "Language incoming messages are translated from",
                &plugin::SOURCES[..],
                current("source"),
            ),
            (
                "target",
                "Language incoming messages are translated to",
                &plugin::TARGETS[..],
                current("target"),
            ),
            (
                plugin::SEND_SOURCE,
                "Language your messages are translated from",
                &plugin::SOURCES[..],
                current(plugin::SEND_SOURCE),
            ),
            (
                plugin::SEND_TARGET,
                "Language your messages are translated to",
                plugin::LANGUAGES,
                current(plugin::SEND_TARGET),
            ),
        ];
        let mut auto = settings.bool(plugin::AUTO_TRANSLATE);
        let t = self.theme.clone();
        // (Escape or a click off it, unless that's closing an open list.)
        let listing = ctx.memory(|m| m.any_popup_open());
        let mut close = !listing && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut x = false;
        let mut picked: Option<(&'static str, &'static str)> = None;
        let mut toggled = false;
        let dim = super::guild_pages::modal_frame(ctx, &t, "translate_settings", MODAL_W, |ui| {
            Frame::none().inner_margin(Margin::same(16.0)).show(ui, |ui| {
                ui.set_width(MODAL_W - 32.0);
                let top = ui.cursor().min;
                ui.label(RichText::new(tr("Translate")).font(bold_font(20.0)).color(t.header_primary));
                x = super::guild_pages::close_button(ui, &t, pos2(top.x + MODAL_W - 32.0 - 14.0, top.y + 12.0), "translate_settings");
                ui.add_space(20.0);
                for (key, heading, options, value) in &rows {
                    ui.label(RichText::new(tr(heading)).font(bold_font(14.0)).color(t.header_primary));
                    ui.add_space(8.0);
                    let shown = options.iter().find(|(v, _)| *v == value.as_str()).map_or("", |(_, name)| tr(name));
                    super::select::Select::from_id_salt(("translate_settings", *key)).selected_text(shown).show_ui(ui, |ui| {
                        for (v, name) in options.iter() {
                            if super::select::option(ui, *v == value.as_str(), tr(name)).clicked() {
                                picked = Some((*key, *v));
                            }
                        }
                    });
                    ui.add_space(16.0);
                }
                // Discord's divider, then a form switch: its title and the
                // switch on one line, the note under them.
                let y = ui.cursor().top();
                ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, t.border_subtle));
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr("Auto Translate")).size(16.0).color(t.header_primary));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        toggled = super::toggle_switch(ui, &mut auto, &t).changed() || toggled;
                    });
                });
                ui.add_space(8.0);
                let note = "Your messages are translated before they're sent: Enter puts the translation in the message box, and Enter again sends it. Right-click or Shift+click the translate button to turn this on or off.";
                ui.label(RichText::new(tr(note)).size(14.0).color(t.header_secondary));
            });
        });
        close |= x || (dim && !listing);
        if let Some((key, value)) = picked {
            self.rencord
                .set_setting(index, key, SettingValue::Text(value.to_string()));
        }
        if toggled {
            self.set_auto_translate(auto);
        }
        if close {
            set_modal(ctx, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_shortcuts_and_text_without_words_go_as_they_are() {
        for text in [
            "",
            "/giphy gatos",
            "+:joy:",
            "s/teh/the/",
            "https://x.com/a",
            "😀 <@123>",
            "`ok`",
            ":joy:",
            "```\nfn main() {}\n```",
        ] {
            assert_eq!(on_send(None, text, &[]), OnSend::Send, "{text:?}");
        }
        assert_eq!(
            on_send(None, "@Mod Team", &[0..9]),
            OnSend::Send,
            "only a mention"
        );
        assert_eq!(
            on_send(None, "bom dia @Mod Team", &[8..17]),
            OnSend::Translate
        );
    }

    #[test]
    fn nothing_goes_out_before_the_box_shows_it() {
        let mut o = Outgoing::new("bom dia", "en");
        assert_eq!(
            on_send(Some(&o), "bom dia", &[]),
            OnSend::Wait,
            "Enter again while it's on its way"
        );
        assert_eq!(
            on_send(Some(&o), "bom dia!", &[]),
            OnSend::Translate,
            "a changed text starts over"
        );
        o.state = State::Done {
            text: "good morning".into(),
            from: "pt",
        };
        assert_eq!(
            on_send(Some(&o), "bom dia", &[]),
            OnSend::Translate,
            "not in the box yet"
        );
        assert_eq!(o.settle("bom dia"), Settle::Put("good morning".into()));
        assert_eq!(on_send(Some(&o), "good morning", &[]), OnSend::Wait, "not in the frame it comes in");
        o.shown_a_while();
        assert_eq!(on_send(Some(&o), "good morning", &[]), OnSend::Send);
        assert_eq!(
            on_send(Some(&o), "good morning, all", &[]),
            OnSend::Translate,
            "an edit is shown again first"
        );
        o.state = State::Failed("offline".into());
        assert_eq!(
            on_send(Some(&o), "bom dia", &[]),
            OnSend::Translate,
            "a failure is tried again, never sent"
        );
        o.state = State::Same("en");
        assert_eq!(o.settle("bom dia"), Settle::Keep);
        o.shown_a_while();
        assert_eq!(
            on_send(Some(&o), "bom dia", &[]),
            OnSend::Send,
            "already in the language, and shown so"
        );
    }
}
