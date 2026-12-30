//! A code block in a window of its own: the whole block with line numbers,
//! laid out at once, so that comments over several lines keep their colours.
//! ViewRaw shows a message's data in it, under the message's own text.

use super::button::{icon_button, Button, Size};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{icon, Syntax, Theme};
use eframe::egui::{self, vec2, Align, Align2, FontId, Frame, Id, Key, Layout, Order, Rect, RichText, Sense, Stroke, Ui};
use std::sync::{Arc, Weak};

/// Blocks longer than this offer the window (Discord shows them whole, too).
pub(super) const LONG_LINES: usize = 12;

const LANGUAGES: [&str; 24] = [
    "", "ansi", "bash", "c", "cpp", "csharp", "css", "diff", "go", "html", "java", "javascript", "json", "kotlin", "lua", "php", "powershell",
    "python", "rust", "sql", "swift", "toml", "typescript", "yaml",
];

pub(super) struct Code {
    source: String,
    /// The text of the message whose data `source` is (ViewRaw).
    message: Option<String>,
    lang: String,
    wrap: bool,
    size: u8,
    layout: Option<Laid>,
}

struct Laid {
    atlas: Weak<egui::mutex::Mutex<egui::epaint::TextureAtlas>>,
    key: (Syntax, f32, u8, String),
    galley: Arc<egui::Galley>,
    /// Where each line of the code starts (its first row, when it wraps).
    tops: Vec<f32>,
}

fn text_id() -> Id {
    Id::new("expanded_code_text")
}

impl Code {
    pub(super) fn new(lang: String, source: String) -> Self {
        Self { source, message: None, lang, size: 14, wrap: true, layout: None }
    }


    /// The message's text, over its data.
    fn message_text(&self, ui: &mut Ui, t: &Theme) {
        let Some(text) = self.message.as_ref().filter(|m| !m.is_empty()) else { return };
        ui.horizontal(|ui| {
            ui.set_height(24.0);
            ui.label(RichText::new(tr("Message Content")).font(crate::style::medium(14.0)).color(t.header_primary));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if Button::secondary("Copy").size(Size::Xs).show(ui, t).clicked() {
                    ui.ctx().copy_text(text.clone());
                }
            });
        });
        ui.add_space(4.0);
        Frame::none().fill(t.bg_primary).rounding(8.0).inner_margin(8.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            super::scroll::vertical().id_salt("raw_message_text").max_height(120.0).show(ui, |ui| {
                let width = ui.available_width();
                let galley = ui.fonts(|f| f.layout(text.clone(), FontId::monospace(14.0), t.text_normal, width));
                super::text_preview::selectable_text(ui, Id::new("raw_message_text"), galley, text, t);
            });
        });
        ui.add_space(12.0);
        ui.label(RichText::new(tr("Message Data")).font(crate::style::medium(14.0)).color(t.header_primary));
        ui.add_space(4.0);
    }

    fn body(&mut self, ui: &mut Ui, t: &Theme) {
        let gutter = self.size as f32 * 3.8;
        let width = if self.wrap { (ui.available_width() - gutter - 12.0).max(40.0) } else { f32::INFINITY };
        // (Laid out again when egui starts a new font atlas: see
        // `text_preview_galley`.)
        let atlas = ui.fonts(|f| f.texture_atlas());
        let key = (t.syntax, width, self.size, self.lang.clone());
        if self.layout.as_ref().is_none_or(|l| l.key != key || !std::ptr::eq(l.atlas.as_ptr(), Arc::as_ptr(&atlas))) {
            let mut job = super::chat::code_job(t, &self.lang, &self.source, self.size as f32 + 5.0, self.wrap.then_some(width));
            for s in &mut job.sections {
                s.format.font_id.size = self.size as f32;
            }
            let galley = ui.fonts(|f| f.layout_job(job));
            let mut first = true;
            let mut tops = Vec::new();
            for row in &galley.rows {
                if first {
                    tops.push(row.rect.top());
                }
                first = row.ends_with_newline;
            }
            self.layout = Some(Laid { atlas: Arc::downgrade(&atlas), key, galley, tops });
        }
        let Some(layout) = &self.layout else { return };
        let scroll = if self.wrap { super::scroll::vertical() } else { super::scroll::both() };
        scroll.auto_shrink([false, false]).show(ui, |ui| {
            let origin = ui.cursor().min;
            let line_h = self.size as f32 + 5.0;
            let start = layout.tops.partition_point(|&y| origin.y + y + line_h < ui.clip_rect().top());
            for (n, &y) in layout.tops.iter().enumerate().skip(start) {
                let rect = Rect::from_min_size(origin + vec2(0.0, y), vec2(gutter - 8.0, line_h));
                if rect.top() > ui.clip_rect().bottom() {
                    break;
                }
                let r = ui.interact(rect, ui.id().with(n), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                let color = if r.hovered() { t.header_primary } else { t.text_muted };
                ui.painter().text(rect.right_center(), Align2::RIGHT_CENTER, (n + 1).to_string(), FontId::monospace(self.size as f32), color);
                if r.on_hover_text(tr("Copy line")).clicked() {
                    if let Some(line) = self.source.lines().nth(n) {
                        ui.ctx().copy_text(line.to_owned());
                    }
                }
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(gutter);
                super::text_preview::selectable_text(ui, text_id(), layout.galley.clone(), &layout.galley.job.text, t);
            });
        });
    }

    /// Language and wrapping on the left, text size and Copy on the right.
    fn controls(&mut self, ui: &mut Ui, t: &Theme) {
        ui.horizontal(|ui| {
            ui.set_height(36.0);
            let plain = tr("Plain Text");
            let shown = if self.lang.is_empty() { plain } else { &self.lang }.to_owned();
            super::select::Select::from_id_salt("code_language").width(150.0).field_height(36.0).selected_text(shown).show_ui(ui, |ui| {
                for lang in LANGUAGES {
                    if super::select::option(ui, self.lang == lang, if lang.is_empty() { plain } else { lang }).clicked() {
                        self.lang = lang.to_owned();
                    }
                }
            });
            ui.add_space(8.0);
            super::compose_tools::checkbox(ui, t, &mut self.wrap, "Wrap Text");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if Button::secondary("Copy").size(Size::Sm).icon(icon::COPY).show(ui, t).clicked() {
                    ui.ctx().copy_text(self.source.clone());
                }
                ui.add_space(4.0);
                if icon_button(ui, t, icon::ZOOM_IN, Size::Sm, "Larger text").on_hover_text(tr("Larger text")).clicked() {
                    self.size = (self.size + 2).min(28);
                }
                if icon_button(ui, t, icon::ZOOM_OUT, Size::Sm, "Smaller text").on_hover_text(tr("Smaller text")).clicked() {
                    self.size = (self.size - 2).max(10);
                }
            });
        });
    }
}

impl RustCord {
    /// ViewRaw's window: a message's text and its data (JSON), as Discord
    /// sent them.
    pub(crate) fn show_raw_message(&mut self, text: String, data: String) {
        self.text_previews.code = Some(Code { message: Some(text), ..Code::new("json".into(), data) });
    }

    pub(super) fn code_window(&mut self, ctx: &egui::Context) {
        let Some(mut code) = self.text_previews.code.take() else { return };
        let t = &self.theme;
        crate::style::backdrop(ctx, "expanded_code_dim", Order::Foreground, 150);
        // (An open language list takes its own Escape.)
        let mut close = !ctx.memory(|m| m.any_popup_open()) && ctx.input(|i| i.key_pressed(Key::Escape));
        let screen = ctx.screen_rect();
        let size = vec2((screen.width() - 80.0).min(1000.0), (screen.height() - 80.0).min(800.0));
        let area = egui::Area::new(Id::new("expanded_code")).order(Order::Tooltip).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            Frame::none().fill(t.surface_high).rounding(12.0).stroke(Stroke::new(1.0_f32, super::modal_border(t))).inner_margin(16.0).show(ui, |ui| {
                ui.set_width(size.x - 32.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                let top = ui.cursor().top();
                ui.horizontal(|ui| {
                    let title = if code.message.is_some() { "Raw Message Data" } else { "Code" };
                    ui.label(crate::style::bold(tr(title)).size(20.0).color(t.header_primary));
                    ui.add_space(4.0);
                    let lines = code.source.lines().count();
                    ui.label(RichText::new(trf("{lines} lines", &[("lines", &lines)])).size(14.0).color(t.text_muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close |= icon_button(ui, t, icon::CLOSE, Size::Sm, "Close").clicked();
                    });
                });
                ui.add_space(12.0);
                let above = ui.cursor().top() - top;
                code.message_text(ui, t);
                let text = ui.cursor().top() - top - above;
                Frame::none().fill(t.bg_primary).rounding(8.0).inner_margin(8.0).show(ui, |ui| {
                    ui.set_width(size.x - 48.0);
                    ui.set_height((size.y - 156.0 - text).max(80.0));
                    code.body(ui, t);
                });
                ui.add_space(12.0);
                code.controls(ui, t);
            });
        });
        if close || super::pressed_outside(ctx, area.response.rect) {
            ctx.data_mut(|d| d.remove::<egui::text_selection::TextCursorState>(text_id()));
        } else {
            self.text_previews.code = Some(code);
        }
    }
}
