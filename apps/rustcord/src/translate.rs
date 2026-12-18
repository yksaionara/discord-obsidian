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

mod langid;

use discord::model::{Id, Message};
use eframe::egui;
use fxtranslate::engine::Engine;
use langid::LangId;
use rencord::plugins::translate::LANGUAGES;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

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

struct Job {
    msg: Id,
    text: String,
    /// The author's messages around it (see [`context`]).
    context: String,
    from: Option<&'static str>,
    to: &'static str,
}

pub struct Translator {
    jobs: Option<Sender<Job>>,
    sender: Sender<(Id, State)>,
    updates: Receiver<(Id, State)>,
    shown: HashMap<Id, Shown>,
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
        Self { jobs: None, sender, updates, shown: HashMap::new() }
    }
}

impl Translator {
    /// Translate `text` (message `msg`'s) from `from` (detected if `None`,
    /// helped by `context`, see [`context`]) into `to` (RustCord's language
    /// if `None`), to show in the text's place or, with `below`, under it.
    /// On a message showing its translation, it goes back to the original
    /// instead.
    #[allow(clippy::too_many_arguments)]
    pub fn translate(&mut self, ctx: &egui::Context, msg: Id, text: &str, context: String, from: Option<&str>, to: Option<&str>, below: bool) {
        if self.get(msg, text).is_some_and(|(state, _)| matches!(state, State::Done { .. } | State::Same(_))) {
            self.shown.remove(&msg);
            return;
        }
        let to = to.and_then(tag).unwrap_or_else(interface_language);
        let job = Job { msg, text: text.to_string(), context, from: from.and_then(tag), to };
        let jobs = self.jobs.get_or_insert_with(|| spawn(self.sender.clone(), ctx.clone()));
        let state = if jobs.send(job).is_ok() {
            State::Working
        } else {
            self.jobs = None;
            State::Failed(crate::i18n::tr("The translator stopped").to_string())
        };
        self.shown.insert(msg, Shown { source: fingerprint(text), below, state });
    }

    /// Hide a message's translation.
    pub fn dismiss(&mut self, msg: Id) {
        self.shown.remove(&msg);
    }

    /// Message `msg`'s translation, while its text is still `content`, and
    /// whether it shows under the text.
    pub fn get(&self, msg: Id, content: &str) -> Option<(&State, bool)> {
        self.shown.get(&msg).filter(|s| s.source == fingerprint(content)).map(|s| (&s.state, s.below))
    }

    /// Take in what the worker has done (each frame; cheap when it's nothing).
    pub fn poll(&mut self) {
        while let Ok((msg, state)) = self.updates.try_recv() {
            // (Not for a translation dismissed while it was on its way.)
            if let Some(shown) = self.shown.get_mut(&msg) {
                shown.state = state;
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

fn spawn(updates: Sender<(Id, State)>, ctx: egui::Context) -> Sender<Job> {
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
}

fn work(inbox: &Receiver<Job>, updates: &Sender<(Id, State)>, ctx: &egui::Context) {
    let mut held = Held::default();
    loop {
        let job = match inbox.recv_timeout(IDLE) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                // Idle: the models and the network go, and RAM goes back.
                held = Held::default();
                crate::diagnostics::release_this_threads_memory();
                match inbox.recv() {
                    Ok(job) => job,
                    Err(_) => return,
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let send = |state: State| {
            let _ = updates.send((job.msg, state));
            ctx.request_repaint();
        };
        let state = translate(&job, &mut held, &send).unwrap_or_else(State::Failed);
        send(state);
    }
}

fn translate(job: &Job, held: &mut Held, send: &dyn Fn(State)) -> Result<State, String> {
    let pieces = pieces(&job.text);
    if !pieces.iter().any(|p| p.translate) {
        return Err(crate::i18n::tr("There's nothing to translate in this message").to_string());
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
    let legs: Vec<(&'static str, &'static str)> = if from == "en" || job.to == "en" { vec![(from, job.to)] } else { vec![(from, "en"), ("en", job.to)] };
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
            // Two at most: a pivot's legs.
            if loaded.len() >= 2 {
                loaded.remove(0);
            }
            loaded.push(Loaded { pair, engine });
        }
    }
    send(State::Working);
    let engines: Vec<&Engine> = legs.iter().filter_map(|pair| loaded.iter().find(|l| l.pair == *pair).map(|l| &l.engine)).collect();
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
        out.push_str(lead);
        out.push_str(&text);
        out.push_str(trail);
    }
    Ok(State::Done { text: out, from })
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
    let words = nearest.filter(|m| m.author.id == author).map(|m| prose(&pieces(&m.content))).filter(|w| !w.is_empty());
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
/// links, @everyone/@here, bold/underline/strike/spoiler marks and emoji.
fn pieces(text: &str) -> Vec<Piece<'_>> {
    fn push<'a>(out: &mut Vec<Piece<'a>>, text: &'a str, translate: bool) {
        // (A run with no letters in it stays as it is.)
        if !text.is_empty() {
            out.push(Piece { text, translate: translate && text.chars().any(char::is_alphabetic) });
        }
    }
    let mut out = Vec::new();
    let mut in_code = false;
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
            inline_pieces(&body[start..], &mut |t, translate| push(&mut out, t, translate));
        }
        push(&mut out, &line[body.len()..], false);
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

fn inline_pieces<'a>(line: &'a str, push: &mut dyn FnMut(&'a str, bool)) {
    let mut text_start = 0;
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let keep = kept_token(rest);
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
        let client = reqwest::Client::builder().timeout(Duration::from_secs(10 * 60)).user_agent(concat!("DiscordObsidian/", env!("CARGO_PKG_VERSION"))).build().map_err(|e| e.to_string())?;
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
        pieces(text).into_iter().map(|p| (p.text, p.translate)).collect()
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
