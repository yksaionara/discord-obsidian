//! Unicode emoji detection and Twemoji image URLs (what Discord itself uses),
//! since egui can't render colour emoji fonts.

/// (17.x has Unicode 16 and 17's emoji; 15.1 showed those as broken images.)
const TWEMOJI_BASE: &str = "https://cdn.jsdelivr.net/gh/jdecked/twemoji@17.0.2/assets/72x72";

/// In a joined (ZWJ) sequence, Twemoji's file names keep the U+FE0F after
/// these: ♀ ♂ ⚕ ⚖ ✈ ❤ ⚧ ☠ ❄ ⛓ ↔ ↕ ➡ 🏳 🌫 🏋 🏌 🕵 ⛹ (unless a skin tone
/// follows instead).
const ZWJ_KEEPS_VS: &[u32] = &[
    0x2640, 0x2642, 0x2695, 0x2696, 0x2708, 0x2764, 0x26A7, 0x2620, 0x2744, 0x26D3, 0x2194, 0x2195, 0x27A1, 0x1F3F3,
    0x1F32B, 0x1F3CB, 0x1F3CC, 0x1F575, 0x26F9,
];

/// Twemoji pictures that turned out not to exist (HTTP 404): a joined
/// sequence nobody drew shows its first emoji instead of a broken image.
static MISSING: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
static ANY_MISSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whose pictures emoji are drawn with (Settings → Appearance → Emoji Style):
/// Discord's (Twemoji), or another company's, from the same CDN. Only for you:
/// what is sent is the emoji itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum Style {
    #[default]
    Discord,
    Apple,
    Google,
    Microsoft,
    Facebook,
}

impl Style {
    pub const ALL: [(Style, &'static str); 5] = [(Style::Discord, "Discord"), (Style::Apple, "Apple"), (Style::Google, "Google"), (Style::Microsoft, "Microsoft"), (Style::Facebook, "Facebook")];

    /// Where its pictures are, and what their names end in.
    fn pictures(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Style::Discord => return None,
            Style::Apple => ("https://cdn.jsdelivr.net/npm/emoji-datasource-apple@16.0.0/img/apple/64/", "png"),
            Style::Google => ("https://cdn.jsdelivr.net/npm/emoji-datasource-google@16.0.0/img/google/64/", "png"),
            Style::Microsoft => ("https://cdn.jsdelivr.net/npm/@lobehub/fluent-emoji-3d@1.1.0/assets/", "webp"),
            Style::Facebook => ("https://cdn.jsdelivr.net/npm/emoji-datasource-facebook@16.0.0/img/facebook/64/", "png"),
        })
    }
}

static STYLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn style() -> Style {
    let now = STYLE.load(std::sync::atomic::Ordering::Relaxed);
    Style::ALL.iter().map(|(s, _)| *s).find(|s| *s as u8 == now).unwrap_or_default()
}

/// Draws every emoji with `style`'s pictures from now on.
pub fn set_style(style: Style) {
    if STYLE.swap(style as u8, std::sync::atomic::Ordering::Relaxed) == style as u8 {
        return;
    }
    if let Ok(mut g) = TEXT_EMOJI.lock() {
        *g = None;
    }
    eframe::egui::epaint::emoji::pictures_changed();
}

/// Characters that are an emoji only with U+FE0F after them. The other sets'
/// file names have it there (Unicode's fully-qualified spelling), Twemoji's don't.
const NEEDS_VS: &[std::ops::RangeInclusive<u32>] = &[
    0x23..=0x23, 0x2A..=0x2A, 0x30..=0x39, 0xA9..=0xA9, 0xAE..=0xAE, 0x203C..=0x203C, 0x2049..=0x2049, 0x2122..=0x2122, 0x2139..=0x2139, 0x2194..=0x2199,
    0x21A9..=0x21AA, 0x2328..=0x2328, 0x23CF..=0x23CF, 0x23ED..=0x23EF, 0x23F1..=0x23F2, 0x23F8..=0x23FA, 0x24C2..=0x24C2, 0x25AA..=0x25AB, 0x25B6..=0x25B6,
    0x25C0..=0x25C0, 0x25FB..=0x25FC, 0x2600..=0x2604, 0x260E..=0x260E, 0x2611..=0x2611, 0x2618..=0x2618, 0x261D..=0x261D, 0x2620..=0x2620, 0x2622..=0x2623,
    0x2626..=0x2626, 0x262A..=0x262A, 0x262E..=0x262F, 0x2638..=0x263A, 0x2640..=0x2640, 0x2642..=0x2642, 0x265F..=0x2660, 0x2663..=0x2663, 0x2665..=0x2666,
    0x2668..=0x2668, 0x267B..=0x267B, 0x267E..=0x267E, 0x2692..=0x2692, 0x2694..=0x2697, 0x2699..=0x2699, 0x269B..=0x269C, 0x26A0..=0x26A0, 0x26A7..=0x26A7,
    0x26B0..=0x26B1, 0x26C8..=0x26C8, 0x26CF..=0x26CF, 0x26D1..=0x26D1, 0x26D3..=0x26D3, 0x26E9..=0x26E9, 0x26F0..=0x26F1, 0x26F4..=0x26F4, 0x26F7..=0x26F9,
    0x2702..=0x2702, 0x2708..=0x2709, 0x270C..=0x270D, 0x270F..=0x270F, 0x2712..=0x2712, 0x2714..=0x2714, 0x2716..=0x2716, 0x271D..=0x271D, 0x2721..=0x2721,
    0x2733..=0x2734, 0x2744..=0x2744, 0x2747..=0x2747, 0x2763..=0x2764, 0x27A1..=0x27A1, 0x2934..=0x2935, 0x2B05..=0x2B07, 0x3030..=0x3030, 0x303D..=0x303D,
    0x3297..=0x3297, 0x3299..=0x3299, 0x1F170..=0x1F171, 0x1F17E..=0x1F17F, 0x1F202..=0x1F202, 0x1F237..=0x1F237, 0x1F321..=0x1F321, 0x1F324..=0x1F32C,
    0x1F336..=0x1F336, 0x1F37D..=0x1F37D, 0x1F396..=0x1F397, 0x1F399..=0x1F39B, 0x1F39E..=0x1F39F, 0x1F3CB..=0x1F3CE, 0x1F3D4..=0x1F3DF, 0x1F3F3..=0x1F3F3,
    0x1F3F5..=0x1F3F5, 0x1F3F7..=0x1F3F7, 0x1F43F..=0x1F43F, 0x1F441..=0x1F441, 0x1F4FD..=0x1F4FD, 0x1F549..=0x1F54A, 0x1F56F..=0x1F570, 0x1F573..=0x1F579,
    0x1F587..=0x1F587, 0x1F58A..=0x1F58D, 0x1F590..=0x1F590, 0x1F5A5..=0x1F5A5, 0x1F5A8..=0x1F5A8, 0x1F5B1..=0x1F5B2, 0x1F5BC..=0x1F5BC, 0x1F5C2..=0x1F5C4,
    0x1F5D1..=0x1F5D3, 0x1F5DC..=0x1F5DE, 0x1F5E1..=0x1F5E1, 0x1F5E3..=0x1F5E3, 0x1F5E8..=0x1F5E8, 0x1F5EF..=0x1F5EF, 0x1F5F3..=0x1F5F3, 0x1F5FA..=0x1F5FA,
    0x1F6CB..=0x1F6CB, 0x1F6CD..=0x1F6CF, 0x1F6E0..=0x1F6E5, 0x1F6E9..=0x1F6E9, 0x1F6F0..=0x1F6F0, 0x1F6F3..=0x1F6F3,
];

/// `style`'s picture for an emoji sequence, however it was typed; None for
/// Discord's own, and for flags in Microsoft's (it draws none).
fn styled_url(style: Style, seq: &str) -> Option<String> {
    let (folder, ending) = style.pictures()?;
    let cps: Vec<u32> = seq.chars().map(|c| c as u32).filter(|c| !matches!(c, 0xFE0F | 0xFE0E)).collect();
    let flag = matches!(cps.first(), Some(0x1F1E6..=0x1F1FF)) || cps.iter().any(|c| (0xE0020..=0xE007F).contains(c));
    if flag && style == Style::Microsoft {
        return None;
    }
    let mut code: Vec<String> = Vec::with_capacity(cps.len() + 2);
    for (i, c) in cps.iter().enumerate() {
        code.push(format!("{c:04x}"));
        let toned = cps.get(i + 1).is_some_and(|n| (0x1F3FB..=0x1F3FF).contains(n));
        if !toned && NEEDS_VS.iter().any(|r| r.contains(c)) {
            code.push("fe0f".into());
        }
    }
    Some(format!("{folder}{}.{ending}", code.join("-")))
}

fn is_missing(url: &str) -> bool {
    ANY_MISSING.load(std::sync::atomic::Ordering::Relaxed) && MISSING.lock().is_ok_and(|m| m.as_ref().is_some_and(|m| m.contains(url)))
}

/// Note that an image URL doesn't exist (only the emoji's are kept).
pub fn mark_missing(url: &str) {
    if !url.starts_with(TWEMOJI_BASE) && !Style::ALL.iter().filter_map(|(s, _)| s.pictures()).any(|(folder, _)| url.starts_with(folder)) {
        return;
    }
    if let Ok(mut m) = MISSING.lock() {
        m.get_or_insert_with(Default::default).insert(url.to_string());
        ANY_MISSING.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Length (in chars) of the emoji sequence starting at `i`, if there is one.
/// (The text renderer's own test, so the two never disagree.)
pub use eframe::egui::epaint::emoji::emoji_len;

// ---- emoji in any text ------------------------------------------------------
//
// The (vendored) text renderer leaves a gap for every emoji in every text and
// asks for its picture while it tessellates (`epaint::emoji`). It can't load
// anything itself, so: it is handed the textures that are ready and notes
// which sequences it wanted; `pump_text_emoji` (once a frame) loads those
// through egui's image loaders, the same Twemoji files as everywhere else.

#[derive(Default)]
struct TextEmoji {
    /// Sequence → its texture, for the ones asked for last frame.
    ready: std::collections::HashMap<String, eframe::egui::TextureId>,
    /// Sequences the renderer asked for since the last pump.
    wanted: std::collections::HashSet<String>,
    /// Sequences whose picture couldn't be loaded (no such Twemoji, no
    /// network), and when: they are left alone for a while. Asking again on
    /// every frame kept the window redrawing flat out.
    failed: std::collections::HashMap<String, std::time::Instant>,
}

/// How long a picture that failed to load is left alone.
const RETRY_FAILED: std::time::Duration = std::time::Duration::from_secs(120);

static TEXT_EMOJI: std::sync::Mutex<Option<TextEmoji>> = std::sync::Mutex::new(None);

/// Draw the emoji in every text as Twemoji pictures. Call once at startup.
pub fn install_text_emoji(ctx: &eframe::egui::Context) {
    // The renderer asks while the context is locked, so a first sighting
    // can't request the repaint that loads it: a helper thread does.
    let (wake, woken) = std::sync::mpsc::channel::<()>();
    let repaint = ctx.clone();
    let _ = std::thread::Builder::new().name("obsidian-emoji-wake".into()).spawn(move || {
        while woken.recv().is_ok() {
            while woken.try_recv().is_ok() {}
            repaint.request_repaint();
        }
    });
    let wake = std::sync::Mutex::new(wake);
    eframe::egui::epaint::emoji::set_source(Box::new(move |seq| {
        let mut guard = TEXT_EMOJI.lock().ok()?;
        let state = guard.get_or_insert_with(Default::default);
        if state.failed.get(seq).is_some_and(|at| at.elapsed() < RETRY_FAILED) {
            return None;
        }
        let ready = state.ready.get(seq).copied();
        if !state.wanted.contains(seq) {
            state.wanted.insert(seq.to_string());
            if ready.is_none() {
                if let Ok(w) = wake.lock() {
                    let _ = w.send(());
                }
            }
        }
        ready
    }));
}

/// Load the pictures the text renderer asked for last frame (and keep the
/// ones still on screen alive in the texture cache). Call once per frame.
pub fn pump_text_emoji(ctx: &eframe::egui::Context) {
    use eframe::egui::load::{SizeHint, TexturePoll};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    // Only a drawn frame asks for pictures, and a frame that would look like
    // the one on screen isn't drawn (see eframe's `OnScreen`): after one of
    // those, an empty list says nothing about what is on screen.
    static ASKED_BEFORE: AtomicU64 = AtomicU64::new(0);
    let asked = eframe::egui::epaint::emoji::frames_that_asked();
    let drawn = ASKED_BEFORE.swap(asked, Relaxed) != asked;
    let wanted = match TEXT_EMOJI.lock() {
        Ok(mut g) => std::mem::take(&mut g.get_or_insert_with(Default::default).wanted),
        Err(_) => return,
    };
    if wanted.is_empty() {
        if drawn {
            if let Ok(mut g) = TEXT_EMOJI.lock() {
                if let Some(s) = g.as_mut() {
                    s.ready.clear();
                }
            }
        }
        return;
    }
    let mut ready = std::collections::HashMap::with_capacity(wanted.len());
    let mut pending = Vec::new();
    let mut failed = Vec::new();
    for seq in wanted {
        let url = twemoji_url(&seq);
        match ctx.try_load_texture(&url, eframe::egui::TextureOptions::LINEAR, SizeHint::default()) {
            Ok(TexturePoll::Ready { texture }) => drop(ready.insert(seq, texture.id)),
            // Still downloading or decoding: ask again when the loader repaints.
            Ok(TexturePoll::Pending { .. }) => pending.push(seq),
            // Nobody drew this one: there is another picture to try, at once.
            Err(_) if twemoji_url(&seq) != url => {
                pending.push(seq);
                ctx.request_repaint();
            }
            Err(_) => failed.push(seq),
        }
    }
    let Ok(mut g) = TEXT_EMOJI.lock() else { return };
    let state = g.get_or_insert_with(Default::default);
    let now = std::time::Instant::now();
    state.failed.retain(|_, at| at.elapsed() < RETRY_FAILED);
    state.failed.extend(failed.into_iter().map(|seq| (seq, now)));
    // A picture that just arrived: draw the frame again with it (even though
    // its shapes are the same as the frame on screen).
    if ready.iter().any(|(seq, id)| state.ready.get(seq) != Some(id)) {
        eframe::egui::epaint::emoji::pictures_changed();
        ctx.request_repaint();
    }
    // A drawn frame asked for every emoji on screen; otherwise only the
    // pending ones came back, and the rest are still shown.
    if drawn {
        state.ready = ready;
    } else {
        state.ready.extend(ready);
    }
    state.wanted.extend(pending);
}

// ---- finding emoji --------------------------------------------------------------

/// An emoji's other shortcodes and its search words (see `emoji_data::SEARCH`).
fn search_terms(emoji: &str) -> Option<(&'static str, &'static str)> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<String, (&'static str, &'static str)>> = OnceLock::new();
    // (Looked up without variation selectors: "👍" and "👍️" are one emoji.)
    let key = |s: &str| s.chars().filter(|c| *c != '\u{FE0F}').collect::<String>();
    MAP.get_or_init(|| crate::emoji_data::SEARCH.iter().map(|(e, codes, words)| (key(e), (*codes, *words))).collect()).get(&key(emoji)).copied()
}

/// The emoji picker's search, as Discord's (its EmojiStore's
/// `searchWithoutFetchingLatest` and `getSearchResultsOrder`): an emoji
/// answers when one of its names, or for a standard emoji one of its
/// describing words, contains what was typed (case, spaces and underscores
/// aside), and answers are ranked by how well the name fits.
pub struct Search {
    /// What names are matched against: lowercase, no spaces or underscores.
    needle: String,
    /// What names are ranked by: lowercase, as typed.
    typed: String,
}

impl Search {
    /// For what's typed in the search box, one colon off each end, as
    /// Discord takes it (spaces stay: "cat " isn't the name "cat");
    /// `None` when nothing is.
    pub fn new(query: &str) -> Option<Self> {
        let q = query.strip_prefix(':').unwrap_or(query);
        let typed = q.strip_suffix(':').unwrap_or(q).to_lowercase();
        let needle: String = typed.chars().filter(|c| *c != ' ' && *c != '_').collect();
        (!typed.is_empty()).then_some(Self { needle, typed })
    }

    /// A name answers when it contains the query (underscores aside).
    pub fn matches(&self, name: &str) -> bool {
        name.to_lowercase().replace('_', "").contains(&self.needle)
    }

    /// A standard emoji answers by its name, another of its shortcodes or a
    /// word that describes it ("laugh" finds 😂).
    pub fn matches_standard(&self, emoji: &str, name: &str) -> bool {
        self.matches(name) || search_terms(emoji).is_some_and(|(codes, words)| codes.split(' ').chain(words.split(' ')).any(|w| !w.is_empty() && self.matches(w)))
    }

    /// Discord's rank for an answer: 1, plus 4 for the name itself, 2 for
    /// the query as a whole word of it ("cat" in "cat_face", "smiley_cat"
    /// or "cats"; a capital letter bounds a word too, as in Discord's check),
    /// 1 when the name starts with it; times a hundredth of how much you use
    /// the emoji (its frecency), if more than 1. Higher is better; ties go
    /// by name.
    pub fn score(&self, name: &str, frecency: Option<f64>) -> f64 {
        let lower = name.to_lowercase();
        let exact = lower == self.typed;
        let word = whole_word(&lower, &self.typed) || whole_word(name, &self.typed);
        let prefix = lower.starts_with(&self.typed);
        let base = 1.0 + if exact { 4.0 } else { 0.0 } + if word { 2.0 } else { 0.0 } + if prefix { 1.0 } else { 0.0 };
        base * frecency.map_or(1.0, |f| (f / 100.0).max(1.0))
    }
}

/// Discord's `(^|_|[A-Z])query s?([A-Z]|_|$)`: `word` (lowercase) in `name`
/// at its start or after an underscore or a capital, followed (after an
/// optional "s") by its end, an underscore or a capital.
fn whole_word(name: &str, word: &str) -> bool {
    let ends = |rest: &str| rest.is_empty() || rest.starts_with('_') || rest.starts_with(|c: char| c.is_ascii_uppercase());
    name.char_indices().any(|(i, _)| {
        let before = &name[..i];
        let starts = i == 0 || before.ends_with('_') || before.ends_with(|c: char| c.is_ascii_uppercase());
        starts && name[i..].strip_prefix(word).is_some_and(|rest| ends(rest) || rest.strip_prefix('s').is_some_and(ends))
    })
}

/// Whether one of the words that describe a standard emoji has `query` in
/// it (Discord's ":" list: "smi" finds 🫳 by "dismiss"). `query` is lowercase.
pub fn described_by(emoji: &str, query: &str) -> bool {
    !query.is_empty() && search_terms(emoji).is_some_and(|(_, words)| words.split(' ').any(|w| w.contains(query)))
}

/// The standard emoji for a shortcode typed out, by any of its names
/// (":joy:", ":tears_of_joy:", ":+1:").
pub fn by_any_name(name: &str) -> Option<&'static str> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut m: HashMap<&'static str, &'static str> = HashMap::new();
        for (emoji, codes, _) in crate::emoji_data::SEARCH.iter() {
            for code in codes.split(' ').filter(|c| !c.is_empty()) {
                m.entry(code).or_insert(*emoji);
            }
        }
        // (An emoji's own name wins over another's alias.)
        for (emoji, name) in crate::emoji_data::CATEGORIES.iter().flat_map(|(_, items)| items.iter()) {
            m.insert(*name, *emoji);
        }
        m
    });
    map.get(name).copied()
}

// ---- skin tones ---------------------------------------------------------------

/// The skin tone the emoji picker is set to: 0 none (yellow), 1 light … 5
/// dark. Discord's "diversity" selector; kept in RustCord's own preferences.
static SKIN_TONE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn skin_tone() -> u8 {
    SKIN_TONE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_skin_tone(tone: u8) {
    SKIN_TONE.store(tone.min(5), std::sync::atomic::Ordering::Relaxed);
}

/// `emoji` in a skin tone (1..=5), if it comes in tones.
pub fn toned(emoji: &str, tone: u8) -> Option<&'static str> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<String, &'static [&'static str; 5]>> = OnceLock::new();
    if !(1..=5).contains(&tone) {
        return None;
    }
    // (Looked up without variation selectors: "☝" and "☝️" are one emoji.)
    let key = |s: &str| s.chars().filter(|c| *c != '\u{FE0F}').collect::<String>();
    let map = MAP.get_or_init(|| crate::emoji_data::SKIN_TONES.iter().map(|(base, tones)| (key(base), tones)).collect());
    map.get(&key(emoji)).map(|tones| tones[tone as usize - 1])
}

/// `emoji` as the picker's skin tone setting shows and sends it.
pub fn in_chosen_tone(emoji: &str) -> std::borrow::Cow<'_, str> {
    match toned(emoji, skin_tone()) {
        Some(t) => std::borrow::Cow::Borrowed(t),
        None => std::borrow::Cow::Borrowed(emoji),
    }
}

/// The emoji for a shortcode ("military_helmet" → 🪖), Discord/Slack names.
pub fn from_shortcode(name: &str) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let map = MAP.get_or_init(|| crate::shortcodes::SHORTCODES.iter().copied().collect());
    let hex = map.get(name.trim_matches(':'))?;
    hex.split('-').map(|h| u32::from_str_radix(h, 16).ok().and_then(char::from_u32)).collect()
}

/// An emoji spelled as Discord spells it, with a variation selector only where Discord
/// has one ("✅", "❤️"): the reactions endpoint answers "Unknown Emoji" to any other
/// spelling, and Discord's own reactions are compared with this one.
pub fn discord_form(emoji: &str) -> String {
    if let Some(e) = shortcode_of(emoji).and_then(from_shortcode) {
        return e;
    }
    // A skin tone follows the bare emoji ("✌🏻").
    let chars: Vec<char> = emoji.chars().collect();
    chars
        .iter()
        .enumerate()
        .filter(|(i, c)| **c != '\u{FE0F}' || !chars.get(i + 1).is_some_and(|n| ('\u{1F3FB}'..='\u{1F3FF}').contains(n)))
        .map(|(_, c)| *c)
        .collect()
}

/// A reaction with its Unicode emoji in [`discord_form`].
pub fn discord_reaction(mut emoji: discord::model::ReactionEmoji) -> discord::model::ReactionEmoji {
    if emoji.id.is_none() {
        emoji.name = emoji.name.as_deref().map(discord_form);
    }
    emoji
}

/// Discord's emoticons and the emoji each becomes (its own table, read
/// 2026-12-27).
#[rustfmt::skip]
const EMOTICONS: &[(&str, &[&str])] = &[
    ("angry", &[">:(", ">:-(", ">=(", ">=-("]),
    ("blush", &[":\")", ":-\")", "=\")", "=-\")"]),
    ("broken_heart", &["</3", "<\\3"]),
    ("confused", &[":-\\", ":-/", "=-\\", "=-/"]),
    ("cry", &[":'(", ":'-(", ":,(", ":,-(", "='(", "='-(", "=,(", "=,-("]),
    ("slight_frown", &[":(", ":-(", "=(", "=-("]),
    ("heart", &["<3", "♡"]),
    ("imp", &["]:(", "]:-(", "]=(", "]=-("]),
    ("innocent", &["o:)", "O:)", "o:-)", "O:-)", "0:)", "0:-)", "o=)", "O=)", "o=-)", "O=-)", "0=)", "0=-)"]),
    ("joy", &[":'D", ":'-D", ":,D", ":,-D", "='D", "='-D", "=,D", "=,-D"]),
    ("kissing", &[":*", ":-*", "=*", "=-*"]),
    ("laughing", &["x-)", "X-)"]),
    ("neutral_face", &[":|", ":-|", "=|", "=-|"]),
    ("open_mouth", &[":o", ":-o", ":O", ":-O", "=o", "=-o", "=O", "=-O"]),
    ("rage", &[":@", ":-@", "=@", "=-@"]),
    ("smile", &[":D", ":-D", "=D", "=-D"]),
    ("smiling_face_with_tear", &[":')", ":'-)", ":,)", ":,-)", "=')", "='-)", "=,)", "=,-)"]),
    ("slight_smile", &[":)", ":-)", "=)", "=-)"]),
    ("smiling_imp", &["]:)", "]:-)", "]=)", "]=-)"]),
    ("sob", &[":,'(", ":,'-(", ";(", ";-(", "=,'(", "=,'-("]),
    ("stuck_out_tongue", &[":P", ":-P", "=P", "=-P"]),
    ("sunglasses", &["8-)", "B-)"]),
    ("sweat", &[",:(", ",:-(", ",=(", ",=-("]),
    ("sweat_smile", &[",:)", ",:-)", ",=)", ",=-)"]),
    ("unamused", &[":s", ":-S", ":z", ":-Z", ":$", ":-$", "=s", "=-S", "=z", "=-Z", "=$", "=-$"]),
    ("wink", &[";)", ";-)"]),
];

/// The emoji an emoticon stands for: ":)" → 🙂.
fn from_emoticon(text: &str) -> Option<&'static str> {
    let (name, _) = EMOTICONS.iter().find(|(_, all)| all.contains(&text))?;
    by_any_name(name)
}

/// `text` with the emoticons standing alone (between spaces, or at either
/// end) made emoji, as Discord does it when a message is sent. Code stays as
/// it was typed.
pub fn emoticons(text: &str) -> std::borrow::Cow<'_, str> {
    let mut out = String::new();
    // (`kept`: how far `out` has the text.)
    let (mut kept, mut at) = (0, 0);
    while let Some(c) = text[at..].chars().next() {
        if c == '`' {
            // Code: from a run of backticks to the next one as long.
            let run = text[at..].bytes().take_while(|b| *b == b'`').count();
            let mut end = at + run;
            at = loop {
                let Some(i) = text[end..].find('`') else { break at + run };
                let closing = text[end + i..].bytes().take_while(|b| *b == b'`').count();
                end += i + closing;
                if closing == run {
                    break end;
                }
            };
            continue;
        }
        let alone = text[..at].chars().next_back().is_none_or(char::is_whitespace);
        if !c.is_whitespace() && alone {
            let word = &text[at..text[at..].find([' ', '\n']).map_or(text.len(), |i| at + i)];
            if let Some(emoji) = from_emoticon(word) {
                out.push_str(&text[kept..at]);
                out.push_str(emoji);
                at += word.len();
                kept = at;
                continue;
            }
        }
        at += c.len_utf8();
    }
    if kept == 0 {
        return text.into();
    }
    out.push_str(&text[kept..]);
    out.into()
}

/// The shortcode for an emoji (👍 → "thumbsup"), for tooltips like
/// Discord's "reacted with :tada:".
pub fn shortcode_of(emoji: &str) -> Option<&'static str> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    let key = |s: &str| s.chars().filter(|c| *c as u32 != 0xFE0F).map(|c| format!("{:x}", c as u32)).collect::<Vec<_>>().join("-");
    let map = MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for (name, hex) in crate::shortcodes::SHORTCODES.iter() {
            let k: String = hex.split('-').filter(|h| *h != "fe0f").collect::<Vec<_>>().join("-");
            // The first (alphabetical) name wins, except Discord's thumbs.
            let e = m.entry(k).or_insert(*name);
            if *name == "thumbsup" || *name == "thumbsdown" {
                *e = *name;
            }
        }
        m
    });
    map.get(&key(emoji)).copied()
}

/// An emoji as Discord spells it: Unicode's fully-qualified form, U+FE0F
/// only where it belongs ("❓", "❤️"). The picker's table has the selector
/// on more emoji, and Discord's forum tags, default reactions and poll
/// answers refuse those spellings ("Invalid emoji id or name").
pub fn qualified(emoji: &str) -> std::borrow::Cow<'_, str> {
    match shortcode_of(emoji).and_then(from_shortcode) {
        Some(e) => std::borrow::Cow::Owned(e),
        None => std::borrow::Cow::Borrowed(emoji),
    }
}

/// Image for an emoji sequence: Discord's Twemoji, as in its own clients, or
/// the picked style's. (One that style doesn't have is Twemoji's.)
pub fn twemoji_url(seq: &str) -> String {
    let style = style();
    if let Some(url) = styled_url(style, seq).filter(|url| !is_missing(url)) {
        // (Microsoft's are 256 px wide: more than any is drawn at.)
        return if style == Style::Microsoft { url + "#fit=72x72" } else { url };
    }
    let url = twemoji_png(seq);
    if is_missing(&url) {
        // (Up to the first joiner; failing that, the first character alone.)
        let head = seq.split('\u{200D}').next().unwrap_or(seq);
        let first: String = seq.chars().take(1).collect();
        for part in [head, first.as_str()] {
            let alt = twemoji_png(part);
            if alt != url {
                return alt;
            }
        }
    }
    url
}

/// Twemoji PNG for an emoji sequence, however it was typed: the variation
/// selectors people's keyboards add or leave out (🤷‍♂ vs 🤷‍♂️) are dropped
/// and put back the way Twemoji names its files.
pub fn twemoji_png(seq: &str) -> String {
    let cps: Vec<u32> = seq.chars().map(|c| c as u32).filter(|c| !matches!(c, 0xFE0F | 0xFE0E)).collect();
    let zwj = cps.contains(&0x200D);
    let mut code: Vec<String> = Vec::with_capacity(cps.len() + 2);
    for (i, c) in cps.iter().enumerate() {
        code.push(format!("{c:x}"));
        let toned = cps.get(i + 1).is_some_and(|n| (0x1F3FB..=0x1F3FF).contains(n));
        if zwj && !toned && ZWJ_KEEPS_VS.contains(c) {
            code.push("fe0f".into());
        }
    }
    format!("{TWEMOJI_BASE}/{}.png", code.join("-"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn reactions_are_spelled_as_discord_spells_them() {
        assert_eq!(discord_form("✅\u{FE0F}"), "✅");
        assert_eq!(discord_form("✅"), "✅");
        assert_eq!(discord_form("❤"), "❤\u{FE0F}");
        assert_eq!(discord_form("👍"), "👍");
        assert_eq!(discord_form("✌\u{FE0F}🏻"), "✌🏻");
    }

    use super::*;

    fn first(s: &str) -> Option<String> {
        let chars: Vec<char> = s.chars().collect();
        emoji_len(&chars, 0).map(|n| chars[..n].iter().collect())
    }

    #[test]
    fn emoticons_become_emoji_as_on_discord() {
        for (name, all) in EMOTICONS {
            assert!(by_any_name(name).is_some(), "no emoji called {name}");
            for e in *all {
                assert_eq!(emoticons(e), by_any_name(name).unwrap(), "{e}");
            }
        }
        assert_eq!(emoticons("hi :) there <3\n:D"), "hi 🙂 there ❤️\n😄");
        // Only on their own: not in words, addresses or before a full stop.
        for text in ["a:)", ":).", "https://example.com/x:/y", "(:", "10:30", "C:\\", ":)\tx"] {
            assert_eq!(emoticons(text), text);
        }
        // Code stays as typed; a lone backtick is no code.
        assert_eq!(emoticons("`:) :)` :)"), "`:) :)` 🙂");
        assert_eq!(emoticons("```\n:)\n``` :)"), "```\n:)\n``` 🙂");
        assert_eq!(emoticons("it`s :)"), "it`s 🙂");
    }

    #[test]
    fn detects_sequences() {
        assert_eq!(first("🦀 hi").as_deref(), Some("🦀"));
        assert_eq!(first("👨‍💻!").as_deref(), Some("👨‍💻"));
        assert_eq!(first("👍🏽x").as_deref(), Some("👍🏽"));
        assert_eq!(first("🇨🇿").as_deref(), Some("🇨🇿"));
        assert_eq!(first("❤️").as_deref(), Some("❤️"));
        assert_eq!(first("1️⃣").as_deref(), Some("1️⃣"));
        assert_eq!(first("❤ plain"), None);
        assert_eq!(first("1 apple"), None);
        assert_eq!(first("a"), None);
    }

    #[test]
    fn qualified_spelling() {
        assert_eq!(qualified("\u{2753}\u{FE0F}"), "\u{2753}");
        assert_eq!(qualified("\u{2764}"), "\u{2764}\u{FE0F}");
        assert_eq!(qualified("\u{1F980}"), "\u{1F980}");
        assert_eq!(qualified("\u{1F44D}\u{1F3FD}"), "\u{1F44D}\u{1F3FD}");
        // The picker table's thumbs carry U+FE0F, an Unknown Emoji to Discord's reactions (#278).
        assert_eq!(qualified("\u{1F44D}\u{FE0F}"), "\u{1F44D}");
        assert_eq!(qualified("\u{1F44E}\u{FE0F}"), "\u{1F44E}");
    }

    #[test]
    fn urls() {
        assert!(twemoji_png("🦀").ends_with("/1f980.png"));
        assert!(twemoji_png("❤️").ends_with("/2764.png"));
        assert!(twemoji_png("👨‍💻").ends_with("/1f468-200d-1f4bb.png"));
        // With or without the variation selector: the same file.
        assert!(twemoji_png("\u{1F937}\u{200D}\u{2642}").ends_with("/1f937-200d-2642-fe0f.png"));
        assert!(twemoji_png("\u{1F937}\u{200D}\u{2642}\u{FE0F}").ends_with("/1f937-200d-2642-fe0f.png"));
        assert!(twemoji_png("\u{1F3F3}\u{200D}\u{1F308}").ends_with("/1f3f3-fe0f-200d-1f308.png"));
        assert!(twemoji_png("\u{1F3CC}\u{1F3FD}\u{200D}\u{2642}\u{FE0F}").ends_with("/1f3cc-1f3fd-200d-2642-fe0f.png"));
        assert!(twemoji_png("\u{1F441}\u{FE0F}\u{200D}\u{1F5E8}\u{FE0F}").ends_with("/1f441-200d-1f5e8.png"));
        assert!(twemoji_png("\u{1F469}\u{200D}\u{2764}\u{200D}\u{1F468}").ends_with("/1f469-200d-2764-fe0f-200d-1f468.png"));
        assert!(twemoji_png("1\u{FE0F}\u{20E3}").ends_with("/31-20e3.png"));
    }

    #[test]
    fn other_styles_name_their_files_in_full() {
        let apple = |seq| styled_url(Style::Apple, seq).unwrap();
        assert!(apple("🦀").ends_with("/64/1f980.png"));
        assert!(apple("\u{2764}").ends_with("/2764-fe0f.png") && apple("\u{2764}\u{FE0F}").ends_with("/2764-fe0f.png"));
        assert!(apple("\u{2753}\u{FE0F}").ends_with("/2753.png"));
        assert!(apple("1\u{20E3}").ends_with("/0031-fe0f-20e3.png"));
        assert!(apple("\u{1F937}\u{200D}\u{2642}").ends_with("/1f937-200d-2642-fe0f.png"));
        assert!(apple("\u{1F3CC}\u{1F3FD}\u{200D}\u{2642}\u{FE0F}").ends_with("/1f3cc-1f3fd-200d-2642-fe0f.png"));
        assert!(apple("\u{1F3F3}\u{200D}\u{1F308}").ends_with("/1f3f3-fe0f-200d-1f308.png"));
        assert_eq!(styled_url(Style::Discord, "🦀"), None);
        assert_eq!(styled_url(Style::Microsoft, "🇨🇿"), None);
        assert!(styled_url(Style::Microsoft, "😀").unwrap().ends_with("/1f600.webp"));
        // The numbers saved in a running RustCord are the styles' places.
        assert!(Style::ALL.iter().enumerate().all(|(i, (s, _))| *s as usize == i));
    }

    #[test]
    fn search() {
        assert_eq!(by_any_name("joy"), Some("😂"));
        assert_eq!(by_any_name("tears_of_joy"), Some("😂"));
        assert_eq!(by_any_name("nope_nothing"), None);
    }

    #[test]
    fn picker_search_matches_like_discord() {
        assert!(Search::new("").is_none());
        assert!(Search::new("::").is_none());
        let s = Search::new(":Thumbs Up:").unwrap();
        assert!(s.matches("thumbs_up") && s.matches("ThumbsUp"));
        assert!(s.matches_standard("👍", "thumbsup"));
        // Inside a describing word, not only at its start (Discord's "contains").
        assert!(Search::new("augh").unwrap().matches_standard("😂", "joy"));
        assert!(!Search::new("crab").unwrap().matches_standard("😂", "joy"));
        // Two words typed must sit together in one name or word.
        assert!(!Search::new("happy crying").unwrap().matches_standard("😂", "joy"));
    }

    #[test]
    fn picker_search_ranks_like_discord() {
        let s = Search::new("cat").unwrap();
        // The name itself 1+4+2+1, a whole first word 1+2+1, a word later
        // 1+2, a start that isn't a word 1+1, inside 1.
        assert_eq!(s.score("cat", None), 8.0);
        assert_eq!(s.score("cat_face", None), 4.0);
        assert_eq!(s.score("smiley_cat", None), 3.0);
        assert_eq!(s.score("cats", None), 4.0);
        assert_eq!(s.score("catapult", None), 2.0);
        assert_eq!(s.score("scatter", None), 1.0);
        // A capital bounds a word too, but the check is case-sensitive, as
        // Discord's: "pepe" only starts "PepeLaugh", "laugh" is a word of "KEKlaugh".
        assert_eq!(Search::new("pepe").unwrap().score("PepeLaugh", None), 2.0);
        assert_eq!(Search::new("laugh").unwrap().score("KEKlaugh", None), 3.0);
        // Use multiplies it, but never below the name's own rank.
        assert_eq!(s.score("scatter", Some(400.0)), 4.0);
        assert_eq!(s.score("scatter", Some(50.0)), 1.0);
        // A space typed after it still finds the name, but no longer is it.
        let spaced = Search::new("cat ").unwrap();
        assert!(spaced.matches("cat"));
        assert_eq!(spaced.score("cat", None), 1.0);
    }

    #[test]
    fn skin_tones() {
        assert_eq!(toned("👍", 3), Some("👍🏽"));
        assert_eq!(toned("👍", 0), None);
        assert_eq!(toned("🦀", 3), None);
        // With or without the variation selector.
        assert!(toned("\u{261D}", 5).is_some() && toned("\u{261D}\u{FE0F}", 5).is_some());
        assert!(twemoji_png(toned("🤷", 1).unwrap()).ends_with("/1f937-1f3fb.png"));
    }
}
