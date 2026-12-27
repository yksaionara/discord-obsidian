//! Discord's startup settings, on Windows and Linux: "Automatically open Discord
//! Obsidian when your computer starts up" and "Start Discord Obsidian minimized".
//!
//! On Windows the first is the "Discord Obsidian" value in the list of what starts
//! when you sign in (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`,
//! the list Task Manager's Startup apps shows): the same value
//! Discord-Setup.exe's "Start automatically when Windows starts" writes, and
//! its uninstaller takes out. The app writes it only when the switch is
//! flipped, and only in an installed copy: a copy run from Downloads never
//! puts itself there. The second adds `--background` to that value (what the
//! installer writes): started that way, the app goes straight to the tray.
//!
//! On Linux it is a `rustcord.desktop` in the desktop's autostart folder
//! (`~/.config/autostart`), which GNOME, KDE, Xfce, Cinnamon and the others
//! start at login. The same rule holds: only the program `install.sh` or a
//! package manager installed puts itself there.

#[cfg(any(windows, test))]
use std::path::{Path, PathBuf};

/// What the sign-in entry passes with "Start Discord Obsidian minimized".
pub const START_MINIMIZED: &str = "--background";

/// Started at sign-in with "Start Discord Obsidian minimized" on.
pub fn started_minimized() -> bool {
    cfg!(any(windows, target_os = "linux")) && std::env::args_os().skip(1).any(|a| a == START_MINIMIZED)
}

#[cfg(windows)]
pub use win::{at_login, set};
#[cfg(target_os = "linux")]
pub use linux::{at_login, quoted as exec_word, set};

/// The sign-in entry's command for `exe`.
#[cfg(any(windows, test))]
fn command(exe: &Path, minimized: bool) -> std::ffi::OsString {
    let mut command = std::ffi::OsString::from("\"");
    command.push(exe);
    command.push("\"");
    if minimized {
        command.push(" ");
        command.push(START_MINIMIZED);
    }
    command
}

/// The program a sign-in entry's command starts.
#[cfg(any(windows, test))]
fn program(command: &str) -> Option<PathBuf> {
    let command = command.trim_start();
    let exe = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?.0,
        None => command.split(' ').next()?,
    };
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

/// Whether a sign-in entry's command starts the app minimized.
#[cfg(any(windows, target_os = "linux", test))]
fn minimized(command: &str) -> bool {
    command.split_whitespace().any(|a| a == START_MINIMIZED)
}

/// The same file? (Windows paths: case doesn't matter.)
#[cfg(any(windows, test))]
fn same_file(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

#[cfg(windows)]
mod win {
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ};

    const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    /// Task Manager's "Disabled" marks for that list, by value name.
    const APPROVED_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
    const NAME: &str = "Discord Obsidian";

    /// The last answer of `at_login`, and when it was read.
    static SEEN: Mutex<Option<(Instant, Option<bool>)>> = Mutex::new(None);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// The app's command in the Run list, if it has one.
    fn run_command() -> Option<String> {
        let (key, name) = (wide(RUN_KEY), wide(NAME));
        let mut bytes = 0u32;
        // SAFETY: NUL-terminated names; no buffer, so only the size is asked for.
        if unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut bytes) } != 0 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        // SAFETY: the buffer and its size in bytes are passed together.
        if unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut bytes) } != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    /// Turned off in Task Manager (its value's first byte is odd then).
    fn disabled_in_task_manager() -> bool {
        let (key, name) = (wide(APPROVED_KEY), wide(NAME));
        let mut data = [0u8; 12];
        let mut bytes = data.len() as u32;
        // SAFETY: NUL-terminated names; the buffer and its size in bytes.
        let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_BINARY, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut bytes) };
        read == 0 && bytes > 0 && data[0] & 1 == 1
    }

    /// Does Windows start `exe` when you sign in, and if so minimized? Read
    /// at most every two seconds: the settings page asks on every frame it
    /// draws, and Task Manager can change it meanwhile.
    pub fn at_login(exe: &Path) -> Option<bool> {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, on)) = *seen {
            if at.elapsed() < Duration::from_secs(2) {
                return on;
            }
        }
        let on = run_command()
            .filter(|c| super::program(c).is_some_and(|p| super::same_file(&p, exe)) && !disabled_in_task_manager())
            .map(|c| super::minimized(&c));
        *seen = Some((Instant::now(), on));
        on
    }

    /// Have Windows start `exe` when you sign in (with `--background`
    /// when `minimized`), or not. Only ever on the user's switch; if Windows
    /// refuses (false), the switch shows that by staying as it was.
    pub fn set(exe: &Path, on: bool, minimized: bool) -> bool {
        use std::os::windows::ffi::OsStrExt;
        let (run, approved, name) = (wide(RUN_KEY), wide(APPROVED_KEY), wide(NAME));
        // Read again next time it's asked.
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // A "Disabled" mark from Task Manager goes too: switched on here,
        // the app starts again.
        // SAFETY: NUL-terminated names; removes only the app's own value.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, approved.as_ptr(), name.as_ptr()) };
        let result = if on {
            let command: Vec<u16> = super::command(exe, minimized).encode_wide().chain(Some(0)).collect();
            // SAFETY: NUL-terminated names; `command` is a NUL-terminated
            // string of `len * 2` bytes, as REG_SZ wants.
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, run.as_ptr(), name.as_ptr(), REG_SZ, command.as_ptr().cast(), (command.len() * 2) as u32) }
        } else {
            // SAFETY: NUL-terminated names; removes only the app's own value.
            match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, run.as_ptr(), name.as_ptr()) } {
                ERROR_FILE_NOT_FOUND => 0,
                r => r,
            }
        };
        if result == 0 {
            log::info!("startup: Discord Obsidian {} when you sign in{}", if on { "opens" } else { "no longer opens" }, if on && minimized { ", minimized" } else { "" });
        } else {
            log::warn!("startup: couldn't change what Windows starts when you sign in (error {result})");
        }
        result == 0
    }
}

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// The last answer of `at_login`, and when it was read.
    static SEEN: Mutex<Option<(Instant, Option<bool>)>> = Mutex::new(None);

    /// The app's entry in the autostart folder. Its name is the app menu
    /// entry's: a desktop's own "add to autostart" copies that one here.
    fn entry_file() -> Option<PathBuf> {
        Some(directories::BaseDirs::new()?.config_dir().join("autostart").join("rustcord.desktop"))
    }

    /// `exe` as an `Exec=` line's first word: quoted, with what the Desktop
    /// Entry Specification wants escaped inside quotes, then once more as
    /// every value of the file (and `%`, which starts a field code).
    pub fn quoted(exe: &str) -> String {
        let mut out = String::from("\"");
        for c in exe.chars() {
            match c {
                '"' | '`' | '$' => out.extend(['\\', '\\', c]),
                '\\' => out.push_str("\\\\\\\\"),
                '%' => out.push_str("%%"),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    /// The program an `Exec=` line starts (the reverse of `quoted`, and bare
    /// words, as in a package's own entry).
    fn program(exec: &str) -> Option<String> {
        // The file's own escapes first.
        let mut value = String::new();
        let mut chars = exec.trim().chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next()? {
                    's' => value.push(' '),
                    't' => value.push('\t'),
                    'n' => value.push('\n'),
                    'r' => value.push('\r'),
                    c => value.push(c),
                },
                c => value.push(c),
            }
        }
        let mut program = String::new();
        let mut chars = value.chars().peekable();
        let in_quotes = chars.next_if_eq(&'"').is_some();
        loop {
            match chars.next() {
                Some('"') if in_quotes => break,
                Some('\\') if in_quotes => program.push(chars.next()?),
                Some('%') if chars.next_if_eq(&'%').is_some() => program.push('%'),
                Some(c) if !in_quotes && c.is_whitespace() => break,
                Some(c) => program.push(c),
                // A quote that never closes is no command.
                None if in_quotes => return None,
                None => break,
            }
        }
        (!program.is_empty()).then_some(program)
    }

    /// The autostart entry for `exe`.
    pub(super) fn entry(exe: &str, minimized: bool) -> String {
        let minimized = if minimized { format!(" {}", super::START_MINIMIZED) } else { String::new() };
        format!("[Desktop Entry]\nType=Application\nName=Discord Obsidian\nComment=A lightweight, native Discord client\nExec={}{minimized}\nIcon=rustcord\nTerminal=false\n", quoted(exe))
    }

    /// Does this autostart entry start `exe`? Not when it's switched off:
    /// `Hidden` is how the specification and KDE's settings do that,
    /// `X-GNOME-Autostart-enabled` how GNOME's do.
    pub(super) fn starts(entry: &str, exe: &str) -> bool {
        let mut group = "";
        let mut found = false;
        for line in entry.lines().map(str::trim) {
            if line.starts_with('[') {
                group = line;
            }
            if group != "[Desktop Entry]" {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            match (key.trim(), value.trim()) {
                ("Hidden", "true") | ("X-GNOME-Autostart-enabled", "false") => return false,
                // A name without a folder is looked up in PATH.
                ("Exec", exec) => found = program(exec).is_some_and(|p| p == exe || (!p.contains('/') && exe.rsplit('/').next() == Some(p.as_str()))),
                _ => {}
            }
        }
        found
    }

    /// Does the desktop start `exe` when you log in, and if so minimized? Read at most every two
    /// seconds: the settings page asks on every frame it draws, and the
    /// desktop's own settings can change it meanwhile.
    pub fn at_login(exe: &Path) -> Option<bool> {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, on)) = *seen {
            if at.elapsed() < Duration::from_secs(2) {
                return on;
            }
        }
        let on = entry_file().and_then(|f| std::fs::read_to_string(f).ok()).filter(|entry| starts(entry, &exe.to_string_lossy())).map(|entry| super::minimized(&entry));
        *seen = Some((Instant::now(), on));
        on
    }

    /// Have the desktop start `exe` when you log in (with
    /// `--background` when `minimized`), or not. Only ever on the user's
    /// switch; if it can't be written (false), the switch shows that by
    /// staying as it was.
    pub fn set(exe: &Path, on: bool, minimized: bool) -> bool {
        // Read again next time it's asked.
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let result = entry_file().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound)).and_then(|file| write(&file, exe, on, minimized));
        if let Err(e) = result {
            log::warn!("startup: couldn't change what starts when you log in: {e}");
            return false;
        }
        log::info!("startup: Discord Obsidian {} when you log in{}", if on { "opens" } else { "no longer opens" }, if on && minimized { ", minimized" } else { "" });
        true
    }

    pub(super) fn write(file: &Path, exe: &Path, on: bool, minimized: bool) -> std::io::Result<()> {
        if !on {
            return match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let exe = exe.to_str().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "the program's path isn't valid text"))?;
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        // Written beside it and moved into its place: the desktop's own
        // settings may have linked the app menu's entry here, and writing
        // through that link would change the menu's too.
        let new = file.with_extension("desktop.new");
        std::fs::write(&new, entry(exe, minimized))?;
        std::fs::rename(&new, file).inspect_err(|_| {
            let _ = std::fs::remove_file(&new);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_autostart_entry_starts_this_program() {
        use super::linux::{entry, starts};
        for exe in ["/home/a/.local/bin/rustcord", "/usr/bin/rustcord", "/home/a b/bin/rustcord", r#"/home/50%/a"b/$c/`d`/e\f/rustcord"#] {
            for minimized in [false, true] {
                let entry = entry(exe, minimized);
                assert!(starts(&entry, exe), "{entry}");
                assert_eq!(entry.contains(START_MINIMIZED), minimized);
                assert!(!starts(&entry, "/opt/other/rustcord"));
            }
        }
        assert!(entry("/home/a b/rustcord", true).contains("Exec=\"/home/a b/rustcord\" --background\n"));
        assert!(entry("/a$b/rustcord", false).contains(r#"Exec="/a\\$b/rustcord""#));
    }

    #[test]
    fn the_autostart_entry_can_be_switched_off_by_the_desktop() {
        use super::linux::{entry, starts};
        let exe = "/usr/bin/rustcord";
        let on = entry(exe, false);
        assert!(!starts(&format!("{on}Hidden=true\n"), exe));
        assert!(!starts(&format!("{on}X-GNOME-Autostart-enabled=false\n"), exe));
        assert!(starts(&format!("{on}Hidden=false\nX-GNOME-Autostart-enabled=true\n"), exe));
        // Copied from the app menu by the desktop's own settings.
        assert!(starts("[Desktop Entry]\nExec=rustcord\n", exe));
        // Another group's command (a menu action) isn't what starts.
        assert!(!starts("[Desktop Entry]\nExec=other\n[Desktop Action x]\nExec=rustcord\n", exe));
        assert!(!starts("[Desktop Entry]\nExec=\"/usr/bin/rustcord\n", exe));
        assert!(!starts("", exe));
    }

    #[test]
    fn the_autostart_entry_is_written_and_removed() {
        let dir = std::env::temp_dir().join(format!("rustcord-autostart-{}", std::process::id()));
        let file = dir.join("autostart").join("rustcord.desktop");
        let exe = Path::new("/usr/bin/rustcord");
        super::linux::write(&file, exe, true, true).unwrap();
        assert!(super::linux::starts(&std::fs::read_to_string(&file).unwrap(), "/usr/bin/rustcord"));
        super::linux::write(&file, exe, false, true).unwrap();
        assert!(!file.exists());
        // Off already: nothing to do.
        super::linux::write(&file, exe, false, false).unwrap();
        #[cfg(unix)]
        {
            // A link to the app menu's entry is replaced, not written through.
            let menu = dir.join("menu.desktop");
            std::fs::write(&menu, "menu").unwrap();
            std::os::unix::fs::symlink(&menu, &file).unwrap();
            super::linux::write(&file, exe, true, false).unwrap();
            assert_eq!(std::fs::read_to_string(&menu).unwrap(), "menu");
            assert!(super::linux::starts(&std::fs::read_to_string(&file).unwrap(), "/usr/bin/rustcord"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_sign_in_entry_starts_this_program() {
        let exe = Path::new(r"C:\Users\A B\AppData\Local\Programs\Discord Obsidian\Discord Obsidian.exe");
        assert_eq!(command(exe, false), r#""C:\Users\A B\AppData\Local\Programs\Discord Obsidian\Discord Obsidian.exe""#);
        let minimized = command(exe, true);
        // As Discord-Setup.exe writes it.
        assert_eq!(minimized, r#""C:\Users\A B\AppData\Local\Programs\Discord Obsidian\Discord Obsidian.exe" --background"#);
        assert_eq!(program(&minimized.to_string_lossy()).as_deref(), Some(exe));
        assert!(super::minimized(&minimized.to_string_lossy()));
        assert!(!super::minimized(&command(exe, false).to_string_lossy()));
        // Written by hand, without quotes, or by another program.
        assert_eq!(program(r"C:\Obsidian\obsidian.exe --background").as_deref(), Some(Path::new(r"C:\Obsidian\obsidian.exe")));
        assert_eq!(program(r#""C:\Obsidian"#), None);
        assert_eq!(program(""), None);
        assert!(same_file(Path::new(r"c:\users\a b\appdata\local\programs\discord obsidian\DISCORD OBSIDIAN.EXE"), exe));
        assert!(!same_file(Path::new(r"C:\Users\A B\Downloads\Discord Obsidian.exe"), exe));
    }
}
