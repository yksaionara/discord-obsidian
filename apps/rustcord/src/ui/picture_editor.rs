//! Edit a pending upload in its own pixel coordinates. Only Done writes a
//! replacement, so cancelling never changes the original or a file on disk.

use super::button::{Button, Size};
use crate::features::PendingUpload;
use crate::i18n::tr;
use crate::style::Theme;
use discord::model::UploadData;
use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect, Sense, Stroke, Ui};
use image::{Rgba, RgbaImage};
use std::sync::Arc;
use std::thread::JoinHandle;

#[derive(Clone, Copy, PartialEq)]
enum Tool { Crop, Pen, Arrow, Rectangle, Text, Pixelate }

const TOOLS: [(Tool, &str); 6] =
    [(Tool::Crop, "Crop"), (Tool::Pen, "Pen"), (Tool::Arrow, "Arrow"), (Tool::Rectangle, "Rectangle"), (Tool::Text, "Text"), (Tool::Pixelate, "Pixelate")];

/// The colours at hand, beside one of your own.
const INKS: [Color32; 7] = [
    Color32::from_rgb(255, 68, 82),
    Color32::from_rgb(255, 159, 28),
    Color32::from_rgb(255, 220, 60),
    Color32::from_rgb(52, 199, 89),
    Color32::from_rgb(88, 141, 255),
    Color32::from_rgb(255, 255, 255),
    Color32::from_rgb(0, 0, 0),
];

enum Job {
    Read(JoinHandle<Option<RgbaImage>>),
    Write(JoinHandle<Option<Vec<u8>>>),
}

pub(crate) struct Editor {
    pub(super) source: String,
    pub(super) details: bool,
    job: Option<Job>,
    canvas: Option<Canvas>,
    failed: bool,
}

struct Canvas {
    image: Arc<RgbaImage>,
    texture: Option<egui::TextureHandle>,
    undo: Vec<Arc<RgbaImage>>,
    redo: Vec<Arc<RgbaImage>>,
    trimmed: bool,
    tool: Tool,
    ink: Color32,
    size: f32,
    text: String,
    points: Vec<Pos2>,
}

pub(super) fn replace(upload: &mut PendingUpload, bytes: Vec<u8>) {
    if let Some(i) = upload.name.rfind('.').filter(|&i| i > 0) {
        upload.name.truncate(i);
    }
    upload.name.push_str(".png");
    upload.size = bytes.len() as u64;
    upload.data = UploadData::Memory(bytes.into());
    // Use a new key even for a second edit of the same attachment.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    upload.uri = format!("bytes://upload/edited-{}.png", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
}

fn read(bytes: &[u8], limit: u32) -> Option<RgbaImage> {
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()?;
    if w == 0 || h == 0 || w.max(h) > limit || u64::from(w) * u64::from(h) > 12_000_000 {
        return None;
    }
    Some(crate::net_images::decode_limited(bytes).ok()?.into_rgba8())
}

fn png(image: &RgbaImage) -> Option<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

impl Editor {
    pub(super) fn unavailable(uri: &str) -> Self {
        Self { source: uri.to_owned(), job: None, canvas: None, details: true, failed: true }
    }

    pub(super) fn open(ctx: &egui::Context, upload: &PendingUpload) -> Option<Self> {
        let UploadData::Memory(bytes) = &upload.data else { return None };
        if !upload.is_image { return None; }
        let bytes = bytes.clone();
        let limit = ctx.input(|i| i.max_texture_side) as u32;
        let job = std::thread::Builder::new().spawn(move || read(&bytes, limit)).ok()?;
        Some(Self { source: upload.uri.clone(), job: Some(Job::Read(job)), canvas: None, details: false, failed: false })
    }

    pub(super) fn busy(&self) -> bool { self.job.is_some() }

    pub(super) fn poll(&mut self, ui: &Ui) -> Option<Vec<u8>> {
        match self.job.take()? {
            Job::Read(job) if job.is_finished() => {
                self.canvas = job.join().ok().flatten().map(Canvas::new);
                self.failed = self.canvas.is_none();
                self.details = self.failed;
            }
            Job::Write(job) if job.is_finished() => {
                let bytes = job.join().ok().flatten();
                self.failed = bytes.is_none();
                return bytes;
            }
            job => {
                self.job = Some(job);
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
            }
        }
        None
    }

    pub(super) fn encode(&mut self, ctx: &egui::Context) -> bool {
        let Some(canvas) = self.canvas.as_ref().filter(|c| c.trimmed || !c.undo.is_empty()) else { return false };
        let image = canvas.image.clone();
        self.job = std::thread::Builder::new().spawn(move || png(&image)).ok().map(Job::Write);
        self.failed = self.job.is_none();
        ctx.request_repaint();
        true
    }

    pub(super) fn ui(&mut self, ui: &mut Ui, t: &Theme) {
        if self.failed {
            ui.label(egui::RichText::new(tr("Discord Obsidian can't edit this picture.")).size(14.0).color(t.text_muted));
            ui.add_space(12.0);
        }
        if let Some(canvas) = &mut self.canvas {
            if let Some(tab) = super::server_settings::tabs(ui, t, &["Edit Image", "Details"], usize::from(self.details)) {
                self.details = tab == 1;
            }
            ui.add_space(16.0);
            if !self.details {
                canvas.ui(ui, t);
            }
        }
    }
}

impl Canvas {
    fn new(image: RgbaImage) -> Self {
        Self {
            image: Arc::new(image), undo: Vec::new(), redo: Vec::new(), texture: None,
            trimmed: false, tool: Tool::Pen, ink: Color32::from_rgb(255, 68, 82), size: 6.0,
            text: String::new(), points: Vec::new(),
        }
    }

    fn history(&mut self, back: bool) {
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        if let Some(image) = from.pop() {
            to.push(std::mem::replace(&mut self.image, image));
            self.texture = None;
        }
    }

    /// The tools, Undo and Redo; then what the tool draws with.
    fn controls(&mut self, ui: &mut Ui, t: &Theme) {
        // (Not while a text is written: those keys are its own.)
        let keys = |shift: bool, key: egui::Key| {
            ui.memory(|m| m.focused().is_none()) && ui.input(|i| i.modifiers.command && i.modifiers.shift == shift && i.key_pressed(key))
        };
        let (mut back, mut forth) = (keys(false, egui::Key::Z), keys(true, egui::Key::Z) || keys(false, egui::Key::Y));
        ui.horizontal_wrapped(|ui| {
            if let Some(tool) = super::moderation::pills(ui, t, &TOOLS, self.tool) {
                self.tool = tool;
            }
            back |= Button::secondary("Undo").size(Size::Sm).enabled(!self.undo.is_empty()).show(ui, t).clicked();
            forth |= Button::secondary("Redo").size(Size::Sm).enabled(!self.redo.is_empty()).show(ui, t).clicked();
        });
        if back {
            self.history(true);
        } else if forth {
            self.history(false);
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            // (As tall as the text field, so the window keeps its size between tools.)
            ui.set_height(44.0);
            ui.spacing_mut().item_spacing.x = 8.0;
            if !matches!(self.tool, Tool::Crop | Tool::Pixelate) {
                for ink in INKS {
                    let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                    if self.ink == ink {
                        ui.painter().circle_stroke(r.center(), 12.0, Stroke::new(2.0_f32, t.accent));
                    }
                    ui.painter().circle(r.center(), 8.5, ink, Stroke::new(1.0_f32, crate::style::overlay(0.3)));
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.ink = ink;
                    }
                }
                ui.color_edit_button_srgba(&mut self.ink).on_hover_text(tr("Custom colour"));
                self.ink = Color32::from_rgb(self.ink.r(), self.ink.g(), self.ink.b());
                ui.add_space(8.0);
            }
            if self.tool != Tool::Crop {
                ui.label(egui::RichText::new(tr("Size")).size(14.0).color(t.text_muted));
                super::settings::level_slider(ui, t, &mut self.size, 48.0, 140.0, |v| format!("{v:.0}"));
                self.size = self.size.max(1.0);
            }
            if self.tool == Tool::Text {
                super::compose_tools::form_input(ui, t, &mut self.text, tr("Type here, then click the picture"), 128, egui::Id::new("picture_editor_text"));
            }
        });
        ui.add_space(12.0);
    }

    fn ui(&mut self, ui: &mut Ui, t: &Theme) {
        use Tool::*;
        self.controls(ui, t);
        let size = vec2(self.image.width() as f32, self.image.height() as f32);
        let tex = self.texture.get_or_insert_with(|| {
            let pixels = egui::ColorImage::from_rgba_unmultiplied([size.x as usize, size.y as usize], self.image.as_raw());
            ui.ctx().load_texture("picture_editor", pixels, egui::TextureOptions::LINEAR)
        });
        let height = (ui.ctx().screen_rect().height() - 310.0).clamp(96.0, 640.0);
        let (room, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let scale = (room.width() / size.x).min(height / size.y).min(4.0);
        let rect = Rect::from_center_size(room.center(), size * scale);
        ui.painter().rect_filled(room, 6.0, Color32::from_black_alpha(80));
        egui::Image::new(&*tex).paint_at(ui, rect);
        let r = ui.interact(rect, ui.id().with("canvas"), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Crosshair);
        let pixel = |p: Pos2| ((rect.clamp(p) - rect.min) / scale).to_pos2();
        if r.drag_started() {
            self.points.clear();
            if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                self.points.push(pixel(p));
            }
        }
        if r.dragged() || r.drag_stopped() || r.clicked() {
            if let Some(p) = r.interact_pointer_pos() {
                if self.points.len() < 4096 && self.points.last() != Some(&pixel(p)) {
                    self.points.push(pixel(p));
                }
            }
        }
        if r.drag_stopped() || r.clicked() {
            let others = if self.tool == Text { other_fonts(ui.ctx()) } else { Vec::new() };
            self.apply(&others);
            self.points.clear();
            ui.ctx().request_repaint();
        } else if let (Some(a), Some(b)) = (self.points.first(), self.points.last()) {
            let screen = |p: &Pos2| rect.min + p.to_vec2() * scale;
            let paint = ui.painter_at(rect);
            let stroke = Stroke::new(self.size * scale, self.ink);
            let bounds = Rect::from_two_pos(screen(a), screen(b));
            match self.tool {
                Pen => { paint.add(egui::Shape::line(self.points.iter().map(screen).collect(), stroke)); }
                Arrow => { paint.arrow(screen(a), screen(b) - screen(a), stroke); }
                Text => { paint.text(screen(b), egui::Align2::LEFT_TOP, &self.text, crate::style::bold_font(self.size * scale * 4.0), self.ink); }
                Rectangle => { paint.rect_stroke(bounds, 0.0, stroke); }
                _ => { paint.rect(bounds, 0.0, Color32::from_black_alpha(80), Stroke::new(1.5_f32, Color32::WHITE)); }
            };
        }
        ui.add_space(8.0);
        ui.label(egui::RichText::new(tr("An edited picture is sent as a PNG that doesn't move.")).size(12.0).color(t.text_muted));
    }

    /// `others`: see [`label`].
    fn apply(&mut self, others: &[egui::FontData]) {
        use Tool::*;
        let (Some(&a), Some(&b)) = (self.points.first(), self.points.last()) else { return };
        let area = Rect::from_two_pos(a, b);
        if matches!(self.tool, Crop | Pixelate | Rectangle) && (area.width() < 1.0 || area.height() < 1.0) { return; }
        if self.tool == Text && self.text.trim().is_empty() { return; }
        self.redo.clear();
        self.undo.push(self.image.clone());
        while self.undo.len() > 32 || self.undo.iter().map(|im| im.as_raw().len()).sum::<usize>() > 96 * 1024 * 1024 {
            self.undo.remove(0);
            self.trimmed = true;
        }
        self.texture = None;
        let x = area.left() as u32;
        let y = area.top() as u32;
        let w = (area.right().ceil() as u32).min(self.image.width()).saturating_sub(x);
        let h = (area.bottom().ceil() as u32).min(self.image.height()).saturating_sub(y);
        if self.tool == Crop {
            self.image = Arc::new(image::imageops::crop_imm(&*self.image, x, y, w, h).to_image());
            return;
        }
        let im = Arc::make_mut(&mut self.image);
        let ink = Rgba(self.ink.to_array());
        let mut line = |p, q| segment(im, p, q, self.size, ink);
        match self.tool {
            Pen => {
                line(a, a);
                for pair in self.points.windows(2) { line(pair[0], pair[1]); }
            }
            Arrow => {
                line(a, b);
                let head = (a - b).normalized() * (self.size * 4.0).min(a.distance(b) * 0.5);
                line(b, b + head + head.rot90() * 0.55);
                line(b, b + head - head.rot90() * 0.55);
            }
            Rectangle => {
                let (p, q) = (pos2(a.x, b.y), pos2(b.x, a.y));
                line(a, p);
                line(p, b);
                line(b, q);
                line(q, a);
            }
            Text => label(im, b, &self.text, self.size * 4.0, ink, others),
            Pixelate => {
                let step = (self.size as u32 * 3).max(4);
                for top in (y..y+h).step_by(step as usize) {
                    for left in (x..x+w).step_by(step as usize) {
                        let bottom = (top + step).min(y+h);
                        let right = (left + step).min(x+w);
                        let mut sum = [0u32; 4];
                        for j in top..bottom {
                            for i in left..right {
                                for (total, value) in sum.iter_mut().zip(im.get_pixel(i, j).0) {
                                    *total += u32::from(value);
                                }
                            }
                        }
                        let colour = Rgba(sum.map(|v| (v / ((right-left)*(bottom-top))) as u8));
                        for j in top..bottom {
                            for i in left..right { im.put_pixel(i, j, colour); }
                        }
                    }
                }
            }
            Crop => {}
        }
    }
}

// Scan across the shorter side of the stroke, even for a long diagonal.
fn segment(im: &mut RgbaImage, a: Pos2, b: Pos2, width: f32, ink: Rgba<u8>) {
    let vertical = (a.y-b.y).abs() > (a.x-b.x).abs();
    let swap = |p: Pos2| if vertical { pos2(p.y, p.x) } else { p };
    let (a, b) = (swap(a), swap(b));
    let d = b - a;
    let radius = width * 0.5;
    let slope = if d.x == 0.0 { 0.0 } else { d.y / d.x };
    for x in (a.x.min(b.x)-radius) as u32..=(a.x.max(b.x)+radius) as u32 {
        let mid = a.y + (x as f32 - a.x) * slope;
        for y in (mid-width) as u32..=(mid+width).ceil() as u32 {
            let p = pos2(x as f32, y as f32);
            let t = ((p-a).dot(d) / d.length_sq().max(0.001)).clamp(0.0, 1.0);
            if p.distance_sq(a + d*t) <= (radius + 0.2).powi(2) {
                let at = swap(p);
                if let Some(pixel) = im.get_pixel_mut_checked(at.x as u32, at.y as u32) { *pixel = ink; }
            }
        }
    }
}

/// The fonts RustCord's own bold text is drawn with, for a label's letters
/// that Hanken Grotesk lacks (Cyrillic, Greek, Japanese, Thai …).
fn other_fonts(ctx: &egui::Context) -> Vec<egui::FontData> {
    ctx.fonts(|fonts| {
        let fonts = fonts.lock();
        let all = fonts.fonts.definitions();
        let bold = all.families.get(&crate::style::bold_font(1.0).family);
        bold.into_iter().flatten().filter_map(|name| all.font_data.get(name).cloned()).collect()
    })
}

/// Writes `text` in Hanken Grotesk, `size` pixels to the em as the preview
/// is. The letters it lacks come from the first of `others` that has them.
fn label(im: &mut RgbaImage, at: Pos2, text: &str, size: f32, ink: Rgba<u8>, others: &[egui::FontData]) {
    use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
    use image::Pixel;
    let Ok(own) = FontRef::try_from_slice(crate::style::HANKEN_GROTESK[3]) else { return };
    let others: Vec<_> = others.iter().filter_map(|d| Some((FontRef::try_from_slice_and_index(&d.font, d.index).ok()?, d.only))).collect();
    // (ab_glyph's scale is the height of a line, which differs between fonts of one size.)
    let scale = |font: &FontRef| PxScale::from(size * font.height_unscaled() / font.units_per_em().unwrap_or(1000.0));
    let mut pen = point(at.x, at.y + own.as_scaled(scale(&own)).ascent());
    for c in text.chars() {
        let has = |font: &FontRef| font.glyph_id(c).0 != 0;
        let other = || others.iter().find(|(font, only)| only.map_or(true, |takes| takes(c)) && has(font)).map(|(font, _)| font);
        let font = if has(&own) { &own } else { other().unwrap_or(&own) };
        let scaled = font.as_scaled(scale(font));
        let id = font.glyph_id(c);
        if let Some(glyph) = font.outline_glyph(id.with_scale_and_position(scaled.scale(), pen)) {
            let min = glyph.px_bounds().min;
            glyph.draw(|x, y, coverage| {
                let (x, y) = (min.x as i32 + x as i32, min.y as i32 + y as i32);
                if x >= 0 && y >= 0 {
                    if let Some(pixel) = im.get_pixel_mut_checked(x as u32, y as u32) {
                        let mut src = ink;
                        src[3] = (coverage * 255.0) as u8;
                        pixel.blend(&src);
                    }
                }
            });
        }
        pen.x += scaled.h_advance(id);
        if pen.x >= im.width() as f32 { break; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixelation_is_baked_into_the_sent_file_and_cropping_is_reversible() {
        let original = RgbaImage::from_fn(12, 12, |x, y| Rgba([x as u8, y as u8, 0, 255]));
        let mut c = Canvas::new(original.clone());
        c.points = vec![pos2(9.0, 9.0), pos2(1.0, 1.0)];
        c.tool = Tool::Pixelate;
        c.apply(&[]);
        let sent = read(&png(&c.image).unwrap(), 64).unwrap();
        assert_eq!(sent.get_pixel(1, 1), sent.get_pixel(8, 8));
        assert_eq!(sent.get_pixel(9, 9), original.get_pixel(9, 9));
        c.tool = Tool::Crop;
        c.apply(&[]);
        assert_eq!(c.image.dimensions(), (8, 8));
        c.history(true);
        assert_eq!(*c.image, sent);
        c.history(true);
        assert_eq!(*c.image, original);
        c.history(false);
        assert_eq!(*c.image, sent);
    }

    #[test]
    fn marks_clip_at_edges() {
        for tool in [Tool::Pen, Tool::Arrow, Tool::Text, Tool::Rectangle] {
            let mut c = Canvas::new(RgbaImage::new(48, 48));
            c.tool = tool;
            c.text = "abc".into();
            c.points = vec![pos2(48.0, 48.0), Pos2::ZERO];
            c.apply(&[]);
            assert!(c.image.pixels().any(|p| p[3] != 0));
        }
    }

    #[test]
    fn a_label_takes_the_letters_it_lacks_from_the_next_font() {
        let fonts: Vec<_> = egui::FontDefinitions::default().font_data.into_values().collect();
        let written = |text: &str, others: &[egui::FontData]| {
            let mut im = RgbaImage::new(240, 80);
            label(&mut im, Pos2::ZERO, text, 40.0, Rgba([255; 4]), others);
            im
        };
        assert_ne!(written("Жук", &fonts), written("Жук", &[]));
        // Another letter is another shape, not the same box twice.
        assert_ne!(written("Ж", &fonts), written("Я", &fonts));
        assert_eq!(written("Bug", &fonts), written("Bug", &[]));
        // A font used for some letters only isn't asked for others.
        let math: Vec<_> = fonts.into_iter().map(|f| f.only(|c| c == 'Я')).collect();
        assert_eq!(written("Ж", &math), written("Ж", &[]));
    }
}
