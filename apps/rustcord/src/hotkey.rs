//! Keys read system-wide (also while Discord Obsidian isn't the focused window):
//! Push-to-Talk's shortcut, the Toggle Mute / Toggle Deafen / Toggle
//! Screen Share / Toggle Streamer Mode keybinds, and the game overlay's
//! Toggle Overlay Lock while the overlay is over a game.
//! Windows only; elsewhere nothing is ever pressed.
//!
//! One small thread looks at the keys (GetAsyncKeyState, which only reads
//! them: every app still gets them, as with Discord's keybinds). While Push
//! to Talk is on it looks every 8 ms and tells the voice engine whether to
//! send; with only shortcuts to watch, every 20 ms. With nothing to watch,
//! it is parked until something is set.

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The Push-to-Talk key (a Windows virtual-key code); 0 = voice activity.
static PTT_KEY: AtomicU32 = AtomicU32::new(0);
/// Held while the input mode changes, and while the key thread tells the
/// voice engine to send or not: so a send can't land after the switch back
/// to voice activity.
static PTT_MODE: Mutex<()> = Mutex::new(());
/// The key thread, once started (`None` if it couldn't start).
static WATCHER: OnceLock<Option<std::thread::Thread>> = OnceLock::new();

/// Custom Keybinds' toggles (Discord's TOGGLE_MUTE, TOGGLE_DEAFEN,
/// TOGGLE_GO_LIVE_STREAMING and TOGGLE_STREAMER_MODE).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Mute,
    Deafen,
    ScreenShare,
    StreamerMode,
}

impl Toggle {
    pub const ALL: [Toggle; 4] = [Toggle::Mute, Toggle::Deafen, Toggle::ScreenShare, Toggle::StreamerMode];

    fn index(self) -> usize {
        self as usize
    }

    fn bit(self) -> u8 {
        1 << self.index()
    }
}

/// The toggle keybinds, in [`Toggle::ALL`]'s order: the virtual key with the
/// modifier bits (`overlay::MOD_*`) shifted above it; 0 = not set.
static TOGGLE_KEYS: [AtomicU32; 4] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
/// The game overlay's lock shortcut, packed like the toggles; set only while
/// the overlay is over a game (`overlay/win.rs`).
static OVERLAY_LOCK_KEY: AtomicU32 = AtomicU32::new(0);
/// The overlay's lock shortcut among a look's hits, past the [`Toggle::bit`]s.
const OVERLAY_LOCK: u8 = 1 << Toggle::ALL.len();
/// Toggle keybinds pressed since Discord Obsidian's frame last looked ([`Toggle::bit`]s).
static PRESSED: AtomicU8 = AtomicU8::new(0);
/// Push to Talk went on (`true`) or off since Discord Obsidian's frame last looked,
/// in order and when, for Discord's PTT Activate / PTT Deactivate sounds.
static PTT_EDGES: Mutex<Vec<(bool, Instant)>> = Mutex::new(Vec::new());
/// An edge older than this when the frame looks is dropped: a window that
/// drew no frames for a while mustn't play sounds from back then.
const EDGE_STALE: Duration = Duration::from_millis(300);
/// Discord Obsidian's window, woken when a toggle keybind is pressed.
static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

/// Lets a toggle keybind wake Discord Obsidian's window (called once at start).
pub fn install(ctx: &eframe::egui::Context) {
    let _ = CTX.set(ctx.clone());
}

/// Toggle keybinds pressed since the last look.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pressed(u8);

impl Pressed {
    pub fn any(self) -> bool {
        self.0 != 0
    }

    pub fn has(self, which: Toggle) -> bool {
        self.0 & which.bit() != 0
    }
}

/// The toggle keybinds pressed since the last call.
pub fn take_toggles() -> Pressed {
    Pressed(PRESSED.swap(0, Ordering::AcqRel))
}

/// Push to Talk's changes since the last call, in order: `true` it went
/// on, `false` off (only recent ones).
pub fn take_push_to_talk_changes() -> Vec<bool> {
    let edges = std::mem::take(&mut *PTT_EDGES.lock().unwrap_or_else(|e| e.into_inner()));
    edges.into_iter().filter(|(_, at)| at.elapsed() < EDGE_STALE).map(|(on, _)| on).collect()
}

fn push_edge(on: bool) {
    let mut edges = PTT_EDGES.lock().unwrap_or_else(|e| e.into_inner());
    // (Only the last few: nobody looked for a while.)
    if edges.len() >= 8 {
        edges.remove(0);
    }
    edges.push((on, Instant::now()));
    drop(edges);
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

/// System → Custom Keybinds: the toggle shortcuts, in [`Toggle::ALL`]'s
/// order, as (virtual key, `overlay::MOD_*` modifier bits); `None` for one
/// not set. Cheap when nothing changed (it's called with every settings change).
#[cfg(windows)]
pub fn set_toggle_keys(keys: [Option<(u32, u32)>; 4]) {
    let mut changed = false;
    for (slot, combo) in TOGGLE_KEYS.iter().zip(keys) {
        changed |= slot.swap(pack(combo), Ordering::AcqRel) != pack(combo);
    }
    if changed && keys.iter().any(Option::is_some) {
        wake_watcher();
    }
}

#[cfg(not(windows))]
pub fn set_toggle_keys(_: [Option<(u32, u32)>; 4]) {}

/// The game overlay's Toggle Overlay Lock, as (virtual key, `overlay::MOD_*`
/// bits), while the overlay is over a game; `None` stops watching it. A
/// press goes straight to the overlay's thread.
#[cfg(windows)]
pub fn set_overlay_lock_key(combo: Option<(u32, u32)>) {
    if OVERLAY_LOCK_KEY.swap(pack(combo), Ordering::AcqRel) != pack(combo) && combo.is_some() {
        wake_watcher();
    }
}

/// (Elsewhere the overlay takes its shortcut from the game itself.)
#[cfg(not(windows))]
pub fn set_overlay_lock_key(_: Option<(u32, u32)>) {}

#[cfg(windows)]
fn pack(combo: Option<(u32, u32)>) -> u32 {
    combo.map_or(0, |(key, mods)| (key & 0xffff) | mods << 16)
}

/// The shortcuts watched, as (hit bit, (key, modifiers)) while set: the
/// toggle keybinds in [`Toggle::ALL`]'s order, then the overlay's lock.
fn watched_keys() -> [(u8, Option<(u32, u32)>); 5] {
    let unpack = |slot: &AtomicU32| {
        let v = slot.load(Ordering::Acquire);
        (v != 0).then_some((v & 0xffff, v >> 16))
    };
    let [mute, deafen, share, streamer] = Toggle::ALL.map(|which| (which.bit(), unpack(&TOGGLE_KEYS[which.index()])));
    [mute, deafen, share, streamer, (OVERLAY_LOCK, unpack(&OVERLAY_LOCK_KEY))]
}

/// The modifiers held right now, as `overlay::MOD_*` bits (Alt, Ctrl, Shift).
#[cfg(windows)]
fn held_modifiers() -> u32 {
    use crate::overlay::{MOD_ALT, MOD_CONTROL, MOD_SHIFT};
    [(0x12, MOD_ALT), (0x11, MOD_CONTROL), (0x10, MOD_SHIFT)].into_iter().filter(|(vk, _)| pressed(*vk)).fold(0, |m, (_, bit)| m | bit)
}

#[cfg(not(windows))]
fn held_modifiers() -> u32 {
    0
}

/// How long you keep sending after letting go (Discord's default release delay).
const RELEASE_MS: u64 = 20;
/// How often the keys are looked at: with Push to Talk on, and with only a
/// toggle keybind set (a key press lasts far longer).
const PTT_POLL: Duration = Duration::from_millis(8);
const TOGGLE_POLL: Duration = Duration::from_millis(20);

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
const MOUSE_BUTTONS: [u32; 3] = [MIDDLE_BUTTON, MOUSE_BACK, MOUSE_FORWARD];

fn is_mouse_button(vk: u32) -> bool {
    MOUSE_BUTTONS.contains(&vk)
}

/// Left/Right Shift, Ctrl and Alt (Windows' VK_LSHIFT to VK_RMENU), which a
/// toggle shortcut may be on its own.
fn is_modifier_key(vk: u32) -> bool {
    (0xa0..=0xa5).contains(&vk)
}

/// The one left or right Shift, Ctrl or Alt down right now (for recording it
/// as a shortcut on its own): `Some(0)` while more than one is.
pub fn modifier_key_down() -> Option<u32> {
    // AltGr is Right Alt with a Left Ctrl that Windows adds.
    let right_alt = pressed(0xa5);
    let mut down = (0xa0..=0xa5u32).filter(|vk| pressed(*vk) && !(right_alt && *vk == 0xa2));
    let first = down.next()?;
    Some(if down.next().is_some() { 0 } else { first })
}

/// The keys and buttons down right now besides `key` (a Shift, Ctrl or Alt
/// shortcut on its own), as 256 bits.
fn others_down(key: u32) -> [u64; 4] {
    let mut bits = [0u64; 4];
    for vk in 1..=254u32 {
        // (The generic Shift / Ctrl / Alt codes go down with `key`, and
        // AltGr's Left Ctrl with Right Alt.)
        if vk == key || matches!(vk, 7 | 0x10..=0x12) || (key == 0xa5 && vk == 0xa2) {
            continue;
        }
        if pressed(vk) {
            bits[vk as usize / 64] |= 1 << (vk % 64);
        }
    }
    bits
}

/// A Toggle Mute / Toggle Deafen shortcut being pressed right now (for
/// recording it), as (key, modifiers): what the overlay's lock shortcut
/// takes ([`crate::overlay::combo_pressed`]: a key with Shift, Ctrl or Alt,
/// or an F key), or a middle or side mouse button, which may be one on its
/// own: it types nothing. (Shift, Ctrl or Alt on its own is recorded when
/// it's let go: see [`modifier_key_down`].)
#[cfg(windows)]
pub fn toggle_combo_pressed() -> Option<(u32, u32)> {
    match MOUSE_BUTTONS.into_iter().find(|vk| pressed(*vk)) {
        Some(button) => Some((button, held_modifiers())),
        None => crate::overlay::combo_pressed(),
    }
}

/// Whether a press of one toggle shortcut would also set off the other: the
/// same key with the same modifiers, or the same mouse button when either is
/// set on its own (which counts with any modifiers held).
pub fn combos_overlap(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0 == b.0 && (a.1 == b.1 || (is_mouse_button(a.0) && (a.1 == 0 || b.1 == 0)))
}

/// What the key thread keeps about the watched shortcuts between looks.
#[derive(Default)]
struct Held {
    /// Their keys that were down at the last look (hit bits).
    down: u8,
    /// Shift, Ctrl or Alt shortcuts on their own held with no other key
    /// pressed since they went down (hit bits)...
    alone: u8,
    /// ...and, by watched shortcut, the other keys that were down already
    /// (keys held in a game, such as W, don't count as pressed with it).
    before: [[u64; 4]; 5],
}

/// Whether `vk` is the Push-to-Talk key right now.
pub fn is_push_to_talk(vk: u32) -> bool {
    vk != 0 && PTT_KEY.load(Ordering::Acquire) == vk
}

/// Whether `vk` is the Push-to-Talk key or a toggle keybind's key (with any
/// modifiers), so RustCord leaves its own use of it alone.
pub fn is_bound(vk: u32) -> bool {
    is_push_to_talk(vk) || TOGGLE_KEYS.iter().any(|slot| vk != 0 && slot.load(Ordering::Acquire) & 0xffff == vk)
}

/// The side mouse buttons' codes: Mouse 4 (back) and Mouse 5 (forward).
pub const MOUSE_BACK: u32 = 5;
pub const MOUSE_FORWARD: u32 = 6;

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

/// Voice & Video → Input Mode: `Some(key)` sends your microphone only while
/// that key is held; `None` goes back to voice activity.
pub fn set_push_to_talk(key: Option<u32>) {
    let key = key.filter(|k| *k != 0 && cfg!(windows));
    let _mode = PTT_MODE.lock().unwrap_or_else(|e| e.into_inner());
    let before = PTT_KEY.swap(key.unwrap_or(0), Ordering::AcqRel);
    if key.is_none() {
        voice::set_push_to_talk(None);
        return;
    }
    // (Called again with the same key, e.g. while a volume slider moves: a
    // held key must stay held, and the thread is already looking.)
    if before == 0 {
        voice::set_push_to_talk(Some(false));
        wake_watcher();
    }
}

/// Starts the key thread the first time; wakes it if it is parked.
fn wake_watcher() {
    let watcher = WATCHER.get_or_init(|| match std::thread::Builder::new().name("obsidian-keys".into()).spawn(watch) {
        Ok(handle) => Some(handle.thread().clone()),
        Err(e) => {
            log::warn!("keys: couldn't start: {e}");
            None
        }
    });
    if let Some(thread) = watcher {
        thread.unpark();
    }
}

/// The key thread: Push to Talk's key held or not, and toggle keybinds
/// pressed. A toggle counts once per press, when its key goes down while
/// exactly its modifiers are held (holding it doesn't repeat).
fn watch() {
    let mut released_at: Option<Instant> = None;
    let mut sending = false;
    // The shortcuts' keys between looks, and the shortcuts they were looked
    // at with.
    let mut held = Held::default();
    let mut seen = [None; 5];
    loop {
        let ptt = PTT_KEY.load(Ordering::Acquire);
        let keys = watched_keys();
        // A shortcut just set (or changed) counts only once its key has been
        // let go: recording it ends while the key is still held.
        for (slot, (bit, combo)) in seen.iter_mut().zip(keys) {
            if *slot != combo {
                *slot = combo;
                held.down |= bit;
                held.alone &= !bit;
            }
        }
        if ptt == 0 && sending {
            // Push to Talk switched off while its key was held.
            sending = false;
            push_edge(false);
        }
        if ptt == 0 && keys.iter().all(|(_, combo)| combo.is_none()) {
            (released_at, held) = (None, Held::default());
            // (Unparked by set_push_to_talk / set_toggle_keys /
            // set_overlay_lock_key; a wake-up with nothing set parks again.)
            std::thread::park();
            continue;
        }
        if ptt != 0 {
            let want = if pressed(ptt) {
                released_at = None;
                true
            } else {
                let since = *released_at.get_or_insert_with(Instant::now);
                sending && since.elapsed() < Duration::from_millis(RELEASE_MS)
            };
            if want != sending {
                // (Checked again under the lock: the mode may have changed
                // while Discord Obsidian looked.)
                let _mode = PTT_MODE.lock().unwrap_or_else(|e| e.into_inner());
                if PTT_KEY.load(Ordering::Acquire) != 0 {
                    sending = want;
                    voice::set_push_to_talk(Some(sending));
                    push_edge(sending);
                }
            }
        }
        let hit = toggle_hits(&keys, &mut held, pressed, held_modifiers, others_down);
        let toggles = hit & !OVERLAY_LOCK;
        if toggles != 0 {
            PRESSED.fetch_or(toggles, Ordering::AcqRel);
            if let Some(ctx) = CTX.get() {
                ctx.request_repaint();
            }
        }
        #[cfg(windows)]
        if hit & OVERLAY_LOCK != 0 {
            crate::overlay::lock_key_pressed();
        }
        std::thread::sleep(if ptt != 0 { PTT_POLL } else { TOGGLE_POLL });
    }
}

/// One look at the watched shortcuts: the ones (their bits) whose key went
/// down since the last look while exactly their modifiers are held (a
/// mouse button set on its own counts with any: Shift held to run in a
/// game mustn't stop it). Shift, Ctrl or Alt set on its own counts when
/// it's let go, if no other key or button went down meanwhile: so Alt+Tab,
/// Ctrl+C or a capital letter doesn't toggle. `held` keeps the keys' state
/// between looks; `others` gives the other keys down ([`others_down`]).
fn toggle_hits(keys: &[(u8, Option<(u32, u32)>)], held: &mut Held, key_down: impl Fn(u32) -> bool, modifiers: impl Fn() -> u32, others: impl Fn(u32) -> [u64; 4]) -> u8 {
    let mut hit = 0;
    for (i, &(bit, combo)) in keys.iter().enumerate() {
        match combo {
            Some((key, 0)) if is_modifier_key(key) => {
                if key_down(key) {
                    let now = others(key);
                    if held.down & bit == 0 {
                        held.alone |= bit;
                        held.before[i] = now;
                    } else {
                        // (A key let go and pressed again counts as pressed.)
                        let before = &mut held.before[i];
                        if now.iter().zip(before.iter()).any(|(n, b)| n & !b != 0) {
                            held.alone &= !bit;
                        }
                        before.iter_mut().zip(now).for_each(|(b, n)| *b &= n);
                    }
                    held.down |= bit;
                } else {
                    if held.down & bit != 0 && held.alone & bit != 0 {
                        hit |= bit;
                    }
                    held.down &= !bit;
                    held.alone &= !bit;
                }
            }
            Some((key, mods)) if key_down(key) => {
                let held_mods = |m: u32| m == mods || (mods == 0 && is_mouse_button(key));
                if held.down & bit == 0 && held_mods(modifiers()) {
                    hit |= bit;
                }
                held.down |= bit;
            }
            _ => held.down &= !bit,
        }
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No other key down (for shortcuts that aren't Shift, Ctrl or Alt alone).
    fn none(_: u32) -> [u64; 4] {
        [0; 4]
    }

    #[test]
    fn a_toggle_counts_once_per_press_and_only_with_its_modifiers() {
        // Toggle Mute on Shift+M (0x4d), Toggle Deafen not set.
        let keys = [(Toggle::Mute.bit(), Some((0x4d, 4))), (Toggle::Deafen.bit(), None)];
        let mut down = Held::default();
        let look = |down: &mut Held, m: bool, mods: u32| toggle_hits(&keys, down, |vk| m && vk == 0x4d, || mods, none);
        assert_eq!(look(&mut down, true, 4), Toggle::Mute.bit());
        // Held down: no repeat.
        assert_eq!(look(&mut down, true, 4), 0);
        assert_eq!(look(&mut down, false, 4), 0);
        // M alone, or with Ctrl too, is just typing.
        assert_eq!(look(&mut down, true, 0), 0);
        assert_eq!(look(&mut down, false, 0), 0);
        assert_eq!(look(&mut down, true, 4 | 2), 0);
        // Shift pressed after M went down doesn't count either.
        assert_eq!(look(&mut down, true, 4), 0);
        assert_eq!(look(&mut down, false, 0), 0);
        assert_eq!(look(&mut down, true, 4), Toggle::Mute.bit());
    }

    #[test]
    fn a_mouse_button_on_its_own_toggles_with_any_modifier_held() {
        // Toggle Mute on Mouse 4, Toggle Deafen on Ctrl + Mouse 5.
        let keys = [(Toggle::Mute.bit(), Some((5, 0))), (Toggle::Deafen.bit(), Some((6, 2)))];
        let mut down = Held::default();
        let look = |down: &mut Held, button: u32, mods: u32| toggle_hits(&keys, down, |vk| vk == button, || mods, none);
        assert_eq!(look(&mut down, 5, 0), Toggle::Mute.bit());
        assert_eq!(look(&mut down, 0, 0), 0);
        // Shift held (running in a game): still toggles.
        assert_eq!(look(&mut down, 5, 4), Toggle::Mute.bit());
        assert_eq!(look(&mut down, 0, 0), 0);
        // A combination with a mouse button still wants its modifiers.
        assert_eq!(look(&mut down, 6, 0), 0);
        assert_eq!(look(&mut down, 0, 0), 0);
        assert_eq!(look(&mut down, 6, 2), Toggle::Deafen.bit());
        assert!(is_mouse_button(5) && is_mouse_button(MIDDLE_BUTTON) && !is_mouse_button(0x4d));
    }

    #[test]
    fn the_overlay_lock_is_watched_beside_the_toggles() {
        // Toggle Overlay Lock on Shift + ` while the overlay is over a game.
        let keys = [(Toggle::Mute.bit(), None), (Toggle::StreamerMode.bit(), None), (OVERLAY_LOCK, Some((0xc0, 4)))];
        assert!(Toggle::ALL.iter().all(|t| t.bit() & OVERLAY_LOCK == 0));
        let mut down = Held::default();
        assert_eq!(toggle_hits(&keys, &mut down, |vk| vk == 0xc0, || 4, none), OVERLAY_LOCK);
        assert_eq!(toggle_hits(&keys, &mut down, |_| false, || 0, none), 0);
        // ` alone is typing.
        assert_eq!(toggle_hits(&keys, &mut down, |vk| vk == 0xc0, || 0, none), 0);
    }

    #[test]
    fn alt_on_its_own_toggles_when_let_go_with_nothing_pressed_meanwhile() {
        // Toggle Mute on Left Alt (0xa4) alone.
        const ALT: u32 = 0xa4;
        const W: u32 = 0x57;
        let keys = [(Toggle::Mute.bit(), Some((ALT, 0)))];
        let others = |list: &'static [u32]| {
            move |_: u32| {
                let mut bits = [0u64; 4];
                list.iter().for_each(|vk| bits[*vk as usize / 64] |= 1 << (vk % 64));
                bits
            }
        };
        let mut held = Held::default();
        let mut look = |alt: bool, down: &'static [u32]| toggle_hits(&keys, &mut held, |vk| alt && vk == ALT, || if alt { 1 } else { 0 }, others(down));
        // Pressed: nothing yet; let go: it toggles, once.
        assert_eq!(look(true, &[]), 0);
        assert_eq!(look(true, &[]), 0);
        assert_eq!(look(false, &[]), Toggle::Mute.bit());
        assert_eq!(look(false, &[]), 0);
        // Alt+Tab: Tab went down while Alt was held, so no toggle.
        assert_eq!(look(true, &[]), 0);
        assert_eq!(look(true, &[0x09]), 0);
        assert_eq!(look(true, &[]), 0);
        assert_eq!(look(false, &[]), 0);
        // W held in a game the whole time doesn't stop it...
        assert_eq!(look(true, &[W]), 0);
        assert_eq!(look(true, &[W]), 0);
        assert_eq!(look(false, &[W]), Toggle::Mute.bit());
        // ...but W let go and pressed again while Alt is held does.
        assert_eq!(look(true, &[W]), 0);
        assert_eq!(look(true, &[]), 0);
        assert_eq!(look(true, &[W]), 0);
        assert_eq!(look(false, &[W]), 0);
    }
}
