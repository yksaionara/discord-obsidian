//! What Discord wants done before it takes a request: a captcha, or a sign that
//! it is really you (a code, a passkey, the password). Discord's own client
//! deals with it in one place, whatever the request is: a window opens, and the
//! same request goes out again with the answer. Here the request waits for that
//! in [`Passing::after`], and whoever made it only hears how it ended.

use crate::http::{path_shape, ApiError, Http};
use reqwest::Method;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// Discord's error code for a request that needs multi-factor authentication.
const MFA_REQUIRED: u64 = 60003;
/// The one for an answer to it that isn't right.
const MFA_INVALID: u64 = 60008;
/// The ones for an account, or a server, whose features Discord has limited.
const ACCOUNT_LIMITED: std::ops::RangeInclusive<u64> = 340_000..=349_999;
const SERVER_LIMITED: std::ops::RangeInclusive<u64> = 400_000..=409_999;
/// A limited account opened a DM, or sent a friend request.
const NO_NEW_DMS: u64 = 20026;
const NO_FRIEND_REQUESTS: u64 = 40068;
/// How many captchas one request is worth. Some solve themselves: if Discord
/// took none of them, the request would go round for ever.
const MOST_CAPTCHAS: u32 = 5;

/// What Discord wants first.
#[derive(Clone, Debug, PartialEq)]
pub enum Wanted {
    /// A captcha: Discord's answer says which.
    Captcha(Value),
    /// To know that it is you, in one of these ways.
    Verify { ticket: String, ways: Vec<Way> },
}

/// A way to show that it is you: "totp", "sms", "password", "backup" or
/// "webauthn" (a passkey, with what it has to sign).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Way {
    pub kind: String,
    pub challenge: Option<String>,
}

impl Wanted {
    /// Read it out of a refusal, as Discord's client does for every request.
    pub(crate) fn read(status: u16, body: &Value) -> Option<Self> {
        let captcha = !matches!(&body["captcha_key"], Value::Null | Value::Bool(false));
        if status == 400 && captcha {
            return Some(Self::Captcha(body.clone()));
        }
        if status != 401 || body["code"].as_u64() != Some(MFA_REQUIRED) {
            return None;
        }
        let ticket = body["mfa"]["ticket"].as_str()?.to_string();
        let way = |way: &Value| {
            Some(Way {
                kind: way["type"].as_str()?.to_string(),
                challenge: way["challenge"].as_str().map(String::from),
            })
        };
        Some(Self::Verify {
            ticket,
            ways: body["mfa"]["methods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(way)
                .collect(),
        })
    }
}

/// A solved captcha: the widget's answer, and what Discord's challenge said to
/// send back with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptchaAnswer {
    pub key: String,
    pub rqtoken: Option<String>,
    pub session_id: Option<String>,
}

/// What the person did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proof {
    Captcha(CaptchaAnswer),
    /// `kind` as in [`Way`]; `data`: the code, the password, or the passkey's
    /// answer.
    Verify {
        kind: String,
        data: String,
    },
}

/// A request as it goes out. (Its body can hold a password: never log it.)
#[derive(Clone, PartialEq)]
pub struct Request {
    pub method: Method,
    pub path: String,
    pub body: Option<Value>,
}

/// A request that waits for the person. Dropping it gives the request up.
pub struct Check {
    pub id: u64,
    pub wanted: Wanted,
    pub request: Request,
    /// Discord didn't take the captcha solved just before.
    pub again: bool,
    proof: UnboundedSender<(Proof, Option<Request>)>,
}

impl Check {
    pub fn prove(&self, proof: Proof) {
        self.prove_for(proof, None);
    }

    /// [`Check::prove`], and `renewed` goes out in the request's place: it
    /// was made from something that has changed since.
    pub fn prove_for(&self, proof: Proof, renewed: Option<Request>) {
        let _ = self.proof.send((proof, renewed));
    }

    /// Nobody waits for it any more: Discord has taken the request, or it
    /// failed for another reason.
    pub fn is_over(&self) -> bool {
        self.proof.is_closed()
    }

    /// A check that no request waits for: what the person does comes out of
    /// the receiver.
    pub fn alone(wanted: Wanted, method: Method, path: &str) -> (Self, Proofs) {
        let (proof, proofs) = unbounded_channel();
        let request = Request {
            method,
            path: path.into(),
            body: None,
        };
        (
            Self {
                id: next_id(),
                wanted,
                request,
                again: false,
                proof,
            },
            proofs,
        )
    }
}

/// For whoever shows the windows (see [`Http::on_check`]).
pub enum News {
    /// A request waits for this.
    Asked(Check),
    /// That wasn't right, and why. The request still waits: for `wanted` from
    /// now on, if there is one.
    Refused {
        id: u64,
        why: String,
        wanted: Option<Wanted>,
    },
    /// A request was refused because Discord has limited what you can do.
    Limited(Limit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Account,
    Server(Option<crate::model::Id>),
}

impl Limit {
    fn read(status: u16, body: &Value) -> Option<Self> {
        let code = body["code"].as_u64()?;
        match status {
            400..=499
                if ACCOUNT_LIMITED.contains(&code)
                    || matches!(code, NO_NEW_DMS | NO_FRIEND_REQUESTS) =>
            {
                Some(Self::Account)
            }
            403 if SERVER_LIMITED.contains(&code) => Some(Self::Server(
                crate::model::Id::from_value(&body["guild_id"]),
            )),
            _ => None,
        }
    }
}

/// The person closed the window: the request wasn't sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GivenUp {
    Captcha,
    Verify,
}

impl std::fmt::Display for GivenUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Captcha => "Discord wanted a captcha",
            Self::Verify => "Multi-factor authentication cancelled",
        })
    }
}

impl std::error::Error for GivenUp {}

impl GivenUp {
    pub fn of(e: &anyhow::Error) -> Option<Self> {
        e.downcast_ref::<Self>().copied()
    }
}

/// How many times Discord has wanted something first since the start.
static ASKED: AtomicU64 = AtomicU64::new(0);

pub fn asked_count() -> u64 {
    ASKED.load(Relaxed)
}

fn next_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Relaxed) + 1
}

/// What to do with a request Discord has answered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// That is its answer.
    Done,
    /// Send it again, with [`Passing::headers`].
    Again,
    GivenUp(GivenUp),
}

/// One request on its way past Discord's checks.
pub(crate) struct Passing<'a> {
    http: &'a Http,
    pub request: Request,
    /// Its extra headers, those of the checks passed so far among them.
    pub headers: Vec<(&'static str, String)>,
    /// It has gone out with a captcha's answer.
    solved: bool,
    /// How many captchas it has met.
    captchas: u32,
    /// The verification window that is open for it.
    open: Option<Open>,
}

struct Open {
    id: u64,
    ticket: String,
    proofs: Proofs,
}

/// What the person did, and the request that goes out in the first one's place
/// (see [`Check::prove_for`]).
type Proofs = UnboundedReceiver<(Proof, Option<Request>)>;

impl<'a> Passing<'a> {
    pub fn new(http: &'a Http, request: Request, headers: Vec<(&'static str, String)>) -> Self {
        Self {
            http,
            request,
            headers,
            solved: false,
            captchas: 0,
            open: None,
        }
    }

    /// The end of a request that came to `answer`, or None: send it again.
    pub async fn passed(&mut self, answer: anyhow::Result<Value>) -> Option<anyhow::Result<Value>> {
        static NOTHING: Value = Value::Null;
        let (status, body) = match &answer {
            Ok(_) => (200, &NOTHING),
            Err(e) => e
                .downcast_ref::<ApiError>()
                .map_or((0, &NOTHING), |refused| (refused.status, &refused.answer)),
        };
        match self.after(status, body).await {
            Next::Done => Some(answer),
            Next::Again => None,
            Next::GivenUp(e) => Some(Err(e.into())),
        }
    }

    /// Discord answered (0 if it couldn't be reached). If it wants something
    /// first, wait for the person to do it.
    pub async fn after(&mut self, status: u16, body: &Value) -> Next {
        let Some(tell) = self.http.checks() else {
            return Next::Done;
        };
        let wanted = Wanted::read(status, body);
        if let Some(open) = &mut self.open {
            if matches!(body["code"].as_u64(), Some(MFA_REQUIRED | MFA_INVALID)) {
                if let Some(Wanted::Verify { ticket, .. }) = &wanted {
                    open.ticket.clone_from(ticket);
                }
                tell(News::Refused {
                    id: open.id,
                    why: Http::error_message(body),
                    wanted,
                });
                return self.verified().await;
            }
            // (Its window goes with it.)
            self.open = None;
        }
        if let Some(limit) = Limit::read(status, body) {
            log::warn!(
                "http: Discord has limited this: {limit:?}, on {}",
                self.shape()
            );
            tell(News::Limited(limit));
        }
        match wanted {
            None => Next::Done,
            Some(wanted @ Wanted::Captcha(_)) => self.captcha(wanted).await,
            // (For the code to the phone: its window would wait behind the one that wants the code.)
            Some(Wanted::Verify { .. }) if self.request.path.starts_with("/auth/mfa/") => {
                Next::Done
            }
            Some(Wanted::Verify { ticket, ways }) => {
                let wanted = Wanted::Verify {
                    ticket: ticket.clone(),
                    ways,
                };
                let (id, proofs) = self.ask(wanted, tell);
                self.open = Some(Open { id, ticket, proofs });
                self.verified().await
            }
        }
    }

    /// Opens the window for it.
    fn ask(&mut self, wanted: Wanted, tell: &(dyn Fn(News) + Send + Sync)) -> (u64, Proofs) {
        ASKED.fetch_add(1, Relaxed);
        let what = match &wanted {
            Wanted::Captcha(_) => "a captcha",
            Wanted::Verify { .. } => "a verification",
        };
        log::info!("http: Discord wants {what} for {}", self.shape());
        let (proof, proofs) = unbounded_channel();
        let id = next_id();
        tell(News::Asked(Check {
            id,
            wanted,
            request: self.request.clone(),
            again: std::mem::take(&mut self.solved),
            proof,
        }));
        (id, proofs)
    }

    /// Wait for the captcha's answer.
    async fn captcha(&mut self, wanted: Wanted) -> Next {
        let Some(tell) = self.http.checks() else {
            return Next::Done;
        };
        self.captchas += 1;
        if self.captchas > MOST_CAPTCHAS {
            log::warn!("http: Discord takes no captcha for {}", self.shape());
            return Next::GivenUp(GivenUp::Captcha);
        }
        let (_, mut proofs) = self.ask(wanted, tell);
        let Some((
            Proof::Captcha(CaptchaAnswer {
                key,
                rqtoken,
                session_id,
            }),
            renewed,
        )) = proofs.recv().await
        else {
            return Next::GivenUp(GivenUp::Captcha);
        };
        self.solved = true;
        self.renew(renewed);
        for (name, value) in [
            ("X-Captcha-Key", Some(key)),
            ("X-Captcha-Rqtoken", rqtoken),
            ("X-Captcha-Session-Id", session_id),
        ] {
            self.set(name, value);
        }
        Next::Again
    }

    /// Wait for a proof that Discord takes.
    async fn verified(&mut self) -> Next {
        while let (Some(open), Some(tell)) = (&mut self.open, self.http.checks()) {
            let Some((Proof::Verify { kind, data }, renewed)) = open.proofs.recv().await else {
                break;
            };
            match self.http.finish_mfa(&open.ticket, &kind, &data).await {
                // The window was closed meanwhile: nothing is to be done with it any more.
                _ if open.proofs.is_closed() => break,
                Ok(token) => {
                    self.set("X-Discord-MFA-Authorization", Some(token));
                    self.renew(renewed);
                    return Next::Again;
                }
                Err(why) => tell(News::Refused {
                    id: open.id,
                    why,
                    wanted: None,
                }),
            }
        }
        self.open = None;
        Next::GivenUp(GivenUp::Verify)
    }

    fn renew(&mut self, renewed: Option<Request>) {
        if let Some(request) = renewed {
            self.request = request;
        }
    }

    /// For the log.
    fn shape(&self) -> String {
        format!("{} {}", self.request.method, path_shape(&self.request.path))
    }

    fn set(&mut self, name: &'static str, value: Option<String>) {
        self.headers.retain(|(other, _)| *other != name);
        self.headers.extend(value.map(|value| (name, value)));
    }
}

impl Http {
    /// The proof goes to Discord; what it gives for it, or why it doesn't.
    async fn finish_mfa(&self, ticket: &str, kind: &str, data: &str) -> Result<String, String> {
        let body = Some(json!({ "ticket": ticket, "mfa_type": kind, "data": data }));
        let request = Request {
            method: Method::POST,
            path: "/mfa/finish".into(),
            body,
        };
        // (Discord can want a captcha for this one as well.)
        let mut passing = Passing::new(self, request, Vec::new());
        loop {
            let (status, answer) = self
                .request_once(&passing.request, &passing.headers)
                .await
                .map_err(|e| format!("{e:#}"))?;
            if let Some(wanted @ Wanted::Captcha(_)) = Wanted::read(status, &answer) {
                match passing.captcha(wanted).await {
                    Next::Again => continue,
                    Next::GivenUp(e) => return Err(e.to_string()),
                    Next::Done => {}
                }
            }
            return answer["token"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| Self::error_message(&answer));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn what_discord_wants_is_read_like_its_client_reads_it() {
        let captcha = json!({ "captcha_key": ["captcha-required"], "captcha_service": "hcaptcha", "captcha_sitekey": "s" });
        assert_eq!(
            Wanted::read(400, &captcha),
            Some(Wanted::Captcha(captcha.clone()))
        );
        assert_eq!(Wanted::read(403, &captcha), None);
        let mfa = json!({ "message": "Two factor is required for this operation", "code": 60003, "mfa": { "ticket": "t", "methods": [
            { "type": "webauthn", "challenge": "{\"publicKey\":{}}" }, { "type": "totp" }, { "type": "backup", "backup_codes_allowed": true }, {},
        ] } });
        let way = |kind: &str, challenge: Option<&str>| Way {
            kind: kind.into(),
            challenge: challenge.map(Into::into),
        };
        let ways = vec![
            way("webauthn", Some("{\"publicKey\":{}}")),
            way("totp", None),
            way("backup", None),
        ];
        assert_eq!(
            Wanted::read(401, &mfa),
            Some(Wanted::Verify {
                ticket: "t".into(),
                ways
            })
        );
        // The old answer, without a ticket, and a login that is over.
        assert_eq!(
            Wanted::read(
                401,
                &json!({ "message": "Two factor is required", "code": 60003 })
            ),
            None
        );
        assert_eq!(
            Wanted::read(401, &json!({ "message": "401: Unauthorized", "code": 0 })),
            None
        );
        assert_eq!(
            Wanted::read(
                400,
                &json!({ "message": "Invalid Form Body", "code": 50035 })
            ),
            None
        );
    }

    #[test]
    fn limits_are_read_by_their_codes() {
        let code = |code: u64| json!({ "code": code, "message": "no", "guild_id": "7" });
        assert_eq!(Limit::read(403, &code(340_001)), Some(Limit::Account));
        assert_eq!(Limit::read(500, &code(340_001)), None);
        assert_eq!(
            Limit::read(403, &code(400_000)),
            Some(Limit::Server(Some(crate::model::Id(7))))
        );
        assert_eq!(Limit::read(400, &code(400_000)), None);
        assert_eq!(Limit::read(403, &code(40068)), Some(Limit::Account));
        assert_eq!(Limit::read(403, &code(50013)), None);
    }

    /// Discord on this PC: gives these answers one after the other, and tells
    /// what it was sent (the request's first line, its captcha and
    /// verification headers by name, as a Mac writes them in another order,
    /// and its body).
    async fn discord(answers: Vec<(u16, Value)>) -> (Http, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Http::at(
            format!("http://{}", listener.local_addr().unwrap()),
            "TOKEN",
        );
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for (status, answer) in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                loop {
                    let head = request.windows(4).position(|end| end == b"\r\n\r\n");
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let length = text.lines().find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length: ")
                            .map(|n| n.trim().parse::<usize>().unwrap())
                    });
                    if head.is_some_and(|at| request.len() >= at + 4 + length.unwrap_or(0)) {
                        break;
                    }
                    assert_ne!(socket.read_buf(&mut request).await.unwrap(), 0);
                }
                let answer = if answer.is_null() {
                    String::new()
                } else {
                    answer.to_string()
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    answer.len()
                );
                socket.write_all((head + &answer).as_bytes()).await.unwrap();
                let text = String::from_utf8_lossy(&request).into_owned();
                let (head, body) = text.split_once("\r\n\r\n").unwrap();
                let mut lines = head.lines();
                let first = lines.next().unwrap().trim_end_matches(" HTTP/1.1");
                let mut proofs: Vec<_> = lines
                    .map(str::to_lowercase)
                    .filter(|line| {
                        ["x-captcha", "x-discord-mfa"]
                            .iter()
                            .any(|name| line.starts_with(name))
                    })
                    .collect();
                proofs.sort();
                let mut note = first.to_string();
                for line in proofs {
                    note += &format!(" | {line}");
                }
                seen.push(format!("{note} | {body}"));
            }
            seen
        });
        (http, server)
    }

    /// The windows, played by `person`; what they were told is kept.
    fn windows(
        http: &Http,
        person: impl Fn(&News) -> Option<Proof> + Send + Sync + 'static,
    ) -> Arc<Windows> {
        let windows = Arc::new(Windows::default());
        let kept = windows.clone();
        http.on_check(move |news| {
            let Windows { told: tell, open } = &*kept;
            let mut open = open.lock().unwrap();
            let proof = person(&news);
            let asked = match &news {
                News::Asked(check) => check.id,
                News::Refused { id, .. } => *id,
                News::Limited(_) => 0,
            };
            tell.lock().unwrap().push(match &news {
                News::Asked(check) => format!(
                    "asked {} {}",
                    if matches!(check.wanted, Wanted::Captcha(_)) {
                        "captcha"
                    } else {
                        "verify"
                    },
                    if check.again { "again" } else { "first" }
                ),
                News::Refused { why, wanted, .. } => {
                    let anew = if wanted.is_some() { " anew" } else { "" };
                    format!("refused{anew}: {why}")
                }
                News::Limited(limit) => format!("{limit:?}"),
            });
            if let News::Asked(check) = news {
                open.push(check);
            }
            match proof {
                Some(proof) => {
                    let check = open.iter().find(|check| check.id == asked);
                    check.unwrap().prove(proof);
                }
                // Closed.
                None => drop(open.pop()),
            }
        });
        windows
    }

    #[derive(Default)]
    struct Windows {
        told: Mutex<Vec<String>>,
        open: Mutex<Vec<Check>>,
    }

    fn told(windows: &Windows) -> Vec<String> {
        windows.told.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn a_captcha_goes_back_with_the_same_request_until_discord_takes_it() {
        let wants = json!({ "captcha_key": ["captcha-required"], "captcha_sitekey": "s", "captcha_rqtoken": "r" });
        let (http, server) = discord(vec![
            (400, wants.clone()),
            (400, wants),
            (200, json!({ "ok": true })),
        ])
        .await;
        let news = windows(&http, |news| {
            let News::Asked(check) = news else {
                return None;
            };
            let rqtoken = (!check.again).then(|| "r".to_string());
            Some(Proof::Captcha(CaptchaAnswer {
                key: if check.again { "two" } else { "one" }.into(),
                rqtoken,
                session_id: None,
            }))
        });
        let answer = http
            .request(Method::PATCH, "/users/@me", Some(json!({ "bio": "hi" })))
            .await
            .unwrap();
        assert_eq!(answer, json!({ "ok": true }));
        assert_eq!(
            server.await.unwrap(),
            [
                r#"PATCH /users/@me | {"bio":"hi"}"#,
                r#"PATCH /users/@me | x-captcha-key: one | x-captcha-rqtoken: r | {"bio":"hi"}"#,
                r#"PATCH /users/@me | x-captcha-key: two | {"bio":"hi"}"#,
            ]
        );
        assert_eq!(told(&news), ["asked captcha first", "asked captcha again"]);
    }

    #[tokio::test]
    async fn a_verification_stays_open_until_discord_takes_the_code() {
        let wants = json!({ "message": "Two factor is required for this operation", "code": 60003, "mfa": { "ticket": "t1", "methods": [{ "type": "totp" }] } });
        let (http, server) = discord(vec![
            (401, wants),
            (
                400,
                json!({ "message": "Invalid two-factor code", "code": 60008 }),
            ),
            (200, json!({ "token": "proof" })),
            (200, json!({ "code": "new-link" })),
        ])
        .await;
        let news = windows(&http, |news| match news {
            News::Asked(_) => Some(Proof::Verify {
                kind: "totp".into(),
                data: "000000".into(),
            }),
            News::Refused { .. } => Some(Proof::Verify {
                kind: "totp".into(),
                data: "123456".into(),
            }),
            _ => None,
        });
        // (The change of a server's link, the way every settings page sends its own.)
        let answer = http
            .request(
                Method::PATCH,
                "/guilds/1/vanity-url",
                Some(json!({ "code": "new-link" })),
            )
            .await
            .unwrap();
        assert_eq!(answer["code"], "new-link");
        assert_eq!(
            server.await.unwrap(),
            [
                r#"PATCH /guilds/1/vanity-url | {"code":"new-link"}"#,
                r#"POST /mfa/finish | {"ticket":"t1","mfa_type":"totp","data":"000000"}"#,
                r#"POST /mfa/finish | {"ticket":"t1","mfa_type":"totp","data":"123456"}"#,
                r#"PATCH /guilds/1/vanity-url | x-discord-mfa-authorization: proof | {"code":"new-link"}"#,
            ]
        );
        assert_eq!(
            told(&news),
            ["asked verify first", "refused: Invalid two-factor code"]
        );
        // Then the window can go.
        assert!(news.open.lock().unwrap().iter().all(Check::is_over));
    }

    /// Whatever way a request goes out, both can be wanted for it, and what was
    /// shown for the first stays with it.
    #[tokio::test]
    async fn account_changes_and_uploads_pass_too() {
        let verify =
            json!({ "code": 60003, "mfa": { "ticket": "t", "methods": [{ "type": "password" }] } });
        let captcha = json!({ "captcha_key": ["captcha-required"], "captcha_sitekey": "s" });
        let person = |news: &News| match news {
            News::Asked(Check {
                wanted: Wanted::Captcha(_),
                ..
            }) => Some(Proof::Captcha(CaptchaAnswer {
                key: "solved".into(),
                ..Default::default()
            })),
            News::Asked(_) => Some(Proof::Verify {
                kind: "password".into(),
                data: "a password".into(),
            }),
            _ => None,
        };
        let (http, server) = discord(vec![
            (401, verify.clone()),
            (200, json!({ "token": "proof" })),
            (400, captcha.clone()),
            (200, json!({ "id": "1" })),
        ])
        .await;
        windows(&http, person);
        assert_eq!(
            http.request_raw(Method::PATCH, "/users/@me", Some(json!({})), &[])
                .await
                .unwrap(),
            (200, json!({ "id": "1" }))
        );
        let seen = server.await.unwrap();
        assert!(
            seen[3].contains("x-discord-mfa-authorization: proof")
                && seen[3].contains("x-captcha-key: solved"),
            "{seen:?}"
        );

        let (http, server) = discord(vec![(400, captcha), (201, json!({ "id": "2" }))]).await;
        windows(&http, person);
        let file = ("a.png".to_string(), vec![1, 2, 3], "image/png".to_string());
        assert_eq!(
            http.upload_form("/guilds/1/stickers", &[("name".into(), "a".into())], file)
                .await
                .unwrap()["id"],
            "2"
        );
        let seen = server.await.unwrap();
        assert!(
            seen[1].contains("x-captcha-key: solved") && seen[1].contains("a.png"),
            "{seen:?}"
        );
    }

    /// What a request was made from can change while it waits (somebody else
    /// gives the same member a role): then the renewed one goes out.
    #[tokio::test]
    async fn a_request_can_be_renewed_while_it_waits() {
        let member = |roles: &[&str]| Request {
            method: Method::PATCH,
            path: "/guilds/1/members/2".into(),
            body: Some(json!({ "roles": roles })),
        };
        let verify =
            json!({ "code": 60003, "mfa": { "ticket": "t", "methods": [{ "type": "totp" }] } });
        let captcha = json!({ "captcha_key": ["captcha-required"], "captcha_sitekey": "s" });
        let (http, server) = discord(vec![
            (400, captcha),
            (401, verify),
            (200, json!({ "token": "proof" })),
            (200, json!({})),
        ])
        .await;
        let open = Mutex::new(Vec::new());
        http.on_check(move |news| {
            let News::Asked(check) = news else { return };
            assert!(check.request.body.is_some());
            match check.wanted {
                Wanted::Captcha(_) => check.prove_for(
                    Proof::Captcha(CaptchaAnswer {
                        key: "solved".into(),
                        ..Default::default()
                    }),
                    Some(member(&["3", "4"])),
                ),
                Wanted::Verify { .. } => check.prove_for(
                    Proof::Verify {
                        kind: "totp".into(),
                        data: "123456".into(),
                    },
                    Some(member(&["3", "4", "5"])),
                ),
            }
            open.lock().unwrap().push(check);
        });
        let Request { method, path, body } = member(&["3"]);
        http.request(method, &path, body).await.unwrap();
        let bodies: Vec<String> = server
            .await
            .unwrap()
            .iter()
            .filter(|seen| seen.starts_with("PATCH"))
            .map(|seen| seen.rsplit(" | ").next().unwrap().to_string())
            .collect();
        assert_eq!(
            bodies,
            [
                r#"{"roles":["3"]}"#,
                r#"{"roles":["3","4"]}"#,
                r#"{"roles":["3","4","5"]}"#
            ]
        );
    }

    #[tokio::test]
    async fn closing_the_window_gives_the_request_up() {
        let wants = json!({ "captcha_key": ["captcha-required"], "captcha_sitekey": "s" });
        let (http, server) = discord(vec![(400, wants)]).await;
        windows(&http, |_| None);
        let e = http
            .request(Method::POST, "/users/@me/relationships", Some(json!({})))
            .await
            .unwrap_err();
        assert_eq!(
            (GivenUp::of(&e), format!("{e:#}").as_str()),
            (Some(GivenUp::Captcha), "Discord wanted a captcha")
        );
        assert_eq!(server.await.unwrap().len(), 1);
    }

    /// Closed while Discord still looks at the code: then nothing is to be
    /// done with it any more.
    #[tokio::test]
    async fn closing_it_after_the_code_does_too() {
        let verify =
            json!({ "code": 60003, "mfa": { "ticket": "t", "methods": [{ "type": "totp" }] } });
        let (http, server) = discord(vec![(401, verify), (200, json!({ "token": "proof" }))]).await;
        http.on_check(|news| {
            if let News::Asked(check) = news {
                check.prove(Proof::Verify {
                    kind: "totp".into(),
                    data: "123456".into(),
                });
            }
        });
        let e = http
            .request(Method::DELETE, "/guilds/1", None)
            .await
            .unwrap_err();
        assert_eq!(GivenUp::of(&e), Some(GivenUp::Verify));
        assert_eq!(
            server.await.unwrap(),
            [
                "DELETE /guilds/1 | ",
                r#"POST /mfa/finish | {"ticket":"t","mfa_type":"totp","data":"123456"}"#
            ]
        );
    }

    /// (Some captchas solve themselves.)
    #[tokio::test]
    async fn captchas_discord_never_takes_come_to_an_end() {
        let wants = json!({ "captcha_key": ["captcha-required"], "captcha_sitekey": "s" });
        let most = MOST_CAPTCHAS as usize;
        let (http, server) = discord(vec![(400, wants); most + 1]).await;
        let news = windows(&http, |_| {
            Some(Proof::Captcha(CaptchaAnswer {
                key: "solved".into(),
                ..Default::default()
            }))
        });
        let e = http.request(Method::POST, "/a", None).await.unwrap_err();
        assert_eq!(GivenUp::of(&e), Some(GivenUp::Captcha));
        assert_eq!(server.await.unwrap().len(), most + 1);
        assert_eq!(told(&news).len(), most);
    }

    /// Discord can want a captcha for the verification, and another
    /// verification for the request it was for: then with the new ticket.
    #[tokio::test]
    async fn a_verification_can_take_more_than_one_step() {
        let verify = |ticket: &str| json!({ "message": "Two factor is required for this operation", "code": 60003, "mfa": { "ticket": ticket, "methods": [{ "type": "totp" }] } });
        let captcha = json!({ "captcha_key": ["captcha-required"], "captcha_sitekey": "s" });
        let (http, server) = discord(vec![
            (401, verify("t1")),
            (400, captcha),
            (200, json!({ "token": "one" })),
            (401, verify("t2")),
            (200, json!({ "token": "two" })),
            (200, json!({ "ok": true })),
        ])
        .await;
        let news = windows(&http, |news| match news {
            News::Asked(Check {
                wanted: Wanted::Captcha(_),
                ..
            }) => Some(Proof::Captcha(CaptchaAnswer {
                key: "solved".into(),
                ..Default::default()
            })),
            _ => Some(Proof::Verify {
                kind: "totp".into(),
                data: "123456".into(),
            }),
        });
        http.request(Method::DELETE, "/guilds/1", None)
            .await
            .unwrap();
        assert_eq!(
            server.await.unwrap(),
            [
                "DELETE /guilds/1 | ",
                r#"POST /mfa/finish | {"ticket":"t1","mfa_type":"totp","data":"123456"}"#,
                r#"POST /mfa/finish | x-captcha-key: solved | {"ticket":"t1","mfa_type":"totp","data":"123456"}"#,
                "DELETE /guilds/1 | x-discord-mfa-authorization: one | ",
                r#"POST /mfa/finish | {"ticket":"t2","mfa_type":"totp","data":"123456"}"#,
                "DELETE /guilds/1 | x-discord-mfa-authorization: two | ",
            ]
        );
        assert_eq!(
            told(&news),
            [
                "asked verify first",
                "asked captcha first",
                "refused anew: Two factor is required for this operation"
            ]
        );
    }

    /// Without windows (another account's logout) a refusal is just that. And
    /// a limit is told to the person, while whoever asked still gets the error.
    #[tokio::test]
    async fn other_refusals_go_to_whoever_asked() {
        let wants = json!({ "captcha_key": ["captcha-required"], "captcha_rqtoken": "secret" });
        let (http, server) = discord(vec![(400, wants)]).await;
        let e = http.request(Method::POST, "/a", None).await.unwrap_err();
        assert_eq!(
            (GivenUp::of(&e), format!("{e:#}").as_str()),
            (None, "Discord returned 400: Discord refused that.")
        );
        server.await.unwrap();
        let (http, server) = discord(vec![(
            403,
            json!({ "message": "Limited", "code": 340_000 }),
        )])
        .await;
        let news = windows(&http, |_| None);
        let e = http
            .request(Method::PUT, "/users/@me/relationships/2", None)
            .await
            .unwrap_err();
        assert_eq!(crate::http::ApiError::code_of(&e), Some(340_000));
        server.await.unwrap();
        assert_eq!(told(&news), ["Account"]);
    }
}
