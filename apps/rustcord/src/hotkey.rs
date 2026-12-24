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

    /// The ones `leave_out` doesn't name.
    pub fn without(self, leave_out: impl Fn(Toggle) -> bool) -> Self {
        Toggle::ALL.into_iter().filter(|t| self.has(*t) && leave_out(*t)).fold(self, |left, t| Self(left.0 & !t.bit()))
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

/// Whether a key on its own types or edits text: a toggle shortcut on one
/// stays quiet while you write in RustCord, and Settings says that it
/// answers whenever the key is typed elsewhere.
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

/// The one left or right Shift, Ctrl or Alt pressed since recording began (for
/// recording it as a shortcut on its own): `Some(0)` while more than one is.
#[cfg(windows)]
pub fn modifier_key_down(before: &Before) -> Option<u32> {
    // AltGr is Right Alt with a Left Ctrl that Windows adds.
    let right_alt = pressed(0xa5);
    let mut down = (0xa0..=0xa5u32).filter(|vk| pressed(*vk) && !before.has(*vk) && !(right_alt && *vk == 0xa2));
    let first = down.next()?;
    Some(if down.next().is_some() { 0 } else { first })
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
const MOUSE_MODS: u32 = MOD_MIDDLE | MOD_MOUSE4 | MOD_MOUSE5;

/// A mouse button's modifier bit (0 for anything else).
fn button_bit(vk: u32) -> u32 {
    match vk {
        MIDDLE_BUTTON => MOD_MIDDLE,
        5 => MOD_MOUSE4,
        6 => MOD_MOUSE5,
        _ => 0,
    }
}

/// Whether pressing a shortcut takes pressing `vk`: its key, or one of the
/// mouse buttons held with it.
pub fn combo_uses((key, mods): (u32, u32), vk: u32) -> bool {
    vk != 0 && (key == vk || mods & button_bit(vk) != 0)
}

/// Whether a toggle keybind (System → Custom Keybinds) is this key with
/// exactly these `overlay::MOD_*` modifiers. RustCord's own shortcut on it
/// then stays quiet: both would answer the one press.
pub fn is_toggle(vk: u32, mods: u32) -> bool {
    vk != 0 && TOGGLE_KEYS.iter().any(|slot| slot.load(Ordering::Acquire) == (vk & 0xffff) | mods << 16)
}

/// The mouse buttons of a shortcut, its key's and the ones held with it, as bits.
/// (Toggle shortcuts are recorded on Windows only.)
#[cfg(any(windows, test))]
fn buttons((key, mods): (u32, u32)) -> u32 {
    button_bit(key) | mods & MOUSE_MODS
}

/// The mouse buttons down, as a shortcut with `keyboard` modifiers: the
/// highest one is the key, the others modifiers.
#[cfg(any(windows, test))]
fn mouse_combo(down: impl Fn(u32) -> bool, keyboard: u32) -> Option<(u32, u32)> {
    MOUSE_BUTTONS.into_iter().filter(|vk| down(*vk)).fold(None, |combo, vk| Some((vk, combo.map_or(keyboard, |(key, mods)| mods | button_bit(key)))))
}

/// Recording a toggle shortcut, one look at what is pressed (`now`, from
/// [`toggle_combo_pressed`]): the shortcut once it is complete. Mouse
/// buttons are kept until they are all let go, so a second one can join the
/// first; `best` holds the most of them pressed together so far.
#[cfg(any(windows, test))]
pub fn record_step(best: &mut Option<(u32, u32)>, now: Option<(u32, u32)>) -> Option<(u32, u32)> {
    match now {
        Some(c) if is_mouse_button(c.0) => {
            if best.is_none_or(|b| buttons(c).count_ones() >= buttons(b).count_ones()) {
                *best = Some(c);
            }
            None
        }
        _ => best.take().or(now),
    }
}

/// A Toggle Mute / Toggle Deafen shortcut being pressed right now (for
/// recording it, through [`record_step`]), as (key, modifiers): any key with
/// or without Shift, Ctrl and Alt, as in Discord, or middle and side mouse
/// buttons. (Shift, Ctrl or Alt on its own is recorded when it's let go: see
/// [`modifier_key_down`].)
#[cfg(windows)]
pub fn toggle_combo_pressed(before: &mut Before) -> Option<(u32, u32)> {
    before.look(others_down(0));
    let fresh = |vk| pressed(vk) && !before.has(vk);
    mouse_combo(fresh, held_modifiers()).or_else(|| Some((crate::overlay::key_down(fresh)?, held_modifiers())))
}

/// Whether a press of one toggle shortcut would also set off the other: the
/// same key with the same modifiers, or mouse buttons that are all part of
/// the other's, either with the same Shift, Ctrl and Alt or with none (which
/// counts with any held).
#[cfg(any(windows, test))]
pub fn combos_overlap(a: (u32, u32), b: (u32, u32)) -> bool {
    let keyboard = |c: (u32, u32)| c.1 & !MOUSE_MODS;
    let fires = |x: (u32, u32), y: (u32, u32)| match buttons(x) {
        0 => x == y,
        bits => bits & buttons(y) == bits && (keyboard(x) == 0 || keyboard(x) == keyboard(y)),
    };
    fires(a, b) || fires(b, a)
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

/// Whether `vk` is the Push-to-Talk key or part of a toggle keybind (its key
/// with any modifiers, or a mouse button held with it), so RustCord leaves
/// its own use of it alone.
pub fn is_bound(vk: u32) -> bool {
    let part_of = |v: u32| v != 0 && combo_uses((v & 0xffff, v >> 16), vk);
    is_push_to_talk(vk) || TOGGLE_KEYS.iter().any(|slot| part_of(slot.load(Ordering::Acquire)))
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

/// One look at the watched shortcuts: the ones (their bits) whose key (and
/// mouse buttons) went down since the last look while exactly their modifiers are held (a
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
            // (Mouse buttons held with it: all of them down too.)
            Some((key, mods)) if key_down(key) && MOUSE_BUTTONS.into_iter().all(|vk| mods & button_bit(vk) == 0 || key_down(vk)) => {
                let mods = mods & !MOUSE_MODS;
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

    #[test]
    fn recording_keeps_every_mouse_button_pressed_until_they_are_let_go() {
        let mut best = None;
        // Mouse 5, then Mouse 4 too, then Mouse 5 let go first.
        assert_eq!(record_step(&mut best, Some((6, 0))), None);
        assert_eq!(record_step(&mut best, Some((6, MOD_MOUSE4))), None);
        assert_eq!(record_step(&mut best, Some((5, 0))), None);
        assert_eq!(record_step(&mut best, None), Some((6, MOD_MOUSE4)));
        assert_eq!(best, None);
        // One button: recorded once it is let go.
        assert_eq!(record_step(&mut best, Some((5, 2))), None);
        assert_eq!(record_step(&mut best, None), Some((5, 2)));
        // A key combination: at once.
        assert_eq!(record_step(&mut best, Some((0x4d, 4))), Some((0x4d, 4)));
        // The pressed buttons, the highest one as the key.
        let held = |set: &'static [u32]| mouse_combo(|vk| set.contains(&vk), 0);
        assert_eq!(held(&[5, 6]), Some((6, MOD_MOUSE4)));
        assert_eq!(held(&[MIDDLE_BUTTON, 5]), Some((5, MOD_MIDDLE)));
        assert_eq!(held(&[]), None);
    }

    #[test]
    fn shortcuts_with_mouse_buttons_overlap_when_one_press_sets_off_both() {
        let both = (6, MOD_MOUSE4);
        assert!(combos_overlap((6, 0), both), "Mouse 5 alone fires on the way to both");
        assert!(combos_overlap(both, (5, 0)));
        assert!(combos_overlap(both, (6, MOD_MOUSE4 | 2)), "both, and Ctrl + both");
        assert!(!combos_overlap((5, 2), (6, MOD_MOUSE4 | 4)), "Ctrl + Mouse 4, Shift + both");
        assert!(!combos_overlap((6, 0), (5, MOD_MIDDLE)));
        assert!(!combos_overlap(both, (0x4d, 4)));
        // Unchanged: keys, and one mouse button.
        assert!(combos_overlap((0x4d, 4), (0x4d, 4)) && !combos_overlap((0x4d, 4), (0x4d, 2)));
        assert!(combos_overlap((5, 0), (5, 2)) && !combos_overlap((5, 4), (5, 2)));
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
