//! macOS: Now Playing, the song Control Center shows (Music, Spotify, a
//! browser tab…), with its title, artist, album, cover, state and timeline.
//!
//! Since macOS 15.4, MediaRemote (the private framework behind it) answers
//! only Apple's own programs, so RustCord asks Apple's /usr/bin/perl to load
//! its helper library (crates/nowplaying-mac-helper, in RustCord.app's
//! Contents/Frameworks) and reads what the helper writes: one JSON line per
//! change, as MediaRemote reports them (nothing is polled). The helper ends
//! when RustCord closes its stdin, or quits; one that ends by itself is
//! started again, after 30 seconds and then less and less often.

use crate::{Cover, Notify, Player};
use std::ffi::{c_long, c_ulong, c_void};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HELPER: &str = "libnowplaying_mac_helper.dylib";

/// The longest line read: a cover (`MAX_COVER` in base64) and the rest.
const MAX_LINE: u64 = crate::MAX_COVER as u64 / 3 * 4 + 64 * 1024;

/// Perl's part: load the helper, and call it (it never returns).
const LOADER: &str = r#"use DynaLoader; my $lib = DynaLoader::dl_load_file($ARGV[0], 0) or exit 1; my $run = DynaLoader::dl_find_symbol($lib, "rustcord_nowplaying_run") or exit 1; DynaLoader::dl_install_xsub("main::run", $run); main::run();"#;

pub(crate) struct Watcher {
    /// The helper running now (None between runs).
    child: Arc<Mutex<Option<Child>>>,
    cover: Arc<Mutex<Option<Art>>>,
    stopped: Arc<AtomicBool>,
    /// Dropped with the watcher: wakes its thread while it waits to start
    /// the helper again.
    _stop: Sender<()>,
}

impl Watcher {
    pub(crate) fn start(notify: Arc<Notify>) -> Option<Watcher> {
        let Some(helper) = helper() else {
            static TOLD: AtomicBool = AtomicBool::new(false);
            if !TOLD.swap(true, Ordering::Relaxed) {
                log::info!("now playing: {HELPER} isn't next to RustCord, so macOS's Now Playing isn't read");
            }
            return None;
        };
        let child = Arc::new(Mutex::new(Some(spawn(&helper)?)));
        let (stop, stopping) = mpsc::channel();
        let watcher = Watcher { child: child.clone(), cover: Arc::default(), stopped: Arc::default(), _stop: stop };
        let (cover, stopped) = (watcher.cover.clone(), watcher.stopped.clone());
        // Dropped (and the helper stopped) when nothing reads it.
        std::thread::Builder::new().name("now playing".into()).spawn(move || run(&helper, &child, &notify, &cover, &stopped, &stopping)).ok()?;
        Some(watcher)
    }

    pub(crate) fn cover(&self, player: &str) -> Option<Cover> {
        let art = self.cover.lock().unwrap_or_else(|e| e.into_inner());
        art.as_ref().filter(|a| a.player == player).map(|a| Cover::Bytes(a.bytes.clone()))
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(mut child) = lock(&self.child).take() {
            // Its stdin closing ends the helper too.
            drop(child.stdin.take());
            let _ = child.kill();
            // Reaped on a thread of its own, so dropping never waits.
            let _ = std::thread::Builder::new().name("now playing".into()).spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

/// The helper's library: in RustCord.app's Contents/Frameworks, or next to
/// RustCord (a cargo build).
fn helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let found = [dir.join("../Frameworks").join(HELPER), dir.join(HELPER)].into_iter().find(|p| p.is_file())?;
    Some(found.canonicalize().unwrap_or(found))
}

/// Starts the helper: perl loading it, without the variables that make perl
/// load other code first.
fn spawn(helper: &Path) -> Option<Child> {
    let perl = Command::new("/usr/bin/perl")
        .env_remove("PERL5OPT")
        .env_remove("PERL5LIB")
        .env_remove("PERLLIB")
        .arg("-e")
        .arg(LOADER)
        .arg(helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    perl.map_err(|e| log::info!("now playing: couldn't start /usr/bin/perl: {e}")).ok()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads the helper until the watcher is dropped: one that ends by itself
/// is reaped, and started again after a pause (30 seconds, doubled each time
/// up to 10 minutes, back to 30 after a run of a minute or more).
fn run(helper: &Path, child: &Mutex<Option<Child>>, notify: &Notify, cover: &Mutex<Option<Art>>, stopped: &AtomicBool, stopping: &Receiver<()>) {
    let mut pause = Duration::from_secs(30);
    loop {
        let started = Instant::now();
        let out = lock(child).as_mut().and_then(|c| c.stdout.take());
        if let Some(out) = out {
            read(out, notify, cover, stopped);
        }
        if let Some(mut ended) = lock(child).take() {
            let _ = ended.kill();
            let _ = ended.wait();
        }
        if stopped.load(Ordering::Acquire) {
            return;
        }
        if started.elapsed() >= Duration::from_secs(60) {
            pause = Duration::from_secs(30);
        }
        log::info!("now playing: the helper stopped; started again in {} s", pause.as_secs());
        if !matches!(stopping.recv_timeout(pause), Err(RecvTimeoutError::Timeout)) {
            return;
        }
        pause = (pause * 2).min(Duration::from_secs(600));
        let Some(mut next) = spawn(helper) else { continue };
        let mut slot = lock(child);
        // Dropped meanwhile: the watcher found no helper to stop.
        if stopped.load(Ordering::Acquire) {
            let _ = next.kill();
            let _ = next.wait();
            return;
        }
        *slot = Some(next);
    }
}

/// Reads the helper's lines until it ends.
fn read(out: ChildStdout, notify: &Notify, cover: &Mutex<Option<Art>>, stopped: &AtomicBool) {
    let mut lines = BufReader::new(out);
    loop {
        // A new buffer each time: a line with a cover in it is big. A longer
        // one comes in pieces, none of which parses.
        let mut line = Vec::new();
        match lines.by_ref().take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if stopped.load(Ordering::Acquire) {
            return;
        }
        match parse(&line, crate::now_ms()) {
            Some(Line::Nothing) => {
                *cover.lock().unwrap_or_else(|e| e.into_inner()) = None;
                notify.set(Vec::new());
            }
            Some(Line::Playing { player, artwork_id, artwork }) => {
                {
                    let mut art = cover.lock().unwrap_or_else(|e| e.into_inner());
                    *art = keep_cover(art.take(), &player.id, artwork_id, artwork);
                }
                notify.set(vec![*player]);
            }
            None => log::debug!("now playing: a line from the helper that isn't one ({} bytes)", line.len()),
        }
    }
    if !stopped.load(Ordering::Acquire) {
        *cover.lock().unwrap_or_else(|e| e.into_inner()) = None;
        notify.set(Vec::new());
    }
}

/// The cover the helper sent last, and which player shows it.
#[derive(Debug, PartialEq, Eq)]
struct Art {
    id: String,
    player: String,
    bytes: Vec<u8>,
}

/// What one line of the helper says.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// Nothing plays.
    Nothing,
    /// The cover comes only when its id changes.
    Playing { player: Box<Player>, artwork_id: Option<String>, artwork: Option<Vec<u8>> },
}

/// One of the helper's lines: `null`, or
/// `{"bundle","title","artist","album","duration","elapsed","timestamp","playing","artwork_id","artwork"}`
/// (seconds for `duration` and `elapsed`, Unix ms for `timestamp`, the cover
/// in base64). None for anything else.
fn parse(line: &[u8], now_ms: u64) -> Option<Line> {
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    if value.is_null() {
        return Some(Line::Nothing);
    }
    let o = value.as_object()?;
    let text = |key: &str| o.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
    let ms = |key: &str| o.get(key).and_then(|v| v.as_f64()).filter(|s| s.is_finite() && *s >= 0.0).map(|s| (s * 1000.0).round() as u64);
    let id = text("bundle");
    let player = Player {
        browser: crate::is_browser(&id),
        title: text("title"),
        artist: text("artist"),
        album: text("album"),
        playing: o.get("playing").and_then(|v| v.as_bool()).unwrap_or(false),
        position_ms: ms("elapsed"),
        duration_ms: ms("duration").filter(|d| *d > 0),
        at_ms: o.get("timestamp").and_then(|v| v.as_f64()).filter(|t| t.is_finite() && *t > 0.0).map_or(now_ms, |t| t as u64),
        url: None,
        id,
    };
    let artwork_id = o.get("artwork_id").and_then(|v| v.as_str()).map(str::to_owned);
    let artwork = o.get("artwork").and_then(|v| v.as_str()).and_then(decode);
    Some(Line::Playing { player: Box::new(player), artwork_id, artwork })
}

/// A cover from base64, if it's one (and not too big).
fn decode(base64: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    if base64.len() / 4 * 3 > crate::MAX_COVER + 3 {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(base64).ok().filter(|b| !b.is_empty() && b.len() <= crate::MAX_COVER)
}

/// The cover after a line: the one in it, or the one kept while its id stays.
fn keep_cover(kept: Option<Art>, player: &str, artwork_id: Option<String>, artwork: Option<Vec<u8>>) -> Option<Art> {
    match (artwork_id, artwork, kept) {
        (Some(id), Some(bytes), _) => Some(Art { id, player: player.to_owned(), bytes }),
        (Some(id), None, Some(kept)) if kept.id == id => Some(Art { player: player.to_owned(), ..kept }),
        _ => None,
    }
}

/// The names of the windows on screen. macOS gives other apps' window names
/// only to apps with the Screen Recording permission (which Go Live asks
/// for); without it this is mostly RustCord's own.
pub(crate) fn window_titles() -> Vec<String> {
    /// kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements.
    const ON_SCREEN: u32 = (1 << 0) | (1 << 4);
    // SAFETY: A list CoreGraphics makes (owned here, released below) or null.
    let list = unsafe { CGWindowListCopyWindowInfo(ON_SCREEN, 0) };
    if list.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // SAFETY: The list holds CFDictionaries (each checked) alive while it is;
    // their values are checked for their type before they're read.
    unsafe {
        for i in 0..CFArrayGetCount(list) {
            let window = CFArrayGetValueAtIndex(list, i);
            if window.is_null() || CFGetTypeID(window) != CFDictionaryGetTypeID() {
                continue;
            }
            // Apps' windows only: the menu bar, the Dock and the like are on
            // other layers.
            if number(CFDictionaryGetValue(window, kCGWindowLayer)).is_some_and(|layer| layer != 0) {
                continue;
            }
            if let Some(name) = string(CFDictionaryGetValue(window, kCGWindowName)).filter(|n| !n.is_empty()) {
                out.push(name);
            }
        }
        CFRelease(list);
    }
    out
}

type CFTypeRef = *const c_void;
type CFIndex = c_long;
type CFTypeID = c_ulong;

#[derive(Clone, Copy)]
#[repr(C)]
struct CFRange {
    location: CFIndex,
    length: CFIndex,
}

/// kCFStringEncodingUTF8.
const UTF8: u32 = 0x0800_0100;
/// kCFNumberSInt64Type.
const SINT64: CFIndex = 4;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFArrayGetCount(array: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, i: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFStringGetLength(s: CFTypeRef) -> CFIndex;
    fn CFStringGetBytes(s: CFTypeRef, range: CFRange, encoding: u32, loss: u8, external: u8, buf: *mut u8, max: CFIndex, used: *mut CFIndex) -> CFIndex;
    fn CFNumberGetValue(n: CFTypeRef, kind: CFIndex, out: *mut c_void) -> u8;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGWindowName: CFTypeRef;
    static kCGWindowLayer: CFTypeRef;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
}

/// The text of a string, None for anything else.
///
/// # Safety
/// `s` is null or a live CoreFoundation object.
unsafe fn string(s: CFTypeRef) -> Option<String> {
    // SAFETY: (The caller's.) A string, checked; first its size in UTF-8,
    // then its bytes into a buffer that size. What UTF-8 can't hold (a lone
    // surrogate) becomes "?".
    unsafe {
        if s.is_null() || CFGetTypeID(s) != CFStringGetTypeID() {
            return None;
        }
        let range = CFRange { location: 0, length: CFStringGetLength(s) };
        let mut size: CFIndex = 0;
        CFStringGetBytes(s, range, UTF8, b'?', 0, std::ptr::null_mut(), 0, &mut size);
        let mut bytes = vec![0u8; usize::try_from(size).ok()?];
        let mut used: CFIndex = 0;
        CFStringGetBytes(s, range, UTF8, b'?', 0, bytes.as_mut_ptr(), size, &mut used);
        bytes.truncate(usize::try_from(used).ok()?);
        Some(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}

/// A whole number's value, None for anything else.
///
/// # Safety
/// `n` is null or a live CoreFoundation object.
unsafe fn number(n: CFTypeRef) -> Option<i64> {
    // SAFETY: (The caller's.) A number, checked, read into an i64.
    unsafe {
        if n.is_null() || CFGetTypeID(n) != CFNumberGetTypeID() {
            return None;
        }
        let mut value = 0i64;
        CFNumberGetValue(n, SINT64, (&raw mut value).cast());
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_a_player() {
        let line = br#"{"bundle":"com.spotify.client","title":"Song","artist":"Artist","album":"Album","duration":215.5,"elapsed":12.25,"timestamp":1734550000000,"playing":true,"artwork_id":"aa19a78e404dea20","artwork":"Y292ZXI="}"#;
        let Some(Line::Playing { player, artwork_id, artwork }) = parse(line, 5) else { panic!("not a player") };
        assert_eq!(
            *player,
            Player {
                id: "com.spotify.client".into(),
                browser: false,
                title: "Song".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                playing: true,
                position_ms: Some(12_250),
                duration_ms: Some(215_500),
                at_ms: 1_734_550_000_000,
                url: None,
            }
        );
        assert_eq!(artwork_id.as_deref(), Some("aa19a78e404dea20"));
        assert_eq!(artwork.as_deref(), Some(&b"cover"[..]));
    }

    #[test]
    fn what_the_player_doesnt_say_is_left_out() {
        let line = br#"{"bundle":"com.google.Chrome","title":"Live","artist":"","album":"","duration":null,"elapsed":null,"timestamp":1000,"playing":false,"artwork_id":null}"#;
        let Some(Line::Playing { player, artwork_id, artwork }) = parse(line, 5) else { panic!("not a player") };
        assert!(player.browser);
        assert_eq!((player.position_ms, player.duration_ms, player.at_ms, player.playing), (None, None, 1000, false));
        assert_eq!((artwork_id, artwork), (None, None));
        let bare = br#"{"bundle":"x","title":"t","duration":0,"elapsed":-3}"#;
        let Some(Line::Playing { player, .. }) = parse(bare, 7) else { panic!("not a player") };
        assert_eq!((player.position_ms, player.duration_ms, player.at_ms), (None, None, 7), "no length, no negative position, read now");
    }

    #[test]
    fn null_is_nothing_and_junk_is_ignored() {
        assert_eq!(parse(b"null\n", 5), Some(Line::Nothing));
        assert_eq!(parse(b"", 5), None);
        assert_eq!(parse(b"{\"title\":", 5), None);
        assert_eq!(parse(b"[1,2]", 5), None);
        let Some(Line::Playing { artwork, .. }) = parse(br#"{"title":"t","artwork_id":"a","artwork":"not base64!"}"#, 5) else { panic!("not a player") };
        assert_eq!(artwork, None);
    }

    #[test]
    fn the_cover_stays_while_its_id_does() {
        let art = keep_cover(None, "a", Some("1".into()), Some(vec![1, 2]));
        assert_eq!(art, Some(Art { id: "1".into(), player: "a".into(), bytes: vec![1, 2] }));
        let art = keep_cover(art, "b", Some("1".into()), None);
        assert_eq!(art, Some(Art { id: "1".into(), player: "b".into(), bytes: vec![1, 2] }), "kept, for the player that shows it now");
        assert_eq!(keep_cover(art, "b", Some("2".into()), None), None, "another cover that didn't come");
        assert_eq!(keep_cover(Some(Art { id: "1".into(), player: "a".into(), bytes: vec![1] }), "a", None, None), None, "no cover");
    }
}
