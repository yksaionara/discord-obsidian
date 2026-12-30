//! A screen or a window through GDI, the last way left when Windows refuses the others, as in
//! Discord's client: a copy of the screen, or the window asked to draw itself into a bitmap.
//! It costs the processor a picture's copy each time, so it gives at most [`MOST_FPS`], and
//! rests as long as each copy took.
#![allow(unsafe_code)]

use super::{Flags, graphics::Source};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{
        Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ,
            HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
        },
    },
    Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
    UI::WindowsAndMessaging::{GetWindowRect, IsHungAppWindow, IsIconic, PW_RENDERFULLCONTENT},
};

const MOST_FPS: u32 = 60;

/// A capture on a thread of its own; dropping it ends the thread.
pub(super) struct Capture {
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Captures `source` into `flags`' frames until it's gone or the capture is dropped. A picture
/// Windows won't give (the lock screen is up) is left out; the last one stays meanwhile.
pub(super) fn start(source: Source, mut flags: Flags) -> Result<Capture, &'static str> {
    if !source.exists() {
        return Err("the screen or window is gone");
    }
    let quit = Arc::new(AtomicBool::new(false));
    let thread_quit = quit.clone();
    let thread = std::thread::Builder::new()
        .name("obsidian-gdi-capture".into())
        .spawn(move || {
            let mut bitmap = None;
            let pause = flags.interval.max(Duration::from_secs(1) / MOST_FPS);
            while !thread_quit.load(Ordering::Acquire) && !flags.stop.load(Ordering::Acquire) {
                let began = Instant::now();
                if !source.exists() {
                    flags.stop.store(true, Ordering::Release);
                    return;
                }
                if flags.ready()
                    && let Some((left, top, width, height)) = take(source, &mut bitmap)
                    && let Some(bitmap) = &bitmap
                    && flags.due()
                {
                    flags.arrived.fetch_add(1, Ordering::Relaxed);
                    let stride = bitmap.size.0 as usize * 4;
                    let from = top as usize * stride + left as usize * 4;
                    // (The last row ends where the picture does, `deliver` wants whole ones.)
                    let whole = left == 0;
                    let delivered = if whole {
                        flags.deliver(&bitmap.pixels()[from..], stride, width, height)
                    } else {
                        let row = width as usize * 4;
                        let mut cropped = Vec::with_capacity(row * height as usize);
                        for line in bitmap.pixels()[from..].chunks(stride).take(height as usize) {
                            cropped.extend_from_slice(&line[..row]);
                        }
                        flags.deliver(&cropped, row, width, height)
                    };
                    if let Err(reason) = delivered {
                        log::warn!("Go Live: GDI's picture can't be shared ({reason})");
                        return;
                    }
                }
                std::thread::sleep(rest(pause, began.elapsed()));
            }
        })
        .map_err(|_| "no thread could be started")?;
    Ok(Capture { quit, thread: Some(thread) })
}

/// How long to wait after a picture that took `took`, with one due every `pause`.
fn rest(pause: Duration, took: Duration) -> Duration {
    pause.saturating_sub(took).max(took).clamp(Duration::from_millis(1), Duration::from_millis(100))
}

/// Memory GDI draws into, top row first, four bytes a pixel.
struct Bitmap {
    dc: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    bits: *const u8,
    size: (u32, u32),
}

impl Bitmap {
    fn new(width: u32, height: u32) -> Option<Self> {
        super::frame_bytes(width, height).ok()?;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: a device context and bitmap made here, kept together until Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let before = SelectObject(dc, bitmap.into());
            Some(Self { dc, bitmap, before, bits: bits.cast(), size: (width, height) })
        }
    }

    fn pixels(&self) -> &[u8] {
        // SAFETY: the bitmap's memory, `width * height * 4` bytes, lives as long as it; GDI has
        // finished drawing into it (`take` flushes).
        unsafe { std::slice::from_raw_parts(self.bits, self.size.0 as usize * self.size.1 as usize * 4) }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: made in `new`, released once.
        unsafe {
            SelectObject(self.dc, self.before);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Draws `source` into `bitmap` (made again when its size changes), and says which part of it
/// is the picture: left, top, width, height.
fn take(source: Source, bitmap: &mut Option<Bitmap>) -> Option<(u32, u32, u32, u32)> {
    let size = |rect: RECT| {
        let (w, h) = (u32::try_from(rect.right - rect.left).ok()?, u32::try_from(rect.bottom - rect.top).ok()?);
        (w > 0 && h > 0).then_some((w, h))
    };
    let fit = |bitmap: &mut Option<Bitmap>, (width, height): (u32, u32)| {
        if bitmap.as_ref().is_none_or(|bitmap| bitmap.size != (width, height)) {
            *bitmap = None;
            *bitmap = Bitmap::new(width, height);
        }
        bitmap.as_ref().map(|bitmap| bitmap.dc)
    };
    // SAFETY: GDI calls on the screen's or the window's own handles, which only fail once
    // they're stale, and on the bitmap's device context; the screen's is released.
    unsafe {
        match source {
            Source::Screen(monitor) => {
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                if !GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info).as_bool() {
                    return None;
                }
                let (width, height) = size(info.rcMonitor)?;
                let dc = fit(bitmap, (width, height))?;
                let desktop = GetDC(None);
                let copied = BitBlt(
                    dc,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    Some(desktop),
                    info.rcMonitor.left,
                    info.rcMonitor.top,
                    SRCCOPY | CAPTUREBLT,
                );
                ReleaseDC(None, desktop);
                let _ = GdiFlush();
                copied.ok().map(|()| (0, 0, width, height))
            }
            Source::Window(hwnd) => {
                let window = HWND(hwnd as *mut _);
                // (A window that doesn't answer would hold this thread up.)
                if IsIconic(window).as_bool() || IsHungAppWindow(window).as_bool() {
                    return None;
                }
                let mut outer = RECT::default();
                GetWindowRect(window, &mut outer).ok()?;
                let (width, height) = size(outer)?;
                let dc = fit(bitmap, (width, height))?;
                if !PrintWindow(window, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() {
                    return None;
                }
                let _ = GdiFlush();
                // Without the invisible border Windows gives a window to grab it by.
                let mut seen = RECT::default();
                let inner = DwmGetWindowAttribute(
                    window,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&raw mut seen).cast(),
                    size_of::<RECT>() as u32,
                )
                .ok()
                .and_then(|()| {
                    let (w, h) = size(seen)?;
                    let left = u32::try_from(seen.left - outer.left).ok()?;
                    let top = u32::try_from(seen.top - outer.top).ok()?;
                    (left + w <= width && top + h <= height).then_some((left, top, w, h))
                });
                Some(inner.unwrap_or((0, 0, width, height)))
            }
        }
    }
}
