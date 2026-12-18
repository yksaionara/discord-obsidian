//! The composer's GIF button just after a GIF became a favourite (from the
//! GIF picker or the star on a picture in chat): Discord's pulse, from its
//! web client's GIF button (read 2026-12-16).

use crate::style::{icon, icon_font};
use eframe::egui::{self, emath::TSTransform, vec2, Color32, Painter, Pos2, Rect, Ui};
use std::cell::Cell;

/// The button's pulse (0.6 s), and how long it says so (2 s).
const BUTTON_PULSE: f32 = 0.6;
const BUTTON_NOTE: f32 = 2.0;

thread_local! {
    /// When a GIF last became a favourite.
    static ADDED: Cell<Option<f64>> = const { Cell::new(None) };
}

/// A GIF has just become a favourite.
pub fn note_added(ctx: &egui::Context) {
    ADDED.set(Some(ctx.input(|i| i.time)));
}

/// How long ago a GIF became a favourite, within the composer GIF button's
/// 2 s of fuss after it.
pub fn since_added(ctx: &egui::Context) -> Option<f32> {
    let since = (ctx.input(|i| i.time) - ADDED.get()?) as f32;
    (since < BUTTON_NOTE).then_some(since)
}

/// The composer's GIF button `since` seconds after a GIF became a
/// favourite: Discord's pulse (0.6 s) fades the icon to 30 % and grows it
/// back from its resting 86 %, and back again. Draws it, keeps the frames
/// coming while it lasts.
pub fn paint_gif_button(ui: &Ui, center: Pos2, colour: Color32, since: Option<f32>) {
    let x = since.map_or(1.0, |s| s / BUTTON_PULSE);
    let (alpha, scale) = if x < 1.0 {
        let k = if x < 0.5 { super::motion::ease(x / 0.5) } else { 1.0 - super::motion::ease((x - 0.5) / 0.5) };
        (0.3 + 0.7 * k, 0.85714 + 0.14286 * k)
    } else {
        (1.0, 1.0)
    };
    paint_icon_scaled(ui.painter(), center, icon::GIF, scale, colour.gamma_multiply(alpha));
    if let Some(s) = since {
        if s < BUTTON_PULSE {
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32(BUTTON_NOTE - s));
        }
    }
}

/// A 20 px icon at `center`, `scale` times its size. The text is laid out
/// at 20 px and its shape scaled, so no other size is added to the font atlas.
fn paint_icon_scaled(painter: &Painter, center: Pos2, glyph: &str, scale: f32, colour: Color32) {
    if scale == 1.0 {
        super::paint_icon(painter, Rect::from_center_size(center, vec2(20.0, 20.0)), glyph, colour);
        return;
    }
    let galley = painter.layout_no_wrap(glyph.to_string(), icon_font(20.0), colour);
    let mut shape = egui::Shape::galley(center - galley.size() / 2.0, galley, colour);
    shape.transform(TSTransform::new(center.to_vec2() * (1.0 - scale), scale));
    painter.add(shape);
}
