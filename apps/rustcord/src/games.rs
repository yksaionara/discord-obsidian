//! Running game detection, always on as in
//! Discord's desktop app: the programs running on this computer are matched
//! against Discord's list of detectable games and the games added in
//! Settings → Registered Games, and the game found shows as "Playing …" in
//! your presence (when Share my activity is on).
//!
//! Discord's list is the one its apps download (Discord web as well, though
//! a browser can't see programs): `detectables/games-v1.json` from Discord's
//! CDN, asked for again at most once a day, with its ETag. Discord web never
//! asks the API for `/applications/detectable`, and neither does RustCord.
//! RustCord keeps this system's games from the list in a file in the cache
//! folder, and looks at the running programs every [`SCAN_EVERY`] on a
//! thread of its own. As in Discord's app, a program is a game by its file
//! name (and its path's end, when the list names folders), with the
//! arguments the list asks for on its command line (Minecraft is `javaw.exe`
//! running `net.minecraft.client.main.Main`); and a game the list has no
//! executables for, only its store's ID (most of the list), by where the
//! store installed it: Steam's library manifests, Epic's manifests, Ubisoft
//! Connect's installs, or the Microsoft Store package it runs from (by name,
//! as packages don't carry the Store's IDs). Only the executables are kept
//! in memory; the store IDs are read from the file when a store's game runs.
//! Each game can be switched off in Registered Games, and "Share my
//! activity" keeps it out of your presence.

use crate::play_time::{PlayTime, Reports};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where Discord's apps download the list from.
pub const LIST_URL: &str = "https://cdn.discordapp.com/detectables/games-v1.json";
/// The most of it that is read (it is a few megabytes).
pub const LIST_MAX_BYTES: usize = 64 << 20;
/// How long a downloaded list is used before it's asked for again (Discord's
/// `detectableGamesTtl`).
const LIST_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// A download that didn't arrive is asked for again after this long.
const LIST_RETRY: Duration = Duration::from_secs(60 * 60);
/// How often the running programs are looked at.
const SCAN_EVERY: Duration = Duration::from_secs(15);
/// How often a running game's play time is written down.
const SAVE_EVERY: Duration = Duration::from_secs(2 * 60);
/// The cache folder's copy of the list (this system's executables only).
const LIST_FILE: &str = "detectable-games.tsv";
/// The config folder's Registered Games.
const GAMES_FILE: &str = "games.json";
/// The list file's first line starts with this.
const LIST_HEADER: &str = "Discord Obsidian detectable games 2";

/// Discord's name for this system in the list's executables.
const OS: &str = if cfg!(windows) {
    "win32"
} else if cfg!(target_os = "macos") {
    "darwin"
} else {
    "linux"
};

/// The game being played now.
#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub name: String,
    /// Discord's ID for the game, when it's in Discord's list.
    pub application_id: Option<String>,
    /// The program's file name, lowercase.
    pub exe: String,
    /// Its folder's name and the file name ("win64/game.exe", lowercase): all
    /// of its path Discord is ever told (see `crate::play_time`).
    pub exe_path: String,
    /// Its process (Toggle Screen Share streams this process's window).
    pub pid: u32,
    /// When RustCord first saw it running (Unix milliseconds).
    pub since_ms: u64,
}

impl Playing {
    /// The game as a presence activity, as Discord's desktop app sends a
    /// detected game: "Playing <name>", since when, and its application.
    pub fn activity(&self) -> serde_json::Value {
        let mut a = serde_json::json!({ "type": 0, "name": self.name, "timestamps": { "start": self.since_ms } });
        if let Some(id) = &self.application_id {
            a["application_id"] = id.clone().into();
        }
        a
    }
}

/// A game in Registered Games: added by hand ("Add it!"), or one of
/// Discord's list that was detected here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Registered {
    /// The program's file name, lowercase ("mygame.exe").
    pub exe: String,
    /// The name it shows as ("Playing My Game").
    pub name: String,
    /// Discord's ID for it, when it's in Discord's list (such a game is
    /// matched by the list, and this entry only holds its switch).
    pub application_id: Option<String>,
    /// Not detected (its switch in Registered Games is off).
    pub off: bool,
}

/// The Registered Games, from the config folder (none when there's no file).
fn load_registered() -> Vec<Registered> {
    let Some(path) = crate::paths::config_dir().map(|d| d.join(GAMES_FILE)) else { return Vec::new() };
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Save the Registered Games (after a change).
fn save_registered(games: &[Registered]) {
    let Some(dir) = crate::paths::config_dir() else { return };
    if let Ok(json) = serde_json::to_vec_pretty(games) {
        let _ = write_replacing(&dir.join(GAMES_FILE), &json);
    }
}

/// Write a file whole, through a temporary one, so a crash never leaves half of it.
pub(crate) fn write_replacing(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let partial = path.with_extension("partial");
    let written = std::fs::write(&partial, bytes).and_then(|()| std::fs::rename(&partial, path));
    if let Err(e) = &written {
        let _ = std::fs::remove_file(&partial);
        log::warn!("games: couldn't write {} ({e})", path.display());
    }
    written
}

fn unix_now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

// ---- Discord's list ---------------------------------------------------------

/// A list-file field that isn't an executable starts with this (a store's SKU,
/// `*steam:<app ID>`, or another name of the game, `*alias:<name>`).
const STORE: char = '*';
/// Between an executable and the arguments its command line needs.
const ARGS: char = '\u{1f}';
/// The stores whose games Discord's list knows by the store's own ID: a game
/// installed by one is found by where it's installed, as Discord's app finds it.
const STORES: [&str; 5] = ["steam", "epic", "uplay", "xbox", "microsoft"];

/// Discord's list, as RustCord keeps it in memory: the games with this
/// system's executables in one text, a line each ("id\tname\texecutable\t…",
/// the executables lowercase with `/` between folders), and the executables
/// sorted by file name. The stores' IDs stay in the list file, read when a
/// game installed by a store runs ([`Stores`]).
#[derive(Debug, Default)]
struct Catalog {
    text: String,
    exes: Vec<Exe>,
    games: usize,
}

/// An executable in [`Catalog::text`]: where it is, and where its game's line starts.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Exe {
    at: u32,
    len: u32,
    line: u32,
}

/// The part of a list entry RustCord reads (the rest is skipped unread).
#[derive(Deserialize)]
struct Detectable {
    id: String,
    name: String,
    #[serde(default)]
    executables: Option<Vec<Executable>>,
    #[serde(default)]
    third_party_skus: Option<Vec<Sku>>,
    #[serde(default)]
    aliases: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Executable {
    #[serde(default)]
    os: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_launcher: bool,
    /// What the program's command line must have in it (Minecraft is
    /// `javaw.exe` running `net.minecraft.client.main.Main`).
    #[serde(default)]
    arguments: Option<String>,
}

/// The game in a store: Steam's app ID, Epic's app name, Ubisoft Connect's
/// install ID, the Microsoft Store's product ID.
#[derive(Deserialize)]
struct Sku {
    #[serde(default)]
    distributor: String,
    #[serde(default)]
    id: String,
}

/// An executable's file name (after its last `/`).
fn file_name(exe: &str) -> &str {
    exe.rsplit('/').next().unwrap_or(exe)
}

/// A list executable field: the executable, and the arguments its command line needs.
fn program(field: &str) -> (&str, Option<&str>) {
    match field.split_once(ARGS) {
        Some((exe, args)) => (exe, Some(args)),
        None => (field, None),
    }
}

/// A program's path in the list's form: lowercase, `/` between folders.
fn list_form(path: &str) -> String {
    path.to_lowercase().replace('\\', "/")
}

/// The process (as [`Playing::pid`] has it) whose window a Go Live window
/// source (`window:<handle>`) shows.
#[cfg(windows)]
pub fn window_pid(source_id: &str) -> Option<u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let handle = source_id.strip_prefix("window:")?.parse::<u64>().ok()?;
    let mut pid = 0u32;
    // SAFETY: only asks which process owns the window; a window that has
    // gone since gives 0.
    unsafe { GetWindowThreadProcessId(handle as usize as _, &mut pid) };
    (pid != 0).then_some(pid)
}

#[cfg(target_os = "macos")]
pub fn window_pid(source_id: &str) -> Option<u32> {
    voice::window_process(source_id)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn window_pid(_: &str) -> Option<u32> {
    None
}

/// The icon of a Go Live window source, as its title bar has it, else its
/// program's.
#[cfg(windows)]
pub fn window_icon(source_id: &str) -> Option<eframe::egui::ColorImage> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::Shell::ExtractIconExW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, GetClassLongPtrW, SendMessageTimeoutW, DI_NORMAL, GCLP_HICON, GCLP_HICONSM, HICON, ICON_BIG, ICON_SMALL2, SMTO_ABORTIFHUNG, WM_GETICON};
    const N: i32 = 32;
    let hwnd = source_id.strip_prefix("window:")?.parse::<u64>().ok()? as usize as _;
    // SAFETY: a window that has gone, or doesn't answer in time, gives no icon; those the
    // window gives stay its own, and what is made here is freed here. The bitmap's bits
    // (N x N x 4 bytes) are read before it is deleted.
    unsafe {
        let asked = |kind: u32| {
            let mut icon = 0usize;
            SendMessageTimeoutW(hwnd, WM_GETICON, kind as usize, 0, SMTO_ABORTIFHUNG, 100, &mut icon);
            icon
        };
        let mut icon = asked(ICON_BIG);
        for other in [|h| GetClassLongPtrW(h, GCLP_HICON), |h| GetClassLongPtrW(h, GCLP_HICONSM)] {
            if icon == 0 {
                icon = other(hwnd);
            }
        }
        if icon == 0 {
            icon = asked(ICON_SMALL2);
        }
        let mut icon = icon as HICON;
        let mut programs: HICON = std::ptr::null_mut();
        if icon.is_null() {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, window_pid(source_id)?);
            if process.is_null() {
                return None;
            }
            let mut path = [0u16; 1024];
            // (One short of the buffer, so it always ends in a zero.)
            let mut length = path.len() as u32 - 1;
            let named = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0;
            CloseHandle(process);
            if !named || ExtractIconExW(path.as_ptr(), 0, &mut programs, std::ptr::null_mut(), 1) == 0 || programs.is_null() {
                return None;
            }
            icon = programs;
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: N, biHeight: -N, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..std::mem::zeroed() };
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        let mut image = None;
        if !bitmap.is_null() && !bits.is_null() {
            let before = SelectObject(dc, bitmap as _);
            if DrawIconEx(dc, 0, 0, icon, N, N, 0, std::ptr::null_mut(), DI_NORMAL) != 0 {
                GdiFlush();
                let bgra = std::slice::from_raw_parts(bits.cast::<u8>(), (N * N * 4) as usize);
                // An icon of the old kind has no alpha: whatever it drew is opaque.
                let old = bgra.chunks_exact(4).all(|p| p[3] == 0);
                let pixels = bgra
                    .chunks_exact(4)
                    .map(|p| {
                        let alpha = if old && p[..3] != [0, 0, 0] { 255 } else { p[3] };
                        eframe::egui::Color32::from_rgba_premultiplied(p[2], p[1], p[0], alpha)
                    })
                    .collect();
                image = Some(eframe::egui::ColorImage { size: [N as usize; 2], pixels });
            }
            SelectObject(dc, before);
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap as _);
        }
        DeleteDC(dc);
        if !programs.is_null() {
            DestroyIcon(programs);
        }
        image
    }
}

#[cfg(not(windows))]
pub fn window_icon(_: &str) -> Option<eframe::egui::ColorImage> {
    None
}

/// One process's program, as game detection names it: its file name (lower
/// case; for a Windows program Wine runs, that program's) and its path.
/// For the game overlay, about the app in front.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn program_of(pid: u32) -> Option<(String, String)> {
    let p = os::process(pid)?;
    Some((p.name, p.path?))
}

/// Whether `path` (in the list's form) is `exe`: it ends with it, at a folder boundary.
fn path_is(path: &str, exe: &str) -> bool {
    path.len() >= exe.len() && path.ends_with(exe) && (path.len() == exe.len() || path.as_bytes()[path.len() - exe.len() - 1] == b'/')
}

/// Names and executables become one line of the list file: no tabs or line breaks in them.
fn tsv_field(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

/// Discord's list (its JSON) as the list file's lines, this system's games
/// only: entries are read one at a time, so the whole list is never held parsed.
fn list_text(json: &[u8]) -> serde_json::Result<String> {
    struct Entries<'a>(&'a mut String);
    impl<'de> serde::de::Visitor<'de> for Entries<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("Discord's list of detectable games")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while let Some(game) = seq.next_element::<Detectable>()? {
                add_line(self.0, game);
            }
            Ok(())
        }
    }
    let mut text = String::new();
    let mut de = serde_json::Deserializer::from_slice(json);
    serde::Deserializer::deserialize_seq(&mut de, Entries(&mut text))?;
    de.end()?;
    Ok(text)
}

/// One game's line: its executables for this system (launchers left out, as
/// they never show as playing), then the stores' IDs and, for a Microsoft
/// Store game, its other names. A game with neither is left out.
fn add_line(text: &mut String, game: Detectable) {
    let mut fields: Vec<String> = Vec::new();
    for e in game.executables.iter().flatten().filter(|e| e.os == OS && !e.is_launcher && !e.name.is_empty()) {
        // (">hl2.exe": the program by its file name.)
        let exe = list_form(e.name.trim_start_matches('>'));
        fields.push(match e.arguments.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            Some(args) => format!("{exe}{ARGS}{}", args.to_lowercase()),
            None => exe,
        });
    }
    let skus: Vec<&Sku> = game.third_party_skus.iter().flatten().filter(|s| STORES.contains(&s.distributor.as_str()) && !s.id.is_empty()).collect();
    fields.extend(skus.iter().map(|s| format!("{STORE}{}:{}", s.distributor, s.id)));
    if skus.iter().any(|s| matches!(s.distributor.as_str(), "xbox" | "microsoft")) {
        fields.extend(game.aliases.iter().flatten().map(|a| format!("{STORE}alias:{a}")));
    }
    if fields.is_empty() {
        return;
    }
    text.push_str(&tsv_field(&game.id));
    text.push('\t');
    text.push_str(&tsv_field(&game.name));
    for f in fields {
        text.push('\t');
        text.push_str(&tsv_field(&f));
    }
    text.push('\n');
}

/// The list file: a first line (header, ETag, when it was downloaded), then the games.
fn list_file(text: &str, etag: Option<&str>, fetched: u64) -> String {
    format!("{LIST_HEADER}\t{}\t{fetched}\n{text}", tsv_field(etag.unwrap_or("")))
}

/// The list file's first line: its ETag, when it was downloaded (Unix
/// seconds), and where the games start. `None`: not a list file of this version.
fn list_header(file: &str) -> Option<(Option<String>, u64, usize)> {
    let head_len = file.find('\n')? + 1;
    let mut head = file[..head_len].trim_end().split('\t');
    if head.next()? != LIST_HEADER {
        return None;
    }
    let etag = head.next().filter(|e| !e.is_empty()).map(String::from);
    let fetched = head.next()?.parse().ok()?;
    Some((etag, fetched, head_len))
}

impl Catalog {
    /// The games with executables, from the list file's lines.
    fn from_lines(lines: &str) -> Self {
        let mut c = Catalog::default();
        for l in lines.lines() {
            let mut fields = l.split('\t');
            let (Some(id), Some(name)) = (fields.next(), fields.next()) else { continue };
            let mut exes = fields.filter(|f| !f.is_empty() && !f.starts_with(STORE)).peekable();
            if exes.peek().is_none() {
                continue;
            }
            let line = c.text.len() as u32;
            c.text.push_str(id);
            c.text.push('\t');
            c.text.push_str(name);
            for e in exes {
                c.text.push('\t');
                let at = c.text.len();
                c.text.push_str(e);
                c.exes.push(Exe { at: at as u32, len: e.len() as u32, line });
            }
            c.text.push('\n');
            c.games += 1;
        }
        c.text.shrink_to_fit();
        c.sort();
        c
    }

    fn exe(&self, e: &Exe) -> &str {
        &self.text[e.at as usize..(e.at + e.len) as usize]
    }

    fn file_of(&self, e: &Exe) -> &str {
        file_name(program(self.exe(e)).0)
    }

    fn sort(&mut self) {
        let mut exes = std::mem::take(&mut self.exes);
        exes.sort_by(|a, b| self.file_of(a).cmp(self.file_of(b)));
        exes.shrink_to_fit();
        self.exes = exes;
    }

    /// The list file back: the list, its ETag, and when it was downloaded (Unix seconds).
    fn from_tsv(file: &str) -> Option<(Self, Option<String>, u64)> {
        let (etag, fetched, head) = list_header(file)?;
        Some((Self::from_lines(&file[head..]), etag, fetched))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.games
    }

    /// The game a running program is, (Discord's ID, name): by its file name
    /// (lowercase), asking for its whole path (in the list's form) only when
    /// an executable of that name names folders too, and for its command
    /// line (lowercase) only when the executable needs arguments.
    fn find(&self, name: &str, path: &mut impl FnMut() -> Option<String>, command_line: &mut impl FnMut() -> Option<String>) -> Option<(&str, &str)> {
        let from = self.exes.partition_point(|e| self.file_of(e) < name);
        let mut full: Option<Option<String>> = None;
        let mut line: Option<Option<String>> = None;
        for e in self.exes[from..].iter().take_while(|e| self.file_of(e) == name) {
            let (exe, args) = program(self.exe(e));
            if exe.len() != name.len() && !full.get_or_insert_with(&mut *path).as_deref().is_some_and(|p| path_is(p, exe)) {
                continue;
            }
            if args.is_some_and(|a| !line.get_or_insert_with(&mut *command_line).as_deref().is_some_and(|l| l.contains(a))) {
                continue;
            }
            let mut fields = self.text[e.line as usize..].splitn(3, '\t');
            return Some((fields.next()?, fields.next()?));
        }
        None
    }
}

/// The cache folder's copy of the list.
fn list_path() -> Option<PathBuf> {
    crate::paths::cache_dir().map(|d| d.join(LIST_FILE))
}

/// The saved list, its ETag and when it was downloaded (nothing saved: an empty list, never).
fn load_list() -> (Catalog, Option<String>, u64) {
    let file = list_path().and_then(|p| std::fs::read_to_string(p).ok());
    file.and_then(|f| Catalog::from_tsv(&f)).unwrap_or_default()
}

/// Discord's answer to the list request: the new list (saved in the cache
/// folder) or, when it hasn't changed (304), the saved one kept another day.
/// Runs on a blocking thread: the list is several megabytes of JSON.
pub fn save_list(answer: Option<(&[u8], Option<&str>)>) -> Result<usize, String> {
    let path = list_path().ok_or("no cache folder")?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let fetched = unix_now().as_secs();
    let (games, etag) = match answer {
        Some((json, etag)) => (list_text(json).map_err(|e| format!("Discord's list didn't read: {e}"))?, etag.map(String::from)),
        // (Not changed, but the saved list is gone, say the cache folder was
        // cleared: nothing to keep. The next try asks without the ETag.)
        None => {
            let mut file = std::fs::read_to_string(&path).map_err(|_| "the saved list is gone")?;
            let (etag, _, head) = list_header(&file).ok_or("the saved list is gone")?;
            file.drain(..head);
            (file, etag)
        }
    };
    // (A list that couldn't be saved is a failed try: asked for again an
    // hour later, not at once.)
    write_replacing(&path, list_file(&games, etag.as_deref(), fetched).as_bytes()).map_err(|e| format!("couldn't save the list: {e}"))?;
    let count = games.lines().count();
    drop(games);
    crate::diagnostics::release_this_threads_memory();
    Ok(count)
}

// ---- Games installed by a store ---------------------------------------------------

/// A game's ID in a store: (store, ID) as the list has it, or a Microsoft Store
/// package's name (the list has the Store's product IDs, which a package doesn't
/// carry, so its game is found by name).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum StoreKey {
    Sku(&'static str, String),
    Package(String),
}

/// How long what was read of a store's installs is trusted before a program
/// it doesn't know reads it again.
const STORES_REREAD: Duration = Duration::from_secs(60);

/// The stores' installs, as Discord's app reads them to find the games its list
/// knows only by the store's ID: Steam's libraries (`appmanifest_<id>.acf`, by
/// the game's folder under `steamapps/common`), Epic's manifests, Ubisoft
/// Connect's installs, and the Microsoft Store's packages (`AppxManifest.xml`,
/// in `WindowsApps` or `XboxGames`).
#[derive(Default)]
struct Stores {
    /// Each Steam library's games: its steamapps folder (lowercase) → when it
    /// was read, and each game's folder (lowercase) → app ID.
    steam: HashMap<String, (Instant, HashMap<String, String>)>,
    /// Epic's and Ubisoft's installs: folder (list form, ending in `/`) → game, and when read.
    installs: Option<(Instant, Vec<(String, StoreKey)>)>,
    /// A package folder's display name.
    packages: HashMap<String, Option<String>>,
    /// What each store's game is in Discord's list (Discord's ID, name), read from the list file once.
    games: HashMap<StoreKey, Option<(String, String)>>,
}

impl Stores {
    /// The store game a program at `path` belongs to.
    fn key_for(&mut self, path: &str) -> Option<StoreKey> {
        let slashed = path.replace('\\', "/");
        // (ASCII lowercase keeps every byte where it was, so `slashed` slices alike.)
        let lower = slashed.to_ascii_lowercase();
        if let Some(i) = lower.find("/steamapps/common/") {
            let steamapps = &slashed[..i + "/steamapps".len()];
            let folder = lower[i + "/steamapps/common/".len()..].split('/').next().filter(|f| !f.is_empty())?;
            return self.steam_app(steamapps, folder).map(|id| StoreKey::Sku("steam", id));
        }
        for (marker, inside) in [("/windowsapps/", ""), ("/xboxgames/", "/content")] {
            if let Some(i) = lower.find(marker) {
                let start = i + marker.len();
                let end = start + lower[start..].find('/')?;
                let folder = format!("{}{inside}", &slashed[..end]);
                return self.package(&folder).map(StoreKey::Package);
            }
        }
        let form = list_form(path);
        let fresh = self.installs.as_ref().is_some_and(|(at, _)| at.elapsed() < STORES_REREAD);
        if !fresh {
            self.installs = Some((Instant::now(), installs()));
        }
        self.installs.as_ref()?.1.iter().find(|(folder, _)| form.starts_with(folder.as_str())).map(|(_, key)| key.clone())
    }

    /// The app ID of the game in `folder` of a Steam library.
    fn steam_app(&mut self, steamapps: &str, folder: &str) -> Option<String> {
        let key = steamapps.to_ascii_lowercase();
        let known = self.steam.get(&key).is_some_and(|(at, apps)| apps.contains_key(folder) || at.elapsed() < STORES_REREAD);
        if !known {
            self.steam.insert(key.clone(), (Instant::now(), steam_library(Path::new(steamapps))));
        }
        self.steam.get(&key)?.1.get(folder).cloned()
    }

    /// A package folder's display name.
    fn package(&mut self, folder: &str) -> Option<String> {
        self.packages
            .entry(folder.to_ascii_lowercase())
            .or_insert_with(|| std::fs::read_to_string(Path::new(folder).join("AppxManifest.xml")).ok().and_then(|x| package_name(&x)))
            .clone()
    }

    /// The game of Discord's list a store's game is (Discord's ID, name).
    fn game(&mut self, key: &StoreKey) -> Option<(String, String)> {
        if let Some(found) = self.games.get(key) {
            return found.clone();
        }
        let found = list_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|f| store_game(&f, key));
        self.games.insert(key.clone(), found.clone());
        found
    }
}

/// A Steam library's games: each one's folder (lowercase) → app ID.
fn steam_library(steamapps: &Path) -> HashMap<String, String> {
    let Ok(dir) = std::fs::read_dir(steamapps) else { return HashMap::new() };
    dir.flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf")))
        .filter_map(|e| {
            let acf = std::fs::read_to_string(e.path()).ok()?;
            Some((vdf_value(&acf, "installdir")?.to_lowercase(), vdf_value(&acf, "appid")?.to_string()))
        })
        .collect()
}

/// A `"key"  "value"` line's value in a Steam (VDF) file.
fn vdf_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        let mut quoted = l.split('"').skip(1).step_by(2);
        let k = quoted.next()?;
        let v = quoted.next()?;
        k.eq_ignore_ascii_case(key).then_some(v)
    })
}

/// Epic's and Ubisoft Connect's installs: folder (list form, ending in `/`) → game.
fn installs() -> Vec<(String, StoreKey)> {
    let folder = |f: &str| {
        let f = list_form(f.trim());
        if f.ends_with('/') {
            f
        } else {
            format!("{f}/")
        }
    };
    let mut out = Vec::new();
    // Epic Games Launcher: a manifest (JSON) a game.
    if let Some(data) = std::env::var_os("ProgramData") {
        let manifests = Path::new(&data).join("Epic/EpicGamesLauncher/Data/Manifests");
        for e in std::fs::read_dir(manifests).into_iter().flatten().flatten() {
            if e.path().extension().is_none_or(|x| x != "item") {
                continue;
            }
            let Some(m) = std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { continue };
            let app = m["MainGameAppName"].as_str().filter(|a| !a.is_empty()).or_else(|| m["AppName"].as_str());
            if let (Some(at), Some(app)) = (m["InstallLocation"].as_str().filter(|l| !l.trim().is_empty()), app) {
                out.push((folder(at), StoreKey::Sku("epic", app.to_string())));
            }
        }
    }
    for (id, at) in os::ubisoft_installs() {
        if !at.trim().is_empty() {
            out.push((folder(&at), StoreKey::Sku("uplay", id)));
        }
    }
    // The deepest folder first, for one install inside another.
    out.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    out
}

/// A package's name from its `AppxManifest.xml`: its display name, or the end of
/// its identity ("ROBLOXCORPORATION.ROBLOX") when that is a resource reference.
fn package_name(xml: &str) -> Option<String> {
    let properties = &xml[xml.find("<Properties")?..];
    let shown = properties.split("<DisplayName>").nth(1)?.split("</DisplayName>").next()?.trim();
    if !shown.is_empty() && !shown.starts_with("ms-resource:") {
        return Some(shown.replace("&amp;", "&").replace("&apos;", "'").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">"));
    }
    let identity = &xml[xml.find("<Identity")?..];
    let name = identity.split(" Name=\"").nth(1)?.split('"').next()?;
    name.rsplit('.').next().filter(|n| !n.is_empty()).map(String::from)
}

/// A store's game in the list file's lines: by its store ID, or (a package) by
/// the name or another name of a Microsoft Store game.
fn store_game(file: &str, key: &StoreKey) -> Option<(String, String)> {
    let (_, _, head) = list_header(file)?;
    for l in file[head..].lines() {
        let mut fields = l.split('\t');
        let (Some(id), Some(name)) = (fields.next(), fields.next()) else { continue };
        let mut stores = fields.filter_map(|f| f.strip_prefix(STORE)?.split_once(':'));
        let hit = match key {
            StoreKey::Sku(store, sku) => stores.any(|(s, i)| s == *store && i.eq_ignore_ascii_case(sku)),
            StoreKey::Package(package) => {
                let same = |n: &str| n.to_lowercase() == package.to_lowercase();
                let (mut microsoft, mut alias) = (false, false);
                for (s, value) in stores {
                    microsoft |= matches!(s, "xbox" | "microsoft");
                    alias |= s == "alias" && same(value);
                }
                microsoft && (alias || same(name))
            }
        };
        if hit {
            return Some((id.to_string(), name.to_string()));
        }
    }
    None
}

// ---- The running programs -----------------------------------------------------

/// A running program.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Program {
    /// Its file name as it is, without the extension (a name to start from).
    pub title: String,
    /// Its file name, lowercase.
    pub exe: String,
}

/// One running process: its file name (lowercase), and how to get its path.
struct Process {
    name: String,
    /// The path, when listing the processes gave it.
    path: Option<String>,
    pid: u32,
}

/// Whether the game was switched off in Registered Games.
fn switched_off(games: &[Registered], exe: &str, application_id: Option<&str>) -> bool {
    games.iter().any(|g| g.off && if g.application_id.is_some() { g.application_id.as_deref() == application_id } else { g.exe == exe })
}

/// The paths of the running processes looked at so far (Windows lists
/// processes by file name only, and asking each one's path every scan would
/// open every process every time): pid → (file name, path).
type Paths = HashMap<u32, (String, Option<String>)>;

/// The game running now: the one already playing while it runs, else the
/// first program that is a game added by hand or one in Discord's list by
/// its executable, else the first one a store installed that the list has
/// by the store's ID. `users` tells whether a process (by its ID) is the
/// user's own: a service of the same name is never the game in the list
/// (Intel's `LMS.exe` is "Last Man Standing" there).
fn scan(processes: &[Process], catalog: &Catalog, games: &[Registered], before: Option<&Playing>, stores: &mut Stores, paths: &mut Paths, users: impl Fn(u32) -> bool) -> Option<Playing> {
    paths.retain(|pid, (name, _)| processes.iter().any(|p| p.pid == *pid && p.name == *name));
    let still = |b: &&Playing| processes.iter().any(|p| p.name == b.exe) && !switched_off(games, &b.exe, b.application_id.as_deref());
    if let Some(b) = before.filter(still) {
        return Some(b.clone());
    }
    let since_ms = unix_now().as_millis() as u64;
    let mut path_of = |p: &Process| match &p.path {
        Some(path) => Some(path.clone()),
        None => paths.entry(p.pid).or_insert_with(|| (p.name.clone(), os::path(p.pid))).1.clone(),
    };
    for p in processes {
        if let Some(g) = games.iter().find(|g| g.application_id.is_none() && g.exe == p.name) {
            if g.off {
                continue;
            }
            return Some(Playing { name: g.name.clone(), application_id: None, exe: p.name.clone(), exe_path: short_path(path_of(p), &p.name), pid: p.pid, since_ms });
        }
        let mut path = || path_of(p).map(|s| list_form(&s));
        let mut command_line = || os::command_line(p.pid).map(|c| c.to_lowercase());
        if let Some((id, name)) = catalog.find(&p.name, &mut path, &mut command_line) {
            if switched_off(games, &p.name, Some(id)) || !users(p.pid) {
                continue;
            }
            return Some(Playing { name: name.to_string(), application_id: Some(id.to_string()), exe: p.name.clone(), exe_path: short_path(path_of(p), &p.name), pid: p.pid, since_ms });
        }
    }
    for p in processes {
        let Some(key) = path_of(p).and_then(|path| stores.key_for(&path)) else { continue };
        let Some((id, name)) = stores.game(&key) else { continue };
        if !switched_off(games, &p.name, Some(&id)) {
            return Some(Playing { name, application_id: Some(id), exe: p.name.clone(), exe_path: short_path(path_of(p), &p.name), pid: p.pid, since_ms });
        }
    }
    None
}

/// The last folder of a program's path, and its name (see [`Playing::exe_path`]).
fn short_path(path: Option<String>, name: &str) -> String {
    let path = path.map_or_else(|| name.to_string(), |p| list_form(&p));
    let from = path.rmatch_indices('/').nth(1).map_or(0, |(at, _)| at + 1);
    path[from..].to_string()
}

/// Whether a process is one of `tools` (`crate::streamer::STREAMER_TOOLS`):
/// by its file name, and the folder before it where a tool names one; a
/// macOS app by its bundle among the path's folders.
fn is_streamer_tool(tools: &[&str], p: &Process, paths: &mut Paths) -> bool {
    tools.iter().any(|tool| {
        if tool.ends_with(".app") {
            p.path.as_deref().is_some_and(|path| path.split('/').any(|part| part.eq_ignore_ascii_case(tool)))
        } else if file_name(tool) != p.name {
            false
        } else if tool.contains('/') {
            let path = p.path.clone().or_else(|| paths.entry(p.pid).or_insert_with(|| (p.name.clone(), os::path(p.pid))).1.clone());
            path.is_some_and(|path| path_is(&list_form(&path), tool))
        } else {
            true
        }
    })
}

/// Folders whose programs are the system's own, never games (in the list's form).
fn system_folders() -> Vec<String> {
    if cfg!(windows) {
        std::env::var("SystemRoot").map(|root| vec![format!("{}/", list_form(&root))]).unwrap_or_default()
    } else if cfg!(target_os = "macos") {
        ["/system/", "/usr/libexec/", "/usr/sbin/", "/sbin/"].map(String::from).to_vec()
    } else {
        ["/usr/sbin/", "/sbin/", "/usr/libexec/", "/usr/lib/systemd/", "/lib/systemd/"].map(String::from).to_vec()
    }
}

/// The running programs, each once, by name (for "Add it!"): the system's
/// own and the ones whose path can't be read (protected ones) left out.
fn programs() -> Vec<Program> {
    let system = system_folders();
    let mut out: Vec<Program> = os::processes()
        .into_iter()
        .filter_map(|p| {
            let path = p.path.or_else(|| os::path(p.pid))?;
            let form = list_form(&path);
            if p.name.is_empty() || system.iter().any(|s| form.starts_with(s.as_str())) {
                return None;
            }
            // (The file name as it is, for a name to start from.)
            let shown = file_name(&path.replace('\\', "/")).to_string();
            let title = shown.rsplit_once('.').map_or(shown.as_str(), |(stem, _)| stem).to_string();
            Some(Program { title, exe: p.name })
        })
        .collect();
    out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then_with(|| a.exe.cmp(&b.exe)));
    out.dedup_by(|a, b| a.exe == b.exe);
    out
}

#[cfg(windows)]
mod os {
    use super::Process;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

    /// The running processes by file name (Windows gives no paths here).
    pub fn processes() -> Vec<Process> {
        let me = std::process::id();
        let mut out = Vec::new();
        // SAFETY: a process snapshot (TH32CS_SNAPPROCESS) walked with a
        // correctly sized entry, then closed.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snap, &mut e);
            while more != 0 {
                if e.th32ProcessID != 0 && e.th32ProcessID != me {
                    let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                    out.push(Process { name: String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase(), path: None, pid: e.th32ProcessID });
                }
                more = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    /// A process's whole path (asked for only when a game's executable
    /// names folders, and for "Add it!").
    pub fn path(pid: u32) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: the handle is checked, used for this query only, and
        // closed; Windows is told the buffer's size and writes `len` back.
        let ok = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            ok
        };
        ok.then(|| String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]))
    }

    /// A process's command line (asked for only when a game's executable
    /// needs arguments): `NtQueryInformationProcess`'s ProcessCommandLineInformation.
    pub fn command_line(pid: u32) -> Option<String> {
        use std::sync::OnceLock;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        type Query = unsafe extern "system" fn(windows_sys::Win32::Foundation::HANDLE, u32, *mut core::ffi::c_void, u32, *mut u32) -> i32;
        /// A UNICODE_STRING, which the answer starts with.
        #[repr(C)]
        struct Text {
            length: u16,
            maximum: u16,
            buffer: *const u16,
        }
        const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
        static QUERY: OnceLock<Option<Query>> = OnceLock::new();
        let query = (*QUERY.get_or_init(|| {
            let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
            // SAFETY: ntdll is always loaded; the function is looked up by
            // its exported name and has this signature.
            unsafe {
                let module = GetModuleHandleW(ntdll.as_ptr());
                GetProcAddress(module, c"NtQueryInformationProcess".as_ptr().cast()).map(|f| std::mem::transmute::<_, Query>(f))
            }
        }))?;
        // SAFETY: the handle is checked and closed; the buffer (8-byte
        // aligned) is the size Windows asked for, and the string it points
        // into lies within it.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut size = 0u32;
            query(h, PROCESS_COMMAND_LINE_INFORMATION, std::ptr::null_mut(), 0, &mut size);
            let mut buf = vec![0u64; (size as usize).div_ceil(8).max(2)];
            let status = query(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut size);
            CloseHandle(h);
            if status < 0 {
                return None;
            }
            let text = &*(buf.as_ptr() as *const Text);
            if text.buffer.is_null() {
                return None;
            }
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(text.buffer, usize::from(text.length) / 2)))
        }
    }

    /// Ubisoft Connect's installs: (install ID, folder), from the registry.
    pub fn ubisoft_installs() -> Vec<(String, String)> {
        use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ};
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let mut out = Vec::new();
        let root = wide(r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs");
        let value = wide("InstallDir");
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: the key is opened read-only, walked with buffers whose sizes
        // Windows is told, and closed.
        unsafe {
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, root.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return out;
            }
            for i in 0.. {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                    break;
                }
                let mut dir = [0u16; 1024];
                let mut bytes = (dir.len() * 2) as u32;
                if RegGetValueW(key, name.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), dir.as_mut_ptr().cast(), &mut bytes) == 0 {
                    let chars = (bytes as usize / 2).min(dir.len());
                    let dir = String::from_utf16_lossy(&dir[..chars]).trim_end_matches('\0').to_string();
                    out.push((String::from_utf16_lossy(&name[..len as usize]), dir));
                }
            }
            RegCloseKey(key);
        }
        out
    }

    /// Whether a process runs in this user's session (asked only of a game
    /// found in the list): Windows' services run in session 0, and one that
    /// can't be looked at isn't a program this user started.
    pub fn users(pid: u32) -> bool {
        use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        let (mut mine, mut theirs) = (0u32, 0u32);
        // SAFETY: each call only writes the session ID it's given room for.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut mine) != 0 && ProcessIdToSessionId(pid, &mut theirs) != 0 && mine == theirs }
    }
}

/// The program file of process `pid` (Windows).
#[cfg(windows)]
pub fn process_path(pid: u32) -> Option<String> {
    os::path(pid)
}

#[cfg(target_os = "linux")]
mod os {
    use super::Process;

    /// The running processes this user may look at, with their paths (`/proc/<pid>/exe`).
    pub fn processes() -> Vec<Process> {
        let me = std::process::id();
        let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
        dir.flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()).filter(|&pid| pid != me).filter_map(process).collect()
    }

    pub fn process(pid: u32) -> Option<Process> {
        let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?.to_string_lossy().into_owned();
        // (A program replaced while running reads "… (deleted)".)
        let path = path.strip_suffix(" (deleted)").unwrap_or(&path).to_string();
        Some(Process { name: super::file_name(&path).to_lowercase(), path: Some(path), pid })
    }

    pub fn path(_pid: u32) -> Option<String> {
        None
    }

    /// `/proc/<pid>/cmdline`, its arguments joined by spaces.
    pub fn command_line(pid: u32) -> Option<String> {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(String::from_utf8_lossy(&raw).replace('\0', " ").trim_end().to_string())
    }

    pub fn ubisoft_installs() -> Vec<(String, String)> {
        Vec::new()
    }

    /// (Only this user's processes are listed: another user's `exe` can't be read.)
    pub fn users(_pid: u32) -> bool {
        true
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::Process;

    /// The running processes this user may look at, with their paths
    /// (libproc: no program is started for it).
    pub fn processes() -> Vec<Process> {
        let me = std::process::id();
        // SAFETY: a null buffer asks for the count only.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if count <= 0 {
            return Vec::new();
        }
        // Room for processes started in between.
        let mut pids = vec![0 as libc::pid_t; count as usize + 64];
        let bytes = (pids.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: the buffer is `bytes` long and libproc is told so.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        pids.truncate(n.max(0) as usize);
        pids.into_iter().filter(|&p| p > 0 && p as u32 != me).filter_map(|pid| process(pid as u32)).collect()
    }

    pub fn process(pid: u32) -> Option<Process> {
        let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is PROC_PIDPATHINFO_MAXSIZE bytes and libproc is told so.
        let len = unsafe { libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
        let path = String::from_utf8_lossy(buf.get(..usize::try_from(len).ok().filter(|n| *n > 0)?)?).into_owned();
        Some(Process { name: super::file_name(&path).to_lowercase(), path: Some(path), pid })
    }

    pub fn path(_pid: u32) -> Option<String> {
        None
    }

    pub fn command_line(_pid: u32) -> Option<String> {
        None
    }

    pub fn ubisoft_installs() -> Vec<(String, String)> {
        Vec::new()
    }

    /// Whether a process (asked only of a game found in the list) is this
    /// user's: the system's daemons run as other users.
    pub fn users(pid: u32) -> bool {
        // SAFETY: a zeroed plain C struct, filled by libproc, which is told its size.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: as above; `getuid` can't fail.
        unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) == size && info.pbi_uid == libc::getuid() }
    }
}

/// Elsewhere: no programs are seen.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod os {
    use super::Process;

    pub fn processes() -> Vec<Process> {
        Vec::new()
    }

    pub fn path(_pid: u32) -> Option<String> {
        None
    }

    pub fn command_line(_pid: u32) -> Option<String> {
        None
    }

    pub fn ubisoft_installs() -> Vec<(String, String)> {
        Vec::new()
    }

    pub fn users(_pid: u32) -> bool {
        true
    }
}

// ---- The detection thread ---------------------------------------------------------

/// What RustCord asks the detection thread.
enum Ask {
    /// The Registered Games changed.
    Games(Vec<Registered>),
    /// Discord's list was downloaded again (or found unchanged): read it.
    Reload,
    /// List the running programs (for "Add it!").
    Programs,
    /// Forget when and how long a game was played (its ID in Discord's list,
    /// its program).
    Forget(Option<String>, String),
}

/// What the detection thread tells RustCord.
enum Report {
    /// The game being played now changed (None: none).
    Playing(Option<Playing>),
    /// Discord's list is missing or a day old: download it (sending this ETag).
    ListDue(Option<String>),
    /// The running programs.
    Programs(Vec<Program>),
    /// A streaming program (OBS, XSplit, …) started running, or none runs any more.
    StreamerTools(bool),
    /// The game is still being played: its time was saved.
    StillPlaying,
}

/// The detection thread, while the experiment is on. Dropping it ends the thread.
struct Detector {
    asks: mpsc::Sender<Ask>,
    reports: mpsc::Receiver<Report>,
}

impl Detector {
    fn start(games: Vec<Registered>, times: Arc<Mutex<PlayTime>>, ctx: eframe::egui::Context) -> Option<Self> {
        let (asks, asked) = mpsc::channel();
        let (report, reports) = mpsc::channel();
        let tell = move |r: Report| {
            let _ = report.send(r);
            ctx.request_repaint();
        };
        std::thread::Builder::new().name("game detection".into()).spawn(move || run(&asked, tell, games, &times)).ok()?;
        Some(Self { asks, reports })
    }

    fn ask(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }
}

/// The play times, whatever happened to another thread that held them.
pub fn lock(times: &Mutex<PlayTime>) -> MutexGuard<'_, PlayTime> {
    times.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run(asked: &mpsc::Receiver<Ask>, tell: impl Fn(Report), mut games: Vec<Registered>, times: &Mutex<PlayTime>) {
    *lock(times) = PlayTime::load();
    let (mut looked_at, mut saved_at) = (Instant::now(), Instant::now());
    let (mut catalog, mut etag, mut fetched) = load_list();
    let can_save = list_path().is_some();
    let mut asked_for_list: Option<Instant> = None;
    let mut playing: Option<Playing> = None;
    let mut stores = Stores::default();
    let mut paths = Paths::new();
    let mut looked = false;
    let mut streaming = false;
    loop {
        // Discord's list, once a day (a download that didn't come is asked
        // for again an hour later).
        let old = unix_now().saturating_sub(Duration::from_secs(fetched)) >= LIST_TTL;
        if can_save && old && asked_for_list.is_none_or(|at| at.elapsed() >= LIST_RETRY) {
            asked_for_list = Some(Instant::now());
            // (The ETag only with the list still saved: the cache folder may
            // have been cleared since, and "not changed" would leave nothing.)
            let saved = list_path().is_some_and(|p| p.is_file());
            tell(Report::ListDue(etag.clone().filter(|_| saved)));
        }
        let processes = os::processes();
        let now = scan(&processes, &catalog, &games, playing.as_ref(), &mut stores, &mut paths, os::users);
        // How long it was played: the time since the last look, unless the
        // computer slept in between.
        let since = std::mem::replace(&mut looked_at, Instant::now()).elapsed();
        if let Some(p) = &now {
            let same = playing.as_ref().is_some_and(|before| before.exe == p.exe && before.application_id == p.application_id);
            let time = if same && since < SCAN_EVERY * 3 { since } else { Duration::ZERO };
            lock(times).played(p, time, chrono::Local::now());
        }
        // (The first look is told even when it finds nothing.)
        let first = !std::mem::replace(&mut looked, true);
        if first || now != playing {
            if playing.is_some() || now.is_some() {
                lock(times).save();
                saved_at = Instant::now();
            }
            playing = now;
            tell(Report::Playing(playing.clone()));
        } else if playing.is_some() && saved_at.elapsed() >= SAVE_EVERY {
            lock(times).save();
            saved_at = Instant::now();
            tell(Report::StillPlaying);
        }
        // The same look serves Streamer Mode's automatic switch.
        let tools = processes.iter().any(|p| is_streamer_tool(crate::streamer::STREAMER_TOOLS, p, &mut paths));
        if tools != streaming {
            streaming = tools;
            tell(Report::StreamerTools(tools));
        }
        match asked.recv_timeout(SCAN_EVERY) {
            Ok(Ask::Games(g)) => games = g,
            Ok(Ask::Reload) => {
                (catalog, etag, fetched) = load_list();
                stores.games.clear();
                asked_for_list = None;
                crate::diagnostics::release_this_threads_memory();
            }
            Ok(Ask::Programs) => tell(Report::Programs(programs())),
            Ok(Ask::Forget(application_id, exe)) => {
                let mut times = lock(times);
                times.forget(application_id.as_deref(), &exe);
                times.save();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if playing.is_some() {
        lock(times).save();
    }
}

// ---- In the app -------------------------------------------------------------------

/// Game detection's side in the app: the thread while the experiment is
/// on, and what it found.
#[derive(Default)]
pub struct Games {
    detector: Option<Detector>,
    /// Detection was started (the experiment is on).
    pub on: bool,
    pub registered: Vec<Registered>,
    pub playing: Option<Playing>,
    /// The thread has looked at least once: with no game above, none runs.
    pub looked: bool,
    /// The running programs for "Add it!" (None until the thread answers).
    pub programs: Option<Vec<Program>>,
    /// "Add it!" is open: the program picked, and the name typed.
    pub adding: Option<(Option<String>, String)>,
    /// The detected game last put in your presence (None: nothing yet this session).
    pub sent: Option<Option<serde_json::Value>>,
    /// When and how long each game was played here.
    pub times: Arc<Mutex<PlayTime>>,
    /// What Discord was told of it, for Recent Activity.
    pub reports: Reports,
}

/// What [`Games::poll`] found.
#[derive(Default)]
pub struct Polled {
    /// The game being played changed.
    pub playing: bool,
    /// Discord's list is due: download it, sending this ETag.
    pub list_due: Option<Option<String>>,
    /// A streaming program started (`true`) or stopped running (`false`).
    pub streamer_tools: Option<bool>,
}

impl Games {
    pub fn start(&mut self, ctx: &eframe::egui::Context) {
        self.on = true;
        self.registered = load_registered();
        self.detector = Detector::start(self.registered.clone(), self.times.clone(), ctx.clone());
    }

    /// Forget when and how long a game was played.
    pub fn forget(&self, application_id: Option<&str>, exe: &str) {
        lock(&self.times).forget(application_id, exe);
        if let Some(d) = &self.detector {
            d.ask(Ask::Forget(application_id.map(String::from), exe.to_string()));
        }
    }

    /// Switched off: the thread ends, and the game it found is forgotten
    /// (what went into your presence is kept, to be cleared).
    pub fn stop(&mut self) {
        *self = Self { sent: self.sent.take(), ..Self::default() };
    }

    /// What the thread said since the last look.
    pub fn poll(&mut self) -> Polled {
        let mut out = Polled::default();
        let Some(d) = &self.detector else { return out };
        for r in d.reports.try_iter() {
            match r {
                Report::Playing(p) => {
                    match &p {
                        Some(g) => log::info!("games: playing {} ({})", g.name, g.exe),
                        None => log::info!("games: no game running"),
                    }
                    self.playing = p;
                    self.looked = true;
                    out.playing = true;
                }
                Report::ListDue(etag) => out.list_due = Some(etag),
                Report::Programs(p) => self.programs = Some(p),
                Report::StreamerTools(on) => out.streamer_tools = Some(on),
                Report::StillPlaying => {}
            }
        }
        // A game of Discord's list played here for the first time joins
        // Registered Games, where it can be switched off (as in Discord's app).
        if let Some(p) = self.playing.as_ref().filter(|_| out.playing) {
            if p.application_id.is_some() && !self.registered.iter().any(|g| g.application_id == p.application_id) {
                self.registered.insert(0, Registered { exe: p.exe.clone(), name: p.name.clone(), application_id: p.application_id.clone(), off: false });
                self.changed();
            }
        }
        out
    }

    /// The Registered Games changed: saved, and the thread told.
    pub fn changed(&mut self) {
        save_registered(&self.registered);
        if let Some(d) = &self.detector {
            d.ask(Ask::Games(self.registered.clone()));
        }
    }

    /// Discord's list was saved again: the thread reads it.
    pub fn list_saved(&self) {
        if let Some(d) = &self.detector {
            d.ask(Ask::Reload);
        }
    }

    /// "Add it!": the running programs are listed.
    pub fn ask_programs(&mut self) {
        self.programs = None;
        if let Some(d) = &self.detector {
            d.ask(Ask::Programs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"[
        {"id": "1", "name": "Solo Game", "aliases": ["Solo"], "executables": [
            {"os": "win32", "name": "solo.exe", "is_launcher": false},
            {"os": "linux", "name": "solo", "is_launcher": false},
            {"os": "darwin", "name": "solo.app/contents/macos/solo", "is_launcher": false}]},
        {"id": "2", "name": "Deep Game", "executables": [
            {"os": "win32", "name": "deep/bin/game.exe", "is_launcher": false},
            {"os": "linux", "name": "deep/bin/game", "is_launcher": false},
            {"os": "darwin", "name": "deep/bin/game", "is_launcher": false}]},
        {"id": "3", "name": "A Launcher", "executables": [
            {"os": "win32", "name": "launcher.exe", "is_launcher": true},
            {"os": "linux", "name": "launcher", "is_launcher": true},
            {"os": "darwin", "name": "launcher", "is_launcher": true}]},
        {"id": "4", "name": "Picky Game", "executables": [
            {"os": "win32", "name": "game.exe", "is_launcher": false, "arguments": "--picky"},
            {"os": "linux", "name": "game", "is_launcher": false, "arguments": "--picky"},
            {"os": "darwin", "name": "game", "is_launcher": false, "arguments": "--picky"}]},
        {"id": "5", "name": "Elsewhere", "executables": [{"os": "nintendo", "name": "x.exe"}]},
        {"id": "6", "name": "Steam Only", "third_party_skus": [{"distributor": "steam", "id": "4262460"}, {"distributor": "google_play", "id": "x"}]},
        {"id": "7", "name": "ROBLOX", "aliases": ["Roblox"], "executables": [{"os": "win32", "name": "robloxplayerbeta.exe"}],
            "third_party_skus": [{"distributor": "xbox", "id": "9NBLGGGZM6WM"}]},
        {"id": "8", "name": "Epic Only", "executables": null, "third_party_skus": [{"distributor": "epic", "id": "Carnation"}]},
        {"id": "9", "name": "Phone Only", "third_party_skus": [{"distributor": "google_play", "id": "y"}]}
    ]"#;

    fn exe(name: &str) -> String {
        if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        }
    }

    fn file(etag: Option<&str>) -> String {
        list_file(&list_text(LIST.as_bytes()).unwrap(), etag, 1_700_000_000)
    }

    /// The list keeps this system's games, launchers left out, and matches by
    /// file name, a folder-naming executable by its path's end only, and one
    /// that needs arguments by its command line too.
    #[test]
    fn the_list_matches_programs() {
        let (catalog, _, _) = Catalog::from_tsv(&file(None)).unwrap();
        let with_exes = if cfg!(windows) { 4 } else { 3 };
        assert_eq!(catalog.len(), with_exes, "{catalog:?}");
        let no_path = &mut || None;
        let no_line = &mut || None;
        if cfg!(target_os = "macos") {
            let mut solo = || Some("/applications/solo.app/contents/macos/solo".to_string());
            assert_eq!(catalog.find("solo", &mut solo, no_line), Some(("1", "Solo Game")));
        } else {
            assert_eq!(catalog.find(&exe("solo"), no_path, no_line), Some(("1", "Solo Game")));
        }
        assert_eq!(catalog.find(&exe("launcher"), no_path, no_line), None);
        // "game" names folders: the path decides; or the command line for Picky Game.
        assert_eq!(catalog.find(&exe("game"), no_path, no_line), None);
        let mut deep = || Some(format!("c:/games/deep/bin/{}", exe("game")));
        assert_eq!(catalog.find(&exe("game"), &mut deep, no_line), Some(("2", "Deep Game")));
        let mut elsewhere = || Some(format!("c:/games/notdeep/bin/{}", exe("game")));
        assert_eq!(catalog.find(&exe("game"), &mut elsewhere, no_line), None);
        let mut picky = || Some("game --picky --fullscreen".to_string());
        assert_eq!(catalog.find(&exe("game"), &mut elsewhere, &mut picky), Some(("4", "Picky Game")));
        assert!(path_is("c:/x/deep/bin/game.exe", "deep/bin/game.exe"));
        assert!(!path_is("c:/x/undeep/bin/game.exe", "deep/bin/game.exe"));
        assert_eq!(list_form(r"C:\Games\Deep\Bin\Game.exe"), "c:/games/deep/bin/game.exe");
    }

    /// Games a store installed are found by their store's ID (Steam's app ID,
    /// Epic's app name) or, a Microsoft Store package, by name; a game the list
    /// has for phones only isn't kept.
    #[test]
    fn store_games_are_found_by_their_ids() {
        let file = file(None);
        let steam = StoreKey::Sku("steam", "4262460".into());
        assert_eq!(store_game(&file, &steam), Some(("6".into(), "Steam Only".into())));
        assert_eq!(store_game(&file, &StoreKey::Sku("epic", "CARNATION".into())), Some(("8".into(), "Epic Only".into())));
        assert_eq!(store_game(&file, &StoreKey::Package("Roblox".into())), Some(("7".into(), "ROBLOX".into())));
        assert_eq!(store_game(&file, &StoreKey::Package("Steam Only".into())), None, "not a Microsoft Store game");
        assert_eq!(store_game(&file, &StoreKey::Sku("google_play", "y".into())), None);
        assert!(!file.contains("Phone Only"));
        let manifest = r#"<Package><Identity Name="ROBLOXCORPORATION.ROBLOX" Version="2.0.0.0"/><Properties><DisplayName>ms-resource:AppName</DisplayName></Properties></Package>"#;
        assert_eq!(package_name(manifest).as_deref(), Some("ROBLOX"));
        let manifest = r#"<Package><Identity Name="A.B"/><Properties><DisplayName>Tom &amp; Jerry</DisplayName></Properties></Package>"#;
        assert_eq!(package_name(manifest).as_deref(), Some("Tom & Jerry"));
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"4262460\"\n\t\"installdir\"\t\t\"Rob Run\"\n}";
        assert_eq!((vdf_value(acf, "appid"), vdf_value(acf, "installdir")), (Some("4262460"), Some("Rob Run")));
    }

    /// A service that shares a listed game's file name (Intel's `LMS.exe`
    /// and "Last Man Standing") isn't played; the user's own program is.
    #[test]
    fn services_are_never_the_listed_game() {
        let catalog = Catalog::from_tsv(&file(None)).unwrap().0;
        let process = |pid| Process { name: exe("solo"), path: Some(exe("solo")), pid };
        let look = |processes: &[Process]| scan(processes, &catalog, &[], None, &mut Stores::default(), &mut Paths::new(), |pid| pid != 7).map(|p| p.pid);
        assert_eq!(look(&[process(7)]), None);
        assert_eq!(look(&[process(7), process(8)]), Some(8));
    }

    /// A Steam game's program is found through its library's manifests.
    #[test]
    fn steam_libraries_name_their_games() {
        let dir = std::env::temp_dir().join(format!("obsidian-steam-test-{}", std::process::id()));
        let steamapps = dir.join("steamapps");
        std::fs::create_dir_all(steamapps.join("common/Rob Run")).unwrap();
        std::fs::write(steamapps.join("appmanifest_4262460.acf"), "\"AppState\"\n{\n\t\"appid\"\t\t\"4262460\"\n\t\"installdir\"\t\t\"Rob Run\"\n}\n").unwrap();
        let mut stores = Stores::default();
        let exe = steamapps.join("common/Rob Run/Binaries/Win64/RobRun-Win64-Shipping.exe");
        assert_eq!(stores.key_for(&exe.to_string_lossy()), Some(StoreKey::Sku("steam", "4262460".into())));
        assert_eq!(stores.key_for(&steamapps.join("common/Other/x.exe").to_string_lossy()), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The list file reads back as it was written, ETag and age included,
    /// and a file that isn't one (or of an older version) reads as nothing.
    #[test]
    fn the_list_file_reads_back() {
        let (back, etag, fetched) = Catalog::from_tsv(&file(Some("\"abc\""))).expect("a list file");
        let (direct, _, _) = Catalog::from_tsv(&file(None)).unwrap();
        assert_eq!((&back.text, &back.exes, etag.as_deref(), fetched), (&direct.text, &direct.exes, Some("\"abc\""), 1_700_000_000));
        assert!(!back.text.contains('*'), "store IDs stay in the file: {}", back.text);
        assert!(Catalog::from_tsv("something else\t1\t2\n").is_none());
        assert!(Catalog::from_tsv("Discord Obsidian detectable games\t\t1\n1\tx\tx.exe\n").is_none(), "the old version");
        assert!(list_text(b"{\"not\": \"a list\"}").is_err());
    }

    /// A game switched off stays undetected: one added by hand by its
    /// program, one of Discord's list by its ID.
    #[test]
    fn switched_off_games_are_skipped() {
        let by_hand = Registered { exe: "mine.exe".into(), name: "Mine".into(), application_id: None, off: true };
        let listed = Registered { exe: "game.exe".into(), name: "Deep Game".into(), application_id: Some("2".into()), off: true };
        let games = [by_hand, listed];
        assert!(switched_off(&games, "mine.exe", None));
        assert!(switched_off(&games, "other.exe", Some("2")));
        assert!(!switched_off(&games, "game.exe", Some("3")), "another game with the same program name");
        assert!(!switched_off(&games, "solo.exe", None));
    }

    /// A detected game goes out as Discord's desktop app sends one.
    #[test]
    fn a_game_is_an_activity() {
        let p = Playing { name: "Deep Game".into(), application_id: Some("2".into()), exe: "game.exe".into(), exe_path: "bin/game.exe".into(), pid: 7, since_ms: 5 };
        assert_eq!(p.activity(), serde_json::json!({ "type": 0, "name": "Deep Game", "application_id": "2", "timestamps": { "start": 5 } }));
        let own = Playing { application_id: None, ..p };
        assert!(own.activity().get("application_id").is_none());
    }
}
