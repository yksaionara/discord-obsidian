// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/screen/audio_windows.rs`. The capture for Windows before
// build 20348 (one loopback per application, mixed) is Serein's from its PR #901
// (commit 1143a8e, as of 90e3584).
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: diagnostics removed; a failed capture ends only the shared audio, and
// its cause goes to the log; a shared window brings its own application's sound only
// ([`Shared`]), or everything's if the person asks for that because Windows keeps that one's
// from RustCord ([`native::Hearing`]); one application by name for the MicSoundboard plugin
// ([`OneApp`]).
use crate::screen::{AudioChunk, MAX_AUDIO_SAMPLES};
use crate::stats::SoundNotices;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::mpsc::Sender;

#[cfg(target_os = "windows")]
pub(super) use native::process_parents;
#[cfg(target_os = "windows")]
pub use native::{note_what_started_this, runs_above};

/// The environment variable in which a RustCord tells the one that takes over from it what had
/// started it (see [`native::ABOVE`]).
#[cfg(target_os = "windows")]
const STARTED_BY: &str = "RUSTCORD_STARTED_BY";

/// Tells the RustCord that `successor` starts, which takes over from this one, what had
/// started this one.
#[cfg(target_os = "windows")]
pub fn tell_successor(successor: &mut std::process::Command) {
    successor.env(STARTED_BY, native::in_words(&native::above()));
}

/// What is shared, which decides whose sound goes with it.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
pub(super) enum Shared {
    /// A screen: everything this PC plays except the call.
    Screen,
    /// A window: what its application plays (by process ID, if Windows says whose it is), and
    /// never anything else unless the person asks for it.
    Window(Option<u32>),
}

/// The sound of one share. A screen normally leaves out RustCord's process tree.
/// On Windows 10 a last resort subtracts the call itself. A window's is its own
/// application's, as in Discord: anything else that plays your microphone back (a virtual
/// mixer, "Listen to this device") would put your voice in the stream, muted or not.
/// Dropping it stops and joins the worker.
#[cfg(target_os = "windows")]
pub(super) struct Audio {
    thread: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

#[cfg(target_os = "windows")]
impl Audio {
    pub(super) fn start(
        send: Sender<AudioChunk>,
        ready: Arc<AtomicBool>,
        audio_epoch: Arc<AtomicU64>,
        shared: Shared,
        notices: Arc<SoundNotices>,
    ) -> Result<Self, &'static str> {
        // The loopback has its own stop flag: a failed loopback ends only the shared audio.
        let own_stop = Arc::new(AtomicBool::new(false));
        let input = Samples {
            send,
            stop: own_stop.clone(),
            ready,
            epoch: audio_epoch,
            failed: Arc::new(AtomicBool::new(false)),
            notices,
        };
        let (started, result) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("obsidian-stream-audio".into())
            .spawn(move || {
                if let Err(error) = native::run(&input, started, shared) {
                    // A share that ends while capture is starting also ends here: only a
                    // failure is logged.
                    let ended = input.stop.load(Ordering::Acquire) || input.send.is_closed();
                    if input.failed.load(Ordering::Acquire) || !ended {
                        log::warn!("Go Live: system audio stopped ({error})");
                        input.notices.silent();
                    }
                    native::abort(&input);
                }
            })
            .map_err(|_| "System audio worker could not start")?;
        let audio = Self {
            thread: Some(thread),
            stop: own_stop,
        };
        result
            .recv_timeout(std::time::Duration::from_secs(4))
            .map_err(|_| "System audio could not start")?;
        Ok(audio)
    }
}

/// The process whose sound goes with a shared window: its own, or for a Store app the one
/// inside the frame Windows draws round it. `None` if the window is gone.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(super) fn app_of(window: windows::Win32::Foundation::HWND) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
    let owner = |window| {
        let mut process = 0_u32;
        // SAFETY: the pointer is valid for the call; a window that is gone leaves 0.
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        (process != 0).then_some(process)
    };
    // SAFETY: a plain lookup by a static class name.
    let content = unsafe {
        FindWindowExW(Some(window), None, windows::core::w!("Windows.UI.Core.CoreWindow"), None)
    };
    content.ok().and_then(owner).or_else(|| owner(window))
}

#[cfg(target_os = "windows")]
impl Drop for Audio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The applications with a sound session now, by their program's name without `.exe`.
#[cfg(target_os = "windows")]
pub(crate) fn playing() -> Vec<String> {
    // A fresh thread gives COM its own apartment whatever the caller's thread uses.
    let listed = std::thread::Builder::new().name("rustcord-app-sounds".into()).spawn(native::names);
    listed.ok().and_then(|thread| thread.join().ok()).unwrap_or_default()
}

/// One application's sound, by the name [`playing`] gives, for the MicSoundboard plugin. It
/// waits for an application that isn't running yet, and again after it closes. It never turns
/// to everything that plays, as a share's does: this goes out through your microphone.
/// Dropping it stops and joins the worker.
#[cfg(target_os = "windows")]
pub(crate) struct OneApp {
    thread: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

#[cfg(target_os = "windows")]
impl OneApp {
    pub(crate) fn start(
        app: &str,
        send: Sender<AudioChunk>,
        stop: Arc<AtomicBool>,
        ready: Arc<AtomicBool>,
        epoch: Arc<AtomicU64>,
    ) -> Result<Self, &'static str> {
        let input = Samples { send, stop: stop.clone(), ready, epoch, failed: Arc::default(), notices: Arc::default() };
        let app = app.to_string();
        let thread = std::thread::Builder::new()
            .name("rustcord-app-sound".into())
            .spawn(move || native::one_app(&input, &app))
            .map_err(|_| "The application's sound could not be captured")?;
        Ok(Self { thread: Some(thread), stop })
    }
}

#[cfg(target_os = "windows")]
impl Drop for OneApp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// How RustCord keeps the call out of shared audio:
//
// * Windows build 20348+ (Windows 11, Server 2022) activates one process loopback that
//   excludes RustCord's process tree.
// * Older builds (Windows 10) cannot exclude a tree, so a supervisor lists the applications
//   that currently own audio sessions, skips RustCord's tree and anything RustCord descends
//   from, and runs one include-mode loopback per remaining application, activating them in
//   parallel and recycling a lane that goes quiet while its application plays. A mixer sums
//   their lanes into the same 48 kHz stereo stream. Only if no lane ever delivers does
//   RustCord record the default output and subtract the call digitally.
//
// WASAPI owns each packet until ReleaseBuffer. COM and capture objects stay on the worker
// that created them.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod native {
    use super::*;
    use std::{
        cell::Cell,
        collections::{HashMap, HashSet, VecDeque},
        mem::{ManuallyDrop, size_of},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        sync::{
            Mutex, OnceLock, PoisonError,
            atomic::AtomicI32,
            mpsc::{SyncSender, sync_channel},
        },
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{
                E_ACCESSDENIED, E_FAIL, ERROR_NO_MORE_FILES, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
            },
            Media::Audio::{Endpoints::IAudioMeterInformation, *},
            Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
            System::{
                Com::{
                    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                    CoUninitialize,
                    StructuredStorage::{
                        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                    },
                },
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                    TH32CS_SNAPPROCESS,
                },
                Threading::{
                    CreateEventW, GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
                    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
                    WaitForSingleObject,
                },
                Variant::VT_BLOB,
            },
        },
        core::{HRESULT, Interface, PWSTR, Ref, Result, implement},
    };

    /// First Windows build whose process loopback can exclude a process tree.
    const EXCLUDE_MIN_BUILD: u32 = 20348;
    /// How long the one loopback that excludes RustCord may take to activate.
    const EXCLUDE_ACTIVATION_TIMEOUT: Duration = Duration::from_secs(3);
    /// Seconds a shared application plays without being heard before its own loopback is
    /// given up.
    const DEAF_AFTER: u32 = 3;
    /// The mixer emits 10 ms of 48 kHz stereo per tick, like a WASAPI shared-mode period.
    const MIX_TICK: Duration = Duration::from_millis(10);
    /// Interleaved stereo samples in one mixer tick.
    const TICK_SAMPLES: usize = 480 * 2;
    /// Each application lane buffers at most 100 ms; older samples are dropped, never queued.
    const LANE_CAP_SAMPLES: usize = 4800 * 2;
    /// Most applications captured at once; playing ones replace idle ones beyond this.
    const MAX_LANES: usize = 16;
    /// How often the supervisor lists audio sessions.
    const SESSION_POLL: Duration = Duration::from_millis(250);
    /// Samples a lane holds before it is mixed, 20 ms: absorbs the jitter between the capture
    /// events and the mixer clock so a short buffer does not leave gaps in the stream.
    const LANE_PRIME_SAMPLES: usize = TICK_SAMPLES * 2;
    /// A lane that ended is restarted after this, doubling per failure in a row up to the
    /// maximum, so a recovering application returns quickly and a failing one cannot spin.
    const LANE_RETRY_MIN: Duration = Duration::from_millis(250);
    const LANE_RETRY_MAX: Duration = Duration::from_secs(2);
    /// How long audio may keep failing to start for no specific reason before it stops.
    const STARTUP_PATIENCE: Duration = Duration::from_secs(45);
    /// Capture is only declared failed after this long with failures pending and no lane
    /// working, so a restart after a device change or an app's own stream restart recovers.
    const ACTIVATION_GRACE: Duration = Duration::from_secs(8);
    /// Lanes activate in parallel; Windows 10 can take seconds for each one.
    const LANE_ACTIVATION_TIMEOUT: Duration = Duration::from_secs(10);
    /// A playing application whose lane delivered nothing for this long gets a fresh capture.
    const LANE_STALL: Duration = Duration::from_secs(4);
    /// How long applications may play without a single packet before trying the default
    /// output (on some Windows 10 PCs no process loopback ever starts, #665).
    const UNHEARD: Duration = Duration::from_secs(15);

    /// The `OSVERSIONINFOW` layout that `RtlGetVersion` fills.
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        /// Fills `info` with the true OS version and returns an NTSTATUS, 0 on success.
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }

    /// The real build number; unlike GetVersionEx it is not shimmed by application manifests.
    fn build_number() -> u32 {
        let mut info = OsVersionInfo {
            size: size_of::<OsVersionInfo>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd: [0; 128],
        };
        // RtlGetVersion fills the structure and returns STATUS_SUCCESS (0).
        if unsafe { RtlGetVersion(&mut info) } == 0 {
            info.build
        } else {
            0
        }
    }

    /// Ends the share's audio after a failure, so a mixer that is still running cannot keep
    /// sending silence after capture has failed.
    pub(super) fn abort(input: &Samples) {
        input.failed.store(true, Ordering::Release);
        input.stop.store(true, Ordering::Release);
    }

    /// The native error behind a failed thread spawn, or `E_FAIL` when Windows gave none.
    fn spawn_failure(error: &std::io::Error) -> windows::core::Error {
        error
            .raw_os_error()
            .map_or(E_FAIL, |code| HRESULT::from_win32(code as u32))
            .into()
    }

    /// Whether `pid` is the Windows audio engine (audiodg.exe), which hosts every
    /// application's audio processing and is not an application itself.
    fn is_audio_engine(pid: u32) -> bool {
        program(pid).is_some_and(|name| name.eq_ignore_ascii_case("audiodg.exe"))
    }

    /// The file name of the program `pid` runs, or `None` when Windows won't say.
    fn program(pid: u32) -> Option<String> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        // The owned handle closes the process handle on every path.
        let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let mut buffer = [0_u16; 260];
        let mut length = buffer.len() as u32;
        let read = unsafe {
            QueryFullProcessImageNameW(
                HANDLE(process.as_raw_handle()),
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )
        };
        read.ok()?;
        String::from_utf16_lossy(&buffer[..length as usize]).rsplit('\\').next().map(str::to_string)
    }

    /// How an application is listed and remembered: its program's name without `.exe`.
    fn app_name(pid: u32) -> Option<String> {
        let name = program(pid)?;
        Some(match name.rsplit_once('.') {
            Some((stem, end)) if end.eq_ignore_ascii_case("exe") => stem.to_string(),
            _ => name,
        })
    }

    /// The names behind [`playing`](super::playing).
    pub(super) fn names() -> Vec<String> {
        if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
            return Vec::new();
        }
        let found = applications(std::process::id(), &mut HashSet::new(), None);
        unsafe { CoUninitialize() };
        let mut names: Vec<String> = found.unwrap_or_default().into_keys().filter_map(app_name).collect();
        names.sort_by_key(|name| name.to_lowercase());
        names.dedup();
        names
    }

    /// The process to capture for the application called `app`: one that plays now, else any.
    fn find_app(app: &str) -> Option<u32> {
        let found = applications(std::process::id(), &mut HashSet::new(), None).ok()?;
        let mut same: Vec<(bool, u32)> = found
            .into_iter()
            .filter(|&(pid, _)| app_name(pid).is_some_and(|name| name.eq_ignore_ascii_case(app)))
            .map(|(pid, active)| (!active, pid))
            .collect();
        same.sort_unstable();
        same.first().map(|&(_, pid)| pid)
    }

    /// Hands one application's samples on until the capture is stopped or the application
    /// closes (its loopback would go on, silent).
    struct Alive<'a> {
        input: &'a Samples,
        process: OwnedHandle,
    }

    impl Sink for Alive<'_> {
        fn stopped(&self) -> bool {
            self.input.stopped() || unsafe { WaitForSingleObject(HANDLE(self.process.as_raw_handle()), 0) } == WAIT_OBJECT_0
        }
        fn epoch(&self) -> u64 {
            self.input.epoch()
        }
        fn push(&self, data: &[f32], epoch: u64) -> bool {
            self.input.push_at(data, epoch)
        }
        fn activation_timeout(&self) -> Duration {
            // (Windows 10 can take seconds.)
            LANE_ACTIVATION_TIMEOUT
        }
    }

    /// Captures the application called `app`, whenever it runs, until `input` stops.
    pub(super) fn one_app(input: &Samples, app: &str) {
        if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
            return;
        }
        let mut told = false;
        while !input.stopped() {
            if let Some(pid) = find_app(app) && let Ok(process) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
                let sink = Alive { input, process: unsafe { OwnedHandle::from_raw_handle(process.0) } };
                let result = capture(&sink, pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, &mut None);
                if let Err(error) = result && !told && !sink.stopped() {
                    told = true;
                    log::warn!("voice: '{app}' can't be captured for the mic ({error})");
                }
            }
            // Not running, or closed: looked for again every 2 s.
            for _ in 0..8 {
                nap(&input.stop);
            }
        }
        unsafe { CoUninitialize() };
    }

    /// Where capture buffers go and when a capture must stop.
    trait Sink {
        /// Whether capture must end: the share stopped, failed or went away.
        fn stopped(&self) -> bool;
        /// The current encryption generation; audio is only accepted for the generation it was
        /// captured under.
        fn epoch(&self) -> u64;
        /// Hands over captured samples, returning whether they were accepted.
        fn push(&self, data: &[f32], epoch: u64) -> bool;
        /// The capture client started delivering.
        fn running(&self) {}
        /// Whether capture must be recreated when the encryption generation changes. A lane
        /// must not: recreating a process loopback of the same application fails on Windows 10
        /// before build 20348, and the mixer already labels audio with the current generation.
        fn restarts_on_epoch(&self) -> bool {
            true
        }
        /// How long activating the capture may take before it counts as failed.
        fn activation_timeout(&self) -> Duration;
    }

    impl Sink for Samples {
        /// Whether the share's audio was stopped or its receiver closed.
        fn stopped(&self) -> bool {
            self.stop.load(Ordering::Acquire) || self.send.is_closed()
        }
        /// The share's current encryption generation.
        fn epoch(&self) -> u64 {
            self.epoch.load(Ordering::Acquire)
        }
        /// Sends samples straight to the stream.
        fn push(&self, data: &[f32], epoch: u64) -> bool {
            self.push_at(data, epoch)
        }
        fn activation_timeout(&self) -> Duration {
            EXCLUDE_ACTIVATION_TIMEOUT
        }
    }

    /// Whether the loopback of a shared application hears it. One of an application run as
    /// administrator can open without an error and stay silent for good, while the level
    /// Windows shows for it in the volume mixer moves.
    struct Hearing {
        app: u32,
        heard: Cell<bool>,
        looked: Cell<Instant>,
        /// Looks in a row at which it played and nothing had been heard yet.
        unheard: Cell<u32>,
        /// How many of them say that it can't be heard.
        enough: u32,
    }

    impl Hearing {
        fn of(app: u32) -> Self {
            // (Of a program that runs as administrator nothing is going to come.)
            let enough = if runs_above(app) { 1 } else { DEAF_AFTER };
            Self { app, heard: Cell::new(false), looked: Cell::new(Instant::now()), unheard: Cell::new(0), enough }
        }

        /// What the loopback brought.
        fn note(&self, data: &[f32]) {
            if !self.heard.get() && data.iter().any(|sample| sample.abs() > 1e-6) {
                self.heard.set(true);
            }
        }

        /// Whether the application has been playing for a while and nothing of it came. Looks
        /// once a second, until something was heard.
        fn deaf(&self) -> bool {
            if self.heard.get() {
                return false;
            }
            if self.unheard.get() < self.enough && self.looked.get().elapsed() >= Duration::from_secs(1) {
                self.looked.set(Instant::now());
                let plays = plays(self.app).unwrap_or(false);
                self.unheard.set(if plays { self.unheard.get() + 1 } else { 0 });
            }
            self.unheard.get() >= self.enough
        }
    }

    /// The loopback of a shared application, which ends when it turns out to be deaf.
    struct OneTree<'a> {
        input: &'a Samples,
        hearing: Hearing,
    }

    impl Sink for OneTree<'_> {
        fn stopped(&self) -> bool {
            self.input.stopped() || self.hearing.deaf()
        }
        fn epoch(&self) -> u64 {
            self.input.epoch()
        }
        fn push(&self, data: &[f32], epoch: u64) -> bool {
            self.hearing.note(data);
            self.input.push_at(data, epoch)
        }
        fn activation_timeout(&self) -> Duration {
            EXCLUDE_ACTIVATION_TIMEOUT
        }
    }

    /// Interleaved stereo samples captured for one encryption generation.
    struct Buffer {
        epoch: u64,
        samples: VecDeque<f32>,
        /// Whether enough has been captured to play; cleared again by an underrun.
        primed: bool,
    }

    impl Buffer {
        /// An empty buffer that takes the epoch of its first samples.
        fn new() -> Self {
            Self {
                epoch: 0,
                samples: VecDeque::new(),
                primed: false,
            }
        }

        /// Appends capture data, dropping the oldest samples beyond the latency bound.
        fn append(&mut self, data: &[f32], epoch: u64, cap: usize) {
            if self.epoch != epoch {
                self.samples.clear();
                self.primed = false;
                self.epoch = epoch;
            }
            self.samples.extend(data.iter().copied());
            let excess = self.samples.len().saturating_sub(cap);
            if excess > 0 {
                self.samples.drain(..excess);
            }
        }

        /// Adds up to one tick into `frame`. Playback starts once `prime` samples are held and
        /// stops again when the buffer runs dry, so a lane that delivers in bursts is heard
        /// without gaps and an idle lane adds silence. Samples captured under another epoch are
        /// discarded so audio is never relabeled across an encryption transition.
        fn mix_into(&mut self, frame: &mut [f32], epoch: u64, prime: usize) {
            if self.epoch != epoch {
                self.samples.clear();
                self.primed = false;
                return;
            }
            if !self.primed {
                if self.samples.len() < prime.max(1) {
                    return;
                }
                self.primed = true;
            }
            let count = self.samples.len().min(frame.len());
            for (slot, sample) in frame.iter_mut().zip(self.samples.drain(..count)) {
                *slot += sample;
            }
            if count < frame.len() {
                self.primed = false;
            }
        }
    }

    /// A process and every ancestor the snapshot's parent links lead to, nearest first. The walk
    /// ends at a process with no parent link, or before it would revisit one. Windows keeps
    /// stale parent ids, so after id reuse the links can loop, and a loop lists each member once.
    fn lineage(pid: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
        let mut chain = vec![pid];
        let mut current = pid;
        while let Some(&parent) = parents.get(&current) {
            if parent == 0 || chain.contains(&parent) {
                break;
            }
            chain.push(parent);
            current = parent;
        }
        chain
    }

    /// Whether `pid` is `ancestor` or one of its descendants, by the snapshot's parent links.
    fn within_tree(pid: u32, ancestor: u32, parents: &HashMap<u32, u32>) -> bool {
        lineage(pid, parents).contains(&ancestor)
    }

    /// Picks the processes to capture. Include mode takes a process and all its children, so:
    /// RustCord and its children are never captured; a process that RustCord descends from is
    /// skipped because its tree would carry RustCord's playback; and a process inside another
    /// selected tree is left to that tree's capture, which avoids mixing it twice.
    ///
    /// Stale parent links can form a loop. A loop above RustCord excludes all of its members,
    /// because none can be shown to be unrelated to RustCord. Anywhere else, two processes that
    /// each appear inside the other are a loop and not a nesting, so both stay captured instead
    /// of silently dropping each other.
    fn select_roots(sessions: &[u32], ours: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
        let ours_lineage = lineage(ours, parents);
        let mut roots: Vec<u32> = sessions
            .iter()
            .copied()
            .filter(|&pid| {
                pid != 0 && !ours_lineage.contains(&pid) && !within_tree(pid, ours, parents)
            })
            .collect();
        roots.sort_unstable();
        roots.dedup();
        let all = roots.clone();
        roots.retain(|&pid| {
            !all.iter().any(|&other| {
                other != pid
                    && within_tree(pid, other, parents)
                    && !within_tree(other, pid, parents)
            })
        });
        roots
    }

    /// Records every process that descends from RustCord, directly or through one already
    /// recorded. A recorded process stays excluded after its parent exits and Windows leaves its
    /// parent link stale, which would otherwise make it look unrelated. Entries are dropped once
    /// the process itself is gone, so a reused id is not excluded for long.
    fn track_descendants(ours: u32, parents: &HashMap<u32, u32>, known: &mut HashSet<u32>) {
        for &pid in parents.keys() {
            if pid != ours
                && lineage(pid, parents)
                    .iter()
                    .skip(1)
                    .any(|ancestor| *ancestor == ours || known.contains(ancestor))
            {
                known.insert(pid);
            }
        }
        known.retain(|pid| parents.contains_key(pid));
    }

    /// One application's include-mode capture, drained by the mixer.
    struct Lane {
        input: Samples,
        retired: AtomicBool,
        running: AtomicBool,
        /// Shared across lane replacements. Starting a client alone proves nothing.
        delivered: Arc<AtomicBool>,
        /// The error that ended this lane, 0 when it ended normally.
        error: AtomicI32,
        buffer: Mutex<Buffer>,
        born: Instant,
        /// Milliseconds after `born` when this lane last delivered a packet or started.
        seen: AtomicU64,
    }

    impl Sink for Lane {
        /// Whether this lane was retired or the whole share's audio stopped.
        fn stopped(&self) -> bool {
            self.retired.load(Ordering::Acquire) || self.input.stopped()
        }
        /// The share's current encryption generation.
        fn epoch(&self) -> u64 {
            self.input.epoch()
        }
        /// Appends samples to this lane's bounded buffer for the mixer, returning whether the
        /// lane took them.
        fn push(&self, data: &[f32], epoch: u64) -> bool {
            // Even a silent packet, or one refused because the share is not ready, proves
            // process loopback works. Never widen a window share after that.
            self.delivered.store(true, Ordering::Release);
            self.seen
                .store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
            if self.stopped()
                || !self.input.ready.load(Ordering::Acquire)
                || epoch != self.epoch()
                || data.len() > MAX_AUDIO_SAMPLES
                || !data.len().is_multiple_of(2)
            {
                return false;
            }
            self.buffer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .append(data, epoch, LANE_CAP_SAMPLES);
            true
        }
        /// Starts the stall clock. Only a packet proves that capture works.
        fn running(&self) {
            self.seen
                .store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
            self.running.store(true, Ordering::Release);
        }
        /// A lane keeps capturing across encryption transitions; see `Sink`.
        fn restarts_on_epoch(&self) -> bool {
            false
        }
        fn activation_timeout(&self) -> Duration {
            LANE_ACTIVATION_TIMEOUT
        }
    }

    /// A lane and the thread that captures into it.
    struct Running {
        lane: Arc<Lane>,
        thread: std::thread::JoinHandle<()>,
    }

    /// The lanes the mixer sums, shared between the supervisor and the mixer.
    type Lanes = Mutex<Vec<Arc<Lane>>>;

    /// Signals that an asynchronous audio interface activation has completed.
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Completion {
        send: SyncSender<()>,
        // Keep the activation blob alive even if cancellation wins the completion race.
        _params: Arc<AUDIOCLIENT_ACTIVATION_PARAMS>,
    }

    impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
        /// Wakes the waiting activation; the result itself is read from the operation.
        fn ActivateCompleted(
            &self,
            _: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
        ) -> Result<()> {
            let _ = self.send.try_send(());
            Ok(())
        }
    }

    /// Process loopback activation parameters for `pid` in the given include or exclude mode.
    fn activation_params(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> AUDIOCLIENT_ACTIVATION_PARAMS {
        AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: mode,
                },
            },
        }
    }

    /// Captures system audio for the share until it stops, the way this Windows build
    /// supports. An error means capture failed.
    pub(super) fn run(input: &Samples, started: SyncSender<()>, shared: Shared) -> Result<()> {
        // This dedicated thread initializes and releases all COM objects in one MTA.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        let build = build_number();
        let ours = std::process::id();
        let result = match shared {
            Shared::Screen if build >= EXCLUDE_MIN_BUILD => exclude_tree(input, Some(started)),
            Shared::Screen => each_application(input, started, build, None),
            Shared::Window(Some(app)) if app != ours && !is_explorer(app) => {
                // (One loopback of a tree with RustCord in it would carry the call.)
                process_tree(Some(app)).and_then(|parents| {
                    if build >= EXCLUDE_MIN_BUILD && !within_tree(ours, app, &parents) {
                        include_tree(input, started, app)
                    } else {
                        each_application(input, started, build, Some(app))
                    }
                })
            }
            // RustCord's own window plays the call, and what isn't surely the shared window's
            // isn't shared with it.
            Shared::Window(_) => {
                log::info!("Go Live: the shared window goes without sound");
                let _ = started.try_send(());
                Ok(())
            }
        };
        unsafe { CoUninitialize() };
        result
    }

    /// What started RustCord, the nearest first, each with when it was started itself: noted as
    /// RustCord starts. A program in between can end (RustCord's installer, or the RustCord
    /// that this one took over from), and the list of processes has lost the link then, but
    /// Windows goes on counting RustCord among what the ones above it started.
    static ABOVE: OnceLock<Vec<(u32, u64)>> = OnceLock::new();

    /// Fills [`ABOVE`], while what started RustCord still runs.
    pub fn note_what_started_this() {
        let parents = process_parents().unwrap_or_default();
        let ours = std::process::id();
        let mut above = Vec::new();
        let mut child = born(ours);
        for pid in lineage(ours, &parents).into_iter().skip(1) {
            let born = born(pid);
            // (A number that a later process has got since names no parent.)
            if child.zip(born).is_some_and(|(child, parent)| parent > child) {
                break;
            }
            above.extend(born.map(|born| (pid, born)));
            child = born.or(child);
        }
        // What the RustCord that this one takes over from knew.
        above.extend(from_words(&std::env::var(super::STARTED_BY).unwrap_or_default()));
        let _ = ABOVE.set(above);
    }

    /// When a process was started, which tells it from a later one with its number.
    fn born(pid: u32) -> Option<u64> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        // The owned handle closes the process handle on every path.
        let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let [mut born, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(HANDLE(process.as_raw_handle()), &mut born, &mut ended, &mut kernel, &mut user) }.ok()?;
        Some(u64::from(born.dwHighDateTime) << 32 | u64::from(born.dwLowDateTime))
    }

    /// Whether `pid` runs as administrator and RustCord doesn't: Windows keeps its sound from
    /// RustCord then. (Windows shows such a program's rights to nobody below it, so one that
    /// doesn't show them counts as well.)
    pub fn runs_above(pid: u32) -> bool {
        let elevated = |process: HANDLE| {
            let mut token = HANDLE::default();
            // SAFETY: the pointer is valid for the call, and the owned handle closes the token.
            let token = unsafe {
                OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
                OwnedHandle::from_raw_handle(token.0)
            };
            let (mut elevation, mut size) = (TOKEN_ELEVATION::default(), size_of::<TOKEN_ELEVATION>() as u32);
            // SAFETY: as large as Windows is told.
            unsafe {
                let answer = Some((&raw mut elevation).cast());
                GetTokenInformation(HANDLE(token.as_raw_handle()), TokenElevation, answer, size, &mut size)?;
            }
            Ok::<_, windows::core::Error>(elevation.TokenIsElevated != 0)
        };
        // SAFETY: the pseudo handle of this process needs no closing.
        if elevated(unsafe { GetCurrentProcess() }).unwrap_or(true) {
            return false;
        }
        // SAFETY: a plain call; the owned handle closes the process handle.
        let other = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map(|process| unsafe { OwnedHandle::from_raw_handle(process.0) });
        match other.and_then(|process| elevated(HANDLE(process.as_raw_handle()))) {
            Ok(elevated) => elevated,
            Err(error) => error.code() == E_ACCESSDENIED,
        }
    }

    /// What of [`ABOVE`] still runs.
    pub(super) fn above() -> Vec<(u32, u64)> {
        let above = ABOVE.get().map_or(&[][..], Vec::as_slice);
        above.iter().copied().filter(|&(pid, time)| born(pid) == Some(time)).collect()
    }

    pub(super) fn in_words(above: &[(u32, u64)]) -> String {
        above.iter().map(|(pid, born)| format!("{pid}@{born}")).collect::<Vec<_>>().join(" ")
    }

    fn from_words(words: &str) -> Vec<(u32, u64)> {
        let one = |word: &str| word.split_once('@').and_then(|(pid, born)| Some((pid.parse().ok()?, born.parse().ok()?)));
        words.split(' ').filter_map(one).collect()
    }

    /// Links RustCord with what started it where the list of processes has lost the link.
    fn put_above(ours: u32, above: &[(u32, u64)], parents: &mut HashMap<u32, u32>) {
        for &(pid, _) in above {
            let known = lineage(ours, parents);
            if !known.contains(&pid) {
                let last = known.into_iter().rev().find(|pid| parents.contains_key(pid)).unwrap_or(ours);
                parents.insert(last, pid);
            }
        }
    }

    /// The parent of each process. A shared application stands by itself there, whoever
    /// started it: a link opened in RustCord can have started the browser.
    fn process_tree(app: Option<u32>) -> Result<HashMap<u32, u32>> {
        let mut parents = process_parents()?;
        put_above(std::process::id(), &above(), &mut parents);
        Ok(on_its_own(app, parents))
    }

    fn on_its_own(app: Option<u32>, mut parents: HashMap<u32, u32>) -> HashMap<u32, u32> {
        if let Some(app) = app {
            parents.remove(&app);
        }
        parents
    }

    /// Whether `pid` is File Explorer. It starts whatever is opened from the desktop and the
    /// Start menu, so its process tree plays nearly everything, and a folder's window nothing.
    fn is_explorer(pid: u32) -> bool {
        program(pid).is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
    }

    /// Whether what `pid` plays is the shared application's: it is in its process tree, and not
    /// in RustCord's. An application that started RustCord (a browser, by a link) may have
    /// started anything else that plays as well, so there only its own program counts.
    fn belongs(pid: u32, app: u32, ours: u32, parents: &HashMap<u32, u32>, program: impl Fn(u32) -> Option<String>) -> bool {
        within_tree(pid, app, parents)
            && !within_tree(pid, ours, parents)
            && (!within_tree(ours, app, parents)
                || program(app).zip(program(pid)).is_some_and(|(one, other)| one.eq_ignore_ascii_case(&other)))
    }

    /// Whether everything this PC plays is to be shared in place of an application that can't
    /// be recorded. Only the person can say so: they shared a window, not the rest. Waits for
    /// their word for as long as the share lasts.
    fn everything_instead(input: &Samples, app: u32) -> bool {
        input.notices.unheard(app);
        while !input.stopped() {
            if input.notices.everything_for(app) {
                return true;
            }
            nap(&input.stop);
        }
        false
    }

    /// One loopback of the shared window's application and what it started (a browser plays
    /// from a child process). It can refuse, or stay silent while the application plays, such
    /// as a game's run as administrator: see [`everything_instead`].
    fn include_tree(input: &Samples, started: SyncSender<()>, app: u32) -> Result<()> {
        let mut started = Some(started);
        let one = OneTree { input, hearing: Hearing::of(app) };
        while !input.stopped() {
            let result = capture(&one, app, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, &mut started);
            let deaf = one.hearing.deaf() && !input.stopped();
            match result {
                _ if deaf => log::warn!("Go Live: the shared application plays, but Windows keeps its sound from RustCord"),
                Ok(()) => continue,
                Err(error) if started.is_some() && !input.stopped() => {
                    log::warn!("Go Live: the shared application's sound can't be captured ({error})");
                }
                Err(error) => return Err(error),
            }
            // (The pictures don't wait for the person's answer.)
            if let Some(started) = started.take() {
                let _ = started.try_send(());
            }
            return if everything_instead(input, app) { exclude_tree(input, None) } else { Ok(()) };
        }
        Ok(())
    }

    /// One loopback of everything except RustCord's process tree (Windows build 20348+).
    fn exclude_tree(input: &Samples, mut started: Option<SyncSender<()>>) -> Result<()> {
        while !input.stopped() {
            capture(
                input,
                std::process::id(),
                PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                &mut started,
            )?;
        }
        Ok(())
    }

    /// One loopback for each application that plays, or for each part of the shared `app` that
    /// does. If none of them brings anything, everything is recorded at once.
    fn each_application(input: &Samples, started: SyncSender<()>, build: u32, app: Option<u32>) -> Result<()> {
        log::info!("Go Live: system audio captured per application (Windows build {build})");
        match per_application(input, started, app)? {
            End::WholeOutput if !input.stopped() => {
                // A failed version query must never widen capture on a newer system.
                if build == 0 {
                    return Err(E_FAIL.into());
                }
                if app.is_some_and(|app| !everything_instead(input, app)) {
                    return Ok(());
                }
                if build >= EXCLUDE_MIN_BUILD {
                    return exclude_tree(input, None);
                }
                log::info!("Go Live: recording the default output and subtracting the call");
                crate::screen::whole_output_windows::run(
                    || input.stopped(),
                    || (input.epoch(), input.ready.load(Ordering::Acquire)),
                    |frame, epoch| { input.push_at(frame, epoch); },
                )
            }
            _ => Ok(()),
        }
    }

    /// The mixer and all its lanes have stopped before a new capture can take over.
    enum End {
        Stopped,
        WholeOutput,
    }

    /// Mixes one include-mode loopback per application (Windows 10, before build 20348). There
    /// is no exclude probe first: on these builds it can stall for seconds and leave abandoned
    /// requests queued in the audio service.
    /// With `app`, only what belongs to that application is captured (see [`belongs`]).
    fn per_application(input: &Samples, started: SyncSender<()>, app: Option<u32>) -> Result<End> {
        let lanes: Arc<Lanes> = Arc::new(Mutex::new(Vec::new()));
        let halt = Arc::new(AtomicBool::new(false));
        let (ready_send, ready) = sync_channel(1);
        let supervisor = {
            let (input, lanes, halt) = (input.clone(), lanes.clone(), halt.clone());
            std::thread::Builder::new()
                .name("obsidian-stream-audio-sessions".into())
                .spawn(move || supervise_thread(&input, &lanes, &halt, ready_send, app))
                .map_err(|error| spawn_failure(&error))?
        };
        // The share is usable once audio sessions can be listed, even if nothing is playing yet.
        let listed = ready.recv_timeout(Duration::from_secs(10)).is_ok();
        let mut mixed = End::Stopped;
        if listed {
            let _ = started.try_send(());
            mixed = mix(input, &lanes, &supervisor, app);
        }
        halt.store(true, Ordering::Release);
        let supervised = supervisor.join().unwrap_or_else(|_| Err(E_FAIL.into()));
        match (supervised, mixed) {
            // The supervisor's own error names why it failed, so it outranks a generic one.
            (Err(error), _) => Err(error),
            (Ok(_), End::WholeOutput) => Ok(End::WholeOutput),
            (Ok(end), End::Stopped) if listed => Ok(end),
            // Sessions could not be listed in time, and nothing says why.
            (Ok(_), _) => Err(E_FAIL.into()),
        }
    }

    /// Sums every lane into one stream on a steady 10 ms clock until the share stops or the
    /// supervisor ends. Without the supervisor no lane is ever replaced, so the mixer must not
    /// outlive it and send silence. The person is told when the shared `app` plays and nothing
    /// of it arrives; if they want everything else in its place, that ends the mixer too.
    fn mix(input: &Samples, lanes: &Lanes, supervisor: &std::thread::JoinHandle<Result<End>>, app: Option<u32>) -> End {
        let mut frame = [0.0_f32; TICK_SAMPLES];
        let mut hearing = app.map(Hearing::of);
        let mut next = Instant::now() + MIX_TICK;
        while !input.stopped() && !supervisor.is_finished() {
            if app.is_some_and(|app| input.notices.everything_for(app)) {
                return End::WholeOutput;
            }
            let now = Instant::now();
            if now < next {
                std::thread::sleep(next - now);
            } else if now - next > Duration::from_millis(100) {
                // Far behind (suspend or a stalled system): resume the clock instead of bursting.
                next = now;
            }
            next += MIX_TICK;
            let epoch = input.epoch();
            frame.fill(0.0);
            let active: Vec<Arc<Lane>> =
                lanes.lock().unwrap_or_else(PoisonError::into_inner).clone();
            for lane in &active {
                lane.buffer
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .mix_into(&mut frame, epoch, LANE_PRIME_SAMPLES);
            }
            // (The lanes take nothing before the stream is ready.)
            if let Some(h) = hearing.as_ref().filter(|_| input.ready.load(Ordering::Acquire)) {
                h.note(&frame);
                if h.deaf() {
                    log::warn!("Go Live: the shared application plays, but Windows keeps its sound from RustCord");
                    input.notices.unheard(h.app);
                    hearing = None;
                }
            }
            // Silence is sent too, so the stream keeps its cadence between sounds.
            input.push_at(&frame, epoch);
        }
        End::Stopped
    }

    /// Runs the session supervisor in its own COM apartment. Any failure stops the share's
    /// audio before returning, so the mixer cannot keep sending silence without lanes.
    fn supervise_thread(
        input: &Samples,
        lanes: &Lanes,
        halt: &AtomicBool,
        ready: SyncSender<()>,
        app: Option<u32>,
    ) -> Result<End> {
        let result = match unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            Ok(()) => {
                let result = supervise(input, lanes, halt, ready, app);
                unsafe { CoUninitialize() };
                result
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            abort(input);
        }
        result
    }

    /// Sleeps one session poll, waking early once `halt` is set.
    fn nap(halt: &AtomicBool) {
        let slice = Duration::from_millis(25);
        for _ in 0..(SESSION_POLL.as_millis() / slice.as_millis()) {
            if halt.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(slice);
        }
    }

    /// Ends a lane: its capture thread stops, and the mixer no longer sums it.
    fn retire(entry: &Running, lanes: &Lanes) {
        entry.lane.retired.store(true, Ordering::Release);
        lanes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|lane| !Arc::ptr_eq(lane, &entry.lane));
    }

    /// Starts a lane for each application that owns an audio session and stops lanes whose
    /// application is gone. Ending here ends every lane before returning. An error is one that
    /// persisted, and the caller stops the share's audio with it.
    ///
    /// Playing applications are started first and may take the lane of an idle one when all
    /// lanes are in use. Only playing applications count as failures, and only while no lane
    /// works: one lane that fails to restart while others deliver is left to recover.
    fn supervise(
        input: &Samples,
        lanes: &Lanes,
        halt: &AtomicBool,
        ready: SyncSender<()>,
        app: Option<u32>,
    ) -> Result<End> {
        let ours = std::process::id();
        let mut ready = Some(ready);
        let mut running: HashMap<u32, Running> = HashMap::new();
        let mut retiring: Vec<std::thread::JoinHandle<()>> = Vec::new();
        let mut cooldown: HashMap<u32, Instant> = HashMap::new();
        // Failures in a row per application, which set how long its restart waits.
        let mut failures: HashMap<u32, u32> = HashMap::new();
        let mut errors = 0_u32;
        // Playing applications whose capture failed for a reason other than access, with the
        // error, and since when nothing has worked while some of them were failing.
        let mut blamed: HashMap<u32, i32> = HashMap::new();
        let mut failing_since: Option<Instant> = None;
        // Whether any lane has delivered during this share. After that, a lane that fails is
        // retried for as long as the share lasts instead of closing the stream.
        let packets = Arc::new(AtomicBool::new(false));
        // How long applications have played without any of it arriving.
        let mut unheard = Duration::ZERO;
        // Since when no lane thread could be created.
        let mut unstartable: Option<Instant> = None;
        // Processes that descend from RustCord, kept across polls so orphans stay excluded.
        let mut descendants: HashSet<u32> = HashSet::new();
        let result = (|| -> Result<End> {
            while !halt.load(Ordering::Acquire) && !input.stopped() {
                let wanted = match applications(ours, &mut descendants, app) {
                    Ok(wanted) => {
                        errors = 0;
                        wanted
                    }
                    Err(error) => {
                        errors += 1;
                        // A failure before the first listing means audio cannot start at all. Later
                        // ones may be momentary, so lanes that work keep running meanwhile.
                        if ready.is_some() || errors >= 20 {
                            return Err(error);
                        }
                        nap(halt);
                        continue;
                    }
                };
                if let Some(ready) = ready.take() {
                    let _ = ready.try_send(());
                }
                let gone: Vec<u32> = running
                    .keys()
                    .copied()
                    .filter(|pid| !wanted.contains_key(pid))
                    .collect();
                for pid in gone {
                    if let Some(entry) = running.remove(&pid) {
                        retire(&entry, lanes);
                        retiring.push(entry.thread);
                    }
                }
                let ended: Vec<u32> = running
                    .iter()
                    .filter(|(_, entry)| entry.thread.is_finished())
                    .map(|(pid, _)| *pid)
                    .collect();
                for pid in ended {
                    if let Some(entry) = running.remove(&pid) {
                        retire(&entry, lanes);
                        let _ = entry.thread.join();
                        let code = entry.lane.error.load(Ordering::Acquire);
                        // Elevated or protected processes refuse capture; that says nothing about support.
                        if code != 0 && code != E_ACCESSDENIED.0 {
                            blamed.entry(pid).or_insert(code);
                        }
                        let streak = if entry.lane.running.load(Ordering::Acquire) {
                            // The client started. Treat this as an application restart.
                            failures.remove(&pid);
                            0
                        } else {
                            let count = failures.entry(pid).or_insert(0);
                            *count += 1;
                            *count - 1
                        };
                        let wait = (LANE_RETRY_MIN * 2_u32.saturating_pow(streak.min(8)))
                            .min(LANE_RETRY_MAX);
                        cooldown.insert(pid, Instant::now() + wait);
                    }
                }
                // A playing application whose lane has gone quiet is captured afresh.
                let stalled: Vec<u32> = running
                    .iter()
                    .filter(|(pid, entry)| {
                        wanted.get(*pid) == Some(&true)
                            && entry.lane.running.load(Ordering::Acquire)
                            && (entry.lane.born.elapsed().as_millis() as u64)
                                .saturating_sub(entry.lane.seen.load(Ordering::Relaxed))
                                >= LANE_STALL.as_millis() as u64
                    })
                    .map(|(pid, _)| *pid)
                    .collect();
                for pid in stalled {
                    if let Some(entry) = running.remove(&pid) {
                        retire(&entry, lanes);
                        retiring.push(entry.thread);
                        cooldown.insert(pid, Instant::now() + LANE_RETRY_MIN);
                    }
                }
                // A running client can still be waiting for its very first packet.
                let healthy = running.iter().any(|(pid, entry)| {
                    wanted.get(pid) == Some(&true) && entry.lane.running.load(Ordering::Acquire)
                });
                // A playing application whose lane is still activating is pending; idle lanes
                // are not, so they cannot postpone reporting a failure.
                let playing_pending = running.keys().any(|pid| wanted.get(pid) == Some(&true));
                // An idle application has nothing to capture, so its failure is not one.
                blamed.retain(|pid, _| wanted.get(pid) == Some(&true));
                let delivered = packets.load(Ordering::Acquire);
                if !delivered && wanted.values().any(|&playing| playing) {
                    unheard += SESSION_POLL;
                    if unheard >= UNHEARD {
                        return Ok(End::WholeOutput);
                    }
                }
                if healthy || blamed.is_empty() || delivered {
                    // Something works, or nothing playing has failed: any later failure starts afresh.
                    failing_since = None;
                    if healthy || delivered {
                        blamed.clear();
                    }
                } else {
                    let since = *failing_since.get_or_insert_with(Instant::now);
                    // Failures return instantly while a working capture takes a moment to start,
                    // so judge only after a grace period, with nothing still starting.
                    // A generic failure is usually a slow or busy audio service, so it gets longer.
                    let grace = if blamed.values().all(|&code| code == E_FAIL.0) {
                        STARTUP_PATIENCE
                    } else {
                        ACTIVATION_GRACE
                    };
                    if !playing_pending && since.elapsed() >= grace {
                        return Ok(End::WholeOutput);
                    }
                }
                let now = Instant::now();
                cooldown.retain(|_, until| *until > now);
                // Playing applications first, so idle sessions cannot hold every lane.
                let mut order: Vec<(u32, bool)> =
                    wanted.iter().map(|(&pid, &active)| (pid, active)).collect();
                order.sort_by_key(|&(pid, active)| (!active, pid));
                let mut spawn_error = None;
                for (pid, active) in order {
                    if running.contains_key(&pid) || cooldown.contains_key(&pid) {
                        continue;
                    }
                    // Idle applications start only once playing ones are up, so activating them
                    // cannot delay the audio that is actually playing.
                    if !active
                        && running
                            .values()
                            .any(|entry| !entry.lane.running.load(Ordering::Acquire))
                    {
                        continue;
                    }
                    if running.len() >= MAX_LANES {
                        // Only a playing application may take the lane of an idle one.
                        if !active {
                            break;
                        }
                        // Every lane carries a playing application: this one waits for a free lane.
                        let Some(idle) = running
                            .keys()
                            .copied()
                            .find(|other| wanted.get(other) != Some(&true))
                        else {
                            continue;
                        };
                        if let Some(entry) = running.remove(&idle) {
                            retire(&entry, lanes);
                            retiring.push(entry.thread);
                        }
                    }
                    let lane = Arc::new(Lane {
                        input: input.clone(),
                        retired: AtomicBool::new(false),
                        running: AtomicBool::new(false),
                        delivered: packets.clone(),
                        error: AtomicI32::new(0),
                        buffer: Mutex::new(Buffer::new()),
                        born: Instant::now(),
                        seen: AtomicU64::new(0),
                    });
                    let worker = lane.clone();
                    let thread = match std::thread::Builder::new()
                        .name("obsidian-stream-audio-app".into())
                        .spawn(move || lane_worker(&worker, pid))
                    {
                        Ok(thread) => thread,
                        Err(error) => {
                            // Another attempt would fail the same way; wait for the next poll.
                            spawn_error = Some(spawn_failure(&error));
                            break;
                        }
                    };
                    lanes
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(lane.clone());
                    running.insert(pid, Running { lane, thread });
                }
                match spawn_error {
                    // With no lane working, threads that can never be created are a failure.
                    Some(error) if !healthy => {
                        let since = *unstartable.get_or_insert_with(Instant::now);
                        if since.elapsed() >= ACTIVATION_GRACE {
                            return Err(error);
                        }
                    }
                    // Another lane keeps the share's audio going; try again on the next poll.
                    _ => unstartable = None,
                }
                let (done, pending): (Vec<_>, Vec<_>) = std::mem::take(&mut retiring)
                    .into_iter()
                    .partition(std::thread::JoinHandle::is_finished);
                retiring = pending;
                for thread in done {
                    let _ = thread.join();
                }
                nap(halt);
            }
            Ok(End::Stopped)
        })();
        for (_, entry) in running.drain() {
            retire(&entry, lanes);
            retiring.push(entry.thread);
        }
        for thread in retiring {
            let _ = thread.join();
        }
        result
    }

    /// Captures one application into its lane until the lane is retired or capture fails.
    /// A failure is left in `lane.error`.
    fn lane_worker(lane: &Lane, pid: u32) {
        if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            lane.error.store(error.code().0, Ordering::Release);
            return;
        }
        while !lane.stopped() {
            if let Err(error) = capture(
                lane,
                pid,
                PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                &mut None,
            ) {
                if !lane.stopped() {
                    lane.error.store(error.code().0, Ordering::Release);
                }
                break;
            }
        }
        unsafe { CoUninitialize() };
    }

    /// The applications to capture now, each with whether it is playing audio. RustCord, what
    /// it started and what started it are left out, so its own playback is never captured. Not
    /// learning the sessions or the process tree is an error: capturing without the tree
    /// could pick up RustCord's own audio. File Explorer's is everything it started, whether
    /// RustCord is known to be among it or not. With `app`, only what belongs to it.
    fn applications(ours: u32, descendants: &mut HashSet<u32>, app: Option<u32>) -> Result<HashMap<u32, bool>> {
        let mut sessions = render_sessions()?;
        let parents = process_tree(app)?;
        let mut left_out: HashMap<u32, bool> = HashMap::new();
        sessions.retain(|&(pid, _)| !*left_out.entry(pid).or_insert_with(|| is_audio_engine(pid) || is_explorer(pid)));
        // What RustCord started stays excluded after its parent exits and orphans it.
        track_descendants(ours, &parents, descendants);
        sessions.retain(|&(pid, _)| !descendants.contains(&pid));
        sessions.retain(|&(pid, _)| app.is_none_or(|app| belongs(pid, app, ours, &parents, program)));
        let pids: Vec<u32> = sessions.iter().map(|&(pid, _)| pid).collect();
        Ok(select_roots(&pids, ours, &parents)
            .into_iter()
            .map(|root| {
                // A tree is playing when any session inside it is.
                let playing = sessions
                    .iter()
                    .any(|&(pid, active)| active && within_tree(pid, root, &parents));
                (root, playing)
            })
            .collect())
    }

    /// Process ids that own an audio session on any active output, each with whether that
    /// session is playing now (one turned off in the volume mixer is silent on purpose, and
    /// so isn't). Expired sessions are left out. An output that cannot be
    /// inspected is skipped while another one can, but failing every output is an error: it
    /// would otherwise read as nothing playing. An output with no sessions is inspected fine.
    fn render_sessions() -> Result<Vec<(u32, bool)>> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
        let mut sessions = Vec::new();
        let (mut inspected, mut failure) = (0_u32, None);
        for index in 0..unsafe { devices.GetCount()? } {
            match endpoint_sessions(&devices, index) {
                Ok(found) => {
                    inspected += 1;
                    sessions.extend(found.into_iter().map(|(pid, active, session)| (pid, active && !turned_off(&session))));
                }
                Err(error) => failure = Some(error),
            }
        }
        match failure {
            Some(error) if inspected == 0 => Err(error),
            _ => Ok(sessions),
        }
    }

    /// Whether a session is muted, or as good as, in the volume mixer.
    fn turned_off(session: &IAudioSessionControl2) -> bool {
        let volume = session.cast::<ISimpleAudioVolume>();
        // SAFETY: plain queries of a live session.
        volume.is_ok_and(|v| unsafe { v.GetMute().is_ok_and(|m| m.as_bool()) || v.GetMasterVolume().is_ok_and(|v| v < 0.01) })
    }

    /// Whether anything of `app` makes a sound just now, by the level Windows shows for it.
    fn plays(app: u32) -> Result<bool> {
        let ours = std::process::id();
        let parents = process_tree(Some(app))?;
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
        for index in 0..unsafe { devices.GetCount()? } {
            for (pid, active, session) in endpoint_sessions(&devices, index).unwrap_or_default() {
                let level = || {
                    let meter = session.cast::<IAudioMeterInformation>();
                    // SAFETY: a plain query of a live session.
                    meter.and_then(|meter| unsafe { meter.GetPeakValue() }).unwrap_or(0.0)
                };
                if active && belongs(pid, app, ours, &parents, program) && level() > 0.001 && !turned_off(&session) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// The sessions of one output: process id, whether it is playing now, and the session.
    fn endpoint_sessions(devices: &IMMDeviceCollection, index: u32) -> Result<Vec<(u32, bool, IAudioSessionControl2)>> {
        let device = unsafe { devices.Item(index)? };
        let manager = unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)? };
        let sessions = unsafe { manager.GetSessionEnumerator()? };
        let mut found = Vec::new();
        for session in 0..unsafe { sessions.GetCount()? } {
            // A session can end between the count and the read, so one that cannot be read is skipped.
            let Ok(control) = (unsafe { sessions.GetSession(session) }) else {
                continue;
            };
            let Ok(control) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            // S_OK means the shared system-sounds session, which has no application.
            if unsafe { control.IsSystemSoundsSession() }.0 == 0 {
                continue;
            }
            let state = unsafe { control.GetState() }.ok();
            if state == Some(AudioSessionStateExpired) {
                continue;
            }
            if let Ok(pid) = unsafe { control.GetProcessId() } {
                found.push((pid, state == Some(AudioSessionStateActive), control));
            }
        }
        Ok(found)
    }

    /// A snapshot of every process's parent id. A snapshot that cannot be taken or read in full
    /// is an error, because a missing link could let RustCord's own audio through.
    pub(in crate::screen::capture) fn process_parents() -> Result<HashMap<u32, u32>> {
        let mut parents = HashMap::new();
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? };
        // The owned handle closes the snapshot on every path.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let handle = HANDLE(snapshot.as_raw_handle());
        // PROCESSENTRY32W is plain data for which all-zero is valid; dwSize is the version tag.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        unsafe { Process32FirstW(handle, &mut entry)? };
        loop {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            match unsafe { Process32NextW(handle, &mut entry) } {
                Ok(()) => {}
                // The list ends with ERROR_NO_MORE_FILES; any other error is a truncated snapshot.
                Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(parents)
    }

    /// Activates a process loopback audio client, waiting up to the sink's activation timeout
    /// and giving up early when the sink stops. The Windows error from a refused activation is
    /// returned unchanged.
    fn activate(sink: &dyn Sink, pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<IAudioClient> {
        let params = Arc::new(activation_params(pid, mode));
        let (send, done) = sync_channel(1);
        let completion: IActivateAudioInterfaceCompletionHandler = Completion {
            send,
            _params: params.clone(),
        }
        .into();
        // The blob points into `params`; PROPVARIANT's Rust Drop would call
        // PropVariantClear and try to free that Arc allocation with CoTaskMemFree.
        // The completion handler owns `params` for the whole async activation.
        let variant = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: Arc::as_ptr(&params).cast_mut().cast(),
                        },
                    },
                    ..Default::default()
                }),
            },
        });
        // The native operation retains the agile completion handler and its immutable blob.
        let operation = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*variant),
                &completion,
            )?
        };
        let deadline = Instant::now() + sink.activation_timeout();
        loop {
            if sink.stopped() || Instant::now() >= deadline {
                return Err(E_FAIL.into());
            }
            if done.recv_timeout(Duration::from_millis(50)).is_ok() {
                break;
            }
        }
        let mut status = HRESULT(0);
        let mut activated = None;
        // Completion has fired; GetActivateResult returns an owned COM reference.
        unsafe { operation.GetActivateResult(&mut status, &mut activated)? };
        drop(operation);
        status.ok()?;
        activated.ok_or(E_FAIL)?.cast()
    }

    /// Captures one process loopback into the sink until the sink stops or, for a sink that
    /// restarts on it, its encryption generation changes, which returns `Ok` so the caller can
    /// start a fresh capture.
    fn capture(
        sink: &dyn Sink,
        pid: u32,
        mode: PROCESS_LOOPBACK_MODE,
        started: &mut Option<SyncSender<()>>,
    ) -> Result<()> {
        if sink.stopped() {
            return Err(E_FAIL.into());
        }
        let event = unsafe { CreateEventW(None, false, false, None)? };
        // Created before the client so it stays open until the client's COM references are released.
        let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
        let client = activate(sink, pid, mode)?;
        if sink.stopped() {
            return Err(E_FAIL.into());
        }
        let format = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // Native conversion gives stereo 48 kHz independently of physical output formats.
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                0,
                0,
                &format,
                None,
            )?;
        }
        if unsafe { client.GetBufferSize()? } as usize > MAX_AUDIO_SAMPLES / 2 {
            return Err(E_FAIL.into());
        }
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        unsafe { client.SetEventHandle(HANDLE(event.as_raw_handle()))? };
        if sink.stopped() {
            return Err(E_FAIL.into());
        }
        let epoch = sink.epoch();
        unsafe { client.Start()? };
        sink.running();
        if let Some(started) = started.take() {
            let _ = started.try_send(());
        }
        let result = packets(sink, &capture, &event, epoch);
        // Always stop before releasing the capture client and event, including packet errors.
        let stopped = unsafe { client.Stop() };
        result.and(stopped)
    }

    /// Drains capture packets into the sink in bounded batches until it stops or the epoch
    /// changes. A malformed packet is an error.
    fn packets(
        sink: &dyn Sink,
        capture: &IAudioCaptureClient,
        event: &OwnedHandle,
        epoch: u64,
    ) -> Result<()> {
        while !sink.stopped() {
            if sink.restarts_on_epoch() && sink.epoch() != epoch {
                // Stop/Reset/Start can leave process loopback permanently empty on Windows.
                // Recreate it instead; the old client's immutable epoch prevents buffered
                // audio from being relabeled across the encryption transition.
                return Ok(());
            }
            match unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 50) } {
                WAIT_TIMEOUT => continue,
                WAIT_OBJECT_0 => {}
                _ => return Err(E_FAIL.into()),
            }
            // Bound work per wakeup as well as the bytes in each packet.
            for _ in 0..32 {
                if sink.stopped() || unsafe { capture.GetNextPacketSize()? } == 0 {
                    break;
                }
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
                let count = (frames as usize).saturating_mul(2);
                let valid = count <= MAX_AUDIO_SAMPLES
                    && (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0
                        || (!data.is_null() && data.align_offset(align_of::<f32>()) == 0));
                // A lane that never restarts labels each packet with the generation current now.
                let epoch = if sink.restarts_on_epoch() {
                    epoch
                } else {
                    sink.epoch()
                };
                if valid && count != 0 {
                    // A full queue drops this packet; the transport catches up from the next.
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        sink.push(&[0.0; MAX_AUDIO_SAMPLES][..count], epoch);
                    } else {
                        // WASAPI guarantees frames of the initialized format until ReleaseBuffer.
                        sink.push(
                            unsafe { std::slice::from_raw_parts(data.cast::<f32>(), count) },
                            epoch,
                        );
                    }
                }
                unsafe { capture.ReleaseBuffer(frames)? };
                if !valid {
                    return Err(E_FAIL.into());
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A parent map from `(process, parent)` pairs.
        fn parents(links: &[(u32, u32)]) -> HashMap<u32, u32> {
            links.iter().copied().collect()
        }

        /// Include and exclude requests must reach the activation parameters unchanged.
        #[test]
        fn activation_selects_the_requested_loopback_mode() {
            let params = activation_params(42, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE);
            assert_eq!(
                params.ActivationType,
                AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK
            );
            let process = unsafe { params.Anonymous.ProcessLoopbackParams };
            assert_eq!(process.TargetProcessId, 42);
            assert_eq!(
                process.ProcessLoopbackMode,
                PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
            );
            let include = activation_params(7, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE);
            let process = unsafe { include.Anonymous.ProcessLoopbackParams };
            assert_eq!(
                process.ProcessLoopbackMode,
                PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
            );
        }

        /// RustCord, what it started and what started it are never selected for capture.
        #[test]
        fn application_capture_never_includes_rustcord_or_its_ancestors() {
            // 1 launcher -> 10 RustCord -> 11 helper; 2 browser -> 3 browser helper; 4 game.
            let tree = parents(&[(10, 1), (11, 10), (3, 2), (2, 0), (4, 0), (1, 0)]);
            // RustCord, its child, and the launcher RustCord descends from are all skipped.
            assert_eq!(select_roots(&[10, 11, 1, 4, 0], 10, &tree), vec![4]);
            // A helper inside an already selected browser tree is not captured twice.
            assert_eq!(select_roots(&[3, 2, 4], 10, &tree), vec![2, 4]);
            // Without its parent selected, the helper is its own root.
            assert_eq!(select_roots(&[3], 10, &tree), vec![3]);
        }

        /// What started RustCord stays above it when a program in between is gone: the installer
        /// that a browser opened, or the RustCord that this one took over from.
        #[test]
        fn what_started_rustcord_stays_above_it() {
            // The browser (12, with 13) opened the installer (9, gone), and that RustCord (10).
            let lost = [(12, 1), (13, 12), (10, 9), (4, 1), (1, 0)];
            assert!(!within_tree(10, 12, &parents(&lost)));
            let mut tree = parents(&lost);
            put_above(10, &[(12, 5), (1, 3)], &mut tree);
            assert_eq!(lineage(10, &tree), vec![10, 12, 1]);
            assert_eq!(select_roots(&[1, 4, 12, 13], 10, &tree), vec![4, 13]);
            // Nothing changes where the list of processes knows it all.
            let mut whole = parents(&[(10, 12), (12, 1), (1, 0)]);
            let before = whole.clone();
            put_above(10, &[(12, 5), (1, 3)], &mut whole);
            assert_eq!(whole, before);
            // It is handed on in words, and what isn't understood is nobody.
            let above = [(12, 134_000_000_000_000_000), (1, 7)];
            assert_eq!(from_words(&in_words(&above)), above);
            assert!(from_words(&in_words(&[])).is_empty() && from_words("12 @ x@1 7@").is_empty());
            // What started this test was started before it.
            let ours = std::process::id();
            let parent = process_parents().unwrap()[&ours];
            assert!(born(parent).is_none_or(|parent| parent <= born(ours).unwrap()));
        }

        /// A shared window brings what its own application plays, whoever started which, and
        /// never what RustCord does.
        #[test]
        fn a_shared_application_brings_only_its_own_sound() {
            let names = [
                (1, "launcher.exe"), (2, "Launcher.exe"), (4, "game.exe"), (5, "helper.exe"), (6, "music.exe"),
                (10, "rustcord.exe"), (11, "webview.exe"), (12, "browser.exe"), (13, "browser.exe"),
            ];
            let program = |pid: u32| names.iter().find(|(id, _)| *id == pid).map(|(_, name)| name.to_string());
            let all: Vec<u32> = names.iter().map(|&(pid, _)| pid).collect();
            // What is recorded when `app`'s window is shared.
            let heard = |app: u32, links: &[(u32, u32)]| {
                let tree = on_its_own(Some(app), parents(links));
                let own: Vec<u32> = all.iter().copied().filter(|&pid| belongs(pid, app, 10, &tree, program)).collect();
                select_roots(&own, 10, &tree)
            };
            // A launcher (1) started a second one, a game with a helper, music, and RustCord (10)
            // with its helper (11), in which a link opened the browser (12, 13).
            let desktop = [(1, 0), (2, 1), (4, 1), (5, 4), (6, 1), (10, 1), (11, 10), (12, 10), (13, 12)];
            assert_eq!(heard(4, &desktop), vec![4]);
            assert_eq!(heard(6, &desktop), vec![6]);
            assert_eq!(heard(12, &desktop), vec![12], "whoever started it");
            assert_eq!(heard(1, &desktop), vec![2], "not the game, the music or RustCord");
            // The browser started RustCord by a link: its sound comes from a process of its own.
            let link = [(12, 0), (13, 12), (10, 12), (11, 10), (4, 12)];
            assert_eq!(heard(12, &link), vec![13]);
            // Nobody's window, and RustCord's.
            assert!(heard(99, &desktop).is_empty());
            assert!(heard(10, &desktop).is_empty());
        }

        /// What the shared application and RustCord's call play in the tests by hand: tones of
        /// these pitches, on the output that RUSTCORD_OUTPUT names part of. (One that nobody
        /// hears, such as a virtual cable's.)
        const APP: f32 = 500.0;
        const CALL: f32 = 730.0;

        fn play(pitch: f32) -> cpal::Stream {
            use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
            let name = std::env::var("RUSTCORD_OUTPUT").expect("RUSTCORD_OUTPUT isn't set");
            let output = cpal::default_host()
                .output_devices()
                .unwrap()
                .find(|d| d.description().is_ok_and(|d| d.to_string().contains(&name)))
                .expect("no such output");
            let config = output.default_output_config().unwrap().config();
            let (rate, channels) = (config.sample_rate, usize::from(config.channels));
            let mut n = 0;
            let fill = move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                for frame in data.chunks_exact_mut(channels) {
                    frame.fill((std::f32::consts::TAU * pitch * n as f32 / rate as f32).sin() * 0.02);
                    n = (n + 1) % rate;
                }
            };
            let stream = output.build_output_stream(config, fill, |_| {}, None).unwrap();
            stream.play().unwrap();
            stream
        }

        /// How loud the application's tone and the call's are in two seconds of a share.
        fn heard(shared: Shared) -> [f32; 2] {
            let (send, mut heard) = tokio::sync::mpsc::channel(1024);
            let input = Samples {
                send,
                stop: Arc::new(AtomicBool::new(false)),
                ready: Arc::new(AtomicBool::new(true)),
                epoch: Arc::new(AtomicU64::new(0)),
                failed: Arc::new(AtomicBool::new(false)),
                notices: Arc::default(),
            };
            let (started, start) = sync_channel(1);
            let worker = {
                let input = input.clone();
                std::thread::spawn(move || run(&input, started, shared).map_err(|error| error.code()))
            };
            start.recv_timeout(Duration::from_secs(5)).unwrap();
            std::thread::sleep(Duration::from_secs(3));
            input.stop.store(true, Ordering::Release);
            worker.join().unwrap().unwrap();
            let mut left = Vec::new();
            while let Ok(chunk) = heard.try_recv() {
                left.extend(chunk.samples.iter().step_by(2).copied());
            }
            let last = &left[left.len().saturating_sub(96_000)..];
            [APP, CALL].map(|pitch| {
                let (mut sine, mut cosine) = (0.0, 0.0);
                for (i, &v) in last.iter().enumerate() {
                    let angle = f64::from(pitch) * std::f64::consts::TAU * i as f64 / 48_000.0;
                    sine += f64::from(v) * angle.sin();
                    cosine += f64::from(v) * angle.cos();
                }
                (2.0 * sine.hypot(cosine) / last.len().max(1) as f64) as f32
            })
        }

        /// Runs one of the tests below in a process of its own, which this one started.
        fn apart(test: &str) -> std::process::Child {
            use std::os::windows::process::CommandExt;
            let test = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", &test])
                .env("RUSTCORD_TEST_STARTER", std::process::id().to_string())
                .creation_flags(0x0800_0000)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        }

        /// A window brings what its own application plays, one that RustCord started included
        /// (here this test is RustCord), and never the call or anybody else's sound.
        #[test]
        #[ignore = "plays on the output that RUSTCORD_OUTPUT names"]
        fn a_shared_window_brings_only_its_own_sound() {
            let mut playing = apart("plays_for_a_minute");
            let mut quiet = apart("is_quiet_for_a_minute");
            let call = play(CALL);
            std::thread::sleep(Duration::from_secs(2));
            let ours = std::process::id();
            let parent = process_parents().unwrap()[&ours];
            let shares = [Some(playing.id()), Some(quiet.id()), Some(ours), Some(parent), None];
            let results = shares.map(|app| heard(Shared::Window(app)));
            println!("[application, call] of a window of what plays, of another, of RustCord, of what started it, of nobody: {results:?}");
            drop(call);
            let above = apart("the_window_of_what_started_rustcord").wait().unwrap();
            let restarted = apart("restarts").wait().unwrap();
            for child in [&mut playing, &mut quiet] {
                let _ = child.kill();
                let _ = child.wait();
            }
            assert!((results[0][0] - 0.02).abs() < 0.002, "the shared application is heard");
            assert!(results[0][1] < 1e-5 && results[1..].iter().flatten().all(|&v| v < 1e-5), "nothing else is");
            assert!(above.success() && restarted.success());
        }

        #[test]
        #[ignore = "started by the one above"]
        fn plays_for_a_minute() {
            let _app = play(APP);
            std::thread::sleep(Duration::from_secs(60));
        }

        #[test]
        #[ignore = "started by the one above"]
        fn is_quiet_for_a_minute() {
            std::thread::sleep(Duration::from_secs(60));
        }

        /// RustCord was started by the application whose window is shared, as by a link in a
        /// browser: that one's own processes are heard, and the call isn't.
        #[test]
        #[ignore = "started by the one above"]
        fn the_window_of_what_started_rustcord() {
            note_what_started_this();
            let _call = play(CALL);
            let starter = std::env::var("RUSTCORD_TEST_STARTER").unwrap().parse().unwrap();
            let [app, call] = heard(Shared::Window(Some(starter)));
            std::fs::write(std::env::temp_dir().join("rustcord-test-restarted.txt"), format!("{app} {call}")).unwrap();
            assert!((app - 0.02).abs() < 0.002 && call < 1e-5, "{app} {call}");
        }

        /// RustCord started itself anew since, and only what it was told links it to that
        /// application.
        #[test]
        #[ignore = "started by the one above"]
        fn restarts() {
            note_what_started_this();
            let told = std::env::temp_dir().join("rustcord-test-restarted.txt");
            let _ = std::fs::remove_file(&told);
            let again = module_path!().split_once("::").unwrap().1.to_string() + "::the_window_of_what_started_rustcord";
            // (`start /b` leaves it without a parent as soon as cmd is through.)
            let exe = std::env::current_exe().unwrap();
            let mut successor = std::process::Command::new("cmd");
            super::super::tell_successor(&mut successor);
            let status = successor
                .args(["/c", "start", "/b", ""])
                .arg(&exe)
                .args(["--ignored", "--exact", &again])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
            let end = Instant::now() + Duration::from_secs(20);
            while Instant::now() < end && !told.exists() {
                std::thread::sleep(Duration::from_millis(200));
            }
            let result = std::fs::read_to_string(&told).unwrap();
            let (app, call) = result.split_once(' ').unwrap();
            let (app, call): (f32, f32) = (app.parse().unwrap(), call.parse().unwrap());
            println!("after a restart: [{app}, {call}]");
            assert!((app - 0.02).abs() < 0.002 && call < 1e-5, "{app} {call}");
        }

        /// Stale parent ids can loop after id reuse. Unrelated applications in a loop must stay
        /// captured, and a loop above RustCord must never let one of its members through.
        #[test]
        fn stale_parent_cycles_neither_hang_nor_hide_applications() {
            let tree = parents(&[(5, 6), (6, 5)]);
            assert_eq!(select_roots(&[5, 6], 10, &tree), vec![5, 6]);
            // RustCord 10 descends from 1, which sits in a loop with 2: both are ancestors.
            let tree = parents(&[(10, 1), (1, 2), (2, 1), (4, 0)]);
            assert_eq!(select_roots(&[1, 2, 4], 10, &tree), vec![4]);
        }

        /// A descendant of RustCord stays excluded after its parent exits and orphans it.
        #[test]
        fn orphaned_descendants_stay_excluded() {
            let mut known = HashSet::new();
            // 10 is RustCord; 11 its helper; 12 started by the helper; 4 is unrelated.
            track_descendants(
                10,
                &parents(&[(10, 1), (11, 10), (12, 11), (4, 0)]),
                &mut known,
            );
            assert_eq!(known, HashSet::from([11, 12]));
            // The helper exits: 12 keeps its stale link to 11, and 13 starts under 12.
            track_descendants(
                10,
                &parents(&[(10, 1), (12, 11), (13, 12), (4, 0)]),
                &mut known,
            );
            assert_eq!(known, HashSet::from([12, 13]));
            // An unrelated process never joins.
            assert!(!known.contains(&4));
            // A recorded process that has exited is forgotten.
            track_descendants(10, &parents(&[(10, 1), (4, 0)]), &mut known);
            assert!(known.is_empty());
        }

        /// Lanes sum into one frame, and audio from another epoch is discarded.
        #[test]
        fn mixed_lanes_sum_and_discard_other_epochs() {
            let mut first = Buffer::new();
            let mut second = Buffer::new();
            first.append(&[0.25, -0.25, 0.5, 0.5], 3, 8);
            second.append(&[0.25, 0.25], 3, 8);
            let mut frame = [0.0; 4];
            first.mix_into(&mut frame, 3, 0);
            second.mix_into(&mut frame, 3, 0);
            assert_eq!(frame, [0.5, 0.0, 0.5, 0.5]);
            // Audio captured before an encryption transition never leaves under the new epoch.
            let mut stale = Buffer::new();
            stale.append(&[1.0, 1.0], 3, 8);
            let mut frame = [0.0; 2];
            stale.mix_into(&mut frame, 4, 0);
            assert_eq!(frame, [0.0, 0.0]);
            assert!(stale.samples.is_empty());
            // A lane waits for its fill before playing, and again after running dry.
            let mut lane = Buffer::new();
            let mut frame = [0.0; 2];
            lane.append(&[1.0, 1.0], 3, 16);
            lane.mix_into(&mut frame, 3, 4);
            assert_eq!(frame, [0.0, 0.0]);
            lane.append(&[2.0, 2.0], 3, 16);
            lane.mix_into(&mut frame, 3, 4);
            assert_eq!(frame, [1.0, 1.0]);
            let mut frame = [0.0; 2];
            lane.mix_into(&mut frame, 3, 4);
            assert_eq!(frame, [2.0, 2.0]);
            let mut frame = [0.0; 2];
            lane.mix_into(&mut frame, 3, 4);
            assert_eq!(frame, [0.0, 0.0]);
            assert!(!lane.primed);
            // A lane that falls behind keeps only the newest samples.
            let mut behind = Buffer::new();
            behind.append(&[1.0, 1.0, 2.0, 2.0, 3.0, 3.0], 3, 4);
            assert_eq!(behind.samples, [2.0, 2.0, 3.0, 3.0]);
        }
    }
}

/// The share's audio handoff: the stream sender plus the flags that gate and end capture.
#[derive(Clone)]
struct Samples {
    send: Sender<AudioChunk>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    /// What the person is told about the sound.
    notices: Arc<SoundNotices>,
}

impl Samples {
    #[cfg(test)]
    fn push(&self, data: &[f32]) {
        let epoch = self.epoch.load(Ordering::Acquire);
        self.push_at(data, epoch);
    }

    /// Sanitizes and sends one chunk if the share is ready, running and still on `epoch`.
    /// Malformed sizes end capture. Returns whether the chunk was sent; a full or stale
    /// stream refuses it without queueing.
    fn push_at(&self, data: &[f32], epoch: u64) -> bool {
        if self.stop.load(Ordering::Acquire)
            || !self.ready.load(Ordering::Acquire)
            || epoch != self.epoch.load(Ordering::Acquire)
        {
            return false;
        }
        if data.len() > MAX_AUDIO_SAMPLES || !data.len().is_multiple_of(2) {
            self.failed.store(true, Ordering::Release);
            self.stop.store(true, Ordering::Release);
            return false;
        }
        if data.is_empty() {
            return false;
        }
        // Reserve first: a stalled transport must not allocate for dropped packets.
        if let Ok(permit) = self.send.try_reserve() {
            let samples = data
                .iter()
                .map(|&sample| {
                    if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .collect();
            if !self.stop.load(Ordering::Acquire)
                && self.ready.load(Ordering::Acquire)
                && epoch == self.epoch.load(Ordering::Acquire)
            {
                permit.send(AudioChunk { samples, epoch });
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_samples_are_gated_sanitized_and_bounded() {
        let (send, mut receive) = tokio::sync::mpsc::channel(1);
        let samples = Samples {
            send,
            stop: Arc::new(AtomicBool::new(false)),
            ready: Arc::new(AtomicBool::new(false)),
            epoch: Arc::new(AtomicU64::new(7)),
            failed: Arc::new(AtomicBool::new(false)),
            notices: Arc::default(),
        };
        assert!(!samples.push_at(&[0.25, -0.25], 7));
        assert!(receive.try_recv().is_err());
        samples.ready.store(true, Ordering::Release);
        assert!(samples.push_at(&[f32::NAN, f32::INFINITY, -2.0, 2.0], 7));
        assert!(!samples.push_at(&[0.5, -0.5], 7)); // Full queue drops the new chunk.
        samples.epoch.store(8, Ordering::Release);
        let chunk = receive.try_recv().unwrap();
        assert_eq!(chunk.samples, vec![0.0, 0.0, -1.0, 1.0]);
        assert_eq!(chunk.epoch, 7); // Queued samples retain their capture generation.
        assert!(receive.try_recv().is_err());
        assert!(!samples.push_at(&[0.25, -0.25], 7)); // A native wakeup across rekey is stale.
        assert!(receive.try_recv().is_err());
        samples.push(&vec![0.0; MAX_AUDIO_SAMPLES]);
        let chunk = receive.try_recv().unwrap();
        assert_eq!(chunk.samples.len(), MAX_AUDIO_SAMPLES);
        assert_eq!(chunk.epoch, 8);
        samples.stop.store(true, Ordering::Release);
        samples.push(&[0.25, -0.25]);
        assert!(receive.try_recv().is_err());
        samples.stop.store(false, Ordering::Release);
        samples.push(&vec![0.0; MAX_AUDIO_SAMPLES + 2]);
        assert!(samples.failed.load(Ordering::Acquire));
        assert!(samples.stop.load(Ordering::Acquire));
        assert!(receive.try_recv().is_err());
    }
}
