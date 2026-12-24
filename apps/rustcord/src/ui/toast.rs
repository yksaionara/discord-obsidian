//! RustCord's toasts, drawn like Discord's own: its design system's Toast
//! (web modules 994484 for the toast, 435462 for the queue; CSS classes
//! `wrapper_O41c2-` and `container_W6gbBa`).
//!
//! One toast is on screen at a time, centred at the top of the window just
//! below the title bar (or below a page header that keeps toasts under it,
//! like the Friends page's); any more wait their turn. A toast comes in over
//! 300 ms, sliding down from above while it fades in (only the fade with
//! Reduced Motion on), stays for Settings → Accessibility's toast duration
//! (3 s by default), then leaves the same way while the next one waits
//! 400 ms before it comes in. Text is cut after two lines; hovering a cut
//! one shows all of it. A failure says why at the end of its text, so it may
//! take more lines, and stays longer for each.
//!
//! Reminders, bookmarks and scheduled messages don't toast: like Discord
//! (web module 113367), they say so in a notice under the title bar's Inbox
//! button, which pulses once.
//!
//! Nothing repaints while a toast or notice just sits there: the window wakes
//! for the next animation step or when it is due to go.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Color32, FontId, Galley, Order, Rect, Stroke};

use crate::app::RustCord;

/// What a toast says: Discord's toast variants.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    /// "default": the text alone.
    Message,
    /// "success": a green check before the text.
    Success,
    /// "critical": a red mark before the text.
    Failure,
}

/// Discord's toast module tokens (`modules.toast`).
const ANIMATION: Duration = Duration::from_millis(300);
const QUEUE_ENTER_DELAY: Duration = Duration::from_millis(400);
const MAX_WIDTH: f32 = 280.0;
const TEXT_LINES: usize = 2;
/// A failure's text may be this long, and each line past [`TEXT_LINES`]
/// gives it this much longer on screen.
const FAILURE_LINES: usize = 6;
const EXTRA_LINE_STAY: Duration = Duration::from_secs(2);
/// The toast's CSS: 12 px padding, 8 px between icon and text, an 18 px
/// ("sm") icon, body-md text (16 px, 1.25 line height), radius-md corners.
const PADDING: f32 = 12.0;
const GAP: f32 = 8.0;
const ICON: f32 = 18.0;
const FONT_SIZE: f32 = 16.0;
const LINE_HEIGHT: f32 = 20.0;
const RADIUS: f32 = 12.0;
/// Space between the top bar (or a page header) and the toast.
const OFFSET: f32 = 8.0;

/// Settings → Accessibility → toast duration (Discord's
/// TOAST_DURATION_DEFAULT_MS / _MIN_SECONDS / _MAX_SECONDS).
pub const DEFAULT_SECONDS: u32 = 3;
pub const MIN_SECONDS: u32 = 3;
pub const MAX_SECONDS: u32 = 20;

/// An Inbox notice stays 5 s; the Inbox button's `inbox-pulse` (scaled up
/// to 1.35 and back, ease-out) takes 600 ms.
const NOTICE_STAY: Duration = Duration::from_secs(5);
const PULSE: Duration = Duration::from_millis(600);
/// The notice comes in and goes like Discord's tooltips: from 95 % size and
/// transparent (only the fade with Reduced Motion on). Theirs is a stiff
/// spring; this is about as long.
const NOTICE_FADE: Duration = Duration::from_millis(150);
/// Discord's rich tooltip: 8 × 12 px padding, an 18 px icon in a 20 px box,
/// 8 px gap, body-sm text (14 px on 18 px lines), at most 272 px wide, 11 px
/// below its anchor (a line 4 px above the button's bottom, 4 px to the right),
/// a 16 × 7 caret whose middle is 16 px in from the right edge.
const NOTICE_PADDING: egui::Vec2 = vec2(12.0, 8.0);
const NOTICE_ASSET: f32 = 20.0;
const NOTICE_MAX_WIDTH: f32 = 272.0;
const NOTICE_SPACING: f32 = 11.0;

/// What an Inbox notice is about: Discord's `icon: "clock" | "bookmark"`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticeIcon {
    /// Reminders and scheduled messages.
    Clock,
    /// Bookmarks.
    Bookmark,
}

/// Discord's CircleCheckIcon and CircleErrorIcon (24 px view box), white so
/// a tint gives them their colour.
const CHECK_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#fff" fill-rule="evenodd" clip-rule="evenodd" d="M12 23a11 11 0 1 0 0-22 11 11 0 0 0 0 22Zm5.7-13.3a1 1 0 0 0-1.4-1.4L10 14.58l-2.3-2.3a1 1 0 0 0-1.4 1.42l3 3a1 1 0 0 0 1.4 0l7-7Z"/></svg>"##;
const ERROR_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#fff" fill-rule="evenodd" clip-rule="evenodd" d="M12 23a11 11 0 1 0 0-22 11 11 0 0 0 0 22Zm1.44-15.94L13.06 14a1.06 1.06 0 0 1-2.12 0l-.38-6.94a1 1 0 0 1 1-1.06h.88a1 1 0 0 1 1 1.06Zm-.19 10.69a1.25 1.25 0 1 1-2.5 0 1.25 1.25 0 0 1 2.5 0Z"/></svg>"##;

/// Discord's ClockIcon and BookmarkIcon, for Inbox notices.
const CLOCK_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#fff" fill-rule="evenodd" clip-rule="evenodd" d="M12 23a11 11 0 1 0 0-22 11 11 0 0 0 0 22Zm1-18a1 1 0 1 0-2 0v7c0 .27.1.52.3.7l3 3a1 1 0 0 0 1.4-1.4L13 11.58V5Z"/></svg>"##;
const BOOKMARK_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#fff" d="M4 5a3 3 0 0 1 3-3h10a3 3 0 0 1 3 3v16a1 1 0 0 1-1.67.74l-5.66-5.13a1 1 0 0 0-1.34 0l-5.66 5.13A1 1 0 0 1 4 20.99V5Z"/></svg>"##;

struct Toast {
    text: String,
    kind: ToastKind,
    /// Laid out when it first shows, for this many pixels per point.
    galley: Option<(Arc<Galley>, f32)>,
}

/// The toast on screen, or the one leaving it.
struct Shown {
    toast: Toast,
    /// When it took the screen (or started to leave it).
    since: Instant,
    /// Its time on screen counts from here (a repeat of it starts it again).
    timer: Instant,
    /// It followed another one: it waits [`QUEUE_ENTER_DELAY`] to come in.
    delayed: bool,
}

impl Toast {
    fn max_lines(&self) -> usize {
        if self.kind == ToastKind::Failure {
            FAILURE_LINES
        } else {
            TEXT_LINES
        }
    }

    /// How much longer than usual it stays (once it is laid out).
    fn extra_stay(&self) -> Duration {
        let lines = self.galley.as_ref().map_or(0, |(g, _)| g.rows.len());
        EXTRA_LINE_STAY * lines.saturating_sub(TEXT_LINES) as u32
    }
}

/// The Inbox notice on screen.
struct Notice {
    text: String,
    icon: NoticeIcon,
    since: Instant,
    galley: Option<(Arc<Galley>, f32)>,
}

/// RustCord's toasts: the one showing, the one leaving and those waiting,
/// and the Inbox notice.
#[derive(Default)]
pub struct Toasts {
    current: Option<Shown>,
    leaving: Option<Shown>,
    queue: VecDeque<Toast>,
    /// A page header that keeps toasts below it said where it ends this
    /// frame (Discord's `keepToastsBelow`).
    below: Option<f32>,
    notice: Option<Notice>,
    /// Where the title bar drew its Inbox button this frame.
    inbox: Option<Rect>,
}

impl Toasts {
    /// Show `text` once the toasts before it have had their turn. The same
    /// message again (a link copied twice) isn't queued twice: one on screen
    /// stays longer instead, like Discord's toasts that share a key.
    pub fn push(&mut self, text: String, kind: ToastKind) {
        // (Some come in English, from the backend.)
        let text = match crate::i18n::tr(&text) {
            same if same == text => text,
            translated => translated.to_string(),
        };
        let now = Instant::now();
        if let Some(c) = self.current.as_mut().filter(|c| c.toast.text == text && c.toast.kind == kind) {
            c.timer = now;
            return;
        }
        if self.queue.iter().any(|t| t.text == text && t.kind == kind) {
            return;
        }
        let toast = Toast { text, kind, galley: None };
        if self.current.is_none() {
            self.current = Some(Shown { toast, since: now, timer: now, delayed: false });
        } else {
            self.queue.push_back(toast);
        }
    }

    /// Whether `text` is on screen or waiting.
    pub fn contains(&self, text: &str) -> bool {
        self.current.iter().map(|c| &c.toast).chain(&self.queue).any(|t| t.text == text)
    }

    /// Keep toasts below `bottom` (a page header's bottom edge) this frame.
    pub fn keep_below(&mut self, bottom: f32) {
        self.below = Some(bottom);
    }

    /// The title bar's Inbox button is at `button` this frame: an Inbox
    /// notice hangs from it. Returns how much bigger to draw its icon while
    /// it pulses for a new notice (1 when it doesn't).
    pub fn inbox_button(&mut self, button: Rect) -> f32 {
        self.inbox = Some(button);
        let Some(n) = self.notice.as_ref().filter(|_| !super::REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed)) else { return 1.0 };
        let p = n.since.elapsed().as_secs_f32() / PULSE.as_secs_f32();
        if p >= 1.0 {
            return 1.0;
        }
        // Keyframes 1 → 1.35 (at 35 %) → 1, eased out as a whole; in steps
        // of 5 %, so the font atlas holds a few sizes of the icon, not one
        // per frame.
        let p = 1.0 - (1.0 - p).powi(2);
        let grow = 1.0 + 0.35 * if p < 0.35 { p / 0.35 } else { (1.0 - p) / 0.65 };
        (grow * 20.0).round() / 20.0
    }
}

impl RustCord {
    /// A toast with the text alone: news that isn't a success or a failure.
    pub fn toast_message(&mut self, text: impl Into<String>) {
        self.toasts.push(text.into(), ToastKind::Message);
    }

    /// A success toast (green check).
    pub fn toast_success(&mut self, text: impl Into<String>) {
        self.toasts.push(text.into(), ToastKind::Success);
    }

    /// A failure toast (red mark). Failures are also logged: a toast is gone
    /// after a few seconds.
    pub fn toast_failure(&mut self, text: impl Into<String>) {
        let text = text.into();
        log::warn!("toast: {text}");
        self.toasts.push(text, ToastKind::Failure);
    }

    /// An Inbox notice (Discord's for reminders, bookmarks and scheduled
    /// messages): it takes the place of one already showing.
    pub fn inbox_notice(&mut self, text: impl Into<String>, icon: NoticeIcon) {
        self.toasts.notice = Some(Notice { text: text.into(), icon, since: Instant::now(), galley: None });
    }

    pub fn toasts_ui(&mut self, ctx: &egui::Context) {
        self.notice_ui(ctx);
        let below = self.toasts.below.take();
        let stay = Duration::from_secs(self.prefs.toast_seconds.clamp(MIN_SECONDS, MAX_SECONDS).into());
        let now = Instant::now();
        let toasts = &mut self.toasts;
        // The one on screen has had its time: it leaves, and the next one
        // waiting (if any) takes its place.
        if toasts.current.as_ref().is_some_and(|c| now >= c.timer + stay + c.toast.extra_stay()) {
            let mut gone = toasts.current.take().expect("checked above");
            gone.since = now;
            toasts.leaving = Some(gone);
            toasts.current = toasts.queue.pop_front().map(|toast| Shown { toast, since: now, timer: now, delayed: true });
        }
        if toasts.leaving.as_ref().is_some_and(|l| now >= l.since + ANIMATION) {
            toasts.leaving = None;
        }
        if toasts.current.is_none() && toasts.leaving.is_none() {
            return;
        }
        let t = &self.theme;
        let top = below.unwrap_or_else(|| ctx.screen_rect().top() + super::TITLE_BAR) + OFFSET;
        let slide = !super::REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed);
        let ppp = ctx.pixels_per_point();
        let mut animating = false;
        if let Some(l) = toasts.leaving.as_mut() {
            let p = (now - l.since).as_secs_f32() / ANIMATION.as_secs_f32();
            paint(ctx, t, &mut l.toast, top, 1.0 - p, slide, ppp, "toast_leaving");
            animating = true;
        }
        if let Some(c) = toasts.current.as_mut() {
            let start = if c.delayed { c.since + QUEUE_ENTER_DELAY } else { c.since };
            let p = now.saturating_duration_since(start).as_secs_f32() / ANIMATION.as_secs_f32();
            animating |= p < 1.0;
            paint(ctx, t, &mut c.toast, top, p.min(1.0), slide, ppp, "toast");
            if !animating {
                ctx.request_repaint_after((c.timer + stay + c.toast.extra_stay()).saturating_duration_since(now));
            }
        }
        if animating {
            ctx.request_repaint();
        }
    }
}

impl RustCord {
    fn notice_ui(&mut self, ctx: &egui::Context) {
        let inbox = self.toasts.inbox.take();
        let Some(n) = self.toasts.notice.as_mut() else { return };
        let age = n.since.elapsed();
        if age >= NOTICE_STAY + NOTICE_FADE {
            self.toasts.notice = None;
            return;
        }
        // No Inbox button on screen (a page without the title bar's tools):
        // a toast says it instead.
        let Some(button) = inbox else {
            let text = std::mem::take(&mut n.text);
            self.toasts.notice = None;
            self.toast_success(text);
            return;
        };
        let shown = if age < NOTICE_FADE {
            age.as_secs_f32() / NOTICE_FADE.as_secs_f32()
        } else {
            (NOTICE_STAY + NOTICE_FADE).saturating_sub(age).as_secs_f32().min(NOTICE_FADE.as_secs_f32()) / NOTICE_FADE.as_secs_f32()
        };
        // (Discord's tooltip spring overshoots a little; an ease-out is close.)
        let shown = 1.0 - (1.0 - shown.clamp(0.0, 1.0)).powi(3);
        paint_notice(ctx, &self.theme, n, button, shown);
        if age < PULSE.max(NOTICE_FADE) || age >= NOTICE_STAY {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(NOTICE_STAY - age);
        }
    }
}

/// The Inbox notice under `button`, `shown` of the way in.
fn paint_notice(ctx: &egui::Context, t: &crate::style::Theme, n: &mut Notice, button: Rect, shown: f32) {
    let ppp = ctx.pixels_per_point();
    let room = NOTICE_MAX_WIDTH - 2.0 * NOTICE_PADDING.x - NOTICE_ASSET - GAP;
    let galley = match &n.galley {
        Some((g, at)) if *at == ppp => g.clone(),
        _ => {
            let mut job = egui::text::LayoutJob::single_section(
                n.text.clone(),
                egui::TextFormat { font_id: FontId::proportional(14.0), color: t.text_normal, line_height: Some(18.0), ..Default::default() },
            );
            job.wrap.max_width = room;
            let g = ctx.fonts(|f| f.layout_job(job));
            n.galley = Some((g.clone(), ppp));
            g
        }
    };
    let size = vec2(2.0 * NOTICE_PADDING.x + NOTICE_ASSET + GAP + galley.size().x, 2.0 * NOTICE_PADDING.y + galley.size().y.max(NOTICE_ASSET));
    // Right-aligned with the anchor, which sits 4 px right of the button.
    let right = (button.right() + 4.0).min(ctx.screen_rect().right() - 4.0);
    let top = button.bottom() - 3.0 + NOTICE_SPACING;
    let full = Rect::from_min_size(pos2(right - size.x, top), size);
    // Grows from its top middle, from 95 %, unless motion is reduced.
    let scale = if super::REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed) { 1.0 } else { 0.95 + 0.05 * shown };
    let rect = Rect::from_min_size(pos2(full.center().x - size.x * scale / 2.0, top), size * scale);
    let fade = |c: Color32| c.gamma_multiply(shown);
    let p = ctx.layer_painter(egui::LayerId::new(Order::Tooltip, egui::Id::new("inbox_notice")));
    let mut shadow = t.toast.shadow;
    shadow.color = fade(shadow.color);
    p.add(shadow.as_shape(rect, 8.0));
    p.rect(rect, 8.0, fade(t.surface_high), Stroke::NONE);
    p.rect_stroke(rect.shrink(0.5), 7.5, Stroke::new(1.0_f32, fade(t.border_subtle)));
    // The caret, pointing up at the button, over the top edge.
    let cx = rect.right() - 16.0 * scale;
    let caret = vec![pos2(cx - 8.0, rect.top() + 1.0), pos2(cx, rect.top() - 7.0), pos2(cx + 8.0, rect.top() + 1.0)];
    p.add(egui::Shape::convex_polygon(caret, fade(t.surface_high), Stroke::NONE));
    for side in [-8.0, 8.0] {
        p.line_segment([pos2(cx + side, rect.top() + 0.5), pos2(cx, rect.top() - 7.5)], Stroke::new(1.0_f32, fade(t.border_subtle)));
    }
    // (While it grows, its contents are kept inside it.)
    let p = p.with_clip_rect(rect);
    let (uri, svg) = match n.icon {
        NoticeIcon::Clock => ("bytes://inbox-notice-clock.svg", CLOCK_SVG),
        NoticeIcon::Bookmark => ("bytes://inbox-notice-bookmark.svg", BOOKMARK_SVG),
    };
    let asset = Rect::from_min_size(pos2(rect.left() + NOTICE_PADDING.x, rect.center().y - NOTICE_ASSET / 2.0), vec2(NOTICE_ASSET, NOTICE_ASSET));
    let at = Rect::from_center_size(asset.center(), vec2(ICON, ICON));
    if let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::from_bytes(uri, svg.as_bytes()).load_for_size(ctx, at.size()) {
        p.image(texture.id, at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), fade(t.toast.status_positive));
    }
    let text_at = pos2(asset.right() + GAP, rect.center().y - galley.size().y / 2.0);
    p.galley_with_override_text_color(text_at, galley, fade(t.text_normal));
}

/// One toast, `shown` of the way in (0 off screen, 1 in place).
#[allow(clippy::too_many_arguments)]
fn paint(ctx: &egui::Context, t: &crate::style::Theme, toast: &mut Toast, top: f32, shown: f32, slide: bool, ppp: f32, id: &'static str) {
    let shown = shown.clamp(0.0, 1.0);
    let icon = match toast.kind {
        ToastKind::Message => None,
        ToastKind::Success => Some(("bytes://toast-success.svg", CHECK_SVG, t.toast.positive)),
        ToastKind::Failure => Some(("bytes://toast-failure.svg", ERROR_SVG, t.toast.critical)),
    };
    let room = MAX_WIDTH - 2.0 * PADDING - if icon.is_some() { ICON + GAP } else { 0.0 };
    let galley = match &toast.galley {
        Some((g, at)) if *at == ppp => g.clone(),
        _ => {
            let mut job = egui::text::LayoutJob::single_section(
                toast.text.clone(),
                egui::TextFormat { font_id: FontId::proportional(FONT_SIZE), color: t.header_primary, line_height: Some(LINE_HEIGHT), ..Default::default() },
            );
            job.wrap = egui::text::TextWrapping { max_width: room, max_rows: toast.max_lines(), break_anywhere: false, overflow_character: Some('…') };
            let g = ctx.fonts(|f| f.layout_job(job));
            toast.galley = Some((g.clone(), ppp));
            g
        }
    };
    let text_size = galley.size();
    let inner = vec2(text_size.x + if icon.is_some() { ICON + GAP } else { 0.0 }, text_size.y.max(if icon.is_some() { ICON } else { 0.0 }));
    let size = inner + vec2(2.0 * PADDING, 2.0 * PADDING);
    let screen = ctx.screen_rect();
    // CSS: `translateY(-100%)` of the toast's own height while out of place.
    let lift = if slide { (1.0 - shown) * size.y } else { 0.0 };
    let rect = Rect::from_min_size(pos2((screen.center().x - size.x / 2.0).round(), top - lift), size);
    let fade = |c: Color32| c.gamma_multiply(shown);
    let (fill, border) = match toast.kind {
        ToastKind::Message => (t.toast.surface, t.toast.border),
        ToastKind::Success => (t.bg_secondary_alt.lerp_to_gamma(t.toast.positive_tint, t.toast.tint_alpha), t.toast.positive_border),
        ToastKind::Failure => (t.bg_secondary_alt.lerp_to_gamma(t.toast.critical_tint, t.toast.tint_alpha), t.toast.critical_border),
    };
    let layer = egui::LayerId::new(Order::Tooltip, egui::Id::new(id));
    let p = ctx.layer_painter(layer);
    let mut shadow = t.toast.shadow;
    shadow.color = fade(shadow.color);
    p.add(shadow.as_shape(rect, RADIUS));
    p.rect(rect, RADIUS, fade(fill), Stroke::new(1.0_f32, fade(border)));
    let mut x = rect.left() + PADDING;
    if let Some((uri, svg, color)) = icon {
        let at = Rect::from_min_size(pos2(x, rect.center().y - ICON / 2.0), vec2(ICON, ICON));
        let image = egui::Image::from_bytes(uri, svg.as_bytes()).fit_to_exact_size(at.size());
        if let Ok(egui::load::TexturePoll::Ready { texture }) = image.load_for_size(ctx, at.size()) {
            p.image(texture.id, at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), fade(color));
        }
        x += ICON + GAP;
    }
    p.galley_with_override_text_color(pos2(x, rect.center().y - text_size.y / 2.0), galley.clone(), fade(t.header_primary));
    // Like Discord's, the toast lets the pointer through to what's under it;
    // a cut one shows the rest of its text while the pointer is over it.
    if galley.elided && shown >= 1.0 && ctx.input(|i| i.pointer.hover_pos()).is_some_and(|at| rect.contains(at)) {
        egui::show_tooltip_text(ctx, layer, egui::Id::new(id).with("full"), toast.text.as_str());
    }
}
