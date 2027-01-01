//! Discord sometimes answers a request with "captcha required", served by hCaptcha,
//! Cloudflare Turnstile or Google's reCAPTCHA. This shows that challenge for the person
//! to solve: the service's own widget in an embedded webview (WebView2), locked down like
//! the login page. RustCord never solves anything itself; it only carries the widget's answer
//! back to Discord with the request.
//!
//! The page is incognito and never sees the account's token: it is Discord's
//! `robots.txt` (so the widget runs on discord.com, the host the site key belongs to)
//! with its content replaced by the widget.

use eframe::egui;
use serde_json::Value;
use std::sync::mpsc::{sync_channel, Receiver};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::raw_window_handle::HasWindowHandle;
use wry::{WebContext, WebView, WebViewBuilder};

/// Who serves the challenge (Discord's `captcha_service`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Service {
    HCaptcha,
    Turnstile,
    /// The box to tick.
    Recaptcha,
    /// Nothing to do: it looks at the page and answers.
    RecaptchaEnterprise,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::HCaptcha => "hCaptcha",
            Self::Turnstile => "Cloudflare Turnstile",
            Self::Recaptcha | Self::RecaptchaEnterprise => "reCAPTCHA",
        }
    }

    /// Where its own pages come from (these and what is under them).
    fn hosts(self) -> &'static [&'static str] {
        match self {
            Self::HCaptcha => &["hcaptcha.com"],
            Self::Turnstile => &["challenges.cloudflare.com"],
            Self::Recaptcha | Self::RecaptchaEnterprise => &["recaptcha.net", "www.google.com", "recaptcha.google.com"],
        }
    }
}

/// The key Discord's client uses for a reCAPTCHA that names none, as for the
/// one an account has to solve before it goes on ("Verification Required").
pub const RECAPTCHA_KEY: &str = "6Lef5iQTAAAAAKeIvIY-DeexoO3gj7ryl9rLMEnn";

/// What Discord's "captcha required" reply asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Challenge {
    pub service: Service,
    pub sitekey: String,
    pub rqdata: Option<String>,
    pub rqtoken: Option<String>,
    pub session_id: Option<String>,
    /// hCaptcha without its box to tick: nothing shows unless it has a puzzle.
    pub invisible: bool,
    /// What it is for, as Discord calls it (reCAPTCHA Enterprise is told).
    pub flow: Option<String>,
}

impl Challenge {
    /// Read it out of Discord's reply. `None`: a service RustCord doesn't know.
    pub fn read(v: &Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().filter(|text| !text.is_empty()).map(String::from);
        let sitekey = text("captcha_sitekey");
        let service = match v["captcha_service"].as_str() {
            Some("hcaptcha") => Service::HCaptcha,
            Some("turnstile") => Service::Turnstile,
            Some("recaptcha") => Service::Recaptcha,
            Some("recaptcha_enterprise") => Service::RecaptchaEnterprise,
            Some(_) => return None,
            None if sitekey.is_some() => Service::HCaptcha,
            None => Service::Recaptcha,
        };
        let sitekey = sitekey.unwrap_or_else(|| RECAPTCHA_KEY.into());
        // A site key goes into the page's script: only the characters one is made of.
        if sitekey.len() > 64 || !sitekey.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return None;
        }
        Some(Self {
            service,
            sitekey,
            rqdata: text("captcha_rqdata"),
            rqtoken: text("captcha_rqtoken"),
            session_id: text("captcha_session_id"),
            invisible: v["should_serve_invisible"].as_bool().unwrap_or(false),
            flow: text("user_flow"),
        })
    }

    /// The same with something to do in it, once Discord hasn't taken an answer:
    /// one that solves itself would be solved and refused without end. None: its
    /// service has only that kind.
    pub fn by_hand(self) -> Option<Self> {
        (self.service != Service::RecaptchaEnterprise).then_some(Self { invisible: false, ..self })
    }
}

/// What came of a widget.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Its answer, for Discord.
    Solved(String),
    /// The person closed its puzzle.
    Closed,
    /// It couldn't load, and why.
    Failed(String),
}

pub struct CaptchaView {
    view: WebView,
    /// Its WebView2 folder, the login page's, kept for as long as the view.
    _context: Box<WebContext>,
    answers: Receiver<String>,
    service: Service,
}

fn https_host(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    (url.scheme() == "https").then(|| url.host_str().map(str::to_ascii_lowercase)).flatten()
}

fn allowed_navigation(service: Service, value: &str) -> bool {
    match https_host(value) {
        Some(h) => h == "discord.com" || service.hosts().iter().any(|host| h.strip_suffix(host).is_some_and(|under| under.is_empty() || under.ends_with('.'))),
        None => value == "about:blank",
    }
}

fn bounds(rect: egui::Rect, pixels_per_point: f32) -> wry::Rect {
    wry::Rect {
        position: PhysicalPosition::new((rect.left() * pixels_per_point) as i32, (rect.top() * pixels_per_point) as i32).into(),
        size: PhysicalSize::new((rect.width() * pixels_per_point) as u32, (rect.height() * pixels_per_point) as u32).into(),
    }
}

/// The widget's script and the code that renders it, as Discord web does for each
/// service. [`script`] fills in `{sitekey}` and sets `rqdata` and `flow`;
/// `answer(token)` and `say("!closed")` go back to RustCord. hCaptcha gets the request
/// data; Turnstile takes none, and Discord web resets it after an error (3 s later, at
/// most three times) instead of letting it retry on its own.
fn widget(challenge: &Challenge) -> (&'static str, &'static str) {
    match challenge.service {
        Service::HCaptcha if challenge.invisible => (
            "https://js.hcaptcha.com/1/api.js?render=explicit&onload=__obsidianCaptcha",
            r#"var again = 0;
      var run = function () { if (rqdata) hcaptcha.setData(id, { rqdata: rqdata }); hcaptcha.execute(id); };
      var id = hcaptcha.render("c", {
        sitekey: "{sitekey}",
        theme: "dark",
        size: "invisible",
        callback: answer,
        "open-callback": function () { document.getElementById("w").style.display = "none"; },
        "close-callback": function () { say("!closed"); },
        "error-callback": function () { if (again < 3) { again++; run(); } }
      });
      run();"#,
        ),
        Service::HCaptcha => (
            "https://js.hcaptcha.com/1/api.js?render=explicit&onload=__obsidianCaptcha",
            r#"var id = hcaptcha.render("c", { sitekey: "{sitekey}", theme: "dark", callback: answer });
      if (rqdata) hcaptcha.setData(id, { rqdata: rqdata });"#,
        ),
        Service::Turnstile => (
            "https://challenges.cloudflare.com/turnstile/v0/api.js?onload=__obsidianCaptcha&render=explicit",
            r#"var resets = 0;
      var id = turnstile.render(document.getElementById("c"), {
        sitekey: "{sitekey}",
        theme: "dark",
        size: "normal",
        retry: "never",
        callback: answer,
        "error-callback": function () {
          if (resets < 3) { resets++; setTimeout(function () { turnstile.reset(id); }, 3000); }
          return true;
        }
      });"#,
        ),
        Service::Recaptcha => (
            "https://recaptcha.net/recaptcha/api.js?onload=__obsidianCaptcha&render=explicit",
            r#"grecaptcha.render("c", { sitekey: "{sitekey}", theme: "dark", callback: answer });"#,
        ),
        Service::RecaptchaEnterprise => (
            "https://www.google.com/recaptcha/enterprise.js?onload=__obsidianCaptcha&render={sitekey}",
            r#"grecaptcha.enterprise.ready(function () {
        grecaptcha.enterprise.execute("{sitekey}", flow ? { action: flow } : undefined).then(answer, function () { say("!blocked"); });
      });"#,
        ),
    }
}

/// The page script: once Discord's (text) page is there, replace it with the
/// service's widget and post the widget's answer back under this session's random
/// prefix. Without a box to tick, something turns until the answer (or a puzzle) comes.
fn script(challenge: &Challenge, capability: &str) -> String {
    let (src, render) = widget(challenge);
    let json = |text: &Option<String>| serde_json::to_string(text).unwrap_or_else(|_| "null".into());
    let waits = matches!(challenge.service, Service::RecaptchaEnterprise) || (challenge.service == Service::HCaptcha && challenge.invisible);
    let wheel = if waits { "<style>@keyframes t{to{transform:rotate(1turn)}}#w{position:fixed;width:32px;height:32px;border:3px solid #4e5058;border-top-color:#5865f2;border-radius:50%;animation:t 1s linear infinite}</style><div id='w'></div>" } else { "" };
    format!(
        r#"(function () {{
  if (window.top !== window || location.hostname !== "discord.com") return;
  var say = function (what) {{ window.ipc.postMessage("{capability}" + what); }};
  var answer = function (token) {{ say(token); }};
  var rqdata = {rqdata}, flow = {flow};
  var start = function () {{
    document.documentElement.innerHTML = "<head><meta name='viewport' content='width=device-width'></head><body style='margin:0;background:#2b2d31;display:flex;align-items:center;justify-content:center;min-height:100vh'>{wheel}<div id='c'></div></body>";
    window.__obsidianCaptcha = function () {{
      {render}
    }};
    var s = document.createElement("script");
    s.src = "{src}";
    s.onerror = function () {{ say("!blocked"); }};
    document.head.appendChild(s);
  }};
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start); else start();
}})();"#,
        rqdata = json(&challenge.rqdata),
        flow = json(&challenge.flow),
        render = render.replace("{sitekey}", &challenge.sitekey),
        src = src.replace("{sitekey}", &challenge.sitekey),
    )
}

#[cfg(target_os = "linux")]
impl Drop for CaptchaView {
    fn drop(&mut self) {
        crate::linux::close_page(&self.view);
    }
}

impl CaptchaView {
    pub fn open(parent: &impl HasWindowHandle, challenge: &Challenge, rect: egui::Rect, pixels_per_point: f32) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        crate::linux::web_pages_available()?;
        let (send, answers) = sync_channel(1);
        let capability: String = (0..32).map(|_| format!("{:02x}", rand::random::<u8>())).collect::<String>() + ":";
        let prefix = capability.clone();
        let service = challenge.service;
        let mut context = crate::login_view::page_context();
        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_url("https://discord.com/robots.txt")
            .with_user_agent(discord::fingerprint::user_agent())
            .with_incognito(true)
            .with_devtools(false)
            .with_initialization_script(script(challenge, &capability))
            .with_navigation_handler(move |url| {
                let ok = allowed_navigation(service, &url);
                if !ok {
                    log::warn!("captcha page: blocked navigation to {}", crate::login_view::short(&url));
                }
                ok
            })
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |request| {
                // Only the top page on discord.com, and nothing absurdly long.
                if https_host(&request.uri().to_string()).as_deref() != Some("discord.com") || request.body().len() > 32_768 {
                    return;
                }
                if let Some(answer) = request.body().strip_prefix(&prefix) {
                    let _ = send.try_send(answer.to_string());
                }
            })
            .with_bounds(bounds(rect, pixels_per_point));
        let view = crate::login_view::build_hidden(builder, parent).map_err(|e| crate::i18n::trf("Couldn't open the captcha: {e}", &[("e", &e)]))?;
        Ok(Self { view, _context: context, answers, service })
    }

    /// What came of it, once the person is done with it.
    pub fn outcome(&self) -> Option<Outcome> {
        let answer = self.answers.try_recv().ok()?;
        Some(match answer.as_str() {
            "!blocked" => Outcome::Failed(crate::i18n::trf("{service}'s script could not be loaded", &[("service", &self.service.name())])),
            "!closed" => Outcome::Closed,
            _ => Outcome::Solved(answer),
        })
    }

    pub fn set_bounds(&self, rect: egui::Rect, pixels_per_point: f32) {
        let _ = self.view.set_bounds(bounds(rect, pixels_per_point));
    }

    pub fn hide(&self) {
        let _ = self.view.set_visible(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenges_are_read_from_discords_reply_and_nothing_else() {
        let c = read(r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"a9b5fb07-92ff-493f-86fe-352a2803b3df","captcha_service":"hcaptcha","captcha_session_id":"sess","captcha_rqdata":"data","captcha_rqtoken":"tok"}"#).unwrap();
        assert_eq!((c.service, c.sitekey.as_str()), (Service::HCaptcha, "a9b5fb07-92ff-493f-86fe-352a2803b3df"));
        assert_eq!((c.rqdata.as_deref(), c.rqtoken.as_deref(), c.session_id.as_deref()), (Some("data"), Some("tok"), Some("sess")));
        assert!(read(r#"{"captcha_sitekey":"a\"; alert(1); \""}"#).is_none());
        assert!(read(r#"{"captcha_sitekey":"abc","captcha_service":"another"}"#).is_none());
        // The script carries the site key and the request data as a JSON string.
        let page = script(&c, "cap:");
        assert!(page.contains(r#"sitekey: "a9b5fb07-92ff-493f-86fe-352a2803b3df""#) && page.contains(r#"rqdata = "data""#));
        assert!(page.contains("js.hcaptcha.com") && !page.contains("turnstile") && !page.contains("invisible"));
        let allowed = |url| allowed_navigation(Service::HCaptcha, url);
        assert!(allowed("https://newassets.hcaptcha.com/x") && allowed("about:blank"));
        assert!(!allowed("https://example.com/") && !allowed("https://nothcaptcha.com/") && !allowed("https://www.google.com/"));
    }

    fn read(reply: &str) -> Option<Challenge> {
        Challenge::read(&serde_json::from_str(reply).unwrap())
    }

    #[test]
    fn the_other_kinds_discords_client_knows() {
        // hCaptcha that only shows a puzzle, if it has one.
        let page = script(&read(r#"{"captcha_sitekey":"k","captcha_service":"hcaptcha","should_serve_invisible":true}"#).unwrap(), "cap:");
        assert!(page.contains(r#"size: "invisible""#) && page.contains("hcaptcha.execute(id)") && page.contains("rqdata = null"));
        // reCAPTCHA, with Discord's own key when it names none.
        let c = read(r#"{"captcha_key":["captcha-required"]}"#).unwrap();
        assert_eq!((c.service, c.sitekey.as_str()), (Service::Recaptcha, RECAPTCHA_KEY));
        assert!(script(&c, "cap:").contains("https://recaptcha.net/recaptcha/api.js?onload=__obsidianCaptcha&render=explicit"));
        // And the one without anything to do, told what it is for.
        let c = read(r#"{"captcha_sitekey":"6Lk","captcha_service":"recaptcha_enterprise","user_flow":"say \"hi\""}"#).unwrap();
        let page = script(&c, "cap:");
        assert!(page.contains("enterprise.js?onload=__obsidianCaptcha&render=6Lk") && page.contains(r#"flow = "say \"hi\"""#));
        assert!(page.contains(r#"grecaptcha.enterprise.execute("6Lk""#) && !page.contains("{sitekey}"));
        for url in ["https://recaptcha.net/recaptcha/api2/anchor?k=x", "https://www.google.com/recaptcha/enterprise/bframe"] {
            assert!(allowed_navigation(Service::Recaptcha, url));
        }
        assert!(!allowed_navigation(Service::Recaptcha, "https://accounts.google.com/"));
    }

    #[test]
    fn turnstile_challenges_get_cloudflares_widget() {
        // Discord's reply from issue #234 (DMs to someone new), with its values shortened.
        let c = read(r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"0x4AAAAAAAkL","captcha_service":"turnstile","captcha_session_id":"sess","captcha_rqdata":"data","captcha_rqtoken":"tok"}"#).unwrap();
        assert_eq!((c.service, c.sitekey.as_str(), c.rqtoken.as_deref(), c.session_id.as_deref()), (Service::Turnstile, "0x4AAAAAAAkL", Some("tok"), Some("sess")));
        let page = script(&c, "cap:");
        assert!(page.contains("https://challenges.cloudflare.com/turnstile/v0/api.js?onload=__obsidianCaptcha&render=explicit"));
        assert!(page.contains(r#"sitekey: "0x4AAAAAAAkL""#) && page.contains(r#"retry: "never""#));
        // Turnstile takes no request data, and nothing of hCaptcha's is loaded.
        assert!(!page.contains("setData") && !page.contains("hcaptcha"));
        let allowed = |url| allowed_navigation(Service::Turnstile, url);
        assert!(allowed("https://challenges.cloudflare.com/cdn-cgi/challenge-platform/x"));
        assert!(!allowed("https://cloudflare.com/") && !allowed("https://challenges.cloudflare.com.example.com/"));
    }
}
