//! Discord's "Wait! Are you human?": the window with a captcha Discord wants
//! solved before it takes a request, whichever request that is. Solved, the
//! request goes out again with the answer.

use super::button::Button;
use super::lock_window::Risky;
use crate::app::RustCord;
use crate::backend::{ApiRequest, Command, Event};
use crate::captcha_view::{CaptchaView, Challenge};
use crate::features::AddServerRequest;
use crate::i18n::tr;
use crate::style::{bold_font, overlay, rgba};
use discord::http::FriendRequest;
use discord::model::{CaptchaAnswer, Id, OutgoingMessage};
use eframe::egui::{
    self, pos2, vec2, Align2, Area, Color32, CursorIcon, FontId, Key, Order, Rect, Sense, Stroke,
};
use std::time::Duration;

const SIZE: egui::Vec2 = vec2(440.0, 620.0);
const EDGE: f32 = 16.0;

/// What Discord wants a captcha for.
pub enum Challenged {
    Message(Box<OutgoingMessage>),
    /// A friend request to this person. It goes out the same way again.
    Friend(Id, FriendRequest),
    /// A friend request by username (Add Friend), and the note with it.
    FriendNamed(String, Option<String>),
    /// Creating or joining a server.
    Server(AddServerRequest),
    /// Anything else: a wave, your profile, …
    Request(Box<ApiRequest>),
}

impl Challenged {
    /// Where on discord.com to do it instead, if it is something Discord has
    /// locked accounts right after (#643, #679): a friend request or a join.
    fn elsewhere(&self) -> Option<String> {
        match self {
            Self::Friend(user, _) => Some(format!("https://discord.com/users/{user}")),
            Self::FriendNamed(..) => Some("https://discord.com/channels/@me".into()),
            Self::Server(AddServerRequest::Join { code: invite, .. })
            | Self::Server(AddServerRequest::Accept { key: invite, .. }) => {
                discord::http::invite_code(invite)
                    .map(|code| format!("https://discord.com/invite/{code}"))
            }
            Self::Server(_) | Self::Message(_) | Self::Request(_) => None,
        }
    }

    /// For the log.
    fn name(&self) -> String {
        match self {
            Self::Message(msg) => format!("a message to {}", msg.channel_id),
            Self::Friend(user, _) => format!("a friend request to {user}"),
            Self::FriendNamed(..) => "a friend request by username".into(),
            Self::Server(_) => "adding a server".into(),
            Self::Request(request) => request.tag.clone(),
        }
    }
}

/// The captcha on screen, and what it is for.
pub struct CaptchaPrompt {
    pub wanted: Challenged,
    challenge: Challenge,
    /// The service's widget, once the window has a place for it.
    pub view: Option<CaptchaView>,
    error: Option<String>,
}

/// What the window came to in this frame.
struct Shown {
    /// Where the widget goes (none beside an error).
    widget: Option<Rect>,
    cancel: bool,
}

impl RustCord {
    /// Discord wants a captcha first. One at a time: one that is still open
    /// makes room for the new one.
    pub(crate) fn ask_captcha(&mut self, wanted: Challenged, challenge: Challenge) {
        log::info!("captcha: Discord wants one for {}", wanted.name());
        let prompt = CaptchaPrompt { wanted, challenge, view: None, error: None };
        if let Some(old) = self.captcha.replace(prompt) {
            self.captcha_given_up(old.wanted);
        }
    }

    /// Without the captcha it doesn't happen: whatever waits for it is told.
    fn captcha_given_up(&mut self, wanted: Challenged) {
        match wanted {
            Challenged::Message(msg) => self.send_failed(msg.channel_id, &msg.nonce, msg.uploads),
            Challenged::Friend(..) | Challenged::FriendNamed(..) => {}
            Challenged::Server(request) => {
                if let AddServerRequest::Accept { key, .. } = &request {
                    self.invites.joining.remove(key);
                }
                if let Some(add) = self.add_server.as_mut() {
                    add.busy = false;
                }
            }
            Challenged::Request(request) => {
                let error = tr("Discord wanted a captcha").to_string();
                self.handle_event(Event::Api { tag: request.tag, result: Err(error) });
            }
        }
    }

    /// Solved: the same request again, with the answer.
    fn captcha_solved(&mut self, wanted: Challenged, answer: CaptchaAnswer) {
        match wanted {
            Challenged::Message(mut msg) => {
                msg.captcha = Some(answer);
                self.backend.send(Command::Send(*msg));
            }
            Challenged::Friend(user, request) => {
                self.did_risky(Risky::FriendRequest);
                self.relationship_busy.insert(user);
                self.show_relationship(user, true);
                self.backend.send(Command::AddFriendSolved { user, captcha: answer, request });
            }
            Challenged::FriendNamed(name, note) => {
                self.did_risky(Risky::FriendRequest);
                let captcha = Some(answer);
                self.backend.send(Command::SendFriendRequest { name, note, captcha });
            }
            Challenged::Server(request) => {
                if !matches!(request, AddServerRequest::Create(_)) {
                    self.did_risky(Risky::Join);
                }
                self.backend.send(Command::AddServer { request, captcha: Some(answer) });
            }
            Challenged::Request(mut request) => {
                if self.renew_role_change(&mut request) {
                    self.backend.send(Command::ApiSolved { request, captcha: answer });
                } else {
                    self.captcha_given_up(Challenged::Request(request));
                }
            }
        }
    }

    /// The window, if there is a captcha to solve.
    pub(crate) fn captcha_ui(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.captcha.is_none() {
            return;
        }
        let shown = self.captcha_window(ctx);
        let Some(prompt) = self.captcha.as_mut() else { return };
        if shown.cancel {
            // (An answer that comes just now is not used.)
            log::info!("captcha: cancelled");
            if let Some(prompt) = self.captcha.take() {
                self.captcha_given_up(prompt.wanted);
            }
            return;
        }
        let Some(rect) = shown.widget else { return };
        // The widget lives in a webview that doesn't wake egui: look for its answer.
        ctx.request_repaint_after(Duration::from_millis(200));
        let scale = ctx.pixels_per_point();
        let Some(view) = &prompt.view else {
            match CaptchaView::open(frame, &prompt.challenge, rect, scale) {
                Ok(view) => prompt.view = Some(view),
                Err(e) => {
                    log::warn!("captcha: {e}");
                    prompt.error = Some(e);
                }
            }
            return;
        };
        view.set_bounds(rect, scale);
        let key = match view.answer() {
            None => return,
            Some(Ok(key)) => key,
            Some(Err(e)) => {
                log::warn!("captcha: {e}");
                view.hide();
                prompt.error = Some(format!("{e}."));
                return;
            }
        };
        view.hide();
        log::info!("captcha: solved ({} characters); sending the request again", key.len());
        let Some(prompt) = self.captcha.take() else { return };
        if matches!(
            crate::diagnostics::dev_var("RUSTCORD_DEV_VIEW").as_deref(),
            Ok("captcha" | "captcha-turnstile")
        ) {
            return self.toast(tr("Captcha solved (test)."), false);
        }
        let Challenge { rqtoken, session_id, .. } = prompt.challenge;
        self.captcha_solved(prompt.wanted, CaptchaAnswer { key, rqtoken, session_id });
    }

    fn captcha_window(&self, ctx: &egui::Context) -> Shown {
        let t = &self.theme;
        let screen = ctx.screen_rect();
        let mut cancel = ctx.input(|i| i.key_pressed(Key::Escape));
        let error = self.captcha.as_ref().and_then(|c| c.error.as_deref());
        let elsewhere = self.captcha.as_ref().and_then(|c| c.wanted.elsewhere());
        let area = Area::new(egui::Id::new("captcha_dim")).order(Order::Foreground);
        let widget = area.fixed_pos(screen.min).show(ctx, |ui| {
            let (all, _) = ui.allocate_exact_size(screen.size(), Sense::click());
            let p = ui.painter().clone();
            p.rect_filled(all, 0.0, Color32::from_black_alpha(170));
            let size = vec2(SIZE.x, SIZE.y.min(screen.height() - 40.0));
            let window = Rect::from_center_size(screen.center(), size);
            p.rect_filled(window, 12.0, t.bg_floating);
            p.rect_stroke(window, 12.0, Stroke::new(1.0_f32, t.border_subtle));
            let line = |y: f32, text: &str, font: FontId, color: Color32| {
                p.text(window.center_top() + vec2(0.0, y), Align2::CENTER_CENTER, text, font, color);
            };
            line(34.0, tr("Wait! Are you human?"), bold_font(22.0), t.header_primary);
            let why = tr("Please confirm you're not a robot.");
            line(62.0, why, FontId::proportional(14.0), t.text_muted);
            let mut top = window.top() + 84.0;
            // (A low window keeps its room for the captcha: the button alone has to do.)
            if elsewhere.is_some() && size.y >= 560.0 {
                let text = tr("Discord has signed accounts out right after this step in Discord Obsidian. Doing it in Discord's own app is safer.").to_string();
                let font = FontId::proportional(14.0);
                let note = p.layout(text, font, t.text_normal, size.x - 56.0);
                let around = Rect::from_min_size(
                    pos2(window.left() + EDGE, top),
                    vec2(size.x - 2.0 * EDGE, note.size().y + 16.0),
                );
                p.rect_filled(around, 8.0, rgba(253, 184, 51, 40));
                p.galley(around.min + vec2(12.0, 8.0), note, t.text_normal);
                top = around.bottom() + 12.0;
            }
            let room = Rect::from_min_max(
                pos2(window.left() + EDGE, top),
                window.max - vec2(EDGE, 60.0),
            );
            p.rect_filled(room, 8.0, Color32::from_rgb(0x2b, 0x2d, 0x31));
            if let Some(e) = error {
                let font = FontId::proportional(14.0);
                p.text(room.center(), Align2::CENTER_CENTER, tr(e), font, t.danger);
            }
            let button = Rect::from_min_size(
                window.max - vec2(EDGE + 96.0, 48.0),
                vec2(96.0, 36.0),
            );
            let r = ui
                .interact(button, egui::Id::new("captcha_cancel"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            p.rect_filled(button, 8.0, overlay(if r.hovered() { 0.24 } else { 0.16 }));
            let (font, center) = (bold_font(14.0), button.center());
            p.text(center, Align2::CENTER_CENTER, tr("Cancel"), font, t.header_primary);
            cancel |= r.clicked();
            if let Some(url) = &elsewhere {
                let open = Button::primary("Open on discord.com");
                let at = pos2(window.left() + EDGE, button.top());
                let rect = Rect::from_min_size(at, vec2(open.measure(ui), 36.0));
                if open.show_at(ui, t, rect, egui::Id::new("captcha_elsewhere")).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                    cancel = true;
                }
            }
            error.is_none().then_some(room)
        });
        Shown { widget: widget.inner, cancel }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_and_friend_requests_offer_discords_own_page() {
        let friend = Challenged::Friend(Id(7), FriendRequest::default());
        assert_eq!(friend.elsewhere().as_deref(), Some("https://discord.com/users/7"));
        let message = Challenged::Message(Box::default());
        assert_eq!(message.elsewhere(), None);
        let wave = ApiRequest {
            tag: "greet:1".into(),
            method: reqwest::Method::POST,
            path: "/channels/1/greet".into(),
            body: None,
            context: None,
        };
        assert_eq!(Challenged::Request(Box::new(wave)).elsewhere(), None);
    }
}
