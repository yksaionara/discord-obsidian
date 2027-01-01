//! The keys of RustCord's sliders, like Discord's: a click gives a slider the keys, then the
//! arrows go one step, Page Up and Page Down a tenth of the way, Home and End to the ends.

use eframe::egui::{EventFilter, Key, Modifiers, Response, Ui};

const KEYS: [Key; 8] = [
    Key::ArrowLeft,
    Key::ArrowDown,
    Key::ArrowRight,
    Key::ArrowUp,
    Key::PageDown,
    Key::PageUp,
    Key::Home,
    Key::End,
];

/// Gives the slider the keys when it's clicked, and takes them back with a click elsewhere.
pub(super) fn focus(slider: &Response) {
    if slider.is_pointer_button_down_on() || slider.clicked() {
        slider.request_focus();
    } else if slider.has_focus() && slider.clicked_elsewhere() {
        slider.surrender_focus();
    }
}

/// Where the keys move a slider that goes from 0 to `max` and stands `at`.
pub(super) fn moved(ui: &Ui, slider: &Response, at: f32, max: f32) -> Option<f32> {
    focus(slider);
    if !slider.has_focus() {
        return None;
    }
    // (egui would go to the next widget with the arrows.)
    let arrows = EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
    ui.memory_mut(|m| m.set_focus_lock_filter(slider.id, arrows));
    let page = (max / 10.0).max(1.0);
    let to = ui.input_mut(|i| {
        let mut presses = |key| i.count_and_consume_key(Modifiers::NONE, key) as f32;
        let steps = presses(Key::ArrowRight) + presses(Key::ArrowUp) - presses(Key::ArrowLeft) - presses(Key::ArrowDown);
        let pages = presses(Key::PageUp) - presses(Key::PageDown);
        if presses(Key::Home) > 0.0 {
            0.0
        } else if presses(Key::End) > 0.0 {
            max
        } else {
            (at + steps + pages * page).clamp(0.0, max)
        }
    });
    (to != at).then_some(to)
}

/// Whether one of its keys is down, while the slider has them.
pub(super) fn held(slider: &Response) -> bool {
    slider.has_focus() && slider.ctx.input(|i| KEYS.iter().any(|key| i.key_down(*key)))
}

/// Whether the person is done with moving the slider for now: the time to save or send what
/// they picked. (A key that's held moves it about thirty times a second.)
pub(super) fn let_go(slider: &Response) -> bool {
    slider.drag_stopped()
        || slider.clicked()
        || slider.has_focus() && slider.ctx.input(|i| KEYS.iter().any(|key| i.key_released(*key)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, Event, PointerButton, RawInput, Sense, pos2, vec2};

    /// One frame with a slider from 0 to 100: what the keys made of `at`, and whether it's let go.
    fn frame(ctx: &egui::Context, at: &mut f32, events: Vec<Event>) -> bool {
        let mut done = false;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(200.0, 200.0));
        let _ = ctx.run(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
            egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
                let (_, slider) = ui.allocate_exact_size(vec2(100.0, 20.0), Sense::click_and_drag());
                if let Some(to) = moved(ui, &slider, *at, 100.0) {
                    *at = to;
                }
                done = let_go(&slider);
            });
        });
        done
    }

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    fn click(x: f32, y: f32) -> [Vec<Event>; 2] {
        let pos = pos2(x, y);
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        [vec![Event::PointerMoved(pos), button(true)], vec![button(false)]]
    }

    #[test]
    fn a_clicked_slider_has_the_keys_until_a_click_elsewhere() {
        let ctx = egui::Context::default();
        let mut at = 50.0;
        frame(&ctx, &mut at, vec![]);
        frame(&ctx, &mut at, vec![key(Key::ArrowRight, true), key(Key::ArrowRight, false)]);
        assert_eq!(at, 50.0, "the keys aren't the slider's yet");
        for events in click(40.0, 10.0) {
            frame(&ctx, &mut at, events);
        }
        frame(&ctx, &mut at, vec![]);
        for (pressed, expected) in [
            (Key::ArrowRight, 51.0),
            (Key::ArrowUp, 52.0),
            (Key::ArrowLeft, 51.0),
            (Key::ArrowDown, 50.0),
            (Key::PageUp, 60.0),
            (Key::PageDown, 50.0),
            (Key::End, 100.0),
            (Key::ArrowRight, 100.0),
            (Key::Home, 0.0),
        ] {
            assert!(!frame(&ctx, &mut at, vec![key(pressed, true)]), "{pressed:?} is still held");
            assert_eq!(at, expected, "{pressed:?}");
            assert!(frame(&ctx, &mut at, vec![key(pressed, false)]), "{pressed:?} was let go");
        }
        for events in click(150.0, 150.0) {
            frame(&ctx, &mut at, events);
        }
        frame(&ctx, &mut at, vec![]);
        frame(&ctx, &mut at, vec![key(Key::ArrowRight, true)]);
        assert_eq!(at, 0.0, "a click elsewhere takes the keys back");
    }
}
