//! Alternate app icons (Settings → Appearance → App Icon).
//!
//! Icons are declared in `assets/app-icons/icons.json` with separate `macos`
//! (512 px) and `windows-and-linux` (256 px) pictures, and for Windows also a
//! `windows-ico` with every size from 16 to 256 px, which goes into the .exe:
//! Windows shows it on the window, in the tray and on shortcuts. `build.rs`
//! embeds only the files for the target OS and generates `ALL`, so adding new
//! icons requires no Rust changes.

use eframe::egui::{self, pos2, vec2, Align2, Color32, Rect, Sense, Stroke, Ui};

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

    fn preview_uv(&self) -> Rect {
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

/// Saved app icon id in `prefs.json`. Unknown ids fall back to `"default"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIcon(String);

impl Default for AppIcon {
    fn default() -> Self {
        Self(DEFAULT_ID.to_string())
    }
}

impl AppIcon {
    pub fn from_id(id: &str) -> Self {
        Self(ALL.iter().find(|s| s.id == id).map_or(DEFAULT_ID, |s| s.id).to_string())
    }

    pub fn spec(&self) -> &'static AppIconSpec {
        ALL.iter().find(|s| s.id == self.0).unwrap_or_else(default_spec)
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
        s.serialize_str(self.spec().id)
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

/// Settings → Appearance → App Icon: square cards using the same frame,
/// hover highlight, accent ring and checkmark badge as UI Themes.
pub fn picker(ui: &mut Ui, t: &Theme, selected: &AppIcon) -> Option<AppIcon> {
    const GAP: f32 = 16.0;
    const SIZE: f32 = 84.0;
    let current = selected.spec().id;
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        for spec in ALL {
            let is_selected = spec.id == current;
            if card(ui, t, spec, is_selected, SIZE).clicked() && !is_selected {
                picked = Some(AppIcon::from_id(spec.id));
            }
        }
    });
    picked
}

fn card(ui: &mut Ui, t: &Theme, spec: &AppIconSpec, selected: bool, size: f32) -> egui::Response {
    let name = spec.display_name();
    let name_galley = ui.painter().layout(name, crate::style::medium(14.0), t.header_primary, size);
    let height = size + 8.0 + name_galley.size().y;
    let (rect, resp) = ui.allocate_exact_size(vec2(size, height), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let frame = Rect::from_min_size(rect.min, vec2(size, size));
    let preview = frame.shrink(10.0);
    let p = ui.painter();
    p.rect_filled(frame, 8.0, t.bg_secondary_alt);
    egui::Image::new(egui::ImageSource::Bytes {
        uri: spec.uri.into(),
        bytes: egui::load::Bytes::Static(spec.bytes),
    })
    .uv(spec.preview_uv())
    .paint_at(ui, preview);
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
