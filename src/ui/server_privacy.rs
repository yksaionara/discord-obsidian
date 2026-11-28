//! A Discord server's Privacy Settings over the window; see the core's
//! `application/server_privacy.rs`.

use super::*;

impl Adapter {
    /// The dialog's switches, while it shows.
    pub(super) fn show_server_privacy(&self, window: &ObsidianWindow) {
        let dialog = self.app.state.server_privacy.as_ref();
        window.set_privacy_open(dialog.is_some());
        let Some(dialog) = dialog else {
            return;
        };
        window.set_privacy_name(dialog.name.as_str().into());
        window.set_privacy_error(dialog.error.clone().unwrap_or_default().into());
        window.set_privacy_loaded(dialog.privacy.is_some());
        if let Some(privacy) = dialog.privacy {
            window.set_privacy_direct_messages(privacy.direct_messages);
            window.set_privacy_message_requests(privacy.message_requests);
            window.set_privacy_activity(privacy.activity);
            window.set_privacy_joining(privacy.joining);
        }
    }
}

pub(super) fn bind(window: &ObsidianWindow, adapter: &Rc<RefCell<Adapter>>) {
    let state = adapter.clone();
    let weak = window.as_weak();
    window.on_privacy_toggled(move |switch, on| {
        if let Some(window) = weak.upgrade() {
            let switch = u8::try_from(switch).unwrap_or(u8::MAX);
            state
                .borrow_mut()
                .action(&window, Action::SetServerPrivacy(switch, on));
        }
    });
    let state = adapter.clone();
    let weak = window.as_weak();
    window.on_close_privacy(move || {
        if let Some(window) = weak.upgrade() {
            state
                .borrow_mut()
                .action(&window, Action::CloseServerPrivacy);
        }
    });
}
