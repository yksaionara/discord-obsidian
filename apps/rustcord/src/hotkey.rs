//! Keys read system-wide (also while Discord Obsidian isn't the focused window):
//! Push-to-Talk's shortcut, the Push to Mute / Toggle Mute / Toggle Deafen /
//! Toggle Screen Share / Toggle Streamer Mode keybinds, and the game
//! overlay's Toggle Overlay Lock while the overlay is over a game.
//! Windows only; elsewhere nothing is ever pressed.
//!
//! One small thread looks at the keys (GetAsyncKeyState, which only reads
//! them: every app still gets them, as with Discord's keybinds). While Push
//! to Talk is on it looks every 8 ms and tells the voice engine whether to
//! send; with only shortcuts to watch, every 20 ms. With nothing to watch,
//! it is parked until something is set.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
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

/// Custom Keybinds' shortcuts (Discord's PUSH_TO_MUTE, which works while it
/// is held, and TOGGLE_MUTE, TOGGLE_DEAFEN, TOGGLE_GO_LIVE_STREAMING and
/// TOGGLE_STREAMER_MODE).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    PushToMute,
    Mute,
    Deafen,
    ScreenShare,
    StreamerMode,
}

impl Toggle {
    pub const ALL: [Toggle; 5] = [Toggle::PushToMute, Toggle::Mute, Toggle::Deafen, Toggle::ScreenShare, Toggle::StreamerMode];

    fn index(self) -> usize {
        self as usize
    }

    fn bit(self) -> u8 {
        1 << self.index()
    }
}

/// The toggle keybinds, in [`Toggle::ALL`]'s order: the virtual key with the
/// modifier bits (`overlay::MOD_*`) shifted above it; 0 = not set.
static TOGGLE_KEYS: [AtomicU32; Toggle::ALL.len()] = [const { AtomicU32::new(0) }; Toggle::ALL.len()];
/// Push to Mute's shortcut is held.
static MUTING: AtomicBool = AtomicBool::new(false);
/// The game overlay's lock shortcut, packed like the toggles; set only while
/// the overlay is over a game (`overlay/win.rs`).
static OVERLAY_LOCK_KEY: AtomicU32 = AtomicU32::new(0);
/// The overlay's lock shortcut among a look's hits, past the [`Toggle::bit`]s.
const OVERLAY_LOCK: u8 = 1 << Toggle::ALL.len();
/// How many shortcuts are watched: the toggles and the overlay's lock.
const WATCHED: usize = Toggle::ALL.len() + 1;
/// Toggle keybinds pressed since Discord Obsidian's frame last looked ([`Toggle::bit`]s).
static PRESSED: AtomicU8 = AtomicU8::new(0);
/// Push to Talk went on (`true`) or off since Discord Obsidian's frame last looked,
/// in order and when, for Discord's PTT Activate / PTT Deactivate sounds.
/// (Push to Mute has the same two: off as it's pressed, on as it's let go.)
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
pub fn set_toggle_keys(keys: [Option<(u32, u32)>; Toggle::ALL.len()]) {
    let mut changed = false;
    for (slot, combo) in TOGGLE_KEYS.iter().zip(keys) {
        changed |= slot.swap(pack(combo), Ordering::AcqRel) != pack(combo);
    }
    if changed && keys.iter().any(Option::is_some) {
        wake_watcher();
    }
}

#[cfg(not(windows))]
pub fn set_toggle_keys(_: [Option<(u32, u32)>; Toggle::ALL.len()]) {}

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
fn watched_keys() -> [(u8, Option<(u32, u32)>); WATCHED] {
    let unpack = |slot: &AtomicU32| {
        let v = slot.load(Ordering::Acquire);
        (v != 0).then_some((v & 0xffff, v >> 16))
    };
    std::array::from_fn(|i| match Toggle::ALL.get(i) {
        Some(which) => (which.bit(), unpack(&TOGGLE_KEYS[which.index()])),
        None => (OVERLAY_LOCK, unpack(&OVERLAY_LOCK_KEY)),
    })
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

/// Push to Talk's release delay, in ms: Discord's range, and the default.
/// (Discord's is 20, but RustCord always sent for about 200 ms more, so word
/// endings came through.)
pub const RELEASE_MIN_MS: u32 = 20;
pub const RELEASE_MAX_MS: u32 = 2000;
pub const RELEASE_DEFAULT_MS: u32 = 200;
/// How long you keep sending after letting go.
static RELEASE_MS: AtomicU32 = AtomicU32::new(RELEASE_DEFAULT_MS);
/// How often the keys are looked at: with Push to Talk on, and with only a
/// toggle keybind set (a key press lasts far longer).
const PTT_POLL: Duration = Duration::from_millis(8);
const TOGGLE_POLL: Duration = Duration::from_millis(20);

#[cfg(windows)]
pub fn pressed(vk: u32) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    #[cfg(any(debug_assertions, feature = "dev-hooks"))]
    if vk != 0 && DEV_KEY.load(Ordering::Acquire).to_le_bytes().contains(&(vk as u8)) {
        return true;
    }
    vk != 0 && unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0
}

/// Dev aid (`globalkey` of `RUSTCORD_DEV_INPUT`): a key that counts as held in
/// this window, without one pressed on the PC (a second one in the next byte);
/// 0: none.
#[cfg(any(debug_assertions, feature = "dev-hooks"))]
pub static DEV_KEY: AtomicU32 = AtomicU32::new(0);

#[cfg(not(windows))]
pub fn pressed(_: u32) -> bool {
    false
}

/// The keys and buttons that were down already when recording a shortcut
/// began, until they are let go: the Enter that clicked the record button, or
/// a key Windows takes for held (a stuck one, or one a tool or an odd
/// keyboard keeps down) is none you pressed for the shortcut.
#[derive(Clone, Copy, Debug, Default)]
pub struct Before(Option<[u64; 4]>);

impl Before {
    /// Look again: `now` is what is down ([`others_down`]).
    fn look(&mut self, now: [u64; 4]) {
        self.0.get_or_insert(now).iter_mut().zip(now).for_each(|(b, n)| *b &= n);
    }

    fn has(&self, vk: u32) -> bool {
        self.0.is_some_and(|b| b[(vk as usize / 64) & 3] & (1 << (vk % 64)) != 0)
    }
}

/// A key or extra mouse button pressed since recording began (for recording
/// a shortcut). The left and right mouse buttons don't count: they're how
/// you click the button that records.
pub fn any_pressed(before: &mut Before) -> Option<u32> {
    before.look(others_down(0));
    // 4 middle button, 5/6 side buttons, 8.. keyboard. The generic Shift /
    // Ctrl / Alt codes (0x10–0x12) are skipped for their left/right ones.
    (4..=254u32).filter(|vk| !matches!(vk, 7 | 0x10..=0x12) && !before.has(*vk)).find(|vk| pressed(*vk))
}

/// Whether a key on its own types or edits text: Settings says that a toggle
/// shortcut on one answers whenever the key is typed.
pub fn types_text(vk: u32) -> bool {
    matches!(vk, 0x08 | 0x09 | 0x0d | 0x20..=0x28 | 0x2e | 0x30..=0x5a | 0x60..=0x6f | 0xba..=0xc0 | 0xdb..=0xdf | 0xe2)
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

/// The keys and buttons down right now besides `key` (a Shift, Ctrl or Alt
/// shortcut on its own; 0: none), as 256 bits.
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

/// Mouse buttons held with a shortcut's mouse button, as modifier bits past
/// `overlay::MOD_*` (Alt, Ctrl, Shift): Mouse 4 + Mouse 5 is Mouse 5 with
/// [`MOD_MOUSE4`]. The highest button is always the key, so the order they
/// are pressed in doesn't matter.
pub const MOD_MIDDLE: u32 = 0x10;
pub const MOD_MOUSE4: u32 = 0x20;
pub const MOD_MOUSE5: u32 = 0x40;

/// Shift, Ctrl and Alt among a shortcut's modifier bits.
const KEYBOARD_MODS: u32 = crate::overlay::MOD_ALT | crate::overlay::MOD_CONTROL | crate::overlay::MOD_SHIFT;

/// Where a shortcut of two keys (`*` with `-`, Right Shift with Right Ctrl) has
/// its second one: its code, above the modifier bits. The higher code is
/// always the key, so the order they are pressed in doesn't matter.
const SECOND_KEY: u32 = 8;

/// The key held with a shortcut's key (0: none), from its modifiers.
pub fn second_key(mods: u32) -> u32 {
    mods >> SECOND_KEY & 0xff
}

/// A mouse button's modifier bit (0 for anything else).
fn button_bit(vk: u32) -> u32 {
    match vk {
        MIDDLE_BUTTON => MOD_MIDDLE,
        5 => MOD_MOUSE4,
        6 => MOD_MOUSE5,
        _ => 0,
    }
}

/// Whether pressing a shortcut takes pressing `vk`: its key, the second one,
/// or one of the mouse buttons held with it.
pub fn combo_uses((key, mods): (u32, u32), vk: u32) -> bool {
    vk != 0 && (key == vk || second_key(mods) == vk || mods & button_bit(vk) != 0)
}

/// Whether all keys and mouse buttons of a shortcut are down (its Shift, Ctrl
/// and Alt bits aside).
fn all_down((key, mods): (u32, u32), key_down: impl Fn(u32) -> bool) -> bool {
    let with = second_key(mods);
    key_down(key) && (with == 0 || key_down(with)) && MOUSE_BUTTONS.into_iter().all(|vk| mods & button_bit(vk) == 0 || key_down(vk))
}

/// Whether a toggle keybind (System → Custom Keybinds) answers this key with
/// exactly these `overlay::MOD_*` modifiers. RustCord's own shortcut on it
/// then stays quiet: both would answer the one press.
pub fn is_toggle(vk: u32, mods: u32) -> bool {
    TOGGLE_KEYS.iter().any(|slot| {
        let packed = slot.load(Ordering::Acquire);
        answers((packed & 0xffff, packed >> 16), vk, mods, pressed)
    })
}

/// Whether the press of `vk` with these modifiers completes a shortcut: its
/// other key and its mouse buttons are down already.
fn answers(combo: (u32, u32), vk: u32, mods: u32, key_down: impl Fn(u32) -> bool) -> bool {
    combo_uses(combo, vk) && combo.1 & KEYBOARD_MODS == mods & KEYBOARD_MODS && all_down(combo, |k| k == vk || key_down(k))
}

/// A shortcut of nothing but mouse buttons: it counts with any Shift, Ctrl or
/// Alt held.
fn only_buttons((key, mods): (u32, u32)) -> bool {
    is_mouse_button(key) && mods & KEYBOARD_MODS == 0
}

/// What is held down for a shortcut right now, as (key, modifiers): one or two
/// keys and the middle and side mouse buttons, with the `keyboard` modifiers,
/// or one or two of Shift, Ctrl and Alt themselves. Key 0: more of them than
/// a shortcut has. (Escape is no shortcut: it stops the recording.)
fn combo_down(down: impl Fn(u32) -> bool, keyboard: u32) -> Option<(u32, u32)> {
    let keys: Vec<u32> = (0x08..=0xfe).filter(|vk| !matches!(vk, 0x10..=0x12 | 0x1b | 0x5b | 0x5c | 0xa0..=0xa5) && down(*vk)).collect();
    let buttons: Vec<u32> = MOUSE_BUTTONS.into_iter().filter(|vk| down(*vk)).collect();
    let bits = |of: &[u32]| of.iter().fold(keyboard, |mods, vk| mods | button_bit(*vk));
    Some(match (&keys[..], &buttons[..]) {
        ([key], with) => (*key, bits(with)),
        ([second, key], with) => (*key, bits(with) | second << SECOND_KEY),
        ([], [with @ .., key]) => (*key, bits(with)),
        ([], []) => {
            // AltGr is Right Alt with a Left Ctrl that Windows adds.
            let alone: Vec<u32> = (0xa0..=0xa5).filter(|vk| down(*vk) && !(*vk == 0xa2 && down(0xa5))).collect();
            match alone[..] {
                [] => return None,
                [key] => (key, 0),
                [second, key] => (key, second << SECOND_KEY),
                _ => (0, 0),
            }
        }
        _ => (0, 0),
    })
}

/// A shortcut being recorded in Settings: one or two keys with or without
/// Shift, Ctrl and Alt, one or two of these on their own, or middle and side
/// mouse buttons. It is complete once all of it is let go, so a second key
/// can join the first.
#[derive(Clone, Copy, Debug, Default)]
pub struct Recording {
    before: Before,
    /// The most that was pressed together so far.
    best: Option<(u32, u32)>,
}

impl Recording {
    /// One look at the keys and the mouse buttons: the shortcut, once complete.
    pub fn look(&mut self) -> Option<(u32, u32)> {
        self.before.look(others_down(0));
        let before = self.before;
        self.step(combo_down(|vk| pressed(vk) && !before.has(vk), held_modifiers()))
    }

    /// What has been pressed for it so far.
    pub fn so_far(&self) -> Option<(u32, u32)> {
        self.best
    }

    fn step(&mut self, now: Option<(u32, u32)>) -> Option<(u32, u32)> {
        let size = |(_, mods): (u32, u32)| (mods & 0xff).count_ones() + u32::from(second_key(mods) != 0);
        let Some(now) = now else { return self.best.take() };
        if now.0 != 0 && self.best.is_none_or(|best| size(now) >= size(best)) {
            self.best = Some(now);
        }
        None
    }
}

/// Whether a press of one shortcut would also set off the other: its keys and
/// mouse buttons are all part of the other's, with the same Shift, Ctrl and
/// Alt, or with none for mouse buttons (which count with any held). Push to
/// Mute works with whatever else is held, so for it the other's only have to
/// include its own ([`combo_held`]).
#[cfg(any(windows, test))]
pub fn combos_overlap(a: (Toggle, (u32, u32)), b: (Toggle, (u32, u32))) -> bool {
    let keyboard = |c: (u32, u32)| c.1 & KEYBOARD_MODS;
    let fires = |(which, x): (Toggle, (u32, u32)), y: (u32, u32)| {
        let more_held = which == Toggle::PushToMute || only_buttons(x);
        all_down(x, |vk| combo_uses(y, vk)) && (keyboard(x) == keyboard(y) || (more_held && keyboard(x) & keyboard(y) == keyboard(x)))
    };
    fires(a, b.1) || fires(b, a.1)
}

/// Whether the overlay takes its lock shortcut from the game while one is in
/// front (Windows): one key with Shift, Ctrl or Alt, or one that types
/// nothing. Of the others the game needs the keys too, so they are only
/// watched.
pub fn taken_from_game((key, mods): (u32, u32)) -> bool {
    let one_key = mods & !KEYBOARD_MODS == 0 && !is_modifier_key(key) && !is_mouse_button(key);
    !cfg!(windows) || (one_key && (mods != 0 || !types_text(key)))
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
    before: [[u64; 4]; WATCHED],
}

/// Push to Mute's shortcut is held right now. Only this computer knows: the
/// call still lists you as unmuted, as with Discord's.
pub fn push_to_mute_held() -> bool {
    MUTING.load(Ordering::Acquire)
}

/// Whether a shortcut that works while it is held is: its keys, the mouse
/// buttons and the Shift, Ctrl and Alt in it are all down. (Others held with
/// them don't matter, as with Push to Talk: Shift, to run in a game.)
fn combo_held(combo: (u32, u32), key_down: impl Fn(u32) -> bool, modifiers: impl Fn() -> u32) -> bool {
    let keyboard = combo.1 & KEYBOARD_MODS;
    all_down(combo, key_down) && modifiers() & keyboard == keyboard
}

/// Whether `vk` is the Push-to-Talk key right now.
pub fn is_push_to_talk(vk: u32) -> bool {
    vk != 0 && PTT_KEY.load(Ordering::Acquire) == vk
}

/// Whether `vk` is the Push-to-Talk key or part of a toggle keybind (a key of
/// it with any modifiers, or a mouse button held with it), so RustCord leaves
/// its own use of it alone.
pub fn is_bound(vk: u32) -> bool {
    let part_of = |v: u32| v != 0 && combo_uses((v & 0xffff, v >> 16), vk);
    is_push_to_talk(vk) || TOGGLE_KEYS.iter().any(|slot| part_of(slot.load(Ordering::Acquire)))
}

/// Whether the middle mouse button is one you hold to talk, or part of Push
/// to Mute's shortcut: it then neither scrolls nor opens links.
pub fn holds_middle_button() -> bool {
    let ptt = PTT_KEY.load(Ordering::Acquire);
    let mute = TOGGLE_KEYS[Toggle::PushToMute.index()].load(Ordering::Acquire);
    // (With Push to Talk on, Push to Mute does nothing.)
    if ptt != 0 { ptt == MIDDLE_BUTTON } else { combo_uses((mute & 0xffff, mute >> 16), MIDDLE_BUTTON) }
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

/// Push to Talk's release delay (Voice & Video → Input Mode), in ms.
pub fn set_release_delay(ms: u32) {
    RELEASE_MS.store(ms.clamp(RELEASE_MIN_MS, RELEASE_MAX_MS), Ordering::Release);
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
    let mut seen = [None; WATCHED];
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
        // Push to Mute: the microphone is off while its shortcut is held.
        // (Not with Push to Talk on, as in Discord: letting go of that key is
        // enough.)
        let mute = ptt == 0 && keys[Toggle::PushToMute.index()].1.is_some_and(|combo| combo_held(combo, pressed, held_modifiers));
        if mute != MUTING.swap(mute, Ordering::AcqRel) {
            voice::set_held_mute(mute);
            push_edge(!mute);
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
                sending && since.elapsed() < Duration::from_millis(RELEASE_MS.load(Ordering::Acquire).into())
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
        let toggles = hit & !(OVERLAY_LOCK | Toggle::PushToMute.bit());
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

/// One look at the watched shortcuts: the ones (their bits) whose keys and
/// mouse buttons are all down since the last look while exactly their modifiers are held (a
/// mouse button set on its own counts with any: Shift held to run in a
/// game mustn't stop it). Shift, Ctrl or Alt set on its own, or two of them,
/// counts when it's let go, if no other key or button went down meanwhile: so Alt+Tab,
/// Ctrl+C or a capital letter doesn't toggle. `held` keeps the keys' state
/// between looks; `others` gives the other keys down ([`others_down`]).
fn toggle_hits(keys: &[(u8, Option<(u32, u32)>)], held: &mut Held, key_down: impl Fn(u32) -> bool, modifiers: impl Fn() -> u32, others: impl Fn(u32) -> [u64; 4]) -> u8 {
    let mut hit = 0;
    for (i, &(bit, combo)) in keys.iter().enumerate() {
        match combo {
            Some((key, mods)) if is_modifier_key(key) => {
                let with = second_key(mods);
                if all_down((key, mods), &key_down) {
                    let mut now = others(key);
                    now[with as usize / 64] &= !(1 << (with % 64));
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
            Some(combo) if all_down(combo, &key_down) => {
                if held.down & bit == 0 && (only_buttons(combo) || modifiers() == combo.1 & KEYBOARD_MODS) {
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
    fn push_to_mute_holds_while_all_of_its_shortcut_is_down() {
        const V: u32 = 0x56;
        let held = |combo, down: &[u32], mods: u32| combo_held(combo, |vk| down.contains(&vk), || mods);
        // V alone, also with Shift held to run in a game.
        assert!(held((V, 0), &[V], 0) && held((V, 0), &[V], 4));
        assert!(!held((V, 0), &[], 0) && !held((V, 0), &[0x57], 0));
        // Ctrl + V: not without Ctrl, and no longer once either is let go.
        assert!(held((V, 2), &[V], 2) && held((V, 2), &[V], 2 | 4));
        assert!(!held((V, 2), &[V], 0) && !held((V, 2), &[], 2) && !held((V, 2), &[V], 4));
        // Mouse 4 + Mouse 5, and Left Alt on its own.
        assert!(held((6, MOD_MOUSE4), &[5, 6], 0) && !held((6, MOD_MOUSE4), &[6], 0));
        assert!(held((0xa4, 0), &[0xa4], 1) && !held((0xa4, 0), &[], 0));
        // The five toggles and the overlay's lock are all different.
        let bits: Vec<u8> = watched_keys().iter().map(|(bit, _)| *bit).collect();
        assert_eq!(bits, [1, 2, 4, 8, 16, 32]);
        assert_eq!(bits[Toggle::PushToMute.index()], Toggle::PushToMute.bit());
        assert_eq!(bits[WATCHED - 1], OVERLAY_LOCK);
    }

    /// RustCord's own Ctrl+Shift+M, with a shortcut for everywhere on these keys.
    #[test]
    fn a_shortcut_for_everywhere_quiets_the_own_one_only_when_it_answers() {
        use crate::overlay::{MOD_CONTROL, MOD_SHIFT};
        const M: u32 = 0x4d;
        const K: u32 = 0x4b;
        let own = MOD_CONTROL | MOD_SHIFT;
        let down = |held: &'static [u32]| move |vk: u32| held.contains(&vk);
        assert!(answers((M, own), M, own, down(&[])));
        assert!(!answers((M, MOD_CONTROL), M, own, down(&[])));
        assert!(!answers((0, 0), M, own, down(&[])));
        // With a mouse button, or a second key, held as well.
        assert!(!answers((M, own | MOD_MOUSE5), M, own, down(&[])));
        assert!(answers((M, own | MOD_MOUSE5), M, own, down(&[6])));
        assert!(!answers((M, own | K << SECOND_KEY), M, own, down(&[])));
        assert!(answers((M, own | K << SECOND_KEY), M, own, down(&[K])));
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
    fn two_mouse_buttons_together_toggle_once_in_either_order() {
        // Toggle Mute on Mouse 4 + Mouse 5 (#499).
        let keys = [(Toggle::Mute.bit(), Some((6, MOD_MOUSE4)))];
        let mut down = Held::default();
        let look = |down: &mut Held, held: &[u32]| toggle_hits(&keys, down, |vk| held.contains(&vk), || 0, none);
        // Either button on its own: nothing.
        assert_eq!(look(&mut down, &[6]), 0);
        assert_eq!(look(&mut down, &[5, 6]), Toggle::Mute.bit());
        assert_eq!(look(&mut down, &[5, 6]), 0, "held: no repeat");
        assert_eq!(look(&mut down, &[]), 0);
        assert_eq!(look(&mut down, &[5]), 0);
        assert_eq!(look(&mut down, &[5, 6]), Toggle::Mute.bit());
        assert_eq!(look(&mut down, &[]), 0);
        // With Shift held (running in a game), as for one button.
        let shift = toggle_hits(&keys, &mut down, |vk| vk == 5 || vk == 6, || 4, none);
        assert_eq!(shift, Toggle::Mute.bit());
    }

    #[test]
    fn a_key_held_before_recording_counts_once_it_was_let_go() {
        let bits = |keys: &[u32]| keys.iter().fold([0u64; 4], |mut b, vk| {
            b[*vk as usize / 64] |= 1 << (vk % 64);
            b
        });
        let mut before = Before::default();
        assert!(!before.has(0x0d));
        // Enter clicked the button; 0xe8 is one a tool keeps down.
        before.look(bits(&[0x0d, 0xe8]));
        assert!(before.has(0x0d) && before.has(0xe8) && !before.has(0x56));
        before.look(bits(&[0xe8, 0x56]));
        assert!(!before.has(0x0d) && before.has(0xe8) && !before.has(0x56));
        before.look(bits(&[0x0d]));
        assert!(!before.has(0x0d) && !before.has(0xe8));
        assert!(types_text(0x4d) && types_text(0x20) && !types_text(0x70) && !types_text(0x13) && !types_text(5));
    }

    /// What is recorded when these are held, one look after the other, and
    /// then all let go.
    fn recorded(looks: &[&[u32]]) -> Option<(u32, u32)> {
        let mut recording = Recording::default();
        for held in looks {
            let any = |vks: [u32; 2]| vks.iter().any(|vk| held.contains(vk));
            let mods = [([0xa4, 0xa5], 1), ([0xa2, 0xa3], 2), ([0xa0, 0xa1], 4)].into_iter().filter(|(vks, _)| any(*vks)).fold(0, |m, (_, bit)| m | bit);
            assert_eq!(recording.step(combo_down(|vk| held.contains(&vk), mods)), None, "still held");
        }
        let done = recording.step(None);
        assert_eq!(recording.step(None), None, "recorded once");
        done
    }

    #[test]
    fn recording_keeps_everything_pressed_until_it_is_let_go() {
        const M: u32 = 0x4d;
        // Mouse 5, then Mouse 4 too, then Mouse 5 let go first.
        assert_eq!(recorded(&[&[6], &[5, 6], &[5]]), Some((6, MOD_MOUSE4)));
        assert_eq!(recorded(&[&[MIDDLE_BUTTON, 5]]), Some((5, MOD_MIDDLE)));
        assert_eq!(recorded(&[&[0xa2], &[0xa2, 5]]), Some((5, 2)));
        // A key, alone and with Shift, whichever is let go first.
        assert_eq!(recorded(&[&[M]]), Some((M, 0)));
        assert_eq!(recorded(&[&[0xa1], &[0xa1, M], &[M]]), Some((M, 4)));
        // `*` and `-`, with Ctrl too, and with a mouse button.
        assert_eq!(recorded(&[&[0x6d], &[0x6a, 0x6d], &[0x6a]]), Some((0x6d, 0x6a << SECOND_KEY)));
        assert_eq!(recorded(&[&[0xa2], &[0xa2, 0x6a], &[0xa2, 0x6a, 0x6d]]), Some((0x6d, 2 | 0x6a << SECOND_KEY)));
        assert_eq!(recorded(&[&[5], &[5, M]]), Some((M, MOD_MOUSE4)));
        // Right Shift and Right Ctrl, together and one alone; AltGr is one.
        assert_eq!(recorded(&[&[0xa1], &[0xa1, 0xa3], &[0xa3]]), Some((0xa3, 0xa1 << SECOND_KEY)));
        assert_eq!(recorded(&[&[0xa4]]), Some((0xa4, 0)));
        assert_eq!(recorded(&[&[0xa2, 0xa5]]), Some((0xa5, 0)));
        // More than a shortcut has: what was held before that.
        assert_eq!(recorded(&[&[M], &[M, 0x4e], &[M, 0x4e, 0x4f]]), Some((0x4e, M << SECOND_KEY)));
        assert_eq!(recorded(&[&[0xa0, 0xa2, 0xa4]]), None);
        // Escape and the Windows keys are none.
        assert_eq!(recorded(&[&[0x1b], &[0x5b]]), None);
    }

    #[test]
    fn two_keys_together_toggle_once_and_neither_does_alone() {
        const STAR: u32 = 0x6a;
        const MINUS: u32 = 0x6d;
        // `*` + `-` on the number pad (as somebody had it in Discord).
        let both = (MINUS, STAR << SECOND_KEY);
        let keys = [(Toggle::Mute.bit(), Some(both))];
        let mut down = Held::default();
        let look = |down: &mut Held, held: &[u32], mods: u32| toggle_hits(&keys, down, |vk| held.contains(&vk), || mods, none);
        for first in [STAR, MINUS] {
            assert_eq!(look(&mut down, &[first], 0), 0);
            assert_eq!(look(&mut down, &[STAR, MINUS], 0), Toggle::Mute.bit());
            assert_eq!(look(&mut down, &[STAR, MINUS], 0), 0, "held: no repeat");
            // One let go and pressed again: once more, as in Discord.
            assert_eq!(look(&mut down, &[first], 0), 0);
            assert_eq!(look(&mut down, &[STAR, MINUS], 0), Toggle::Mute.bit());
            assert_eq!(look(&mut down, &[], 0), 0);
        }
        // With Shift held it is another shortcut.
        assert_eq!(look(&mut down, &[STAR, MINUS], 4), 0);
        assert!(combo_uses(both, STAR) && combo_uses(both, MINUS) && !combo_uses(both, 0x6b));
        assert!(combo_held(both, |vk| vk == STAR || vk == MINUS, || 4) && !combo_held(both, |vk| vk == MINUS, || 0));
        assert_eq!(crate::overlay::shortcut_keys(both.0, both.1 | 2).len(), 3);
        // Saved and read back whole.
        #[cfg(windows)]
        assert_eq!((pack(Some(both)) & 0xffff, pack(Some(both)) >> 16), both);
        // `-` alone would go off on the way to both; `+` wouldn't.
        let overlap = |a, b| combos_overlap((Toggle::Mute, a), (Toggle::Deafen, b));
        assert!(overlap(both, (MINUS, 0)) && overlap((STAR, 0), both) && overlap(both, both));
        assert!(!overlap(both, (0x6b, 0)) && !overlap(both, (MINUS, 2)) && !overlap(both, (0x6b, STAR << SECOND_KEY)));
    }

    #[test]
    fn right_shift_and_right_ctrl_together_answer_when_let_go() {
        const SHIFT: u32 = 0xa1;
        const CTRL: u32 = 0xa3;
        let keys = [(OVERLAY_LOCK, Some((CTRL, SHIFT << SECOND_KEY)))];
        let bits = |held: &[u32], but: u32| {
            held.iter().filter(|vk| **vk != but).fold([0u64; 4], |mut b, vk| {
                b[*vk as usize / 64] |= 1 << (vk % 64);
                b
            })
        };
        let mut held = Held::default();
        let mut look = |down: &[u32]| toggle_hits(&keys, &mut held, |vk| down.contains(&vk), || 6, |key| bits(down, key));
        for first in [SHIFT, CTRL] {
            assert_eq!(look(&[first]), 0);
            assert_eq!(look(&[SHIFT, CTRL]), 0);
            assert_eq!(look(&[first]), OVERLAY_LOCK);
            assert_eq!(look(&[]), 0);
        }
        // Ctrl + Shift + T is a shortcut of the program in front.
        assert_eq!(look(&[SHIFT, CTRL]), 0);
        assert_eq!(look(&[SHIFT, CTRL, 0x54]), 0);
        assert_eq!(look(&[SHIFT, CTRL]), 0);
        assert_eq!(look(&[]), 0);
        // Either one alone.
        assert_eq!(look(&[CTRL]), 0);
        assert_eq!(look(&[]), 0);
        assert_eq!(crate::overlay::shortcut_keys(CTRL, SHIFT << SECOND_KEY), ["RIGHT SHIFT", "RIGHT CTRL"]);
        // The overlay takes simple shortcuts from the game, not keys it needs.
        if cfg!(windows) {
            assert!(taken_from_game((0xc0, 4)) && taken_from_game((0x70, 0)) && taken_from_game((0x2d, 0)));
            assert!(!taken_from_game((CTRL, SHIFT << SECOND_KEY)) && !taken_from_game((0x4d, 0)) && !taken_from_game((5, 0)) && !taken_from_game((0x4d, 2 | MOD_MOUSE4)));
        }
    }

    #[test]
    fn shortcuts_with_mouse_buttons_overlap_when_one_press_sets_off_both() {
        let both = (6, MOD_MOUSE4);
        let overlap = |a, b| combos_overlap((Toggle::Mute, a), (Toggle::Deafen, b));
        assert!(overlap((6, 0), both), "Mouse 5 alone fires on the way to both");
        assert!(overlap(both, (5, 0)));
        assert!(overlap(both, (6, MOD_MOUSE4 | 2)), "both, and Ctrl + both");
        assert!(!overlap((5, 2), (6, MOD_MOUSE4 | 4)), "Ctrl + Mouse 4, Shift + both");
        assert!(!overlap((6, 0), (5, MOD_MIDDLE)));
        assert!(!overlap(both, (0x4d, 4)));
        // Unchanged: keys, and one mouse button.
        assert!(overlap((0x4d, 4), (0x4d, 4)) && !overlap((0x4d, 4), (0x4d, 2)));
        assert!(overlap((5, 0), (5, 2)) && !overlap((5, 4), (5, 2)));
        // M and Ctrl + M toggle two things, but M held to mute is held in both.
        let with_mute = |mute, other| combos_overlap((Toggle::PushToMute, mute), (Toggle::Mute, other)) && combos_overlap((Toggle::Mute, other), (Toggle::PushToMute, mute));
        assert!(!overlap((0x4d, 0), (0x4d, 2)) && with_mute((0x4d, 0), (0x4d, 2)));
        assert!(with_mute((5, 4), (5, 4 | 2)) && with_mute((5, 4), (6, MOD_MOUSE4 | 4 | 2)));
        assert!(!with_mute((0x4d, 2), (0x4d, 4)) && !with_mute((0x4d, 2), (0x4d, 0)) && !with_mute((0x4d, 0), (0x4e, 2)));
        assert_eq!(crate::overlay::shortcut_keys(6, MOD_MOUSE4 | 2), ["CTRL", "MOUSE 4", "MOUSE 5"]);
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
    fn a_shortcut_uses_every_mouse_button_in_it() {
        // Mouse 4 + Mouse 5: Push to Talk on either would open with it.
        let both = (MOUSE_FORWARD, MOD_MOUSE4);
        assert!(combo_uses(both, MOUSE_BACK) && combo_uses(both, MOUSE_FORWARD));
        assert!(!combo_uses(both, MIDDLE_BUTTON) && !combo_uses(both, 0x4d) && !combo_uses(both, 0));
        // Ctrl + M is M's, not a mouse button's.
        assert!(combo_uses((0x4d, crate::overlay::MOD_CONTROL), 0x4d) && !combo_uses((0x4d, crate::overlay::MOD_CONTROL), MOUSE_BACK));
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
