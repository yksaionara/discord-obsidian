//! The system's file dialogs, in front of RustCord's window.

use std::sync::atomic::{AtomicU64, Ordering};
use wry::raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, WindowHandle};

/// The window they belong to, by the system's number for it: a window handle
/// on Windows, a window's id on X11. 0 for none: macOS keeps its dialogs in
/// front by itself, and Wayland has no such number.
static WINDOW: AtomicU64 = AtomicU64::new(0);

/// File dialogs belong to `frame`'s window from now on.
pub fn belong_to(frame: &eframe::Frame) {
    let number = match frame.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(w)) => w.hwnd.get() as u64,
        Ok(RawWindowHandle::Xlib(w)) => w.window as u64,
        _ => 0,
    };
    WINDOW.store(number, Ordering::Relaxed);
}

/// A file dialog. One that belongs to no window can open behind RustCord's,
/// which waits for its answer and looks frozen until somebody finds it.
pub fn new() -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new();
    match owner() {
        Some(window) => dialog.set_parent(&Owner(window)),
        None => dialog,
    }
}

/// The window in use if it is one of RustCord's (a call's own window), else
/// the main one.
#[cfg(windows)]
fn owner() -> Option<RawWindowHandle> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: no arguments but a window's handle, which may be one that is gone.
    let in_use = unsafe {
        let window = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(window, &mut process);
        (process == std::process::id()).then_some(window as isize)
    };
    let window = in_use.unwrap_or(WINDOW.load(Ordering::Relaxed) as isize);
    std::num::NonZeroIsize::new(window).map(|w| RawWindowHandle::Win32(wry::raw_window_handle::Win32WindowHandle::new(w)))
}

#[cfg(not(windows))]
fn owner() -> Option<RawWindowHandle> {
    let window = WINDOW.load(Ordering::Relaxed);
    (window != 0).then(|| RawWindowHandle::Xlib(wry::raw_window_handle::XlibWindowHandle::new(window as _)))
}

struct Owner(RawWindowHandle);

impl HasWindowHandle for Owner {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: a window's number, which the system looks up; one that is gone is refused there.
        Ok(unsafe { WindowHandle::borrow_raw(self.0) })
    }
}

impl HasDisplayHandle for Owner {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}
