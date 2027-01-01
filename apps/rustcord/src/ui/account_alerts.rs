//! What Discord's client says about your account itself, as its web client has
//! it (read from its scripts on 2026-12-30): "Verification Required" in place
//! of everything while the account can't go on (READY's `required_action`),
//! new terms to agree to, the notice of an urgent message from Discord, the
//! red bar of an account with limited access, and a password that has to be
//! changed. What Discord wants for a single request is in `checks.rs`.

use super::button::{text_button, Alert, Button};
use super::standing::{format, marked_row};
use crate::app::{RustCord, Screen, SettingsTab};
use crate::i18n::{tr, trf};
use crate::style::{Theme, POPOUT_SHADOW};
use discord::checks::{Check, Limit, News, Proof, Request, Wanted};
use discord::model::{channel_kind, Id};
use eframe::egui::{
    self, vec2, Align2, Area, CentralPanel, Color32, Context, FontId, Frame, Margin, Order,
    RichText, Stroke, Ui,
};
use reqwest::Method;
use serde_json::json;
use tokio::sync::mpsc::{error::TryRecvError, UnboundedReceiver};

/// Who Discord's own messages come from.
const DISCORD: Id = Id(643945264868098049);
/// Flags of your account (`flags`): an urgent message from Discord waits.
pub const URGENT: u64 = 1 << 13;
/// Discord has limited what the account can do.
pub const LIMITED: u64 = 1 << 44;
/// A message's flag: it is an urgent one.
pub const URGENT_MESSAGE: u64 = 1 << 4;

const WIDTH: f32 = 440.0;
const PAD: f32 = 24.0;
const WEB: &str = "https://discord.com/channels/@me";
const SUPPORT: &str = "https://support.discord.com/hc/requests/new";
const ABOUT_VERIFYING: &str = "https://support.discord.com/hc/en-us/articles/6181726888215";
pub(super) const ABOUT_LIMITS: &str =
    "https://support.discord.com/hc/en-us/articles/6461420677527-Limited-Access-FAQ";
const APPEAL: &str = "https://dis.gd/appeal";
const POLICIES: [(&str, &str); 4] = [
    ("Terms of Service", "https://discord.com/terms"),
    (
        "Paid Services Terms",
        "https://discord.com/terms/paid-services-terms",
    ),
    ("Privacy Policy", "https://discord.com/privacy"),
    ("Community Guidelines", "https://discord.com/guidelines"),
];
/// Discord's red notice (--status-danger), as for a lost connection.
const RED: Color32 = Color32::from_rgb(0xd2, 0x2d, 0x39);

const CAPTCHA_TAG: &str = "held:captcha";
const AGREE_TAG: &str = "held:agree";
const EMAIL_TAG: &str = "held:email";

/// A way for the account to go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Captcha,
    Email,
    EmailAgain,
    Phone,
    PhoneAgain,
    Agree,
    /// Questions that only Discord's own pages have.
    Questions,
}

impl Step {
    /// The ways out of one of Discord's required actions. (None for one that
    /// Discord's client of today doesn't know either: it goes on then.)
    fn of(action: &str) -> &'static [Self] {
        match action {
            "REQUIRE_CAPTCHA" => &[Self::Captcha],
            "REQUIRE_VERIFIED_EMAIL" => &[Self::Email],
            "REQUIRE_VERIFIED_PHONE" => &[Self::Phone],
            "REQUIRE_REVERIFIED_EMAIL" => &[Self::EmailAgain],
            "REQUIRE_REVERIFIED_PHONE" => &[Self::PhoneAgain],
            "REQUIRE_VERIFIED_EMAIL_OR_VERIFIED_PHONE" => &[Self::Email, Self::Phone],
            "REQUIRE_REVERIFIED_EMAIL_OR_VERIFIED_PHONE" => &[Self::Phone, Self::EmailAgain],
            "REQUIRE_VERIFIED_EMAIL_OR_REVERIFIED_PHONE" => &[Self::Email, Self::PhoneAgain],
            "REQUIRE_REVERIFIED_EMAIL_OR_REVERIFIED_PHONE" => &[Self::EmailAgain, Self::PhoneAgain],
            "REQUIRE_SAFETY_FLOWS" => &[Self::Questions],
            "AGREEMENTS" => &[Self::Agree],
            _ => &[],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Captcha | Self::Questions => "Start Verification",
            Self::Email => "Verify by Email",
            Self::EmailAgain => "Re-verify by Email",
            Self::Phone => "Verify by Phone",
            Self::PhoneAgain => "Re-verify by Phone",
            Self::Agree => "Agree",
        }
    }

    /// Done on discord.com, in the browser.
    fn on_the_web(self) -> bool {
        matches!(self, Self::Phone | Self::PhoneAgain | Self::Questions)
    }
}

#[derive(Default)]
pub struct AccountAlerts {
    /// The answer of the captcha that is open for "Verification Required".
    captcha: Option<UnboundedReceiver<(Proof, Option<Request>)>>,
    /// The window about the email that verifies the address: whether another
    /// one has just been sent.
    email: Option<bool>,
    /// The notice of the urgent message has been closed.
    told: bool,
    /// The login came with "change your password first".
    pub new_password: bool,
}

impl RustCord {
    /// What Discord wants done before this account goes on (none: nothing).
    fn held_by(&self) -> &'static [Step] {
        match &self.store.required_action {
            Some(action) if self.screen == Screen::Main => Step::of(action),
            _ => &[],
        }
    }

    /// "Verification Required" has taken the place of everything else.
    pub(crate) fn account_held(&self) -> bool {
        !self.held_by().is_empty()
    }

    pub(crate) fn account_held_ui(&mut self, ctx: &Context) {
        let (t, steps) = (self.theme.clone(), self.held_by());
        self.held_answers();
        CentralPanel::default()
            .frame(Frame::none().fill(t.page(t.bg_tertiary)))
            .show(ctx, |_| {});
        let busy = self.api_busy(CAPTCHA_TAG) || self.api_busy(AGREE_TAG);
        let mut pressed = None;
        let area = Area::new(egui::Id::new("account_held")).order(Order::Middle);
        area.anchor(Align2::CENTER_CENTER, vec2(0.0, 16.0))
            .show(ctx, |ui| {
                card(ui, &t, |ui| pressed = held_card(ui, &t, steps, busy));
            });
        match pressed {
            Some(Pressed::Step(step)) => self.held_step(ctx, step),
            Some(Pressed::Open(url)) => ctx.open_url(egui::OpenUrl::new_tab(url)),
            Some(Pressed::LogOut) => self.asks_log_out = true,
            None => {}
        }
        self.held_email_ui(ctx, &t);
        self.log_out_ui(ctx);
    }

    fn held_step(&mut self, ctx: &Context, step: Step) {
        match step {
            Step::Captcha => {
                // (Discord's client names no service here: its reCAPTCHA.)
                let wanted = Wanted::Captcha(json!({ "captcha_service": "recaptcha" }));
                let (check, answer) =
                    Check::alone(wanted, Method::POST, "/users/@me/captcha/verify");
                self.account_alerts.captcha = Some(answer);
                self.check_news(News::Asked(check));
            }
            Step::Email | Step::EmailAgain if self.store.account_email.is_some() => {
                self.account_alerts.email = Some(false);
            }
            Step::Agree => {
                let body = json!({ "terms": true, "privacy": true });
                self.api(
                    AGREE_TAG,
                    Method::PATCH,
                    "/users/@me/agreements",
                    Some(body),
                );
            }
            _ => ctx.open_url(egui::OpenUrl::new_tab(WEB)),
        }
    }

    /// Discord tells itself when the account can go on
    /// (USER_REQUIRED_ACTION_UPDATE); after a captcha its client goes on at
    /// once.
    fn held_answers(&mut self) {
        let solved = self
            .account_alerts
            .captcha
            .as_mut()
            .map(UnboundedReceiver::try_recv);
        match solved {
            Some(Ok((Proof::Captcha(answer), _))) => {
                self.account_alerts.captcha = None;
                let body = json!({ "captcha_key": answer.key });
                self.api(
                    CAPTCHA_TAG,
                    Method::POST,
                    "/users/@me/captcha/verify",
                    Some(body),
                );
            }
            Some(Ok(_) | Err(TryRecvError::Disconnected)) => self.account_alerts.captcha = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        for tag in [CAPTCHA_TAG, AGREE_TAG] {
            match self.api_take(tag) {
                // (Discord may want something else by now.)
                Some(Ok(_)) if tag == CAPTCHA_TAG && self.held_by().contains(&Step::Captcha) => {
                    self.store.required_action = None;
                }
                Some(Err(e)) => self.toast(e, true),
                Some(Ok(_)) | None => {}
            }
        }
    }

    /// "Verify by Email": another one can be sent.
    fn held_email_ui(&mut self, ctx: &Context, t: &Theme) {
        let Some(mut sent) = self.account_alerts.email else {
            return;
        };
        match self.api_take(EMAIL_TAG) {
            Some(Ok(_)) => sent = true,
            Some(Err(e)) => self.toast(e, true),
            None => {}
        }
        let text = if sent {
            let email = self.store.account_email.clone().unwrap_or_default();
            trf("We have sent you a new verification email to {email}, please check both your inbox and spam folder.", &[("email", &email)])
        } else {
            tr("Please check your email and follow the instructions to verify your account.  If you did not receive an email or if it expired, you can resend one.").to_string()
        };
        let title = tr("Verification Email");
        let answer = if sent {
            let okay = Button::primary("Okay");
            Alert::new("held_email", title, okay)
                .subtitle(&text)
                .alone()
                .show(ctx, t, |_| {})
        } else {
            let send = Button::primary("Resend Email").loading(self.api_busy(EMAIL_TAG));
            Alert::new("held_email", title, send)
                .subtitle(&text)
                .show(ctx, t, |_| {})
        };
        if answer.confirm && !sent {
            self.api(EMAIL_TAG, Method::POST, "/auth/verify/resend", None);
        }
        let done = answer.cancel || answer.confirm && sent;
        self.account_alerts.email = (!done).then_some(sent);
    }

    /// An urgent message from Discord (a warning about the account, say): a
    /// window says so until its chat is open, as in Discord's client.
    pub(crate) fn urgent_message_ui(&mut self, ctx: &Context) {
        if self.store.own_flags & URGENT == 0 {
            self.account_alerts.told = false;
            return;
        }
        let chat = self.store.channels.values().find(|c| {
            c.kind == channel_kind::DM
                && c.recipients.first().is_some_and(|user| user.id == DISCORD)
        });
        let chat = chat.map(|c| c.id);
        if chat.is_some() && self.current_channel == chat {
            // It is on screen now, and Discord is told.
            self.store.own_flags &= !URGENT;
            let body = json!({ "flags": self.store.own_flags });
            self.api("urgent:read", Method::PATCH, "/users/@me", Some(body));
            return;
        }
        if self.account_alerts.told {
            return;
        }
        let text =
            tr("There's an official message from the Discord team that needs your attention.");
        let alert = Alert::new(
            "urgent_message",
            tr("Urgent Message"),
            Button::primary("Okay"),
        );
        let answer =
            alert
                .subtitle(text)
                .order(Order::Tooltip)
                .alone()
                .show(ctx, &self.theme, |_| {});
        if answer.confirm || answer.cancel {
            self.account_alerts.told = true;
        }
        if let (true, Some(chat)) = (answer.confirm, chat) {
            self.close_settings(ctx);
            self.select_guild(None);
            self.select_channel(Some(chat));
        }
    }

    /// The bar of an account with limited access: it stays. True when it's up.
    pub(crate) fn limited_notice_ui(&mut self, ctx: &Context) -> bool {
        if self.store.own_flags & LIMITED == 0 {
            return false;
        }
        let text = tr("Hey, something looks off with your account so we limited your access, but sometimes we make mistakes.");
        let buttons = [tr("Regain access here"), tr("Learn More")];
        let colors = (RED, Color32::WHITE);
        let hover = Color32::from_white_alpha(30);
        let bar = super::voice_notice::bar(
            ctx,
            &self.theme,
            "limited_notice",
            colors,
            hover,
            text,
            &buttons,
            false,
        );
        match bar.0 {
            Some(0) => ctx.open_url(egui::OpenUrl::new_tab(APPEAL)),
            Some(_) => ctx.open_url(egui::OpenUrl::new_tab(ABOUT_LIMITS)),
            None => {}
        }
        true
    }

    /// Before joining a server: an account with limited access is told so and
    /// nothing is sent, as in Discord's client. True when it was.
    pub(crate) fn limited_first(&mut self) -> bool {
        let limited = self.store.own_flags & LIMITED != 0;
        if limited {
            self.check_news(News::Limited(Limit::Account));
        }
        limited
    }

    /// Discord let the account log in, and wants its password changed.
    pub(crate) fn new_password_ui(&mut self, ctx: &Context) {
        if !self.account_alerts.new_password || self.account_held() {
            return;
        }
        let text = tr("Discord has new password requirements. Please update your password now.");
        let alert = Alert::new(
            "new_password",
            tr("Update your password"),
            Button::primary("Change Password"),
        );
        let answer = alert.subtitle(text).show(ctx, &self.theme, |_| {});
        if answer.confirm {
            self.settings_tab = SettingsTab::Account;
            self.settings_open = true;
            self.account_edit = crate::features::AccountEdit {
                kind: 3,
                ..Default::default()
            };
        }
        if answer.confirm || answer.cancel {
            self.account_alerts.new_password = false;
        }
    }

    /// Dev aid (`RUSTCORD_DEV_VIEW`): one of these.
    pub(crate) fn pretend_account_alert(&mut self, what: &str) {
        match what {
            "urgent" => self.store.own_flags |= URGENT,
            "bar-limited" => self.store.own_flags |= LIMITED,
            "new-password" => self.account_alerts.new_password = true,
            // ("held:AGREEMENTS", "held:REQUIRE_CAPTCHA" …)
            _ => self.store.required_action = what.strip_prefix("held:").map(String::from),
        }
    }
}

/// What was clicked on the card.
enum Pressed {
    Step(Step),
    Open(&'static str),
    LogOut,
}

/// The look of RustCord's other windows, for what isn't over anything.
fn card(ui: &mut Ui, t: &Theme, body: impl FnOnce(&mut Ui)) {
    let frame = Frame::none()
        .fill(t.surface_high)
        .rounding(12.0)
        .shadow(POPOUT_SHADOW);
    let frame = frame
        .stroke(Stroke::new(1.0_f32, t.border_subtle))
        .inner_margin(Margin::same(PAD));
    frame.show(ui, |ui| {
        ui.set_width(WIDTH - 2.0 * PAD);
        ui.spacing_mut().item_spacing.y = 0.0;
        body(ui);
    });
}

fn held_card(ui: &mut Ui, t: &Theme, steps: &[Step], busy: bool) -> Option<Pressed> {
    let mut pressed = None;
    let width = ui.available_width();
    let agree = steps.contains(&Step::Agree);
    let (title, text) = if agree {
        ("Terms of Service and Policy Updates", "By clicking Agree, you agree to Discord’s Terms of Service and acknowledge that you have read our Privacy Policy.")
    } else {
        ("Verification Required", "We need to confirm your identity to ensure your account stays secure. Please verify your account to continue using Discord. [Learn more.]($link)")
    };
    let title = super::button::wrapped(
        ui,
        tr(title),
        crate::style::bold_font(24.0),
        30.0,
        t.header_primary,
        width,
    );
    ui.label(title);
    ui.add_space(8.0);
    let plain = format(FontId::proportional(16.0), t.header_secondary, 20.0);
    marked_row(
        ui,
        "held_text",
        tr(text),
        width,
        plain.clone(),
        plain,
        t.text_link,
        &[("$link", ABOUT_VERIFYING)],
    );
    ui.add_space(PAD);
    if agree {
        for (name, url) in POLICIES {
            if text_button(ui, name, 16.0, t.text_link).clicked() {
                pressed = Some(Pressed::Open(url));
            }
            ui.add_space(12.0);
        }
        ui.add_space(PAD - 12.0);
    }
    for step in steps {
        if Button::primary(step.label())
            .width(width)
            .loading(busy)
            .show(ui, t)
            .clicked()
        {
            pressed = Some(Pressed::Step(*step));
        }
        ui.add_space(8.0);
    }
    if !agree && !steps.iter().all(|step| step.on_the_web()) {
        if Button::secondary("Open on discord.com")
            .width(width)
            .show(ui, t)
            .clicked()
        {
            pressed = Some(Pressed::Open(WEB));
        }
        ui.add_space(8.0);
    }
    if steps.iter().any(|step| step.on_the_web()) {
        let text = tr("This opens discord.com in your browser. Discord Obsidian goes on by itself once you're done there.");
        ui.add(egui::Label::new(RichText::new(text).size(14.0).color(t.text_muted)).wrap());
        ui.add_space(8.0);
    }
    ui.add_space(PAD - 8.0);
    ui.label(
        RichText::new(tr("Think you're seeing this by mistake?"))
            .size(14.0)
            .color(t.text_muted),
    );
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if text_button(ui, "Support", 14.0, t.text_link).clicked() {
            pressed = Some(Pressed::Open(SUPPORT));
        }
        ui.label(RichText::new("•").size(14.0).color(t.text_muted));
        if text_button(ui, "Log Out", 14.0, t.text_link).clicked() {
            pressed = Some(Pressed::LogOut);
        }
    });
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_required_action_of_discords_has_a_way_out() {
        let known = [
            "AGREEMENTS",
            "REQUIRE_CAPTCHA",
            "REQUIRE_VERIFIED_EMAIL",
            "REQUIRE_VERIFIED_PHONE",
            "REQUIRE_REVERIFIED_EMAIL",
            "REQUIRE_REVERIFIED_PHONE",
            "REQUIRE_VERIFIED_EMAIL_OR_VERIFIED_PHONE",
            "REQUIRE_REVERIFIED_EMAIL_OR_VERIFIED_PHONE",
            "REQUIRE_VERIFIED_EMAIL_OR_REVERIFIED_PHONE",
            "REQUIRE_REVERIFIED_EMAIL_OR_REVERIFIED_PHONE",
            "REQUIRE_SAFETY_FLOWS",
        ];
        for action in known {
            assert!(!Step::of(action).is_empty(), "{action}");
        }
        assert!(Step::of("SOMETHING_NEW").is_empty());
        assert_eq!(
            Step::of("REQUIRE_VERIFIED_EMAIL_OR_REVERIFIED_PHONE"),
            [Step::Email, Step::PhoneAgain]
        );
    }
}
