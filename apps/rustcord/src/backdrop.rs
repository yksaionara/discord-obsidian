//! The see-through window: one of Windows 11's own materials under
//! RustCord's translucent panels. The macOS UI theme asks for Acrylic (what
//! is behind the window, other windows included, blurred and tinted); a
//! theme made for a see-through window (Discord Mica, see
//! `rencord::theme::Translation::clear_window`) for the material picked in
//! Settings → Themes, Mica (the desktop's wallpaper, blurred and tinted:
//! never the windows behind) unless another is picked, as in Vesktop.
//!
//! RustCord's OpenGL picture always has an alpha channel, but Windows only
//! uses it once blur-behind is switched on for the window (that is how
//! winit's transparent windows work). With it on, the system backdrop shows
//! wherever RustCord paints less than opaque. Both can be switched while the
//! window is open, so changing themes needs no restart, and Classic's window
//! stays exactly as it always was.
//!
//! Windows turns its Acrylic solid while another window is active, as on its
//! own see-through windows, and nothing asks it not to. A window that stays
//! see-through then takes the window accent's acrylic instead, the older
//! blur the taskbar uses, which ignores focus.
//!
//! Windows 10 and other systems have no such backdrop: `set` says so and the
//! theme keeps its panels opaque there.

/// What shows through the see-through window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Material {
    Acrylic,
    #[default]
    Mica,
    /// Mica with more of the wallpaper's colour, as Windows' tabbed windows
    /// have it.
    MicaAlt,
    /// Settings → Appearance → Window Transparency: what is behind the
    /// window, blurred or as it is. Not among a theme's choices.
    Blurred,
    /// Blurred less.
    Soft,
    Clear,
}

impl Material {
    /// The materials a theme's see-through window offers, in Settings' order.
    pub const CHOICES: [Material; 3] = [Material::Mica, Material::MicaAlt, Material::Acrylic];

    /// Windows' name for it, which stays as it is in every language.
    pub fn name(self) -> &'static str {
        match self {
            Material::Acrylic => "Acrylic",
            Material::Mica => "Mica",
            Material::MicaAlt => "Mica Alt",
            Material::Blurred => "Blurred",
            Material::Soft => "Soft",
            Material::Clear => "Clear",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Material::Acrylic => "acrylic",
            Material::Mica => "mica",
            Material::MicaAlt => "mica-alt",
            Material::Blurred => "blurred",
            Material::Soft => "soft",
            Material::Clear => "clear",
        }
    }

    /// Windows draws it in the window's frame, which then has to be the whole
    /// window. The others go without: once the window is open, Windows paints
    /// a frame without a backdrop solid grey, and nothing behind the window
    /// would show (#619).
    pub fn in_frame(self) -> bool {
        matches!(self, Material::Acrylic | Material::Mica | Material::MicaAlt)
    }

    /// About what it looks like where nothing colourful is behind it: Windows
    /// 11's own fallback colours (a theme's solid colours are mixed over it).
    pub fn tint(self, dark: bool) -> [u8; 3] {
        match (self, dark) {
            (Material::Mica, true) => [32, 32, 32],
            (Material::Mica, false) => [243, 243, 243],
            (Material::MicaAlt, true) => [10, 10, 10],
            (Material::MicaAlt, false) => [218, 218, 218],
            (Material::Acrylic | Material::Blurred | Material::Soft | Material::Clear, true) => [44, 44, 44],
            (Material::Acrylic | Material::Blurred | Material::Soft | Material::Clear, false) => [249, 249, 249],
        }
    }
}

impl serde::Serialize for Material {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.key())
    }
}

impl<'de> serde::Deserialize<'de> for Material {
    /// One this version doesn't know (saved by a newer RustCord) reads as
    /// Mica instead of making the whole prefs file unreadable.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(v.as_str().and_then(|k| Material::CHOICES.into_iter().find(|m| m.key() == k)).unwrap_or_default())
    }
}

/// Turns the see-through window on or off. `dark` picks a dark or light
/// tint, and `unfocused` keeps the window see-through while another window
/// is active (Acrylic only; Blurred and Clear always do, and work before
/// Windows 11 22H2 too). Returns whether the window is now see-through.
#[cfg(windows)]
pub fn set(hwnd: isize, on: bool, dark: bool, unfocused: bool, material: Material) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{
        DwmEnableBlurBehindWindow, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_AUTO, DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND,
    };
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};
    use windows_sys::Win32::UI::Controls::MARGINS;

    if hwnd == 0 {
        return false;
    }
    let hwnd = hwnd as HWND;
    let attribute = |which: i32, value: i32| unsafe { DwmSetWindowAttribute(hwnd, which as u32, &value as *const i32 as *const core::ffi::c_void, 4) >= 0 };
    // The whole window as its frame, or none of it.
    let frame = |whole: bool| {
        let side = if whole { -1 } else { 0 };
        let margins = MARGINS { cxLeftWidth: side, cxRightWidth: side, cyTopHeight: side, cyBottomHeight: side };
        // SAFETY: `margins` outlives the call, which refuses a window that is gone.
        unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };
    };
    unsafe {
        if on {
            // Windows 11 22H2 and later; earlier versions refuse the attribute.
            let backdrop = match material {
                Material::Acrylic => DWMSBT_TRANSIENTWINDOW,
                Material::Mica => DWMSBT_MAINWINDOW,
                Material::MicaAlt => DWMSBT_TABBEDWINDOW,
                Material::Blurred | Material::Soft | Material::Clear => DWMSBT_NONE,
            };
            if !attribute(DWMWA_SYSTEMBACKDROP_TYPE, backdrop) && backdrop != DWMSBT_NONE {
                return false;
            }
            attribute(DWMWA_USE_IMMERSIVE_DARK_MODE, dark as i32);
            frame(material.in_frame());
            // An empty blur region: no blur of Windows 7's kind, only the
            // picture's alpha honoured.
            let region = CreateRectRgn(0, 0, -1, -1);
            let behind = DWM_BLURBEHIND { dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION, fEnable: 1, hRgnBlur: region, fTransitionOnMaximized: 0 };
            let ok = DwmEnableBlurBehindWindow(hwnd, &behind) >= 0;
            DeleteObject(region);
            if !ok {
                set(hwnd as isize, false, dark, false, material);
                return false;
            }
            // Staying see-through: the accent's acrylic in place of the
            // system backdrop (one of them at a time). Where the accent
            // fails, the system backdrop stays.
            if material == Material::Blurred {
                accent(hwnd, Accent::Blur { dark });
            } else if material == Material::Soft {
                accent(hwnd, Accent::Soft);
            } else if unfocused && material == Material::Acrylic && accent(hwnd, Accent::Acrylic { dark }) {
                attribute(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_NONE);
                frame(false);
            } else {
                accent(hwnd, Accent::Off);
            }
            true
        } else {
            accent(hwnd, Accent::Off);
            let behind = DWM_BLURBEHIND { dwFlags: DWM_BB_ENABLE, fEnable: 0, hRgnBlur: std::ptr::null_mut(), fTransitionOnMaximized: 0 };
            DwmEnableBlurBehindWindow(hwnd, &behind);
            frame(false);
            attribute(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_AUTO);
            false
        }
    }
}

/// Sets the see-through window's dark or light tint again where something
/// else changed it: the backdrop would go dark behind a light theme's dark
/// text (#581). Returns whether it had changed.
#[cfg(windows)]
pub fn keep_tint(hwnd: isize, dark: bool) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let (hwnd, which) = (hwnd as HWND, DWMWA_USE_IMMERSIVE_DARK_MODE as u32);
    let (mut now, wanted) = (dark as i32, dark as i32);
    // SAFETY: the window is RustCord's own, alive while it draws, and the
    // attribute is a BOOL.
    unsafe {
        let read = DwmGetWindowAttribute(hwnd, which, (&mut now as *mut i32).cast(), 4) >= 0;
        let changed = read && (now != 0) != dark;
        // (Set where it can't be read, too: setting it to what it is does nothing.)
        if changed || !read {
            DwmSetWindowAttribute(hwnd, which, (&wanted as *const i32).cast(), 4);
        }
        changed
    }
}

#[cfg(not(windows))]
pub fn keep_tint(_hwnd: isize, _dark: bool) -> bool {
    false
}

/// Off Windows a window is see-through only if it was made so when RustCord
/// started (see `main`), and nothing here blurs what is behind it.
#[cfg(not(windows))]
pub static MADE_TRANSPARENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(windows))]
pub fn set(_hwnd: isize, on: bool, _dark: bool, _unfocused: bool, material: Material) -> bool {
    on && matches!(material, Material::Blurred | Material::Soft | Material::Clear) && MADE_TRANSPARENT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Gives the window its system menu back, or takes it away.
///
/// With the frame extended over the whole window, Windows draws its own
/// minimize, maximize and close buttons in the top right corner, and they
/// show through RustCord's see-through title bar beside its own (#474).
/// Windows draws them only for a window with a system menu, so a frameless
/// see-through window goes without one, except while Alt+Space shows it
/// (`open_window_menu`). Alt+F4 still closes it. winit puts the menu back
/// whenever it sets the window's styles again (maximizing, for one), so this
/// is called every frame; it changes the style only when it has to.
///
/// `false`: the menu stays for now, as the window menu is showing.
#[cfg(windows)]
pub fn window_menu(hwnd: isize, on: bool) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, SetWindowPos, GWL_STYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_SYSMENU,
    };
    if hwnd == 0 {
        return true;
    }
    let hwnd = hwnd as HWND;
    // SAFETY: the window is RustCord's own, alive while it draws.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let wanted = if on { style | WS_SYSMENU } else { style & !WS_SYSMENU };
        if wanted == style {
            return true;
        }
        if !on && in_menu() {
            return false;
        }
        SetWindowLongW(hwnd, GWL_STYLE, wanted as i32);
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    true
}

#[cfg(not(windows))]
pub fn window_menu(_hwnd: isize, _on: bool) -> bool {
    true
}

/// Alt+Space on a window that goes without its system menu (see
/// `window_menu`): the menu comes back while Windows shows it. (Windows
/// only opens it for a window that has one; the request is posted, so it
/// opens once this frame is over, outside RustCord's drawing.)
#[cfg(windows)]
pub fn open_window_menu(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, SC_KEYMENU, WM_SYSCOMMAND};
    if hwnd == 0 {
        return;
    }
    window_menu(hwnd, true);
    // SAFETY: a message to RustCord's own window.
    unsafe {
        PostMessageW(hwnd as _, WM_SYSCOMMAND, SC_KEYMENU as usize, b' ' as isize);
    }
}

#[cfg(not(windows))]
pub fn open_window_menu(_hwnd: isize) {}

/// This thread is in a menu's loop (the window menu showing).
#[cfg(windows)]
fn in_menu() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO, GUI_INMENUMODE, GUI_SYSTEMMENUMODE};
    // SAFETY: a zeroed GUITHREADINFO with its size set, as the call asks.
    unsafe {
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        GetGUIThreadInfo(GetCurrentThreadId(), &mut info) != 0 && info.flags & (GUI_INMENUMODE | GUI_SYSTEMMENUMODE) != 0
    }
}

/// The window accent's effect.
#[cfg(windows)]
#[derive(Clone, Copy)]
enum Accent {
    Off,
    /// Blurred, with RustCord's tint over it.
    Acrylic { dark: bool },
    /// Blurred, hardly tinted: the theme's own colours lie over it.
    Blur { dark: bool },
    /// Windows 10's older blur, with a smaller radius and no tint. (Neither
    /// takes a radius: these two are all the strengths Windows has.)
    Soft,
}

/// Sets the window accent through `SetWindowCompositionAttribute`: user32
/// exports it by name since Windows 10 without documenting it, so it is
/// looked up at run time. Returns whether Windows took it.
#[cfg(windows)]
fn accent(hwnd: windows_sys::Win32::Foundation::HWND, effect: Accent) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        /// 0xAABBGGRR.
        tint: u32,
        animation: u32,
    }
    #[repr(C)]
    struct CompositionData {
        attribute: u32,
        data: *mut core::ffi::c_void,
        size: usize,
    }
    /// `WCA_ACCENT_POLICY`.
    const ACCENT_POLICY: u32 = 19;
    /// `ACCENT_DISABLED`, `ACCENT_ENABLE_ACRYLICBLURBEHIND`.
    const DISABLED: u32 = 0;
    const ACRYLIC: u32 = 4;
    /// `ACCENT_ENABLE_BLURBEHIND`.
    const BLUR_BEHIND: u32 = 3;
    /// About as much tint as Windows' own Acrylic puts over what is behind
    /// (its dark or light grey at 60 %); RustCord's panels add their own.
    const DARK_TINT: u32 = 0x9920_2020;
    const LIGHT_TINT: u32 = 0x99F3_F3F3;

    let (state, tint) = match effect {
        Accent::Off => (DISABLED, 0),
        Accent::Soft => (BLUR_BEHIND, 0),
        Accent::Acrylic { dark } => (ACRYLIC, if dark { DARK_TINT } else { LIGHT_TINT }),
        // (A tint of nothing at all would switch the blur off.)
        Accent::Blur { dark } => (ACRYLIC, 0x2600_0000 | (if dark { DARK_TINT } else { LIGHT_TINT }) & 0x00FF_FFFF),
    };
    let user32: Vec<u16> = "user32.dll\0".encode_utf16().collect();
    // SAFETY: user32 is loaded in every process with a window, and the
    // function has this signature on every Windows that exports it. Both
    // structures outlive the call.
    unsafe {
        let module = GetModuleHandleW(user32.as_ptr());
        if module.is_null() {
            return false;
        }
        let Some(f) = GetProcAddress(module, c"SetWindowCompositionAttribute".as_ptr().cast()) else {
            return false;
        };
        let set_attribute: unsafe extern "system" fn(HWND, *mut CompositionData) -> i32 = std::mem::transmute(f);
        let mut policy = AccentPolicy { state, flags: 0, tint, animation: 0 };
        let mut data = CompositionData { attribute: ACCENT_POLICY, data: (&raw mut policy).cast(), size: size_of::<AccentPolicy>() };
        set_attribute(hwnd, &mut data) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::Material;

    #[test]
    fn only_windows_own_materials_take_the_whole_window_as_frame() {
        for material in Material::CHOICES {
            assert!(material.in_frame(), "{}", material.name());
        }
        for material in [Material::Clear, Material::Blurred, Material::Soft] {
            assert!(!material.in_frame(), "{} would show Windows' grey frame", material.name());
        }
    }
}
