//! Keeps the screens from turning off by themselves, and the computer from
//! going to sleep, while there is something to watch: a stream or a camera in
//! your call, as Discord's desktop app does it, and a video playing in a chat,
//! as a browser does it.

use crate::app::RustCord;

impl RustCord {
    /// Once a frame: whether there is something to watch.
    pub(crate) fn screens_on_tick(&mut self) {
        let call = self.voice.as_ref().filter(|v| v.connected).map(|v| v.channel);
        let live = |channel| {
            let there = self.store.voice.get(&channel).into_iter().flatten();
            let mut flags = there.map(|user| self.store.voice_flags_in(channel, *user));
            flags.any(|flags| flags.video || flags.streaming)
        };
        let video = self.video_player.as_ref().is_some_and(|v| v.state().playing);
        // (A test window out of sight shows nobody anything.)
        let hidden = crate::diagnostics::dev_var_os("RUSTCORD_DEV_WINDOW").is_some();
        let watching = (video || call.is_some_and(live)) && !hidden;
        if watching != self.screens_on.is_some() {
            self.screens_on = watching.then(ScreensOn::new);
        }
    }
}

/// The screens stay on as long as this lives.
pub struct ScreensOn {
    _hold: system::Hold,
}

impl ScreensOn {
    pub fn new() -> Self {
        log::info!("screens: kept on");
        Self { _hold: system::Hold::new() }
    }
}

impl Drop for ScreensOn {
    fn drop(&mut self) {
        log::info!("screens: may turn off again");
    }
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };

    /// Windows keeps this for the thread that asks: the window's, which lives
    /// as long as RustCord (and a pointer stays on its thread).
    pub struct Hold(std::marker::PhantomData<*const ()>);

    impl Hold {
        pub fn new() -> Self {
            // SAFETY: It only takes flags.
            let was = unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
            };
            if was == 0 {
                log::warn!("screens: Windows didn't take the request");
            }
            Self(std::marker::PhantomData)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            // SAFETY: As above.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::sync::mpsc::{channel, Sender};
    use zbus::blocking::Connection;

    const WHY: &str = "Watching a video";

    /// A thread of its own talks to the desktop. It lets go when this goes.
    pub struct Hold(#[allow(dead_code)] Sender<()>);

    impl Hold {
        pub fn new() -> Self {
            let (hold, held) = channel::<()>();
            let ask = move || {
                let Ok(bus) = Connection::session() else {
                    return log::info!("screens: no session bus to ask");
                };
                let Some((service, path, cookie)) = inhibit(&bus) else {
                    return log::info!("screens: this desktop takes no such request");
                };
                // (Nothing is ever sent: it ends when the other end goes.)
                let _ = held.recv();
                let undo = if service == GNOME { "Uninhibit" } else { "UnInhibit" };
                let _ = bus.call_method(Some(service), path, Some(service), undo, &cookie);
            };
            if let Err(e) = std::thread::Builder::new().name("screens on".into()).spawn(ask) {
                log::warn!("screens: {e}");
            }
            Self(hold)
        }
    }

    const GNOME: &str = "org.gnome.SessionManager";
    const SAVER: &str = "org.freedesktop.ScreenSaver";

    /// Asks the desktop: who took it, where, and its number for it.
    fn inhibit(bus: &Connection) -> Option<(&'static str, &'static str, u32)> {
        for path in ["/org/freedesktop/ScreenSaver", "/ScreenSaver"] {
            let asked = ("RustCord", WHY);
            if let Ok(reply) = bus.call_method(Some(SAVER), path, Some(SAVER), "Inhibit", &asked) {
                return Some((SAVER, path, reply.body().deserialize().ok()?));
            }
        }
        // (No window named; 8: the session counts as in use.)
        let (path, asked) = ("/org/gnome/SessionManager", ("RustCord", 0u32, WHY, 8u32));
        let reply = bus.call_method(Some(GNOME), path, Some(GNOME), "Inhibit", &asked).ok()?;
        Some((GNOME, path, reply.body().deserialize().ok()?))
    }
}

#[cfg(target_os = "macos")]
mod system {
    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{ns_string, NSActivityOptions, NSProcessInfo};

    pub struct Hold(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    impl Hold {
        pub fn new() -> Self {
            let options = NSActivityOptions::IdleDisplaySleepDisabled
                | NSActivityOptions::IdleSystemSleepDisabled;
            let why = ns_string!("Watching a video");
            Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, why))
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            // SAFETY: The activity that began in `new`.
            unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
        }
    }
}
