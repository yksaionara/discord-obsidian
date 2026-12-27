//! The three dots of "… is typing…".
//!
//! While they bounce they are a small picture of their own, so that only it
//! changes 30 times a second and not the whole window with it (see
//! `video::keep_drawing`).

use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect};

const RADIUS: f32 = 2.0;
/// From one dot's middle to the next one's.
const APART: f32 = 6.0;
const BOUNCE: f32 = 2.0;

/// How far up dot `k` is, from 0 to 1, at `now` (in seconds).
fn up(now: f64, k: usize) -> f32 {
    ((now * 2.4 - k as f64 * 0.35).rem_euclid(1.4) / 1.4 * std::f64::consts::TAU).sin().max(0.0) as f32
}

/// Where the dots are, and how strong: the first one rests at `first`.
fn dots(first: Pos2, now: Option<f64>) -> [(Pos2, f32); 3] {
    std::array::from_fn(|k| {
        let up = now.map_or(0.0, |now| up(now, k));
        (first + vec2(k as f32 * APART, -BOUNCE * up), 0.5 + 0.5 * up)
    })
}

/// Paints them, the first one's middle at `first`: bouncing, or at rest.
pub fn paint(p: &egui::Painter, first: Pos2, color: Color32, bounce: bool) {
    let ctx = p.ctx();
    if !bounce {
        for (place, strength) in dots(first, None) {
            p.circle_filled(place, RADIUS, color.gamma_multiply(strength));
        }
        return;
    }
    let id = egui::Id::new("typing-dots");
    let texture = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let texture = ctx.load_texture("typing-dots", egui::ColorImage::default(), egui::TextureOptions::NEAREST);
        ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
        texture
    });
    // Whole pixels, with room around the dots for their soft edges.
    let scale = ctx.pixels_per_point();
    let room = RADIUS + 1.0;
    let corner = ((first - vec2(room, room + BOUNCE)).to_vec2() * scale).floor();
    let size = (vec2(2.0 * (APART + room), 2.0 * room + BOUNCE) * scale).ceil() + vec2(1.0, 1.0);
    let place = Rect::from_min_size((corner / scale).to_pos2(), size / scale);
    p.image(texture.id(), place, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    let first = first.to_vec2() * scale - corner;
    crate::video::keep_drawing(ctx, texture, move |now| picture([size.x as usize, size.y as usize], first.to_pos2(), scale, color, now));
}

/// Someone's status dot while they type, as on Discord: a pill in their
/// status' colour, 25 px wide where the dot is 10, with three white dots
/// that light up in turn. `left`: how long until they stop counting.
pub fn paint_status(ui: &egui::Ui, center: Pos2, status: &str, ring: Color32, left: std::time::Duration) {
    let (p, ctx) = (ui.painter(), ui.ctx());
    ctx.request_repaint_after(left);
    let scale = ctx.pixels_per_point();
    let pill = Rect::from_center_size(center, vec2(25.0, 10.0));
    p.rect_filled(pill.expand(2.5), 7.5, ring);
    p.rect_filled(pill, 5.0, super::status_color(if status == "mobile" { "online" } else { status }));
    let place = |k: usize| vec2(PILL_APART * (k as f32 - 1.0), 0.0);
    if !super::animating() {
        for k in 0..3 {
            p.circle_filled(center + place(k), PILL_RADIUS, Color32::WHITE);
        }
        return;
    }
    // One picture for every pill on screen, made once a frame.
    let id = egui::Id::new("typing-status-dots");
    let size = (vec2(2.0 * (PILL_APART + PILL_RADIUS) + 2.0, 2.0 * PILL_RADIUS + 2.0) * scale).ceil();
    let frame = ctx.cumulative_pass_nr();
    let texture = match ctx.data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id)) {
        Some((at, texture)) if at == frame => texture,
        kept => {
            let texture = kept.map(|(_, t)| t).unwrap_or_else(|| ctx.load_texture("typing-status-dots", egui::ColorImage::default(), egui::TextureOptions::NEAREST));
            ctx.data_mut(|d| d.insert_temp(id, (frame, texture.clone())));
            crate::video::keep_drawing(ctx, texture.clone(), move |now| {
                let middle = (size / 2.0).to_pos2();
                let dots = std::array::from_fn(|k| (middle + place(k) * scale, 0.35 + 0.65 * up(now, k)));
                circles([size.x as usize, size.y as usize], dots, PILL_RADIUS * scale, Color32::WHITE)
            });
            texture
        }
    };
    let corner = ((center.to_vec2() * scale) - size / 2.0).round() / scale;
    p.image(texture.id(), Rect::from_min_size(corner.to_pos2(), size / scale), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
}

const PILL_RADIUS: f32 = 2.5;
const PILL_APART: f32 = 6.5;

/// The dots on nothing, `first` and `size` in pixels.
fn picture(size: [usize; 2], first: Pos2, scale: f32, color: Color32, now: f64) -> egui::ColorImage {
    circles(size, dots(Pos2::ZERO, Some(now)).map(|(dot, strength)| (first + dot.to_vec2() * scale, strength)), RADIUS * scale, color)
}

/// Three dots (middle, strength) of one radius on nothing, in pixels.
fn circles(size: [usize; 2], dots: [(Pos2, f32); 3], radius: f32, color: Color32) -> egui::ColorImage {
    let mut picture = egui::ColorImage::new(size, Color32::TRANSPARENT);
    for (middle, strength) in dots {
        let color = color.gamma_multiply(strength);
        for (i, pixel) in picture.pixels.iter_mut().enumerate() {
            let at = pos2((i % size[0]) as f32 + 0.5, (i / size[0]) as f32 + 0.5);
            let covered = (radius - at.distance(middle) + 0.5).clamp(0.0, 1.0);
            if covered > 0.0 {
                // (As soft as egui's own small circles.)
                *pixel = color.gamma_multiply(covered.powf(egui::epaint::FontImage::GAMMA));
            }
        }
    }
    picture
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dots_take_turns() {
        // At the top of its bounce a dot is strong, and two pixels higher.
        let top = 1.4 / 4.0 / 2.4;
        assert!((up(top, 0) - 1.0).abs() < 1e-3);
        assert!(up(1.4 / 2.4, 0) < 1e-6);
        assert!((up(top + 0.35 / 2.4, 1) - 1.0).abs() < 1e-3);
        // Weeks later too.
        assert!((up(top + 4e6 * 1.4 / 2.4, 0) - 1.0).abs() < 1e-3);

        let white = |x: usize, y: usize| picture([18, 9], pos2(3.0, 5.0), 1.0, Color32::WHITE, top).pixels[y * 18 + x].a();
        assert_eq!(white(3, 3), 255, "the first is up");
        assert_eq!(white(3, 6), 0);
        assert_eq!(white(0, 0), 0);
        assert!((120..=135).contains(&white(15, 5)), "the last one rests, half as strong");
    }
}
