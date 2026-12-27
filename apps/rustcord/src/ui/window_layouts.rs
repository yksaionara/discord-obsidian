//! Settings → System → Window Layouts: where the window is, how large, and
//! what it shows beside the chat, kept under a name to switch between (one
//! for gaming, one for chatting…). Also in the command palette.
//!
//! The window's place is Windows' own reading of it (`window_place.rs`);
//! elsewhere it is what the desktop tells RustCord, and a desktop that
//! doesn't let programs place their windows (Wayland) sets the size only.

use super::button::{icon_button, Button, Size};
use super::layout::Side;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{icon, medium, Theme};
use crate::window_place::Placement;
use eframe::egui::{self, vec2, Align, Layout, RichText, Stroke, Ui, ViewportCommand};

/// The most layouts kept.
const MOST: usize = 20;
const MAX_NAME: usize = 40;

/// A layout, as the preferences keep it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WindowLayout {
    pub name: String,
    /// None when the system didn't say: the window stays where it is.
    pub place: Option<Placement>,
    pub zoom: f32,
    /// The channel list's width.
    pub sidebar: f32,
    pub members: bool,
    pub group_members: bool,
    pub dm_profile: bool,
    pub member_side: Side,
    pub density: u8,
    pub compact: bool,
    pub group_spacing: f32,
}

impl Default for WindowLayout {
    fn default() -> Self {
        Self {
            name: String::new(),
            place: None,
            zoom: 1.0,
            sidebar: super::SIDEBAR_DEFAULT,
            members: true,
            group_members: true,
            dm_profile: true,
            member_side: Side::default(),
            density: 1,
            compact: false,
            group_spacing: 16.0,
        }
    }
}

/// Where the window is, where Windows doesn't say: from what winit knows.
fn place_from(ctx: &egui::Context) -> Option<Placement> {
    let scale = ctx.pixels_per_point();
    ctx.input(|i| {
        let window = i.viewport();
        let (outer, inner) = (window.outer_rect.or(window.inner_rect)?, window.inner_rect?);
        let px = |points: f32| (points * scale).round() as i32;
        Some(Placement { x: px(outer.left()), y: px(outer.top()), width: px(inner.width()), height: px(inner.height()), maximized: window.maximized.unwrap_or(false) })
    })
}

impl RustCord {
    /// The window as it is now, under `name`.
    fn window_layout(&self, ctx: &egui::Context, name: &str) -> WindowLayout {
        let p = &self.prefs;
        WindowLayout {
            name: name.to_owned(),
            place: if cfg!(windows) { crate::window_place::read(self.hwnd) } else { place_from(ctx) },
            zoom: p.zoom,
            sidebar: p.sidebar_width,
            members: p.show_members,
            group_members: p.show_group_members,
            dm_profile: p.show_dm_profile,
            member_side: p.member_list_side,
            density: p.ui_density,
            compact: p.compact_chat,
            group_spacing: p.group_spacing,
        }
    }

    /// Switches to a kept layout.
    pub(super) fn use_window_layout(&mut self, ctx: &egui::Context, index: usize) {
        let Some(l) = self.prefs.window_layouts.get(index).cloned() else { return };
        let p = &mut self.prefs;
        p.zoom = l.zoom.clamp(0.5, 2.0);
        p.sidebar_width = l.sidebar;
        p.show_members = l.members;
        p.show_group_members = l.group_members;
        p.show_dm_profile = l.dm_profile;
        p.member_list_side = l.member_side;
        p.ui_density = l.density;
        p.compact_chat = l.compact;
        p.group_spacing = l.group_spacing;
        self.save_prefs();
        if let Some(place) = &l.place {
            if cfg!(windows) {
                crate::window_place::move_shown(self.hwnd, place);
            } else {
                let scale = ctx.pixels_per_point();
                ctx.send_viewport_cmd(ViewportCommand::Maximized(place.maximized));
                if !place.maximized {
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(place.x as f32, place.y as f32) / scale));
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(place.width as f32, place.height as f32) / scale));
                }
            }
        }
        // (After the place: its size is in this zoom's points.)
        crate::features::apply_zoom(ctx, self.prefs.zoom);
        ctx.request_repaint();
    }

    pub(super) fn window_layouts_ui(&mut self, ui: &mut Ui, t: &Theme) {
        super::settings::note(ui, t, "Where the window is, how large, its zoom and the lists beside the chat, kept under a name to switch between: one for gaming, one for chatting, one for streaming. The command palette (Ctrl + Shift + P) lists them too.");
        let (mut used, mut deleted) = (None, None);
        for (i, layout) in self.prefs.window_layouts.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.set_height(48.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if icon_button(ui, t, icon::DELETE, Size::Sm, "Delete").on_hover_text(tr("Delete")).clicked() {
                        deleted = Some(i);
                    }
                    if Button::primary("Use").size(Size::Sm).show(ui, t).clicked() {
                        used = Some(i);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(&layout.name).font(medium(16.0)).color(t.header_primary)).truncate());
                        if let Some(place) = &layout.place {
                            let size = if place.maximized { tr("Maximized").to_owned() } else { format!("{} × {}", place.width, place.height) };
                            ui.label(RichText::new(size).size(12.0).color(t.text_muted));
                        }
                    });
                });
            });
            let y = ui.cursor().top();
            ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, t.border_subtle));
        }
        ui.add_space(12.0);
        // The name being typed lives as long as the page.
        let id = egui::Id::new("window_layout_name");
        let mut name = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
        let mut save = false;
        ui.horizontal(|ui| {
            ui.set_height(40.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let known = self.prefs.window_layouts.iter().any(|l| l.name == name.trim());
                let room = known || self.prefs.window_layouts.len() < MOST;
                save = Button::primary(if known { "Replace" } else { "Save" }).enabled(room && !name.trim().is_empty()).show(ui, t).clicked();
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 40.0), Layout::left_to_right(Align::Center), |ui| {
                    super::compose_tools::form_input(ui, t, &mut name, tr("Save the window as it is now as…"), MAX_NAME, id.with("field"));
                });
            });
        });
        if save {
            let layout = self.window_layout(ui.ctx(), name.trim());
            match self.prefs.window_layouts.iter_mut().find(|l| l.name == layout.name) {
                Some(old) => *old = layout,
                None => self.prefs.window_layouts.push(layout),
            }
            self.save_prefs();
            self.toast_success(trf("{name} is saved.", &[("name", &name.trim())]));
            name.clear();
        }
        ui.data_mut(|d| d.insert_temp(id, name));
        if let Some(i) = deleted {
            self.prefs.window_layouts.remove(i);
            self.save_prefs();
        } else if let Some(i) = used {
            self.use_window_layout(ui.ctx(), i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layout_survives_the_settings_file() {
        let place = Placement { x: -20, y: 40, width: 900, height: 700, maximized: false };
        let layout = WindowLayout { name: "Gaming".into(), place: Some(place), zoom: 0.8, members: false, compact: true, ..Default::default() };
        let text = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<WindowLayout>(&text).unwrap(), layout);
        // One from another version, without something, gets the usual for it.
        let old: WindowLayout = serde_json::from_str(r#"{"name":"Old","zoom":1.5}"#).unwrap();
        assert_eq!(old, WindowLayout { name: "Old".into(), zoom: 1.5, ..Default::default() });
    }
}
