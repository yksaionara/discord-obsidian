//! Keeps a shared window's share going when the application replaces the window: many games
//! close theirs and open another on the way in and out of fullscreen (#578).
use super::{cloaked, window_id};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows_capture::window::Window;

/// How often the shared window is looked at (its title may change while it is shared).
const LOOK: Duration = Duration::from_secs(2);

/// What tells one application window from another.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    id: u64,
    process: u32,
    class: String,
    title: String,
}

/// The shared window as last seen, and the application's other windows there were then
/// (`None`: Windows has not listed them yet, so none can be told to be new).
pub(crate) struct Followed {
    window: Seen,
    others: Option<Vec<u64>>,
    looked: Instant,
}

impl Followed {
    pub(crate) fn new(id: u64) -> Option<Self> {
        let window = look(&Window::from_raw_hwnd(usize::try_from(id).ok()? as *mut _))?;
        let others = others(&window);
        Some(Self {
            window,
            others,
            looked: Instant::now(),
        })
    }

    /// Looks at the window again, now and then.
    pub(crate) fn tick(&mut self) {
        if self.looked.elapsed() < LOOK {
            return;
        }
        self.looked = Instant::now();
        let handle = Window::from_raw_hwnd(self.window.id as usize as *mut _);
        if let Some(now) = look(&handle).filter(|now| now.process == self.window.process) {
            // (The last list stands when Windows doesn't give one now.)
            self.others = others(&now).or(self.others.take());
            self.window = now;
        }
    }

    /// The window its application has just opened in its place, now that it is gone.
    pub(crate) fn successor(&self) -> Option<u64> {
        let seen: Vec<Seen> = Window::enumerate()
            .ok()?
            .iter()
            .filter(|window| !cloaked(window))
            .filter_map(look)
            .collect();
        successor(&self.window, self.others.as_deref(), &seen)
    }
}

/// The same window, or one that takes its place: of the same process, class and title, and
/// not there the last time anyone looked. A window that was already open (another document
/// of the same application) is never shared by itself, and neither is one of several, or
/// any without `others`: then only the same window is.
fn successor(shared: &Seen, others: Option<&[u64]>, now: &[Seen]) -> Option<u64> {
    let same = |seen: &&Seen| seen.process == shared.process && seen.class == shared.class;
    if now.iter().filter(same).any(|seen| seen.id == shared.id) {
        return Some(shared.id);
    }
    let others = others?;
    let mut new = now
        .iter()
        .filter(same)
        .filter(|seen| seen.title == shared.title && !others.contains(&seen.id));
    new.next().filter(|_| new.next().is_none()).map(|seen| seen.id)
}

/// The windows of the same application besides this one.
fn others(shared: &Seen) -> Option<Vec<u64>> {
    let windows = Window::enumerate().ok()?;
    let others = windows
        .iter()
        .filter(|window| process(window) == shared.process)
        .map(window_id)
        .filter(|id| *id != shared.id);
    Some(others.collect())
}

fn look(window: &Window) -> Option<Seen> {
    let process = process(window);
    (process != 0).then(|| Seen {
        id: window_id(window),
        process,
        class: class(window),
        title: window.title().unwrap_or_default(),
    })
}

#[allow(unsafe_code)]
fn process(window: &Window) -> u32 {
    let mut process = 0_u32;
    // SAFETY: the pointer is valid for the call; a window that is gone leaves 0.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
            HWND(window.as_raw_hwnd()),
            Some(&mut process),
        )
    };
    process
}

#[allow(unsafe_code)]
fn class(window: &Window) -> String {
    let mut name = [0_u16; 256];
    // SAFETY: the buffer's length goes with it; a window that is gone returns 0.
    let length = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetClassNameW(
            HWND(window.as_raw_hwnd()),
            &mut name,
        )
    };
    String::from_utf16_lossy(&name[..usize::try_from(length).unwrap_or(0)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: u64, process: u32, title: &str) -> Seen {
        Seen {
            id,
            process,
            class: "Game".into(),
            title: title.into(),
        }
    }

    #[test]
    fn a_game_s_new_fullscreen_window_takes_over() {
        let shared = seen(1, 7, "Some Game");
        // Still there (its capture failed): the same window again.
        assert_eq!(successor(&shared, Some(&[]), &[seen(2, 7, "Some Game"), shared.clone()]), Some(1));
        // Replaced by a new one.
        assert_eq!(successor(&shared, Some(&[]), &[seen(9, 8, "Some Game"), seen(2, 7, "Some Game")]), Some(2));
    }

    #[test]
    fn no_other_window_is_shared_instead() {
        let shared = seen(1, 7, "Document");
        // Another window of the application that was already open, one with another title
        // or class, another application's, or two that could be it.
        assert_eq!(successor(&shared, Some(&[2]), &[seen(2, 7, "Document")]), None);
        assert_eq!(successor(&shared, Some(&[]), &[seen(2, 7, "Private")]), None);
        assert_eq!(successor(&shared, Some(&[]), &[Seen { class: "Dialog".into(), ..seen(2, 7, "Document") }]), None);
        assert_eq!(successor(&shared, Some(&[]), &[seen(2, 8, "Document")]), None);
        assert_eq!(successor(&shared, Some(&[]), &[seen(2, 7, "Document"), seen(3, 7, "Document")]), None);
        assert_eq!(successor(&shared, Some(&[]), &[]), None);
        // Not a game, or the windows there were are not known: only the same window.
        assert_eq!(successor(&shared, None, &[seen(2, 7, "Document")]), None);
        assert_eq!(successor(&shared, None, &[seen(2, 7, "Document"), shared.clone()]), Some(1));
    }
}
