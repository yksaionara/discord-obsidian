//! The ring around people while they talk: Discord's green one, or a shape,
//! colour and thickness of your own (Settings → Voice & Video). Only you
//! see it. It stands still, so that it costs nothing more than Discord's.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use eframe::egui::{self, vec2, Color32, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui};
use egui::epaint::PathStroke;

use super::button::{Button, Size};
use super::settings::{choice_row, note, subheading};
use crate::app::RustCord;
use crate::style::Theme;
use crate::voice_call::VOICE_GREEN;

/// `LocalPrefs::speaking_shape`, as Settings lists them.
pub const SHAPES: [&str; 5] = ["Ring", "Ring with a glow", "Double ring", "Dashes", "Rainbow"];
const GLOW: u32 = 1;
const DOUBLE: u32 = 2;
const DASHES: u32 = 3;
const RAINBOW: u32 = 4;

/// `LocalPrefs::speaking_thickness`.
pub const THICKNESSES: [&str; 3] = ["Thin", "Normal", "Thick"];

/// The colour, above it the shape, above that the thickness. (The game
/// overlay draws on a thread of its own.)
static LOOK: AtomicU32 = AtomicU32::new(pack(0, None, 1));

const fn pack(shape: u8, color: Option<[u8; 3]>, thickness: u8) -> u32 {
    let [r, g, b] = match color {
        Some(c) => c,
        None => [VOICE_GREEN.r(), VOICE_GREEN.g(), VOICE_GREEN.b()],
    };
    (thickness as u32) << 28 | (shape as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// What is picked in the settings, from now on.
pub fn set(shape: u8, color: Option<[u8; 3]>, thickness: u8) {
    LOOK.store(pack(shape.min(SHAPES.len() as u8 - 1), color, thickness.min(THICKNESSES.len() as u8 - 1)), Relaxed);
}

/// Shape, colour, and how many times as thick as Discord's.
fn look() -> (u32, Color32, f32) {
    let v = LOOK.load(Relaxed);
    ((v >> 24) & 15, Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8), [0.6, 1.0, 1.75][(v >> 28).min(2) as usize])
}

/// A line around something, `out` from its innermost edge.
trait Outline {
    fn stroke(&self, p: &Painter, out: f32, stroke: Stroke);
    /// The same line as points.
    fn points(&self, out: f32) -> Vec<Pos2>;
}

struct Circle {
    center: Pos2,
    inner: f32,
}

impl Outline for Circle {
    fn stroke(&self, p: &Painter, out: f32, stroke: Stroke) {
        p.circle_stroke(self.center, self.inner + out, stroke);
    }

    fn points(&self, out: f32) -> Vec<Pos2> {
        const N: usize = 72;
        (0..N).map(|i| self.center + (self.inner + out) * egui::Vec2::angled(i as f32 / N as f32 * std::f32::consts::TAU)).collect()
    }
}

/// A call's tile: its lines go inwards from its edge.
struct Tile {
    rect: Rect,
    rounding: f32,
}

impl Outline for Tile {
    fn stroke(&self, p: &Painter, out: f32, stroke: Stroke) {
        p.rect_stroke(self.rect.shrink(out), (self.rounding - out).max(0.0), stroke);
    }

    fn points(&self, out: f32) -> Vec<Pos2> {
        let mut path = Vec::new();
        egui::epaint::tessellator::path::rounded_rectangle(&mut path, self.rect.shrink(out), egui::Rounding::same((self.rounding - out).max(0.0)));
        path
    }
}

/// Around a picture, `inner` from its middle to the ring's inner edge.
/// `width` is Discord's; `strength` fades it in and out.
pub fn circle(p: &Painter, center: Pos2, inner: f32, width: f32, strength: f32) {
    paint(p, &Circle { center, inner }, center, width, strength, (inner * 0.16).clamp(3.0, 9.0));
}

/// Around a call's tile, inside its edge.
pub fn tile(p: &Painter, rect: Rect, rounding: f32, width: f32, strength: f32) {
    paint(p, &Tile { rect, rounding }, rect.center(), width, strength, 9.0);
}

/// The soft light under a call's picture.
pub fn halo(p: &Painter, center: Pos2, radius: f32, strength: f32) {
    let (shape, color, _) = look();
    let color = if shape == RAINBOW { Color32::WHITE } else { color };
    p.circle_filled(center, radius, color.gamma_multiply(0.16 * strength));
}

/// `glow`: how far its light reaches.
fn paint(p: &Painter, line: &impl Outline, middle: Pos2, width: f32, strength: f32, glow: f32) {
    let (shape, color, times) = look();
    let (width, color) = (width * times, color.gamma_multiply(strength));
    let half = width / 2.0;
    match shape {
        DOUBLE => {
            let thin = width * 0.6;
            line.stroke(p, thin / 2.0, Stroke::new(thin, color));
            line.stroke(p, thin * 1.5 + width.max(1.5) * 0.6, Stroke::new(thin, color.gamma_multiply(0.7)));
        }
        DASHES => {
            let path = line.points(half);
            // As long as the space after them, and none cut short.
            let n = (length(&path) / (width * 4.0)).round().clamp(6.0, 90.0) as usize;
            const PER: usize = 4;
            let points = even(&path, n * 2 * PER);
            for dash in points.chunks(2 * PER) {
                p.add(Shape::line(dash[..=PER].to_vec(), Stroke::new(width, color)));
            }
        }
        RAINBOW => {
            let points = even(&line.points(half), 72);
            let stroke = PathStroke::new_uv(width, move |_, at| {
                let hue = (at - middle).angle() / std::f32::consts::TAU + 0.5;
                Color32::from(egui::ecolor::Hsva::new(hue.fract(), 0.75, 1.0, 1.0)).gamma_multiply(strength)
            });
            p.add(Shape::closed_line(points, stroke));
        }
        _ => {
            if shape == GLOW {
                const STEPS: usize = 4;
                let step = glow / STEPS as f32;
                for i in 0..STEPS {
                    let faint = 0.36 * (1.0 - i as f32 / STEPS as f32).powi(2);
                    line.stroke(p, width + (i as f32 + 0.5) * step, Stroke::new(step + 0.5, color.gamma_multiply(faint)));
                }
            }
            line.stroke(p, half, Stroke::new(width, color));
        }
    }
}

impl RustCord {
    /// Its part of Settings → Voice & Video.
    pub(super) fn speaking_ring_ui(&mut self, ui: &mut Ui, t: &Theme) {
        subheading(ui, t, "Speaking Ring");
        note(ui, t, "The ring around people while they talk. Other people still see Discord's.");
        // How it looks in a call, and in the channel list.
        let me = self.store.me.as_ref();
        let name = me.map(|u| crate::streamer::name(u).into_owned()).unwrap_or_default();
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 84.0), Sense::hover());
        for (x, size, gap, width) in [(48.0, 64.0, 1.5, 3.0), (122.0, 24.0, 0.0, 2.0)] {
            let picture = Rect::from_center_size(row.left_center() + vec2(x, 0.0), vec2(size, size));
            super::paint_avatar(ui, picture, me.map(|u| u.avatar_or_default(128)), &name);
            circle(ui.painter(), picture.center(), size / 2.0 + gap, width, 1.0);
        }
        let mut changed = false;
        if let Some(i) = choice_row(ui, t, "speaking_shape", "Shape", "", &SHAPES, self.prefs.speaking_shape as usize) {
            self.prefs.speaking_shape = i as u8;
            changed = true;
        }
        if let Some(i) = choice_row(ui, t, "speaking_thickness", "Thickness", "", &THICKNESSES, self.prefs.speaking_thickness as usize) {
            self.prefs.speaking_thickness = i as u8;
            changed = true;
        }
        if u32::from(self.prefs.speaking_shape) != RAINBOW {
            ui.horizontal(|ui| {
                ui.set_height(36.0);
                ui.label(egui::RichText::new(crate::i18n::tr("Colour")).font(crate::style::medium(16.0)).color(t.header_primary));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut c = self.prefs.speaking_color.unwrap_or([VOICE_GREEN.r(), VOICE_GREEN.g(), VOICE_GREEN.b()]);
                    if super::own_look::color_button(ui, &mut c) {
                        self.prefs.speaking_color = Some(c);
                        changed = true;
                    }
                    if self.prefs.speaking_color.is_some() && Button::secondary("Reset").size(Size::Sm).show(ui, t).clicked() {
                        self.prefs.speaking_color = None;
                        changed = true;
                    }
                });
            });
        }
        if changed {
            self.save_prefs();
        }
        ui.add_space(12.0);
    }
}

/// The sides of a closed line.
fn sides(path: &[Pos2]) -> impl Iterator<Item = (Pos2, Pos2)> + '_ {
    path.iter().zip(path.iter().cycle().skip(1)).map(|(&a, &b)| (a, b))
}

fn length(path: &[Pos2]) -> f32 {
    sides(path).map(|(a, b)| a.distance(b)).sum()
}

/// `n` points spread evenly along a closed line.
fn even(path: &[Pos2], n: usize) -> Vec<Pos2> {
    let step = length(path) / n as f32;
    let mut out = Vec::with_capacity(n);
    let mut walked = 0.0;
    for (a, b) in sides(path) {
        let side = a.distance(b);
        while out.len() < n && out.len() as f32 * step <= walked + side && side > 0.0 {
            out.push(a.lerp(b, (out.len() as f32 * step - walked) / side));
        }
        walked += side;
    }
    // (Sums of fractions: the last one may just miss its place.)
    out.resize(n, path.first().copied().unwrap_or_default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    #[test]
    fn it_is_discords_until_changed() {
        assert_eq!(look(), (0, VOICE_GREEN, 1.0));
        set(4, Some([1, 2, 3]), 2);
        assert_eq!(look(), (RAINBOW, Color32::from_rgb(1, 2, 3), 1.75));
        // (Settings of a later version, say.)
        set(200, None, 200);
        assert_eq!(look(), (SHAPES.len() as u32 - 1, VOICE_GREEN, 1.75));
        set(0, None, 1);
        assert_eq!(look(), (0, VOICE_GREEN, 1.0));
    }

    #[test]
    fn points_are_spread_evenly() {
        let square = [pos2(0.0, 0.0), pos2(10.0, 0.0), pos2(10.0, 10.0), pos2(0.0, 10.0)];
        assert_eq!(length(&square), 40.0);
        let points = even(&square, 8);
        assert_eq!(points, [pos2(0.0, 0.0), pos2(5.0, 0.0), pos2(10.0, 0.0), pos2(10.0, 5.0), pos2(10.0, 10.0), pos2(5.0, 10.0), pos2(0.0, 10.0), pos2(0.0, 5.0)]);
        // Any number of them, around a circle too.
        let circle = Circle { center: pos2(50.0, 50.0), inner: 12.0 }.points(1.0);
        for n in [48, 72, 97] {
            let points = even(&circle, n);
            assert_eq!(points.len(), n);
            assert!(points.iter().all(|at| (at.distance(pos2(50.0, 50.0)) - 13.0).abs() < 0.05));
        }
        assert_eq!(even(&[], 3).len(), 3);
    }
}
