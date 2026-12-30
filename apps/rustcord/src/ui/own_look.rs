//! Settings → Appearance → Theme, what is yours alone: a colour theme of your
//! own colours (which can move, as RGB's do), your own accent, and a picture
//! behind RustCord. Nothing of it is sent to Discord.

use super::button::{icon_button, Button, Size};
use super::settings::{note, subheading, toggle_row};
use super::voice_menu::slider_row;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{icon, Theme};
use eframe::egui::{self, vec2, Color32, Ui};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// `LocalPrefs::theme_color` with your own colours picked.
pub const CHOICE: &str = "own";

/// The most colours of one theme (Discord's own custom themes take five).
const MOST_COLORS: usize = 5;

type Rgb = [u8; 3];

fn color(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// A colour theme of your own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnColors {
    pub colors: Vec<Rgb>,
    /// The gradient's direction, in CSS degrees.
    pub angle: f32,
    /// How much of the gradient shows, 0–100.
    pub strength: f32,
    /// The colours go round, each turning into the next.
    pub moves: bool,
}

impl Default for OwnColors {
    fn default() -> Self {
        Self { colors: vec![[0x58, 0x65, 0xf2], [0xeb, 0x45, 0x9e]], angle: 135.0, strength: 35.0, moves: false }
    }
}

impl OwnColors {
    /// Colours that came from somebody else, within what the settings allow; None
    /// without any colour.
    pub fn checked(mut self) -> Option<Self> {
        let within = |v: f32, most: f32| if v.is_finite() { v.clamp(0.0, most) } else { 0.0 };
        self.colors.truncate(MOST_COLORS);
        (self.angle, self.strength) = (within(self.angle, 360.0), within(self.strength, 100.0));
        (!self.colors.is_empty()).then_some(self)
    }

    /// The colour `at` of the way through them all and back to the first.
    fn round(&self, at: f32) -> Color32 {
        let n = self.colors.len();
        let Some(first) = self.colors.first() else { return Color32::TRANSPARENT };
        let at = at.rem_euclid(1.0) * n as f32;
        let i = at as usize % n;
        let from = color(self.colors.get(i).copied().unwrap_or(*first));
        let to = color(self.colors[(i + 1) % n]);
        // (Slowing down at each colour, as a pendulum does.)
        let k = at.fract();
        from.lerp_to_gamma(to, k * k * (3.0 - 2.0 * k))
    }

    /// The gradient's colours, `phase` of the way round when they move.
    pub fn at(&self, phase: f32) -> Vec<Color32> {
        let n = self.colors.len();
        let phase = if self.moves { phase } else { 0.0 };
        (0..n).map(|i| self.round(i as f32 / n as f32 + phase)).collect()
    }

    /// Discord's "base mix": how much of the gradient the surfaces cover.
    pub fn base_mix(&self) -> f32 {
        (100.0 - self.strength).clamp(0.0, 100.0)
    }
}

/// Your picture behind RustCord: a copy of it in RustCord's folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Background {
    pub file: String,
    /// The Gaussian's standard deviation, in points.
    pub blur: f32,
    /// 100 as the picture is, 0 black.
    pub brightness: f32,
}

impl Default for Background {
    fn default() -> Self {
        Self { file: String::new(), blur: 0.0, brightness: 100.0 }
    }
}

/// How the loader is told of a picture of yours. (A theme can't: only its
/// https:// pictures are loaded.)
const SCHEME: &str = "own-background:";

impl Background {
    pub fn source(&self) -> String {
        format!("{SCHEME}{}", self.file)
    }

    pub fn backdrop(&self) -> rencord::theme::Backdrop {
        rencord::theme::Backdrop { blur: self.blur, brightness: self.brightness / 100.0, ..Default::default() }
    }
}

fn dir() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("background"))
}

/// The file behind [`Background::source`]; None for any other wallpaper.
pub fn file_of(source: &str) -> Option<PathBuf> {
    let name = source.strip_prefix(SCHEME).filter(|n| !n.is_empty() && !n.contains(['/', '\\', ':']))?;
    Some(dir()?.join(name))
}

/// A picture larger than this isn't taken (as a theme's isn't).
const MAX_BYTES: u64 = 24 * 1024 * 1024;

/// Copies `path` into RustCord's folder in place of the picture before it.
fn keep(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_BYTES {
        return Err(trf("it is larger than {n} MB", &[("n", &(MAX_BYTES / 1024 / 1024))]));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    crate::net_images::decode_limited(&bytes).map_err(|_| tr("it isn't a picture Discord Obsidian can show").to_owned())?;
    let dir = dir().ok_or_else(|| tr("Discord Obsidian has no folder to keep it in").to_owned())?;
    // (Named by what's in it, so that another picture is another name.)
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    let name = format!("{hash:016x}");
    std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(&name), &bytes)).map_err(|e| e.to_string())?;
    // (Only now: on a full disk the picture before it stays.)
    forget(&name);
    Ok(name)
}

/// Deletes every kept picture but the one called `keep` ("" for all).
fn forget(keep: &str) {
    let Some(files) = dir().and_then(|d| std::fs::read_dir(d).ok()) else { return };
    for f in files.flatten().filter(|f| f.file_name() != keep) {
        let _ = std::fs::remove_file(f.path());
    }
}

/// A colour's button, which opens the colour picker. True once it changed.
pub(super) fn color_button(ui: &mut Ui, c: &mut Rgb) -> bool {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size = vec2(48.0, 32.0);
        egui::color_picker::color_edit_button_srgb(ui, c).changed()
    })
    .inner
}

impl RustCord {
    /// Under the colour themes, with your own picked: its colours.
    pub(super) fn own_colors_ui(&mut self, ui: &mut Ui, t: &Theme) {
        if self.prefs.theme_color.as_deref() != Some(CHOICE) {
            return;
        }
        let own = &mut self.prefs.own_colors;
        let before = own.clone();
        let mut save = false;
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.set_height(36.0);
            ui.spacing_mut().item_spacing.x = 8.0;
            let mut gone = None;
            let several = own.colors.len() > 1;
            for (i, c) in own.colors.iter_mut().enumerate() {
                color_button(ui, c);
                if several && icon_button(ui, t, icon::X_SMALL, Size::Xs, "Remove").on_hover_text(tr("Remove")).clicked() {
                    gone = Some(i);
                }
            }
            if let Some(i) = gone {
                own.colors.remove(i);
            }
            if own.colors.len() < MOST_COLORS && Button::secondary("Add a Colour").size(Size::Sm).show(ui, t).clicked() {
                own.colors.push([0x23, 0xa5, 0x5a]);
            }
        });
        ui.add_space(8.0);
        save |= slider_row(ui, t, egui::Id::new("own_colors_strength"), "Strength", &mut own.strength, 100.0).1;
        save |= super::voice_menu::slider_row_fmt(ui, t, egui::Id::new("own_colors_angle"), "Direction", &mut own.angle, 360.0, |v| format!("{v:.0}°")).1;
        if let Some(on) = toggle_row(ui, t, "Moving Colours", "The colours turn into each other while Discord Obsidian is the window in use. Reduced Motion stops them.", own.moves) {
            own.moves = on;
            save = true;
        }
        if *own != before {
            self.apply_theme();
        }
        // (The colour picker and the sliders change theirs on every frame of
        // a drag: saved once, when it ends.)
        let unsaved = egui::Id::new("own_colors_unsaved");
        let changed = self.prefs.own_colors != before || ui.data(|d| d.get_temp::<bool>(unsaved)).unwrap_or(false);
        save |= changed && ui.input(|i| !i.pointer.any_down());
        ui.data_mut(|d| d.insert_temp(unsaved, changed && !save));
        if save {
            self.save_prefs();
        }
    }

    /// The colour of buttons, links and what is picked, for any colour theme.
    pub(super) fn own_accent_ui(&mut self, ui: &mut Ui, t: &Theme) {
        ui.add_space(16.0);
        subheading(ui, t, "Accent Colour");
        note(ui, t, "The colour of buttons, switches and whatever is selected.");
        ui.horizontal(|ui| {
            ui.set_height(36.0);
            let a = t.accent;
            let mut c = self.prefs.own_accent.unwrap_or([a.r(), a.g(), a.b()]);
            let changed = color_button(ui, &mut c);
            if changed {
                self.prefs.own_accent = Some(c);
                self.apply_theme();
            }
            self.save_after_drag(ui, "own_accent", changed);
            if self.prefs.own_accent.is_some() && Button::secondary("Reset").size(Size::Sm).show(ui, t).clicked() {
                self.prefs.own_accent = None;
                self.apply_theme();
                self.save_prefs();
            }
        });
    }

    /// Your picture behind RustCord.
    pub(super) fn background_ui(&mut self, ui: &mut Ui, t: &Theme) {
        ui.add_space(16.0);
        subheading(ui, t, "Background Picture");
        note(ui, t, "Shows a picture of yours behind Discord Obsidian, with any colour theme. A theme that brings its own wallpaper shows that instead.");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::secondary("Choose a Picture…").size(Size::Sm).show(ui, t).clicked() {
                let filter = ["png", "jpg", "jpeg", "webp", "gif", "bmp"];
                if let Some(path) = crate::file_dialog::new().set_title(tr("Choose a Picture")).add_filter(tr("Pictures"), &filter).pick_file() {
                    match keep(&path) {
                        Ok(file) => {
                            let before = self.prefs.background.take().unwrap_or_default();
                            self.prefs.background = Some(Background { file, ..before });
                            self.save_prefs();
                            self.apply_theme();
                        }
                        Err(e) => self.toast(trf("Couldn't use this picture: {error}", &[("error", &e)]), true),
                    }
                }
            }
            if self.prefs.background.is_some() && Button::secondary("Remove").size(Size::Sm).show(ui, t).clicked() {
                self.prefs.background = None;
                forget("");
                self.save_prefs();
                self.apply_theme();
            }
        });
        let Some(picture) = self.prefs.background.as_mut() else { return };
        ui.add_space(8.0);
        // (The picture is blurred and darkened once, when the slider is let go.)
        let blurred = super::voice_menu::slider_row_fmt(ui, t, egui::Id::new("background_blur"), "Blur", &mut picture.blur, 40.0, |v| format!("{v:.0}")).1;
        let lit = slider_row(ui, t, egui::Id::new("background_brightness"), "Brightness", &mut picture.brightness, 100.0).1;
        let (moved, done) = slider_row(ui, t, egui::Id::new("background_clear"), "Transparency", &mut self.prefs.glass_transparency, 100.0);
        if moved {
            self.sync_glass();
        }
        if blurred || lit || done {
            self.save_prefs();
            self.apply_theme();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_colours_come_back_to_where_they_began() {
        let own = OwnColors { colors: vec![[255, 0, 0], [0, 255, 0], [0, 0, 255]], moves: true, ..Default::default() };
        assert_eq!(own.at(0.0), [Color32::RED, Color32::GREEN, Color32::BLUE]);
        assert_eq!(own.at(1.0), own.at(0.0));
        // A third of the way each one has become the next.
        assert_eq!(own.at(1.0 / 3.0)[0], Color32::GREEN);
        let still = OwnColors { moves: false, ..own };
        assert_eq!(still.at(0.4), still.at(0.0));
    }

    #[test]
    fn only_rustcords_own_folder_is_read() {
        assert!(file_of("https://example.com/a.png").is_none());
        assert!(file_of("own-background:../secret").is_none());
        assert!(file_of("own-background:C:\\secret").is_none());
        assert!(file_of("own-background:").is_none());
    }
}
