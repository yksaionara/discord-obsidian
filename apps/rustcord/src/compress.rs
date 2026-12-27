//! CompressToFit (a Rencord plugin, off by default): a file too big to upload
//! is made smaller before it is sent, instead of Discord refusing it.
//! Pictures (PNG, JPEG, WebP) become JPEGs on every platform; videos become
//! H.264/AAC MP4s through Windows' own transcoder (compress/video.rs). One
//! file is worked on at a time, on a thread of its own, which bounds the
//! memory it takes. The original file on disk is never changed.

use crate::{app::RustCord, features::PendingUpload, i18n::trf};
use discord::model::{Id, UploadData};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU8, Ordering::Relaxed},
        Arc,
    },
    thread::JoinHandle,
    time::Duration,
};

#[cfg(windows)]
mod video;

/// The plugin's id in Rencord.
pub const PLUGIN: &str = "CompressToFit";

/// The experiment that raises Nitro's uploads to 1 GiB (Discord web reads
/// it in module 219882).
pub const UPLOADS_1GB: &str = "2026-09-nitro-file-upload-rollout";

const MB: u64 = 1024 * 1024;

/// The smallest limit there is: a file at most this big always fits.
const SMALLEST_LIMIT: u64 = 10 * MB;

/// The progress value that tells the worker to stop.
const CANCELLED: u8 = u8::MAX;

/// The most one file can be, as Discord web works it out (module 453771
/// `o2`, read 2026-12-16): the larger of the account's and the server's
/// limit. The account's is 10 MiB without Nitro, 50 MiB with Nitro Basic or
/// Classic and 500 MiB with Nitro (1 GiB for accounts in the
/// "2026-09-nitro-file-upload-rollout" experiment). The server's is 10 MiB,
/// 50 MiB at boost level 2 and 100 MiB at level 3 (or with the matching
/// MAX_FILE_SIZE feature).
fn limit(premium: Option<u8>, gigabyte: bool, tier: u8, features: &[String]) -> u64 {
    let account = match premium {
        Some(2) if gigabyte => 1024,
        Some(2) => 500,
        Some(1 | 3) => 50,
        _ => 10,
    };
    let has = |name: &str| features.iter().any(|f| f == name);
    let server = if tier >= 3 || has("MAX_FILE_SIZE_100_MB") {
        100
    } else if tier >= 2 || has("MAX_FILE_SIZE_50_MB") {
        50
    } else {
        10
    };
    account.max(server) * MB
}

/// A limit as Discord writes it: "10 MB", "500 MB", "1 GB".
pub fn limit_label(bytes: u64) -> String {
    let mb = bytes.div_ceil(MB);
    if mb >= 1024 && mb.is_multiple_of(1024) {
        trf("{n} GB", &[("n", &(mb / 1024))])
    } else {
        trf("{n} MB", &[("n", &mb)])
    }
}

/// Discord's error for a file over the limit.
fn too_big(limit: u64) -> String {
    trf(
        "Your files are too powerful. Max file size is {size} please.",
        &[("size", &limit_label(limit))],
    )
}

/// What CompressToFit can do with a file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// A still PNG, JPEG or WebP picture: made a JPEG.
    Picture,
    /// A video: made an MP4 (Windows only).
    #[cfg(windows)]
    Video,
}

fn kind(u: &PendingUpload) -> Option<Kind> {
    match &u.data {
        UploadData::Memory(b) if u.is_image => matches!(
            image::guess_format(b),
            Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        )
        .then_some(Kind::Picture),
        #[cfg(windows)]
        UploadData::Disk(path) => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            matches!(
                ext.as_str(),
                "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "wmv"
            )
            .then_some(Kind::Video)
        }
        _ => None,
    }
}

/// Why CompressToFit stopped on a file. It doesn't start on it again by
/// itself.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    /// You cancelled it: "Compress to fit" offers it again.
    Cancelled,
    /// It couldn't be brought under the limit.
    Failed,
}

/// What an attachment's tile shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    /// Next in line, after the file being compressed now.
    Queued,
    /// Being compressed: how far along, in percent.
    Running(u8),
    /// Cancelled earlier: a "Compress to fit" button.
    Offer,
}

/// The tile's state for a file `size` bytes big under `limit`: only a file
/// over the limit, of a kind CompressToFit can make smaller, gets one.
fn decide(
    running: Option<u8>,
    size: u64,
    limit: u64,
    compressible: bool,
    stopped: Option<Stop>,
) -> Option<Control> {
    if let Some(percent) = running {
        return Some(Control::Running(percent.min(99)));
    }
    if size <= limit || !compressible {
        return None;
    }
    match stopped {
        None => Some(Control::Queued),
        Some(Stop::Cancelled) => Some(Control::Offer),
        Some(Stop::Failed) => None,
    }
}

/// A smaller copy of a file.
struct Output {
    data: UploadData,
    size: u64,
    /// Its file type now ("jpg", "mp4").
    extension: &'static str,
}

struct Job {
    channel: Id,
    /// The attachment's preview URI, which tells attachments apart.
    uri: String,
    progress: Arc<AtomicU8>,
    worker: JoinHandle<Option<Output>>,
}

/// CompressToFit's work: the file being compressed, and the ones it stopped on.
#[derive(Default)]
pub struct Compression {
    job: Option<Job>,
    /// By attachment URI.
    stopped: HashMap<String, Stop>,
}

impl RustCord {
    /// The most one file can be in `channel` (see `limit`).
    pub fn upload_limit(&self, channel: Id) -> u64 {
        let guild = self
            .store
            .channels
            .get(&channel)
            .and_then(|c| c.guild_id)
            .and_then(|g| self.store.guilds.get(&g))
            .map(|g| &g.guild);
        limit(
            self.store.me.as_ref().and_then(|u| u.premium_type),
            self.store.apex.on(UPLOADS_1GB),
            guild.and_then(|g| g.premium_tier).unwrap_or_default(),
            guild
                .and_then(|g| g.features.as_deref())
                .unwrap_or_default(),
        )
    }

    /// What `u`'s tile in `channel` shows for CompressToFit, if anything.
    pub fn compression_control(&self, channel: Id, u: &PendingUpload) -> Option<Control> {
        let running = self
            .compression
            .job
            .as_ref()
            .filter(|j| j.uri == u.uri)
            .map(|j| j.progress.load(Relaxed));
        // (The cheap tests first: this runs for every tile, every frame.)
        let compressible = running.is_some()
            || (u.size > SMALLEST_LIMIT
                && kind(u).is_some()
                && self.rencord.enabled(PLUGIN).is_some());
        let limit = if compressible {
            self.upload_limit(channel)
        } else {
            u64::MAX
        };
        decide(
            running,
            u.size,
            limit,
            compressible,
            self.compression.stopped.get(&u.uri).copied(),
        )
    }

    /// A file in `channel` is being or about to be compressed: its message
    /// waits.
    pub fn compressing(&self, channel: Id) -> bool {
        self.uploads.get(&channel).is_some_and(|list| {
            list.iter().any(|u| {
                matches!(
                    self.compression_control(channel, u),
                    Some(Control::Queued | Control::Running(_))
                )
            })
        })
    }

    /// "Compress to fit" on a file whose compression was cancelled.
    pub fn compress_upload(&mut self, channel: Id, index: usize) {
        if let Some(u) = self.uploads.get(&channel).and_then(|l| l.get(index)) {
            self.compression.stopped.remove(&u.uri);
            self.ctx.request_repaint();
        }
    }

    /// "Cancel" on a file being or about to be compressed: it stays as it was.
    pub fn cancel_compression(&mut self, channel: Id, index: usize) {
        let Some(u) = self.uploads.get(&channel).and_then(|l| l.get(index)) else {
            return;
        };
        if let Some(job) = self.compression.job.as_ref().filter(|j| j.uri == u.uri) {
            job.progress.store(CANCELLED, Relaxed);
        }
        self.compression
            .stopped
            .insert(u.uri.clone(), Stop::Cancelled);
    }

    /// Every frame: collect a finished compression, stop one whose file was
    /// removed (or the plugin turned off), and start the next.
    pub fn poll_compression(&mut self) {
        let on = self.rencord.enabled(PLUGIN).is_some();
        if let Some(job) = &self.compression.job {
            let attached = self
                .uploads
                .get(&job.channel)
                .is_some_and(|l| l.iter().any(|u| u.uri == job.uri));
            if !on || !attached {
                job.progress.store(CANCELLED, Relaxed);
            }
            if !job.worker.is_finished() {
                // (For the tile's progress.)
                self.ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            if let Some(job) = self.compression.job.take() {
                let cancelled = job.progress.load(Relaxed) == CANCELLED;
                let out = job.worker.join().ok().flatten();
                if !cancelled {
                    self.compressed(job.channel, &job.uri, out);
                }
            }
        }
        if on {
            self.start_compression();
        }
    }

    /// Start on the next file that needs it, the open channel's first.
    fn start_compression(&mut self) {
        if !self.compression.stopped.is_empty() {
            // (Forget files that are gone.)
            let uploads = &self.uploads;
            self.compression
                .stopped
                .retain(|uri, _| uploads.values().flatten().any(|u| &u.uri == uri));
        }
        let next = self
            .uploads
            .iter()
            .flat_map(|(ch, list)| list.iter().map(move |u| (*ch, u)))
            .filter(|(ch, u)| self.compression_control(*ch, u) == Some(Control::Queued))
            .min_by_key(|(ch, _)| Some(*ch) != self.current_channel)
            .map(|(ch, u)| (ch, u.uri.clone(), u.data.clone()));
        let Some((channel, uri, data)) = next else {
            return;
        };
        let cap = self.upload_limit(channel);
        let progress = Arc::new(AtomicU8::new(0));
        let p = progress.clone();
        let Some(entry) = self.rencord.enabled(PLUGIN) else { return };
        let options = Options::from_settings(&entry.settings);
        let worker = std::thread::Builder::new()
            .name("CompressToFit".into())
            .spawn(move || compress(data, cap, p, options));
        match worker {
            Ok(worker) => {
                self.compression.job = Some(Job {
                    channel,
                    uri,
                    progress,
                    worker,
                })
            }
            Err(e) => {
                log::warn!("CompressToFit: couldn't start a thread: {e}");
                self.compression.stopped.insert(uri, Stop::Failed);
                self.toast(too_big(cap), true);
            }
        }
    }

    /// A compression finished: the smaller copy takes the file's place, or
    /// the file stays as it was and Discord's error says why.
    fn compressed(&mut self, channel: Id, uri: &str, out: Option<Output>) {
        let Some(at) = self
            .uploads
            .get(&channel)
            .and_then(|l| l.iter().position(|u| u.uri == uri))
        else {
            return;
        };
        let Some(out) = out else {
            log::info!("CompressToFit: couldn't bring a file under the limit");
            self.compression
                .stopped
                .insert(uri.to_owned(), Stop::Failed);
            let limit = self.upload_limit(channel);
            self.toast(too_big(limit), true);
            return;
        };
        let Some(u) = self.uploads.get_mut(&channel).and_then(|l| l.get_mut(at)) else {
            return;
        };
        log::info!("CompressToFit: {} bytes → {} bytes", u.size, out.size);
        self.ctx.forget_image(&u.uri);
        u.data = out.data;
        u.size = out.size;
        // (A new URI, so the preview shows the new picture.)
        u.uri = format!("{uri}.{}", out.extension);
        rename(&mut u.name, out.extension);
        if let Some(edit) = self.compose.upload_edit.as_mut().filter(|e| e.uri == uri) {
            edit.uri = u.uri.clone();
            rename(&mut edit.name, out.extension);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Quality { Best, Balanced, Small }

#[derive(Clone, Copy)]
struct Options {
    quality: Quality,
    #[cfg(windows)]
    height: u32,
    #[cfg(windows)]
    fps: u32,
}

impl Options {
    fn from_settings(s: &rencord::PluginSettings) -> Self {
        Self {
            quality: match s.text("quality").as_str() {
                "best" => Quality::Best, "small" => Quality::Small, _ => Quality::Balanced,
            },
            #[cfg(windows)]
            height: s.text("height").parse::<u32>().unwrap_or(1920).clamp(360, 1920),
            #[cfg(windows)]
            fps: s.text("fps").parse::<u32>().unwrap_or(30).clamp(15, 60),
        }
    }
}

/// On the worker thread: a copy of `data` under `cap` bytes, or None.
fn compress(data: UploadData, cap: u64, progress: Arc<AtomicU8>, options: Options) -> Option<Output> {
    match data {
        UploadData::Memory(bytes) => picture(&bytes, cap, &progress, options.quality),
        #[cfg(windows)]
        UploadData::Disk(path) => video::transcode(&path, cap, progress, options),
        _ => None,
    }
}

/// "clip.png" → "clip.jpg" (a name without one gets the extension added).
fn rename(name: &mut String, extension: &str) {
    if let Some(i) = name.rfind('.').filter(|i| *i > 0) {
        name.truncate(i);
    }
    name.push('.');
    name.push_str(extension);
}

/// The most a picture may take decoded (a 8K RGBA picture is about 130 MiB).
const PICTURE_MEMORY: u64 = 192 * MB;

/// A still picture as a JPEG under `cap`: the chosen quality first, less when that's
/// close, then smaller and smaller. Transparent parts become white (JPEG has
/// no transparency, and white keeps what was hidden under them hidden).
fn picture(bytes: &[u8], cap: u64, progress: &AtomicU8, preset: Quality) -> Option<Output> {
    use image::{
        codecs::{
            jpeg::{JpegDecoder, JpegEncoder},
            png::PngDecoder,
            webp::WebPDecoder,
        },
        DynamicImage, ImageDecoder, ImageFormat,
    };
    use std::io::Cursor;
    let stopped = |at: u8| progress.fetch_max(at, Relaxed) == CANCELLED;
    if bytes.len() as u64 > PICTURE_MEMORY || stopped(1) {
        return None;
    }
    let input = Cursor::new(bytes);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(PICTURE_MEMORY);
    let mut decoder: Box<dyn ImageDecoder + '_> = match image::guess_format(bytes).ok()? {
        ImageFormat::Png => {
            let png = PngDecoder::with_limits(input, limits.clone()).ok()?;
            // (An animated PNG would lose its animation.)
            if png.is_apng().ok()? {
                return None;
            }
            Box::new(png)
        }
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(input).ok()?),
        ImageFormat::WebP => {
            let webp = WebPDecoder::new(input).ok()?;
            if webp.has_animation() {
                return None;
            }
            Box::new(webp)
        }
        _ => return None,
    };
    if decoder.total_bytes() > PICTURE_MEMORY {
        return None;
    }
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    if stopped(30) {
        return None;
    }
    let mut rgb = if img.color().has_alpha() {
        let rgba = img.into_rgba8();
        image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
            let [r, g, b, a] = rgba.get_pixel(x, y).0;
            image::Rgb([r, g, b].map(|c| 255 - (((255 - c) as u16 * a as u16 + 127) / 255) as u8))
        })
    } else {
        img.into_rgb8()
    };
    // (A little under the limit, as Discord counts the bytes exactly.)
    let (target, mut quality) = match preset {
        Quality::Best => (cap, 97),
        Quality::Balanced => (cap * 95 / 100, 92),
        Quality::Small => (cap / 2, 65),
    };
    loop {
        if stopped(50) {
            return None;
        }
        let mut buf = Vec::new();
        JpegEncoder::new_with_quality(&mut buf, quality)
            .encode_image(&rgb)
            .ok()?;
        let size = buf.len() as u64;
        if size <= target {
            return Some(Output {
                data: UploadData::Memory(buf.into()),
                size,
                extension: "jpg",
            });
        }
        drop(buf);
        if quality > 92 {
            quality = (quality - 1).max(92);
            continue;
        }
        if quality == 92 && size < target * 2 {
            quality = 84;
            progress.fetch_max(65, Relaxed);
            continue;
        }
        if rgb.dimensions() == (1, 1) {
            return None;
        }
        // JPEG size grows with the pixel count: scale both sides by the
        // square root of how much too big it is, and at least by 15 %.
        let scale = (target as f64 / size as f64).sqrt().min(0.85);
        let side = |n: u32| ((n as f64 * scale) as u32).max(1);
        rgb = image::imageops::thumbnail(&rgb, side(rgb.width()), side(rgb.height()));
        progress.fetch_max(85, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_follow_discord_web() {
        let none: &[String] = &[];
        assert_eq!(limit(None, false, 0, none), 10 * MB);
        assert_eq!(limit(Some(0), true, 1, none), 10 * MB);
        assert_eq!(limit(Some(3), false, 0, none), 50 * MB);
        assert_eq!(limit(Some(1), false, 0, none), 50 * MB);
        assert_eq!(limit(Some(2), false, 0, none), 500 * MB);
        // The 1 GiB experiment only raises Nitro's.
        assert_eq!(limit(Some(2), true, 0, none), 1024 * MB);
        assert_eq!(limit(Some(3), true, 0, none), 50 * MB);
        // The server's limit counts when it is higher.
        assert_eq!(limit(None, false, 2, none), 50 * MB);
        assert_eq!(limit(None, false, 3, none), 100 * MB);
        assert_eq!(limit(Some(3), false, 3, none), 100 * MB);
        assert_eq!(limit(Some(2), false, 3, none), 500 * MB);
        assert_eq!(
            limit(None, false, 0, &["MAX_FILE_SIZE_50_MB".into()]),
            50 * MB
        );
        assert_eq!(
            limit(None, false, 1, &["MAX_FILE_SIZE_100_MB".into()]),
            100 * MB
        );
    }

    #[test]
    fn limit_labels() {
        assert_eq!(limit_label(10 * MB), "10 MB");
        assert_eq!(limit_label(500 * MB), "500 MB");
        assert_eq!(limit_label(1024 * MB), "1 GB");
    }

    #[test]
    fn what_tiles_show() {
        let cap = 10 * MB;
        // Small enough, or nothing CompressToFit can do: nothing.
        assert_eq!(decide(None, cap, cap, true, None), None);
        assert_eq!(decide(None, cap + 1, cap, false, None), None);
        // Too big: compressed, unless cancelled (offered again) or failed.
        assert_eq!(
            decide(None, cap + 1, cap, true, None),
            Some(Control::Queued)
        );
        assert_eq!(
            decide(None, cap + 1, cap, true, Some(Stop::Cancelled)),
            Some(Control::Offer)
        );
        assert_eq!(decide(None, cap + 1, cap, true, Some(Stop::Failed)), None);
        // Running shows its progress, never 100 % before it is done.
        assert_eq!(
            decide(Some(40), cap + 1, cap, true, None),
            Some(Control::Running(40))
        );
        assert_eq!(
            decide(Some(100), cap + 1, cap, true, None),
            Some(Control::Running(99))
        );
    }

    fn upload(data: UploadData, is_image: bool) -> PendingUpload {
        PendingUpload {
            name: "f".into(),
            description: String::new(),
            spoiler: false,
            anonymise: None,
            size: 0,
            data,
            is_image,
            uri: "bytes://f".into(),
        }
    }

    #[test]
    fn kinds() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png: Arc<[u8]> = png.into_inner().into();
        assert_eq!(
            kind(&upload(UploadData::Memory(png.clone()), true)),
            Some(Kind::Picture)
        );
        // Text pasted as message.txt is no picture, whatever its bytes.
        assert_eq!(kind(&upload(UploadData::Memory(png), false)), None);
        let gif: Arc<[u8]> = Arc::from(&b"GIF89a\x01\x00\x01\x00"[..]);
        assert_eq!(kind(&upload(UploadData::Memory(gif), true)), None);
        assert_eq!(kind(&upload(UploadData::Disk("a.zip".into()), false)), None);
        #[cfg(windows)]
        assert_eq!(
            kind(&upload(UploadData::Disk("C:/clips/Clip.MP4".into()), false)),
            Some(Kind::Video)
        );
    }

    #[test]
    fn new_names() {
        for (before, after) in [
            ("shot.png", "shot.jpg"),
            ("a.b.webp", "a.b.jpg"),
            ("noext", "noext.jpg"),
            (".png", ".png.jpg"),
        ] {
            let mut name = before.to_owned();
            rename(&mut name, "jpg");
            assert_eq!(name, after);
        }
    }

    #[test]
    fn transparency_becomes_white_and_cancel_stops() {
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 0]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let p = AtomicU8::new(0);
        let out = picture(png.get_ref(), MB, &p, Quality::Balanced).unwrap();
        let UploadData::Memory(b) = out.data else {
            panic!("a picture stays in memory")
        };
        let decoded = image::load_from_memory(&b).unwrap().into_rgb8();
        assert!(decoded.as_raw().iter().all(|&v| v >= 250));
        p.store(CANCELLED, Relaxed);
        assert!(picture(png.get_ref(), MB, &p, Quality::Balanced).is_none());
    }

    #[test]
    fn pictures_end_up_under_the_limit() {
        let img = image::RgbImage::from_fn(256, 256, |x, y| {
            image::Rgb([x as u8, y as u8, (x * y) as u8])
        });
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let p = AtomicU8::new(0);
        let out = picture(png.get_ref(), 3000, &p, Quality::Balanced).unwrap();
        let UploadData::Memory(b) = out.data else {
            panic!("a picture stays in memory")
        };
        assert_eq!(out.size, b.len() as u64);
        assert!(out.size <= 2850);
        assert_eq!(out.extension, "jpg");
        assert!(image::load_from_memory(&b).unwrap().width() < 256);
        assert!(picture(b"not a picture", 3000, &p, Quality::Balanced).is_none());
    }
}
