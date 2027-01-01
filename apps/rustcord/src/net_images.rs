//! Image downloads for egui (avatars, emoji, attachments).
//!
//! egui_extras' HTTP loader opens a new connection per image with no limit,
//! which with hundreds of custom emoji floods the network and starves the
//! Discord connection. This loader shares one pooled HTTP/2 client and runs at
//! most a few downloads at a time; failures are retried after a short pause.

use discord::pictures::{Answer, Pictures, Refused};
use eframe::egui::{
    self,
    load::{
        Bytes, BytesLoadResult, BytesLoader, BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint,
        SizedTexture, TextureLoadResult, TextureLoader, TexturePoll,
    },
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_CONCURRENT: usize = 12;
/// What pictures' servers other than Discord's are told is asking.
const NAME: &str = concat!("RustCord/", env!("CARGO_PKG_VERSION"));
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Downloaded (still compressed) image files kept in memory.
const BYTES_BUDGET: usize = 48 * 1024 * 1024;
/// With a disk cache, a downloaded file is only needed until it's decoded
/// (the texture then holds the picture); one not asked for in this long is
/// dropped from memory and re-read from disk if it's ever needed again.
/// (30 s: a channel's worth of pictures and clips is ~40 MB of files.)
const BYTES_TTL: Duration = Duration::from_secs(30);
/// Textures not drawn for this long are freed.
const TEXTURE_TTL: Duration = Duration::from_secs(45);
const EMOJI_TTL: Duration = Duration::from_secs(600);

/// Windows-rendered or Discord custom emoji, or one of the emoji styles'.
fn is_emoji(uri: &str) -> bool {
    uri.starts_with("winemoji://") || uri.contains("/emojis/") || uri.starts_with(JSDELIVR)
}

/// The emoji styles' pictures are on jsDelivr. Some providers, and DNS
/// services that filter ads, block it.
const JSDELIVR: &str = "https://cdn.jsdelivr.net/";

/// Everywhere a picture is to be had, the usual address first: jsDelivr has
/// a second one, and its files are GitHub's and npm's.
fn addresses(url: &str) -> Vec<String> {
    let mut all = vec![url.to_string()];
    let Some(path) = url.strip_prefix(JSDELIVR) else { return all };
    all.push(format!("https://fastly.jsdelivr.net/{path}"));
    let tagged = path.strip_prefix("gh/").and_then(|p| p.split_once('@')).and_then(|(repo, at)| Some((repo, at.split_once('/')?)));
    if let Some((repo, (version, file))) = tagged {
        all.push(format!("https://raw.githubusercontent.com/{repo}/v{version}/{file}"));
    } else if let Some(file) = path.strip_prefix("npm/") {
        all.push(format!("https://unpkg.com/{file}"));
    }
    all
}

/// How long to wait for an address of a picture that has others.
const NEXT_ADDRESS: Duration = Duration::from_secs(10);

/// Asks for a picture: at the address that answered last time, `known`, then
/// at the others. (That there is no such picture is an answer too.)
async fn ask(pictures: &Pictures, all: &[String], known: &AtomicUsize) -> Result<Answer, Refused> {
    let first = known.load(Ordering::Relaxed);
    let mut left = all.len();
    loop {
        left -= 1;
        let at = (first + all.len() - 1 - left) % all.len();
        let answer = pictures.get(&all[at], (left > 0).then_some(NEXT_ADDRESS)).await;
        match &answer {
            Err(e) if left > 0 && e.status != Some(404) => continue,
            Ok(_) if at != first => known.store(at, Ordering::Relaxed),
            _ => {}
        }
        return answer;
    }
}

/// [`ask`] for the picture at `url`, wherever else it may be.
async fn ask_for(pictures: &Pictures, url: &str) -> Result<Answer, Refused> {
    static ANSWERS: AtomicUsize = AtomicUsize::new(0);
    let all = addresses(url);
    if all.len() == 1 {
        return ask(pictures, &all, &AtomicUsize::new(0)).await;
    }
    let before = ANSWERS.load(Ordering::Relaxed);
    let answer = ask(pictures, &all, &ANSWERS).await;
    let now = ANSWERS.load(Ordering::Relaxed);
    if now != before {
        log::info!("images: emoji come from {} now, the address before didn't answer", all[now].split('/').nth(2).unwrap_or_default());
    }
    answer
}

/// A faint square with round corners.
fn faint_square() -> egui::ColorImage {
    const SIDE: usize = 32;
    const CORNER: f32 = 8.0;
    let mut image = egui::ColorImage::new([SIDE, SIDE], egui::Color32::TRANSPARENT);
    for (i, pixel) in image.pixels.iter_mut().enumerate() {
        // (From the middle of the pixel to the box the corners are round.)
        let off = |v: usize| ((v as f32 + 0.5 - SIDE as f32 / 2.0).abs() - (SIDE as f32 / 2.0 - CORNER)).max(0.0);
        let inside = (CORNER + 0.5 - off(i % SIDE).hypot(off(i / SIDE))).clamp(0.0, 1.0);
        *pixel = egui::Color32::from_rgba_unmultiplied(128, 128, 128, (70.0 * inside) as u8);
    }
    image
}

enum Entry {
    Pending,
    Ready(Arc<[u8]>, Option<String>, Instant),
    Failed(String, Instant),
}

/// RustCord's own URI tweaks live in the fragment (`#.gif`, `#still`, `#fit=`): the server
/// never sees it, so cache and fetch by the URL without it.
fn without_fragment(uri: &str) -> &str {
    uri.split('#').next().unwrap_or(uri)
}

/// A downloaded SVG, drawn by [`crate::svg`] at the size it's shown at.
fn is_svg(uri: &str) -> bool {
    without_fragment(uri).split('?').next().unwrap_or(uri).ends_with(".svg")
}

/// `#fit=<w>x<h>`: a picture drawn at most that big (in pixels), however big
/// the file is. It's decoded, then shrunk to just cover that size, so a 4560 px
/// wide banner shown 1200 px wide doesn't take 28 MB of RAM and more on the GPU.
fn fit_of(uri: &str) -> Option<(u32, u32)> {
    let (_, tweak) = uri.rsplit_once("#fit=")?;
    let (w, h) = tweak.split_once('x')?;
    Some((w.parse().ok().filter(|w| *w > 0)?, h.parse().ok().filter(|h| *h > 0)?))
}

/// The size Discord was asked to shrink the picture to, if it came much bigger:
/// it's the whole one then (see `discord::pictures`).
fn asked_for(uri: &str, picture: &image::DynamicImage) -> Option<(u32, u32)> {
    let (_, query) = without_fragment(uri).split_once('?')?;
    let side = |name: &str| query.split('&').find_map(|p| p.strip_prefix(name)?.parse::<u32>().ok()).filter(|n| *n > 0);
    Some((side("width=")?, side("height=")?)).filter(|(w, h)| picture.width() / 3 > w / 2 && picture.height() / 3 > h / 2)
}

/// `picture` shrunk (never grown) until it just covers `w` × `h`.
fn shrink_to_cover(picture: image::DynamicImage, (w, h): (u32, u32)) -> image::DynamicImage {
    let scale = (w as f32 / picture.width() as f32).max(h as f32 / picture.height() as f32);
    if scale >= 1.0 {
        return picture;
    }
    let size = |n: u32| ((n as f32 * scale).round() as u32).max(1);
    picture.resize_exact(size(picture.width()), size(picture.height()), image::imageops::FilterType::Triangle)
}

/// Per-frame URIs of animations → the animation: `x.gif#12` → `x.gif`
/// (egui's GIF frames), `x.mp4#vframe=3` → `x.mp4` (RustCord's GIF videos).
fn gif_base(uri: &str) -> Option<&str> {
    if let Some((base, _)) = crate::video::split_frame_uri(uri) {
        return Some(base);
    }
    let (base, frame) = uri.rsplit_once('#')?;
    frame.parse::<usize>().ok()?;
    base.contains(".gif").then_some(base)
}

/// Decodes downloaded images (PNG / JPEG / WebP / SVG, and the first frame
/// of a GIF) on background threads. egui_extras decodes on the UI thread, which
/// stutters when a channel's avatars, emoji and pictures arrive at once.
///
/// GIFs only ever play through the shared player (`video`, see
/// `video::clip_key`). A GIF's own address given to egui ("x.gif") arrives
/// here as "x.gif#<frame>", egui's way of playing GIFs itself; left to
/// egui_extras that decodes the whole file on the UI thread, keeps every
/// frame, and redraws at the GIF's own pace. Here it is simply the GIF's
/// first frame: a still.
pub struct FastImages {
    cache: Arc<Mutex<HashMap<String, Decoded>>>,
    jobs: Jobs,
}

/// Pictures waiting to be decoded. The smallest file goes first: an avatar
/// or emoji (a few KB) no longer waits behind big pictures and banners that
/// take a hundred times longer, as it did first come, first served.
type Jobs = Arc<(Mutex<Vec<Job>>, std::sync::Condvar)>;

/// A file to decode: its address, bytes, and (for an SVG) the size to draw it at.
type Job = (String, Arc<[u8]>, SizeHint);

/// The next picture to decode (the smallest), waiting for one if none is queued.
fn next_job(jobs: &Jobs) -> Job {
    let (queue, ready) = &**jobs;
    let mut q = queue.lock().expect("decode queue");
    loop {
        if let Some(i) = (0..q.len()).min_by_key(|&i| q[i].1.len()) {
            return q.swap_remove(i);
        }
        q = ready.wait(q).expect("decode queue");
    }
}

enum Decoded {
    /// Queued or decoding; when it was last asked for.
    Pending(Instant),
    /// The pixels, and when they were last asked for.
    Ready(Arc<egui::ColorImage>, Instant),
    Failed(String),
}

/// A decoded picture is handed to the GPU the first time it is drawn and
/// dropped here right then. One that is never drawn (it scrolled out of view
/// while it was still decoding: a channel settling at its bottom leaves
/// dozens, 13 MB apiece for big attachments) used to stay for good; now it
/// goes after this long unasked-for, and is decoded again if it comes back.
const DECODED_TTL: Duration = Duration::from_secs(12);

/// A queued picture nobody has asked for in this long (it scrolled out of
/// view, its popout closed) is skipped instead of decoded: a channel
/// scrolled through quickly queued every picture it passed, and the two
/// decoders worked through all of them after the fact. Asked for again, it
/// is queued again.
const UNWANTED_AFTER: Duration = Duration::from_secs(2);

/// The decoded-pictures cache, for [`drop_stale_decoded`].
static DECODED: std::sync::OnceLock<Arc<Mutex<HashMap<String, Decoded>>>> = std::sync::OnceLock::new();

/// Drop decoded pictures nobody has drawn or asked for lately.
pub fn drop_stale_decoded() {
    let Some(cache) = DECODED.get() else { return };
    if let Ok(mut c) = cache.lock() {
        c.retain(|_, d| match d {
            Decoded::Ready(_, asked) => asked.elapsed() < DECODED_TTL,
            _ => true,
        });
    }
}

/// Straight-alpha RGBA bytes as egui's pixels, converted where they are: a
/// picture is never in memory twice over (a big attachment: 8 MB more for
/// the copy, on each decoder thread).
///
/// The colours are premultiplied as they're stored, the way browsers do it
/// (egui's own `from_rgba_unmultiplied` does it in linear light, which
/// lifts faint pixels: the near-invisible dither around Discord's Nitro
/// artwork showed as a grey box).
pub fn rgba_into_image(size: [usize; 2], mut rgba: Vec<u8>) -> egui::ColorImage {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    let pixels = bytemuck::allocation::try_cast_vec(rgba).unwrap_or_else(|(_, rgba)| bytemuck::cast_slice(&rgba).to_vec());
    egui::ColorImage { size, pixels }
}

/// A loaded file's bytes for a decoder thread: the cache's own copy, shared,
/// not a fresh one (a GIF in the picker runs to several MB).
pub fn shared_bytes(bytes: egui::load::Bytes) -> Arc<[u8]> {
    match bytes {
        egui::load::Bytes::Shared(b) => b,
        egui::load::Bytes::Static(b) => Arc::from(b),
    }
}

/// The most memory one decode may take: a small file can claim a huge size
/// ("decompression bomb") and take gigabytes.
pub const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;

/// What RustCord decodes at most (stills and each animation frame).
pub fn picture_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits
}

/// Decode a downloaded picture, refusing anything absurdly large (see
/// [`picture_limits`]).
pub fn decode_limited(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(picture_limits());
    reader.decode()
}

/// [`decode_limited`], the right way up: a phone's photos say which way that
/// is, in a note that's gone once they're saved anew.
pub fn decode_upright(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(picture_limits());
    let mut decoder = reader.into_decoder()?;
    let way = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = image::DynamicImage::from_decoder(decoder)?;
    picture.apply_orientation(way);
    Ok(picture)
}

/// `picture`, no wider or higher than `most`. A big photo is shrunk fast to
/// twice that first, then with Lanczos3. (Lanczos3 over a whole 50-megapixel
/// photo took seconds, with the window stopped meanwhile; this looks the same.)
pub fn shrink(picture: image::DynamicImage, most: u32) -> image::DynamicImage {
    let longest = picture.width().max(picture.height());
    if longest <= most {
        return picture;
    }
    let picture = if longest > most * 2 { picture.thumbnail(most * 2, most * 2) } else { picture };
    picture.resize(most, most, image::imageops::FilterType::Lanczos3)
}

/// `decode`'s result, or `Err` if it panicked: a decoder thread lives on
/// after a file that trips a bug in a decoder, instead of leaving every
/// picture after it loading forever.
pub fn survive_panic<T>(what: &str, decode: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).unwrap_or_else(|_| {
        log::warn!("{what}: the decoder crashed on a file, which is skipped");
        Err(format!("{what} decoder crashed"))
    })
}

impl FastImages {
    pub fn install(ctx: &egui::Context) {
        let cache: Arc<Mutex<HashMap<String, Decoded>>> = Default::default();
        let _ = DECODED.set(cache.clone());
        let jobs: Jobs = Default::default();
        for i in 0..2 {
            let (jobs, cache, ctx) = (jobs.clone(), cache.clone(), ctx.clone());
            let _ = std::thread::Builder::new().name(format!("obsidian-decode-{i}")).spawn(move || loop {
                let (uri, bytes, hint) = next_job(&jobs);
                let wanted = cache.lock().is_ok_and(|mut c| match c.get(&uri) {
                    Some(Decoded::Pending(asked)) if asked.elapsed() < UNWANTED_AFTER => true,
                    Some(Decoded::Pending(_)) => {
                        c.remove(&uri);
                        false
                    }
                    _ => false,
                });
                if !wanted {
                    // (One still on screen that went unasked only because no
                    // frame was drawn asks again on the next and is queued again.)
                    ctx.request_repaint();
                    continue;
                }
                let decoded = survive_panic("picture", || {
                    if is_svg(&uri) {
                        return crate::svg::rasterize(&bytes, hint);
                    }
                    let picture = decode_limited(&bytes).map_err(|e| e.to_string())?;
                    let rgba = match fit_of(&uri).or_else(|| asked_for(&uri, &picture)) {
                        Some(box_size) => shrink_to_cover(picture, box_size),
                        None => picture,
                    }
                    .into_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    // An avatar: its dominant colour, for profiles without a
                    // banner; an invite's picture: the two it's shaded with.
                    if crate::palette::wants(&uri) {
                        crate::palette::remember(&uri, crate::palette::pair(rgba.as_raw(), size[0], size[1]));
                    }
                    Ok(rgba_into_image(size, rgba.into_raw()))
                });
                let decoded = match decoded {
                    Ok(image) => Decoded::Ready(Arc::new(image), Instant::now()),
                    Err(e) => Decoded::Failed(e),
                };
                if let Ok(mut c) = cache.lock() {
                    if matches!(c.get(&uri), Some(Decoded::Pending(_))) {
                        c.insert(uri, decoded);
                    }
                }
                drop(bytes);
                crate::diagnostics::tidy_this_thread();
                crate::diagnostics::release_this_threads_memory();
                ctx.request_repaint();
            });
        }
        ctx.add_image_loader(Arc::new(Self { cache, jobs }));
    }
}

impl ImageLoader for FastImages {
    fn id(&self) -> &str {
        egui::generate_loader_id!(FastImages)
    }

    fn load(&self, ctx: &egui::Context, uri: &str, hint: SizeHint) -> ImageLoadResult {
        let web = uri.starts_with("https://") || uri.starts_with(crate::ui::person_look::SCHEME);
        // The player's frames aren't this loader's. (A GIF is: its first frame.)
        let video_frame = crate::video::split_frame_uri(uri).is_some();
        if !web || video_frame {
            return Err(LoadError::NotSupported);
        }
        match self.cache.lock().expect("decoded").get_mut(uri) {
            Some(Decoded::Ready(img, asked)) => {
                *asked = Instant::now();
                return Ok(ImagePoll::Ready { image: img.clone() });
            }
            Some(Decoded::Pending(asked)) => {
                *asked = Instant::now();
                return Ok(ImagePoll::Pending { size: None });
            }
            Some(Decoded::Failed(e)) => return Err(LoadError::Loading(e.clone())),
            None => {}
        }
        match ctx.try_load_bytes(uri)? {
            BytesPoll::Pending { size } => Ok(ImagePoll::Pending { size }),
            BytesPoll::Ready { bytes, .. } => {
                self.cache.lock().expect("decoded").insert(uri.to_string(), Decoded::Pending(Instant::now()));
                let (queue, ready) = &*self.jobs;
                queue.lock().expect("decode queue").push((uri.to_string(), shared_bytes(bytes), hint));
                ready.notify_one();
                Ok(ImagePoll::Pending { size: None })
            }
        }
    }

    fn forget(&self, uri: &str) {
        if let Ok(mut c) = self.cache.lock() {
            c.remove(uri);
        }
        // (And its queued copy of the file, if it was still waiting.)
        if let Ok(mut q) = self.jobs.0.lock() {
            q.retain(|(u, _, _)| u != uri);
        }
    }

    fn forget_all(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
        if let Ok(mut q) = self.jobs.0.lock() {
            q.clear();
        }
    }

    fn byte_size(&self) -> usize {
        self.cache
            .lock()
            .map(|c| c.values().map(|d| if let Decoded::Ready(i, _) = d { i.pixels.len() * 4 } else { 0 }).sum())
            .unwrap_or(0)
    }
}

/// A cached texture: when it was last drawn, and for an animation (see
/// `video`), which frame of the clip it currently holds.
struct Texture {
    handle: egui::TextureHandle,
    /// For its time-out: moved on by time with nothing drawn (see `sweep`).
    used: Instant,
    /// When it was really last drawn (for [`drop_used_between`]).
    seen: Instant,
    frame: Option<usize>,
}

/// Textures for every image, freed when not drawn for [`TEXTURE_TTL`].
/// egui's default loader keeps every image ever shown, on the GPU and as
/// decoded pixels in RAM, for as long as the app runs.
///
/// An animation (`<url>#vframe=<n>`) is one texture per clip whose pixels
/// are replaced as it plays, not one texture per frame: a 150-frame clip
/// would otherwise allocate 150 GPU textures (70 MB at 400×300) that then
/// sit in this cache, and allocate a new one on every frame while playing.
pub struct LruTextures {
    cache: Mutex<HashMap<(String, egui::TextureOptions), Texture>>,
    last_sweep: Mutex<Instant>,
}

/// The texture cache, for [`drop_used_between`].
static TEXTURES: std::sync::OnceLock<Arc<LruTextures>> = std::sync::OnceLock::new();

/// Drop what was last used within the `stretches` (from, to) and not since:
/// the pictures of menus, popouts or players that have just closed (see
/// `decompress`). What is on screen now was drawn after them, so it stays.
/// Emoji keep their long time-out, so pickers still open at once, and so do
/// files that aren't on disk (attachments, and files too big for it), which
/// would otherwise have to be downloaded again. Decoded clips are left to
/// their own release (`video::release_idle`, 10 s without playing): one can
/// be in use with no texture drawn (a profile effect between its layers).
/// Returns the textures dropped.
pub fn drop_used_between(ctx: &egui::Context, stretches: &[(Instant, Instant)]) -> usize {
    let within = |t: Instant| stretches.iter().any(|&(from, to)| t >= from && t <= to);
    if let Some(cache) = DECODED.get() {
        if let Ok(mut c) = cache.lock() {
            c.retain(|uri, d| !matches!(d, Decoded::Ready(_, asked) if within(*asked) && !is_emoji(uri)));
        }
    }
    if let Some(cache) = FILES.get() {
        let on_disk = crate::paths::cache_dir().is_some();
        if let Ok(mut c) = cache.lock() {
            c.retain(|url, e| {
                !matches!(e, Entry::Ready(bytes, _, used)
                    if within(*used) && on_disk && keep_on_disk(url) && bytes.len() <= DISK_MAX_FILE && !is_emoji(url))
            });
        }
    }
    let Some(textures) = TEXTURES.get() else { return 0 };
    textures.evict(ctx, |uri, tex| !is_emoji(uri) && within(tex.seen), false)
}

impl LruTextures {
    pub fn install(ctx: &egui::Context) {
        let textures = TEXTURES.get_or_init(|| Arc::new(Self { cache: Default::default(), last_sweep: Mutex::new(Instant::now()) }));
        ctx.add_texture_loader(textures.clone());
    }

    fn forget_decoded(ctx: &egui::Context, uri: &str) {
        for l in ctx.loaders().image.lock().iter() {
            l.forget(uri);
        }
    }

    /// Free textures that haven't been drawn lately, and the decoded
    /// animations behind them.
    fn sweep(&self, ctx: &egui::Context) {
        // Time with no picture drawn at all (the window hidden in the tray or
        // minimised, or idle without a repaint) doesn't count toward a
        // texture's age: otherwise the first frame back freed everything on
        // screen, and every avatar and picture loaded again.
        let paused = {
            let mut last = self.last_sweep.lock().expect("sweep");
            let gap = last.elapsed();
            if gap < Duration::from_secs(5) {
                return;
            }
            *last = Instant::now();
            gap.saturating_sub(Duration::from_secs(10))
        };
        if !paused.is_zero() {
            for tex in self.cache.lock().expect("textures").values_mut() {
                tex.used += paused;
            }
        }
        drop_stale_decoded();
        crate::video::release_idle();
        // Emoji are small and come back all the time (pickers, reactions):
        // kept much longer so pickers open at once.
        self.evict(ctx, |uri, tex| tex.used.elapsed() >= if is_emoji(uri) { EMOJI_TTL } else { TEXTURE_TTL }, true);
    }

    /// Free the textures `drop` picks, and (`clips`) the decoded animations
    /// behind them that no texture left still shows. Returns how many went.
    fn evict(&self, ctx: &egui::Context, drop: impl Fn(&str, &Texture) -> bool, clips: bool) -> usize {
        let mut gone = 0;
        let mut gone_clips = HashSet::new();
        let still_used: HashSet<String> = {
            let mut cache = self.cache.lock().expect("textures");
            cache.retain(|(uri, _), tex| {
                let keep = !drop(uri, tex);
                if !keep {
                    gone += 1;
                    if tex.frame.is_some() {
                        gone_clips.insert(uri.clone());
                    } else if let Some(b) = gif_base(uri) {
                        gone_clips.insert(b.to_string());
                    }
                }
                keep
            });
            cache.iter().filter_map(|((u, _), tex)| if tex.frame.is_some() { Some(u.clone()) } else { gif_base(u).map(String::from) }).collect()
        };
        if clips {
            for b in gone_clips.difference(&still_used) {
                Self::forget_decoded(ctx, b);
            }
        }
        gone
    }
}

/// A playing clip has moved on to frame `idx` (see `video::show_pictures`):
/// writes it into the textures that show the clip.
pub fn show_picture(clip: &str, idx: usize, image: impl FnOnce() -> Arc<egui::ColorImage>) {
    let Some(textures) = TEXTURES.get() else { return };
    let mut cache = textures.cache.lock().expect("textures");
    let mut behind: Vec<_> = cache.iter_mut().filter(|((uri, _), tex)| uri == clip && tex.frame.is_some_and(|f| f != idx)).collect();
    if behind.is_empty() {
        return;
    }
    let image = image();
    for ((_, options), tex) in &mut behind {
        tex.put(image.clone(), *options);
        tex.frame = Some(idx);
        (tex.used, tex.seen) = (Instant::now(), Instant::now());
    }
}

impl Texture {
    /// A clip's next picture.
    fn put(&mut self, image: Arc<egui::ColorImage>, options: egui::TextureOptions) {
        // Same size (every frame of a clip is): write into the texture's
        // memory instead of having the GPU allocate it anew ~30 times a
        // second per clip.
        if self.handle.size() == image.size {
            self.handle.set_partial([0, 0], image, options);
        } else {
            self.handle.set(image, options);
        }
    }
}

impl LruTextures {
    /// What shows in place of an emoji that can't be had.
    fn no_emoji(&self, ctx: &egui::Context, options: egui::TextureOptions) -> SizedTexture {
        const NAME: &str = "no-emoji";
        let kept = || self.cache.lock().expect("textures").get_mut(&(NAME.to_string(), options)).map(|tex| {
            (tex.used, tex.seen) = (Instant::now(), Instant::now());
            SizedTexture::from_handle(&tex.handle)
        });
        kept().unwrap_or_else(|| {
            let handle = ctx.load_texture(NAME, faint_square(), options);
            let texture = SizedTexture::from_handle(&handle);
            self.cache.lock().expect("textures").insert((NAME.to_string(), options), Texture { handle, used: Instant::now(), seen: Instant::now(), frame: None });
            texture
        })
    }
}

impl TextureLoader for LruTextures {
    fn id(&self) -> &str {
        egui::generate_loader_id!(LruTextures)
    }

    fn load(&self, ctx: &egui::Context, uri: &str, options: egui::TextureOptions, hint: SizeHint) -> TextureLoadResult {
        self.sweep(ctx);
        // Animations are keyed by the clip, not the frame.
        let (base, frame) = match crate::video::split_frame_uri(uri) {
            Some((b, f)) => (b, Some(f)),
            None => (uri, None),
        };
        // Pictures are mostly drawn smaller than they are (a 72 px emoji at
        // 20 px, a 48 px one at 22 px): give every texture mipmaps, so
        // shrinking averages the pixels like a browser does. Plain linear
        // filtering skips most of them, which leaves jagged, speckled edges.
        // Not for playing clips, whose pixels are replaced on every frame.
        let mut options = options;
        if frame.is_none() && options.minification == egui::TextureFilter::Linear && options.mipmap_mode.is_none() {
            options.mipmap_mode = Some(egui::TextureFilter::Linear);
        }
        let key = (base.to_string(), options);
        let shown = {
            let mut cache = self.cache.lock().expect("textures");
            match cache.get_mut(&key) {
                Some(tex) => {
                    (tex.used, tex.seen) = (Instant::now(), Instant::now());
                    Some((SizedTexture::from_handle(&tex.handle), tex.frame))
                }
                None => None,
            }
        };
        if let Some((texture, current)) = shown {
            if frame.is_none() || frame == current {
                return Ok(TexturePoll::Ready { texture });
            }
            // The clip moved on: replace the pixels in the same texture.
            // Until the frame is decoded, keep showing the one RustCord has.
            return match ctx.try_load_image(uri, hint)? {
                ImagePoll::Pending { .. } => Ok(TexturePoll::Ready { texture }),
                ImagePoll::Ready { image } => {
                    let mut cache = self.cache.lock().expect("textures");
                    match cache.get_mut(&key) {
                        Some(tex) => {
                            tex.put(image, options);
                            tex.frame = frame;
                            Ok(TexturePoll::Ready { texture: SizedTexture::from_handle(&tex.handle) })
                        }
                        // Forgotten meanwhile: start over next frame.
                        None => Ok(TexturePoll::Pending { size: None }),
                    }
                }
            };
        }
        let image = match ctx.try_load_image(uri, hint) {
            // (Not egui's red sign: a line of text can be full of them.)
            Err(LoadError::Loading(_)) if is_emoji(uri) => return Ok(TexturePoll::Ready { texture: self.no_emoji(ctx, options) }),
            image => image?,
        };
        match image {
            ImagePoll::Pending { size } => Ok(TexturePoll::Pending { size }),
            ImagePoll::Ready { image } => {
                let handle = ctx.load_texture(base, image, options);
                let texture = SizedTexture::from_handle(&handle);
                self.cache.lock().expect("textures").insert(key, Texture { handle, used: Instant::now(), seen: Instant::now(), frame });
                // The pixels are on the GPU now: drop the decoded copy. An
                // animation keeps its decoded frames until `sweep` frees it.
                if frame.is_none() && gif_base(uri).is_none() {
                    Self::forget_decoded(ctx, uri);
                }
                Ok(TexturePoll::Ready { texture })
            }
        }
    }

    fn forget(&self, uri: &str) {
        let base = crate::video::split_frame_uri(uri).map(|(b, _)| b).unwrap_or(uri);
        // (A clip's texture goes by its key.)
        let clip = crate::video::clip_key(base);
        self.cache.lock().expect("textures").retain(|(u, _), _| u != base && *u != clip);
    }

    fn forget_all(&self) {
        self.cache.lock().expect("textures").clear();
    }

    fn byte_size(&self) -> usize {
        self.cache.lock().map(|c| c.values().map(|t| t.handle.byte_size()).sum()).unwrap_or(0)
    }
}

pub struct NetImages {
    pictures: Pictures,
    runtime: tokio::runtime::Runtime,
    permits: Arc<tokio::sync::Semaphore>,
    cache: Arc<Mutex<HashMap<String, Entry>>>,
    /// On-disk copies of downloaded images (avatars, icons, emoji…), so the
    /// next launch shows them without downloading.
    disk: Option<Arc<std::path::Path>>,
    last_sweep: Mutex<Instant>,
}

impl NetImages {
    /// Drop files nobody has asked for in [`BYTES_TTL`] (they're on disk).
    fn sweep(&self, cache: &mut HashMap<String, Entry>) {
        if self.disk.is_none() {
            return;
        }
        let mut last = self.last_sweep.lock().expect("sweep");
        if last.elapsed() < Duration::from_secs(20) {
            return;
        }
        *last = Instant::now();
        cache.retain(|_, e| match e {
            Entry::Ready(_, _, used) => used.elapsed() < BYTES_TTL,
            _ => true,
        });
    }
}

/// Disk cache size cap; the oldest files go first.
const DISK_BUDGET: u64 = 400 * 1024 * 1024;
/// (32 MB: animated banners, profile effects and nameplates run to 10-16 MB,
/// and a file that isn't on disk has to stay in memory or be downloaded again.)
const DISK_MAX_FILE: usize = 32 * 1024 * 1024;

/// A picture bigger than this isn't downloaded at all.
const MAX_DOWNLOAD: usize = 64 * 1024 * 1024;

/// Why a picture didn't arrive.
enum Fetch {
    Net(Refused),
    TooBig,
}

/// Shared bytes, `n` of them, all zero, to be filled in place.
fn zeroed_shared(n: usize) -> Arc<[u8]> {
    // SAFETY: zero is a valid `u8`.
    unsafe { Arc::<[u8]>::new_zeroed_slice(n).assume_init() }
}

/// A download's bytes, as the shared buffer the cache keeps. When the server
/// says how many there are they're read straight into it, so the file isn't in
/// memory twice for a moment (gathered, then copied to be shared) as GIFs
/// scroll into view. Read in pieces, so a file bigger than it said stops at
/// the cap.
async fn read_body(resp: &mut Answer) -> Result<Arc<[u8]>, Fetch> {
    let mut body = Vec::new();
    if let Some(n) = resp.length.map(|n| n as usize) {
        let mut buf = zeroed_shared(n);
        let mut filled = 0;
        loop {
            let slots = Arc::get_mut(&mut buf).expect("not shared yet");
            let Some(chunk) = resp.chunk().await.map_err(Fetch::Net)? else {
                return Ok(if filled == n { buf } else { Arc::from(&slots[..filled]) });
            };
            match slots.get_mut(filled..filled + chunk.len()) {
                Some(dst) => {
                    dst.copy_from_slice(&chunk);
                    filled += chunk.len();
                }
                // More than it said: the rest gathered as for an unknown length.
                None => {
                    body.extend_from_slice(&slots[..filled]);
                    body.extend_from_slice(&chunk);
                    break;
                }
            }
        }
    }
    while let Some(chunk) = resp.chunk().await.map_err(Fetch::Net)? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_DOWNLOAD {
            return Err(Fetch::TooBig);
        }
    }
    Ok(Arc::from(body))
}

/// A file from the disk cache, read straight into the shared buffer the cache
/// keeps (not read, then copied).
fn read_file(path: &std::path::Path) -> Option<Arc<[u8]>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = zeroed_shared(usize::try_from(file.metadata().ok()?.len()).ok()?);
    file.read_exact(Arc::get_mut(&mut buf)?).ok()?;
    Some(buf)
}

/// Earlier avatars are cache-only. Never fall back to a download on a miss.
pub(crate) fn cached_avatar(url: &str) -> Option<Arc<[u8]>> {
    if let Some(Entry::Ready(bytes, _, _)) = FILES.get()?.lock().ok()?.get(url) {
        return Some(bytes.clone());
    }
    let file = FETCHER.get()?.disk.as_ref()?.join(disk_name(url));
    if file.metadata().ok()?.len() > 512 * 1024 { return None; }
    read_file(&file)
}

/// The disk cache's folder (under RustCord's cache folder).
const DISK_DIR: &str = "img-v2";

/// May this picture be kept on disk? Avatars, icons, emoji, banners and
/// Discord's own artwork, yes. Attachments (what people send, DMs included)
/// and pictures from links (embeds, through Discord's proxy) only ever stay
/// in memory: they'd otherwise sit on disk unencrypted, readable by anything
/// that runs as you.
fn keep_on_disk(url: &str) -> bool {
    let private = ["/attachments/", "/ephemeral-attachments/", "/external/"];
    !(private.iter().any(|p| url.contains(p)) || url.contains("://images-ext-"))
}

/// The downloaded-files cache, for the two functions below.
static FILES: std::sync::OnceLock<Arc<Mutex<HashMap<String, Entry>>>> = std::sync::OnceLock::new();

/// What [`fetch_uncached`] downloads with (see [`Fetcher`]).
static FETCHER: std::sync::OnceLock<Fetcher> = std::sync::OnceLock::new();

/// How often a wait in [`fetch_uncached`] looks whether it was called off.
const CALL_OFF_CHECK: Duration = Duration::from_millis(25);

/// A picture for use outside egui that must not be kept anywhere (a
/// notification's avatar): the bytes RustCord already holds for it, in memory
/// or in the disk cache, or else a download that is neither cached nor written
/// to disk, so nothing of it outlives its use. A download the loader already
/// has under way is waited for, not made twice. None if it isn't there by
/// `deadline`, or as soon as `cancelled` says so. It blocks: never call it on
/// the UI thread.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fetch_uncached(url: &str, deadline: Instant, cancelled: &dyn Fn() -> bool) -> Option<Arc<[u8]>> {
    let url = without_fragment(url);
    if let Some(own) = crate::ui::person_look::file_of(url) {
        return read_file(&own);
    }
    // (Never plain http, as for every picture.)
    if !url.starts_with("https://") {
        return None;
    }
    while let Some(files) = FILES.get() {
        let loading = match files.lock().ok()?.get(url) {
            Some(Entry::Ready(bytes, _, _)) => return Some(bytes.clone()),
            Some(Entry::Pending) => true,
            // (It failed a moment ago: not asked for again so soon.)
            Some(Entry::Failed(_, at)) if at.elapsed() < RETRY_AFTER => return None,
            Some(Entry::Failed(..)) | None => false,
        };
        if !loading {
            break;
        }
        if Instant::now() >= deadline || cancelled() {
            return None;
        }
        std::thread::sleep(CALL_OFF_CHECK);
    }
    FETCHER.get()?.fetch(url, deadline, cancelled)
}

/// The image loader's client and runtime, and its disk cache folder.
struct Fetcher {
    pictures: Pictures,
    runtime: tokio::runtime::Handle,
    disk: Option<Arc<std::path::Path>>,
}

impl Fetcher {
    /// [`fetch_uncached`] past the loader's memory: the disk cache, or else a
    /// download kept nowhere. Called from a plain thread, not one of tokio's.
    fn fetch(&self, url: &str, deadline: Instant, cancelled: &dyn Fn() -> bool) -> Option<Arc<[u8]>> {
        let file = self.disk.as_ref().filter(|_| keep_on_disk(url)).map(|d| d.join(disk_name(url)));
        if let Some(bytes) = file.and_then(|f| read_file(&f)).filter(|b| !b.is_empty()) {
            return Some(bytes);
        }
        if Instant::now() >= deadline || cancelled() {
            return None;
        }
        let sent = Instant::now();
        let download = async {
            let mut resp = ask_for(&self.pictures, url).await.map_err(Fetch::Net)?;
            if resp.length.is_some_and(|n| n > MAX_DOWNLOAD as u64) {
                return Err(Fetch::TooBig);
            }
            read_body(&mut resp).await
        };
        let called_off = async {
            while !cancelled() {
                tokio::time::sleep(CALL_OFF_CHECK).await;
            }
        };
        // The timers are made in here, inside the runtime: made outside it,
        // on a plain thread, tokio panics.
        let result = self.runtime.block_on(async {
            tokio::select! {
                result = download => Some(result),
                () = tokio::time::sleep_until(deadline.into()) => None,
                () = called_off => None,
            }
        });
        match result {
            Some(Ok(bytes)) => {
                discord::reqlog::record_media("GET", url, sent, Some(200), bytes.len() as u64, None);
                Some(bytes)
            }
            Some(Err(Fetch::TooBig)) => {
                discord::reqlog::record_media("GET", url, sent, Some(200), 0, Some("too big; not loaded".into()));
                None
            }
            Some(Err(Fetch::Net(e))) => {
                let why = if e.status.is_some() { None } else { Some("couldn't connect".to_string()) };
                discord::reqlog::record_media("GET", url, sent, e.status, 0, why);
                None
            }
            None => {
                let why = if cancelled() { "called off" } else { "timed out" };
                discord::reqlog::record_media("GET", url, sent, None, 0, Some(why.into()));
                None
            }
        }
    }
}

/// Drop downloaded files nobody has asked for lately. The cache used to be
/// swept only when another image was requested, so an idle window kept
/// tens of MB of already-decoded files for as long as it stayed idle.
pub fn drop_stale_files() {
    let Some(cache) = FILES.get() else { return };
    if let Ok(mut c) = cache.lock() {
        c.retain(|_, e| match e {
            Entry::Ready(_, _, used) => used.elapsed() < BYTES_TTL,
            _ => true,
        });
    }
}

/// An address as it may be logged: the server, what kind of thing it is there
/// (on Discord's own) and what kind of file. The log is sent to others: who
/// posted which file where, a link's signature and the address of a picture
/// that Discord only passes on are nobody's business.
pub fn log_url(url: &str) -> String {
    let plain = url.split(['?', '#']).next().unwrap_or(url);
    let Some((server, path)) = plain.split_once("://").map(|(_, rest)| rest.split_once('/').unwrap_or((rest, ""))) else { return "…".into() };
    let short = |s: &&str| (1..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric());
    let ending = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map(|(_, ending)| ending).filter(short);
    let kind = path.split_once('/').map(|(kind, _)| kind).filter(|_| discord::pictures::is_discords(url));
    let mut place = format!("{}/", server.rsplit('@').next().unwrap_or(server));
    if let Some(kind) = kind {
        place += kind;
        place.push('/');
    }
    place.push('…');
    if let Some(ending) = ending {
        place.push('.');
        place += ending;
    }
    place
}

/// Forget every picture kept on disk (logging out: they belong to the account
/// that left). The folder itself stays, the running loader writes into it.
pub fn clear_disk() {
    let Some(dir) = crate::paths::cache_dir().map(|d| d.join(DISK_DIR)) else { return };
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let _ = std::fs::remove_file(e.path());
    }
}

/// Drop one downloaded file: it has been decoded and its bytes aren't
/// needed again unless it is decoded anew (then it comes back from disk).
pub fn forget_file(url: &str) {
    let Some(cache) = FILES.get() else { return };
    if let Ok(mut c) = cache.lock() {
        if matches!(c.get(without_fragment(url)), Some(Entry::Ready(..))) {
            c.remove(without_fragment(url));
        }
    }
}

/// File name for a URL (FNV-1a hash + length; collisions are harmless
/// enough here: at worst a wrong picture until the cache is cleared).
fn disk_name(url: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}{:04x}", url.len() & 0xffff)
}

/// Keep the disk cache under budget (runs once, in the background).
fn prune_disk(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, std::path::PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().or_else(|_| m.accessed()).ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= DISK_BUDGET {
        return;
    }
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= DISK_BUDGET * 3 / 4 {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

impl NetImages {
    pub fn install(ctx: &egui::Context) {
        // Cached images are read from disk on tokio's blocking pool, which by
        // default grows to 512 threads: a start-up with a few hundred cached
        // avatars, icons and emoji spun up ~100 of them, and the allocator
        // keeps pages for every thread that ever allocated (measured
        // 2026-11-17: 25 threads / ~380 MB private in one run, 100 threads /
        // ~540 MB in the next). A few readers are as fast: the disk is the limit.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(3)
            .thread_keep_alive(Duration::from_secs(2))
            .on_thread_park(crate::diagnostics::release_this_threads_memory)
            .thread_name("obsidian-images")
            .enable_all()
            .build()
            .expect("image runtime");
        let pictures = Pictures::new(NAME, MAX_CONCURRENT);
        let root = crate::paths::cache_dir();
        let disk = root.as_ref().map(|r| r.join(DISK_DIR)).filter(|d| std::fs::create_dir_all(d).is_ok());
        if let Some(d) = disk.clone() {
            let old = root.map(|r| r.join("img-v1"));
            let _ = std::thread::Builder::new().name("obsidian-cache-prune".into()).spawn(move || {
                // The cache before 0.4.7 also held attachments (DM pictures):
                // it goes, once.
                if let Some(old) = old.filter(|o| o.is_dir()) {
                    crate::cache::remove_tree(&old);
                }
                prune_disk(&d)
            });
        }
        let cache: Arc<Mutex<HashMap<String, Entry>>> = Default::default();
        let _ = FILES.set(cache.clone());
        let disk: Option<Arc<std::path::Path>> = disk.map(Arc::from);
        let _ = FETCHER.set(Fetcher { pictures: pictures.clone(), runtime: runtime.handle().clone(), disk: disk.clone() });
        ctx.add_bytes_loader(Arc::new(Self {
            pictures,
            runtime,
            permits: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT)),
            cache,
            disk,
            last_sweep: Mutex::new(Instant::now()),
        }));
    }
}

impl BytesLoader for NetImages {
    fn id(&self) -> &str {
        egui::generate_loader_id!(NetImages)
    }

    fn load(&self, ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        // A picture of your own for somebody is a file of RustCord's.
        let own = crate::ui::person_look::file_of(uri);
        // (Never plain http: anyone on the network could read or swap the picture.)
        if own.is_none() && !uri.starts_with("https://") {
            return Err(LoadError::NotSupported);
        }
        let uri = without_fragment(uri);
        let mut cache = self.cache.lock().expect("image cache");
        self.sweep(&mut cache);
        match cache.get_mut(uri) {
            Some(Entry::Ready(bytes, mime, used)) => {
                *used = Instant::now();
                return Ok(BytesPoll::Ready { size: None, bytes: Bytes::Shared(bytes.clone()), mime: mime.clone() });
            }
            Some(Entry::Pending) => return Ok(BytesPoll::Pending { size: None }),
            Some(Entry::Failed(e, at)) if at.elapsed() < RETRY_AFTER => return Err(LoadError::Loading(e.clone())),
            _ => {}
        }
        cache.insert(uri.to_string(), Entry::Pending);
        drop(cache);

        let (pictures, permits, cache, ctx, url) =
            (self.pictures.clone(), self.permits.clone(), self.cache.clone(), ctx.clone(), uri.to_string());
        let disk = self.disk.clone();
        self.runtime.spawn(async move {
            // On disk from an earlier run? Then no download at all.
            let is_own = own.is_some();
            let file = own.or_else(|| disk.as_ref().filter(|_| keep_on_disk(&url)).map(|d| d.join(disk_name(&url))));
            if let Some(f) = file.clone() {
                let read = tokio::task::spawn_blocking(move || read_file(&f)).await.ok().flatten();
                if let Some(bytes) = read.filter(|b| !b.is_empty()) {
                    if let Ok(mut c) = cache.lock() {
                        if matches!(c.get(&url), Some(Entry::Pending)) {
                            c.insert(url, Entry::Ready(bytes, None, Instant::now()));
                        }
                    }
                    ctx.request_repaint();
                    return;
                }
            }
            if is_own {
                if let Ok(mut c) = cache.lock() {
                    c.insert(url, Entry::Failed("the file is gone".into(), Instant::now()));
                }
                ctx.request_repaint();
                return;
            }
            let _permit = permits.acquire_owned().await;
            // Forgotten while it waited its turn (its popout closed, the
            // memory flush): nothing to fetch it for.
            if !cache.lock().is_ok_and(|c| matches!(c.get(&url), Some(Entry::Pending))) {
                return;
            }
            let sent = std::time::Instant::now();
            let result = async {
                let mut resp = ask_for(&pictures, &url).await.map_err(Fetch::Net)?;
                let mime = resp.kind.take();
                if resp.length.is_some_and(|n| n > MAX_DOWNLOAD as u64) {
                    return Err(Fetch::TooBig);
                }
                Ok((read_body(&mut resp).await?, mime))
            }
            .await;
            match &result {
                Ok((bytes, _)) => discord::reqlog::record_media("GET", &url, sent, Some(200), bytes.len() as u64, None),
                Err(Fetch::TooBig) => discord::reqlog::record_media("GET", &url, sent, Some(200), 0, Some("too big; not loaded".into())),
                // (Not the error's text: it carries the signed link.)
                Err(Fetch::Net(e)) => {
                    let why = if e.status.is_some() { None } else if e.timed_out { Some("timed out") } else { Some("couldn't connect") };
                    discord::reqlog::record_media("GET", &url, sent, e.status, 0, why.map(String::from));
                }
            }
            let entry = match result {
                Ok((bytes, mime)) => {
                    if bytes.len() >= 4 * 1024 * 1024 {
                        log::info!("images: a {:.1} MB file ({})", bytes.len() as f64 / 1048576.0, log_url(&url));
                    }
                    if let (Some(f), true) = (file, bytes.len() <= DISK_MAX_FILE) {
                        let b = bytes.clone();
                        tokio::task::spawn_blocking(move || {
                            // Write then rename, so a half-written file is never read.
                            let tmp = f.with_extension("part");
                            if std::fs::write(&tmp, &b).is_ok() {
                                let _ = std::fs::rename(&tmp, &f);
                            }
                        });
                    }
                    Entry::Ready(bytes, mime, Instant::now())
                }
                Err(Fetch::TooBig) => {
                    log::info!("images: over {} MB, not loaded ({})", MAX_DOWNLOAD / (1024 * 1024), log_url(&url));
                    Entry::Failed("the file is too big to show".into(), Instant::now())
                }
                Err(Fetch::Net(e)) => {
                    // (A chat can hold a hundred: the first ones say it.)
                    static SAID: AtomicUsize = AtomicUsize::new(0);
                    let level = if e.status != Some(404) && SAID.fetch_add(1, Ordering::Relaxed) < 30 { log::Level::Info } else { log::Level::Debug };
                    log::log!(level, "image failed: {}: {e}", log_url(&url));
                    if e.status == Some(404) {
                        crate::emoji::mark_missing(&url);
                    }
                    Entry::Failed(e.to_string(), Instant::now())
                }
            };
            if let Ok(mut c) = cache.lock() {
                // Only store if nobody called forget() in the meantime.
                if matches!(c.get(&url), Some(Entry::Pending)) {
                    c.insert(url.clone(), entry);
                }
                // Keep within budget: drop the least recently used files, but
                // never the one that just came. A file over three quarters of
                // the budget (36-64 MB) used to drop itself here before its
                // decoder could take it, and was downloaded again, endlessly.
                let size = |e: &Entry| if let Entry::Ready(b, _, _) = e { b.len() } else { 0 };
                let mut total: usize = c.values().map(size).sum();
                if total > BYTES_BUDGET {
                    let mut by_age: Vec<(Instant, String, usize)> = c
                        .iter()
                        .filter(|(k, _)| **k != url)
                        .filter_map(|(k, e)| if let Entry::Ready(b, _, t) = e { Some((*t, k.clone(), b.len())) } else { None })
                        .collect();
                    by_age.sort_by_key(|(t, _, _)| *t);
                    for (_, k, n) in by_age {
                        if total <= BYTES_BUDGET * 3 / 4 {
                            break;
                        }
                        c.remove(&k);
                        total -= n;
                    }
                }
            }
            ctx.request_repaint();
        });
        Ok(BytesPoll::Pending { size: None })
    }

    fn forget(&self, uri: &str) {
        if let Ok(mut c) = self.cache.lock() {
            c.remove(without_fragment(uri));
        }
    }

    fn forget_all(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
    }

    fn byte_size(&self) -> usize {
        self.cache
            .lock()
            .map(|c| c.values().map(|e| if let Entry::Ready(b, _, _) = e { b.len() } else { 0 }).sum())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod decode_order_tests {
    use super::*;

    #[test]
    fn the_smallest_picture_is_decoded_first() {
        let jobs: Jobs = Default::default();
        for (name, size) in [("banner", 900), ("avatar", 9), ("picture", 90)] {
            jobs.0.lock().unwrap().push((name.to_string(), Arc::from(vec![0u8; size]), SizeHint::default()));
        }
        let order: Vec<String> = (0..3).map(|_| next_job(&jobs).0).collect();
        assert_eq!(order, ["avatar", "picture", "banner"]);
    }
}

#[cfg(test)]
mod tests {
    use super::{addresses, ask, asked_for, fit_of, log_url, shrink_to_cover};
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_picture_that_came_whole_is_shrunk_as_discord_would_have() {
        let url = "https://media.discordapp.net/attachments/1/2/a.png?ex=1&is=2&hm=3&width=400&height=300";
        let came = |w, h| asked_for(url, &image::DynamicImage::new_rgba8(w, h));
        assert_eq!(came(4000, 3000), Some((400, 300)));
        // (As asked for, and a pixel off.)
        assert_eq!(came(400, 300), None);
        assert_eq!(came(401, 301), None);
        assert_eq!(asked_for("https://cdn.discordapp.com/attachments/1/2/a.png?ex=1", &image::DynamicImage::new_rgba8(4000, 3000)), None);
    }

    #[test]
    fn the_log_says_what_kind_of_picture_it_was_and_no_more() {
        for (url, logged) in [
            ("https://media.discordapp.net/attachments/123/456/my%20cat.png?ex=1&is=2&hm=3&width=4", "media.discordapp.net/attachments/….png"),
            ("https://images-ext-1.discordapp.net/external/aB_c/https/example.com/me/secret.jpg?width=4", "images-ext-1.discordapp.net/external/….jpg"),
            ("https://cdn.discordapp.com/soundboard-sounds/1581234567890123456", "cdn.discordapp.com/soundboard-sounds/…"),
            ("https://name:password@example.com/me/secret.thing.jpeg#still", "example.com/….jpeg"),
            ("https://example.com/a.very-long-name", "example.com/…"),
            ("https://example.com", "example.com/…"),
            ("C:\\Users\\name\\cat.png", "…"),
        ] {
            assert_eq!(log_url(url), logged);
        }
    }

    #[test]
    fn a_fitted_picture_shrinks_to_cover_its_box() {
        assert_eq!(fit_of("https://cdn.discordapp.com/a.webp#fit=1600x534"), Some((1600, 534)));
        assert_eq!(fit_of("https://cdn.discordapp.com/a.webp#still"), None);
        assert_eq!(fit_of("https://cdn.discordapp.com/a.webp#fit=0x5"), None);
        let banner = image::DynamicImage::new_rgba8(4560, 1520);
        let fitted = shrink_to_cover(banner, (1600, 534));
        // (Covering: the box's height decides here, the width runs over.)
        assert_eq!((fitted.width(), fitted.height()), (1602, 534));
        let small = shrink_to_cover(image::DynamicImage::new_rgba8(546, 570), (1600, 534));
        assert_eq!((small.width(), small.height()), (546, 570));
    }

    #[test]
    fn colours_are_premultiplied_like_a_browser_does() {
        let image = super::rgba_into_image([3, 1], vec![255, 255, 255, 1, 200, 100, 50, 128, 10, 20, 30, 255]);
        let px: Vec<[u8; 4]> = image.pixels.iter().map(|c| c.to_array()).collect();
        // (In linear light the faint white would come out as 13, not 1.)
        assert_eq!(px, vec![[1, 1, 1, 1], [100, 50, 25, 128], [10, 20, 30, 255]]);
    }

    /// A fetcher like the loader's, with its own runtime and no disk cache.
    fn fetcher() -> (tokio::runtime::Runtime, super::Fetcher) {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let fetcher = super::Fetcher { pictures: super::Pictures::new(super::NAME, 1), runtime: runtime.handle().clone(), disk: None };
        (runtime, fetcher)
    }

    #[test]
    fn emoji_have_more_than_one_address() {
        let twemoji = addresses("https://cdn.jsdelivr.net/gh/jdecked/twemoji@17.0.2/assets/72x72/1f600.png");
        assert_eq!(twemoji[1], "https://fastly.jsdelivr.net/gh/jdecked/twemoji@17.0.2/assets/72x72/1f600.png");
        assert_eq!(twemoji[2], "https://raw.githubusercontent.com/jdecked/twemoji/v17.0.2/assets/72x72/1f600.png");
        let fluent = addresses("https://cdn.jsdelivr.net/npm/@lobehub/fluent-emoji-3d@1.1.0/assets/1f600.webp");
        assert_eq!(fluent[2], "https://unpkg.com/@lobehub/fluent-emoji-3d@1.1.0/assets/1f600.webp");
        assert_eq!(addresses("https://cdn.discordapp.com/emojis/1.webp"), ["https://cdn.discordapp.com/emojis/1.webp"]);
    }

    /// A web server that gives everyone this answer.
    fn server(answer: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x.png", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(stream, "HTTP/1.1 {answer}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });
        url
    }

    #[test]
    fn a_picture_is_asked_for_where_it_can_be_had() {
        let (runtime, fetcher) = fetcher();
        let known = AtomicUsize::new(0);
        let get = |all: &[String]| runtime.block_on(ask(&fetcher.pictures, all, &known)).map(|_| 200).map_err(|e| e.status);
        // (Nothing listens on port 9.)
        let nobody = "http://127.0.0.1:9/x.png".to_string();
        let all = [nobody.clone(), server("451 Unavailable For Legal Reasons"), server("200 OK")];
        assert_eq!(get(&all), Ok(200));
        assert_eq!(known.load(Ordering::Relaxed), 2, "asked first from now on");
        assert_eq!(get(&all), Ok(200));
        // That there is no such picture is an answer: nobody else is asked.
        known.store(0, Ordering::Relaxed);
        assert_eq!(get(&[server("404 Not Found"), server("200 OK")]), Err(Some(404)));
        assert_eq!(get(&[nobody.clone(), nobody]), Err(None));
        assert_eq!(known.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_picture_fetched_from_a_plain_thread_fails_without_a_panic() {
        let (_runtime, fetcher) = fetcher();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        // (Nothing listens on port 9: the connection is refused at once.)
        let plain_thread = std::thread::spawn(move || fetcher.fetch("https://127.0.0.1:9/x.png", deadline, &|| false));
        assert_eq!(plain_thread.join().expect("the fetch panicked"), None);
    }

    #[test]
    fn a_fetch_that_hangs_ends_at_its_deadline_or_when_called_off() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};
        // A server that takes the connection and never answers.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/x.png", silent.local_addr().unwrap());
        let (_runtime, fetcher) = fetcher();
        let fetcher = std::sync::Arc::new(fetcher);

        let started = Instant::now();
        let (f, u) = (fetcher.clone(), url.clone());
        let timed = std::thread::spawn(move || f.fetch(&u, Instant::now() + Duration::from_millis(300), &|| false));
        assert_eq!(timed.join().unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());

        let off = std::sync::Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let flag = off.clone();
        let cancelled = std::thread::spawn(move || {
            fetcher.fetch(&url, Instant::now() + Duration::from_secs(60), &|| flag.load(Ordering::Relaxed))
        });
        std::thread::sleep(Duration::from_millis(200));
        off.store(true, Ordering::Relaxed);
        assert_eq!(cancelled.join().unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }
}
