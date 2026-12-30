//! MessageLogger's log in a window: the deleted and edited messages it kept
//! on this PC, searched here. Nothing is asked of Discord.

use super::guild_pages::{close_button, modal_frame_on};
use super::moderation::pills;
use crate::app::RustCord;
use crate::i18n::tr;
use crate::style::bold;
use discord::model::Id;
use eframe::egui::{self, pos2, vec2, Context, Key, LayerId, Margin, Order, RichText, Stroke};
use rencord::plugins::MessageLogger;

#[derive(Clone, Default)]
struct Search {
    query: String,
    deleted: Option<bool>,
    /// Just opened: typing goes to its search box.
    fresh: bool,
}

const ID: &str = "message_log";

fn id() -> egui::Id {
    egui::Id::new(ID)
}

pub(super) fn open(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp(id(), Search { fresh: true, ..Default::default() }));
    // (Over the plugin's own window, which is at the same level.)
    ctx.move_to_top(LayerId::new(Order::Tooltip, egui::Id::new((ID, "dim"))));
}

/// Whether the log is over the plugin's window: keys and clicks are its own.
pub(super) fn is_open(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<Search>(id()).is_some())
}

/// MessageLogger's id.
const PLUGIN: &str = "MessageLogger";

impl RustCord {
    /// MessageLogger holds something of this channel, in the chat or in its
    /// log: the channel's menu offers "Clear Message Log".
    pub(super) fn has_message_log(&self, channel: Id) -> bool {
        let Some(entry) = self.rencord.enabled(PLUGIN) else { return false };
        let plugin: &dyn std::any::Any = &*entry.plugin;
        let logged = self.store.me_id().zip(plugin.downcast_ref::<MessageLogger>()).is_some_and(|(me, log)| log.has_channel(me, channel));
        logged || self.store.has_logged(channel)
    }

    pub(super) fn clear_message_log(&mut self, channel: Id) {
        self.store.forget_logged(channel);
        let Some(me) = self.store.me_id() else { return };
        if let Some(log) = self.rencord.plugin_mut::<MessageLogger>(PLUGIN) {
            log.clear_channel(me, channel);
            self.rencord.save();
        }
    }

    pub(crate) fn message_log(&mut self, ctx: &Context) {
        let Some(mut search) = ctx.data(|d| d.get_temp::<Search>(id())) else { return };
        let Some(me) = self.store.me_id() else { return };
        let Some(entry) = self.rencord.enabled(PLUGIN) else { return };
        let plugin: &dyn std::any::Any = &*entry.plugin;
        let Some(log) = plugin.downcast_ref::<MessageLogger>() else { return };
        let t = &self.theme;
        // (With the Enter that opened it still coming in, the box would let go again.)
        if search.fresh && !ctx.input(|i| i.key_pressed(Key::Enter)) {
            search.fresh = false;
            ctx.memory_mut(|m| m.request_focus(id().with("query")));
        } else if search.fresh {
            ctx.request_repaint();
        }
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut jump = None;
        let screen = ctx.screen_rect().size();
        let width = (screen.x - 64.0).clamp(260.0, 640.0);
        close |= modal_frame_on(ctx, t, ID, Order::Tooltip, width, |ui| {
            let top = ui.max_rect().right_top();
            egui::Frame::none().inner_margin(Margin::same(24.0)).show(ui, |ui| {
                ui.label(bold(tr("Message Log")).size(20.0).color(t.header_primary));
                close |= close_button(ui, t, pos2(top.x - 28.0, top.y + 36.0), ID);
                ui.add_space(16.0);
                super::compose_tools::form_input(ui, t, &mut search.query, tr("Search messages, people, channels or dates"), 200, id().with("query"));
                ui.add_space(12.0);
                if let Some(which) = pills(ui, t, &[(None, "All"), (Some(true), "Deleted"), (Some(false), "Edited")], search.deleted) {
                    search.deleted = which;
                }
                ui.add_space(12.0);
                let q = search.query.trim().to_lowercase();
                let mut found = false;
                let tall = (screen.y * 0.5).max(120.0);
                crate::ui::scroll::vertical().max_height(tall).min_scrolled_height(tall).auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for r in log.records(me, &entry.settings) {
                        if search.deleted.is_some_and(|d| d != r.deleted) {
                            continue;
                        }
                        let channel = self.store.channels.get(&r.channel).filter(|c| !self.store.is_hidden(c));
                        let name = channel.map_or_else(|| r.channel.to_string(), |c| self.store.label(c));
                        let when = super::format_unix(r.time as i64, 'f');
                        if !q.is_empty() && ![r.author.as_str(), &name, &when, r.text.as_str()].iter().any(|s| s.to_lowercase().contains(&q)) {
                            continue;
                        }
                        found = true;
                        let card = egui::Frame::none().fill(t.bg_primary).rounding(8.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).inner_margin(12.0).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(bold(&*r.author).size(15.0).color(t.header_primary));
                                let (kind, color) = if r.deleted { ("Deleted", t.danger) } else { ("Edited", t.text_muted) };
                                ui.label(RichText::new(tr(kind)).size(12.0).color(color));
                                ui.label(RichText::new(format!("{name} · {when}")).size(12.0).color(t.text_muted));
                            });
                            ui.add_space(4.0);
                            ui.add(egui::Label::new(RichText::new(&*r.text).size(14.0).color(t.text_normal)).wrap());
                        });
                        if channel.is_some() && super::search::jump_pill(ui, t, card.response.rect, id().with((r.message, r.time))) {
                            jump = Some((r.channel, r.message));
                        }
                    }
                    if !found {
                        ui.allocate_space(vec2(0.0, 24.0));
                        ui.vertical_centered(|ui| ui.label(RichText::new(tr("Nothing in the log matches.")).size(15.0).color(t.text_muted)));
                    }
                });
            });
        });
        ctx.data_mut(|d| {
            if close || jump.is_some() {
                d.remove::<Search>(id());
            } else {
                d.insert_temp(id(), search);
            }
        });
        if let Some((channel, message)) = jump {
            self.plugin_search.window = None;
            self.close_settings(ctx);
            self.jump_to(channel, message);
        }
    }
}
