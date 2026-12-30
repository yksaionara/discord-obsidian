//! Draws egui's triangles without a GPU, into the premultiplied BGRA pixels
//! of the overlay's layered windows (UpdateLayeredWindow).
//!
//! A GL context per see-through window would cost tens of megabytes of
//! driver memory and a swap chain composited over the game; the overlay's
//! pictures are small and change only when something in them does, so the
//! CPU draws them. Colours are blended in gamma space, as egui's own GL
//! painter does, and text is drawn the way RustCord's glyph shader draws
//! grey (non-LCD) text: the atlas holds three texels per pixel, one per
//! subpixel, averaged here.

use eframe::egui::epaint::textures::TexturesDelta;
use eframe::egui::epaint::{ClippedPrimitive, ImageData, Primitive, Rect, TextureId, Vertex};
use std::collections::HashMap;

/// A texture's texels, as the overlay keeps them.
enum Texels {
    /// egui's font atlas: one opacity per texel (coverage ^ 0.45).
    Font(Vec<u8>),
    /// A picture: premultiplied RGBA.
    Rgba(Vec<[u8; 4]>),
}

struct Texture {
    width: usize,
    height: usize,
    texels: Texels,
}

/// The textures egui asked for, kept on the CPU.
#[derive(Default)]
pub struct Textures {
    map: HashMap<TextureId, Texture>,
}

impl Textures {
    /// New and changed textures (before drawing a frame).
    pub fn set(&mut self, delta: &TexturesDelta) {
        for (id, d) in &delta.set {
            let (width, height, texels) = match &d.image {
                ImageData::Font(f) => (f.size[0], f.size[1], Texels::Font(f.pixels.clone())),
                ImageData::Color(c) => (c.size[0], c.size[1], Texels::Rgba(c.pixels.iter().map(|p| p.to_array()).collect())),
                ImageData::Video(v) => (v.size[0], v.size[1], Texels::Rgba(v.to_color_image().pixels.iter().map(|p| p.to_array()).collect())),
            };
            match (d.pos, self.map.get_mut(id)) {
                // A patch of an existing texture.
                (Some([x0, y0]), Some(t)) => {
                    for y in 0..height {
                        let (dst, src) = ((y0 + y) * t.width + x0, y * width);
                        if y0 + y >= t.height || x0 + width > t.width {
                            break;
                        }
                        match (&mut t.texels, &texels) {
                            (Texels::Font(d), Texels::Font(s)) => d[dst..dst + width].copy_from_slice(&s[src..src + width]),
                            (Texels::Rgba(d), Texels::Rgba(s)) => d[dst..dst + width].copy_from_slice(&s[src..src + width]),
                            _ => {}
                        }
                    }
                }
                _ => {
                    self.map.insert(*id, Texture { width, height, texels });
                }
            }
        }
    }

    /// Textures egui is done with (after drawing a frame).
    pub fn free(&mut self, delta: &TexturesDelta) {
        for id in &delta.free {
            self.map.remove(id);
        }
    }
}

/// Where a picture goes: premultiplied BGRA rows of a window, and the
/// window's top left in the overlay's pixels.
pub struct Target<'a> {
    pub bgra: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    pub origin: [i32; 2],
    /// The part to draw, in the target's pixels ([left, top, right, bottom]);
    /// the rest keeps what it had. `None`: all of it.
    pub part: Option<[i32; 4]>,
}

/// A triangle of a frame: its clip rectangle, texture and corners.
type Corners<'a> = (Rect, TextureId, [&'a Vertex; 3]);

/// The part of the picture (in its pixels) that differs between two frames,
/// from their triangles: a widget dragged over a screen is a small part of
/// it. `[0; 4]`: nothing does. `None` when that can't be told.
pub fn changed(old: &[ClippedPrimitive], new: &[ClippedPrimitive], ppp: f32) -> Option<[i32; 4]> {
    fn triangles(all: &[ClippedPrimitive]) -> Option<Vec<Corners<'_>>> {
        let mut out = Vec::new();
        for p in all {
            let Primitive::Mesh(m) = &p.primitive else { return None };
            for t in m.indices.as_chunks::<3>().0 {
                let v = |i: usize| m.vertices.get(t[i] as usize);
                out.push((p.clip_rect, m.texture_id, [v(0)?, v(1)?, v(2)?]));
            }
        }
        Some(out)
    }
    let (old, new) = (triangles(old)?, triangles(new)?);
    let shorter = old.len().min(new.len());
    let same = |(a, b): (&Corners, &Corners)| a == b;
    let first = old.iter().zip(&new).take_while(|p| same(*p)).count();
    let last = old.iter().rev().zip(new.iter().rev()).take(shorter - first).take_while(|p| same(*p)).count();
    let mut part = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
    for (clip, _, corners) in old[first..old.len() - last].iter().chain(&new[first..new.len() - last]) {
        let bounds = corners.iter().fold(Rect::NOTHING, |r, v| r.union(Rect::from_min_max(v.pos, v.pos))).intersect(*clip);
        if bounds.min.x > bounds.max.x || bounds.min.y > bounds.max.y {
            continue;
        }
        // (`as` keeps an unbounded rectangle in range.)
        let (l, t) = ((bounds.min.x * ppp).floor() as i32, (bounds.min.y * ppp).floor() as i32);
        let (r, b) = ((bounds.max.x * ppp).ceil() as i32, (bounds.max.y * ppp).ceil() as i32);
        part = [part[0].min(l.saturating_sub(1)), part[1].min(t.saturating_sub(1)), part[2].max(r.saturating_add(1)), part[3].max(b.saturating_add(1))];
    }
    Some(if part[0] > part[2] { [0; 4] } else { part })
}

/// Gamma tables for glyphs (see the module docs).
struct Gamma {
    /// Atlas opacity → coverage.
    decode: [f32; 256],
    /// Coverage in 1/1024ths → the weight RustCord's shader gives text (^0.40).
    text: [u8; 1025],
    /// The same for fill masks (^1.0).
    mask: [u8; 1025],
}

fn gamma() -> &'static Gamma {
    static GAMMA: std::sync::OnceLock<Gamma> = std::sync::OnceLock::new();
    GAMMA.get_or_init(|| {
        let mut g = Gamma { decode: [0.0; 256], text: [0; 1025], mask: [0; 1025] };
        for (i, d) in g.decode.iter_mut().enumerate() {
            *d = (i as f32 / 255.0).powf(1.0 / 0.45);
        }
        for i in 0..=1024 {
            let c = i as f32 / 1024.0;
            g.text[i] = (c.powf(0.40) * 255.0).round() as u8;
            g.mask[i] = (c * 255.0).round() as u8;
        }
        g
    })
}

/// Draw `primitives` (laid out at `ppp` pixels per point) onto `target`
/// (its `part`), which is cleared first.
pub fn draw(primitives: &[ClippedPrimitive], textures: &Textures, ppp: f32, target: &mut Target) {
    let (width, height) = (target.width as i32, target.height as i32);
    let part = match target.part {
        None => {
            target.bgra.fill(0);
            [0, 0, width, height]
        }
        Some([l, t, r, b]) => {
            let part = [l.max(0), t.max(0), r.min(width), b.min(height)];
            if part[0] >= part[2] || part[1] >= part[3] {
                return;
            }
            for row in target.bgra.chunks_exact_mut(target.width * 4).skip(part[1] as usize).take((part[3] - part[1]) as usize) {
                row[part[0] as usize * 4..part[2] as usize * 4].fill(0);
            }
            part
        }
    };
    let [ox, oy] = target.origin;
    for p in primitives {
        let Primitive::Mesh(mesh) = &p.primitive else { continue };
        // The clip rectangle in the target's pixels, as egui's GL painter rounds
        // it (saturating: an unbounded one, `Rect::EVERYTHING`, is infinite).
        let c = p.clip_rect;
        let px = |v: f32, o: i32| ((v * ppp).round() as i32).saturating_sub(o);
        let clip = [px(c.min.x, ox).max(part[0]), px(c.min.y, oy).max(part[1]), px(c.max.x, ox).min(part[2]), px(c.max.y, oy).min(part[3])];
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            continue;
        }
        let Some(texture) = textures.map.get(&mesh.texture_id) else { continue };
        for tri in mesh.indices.as_chunks::<3>().0 {
            let v = |i: u32| mesh.vertices.get(i as usize);
            let (Some(a), Some(b), Some(c)) = (v(tri[0]), v(tri[1]), v(tri[2])) else { continue };
            triangle(target, clip, texture, ppp, [a, b, c]);
        }
    }
}

/// A vertex in the target's pixels.
#[derive(Clone, Copy)]
struct P {
    x: f32,
    y: f32,
}

/// One triangle, filled by rows of pixels whose centres are inside it.
/// Edges shared by two triangles go to exactly one of them (top-left rule),
/// so see-through fills made of several triangles have no seams.
fn triangle(target: &mut Target, clip: [i32; 4], tex: &Texture, ppp: f32, v: [&Vertex; 3]) {
    let [ox, oy] = target.origin;
    let at = |v: &Vertex| P { x: v.pos.x * ppp - ox as f32, y: v.pos.y * ppp - oy as f32 };
    let (mut p, mut v) = ([at(v[0]), at(v[1]), at(v[2])], v);
    let area = (p[1].x - p[0].x) * (p[2].y - p[0].y) - (p[1].y - p[0].y) * (p[2].x - p[0].x);
    if area == 0.0 || !area.is_finite() {
        return;
    }
    if area < 0.0 {
        p.swap(1, 2);
        v.swap(1, 2);
    }
    let area = area.abs();
    // Edge i runs from vertex (i+1) to (i+2): E_i(x, y) = a*x + b*y + c, positive inside,
    // and is vertex i's barycentric weight times the area.
    let edge = |i: usize| {
        let (s, e) = (p[(i + 1) % 3], p[(i + 2) % 3]);
        // Worked out from the same end whichever way the edge runs, so the
        // two triangles sharing it get exactly opposite functions.
        let flip = (e.y, e.x) < (s.y, s.x);
        let (s, e) = if flip { (e, s) } else { (s, e) };
        let (a, b) = (s.y - e.y, e.x - s.x);
        let c = -(a * s.x + b * s.y);
        let (a, b, c) = if flip { (-a, -b, -c) } else { (a, b, c) };
        // Top-left: a top edge (horizontal, the triangle below it) or a left one.
        let top_left = (a == 0.0 && b < 0.0) || a > 0.0;
        (a, b, c, top_left)
    };
    let edges = [edge(0), edge(1), edge(2)];
    let min_y = p.iter().map(|q| q.y).fold(f32::MAX, f32::min);
    let max_y = p.iter().map(|q| q.y).fold(f32::MIN, f32::max);
    let min_x = p.iter().map(|q| q.x).fold(f32::MAX, f32::min);
    let max_x = p.iter().map(|q| q.x).fold(f32::MIN, f32::max);
    let y0 = ((min_y - 0.5).floor() as i32).max(clip[1]);
    let y1 = ((max_y - 0.5).ceil() as i32 + 1).min(clip[3]);
    let bx0 = ((min_x - 0.5).floor() as i32).max(clip[0]);
    let bx1 = ((max_x - 0.5).ceil() as i32 + 1).min(clip[2]);
    if y0 >= y1 || bx0 >= bx1 {
        return;
    }

    let shade = Shade::new(tex, v);
    let width = target.width;
    for y in y0..y1 {
        let yc = y as f32 + 0.5;
        // The row's pixels inside all three edges.
        let (mut x0, mut x1) = (bx0, bx1);
        for &(a, b, c, top_left) in &edges {
            let k = b * yc + c;
            if a == 0.0 {
                if k < 0.0 || (k == 0.0 && !top_left) {
                    x1 = x0;
                }
                continue;
            }
            let t = -k / a;
            if a > 0.0 {
                // Inside where x + 0.5 > t (or >= on a top-left edge).
                let lo = if top_left { (t - 0.5).ceil() } else { (t - 0.5).floor() + 1.0 };
                x0 = x0.max(lo.clamp(-1.0e6, 1.0e6) as i32);
            } else {
                let hi = if top_left { (t - 0.5).floor() + 1.0 } else { (t - 0.5).ceil() };
                x1 = x1.min(hi.clamp(-1.0e6, 1.0e6) as i32);
            }
        }
        if x0 >= x1 {
            continue;
        }
        let row = &mut target.bgra[(y as usize * width) * 4..(y as usize * width + width) * 4];
        match &shade {
            Shade::Solid(src) => {
                for x in x0..x1 {
                    blend(&mut row[x as usize * 4..x as usize * 4 + 4], *src);
                }
            }
            _ => {
                // Barycentric weights at the first pixel, then stepped along the row.
                let xc = x0 as f32 + 0.5;
                let mut w = [0.0f32; 3];
                let mut dw = [0.0f32; 3];
                for i in 0..3 {
                    let (a, b, c, _) = edges[i];
                    w[i] = (a * xc + b * yc + c) / area;
                    dw[i] = a / area;
                }
                for x in x0..x1 {
                    let src = shade.at(w);
                    blend(&mut row[x as usize * 4..x as usize * 4 + 4], src);
                    for i in 0..3 {
                        w[i] += dw[i];
                    }
                }
            }
        }
    }
}

/// How a triangle's pixels get their colour.
enum Shade<'a> {
    /// One colour throughout (fills: one texel, one vertex colour).
    Solid([u8; 4]),
    /// Vertex colours blended, one texel.
    Colors { c: [[f32; 4]; 3], texel: [f32; 4] },
    /// Textured (glyphs, pictures).
    Textured { c: [[f32; 4]; 3], uv: [[f32; 2]; 3], tex: &'a Texture },
}

impl<'a> Shade<'a> {
    fn new(tex: &'a Texture, v: [&Vertex; 3]) -> Self {
        let colors = v.map(|v| v.color.to_array().map(f32::from));
        let same_uv = v[0].uv == v[1].uv && v[1].uv == v[2].uv;
        if !same_uv {
            return Self::Textured { c: colors, uv: v.map(|v| [v.uv.x, v.uv.y]), tex };
        }
        let texel = sample_plain(tex, v[0].uv.x, v[0].uv.y);
        let same_color = v[0].color == v[1].color && v[1].color == v[2].color;
        if same_color {
            let c = colors[0];
            Self::Solid(std::array::from_fn(|i| (c[i] * texel[i] / 255.0).round() as u8))
        } else {
            Self::Colors { c: colors, texel }
        }
    }

    #[inline]
    fn at(&self, w: [f32; 3]) -> [u8; 4] {
        let mix = |c: &[[f32; 4]; 3], i: usize| c[0][i] * w[0] + c[1][i] * w[1] + c[2][i] * w[2];
        match self {
            Self::Solid(c) => *c,
            Self::Colors { c, texel } => std::array::from_fn(|i| (mix(c, i) * texel[i] / 255.0).clamp(0.0, 255.0) as u8),
            Self::Textured { c, uv, tex } => {
                let u = uv[0][0] * w[0] + uv[1][0] * w[1] + uv[2][0] * w[2];
                let v = uv[0][1] * w[0] + uv[1][1] * w[1] + uv[2][1] * w[2];
                let color: [f32; 4] = std::array::from_fn(|i| mix(c, i).clamp(0.0, 255.0));
                match &tex.texels {
                    Texels::Font(a) => glyph(tex, a, u, v, color),
                    Texels::Rgba(_) => {
                        let t = sample_bilinear(tex, u, v);
                        std::array::from_fn(|i| (color[i] * t[i] / 255.0).round() as u8)
                    }
                }
            }
        }
    }
}

/// The texel at `uv` (nearest), premultiplied RGBA.
fn sample_plain(tex: &Texture, u: f32, v: f32) -> [f32; 4] {
    let x = ((u * tex.width as f32) as usize).min(tex.width.saturating_sub(1));
    let y = ((v.abs() * tex.height as f32) as usize).min(tex.height.saturating_sub(1));
    match &tex.texels {
        Texels::Font(a) => [f32::from(*a.get(y * tex.width + x).unwrap_or(&0)); 4],
        Texels::Rgba(p) => p.get(y * tex.width + x).map_or([0.0; 4], |p| p.map(f32::from)),
    }
}

/// A picture's colour at `uv`, between its four nearest texels.
fn sample_bilinear(tex: &Texture, u: f32, v: f32) -> [f32; 4] {
    let Texels::Rgba(p) = &tex.texels else { return [0.0; 4] };
    let (w, h) = (tex.width as i32, tex.height as i32);
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let (fx, fy) = (u * w as f32 - 0.5, v * h as f32 - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let texel = |x: i32, y: i32| p[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize].map(f32::from);
    let (x0, y0) = (x0 as i32, y0 as i32);
    let (a, b, c, d) = (texel(x0, y0), texel(x0 + 1, y0), texel(x0, y0 + 1), texel(x0 + 1, y0 + 1));
    std::array::from_fn(|i| (a[i] * (1.0 - tx) + b[i] * tx) * (1.0 - ty) + (c[i] * (1.0 - tx) + d[i] * tx) * ty)
}

/// A pixel of a glyph: the average coverage of its three subpixel texels,
/// weighted like RustCord's text shader (or a plain atlas texel outside
/// the glyph rows, such as the white one fills use).
fn glyph(tex: &Texture, a: &[u8], u: f32, v: f32, color: [f32; 4]) -> [u8; 4] {
    // A u moved up by 2 marks a fill mask; a negative v, a glyph never drawn
    // with LCD antialiasing (which makes no difference here).
    let (mask, u) = if u >= 2.0 { (true, u - 2.0) } else { (false, u) };
    let x = ((u * tex.width as f32) as isize).clamp(0, tex.width as isize - 1);
    let y = ((v.abs() * tex.height as f32) as usize).min(tex.height.saturating_sub(1));
    let row = &a[y * tex.width..(y + 1) * tex.width];
    let cover = if y == 0 {
        f32::from(row[x as usize]) / 255.0
    } else {
        let g = gamma();
        let s = |dx: isize| g.decode[usize::from(row[(x + dx).clamp(0, tex.width as isize - 1) as usize])];
        let avg = ((s(-1) + s(0) + s(1)) / 3.0).clamp(0.0, 1.0);
        let i = (avg * 1024.0).round() as usize;
        f32::from(if mask { g.mask[i] } else { g.text[i] }) / 255.0
    };
    color.map(|c| (c * cover).round() as u8)
}

/// Premultiplied `src` (RGBA) over the BGRA pixel `dst`.
#[inline]
fn blend(dst: &mut [u8], src: [u8; 4]) {
    let a = u32::from(src[3]);
    if a == 255 {
        dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
        return;
    }
    if src == [0; 4] {
        return;
    }
    let k = 255 - a;
    let over = |s: u8, d: u8| (u32::from(s) + (u32::from(d) * k + 127) / 255).min(255) as u8;
    dst[0] = over(src[2], dst[0]);
    dst[1] = over(src[1], dst[1]);
    dst[2] = over(src[0], dst[2]);
    dst[3] = over(src[3], dst[3]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::epaint::{Color32, ColorImage, ImageDelta, Mesh, Pos2};
    use eframe::egui::TextureOptions;

    fn textures_with_white() -> Textures {
        let mut t = Textures::default();
        let mut delta = TexturesDelta::default();
        let img = ColorImage::new([2, 2], Color32::WHITE);
        delta.set.push((TextureId::Managed(0), ImageDelta::full(img, TextureOptions::LINEAR)));
        t.set(&delta);
        t
    }

    fn quad(rect: Rect, color: Color32) -> ClippedPrimitive {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(rect, color);
        ClippedPrimitive { clip_rect: Rect::EVERYTHING, primitive: Primitive::Mesh(mesh) }
    }

    #[test]
    fn see_through_fills_have_no_seams() {
        let textures = textures_with_white();
        let (w, h) = (40usize, 30usize);
        let mut px = vec![0u8; w * h * 4];
        let rect = Rect::from_min_max(Pos2::new(3.3, 2.0), Pos2::new(37.0, 27.6));
        let scrim = Color32::from_black_alpha(184);
        draw(&[quad(rect, scrim)], &textures, 1.0, &mut Target { bgra: &mut px, width: w, height: h, origin: [0, 0], part: None });
        // Every pixel inside has exactly the scrim's alpha (the diagonal too).
        for y in 3..27 {
            for x in 4..36 {
                assert_eq!(px[(y * w + x) * 4 + 3], 184, "pixel {x},{y}");
            }
        }
        // Outside stays see-through.
        assert_eq!(px[3], 0);
        assert_eq!(px[((h - 1) * w + w - 1) * 4 + 3], 0);
    }

    #[test]
    fn targets_draw_their_own_part_of_the_picture() {
        let textures = textures_with_white();
        let mut px = vec![0u8; 10 * 10 * 4];
        let red = quad(Rect::from_min_max(Pos2::new(100.0, 100.0), Pos2::new(105.0, 105.0)), Color32::RED);
        draw(&[red], &textures, 2.0, &mut Target { bgra: &mut px, width: 10, height: 10, origin: [200, 200], part: None });
        // Points 100..105 at 2 px per point are pixels 200..210: all of this target, BGRA.
        assert!(px.chunks_exact(4).all(|p| p == [0, 0, 255, 255]));
    }

    /// #improve-rustcord: a widget dragged over the whole screen draws only
    /// where it was and where it is, and the picture is the same as if all of
    /// it had been drawn.
    #[test]
    fn a_dragged_widget_draws_only_what_changed() {
        let textures = textures_with_white();
        let (w, h) = (200usize, 100usize);
        let frame = |x: f32| {
            let at = |x: f32, y: f32| Rect::from_min_size(Pos2::new(x, y), eframe::egui::vec2(20.0, 10.0));
            vec![quad(Rect::from_min_max(Pos2::ZERO, Pos2::new(200.0, 100.0)), Color32::from_black_alpha(184)), quad(at(x, 20.0), Color32::RED), quad(at(150.0, 80.0), Color32::BLUE)]
        };
        let all = |f: &[ClippedPrimitive]| {
            let mut px = vec![0u8; w * h * 4];
            draw(f, &textures, 1.0, &mut Target { bgra: &mut px, width: w, height: h, origin: [0, 0], part: None });
            px
        };
        let (before, after) = (frame(30.0), frame(40.5));
        assert_eq!(changed(&before, &before, 1.0), Some([0; 4]));
        let part = changed(&before, &after, 1.0);
        assert_eq!(part, Some([29, 19, 62, 31]));
        let mut px = all(&before);
        draw(&after, &textures, 1.0, &mut Target { bgra: &mut px, width: w, height: h, origin: [0, 0], part });
        assert!(px == all(&after));
        // One more or one less at the end.
        assert_eq!(changed(&before, &before[..2], 1.0), Some([149, 79, 171, 91]));
        assert_eq!(changed(&before[..2], &before, 1.0), Some([149, 79, 171, 91]));
    }
}
