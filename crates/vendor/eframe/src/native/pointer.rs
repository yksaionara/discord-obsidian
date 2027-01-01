//! RustCord: frames for the pointer.
//!
//! A mouse reports its place 125 to 1000 times a second, and most of those
//! moves change nothing on screen: the pointer crosses a message, a picture,
//! an empty stretch of a list. Running the whole UI for each of them, at the
//! display's rate, was most of what RustCord did while the mouse moved. So a
//! move gets a frame at once where it can matter:
//!
//! * the pointer touches something else than in the last frame: another
//!   widget that reacts to it, or another place the app asked
//!   [`pointer_over`] about;
//! * something follows it: a button is held, or the last frame run only for
//!   the pointer looked different although it touched nothing new;
//!
//! and otherwise [`REST`] after the last frame, which is soon enough for code
//! that looks at the pointer's place by itself.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use egui::{Context, InputState, LayerId, Pos2, Rect, ViewportId};

/// How far apart frames are for a pointer that touches nothing new.
pub(crate) const REST: Duration = Duration::from_millis(33);

/// When the second of the two frames egui asks for comes, if the first one
/// changed nothing: it is there for things that settle a frame late. Not much
/// later than [`REST`]: until it has come, egui counts on it, and says nothing
/// when something in the background wants a frame.
pub(crate) const SETTLE: Duration = Duration::from_millis(50);

thread_local! {
    /// The places [`pointer_over`] was asked about in the last frame.
    static WATCHED: RefCell<Vec<(LayerId, Rect)>> = const { RefCell::new(Vec::new()) };

    /// Set while egui begins a pass, before the app's own code runs.
    static BEGINNING: Cell<bool> = const { Cell::new(false) };

    /// While it did, egui asked for another frame right away.
    static ANOTHER: Cell<bool> = const { Cell::new(false) };
}

/// Whether the pointer is over `rect`, like [`egui::Ui::rect_contains_pointer`],
/// for something that shows it: the pointer going in or out gets a frame at
/// once, where egui's own answer can be [`REST`] late. (Anything that takes
/// clicks or drags needs no watching.)
///
/// The right and bottom edges aren't part of it: on the line between two rows
/// only the second one has the pointer, where egui says both do.
pub fn pointer_over(ui: &egui::Ui, rect: Rect) -> bool {
    let rect = Rect::from_min_max(rect.min, Pos2::new(rect.max.x.next_down(), rect.max.y.next_down()));
    let seen = ui.clip_rect().intersect(rect);
    if seen.is_positive() {
        WATCHED.with_borrow_mut(|w| w.push((ui.layer_id(), seen)));
    }
    ui.rect_contains_pointer(rect)
}

/// A new frame says afresh what it watches.
pub(crate) fn forget_watched() {
    WATCHED.with_borrow_mut(Vec::clear);
}

/// What the pointer touches at `pos`, going by the last frame's widgets, as a
/// number to compare: the layer, the widgets there that take clicks or drags,
/// the closest ones (egui helps to hit small things), and the places watched.
pub(crate) fn touched(ctx: &Context, viewport: ViewportId, pos: Option<Pos2>) -> u64 {
    let Some(pos) = pos else { return 0 };
    let mut sum = 0xcbf2_9ce4_8422_2325_u64;
    let mut add = |x: u64| {
        sum = (sum ^ x).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        sum ^= sum >> 29;
    };

    let layers: Vec<LayerId> = ctx.viewport_for(viewport, |v| v.prev_pass.widgets.layer_ids().collect());
    let (top, moved, through) = ctx.memory(|m| {
        let through: Vec<LayerId> = layers.into_iter().filter(|layer| m.areas().lets_through(layer)).collect();
        (m.layer_id_at(pos), m.layer_transforms.clone(), through)
    });
    let in_layer = |layer: &LayerId| moved.get(layer).map_or(pos, |t| t.inverse() * pos);
    if let Some(top) = top {
        add(top.id.value());
        add(top.order as u64);
    }

    let radius = ctx.style().interaction.interact_radius;
    ctx.viewport_for(viewport, |v| {
        let mut click = (radius * radius, 0);
        let mut drag = (radius * radius, 0);
        for (layer, widgets) in v.prev_pass.widgets.layers() {
            if !layer.order.allow_interaction() || through.contains(layer) {
                continue;
            }
            let pos = in_layer(layer);
            for w in widgets {
                if !w.sense.click && !w.sense.drag || w.interact_rect.is_negative() {
                    continue;
                }
                let away = w.interact_rect.distance_sq_to_pos(pos);
                if away <= 0.0 {
                    add(w.id.value());
                }
                if w.sense.click && away <= click.0 {
                    click = (away, w.id.value());
                }
                if w.sense.drag && away <= drag.0 {
                    drag = (away, w.id.value());
                }
            }
        }
        add(click.1);
        add(drag.1);
    });

    WATCHED.with_borrow(|watched| {
        for (i, (layer, rect)) in watched.iter().enumerate() {
            if rect.contains(in_layer(layer)) {
                add(i as u64 + 1);
            }
        }
    });
    sum
}

/// egui is about to begin a pass.
pub(crate) fn beginning() {
    BEGINNING.set(true);
}

/// egui has begun the pass, and the app's code runs next. Says whether all
/// that came in for it is moves of the pointer (or nothing at all), so egui
/// asking for another frame can wait if this one changes nothing. Scrolling
/// goes on for several frames after the wheel has turned.
pub(crate) fn begun(input: &InputState) -> bool {
    BEGINNING.set(false);
    input
        .events
        .iter()
        .all(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_)))
        && input.raw_scroll_delta == egui::Vec2::ZERO
        && input.smooth_scroll_delta == egui::Vec2::ZERO
        && !input.any_touches()
}

/// When a repaint asked for with this `delay` is wanted.
///
/// egui takes a frame's time off every delay, so as not to be late. But a
/// frame that comes early finds nothing to do yet, and asks again for the
/// little that is left: every blink of the text cursor cost four frames, and
/// what was to move 30 times a second moved 60 times.
pub(crate) fn wanted(delay: Duration) -> Instant {
    /// `RawInput::predicted_dt`, which nothing here changes.
    const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);
    let taken_off = if delay.is_zero() { Duration::ZERO } else { FRAME };
    Instant::now() + delay + taken_off
}

/// A repaint was asked for, on any thread. True if egui did it by itself as
/// it began a pass, after `delay`: that is kept for [`another`] instead.
pub(crate) fn asked(delay: Duration) -> bool {
    let own = BEGINNING.get() && delay.is_zero();
    if own {
        ANOTHER.set(true);
    }
    own
}

/// Whether egui asked for another frame right away as it began the last pass.
pub(crate) fn another() -> bool {
    BEGINNING.set(false);
    ANOTHER.take()
}

/// Why a window's next frame is wanted.
pub(crate) struct Wake {
    /// When the app wants it, if it asked.
    pub app: Option<Instant>,

    /// When there is a new picture to show, and nothing else (see
    /// `App::pictures_due`).
    pub pictures: Option<Instant>,

    /// Something else than the pointer moving came in.
    pub input: bool,

    /// The pointer moved.
    pub moved: bool,

    /// When the last frame began.
    pub last: Instant,

    /// What the pointer touched in the last frame (see [`touched`]).
    pub touched: u64,

    /// The last frame run only for the pointer looked different although the
    /// pointer touched nothing new.
    pub follows: bool,
}

impl Default for Wake {
    /// A window's first frame is always wanted.
    fn default() -> Self {
        Self {
            app: None,
            pictures: None,
            input: true,
            moved: false,
            last: Instant::now(),
            touched: 0,
            follows: false,
        }
    }
}

impl Wake {
    /// The app wants a frame at this time, or sooner.
    pub fn at(&mut self, when: Instant) {
        self.app = Some(self.app.map_or(when, |at| at.min(when)));
    }

    /// Whether a frame now would be for nothing but the pointer's moves (or
    /// new pictures).
    pub fn for_pointer(&self, now: Instant) -> bool {
        !self.input && self.app.is_none_or(|at| now < at)
    }

    /// When a frame is wanted, whatever comes in.
    pub fn next(&self) -> Option<Instant> {
        let moved = self.moved.then_some(self.last + REST);
        [self.app, self.pictures, moved].into_iter().flatten().min()
    }
}

/// A wait that moves of the mouse don't end.
///
/// Windows wakes the window's thread for every one of them, and each wake
/// costs more than everything done about the move. Between two frames only
/// the last one counts, and Windows keeps just that one while nobody asks.
#[cfg(target_os = "windows")]
pub(crate) struct Quiet {
    timer: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
impl Quiet {
    pub fn new() -> Self {
        use windows_sys::Win32::System::Threading::{
            CreateWaitableTimerExW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
        };
        // (Zero before Windows 10 1803, which has no such timer: no quiet waits there.)
        let timer = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        Self { timer }
    }

    /// Waits until `until`, or until anything but a move of the mouse comes in.
    pub fn wait(&self, until: Instant) {
        use windows_sys::Win32::System::Threading::{SetWaitableTimer, INFINITE};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MsgWaitForMultipleObjectsEx, MWMO_INPUTAVAILABLE, QS_ALLINPUT, QS_MOUSEMOVE,
        };
        let left = until.saturating_duration_since(Instant::now());
        // In steps of 100 ns; negative means from now.
        let due = -((left.as_nanos() / 100) as i64);
        if self.timer == 0 || due == 0 {
            return;
        }
        unsafe {
            if SetWaitableTimer(self.timer, &due, 0, None, std::ptr::null(), 0) != 0 {
                MsgWaitForMultipleObjectsEx(
                    1,
                    &self.timer,
                    INFINITE,
                    QS_ALLINPUT & !QS_MOUSEMOVE,
                    MWMO_INPUTAVAILABLE,
                );
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
impl Drop for Quiet {
    fn drop(&mut self) {
        if self.timer != 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.timer) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2, Event, RawInput, Sense};

    fn frame(ctx: &Context, events: Vec<Event>, ui: impl FnMut(&Context)) {
        forget_watched();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, ui);
    }

    /// A button at 100..160, a watched strip at 200..260, bare text elsewhere.
    fn page(ctx: &Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            let across = |x: f32| Rect::from_min_size(pos2(x, 100.0), vec2(60.0, 20.0));
            ui.interact(across(100.0), egui::Id::new("button"), Sense::click());
            pointer_over(ui, across(200.0));
            ui.interact(across(300.0), egui::Id::new("label"), Sense::hover());
        });
    }

    #[test]
    fn only_what_reacts_counts() {
        let ctx = Context::default();
        frame(&ctx, vec![], page);
        frame(&ctx, vec![], page);
        let at = |x: f32, y: f32| touched(&ctx, ViewportId::ROOT, Some(pos2(x, y)));
        // Nothing there, and still nothing over a label.
        assert_eq!(at(20.0, 30.0), at(60.0, 200.0));
        assert_eq!(at(20.0, 30.0), at(330.0, 110.0));
        // Into the button, about inside it, and out again.
        assert_ne!(at(20.0, 30.0), at(120.0, 110.0));
        assert_eq!(at(120.0, 110.0), at(150.0, 115.0));
        // egui gives a click just beside it to the button.
        assert_ne!(at(20.0, 30.0), at(97.0, 110.0));
        // The watched strip.
        assert_ne!(at(20.0, 30.0), at(230.0, 110.0));
        assert_eq!(at(230.0, 110.0), at(240.0, 105.0));
    }

    #[test]
    fn on_the_line_between_two_rows_only_one_has_the_pointer() {
        let ctx = Context::default();
        for (y, row) in [(119.0, 100.0), (120.0, 120.0), (121.0, 120.0)] {
            let mut over = Vec::new();
            // (A layer is known from the frame after its first.)
            for _ in 0..2 {
                frame(&ctx, vec![Event::PointerMoved(pos2(50.0, y))], |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let rows = [100.0, 120.0].into_iter();
                        over = rows
                            .filter(|top| pointer_over(ui, Rect::from_min_size(pos2(20.0, *top), vec2(200.0, 20.0))))
                            .collect();
                    });
                });
            }
            assert_eq!(over, [row], "pointer at {y}");
        }
    }

    #[test]
    fn eguis_own_request_is_kept_apart() {
        let ctx = Context::default();
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        ctx.set_request_repaint_callback({
            let sent = sent.clone();
            move |info| {
                if !asked(info.delay) {
                    sent.lock().unwrap().push(info.delay);
                }
            }
        });
        // egui always wants a few frames at first.
        for _ in 0..4 {
            frame(&ctx, vec![], |_| {});
        }
        sent.lock().unwrap().clear();
        another();

        // (It asks as a pass begins or ends, not while the app's code runs.)
        let mut only_moves = None;
        beginning();
        frame(&ctx, vec![Event::PointerMoved(pos2(5.0, 5.0))], |ctx| {
            only_moves = Some(ctx.input(begun));
            beginning();
        });
        assert_eq!(only_moves, Some(true));
        assert!(another());
        assert!(sent.lock().unwrap().is_empty());

        // What the app asks for goes through.
        for _ in 0..3 {
            frame(&ctx, vec![], |_| {});
        }
        sent.lock().unwrap().clear();
        beginning();
        frame(&ctx, vec![], |ctx| {
            ctx.input(begun);
            ctx.request_repaint();
            beginning();
        });
        assert!(!another());
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_repaint_comes_no_sooner_than_asked_for() {
        let ctx = Context::default();
        let wanted_at = std::sync::Arc::new(std::sync::Mutex::new(None));
        ctx.set_request_repaint_callback({
            let wanted_at = wanted_at.clone();
            move |info| *wanted_at.lock().unwrap() = Some(wanted(info.delay))
        });
        for ms in [20, 33, 500] {
            for _ in 0..3 {
                frame(&ctx, vec![], |_| {});
            }
            let delay = Duration::from_millis(ms);
            let soonest = Instant::now() + delay;
            frame(&ctx, vec![], |ctx| ctx.request_repaint_after(delay));
            let at = wanted_at.lock().unwrap().take().unwrap();
            // (To the nanosecond, but for egui's rounding.)
            assert!(at + Duration::from_micros(1) >= soonest, "{ms} ms");
            assert!(at < soonest + Duration::from_secs(1), "{ms} ms");
        }
    }

    #[test]
    fn a_move_is_not_forgotten_over_new_pictures() {
        let start = Instant::now();
        let soon = |ms| Some(start + Duration::from_millis(ms));
        let mut wake = Wake {
            pictures: soon(20),
            input: false,
            last: start,
            ..Default::default()
        };
        assert_eq!(wake.next(), soon(20));
        assert!(wake.for_pointer(start + Duration::from_millis(20)));
        // The pictures shown, the next ones are due after the move is.
        wake.moved = true;
        wake.pictures = soon(60);
        assert_eq!(wake.next(), Some(start + REST));
        wake.at(start + Duration::from_millis(5));
        assert_eq!(wake.next(), soon(5));
        assert!(!wake.for_pointer(start + Duration::from_millis(5)));
    }

    #[test]
    fn a_click_or_the_wheel_is_more_than_a_move() {
        let ctx = Context::default();
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, -1.0),
            modifiers: Default::default(),
        };
        let only_moves = |events: Vec<Event>| {
            let mut only = None;
            frame(&ctx, events, |ctx| only = Some(ctx.input(begun)));
            only.unwrap()
        };
        assert!(only_moves(vec![Event::PointerMoved(pos2(1.0, 1.0))]));
        assert!(!only_moves(vec![wheel]));
        // The wheel's turn is spread over the next frames.
        assert!(!only_moves(vec![Event::PointerMoved(pos2(2.0, 1.0))]));
        assert!(!only_moves(vec![Event::PointerGone]));
    }
}
