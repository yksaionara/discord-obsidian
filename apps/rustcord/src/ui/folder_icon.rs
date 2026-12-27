//! Icons of your own for server folders, in Folder Settings: an emoji, or a
//! picture that fills the folder's tile. They stay on this computer (Discord
//! has no such thing), in the preferences by the folder's id: the emoji
//! itself, or `look:<file>` for a picture, kept beside "Customise Look"'s.

use super::button::{Button, Size};
use super::person_look::{self, Picture, SCHEME};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{icon, overlay, Theme};
use eframe::egui::{self, vec2, CursorIcon, Rect, Response, RichText, Rounding, Sense, Stroke, Ui};
use std::sync::mpsc::{Receiver, TryRecvError};

/// Offered to pick from; any other emoji can be typed or pasted.
const EMOJI: [&str; 19] = ["🎮", "🎵", "💻", "📚", "🎨", "⭐", "❤️", "🏠", "💼", "🎬", "⚽", "🐱", "🌍", "🔧", "🤖", "🎓", "📰", "🔥", "🌙"];

/// The icon being chosen in the dialog, not saved yet.
#[derive(Default)]
pub struct Choice {
    /// What is kept (see the module's notes); empty: the servers' own icons.
    kept: String,
    /// An emoji being typed.
    typed: String,
    /// A picture chosen here: its file's contents, and how it looks.
    chosen: Option<(Vec<u8>, egui::TextureHandle)>,
    /// The chosen file while it is read, on a thread.
    reading: Option<Receiver<Result<Picture, String>>>,
}

impl Choice {
    pub(super) fn of(kept: Option<&String>) -> Self {
        Self { kept: kept.cloned().unwrap_or_default(), ..Default::default() }
    }
}

/// Paints the kept icon on a folder's tile. False when it can't be drawn
/// (yet), for the servers' icons to stand in.
pub(super) fn paint(ui: &Ui, tile: Rect, kept: &str) -> bool {
    if kept.starts_with(SCHEME) {
        return super::paint_squircle_image(ui, tile, kept);
    }
    let picture = egui::Image::new(crate::emoji::twemoji_url(kept));
    super::paint_contained(ui, Rect::from_center_size(tile.center(), tile.size() * 0.6), picture);
    true
}

/// The emoji `text` stands for: one as it is, or a name such as `:star:`.
fn emoji_in(text: &str) -> Option<String> {
    let text = text.trim();
    if let Some(name) = text.strip_prefix(':').and_then(|rest| rest.strip_suffix(':')) {
        return crate::emoji::from_shortcode(name);
    }
    crate::emoji::shortcode_of(text).map(|_| text.to_owned())
}

impl RustCord {
    /// The dialog's "Icon" part. What went wrong with a chosen picture, if
    /// anything did.
    pub(super) fn folder_icon_choice(ui: &mut Ui, t: &Theme, choice: &mut Choice) -> Option<String> {
        let mut problem = None;
        match choice.reading.as_ref().map(Receiver::try_recv) {
            Some(Ok(Ok((png, pixels)))) => {
                choice.chosen = Some((png, ui.ctx().load_texture("chosen-folder-icon", pixels, egui::TextureOptions::LINEAR)));
                choice.reading = None;
            }
            Some(Ok(Err(e))) => {
                problem = Some(trf("Couldn't use this picture: {error}", &[("error", &e)]));
                choice.reading = None;
            }
            Some(Err(TryRecvError::Disconnected)) => choice.reading = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        ui.label(RichText::new(tr("Only you see it, on this PC. Discord isn't told.")).size(12.0).color(t.text_muted));
        ui.add_space(8.0);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for some in std::iter::once("").chain(EMOJI).collect::<Vec<_>>().chunks(10) {
                ui.horizontal(|ui| {
                    for &emoji in some {
                        let on = choice.chosen.is_none() && choice.kept == emoji;
                        let label = if emoji.is_empty() { tr("The servers' icons") } else { crate::emoji::shortcode_of(emoji).unwrap_or(emoji) };
                        let resp = square(ui, t, on, label, |ui, r| {
                            if emoji.is_empty() {
                                four_dots(ui, t, r);
                            } else {
                                super::paint_contained(ui, r.shrink(7.0), egui::Image::new(crate::emoji::twemoji_url(emoji)));
                            }
                        });
                        super::a11y(&resp, egui::WidgetType::Button, label);
                        if resp.clicked() {
                            *choice = Choice { kept: emoji.to_owned(), ..Default::default() };
                        }
                    }
                });
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            ui.spacing_mut().item_spacing.x = 8.0;
            // An own picture, or an emoji that isn't among those above.
            let other = !choice.kept.is_empty() && !EMOJI.contains(&choice.kept.as_str());
            if choice.chosen.is_some() || other {
                square(ui, t, true, tr("Your own"), |ui, r| match &choice.chosen {
                    Some((_, picture)) => egui::Image::new((picture.id(), r.size())).rounding(Rounding::same(8.0)).paint_at(ui, r),
                    None if choice.kept.starts_with(SCHEME) => super::paint_cover(ui, r, &choice.kept, Rounding::same(8.0)),
                    None => super::paint_contained(ui, r.shrink(7.0), egui::Image::new(crate::emoji::twemoji_url(&choice.kept))),
                });
            }
            let choose = ui.add_enabled_ui(choice.reading.is_none(), |ui| Button::secondary("Choose a Picture…").size(Size::Sm).show(ui, t)).inner;
            if choose.clicked() {
                choice.reading = person_look::choose_picture(ui.ctx());
            }
            ui.allocate_ui(vec2(150.0, 40.0), |ui| {
                if super::compose_tools::form_input(ui, t, &mut choice.typed, tr("Another emoji"), 24, egui::Id::new("folder_icon_emoji")).changed() {
                    if let Some(emoji) = emoji_in(&choice.typed) {
                        choice.kept = emoji;
                        choice.chosen = None;
                    }
                }
            });
        });
        problem
    }

    /// Keeps the icon chosen for `folder`. (Icons of folders that are gone
    /// stay: they may be another account's.)
    pub(super) fn set_folder_icon(&mut self, folder: u64, choice: Choice) {
        let before = self.prefs.folder_icons.get(&folder).cloned().unwrap_or_default();
        let now = match choice.chosen {
            Some((png, _)) => match person_look::keep_picture(&format!("folder-{folder}"), &png) {
                Ok(name) => format!("{SCHEME}{name}"),
                Err(e) => {
                    self.toast(trf("Couldn't use this picture: {error}", &[("error", &e)]), true);
                    return;
                }
            },
            None => choice.kept,
        };
        if now == before {
            return;
        }
        if let Some(name) = before.strip_prefix(SCHEME) {
            person_look::forget_picture(name);
        }
        if now.is_empty() {
            self.prefs.folder_icons.remove(&folder);
        } else {
            self.prefs.folder_icons.insert(folder, now);
        }
        self.save_prefs();
    }
}

/// One of the squares to pick from, outlined while it is the choice.
fn square(ui: &mut Ui, t: &Theme, on: bool, label: &str, paint: impl FnOnce(&Ui, Rect)) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
    ui.painter().rect_filled(r, 8.0, overlay(if resp.hovered() { 0.14 } else { 0.08 }));
    paint(ui, r);
    if on {
        ui.painter().rect_stroke(r.shrink(1.0), 8.0, Stroke::new(2.0_f32, t.accent));
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(label)
}

/// The folder as Discord draws it: its servers, four small discs.
fn four_dots(ui: &Ui, t: &Theme, r: Rect) {
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        ui.painter().circle_filled(r.center() + vec2(x, y) * 5.5, 4.0, t.text_muted);
    }
}

/// What stands in for an own icon that can't be drawn: a folder.
pub(super) fn stand_in(ui: &Ui, tile: Rect, color: egui::Color32) {
    ui.painter().text(tile.center(), egui::Align2::CENTER_CENTER, icon::FOLDER, crate::style::icon_font(22.0), color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_emoji_is_taken_as_itself_or_by_name() {
        assert_eq!(emoji_in("🎮").as_deref(), Some("🎮"));
        assert_eq!(emoji_in(" ❤️ ").as_deref(), Some("❤️"));
        assert_eq!(emoji_in(":star:").as_deref(), Some("⭐"));
        for wrong in ["", "game", ":", "::", ":no such emoji:", "🎮🎮"] {
            assert_eq!(emoji_in(wrong), None, "{wrong}");
        }
        // Each one offered is known, and offered once.
        let mut seen = std::collections::HashSet::new();
        for emoji in EMOJI {
            assert!(emoji_in(emoji).is_some() && seen.insert(emoji), "{emoji}");
        }
    }
}
