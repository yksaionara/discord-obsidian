//! The client half of Rencord's FakeMessage plugin: the chat bar buttons,
//! the creation dialog, `/fakemessage` / `/fakecall` typed in the box, and
//! the full-screen incoming-call screen. The fakes themselves and their
//! persistence live in `rencord::plugins::fake_message`.

use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{bold_font, icon, icon_font, medium};
use crate::ui::button::{Alert, Button, Size};
use discord::model::{Id, User};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Key, RichText, Sense, Stroke, TextEdit, Ui,
};
use rencord::plugins::fake_message as fake;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FakeMode {
    Message,
    Call,
    Incoming,
}

/// The open FakeMessage dialog.
pub struct FakeModal {
    pub channel: Id,
    pub mode: FakeMode,
    pub user: Option<User>,
    pub query: String,
    pub content: String,
    pub duration: String,
    pub missed: bool,
    pub minutes_ago: String,
    pub focus_query: bool,
}

impl FakeModal {
    pub fn new(channel: Id, user: Option<User>, mode: FakeMode) -> Self {
        Self {
            channel,
            mode,
            focus_query: user.is_none(),
            user,
            query: String::new(),
            content: String::new(),
            duration: "5:00".into(),
            missed: false,
            minutes_ago: "0".into(),
        }
    }
}

/// A purely visual incoming-call screen.
pub struct FakeIncoming {
    pub user: User,
    pub started: f64,
    pub connected_at: Option<f64>,
}

fn minutes_of(text: &str) -> i64 {
    text.trim().parse::<i64>().unwrap_or(0).max(0).min(9999)
}

/// Keep only the digits of a "minutes ago" field, at most four.
fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).take(4).collect()
}

/// "mm:ss" for a fake call timer.
fn call_clock(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

impl RustCord {
    /// Open the fake message / fake call / incoming call dialog.
    pub(crate) fn open_fake_modal(&mut self, channel: Id, user: Option<User>, mode: FakeMode) {
        if self.rencord.enabled(fake::ID).is_none() {
            return;
        }
        self.fake_modal = Some(FakeModal::new(channel, user, mode));
    }

    fn inject_fake_message(
        &mut self,
        channel: Id,
        user: &User,
        content: &str,
        minutes_ago: i64,
    ) -> Result<(), String> {
        let plugin = self
            .rencord
            .plugin_mut::<fake::FakeMessage>(fake::ID)
            .ok_or_else(|| "FakeMessage is switched off.".to_string())?;
        let res = plugin.add_message(channel, user, content, minutes_ago);
        if res.is_ok() {
            self.rencord.save();
        }
        res.map(|_| ())
    }

    fn inject_fake_call(
        &mut self,
        channel: Id,
        user: &User,
        seconds: u64,
        minutes_ago: i64,
        missed: bool,
    ) -> Result<(), String> {
        let plugin = self
            .rencord
            .plugin_mut::<fake::FakeMessage>(fake::ID)
            .ok_or_else(|| "FakeMessage is switched off.".to_string())?;
        let res = plugin.add_call(
            channel,
            user,
            if missed { 0 } else { seconds },
            minutes_ago,
            missed,
        );
        if res.is_ok() {
            self.rencord.save();
        }
        res.map(|_| ())
    }

    /// A user named in a slash command: an id (or mention), then a known
    /// name (exact username/display name first, then a prefix).
    fn resolve_fake_user(&self, token: &str) -> Option<User> {
        let token = token.trim();
        if let Some(id) = fake::user_token_id(token) {
            if let Some(u) = self.store.users.get(&id) {
                return Some(u.clone());
            }
            if let Some(me) = self.store.me.as_ref().filter(|m| m.id == id) {
                return Some(me.clone());
            }
        }
        let q = token.trim_start_matches('@').trim().to_lowercase();
        if q.is_empty() {
            return None;
        }
        let mut best: Option<(u8, User)> = None;
        for u in self.store.users.values().chain(self.store.me.iter()) {
            let username = u.username.to_lowercase();
            let shown = u.global_name.as_deref().unwrap_or("").to_lowercase();
            let rank = if username == q || shown == q {
                0
            } else if username.starts_with(&q) || shown.starts_with(&q) {
                1
            } else {
                continue;
            };
            if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                best = Some((rank, u.clone()));
                if rank == 0 {
                    break;
                }
            }
        }
        best.map(|(_, u)| u)
    }

    /// Whether `text` belongs to FakeMessage: with the plugin on, nothing that starts like one
    /// of its commands goes to Discord, not even as "typing" or a member search.
    pub(super) fn fake_typing(&self, text: &str) -> bool {
        fake::looks_like_command(text) && self.rencord.enabled(fake::ID).is_some()
    }

    /// Handle `/fakemessage` or `/fakecall` about to be sent from the box. `None` when it's
    /// something else; else whether it worked (what was typed then goes from the box).
    pub(super) fn fake_command(&mut self, channel: Id, typed: &str) -> Option<bool> {
        if !self.fake_typing(typed) {
            return None;
        }
        let Some(cmd) = fake::parse_command(typed) else {
            self.toast(tr("Not sent. FakeMessage's commands are /fakemessage and /fakecall."), true);
            return Some(false);
        };
        match cmd {
            fake::FakeCommand::Message {
                user,
                content,
                minutes_ago,
            } => {
                let Some(user) = self.resolve_fake_user(&user) else {
                    self.toast(tr("Could not find that user."), true);
                    return Some(false);
                };
                if content.trim().is_empty() {
                    self.toast(tr("Write some content."), true);
                    return Some(false);
                }
                match self.inject_fake_message(channel, &user, &content, minutes_ago) {
                    Ok(()) => self.toast(
                        trf(
                            "Fake message sent as {username}",
                            &[("username", &user.username)],
                        ),
                        false,
                    ),
                    Err(e) => {
                        self.toast(e, true);
                        return Some(false);
                    }
                }
                Some(true)
            }
            fake::FakeCommand::Call {
                user,
                duration,
                missed,
                minutes_ago,
            } => {
                let Some(user) = self.resolve_fake_user(&user) else {
                    self.toast(tr("Could not find that user."), true);
                    return Some(false);
                };
                let seconds = fake::parse_duration(&duration);
                match self.inject_fake_call(channel, &user, seconds, minutes_ago, missed) {
                    Ok(()) => {
                        let text = if missed {
                            trf(
                                "Fake missed call from {username} added",
                                &[("username", &user.username)],
                            )
                        } else {
                            trf(
                                "Fake call from {username} added",
                                &[("username", &user.username)],
                            )
                        };
                        self.toast(text, false);
                    }
                    Err(e) => {
                        self.toast(e, true);
                        return Some(false);
                    }
                }
                Some(true)
            }
        }
    }

    /// The ghost / phone / incoming buttons before the message box's text.
    /// Returns the width they took.
    pub(super) fn fake_chat_buttons(&mut self, ui: &mut Ui, ch: Id) -> f32 {
        let Some(e) = self.rencord.enabled(fake::ID) else {
            return 0.0;
        };
        let show_ghost = e.settings.bool(fake::SHOW_CHAT_BUTTON);
        let show_call = e.settings.bool(fake::SHOW_CALL_BUTTON);
        let show_incoming = e.settings.bool(fake::SHOW_INCOMING_BUTTON);
        let mut modes = Vec::new();
        if show_ghost {
            modes.push(FakeMode::Message);
        }
        if show_call {
            modes.push(FakeMode::Call);
        }
        if show_incoming {
            modes.push(FakeMode::Incoming);
        }
        if modes.is_empty() {
            return 0.0;
        }
        let t = self.theme.clone();
        let mut clicked = None;
        let mut width = 0.0;
        for (i, mode) in modes.iter().enumerate() {
            if i > 0 {
                ui.add_space(2.0);
                width += 2.0;
            }
            let (r, b) = ui.allocate_exact_size(vec2(32.0, 56.0), Sense::click());
            width += 32.0;
            let b = b.on_hover_cursor(CursorIcon::PointingHand);
            let color = if b.hovered() {
                t.interactive_hover
            } else {
                t.interactive_normal
            };
            let c = r.center();
            match mode {
                FakeMode::Message => paint_ghost(ui, c, color, t.input_bg),
                FakeMode::Call => {
                    ui.painter().text(
                        c,
                        Align2::CENTER_CENTER,
                        icon::PHONE_CALL,
                        icon_font(21.0),
                        color,
                    );
                }
                FakeMode::Incoming => {
                    ui.painter().text(
                        c + vec2(0.0, 2.0),
                        Align2::CENTER_CENTER,
                        icon::PHONE_CALL,
                        icon_font(20.0),
                        color,
                    );
                    // A little incoming arrow in the corner, as the original's ringing phone.
                    let p = ui.painter();
                    let stroke = Stroke::new(1.6_f32, color);
                    let tip = c + vec2(9.0, -8.0);
                    p.line_segment([tip + vec2(4.0, -4.0), tip], stroke);
                    p.line_segment([tip + vec2(0.0, 4.5), tip], stroke);
                    p.line_segment([tip + vec2(4.5, 0.0), tip], stroke);
                }
            }
            let tip = match mode {
                FakeMode::Message => tr("Fake Message"),
                FakeMode::Call => tr("Fake Call"),
                FakeMode::Incoming => tr("Fake Incoming Call"),
            };
            let b = b.on_hover_text(tip);
            super::a11y(&b, egui::WidgetType::Button, tip);
            if b.clicked() {
                clicked = Some(*mode);
            }
        }
        if let Some(mode) = clicked {
            self.open_fake_modal(ch, None, mode);
        }
        width
    }

    /// The FakeMessage dialog, shown over everything until closed.
    pub(super) fn fake_modal_ui(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.fake_modal.take() else {
            return;
        };
        let t = self.theme.clone();
        let title = match modal.mode {
            FakeMode::Message => tr("Fake Message"),
            FakeMode::Call => tr("Fake Call"),
            FakeMode::Incoming => tr("Incoming Call"),
        };
        let action_label = match modal.mode {
            FakeMode::Incoming => tr("Call"),
            _ => tr("Insert"),
        };
        // Users that match what's typed: known names or an id fragment.
        let results: Vec<User> = {
            let q = modal.query.trim().to_lowercase();
            let mut hit: Vec<User> = if q.is_empty() {
                Vec::new()
            } else {
                self.store
                    .users
                    .values()
                    .chain(self.store.me.iter())
                    .filter(|u| {
                        u.username.to_lowercase().contains(&q)
                            || u.global_name
                                .as_deref()
                                .is_some_and(|n| n.to_lowercase().contains(&q))
                            || u.id.to_string().contains(&q)
                    })
                    .cloned()
                    .collect()
            };
            hit.sort_by_key(|u| {
                (
                    u.username.to_lowercase().find(&q).unwrap_or(usize::MAX),
                    u.id,
                )
            });
            hit.truncate(8);
            hit
        };
        let mut picked: Option<User> = None;
        let answer = Alert::new("fake_message", &title, Button::primary(&action_label)).show(ctx, &t, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for (mode, label) in [(FakeMode::Message, tr("Message")), (FakeMode::Call, tr("Call")), (FakeMode::Incoming, tr("Incoming"))] {
                    let button = if modal.mode == mode { Button::primary(&label) } else { Button::secondary(&label) };
                    if button.size(Size::Sm).show(ui, &t).clicked() {
                        modal.mode = mode;
                    }
                }
            });
            ui.add_space(12.0);
            if let Some(user) = modal.user.clone() {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                    crate::ui::paint_avatar(ui, rect, Some(crate::ui::avatar_uri(&user, 64, false)), &user.display_name());
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(crate::streamer::name(&user)).color(t.header_primary).font(medium(15.0)));
                        ui.label(RichText::new(tr("Client-side only. Nobody else sees it.")).size(12.0).color(t.text_muted));
                    });
                    ui.with_layout(eframe::egui::Layout::right_to_left(eframe::egui::Align::Center), |ui| {
                        if Button::secondary("Change").size(Size::Sm).show(ui, &t).clicked() {
                            modal.user = None;
                            modal.focus_query = true;
                        }
                    });
                });
            } else {
                let resp = ui.add(
                    TextEdit::singleline(&mut modal.query)
                        .id(egui::Id::new("fake_message_user_search"))
                        .hint_text(tr("Search a user by name or paste their user ID"))
                        .desired_width(f32::INFINITY),
                );
                if std::mem::take(&mut modal.focus_query) {
                    resp.request_focus();
                }
                if !modal.query.trim().is_empty() {
                    ui.add_space(6.0);
                    if results.is_empty() {
                        ui.label(RichText::new(tr("No known user matches that. Try their exact user ID.")).size(12.0).color(t.text_muted));
                    }
                    for u in &results {
                        ui.horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                            crate::ui::paint_avatar(ui, rect, Some(crate::ui::avatar_uri(u, 32, false)), &u.display_name());
                            ui.add_space(4.0);
                            let name = crate::streamer::name(u).into_owned();
                            if Button::secondary(&name).size(Size::Sm).show(ui, &t).clicked() {
                                picked = Some(u.clone());
                            }
                            ui.label(RichText::new(format!("@{}", u.username)).size(12.0).color(t.text_muted));
                        });
                    }
                }
            }
            ui.add_space(12.0);
            match modal.mode {
                FakeMode::Message => {
                    ui.add(
                        TextEdit::multiline(&mut modal.content)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .char_limit(2000)
                            .hint_text(tr("Message content… (markdown, mentions and emoji work)")),
                    );
                }
                FakeMode::Call => {
                    ui.label(RichText::new(tr("Call duration (mm:ss), 0:00 for a missed call")).size(12.0).color(t.text_muted));
                    ui.add(TextEdit::singleline(&mut modal.duration).desired_width(f32::INFINITY).hint_text("5:00"));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let mut missed = modal.missed;
                        if crate::ui::toggle_switch(ui, &mut missed, &t).changed() {
                            modal.missed = missed;
                        }
                        ui.add_space(6.0);
                        ui.label(RichText::new(tr("Missed call")).color(t.header_primary));
                    });
                    ui.label(RichText::new(tr("Never answered: shows as a red missed call.")).size(12.0).color(t.text_muted));
                }
                FakeMode::Incoming => {
                    let who = modal.user.as_ref().map(|u| crate::streamer::name(u).into_owned()).unwrap_or_else(|| tr("this user").to_owned());
                    ui.label(
                        RichText::new(trf(
                            "Shows a full-screen incoming call from {name}: pulsing ring, accept and decline buttons. Accepting starts a timer. Purely visual.",
                            &[("name", &who)],
                        ))
                        .color(t.text_muted),
                    );
                }
            }
            if modal.mode != FakeMode::Incoming {
                ui.add_space(10.0);
                ui.label(
                    RichText::new(if modal.mode == FakeMode::Call {
                        tr("Call minutes ago (0 = right now)")
                    } else {
                        tr("Sent minutes ago (0 = right now)")
                    })
                    .size(12.0)
                    .color(t.text_muted),
                );
                let resp = ui.add(TextEdit::singleline(&mut modal.minutes_ago).desired_width(120.0));
                if resp.changed() {
                    modal.minutes_ago = digits(&modal.minutes_ago);
                }
            }
            ui.add_space(4.0);
        });
        if let Some(user) = picked {
            modal.user = Some(user);
            modal.query.clear();
            modal.focus_query = false;
        }
        if answer.confirm {
            let Some(user) = modal.user.clone() else {
                self.toast(tr("Pick a user."), true);
                self.fake_modal = Some(modal);
                return;
            };
            let minutes = minutes_of(&modal.minutes_ago);
            match modal.mode {
                FakeMode::Message => {
                    if modal.content.trim().is_empty() {
                        self.toast(tr("Write some content."), true);
                        self.fake_modal = Some(modal);
                        return;
                    }
                    match self.inject_fake_message(modal.channel, &user, &modal.content, minutes) {
                        Ok(()) => self.toast(
                            trf(
                                "Fake message sent as {username}",
                                &[("username", &user.username)],
                            ),
                            false,
                        ),
                        Err(e) => self.toast(e, true),
                    }
                }
                FakeMode::Call => {
                    let seconds = fake::parse_duration(&modal.duration);
                    match self.inject_fake_call(
                        modal.channel,
                        &user,
                        seconds,
                        minutes,
                        modal.missed,
                    ) {
                        Ok(()) => {
                            let text = if modal.missed {
                                trf(
                                    "Fake missed call from {username} added",
                                    &[("username", &user.username)],
                                )
                            } else {
                                trf(
                                    "Fake call from {username} added",
                                    &[("username", &user.username)],
                                )
                            };
                            self.toast(text, false);
                        }
                        Err(e) => self.toast(e, true),
                    }
                }
                FakeMode::Incoming => {
                    let now = ctx.input(|i| i.time);
                    self.fake_incoming = Some(FakeIncoming { user, started: now, connected_at: None });
                }
            }
        } else if answer.cancel {
            self.fake_modal = None;
        } else {
            self.fake_modal = Some(modal);
        }
    }

    /// The full-screen incoming-call screen, purely visual and above the app.
    pub(super) fn fake_incoming_ui(&mut self, ctx: &egui::Context) {
        let Some(mut call) = self.fake_incoming.take() else {
            return;
        };
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        let t = self.theme.clone();
        let now = ctx.input(|i| i.time);
        let screen = ctx.screen_rect();
        let name = crate::streamer::name(&call.user).into_owned();
        let mut close = false;
        let mut accept = false;
        egui::Area::new(egui::Id::new("fake_incoming_call"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .interactable(true)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                let p = ui.painter().clone();
                // Dark backdrop, darker at the edges like a radial gradient.
                p.rect_filled(rect, 0.0, Color32::from_black_alpha(236));
                let (cx, cy) = (rect.center().x, rect.center().y);
                let avatar_c = pos2(cx, (cy - 105.0).max(rect.top() + 115.0));
                let size = (rect.height() * 0.22).clamp(96.0, 150.0);
                let ring_r = size / 2.0 + 15.0;
                if call.connected_at.is_none() {
                    let elapsed = (now - call.started).max(0.0);
                    for phase in [
                        ((elapsed % 1.6) / 1.6) as f32,
                        (((elapsed + 0.8) % 1.6) / 1.6) as f32,
                    ] {
                        let r = ring_r * (1.0 + 0.55 * phase);
                        let a = ((1.0 - phase) * 0.65 * 255.0) as u8;
                        p.circle_stroke(
                            avatar_c,
                            r,
                            Stroke::new(
                                4.0_f32,
                                Color32::from_rgba_unmultiplied(0x23, 0xa5, 0x5a, a),
                            ),
                        );
                    }
                }
                let avatar_r = egui::Rect::from_center_size(avatar_c, vec2(size, size));
                p.circle_filled(avatar_c, size / 2.0 + 5.0, t.bg_tertiary);
                crate::ui::paint_avatar(
                    ui,
                    avatar_r,
                    Some(crate::ui::avatar_uri(
                        &call.user,
                        256,
                        call.connected_at.is_none(),
                    )),
                    &call.user.display_name(),
                );
                let name_pos = pos2(cx, avatar_c.y + ring_r + 34.0);
                p.text(
                    name_pos,
                    Align2::CENTER_CENTER,
                    &name,
                    bold_font(24.0),
                    t.header_primary,
                );
                let status = match call.connected_at {
                    None => tr("Incoming call…").to_string(),
                    Some(at) => call_clock((now - at).max(0.0) as u64),
                };
                let status_color = if call.connected_at.is_some() {
                    t.header_primary
                } else {
                    t.text_muted
                };
                p.text(
                    pos2(cx, name_pos.y + 30.0),
                    Align2::CENTER_CENTER,
                    status,
                    FontId::proportional(16.0),
                    status_color,
                );

                let button_y = name_pos.y + 120.0;
                let r = 38.0;
                let green = Color32::from_rgb(0x23, 0xa5, 0x5a);
                let red = Color32::from_rgb(237, 66, 69);
                let round_button = |ui: &Ui,
                                    center: egui::Pos2,
                                    fill: Color32,
                                    glyph: &str,
                                    tip: &str|
                 -> egui::Response {
                    let hit = egui::Rect::from_center_size(center, vec2(r * 2.0, r * 2.0));
                    let resp = ui
                        .interact(
                            hit,
                            egui::Id::new(("fake_incoming_btn", tip)),
                            Sense::click(),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    let grow = if resp.hovered() { 1.08 } else { 1.0 };
                    ui.painter().circle_filled(center, r * grow, fill);
                    ui.painter().text(
                        center,
                        Align2::CENTER_CENTER,
                        glyph,
                        icon_font(30.0),
                        Color32::WHITE,
                    );
                    super::a11y(&resp, egui::WidgetType::Button, tr(tip));
                    resp.on_hover_text(tr(tip))
                };
                if call.connected_at.is_none() {
                    let accept_center = pos2(cx - 58.0, button_y);
                    let decline_center = pos2(cx + 58.0, button_y);
                    if round_button(ui, accept_center, green, icon::PHONE_CALL, "Accept").clicked()
                    {
                        accept = true;
                    }
                    if round_button(ui, decline_center, red, icon::CLOSE, "Decline").clicked() {
                        close = true;
                    }
                    ui.painter().text(
                        pos2(accept_center.x, button_y + 54.0),
                        Align2::CENTER_CENTER,
                        tr("Accept"),
                        FontId::proportional(13.0),
                        t.text_muted,
                    );
                    ui.painter().text(
                        pos2(decline_center.x, button_y + 54.0),
                        Align2::CENTER_CENTER,
                        tr("Decline"),
                        FontId::proportional(13.0),
                        t.text_muted,
                    );
                } else {
                    let hang_center = pos2(cx, button_y);
                    if round_button(ui, hang_center, red, icon::CLOSE, "Hang up").clicked() {
                        close = true;
                    }
                    ui.painter().text(
                        pos2(cx, button_y + 54.0),
                        Align2::CENTER_CENTER,
                        tr("Hang up"),
                        FontId::proportional(13.0),
                        t.text_muted,
                    );
                }
                ui.painter().text(
                    pos2(cx, rect.bottom() - 28.0),
                    Align2::CENTER_CENTER,
                    tr("Purely visual, no real call is being made"),
                    FontId::proportional(12.0),
                    t.text_muted,
                );
                if call.connected_at.is_none() {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(33));
                } else {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(200));
                }
            });
        if accept {
            call.connected_at = Some(now);
        }
        if !close {
            self.fake_incoming = Some(call);
        }
    }
}

/// A small ghost for the chat bar: head and body, with two eyes.
fn paint_ghost(ui: &Ui, c: egui::Pos2, color: Color32, eye: Color32) {
    let p = ui.painter();
    p.circle_filled(pos2(c.x, c.y - 2.5), 7.5, color);
    p.rect_filled(
        egui::Rect::from_min_max(pos2(c.x - 7.5, c.y - 2.5), pos2(c.x + 7.5, c.y + 6.0)),
        2.0,
        color,
    );
    for dx in [-5.0_f32, 0.0, 5.0] {
        p.circle_filled(pos2(c.x + dx, c.y + 6.0), 2.6, color);
    }
    p.circle_filled(pos2(c.x - 2.6, c.y - 2.2), 1.3, eye);
    p.circle_filled(pos2(c.x + 2.6, c.y - 2.2), 1.3, eye);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_fields_keep_digits_only() {
        assert_eq!(minutes_of(" 12 "), 12);
        assert_eq!(minutes_of("abc"), 0);
        assert_eq!(minutes_of("-5"), 0);
        assert_eq!(digits("1a2:3"), "123");
        assert_eq!(digits("12345"), "1234");
    }

    #[test]
    fn the_call_timer_reads_mm_ss() {
        assert_eq!(call_clock(0), "00:00");
        assert_eq!(call_clock(65), "01:05");
        assert_eq!(call_clock(3725), "62:05");
    }
}
