//! Translating messages on this PC, for the Translate plugin (Vencord's,
//! without its translation services). Firefox Translations' models
//! (Bergamot/Marian, MPL-2.0) run here through fxtranslate, so a message's
//! text never leaves the PC. The only things fetched are a language's
//! model, once, from the list built into RustCord
//! (`assets/translate/models.tsv`), and Firefox's language identification
//! model (0.9 MB, see [`langid`]); a file is used only if its SHA-256
//! matches the one RustCord has.
//!
//! One worker thread, started by the first translation, holds at most two
//! models (a pivot through English needs both), memory-mapped, and the
//! language identification model, and lets them go after two idle
//! minutes: the ~40 MB they take is only in use while you translate.
//!
//! The same worker translates your own messages before they're sent
//! (Vencord's Auto Translate, see [`Outgoing`]).

mod langid;
mod conversation;
mod online;

use discord::model::{Id, Message};
use eframe::egui;
use fxtranslate::engine::Engine;
use langid::LangId;
use rencord::plugins::translate::LANGUAGES;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// The model files: language pair, kind, file name, attachment name,
/// packed and unpacked size, unpacked SHA-256 (made by `update_models.py`).
const MODELS: &str = include_str!("../assets/translate/models.tsv");

/// Where the model files come from (their collection and attachment name
/// follow): the Firefox Translations models' own home.
const ATTACHMENTS: &str = "https://firefox-settings-attachments.cdn.mozilla.net/main-workspace/";

/// Firefox's language identification model (Remote Settings collection
/// `translations-identification-models`): fastText's `lid.176.ftz`.
const IDENTIFIER: ModelFile = ModelFile {
    collection: "translations-identification-models",
    kind: "lid",
    name: "lid.176.ftz",
    attachment: "fc2a4381-bc9e-47ad-8cff-a31163538e27.ftz",
    size: 938_013,
    unpacked: 938_013,
    sha256: "8f3472cfe8738a7b6099e8e999c3cbfae0dcd15696aac7d7738a8039db603e83",
};

/// Below this, the language identification model is guessing (as it does
/// on short messages).
const SURE: f32 = 0.9;

/// How many of the author's other messages help tell an unsure message's
/// language.
const CONTEXT_MESSAGES: usize = 5;

/// How far those messages can tip it: a language's chance is multiplied by
/// its chance in them plus this, so by at most about 20 times. That settles
/// a close call ("du dummes kind", French or German?) without outvoting a
/// clear one (a Spanish "hola amigo" from someone who writes English).
const CONTEXT_FLOOR: f32 = 0.05;

/// How long loaded models stay after the last translation.
const IDLE: Duration = Duration::from_secs(120);

/// A message's translation, as far as it has got.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Queued or being translated.
    Working,
    /// Fetching a language's model, the first time it's needed.
    Downloading { language: &'static str, done: u64, total: u64 },
    Done { text: String, from: &'static str },
    /// It's already in the language it would be translated into.
    Same(&'static str),
    Failed(String),
}

/// What a translation is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Visible(Id, u64),
    Message(Id),
    /// A message box's text, by its channel and which request it was: only
    /// the latest one's translation is taken (not one asked for before the
    /// languages or the text changed).
    Draft { channel: Id, request: u64 },
}

struct Job {
    key: Key,
    text: String,
    /// Byte ranges of `text` to keep as they are, beyond what [`pieces`]
    /// keeps (the "@name" mentions typed in a message box).
    kept: Vec<Range<usize>>,
    /// The author's messages around it (see [`context`]).
    context: String,
    from: Option<&'static str>,
    to: &'static str,
    /// By the online services instead of the offline models (the Translate
    /// plugin's engine setting), while that holds: see [`online`].
    online: Option<online::Permit>,
}

pub struct Translator {
    pub(crate) conversation: conversation::Conversation,
    jobs: Option<Sender<Job>>,
    sender: Sender<(Key, State)>,
    updates: Receiver<(Key, State)>,
    shown: HashMap<Id, Shown>,
    /// Message boxes' text being translated before it's sent, by channel.
    outgoing: HashMap<Id, Outgoing>,
    /// The last message box request's number.
    requests: u64,
    online: online::Permits,
}

/// How long a message box's translation (or the note that its text is
/// already in the language) shows before Enter sends it: an Enter pressed
/// as it comes in doesn't send it unseen.
const SEEN: Duration = Duration::from_millis(400);

/// A message box's text, translated before it's sent (the Translate
/// plugin's Auto Translate). Nothing goes out that the box hasn't shown:
/// the translation takes the text's place first, and only that (or text
/// already in the language) may then be sent as it is.
#[derive(Debug)]
pub struct Outgoing {
    /// The box's text it's made from (trimmed), hashed.
    source: u64,
    /// That text, for Undo.
    pub original: String,
    /// The language it's going into.
    pub to: &'static str,
    pub state: State,
    /// The translation, hashed, once it's in the box.
    put: Option<u64>,
    /// When the box first showed the translation, or the note that the text
    /// is already in the language.
    shown_at: Option<Instant>,
    /// Which request it is (see `Key::Draft`).
    request: u64,
}

/// What becomes of a message box's translation, now the box has a text.
#[derive(Debug, PartialEq)]
pub enum Settle {
    Keep,
    /// The text has moved on: the translation (or its note) goes.
    Forget,
    /// The translation is here: it takes the text's place.
    Put(String),
}

impl Outgoing {
    pub(crate) fn new(source: &str, to: &'static str) -> Self {
        Self { source: fingerprint(source), original: source.to_string(), to, state: State::Working, put: None, shown_at: None, request: 0 }
    }

    /// The box's `text` (trimmed) is what it may send as it is: the
    /// translation as it was put in the box, or text already in the language.
    pub fn holds(&self, text: &str) -> bool {
        match self.state {
            State::Done { .. } => self.put == Some(fingerprint(text)),
            State::Same(_) => self.source == fingerprint(text),
            _ => false,
        }
    }

    /// The box's `text` may be sent now: it [`holds`](Self::holds) it, shown for a moment.
    pub fn ready(&self, text: &str) -> bool {
        self.holds(text) && self.shown_at.is_some_and(|at| at.elapsed() >= SEEN)
    }

    #[cfg(test)]
    pub(crate) fn shown_a_while(&mut self) {
        self.shown_at = self.shown_at.and_then(|at| at.checked_sub(SEEN));
    }

    /// The box's `text` is the one on its way.
    pub fn translating(&self, text: &str) -> bool {
        matches!(self.state, State::Working | State::Downloading { .. }) && self.source == fingerprint(text)
    }

    /// The box has `text` (trimmed): what the translation does about it.
    pub fn settle(&mut self, text: &str) -> Settle {
        if text.is_empty() {
            return Settle::Forget;
        }
        let now = fingerprint(text);
        match &self.state {
            // (If the text changes meanwhile, the translation is dropped when it comes.)
            State::Working | State::Downloading { .. } => Settle::Keep,
            State::Done { text: translation, .. } => match self.put {
                None if now == self.source => {
                    let translation = translation.trim().to_string();
                    self.put = Some(fingerprint(&translation));
                    self.shown_at = Some(Instant::now());
                    Settle::Put(translation)
                }
                Some(put) if put == now => Settle::Keep,
                _ => Settle::Forget,
            },
            State::Same(_) if now == self.source => {
                self.shown_at.get_or_insert_with(Instant::now);
                Settle::Keep
            }
            State::Failed(_) if now == self.source => Settle::Keep,
            State::Same(_) | State::Failed(_) => Settle::Forget,
        }
    }
}

/// A message's translation and how it shows.
struct Shown {
    /// What the translated text was, hashed: an edit drops the translation.
    source: u64,
    /// Under the message (Vencord's way) rather than in its text's place.
    below: bool,
    state: State,
}

impl Default for Translator {
    fn default() -> Self {
        let (sender, updates) = mpsc::channel();
        Self { conversation: Default::default(), jobs: None, sender, updates, shown: HashMap::new(), outgoing: HashMap::new(), requests: 0, online: Default::default() }
    }
}

impl Translator {
    /// Translate `text` (message `msg`'s) from `from` (detected if `None`,
    /// helped by `context`, see [`context`]) into `to` (RustCord's language
    /// if `None`), to show in the text's place or, with `below`, under it.
    /// On a message showing its translation, it goes back to the original
    /// instead.
    #[allow(clippy::too_many_arguments)]
    pub fn translate(&mut self, ctx: &egui::Context, msg: Id, text: &str, context: String, from: Option<&str>, to: Option<&str>, below: bool, online: bool) {
        if self.get(msg, text).is_some_and(|(state, _)| matches!(state, State::Done { .. } | State::Same(_))) {
            self.dismiss(msg);
            return;
        }
        let to = to.and_then(tag).unwrap_or_else(interface_language);
        let job = Job { key: Key::Message(msg), text: text.to_string(), kept: Vec::new(), context, from: from.and_then(tag), to, online: online.then(|| self.online.give()) };
        let state = self.queue(ctx, job);
        self.shown.insert(msg, Shown { source: fingerprint(text), below, state });
    }

    /// Translate the message box's `text` (trimmed) in `channel` before
    /// it's sent: from `from` (detected if `None`) into `to`, keeping the
    /// `kept` byte ranges (its mentions) as they are.
    pub fn translate_outgoing(&mut self, ctx: &egui::Context, channel: Id, text: &str, kept: Vec<Range<usize>>, from: Option<&str>, to: &str, online: bool) {
        let to = tag(to).unwrap_or("en");
        let mut outgoing = Outgoing::new(text, to);
        self.requests += 1;
        outgoing.request = self.requests;
        // (No context: your messages around it may be translations already.)
        let job = Job { key: Key::Draft { channel, request: outgoing.request }, text: text.to_string(), kept, context: String::new(), from: from.and_then(tag), to, online: online.then(|| self.online.give()) };
        outgoing.state = self.queue(ctx, job);
        self.outgoing.insert(channel, outgoing);
    }

    /// The message box's translation in `channel`, if one is under way or shown.
    pub fn outgoing(&self, channel: Id) -> Option<&Outgoing> {
        self.outgoing.get(&channel)
    }

    pub fn outgoing_mut(&mut self, channel: Id) -> Option<&mut Outgoing> {
        self.outgoing.get_mut(&channel)
    }

    pub fn forget_outgoing(&mut self, channel: Id) {
        self.outgoing.remove(&channel);
    }

    /// Auto Translate went off: what was on its way stays out of the boxes.
    pub fn forget_all_outgoing(&mut self) {
        self.outgoing.clear();
    }

    /// Whether any message box's text is being (or has been) translated.
    pub fn any_outgoing(&self) -> bool {
        !self.outgoing.is_empty()
    }

    /// Hand `job` to the worker (started by the first one).
    fn queue(&mut self, ctx: &egui::Context, job: Job) -> State {
        let jobs = self.jobs.get_or_insert_with(|| spawn(self.sender.clone(), ctx.clone()));
        if jobs.send(job).is_ok() {
            State::Working
        } else {
            self.jobs = None;
            State::Failed(crate::i18n::tr("The translator stopped").to_string())
        }
    }

    /// Hide a message's translation.
    pub fn dismiss(&mut self, msg: Id) {
        self.shown.remove(&msg);
        self.conversation.hide(msg);
    }

    /// Message `msg`'s translation, while its text is still `content`, and
    /// whether it shows under the text.
    pub fn get(&self, msg: Id, content: &str) -> Option<(&State, bool)> {
        self.shown.get(&msg).filter(|s| s.source == fingerprint(content)).map(|s| (&s.state, s.below)).or_else(|| self.conversation.get(msg, content))
    }

    /// Who translates online now (None with the plugin or that engine off):
    /// when it changes, no text still waiting is sent any more.
    pub fn online_for(&mut self, account: Option<Id>) {
        self.online.hold_for(account);
    }

    /// Take in what the worker has done (each frame; cheap when it's nothing).
    pub fn poll(&mut self) {
        while let Ok((key, state)) = self.updates.try_recv() {
            // (Not for a translation dismissed while it was on its way, nor
            // for a message box's older text.)
            match key {
                Key::Visible(msg, source) => self.conversation.finish(msg, source, state),
                Key::Message(msg) => {
                    if let Some(shown) = self.shown.get_mut(&msg) {
                        shown.state = state;
                    }
                }
                Key::Draft { channel, request } => {
                    if let Some(outgoing) = self.outgoing.get_mut(&channel).filter(|o| o.request == request) {
                        outgoing.state = state;
                    }
                }
            }
        }
    }
}

fn fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn spawn(updates: Sender<(Key, State)>, ctx: egui::Context) -> Sender<Job> {
    let (jobs, inbox) = mpsc::channel();
    let started = std::thread::Builder::new().name("rustcord-translate".into()).spawn(move || work(&inbox, &updates, &ctx));
    if let Err(e) = started {
        log::warn!("translate: couldn't start the worker: {e}");
    }
    jobs
}

/// A model, loaded, for one language pair.
struct Loaded {
    pair: (&'static str, &'static str),
    engine: Engine,
}

/// The network, made by the first download.
type Net = Option<(tokio::runtime::Runtime, reqwest::Client)>;

/// What the worker holds while it's busy.
#[derive(Default)]
struct Held {
    models: Vec<Loaded>,
    /// The language identification model; `Some(None)` when it couldn't be
    /// had (whatlang guesses instead until the worker next goes idle).
    identifier: Option<Option<LangId>>,
    net: Net,
    /// The online services' own client (see [`online`]).
    web: Option<reqwest::Client>,
    /// When MyMemory may be asked again, once its quota is used up.
    mymemory_again: Option<Instant>,
}

fn work(inbox: &Receiver<Job>, updates: &Sender<(Key, State)>, ctx: &egui::Context) {
    let mut held = Held::default();
    loop {
        let job = match inbox.recv_timeout(IDLE) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                // Idle: the models and the network go, and RAM goes back.
                held = Held { mymemory_again: held.mymemory_again, ..Default::default() };
                crate::diagnostics::release_this_threads_memory();
                match inbox.recv() {
                    Ok(job) => job,
                    Err(_) => return,
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let send = |state: State| {
            let _ = updates.send((job.key, state));
            ctx.request_repaint();
        };
        let state = translate(&job, &mut held, &send).unwrap_or_else(State::Failed);
        send(state);
    }
}

fn translate(job: &Job, held: &mut Held, send: &dyn Fn(State)) -> Result<State, String> {
    let pieces = pieces(&job.text, &job.kept);
    if !pieces.iter().any(|p| p.translate) {
        return Err(crate::i18n::tr("There's nothing to translate in this message").to_string());
    }
    if let Some(permit) = &job.online {
        return online::translate(job, permit, &pieces, held, send);
    }
    let from = match job.from {
        Some(from) => Some(from),
        None => detect(identifier(held), &prose(&pieces), &job.context),
    };
    let Some(from) = from else {
        return Err(crate::i18n::tr("Couldn't tell which language this is in").to_string());
    };
    if from == job.to {
        return Ok(State::Same(from));
    }
    let legs = legs(from, job.to);
    for &(a, b) in &legs {
        if files(a, b).is_empty() {
            let language = if b == "en" { a } else { b };
            return Err(crate::i18n::trf("There's no model for {language}", &[("language", &crate::i18n::tr(name(language)))]));
        }
    }
    let loaded = &mut held.models;
    for &pair in &legs {
        if !loaded.iter().any(|l| l.pair == pair) {
            let dir = fetch(pair, &mut held.net, send)?;
            let engine = load(&dir, pair)?;
            // Two at most (a pivot's legs): one this translation doesn't use goes.
            if loaded.len() >= 2 {
                if let Some(unused) = loaded.iter().position(|l| !legs.contains(&l.pair)) {
                    loaded.remove(unused);
                }
            }
            loaded.push(Loaded { pair, engine });
        }
    }
    send(State::Working);
    let engines: Vec<&Engine> = legs.iter().filter_map(|pair| loaded.iter().find(|l| l.pair == *pair).map(|l| &l.engine)).collect();
    if engines.len() != legs.len() {
        return Err(crate::i18n::tr("The translator stopped").to_string());
    }
    let mut out = String::with_capacity(job.text.len());
    for piece in &pieces {
        if !piece.translate {
            out.push_str(piece.text);
            continue;
        }
        let core = piece.text.trim();
        let (lead, trail) = (&piece.text[..piece.text.len() - piece.text.trim_start().len()], &piece.text[piece.text.trim_end().len()..]);
        let mut text = core.to_string();
        for engine in &engines {
            text = engine.translate_long(&text);
        }
        // (Unless the message itself has such a mark in it.)
        if !core.contains("<0x") {
            text = whole_letters(&text);
        }
        out.push_str(lead);
        out.push_str(&text);
        out.push_str(trail);
    }
    // (Never an empty translation in a message's or a message box's place.)
    if out.trim().is_empty() {
        return Err(crate::i18n::tr("The translation came out empty").to_string());
    }
    Ok(State::Done { text: out, from })
}

/// A model writes a letter that isn't in its vocabulary byte by byte, and the
/// engine leaves those bytes as marks: `<0xC3><0x93>` for "Ó". Put together
/// again here; bytes that make no letter go.
fn whole_letters(text: &str) -> String {
    let byte = |s: &str| s.strip_prefix("<0x")?.get(..3)?.strip_suffix('>').and_then(|hex| u8::from_str_radix(hex, 16).ok());
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = rest.find("<0x") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let mut bytes = Vec::new();
        while let Some(b) = byte(rest) {
            bytes.push(b);
            rest = &rest[6..];
        }
        if bytes.is_empty() {
            out.push_str("<0x");
            rest = &rest[3..];
        }
        out.extend(String::from_utf8_lossy(&bytes).chars().filter(|c| *c != char::REPLACEMENT_CHARACTER));
    }
    out + rest
}

/// The models a translation goes through: the pair's own when there is
/// one, else two through English (Firefox's models all have English on one
/// side, so that's any pair without English).
fn legs(from: &'static str, to: &'static str) -> Vec<(&'static str, &'static str)> {
    if from == "en" || to == "en" || !files(from, to).is_empty() {
        vec![(from, to)]
    } else {
        vec![(from, "en"), ("en", to)]
    }
}

/// Whether `text` has words to translate, not only links, emoji, mentions,
/// code and markdown (nor the `kept` byte ranges).
pub fn has_prose(text: &str, kept: &[Range<usize>]) -> bool {
    pieces(text, kept).iter().any(|p| p.translate)
}

/// The runs to translate, as one line (what tells the language).
fn prose(pieces: &[Piece]) -> String {
    pieces.iter().filter(|p| p.translate).map(|p| p.text.trim()).collect::<Vec<_>>().join(" ")
}

/// What helps tell message `msg`'s language when it alone can't (a short
/// one): the words of its author's nearest other messages in `list` (a
/// channel's, oldest first), those before it first, as people mostly
/// write on in the language they were writing in.
pub fn context(list: &[Message], msg: Id) -> String {
    let Some(at) = list.iter().position(|m| m.id == msg) else { return String::new() };
    let author = list[at].author.id;
    let nearest = list[..at].iter().rev().chain(&list[at + 1..]);
    // (Each message on its own: one's open code block doesn't take in the
    // next.)
    let words = nearest.filter(|m| m.author.id == author).map(|m| prose(&pieces(&m.content, &[]))).filter(|w| !w.is_empty());
    words.take(CONTEXT_MESSAGES).collect::<Vec<_>>().join(" ")
}

/// A run of a message's text: to translate, or to keep as it is (code,
/// mentions, emoji, links and markdown's marks).
#[derive(Debug, PartialEq)]
struct Piece<'a> {
    text: &'a str,
    translate: bool,
}

/// `text` in runs, line by line: a line's markdown start (quote, heading,
/// list) and code blocks are kept, and so, inside lines, are inline code,
/// `<…>` tokens (mentions, channels, custom emoji, timestamps, commands),
/// links, @everyone/@here, `:shortcode:` emoji, bold/underline/strike/spoiler
/// marks, emoji and the `kept` byte ranges.
fn pieces<'a>(text: &'a str, kept: &[Range<usize>]) -> Vec<Piece<'a>> {
    fn push<'a>(out: &mut Vec<Piece<'a>>, text: &'a str, translate: bool) {
        // (A run with no letters in it stays as it is.)
        if !text.is_empty() {
            out.push(Piece { text, translate: translate && text.chars().any(char::is_alphabetic) });
        }
    }
    let mut out = Vec::new();
    let mut in_code = false;
    // (Where the line starts in `text`.)
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n');
        if body.trim_start().starts_with("```") {
            push(&mut out, body, false);
            if body.matches("```").count() % 2 == 1 {
                in_code = !in_code;
            }
        } else if in_code {
            push(&mut out, body, false);
        } else {
            let start = markdown_start(body);
            push(&mut out, &body[..start], false);
            inline_pieces(&body[start..], at + start, kept, &mut |t, translate| push(&mut out, t, translate));
        }
        push(&mut out, &line[body.len()..], false);
        at += line.len();
    }
    out
}

/// The length of a line's markdown start: `> `, `>>> `, `#`–`###` and `-#`
/// headings, `- `/`* ` and `1. ` list marks (and the spaces before them).
fn markdown_start(line: &str) -> usize {
    let mut i = line.len() - line.trim_start().len();
    loop {
        let rest = &line[i..];
        let mark = ["> ", ">>> ", "### ", "## ", "# ", "-# ", "- ", "* "].iter().find(|m| rest.starts_with(**m)).map(|m| m.len()).or_else(|| {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            (digits > 0 && rest[digits..].starts_with(". ")).then_some(digits + 2)
        });
        match mark {
            Some(n) => i += n,
            None => return i,
        }
    }
}

/// `line`'s runs; it starts at byte `offset` of the text the `kept` ranges
/// are in.
fn inline_pieces<'a>(line: &'a str, offset: usize, kept: &[Range<usize>], push: &mut dyn FnMut(&'a str, bool)) {
    let mut text_start = 0;
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let keep = match kept.iter().find(|r| r.start == offset + i) {
            Some(r) => r.end.saturating_sub(offset + i).min(rest.len()),
            None => kept_token(rest),
        };
        if keep > 0 {
            push(&line[text_start..i], true);
            push(&line[i..i + keep], false);
            i += keep;
            text_start = i;
        } else {
            i += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    push(&line[text_start..], true);
}

/// How long the token `rest` starts with is, if it's one that stays as it is.
fn kept_token(rest: &str) -> usize {
    let b = rest.as_bytes();
    if b[0] == b'`' {
        let ticks = rest.bytes().take_while(|&c| c == b'`').count();
        let fence = &rest[..ticks];
        if let Some(end) = rest[ticks..].find(fence) {
            return ticks + end + ticks;
        }
        return 0;
    }
    if b[0] == b'<' {
        let end = rest.find('>').unwrap_or(0);
        let inner = &rest[1..end.max(1)];
        let token = end > 1 && !inner.contains(char::is_whitespace) && (inner.starts_with(['@', '#', ':', '/']) || inner.starts_with("a:") || inner.starts_with("t:") || inner.starts_with("id:") || inner.starts_with("http"));
        return if token { end + 1 } else { 0 };
    }
    if rest.starts_with("https://") || rest.starts_with("http://") {
        return rest.find(char::is_whitespace).unwrap_or(rest.len());
    }
    if b[0] == b':' {
        // An emoji's ":shortcode:" (what a message box sends as the emoji);
        // with a letter in it, so a time's "10:30:" isn't one.
        let name = rest[1..].bytes().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'+' | b'~')).count();
        if name >= 2 && b.get(1 + name) == Some(&b':') && b[1..=name].iter().any(u8::is_ascii_alphabetic) {
            return name + 2;
        }
    }
    for mark in ["@everyone", "@here", "**", "__", "~~", "||"] {
        if rest.starts_with(mark) {
            return mark.len();
        }
    }
    rest.char_indices().find(|&(_, c)| !is_emoji(c)).map_or(rest.len(), |(i, _)| i)
}

/// Emoji and the joiners and modifiers inside them.
fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x2300..=0x23FF | 0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F)
}

/// The language `text` is in, of those there are models for: as Firefox
/// tells it when its model is here (`model`), else whatlang's guess. An
/// unsure answer is weighed with what `context` (the author's other
/// messages) is in (see [`CONTEXT_FLOOR`]).
fn detect(model: Option<&LangId>, text: &str, context: &str) -> Option<&'static str> {
    let Some(model) = model else { return guess(text) };
    let mut p = model.probabilities(text)?;
    if p.iter().copied().fold(0.0, f32::max) < SURE && !context.is_empty() {
        if let Some(around) = model.probabilities(context) {
            p.iter_mut().zip(around).for_each(|(p, q)| *p *= q + CONTEXT_FLOOR);
        }
    }
    let best = (0..p.len()).max_by(|&a, &b| p[a].total_cmp(&p[b]))?;
    model_language(model.label(best), text)
}

/// A language identification label as the models spell it (None for a
/// language there's no model for).
fn model_language(label: &str, text: &str) -> Option<&'static str> {
    match label {
        "zh" | "yue" | "wuu" => Some(chinese_script(text)),
        "no" => Some("nb"),
        // German dialects (Alemannic, Bavarian): the German model reads them.
        "als" | "bar" => Some("de"),
        label => tag(label),
    }
}

/// The language identification model, fetched the first time it's needed
/// (0.9 MB); None when it can't be had.
fn identifier(held: &mut Held) -> Option<&LangId> {
    let Held { identifier, net, .. } = held;
    identifier
        .get_or_insert_with(|| {
            load_identifier(net)
                .inspect_err(|e| log::warn!("translate: no language identification model ({e}), guessing with whatlang"))
                .ok()
        })
        .as_ref()
}

fn load_identifier(net: &mut Net) -> Result<LangId, String> {
    use sha2::Digest;
    let dir = models_dir()?;
    let path = dir.join(IDENTIFIER.name);
    // Checked whole each time it's loaded (it's small): a damaged or
    // changed copy is downloaded again, and checked as it comes.
    let matches = |bytes: &[u8]| sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect::<String>() == IDENTIFIER.sha256;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) if matches(&bytes) => bytes,
        _ => {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            log::info!("translate: downloading the language identification model ({} KB)", IDENTIFIER.size / 1024);
            let (runtime, client) = network(net)?;
            runtime.block_on(download(client, &dir, &IDENTIFIER, &mut |_| {}))?;
            std::fs::read(&path).map_err(|e| e.to_string())?
        }
    };
    LangId::read(&bytes)
}

/// whatlang's guess at the language `text` is in, of those there are
/// models for (it often mistakes short messages).
fn guess(text: &str) -> Option<&'static str> {
    use whatlang::Lang;
    // whatlang's languages with models (Basque, Bosnian, Galician,
    // Icelandic, Malay, Albanian and Uyghur it doesn't know).
    const KNOWN: &[(Lang, &str)] = &[
        (Lang::Afr, "af"), (Lang::Ara, "ar"), (Lang::Aze, "az"), (Lang::Bel, "be"), (Lang::Bul, "bg"), (Lang::Ben, "bn"),
        (Lang::Cat, "ca"), (Lang::Ces, "cs"), (Lang::Dan, "da"), (Lang::Deu, "de"), (Lang::Ell, "el"), (Lang::Eng, "en"),
        (Lang::Spa, "es"), (Lang::Est, "et"), (Lang::Pes, "fa"), (Lang::Fin, "fi"), (Lang::Fra, "fr"), (Lang::Guj, "gu"),
        (Lang::Heb, "he"), (Lang::Hin, "hi"), (Lang::Hrv, "hr"), (Lang::Hun, "hu"), (Lang::Ind, "id"), (Lang::Ita, "it"),
        (Lang::Jpn, "ja"), (Lang::Kan, "kn"), (Lang::Kor, "ko"), (Lang::Lit, "lt"), (Lang::Lav, "lv"), (Lang::Mal, "ml"),
        (Lang::Mar, "mr"), (Lang::Nob, "nb"), (Lang::Nld, "nl"), (Lang::Pol, "pl"), (Lang::Por, "pt"), (Lang::Ron, "ro"),
        (Lang::Rus, "ru"), (Lang::Slk, "sk"), (Lang::Slv, "sl"), (Lang::Srp, "sr"), (Lang::Swe, "sv"), (Lang::Tam, "ta"),
        (Lang::Tel, "te"), (Lang::Tha, "th"), (Lang::Tgl, "tl"), (Lang::Tur, "tr"), (Lang::Ukr, "uk"), (Lang::Urd, "ur"),
        (Lang::Vie, "vi"), (Lang::Cmn, "zh"),
    ];
    let detector = whatlang::Detector::with_allowlist(KNOWN.iter().map(|(lang, _)| *lang).collect());
    let lang = detector.detect_lang(text)?;
    let tag = KNOWN.iter().find(|(l, _)| *l == lang)?.1;
    Some(if tag == "zh" { chinese_script(text) } else { tag })
}

/// Simplified or Traditional Chinese, by the common characters that differ.
fn chinese_script(text: &str) -> &'static str {
    const SIMPLIFIED: &str = "们这个说时国会对来过还没为么经发后问实现给关见长东车门马鸟鱼书语话读写买卖钱银铁电脑网";
    const TRADITIONAL: &str = "們這個說時國會對來過還沒為麼經發後問實現給關見長東車門馬鳥魚書語話讀寫買賣錢銀鐵電腦網";
    let count = |set: &str| text.chars().filter(|c| set.contains(*c)).count();
    if count(TRADITIONAL) > count(SIMPLIFIED) {
        "zh-Hant"
    } else {
        "zh-Hans"
    }
}

/// One of the languages there are models for, as the models spell it.
fn tag(language: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|(t, _)| t.eq_ignore_ascii_case(language.trim())).map(|(t, _)| *t)
}

/// A language's English name.
pub fn name(tag: &str) -> &'static str {
    LANGUAGES.iter().find(|(t, _)| *t == tag).map_or("Unknown", |(_, n)| *n)
}

/// RustCord's language (Discord's locale), as a model language; English
/// when there's no model for it.
fn interface_language() -> &'static str {
    match crate::i18n::locale() {
        "zh-CN" => "zh-Hans",
        "zh-TW" => "zh-Hant",
        "no" => "nb",
        locale => tag(locale.split('-').next().unwrap_or(locale)).unwrap_or("en"),
    }
}

/// A model file, as the built-in list has it.
#[derive(Clone, Copy, Debug)]
struct ModelFile {
    /// The Remote Settings collection it's in.
    collection: &'static str,
    kind: &'static str,
    name: &'static str,
    attachment: &'static str,
    size: u64,
    unpacked: u64,
    sha256: &'static str,
}

/// The files of the model that translates `from` into `to`.
fn files(from: &str, to: &str) -> Vec<ModelFile> {
    MODELS
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let f: Vec<&'static str> = line.split('\t').collect();
            let [src, trg, kind, name, attachment, size, unpacked, sha256] = f[..] else { return None };
            (src == from && trg == to).then_some(())?;
            Some(ModelFile { collection: "translations-models-v2", kind, name, attachment, size: size.parse().ok()?, unpacked: unpacked.parse().ok()?, sha256 })
        })
        .collect()
}

fn models_dir() -> Result<PathBuf, String> {
    crate::paths::cache_dir().map(|d| d.join("translate")).ok_or_else(|| crate::i18n::tr("There's no folder to keep the language in").to_string())
}

/// The folder with `pair`'s model, downloading what isn't there yet.
fn fetch(pair: (&'static str, &'static str), net: &mut Net, send: &dyn Fn(State)) -> Result<PathBuf, String> {
    let dir = models_dir()?.join(format!("{}-{}", pair.0, pair.1));
    let files = files(pair.0, pair.1);
    // (A file is only ever there whole and checked: see `download`.)
    let missing: Vec<ModelFile> = files.iter().copied().filter(|f| std::fs::metadata(dir.join(f.name)).map_or(true, |m| m.len() != f.unpacked)).collect();
    if missing.is_empty() {
        return Ok(dir);
    }
    let couldnt = |e: std::io::Error| crate::i18n::trf("Couldn't save the language ({e})", &[("e", &e)]);
    std::fs::create_dir_all(&dir).map_err(couldnt)?;
    let language = if pair.1 == "en" { pair.0 } else { pair.1 };
    let total: u64 = missing.iter().map(|f| f.size).sum();
    log::info!("translate: downloading the {}-{} model ({} files, {} KB)", pair.0, pair.1, missing.len(), total / 1024);
    let (runtime, client) = network(net)?;
    let mut done = 0;
    for file in &missing {
        runtime.block_on(download(client, &dir, file, &mut |got| send(State::Downloading { language, done: done + got, total })))?;
        done += file.size;
    }
    Ok(dir)
}

/// The worker's network, made the first time it's needed.
fn network(net: &mut Net) -> Result<&(tokio::runtime::Runtime, reqwest::Client), String> {
    if net.is_none() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        let client = discord::trust::client().timeout(Duration::from_secs(10 * 60)).user_agent(concat!("DiscordObsidian/", env!("CARGO_PKG_VERSION"))).build().map_err(|e| e.to_string())?;
        *net = Some((runtime, client));
    }
    Ok(net.as_ref().expect("made above"))
}

/// Download one model file, unpack it (zstd, when its attachment is), and
/// keep it only if it is the file RustCord names (size and SHA-256).
async fn download(client: &reqwest::Client, dir: &Path, file: &ModelFile, progress: &mut dyn FnMut(u64)) -> Result<(), String> {
    use sha2::Digest;
    let failed = |e: &dyn std::fmt::Display| crate::i18n::trf("Couldn't download the language ({e})", &[("e", e)]);
    let couldnt = |e: std::io::Error| crate::i18n::trf("Couldn't save the language ({e})", &[("e", &e)]);
    let packed = dir.join(format!("{}.download.part", file.name));
    let unpacked = dir.join(format!("{}.part", file.name));
    let result = async {
        let mut response = client.get(format!("{ATTACHMENTS}{}/{}", file.collection, file.attachment)).send().await.and_then(|r| r.error_for_status()).map_err(|e| failed(&e))?;
        let mut out = std::fs::File::create(&packed).map_err(couldnt)?;
        let mut got = 0u64;
        let mut shown = 0u64;
        while let Some(chunk) = response.chunk().await.map_err(|e| failed(&e))? {
            got += chunk.len() as u64;
            if got > file.size {
                return Err(failed(&"too big"));
            }
            out.write_all(&chunk).map_err(couldnt)?;
            // (A redraw for every 256 KB, not every packet.)
            if got - shown >= 256 * 1024 {
                shown = got;
                progress(got);
            }
        }
        out.flush().map_err(couldnt)?;
        drop(out);
        if got != file.size {
            return Err(failed(&"cut short"));
        }
        // Unpacked and checked as it's written; at most the listed size.
        let downloaded = std::fs::File::open(&packed).map_err(couldnt)?;
        let mut input: Box<dyn Read> = if file.attachment.ends_with(".zst") { Box::new(zstd::stream::read::Decoder::new(downloaded).map_err(couldnt)?) } else { Box::new(downloaded) };
        let mut out = std::fs::File::create(&unpacked).map_err(couldnt)?;
        let mut hash = sha2::Sha256::new();
        let mut written = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = input.read(&mut buf).map_err(|e| failed(&e))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > file.unpacked {
                return Err(failed(&"too big"));
            }
            hash.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(couldnt)?;
        }
        out.flush().map_err(couldnt)?;
        drop(out);
        let sha256: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if written != file.unpacked || sha256 != file.sha256 {
            return Err(crate::i18n::tr("The language's download was damaged (its checksum doesn't match)").to_string());
        }
        std::fs::rename(&unpacked, dir.join(file.name)).map_err(couldnt)
    }
    .await;
    let _ = std::fs::remove_file(&packed);
    if result.is_err() {
        let _ = std::fs::remove_file(&unpacked);
    }
    result
}

fn load(dir: &Path, pair: (&'static str, &'static str)) -> Result<Engine, String> {
    let files = files(pair.0, pair.1);
    let path = |kind: &str| files.iter().find(|f| f.kind == kind).map(|f| dir.join(f.name));
    let model = path("model").ok_or("no model file")?;
    let (src_vocab, trg_vocab) = match path("vocab") {
        Some(vocab) => (vocab.clone(), vocab),
        None => (path("srcvocab").ok_or("no vocabulary")?, path("trgvocab").ok_or("no vocabulary")?),
    };
    let broken = |e: String| crate::i18n::trf("Couldn't load the language ({e})", &[("e", &e)]);
    let engine = Engine::load_mmapped(&model, &src_vocab, &trg_vocab).map_err(broken)?;
    Ok(match path("lex") {
        Some(lex) => engine.with_shortlist_bytes(&std::fs::read(lex).map_err(|e| broken(e.to_string()))?),
        None => engine,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(text: &str) -> Vec<(&str, bool)> {
        kept_with(text, &[])
    }

    fn kept_with<'a>(text: &'a str, ranges: &[Range<usize>]) -> Vec<(&'a str, bool)> {
        pieces(text, ranges).into_iter().map(|p| (p.text, p.translate)).collect()
    }

    #[test]
    fn letters_written_as_bytes_are_whole_again() {
        assert_eq!(whole_letters("<0xC3><0x93>timo, n<0xC3><0xA3>o <0xF0><0x9F><0x98><0x80>!"), "Ótimo, não 😀!");
        assert_eq!(whole_letters("a <0xC3> b"), "a  b");
        assert_eq!(whole_letters("a <0x b <0xZZ> <0x4"), "a <0x b <0xZZ> <0x4");
        assert_eq!(whole_letters("nothing here"), "nothing here");
    }

    #[test]
    fn every_language_has_both_models() {
        for (tag, _) in LANGUAGES.iter().filter(|(t, _)| *t != "en") {
            for (from, to) in [(*tag, "en"), ("en", *tag)] {
                let files = files(from, to);
                assert!(files.iter().any(|f| f.kind == "model"), "{from}-{to}: a model");
                assert!(files.iter().any(|f| f.kind == "vocab") || files.iter().filter(|f| f.kind.ends_with("vocab")).count() == 2, "{from}-{to}: its vocabulary");
                assert!(files.iter().all(|f| f.sha256.len() == 64 && f.size > 0 && f.unpacked > 0));
            }
        }
    }

    #[test]
    fn code_mentions_links_and_marks_stay_as_they_are() {
        assert_eq!(kept("oi mano, tudo bem?"), [("oi mano, tudo bem?", true)]);
        assert_eq!(kept("<@123> olha isso https://x.com/a 😀"), [("<@123>", false), (" olha isso ", true), ("https://x.com/a", false), (" ", false), ("😀", false)]);
        assert_eq!(kept("> **muito** bom\n```rs\nlet x = 1;\n```\nfim"), [
            ("> ", false), ("**", false), ("muito", true), ("**", false), (" bom", true), ("\n", false),
            ("```rs", false), ("\n", false), ("let x = 1;", false), ("\n", false), ("```", false), ("\n", false),
            ("fim", true),
        ]);
        assert_eq!(kept("usa `cargo build` e <:ok:42>"), [("usa ", true), ("`cargo build`", false), (" e ", true), ("<:ok:42>", false)]);
        assert_eq!(kept("1. primeiro"), [("1. ", false), ("primeiro", true)]);
        assert_eq!(kept("a < b > c"), [("a < b > c", true)], "not a token: a comparison");
        assert_eq!(kept("que :joy: demais"), [("que ", true), (":joy:", false), (" demais", true)]);
        assert_eq!(kept("às 10:30: vamos"), [("às 10:30: vamos", true)], "not a shortcode: a time");
    }

    #[test]
    fn mentions_typed_in_a_message_box_stay_as_they_are() {
        let text = "oi @Mod Team, olha\n> #geral agora";
        let at = |s: &str| text.find(s).unwrap();
        let ranges = [at("@Mod")..at(", olha"), at("#geral")..at(" agora")];
        assert_eq!(kept_with(text, &ranges), [
            ("oi ", true), ("@Mod Team", false), (", olha", true), ("\n", false),
            ("> ", false), ("#geral", false), (" agora", true),
        ]);
    }

    #[test]
    fn only_words_are_worth_translating() {
        assert!(has_prose("bom dia, pessoal", &[]));
        assert!(!has_prose("https://x.com/a 😀 <@123> <:ok:42>", &[]));
        assert!(!has_prose("`cargo build`", &[]));
        assert!(!has_prose("```rs\nlet x = 1;\n```", &[]));
        assert!(!has_prose("**:joy:** || 123 ||", &[]));
        assert!(!has_prose("@Mod Team", &[0..9]));
        assert!(has_prose("@Mod Team hi", &[0..9]));
    }

    #[test]
    fn a_pair_without_a_model_of_its_own_goes_through_english() {
        assert_eq!(legs("pt", "en"), [("pt", "en")]);
        assert_eq!(legs("en", "fr"), [("en", "fr")]);
        assert_eq!(legs("pt", "fr"), [("pt", "en"), ("en", "fr")]);
        assert_eq!(legs("zh-Hans", "ja"), [("zh-Hans", "en"), ("en", "ja")]);
    }

    #[test]
    fn a_translation_is_in_the_box_before_it_can_be_sent() {
        let mut o = Outgoing::new("oi, tudo bem?", "en");
        assert!(o.translating("oi, tudo bem?"));
        assert!(!o.translating("oi, tudo bem?!"));
        assert!(!o.ready("oi, tudo bem?"), "not while it's on its way");
        assert_eq!(o.settle("oi, tudo bem?!"), Settle::Keep, "dropped when it comes, not before");
        o.state = State::Done { text: " hi, how are you? ".into(), from: "pt" };
        assert!(!o.ready("hi, how are you?"), "not before the box shows it");
        assert_eq!(o.settle("oi, tudo bem?"), Settle::Put("hi, how are you?".into()));
        assert!(o.holds("hi, how are you?"));
        assert!(!o.ready("hi, how are you?"), "not in the frame it comes in");
        o.shown_a_while();
        assert!(o.ready("hi, how are you?"));
        assert!(!o.ready("oi, tudo bem?"), "the original isn't sent untranslated");
        assert_eq!(o.settle("hi, how are you?"), Settle::Keep);
        assert!(!o.ready("hi, how are you? and you?"), "an edit is translated again");
        assert_eq!(o.settle("hi, how are you? and you?"), Settle::Forget);
    }

    #[test]
    fn a_box_that_moved_on_drops_its_translation() {
        let mut o = Outgoing::new("oi", "en");
        o.state = State::Done { text: "hi".into(), from: "pt" };
        assert_eq!(o.settle("oi, e aí?"), Settle::Forget, "typed on while it was translated");
        assert_eq!(Outgoing::new("oi", "en").settle(""), Settle::Forget, "emptied (or sent)");
    }

    #[test]
    fn text_already_in_the_language_or_failed_stays_as_typed() {
        let mut o = Outgoing::new("hello there", "en");
        o.state = State::Same("en");
        assert!(!o.ready("hello there"), "not before the bar has said so");
        assert_eq!(o.settle("hello there"), Settle::Keep);
        o.shown_a_while();
        assert!(o.ready("hello there"));
        assert!(!o.ready("hello there!"));
        assert_eq!(o.settle("hello there"), Settle::Keep);
        o.state = State::Failed("no network".into());
        assert!(!o.ready("hello there"), "a failure never sends");
        assert!(!o.translating("hello there"));
        assert_eq!(o.settle("hello there"), Settle::Keep);
        assert_eq!(o.settle("hello"), Settle::Forget);
    }

    #[test]
    fn only_the_latest_texts_translation_is_taken() {
        let mut t = Translator::default();
        let mut o = Outgoing::new("new text", "en");
        o.request = 2;
        t.outgoing.insert(Id(1), o);
        // (The same text asked for before, into another language.)
        let old = Key::Draft { channel: Id(1), request: 1 };
        t.sender.send((old, State::Same("en"))).unwrap();
        t.poll();
        assert_eq!(t.outgoing(Id(1)).unwrap().state, State::Working);
        let new = Key::Draft { channel: Id(1), request: 2 };
        t.sender.send((new, State::Same("en"))).unwrap();
        t.poll();
        assert_eq!(t.outgoing(Id(1)).unwrap().state, State::Same("en"));
    }

    #[test]
    fn languages_are_guessed_among_those_with_models() {
        assert_eq!(guess("Amanhã vou jogar com vocês à noite, se der tempo."), Some("pt"));
        assert_eq!(guess("Ich habe heute keine Zeit, aber morgen gerne."), Some("de"));
        assert_eq!(guess("我们今天去哪里吃饭？这个地方很好。"), Some("zh-Hans"));
        assert_eq!(guess("我們今天去哪裡吃飯？這個地方很好。"), Some("zh-Hant"));
        // Without the identification model, whatlang guesses.
        assert_eq!(detect(None, "Ich habe heute keine Zeit, aber morgen gerne.", ""), Some("de"));
    }

    #[test]
    fn an_unsure_language_is_weighed_with_the_authors_other_messages() {
        let model = LangId::read(&langid::tiny_model()).unwrap();
        // "hallo" alone is German, but not surely (88 %).
        assert_eq!(detect(Some(&model), "hallo", ""), Some("de"));
        assert_eq!(detect(Some(&model), "hallo", "hello hello hello"), Some("en"));
        // Sure (96 %): what was written around it doesn't matter.
        assert_eq!(detect(Some(&model), "hallo hallo hallo hallo", "hello hello hello"), Some("de"));
    }

    #[test]
    fn identification_labels_become_model_languages() {
        assert_eq!(model_language("de", ""), Some("de"));
        assert_eq!(model_language("no", ""), Some("nb"));
        assert_eq!(model_language("als", ""), Some("de"));
        assert_eq!(model_language("zh", "這個"), Some("zh-Hant"));
        assert_eq!(model_language("hy", ""), None, "no Armenian model");
    }

    #[test]
    fn the_context_is_the_authors_nearest_other_messages() {
        let message = |id: u64, author: u64, content: &str| {
            let mut m = Message { id: Id(id), content: content.into(), ..Default::default() };
            m.author.id = Id(author);
            m
        };
        let list = [message(1, 7, "a"), message(2, 8, "b"), message(3, 7, "c"), message(4, 7, ""), message(5, 7, "this"), message(6, 7, "d")];
        assert_eq!(context(&list, Id(5)), "c a d");
        assert_eq!(context(&list, Id(2)), "");
        assert_eq!(context(&list, Id(9)), "");
        let many: Vec<Message> = (1..=9).map(|i| message(i, 7, &i.to_string())).collect();
        assert_eq!(context(&many, Id(9)), "", "numbers aren't words");
        let words: Vec<Message> = (1..=9).map(|i| message(i, 7, &format!("w{i}"))).collect();
        assert_eq!(context(&words, Id(9)), "w8 w7 w6 w5 w4");
        let fenced = [message(1, 7, "danke"), message(2, 7, "```rs\nlet x = 1;"), message(3, 7, "ja")];
        assert_eq!(context(&fenced, Id(3)), "danke");
    }

    #[test]
    fn rustcords_language_picks_the_target() {
        assert_eq!(tag("PT"), Some("pt"));
        assert_eq!(tag("xx"), None);
        assert_eq!(name("pt"), "Portuguese");
    }
}
