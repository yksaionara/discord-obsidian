//! Alternate app icons (Settings → Appearance → App Icon).
//!
//! Icons are declared in `assets/app-icons/icons.json` with separate `macos`
//! (512 px) and `windows-and-linux` (256 px) pictures, and for Windows also a
//! `windows-ico` with every size from 16 to 256 px, which goes into the .exe:
//! Windows shows it on the window, in the tray and on shortcuts. `build.rs`
//! embeds only the files for the target OS and generates `ALL`, so adding new
//! icons requires no Rust changes.

use eframe::egui::{self, pos2, vec2, Align2, Color32, Rect, Sense, Stroke, TextureHandle, TextureOptions, Ui};

use super::own_icon;
use crate::style::{icon, icon_font, Theme};

pub const DEFAULT_ID: &str = "default";

/// One entry from `assets/app-icons/icons.json` for the current target OS.
pub struct AppIconSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub uri: &'static str,
    pub bytes: &'static [u8],
    /// Which of the exe's icons it is (rustcord.rc); 1 is the exe's own.
    #[cfg(windows)]
    pub resource: u16,
    /// The .ico it's in instead, when it's not one of the exe's (own_icon.rs).
    #[cfg(windows)]
    pub file: Option<&'static str>,
    /// True when the embedded PNG carries the macOS Dock grid padding
    /// (a squircle of 80 % on a see-through canvas), so the picker crops its
    /// preview to match Default inside the card.
    pub padded: bool,
}

include!(concat!(env!("OUT_DIR"), "/app_icons.rs"));

impl AppIconSpec {
    pub fn display_name(&self) -> String {
        crate::i18n::tr(self.name).to_string()
    }

    pub fn is_default(&self) -> bool {
        self.id == DEFAULT_ID
    }

    /// Its place among the exe's icons as a shortcut names it: the first, or
    /// (below 0) the one with that resource number.
    #[cfg(windows)]
    pub fn shortcut_index(&self) -> i32 {
        if self.is_default() { 0 } else { -i32::from(self.resource) }
    }

    /// Where the picture is, without the room around it.
    pub fn preview_uv(&self) -> Rect {
        if self.padded {
            // Apple's grid: 824 of 1024 px, in the middle.
            Rect::from_min_max(pos2(100.0 / 1024.0, 100.0 / 1024.0), pos2(924.0 / 1024.0, 924.0 / 1024.0))
        } else {
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
        }
    }
}

/// The default icon entry from `icons.json`.
pub fn default_spec() -> &'static AppIconSpec {
    ALL.iter().find(|s| s.id == DEFAULT_ID).unwrap_or(&ALL[0])
}

/// Saved app icon id in `prefs.json`: one that comes with RustCord, or a
/// colour or picture of yours (see own_icon.rs). Unknown ids fall back to `"default"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIcon(String);

impl Default for AppIcon {
    fn default() -> Self {
        Self(DEFAULT_ID.to_string())
    }
}

impl AppIcon {
    pub fn from_id(id: &str) -> Self {
        if own_icon::known(id) {
            return Self(id.to_owned());
        }
        Self(ALL.iter().find(|s| s.id == id).map_or(DEFAULT_ID, |s| s.id).to_string())
    }

    pub fn id(&self) -> &str {
        &self.0
    }

    pub fn spec(&self) -> &'static AppIconSpec {
        ALL.iter().find(|s| s.id == self.0).or_else(|| own_icon::spec(&self.0)).unwrap_or_else(default_spec)
    }

    pub fn is_default(&self) -> bool {
        self.spec().is_default()
    }

    /// Decoded RGBA image for eframe / winit's window icon.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn icon_data(&self) -> egui::IconData {
        match image::load_from_memory(self.spec().bytes) {
            Ok(img) => {
                let rgba = img.to_rgba8();
                egui::IconData { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() }
            }
            Err(_) => egui::IconData::default(),
        }
    }

    /// The same for a window that is open: decoded once for each icon picked.
    #[cfg(target_os = "linux")]
    pub fn window_icon(&self) -> std::sync::Arc<egui::IconData> {
        type Made = Option<(&'static str, std::sync::Arc<egui::IconData>)>;
        static MADE: std::sync::Mutex<Made> = std::sync::Mutex::new(None);
        let id = self.spec().id;
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        match &*made {
            Some((of, icon)) if *of == id => icon.clone(),
            _ => made.insert((id, std::sync::Arc::new(self.icon_data()))).1.clone(),
        }
    }
}

impl serde::Serialize for AppIcon {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for AppIcon {
    /// An icon this version doesn't know (saved by a newer RustCord) reads as
    /// Default instead of making the whole prefs file unreadable.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(v.as_str().map(AppIcon::from_id).unwrap_or_default())
    }
}

fn paint_spec(ui: &Ui, spec: &AppIconSpec, at: Rect) {
    egui::Image::new(egui::ImageSource::Bytes {
        uri: spec.uri.into(),
        bytes: egui::load::Bytes::Static(spec.bytes),
    })
    .uv(spec.preview_uv())
    .paint_at(ui, at);
}

/// RustCord's icon in `c`, at the size of a card. `slot`: the card's; another
/// colour in it takes the texture's place.
fn paint_colour(ui: &Ui, slot: usize, c: own_icon::Rgb, at: Rect) {
    let px = (at.width() * ui.ctx().pixels_per_point()).round().max(1.0) as u32;
    let id = egui::Id::new(("app_icon_colour", slot));
    let kept: Option<(own_icon::Rgb, u32, TextureHandle)> = ui.data(|d| d.get_temp(id));
    let texture = match kept {
        Some((of, n, texture)) if (of, n) == (c, px) => texture,
        _ => {
            let Some(picture) = own_icon::preview(c, px) else { return };
            let texture = ui.ctx().load_texture(format!("app-icon-colour-{slot}"), picture, TextureOptions::LINEAR);
            ui.data_mut(|d| d.insert_temp(id, (c, px, texture.clone())));
            texture
        }
    };
    ui.painter().image(texture.id(), at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

/// Settings → Appearance → App Icon: square cards using the same frame,
/// hover highlight, accent ring and checkmark badge as UI Themes: the icons
/// that come with RustCord, other colours of it, and a colour or a picture of
/// yours. What was picked, or why a picture can't be used.
pub fn picker(ui: &mut Ui, t: &Theme, selected: &AppIcon) -> Option<Result<AppIcon, String>> {
    const GAP: f32 = 16.0;
    let current = selected.id();
    let colour = own_icon::color_of(current);
    let own_colour = colour.filter(|c| own_icon::COLORS.iter().all(|(_, of)| of != c));
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        for spec in ALL {
            let on = spec.id == current;
            if card(ui, t, &spec.display_name(), on, |ui, at| paint_spec(ui, spec, at)).clicked() && !on {
                picked = Some(Ok(AppIcon::from_id(spec.id)));
            }
        }
        for (i, (name, c)) in own_icon::COLORS.iter().enumerate() {
            let on = colour == Some(*c);
            if card(ui, t, crate::i18n::tr(name), on, |ui, at| paint_colour(ui, i, *c, at)).clicked() && !on {
                picked = Some(Ok(AppIcon::from_id(&own_icon::color_id(*c))));
            }
        }
        // (With the accent's colour to begin with.)
        let c = own_colour.unwrap_or([t.accent.r(), t.accent.g(), t.accent.b()]);
        if card(ui, t, crate::i18n::tr("Own Colour"), own_colour.is_some(), |ui, at| paint_colour(ui, usize::MAX, c, at)).clicked() && own_colour.is_none() {
            picked = Some(Ok(AppIcon::from_id(&own_icon::color_id(c))));
        }
        let own_picture = own_icon::is_picture(current);
        let clicked = card(ui, t, crate::i18n::tr("Own Picture…"), own_picture, |ui, at| {
            if own_picture {
                paint_spec(ui, selected.spec(), at);
            } else {
                ui.painter().text(at.center(), Align2::CENTER_CENTER, icon::IMAGE_PLUS, icon_font(32.0), t.interactive_normal);
            }
        })
        .clicked();
        if clicked {
            let filter = ["png", "jpg", "jpeg", "webp", "gif", "bmp"];
            let file = crate::file_dialog::new().set_title(crate::i18n::tr("Choose a Picture")).add_filter(crate::i18n::tr("Pictures"), &filter).pick_file();
            picked = file.map(|path| own_icon::take(&path).map(|id| AppIcon::from_id(&id)));
        }
    });
    if let Some(now) = own_colour {
        ui.add_space(GAP);
        ui.horizontal(|ui| {
            ui.set_height(32.0);
            ui.label(egui::RichText::new(crate::i18n::tr("Colour")).font(crate::style::medium(14.0)).color(t.header_primary));
            ui.add_space(4.0);
            ui.spacing_mut().interact_size = vec2(48.0, 32.0);
            // (Made and saved when the picker is let go, not on each step.)
            let id = egui::Id::new("app_icon_own_colour");
            let mut c = ui.data(|d| d.get_temp(id)).unwrap_or(now);
            if egui::color_picker::color_edit_button_srgb(ui, &mut c).changed() {
                ui.data_mut(|d| d.insert_temp(id, c));
            }
            if c != now && ui.input(|i| !i.pointer.any_down()) {
                ui.data_mut(|d| d.remove::<own_icon::Rgb>(id));
                picked = Some(Ok(AppIcon::from_id(&own_icon::color_id(c))));
            }
        });
    }
    picked
}

fn card(ui: &mut Ui, t: &Theme, name: &str, selected: bool, picture: impl FnOnce(&Ui, Rect)) -> egui::Response {
    let size = 84.0;
    let name_galley = ui.painter().layout(name.to_owned(), crate::style::medium(14.0), t.header_primary, size);
    let height = size + 8.0 + name_galley.size().y;
    let (rect, resp) = ui.allocate_exact_size(vec2(size, height), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let frame = Rect::from_min_size(rect.min, vec2(size, size));
    let preview = frame.shrink(10.0);
    super::a11y(&resp, egui::WidgetType::RadioButton, name);
    let p = ui.painter();
    p.rect_filled(frame, 8.0, t.bg_secondary_alt);
    picture(ui, preview);
    if hover > 0.0 && !selected {
        p.rect_filled(frame.shrink(1.0), 7.0, Color32::from_white_alpha((10.0 * hover) as u8));
    }
    let stroke = if selected {
        Stroke::new(2.0_f32, t.accent)
    } else {
        Stroke::new(1.0_f32, crate::style::overlay(0.24).lerp_to_gamma(t.interactive_hover, hover))
    };
    p.rect_stroke(frame, 8.0, stroke);
    if selected {
        let c = frame.right_top() + vec2(-2.0, 2.0);
        p.circle_filled(c, 10.0, t.accent);
        p.text(c, Align2::CENTER_CENTER, icon::CHECK, icon_font(11.0), Color32::WHITE);
    }
    let name_at = pos2(rect.center().x - name_galley.size().x / 2.0, frame.bottom() + 8.0);
    p.galley(name_at, name_galley, t.header_primary);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_app_icons_round_trip() {
        for spec in ALL {
            let icon = AppIcon::from_id(spec.id);
            let saved = serde_json::to_string(&icon).unwrap();
            assert_eq!(serde_json::from_str::<AppIcon>(&saved).unwrap(), icon);
            assert!(image::load_from_memory(spec.bytes).is_ok_and(|p| p.width() <= 512), "no PNG of 512 px at most for {}", spec.id);
        }
        assert_eq!(AppIcon::from_id("unknown"), AppIcon::default());
        assert_eq!(serde_json::from_str::<AppIcon>("\"unknown\"").unwrap(), AppIcon::default());
        assert_eq!(serde_json::from_str::<AppIcon>("123").unwrap(), AppIcon::default());
    }
}
