//! "What's New": what changed, once, the first time a new version runs.
//!
//! Discord's change log window (read from its web client's code, 2026-12-24):
//! 480 px wide, the date under the title, a picture, then upper-case headings
//! in the colour of their kind with a line after them, over 16/20 text. Discord
//! has its social links at the bottom; here it's a link to the release notes
//! and a button. As in Discord it waits for other windows to close, and a first
//! install doesn't get one. What it says is in `release_notes.rs`.

use super::button::{modal_head, Button, Size};
use super::guild_pages::modal_frame_on;
use crate::app::{RustCord, Screen};
use crate::i18n::tr;
use crate::release_notes::{Kind, ReleaseNotes, NOTES};
use crate::style::{bold_font, Theme};
use eframe::egui::{self, pos2, text::LayoutJob, vec2, Color32, CursorIcon, FontId, Key, Rect, Sense, TextFormat, Ui};

/// The version running now.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The window inside its 1 px edge, its padding, and how tall it gets at most:
/// what doesn't fit is scrolled to. (Discord's goes to 800.)
const W: f32 = 478.0;
const PAD: f32 = 24.0;
const MAX_H: f32 = 780.0;
/// The title and date above the scrolling part, and the buttons under it.
const HEAD_H: f32 = 100.0;
const FOOT_H: f32 = 88.0;
const BANNER_H: f32 = 132.0;

/// What the window should do about `NOTES`, given the version whose change
/// log this install saw last (empty: none yet).
#[derive(Debug, PartialEq)]
enum Due {
    /// Nothing: seen, or an older version than one already seen.
    Nothing,
    /// Not shown, and never will be: turned off, or nothing was written.
    Skip,
    Show,
}

fn due(seen: &str, running: &str, notes: &str, wanted: bool) -> Due {
    if seen == running || (!seen.is_empty() && !crate::updater::newer(running, seen)) {
        Due::Nothing
    } else if !wanted || notes != running {
        Due::Skip
    } else {
        Due::Show
    }
}

/// "0.4.58 Beta 1" for 0.4.58-beta.1.
fn spoken(version: &str) -> String {
    version.replace("-beta.", " Beta ")
}

impl RustCord {
    /// The window, while it's up or due.
    pub(super) fn whats_new_ui(&mut self, ctx: &egui::Context) {
        if !self.whats_new {
            // (From the next frame on: the Esc that closed another window in
            // this one isn't for it.)
            if self.whats_new_due(ctx) {
                ctx.request_repaint();
            }
            return;
        }
        let t = self.theme.clone();
        if show(ctx, &t, &NOTES) {
            self.whats_new = false;
            self.whats_new_seen();
        }
    }

    fn whats_new_due(&mut self, ctx: &egui::Context) -> bool {
        if self.demo || self.prefs.whats_new_seen == VERSION {
            return false;
        }
        match due(&self.prefs.whats_new_seen, VERSION, NOTES.version, self.prefs.show_whats_new) {
            Due::Nothing => {}
            Due::Skip => self.whats_new_seen(),
            // Once you're in and nothing else is open.
            Due::Show => {
                self.whats_new = self.screen == Screen::Main
                    && self.store.me.is_some()
                    && !self.settings_open
                    && !self.christmas
                    && !self.new_year.up()
                    && !self.update_confirm
                    && ctx.input(|i| i.focused);
            }
        }
        self.whats_new
    }

    fn whats_new_seen(&mut self) {
        let seen = &self.prefs.whats_new_seen;
        // (Settings shows an older version's too.)
        if seen.is_empty() || crate::updater::newer(VERSION, seen) {
            self.prefs.whats_new_seen = VERSION.into();
            self.save_prefs();
        }
    }
}

/// Draw it; true once it was closed: its button, ✕, Esc, Enter or a click
/// beside it.
fn show(ctx: &egui::Context, t: &Theme, notes: &ReleaseNotes) -> bool {
    const ID: &str = "whats_new";
    let mut close = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
    let (year, month, day) = notes.date;
    let date = chrono::NaiveDate::from_ymd_opt(year, month, day).and_then(|d| d.and_hms_opt(12, 0, 0)).map(|d| crate::dates::format(&d, crate::dates::Format::LongDate));
    // (Smaller in a small window.)
    let screen = ctx.screen_rect();
    let width = W.min(screen.width() - 16.0);
    let tallest = (screen.height() - 32.0).min(MAX_H) - HEAD_H - FOOT_H;
    let ok_id = egui::Id::new((ID, "ok"));
    // (Above Settings, which opens it.)
    close |= modal_frame_on(ctx, t, ID, egui::Order::Tooltip, width, |ui| {
        close |= modal_head(ui, t, ID, width, tr("What's New"), date.as_deref());
        ui.add_space(24.0);
        // (Its scroll bar is always there: it says that there is more.)
        ui.spacing_mut().scroll = egui::style::ScrollStyle { dormant_handle_opacity: 0.45, ..super::scroll::thin_bar() };
        let body = super::scroll::vertical().max_height(tallest.max(60.0)).show(ui, |ui| {
            egui::Frame::none().inner_margin(egui::Margin::symmetric(PAD, 0.0)).show(ui, |ui| {
                ui.set_width(width - 2.0 * PAD);
                banner(ui, notes.version);
                for section in notes.sections {
                    ui.add_space(24.0);
                    heading(ui, t, section.kind);
                    for (what, about) in section.changes {
                        ui.add_space(8.0);
                        change(ui, t, tr(what), &with_keys(if about.is_empty() { about } else { tr(about) }, super::shortcuts::MAC));
                    }
                }
                ui.add_space(4.0);
            });
        });
        // Discord's line over a body that scrolls, and one under it while more follows.
        let (seen, rest) = (body.inner_rect, body.content_size.y - body.inner_rect.height());
        if rest > 0.5 {
            let line = egui::Stroke::new(1.0_f32, t.border_subtle);
            ui.painter().hline(seen.x_range(), seen.top() - 0.5, line);
            if body.state.offset.y < rest - 0.5 {
                ui.painter().hline(seen.x_range(), seen.bottom() + 0.5, line);
            }
        }
        let (foot, _) = ui.allocate_exact_size(vec2(width, FOOT_H), Sense::hover());
        let button = Button::primary("Got it").size(Size::Md);
        let ok = Rect::from_min_size(pos2(foot.right() - PAD - button.measure(ui), foot.top() + 24.0), vec2(button.measure(ui), 40.0));
        close |= button.show_at(ui, t, ok, ok_id).clicked();
        if link(ui, t, tr("See all changes"), pos2(foot.left() + PAD, ok.center().y)) {
            ui.ctx().open_url(egui::OpenUrl::new_tab(crate::updater::release_page(notes.version)));
        }
    });
    // (The button holds the keyboard focus, so Enter presses it.)
    ctx.memory_mut(|m| if close { m.surrender_focus(ok_id) } else { m.request_focus(ok_id) });
    close
}

/// RustCord's orange, its icon's.
const ORANGE: Color32 = Color32::from_rgb(0xF7, 0x4C, 0x00);

/// The picture: RustCord's icon and the version on black, with orange lines.
fn banner(ui: &mut Ui, version: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), BANNER_H), Sense::hover());
    let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    p.rect_filled(r, 8.0, Color32::BLACK);
    // Two rings, running off the corners.
    for (at, radius) in [(r.left_bottom() + vec2(10.0, 6.0), 64.0), (r.right_top() + vec2(-4.0, -4.0), 84.0)] {
        p.circle_stroke(at, radius, egui::Stroke::new(24.0_f32, ORANGE));
    }
    // (A beta's longer version has to stay clear of them.)
    let size = if version.contains("-beta.") { 32.0 } else { 36.0 };
    let text = p.layout_no_wrap(spoken(version), bold_font(size), Color32::WHITE);
    let icon = 64.0;
    let left = r.center().x - (icon + 16.0 + text.size().x) / 2.0;
    egui::Image::new(super::badges::rustcord_icon()).rounding(14.0).paint_at(ui, Rect::from_min_size(pos2(left, r.center().y - icon / 2.0), vec2(icon, icon)));
    ui.painter().galley(pos2(left + icon + 16.0, r.center().y - text.size().y / 2.0), text, Color32::WHITE);
}

/// Discord's section heading: upper case, in its kind's colour, with a line
/// of it to the right edge.
fn heading(ui: &mut Ui, t: &Theme, kind: Kind) {
    let (label, color) = match kind {
        Kind::New => (tr("New"), t.toast.positive),
        Kind::Improved => (tr("Improved"), t.brand_shade(t.controls.brand_text)),
        Kind::Fixed => (tr("Fixed"), t.controls.critical_text),
    };
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    let text = ui.painter().layout_no_wrap(label.to_uppercase(), bold_font(16.0), color);
    let line = r.left() + text.size().x + 4.0;
    ui.painter().galley(pos2(r.left(), r.center().y - text.size().y / 2.0), text, color);
    ui.painter().rect_filled(Rect::from_min_max(pos2(line, r.center().y - 0.5), pos2(r.right(), r.center().y + 0.5)), 0.0, color.gamma_multiply(0.6));
}

/// A change's text with the keys this system has: Ctrl ("Strg" in German) is
/// ⌘ on a Mac.
fn with_keys(about: &str, mac: bool) -> std::borrow::Cow<'_, str> {
    if mac && about.contains(" + ") {
        return about.replace("Ctrl + ", "⌘ + ").replace("Strg + ", "⌘ + ").into();
    }
    about.into()
}

/// One change, as an item of Discord's list: a disc, then the text 20 px in.
fn change(ui: &mut Ui, t: &Theme, what: &str, about: &str) {
    const INDENT: f32 = 20.0;
    let mut job = LayoutJob::default();
    let format = |font_id: FontId| TextFormat { font_id, color: t.text_normal, line_height: Some(20.0), ..Default::default() };
    job.append(what, 0.0, format(bold_font(16.0)));
    if !about.is_empty() {
        job.append(&format!(" {about}"), 0.0, format(FontId::proportional(16.0)));
    }
    job.wrap.max_width = ui.available_width() - INDENT;
    let text = ui.fonts(|f| f.layout_job(job));
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), text.size().y), Sense::hover());
    super::a11y(&response, egui::WidgetType::Label, text.text());
    ui.painter().circle_filled(pos2(r.left() + 8.0, r.top() + 10.0), 2.5, t.text_normal);
    ui.painter().galley(pos2(r.left() + INDENT, r.top()), text, t.text_normal);
}

/// A link with its left end at `at`; true when clicked.
fn link(ui: &mut Ui, t: &Theme, label: &str, at: egui::Pos2) -> bool {
    let text = ui.painter().layout_no_wrap(label.to_owned(), FontId::proportional(14.0), t.text_link);
    let r = Rect::from_min_size(pos2(at.x, at.y - text.size().y / 2.0), text.size());
    let response = ui.interact(r.expand2(vec2(0.0, 6.0)), ui.id().with("whats_new_link"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    super::a11y(&response, egui::WidgetType::Link, label);
    if response.hovered() {
        ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0_f32, t.text_link));
    }
    ui.painter().galley(r.min, text, t.text_link);
    response.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_once_per_new_version() {
        // The first version with a change log, and any newer one.
        assert_eq!(due("", "0.4.58", "0.4.58", true), Due::Show);
        assert_eq!(due("0.4.57", "0.4.58-beta.1", "0.4.58-beta.1", true), Due::Show);
        assert_eq!(due("0.4.58-beta.1", "0.4.58", "0.4.58", true), Due::Show);
        // Seen, or an older version put back.
        assert_eq!(due("0.4.58", "0.4.58", "0.4.58", true), Due::Nothing);
        assert_eq!(due("0.4.58", "0.4.57", "0.4.57", true), Due::Nothing);
        // Turned off, or another version's notes.
        assert_eq!(due("0.4.57", "0.4.58", "0.4.58", false), Due::Skip);
        assert_eq!(due("0.4.57", "0.4.58", "0.4.57", true), Due::Skip);
    }

    #[test]
    fn a_mac_reads_its_own_keys() {
        assert_eq!(with_keys("Ctrl + Shift + P finds any setting.", true), "⌘ + Shift + P finds any setting.");
        assert_eq!(with_keys("Strg + Shift + P findet jede Einstellung.", true), "⌘ + Shift + P findet jede Einstellung.");
        assert_eq!(with_keys("Ctrl + Shift + P finds any setting.", false), "Ctrl + Shift + P finds any setting.");
    }

    #[test]
    fn betas_are_spelled_out() {
        assert_eq!(spoken("0.4.58"), "0.4.58");
        assert_eq!(spoken("0.4.58-beta.1"), "0.4.58 Beta 1");
    }
}
