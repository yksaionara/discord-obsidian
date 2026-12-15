//! The login screen: Discord's real login page in an embedded webview
//! (WebView2 on Windows). Adapted from Serein's `LoginView`
//! (crates/platform/src/lib.rs), MIT OR Apache-2.0.
//!
//! The page is incognito (nothing persists), navigation is locked to
//! discord.com and hCaptcha, links that lead elsewhere open in the browser,
//! downloads are refused, and the token only comes back over IPC messages
//! carrying a random per-session prefix.
//!
//! The page's requests to Discord's API are RustCord's: the page passes each
//! one on over IPC, RustCord makes it on its own connection to discord.com
//! (`discord::http::page_request`) and the answer goes back to the page with
//! [`LoginView::deliver_answers`]. So Discord hands the login to the client
//! that then uses it, not to the page's browser engine (#153). An answer that
//! carries the login is read here and never reaches the page.

use eframe::egui;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::raw_window_handle::HasWindowHandle;
use wry::{WebView, WebViewBuilder};

/// The biggest request the page may pass on (a captcha's answer and a login
/// form are a few KB; `login-handoff.js` keeps to the same limit).
const MAX_PAGE_REQUEST: usize = 256 * 1024;
/// The page's requests under way at once (it makes a handful).
const MAX_IN_FLIGHT: usize = 24;
/// Answers handed to the page per frame (the rest in the next one).
const ANSWERS_PER_FRAME: usize = 16;
/// Replies waiting for a frame, at most: past that (the page asking far too
/// much at once) a reply is dropped, and the page's request times out.
const MAX_QUEUED: usize = 2 * MAX_IN_FLIGHT;

/// A request the page passes on, and the name its answer goes back under
/// (the page load's random tag and a number).
#[derive(serde::Deserialize)]
struct PageCall {
    id: String,
    #[serde(flatten)]
    request: discord::http::PageRequest,
}

/// What goes back to the page for one of its requests.
enum Reply {
    Answer(discord::http::PageAnswer),
    /// It failed, as a browser's request does when it can't reach the site.
    Failed,
    /// It signed in: the login is RustCord's, and the page gets no answer.
    Held,
}

/// An answer on its way to the page: the request's name, what goes back,
/// and the request's slot.
type Queued = (String, Reply, Option<Slot>);

/// One of the [`MAX_IN_FLIGHT`] places for the page's requests. It is held
/// until the request's answer has reached the page, or been dropped, so
/// answers waiting for a frame count too.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(count: &Arc<AtomicUsize>) -> Option<Self> {
        if count.fetch_add(1, Ordering::AcqRel) >= MAX_IN_FLIGHT {
            count.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(count.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The page's requests, and whether it may still make any. A request is
/// named by the tag of the page load that made it and a number.
struct Calls {
    /// Until the login is RustCord's or the page is retired. Whoever closes
    /// it has the login: there is one, the first.
    open: bool,
    /// The page load whose requests count. Each load names itself first, so
    /// nothing an earlier one asked for is made or answered, nor a login it
    /// started taken.
    page: String,
    /// This load's requests under way, each with the flag it goes out on.
    /// One the page gives up on (aborted, timed out, opened again) leaves:
    /// it doesn't go out if it hasn't yet, and its answer goes nowhere, a
    /// sign-in's included. (Each holds a [`Slot`], so there are few.)
    active: HashMap<String, Arc<AtomicBool>>,
}

impl Default for Calls {
    fn default() -> Self {
        Self { open: true, page: String::new(), active: HashMap::new() }
    }
}

impl Calls {
    fn page_loaded(&mut self, tag: &str) {
        self.page = tag.to_string();
        self.stop_all();
    }

    /// The page may ask for nothing more. Whether it could until now (so
    /// whether the login that closes it is the first).
    fn close(&mut self) -> bool {
        self.stop_all();
        std::mem::replace(&mut self.open, false)
    }

    fn stop_all(&mut self) {
        for (_, go) in self.active.drain() {
            go.store(false, Ordering::Release);
        }
    }

    /// A request of this page load going out: the flag it goes out on. None
    /// for an earlier load's, or a name already in use.
    fn start(&mut self, id: &str) -> Option<Arc<AtomicBool>> {
        let ours = !self.page.is_empty() && id.split_once('-').is_some_and(|(tag, _)| tag == self.page);
        if !self.open || !ours || self.active.contains_key(id) {
            return None;
        }
        let go = Arc::new(AtomicBool::new(true));
        self.active.insert(id.to_string(), go.clone());
        Some(go)
    }

    fn cancel(&mut self, id: &str) {
        if let Some(go) = self.active.remove(id) {
            go.store(false, Ordering::Release);
        }
    }

    /// Whether `id`'s answer is still the page's (and it leaves the list).
    fn finish(&mut self, id: &str) -> bool {
        self.active.remove(id).is_some()
    }
}

/// Valid request names: a page load's tag, a dash and a number.
fn call_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Where a request's answer goes, and what it may do there.
#[derive(Clone)]
struct Answers {
    send: SyncSender<Queued>,
    tokens: SyncSender<String>,
    calls: Arc<Mutex<Calls>>,
    in_flight: Arc<AtomicUsize>,
    ctx: egui::Context,
}

impl Answers {
    /// (It never blocks: see [`MAX_QUEUED`].)
    fn reply(&self, id: String, reply: Reply, slot: Option<Slot>) {
        if self.send.try_send((id, reply, slot)).is_ok() {
            self.ctx.request_repaint();
        }
    }

    /// Discord answered the page's request to `url`.
    fn answered(&self, id: String, url: &str, slot: Slot, answer: Result<discord::http::PageAnswer, String>) {
        // (Read before the lock: an answer can be a few MB.)
        let login = answer.as_ref().ok().and_then(|a| a.login(url));
        let answer = answer.map(|a| if login.is_some() { a } else { a.for_page(url) });
        let reply = {
            let Ok(mut calls) = self.calls.lock() else { return };
            // Whether the page still wants the answer, and the login if it
            // is one, are settled under one lock: a request the page gave
            // up on can't sign in, nor one an earlier load of it made.
            if !calls.finish(&id) {
                return;
            }
            match (answer, login) {
                (Ok(_), Some(login)) => {
                    calls.close();
                    if let Some(locale) = &login.locale {
                        // (Before the login itself goes: its requests carry it.)
                        discord::http::set_account_locale(locale);
                    }
                    if !login.required_actions.is_empty() {
                        log::info!("login page: Discord's login answer lists required actions: {}", login.required_actions.join(", "));
                    }
                    log::info!("login page: signed in (login answer)");
                    let _ = self.tokens.try_send(login.token);
                    Reply::Held
                }
                (Ok(a), None) => Reply::Answer(a),
                (Err(e), _) => {
                    log::info!("login page: a request failed: {e}");
                    Reply::Failed
                }
            }
        };
        self.reply(id, reply, Some(slot));
    }
}

pub struct LoginView {
    view: WebView,
    tokens: Receiver<String>,
    /// Problems the page reports that need the person's attention.
    notes: Receiver<String>,
    /// Links on the page that lead away from Discord: for the browser.
    links: Receiver<String>,
    /// Answers to the page's requests, on their way back to it.
    answers: Receiver<Queued>,
    /// The page's function that takes them (a random name, per page).
    answer_fn: String,
    /// See [`Calls`].
    calls: Arc<Mutex<Calls>>,
    ctx: egui::Context,
}

fn https_host(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    (url.scheme() == "https" && url.username().is_empty() && url.password().is_none())
        .then(|| url.host_str().map(str::to_ascii_lowercase))
        .flatten()
}

fn discord_origin(value: &str) -> bool {
    https_host(value).as_deref() == Some("discord.com")
}

fn allowed_navigation(value: &str) -> bool {
    match https_host(value) {
        Some(h) => h == "discord.com" || h == "hcaptcha.com" || h.ends_with(".hcaptcha.com"),
        None => value == "about:blank",
    }
}

/// Scheme + host + path, without query strings or fragments (which can carry
/// secrets): the only form of a page's address that goes to the log or the screen.
pub fn short(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => format!("{}://{}{}", u.scheme(), u.host_str().unwrap_or(""), u.path()).chars().take(120).collect(),
        Err(_) => url.split(['?', '#']).next().unwrap_or("").chars().take(60).collect(),
    }
}

fn bounds(rect: egui::Rect, pixels_per_point: f32) -> wry::Rect {
    wry::Rect {
        position: PhysicalPosition::new((rect.left() * pixels_per_point) as i32, (rect.top() * pixels_per_point) as i32).into(),
        size: PhysicalSize::new((rect.width() * pixels_per_point) as u32, (rect.height() * pixels_per_point) as u32).into(),
    }
}

impl LoginView {
    /// `background` shows until the page draws (no white flash). Anything the
    /// page sends wakes `ctx`, so a login is picked up at once. `proxy` makes
    /// the page's requests to Discord's API (see the module's doc), as long
    /// as the flag it gets stays set.
    pub fn open(
        parent: &impl HasWindowHandle,
        ctx: &egui::Context,
        rect: egui::Rect,
        pixels_per_point: f32,
        background: egui::Color32,
        proxy: impl Fn(discord::http::PageRequest, Arc<AtomicBool>, crate::backend::PageReply) + 'static,
    ) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        crate::linux::web_pages_available()?;
        let (send, tokens) = sync_channel(1);
        let (send_note, notes) = sync_channel(16);
        let (send_link, links) = sync_channel(8);
        let (send_answer, answers) = sync_channel(MAX_QUEUED);
        let random_hex = |bytes: usize| (0..bytes).map(|_| format!("{:02x}", rand::random::<u8>())).collect::<String>();
        let capability = random_hex(32) + ":";
        let answer_fn = format!("__rustcord_{}", random_hex(12));
        let (diag_prefix, note_prefix, env_prefix, api_prefix) = (format!("diag:{capability}"), format!("note:{capability}"), format!("env:{capability}"), format!("api:{capability}"));
        let (page_prefix, cancel_prefix) = (format!("page:{capability}"), format!("cancel:{capability}"));
        let script = include_str!("login-handoff.js")
            .replace("__RUSTCORD_LOGIN_CAPABILITY__", &capability)
            .replace("__RUSTCORD_ANSWER__", &answer_fn)
            .replace("__RUSTCORD_MAX_REQUEST__", &MAX_PAGE_REQUEST.to_string());
        let calls = Arc::new(Mutex::new(Calls::default()));
        let replies = Answers { send: send_answer, tokens: send.clone(), calls: calls.clone(), in_flight: Default::default(), ctx: ctx.clone() };
        let nav_link = send_link.clone();
        let (nav_ctx, popup_ctx, ipc_ctx) = (ctx.clone(), ctx.clone(), ctx.clone());
        let view = WebViewBuilder::new()
            .with_url("https://discord.com/login")
            .with_user_agent(discord::fingerprint::user_agent())
            .with_incognito(true)
            .with_devtools(false)
            .with_background_color((background.r(), background.g(), background.b(), 255))
            .with_initialization_script(script)
            .with_navigation_handler(move |url| {
                if allowed_navigation(&url) {
                    return true;
                }
                // A link off Discord (help pages, terms): the browser opens it.
                if crate::embed_view::is_web(&url) {
                    log::info!("login page: opening {} in the browser", short(&url));
                    let _ = nav_link.try_send(url);
                    nav_ctx.request_repaint();
                } else {
                    log::warn!("login page: blocked navigation to {}", short(&url));
                }
                false
            })
            .with_new_window_req_handler(move |url, _| {
                if crate::embed_view::is_web(&url) {
                    log::info!("login page: opening {} in the browser", short(&url));
                    let _ = send_link.try_send(url);
                    popup_ctx.request_repaint();
                } else {
                    log::warn!("login page: blocked popup {}", short(&url));
                }
                wry::NewWindowResponse::Deny
            })
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |request| {
                if !discord_origin(&request.uri().to_string()) {
                    return;
                }
                let body = request.body();
                if let Some(call) = body.strip_prefix(&api_prefix) {
                    // (A request RustCord can't read gets no answer: the page
                    // gives up on it after a while, as on a silent server.)
                    let Some(PageCall { id, request }) = (call.len() <= MAX_PAGE_REQUEST).then(|| serde_json::from_str::<PageCall>(call).ok()).flatten() else {
                        log::warn!("login page: a request Discord Obsidian couldn't read");
                        return;
                    };
                    if !call_id(&id) {
                        return;
                    }
                    let Ok(mut calls) = replies.calls.lock() else { return };
                    if !calls.open {
                        drop(calls);
                        return replies.reply(id, Reply::Held, None);
                    }
                    let Some(slot) = Slot::take(&replies.in_flight) else {
                        drop(calls);
                        log::warn!("login page: too many requests at once");
                        return replies.reply(id, Reply::Failed, None);
                    };
                    // (An earlier load of the page is gone: nothing it asked for goes out.)
                    let Some(go) = calls.start(&id) else { return };
                    drop(calls);
                    let (answers, url) = (replies.clone(), request.url.clone());
                    proxy(request, go, Box::new(move |answer| answers.answered(id, &url, slot, answer)));
                    return;
                }
                if body.len() > 2200 {
                    return;
                }
                if let Some(tag) = body.strip_prefix(&page_prefix) {
                    if tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()) {
                        if let Ok(mut calls) = replies.calls.lock() {
                            calls.page_loaded(tag);
                        }
                    }
                } else if let Some(id) = body.strip_prefix(&cancel_prefix) {
                    if call_id(id) {
                        if let Ok(mut calls) = replies.calls.lock() {
                            calls.cancel(id);
                        }
                    }
                } else if let Some(message) = body.strip_prefix(&diag_prefix) {
                    log::info!("login page: {message}");
                } else if let Some(env) = body.strip_prefix(&env_prefix) {
                    // (Taken here, before the token that follows it is.)
                    crate::browser_locale::from_login_page(env);
                } else if let Some(message) = body.strip_prefix(&note_prefix) {
                    log::warn!("login page: {message}");
                    let _ = send_note.try_send(message.to_string());
                    ipc_ctx.request_repaint();
                } else if let Some(token) = body.strip_prefix(&capability) {
                    // (The page's own login, as with a QR code: if none is RustCord's yet.)
                    if replies.calls.lock().is_ok_and(|mut calls| calls.close()) {
                        let _ = send.try_send(token.to_string());
                        ipc_ctx.request_repaint();
                    }
                }
            })
            .with_bounds(bounds(rect, pixels_per_point))
            .build_as_child(parent)
            .map_err(|e| format!("Couldn't open Discord's login page: {e}"))?;
        Ok(Self { view, tokens, notes, links, answers, answer_fn, calls, ctx: ctx.clone() })
    }

    /// Give the page the answers Discord has sent it since the last frame.
    pub fn deliver_answers(&self) {
        let mut given = 0;
        // (A request's slot is given back once its answer is the page's.)
        for (id, reply, _slot) in self.answers.try_iter() {
            let answer = match reply {
                Reply::Answer(a) => serde_json::to_string(&a).unwrap_or_else(|_| r#"{"error":true}"#.into()),
                Reply::Failed => r#"{"error":true}"#.into(),
                Reply::Held => r#"{"held":true}"#.into(),
            };
            let id = serde_json::to_string(&id).unwrap_or_default();
            let _ = self.view.evaluate_script(&format!("window.{0}&&window.{0}({id},{answer})", self.answer_fn));
            given += 1;
            if given == ANSWERS_PER_FRAME {
                self.ctx.request_repaint();
                break;
            }
        }
    }

    /// Hide the page and empty it, so Discord's app doesn't go on loading
    /// behind RustCord. Dropping the view afterwards ends its WebView2
    /// processes. What it still asks of Discord is dropped.
    pub fn retire(&self) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.close();
        }
        let _ = self.view.set_visible(false);
        let _ = self.view.load_url("about:blank");
    }

    pub fn token(&self) -> Option<String> {
        self.tokens.try_recv().ok()
    }

    /// Latest problem the page reported, if any arrived.
    pub fn note(&self) -> Option<String> {
        self.notes.try_iter().last()
    }

    /// Links clicked on the page that lead away from Discord.
    pub fn links(&self) -> Vec<String> {
        self.links.try_iter().collect()
    }

    pub fn set_bounds(&self, rect: egui::Rect, pixels_per_point: f32) {
        let _ = self.view.set_bounds(bounds(rect, pixels_per_point));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_addresses_carry_no_query_or_fragment() {
        assert_eq!(short("https://example.com/cb?code=secret&state=x#token=abc"), "https://example.com/cb");
        assert_eq!(short("not a url?token=abc"), "not a url");
        assert!(short(&format!("https://example.com/{}", "a".repeat(500))).len() <= 120);
    }

    #[test]
    fn only_discord_and_hcaptcha_may_load() {
        assert!(allowed_navigation("https://discord.com/login") && allowed_navigation("https://newassets.hcaptcha.com/x") && allowed_navigation("about:blank"));
        for other in ["http://discord.com/login", "https://discord.com.example.com/", "https://discord.com@example.com/", "https://examplehcaptcha.com/", "file:///C:/x"] {
            assert!(!allowed_navigation(other), "{other}");
        }
        assert!(discord_origin("https://discord.com/api/v9/auth/login") && !discord_origin("https://canary.discord.com.example.com/"));
    }

    fn answer(status: u16, body: &str) -> discord::http::PageAnswer {
        discord::http::PageAnswer { status, status_text: String::new(), headers: vec![("content-type".into(), "application/json".into())], body: body.into(), base64: false }
    }

    const API: &str = "https://discord.com/api/v9";
    const PAGE: &str = "0123456789abcdef";

    /// An open page's answers, and what reaches the page and RustCord.
    fn page() -> (Answers, Receiver<Queued>, Receiver<String>) {
        let (send, replies) = sync_channel(MAX_QUEUED);
        let (tokens_in, tokens) = sync_channel(1);
        let answers = Answers { send, tokens: tokens_in, calls: Default::default(), in_flight: Default::default(), ctx: egui::Context::default() };
        answers.calls.lock().unwrap().page_loaded(PAGE);
        (answers, replies, tokens)
    }

    fn sign_in(token: &str) -> discord::http::PageAnswer {
        answer(200, &format!(r#"{{"user_id":"1","token":"{token}"}}"#))
    }

    /// A request the page makes: its slot and the flag it goes out on.
    fn start(answers: &Answers, id: &str) -> Option<(Slot, Arc<AtomicBool>)> {
        let slot = Slot::take(&answers.in_flight)?;
        let go = answers.calls.lock().unwrap().start(id)?;
        Some((slot, go))
    }

    /// Discord answers request `n` of this page load, to `path`.
    fn request(answers: &Answers, n: u32, path: &str, a: discord::http::PageAnswer) {
        let id = format!("{PAGE}-{n}");
        let (slot, _) = start(answers, &id).unwrap();
        answers.answered(id, &format!("{API}{path}"), slot, Ok(a));
    }

    fn open(answers: &Answers) -> bool {
        answers.calls.lock().unwrap().open
    }

    /// A sign-in answer: the login goes to RustCord, the page only hears it was
    /// held, and nothing the page asked for after it goes out (#153).
    #[test]
    fn a_sign_in_answer_is_kept_from_the_page() {
        let (answers, replies, tokens) = page();
        request(&answers, 1, "/experiments", answer(200, r#"{"fingerprint":"x","assignments":[]}"#));
        assert!(matches!(replies.try_recv(), Ok((id, Reply::Answer(a), Some(_))) if id == format!("{PAGE}-1") && a.status == 200));
        assert!(tokens.try_recv().is_err() && open(&answers));

        // Discord asks for a captcha: that answer is the page's to show.
        request(&answers, 2, "/auth/login", answer(400, r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"s"}"#));
        assert!(matches!(replies.try_recv(), Ok((_, Reply::Answer(a), _)) if a.status == 400));
        assert!(tokens.try_recv().is_err() && open(&answers));

        let (waiting, go) = start(&answers, &format!("{PAGE}-4")).unwrap();
        let token = "a-login-made-up-for-this-test";
        request(&answers, 3, "/auth/login", sign_in(token));
        assert!(matches!(replies.try_recv(), Ok((id, Reply::Held, _)) if id == format!("{PAGE}-3")));
        assert_eq!(tokens.try_recv().as_deref(), Ok(token));
        assert!(!open(&answers), "the page may ask nothing more once the login is Discord Obsidian's");

        // What was still waiting to go out doesn't, its answer goes nowhere,
        // and the page can't start another.
        assert!(!go.load(Ordering::Relaxed));
        answers.answered(format!("{PAGE}-4"), &format!("{API}/auth/mfa/totp"), waiting, Ok(sign_in("another-made-up-login-here")));
        assert!(start(&answers, &format!("{PAGE}-5")).is_none());
        assert!(replies.try_recv().is_err() && tokens.try_recv().is_err());
    }

    /// A login the page gave up on, or that an earlier load of the page
    /// started, is never taken: the account could be another one.
    #[test]
    fn a_login_the_page_gave_up_on_is_not_taken() {
        let (answers, replies, tokens) = page();
        let one = format!("{PAGE}-1");
        let (slot, go) = start(&answers, &one).unwrap();
        answers.calls.lock().unwrap().cancel(&one);
        assert!(!go.load(Ordering::Relaxed), "it would still go out");
        answers.answered(one, &format!("{API}/auth/login"), slot, Ok(sign_in("a-login-from-an-aborted-sign-in")));
        assert!(replies.try_recv().is_err() && tokens.try_recv().is_err() && open(&answers));

        // The page loads again: what the last load asked for is dropped.
        let two = format!("{PAGE}-2");
        let (slot, go) = start(&answers, &two).unwrap();
        answers.calls.lock().unwrap().page_loaded("fedcba9876543210");
        assert!(!go.load(Ordering::Relaxed));
        answers.answered(two, &format!("{API}/auth/login"), slot, Ok(sign_in("a-login-the-last-page-asked-for")));
        assert!(replies.try_recv().is_err() && tokens.try_recv().is_err() && open(&answers));
        assert!(start(&answers, &format!("{PAGE}-3")).is_none(), "an earlier load's request went out");
        assert!(start(&answers, "fedcba9876543210-1").is_some());
    }

    #[test]
    fn a_login_in_a_refusal_never_reaches_the_page() {
        let (answers, replies, tokens) = page();
        request(&answers, 1, "/auth/login", answer(400, r#"{"message":"x","token":"aaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#));
        let Ok((_, Reply::Answer(a), _)) = replies.try_recv() else { panic!("no answer") };
        assert_eq!(a.status, 400);
        assert!(!a.body.contains("aaaaaaaa"), "{}", a.body);
        assert!(tokens.try_recv().is_err() && open(&answers));
    }

    /// A request holds its slot until its answer has reached the page, and
    /// replies never pile up past MAX_QUEUED or make the page wait.
    #[test]
    fn answers_waiting_for_the_page_are_bounded() {
        let (answers, replies, _tokens) = page();
        for n in 1..=3 {
            request(&answers, n, "/experiments", answer(200, "{}"));
        }
        assert_eq!(answers.in_flight.load(Ordering::Relaxed), 3);
        drop(replies.try_recv());
        assert_eq!(answers.in_flight.load(Ordering::Relaxed), 2);
        // One that is dropped gives its slot back at once.
        let nine = format!("{PAGE}-9");
        let (slot, _) = start(&answers, &nine).unwrap();
        answers.calls.lock().unwrap().cancel(&nine);
        answers.answered(nine, &format!("{API}/experiments"), slot, Ok(answer(200, "{}")));
        assert_eq!(answers.in_flight.load(Ordering::Relaxed), 2);
        let held: Vec<_> = (0..MAX_IN_FLIGHT).map_while(|_| Slot::take(&answers.in_flight)).collect();
        assert_eq!(held.len(), MAX_IN_FLIGHT - 2);
        assert!(Slot::take(&answers.in_flight).is_none());
        for n in 0..MAX_QUEUED * 2 {
            answers.reply(format!("{PAGE}-x{n}"), Reply::Failed, None);
        }
        assert_eq!(replies.try_iter().count(), MAX_QUEUED);
    }

    #[test]
    fn a_request_that_failed_fails_on_the_page_too() {
        let (answers, replies, tokens) = page();
        let one = format!("{PAGE}-1");
        let (slot, _) = start(&answers, &one).unwrap();
        answers.answered(one, &format!("{API}/auth/login"), slot, Err("timed out".into()));
        assert!(matches!(replies.try_recv(), Ok((_, Reply::Failed, _))));
        assert!(tokens.try_recv().is_err());
    }
}
