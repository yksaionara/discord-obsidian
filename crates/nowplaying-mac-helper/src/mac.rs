//! MediaRemote, read from inside /usr/bin/perl. Its functions are looked up
//! by name, as mediaremote-adapter does (MediaRemote has no headers), with the
//! signatures that project declares for them. All of the work runs on one
//! serial queue: MediaRemote posts its notifications there and answers there.
// FFI: MediaRemote, CoreFoundation and libdispatch are C; each unsafe block
// says what it relies on.

use crate::line::{Info, Reading, Sent, MAX_COVER};
use block2::{Block, RcBlock};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString};
use std::ffi::{c_char, c_long, c_ulong, c_void};
use std::io::{Read, Write};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// Where MediaRemote is (its code is in the system's shared cache; CFBundle
/// finds it from here).
const MEDIA_REMOTE: &str = "/System/Library/PrivateFrameworks/MediaRemote.framework";

/// Changes come in bursts (a new track's title, state and cover one after
/// another): one read once they've come.
const GATHER_MS: i64 = 150;
/// How long a read waits for all of MediaRemote's answers.
const GIVE_UP_MS: i64 = 2_000;

/// What MediaRemote posts to Foundation's default notification center when
/// Now Playing changes: its info, whether it plays, which app it is.
const NOTIFICATIONS: [&str; 3] =
    ["kMRMediaRemoteNowPlayingInfoDidChangeNotification", "kMRMediaRemoteNowPlayingApplicationIsPlayingDidChangeNotification", "kMRMediaRemoteNowPlayingApplicationDidChangeNotification"];

/// Keys of the now playing info dictionary.
const TITLE: &str = "kMRMediaRemoteNowPlayingInfoTitle";
const ARTIST: &str = "kMRMediaRemoteNowPlayingInfoArtist";
const ALBUM: &str = "kMRMediaRemoteNowPlayingInfoAlbum";
/// Seconds (a number).
const DURATION: &str = "kMRMediaRemoteNowPlayingInfoDuration";
/// Seconds in (a number), as it was at TIMESTAMP (a date).
const ELAPSED: &str = "kMRMediaRemoteNowPlayingInfoElapsedTime";
const TIMESTAMP: &str = "kMRMediaRemoteNowPlayingInfoTimestamp";
/// 0 when paused (a number).
const RATE: &str = "kMRMediaRemoteNowPlayingInfoPlaybackRate";
/// The cover's bytes (data).
const ARTWORK: &str = "kMRMediaRemoteNowPlayingInfoArtworkData";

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
/// kCFNumberFloat64Type.
const FLOAT64: CFIndex = 6;
/// kCFURLPOSIXPathStyle.
const POSIX_PATH: CFIndex = 0;
/// Seconds from 1970 to 2001, where CoreFoundation's dates count from.
const UNIX_TO_CF_SECONDS: f64 = 978_307_200.0;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFDateGetTypeID() -> CFTypeID;
    fn CFDataGetTypeID() -> CFTypeID;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: CFIndex, encoding: u32, external: u8) -> CFTypeRef;
    fn CFStringGetLength(s: CFTypeRef) -> CFIndex;
    fn CFStringGetBytes(s: CFTypeRef, range: CFRange, encoding: u32, loss: u8, external: u8, buf: *mut u8, max: CFIndex, used: *mut CFIndex) -> CFIndex;
    fn CFNumberGetValue(n: CFTypeRef, kind: CFIndex, out: *mut c_void) -> u8;
    fn CFDateGetAbsoluteTime(d: CFTypeRef) -> f64;
    fn CFDataGetBytePtr(d: CFTypeRef) -> *const u8;
    fn CFDataGetLength(d: CFTypeRef) -> CFIndex;
    fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFURLCreateWithFileSystemPath(alloc: CFTypeRef, path: CFTypeRef, style: CFIndex, directory: u8) -> CFTypeRef;
    fn CFBundleCreate(alloc: CFTypeRef, url: CFTypeRef) -> CFTypeRef;
    fn CFBundleGetFunctionPointerForName(bundle: CFTypeRef, name: CFTypeRef) -> *mut c_void;
    fn CFAbsoluteTimeGetCurrent() -> f64;
    fn CFRunLoopGetCurrent() -> CFTypeRef;
    fn CFRunLoopTimerCreate(alloc: CFTypeRef, fire: f64, interval: f64, flags: c_ulong, order: CFIndex, callout: extern "C" fn(CFTypeRef, *mut c_void), context: *mut c_void) -> CFTypeRef;
    fn CFRunLoopAddTimer(run_loop: CFTypeRef, timer: CFTypeRef, mode: CFTypeRef);
    fn CFRunLoopRun();
}

// libdispatch, part of libSystem.
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: *mut c_void) -> *mut c_void;
    fn dispatch_time(when: u64, delta_ns: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

/// DISPATCH_TIME_NOW.
const NOW: u64 = 0;

// MediaRemote's functions, as mediaremote-adapter declares them. The queue
// is where the answer comes; the blocks are called once.
/// MRMediaRemoteRegisterForNowPlayingNotifications(dispatch_queue_t)
type Register = unsafe extern "C" fn(queue: *mut c_void);
/// MRMediaRemoteGetNowPlayingInfo(dispatch_queue_t, void (^)(NSDictionary *))
type GetInfo = unsafe extern "C" fn(queue: *mut c_void, done: &Block<dyn Fn(CFTypeRef)>);
/// MRMediaRemoteGetNowPlayingApplicationIsPlaying(dispatch_queue_t, void (^)(bool)),
/// the bool taken as a byte.
type GetPlaying = unsafe extern "C" fn(queue: *mut c_void, done: &Block<dyn Fn(u8)>);
/// MRMediaRemoteGetNowPlayingClient(dispatch_queue_t, void (^)(id))
type GetClient = unsafe extern "C" fn(queue: *mut c_void, done: &Block<dyn Fn(*mut AnyObject)>);
/// MRNowPlayingClientGetBundleIdentifier(id) -> CFStringRef, not retained
type ClientBundle = unsafe extern "C" fn(client: *mut AnyObject) -> CFTypeRef;

struct Api {
    register: Register,
    info: GetInfo,
    playing: Option<GetPlaying>,
    client: Option<GetClient>,
    client_bundle: Option<ClientBundle>,
}

impl Api {
    /// MediaRemote's functions, found the way mediaremote-adapter finds them
    /// (CFBundle). None without the two it can't do without.
    fn load() -> Option<Api> {
        let path = CfString::new(MEDIA_REMOTE)?;
        // SAFETY: A valid string; the URL is released below and the bundle
        // kept for the process's life (the functions are in it).
        let bundle = unsafe {
            let url = CFURLCreateWithFileSystemPath(ptr::null(), path.0, POSIX_PATH, 1);
            if url.is_null() {
                return None;
            }
            let bundle = CFBundleCreate(ptr::null(), url);
            CFRelease(url);
            bundle
        };
        if bundle.is_null() {
            return None;
        }
        // SAFETY: A live bundle and a valid name; the result is a function or null.
        let find = |name: &str| CfString::new(name).map_or(ptr::null_mut(), |name| unsafe { CFBundleGetFunctionPointerForName(bundle, name.0) });
        let (register, info) = (find("MRMediaRemoteRegisterForNowPlayingNotifications"), find("MRMediaRemoteGetNowPlayingInfo"));
        let (playing, client, client_bundle) = (find("MRMediaRemoteGetNowPlayingApplicationIsPlaying"), find("MRMediaRemoteGetNowPlayingClient"), find("MRNowPlayingClientGetBundleIdentifier"));
        if register.is_null() || info.is_null() {
            return None;
        }
        // SAFETY: Each non-null pointer is MediaRemote's function of that
        // name, whose signature is the type it becomes (see the types above).
        unsafe {
            Some(Api {
                register: std::mem::transmute::<*mut c_void, Register>(register),
                info: std::mem::transmute::<*mut c_void, GetInfo>(info),
                playing: (!playing.is_null()).then(|| std::mem::transmute::<*mut c_void, GetPlaying>(playing)),
                client: (!client.is_null()).then(|| std::mem::transmute::<*mut c_void, GetClient>(client)),
                client_bundle: (!client_bundle.is_null()).then(|| std::mem::transmute::<*mut c_void, ClientBundle>(client_bundle)),
            })
        }
    }
}

/// MediaRemote's functions, None where it isn't there.
static API: OnceLock<Option<Api>> = OnceLock::new();
/// The serial queue everything runs on.
static QUEUE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// The read under way, if any, and what changed meanwhile.
struct State {
    /// A read starts once the changes have gathered.
    scheduled: bool,
    /// Something changed during the read: read again after it.
    again: bool,
    rounds: u64,
    reading: Option<Reading>,
    sent: Sent,
}

static STATE: Mutex<State> = Mutex::new(State { scheduled: false, again: false, rounds: 0, reading: None, sent: Sent::new() });

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Perl calls this (as an XSUB it's handed perl's interpreter and the sub,
/// neither used). It never returns: the process ends when stdin or stdout
/// closes.
#[no_mangle]
pub extern "C" fn rustcord_nowplaying_run(_perl: *mut c_void, _sub: *mut c_void) {
    // A write to a closed stdout then fails (and ends the process, see
    // `send`) instead of a SIGPIPE ending it.
    // SAFETY: Ignoring a signal touches no Rust state.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    if !watch_stdin() {
        quit(1);
    }
    // Held for the process's life.
    let Some(_observers) = autoreleasepool(|_| start()) else { quit(1) };
    // The main thread runs its run loop, as an app's does, for anything
    // MediaRemote hands the main queue. A timer that never fires keeps it
    // from returning for want of something to wait on.
    // SAFETY: Plain CoreFoundation calls on this thread's own run loop; the
    // timer's callback does nothing.
    unsafe {
        let far = 100.0 * 365.0 * 24.0 * 3600.0;
        let timer = CFRunLoopTimerCreate(ptr::null(), CFAbsoluteTimeGetCurrent() + far, far, 0, 0, never, ptr::null_mut());
        if !timer.is_null() {
            CFRunLoopAddTimer(CFRunLoopGetCurrent(), timer, kCFRunLoopDefaultMode);
        }
    }
    loop {
        // SAFETY: Runs this thread's run loop.
        unsafe { CFRunLoopRun() };
        std::thread::sleep(Duration::from_secs(1));
    }
}

extern "C" fn never(_timer: CFTypeRef, _info: *mut c_void) {}

/// Ends the process at once.
fn quit(code: i32) -> ! {
    // SAFETY: _exit runs nothing else (no exit handlers of perl's or the
    // frameworks', which could race MediaRemote's threads).
    unsafe { libc::_exit(code) }
}

/// RustCord keeps stdin open while it wants readings: when it closes
/// (RustCord stopped listening, or quit), the process ends.
fn watch_stdin() -> bool {
    std::thread::Builder::new()
        .name("stdin".into())
        .spawn(|| {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 64];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => quit(0),
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => quit(0),
                }
            }
        })
        .is_ok()
}

/// Listens to MediaRemote and reads it once. None when MediaRemote isn't
/// there.
fn start() -> Option<Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>> {
    let api = API.get_or_init(Api::load).as_ref()?;
    // SAFETY: A serial queue (no attributes) with a constant label, kept for
    // the process's life.
    let queue = unsafe { dispatch_queue_create(c"rustcord.nowplaying".as_ptr(), ptr::null_mut()) };
    if queue.is_null() {
        return None;
    }
    QUEUE.store(queue, Ordering::Release);
    let center = NSNotificationCenter::defaultCenter();
    let observers = NOTIFICATIONS
        .iter()
        .map(|name| {
            let handler = RcBlock::new(|_: NonNull<NSNotification>| changed());
            // SAFETY: A valid name, from any sender; with no queue given the
            // block runs where MediaRemote posts (on `queue`). The center
            // copies the block, and the observers stay for the process's life.
            unsafe { center.addObserverForName_object_queue_usingBlock(Some(&*NSString::from_str(name)), None, None, &handler) }
        })
        .collect();
    // SAFETY: MediaRemote's function; `queue` lives for the process.
    unsafe { (api.register)(queue) };
    changed();
    Some(observers)
}

/// Now Playing changed: read it once the changes have gathered.
fn changed() {
    let mut s = state();
    if s.reading.is_some() {
        s.again = true;
    } else if !s.scheduled {
        s.scheduled = true;
        drop(s);
        after(GATHER_MS, read_now, 0);
    }
}

/// Calls `work` on the queue in `ms`, handing it `number`.
fn after(ms: i64, work: extern "C" fn(*mut c_void), number: u64) {
    let queue = QUEUE.load(Ordering::Acquire);
    if queue.is_null() {
        return;
    }
    // SAFETY: The queue lives for the process, `work` is a plain function,
    // and the context is a number, never used as a pointer.
    unsafe { dispatch_after_f(dispatch_time(NOW, ms * 1_000_000), queue, ptr::without_provenance_mut(number as usize), work) };
}

/// Asks MediaRemote for the info, whether it plays and which app it is.
extern "C" fn read_now(_: *mut c_void) {
    let (Some(api), queue) = (API.get().and_then(Option::as_ref), QUEUE.load(Ordering::Acquire)) else { return };
    let round = {
        let mut s = state();
        s.scheduled = false;
        s.again = false;
        s.rounds += 1;
        let round = s.rounds;
        s.reading = Some(Reading { round, asks_playing: api.playing.is_some(), asks_bundle: api.client.is_some(), ..Reading::default() });
        round
    };
    // The lock isn't held while asking: an answer could come at once.
    let on_info = RcBlock::new(move |info: CFTypeRef| {
        // SAFETY: MediaRemote's dictionary (or null), alive for the call.
        let info = autoreleasepool(|_| unsafe { read_info(info) });
        arrived(round, |r| r.info = Some(info));
    });
    // SAFETY: MediaRemote's function; it copies the block and calls it on `queue`.
    unsafe { (api.info)(queue, &on_info) };
    if let Some(ask) = api.playing {
        let on_playing = RcBlock::new(move |playing: u8| arrived(round, |r| r.playing = Some(playing != 0)));
        // SAFETY: As above.
        unsafe { ask(queue, &on_playing) };
    }
    if let Some(ask) = api.client {
        let own = api.client_bundle;
        let on_client = RcBlock::new(move |client: *mut AnyObject| {
            // SAFETY: MediaRemote's client object (or nil), alive for the call.
            let bundle = autoreleasepool(|_| unsafe { client_bundle(client, own) });
            arrived(round, |r| r.bundle = Some(bundle));
        });
        // SAFETY: As above.
        unsafe { ask(queue, &on_client) };
    }
    after(GIVE_UP_MS, give_up, round);
}

/// One of MediaRemote's answers to read `round`: kept, and the line written
/// once all have come.
fn arrived(round: u64, answer: impl FnOnce(&mut Reading)) {
    let mut s = state();
    match s.reading.as_mut() {
        Some(r) if r.round == round => answer(r),
        // An answer to a read given up on.
        _ => return,
    }
    if !s.reading.as_ref().is_some_and(Reading::complete) {
        return;
    }
    let Some(done) = s.reading.take() else { return };
    let line = done.line(&mut s.sent, now_ms());
    read_again_if_changed(s);
    if let Some(line) = line {
        send(&line);
    }
}

/// A read MediaRemote hasn't fully answered in time: written with what came
/// (so a song that stopped doesn't stay on), dropped without the info.
extern "C" fn give_up(round: *mut c_void) {
    let mut s = state();
    if !s.reading.as_ref().is_some_and(|r| r.round == round.addr() as u64) {
        return;
    }
    let line = s.reading.take().filter(|r| r.info.is_some()).and_then(|r| r.line(&mut s.sent, now_ms()));
    read_again_if_changed(s);
    if let Some(line) = line {
        send(&line);
    }
}

/// After a read: another one if something changed during it.
fn read_again_if_changed(mut s: MutexGuard<'_, State>) {
    if std::mem::take(&mut s.again) && !s.scheduled {
        s.scheduled = true;
        drop(s);
        after(GATHER_MS, read_now, 0);
    }
}

/// Writes a line; RustCord gone (stdout closed) ends the process.
fn send(line: &str) {
    let mut out = std::io::stdout().lock();
    if out.write_all(line.as_bytes()).and_then(|()| out.write_all(b"\n")).and_then(|()| out.flush()).is_err() {
        quit(0);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A CFString made here, released when dropped.
struct CfString(CFTypeRef);

impl CfString {
    fn new(s: &str) -> Option<CfString> {
        let len = CFIndex::try_from(s.len()).ok()?;
        // SAFETY: `len` valid UTF-8 bytes, copied (not kept) by the string.
        let string = unsafe { CFStringCreateWithBytes(ptr::null(), s.as_ptr(), len, UTF8, 0) };
        (!string.is_null()).then_some(CfString(string))
    }
}

impl Drop for CfString {
    fn drop(&mut self) {
        // SAFETY: Made (so owned) by `new`, released once.
        unsafe { CFRelease(self.0) };
    }
}

/// What the now playing info dictionary says; None when there's none
/// (nothing plays).
///
/// # Safety
/// `info` is null or a live CoreFoundation (or Foundation) object.
unsafe fn read_info(info: CFTypeRef) -> Option<Info> {
    // SAFETY: (The caller's.) Its type is checked before it's used as a
    // dictionary, and every value is checked the same way before it's read.
    unsafe {
        if info.is_null() || CFGetTypeID(info) != CFDictionaryGetTypeID() {
            return None;
        }
        let value = |key: &str| CfString::new(key).map_or(ptr::null(), |key| CFDictionaryGetValue(info, key.0));
        Some(Info {
            title: string(value(TITLE)).unwrap_or_default(),
            artist: string(value(ARTIST)).unwrap_or_default(),
            album: string(value(ALBUM)).unwrap_or_default(),
            duration: number(value(DURATION)),
            elapsed: number(value(ELAPSED)),
            rate: number(value(RATE)),
            timestamp_ms: date_ms(value(TIMESTAMP)),
            artwork: data(value(ARTWORK)),
        })
    }
}

/// The bundle ID of the app that plays, from MediaRemote's now playing
/// client: the app a helper process plays for where there's one (Safari, for
/// the WebKit process that plays its tabs), else the client's own.
///
/// # Safety
/// `client` is nil or a live Objective-C object.
unsafe fn client_bundle(client: *mut AnyObject, own: Option<ClientBundle>) -> Option<String> {
    // SAFETY: (The caller's.) A method is sent only after respondsToSelector:
    // says the object has it, and what comes back is checked to be a string
    // before it's read, within the caller's autorelease pool.
    unsafe {
        let object = client.as_ref()?;
        let method = |selector: Sel| -> Option<String> {
            let has: bool = msg_send![object, respondsToSelector: selector];
            if !has {
                return None;
            }
            let id: *mut AnyObject = msg_send![object, performSelector: selector];
            string(id.cast_const().cast()).filter(|s| !s.is_empty())
        };
        method(sel!(parentApplicationBundleIdentifier)).or_else(|| own.and_then(|own| string(own(client))).filter(|s| !s.is_empty())).or_else(|| method(sel!(bundleIdentifier)))
    }
}

/// The text of a string, None for anything else.
///
/// # Safety
/// `s` is null or a live CoreFoundation (or Foundation) object.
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
        CFStringGetBytes(s, range, UTF8, b'?', 0, ptr::null_mut(), 0, &mut size);
        let mut bytes = vec![0u8; usize::try_from(size).ok()?];
        let mut used: CFIndex = 0;
        CFStringGetBytes(s, range, UTF8, b'?', 0, bytes.as_mut_ptr(), size, &mut used);
        bytes.truncate(usize::try_from(used).ok()?);
        Some(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}

/// A number's value, None for anything else (or NaN, infinity).
///
/// # Safety
/// `n` is null or a live CoreFoundation (or Foundation) object.
unsafe fn number(n: CFTypeRef) -> Option<f64> {
    // SAFETY: (The caller's.) A number, checked, read into a double.
    unsafe {
        if n.is_null() || CFGetTypeID(n) != CFNumberGetTypeID() {
            return None;
        }
        let mut value = 0f64;
        CFNumberGetValue(n, FLOAT64, (&raw mut value).cast());
        value.is_finite().then_some(value)
    }
}

/// A date in Unix ms, None for anything else.
///
/// # Safety
/// `d` is null or a live CoreFoundation (or Foundation) object.
unsafe fn date_ms(d: CFTypeRef) -> Option<u64> {
    // SAFETY: (The caller's.) A date, checked.
    unsafe {
        if d.is_null() || CFGetTypeID(d) != CFDateGetTypeID() {
            return None;
        }
        let unix = CFDateGetAbsoluteTime(d) + UNIX_TO_CF_SECONDS;
        (unix.is_finite() && unix > 0.0).then_some((unix * 1000.0) as u64)
    }
}

/// The bytes of a data object of at most `MAX_COVER`, None for anything else.
///
/// # Safety
/// `d` is null or a live CoreFoundation (or Foundation) object.
unsafe fn data(d: CFTypeRef) -> Option<Vec<u8>> {
    // SAFETY: (The caller's.) Data, checked; its bytes are `len` long at the
    // pointer while it lives, and copied out.
    unsafe {
        if d.is_null() || CFGetTypeID(d) != CFDataGetTypeID() {
            return None;
        }
        let len = usize::try_from(CFDataGetLength(d)).ok().filter(|len| (1..=MAX_COVER).contains(len))?;
        let bytes = CFDataGetBytePtr(d);
        (!bytes.is_null()).then(|| std::slice::from_raw_parts(bytes, len).to_vec())
    }
}
