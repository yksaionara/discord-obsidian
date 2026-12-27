//! Settings → Rencord Plugins → "Resource Use…": how often each plugin's own
//! code has run since RustCord started and how long that took, and the memory
//! of the ones that run in the sandbox. `rencord` counts all the time (two
//! looks at the clock for each call); it is only added up here, while this
//! window is open.

use super::guild_menu::dialog;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{bold_font, medium, Theme};
use eframe::egui::{self, pos2, vec2, Align2, FontId, Order, RichText, Sense, Stroke};
use std::time::Duration;

/// "12 µs", "3.4 ms" or "1.2 s".
fn took(time: Duration) -> String {
    let us = time.as_secs_f64() * 1_000_000.0;
    if us < 1000.0 {
        format!("{us:.0} µs")
    } else if us < 1_000_000.0 {
        format!("{:.1} ms", us / 1000.0)
    } else {
        format!("{:.1} s", us / 1_000_000.0)
    }
}

impl RustCord {
    pub(super) fn plugin_use(&mut self, ctx: &egui::Context, t: &Theme) {
        if !self.plugin_search.used {
            return;
        }
        // (Those that ran, the busiest first.)
        let mut rows: Vec<(&str, rencord::Used, Option<usize>)> = self.rencord.entries().iter().map(|e| (e.meta.name, e.used, None)).collect();
        rows.extend(self.rencord.external.entries().iter().map(|e| (e.id.as_str(), e.used, e.memory())));
        rows.retain(|(_, used, memory)| used.calls > 0 || memory.is_some());
        rows.sort_by(|a, b| b.1.time.cmp(&a.1.time).then_with(|| a.0.cmp(b.0)));
        let total: Duration = rows.iter().map(|(_, used, _)| used.time).sum();
        let sandboxed = rows.iter().any(|(_, _, memory)| memory.is_some());

        let width = (ctx.screen_rect().width() - 96.0).clamp(300.0, 620.0);
        let about = "How long each plugin's own code has run since Discord Obsidian started. A plugin that only switches on a part of Discord Obsidian isn't listed: its work can't be told apart.";
        let closed = dialog(ctx, t, "Plugin Resource Use", Some(about), width, |ui| {
            if rows.is_empty() {
                ui.label(RichText::new(tr("No plugin has done anything yet.")).size(14.0).color(t.text_muted));
                return;
            }
            let width = ui.available_width();
            let mut columns = vec![("Runs", 70.0), ("Average", 80.0), ("Longest", 80.0), ("Total", 80.0)];
            if sandboxed {
                columns.push(("Memory", 80.0));
            }
            let figures: f32 = columns.iter().map(|c| c.1).sum();
            let (head, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
            ui.painter().text(pos2(head.left(), head.center().y), Align2::LEFT_CENTER, tr("Name"), bold_font(12.0), t.text_muted);
            let mut x = head.right() - figures;
            for (label, w) in &columns {
                x += w;
                ui.painter().text(pos2(x, head.center().y), Align2::RIGHT_CENTER, tr(label), bold_font(12.0), t.text_muted);
            }
            ui.painter().hline(head.x_range(), head.bottom(), Stroke::new(1.0_f32, t.border_subtle));
            let tall = (ui.ctx().screen_rect().height() * 0.5).max(120.0);
            crate::ui::scroll::vertical().max_height(tall).auto_shrink([false, true]).show(ui, |ui| {
                for (name, used, memory) in &rows {
                    let (r, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
                    let name_end = r.right() - figures - 8.0;
                    ui.painter_at(r.with_max_x(name_end)).text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, name, medium(14.0), t.header_primary);
                    let average = used.time.checked_div(used.calls.min(u64::from(u32::MAX)) as u32).unwrap_or_default();
                    let mut cells = vec![used.calls.to_string(), took(average), took(used.longest), took(used.time)];
                    if sandboxed {
                        cells.push(memory.map_or_else(|| "–".to_owned(), |bytes| format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))));
                    }
                    let mut x = r.right() - figures;
                    for ((_, w), text) in columns.iter().zip(cells) {
                        x += w;
                        ui.painter().text(pos2(x, r.center().y), Align2::RIGHT_CENTER, text, FontId::proportional(14.0), t.text_normal);
                    }
                    ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0_f32, t.border_subtle));
                }
            });
            ui.add_space(12.0);
            ui.label(RichText::new(trf("All together: {time}", &[("time", &took(total))])).size(14.0).color(t.text_muted));
        });
        // The dim goes over the settings window it was opened from.
        let layer = |id: &str| egui::LayerId::new(Order::Foreground, egui::Id::new(id));
        ctx.set_sublayer(layer("settings_window"), layer("guild_dialog_dim"));
        ctx.request_repaint_after(Duration::from_secs(1));
        if closed {
            self.plugin_search.used = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_short() {
        assert_eq!(took(Duration::ZERO), "0 µs");
        assert_eq!(took(Duration::from_nanos(12_400)), "12 µs");
        assert_eq!(took(Duration::from_micros(3_440)), "3.4 ms");
        assert_eq!(took(Duration::from_millis(1_250)), "1.2 s");
    }
}
