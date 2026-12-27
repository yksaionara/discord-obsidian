//! Easter eggs, wished for in the community's feature event. The logo in
//! Settings → About, clicked seven times, sends a crab along the bottom of the
//! window. The Konami code opens "Debug 3D", a tiny shooter in which a crab
//! clears a maze of bugs. Neither costs anything until it's found.

use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::Theme;
use eframe::egui::{self, pos2, vec2, Align2, Color32, ColorImage, Event, Id, Key, Order, Rect, Sense, TextureHandle, TextureOptions};
use std::time::Duration;

/// ↑ ↑ ↓ ↓ ← → ← → B A
const CODE: [Key; 10] = [Key::ArrowUp, Key::ArrowUp, Key::ArrowDown, Key::ArrowDown, Key::ArrowLeft, Key::ArrowRight, Key::ArrowLeft, Key::ArrowRight, Key::B, Key::A];
/// Clicks on the logo, and how soon one has to follow the other.
const CLICKS: u8 = 7;
const SOON: f64 = 0.8;
/// How fast the crab walks, in points a second.
const WALK: f64 = 170.0;
const CRAB: f32 = 36.0;

#[derive(Default)]
pub struct Eggs {
    clicks: u8,
    clicked: f64,
    /// How much of the code was typed.
    typed: usize,
    /// When the crab set off.
    walk: Option<f64>,
    game: Option<Game>,
}

/// How far into the code `key` gets someone who was `typed` keys into it.
fn next(typed: usize, key: Key) -> usize {
    if CODE[typed] == key {
        return typed + 1;
    }
    // (A third ↑ still leaves two.)
    if key == Key::ArrowUp { typed.clamp(1, 2) } else { 0 }
}

impl Eggs {
    /// The logo was clicked at `now`.
    pub fn logo_clicked(&mut self, now: f64) {
        self.clicks = if now - self.clicked < SOON { self.clicks + 1 } else { 1 };
        self.clicked = now;
        if self.clicks == CLICKS {
            self.clicks = 0;
            self.walk = Some(now);
        }
    }
}

impl RustCord {
    /// At the start of a frame, before anything else reads the keys.
    pub fn easter_eggs_ui(&mut self, ctx: &egui::Context) {
        let eggs = &mut self.eggs;
        ctx.input(|i| {
            for e in &i.events {
                if let Event::Key { key, pressed: true, repeat: false, .. } = e {
                    eggs.typed = next(eggs.typed, *key);
                    if eggs.typed == CODE.len() {
                        eggs.typed = 0;
                        eggs.game = Some(Game::new(1));
                    }
                }
            }
        });
        if let Some(since) = eggs.walk {
            let (now, screen) = (ctx.input(|i| i.time), ctx.screen_rect());
            let x = (now - since) * WALK;
            if x > f64::from(screen.width() + CRAB) {
                eggs.walk = None;
            } else {
                let hop = ((now * 9.0).sin().abs() * 5.0) as f32;
                let at = Rect::from_min_size(pos2(screen.left() + x as f32 - CRAB, screen.bottom() - CRAB - hop), vec2(CRAB, CRAB));
                egui::Area::new(Id::new("easter_crab")).order(Order::Tooltip).interactable(false).constrain(false).fixed_pos(at.min).show(ctx, |ui| {
                    egui::Image::new(crate::emoji::twemoji_url("\u{1F980}")).paint_at(ui, at);
                });
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
        let Some(game) = &mut eggs.game else { return };
        let t = self.theme.clone();
        if game.show(ctx, &t) {
            eggs.game = None;
        }
    }
}

// ---- Debug 3D ----------------------------------------------------------------

/// The picture's size in pixels.
const W: usize = 240;
const H: usize = 150;
/// How far to each side is seen: half the width of the view one step ahead.
const VIEW: f32 = 0.66;
/// The maze: walls (by colour), and a bug where there is a `b`.
const MAZE: [&[u8; 16]; 16] = [
    b"1111111111111111",
    b"1      1   b   1",
    b"1      1       1",
    b"1  22  1  333  1",
    b"1  2b      b3  1",
    b"1  2222    33  1",
    b"1        b     1",
    b"111  1111  11111",
    b"1  b    1      1",
    b"1       1  44  1",
    b"1  333     4b  1",
    b"1  3b   1  44  1",
    b"1  333  1      1",
    b"1       1  b   1",
    b"1   b   1      1",
    b"1111111111111111",
];
const START: (f32, f32) = (1.5, 1.5);

/// A bug and the crab's claw, a letter per pixel (see `ink`).
const BUG: [&[u8; 14]; 12] = [
    b"..k........k..",
    b"...k......k...",
    b"....kkkkkk....",
    b"...kkwkkwkk...",
    b"...kkkkkkkk...",
    b"k.gggGkkGggg.k",
    b".kggGkGGkGggk.",
    b"..gGGGkkGGGg..",
    b"kkgGkGkkGkGgkk",
    b"..gGGGkkGGGg..",
    b".k.ggGkkGgg.k.",
    b"k...gggggg...k",
];
const CLAW: [&[u8; 14]; 12] = [
    b"..oo......oo..",
    b".oOo......oOo.",
    b".oOOo....oOOo.",
    b".oOOo....oOOo.",
    b".oOOOo..oOOOo.",
    b"..oOOOooOOOo..",
    b"..oOOOOOOOOo..",
    b"...oOOOOOOo...",
    b"....oOOOOo....",
    b"....oOOOOo....",
    b"...oOOOOOOo...",
    b"...oOOOOOOo...",
];

fn ink(letter: u8) -> Option<[f32; 3]> {
    Some(match letter {
        b'k' => [28.0, 24.0, 30.0],
        b'w' => [250.0, 250.0, 250.0],
        b'g' => [66.0, 140.0, 54.0],
        b'G' => [112.0, 196.0, 84.0],
        b'o' => [170.0, 46.0, 0.0],
        b'O' => [247.0, 76.0, 0.0],
        _ => return None,
    })
}

fn wall(x: i32, y: i32) -> Option<u8> {
    let (row, col) = (usize::try_from(y).ok()?, usize::try_from(x).ok()?);
    MAZE.get(row).and_then(|r| r.get(col)).copied().filter(u8::is_ascii_digit)
}

struct Bug {
    x: f32,
    y: f32,
    /// How long ago it was hit.
    squashed: Option<f32>,
}

struct Game {
    x: f32,
    y: f32,
    /// Where it looks, in radians.
    way: f32,
    bugs: Vec<Bug>,
    health: f32,
    level: u32,
    /// Since the last shot.
    shot: f32,
    last: Option<f64>,
    texture: Option<TextureHandle>,
}

impl Game {
    fn new(level: u32) -> Self {
        let bugs = (0..16).flat_map(|y| (0..16).map(move |x| (x, y))).filter(|&(x, y)| MAZE[y][x] == b'b').map(|(x, y)| Bug { x: x as f32 + 0.5, y: y as f32 + 0.5, squashed: None }).collect();
        Self { x: START.0, y: START.1, way: 0.6, bugs, health: 100.0, level, shot: 9.0, last: None, texture: None }
    }

    /// The first wall from the crab in the direction `dx`, `dy`: how far
    /// (in steps ahead), its colour, and whether its side was hit.
    fn ray(&self, dx: f32, dy: f32) -> (f32, u8, bool) {
        let (mut cx, mut cy) = (self.x.floor() as i32, self.y.floor() as i32);
        let step = |d: f32| (1.0 / d.abs().max(1e-6), if d < 0.0 { -1 } else { 1 });
        let ((ex, sx), (ey, sy)) = (step(dx), step(dy));
        let mut tx = if dx < 0.0 { self.x.fract() } else { 1.0 - self.x.fract() } * ex;
        let mut ty = if dy < 0.0 { self.y.fract() } else { 1.0 - self.y.fract() } * ey;
        for _ in 0..64 {
            let side = tx > ty;
            let far = tx.min(ty);
            if side {
                cy += sy;
                ty += ey;
            } else {
                cx += sx;
                tx += ex;
            }
            if let Some(w) = wall(cx, cy) {
                return (far.max(0.05), w, side);
            }
        }
        (64.0, b'1', false)
    }

    /// Where a bug is on the picture: how far ahead, and how far to the
    /// side (−1 to 1 is in view).
    fn seen(&self, b: &Bug) -> (f32, f32) {
        let (rx, ry) = (b.x - self.x, b.y - self.y);
        let (sin, cos) = self.way.sin_cos();
        let ahead = rx * cos + ry * sin;
        (ahead, (ry * cos - rx * sin) / (ahead.max(0.01) * VIEW))
    }

    fn walk(&mut self, dx: f32, dy: f32) {
        // (A little room is kept from the walls; along one, it slides.)
        let free = |x: f32, y: f32| [(-0.2, -0.2), (0.2, -0.2), (-0.2, 0.2), (0.2, 0.2)].iter().all(|(a, b)| wall((x + a).floor() as i32, (y + b).floor() as i32).is_none());
        if free(self.x + dx, self.y) {
            self.x += dx;
        }
        if free(self.x, self.y + dy) {
            self.y += dy;
        }
    }

    /// The bug a shot would hit: the nearest in the middle, not behind a wall.
    fn aimed_at(&self) -> Option<usize> {
        let (sin, cos) = self.way.sin_cos();
        let (wall, ..) = self.ray(cos, sin);
        let hit = |b: &Bug| Some(self.seen(b)).filter(|(ahead, side)| *ahead > 0.1 && *ahead < wall && side.abs() * VIEW * ahead < 0.35).map(|s| s.0);
        let near = self.bugs.iter().enumerate().filter(|(_, b)| b.squashed.is_none()).filter_map(|(i, b)| Some((i, hit(b)?)));
        near.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
    }

    fn shoot(&mut self) {
        if self.shot < 0.35 {
            return;
        }
        self.shot = 0.0;
        if let Some(i) = self.aimed_at() {
            self.bugs[i].squashed = Some(0.0);
        }
    }

    fn left(&self) -> usize {
        self.bugs.iter().filter(|b| b.squashed.is_none()).count()
    }

    /// The world, `dt` seconds later.
    fn step(&mut self, dt: f32) {
        self.shot += dt;
        let (px, py, speed) = (self.x, self.y, 0.5 + 0.25 * self.level as f32);
        let mut bitten = false;
        for b in &mut self.bugs {
            if let Some(since) = &mut b.squashed {
                *since += dt;
                continue;
            }
            let (dx, dy) = (px - b.x, py - b.y);
            let far = dx.hypot(dy);
            if far < 0.6 {
                bitten = true;
            } else if far < 6.0 {
                let (mx, my) = (dx / far * speed * dt, dy / far * speed * dt);
                if wall((b.x + mx).floor() as i32, b.y.floor() as i32).is_none() {
                    b.x += mx;
                }
                if wall(b.x.floor() as i32, (b.y + my).floor() as i32).is_none() {
                    b.y += my;
                }
            }
        }
        if bitten {
            self.health = (self.health - 30.0 * dt).max(0.0);
        }
        self.bugs.retain(|b| b.squashed.is_none_or(|s| s < 0.4));
    }

    fn picture(&self) -> ColorImage {
        let mut out = vec![Color32::BLACK; W * H];
        let shade = |c: [f32; 3], k: f32| Color32::from_rgb((c[0] * k) as u8, (c[1] * k) as u8, (c[2] * k) as u8);
        let (sin, cos) = self.way.sin_cos();
        let mut depth = [0f32; W];
        let half = H as f32 / 2.0;
        for (col, depth) in depth.iter_mut().enumerate() {
            let across = (col as f32 + 0.5) / W as f32 * 2.0 - 1.0;
            let (far, colour, side) = self.ray(cos - sin * across * VIEW, sin + cos * across * VIEW);
            *depth = far;
            let tall = half / far;
            let colour = match colour {
                b'2' => [88.0, 101.0, 242.0],
                b'3' => [35.0, 165.0, 90.0],
                b'4' => [235.0, 69.0, 158.0],
                _ => [150.0, 150.0, 162.0],
            };
            let k = (if side { 0.72 } else { 1.0 }) / (1.0 + far * 0.16);
            for row in 0..H {
                let from_middle = row as f32 + 0.5 - half;
                out[row * W + col] = if from_middle.abs() < tall {
                    // (Bricks: a darker line now and then.)
                    let line = ((from_middle / tall + 1.0) * 4.0).fract() < 0.12 && far < 8.0;
                    shade(colour, if line { k * 0.75 } else { k })
                } else {
                    let near = from_middle.abs() / half;
                    if from_middle < 0.0 { shade([44.0, 46.0, 60.0], near) } else { shade([92.0, 74.0, 60.0], near) }
                };
            }
        }
        // The bugs, the farthest first.
        let mut bugs: Vec<(f32, f32, &Bug)> = self.bugs.iter().map(|b| (self.seen(b), b)).map(|((ahead, side), b)| (ahead, side, b)).filter(|b| b.0 > 0.15).collect();
        bugs.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (ahead, side, b) in bugs {
            let size = half / ahead * 0.9;
            let flat = b.squashed.map_or(1.0, |s| (1.0 - s / 0.4).max(0.1));
            let (x0, floor) = ((side + 1.0) / 2.0 * W as f32 - size / 2.0, half + half / ahead);
            let k = 1.0 / (1.0 + ahead * 0.14);
            for col in x0.max(0.0) as usize..(x0 + size).clamp(0.0, W as f32) as usize {
                if depth[col] < ahead {
                    continue;
                }
                let u = ((col as f32 - x0) / size * 14.0).clamp(0.0, 13.0) as usize;
                let tall = size * 0.86 * flat;
                for row in (floor - tall).max(0.0) as usize..floor.clamp(0.0, H as f32) as usize {
                    let v = ((row as f32 - (floor - tall)) / tall * 12.0).clamp(0.0, 11.0) as usize;
                    if let Some(c) = ink(BUG[v][u]) {
                        out[row * W + col] = shade(c, k);
                    }
                }
            }
        }
        // The claw, which snaps up as it shoots, and the sight.
        let up = (18.0 * (1.0 - self.shot / 0.25).max(0.0)) as usize;
        let (x0, y0) = (W / 2 - 28, H - 40 - up);
        for y in y0..H {
            for x in 0..56 {
                if let Some(c) = CLAW.get((y - y0) / 4).and_then(|row| ink(row[x / 4])) {
                    out[y * W + x0 + x] = shade(c, 1.0);
                }
            }
        }
        for d in [2usize, 3, 4] {
            for at in [(W / 2 - d, H / 2), (W / 2 + d, H / 2), (W / 2, H / 2 - d), (W / 2, H / 2 + d)] {
                out[at.1 * W + at.0] = Color32::WHITE;
            }
        }
        ColorImage { size: [W, H], pixels: out }
    }

    /// The game's window. True once it was closed.
    fn show(&mut self, ctx: &egui::Context, t: &Theme) -> bool {
        let now = ctx.input(|i| i.time);
        let dt = (now - self.last.replace(now).unwrap_or(now)).clamp(0.0, 0.1) as f32;
        let over = self.health <= 0.0 || self.left() == 0;
        let down = |keys: &[Key]| ctx.input(|i| keys.iter().any(|k| i.key_down(*k)));
        let pressed = |key: Key| ctx.input(|i| i.key_pressed(key));
        let close = pressed(Key::Escape);
        if !over && ctx.input(|i| i.focused) {
            let turn = f32::from(down(&[Key::ArrowRight, Key::E])) - f32::from(down(&[Key::ArrowLeft, Key::Q]));
            let ahead = f32::from(down(&[Key::ArrowUp, Key::W])) - f32::from(down(&[Key::ArrowDown, Key::S]));
            let aside = f32::from(down(&[Key::D])) - f32::from(down(&[Key::A]));
            self.way += turn * 2.4 * dt;
            let (sin, cos) = self.way.sin_cos();
            self.walk((cos * ahead - sin * aside) * 2.6 * dt, (sin * ahead + cos * aside) * 2.6 * dt);
            if pressed(Key::Space) {
                self.shoot();
            }
            self.step(dt);
        }
        if over && pressed(Key::Enter) {
            let level = if self.health > 0.0 { self.level + 1 } else { 1 };
            *self = Self { texture: self.texture.take(), ..Self::new(level) };
        }
        // (The keys are the game's: nothing is typed or scrolled behind it.)
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key { .. } | Event::Text(_))));
        let picture = self.picture();
        let texture = self.texture.get_or_insert_with(|| ctx.load_texture("debug-3d", ColorImage::new([W, H], Color32::BLACK), TextureOptions::NEAREST));
        texture.set(picture, TextureOptions::NEAREST);
        let texture = texture.id();
        let width = (ctx.screen_rect().width() - 64.0).min((ctx.screen_rect().height() - 220.0) * W as f32 / H as f32).clamp(280.0, 720.0);
        let closed = super::guild_menu::dialog(ctx, t, "Debug 3D", Some("Arrow keys or WASD to move, Q and E to turn, Space to shoot. Clear the maze of bugs."), width + 48.0, |ui| {
            let (at, _) = ui.allocate_exact_size(vec2(width, width * H as f32 / W as f32), Sense::hover());
            let p = ui.painter();
            p.image(texture, at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            let font = crate::style::bold_font(16.0);
            let line = |at: egui::Pos2, align: Align2, text: String, c: Color32| {
                p.text(at + vec2(1.0, 1.0), align, &text, font.clone(), Color32::BLACK);
                p.text(at, align, text, font.clone(), c);
            };
            line(at.left_top() + vec2(12.0, 10.0), Align2::LEFT_TOP, trf("Level {n}", &[("n", &self.level)]), Color32::WHITE);
            line(at.right_top() + vec2(-12.0, 10.0), Align2::RIGHT_TOP, trf("Bugs left: {n}", &[("n", &self.left())]), Color32::WHITE);
            let health = self.health.ceil() as u32;
            line(at.left_bottom() + vec2(12.0, -10.0), Align2::LEFT_BOTTOM, trf("Health: {n}", &[("n", &health)]), if health > 30 { Color32::WHITE } else { Color32::from_rgb(255, 110, 110) });
            if over {
                p.rect_filled(at, 0.0, Color32::from_black_alpha(150));
                let text = if self.health > 0.0 { "All bugs fixed! Press Enter for the next level." } else { "The bugs won. Press Enter to try again." };
                line(at.center(), Align2::CENTER_CENTER, tr(text).to_owned(), Color32::WHITE);
            }
        });
        if !over {
            // (DOOM's 35 pictures a second.)
            ctx.request_repaint_after(Duration::from_millis(28));
        }
        close || closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_is_found_after_a_wrong_start() {
        let typed = |keys: &[Key]| keys.iter().fold(0, |n, k| next(n, *k));
        assert_eq!(typed(&CODE), CODE.len());
        let mut late = vec![Key::ArrowUp];
        late.extend(CODE);
        assert_eq!(typed(&late), CODE.len());
        assert_eq!(typed(&[Key::ArrowUp, Key::ArrowUp, Key::ArrowDown, Key::X]), 0);
    }

    #[test]
    fn seven_clicks_in_a_row_send_the_crab() {
        let mut eggs = Eggs::default();
        (0..6).for_each(|i| eggs.logo_clicked(f64::from(i) * 0.3));
        assert!(eggs.walk.is_none());
        eggs.logo_clicked(5.0);
        assert!(eggs.walk.is_none(), "too late: that's the first of the next seven");
        (1..7).for_each(|i| eggs.logo_clicked(5.0 + f64::from(i) * 0.3));
        assert!(eggs.walk.is_some());
    }

    #[test]
    fn a_shot_hits_what_is_ahead_and_not_behind_a_wall() {
        let mut game = Game::new(1);
        game.bugs = vec![Bug { x: 4.5, y: 1.5, squashed: None }, Bug { x: 9.5, y: 1.5, squashed: None }];
        game.way = 0.0;
        assert_eq!(game.aimed_at(), Some(0));
        game.shoot();
        assert_eq!(game.left(), 1);
        assert_eq!(game.aimed_at(), None, "the other one is behind the wall");
        // Walls hold, and the picture is drawn from anywhere in the maze.
        (0..200).for_each(|_| game.walk(0.1, 0.0));
        assert!(game.x < 7.0);
        for i in 0..32 {
            game.way = i as f32 * 0.2;
            game.step(0.05);
            assert_eq!(game.picture().pixels.len(), W * H);
        }
    }

    #[test]
    fn every_bug_of_the_maze_is_in_the_open() {
        let game = Game::new(1);
        assert!(game.bugs.len() >= 8);
        assert!(game.bugs.iter().all(|b| wall(b.x as i32, b.y as i32).is_none()));
        assert!(wall(START.0 as i32, START.1 as i32).is_none());
    }
}
