//! Typing indicators people have styled themselves (Discord's, for Nitro):
//! up to three emojis in place of the dots, how they move, and a word of
//! their own for "typing".
//!
//! Discord sends the style with the typing event itself, and it counts for
//! as long as that person types. As the dots (see `typing_dots`), what moves
//! is a small picture of its own, and the window around it rests.

use std::sync::Arc;

use discord::Id;
use eframe::egui::{self, pos2, vec2, Color32, ColorImage, Pos2, Rect, Vec2};
use serde_json::Value;

/// An emoji's size, and the space between two.
const SIZE: f32 = 12.0;
const GAP: f32 = 4.0;
/// Room around them in the moving picture: they grow and rise a little.
const ROOM: f32 = 2.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Motion {
    #[default]
    None,
    Pulse,
    Ring,
    Wave,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypingStyle {
    /// Where their pictures are, three at most.
    emojis: Vec<String>,
    motion: Motion,
    /// What stands for " is typing…", in English.
    verb: Option<&'static str>,
}

impl TypingStyle {
    /// Discord's `typing_indicator_style`; `None` for somebody without one.
    pub fn from_value(v: &Value) -> Option<Self> {
        let emojis: Vec<String> = v["emojis"].as_array().into_iter().flatten().filter_map(emoji).take(3).collect();
        let motion = match v["animation"].as_u64() {
            // (Only three of them move.)
            _ if emojis.len() != 3 => Motion::None,
            Some(1) => Motion::Pulse,
            Some(2) => Motion::Ring,
            Some(3) => Motion::Wave,
            _ => Motion::None,
        };
        let style = Self { emojis, motion, verb: v["typing_suggestion"].as_u64().and_then(verb) };
        (!style.emojis.is_empty() || style.verb.is_some()).then_some(style)
    }

    pub fn has_emojis(&self) -> bool {
        !self.emojis.is_empty()
    }

    /// " is typing…", or what they have in its place, in English.
    pub fn verb(&self) -> &'static str {
        self.verb.unwrap_or(" is typing…")
    }
}

fn emoji(v: &Value) -> Option<String> {
    if let Some(id) = Id::from_value(&v["custom_emoji_id"]) {
        return Some(discord::model::emoji_url(id, v["animated"] == true, 48));
    }
    v["unicode_emoji"].as_str().filter(|e| !e.is_empty()).map(crate::emoji::twemoji_url)
}

fn verb(suggestion: u64) -> Option<&'static str> {
    Some(match suggestion {
        1 => " is yapping…",
        2 => " is venting…",
        3 => " is oversharing…",
        4 => " is barking…",
        5 => " is babbling…",
        6 => " is daydreaming…",
        7 => " is meowing…",
        8 => " is purring…",
        9 => " is chirping…",
        10 => " is keysmashing…",
        11 => " is thinking…",
        12 => " is squeaking…",
        _ => return None,
    })
}

/// How long one round takes, and how much later the next emoji begins.
const ROUND: f64 = 1.28;
const RING_ROUND: f64 = 1.6;
const LATER: f64 = 0.32;

/// How emoji `k` stands at `now` (in seconds): moved by how much of its own
/// size, and how large.
fn pose(motion: Motion, now: f64, k: usize) -> (Vec2, f32) {
    let now = now - k as f64 * LATER;
    // There and back in the first half of each round, then still.
    let up = || {
        let p = (now / ROUND).rem_euclid(1.0) * 4.0;
        let p = if p < 1.0 { p } else { (2.0 - p).max(0.0) };
        (p * p * (3.0 - 2.0 * p)) as f32
    };
    match motion {
        Motion::None => (Vec2::ZERO, 1.0),
        Motion::Pulse => (Vec2::ZERO, 1.0 + 0.16 * up()),
        Motion::Wave => (vec2(0.0, -0.12 * up()), 1.0),
        Motion::Ring => {
            let (sin, cos) = ((now / RING_ROUND).rem_euclid(1.0) * std::f64::consts::TAU).sin_cos();
            (0.0625 * vec2(-sin as f32, cos as f32 - 1.0), 1.0)
        }
    }
}

/// Paints the emojis in a row around `middle`: moving, or at rest.
pub fn paint(ui: &egui::Ui, p: &egui::Painter, middle: Pos2, style: &TypingStyle, moves: bool) {
    let n = style.emojis.len();
    let first = middle - vec2((SIZE + GAP) * (n as f32 - 1.0) / 2.0, 0.0);
    if !moves || style.motion == Motion::None {
        for (k, url) in style.emojis.iter().enumerate() {
            let place = Rect::from_center_size(first + vec2((SIZE + GAP) * k as f32, 0.0), Vec2::splat(SIZE));
            let url = super::anim_if(url, moves);
            if let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(url).load_for_size(ui.ctx(), place.size()) {
                p.image(texture.id, super::contained(place, texture.size), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
            }
        }
        return;
    }
    let ctx = ui.ctx();
    // (An animated one is its first frame here: Discord moves it instead.)
    let pictures: Vec<Option<Arc<ColorImage>>> = style
        .emojis
        .iter()
        .map(|url| match ctx.try_load_image(&super::anim_if(url, false), egui::SizeHint::default()) {
            Ok(egui::load::ImagePoll::Ready { image }) => Some(image),
            _ => None,
        })
        .collect();
    let id = egui::Id::new("typing-style");
    let texture = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let texture = ctx.load_texture("typing-style", ColorImage::default(), egui::TextureOptions::NEAREST);
        ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
        texture
    });
    // Whole pixels, so that the picture isn't resized once more.
    let scale = ctx.pixels_per_point();
    let corner = ((first - Vec2::splat(SIZE / 2.0 + ROOM)).to_vec2() * scale).floor();
    let size = (vec2((SIZE + GAP) * (n as f32 - 1.0) + SIZE + 2.0 * ROOM, SIZE + 2.0 * ROOM) * scale).ceil() + vec2(1.0, 1.0);
    p.image(texture.id(), Rect::from_min_size((corner / scale).to_pos2(), size / scale), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    let (first, motion) = (first.to_vec2() * scale - corner, style.motion);
    crate::video::keep_drawing(ctx, texture, move |now| {
        let mut out = ColorImage::new([size.x as usize, size.y as usize], Color32::TRANSPARENT);
        for (k, picture) in pictures.iter().enumerate() {
            let Some(picture) = picture else { continue };
            let (moved, large) = pose(motion, now, k);
            let middle = first + (vec2((SIZE + GAP) * k as f32, 0.0) + moved * SIZE) * scale;
            draw(&mut out, picture, middle.to_pos2(), SIZE * large * scale);
        }
        out
    });
}

/// Samples along each side of a pixel: the pictures are several times larger
/// than they are shown.
const SAMPLES: usize = 4;

/// Draws `picture` onto `out`, its longer side `side` pixels, its middle at
/// `middle`.
fn draw(out: &mut ColorImage, picture: &ColorImage, middle: Pos2, side: f32) {
    let [w, h] = picture.size;
    if w == 0 || h == 0 || side <= 0.0 {
        return;
    }
    // One pixel of `out`, in the picture's.
    let step = w.max(h) as f32 / side;
    let half = vec2(w as f32, h as f32) / 2.0;
    let place = Rect::from_center_size(middle, 2.0 * half / step);
    let columns = place.left().floor().max(0.0) as usize..(place.right().ceil().max(0.0) as usize).min(out.size[0]);
    let rows = place.top().floor().max(0.0) as usize..(place.bottom().ceil().max(0.0) as usize).min(out.size[1]);
    for y in rows {
        for x in columns.clone() {
            let mut sum = [0u32; 4];
            for s in 0..SAMPLES * SAMPLES {
                let inside = vec2((s % SAMPLES) as f32 + 0.5, (s / SAMPLES) as f32 + 0.5) / SAMPLES as f32;
                let at = (pos2(x as f32, y as f32) + inside - middle) * step + half;
                if at.x >= 0.0 && at.y >= 0.0 && at.x < w as f32 && at.y < h as f32 {
                    for (sum, part) in sum.iter_mut().zip(picture.pixels[at.y as usize * w + at.x as usize].to_array()) {
                        *sum += part as u32;
                    }
                }
            }
            let [r, g, b, a] = sum.map(|part| (part / (SAMPLES * SAMPLES) as u32) as u8);
            if a > 0 {
                // (The emojis never touch each other.)
                out.pixels[y * out.size[0] + x] = Color32::from_rgba_premultiplied(r, g, b, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_style_is_what_discord_sends() {
        let style = TypingStyle::from_value(&json!({
            "emojis": [{ "unicode_emoji": "🐶" }, { "custom_emoji_id": "5" }, { "custom_emoji_id": "6", "animated": true }],
            "animation": 3, "typing_suggestion": 4,
        }))
        .unwrap();
        assert_eq!(style.motion, Motion::Wave);
        assert_eq!(style.verb(), " is barking…");
        assert!(style.emojis[1].contains("/emojis/5.png") && style.emojis[2].contains("/emojis/6.gif"));

        // Two emojis don't move, and what isn't known is left out.
        let two = TypingStyle::from_value(&json!({ "emojis": [{ "unicode_emoji": "🐶" }, { "unicode_emoji": "" }, { "custom_emoji_id": "5" }], "animation": 1, "typing_suggestion": 99 })).unwrap();
        assert_eq!((two.emojis.len(), two.motion, two.verb()), (2, Motion::None, " is typing…"));
        assert_eq!(TypingStyle::from_value(&Value::Null), None);
        assert_eq!(TypingStyle::from_value(&json!({ "emojis": [], "animation": 2, "typing_suggestion": 0 })), None);
        assert!(!TypingStyle::from_value(&json!({ "typing_suggestion": 7 })).unwrap().has_emojis());
    }

    #[test]
    fn they_take_turns() {
        let near = |a: (Vec2, f32), b: (Vec2, f32)| assert!((a.0 - b.0).length() < 1e-3 && (a.1 - b.1).abs() < 1e-3, "{a:?} {b:?}");
        near(pose(Motion::Pulse, 0.32, 0), (Vec2::ZERO, 1.16));
        near(pose(Motion::Pulse, 0.32, 1), (Vec2::ZERO, 1.0));
        near(pose(Motion::Pulse, 0.64, 1), (Vec2::ZERO, 1.16));
        near(pose(Motion::Pulse, 1.0, 0), (Vec2::ZERO, 1.0));
        near(pose(Motion::Wave, 0.32 + 1.28 * 1e5, 0), (vec2(0.0, -0.12), 1.0));
        // Around a circle that begins and ends where the emoji rests.
        near(pose(Motion::Ring, 0.0, 0), (Vec2::ZERO, 1.0));
        near(pose(Motion::Ring, 0.8, 0), (vec2(0.0, -0.125), 1.0));
        near(pose(Motion::None, 0.5, 2), (Vec2::ZERO, 1.0));
    }

    #[test]
    fn a_picture_keeps_its_colour_and_place() {
        let red = ColorImage::new([72, 72], Color32::RED);
        let mut out = ColorImage::new([20, 20], Color32::TRANSPARENT);
        draw(&mut out, &red, pos2(10.0, 10.0), 12.0);
        let at = |x: usize, y: usize| out.pixels[y * 20 + x];
        assert_eq!(at(10, 10), Color32::RED);
        assert_eq!((at(4, 4), at(15, 15)), (Color32::RED, Color32::RED));
        assert_eq!((at(3, 10), at(16, 10)), (Color32::TRANSPARENT, Color32::TRANSPARENT));

        // A wide one keeps its shape, and one half outside does no harm.
        let mut out = ColorImage::new([20, 20], Color32::TRANSPARENT);
        draw(&mut out, &ColorImage::new([72, 36], Color32::RED), pos2(10.0, 10.0), 12.0);
        assert_eq!((out.pixels[10 * 20 + 10], out.pixels[5 * 20 + 10]), (Color32::RED, Color32::TRANSPARENT));
        draw(&mut out, &red, pos2(-2.0, 21.0), 12.0);
        assert_eq!(out.pixels[19 * 20], Color32::RED);
    }
}
