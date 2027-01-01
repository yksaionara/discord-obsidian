//! Translating online, for those who pick that engine in the Translate
//! plugin's settings, which say where the text goes: to MyMemory, whose engine
//! copes with slang and abbreviations ("slv mn, cm c ta bro?"), and to Google
//! Translate for what MyMemory can't do. Only the prose is sent: mentions,
//! links, emoji and code stay here, as with the offline models.

use super::{detect, identifier, network, prose, tag, Held, Job, Piece, State};
use discord::model::Id;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// MyMemory's longest text, in bytes.
const MYMEMORY_LONGEST: usize = 500;
/// How long MyMemory is left alone once its free quota for the day is used up.
const QUOTA_PAUSE: Duration = Duration::from_secs(60 * 60);
/// One request at most, and all of a message's.
const TIMEOUT: Duration = Duration::from_secs(15);
const DEADLINE: Duration = Duration::from_secs(40);
/// The most runs of prose one message is sent in, and the longest answer.
const MOST_RUNS: usize = 40;
const LONGEST_ANSWER: usize = 256 * 1024;
/// "Undetermined": a language RustCord has no name for.
const UNKNOWN: &str = "und";

/// Hands out the [`Permit`]s, and takes them all back when online
/// translation is switched off or another account takes over.
#[derive(Default)]
pub(super) struct Permits {
    current: Arc<AtomicU64>,
    account: Option<Id>,
}

impl Permits {
    pub(super) fn give(&self) -> Permit {
        Permit { current: self.current.clone(), number: self.current.load(Ordering::Acquire) }
    }

    pub(super) fn hold_for(&mut self, account: Option<Id>) {
        if self.account != account {
            self.account = account;
            self.current.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// A text may be sent, until it's taken back.
pub(super) struct Permit {
    current: Arc<AtomicU64>,
    number: u64,
}

impl Permit {
    fn holds(&self) -> bool {
        self.current.load(Ordering::Acquire) == self.number
    }
}

pub(super) fn translate(job: &Job, permit: &Permit, pieces: &[Piece], held: &mut Held, send: &dyn Fn(State)) -> Result<State, String> {
    send(State::Working);
    // (All of the message tells its language better than a piece of it. Google
    // tells one RustCord can't.)
    let from = match job.from {
        Some(from) => Some(from),
        None => detect(identifier(held), &prose(pieces), &job.context),
    };
    if from == Some(job.to) {
        return Ok(State::Same(job.to));
    }
    if pieces.iter().filter(|p| p.translate).count() > MOST_RUNS {
        return Err(failed(&"too many pieces"));
    }
    let until = Instant::now() + DEADLINE;
    let mut out = String::with_capacity(job.text.len());
    let mut languages = Vec::new();
    for piece in pieces {
        let core = piece.text.trim();
        if !piece.translate || core.is_empty() {
            out.push_str(piece.text);
            continue;
        }
        let (text, language) = run(held, permit, until, core, from, job.to)?;
        languages.push(language);
        let (lead, trail) = (piece.text.len() - piece.text.trim_start().len(), piece.text.trim_end().len());
        out.push_str(&piece.text[..lead]);
        out.push_str(&text);
        out.push_str(&piece.text[trail..]);
    }
    // (Never an empty translation in a message's or a message box's place.)
    if out.trim().is_empty() {
        return Err(crate::i18n::tr("The translation came out empty").to_string());
    }
    Ok(match source(&languages, job.to) {
        Some(from) => State::Done { text: out, from },
        None => State::Same(job.to),
    })
}

/// What the message was translated from: the first of its runs' languages that
/// isn't the one it went into. None when every run was in that already.
fn source(languages: &[&'static str], to: &str) -> Option<&'static str> {
    languages.iter().copied().find(|l| *l != to)
}

/// How long the next request may take, if it may be made at all.
fn time_left(permit: &Permit, until: Instant) -> Result<Duration, String> {
    if !permit.holds() {
        return Err(crate::i18n::tr("The translator stopped").to_string());
    }
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() { Err(failed(&"timed out")) } else { Ok(left.min(TIMEOUT)) }
}

/// One run of prose, translated, and the language it's in.
fn run(held: &mut Held, permit: &Permit, until: Instant, text: &str, from: Option<&'static str>, to: &'static str) -> Result<(String, &'static str), String> {
    let quota = held.mymemory_again.is_none_or(|at| Instant::now() >= at);
    // (MyMemory has to be told the language.)
    if let Some(from) = from.filter(|_| quota && text.len() <= MYMEMORY_LONGEST) {
        match mymemory(held, permit, until, text, from, to) {
            Ok(translated) => return Ok((translated, from)),
            Err(Refused::Quota) => held.mymemory_again = Some(Instant::now() + QUOTA_PAUSE),
            Err(Refused::Other(e)) => log::info!("translate: MyMemory couldn't ({e}), asking Google"),
        }
    }
    google(held, permit, until, text, from, to)
}

/// The services' own client. It follows no redirect and names no page it
/// comes from: either would hand the text to somebody else.
fn web(held: &mut Held) -> Result<(&tokio::runtime::Runtime, &reqwest::Client), String> {
    let (runtime, _) = network(&mut held.net)?;
    if held.web.is_none() {
        held.web = Some(discord::trust::client().redirect(reqwest::redirect::Policy::none()).referer(false).user_agent("DiscordObsidian").build().map_err(plain)?);
    }
    Ok((runtime, held.web.as_ref().expect("made above")))
}

/// What went wrong, without the address asked: MyMemory's holds the text.
fn plain(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

async fn body(mut answer: reqwest::Response) -> Result<String, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(plain)? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > LONGEST_ANSWER {
            return Err("too big an answer".into());
        }
    }
    String::from_utf8(bytes).map_err(|_| "unexpected answer".into())
}

#[derive(Debug, PartialEq)]
enum Refused {
    Quota,
    Other(String),
}

/// MyMemory's API: no key, and a free quota a day.
fn mymemory(held: &mut Held, permit: &Permit, until: Instant, text: &str, from: &str, to: &str) -> Result<String, Refused> {
    let pair = format!("{}|{}", web_tag(from), web_tag(to));
    let (runtime, client) = web(held).map_err(Refused::Other)?;
    let time = time_left(permit, until).map_err(Refused::Other)?;
    let answer = runtime.block_on(async {
        let answer = client.get("https://api.mymemory.translated.net/get").query(&[("q", text), ("langpair", &pair)]).timeout(time).send().await.map_err(plain)?;
        let status = answer.status();
        body(answer).await.map(|body| (status, body))
    });
    let (status, body) = answer.map_err(Refused::Other)?;
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(Refused::Quota);
    }
    parse_mymemory(&body)
}

/// MyMemory's answer. What went wrong comes where the translation would be,
/// with a `responseStatus` (a number, or text) that isn't 200.
fn parse_mymemory(body: &str) -> Result<String, Refused> {
    let unexpected = || Refused::Other("unexpected answer".into());
    let answer: serde_json::Value = serde_json::from_str(body).map_err(|_| unexpected())?;
    let status = &answer["responseStatus"];
    let status = status.as_u64().or_else(|| status.as_str()?.parse().ok());
    if answer["quotaFinished"].as_bool() == Some(true) || status == Some(429) {
        return Err(Refused::Quota);
    }
    if status != Some(200) {
        return Err(Refused::Other(format!("status {}", status.unwrap_or(0))));
    }
    let text = answer["responseData"]["translatedText"].as_str().unwrap_or_default();
    // (Its translations come from web pages too, with their escapes.)
    let text = text.replace("&#39;", "'").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    if text.trim().is_empty() {
        return Err(unexpected());
    }
    Ok(text)
}

fn failed(e: &dyn std::fmt::Display) -> String {
    crate::i18n::trf("Google Translate couldn't translate this ({e})", &[("e", e)])
}

/// Google Translate, by the address its web page's widgets use (Vencord's
/// Translate does too): no key.
fn google(held: &mut Held, permit: &Permit, until: Instant, text: &str, from: Option<&str>, to: &str) -> Result<(String, &'static str), String> {
    let (runtime, client) = web(held)?;
    let time = time_left(permit, until)?;
    let answer = runtime.block_on(async {
        // (As a form: Google soon refuses the same in an address, with 429.)
        let form = [("client", "gtx"), ("sl", from.map_or("auto", web_tag)), ("tl", web_tag(to)), ("dt", "t"), ("q", text)];
        let answer = client.post("https://translate.googleapis.com/translate_a/single").form(&form).timeout(time).send().await.map_err(plain)?;
        body(answer.error_for_status().map_err(plain)?).await
    });
    let body = answer.map_err(|e| failed(&e))?;
    parse_google(&body).ok_or_else(|| failed(&"unexpected answer"))
}

/// Google's answer, `[[["translated", "original", …], …], …, "pt", …]`: a list
/// of sentences, then the language they're in.
fn parse_google(body: &str) -> Option<(String, &'static str)> {
    let answer: serde_json::Value = serde_json::from_str(body).ok()?;
    let mut text = String::new();
    for sentence in answer.get(0)?.as_array()? {
        // (The last can be about pronunciation, with no translation.)
        text.push_str(sentence.get(0)?.as_str().unwrap_or_default());
    }
    let language = match answer.get(2).and_then(|l| l.as_str()).unwrap_or_default() {
        "zh-CN" => "zh-Hans",
        "zh-TW" => "zh-Hant",
        "no" => "nb",
        other => tag(other).unwrap_or(UNKNOWN),
    };
    (!text.is_empty()).then_some((text, language))
}

/// A language as both services spell it.
fn web_tag(tag: &str) -> &str {
    match tag {
        "zh-Hans" => "zh-CN",
        "zh-Hant" => "zh-TW",
        "nb" => "no",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mymemorys_errors_are_not_translations() {
        let good = r#"{"responseData":{"translatedText":"Hey, bro, how&#39;s it going?","match":0.85},"quotaFinished":false,"responseStatus":200}"#;
        assert_eq!(parse_mymemory(good), Ok("Hey, bro, how's it going?".to_string()));
        for quota in [
            r#"{"responseData":{"translatedText":"MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY."},"quotaFinished":true,"responseStatus":200}"#,
            r#"{"responseData":{"translatedText":"MYMEMORY WARNING"},"quotaFinished":false,"responseStatus":"429"}"#,
        ] {
            assert_eq!(parse_mymemory(quota), Err(Refused::Quota));
        }
        for bad in [
            r#"{"responseData":{"translatedText":"QUERY LENGTH LIMIT EXCEEDED. MAX ALLOWED QUERY : 500 CHARS"},"quotaFinished":false,"responseStatus":"403"}"#,
            r#"{"responseData":{"translatedText":"'XX' IS AN INVALID TARGET LANGUAGE"},"responseStatus":"403"}"#,
            r#"{"responseData":{"translatedText":""},"responseStatus":200}"#,
            "<html>Sorry</html>",
        ] {
            assert!(matches!(parse_mymemory(bad), Err(Refused::Other(_))), "{bad}");
        }
    }

    #[test]
    fn nothing_waiting_is_sent_once_its_switched_off() {
        let mut permits = Permits::default();
        permits.hold_for(Some(Id(1)));
        let permit = permits.give();
        permits.hold_for(Some(Id(1)));
        let until = Instant::now() + DEADLINE;
        assert!(time_left(&permit, until).is_ok_and(|left| left <= TIMEOUT));
        assert!(time_left(&permit, Instant::now()).is_err(), "no time left");
        permits.hold_for(None);
        assert!(time_left(&permit, until).is_err());
        // Another account, or switched on again: the old ones stay taken back.
        permits.hold_for(Some(Id(2)));
        assert!(time_left(&permit, until).is_err() && time_left(&permits.give(), until).is_ok());
    }

    #[test]
    fn googles_answer_is_sentences_and_a_language() {
        let body = r#"[[["Where was that bug? ","sb onde tava esse bug? ",null,null,3],["It was hard to debug","tava difícil de debuggar",null,null,3]],null,"pt",null,null,null,null,[]]"#;
        assert_eq!(parse_google(body), Some(("Where was that bug? It was hard to debug".to_string(), "pt")));
        assert_eq!(parse_google(r#"[[["你好","hello",null,null,1],[null,null,"Nǐ hǎo"]],null,"zh-CN"]"#), Some(("你好".to_string(), "zh-Hans")));
        assert_eq!(parse_google(r#"[[["hi","x"]],null,"xx-new"]"#), Some(("hi".to_string(), UNKNOWN)));
        assert_eq!(parse_google("<html>Sorry...</html>"), None);
        assert_eq!(parse_google("[[],null,\"en\"]"), None);
    }

    #[test]
    fn a_first_line_already_in_the_language_doesnt_end_it() {
        assert_eq!(source(&["en", "pt", "en"], "en"), Some("pt"));
        assert_eq!(source(&["en", "en"], "en"), None);
        assert_eq!(source(&[UNKNOWN], "en"), Some(UNKNOWN));
    }
}
