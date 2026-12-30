//! Settings → Appearance → Theme, the finer parts of a look of your own: every colour by
//! itself, any font on this computer, and the whole look as a line of text for a friend.
//! Nothing of it is sent to Discord.

use super::button::{icon_button, Button, Size};
use super::own_look::{color_button, OwnColors};
use super::select::{self, Select};
use super::settings::{note, subheading};
use crate::app::RustCord;
use crate::i18n::tr;
use crate::style::{icon, Theme};
use base64::Engine;
use eframe::egui::{self, Color32, RichText, Ui};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The colours that can be changed one by one, by the name each is kept under.
const PARTS: [(&str, &str); 19] = [
    ("chat", "Chat"),
    ("channel-list", "Channel list"),
    ("server-list", "Server list"),
    ("menus", "Menus"),
    ("cards", "Windows and cards"),
    ("message-box", "Message box"),
    ("call", "Behind a call"),
    ("hover", "Row under the pointer"),
    ("selected", "Selected row"),
    ("message-hover", "Message under the pointer"),
    ("mention", "Messages that mention you"),
    ("lines", "Lines"),
    ("text", "Text"),
    ("titles", "Names and titles"),
    ("quiet-text", "Quiet text"),
    ("channel-names", "Channel names"),
    ("icons", "Icons"),
    ("links", "Links"),
    ("red", "Warnings"),
];
/// Those of [`PARTS`] that are whole surfaces: a colour theme's gradient would cover them.
const SURFACES: [&str; 3] = ["chat", "channel-list", "server-list"];

/// Your own colours for single parts, by [`PARTS`]' names.
pub type Palette = BTreeMap<String, [u8; 3]>;

fn part<'a>(theme: &'a mut Theme, name: &str) -> Option<&'a mut Color32> {
    Some(match name {
        "chat" => &mut theme.bg_primary,
        "channel-list" => &mut theme.bg_secondary,
        "server-list" => &mut theme.bg_tertiary,
        "menus" => &mut theme.bg_floating,
        "cards" => &mut theme.surface_high,
        "message-box" => &mut theme.input_bg,
        "call" => &mut theme.call_bg,
        "hover" => &mut theme.bg_hover,
        "selected" => &mut theme.bg_selected,
        "message-hover" => &mut theme.bg_message_hover,
        "mention" => &mut theme.bg_mentioned,
        "lines" => &mut theme.border_subtle,
        "text" => &mut theme.text_normal,
        "titles" => &mut theme.header_primary,
        "quiet-text" => &mut theme.text_muted,
        "channel-names" => &mut theme.channel_default,
        "icons" => &mut theme.interactive_normal,
        "links" => &mut theme.text_link,
        "red" => &mut theme.danger,
        _ => return None,
    })
}

/// `theme` with your own colours for single parts.
pub fn paint_over(theme: &mut Theme, own: &Palette) {
    for (name, [r, g, b]) in own {
        let color = Color32::from_rgb(*r, *g, *b);
        if let Some(part) = part(theme, name) {
            *part = color;
        }
        match name.as_str() {
            // (The subtitles beside it, and the panel at the foot of the channel list.)
            "quiet-text" => theme.header_secondary = color,
            "channel-list" => theme.bg_secondary_alt = color,
            _ => {}
        }
        if SURFACES.contains(&name.as_str()) {
            theme.gradient = None;
        }
    }
}

/// A whole look, as it is given to somebody. (Theme files and pictures aren't part of it.)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Look {
    /// Which of Discord's dark themes it is laid over (`style::PRESETS`).
    base: String,
    /// The colour theme, as `LocalPrefs::theme_color` keeps it.
    #[serde(skip_serializing_if = "Option::is_none")]
    theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    colors: Option<OwnColors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent: Option<[u8; 3]>,
    #[serde(skip_serializing_if = "Palette::is_empty")]
    parts: Palette,
    #[serde(skip_serializing_if = "String::is_empty")]
    font: String,
}

/// What a look given as text begins with.
const PREFIX: &str = "rustcord-look:";
/// Longer text isn't a look.
const MAX_TEXT: usize = 8 * 1024;
/// Fonts' names are shorter than this.
const MAX_FONT_NAME: usize = 100;

impl Look {
    fn to_text(&self) -> String {
        let json = serde_json::to_vec(self).unwrap_or_default();
        format!("{PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json))
    }

    /// A look somebody sent, with nothing in it RustCord doesn't know.
    fn from_text(text: &str) -> Option<Self> {
        // (Copied out of a message, it may have ` or a sentence round it.)
        let code = text.split(PREFIX).nth(1)?.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_')).next()?;
        if code.is_empty() || code.len() > MAX_TEXT {
            return None;
        }
        let json = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(code).ok()?;
        let mut look: Self = serde_json::from_slice(&json).ok()?;
        look.parts.retain(|name, _| PARTS.iter().any(|(known, _)| known == name));
        look.font = look.font.trim().chars().take(MAX_FONT_NAME).collect();
        let known = |theme: &str| theme == super::own_look::CHOICE || theme == crate::rgb::CHOICE || theme.is_empty() || theme.strip_prefix("preset:").is_some_and(|id| id.parse::<u32>().is_ok());
        look.theme = look.theme.filter(|theme| known(theme));
        look.colors = look.colors.and_then(OwnColors::checked);
        Some(look)
    }
}

impl RustCord {
    /// Every colour by itself, over any theme.
    pub(super) fn own_parts_ui(&mut self, ui: &mut Ui, t: &Theme) {
        ui.add_space(16.0);
        subheading(ui, t, "Single Colours");
        note(ui, t, "Change one colour at a time, over whatever theme is picked.");
        ui.add_space(4.0);
        let shown = egui::Id::new("own_parts_shown");
        let open = ui.data(|d| d.get_temp::<bool>(shown)).unwrap_or(!self.prefs.own_parts.is_empty());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::secondary(if open { "Hide Colours" } else { "Show Colours" }).size(Size::Sm).show(ui, t).clicked() {
                ui.data_mut(|d| d.insert_temp(shown, !open));
            }
            if !self.prefs.own_parts.is_empty() && Button::secondary("Reset All").size(Size::Sm).show(ui, t).clicked() {
                self.prefs.own_parts.clear();
                self.apply_theme();
                self.save_prefs();
            }
        });
        if !open {
            return;
        }
        ui.add_space(8.0);
        let mut now = self.theme.clone();
        let mut changed = false;
        ui.columns(2, |columns| {
            for (i, (name, label)) in PARTS.iter().enumerate() {
                // Down the left column, then the right one.
                let ui = &mut columns[i / PARTS.len().div_ceil(2)];
                ui.horizontal(|ui| {
                    ui.set_height(40.0);
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let own = self.prefs.own_parts.get(*name).copied();
                    let shown = part(&mut now, name).map_or(Color32::TRANSPARENT, |c| *c);
                    let mut color = own.unwrap_or([shown.r(), shown.g(), shown.b()]);
                    if color_button(ui, &mut color) {
                        self.prefs.own_parts.insert((*name).to_owned(), color);
                        changed = true;
                    }
                    ui.add(egui::Label::new(RichText::new(tr(label)).size(14.0).color(t.text_normal)).truncate());
                    if own.is_some() && icon_button(ui, t, icon::X_SMALL, Size::Xs, "Reset").on_hover_text(tr("Reset")).clicked() {
                        self.prefs.own_parts.remove(*name);
                        changed = true;
                    }
                });
            }
        });
        if changed {
            self.apply_theme();
        }
        self.save_after_drag(ui, "own_parts", changed);
    }

    /// Saves the preferences once what was `changed` is let go: the colour picker changes
    /// its colour on every frame of a drag.
    pub(super) fn save_after_drag(&self, ui: &Ui, what: &'static str, changed: bool) {
        let unsaved = egui::Id::new(("unsaved", what));
        let changed = changed || ui.data(|d| d.get_temp::<bool>(unsaved)).unwrap_or(false);
        let save = changed && ui.input(|i| !i.pointer.any_down());
        ui.data_mut(|d| d.insert_temp(unsaved, changed && !save));
        if save {
            self.save_prefs();
        }
    }

    /// The font RustCord writes with.
    pub(super) fn own_font_ui(&mut self, ui: &mut Ui, t: &Theme) {
        ui.add_space(16.0);
        subheading(ui, t, "Font");
        note(ui, t, "Any font installed on this PC, in place of Discord Obsidian's or a theme's.");
        ui.add_space(4.0);
        let search_id = egui::Id::new("own_font_search");
        let default = tr("Discord Obsidian's Own");
        let now = if self.prefs.own_font.is_empty() { default } else { self.prefs.own_font.as_str() };
        let mut pick: Option<String> = None;
        Select::from_id_salt("own_font").width(320.0).height(320.0).selected_text(now).show_ui(ui, |ui| {
            let Some(fonts) = crate::system_fonts::names(ui.ctx()) else {
                select::note(ui, tr("Looking for fonts…"));
                return;
            };
            let mut search = ui.data(|d| d.get_temp::<String>(search_id)).unwrap_or_default();
            super::compose_tools::form_input(ui, t, &mut search, tr("Search"), MAX_FONT_NAME, search_id.with("field"));
            ui.add_space(4.0);
            let wanted = search.trim().to_lowercase();
            ui.data_mut(|d| d.insert_temp(search_id, search));
            if wanted.is_empty() && select::option(ui, self.prefs.own_font.is_empty(), default).clicked() {
                pick = Some(String::new());
            }
            for name in fonts.iter().filter(|name| wanted.is_empty() || name.to_lowercase().contains(&wanted)) {
                if select::option(ui, *name == self.prefs.own_font, name).clicked() {
                    pick = Some(name.clone());
                }
            }
        });
        if let Some(font) = pick {
            ui.data_mut(|d| d.remove::<String>(search_id));
            self.prefs.own_font = font;
            self.apply_theme();
            self.save_prefs();
        }
        if let Some(status) = (!self.prefs.own_font.is_empty()).then(crate::style::theme_font_status).flatten() {
            ui.add_space(4.0);
            ui.label(RichText::new(status).size(12.0).color(t.text_muted));
        }
    }

    /// The whole look as a line of text: for a friend, or for another computer of yours.
    pub(super) fn share_look_ui(&mut self, ui: &mut Ui, t: &Theme) {
        ui.add_space(16.0);
        subheading(ui, t, "Share Your Look");
        note(ui, t, "Your theme, colours and font as one line of text to send to a friend, who pastes it here. Theme files and pictures aren't part of it.");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::secondary("Copy Look").size(Size::Sm).show(ui, t).clicked() {
                ui.ctx().copy_text(self.look().to_text());
                self.toast_success(tr("Copied. Paste it into a message."));
            }
            if Button::secondary("Paste Look").size(Size::Sm).show(ui, t).clicked() {
                match crate::clipboard::read_text().as_deref().and_then(Look::from_text) {
                    Some(look) => self.use_look(look),
                    None => self.toast(tr("The clipboard holds no look. Copy the whole line that begins with \"rustcord-look:\"."), true),
                }
            }
        });
    }

    fn look(&self) -> Look {
        let p = &self.prefs;
        let own = p.theme_color.as_deref() == Some(super::own_look::CHOICE);
        Look {
            base: self.rencord.theme.base.clone(),
            theme: p.theme_color.clone(),
            colors: own.then(|| p.own_colors.clone()),
            accent: p.own_accent,
            parts: p.own_parts.clone(),
            font: p.own_font.clone(),
        }
    }

    fn use_look(&mut self, look: Look) {
        let p = &mut self.prefs;
        p.theme_color = look.theme;
        if let Some(colors) = look.colors {
            p.own_colors = colors;
        }
        p.own_accent = look.accent;
        p.own_parts = look.parts;
        p.own_font = look.font;
        self.save_prefs();
        // (Applies the rest with it.)
        let base = crate::style::PRESETS.iter().find(|(id, _)| *id == look.base).map_or("dark", |(id, _)| *id);
        self.set_base_theme(base);
        self.toast_success(tr("This look is yours now."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_changes_the_theme() {
        let plain = Theme::preset("dark");
        for (name, _) in PARTS {
            let mut theme = plain.clone();
            paint_over(&mut theme, &Palette::from([(name.to_owned(), [1, 2, 3])]));
            assert_eq!(part(&mut theme, name).copied(), Some(Color32::from_rgb(1, 2, 3)), "{name}");
        }
        let mut theme = plain.clone();
        paint_over(&mut theme, &Palette::from([("something else".to_owned(), [1, 2, 3])]));
        assert_eq!(theme.bg_primary, plain.bg_primary);
    }

    #[test]
    fn a_look_survives_being_sent() {
        let look = Look {
            base: "onyx".into(),
            theme: Some("own".into()),
            colors: Some(OwnColors { colors: vec![[1, 2, 3], [4, 5, 6]], ..Default::default() }),
            accent: Some([7, 8, 9]),
            parts: Palette::from([("chat".to_owned(), [10, 11, 12])]),
            font: "Comic Sans MS".into(),
        };
        let text = look.to_text();
        assert_eq!(Look::from_text(&text), Some(look.clone()));
        assert_eq!(Look::from_text(&format!("try this: `{text}` it's great")), Some(look));
        assert_eq!(Look::from_text(&Look::default().to_text()), Some(Look::default()));
        for wrong in ["", "rustcord-look:", "rustcord-look:!!!", "rustcord-look:abcd", "hello"] {
            assert_eq!(Look::from_text(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn what_a_look_brings_is_checked() {
        let sent = |json: serde_json::Value| {
            let code = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.to_string());
            Look::from_text(&format!("{PREFIX}{code}")).unwrap()
        };
        let look = sent(serde_json::json!({
            "theme": "file:C:/x", "parts": { "chat": [1, 2, 3], "x": [1, 2, 3] }, "font": "a".repeat(500),
            "colors": { "colors": [], "angle": 1e9 },
        }));
        assert_eq!((look.theme, look.colors), (None, None));
        assert_eq!(look.parts, Palette::from([("chat".to_owned(), [1, 2, 3])]));
        assert_eq!(look.font.len(), MAX_FONT_NAME);
        let many = sent(serde_json::json!({ "colors": { "colors": vec![[1, 1, 1]; 50], "angle": 1e9, "strength": -5.0 } })).colors.unwrap();
        assert_eq!((many.colors.len(), many.angle, many.strength), (5, 360.0, 0.0));
    }
}
