//! Native sizing for RustCord's frameless Windows window.

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub fn enable(hwnd: isize, on: bool) {
    // Called on the window thread at creation and when switching title bars.
    unsafe {
        if on {
            if SetWindowSubclass(hwnd as HWND, Some(frame), 1, 0) == 0 {
                log::warn!("window: could not install Windows resize handles");
            }
        } else {
            RemoveWindowSubclass(hwnd as HWND, Some(frame), 1);
        }
    }
}

fn hit(r: RECT, pos: LPARAM, border: i32) -> u32 {
    // Both coordinates are signed on monitors left of or above the primary.
    let x = pos as i16 as i32;
    let y = (pos >> 16) as i16 as i32;
    let col = if x < r.left + border {
        0
    } else if x >= r.right - border {
        2
    } else {
        1
    };
    let row = if y < r.top + border {
        0
    } else if y >= r.bottom - border {
        2
    } else {
        1
    };
    [
        [HTTOPLEFT, HTTOP, HTTOPRIGHT],
        [HTLEFT, HTCLIENT, HTRIGHT],
        [HTBOTTOMLEFT, HTBOTTOM, HTBOTTOMRIGHT],
    ][row][col]
}

unsafe extern "system" fn frame(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(h, Some(frame), 1);
    }
    if !matches!(
        msg,
        WM_NCCALCSIZE | WM_NCHITTEST | WM_NCLBUTTONDOWN | WM_GETMINMAXINFO | WM_DPICHANGED
    ) {
        return DefSubclassProc(h, msg, wp, lp);
    }
    // winit removes the sizing frame in fullscreen.
    if GetWindowLongW(h, GWL_STYLE) as u32 & WS_THICKFRAME == 0 {
        // There RustCord's picture is to fill the whole window. winit leaves the taskbar's place
        // out if the window was maximized before, and Windows 10 draws a piece of its own frame
        // into that strip (#748); if it wasn't, the topmost row.
        if msg == WM_NCCALCSIZE && wp != 0 {
            return 0;
        }
        return DefSubclassProc(h, msg, wp, lp);
    }
    match msg {
        WM_NCHITTEST => {
            let mut rect = std::mem::zeroed::<RECT>();
            if IsZoomed(h) == 0 && GetWindowRect(h, &mut rect) != 0 {
                return hit(rect, lp, (5 * GetDpiForWindow(h) as i32 + 48) / 96) as LRESULT;
            }
            return HTCLIENT as LRESULT;
        }
        WM_NCLBUTTONDOWN if wp == HTCAPTION as usize => {
            // winit 0.30.13 posts a pointer to POINTS for StartDrag.
            // Windows expects the coordinates packed into the message.
            let mut p = std::mem::zeroed::<POINT>();
            if GetCursorPos(&mut p) != 0 {
                return DefSubclassProc(h, msg, wp, packed(p));
            }
        }
        WM_GETMINMAXINFO | WM_DPICHANGED => {
            // Let winit update its scale and preserve the logical size first.
            let result = DefSubclassProc(h, msg, wp, lp);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info) == 0 {
                return result;
            }
            let r = info.rcWork;
            let (width, height) = (r.right - r.left, r.bottom - r.top);
            if msg == WM_GETMINMAXINFO {
                // egui-winit stores the minimum in the first monitor's pixels.
                (*(lp as *mut MINMAXINFO)).ptMinTrackSize =
                    minimum(GetDpiForWindow(h), width, height);
            } else if IsZoomed(h) == 0 && IsIconic(h) == 0 {
                let mut rect = std::mem::zeroed::<RECT>();
                if GetWindowRect(h, &mut rect) != 0 {
                    let (cx, cy) = (rect.right - rect.left, rect.bottom - rect.top);
                    if cx > width || cy > height {
                        // Shrinking from the far edge alone can put most of the
                        // window back on the old monitor and change DPI again.
                        SetWindowPos(
                            h,
                            std::ptr::null_mut(),
                            if cx > width { r.left } else { rect.left },
                            if cy > height { r.top } else { rect.top },
                            cx.min(width),
                            cy.min(height),
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
            return result;
        }
        _ => {}
    }
    DefSubclassProc(h, msg, wp, lp)
}

fn minimum(dpi: u32, width: i32, height: i32) -> POINT {
    let [x, y] = crate::MIN_WINDOW_SIZE.map(|v| (v * dpi as f32 / 96.0).round() as i32);
    POINT {
        x: x.min(width),
        y: y.min(height),
    }
}

fn packed(p: POINT) -> LPARAM {
    (p.x as u16 as usize | ((p.y as u16 as usize) << 16)) as LPARAM
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_tracks_dpi_and_fits_the_work_area() {
        for (dpi, expected) in [(144, (1410, 840)), (96, (940, 560)), (192, (1600, 900))] {
            let p = minimum(dpi, 1600, 900);
            assert_eq!((p.x, p.y), expected);
        }
    }

    #[test]
    fn edges_and_corners_on_a_monitor_above_and_left() {
        let r = RECT {
            left: -1920,
            top: -1080,
            right: -320,
            bottom: -180,
        };
        let at = |x, y| hit(r, packed(POINT { x, y }), 8);
        assert_eq!(at(-1920, -1080), HTTOPLEFT);
        assert_eq!(at(-1000, -1073), HTTOP);
        assert_eq!(at(-321, -1080), HTTOPRIGHT);
        assert_eq!(at(-1913, -500), HTLEFT);
        assert_eq!(at(-328, -500), HTRIGHT);
        assert_eq!(at(-1920, -181), HTBOTTOMLEFT);
        assert_eq!(at(-1000, -188), HTBOTTOM);
        assert_eq!(at(-321, -181), HTBOTTOMRIGHT);
        assert_eq!(at(-329, -1072), HTCLIENT);
    }
}
