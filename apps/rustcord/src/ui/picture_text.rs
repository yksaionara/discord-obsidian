//! "Select Text" in the media viewer: the words the system finds in the
//! picture (see `picture_text.rs`), to drag over and copy like any text. A
//! drag with the right mouse button does it in one go, without the button:
//! what it passes over is copied when it ends, as on a phone.

use crate::app::RustCord;
use crate::picture_text::{joined, Reading, Word};
use crate::style::medium;
use eframe::egui::{self, pos2, vec2, Color32, CursorIcon, Event, Key, Modifiers, PointerButton, Pos2, Rect, Response, Sense, Stroke, Ui};
use std::ops::Range;

/// The picture whose text is being picked, and what is picked of it.
#[derive(Clone)]
pub struct Picking {
    /// The viewer's picture.
    uri: String,
    /// Where a drag began and where it is now, in parts of the picture (its
    /// words may not be known yet).
    drag: Option<(Pos2, Pos2)>,
    all: bool,
    /// The right button's drag ended: copy it as soon as the words are known.
    copy: bool,
}

impl Picking {
    pub fn new(uri: &str) -> Self {
        Picking { uri: uri.into(), drag: None, all: false, copy: false }
    }

    /// The picked words of `words`, in a picture `aspect` times as wide as high.
    fn picked(&self, words: &[Word], aspect: f32) -> Option<Range<usize>> {
        if self.all && !words.is_empty() {
            return Some(0..words.len());
        }
        let (from, to) = self.drag?;
        let (a, b) = (nearest(words, from, aspect)?, nearest(words, to, aspect)?);
        Some(a.min(b)..a.max(b) + 1)
    }
}

/// The word at `p`, or the closest one: rather further along the same line
/// than one above or below it.
fn nearest(words: &[Word], p: Pos2, aspect: f32) -> Option<usize> {
    let far = |r: &Rect| {
        let x = (r.min.x - p.x).max(p.x - r.max.x).max(0.0) * aspect;
        let y = (r.min.y - p.y).max(p.y - r.max.y).max(0.0);
        x + y * 4.0
    };
    (0..words.len()).min_by(|&a, &b| far(&words[a].rect).total_cmp(&far(&words[b].rect)))
}

/// Something in the bar under the picture.
enum Part {
    Text(&'static str),
    Button(&'static str),
}

/// The bar, its top at `top`, in the viewer's own look: the button pressed.
fn bar(ui: &Ui, middle: f32, top: f32, parts: &[Part]) -> Option<usize> {
    const SURFACE: Color32 = Color32::from_rgb(23, 24, 27);
    const TEXT: Color32 = Color32::from_rgb(220, 220, 223);
    let galleys: Vec<_> = parts
        .iter()
        .map(|p| {
            let (Part::Text(text) | Part::Button(text)) = p;
            ui.painter().layout(crate::i18n::tr(text).to_string(), medium(14.0), TEXT, 460.0)
        })
        .collect();
    let height = galleys.iter().map(|g| g.size().y).fold(0.0, f32::max).max(20.0) + 20.0;
    let width: f32 = galleys.iter().map(|g| g.size().x + 24.0).sum::<f32>() + 8.0;
    let all = Rect::from_min_size(pos2((middle - width / 2.0).round(), top), vec2(width, height));
    // (Its own press, so one beside a button doesn't close the viewer.)
    ui.interact(all, egui::Id::new("picture_text_bar"), Sense::click());
    ui.painter().rect(all, 12.0, SURFACE, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(151, 151, 159, 41)));
    let mut x = all.left() + 4.0;
    let mut pressed = None;
    for (i, (part, galley)) in parts.iter().zip(galleys).enumerate() {
        let r = Rect::from_min_size(pos2(x, all.top() + 4.0), vec2(galley.size().x + 24.0, height - 8.0));
        x = r.right();
        if let Part::Button(label) = part {
            let resp = ui.interact(r, egui::Id::new(("picture_text", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            super::a11y(&resp, egui::WidgetType::Button, crate::i18n::tr(label));
            if resp.hovered() || resp.has_focus() {
                ui.painter().rect_filled(r, 8.0, Color32::from_rgba_unmultiplied(151, 151, 159, 31));
            }
            if resp.clicked() {
                pressed = Some(i);
            }
        }
        ui.painter().galley(r.center() - galley.size() / 2.0, galley, TEXT);
    }
    pressed
}

impl RustCord {
    /// The words over the picture shown at `rect` (`picture` is its presses),
    /// and the bar under it, no lower than `floor`.
    pub(super) fn picture_text_ui(&mut self, ui: &Ui, rect: Rect, floor: f32, picture: &Response, pick: &mut Picking) {
        let part = |p: Pos2| ((p - rect.min) / rect.size()).to_pos2();
        let pointer = ui.input(|i| i.pointer.interact_pos()).map(part);
        for button in [PointerButton::Primary, PointerButton::Secondary] {
            if picture.drag_started_by(button) {
                if let Some(from) = ui.input(|i| i.pointer.press_origin()).map(part).or(pointer) {
                    (pick.drag, pick.all, pick.copy) = (Some((from, from)), false, false);
                }
            }
            if let (true, Some(now), Some((_, to))) = (picture.dragged_by(button), pointer, &mut pick.drag) {
                *to = now;
            }
        }
        if picture.drag_stopped_by(PointerButton::Secondary) {
            pick.copy = pick.drag.is_some();
        }

        let words = match crate::picture_text::of(ui.ctx(), &pick.uri) {
            Reading::Words(words) if !words.is_empty() => words,
            other => {
                let text = match other {
                    Reading::Working => "Looking for text…",
                    Reading::Failed(why) => why,
                    Reading::Words(_) => "No text found in this picture.",
                };
                bar(ui, rect.center().x, (rect.bottom() + 12.0).min(floor - 40.0), &[Part::Text(text)]);
                return;
            }
        };
        let aspect = rect.width() / rect.height().max(1.0);
        let over = pointer.filter(|_| picture.hovered()).and_then(|p| words.iter().position(|w| w.rect.contains(p)));
        // A press on a word picks it, twice its line; beside the text, nothing.
        if picture.clicked() {
            pick.all = false;
            pick.drag = over.map(|i| (words[i].rect.center(), words[i].rect.center()));
        }
        if let (true, Some(i)) = (picture.double_clicked(), over) {
            let line = words[i].line;
            let (first, last) = (words.iter().find(|w| w.line == line), words.iter().rfind(|w| w.line == line));
            if let (Some(first), Some(last)) = (first, last) {
                pick.drag = Some((first.rect.center(), last.rect.center()));
            }
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
            pick.all = true;
        }

        // Every line lightly marked, what is picked in the accent colour.
        let place = |r: Rect| Rect::from_min_max(rect.lerp_inside(r.min.to_vec2()), rect.lerp_inside(r.max.to_vec2())).expand(2.0);
        let painter = ui.painter_at(rect.expand(2.0));
        let mut line: Option<(usize, Rect)> = None;
        let mut text_under = false;
        let hover = ui.input(|i| i.pointer.hover_pos());
        let mut mark = |r: Rect| {
            painter.rect_filled(r, 3.0, self.theme.accent.gamma_multiply(0.16));
            text_under |= hover.is_some_and(|p| r.contains(p));
        };
        for w in words.iter() {
            let r = place(w.rect);
            line = Some(match line {
                Some((l, so_far)) if l == w.line => (l, so_far.union(r)),
                done => {
                    if let Some((_, r)) = done {
                        mark(r);
                    }
                    (w.line, r)
                }
            });
        }
        if let Some((_, r)) = line {
            mark(r);
        }
        let picked = pick.picked(&words, aspect);
        if let Some(range) = &picked {
            // (One stretch a line, so there are no gaps between its words.)
            let mut stretch: Option<(usize, Rect)> = None;
            for w in &words[range.clone()] {
                let r = place(w.rect);
                stretch = Some(match stretch {
                    Some((l, so_far)) if l == w.line => (l, so_far.union(r)),
                    done => {
                        if let Some((_, r)) = done {
                            painter.rect_filled(r, 3.0, self.theme.accent.gamma_multiply(0.45));
                        }
                        (w.line, r)
                    }
                });
            }
            if let Some((_, r)) = stretch {
                painter.rect_filled(r, 3.0, self.theme.accent.gamma_multiply(0.45));
            }
        }
        if text_under && picture.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }

        let parts: &[Part] = if picked.is_some() { &[Part::Button("Copy All Text"), Part::Button("Copy")] } else { &[Part::Text("Drag over the text to select it."), Part::Button("Copy All Text")] };
        let pressed = bar(ui, rect.center().x, (rect.bottom() + 12.0).min(floor - 40.0), parts);
        let asked = ui.input_mut(|i| {
            let before = i.events.len();
            i.events.retain(|e| !matches!(e, Event::Copy));
            i.events.len() < before
        });
        let copy = match (pressed, picked) {
            (Some(1), Some(range)) => Some(range),
            (Some(_), _) => Some(0..words.len()),
            (None, picked) if asked => Some(picked.unwrap_or(0..words.len())),
            (None, Some(range)) if std::mem::take(&mut pick.copy) => Some(range),
            _ => None,
        };
        if let Some(range) = copy {
            ui.ctx().copy_text(joined(&words[range]));
            self.toast_success(crate::i18n::tr("Copied to clipboard."));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, line: usize, x: f32, y: f32) -> Word {
        Word { text: text.into(), rect: Rect::from_min_size(pos2(x, y), vec2(0.1, 0.05)), line }
    }

    #[test]
    fn a_drag_picks_the_words_between_its_ends() {
        let words = [word("one", 0, 0.1, 0.1), word("two", 0, 0.3, 0.1), word("three", 1, 0.1, 0.2), word("four", 1, 0.3, 0.2)];
        let mut pick = Picking::new("x");
        assert_eq!(pick.picked(&words, 1.5), None);
        // From inside "two" to past the end of the second line, and back up.
        pick.drag = Some((pos2(0.32, 0.12), pos2(0.9, 0.22)));
        assert_eq!(pick.picked(&words, 1.5), Some(1..4));
        pick.drag = Some((pos2(0.9, 0.22), pos2(0.32, 0.12)));
        assert_eq!(pick.picked(&words, 1.5), Some(1..4));
        // Far to the right of the first line is still the first line.
        pick.drag = Some((pos2(0.95, 0.12), pos2(0.95, 0.12)));
        assert_eq!(pick.picked(&words, 1.5), Some(1..2));
        pick.all = true;
        assert_eq!(pick.picked(&words, 1.5), Some(0..4));
        assert_eq!(pick.picked(&[], 1.5), None);
    }
}
