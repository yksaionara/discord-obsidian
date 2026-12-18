//! Keys read system-wide, also while a game or any other app is in front, as
//! Discord's keybinds are: Push to Talk's shortcut, and the Toggle Mute and
//! Toggle Deafen keybinds (a key, or keys held together such as Ctrl+Shift+M).
//! Windows only; elsewhere nothing is ever pressed.
//!
//! While any of them is set, a small thread looks at the keys every 8 ms: it
//! tells the voice engine whether to send, and hands a pressed keybind to the
//! app (waking it). The key still reaches the app in front, as with Discord.
//! A keybind without Ctrl, Alt, Shift or the Windows key doesn't fire while
//! you're typing in Discord Obsidian. With nothing set the thread sleeps.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, Once, OnceLock};

/// The Push-to-Talk key (a Windows virtual-key code); 0 = voice activity.
static PTT_KEY: AtomicU32 = AtomicU32::new(0);
static WATCHER: Once = Once::new();

/// What a keybind does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    ToggleMute,
    ToggleDeafen,
}

/// The keybinds (each the keys held together), set from Voice & Video's prefs.
static BINDS: Mutex<Vec<(Action, Vec<u32>)>> = Mutex::new(Vec::new());
/// Keybinds pressed since the app last looked.
static PRESSED: Mutex<Vec<Action>> = Mutex::new(Vec::new());
/// Whether you're typing in Discord Obsidian right now.
static TYPING: AtomicBool = AtomicBool::new(false);
/// To wake the app when a keybind is pressed.
static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

/// The modifier keys (left and right Shift, Ctrl, Alt, and the Windows keys).
const MODIFIERS: [u32; 8] = [0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0x5b, 0x5c];

pub fn is_modifier(vk: u32) -> bool {
    MODIFIERS.contains(&vk)
}

/// Set the keybinds; an empty list of keys is a keybind not set.
pub fn set_keybinds(binds: &[(Action, &[u32])]) {
    let list: Vec<(Action, Vec<u32>)> = binds.iter().filter(|(_, keys)| !keys.is_empty()).map(|(a, keys)| (*a, keys.to_vec())).collect();
    let any = !list.is_empty();
    if let Ok(mut b) = BINDS.lock() {
        *b = list;
    }
    if any {
        start_watcher();
    }
}

/// Each frame: tells the watcher whether you're typing in Discord Obsidian
/// (and how to wake the app), and gives the keybinds pressed since the last call.
pub fn poll(ctx: &eframe::egui::Context, typing: bool) -> Vec<Action> {
    let _ = CTX.set(ctx.clone());
    TYPING.store(typing, Ordering::Relaxed);
    match PRESSED.lock() {
        Ok(mut p) if !p.is_empty() => std::mem::take(&mut *p),
        _ => Vec::new(),
    }
}

/// Whether the keybind `keys` is held now: all its keys, and no modifier it
/// doesn't have (so V doesn't fire on Ctrl+V). A mouse button set on its own
/// counts with any held: Shift held to run in a game mustn't stop it.
fn held(keys: &[u32]) -> bool {
    !keys.is_empty()
        && keys.iter().all(|k| pressed(*k))
        && (matches!(keys, [k] if is_mouse_button(*k)) || MODIFIERS.iter().all(|m| keys.contains(m) || !pressed(*m)))
}

/// The keys held together for a keybind being recorded: once a key that isn't
/// a modifier goes down, the modifiers held with it and that key. None until then.
pub fn combo_pressed() -> Option<Vec<u32>> {
    let key = (4..=254u32).filter(|vk| !matches!(vk, 7 | 0x10..=0x12) && !is_modifier(*vk)).find(|vk| pressed(*vk))?;
    let mut keys: Vec<u32> = MODIFIERS.iter().copied().filter(|m| pressed(*m)).collect();
    keys.push(key);
    Some(keys)
}

/// What to call a keybind ("CTRL + SHIFT + M").
pub fn combo_name(keys: &[u32]) -> String {
    keys.iter().map(|k| name(*k)).collect::<Vec<_>>().join(" + ")
}

/// How long you keep sending after letting go (Discord's default release delay).
const RELEASE_MS: u64 = 20;

#[cfg(windows)]
pub fn pressed(vk: u32) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    vk != 0 && unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0
}

#[cfg(not(windows))]
pub fn pressed(_: u32) -> bool {
    false
}

/// A key or extra mouse button that is down right now (for recording a
/// shortcut). The left and right mouse buttons don't count: they're how you
/// click the button that records.
pub fn any_pressed() -> Option<u32> {
    // 4 middle button, 5/6 side buttons, 8.. keyboard. The generic Shift /
    // Ctrl / Alt codes (0x10–0x12) are skipped for their left/right ones.
    (4..=254u32).filter(|vk| !matches!(vk, 7 | 0x10..=0x12)).find(|vk| pressed(*vk))
}

/// The middle mouse button's code.
pub const MIDDLE_BUTTON: u32 = 4;

/// The middle and side mouse buttons' codes (Windows' VK_MBUTTON,
/// VK_XBUTTON1 "Mouse 4", VK_XBUTTON2 "Mouse 5").
const MOUSE_BUTTONS: [u32; 3] = [MIDDLE_BUTTON, 5, 6];

fn is_mouse_button(vk: u32) -> bool {
    MOUSE_BUTTONS.contains(&vk)
}

/// Whether `vk` is the Push-to-Talk key right now.
pub fn is_push_to_talk(vk: u32) -> bool {
    vk != 0 && PTT_KEY.load(Ordering::Acquire) == vk
}

/// What to call a key in the settings.
pub fn name(vk: u32) -> String {
    match vk {
        0 => crate::i18n::tr("None").into(),
        MIDDLE_BUTTON => crate::i18n::tr("Middle Mouse").into(),
        5 => crate::i18n::tr("Mouse 4").into(),
        6 => crate::i18n::tr("Mouse 5").into(),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0d => "Enter".into(),
        0x13 => "Pause".into(),
        0x14 => "Caps Lock".into(),
        0x1b => "Esc".into(),
        0x20 => crate::i18n::tr("Space").into(),
        0x21 => "Page Up".into(),
        0x22 => "Page Down".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2d => "Insert".into(),
        0x2e => "Delete".into(),
        0x30..=0x39 | 0x41..=0x5a => char::from_u32(vk).map(String::from).unwrap_or_default(),
        0x60..=0x69 => crate::i18n::trf("Numpad {n}", &[("n", &(vk - 0x60))]),
        0x6a => "Numpad *".into(),
        0x6b => "Numpad +".into(),
        0x6d => "Numpad -".into(),
        0x6e => "Numpad .".into(),
        0x6f => "Numpad /".into(),
        0x70..=0x87 => format!("F{}", vk - 0x6f),
        0x90 => "Num Lock".into(),
        0x91 => "Scroll Lock".into(),
        0xa0 => "Left Shift".into(),
        0xa1 => "Right Shift".into(),
        0xa2 => "Left Ctrl".into(),
        0xa3 => "Right Ctrl".into(),
        0xa4 => "Left Alt".into(),
        0xa5 => "Right Alt".into(),
        0x5b => "Left Win".into(),
        0x5c => "Right Win".into(),
        0xba => ";".into(),
        0xbb => "=".into(),
        0xbc => ",".into(),
        0xbd => "-".into(),
        0xbe => ".".into(),
        0xbf => "/".into(),
        0xc0 => "`".into(),
        0xdb => "[".into(),
        0xdc => "\\".into(),
        0xdd => "]".into(),
        0xde => "'".into(),
        other => crate::i18n::trf("Key {code}", &[("code", &format_args!("{other:#04x}"))]),
    }
}

/// Held while the Push-to-Talk mode or key state is handed to the voice
/// engine, so a change of mode and the watcher's "held"/"let go" can't
/// overtake each other: a watcher's late "let go" landing after Push to Talk
/// was turned off kept calls silent for good (the mic test still worked).
static PTT_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Voice & Video → Input Mode: `Some(key)` sends your microphone only while
/// that key is held; `None` goes back to voice activity. (Elsewhere than on
/// Windows no key is ever seen held, so it stays voice activity there.)
pub fn set_push_to_talk(key: Option<u32>) {
    let key = key.filter(|k| *k != 0 && cfg!(windows));
    let _write = PTT_WRITE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = PTT_KEY.swap(key.unwrap_or(0), Ordering::AcqRel);
    if key.is_none() {
        voice::set_push_to_talk(None);
        return;
    }
    // (Called again with the same key, e.g. while a volume slider moves: a
    // held key must stay held.)
    if before == 0 {
        voice::set_push_to_talk(Some(false));
    }
    drop(_write);
    start_watcher();
}

/// The thread that looks at the keys (once; it sleeps while nothing is set).
fn start_watcher() {
    WATCHER.call_once(|| {
        let _ = std::thread::Builder::new().name("obsidian-hotkeys".into()).spawn(|| {
            let mut released_at: Option<std::time::Instant> = None;
            let mut sending = false;
            // Which keybinds were held at the last look, to fire once per press.
            let mut down: Vec<Action> = Vec::new();
            loop {
                let vk = PTT_KEY.load(Ordering::Acquire);
                let binds = BINDS.lock().map(|b| b.clone()).unwrap_or_default();
                if vk == 0 && binds.is_empty() {
                    sending = false;
                    down.clear();
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    continue;
                }
                if vk != 0 {
                    let want = if pressed(vk) {
                        released_at = None;
                        true
                    } else {
                        let since = *released_at.get_or_insert_with(std::time::Instant::now);
                        sending && since.elapsed() < std::time::Duration::from_millis(RELEASE_MS)
                    };
                    if want != sending {
                        sending = want;
                        // Only while that key is still Push to Talk's: the mode may
                        // have changed while the key was looked at.
                        let _write = PTT_WRITE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if PTT_KEY.load(Ordering::Acquire) == vk {
                            voice::set_push_to_talk(Some(sending));
                        }
                    }
                } else {
                    sending = false;
                }
                let typing = TYPING.load(Ordering::Relaxed);
                let mut fired = false;
                for (action, keys) in &binds {
                    let now = held(keys);
                    let was = down.contains(action);
                    if now && !was {
                        down.push(*action);
                        if !(typing && !keys.iter().any(|k| is_modifier(*k))) {
                            if let Ok(mut p) = PRESSED.lock() {
                                p.push(*action);
                            }
                            fired = true;
                        }
                    } else if !now && was {
                        down.retain(|a| a != action);
                    }
                }
                if fired {
                    if let Some(ctx) = CTX.get() {
                        ctx.request_repaint();
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
        });
    });
}
