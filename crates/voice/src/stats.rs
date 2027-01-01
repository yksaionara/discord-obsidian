// RustCord's own (MIT OR Apache-2.0, like the rest of this crate). See crates/voice/NOTICE.md.
//! Go Live statistics: lock-free totals written by the media threads, turned into ~1 s
//! rates only when the application asks (so a stopped stream decays to zero by itself).
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// What is decoding (watching) or encoding (streaming).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Engine {
    Unknown = 0,
    MediaFoundationHardware = 1,
    MediaFoundation = 2,
    OpenH264 = 3,
    /// NVIDIA's encoder: called directly on Windows, GStreamer's `nvh264enc` on Linux.
    Nvenc = 4,
    /// Linux Go Live on an Intel or AMD GPU (GStreamer's VA-API encoders).
    VaApi = 5,
    /// A Mac's video hardware.
    VideoToolbox = 6,
}
impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "",
            Self::MediaFoundationHardware => "Media Foundation (hardware)",
            Self::MediaFoundation => "Media Foundation",
            Self::OpenH264 => "OpenH264",
            Self::Nvenc => "NVENC (hardware)",
            Self::VaApi => "VA-API (hardware)",
            Self::VideoToolbox => "VideoToolbox (hardware)",
        }
    }
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::MediaFoundationHardware,
            2 => Self::MediaFoundation,
            3 => Self::OpenH264,
            4 => Self::Nvenc,
            5 => Self::VaApi,
            6 => Self::VideoToolbox,
            _ => Self::Unknown,
        }
    }
}

/// Rates are measured over the newest snapshot at least this old.
const WINDOW: Duration = Duration::from_secs(1);
/// Shorter spans than this are too noisy; the previous rate is reported instead.
const MIN_SPAN: Duration = Duration::from_millis(250);
/// Snapshots are taken at most this often, which bounds the history.
const SPACING: Duration = Duration::from_millis(100);
const MAX_SNAPSHOTS: usize = 32;

#[derive(Clone, Copy)]
struct Snapshot {
    at: Instant,
    frames: u64,
    bytes: u64,
}

#[derive(Default)]
struct Rates {
    history: VecDeque<Snapshot>,
    fps: f32,
    kbps: u32,
}

/// What there is to say about your own stream's sound, and what you said to it.
#[derive(Default)]
pub(crate) struct SoundNotices {
    silent: AtomicBool,
    /// The shared program (its process ID) that can't be recorded, until the person has said
    /// whether everything this computer plays is to be heard in its place.
    unheard: AtomicU32,
    /// The program for which it is.
    everything_for: AtomicU32,
}

impl SoundNotices {
    /// Something else is shared from here on: what was to be said about the last is over.
    #[cfg(any(windows, target_os = "macos", test))]
    pub fn anew(&self) {
        self.silent.store(false, Ordering::Relaxed);
        self.unheard.store(0, Ordering::Relaxed);
    }
    /// What this computer plays can't be recorded: the stream has no sound.
    pub fn silent(&self) {
        self.silent.store(true, Ordering::Relaxed);
    }
    /// Whether that has yet to be told.
    pub fn take_silent(&self) -> bool {
        self.silent.swap(false, Ordering::Relaxed)
    }
    /// The shared program `app` can't be recorded: asks what is to be heard, unless that has
    /// been said for this one.
    #[cfg(any(windows, test))]
    pub fn unheard(&self, app: u32) {
        if !self.everything_for(app) {
            self.unheard.store(app, Ordering::Relaxed);
        }
    }
    /// The program to ask about.
    pub fn question(&self) -> Option<u32> {
        Some(self.unheard.load(Ordering::Relaxed)).filter(|&app| app != 0)
    }
    /// The answer for `app`, and only for it: another program may be shared by now.
    pub fn answer(&self, app: u32, everything: bool) {
        if everything {
            self.everything_for.store(app, Ordering::Relaxed);
        }
        let _ = self.unheard.compare_exchange(app, 0, Ordering::Relaxed, Ordering::Relaxed);
    }
    /// Whether everything is to be heard in place of `app`.
    #[cfg(any(windows, test))]
    pub fn everything_for(&self, app: u32) -> bool {
        app != 0 && self.everything_for.load(Ordering::Relaxed) == app
    }
}

/// One stream's counters. Writers only touch atomics; `snapshot` takes a short lock.
#[derive(Default)]
pub(crate) struct Counters {
    width: AtomicU32,
    height: AtomicU32,
    engine: AtomicU8,
    codec: AtomicU8,
    frames: AtomicU64,
    bytes: AtomicU64,
    dropped: AtomicU64,
    late: AtomicU64,
    keyframe_requests: AtomicU64,
    keyframes: AtomicU64,
    /// What came of the share's sound, for the person to know.
    pub sound: Arc<SoundNotices>,
    /// Why the share is captured in a slower way than Windows has, when a setting would help.
    pub held_back: Told,
    rates: Mutex<Rates>,
}

/// A share's [`crate::HeldBack`], told to the application once.
#[derive(Default)]
pub(crate) struct Told(Mutex<(Option<crate::HeldBack>, bool)>);

impl Told {
    pub fn found(&self, why: crate::HeldBack) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0 = Some(why);
    }
    pub fn tell(&self) -> Option<crate::HeldBack> {
        let mut held = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let why = held.0.filter(|_| !held.1);
        held.1 |= why.is_some();
        why
    }
}

#[test]
fn what_holds_a_share_back_is_told_once() {
    let held = Told::default();
    assert_eq!(held.tell(), None);
    for _ in 0..2 {
        held.found(crate::HeldBack::Service);
    }
    assert_eq!(held.tell(), Some(crate::HeldBack::Service));
    held.found(crate::HeldBack::Service);
    assert_eq!(held.tell(), None);
}

impl Counters {
    /// The stream's size as sent, before any display downscale.
    pub fn set_size(&self, width: usize, height: usize) {
        self.width
            .store(u32::try_from(width).unwrap_or(0), Ordering::Relaxed);
        self.height
            .store(u32::try_from(height).unwrap_or(0), Ordering::Relaxed);
    }
    pub fn set_engine(&self, engine: Engine) {
        self.engine.store(engine as u8, Ordering::Relaxed);
    }
    /// What the pictures are in (H.264 until set).
    pub fn set_codec(&self, codec: crate::video_codec::Codec) {
        self.codec.store(codec as u8, Ordering::Relaxed);
    }
    pub fn engine(&self) -> Engine {
        Engine::from_u8(self.engine.load(Ordering::Relaxed))
    }
    /// One picture decoded (watching) or encoded and sent (streaming).
    pub fn frame(&self) {
        self.frames.fetch_add(1, Ordering::Relaxed);
    }
    /// Video bytes received or sent on the wire.
    pub fn bytes(&self, count: usize) {
        self.bytes.fetch_add(count as u64, Ordering::Relaxed);
    }
    pub fn dropped(&self, count: u64) {
        if count != 0 {
            self.dropped.fetch_add(count, Ordering::Relaxed);
        }
    }
    pub fn late(&self, count: u64) {
        self.late.fetch_add(count, Ordering::Relaxed);
    }
    /// A viewer asked for a keyframe (streaming), or RustCord asked a streamer (watching).
    pub fn keyframe_request(&self) {
        self.keyframe_requests.fetch_add(1, Ordering::Relaxed);
    }
    /// A keyframe was sent (streaming).
    pub fn keyframe(&self) {
        self.keyframes.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> crate::StreamStats {
        self.snapshot_at(Instant::now())
    }

    fn snapshot_at(&self, now: Instant) -> crate::StreamStats {
        let current = Snapshot {
            at: now,
            frames: self.frames.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
        };
        let (fps, kbps) = {
            let mut rates = self
                .rates
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rates.update(current);
            (rates.fps, rates.kbps)
        };
        crate::StreamStats {
            codec: crate::video_codec::Codec::from_u8(self.codec.load(Ordering::Relaxed)).name(),
            width: self.width.load(Ordering::Relaxed),
            height: self.height.load(Ordering::Relaxed),
            fps,
            bitrate_kbps: kbps,
            engine: self.engine().name(),
            dropped: self.dropped.load(Ordering::Relaxed),
            late: self.late.load(Ordering::Relaxed),
            keyframe_requests: self.keyframe_requests.load(Ordering::Relaxed),
            keyframes: self.keyframes.load(Ordering::Relaxed),
        }
    }
}

impl Rates {
    fn update(&mut self, current: Snapshot) {
        // The newest snapshot at least a window old is the base; older ones are useless.
        let base = self
            .history
            .iter()
            .rposition(|old| current.at.saturating_duration_since(old.at) >= WINDOW)
            .unwrap_or(0);
        self.history.drain(..base);
        if let Some(base) = self.history.front().copied() {
            let span = current.at.saturating_duration_since(base.at);
            if span >= MIN_SPAN {
                let seconds = span.as_secs_f64();
                self.fps = (current.frames.saturating_sub(base.frames) as f64 / seconds) as f32;
                self.kbps = (current.bytes.saturating_sub(base.bytes) as f64 * 8.0
                    / 1000.0
                    / seconds)
                    .min(f64::from(u32::MAX)) as u32;
            }
        }
        if self
            .history
            .back()
            .is_none_or(|last| current.at.saturating_duration_since(last.at) >= SPACING)
        {
            if self.history.len() >= MAX_SNAPSHOTS {
                self.history.pop_front();
            }
            self.history.push_back(current);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_shared_only_for_the_program_it_was_agreed_for() {
        let notices = SoundNotices::default();
        assert!(!notices.everything_for(0) && notices.question().is_none());
        notices.unheard(7);
        assert_eq!(notices.question(), Some(7));
        assert!(!notices.everything_for(7));
        // Another program is shared while the question is open: the answer isn't for that one.
        notices.anew();
        assert!(notices.question().is_none());
        notices.unheard(8);
        notices.answer(7, true);
        assert_eq!(notices.question(), Some(8));
        assert!(notices.everything_for(7) && !notices.everything_for(8));
        notices.answer(8, false);
        assert!(notices.question().is_none() && !notices.everything_for(8));
        // Back to the first one, whose answer is known.
        notices.anew();
        notices.unheard(7);
        assert!(notices.question().is_none() && notices.everything_for(7));
    }

    #[test]
    fn a_stream_without_sound_is_told_once() {
        let notices = SoundNotices::default();
        assert!(!notices.take_silent());
        notices.silent();
        assert!(notices.take_silent() && !notices.take_silent());
        notices.silent();
        notices.anew();
        assert!(!notices.take_silent());
    }

    #[test]
    fn rates_average_about_a_second_and_decay_when_the_stream_stops() {
        let counters = Counters::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        counters.set_size(2560, 1440);
        counters.set_engine(Engine::MediaFoundationHardware);
        let first = counters.snapshot_at(at(0));
        assert_eq!(
            (first.codec, first.width, first.height, first.fps, first.bitrate_kbps),
            ("H264", 2560, 1440, 0.0, 0)
        );
        assert_eq!(first.engine, "Media Foundation (hardware)");
        // 60 pictures of 25 kB per second (12 Mbit/s), polled every frame by the UI.
        for frame in 1..=120u64 {
            counters.frame();
            counters.bytes(25_000);
            let stats = counters.snapshot_at(at(frame * 1000 / 60));
            if frame >= 60 {
                assert!((stats.fps - 60.0).abs() < 1.5, "{frame}: {}", stats.fps);
                assert!(
                    (11_700..=12_300).contains(&stats.bitrate_kbps),
                    "{frame}: {}",
                    stats.bitrate_kbps
                );
            }
        }
        let held = counters
            .rates
            .lock()
            .unwrap()
            .history
            .len();
        assert!(held <= 12, "{held}");
        // Nothing new: within a couple of seconds the rates fall to zero.
        let idle = counters.snapshot_at(at(4000));
        assert_eq!((idle.fps, idle.bitrate_kbps), (0.0, 0));
        counters.dropped(3);
        counters.dropped(0);
        counters.keyframe_request();
        counters.keyframe_request();
        counters.keyframe();
        let totals = counters.snapshot_at(at(4100));
        assert_eq!(
            (totals.dropped, totals.keyframe_requests, totals.keyframes),
            (3, 2, 1)
        );
        // A rarely polling application still gets the average since its previous call.
        let sparse = Counters::default();
        sparse.snapshot_at(at(0));
        for _ in 0..90 {
            sparse.frame();
        }
        assert!((sparse.snapshot_at(at(3000)).fps - 30.0).abs() < 0.01);
        assert_eq!(Engine::from_u8(9).name(), "");
    }
}
