//! Selecting text across chat messages, as a browser does: dragging from
//! text or from the empty space beside it selects the text aligned with the
//! pointer, double-clicking drags word by word and triple-clicking drags
//! line by line.

use eframe::egui::epaint::text::cursor::RCursor;
use eframe::egui::text::CCursor;
use eframe::egui::text_selection::text_cursor_state::select_word_at;
use eframe::egui::text_selection::CursorRange;
use eframe::egui::{
    self, Color32, CursorIcon, Event, Galley, Id, Key, Label, Pos2, Rect, Shape, Ui, ViewportId, WidgetText,
};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Arc;

fn blocks_id() -> Id {
    Id::new("message_text_selection_blocks")
}

fn collecting_id() -> Id {
    Id::new("message_text_selection_collecting")
}

fn states_id() -> Id {
    Id::new("message_text_selection_states")
}

/// Each message list's own, by window: a thread can be open beside its channel.
type States = HashMap<(ViewportId, u64), State>;

#[derive(Clone)]
struct TextBlock {
    id: Id,
    /// The message it is part of.
    group: u64,
    /// The logical line a piece of markdown text belongs to; `None` for
    /// blocks that hold their own newlines (code).
    line: Option<u64>,
    what: What,
    slot: egui::layers::ShapeIdx,
    clip: Rect,
}

#[derive(Clone)]
enum What {
    Text {
        pos: Pos2,
        galley: Arc<Galley>,
        /// It goes on after a space on the next row (left out where a row of code ends).
        space: bool,
        link: bool,
    },
    /// Selected whole: an emoji or a mention, copied as this text.
    Whole(Rect, String),
}

impl TextBlock {
    fn rect(&self) -> Rect {
        match &self.what {
            What::Text { pos, galley, .. } => Rect::from_min_size(*pos, galley.size()),
            What::Whole(rect, _) => *rect,
        }
    }

    /// Its length in characters, as selections count them.
    fn count(&self) -> usize {
        match &self.what {
            What::Text { galley, .. } => galley.text().chars().count(),
            What::Whole(..) => 1,
        }
    }

    fn word(&self, index: usize) -> Range<usize> {
        match &self.what {
            What::Text { galley, .. } => word_bounds(galley.text(), index),
            What::Whole(..) => 0..1,
        }
    }

    fn line(&self, index: usize) -> Range<usize> {
        match &self.what {
            What::Text { galley, .. } => line_bounds(galley.text(), index),
            What::Whole(..) => 0..1,
        }
    }

    fn piece(&self, range: Range<usize>) -> String {
        match &self.what {
            What::Text { galley, .. } => slice_chars(galley.text(), range),
            What::Whole(_, text) => text.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Granularity {
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Endpoint {
    group: u64,
    block: Id,
    index: usize,
}

impl Endpoint {
    fn at(block: &TextBlock, index: usize) -> Self {
        Self { group: block.group, block: block.id, index }
    }
}

#[derive(Clone, Copy, Debug)]
struct Selection {
    origin: Endpoint,
    focus: Endpoint,
    mode: Granularity,
    dragging: bool,
}

#[derive(Clone, Default)]
struct State {
    /// The pass it was last drawn in: a list that went away starts afresh.
    pass: u64,
    selection: Option<Selection>,
    last_press: Option<(f64, Pos2, u8)>,
    /// The input time last applied, so a discarded extra pass of the same
    /// frame doesn't apply the same press twice.
    last_time: Option<f64>,
    /// What the messages with the selection in them last looked like, by
    /// message (the older first): scrolled away, they stay selected and are
    /// copied with the rest.
    kept: BTreeMap<u64, Kept>,
}

#[derive(Clone)]
struct Kept {
    edition: u64,
    blocks: Vec<TextBlock>,
}

/// Which wording of itself a message has: another once it was edited.
pub(super) fn edition(m: &discord::model::Message) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    m.edited_timestamp.as_ref().map_or(0, |at| {
        let mut hasher = DefaultHasher::new();
        at.hash(&mut hasher);
        hasher.finish()
    })
}

/// Starts collecting the text blocks drawn by this frame's message list.
pub(super) fn begin_frame(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.insert_temp(blocks_id(), Vec::<TextBlock>::new());
        d.insert_temp(collecting_id(), true);
    });
}

/// A label that takes part in the chat's selection while the message list is
/// being drawn; anywhere else it stays an ordinary selectable label.
pub(super) fn text_label(
    ui: &mut Ui,
    text: impl Into<WidgetText>,
    id: Id,
    group: u64,
    line: Option<u64>,
    wrap: bool,
) -> egui::Response {
    let collecting = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(collecting_id()).unwrap_or(false));
    if !collecting {
        let label = Label::new(text);
        let label = if wrap { label.wrap() } else { label };
        return ui.add(label);
    }
    let mut label = Label::new(text).selectable(false);
    if wrap {
        label = label.wrap();
    }
    let (pos, galley, response) = label.layout_in_ui(ui);
    take(ui, id, group, line, What::Text { pos, galley: galley.clone(), space: false, link: false });
    ui.painter()
        .galley(pos, galley, ui.visuals().text_color());
    response
}

/// A link in a message, its text selectable like the text around it.
pub(super) fn link(ui: &mut Ui, text: impl Into<WidgetText>, id: Id, group: u64, line: u64) -> egui::Response {
    link_drawn(ui, text, id, group, line).2
}

/// [`link`], with where its text was drawn.
pub(super) fn link_drawn(ui: &mut Ui, text: impl Into<WidgetText>, id: Id, group: u64, line: u64) -> (Pos2, Arc<Galley>, egui::Response) {
    let (pos, galley, response) = Label::new(text).selectable(false).sense(egui::Sense::click()).layout_in_ui(ui);
    take(ui, id, group, Some(line), What::Text { pos, galley: galley.clone(), space: false, link: true });
    super::a11y(&response, egui::WidgetType::Link, galley.text());
    let color = ui.visuals().hyperlink_color;
    let stroke = if response.hovered() || response.has_focus() { egui::Stroke::new(1.0_f32, color) } else { egui::Stroke::NONE };
    ui.painter().add(egui::epaint::TextShape::new(pos, galley.clone(), color).with_underline(stroke));
    (pos, galley, response.on_hover_cursor(CursorIcon::PointingHand))
}

/// Text about to be drawn at `pos` by the caller. `space`: see [`What::Text`].
pub(super) fn drawn_text(ui: &Ui, pos: Pos2, galley: &Arc<Galley>, space: bool, id: Id, group: u64, line: u64) {
    take(ui, id, group, Some(line), What::Text { pos, galley: galley.clone(), space, link: false });
}

/// An emoji or a mention, drawn at `rect`: selected whole, copied as `text`.
pub(super) fn whole(ui: &Ui, rect: Rect, text: impl Into<String>, id: Id, group: u64, line: u64) {
    take(ui, id, group, Some(line), What::Whole(rect, text.into()));
}

/// One more block of this frame's message list. (What the caller draws next covers the
/// selection's colour.)
fn take(ui: &Ui, id: Id, group: u64, line: Option<u64>, what: What) {
    // (Only while a message list is drawn.)
    if ui.ctx().data(|d| d.get_temp::<bool>(collecting_id())) != Some(true) {
        return;
    }
    let block = TextBlock { id, group, line, what, slot: ui.painter().add(Shape::Noop), clip: ui.clip_rect() };
    ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<Vec<TextBlock>>(blocks_id()).push(block));
}

/// Applies the pointer and keyboard to this frame's text blocks, paints the
/// selection behind them and copies it on Ctrl+C. `edit_box`: the open edit
/// box in the list, which selects its own text. `listed`: every message in
/// the list with its [`edition`], those scrolled out of sight too.
pub(super) fn finish(ui: &Ui, view: u64, list_rect: Rect, edit_box: Option<Rect>, listed: &[(u64, u64)]) {
    let (blocks, collecting) = ui.ctx().data_mut(|d| {
        let blocks = d
            .remove_temp::<Vec<TextBlock>>(blocks_id())
            .unwrap_or_default();
        let collecting = d.remove_temp::<bool>(collecting_id()).unwrap_or(false);
        (blocks, collecting)
    });
    if !collecting {
        return;
    }
    let mut states: States = ui
        .ctx()
        .data_mut(|d| d.remove_temp(states_id()))
        .unwrap_or_default();
    let window = ui.ctx().viewport_id();
    let pass = ui.ctx().cumulative_pass_nr();
    // (Those of this window's lists that went away.)
    states.retain(|(w, _), state| *w != window || state.pass + 1 >= pass);
    let mut state = states.remove(&(window, view)).unwrap_or_default();
    state.pass = pass;
    let time = ui.input(|i| i.time);
    let pointer = ui.input(|i| i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()));
    let press = ui.input(|i| i.pointer.primary_pressed());
    let down = ui.input(|i| i.pointer.primary_down());
    let release = ui.input(|i| i.pointer.primary_released());
    let escape = ui.input(|i| i.key_pressed(Key::Escape));
    let copy = ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Copy)));

    if state.last_time != Some(time) {
        state.last_time = Some(time);
        if escape || typing_elsewhere(ui.ctx()) {
            state.selection = None;
            state.last_press = None;
        }

        // The right-hand gutter is the scrollbar, not text to select from.
        let selectable_area = Rect::from_min_max(
            list_rect.min,
            egui::pos2(list_rect.right() - 16.0, list_rect.bottom()),
        );
        if press {
            if let Some(pos) = pointer {
                let over_list = ui.rect_contains_pointer(list_rect);
                if !over_list
                    || edit_box.is_some_and(|r| r.contains(pos))
                    || (!selectable_area.contains(pos)
                        && !blocks.iter().any(|b| b.rect().contains(pos)))
                {
                    state.selection = None;
                    state.last_press = None;
                } else {
                    let count = next_click_count(state.last_press, time, pos);
                    state.last_press = Some((time, pos, count));
                    let mode = match count {
                        2 => Granularity::Word,
                        3 => Granularity::Line,
                        _ => Granularity::Char,
                    };
                    state.selection = nearest_point(&blocks, pos).map(|(block, index)| {
                        let point = Endpoint::at(&blocks[block], index);
                        Selection {
                            origin: point,
                            focus: point,
                            mode,
                            dragging: true,
                        }
                    });
                }
            }
        }

        // Dragging a player's slider in the list isn't dragging over its text.
        if state.selection.is_some_and(|s| s.dragging) && ui.ctx().dragged_id().is_some() {
            state.selection = None;
        }
        if let Some(selection) = state.selection.as_mut() {
            if selection.dragging {
                if let Some(pos) = pointer {
                    if let Some((block, index)) = nearest_point(&blocks, pos) {
                        selection.focus = Endpoint::at(&blocks[block], index);
                    }
                }
                if release || !down {
                    selection.dragging = false;
                }
            }
        }
    }

    // The messages drawn now, and between them those scrolled away from,
    // unless they were deleted or edited since.
    if !state.kept.is_empty() {
        let listed: HashMap<u64, u64> = listed.iter().copied().collect();
        for block in &blocks {
            state.kept.remove(&block.group);
        }
        state.kept.retain(|group, kept| listed.get(group) == Some(&kept.edition));
    }
    let mut all: Vec<&TextBlock> = Vec::new();
    // Where each of `blocks` is in `all`.
    let mut places = Vec::with_capacity(blocks.len());
    let mut away = state.kept.iter().peekable();
    for block in &blocks {
        while let Some((_, kept)) = away.next_if(|(group, _)| **group < block.group) {
            all.extend(&kept.blocks);
        }
        places.push(all.len());
        all.push(block);
    }
    all.extend(away.flat_map(|(_, kept)| &kept.blocks));

    let resolved = state.selection.as_ref().and_then(|s| resolve(s, &all));
    if state.selection.is_some()
        && resolved.is_none()
        && !state.selection.as_ref().is_some_and(|s| s.dragging)
    {
        state.selection = None;
    }

    if let Some((start_block, start_index, end_block, end_index)) = resolved {
        let color = ui.visuals().selection.bg_fill;
        for (i, block) in places.into_iter().zip(&blocks) {
            let Some(range) =
                block_range(i, start_block, start_index, end_block, end_index, block)
            else {
                continue;
            };
            let shapes = selection_shapes(block, range, color);
            if !shapes.is_empty() {
                ui.painter().set(block.slot, Shape::Vec(shapes));
            }
        }
        if copy {
            let text = selected_text(&all, start_block, start_index, end_block, end_index);
            if !text.is_empty() {
                ui.ctx().copy_text(text);
            }
        }
    }

    let dragging = state.selection.as_ref().is_some_and(|s| s.dragging);
    let over_text = ui.rect_contains_pointer(list_rect)
        && pointer.is_some_and(|pos| blocks.iter().any(|b| matches!(b.what, What::Text { link: false, .. }) && b.rect().contains(pos)));
    if dragging || over_text {
        ui.ctx().set_cursor_icon(CursorIcon::Text);
    }
    match &state.selection {
        Some(Selection { origin, focus, .. }) => {
            let selected = origin.group.min(focus.group)..=origin.group.max(focus.group);
            state.kept.retain(|group, _| selected.contains(group));
            for block in blocks {
                if !selected.contains(&block.group) {
                    continue;
                }
                let kept = state.kept.entry(block.group).or_insert_with(|| Kept {
                    edition: listed.iter().find(|(group, _)| *group == block.group).map_or(0, |(_, edition)| *edition),
                    blocks: Vec::new(),
                });
                kept.blocks.push(block);
            }
        }
        None => state.kept.clear(),
    }
    states.insert((window, view), state);
    ui.ctx().data_mut(|d| d.insert_temp(states_id(), states));
}

/// Whether a text box has the keyboard and is being used. As in a browser,
/// which has one selection, what was selected in the chat is let go of then
/// (Ctrl+A, Ctrl+C in the message box copy what you wrote).
fn typing_elsewhere(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(_) | Event::Paste(_) | Event::Cut | Event::Ime(_) | Event::Key { pressed: true, .. })))
        && ctx.memory(|m| m.focused()).is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
}

fn next_click_count(last: Option<(f64, Pos2, u8)>, time: f64, pos: Pos2) -> u8 {
    // egui's defaults (`InputOptions`): close in time and place, and the
    // fourth click starts again at one.
    const MAX_DIST: f32 = 6.0;
    const MAX_DELAY: f64 = 0.3;
    match last {
        Some((at, previous, count))
            if count < 3 && time - at <= MAX_DELAY && previous.distance(pos) <= MAX_DIST =>
        {
            count + 1
        }
        _ => 1,
    }
}

/// The character position nearest `pos`, preferring the row closest in height
/// and then the piece closest horizontally on that row.
fn nearest_point(blocks: &[TextBlock], pos: Pos2) -> Option<(usize, usize)> {
    let mut best: Option<(f32, f32, usize, usize)> = None;
    let mut consider = |rect: Rect, block: usize, index: &dyn Fn() -> usize| {
        let dy = (rect.top() - pos.y).max(pos.y - rect.bottom()).max(0.0);
        let dx = (rect.left() - pos.x).max(pos.x - rect.right()).max(0.0);
        if best.is_none_or(|(by, bx, _, _)| dy < by - 0.001 || ((dy - by).abs() <= 0.001 && dx < bx)) {
            best = Some((dy, dx, block, index()));
        }
    };
    for (bi, block) in blocks.iter().enumerate() {
        match &block.what {
            What::Text { pos: at, galley, .. } => {
                for (ri, row) in galley.rows.iter().enumerate() {
                    consider(row.rect.translate(at.to_vec2()), bi, &|| {
                        let column = row.char_at(pos.x - at.x);
                        galley.from_rcursor(RCursor { row: ri, column }).ccursor.index
                    });
                }
            }
            What::Whole(rect, _) => consider(*rect, bi, &|| usize::from(pos.x > rect.center().x)),
        }
    }
    best.map(|(_, _, block, index)| (block, index))
}

/// As a text box selects words.
fn word_bounds(text: &str, char_index: usize) -> Range<usize> {
    let [start, end] = select_word_at(text, CCursor::new(char_index.min(text.chars().count()))).sorted();
    start.index..end.index
}

fn line_bounds(text: &str, char_index: usize) -> Range<usize> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return 0..0;
    }
    let probe = char_index.min(chars.len()).min(chars.len() - 1);
    let mut start = probe;
    while start > 0 && chars[start - 1] != '\n' {
        start -= 1;
    }
    let mut end = probe;
    while end < chars.len() && chars[end] != '\n' {
        end += 1;
    }
    start..end
}

/// The selected range in character offsets, expanded for words or lines.
fn resolve(selection: &Selection, blocks: &[&TextBlock]) -> Option<(usize, usize, usize, usize)> {
    let origin_block = blocks.iter().position(|b| b.id == selection.origin.block)?;
    let focus_block = blocks.iter().position(|b| b.id == selection.focus.block)?;
    let origin_index = selection
        .origin
        .index
        .min(blocks[origin_block].count());
    let focus_index = selection
        .focus
        .index
        .min(blocks[focus_block].count());
    let origin_before =
        origin_block < focus_block || (origin_block == focus_block && origin_index <= focus_index);
    let (start_block, start_index, end_block, end_index) = if origin_before {
        (origin_block, origin_index, focus_block, focus_index)
    } else {
        (focus_block, focus_index, origin_block, origin_index)
    };
    match selection.mode {
        Granularity::Char => Some((start_block, start_index, end_block, end_index)),
        Granularity::Word => {
            let start = blocks[start_block].word(start_index).start;
            let end = blocks[end_block].word(end_index).end;
            Some((start_block, start, end_block, end))
        }
        Granularity::Line => {
            let (start_block, start_index) = match blocks[start_block].line {
                Some(key) => {
                    let mut first = start_block;
                    while first > 0 && blocks[first - 1].line == Some(key) {
                        first -= 1;
                    }
                    (first, 0)
                }
                None => (
                    start_block,
                    blocks[start_block].line(start_index).start,
                ),
            };
            let (end_block, end_index) = match blocks[end_block].line {
                Some(key) => {
                    let mut last = end_block;
                    while last + 1 < blocks.len() && blocks[last + 1].line == Some(key) {
                        last += 1;
                    }
                    (last, blocks[last].count())
                }
                None => (
                    end_block,
                    blocks[end_block].line(end_index).end,
                ),
            };
            Some((start_block, start_index, end_block, end_index))
        }
    }
}

fn block_range(
    i: usize,
    start_block: usize,
    start_index: usize,
    end_block: usize,
    end_index: usize,
    block: &TextBlock,
) -> Option<Range<usize>> {
    let count = block.count();
    if i < start_block || i > end_block {
        return None;
    }
    let start = if i == start_block {
        start_index.min(count)
    } else {
        0
    };
    let end = if i == end_block {
        end_index.min(count)
    } else {
        count
    };
    (start < end).then_some(start..end)
}

fn selection_shapes(block: &TextBlock, range: Range<usize>, color: Color32) -> Vec<Shape> {
    let (at, galley) = match &block.what {
        What::Text { pos, galley, .. } => (*pos, galley),
        // (Over the picture: lighter, so it still shows.)
        What::Whole(rect, _) => return vec![Shape::rect_filled(rect.intersect(block.clip), 0.0, color.gamma_multiply(0.5))],
    };
    let start = galley.from_ccursor(CCursor {
        index: range.start,
        prefer_next_row: true,
    });
    let end = galley.from_ccursor(CCursor {
        index: range.end,
        prefer_next_row: false,
    });
    let range = CursorRange::two(start, end);
    let [from, to] = range.sorted_cursors().map(|c| c.rcursor);
    let mut shapes = Vec::new();
    for (n, row) in galley.rows.iter().enumerate() {
        if n < from.row || n > to.row {
            continue;
        }
        if row.glyphs.iter().any(|g| g.is_rtl()) {
            let first = if n == from.row { from.column } else { 0 };
            let last = if n == to.row { to.column } else { row.glyphs.len() };
            for (left, right) in row_spans(row, first..last) {
                let rect = Rect::from_min_max(egui::pos2(left, row.min_y()), egui::pos2(right, row.max_y())).translate(at.to_vec2()).intersect(block.clip);
                if rect.is_positive() {
                    shapes.push(Shape::rect_filled(rect, 0.0, color));
                }
            }
            continue;
        }
        let left = if n == from.row {
            row.x_offset(from.column)
        } else {
            row.rect.left()
        };
        let right = if n == to.row {
            row.x_offset(to.column)
        } else {
            row.rect.right()
                + if row.ends_with_newline {
                    row.height() / 2.0
                } else {
                    0.0
                }
        };
        if right <= left {
            continue;
        }
        let rect = Rect::from_min_max(
            egui::pos2(left, row.min_y()),
            egui::pos2(right, row.max_y()),
        )
        .translate(at.to_vec2());
        let rect = rect.intersect(block.clip);
        if rect.is_positive() {
            shapes.push(Shape::rect_filled(rect, 0.0, color));
        }
    }
    shapes
}

/// Where the characters `columns` of a row with right-to-left text are, from
/// left to right: characters that follow each other in the text can be apart
/// on screen where the direction changes, so there can be several stretches.
pub(super) fn row_spans(row: &egui::epaint::text::Row, columns: Range<usize>) -> Vec<(f32, f32)> {
    let last = columns.end.min(row.glyphs.len());
    let mut spans: Vec<(f32, f32)> = row.glyphs[columns.start.min(last)..last]
        .iter()
        .filter(|g| g.advance_width > 0.0)
        .map(|g| (g.pos.x, g.pos.x + g.advance_width))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    // (Letters next to each other can be a fraction of a pixel apart.)
    spans.dedup_by(|next, before| {
        let touches = next.0 <= before.1 + 1.0;
        if touches {
            before.1 = before.1.max(next.1);
        }
        touches
    });
    spans
}

fn slice_chars(text: &str, range: Range<usize>) -> String {
    text.chars()
        .skip(range.start)
        .take(range.end.saturating_sub(range.start))
        .collect()
}

fn join_piece(out: &mut String, piece: &str, same_line: bool) {
    if piece.is_empty() {
        return;
    }
    if !out.is_empty() && !same_line && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(piece);
}

fn selected_text(
    blocks: &[&TextBlock],
    start_block: usize,
    start_index: usize,
    end_block: usize,
    end_index: usize,
) -> String {
    let mut out = String::new();
    let mut previous: Option<(u64, Option<u64>, Rect)> = None;
    for (i, block) in blocks.iter().enumerate() {
        let Some(range) = block_range(i, start_block, start_index, end_block, end_index, block)
        else {
            continue;
        };
        let to_its_end = range.end == block.count() && i < end_block;
        let mut piece = block.piece(range);
        if piece.is_empty() {
            continue;
        }
        if to_its_end && matches!(block.what, What::Text { space: true, .. }) {
            piece.push(' ');
        }
        let rect = block.rect();
        let same_line = previous.is_some_and(|(group, line, last)| {
            group == block.group
                && ((line.is_some() && line == block.line)
                    || (last.top() < rect.bottom() - 0.5 && rect.top() < last.bottom() - 0.5))
        });
        join_piece(&mut out, &piece, same_line);
        previous = Some((block.group, block.line, rect));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_selected_whole() {
        let text = "hello world";
        assert_eq!(word_bounds(text, 0), 0..5);
        assert_eq!(word_bounds(text, 3), 0..5);
        assert_eq!(word_bounds(text, 5), 0..5);
        assert_eq!(word_bounds(text, 6), 6..11);
        assert_eq!(word_bounds(text, 11), 6..11);
        // Accents are part of the word, punctuation stays together.
        let accents = "héllo wörld";
        assert_eq!(word_bounds(accents, 2), 0..5);
        assert_eq!(word_bounds(accents, 8), 6..11);
        let marks = "hi!! there";
        assert_eq!(word_bounds(marks, 3), 2..4);
        assert_eq!(word_bounds("I don't", 4), 2..7);
        assert_eq!(word_bounds("", 0), 0..0);
        assert_eq!(word_bounds("hi", 9), 0..2);
    }

    #[test]
    fn a_selection_over_two_directions_is_in_pieces() {
        let _ = egui::Context::default().run(Default::default(), |ctx| {
            let mut job = egui::text::LayoutJob::simple("אבג abc".into(), egui::FontId::proportional(14.0), Color32::WHITE, f32::INFINITY);
            job.bidi = egui::epaint::text::BidiMode::Plaintext;
            let galley = ctx.fonts(|f| f.layout_job(job));
            let row = &galley.rows[0];
            // On screen: "abc", the space, then the Hebrew letters from the
            // right. So its last letter, the space and "a" are two pieces.
            assert_eq!(row_spans(row, 0..7).len(), 1);
            let pieces = row_spans(row, 2..5);
            assert_eq!(pieces.len(), 2);
            assert_eq!(pieces[0].0, row.glyphs[4].pos.x);
            assert_eq!(pieces[1].0, row.glyphs[3].pos.x);
            assert!(row_spans(row, 7..7).is_empty() && row_spans(row, 9..12).is_empty());
        });
    }

    #[test]
    fn lines_are_selected_whole() {
        let text = "one\ntwo\nthree";
        assert_eq!(line_bounds(text, 0), 0..3);
        assert_eq!(line_bounds(text, 2), 0..3);
        assert_eq!(line_bounds(text, 3), 0..3);
        assert_eq!(line_bounds(text, 4), 4..7);
        assert_eq!(line_bounds(text, 8), 8..13);
        assert_eq!(line_bounds(text, 13), 8..13);
        assert_eq!(line_bounds("", 0), 0..0);
    }

    #[test]
    fn clicks_count_up_to_three() {
        let at = egui::pos2(10.0, 10.0);
        assert_eq!(next_click_count(None, 0.0, at), 1);
        assert_eq!(next_click_count(Some((0.0, at, 1)), 0.1, at), 2);
        assert_eq!(next_click_count(Some((0.1, at, 2)), 0.2, at), 3);
        // A fourth click is a new single click.
        assert_eq!(next_click_count(Some((0.2, at, 3)), 0.3, at), 1);
        // Too slow or too far apart.
        assert_eq!(next_click_count(Some((0.0, at, 1)), 0.5, at), 1);
        assert_eq!(
            next_click_count(Some((0.0, at, 1)), 0.1, egui::pos2(30.0, 10.0)),
            1
        );
    }

    #[test]
    fn copies_keep_same_line_pieces_together() {
        let mut out = String::new();
        join_piece(&mut out, "hello ", true);
        join_piece(&mut out, "world", true);
        assert_eq!(out, "hello world");
        join_piece(&mut out, "next line", false);
        assert_eq!(out, "hello world\nnext line");
        // (A line already ending in a break doesn't get another one.)
        let mut out = String::from("one\n");
        join_piece(&mut out, "two", false);
        assert_eq!(out, "one\ntwo");
        assert_eq!(slice_chars("héllo", 1..4), "éll");
    }

    /// A window with one message list in it, and a text box under it.
    struct Window {
        ctx: egui::Context,
        time: f64,
        /// The messages in the list, with their editions.
        listed: Vec<(u64, u64)>,
        draft: String,
    }

    impl Window {
        fn new(messages: Range<u64>) -> Self {
            Self { ctx: egui::Context::default(), time: 0.0, listed: messages.map(|n| (n, 0)).collect(), draft: String::new() }
        }

        /// A frame that draws the messages `shown`: where each was drawn, and what was copied.
        fn frame(&mut self, shown: &[u64], events: Vec<Event>) -> (Vec<Rect>, String) {
            self.time += 1.0;
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
            let input = egui::RawInput { time: Some(self.time), screen_rect: Some(screen), events, ..Default::default() };
            let mut rects = Vec::new();
            let out = self.ctx.clone().run(input, |ctx| {
                rects.clear();
                egui::TopBottomPanel::bottom("box").show(ctx, |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.draft).id(Id::new("draft")));
                });
                egui::CentralPanel::default().show(ctx, |ui| {
                    begin_frame(ctx);
                    let list = ui.max_rect();
                    for n in shown {
                        let edition = self.listed.iter().find(|(id, _)| id == n).map_or(0, |(_, edition)| *edition);
                        let text = if edition == 0 { format!("message {n}") } else { format!("message {n}, edited") };
                        rects.push(text_label(ui, text, Id::new(n), *n, None, true).rect);
                    }
                    finish(ui, 1, list, None, &self.listed);
                });
            });
            (rects, out.platform_output.copied_text)
        }

        fn copied(&mut self, shown: &[u64]) -> String {
            self.frame(shown, vec![Event::Copy]).1
        }

        /// Selects from the end of the first of `shown` to the start of the last.
        fn drag_up(&mut self, shown: &[u64]) {
            let (rects, _) = self.frame(shown, vec![]);
            let (from, to) = (rects[rects.len() - 1].right_center() - egui::vec2(1.0, 0.0), rects[0].left_center());
            self.frame(shown, vec![Event::PointerMoved(from)]);
            self.frame(shown, vec![button(from, true)]);
            self.frame(shown, vec![Event::PointerMoved(to)]);
            self.frame(shown, vec![button(to, false)]);
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
    }

    #[test]
    fn what_was_scrolled_away_stays_selected() {
        let mut window = Window::new(0..10);
        let (rects, _) = window.frame(&[2, 3, 4], vec![]);
        // Dragged from the end of message 4 up to the start of 3 …
        let (from, to) = (rects[2].right_center() - egui::vec2(1.0, 0.0), rects[1].left_center());
        window.frame(&[2, 3, 4], vec![Event::PointerMoved(from)]);
        window.frame(&[2, 3, 4], vec![button(from, true)]);
        window.frame(&[2, 3, 4], vec![Event::PointerMoved(to)]);
        // … and, scrolled while the button is down, to the start of 1.
        window.frame(&[1, 2, 3], vec![Event::PointerMoved(rects[0].left_center())]);
        window.frame(&[1, 2, 3], vec![button(rects[0].left_center(), false)]);
        let whole = "message 1\nmessage 2\nmessage 3\nmessage 4";
        assert_eq!(window.copied(&[1, 2, 3]), whole);
        // Out of sight entirely, above or below, and back.
        for shown in [&[7, 8, 9][..], &[], &[0], &[2, 3]] {
            assert_eq!(window.copied(shown), whole);
        }
        // A message that arrives is laid out wherever you are: those between stay.
        window.listed.push((10, 0));
        for shown in [&[0, 10][..], &[1, 2, 10], &[2, 10], &[3, 10]] {
            assert_eq!(window.copied(shown), whole);
        }
        // A click elsewhere lets go of it, as before.
        window.frame(&[1, 2], vec![Event::PointerMoved(rects[0].center()), button(rects[0].center(), true)]);
        window.frame(&[1, 2], vec![button(rects[0].center(), false)]);
        assert_eq!(window.copied(&[1, 2]), "");
    }

    #[test]
    fn what_was_deleted_or_edited_is_not_copied() {
        let selected = || {
            let mut window = Window::new(0..10);
            window.drag_up(&[1, 2, 3, 4]);
            window
        };
        // Deleted, in sight or not; then the one the selection ends in.
        for shown in [&[1, 2, 4][..], &[0, 1], &[8, 9]] {
            let mut window = selected();
            window.listed.retain(|(id, _)| *id != 3);
            assert_eq!(window.copied(shown), "message 1\nmessage 2\nmessage 4");
            window.listed.retain(|(id, _)| *id != 1);
            let shown: Vec<u64> = shown.iter().copied().filter(|id| *id != 1).collect();
            assert_eq!(window.copied(&shown), "");
        }
        // Edited: the new text where it is drawn, and never the old one.
        let mut window = selected();
        window.listed[3].1 = 5;
        assert_eq!(window.copied(&[8, 9]), "message 1\nmessage 2\nmessage 4");
        assert_eq!(window.copied(&[2, 3]), "message 1\nmessage 2\nmessage 3, edited\nmessage 4");
        assert_eq!(window.copied(&[8, 9]), "message 1\nmessage 2\nmessage 3, edited\nmessage 4");
    }

    #[test]
    fn writing_lets_go_of_what_was_selected_in_the_chat() {
        let key = |key, modifiers| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        let mut window = Window::new(0..10);
        window.drag_up(&[1, 2]);
        assert_eq!(window.copied(&[1, 2]), "message 1\nmessage 2");
        // The keyboard goes to the box: nothing yet, until it is used.
        window.ctx.memory_mut(|m| m.request_focus(Id::new("draft")));
        assert_eq!(window.copied(&[8, 9]), "message 1\nmessage 2");
        window.frame(&[8, 9], vec![Event::Text("hello".into())]);
        window.frame(&[8, 9], vec![key(Key::A, egui::Modifiers::CTRL | egui::Modifiers::COMMAND)]);
        assert_eq!(window.copied(&[1, 2]), "hello");
        // A key with nothing written in leaves it alone.
        let mut window = Window::new(0..10);
        window.drag_up(&[1, 2]);
        window.frame(&[1, 2], vec![key(Key::PageUp, egui::Modifiers::NONE)]);
        assert_eq!(window.copied(&[1, 2]), "message 1\nmessage 2");
    }

    #[test]
    fn a_list_that_went_away_leaves_nothing_behind() {
        let mut window = Window::new(0..10);
        window.drag_up(&[1, 2]);
        let kept = |window: &Window| window.ctx.data_mut(|d| d.get_temp::<States>(states_id())).unwrap_or_default().values().map(|s| s.kept.len()).sum::<usize>();
        assert_eq!(kept(&window), 2);
        // Another channel in its place.
        for _ in 0..3 {
            let _ = window.ctx.clone().run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    begin_frame(ctx);
                    finish(ui, 2, ui.max_rect(), None, &[]);
                });
            });
        }
        assert_eq!(kept(&window), 0);
        assert_eq!(window.copied(&[1, 2]), "");
    }
}
