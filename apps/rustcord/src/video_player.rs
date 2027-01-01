//! Discord's inline video player, natively: video attachments and embeds that
//! carry a real video file (`embed.video.proxy_url`). Windows' Media
//! Foundation reads the video straight from its address (streaming it, with
//! range requests for seeking), so playback starts without waiting for a
//! download and the file is never held in RustCord's memory. The picture is
//! decoded at real speed on one thread, the sound on another as the audio
//! output asks for it, and kept in step with the picture by its timestamps;
//! play / pause, seeking, mute and a window-filling mode are driven from the
//! chat.
//!
//! One video plays at a time, like Discord.

use crate::audio::AudioPlayer;
use eframe::egui::{self, ColorImage, ImageData};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Largest frame kept (bigger videos are scaled down while decoding), where
/// the renderer doesn't take them as they are (see `FrameRows::video`).
const MAX_W: usize = 1280;
const MAX_H: usize = 720;
/// Decoded sound waiting to be played: this many blocks at most (~0.5 s).
const AUDIO_QUEUE: usize = 24;
/// How far the sound may be from the picture (seconds) before it is put back in step.
const SYNC_SLACK: f64 = 0.15;
/// A video finished / paused this long is suspended: its decoding threads,
/// Windows' decoders and the sound output close, the picture it shows stays
/// (see [`VideoPlayer::suspend`]).
const SUSPEND_FINISHED: Duration = Duration::from_secs(10);
const SUSPEND_PAUSED: Duration = Duration::from_secs(30);

/// A block of decoded sound: (seek generation, where it starts in the video in seconds, samples).
type Block = (u64, f64, Vec<f32>);

#[derive(Default)]
struct Shared {
    /// Newest frame not yet shown.
    frame: Option<ImageData>,
    position: f64,
    duration: Option<f64>,
    loading: bool,
    finished: bool,
    /// A first frame has been shown (the sound may start).
    started: bool,
    error: Option<String>,
    /// The downloaded copy played from, when Windows couldn't stream the
    /// address (kept for a resume, see [`VideoPlayer::resume`]).
    local: Option<String>,
    /// The sound, once its format is known: (channels, rate, blocks).
    audio: Option<(u16, u32, Receiver<Block>)>,
}

#[derive(Default)]
struct Ctl {
    stop: AtomicBool,
    paused: AtomicBool,
    /// Position (seconds) the picture should jump to.
    seek: Mutex<Option<f64>>,
    /// Bumped on every seek: sound decoded for an older position is dropped.
    audio_gen: AtomicU64,
    /// Where the sound should resume: (seconds, generation). Set when the
    /// picture has caught up with a seek, so the two restart together.
    audio_seek: Mutex<Option<(f64, u64)>>,
    /// The picture's clock while it runs: at this instant it was at this
    /// position (seconds). The sound keeps itself in step with it. `None`
    /// while the picture isn't running (loading, paused, seeking, finished).
    clock: Mutex<Option<(Instant, f64)>>,
    /// Bumped (and the waiting threads woken) whenever stop, pause or a
    /// seek changes: a paused or finished video's threads sleep on it
    /// instead of checking back every 10–30 ms.
    wakes: Mutex<u64>,
    woken: Condvar,
}

impl Ctl {
    /// Where the picture is now (seconds), while it is running.
    fn picture_now(&self) -> Option<f64> {
        let (at, secs) = (*self.clock.lock().ok()?)?;
        Some(secs + at.elapsed().as_secs_f64())
    }

    /// Tell the threads that stop, pause or a seek changed.
    fn wake(&self) {
        if let Ok(mut w) = self.wakes.lock() {
            *w = w.wrapping_add(1);
        }
        self.woken.notify_all();
    }

    /// Sleep for as long as `cond` holds, checking it again on every
    /// [`Self::wake`] (and once a second, in case one was missed). `cond`
    /// runs with the wake lock held, so a change made right after it was
    /// checked still wakes the thread.
    fn wait_while(&self, mut cond: impl FnMut() -> bool) {
        let Ok(mut w) = self.wakes.lock() else { return };
        while cond() {
            let seen = *w;
            match self.woken.wait_timeout_while(w, Duration::from_secs(1), |w| *w == seen) {
                Ok((g, _)) => w = g,
                Err(_) => return,
            }
        }
    }

    fn set_clock(&self, clock: Option<(Instant, f64)>) {
        if let Ok(mut c) = self.clock.lock() {
            *c = clock;
        }
    }
}

pub struct VideoState {
    pub playing: bool,
    pub loading: bool,
    pub position: f64,
    pub duration: Option<f64>,
    pub error: Option<String>,
}

pub struct VideoPlayer {
    pub url: String,
    shared: Arc<Mutex<Shared>>,
    ctl: Arc<Ctl>,
    pub texture: Option<egui::TextureHandle>,
    sink: Option<rodio::Player>,
    audio_started: bool,
    pub muted: bool,
    /// The volume slider (0–1); muting leaves it as it is.
    pub volume: f32,
    /// Fill the window (Discord's full-screen button).
    pub fullscreen: bool,
    ctx: egui::Context,
    /// Since when it has been paused or finished (`None` while it plays).
    idle_since: Option<Instant>,
    /// Suspended: nothing runs; what it showed when it stopped, whether it
    /// had played to the end, and its downloaded copy (if any).
    suspended: Option<(VideoState, bool, Option<String>)>,
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.ctl.stop.store(true, Ordering::Relaxed);
        self.ctl.wake();
        if let Some(s) = self.sink.take() {
            s.stop();
        }
    }
}

fn fit(frame: &crate::video::FrameRows) -> ColorImage {
    crate::video::fit_within(frame, MAX_W, MAX_H)
}

/// A frame this late (seconds) isn't shown any more: the next one is nearer
/// to what the sound is at.
const LATE: f64 = 0.08;
/// But the picture never stands still for longer than this (seconds).
const STILL: f64 = 0.25;
/// This far behind (seconds) even so, decoding alone takes too long: the
/// picture jumps ahead to where the sound is.
const TOO_FAR: f64 = 2.0;
/// A frame that took this long (seconds) to come was waited for, not decoded.
const STALL: f64 = 1.0;

/// What to do with a frame that has been decoded.
#[derive(Debug, PartialEq)]
enum Arrival {
    Show,
    /// Not shown: before the place a seek goes to, or too late.
    Skip,
    /// Shown, as the first after a wait for the download.
    Stalled,
}

/// Keeps the picture at real speed. Frames wait for their time; when they
/// come out of the decoder later than that (a 4K or 60 fps recording on a
/// slow processor), late ones are left out, as browsers do. Showing every
/// frame however late made such videos play in slow motion.
struct Pace {
    /// (wall clock, video time) that frames are paced against.
    clock: std::cell::Cell<Option<(Instant, f64)>>,
    /// Frames before this are decoded but not shown (after a seek).
    skip_until: std::cell::Cell<f64>,
    /// The newest frame shown: when, and its time in the video.
    last: std::cell::Cell<Option<(Instant, f64)>>,
    /// When the frame before was done with (`None` after a pause or a seek).
    before: std::cell::Cell<Option<Instant>>,
    duration: std::cell::Cell<Option<f64>>,
    /// How far behind the picture may fall before it jumps ahead.
    patience: std::cell::Cell<f64>,
    jump: std::cell::Cell<Option<f64>>,
    /// The next frame is the first one after a jump.
    jumped: std::cell::Cell<bool>,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            clock: Default::default(),
            skip_until: Default::default(),
            last: Default::default(),
            before: Default::default(),
            duration: Default::default(),
            patience: std::cell::Cell::new(TOO_FAR),
            jump: Default::default(),
            jumped: Default::default(),
        }
    }
}

impl Pace {
    /// The frame for `secs` has come out of the decoder.
    fn arrived(&self, secs: f64, now: Instant) -> Arrival {
        let waited = self.before.take().map_or(0.0, |b| (now - b).as_secs_f64());
        let landed = self.jumped.take();
        if !landed && secs + 0.02 < self.skip_until.get() {
            return Arrival::Skip;
        }
        let Some((t0, s0)) = self.clock.get() else {
            self.clock.set(Some((now, secs)));
            return Arrival::Show;
        };
        if waited > STALL {
            self.clock.set(Some((now, secs)));
            return Arrival::Stalled;
        }
        let behind = (now - t0).as_secs_f64() - (secs - s0);
        if landed {
            // (Landed on a picture already shown, the jump cost time and won
            // none: leave the next one for much later.)
            let forward = secs > self.skip_until.get();
            self.patience.set(if forward { behind + TOO_FAR } else { behind * 2.0 + TOO_FAR });
            if !forward {
                return Arrival::Skip;
            }
        }
        if behind <= LATE {
            self.patience.set(TOO_FAR);
            return Arrival::Show;
        }
        if behind > self.patience.get() {
            // (Not into the last moments: the end is as near.)
            let to = secs + behind;
            if self.duration.get().is_some_and(|d| to < d - 1.0) {
                self.jump.set(Some(to));
                return Arrival::Skip;
            }
            self.patience.set(f64::INFINITY);
        }
        if self.last.get().is_some_and(|(at, _)| (now - at).as_secs_f64() < STILL) {
            Arrival::Skip
        } else {
            Arrival::Show
        }
    }

    /// The frame before the next one is done with.
    fn done(&self, now: Instant) {
        self.before.set(Some(now));
    }

    fn shown(&self, secs: f64, now: Instant) {
        self.last.set(Some((now, secs)));
        self.done(now);
    }

    /// After a pause: the next frame starts the clock again.
    fn restart(&self) {
        self.clock.set(None);
        self.before.set(None);
        self.patience.set(TOO_FAR);
    }

    /// You jumped to `secs`.
    fn sought(&self, secs: f64) {
        self.restart();
        self.skip_until.set(secs);
        self.last.set(None);
        self.jump.set(None);
        self.jumped.set(false);
    }

    /// Where the decoder should jump to, if the picture is too far behind.
    /// The clock runs on: the sound is there already.
    fn jump_ahead(&self) -> Option<f64> {
        let to = self.jump.take()?;
        self.skip_until.set(self.last.get().map_or(0.0, |(_, secs)| secs));
        self.before.set(None);
        self.jumped.set(true);
        Some(to)
    }
}

/// What to do with the next block of sound.
#[derive(Debug, PartialEq)]
enum Step {
    /// In step: play it.
    Play,
    /// The picture is this far (seconds) past the block's start: play only what comes after.
    Skip(f64),
    /// The block is ahead of the picture: silence until its time.
    Wait,
}

/// `behind`: how far the picture is past the block's start (seconds; negative: the block is still to come).
/// Within [`SYNC_SLACK`] the sound simply plays on. Further off, it is put back in step exactly, and
/// `exact` says such a correction is under way (or the sound is just starting): then any gap is closed.
fn step(behind: f64, exact: bool) -> Step {
    let slack = if exact { 0.0 } else { SYNC_SLACK };
    if behind > slack {
        Step::Skip(behind)
    } else if behind < -slack {
        Step::Wait
    } else {
        Step::Play
    }
}

/// The video's sound as an audio source: blocks arrive from the decoding
/// thread; silence while none is ready (never blocking the audio output),
/// and blocks decoded before the latest seek are skipped. It also keeps the
/// sound in step with the picture: what the picture has already passed is
/// cut, and a block that is ahead of it waits for its time.
struct StreamSource {
    rx: Receiver<Block>,
    ctl: Arc<Ctl>,
    current: std::vec::IntoIter<f32>,
    channels: rodio::ChannelCount,
    rate: rodio::SampleRate,
    /// A block that is ahead of the picture, kept until its time.
    held: Option<Block>,
    /// The sound is being put back in step exactly (see [`step`]).
    exact: bool,
    /// The generation of the sound playing.
    gen: u64,
}

impl StreamSource {
    /// A moment of silence, in whole frames so the channels stay in step.
    fn silence(&self) -> std::vec::IntoIter<f32> {
        vec![0.0; self.channels.get() as usize * 256].into_iter()
    }
}

impl Iterator for StreamSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(s) = self.current.next() {
                return Some(s);
            }
            let (gen, at, mut block) = match self.held.take() {
                Some(b) => b,
                None => match self.rx.try_recv() {
                    Ok(b) => b,
                    // Nothing decoded yet: a moment of silence.
                    Err(TryRecvError::Empty) => {
                        self.current = self.silence();
                        continue;
                    }
                    Err(TryRecvError::Disconnected) => return None,
                },
            };
            if gen != self.ctl.audio_gen.load(Ordering::Relaxed) {
                continue;
            }
            // The sound restarts (a seek): line it up exactly.
            if gen != self.gen {
                self.gen = gen;
                self.exact = true;
            }
            // (No clock: the picture isn't running, the sound plays as it comes.)
            match self.ctl.picture_now().map_or(Step::Play, |now| step(now - at, self.exact)) {
                Step::Play => {}
                Step::Skip(secs) => {
                    let frames = (secs * self.rate.get() as f64) as usize;
                    block.drain(..frames.saturating_mul(self.channels.get() as usize).min(block.len()));
                }
                Step::Wait => {
                    self.exact = true;
                    self.held = Some((gen, at, block));
                    self.current = self.silence();
                    continue;
                }
            }
            // A block cut whole: the next ones are cut too, until one reaches the picture.
            self.exact = block.is_empty();
            self.current = block.into_iter();
        }
    }
}

impl rodio::Source for StreamSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

impl VideoPlayer {
    /// Whether RustCord plays videos on this system (not on Macs yet).
    pub const PLAYS: bool = cfg!(any(windows, target_os = "linux"));

    /// Start playing `url`.
    pub fn start(ctx: &egui::Context, url: String, muted: bool, volume: f32) -> Self {
        Self::launch(ctx, url, muted, volume, None, false, None)
    }

    /// Start playing `url` from `at` seconds.
    pub fn start_at(ctx: &egui::Context, url: String, muted: bool, volume: f32, at: f64) -> Self {
        Self::launch(ctx, url, muted, volume, (at > 0.0).then_some(at), false, None)
    }

    /// Start playing `url` (from its downloaded copy `local`, if there is
    /// one), from `at` seconds and paused if asked. The position is set
    /// before the threads start, so the sound never begins from the start.
    fn launch(ctx: &egui::Context, url: String, muted: bool, volume: f32, at: Option<f64>, paused: bool, local: Option<String>) -> Self {
        let shared = Arc::new(Mutex::new(Shared { loading: true, position: at.unwrap_or(0.0), local: local.clone(), ..Default::default() }));
        let ctl = Arc::new(Ctl::default());
        ctl.paused.store(paused, Ordering::Relaxed);
        if let Some(at) = at {
            ctl.audio_gen.store(1, Ordering::Relaxed);
            *ctl.seek.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
            *ctl.audio_seek.lock().unwrap_or_else(|e| e.into_inner()) = Some((at, 1));
        }
        let (sh, c, ctx2, u) = (shared.clone(), ctl.clone(), ctx.clone(), url.clone());
        let _ = std::thread::Builder::new().name("obsidian-video".into()).spawn(move || {
            if let Err(e) = run(&u, local, &sh, &c, &ctx2) {
                if let Ok(mut s) = sh.lock() {
                    s.error = Some(e);
                    s.loading = false;
                }
                ctx2.request_repaint();
            }
        });
        Self { url, shared, ctl, texture: None, sink: None, audio_started: false, muted, volume: volume.clamp(0.0, 1.0), fullscreen: false, ctx: ctx.clone(), idle_since: None, suspended: None }
    }

    /// Whether it is suspended (nothing running, see [`Self::suspend`]).
    pub fn is_suspended(&self) -> bool {
        self.suspended.is_some()
    }

    /// Stop decoding a video that sits finished or paused: its two threads,
    /// Windows' video and sound decoders and the sound output all go, which
    /// is most of what a playing video holds. The texture keeps showing the
    /// picture it stopped at, and play or a seek starts it again from there
    /// ([`Self::resume`]).
    fn suspend(&mut self) {
        let mut st = self.state();
        st.playing = false;
        st.loading = false;
        let (finished, local) = self.shared.lock().map(|s| (s.finished, s.local.clone())).unwrap_or_default();
        self.ctl.stop.store(true, Ordering::Relaxed);
        self.ctl.wake();
        if let Some(s) = self.sink.take() {
            s.stop();
        }
        log::info!("video: idle, suspended at {:.1} s ({})", st.position, crate::net_images::log_url(&self.url));
        self.suspended = Some((st, finished, local));
        self.idle_since = None;
    }

    /// A suspended video, running again at `at` (seconds), paused or not,
    /// from the copy it had downloaded if it had to.
    fn resume(&mut self, at: f64, paused: bool, local: Option<String>) {
        let mut fresh = VideoPlayer::launch(&self.ctx, self.url.clone(), self.muted, self.volume, (at > 0.0).then_some(at), paused, local);
        fresh.texture = self.texture.take();
        fresh.fullscreen = self.fullscreen;
        *self = fresh;
    }

    /// It played to its end.
    pub fn finished(&self) -> bool {
        match &self.suspended {
            Some((_, finished, _)) => *finished,
            None => self.shared.lock().unwrap_or_else(|e| e.into_inner()).finished,
        }
    }

    pub fn state(&self) -> VideoState {
        if let Some((st, _, _)) = &self.suspended {
            return VideoState { error: None, ..*st };
        }
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        VideoState {
            playing: !self.ctl.paused.load(Ordering::Relaxed) && !s.finished && s.error.is_none(),
            loading: s.loading,
            position: s.position,
            duration: s.duration,
            error: s.error.clone(),
        }
    }

    /// Once a frame, and for each new picture: show the newest and keep the
    /// sound in step. Says whether the picture has to be laid out again: it
    /// is the first, or of another size.
    pub fn pump(&mut self, ctx: &egui::Context, audio: &mut AudioPlayer) -> bool {
        if self.suspended.is_some() {
            return false;
        }
        let st = self.state();
        if st.playing || st.loading || st.error.is_some() {
            self.idle_since = None;
        } else {
            let idle = self.idle_since.get_or_insert_with(Instant::now).elapsed();
            let finished = self.shared.lock().map(|s| s.finished).unwrap_or(false);
            let after = if finished { SUSPEND_FINISHED } else { SUSPEND_PAUSED };
            match after.checked_sub(idle) {
                Some(left) if !left.is_zero() => ctx.request_repaint_after(left),
                _ => {
                    self.suspend();
                    return false;
                }
            }
        }
        let (frame, sound, started, finished) = {
            let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (s.frame.take(), s.audio.take(), s.started, s.finished)
        };
        let mut resized = false;
        if let Some(img) = frame {
            match &mut self.texture {
                Some(t) => {
                    resized = t.size() != img.size();
                    t.set(img, egui::TextureOptions::LINEAR);
                }
                None => {
                    resized = true;
                    self.texture = Some(ctx.load_texture("obsidian-video", img, egui::TextureOptions::LINEAR));
                }
            }
        }
        // Keep the decoder receiver until speakers are available. Dropping
        // it tells the sound thread to exit for the rest of this video.
        if let Some((channels, rate, rx)) = sound {
            let Some(sink) = audio.video_sink() else {
                self.shared.lock().unwrap_or_else(|e| e.into_inner()).audio = Some((channels, rate, rx));
                ctx.request_repaint_after(Duration::from_secs(1));
                return resized;
            };
            if let (Some(channels), Some(rate)) = (std::num::NonZero::new(channels), std::num::NonZero::new(rate)) {
                let source = StreamSource { rx, ctl: self.ctl.clone(), current: Vec::new().into_iter(), channels, rate, held: None, exact: true, gen: 0 };
                sink.append(source);
                sink.set_volume(self.gain());
                self.sink = Some(sink);
                self.audio_started = false;
            }
        }
        if let Some(sink) = &self.sink {
            let paused = self.ctl.paused.load(Ordering::Relaxed);
            if started && !self.audio_started && !paused {
                self.audio_started = true;
                sink.play();
            }
            // follow the videos state every frame, not just on the edges
            // otherwise a replay/seek after the end gets repaused by the stale finished flag and never resumes
            if self.audio_started {
                let want_paused = paused || finished;
                if want_paused != sink.is_paused() {
                    if want_paused {
                        sink.pause();
                    } else {
                        sink.play();
                    }
                }
            }
        }
        resized
    }

    /// Play / pause (a finished video starts over).
    pub fn toggle(&mut self) {
        if let Some((st, finished, local)) = self.suspended.take() {
            self.resume(if finished { 0.0 } else { st.position }, false, local);
            return;
        }
        let finished = self.shared.lock().map(|s| s.finished).unwrap_or(false);
        if finished {
            // clear it now so pump() doesnt repause the sound in the gap before the video thread notices the seek
            if let Ok(mut s) = self.shared.lock() {
                s.finished = false;
            }
            self.ctl.paused.store(false, Ordering::Relaxed);
            self.seek_to(0.0);
            if let Some(s) = &self.sink {
                s.play();
            }
            return;
        }
        let paused = !self.ctl.paused.load(Ordering::Relaxed);
        self.ctl.paused.store(paused, Ordering::Relaxed);
        self.ctl.wake();
        // The picture's clock stops with it (a new one starts at the next
        // frame shown).
        if paused {
            self.ctl.set_clock(None);
        }
        if let Some(s) = self.sink.as_ref().filter(|_| self.audio_started) {
            if paused {
                s.pause();
            } else {
                s.play();
            }
        }
    }

    /// Jump to `fraction` (0–1) of the video.
    pub fn seek(&mut self, fraction: f32) {
        if let Some((st, finished, local)) = self.suspended.take() {
            let Some(d) = st.duration else {
                self.suspended = Some((st, finished, local));
                return;
            };
            // Seeking a stopped video shows that picture and stays paused.
            self.resume(d * fraction.clamp(0.0, 1.0) as f64, true, local);
            return;
        }
        let Some(d) = self.shared.lock().ok().and_then(|s| s.duration) else { return };
        self.seek_to(d * fraction.clamp(0.0, 1.0) as f64);
    }

    fn seek_to(&mut self, secs: f64) {
        // The sound falls silent now and resumes when the picture gets there.
        self.ctl.audio_gen.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut s) = self.ctl.seek.lock() {
            *s = Some(secs);
        }
        if let Ok(mut s) = self.shared.lock() {
            s.position = secs;
        }
        self.ctl.wake();
    }

    /// What the sound plays at: Discord's curve over the slider.
    fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            crate::audio::amplitude(self.volume)
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        // Unmuting a slider pulled all the way down brings the sound back.
        if !self.muted && self.volume <= 0.0 {
            self.volume = 1.0;
        }
        if let Some(s) = &self.sink {
            s.set_volume(self.gain());
        }
    }

    /// The volume slider: at the bottom it mutes, anywhere above unmutes.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.muted = self.volume <= 0.0;
        if let Some(s) = &self.sink {
            s.set_volume(self.gain());
        }
    }
}

/// Where downloaded copies go when a video can't be streamed.
fn temp_dir() -> Option<std::path::PathBuf> {
    Some(crate::paths::cache_dir()?.join("video-tmp"))
}

/// Remove leftover downloaded copies (at start, and before a new one).
pub fn clear_temp() {
    if let Some(dir) = temp_dir() {
        crate::cache::remove_tree(&dir);
    }
}

/// A downloaded copy stops here (Discord's biggest uploads are 500 MB).
const MAX_VIDEO_DOWNLOAD: u64 = 1024 * 1024 * 1024;

/// The temporary copy's extension: the link's, when it is a video format
/// Windows plays (it picks the reader by it), else mp4. Never anything else.
pub(crate) fn video_extension(url: &str) -> &'static str {
    let ext = url.split(['?', '#']).next().and_then(|p| p.rsplit('.').next()).unwrap_or_default().to_ascii_lowercase();
    ["mp4", "m4v", "mov", "webm", "mkv", "avi"].into_iter().find(|e| *e == ext).unwrap_or("mp4")
}

/// Why a video couldn't be downloaded.
enum DownloadError {
    /// Its address answered 404 or 410: the file is gone (a deleted post,
    /// or a link that expired at the site Discord's proxy fetches from).
    Gone,
    Failed(String),
}

impl From<String> for DownloadError {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

impl From<&str> for DownloadError {
    fn from(e: &str) -> Self {
        Self::Failed(e.to_string())
    }
}

/// Download `url` to a temporary file, in pieces (never whole in memory).
fn download_to_file(url: &str, stop: &AtomicBool) -> Result<String, DownloadError> {
    use std::io::Write;
    let dir = temp_dir().ok_or("no cache folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{:016x}.{}", rand::random::<u64>(), video_extension(url)));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let done = rt.block_on(async {
        let mut r = discord::pictures::get(url).await.map_err(|e| match e.status {
            Some(404 | 410) => DownloadError::Gone,
            _ => DownloadError::Failed(e.to_string()),
        })?;
        let mut file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut written = 0u64;
        while let Some(piece) = r.chunk().await.map_err(|e| e.to_string())? {
            if stop.load(Ordering::Relaxed) {
                return Err(DownloadError::Failed("stopped".to_string()));
            }
            written += piece.len() as u64;
            if written > MAX_VIDEO_DOWNLOAD {
                return Err(DownloadError::Failed("the video is too big to download".to_string()));
            }
            file.write_all(&piece).map_err(|e| e.to_string())?;
        }
        Ok::<(), DownloadError>(())
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    done.map(|()| path.to_string_lossy().into_owned())
}

fn run(url: &str, local: Option<String>, shared: &Arc<Mutex<Shared>>, ctl: &Arc<Ctl>, ctx: &egui::Context) -> Result<(), String> {
    // Stream it; if Windows can't open the address itself, fall back to a
    // downloaded copy on disk (or the one already downloaded before a suspend).
    let mut source = local.unwrap_or_else(|| url.to_string());
    let mut audio_running = false;
    loop {
        if !audio_running {
            audio_running = true;
            spawn_audio(source.clone(), shared.clone(), ctl.clone());
        }
        match play_once(&source, shared, ctl, ctx) {
            Ok(()) => {}
            // (Another copy of it wouldn't play either.)
            Err(e) if e.starts_with(crate::video::NO_DECODER) => {
                let format = &e[crate::video::NO_DECODER.len()..];
                return Err(crate::i18n::trf("Your PC has no decoder for {format} videos.", &[("format", &format)]));
            }
            Err(e) => {
                let never_started = shared.lock().map(|s| !s.started).unwrap_or(false);
                #[cfg(target_os = "linux")]
                if never_started && !crate::video::has_decoders() {
                    return Err(crate::i18n::tr("Videos need GStreamer's Good and Libav plugins (gst-plugins-good and gst-libav, or gstreamer1.0-plugins-good and gstreamer1.0-libav).").into());
                }
                if never_started && source == url && !ctl.stop.load(Ordering::Relaxed) {
                    log::info!("video: couldn't stream ({e}); downloading it instead");
                    clear_temp();
                    source = download_to_file(url, &ctl.stop).map_err(|e| match e {
                        DownloadError::Gone => crate::i18n::tr("This video is no longer available.").to_string(),
                        DownloadError::Failed(e) => crate::i18n::trf("Couldn't load the video: {e}", &[("e", &e)]),
                    })?;
                    if let Ok(mut s) = shared.lock() {
                        s.local = Some(source.clone());
                    }
                    audio_running = false;
                    continue;
                }
                return Err(crate::i18n::trf("Couldn't play the video: {e}", &[("e", &e)]));
            }
        }
        if ctl.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // The end: wait for a replay (a seek).
        if let Ok(mut s) = shared.lock() {
            s.finished = true;
            s.loading = false;
        }
        ctl.set_clock(None);
        ctx.request_repaint();
        ctl.wait_while(|| !ctl.stop.load(Ordering::Relaxed) && !ctl.seek.lock().map(|s| s.is_some()).unwrap_or(false));
        if ctl.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Ok(mut s) = shared.lock() {
            s.finished = false;
        }
        ctx.request_repaint();
    }
}

/// The sound thread: decodes blocks into a small queue the audio output
/// drains; a full queue (paused, or simply ahead) makes it wait.
#[cfg(windows)]
fn spawn_audio(source: String, shared: Arc<Mutex<Shared>>, ctl: Arc<Ctl>) {
    let _ = std::thread::Builder::new().name("obsidian-video-audio".into()).spawn(move || {
        let (tx, rx) = sync_channel::<Block>(AUDIO_QUEUE);
        let mut rx = Some(rx);
        let gen = std::cell::Cell::new(ctl.audio_gen.load(Ordering::Relaxed));
        let stopped = || ctl.stop.load(Ordering::Relaxed);
        let mut seek = || {
            let (secs, g) = ctl.audio_seek.lock().ok()?.take()?;
            gen.set(g);
            Some((secs * 10_000_000.0) as i64)
        };
        let mut on_format = |channels: u16, rate: u32| {
            if let (Some(rx), Ok(mut s)) = (rx.take(), shared.lock()) {
                s.audio = Some((channels, rate, rx));
            }
        };
        let send = |tx: &SyncSender<Block>, mut block: Block| -> bool {
            // Wait for room without blocking for good (stop / seek stay prompt).
            loop {
                if stopped() {
                    return false;
                }
                match tx.try_send(block) {
                    Ok(()) => return true,
                    Err(std::sync::mpsc::TrySendError::Full(b)) => {
                        // A seek is waiting: this block is stale anyway.
                        if ctl.audio_seek.lock().map(|s| s.is_some()).unwrap_or(false) {
                            return true;
                        }
                        block = b;
                        // Paused, the queue stays full: sleep until play,
                        // a seek or stop rather than checking back.
                        ctl.wait_while(|| ctl.paused.load(Ordering::Relaxed) && !stopped() && !ctl.audio_seek.lock().map(|s| s.is_some()).unwrap_or(false));
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return false,
                }
            }
        };
        let mut on_chunk = |ts: i64, pcm: Vec<f32>| {
            if stopped() {
                return false;
            }
            if pcm.is_empty() {
                return true;
            }
            send(&tx, (gen.get(), ts as f64 / 10_000_000.0, pcm))
        };
        if let Err(e) = crate::video::mp4_audio_stream(crate::video::MediaSrc::Url(&source), &mut seek, &mut on_format, &mut on_chunk) {
            log::warn!("video: no sound ({e})");
        }
    });
}

#[cfg(not(windows))]
fn spawn_audio(_: String, _: Arc<Mutex<Shared>>, _: Arc<Ctl>) {}

/// Decode from the start (or the pending seek) to the end, at real speed.
#[cfg(windows)]
fn play_once(source: &str, shared: &Arc<Mutex<Shared>>, ctl: &Arc<Ctl>, ctx: &egui::Context) -> Result<(), String> {
    use std::cell::Cell;
    let pace = Pace::default();
    // The sound restarts at the next frame shown (after a seek or a stall).
    let sync_audio = Cell::new(false);
    let stopped = || ctl.stop.load(Ordering::Relaxed);
    let seek_pending = || ctl.seek.lock().map(|s| s.is_some()).unwrap_or(false);
    let mut seek = || {
        let wanted = ctl.seek.lock().ok()?.take();
        let to = match wanted {
            Some(s) => {
                ctl.set_clock(None);
                pace.sought(s);
                sync_audio.set(true);
                s
            }
            None => pace.jump_ahead()?,
        };
        Some((to * 10_000_000.0) as i64)
    };
    let mut on_duration = |d: i64| {
        let secs = d as f64 / 10_000_000.0;
        pace.duration.set(Some(secs));
        if let Ok(mut s) = shared.lock() {
            s.duration = Some(secs);
        }
    };
    // The renderer turns them into colours and scales them where it can.
    let nv12 = crate::live_picture::takes_nv12();
    let memory = std::cell::RefCell::new(Vec::new());
    let picture = |frame: &crate::video::FrameRows| -> Option<ImageData> {
        let as_it_is = if nv12 { frame.video(&mut memory.borrow_mut()) } else { None };
        Some(as_it_is.map_or_else(|| fit(frame).into(), Into::into))
    };
    // Only frames that will be shown are taken from the decoder (most of the
    // work on a big one, if they have to be converted and scaled here).
    let scale = |frame: &crate::video::FrameRows| match pace.arrived(frame.at as f64 / 10_000_000.0, Instant::now()) {
        Arrival::Show => picture(frame),
        Arrival::Stalled => {
            // Frames had stopped coming (a slow download): the sound goes
            // back to where the picture was left.
            ctl.set_clock(None);
            ctl.audio_gen.fetch_add(1, Ordering::Relaxed);
            sync_audio.set(true);
            picture(frame)
        }
        Arrival::Skip => None,
    };
    let mut on_frame = |ts: i64, img: Option<ImageData>| {
        if stopped() {
            return false;
        }
        let Some(img) = img else {
            pace.done(Instant::now());
            return true;
        };
        let secs = ts as f64 / 10_000_000.0;
        if sync_audio.replace(false) {
            if let Ok(mut a) = ctl.audio_seek.lock() {
                *a = Some((secs, ctl.audio_gen.load(Ordering::Relaxed)));
            }
            ctl.wake();
        }
        let Some((t0, s0)) = pace.clock.get() else { return true };
        // Wait for this frame's time (in short naps, so stop / seek are prompt).
        let due = Duration::from_secs_f64((secs - s0).max(0.0));
        while t0.elapsed() < due {
            if stopped() {
                return false;
            }
            if seek_pending() {
                return true;
            }
            std::thread::sleep((due - t0.elapsed().min(due)).min(Duration::from_millis(15)));
        }
        // The sound follows this clock (not while paused: it is paused too).
        if let Ok(mut c) = ctl.clock.lock() {
            *c = (!ctl.paused.load(Ordering::Relaxed)).then_some((t0, s0));
        }
        let paused = ctl.paused.load(Ordering::Relaxed);
        // Playing on, it is the picture alone that changes. (Where the
        // controls are shown, they ask for their own frames.)
        let mut plays_on = !paused;
        if let Ok(mut s) = shared.lock() {
            plays_on &= s.started && !s.loading;
            s.loading = false;
            s.started = true;
            s.frame = Some(img);
            s.position = secs;
        }
        if plays_on {
            eframe::new_picture();
        } else {
            ctx.request_repaint();
        }
        pace.shown(secs, Instant::now());
        // Paused: hold this frame.
        if ctl.paused.load(Ordering::Relaxed) {
            ctl.wait_while(|| ctl.paused.load(Ordering::Relaxed) && !stopped() && !seek_pending());
            pace.restart();
        }
        !stopped()
    };
    crate::video::mp4_frames_ctl(crate::video::MediaSrc::Url(source), &scale, &mut seek, &mut on_duration, &mut on_frame)
}

#[cfg(not(windows))]
fn play_once(_: &str, _: &Arc<Mutex<Shared>>, _: &Arc<Ctl>, _: &egui::Context) -> Result<(), String> {
    Err(crate::i18n::tr("Discord Obsidian can't play videos on a Mac yet.").into())
}

/// Is this attachment a video Discord would play inline?
pub fn is_video(filename: &str, content_type: Option<&str>) -> bool {
    if content_type.is_some_and(|c| c.starts_with("video/")) {
        return true;
    }
    let f = filename.to_ascii_lowercase();
    [".mp4", ".mov", ".webm", ".m4v"].iter().any(|e| f.ends_with(e))
}

/// "1:05" / "1:02:03".
pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mono sound at 100 samples a second, fed from `rx`.
    fn source(rx: Receiver<Block>, ctl: &Arc<Ctl>) -> StreamSource {
        let one = std::num::NonZero::new(1).unwrap();
        let rate = std::num::NonZero::new(100).unwrap();
        StreamSource { rx, ctl: ctl.clone(), current: Vec::new().into_iter(), channels: one, rate, held: None, exact: true, gen: 0 }
    }

    /// A video whose frames take `work` seconds each to decode, and `fit`
    /// more to convert when they are shown: which are shown, and when.
    fn play(fps: f64, secs: f64, work: f64, fit: f64) -> Vec<(f64, f64)> {
        let pace = Pace::default();
        pace.duration.set(Some(secs));
        let start = Instant::now();
        let (mut now, mut at, mut shown) = (0.0, 0.0, Vec::new());
        while at < secs {
            if let Some(to) = pace.jump_ahead() {
                // (A key frame every two seconds.)
                at = (to / 2.0).floor() * 2.0;
            }
            now += work;
            let clock = |secs: f64| start + Duration::from_secs_f64(secs);
            if pace.arrived(at, clock(now)) == Arrival::Show {
                now += fit;
                let (t0, s0) = pace.clock.get().unwrap();
                now = now.max((t0 - start).as_secs_f64() + at - s0);
                pace.shown(at, clock(now));
                shown.push((now, at));
            } else {
                pace.done(clock(now));
            }
            at += 1.0 / fps;
        }
        shown
    }

    /// The most the picture was behind, and the longest it stood still.
    fn worst(shown: &[(f64, f64)]) -> (f64, f64) {
        let t0 = shown[0].0;
        (shown.iter().map(|(now, at)| now - t0 - at).fold(0.0, f64::max), shown.windows(2).map(|w| w[1].0 - w[0].0).fold(0.0, f64::max))
    }

    #[test]
    fn a_fast_computer_shows_every_frame() {
        let shown = play(60.0, 10.0, 0.004, 0.004);
        assert_eq!(shown.len(), 600);
        assert!(worst(&shown).0 < 0.02);
    }

    #[test]
    fn frames_too_slow_to_convert_are_left_out_and_the_video_keeps_its_speed() {
        // 60 fps, 10 ms to decode and 12 to convert: in slow motion if every
        // frame were shown (13 s for 10).
        let shown = play(60.0, 10.0, 0.010, 0.012);
        let (behind, still) = worst(&shown);
        assert!(behind < 0.15 && still < 0.1, "{behind} behind, still for {still}");
        assert!(shown.len() > 250, "{} shown", shown.len());
    }

    #[test]
    fn a_video_too_slow_to_decode_jumps_ahead_to_the_sound() {
        // 60 fps, 25 ms a frame: 60 s of video would take 90 to decode.
        let shown = play(60.0, 60.0, 0.025, 0.005);
        let (behind, still) = worst(&shown);
        assert!(behind < 5.0 && still < 0.6, "{behind} behind, still for {still}");
        assert!(shown.windows(2).all(|w| w[1].1 > w[0].1), "never back");
    }

    #[test]
    fn after_a_wait_for_the_download_the_video_goes_on_where_it_was() {
        let pace = Pace::default();
        let start = Instant::now();
        let at = |secs: f64| start + Duration::from_secs_f64(secs);
        assert_eq!(pace.arrived(0.0, at(0.0)), Arrival::Show);
        pace.shown(0.0, at(0.0));
        assert_eq!(pace.arrived(0.033, at(3.0)), Arrival::Stalled);
        pace.shown(0.033, at(3.0));
        assert_eq!(pace.arrived(0.066, at(3.01)), Arrival::Show);
        assert_eq!(pace.clock.get(), Some((at(3.0), 0.033)));
    }

    #[test]
    fn a_seek_shows_nothing_before_its_place() {
        let pace = Pace::default();
        let now = Instant::now();
        pace.sought(5.0);
        assert_eq!(pace.arrived(4.0, now), Arrival::Skip);
        assert_eq!(pace.arrived(5.0, now), Arrival::Show);
        assert_eq!(pace.jump_ahead(), None);
    }

    #[test]
    fn sound_close_to_the_picture_plays_on_and_further_off_is_put_back_in_step() {
        assert_eq!(step(0.1, false), Step::Play);
        assert_eq!(step(-0.1, false), Step::Play);
        assert_eq!(step(0.5, false), Step::Skip(0.5));
        assert_eq!(step(-0.5, false), Step::Wait);
        // While a correction is under way, any gap is closed.
        assert_eq!(step(0.01, true), Step::Skip(0.01));
        assert_eq!(step(-0.01, true), Step::Wait);
        assert_eq!(step(0.0, true), Step::Play);
    }

    #[test]
    fn a_sound_that_is_ready_late_starts_where_the_picture_is() {
        let (tx, rx) = sync_channel::<Block>(16);
        let ctl = Arc::new(Ctl::default());
        ctl.set_clock(Some((Instant::now(), 35.0)));
        for i in 0..5 {
            tx.send((0, i as f64 * 10.0, vec![(i + 1) as f32; 1000])).unwrap();
        }
        let mut src = source(rx, &ctl);
        // The three blocks before the picture are cut whole, the one it is in from where it is.
        assert_eq!(src.next(), Some(4.0));
        let next = src.by_ref().take(1000).find(|s| *s != 4.0);
        // The block at 40 s waits for the picture.
        assert_eq!(next, Some(0.0));
    }

    #[test]
    fn with_no_clock_the_sound_plays_as_it_comes() {
        let (tx, rx) = sync_channel::<Block>(16);
        let ctl = Arc::new(Ctl::default());
        for i in 0..5 {
            tx.send((0, i as f64 * 10.0, vec![(i + 1) as f32; 1000])).unwrap();
        }
        assert_eq!(source(rx, &ctl).next(), Some(1.0));
    }

    #[test]
    fn sound_from_before_a_seek_is_dropped() {
        let (tx, rx) = sync_channel::<Block>(16);
        let ctl = Arc::new(Ctl::default());
        ctl.audio_gen.store(1, Ordering::Relaxed);
        tx.send((0, 0.0, vec![1.0; 100])).unwrap();
        tx.send((1, 0.0, vec![2.0; 100])).unwrap();
        assert_eq!(source(rx, &ctl).next(), Some(2.0));
    }
}
