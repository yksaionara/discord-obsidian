//! "Copy Image" and "Save Image" from a picture's right-click menu (and
//! "Save Video" from a video's, see `save_video`). The picture
//! comes from egui's byte loaders (already in memory when it's on screen at
//! full size, otherwise downloaded once); decoding, the clipboard and the
//! save dialog run on their own thread so the window never stalls.

use eframe::egui;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Copy,
    /// The words in it ("Copy Text From Image", see `picture_text.rs`).
    Text,
    Save,
    /// A voice message's recording (Discord's "Save File").
    SaveVoice,
}

/// The picture being fetched for the clipboard / a file.
static PENDING: Mutex<Option<(String, Kind)>> = Mutex::new(None);
/// Finished jobs: (toast text, is an error).
static DONE: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
/// A picture's words, for the clipboard.
static WORDS: Mutex<Option<String>> = Mutex::new(None);

pub fn request(uri: &str, kind: Kind) {
    if let Ok(mut p) = PENDING.lock() {
        *p = Some((uri.split('#').next().unwrap_or(uri).to_string(), kind));
    }
}

/// Call once a frame: moves a requested picture along and returns the
/// toasts of the ones that finished.
pub fn poll(ctx: &egui::Context) -> Vec<(String, bool)> {
    if let Some(words) = WORDS.lock().ok().and_then(|mut w| w.take()) {
        ctx.copy_text(words);
    }
    if let Ok(mut pending) = PENDING.lock() {
        if let Some((uri, kind)) = pending.clone() {
            match ctx.try_load_bytes(&uri) {
                Ok(egui::load::BytesPoll::Ready { bytes, .. }) => {
                    *pending = None;
                    let (bytes, ctx) = (bytes.to_vec(), ctx.clone());
                    let _ = std::thread::Builder::new().name("obsidian-media-copy".into()).spawn(move || {
                        // (Discord's media viewer toasts, in its words; why it
                        // failed goes to the log.)
                        let done = match kind {
                            Kind::Copy => Some(match copy(&bytes) {
                                Ok(()) => (crate::i18n::tr("Image Copied!").to_string(), false),
                                Err(e) => {
                                    log::warn!("media copy: couldn't copy the image: {e}");
                                    (crate::i18n::tr("Unable to copy image").to_string(), true)
                                }
                            }),
                            Kind::Text => Some(copy_words(&bytes)),
                            Kind::Save => save(&uri, &bytes),
                            Kind::SaveVoice => save_voice(&uri, &bytes),
                        };
                        if let (Some(d), Ok(mut list)) = (done, DONE.lock()) {
                            list.push(d);
                        }
                        ctx.request_repaint();
                    });
                }
                Ok(egui::load::BytesPoll::Pending { .. }) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
                Err(e) => {
                    *pending = None;
                    log::warn!("media copy: {}: {e}", crate::net_images::log_url(&uri));
                    let text = if matches!(kind, Kind::Copy | Kind::Text) { "Unable to copy image" } else { "Unable to save image" };
                    if let Ok(mut list) = DONE.lock() {
                        list.push((crate::i18n::tr(text).into(), true));
                    }
                }
            }
        }
    }
    DONE.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default()
}

/// The picture (an animation's first frame) onto the clipboard, as pixels:
/// what Discord's "Copy Image" leaves there.
fn copy(bytes: &[u8]) -> Result<(), String> {
    let img = crate::net_images::decode_limited(bytes).map_err(|e| e.to_string())?.into_rgba8();
    let (width, height) = (img.width() as usize, img.height() as usize);
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set_image(arboard::ImageData { width, height, bytes: img.into_raw().into() }).map_err(|e| e.to_string())
}

/// The words in the picture onto the clipboard ([`poll`] puts them there).
fn copy_words(bytes: &[u8]) -> (String, bool) {
    match crate::picture_text::read(bytes) {
        Ok(words) if words.is_empty() => (crate::i18n::tr("No text found in this picture.").into(), true),
        Ok(words) => {
            if let Ok(mut to) = WORDS.lock() {
                *to = Some(crate::picture_text::joined(&words));
            }
            (crate::i18n::tr("Copied to clipboard.").into(), false)
        }
        Err(why) => (crate::i18n::tr(why).into(), true),
    }
}

/// The file as Discord sent it, wherever the save dialog says (None: cancelled).
fn save(uri: &str, bytes: &[u8]) -> Option<(String, bool)> {
    let path = crate::file_dialog::new().set_title(crate::i18n::tr("Save Image")).set_file_name(file_name(uri, bytes)).save_file()?;
    Some(match std::fs::write(&path, bytes) {
        Ok(()) => (crate::i18n::tr("Image Saved").to_string(), false),
        Err(e) => {
            log::warn!("media copy: couldn't save the image: {e}");
            (crate::i18n::tr("Unable to save image").to_string(), true)
        }
    })
}

/// A video's file, wherever the save dialog says: downloaded straight to
/// the file in pieces (a video can be hundreds of MB, so it never passes
/// through memory or egui's loaders), on its own thread.
pub fn save_video(ctx: &egui::Context, url: &str) {
    let (url, ctx) = (url.split('#').next().unwrap_or(url).to_string(), ctx.clone());
    let _ = std::thread::Builder::new().name("rustcord-save-video".into()).spawn(move || {
        let path = url.split(['?', '#']).next().unwrap_or(&url);
        let name = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("video");
        let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
        // (Only a video's extension, as `file_name` does for pictures.)
        let file = format!("{stem}.{}", crate::video_player::video_extension(&url));
        let Some(path) = crate::file_dialog::new().set_title(crate::i18n::tr("Save Video")).set_file_name(file).save_file() else { return };
        let done = match download(&url, &path) {
            Ok(()) => (crate::i18n::tr("Video Saved").to_string(), false),
            Err(e) => {
                log::warn!("media copy: couldn't save the video: {e}");
                (crate::i18n::tr("Unable to save video").to_string(), true)
            }
        };
        if let Ok(mut list) = DONE.lock() {
            list.push(done);
        }
        ctx.request_repaint();
    });
}

/// `url` into the file at `path`, piece by piece. (It has another name until
/// it's whole: a file that was there stays if this one never comes.)
fn download(url: &str, path: &std::path::Path) -> Result<(), String> {
    use std::io::Write;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let mut part = path.as_os_str().to_owned();
    part.push(format!(".{:08x}.part", rand::random::<u32>()));
    let part = std::path::PathBuf::from(part);
    let done = rt.block_on(async {
        let mut r = discord::pictures::get(url).await.map_err(|e| e.to_string())?;
        let mut file = std::io::BufWriter::new(std::fs::File::create(&part).map_err(|e| e.to_string())?);
        while let Some(piece) = r.chunk().await.map_err(|e| e.to_string())? {
            file.write_all(&piece).map_err(|e| e.to_string())?;
        }
        file.flush().map_err(|e| e.to_string())
    });
    let done = done.and_then(|()| std::fs::rename(&part, path).map_err(|e| e.to_string()));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// A voice message as the Ogg Opus file Discord keeps; anything else in its
/// place isn't saved.
fn save_voice(uri: &str, bytes: &[u8]) -> Option<(String, bool)> {
    if !bytes.starts_with(b"OggS") {
        return Some((crate::i18n::tr("Couldn't save that file.").into(), true));
    }
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let name = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("voice-message");
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let path = crate::file_dialog::new().set_title(crate::i18n::tr("Save File")).set_file_name(format!("{stem}.ogg")).save_file()?;
    Some(match std::fs::write(&path, bytes) {
        Ok(()) => (crate::i18n::tr("File saved.").to_string(), false),
        Err(e) => (crate::i18n::trf("Couldn't save that file: {e}", &[("e", &e)]), true),
    })
}

/// The URL's file name, with the extension of what the bytes really are
/// (Discord's media proxy often hands out WebP under a .png name). Never the
/// link's own extension: a link ending in .exe or .hta mustn't be offered
/// as one.
fn file_name(uri: &str, bytes: &[u8]) -> String {
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let name = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("image");
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let ext = match image::guess_format(bytes) {
        Ok(image::ImageFormat::Jpeg) => "jpg",
        Ok(image::ImageFormat::Gif) => "gif",
        Ok(image::ImageFormat::WebP) => "webp",
        Ok(image::ImageFormat::Avif) => "avif",
        _ => "png",
    };
    format!("{stem}.{ext}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn saved_files_are_named_after_what_they_are() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        assert_eq!(super::file_name("https://cdn.discordapp.com/attachments/1/2/cat.png?ex=1&is=2", &png), "cat.png");
        let webp = b"RIFF\0\0\0\0WEBPVP8 ";
        assert_eq!(super::file_name("https://media.discordapp.net/a/b/photo.jpg?width=400", webp), "photo.webp");
        assert_eq!(super::file_name("https://example.com/", b"??"), "image.png");
        // Not a picture, under a program's name: never saved as one.
        assert_eq!(super::file_name("https://example.com/setup.exe", b"MZ\x90\0"), "setup.png");
        assert_eq!(super::file_name("https://example.com/x.hta?y=1", b"<html>"), "x.png");
    }
}
