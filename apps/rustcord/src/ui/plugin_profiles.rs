//! Plugin profiles: sets of built-in plugins with their settings, saved under
//! a name to switch between, and shared as files. Importing one only adds it
//! to the list; using it is a click of its own.

use super::button::{icon_button, Button, Size};
use super::guild_menu::dialog;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{icon, medium, Theme};
use eframe::egui::{self, vec2, Align, Layout, Order, RichText, Stroke};
use std::io::Read;

/// The most profiles kept.
const MOST: usize = 20;
/// The largest file read as a profile.
const LARGEST: u64 = 512 * 1024;

#[derive(Default)]
pub(super) struct Editor {
    pub(super) open: bool,
    error: Option<&'static str>,
    name: String,
}

/// What a click in the window asked for.
enum Act {
    Use(String),
    Export(String),
    Delete(String),
    Save(String),
    Import,
}

impl RustCord {
    pub(super) fn plugin_profiles(&mut self, ctx: &egui::Context, t: &Theme) {
        if !self.plugin_search.profiles.open {
            return;
        }
        let editor = &mut self.plugin_search.profiles;
        let profiles = &self.rencord.profiles;
        let mut act = None;
        let width = (ctx.screen_rect().width() - 96.0).clamp(260.0, 520.0);
        let about = "Your plugins and their settings under a name, to switch between. They stay on this PC, without keys and passwords.";
        let closed = dialog(ctx, t, "Plugin Profiles", Some(about), width, |ui| {
            let tall = (ctx.screen_rect().height() * 0.4).max(80.0);
            crate::ui::scroll::vertical().max_height(tall).auto_shrink([false, true]).show(ui, |ui| {
                for name in profiles.keys() {
                    ui.horizontal(|ui| {
                        ui.set_height(48.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if icon_button(ui, t, icon::DELETE, Size::Sm, "Delete").on_hover_text(tr("Delete")).clicked() {
                                act = Some(Act::Delete(name.clone()));
                            }
                            if Button::secondary("Export").size(Size::Sm).show(ui, t).clicked() {
                                act = Some(Act::Export(name.clone()));
                            }
                            if Button::primary("Use").size(Size::Sm).show(ui, t).clicked() {
                                act = Some(Act::Use(name.clone()));
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(name).font(medium(16.0)).color(t.header_primary)).truncate());
                            });
                        });
                    });
                    let y = ui.cursor().top();
                    ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, t.border_subtle));
                }
                if profiles.is_empty() {
                    ui.label(RichText::new(tr("No profiles yet.")).size(14.0).color(t.text_muted));
                }
            });
            ui.add_space(20.0);
            let name = editor.name.trim().to_owned();
            let free = profiles.len() < MOST;
            ui.horizontal(|ui| {
                ui.set_height(40.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if Button::primary("Save").enabled(free && !name.is_empty() && !profiles.contains_key(&name)).show(ui, t).clicked() {
                        act = Some(Act::Save(name.clone()));
                    }
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), 40.0), Layout::left_to_right(Align::Center), |ui| {
                        super::compose_tools::form_input(ui, t, &mut editor.name, tr("Save the plugins as they are now as…"), 40, egui::Id::new("plugin_profile_name"));
                    });
                });
            });
            ui.add_space(12.0);
            if Button::secondary("Import from File…").size(Size::Sm).enabled(free).show(ui, t).clicked() {
                act = Some(Act::Import);
            }
            if let Some(error) = editor.error {
                ui.add_space(8.0);
                ui.label(RichText::new(tr(error)).size(14.0).color(t.danger));
            }
        });
        // The dim goes over the settings window it was opened from.
        let layer = |id: &str| egui::LayerId::new(Order::Foreground, egui::Id::new(id));
        ctx.set_sublayer(layer("settings_window"), layer("guild_dialog_dim"));
        let Some(act) = act else {
            if closed {
                self.plugin_search.profiles = Default::default();
            }
            return;
        };
        self.plugin_search.profiles.error = None;
        match act {
            Act::Use(name) => self.use_plugin_profile(&name),
            Act::Delete(name) => {
                self.rencord.profiles.remove(&name);
                self.rencord.save();
            }
            Act::Save(name) => {
                let now = self.rencord.snapshot();
                self.rencord.profiles.insert(name, now);
                self.plugin_search.profiles.name.clear();
                self.rencord.save();
            }
            Act::Export(name) => {
                let Some(path) = crate::file_dialog::new().add_filter("JSON", &["json"]).set_file_name(format!("{name}.json")).save_file() else { return };
                let bytes = self.rencord.profiles.get(&name).and_then(|p| self.rencord.export_profile(p));
                if bytes.and_then(|bytes| std::fs::write(path, bytes).ok()).is_none() {
                    self.plugin_search.profiles.error = Some("Discord Obsidian couldn't write that file.");
                }
            }
            Act::Import => {
                let Some(path) = crate::file_dialog::new().add_filter("JSON", &["json"]).pick_file() else { return };
                let mut bytes = Vec::new();
                let read = std::fs::File::open(&path).and_then(|f| f.take(LARGEST + 1).read_to_end(&mut bytes));
                let Some(profile) = read.ok().and_then(|_| self.rencord.import_profile(&bytes)) else {
                    self.plugin_search.profiles.error = Some("That file isn't a plugin profile.");
                    return;
                };
                let name = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().chars().take(40).collect());
                let name = free_name(&name, |n| self.rencord.profiles.contains_key(n));
                self.rencord.profiles.insert(name, profile);
                self.rencord.save();
            }
        }
    }

    fn use_plugin_profile(&mut self, name: &str) {
        let Some(profile) = self.rencord.profiles.get(name).cloned() else { return };
        self.rencord.apply_profile(&profile);
        // What the plugins page does for plugins switched by hand.
        self.history_contacts(true);
        self.custom_rpc_refresh();
        self.apply_audio_plugins();
        self.toast_success(trf("Plugin profile in use: {name}", &[("name", &name)]));
    }
}

/// `name`, or with a number after it while there's one called that.
fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let name = if name.trim().is_empty() { tr("Profile") } else { name.trim() };
    if !taken(name) {
        return name.to_owned();
    }
    (2..).map(|n| format!("{name} {n}")).find(|n| !taken(n)).unwrap_or_default()
}

#[test]
fn an_imported_profile_never_replaces_one() {
    let have = ["Games", "Games 2"];
    assert_eq!(free_name("Games", |n| have.contains(&n)), "Games 3");
    assert_eq!(free_name(" Quiet ", |n| have.contains(&n)), "Quiet");
}
