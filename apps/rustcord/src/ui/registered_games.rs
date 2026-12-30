//! Settings → Registered Games, as in Discord's desktop app: the game detected
//! now, "Add it!" for a running program Discord's list doesn't know, and the
//! games added or detected here, each with a switch. The detection itself
//! is `crate::games`.

use super::select::{field_fill, option, Select};
use super::settings::{action_button, heading, note, primary_button, related, secondary_button, subheading, switch, toggle_row, ButtonKind};
use crate::app::{RustCord, SettingsTab};
use crate::backend::Command;
use crate::games::{Playing, Registered};
use crate::i18n::tr;
use crate::style::{medium, overlay, Theme};
use eframe::egui::{self, Align, Color32, Frame, Layout, Margin, RichText, Sense, Stroke, TextEdit, Ui};

/// Discord's green ("Now playing!").
const GREEN: Color32 = Color32::from_rgb(0x23, 0xa5, 0x5a);

impl RustCord {
    /// Game detection, each frame: always on, as in Discord's desktop app
    /// (never in the demo or with Rencord's DoNotTrack), and what its thread found.
    pub fn games_tick(&mut self) {
        let on = !self.demo && !self.do_not_track();
        if on != self.games.on {
            if on {
                self.games.start(&self.ctx);
            } else {
                self.stop_play_reports();
                self.games.stop();
            }
            self.sync_detected_game();
        }
        if !on {
            return;
        }
        let polled = self.games.poll();
        if let Some(etag) = polled.list_due {
            self.backend.send(Command::FetchDetectables(etag));
        }
        if polled.playing {
            self.sync_detected_game();
        }
        self.play_reports_tick();
        // Discord's "Automatically enable Streamer Mode if OBS or XSplit are
        // running": on when one starts, off when the last one quits.
        if let Some(running) = polled.streamer_tools.filter(|_| self.prefs.streamer_auto) {
            if self.prefs.streamer_mode != running {
                self.prefs.streamer_mode = running;
                self.save_prefs();
            }
        }
    }

    /// "Add my games to Recent Activity", each frame: Discord is told of the
    /// game being played as its desktop app tells it.
    fn play_reports_tick(&mut self) {
        if !self.prefs.experiments.game_reports {
            if self.games.reports.any() {
                self.stop_play_reports();
            }
            return;
        }
        // (Not before the first look: a game from RustCord's last run may still be running.)
        if self.conn != crate::app::ConnState::Online || !self.games.looked {
            return;
        }
        let Some(me) = self.store.me_id() else { return };
        let mut reports = std::mem::take(&mut self.games.reports);
        let due = reports.due(me.0, self.games.playing.as_ref(), chrono::Utc::now().timestamp_millis(), || self.around_game());
        self.games.reports = reports;
        self.send_play_reports(due);
    }

    fn stop_play_reports(&mut self) {
        let Some(me) = self.store.me_id() else { return };
        let mut reports = std::mem::take(&mut self.games.reports);
        let closed = reports.stop(me.0, chrono::Utc::now().timestamp_millis(), || self.around_game());
        self.send_play_reports(closed);
    }

    fn around_game(&self) -> crate::play_time::Around {
        crate::play_time::Around {
            share: self.sharing_activity() && self.store.chosen_status != "invisible",
            voice_channel: self.voice.as_ref().map(|v| v.channel.to_string()),
            session: self.gateway_session.clone(),
        }
    }

    fn send_play_reports(&mut self, reports: Vec<(String, serde_json::Value)>) {
        for (id, body) in reports {
            let tag = format!("{}{id}", crate::play_time::REPORT_TAG);
            self.api(&tag, reqwest::Method::POST, "/activities", Some(body));
        }
    }

    /// Rencord's AutoDNDWhilePlaying, each frame: another status while a
    /// game runs, and yours back when it ends.
    pub fn auto_game_status_tick(&mut self) {
        use rencord::plugins::auto_dnd_while_playing as auto;
        let to = self.rencord.enabled(auto::ID).map(|p| p.settings.text(auto::STATUS));
        if to.is_none() && self.prefs.auto_status.is_empty() {
            return;
        }
        // (Nor while a change is on its way: a refused one puts yours back.)
        if self.demo || self.conn != crate::app::ConnState::Online || self.status_undo.is_some() || self.store.chosen_status.is_empty() {
            return;
        }
        let Some(me) = self.store.me_id() else { return };
        let playing = match self.games.on && to.is_some() {
            true => self.games.looked.then_some(self.games.playing.is_some()),
            false => Some(false),
        };
        let kept = self.prefs.auto_status.iter().find(|(account, _)| *account == me).map(|(_, c)| c.clone());
        let mut changed = kept.clone();
        let set = auto::step(&mut self.auto_status_seen, &mut changed, &self.store.chosen_status, playing, to.as_deref().unwrap_or_default());
        if changed != kept {
            self.prefs.auto_status.retain(|(account, _)| *account != me);
            self.prefs.auto_status.extend(changed.map(|c| (me, c)));
            self.save_prefs();
        }
        let Some(status) = set else { return };
        // (Refused when it was put back: again in a while, not every frame.)
        if playing == Some(false) {
            if self.auto_status_tried.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(5 * 60)) {
                return;
            }
            self.auto_status_tried = Some(std::time::Instant::now());
        } else {
            self.auto_status_tried = None;
        }
        self.set_status(&status, self.store.my_custom.clone());
    }

    /// Put the game detected running in your presence, unless "Share my
    /// activity" is off. Only sends when it changed.
    pub fn sync_detected_game(&mut self) {
        let share = self.sharing_activity();
        let now = self.games.playing.as_ref().filter(|_| share).map(Playing::activity);
        if self.games.sent.as_ref() == Some(&now) {
            return;
        }
        // (Nothing to clear on a fresh session.)
        let fresh = self.games.sent.is_none() && now.is_none();
        self.games.sent = Some(now.clone());
        if !fresh {
            self.backend.send(Command::DetectedGame(now));
        }
    }

    pub(super) fn registered_games_tab(&mut self, ui: &mut Ui, t: &Theme) {
        heading(ui, t, "Registered Games");
        self.current_game(ui, t);
        ui.add_space(12.0);
        self.add_game(ui, t);
        if self.do_not_track() {
            ui.add_space(8.0);
            note(ui, t, "The Rencord plugin DoNotTrack is on, so Discord Obsidian doesn't look for games.");
        } else if !self.discord_setting("show_current_game", true) {
            ui.add_space(8.0);
            note(ui, t, "Share my activity is off in Activity Privacy, so the game you're playing isn't shown to others.");
        }
        ui.add_space(24.0);
        let desc = "Tells Discord which game Discord Obsidian found and for how long you play it, as Discord's desktop app does, so that it appears under Recent Activity on your profile. Discord's website doesn't do this.";
        if let Some(on) = toggle_row(ui, t, "Add my games to Recent Activity", desc, self.prefs.experiments.game_reports) {
            self.prefs.experiments.game_reports = on;
            self.save_prefs();
        }
        ui.add_space(8.0);
        subheading(ui, t, "Added Games");
        note(ui, t, "When and how long you played is kept on this computer only.");
        ui.add_space(8.0);
        self.added_games(ui, t);
        ui.add_space(16.0);
        if related(ui, t, "activity", "Activity Privacy", "Control how your game and app activity is shared – what's visible and who sees it.") {
            self.settings_tab = SettingsTab::ActivityPrivacy;
        }
    }

    /// The game detected now, or "No game detected".
    fn current_game(&self, ui: &mut Ui, t: &Theme) {
        let playing = self.games.playing.as_ref();
        let (fill, edge) = if playing.is_some() { (GREEN.gamma_multiply(0.1), GREEN.gamma_multiply(0.6)) } else { (overlay(0.04), t.border_subtle) };
        Frame::none().fill(fill).stroke(Stroke::new(1.0_f32, edge)).rounding(8.0).inner_margin(Margin::same(16.0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match playing {
                Some(p) => {
                    ui.label(RichText::new(tr("Now playing!")).font(medium(12.0)).color(GREEN));
                    ui.add_space(2.0);
                    ui.add(egui::Label::new(RichText::new(&p.name).font(medium(16.0)).color(t.header_primary)).wrap());
                    ui.label(RichText::new(&p.exe).size(13.0).color(t.text_muted));
                }
                None => {
                    ui.label(RichText::new(tr("No game detected")).font(medium(16.0)).color(t.header_primary));
                    ui.add_space(2.0);
                    ui.label(RichText::new(tr("What are you playing?!")).size(14.0).color(t.text_muted));
                }
            }
        });
    }

    /// "Not seeing your game? Add it!": a running program, and the name it shows as.
    fn add_game(&mut self, ui: &mut Ui, t: &Theme) {
        let Some((picked, name)) = self.games.adding.as_mut() else {
            let mut open = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr("Not seeing your game?")).size(14.0).color(t.text_muted));
                let link = ui.add(egui::Label::new(RichText::new(tr("Add it!")).size(14.0).color(t.text_link)).selectable(false).sense(Sense::click()));
                open = link.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            });
            if open {
                self.games.adding = Some((None, String::new()));
                self.games.ask_programs();
            }
            return;
        };
        let programs = self.games.programs.as_deref().unwrap_or_default();
        let (mut add, mut cancel) = (false, false);
        ui.horizontal_wrapped(|ui| {
            let shown = picked.as_ref().and_then(|exe| programs.iter().find(|p| &p.exe == exe)).map_or_else(|| tr("Select...").to_string(), |p| format!("{} ({})", p.title, p.exe));
            Select::from_id_salt("registered_games_program").width(260.0).selected_text(shown).show_ui(ui, |ui| {
                for p in programs {
                    if option(ui, picked.as_deref() == Some(p.exe.as_str()), format!("{} ({})", p.title, p.exe)).clicked() {
                        *picked = Some(p.exe.clone());
                        *name = p.title.clone();
                    }
                }
            });
            Frame::none().fill(field_fill(t)).stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(8.0).inner_margin(Margin::symmetric(10.0, 8.0)).show(ui, |ui| {
                ui.add(TextEdit::singleline(name).frame(false).hint_text(tr("Name")).desired_width(160.0));
            });
            add = primary_button(ui, t, "Add Game").clicked() && picked.is_some() && !name.trim().is_empty();
            cancel = secondary_button(ui, t, "Cancel").clicked();
        });
        if add {
            let exe = picked.take().unwrap_or_default();
            let name = name.trim().to_string();
            let games = &mut self.games;
            games.registered.retain(|g| g.application_id.is_some() || g.exe != exe);
            games.registered.insert(0, Registered { exe, name, application_id: None, off: false });
            games.changed();
        }
        if add || cancel {
            self.games.adding = None;
            self.games.programs = None;
        }
    }

    /// The games added or detected here: name and program, a switch for
    /// whether it's detected, and Remove.
    fn added_games(&mut self, ui: &mut Ui, t: &Theme) {
        if self.games.registered.is_empty() {
            note(ui, t, "No games added");
            return;
        }
        let (mut toggled, mut removed, mut overlay_toggled) = (None, None, None);
        let times = crate::games::lock(&self.games.times);
        let now = chrono::Local::now();
        for (i, g) in self.games.registered.iter().enumerate() {
            let running = self.games.playing.as_ref().is_some_and(|p| p.application_id == g.application_id && (g.application_id.is_some() || p.exe == g.exe));
            let played = times.find(g.application_id.as_deref(), &g.exe).map(|p| played_line(p, running, now));
            Frame::none().fill(overlay(0.04)).stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(8.0).inner_margin(Margin::same(14.0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let text_w = (ui.available_width() - 170.0).max(80.0);
                    ui.vertical(|ui| {
                        ui.set_width(text_w);
                        ui.add(egui::Label::new(RichText::new(&g.name).font(medium(16.0)).color(t.header_primary)).truncate());
                        let line = played.as_deref().unwrap_or(&g.exe);
                        ui.add(egui::Label::new(RichText::new(line).size(13.0).color(t.text_muted)).wrap()).on_hover_text(&g.exe);
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if action_button(ui, t, "Remove", ButtonKind::CriticalSecondary).clicked() {
                            removed = Some(i);
                        }
                        ui.add_space(12.0);
                        let mut on = !g.off;
                        if switch(ui, t, &mut on).changed() {
                            toggled = Some((i, !on));
                        }
                        // The game overlay over this game (Discord's "Overlay: On / Off").
                        if cfg!(windows) {
                            ui.add_space(8.0);
                            if overlay_button(ui, t, self.voice_ui.prefs.overlay_on_for(&g.exe)).clicked() {
                                overlay_toggled = Some(i);
                            }
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
        drop(times);
        if let Some((i, off)) = toggled {
            self.games.registered[i].off = off;
            self.games.changed();
        }
        if let Some(i) = overlay_toggled {
            let g = &self.games.registered[i];
            self.voice_ui.prefs.toggle_overlay_for(&g.exe, &g.name);
            self.voice_ui.changed();
        }
        if let Some(i) = removed {
            self.games.registered.remove(i);
            self.games.changed();
        }
    }
}

/// When a game was last played and for how long lately: "Last played 3 hours
/// ago · 5.2h in the last 7 days · 12h in the last 14 days".
fn played_line(p: &crate::play_time::Played, running: bool, now: chrono::DateTime<chrono::Local>) -> String {
    use crate::play_time::{day, short};
    let mut parts = vec![if running {
        tr("Now playing!").to_string()
    } else {
        crate::i18n::trf("Last played {when}", &[("when", &super::relative_time(p.last - now.timestamp()))])
    }];
    let today = day(now);
    for (days, text) in [(7, "{time} in the last 7 days"), (14, "{time} in the last 14 days")] {
        let secs = p.over(days, today);
        if secs >= 60 {
            parts.push(crate::i18n::trf(text, &[("time", &short(secs))]));
        }
    }
    parts.join(" \u{b7} ")
}

/// A game's overlay button: the overlay icon, green while the overlay shows
/// over the game (also in Settings > Game Overlay > Games).
pub(super) fn overlay_button(ui: &mut Ui, t: &Theme, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), Sense::click());
    let resp = resp.on_hover_text(if on { tr("Overlay: On") } else { tr("Overlay: Off") }).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, overlay(0.06));
    }
    let color = if on { GREEN } else { t.text_muted };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, crate::style::icon::DESKTOP, crate::style::icon_font(20.0), color);
    if !on {
        // Struck through while off.
        let c = rect.center();
        ui.painter().line_segment([c + egui::vec2(-9.0, 9.0), c + egui::vec2(9.0, -9.0)], Stroke::new(2.0_f32, color));
    }
    resp
}
