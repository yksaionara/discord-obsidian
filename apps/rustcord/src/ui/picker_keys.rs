//! The marked emoji or sticker of a picker. The arrow keys walk it through
//! the grid while the search box keeps the cursor, the pointer takes it
//! along, and Enter picks it (with Shift, an emoji picker stays open for the
//! next one). The rules are those of Discord's pickers.

use eframe::egui::{self, layers::ShapeIdx, Color32, Event, Key, Painter, Rect, Shape, Ui, Vec2};

/// An item of a grid: its section, and its place in that section.
pub(super) type Cell = (usize, usize);

/// What was pressed for a grid in one frame.
#[derive(Default)]
pub(super) struct Keys {
    /// The moves, in order, and whether Ctrl was held.
    moves: Vec<(Key, bool)>,
    /// Enter was pressed: with Shift, or without.
    pub(super) pick: Option<bool>,
}

/// The marked item of a picker's grid.
#[derive(Clone, Copy, Default)]
pub(super) struct Mark {
    cell: Cell,
    /// The grid has something to mark.
    any: bool,
    /// It's on the very first item.
    first: bool,
    /// Keys put it there: a pointer that only rests on the grid doesn't take
    /// it away.
    by_keys: bool,
    /// It has been moved, or something was searched, since the picker opened.
    touched: bool,
}

impl Mark {
    /// The mark kept under `id`; a new one, on the first item, for a picker
    /// that has just opened.
    pub(super) fn load(ui: &Ui, id: egui::Id, opened: bool) -> Self {
        let mut mark = if opened { Self::default() } else { ui.data(|d| d.get_temp(id)).unwrap_or_default() };
        if ui.input(|i| i.pointer.delta() != Vec2::ZERO || i.pointer.any_pressed()) {
            mark.by_keys = false;
        }
        mark
    }

    pub(super) fn keep(self, ui: &Ui, id: egui::Id) {
        ui.data_mut(|d| d.insert_temp(id, self));
    }

    /// This frame's keys for the grid, taken from the search box `field` that
    /// has the cursor. Left on the first item stays the box's own, and so do
    /// keys with Ctrl or Alt (but Ctrl + Home and Ctrl + End, which go to the
    /// ends of the grid).
    pub(super) fn take_keys(&self, ui: &Ui, field: egui::Id) -> Keys {
        let mut keys = Keys::default();
        if !self.any || ui.memory(|m| m.focused().is_some_and(|f| f != field)) {
            return keys;
        }
        ui.input_mut(|i| {
            i.events.retain(|e| {
                let Event::Key { key, pressed: true, repeat, modifiers, .. } = e else { return true };
                let plain = !modifiers.ctrl && !modifiers.command;
                let mine = match key {
                    _ if modifiers.alt => false,
                    Key::ArrowLeft if self.first && keys.moves.is_empty() => false,
                    Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight => plain,
                    Key::Home | Key::End => plain || modifiers.ctrl,
                    Key::Enter => plain,
                    _ => false,
                };
                if mine && *key != Key::Enter {
                    keys.moves.push((*key, modifiers.ctrl));
                } else if mine && !repeat {
                    // (Held down, it would pick over and over.)
                    keys.pick = Some(modifiers.shift);
                }
                !mine
            });
        });
        keys
    }

    /// Another search: back to the first item, wherever the pointer rests.
    pub(super) fn restart(&mut self) {
        *self = Self { any: self.any, by_keys: true, touched: true, ..Self::default() };
    }

    /// Moves the mark through a grid with `cols` items to a row, whose
    /// sections show this many items each (none for a folded one). Returns
    /// the item to bring into view, when a key moved it.
    pub(super) fn walk(&mut self, keys: &Keys, shown: &[usize], cols: usize) -> Option<Cell> {
        let settled = settle(shown, self.cell);
        self.any = settled.is_some();
        self.cell = settled.unwrap_or_default();
        let moves = if self.any { &keys.moves[..] } else { &[] };
        if !moves.is_empty() {
            let rows = rows(shown, cols);
            self.cell = moves.iter().fold(self.cell, |at, (key, ctrl)| step(&rows, at, *key, *ctrl));
            (self.by_keys, self.touched) = (true, true);
        }
        self.first = self.cell.1 == 0 && shown.iter().take(self.cell.0).all(|n| *n == 0);
        (!moves.is_empty()).then_some(self.cell)
    }

    /// The pointer is on `cell`.
    pub(super) fn point(&mut self, cell: Cell) {
        if !self.by_keys {
            (self.cell, self.touched) = (cell, true);
        }
    }

    pub(super) fn cell(&self) -> Option<Cell> {
        self.any.then_some(self.cell)
    }

    pub(super) fn untouched(&self) -> bool {
        !self.touched
    }
}

/// The fill behind the marked item. It's put in once the grid is drawn: the
/// pointer may take the mark to an item that is drawn later.
#[derive(Default)]
pub(super) struct Fill {
    place: Option<(Painter, ShapeIdx)>,
    at: Option<Rect>,
}

impl Fill {
    /// `rect` is about to be drawn; `marked` when it's the marked one.
    pub(super) fn cell(&mut self, ui: &Ui, rect: Rect, marked: bool) {
        self.place.get_or_insert_with(|| (ui.painter().clone(), ui.painter().add(Shape::Noop)));
        if marked {
            self.at = Some(rect);
        }
    }

    pub(super) fn paint(self, rounding: f32, color: Color32) {
        if let (Some((painter, place)), Some(rect)) = (self.place, self.at) {
            painter.set(place, Shape::rect_filled(rect, rounding, color));
        }
    }
}

/// A row of a grid.
#[derive(Clone, Copy)]
struct Row {
    section: usize,
    first: usize,
    len: usize,
}

fn rows(shown: &[usize], cols: usize) -> Vec<Row> {
    let cols = cols.max(1);
    let row = |section: usize, items: usize| (0..items).step_by(cols).map(move |first| Row { section, first, len: cols.min(items - first) });
    shown.iter().enumerate().flat_map(|(section, items)| row(section, *items)).collect()
}

/// `at` if it's still there; else the nearest item that is.
fn settle(shown: &[usize], at: Cell) -> Option<Cell> {
    match shown.get(at.0) {
        Some(n) if *n > 0 => Some((at.0, at.1.min(n - 1))),
        _ => {
            let after = (at.0..shown.len()).find(|s| shown[*s] > 0).map(|s| (s, 0));
            after.or_else(|| (0..at.0.min(shown.len())).rev().find(|s| shown[*s] > 0).map(|s| (s, shown[s] - 1)))
        }
    }
}

/// Where `key` takes the mark: up and down keep the column as far as the row
/// has one, left and right go on at the ends of a row, Home and End to the
/// ends of the row (with Ctrl, of the whole grid).
fn step(rows: &[Row], at: Cell, key: Key, ctrl: bool) -> Cell {
    let Some(y) = rows.iter().position(|r| r.section == at.0 && (r.first..r.first + r.len).contains(&at.1)) else { return at };
    let (x, last) = (at.1 - rows[y].first, rows.len() - 1);
    let cell = |y: usize, x: usize| (rows[y].section, rows[y].first + x.min(rows[y].len - 1));
    match key {
        Key::ArrowUp => cell(y.saturating_sub(1), x),
        Key::ArrowDown => cell((y + 1).min(last), x),
        Key::ArrowLeft if x == 0 && y > 0 => cell(y - 1, usize::MAX),
        Key::ArrowLeft => cell(y, x.saturating_sub(1)),
        Key::ArrowRight if x + 1 == rows[y].len && y < last => cell(y + 1, 0),
        Key::ArrowRight => cell(y, x + 1),
        Key::Home => cell(if ctrl { 0 } else { y }, 0),
        Key::End => cell(if ctrl { last } else { y }, usize::MAX),
        _ => at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Context, Id, Modifiers, RawInput};

    /// Three sections of 7, 0 (folded) and 4 items, three to a row:
    /// `0 1 2 / 3 4 5 / 6` and `0 1 2 / 3`.
    const SHOWN: [usize; 3] = [7, 0, 4];

    fn go(at: Cell, keys: &[Key]) -> Cell {
        let rows = rows(&SHOWN, 3);
        keys.iter().fold(at, |at, k| step(&rows, at, *k, false))
    }

    #[test]
    fn up_and_down_keep_the_column() {
        assert_eq!(go((0, 1), &[Key::ArrowDown]), (0, 4));
        assert_eq!(go((0, 4), &[Key::ArrowDown]), (0, 6), "a shorter row: its last one");
        assert_eq!(go((0, 6), &[Key::ArrowDown]), (2, 0), "over the folded section");
        assert_eq!(go((2, 2), &[Key::ArrowDown, Key::ArrowDown]), (2, 3), "the last row holds");
        assert_eq!(go((2, 1), &[Key::ArrowUp]), (0, 6));
        assert_eq!(go((0, 2), &[Key::ArrowUp]), (0, 2));
    }

    #[test]
    fn left_and_right_go_on_in_the_next_row() {
        assert_eq!(go((0, 2), &[Key::ArrowRight]), (0, 3));
        assert_eq!(go((0, 6), &[Key::ArrowRight]), (2, 0));
        assert_eq!(go((2, 3), &[Key::ArrowRight]), (2, 3), "the very last one");
        assert_eq!(go((2, 0), &[Key::ArrowLeft]), (0, 6));
        assert_eq!(go((0, 0), &[Key::ArrowLeft]), (0, 0));
    }

    #[test]
    fn home_and_end() {
        let rows = rows(&SHOWN, 3);
        assert_eq!(step(&rows, (0, 4), Key::Home, false), (0, 3));
        assert_eq!(step(&rows, (0, 4), Key::End, false), (0, 5));
        assert_eq!(step(&rows, (0, 4), Key::Home, true), (0, 0));
        assert_eq!(step(&rows, (0, 4), Key::End, true), (2, 3));
    }

    #[test]
    fn a_mark_whose_item_is_gone_moves_to_the_nearest() {
        assert_eq!(settle(&SHOWN, (0, 3)), Some((0, 3)));
        assert_eq!(settle(&SHOWN, (0, 9)), Some((0, 6)));
        assert_eq!(settle(&SHOWN, (1, 2)), Some((2, 0)), "its section was folded");
        assert_eq!(settle(&[7, 0], (1, 0)), Some((0, 6)));
        assert_eq!(settle(&[7], (4, 1)), Some((0, 6)));
        assert_eq!(settle(&[0, 0], (0, 0)), None);
        assert_eq!(settle(&[], (0, 0)), None);
    }

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// One frame with these keys: what the mark takes, and what's left for
    /// the box.
    fn frame(mark: &Mark, events: Vec<Event>, focused: Option<Id>) -> (Keys, usize) {
        next_frame(&Context::default(), mark, events, focused)
    }

    fn next_frame(ctx: &Context, mark: &Mark, events: Vec<Event>, focused: Option<Id>) -> (Keys, usize) {
        let mut out = (Keys::default(), 0);
        let _ = ctx.run(RawInput { events, ..Default::default() }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(id) = focused {
                    ui.memory_mut(|m| m.request_focus(id));
                }
                let keys = mark.take_keys(ui, Id::new("box"));
                out = (keys, ui.input(|i| i.events.len()));
            });
        });
        out
    }

    #[test]
    fn the_grid_takes_only_its_own_keys() {
        let (field, none) = (Some(Id::new("box")), Modifiers::NONE);
        let mark = Mark { any: true, cell: (0, 1), ..Mark::default() };
        let (keys, left) = frame(&mark, vec![press(Key::ArrowDown, none), press(Key::A, none), press(Key::Enter, Modifiers::SHIFT)], field);
        assert_eq!((keys.moves.len(), keys.pick, left), (1, Some(true), 1));
        // (egui tells by itself that a key is still down.)
        let ctx = Context::default();
        let held = [(); 2].map(|()| next_frame(&ctx, &mark, vec![press(Key::Enter, none)], field)).map(|(keys, left)| (keys.pick, left));
        assert_eq!(held, [(Some(false), 0), (None, 0)], "Enter held down picks once");
        let (keys, left) = frame(&mark, vec![press(Key::ArrowLeft, Modifiers::CTRL), press(Key::End, Modifiers::CTRL)], field);
        assert_eq!((keys.moves, left), (vec![(Key::End, true)], 1));
        let (keys, left) = frame(&mark, vec![press(Key::ArrowDown, none)], Some(Id::new("another box")));
        assert_eq!((keys.moves.len(), left), (0, 1), "somebody else is typing");
        let first = Mark { first: true, ..mark };
        let (keys, left) = frame(&first, vec![press(Key::ArrowLeft, none), press(Key::ArrowRight, none), press(Key::ArrowLeft, none)], field);
        assert_eq!((keys.moves.len(), left), (2, 1), "Left on the first one moves the cursor in the box");
        let (keys, left) = frame(&Mark::default(), vec![press(Key::ArrowDown, none)], field);
        assert_eq!((keys.moves.len(), left), (0, 1), "nothing to mark");
    }

    #[test]
    fn a_resting_pointer_leaves_the_mark_to_the_keys() {
        let mut mark = Mark::default();
        assert_eq!(mark.walk(&Keys::default(), &SHOWN, 3), None);
        assert_eq!((mark.cell(), mark.first, mark.untouched()), (Some((0, 0)), true, true));
        mark.point((0, 4));
        assert_eq!((mark.cell(), mark.untouched()), (Some((0, 4)), false));
        let down = Keys { moves: vec![(Key::ArrowDown, false)], pick: None };
        assert_eq!(mark.walk(&down, &SHOWN, 3), Some((0, 6)));
        mark.point((0, 4));
        assert_eq!(mark.cell(), Some((0, 6)));
        mark.restart();
        mark.point((0, 4));
        assert_eq!(mark.cell(), Some((0, 0)), "a new search starts at its best answer");
        mark.walk(&down, &[], 3);
        assert_eq!(mark.cell(), None);
    }
}
