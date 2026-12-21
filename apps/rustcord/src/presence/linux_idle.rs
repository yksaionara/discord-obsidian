use super::{nudge, Duration, Relaxed, ACTIVE};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use wayland_client::{
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_registry, wl_seat::WlSeat},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{Event, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use zbus::blocking;

pub(super) static WAYLAND_ACTIVE: super::AtomicBool = super::AtomicBool::new(false);

// Keep call activity and local input even when a desktop reports an older time.
fn record(idle_ms: u64) {
    let last = crate::app::now_ms().saturating_sub(idle_ms);
    if ACTIVE.fetch_max(last, Relaxed) < last && idle_ms < 5000 {
        nudge();
    }
}

pub(super) fn watch() {
    let display = crate::linux::wayland_display();
    let wayland =
        display.is_some() || std::env::var_os("XDG_SESSION_TYPE").is_some_and(|s| s == "wayland");
    if let Some(display) = display {
        monitor_wayland(PathBuf::from(display));
    }
    // XWayland only sees X clients. Its idle time cannot describe the session.
    let mut bus = None;
    loop {
        if bus.is_none() {
            bus = blocking::connection::Builder::session()
                .ok()
                .and_then(|b| b.method_timeout(Duration::from_secs(1)).build().ok());
        }
        if let Some(ms) = bus.as_ref().and_then(session_idle_ms) {
            record(ms);
        } else {
            bus = None;
            if !wayland {
                if let Some(ms) = x11_idle_ms() {
                    record(ms);
                }
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn session_idle_ms(bus: &blocking::Connection) -> Option<u64> {
    let mutter = "org.gnome.Mutter.IdleMonitor";
    if let Ok(reply) = bus.call_method(
        Some(mutter),
        "/org/gnome/Mutter/IdleMonitor/Core",
        Some(mutter),
        "GetIdletime",
        &(),
    ) {
        if let Ok(ms) = reply.body().deserialize::<u64>() {
            return Some(ms);
        }
    }
    // KDE forwards KIdleTime's milliseconds (uint32). The legacy method
    // has no unit tag, so a small value alone cannot identify seconds.
    let saver = "org.freedesktop.ScreenSaver";
    for path in ["/org/freedesktop/ScreenSaver", "/ScreenSaver"] {
        if let Ok(reply) =
            bus.call_method(Some(saver), path, Some(saver), "GetSessionIdleTime", &())
        {
            if let Ok(ms) = reply.body().deserialize::<u32>() {
                return Some(u64::from(ms));
            }
        }
    }
    None
}

fn x11_idle_ms() -> Option<u64> {
    use x11rb::{connection::Connection, protocol::screensaver::ConnectionExt};
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let reply = conn.screensaver_query_info(root).ok()?.reply().ok()?;
    Some(u64::from(reply.ms_since_user_input))
}

// Plasma rejects GetSessionIdleTime on Wayland. Ask the compositor directly
// using the display saved before RustCord selected X11 for its window.
fn monitor_wayland(mut path: PathBuf) -> Option<()> {
    if path.is_relative() {
        path = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(path);
    }
    let conn = Connection::from_socket(UnixStream::connect(path).ok()?).ok()?;
    let (globals, mut queue) = registry_queue_init::<Monitor>(&conn).ok()?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).ok()?;
    let notifier: ExtIdleNotifierV1 = globals.bind(&qh, 1..=2, ()).ok()?;
    let _notification = if notifier.version() >= 2 {
        notifier.get_input_idle_notification(5000, &seat, &qh, ())
    } else {
        notifier.get_idle_notification(5000, &seat, &qh, ())
    };
    WAYLAND_ACTIVE.store(true, Relaxed);
    while queue.blocking_dispatch(&mut Monitor).is_ok() {}
    WAYLAND_ACTIVE.store(false, Relaxed);
    None
}

struct Monitor;

delegate_noop!(Monitor: ignore WlSeat);
delegate_noop!(Monitor: ignore ExtIdleNotifierV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Monitor {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for Monitor {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotificationV1,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            Event::Idled => {
                record(5000);
                WAYLAND_ACTIVE.store(false, Relaxed);
            }
            Event::Resumed => {
                WAYLAND_ACTIVE.store(true, Relaxed);
                record(0);
            }
            _ => {}
        }
    }
}
