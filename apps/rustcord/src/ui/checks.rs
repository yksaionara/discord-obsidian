//! What Discord wants done before it takes a request, whatever the request is
//! (see `discord::checks`): a captcha (`captcha.rs`) or a sign that it's you
//! (`verify.rs`). The request waits while its window is up, above everything
//! else, as in Discord's own client. And the window that says an account or a
//! server is limited.
//!
//! What is typed while one of these windows is up is for it alone: they come
//! by themselves, and a code or a password must not end up in the chat.

use super::button::{Alert, Button};
use super::captcha::CaptchaPrompt;
use super::lock_window::Risky;
use super::verify::VerifyPrompt;
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use discord::checks::{Check, Limit, News, Proof, Request, Wanted};
use eframe::egui::{Context, Event, Id, Key, LayerId, Modifiers, Order};
use reqwest::Method;
use serde_json::json;
use std::time::{Duration, Instant};

const LIMITED: &str = "limited";
/// The windows' layers.
const LAYERS: [&str; 3] = [super::captcha::ID, super::verify::ID, LIMITED];
/// How long nothing may be typed before the keyboard is the chat's again,
/// once a window has gone by itself.
const REST: Duration = Duration::from_millis(500);
/// How long a limit isn't told again after somebody has read about it: requests
/// that nobody made by hand are refused as well.
const TOLD: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Checks {
    /// The requests that wait, each with its window. One shows at a time.
    open: Vec<(Check, Window)>,
    /// Discord refused something because of this: its window is up.
    limited: Option<Limit>,
    /// The one whose window was closed last, and when.
    told: Option<(Limit, Instant)>,
    /// What was typed in this frame, for the window that is up.
    keys: Vec<Event>,
    /// What had the keyboard before there was a window.
    behind: Option<Id>,
    /// A window has gone by itself, and whoever typed in it may not have seen
    /// that yet: until then nobody gets what is typed.
    resting: Option<Instant>,
    /// Dev aid: what `pretend_check`'s windows were answered.
    pretended: Option<(u64, Answers)>,
}

type Answers = tokio::sync::mpsc::UnboundedReceiver<(Proof, Option<Request>)>;

enum Window {
    Captcha(CaptchaPrompt),
    Verify(VerifyPrompt),
}

/// What came of a window in a frame.
pub(super) enum Turn {
    Stays,
    /// The person closed it: the request isn't sent again.
    Closed,
    Proved(Proof),
    /// Discord is to send a code to the person's phone.
    TextMe,
}

fn up_id() -> Id {
    Id::new("checks_up")
}

/// One of these windows is up: what is open behind it leaves clicks and the
/// keyboard to it.
pub(super) fn in_front(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp(up_id())).unwrap_or(false)
}

/// Takes what was typed out of this frame.
fn take_keys(ctx: &Context) -> Vec<Event> {
    let typed = |event: &Event| {
        matches!(
            event,
            Event::Key { .. }
                | Event::Text(_)
                | Event::Ime(_)
                | Event::Paste(_)
                | Event::Copy
                | Event::Cut
        )
    };
    ctx.input_mut(|i| {
        let events = std::mem::take(&mut i.events).into_iter();
        let (keys, others) = events.partition(typed);
        i.events = others;
        keys
    })
}

/// Something in one of these windows has the keyboard.
pub(super) fn has_keyboard(ctx: &Context) -> bool {
    let focused = ctx.memory(|m| m.focused());
    let layer = focused
        .and_then(|id| ctx.read_response(id))
        .map(|r| r.layer_id);
    layer.is_some_and(|layer| LAYERS.iter().any(|id| layer == layer_of(id)))
}

fn layer_of(id: &str) -> LayerId {
    LayerId::new(Order::Tooltip, Id::new(id))
}

/// Tab goes into the window that is up, past everything behind it.
fn tab_into_window(ctx: &Context) {
    if has_keyboard(ctx) || !ctx.input(|i| i.key_pressed(Key::Tab)) {
        return;
    }
    let first = ctx.viewport(|v| {
        let mut widgets = LAYERS
            .iter()
            .flat_map(|id| v.this_pass.widgets.get_layer(layer_of(id)));
        widgets
            .find(|w| w.enabled && w.sense.focusable)
            .map(|w| w.id)
    });
    if let Some(id) = first {
        ctx.memory_mut(|m| m.request_focus(id));
    }
}

/// Keep the dialog `id` above the others on its level, those that lift
/// themselves included.
pub(super) fn lift(ctx: &Context, id: &str) {
    ctx.move_to_top(LayerId::new(Order::Tooltip, Id::new((id, "dim"))));
}

impl Checks {
    pub fn is_up(&self) -> bool {
        !self.open.is_empty() || self.limited.is_some()
    }

    /// A captcha's web page is open.
    pub fn page_open(&self) -> bool {
        self.open
            .iter()
            .any(|(_, window)| matches!(window, Window::Captcha(prompt) if prompt.page_open()))
    }

    /// The one that shows. Captchas go first: a verification can want one
    /// itself, for the code it has sent to your phone.
    fn front(&self) -> Option<usize> {
        let captcha = self
            .open
            .iter()
            .position(|(_, window)| matches!(window, Window::Captcha(_)));
        captcha.or((!self.open.is_empty()).then_some(0))
    }

    /// The start of a frame, before anything takes a key.
    fn first(&mut self, ctx: &Context) {
        let waiting = self.open.len();
        self.open.retain(|(check, _)| !check.is_over());
        if self.open.len() < waiting {
            self.resting = Some(Instant::now() + REST);
        }
        let (up, was_up) = (self.is_up(), in_front(ctx));
        if up != was_up {
            ctx.data_mut(|d| d.insert_temp(up_id(), up));
            // (It would take the first digit of a code.)
            crate::keybinds::stop_recording(ctx);
        }
        if up {
            if !has_keyboard(ctx) {
                ctx.memory_mut(|m| m.stop_text_input());
            }
            self.keys = take_keys(ctx);
            return;
        }
        if !was_up {
            self.behind = ctx.memory(|m| m.focused());
        } else if let Some(id) = self.behind.take() {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        if self.resting.is_some_and(|until| Instant::now() >= until) {
            self.resting = None;
        }
        if self.resting.is_some() && !take_keys(ctx).is_empty() {
            self.resting = Some(Instant::now() + REST);
        }
    }

    /// Discord refused something because of `limit`.
    fn limit(&mut self, limit: Limit) {
        let told = |(last, at): (Limit, Instant)| last == limit && at.elapsed() < TOLD;
        if !self.told.is_some_and(told) {
            self.limited.get_or_insert(limit);
        }
    }

    /// Its window was closed.
    fn limit_read(&mut self) {
        self.told = self.limited.take().map(|limit| (limit, Instant::now()));
    }

    /// Gives the window that is up what was typed for it: none of it in its
    /// first frame, before anybody has seen it. True: Escape was pressed.
    fn give_keys(&mut self, ctx: &Context) -> bool {
        let keys = std::mem::take(&mut self.keys);
        if !in_front(ctx) {
            take_keys(ctx);
            return false;
        }
        ctx.input_mut(|i| {
            i.events.extend(keys);
            i.consume_key(Modifiers::NONE, Key::Escape)
        })
    }
}

/// What Discord has ended logins right after, if `request` is such a thing.
fn risky(request: &Request) -> Option<Risky> {
    let path = request.path.split('?').next().unwrap_or_default();
    if path.starts_with("/users/@me/relationships") && request.method != Method::DELETE {
        let blocks = request.body.as_ref().is_some_and(|body| body["type"] == 2);
        return Some(if blocks {
            Risky::Block
        } else {
            Risky::FriendRequest
        });
    }
    let joins = path.starts_with("/invites/") && request.method == Method::POST
        || path.ends_with("/members/@me") && request.method == Method::PUT;
    joins.then_some(Risky::Join)
}

fn text_tag(check: &Check) -> String {
    format!("verify:sms:{}", check.id)
}

impl RustCord {
    pub(crate) fn check_news(&mut self, news: News) {
        match news {
            News::Asked(check) => {
                let window = match &check.wanted {
                    Wanted::Captcha(wanted) => Window::Captcha(CaptchaPrompt::new(wanted, &check)),
                    Wanted::Verify { ways, .. } => Window::Verify(VerifyPrompt::new(ways)),
                };
                self.checks.open.push((check, window));
            }
            News::Refused { id, why, wanted } => {
                let open = &mut self.checks.open;
                let asked = open.iter_mut().find(|(check, _)| check.id == id);
                if let Some((check, Window::Verify(prompt))) = asked {
                    if let Some(wanted @ Wanted::Verify { .. }) = wanted {
                        check.wanted = wanted;
                        prompt.renew(&check.wanted);
                    }
                    prompt.refused(why);
                }
            }
            News::Limited(limit) => self.checks.limit(limit),
        }
    }

    /// The start of a frame, before anything takes a key.
    pub(crate) fn checks_first(&mut self, ctx: &Context) {
        self.pretended_answers();
        self.checks.first(ctx);
    }

    /// The window that is up, if any. Nothing after it in the frame gets what
    /// was typed.
    pub(crate) fn checks_ui(&mut self, ctx: &Context, frame: &eframe::Frame) {
        if !self.checks.is_up() {
            return;
        }
        let escape = self.checks.give_keys(ctx);
        match self.checks.front() {
            Some(at) => self.check_ui(ctx, frame, at, escape),
            None => self.limited_ui(ctx, escape),
        }
        tab_into_window(ctx);
        take_keys(ctx);
    }

    fn check_ui(&mut self, ctx: &Context, frame: &eframe::Frame, at: usize, escape: bool) {
        // (Neither a captcha's page nor the end of a request wakes egui.)
        ctx.request_repaint_after(Duration::from_millis(200));
        let (check, mut window) = self.checks.open.remove(at);
        let turn = match &mut window {
            Window::Captcha(prompt) => prompt.show(ctx, frame, &self.theme, escape),
            Window::Verify(prompt) => {
                if let Some(answer) = self.api_take(&text_tag(&check)) {
                    prompt.texted(answer);
                }
                prompt.show(ctx, &self.theme, self.main_window(), escape)
            }
        };
        match turn {
            Turn::Stays => self.checks.open.insert(at, (check, window)),
            Turn::Closed => log::info!("checks: the window was closed"),
            Turn::TextMe => {
                if let Wanted::Verify { ticket, .. } = &check.wanted {
                    self.api(
                        &text_tag(&check),
                        Method::POST,
                        "/auth/mfa/sms/send",
                        Some(json!({ "ticket": ticket })),
                    );
                }
                self.checks.open.insert(at, (check, window));
            }
            Turn::Proved(proof) => {
                if let Some(what) = risky(&check.request) {
                    self.did_risky(what);
                }
                // (None: it is of no use any more.)
                let Some(request) = self.after_waiting(check.request.clone()) else {
                    return;
                };
                check.prove_for(proof, Some(request));
                // (A captcha is done with; a code can be wrong.)
                if matches!(window, Window::Verify(_)) {
                    self.checks.open.insert(at, (check, window));
                }
            }
        }
    }

    /// "Your account has limited access", or a server's features have been
    /// taken away for a while, as Discord's client says it.
    fn limited_ui(&mut self, ctx: &Context, escape: bool) {
        let Some(limit) = &self.checks.limited else {
            return;
        };
        let (title, text) = match limit {
            Limit::Account => (
                "Your account has limited access",
                tr("Discord has limited your access to some features. Please check for system messages from Discord with more information.").to_string(),
            ),
            Limit::Server(guild) => (
                "This server's features are limited",
                match guild.and_then(|guild| self.store.guilds.get(&guild)) {
                    Some(guild) => trf(
                        "{guildName} has temporarily lost access to some Discord features because it broke Discord's rules for servers. Please see the [Help Center]($link) for more information.",
                        &[("guildName", &guild.guild.name)],
                    ),
                    None => tr("This server has temporarily lost access to some Discord features because it broke Discord's rules for servers. Please see the [Help Center]($link) for more information.").to_string(),
                },
            ),
        };
        let okay = Button::primary("Okay");
        let links = [("$link", super::account_alerts::ABOUT_LIMITS)];
        let alert = Alert::new(LIMITED, tr(title), okay)
            .subtitle(&text)
            .links(&links)
            .order(Order::Tooltip)
            .alone();
        let answer = alert.show(ctx, &self.theme, |_| {});
        lift(ctx, LIMITED);
        if answer.confirm || answer.cancel || escape {
            self.checks.limit_read();
        }
    }

    /// Dev aid (`RUSTCORD_DEV_VIEW`): one of the windows, for a request nobody
    /// made. Nothing goes to Discord; 123456 is the right code.
    pub(crate) fn pretend_check(&mut self, what: &str) {
        // (The services' public keys for tests: solved without a puzzle.)
        let captcha = |service: &str, sitekey: &str| {
            Wanted::Captcha(
                json!({ "captcha_service": service, "captcha_sitekey": sitekey, "should_serve_invisible": what == "captcha-invisible" }),
            )
        };
        let way = |kind: &str| discord::checks::Way {
            kind: kind.into(),
            challenge: None,
        };
        let (wanted, path) = match what {
            "limited" => return self.check_news(News::Limited(Limit::Account)),
            "limited-server" => {
                return self.check_news(News::Limited(Limit::Server(self.current_guild)))
            }
            "captcha-turnstile" => (
                captcha("turnstile", "1x00000000000000000000AA"),
                "/channels/1/messages",
            ),
            "captcha-recaptcha" => (
                captcha("recaptcha", "6LeIxAcTAAAAAJcZVRqyHh71UMIEGNQ_MXjiZKhI"),
                "/channels/1/messages",
            ),
            "captcha-unknown" => (captcha("another", "1"), "/invites/rustcord"),
            "verify" => (
                Wanted::Verify {
                    ticket: String::new(),
                    ways: ["totp", "sms", "backup", "password"].map(way).into(),
                },
                "/guilds/1/vanity-url",
            ),
            "verify-passkey" => (
                Wanted::Verify {
                    ticket: String::new(),
                    ways: ["webauthn", "totp"].map(way).into(),
                },
                "/guilds/1/vanity-url",
            ),
            "verify-password" => (
                Wanted::Verify {
                    ticket: String::new(),
                    ways: vec![way("password")],
                },
                "/guilds/1/vanity-url",
            ),
            _ => (
                captcha("hcaptcha", "10000000-ffff-ffff-ffff-000000000001"),
                "/users/@me/relationships/1",
            ),
        };
        let (check, answers) = Check::alone(wanted, Method::POST, path);
        self.checks.pretended = Some((check.id, answers));
        self.check_news(News::Asked(check));
    }

    fn pretended_answers(&mut self) {
        let Some((id, answers)) = &mut self.checks.pretended else {
            return;
        };
        let (id, answer) = (*id, answers.try_recv());
        match answer {
            Ok((Proof::Verify { data, .. }, _)) if data != "123456" => {
                self.check_news(News::Refused {
                    id,
                    why: "Invalid two-factor code".into(),
                    wanted: None,
                })
            }
            Ok(_) => {
                self.checks.pretended = None;
                self.toast(tr("Captcha solved (test)."), false);
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Theme;
    use discord::checks::Way;
    use eframe::egui::{vec2, CentralPanel, Pos2, RawInput, Rect, TextEdit};

    /// A chat, and the windows over it.
    struct App {
        ctx: Context,
        checks: Checks,
        chat: String,
        /// How many times Enter was pressed in the chat.
        sent: u32,
        /// What the last window was used for.
        proved: Vec<String>,
        /// The chat asks for the keyboard in every frame, as some dialogs do.
        greedy: bool,
    }

    impl App {
        fn new() -> Self {
            let ctx = Context::default();
            crate::style::install_fonts(&ctx);
            let mut app = Self {
                ctx,
                checks: Checks::default(),
                chat: String::new(),
                sent: 0,
                proved: Vec::new(),
                greedy: false,
            };
            app.frame(vec![]);
            app.frame(vec![]);
            app
        }

        fn frame(&mut self, events: Vec<Event>) {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0)));
            let input = RawInput {
                screen_rect,
                events,
                ..Default::default()
            };
            let (ctx, t) = (self.ctx.clone(), Theme::default());
            let _ = ctx.run(input, |ctx| {
                self.checks.first(ctx);
                CentralPanel::default().show(ctx, |ui| {
                    let chat = TextEdit::singleline(&mut self.chat).id(Id::new("chat"));
                    let r = ui.add(chat);
                    self.sent += u32::from(ui.input(|i| i.key_pressed(Key::Enter)));
                    if self.greedy || ui.memory(|m| m.focused().is_none()) {
                        r.request_focus();
                    }
                });
                if !self.checks.is_up() {
                    return;
                }
                let escape = self.checks.give_keys(ctx);
                let (_, Window::Verify(prompt)) = &mut self.checks.open[0] else {
                    panic!()
                };
                match prompt.show(ctx, &t, 0, escape) {
                    Turn::Proved(Proof::Verify { data, .. }) => self.proved.push(data),
                    Turn::Closed => drop(self.checks.open.remove(0)),
                    _ => {}
                }
                tab_into_window(ctx);
                take_keys(ctx);
            });
        }

        /// A window comes up. The request waits for as long as the answer is kept.
        fn ask(&mut self, ways: &[&str]) -> Answers {
            let way = |kind: &&str| Way {
                kind: kind.to_string(),
                challenge: None,
            };
            let ways: Vec<Way> = ways.iter().map(way).collect();
            let window = Window::Verify(VerifyPrompt::new(&ways));
            let ticket = String::new();
            let wanted = Wanted::Verify { ticket, ways };
            let (check, answers) = Check::alone(wanted, Method::POST, "/a");
            self.checks.open.push((check, window));
            answers
        }
    }

    fn typed(text: &str) -> Event {
        Event::Text(text.into())
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn enter() -> Event {
        key(Key::Enter, Modifiers::NONE)
    }

    #[test]
    fn what_is_typed_for_a_window_never_reaches_the_chat() {
        let mut app = App::new();
        app.frame(vec![typed("hel")]);
        assert_eq!(app.chat, "hel");
        // The window comes in the middle of a message: the first letters after
        // that are nobody's, the code is its own.
        let answers = app.ask(&["totp"]);
        app.frame(vec![]);
        app.frame(vec![typed("1234")]);
        app.frame(vec![typed("56"), enter()]);
        assert_eq!(app.proved, ["123456"]);
        // Discord looks at it, and Enter is pressed once more, also when the
        // window has just gone.
        app.frame(vec![typed("7"), enter()]);
        drop(answers);
        app.frame(vec![typed("8"), enter()]);
        app.frame(vec![enter()]);
        assert!(!app.checks.is_up());
        assert_eq!(
            (app.chat.as_str(), app.sent, app.proved.len()),
            ("hel", 0, 1)
        );
        // After a moment the chat has the keyboard again.
        std::thread::sleep(REST + Duration::from_millis(50));
        app.frame(vec![typed("lo")]);
        app.frame(vec![enter()]);
        assert_eq!((app.chat.as_str(), app.sent), ("hello", 1));
    }

    #[test]
    fn a_window_closed_by_hand_gives_the_keyboard_back_at_once() {
        let mut app = App::new();
        let _answers = app.ask(&["totp"]);
        app.frame(vec![]);
        app.frame(vec![typed("12"), key(Key::Escape, Modifiers::NONE)]);
        assert!(!app.checks.is_up() && app.proved.is_empty());
        app.frame(vec![]);
        app.frame(vec![typed("hi")]);
        assert_eq!(app.chat, "hi");
    }

    #[test]
    fn a_dialog_that_wants_the_keyboard_all_the_time_does_not_get_it() {
        let mut app = App::new();
        app.greedy = true;
        let _answers = app.ask(&["totp"]);
        app.frame(vec![]);
        for part in ["12", "34", "56"] {
            app.frame(vec![typed(part)]);
        }
        app.frame(vec![enter()]);
        assert_eq!(
            (app.proved.as_slice(), app.chat.as_str()),
            (&["123456".to_string()][..], "")
        );
    }

    #[test]
    fn a_limit_is_told_once_in_a_while() {
        let mut checks = Checks::default();
        checks.limit(Limit::Account);
        // (Another one doesn't take its place.)
        checks.limit(Limit::Server(None));
        assert_eq!(checks.limited, Some(Limit::Account));
        checks.limit_read();
        checks.limit(Limit::Account);
        assert!(!checks.is_up());
        checks.limit(Limit::Server(None));
        assert_eq!(checks.limited, Some(Limit::Server(None)));
        checks.limit_read();
        checks.told = checks.told.map(|(limit, at)| (limit, at - TOLD));
        checks.limit(Limit::Server(None));
        assert!(checks.is_up());
    }

    #[test]
    fn a_password_does_not_come_back() {
        let mut app = App::new();
        let undo = || key(Key::Z, Modifiers::COMMAND);
        let first = app.ask(&["password"]);
        app.frame(vec![]);
        app.frame(vec![typed("hunter2")]);
        std::thread::sleep(Duration::from_millis(20));
        app.frame(vec![typed("!")]);
        drop(first);
        app.frame(vec![]);
        let _second = app.ask(&["password"]);
        app.frame(vec![]);
        app.frame(vec![undo()]);
        app.frame(vec![undo(), enter()]);
        app.frame(vec![typed("x"), enter()]);
        assert_eq!(app.proved, ["x"]);
    }

    /// (The list of ways has no field that takes the keyboard.)
    #[test]
    fn tab_goes_into_the_window() {
        let mut app = App::new();
        let _answers = app.ask(&["totp", "password"]);
        app.frame(vec![]);
        let Window::Verify(prompt) = &mut app.checks.open[0].1 else {
            panic!()
        };
        prompt.pick();
        app.frame(vec![]);
        app.frame(vec![]);
        assert!(!has_keyboard(&app.ctx));
        for _ in 0..3 {
            app.frame(vec![key(Key::Tab, Modifiers::NONE)]);
            app.frame(vec![]);
            assert!(has_keyboard(&app.ctx));
        }
    }

    #[test]
    fn what_discord_locks_accounts_after_is_told_from_the_request() {
        let request = |method: Method, path: &str, body: serde_json::Value| Request {
            method,
            path: path.into(),
            body: Some(body),
        };
        let of = |method: Method, path: &str, body| risky(&request(method, path, body));
        assert_eq!(
            of(Method::PUT, "/users/@me/relationships/7", json!({})),
            Some(Risky::FriendRequest)
        );
        assert_eq!(
            of(
                Method::POST,
                "/users/@me/relationships",
                json!({ "username": "a" })
            ),
            Some(Risky::FriendRequest)
        );
        assert_eq!(
            of(
                Method::PUT,
                "/users/@me/relationships/7",
                json!({ "type": 2 })
            ),
            Some(Risky::Block)
        );
        assert_eq!(
            of(Method::DELETE, "/users/@me/relationships/7", json!({})),
            None
        );
        assert_eq!(
            of(Method::POST, "/invites/rustcord", json!({})),
            Some(Risky::Join)
        );
        assert_eq!(
            of(Method::PUT, "/guilds/7/members/@me?lurker=false", json!({})),
            Some(Risky::Join)
        );
        assert_eq!(
            of(
                Method::PATCH,
                "/guilds/7/members/@me",
                json!({ "nick": "a" })
            ),
            None
        );
        assert_eq!(of(Method::POST, "/channels/7/messages", json!({})), None);
    }
}
