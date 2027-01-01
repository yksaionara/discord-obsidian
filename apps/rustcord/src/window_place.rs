//! The window opens where it was last closed: on the same monitor, at the
//! same position and size, maximized or not (`window.json` in RustCord's
//! config folder). Windows only for now; elsewhere it opens at its default
//! size.

use std::path::{Path, PathBuf};

/// The window's restored (not maximized) bounds in screen pixels, and
/// whether it was maximized.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

/// Where it is kept. Test windows (`RUSTCORD_KEEP_OTHERS`) and the demo keep
/// none, so they never move yours, unless given their own
/// `RUSTCORD_DEV_WINDOW` file.
pub fn file(demo: bool) -> Option<PathBuf> {
    if let Some(f) = crate::diagnostics::dev_var_os("RUSTCORD_DEV_WINDOW") {
        return Some(f.into());
    }
    if demo || std::env::var_os("RUSTCORD_KEEP_OTHERS").is_some() {
        return None;
    }
    crate::paths::config_dir().map(|d| d.join("window.json"))
}

/// Where a test window (`RUSTCORD_DEV_WINDOW`) opens windows of its own:
/// where it stands, so out of sight when it is.
pub fn test_place(ctx: &eframe::egui::Context) -> Option<eframe::egui::Pos2> {
    crate::diagnostics::dev_var_os("RUSTCORD_DEV_WINDOW")?;
    ctx.input(|i| i.viewport().outer_rect).map(|r| r.min)
}

pub fn load(file: Option<&Path>) -> Option<Placement> {
    file.and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| serde_json::from_str(&s).ok())
}

pub fn save(file: Option<&Path>, place: &Placement) {
    if let Some(f) = file {
        crate::features::write_json(f, place);
    }
}

/// Where a window kept at `place` goes on a monitor whose work area is
/// `work` (left, top, right, bottom): wholly on it, no larger than it, and
/// in its middle when `place`'s own monitor is gone. (x, y, width, height).
#[cfg(any(windows, test))]
fn fit(place: &Placement, work: [i32; 4], unplugged: bool) -> [i32; 4] {
    let [left, top, right, bottom] = work;
    let width = place.width.min(right - left);
    let height = place.height.min(bottom - top);
    if unplugged {
        [left + (right - left - width) / 2, top + (bottom - top - height) / 2, width, height]
    } else {
        [place.x.clamp(left, right - width), place.y.clamp(top, bottom - height), width, height]
    }
}

/// Where Windows puts a maximized window on a monitor whose work area is
/// `work` (left, top, right, bottom): over all of it, its resizing border
/// (`border`, x and y) hanging over every edge. (left, top, right, bottom).
#[cfg(any(windows, test))]
fn maximized(work: [i32; 4], border: [i32; 2]) -> [i32; 4] {
    let ([left, top, right, bottom], [x, y]) = (work, border);
    [left - x, top - y, right + x, bottom + y]
}

#[cfg(windows)]
pub use win::{apply, follow_display, move_shown, read};

#[cfg(not(windows))]
pub fn read(_: isize) -> Option<Placement> {
    None
}
#[cfg(not(windows))]
pub fn apply(_: isize, _: &Placement) {}
#[cfg(not(windows))]
pub fn follow_display(_: isize) {}
#[cfg(not(windows))]
pub fn move_shown(_: isize, _: &Placement) {}

#[cfg(windows)]
mod win {
    use super::Placement;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const DISPLAY_WATCH_ID: usize = 0x0D15;

    /// Keep the window filling its monitor while it's maximized, whatever
    /// the screen's resolution does. Windows resizes maximized windows when
    /// the resolution is changed in its settings, but not when a game
    /// changes it for itself (full screen at a stretched resolution, and
    /// back): the window stayed at the old size, in a corner of the screen.
    pub fn follow_display(hwnd: isize) {
        // SAFETY: the window is this thread's (the UI thread's) and outlives
        // the subclass, which Windows removes with it.
        if hwnd != 0 && unsafe { SetWindowSubclass(hwnd as HWND, Some(display_watch), DISPLAY_WATCH_ID, 0) } == 0 {
            log::warn!("window: couldn't watch the screen's resolution");
        }
    }

    unsafe extern "system" fn display_watch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
        // (The work area can change after the resolution: Explorer moves
        // the taskbar once it has seen the new one.)
        if msg == WM_DISPLAYCHANGE || (msg == WM_SETTINGCHANGE && wparam == SPI_SETWORKAREA as usize) {
            fill_monitor(hwnd);
        }
        result
    }

    /// A maximized window that doesn't cover its monitor's work area is put
    /// back over it, as Windows maximizes it.
    unsafe fn fill_monitor(h: HWND) {
        if IsZoomed(h) == 0 || IsIconic(h) != 0 {
            return;
        }
        let Some(work) = work_area(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST)) else { return };
        let dpi = GetDpiForWindow(h);
        let padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        let border = [GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding, GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding];
        let [left, top, right, bottom] = super::maximized([work.left, work.top, work.right, work.bottom], border);
        let mut now: RECT = std::mem::zeroed();
        if GetWindowRect(h, &mut now) == 0 || [now.left, now.top, now.right, now.bottom] == [left, top, right, bottom] {
            return;
        }
        log::info!("window: the screen changed and left the maximized window at {}x{}; filling it again ({}x{})", now.right - now.left, now.bottom - now.top, right - left, bottom - top);
        SetWindowPos(h, std::ptr::null_mut(), left, top, right - left, bottom - top, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
    }

    unsafe fn work_area(monitor: HMONITOR) -> Option<RECT> {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
    }

    /// Where the window is now (or would be, restored), as RustCord keeps it.
    pub fn read(hwnd: isize) -> Option<Placement> {
        if hwnd == 0 {
            return None;
        }
        unsafe {
            let h = hwnd as HWND;
            let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
            wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(h, &mut wp) == 0 {
                return None;
            }
            // A window on the taskbar gets its bounds in "workspace"
            // coordinates, which start at the main monitor's work area
            // (they differ from the screen's with the taskbar at the top or
            // left); a tool window gets screen coordinates.
            let (dx, dy) = if GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 {
                (0, 0)
            } else {
                let work = work_area(MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY))?;
                (work.left, work.top)
            };
            let r = wp.rcNormalPosition;
            let shown = wp.showCmd as i32;
            let maximized = shown == SW_SHOWMAXIMIZED || (shown == SW_SHOWMINIMIZED && wp.flags & WPF_RESTORETOMAXIMIZED != 0);
            Some(Placement { x: r.left + dx, y: r.top + dy, width: r.right - r.left, height: r.bottom - r.top, maximized })
        }
    }

    /// Moves the window to `place`'s restored bounds: whole on a monitor, on
    /// the main one, in the middle, if its own was unplugged, and never
    /// larger than the monitor's work area. Whether it could.
    unsafe fn set_bounds(h: HWND, place: &Placement) -> bool {
        if h.is_null() || place.width <= 0 || place.height <= 0 {
            return false;
        }
        let rect = RECT { left: place.x, top: place.y, right: place.x + place.width, bottom: place.y + place.height };
        let mut monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
        let unplugged = monitor.is_null();
        if unplugged {
            monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTOPRIMARY);
        }
        let Some(work) = work_area(monitor) else { return false };
        let [x, y, width, height] = super::fit(place, [work.left, work.top, work.right, work.bottom], unplugged);
        // Twice: a first move onto a monitor with another scale makes
        // the window resize itself for that scale.
        for _ in 0..2 {
            SetWindowPos(h, std::ptr::null_mut(), x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        true
    }

    /// Put the window, which is on screen, where `place` says.
    pub fn move_shown(hwnd: isize, place: &Placement) {
        unsafe {
            let h = hwnd as HWND;
            if h.is_null() || IsWindowVisible(h) == 0 {
                return;
            }
            if IsZoomed(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            if set_bounds(h, place) && place.maximized {
                ShowWindow(h, SW_MAXIMIZE);
            }
        }
    }

    /// Put the window, still hidden before its first frame, where `place`
    /// says.
    pub fn apply(hwnd: isize, place: &Placement) {
        unsafe {
            let h = hwnd as HWND;
            if set_bounds(h, place) && place.maximized {
                // Maximized while hidden, as winit does it, but cloaked so
                // that the moment it is shown for that never reaches the
                // screen. It keeps the bounds above for when it's restored.
                let cloak = |on: i32| DwmSetWindowAttribute(h, DWMWA_CLOAK as u32, &on as *const i32 as *const core::ffi::c_void, 4);
                cloak(1);
                ShowWindow(h, SW_MAXIMIZE);
                ShowWindow(h, SW_HIDE);
                cloak(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{fit, maximized, Placement};

    const SECOND: [i32; 4] = [2560, 0, 4480, 1000];

    #[test]
    fn stays_where_it_was() {
        let place = Placement { x: 3000, y: 60, width: 1300, height: 800, maximized: false };
        assert_eq!(fit(&place, SECOND, false), [3000, 60, 1300, 800]);
    }

    #[test]
    fn comes_back_wholly_on_its_monitor() {
        let off_the_edge = Placement { x: 4000, y: -40, width: 1300, height: 800, maximized: false };
        assert_eq!(fit(&off_the_edge, SECOND, false), [3180, 0, 1300, 800]);
        let too_big = Placement { x: 2500, y: 0, width: 2500, height: 1400, maximized: true };
        assert_eq!(fit(&too_big, SECOND, false), [2560, 0, 1920, 1000]);
    }

    #[test]
    fn maximized_covers_the_work_area_with_its_border_over_the_edges() {
        // What Windows gives a maximized window at 100 % (an 8 px border)
        // on a 2560 x 1440 screen with the taskbar at the bottom.
        assert_eq!(maximized([0, 0, 2560, 1392], [8, 8]), [-8, -8, 2568, 1400]);
        assert_eq!(maximized([-1080, 0, 0, 1872], [8, 8]), [-1088, -8, 8, 1880]);
    }

    #[test]
    fn unplugged_monitor_means_the_middle_of_the_main_one() {
        let place = Placement { x: 6000, y: 60, width: 1300, height: 800, maximized: false };
        assert_eq!(fit(&place, [0, 0, 2560, 1000], true), [630, 100, 1300, 800]);
    }
}
