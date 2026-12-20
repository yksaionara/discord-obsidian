//! Windows: the media sessions behind the volume pop-up. Every player that
//! uses Windows' media controls (Chrome, Edge, Firefox, Spotify…) has one,
//! with its title, artist, album, cover, state and timeline. Windows says
//! when any of it changes, so nothing is read in between.

use crate::{Cover, Notify, Player};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{Interface, RuntimeType};
use windows::Foundation::{AsyncOperationCompletedHandler, EventRegistrationToken, IAsyncOperation, TypedEventHandler};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};

enum Msg {
    /// Something about a session changed.
    Changed,
    /// Sessions came or went.
    Sessions,
    Stop,
}

pub(crate) struct Watcher {
    tx: Sender<Msg>,
}

impl Watcher {
    pub(crate) fn start(notify: Arc<Notify>) -> Option<Watcher> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let events = tx.clone();
        std::thread::Builder::new().name("now playing".into()).spawn(move || run(&rx, &events, &notify, ready_tx)).ok()?;
        ready_rx.recv().ok()?.then_some(Watcher { tx })
    }

    pub(crate) fn cover(&self, player: &str) -> Option<Cover> {
        use windows::Storage::Streams::DataReader;
        let manager = wait(Manager::RequestAsync())?;
        let list = manager.GetSessions().ok()?;
        let session = (0..list.Size().ok()?).filter_map(|i| list.GetAt(i).ok()).find(|s| s.SourceAppUserModelId().is_ok_and(|id| id == player))?;
        let stream = wait(wait(session.TryGetMediaPropertiesAsync())?.Thumbnail().ok()?.OpenReadAsync())?;
        let size = usize::try_from(stream.Size().ok()?).ok()?;
        if size == 0 || size > crate::MAX_COVER {
            return None;
        }
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
        wait(reader.LoadAsync(size as u32).and_then(|op| op.cast::<IAsyncOperation<u32>>()))?;
        let mut bytes = vec![0u8; size];
        reader.ReadBytes(&mut bytes).ok()?;
        Some(Cover::Bytes(bytes))
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

/// What a Windows call gives, waited for at most two seconds: a player that
/// stopped answering mustn't hold the watcher (its call is cancelled).
fn wait<T: RuntimeType + 'static>(op: windows::core::Result<IAsyncOperation<T>>) -> Option<T> {
    let op = op.ok()?;
    let (done, finished) = mpsc::sync_channel(1);
    op.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
        let _ = done.try_send(());
        Ok(())
    }))
    .ok()?;
    if finished.recv_timeout(Duration::from_secs(2)).is_err() {
        log::debug!("now playing: a media session didn't answer");
        let _ = op.Cancel();
        return None;
    }
    op.GetResults().ok()
}

/// A session listened to, and how to stop.
struct Listening {
    session: Session,
    tokens: [EventRegistrationToken; 3],
}

fn run(rx: &Receiver<Msg>, events: &Sender<Msg>, notify: &Notify, ready: SyncSender<bool>) {
    let Some(manager) = wait(Manager::RequestAsync()) else {
        log::info!("now playing: Windows' media sessions aren't there");
        let _ = ready.send(false);
        return;
    };
    let tx = events.clone();
    let Ok(sessions_token) = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        let _ = tx.send(Msg::Sessions);
        Ok(())
    })) else {
        let _ = ready.send(false);
        return;
    };
    let _ = ready.send(true);
    let mut listening = listen(&manager, events);
    loop {
        notify.set(read(&manager));
        let Ok(first) = rx.recv() else { break };
        let (mut stop, mut sessions) = (matches!(first, Msg::Stop), matches!(first, Msg::Sessions));
        // A new track changes its title, cover, state and timeline one after
        // another: one read after they've come.
        if !stop {
            std::thread::sleep(Duration::from_millis(150));
            for m in rx.try_iter() {
                match m {
                    Msg::Stop => stop = true,
                    Msg::Sessions => sessions = true,
                    Msg::Changed => {}
                }
            }
        }
        if stop {
            break;
        }
        if sessions {
            unlisten(&mut listening);
            listening = listen(&manager, events);
        }
    }
    unlisten(&mut listening);
    let _ = manager.RemoveSessionsChanged(sessions_token);
}

/// Listen to each session's changes.
fn listen(manager: &Manager, events: &Sender<Msg>) -> Vec<Listening> {
    let Ok(list) = manager.GetSessions() else { return Vec::new() };
    let mut out = Vec::new();
    for session in (0..list.Size().unwrap_or(0)).filter_map(|i| list.GetAt(i).ok()) {
        let (a, b, c) = (events.clone(), events.clone(), events.clone());
        let media = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = a.send(Msg::Changed);
            Ok(())
        }));
        let playback = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = b.send(Msg::Changed);
            Ok(())
        }));
        let timeline = session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = c.send(Msg::Changed);
            Ok(())
        }));
        match (media, playback, timeline) {
            (Ok(a), Ok(b), Ok(c)) => out.push(Listening { session, tokens: [a, b, c] }),
            (a, b, c) => {
                // Half listened to: undo the half.
                if let Ok(t) = a {
                    let _ = session.RemoveMediaPropertiesChanged(t);
                }
                if let Ok(t) = b {
                    let _ = session.RemovePlaybackInfoChanged(t);
                }
                if let Ok(t) = c {
                    let _ = session.RemoveTimelinePropertiesChanged(t);
                }
            }
        }
    }
    out
}

fn unlisten(listening: &mut Vec<Listening>) {
    for l in listening.drain(..) {
        let [a, b, c] = l.tokens;
        let _ = l.session.RemoveMediaPropertiesChanged(a);
        let _ = l.session.RemovePlaybackInfoChanged(b);
        let _ = l.session.RemoveTimelinePropertiesChanged(c);
    }
}

/// Every session as it is now.
fn read(manager: &Manager) -> Vec<Player> {
    // 100 ns ticks: Windows' times count from 1601, Unix's from 1970.
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let Ok(list) = manager.GetSessions() else { return Vec::new() };
    let mut out = Vec::new();
    for session in (0..list.Size().unwrap_or(0)).filter_map(|i| list.GetAt(i).ok()) {
        let Some(props) = wait(session.TryGetMediaPropertiesAsync()) else { continue };
        let id = session.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default();
        let playing = session.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).is_ok_and(|s| s == Status::Playing);
        let (mut position_ms, mut duration_ms, mut at_ms) = (None, None, crate::now_ms());
        if let Ok(t) = session.GetTimelineProperties() {
            let (end, at, updated) = (t.EndTime().map_or(0, |d| d.Duration), t.Position().map_or(0, |d| d.Duration), t.LastUpdatedTime().map_or(0, |d| d.UniversalTime));
            if end > 0 {
                position_ms = Some((at.max(0) / 10_000) as u64);
                duration_ms = Some((end / 10_000) as u64);
                if updated > UNIX_EPOCH_TICKS {
                    at_ms = ((updated - UNIX_EPOCH_TICKS) / 10_000) as u64;
                }
            }
        }
        out.push(Player {
            browser: crate::is_browser(&id),
            id,
            title: props.Title().map(|s| s.to_string()).unwrap_or_default(),
            artist: props.Artist().map(|s| s.to_string()).unwrap_or_default(),
            album: props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default(),
            playing,
            position_ms,
            duration_ms,
            at_ms,
            url: None,
        });
    }
    out
}

/// The titles of the visible top-level windows.
pub(crate) fn window_titles() -> Vec<String> {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible};
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        // SAFETY: `out` is the Vec `window_titles` lent EnumWindows, alive for the call.
        let out = unsafe { &mut *(out as *mut Vec<String>) };
        // SAFETY: plain reads of a window EnumWindows handed over.
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 || len > 1024 {
                return 1;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if n > 0 {
                out.push(String::from_utf16_lossy(&buf[..n as usize]));
            }
        }
        1
    }
    let mut out: Vec<String> = Vec::new();
    // SAFETY: `each` only uses `out` during the call.
    unsafe { EnumWindows(Some(each), &mut out as *mut Vec<String> as LPARAM) };
    out
}
