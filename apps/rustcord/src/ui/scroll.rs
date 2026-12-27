//! RustCord's scroll areas: egui's, scrolled the way Discord's are.
//!
//! egui lets any mouse button drag a list's content along, and lets it glide
//! on after a quick flick. That is meant for touch screens; with a mouse it
//! made a click on a list (with the slightest move) start it scrolling.
//! Discord scrolls with the wheel, the scrollbar, the keyboard and fingers,
//! so a drag scrolls here only while the input is a touch screen's.
//!
//! Every scroll area is made here (clippy.toml disallows egui's own
//! constructors elsewhere).

#![allow(clippy::disallowed_methods)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use eframe::egui::style::ScrollStyle;
use eframe::egui::{Context, Event, RawInput, ScrollArea, TouchPhase};

/// The last pointer input came from a touch screen.
static TOUCH: AtomicBool = AtomicBool::new(false);
/// A frame's pointer input, held back for the next frame (see `note_input`).
static HELD: Mutex<Vec<Event>> = Mutex::new(Vec::new());

/// Whether a frame's events are a touch screen's (`Some(true)`), the mouse's
/// (`Some(false)`), or neither. (egui-winit sends a touch as touch events
/// plus a pretend mouse in the same frame.)
fn mode(events: &[Event]) -> Option<bool> {
    let mut mode = None;
    for e in events {
        match e {
            Event::Touch { .. } => return Some(true),
            Event::PointerMoved(_) | Event::PointerButton { .. } | Event::MouseWheel { .. } => mode = Some(false),
            _ => {}
        }
    }
    mode
}

fn is_pointer(e: &Event) -> bool {
    matches!(e, Event::Touch { .. } | Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone | Event::MouseWheel { .. })
}

/// From the raw input hook, before the frame: a frame with touches switches
/// dragging on; one with mouse input and no touch switches it off. It stays
/// as it was in between, so a flicked list glides on after the finger lifts.
///
/// egui decides what a press drags from the widgets of the frame before, and
/// a list only offers its content for dragging while dragging is on. So when
/// a press comes with the switch, that frame's pointer input waits for the
/// next one: the first swipe after using the mouse scrolls too.
pub fn note_input(ctx: &Context, raw: &mut RawInput) {
    let mut held = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
    if !held.is_empty() {
        held.append(&mut raw.events);
        raw.events = held;
    }
    let was = touch();
    let now = mode(&raw.events).unwrap_or(was);
    TOUCH.store(now, Ordering::Relaxed);
    let press = raw.events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. } | Event::Touch { phase: TouchPhase::Start, .. }));
    if now != was && press {
        let (pointer, rest): (Vec<Event>, Vec<Event>) = std::mem::take(&mut raw.events).into_iter().partition(is_pointer);
        raw.events = rest;
        *HELD.lock().unwrap_or_else(|e| e.into_inner()) = pointer;
        ctx.request_repaint();
    }
}

fn touch() -> bool {
    TOUCH.load(Ordering::Relaxed)
}

/// Discord's thin scroll bar: over the list's edge, there while the pointer
/// is over the list. It keeps its width: egui's grew under the pointer, and
/// shook where a column's draggable edge lies beside it.
pub fn thin_bar() -> ScrollStyle {
    ScrollStyle {
        bar_width: 5.0,
        floating_width: 5.0,
        bar_outer_margin: 2.0,
        handle_min_length: 40.0,
        dormant_background_opacity: 0.0,
        active_background_opacity: 0.0,
        interact_background_opacity: 0.0,
        active_handle_opacity: 0.45,
        interact_handle_opacity: 0.6,
        ..ScrollStyle::floating()
    }
}

/// A list that scrolls up and down.
pub fn vertical() -> ScrollArea {
    ScrollArea::vertical().drag_to_scroll(touch())
}

/// A row that scrolls sideways.
pub fn horizontal() -> ScrollArea {
    ScrollArea::horizontal().drag_to_scroll(touch())
}

/// Something that scrolls both ways.
pub fn both() -> ScrollArea {
    ScrollArea::both().drag_to_scroll(touch())
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

    /// One frame's input; what is left of it for egui.
    fn frame(events: Vec<Event>) -> Vec<Event> {
        let mut raw = RawInput { events, ..Default::default() };
        note_input(&Context::default(), &mut raw);
        raw.events
    }

    #[test]
    fn only_a_touch_screen_drags_lists() {
        let at = pos2(10.0, 10.0);
        let click = Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE };
        frame(vec![click.clone()]);
        assert!(!touch());
        let finger = Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1), phase: TouchPhase::Start, pos: at, force: None };
        // (With the pretend mouse egui-winit adds.) The first touch after the
        // mouse waits a frame, so the lists can offer themselves for dragging.
        let key = Event::Text("a".into());
        assert_eq!(frame(vec![finger.clone(), Event::PointerMoved(at), click.clone(), key.clone()]), vec![key]);
        assert!(touch());
        // Nothing new: the held touch comes now, ahead of anything else.
        assert_eq!(frame(vec![]), vec![finger, Event::PointerMoved(at), click.clone()]);
        assert!(touch());
        // A flicked list glides on.
        assert!(frame(vec![]).is_empty());
        assert!(touch());
        // Moving the mouse switches back (no press: nothing waits).
        assert_eq!(frame(vec![Event::PointerMoved(pos2(20.0, 20.0))]).len(), 1);
        assert!(!touch());
    }
}
