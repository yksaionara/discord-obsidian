//! Discord's gradient and holographic role names (Enhanced Role Styles).
//!
//! Read from Discord web 2026-12-18 (its username `gradientStyle` and the
//! `twoColorGradient` / `threeColorGradient` / `usernameGradient` rules): in
//! a server with ENHANCED_ROLE_COLORS, a name whose colour role has a second
//! colour is filled with `linear-gradient(to right, 1st, 2nd, 1st)`
//! (holographic: `1st, 2nd, 3rd, 1st`), 100 px wide and repeated along the
//! name, clipped to its letters. While the message, the member row or the
//! mention is hovered, the gradient slides right by 100 px every 1.5 s (only
//! with full motion while the app is focused) and a copy blurred 4 px glows
//! behind it at 70 %. The light theme darkens it (`brightness(.85)`).

use discord::model::RoleColors;
use eframe::egui::{self, epaint::TextShape, vec2, Align2, Color32, FontId, Label, Painter, Pos2, Rect, Response, Stroke, Ui};
use std::sync::Arc;

/// One repeat of the gradient (`background-size: 100px auto`).
const TILE: f32 = 100.0;
/// Seconds the hover animation takes to slide it one repeat.
const PERIOD: f64 = 1.5;
/// Eight directions, for the rings of faint copies that stand in for the blur.
const RING: [(f32, f32); 8] = [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.7, -0.7), (0.7, 0.7), (-0.7, 0.7), (0.7, -0.7)];

/// A role's gradient as names are filled with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoleGradient {
    /// The stops, evenly spaced over one repeat (`len` of them; the last is
    /// the first again).
    stops: [Color32; 4],
    len: usize,
}

impl RoleGradient {
    /// The gradient of `colors` (None for a solid colour), with the
    /// Accessibility saturation and, in the light theme, Discord's darkening.
    pub fn new(colors: RoleColors, light: bool) -> Option<Self> {
        let second = colors.secondary_color?;
        let shade = |c: u32| {
            let c = crate::style::rgb(super::custom_color(c));
            if light {
                let dim = |v: u8| (v as f32 * 0.85).round() as u8;
                Color32::from_rgb(dim(c.r()), dim(c.g()), dim(c.b()))
            } else {
                c
            }
        };
        let first = shade(colors.primary_color);
        Some(match colors.tertiary_color {
            Some(third) => Self { stops: [first, shade(second), shade(third), first], len: 4 },
            None => Self { stops: [first, shade(second), first, first], len: 3 },
        })
    }

    /// The same at `k` opacity (the dimmed name over a reply).
    pub fn faded(mut self, k: f32) -> Self {
        for s in &mut self.stops {
            *s = s.gamma_multiply(k);
        }
        self
    }

    /// The colour `x` px from the name's left edge, with the gradient slid
    /// `shift` px to the right.
    pub fn at(&self, x: f32, shift: f32) -> Color32 {
        super::along(&self.stops[..self.len], ((x - shift) / TILE).rem_euclid(1.0))
    }

    /// Its first colour (what a name's underline and fallback take).
    pub fn first(&self) -> Color32 {
        self.stops[0]
    }
}

/// How far the gradient has slid: it moves while `slide` and animations
/// play (asking for the next frame), else it rests at 0.
fn shift(ctx: &egui::Context, slide: bool) -> f32 {
    if !slide || !super::animating() {
        return 0.0;
    }
    // About 30 frames a second: the colours drift smoothly enough at half
    // the cost of every frame.
    ctx.request_repaint_after(std::time::Duration::from_millis(33));
    (ctx.input(|i| i.time) / PERIOD).fract() as f32 * TILE
}

/// Discord's glow (`usernameGlowActive`): the gradient letters blurred 4 px
/// at 70 % behind the name; here two rings of faint copies.
fn glow(painter: &Painter, pos: Pos2, filled: &Arc<egui::Galley>) {
    for (r, k) in [(1.5_f32, 0.08_f32), (3.0, 0.05)] {
        for (dx, dy) in RING {
            painter.add(TextShape::new(pos + vec2(dx * r, dy * r), filled.clone(), Color32::WHITE).with_opacity_factor(k));
        }
    }
}

/// Paint `galley` (laid out in any colour) at `pos` filled with `g`: with
/// the glow behind it when `glowing`, sliding when `slide`.
pub fn paint(painter: &Painter, pos: Pos2, galley: &Arc<egui::Galley>, g: RoleGradient, glowing: bool, slide: bool) {
    let shift = shift(painter.ctx(), slide);
    let filled = super::mask_fill(painter, galley, |p| g.at(p.x, shift));
    if glowing {
        glow(painter, pos, &filled);
    }
    painter.add(TextShape::new(pos, filled, g.first()));
}

/// `Painter::text` for a name: in `g` when set (glowing and sliding while
/// `active`), else in `color`. Returns the drawn rect.
#[allow(clippy::too_many_arguments)]
pub fn paint_text(painter: &Painter, pos: Pos2, align: Align2, text: String, font: FontId, color: Color32, g: Option<RoleGradient>, active: bool) -> Rect {
    let Some(g) = g else {
        return painter.text(pos, align, text, font, color);
    };
    let galley = painter.layout_no_wrap(text, font, color);
    let rect = align.anchor_size(pos, galley.size());
    paint(painter, rect.min, &galley, g, active, active);
    rect
}

/// A name label: its text in `g` when set (glowing and sliding while
/// `active`), else the label as it is. `selectable` (when given) replaces
/// the label's own choice.
pub fn label(ui: &mut Ui, label: Label, selectable: Option<bool>, g: Option<RoleGradient>, active: bool) -> Response {
    let label = match selectable {
        Some(s) => label.selectable(s),
        None => label,
    };
    let Some(g) = g else { return ui.add(label) };
    let selectable = selectable.unwrap_or_else(|| ui.style().interaction.selectable_labels);
    let (pos, galley, response) = label.layout_in_ui(ui);
    if ui.is_rect_visible(response.rect) {
        let shift = shift(ui.ctx(), active);
        let filled = super::mask_fill(ui.painter(), &galley, |p| g.at(p.x, shift));
        if active {
            glow(ui.painter(), pos, &filled);
        }
        if selectable {
            egui::text_selection::LabelSelectionState::label_text_selection(ui, &response, pos, filled, g.first(), Stroke::NONE);
        } else {
            ui.painter().add(TextShape::new(pos, filled, g.first()));
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRADIENT: RoleColors = RoleColors { primary_color: 0xff0000, secondary_color: Some(0x0000ff), tertiary_color: None };

    #[test]
    fn solid_colours_are_no_gradient() {
        assert_eq!(RoleGradient::new(RoleColors::solid(0x3498db), false), None);
    }

    #[test]
    fn a_gradient_runs_there_and_back_every_100_px() {
        let g = RoleGradient::new(GRADIENT, false).unwrap();
        let (red, blue) = (Color32::from_rgb(255, 0, 0), Color32::from_rgb(0, 0, 255));
        assert_eq!(g.first(), red);
        assert_eq!(g.at(0.0, 0.0), red);
        assert_eq!(g.at(50.0, 0.0), blue);
        // Back to the first colour, and the same again in the next repeat.
        assert_eq!(g.at(99.999, 0.0), g.at(-0.001, 0.0));
        assert_eq!(g.at(150.0, 0.0), blue);
        assert_eq!(g.at(25.0, 0.0), g.at(75.0, 0.0));
        // Sliding moves the colours right.
        assert_eq!(g.at(70.0, 20.0), blue);
    }

    #[test]
    fn holographic_has_three_stops_and_the_light_theme_darkens() {
        let holo = RoleColors { primary_color: 0xa9c9ff, secondary_color: Some(0xffbbec), tertiary_color: Some(0xffc3a0) };
        let g = RoleGradient::new(holo, false).unwrap();
        assert_eq!(g.at(100.0 / 3.0, 0.0), Color32::from_rgb(0xff, 0xbb, 0xec));
        assert_eq!(g.at(200.0 / 3.0, 0.0), Color32::from_rgb(0xff, 0xc3, 0xa0));
        let light = RoleGradient::new(GRADIENT, true).unwrap();
        assert_eq!(light.first(), Color32::from_rgb(217, 0, 0));
    }
}
