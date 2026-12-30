//! Discord's "spines": the thin lines that join what belongs together, such as a channel and its
//! threads, or a message and the one it answers.
//!
//! Their colour is see-through, so a line put together from overlapping pieces is brighter
//! wherever two of them meet. Here no piece covers another, and all of them lie on whole pixels
//! of the screen at any zoom, so a line looks like one.

use eframe::egui::{self, pos2, Color32, Pos2, Rect, Stroke, Ui};

const WIDTH: f32 = 2.0;
/// From the left of a thread's row to the line, how far its branch reaches from there, and the
/// radius it leaves the line with.
const THREAD_LEFT: f32 = 25.0;
const BRANCH: f32 = 10.0;
const BRANCH_CORNER: f32 = 4.0;

/// One thread's part of the line beside a channel's threads: down its `row`, with a branch into
/// it. The branch leaves the line in both directions, but the `last` thread ends it.
pub fn thread(ui: &Ui, row: Rect, last: bool, color: Color32) {
    let (ctx, p) = (ui.ctx(), ui.painter());
    let scale = ctx.pixels_per_point();
    let px = |v: f32| (v * scale).round();
    let width = px(WIDTH).max(1.0);
    // The branch is a small picture, as high as its corners reach above and below it.
    let reach = (BRANCH_CORNER * scale).ceil();
    let size = [px(BRANCH) as usize, (2.0 * reach + width) as usize];
    let id = egui::Id::new(("thread-spine", last));
    let drawn = ctx.data(|d| d.get_temp::<(f32, egui::TextureHandle)>(id)).filter(|(at, _)| *at == scale);
    let texture = drawn.map(|(_, texture)| texture).unwrap_or_else(|| {
        let texture = ctx.load_texture("thread-spine", branch(size, width, BRANCH_CORNER * scale, last), egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(id, (scale, texture.clone())));
        texture
    });
    let (left, top, bottom) = (px(row.left() + THREAD_LEFT), px(row.top()), px(row.bottom()));
    let above = px(row.center().y - WIDTH / 2.0) - reach;
    let below = above + size[1] as f32;
    let on_screen = |x: f32, y0: f32, y1: f32| Rect::from_min_max(pos2(left / scale, y0 / scale), pos2((left + x) / scale, y1 / scale));
    p.rect_filled(on_screen(width, top, above), 0.0, color);
    if !last {
        p.rect_filled(on_screen(width, below, bottom), 0.0, color);
    }
    p.image(texture.id(), on_screen(size[0] as f32, above, below), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), color);
}

/// A branch and the bit of the line it leaves, in white on nothing. In pixels: the picture's
/// `size`, the line's `width` and the radius of the `corner`.
fn branch(size: [usize; 2], width: f32, corner: f32, last: bool) -> egui::ColorImage {
    use tiny_skia::{LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};
    let nothing = || egui::ColorImage::new(size, Color32::TRANSPARENT);
    let (line, end) = (width / 2.0, size[0] as f32 - width / 2.0);
    let (middle, height) = (size[1] as f32 / 2.0, size[1] as f32);
    // (A quarter of a circle as a curve.)
    let round = corner * 0.552_285;
    let mut path = PathBuilder::new();
    path.move_to(line, -width);
    path.line_to(line, middle - corner);
    path.cubic_to(line, middle - corner + round, line + corner - round, middle, line + corner, middle);
    path.line_to(end, middle);
    if !last {
        path.move_to(line, -width);
        path.line_to(line, height + width);
        // (Between the two corners.)
        path.move_to(line, middle);
        path.line_to(end, middle);
    }
    let (Some(path), Some(mut picture)) = (path.finish(), Pixmap::new(size[0] as u32, size[1] as u32)) else { return nothing() };
    let mut paint = Paint { anti_alias: true, ..Paint::default() };
    paint.set_color(tiny_skia::Color::WHITE);
    // One path, so where its parts cross nothing is painted twice.
    let stroke = Stroke { width, line_cap: LineCap::Round, ..Stroke::default() };
    picture.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    let mut picture = egui::ColorImage::from_rgba_premultiplied(size, picture.data());
    if !last {
        // The corner below is the one above upside down. (Drawn by itself, its edge would come
        // out a little different.)
        for y in 0..size[1] / 2 {
            picture.pixels.copy_within(y * size[0]..(y + 1) * size[0], (size[1] - 1 - y) * size[0]);
        }
    }
    picture
}

/// A line from `from`, straight up or down to the height of `to`, round the corner and on to it.
pub fn bend(ui: &Ui, from: Pos2, to: Pos2, color: Color32) {
    const CORNER: f32 = 6.0;
    let scale = ui.ctx().pixels_per_point();
    let width = (WIDTH * scale).round().max(1.0);
    let whole = |v: f32| ((v * scale - width / 2.0).round() + width / 2.0) / scale;
    let (x, y) = (whole(from.x), whole(to.y));
    let side = if from.y < to.y { -1.0 } else { 1.0 };
    let mut points = vec![pos2(x, from.y), pos2(x, y + side * CORNER)];
    for k in 1..=6 {
        let (sin, cos) = (std::f32::consts::FRAC_PI_2 * k as f32 / 6.0).sin_cos();
        points.push(pos2(x + CORNER * (1.0 - cos), y + side * CORNER * (1.0 - sin)));
    }
    points.push(pos2(to.x, y));
    ui.painter().add(egui::Shape::line(points, Stroke::new(width / scale, color)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The alpha of every pixel, row by row.
    fn alphas(scale: f32, last: bool) -> (Vec<Vec<u8>>, usize) {
        let width = (WIDTH * scale).round().max(1.0);
        let reach = (BRANCH_CORNER * scale).ceil();
        let size = [(BRANCH * scale).round() as usize, (2.0 * reach + width) as usize];
        let picture = branch(size, width, BRANCH_CORNER * scale, last);
        (picture.pixels.chunks(size[0]).map(|row| row.iter().map(|p| p.a()).collect()).collect(), width as usize)
    }

    #[test]
    fn the_line_runs_through_a_branch_unbroken() {
        for scale in [0.75, 1.0, 1.1, 1.25, 1.5, 2.0] {
            let (rows, width) = alphas(scale, false);
            for (y, row) in rows.iter().enumerate() {
                assert!(row[..width].iter().all(|a| *a >= 254), "at {scale}, row {y}: {row:?}");
            }
            // Both corners alike, and the branch itself as strong as the line.
            assert!(rows.iter().eq(rows.iter().rev()), "at {scale}: {rows:?}");
            let middle = &rows[rows.len() / 2];
            assert!(middle[..middle.len() - width].iter().all(|a| *a >= 254), "at {scale}: {middle:?}");
        }
    }

    #[test]
    fn the_last_branch_ends_the_line() {
        for scale in [1.0, 1.1, 1.5] {
            let (rows, width) = alphas(scale, true);
            assert!(rows[0][..width].iter().all(|a| *a >= 254), "at {scale}: {:?}", rows[0]);
            assert!(rows.last().unwrap().iter().all(|a| *a == 0), "at {scale}: {:?}", rows.last());
        }
    }
}
