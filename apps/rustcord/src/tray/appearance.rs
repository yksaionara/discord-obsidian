use crate::backend::Emitter;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zbus::export::futures_core::Stream;
use zbus::zvariant::OwnedValue;

const APPEARANCE: &str = "org.freedesktop.appearance";
static LIGHT: AtomicBool = AtomicBool::new(false);
static CONTRAST: AtomicBool = AtomicBool::new(false);
static REDUCED: AtomicBool = AtomicBool::new(false);

pub fn system_light_theme() -> bool {
    LIGHT.load(Ordering::Relaxed)
}
pub fn system_high_contrast() -> bool {
    CONTRAST.load(Ordering::Relaxed)
}
pub fn system_animations() -> bool {
    !REDUCED.load(Ordering::Relaxed)
}

fn preference(key: &str, value: u32) -> Option<(&'static AtomicBool, bool)> {
    match key {
        "color-scheme" => Some((&LIGHT, value == 2)),
        "contrast" => Some((&CONTRAST, value == 1)),
        "reduced-motion" => Some((&REDUCED, value == 1)),
        _ => None,
    }
}

fn update(em: &Emitter, key: &str, value: OwnedValue) {
    let Some((slot, on)) = u32::try_from(value).ok().and_then(|v| preference(key, v)) else {
        return;
    };
    if slot.swap(on, Ordering::Relaxed) != on {
        if let Some(ctx) = em.ctx() {
            ctx.request_repaint();
        }
    }
}

pub async fn watch_appearance(em: Emitter) {
    for delay in [0, 1, 3, 10, 30, 60] {
        if delay != 0 {
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
        let _ = listen(&em).await;
    }
}

async fn listen(em: &Emitter) -> zbus::Result<()> {
    let bus = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &bus,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )
    .await?;
    // Subscribe before reading so a change during startup isn't lost.
    let mut changes = proxy
        .receive_signal_with_args("SettingChanged", &[(0, APPEARANCE)])
        .await?;
    type Settings =
        std::collections::HashMap<String, std::collections::HashMap<String, OwnedValue>>;
    let settings: Settings = proxy.call("ReadAll", &(&[APPEARANCE][..],)).await?;
    if let Some(values) = settings.into_iter().find(|(name, _)| name == APPEARANCE) {
        for (key, value) in values.1 {
            update(em, &key, value);
        }
    }
    while let Some(msg) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut changes).poll_next(cx)).await
    {
        if let Ok((APPEARANCE, key, value)) = msg.body().deserialize::<(&str, &str, OwnedValue)>() {
            update(em, key, value);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portal_preferences() {
        assert!(preference("color-scheme", 2).unwrap().1);
        assert!(!preference("color-scheme", 1).unwrap().1);
        for key in ["contrast", "reduced-motion"] {
            assert!(preference(key, 1).unwrap().1);
            assert!(!preference(key, 0).unwrap().1);
        }
        assert!(preference("accent-color", 1).is_none());
    }
}
