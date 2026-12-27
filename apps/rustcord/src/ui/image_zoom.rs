//! Draw the viewer texture through a second set of UVs. A triangle fan
//! clips round lenses without reading pixels back from the GPU.

use crate::app::RustCord;
use eframe::egui::{self, vec2, Color32, Mesh, Pos2, Rect, Stroke, Ui};

#[derive(Clone, Copy)]
struct Lens {
    zoom: f32,
    size: f32,
}

fn uv(rect: Rect, centre: Pos2, point: Pos2, zoom: f32) -> Pos2 {
    ((centre + (point - centre) / zoom - rect.min) / rect.size()).to_pos2()
}

impl RustCord {
    pub(super) fn magnify(&mut self, ui: &Ui, rect: Rect, uri: &str, picture: &egui::Response) {
        let Some(plugin) = self.rencord.enabled("ImageZoom") else { return };
        let key = picture.id.with("lens");
        let last = ui.data(|d| d.get_temp::<Lens>(key));
        let s = &plugin.settings;
        if !picture.is_pointer_button_down_on() || !ui.input(|i| i.pointer.primary_down()) {
            if let Some(lens) = last {
                ui.data_mut(|d| d.remove::<Lens>(key));
                if s.bool("remember") && (s.number("zoom") - lens.zoom as f64).abs() > 0.001 {
                    if let Some(i) = self.rencord.entries().iter().position(|e| e.meta.id == "ImageZoom") {
                        self.rencord.set_setting(i, "zoom", rencord::SettingValue::Number(lens.zoom as f64));
                    }
                }
            }
            return;
        }
        let Some(at) = ui.input(|i| i.pointer.interact_pos()).filter(|p| rect.contains(*p)) else { return };
        let (delta, shift) = ui.input(|i| (i.raw_scroll_delta, i.modifiers.shift));
        let mut lens = last.unwrap_or_else(|| Lens { zoom: s.number("zoom") as f32, size: s.number("size") as f32 });
        if shift {
            lens.size += (delta.x + delta.y) * 0.5;
        } else {
            lens.zoom *= (delta.y * 0.003).exp();
        }
        lens.zoom = lens.zoom.clamp(1.25, 16.0);
        lens.size = lens.size.clamp(64.0, 600.0);
        ui.data_mut(|d| d.insert_temp(key, lens));
        let options = if s.bool("nearest") { egui::TextureOptions::NEAREST } else { egui::TextureOptions::LINEAR };
        let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(uri).texture_options(options).load_for_size(ui.ctx(), rect.size()) else { return };
        let square = s.bool("square");
        let mut mesh = Mesh::with_texture(texture.id);
        let radius = lens.size / 2.0;
        let bounds = Rect::from_center_size(at, vec2(lens.size, lens.size));
        let steps = if square { 4 } else { 80 };
        mesh.vertices.push(egui::epaint::Vertex::new(at, uv(rect, at, at, lens.zoom), Color32::WHITE));
        for i in 0..steps {
            let pos = if square {
                [bounds.left_top(), bounds.right_top(), bounds.right_bottom(), bounds.left_bottom()][i as usize]
            } else {
                let angle = std::f32::consts::TAU * i as f32 / steps as f32;
                at + vec2(angle.cos(), angle.sin()) * radius
            };
            mesh.vertices.push(egui::epaint::Vertex::new(pos, uv(rect, at, pos, lens.zoom), Color32::WHITE));
            mesh.add_triangle(0, i + 1, (i + 1) % steps + 1);
        }
        let painter = ui.painter();
        let rounding = if square { 0.0 } else { radius };
        painter.rect_filled(bounds, rounding, Color32::BLACK);
        let clip = Rect::from_min_max(at + (rect.min - at) * lens.zoom, at + (rect.max - at) * lens.zoom);
        painter.with_clip_rect(clip).add(egui::Shape::mesh(mesh));
        painter.rect_stroke(bounds, rounding, Stroke::new(2.0_f32, Color32::WHITE));
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
}

#[test]
fn centre_stays_fixed_while_magnifying() {
    use egui::pos2;
    let r = Rect::from_min_size(pos2(10.0, 20.0), vec2(100.0, 200.0));
    let at = pos2(35.0, 120.0);
    assert_eq!(uv(r, at, at, 3.0), pos2(0.25, 0.5));
    assert_eq!(uv(r, at, at + vec2(50.0, 0.0), 2.0), pos2(0.5, 0.5));
}
