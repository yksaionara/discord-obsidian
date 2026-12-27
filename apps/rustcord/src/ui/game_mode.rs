//! RustCord's window while Game Mode is on (`crate::hibernate`): blank, or one chat as plain
//! text (names, times and words; no pictures, colours, emoji or animations), which costs next
//! to nothing to draw beside a game.

use super::button::{Button, Size};
use crate::app::{RustCord, Screen};
use crate::hibernate::{ForGame, GameMode, View};
use crate::i18n::{tr, trf};
use crate::style::Theme;
use discord::model::{channel_kind, Id, Message};
use eframe::egui::{self, Align, CentralPanel, Color32, Frame, Key, Label, Layout, RichText, ScrollArea, TextEdit, TopBottomPanel};

/// Messages the text chat shows.
const MESSAGES: usize = 50;
/// Chats its list offers.
const CHATS: usize = 20;

/// The most games listed under Settings > System > Game Mode.
const LISTED: usize = 12;

impl RustCord {
    /// Settings > System > Game Mode: a choice for single games, those with
    /// one first, then the ones seen in front or in Registered Games.
    pub(super) fn game_modes_ui(&mut self, ui: &mut egui::Ui, t: &Theme) {
        let mut games: Vec<(String, String)> = self.prefs.game_modes.iter().map(|g| (g.exe.clone(), g.name.clone())).collect();
        let known = self.overlay.seen.iter().map(|g| (&g.exe, &g.name)).chain(self.games.registered.iter().map(|g| (&g.exe, &g.name)));
        for (exe, name) in known {
            if games.len() < LISTED && !games.iter().any(|(e, _)| e == exe) {
                games.push((exe.clone(), if name.is_empty() { exe.clone() } else { name.clone() }));
            }
        }
        super::settings::subheading(ui, t, "Single games");
        if games.is_empty() {
            super::settings::note(ui, t, "Games you play show up here, each with a choice of its own, once Discord Obsidian has seen them while Game Mode or the Game Overlay is on.");
            return;
        }
        const MODES: [GameMode; 3] = [GameMode::Off, GameMode::Blank, GameMode::Text];
        for (exe, name) in games {
            let own = self.prefs.game_modes.iter().position(|g| g.exe == exe);
            let current = own.and_then(|i| MODES.iter().position(|m| *m == self.prefs.game_modes[i].mode)).map_or(0, |i| i + 1);
            let options = ["As for every game", "Change nothing", "Blank window", "One chat, text only"];
            let Some(i) = super::settings::choice_row(ui, t, &format!("game_mode:{exe}"), &name, &exe, &options, current) else { continue };
            self.prefs.game_modes.retain(|g| g.exe != exe);
            if let Some(mode) = i.checked_sub(1).map(|i| MODES[i]) {
                self.prefs.game_modes.push(ForGame { exe, name, mode });
            }
            self.save_prefs();
        }
    }

    pub fn game_mode_ui(&mut self, ctx: &egui::Context) {
        if self.hibernate.view() == View::Text && self.screen == Screen::Main {
            self.title_bar(ctx);
            self.text_chat_ui(ctx);
            return;
        }
        let t = &self.theme;
        CentralPanel::default().frame(Frame::none().fill(t.bg_tertiary.to_opaque())).show(ctx, |ui| {
            ui.centered_and_justified(|ui| {
                ui.add(Label::new(RichText::new(tr("Game Mode is on. Click to open Discord Obsidian.")).size(14.0).color(t.text_muted)).selectable(false));
            });
        });
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.hibernate.open();
            ctx.request_repaint();
        }
    }

    fn text_chat_ui(&mut self, ctx: &egui::Context) {
        let t = self.theme.clone();
        let fill = t.bg_primary.to_opaque();
        // (Onboarding hides a server's chats until it's done; a forum has posts, not messages.)
        let here = self.current_channel.filter(|c| !self.onboarding_covers_chat() && self.has_text_chat(*c));
        let mut pick = None;
        TopBottomPanel::top("game_mode_top").show_separator_line(false).frame(Frame::none().fill(fill).inner_margin(12.0)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let shown = here.map_or_else(|| tr("Pick a chat").to_string(), |c| self.chat_title(c));
                let width = (ui.available_width() * 0.45).clamp(120.0, 360.0);
                super::select::Select::from_id_salt("game_mode_chat").width(width).selected_text(shown).show_ui(ui, |ui| {
                    for id in self.text_chats() {
                        if super::select::option(ui, here == Some(id), self.chat_title(id)).clicked() {
                            pick = Some(id);
                        }
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Button::secondary("Open Discord Obsidian").size(Size::Sm).show(ui, &t).clicked() {
                        self.hibernate.open();
                        ctx.request_repaint();
                    }
                    if self.voice.is_some() {
                        if Button::secondary(if self.self_deaf { "Undeafen" } else { "Deafen" }).size(Size::Sm).show(ui, &t).clicked() {
                            self.toggle_self_deaf();
                        }
                        if Button::secondary(if self.self_mute || self.self_deaf { "Unmute" } else { "Mute" }).size(Size::Sm).show(ui, &t).clicked() {
                            self.toggle_self_mute();
                        }
                    }
                });
            });
        });
        if let Some(id) = pick {
            self.current_guild = self.store.channels.get(&id).and_then(|c| c.guild_id);
            self.select_channel(Some(id));
            ctx.request_repaint();
        }
        let Some(channel) = here else {
            CentralPanel::default().frame(Frame::none().fill(fill)).show(ctx, |_| {});
            return;
        };
        self.ensure_loaded(channel);
        self.text_chat_box(ctx, channel, fill);
        CentralPanel::default().frame(Frame::none().fill(fill).inner_margin(egui::Margin { left: 12.0, right: 4.0, top: 0.0, bottom: 0.0 })).show(ctx, |ui| {
            let out = ScrollArea::vertical().id_salt(("game_mode_chat", channel.0)).auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for line in self.text_lines(channel) {
                    if let Some((who, when)) = line.head {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.add(Label::new(RichText::new(who).font(crate::style::medium(15.0)).color(t.header_primary)).truncate());
                            ui.label(RichText::new(when).size(12.0).color(t.text_muted));
                        });
                    }
                    ui.add(Label::new(RichText::new(line.text).size(15.0).color(if line.quiet { t.text_muted } else { t.text_normal })).wrap());
                }
                ui.add_space(8.0);
            });
            // (What marks the chat read, as the ordinary message list tells it.)
            let at_bottom = out.state.offset.y + out.inner_rect.height() >= out.content_size.y - 8.0;
            ctx.data_mut(|d| d.insert_temp(egui::Id::new(("chat_at_bottom", channel.0)), at_bottom));
        });
    }

    /// The message box: one line, Enter sends.
    fn text_chat_box(&mut self, ctx: &egui::Context, channel: Id, fill: Color32) {
        if !self.store.channels.get(&channel).is_some_and(|c| self.store.can_send(c)) {
            return;
        }
        let t = self.theme.clone();
        TopBottomPanel::bottom("game_mode_box").show_separator_line(false).frame(Frame::none().fill(fill).inner_margin(12.0)).show(ctx, |ui| {
            let mut draft = self.drafts.remove(&channel).unwrap_or_default();
            let hint = trf("Message {name}", &[("name", &self.chat_title(channel))]);
            let field = Frame::none().fill(super::select::field_fill(&t)).rounding(8.0).inner_margin(egui::Margin::symmetric(12.0, 9.0));
            let typed = field
                .show(ui, |ui| ui.add(TextEdit::singleline(&mut draft).id_salt("game_mode_input").frame(false).desired_width(f32::INFINITY).font(egui::FontId::proportional(15.0)).text_color(t.text_normal).hint_text(egui::RichText::new(hint).color(t.text_muted))))
                .inner;
            if typed.changed() {
                self.nav_dirty.set(Some(std::time::Instant::now()));
            }
            if typed.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                typed.request_focus();
                if !draft.trim().is_empty() && self.send_plain(channel, draft.trim()) {
                    draft.clear();
                }
            }
            self.drafts.insert(channel, draft);
        });
    }

    /// Send `text` as typed. False (and a notice why) when it can't go out from here.
    fn send_plain(&mut self, channel: Id, text: &str) -> bool {
        // (A command would go out as an ordinary message: this box has no list of them.)
        if text.strip_prefix('/').is_some_and(|rest| rest.starts_with(char::is_alphabetic)) {
            self.toast(tr("Open Discord Obsidian to use commands."), true);
            return false;
        }
        if let Some((_, limit)) = super::chat::over_limit(text, self.store.me.as_ref().and_then(|u| u.premium_type)) {
            self.toast(trf("You\u{2019}ve hit the {limit} character count limit.", &[("limit", &limit.to_string())]), true);
            return false;
        }
        if let Some(left) = self.slowmode_left(channel) {
            self.toast(trf("Slowmode: you can send again in {n} s.", &[("n", &(left.as_secs() + 1).to_string())]), true);
            return false;
        }
        let content = self.resolve_mentions(&self.expand_shortcodes(text, channel), channel);
        // (A reply started in the full window isn't shown here, so it stays there.)
        let reply = self.reply.take();
        self.send_prepared(channel, content, Some(Vec::new()), None);
        self.reply = reply;
        true
    }

    fn has_text_chat(&self, id: Id) -> bool {
        self.store.channels.get(&id).is_some_and(|c| !self.store.is_hidden(c) && !matches!(c.kind, channel_kind::GUILD_CATEGORY | channel_kind::GUILD_FORUM | channel_kind::GUILD_MEDIA))
    }

    /// The chats to pick from: those opened last, then the newest direct messages.
    fn text_chats(&self) -> Vec<Id> {
        let mut chats: Vec<Id> = Vec::with_capacity(CHATS);
        for id in self.current_channel.iter().chain(&self.channel_history).chain(self.store.dm_list().iter()) {
            if chats.len() < CHATS && !chats.contains(id) && self.has_text_chat(*id) {
                chats.push(*id);
            }
        }
        chats
    }

    /// "#general (Server)", or who a direct message is with.
    fn chat_title(&self, id: Id) -> String {
        let Some(c) = self.store.channels.get(&id) else { return String::new() };
        let name = self.store.label(c);
        match c.guild_id.and_then(|g| self.store.guilds.get(&g)) {
            Some(g) => format!("#{} ({})", name.trim_start_matches('#'), g.guild.name),
            None => name,
        }
    }

    fn text_lines(&self, channel: Id) -> Vec<TextLine> {
        let Some(list) = self.store.messages.get(&channel).map(|m| &m.list) else { return Vec::new() };
        let guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        let mut last: Option<(Id, u64)> = None;
        let mut lines = Vec::with_capacity(MESSAGES);
        for m in list.iter().skip(list.len().saturating_sub(MESSAGES)) {
            let hidden = self.store.relationships.get(&m.author.id).is_some_and(|r| r.kind == 2 || r.user_ignored);
            if hidden || m.meta.deleted {
                continue;
            }
            let who = self.store.name_in(guild, Some(channel), &m.author);
            if let Some(text) = self.system_line(m) {
                last = None;
                lines.push(TextLine { head: None, text: text.replace(super::system_lines::WHO, &who), quiet: true });
                continue;
            }
            let at = m.id.0 >> 22;
            let grouped = last.is_some_and(|(author, t)| author == m.author.id && at.saturating_sub(t) < 7 * 60 * 1000);
            last = Some((m.author.id, at));
            let mut text = self.words_of(guild, channel, m);
            if m.meta.failed {
                text = format!("{text} ({})", tr("not sent"));
            }
            lines.push(TextLine { head: (!grouped).then(|| (who, super::short_time(&m.timestamp).to_string())), text, quiet: m.meta.pending || m.meta.failed });
        }
        lines
    }

    /// A message in words: its text, and the names of what else it carries.
    fn words_of(&self, guild: Option<Id>, channel: Id, m: &Message) -> String {
        let channel_name = |id: Id| self.store.channels.get(&id).map(|c| self.store.label(c));
        let text = |s: &str| plain(&self.readable_mentions(guild, channel, s), channel_name);
        let mut parts = vec![text(&m.content)];
        parts.extend(m.message_snapshots.iter().map(|s| text(&s.message.content)));
        parts.extend(m.embeds.iter().filter_map(|e| e.title.as_deref().or(e.description.as_deref())).map(text));
        parts.extend(m.attachments.iter().map(|a| a.filename.clone()));
        parts.extend(m.sticker_items.iter().map(|s| s.name.clone()));
        parts.retain(|p| !p.trim().is_empty());
        if parts.is_empty() {
            return tr("(Open Discord Obsidian to see this message)").to_string();
        }
        parts.join("\n")
    }
}

struct TextLine {
    /// Who and when; none under the same person's message just before.
    head: Option<(String, String)>,
    text: String,
    /// A notice, or a message still on its way.
    quiet: bool,
}

/// `text` with custom emoji and channel links by name, and spoilers covered.
fn plain(text: &str, channel_name: impl Fn(Id) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(['<', '|']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some((_, after)) = rest.strip_prefix("||").and_then(|r| r.split_once("||")).filter(|(inside, _)| !inside.is_empty()) {
            out.push_str("(");
            out.push_str(tr("spoiler"));
            out.push(')');
            rest = after;
            continue;
        }
        let named = rest.strip_prefix('<').and_then(|r| r.split_once('>')).and_then(|(tag, after)| {
            if let Some(id) = tag.strip_prefix('#').and_then(|id| id.parse().ok()) {
                return Some((format!("#{}", channel_name(Id(id))?.trim_start_matches('#')), after));
            }
            let (name, id) = tag.strip_prefix("a:").or_else(|| tag.strip_prefix(':'))?.split_once(':')?;
            id.parse::<u64>().ok()?;
            Some((format!(":{name}:"), after))
        });
        match named {
            Some((name, after)) => {
                out.push_str(&name);
                rest = after;
            }
            None => {
                out.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_reads_as_words() {
        let name = |id: Id| (id == Id(5)).then(|| "general".to_string());
        assert_eq!(plain("hi <:wave:123> <a:dance:45>!", name), "hi :wave: :dance:!");
        assert_eq!(plain("see <#5> and <#6>", name), "see #general and <#6>");
        assert_eq!(plain("he ||dies|| at the end", name), "he (spoiler) at the end");
        for same in ["a < b || c", "1 <2> 3", "||||", "<", "|", "é<ü"] {
            assert_eq!(plain(same, name), same);
        }
    }
}
