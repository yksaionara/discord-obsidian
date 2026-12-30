//! Settings → Performance → Process Viewer: what RustCord is using right
//! now. Its own process and the helpers it started (the embedded browser
//! behind the login page and embed players), with memory, processor use and
//! threads for each, what they ask of the graphics card where the system
//! says (see `gpu_use.rs`), the last minute as graphs, and a button that
//! hands unused memory back to the system.
//!
//! Nothing is sampled unless the page is open; then once a second.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::app::RustCord;
use crate::diagnostics::ProcessInfo;
use crate::gpu_use::Reading;
use crate::style::{bold_font, medium, overlay, Theme};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Shape, Stroke, Ui};

/// How much history the graphs show: a sample a second.
const HISTORY: usize = 60;
const SAMPLE_EVERY: Duration = Duration::from_secs(1);

/// The system's name and its own process monitor, for the explanations.
const SYSTEM: &str = if cfg!(windows) {
    "Windows"
} else if cfg!(target_os = "macos") {
    "macOS"
} else {
    "the system"
};
const MONITOR: &str = if cfg!(windows) {
    "Task Manager"
} else if cfg!(target_os = "macos") {
    "Activity Monitor"
} else {
    "your system monitor"
};

#[derive(Default)]
pub struct ProcessViewer {
    /// RustCord first, then its helpers.
    processes: Vec<ProcessInfo>,
    /// Each process's share of the whole processor since the last sample, 0–100.
    cpu: HashMap<u32, f32>,
    sampled: Option<Instant>,
    /// Processor seconds per process at the last sample.
    cpu_before: HashMap<u32, f64>,
    /// Totals over the last minute: memory in MB, processor in percent.
    memory_history: VecDeque<f32>,
    cpu_history: VecDeque<f32>,
    /// What each process uses of the graphics card: the newest answer (None
    /// until there is one, or where the system doesn't say), and the thread
    /// that finds out.
    gpu: Option<Reading>,
    gpu_watch: Option<crate::gpu_use::Watch>,
    /// Totals over the last minute, as for memory and processor.
    vram_history: VecDeque<f32>,
    gpu_history: VecDeque<f32>,
    /// What "Free unused memory" last gave back, and when.
    freed: Option<(i64, Instant)>,
}

/// A process's memory as Task Manager counts it (private pages in RAM), or
/// all of its pages in RAM where Windows wouldn't tell them apart.
fn memory(p: &ProcessInfo) -> u64 {
    p.private_working_set.unwrap_or(p.working_set)
}

fn mb(bytes: u64) -> String {
    let v = bytes as f64 / (1024.0 * 1024.0);
    if v >= 100.0 {
        format!("{v:.0} MB")
    } else {
        format!("{v:.1} MB")
    }
}

fn percent(v: f32) -> String {
    if v < 0.05 {
        "0%".into()
    } else if v < 10.0 {
        format!("{v:.1}%")
    } else {
        format!("{v:.0}%")
    }
}

/// What RustCord's embedded browsers are showing right now: the embed
/// player (its own profile folder) and the page one (login or captcha).
struct WebPurposes {
    player: Option<String>,
    page: Option<String>,
}

impl WebPurposes {
    /// The only one open, for helpers that don't say which they serve.
    fn only(&self) -> Option<&String> {
        match (&self.player, &self.page) {
            (Some(p), None) | (None, Some(p)) => Some(p),
            _ => None,
        }
    }
}

/// A WebView2 process's job, from its command line: no `--type` is the one
/// that runs the others.
fn webview2_role(cmd: &str) -> &'static str {
    let arg = |name: &str| cmd.split_whitespace().find_map(|a| a.strip_prefix(name)).map(|v| v.trim_matches('"'));
    match arg("--type=") {
        None => "main",
        Some("renderer") => "page",
        Some("gpu-process") => "graphics",
        Some("crashpad-handler") => "crash reporter",
        Some("utility") => match arg("--utility-sub-type=").unwrap_or("") {
            s if s.starts_with("network.") => "network",
            s if s.starts_with("storage.") => "storage",
            s if s.starts_with("audio.") => "audio",
            s if s.starts_with("video_capture.") => "camera",
            _ => "helper",
        },
        Some(_) => "helper",
    }
}

/// A WebKitGTK process's job, from its name (Linux trims names to 15 chars).
fn webkit_role(name: &str) -> Option<&'static str> {
    let n = name.strip_prefix("WebKit")?;
    Some(if n.starts_with("WebProc") {
        "page"
    } else if n.starts_with("NetworkPr") {
        "network"
    } else if n.starts_with("GPUProc") {
        "graphics"
    } else {
        "helper"
    })
}

/// What a process is: RustCord, or a helper named for what it serves (a
/// YouTube player, the login page) and its job there (page, network…).
fn describe(p: &ProcessInfo, main: bool, all: &[ProcessInfo], web: &WebPurposes) -> String {
    if main {
        return crate::APP_NAME.into();
    }
    // Whose profile a WebView2 process serves: its own command line says, or
    // the one of the WebView2 process that started it.
    let profile = |p: &ProcessInfo| p.command_line.as_deref().filter(|c| c.contains("--user-data-dir")).map(|c| c.contains("embed-player"));
    let purpose = |player: Option<bool>| {
        match player {
            Some(true) => web.player.clone(),
            Some(false) => web.page.clone(),
            None => web.only().cloned(),
        }
        .unwrap_or_else(|| crate::i18n::tr("Embedded browser").into())
    };
    if p.name.eq_ignore_ascii_case("msedgewebview2.exe") {
        let player = profile(p).or_else(|| all.iter().find(|q| q.pid == p.parent).and_then(profile));
        let purpose = purpose(player);
        return match p.command_line.as_deref().map(webview2_role) {
            Some("main") => format!("{purpose} (WebView2)"),
            Some(role) => format!("{purpose}: {}", crate::i18n::tr(role)),
            None => format!("{purpose} (WebView2)"),
        };
    }
    if let Some(role) = webkit_role(&p.name) {
        return format!("{}: {}", purpose(None), crate::i18n::tr(role));
    }
    match p.name.to_ascii_lowercase().as_str() {
        "msedgewebview2.exe" => crate::i18n::tr("Embedded browser (WebView2)").into(),
        "rustcord.exe" | "discord obsidian.exe" => crate::i18n::tr("Discord Obsidian helper").into(),
        _ => p.name.clone(),
    }
}

impl ProcessViewer {
    fn sample(&mut self) {
        let now = Instant::now();
        let elapsed = self.sampled.map(|t| now.duration_since(t).as_secs_f64());
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let processes = crate::diagnostics::process_tree();
        let mut cpu = HashMap::new();
        if let Some(dt) = elapsed.filter(|dt| *dt > 0.05) {
            for p in &processes {
                if let Some(before) = self.cpu_before.get(&p.pid) {
                    cpu.insert(p.pid, ((p.cpu_seconds - before).max(0.0) / dt / cores * 100.0) as f32);
                }
            }
        }
        self.cpu_before = processes.iter().map(|p| (p.pid, p.cpu_seconds)).collect();
        self.cpu = cpu;
        self.sampled = Some(now);
        let mut values = vec![
            (&mut self.memory_history, processes.iter().map(memory).sum::<u64>() as f32 / (1024.0 * 1024.0)),
            (&mut self.cpu_history, self.cpu.values().sum::<f32>()),
        ];
        // (Answered in time for the next sample.)
        if let Some(gpu) = crate::gpu_use::ask(&mut self.gpu_watch, processes.iter().map(|p| p.pid).collect()) {
            let (busy, vram) = gpu_totals(&gpu);
            values.push((&mut self.gpu_history, busy));
            values.push((&mut self.vram_history, vram as f32 / (1024.0 * 1024.0)));
            // (A system that never has any figures gets no graphs.)
            if !gpu.is_empty() || self.gpu.is_some() {
                self.gpu = Some(gpu);
            }
        }
        for (history, value) in values {
            history.push_back(value);
            while history.len() > HISTORY {
                history.pop_front();
            }
        }
        self.processes = processes;
    }
}

/// How busy RustCord and its helpers keep the graphics card together, in
/// percent, and the graphics memory they hold.
fn gpu_totals(gpu: &Reading) -> (f32, u64) {
    (gpu.values().map(|used| used.busy).sum::<f32>().min(100.0), gpu.values().map(|used| used.memory).sum())
}

/// A figure with its label under it, in a tile.
fn tile(ui: &mut Ui, t: &Theme, rect: Rect, value: &str, label: &str, hint: &str) {
    ui.painter().rect(rect, 8.0, overlay(0.06), Stroke::new(1.0_f32, t.border_subtle));
    ui.painter().text(pos2(rect.left() + 14.0, rect.top() + 26.0), Align2::LEFT_CENTER, value, bold_font(22.0), t.header_primary);
    super::settings::text_line(ui, rect.left() + 14.0, rect.top() + 52.0, crate::i18n::tr(label), medium(13.0), t.text_muted, rect.width() - 24.0);
    ui.interact(rect, ui.id().with(("pv_tile", label)), Sense::hover()).on_hover_text(crate::i18n::tr(hint));
}

/// The last minute of `values` as a filled line, newest on the right, the
/// scale's top (`ceiling`) labelled.
fn graph(ui: &mut Ui, t: &Theme, rect: Rect, title: &str, values: &VecDeque<f32>, ceiling: f32, top_label: &str, color: Color32) {
    ui.painter().rect(rect, 8.0, overlay(0.06), Stroke::new(1.0_f32, t.border_subtle));
    super::settings::text_line(ui, rect.left() + 12.0, rect.top() + 16.0, crate::i18n::tr(title), medium(13.0), t.text_muted, rect.width() - 76.0);
    ui.painter().text(pos2(rect.right() - 12.0, rect.top() + 16.0), Align2::RIGHT_CENTER, top_label, FontId::proportional(12.0), t.text_muted);
    let plot = Rect::from_min_max(pos2(rect.left() + 12.0, rect.top() + 30.0), pos2(rect.right() - 12.0, rect.bottom() - 10.0));
    ui.painter().hline(plot.x_range(), plot.bottom(), Stroke::new(1.0_f32, t.border_subtle));
    if values.len() < 2 {
        return;
    }
    let step = plot.width() / (HISTORY - 1) as f32;
    let first = plot.right() - step * (values.len() - 1) as f32;
    let points: Vec<egui::Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| pos2(first + step * i as f32, plot.bottom() - (v / ceiling.max(0.001)).clamp(0.0, 1.0) * plot.height()))
        .collect();
    // The area under the line, a strip at a time (each strip is convex).
    let fill = color.gamma_multiply(0.18);
    for pair in points.windows(2) {
        ui.painter().add(Shape::convex_polygon(vec![pair[0], pair[1], pos2(pair[1].x, plot.bottom()), pos2(pair[0].x, plot.bottom())], fill, Stroke::NONE));
    }
    ui.painter().add(Shape::line(points, Stroke::new(1.5_f32, color)));
}

/// A round figure a little above `peak`, so the line doesn't hug the top.
fn ceiling_for(peak: f32, steps: &[f32]) -> f32 {
    steps.iter().copied().find(|s| *s >= peak * 1.15).unwrap_or_else(|| (peak * 1.25 / 100.0).ceil() * 100.0)
}

impl RustCord {
    /// What the embedded browsers are for right now, for the process list.
    fn web_purposes(&self) -> WebPurposes {
        let player = self.embed_view.as_ref().map(|v| match v.playing {
            Some(((msg, index), ch)) => {
                let provider = self
                    .store
                    .messages
                    .get(&ch)
                    .and_then(|cm| cm.list.iter().find(|m| m.id == msg))
                    .and_then(|m| m.embeds.get(index))
                    .and_then(|e| e.provider.as_ref())
                    .map(|p| p.name.clone())
                    .filter(|n| !n.trim().is_empty());
                match provider {
                    Some(name) => crate::i18n::trf("{provider} player", &[("provider", &name)]),
                    None => crate::i18n::tr("Video player").into(),
                }
            }
            None => crate::i18n::tr("Video player (ready)").into(),
        });
        let page = if self.login_view.is_some() {
            Some(crate::i18n::tr("Login page").into())
        } else if self.captcha.as_ref().is_some_and(|c| c.view.is_some()) {
            Some(crate::i18n::tr("Captcha").into())
        } else {
            None
        };
        WebPurposes { player, page }
    }

    /// Turning it on says what that does: people wonder later why nothing moves.
    fn set_high_performance(&mut self, on: bool) {
        self.prefs.high_performance = on;
        self.save_prefs();
        self.apply_discord_settings();
        if on {
            self.toast(crate::i18n::tr("Animations are off now. Point at a GIF to play it."), false);
        }
    }

    fn set_battery_saver(&mut self, on: bool) {
        self.prefs.battery_saver = on;
        self.battery_checked = None;
        self.save_prefs();
        self.battery_tick();
    }

    /// Where Settings has the switches for what moves: that High Performance
    /// Mode or Battery Saver stops it all, and a way out of it.
    pub(super) fn animations_off_notice(&mut self, ui: &mut Ui, t: &Theme) {
        if !super::high_performance() {
            return;
        }
        let own = self.prefs.high_performance;
        let text = crate::i18n::tr(if own { "Animations are off because High Performance Mode is on." } else { "Animations are off because Battery Saver is on." });
        let mut off = false;
        egui::Frame::none().fill(crate::style::overlay(0.08)).rounding(8.0).inner_margin(egui::Margin::symmetric(16.0, 12.0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                off = super::button::Button::primary("Turn Off").size(super::button::Size::Sm).show(ui, t).clicked();
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(text).font(crate::style::medium(16.0)).color(t.text_normal)).wrap());
                });
            });
        });
        ui.add_space(16.0);
        if off && own {
            self.set_high_performance(false);
        } else if off {
            self.set_battery_saver(false);
        }
    }

    pub(super) fn process_viewer_tab(&mut self, ui: &mut Ui, t: &Theme) {
        // A fresh sample every second while the page is open.
        if self.process_viewer.sampled.is_none_or(|at| at.elapsed() >= SAMPLE_EVERY) {
            self.process_viewer.sample();
        }
        ui.ctx().request_repaint_after(SAMPLE_EVERY);
        let web = self.web_purposes();

        ui.label(RichText::new(crate::i18n::tr("Process Viewer")).font(bold_font(20.0)).color(t.header_primary));
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(crate::i18n::tr("What Discord Obsidian is using right now: its own process and any helpers it has started. Updated every second while this page is open.")).size(14.0).color(t.text_muted)).wrap());
        ui.add_space(16.0);
        let desc = "Turns animations off, so Discord Obsidian uses less of your PC. GIFs and stickers move only while you point at them; emoji, avatars and menus stay still.";
        if let Some(on) = super::settings::toggle_row(ui, t, "High Performance Mode", desc, self.prefs.high_performance) {
            self.set_high_performance(on);
        }
        if crate::battery::power() != crate::battery::Power::NoBattery || self.prefs.battery_saver {
            let desc = if crate::battery::saving() { "On right now, as this PC runs on its battery." } else { "Does the same by itself while this PC runs on its battery." };
            if let Some(on) = super::settings::toggle_row(ui, t, "Battery Saver", desc, self.prefs.battery_saver) {
                self.set_battery_saver(on);
            }
        }
        ui.add_space(16.0);
        let pv = &self.process_viewer;

        let total_memory: u64 = pv.processes.iter().map(memory).sum();
        let total_in_ram: u64 = pv.processes.iter().map(|p| p.working_set).sum();
        let total_cpu: f32 = pv.cpu.values().sum();
        let threads: u32 = pv.processes.iter().map(|p| p.threads).sum();

        // ---- the four figures ----
        let width = ui.available_width();
        let gap = 12.0;
        let (row, _) = ui.allocate_exact_size(vec2(width, 72.0), Sense::hover());
        let w = (width - gap * 3.0) / 4.0;
        let tiles = [
            (mb(total_memory), "Memory", crate::i18n::trf("RAM only Discord Obsidian is using. This is the figure {monitor} shows.", &[("monitor", &crate::i18n::tr(MONITOR))])),
            (mb(total_in_ram), "In RAM, with shared", crate::i18n::trf("Everything of Discord Obsidian's that is in RAM, including program files and fonts that {system} shares with other apps.", &[("system", &crate::i18n::tr(SYSTEM))])),
            (percent(total_cpu), "Processor", "Share of the whole processor used over the last second.".to_string()),
            (threads.to_string(), "Threads", "Threads across Discord Obsidian and its helpers.".to_string()),
        ];
        for (i, (value, label, hint)) in tiles.iter().enumerate() {
            let r = Rect::from_min_size(pos2(row.left() + (w + gap) * i as f32, row.top()), vec2(w, 72.0));
            tile(ui, t, r, value, label, hint);
        }
        ui.add_space(12.0);

        // ---- the last minute ----
        let (row, _) = ui.allocate_exact_size(vec2(width, 120.0), Sense::hover());
        let w = (width - gap) / 2.0;
        let peak_memory = pv.memory_history.iter().copied().fold(0.0f32, f32::max);
        let memory_top = ceiling_for(peak_memory, &[50.0, 100.0, 150.0, 200.0, 300.0, 400.0, 600.0, 800.0, 1200.0, 1600.0]);
        let peak_cpu = pv.cpu_history.iter().copied().fold(0.0f32, f32::max);
        let cpu_top = ceiling_for(peak_cpu, &[5.0, 10.0, 25.0, 50.0, 100.0]);
        graph(ui, t, Rect::from_min_size(row.min, vec2(w, 120.0)), "Memory, last minute", &pv.memory_history, memory_top, &format!("{memory_top:.0} MB"), t.accent);
        graph(ui, t, Rect::from_min_size(pos2(row.left() + w + gap, row.top()), vec2(w, 120.0)), "Processor, last minute", &pv.cpu_history, cpu_top, &format!("{cpu_top:.0}%"), Color32::from_rgb(0x23, 0xa5, 0x5a));
        // The graphics card, where the system says.
        if let Some(gpu) = &pv.gpu {
            ui.add_space(gap);
            let (row, _) = ui.allocate_exact_size(vec2(width, 120.0), Sense::hover());
            let (busy, vram) = gpu_totals(gpu);
            let peak = |history: &VecDeque<f32>| history.iter().copied().fold(0.0f32, f32::max);
            let vram_top = ceiling_for(peak(&pv.vram_history), &[25.0, 50.0, 100.0, 200.0, 300.0, 400.0, 600.0, 800.0, 1200.0, 1600.0]);
            let gpu_top = ceiling_for(peak(&pv.gpu_history), &[5.0, 10.0, 25.0, 50.0, 100.0]).min(100.0);
            let (left, right) = (Rect::from_min_size(row.min, vec2(w, 120.0)), Rect::from_min_size(pos2(row.left() + w + gap, row.top()), vec2(w, 120.0)));
            graph(ui, t, left, "Graphics memory (VRAM), last minute", &pv.vram_history, vram_top, &format!("{vram_top:.0} MB"), Color32::from_rgb(0xeb, 0x45, 0x9e));
            graph(ui, t, right, "Graphics card, last minute", &pv.gpu_history, gpu_top, &format!("{gpu_top:.0}%"), Color32::from_rgb(0xf0, 0xb2, 0x32));
            for (rect, id, now) in [(left, "pv_vram", mb(vram)), (right, "pv_gpu", percent(busy))] {
                ui.interact(rect, ui.id().with(id), Sense::hover()).on_hover_text(crate::i18n::trf("Right now: {amount}", &[("amount", &now)]));
            }
        }
        ui.add_space(20.0);

        // ---- the processes ----
        ui.label(RichText::new(crate::i18n::tr("Processes")).font(bold_font(16.0)).color(t.header_primary));
        ui.add_space(8.0);
        // Columns: name (the rest), then right-aligned figures.
        // (No thread counts beside the graphics card's two: they need the room,
        // and the tile above has them.)
        let columns: &[(&str, f32)] = if pv.gpu.is_some() { &[("PID", 70.0), ("Processor", 86.0), ("Memory", 92.0), ("Graphics", 80.0), ("VRAM", 84.0)] } else { &[("PID", 70.0), ("Processor", 86.0), ("Memory", 92.0), ("Threads", 72.0)] };
        let figures: f32 = columns.iter().map(|c| c.1).sum();
        let (head, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
        ui.painter().text(pos2(head.left() + 12.0, head.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Name"), bold_font(12.0), t.text_muted);
        let mut x = head.right() - 12.0 - figures;
        for &(label, w) in columns {
            x += w;
            ui.painter().text(pos2(x, head.center().y), Align2::RIGHT_CENTER, crate::i18n::tr(label), bold_font(12.0), t.text_muted);
        }
        ui.painter().hline(head.x_range(), head.bottom(), Stroke::new(1.0_f32, t.border_subtle));
        for (i, p) in pv.processes.iter().enumerate() {
            let (r, resp) = ui.allocate_exact_size(vec2(width, 40.0), Sense::hover());
            if resp.hovered() {
                ui.painter().rect_filled(r, 6.0, overlay(0.06));
            }
            // Helpers sit a step in under RustCord.
            let indent = if i == 0 { 0.0 } else { 18.0 };
            let name = describe(p, i == 0, &pv.processes, &web);
            let clip = ui.painter_at(Rect::from_min_max(r.min, pos2(r.right() - 12.0 - figures - 8.0, r.bottom())));
            clip.text(pos2(r.left() + 12.0 + indent, r.center().y), Align2::LEFT_CENTER, &name, medium(15.0), if i == 0 { t.header_primary } else { t.text_normal });
            let mut cells = vec![p.pid.to_string(), pv.cpu.get(&p.pid).map_or_else(|| "–".to_string(), |c| percent(*c)), mb(memory(p))];
            match &pv.gpu {
                Some(gpu) => {
                    let used = gpu.get(&p.pid);
                    cells.push(used.map_or_else(|| "–".to_string(), |used| percent(used.busy)));
                    cells.push(used.map_or_else(|| "–".to_string(), |used| mb(used.memory)));
                }
                None => cells.push(p.threads.to_string()),
            }
            let mut x = r.right() - 12.0 - figures;
            for ((_, w), text) in columns.iter().zip(cells) {
                x += w;
                ui.painter().text(pos2(x, r.center().y), Align2::RIGHT_CENTER, text, FontId::proportional(14.0), t.text_normal);
            }
            resp.on_hover_text(crate::i18n::trf("{name}\nIn RAM with shared: {shared}\nReserved (commit): {commit}\nHandles: {handles}", &[("name", &p.name), ("shared", &mb(p.working_set)), ("commit", &mb(p.committed)), ("handles", &p.handles)]));
            ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0_f32, t.border_subtle));
        }
        if pv.processes.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(crate::i18n::tr("Process details aren't available on this system.")).size(14.0).color(t.text_muted));
        }
        ui.add_space(20.0);

        // ---- RustCord itself, in more detail ----
        if let Some(me) = pv.processes.first() {
            ui.label(RichText::new(crate::i18n::tr("Discord Obsidian in detail")).font(bold_font(16.0)).color(t.header_primary));
            ui.add_space(8.0);
            let up = ui.input(|i| i.time) as u64;
            let uptime = if up >= 3600 {
                crate::i18n::trf("{h} h {m} min", &[("h", &(up / 3600)), ("m", &(up % 3600 / 60))])
            } else if up >= 60 {
                crate::i18n::trf("{m} min {s} s", &[("m", &(up / 60)), ("s", &(up % 60))])
            } else {
                crate::i18n::trf("{s} s", &[("s", &up)])
            };
            let rows = [
                ("Reserved memory (commit)", mb(me.committed), crate::i18n::trf("Memory {system} has set aside for Discord Obsidian, whether it is in RAM or not.", &[("system", &crate::i18n::tr(SYSTEM))])),
                ("Most in RAM since it started", mb(me.peak_working_set), "The highest the \"In RAM, with shared\" figure has been.".to_string()),
                ("Processor time used", format!("{:.1} s", me.cpu_seconds), "Total processor time since Discord Obsidian started.".to_string()),
                ("Handles", me.handles.to_string(), "Open files, connections and other system objects.".to_string()),
                ("Running for", uptime, String::new()),
            ];
            for (label, value, hint) in rows {
                let (r, resp) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
                ui.painter().text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr(label), FontId::proportional(14.0), t.text_normal);
                ui.painter().text(pos2(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, value, medium(14.0), t.header_primary);
                ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0_f32, t.border_subtle));
                if !hint.is_empty() {
                    resp.on_hover_text(crate::i18n::tr(&hint));
                }
            }
            ui.add_space(20.0);
        }

        // ---- hand memory back ----
        let mut free = false;
        ui.horizontal(|ui| {
            free = super::button::Button::secondary("Free unused memory").size(super::button::Size::Sm).show(ui, t).clicked();
            ui.add_space(8.0);
            if let Some((freed, _)) = pv.freed.filter(|(_, at)| at.elapsed() < Duration::from_secs(8)) {
                let text = if freed > 0 { crate::i18n::trf("Handed {freed} MB back to {system}.", &[("freed", &freed), ("system", &crate::i18n::tr(SYSTEM))]) } else { crate::i18n::tr("Nothing more to hand back.").to_string() };
                ui.label(RichText::new(text).size(14.0).color(t.text_muted));
            }
        });
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new(crate::i18n::trf("Hands memory Discord Obsidian isn't using back to {system}. Discord Obsidian also does this by itself when it has been quiet for a while.", &[("system", &crate::i18n::tr(SYSTEM))])).size(13.0).color(t.text_muted)).wrap());
        if free {
            let before = crate::diagnostics::working_set_mb() as i64;
            crate::diagnostics::release_unused_memory();
            crate::diagnostics::trim_working_set();
            let after = crate::diagnostics::working_set_mb() as i64;
            self.process_viewer.freed = Some((before - after, Instant::now()));
            self.process_viewer.sample();
        }
    }
}
