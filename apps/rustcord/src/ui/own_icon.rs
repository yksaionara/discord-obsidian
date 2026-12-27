//! App icons that don't come with RustCord: its own in any colour, and a
//! picture of yours (Settings → Appearance → App Icon). Each is made when it's
//! picked, and kept in RustCord's settings folder for the parts of the system
//! that read icons from files.

use super::app_icon::{AppIconSpec, ALL};
use crate::i18n::{tr, trf};
use image::{Rgba, RgbaImage};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub type Rgb = [u8; 3];

/// The colours offered beside the icons RustCord comes with.
pub const COLORS: [(&str, Rgb); 6] = [
    ("Red", [0xe5, 0x2b, 0x3a]),
    ("Yellow", [0xf5, 0xb9, 0x0b]),
    ("Green", [0x23, 0xa5, 0x5a]),
    ("Blue", [0x3b, 0x82, 0xf6]),
    ("Purple", [0x8b, 0x5c, 0xf6]),
    ("Pink", [0xec, 0x48, 0x99]),
];

/// What a picked colour or picture is saved as, before the colour or the
/// picture's name.
const COLOR: &str = "color:";
const PICTURE: &str = "own:";

/// The icon's side in pixels: what the icons that come with RustCord have.
const SIDE: u32 = if cfg!(target_os = "macos") { 512 } else { 256 };

pub fn color_id(c: Rgb) -> String {
    format!("{COLOR}{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// The colour `id` names, if it names one.
pub fn color_of(id: &str) -> Option<Rgb> {
    let hex = id.strip_prefix(COLOR).filter(|h| h.len() == 6)?;
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

/// The picture of yours `id` names.
fn picture_of(id: &str) -> Option<&str> {
    id.strip_prefix(PICTURE).filter(|name| name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn is_picture(id: &str) -> bool {
    picture_of(id).is_some()
}

/// Whether `id` can name an icon made here.
pub fn known(id: &str) -> bool {
    color_of(id).is_some() || is_picture(id)
}

fn dir() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("app-icon"))
}

/// The icon `id` names, made the first time it's asked for and then kept: you
/// pick a few at most. None when it can't be made (its picture is gone).
pub fn spec(id: &str) -> Option<&'static AppIconSpec> {
    static MADE: Mutex<Vec<(String, Option<&'static AppIconSpec>)>> = Mutex::new(Vec::new());
    let mut made = MADE.lock().ok()?;
    if let Some((_, spec)) = made.iter().find(|m| m.0 == id) {
        return *spec;
    }
    let spec = make(id);
    if spec.is_none() {
        log::warn!("app icon: the picked one can't be made, the usual one shows");
    }
    made.push((id.to_owned(), spec));
    spec
}

fn make(id: &str) -> Option<&'static AppIconSpec> {
    let picture = match color_of(id) {
        Some(c) => tinted(c)?,
        None => image::open(dir()?.join(format!("{}.png", picture_of(id)?))).ok()?.into_rgba8(),
    };
    let name = id.replace(':', "-");
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(Box::leak(Box::new(AppIconSpec {
        id: Box::leak(id.to_owned().into_boxed_str()),
        name: "",
        uri: Box::leak(format!("bytes://app-icon-{name}.png").into_boxed_str()),
        bytes: Box::leak(png.into_inner().into_boxed_slice()),
        #[cfg(windows)]
        resource: 0,
        #[cfg(windows)]
        file: Some(Box::leak(ico_file(&name, &picture)?.into_boxed_str())),
        padded: cfg!(target_os = "macos"),
    })))
}

/// RustCord's orange icon, whose orange can be any other colour.
fn orange() -> Option<RgbaImage> {
    let spec = ALL.iter().find(|s| s.id == "orange")?;
    Some(image::load_from_memory(spec.bytes).ok()?.into_rgba8())
}

/// `p` with its orange turned into `to`: what is white in it (the outline, a
/// highlight) stays, and so does the shading.
fn turned(p: Rgba<u8>, to: Rgb) -> Rgba<u8> {
    let [r, g, b, a] = p.0.map(f32::from);
    let white = r.min(g).min(b);
    let colour = (r.max(g).max(b) - white) / 255.0;
    let [r, g, b] = to.map(|c| (white + colour * f32::from(c)).round().min(255.0) as u8);
    Rgba([r, g, b, a as u8])
}

/// RustCord's icon in the colour `c`.
fn tinted(c: Rgb) -> Option<RgbaImage> {
    let mut icon = orange()?;
    icon.pixels_mut().for_each(|p| *p = turned(*p, c));
    Some(icon)
}

/// The same `n` pixels square, for the picker.
pub fn preview(c: Rgb, n: u32) -> Option<eframe::egui::ColorImage> {
    static SMALL: Mutex<Option<(u32, RgbaImage)>> = Mutex::new(None);
    let mut small = SMALL.lock().ok()?;
    if small.as_ref().is_none_or(|(of, _)| *of != n) {
        let whole = orange()?;
        // (The macOS ones have room around them, see `AppIconSpec::padded`.)
        let edge = if cfg!(target_os = "macos") { whole.width() * 100 / 1024 } else { 0 };
        let side = whole.width() - 2 * edge;
        *small = Some((n, resized(&image::imageops::crop_imm(&whole, edge, edge, side, side).to_image(), n)));
    }
    let (_, orange) = small.as_ref()?;
    let bytes: Vec<u8> = orange.pixels().flat_map(|p| turned(*p, c).0).collect();
    Some(eframe::egui::ColorImage::from_rgba_unmultiplied([n as usize; 2], &bytes))
}

/// `img` at `n`×`n`, its see-through parts lending no colour to the edges.
pub fn resized(img: &RgbaImage, n: u32) -> RgbaImage {
    let whole = image::Rgba32FImage::from_fn(img.width(), img.height(), |x, y| {
        let [r, g, b, a] = img.get_pixel(x, y).0.map(|v| f32::from(v) / 255.0);
        Rgba([r * a, g * a, b * a, a])
    });
    let small = image::imageops::resize(&whole, n, n, image::imageops::FilterType::CatmullRom);
    RgbaImage::from_fn(n, n, |x, y| {
        let [r, g, b, a] = small.get_pixel(x, y).0;
        let a = a.clamp(0.0, 1.0);
        let up = |v: f32| if a > 0.0 { (v / a * 255.0).round().clamp(0.0, 255.0) as u8 } else { 0 };
        Rgba([up(r), up(g), up(b), (a * 255.0).round() as u8])
    })
}

/// How much of the pixel at `x`, `y` a square `side` wide keeps when its
/// corners are rounded by `r`.
fn inside(x: u32, y: u32, side: f32, r: f32) -> f32 {
    let out = |v: u32| (r - (v as f32 + 0.5)).max(v as f32 + 0.5 - (side - r)).max(0.0);
    (r - out(x).hypot(out(y)) + 0.5).clamp(0.0, 1.0)
}

/// A picture as an icon: its middle square, with the corners rounded as other
/// apps' are unless it's cut out already. macOS keeps room around its icons.
fn as_icon(picture: &RgbaImage) -> RgbaImage {
    let side = picture.width().min(picture.height());
    let (x, y) = ((picture.width() - side) / 2, (picture.height() - side) / 2);
    let square = image::imageops::crop_imm(picture, x, y, side, side).to_image();
    // (Apple's grid: 824 of 1024 px.)
    let room = if cfg!(target_os = "macos") { SIDE * 100 / 1024 } else { 0 };
    let n = SIDE - 2 * room;
    let mut icon = resized(&square, n);
    let end = n - 1;
    let cut_out = [(0, 0), (end, 0), (0, end), (end, end)].iter().any(|&(x, y)| icon.get_pixel(x, y).0[3] < 250);
    if !cut_out {
        let round = n as f32 * if cfg!(target_os = "macos") { 0.225 } else { 0.18 };
        for (x, y, p) in icon.enumerate_pixels_mut() {
            p.0[3] = (f32::from(p.0[3]) * inside(x, y, n as f32, round)).round() as u8;
        }
    }
    let mut out = RgbaImage::new(SIDE, SIDE);
    image::imageops::replace(&mut out, &icon, i64::from(room), i64::from(room));
    out
}

/// A picture larger than this isn't taken.
const MAX_BYTES: u64 = 24 * 1024 * 1024;

/// Makes the picture at `path` an icon and keeps it. What it's saved as.
pub fn take(path: &Path) -> Result<String, String> {
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() > MAX_BYTES {
        return Err(trf("it is larger than {n} MB", &[("n", &(MAX_BYTES / 1024 / 1024))]));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let picture = crate::net_images::decode_limited(&bytes).map_err(|_| tr("it isn't a picture Discord Obsidian can show").to_owned())?;
    let icon = as_icon(&picture.into_rgba8());
    let hash = icon.as_raw().iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    let dir = dir().ok_or_else(|| tr("Discord Obsidian has no folder to keep it in").to_owned())?;
    let id = format!("{PICTURE}{hash:016x}");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    icon.save(dir.join(format!("{hash:016x}.png"))).map_err(|e| e.to_string())?;
    Ok(id)
}

/// Once `id` is the icon and nothing shows the ones before it: their files go.
pub fn forget_others(id: &str) {
    let Some(files) = dir().and_then(|d| std::fs::read_dir(d).ok()) else { return };
    let (picture, made) = (picture_of(id).unwrap_or("-"), id.replace(':', "-"));
    for f in files.flatten() {
        let path = f.path();
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        if name != picture && name != made {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The icon as a Windows .ico file in RustCord's folder: its path.
#[cfg(windows)]
fn ico_file(name: &str, picture: &RgbaImage) -> Option<String> {
    let dir = dir()?;
    let path = dir.join(format!("{name}.ico"));
    if !path.exists() {
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::write(&path, ico(picture)?).map_err(|e| log::warn!("app icon: couldn't keep it as a file ({e})")).ok()?;
    }
    Some(path.to_str()?.to_owned())
}

/// `picture` as an .ico with every size Windows shows an icon at. (The
/// 256 px one is a PNG in it, the smaller ones bitmaps, as Windows' own are.)
#[cfg(any(windows, test))]
fn ico(picture: &RgbaImage) -> Option<Vec<u8>> {
    const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
    let images: Vec<Vec<u8>> = SIZES.iter().map(|&n| {
        let img = resized(picture, n);
        if n == 256 {
            let mut png = std::io::Cursor::new(Vec::new());
            img.write_to(&mut png, image::ImageFormat::Png).ok()?;
            return Some(png.into_inner());
        }
        // A BITMAPINFOHEADER (twice as high: the mask counts), the rows from
        // the bottom up as BGRA, then a mask of one bit per pixel, empty.
        let mut out = Vec::new();
        out.extend(40u32.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend((n * 2).to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend([0u8; 24]);
        out.extend(img.rows().rev().flat_map(|row| row.flat_map(|p| [p[2], p[1], p[0], p[3]])));
        out.resize(out.len() + (n.div_ceil(32) * 4 * n) as usize, 0);
        Some(out)
    }).collect::<Option<_>>()?;
    let mut out = Vec::new();
    out.extend([0u8, 0, 1, 0]);
    out.extend((SIZES.len() as u16).to_le_bytes());
    let mut at = 6 + 16 * SIZES.len();
    for (n, image) in SIZES.iter().zip(&images) {
        // (A side of 256 is written as 0.)
        out.extend([*n as u8, *n as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((image.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += image.len();
    }
    out.extend(images.into_iter().flatten());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_names_are_read_back() {
        assert_eq!(color_of(&color_id([1, 0xab, 255])), Some([1, 0xab, 255]));
        for bad in ["color:", "color:12345", "color:1234567", "color:gggggg", "own:../secret", "own:12", "own:C:\\0123456789abc", "default"] {
            assert!(!known(bad), "{bad}");
        }
        assert!(known("own:0123456789abcdef"));
    }

    #[test]
    fn only_the_orange_turns() {
        let to = [0x23, 0xa5, 0x5a];
        assert_eq!(turned(Rgba([255, 0, 0, 255]), to).0, [0x23, 0xa5, 0x5a, 255]);
        assert_eq!(turned(Rgba([255, 255, 255, 128]), to).0, [255, 255, 255, 128]);
        assert_eq!(turned(Rgba([0, 0, 0, 255]), to).0, [0, 0, 0, 255]);
        assert!(COLORS.iter().all(|(_, c)| tinted(*c).is_some()));
    }

    #[test]
    fn a_picture_becomes_a_rounded_square() {
        let wide = RgbaImage::from_pixel(300, 100, Rgba([10, 20, 30, 255]));
        let icon = as_icon(&wide);
        assert_eq!(icon.dimensions(), (SIDE, SIDE));
        assert_eq!(icon.get_pixel(0, 0).0[3], 0, "its corner is cut");
        assert_eq!(icon.get_pixel(SIDE / 2, SIDE / 2).0, [10, 20, 30, 255]);
        // One that is cut out already stays as it is.
        let mut cut = RgbaImage::from_pixel(64, 64, Rgba([200, 0, 0, 255]));
        cut.put_pixel(0, 0, Rgba([0; 4]));
        for y in 0..8 {
            for x in 0..8 {
                cut.put_pixel(x, y, Rgba([0; 4]));
            }
        }
        assert_eq!(as_icon(&cut).get_pixel(SIDE - 1 - SIDE / 8, SIDE - 1 - SIDE / 8).0[3], 255);
    }

    #[test]
    fn an_ico_has_every_size() {
        let made = ico(&RgbaImage::from_pixel(64, 64, Rgba([200, 100, 0, 255]))).unwrap();
        for i in 0..9 {
            let entry = &made[6 + 16 * i..22 + 16 * i];
            let at = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            assert!(at + len <= made.len());
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, LoadImageW, IMAGE_ICON, LR_LOADFROMFILE};
            let path = std::env::temp_dir().join(format!("rustcord-own-icon-{}.ico", std::process::id()));
            std::fs::write(&path, &made).unwrap();
            let name: Vec<u16> = path.to_str().unwrap().encode_utf16().chain(Some(0)).collect();
            for n in [16, 24, 32, 48, 256] {
                // SAFETY: a NUL-terminated path; the icon is let go again.
                unsafe {
                    let icon = LoadImageW(std::ptr::null_mut(), name.as_ptr(), IMAGE_ICON, n, n, LR_LOADFROMFILE);
                    assert!(!icon.is_null(), "Windows reads it at {n} px");
                    DestroyIcon(icon);
                }
            }
            let _ = std::fs::remove_file(path);
        }
    }
}
