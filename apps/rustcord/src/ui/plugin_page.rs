//! Settings → Rencord Plugins. The page opens on a box for each category;
//! a box opens its plugins as tiles, three to a row, and a tile opens the
//! plugin's settings in a window of their own. What's typed in the search
//! box is looked for in every category at once.

use super::button::{Button, Size};
use super::plugin_search::{self, Filter, Hit, Place, Section};
use super::settings::{heading, note, open_folder, setting_widget};
use super::soundboard::MicApps;
use super::toggle_switch;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{bold_font, icon, icon_font, overlay, Theme};
use eframe::egui::{self, pos2, text::LayoutJob, vec2, Align, Align2, Color32, CursorIcon, FontId, Galley, Key, Layout, Painter, Rect, RichText, Sense, Stroke, Ui, UiBuilder};
use rencord::{Category, Entry, SettingDef, SettingValue};
use std::sync::Arc;

/// The space between boxes, and between tiles.
const GAP: f32 = 12.0;
/// The narrowest a box or tile gets before a row holds one fewer.
const MIN_W: f32 = 200.0;
/// A category box's height.
const BOX_H: f32 = 136.0;
/// A plugin tile's height.
const TILE_H: f32 = 156.0;
/// The space inside a box or tile.
const PAD: f32 = 14.0;
/// The plugin window's width.
const WINDOW_W: f32 = 460.0;

/// A category's name, what's in it and its icon.
fn about(section: Section) -> (&'static str, &'static str, &'static str) {
    match section {
        Section::Category(c) => match c {
            Category::Chat => ("Messages", "Writing, sending and reading messages.", icon::CHAT),
            Category::Appearance => ("Appearance", "Names, tags, indicators and the server list.", icon::EYE),
            Category::ServersAndChannels => ("Servers & Channels", "Member counts, server details and hidden channels.", icon::HASH),
            Category::FriendsAndProfiles => ("Friends & Profiles", "Friends, friend requests and profiles.", icon::FRIENDS),
            Category::VoiceAndVideo => ("Voice & Video", "Calls, voice channels and voice messages.", icon::VOICE),
            Category::Media => ("Media", "Images, GIFs, uploads and music.", icon::GIF),
            Category::PrivacyAndSafety => ("Privacy & Safety", "What you share, and what you'd rather not see.", icon::SHIELD),
            Category::Utility => ("Utility", "Handy shortcuts and tools.", icon::BOLT),
        },
        Section::External => ("Your Plugins", "Plugins you added yourself, run in a sandbox.", icon::PLUGIN),
    }
}

/// What a frame on the page asked for, done once it's drawn.
#[derive(Default)]
struct Asked {
    rpc: Option<(usize, super::rpc_profiles::Change)>,
    /// Plugins switched on or off, by index.
    toggles: Vec<(usize, bool)>,
    /// Settings changed: the plugin's index, the setting and its new value.
    changes: Vec<(usize, &'static str, SettingValue)>,
    /// A plugin's window to open.
    window: Option<&'static str>,
}

impl RustCord {
    pub(super) fn plugins_tab(&mut self, ui: &mut Ui, t: &Theme) {
        heading(ui, t, "Rencord Plugins");
        ui.label(RichText::new(tr("Discord Obsidian's built-in mod system. Plugins tagged \"Vencord port\" work like the Vencord plugin with the same name.")).color(t.text_muted));
        ui.add_space(12.0);
        if self.rencord.paused() {
            super::settings::note(ui, t, "Safe Mode is on: no plugin runs until Discord Obsidian restarts. Turn off the one that causes trouble here; the others come back with the restart.");
            ui.add_space(12.0);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            self.plugin_search.profiles.open |= Button::secondary("Plugin Profiles…").size(Size::Sm).show(ui, t).clicked();
            self.plugin_search.used |= Button::secondary("Resource Use…").size(Size::Sm).show(ui, t).clicked();
        });
        ui.add_space(12.0);
        self.plugin_profiles(ui.ctx(), t);
        self.plugin_use(ui.ctx(), t);
        // (The plugins from files are counted on the front page: look for them.)
        if !self.rencord.external.scanned {
            if let Some(dir) = crate::paths::config_dir() {
                self.rencord.external.reload(&dir.join("plugins"));
            }
        }
        // The search box and filter, then the suggestions under the box.
        let entries = self.rencord.entries();
        let field = self.plugin_search.bar(ui, t, entries);
        // An Escape the box left (it clears its text first) goes back to the
        // front; an open plugin window takes its own.
        let back_key = self.plugin_search.window.is_none() && !self.plugin_search.profiles.open && !self.plugin_search.used && !ui.ctx().memory(|m| m.any_popup_open()) && ui.input(|i| i.key_pressed(Key::Escape));
        let hits = self.plugin_search.results(entries);
        self.plugin_search.suggestions(ui, t, field, entries, &hits);
        let words = plugin_search::words(&self.plugin_search.query);
        let filter = self.plugin_search.filter;
        let total = entries.len();
        let summary = if words.is_empty() && filter == Filter::All {
            trf("Plugins: {total} · Enabled: {enabled}", &[("total", &total), ("enabled", &entries.iter().filter(|e| e.on()).count())])
        } else {
            trf("Plugins: {shown} of {total}", &[("shown", &hits.len()), ("total", &total)])
        };
        ui.add_space(8.0);
        ui.label(RichText::new(summary).size(12.0).color(t.text_muted));
        ui.add_space(12.0);

        let mut asked = Asked::default();
        // Searching (or filtering on the front): what's found, from every
        // category. The open category waits underneath for the search to end.
        if !words.is_empty() || (filter != Filter::All && self.plugin_search.open.is_none()) {
            if hits.is_empty() {
                self.nothing_found(ui, t, !words.is_empty());
            } else {
                tiles(ui, t, &self.plugin_search, entries, &hits, &words, true, &mut asked);
            }
        } else {
            match self.plugin_search.open {
                None => {
                    if let Some(section) = front(ui, t, entries, &self.rencord.external) {
                        self.plugin_search.open = Some(section);
                    }
                }
                Some(section) => {
                    if back_row(ui, t, section) || back_key {
                        self.plugin_search.open = None;
                    }
                    match section {
                        Section::Category(c) => {
                            let found: Vec<Hit> = hits.iter().filter(|h| entries[h.index].meta.category == c).cloned().collect();
                            if found.is_empty() {
                                self.nothing_found(ui, t, false);
                            } else {
                                tiles(ui, t, &self.plugin_search, entries, &found, &words, false, &mut asked);
                            }
                        }
                        Section::External => external_plugins(ui, t, &mut self.rencord.external),
                    }
                }
            }
        }

        // The open plugin's window.
        let entries = self.rencord.entries();
        if let Some(id) = self.plugin_search.window {
            match entries.iter().position(|e| e.meta.id == id) {
                Some(i) => {
                    // (The message log opens over it, and takes the keys and clicks.)
                    let covered = super::message_log::is_open(ui.ctx());
                    if plugin_window(ui.ctx(), t, i, &entries[i], &words, &mut self.soundboard.mic_apps, &mut asked) && !covered {
                        self.plugin_search.window = None;
                    }
                }
                None => self.plugin_search.window = None,
            }
        }
        if asked.window.is_some() {
            self.plugin_search.window = asked.window;
        }
        if let Some((i, change)) = asked.rpc {
            self.switch_rpc(i, change);
        }
        let mut custom_rpc_changed = false;
        let changed = !asked.changes.is_empty();
        for (i, on) in asked.toggles {
            self.switch_plugin(i, on);
        }
        for (i, key, value) in asked.changes {
            if self.rencord.entries().get(i).is_some_and(|e| e.meta.id == rencord::plugins::custom_rpc::ID) {
                custom_rpc_changed = true;
            }
            self.rencord.set_setting(i, key, value);
        }
        if changed {
            self.apply_audio_plugins();
        }
        if custom_rpc_changed {
            self.custom_rpc_refresh();
        }
    }

    /// Turn plugin number `i` on or off, with what hangs on it.
    pub(super) fn switch_plugin(&mut self, i: usize, on: bool) {
        self.rencord.set_enabled(i, on);
        let id = self.rencord.entries().get(i).map_or("", |e| e.meta.id);
        if on && id == "UserHistory" {
            self.history_contacts(true);
        }
        // (Switched off, the Spotify player forgets what it showed.)
        if !on && id == rencord::plugins::spotify_controls::ID {
            self.spotify_panel = Default::default();
        }
        self.apply_audio_plugins();
        if id == rencord::plugins::custom_rpc::ID {
            self.custom_rpc_refresh();
        }
    }

    /// Nothing to show: why, and the way back to everything.
    fn nothing_found(&mut self, ui: &mut Ui, t: &Theme, searching: bool) {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            let why = if searching { "No plugins match your search." } else { "No plugins match this filter." };
            ui.label(RichText::new(tr(why)).size(15.0).color(t.header_secondary));
            ui.add_space(10.0);
            if searching && Button::secondary("Clear search").size(Size::Sm).show(ui, t).clicked() {
                self.plugin_search.query.clear();
            }
            if self.plugin_search.filter != Filter::All && Button::secondary("Show all plugins").size(Size::Sm).show(ui, t).clicked() {
                self.plugin_search.filter = Filter::All;
            }
        });
    }
}

/// How many boxes fit side by side in `width`: three at most.
fn columns(width: f32) -> usize {
    (((width + GAP) / (MIN_W + GAP)).floor() as usize).clamp(1, 3)
}

/// Room for `n` cells of `height` across the page, three (or fewer) to a
/// row: each cell's rect.
fn grid(ui: &mut Ui, n: usize, height: f32) -> Vec<Rect> {
    let width = ui.available_width();
    let cols = columns(width);
    let w = (width - GAP * (cols - 1) as f32) / cols as f32;
    let rows = n.div_ceil(cols);
    let (area, _) = ui.allocate_exact_size(vec2(width, rows as f32 * (height + GAP)), Sense::hover());
    (0..n).map(|i| Rect::from_min_size(area.min + vec2((i % cols) as f32 * (w + GAP), (i / cols) as f32 * (height + GAP)), vec2(w, height))).collect()
}

/// A box or tile's card, lighter while the pointer is on it.
fn card(p: &Painter, t: &Theme, rect: Rect, hover: f32) {
    p.rect_filled(rect, 8.0, t.bg_secondary);
    if hover > 0.0 {
        p.rect_filled(rect, 8.0, overlay(0.05 * hover));
    }
    p.rect_stroke(rect.shrink(0.5), 8.0, Stroke::new(1.0_f32, overlay(0.06 + 0.1 * hover)));
}

/// `job` laid out in `rows` lines at most, "…" where it's cut.
fn fit(ui: &Ui, mut job: LayoutJob, rows: usize) -> Arc<Galley> {
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    ui.fonts(|f| f.layout_job(job))
}

/// The front of the page: a box for each category and one for the plugins
/// from files. Returns the one clicked.
fn front(ui: &mut Ui, t: &Theme, entries: &[Entry], external: &rencord::wasm::External) -> Option<Section> {
    let sections: Vec<Section> = Category::ALL.into_iter().map(Section::Category).chain([Section::External]).collect();
    let mut picked = None;
    for (section, rect) in sections.iter().zip(grid(ui, sections.len(), BOX_H)) {
        let (total, enabled) = match section {
            Section::Category(c) => {
                let mine = entries.iter().filter(|e| e.meta.category == *c);
                (mine.clone().count(), mine.filter(|e| e.on()).count())
            }
            Section::External => (external.entries().len(), external.entries().iter().filter(|e| e.enabled()).count()),
        };
        if section_box(ui, t, rect, *section, total, enabled) {
            picked = Some(*section);
        }
    }
    picked
}

/// A category's box: its icon, name, what's in it and how many are on.
fn section_box(ui: &mut Ui, t: &Theme, rect: Rect, section: Section, total: usize, enabled: usize) -> bool {
    let (name, blurb, glyph) = about(section);
    let id = egui::Id::new(("plugin_section", section));
    let resp = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let hover = ui.ctx().animate_bool_with_time(id.with("hover"), resp.hovered(), 0.12);
    let p = ui.painter();
    card(p, t, rect, hover);
    let inner = rect.shrink(16.0);
    let badge = Rect::from_min_size(inner.min, vec2(36.0, 36.0));
    p.rect_filled(badge, 10.0, t.accent.gamma_multiply(0.18));
    p.text(badge.center(), Align2::CENTER_CENTER, glyph, icon_font(18.0), t.accent);
    let x = badge.right() + 12.0;
    let title = fit(ui, LayoutJob::simple(tr(name).to_string(), bold_font(16.0), t.header_primary, inner.right() - x), 1);
    p.galley(pos2(x, badge.center().y - title.size().y / 2.0), title, t.header_primary);
    let what = fit(ui, LayoutJob::simple(tr(blurb).to_string(), FontId::proportional(13.0), t.text_muted, inner.width()), 2);
    p.galley(pos2(inner.left(), badge.bottom() + 10.0), what, t.text_muted);
    // The counts, and an arrow beside them that nudges along under the pointer.
    let count = trf("Plugins: {total} · Enabled: {enabled}", &[("total", &total), ("enabled", &enabled)]);
    let count = fit(ui, LayoutJob::simple(count, FontId::proportional(12.0), t.header_secondary, inner.width() - 24.0), 1);
    let mid = inner.bottom() - count.size().y / 2.0;
    p.galley(pos2(inner.left(), mid - count.size().y / 2.0), count, t.header_secondary);
    let arrow = pos2(inner.right() - 6.0 + 3.0 * hover, mid);
    p.text(arrow, Align2::CENTER_CENTER, icon::CHEVRON_SMALL_RIGHT, icon_font(14.0), if hover > 0.5 { t.interactive_hover } else { t.interactive_normal });
    resp.clicked()
}

/// Above an open category: the way back, its icon and name, what's in it.
fn back_row(ui: &mut Ui, t: &Theme, section: Section) -> bool {
    let (name, blurb, glyph) = about(section);
    let mut back = false;
    ui.horizontal(|ui| {
        back = Button::secondary("Back").icon(icon::ARROW_LEFT).size(Size::Sm).show(ui, t).clicked();
        ui.add_space(8.0);
        ui.label(RichText::new(glyph).font(icon_font(18.0)).color(t.accent));
        ui.label(RichText::new(tr(name)).font(bold_font(18.0)).color(t.header_primary));
    });
    ui.add_space(4.0);
    ui.label(RichText::new(tr(blurb)).color(t.text_muted));
    ui.add_space(12.0);
    back
}

/// Plugins as tiles, three to a row; `with_category` names each one's
/// category (in search results).
#[allow(clippy::too_many_arguments)]
fn tiles(ui: &mut Ui, t: &Theme, search: &plugin_search::PluginSearch, entries: &[Entry], hits: &[Hit], words: &[String], with_category: bool, asked: &mut Asked) {
    for (hit, rect) in hits.iter().zip(grid(ui, hits.len(), TILE_H)) {
        let (i, e) = (hit.index, &entries[hit.index]);
        let (open, toggled) = tile(ui, t, rect, e, hit, words, with_category);
        if open {
            asked.window = Some(e.meta.id);
        }
        if let Some(on) = toggled {
            asked.toggles.push((i, on));
        }
        // Picked from the suggestions: a ring that fades.
        let glow = search.glow(ui.ctx(), e.meta.id);
        if glow > 0.0 {
            ui.painter().rect_stroke(rect.shrink(1.0), 7.0, Stroke::new(2.0_f32, t.accent.gamma_multiply(glow)));
        }
    }
}

/// A plugin's tile: its tags and switch, its name, what it does (and the
/// setting the search found) and who made it. Returns whether it was clicked
/// (to open its window) and the switch's new state if it was flipped.
fn tile(ui: &mut Ui, t: &Theme, rect: Rect, e: &Entry, hit: &Hit, words: &[String], with_category: bool) -> (bool, Option<bool>) {
    let id = egui::Id::new(("plugin_tile", e.meta.id));
    let resp = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let hover = ui.ctx().animate_bool_with_time(id.with("hover"), resp.hovered(), 0.12);
    let p = ui.painter().clone();
    card(&p, t, rect, hover);
    let inner = rect.shrink(PAD);
    // The switch, top right (over the card, so it takes its own clicks).
    let switch = Rect::from_min_size(pos2(inner.right() - 40.0, inner.top() - 1.0), vec2(40.0, 24.0));
    let mut on = e.on();
    let toggled = toggle_switch(&mut ui.new_child(UiBuilder::new().max_rect(switch)), &mut on, t).changed().then_some(on);
    // Its tags, on a line of their own: who made it takes all of the last one.
    let (mut x, end) = (inner.left(), switch.left() - 10.0);
    if e.meta.vencord_equivalent.is_some() {
        x = chip(ui, &p, (x, end), inner.top() + 8.0, tr(" Vencord port ").trim(), t.accent, Color32::WHITE) + 6.0;
    }
    if with_category {
        x = chip(ui, &p, (x, end), inner.top() + 8.0, tr(about(Section::Category(e.meta.category)).0), overlay(0.12), t.header_secondary);
    }
    // (The name goes under them, clear of the switch, or up beside it.)
    let (top, room) = if x > inner.left() { (inner.top() + 20.0, inner.width()) } else { (inner.top(), end - inner.left()) };
    let name = fit(ui, plugin_search::marked(t, e.meta.name, words, true, bold_font(15.0), t.header_primary, room), 1);
    p.galley(pos2(inner.left(), top + 11.0 - name.size().y / 2.0), name, t.header_primary);
    // What it does, or why it stopped; above the bottom line, the setting the
    // search found.
    let found = (hit.place == Place::Setting && !words.is_empty()).then(|| hit.settings.first().and_then(|&s| e.settings.defs().get(s))).flatten();
    let (text, color) = match &e.crashed {
        Some(c) => (c.as_str(), t.danger),
        None => (tr(e.meta.description), t.text_muted),
    };
    let what = fit(ui, plugin_search::marked(t, text, words, false, FontId::proportional(13.0), color, inner.width()), if found.is_some() { 2 } else { 3 });
    p.galley(pos2(inner.left(), top + 32.0), what, color);
    let mid = inner.bottom() - 8.0;
    if let Some(def) = found {
        let line = trf("Setting: {name}", &[("name", &tr(def.label))]);
        let g = fit(ui, plugin_search::marked(t, &line, words, false, FontId::proportional(12.0), t.header_secondary, inner.width()), 1);
        p.galley(pos2(inner.left(), mid - 21.0 - g.size().y / 2.0), g, t.header_secondary);
    }
    // The bottom line: who made it.
    let mut right = inner.right();
    if !e.settings.defs().is_empty() {
        p.text(pos2(right - 7.0, mid), Align2::CENTER_CENTER, icon::SETTINGS, icon_font(14.0), if hover > 0.5 { t.interactive_hover } else { t.interactive_normal });
        right -= 22.0;
    }
    let line = trf("by {authors}", &[("authors", &e.meta.authors.join(" & "))]);
    let g = fit(ui, plugin_search::marked(t, &line, words, false, FontId::proportional(12.0), t.text_muted, right - inner.left()), 1);
    p.galley(pos2(inner.left(), mid - g.size().y / 2.0), g, t.text_muted);
    (resp.clicked(), toggled)
}

/// A small tag at `x`, centred on `mid`, which ends before `end`. Returns its
/// right edge.
fn chip(ui: &Ui, p: &Painter, (x, end): (f32, f32), mid: f32, text: &str, fill: Color32, color: Color32) -> f32 {
    let g = fit(ui, LayoutJob::simple(text.to_string(), bold_font(11.0), color, end - x - 10.0), 1);
    let r = Rect::from_min_size(pos2(x, mid - 8.0), vec2(g.size().x + 10.0, 16.0));
    p.rect_filled(r, 4.0, fill);
    p.galley(pos2(r.left() + 5.0, r.center().y - g.size().y / 2.0), g, color);
    r.right()
}

/// A plugin's window: what it does, who made it, its switch and its
/// settings. Returns true when it's closed.
fn plugin_window(ctx: &egui::Context, t: &Theme, i: usize, e: &Entry, words: &[String], mic_apps: &mut MicApps, asked: &mut Asked) -> bool {
    // The settings take up to this much of the window's height, scrolling past
    // it. (Asked for outright: the window keeps the size of its first, sizing
    // frame, which would cut the list short.)
    let tall = (ctx.screen_rect().height() * 0.6).max(160.0);
    let tag = |ui: &mut Ui| {
        if e.meta.vencord_equivalent.is_some() {
            // (Clear of the ✕ on the right.)
            let (r, _) = ui.allocate_exact_size(vec2(WINDOW_W - 40.0, 16.0), Sense::hover());
            chip(ui, ui.painter(), (r.left(), r.right()), r.center().y, tr(" Vencord port ").trim(), t.accent, Color32::WHITE);
            ui.add_space(6.0);
        }
    };
    let closed = super::guild_menu::dialog_under(ctx, t, tag, e.meta.name, Some(e.meta.description), WINDOW_W, |ui| {
        ui.horizontal(|ui| {
            let by = trf("by {authors}", &[("authors", &e.meta.authors.join(" & "))]);
            ui.vertical(|ui| {
                // (The switch takes 40 px.)
                ui.set_width(ui.available_width() - 56.0);
                ui.add(egui::Label::new(RichText::new(by).size(12.5).color(t.text_muted)).wrap());
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut on = e.on();
                if toggle_switch(ui, &mut on, t).changed() {
                    asked.toggles.push((i, on));
                }
            });
        });
        if let Some(c) = &e.crashed {
            ui.add_space(6.0);
            ui.colored_label(t.danger, c);
        }
        ui.add_space(16.0);
        let defs = e.settings.defs();
        if defs.is_empty() {
            ui.label(RichText::new(tr("This plugin has no settings.")).color(t.text_muted));
            return;
        }
        ui.label(RichText::new(tr("Settings")).font(bold_font(14.0)).color(t.header_secondary));
        ui.add_space(8.0);
        crate::ui::scroll::vertical().id_salt(("plugin_window", e.meta.id)).max_height(tall).min_scrolled_height(tall).auto_shrink([false, true]).show(ui, |ui| {
            if e.meta.id == "MessageLogger" && e.enabled {
                if Button::secondary("Open message log").show(ui, t).clicked() {
                    super::message_log::open(ctx);
                }
                ui.add_space(8.0);
            }
            if e.meta.id == rencord::plugins::custom_rpc::ID {
                custom_rpc_form(ui, t, i, e, words, asked);
                return;
            }
            for def in defs {
                let changed = if e.meta.id == rencord::plugins::mic_soundboard::ID && def.key == "appSource" {
                    mic_app_widget(ui, t, i, def, &e.settings.text(def.key), words, mic_apps)
                } else {
                    setting_widget(ui, t, i, def, e.settings.get(def.key), words)
                };
                if e.meta.id == "MessageFilter" {
                    if let Some(rules) = rencord::plugins::message_filter::rules(e) {
                        for &(key, line, error) in &rules.errors {
                            if key == def.key {
                                ui.colored_label(t.danger, trf("Line {line} — {error}", &[("line", &line), ("error", &tr(error))]));
                            }
                        }
                    }
                }
                if let Some(v) = changed {
                    asked.changes.push((i, def.key, v));
                }
            }
        });
    });
    // The dim goes over the settings window the plugin was opened from.
    let layer = |id: &str| egui::LayerId::new(egui::Order::Foreground, egui::Id::new(id));
    ctx.set_sublayer(layer("settings_window"), layer("guild_dialog_dim"));
    closed
}

/// MicSoundboard's application audio source: a list of the other applications
/// playing sound now, plus Off, with a Refresh button (the listing runs off
/// the UI thread).
fn mic_app_widget(ui: &mut Ui, t: &Theme, salt: usize, def: &SettingDef, current: &str, words: &[String], apps: &mut MicApps) -> Option<SettingValue> {
    let mut out = None;
    let body = egui::TextStyle::Body.resolve(ui.style());
    ui.label(plugin_search::marked(t, tr(def.label), words, false, body, t.header_primary, f32::INFINITY));
    apps.poll(ui.ctx());
    apps.ensure_listed();
    let current = current.trim();
    let chosen = if current.is_empty() { tr("Off").to_string() } else { current.to_string() };
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 96.0).max(140.0);
        crate::ui::select::Select::from_id_salt(("mic_app_source", salt)).width(width).selected_text(chosen).show_ui(ui, |ui| {
            if crate::ui::select::option(ui, current.is_empty(), tr("Off")).clicked() {
                out = Some(SettingValue::Text(String::new()));
            }
            let mut names = apps.names.clone();
            if !current.is_empty() && !names.iter().any(|name| name == current) {
                names.push(current.to_string());
            }
            for name in names {
                if crate::ui::select::option(ui, current == name.as_str(), &name).clicked() {
                    out = Some(SettingValue::Text(name));
                }
            }
        });
        if Button::secondary("Refresh").size(Size::Sm).show(ui, t).clicked() {
            apps.refresh();
        }
    });
    if !def.description.is_empty() {
        ui.label(plugin_search::marked(t, tr(def.description), words, false, FontId::proportional(12.0), t.text_muted, f32::INFINITY));
    }
    ui.add_space(8.0);
    out
}

/// CustomRPC's settings, grouped the way its many fields read best. Each
/// group uses the same declarative widgets as every other plugin, so search
/// highlighting and saved values work the same.
fn custom_rpc_form(ui: &mut Ui, t: &Theme, i: usize, e: &Entry, words: &[String], asked: &mut Asked) {
    use rencord::plugins::custom_rpc as rpc;
    asked.rpc = super::rpc_profiles::controls(ui, t, &e.settings).map(|change| (i, change));
    rpc_section(ui, t, i, e, words, asked, "Presence", &[rpc::ENABLE_PRESENCE]);
    rpc_section(
        ui,
        t,
        i,
        e,
        words,
        asked,
        "Activity",
        &[
            rpc::TYPE,
            rpc::APP_ID,
            rpc::APP_NAME,
            rpc::DETAILS,
            rpc::DETAILS_URL,
            rpc::STATE,
            rpc::STATE_URL,
            rpc::STREAM_LINK,
            rpc::PARTY_SIZE,
            rpc::PARTY_MAX_SIZE,
        ],
    );
    rpc_section(
        ui,
        t,
        i,
        e,
        words,
        asked,
        "Images",
        &[
            rpc::IMAGE_BIG,
            rpc::IMAGE_BIG_TOOLTIP,
            rpc::IMAGE_BIG_URL,
            rpc::IMAGE_SMALL,
            rpc::IMAGE_SMALL_TOOLTIP,
            rpc::IMAGE_SMALL_URL,
        ],
    );
    rpc_section(
        ui,
        t,
        i,
        e,
        words,
        asked,
        "Buttons",
        &[rpc::BUTTON_ONE_TEXT, rpc::BUTTON_ONE_URL, rpc::BUTTON_TWO_TEXT, rpc::BUTTON_TWO_URL],
    );
    rpc_section(
        ui,
        t,
        i,
        e,
        words,
        asked,
        "Timestamps",
        &[rpc::TIMESTAMP_MODE, rpc::START_TIME, rpc::END_TIME],
    );
    note(
        ui,
        t,
        "You can't see your own buttons on your profile, but other people can. If a presence doesn't show, try normal letters instead of stylised fonts.",
    );
}

#[allow(clippy::too_many_arguments)]
fn rpc_section(ui: &mut Ui, t: &Theme, i: usize, e: &Entry, words: &[String], asked: &mut Asked, title: &str, keys: &[&str]) {
    ui.add_space(6.0);
    ui.label(RichText::new(tr(title)).font(bold_font(13.0)).color(t.header_secondary));
    ui.add_space(2.0);
    for key in keys {
        let Some(def) = e.settings.defs().iter().find(|d| d.key == *key) else {
            continue;
        };
        if let Some(v) = setting_widget(ui, t, i, def, e.settings.get(def.key), words) {
            asked.changes.push((i, def.key, v));
        }
    }
}

/// The plugins from files: each one's switch, and the warning to confirm
/// before one runs.
fn external_plugins(ui: &mut Ui, t: &Theme, plugins: &mut rencord::wasm::External) {
    let mut scan = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        scan = Button::secondary("Reload").size(Size::Sm).show(ui, t).clicked();
        if Button::secondary("Open Plugins Folder").size(Size::Sm).show(ui, t).clicked() {
            if let Some(dir) = crate::paths::config_dir().map(|d| d.join("plugins")) {
                let _ = std::fs::create_dir_all(&dir);
                open_folder(&dir);
            }
        }
    });
    if scan {
        if let Some(dir) = crate::paths::config_dir() {
            plugins.reload(&dir.join("plugins"));
        }
    }
    ui.add_space(8.0);
    // (A folder without both files isn't listed, so say what one holds.)
    note(ui, t, "A plugin is a folder with two files: manifest.json and plugin.wasm (a WebAssembly module).");
    if plugins.entries().is_empty() {
        note(ui, t, "Put a plugin's folder in Discord Obsidian's plugins folder, then press Reload.");
        return;
    }
    for index in 0..plugins.entries().len() {
        let entry = &plugins.entries()[index];
        let mut enable = false;
        let mut disable = false;
        ui.push_id(&entry.id, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&entry.id).color(t.text_normal));
                if entry.enabled() {
                    disable = Button::secondary("Disable").size(Size::Sm).show(ui, t).clicked();
                } else if !entry.pending {
                    enable = Button::secondary("Enable").size(Size::Sm).show(ui, t).clicked();
                }
                if entry.failed {
                    ui.label(RichText::new(tr("Plugin disabled after an error.")).color(t.danger));
                }
            });
            if let Some(hash) = &entry.hash {
                ui.add(egui::Label::new(RichText::new(hash.as_str()).monospace().size(12.0).color(t.text_muted)).wrap().selectable(true));
            }
            if entry.pending {
                ui.label(RichText::new(tr("This plugin can read and change messages you send or edit, including private messages. Only enable plugins you trust.")).color(t.danger));
                ui.horizontal_wrapped(|ui| {
                    disable = Button::secondary("Cancel").size(Size::Sm).show(ui, t).clicked();
                    enable = Button::critical("Confirm").size(Size::Sm).show(ui, t).clicked();
                });
            }
        });
        if disable {
            plugins.disable(index);
        } else if enable {
            plugins.enable(index);
        }
        ui.add_space(8.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_hold_three_at_most_and_fewer_when_narrow() {
        assert_eq!(columns(900.0), 3);
        assert_eq!(columns(3.0 * MIN_W + 2.0 * GAP), 3);
        assert_eq!(columns(3.0 * MIN_W + 2.0 * GAP - 1.0), 2);
        assert_eq!(columns(2.0 * MIN_W + GAP - 1.0), 1);
        assert_eq!(columns(50.0), 1);
    }

    #[test]
    fn every_category_has_its_own_name_and_icon() {
        let sections: Vec<Section> = Category::ALL.into_iter().map(Section::Category).chain([Section::External]).collect();
        let names: std::collections::HashSet<_> = sections.iter().map(|s| about(*s).0).collect();
        let icons: std::collections::HashSet<_> = sections.iter().map(|s| about(*s).2).collect();
        assert_eq!(names.len(), sections.len());
        assert_eq!(icons.len(), sections.len());
    }
}
