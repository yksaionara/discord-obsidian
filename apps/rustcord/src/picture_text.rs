//! The words in a picture, found by the text reader the system brings:
//! Windows' own, Vision on macOS, Tesseract on Linux when it's installed.
//! It all happens on this PC. Nothing is sent anywhere, nothing is
//! downloaded for it, and a picture is only read when its text is asked for
//! ("Copy Text From Image" in a picture's menu, "Select Text" in the media
//! viewer, see `ui/picture_text.rs`).

use eframe::egui::{self, pos2, Rect};
use image::RgbaImage;
use std::sync::{Arc, Mutex};

/// A word and where it is, in parts of the picture (0 to 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub rect: Rect,
    /// The line it is in, counted from the top.
    pub line: usize,
}

/// What is known about a picture's text.
#[derive(Clone)]
pub enum Reading {
    /// Being fetched or read.
    Working,
    /// Its words, in reading order (none: it has no text).
    Words(Arc<Vec<Word>>),
    /// Why it couldn't be read, in English (to translate).
    Failed(&'static str),
}

/// The picture asked about last, and how far it is (None: still fetching).
type Last = Option<(String, Option<Reading>)>;
static LAST: Mutex<Last> = Mutex::new(None);

/// The text of the picture at `uri`. Asked for the first time it starts
/// reading; the window draws again when there is more to know.
pub fn of(ctx: &egui::Context, uri: &str) -> Reading {
    let uri = uri.split('#').next().unwrap_or(uri);
    let Ok(mut last) = LAST.lock() else { return Reading::Working };
    if let Some((of, Some(reading))) = &*last {
        if of == uri {
            return reading.clone();
        }
    }
    let state = match ctx.try_load_bytes(uri) {
        Ok(egui::load::BytesPoll::Ready { bytes, .. }) => {
            let (ctx, name) = (ctx.clone(), uri.to_string());
            let _ = std::thread::Builder::new().name("rustcord-picture-text".into()).spawn(move || {
                let reading = match read(&bytes) {
                    Ok(words) => Reading::Words(Arc::new(words)),
                    Err(why) => Reading::Failed(why),
                };
                if let Ok(mut last) = LAST.lock() {
                    if last.as_ref().is_some_and(|(of, _)| *of == name) {
                        *last = Some((name, Some(reading)));
                    }
                }
                ctx.request_repaint();
            });
            Some(Reading::Working)
        }
        Ok(egui::load::BytesPoll::Pending { .. }) => {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            None
        }
        Err(e) => {
            log::warn!("picture text: {}: {e}", crate::net_images::log_url(uri));
            Some(Reading::Failed(UNREADABLE))
        }
    };
    *last = Some((uri.to_string(), state.clone()));
    state.unwrap_or(Reading::Working)
}

/// Forgets the last picture's words: the viewer closed.
pub fn forget() {
    if let Ok(mut last) = LAST.lock() {
        *last = None;
    }
}

const UNREADABLE: &str = "Couldn't read the text in that picture.";

/// The words in the picture file `bytes`; an animation's first frame is
/// read. Err says why not, in English. Takes a few tenths of a second: never
/// call it on the window's thread.
pub fn read(bytes: &[u8]) -> Result<Vec<Word>, &'static str> {
    let picture = crate::net_images::decode_limited(bytes).map_err(|e| {
        log::warn!("picture text: {e}");
        UNREADABLE
    })?;
    let mut picture = picture.into_rgba8();
    if picture.width() < 8 || picture.height() < 8 {
        return Ok(Vec::new());
    }
    flatten(&mut picture);
    system::read(picture)
}

/// A see-through picture put on black or on white, whichever its own colours
/// stand out from.
fn flatten(picture: &mut RgbaImage) {
    let (mut light, mut seen, mut clear) = (0u64, 0u64, false);
    for p in picture.pixels() {
        let [r, g, b, a] = p.0;
        clear |= a < 255;
        light += (r as u64 * 3 + g as u64 * 6 + b as u64) / 10 * a as u64;
        seen += a as u64;
    }
    if !clear {
        return;
    }
    let back = if light > seen * 128 { 0u32 } else { 255 };
    for p in picture.pixels_mut() {
        let a = p.0[3] as u32;
        for c in &mut p.0[..3] {
            *c = ((*c as u32 * a + back * (255 - a)) / 255) as u8;
        }
        p.0[3] = 255;
    }
}

/// The words `from` to `to` as text: a line per line, spaces between words
/// (none between Chinese or Japanese characters, which readers hand out one
/// by one).
pub fn joined(words: &[Word]) -> String {
    let mut out = String::new();
    let mut line = None;
    for w in words {
        if line.is_some_and(|l| l != w.line) {
            out.push('\n');
        } else if line.is_some() && !(out.chars().next_back().is_some_and(unspaced) && w.text.chars().next().is_some_and(unspaced)) {
            out.push(' ');
        }
        line = Some(w.line);
        out.push_str(&w.text);
    }
    out
}

/// Whether `c` belongs to a script written without spaces: kana, Chinese
/// characters and their punctuation.
fn unspaced(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ff65}')
}

/// A rectangle in the picture's pixels as parts of it.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn part(x: f32, y: f32, w: f32, h: f32, of: (f32, f32)) -> Rect {
    Rect::from_min_max(pos2(x / of.0, y / of.1), pos2((x + w) / of.0, (y + h) / of.1))
}

/// Windows' own reader (Windows.Media.Ocr, part of Windows 10 and 11). It
/// reads the languages whose "Optical character recognition" is installed,
/// which Windows does with the display language.
#[cfg(windows)]
mod system {
    use super::{part, Word, UNREADABLE};
    use image::{imageops, GrayImage, RgbaImage};
    use windows::core::Result;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

    /// Pictures up to this size are doubled first: the reader misses small
    /// letters, and a screenshot's are small.
    const SMALL: u32 = 1800;

    const NO_LANGUAGE: &str = "Windows can't read any of your languages in pictures. Add \"Optical character recognition\" to one in Windows' language settings.";

    /// WinRT on this thread until dropped.
    struct WinRt;

    impl Drop for WinRt {
        fn drop(&mut self) {
            unsafe { RoUninitialize() }
        }
    }

    pub fn read(picture: RgbaImage) -> std::result::Result<Vec<Word>, &'static str> {
        let _winrt = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ok().map(|_| WinRt);
        let engine = engine().ok_or(NO_LANGUAGE)?;
        words(&engine, picture).map_err(|e| {
            log::warn!("picture text: {e}");
            UNREADABLE
        })
    }

    /// The reader for the user's own languages, or else for any installed one.
    fn engine() -> Option<OcrEngine> {
        OcrEngine::TryCreateFromUserProfileLanguages().ok().or_else(|| {
            let any: Language = OcrEngine::AvailableRecognizerLanguages().ok()?.GetAt(0).ok()?;
            OcrEngine::TryCreateFromLanguage(&any).ok()
        })
    }

    fn words(engine: &OcrEngine, picture: RgbaImage) -> Result<Vec<Word>> {
        let mut grey: GrayImage = image::DynamicImage::ImageRgba8(picture).into_luma8();
        let largest = grey.width().max(grey.height());
        let limit = OcrEngine::MaxImageDimension().unwrap_or(2600);
        if largest <= SMALL && largest * 2 <= limit {
            grey = imageops::resize(&grey, grey.width() * 2, grey.height() * 2, imageops::FilterType::CatmullRom);
        } else if largest > limit {
            let scale = limit as f32 / largest as f32;
            let to = |v: u32| ((v as f32 * scale) as u32).max(1);
            grey = imageops::resize(&grey, to(grey.width()), to(grey.height()), imageops::FilterType::Triangle);
        }
        let (w, h) = grey.dimensions();
        let writer = DataWriter::new()?;
        writer.WriteBytes(grey.as_raw())?;
        drop(grey);
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&writer.DetachBuffer()?, BitmapPixelFormat::Gray8, w as i32, h as i32)?;
        let found = engine.RecognizeAsync(&bitmap)?.get()?;
        let mut words = Vec::new();
        for (line, text) in found.Lines()?.into_iter().enumerate() {
            for word in text.Words()? {
                let r = word.BoundingRect()?;
                words.push(Word { text: word.Text()?.to_string_lossy(), rect: part(r.X, r.Y, r.Width, r.Height, (w as f32, h as f32)), line });
            }
        }
        Ok(words)
    }
}

/// macOS' own reader, the one behind Live Text (Vision, macOS 10.15 on).
#[cfg(target_os = "macos")]
mod system {
    use super::{Word, UNREADABLE};
    use eframe::egui::{pos2, Rect};
    use image::RgbaImage;
    use objc2::{sel, AnyThread};
    use objc2_core_foundation::CGRect;
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSObjectProtocol, NSRange};
    use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel};

    pub fn read(picture: RgbaImage) -> Result<Vec<Word>, &'static str> {
        // Vision opens picture files by itself.
        let mut png = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut png, image::ImageFormat::Png).map_err(|e| {
            log::warn!("picture text: {e}");
            UNREADABLE
        })?;
        drop(picture);
        objc2::rc::autoreleasepool(|_| unsafe {
            let data = NSData::with_bytes(png.get_ref());
            let handler = VNImageRequestHandler::initWithData_options(VNImageRequestHandler::alloc(), &data, &NSDictionary::new());
            let request = VNRecognizeTextRequest::new();
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
            request.setUsesLanguageCorrection(true);
            // (macOS 13 on: before, it reads the languages it is told, English.)
            if request.respondsToSelector(sel!(setAutomaticallyDetectsLanguage:)) {
                request.setAutomaticallyDetectsLanguage(true);
            }
            let asked: &VNRequest = &request;
            handler.performRequests_error(&NSArray::from_slice(&[asked])).map_err(|e| {
                log::warn!("picture text: {e}");
                UNREADABLE
            })?;
            let mut words = Vec::new();
            for (line, found) in request.results().iter().flat_map(|r| r.iter()).enumerate() {
                let Some(best) = found.topCandidates(1).firstObject() else { continue };
                let text = best.string().to_string();
                for (at, word) in split(&text) {
                    let range = NSRange::new(at, word.encode_utf16().count());
                    let bounds = best.boundingBoxForRange_error(range).map_or_else(|_| found.boundingBox(), |b| b.boundingBox());
                    words.push(Word { text: word.to_string(), rect: upright(bounds), line });
                }
            }
            Ok(words)
        })
    }

    /// The words of `text`, each with where it starts in UTF-16 units.
    fn split(text: &str) -> Vec<(usize, &str)> {
        let mut at = 0;
        let mut out = Vec::new();
        for piece in text.split(' ') {
            if !piece.is_empty() {
                out.push((at, piece));
            }
            at += piece.encode_utf16().count() + 1;
        }
        out
    }

    /// Vision counts from the picture's bottom left, RustCord from its top left.
    fn upright(r: CGRect) -> Rect {
        let (x, y, w, h) = (r.origin.x as f32, r.origin.y as f32, r.size.width as f32, r.size.height as f32);
        Rect::from_min_max(pos2(x, 1.0 - y - h), pos2(x + w, 1.0 - y))
    }
}

/// Tesseract, the text reader Linux distributions package.
#[cfg(target_os = "linux")]
mod system {
    use super::{words_from_tsv, Word, UNREADABLE};
    use image::RgbaImage;
    use std::io::Write;
    use std::process::{Command, Stdio};

    const MISSING: &str = "Reading text in pictures needs Tesseract. Install it with your package manager (\"tesseract\" or \"tesseract-ocr\").";
    /// Each language makes it slower.
    const LANGUAGES: usize = 4;

    pub fn read(picture: RgbaImage) -> Result<Vec<Word>, &'static str> {
        let size = (picture.width() as f32, picture.height() as f32);
        let failed = |e: &dyn std::fmt::Display| {
            log::warn!("picture text: {e}");
            UNREADABLE
        };
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(picture).into_luma8().write_to(&mut png, image::ImageFormat::Png).map_err(|e| failed(&e))?;
        let mut tesseract = Command::new("tesseract");
        tesseract.args(["stdin", "stdout"]);
        if let Some(languages) = languages() {
            tesseract.args(["-l", &languages]);
        }
        let started = tesseract.arg("tsv").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        let mut child = match started {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(MISSING),
            Err(e) => return Err(failed(&e)),
        };
        // (It reads all of the picture before it writes anything.)
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(png.get_ref()).map_err(|e| failed(&e))?;
        }
        let out = child.wait_with_output().map_err(|e| failed(&e))?;
        if !out.status.success() {
            return Err(failed(&out.status));
        }
        Ok(words_from_tsv(&String::from_utf8_lossy(&out.stdout), size))
    }

    /// The languages installed for it, as it wants them ("eng+deu").
    fn languages() -> Option<String> {
        let out = Command::new("tesseract").arg("--list-langs").stderr(Stdio::null()).output().ok()?;
        // (A heading, then a language a line; "osd" finds a page's direction.)
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let found: Vec<&str> = text.lines().skip(1).map(str::trim).filter(|l| !l.is_empty() && *l != "osd").take(LANGUAGES).collect();
        (!found.is_empty()).then(|| found.join("+"))
    }
}

/// Tesseract's table: a row for every page, block, paragraph, line and word,
/// of which the words (level 5) are wanted.
#[cfg(any(target_os = "linux", test))]
fn words_from_tsv(table: &str, size: (f32, f32)) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    let mut last = None;
    let mut line = 0;
    for row in table.lines() {
        let cells: Vec<&str> = row.splitn(12, '\t').collect();
        let [level, _page, block, paragraph, of, _word, x, y, w, h, _sure, text] = cells[..] else { continue };
        let text = text.trim();
        if level != "5" || text.is_empty() {
            continue;
        }
        let (Ok(x), Ok(y), Ok(w), Ok(h)) = (x.parse(), y.parse(), w.parse(), h.parse()) else { continue };
        let here = Some((block.to_string(), paragraph.to_string(), of.to_string()));
        if last.is_some() && last != here {
            line += 1;
        }
        last = here;
        words.push(Word { text: text.to_string(), rect: part(x, y, w, h, size), line });
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, line: usize) -> Word {
        Word { text: text.into(), rect: Rect::NOTHING, line }
    }

    #[test]
    fn words_are_joined_as_they_were_written() {
        assert_eq!(joined(&[word("Hello", 0), word("there", 0), word("friend", 1)]), "Hello there\nfriend");
        assert_eq!(joined(&[word("猫", 0), word("が", 0), word("好", 0), word("RustCord", 0)]), "猫が好 RustCord");
        assert_eq!(joined(&[]), "");
    }

    #[test]
    fn tesseracts_table_is_read() {
        let table = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
            1\t1\t0\t0\t0\t0\t0\t0\t200\t100\t-1\t\n\
            5\t1\t1\t1\t1\t1\t20\t10\t40\t20\t96.1\tHello\n\
            5\t1\t1\t1\t1\t2\t70\t10\t50\t20\t95.0\tthere\n\
            5\t1\t1\t1\t2\t1\t20\t50\t30\t20\t95.0\t \n\
            5\t1\t1\t1\t3\t1\t20\t70\t60\t20\t91.4\tfriend\n";
        let words = words_from_tsv(table, (200.0, 100.0));
        assert_eq!(joined(&words), "Hello there\nfriend");
        assert_eq!(words[0].rect, Rect::from_min_max(pos2(0.1, 0.1), pos2(0.3, 0.3)));
        assert_eq!(words[2].line, 1);
    }

    #[test]
    fn see_through_pictures_get_a_background_they_stand_out_from() {
        let mut white_text = RgbaImage::from_pixel(4, 4, image::Rgba([255, 255, 255, 0]));
        white_text.put_pixel(1, 1, image::Rgba([255, 255, 255, 255]));
        flatten(&mut white_text);
        assert_eq!(white_text.get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(white_text.get_pixel(1, 1).0, [255, 255, 255, 255]);
        let mut black_text = RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 0, 0]));
        black_text.put_pixel(1, 1, image::Rgba([0, 0, 0, 255]));
        flatten(&mut black_text);
        assert_eq!(black_text.get_pixel(0, 0).0, [255, 255, 255, 255]);
    }

    /// Reads the text in a picture of your own with the system's reader:
    /// `RUSTCORD_PICTURE=C:\shot.png cargo test -p rustcord picture_text -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a picture and the system's text reader"]
    fn a_picture_of_your_own() {
        let bytes = std::fs::read(std::env::var("RUSTCORD_PICTURE").unwrap()).unwrap();
        let started = std::time::Instant::now();
        let words = read(&bytes).unwrap();
        println!("{} words in {:?}\n{}", words.len(), started.elapsed(), joined(&words));
        assert!(!words.is_empty());
    }
}
