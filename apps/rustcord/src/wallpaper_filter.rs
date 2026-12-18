//! A theme's `backdrop-filter` (`rencord::theme::Backdrop`) on its wallpaper.
//! Discord filters what lies behind its panels on every frame; behind
//! RustCord's lies only the wallpaper, which never moves, so the picture is
//! filtered once, as it loads, off the UI thread. A blurred picture needs
//! fewer pixels, so it is kept smaller too.

use image::imageops::FilterType;
use image::RgbaImage;
use rencord::theme::Backdrop;

/// The blur, in the kept picture's pixels, a blurred picture is shrunk down
/// to: any smaller and its pixels would show when it's stretched over the
/// window.
const KEPT_BLUR: f32 = 3.0;

/// `picture` with `backdrop` applied, for a window `view` points large that
/// it covers (a point is a CSS pixel).
pub fn apply(picture: RgbaImage, backdrop: Backdrop, view: [f32; 2]) -> RgbaImage {
    let (w, h) = picture.dimensions();
    if backdrop.is_plain() || w == 0 || h == 0 {
        return picture;
    }
    // Points per pixel while it covers the window.
    let scale = (view[0] / w as f32).max(view[1] / h as f32).max(0.01);
    let mut sigma = backdrop.blur / scale;
    let shrink = (sigma / KEPT_BLUR).floor().clamp(1.0, 8.0) as u32;
    let mut picture = if shrink > 1 {
        sigma /= shrink as f32;
        image::imageops::resize(&picture, (w / shrink).max(1), (h / shrink).max(1), FilterType::Triangle)
    } else {
        picture
    };
    if sigma >= 0.5 {
        picture = image::imageops::fast_blur(&picture, sigma);
    }
    if backdrop.saturate != 1.0 || backdrop.brightness != 1.0 {
        tone(&mut picture, backdrop.saturate, backdrop.brightness);
    }
    picture
}

/// CSS's `saturate()`, then `brightness()`: the Filter Effects matrices, on
/// sRGB values as browsers apply them.
fn tone(picture: &mut RgbaImage, saturate: f32, brightness: f32) {
    let s = saturate;
    #[rustfmt::skip]
    let m = [
        [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
    ];
    for px in picture.pixels_mut() {
        let [r, g, b, _] = px.0.map(f32::from);
        for (i, row) in m.iter().enumerate() {
            px.0[i] = ((row[0] * r + row[1] * g + row[2] * b) * brightness).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// The picture's average colour: what a strong blur of it tends to. Over a
/// see-through theme, the panels RustCord fills solid (menus, popups) lie
/// on it.
pub fn average(picture: &RgbaImage) -> [u8; 3] {
    let mut sum = [0u64; 3];
    for px in picture.pixels() {
        for (s, c) in sum.iter_mut().zip(px.0) {
            *s += u64::from(c);
        }
    }
    let n = (u64::from(picture.width()) * u64::from(picture.height())).max(1);
    sum.map(|s| (s / n) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_backdrop_leaves_the_picture() {
        let picture = RgbaImage::from_pixel(40, 20, image::Rgba([10, 20, 30, 255]));
        assert_eq!(apply(picture.clone(), Backdrop::default(), [800.0, 600.0]), picture);
    }

    #[test]
    fn blurred_pictures_are_kept_smaller() {
        // Translucence's 6 px over a 2560 × 1600 picture covering a 1300 × 800
        // window: 11.8 of its pixels, kept as 3.9 in a third of them.
        let picture = RgbaImage::from_pixel(2560, 1600, image::Rgba([100, 150, 200, 255]));
        let blurred = apply(picture, Backdrop { blur: 6.0, ..Backdrop::default() }, [1300.0, 800.0]);
        assert_eq!(blurred.dimensions(), (853, 533));
        // A flat picture stays flat (and its edges don't darken).
        assert!(blurred.pixels().all(|p| p.0 == [100, 150, 200, 255]));
        assert_eq!(average(&blurred), [100, 150, 200]);
    }

    #[test]
    fn saturation_and_brightness() {
        let mut picture = RgbaImage::from_pixel(2, 1, image::Rgba([128, 128, 128, 255]));
        picture.put_pixel(1, 0, image::Rgba([200, 100, 50, 255]));
        let toned = apply(picture, Backdrop { blur: 0.0, saturate: 1.5, brightness: 1.1 }, [2.0, 1.0]);
        // Grey stays grey, only brighter; a colour moves away from grey.
        assert_eq!(toned.get_pixel(0, 0).0, [141, 141, 141, 255]);
        let [r, g, b, _] = toned.get_pixel(1, 0).0;
        assert!(r > 220 && g < 110 && b < 45, "{r} {g} {b}");
    }
}
