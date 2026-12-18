//! The VoiceMessages plugin in the message box: the microphone button (right of the other
//! buttons, a little apart from them) and, while it is held, the recording strip in place
//! of the text: a pulsing red dot, the time, the live waveform and what letting go does.
//! What the hold means lives in `crate::voice_message`.

use crate::app::RustCord;
use crate::i18n::tr;
use crate::style::{icon, Theme};
use crate::voice_message::TAP_HINT;
use discord::model::Id;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Rect, Sense, Stroke, Ui};
use std::collections::VecDeque;

/// Room between the microphone and the button before it, beyond the usual 8 px.
const GAP: f32 = 12.0;
/// What the microphone button takes in the row: the gap before it and the button.
pub const ROOM: f32 = 8.0 + GAP + 32.0;

/// Discord's recording waveform (web, 2026-12): a bar every 48 ms, 2 px wide every 6 px,
/// 2 to 24 px tall, each eased 45 % of the way to the latest loudness.
const STEP_SECS: f64 = 0.048;
const BAR_PITCH: f32 = 6.0;
const BAR_WIDTH: f32 = 2.0;
const BAR_MAX: f32 = 24.0;
const EASE: f32 = 0.45;
/// Bars kept: enough for a wide window.
const BARS: usize = 400;
/// Discord's recorder blinks the time near its limit: every 500 ms from 1,169.5 s, every
/// 250 ms from 1,184.5 s (web module 518950).
const APPROACHING_SECS: f32 = 1169.5;
const IMMINENT_SECS: f32 = 1184.5;

/// The recording strip's moving waveform.
#[derive(Default)]
pub struct Strip {
    bars: VecDeque<f32>,
    level: f32,
    /// When the newest bar was added (egui's clock).
    last: Option<f64>,
}

impl Strip {
    /// Catch up to `now`, adding a bar per 48 ms towards `loudness` (0 to 1). Returns how
    /// far (0 to 1) the next bar is, for the smooth scroll.
    pub fn advance(&mut self, now: f64, loudness: f32) -> f32 {
        let last = *self.last.get_or_insert(now);
        let steps = ((now - last) / STEP_SECS).floor();
        // (A long pause, a window that was hidden: a screenful at most.)
        for _ in 0..(steps as usize).min(BARS) {
            self.level += (loudness - self.level) * EASE;
            if self.bars.len() == BARS {
                self.bars.pop_front();
            }
            self.bars.push_back(self.level);
        }
        let last = last + steps * STEP_SECS;
        self.last = Some(last);
        ((now - last) / STEP_SECS).clamp(0.0, 1.0) as f32
    }
}

/// "1:05" (Discord's recording time).
fn clock(secs: f32) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Whether the time shows at the moment (it blinks near Discord's limit).
fn time_lit(secs: f32, now: f64) -> bool {
    let period = if secs >= IMMINENT_SECS {
        0.25
    } else if secs >= APPROACHING_SECS {
        0.5
    } else {
        return true;
    };
    ((now / period) as u64).is_multiple_of(2)
}

impl RustCord {
    /// The microphone button, after the message box's other buttons. Pressing it starts
    /// a recording; letting go is followed in `voice_message_frame`.
    pub(super) fn voice_message_button(&mut self, ui: &mut Ui, ch: Id) {
        let t = self.theme.clone();
        ui.add_space(8.0 + GAP);
        let (r, b) = ui.allocate_exact_size(vec2(32.0, 56.0), Sense::click());
        let hold = self.voice_messages.hold.as_ref().filter(|h| h.channel == ch);
        let icon_rect = Rect::from_center_size(r.center(), vec2(20.0, 20.0));
        match hold.map(|h| h.gesture.cancelling) {
            // Recording: Discord's red, a white microphone on it.
            Some(cancelling) => {
                let disc = if cancelling { t.interactive_normal } else { t.danger };
                ui.painter().circle_filled(r.center(), 16.0, disc);
                super::paint_icon(ui.painter(), icon_rect, icon::MIC, Color32::WHITE);
            }
            None => {
                let c = if b.hovered() { t.interactive_hover } else { t.interactive_normal };
                super::paint_icon(ui.painter(), icon_rect, icon::MIC, c);
            }
        }
        let busy = self.voice_messages.hold.is_some() || self.voice_messages.finishing.is_some();
        let b = b.on_hover_cursor(CursorIcon::PointingHand);
        let b = if busy { b } else { b.on_hover_text(tr("Hold to record")) };
        if !busy && b.hovered() && ui.input(|i| i.pointer.primary_pressed()) {
            self.start_voice_message(ui.ctx(), ch, r.center());
        }
        // A tap too short to keep: Discord's "Hold to record" over the button for a moment.
        if let Some((c, at)) = self.voice_messages.tap_hint {
            let left = TAP_HINT.saturating_sub(at.elapsed());
            if c != ch || left.is_zero() || self.voice_messages.hold.is_some() {
                self.voice_messages.tap_hint = None;
            } else {
                tap_hint(ui, r, &t);
                ui.ctx().request_repaint_after(left);
            }
        }
    }

    /// The recording strip over the message box's text (`area`: where the text and its
    /// margins are, 56 px tall for one line).
    pub(super) fn voice_message_strip(&mut self, ui: &Ui, area: Rect) {
        let t = self.theme.clone();
        let Some(hold) = self.voice_messages.hold.as_mut() else { return };
        let now = ui.input(|i| i.time);
        let secs = hold.recorder.length().as_secs_f32();
        let full = hold.recorder.status() == voice::VoiceMessageStatus::Full;
        let (_, loudness) = hold.recorder.loudness();
        let scroll = hold.strip.advance(now, f32::from(loudness) / 255.0);
        let cancelling = hold.gesture.cancelling;
        let row = Rect::from_center_size(area.center(), vec2(area.width(), 56.0));
        let p = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
        let mid = row.center().y;

        // A red dot that breathes, as recording dots do.
        let pulse = 0.55 + 0.45 * ((now * std::f64::consts::TAU / 1.4).cos() as f32 * 0.5 + 0.5);
        let dot = pos2(row.left() + 12.0, mid);
        p.circle_filled(dot, 5.0, t.danger.gamma_multiply(pulse));
        // The time, in steady digits (it blinks near the limit).
        let font = FontId::proportional(16.0);
        let digit = ui.fonts(|f| f.glyph_width(&font, '0'));
        let mut x = dot.x + 13.0;
        for c in clock(secs).chars() {
            let w = if c.is_ascii_digit() { digit } else { ui.fonts(|f| f.glyph_width(&font, c)) };
            if time_lit(secs, now) {
                let colour = if full { t.danger } else { t.text_normal };
                p.text(pos2(x + w / 2.0, mid), Align2::CENTER_CENTER, c, font.clone(), colour);
            }
            x += w;
        }

        // What letting go does, on the right: in full where the waveform keeps some room,
        // else only Discord's part, else (a very narrow box) nothing.
        let hint_font = FontId::proportional(14.0);
        let hint_colour = if cancelling { t.danger } else { t.text_muted };
        let room = (row.right() - 8.0 - (x + 16.0)).max(0.0);
        let short = tr(hold.gesture.hint(full));
        let long = (!cancelling && !full).then(|| format!("{short} · {}", tr("Drag away or press Esc to cancel")));
        let layout = |text: String| ui.fonts(|f| f.layout_no_wrap(text, hint_font.clone(), hint_colour));
        let galley = long.map(layout).filter(|g| g.size().x + 16.0 + 60.0 <= room).or_else(|| Some(layout(short.to_string())).filter(|g| g.size().x <= room));
        let wave_right = match galley {
            Some(g) => {
                let left = row.right() - 8.0 - g.size().x;
                p.galley(pos2(left, mid - g.size().y / 2.0), g, hint_colour);
                left - 16.0
            }
            None => row.right() - 8.0,
        };

        // The waveform between them, newest on the right, scrolling left.
        let wave = Rect::from_min_max(pos2(x + 16.0, row.top()), pos2(wave_right.max(x + 16.0), row.bottom()));
        if wave.width() > BAR_PITCH {
            let wp = p.with_clip_rect(wave.intersect(p.clip_rect()));
            let colour = if cancelling { t.text_muted } else { t.interactive_active };
            let mut right = wave.right() - scroll * BAR_PITCH;
            for &v in hold.strip.bars.iter().rev() {
                if right < wave.left() {
                    break;
                }
                let h = v.clamp(0.0, 1.0) * (BAR_MAX - 2.0) + 2.0;
                let bar = Rect::from_center_size(pos2(right - BAR_WIDTH / 2.0, mid), vec2(BAR_WIDTH, h));
                wp.rect_filled(bar, 1.0, colour);
                right -= BAR_PITCH;
            }
        }
        // A line under the strip while letting go would cancel.
        if cancelling {
            p.hline(row.left() + 4.0..=row.right() - 4.0, row.bottom() - 6.0, Stroke::new(1.0_f32, t.danger.gamma_multiply(0.5)));
        }
    }
}

/// "Hold to record" over the microphone button, styled like its hover text.
fn tap_hint(ui: &Ui, button: Rect, t: &Theme) {
    egui::Area::new(egui::Id::new("voice_message_tap_hint"))
        .order(egui::Order::Tooltip)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(pos2(button.center().x, button.top() + 8.0))
        .constrain(true)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.label(egui::RichText::new(tr("Hold to record")).color(t.text_normal));
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_come_every_48_ms_eased_towards_the_level() {
        let mut s = Strip::default();
        assert_eq!(s.advance(10.0, 1.0), 0.0);
        assert!(s.bars.is_empty());
        let part = s.advance(10.0 + 2.5 * STEP_SECS, 1.0);
        assert_eq!(s.bars.len(), 2);
        assert!((part - 0.5).abs() < 1e-4, "{part}");
        assert!((s.bars[0] - 0.45).abs() < 1e-6);
        assert!((s.bars[1] - (0.45 + 0.55 * 0.45)).abs() < 1e-6);
        // A long gap adds at most a screenful.
        s.advance(10_000.0, 0.0);
        assert_eq!(s.bars.len(), BARS);
    }

    #[test]
    fn the_time_reads_like_discords_and_blinks_near_the_limit() {
        assert_eq!(clock(0.4), "0:00");
        assert_eq!(clock(65.9), "1:05");
        assert_eq!(clock(1199.5), "19:59");
        assert!(time_lit(600.0, 0.3) && time_lit(600.0, 0.6));
        assert!(time_lit(1170.0, 0.2) && !time_lit(1170.0, 0.7));
        assert!(time_lit(1190.0, 0.1) && !time_lit(1190.0, 0.3));
    }
}
