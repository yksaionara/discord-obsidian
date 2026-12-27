//! Floating UI: emoji picker, Forward dialog and user profile popout.

use super::{expression, paint_avatar};
use crate::app::RustCord;
use crate::features::PickerTarget;
use crate::style::{bold, bold_font, icon, icon_font};
use discord::model::{channel_kind, Id};
use eframe::egui::{
    self, epaint::Shadow, pos2, vec2, Align, Align2, Color32, FontId, Frame, Key, Label, Layout, Margin,
    Order, Rect, RichText, Sense, Stroke, TextEdit, Ui,
};

// Keep expensive layout and image lookup results only while the card or
// game grid is on screen. Initialise outside the egui memory lock because
// font layout and image loaders need the context themselves.
#[derive(Default)]
struct CardCache;

impl<T: Send + Sync + 'static> egui::util::cache::ComputerMut<egui::Id, std::sync::Arc<std::sync::OnceLock<T>>> for CardCache {
    fn compute(&mut self, _: egui::Id) -> std::sync::Arc<std::sync::OnceLock<T>> {
        Default::default()
    }
}

pub(super) fn card_cache<T: Send + Sync + 'static>(ui: &Ui, key: impl std::hash::Hash) -> std::sync::Arc<std::sync::OnceLock<T>> {
    type Cache<T> = egui::util::cache::FrameCache<std::sync::Arc<std::sync::OnceLock<T>>, CardCache>;
    let id = egui::Id::new((key, ui.ctx().pixels_per_point().to_bits(), crate::i18n::locale()));
    ui.memory_mut(|memory| memory.caches.cache::<Cache<T>>().get(id))
}

pub(super) fn popup_shadow() -> Shadow {
    Shadow { offset: vec2(0.0, 4.0), blur: 16.0, spread: 0.0, color: Color32::from_black_alpha(110) }
}

/// A date like "Nov 5, 2026" (in RustCord's language).
pub fn long_date(ms: u64) -> String {
    crate::dates::local((ms / 1000) as i64).map(|d| crate::dates::format(&d, crate::dates::Format::ShortMonthDate)).unwrap_or_default()
}

/// A place the Forward dialog can send to.
#[derive(Clone, Debug)]
struct ForwardDest {
    id: Id,
    label: String,
    sub: String,
    /// DMs and group DMs: the picture `paint_avatar` shows.
    avatar: Option<String>,
    /// Server channels: the server's icon, and its name for the fallback.
    guild_icon: Option<String>,
    guild_name: Option<String>,
    kind: u8,
    is_dm: bool,
    /// The latest message or read marker known in the channel.
    activity: Option<Id>,
}

/// Recently used first: visited channels in the switcher's history order,
/// then the rest by their latest activity, DMs and server channels alike.
/// Ties keep the order they were listed in.
fn sort_dests(dests: &mut [ForwardDest], history: &[Id]) {
    dests.sort_by_key(|d| match history.iter().position(|h| *h == d.id) {
        Some(i) => (0u8, i as u64),
        None => match d.activity {
            Some(m) => (1, u64::MAX - m.timestamp_ms()),
            None => (2, 0),
        },
    });
}

fn matches_search(label: &str, sub: &str, query: &str) -> bool {
    query.is_empty() || label.to_lowercase().contains(query) || sub.to_lowercase().contains(query)
}

impl RustCord {
    // ---- emoji picker -------------------------------------------------------

    /// The emoji picker for reactions and poll answers: the expression
    /// picker's Emoji tab on its own (the composer's is a tab of that).
    pub fn emoji_picker_ui(&mut self, ctx: &egui::Context) {
        let Some(picker) = self.emoji_picker.as_mut() else { return };
        let t = self.theme.clone();
        let (pos, opened) = (picker.pos, picker.opened_frame);
        let reacting = matches!(picker.target, PickerTarget::React { .. });
        // Over Channel Settings and its dialogs (`server_settings_ui` keeps it
        // just above the tag dialog), and over the poll window, which lifts
        // itself to the top on every frame (#680).
        let over_dialog = matches!(
            picker.target,
            PickerTarget::Settings { .. } | PickerTarget::ProfileBio | PickerTarget::NewChannelName | PickerTarget::ForwardNote { .. } | PickerTarget::PollAnswer(_)
        );
        let order = if over_dialog { Order::Tooltip } else { Order::Foreground };
        let channel = picker.target.channel(self.compose.poll.as_ref());
        // (FakeNitro unlocks what goes into a message, not reactions. A
        // forum's settings take Unicode emoji and the server's own, animated
        // ones too: other servers' aren't shown, as in Discord's picker for
        // community content.)
        let rules = match picker.target {
            PickerTarget::Insert { .. } => self.message_emoji_rules(channel),
            PickerTarget::NewChannelName => crate::features::EmojiRules { here: None, nitro: false, external: false, fake: false },
            PickerTarget::Settings { slot, .. } if slot.unicode_only() => {
                crate::features::EmojiRules { here: None, nitro: false, external: false, fake: false }
            }
            PickerTarget::Settings { .. } => crate::features::EmojiRules { nitro: true, external: false, ..self.emoji_rules(channel) },
            _ => self.emoji_rules(channel),
        };
        // Its lists: your frecency settings and the server's top emoji.
        let guild = channel.and_then(|c| self.store.channels.get(&c)).and_then(|c| c.guild_id);
        self.want_frecency();
        if let Some(g) = guild {
            self.want_top_emoji(g);
        }
        let Some(picker) = self.emoji_picker.as_mut() else { return };
        let mut search = std::mem::take(&mut picker.search);
        let mut shown = picker.hovered.take();
        let mut burst = picker.burst;
        let first_frame = ctx.cumulative_pass_nr() <= opened + 1;
        let (w, h) = (expression::REACT_W, expression::REACT_H);
        let mut picked = None;
        let area = egui::Area::new(egui::Id::new("emoji_picker"))
            .order(order)
            .fixed_pos(pos)
            .constrain(true)
            .show(ctx, |ui| {
                // A Super Reaction picker: Discord's 2 px brand ring.
                let ring = if reacting && burst { Stroke::new(2.0_f32, t.accent) } else { Stroke::new(1.0_f32, t.border_subtle) };
                Frame::none()
                    .fill(t.bg_secondary)
                    .rounding(8.0)
                    .stroke(ring)
                    .shadow(popup_shadow())
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.set_height(h);
                        let full = Rect::from_min_size(ui.max_rect().min, vec2(w, h));
                        let rects = expression::panel_rects(full, false, true);
                        ui.painter().hline(full.x_range(), rects.body().top(), Stroke::new(1.0_f32, t.border_subtle));
                        let hint = match (reacting, burst) {
                            (true, true) => crate::i18n::tr("Find the perfect Super Reaction"),
                            (true, false) => crate::i18n::tr("Find the perfect reaction"),
                            _ => crate::i18n::tr("Find the perfect emoji"),
                        };
                        picked = self.emoji_panel(ui, &t, &rects, "react", rules, reacting, &mut search, &mut shown, hint, first_frame, reacting.then_some(&mut burst));
                    });
            });
        // (Enter belongs to the picker's search box while it's open: a
        // dialog underneath, such as a forum tag's, mustn't take it too.)
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));

        if let Some(p) = self.emoji_picker.as_mut() {
            p.search = search;
            p.hovered = shown;
            p.burst = burst;
        }
        let menu = super::expression_favorites::menu_open(ctx);
        if let Some((value, keep)) = picked {
            self.pick_emoji(value, keep);
        } else if menu {
            // (Its right-click menu takes the click or Esc.)
        } else if area.response.clicked_elsewhere() && ctx.cumulative_pass_nr() > opened + 1 {
            self.emoji_picker = None;
            // (So a dialog underneath doesn't take the same click as its own.)
            // (Read before data_mut: asking the context inside its own lock froze RustCord, #282.)
            let pass = ctx.cumulative_pass_nr();
            ctx.data_mut(|d| d.insert_temp(dismissed_id(), pass));
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            // (Taken, so it doesn't also close the dialog underneath.)
            self.emoji_picker = None;
        }
        if self.emoji_picker.is_none() {
            expression::stop_animation(ctx, "react");
            if self.compose.expression.is_none() {
                expression::forget_sections(ctx);
            }
        }
    }

    // ---- forward dialog -----------------------------------------------------

    pub fn forward_ui(&mut self, ctx: &egui::Context) {
        let Some(mut f) = self.forward.take() else { return };
        let t = self.theme.clone();
        let source = self.store.message(f.channel, f.msg).cloned();
        let search = f.search.to_lowercase();

        let mut dests: Vec<ForwardDest> = Vec::new();
        for id in self.store.dm_list().iter().copied() {
            let Some(c) = self.store.channels.get(&id) else { continue };
            let avatar = match c.kind {
                channel_kind::DM => c.recipients.first().map(|u| u.avatar_or_default(64)),
                channel_kind::GROUP_DM => Some(super::group_dm_icon(ctx, c, 64)),
                _ => None,
            };
            let activity = c.last_message_id.into_iter().chain(self.store.read_states.get(&id).and_then(|r| r.last_read)).max();
            dests.push(ForwardDest {
                id,
                label: self.store.label(c),
                sub: String::new(),
                avatar,
                guild_icon: None,
                guild_name: None,
                kind: c.kind,
                is_dm: true,
                activity,
            });
        }
        for gid in &self.store.guild_order {
            let Some(g) = self.store.guilds.get(gid) else { continue };
            let guild_name = g.guild.name.clone();
            let guild_icon = g.guild.icon_url(64);
            for row in self.store.channel_rows(*gid) {
                if let crate::store::ChannelRow::Channel { id, name, kind, .. } = row {
                    // (Not a channel ShowHiddenChannels lists locked.)
                    let Some(c) = self.store.channels.get(&id) else { continue };
                    if !channel_kind::is_text(kind) || self.store.is_hidden(c) {
                        continue;
                    }
                    let activity = c.last_message_id.into_iter().chain(self.store.read_states.get(&id).and_then(|r| r.last_read)).max();
                    dests.push(ForwardDest {
                        id,
                        label: format!("#{name}"),
                        sub: guild_name.clone(),
                        avatar: None,
                        guild_icon: guild_icon.clone(),
                        guild_name: Some(guild_name.clone()),
                        kind,
                        is_dm: false,
                        activity,
                    });
                }
            }
        }
        sort_dests(&mut dests, &self.channel_history);
        dests.retain(|d| matches_search(&d.label, &d.sub, &search));

        // The dimmed app behind the dialog; a click there closes it.
        crate::style::backdrop(ctx, "forward_dim", Order::Foreground, 170);
        let mut send = false;
        let mut open_picker: Option<egui::Pos2> = None;
        let mut open = true;
        let window = egui::Window::new(if f.share.is_some() { crate::i18n::tr("Share Profile") } else { crate::i18n::tr("Forward To") })
            .open(&mut open)
            .order(Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_width(440.0)
            .frame(Frame::window(&ctx.style()).fill(t.bg_primary).inner_margin(16.0))
            .show(ctx, |ui| {
                ui.ctx().move_to_top(ui.layer_id());
                let what = if f.share.is_some() { crate::i18n::tr("Select where you want to share this profile.") } else { crate::i18n::tr("Select where you want to share this message.") };
                ui.label(RichText::new(what).color(t.text_muted));
                ui.add_space(8.0);
                let (search_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                let mut sui = ui.new_child(egui::UiBuilder::new().max_rect(search_rect));
                expression::search_field(&mut sui, &t, &mut f.search, "Search", "forward", false);
                ui.add_space(8.0);
                crate::ui::scroll::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                    for d in &dests {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        let selected = f.target == Some(d.id);
                        if selected || resp.hovered() {
                            ui.painter().rect_filled(rect, 4.0, t.bg_hover);
                        }
                        let av = Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(30.0, 30.0));
                        if d.is_dm {
                            paint_avatar(ui, av, d.avatar.clone(), &d.label);
                        } else {
                            let painted = d.guild_icon.as_deref().is_some_and(|url| super::paint_squircle_image(ui, av, url));
                            if !painted {
                                super::fill_squircle(ui.painter(), av, t.accent);
                                let name = d.guild_name.as_deref().unwrap_or(&d.label);
                                ui.painter().with_clip_rect(av).text(av.center(), Align2::CENTER_CENTER, super::acronym(name), crate::style::medium(14.0), Color32::WHITE);
                            }
                            // The channel's type badge over the server icon's lower right corner.
                            let badge = pos2(av.right() - 4.0, av.bottom() - 4.0);
                            ui.painter().circle_filled(badge, 8.5, t.bg_primary);
                            ui.painter().circle_filled(badge, 7.0, t.bg_secondary_alt);
                            super::paint_icon(ui.painter(), Rect::from_center_size(badge, vec2(10.0, 10.0)), super::channel_icon(d.kind), t.header_primary);
                        }
                        let painter = ui.painter_at(rect.shrink2(vec2(0.0, 2.0)));
                        painter.text(pos2(rect.left() + 46.0, rect.center().y), Align2::LEFT_CENTER, &d.label, FontId::proportional(15.0), t.header_primary);
                        if !d.sub.is_empty() {
                            let w = painter.layout_no_wrap(d.label.clone(), FontId::proportional(15.0), t.header_primary).size().x;
                            painter.text(pos2(rect.left() + 54.0 + w, rect.center().y), Align2::LEFT_CENTER, &d.sub, FontId::proportional(13.0), t.text_muted);
                        }
                        // Square checkbox on the right, ticked for the one target.
                        let box_r = Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), vec2(20.0, 20.0));
                        if selected {
                            ui.painter().rect_filled(box_r, 4.0, t.accent);
                            ui.painter().text(box_r.center(), Align2::CENTER_CENTER, icon::CHECK, icon_font(12.0), Color32::WHITE);
                        } else {
                            let edge = if resp.hovered() { t.interactive_hover } else { t.interactive_normal };
                            ui.painter().rect_stroke(box_r, 4.0, Stroke::new(2.0_f32, edge));
                        }
                        if resp.clicked() {
                            f.target = Some(d.id);
                        }
                    }
                });
                if let Some(m) = &source {
                    ui.add_space(8.0);
                    Frame::none().fill(t.bg_secondary).rounding(6.0).inner_margin(10.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let picture = m
                            .attachments
                            .iter()
                            .filter(|a| f.only.is_none_or(|id| a.id == id))
                            .find(|a| a.is_image() && !a.filename.starts_with("SPOILER_"));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if let Some(a) = picture {
                                let (rect, _) = ui.allocate_exact_size(vec2(46.0, 46.0), Sense::hover());
                                ui.painter().rect_filled(rect, 4.0, crate::style::overlay(0.06));
                                let url = super::chat::picture_url(a, 46.0, 46.0);
                                super::paint_cover(ui, rect, &url, egui::Rounding::same(4.0));
                            }
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.label(bold(crate::streamer::author(m)).size(13.0).color(t.header_secondary));
                                let snippet: String = m.content.chars().take(200).collect();
                                let snippet = match m.sticker_items.first() {
                                    Some(sticker) if snippet.is_empty() && m.attachments.is_empty() => sticker.name.clone(),
                                    _ if snippet.is_empty() => crate::i18n::trf("{n} attachment(s)", &[("n", &m.attachments.len())]),
                                    _ => snippet,
                                };
                                ui.add(Label::new(RichText::new(snippet).color(t.text_normal)).wrap());
                            });
                        });
                    });
                }
                if let Some(link) = &f.share {
                    ui.add_space(8.0);
                    Frame::none().fill(t.bg_secondary).rounding(6.0).inner_margin(10.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(Label::new(RichText::new(link).color(t.text_link)).truncate());
                    });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let send_w = super::button::Button::primary("Send").measure(ui);
                    let note_w = (ui.available_width() - send_w - 8.0).max(80.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(note_w, 40.0), Sense::hover());
                    let note_id = crate::features::forward_note_id();
                    let focused = ui.memory(|m| m.has_focus(note_id));
                    ui.painter().rect(rect, 8.0, t.input_bg, Stroke::new(1.0_f32, if focused { t.accent } else { t.border_subtle }));
                    let emoji_r = Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), vec2(32.0, 32.0));
                    let mut eui = ui.new_child(egui::UiBuilder::new().max_rect(emoji_r));
                    let er = super::emoji_button(&mut eui, &t, egui::Id::new("forward_note_emoji"), 32.0);
                    if er.clicked() {
                        open_picker = Some(pos2(emoji_r.left(), emoji_r.bottom() + 6.0));
                    }
                    let edit_r = Rect::from_min_max(pos2(rect.left() + 12.0, rect.top() + 2.0), pos2(emoji_r.left() - 2.0, rect.bottom() - 2.0));
                    let mut nui = ui.new_child(egui::UiBuilder::new().max_rect(edit_r).layout(Layout::left_to_right(Align::Center)));
                    nui.add(
                        TextEdit::singleline(&mut f.note)
                            .id(note_id)
                            .frame(false)
                            .hint_text(RichText::new(crate::i18n::tr("Add an optional message…")).color(t.text_muted).size(15.0))
                            .font(FontId::proportional(15.0))
                            .text_color(t.text_normal)
                            .vertical_align(Align::Center)
                            .margin(vec2(0.0, 0.0))
                            .desired_width(edit_r.width()),
                    );
                    let can_send = f.target.is_some();
                    send |= super::button::Button::primary("Send").enabled(can_send).show(ui, &t).clicked();
                });
            });
        // Clicking off the dialog closes it, unless a message is typed in;
        // while its emoji picker is open, clicks inside the picker don't count.
        let picker_open = matches!(self.emoji_picker.as_ref().map(|p| &p.target), Some(PickerTarget::ForwardNote { .. }));
        let off = f.note.is_empty() && !picker_open && window.is_some_and(|w| super::pressed_outside(ctx, w.response.rect));
        if !open || off || ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        let picker_channel = f.target.or((f.channel != Id(0)).then_some(f.channel));
        self.forward = Some(f);
        if let Some(at) = open_picker {
            self.open_emoji_picker(PickerTarget::ForwardNote { channel: picker_channel }, at);
        }
        if send {
            self.send_forward();
        }
    }

    /// Server tag chip: badge + tag text. Returns where it was clicked (to
    /// open the server card), if it was.
    pub fn tag_chip(&self, ui: &mut Ui, tag: &str, badge: Option<String>) -> Option<egui::Pos2> {
        let t = &self.theme;
        let r = Frame::none()
            .fill(crate::style::overlay(0.16))
            .rounding(4.0)
            .inner_margin(Margin { left: 4.0, right: 5.0, top: 1.0, bottom: 1.0 })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if let Some(b) = badge {
                        ui.add(egui::Image::new(b).fit_to_exact_size(vec2(12.0, 12.0)));
                    }
                    ui.label(bold(tag).size(11.5).color(t.header_primary));
                });
            })
            .response;
        let key = ("tag_chip", tag, r.rect.min.x as i64, r.rect.min.y as i64);
        let click = ui.interact(r.rect, ui.id().with(key), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        click.clicked().then(|| click.interact_pointer_pos().unwrap_or(r.rect.right_top()))
    }

    /// The server tag chip on a profile card (Discord web, 2026-12-01): 24 px
    /// tall, 8 px corners, mod 12 % inside a 1 px `edge`; 9 px in, a 14 px
    /// badge, 2 px, the tag in 12 px.
    pub fn profile_tag_chip(&self, ui: &mut Ui, t: &crate::style::Theme, tag: &str, badge: Option<String>, edge: Color32) -> Option<egui::Pos2> {
        let galley = ui.painter().layout_no_wrap(tag.to_string(), FontId::proportional(12.0), t.header_primary);
        let badge_w = if badge.is_some() { 14.0 + 2.0 } else { 0.0 };
        let (r, _) = ui.allocate_exact_size(vec2(9.0 + badge_w + galley.size().x + 9.0, 24.0), Sense::hover());
        ui.painter().rect(r.shrink(0.5), 8.0, crate::style::overlay(0.12), Stroke::new(1.0_f32, edge));
        if let Some(b) = badge {
            egui::Image::new(b).paint_at(ui, Rect::from_center_size(pos2(r.left() + 9.0 + 7.0, r.center().y), vec2(14.0, 14.0)));
        }
        ui.painter().galley(pos2(r.left() + 9.0 + badge_w, r.center().y - galley.size().y / 2.0), galley, t.header_primary);
        let click = ui.interact(r, ui.id().with(("profile_tag_chip", tag)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        click.clicked().then(|| click.interact_pointer_pos().unwrap_or(r.right_top()))
    }

    // ---- server tag card ------------------------------------------------------

    /// The card for a server tag (Discord's guild profile popout).
    pub fn tag_popout_ui(&mut self, ctx: &egui::Context) {
        let Some((guild, pos, opened)) = self.tag_popout else { return };
        // Above whatever it was opened from (a card shown before would
        // otherwise come back at its old place in the stack).
        ctx.move_to_top(egui::LayerId::new(Order::Foreground, egui::Id::new("tag_popout")));
        let t = self.theme.clone();
        let data = self.guild_profiles.get(&guild);
        let member = self.store.guilds.contains_key(&guild);
        let mut go = false;
        const W: f32 = 300.0;
        let area = egui::Area::new(egui::Id::new("tag_popout"))
            .order(Order::Foreground)
            .fixed_pos(pos + vec2(8.0, -60.0))
            .constrain(true)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(t.bg_floating)
                    .rounding(12.0)
                    .stroke(Stroke::new(1.0_f32, t.border_subtle))
                    .shadow(popup_shadow())
                    .show(ui, |ui| {
                        ui.set_width(W);
                        let p = match data {
                            Some(Ok(p)) => p,
                            Some(Err(e)) => {
                                Frame::none().inner_margin(16.0).show(ui, |ui| {
                                    ui.label(RichText::new(crate::i18n::trf("Couldn't load this server: {error}", &[("error", &e)])).color(t.text_muted));
                                });
                                return;
                            }
                            None => {
                                Frame::none().inner_margin(16.0).show(ui, |ui| super::chat_placeholder::text_rows(ui, 1, t.text_normal, 4));
                                return;
                            }
                        };
                        let icon = p.icon_url().map(|u| egui::ImageSource::from(super::anim(&u)));
                        self.guild_card(ui, &t, p, W, icon, 3, |ui| {
                            if member {
                                ui.add_space(4.0);
                                go = super::button::Button::new(super::button::Look::Positive, "Go to Server").width(ui.available_width()).show(ui, &t).clicked();
                            }
                        });
                    });
            });
        if go {
            self.tag_popout = None;
            self.select_guild(Some(guild));
        } else if (area.response.clicked_elsewhere() && ctx.cumulative_pass_nr() > opened + 1) || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.tag_popout = None;
        }
    }

    /// A server's card (Discord's guild profile popout and the Server
    /// Profile preview): banner, icon, name and tag, counts, description,
    /// games and traits (`max_traits` of them, then "+ N more"); `footer`
    /// adds what goes under them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn guild_card(&self, ui: &mut Ui, t: &crate::style::Theme, p: &discord::model::GuildProfile, w: f32, icon_src: Option<egui::ImageSource<'_>>, max_traits: usize, footer: impl FnOnce(&mut Ui)) {
        let cached = card_cache(ui, ("guild_card", p.id, &p.name, &p.description, p.online_count, p.member_count,
            w.to_bits(), t.header_primary, t.text_muted, t.text_normal));
        let (name, description, online, members, established) = cached.get_or_init(|| {
            let est = chrono::DateTime::from_timestamp_millis(p.id.timestamp_ms() as i64)
                .map(|d| crate::i18n::trf("Est. {date}", &[("date", &crate::dates::format(&d.with_timezone(&chrono::Local), crate::dates::Format::ShortMonthYear))]))
                .unwrap_or_default();
            let muted = |text| ui.painter().layout_no_wrap(text, FontId::proportional(13.0), t.text_muted);
            (
                ui.painter().layout(p.name.clone(), bold_font(16.0), t.header_primary, w - 32.0),
                ui.painter().layout(p.description.clone(), FontId::proportional(14.0), t.text_normal, w - 32.0),
                muted(crate::i18n::trf("{n} Online", &[("n", &group_digits(p.online_count))])),
                muted(crate::i18n::trf("{n} Members", &[("n", &group_digits(p.member_count))])),
                muted(est),
            )
        });
        // Banner: the server's splash, else its brand colour.
        let (banner, _) = ui.allocate_exact_size(vec2(w, 96.0), Sense::hover());
        let top = egui::Rounding { nw: 12.0, ne: 12.0, sw: 0.0, se: 0.0 };
        let brand = p.brand_color().map(|c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)).unwrap_or(t.accent);
        // Like Discord: the brand colour fading lighter downwards.
        let light = brand.lerp_to_gamma(Color32::WHITE, 0.35);
        ui.painter().rect_filled(banner, top, brand);
        let mut mesh = egui::Mesh::default();
        for (y, c) in [(banner.top() + 12.0, brand), (banner.bottom(), light)] {
            mesh.colored_vertex(pos2(banner.left(), y), c);
            mesh.colored_vertex(pos2(banner.right(), y), c);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 2, 3);
        ui.painter().add(egui::Shape::mesh(mesh));
        if let Some(url) = p.banner_url() {
            super::paint_cover(ui, banner, &super::anim(&url), top);
        }
        // Icon: rounded square with a ring, over the banner's edge.
        let icon = Rect::from_min_size(pos2(banner.left() + 16.0, banner.bottom() - 36.0), vec2(64.0, 64.0));
        ui.painter().rect_filled(icon.expand(4.0), 20.0, t.bg_floating);
        match icon_src {
            Some(src) => {
                egui::Image::new(src).rounding(16.0).paint_at(ui, icon);
            }
            None => {
                ui.painter().rect_filled(icon, 16.0, t.accent);
                ui.painter().with_clip_rect(icon).text(icon.center(), Align2::CENTER_CENTER, super::acronym(&p.name), FontId::proportional(20.0), Color32::WHITE);
            }
        }
        ui.add_space(36.0);
        Frame::none().inner_margin(Margin { left: 16.0, right: 16.0, top: 0.0, bottom: 16.0 }).show(ui, |ui| {
            ui.set_width(w - 32.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(name.clone());
                if let Some(tag) = p.tag.as_deref() {
                    self.tag_chip(ui, tag, p.badge_url());
                }
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let dot = |ui: &mut Ui, c: Color32| {
                    let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.0, c);
                };
                dot(ui, Color32::from_rgb(0x23, 0xa5, 0x59));
                ui.label(online.clone());
                ui.add_space(6.0);
                dot(ui, t.text_muted);
                ui.label(members.clone());
            });
            ui.label(established.clone());
            if !p.description.is_empty() {
                ui.label(description.clone());
            }
            // The games it plays: their icons in a row.
            if !p.game_application_ids.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for id in p.game_application_ids.iter().take(20) {
                        let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                        match self.apps.get(id) {
                            Some(app) => {
                                let image = card_cache(ui, ("card_icon", id, &app.icon));
                                if let Some(u) = image.get_or_init(|| app.icon_url()) {
                                    egui::Image::new(u.as_str()).rounding(6.0).paint_at(ui, r);
                                } else {
                                    ui.painter().rect_filled(r, 6.0, crate::style::overlay(0.16));
                                }
                                resp.on_hover_text(&app.name);
                            }
                            None => {
                                self.apps_wanted.borrow_mut().insert(*id);
                                ui.painter().rect_filled(r, 6.0, crate::style::overlay(0.16));
                            }
                        }
                    }
                });
            }
            // Traits: `max_traits`, then "+ N more" (hover shows the rest as chips).
            if !p.traits.is_empty() {
                let trait_chip = |ui: &mut Ui, tr: &discord::model::GuildTrait| {
                    let chip = card_cache(ui, ("trait", &tr.label, tr.emoji_id, &tr.emoji_name, tr.emoji_animated, t.text_normal));
                    let (label, image) = chip.get_or_init(|| (
                        ui.painter().layout_no_wrap(tr.label.clone(), FontId::proportional(13.0), t.text_normal),
                        super::emoji_image(tr.emoji_id, tr.emoji_name.as_deref(), tr.emoji_animated),
                    ));
                    let width = label.size().x + 22.0 + if image.is_some() { 21.0 } else { 0.0 };
                    if ui.available_size_before_wrap().x < width {
                        ui.end_row();
                    }
                    Frame::none().stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(14.0).inner_margin(Margin::symmetric(10.0, 4.0)).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            if let Some(u) = image {
                                ui.add(egui::Image::new(u.as_str()).fit_to_exact_size(vec2(16.0, 16.0)));
                            }
                            ui.add(Label::new(label.clone()).extend());
                        });
                    });
                };
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for tr in p.traits.iter().take(max_traits) {
                        trait_chip(ui, tr);
                    }
                    if p.traits.len() > max_traits {
                        let more = Frame::none().stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(14.0).inner_margin(Margin::symmetric(10.0, 4.0)).show(ui, |ui| {
                            ui.add(Label::new(RichText::new(crate::i18n::trf("+ {n} more", &[("n", &(p.traits.len() - max_traits))])).size(13.0).color(t.text_normal)).extend());
                        });
                        let rest = &p.traits[max_traits..];
                        more.response.on_hover_ui(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            ui.horizontal_wrapped(|ui| {
                                for tr in rest.iter().take(5) {
                                    trait_chip(ui, tr);
                                }
                            });
                        });
                    }
                });
            }
            footer(ui);
        });
    }
}

// ---- sticker popout ----------------------------------------------------------

/// What Discord's sticker popout says about a server's sticker (its web app,
/// 2026-11-23), by: Nitro, joined the server, this server, server is public.
fn sticker_source_text(nitro: bool, joined: bool, here: bool, public: bool) -> &'static str {
    match (nitro, joined, here, public) {
        (true, true, true, _) => crate::i18n::tr("This sticker is from this server. You can use it everywhere."),
        (true, true, false, _) => crate::i18n::tr("This sticker is from one of your servers. Type its name in the chat bar to use it."),
        (true, false, _, true) => crate::i18n::tr("Want to use this sticker everywhere? Join the server."),
        (true, false, _, false) => crate::i18n::tr("This sticker is from a server that is either invite-only or unavailable."),
        (false, true, true, _) => crate::i18n::tr("This sticker is from this server. Get Nitro to use it everywhere."),
        (false, true, false, _) => crate::i18n::tr("This sticker is from one of your servers. Get Nitro to use it everywhere."),
        (false, false, _, true) => crate::i18n::tr("Want to use this sticker everywhere? Get Nitro and join the server."),
        (false, false, _, false) => crate::i18n::tr("This sticker is from a server that is either invite-only or unavailable. Learn more about using custom stickers."),
    }
}

/// A sticker in an API answer (a pack's or a server card's list).
fn sticker_of(v: &serde_json::Value) -> Option<(Id, u8, String)> {
    let id: Id = serde_json::from_value(v["id"].clone()).ok()?;
    Some((id, v["format_type"].as_u64().unwrap_or(1) as u8, v["name"].as_str().unwrap_or("").to_string()))
}

/// What the sticker popout shows, once its lookups are in.
enum StickerKind {
    Loading,
    /// Unknown sticker (deleted, or its server is private).
    Unavailable,
    /// One of Discord's packs (None: a pack no longer offered).
    Pack(Option<serde_json::Value>),
    /// A server's sticker; `public`: the server's public card, if it has one.
    Guild { guild: Id, joined: bool, public: Option<serde_json::Value> },
}

impl RustCord {
    /// Discord's sticker popout: 288 px, 8 px right of the sticker and centred
    /// on it, 16 px padding (read from its web app 2026-11-23). A sticker from
    /// one of Discord's packs: its name, "This is a {pack} sticker.", three
    /// more from the pack at 80 px and "View More Stickers". A server's
    /// sticker: the sticker at 48 px beside its name and what it takes to use
    /// it, then the server on the darker strip ("This sticker is from" / "Get
    /// this sticker from": 32 px icon, name, "N Online • Discoverable Server"
    /// or "Invite-Only Server"), with "Show More Stickers" for servers you
    /// aren't in; "Join Server" previews a public one.
    pub fn sticker_popout_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = self.sticker_popout.as_ref() else { return };
        let (item, channel, opened, show_more, fake) = (p.sticker.clone(), p.channel, p.opened, p.show_more, p.fake);
        // Follow the sticker as the chat scrolls; out of view: close.
        let frame = ctx.cumulative_pass_nr();
        let anchor = match ctx.data(|d| d.get_temp::<(Rect, u64)>(egui::Id::new("sticker_popout_anchor"))) {
            Some((r, f)) if f + 1 >= frame => r,
            _ if frame <= opened + 2 => p.anchor,
            _ => {
                self.sticker_popout = None;
                return;
            }
        };
        let t = self.theme.clone();
        let id = item.id;
        let here_guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        // Discord's canUseCustomStickersEverywhere: Nitro (not Basic).
        let nitro = self.store.me.as_ref().and_then(|u| u.premium_type) == Some(2);
        // "Play sticker animations": 0 always, 1 on hover (a popout counts as
        // hovering, Discord's isInteracting), 2 never.
        let anim = super::sticker_animation();
        let play = anim != 2;

        let kind = match self.api_result(&format!("sticker:{id}")).cloned() {
            None => StickerKind::Loading,
            Some(Err(_)) => StickerKind::Unavailable,
            Some(Ok(v)) => {
                if let Some(pack_id) = v["pack_id"].as_str() {
                    self.ask_sticker_packs();
                    match self.api_result("sticker-packs") {
                        None => StickerKind::Loading,
                        Some(Err(_)) => StickerKind::Pack(None),
                        Some(Ok(_)) => StickerKind::Pack(self.sticker_packs().iter().find(|p| p["id"].as_str() == Some(pack_id)).cloned()),
                    }
                } else if let Ok(guild) = serde_json::from_value::<Id>(v["guild_id"].clone()) {
                    let mine = self.store.guilds.get(&guild);
                    let joined = mine.is_some();
                    // Discord asks for the server's public card unless it's one
                    // of yours that isn't public.
                    let ask = mine.map_or(true, |g| g.guild.features.as_ref().is_some_and(|f| f.iter().any(|f| f == "DISCOVERABLE")));
                    let tag = format!("sticker-guild:{id}");
                    if ask {
                        self.api_get_once(&tag, format!("/stickers/{id}/guild"));
                    }
                    match self.api_result(&tag) {
                        None if ask => StickerKind::Loading,
                        Some(Ok(g)) if g.is_object() => StickerKind::Guild { guild, joined, public: Some(g.clone()) },
                        _ => StickerKind::Guild { guild, joined, public: None },
                    }
                } else {
                    StickerKind::Unavailable
                }
            }
        };
        let mine = match &kind {
            StickerKind::Guild { guild, .. } => self.store.guilds.get(guild).map(|g| (g.guild.name.clone(), g.guild.icon_url(64))),
            _ => None,
        };

        const W: f32 = 288.0;
        const PAD: f32 = 16.0;
        const INNER: f32 = W - 2.0 * PAD;
        let (mut view_pack, mut get_nitro, mut go_guild, mut toggle_more, mut preview_guild) = (false, false, None, false, None);
        // Discord's 48 px row: the sticker, then its name over a line of text
        // (FakeNitro's notice after it, as Vencord adds it).
        let header = |ui: &mut Ui, text: &str| {
            let text = if fake { format!("{text} {}", crate::i18n::tr(super::fake_nitro::STICKER_NOTICE)) } else { text.to_string() };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (r, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                expression::paint_sticker(ui, r, id, item.format_type, play, None);
                ui.vertical(|ui| {
                    ui.set_width(INNER - 58.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(Label::new(RichText::new(&item.name).font(bold_font(16.0)).color(t.header_primary)).truncate());
                    ui.label(RichText::new(text).size(14.0).color(t.text_normal));
                });
            });
        };
        // Discord's small (32 px) full-width button.
        let button = |ui: &mut Ui, label: &str, fill: Option<(Color32, Color32)>| {
            let (r, _) = ui.allocate_exact_size(vec2(INNER, 32.0), Sense::hover());
            let b = ui.interact(r, ui.id().with(("sticker_popout_btn", label)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            match fill {
                Some((normal, hover)) => ui.painter().rect_filled(r, 8.0, if b.hovered() { hover } else { normal }),
                None => ui.painter().rect(r, 8.0, crate::style::overlay(if b.hovered() { 0.16 } else { 0.12 }), Stroke::new(1.0_f32, crate::style::rgba(143, 143, 152, 10))),
            };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, label, crate::style::medium(14.0), Color32::WHITE);
            b.clicked()
        };
        let area = egui::Area::new(egui::Id::new("sticker_popout"))
            .order(Order::Foreground)
            .pivot(Align2::LEFT_CENTER)
            .fixed_pos(pos2(anchor.right() + 8.0, anchor.center().y))
            .constrain(true)
            .show(ctx, |ui| {
                Frame::none().fill(t.bg_floating).rounding(8.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).shadow(popup_shadow()).show(ui, |ui| {
                    ui.set_width(W);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    match &kind {
                        StickerKind::Loading => {
                            ui.add_space(16.0);
                            ui.vertical_centered(|ui| super::chat_placeholder::block(ui, vec2(96.0, 96.0), t.text_normal, 8.0));
                            ui.add_space(16.0);
                        }
                        StickerKind::Unavailable => {
                            Frame::none().inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                header(ui, sticker_source_text(false, false, false, false));
                            });
                        }
                        StickerKind::Pack(pack) => {
                            Frame::none().inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                ui.label(RichText::new(&item.name).font(bold_font(16.0)).color(t.header_primary));
                                ui.add_space(2.0);
                                let pack_name = pack.as_ref().and_then(|p| p["name"].as_str()).unwrap_or("Discord");
                                let line = match pack {
                                    Some(_) => crate::i18n::trf("This is a {pack_name} sticker.", &[("pack_name", &pack_name)]),
                                    None => crate::i18n::trf("This is a {pack_name} sticker. They are no longer available.", &[("pack_name", &pack_name)]),
                                };
                                ui.label(RichText::new(line).size(14.0).color(t.text_normal));
                                // Three more from the pack's first four, 80 px, spread out.
                                let others: Vec<(Id, u8, String)> = pack
                                    .as_ref()
                                    .and_then(|p| p["stickers"].as_array())
                                    .map(|a| a.iter().take(4).filter_map(sticker_of).filter(|s| s.0 != id).take(3).collect())
                                    .unwrap_or_default();
                                if !others.is_empty() {
                                    ui.add_space(8.0);
                                    let (row, _) = ui.allocate_exact_size(vec2(INNER, 80.0), Sense::hover());
                                    let n = others.len() as f32;
                                    let gap = if n > 1.0 { (row.width() - 80.0 * n) / (n - 1.0) } else { 0.0 };
                                    for (i, (sid, fmt, name)) in others.iter().enumerate() {
                                        let r = Rect::from_min_size(pos2(row.left() + i as f32 * (80.0 + gap), row.top()), vec2(80.0, 80.0));
                                        expression::paint_sticker(ui, r, *sid, *fmt, play, None);
                                        ui.interact(r, ui.id().with(("pack_sticker", *sid)), Sense::hover()).on_hover_text(name);
                                    }
                                    ui.add_space(8.0);
                                }
                                if pack.is_some() {
                                    ui.add_space(8.0);
                                    view_pack = button(ui, crate::i18n::tr("View More Stickers"), None);
                                }
                            });
                        }
                        StickerKind::Guild { guild, joined, public } => {
                            let here = here_guild == Some(*guild);
                            Frame::none().inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                header(ui, sticker_source_text(nitro, *joined, here, public.is_some()));
                                if !nitro && (*joined || public.is_some()) {
                                    ui.add_space(16.0);
                                    get_nitro = button(ui, crate::i18n::tr("Get Nitro"), Some((Color32::from_rgb(0xa3, 0x5b, 0xdb), Color32::from_rgb(0x8f, 0x4a, 0xc9))));
                                }
                            });
                            // The server, on the darker strip.
                            let card = match (public, &mine) {
                                (Some(g), _) => Some((
                                    g["name"].as_str().unwrap_or("").to_string(),
                                    g["icon"].as_str().map(|h| format!("https://cdn.discordapp.com/icons/{guild}/{h}.png?size=64")),
                                    g["approximate_presence_count"].as_u64(),
                                )),
                                (None, Some((name, icon))) => Some((name.clone(), icon.clone(), None)),
                                (None, None) => None,
                            };
                            let Some((name, icon, online)) = card else { return };
                            let bottom = egui::Rounding { nw: 0.0, ne: 0.0, sw: 8.0, se: 8.0 };
                            Frame::none().fill(t.bg_secondary).rounding(bottom).inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                let title = if *joined { crate::i18n::tr("This sticker is from") } else { crate::i18n::tr("Get this sticker from") };
                                ui.label(RichText::new(title).size(14.0).color(t.text_muted));
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    let (r, icon_resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
                                    match &icon {
                                        Some(u) => egui::Image::new(u.as_str()).rounding(10.0).paint_at(ui, r),
                                        None => {
                                            ui.painter().rect_filled(r, 10.0, t.bg_primary);
                                            ui.painter().with_clip_rect(r).text(r.center(), Align2::CENTER_CENTER, super::acronym(&name), FontId::proportional(12.0), t.header_primary);
                                        }
                                    }
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        let name_resp = ui.add(Label::new(RichText::new(&name).font(bold_font(16.0)).color(t.header_primary)).truncate().sense(Sense::click()));
                                        // One of yours: the icon and name go to it.
                                        if *joined {
                                            let a = icon_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                            let b = name_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if a.clicked() || b.clicked() {
                                                go_guild = Some(*guild);
                                            }
                                        }
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 0.0;
                                            match online {
                                                Some(n) => {
                                                    ui.label(RichText::new(crate::i18n::trf("{n} Online", &[("n", &group_digits(n))])).size(12.0).color(t.text_normal));
                                                    let (d, _) = ui.allocate_exact_size(vec2(20.0, 12.0), Sense::hover());
                                                    ui.painter().circle_filled(d.center(), 2.0, t.text_muted.gamma_multiply(0.5));
                                                    // Not one of yours: Discord's "Join Server" previews it.
                                                    if *joined {
                                                        ui.label(RichText::new(crate::i18n::tr("Discoverable Server")).size(12.0).color(t.text_normal));
                                                    } else {
                                                        let l = ui.add(Label::new(RichText::new(crate::i18n::tr("Join Server")).size(12.0).color(t.text_link)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                                                        if l.hovered() {
                                                            ui.painter().hline(l.rect.x_range(), l.rect.bottom() - 1.0, Stroke::new(1.0_f32, t.text_link));
                                                        }
                                                        if l.clicked() {
                                                            preview_guild = Some(*guild);
                                                        }
                                                    }
                                                }
                                                None => {
                                                    ui.label(RichText::new(crate::i18n::tr("Invite-Only Server")).size(12.0).color(t.text_normal));
                                                }
                                            }
                                        });
                                    });
                                });
                                // Not one of yours: up to 12 more of its stickers.
                                let more: Vec<(Id, u8, String)> = public
                                    .as_ref()
                                    .and_then(|g| g["stickers"].as_array())
                                    .map(|a| a.iter().take(13).filter_map(sticker_of).filter(|s| s.0 != id).take(12).collect())
                                    .unwrap_or_default();
                                if *joined || more.is_empty() {
                                    return;
                                }
                                ui.add_space(8.0);
                                toggle_more = ui
                                    .horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let l = ui.add(Label::new(RichText::new(crate::i18n::tr("Show More Stickers")).font(bold_font(12.0)).color(t.interactive_normal)).sense(Sense::click()));
                                        // Chevron down when open, right when closed.
                                        let chevron = if show_more { "\u{E70D}" } else { "\u{E76C}" };
                                        let c = ui.add(Label::new(RichText::new(chevron).font(icon_font(12.0)).color(t.interactive_normal)).sense(Sense::click()));
                                        l.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || c.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                                    })
                                    .inner;
                                if show_more {
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(4.0, 8.0);
                                        for (sid, fmt, name) in &more {
                                            let (r, resp) = ui.allocate_exact_size(vec2(36.0, 32.0), Sense::hover());
                                            let r = Rect::from_center_size(r.center(), vec2(32.0, 32.0));
                                            expression::paint_sticker(ui, r, *sid, *fmt, play && resp.hovered(), None);
                                            resp.on_hover_text(name);
                                        }
                                    });
                                }
                            });
                        }
                    }
                });
            });
        let mut close = false;
        if toggle_more {
            if let Some(p) = self.sticker_popout.as_mut() {
                p.show_more = !p.show_more;
            }
        }
        if view_pack {
            close = true;
            if let Some((ch, r)) = self.compose.composer_rect {
                self.toggle_expression(ch, crate::features::ExpressionTab::Stickers, r.right_top());
            }
        }
        if get_nitro {
            close = true;
            self.open_store_page(crate::features::StorePage::Nitro);
        }
        if let Some(g) = go_guild {
            close = true;
            self.select_guild(Some(g));
        }
        if let Some(g) = preview_guild {
            close = true;
            self.preview_guild(g);
        }
        if close || (area.response.clicked_elsewhere() && frame > opened + 1) || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.sticker_popout = None;
        }
    }
}

/// 1024 → "1,024".
pub(super) fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The pass a click off the emoji picker closed it in.
pub fn dismissed_id() -> egui::Id {
    egui::Id::new("emoji_picker_dismissed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dest(id: u64, label: &str, sub: &str, is_dm: bool, activity: Option<Id>) -> ForwardDest {
        ForwardDest {
            id: Id(id),
            label: label.into(),
            sub: sub.into(),
            avatar: None,
            guild_icon: None,
            guild_name: (!is_dm).then(|| sub.into()),
            kind: 0,
            is_dm,
            activity,
        }
    }

    #[test]
    fn forward_destinations_mix_dms_and_channels_by_recent_use() {
        let mut dests = vec![
            dest(5, "old dm", "", true, Some(Id::from_timestamp_ms(1_700_001_000_000))),
            dest(4, "#fresh", "Server", false, Some(Id::from_timestamp_ms(1_700_005_000_000))),
            dest(3, "visited dm", "", true, Some(Id::from_timestamp_ms(1_700_002_000_000))),
            dest(2, "#visited", "Server", false, None),
            dest(1, "recent dm", "", true, Some(Id::from_timestamp_ms(1_700_009_000_000))),
        ];
        sort_dests(&mut dests, &[Id(3), Id(2)]);
        let ids: Vec<u64> = dests.iter().map(|d| d.id.0).collect();
        assert_eq!(ids, vec![3, 2, 1, 4, 5]);
    }

    #[test]
    fn forward_search_matches_labels_and_servers() {
        assert!(matches_search("#general", "Rust Lounge", "gen"));
        assert!(matches_search("#general", "Rust Lounge", "lounge"));
        assert!(!matches_search("#general", "Rust Lounge", "voice"));
        assert!(matches_search("Ana", "", ""));
    }
}
