//! "Edit Image": the part of a picture that becomes an avatar, a banner or a
//! server's icon, chosen before it goes into the draft.
use super::button::{Alert, Button, Size};
use crate::i18n::tr;
use crate::style::{icon, icon_font, Theme};
use base64::Engine;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Rect, Sense, Stroke, Vec2};
use std::sync::Arc;

/// How far the picture can be enlarged.
const MOST_ZOOM: f32 = 5.0;

pub(crate) struct Upload {
    pub bytes: Arc<[u8]>,
    pub data_uri: String,
}

#[derive(Clone)]
pub(crate) struct Crop {
    original: Arc<[u8]>,
    /// The picture at 1024 px at most; none for one that stays as it is.
    preview: Option<Arc<image::DynamicImage>>,
    texture: Option<egui::TextureHandle>,
    /// The frame's width by its height.
    aspect: f32,
    /// Quarter turns to the right.
    turns: u8,
    zoom: f32,
    /// What's in the middle of the frame, as parts of the turned picture.
    center: Vec2,
}

/// The part of the turned picture in the frame, in its pixels.
fn selection(size: Vec2, aspect: f32, zoom: f32, center: Vec2) -> Rect {
    let w = size.x.min(size.y * aspect) / zoom;
    let extent = vec2(w, w / aspect);
    let origin = (center * size - extent * 0.5).max(Vec2::ZERO).min((size - extent).max(Vec2::ZERO));
    Rect::from_min_size(pos2(origin.x, origin.y), extent)
}

impl Crop {
    pub(super) fn new(bytes: Arc<[u8]>, aspect: f32) -> Self {
        // (A GIF stays whole: cut, it would stand still.)
        let still = !bytes.starts_with(b"GIF8");
        let picture = still.then(|| crate::net_images::decode_upright(&bytes).ok()).flatten();
        let preview = picture.map(|im| Arc::new(if im.width().max(im.height()) > 1024 { im.thumbnail(1024, 1024) } else { im }));
        Self { original: bytes, preview, texture: None, aspect, turns: 0, zoom: 1.0, center: Vec2::splat(0.5) }
    }

    fn rotated(&self, im: &image::DynamicImage) -> image::DynamicImage {
        match self.turns {
            1 => im.rotate90(),
            2 => im.rotate180(),
            3 => im.rotate270(),
            _ => im.clone(),
        }
    }

    fn encode(&self) -> Option<Arc<[u8]>> {
        let im = crate::net_images::decode_upright(&self.original).ok()?;
        let im = if self.turns == 0 { im } else { self.rotated(&im) };
        let size = vec2(im.width() as f32, im.height() as f32);
        let r = selection(size, self.aspect, self.zoom, self.center);
        let w = (r.width().round() as u32).clamp(1, im.width());
        let h = (r.height().round() as u32).clamp(1, im.height());
        let img = im.crop_imm((r.left().round() as u32).min(im.width() - w), (r.top().round() as u32).min(im.height() - h), w, h);
        let img = crate::net_images::shrink(img, if self.aspect == 1.0 { 1024 } else { 1920 });
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).ok()?;
        Some(out.into())
    }

    fn frame(&mut self, ui: &mut egui::Ui) {
        let Some(im) = &self.preview else { return };
        if self.texture.is_none() {
            let pixels = self.rotated(im).into_rgba8();
            let image = egui::ColorImage::from_rgba_unmultiplied([pixels.width() as usize, pixels.height() as usize], pixels.as_raw());
            self.texture = Some(ui.ctx().load_texture("crop", image, egui::TextureOptions::LINEAR));
        }
        let tex = self.texture.as_ref().unwrap();
        let size = tex.size_vec2();
        let w = ui.available_width().min((ui.ctx().screen_rect().height() - 270.0).max(96.0) * self.aspect);
        let (room, drag) = ui.allocate_exact_size(vec2(ui.available_width(), w / self.aspect), Sense::drag());
        let frame = Rect::from_center_size(room.center(), vec2(w, room.height()));
        let delta = drag.drag_delta();
        let cursor = if drag.dragged() { CursorIcon::Grabbing } else { CursorIcon::Grab };
        drag.on_hover_and_drag_cursor(cursor);
        self.center -= delta / size * (size.x.min(size.y * self.aspect) / self.zoom / w);
        let r = selection(size, self.aspect, self.zoom, self.center);
        self.center = r.center().to_vec2() / size;
        let uv = Rect::from_min_max((r.min.to_vec2() / size).to_pos2(), (r.max.to_vec2() / size).to_pos2());
        let p = ui.painter();
        p.rect_filled(room, 6.0, Color32::BLACK);
        p.image(tex.id(), frame, uv, Color32::WHITE);
        let line = Stroke::new(2.0_f32, Color32::WHITE);
        if self.aspect == 1.0 {
            let radius = w * 0.5;
            let mut mask = egui::Mesh::default();
            for i in 0..=64 {
                let angle = i as f32 * std::f32::consts::TAU / 64.0;
                let dir = vec2(angle.cos(), angle.sin());
                for scale in [1.0, 1.0 / dir.x.abs().max(dir.y.abs())] {
                    mask.colored_vertex(frame.center() + dir * (radius * scale), Color32::from_black_alpha(175));
                }
                if i > 0 {
                    let k = 2 * i;
                    mask.add_triangle(k - 2, k - 1, k);
                    mask.add_triangle(k, k - 1, k + 1);
                }
            }
            p.add(mask);
            p.circle_stroke(frame.center(), radius, line);
        } else {
            p.rect_stroke(frame, 0.0, line);
        }
    }

    /// The window while `slot` holds a picture. Gives the finished one back,
    /// and empties the slot then or when it's cancelled.
    pub(super) fn show(slot: &mut Option<Self>, ctx: &egui::Context, t: &Theme) -> Option<Upload> {
        let crop = slot.as_mut()?;
        let mut skip = crop.preview.is_none();
        if !skip {
            let answer = Alert::new("crop_picture", tr("Edit Image"), Button::primary("Apply"))
                .order(egui::Order::Tooltip).show(ctx, t, |ui| {
                    crop.frame(ui);
                    ui.add_space(12.0);
                    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                    for (glyph, x) in [(icon::ZOOM_OUT, row.left() + 10.0), (icon::ZOOM_IN, row.right() - 10.0)] {
                        ui.painter().text(pos2(x, row.center().y), Align2::CENTER_CENTER, glyph, icon_font(20.0), t.interactive_normal);
                    }
                    let mut more = (crop.zoom - 1.0) * 100.0;
                    let track = row.shrink2(vec2(34.0, 0.0));
                    let (moved, _) = super::voice_menu::paint_slider_fmt(ui, t, egui::Id::new("crop_zoom"), track, &mut more, (MOST_ZOOM - 1.0) * 100.0, |v| format!("{:.0}%", v + 100.0));
                    if moved {
                        crop.zoom = 1.0 + more / 100.0;
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if Button::secondary("Rotate").size(Size::Sm).show(ui, t).clicked() {
                            crop.turns = (crop.turns + 1) % 4;
                            crop.center = vec2(1.0 - crop.center.y, crop.center.x);
                            crop.texture = None;
                        }
                        if Button::secondary("Reset").size(Size::Sm).show(ui, t).clicked() {
                            crop.turns = 0;
                            crop.center = Vec2::splat(0.5);
                            crop.zoom = 1.0;
                            crop.texture = None;
                        }
                        skip = Button::secondary("Skip").size(Size::Sm).show(ui, t).clicked();
                    });
                });
            if answer.cancel {
                *slot = None;
                return None;
            }
            if !answer.confirm && !skip {
                return None;
            }
        }
        let crop = slot.take()?;
        let bytes = if skip { crop.original } else { crop.encode()? };
        let mime = match image::guess_format(&bytes).ok()? {
            image::ImageFormat::Gif => "image/gif",
            image::ImageFormat::Jpeg => "image/jpeg",
            image::ImageFormat::WebP => "image/webp",
            image::ImageFormat::Png => "image/png",
            _ => return None,
        };
        let data_uri = format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes));
        Some(Upload { bytes, data_uri })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_stays_inside_the_rotated_picture() {
        let size = vec2(800.0, 400.0);
        let center = Vec2::splat(0.5);
        assert_eq!(selection(size, 1.0, 1.0, center), Rect::from_min_size(pos2(200.0, 0.0), vec2(400.0, 400.0)));
        assert_eq!(selection(size, 2.5, 2.0, vec2(2.0, -1.0)), Rect::from_min_size(pos2(400.0, 0.0), vec2(400.0, 160.0)));
        assert_eq!(selection(vec2(400.0, 800.0), 1.0, 2.0, center).min, pos2(100.0, 300.0));
    }
}
