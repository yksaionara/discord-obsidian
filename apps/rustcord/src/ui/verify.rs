//! Discord's "Multi-Factor Authentication" window, as its web client draws
//! it (chunk 220813, read on 2026-12-30): before Discord takes some changes
//! (a server's custom link, your password, handing a server over, logging
//! devices out …) it wants to know that it's really you. The request waits
//! meanwhile, see `checks.rs`.

use super::button::{Button, Size};
use super::checks::{lift, Turn};
use crate::i18n::{tr, trf};
use crate::passkey;
use crate::style::{bold_font, icon, icon_font, medium, Theme};
use discord::checks::{Proof, Wanted, Way};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Id, Key, Margin, Order, Rect,
    Response, RichText, Sense, Stroke, TextEdit, Ui, WidgetType,
};
use serde_json::Value;
use std::time::{Duration, Instant};

pub(super) const ID: &str = "verify";
/// Discord's small modal (440 px) inside its 1 px edge.
const WIDTH: f32 = 438.0;
const PAD: f32 = 24.0;
/// How long Discord lets you think about using up a backup code.
const SLOW_DOWN: Duration = Duration::from_secs(10);
const FAILED: &str = "An error occurred. Please try again.";

/// The window's pages: one for each way to show that it's you.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Page {
    /// "Verify with something else".
    Pick,
    Passkey,
    App,
    Text,
    Password,
    /// "Slow down! Are you sure?", before the backup code's own page.
    Backup,
    BackupCode,
    /// Discord wants something RustCord can't do.
    Elsewhere,
}

impl Page {
    /// The page for one of Discord's ways, if RustCord can do it here.
    fn of(way: &Way) -> Option<Self> {
        match way.kind.as_str() {
            "webauthn" => passkey::available().then_some(Self::Passkey),
            "totp" => Some(Self::App),
            "sms" => Some(Self::Text),
            "password" => Some(Self::Password),
            "backup" => Some(Self::Backup),
            _ => None,
        }
    }

    /// Discord's name for its way (`mfa_type`).
    fn kind(self) -> &'static str {
        match self {
            Self::Passkey => "webauthn",
            Self::App => "totp",
            Self::Text => "sms",
            Self::Password => "password",
            _ => "backup",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Passkey => "Use a passkey or security key",
            Self::App => "Use your authenticator app",
            Self::Text => "Use a code sent to your phone",
            Self::Password => "Use your password",
            _ => "Use a backup code",
        }
    }

    /// What is typed, as Discord takes it. Authenticator apps show codes in
    /// groups ("123 456") and backup codes are often copied with a dash.
    fn clean(self, typed: &str) -> String {
        let most = if self == Self::BackupCode { 8 } else { 6 };
        match self {
            Self::Password => typed.to_string(),
            _ => {
                let kept = typed.chars().filter(|c| !c.is_whitespace() && *c != '-');
                kept.take(most).collect()
            }
        }
    }

    /// Whether that is all of it.
    fn complete(self, typed: &str) -> bool {
        match self {
            Self::Password => !typed.is_empty(),
            Self::BackupCode => typed.chars().count() >= 8,
            _ => typed.chars().count() == 6,
        }
    }
}

pub(super) struct VerifyPrompt {
    ways: Vec<Page>,
    page: Page,
    /// What a passkey has to sign.
    challenge: Option<String>,
    passkey: Option<passkey::Asked>,
    typed: String,
    /// The password can be read.
    revealed: bool,
    /// Discord is looking at it.
    busy: bool,
    error: Option<String>,
    /// The code to the phone: asked for (None: not yet), and where it went.
    text: Option<Texted>,
    /// When the page opened.
    since: Instant,
}

enum Texted {
    Sending,
    To(String),
    Failed,
}

impl VerifyPrompt {
    pub fn new(ways: &[Way]) -> Self {
        let kinds: Vec<&str> = ways.iter().map(|way| way.kind.as_str()).collect();
        log::info!("verify: Discord takes {}", kinds.join(", "));
        let challenge = ways.iter().find(|way| way.kind == "webauthn");
        let challenge = challenge.and_then(|way| way.challenge.clone());
        let ways: Vec<Page> = ways.iter().filter_map(Page::of).collect();
        Self {
            page: ways.first().copied().unwrap_or(Page::Elsewhere),
            ways,
            challenge,
            passkey: None,
            typed: String::new(),
            revealed: false,
            busy: false,
            error: None,
            text: None,
            since: Instant::now(),
        }
    }

    /// Discord wants it anew, with another ticket and maybe other ways.
    pub fn renew(&mut self, wanted: &Wanted) {
        let Wanted::Verify { ways, .. } = wanted else {
            return;
        };
        let fresh = Self::new(ways);
        self.ways = fresh.ways;
        self.challenge = fresh.challenge;
        // (A code that was sent before is for the other ticket.)
        self.text = None;
        let way = match self.page {
            Page::BackupCode => Page::Backup,
            page => page,
        };
        if way != Page::Pick && !self.ways.contains(&way) {
            self.go(fresh.page);
        }
    }

    /// Discord didn't take it.
    pub fn refused(&mut self, why: String) {
        self.busy = false;
        self.error = Some(match self.page {
            Page::Passkey => tr(FAILED).to_string(),
            _ => why,
        });
        // (A code is worth nothing after that; a password may be a typo.)
        if self.page != Page::Password {
            self.typed.clear();
        }
    }

    /// Discord's answer to sending a code to the phone.
    pub fn texted(&mut self, answer: Result<Value, String>) {
        self.text = Some(match answer {
            Ok(sent) => Texted::To(sent["phone"].as_str().unwrap_or_default().to_string()),
            Err(e) => {
                self.error = Some(e);
                Texted::Failed
            }
        });
    }

    /// "Verify with something else".
    #[cfg(test)]
    pub fn pick(&mut self) {
        self.go(Page::Pick);
    }

    fn go(&mut self, page: Page) {
        self.page = page;
        self.typed.clear();
        self.revealed = false;
        self.error = None;
        self.since = Instant::now();
    }

    /// The window, and what came of it in this frame. `main`: RustCord's own
    /// window, for the one Windows shows for a passkey.
    pub fn show(&mut self, ctx: &egui::Context, t: &Theme, main: isize, escape: bool) -> Turn {
        let mut turn = Turn::Stays;
        if self.page == Page::Text && self.text.is_none() {
            self.text = Some(Texted::Sending);
            turn = Turn::TextMe;
        }
        if let Some(answer) = self.passkey.as_ref().and_then(passkey::Asked::answer) {
            self.passkey = None;
            match answer {
                Ok(data) => turn = self.prove(data),
                Err(e) => {
                    log::warn!("verify: no passkey: {e}");
                    self.error = Some(tr(FAILED).to_string());
                }
            }
        }
        let mut close = escape;
        close |= super::guild_pages::modal_frame_on(ctx, t, ID, Order::Tooltip, WIDTH, |ui| {
            close |= head(ui, t, self.subtitle().as_deref());
            let sends = self.content(ui, t, &mut turn);
            if self.footer(ui, t, main) || sends {
                match self.page {
                    Page::Backup => self.go(Page::BackupCode),
                    Page::Passkey => self.ask_passkey(main),
                    Page::Elsewhere => {
                        ui.ctx()
                            .open_url(egui::OpenUrl::new_tab("https://discord.com/channels/@me"));
                        close = true;
                    }
                    _ => {
                        let data = self.typed.clone();
                        turn = self.prove(data);
                    }
                }
            }
        });
        lift(ctx, ID);
        if close {
            return Turn::Closed;
        }
        turn
    }

    fn prove(&mut self, data: String) -> Turn {
        self.busy = true;
        self.error = None;
        Turn::Proved(Proof::Verify {
            kind: self.page.kind().into(),
            data,
        })
    }

    fn ask_passkey(&mut self, main: isize) {
        self.error = None;
        let challenge = self.challenge.as_deref().unwrap_or_default();
        self.passkey = Some(passkey::ask(challenge, main));
    }

    fn subtitle(&self) -> Option<String> {
        match (self.page, &self.text) {
            (Page::Pick, _) => Some(tr("This extra step shows it's really you.").to_string()),
            (Page::Backup, _) => Some(tr("Slow down! Are you sure?").to_string()),
            (Page::Text, Some(Texted::To(phone))) => {
                let text =
                    "We've sent a message to {phoneNumber}.  Please enter the code you received.";
                Some(trf(text, &[("phoneNumber", phone)]))
            }
            (Page::Text, None | Some(Texted::Sending)) => Some(tr("Sending...").to_string()),
            _ => None,
        }
    }

    /// The page between its head and its buttons. True: Enter was pressed on
    /// something that can go to Discord.
    fn content(&mut self, ui: &mut Ui, t: &Theme, turn: &mut Turn) -> bool {
        if self.page == Page::Passkey && self.error.is_none() {
            ui.add_space(PAD);
            return false;
        }
        let mut sends = false;
        Frame::none().inner_margin(Margin::same(PAD)).show(ui, |ui| {
            ui.set_width(WIDTH - 2.0 * PAD);
            match self.page {
                Page::Pick => {
                    for page in self.ways.clone() {
                        if way_row(ui, t, page.label()).clicked() {
                            self.go(page);
                        }
                        ui.add_space(8.0);
                    }
                }
                Page::Passkey => {}
                Page::App => sends = self.field(ui, t, "Enter Discord Auth Code", "6-digit authentication code", None),
                Page::Text => {
                    let resend = Button::secondary("Resend SMS?").loading(matches!(self.text, Some(Texted::Sending)));
                    if self.text_field(ui, t, resend, &mut sends) {
                        self.text = Some(Texted::Sending);
                        self.error = None;
                        *turn = Turn::TextMe;
                    }
                }
                Page::Password => sends = self.field(ui, t, "Password", "", None),
                Page::Backup => {
                    paragraph(ui, t, tr("Backup codes can only be used one time each and are for emergency access to your account!"));
                    ui.add_space(20.0);
                    paragraph(ui, t, tr("If you have access to any of your other methods, select “Verify with something else” to go back."));
                    ui.add_space(20.0);
                    match self.left() {
                        0 => paragraph(ui, t, tr("If you do not have access to any other methods, use the other button below to proceed.")),
                        n => paragraph(ui, t, &trf("If you do not have access to any other methods, the button below will activate in {countdown} seconds.", &[("countdown", &n)])),
                    }
                }
                Page::BackupCode => sends = self.field(ui, t, "Enter Discord Backup Code", "8-digit backup code", None),
                Page::Elsewhere => paragraph(ui, t, tr("Discord wants a passkey or security key for this, which Discord Obsidian can't use on this device: make this change on discord.com.")),
            }
            if let Some(e) = &self.error {
                if self.page != Page::Passkey {
                    ui.add_space(8.0);
                }
                ui.add(egui::Label::new(RichText::new(e).size(14.0).color(t.danger)).wrap());
            }
        });
        sends && !self.busy && self.page.complete(&self.typed)
    }

    /// Seconds until the backup codes' button works.
    fn left(&self) -> u64 {
        SLOW_DOWN
            .saturating_sub(self.since.elapsed())
            .as_secs_f32()
            .ceil() as u64
    }

    /// The code from the phone, and the button that sends another. True when
    /// that was clicked; `sends`: Enter was pressed in the field.
    fn text_field(&mut self, ui: &mut Ui, t: &Theme, resend: Button, sends: &mut bool) -> bool {
        let room = resend.measure(ui) + 8.0;
        *sends = self.field(
            ui,
            t,
            "Enter Discord Auth Code",
            "6-digit authentication code",
            Some(room),
        );
        let bottom = ui.min_rect().right_bottom();
        let at = Rect::from_min_max(bottom - vec2(room - 8.0, Size::Md.height()), bottom);
        resend.show_at(ui, t, at, Id::new((ID, "resend"))).clicked()
    }

    /// Discord's text field under its label (`beside`: room it leaves on its
    /// right). True when Enter was pressed in it.
    fn field(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        label: &str,
        hint: &str,
        beside: Option<f32>,
    ) -> bool {
        ui.label(
            RichText::new(tr(label))
                .font(medium(16.0))
                .color(t.header_primary),
        );
        ui.add_space(8.0);
        let id = Id::new((ID, self.page));
        let secret = self.page == Page::Password;
        // (Before it takes what was typed: a dialog behind this window can ask for the keyboard in
        // every frame.)
        self.hold_keyboard(ui, id);
        let focused = ui.memory(|m| m.has_focus(id));
        let (rect, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), Size::Md.height()),
            Sense::hover(),
        );
        let rect = rect.with_max_x(rect.right() - beside.unwrap_or(0.0));
        let edge = match (&self.error, focused) {
            (Some(_), _) => t.danger,
            (None, true) => t.text_link,
            (None, false) => crate::style::overlay(0.2),
        };
        ui.painter()
            .rect(rect, 8.0, t.input_bg, Stroke::new(1.0_f32, edge));
        let eye =
            Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), vec2(24.0, 24.0));
        let text = rect.shrink2(vec2(12.0, 0.0));
        let text = if secret {
            text.with_max_x(eye.left() - 4.0)
        } else {
            text
        };
        let edit = TextEdit::singleline(&mut self.typed)
            .id(id)
            .frame(false)
            .password(secret && !self.revealed)
            // (Room to paste a code with spaces in it.)
            .char_limit(if secret { 128 } else { 32 })
            .hint_text(RichText::new(tr(hint)).color(t.text_muted))
            .font(FontId::proportional(16.0))
            .text_color(t.text_normal)
            .desired_width(text.width())
            .vertical_align(egui::Align::Center);
        let r = ui.add_enabled_ui(!self.busy, |ui| ui.put(text, edit)).inner;
        super::no_undo(ui.ctx(), id);
        super::a11y(&r, WidgetType::TextEdit, tr(label));
        if r.changed() {
            self.typed = self.page.clean(&self.typed);
            self.error = None;
        }
        if secret && reveal(ui, t, eye, self.revealed) {
            self.revealed = !self.revealed;
            r.request_focus();
        }
        let entered = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        // (Enter takes the keyboard from it.)
        self.hold_keyboard(ui, id);
        entered
    }

    /// The field has the keyboard, unless Tab has gone to one of the buttons.
    fn hold_keyboard(&self, ui: &Ui, field: Id) {
        if !self.busy && !super::checks::has_keyboard(ui.ctx()) {
            ui.memory_mut(|m| m.request_focus(field));
        }
    }

    /// "Verify with something else" and the page's own button, sharing the
    /// width. True when the latter was clicked.
    fn footer(&mut self, ui: &mut Ui, t: &Theme, main: isize) -> bool {
        let ready = self.page.complete(&self.typed);
        let own = match self.page {
            Page::Pick => return false,
            Page::Passkey => Button::primary("Authenticate with a passkey or security key")
                .loading(self.busy || self.passkey.is_some())
                .enabled(main != 0),
            Page::Backup => {
                Button::primary("I'm sure, use a backup code").enabled(self.left() == 0)
            }
            Page::Elsewhere => Button::primary("Open on discord.com"),
            _ => Button::primary("Confirm").enabled(ready).loading(self.busy),
        };
        let other = (self.ways.len() > 1).then(|| Button::secondary("Verify with something else"));
        let room = WIDTH - 2.0 * PAD;
        let half = (room - 8.0) / 2.0;
        // (Labels too long for half the width get a row each.)
        let stacked = other.is_some_and(|other| other.measure(ui).max(own.measure(ui)) > half);
        let rows = if stacked {
            2.0 * Size::Md.height() + 8.0
        } else {
            Size::Md.height()
        };
        let (foot, _) = ui.allocate_exact_size(vec2(WIDTH, rows + PAD), Sense::hover());
        let whole = Rect::from_min_size(foot.min + vec2(PAD, 0.0), vec2(room, Size::Md.height()));
        let (first, second) = match (other, stacked) {
            (None, _) => (whole, whole),
            (Some(_), true) => (whole, whole.translate(vec2(0.0, whole.height() + 8.0))),
            (Some(_), false) => {
                let first = Rect::from_min_size(whole.min, vec2(half, whole.height()));
                (first, first.translate(vec2(half + 8.0, 0.0)))
            }
        };
        if let Some(other) = other {
            if other
                .enabled(!self.busy)
                .show_at(ui, t, first, Id::new((ID, "other")))
                .clicked()
            {
                self.go(Page::Pick);
                return false;
            }
        }
        own.show_at(ui, t, second, Id::new((ID, "own"))).clicked()
    }
}

/// The title (24/30), the subtitle (20/24) 8 px under it, and the ✕ 12 px
/// from the corner. True when that was clicked.
fn head(ui: &mut Ui, t: &Theme, subtitle: Option<&str>) -> bool {
    let inner = WIDTH - 2.0 * PAD;
    let title = tr("Multi-Factor Authentication");
    let title = super::button::wrapped(
        ui,
        title,
        bold_font(24.0),
        30.0,
        t.header_primary,
        inner - 36.0,
    );
    let subtitle = subtitle.map(|text| {
        super::button::wrapped(ui, text, bold_font(20.0), 24.0, t.header_primary, inner)
    });
    let height = PAD + title.size().y + subtitle.as_ref().map_or(0.0, |text| 8.0 + text.size().y);
    let (rect, _) = ui.allocate_exact_size(vec2(WIDTH, height), Sense::hover());
    let at = rect.min + vec2(PAD, PAD);
    let under = at + vec2(0.0, title.size().y + 8.0);
    ui.painter().galley(at, title, t.header_primary);
    if let Some(subtitle) = subtitle {
        ui.painter().galley(under, subtitle, t.header_primary);
    }
    let x = Rect::from_min_size(
        pos2(rect.right() - 12.0 - 32.0, rect.top() + 12.0),
        vec2(32.0, 32.0),
    );
    let r = ui.interact(x, Id::new((ID, "close")), Sense::click());
    super::a11y(&r, WidgetType::Button, tr("Close"));
    if r.hovered() {
        ui.painter().rect_filled(x, 8.0, t.bg_hover);
    }
    let color = if r.hovered() {
        t.header_primary
    } else {
        t.interactive_normal
    };
    ui.painter().text(
        x.center(),
        Align2::CENTER_CENTER,
        icon::CLOSE,
        icon_font(14.0),
        color,
    );
    r.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// One of the ways in "Verify with something else".
fn way_row(ui: &mut Ui, t: &Theme, label: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
    super::a11y(&r, WidgetType::Button, tr(label));
    let p = ui.painter();
    p.rect(
        rect,
        8.0,
        t.bg_secondary_alt,
        Stroke::new(1.0_f32, t.border_subtle),
    );
    if r.is_pointer_button_down_on() || r.hovered() {
        let over = if r.is_pointer_button_down_on() {
            t.controls.active
        } else {
            t.bg_hover
        };
        p.rect_filled(rect, 8.0, over);
    }
    let left = pos2(rect.left() + 17.0, rect.center().y);
    p.text(
        left,
        Align2::LEFT_CENTER,
        tr(label),
        bold_font(16.0),
        t.header_primary,
    );
    let arrow = pos2(rect.right() - 27.0, rect.center().y);
    let arrow = Rect::from_center_size(arrow, vec2(20.0, 20.0));
    super::paint_icon(p, arrow, icon::CHEVRON_SMALL_RIGHT, t.interactive_normal);
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// The eye that shows and hides a password.
fn reveal(ui: &mut Ui, t: &Theme, at: Rect, revealed: bool) -> bool {
    let r = ui.interact(at, Id::new((ID, "eye")), Sense::click());
    let name = if revealed {
        "Hide password"
    } else {
        "Show password"
    };
    super::a11y(&r, WidgetType::Button, tr(name));
    let color = if r.hovered() {
        t.interactive_hover
    } else {
        t.interactive_normal
    };
    let glyph = if revealed { icon::EYE_SLASH } else { icon::EYE };
    super::paint_icon(ui.painter(), at.shrink(3.0), glyph, color);
    r.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn paragraph(ui: &mut Ui, t: &Theme, text: &str) {
    let color: Color32 = t.text_normal;
    ui.add(egui::Label::new(RichText::new(text).size(16.0).color(color)).wrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn way(kind: &str) -> Way {
        Way {
            kind: kind.into(),
            challenge: None,
        }
    }

    #[test]
    fn codes_drop_their_grouping_but_passwords_do_not() {
        assert_eq!(Page::App.clean(" 123 456 "), "123456");
        assert_eq!(Page::App.clean("1234567"), "123456");
        assert_eq!(Page::BackupCode.clean("abcd-1234"), "abcd1234");
        assert_eq!(Page::Password.clean(" pass word "), " pass word ");
        assert!(Page::Text.complete("123456") && !Page::Text.complete("12345"));
        assert!(Page::Password.complete("a") && !Page::Password.complete(""));
    }

    #[test]
    fn it_opens_on_discords_first_way_that_works_here() {
        let prompt = VerifyPrompt::new(&[way("carrier_pigeon"), way("totp"), way("sms")]);
        assert_eq!((prompt.page, prompt.ways.len()), (Page::App, 2));
        assert_eq!(
            VerifyPrompt::new(&[way("carrier_pigeon")]).page,
            Page::Elsewhere
        );
        // Every way goes back to Discord under the name it came with.
        for kind in ["totp", "sms", "password", "backup"] {
            assert_eq!(Page::of(&way(kind)).unwrap().kind(), kind);
        }
        assert_eq!(Page::BackupCode.kind(), "backup");
    }

    #[test]
    fn another_ticket_can_come_with_other_ways() {
        let anew = |kinds: &[&str]| Wanted::Verify {
            ticket: "t2".into(),
            ways: kinds.iter().map(|kind| way(kind)).collect(),
        };
        let mut prompt = VerifyPrompt::new(&[way("totp"), way("sms")]);
        prompt.go(Page::Text);
        prompt.renew(&anew(&["sms", "backup"]));
        assert_eq!(prompt.page, Page::Text);
        assert_eq!(prompt.ways, [Page::Text, Page::Backup]);
        prompt.go(Page::BackupCode);
        prompt.renew(&anew(&["sms", "backup"]));
        assert_eq!(prompt.page, Page::BackupCode);
        prompt.renew(&anew(&["password"]));
        assert_eq!(prompt.page, Page::Password);
    }

    #[test]
    fn a_wrong_code_goes_and_the_password_stays() {
        let mut prompt = VerifyPrompt::new(&[way("totp"), way("password")]);
        prompt.typed = "123456".into();
        assert!(matches!(prompt.prove("123456".into()), Turn::Proved(_)) && prompt.busy);
        prompt.refused("Invalid two-factor code".into());
        assert_eq!((prompt.busy, prompt.typed.as_str()), (false, ""));
        prompt.go(Page::Password);
        assert_eq!(prompt.error, None);
        prompt.typed = "hunter2".into();
        prompt.refused("Password does not match.".into());
        assert_eq!(prompt.typed, "hunter2");
    }
}
