//! Pasting into the message box like Discord: text goes into the box, and
//! files or a picture on the clipboard (a screenshot, "Copy image") become
//! uploads. egui itself only ever pastes text; the vendored egui-winit says
//! with an empty paste that there may be more (see `paste_events` there), and
//! what that is, is read here.

use eframe::egui;
use std::path::PathBuf;

/// What a paste brings in.
pub enum Clip {
    Text(String),
    Files(Vec<PathBuf>),
    /// A picture, as Discord names it: image.png.
    Image(Vec<u8>),
}

/// The clipboard's contents, files and pictures first (Discord uploads
/// those rather than pasting any text that came with them).
pub fn read() -> Option<Clip> {
    let mut cb = arboard::Clipboard::new().ok()?;
    if let Ok(files) = cb.get().file_list() {
        if !files.is_empty() {
            return Some(Clip::Files(files));
        }
    }
    if let Ok(img) = cb.get_image() {
        if let Some(png) = encode_png(img.width, img.height, img.bytes.into_owned()) {
            return Some(Clip::Image(png));
        }
    }
    cb.get_text().ok().filter(|t| !t.is_empty()).map(|t| Clip::Text(t.replace("\r\n", "\n")))
}

/// Read only the plain text flavour, even when the clipboard also has a picture.
pub fn read_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok().filter(|t| !t.is_empty()).map(|t| t.replace("\r\n", "\n"))
}

/// Just the attachments (files / a picture), or None for text or nothing.
pub fn read_attachments() -> Option<Clip> {
    read().filter(|c| !matches!(c, Clip::Text(_)))
}

fn encode_png(width: usize, height: usize, rgba: Vec<u8>) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(width as u32, height as u32, rgba)?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// Whether something was pasted this frame that may be files or a picture.
pub fn pasted(input: &egui::InputState) -> bool {
    input.events.iter().any(|e| matches!(e, egui::Event::Paste(text) if text.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_pictures_become_pngs() {
        let rgba = vec![255u8, 0, 0, 255, 0, 255, 0, 128];
        let png = encode_png(2, 1, rgba.clone()).expect("encodes");
        let back = image::load_from_memory(&png).expect("decodes").to_rgba8();
        assert_eq!((back.width(), back.height()), (2, 1));
        assert_eq!(back.into_raw(), rgba);
    }
}
