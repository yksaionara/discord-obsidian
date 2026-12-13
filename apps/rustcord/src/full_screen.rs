//! Full screen that covers the whole monitor, taskbar included (Windows).
//!
//! winit keeps a window without decorations that it holds maximized clear of
//! the taskbar (its `WM_NCCALCSIZE` cuts it to the work area), and a window
//! maximized before going full screen keeps `WS_MAXIMIZE`. So a maximized
//! window going full screen (a stream, a camera, a video) could stop 48 px
//! short of the bottom, with the taskbar showing below it. While winit holds
//! the window full screen, it is checked ten times a second: one that keeps a
//! frame, is maximized, or doesn't cover its monitor loses its frame, border
//! and rounded corners and is put over the whole monitor. Leaving full screen
//! gives them back.

use std::time::{Duration, Instant};

/// How often a full screen window is checked.
const EVERY: Duration = Duration::from_millis(100);

#[derive(Default)]
pub struct Keeper {
    /// The window's styles (normal, extended) from before full screen.
    saved: Option<(isize, isize)>,
    next: Option<Instant>,
}

impl Keeper {
    /// Once a frame. `on`: winit holds the window full screen. Returns when
    /// to look again.
    pub fn tick(&mut self, hwnd: isize, on: bool) -> Option<Duration> {
        if hwnd == 0 {
            return None;
        }
        if !on {
            self.next = None;
            if let Some(saved) = self.saved.take() {
                win::leave(hwnd, saved);
            }
            return None;
        }
        let now = Instant::now();
        if let Some(at) = self.next.filter(|at| now < *at) {
            return Some(at - now);
        }
        self.next = Some(now + EVERY);
        win::cover(hwnd, &mut self.saved);
        Some(EVERY)
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowRect, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, GWL_STYLE, HWND_TOP, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
        SWP_SHOWWINDOW, WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_WINDOWEDGE, WS_MAXIMIZE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
    };

    /// DWM's colours for "no border" and "the system's border".
    const COLOR_NONE: u32 = 0xFFFF_FFFE;
    const COLOR_DEFAULT: u32 = 0xFFFF_FFFF;

    /// The styles a full screen window loses.
    pub(super) const FRAME: isize = (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_BORDER | WS_DLGFRAME | WS_MAXIMIZE) as isize;
    const EDGES: isize = (WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_DLGMODALFRAME) as isize;

    /// Whether a window with `style` at `window` still needs covering: it
    /// keeps a frame or is maximized, or doesn't cover `monitor`.
    pub(super) fn uncovered(style: isize, window: RECT, monitor: RECT) -> bool {
        let same = window.left == monitor.left && window.top == monitor.top && window.right == monitor.right && window.bottom == monitor.bottom;
        style & FRAME != 0 || !same
    }

    fn attribute(hwnd: HWND, attribute: i32, value: u32) {
        // SAFETY: a u32 of the size given, for this process's own window.
        unsafe {
            DwmSetWindowAttribute(hwnd, attribute as u32, &value as *const u32 as *const core::ffi::c_void, 4);
        }
    }

    /// Takes the frame, border and corners off and covers the whole monitor,
    /// unless the window does already.
    pub fn cover(hwnd: isize, saved: &mut Option<(isize, isize)>) {
        let h = hwnd as HWND;
        // SAFETY: Win32 calls on this process's own window, with structures
        // sized as they ask.
        unsafe {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info) == 0 {
                return;
            }
            let monitor = info.rcMonitor;
            let style = GetWindowLongPtrW(h, GWL_STYLE);
            let mut window: RECT = std::mem::zeroed();
            if GetWindowRect(h, &mut window) != 0 && !uncovered(style, window, monitor) {
                return;
            }
            let extended = GetWindowLongPtrW(h, GWL_EXSTYLE);
            // The styles from before full screen, not those winit put back
            // while it was.
            if saved.is_none() {
                *saved = Some((style, extended));
            } else {
                log::info!("window: the full screen window lost its place; covering the monitor again");
            }
            SetWindowLongPtrW(h, GWL_STYLE, (style & !FRAME) | WS_POPUP as isize);
            SetWindowLongPtrW(h, GWL_EXSTYLE, extended & !EDGES);
            attribute(h, DWMWA_BORDER_COLOR, COLOR_NONE);
            attribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND as u32);
            let RECT { left, top, right, bottom } = monitor;
            SetWindowPos(h, HWND_TOP, left, top, right - left, bottom - top, SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
        }
    }

    /// Gives back the frame, border and rounded corners.
    pub fn leave(hwnd: isize, (style, extended): (isize, isize)) {
        let h = hwnd as HWND;
        // SAFETY: as in `cover`.
        unsafe {
            SetWindowLongPtrW(h, GWL_STYLE, style);
            SetWindowLongPtrW(h, GWL_EXSTYLE, extended);
            attribute(h, DWMWA_BORDER_COLOR, COLOR_DEFAULT);
            SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE);
        }
        crate::tray::round_corners(hwnd);
    }
}

#[cfg(not(windows))]
mod win {
    pub fn cover(_: isize, _: &mut Option<(isize, isize)>) {}
    pub fn leave(_: isize, _: (isize, isize)) {}
}

#[cfg(all(test, windows))]
mod tests {
    use super::win::uncovered;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WS_MAXIMIZE, WS_POPUP, WS_THICKFRAME, WS_VISIBLE};

    /// What a full screen stream left on a 1080p monitor with a 48 px
    /// taskbar: still maximized, cut to the work area.
    #[test]
    fn a_full_screen_window_still_maximized_or_short_is_covered_again() {
        let monitor = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let popup = (WS_POPUP | WS_VISIBLE) as isize;
        assert!(!uncovered(popup, monitor, monitor));
        assert!(uncovered(popup | WS_MAXIMIZE as isize, monitor, monitor));
        assert!(uncovered(popup | WS_THICKFRAME as isize, monitor, monitor));
        let maximized = RECT { left: -8, top: -8, right: 1928, bottom: 1040 };
        assert!(uncovered(popup, maximized, monitor));
    }
}
