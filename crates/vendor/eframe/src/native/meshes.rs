//! RustCord: a frame's triangles, kept for the next one.
//!
//! Most of a window looks as it did a frame ago: while a chat scrolls, the
//! lists beside it stay as they are. The shapes at a frame's start and at its
//! end that are the same as last time keep their triangles; only the ones in
//! between are made into new ones.

use std::sync::{atomic::Ordering::Relaxed, Arc};

use egui::epaint::{
    emoji, tessellator, ClippedPrimitive, ClippedShape, Primitive, Shape, TessellationOptions,
    Tessellator,
};

/// A frame's shapes, and the meshes they make.
#[derive(Default)]
pub(super) struct Meshes {
    shapes: Vec<ClippedShape>,
    primitives: Vec<ClippedPrimitive>,
    /// What each of the shapes added to the meshes.
    steps: Vec<Step>,
    /// The emoji in the shapes, whose pictures every frame has to ask for.
    emoji: Vec<String>,
    how: Option<How>,
}

/// How far the meshes are once a shape is in them.
#[derive(Clone, Copy, Default)]
struct Step {
    primitives: usize,
    /// How long the last mesh is by then: the next shape may add to it.
    vertices: usize,
    indices: usize,
    emoji: usize,
    /// The shape's meshes begin with it: none of it went into the one before.
    apart: bool,
}

/// What decides a shape's triangles besides the shape.
#[derive(PartialEq)]
struct How {
    pixels_per_point: f32,
    options: TessellationOptions,
    font_texture: [usize; 2],
    /// Which emoji pictures there are (see [`emoji::generation`]).
    emoji_pictures: u64,
    gpu_shapes: bool,
    text_outline: [u8; 2],
}

impl Meshes {
    pub fn primitives(&self) -> &[ClippedPrimitive] {
        &self.primitives
    }

    /// Whether these are its shapes.
    pub fn shows(&self, shapes: &[ClippedShape]) -> bool {
        self.shapes.len() == shapes.len()
            && self.shapes.iter().zip(shapes).all(|(a, b)| alike(a, b))
    }

    /// They are shown once more: so are their emoji.
    pub fn ask_again(&self) {
        emoji::ask_again(&self.emoji);
    }

    /// Goes on to a frame of these shapes. `one_scale`: no other window has
    /// another scale. (That window may have been the only one to get new fonts.)
    pub fn update(
        &mut self,
        egui_ctx: &egui::Context,
        pixels_per_point: f32,
        one_scale: bool,
        shapes: Vec<ClippedShape>,
    ) {
        crate::profile_function!();
        let options = egui_ctx.tessellation_options(|options| *options);
        let debug = options.debug_paint_clip_rects || options.debug_ignore_clip_rects;
        if debug || !one_scale || pixels_per_point != egui_ctx.pixels_per_point() {
            emoji::note_asked(Vec::new());
            *self = Self {
                primitives: egui_ctx.tessellate(shapes.clone(), pixels_per_point),
                shapes,
                emoji: emoji::take_asked(),
                ..Default::default()
            };
            return;
        }

        let atlas = egui_ctx.fonts(|fonts| fonts.texture_atlas());
        let (font_texture, discs) = {
            let atlas = atlas.lock();
            (atlas.size(), atlas.prepared_discs())
        };
        let how = How {
            pixels_per_point,
            options,
            font_texture,
            emoji_pictures: emoji::generation(),
            gpu_shapes: tessellator::GPU_SHAPES.load(Relaxed),
            text_outline: [
                tessellator::TEXT_OUTLINE.load(Relaxed),
                tessellator::TEXT_OUTLINE_LIGHT_FROM.load(Relaxed),
            ],
        };
        let tessellator = Tessellator::new(pixels_per_point, options, font_texture, discs);
        self.go_on(tessellator, how, shapes);
    }

    fn go_on(&mut self, mut tessellator: Tessellator, how: How, shapes: Vec<ClippedShape>) {
        let (head, tail) = if self.how.as_ref() == Some(&how) {
            in_common(&self.shapes, &shapes)
        } else {
            (0, 0)
        };

        // The start stays: its meshes, the last one only as far as it goes.
        let start = head
            .checked_sub(1)
            .map(|last| self.steps[last])
            .unwrap_or_default();
        let mut old = self.primitives.split_off(start.primitives);
        let mut old_emoji = self.emoji.split_off(start.emoji);
        let old_steps = self.steps.split_off(head);
        if let Some(ClippedPrimitive {
            primitive: Primitive::Mesh(mesh),
            ..
        }) = self.primitives.last_mut()
        {
            mesh.vertices.truncate(start.vertices);
            mesh.indices.truncate(start.indices);
        }

        emoji::ask_again(&self.emoji);
        emoji::note_asked(std::mem::take(&mut self.emoji));
        let mut last_emoji = Vec::new();

        for (i, shape) in shapes.iter().enumerate().skip(head) {
            if i >= shapes.len() - tail {
                // The end too, from the first shape on whose meshes are its own.
                let at = i + self.shapes.len() - shapes.len() - head;
                let before = at
                    .checked_sub(1)
                    .map_or(start, |before| old_steps[before]);
                let first = before.primitives - start.primitives;
                if old_steps[at].apart && !joins(self.primitives.last(), &old[first]) {
                    let (now, asked) = (self.primitives.len(), emoji::asked());
                    self.steps
                        .extend(old_steps[at..].iter().map(|step| Step {
                            primitives: step.primitives - before.primitives + now,
                            emoji: step.emoji - before.emoji + asked,
                            ..*step
                        }));
                    self.primitives.extend(old.drain(first..));
                    last_emoji = old_emoji.split_off(before.emoji - start.emoji);
                    break;
                }
            }
            let step = Step::add(&mut tessellator, shape.clone(), &mut self.primitives);
            self.steps.push(step);
        }

        self.emoji = emoji::take_asked();
        emoji::ask_again(&last_emoji);
        self.emoji.append(&mut last_emoji);
        self.shapes = shapes;
        self.how = Some(how);
    }
}

impl Step {
    fn add(
        tessellator: &mut Tessellator,
        shape: ClippedShape,
        primitives: &mut Vec<ClippedPrimitive>,
    ) -> Self {
        let before = primitives.len();
        let length = length(primitives.last());
        tessellator.tessellate_clipped_shape(shape, primitives);
        let [vertices, indices] = self::length(primitives.last());
        Self {
            primitives: primitives.len(),
            vertices,
            indices,
            emoji: emoji::asked(),
            apart: primitives.len() > before
                && self::length(primitives[..before].last()) == length,
        }
    }
}

/// How many vertices and indices it has.
fn length(primitive: Option<&ClippedPrimitive>) -> [usize; 2] {
    match primitive.map(|p| &p.primitive) {
        Some(Primitive::Mesh(mesh)) => [mesh.vertices.len(), mesh.indices.len()],
        _ => [0, 0],
    }
}

/// Whether the tessellator would have made these two into one mesh.
fn joins(last: Option<&ClippedPrimitive>, next: &ClippedPrimitive) -> bool {
    last.is_some_and(|last| {
        last.clip_rect == next.clip_rect
            && match (&last.primitive, &next.primitive) {
                (Primitive::Mesh(a), Primitive::Mesh(b)) => a.texture_id == b.texture_id,
                _ => false,
            }
    })
}

/// How many shapes the two have in common at the start, and how many of the
/// others at the end.
fn in_common(a: &[ClippedShape], b: &[ClippedShape]) -> (usize, usize) {
    let head = a.iter().zip(b).take_while(|(a, b)| alike(a, b)).count();
    let left = a.len().min(b.len()) - head;
    let ends = a.iter().rev().zip(b.iter().rev()).take(left);
    (head, ends.take_while(|(a, b)| alike(a, b)).count())
}

fn alike(a: &ClippedShape, b: &ClippedShape) -> bool {
    a.clip_rect == b.clip_rect && same_shape(&a.shape, &b.shape)
}

/// `a == b`, but laid-out text is compared by pointer first: egui hands out
/// the same `Arc<Galley>` for the same text from frame to frame, and comparing
/// galleys glyph by glyph would cost about as much as drawing them.
fn same_shape(a: &Shape, b: &Shape) -> bool {
    match (a, b) {
        (Shape::Text(a), Shape::Text(b)) => {
            (Arc::ptr_eq(&a.galley, &b.galley) || a.galley == b.galley)
                && a.pos == b.pos
                && a.underline == b.underline
                && a.fallback_color == b.fallback_color
                && a.override_text_color == b.override_text_color
                && a.opacity_factor == b.opacity_factor
                && a.angle == b.angle
        }
        (Shape::Vec(a), Shape::Vec(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_shape(a, b))
        }
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{Mesh, PaintCallback, RectShape};
    use egui::{pos2, vec2, Color32, FontId, Rect, Rounding, Stroke, TextureId};
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    /// A stream of numbers that is the same in every run.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        fn rect(&mut self) -> Rect {
            let min = pos2(self.below(300) as f32, self.below(300) as f32);
            Rect::from_min_size(min, vec2(self.below(60) as f32, self.below(40) as f32))
        }

        fn shape(&mut self, ctx: &egui::Context) -> Shape {
            let color = [Color32::RED, Color32::GOLD, Color32::TRANSPARENT][self.below(3)];
            match self.below(10) {
                0 => Shape::Noop,
                1 => Shape::circle_filled(self.rect().center(), 5.0, color),
                2 => Shape::line_segment(
                    [self.rect().min, self.rect().max],
                    Stroke::new(1.0_f32, color),
                ),
                3 | 4 => {
                    let mut mesh = Mesh::with_texture(TextureId::User(self.below(3) as u64));
                    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                    mesh.add_rect_with_uv(self.rect(), uv, color);
                    Shape::mesh(mesh)
                }
                5 => Shape::Callback(PaintCallback {
                    rect: self.rect(),
                    callback: Arc::new(1),
                }),
                6 => Shape::Vec((0..self.below(4)).map(|_| self.shape(ctx)).collect()),
                7 | 8 => {
                    let text = ["", "general", "two\nlines", "a 🎄 b", "🎄", "🎄🎁 c"][self.below(6)];
                    let font = FontId::proportional(14.0);
                    let galley = ctx.fonts(|f| f.layout_no_wrap(text.to_owned(), font, color));
                    Shape::galley(self.rect().min, galley, color)
                }
                _ => Shape::Rect(RectShape::filled(self.rect(), Rounding::same(4.0), color)),
            }
        }

        fn clipped(&mut self, ctx: &egui::Context) -> ClippedShape {
            let clips = [
                Rect::EVERYTHING,
                Rect::from_min_size(pos2(50.0, 50.0), vec2(100.0, 200.0)),
                Rect::NOTHING,
            ];
            ClippedShape {
                clip_rect: clips[[0, 0, 0, 1, 1, 2][self.below(6)]],
                shape: self.shape(ctx),
            }
        }
    }

    /// What is drawn, whatever meshes it is cut into.
    fn drawn(primitives: &[ClippedPrimitive]) -> Vec<(Rect, Option<TextureId>, Vec<[u32; 5]>)> {
        let mut all: Vec<(Rect, Option<TextureId>, Vec<[u32; 5]>)> = Vec::new();
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let Primitive::Mesh(mesh) = primitive else {
                all.push((*clip_rect, None, Vec::new()));
                continue;
            };
            assert!(mesh.is_valid());
            if mesh.is_empty() {
                continue;
            }
            let corners = mesh.indices.iter().map(|&i| {
                let v = mesh.vertices[i as usize];
                let [x, y, tx, ty] = [v.pos.x, v.pos.y, v.uv.x, v.uv.y].map(f32::to_bits);
                [x, y, tx, ty, u32::from_le_bytes(v.color.to_array())]
            });
            match all.last_mut() {
                Some((clip, Some(texture), last))
                    if clip == clip_rect && *texture == mesh.texture_id =>
                {
                    last.extend(corners);
                }
                _ => all.push((*clip_rect, Some(mesh.texture_id), corners.collect())),
            }
        }
        all
    }

    #[test]
    fn a_frame_made_from_the_last_one_is_the_same() {
        static ASKED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        let asked = || std::mem::take(&mut *ASKED.lock().unwrap());
        emoji::set_source(Box::new(|seq| {
            ASKED.lock().unwrap().insert(seq.to_owned());
            Some(TextureId::User(7 + u64::from(seq == "🎁")))
        }));
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |_| {});
        let ppp = ctx.pixels_per_point();
        let mut dice = Dice(0x2545_F491_4F6C_DD1D);
        let mut meshes = Meshes::default();
        let mut shapes: Vec<ClippedShape> = Vec::new();
        let mut kept = 0;
        for round in 0..3000 {
            // Some shapes go, others come in their place.
            let at = dice.below(shapes.len() + 1);
            let gone = dice.below(6).min(shapes.len() - at);
            let most = if shapes.len() > 60 { 3 } else { 8 };
            let new: Vec<_> = (0..dice.below(most)).map(|_| dice.clipped(&ctx)).collect();
            shapes.splice(at..at + gone, new);
            if round % 500 == 499 {
                emoji::pictures_changed();
            }

            let (head, tail) = in_common(&meshes.shapes, &shapes);
            kept += head + tail;
            assert_eq!(meshes.shows(&shapes), head == shapes.len() && meshes.shapes.len() == head);
            asked();
            meshes.update(&ctx, ppp, round % 100 != 99, shapes.clone());
            let emoji = asked();
            meshes.ask_again();
            assert_eq!(emoji, asked(), "round {round}");
            assert!(meshes.shows(&shapes));
            if meshes.how.is_none() {
                continue;
            }
            assert_eq!(meshes.steps.len(), shapes.len());
            let last = meshes.steps.last().copied().unwrap_or_default();
            assert_eq!(last.primitives, meshes.primitives.len());
            assert_eq!([last.vertices, last.indices], length(meshes.primitives.last()));
            assert_eq!(last.emoji, meshes.emoji.len());

            let whole = ctx.tessellate(shapes.clone(), ppp);
            assert_eq!(emoji, asked(), "round {round}");
            assert!(drawn(meshes.primitives()) == drawn(&whole), "round {round}");
            // And it isn't cut into more meshes, frame after frame.
            let pieces = meshes.primitives.iter().filter(|p| !joins_nothing(p)).count();
            assert!(pieces <= whole.len() + 2, "round {round}: {pieces} for {}", whole.len());
        }
        assert!(kept > 3000);
    }

    fn joins_nothing(p: &ClippedPrimitive) -> bool {
        matches!(&p.primitive, Primitive::Mesh(mesh) if mesh.is_empty())
    }
}
