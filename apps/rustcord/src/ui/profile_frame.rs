//! Profile frames: the decoration from Discord's shop that goes around a
//! profile card and pokes out over its edges. A frame is a shop product
//! (`/collectibles-products/<sku>`) with a few pictures, some behind the card
//! and some in front, drawn for a card `inner_width` wide and scaled to the
//! one on screen. Follows Discord web's (module 304517 and its CSS, read
//! 2026-12-24).

use super::RustCord;
use discord::model::Id;
use eframe::egui::{self, pos2, vec2, Color32, Rect, Shape, TextureId, Vec2};
use serde::Deserialize;
use serde_json::Value;

/// Discord fades a frame in once its pictures are there.
const FADE_S: f32 = 0.15;
/// Side pictures that only fit a tall card are left off one as wide as this
/// against its height.
const WIDE_CARD: f32 = 300.0 / 480.0;

#[derive(Deserialize)]
#[serde(default)]
struct Product {
    inner_width: f32,
    /// How far the pictures reach past the card, at `inner_width`.
    overflow_top: f32,
    overflow_bottom: f32,
    overflow_horizontal: f32,
    layers: Vec<Layer>,
}

impl Default for Product {
    fn default() -> Self {
        Self { inner_width: 1200.0, overflow_top: 304.0, overflow_bottom: 212.0, overflow_horizontal: 56.0, layers: Vec::new() }
    }
}

#[derive(Deserialize)]
struct Layer {
    id: Id,
    #[serde(rename = "type")]
    kind: Kind,
    order: Order,
    #[serde(default)]
    anchor: Anchor,
    /// Made for a tall card only.
    #[serde(default)]
    responsive: bool,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    /// Across the card's top or bottom edge.
    Staple,
    /// Down both sides, as tall as the card.
    Rail,
    /// Down both sides, repeated for as long as the card is.
    Border,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Order {
    Front,
    Back,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Anchor {
    Top,
    Bottom,
    #[default]
    Center,
}

/// How far a frame reaches past the card it is around.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Overflow {
    pub top: f32,
    pub bottom: f32,
    pub side: f32,
}

/// A frame around a popout is left out in a window this short, as in Discord.
pub(super) const SHORT_WINDOW: f32 = 480.0;

/// A frame's pictures around a card, to be drawn behind and in front of it.
#[derive(Default)]
pub(super) struct FrameShapes {
    pub back: Vec<Shape>,
    pub front: Vec<Shape>,
}

/// Where `layer`, a picture of `size`, goes around `card`: each place, and the
/// part of the picture that shows there (its UV rect).
fn places(product: &Product, layer: &Layer, size: Vec2, card: Rect) -> Vec<(Rect, Rect)> {
    let scale = card.width() / product.inner_width.max(1.0);
    let left = card.left() - product.overflow_horizontal * scale;
    let width = card.width() + 2.0 * product.overflow_horizontal * scale;
    let height = width * size.y / size.x.max(1.0);
    let at = |top: f32| Rect::from_min_size(pos2(left, top), vec2(width, height));
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    match layer.kind {
        Kind::Staple if layer.anchor == Anchor::Bottom => vec![(at(card.bottom() + product.overflow_bottom * scale - height), whole)],
        Kind::Staple => vec![(at(card.top() - product.overflow_top * scale), whole)],
        Kind::Rail => {
            let top = match layer.anchor {
                Anchor::Top => card.top(),
                Anchor::Bottom => card.bottom() - height,
                Anchor::Center => card.center().y - height / 2.0,
            };
            within(at(top), card).into_iter().collect()
        }
        Kind::Border if height < 1.0 => Vec::new(),
        Kind::Border => (0..(card.height() / height).ceil() as usize).filter_map(|n| within(at(card.top() + n as f32 * height), card)).collect(),
    }
}

/// A picture over `rect` cut to the height of `card`, and the part left of it.
fn within(rect: Rect, card: Rect) -> Option<(Rect, Rect)> {
    let (top, bottom) = (rect.top().max(card.top()), rect.bottom().min(card.bottom()));
    if bottom <= top {
        return None;
    }
    let v = |y: f32| (y - rect.top()) / rect.height();
    Some((Rect::from_x_y_ranges(rect.x_range(), top..=bottom), Rect::from_min_max(pos2(0.0, v(top)), pos2(1.0, v(bottom)))))
}

impl RustCord {
    /// The profile frame `user` wears (in `guild`), asking Discord what it is
    /// made of the first time.
    pub(super) fn want_profile_frame(&mut self, user: Id, guild: Option<Id>) -> Option<Id> {
        let sku = self.profile_for(user, guild)?.profile_frame()?;
        let locale = discord::http::account_locale().unwrap_or_else(|| "en-US".into());
        self.api_get_once(&format!("frame:{sku}"), format!("/collectibles-products/{sku}?locale={locale}"));
        Some(sku)
    }

    /// The room frame `sku` takes around a popout `width` wide: Discord keeps
    /// it free, so the frame isn't cut off at the window's edge.
    pub(super) fn frame_overflow(&self, ctx: &egui::Context, sku: Option<Id>, width: f32) -> Overflow {
        let Some(sku) = sku.filter(|_| ctx.screen_rect().height() > SHORT_WINDOW) else { return Overflow::default() };
        let Some(Ok(answer)) = self.api_results.get(&format!("frame:{sku}")) else { return Overflow::default() };
        let Some(product) = frame_of(answer) else { return Overflow::default() };
        let scale = width / product.inner_width.max(1.0);
        Overflow { top: product.overflow_top * scale, bottom: product.overflow_bottom * scale, side: product.overflow_horizontal * scale }
    }

    /// Frame `sku` around `card`, once every picture of it has come.
    /// `short_window`: at this window height Discord has no room for one.
    pub(super) fn profile_frame_shapes(&self, ctx: &egui::Context, card: Rect, sku: Option<Id>, short_window: f32) -> FrameShapes {
        let mut out = FrameShapes::default();
        let Some(sku) = sku.filter(|_| ctx.screen_rect().height() > short_window && card.is_positive()) else { return out };
        let Some(Ok(answer)) = self.api_results.get(&format!("frame:{sku}")) else { return out };
        let Some(product) = frame_of(answer) else { return out };
        // Decoded as wide as it is on screen: at its own 1312 × 2528 one
        // picture takes 13 MB, and a frame has up to six.
        let px = (card.width() * (1.0 + 2.0 * product.overflow_horizontal / product.inner_width.max(1.0)) * ctx.pixels_per_point()).ceil() as u32;
        let picture = |layer: &Layer| {
            let uri = format!("https://cdn.discordapp.com/media/v1/collectibles-shop/{sku}/{}/static#fit={px}x1", layer.id);
            match egui::Image::new(uri).load_for_size(ctx, card.size()) {
                Ok(egui::load::TexturePoll::Ready { texture }) => Some(texture),
                _ => None,
            }
        };
        let layers: Vec<&Layer> = product.layers.iter().filter(|l| !l.responsive || card.aspect_ratio() < WIDE_CARD).collect();
        let pictures: Vec<_> = layers.iter().filter_map(|l| picture(l)).collect();
        let ready = !layers.is_empty() && pictures.len() == layers.len();
        let shown = ctx.animate_bool_with_time(egui::Id::new(("profile_frame", sku.0, card.width() as i32)), ready, FADE_S);
        if !ready {
            return out;
        }
        let tint = Color32::WHITE.gamma_multiply(shown);
        for (layer, picture) in layers.into_iter().zip(pictures) {
            let into = if layer.order == Order::Back { &mut out.back } else { &mut out.front };
            into.extend(places(&product, layer, picture.size, card).into_iter().map(|(rect, uv)| image(picture.id, rect, uv, tint)));
        }
        out
    }
}

fn image(texture: TextureId, rect: Rect, uv: Rect, tint: Color32) -> Shape {
    Shape::image(texture, rect, uv, tint)
}

/// The frame in a shop product's answer.
fn frame_of(answer: &Value) -> Option<Product> {
    let item = answer["items"].as_array()?.iter().find(|i| i["layers"].is_array())?;
    Product::deserialize(item).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Hello Kitty and Friends" as the shop describes it (shortened).
    fn product() -> Product {
        let answer = serde_json::json!({"items": [
            {"type": 0, "asset": "a_1"},
            {"type": 3, "inner_width": 1200, "overflow_top": 298, "overflow_bottom": 211, "overflow_horizontal": 56, "layers": [
                {"anchor": "center", "id": "1", "order": "back", "responsive": true, "type": "rail"},
                {"anchor": "top", "id": "2", "order": "front", "responsive": false, "type": "staple"},
                {"anchor": "bottom", "id": "3", "order": "front", "responsive": false, "type": "staple"},
                {"anchor": "center", "id": "4", "order": "front", "responsive": false, "type": "border"}]}]});
        frame_of(&answer).expect("a frame")
    }

    #[test]
    fn staples_hang_over_the_edges() {
        let p = product();
        // A quarter of the size the pictures were made for.
        let card = Rect::from_min_size(pos2(100.0, 200.0), vec2(300.0, 500.0));
        let (top, uv) = places(&p, &p.layers[1], vec2(1312.0, 710.0), card)[0];
        assert_eq!((top.left(), top.top(), top.width()), (86.0, 125.5, 328.0));
        assert_eq!(uv, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));
        let (bottom, _) = places(&p, &p.layers[2], vec2(1312.0, 423.0), card)[0];
        assert_eq!(bottom.bottom(), 700.0 + 211.0 / 4.0);
    }

    #[test]
    fn the_sides_stay_within_the_card() {
        let p = product();
        let card = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 500.0));
        // 632 tall at this size, so 66 are cut off above and below.
        let (rail, uv) = places(&p, &p.layers[0], vec2(1312.0, 2528.0), card)[0];
        assert_eq!((rail.top(), rail.bottom()), (0.0, 500.0));
        assert!((uv.top() - 66.0 / 632.0).abs() < 1e-4 && (uv.bottom() - 566.0 / 632.0).abs() < 1e-4);
        // A border goes on for as long as the card does.
        let tall = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 1000.0));
        let border = places(&p, &p.layers[3], vec2(1312.0, 2528.0), tall);
        assert_eq!(border.iter().map(|(r, _)| (r.top(), r.bottom())).collect::<Vec<_>>(), [(0.0, 632.0), (632.0, 1000.0)]);
    }

    #[test]
    fn an_effect_is_no_frame() {
        assert!(frame_of(&serde_json::json!({"items": [{"type": 1, "effects": []}]})).is_none());
        assert!(frame_of(&Value::Null).is_none());
    }
}
