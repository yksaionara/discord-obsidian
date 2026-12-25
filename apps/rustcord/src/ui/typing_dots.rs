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

/// The dots on nothing, `first` and `size` in pixels.
fn picture(size: [usize; 2], first: Pos2, scale: f32, color: Color32, now: f64) -> egui::ColorImage {
    let mut picture = egui::ColorImage::new(size, Color32::TRANSPARENT);
    for (dot, strength) in dots(Pos2::ZERO, Some(now)) {
        let middle = first + dot.to_vec2() * scale;
        let color = color.gamma_multiply(strength);
        for (i, pixel) in picture.pixels.iter_mut().enumerate() {
            let at = pos2((i % size[0]) as f32 + 0.5, (i / size[0]) as f32 + 0.5);
            let covered = (RADIUS * scale - at.distance(middle) + 0.5).clamp(0.0, 1.0);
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
