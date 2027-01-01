//! Pictures, downloaded from Discord's servers the way a browser downloads
//! those of a page.
//!
//! They used to come over a connection that was plainly no browser's, while
//! everything else at Discord goes over one that looks like it (see
//! [`crate::fingerprint`]). Some networks (a VPN's, a provider's, a filter's)
//! let a browser through to Discord and stop the rest: the messages came and
//! their pictures didn't. Where it is the other way round, the plain
//! connection goes on being used. And where the server that shrinks pictures
//! can't be reached at all, the other one has them whole.

use crate::http::{browser_client, https_only_redirects, Wire};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a connection may take to be made. A filter that stops one mostly
/// just never answers.
const CONNECT: Duration = Duration::from_secs(10);
/// How long a download may stand still. (It used to get 30 s in all: on a
/// slow line a dozen big pictures at once take longer than that, so none of
/// them ever came.)
const STALLED: Duration = Duration::from_secs(30);
/// How long a download may take in all.
const WHOLE: Duration = Duration::from_secs(600);
/// How often a connection in use is asked whether it's still there. (One that
/// died without a word, as after a change of network, would take every new
/// picture with it.)
const STILL_THERE: Duration = Duration::from_secs(10);
/// How long pictures are asked for whole before the server that shrinks them
/// is tried again.
const SHRUNK_AGAIN: Duration = Duration::from_secs(600);

/// Whether `url` is on one of the servers that Discord's own pictures, and
/// the ones people post, come from.
pub fn is_discords(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let proxy = host.strip_prefix("images-ext-").and_then(|h| h.strip_suffix(".discordapp.net"));
    matches!(host, "cdn.discordapp.com" | "media.discordapp.net") || proxy.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Where the picture that `url` has Discord shrink is to be had whole, or the
/// sticker once more: the other server shrinks those as well. (Not a video's
/// first frame, or a kind of picture RustCord can't read: only the server that
/// shrinks them makes a picture of those.)
fn whole_picture(url: &str) -> Option<String> {
    let (file, query) = url.strip_prefix("https://media.discordapp.net")?.split_once('?')?;
    if file.starts_with("/stickers/") {
        return Some(format!("https://cdn.discordapp.com{file}?{query}"));
    }
    let sent = file.starts_with("/attachments/") || file.starts_with("/ephemeral-attachments/");
    let (_, ending) = file.rsplit_once('.').filter(|_| sent)?;
    if !["png", "jpg", "jpeg", "gif", "webp"].iter().any(|e| ending.eq_ignore_ascii_case(e)) {
        return None;
    }
    let signature: Vec<&str> = query.split('&').filter(|p| ["ex=", "is=", "hm="].iter().any(|name| p.starts_with(name))).collect();
    Some(format!("https://cdn.discordapp.com{file}?{}", signature.join("&")))
}

/// One file (a picture to save, a video), over a connection of its own and
/// for as long as it takes.
pub async fn get(url: &str) -> Result<Answer, Refused> {
    Pictures::new("RustCord", 1).get(url, Some(Duration::from_secs(24 * 60 * 60))).await
}

/// What pictures are downloaded with, on Discord's servers and elsewhere.
#[derive(Clone)]
pub struct Pictures(Arc<Ways>);

struct Ways {
    browser: wreq::Client,
    plain: reqwest::Client,
    /// Discord's servers are asked the plain way: it brought a picture where
    /// the browser's way didn't.
    plainly: AtomicBool,
    shrinking: Mutex<Shrinking>,
}

/// How the server that shrinks pictures does.
#[derive(Default)]
struct Shrinking {
    /// How many in a row came only from the other one.
    missed: u8,
    /// Pictures are asked for whole, since then.
    whole: Option<Instant>,
}

impl Shrinking {
    /// Whether the next picture is asked for whole. (Now and then one asks the
    /// server that shrinks them after all.)
    fn whole(&mut self) -> bool {
        match &mut self.whole {
            None => false,
            Some(since) if since.elapsed() < SHRUNK_AGAIN => true,
            Some(since) => {
                *since = Instant::now();
                false
            }
        }
    }

    fn came(&mut self) {
        *self = Self::default();
    }

    /// (One may just have been unlucky.)
    fn missed(&mut self) {
        self.missed = self.missed.saturating_add(1);
        if self.missed >= 2 && self.whole.is_none() {
            log::info!("pictures: the server that shrinks them can't be reached, they're loaded whole for now");
            self.whole = Some(Instant::now());
        }
    }
}

impl Pictures {
    /// `name`: what the plain connection calls itself. `at_once`: how many
    /// pictures are downloaded at the same time.
    pub fn new(name: &str, at_once: usize) -> Self {
        let browser = browser_client(Wire::Http2)
            .redirect(wreq::redirect::Policy::limited(10))
            // (Here and below: never plain http, by a redirect either.)
            .https_only(true)
            .pool_max_idle_per_host(at_once)
            .connect_timeout(CONNECT)
            .read_timeout(STALLED)
            .timeout(WHOLE)
            .build()
            .expect("the browser's way to pictures");
        let plain = crate::trust::client()
            .user_agent(name)
            .redirect(https_only_redirects())
            .pool_max_idle_per_host(at_once)
            .http2_keep_alive_interval(STILL_THERE)
            .http2_keep_alive_timeout(STILL_THERE)
            .connect_timeout(CONNECT)
            .read_timeout(STALLED)
            .timeout(WHOLE)
            .build()
            .expect("the plain way to pictures");
        Self::of(browser, plain)
    }

    fn of(browser: wreq::Client, plain: reqwest::Client) -> Self {
        Self(Arc::new(Ways { browser, plain, plainly: AtomicBool::new(false), shrinking: Default::default() }))
    }

    /// Asks for the picture at `url`, which may take as long as `within` says
    /// (or a good while).
    pub async fn get(&self, url: &str, within: Option<Duration>) -> Result<Answer, Refused> {
        if !is_discords(url) {
            return self.one_way(url, within, true).await;
        }
        let Some(whole) = whole_picture(url) else { return self.either_way(url, within).await };
        self.shrunk_or_whole(url, &whole, within).await
    }

    /// The picture as it was asked for (`url`), or from the server that has it
    /// `whole` where the one that shrinks them doesn't bring it.
    async fn shrunk_or_whole(&self, url: &str, whole: &str, within: Option<Duration>) -> Result<Answer, Refused> {
        let shrinking = || self.0.shrinking.lock().expect("pictures");
        let whole_first = shrinking().whole();
        let first = self.either_way(if whole_first { whole } else { url }, within).await;
        let why = match first {
            Err(why) if !why.is_gone() => why,
            Err(gone) => return Err(gone),
            Ok(answer) if whole_first => return Ok(answer),
            Ok(answer) => return Ok(answer.shrunk()),
        };
        let Ok(other) = self.either_way(if whole_first { url } else { whole }, within).await else { return Err(why) };
        if whole_first {
            return Ok(other.shrunk());
        }
        // (Whatever else it says is about that one picture.)
        if why.is_the_ways() {
            shrinking().missed();
        }
        Ok(other)
    }

    /// The way that worked last, and the other one if that is stopped.
    async fn either_way(&self, url: &str, within: Option<Duration>) -> Result<Answer, Refused> {
        let plainly = self.0.plainly.load(Relaxed);
        let mut answer = self.one_way(url, within, plainly).await;
        let mut way = plainly;
        if answer.as_ref().is_err_and(Refused::is_the_ways) {
            let other = self.one_way(url, within, !plainly).await;
            // (Neither may work: without a network, say.)
            if !other.as_ref().is_err_and(Refused::is_the_ways) {
                (answer, way) = (other, !plainly);
                self.prefer(way);
            }
        }
        if let Ok(answer) = &mut answer {
            answer.from = Some(Came { pictures: self.clone(), plainly: way, shrunk: false });
        }
        answer
    }

    async fn one_way(&self, url: &str, within: Option<Duration>, plainly: bool) -> Result<Answer, Refused> {
        if plainly {
            let mut request = self.0.plain.get(url);
            if let Some(within) = within {
                request = request.timeout(within);
            }
            let answer = request.send().await?;
            let kind = answer.headers().get("content-type").and_then(|v| v.to_str().ok()).map(String::from);
            Refused::unless_fine(answer.status().as_u16(), kind.as_deref())?;
            return Ok(Answer { length: answer.content_length(), kind, body: Body::Plain(answer), from: None });
        }
        let mut request = crate::fingerprint::picture_load(&self.0.browser, url);
        if let Some(within) = within {
            request = request.timeout(within);
        }
        let answer = request.send().await?;
        let kind = answer.headers().get("content-type").and_then(|v| v.to_str().ok()).map(String::from);
        Refused::unless_fine(answer.status().as_u16(), kind.as_deref())?;
        Ok(Answer { length: answer.content_length(), kind, body: Body::Browser(Box::pin(answer.bytes_stream())), from: None })
    }

    /// Discord's servers are asked this way first from now on.
    fn prefer(&self, plainly: bool) {
        if self.0.plainly.swap(plainly, Relaxed) != plainly {
            let way = if plainly { "plain" } else { "browser's" };
            log::info!("pictures: Discord's servers are asked the {way} way now, the other one was stopped");
        }
    }
}

/// A picture on its way.
pub struct Answer {
    /// How many bytes it has, if the server says so.
    pub length: Option<u64>,
    /// What kind of file the server calls it.
    pub kind: Option<String>,
    body: Body,
    from: Option<Came>,
}

/// Which way a picture came from Discord's servers.
struct Came {
    pictures: Pictures,
    plainly: bool,
    /// From the one that shrinks them.
    shrunk: bool,
}

enum Body {
    Browser(Pin<Box<dyn Stream<Item = wreq::Result<Bytes>> + Send>>),
    Plain(reqwest::Response),
}

impl Answer {
    fn shrunk(mut self) -> Self {
        if let Some(from) = &mut self.from {
            from.shrunk = true;
        }
        self
    }

    /// The next piece of it; none once all of it is here.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, Refused> {
        let piece = match &mut self.body {
            Body::Browser(pieces) => pieces.next().await.transpose().map_err(Refused::from),
            Body::Plain(answer) => answer.chunk().await.map_err(Refused::from),
        };
        if let Some(from) = &self.from {
            let shrinking = || from.pictures.0.shrinking.lock().expect("pictures");
            match &piece {
                // Some filters let a connection begin and stop it after a few KB. The
                // picture is asked for again later: the other way then.
                Err(_) => {
                    from.pictures.prefer(!from.plainly);
                    if from.shrunk {
                        shrinking().missed();
                    }
                }
                // (Not before: what is stopped half way hasn't come.)
                Ok(None) if from.shrunk => shrinking().came(),
                Ok(_) => {}
            }
        }
        piece
    }
}

/// Why a picture didn't come.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    /// What the server answered, if it did.
    pub status: Option<u16>,
    pub timed_out: bool,
    /// (Without the address: a link to somebody's file is signed.)
    why: String,
}

impl Refused {
    /// (What stops a connection may answer itself, with a page that says so. And
    /// a part of a file, or none of it, is not the file.)
    fn unless_fine(status: u16, kind: Option<&str>) -> Result<(), Self> {
        if !matches!(status, 200 | 203) {
            return Err(Self { status: Some(status), timed_out: false, why: format!("the server answered {status}") });
        }
        if kind.is_some_and(|kind| kind.starts_with("text/html")) {
            return Err(Self { status: None, timed_out: false, why: "a web page came instead".into() });
        }
        Ok(())
    }

    /// Whether it may be down to the way it was asked for: no answer at all, or
    /// one that the servers' edge gives to what it doesn't let in.
    fn is_the_ways(&self) -> bool {
        self.status.is_none_or(|status| status == 403)
    }

    /// There is no such picture (any more), wherever it is asked for.
    fn is_gone(&self) -> bool {
        matches!(self.status, Some(404 | 410))
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.why)
    }
}

/// `words` without the addresses in them: a link to somebody's file is signed.
fn without_addresses(words: &str) -> String {
    let mut plain = String::new();
    let mut rest = words;
    while let Some(at) = rest.find("https://").into_iter().chain(rest.find("http://")).min() {
        plain.push_str(&rest[..at]);
        plain.push_str("(address)");
        rest = &rest[at..];
        rest = &rest[rest.find(|c: char| c.is_whitespace() || c == '"').unwrap_or(rest.len())..];
    }
    plain + rest
}

/// An error with what caused it, and what caused that.
fn in_words(error: &dyn std::error::Error) -> String {
    let mut words = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        words = format!("{words}: {error}");
        cause = error.source();
    }
    words
}

impl From<reqwest::Error> for Refused {
    fn from(error: reqwest::Error) -> Self {
        let error = error.without_url();
        Self { status: error.status().map(|s| s.as_u16()), timed_out: error.is_timeout(), why: without_addresses(&in_words(&error)) }
    }
}

impl From<wreq::Error> for Refused {
    fn from(error: wreq::Error) -> Self {
        let error = error.without_uri();
        // (These say what caused them themselves.)
        Self { status: error.status().map(|s| s.as_u16()), timed_out: error.is_timeout(), why: without_addresses(&error.to_string()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn a_shrunk_picture_is_to_be_had_whole() {
        let whole = |url: &str| whole_picture(&format!("https://media.discordapp.net{url}"));
        assert_eq!(
            whole("/attachments/1/2/a.b.PNG?ex=1&is=2&hm=3&width=400&height=300").as_deref(),
            Some("https://cdn.discordapp.com/attachments/1/2/a.b.PNG?ex=1&is=2&hm=3")
        );
        assert_eq!(
            whole("/ephemeral-attachments/1/2/a.webp?ex=1&is=2&hm=3&=&format=webp").as_deref(),
            Some("https://cdn.discordapp.com/ephemeral-attachments/1/2/a.webp?ex=1&is=2&hm=3")
        );
        for sticker in ["/stickers/1.png?size=160&passthrough=false", "/stickers/1.gif?size=160"] {
            assert_eq!(whole(sticker), Some(format!("https://cdn.discordapp.com{sticker}")));
        }
        // A video's first frame, a kind RustCord can't read, a link's picture.
        for only_there in ["/attachments/1/2/a.mp4?ex=1&format=webp", "/attachments/1/2/a.heic?ex=1&format=webp", "/attachments/1/2/a?ex=1"] {
            assert_eq!(whole(only_there), None, "{only_there}");
        }
        assert_eq!(whole_picture("https://images-ext-1.discordapp.net/external/x/https/example.com/a.png?width=4"), None);
        assert_eq!(whole_picture("https://cdn.discordapp.com/attachments/1/2/a.png?ex=1"), None);
    }

    #[tokio::test]
    async fn a_picture_comes_whole_where_the_server_that_shrinks_them_is_stopped() {
        let pictures = pictures();
        let (stopped, asked) = server(|_| None);
        let (there, _) = server(|_| Some(FINE));
        for _ in 0..2 {
            assert!(pictures.shrunk_or_whole(&stopped, &there, None).await.is_ok());
        }
        // The next ones aren't kept waiting for it.
        let before = asked.lock().unwrap().len();
        assert!(pictures.shrunk_or_whole(&stopped, &there, None).await.is_ok());
        assert_eq!(asked.lock().unwrap().len(), before);
        // Until it is the other one that doesn't bring them.
        let (shrinks, _) = server(|_| Some(FINE));
        assert_eq!(all_of(pictures.shrunk_or_whole(&shrinks, &stopped, None).await).await, Ok(b"ok".to_vec()));
        assert!(!pictures.0.shrinking.lock().unwrap().whole());
    }

    /// (It begins well each time, whichever way it is asked for.)
    #[tokio::test]
    async fn a_picture_comes_whole_where_the_shrunk_ones_always_stop_half_way() {
        let pictures = pictures();
        let (stops, _) = server(|_| Some(CUT_OFF));
        let (there, _) = server(|_| Some(FINE));
        for _ in 0..2 {
            assert_eq!(all_of(pictures.shrunk_or_whole(&stops, &there, None).await).await, Err(None));
        }
        assert_eq!(all_of(pictures.shrunk_or_whole(&stops, &there, None).await).await, Ok(b"ok".to_vec()));
    }

    #[tokio::test]
    async fn part_of_a_file_is_not_the_file() {
        let pictures = pictures();
        for (answer, status) in [(PART, 206), (NOTHING, 204)] {
            let (url, _) = server(if answer == PART { |_| Some(PART) } else { |_| Some(NOTHING) });
            assert_eq!(whole(&pictures, &url).await, Err(Some(status)));
        }
    }

    #[tokio::test]
    async fn one_picture_that_cant_be_shrunk_says_nothing_about_the_rest() {
        let pictures = pictures();
        let (there, asked) = server(|_| Some(FINE));
        for answer in [BROKEN, PAGE] {
            let (broken, _) = server(if answer == BROKEN { |_| Some(BROKEN) } else { |_| Some(PAGE) });
            assert!(pictures.shrunk_or_whole(&broken, &there, None).await.is_ok(), "{answer}");
        }
        // (The page counts, once.)
        assert_eq!(pictures.0.shrinking.lock().unwrap().missed, 1);
        // What isn't there is only asked for where it should be.
        let before = asked.lock().unwrap().len();
        let (gone, _) = server(|_| Some(GONE));
        assert_eq!(pictures.shrunk_or_whole(&gone, &there, None).await.err().unwrap().status, Some(404));
        assert_eq!(asked.lock().unwrap().len(), before);
    }

    #[test]
    fn an_error_names_no_address() {
        assert_eq!(without_addresses("a (https://a.example/x_(1).png?hm=1): http://b/c \"https://d\" e"), "a ((address) (address) \"(address)\" e");
        assert_eq!(without_addresses("timed out"), "timed out");
    }

    #[test]
    fn discords_picture_servers_are_known() {
        for url in [
            "https://cdn.discordapp.com/avatars/1/a.webp?size=80",
            "https://media.discordapp.net/attachments/1/2/a.png?ex=1",
            "https://images-ext-1.discordapp.net/external/x/https/example.com/a.png",
            "https://cdn.discordapp.com",
        ] {
            assert!(is_discords(url), "{url}");
        }
        for url in [
            "http://cdn.discordapp.com/a.png",
            "https://cdn.discordapp.com.example.com/a.png",
            "https://example.com/cdn.discordapp.com/a.png",
            "https://cdn.discordapp.com@example.com/a.png",
            "https://images-ext-.discordapp.net/a.png",
            "https://images-ext-x.discordapp.net/a.png",
            "https://cdn.jsdelivr.net/gh/jdecked/twemoji@17.0.2/assets/72x72/1f600.png",
        ] {
            assert!(!is_discords(url), "{url}");
        }
    }

    /// A server that answers as `answer` says, by whether a browser asks; and
    /// who asked it, in turn. (No answer: it hangs up.)
    fn server(answer: fn(bool) -> Option<&'static str>) -> (String, Arc<Mutex<Vec<bool>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.png", listener.local_addr().unwrap());
        let asked: Arc<Mutex<Vec<bool>>> = Default::default();
        let who = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let n = stream.read(&mut request).unwrap_or(0);
                let browser = String::from_utf8_lossy(&request[..n]).contains("Mozilla/5.0");
                who.lock().unwrap().push(browser);
                if let Some(answer) = answer(browser) {
                    let _ = write!(stream, "HTTP/1.1 {answer}");
                }
            }
        });
        (url, asked)
    }

    const FINE: &str = "200 OK\r\nContent-Type: image/png\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    const CUT_OFF: &str = "200 OK\r\nContent-Length: 200\r\nConnection: close\r\n\r\nok";
    const STOPPED: &str = "403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const GONE: &str = "404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const BROKEN: &str = "500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const PART: &str = "206 Partial Content\r\nContent-Range: bytes 0-1/9\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    const NOTHING: &str = "204 No Content\r\nConnection: close\r\n\r\n";
    const PAGE: &str = "200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno";

    fn pictures() -> Pictures {
        Pictures::of(browser_client(Wire::Http1).no_proxy().build().unwrap(), reqwest::Client::builder().user_agent("RustCord/test").no_proxy().build().unwrap())
    }

    /// The whole picture, or the server's answer when it isn't one.
    async fn whole(pictures: &Pictures, url: &str) -> Result<Vec<u8>, Option<u16>> {
        all_of(pictures.either_way(url, None).await).await
    }

    async fn all_of(answer: Result<Answer, Refused>) -> Result<Vec<u8>, Option<u16>> {
        let mut answer = answer.map_err(|e| e.status)?;
        let mut whole = Vec::new();
        while let Some(piece) = answer.chunk().await.map_err(|e| e.status)? {
            whole.extend_from_slice(&piece);
        }
        Ok(whole)
    }

    #[tokio::test]
    async fn a_picture_comes_whichever_way_is_open() {
        for stopped in [None, Some(STOPPED)] {
            // (The two answers to a browser, and to the rest.)
            let only_browsers: fn(bool) -> Option<&'static str> = if stopped.is_none() { |b| b.then_some(FINE) } else { |b| Some(if b { FINE } else { STOPPED }) };
            let no_browsers: fn(bool) -> Option<&'static str> = if stopped.is_none() { |b| (!b).then_some(FINE) } else { |b| Some(if b { STOPPED } else { FINE }) };
            let pictures = pictures();
            let (url, asked) = server(no_browsers);
            assert_eq!(whole(&pictures, &url).await, Ok(b"ok".to_vec()));
            // The plain way comes first from then on.
            let before = asked.lock().unwrap().len();
            assert_eq!(whole(&pictures, &url).await, Ok(b"ok".to_vec()));
            assert_eq!(asked.lock().unwrap()[before..], [false]);
            // Until that is what's stopped.
            let (url, asked) = server(only_browsers);
            assert_eq!(whole(&pictures, &url).await, Ok(b"ok".to_vec()));
            let before = asked.lock().unwrap().len();
            assert_eq!(whole(&pictures, &url).await, Ok(b"ok".to_vec()));
            assert_eq!(asked.lock().unwrap()[before..], [true]);
        }
    }

    #[tokio::test]
    async fn what_isnt_there_is_asked_for_once() {
        let pictures = pictures();
        let (url, asked) = server(|_| Some(GONE));
        assert_eq!(whole(&pictures, &url).await, Err(Some(404)));
        assert_eq!(*asked.lock().unwrap(), [true]);
        // Stopped both ways: nothing changes.
        let (url, _) = server(|_| Some(STOPPED));
        assert_eq!(whole(&pictures, &url).await, Err(Some(403)));
        let nobody = "http://127.0.0.1:9/a.png";
        assert_eq!(whole(&pictures, nobody).await, Err(None));
        assert!(!pictures.0.plainly.load(Relaxed));
    }

    #[tokio::test]
    async fn a_picture_cut_off_half_way_is_asked_for_the_other_way_next() {
        let pictures = pictures();
        let (url, _) = server(|browser| Some(if browser { CUT_OFF } else { FINE }));
        assert_eq!(whole(&pictures, &url).await, Err(None));
        assert_eq!(whole(&pictures, &url).await, Ok(b"ok".to_vec()));
    }

    #[tokio::test]
    async fn an_error_doesnt_name_the_address() {
        let pictures = pictures();
        for plainly in [false, true] {
            let refused = pictures.one_way("http://127.0.0.1:9/a.png?hm=signature", None, plainly).await.err().unwrap();
            assert!(!refused.to_string().contains("signature"), "{refused}");
        }
    }

    /// `cargo test -p discord --lib pictures -- --ignored`: both ways to the
    /// real servers, with one of Discord's own default avatars.
    #[tokio::test]
    #[ignore = "asks Discord"]
    async fn both_ways_bring_the_same_picture() {
        let pictures = Pictures::new("RustCord/test", 2);
        for plainly in [false, true] {
            let started = std::time::Instant::now();
            let mut answer = pictures.one_way("https://cdn.discordapp.com/embed/avatars/0.png", None, plainly).await.unwrap();
            let (length, kind) = (answer.length, answer.kind.clone());
            let mut size = 0;
            while let Some(piece) = answer.chunk().await.unwrap() {
                size += piece.len();
            }
            println!("plainly {plainly}: {size} bytes of {length:?}, {kind:?}, {} ms", started.elapsed().as_millis());
            assert!(size > 100 && kind.as_deref() == Some("image/png"));
        }
    }
}
