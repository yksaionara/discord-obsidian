//! "Customise Look": a name, name colour and picture of your own for somebody (or for
//! yourself), on this computer. Everything that names or draws a person asks
//! `discord::looks`, which [`apply`] fills from the preferences. Nothing of it is sent to
//! Discord, and nobody else sees it.

use super::button::{Button, Size};
use super::guild_menu::{self, footer, primary, secondary};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{medium, overlay, rgb};
use discord::model::{Id, User};
use eframe::egui::{self, pos2, vec2, Align2, CursorIcon, FontId, Key, Rect, RichText, Rounding, Sense, Stroke, Ui};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

/// The user menus' row.
pub(super) const LABEL: &str = "Customise Look";
/// The addresses of kept pictures, for the picture loader (`net_images`).
pub const SCHEME: &str = "look:";
/// As long as Discord lets a display name be.
const MAX_NAME: usize = 32;
/// Pictures are kept this wide and high: the largest avatar RustCord draws, at 150% zoom.
const PICTURE_PX: u32 = 240;
/// A picture file larger than this isn't taken.
const MAX_BYTES: u64 = 24 * 1024 * 1024;

/// How somebody looks here, as the preferences keep it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PersonLook {
    pub name: String,
    /// 0xRRGGBB, in place of their role's colour.
    pub color: Option<u32>,
    /// The picture's file in [`dir`]; empty for their own picture.
    pub picture: String,
}

impl PersonLook {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The dialog while it is up.
pub struct LookDialog {
    user: User,
    look: PersonLook,
    /// The colour as typed ("#1abc9c").
    hex: String,
    /// A picture chosen here and not saved yet: its file's contents, and how it looks.
    chosen: Option<(Vec<u8>, egui::TextureHandle)>,
    /// The chosen file while it is read and cut to size, on a thread.
    reading: Option<Receiver<Result<Picture, String>>>,
}

/// A picture cut to size: as a PNG, and its pixels.
pub(super) type Picture = (Vec<u8>, egui::ColorImage);

fn dir() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("looks"))
}

/// The file behind a kept picture's address; None for any other address.
pub fn file_of(uri: &str) -> Option<PathBuf> {
    let name = name_of(uri)?;
    Some(dir()?.join(name))
}

/// Its name in that folder, never a way out of it.
fn name_of(uri: &str) -> Option<&str> {
    let name = uri.strip_prefix(SCHEME)?;
    let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.')) && !name.starts_with('.');
    (plain && !name.is_empty()).then_some(name)
}

/// Keeps a chosen picture in a file; its name. (A new one each time: the
/// picture before it may still be on screen.)
pub(super) fn keep_picture(whose: &str, png: &[u8]) -> Result<String, String> {
    let dir = dir().ok_or_else(|| tr("Discord Obsidian couldn't write that file.").to_owned())?;
    let name = format!("{whose}-{}.png", chrono::Utc::now().timestamp_millis());
    std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(&name), png)).map_err(|e| e.to_string())?;
    Ok(name)
}

/// Removes a kept picture that nothing uses any more.
pub(super) fn forget_picture(name: &str) {
    if let Some(file) = file_of(&format!("{SCHEME}{name}")) {
        let _ = std::fs::remove_file(file);
    }
}

/// The looks in the preferences, for everything that shows people.
pub fn apply(looks: &BTreeMap<u64, PersonLook>) {
    discord::looks::set(looks.iter().map(|(user, look)| {
        // (A picture whose file is gone, say in settings brought from another computer: theirs.)
        let picture = (!look.picture.is_empty()).then(|| format!("{SCHEME}{}", look.picture)).filter(|uri| file_of(uri).is_some_and(|f| f.is_file()));
        (Id(*user), Some(look.name.clone()), look.color, picture)
    }));
}

/// The middle square of the picture at `path`, at most [`PICTURE_PX`] wide.
fn read_picture(path: &Path) -> Result<Picture, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_BYTES {
        return Err(trf("it is larger than {n} MB", &[("n", &(MAX_BYTES / 1024 / 1024))]));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let decode = || crate::net_images::decode_limited(&bytes).map_err(|_| tr("it isn't a picture Discord Obsidian can show").to_owned());
    let picture = crate::net_images::survive_panic("chosen picture", decode)?;
    let side = picture.width().min(picture.height());
    let square = picture.crop_imm((picture.width() - side) / 2, (picture.height() - side) / 2, side, side);
    let square = if side > PICTURE_PX { square.resize_exact(PICTURE_PX, PICTURE_PX, image::imageops::FilterType::Lanczos3) } else { square };
    let rgba = square.to_rgba8();
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    let pixels = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
    Ok((png, pixels))
}

/// "#1abc9c", "1abc9c" or "#abc" as a colour.
fn parse_hex(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(value),
        3 => Some([value >> 8, (value >> 4) & 15, value & 15].iter().fold(0, |all, digit| (all << 8) | (digit * 17))),
        _ => None,
    }
}

impl RustCord {
    pub fn open_person_look(&mut self, user: User) {
        let look = self.prefs.looks.get(&user.id.0).cloned().unwrap_or_default();
        let hex = look.color.map(|c| format!("#{c:06x}")).unwrap_or_default();
        self.person_look = Some(LookDialog { user, look, hex, chosen: None, reading: None });
    }

    pub(super) fn person_look_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.person_look.take() else { return };
        let t = self.theme.clone();
        match dialog.reading.as_ref().map(Receiver::try_recv) {
            Some(Ok(Ok((png, pixels)))) => {
                dialog.chosen = Some((png, ctx.load_texture("chosen-look", pixels, egui::TextureOptions::LINEAR)));
                dialog.reading = None;
            }
            Some(Ok(Err(e))) => {
                self.toast(trf("Couldn't use this picture: {error}", &[("error", &e)]), true);
                dialog.reading = None;
            }
            Some(Err(TryRecvError::Disconnected)) => dialog.reading = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        let had = self.prefs.looks.contains_key(&dialog.user.id.0);
        let (mut save, mut cancel, mut reset) = (false, false, false);
        let sub = "Only you see it, on this PC. Discord isn't told.";
        let out = guild_menu::dialog(ctx, &t, LABEL, Some(sub), 440.0, |ui| {
            preview(ui, &t, &dialog);
            ui.add_space(16.0);
            super::settings::field_label(ui, &t, "Name");
            let hint = dialog.user.real_name().to_owned();
            let field = super::compose_tools::form_input(ui, &t, &mut dialog.look.name, &hint, MAX_NAME, egui::Id::new("look_name"));
            if ui.memory(|m| m.focused().is_none()) && dialog.reading.is_none() {
                field.request_focus();
            }
            ui.add_space(16.0);
            super::settings::field_label(ui, &t, "Name Colour");
            colors(ui, &t, &mut dialog);
            ui.add_space(16.0);
            super::settings::field_label(ui, &t, "Picture");
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let choose = ui.add_enabled_ui(dialog.reading.is_none(), |ui| Button::secondary("Choose a Picture…").size(Size::Sm).show(ui, &t)).inner;
                if choose.clicked() {
                    dialog.reading = choose_picture(ui.ctx());
                }
                let any = dialog.chosen.is_some() || !dialog.look.picture.is_empty();
                if any && Button::secondary("Remove").size(Size::Sm).show(ui, &t).clicked() {
                    dialog.chosen = None;
                    dialog.look.picture.clear();
                }
            });
            ui.add_space(24.0);
            let ok = dialog.reading.is_none() && (dialog.hex.trim().is_empty() || parse_hex(&dialog.hex).is_some());
            footer(ui, |ui| {
                save = ui.add_enabled_ui(ok, |ui| primary(ui, &t, "Save").clicked()).inner || (ok && ui.input(|i| i.key_pressed(Key::Enter)));
                cancel = secondary(ui, &t, "Cancel").clicked();
                reset = had && secondary(ui, &t, "Reset").clicked();
            });
        });
        if reset {
            self.set_person_look(dialog.user.id, PersonLook::default(), None);
        } else if save {
            dialog.look.color = parse_hex(&dialog.hex);
            dialog.look.name = dialog.look.name.trim().to_owned();
            self.set_person_look(dialog.user.id, dialog.look, dialog.chosen.map(|(png, _)| png));
        } else if !cancel && !out {
            self.person_look = Some(dialog);
        }
    }

    /// Keeps `look` for `user` (an empty one forgets them), with a new picture if there is one.
    fn set_person_look(&mut self, user: Id, mut look: PersonLook, picture: Option<Vec<u8>>) {
        let before = self.prefs.looks.get(&user.0).map(|l| l.picture.clone()).unwrap_or_default();
        if let Some(png) = picture {
            match keep_picture(&user.to_string(), &png) {
                Ok(name) => look.picture = name,
                Err(e) => self.toast(trf("Couldn't use this picture: {error}", &[("error", &e)]), true),
            }
        }
        if !before.is_empty() && before != look.picture {
            forget_picture(&before);
        }
        if look.is_empty() {
            self.prefs.looks.remove(&user.0);
        } else {
            self.prefs.looks.insert(user.0, look);
        }
        self.save_prefs();
        apply(&self.prefs.looks);
    }
}

/// Asks for a picture and reads it on a thread; None when nothing was chosen.
pub(super) fn choose_picture(ctx: &egui::Context) -> Option<Receiver<Result<Picture, String>>> {
    let filter = ["png", "jpg", "jpeg", "webp", "gif", "bmp"];
    let path = crate::file_dialog::new().set_title(tr("Choose a Picture")).add_filter(tr("Pictures"), &filter).pick_file()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("rustcord-look-picture".into())
        .spawn(move || {
            let _ = tx.send(read_picture(&path));
            ctx.request_repaint();
        })
        .ok()?;
    Some(rx)
}

/// How they will look, with their username under it.
fn preview(ui: &mut Ui, t: &crate::style::Theme, dialog: &LookDialog) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 72.0), Sense::hover());
    ui.painter().rect_filled(row, 8.0, t.bg_tertiary);
    let av = Rect::from_center_size(pos2(row.left() + 40.0, row.center().y), vec2(48.0, 48.0));
    let name = Some(dialog.look.name.trim()).filter(|n| !n.is_empty()).unwrap_or(dialog.user.real_name());
    match &dialog.chosen {
        Some((_, picture)) => egui::Image::new((picture.id(), av.size())).rounding(Rounding::same(24.0)).paint_at(ui, av),
        None => {
            let url = if dialog.look.picture.is_empty() { dialog.user.real_avatar(128) } else { format!("{SCHEME}{}", dialog.look.picture) };
            super::paint_avatar(ui, av, Some(url), name);
        }
    }
    let p = ui.painter_at(row.with_max_x(row.right() - 12.0));
    let color = parse_hex(&dialog.hex).map_or(t.header_primary, rgb);
    let line = p.layout_no_wrap(name.to_owned(), medium(16.0), color);
    p.galley(pos2(av.right() + 12.0, row.center().y - 1.0 - line.size().y), line, color);
    p.text(pos2(av.right() + 12.0, row.center().y + 11.0), Align2::LEFT_CENTER, crate::streamer::username(&dialog.user), FontId::proportional(14.0), t.text_muted);
}

/// Discord's role colours to pick from, and any other as "#1abc9c". The first swatch is
/// the colour their role gives them.
fn colors(ui: &mut Ui, t: &crate::style::Theme, dialog: &mut LookDialog) {
    let now = parse_hex(&dialog.hex);
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 60.0), Sense::hover());
    let swatches = std::iter::once(None).chain(super::server_settings::ROLE_COLORS.into_iter().map(Some));
    for (i, color) in swatches.enumerate() {
        // Eleven in a row.
        let at = area.min + vec2((i % 11) as f32 * 28.0 + 12.0, (i / 11) as f32 * 32.0 + 14.0);
        let r = Rect::from_center_size(at, vec2(24.0, 24.0));
        let label = color.map_or_else(|| tr("Default").to_owned(), |c| format!("#{c:06x}"));
        let resp = ui.interact(r, egui::Id::new(("look_color", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        super::a11y(&resp, egui::WidgetType::Button, &label);
        let p = ui.painter();
        match color {
            Some(c) => _ = p.rect_filled(r, 6.0, rgb(c)),
            None => {
                p.rect(r, 6.0, overlay(0.08), Stroke::new(1.0_f32, overlay(0.2)));
                p.line_segment([r.left_bottom() + vec2(5.0, -5.0), r.right_top() + vec2(-5.0, 5.0)], Stroke::new(2.0_f32, t.danger));
            }
        }
        let chosen = now == color && (color.is_some() || dialog.hex.trim().is_empty());
        if chosen || resp.hovered() {
            p.rect_stroke(r.expand(2.5), 8.0, Stroke::new(2.0_f32, if chosen { t.header_primary } else { overlay(0.3) }));
        }
        if resp.on_hover_text(label).clicked() {
            dialog.hex = color.map(|c| format!("#{c:06x}")).unwrap_or_default();
        }
    }
    // Beside them, any colour as text.
    let field = Rect::from_min_size(pos2(area.left() + 11.0 * 28.0 + 12.0, area.top() + 10.0), vec2(area.right() - area.left() - 11.0 * 28.0 - 12.0, 40.0));
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(field), |ui| {
        super::compose_tools::form_input(ui, t, &mut dialog.hex, "#1abc9c", 7, egui::Id::new("look_hex"));
    });
    if !dialog.hex.trim().is_empty() && now.is_none() {
        ui.label(RichText::new(tr("Write a colour as #1abc9c.")).size(12.0).color(t.danger));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_read_as_people_write_them() {
        assert_eq!(parse_hex("#1abc9c"), Some(0x1abc9c));
        assert_eq!(parse_hex(" 1ABC9C "), Some(0x1abc9c));
        assert_eq!(parse_hex("#f80"), Some(0xff8800));
        for wrong in ["", "#", "#12345", "red", "#+12345"] {
            assert_eq!(parse_hex(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn only_rustcords_own_pictures_are_read() {
        assert_eq!(name_of("look:123-456.png"), Some("123-456.png"));
        for other in ["https://cdn.discordapp.com/avatars/1/2.png", "look:", "look:../prefs.json", "look:..", "look:C:x.png", "look:a/b.png", "look:.hidden"] {
            assert_eq!(name_of(other), None, "{other}");
        }
    }

    #[test]
    fn a_chosen_picture_is_cut_to_a_small_square() {
        let file = std::env::temp_dir().join(format!("rustcord-look-{}.png", std::process::id()));
        let wide = image::RgbaImage::from_fn(900, 300, |x, _| image::Rgba(if (300..600).contains(&x) { [255, 0, 0, 255] } else { [0, 0, 255, 255] }));
        wide.save(&file).unwrap();
        let (png, pixels) = read_picture(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(pixels.size, [PICTURE_PX as usize; 2]);
        // The middle, not a squeezed whole.
        assert!(pixels.pixels.iter().all(|p| *p == egui::Color32::RED));
        assert_eq!(image::load_from_memory(&png).unwrap().width(), PICTURE_PX);
    }
}
