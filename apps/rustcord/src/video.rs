//! Everything that moves: GIF embeds ("gifv" from Tenor, Klipy, Giphy… are
//! MP4 clips), GIF files, animated emoji, avatars and banners. Each is decoded
//! once in the background (MP4 by Windows' Media Foundation, GIF by the image
//! crate), scaled to display size, and served to egui as images under
//! `<url>#vframe=<n>`.
//!
//! All animations share one clock that redraws at most [`TICK_MS`] apart:
//! letting each GIF ask for redraws at its own frame times made the window
//! redraw 100+ times a second with a few on screen. And between two frames
//! that anything else needs, only their pictures change: see
//! [`show_pictures`].

use eframe::egui::{
    self,
    epaint::{VideoColors, VideoFormat, VideoImage},
    load::{BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint},
    ColorImage,
};
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const FRAME_TAG: &str = "#vframe=";
/// Frames are scaled down to what Discord shows at most (400×300), unless
/// more of the screen's pixels are asked for (see [`shown_key`]).
const MAX_W: usize = 400;
const MAX_H: usize = 300;
/// Longer clips keep every n-th frame so memory stays bounded.
const MAX_FRAMES: usize = 150;
/// A thumbnail clip (see [`thumb_key`]) keeps at most this many: a picker
/// plays every tile in view at once.
const MAX_THUMB_FRAMES: usize = 75;
const THUMB_TAG: &str = "@thumb=";
const EFFECT_TAG: &str = "@effect=";
const SHOWN_TAG: &str = "@shown=";
/// Most pixels a frame decoded for its place on screen has (640×400): more
/// than nearly every GIF is made of, and a long clip stays at ~25 MB.
const SHOWN_AREA: f32 = 640.0 * 400.0;
/// Largest size a profile effect layer is decoded to (Discord's are smaller).
const EFFECT_MAX: (usize, usize) = (640, 1100);

/// The key of profile effect layer `url`'s clip decoded for a card `w` px
/// wide (rounded up to 64 so cards of nearly the same size share it): the
/// layer is drawn as wide as the card, so pixels beyond that are never seen.
/// Nameplates are decoded for the width they're drawn at the same way.
pub fn effect_key(url: &str, w: f32) -> String {
    let up = ((w.max(64.0) / 64.0).ceil() as usize * 64).min(EFFECT_MAX.0);
    format!("{url}#{EFFECT_TAG}{up}")
}

/// The key of `url`'s clip decoded for a tile `w`×`h` px (rounded up to 32 so
/// a slightly different layout reuses it), with fewer frames kept: a grid
/// of GIFs then costs what its tiles show, not 400×300 a clip.
pub fn thumb_key(url: &str, w: f32, h: f32) -> String {
    let up = |v: f32| ((v.max(32.0) / 32.0).ceil() as usize * 32).min(MAX_W.max(MAX_H));
    format!("{url}{THUMB_TAG}{}x{}", up(w), up(h))
}

/// The key of `url`'s clip decoded for the `w`×`h` px of the screen it is
/// drawn at, when that is more than the usual 400×300: on a scaled screen, or
/// in the picture viewer, a clip of the usual size looked soft. While this
/// one is being decoded, one of the same file in another size stands in.
pub fn shown_key(url: &str, w: f32, h: f32) -> std::borrow::Cow<'_, str> {
    if (w <= MAX_W as f32 && h <= MAX_H as f32) || w * h <= 0.0 {
        return url.into();
    }
    let k = (SHOWN_AREA / (w * h)).sqrt().min(1.0);
    format!("{url}#{SHOWN_TAG}{}x{}", (w * k).ceil(), (h * k).ceil()).into()
}

/// (largest width, largest height, most frames) a GIF or MP4 clip is decoded to.
fn decode_limits(key: &str) -> (usize, usize, usize) {
    decode_limits_within(key, (MAX_W, MAX_H))
}

/// [`decode_limits`], with `normal` as the size limit when the key isn't a
/// thumbnail's.
fn decode_limits_within(key: &str, normal: (usize, usize)) -> (usize, usize, usize) {
    let fragment = key.rsplit('#').next().unwrap_or("");
    if let Some(w) = fragment.strip_prefix(EFFECT_TAG).and_then(|w| w.parse::<usize>().ok()) {
        // As wide as the card; the height follows the picture's shape.
        return (w.clamp(1, EFFECT_MAX.0), EFFECT_MAX.1, MAX_FRAMES);
    }
    let size = |tag: &str| fragment.rsplit_once(tag).and_then(|(_, s)| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.trim_end_matches('~').parse().ok()?)));
    if let Some((w, h)) = size(SHOWN_TAG) {
        return (w, h, MAX_FRAMES);
    }
    match size(THUMB_TAG) {
        Some((w, h)) => (usize::min(w, MAX_W), usize::min(h, MAX_W), MAX_THUMB_FRAMES),
        None => (normal.0, normal.1, MAX_FRAMES),
    }
}

/// Whether `url`'s clip is decoded, decoding or released (asking for its
/// frames then starts nothing new).
pub fn known(url: &str) -> bool {
    LOADER.get().is_some_and(|l| l.clips.lock().is_ok_and(|c| c.get(clip_key(url).as_ref()).is_some_and(|s| !matches!(s, State::Wanted(..)))))
}
/// One shared animation clock: ~30 redraws a second at most.
const TICK_MS: u64 = 33;
/// How long a clip has to stay in view before its file is fetched and
/// decoded. A channel opening, or a jump to its latest messages, draws the
/// clips it scrolls past for a frame or two: each one's decode (several MB,
/// up to a second of a decoder thread) went ahead, queued in front of the
/// clips that stayed on screen, and was thrown away ten seconds later.
const SETTLE: Duration = Duration::from_millis(100);
/// A clip that hasn't played for this long (scrolled away, no longer hovered,
/// or RustCord isn't the focused window) gives its frames back and keeps only
/// the first, as its still. Its file is in the image cache (memory, then
/// disk), so playing it again costs a decode, not a download.
const IDLE: Duration = Duration::from_secs(10);
/// Frames kept, at most, for clips that are playing or played lately: past
/// it, the clips longest out of view give theirs back sooner. Scrolling
/// through the GIF picker decodes a clip for every tile (1-5 MB each), which
/// over [`IDLE`] reached 170-200 MB. The tiles in view take ~13 MB, and those
/// are always kept (Discord's own picker lets a tile go as soon as it
/// scrolls away). Frames still being decoded count too (see [`InFlight`]).
const KEEP_BYTES: usize = 12 << 20;
/// ...but only clips that last played this long before the latest one did:
/// out of view while others play. A tile scrolled back to shows its first
/// frame until it is decoded again, a fifth of a second. (Nothing plays
/// while RustCord isn't the focused window, and then nothing is let go
/// early.)
const UNSEEN: Duration = Duration::from_millis(250);

/// Decode jobs: (url, file bytes).
static JOBS: OnceLock<Mutex<Sender<(String, Arc<[u8]>)>>> = OnceLock::new();
static CTX: OnceLock<egui::Context> = OnceLock::new();

struct Clip {
    /// Frames kept as they are (small ones: emoji, avatars).
    frames: Vec<Arc<ColorImage>>,
    /// Frames packed and compressed (see [`Frames`]); used when not empty.
    packed: Frames,
    /// When each frame ends, in ms from the start (cumulative).
    ends_ms: Vec<u64>,
}

/// A frame stored the way video stores colour: full-size brightness, colour
/// at half size each way (YUV 4:2:0), 1.5 bytes a pixel instead of RGBA's 4,
/// plus a full-size alpha plane (2.5 bytes) when the frame is see-through.
/// GIF embeds are MP4 clips that already are 4:2:0, so nothing visible is
/// lost there; GIF and WebP files are packed the same way from
/// [`PACK_FROM_PX`] up (a 150-frame clip: ~20 MB instead of ~54 MB). Turned
/// back into RGBA only for the frame being drawn.
struct Packed {
    w: usize,
    h: usize,
    /// Y plane (w × h), then U and V (each ⌈w/2⌉ × ⌈h/2⌉), then alpha (w × h)
    /// for a see-through frame. Colour is premultiplied, as egui keeps it.
    data: Box<[u8]>,
}

/// Frames this big (pixels) and up are packed; smaller ones (emoji, small
/// avatars) stay RGBA: they cost little, and halving their colour would show.
const PACK_FROM_PX: usize = 128 * 128;

/// Packed frames as a clip keeps them: each one as how it differs from the
/// one before (byte by byte), LZ4-compressed, and every [`WHOLE_EVERY`]th
/// whole. From one frame to the next most of a picture stays put (a still
/// background, a slow pan): the differences are mostly zeros, and a clip
/// keeps less than half the bytes (GIF picker clips: 2.2×), losing nothing.
/// Frames are drawn in order, each one a decompression and an addition on
/// top of the one drawn before.
///
/// A clip's compressed frames are one [`Block`] of memory, written as they
/// are decoded: it goes back whole when the clip is let go. Kept a block per
/// frame, they were scattered among the decoder's passing buffers, and a GIF
/// picker scrolled through left 20-50 MB of partly used pages behind for
/// every 24 MB of clips; gathered into one block once decoded, a clip was
/// in memory twice for a moment.
#[derive(Default)]
struct Frames {
    stored: Vec<Stored>,
    /// Every frame's compressed bytes, one after another (see [`Stored::at`]).
    bytes: Block,
    /// The frame added (while decoding) or drawn last, and its index: the
    /// next one is stored or rebuilt from it.
    last: Mutex<Option<(usize, Packed)>>,
}

/// How often a frame is stored whole: a clip drawn out of step (two views
/// of it on clocks of their own) rebuilds at most this many to get to one.
const WHOLE_EVERY: usize = 32;

struct Stored {
    w: usize,
    h: usize,
    /// Where in [`Frames::bytes`] the frame's bytes ([`Packed::data`]) are,
    /// or (`diff`) their difference from the frame before's, LZ4-compressed.
    at: usize,
    lz4_len: usize,
    /// How many bytes that is uncompressed.
    len: usize,
    diff: bool,
}

impl Frames {
    fn push(&mut self, frame: Packed) {
        let i = self.stored.len();
        let last = self.last.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = last.as_ref().filter(|(j, p)| *j + 1 == i && !i.is_multiple_of(WHOLE_EVERY) && (p.w, p.h, p.data.len()) == (frame.w, frame.h, frame.data.len()));
        let (lz4, diff) = match before {
            Some((_, p)) => {
                let d: Vec<u8> = frame.data.iter().zip(p.data.iter()).map(|(a, b)| a.wrapping_sub(*b)).collect();
                (lz4_flex::block::compress(&d), true)
            }
            None => (lz4_flex::block::compress(&frame.data), false),
        };
        let at = self.bytes.len();
        self.bytes.extend(&lz4);
        self.stored.push(Stored { w: frame.w, h: frame.h, at, lz4_len: lz4.len(), len: frame.data.len(), diff });
        *last = Some((i, frame));
    }

    /// Frame `i`'s compressed bytes.
    fn lz4(&self, i: usize) -> &[u8] {
        let s = &self.stored[i];
        &self.bytes[s.at..s.at + s.lz4_len]
    }

    fn len(&self) -> usize {
        self.stored.len()
    }

    fn is_empty(&self) -> bool {
        self.stored.is_empty()
    }

    fn size(&self) -> Option<[usize; 2]> {
        self.stored.first().map(|s| [s.w, s.h])
    }

    fn byte_size(&self) -> usize {
        let last = self.last.lock().map_or(0, |l| l.as_ref().map_or(0, |(_, p)| p.data.len()));
        self.bytes.len() + last
    }

    /// Frame `i` stored whole, or (`on`) frame `i - 1` turned into frame `i`.
    fn rebuild(&self, i: usize, on: Option<Packed>) -> Packed {
        let s = &self.stored[i];
        // (It can't fail: RustCord compressed it. A frame that did would be black.)
        let bytes = lz4_flex::block::decompress(self.lz4(i), s.len).unwrap_or_default();
        match on {
            Some(mut p) if s.diff && bytes.len() == p.data.len() => {
                for (a, d) in p.data.iter_mut().zip(&bytes) {
                    *a = a.wrapping_add(*d);
                }
                p
            }
            _ => Packed { w: s.w, h: s.h, data: bytes.into_boxed_slice() },
        }
    }

    /// `f` of frame `idx` (clamped), rebuilt from the frame drawn last when
    /// it comes before, else from the whole one before it.
    fn with_frame<R>(&self, idx: usize, f: impl FnOnce(&Packed) -> R) -> R {
        let idx = idx.min(self.len().saturating_sub(1));
        let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let whole = (0..=idx).rev().find(|&j| !self.stored[j].diff).unwrap_or(0);
        let (mut at, mut frame) = match last.take() {
            Some((j, p)) if (whole..=idx).contains(&j) => (j, p),
            _ => (whole, self.rebuild(whole, None)),
        };
        while at < idx {
            at += 1;
            frame = self.rebuild(at, Some(frame));
        }
        let out = f(&frame);
        *last = Some((at, frame));
        out
    }

    /// These frames as a clip keeps them: only every `n`-th (stored again: a
    /// kept frame's difference was from a frame that goes).
    fn finish(self, n: usize) -> Frames {
        if n <= 1 {
            return self.done();
        }
        let mut out = Frames::default();
        let mut frame = None;
        for i in 0..self.len() {
            let f = self.rebuild(i, frame.take());
            if i % n == 0 {
                out.push(Packed { w: f.w, h: f.h, data: f.data.clone() });
            }
            frame = Some(f);
        }
        drop(self);
        out.done()
    }

    /// No more frames to come: spare room given back, and decoding's last
    /// frame let go (drawing starts from the first).
    fn done(mut self) -> Frames {
        self.bytes.done();
        self.stored.shrink_to_fit();
        Frames { stored: self.stored, bytes: self.bytes, last: Mutex::new(None) }
    }
}

/// A clip's frames in one block of memory that grows as they are added (see
/// [`Frames`]). From [`MAPPED_FROM`] bytes up it is memory of its own from
/// the system, not a block of the allocator's: the allocator keeps a block's
/// page in RAM, once a thread other than the one that allocated it frees it,
/// until that thread next tidies up. Clips are decoded on the animation
/// threads and let go on others, so scrolling through the GIF picker kept
/// the clips let go over the last several seconds in RAM, 20-30 MB. Memory
/// of its own leaves RAM the moment it is freed, from any thread.
enum Block {
    Heap(Vec<u8>),
    Mapped(Mapping),
}

/// From this size up a [`Block`] is a [`Mapping`]; smaller ones (a clip's
/// still frame) aren't worth a system call.
const MAPPED_FROM: usize = 64 << 10;

/// Room a [`Mapping`] sets aside to grow into, at first: more than a GIF
/// picker clip's frames take (a few MB). Only address space: memory is
/// taken as bytes are written.
const MAPPING_ROOM: usize = 32 << 20;

impl Block {
    /// `bytes` added at the end.
    fn extend(&mut self, bytes: &[u8]) {
        let len = self.len() + bytes.len();
        match self {
            Block::Heap(v) if len >= MAPPED_FROM => {
                if let Some(mut m) = Mapping::new(len.max(MAPPING_ROOM)) {
                    m.extend(v);
                    *self = Block::Mapped(m);
                }
            }
            Block::Mapped(m) if len > m.room => {
                // Out of room: moved to a mapping twice as big.
                let moved = match Mapping::new(len.max(m.room * 2)) {
                    Some(mut bigger) => {
                        bigger.extend(m.bytes());
                        Block::Mapped(bigger)
                    }
                    None => Block::Heap(m.bytes().to_vec()),
                };
                *self = moved;
            }
            _ => {}
        }
        match self {
            Block::Heap(v) => v.extend_from_slice(bytes),
            Block::Mapped(m) => m.extend(bytes),
        }
    }

    /// No more bytes to come: a heap block gives back its spare room.
    fn done(&mut self) {
        if let Block::Heap(v) = self {
            v.shrink_to_fit();
        }
    }
}

impl Default for Block {
    fn default() -> Self {
        Block::Heap(Vec::new())
    }
}

impl std::ops::Deref for Block {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Block::Heap(v) => v,
            Block::Mapped(m) => m.bytes(),
        }
    }
}

/// Memory mapped from the system for one [`Block`]: `room` bytes of address
/// space set aside, of which the first `len` are written. Pages are taken
/// as they are written (never all of `room`), and given back when dropped.
struct Mapping {
    at: std::ptr::NonNull<u8>,
    len: usize,
    room: usize,
    /// Bytes from the start the system has promised memory for (Windows
    /// commits ahead of writing, in steps of [`COMMIT_STEP`]).
    #[cfg(windows)]
    committed: usize,
}

#[cfg(windows)]
const COMMIT_STEP: usize = 64 << 10;

// SAFETY: plain bytes, owned by the mapping alone; shared ones are only read.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    /// None when the system has no address space to give.
    fn new(room: usize) -> Option<Mapping> {
        // SAFETY: a new mapping of `room` bytes, set aside (Windows) or
        // readable and writable, its pages taken when first written (others).
        #[cfg(windows)]
        let at = unsafe {
            use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_RESERVE, PAGE_READWRITE};
            VirtualAlloc(std::ptr::null(), room, MEM_RESERVE, PAGE_READWRITE)
        };
        #[cfg(not(windows))]
        let at = unsafe {
            let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
            let at = libc::mmap(std::ptr::null_mut(), room, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
            if at == libc::MAP_FAILED { std::ptr::null_mut() } else { at }
        };
        let at = std::ptr::NonNull::new(at.cast())?;
        Some(Mapping {
            at,
            len: 0,
            room,
            #[cfg(windows)]
            committed: 0,
        })
    }

    /// `bytes` added at the end; the caller has made sure they fit in `room`.
    fn extend(&mut self, bytes: &[u8]) {
        let len = self.len + bytes.len();
        assert!(len <= self.room, "a mapping grew past its room");
        #[cfg(windows)]
        if len > self.committed {
            let to = len.next_multiple_of(COMMIT_STEP).min(self.room);
            // SAFETY: pages within the mapping's own reserved room.
            let ok = unsafe {
                use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, PAGE_READWRITE};
                !VirtualAlloc(self.at.as_ptr().add(self.committed).cast(), to - self.committed, MEM_COMMIT, PAGE_READWRITE).is_null()
            };
            if !ok {
                std::alloc::handle_alloc_error(std::alloc::Layout::array::<u8>(to).unwrap_or(std::alloc::Layout::new::<u8>()));
            }
            self.committed = to;
        }
        // SAFETY: `len` is within the mapping, and its memory is promised (or,
        // off Windows, taken when written).
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.at.as_ptr().add(self.len), bytes.len()) };
        self.len = len;
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the first `len` bytes at `at` are written, alive as long as `self`.
        unsafe { std::slice::from_raw_parts(self.at.as_ptr(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping `new` made; nothing refers to it any more.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
            VirtualFree(self.at.as_ptr().cast(), 0, MEM_RELEASE);
        }
        #[cfg(not(windows))]
        unsafe {
            libc::munmap(self.at.as_ptr().cast(), self.room);
        }
    }
}

impl Packed {
    fn pack(img: &ColorImage) -> Self {
        let [w, h] = img.size;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let alpha = img.pixels.chunks(64).any(|some| some.iter().fold(255, |least, p| p.a().min(least)) < 255);
        let mut data = vec![0u8; w * h + 2 * cw * ch + if alpha { w * h } else { 0 }];
        let (ys, rest) = data.split_at_mut(w * h);
        let (us, rest) = rest.split_at_mut(cw * ch);
        let (vs, alphas) = rest.split_at_mut(cw * ch);
        brightness(&img.pixels, ys);
        if alpha {
            for (a, px) in alphas.iter_mut().zip(&img.pixels) {
                *a = px.a();
            }
        }
        // Two rows of pixels for each row of colours. A row or column that
        // has no second one stands in for it: the same average.
        for ((rows, us), vs) in img.pixels.chunks((w * 2).max(1)).zip(us.chunks_mut(cw.max(1))).zip(vs.chunks_mut(cw.max(1))) {
            let (above, below) = rows.split_at(w);
            let below = if below.is_empty() { above } else { below };
            let ((above, a), (below, b)) = (above.as_chunks::<2>(), below.as_chunks::<2>());
            colours(above, below, us, vs);
            if let ([a], [b]) = (a, b) {
                [us[cw - 1], vs[cw - 1]] = colour([*a, *a, *b, *b]);
            }
        }
        Self { w, h, data: data.into_boxed_slice() }
    }

    fn unpack(&self) -> ColorImage {
        let (w, h) = (self.w, self.h);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (ys, rest) = self.data.split_at(w * h);
        let (us, rest) = rest.split_at(cw * ch);
        let (vs, alphas) = rest.split_at(cw * ch);
        let mut pixels = vec![egui::Color32::TRANSPARENT; w * h];
        for (y, (out, luma)) in pixels.chunks_mut(w.max(1)).zip(ys.chunks(w.max(1))).enumerate() {
            let (us, vs) = (&us[y / 2 * cw..][..cw], &vs[y / 2 * cw..][..cw]);
            let ((luma, last), (out, last_out)) = (luma.as_chunks::<2>(), out.as_chunks_mut::<2>());
            unpack_pairs(luma, us, vs, out);
            if let ([l], [out]) = (last, last_out) {
                [*out, _] = unpack_pair([*l; 2], us[cw - 1], vs[cw - 1]);
            }
        }
        if !alphas.is_empty() {
            see_through(alphas, &mut pixels);
        }
        ColorImage { size: [w, h], pixels }
    }
}

/// `fn`s the compiler turns into two: one for any CPU, and one that does
/// twice as much at once where the CPU has AVX2, as almost every one since
/// 2013 does. The same sums and the same results, sooner.
macro_rules! wide {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $body:block)*) => { $(
        $(#[$doc])*
        fn $name($($arg: $ty),*) {
            #[inline(always)]
            fn any($($arg: $ty),*) $body
            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = "avx2")]
            fn avx2($($arg: $ty),*) {
                any($($arg),*);
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: this CPU has AVX2.
                return unsafe { avx2($($arg),*) };
            }
            any($($arg),*);
        }
    )* };
}

wide! {
    /// How bright each pixel is.
    fn brightness(pixels: &[egui::Color32], out: &mut [u8]) {
        for (y, px) in out.iter_mut().zip(pixels) {
            *y = ((77 * px.r() as u32 + 150 * px.g() as u32 + 29 * px.b() as u32) >> 8) as u8;
        }
    }

    /// The colour of every two by two pixels, given in pairs.
    fn colours(above: &[[egui::Color32; 2]], below: &[[egui::Color32; 2]], us: &mut [u8], vs: &mut [u8]) {
        for (((u, v), [a, b]), [c, d]) in us.iter_mut().zip(vs).zip(above).zip(below) {
            [*u, *v] = colour([*a, *b, *c, *d]);
        }
    }

    /// A row back as pixels, two at a time (see [`unpack_pair`]).
    fn unpack_pairs(luma: &[[u8; 2]], us: &[u8], vs: &[u8], out: &mut [[egui::Color32; 2]]) {
        for (((out, luma), u), v) in out.iter_mut().zip(luma).zip(us).zip(vs) {
            *out = unpack_pair(*luma, *u, *v);
        }
    }

    /// Gives `pixels` their alpha. (Premultiplied: colour never above it.)
    fn see_through(alphas: &[u8], pixels: &mut [egui::Color32]) {
        for (px, a) in pixels.iter_mut().zip(alphas) {
            *px = egui::Color32::from_rgba_premultiplied(px.r().min(*a), px.g().min(*a), px.b().min(*a), *a);
        }
    }
}

/// The colour (U and V) of four pixels together.
#[inline(always)]
fn colour(four: [egui::Color32; 4]) -> [u8; 2] {
    let [r, g, b] = [0, 1, 2].map(|i| four.iter().map(|px| px[i] as i32).sum::<i32>() / 4);
    let px8 = |v: i32| ((v >> 8) + 128).clamp(0, 255) as u8;
    [px8(-43 * r - 85 * g + 128 * b), px8(128 * r - 107 * g - 21 * b)]
}

/// Two pixels, which share a colour, from their brightness and that colour.
#[inline(always)]
fn unpack_pair(luma: [u8; 2], u: u8, v: u8) -> [egui::Color32; 2] {
    let (u, v) = (u as i32 - 128, v as i32 - 128);
    let (red, green, blue) = ((359 * v) >> 8, -((88 * u + 183 * v) >> 8), (454 * u) >> 8);
    let px8 = |v: i32| v.clamp(0, 255) as u8;
    luma.map(|l| {
        let l = l as i32;
        egui::Color32::from_rgb(px8(l + red), px8(l + green), px8(l + blue))
    })
}

/// Frames as they come out of a decoder, each with how long it shows (ms):
/// big ones packed at once, so a long GIF never sits in memory as RGBA.
///
/// When the file says up front how many frames it has (see
/// [`Collected::expecting`]), only the frames the clip will keep are stored,
/// each showing for as long as the frames it stands for: the same clip as
/// keeping all of them and choosing at the end, without the frames that
/// would be thrown away (a 450-frame GIF held 3× the memory it ends up with).
#[derive(Default)]
struct Collected {
    rgba: Vec<(Arc<ColorImage>, u64)>,
    packed: Frames,
    in_flight: InFlight,
    /// How long each packed frame shows.
    packed_ms: Vec<u64>,
    /// Keep every n-th frame (0: not known, keep all and choose at the end),
    /// and how many frames have come so far.
    keep_every: usize,
    seen: usize,
}

impl Collected {
    /// Collecting a clip of `count` frames (when the file says), of which the
    /// decoder hands over at most `limit`, for a clip of at most `max_frames`.
    fn expecting(count: Option<usize>, limit: usize, max_frames: usize) -> Self {
        let keep_every = count.map_or(0, |n| n.min(limit).div_ceil(max_frames).max(1));
        Self { keep_every, ..Self::default() }
    }

    /// Whether the next frame is one to keep (else [`Self::skip`] it: no
    /// need to scale or pack it).
    fn wants_next(&self) -> bool {
        self.keep_every == 0 || self.seen.is_multiple_of(self.keep_every)
    }

    /// A frame that isn't kept: its time goes to the kept frame before it.
    fn skip(&mut self, ms: u64) {
        self.seen += 1;
        if let Some(last) = self.packed_ms.last_mut() {
            *last += ms;
        } else if let Some(last) = self.rgba.last_mut() {
            last.1 += ms;
        }
    }

    fn push(&mut self, img: ColorImage, ms: u64) {
        if !self.wants_next() {
            return self.skip(ms);
        }
        self.seen += 1;
        if img.pixels.len() >= PACK_FROM_PX {
            self.packed.push(Packed::pack(&img));
            self.packed_ms.push(ms);
            self.in_flight.grew_to(self.packed.byte_size());
        } else {
            self.rgba.push((Arc::new(img), ms));
        }
    }

    fn len(&self) -> usize {
        self.rgba.len() + self.packed.len()
    }

    /// The clip, keeping every n-th frame so at most `max_frames` remain (a
    /// kept frame shows for as long as the frames it stands for).
    fn into_clip(self, max_frames: usize) -> Result<Clip, String> {
        let n = self.len();
        if n == 0 {
            return Err("no frames".into());
        }
        let keep_every = n.div_ceil(max_frames).max(1);
        let mut ends_ms = Vec::with_capacity(n.div_ceil(keep_every));
        let mut t = 0u64;
        let mut keep = |i: usize, ms: u64| {
            t += ms;
            if i % keep_every == keep_every - 1 || i == n - 1 {
                ends_ms.push(t);
            }
            i % keep_every == 0
        };
        let frames: Vec<Arc<ColorImage>> = self.rgba.into_iter().enumerate().filter_map(|(i, (f, ms))| keep(i, ms).then_some(f)).collect();
        for (i, ms) in self.packed_ms.into_iter().enumerate() {
            keep(i, ms);
        }
        Ok(Clip { frames, packed: self.packed.finish(keep_every), ends_ms })
    }
}

impl Clip {
    fn len(&self) -> usize {
        if self.packed.is_empty() {
            self.frames.len()
        } else {
            self.packed.len()
        }
    }

    /// Frame `idx` (clamped), as pixels to draw.
    fn image(&self, idx: usize) -> Arc<ColorImage> {
        if self.packed.is_empty() {
            self.frames[idx.min(self.frames.len().saturating_sub(1))].clone()
        } else {
            Arc::new(self.packed.with_frame(idx, Packed::unpack))
        }
    }

    /// The frame `now` ms into the clip, and when it needs the next one, being
    /// `t` ms on the shared clock.
    fn frame_at(&self, now: u64, t: u64) -> (usize, u64) {
        let idx = self.ends_ms.partition_point(|&end| end <= now).min(self.len() - 1);
        (idx, tick_at(t, t + self.ends_ms[idx].saturating_sub(now)))
    }

    /// The frame to show `t` ms on the shared clock, and when it needs the
    /// next one, if it moves.
    fn at(&self, t: u64) -> (usize, Option<u64>) {
        match self.ends_ms.last() {
            Some(&total) if self.len() > 1 && total > 0 => {
                let (idx, next) = self.frame_at(t % total, t);
                (idx, Some(next))
            }
            _ => (0, None),
        }
    }

    fn byte_size(&self) -> usize {
        self.frames.iter().map(|f| f.pixels.len() * 4).sum::<usize>() + self.packed.byte_size()
    }

    /// This clip with only its first frame (packed, if its frames are: a
    /// third of the memory, or less).
    fn still(&self) -> Clip {
        if self.packed.is_empty() {
            return Clip { frames: vec![self.image(0)], packed: Frames::default(), ends_ms: vec![0] };
        }
        let mut packed = Frames::default();
        self.packed.with_frame(0, |first| packed.push(Packed { w: first.w, h: first.h, data: first.data.clone() }));
        Clip { frames: Vec::new(), packed: packed.finish(1), ends_ms: vec![0] }
    }
}

enum State {
    /// Asked to play, but not for [`SETTLE`] yet: since when it has been
    /// asked for in every frame, and the last frame (pass) it was.
    Wanted(Instant, u64),
    Decoding,
    /// Decoded, and when it last played (see [`IDLE`]).
    Ready(Arc<Clip>, Instant),
    /// Its frames were released: the still, and whether the clip is wanted
    /// again and being decoded.
    Released(Arc<Clip>, bool),
    Failed(String),
}

impl State {
    /// The clip, if it is decoded: it plays now.
    fn play(&mut self) -> Option<Arc<Clip>> {
        let Self::Ready(clip, played) = self else { return None };
        *played = Instant::now();
        Some(clip.clone())
    }
}

#[derive(Default)]
pub struct VideoLoader {
    clips: Mutex<HashMap<String, State>>,
}

static LOADER: OnceLock<Arc<VideoLoader>> = OnceLock::new();

pub fn install(ctx: &egui::Context) {
    let loader = LOADER.get_or_init(|| Arc::new(VideoLoader::default())).clone();
    let _ = CTX.set(ctx.clone());
    // Two decode threads for all animations (not a thread per GIF).
    let (tx, rx) = std::sync::mpsc::channel::<(String, Arc<[u8]>)>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..2 {
        let (rx, ctx) = (rx.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name(format!("obsidian-anim-{i}")).spawn(move || loop {
            let job = rx.lock().ok().and_then(|r| r.recv().ok());
            let Some((key, bytes)) = job else { return };
            // Forgotten while it waited (its picker or popout closed, the
            // memory flush): not decoded at all.
            let wanted = LOADER.get().and_then(|l| l.clips.lock().ok()).is_some_and(|c| matches!(c.get(&key), Some(State::Decoding | State::Released(_, true))));
            if !wanted {
                continue;
            }
            let file = key.clone();
            let result = crate::net_images::survive_panic("animation", || {
                if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
                    // Lottie (Discord's own stickers): JSON drawn frame by frame.
                    decode_lottie(&bytes, &key)
                } else if bytes.starts_with(b"GIF8") {
                    decode_gif(&bytes, decode_limits(&key))
                } else if bytes.starts_with(b"\x89PNG") {
                    // Avatar decorations and profile effects: animated PNG (APNG).
                    decode_apng(&bytes, decode_limits_within(&key, EFFECT_MAX))
                } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
                    decode_webp(&bytes, decode_limits_within(&key, EFFECT_MAX))
                } else if bytes.starts_with(b"\xff\xd8\xff") {
                    // (A JPEG: a USRBG banner that doesn't move.)
                    Err("a still picture".into())
                } else {
                    decode_mp4(&bytes, decode_limits(&key))
                }
            });
            let state = match result {
                Ok(clip) => {
                    let size = clip.frames.first().map(|f| f.size).or_else(|| clip.packed.size()).unwrap_or_default();
                    log::debug!("anim: {} decoded, {} frames at {}x{}, {} KB", crate::net_images::log_url(&key), clip.len(), size[0], size[1], clip.byte_size() / 1024);
                    State::Ready(Arc::new(clip), Instant::now())
                }
                Err(e) => {
                    log::debug!("animation decode failed for {}: {e}", crate::net_images::log_url(&key));
                    State::Failed(e)
                }
            };
            if let Some(l) = LOADER.get() {
                if let Ok(mut c) = l.clips.lock() {
                    // Only if not forgotten meanwhile.
                    if matches!(c.get(&key), Some(State::Decoding | State::Released(_, true))) {
                        c.insert(key, state);
                    }
                }
            }
            // One more clip kept: others out of view may have to make room.
            release_idle();
            drop(bytes);
            // The clip is decoded: its file isn't needed in memory any more.
            crate::net_images::forget_file(clip_source(&file));
            crate::diagnostics::tidy_this_thread();
            crate::diagnostics::release_this_threads_memory();
            ctx.request_repaint();
        });
    }
    let _ = JOBS.set(Mutex::new(tx));
    ctx.add_image_loader(loader);
}

/// The name a clip goes by in here and in its frame URIs. egui plays GIFs by
/// itself: any image whose URI ends in ".gif" or has ".gif#" in it gets
/// "#<frame>" added and goes to egui_extras' GIF loader, which decodes the
/// whole file on the UI thread, keeps every frame at full size, and wakes the
/// window at each GIF's own pace. RustCord's frame URI of a GIF file with no query
/// ("x.gif#vframe=12") looked like that: egui then decoded the whole GIF once
/// per frame *number* (hundreds of MB for a few GIFs, a stall each time) and
/// redrew ~100 times a second. So a clip's key never looks like a GIF to
/// egui: an empty query goes after a final ".gif" ("x.gif" → "x.gif?",
/// "x.gif#anim" → "x.gif?#anim"). [`clip_source`] undoes it for loading.
pub fn clip_key(url: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !url.ends_with(".gif") && !url.contains(".gif#") {
        return Cow::Borrowed(url);
    }
    let (path, fragment) = match url.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (url, None),
    };
    let mut key = String::with_capacity(url.len() + 2);
    key.push_str(path);
    if path.ends_with(".gif") {
        key.push(if path.contains('?') { '&' } else { '?' });
    }
    if let Some(f) = fragment {
        // (Fragments are RustCord's, never sent: anything will do there.)
        key.push('#');
        key.push_str(&f.replace(".gif#", ".gif~#"));
        if f.ends_with(".gif") {
            key.push('~');
        }
    }
    Cow::Owned(key)
}

/// Where a clip's file is: its key without what [`clip_key`] added (a file
/// already in memory, `bytes://…`, is only found under its exact name).
fn clip_source(key: &str) -> &str {
    let path = key.split('#').next().unwrap_or(key);
    if path.ends_with(".gif?") || path.ends_with(".gif&") {
        &path[..path.len() - 1]
    } else {
        path
    }
}

/// What in the frame on screen plays on the shared clock.
#[derive(Default)]
struct Playing {
    /// Clips, by their keys (see [`clip_key`]).
    clips: Vec<String>,
    /// Pictures RustCord draws itself (see [`keep_drawing`]).
    drawn: Vec<(egui::TextureHandle, Box<dyn Fn(f64) -> egui::ColorImage + Send>)>,
    /// When one of them needs its next picture, in ms of egui's time.
    due: Option<u64>,
}

impl Playing {
    fn due_at(&mut self, tick: u64) {
        self.due = Some(self.due.map_or(tick, |due| due.min(tick)));
    }
}

static PLAYING: Mutex<Playing> = Mutex::new(Playing { clips: Vec::new(), drawn: Vec::new(), due: None });

fn playing() -> std::sync::MutexGuard<'static, Playing> {
    PLAYING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The main window's next frame is about to be made: what plays in it will
/// say so again.
pub fn new_frame() {
    *playing() = Playing::default();
}

/// Shows what `draw` makes of each moment (in egui's time) in `texture`, for
/// as long as the main window's frame stays on screen: something small that
/// moves without the rest of the window having to.
pub fn keep_drawing(ctx: &egui::Context, mut texture: egui::TextureHandle, draw: impl Fn(f64) -> egui::ColorImage + Send + 'static) {
    let time = ctx.input(|i| i.time);
    texture.set(draw(time), egui::TextureOptions::NEAREST);
    let mut playing = playing();
    playing.drawn.push((texture, Box::new(draw)));
    playing.due_at(next_tick((time * 1000.0) as u64));
}

/// When something on screen needs its next picture, in egui's time.
pub fn next_picture() -> Option<f64> {
    playing().due.map(|ms| ms as f64 / 1000.0)
}

/// Shows everything that plays on screen as it is at this moment (in egui's
/// time), in the textures it has. Laying out the whole window again for it,
/// thirty times a second, was most of what RustCord did while a GIF or an
/// animated emoji was in view.
pub fn show_pictures(ctx: &egui::Context, time: f64) {
    let mut playing = playing();
    let t = (time * 1000.0) as u64;
    // (Not before it is due: a stream's picture came, say. However the times
    // were rounded, though, when it is due it is.)
    let Some(at) = playing.due.take_if(|due| *due <= t + 1) else { return };
    let t = t.max(at);
    let Playing { clips, drawn, due } = &mut *playing;
    for key in clips {
        let clip = LOADER.get().and_then(|l| l.clips.lock().ok()?.get_mut(key).and_then(State::play));
        let Some(clip) = clip else {
            // Let go meanwhile: the UI shows its still, then has it back.
            ctx.request_repaint();
            continue;
        };
        let (idx, next) = clip.at(t);
        crate::net_images::show_picture(key, idx, || clip.image(idx));
        *due = due.iter().copied().chain(next).min();
    }
    for (texture, draw) in drawn {
        texture.set(draw(t as f64 / 1000.0), egui::TextureOptions::NEAREST);
        *due = due.iter().copied().chain([next_tick(t)]).min();
    }
}

/// The shared clock's next tick, for something that never rests.
fn next_tick(t: u64) -> u64 {
    tick_at(t, t + TICK_MS)
}

/// The tick at which something due at `due` changes, now being `t`: a point
/// of a grid of [`TICK_MS`], so that everything that moves asks for the *same*
/// moments, and any number of them costs ≤ 30 redraws a second.
fn tick_at(t: u64, due: u64) -> u64 {
    let tick = due.div_ceil(TICK_MS) * TICK_MS;
    // Just drawn for something else: don't add an extra frame.
    if tick < t + TICK_MS / 3 { tick + TICK_MS } else { tick }
}

/// Whether RustCord can play video clips here: always on Windows, not yet on
/// macOS, and on Linux when GStreamer has what they take. That is found out
/// in the background the first time it matters (until then: yes).
pub fn clips_play() -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
        const ASKED: u8 = 1;
        const NO: u8 = 2;
        static ANSWER: AtomicU8 = AtomicU8::new(0);
        if ANSWER.compare_exchange(0, ASKED, Relaxed, Relaxed).is_ok() {
            let _ = std::thread::Builder::new().name("rustcord-decoders".into()).spawn(|| {
                if !has_decoders() {
                    log::info!("video: GStreamer can't play H.264 clips here (no Good plugins or no decoder); GIFs play as pictures");
                    ANSWER.store(NO, Relaxed);
                    if let Some(ctx) = CTX.get() {
                        ctx.request_repaint();
                    }
                }
            });
        }
        ANSWER.load(Relaxed) != NO
    }
    #[cfg(not(target_os = "linux"))]
    {
        cfg!(windows)
    }
}

/// GStreamer has the parts an H.264 clip takes: its MP4 reader (one of the
/// Good plugins) and a decoder (Libav's, OpenH264, the graphics card's).
#[cfg(target_os = "linux")]
pub fn has_decoders() -> bool {
    use gstreamer::{Caps, ElementFactory, ElementFactoryType, Rank};
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        if gst_init().is_err() || ElementFactory::find("qtdemux").is_none() {
            return false;
        }
        let h264 = Caps::new_empty_simple("video/x-h264");
        ElementFactory::factories_with_type(ElementFactoryType::DECODER, Rank::MARGINAL).iter().any(|f| f.can_sink_any_caps(&h264))
    })
}

/// The application's context as tests have it: the one [`frame_uri`] asks.
#[cfg(test)]
pub fn context_for_tests() -> egui::Context {
    install(&egui::Context::default());
    CTX.get().expect("just installed").clone()
}

/// The clip could not be decoded (a codec Windows doesn't have, a broken file).
pub fn failed(url: &str) -> bool {
    let Some(loader) = LOADER.get() else { return false };
    loader.clips.lock().is_ok_and(|c| matches!(c.get(clip_key(url).as_ref()), Some(State::Failed(_))))
}

/// [`current_frame`] with the app's context (for code without one at hand).
pub fn frame_uri(url: &str, playing: bool) -> Option<String> {
    current_frame(CTX.get()?, url, playing)
}

/// `x.mp4#vframe=3` → (`x.mp4`, 3).
pub fn split_frame_uri(uri: &str) -> Option<(&str, usize)> {
    let (base, n) = uri.rsplit_once(FRAME_TAG)?;
    Some((base, n.parse().ok()?))
}

/// URI of the frame of `url` to draw right now, once the clip is decoded
/// (None until then: show the still thumbnail). Starts the download and
/// decode on first call, and schedules the next redraw while playing.
pub fn current_frame(ctx: &egui::Context, url: &str, playing: bool) -> Option<String> {
    frame_of(ctx, url, playing, None)
}

/// [`current_frame`] for a clip on a clock of its own (a profile effect's
/// layer): the frame `at_ms` into it, going round again when `looped` and
/// staying on its last frame when not.
pub fn frame_at(ctx: &egui::Context, url: &str, at_ms: u64, looped: bool) -> Option<String> {
    frame_of(ctx, url, true, Some((at_ms, looped)))
}

fn frame_of(ctx: &egui::Context, url: &str, playing: bool, own_clock: Option<(u64, bool)>) -> Option<String> {
    let loader = LOADER.get()?;
    let key = clip_key(url);
    let url = key.as_ref();
    enum Look {
        Clip(Arc<Clip>, bool),
        Wait(Option<Duration>),
        Start,
    }
    // Look up, then let go of the lock before asking egui to load anything
    // (the load comes back into this loader and takes the lock itself).
    let look = {
        let mut clips = loader.clips.lock().ok()?;
        match clips.get_mut(url) {
            Some(State::Ready(c, played)) => {
                if playing {
                    *played = Instant::now();
                }
                Look::Clip(c.clone(), false)
            }
            Some(State::Released(c, decoding)) => Look::Clip(c.clone(), playing && !*decoding),
            // Not playing (the window isn't focused, animations are off, the
            // pointer isn't on it): the caller shows its still. Nothing is
            // downloaded or decoded for a clip until it is actually to play;
            // decoding every clip in view just to throw the frames away ten
            // seconds later was most of a channel's start-up memory.
            None | Some(State::Wanted(..)) if !playing => Look::Wait(None),
            // A clip on a clock of its own (a profile effect) plays when
            // asked: the card it is on was opened on purpose.
            None if own_clock.is_some() => Look::Start,
            None => {
                clips.insert(url.to_string(), State::Wanted(Instant::now(), ctx.cumulative_pass_nr()));
                Look::Wait(Some(SETTLE))
            }
            Some(State::Wanted(since, last)) => {
                let pass = ctx.cumulative_pass_nr();
                // (Out of view for a frame: the wait starts over.)
                if pass > *last + 1 {
                    *since = Instant::now();
                }
                *last = pass;
                match SETTLE.checked_sub(since.elapsed()) {
                    Some(left) if !left.is_zero() => Look::Wait(Some(left)),
                    _ => Look::Start,
                }
            }
            Some(State::Decoding | State::Failed(_)) => Look::Wait(None),
        }
    };
    // While this size is being decoded, another one of the same file shows.
    let meanwhile = || {
        let other = own_clock.is_none().then(|| loader.other_size(url)).flatten()?;
        frame_of(ctx, &other, playing, None)
    };
    let clip = match look {
        Look::Clip(c, redecode) => {
            // Its frames were released and it plays again: decode it again
            // (the still shows until then).
            if redecode {
                loader.redecode(ctx, url);
            }
            c
        }
        Look::Wait(again) => {
            if let Some(after) = again {
                ctx.request_repaint_after(after);
            }
            return meanwhile();
        }
        Look::Start => {
            // Asking for frame 0 fetches the file and starts decoding.
            let _ = ctx.try_load_image(&format!("{url}{FRAME_TAG}0"), SizeHint::default());
            return meanwhile();
        }
    };
    let total = *clip.ends_ms.last()?;
    if !playing || clip.len() < 2 || total == 0 {
        return Some(format!("{url}{FRAME_TAG}0"));
    }
    let t = (ctx.input(|i| i.time) * 1000.0) as u64;
    let (idx, tick) = match own_clock {
        // Played through: its last frame, and nothing more to wake for.
        Some((at, false)) if at >= total => return Some(format!("{url}{FRAME_TAG}{}", clip.len() - 1)),
        Some((at, _)) => clip.frame_at(at % total, t),
        None => clip.frame_at(t % total, t),
    };
    if own_clock.is_none() && CTX.get() == Some(ctx) {
        let mut playing = self::playing();
        if !playing.clips.iter().any(|c| c == url) {
            playing.clips.push(url.to_string());
        }
        playing.due_at(tick);
    } else {
        ctx.request_repaint_after(std::time::Duration::from_millis(tick - t));
    }
    Some(format!("{url}{FRAME_TAG}{idx}"))
}

/// Bytes of frames being decoded, on all decode threads (see [`InFlight`]).
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A clip's frames while it is decoded, counted with the clips kept: room is
/// made for them as they come (see [`KEEP_BYTES`]), not once the clip is
/// done. Made at the end, two big GIF picker clips decoding at once took
/// their 8 MB over the cap for a few hundred milliseconds. The clips let go
/// are the same, only sooner.
#[derive(Default)]
struct InFlight {
    bytes: usize,
}

/// How much a clip being decoded grows between looks for room.
const IN_FLIGHT_STEP: usize = 256 << 10;

impl InFlight {
    fn grew_to(&mut self, bytes: usize) {
        if bytes <= self.bytes {
            return;
        }
        IN_FLIGHT.fetch_add(bytes - self.bytes, std::sync::atomic::Ordering::Relaxed);
        let stepped = bytes / IN_FLIGHT_STEP != self.bytes / IN_FLIGHT_STEP;
        self.bytes = bytes;
        if stepped {
            release_idle();
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Release the frames of clips that haven't played for [`IDLE`], and of
/// those out of view the longest while more than [`KEEP_BYTES`] are kept
/// (called every few seconds by the texture cache's sweep, as each clip is
/// decoded, and as its frames come).
pub fn release_idle() {
    let Some(loader) = LOADER.get() else { return };
    let Ok(mut clips) = loader.clips.lock() else { return };
    // (Clips only glimpsed in passing, never started.)
    clips.retain(|_, s| !matches!(s, State::Wanted(since, _) if since.elapsed() >= IDLE));
    let mut kept = IN_FLIGHT.load(std::sync::atomic::Ordering::Relaxed);
    let mut playing = Vec::new();
    for (key, state) in clips.iter_mut() {
        let State::Ready(clip, played) = state else { continue };
        if clip.len() <= 1 {
            continue;
        }
        if played.elapsed() >= IDLE {
            *state = State::Released(Arc::new(clip.still()), false);
            continue;
        }
        kept += clip.byte_size();
        playing.push((*played, key.clone()));
    }
    let latest = playing.iter().map(|(t, _)| *t).max();
    let mut unseen: Vec<_> = playing.into_iter().filter(|(t, _)| latest.is_some_and(|l| l.duration_since(*t) >= UNSEEN)).collect();
    unseen.sort_unstable();
    for (_, key) in unseen {
        if kept <= KEEP_BYTES {
            break;
        }
        if let Some(state) = clips.get_mut(&key) {
            if let State::Ready(clip, _) = state {
                kept -= clip.byte_size();
                *state = State::Released(Arc::new(clip.still()), false);
            }
        }
    }
}

impl VideoLoader {
    /// The key of a clip that is decoded, of the same file as `key`'s but for
    /// another place on screen (see [`shown_key`]; the usual size counts too).
    fn other_size(&self, key: &str) -> Option<String> {
        let file = |key: &str| (!key.contains(THUMB_TAG) && !key.contains(EFFECT_TAG)).then(|| clip_source(key).to_string());
        let this = file(key)?;
        let clips = self.clips.lock().ok()?;
        clips.iter().find(|(k, s)| matches!(s, State::Ready(..)) && k.as_str() != key && k.starts_with(&this) && file(k).as_ref() == Some(&this)).map(|(k, _)| k.clone())
    }

    /// Decode a released clip again. Its file may have to come back from
    /// disk first: then this is simply tried again on the next frame.
    fn redecode(&self, ctx: &egui::Context, url: &str) {
        let Ok(BytesPoll::Ready { bytes, .. }) = ctx.try_load_bytes(clip_source(url)) else { return };
        let Ok(mut clips) = self.clips.lock() else { return };
        let Some(State::Released(_, decoding)) = clips.get_mut(url) else { return };
        if *decoding {
            return;
        }
        let bytes = crate::net_images::shared_bytes(bytes);
        *decoding = JOBS.get().and_then(|j| j.lock().ok()).is_some_and(|tx| tx.send((url.to_string(), bytes)).is_ok());
    }
}

impl ImageLoader for VideoLoader {
    fn id(&self) -> &str {
        egui::generate_loader_id!(VideoLoader)
    }

    fn load(&self, ctx: &egui::Context, uri: &str, _: SizeHint) -> ImageLoadResult {
        let Some((base, idx)) = split_frame_uri(uri) else { return Err(LoadError::NotSupported) };
        {
            let clips = self.clips.lock().map_err(|_| LoadError::Loading("poisoned".into()))?;
            match clips.get(base) {
                Some(State::Ready(c, _) | State::Released(c, _)) => {
                    return Ok(ImagePoll::Ready { image: c.image(idx) });
                }
                Some(State::Decoding) => return Ok(ImagePoll::Pending { size: None }),
                Some(State::Failed(e)) => return Err(LoadError::Loading(e.clone())),
                Some(State::Wanted(..)) | None => {}
            }
        }
        match ctx.try_load_bytes(clip_source(base)) {
            Ok(BytesPoll::Pending { .. }) => Ok(ImagePoll::Pending { size: None }),
            Ok(BytesPoll::Ready { bytes, .. }) => {
                let bytes = crate::net_images::shared_bytes(bytes);
                if let Ok(mut c) = self.clips.lock() {
                    c.insert(base.to_string(), State::Decoding);
                }
                log::debug!("anim: decoding {}", crate::net_images::log_url(base));
                let sent = JOBS.get().and_then(|j| j.lock().ok()).map(|tx| tx.send((base.to_string(), bytes)).is_ok()).unwrap_or(false);
                if !sent {
                    return Err(LoadError::Loading("animation decoder not running".into()));
                }
                Ok(ImagePoll::Pending { size: None })
            }
            Err(e) => Err(e),
        }
    }

    fn forget(&self, uri: &str) {
        let base = split_frame_uri(uri).map(|(b, _)| b).unwrap_or(uri);
        if let Ok(mut c) = self.clips.lock() {
            c.remove(clip_key(base).as_ref());
        }
    }

    fn forget_all(&self) {
        if let Ok(mut c) = self.clips.lock() {
            c.clear();
        }
    }

    fn byte_size(&self) -> usize {
        self.clips
            .lock()
            .map(|c| {
                c.values()
                    .map(|s| match s {
                        State::Ready(clip, _) | State::Released(clip, _) => clip.byte_size(),
                        _ => 0,
                    })
                    .sum()
            })
            .unwrap_or(0)
    }
}

/// MP4 → frames scaled to fit `limits` (see [`decode_limits`]), with their
/// timing (GIF clips).
#[cfg(windows)]
fn decode_mp4(bytes: &[u8], (max_w, max_h, max_frames): (usize, usize, usize)) -> Result<Clip, String> {
    let limit = max_frames * 3;
    // When the file says how many frames it has, only those the clip keeps
    // are scaled and stored (see `Collected`); else all, chosen at the end.
    let keep_every = mp4_frame_count(bytes).map_or(1, |n| n.min(limit).div_ceil(max_frames).max(1));
    let wanted = |seen: usize| seen.is_multiple_of(keep_every);
    let seen = std::cell::Cell::new(0usize);
    let (mut frames, mut times) = (Frames::default(), Vec::new());
    let mut stamps: Vec<i64> = Vec::new();
    let mut in_flight = InFlight::default();
    mp4_frames(bytes, &|frame| if wanted(seen.get()) { fit_within(frame, max_w, max_h) } else { ColorImage::default() }, &mut |ts, img| {
        if wanted(seen.get()) {
            frames.push(Packed::pack(&img));
            in_flight.grew_to(frames.byte_size());
            times.push(ts);
        }
        seen.set(seen.get() + 1);
        stamps.push(ts);
        stamps.len() < limit
    })?;
    clip_from_frames(frames, &times, &stamps, max_frames)
}

/// Decode an MP4 with Windows' own decoder (Media Foundation: every H.264
/// profile, B-frames, GPU-assisted), handing each frame (timestamp in 100 ns,
/// image made by `scale` from the decoder's) to `on_frame` until it returns
/// false.
#[cfg(windows)]
pub fn mp4_frames(bytes: &[u8], scale: &dyn Fn(&FrameRows) -> ColorImage, on_frame: &mut dyn FnMut(i64, ColorImage) -> bool) -> Result<(), String> {
    mp4_frames_ctl(MediaSrc::Bytes(bytes), scale, &mut || None, &mut |_| {}, on_frame)
}

/// Where a video comes from: bytes already in memory (short GIF clips), or
/// an address Media Foundation reads itself — an https URL (streamed, with
/// range requests for seeking) or a file path. A player uses the latter so
/// the file is never held in RustCord's memory.
#[derive(Clone, Copy)]
pub enum MediaSrc<'a> {
    Bytes(&'a [u8]),
    Url(&'a str),
}

/// The audio track Discord plays (#71). Chromium plays the first audio track
/// an MP4 marks enabled (tkhd), else the first one. RustCord asked Media
/// Foundation for its first audio stream, but Media Foundation ignores that
/// flag and lists an MP4's tracks last first, so that was the file's last
/// audio track (in a clip with mic, game and system sound on separate tracks,
/// often the mic). A file with several audio tracks is read for the right one.
#[cfg(windows)]
unsafe fn audio_stream_to_play(reader: &windows::Win32::Media::MediaFoundation::IMFSourceReader, src: MediaSrc) -> u32 {
    use windows::Win32::Media::MediaFoundation::*;
    let first = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let is_audio = |i: u32| reader.GetNativeMediaType(i, 0).and_then(|t| t.GetGUID(&MF_MT_MAJOR_TYPE)).is_ok_and(|g| g == MFMediaType_Audio);
    let streams = (0..64u32).take_while(|&i| reader.GetStreamSelection(i).is_ok()).count();
    if (0..streams as u32).filter(|&i| is_audio(i)).count() < 2 {
        return first;
    }
    let target = match src {
        MediaSrc::Bytes(b) => enabled_audio_track(&mut |at, len| Some(b.get(at as usize..)?.iter().take(len).copied().collect())),
        MediaSrc::Url(u) if u.starts_with("https://") || u.starts_with("http://") => enabled_audio_track_at(u),
        // A downloaded copy on disk.
        MediaSrc::Url(path) => std::fs::File::open(path).ok().and_then(|mut f| {
            use std::io::{Read, Seek};
            enabled_audio_track(&mut |at, len| {
                f.seek(std::io::SeekFrom::Start(at)).ok()?;
                let mut buf = Vec::new();
                (&mut f).take(len as u64).read_to_end(&mut buf).ok()?;
                Some(buf)
            })
        }),
    };
    let Some((pos, traks, rate)) = target else { return first };
    // Last first; only when the counts and the track's rate agree with that.
    let ix = (traks - 1 - pos) as u32;
    let same = traks == streams
        && is_audio(ix)
        && reader.GetNativeMediaType(ix, 0).and_then(|t| t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)).is_ok_and(|r| r == rate);
    if same {
        ix
    } else {
        first
    }
}

/// [`enabled_audio_track`] of a video on the web, read with range requests
/// (only its box headers and `moov`). A server that won't serve ranges gives up.
#[cfg(windows)]
fn enabled_audio_track_at(url: &str) -> Option<(usize, usize, u32)> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let client = discord::trust::client().timeout(std::time::Duration::from_secs(10)).build().ok()?;
    enabled_audio_track(&mut |at, len| {
        rt.block_on(async {
            let range = format!("bytes={at}-{}", at + len.max(1) as u64 - 1);
            let r = client.get(url).header(reqwest::header::RANGE, range).send().await.ok()?;
            (r.status() == reqwest::StatusCode::PARTIAL_CONTENT).then_some(())?;
            r.bytes().await.ok().map(|b| b.to_vec())
        })
    })
}

/// The audio track Chromium plays in an MP4/MOV (the first one its `tkhd`
/// marks enabled, else the first), as (its place among all the tracks, the
/// number of tracks, its sample rate). Some only for a file with several
/// audio tracks. `read(at, len)` gives up to `len` bytes of the file.
#[cfg(windows)]
fn enabled_audio_track(read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<(usize, usize, u32)> {
    // Find `moov` among the top-level boxes (it can come after `mdat`); real
    // files have a handful, so a file of thousands of tiny ones isn't walked.
    let mut at = 0u64;
    let mut moov = None;
    for _ in 0..64 {
        let h = read(at, 16)?;
        let size = u32::from_be_bytes(h.get(0..4)?.try_into().ok()?) as u64;
        let (size, head) = if size == 1 { (u64::from_be_bytes(h.get(8..16)?.try_into().ok()?), 16) } else { (size, 8) };
        if size < head {
            return None; // 0 ("to the end") or broken: no moov after it
        }
        if h.get(4..8)? == b"moov" {
            if size > 64 << 20 {
                return None;
            }
            moov = Some(read(at + head, (size - head) as usize)?);
            break;
        }
        at = at.checked_add(size)?;
    }
    let moov = moov?;
    // Each audio track's (enabled, place among all tracks, sample rate).
    let traks: Vec<&[u8]> = mp4_boxes(&moov).filter(|(t, _)| t == b"trak").map(|(_, b)| b).collect();
    let child = |name: &[u8; 4], of: &[u8]| mp4_boxes(of).find(|(t, _)| t == name).map(|(_, b)| b.to_vec());
    let mut audio = Vec::new();
    for (pos, trak) in traks.iter().enumerate() {
        let Some(mdia) = child(b"mdia", trak) else { continue };
        if !child(b"hdlr", &mdia).is_some_and(|h| h.get(8..12) == Some(&b"soun"[..])) {
            continue;
        }
        // mdhd: version, flags, two times (32 or 64 bits), then the timescale: the sample rate.
        let Some(mdhd) = child(b"mdhd", &mdia) else { continue };
        let at = if mdhd.first() == Some(&1) { 20 } else { 12 };
        let Some(rate) = mdhd.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes) else { continue };
        // tkhd: version, then 24 bits of flags; bit 0 is "enabled".
        let enabled = child(b"tkhd", trak).and_then(|t| t.get(3).copied()).is_some_and(|f| f & 1 != 0);
        audio.push((enabled, pos, rate));
    }
    if audio.len() < 2 {
        return None;
    }
    audio.iter().find(|(enabled, ..)| *enabled).or(audio.first()).map(|&(_, pos, rate)| (pos, traks.len(), rate))
}

/// The boxes directly inside `data`: (type, contents).
#[cfg(windows)]
fn mp4_boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let h = data.get(at..at.checked_add(8)?)?;
        let size = u32::from_be_bytes(h[0..4].try_into().ok()?) as usize;
        let (size, head) = match size {
            1 => (usize::try_from(u64::from_be_bytes(data.get(at + 8..at + 16)?.try_into().ok()?)).ok()?, 16),
            0 => (data.len() - at, 8),
            s => (s, 8),
        };
        let body = data.get(at + head..at.checked_add(size)?)?;
        let kind = h[4..8].try_into().ok()?;
        at += size.max(head);
        Some((kind, body))
    })
}

/// A reader for `src`; bytes are read through `loan` (see [`Loan`]).
#[cfg(windows)]
unsafe fn open_reader(src: MediaSrc, loan: &Option<Loan>, attrs: Option<&windows::Win32::Media::MediaFoundation::IMFAttributes>) -> Result<windows::Win32::Media::MediaFoundation::IMFSourceReader, String> {
    use windows::Win32::Media::MediaFoundation::*;
    let e = |e: windows::core::Error| e.message().to_string();
    match (src, loan) {
        (MediaSrc::Bytes(_), Some(loan)) => {
            let bs = MFCreateMFByteStreamOnStream(&loan.stream()).map_err(e)?;
            MFCreateSourceReaderFromByteStream(&bs, attrs).map_err(e)
        }
        (MediaSrc::Url(url), _) => MFCreateSourceReaderFromURL(&windows::core::HSTRING::from(url), attrs).map_err(e),
        (MediaSrc::Bytes(_), None) => Err("no stream for the video".into()),
    }
}

/// A video's bytes lent to Media Foundation, as a stream, for one decode:
/// read where they are. (`SHCreateMemStream` copied the whole file first,
/// for each decoder at work: a quest's video of tens of MB was in memory
/// twice.) Dropping the loan takes them back: whatever Media Foundation
/// may still hold then reads nothing.
#[cfg(windows)]
struct Loan(Arc<std::sync::RwLock<Option<Lent>>>);

/// Where lent bytes are, and how many.
#[cfg(windows)]
#[derive(Clone, Copy)]
struct Lent(*const u8, usize);

// SAFETY: lent bytes are only read, and only while the loan lasts.
#[cfg(windows)]
unsafe impl Send for Lent {}
#[cfg(windows)]
unsafe impl Sync for Lent {}

#[cfg(windows)]
impl Loan {
    /// A loan of `src`'s bytes (none for an address).
    ///
    /// # Safety
    /// The loan must be dropped (not forgotten) before the bytes go.
    unsafe fn of(src: MediaSrc) -> Option<Loan> {
        match src {
            MediaSrc::Bytes(b) => Some(Loan(Arc::new(std::sync::RwLock::new(Some(Lent(b.as_ptr(), b.len())))))),
            MediaSrc::Url(_) => None,
        }
    }

    fn stream(&self) -> windows::Win32::System::Com::IStream {
        LentStream { lent: self.0.clone(), at: Default::default() }.into()
    }
}

#[cfg(windows)]
impl Drop for Loan {
    fn drop(&mut self) {
        *self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// A [`Loan`] read as a COM stream (only reading and seeking).
#[cfg(windows)]
#[windows::core::implement(windows::Win32::System::Com::IStream)]
struct LentStream {
    lent: Arc<std::sync::RwLock<Option<Lent>>>,
    at: std::sync::atomic::AtomicU64,
}

#[cfg(windows)]
impl LentStream {
    /// The lent bytes while the loan lasts (held for the lock's life).
    fn lent(&self) -> windows::core::Result<(std::sync::RwLockReadGuard<'_, Option<Lent>>, Lent)> {
        let guard = self.lent.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let lent = (*guard).ok_or(windows::Win32::Foundation::STG_E_REVERTED)?;
        Ok((guard, lent))
    }
}

#[cfg(windows)]
impl windows::Win32::System::Com::ISequentialStream_Impl for LentStream_Impl {
    fn Read(&self, pv: *mut std::ffi::c_void, cb: u32, pcbread: *mut u32) -> windows::core::HRESULT {
        use std::sync::atomic::Ordering::Relaxed;
        let (_guard, Lent(bytes, len)) = match self.lent() {
            Ok(l) => l,
            Err(e) => return e.code(),
        };
        let at = (self.at.load(Relaxed) as usize).min(len);
        let n = (cb as usize).min(len - at);
        // SAFETY: the bytes are alive while the loan is (`_guard`), and the
        // caller's buffer has room for `cb` of them.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.add(at), pv.cast::<u8>(), n);
            if !pcbread.is_null() {
                *pcbread = n as u32;
            }
        }
        self.at.store((at + n) as u64, Relaxed);
        if n == cb as usize { windows::Win32::Foundation::S_OK } else { windows::Win32::Foundation::S_FALSE }
    }

    fn Write(&self, _: *const std::ffi::c_void, _: u32, _: *mut u32) -> windows::core::HRESULT {
        windows::Win32::Foundation::STG_E_ACCESSDENIED
    }
}

#[cfg(windows)]
impl windows::Win32::System::Com::IStream_Impl for LentStream_Impl {
    fn Seek(&self, by: i64, from: windows::Win32::System::Com::STREAM_SEEK, to: *mut u64) -> windows::core::Result<()> {
        use windows::Win32::System::Com::{STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET};
        use std::sync::atomic::Ordering::Relaxed;
        let (_guard, Lent(_, len)) = self.lent()?;
        let from = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.at.load(Relaxed) as i64,
            STREAM_SEEK_END => len as i64,
            _ => return Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into()),
        };
        let at = from.checked_add(by).filter(|&at| at >= 0).ok_or(windows::Win32::Foundation::STG_E_INVALIDFUNCTION)?;
        self.at.store(at as u64, Relaxed);
        if !to.is_null() {
            // SAFETY: the caller's place for the new position.
            unsafe { *to = at as u64 };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Option<&windows::Win32::System::Com::IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn Commit(&self, _: &windows::Win32::System::Com::STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &windows::Win32::System::Com::LOCKTYPE) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut windows::Win32::System::Com::STATSTG, _: &windows::Win32::System::Com::STATFLAG) -> windows::core::Result<()> {
        let (_guard, Lent(_, len)) = self.lent()?;
        if stat.is_null() {
            return Err(windows::Win32::Foundation::E_POINTER.into());
        }
        let s = windows::Win32::System::Com::STATSTG { r#type: windows::Win32::System::Com::STGTY_STREAM.0 as u32, cbSize: len as u64, ..Default::default() };
        // SAFETY: the caller's place for the description (no name: null).
        unsafe { *stat = s };
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<windows::Win32::System::Com::IStream> {
        let at = self.at.load(std::sync::atomic::Ordering::Relaxed);
        Ok(LentStream { lent: self.lent.clone(), at: at.into() }.into())
    }
}

/// Windows' video decoder starts a worker thread for every processor, each
/// with frame buffers of its own: an 80-frame clip took 12.5 MB of Windows'
/// heap, 6.6 MB with one thread, decoded in about the same time (a GIF
/// picker decodes several at once, from videos up to 640x640). Clips up to
/// 720p get one thread; bigger ones keep the decoder's own choice, and so
/// does a video you play (one at a time, and it has to keep up with its
/// sound: 720p at 60 fps can be too much for one thread). Called once the
/// reader has its decoder (after `SetCurrentMediaType`), before the
/// first frame.
#[cfg(windows)]
unsafe fn limit_decoder_threads(reader: &windows::Win32::Media::MediaFoundation::IMFSourceReader, stream: u32, (w, h): (usize, usize)) {
    use windows::core::Interface;
    use windows::Win32::Media::MediaFoundation::*;
    if w * h > 1280 * 720 {
        return;
    }
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else { return };
    for i in 0..4 {
        let mut category = windows::core::GUID::zeroed();
        let mut transform: Option<IMFTransform> = None;
        if ex.GetTransformForStream(stream, i, Some(&mut category), &mut transform).is_err() {
            return;
        }
        if category == MFT_CATEGORY_VIDEO_DECODER {
            if let Some(api) = transform.and_then(|t| t.cast::<ICodecAPI>().ok()) {
                // (A signed number: the decoder refuses an unsigned one.)
                let _ = api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &windows::core::VARIANT::from(1i32));
            }
            return;
        }
    }
}

/// How a video's YUV colours become RGB (in 1/256ths), as Windows' own
/// converter does it: the colour matrix of the video's standard, for its
/// brightness range.
#[cfg(windows)]
struct YuvToRgb {
    /// Brightness: its scale and black level.
    y: i32,
    black: i32,
    /// V into red, U and V out of green, U into blue.
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
    /// The pixels are Windows' converter's own, to the last bit: BT.601
    /// and BT.709 in studio range, what Discord's clips and phone and
    /// screen recordings come in (checked on 30 GIF picker clips and
    /// 1080p recordings). Other colours go through Windows' converter.
    exact: bool,
}

#[cfg(windows)]
impl YuvToRgb {
    /// `matrix` as Media Foundation numbers it (1: BT.709, 2: BT.601,
    /// 3: SMPTE 240M, 4-5: BT.2020; 0: not said, which is BT.601 for
    /// standard definition and BT.709 above it), for a `size` video.
    fn new(matrix: u32, full_range: bool, [w, h]: [usize; 2]) -> Self {
        let bt709 = matches!(matrix, 1 | 3) || (matrix == 0 && (w > 1024 || h > 576));
        let bt2020 = matches!(matrix, 4 | 5);
        // (Studio range: brightness 16-235 and colour 16-240 widened to 0-255.)
        let [rv, gu, gv, bu] = match (bt709, bt2020, full_range) {
            (true, _, false) => [459, 55, 136, 541],
            (true, _, true) => [403, 48, 120, 475],
            (_, true, false) => [430, 48, 167, 548],
            (_, true, true) => [377, 42, 146, 482],
            (_, _, false) => [409, 100, 208, 516],
            (_, _, true) => [359, 88, 183, 454],
        };
        let (y, black) = if full_range { (256, 0) } else { (298, 16) };
        Self { y, black, rv, gu, gv, bu, exact: matrix <= 2 && !full_range }
    }

    /// The same, for the renderer.
    fn colors(&self) -> VideoColors {
        let part = |n: i32| n as f32 / 256.0;
        VideoColors { black: self.black as f32 / 255.0, light: part(self.y), red: part(self.rv), green: [part(self.gu), part(self.gv)], blue: part(self.bu) }
    }

    /// A row as RGBA: `luma` its brightness (one a pixel), `chroma` its
    /// colour as U, V pairs for every two pixels, starting at the pair of
    /// its first pixel, which is the second of its pair when `odd`.
    fn row(&self, luma: &[u8], chroma: &[u8], odd: usize, out: &mut [u8]) {
        let one = |l: &[u8], pair: &[u8; 2], out: &mut [u8]| {
            if let (Some(&l), Some(out)) = (l.first(), out.get_mut(..4)) {
                out.copy_from_slice(&self.pair([l; 2], *pair)[..4]);
            }
        };
        let mut chroma = chroma.as_chunks::<2>().0;
        let (mut luma, mut out) = (luma, out);
        if odd == 1 && !luma.is_empty() && out.len() >= 4 {
            let Some((first, rest)) = chroma.split_first() else { return };
            one(luma, first, out);
            (luma, chroma, out) = (&luma[1..], rest, &mut out[4..]);
        }
        let (pairs, last) = luma.as_chunks::<2>();
        // The same loop, compiled for what nearly every PC has: 15 times
        // faster, and most of the work of showing a GIF.
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: this CPU has AVX2.
            unsafe { self.pairs_avx2(pairs, chroma, out) };
        } else {
            self.pairs(pairs, chroma, out);
        }
        #[cfg(not(target_arch = "x86_64"))]
        self.pairs(pairs, chroma, out);
        if let (Some(pair), Some(out)) = (chroma.get(pairs.len()), out.get_mut(pairs.len() * 8..)) {
            one(last, pair, out);
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    fn pairs_avx2(&self, luma: &[[u8; 2]], chroma: &[[u8; 2]], out: &mut [u8]) {
        self.pairs(luma, chroma, out);
    }

    #[inline(always)]
    fn pairs(&self, luma: &[[u8; 2]], chroma: &[[u8; 2]], out: &mut [u8]) {
        for ((luma, chroma), out) in luma.iter().zip(chroma).zip(out.as_chunks_mut::<8>().0) {
            *out = self.pair(*luma, *chroma);
        }
    }

    /// Two pixels, which share a colour.
    #[inline(always)]
    fn pair(&self, luma: [u8; 2], [u, v]: [u8; 2]) -> [u8; 8] {
        let (d, e) = (u as i32 - 128, v as i32 - 128);
        let (red, green, blue) = (self.rv * e, -self.gu * d - self.gv * e, self.bu * d);
        let [a, b] = luma.map(|l| self.y * (l as i32 - self.black));
        let px8 = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
        [px8(a + red), px8(a + green), px8(a + blue), 255, px8(b + red), px8(b + green), px8(b + blue), 255]
    }
}

/// An MP4's first frame, made by `scale` (a GIF tile's still). The decoder is
/// asked for low latency: it hands each frame over as soon as it is decoded
/// instead of holding some back to put them in showing order, and so sets up
/// fewer pictures (4.4 MB on average for GIF picker clips, 6.8 MB without).
/// A clip starts at a key frame, which is also the first frame shown, so the
/// picture is the same.
#[cfg(windows)]
pub fn mp4_first_frame(bytes: &[u8], scale: &dyn Fn(&FrameRows) -> ColorImage) -> Result<Option<ColorImage>, String> {
    let mut first = None;
    read_frames(MediaSrc::Bytes(bytes), Decoder::LowLatency, None, scale, &mut || None, &mut |_| {}, &mut |_, img| {
        first = Some(img);
        false
    })?;
    Ok(first)
}

/// [`mp4_frames`] for a player: `seek` is asked before every frame for a
/// position to jump to (100 ns; decoding resumes at the key frame before it),
/// and `on_duration` is told the clip's length once, when it is known.
#[cfg(windows)]
pub fn mp4_frames_ctl<Picture>(
    src: MediaSrc,
    scale: &dyn Fn(&FrameRows) -> Picture,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_duration: &mut dyn FnMut(i64),
    on_frame: &mut dyn FnMut(i64, Picture) -> bool,
) -> Result<(), String> {
    // (Not for clips: setting it up takes longer than decoding them.)
    if matches!(src, MediaSrc::Bytes(_)) || !voice::video_hardware_acceleration() {
        return read_frames(src, Decoder::Processor, None, scale, seek, on_duration, on_frame);
    }
    let at = std::cell::Cell::new(None);
    let mut sought = || {
        let to = seek();
        at.set(to.or(at.get()));
        to
    };
    let result = read_frames(src, Decoder::GraphicsCard, None, scale, &mut sought, on_duration, &mut |ts, img| {
        at.set(Some(ts));
        on_frame(ts, img)
    });
    let Err(e) = result else { return Ok(()) };
    // On from there without it.
    log::info!("video: the graphics card doesn't decode it ({e})");
    read_frames(src, Decoder::Processor, at.take(), scale, seek, on_duration, on_frame)
}

/// Starts the error of a video this PC has no decoder for; its format's name follows.
pub const NO_DECODER: &str = "no decoder for ";

/// `error` from the reader when it was asked for pictures: [`NO_DECODER`] and
/// the video's format, or Windows' own words.
#[cfg(windows)]
unsafe fn why_no_pictures(reader: &windows::Win32::Media::MediaFoundation::IMFSourceReader, stream: u32, error: windows::core::Error) -> String {
    use windows::Win32::Media::MediaFoundation::{MF_E_TOPO_CODEC_NOT_FOUND, MF_MT_SUBTYPE};
    if error.code() != MF_E_TOPO_CODEC_NOT_FOUND {
        return error.message().to_string();
    }
    let format = reader.GetNativeMediaType(stream, 0).and_then(|t| t.GetGUID(&MF_MT_SUBTYPE)).map_or(0, |id| id.data1);
    format!("{NO_DECODER}{}", format_name(format.to_le_bytes()))
}

/// [`FrameRows::turns`] of the pictures `reader` gives: Windows reads it from
/// the file, and leaves the turning to whoever shows them.
#[cfg(windows)]
unsafe fn quarter_turns(reader: &windows::Win32::Media::MediaFoundation::IMFSourceReader, stream: u32) -> u8 {
    use windows::Win32::Media::MediaFoundation::MF_MT_VIDEO_ROTATION;
    let degrees = reader.GetCurrentMediaType(stream).and_then(|t| t.GetUINT32(&MF_MT_VIDEO_ROTATION));
    degrees.map_or(0, |degrees| (degrees / 90 % 4) as u8)
}

/// The name of the video format with this four-letter code.
#[cfg(windows)]
fn format_name(code: [u8; 4]) -> String {
    match &code.map(|c| c.to_ascii_uppercase()) {
        b"HEVC" | b"HVC1" | b"HEV1" | b"H265" => "HEVC (H.265)".into(),
        b"AV01" => "AV1".into(),
        b"VP90" | b"VP09" => "VP9".into(),
        b"VP80" => "VP8".into(),
        code if code.iter().all(u8::is_ascii_alphanumeric) => String::from_utf8_lossy(code).into(),
        _ => "?".into(),
    }
}

/// What decodes a video.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq)]
enum Decoder {
    /// Windows' own decoder, on this PC's processor.
    Processor,
    /// The same in low-latency mode: frames come out in the order they are
    /// decoded, which is only the showing order up to the first B-frame.
    LowLatency,
    /// Windows' decoder with the graphics card doing the work: the very same
    /// pictures for a tenth of the processor time (1080p at 60 fps: 6% of a
    /// core instead of 61%).
    GraphicsCard,
}

/// Has a reader made with `attrs` decode on the graphics card.
#[cfg(windows)]
unsafe fn decode_on_graphics_card(attrs: &windows::Win32::Media::MediaFoundation::IMFAttributes) -> windows::core::Result<()> {
    use windows::core::Interface;
    use windows::Win32::Foundation::{E_POINTER, HMODULE};
    use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*};
    use windows::Win32::Media::MediaFoundation::*;
    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
    let mut device: Option<ID3D11Device> = None;
    D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None)?;
    let device = device.ok_or(E_POINTER)?;
    // (Media Foundation's threads and the one reading use it at once.)
    let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
    let (mut token, mut manager) = (0, None);
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager: IMFDXGIDeviceManager = manager.ok_or(E_POINTER)?;
    manager.ResetDevice(&device, token)?;
    attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
    // (`MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING` doesn't go with it.)
    attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
}

/// [`mp4_frames_ctl`] with this `decoder`, and with the frame at `from` as the
/// first one, unless `seek` wants another right away.
#[cfg(windows)]
fn read_frames<Picture>(
    src: MediaSrc,
    decoder: Decoder,
    mut from: Option<i64>,
    scale: &dyn Fn(&FrameRows) -> Picture,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_duration: &mut dyn FnMut(i64),
    on_frame: &mut dyn FnMut(i64, Picture) -> bool,
) -> Result<(), String> {
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let e = |e: windows::core::Error| e.message().to_string();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(e)?;
        // (Taken back at the end, after Media Foundation has shut down.)
        let loan = Loan::of(src);
        let result = (|| -> Result<(), String> {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2).map_err(e)?;
            let attrs = attrs.ok_or("no attributes")?;
            if decoder == Decoder::GraphicsCard {
                decode_on_graphics_card(&attrs).map_err(e)?;
            } else {
                // Let the reader convert whatever the decoder outputs to RGB32
                // (when that is what is asked for, below).
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).map_err(e)?;
            }
            if decoder == Decoder::LowLatency {
                attrs.SetUINT32(&MF_LOW_LATENCY, 1).map_err(e)?;
            }
            let reader = open_reader(src, &loan, Some(&attrs))?;
            let stream_ix = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            // Only pictures here: the sound has its own reader.
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            let _ = reader.SetStreamSelection(stream_ix, true);
            let want = MFCreateMediaType().map_err(e)?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e)?;
            let ask = |subtype: &windows::core::GUID| want.SetGUID(&MF_MT_SUBTYPE, subtype).and_then(|_| reader.SetCurrentMediaType(stream_ix, None, &want));
            // Frame layout: (width, height, stride, visible x, y, w, h, and
            // for NV12 its colours). The decoder may change it after the
            // first frame (it learns the real, padded size), so it's re-read
            // whenever the reader says so.
            type Layout = (usize, usize, i32, usize, usize, usize, usize, Option<YuvToRgb>);
            let format = |reader: &IMFSourceReader, nv12: bool| -> Result<Layout, String> {
                let got = reader.GetCurrentMediaType(stream_ix).map_err(e)?;
                let size = got.GetUINT64(&MF_MT_FRAME_SIZE).map_err(e)?;
                let (w, h) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
                if w == 0 || h == 0 {
                    return Err("video has no size".into());
                }
                // Negative stride: rows are stored bottom-up.
                let stride = got.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or((w * if nv12 { 1 } else { 4 }) as i32);
                let yuv = nv12.then(|| {
                    let matrix = got.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0);
                    let full = got.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
                    YuvToRgb::new(matrix, full, [w, h])
                });
                // Decoders pad frames (e.g. to multiples of 16); the visible part
                // is the "minimum display aperture": {x, y, width, height}.
                let mut blob = [0u8; 16];
                let (ax, ay, aw, ah) = match got.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, None) {
                    Ok(()) => {
                        let ox = i16::from_le_bytes([blob[2], blob[3]]).max(0) as usize;
                        let oy = i16::from_le_bytes([blob[6], blob[7]]).max(0) as usize;
                        let cw = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]).max(0) as usize;
                        let ch = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]).max(0) as usize;
                        if cw > 0 && ch > 0 && ox + cw <= w && oy + ch <= h {
                            (ox, oy, cw, ch)
                        } else {
                            (0, 0, w, h)
                        }
                    }
                    Err(_) => (0, 0, w, h),
                };
                Ok((w, h, stride, ax, ay, aw, ah, yuv))
            };
            // The decoder's own pictures (NV12), turned into RGB a row at a time
            // as they are read; else RGB32 from the reader's converter, which
            // keeps a full-size RGB copy of each frame in flight (1.6 MB for a
            // 640x640 clip) and takes longer.
            let nv12 = ask(&MFVideoFormat_NV12).is_ok();
            let mut layout = format(&reader, nv12)?;
            if layout.7.as_ref().is_some_and(|m| !m.exact) || !nv12 {
                if decoder == Decoder::GraphicsCard {
                    // (Its converter's colours needn't be Windows' own.)
                    return Err("colours only Windows' converter has right".into());
                }
                ask(&MFVideoFormat_RGB32).map_err(|error| why_no_pictures(&reader, stream_ix, error))?;
                layout = format(&reader, false)?;
            }
            // (Should the colours change on the way, they are converted
            // all the same: by the standard's numbers.)
            let nv12 = layout.7.is_some();
            let (mut w, mut h, mut stride, mut ax, mut ay, mut aw, mut ah, mut yuv) = layout;
            let turns = quarter_turns(&reader, stream_ix);
            if matches!(src, MediaSrc::Bytes(_)) {
                limit_decoder_threads(&reader, stream_ix, (w, h));
            }
            if let Ok(pv) = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) {
                if let Ok(d) = u64::try_from(&pv) {
                    on_duration(d as i64);
                }
            }

            let go_to = |pos: i64| {
                let at = windows::core::PROPVARIANT::from(pos.max(0));
                reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &at).map_err(e)
            };
            if let Some(pos) = from {
                go_to(pos)?;
            }
            loop {
                if let Some(pos) = seek() {
                    from = None;
                    go_to(pos)?;
                }
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(stream_ix, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).map_err(e)?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    (w, h, stride, ax, ay, aw, ah, yuv) = format(&reader, nv12)?;
                }
                let Some(sample) = sample else { continue };
                // (It starts at the key frame before.)
                if from.is_some_and(|from| ts < from) {
                    continue;
                }
                from = None;
                // The decoder's own buffer keeps its 2-D layout (a contiguous
                // copy doesn't); fall back to the copy only if needed.
                let buf = match sample.GetBufferByIndex(0) {
                    Ok(b) => b,
                    Err(_) => sample.ConvertToContiguousBuffer().map_err(e)?,
                };
                // The decoder's own numbers can go to the renderer as they
                // are, if the visible part starts and ends with a whole pair.
                let colors = yuv.as_ref().map(YuvToRgb::colors).filter(|_| [ax, ay, aw, ah].iter().all(|n| n % 2 == 0));
                // Where its row `y` is, brightness first (see `Nv12`).
                let nv12_line = |y: usize| if y < ah { ay + y } else { h + ay / 2 + (y - ah) };
                // BGRX → RustCord's RGBA, a row at a time as `scale` reads it.
                let put_row = |src: &[u8], out: &mut [u8]| {
                    for (s, d) in src.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                        *d = [s[2], s[1], s[0], 255];
                    }
                };
                // The real row pitch comes from the 2-D buffer; padded rows are
                // why a wrong guess shows up as diagonal stripes.
                let img = if let Ok(b2) = windows::core::Interface::cast::<IMF2DBuffer>(&buf) {
                    let mut scan0 = std::ptr::null_mut::<u8>();
                    let mut pitch = 0i32;
                    // (Only to be read: the graphics card needn't have it back.)
                    match windows::core::Interface::cast::<IMF2DBuffer2>(&buf) {
                        Ok(b2) => b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut std::ptr::null_mut(), &mut 0),
                        Err(_) => b2.Lock2D(&mut scan0, &mut pitch),
                    }
                    .map_err(e)?;
                    // Row `y` from the top, `len` bytes: `pitch` bytes on from
                    // the one above (negative: stored bottom-up).
                    let line = |y: usize, len: usize| std::slice::from_raw_parts(scan0.offset(y as isize * pitch as isize), len);
                    let row = |y: usize, out: &mut [u8]| match &yuv {
                        // NV12: the brightness rows, then a row of colour
                        // pairs for every two.
                        Some(m) => m.row(&line(ay + y, w)[ax..ax + aw], &line(h + (ay + y) / 2, w)[ax & !1..], ax & 1, out),
                        None => put_row(&line(ay + y, w * 4)[ax * 4..(ax + aw) * 4], out),
                    };
                    let own = |y: usize, out: &mut [u8]| out.copy_from_slice(&line(nv12_line(y), w)[ax..ax + aw]);
                    // (Locked until `scale` is done.)
                    let img = scale(&FrameRows { size: [aw, ah], turns, at: ts, row: &row, nv12: colors.map(|colors| Nv12 { colors, row: &own }) });
                    let _ = b2.Unlock2D();
                    img
                } else {
                    let mut ptr = std::ptr::null_mut::<u8>();
                    let mut len = 0u32;
                    buf.Lock(&mut ptr, None, Some(&mut len)).map_err(e)?;
                    let data = std::slice::from_raw_parts(ptr, len as usize);
                    // Pitch: the media type's stride, else from the buffer size.
                    let bytes = if yuv.is_some() { 1 } else { 4 };
                    let pitch = if stride.unsigned_abs() as usize >= w * bytes {
                        stride.unsigned_abs() as usize
                    } else if yuv.is_some() {
                        (len as usize * 2 / (3 * h)).max(w)
                    } else {
                        (len as usize / h).max(w * 4)
                    };
                    let line = |y: usize, len: usize| data.get(y * pitch..).map(|r| &r[..len.min(r.len())]).unwrap_or_default();
                    let row = |y: usize, out: &mut [u8]| {
                        let sy = ay + y;
                        match &yuv {
                            Some(m) => {
                                let (luma, chroma) = (line(sy, w), line(h + sy / 2, w));
                                if luma.len() == w && chroma.len() == w {
                                    m.row(&luma[ax..ax + aw], &chroma[ax & !1..], ax & 1, out);
                                }
                            }
                            None => put_row(line(if stride < 0 { h - 1 - sy } else { sy }, (ax + aw) * 4).get(ax * 4..).unwrap_or_default(), out),
                        }
                    };
                    let own = |y: usize, out: &mut [u8]| out.copy_from_slice(&line(nv12_line(y), w)[ax..ax + aw]);
                    // (Not for one that has less than it should.)
                    let colors = colors.filter(|_| line(nv12_line(ah / 2 * 3 - 1), w).len() == w);
                    let img = scale(&FrameRows { size: [aw, ah], turns, at: ts, row: &row, nv12: colors.map(|colors| Nv12 { colors, row: &own }) });
                    let _ = buf.Unlock();
                    img
                };
                if !on_frame(ts, img) {
                    break;
                }
            }
            Ok(())
        })();
        let _ = MFShutdown();
        drop(loan);
        crate::diagnostics::compact_system_heap();
        result
    }
}

/// A video's sound, decoded by Media Foundation (every AAC flavour, MP3,
/// AC-3…) as it is needed: `on_format` gets (channels, sample rate) once,
/// before the first block, then `on_chunk` each block of interleaved samples, with the time it
/// starts at (100 ns), until it returns false. `seek` is asked before
/// every block for a position to jump to (100 ns); at the end it is polled
/// until it gives one (a replay) or `on_chunk` (called with an empty block)
/// says stop. `Ok(false)`: no audio track.
#[cfg(windows)]
pub fn mp4_audio_stream(
    src: MediaSrc,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_format: &mut dyn FnMut(u16, u32),
    on_chunk: &mut dyn FnMut(i64, Vec<f32>) -> bool,
) -> Result<bool, String> {
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let e = |e: windows::core::Error| e.message().to_string();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(e)?;
        let loan = Loan::of(src);
        let result = (|| -> Result<bool, String> {
            let reader = open_reader(src, &loan, None)?;
            let ix = audio_stream_to_play(&reader, src);
            // Only the sound: don't decode pictures along the way.
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            if reader.SetStreamSelection(ix, true).is_err() {
                return Ok(false);
            }
            let want = MFCreateMediaType().map_err(e)?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(e)?;
            want.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(e)?;
            want.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(e)?;
            if reader.SetCurrentMediaType(ix, None, &want).is_err() {
                return Ok(false);
            }
            let format = || -> Result<(u16, u32), String> {
                let got = reader.GetCurrentMediaType(ix).map_err(e)?;
                let channels = got.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).map_err(e)?;
                let rate = got.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).map_err(e)?;
                if got.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(16) != 16 || !(1..=16).contains(&channels) || rate == 0 {
                    return Err("unexpected audio format".into());
                }
                Ok((channels as u16, rate))
            };
            // Only the first block settles it: the AAC decoder says 48000 Hz stereo for a
            // 24000 Hz mono track, which might turn out to be HE-AAC, and corrects itself then.
            let mut now = format()?;
            let mut told = None;
            let mut ended = false;
            loop {
                if let Some(pos) = seek() {
                    let at = windows::core::PROPVARIANT::from(pos.max(0));
                    reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &at).map_err(e)?;
                    ended = false;
                }
                if ended {
                    // Wait for a replay (or to be told to stop).
                    if !on_chunk(0, Vec::new()) {
                        return Ok(true);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    continue;
                }
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(ix, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).map_err(e)?;
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    now = format()?;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    ended = true;
                    continue;
                }
                let Some(sample) = sample else { continue };
                let buf = sample.ConvertToContiguousBuffer().map_err(e)?;
                let mut ptr = std::ptr::null_mut::<u8>();
                let mut len = 0u32;
                buf.Lock(&mut ptr, None, Some(&mut len)).map_err(e)?;
                let data = std::slice::from_raw_parts(ptr, len as usize);
                let pcm: Vec<f32> = data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
                let _ = buf.Unlock();
                let told = *told.get_or_insert_with(|| {
                    on_format(now.0, now.1);
                    now
                });
                let pcm = if now == told { pcm } else { in_format(&pcm, now, told) };
                if !on_chunk(ts, pcm) {
                    return Ok(true);
                }
            }
        })();
        let _ = MFShutdown();
        drop(loan);
        result
    }
}

/// Interleaved samples of one (channels, sample rate) in another: sound that
/// changes on the way goes on in the format it started with.
#[cfg(windows)]
fn in_format(pcm: &[f32], from: (u16, u32), to: (u16, u32)) -> Vec<f32> {
    let (have, want) = (from.0 as usize, to.0 as usize);
    let frames = pcm.len() / have;
    let count = (frames as u64 * to.1 as u64 / from.1 as u64) as usize;
    let mut out = Vec::with_capacity(count * want);
    for n in 0..count {
        let at = n as f64 * from.1 as f64 / to.1 as f64;
        let (first, part) = (at as usize, at.fract() as f32);
        let (a, b) = (&pcm[first * have..][..have], &pcm[(first + 1).min(frames - 1) * have..][..have]);
        for channel in 0..want {
            let of = |frame: &[f32]| if want == 1 { frame.iter().sum::<f32>() / have as f32 } else { frame[channel.min(have - 1)] };
            out.push(of(a) + (of(b) - of(a)) * part);
        }
    }
    out
}

/// A looping clip from decoded frames: `frames` are those stored, `times`
/// their timestamps (100 ns units), `stamps` every decoded frame's. Each kept
/// frame shows until the next kept one; at most `max_frames` are kept.
#[cfg(windows)]
fn clip_from_frames(frames: Frames, times: &[i64], stamps: &[i64], max_frames: usize) -> Result<Clip, String> {
    let (Some(&start), Some(&last)) = (times.first(), stamps.last()) else {
        return Err("no frames decoded".into());
    };
    let keep_every = frames.len().div_ceil(max_frames).max(1);
    let last_gap = match stamps {
        [.., before, last] => last - before,
        _ => 1_000_000,
    };
    let end_ts = last + last_gap.max(100_000);
    let mut ends_ms: Vec<u64> = times.iter().step_by(keep_every).skip(1).copied().chain([end_ts]).map(|ts| ((ts - start).max(0) / 10_000) as u64).collect();
    // Strictly increasing ends (some clips repeat timestamps).
    let mut prev = 0;
    for end in ends_ms.iter_mut() {
        *end = (*end).max(prev + 10);
        prev = *end;
    }
    let out = frames.finish(keep_every);
    let [w, h] = out.size().unwrap_or_default();
    log::debug!("gifv: {} frames decoded, {} kept at {w}x{h} ({} KB), {} ms long", stamps.len(), out.len(), out.byte_size() / 1024, ends_ms.last().copied().unwrap_or(0));
    Ok(Clip { frames: Vec::new(), packed: out, ends_ms })
}

/// How many pictures an MP4's video track has (its sample table's count),
/// read from the file's boxes; `None` when it can't be read.
#[cfg(windows)]
fn mp4_frame_count(bytes: &[u8]) -> Option<usize> {
    /// The boxes in `data`: (type, contents).
    fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
        std::iter::from_fn(move || {
            let size = be32(data, 0)?;
            let kind = data.get(4..8)?;
            let (head, size) = match size {
                0 => (8, data.len()),
                1 => (16, usize::try_from(u64::from_be_bytes(data.get(8..16)?.try_into().ok()?)).ok()?),
                n => (8, n),
            };
            let body = data.get(head..size)?;
            data = &data[size..];
            Some((kind, body))
        })
    }
    fn child<'a>(data: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
        boxes(data).find(|(k, _)| *k == kind).map(|(_, b)| b)
    }
    fn be32(b: &[u8], at: usize) -> Option<usize> {
        Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
    }
    let moov = child(bytes, b"moov")?;
    boxes(moov).filter(|(k, _)| *k == b"trak").find_map(|(_, trak)| {
        let mdia = child(trak, b"mdia")?;
        // hdlr: version + flags, pre_defined, then the handler type.
        if child(mdia, b"hdlr")?.get(8..12)? != b"vide" {
            return None;
        }
        let stbl = child(child(mdia, b"minf")?, b"stbl")?;
        // stsz: version + flags, sample size, sample count; stz2 (compact):
        // version + flags, reserved + field size, sample count.
        let count = match child(stbl, b"stsz") {
            Some(stsz) => be32(stsz, 8)?,
            None => be32(child(stbl, b"stz2")?, 8)?,
        };
        (count > 0).then_some(count)
    })
}

/// Linux video decoding with GStreamer: a `decodebin` (from an `appsrc` fed
/// with the file's bytes, or a `uridecodebin` reading an address or a
/// downloaded file) feeding an `appsink`, the same shape as Go Live's screen
/// capture in `crates/voice`. Pictures come out as RGBA (converted there,
/// honouring the file's colour space) and sound as S16LE; timestamps are
/// turned into the 100 ns units the rest of this file (and the player) use.
/// GStreamer's own error text can carry the address being played, so it is
/// never shown: errors here are RustCord's own.
#[cfg(target_os = "linux")]
fn gst_init() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| gstreamer::init().map_err(|_| "GStreamer couldn't start".to_string())).clone()
}

#[cfg(target_os = "linux")]
fn gst_element(name: &str) -> Result<gstreamer::Element, String> {
    gstreamer::ElementFactory::make(name).build().map_err(|_| "GStreamer couldn't build the playback pipeline".to_string())
}

/// Nanoseconds → 100 ns units (saturating).
#[cfg(target_os = "linux")]
fn gst_to_100ns(ns: u64) -> i64 {
    (ns / 100).min(i64::MAX as u64) as i64
}

/// 100 ns units → nanoseconds, capped below `u64::MAX` (GStreamer's "none").
#[cfg(target_os = "linux")]
fn gst_from_100ns(at: i64) -> u64 {
    (at.max(0) as u64).saturating_mul(100).min(u64::MAX - 1)
}

/// The address a GStreamer source element reads: an https URL as it is, a
/// file path (a downloaded copy) as a `file://` URI.
#[cfg(target_os = "linux")]
fn gst_uri(source: &str) -> String {
    if source.starts_with("http://") || source.starts_with("https://") || source.starts_with("file://") {
        return source.to_string();
    }
    let mut uri = String::from("file://");
    for c in source.chars() {
        match c {
            '%' => uri.push_str("%25"),
            ' ' => uri.push_str("%20"),
            '#' => uri.push_str("%23"),
            '?' => uri.push_str("%3F"),
            _ => uri.push(c),
        }
    }
    uri
}

/// What a [`GstSource`] pulls out of its pipeline.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum GstKind {
    Video,
    Audio,
}

/// One decoding pipeline running, its `appsink`, and the thread feeding it
/// when it starts from bytes in memory.
#[cfg(target_os = "linux")]
struct GstSource {
    pipeline: gstreamer::Pipeline,
    sink: gstreamer_app::AppSink,
    feed: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl GstSource {
    fn start(src: MediaSrc, kind: GstKind) -> Result<Self, String> {
        gst_init()?;
        let (want, convert, caps, buffers) = match kind {
            GstKind::Video => ("video/", "videoconvert", "video/x-raw,format=RGBA", 3u32),
            GstKind::Audio => ("audio/", "audioconvert", "audio/x-raw,format=S16LE,layout=interleaved", 32),
        };
        let decode = match src {
            MediaSrc::Url(url) => {
                let el = gst_element("uridecodebin")?;
                el.set_property("uri", gst_uri(url));
                el
            }
            MediaSrc::Bytes(_) => gst_element("decodebin")?,
        };
        let queue = gst_element("queue")?;
        queue.set_property("max-size-buffers", buffers);
        let convert = gst_element(convert)?;
        let capsfilter = gst_element("capsfilter")?;
        let caps = <gstreamer::Caps as std::str::FromStr>::from_str(caps).map_err(|_| "GStreamer couldn't build the playback pipeline".to_string())?;
        capsfilter.set_property("caps", &caps);
        let app_sink = gst_element("appsink")?;
        app_sink.set_property("sync", false);
        app_sink.set_property("async", false);
        app_sink.set_property("max-buffers", buffers);
        app_sink.set_property("drop", false);
        app_sink.set_property("enable-last-sample", false);
        let pipeline = gstreamer::Pipeline::new();
        let fail = || "GStreamer couldn't build the playback pipeline".to_string();
        let mut chain = vec![queue.clone(), convert, capsfilter];
        // A phone's recording lies on its side, and says so: this turns it.
        if let (GstKind::Video, Ok(turn)) = (kind, gst_element("videoflip")) {
            turn.set_property_from_str("video-direction", "auto");
            chain.push(turn);
        }
        chain.push(app_sink.clone());
        pipeline.add(&decode).map_err(|_| fail())?;
        pipeline.add_many(&chain).map_err(|_| fail())?;
        gstreamer::Element::link_many(&chain).map_err(|_| fail())?;
        // `decodebin`/`uridecodebin` expose the decoded pads as they appear:
        // link the first one of the kind being pulled (a file's other sound
        // tracks are left unplayed; unlike Windows, which reads the enabled
        // track from the file, GStreamer doesn't say which one that is).
        let linked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        decode.connect_pad_added({
            let linked = linked.clone();
            move |_, pad| {
                let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
                let Some(structure) = caps.structure(0) else { return };
                if !structure.name().starts_with(want) || linked.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let Some(target) = queue.static_pad("sink") else { return };
                if pad.link(&target).is_err() {
                    // Another pad (the next track) may still link.
                    linked.store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });
        let mut feed = None;
        if let MediaSrc::Bytes(bytes) = src {
            let appsrc = gst_element("appsrc")?;
            appsrc.set_property("block", false);
            pipeline.add(&appsrc).map_err(|_| fail())?;
            appsrc.link(&decode).map_err(|_| fail())?;
            let appsrc: gstreamer_app::AppSrc = appsrc.downcast().map_err(|_| fail())?;
            let bytes: Arc<[u8]> = Arc::from(bytes);
            feed = Some(std::thread::Builder::new().name("rustcord-video-feed".into()).spawn(move || {
                for piece in bytes.chunks(64 << 10) {
                    if appsrc.push_buffer(gstreamer::Buffer::from_slice(piece.to_vec())).is_err() {
                        return;
                    }
                }
                let _ = appsrc.end_of_stream();
            }).map_err(|_| fail())?);
        }
        let sink: gstreamer_app::AppSink = app_sink.downcast().map_err(|_| fail())?;
        pipeline.set_state(gstreamer::State::Playing).map_err(|_| fail())?;
        Ok(Self { pipeline, sink, feed })
    }

    /// Stop the pipeline and the feeding thread (joining it: setting the
    /// pipeline to NULL makes its pushes fail, so it ends).
    fn stop(&mut self) {
        let _ = self.pipeline.set_state(gstreamer::State::Null);
        if let Some(feed) = self.feed.take() {
            let _ = feed.join();
        }
    }

    fn seek(&self, at: i64) {
        let _ = self.pipeline.seek_simple(
            gstreamer::SeekFlags::FLUSH | gstreamer::SeekFlags::KEY_UNIT,
            gstreamer::ClockTime::from_nseconds(gst_from_100ns(at)),
        );
    }

    fn duration(&self) -> Option<i64> {
        let seconds = gst_to_100ns(self.pipeline.query_duration::<gstreamer::ClockTime>()?.nseconds());
        (seconds > 0).then_some(seconds)
    }

    /// The next sample, waiting [`GST_POLL`] at most. An error anywhere in
    /// the pipeline (no decoder for the file, a broken file, the network)
    /// never reaches the sink, which would wait for good: it is read off
    /// the bus here, which is drained so its messages don't pile up.
    fn pull(&self) -> Result<GstPulled, String> {
        if let Some(sample) = self.sink.try_pull_sample(gstreamer::ClockTime::from_nseconds(GST_POLL.as_nanos() as u64)) {
            return Ok(GstPulled::Sample(sample));
        }
        if self.sink.is_eos() {
            return Ok(GstPulled::End);
        }
        if let Some(bus) = self.pipeline.bus() {
            while let Some(msg) = bus.pop() {
                match msg.view() {
                    gstreamer::MessageView::Error(_) => return Err("couldn't decode the video".into()),
                    gstreamer::MessageView::Eos(_) => return Ok(GstPulled::End),
                    _ => {}
                }
            }
        }
        Ok(GstPulled::Waiting)
    }
}

/// How long [`GstSource::pull`] waits for a sample before the caller gets
/// to check for a seek or a stop.
#[cfg(target_os = "linux")]
const GST_POLL: Duration = Duration::from_millis(100);

/// No sample for this long, with no error or end either: the pipeline is
/// stuck (or the network gone), and the decode gives up.
#[cfg(target_os = "linux")]
const GST_STALL: Duration = Duration::from_secs(15);

/// What [`GstSource::pull`] got.
#[cfg(target_os = "linux")]
enum GstPulled {
    Sample(gstreamer::Sample),
    /// The end of the stream.
    End,
    /// Nothing yet.
    Waiting,
}

#[cfg(target_os = "linux")]
impl Drop for GstSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// [`mp4_frames_ctl`] on Linux: frames in showing order, as RGBA, each with
/// its timestamp (100 ns) from the file (or counted at ~30 a second when it
/// has none); `seek` is asked before every frame, like on Windows.
#[cfg(target_os = "linux")]
fn gst_read_frames<Picture>(
    src: MediaSrc,
    scale: &dyn Fn(&FrameRows) -> Picture,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_duration: &mut dyn FnMut(i64),
    on_frame: &mut dyn FnMut(i64, Picture) -> bool,
) -> Result<(), String> {
    let mut play = GstSource::start(src, GstKind::Video)?;
    let mut told_duration = false;
    let mut seen = 0usize;
    let mut delivered = false;
    let mut failed = None;
    let mut last_sample = Instant::now();
    loop {
        if let Some(at) = seek() {
            play.seek(at);
            last_sample = Instant::now();
        }
        if !told_duration {
            if let Some(d) = play.duration() {
                on_duration(d);
                told_duration = true;
            }
        }
        let sample = match play.pull() {
            Ok(GstPulled::Sample(sample)) => sample,
            Ok(GstPulled::End) => break,
            Ok(GstPulled::Waiting) if last_sample.elapsed() < GST_STALL => continue,
            Ok(GstPulled::Waiting) => {
                failed = Some("the video stopped arriving".to_string());
                break;
            }
            Err(e) => {
                failed = Some(e);
                break;
            }
        };
        last_sample = Instant::now();
        let (Some(buffer), Some(caps)) = (sample.buffer(), sample.caps()) else { continue };
        let ts = buffer.pts().map_or((seen as i64).saturating_mul(333_000), |p| gst_to_100ns(p.nseconds()));
        seen += 1;
        let Ok(info) = gstreamer_video::VideoInfo::from_caps(caps) else { continue };
        if info.format() != gstreamer_video::VideoFormat::Rgba {
            continue;
        }
        let (w, h) = (info.width() as usize, info.height() as usize);
        if w == 0 || h == 0 || w.saturating_mul(h) > 7680 * 4320 {
            return Err("the video is too big to play".into());
        }
        let Ok(frame) = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info) else { continue };
        let (Ok(stride), Ok(data)) = (usize::try_from(frame.plane_stride()[0]), frame.plane_data(0)) else { continue };
        let row = |y: usize, out: &mut [u8]| {
            let take = (w * 4).min(out.len());
            if let Some(from) = y.checked_mul(stride).and_then(|at| data.get(at..at + take)) {
                out[..take].copy_from_slice(from);
            }
        };
        // (Upright already, see `GstSource::start`.)
        let img = scale(&FrameRows { size: [w, h], turns: 0, at: ts, row: &row, nv12: None });
        delivered = true;
        if !on_frame(ts, img) {
            break;
        }
    }
    play.stop();
    // (A broken end still leaves the frames before it.)
    if delivered { Ok(()) } else { Err(failed.unwrap_or_else(|| "couldn't decode the video".into())) }
}

/// [`mp4_audio_stream`] on Linux (see it for the contract): the first sound
/// track `decodebin` exposes, as S16LE converted to floats here. `Ok(false)`:
/// the file has no sound track (or none GStreamer can decode).
#[cfg(target_os = "linux")]
pub fn mp4_audio_stream(
    src: MediaSrc,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_format: &mut dyn FnMut(u16, u32),
    on_chunk: &mut dyn FnMut(i64, Vec<f32>) -> bool,
) -> Result<bool, String> {
    let play = GstSource::start(src, GstKind::Audio)?;
    let mut format = false;
    let mut ended = false;
    let mut last_sample = Instant::now();
    loop {
        if let Some(at) = seek() {
            play.seek(at);
            ended = false;
            last_sample = Instant::now();
        }
        if ended {
            // Wait for a replay (or to be told to stop), as on Windows.
            if !on_chunk(0, Vec::new()) {
                return Ok(format);
            }
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        let sample = match play.pull() {
            Ok(GstPulled::Sample(s)) => s,
            // Nothing yet: still wanted?
            Ok(GstPulled::Waiting) if last_sample.elapsed() < GST_STALL => {
                if !on_chunk(0, Vec::new()) {
                    return Ok(format);
                }
                continue;
            }
            // The end, a broken file or a stuck pipeline: with no sound
            // yet, there is none.
            _ => {
                if !format {
                    return Ok(false);
                }
                ended = true;
                continue;
            }
        };
        last_sample = Instant::now();
        if !format {
            let Some(structure) = sample.caps().and_then(|c| c.structure(0)) else { continue };
            let (Ok(channels), Ok(rate)) = (structure.get::<i32>("channels"), structure.get::<i32>("rate")) else { continue };
            let (Ok(channels), Ok(rate)) = (u16::try_from(channels), u32::try_from(rate)) else { return Err("unexpected audio format".into()) };
            if channels == 0 || rate == 0 {
                return Err("unexpected audio format".into());
            }
            on_format(channels, rate);
            format = true;
        }
        let Some(buffer) = sample.buffer() else { continue };
        let ts = buffer.pts().map_or(0, |p| gst_to_100ns(p.nseconds()));
        let Ok(mapped) = buffer.map_readable() else { continue };
        let pcm: Vec<f32> = mapped.as_slice().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
        if !on_chunk(ts, pcm) {
            return Ok(format);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn decode_mp4(_bytes: &[u8], _limits: (usize, usize, usize)) -> Result<Clip, String> {
    Err("video decoding is only available on Windows".into())
}

/// GIF file → frames scaled to fit `limits` (see [`decode_limits`]), with
/// their timing.
fn decode_gif(bytes: &[u8], (max_w, max_h, max_frames): (usize, usize, usize)) -> Result<Clip, String> {
    use image::AnimationDecoder;
    let decoder = limited(image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?)?;
    let mut out = Collected::expecting(gif_frame_count(bytes), max_frames * 3, max_frames);
    for f in decoder.into_frames().take(max_frames * 3) {
        let f = f.map_err(|e| e.to_string())?;
        let (num, den) = f.delay().numer_denom_ms();
        // Browsers (and Discord) treat tiny GIF delays as 100 ms.
        let ms = if den == 0 { 100 } else { (num / den.max(1)) as u64 };
        let ms = if ms <= 10 { 100 } else { ms };
        if !out.wants_next() {
            out.skip(ms);
            continue;
        }
        let buf = f.into_buffer();
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        out.push(scale_within(w, h, buf.into_raw(), max_w, max_h), ms);
    }
    out.into_clip(max_frames)
}

/// The most pixels an animation's canvas may have (16.7 million, e.g.
/// 4096 × 4096). A file's header says how big its canvas is, and the decoder
/// allocates it before the first frame: a GIF of a few bytes can claim
/// 65535 × 65535, 17 GB. A bigger animation shows as its first frame only
/// (the still loader has its own limits).
const MAX_CANVAS_PIXELS: u64 = 4096 * 4096;

/// `decoder`, or an error if its header claims a canvas over
/// [`MAX_CANVAS_PIXELS`] or past what a still may take
/// ([`crate::net_images::picture_limits`], which it then also keeps to while
/// decoding frames).
fn limited<D: image::ImageDecoder>(mut decoder: D) -> Result<D, String> {
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > MAX_CANVAS_PIXELS {
        return Err(format!("the animation is too big to play ({w}x{h})"));
    }
    decoder.set_limits(crate::net_images::picture_limits()).map_err(|e| e.to_string())?;
    Ok(decoder)
}

/// Frames from an `AnimationDecoder` (APNG, animated WebP), at full size up to
/// the limits (decorations and profile effects are small already), with timing.
fn decode_frames(frames: image::Frames<'_>, count: Option<usize>, (max_w, max_h, max_frames): (usize, usize, usize)) -> Result<Clip, String> {
    let mut out = Collected::expecting(count, max_frames * 3, max_frames);
    for f in frames.take(max_frames * 3) {
        let f = f.map_err(|e| e.to_string())?;
        let (num, den) = f.delay().numer_denom_ms();
        let ms = if den == 0 { 40 } else { (num / den.max(1)) as u64 };
        let ms = ms.max(16);
        if !out.wants_next() {
            out.skip(ms);
            continue;
        }
        let buf = f.into_buffer();
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        out.push(scale_within(w, h, buf.into_raw(), max_w, max_h), ms);
    }
    out.into_clip(max_frames)
}

/// The clip key of a Lottie sticker drawn `size` px square: `still` keys
/// draw only the first frame (stickers that aren't playing).
pub fn lottie_key(url: &str, size: u32, still: bool) -> String {
    format!("{url}#lottie={size}{}", if still { ",still" } else { "" })
}

/// Lottie JSON → frames (at most 30 a second) `size` px square, as the key
/// asks (see [`lottie_key`]).
fn decode_lottie(bytes: &[u8], key: &str) -> Result<Clip, String> {
    let opts = key.rsplit_once("#lottie=").map(|(_, o)| o).unwrap_or("160");
    let (size, still) = match opts.split_once(',') {
        Some((n, rest)) => (n, rest == "still"),
        None => (opts, false),
    };
    let size: u32 = size.parse().unwrap_or(160).clamp(16, 512);
    let anim = crate::lottie::Animation::parse(bytes)?;
    let to_image = |px: tiny_skia::Pixmap| ColorImage::from_rgba_premultiplied([px.width() as usize, px.height() as usize], px.data());
    if still {
        let px = anim.render(anim.ip, size).ok_or("could not draw the sticker")?;
        return Ok(Clip { frames: vec![Arc::new(to_image(px))], packed: Frames::default(), ends_ms: vec![0] });
    }
    // 60 fps files are drawn at 30: every second frame.
    let step = (anim.fr / 30.0).max(1.0);
    let count = (((anim.op - anim.ip) / step).ceil() as usize).clamp(1, MAX_FRAMES);
    let (mut frames, mut ends_ms) = (Vec::with_capacity(count), Vec::with_capacity(count));
    for k in 0..count {
        let px = anim.render(anim.ip + k as f64 * step, size).ok_or("could not draw the sticker")?;
        frames.push(Arc::new(to_image(px)));
        ends_ms.push((((k + 1) as f64 * step / anim.fr) * 1000.0).round() as u64);
    }
    Ok(Clip { frames, packed: Frames::default(), ends_ms })
}

/// Animated PNG. A plain PNG comes out as a one-frame clip.
fn decode_apng(bytes: &[u8], limits: (usize, usize, usize)) -> Result<Clip, String> {
    use image::AnimationDecoder;
    let decoder = image::codecs::png::PngDecoder::with_limits(std::io::Cursor::new(bytes), crate::net_images::picture_limits()).map_err(|e| e.to_string())?;
    if !decoder.is_apng().map_err(|e| e.to_string())? {
        let img = crate::net_images::decode_limited(bytes).map_err(|e| e.to_string())?.into_rgba8();
        let (w, h) = (img.width() as usize, img.height() as usize);
        return Ok(Clip { frames: vec![Arc::new(scale_within(w, h, img.into_raw(), limits.0, limits.1))], packed: Frames::default(), ends_ms: vec![1000] });
    }
    let decoder = limited(decoder)?;
    decode_frames(decoder.apng().map_err(|e| e.to_string())?.into_frames(), apng_frame_count(bytes), limits)
}

fn decode_webp(bytes: &[u8], limits: (usize, usize, usize)) -> Result<Clip, String> {
    use image::AnimationDecoder;
    let decoder = limited(image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?)?;
    decode_frames(decoder.into_frames(), webp_frame_count(bytes), limits)
}

/// How many frames a GIF file has, read from its block layout without
/// decoding any picture (None if it isn't laid out as expected).
fn gif_frame_count(b: &[u8]) -> Option<usize> {
    // Past a run of data sub-blocks (each a length byte, then that many bytes),
    // ended by an empty one.
    let skip_sub_blocks = |mut i: usize| -> Option<usize> {
        loop {
            let n = *b.get(i)? as usize;
            i += 1;
            if n == 0 {
                return Some(i);
            }
            i += n;
        }
    };
    let colour_table = |flags: u8| if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 };
    // Header (6) and logical screen descriptor (7), then the global colour table.
    let mut i = 13 + colour_table(*b.get(10)?);
    let mut frames = 0;
    loop {
        match b.get(i) {
            // Extension: introducer, label, data.
            Some(0x21) => i = skip_sub_blocks(i + 2)?,
            // Image: descriptor (10), local colour table, LZW code size, data.
            Some(0x2C) => {
                i += 10 + colour_table(*b.get(i + 9)?);
                i = skip_sub_blocks(i + 1)?;
                frames += 1;
            }
            // The trailer (or the end of a file without one).
            Some(0x3B) | None => return (frames > 0).then_some(frames),
            Some(_) => return None,
        }
    }
}

/// How many frames an animated WebP has (its ANMF chunks; 1 for a still).
fn webp_frame_count(b: &[u8]) -> Option<usize> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return None;
    }
    let (mut i, mut frames) = (12, 0);
    while let Some(head) = b.get(i..i + 8) {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if &head[..4] == b"ANMF" {
            frames += 1;
        }
        // Chunks are padded to an even size.
        i += 8 + size + (size & 1);
    }
    Some(frames.max(1))
}

/// How many frames an animated PNG says it has (its acTL chunk).
fn apng_frame_count(b: &[u8]) -> Option<usize> {
    let mut i = 8;
    while let Some(head) = b.get(i..i + 8) {
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        match &head[4..8] {
            b"acTL" => {
                let n = b.get(i + 8..i + 12)?;
                return Some(u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize).filter(|n| *n > 0);
            }
            // The animation control comes before the picture data.
            b"IDAT" | b"IEND" => return None,
            _ => {}
        }
        // Length, type, data, CRC.
        i += 12 + size;
    }
    None
}

/// An RGBA picture (`w` × `h`) as egui's pixels, shrunk to fit `max_w` ×
/// `max_h` (keeping its shape) when it is bigger.
pub fn scale_within(w: usize, h: usize, rgba: Vec<u8>, max_w: usize, max_h: usize) -> ColorImage {
    let Some(to) = shrunk_size([w, h], max_w, max_h) else {
        return crate::net_images::rgba_into_image([w, h], rgba);
    };
    if rgba.len() < w * h * 4 {
        return ColorImage::new([1, 1], egui::Color32::TRANSPARENT);
    }
    crate::net_images::rgba_into_image(to, shrink_rgba(&rgba, [w, h], to))
}

/// A video frame, shrunk to fit `max_w` × `max_h` as [`scale_within`]
/// does, read straight from the decoder's memory: a 640x640 frame is not
/// copied whole first (1.6 MB a frame, two decoders at a time while the GIF
/// picker fills).
pub fn fit_within(frame: &FrameRows, max_w: usize, max_h: usize) -> ColorImage {
    let (max_w, max_h) = if frame.turns % 2 == 1 { (max_h, max_w) } else { (max_w, max_h) };
    let lying = match shrunk_size(frame.size, max_w, max_h) {
        Some(to) => crate::net_images::rgba_into_image(to, shrink_rows(frame.size, to, frame.row)),
        None => crate::net_images::rgba_into_image(frame.size, frame.rgba()),
    };
    upright(lying, frame.turns)
}

/// A decoded video frame of `size` pixels, still in the decoder's memory:
/// `row(y, out)` puts row `y` into `out` as RGBA (`out` comes zeroed).
pub struct FrameRows<'a> {
    pub size: [usize; 2],
    /// How many quarter turns clockwise it takes to stand upright: a phone
    /// films the way its camera lies, and the file says how it was held.
    /// (What this gives is upright.)
    pub turns: u8,
    /// Its time in the video (100 ns).
    pub at: i64,
    pub row: &'a dyn Fn(usize, &mut [u8]),
    /// The same in the decoder's own numbers, where those can be shown.
    pub nv12: Option<Nv12<'a>>,
}

/// A decoded frame before it is turned into RGBA, as [`VideoFormat::Nv12`] has
/// it: `row(y, out)` puts row `y` into `out`, those of the brightness first,
/// then those of the colours, one for every two.
pub struct Nv12<'a> {
    colors: VideoColors,
    row: &'a dyn Fn(usize, &mut [u8]),
}

/// A frame with more pixels than this (1440p) is halved for the renderer: it
/// is hardly ever shown any larger, and 4K comes to 12 MB a frame.
const HALVED: usize = 2560 * 1440;

impl FrameRows<'_> {
    /// The frame in the decoder's own numbers, for a renderer that takes
    /// those (see `live_picture::takes_nv12`): a small part of the work that
    /// RGBA is. None if they can't be shown. `memory` has what the frames
    /// before it were in, for the next ones to go into.
    pub fn video(&self, memory: &mut Vec<Arc<Vec<u8>>>) -> Option<VideoImage> {
        let Nv12 { colors, row } = self.nv12.as_ref()?;
        let [w, h] = self.size;
        let halved = w * h > HALVED;
        if halved && (w % 4 != 0 || h % 4 != 0) {
            return None;
        }
        let mut size = if halved { [w / 2, h / 2] } else { [w, h] };
        let len = size[0] * size[1] / 2 * 3;
        let free = memory.iter_mut().position(|bytes| Arc::get_mut(bytes).is_some_and(|bytes| bytes.len() == len));
        let mut bytes = free.map_or_else(|| Arc::new(vec![0; len]), |at| memory.swap_remove(at));
        let out = Arc::get_mut(&mut bytes)?;
        let read = |out: &mut [u8]| {
            if halved {
                let (mut above, mut below) = (vec![0; w], vec![0; w]);
                for (y, out) in out.chunks_exact_mut(size[0]).enumerate() {
                    row(2 * y, &mut above);
                    row(2 * y + 1, &mut below);
                    if y < size[1] {
                        halve::<2, 1>(&above, &below, out);
                    } else {
                        halve::<4, 2>(&above, &below, out);
                    }
                }
            } else {
                out.chunks_exact_mut(w).enumerate().for_each(|(y, out)| row(y, out));
            }
        };
        if self.turns == 0 {
            read(out);
        } else {
            let mut lying = vec![0; len];
            read(&mut lying);
            let ((luma, chroma), (to_luma, to_chroma)) = (lying.split_at(size[0] * size[1]), out.split_at_mut(size[0] * size[1]));
            turn(luma, size, self.turns, to_luma);
            // (A pair of colours for every two by two.)
            turn(chroma.as_chunks::<2>().0, size.map(|n| n / 2), self.turns, to_chroma.as_chunks_mut::<2>().0);
            if self.turns % 2 == 1 {
                size.reverse();
            }
        }
        // (One being shown, one waiting, one to fill.)
        memory.truncate(2);
        memory.push(bytes.clone());
        Some(VideoImage { size, format: VideoFormat::Nv12(*colors), bytes })
    }

    /// The whole frame.
    pub fn picture(&self) -> ColorImage {
        upright(crate::net_images::rgba_into_image(self.size, self.rgba()), self.turns)
    }

    /// The whole frame as it lies in the decoder's memory, RGBA.
    fn rgba(&self) -> Vec<u8> {
        let [w, h] = self.size;
        let mut rgba = vec![0u8; w * h * 4];
        for (y, out) in rgba.chunks_exact_mut(w * 4).enumerate().take(h) {
            (self.row)(y, out);
        }
        rgba
    }

    /// The frame shrunk to fit `max` × `max` (keeping its shape) as
    /// `image`'s `thumbnail` does it, the same pixels, read a few rows at a
    /// time instead of from a whole copy; None when it fits already.
    pub fn thumbnail(&self, max: u32) -> Option<ColorImage> {
        let [w, h] = self.size;
        if w as u32 <= max && h as u32 <= max {
            return None;
        }
        // (`image`'s own sizing: the nearer whole size, at least 1.)
        let ratio = (max as f64 / w as f64).min(max as f64 / h as f64);
        let [nw, nh] = [w, h].map(|n| ((n as f64 * ratio).round() as u32).max(1));
        let rows = h.div_ceil(nh as usize) + 2;
        let view = RowView { frame: self, lines: std::cell::RefCell::new(vec![(usize::MAX, vec![0; w * 4]); rows]) };
        let small = image::imageops::thumbnail(&view, nw, nh);
        Some(upright(crate::net_images::rgba_into_image([nw as usize, nh as usize], small.into_raw()), self.turns))
    }
}

/// `picture` after `turns` quarter turns clockwise.
fn upright(picture: ColorImage, turns: u8) -> ColorImage {
    if turns == 0 {
        return picture;
    }
    let [w, h] = picture.size;
    let mut pixels = vec![egui::Color32::TRANSPARENT; picture.pixels.len()];
    turn(&picture.pixels, [w, h], turns, &mut pixels);
    ColorImage { size: if turns % 2 == 1 { [h, w] } else { [w, h] }, pixels }
}

/// `from`, a picture `w` × `h` with its rows one after the other, turned
/// clockwise by `turns` quarter turns into `out`.
fn turn<T: Copy>(from: &[T], [w, h]: [usize; 2], turns: u8, out: &mut [T]) {
    if turns.is_multiple_of(2) {
        let half = turns % 4 == 2;
        out.iter_mut().enumerate().for_each(|(i, out)| *out = from[if half { w * h - 1 - i } else { i }]);
        return;
    }
    // A square at a time, as every pixel along a row comes from another row:
    // that way they stay in the processor's own memory meanwhile.
    const SIDE: usize = 32;
    let (to_w, to_h) = (h, w);
    for (top, left) in (0..to_h).step_by(SIDE).flat_map(|top| (0..to_w).step_by(SIDE).map(move |left| (top, left))) {
        let run = SIDE.min(to_w - left);
        for y in top..(top + SIDE).min(to_h) {
            let out = &mut out[y * to_w + left..][..run];
            if turns % 4 == 1 {
                // Column `y`, from the bottom up.
                let column = from[(h - left - run) * w + y..].iter().step_by(w);
                out.iter_mut().rev().zip(column).for_each(|(out, from)| *out = *from);
            } else {
                // The last column but `y`, from the top down.
                let column = from[left * w + w - 1 - y..].iter().step_by(w);
                out.iter_mut().zip(column).for_each(|(out, from)| *out = *from);
            }
        }
    }
}

/// Two rows into one half as long: each `HALF` bytes (a brightness, or a pair
/// of colours) are the average of the two by two in their place, `WHOLE` bytes
/// of either row.
fn halve<const WHOLE: usize, const HALF: usize>(above: &[u8], below: &[u8], out: &mut [u8]) {
    let rows = above.as_chunks::<WHOLE>().0.iter().zip(below.as_chunks::<WHOLE>().0);
    for (out, (a, b)) in out.as_chunks_mut::<HALF>().0.iter_mut().zip(rows) {
        for (i, out) in out.iter_mut().enumerate() {
            let four = [a[i], a[i + HALF], b[i], b[i + HALF]].map(u16::from);
            *out = ((four.iter().sum::<u16>() + 2) / 4) as u8;
        }
    }
}

/// A [`FrameRows`] as `image` reads a picture, a pixel at a time: from the
/// last few rows read, each turned into RGBA once.
struct RowView<'a, 'b> {
    frame: &'a FrameRows<'b>,
    lines: std::cell::RefCell<Vec<(usize, Vec<u8>)>>,
}

impl image::GenericImageView for RowView<'_, '_> {
    type Pixel = image::Rgba<u8>;

    fn dimensions(&self) -> (u32, u32) {
        (self.frame.size[0] as u32, self.frame.size[1] as u32)
    }

    fn get_pixel(&self, x: u32, y: u32) -> image::Rgba<u8> {
        let mut lines = self.lines.borrow_mut();
        let count = lines.len();
        let (at, line) = &mut lines[y as usize % count];
        if *at != y as usize {
            line.fill(0);
            (self.frame.row)(y as usize, line);
            *at = y as usize;
        }
        let i = x as usize * 4;
        image::Rgba([line[i], line[i + 1], line[i + 2], line[i + 3]])
    }
}

/// The size a `size` picture shrinks to, to fit `max_w` × `max_h` (keeping
/// its shape), or None when it fits already.
fn shrunk_size([w, h]: [usize; 2], max_w: usize, max_h: usize) -> Option<[usize; 2]> {
    let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32);
    (scale < 1.0).then(|| [((w as f32 * scale) as usize).max(1), ((h as f32 * scale) as usize).max(1)])
}

/// [`shrink_rows`] of a picture already in memory, RGBA.
fn shrink_rgba(rgba: &[u8], from: [usize; 2], to: [usize; 2]) -> Vec<u8> {
    let w = from[0];
    shrink_rows(from, to, &|y, out| out.copy_from_slice(&rgba[y * w * 4..][..w * 4]))
}

/// A picture of `from` pixels, read a row at a time (as in [`FrameRows`]),
/// made `to` pixels: the very pixels of `image`'s `resize` with
/// `FilterType::Triangle`, by the same sums, made one row at a time.
/// `image` keeps the whole picture as floats in between (2.9 MB for each
/// frame of a 640x640 video); this keeps one row of them.
fn shrink_rows(from: [usize; 2], to: [usize; 2], row: &dyn Fn(usize, &mut [u8])) -> Vec<u8> {
    let ([w, h], [nw, nh]) = (from, to);
    if from == to {
        return FrameRows { size: from, turns: 0, at: 0, row, nv12: None }.rgba();
    }
    let (columns, rows) = (triangle_taps(w, nw), triangle_taps(h, nh));
    // The input rows read lately, each kept until one `at_once` rows on
    // takes its place: neighbouring output rows share most of theirs, and
    // each is read (turned into RGBA) once.
    let at_once = rows.iter().map(|(_, wts)| wts.len()).max().unwrap_or(1);
    let mut lines: Vec<(usize, Vec<u8>)> = (0..at_once).map(|_| (usize::MAX, vec![0u8; w * 4])).collect();
    let mut sums = vec![0f32; w * 4];
    let mut out = Vec::with_capacity(nw * nh * 4);
    for (top, weights) in rows {
        // Down first: the input rows under this output row, blended.
        sums.fill(0.0);
        for (i, wt) in weights.iter().enumerate() {
            let (at, line) = &mut lines[(top + i) % at_once];
            if *at != top + i {
                line.fill(0);
                row(top + i, line);
                *at = top + i;
            }
            for (t, &v) in sums.iter_mut().zip(line.iter()) {
                *t += v as f32 * wt;
            }
        }
        // Then across that blended row.
        for (left, weights) in &columns {
            let mut t = [0f32; 4];
            for (j, wt) in weights.iter().enumerate() {
                for (c, v) in t.iter_mut().zip(&sums[(left + j) * 4..][..4]) {
                    *c += v * wt;
                }
            }
            out.extend(t.map(|v| v.clamp(0.0, 255.0).round() as u8));
        }
    }
    out
}

/// For each of `to` positions along one side, the first of the `from`
/// pixels it is made of and how much each counts: a triangle filter, as
/// `image` computes it (wider when shrinking, normalised to add up to 1).
fn triangle_taps(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = from as f32 / to as f32;
    let stretch = ratio.max(1.0);
    (0..to)
        .map(|o| {
            let centre = (o as f32 + 0.5) * ratio;
            let first = ((centre - stretch).floor() as i64).clamp(0, from as i64 - 1);
            let end = ((centre + stretch).ceil() as i64).clamp(first + 1, from as i64);
            let mut weights: Vec<f32> = (first..end).map(|i| (1.0 - ((i as f32 - (centre - 0.5)) / stretch).abs()).max(0.0)).collect();
            let sum = weights.iter().fold(0.0, |s, w| s + w);
            weights.iter_mut().for_each(|w| *w /= sum);
            (first as usize, weights)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files whose audio tracks each have their own sample rate, one track
    /// marked enabled: that one plays, like in Discord. The last file also has
    /// a video track first and rates out of order (16, 48, 8, 32 kHz).
    #[cfg(windows)]
    #[test]
    fn the_enabled_audio_track_is_the_one_played() {
        use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_NOSOCKET, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_VERSION};
        let rate_played = |bytes: &[u8]| unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).unwrap();
            let src = MediaSrc::Bytes(bytes);
            let reader = open_reader(src, &Loan::of(src), None).unwrap();
            let ix = audio_stream_to_play(&reader, src);
            reader.GetNativeMediaType(ix, 0).unwrap().GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap()
        };
        assert_eq!(rate_played(include_bytes!("../testdata/two-audio-tracks-first-enabled.mp4")), 22050);
        assert_eq!(rate_played(include_bytes!("../testdata/two-audio-tracks-second-enabled.mp4")), 44100);
        assert_eq!(rate_played(include_bytes!("../testdata/video-and-four-audio-tracks-third-enabled.mp4")), 48000);
    }

    /// #feature-submissions: a video with 24000 Hz mono sound played it four
    /// times too fast, as the 48000 Hz stereo Windows announces for it at first.
    #[cfg(windows)]
    #[test]
    fn sound_plays_at_the_speed_it_was_recorded() {
        let (mut formats, mut samples, mut waves, mut low, mut last) = (Vec::new(), 0usize, 0usize, true, 0i64);
        let bytes = include_bytes!("../testdata/sound-24khz-mono.m4a");
        let heard = mp4_audio_stream(MediaSrc::Bytes(bytes), &mut || None, &mut |channels, rate| formats.push((channels, rate)), &mut |ts, pcm| {
            // (From well below to well above: the silence before the tone isn't quite one.)
            for sample in &pcm {
                if *sample > 0.02 && std::mem::take(&mut low) {
                    waves += 1;
                }
                low |= *sample < -0.02;
            }
            samples += pcm.len();
            last = last.max(ts);
            // (The empty one asks for a replay, at the end.)
            !pcm.is_empty()
        });
        assert_eq!(heard, Ok(true));
        assert_eq!(formats, [(1, 24000)]);
        // A second of 440 Hz, at that rate.
        let seconds = samples as f64 / 24000.0;
        assert!((1.0..1.1).contains(&seconds), "{seconds} s");
        assert!((0.9..1.1).contains(&(last as f64 / 10_000_000.0)), "the last block starts at {last}");
        assert!(waves.abs_diff(440) < 6, "{waves} waves");
    }

    /// #improve-rustcord: a recording from a phone lay on its side. The file
    /// says how its pictures are turned (the matrix in `tkhd`); these have
    /// red, green, blue and white corners, and the second one colours that
    /// Windows' converter turns into RGB.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn videos_stand_upright() {
        // (Where a corner is, which colours it has: red, green, blue.)
        let corners = |[w, h]: [usize; 2], at: &dyn Fn(usize, usize) -> [u8; 3]| {
            [(8, 8), (w - 9, 8), (8, h - 9), (w - 9, h - 9)].map(|(x, y)| at(x, y).map(|c| c > 128))
        };
        let (red, green, blue, white) = ([true, false, false], [false, true, false], [false, false, true], [true; 3]);
        const ONE: i32 = 1 << 16;
        for (matrix, size, shown) in [
            ([ONE, 0, 0, ONE, 0, 0], [128, 96], [red, green, blue, white]),
            ([0, ONE, -ONE, 0, 96, 0], [96, 128], [blue, red, white, green]),
            ([-ONE, 0, 0, -ONE, 128, 96], [128, 96], [white, blue, green, red]),
            ([0, -ONE, ONE, 0, 0, 128], [96, 128], [green, white, red, blue]),
        ] {
            let turned = |file: &[u8]| {
                let mut file = file.to_vec();
                let at = file.windows(4).position(|kind| kind == b"tkhd").unwrap() + 44;
                for (place, value) in [0, 1, 3, 4, 6, 7].into_iter().zip(matrix) {
                    let value = if place > 5 { value * ONE } else { value };
                    file[at + place * 4..][..4].copy_from_slice(&value.to_be_bytes());
                }
                file
            };
            let file = turned(include_bytes!("../testdata/four-corners.mp4"));
            let check = |img: ColorImage, how: &str| {
                assert_eq!(img.size, size, "{how}");
                let [w, _] = size;
                let pixel = |x: usize, y: usize| img.pixels[y * w + x].to_array().first_chunk().copied().unwrap();
                assert_eq!(corners(size, &pixel), shown, "{how}");
            };
            #[cfg(windows)]
            for (decoder, how) in [(Decoder::Processor, "processor"), (Decoder::LowLatency, "low latency"), (Decoder::GraphicsCard, "graphics card")] {
                let mut first = None;
                let scale = |f: &FrameRows| (f.picture(), f.thumbnail(64), fit_within(f, 48, 48), f.video(&mut Vec::new()));
                let result = read_frames(MediaSrc::Bytes(&file), decoder, None, &scale, &mut || None, &mut |_| {}, &mut |_, img| {
                    first = Some(img);
                    false
                });
                let Some((whole, small, fitted, own)) = first else {
                    // (Not every PC has a graphics card that decodes.)
                    assert!(decoder == Decoder::GraphicsCard, "{how}: {result:?}");
                    continue;
                };
                check(whole, how);
                let half = size.map(|n| n / 2);
                assert_eq!((small.unwrap().size, fitted.size), (half, size.map(|n| n * 48 / 128)), "{how}");
                // The decoder's own numbers: the brightest corner is white, then green, red and blue.
                let own = own.unwrap();
                assert_eq!(own.size, size, "{how}");
                let luma = [(8, 8), (size[0] - 9, 8), (8, size[1] - 9), (size[0] - 9, size[1] - 9)].map(|(x, y)| own.bytes[y * size[0] + x]);
                let rank = |of: [bool; 3]| [blue, red, green, white].iter().position(|c| *c == of).unwrap();
                let mut order = [0, 1, 2, 3];
                order.sort_by_key(|&i| luma[i]);
                assert_eq!(order.map(|i| rank(shown[i])), [0, 1, 2, 3], "{how}: {luma:?}");
                // And its colours are turned with it: blue's pair is far from grey in the first number.
                let pairs = own.bytes[size[0] * size[1]..].as_chunks::<2>().0;
                let bluest = shown.iter().position(|c| *c == blue).unwrap();
                let (x, y) = [(4, 4), (half[0] - 5, 4), (4, half[1] - 5), (half[0] - 5, half[1] - 5)][bluest];
                assert!(pairs[y * half[0] + x][0] > 200, "{how}: {:?}", pairs[y * half[0] + x]);
            }
            #[cfg(windows)]
            check(mp4_first_frame(&turned(include_bytes!("../testdata/four-corners-full-range.mp4")), &|f| f.picture()).unwrap().unwrap(), "Windows' converter");
            #[cfg(target_os = "linux")]
            match mp4_first_frame(&file, &|f| f.picture()) {
                Ok(first) => check(first.unwrap(), "GStreamer"),
                Err(e) => eprintln!("skipping the Linux decode assertions: {e}"),
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_format_goes_by_its_name() {
        assert_eq!(format_name(*b"HEVC"), "HEVC (H.265)");
        assert_eq!(format_name(*b"hvc1"), "HEVC (H.265)");
        assert_eq!(format_name(*b"AV01"), "AV1");
        assert_eq!(format_name(*b"mp4v"), "MP4V");
        assert_eq!(format_name([0, 0, 0, 1]), "?");
    }

    #[cfg(windows)]
    #[test]
    fn sound_that_changes_goes_on_as_it_started() {
        // Twice the rate and both channels alike; the other way round, the middle of the two.
        assert_eq!(in_format(&[0.0, 1.0], (1, 24000), (2, 48000)), [0.0, 0.0, 0.5, 0.5, 1.0, 1.0, 1.0, 1.0]);
        assert_eq!(in_format(&[0.0, 1.0, 0.5, 0.5, 1.0, 0.0, 0.5, 0.5], (2, 48000), (1, 24000)), [0.5, 0.5]);
        assert_eq!(in_format(&[0.25, -0.25], (2, 48000), (6, 48000)), [0.25, -0.25, -0.25, -0.25, -0.25, -0.25]);
        assert!(in_format(&[], (1, 24000), (2, 48000)).is_empty());
    }

    /// (Linux) Timestamps turn into the 100 ns units the player counts in,
    /// and a downloaded copy's path into the URI its source reads.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_time_and_uri_conversion() {
        assert_eq!(gst_to_100ns(1_500_000_000), 15_000_000);
        assert_eq!(gst_from_100ns(15_000_000), 1_500_000_000);
        assert_eq!(gst_from_100ns(-5), 0);
        assert!(gst_from_100ns(i64::MAX) < u64::MAX);
        assert_eq!(gst_uri("https://cdn.example/x.mp4?token=a&b=c"), "https://cdn.example/x.mp4?token=a&b=c");
        assert_eq!(gst_uri("/tmp/a video.mp4"), "file:///tmp/a%20video.mp4");
    }

    /// (Linux) The 64×64 fixture decodes to a clip and to a first frame.
    /// Where the machine has no GStreamer decoders the decode simply fails,
    /// and the test says so instead of failing with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_clip_and_still_decode_from_the_fixture() {
        let bytes = include_bytes!("../testdata/video-and-four-audio-tracks-third-enabled.mp4");
        match decode_mp4(bytes, (400, 300, 150)) {
            Ok(clip) => {
                assert!(clip.len() >= 1);
                assert_eq!(clip.image(0).size, [64, 64]);
                assert!(clip.ends_ms.last().is_some_and(|&last| last > 0));
            }
            Err(e) => {
                eprintln!("skipping the Linux decode assertions: {e}");
                return;
            }
        }
        let still = mp4_first_frame(bytes, &|f| fit_within(f, 256, 256)).unwrap().expect("a first frame");
        assert_eq!(still.size, [64, 64]);
    }

    /// (Linux) Sound decodes from the same bytes: one format reported once,
    /// then plain samples with their timestamps.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_sound_decodes_from_the_fixture() {
        let bytes = include_bytes!("../testdata/two-audio-tracks-first-enabled.mp4");
        let mut heard = None;
        let mut chunks = 0usize;
        let deadline = Instant::now() + Duration::from_secs(30);
        let heard_all = mp4_audio_stream(MediaSrc::Bytes(bytes), &mut || None, &mut |ch, rate| heard = Some((ch, rate)), &mut |ts, pcm| {
            // An empty chunk asks whether to keep waiting (for the first
            // sound, or for a replay after the end).
            if pcm.is_empty() {
                return chunks == 0 && Instant::now() < deadline;
            }
            assert!(ts >= 0);
            chunks += 1;
            chunks < 3
        });
        match heard_all {
            Ok(true) => {
                let (channels, rate) = heard.expect("a sound format");
                assert_eq!(channels, 1);
                // The first track `decodebin` exposes (Windows picks the
                // file's enabled one; see the test above).
                assert!(rate == 22050 || rate == 44100, "rate {rate}");
                assert!(chunks >= 1);
            }
            other => eprintln!("skipping the Linux audio assertions: {other:?}"),
        }
    }

    #[test]
    fn see_through_frames_keep_their_alpha() {
        let (w, h) = (6usize, 4usize);
        let pixels: Vec<egui::Color32> = (0..w * h).map(|i| if i % 3 == 0 { egui::Color32::TRANSPARENT } else { egui::Color32::from_rgb(200, 40, 40) }).collect();
        let back = Packed::pack(&ColorImage { size: [w, h], pixels: pixels.clone() }).unpack();
        for (a, b) in pixels.iter().zip(&back.pixels) {
            assert_eq!(a.a(), b.a());
            // (Premultiplied: a clear pixel has no colour left.)
            assert!(b.r() <= b.a() && b.g() <= b.a() && b.b() <= b.a());
        }
        // A long clip keeps at most the frames asked for, and its full length.
        let mut c = Collected::default();
        for _ in 0..10 {
            c.push(ColorImage::new([4, 4], egui::Color32::RED), 100);
        }
        let clip = c.into_clip(4).unwrap();
        assert_eq!((clip.len(), clip.ends_ms.last().copied()), (4, Some(1000)));
    }

    /// Bytes that look like none, the same ones every time.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 7u32;
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        };
        // (Black and white too, where sums run over.)
        (0..len).map(|_| if next() < 64 { next() / 128 * 255 } else { next() }).collect()
    }

    /// Frames are packed and unpacked many pixels at a time. Here they are
    /// done one by one: the same, for every size and with see-through ones.
    #[test]
    fn frames_are_packed_as_one_pixel_at_a_time_would_be() {
        fn pack(img: &ColorImage) -> Vec<u8> {
            let [w, h] = img.size;
            let px = |x: usize, y: usize| img.pixels[y * w + x].to_array().map(|v| v as i32);
            let byte = |v: i32| v.clamp(0, 255) as u8;
            let (mut data, mut us, mut vs) = (Vec::new(), Vec::new(), Vec::new());
            for y in 0..h {
                for x in 0..w {
                    let [r, g, b, _] = px(x, y);
                    data.push(byte((77 * r + 150 * g + 29 * b) >> 8));
                    if x % 2 == 0 && y % 2 == 0 {
                        // The up to four pixels it covers.
                        let covered: Vec<[i32; 4]> = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)].into_iter().filter(|(x, y)| *x < w && *y < h).map(|(x, y)| px(x, y)).collect();
                        let [r, g, b] = [0, 1, 2].map(|i| covered.iter().map(|p| p[i]).sum::<i32>() / covered.len() as i32);
                        us.push(byte(((-43 * r - 85 * g + 128 * b) >> 8) + 128));
                        vs.push(byte(((128 * r - 107 * g - 21 * b) >> 8) + 128));
                    }
                }
            }
            let alphas: Vec<u8> = img.pixels.iter().map(|p| p.a()).collect();
            let see_through = alphas.iter().any(|a| *a < 255);
            [data, us, vs, if see_through { alphas } else { Vec::new() }].concat()
        }
        fn unpack(packed: &Packed) -> Vec<egui::Color32> {
            let (w, h, data) = (packed.w, packed.h, &packed.data);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let byte = |v: i32| v.clamp(0, 255) as u8;
            (0..w * h)
                .map(|i| {
                    let pair = i / w / 2 * cw + i % w / 2;
                    let [l, u, v] = [i, w * h + pair, w * h + cw * ch + pair].map(|at| data[at] as i32);
                    let (u, v) = (u - 128, v - 128);
                    let rgb = [l + ((359 * v) >> 8), l - ((88 * u + 183 * v) >> 8), l + ((454 * u) >> 8)].map(byte);
                    let a = data.get(w * h + 2 * cw * ch + i).copied().unwrap_or(255);
                    let [r, g, b] = rgb.map(|v| v.min(a));
                    egui::Color32::from_rgba_premultiplied(r, g, b, a)
                })
                .collect()
        }
        for [w, h] in [[1, 1], [2, 1], [1, 2], [3, 3], [16, 2], [17, 4], [33, 7], [64, 40], [131, 9]] {
            for see_through in [false, true] {
                let bytes = noise(w * h * 4);
                let pixels = bytes.as_chunks::<4>().0.iter().map(|&[r, g, b, a]| {
                    let a = if see_through { a } else { 255 };
                    egui::Color32::from_rgba_premultiplied(r.min(a), g.min(a), b.min(a), a)
                });
                let img = ColorImage { size: [w, h], pixels: pixels.collect() };
                let packed = Packed::pack(&img);
                assert_eq!(packed.data[..], pack(&img)[..], "{w}x{h}, see-through: {see_through}");
                let back = packed.unpack();
                assert_eq!((back.size, back.pixels), ([w, h], unpack(&packed)), "{w}x{h}, see-through: {see_through}");
            }
        }
        // (No picture at all is one too.)
        assert!(Packed::pack(&ColorImage::default()).unpack().pixels.is_empty());
    }

    /// The same for a video's rows, wherever they start and end.
    #[cfg(windows)]
    #[test]
    fn video_rows_are_converted_as_one_pixel_at_a_time_would_be() {
        for (matrix, full_range) in [(1, false), (2, false), (1, true), (2, true), (4, false)] {
            let yuv = YuvToRgb::new(matrix, full_range, [640, 480]);
            for len in (0..40).chain([127, 128, 129]) {
                for odd in [0usize, 1] {
                    let bytes = noise(len + (len + odd).div_ceil(2) * 2);
                    let (luma, chroma) = bytes.split_at(len);
                    let want: Vec<u8> = (0..len)
                        .flat_map(|x| {
                            let pair = &chroma[(x + odd) / 2 * 2..][..2];
                            let (c, d, e) = (yuv.y * (luma[x] as i32 - yuv.black), pair[0] as i32 - 128, pair[1] as i32 - 128);
                            let px8 = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
                            [px8(c + yuv.rv * e), px8(c - yuv.gu * d - yuv.gv * e), px8(c + yuv.bu * d), 255]
                        })
                        .collect();
                    let mut got = vec![0; len * 4];
                    yuv.row(luma, chroma, odd, &mut got);
                    assert_eq!(got, want, "{len} pixels, odd: {odd}");
                }
            }
        }
    }

    #[test]
    fn long_animations_store_only_the_frames_they_keep() {
        use image::{codecs::gif::GifEncoder, Delay, Frame, Rgba, RgbaImage};
        let mut gif = Vec::new();
        GifEncoder::new(&mut gif)
            .encode_frames((0..10u8).map(|i| Frame::from_parts(RgbaImage::from_pixel(4, 4, Rgba([i * 20, 0, 0, 255])), 0, 0, Delay::from_numer_denom_ms(100, 1))))
            .unwrap();
        assert_eq!(gif_frame_count(&gif), Some(10));
        // At most 4 frames: every third (0, 3, 6, 9), each showing for as long
        // as the frames it stands for, as when all ten were kept and thinned.
        let clip = decode_gif(&gif, (400, 300, 4)).unwrap();
        assert_eq!(clip.ends_ms, vec![300, 600, 900, 1000]);
        let reds: Vec<i32> = (0..clip.len()).map(|i| clip.image(i).pixels[0].r() as i32).collect();
        assert_eq!(reds.len(), 4);
        for (red, want) in reds.iter().zip([0, 60, 120, 180]) {
            assert!((red - want).abs() <= 2, "{reds:?}");
        }
        // A file whose frame count can't be read is thinned at the end, the same.
        let mut c = Collected::expecting(None, 30, 4);
        for i in 0..10u8 {
            c.push(ColorImage::new([4, 4], egui::Color32::from_rgb(i * 20, 0, 0)), 100);
        }
        let thinned = c.into_clip(4).unwrap();
        assert_eq!(thinned.ends_ms, clip.ends_ms);
        assert_eq!((0..4).map(|i| thinned.image(i).pixels[0].r()).collect::<Vec<_>>(), vec![0, 60, 120, 180]);
        // Cut short or not a GIF: no count.
        assert_eq!(gif_frame_count(&gif[..gif.len() / 2]), None);
        assert_eq!(gif_frame_count(b"GIF89a"), None);
    }

    #[test]
    fn webp_and_apng_frame_counts_come_from_their_chunks() {
        let chunk = |kind: &[u8], data: &[u8]| {
            let mut c = [kind, &(data.len() as u32).to_le_bytes()[..], data].concat();
            if data.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let body = [b"WEBP".to_vec(), chunk(b"VP8X", &[0; 10]), chunk(b"ANIM", &[0; 6]), chunk(b"ANMF", &[0; 17]), chunk(b"ANMF", &[0; 16]), chunk(b"ANMF", &[0; 3])].concat();
        let webp = [b"RIFF".to_vec(), (body.len() as u32).to_le_bytes().to_vec(), body].concat();
        assert_eq!(webp_frame_count(&webp), Some(3));
        let still = [b"RIFF".to_vec(), 14u32.to_le_bytes().to_vec(), b"WEBP".to_vec(), chunk(b"VP8 ", &[0; 2])].concat();
        assert_eq!(webp_frame_count(&still), Some(1));

        let png_chunk = |kind: &[u8], data: &[u8]| [&(data.len() as u32).to_be_bytes()[..], kind, data, &[0u8; 4][..]].concat();
        let sig = b"\x89PNG\r\n\x1a\n".to_vec();
        let apng = [sig.clone(), png_chunk(b"IHDR", &[0; 13]), png_chunk(b"acTL", &[0, 0, 0, 42, 0, 0, 0, 0]), png_chunk(b"IDAT", &[0; 5])].concat();
        assert_eq!(apng_frame_count(&apng), Some(42));
        let png = [sig, png_chunk(b"IHDR", &[0; 13]), png_chunk(b"IDAT", &[0; 5])].concat();
        assert_eq!(apng_frame_count(&png), None);
    }

    #[test]
    #[cfg(windows)]
    fn mp4_clips_store_only_the_frames_they_keep() {
        let mp4_box = |kind: &[u8], parts: &[&[u8]]| {
            let body = parts.concat();
            [&(body.len() as u32 + 8).to_be_bytes()[..], kind, &body].concat()
        };
        let hdlr = |kind: &[u8]| mp4_box(b"hdlr", &[&[0; 8], kind, &[0; 13]]);
        let stbl = mp4_box(b"stbl", &[&mp4_box(b"stsd", &[&[0; 8]]), &mp4_box(b"stsz", &[&[0; 8], &10u32.to_be_bytes(), &[0; 40]])]);
        let video = mp4_box(b"trak", &[&mp4_box(b"tkhd", &[&[0; 84]]), &mp4_box(b"mdia", &[&mp4_box(b"mdhd", &[&[0; 24]]), &hdlr(b"vide"), &mp4_box(b"minf", &[&stbl])])]);
        let sound = mp4_box(b"trak", &[&mp4_box(b"mdia", &[&hdlr(b"soun"), &mp4_box(b"minf", &[&stbl])])]);
        let moov = mp4_box(b"moov", &[&mp4_box(b"mvhd", &[&[0; 100]]), &sound, &video]);
        let mp4 = [mp4_box(b"ftyp", &[b"isom", &[0; 4]]), moov.clone(), mp4_box(b"mdat", &[&[0; 64]])].concat();
        assert_eq!(mp4_frame_count(&mp4), Some(10));
        assert_eq!(mp4_frame_count(&mp4[..mp4.len() - moov.len() / 2 - 72]), None);
        assert_eq!(mp4_frame_count(b"not a video"), None);

        // Ten frames 100 ms apart, at most four kept: storing only every
        // third (as `decode_mp4` does when the file gives the count) makes
        // the same clip as storing all ten and thinning at the end.
        let frame = |i: usize| Packed::pack(&ColorImage::new([4, 4], egui::Color32::from_rgb(i as u8 * 20, 0, 0)));
        let clip = |kept: &[usize]| {
            let mut frames = Frames::default();
            for &i in kept {
                frames.push(frame(i));
            }
            let times: Vec<i64> = kept.iter().map(|&i| i as i64 * 1_000_000).collect();
            let stamps: Vec<i64> = (0..10).map(|i| i * 1_000_000).collect();
            clip_from_frames(frames, &times, &stamps, 4).unwrap()
        };
        let all = clip(&(0..10).collect::<Vec<_>>());
        let stored = clip(&[0, 3, 6, 9]);
        assert_eq!(all.ends_ms, vec![300, 600, 900, 1000]);
        assert_eq!(stored.ends_ms, all.ends_ms);
        let bytes = |c: &Clip| (0..c.len()).map(|i| c.packed.with_frame(i, |p| p.data.to_vec())).collect::<Vec<_>>();
        assert_eq!(bytes(&stored), bytes(&all));
        assert_eq!(bytes(&all), [0, 3, 6, 9].map(|i| frame(i).data.to_vec()));
    }

    #[test]
    fn packed_frames_round_trip_closely() {
        // A smooth gradient (odd size, to cover the edge samples).
        let (w, h) = (9usize, 7usize);
        let pixels: Vec<egui::Color32> = (0..w * h).map(|i| (i % w, i / w)).map(|(x, y)| egui::Color32::from_rgb((x * 6) as u8, 200 - (y * 6) as u8, 40 + (x + y) as u8)).collect();
        let img = ColorImage { size: [w, h], pixels };
        let packed = Packed::pack(&img);
        assert_eq!(packed.data.len(), w * h + 2 * 5 * 4);
        let back = packed.unpack();
        assert_eq!(back.size, [w, h]);
        for (a, b) in img.pixels.iter().zip(&back.pixels) {
            for (x, y) in [(a.r(), b.r()), (a.g(), b.g()), (a.b(), b.b())] {
                assert!((x as i32 - y as i32).abs() <= 12, "{a:?} vs {b:?}");
            }
        }
        // Grey stays grey.
        let grey = ColorImage { size: [2, 2], pixels: vec![egui::Color32::from_gray(128); 4] };
        let back = Packed::pack(&grey).unpack();
        assert!(back.pixels.iter().all(|p| (p.r() as i32 - 128).abs() <= 2 && p.r() == p.g() && p.g() == p.b()));
    }

    /// egui 0.29's own test for "this is a GIF, I'll play it" (`is_gif_uri`).
    fn egui_plays(uri: &str) -> bool {
        uri.ends_with(".gif") || uri.contains(".gif#")
    }

    #[test]
    fn frame_uris_never_look_like_gifs_to_egui() {
        for url in [
            "https://a/x.gif",
            "https://a/x.gif#anim",
            "https://a/x.gif?size=96",
            "https://a/x.gif?size=96#anim",
            "https://a/p?u=x.gif",
            "https://a/x.png#.gif",
            "https://a/x.png#a.gif#b",
            "bytes://upload/1/x.gif",
            "https://a/x.mp4",
        ] {
            let key = clip_key(url);
            let frame = format!("{key}{FRAME_TAG}12");
            assert!(!egui_plays(&frame), "{frame}");
            assert_eq!(split_frame_uri(&frame), Some((key.as_ref(), 12)), "{url}");
            // A key is its own key, and its file is the address it came from.
            assert_eq!(clip_key(&key), key, "{url}");
            assert_eq!(clip_source(&key), url.split('#').next().unwrap(), "{url}");
        }
        // Nothing is touched that didn't need it.
        assert!(matches!(clip_key("https://a/x.gif?size=96"), std::borrow::Cow::Borrowed(_)));
        assert!(matches!(clip_key("https://a/x.mp4#anim"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn effect_layers_decode_at_card_size() {
        let url = "https://cdn.discordapp.com/assets/collectibles/effect.png";
        // Rounded up to 64 px, never past the usual limit.
        let key = effect_key(url, 300.0);
        assert_eq!(key, format!("{url}#{EFFECT_TAG}320"));
        assert_eq!(effect_key(url, 290.0), key);
        assert_eq!(decode_limits_within(&key, EFFECT_MAX), (320, EFFECT_MAX.1, MAX_FRAMES));
        assert_eq!(decode_limits_within(&effect_key(url, 4000.0), EFFECT_MAX).0, EFFECT_MAX.0);
        assert_eq!(decode_limits_within(&effect_key(url, 0.0), EFFECT_MAX).0, 64);
        // A layer without the tag (avatar decorations) keeps the usual limits.
        assert_eq!(decode_limits_within(url, EFFECT_MAX), (EFFECT_MAX.0, EFFECT_MAX.1, MAX_FRAMES));
        // The file is still the layer's own address, and frames find their clip.
        assert_eq!(clip_key(&key), key);
        assert_eq!(clip_source(&key), url);
        let frame = format!("{key}{FRAME_TAG}12");
        assert_eq!(split_frame_uri(&frame), Some((key.as_str(), 12)));
    }

    #[test]
    fn clips_decode_for_their_place_on_screen() {
        // Up to Discord's 400×300 the clip is the one everything shares.
        let (clip, gif) = ("https://media.example/a.mp4", "https://a/x.gif");
        assert_eq!(shown_key(clip, 400.0, 225.0), clip);
        assert_eq!(decode_limits(clip), (400, 300, MAX_FRAMES));
        // On a screen at 125 %: as many pixels as it covers.
        let key = shown_key(clip, 500.0, 281.25);
        assert_eq!(decode_limits(&key), (500, 282, MAX_FRAMES));
        assert_eq!(clip_source(&key), clip);
        // A large one keeps its shape, with a bound on its pixels.
        let (w, h, _) = decode_limits(&shown_key(clip, 1600.0, 900.0));
        assert!(w * h <= 260_000 && (w as f32 / h as f32 - 16.0 / 9.0).abs() < 0.02, "{w}x{h}");
        // A GIF file's key: found again, and never one egui plays itself.
        let key = shown_key(gif, 500.0, 400.0);
        let key = clip_key(&key);
        assert_eq!(decode_limits_within(&key, EFFECT_MAX), (500, 400, MAX_FRAMES));
        assert_eq!(clip_source(&key), gif);
        assert!(!egui_plays(&format!("{key}{FRAME_TAG}3")));
        assert_eq!(clip_key(&key), key);
    }

    #[test]
    fn another_size_stands_in_until_a_clip_is_decoded() {
        let loader = VideoLoader::default();
        let clip = "https://media.example/a.mp4";
        let large = shown_key(clip, 600.0, 338.0).into_owned();
        assert_eq!(loader.other_size(&large), None);
        let ready = || State::Ready(Arc::new(Clip { frames: Vec::new(), packed: Frames::default(), ends_ms: vec![10] }), Instant::now());
        for key in [format!("{clip}?x"), format!("{clip}#{THUMB_TAG}64x64"), large.clone()] {
            loader.clips.lock().unwrap().insert(key, ready());
        }
        assert_eq!(loader.other_size(&large), None, "another file, a picker's tile and the clip itself don't count");
        loader.clips.lock().unwrap().insert(clip.into(), ready());
        assert_eq!(loader.other_size(&large).as_deref(), Some(clip));
        assert_eq!(loader.other_size(clip), Some(large));
    }

    #[test]
    fn frames_come_back_exactly_in_any_order() {
        // Frames that change a little each time, one of them see-through (so
        // bigger: stored whole, and the one after it too), more than
        // `WHOLE_EVERY` of them.
        let n = WHOLE_EVERY * 2 + 5;
        let frame = |i: usize| {
            let a = if i == 20 { 128 } else { 255 };
            let pixels = (0..64).map(|p| egui::Color32::from_rgba_premultiplied(((p + i) % 50) as u8, (i * 3) as u8, 7, a)).collect();
            Packed::pack(&ColorImage { size: [8, 8], pixels })
        };
        let mut frames = Frames::default();
        for i in 0..n {
            frames.push(frame(i));
        }
        let whole: Vec<usize> = (0..n).filter(|&i| !frames.stored[i].diff).collect();
        assert_eq!(whole, [0, 20, 21, WHOLE_EVERY, WHOLE_EVERY * 2]);
        for i in [0, 1, 2, 40, 39, 20, 21, n - 1, 5, n + 3] {
            assert_eq!(frames.with_frame(i, |p| p.data.to_vec()), frame(i.min(n - 1)).data.to_vec(), "frame {i}");
        }
        let thinned = frames.finish(3);
        assert_eq!(thinned.len(), n.div_ceil(3));
        for (k, i) in (0..n).step_by(3).enumerate() {
            assert_eq!(thinned.with_frame(k, |p| p.data.to_vec()), frame(i).data.to_vec(), "kept frame {k}");
        }
        // Kept all in one block, the same frames come back.
        let mut frames = Frames::default();
        for i in 0..n {
            frames.push(frame(i));
        }
        let size = frames.stored.iter().map(|s| s.lz4_len).sum::<usize>();
        let one = frames.finish(1);
        assert_eq!(one.bytes.len(), size);
        for i in [3, 0, n - 1, 33, 32, 20] {
            assert_eq!(one.with_frame(i, |p| p.data.to_vec()), frame(i).data.to_vec(), "frame {i} from the block");
        }
    }

    #[test]
    fn shrinking_gives_the_pixels_image_gives() {
        for (from, to) in [([640, 640], [288, 288]), ([498, 280], [288, 161]), ([401, 7], [400, 6]), ([33, 900], [10, 288]), ([5, 5], [1, 1])] {
            // Noisy colour and alpha, so every weight shows.
            let px: Vec<u8> = (0..from[0] * from[1] * 4).map(|i| (i * 7919 % 251) as u8 ^ (i / 13) as u8).collect();
            let img = image::RgbaImage::from_raw(from[0] as u32, from[1] as u32, px.clone()).unwrap();
            let theirs = image::imageops::resize(&img, to[0] as u32, to[1] as u32, image::imageops::FilterType::Triangle).into_raw();
            assert!(super::shrink_rgba(&px, from, to) == theirs, "{from:?} → {to:?}");
        }
    }

    #[test]
    fn thumbnails_from_rows_are_image_s_own() {
        for (from, max) in [([640, 640], 256), ([498, 280], 256), ([300, 900], 256), ([257, 3], 256)] {
            let px: Vec<u8> = (0..from[0] * from[1] * 4).map(|i| (i * 7919 % 251) as u8 ^ (i / 13) as u8).collect();
            let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(from[0] as u32, from[1] as u32, px.clone()).unwrap());
            let theirs = img.thumbnail(max, max).into_rgba8();
            let row = |y: usize, out: &mut [u8]| out.copy_from_slice(&px[y * from[0] * 4..][..from[0] * 4]);
            let ours = FrameRows { size: from, turns: 0, at: 0, row: &row, nv12: None }.thumbnail(max).unwrap();
            assert_eq!(ours.size, [theirs.width() as usize, theirs.height() as usize], "{from:?}");
            assert!(ours.pixels == crate::net_images::rgba_into_image(ours.size, theirs.into_raw()).pixels, "{from:?}");
        }
        assert!(FrameRows { size: [256, 10], turns: 0, at: 0, row: &|_, _| {}, nv12: None }.thumbnail(256).is_none());
    }

    #[test]
    fn big_blocks_are_memory_of_their_own() {
        let mut block = Block::default();
        let piece: Vec<u8> = (0..MAPPED_FROM / 4).map(|i| (i % 251) as u8).collect();
        for _ in 0..3 {
            block.extend(&piece);
        }
        assert!(matches!(block, Block::Heap(_)));
        block.extend(&piece);
        assert!(matches!(block, Block::Mapped(_)));
        // Past its room, it moves to a bigger mapping, bytes and all.
        let big = vec![7; MAPPING_ROOM];
        block.extend(&big);
        assert!(matches!(&block, Block::Mapped(m) if m.room >= MAPPING_ROOM + MAPPED_FROM));
        assert_eq!(block.len(), MAPPED_FROM + MAPPING_ROOM);
        assert!(block[..MAPPED_FROM].chunks(piece.len()).all(|c| c == piece));
        assert!(block[MAPPED_FROM..].iter().all(|&b| b == 7));
        // Given back from another thread, as clips are.
        std::thread::spawn(move || drop(block)).join().unwrap();
    }
}
