//! Linux: the MPRIS players on the session bus. Every player that shows in
//! the desktop's media controls (Firefox, Chrome, Spotify, VLC, KDE's browser
//! integration…) owns a bus name "org.mpris.MediaPlayer2.<name>" and keeps its
//! title, artist, album, cover, state and length as properties of
//! /org/mpris/MediaPlayer2. The bus says when any of them changes, and when a
//! player comes or goes, so nothing is read in between.

use crate::{Cover, Notify, Player};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use zbus::export::futures_core::Stream;
use zbus::message::Type::Signal;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

/// The players' bus names start with this and a dot; their Identity and
/// DesktopEntry are on the interface of the same name.
const MPRIS: &str = "org.mpris.MediaPlayer2";
/// Where a player keeps its properties, and the interface of what it plays.
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
/// How long the bus, or a player, may take to answer. A player that doesn't
/// is left out of that read.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// A new track changes its title, cover, state and length one after another:
/// one read after they've come.
const SETTLE: Duration = Duration::from_millis(150);

/// A property set, as `GetAll` gives it.
type Props = HashMap<String, OwnedValue>;
/// Each player's cover address (`mpris:artUrl`), as last read.
type Arts = Mutex<HashMap<String, String>>;

pub(crate) struct Watcher {
    stop: Option<oneshot::Sender<()>>,
    arts: Arc<Arts>,
}

impl Watcher {
    pub(crate) fn start(notify: Arc<Notify>) -> Option<Watcher> {
        let (stop, stopped) = oneshot::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let arts = Arc::new(Arts::default());
        let covers = arts.clone();
        std::thread::Builder::new().name("now playing".into()).spawn(move || run(&notify, &covers, stopped, ready_tx)).ok()?;
        ready_rx.recv().ok()?.then_some(Watcher { stop: Some(stop), arts })
    }

    pub(crate) fn cover(&self, player: &str) -> Option<Cover> {
        let art = self.arts.lock().unwrap_or_else(|e| e.into_inner()).get(player)?.clone();
        if has_scheme(&art, "https:") || has_scheme(&art, "http:") {
            return Some(Cover::Url(art));
        }
        // Chrome and Firefox write the cover to a file of their own and give
        // its address.
        if let Some(path) = file_path(&art) {
            return read_file(&path).map(Cover::Bytes);
        }
        data_uri(&art).map(Cover::Bytes)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

fn run(notify: &Notify, arts: &Arts, stopped: oneshot::Receiver<()>, ready: SyncSender<bool>) {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            log::info!("now playing: no runtime for D-Bus: {e}");
            let _ = ready.send(false);
            return;
        }
    };
    runtime.block_on(async {
        let listening = tokio::time::timeout(CALL_TIMEOUT, listen()).await.map_err(|_| "it didn't answer".to_owned()).and_then(|l| l.map_err(|e| e.to_string()));
        let (conn, mut streams) = match listening {
            Ok(listening) => listening,
            Err(e) => {
                log::info!("now playing: no D-Bus session bus, so no MPRIS players ({e})");
                let _ = ready.send(false);
                return;
            }
        };
        let _ = ready.send(true);
        // Each signal marks the players changed; the reads take the marks in.
        let (mark, mut changed) = watch::channel(());
        let signals = async {
            while messages(&mut streams).await {
                mark.send_replace(());
            }
        };
        let reads = async {
            loop {
                let players = read(&conn).await;
                *arts.lock().unwrap_or_else(|e| e.into_inner()) = players.iter().filter_map(|(p, art)| Some((p.id.clone(), art.clone()?))).collect();
                notify.set(players.into_iter().map(|(p, _)| p).collect());
                if changed.changed().await.is_err() {
                    break;
                }
                tokio::time::sleep(SETTLE).await;
                // What came while waiting is in the read below.
                let _ = changed.borrow_and_update();
            }
        };
        // The signals are taken in all the time, reads or not: a stream left
        // full would hold up every answer on the connection.
        tokio::select! {
            _ = stopped => {}
            () = signals => {
                log::info!("now playing: the D-Bus session bus closed");
                arts.lock().unwrap_or_else(|e| e.into_inner()).clear();
                notify.set(Vec::new());
            }
            () = reads => {}
        }
    });
}

/// Connects to the session bus and asks it for the signals that say the
/// players changed.
async fn listen() -> zbus::Result<(Connection, [MessageStream; 3])> {
    let conn = zbus::connection::Builder::session()?.method_timeout(CALL_TIMEOUT).build().await?;
    // A player's properties changed: its track, its state, its length…
    let properties = MatchRule::builder().msg_type(Signal).interface(PROPERTIES)?.member("PropertiesChanged")?.path(PATH)?.build();
    // It jumped somewhere in the track (where it is isn't signalled otherwise).
    let seeked = MatchRule::builder().msg_type(Signal).interface(PLAYER)?.member("Seeked")?.path(PATH)?.build();
    // A player came or went.
    let owners = MatchRule::builder().msg_type(Signal).interface(DBUS)?.member("NameOwnerChanged")?.arg0ns(MPRIS)?.build();
    let streams = [
        MessageStream::for_match_rule(properties, &conn, None).await?,
        MessageStream::for_match_rule(seeked, &conn, None).await?,
        MessageStream::for_match_rule(owners, &conn, None).await?,
    ];
    Ok((conn, streams))
}

/// Waits for signals on any of the streams and takes all that have come.
/// False once a stream has ended (the bus connection closed).
async fn messages(streams: &mut [MessageStream]) -> bool {
    std::future::poll_fn(|cx| {
        let mut any = false;
        for stream in streams.iter_mut() {
            loop {
                match Pin::new(&mut *stream).poll_next(cx) {
                    Poll::Ready(Some(_)) => any = true,
                    Poll::Ready(None) => return Poll::Ready(false),
                    Poll::Pending => break,
                }
            }
        }
        if any {
            Poll::Ready(true)
        } else {
            Poll::Pending
        }
    })
    .await
}

/// Every player as it is now, and its cover's address.
async fn read(conn: &Connection) -> Vec<(Player, Option<String>)> {
    let names = match conn.call_method(Some(DBUS), "/org/freedesktop/DBus", Some(DBUS), "ListNames", &()).await {
        Ok(reply) => reply.body().deserialize::<Vec<String>>(),
        Err(e) => Err(e),
    };
    let names = match names {
        Ok(names) => names,
        Err(e) => {
            log::debug!("now playing: the bus didn't list its names: {e}");
            return Vec::new();
        }
    };
    // All at once: a player that hangs holds up none of the others.
    let mut reads = tokio::task::JoinSet::new();
    for id in names.into_iter().filter(|n| n.strip_prefix(MPRIS).is_some_and(|rest| rest.starts_with('.'))) {
        let conn = conn.clone();
        reads.spawn(async move { read_player(&conn, id).await });
    }
    let mut out = Vec::new();
    while let Some(read) = reads.join_next().await {
        out.extend(read.ok().flatten());
    }
    out.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    out
}

/// One player and its cover's address; None if it didn't answer (it may have
/// just quit).
async fn read_player(conn: &Connection, id: String) -> Option<(Player, Option<String>)> {
    // GetAll gives Position too, which is read each time as it isn't signalled.
    let (player, root) = tokio::join!(properties(conn, &id, PLAYER), properties(conn, &id, MPRIS));
    let player = player.map_err(|e| log::debug!("now playing: {id} didn't answer: {e}")).ok()?;
    Some(to_player(id, &player, &root.unwrap_or_default(), crate::now_ms()))
}

/// A player's properties on one interface.
async fn properties(conn: &Connection, player: &str, interface: &str) -> zbus::Result<Props> {
    let reply = conn.call_method(Some(player), PATH, Some(PROPERTIES), "GetAll", &(interface,)).await?;
    reply.body().deserialize()
}

/// A player as its two property sets give it (those of
/// `org.mpris.MediaPlayer2.Player` and of `org.mpris.MediaPlayer2`), read at
/// `at_ms`, and its cover's address.
fn to_player(id: String, player: &Props, root: &Props, at_ms: u64) -> (Player, Option<String>) {
    let metadata = prop(player, "Metadata");
    let meta = |key: &str| metadata.and_then(|m| entry(m, key));
    let browser = crate::is_browser(&id) || crate::is_browser(&text(prop(root, "DesktopEntry"))) || crate::is_browser(&text(prop(root, "Identity")));
    let art = Some(text(meta("mpris:artUrl"))).filter(|a| !a.is_empty());
    let read = Player {
        id,
        browser,
        title: text(meta("xesam:title")),
        artist: text(meta("xesam:artist")),
        album: text(meta("xesam:album")),
        playing: text(prop(player, "PlaybackStatus")) == "Playing",
        position_ms: micros(prop(player, "Position")).map(|us| us / 1000),
        duration_ms: micros(meta("mpris:length")).map(|us| us / 1000).filter(|ms| *ms > 0),
        at_ms,
        // KDE's browser integration gives the page.
        url: Some(text(meta("xesam:url"))).filter(|u| !u.is_empty()),
    };
    (read, art)
}

fn prop<'a>(props: &'a Props, key: &str) -> Option<&'a Value<'static>> {
    props.get(key).map(|v| &**v)
}

/// What a variant holds (some players wrap a value in one more).
fn inner<'a, 'v>(mut value: &'a Value<'v>) -> &'a Value<'v> {
    while let Value::Value(boxed) = value {
        value = &**boxed;
    }
    value
}

/// One entry of a `Metadata` dictionary (`a{sv}`).
fn entry<'a, 'v>(metadata: &'a Value<'v>, key: &str) -> Option<&'a Value<'v>> {
    let Value::Dict(dict) = inner(metadata) else { return None };
    dict.iter().find(|(k, _)| matches!(inner(k), Value::Str(s) if &**s == key)).map(|(_, v)| v)
}

/// A string, or a list of them joined ("xesam:artist" is a list; some players
/// send one string).
fn text(value: Option<&Value<'_>>) -> String {
    match value.map(inner) {
        Some(Value::Str(s)) => (**s).to_owned(),
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(|v| match inner(v) {
                Value::Str(s) => Some(&**s),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// A number of microseconds, however wide the player sent it; None below zero.
fn micros(value: Option<&Value<'_>>) -> Option<u64> {
    match value.map(inner)? {
        Value::I64(n) => u64::try_from(*n).ok(),
        Value::U64(n) => Some(*n),
        Value::I32(n) => u64::try_from(*n).ok(),
        Value::U32(n) => Some(u64::from(*n)),
        _ => None,
    }
}

/// Whether `url` starts with `scheme`, in any case.
fn has_scheme(url: &str, scheme: &str) -> bool {
    url.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme))
}

/// The file a `file://` address names ("file:///tmp/.org.chromium.Chromium.Ab12Cd"),
/// decoded. Only files of this computer (no host, or "localhost").
fn file_path(url: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    if !has_scheme(url, "file://") {
        return None;
    }
    let rest = &url["file://".len()..];
    let path = if rest.starts_with('/') { rest } else { rest.strip_prefix("localhost").filter(|p| p.starts_with('/'))? };
    Some(PathBuf::from(std::ffi::OsString::from_vec(percent_decode(path))))
}

/// `%XX` escapes as the bytes they stand for; a stray `%` stays.
fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let hex = |i: usize| bytes.get(i).and_then(|&b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if let (b'%', Some(high), Some(low)) = (bytes[i], hex(i + 1), hex(i + 2)) {
            out.push((high * 16 + low) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// A cover's bytes: only a regular file (a pipe would wait for ever), and
/// only one a cover's size.
fn read_file(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let size = std::fs::metadata(path).ok().filter(|m| m.is_file())?.len();
    if size == 0 || size > crate::MAX_COVER as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(size as usize);
    std::fs::File::open(path).ok()?.take(crate::MAX_COVER as u64 + 1).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty() && bytes.len() <= crate::MAX_COVER).then_some(bytes)
}

/// The bytes of a base64 `data:` address ("data:image/png;base64,iVBOR…").
fn data_uri(url: &str) -> Option<Vec<u8>> {
    if !has_scheme(url, "data:") {
        return None;
    }
    let (kind, data) = url["data:".len()..].split_once(',')?;
    // Four characters hold three bytes: a big one is refused before decoding.
    if !kind.to_ascii_lowercase().ends_with(";base64") || data.len() / 4 * 3 > crate::MAX_COVER {
        return None;
    }
    base64(data).filter(|bytes| !bytes.is_empty() && bytes.len() <= crate::MAX_COVER)
}

/// Base64 in the standard or the URL-safe alphabet; padding and line breaks
/// are allowed.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0u32);
    for b in text.bytes() {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        bits = ((bits << 6) | u32::from(value)) & 0xffff;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

/// The titles of the windows the X server lists (`_NET_CLIENT_LIST`).
/// Wayland keeps its windows to itself: only X11 apps (through XWayland)
/// show, so a browser that runs on Wayland itself gives none.
pub(crate) fn window_titles() -> Vec<String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    // One read at a time, on a thread of its own: one stuck on an X server
    // that doesn't answer stays the only one, and the caller doesn't wait
    // for it long.
    static READING: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) || READING.swap(true, Ordering::AcqRel) {
        return Vec::new();
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let reading = std::thread::Builder::new().name("window titles".into()).spawn(move || {
        let titles = x11_titles().unwrap_or_default();
        READING.store(false, Ordering::Release);
        let _ = tx.send(titles);
    });
    if reading.is_err() {
        READING.store(false, Ordering::Release);
        return Vec::new();
    }
    rx.recv_timeout(Duration::from_millis(500)).unwrap_or_default()
}

/// Each listed window's `_NET_WM_NAME` (UTF-8), or its `WM_NAME` where it has
/// none. Each step asks about every window at once, then takes the answers.
fn x11_titles() -> Option<Vec<String>> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    // At most this many windows, and 1 KiB of each title (in 4-byte units).
    const WINDOWS: u32 = 1024;
    const TITLE: u32 = 256;
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let names: [&[u8]; 3] = [b"_NET_CLIENT_LIST", b"_NET_WM_NAME", b"UTF8_STRING"];
    let cookies = names.map(|name| conn.intern_atom(true, name));
    let mut atoms = [x11rb::NONE; 3];
    for (atom, cookie) in atoms.iter_mut().zip(cookies) {
        *atom = cookie.ok()?.reply().ok()?.atom;
    }
    let [client_list, net_wm_name, utf8_string] = atoms;
    // No such list: a window manager that doesn't keep one.
    if client_list == x11rb::NONE {
        return None;
    }
    let windows: Vec<u32> = conn.get_property(false, root, client_list, AtomEnum::WINDOW, 0, WINDOWS).ok()?.reply().ok()?.value32()?.collect();
    let cookies: Vec<_> = windows.iter().map(|&w| conn.get_property(false, w, net_wm_name, utf8_string, 0, TITLE)).collect();
    let (mut titles, mut unnamed) = (Vec::new(), Vec::new());
    for (&window, cookie) in windows.iter().zip(cookies) {
        match cookie.ok().and_then(|c| c.reply().ok()) {
            Some(r) if !r.value.is_empty() => titles.push(String::from_utf8_lossy(&r.value).into_owned()),
            _ => unnamed.push(window),
        }
    }
    let cookies: Vec<_> = unnamed.iter().map(|&w| conn.get_property(false, w, AtomEnum::WM_NAME, AtomEnum::ANY, 0, TITLE)).collect();
    for r in cookies.into_iter().filter_map(|c| c.ok()?.reply().ok()).filter(|r| !r.value.is_empty()) {
        // STRING is Latin-1; anything else is taken as UTF-8.
        let title = if r.type_ == u32::from(AtomEnum::STRING) { r.value.iter().map(|&b| char::from(b)).collect() } else { String::from_utf8_lossy(&r.value).into_owned() };
        titles.push(title);
    }
    Some(titles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn props(entries: Vec<(&str, Value<'static>)>) -> Props {
        entries.into_iter().map(|(k, v)| (k.to_owned(), OwnedValue::try_from(v).unwrap())).collect()
    }

    #[test]
    fn a_players_properties_make_a_player() {
        let metadata = HashMap::from([
            ("xesam:title", Value::from("Song")),
            ("xesam:artist", Value::from(vec!["One", "", "Two"])),
            ("xesam:album", Value::from("Album")),
            ("mpris:length", Value::from(215_000_000i64)),
            ("mpris:artUrl", Value::from("file:///tmp/cover.png")),
            ("xesam:url", Value::from("https://soundcloud.com/a/b")),
        ]);
        let player = props(vec![("Metadata", Value::from(metadata)), ("PlaybackStatus", Value::from("Playing")), ("Position", Value::from(12_345_678i64))]);
        let root = props(vec![("Identity", Value::from("Firefox")), ("DesktopEntry", Value::from("firefox"))]);
        let (read, art) = to_player("org.mpris.MediaPlayer2.plasma-browser-integration".into(), &player, &root, 99);
        assert_eq!(
            read,
            Player {
                id: "org.mpris.MediaPlayer2.plasma-browser-integration".into(),
                browser: true,
                title: "Song".into(),
                artist: "One, Two".into(),
                album: "Album".into(),
                playing: true,
                position_ms: Some(12_345),
                duration_ms: Some(215_000),
                at_ms: 99,
                url: Some("https://soundcloud.com/a/b".into()),
            }
        );
        assert_eq!(art.as_deref(), Some("file:///tmp/cover.png"));
    }

    #[test]
    fn lengths_come_in_any_width_and_missing_fields_stay_empty() {
        let wrapped = Value::Value(Box::new(Value::from(60_000_000i64)));
        for length in [Value::from(60_000_000u64), Value::from(60_000_000i32), wrapped] {
            let metadata = HashMap::from([("mpris:length", length), ("xesam:artist", Value::from("Solo"))]);
            let player = props(vec![("Metadata", Value::from(metadata)), ("PlaybackStatus", Value::from("Paused"))]);
            let (read, art) = to_player("org.mpris.MediaPlayer2.spotify".into(), &player, &Props::new(), 0);
            assert_eq!(read.duration_ms, Some(60_000));
            assert_eq!(read.artist, "Solo", "one string for an artist");
            assert!(!read.playing && !read.browser);
            assert_eq!((read.title.as_str(), read.position_ms, read.url, art), ("", None, None, None));
        }
        let (read, _) = to_player("org.mpris.MediaPlayer2.vlc".into(), &props(vec![("Position", Value::from(-5i64))]), &Props::new(), 0);
        assert_eq!((read.position_ms, read.duration_ms), (None, None));
    }

    #[test]
    fn the_browser_shows_in_the_desktop_entry() {
        let root = props(vec![("DesktopEntry", Value::from("google-chrome"))]);
        assert!(to_player("org.mpris.MediaPlayer2.instance123".into(), &Props::new(), &root, 0).0.browser);
    }

    #[test]
    fn file_addresses_are_decoded() {
        assert_eq!(file_path("file:///tmp/My%20Cover.png"), Some(PathBuf::from("/tmp/My Cover.png")));
        assert_eq!(file_path("FILE://localhost/tmp/a.jpg"), Some(PathBuf::from("/tmp/a.jpg")));
        assert_eq!(file_path("file:///music/100% hits.png"), Some(PathBuf::from("/music/100% hits.png")), "a stray % stays");
        assert_eq!(file_path("file:///tmp/%C3%A9t%C3%A9"), Some(PathBuf::from("/tmp/été")));
        assert_eq!(file_path("file:///tmp/%FF").unwrap().as_os_str().as_bytes(), b"/tmp/\xFF");
        assert_eq!(file_path("file://server/share/a.png"), None);
        assert_eq!(file_path("https://i.scdn.co/image/ab67"), None);
    }

    #[test]
    fn base64_data_addresses_are_decoded() {
        assert_eq!(data_uri("data:image/png;base64,aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(data_uri("DATA:image/png;BASE64,aGVs\nbG8"), Some(b"hello".to_vec()));
        assert_eq!(data_uri("data:image/png;base64,AAEC/w=="), Some(vec![0, 1, 2, 255]));
        assert_eq!(data_uri("data:image/png,hello"), None, "only base64");
        assert_eq!(data_uri("data:image/png;base64,a*b"), None);
        assert_eq!(data_uri("file:///tmp/a.png"), None);
    }
}
