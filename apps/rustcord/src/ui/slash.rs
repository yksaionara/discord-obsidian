//! A slash command being filled in, as Discord's web client shows it: the
//! command's name in the message box with a pill per option after it, a bar
//! above the box naming the option the caret is in, and a list above that
//! with what the option can be (members, roles, channels, choices) or the
//! options still to add.
//!
//! A pick keeps what it stands for (a member's ID, a choice's value) beside
//! the text the pill shows, and every value is checked the way Discord
//! checks it before the command goes, so a typed name never reaches the
//! wrong person.

use crate::app::RustCord;
use crate::features::{CommandAuto, CommandDraft, CommandOption, OptionAuto, OptionPick, PickKind};
use crate::style::{bold_font, icon, icon_font, medium};
use discord::model::{permissions, Id};
use eframe::egui::{self, pos2, vec2, Align2, Color32, EventFilter, FontId, Key, Modifiers, Order, Rect, Sense, Stroke, TextEdit, Ui};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub(super) const STRING: u64 = 3;
pub(super) const INTEGER: u64 = 4;
pub(super) const BOOLEAN: u64 = 5;
pub(super) const USER: u64 = 6;
pub(super) const CHANNEL: u64 = 7;
pub(super) const ROLE: u64 = 8;
pub(super) const MENTIONABLE: u64 = 9;
pub(super) const NUMBER: u64 = 10;
pub(super) const ATTACHMENT: u64 = 11;

/// Discord's limits on what a pill and the text after the pills hold.
const MAX_VALUE: usize = 6000;
const MAX_TAIL: usize = 100;
/// Rows of members, roles or channels the list shows at most.
const MAX_ROWS: usize = 25;
/// Integers Discord accepts: those a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;
/// An option the app suggests values for is asked about as Discord asks
/// (a 500 ms debounce, leading and trailing: at once after a quiet spell,
/// then 500 ms after the last change), and given up on when no answer
/// comes in time.
const AUTOCOMPLETE_PAUSE: Duration = Duration::from_millis(500);
const AUTOCOMPLETE_WAIT: Duration = Duration::from_secs(10);
/// Answers kept per option (past that the oldest are forgotten).
const AUTOCOMPLETE_KEPT: usize = 64;

/// Discord's --red-400 (an option that can't be sent).
const ERROR_RED: Color32 = Color32::from_rgb(218, 62, 68);

/// The option's type (3: string when it says nothing).
pub(super) fn kind(def: &Value) -> u64 {
    def["type"].as_u64().unwrap_or(STRING)
}

fn required(def: &Value) -> bool {
    def["required"].as_bool().unwrap_or(false)
}

fn name(def: &Value) -> &str {
    def["name"].as_str().unwrap_or("")
}

/// The pills a command starts with: its required options, in order.
pub(super) fn first_pills(defs: &[Value]) -> Vec<CommandOption> {
    defs.iter().filter(|d| required(d)).map(|d| CommandOption { name: name(d).to_string(), ..Default::default() }).collect()
}

/// What typed values are looked up in. Built when values are checked (the
/// caret leaving a pill, Enter), never every frame.
#[derive(Default)]
pub(super) struct Lookup {
    /// (ID, username, the other names they go by here: display name, nickname).
    pub users: Vec<(Id, String, Vec<String>)>,
    pub roles: Vec<(Id, String)>,
    /// (ID, name, type).
    pub channels: Vec<(Id, String, u8)>,
}

/// `<@123>`, `<@!123>`, `<@&123>` or `<#123>` (`opens`: the openings
/// allowed): the ID inside.
fn mention_id(text: &str, opens: &[&str]) -> Option<Id> {
    let inner = text.strip_suffix('>')?;
    let digits = opens.iter().find_map(|o| inner.strip_prefix(o))?;
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then(|| digits.parse().ok().map(Id)).flatten()
}

/// The one ID among `hits`, if there is exactly one.
fn only(mut hits: impl Iterator<Item = Id>) -> Option<Id> {
    let first = hits.next()?;
    hits.all(|h| h == first).then_some(first)
}

fn find_user(text: &str, look: &Lookup) -> Option<Id> {
    if let Some(id) = mention_id(text, &["<@!", "<@"]) {
        return Some(id);
    }
    let q = text.strip_prefix('@').unwrap_or(text);
    if q.is_empty() {
        return None;
    }
    // A member's ID (only someone RustCord knows: a name made of digits
    // isn't taken for one).
    if let Some(u) = look.users.iter().find(|u| u.0.to_string() == q) {
        return Some(u.0);
    }
    // Usernames are unique; display names and nicknames aren't, so one of
    // those counts only when exactly one person goes by it.
    if let Some(u) = look.users.iter().find(|u| u.1.eq_ignore_ascii_case(q)) {
        return Some(u.0);
    }
    let q = q.to_lowercase();
    only(look.users.iter().filter(|u| u.2.iter().any(|n| n.to_lowercase() == q)).map(|u| u.0))
}

fn find_role(text: &str, look: &Lookup) -> Option<Id> {
    if let Some(id) = mention_id(text, &["<@&"]) {
        return Some(id);
    }
    let q = text.strip_prefix('@').unwrap_or(text);
    if q.is_empty() {
        return None;
    }
    if let Some(r) = look.roles.iter().find(|r| r.0.to_string() == q) {
        return Some(r.0);
    }
    only(look.roles.iter().filter(|r| r.1.to_lowercase() == q.to_lowercase()).map(|r| r.0))
}

fn find_channel(text: &str, look: &Lookup, allowed: &[u8]) -> Option<Id> {
    let ok = |kind: u8| allowed.is_empty() || allowed.contains(&kind);
    if let Some(id) = mention_id(text, &["<#"]) {
        return look.channels.iter().find(|c| c.0 == id && ok(c.2)).map(|c| c.0);
    }
    let q = text.strip_prefix('#').unwrap_or(text);
    if q.is_empty() {
        return None;
    }
    if let Some(c) = look.channels.iter().find(|c| c.0.to_string() == q && ok(c.2)) {
        return Some(c.0);
    }
    only(look.channels.iter().filter(|c| ok(c.2) && c.1.to_lowercase() == q.to_lowercase()).map(|c| c.0))
}

/// The channel types an option takes (empty: any).
pub(super) fn channel_types(def: &Value) -> Vec<u8> {
    def["channel_types"].as_array().map(|a| a.iter().filter_map(|t| t.as_u64()).filter_map(|t| u8::try_from(t).ok()).collect()).unwrap_or_default()
}

/// A typed boolean: "true"/"false", or the words the list shows in RustCord's
/// language.
fn parse_bool(text: &str) -> Option<bool> {
    let text = text.trim().to_lowercase();
    [("true", "True", true), ("false", "False", false)]
        .into_iter()
        .find(|(plain, label, _)| text == *plain || text == crate::i18n::tr(label).to_lowercase())
        .map(|(.., b)| b)
}

/// The choice whose name (or value) was typed.
fn find_choice(def: &Value, text: &str) -> Option<Value> {
    def["choices"].as_array()?.iter().find(|c| c["name"].as_str().is_some_and(|n| n.to_lowercase() == text.to_lowercase()) || value_text(&c["value"]) == text).map(|c| c["value"].clone())
}

/// A choice's value as typed: `5`, `big` (not `"big"`).
fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Discord's message for a number outside an option's range, if it is.
fn out_of_range(def: &Value, n: f64) -> Option<String> {
    let (min, max) = (def["min_value"].as_f64(), def["max_value"].as_f64());
    let (lo, hi) = (value_text(&def["min_value"]), value_text(&def["max_value"]));
    let low = min.is_some_and(|m| n < m);
    let high = max.is_some_and(|m| n > m);
    if !low && !high {
        return None;
    }
    Some(match (min, max) {
        (Some(_), Some(_)) => crate::i18n::trf("Enter a number between {minimum} and {maximum}.", &[("minimum", &lo), ("maximum", &hi)]),
        (Some(_), None) => crate::i18n::trf("Enter a number greater than or equal to {minimum}.", &[("minimum", &lo)]),
        _ => crate::i18n::trf("Enter a number less than or equal to {maximum}.", &[("maximum", &hi)]),
    })
}

/// Discord's message for text too short or too long, if it is (lengths
/// counted as JavaScript counts them, in UTF-16 units).
fn bad_length(def: &Value, text: &str) -> Option<String> {
    let len = text.encode_utf16().count() as u64;
    let (min, max) = (def["min_length"].as_u64(), def["max_length"].as_u64());
    if min.is_none_or(|m| len >= m) && max.is_none_or(|m| len <= m) {
        return None;
    }
    let s = |n: u64| n.to_string();
    Some(match (min, max) {
        (Some(a), Some(b)) if a == b => crate::i18n::trf("Enter {value} characters.", &[("value", &s(a))]),
        (Some(a), Some(b)) => crate::i18n::trf("Enter between {minimum} and {maximum} characters.", &[("minimum", &s(a)), ("maximum", &s(b))]),
        (Some(a), None) => crate::i18n::trf("Enter {minimum} or more characters.", &[("minimum", &s(a))]),
        (None, b) => crate::i18n::trf("Enter {maximum} or fewer characters.", &[("maximum", &s(b.unwrap_or(0)))]),
    })
}

/// The value an option sends, checked as Discord checks it: Ok(None) when an
/// optional one is left empty, the message to show when it can't go.
pub(super) fn check(def: &Value, opt: Option<&CommandOption>, look: &Lookup) -> Result<Option<Value>, String> {
    let missing = || if required(def) { Err(crate::i18n::tr("This option is required. Specify a value.").to_string()) } else { Ok(None) };
    let Some(opt) = opt else { return missing() };
    if let Some(p) = &opt.pick {
        return Ok(Some(p.value.clone()));
    }
    let text = opt.text.trim();
    if text.is_empty() {
        return missing();
    }
    let has_choices = def["choices"].as_array().is_some_and(|a| !a.is_empty());
    let err = |m: &str| Err(crate::i18n::tr(m).to_string());
    let value = match kind(def) {
        _ if has_choices => match find_choice(def, text) {
            Some(v) => v,
            None => return err("Not a valid choice."),
        },
        INTEGER => match text.parse::<i64>() {
            Ok(n) if n.abs() <= MAX_SAFE_INTEGER => match out_of_range(def, n as f64) {
                Some(m) => return Err(m),
                None => json!(n),
            },
            _ => return err("Input a valid integer."),
        },
        NUMBER => match text.parse::<f64>() {
            Ok(n) if n.is_finite() => match out_of_range(def, n) {
                Some(m) => return Err(m),
                None => json!(n),
            },
            _ => return err("Input a valid number."),
        },
        BOOLEAN => match parse_bool(text) {
            Some(b) => json!(b),
            None => return err("Pick either true or false."),
        },
        USER => match find_user(text, look) {
            Some(id) => json!(id.to_string()),
            None => return err("Not a valid user."),
        },
        ROLE => match find_role(text, look) {
            Some(id) => json!(id.to_string()),
            None => return err("Not a valid role."),
        },
        MENTIONABLE => match (find_user(text, look), find_role(text, look)) {
            (Some(id), None) | (None, Some(id)) => json!(id.to_string()),
            _ => return err("Not a valid user or role."),
        },
        CHANNEL => match find_channel(text, look, &channel_types(def)) {
            Some(id) => json!(id.to_string()),
            None => return err("Not a valid channel."),
        },
        // A file is only ever picked.
        ATTACHMENT => return missing(),
        _ => match bad_length(def, text) {
            Some(m) => return Err(m),
            None => json!(text),
        },
    };
    Ok(Some(value))
}

/// The options not in a pill yet whose names start with `typed`: the
/// required ones first, then the others.
fn options_to_add<'a>(defs: &'a [Value], pills: &[CommandOption], typed: &str) -> (Vec<&'a Value>, Vec<&'a Value>) {
    let q = typed.trim().to_lowercase();
    let left = defs.iter().filter(|d| !pills.iter().any(|p| p.name == name(d)) && name(d).to_lowercase().starts_with(&q));
    left.partition(|d| required(d))
}

/// The muted words after the pills: "+2 more" (with pills) or "+3 options".
fn trailing_hint(defs: &[Value], pills: &[CommandOption]) -> Option<String> {
    let left = defs.iter().filter(|d| !pills.iter().any(|p| p.name == name(d))).count();
    if left == 0 {
        return None;
    }
    let count = left.to_string();
    Some(if pills.is_empty() { crate::i18n::trf("+{count} options", &[("count", &count)]) } else { crate::i18n::trf("+{count} more", &[("count", &count)]) })
}

/// "name:" typed after the pills: the option it names.
fn named_option<'a>(defs: &'a [Value], pills: &[CommandOption], tail: &str) -> Option<&'a Value> {
    let typed = tail.trim().strip_suffix(':')?;
    defs.iter().find(|d| name(d).eq_ignore_ascii_case(typed) && !pills.iter().any(|p| p.name == name(d)))
}

/// One row of the list above the bar.
enum Row {
    Member { id: Id, name: String, tag: String, avatar: Option<String> },
    Role { id: Id, name: String, color: u32 },
    Channel { id: Id, name: String, kind: u8 },
    Choice { value: Value, name: String },
    /// An option to add (after the pills).
    Option { name: String, description: String },
    /// What /sticker finds.
    Sticker(super::expression::StickerHit),
    /// What fills the list when there's nothing to pick ("Loading options
    /// failed"): Discord's 200 px box with the text in the middle.
    Message(String),
    /// A row while the app's answer is on its way: a grey bar this wide.
    Loading(f32),
}

impl Row {
    fn height(&self) -> f32 {
        match self {
            Row::Member { .. } | Row::Loading(_) => 40.0,
            Row::Message(_) => 200.0,
            Row::Sticker(_) => 48.0,
            _ => 36.0,
        }
    }

    /// Whether the highlight can sit on it.
    fn selectable(&self) -> bool {
        !matches!(self, Row::Message(_) | Row::Loading(_))
    }

    /// What picking it puts in the pill.
    fn pick(&self) -> Option<OptionPick> {
        Some(match self {
            Row::Member { id, name, .. } => OptionPick { value: json!(id.to_string()), label: format!("@{name}"), kind: PickKind::Mention },
            Row::Role { id, name, .. } => OptionPick { value: json!(id.to_string()), label: format!("@{name}"), kind: PickKind::Mention },
            Row::Channel { id, name, .. } => OptionPick { value: json!(id.to_string()), label: format!("#{name}"), kind: PickKind::Mention },
            Row::Choice { value, name } => OptionPick { value: value.clone(), label: name.clone(), kind: PickKind::Choice },
            Row::Option { .. } | Row::Sticker(_) | Row::Message(_) | Row::Loading(_) => return None,
        })
    }
}

/// The card a command's list is on: Discord's shadow and hairline.
pub(super) fn list_card(p: &egui::Painter, rect: Rect, t: &crate::style::Theme) {
    p.add(egui::epaint::Shadow { offset: vec2(0.0, 12.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(61) }.as_shape(rect, 5.0));
    p.rect_filled(rect, 5.0, t.surface_high);
    p.rect_stroke(rect.expand(0.5), 5.5, Stroke::new(1.0_f32, crate::style::rgba(255, 255, 255, 20)));
}

/// The list's groups: a title (none over a message) and its rows.
struct Section {
    title: String,
    rows: Vec<Row>,
}

/// How well `name` matches `q` (lowercase): 0 starts with it, 1 has it.
fn rank(name: &str, q: &str) -> Option<u8> {
    let n = name.to_lowercase();
    if n.starts_with(q) {
        Some(0)
    } else if n.contains(q) {
        Some(1)
    } else {
        None
    }
}

/// Discord's `fuzzysearch`: every character of `needle`, in order, in `hay`.
pub(super) fn fuzzy(needle: &str, hay: &str) -> bool {
    let (n, h) = (needle.chars().count(), hay.chars().count());
    if n > h {
        return false;
    }
    if n == h {
        return needle == hay;
    }
    let mut rest = hay.chars();
    needle.chars().all(|c| rest.any(|x| x == c))
}

/// How well a choice's name matches what's typed (`q` lowercase), as
/// Discord scores choices (web module 53799): 10 the name itself, 7 starts
/// with it, 5 holds it, 3 holds every word of it, 1 has its letters in
/// order; None leaves it out. Higher comes first.
fn choice_score(name: &str, q: &str) -> Option<u8> {
    let n = name.to_lowercase();
    let score = if n.starts_with(q) {
        if n == q {
            10
        } else {
            7
        }
    } else if n.contains(q) {
        5
    } else if q.split([',', ' ']).filter(|w| !w.is_empty()).all(|w| n.contains(w)) {
        3
    } else if fuzzy(q, &n) {
        1
    } else {
        return None;
    };
    Some(score)
}

/// An option that takes any text: no list of its own to pick from, and not a
/// built-in's name or reason ([`super::compose_tools`]), which goes as typed.
fn is_free_text(def: &Value) -> bool {
    kind(def) == STRING && def["literal"].as_bool() != Some(true) && def["autocomplete"].as_bool() != Some(true) && def["choices"].as_array().is_none_or(Vec::is_empty)
}

/// A plain text option's pick: `text[start..]` is "@query" or "#query" at
/// the caret; puts `label` and a space there instead, and returns the new
/// text with where the caret goes (in characters).
fn replace_free_query(text: &str, start: usize, query: &str, label: &str) -> (String, usize) {
    let mut chars: Vec<char> = text.chars().collect();
    let end = (start + 1 + query.chars().count()).min(chars.len());
    let inserted: Vec<char> = format!("{} ", label.trim_end()).chars().collect();
    let caret = start + inserted.len();
    chars.splice(start.min(end)..end, inserted);
    (chars.into_iter().collect(), caret)
}

/// What a pick goes in the text as: `label` ("#general"), remembered in
/// `named` with its `mention`, or the mention itself when another of that name
/// is in the text already.
fn name_picked(named: &mut Vec<(char, String, String)>, label: &str, mention: String) -> String {
    let mut chars = label.trim_end().chars();
    let (Some(sigil), name) = (chars.next(), chars.as_str().to_string()) else { return mention };
    if !matches!(sigil, '@' | '#') || named.iter().any(|(s, n, m)| *s == sigil && n.eq_ignore_ascii_case(&name) && *m != mention) {
        return mention;
    }
    if !named.iter().any(|(s, n, _)| *s == sigil && *n == name) {
        named.push((sigil, name, mention));
    }
    label.to_string()
}

/// The list's title over an option's values: "Options", or "Options
/// matching …" once something is typed.
fn options_title(typed: &str) -> String {
    match typed.trim() {
        "" => crate::i18n::tr("Options").to_string(),
        q => crate::i18n::trf("Options matching {prefix}", &[("prefix", &q)]),
    }
}

/// The system's selection colour (CSS `Highlight`), which Discord edges the
/// pill the caret is in with.
fn highlight() -> Color32 {
    #[cfg(windows)]
    {
        static COLOR: std::sync::OnceLock<Color32> = std::sync::OnceLock::new();
        *COLOR.get_or_init(|| {
            // SAFETY: GetSysColor only reads a system setting.
            let c = unsafe { windows_sys::Win32::Graphics::Gdi::GetSysColor(windows_sys::Win32::Graphics::Gdi::COLOR_HIGHLIGHT) };
            Color32::from_rgb(c as u8, (c >> 8) as u8, (c >> 16) as u8)
        })
    }
    #[cfg(not(windows))]
    {
        // (Chromium's own Highlight where there's no system colour to ask.)
        Color32::from_rgb(0, 120, 212)
    }
}

fn pill_id(ch: Id, name: &str) -> egui::Id {
    egui::Id::new(("cmd_opt", ch.0, name))
}

fn tail_id(ch: Id) -> egui::Id {
    egui::Id::new(("cmd_tail", ch.0))
}

/// Keeps the keys a text box handles itself (Tab, arrows, Escape) from moving
/// egui's focus off it.
pub(super) fn keep_keys(ui: &Ui, id: egui::Id) {
    ui.memory_mut(|m| m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
}

/// Put the caret at the end of the text in `id`, focused.
fn caret_to_end(ui: &Ui, id: egui::Id, text: &str) {
    let mut st = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(text.chars().count()))));
    st.store(ui.ctx(), id);
    ui.memory_mut(|m| m.request_focus(id));
}

/// The caret's place in `id`'s text, when nothing is selected.
fn caret(ui: &Ui, id: egui::Id) -> Option<usize> {
    TextEdit::load_state(ui.ctx(), id).and_then(|s| s.cursor.char_range()).filter(|r| r.primary.index == r.secondary.index).map(|r| r.primary.index)
}

/// What the composer row needs back from [`RustCord::command_composer`].
pub(super) struct CommandRow {
    pub edit: egui::Response,
    pub emoji_at: Option<egui::Pos2>,
    pub emoji_button: Rect,
    pub send: bool,
    /// What the message box holds now that the command is over.
    pub text: Option<String>,
}

impl RustCord {
    /// The value options of the command being filled in.
    fn command_defs(d: &CommandDraft) -> Vec<Value> {
        super::compose_tools::option_defs(&d.cmd, &d.path)
    }

    /// Everything a typed value can name in this channel (see [`Lookup`]).
    pub(super) fn command_lookup(&self, ch: Id) -> Lookup {
        let guild = self.store.channels.get(&ch).and_then(|c| c.guild_id);
        let users = self
            .mention_pool(ch)
            .into_iter()
            .map(|(u, nick)| {
                let others = [u.global_name.clone(), nick].into_iter().flatten().filter(|n| !n.is_empty()).collect();
                (u.id, u.username.clone(), others)
            })
            .collect();
        let roles = guild.and_then(|g| self.store.guilds.get(&g)).map(|g| g.guild.roles.iter().map(|r| (r.id, r.name.clone())).collect()).unwrap_or_default();
        Lookup { users, roles, channels: self.command_channels(ch) }
    }

    /// The server's channels you can see: id, name and type.
    fn command_channels(&self, ch: Id) -> Vec<(Id, String, u8)> {
        let Some(guild) = self.store.channels.get(&ch).and_then(|c| c.guild_id) else { return Vec::new() };
        self.store
            .channels
            .values()
            .filter(|c| c.guild_id == Some(guild) && self.store.channel_perms(c).is_some_and(|p| p & permissions::VIEW_CHANNEL != 0))
            .map(|c| (c.id, c.name.clone().unwrap_or_default(), c.kind))
            .collect()
    }

    /// Checks one pill (the caret has just left it) and marks it if its value
    /// can't be sent.
    fn check_pill(&mut self, ch: Id, i: usize) {
        let Some(d) = self.compose.command.as_ref().filter(|d| d.channel == ch) else { return };
        let Some(opt) = d.options.get(i) else { return };
        let defs = Self::command_defs(d);
        let Some(def) = defs.iter().find(|def| name(def) == opt.name) else { return };
        // (An empty pill is only wrong once Enter is pressed.)
        let sent = self.option_sent(d, def, opt);
        let error = if opt.pick.is_none() && opt.text.trim().is_empty() { None } else { check(def, Some(sent.as_ref().unwrap_or(opt)), &self.command_lookup(ch)).err() };
        if let Some(d) = self.compose.command.as_mut() {
            d.options[i].error = error;
        }
    }

    /// A text option as it's sent, its names made mentions as in a message (a
    /// mention can be longer than the name, or shorter). None for one that
    /// goes as typed: a built-in's, unless it's (part of) a message that's
    /// sent at once.
    fn option_sent(&self, d: &CommandDraft, def: &Value, opt: &CommandOption) -> Option<CommandOption> {
        let sends = matches!(d.cmd["name"].as_str(), Some("msg" | "shrug" | "tableflip" | "unflip" | "me" | "spoiler"));
        let as_typed = d.cmd["builtin"].as_bool() == Some(true) && !sends;
        (!as_typed && opt.pick.is_none() && is_free_text(def))
            .then(|| CommandOption { name: opt.name.clone(), text: self.resolve_picked(&opt.text, &opt.named, d.channel), ..Default::default() })
    }

    /// Enter: every option checked; the command goes, or the caret goes to
    /// the first option that's wrong, its pill marked.
    pub(super) fn submit_command(&mut self, ch: Id) {
        if self.submit_command_media(ch) {
            return;
        }
        let Some(d) = self.compose.command.as_ref().filter(|d| d.channel == ch) else { return };
        let defs = Self::command_defs(d);
        let look = self.command_lookup(ch);
        let mut values: Vec<(String, Value)> = Vec::new();
        let mut wrong: Option<(String, String)> = None;
        for def in &defs {
            let opt = d.options.iter().find(|o| o.name == name(def));
            if let Some(v) = opt.and_then(|o| self.typed_suggestion(def, o)) {
                values.push((name(def).to_string(), v));
                continue;
            }
            let sent = opt.and_then(|o| self.option_sent(d, def, o));
            match check(def, sent.as_ref().or(opt), &look) {
                Ok(Some(v)) => values.push((name(def).to_string(), v)),
                Ok(None) => {}
                Err(e) => {
                    wrong = Some((name(def).to_string(), e));
                    break;
                }
            }
        }
        let Some(mut d) = self.compose.command.take() else { return };
        if let Some((opt, e)) = wrong {
            // (A required option whose pill was removed comes back for it.)
            let i = match d.options.iter().position(|o| o.name == opt) {
                Some(i) => i,
                None => {
                    d.options.push(CommandOption { name: opt.clone(), ..Default::default() });
                    d.options.len() - 1
                }
            };
            d.options[i].error = Some(e.clone());
            d.error = Some((opt, e));
            d.focus = Some(Some(i));
            self.compose.command = Some(d);
            return;
        }
        match self.run_command(&d, &values) {
            Ok(()) => {
                self.track_command(&d.cmd, &d.path, d.channel);
                self.compose.command_auto = Default::default();
                self.compose.focus_composer = true;
            }
            Err(e) => {
                self.toast(e, true);
                self.compose.command = Some(d);
            }
        }
    }

    /// The bar above the message box while a command is filled in: the
    /// option the caret is in and what it's for (or the command and its
    /// description), what's wrong with it, and × to cancel.
    pub(super) fn command_bar(&mut self, ui: &mut Ui, ch: Id) {
        self.compose.command_bar_rect = None;
        let Some(d) = self.compose.command.as_ref().filter(|d| d.channel == ch) else { return };
        let t = self.theme.clone();
        let defs = Self::command_defs(d);
        let focused = d.at.and_then(|i| d.options.get(i));
        let (title, detail, error) = match focused.and_then(|o| defs.iter().find(|def| name(def) == o.name).map(|def| (o, def))) {
            Some((o, def)) => (o.name.clone(), def["description"].as_str().unwrap_or("").to_string(), o.error.clone()),
            None => (command_label(&d.cmd, &d.path), d.cmd["description"].as_str().unwrap_or("").to_string(), None),
        };
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        let p = ui.painter().clone();
        p.rect_filled(bar, egui::Rounding { nw: 8.0, ne: 8.0, sw: 0.0, se: 0.0 }, super::box_bar(&t, t.bg_floating));
        p.hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
        let close = Rect::from_min_size(pos2(bar.right() - 40.0, bar.top() + 2.0), vec2(40.0, 32.0));
        let x = ui.interact(close, egui::Id::new(("cmd_close", ch.0)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        p.text(close.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(16.0), if x.hovered() { t.interactive_hover } else { t.header_secondary });
        let clip = p.with_clip_rect(Rect::from_min_max(bar.min, pos2(close.left(), bar.bottom())));
        let mid = bar.center().y;
        let name_r = clip.text(pos2(bar.left() + 16.0, mid), Align2::LEFT_CENTER, &title, bold_font(16.0), t.header_primary);
        let (text, color) = match &error {
            Some(e) => (e.as_str(), ERROR_RED),
            None => (detail.as_str(), t.header_secondary),
        };
        clip.text(pos2(name_r.right() + 8.0, mid + 1.0), Align2::LEFT_CENTER, text, medium(14.0), color);
        self.compose.command_bar_rect = Some(bar);
        if x.on_hover_text(crate::i18n::tr("Cancel")).clicked() {
            self.compose.command = None;
            self.compose.command_pick = Default::default();
            self.compose.command_auto = Default::default();
            self.compose.focus_composer = true;
        }
    }

    /// The message box's row while a command is filled in: the app's icon,
    /// the command's name, a pill per option and room after them to add more,
    /// then the emoji button (and Send, when it's shown). Keys work as in
    /// Discord: Tab picks a suggestion or moves on, Backspace in an empty pill
    /// removes it, Enter sends.
    pub(super) fn command_composer(&mut self, ui: &mut Ui, ch: Id) -> Option<CommandRow> {
        let mut d = self.compose.command.take().filter(|d| d.channel == ch)?;
        let t = self.theme.clone();
        let defs = Self::command_defs(&d);
        let mut pick = std::mem::take(&mut self.compose.command_pick);

        // Where the caret is, and the keys it gets before the fields read them.
        if let Some(target) = d.focus.take() {
            match target {
                Some(i) if i < d.options.len() => caret_to_end(ui, pill_id(ch, &d.options[i].name), &d.options[i].text),
                _ => caret_to_end(ui, tail_id(ch), &d.tail),
            }
        }
        let focused = ui.memory(|m| m.focused());
        let was_at = d.at;
        // (egui forgets where a press began on the frame it ends.)
        let on_list = pick.list.is_some_and(|r| {
            ui.input(|i| {
                let p = &i.pointer;
                (p.any_down() && p.press_origin().is_some_and(|o| r.contains(o))) || (p.any_released() && p.interact_pos().is_some_and(|o| r.contains(o)))
            })
        });
        // (A click there that picks nothing, such as a GIF row's buttons, leaves
        // the caret where it was.)
        if on_list && focused.is_none() && ui.input(|i| i.pointer.any_released()) {
            let caret = d.at.and_then(|i| d.options.get(i)).map_or(tail_id(ch), |o| pill_id(ch, &o.name));
            ui.memory_mut(|m| m.request_focus(caret));
        }
        let in_row = on_list || focused.is_some_and(|f| f == tail_id(ch) || d.options.iter().any(|o| pill_id(ch, &o.name) == f));
        if !(on_list && focused.is_none()) {
            d.at = d.options.iter().position(|o| Some(pill_id(ch, &o.name)) == focused);
        }
        if was_at != d.at {
            if let Some(i) = was_at {
                // Checked as the caret leaves it.
                self.compose.command = Some(d);
                self.check_pill(ch, i);
                d = self.compose.command.take()?;
            }
            d.error = None;
        }
        let mut send = false;
        let mut back_to_text = false;
        if let Some(i) = d.at.filter(|&i| is_file_option(&defs, &d.options[i])) {
            if ui.input(crate::clipboard::pasted) {
                if let Some(pick) = crate::clipboard::read_attachments().and_then(clip_pick) {
                    ui.input_mut(|input| input.events.retain(|e| !matches!(e, egui::Event::Paste(_))));
                    put_file(&mut d, i, pick);
                }
            }
        }
        if in_row {
            let list_open = pick.rows > 0;
            let (tab, back_tab, enter, esc, up, down, backspace, left, right) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::Tab),
                    i.consume_key(Modifiers::SHIFT, Key::Tab),
                    !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter),
                    i.consume_key(Modifiers::NONE, Key::Escape),
                    list_open && i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    list_open && i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.key_pressed(Key::Backspace) && i.modifiers.is_none(),
                    i.key_pressed(Key::ArrowLeft) && i.modifiers.is_none(),
                    i.key_pressed(Key::ArrowRight) && i.modifiers.is_none(),
                )
            });
            if up {
                pick.nav -= 1;
                pick.follow = true;
            }
            if down {
                pick.nav += 1;
                pick.follow = true;
            }
            if list_open && esc {
                pick.closed = Some(pick.text.clone());
            }
            if list_open && (tab || enter) {
                // Discord: Tab first highlights a row when none is, then picks.
                if pick.sel.is_none() && tab {
                    pick.sel = Some(0);
                    pick.follow = true;
                } else if pick.sel.is_some() {
                    pick.pick = true;
                    pick.insert = tab;
                } else {
                    send = enter;
                }
            } else if tab || back_tab {
                // On to the next pill (or after them), or back.
                let n = d.options.len();
                let next = match (d.at, back_tab) {
                    (Some(i), false) if i + 1 < n => Some(i + 1),
                    (Some(_), false) => None,
                    (Some(i), true) => Some(i.saturating_sub(1)),
                    (None, true) if n > 0 => Some(n - 1),
                    (None, _) => None,
                };
                d.focus = Some(next);
            } else if enter {
                // Enter in an empty file option picks the file; elsewhere it sends.
                let file = d.at.filter(|&i| d.options[i].pick.is_none()).and_then(|i| defs.iter().find(|def| name(def) == d.options[i].name)).is_some_and(|def| kind(def) == ATTACHMENT);
                match (file, d.at) {
                    (true, Some(i)) => {
                        if let Some(p) = choose_file() {
                            d.options[i].pick = Some(p);
                            d.options[i].error = None;
                        }
                    }
                    _ => send = true,
                }
            }
            // Backspace and the arrows at a pill's edge.
            let here = match d.at {
                Some(i) => pill_id(ch, &d.options[i].name),
                None => tail_id(ch),
            };
            let at_start = caret(ui, here) == Some(0);
            let len = d.at.map_or(d.tail.chars().count(), |i| d.options[i].text.chars().count());
            let at_end = caret(ui, here) == Some(len);
            if backspace && at_start {
                ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace));
                match d.at {
                    // A pick goes first, then the (empty) pill itself.
                    Some(i) if d.options[i].pick.is_some() && d.options[i].text.is_empty() => d.options[i].pick = None,
                    Some(i) if d.options[i].text.is_empty() => {
                        d.options.remove(i);
                        // The caret is after the pills now: the list below must
                        // not look for the pill that was at `i` (with the last
                        // pill gone that was past the end, and RustCord crashed).
                        d.at = None;
                        d.focus = Some(None);
                    }
                    Some(i) if i > 0 => d.focus = Some(Some(i - 1)),
                    Some(_) => {}
                    // At the start of the text after the pills: into the last
                    // pill, taking its last character (or its pick).
                    None => match d.options.last_mut() {
                        Some(last) => {
                            if last.text.pop().is_none() {
                                last.pick = None;
                            }
                            last.error = None;
                            d.focus = Some(Some(d.options.len() - 1));
                        }
                        // No pills left: the command goes back to being text.
                        None => back_to_text = true,
                    },
                }
            } else if left && at_start {
                if let Some(prev) = d.at.map_or(d.options.len().checked_sub(1), |i| i.checked_sub(1)) {
                    ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowLeft));
                    d.focus = Some(Some(prev));
                }
            } else if right && at_end {
                if let Some(i) = d.at {
                    ui.input_mut(|inp| inp.consume_key(Modifiers::NONE, Key::ArrowRight));
                    d.focus = Some((i + 1 < d.options.len()).then_some(i + 1));
                }
            }
        }

        ui.spacing_mut().item_spacing.x = 0.0;
        // The app's icon where "+" was; its name on hover.
        ui.add_space(11.0);
        let (slot, icon_resp) = ui.allocate_exact_size(vec2(32.0, 56.0), Sense::hover());
        icon_resp.on_hover_text(&d.app_name);
        let ic = Rect::from_center_size(slot.center(), vec2(24.0, 24.0));
        match &d.app_icon {
            Some(url) => {
                egui::Image::new(url.as_str()).rounding(12.0).paint_at(ui, ic);
            }
            None => {
                ui.painter().rect_filled(ic.shrink(1.0), 5.0, t.interactive_normal);
                ui.painter().text(ic.center(), Align2::CENTER_CENTER, "/", bold_font(13.0), t.bg_secondary);
            }
        }
        ui.add_space(12.0);
        // The row: 15 px above and below a 26 px line of pills, which wrap
        // 6 px apart, in the room the buttons after it leave.
        let buttons = 1.0 + if self.prefs.send_button { 1.0 } else { 0.0 };
        let width = (ui.available_width() - (buttons * 40.0 + 12.0)).max(60.0);
        let mut tail_resp: Option<egui::Response> = None;
        let area = ui
            .allocate_ui_with_layout(vec2(width, 56.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(width);
                ui.add_space(15.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 6.0);
                    ui.set_row_height(26.0);
                    let label = command_label(&d.cmd, &d.path);
                    ui.add(egui::Label::new(egui::RichText::new(label).font(bold_font(16.0)).color(t.text_normal)).selectable(false));
                    let (picked_fg, picked_bg) = super::chat::pill_colors(&t, 0);
                    for opt in d.options.iter_mut() {
                        let id = pill_id(ch, &opt.name);
                        let is_file = defs.iter().any(|def| name(def) == opt.name && kind(def) == ATTACHMENT);
                        let key = ui.painter().layout_no_wrap(opt.name.clone(), FontId::proportional(16.0), t.text_normal);
                        let chip = opt.pick.as_ref().map(|p| {
                            let color = match p.kind {
                                PickKind::File | PickKind::Bytes(_) => t.accent,
                                PickKind::Mention => picked_fg,
                                PickKind::Choice => t.text_normal,
                            };
                            ui.painter().layout_no_wrap(p.label.clone(), FontId::proportional(16.0), color)
                        });
                        let typed = ui.painter().layout_no_wrap(opt.text.clone(), FontId::proportional(16.0), t.text_normal);
                        let chip_w = chip.as_ref().map_or(0.0, |g| g.size().x + 6.0);
                        let text_w = typed.size().x.max(4.0) + 2.0;
                        let max = (width - 30.0).max(80.0);
                        let w = (key.size().x + 16.0 + 16.0 + chip_w + text_w + 2.0).min(max);
                        let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
                        let selected = ui.memory(|m| m.has_focus(id));
                        let border = if opt.error.is_some() {
                            ERROR_RED
                        } else if selected {
                            highlight()
                        } else {
                            t.bg_tertiary
                        };
                        let p = ui.painter();
                        p.rect_filled(r, 4.0, t.bg_selected);
                        let key_r = Rect::from_min_size(r.min + vec2(1.0, 1.0), vec2(key.size().x + 16.0, 24.0));
                        p.rect_filled(key_r, egui::Rounding { nw: 4.0, sw: 4.0, ne: 0.0, se: 0.0 }, t.surface_high);
                        p.galley(pos2(key_r.left() + 8.0, key_r.center().y - key.size().y / 2.0), key, t.text_normal);
                        p.rect_stroke(r.shrink(0.5), 4.0, Stroke::new(1.0_f32, border));
                        let mut x = key_r.right() + 8.0;
                        if let Some(g) = chip {
                            let cr = Rect::from_min_size(pos2(x - 2.0, r.center().y - g.size().y / 2.0), vec2(g.size().x + 4.0, g.size().y));
                            if opt.pick.as_ref().is_some_and(|p| p.kind == PickKind::Mention) {
                                p.rect_filled(cr, 3.0, picked_bg);
                            }
                            p.galley(pos2(x, cr.top()), g, t.text_normal);
                            x += chip_w;
                        }
                        let field = Rect::from_min_max(pos2(x, r.top() + 2.0), pos2(r.right() - 8.0, r.bottom() - 2.0));
                        let before = opt.text.clone();
                        let out = ui.put(
                            field,
                            TextEdit::singleline(&mut opt.text)
                                .id(id)
                                .frame(false)
                                .margin(vec2(0.0, 0.0))
                                .font(FontId::proportional(16.0))
                                .text_color(t.text_normal)
                                .char_limit(MAX_VALUE)
                                .desired_width(field.width()),
                        );
                        if out.has_focus() {
                            keep_keys(ui, id);
                        }
                        // Typing over a pick replaces it.
                        if opt.text != before {
                            opt.pick = None;
                            opt.error = None;
                        }
                        if resp.clicked() {
                            ui.memory_mut(|m| m.request_focus(id));
                        }
                        // A file is only ever picked: a click opens the file dialog.
                        if is_file {
                            opt.text.clear();
                            if resp.clicked() || out.clicked() {
                                if let Some(p) = choose_file() {
                                    opt.pick = Some(p);
                                    opt.error = None;
                                }
                            }
                        }
                    }
                    // The text after the pills, and Discord's "+2 more" after it:
                    // on the pills' row while the hint fits beside them. (In a
                    // wrapping row egui's available_width() is a whole row, which
                    // always put this on a second row and doubled the box.)
                    let hint = if d.tail.is_empty() { trailing_hint(&defs, &d.options) } else { None };
                    let need = hint.as_ref().map_or(40.0, |h| ui.painter().layout_no_wrap(h.clone(), FontId::proportional(16.0), t.text_muted).size().x + 16.0);
                    let left = ui.available_size_before_wrap().x;
                    let room = if left >= need { left } else { ui.available_width() }.max(40.0);
                    let out = ui.add(
                        TextEdit::singleline(&mut d.tail)
                            .id(tail_id(ch))
                            .frame(false)
                            .margin(vec2(4.0, 2.0))
                            .font(FontId::proportional(16.0))
                            .text_color(t.text_normal)
                            .char_limit(MAX_TAIL)
                            .desired_width(room - 8.0),
                    );
                    if out.has_focus() {
                        keep_keys(ui, tail_id(ch));
                    }
                    if let Some(hint) = hint {
                        ui.painter().text(pos2(out.rect.left() + 6.0, out.rect.center().y), Align2::LEFT_CENTER, hint, FontId::proportional(16.0), t.text_muted);
                    }
                    tail_resp = Some(out);
                });
                ui.add_space(15.0);
            })
            .response;
        // "name:" after the pills adds that option.
        if let Some(def) = named_option(&defs, &d.options, &d.tail) {
            d.options.push(CommandOption { name: name(def).to_string(), ..Default::default() });
            d.tail.clear();
            d.focus = Some(Some(d.options.len() - 1));
        }

        // The emoji button (Discord keeps only that one) and Send.
        ui.add_space(8.0);
        let (er, eb) = ui.allocate_exact_size(vec2(32.0, 56.0), Sense::click());
        let eb = eb.on_hover_cursor(egui::CursorIcon::PointingHand);
        let open = self.expression_open(ch, crate::features::ExpressionTab::Emoji);
        let c = if eb.hovered() || open { t.interactive_hover } else { t.interactive_normal };
        ui.painter().text(er.center(), Align2::CENTER_CENTER, icon::EMOJI, icon_font(20.0), c);
        let emoji_at = eb.on_hover_text(crate::i18n::tr("Select emoji")).clicked().then(|| er.right_top());
        if self.prefs.send_button {
            ui.add_space(8.0);
            let (r, b) = ui.allocate_exact_size(vec2(32.0, 56.0), Sense::click());
            let sq = Rect::from_center_size(r.center(), vec2(32.0, 32.0));
            ui.painter().rect_filled(sq, 8.0, if b.hovered() { t.accent_hover() } else { t.accent });
            let c = r.center();
            let plane = [c + vec2(-7.0, -7.0), c + vec2(8.0, 0.0), c + vec2(-7.0, 7.0), c + vec2(-4.0, 0.0)];
            ui.painter().add(egui::Shape::convex_polygon(vec![plane[0], plane[1], plane[3]], Color32::WHITE, Stroke::NONE));
            ui.painter().add(egui::Shape::convex_polygon(vec![plane[3], plane[1], plane[2]], Color32::WHITE, Stroke::NONE));
            send |= b.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(crate::i18n::tr("Send Message")).clicked();
        }
        ui.add_space(12.0);

        // The list above the bar.
        pick.list = None;
        if in_row && !back_to_text {
            self.command_suggestions(ui, ch, &mut d, &defs, &mut pick);
        } else {
            pick.rows = 0;
        }
        let edit = tail_resp.unwrap_or(area);
        // A GIF or sticker found by the command goes out (and it's over).
        if let Some(done) = pick.done.take().filter(|done| self.command_media_may_go(ch, done)) {
            let text = self.command_media_done(&d, done);
            return Some(CommandRow { edit, emoji_at: None, emoji_button: er, send: false, text });
        }
        self.compose.command_pick = pick;
        if back_to_text {
            // Discord: the command becomes "/name" again, its list open.
            let text = command_label(&d.cmd, &d.path);
            caret_to_end(ui, egui::Id::new(("composer", ch.0)), &text);
            self.compose.apps_dismissed = None;
            self.compose.focus_composer = true;
            self.compose.command_pick = Default::default();
            return Some(CommandRow { edit, emoji_at, emoji_button: er, send: false, text: Some(text) });
        }
        self.compose.command = Some(d);
        Some(CommandRow { edit, emoji_at, emoji_button: er, send, text: None })
    }

    /// What the option the caret is in can be, or the options still to add,
    /// in Discord's list above the bar. A pick fills the pill (or adds one).
    fn command_suggestions(&mut self, ui: &mut Ui, ch: Id, d: &mut CommandDraft, defs: &[Value], pick: &mut crate::features::CommandPick) {
        // (A pill the keys removed this frame isn't one to suggest for.)
        if d.at.is_some_and(|i| i >= d.options.len()) {
            d.at = None;
        }
        // An empty file option (or files dragged over the window while one
        // waits): Discord's upload box instead of a list.
        let dragging = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let file_at = d.at.filter(|&i| d.options[i].pick.is_none() && is_file_option(defs, &d.options[i])).or_else(|| file_target(d, defs).filter(|_| dragging));
        if let Some(i) = file_at {
            pick.rows = 0;
            pick.pick = false;
            let (clicked, rect) = self.command_upload_box(ui, dragging);
            pick.list = rect;
            if clicked {
                if let Some(p) = choose_file() {
                    d.options[i].pick = Some(p);
                    d.options[i].error = None;
                    d.focus = Some((i + 1 < d.options.len()).then_some(i + 1));
                }
            }
            return;
        }
        let (field, text) = match d.at {
            Some(i) => (d.options[i].name.clone(), d.options[i].text.clone()),
            None => (String::new(), d.tail.clone()),
        };
        // A new place or new text: the list starts again (and shows again
        // after Escape closed it).
        if pick.field != field || pick.text != text {
            *pick = crate::features::CommandPick { field: field.clone(), text: text.clone(), follow: true, ..Default::default() };
        }
        let closed = pick.closed.as_deref() == Some(text.as_str());
        if let Some((super::command_media::Media::Gif, query)) = super::command_media::asked(d).filter(|_| !closed) {
            self.command_gifs(ui, query, pick);
            return;
        }
        // A plain text option: "@name" or "#name" being typed at the caret
        // offers members, roles and channels, as the message box does.
        let free = if closed {
            None
        } else {
            d.at.and_then(|i| {
                let opt = &d.options[i];
                let def = defs.iter().find(|def| name(def) == opt.name)?;
                if !is_free_text(def) || opt.pick.is_some() {
                    return None;
                }
                let caret = caret(ui, pill_id(ch, &opt.name))?;
                super::mentions::query_at(&opt.text, caret).filter(|(sigil, _, _)| matches!(sigil, '@' | '#'))
            })
        };
        let sections = if closed {
            Vec::new()
        } else {
            self.command_sections(ch, d, defs, free.as_ref().map(|(sigil, _, query)| (*sigil, query.as_str())))
        };
        let rows: usize = sections.iter().map(|s| s.rows.len()).sum();
        // (Keys go to the list only while something in it can be picked:
        // under a message or the grey rows, Enter runs the command.)
        pick.rows = sections.iter().flat_map(|s| &s.rows).filter(|r| r.selectable()).count();
        if rows == 0 {
            pick.pick = false;
            return;
        }
        // Members, roles, channels, choices and stickers start with the first
        // row highlighted; the options to add with none (as in Discord).
        if pick.sel.is_none() && (d.at.is_some() || matches!(sections[0].rows.first(), Some(Row::Sticker(_)))) {
            pick.sel = Some(0);
        }
        if let Some(s) = pick.sel {
            pick.sel = Some((s as i64 + pick.nav as i64).rem_euclid(rows as i64) as usize);
        } else if pick.nav != 0 {
            pick.sel = Some(if pick.nav > 0 { 0 } else { rows - 1 });
        }
        pick.nav = 0;
        let mut chosen = std::mem::take(&mut pick.pick).then_some(pick.sel).flatten();

        let t = self.theme.clone();
        let Some((_, composer)) = self.compose.composer_rect else { return };
        let bar = self.compose.command_bar_rect.unwrap_or(composer);
        const TITLE: f32 = 42.7;
        let title_h = |s: &Section| if s.title.is_empty() { 0.0 } else { TITLE };
        let height: f32 = sections.iter().map(|s| title_h(s) + s.rows.iter().map(Row::height).sum::<f32>()).sum::<f32>() + 8.0 + 17.0 * (sections.len() as f32 - 1.0);
        let view = height.min(490.0_f32.min(ui.ctx().screen_rect().height() - 120.0 - composer.height() - bar.height())).max(36.0);
        let rect = Rect::from_min_max(pos2(composer.left() + 8.0, bar.top() - 8.0 - view), pos2(composer.right() - 16.0, bar.top() - 8.0));
        pick.list = Some(rect);
        let follow = std::mem::take(&mut pick.follow);
        let sel = pick.sel;
        let mut hovered = None;
        egui::Area::new(egui::Id::new("command_list")).order(Order::Foreground).fixed_pos(rect.min).show(ui.ctx(), |ui| {
            ui.expand_to_include_rect(rect);
            list_card(ui.painter(), rect, &t);
            ui.interact(rect, egui::Id::new("command_list_bg"), Sense::click());
            let mut lui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            lui.set_clip_rect(rect.shrink(1.0));
            crate::ui::scroll::vertical().id_salt("command_list_scroll").max_height(rect.height()).auto_shrink([false, false]).show(&mut lui, |ui| {
                let area = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover()).0;
                let p = ui.painter().clone();
                let small = FontId::proportional(12.0);
                let mut y = area.top();
                let mut n = 0;
                for (si, section) in sections.iter().enumerate() {
                    if si > 0 {
                        p.hline(area.left()..=area.right(), (y + 8.0).round() + 0.5, Stroke::new(1.0_f32, t.border_subtle));
                        y += 17.0;
                    }
                    if !section.title.is_empty() {
                        p.with_clip_rect(area).text(pos2(area.left() + 8.0, y + 21.3), Align2::LEFT_CENTER, &section.title, medium(14.0), t.header_secondary);
                        y += TITLE;
                    }
                    for row in &section.rows {
                        let h = row.height();
                        let r = Rect::from_min_size(pos2(area.left() + 8.0, y), vec2(area.width() - 16.0, h));
                        y += h;
                        match row {
                            // Discord's placeholder: a pill of --background-base-low,
                            // 8 px further left than a row's text.
                            Row::Loading(w) => {
                                p.rect_filled(Rect::from_min_size(pos2(r.left(), r.top() + 16.0), vec2(*w, 16.0)), 8.0, t.bg_secondary_alt);
                                n += 1;
                                continue;
                            }
                            // Its --primary-400, in the middle of the box.
                            Row::Message(text) => {
                                let c = if t.light { Color32::from_rgb(153, 170, 181) } else { Color32::from_rgb(132, 133, 141) };
                                p.with_clip_rect(r).text(r.center(), Align2::CENTER_CENTER, text, medium(14.0), c);
                                n += 1;
                                continue;
                            }
                            _ => {}
                        }
                        let resp = ui.interact(r, egui::Id::new(("command_row", n)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            hovered = Some(n);
                        }
                        if sel == Some(n) {
                            p.rect_filled(r, 3.0, t.bg_hover);
                            if follow {
                                ui.scroll_to_rect(r, None);
                            }
                        } else if resp.hovered() {
                            p.rect_filled(r, 3.0, t.bg_message_hover);
                        }
                        let rp = p.with_clip_rect(r);
                        let mid = r.center().y;
                        let (x, title, color, detail) = match row {
                            Row::Member { name, tag, avatar, .. } => {
                                let av = Rect::from_min_size(pos2(r.left() + 8.0, mid - 12.0), vec2(24.0, 24.0));
                                super::paint_avatar(ui, av, avatar.clone(), name);
                                (av.right() + 8.0, name.clone(), t.header_primary, tag.clone())
                            }
                            Row::Role { name, color, .. } => {
                                let c = if *color == 0 { t.header_primary } else { Color32::from_rgb((*color >> 16) as u8, (*color >> 8) as u8, *color as u8) };
                                (r.left() + 8.0, format!("@{name}"), c, String::new())
                            }
                            Row::Channel { name, kind, .. } => {
                                let ic = Rect::from_min_size(pos2(r.left() + 8.0, mid - 8.0), vec2(16.0, 16.0));
                                super::paint_icon(&rp, ic, super::channel_icon(*kind), t.header_secondary);
                                (ic.right() + 8.0, name.clone(), t.header_primary, String::new())
                            }
                            Row::Choice { name, .. } => (r.left() + 8.0, name.clone(), t.header_primary, String::new()),
                            Row::Sticker(s) => {
                                super::expression::paint_sticker_hit(ui, &p, &t, r, s, sel == Some(n));
                                if resp.clicked() {
                                    chosen = Some(n);
                                }
                                n += 1;
                                continue;
                            }
                            Row::Option { name, description } => (r.left() + 8.0, name.clone(), t.header_primary, description.clone()),
                            // (Drawn above.)
                            Row::Message(_) | Row::Loading(_) => continue,
                        };
                        let name_r = rp.text(pos2(x, mid), Align2::LEFT_CENTER, title, FontId::proportional(16.0), color);
                        let detail_clip = Rect::from_min_max(pos2(name_r.right() + 16.0, r.top()), r.max);
                        p.with_clip_rect(detail_clip).text(pos2(r.right() - 8.0, mid), Align2::RIGHT_CENTER, detail, small.clone(), t.header_secondary);
                        if resp.clicked() {
                            chosen = Some(n);
                        }
                        n += 1;
                    }
                }
            });
        });
        if hovered.is_some() {
            pick.sel = hovered;
        }
        let Some(row) = chosen.and_then(|c| sections.iter().flat_map(|s| &s.rows).nth(c)) else { return };
        match (row, d.at) {
            (Row::Message(_) | Row::Loading(_), _) => return,
            (Row::Sticker(s), _) => {
                pick.done = Some(super::command_media::MediaPick::Sticker(s.id));
                return;
            }
            (Row::Option { name, .. }, _) => {
                d.options.push(CommandOption { name: name.clone(), ..Default::default() });
                d.tail.clear();
                d.focus = Some(Some(d.options.len() - 1));
            }
            (row, Some(i)) => {
                let Some(picked) = row.pick() else { return };
                if let Some((_, start, query)) = free.as_ref() {
                    // A plain text option: put "@name" / "#name" in its text,
                    // in place of what was typed after the sigil. (It goes
                    // out as a mention: see `submit_command`.)
                    let (label, mention) = match &row {
                        Row::Member { id, .. } => (self.picked_person(*id, ch).unwrap_or_default(), format!("<@{id}>")),
                        // (The role everyone has is named "@everyone" itself.)
                        Row::Role { name, .. } if name == "@everyone" => (name.clone(), name.clone()),
                        Row::Role { id, .. } => (picked.label.clone(), format!("<@&{id}>")),
                        Row::Channel { id, .. } => (picked.label.clone(), format!("<#{id}>")),
                        _ => return,
                    };
                    let opt = &mut d.options[i];
                    let label = name_picked(&mut opt.named, &label, mention);
                    let (text, new_caret) = replace_free_query(&opt.text, *start, query, &label);
                    opt.text = text;
                    opt.pick = None;
                    opt.error = None;
                    let id = pill_id(ch, &opt.name);
                    let mut st = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(new_caret))));
                    st.store(ui.ctx(), id);
                    ui.memory_mut(|m| m.request_focus(id));
                } else {
                    let opt = &mut d.options[i];
                    opt.pick = Some(picked);
                    opt.text.clear();
                    opt.error = None;
                    // On to the next pill, or after them.
                    d.focus = Some((i + 1 < d.options.len()).then_some(i + 1));
                }
            }
            _ => {}
        }
        *pick = Default::default();
    }

    /// The list's groups for where the caret is. `free` is the "@name" or
    /// "#name" being typed in a plain text option, if any.
    fn command_sections(&mut self, ch: Id, d: &CommandDraft, defs: &[Value], free: Option<(char, &str)>) -> Vec<Section> {
        if let Some((super::command_media::Media::Sticker, query)) = super::command_media::asked(d) {
            let rows: Vec<Row> = self.command_stickers(ch, query).into_iter().map(Row::Sticker).collect();
            let title = crate::i18n::trf("Stickers matching {query}", &[("query", &query)]);
            return if rows.is_empty() { Vec::new() } else { vec![Section { title, rows }] };
        }
        let Some(i) = d.at else {
            let (req, other) = options_to_add(defs, &d.options, &d.tail);
            let rows = |list: Vec<&Value>| -> Vec<Row> { list.into_iter().map(|def| Row::Option { name: name(def).to_string(), description: def["description"].as_str().unwrap_or("").to_string() }).collect() };
            let q = d.tail.trim();
            let titled = |plain: &str, matching: &str| if q.is_empty() { crate::i18n::tr(plain).to_string() } else { crate::i18n::trf(matching, &[("prefix", &q)]) };
            return match req.is_empty() {
                true => vec![Section { title: titled("Options", "Options matching {prefix}"), rows: rows(other) }],
                false => vec![
                    Section { title: titled("Required options", "Required options matching {prefix}"), rows: rows(req) },
                    Section { title: crate::i18n::tr("Other options").to_string(), rows: rows(other) },
                ],
            }
            .into_iter()
            .filter(|s| !s.rows.is_empty())
            .collect();
        };
        let opt = &d.options[i];
        let Some(def) = defs.iter().find(|def| name(def) == opt.name) else { return Vec::new() };
        let has_choices = def["choices"].as_array().is_some_and(|a| !a.is_empty());
        if def["autocomplete"].as_bool() == Some(true) && !has_choices {
            return self.autocomplete_sections(ch, d, defs, i);
        }
        let q = opt.text.trim().trim_start_matches(['@', '#', '&']).to_lowercase();
        let k = kind(def);
        // Choices, and true / false: scored as Discord scores them, the best
        // first (ties keep the app's order).
        let all: Vec<(String, Value)> = match def["choices"].as_array() {
            Some(list) if !list.is_empty() => list.iter().filter_map(|c| Some((c["name"].as_str()?.to_string(), c["value"].clone()))).collect(),
            _ if k == BOOLEAN => [("True", true), ("False", false)].into_iter().map(|(n, v)| (crate::i18n::tr(n).to_string(), json!(v))).collect(),
            _ => Vec::new(),
        };
        if has_choices || k == BOOLEAN {
            let mut scored: Vec<(u8, Row)> = all.into_iter().filter_map(|(name, value)| Some((choice_score(&name, &q)?, Row::Choice { value, name }))).collect();
            scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            let rows: Vec<Row> = scored.into_iter().map(|(_, r)| r).collect();
            return if rows.is_empty() { Vec::new() } else { vec![Section { title: options_title(&opt.text), rows }] };
        }
        let guild = self.store.channels.get(&ch).and_then(|c| c.guild_id);
        // A plain text option with no choices or app autocomplete: what's
        // typed after "@" (members and roles) or "#" (channels) is offered.
        if k == STRING {
            let Some((sigil, query)) = free else { return Vec::new() };
            let q = query.to_lowercase();
            if sigil == '#' {
                let channels = self.command_channels(ch);
                let mut list: Vec<&(Id, String, u8)> = channels.iter().filter(|c| rank(&c.1, &q).is_some()).collect();
                list.sort_by_key(|c| (rank(&c.1, &q), c.1.to_lowercase()));
                let rows: Vec<Row> = list.into_iter().take(MAX_ROWS).map(|c| Row::Channel { id: c.0, name: c.1.clone(), kind: c.2 }).collect();
                return if rows.is_empty() { Vec::new() } else { vec![Section { title: crate::i18n::tr("Channels").to_string(), rows }] };
            }
            let mut out = Vec::new();
            if sigil == '@' {
                // Members RustCord hasn't met yet: asked for as the typed
                // user / mentionable options ask.
                if let Some(g) = guild.filter(|_| !q.is_empty()) {
                    let key = (g, q.clone());
                    if self.compose.mention_searched.as_ref() != Some(&key) {
                        self.backend.send(crate::backend::Command::SearchMembers { guild: g, query: q.clone(), limit: 10 });
                        self.compose.mention_searched = Some(key);
                    }
                }
                let mut members: Vec<(u8, Row)> = self
                    .mention_pool(ch)
                    .into_iter()
                    .filter_map(|(u, nick)| {
                        let names = [u.username.as_str(), u.global_name.as_deref().unwrap_or(""), nick.as_deref().unwrap_or("")];
                        let r = names.iter().filter(|n| !n.is_empty()).filter_map(|n| rank(n, &q)).min()?;
                        let shown = nick.as_deref().filter(|n| !n.is_empty()).map_or_else(|| crate::streamer::name(&u).into_owned(), str::to_string);
                        Some((r, Row::Member { id: u.id, tag: crate::streamer::tag(&u, crate::streamer::Identifiable::Auto), avatar: u.avatar_url(64), name: shown }))
                    })
                    .collect();
                members.sort_by_key(|(r, _)| *r);
                let rows: Vec<Row> = members.into_iter().map(|(_, r)| r).take(MAX_ROWS).collect();
                if !rows.is_empty() {
                    let title = if q.is_empty() { crate::i18n::tr("Members").to_string() } else { crate::i18n::trf("Members matching @{query}", &[("query", &q)]) };
                    out.push(Section { title, rows });
                }
                let rows: Vec<Row> = guild
                    .and_then(|g| self.store.guilds.get(&g))
                    .map(|g| {
                        let mut roles: Vec<&discord::model::Role> = g.guild.roles.iter().filter(|r| rank(&r.name, &q).is_some()).collect();
                        roles.sort_by_key(|r| (rank(&r.name, &q), std::cmp::Reverse(r.position)));
                        roles.into_iter().take(MAX_ROWS).map(|r| Row::Role { id: r.id, name: r.name.clone(), color: r.color }).collect()
                    })
                    .unwrap_or_default();
                if !rows.is_empty() {
                    out.push(Section { title: crate::i18n::tr("Roles").to_string(), rows });
                }
            }
            return out;
        }
        let mut out = Vec::new();
        if matches!(k, USER | MENTIONABLE) {
            // Members RustCord hasn't met yet: asked for as Discord's list asks.
            if let Some(g) = guild.filter(|_| !q.is_empty()) {
                let key = (g, q.clone());
                if self.compose.mention_searched.as_ref() != Some(&key) {
                    self.backend.send(crate::backend::Command::SearchMembers { guild: g, query: q.clone(), limit: 10 });
                    self.compose.mention_searched = Some(key);
                }
            }
            let mut members: Vec<(u8, Row)> = self
                .mention_pool(ch)
                .into_iter()
                .filter_map(|(u, nick)| {
                    let names = [u.username.as_str(), u.global_name.as_deref().unwrap_or(""), nick.as_deref().unwrap_or("")];
                    let r = names.iter().filter(|n| !n.is_empty()).filter_map(|n| rank(n, &q)).min()?;
                    let shown = nick.as_deref().filter(|n| !n.is_empty()).map_or_else(|| crate::streamer::name(&u).into_owned(), str::to_string);
                    Some((r, Row::Member { id: u.id, tag: crate::streamer::tag(&u, crate::streamer::Identifiable::Auto), avatar: u.avatar_url(64), name: shown }))
                })
                .collect();
            members.sort_by_key(|(r, _)| *r);
            let rows: Vec<Row> = members.into_iter().map(|(_, r)| r).take(MAX_ROWS).collect();
            if !rows.is_empty() {
                let title = if q.is_empty() { crate::i18n::tr("Members").to_string() } else { crate::i18n::trf("Members matching @{query}", &[("query", &q)]) };
                out.push(Section { title, rows });
            }
        }
        if matches!(k, ROLE | MENTIONABLE) {
            let rows: Vec<Row> = guild
                .and_then(|g| self.store.guilds.get(&g))
                .map(|g| {
                    let mut roles: Vec<&discord::model::Role> = g.guild.roles.iter().filter(|r| rank(&r.name, &q).is_some()).collect();
                    roles.sort_by_key(|r| (rank(&r.name, &q), std::cmp::Reverse(r.position)));
                    roles.into_iter().take(MAX_ROWS).map(|r| Row::Role { id: r.id, name: r.name.clone(), color: r.color }).collect()
                })
                .unwrap_or_default();
            if !rows.is_empty() {
                out.push(Section { title: crate::i18n::tr("Roles").to_string(), rows });
            }
        }
        if k == CHANNEL {
            let allowed = channel_types(def);
            let channels = self.command_channels(ch);
            let mut list: Vec<&(Id, String, u8)> = channels.iter().filter(|c| (allowed.is_empty() || allowed.contains(&c.2)) && rank(&c.1, &q).is_some()).collect();
            list.sort_by_key(|c| (rank(&c.1, &q), c.1.to_lowercase()));
            let rows: Vec<Row> = list.into_iter().take(MAX_ROWS).map(|c| Row::Channel { id: c.0, name: c.1.clone(), kind: c.2 }).collect();
            if !rows.is_empty() {
                out.push(Section { title: crate::i18n::tr("Channels").to_string(), rows });
            }
        }
        out
    }

    /// An option the app suggests values for: its answer for what's typed,
    /// or Discord's five grey rows while that's on its way. Asked for as
    /// Discord asks (see [`AUTOCOMPLETE_PAUSE`]), each query once.
    fn autocomplete_sections(&mut self, ch: Id, d: &CommandDraft, defs: &[Value], at: usize) -> Vec<Section> {
        let opt = &d.options[at];
        let query = opt.text.trim().to_string();
        let command = d.cmd["id"].as_str().unwrap_or("").to_string();
        // The other options' values: answers given with different ones are
        // forgotten.
        let context: String = d
            .options
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != at)
            .map(|(_, o)| format!("{}={}\0", o.name, o.pick.as_ref().map_or_else(|| o.text.trim().to_string(), |p| value_text(&p.value))))
            .collect();
        let now = Instant::now();
        let auto = &mut self.compose.command_auto;
        if auto.command != command {
            *auto = CommandAuto { command, ..Default::default() };
        }
        let state = auto.options.entry(opt.name.clone()).or_default();
        if state.context != context {
            *state = OptionAuto { context, ..Default::default() };
        }
        if let Some((_, q, sent)) = &state.pending {
            if now.duration_since(*sent) > AUTOCOMPLETE_WAIT {
                state.failed = Some(q.clone());
                state.pending = None;
            }
        }
        // A change after a quiet spell asks at once; changes in quick
        // succession ask once, a pause after the last.
        if state.typed.as_ref().is_none_or(|(q, _)| *q != query) {
            let quiet = state.typed.as_ref().is_none_or(|(_, last)| now.duration_since(*last) >= AUTOCOMPLETE_PAUSE);
            state.due = Some(if quiet { now } else { now + AUTOCOMPLETE_PAUSE });
            state.typed = Some((query.clone(), now));
        }
        let answered = state.answers.get(&query).cloned();
        let failed = state.failed.as_deref() == Some(query.as_str());
        let needed = answered.is_none() && !failed && state.pending.as_ref().is_none_or(|p| p.1 != query);
        let ask = match state.due {
            Some(due) if now >= due => {
                state.due = None;
                needed
            }
            Some(due) => {
                self.ctx.request_repaint_after(due - now);
                false
            }
            None => false,
        };
        if let Some(found) = &answered {
            state.shown = Some(found.clone());
        }
        if ask {
            self.ask_autocomplete(ch, d, defs, at, &query);
        }
        let message = |text: &str| vec![Section { title: String::new(), rows: vec![Row::Message(crate::i18n::tr(text).to_string())] }];
        match answered {
            _ if failed => message("Loading options failed"),
            Some(list) if list.is_empty() => message("No options match your search"),
            Some(list) => vec![Section { title: options_title(&query), rows: list.into_iter().map(|(name, value)| Row::Choice { value, name }).collect() }],
            // Five bars 60 to 120 px wide (Discord's are random; these keep
            // still while the query does).
            None => {
                let seed = query.bytes().fold(0x9e37_79b9_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
                let rows = (0..5).map(|i: u32| Row::Loading(60.0 + (seed.rotate_left(i * 7) % 61) as f32)).collect();
                vec![Section { title: options_title(&query), rows }]
            }
        }
    }

    /// Asks the app what the option the caret is in could be: an
    /// autocomplete interaction with the other options' values as they stand,
    /// the way Discord's web client sends it.
    fn ask_autocomplete(&mut self, ch: Id, d: &CommandDraft, defs: &[Value], at: usize, query: &str) {
        let Some(session_id) = self.store.session_id.clone() else { return };
        let look = self.command_lookup(ch);
        let focused = d.options[at].name.as_str();
        let mut options = Vec::new();
        for def in defs {
            let n = name(def);
            if n == focused {
                options.push(json!({ "type": kind(def), "name": n, "value": query, "focused": true }));
            } else if kind(def) != ATTACHMENT {
                if let Ok(Some(value)) = check(def, d.options.iter().find(|o| o.name == n), &look) {
                    options.push(json!({ "type": kind(def), "name": n, "value": value }));
                }
            }
        }
        let nonce = Id::from_timestamp_ms(crate::app::now_ms()).0.to_string();
        let mut body = json!({
            "type": 4,
            "application_id": d.cmd["application_id"],
            "channel_id": ch.to_string(),
            "session_id": session_id,
            "data": command_data(&d.cmd, &d.path, options),
            "nonce": nonce,
        });
        if let Some(g) = self.store.channels.get(&ch).and_then(|c| c.guild_id) {
            body["guild_id"] = json!(g.to_string());
        }
        self.api("cmd:ac", reqwest::Method::POST, "/interactions", Some(body));
        if let Some(state) = self.compose.command_auto.options.get_mut(focused) {
            state.pending = Some((nonce, query.to_string(), Instant::now()));
            state.failed = None;
        }
    }

    /// `APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE`: an app's suggestions for
    /// what was typed (at most 25, as Discord shows).
    pub(crate) fn autocomplete_answered(&mut self, d: &Value) {
        let Some(nonce) = d["nonce"].as_str() else { return };
        let Some(state) = self.compose.command_auto.options.values_mut().find(|s| s.pending.as_ref().is_some_and(|p| p.0 == nonce)) else { return };
        let Some((_, query, _)) = state.pending.take() else { return };
        let choices: Vec<(String, Value)> = d["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["value"].is_number() || c["value"].as_str().is_some_and(|v| v.len() <= MAX_VALUE))
            .filter_map(|c| {
                let name = c["name_localized"].as_str().or_else(|| c["name"].as_str())?;
                Some((name.chars().take(100).collect(), c["value"].clone()))
            })
            .take(MAX_ROWS)
            .collect();
        if state.answers.len() >= AUTOCOMPLETE_KEPT {
            state.answers.clear();
        }
        state.answers.insert(query.clone(), choices.clone());
        if state.typed.as_ref().is_some_and(|(q, _)| *q == query) {
            state.shown = Some(choices);
        }
    }

    /// An autocomplete request that failed (`nonce`; None: whichever is out).
    /// True when it was one.
    pub(crate) fn autocomplete_failed(&mut self, nonce: Option<&str>) -> bool {
        let mut ours = false;
        for state in self.compose.command_auto.options.values_mut() {
            if state.pending.as_ref().is_some_and(|p| nonce.is_none_or(|n| p.0 == n)) {
                state.failed = state.pending.take().map(|p| p.1);
                ours = true;
            }
        }
        ours
    }

    /// The box above the bar while a file option waits for its file: a click
    /// opens the file dialog, a file dropped on the window fills it. True
    /// when it was clicked.
    fn command_upload_box(&self, ui: &Ui, dragging: bool) -> (bool, Option<Rect>) {
        let t = &self.theme;
        let Some((_, composer)) = self.compose.composer_rect else { return (false, None) };
        let bar = self.compose.command_bar_rect.unwrap_or(composer);
        let rect = Rect::from_min_max(pos2(composer.left() + 8.0, bar.top() - 8.0 - 120.0), pos2(composer.right() - 16.0, bar.top() - 8.0));
        let mut clicked = false;
        egui::Area::new(egui::Id::new("command_upload")).order(Order::Foreground).fixed_pos(rect.min).show(ui.ctx(), |ui| {
            ui.expand_to_include_rect(rect);
            let p = ui.painter().clone();
            p.add(egui::epaint::Shadow { offset: vec2(0.0, 12.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(61) }.as_shape(rect, 5.0));
            p.rect_filled(rect, 5.0, t.surface_high);
            p.rect_stroke(rect.expand(0.5), 5.5, Stroke::new(1.0_f32, crate::style::rgba(255, 255, 255, 20)));
            let inner = rect.shrink(8.0);
            let resp = ui.interact(inner, egui::Id::new("command_upload_box"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let lit = dragging || resp.hovered();
            if lit {
                p.rect_filled(inner, 4.0, t.bg_message_hover);
            }
            // A dashed edge, its corners left open.
            let stroke = Stroke::new(2.0_f32, if lit { t.accent } else { t.border_subtle });
            let (a, b, c, e) = (inner.left_top(), inner.right_top(), inner.right_bottom(), inner.left_bottom());
            for (from, to) in [(a + vec2(4.0, 0.0), b - vec2(4.0, 0.0)), (b + vec2(0.0, 4.0), c - vec2(0.0, 4.0)), (c - vec2(4.0, 0.0), e + vec2(4.0, 0.0)), (e - vec2(0.0, 4.0), a + vec2(0.0, 4.0))] {
                p.extend(egui::Shape::dashed_line(&[from, to], stroke, 6.0, 4.0));
            }
            let icon_r = Rect::from_center_size(inner.center() - vec2(0.0, 14.0), vec2(24.0, 24.0));
            egui::Image::from_bytes("bytes://file-up.svg", super::interactions::FILE_UP_SVG).tint(t.header_primary).paint_at(ui, icon_r);
            p.text(inner.center() + vec2(0.0, 16.0), Align2::CENTER_CENTER, crate::i18n::tr("Drag and drop or click to upload file"), FontId::proportional(16.0), t.header_primary);
            clicked = resp.clicked();
        });
        (clicked, Some(rect))
    }

    /// The file option a file dropped on the window goes to (see
    /// [`file_target`]), while a command is filled in where you are.
    pub(crate) fn command_file_target(&self) -> Option<usize> {
        let d = self.compose.command.as_ref().filter(|d| Some(d.channel) == self.current_channel || Some(d.channel) == self.split_thread())?;
        file_target(d, &Self::command_defs(d))
    }

    /// Files dropped on the window while a command takes one: the first goes
    /// in its file option. True when it took them.
    pub(crate) fn command_take_drop(&mut self, files: &[egui::DroppedFile]) -> bool {
        let Some(i) = self.command_file_target() else { return false };
        let Some(pick) = files.iter().find_map(|f| {
            f.path.clone().and_then(file_pick).or_else(|| Some(bytes_pick(f.name.clone(), f.bytes.clone()?)))
        }) else { return false };
        let Some(d) = self.compose.command.as_mut() else { return false };
        put_file(d, i, pick);
        true
    }

    /// The value picked for an option by typing one of the app's suggestions
    /// exactly, as Discord takes it.
    fn typed_suggestion(&self, def: &Value, opt: &CommandOption) -> Option<Value> {
        if opt.pick.is_some() || def["autocomplete"].as_bool() != Some(true) {
            return None;
        }
        let shown = self.compose.command_auto.options.get(&opt.name)?.shown.as_ref()?;
        shown.iter().find(|(n, _)| n == opt.text.trim()).map(|(_, v)| v.clone())
    }
}

/// The `data` of an interaction with the command: its options (inside its
/// sub-command path) and what names the command, as Discord's client builds it.
pub(super) fn command_data(cmd: &Value, path: &[String], options: Vec<Value>) -> Value {
    let mut options = Value::Array(options);
    for (i, seg) in path.iter().enumerate().rev() {
        let kind = if i + 1 == path.len() { 1 } else { 2 };
        options = json!([{ "type": kind, "name": seg, "options": options }]);
    }
    let mut data = json!({
        "version": cmd["version"],
        "id": cmd["id"],
        "name": cmd["name"],
        "type": cmd["type"].as_u64().unwrap_or(1),
        "options": options,
        "application_command": cmd,
    });
    // Server commands name their server.
    if let Some(g) = cmd["guild_id"].as_str() {
        data["guild_id"] = json!(g);
    }
    data
}

fn put_file(d: &mut CommandDraft, i: usize, pick: OptionPick) {
    let Some(opt) = d.options.get_mut(i) else { return };
    opt.pick = Some(pick);
    opt.error = None;
    d.error = None;
    d.focus = Some((i + 1 < d.options.len()).then_some(i + 1));
}

fn bytes_pick(name: String, bytes: std::sync::Arc<[u8]>) -> OptionPick {
    let label = std::path::Path::new(&name).file_name().and_then(|n| n.to_str()).unwrap_or("file").to_owned();
    OptionPick { value: Value::Null, label, kind: PickKind::Bytes(bytes) }
}

fn clip_pick(clip: crate::clipboard::Clip) -> Option<OptionPick> {
    use crate::clipboard::Clip;
    match clip {
        Clip::Files(paths) => paths.into_iter().find_map(file_pick),
        Clip::Image(bytes) => Some(bytes_pick("image.png".into(), bytes.into())),
        Clip::Text(_) => None,
    }
}

/// The file for a file option, from the system's file dialog.
fn choose_file() -> Option<OptionPick> {
    file_pick(crate::file_dialog::new().set_title(crate::i18n::tr("Upload a file")).pick_file()?)
}

/// A file as a file option's pick: its path (read only when the command
/// goes), shown by its name.
fn file_pick(path: std::path::PathBuf) -> Option<OptionPick> {
    let label = path.file_name()?.to_string_lossy().into_owned();
    Some(OptionPick { value: json!(path.to_string_lossy()), label, kind: PickKind::File })
}

fn is_file_option(defs: &[Value], opt: &CommandOption) -> bool {
    defs.iter().any(|def| name(def) == opt.name && kind(def) == ATTACHMENT)
}

/// Where a dropped file goes: the file option the caret is in, or the first
/// one still empty.
fn file_target(d: &CommandDraft, defs: &[Value]) -> Option<usize> {
    d.at.filter(|&i| d.options.get(i).is_some_and(|o| is_file_option(defs, o))).or_else(|| d.options.iter().position(|o| o.pick.is_none() && is_file_option(defs, o)))
}

/// "/name group sub", as the command shows in the box.
pub(super) fn command_label(cmd: &Value, path: &[String]) -> String {
    let mut s = format!("/{}", cmd["name"].as_str().unwrap_or(""));
    for p in path {
        s.push(' ');
        s.push_str(p);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_attachments_are_picks_without_temporary_files() {
        use crate::clipboard::Clip;
        let image = clip_pick(Clip::Image(vec![3, 5])).unwrap();
        assert_eq!(image.label, "image.png");
        assert_eq!(image.kind, PickKind::Bytes(vec![3, 5].into()));
        assert!(clip_pick(Clip::Text("a.png".into())).is_none());
        assert_eq!(clip_pick(Clip::Files(vec!["dir/test.pdf".into()])).unwrap().label, "test.pdf");
    }

    fn look() -> Lookup {
        Lookup {
            users: vec![
                (Id(11), "alice".into(), vec!["Ally".into()]),
                (Id(12), "bob".into(), vec!["Sam".into()]),
                (Id(13), "carol".into(), vec!["Sam".into()]),
                (Id(14), "1234".into(), vec![]),
            ],
            roles: vec![(Id(21), "Mods".into()), (Id(22), "Twins".into()), (Id(23), "twins".into())],
            channels: vec![(Id(31), "general".into(), 0), (Id(32), "Lounge".into(), 2), (Id(33), "general".into(), 2)],
        }
    }

    fn opt(name: &str, text: &str) -> CommandOption {
        CommandOption { name: name.into(), text: text.into(), ..Default::default() }
    }

    fn value(def: Value, text: &str) -> Result<Option<Value>, String> {
        check(&def, Some(&opt(def["name"].as_str().unwrap_or(""), text)), &look())
    }

    #[test]
    fn a_picked_member_sends_their_id_whatever_the_pill_says() {
        let def = json!({ "type": 6, "name": "user", "required": true });
        let mut o = opt("user", "");
        o.pick = Some(OptionPick { value: json!("12"), label: "@Sam".into(), kind: PickKind::Mention });
        assert_eq!(check(&def, Some(&o), &look()), Ok(Some(json!("12"))));
    }

    #[test]
    fn typed_names_only_count_when_they_name_one_person() {
        let user = json!({ "type": 6, "name": "user" });
        assert_eq!(value(user.clone(), "@alice"), Ok(Some(json!("11"))));
        assert_eq!(value(user.clone(), "ALLY"), Ok(Some(json!("11"))));
        assert_eq!(value(user.clone(), "<@!12>"), Ok(Some(json!("12"))));
        // Two people go by "Sam": neither is guessed.
        assert_eq!(value(user.clone(), "Sam"), Err("Not a valid user.".into()));
        // Digits are someone's ID only when RustCord knows them; a username of
        // digits is that person.
        assert_eq!(value(user.clone(), "1234"), Ok(Some(json!("14"))));
        assert_eq!(value(user.clone(), "999"), Err("Not a valid user.".into()));
        assert_eq!(value(user, "nobody"), Err("Not a valid user.".into()));
    }

    #[test]
    fn roles_and_mentionables_are_never_guessed_either() {
        let role = json!({ "type": 8, "name": "role" });
        assert_eq!(value(role.clone(), "@mods"), Ok(Some(json!("21"))));
        assert_eq!(value(role.clone(), "twins"), Err("Not a valid role.".into()));
        assert_eq!(value(role, "<@&22>"), Ok(Some(json!("22"))));
        let any = json!({ "type": 9, "name": "who" });
        assert_eq!(value(any.clone(), "bob"), Ok(Some(json!("12"))));
        assert_eq!(value(any.clone(), "Mods"), Ok(Some(json!("21"))));
        assert_eq!(value(any, "Sam"), Err("Not a valid user or role.".into()));
    }

    #[test]
    fn channels_keep_to_the_types_the_option_allows() {
        let text_only = json!({ "type": 7, "name": "where", "channel_types": [0] });
        assert_eq!(value(text_only.clone(), "#general"), Ok(Some(json!("31"))));
        assert_eq!(value(text_only.clone(), "lounge"), Err("Not a valid channel.".into()));
        assert_eq!(value(text_only, "<#32>"), Err("Not a valid channel.".into()));
        let any = json!({ "type": 7, "name": "where" });
        // Two channels called "general": not guessed.
        assert_eq!(value(any.clone(), "general"), Err("Not a valid channel.".into()));
        assert_eq!(value(any, "lounge"), Ok(Some(json!("32"))));
    }

    #[test]
    fn numbers_and_text_are_checked_as_discord_checks_them() {
        let int = json!({ "type": 4, "name": "n", "min_value": 1, "max_value": 10 });
        assert_eq!(value(int.clone(), "5"), Ok(Some(json!(5))));
        assert_eq!(value(int.clone(), "5.5"), Err("Input a valid integer.".into()));
        assert_eq!(value(int.clone(), "11"), Err("Enter a number between 1 and 10.".into()));
        assert_eq!(value(json!({ "type": 4, "name": "n" }), "9007199254740993"), Err("Input a valid integer.".into()));
        let num = json!({ "type": 10, "name": "x", "min_value": 0.5 });
        assert_eq!(value(num.clone(), "0.25"), Err("Enter a number greater than or equal to 0.5.".into()));
        assert_eq!(value(num, "NaN"), Err("Input a valid number.".into()));
        let s = json!({ "type": 3, "name": "s", "min_length": 2, "max_length": 4 });
        assert_eq!(value(s.clone(), "a"), Err("Enter between 2 and 4 characters.".into()));
        assert_eq!(value(s.clone(), "abc"), Ok(Some(json!("abc"))));
        assert_eq!(value(json!({ "type": 3, "name": "s", "max_length": 3 }), "abcd"), Err("Enter 3 or fewer characters.".into()));
        // (Counted in UTF-16 units, as JavaScript counts: one emoji is two.)
        assert_eq!(value(json!({ "type": 3, "name": "s", "max_length": 1 }), "😀"), Err("Enter 1 or fewer characters.".into()));
        assert_eq!(value(json!({ "type": 5, "name": "b" }), "TRUE"), Ok(Some(json!(true))));
        assert_eq!(value(json!({ "type": 5, "name": "b" }), "yes"), Err("Pick either true or false.".into()));
    }

    #[test]
    fn choices_go_by_name_or_value_and_nothing_else() {
        let def = json!({ "type": 4, "name": "d", "choices": [{ "name": "Previous Hour", "value": 3600 }, { "name": "None", "value": 0 }] });
        assert_eq!(value(def.clone(), "previous hour"), Ok(Some(json!(3600))));
        assert_eq!(value(def.clone(), "0"), Ok(Some(json!(0))));
        assert_eq!(value(def, "7"), Err("Not a valid choice.".into()));
    }

    #[test]
    fn empty_options_are_only_wrong_when_required() {
        let def = json!({ "type": 3, "name": "s", "required": true });
        assert_eq!(check(&def, None, &look()), Err("This option is required. Specify a value.".into()));
        assert_eq!(check(&def, Some(&opt("s", "  ")), &look()), Err("This option is required. Specify a value.".into()));
        assert_eq!(check(&json!({ "type": 3, "name": "s" }), None, &look()), Ok(None));
        assert_eq!(check(&json!({ "type": 11, "name": "f", "required": true }), Some(&opt("f", "C:/x.png")), &look()), Err("This option is required. Specify a value.".into()));
    }

    #[test]
    fn the_options_still_to_add_are_listed_and_counted() {
        let defs = vec![json!({ "name": "name", "required": true }), json!({ "name": "link" }), json!({ "name": "file" })];
        let pills = first_pills(&defs);
        assert_eq!(pills.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["name"]);
        let (req, other) = options_to_add(&defs, &pills, "");
        assert!(req.is_empty());
        assert_eq!(other.len(), 2);
        let (_, other) = options_to_add(&defs, &pills, "FI");
        assert_eq!(other.iter().map(|d| name(d)).collect::<Vec<_>>(), ["file"]);
        assert_eq!(trailing_hint(&defs, &pills).as_deref(), Some("+2 more"));
        assert_eq!(trailing_hint(&defs, &[]).as_deref(), Some("+3 options"));
        assert!(named_option(&defs, &pills, "link:").is_some());
        assert!(named_option(&defs, &pills, "name:").is_none());
    }

    #[test]
    fn mention_text_is_read_strictly() {
        assert_eq!(mention_id("<@&5>", &["<@&"]), Some(Id(5)));
        assert_eq!(mention_id("<@5", &["<@"]), None);
        assert_eq!(mention_id("<@x5>", &["<@"]), None);
        assert_eq!(mention_id("<@>", &["<@"]), None);
    }

    #[test]
    fn interaction_data_nests_sub_commands_and_names_the_server() {
        let cmd = json!({ "id": "9", "name": "music", "version": "3", "type": 1, "guild_id": "77" });
        let opts = vec![json!({ "type": 3, "name": "song", "value": "ab", "focused": true })];
        let data = command_data(&cmd, &["queue".into(), "add".into()], opts.clone());
        assert_eq!(data["options"], json!([{ "type": 2, "name": "queue", "options": [{ "type": 1, "name": "add", "options": opts }] }]));
        assert_eq!((data["id"].as_str(), data["guild_id"].as_str(), data["application_command"]["name"].as_str()), (Some("9"), Some("77"), Some("music")));
        let global = command_data(&json!({ "id": "1", "name": "ping" }), &[], Vec::new());
        assert_eq!((global["options"].clone(), global["type"].as_u64(), global.get("guild_id")), (json!([]), Some(1), None));
    }

    #[test]
    fn booleans_read_as_typed_or_as_shown() {
        assert_eq!(parse_bool(" TRUE "), Some(true));
        assert_eq!(parse_bool("false"), Some(false));
        assert_eq!(parse_bool("yes"), None);
    }

    #[test]
    fn choices_rank_as_discord_ranks_them() {
        let order = |q: &str| {
            let mut v: Vec<(u8, &str)> = ["Every day", "Never", "Every week", "Daily"].into_iter().filter_map(|n| Some((choice_score(n, q)?, n))).collect();
            v.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
            v.into_iter().map(|(_, n)| n).collect::<Vec<_>>()
        };
        assert_eq!(order("every"), ["Every day", "Every week"]);
        assert_eq!(order("day"), ["Every day", "Daily"]);
        assert_eq!(order("never"), ["Never"]);
        assert_eq!(order("week every"), ["Every week"]);
        assert!(fuzzy("rmv", "role remove") && !fuzzy("vmr", "role remove") && fuzzy("ab", "ab") && !fuzzy("abc", "ab"));
    }

    #[test]
    fn only_options_without_a_list_of_their_own_are_free_text() {
        assert!(is_free_text(&json!({ "type": 3 })) && is_free_text(&json!({ "type": 3, "choices": [], "autocomplete": false })));
        assert!(!is_free_text(&json!({ "type": 3, "autocomplete": true })));
        assert!(!is_free_text(&json!({ "type": 3, "choices": [{ "name": "@home", "value": "home" }] })));
        assert!(!is_free_text(&json!({ "type": 6 })));
        // A built-in's name or reason goes as typed.
        assert!(!is_free_text(&json!({ "type": 3, "literal": true })));
    }

    #[test]
    fn a_picked_name_keeps_whose_it_is() {
        let mut named = Vec::new();
        assert_eq!(name_picked(&mut named, "#general", "<#1>".into()), "#general");
        assert_eq!(name_picked(&mut named, "#general", "<#1>".into()), "#general");
        assert_eq!(name_picked(&mut named, "#general", "<#2>".into()), "<#2>", "another of the same name");
        assert_eq!(name_picked(&mut named, "@general ", "<@3>".into()), "@general ");
        assert_eq!(name_picked(&mut named, "", "<@4>".into()), "<@4>");
        assert_eq!(name_picked(&mut named, "<@5> ", "<@5>".into()), "<@5>");
        assert_eq!(named, [('#', "general".to_string(), "<#1>".to_string()), ('@', "general".to_string(), "<@3>".to_string())]);
    }

    #[test]
    fn a_free_text_pick_replaces_the_typed_sigil_and_word() {
        assert_eq!(replace_free_query("hello @al", 6, "al", "@Alice"), ("hello @Alice ".into(), 13));
        assert_eq!(replace_free_query("@a", 0, "a", "#general"), ("#general ".into(), 9));
        let (text, at) = replace_free_query("see #gen now", 4, "gen", "#general");
        assert_eq!(text, "see #general  now");
        assert_eq!(text.chars().nth(at), Some(' '));
        // A pick in the middle of the text keeps what follows.
        assert_eq!(replace_free_query("hello @al there", 6, "al", "@Alice"), ("hello @Alice  there".into(), 13));
    }

    #[test]
    fn a_removed_last_pill_is_no_file_target() {
        // Backspace in the last, empty pill removed it; the caret's pill
        // was still that one for the rest of the frame.
        let defs = [serde_json::json!({ "type": ATTACHMENT, "name": "image" })];
        let mut d = CommandDraft { channel: Id(1), cmd: Value::Null, app_name: String::new(), app_icon: None, path: Vec::new(), options: vec![opt("image", "")], tail: String::new(), at: Some(1), focus: None, error: None };
        assert_eq!(file_target(&d, &defs), Some(0), "the empty file option instead");
        d.options.clear();
        assert_eq!(file_target(&d, &defs), None);
    }
}
