//! A small parser for Discord-flavoured markdown.

use discord::model::Id;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    /// Index of the spoiler this text belongs to (for click-to-reveal).
    pub spoiler: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Inline {
    Text(String, Style),
    Link { text: String, url: String, style: Style },
    User(Id),
    Channel(Id),
    Role(Id),
    /// `<@$id>`: a game.
    Game(Id),
    Emoji { name: String, id: Id, animated: bool },
    /// A Unicode emoji sequence, drawn as a Twemoji image.
    Unicode { seq: String, style: Style },
    Timestamp { unix: i64, style: char },
    Everyone(&'static str),
    /// `</name:id>` slash-command mention, shown as "/name".
    Command(String),
    /// `<id:customize>` etc: server navigation shortcuts.
    Nav(&'static str),
    /// A link to a channel or a message (`https://discord.com/channels/…`),
    /// which Discord shows as a mention: `guild` None for `@me` (a DM).
    ChannelLink { guild: Option<Id>, channel: Id, message: Option<Id>, url: String },
    /// A mention, a custom emoji or a time inside a spoiler, hidden with it.
    /// (Text, links and Unicode emoji carry their spoiler in their style.)
    Covered(usize, Box<Inline>),
}

/// The server (None: `@me`), channel and message a Discord link points at,
/// as Discord web's channel-or-message URL rule reads one: discord.com
/// (or discordapp.com, canary or ptb), `/channels/`, a server or `@me`, a
/// channel and maybe a message, all numbers, and maybe a query. A link to
/// a server alone, or with anything else in it, stays a link.
pub fn channel_link(url: &str) -> Option<(Option<Id>, Id, Option<Id>)> {
    let rest = url.strip_prefix("https://")?;
    let (host, rest) = rest.split_once('/')?;
    let host = host.strip_prefix("canary.").or_else(|| host.strip_prefix("ptb.")).unwrap_or(host);
    if host != "discord.com" && host != "discordapp.com" {
        return None;
    }
    let rest = rest.strip_prefix("channels/")?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    if !query.chars().all(|c| c.is_alphanumeric() || "_%=&+-".contains(c)) {
        return None;
    }
    let number = |s: &str| (!s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok().map(Id)).flatten();
    let mut parts = path.split('/');
    let guild = match parts.next()? {
        "@me" => None,
        g => Some(number(g)?),
    };
    let channel = number(parts.next()?)?;
    let message = match parts.next() {
        None => None,
        Some(m) => Some(number(m)?),
    };
    parts.next().is_none().then_some((guild, channel, message))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineKind {
    Normal,
    Heading(u8),
    /// "- item" / "* item", nested by two-space indents (depth 0–2).
    Bullet(u8),
    /// "1. item" (number, depth).
    Numbered(u32, u8),
    Subtext,
}

/// A piece of a message; `quote`: it's quoted ("> " before its lines, or
/// ">>> " before all that follows).
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Line { kind: LineKind, quote: bool, inlines: Vec<Inline> },
    /// `spoiler`: the spoiler all of it is in.
    Code { lang: String, code: String, quote: bool, spoiler: Option<usize> },
}

pub fn parse(src: &str) -> Vec<Block> {
    let src = src.strip_prefix('\n').unwrap_or(src);
    let src = src.strip_suffix('\n').unwrap_or(src);
    if src.is_empty() {
        return Vec::new();
    }
    let mut rows = Rows::default();
    rows.split_quotes(src);
    rows.read()
}

/// A message's lines and code blocks, before their styles are read: a bold
/// stretch or a spoiler may open on one line and close on a later one, so
/// they are read over all the lines at once.
#[derive(Default)]
struct Rows {
    rows: Vec<Row>,
    quotes: usize,
}

struct Row {
    /// Which quote it's in (0: none).
    quote: usize,
    part: Part,
}

enum Part {
    Line(LineKind, String),
    Code { lang: String, code: String },
}

impl Rows {
    /// Takes the quotes out of `src`: the rest is split between them.
    fn split_quotes(&mut self, src: &str) {
        let (mut plain, mut at) = (0, 0);
        while at < src.len() {
            let end = src[at..].find('\n').map_or(src.len(), |n| at + n);
            let line = &src[at..end];
            if let Some(body) = long_quote(line) {
                self.plain(&src[plain..at]);
                self.quotes += 1;
                self.stretch(&src[end - body.len()..], self.quotes);
                return;
            }
            if quoted(line).is_some() {
                self.plain(&src[plain..at]);
                let mut lines = Vec::new();
                while at < src.len() {
                    let end = src[at..].find('\n').map_or(src.len(), |n| at + n);
                    let Some(body) = quoted(&src[at..end]) else { break };
                    lines.push(body);
                    at = (end + 1).min(src.len());
                }
                self.quotes += 1;
                self.stretch(&lines.join("\n"), self.quotes);
                plain = at;
                continue;
            }
            // (What's in a code block isn't a quote, whatever its lines begin with.)
            let mut end = end;
            while let Some(f) = fence(&src[at..]).filter(|f| at + f.start < end) {
                at += f.end;
                end = src[at..].find('\n').map_or(src.len(), |n| at + n);
            }
            at = end + 1;
        }
        self.plain(&src[plain.min(src.len())..]);
    }

    /// What stands before a quote or after it (the line break between them is the quote's).
    fn plain(&mut self, text: &str) {
        if !text.is_empty() {
            self.stretch(text.strip_suffix('\n').unwrap_or(text), 0);
        }
    }

    /// The lines and code blocks of `text`, all in the same quote or in none.
    fn stretch(&mut self, text: &str, quote: usize) {
        let mut rest = text;
        let mut after_code = false;
        while let Some(f) = fence(rest) {
            let before = &rest[..f.start];
            let before = if after_code { before.strip_prefix('\n').unwrap_or(before) } else { before };
            let before = before.strip_suffix('\n').unwrap_or(before);
            if !before.trim_matches(' ').is_empty() {
                self.lines(before, quote);
            }
            self.rows.push(Row { quote, part: Part::Code { lang: f.lang.to_string(), code: f.code.to_string() } });
            rest = &rest[f.end..];
            after_code = true;
        }
        let rest = if after_code { rest.strip_prefix('\n').unwrap_or(rest) } else { rest };
        if !after_code || !rest.is_empty() {
            self.lines(rest, quote);
        }
    }

    fn lines(&mut self, text: &str, quote: usize) {
        // Discord's lists (simple-markdown): consecutive items form one list
        // per indent level whose first item decides bullets or numbers, and the
        // numbers count up from the first one ("- a / 1. b" is two bullets).
        let mut lists: [Option<(bool, u32)>; 3] = [None; 3];
        for line in text.split('\n') {
            let (kind, body) = line_kind(line);
            let kind = match kind {
                LineKind::Bullet(d) | LineKind::Numbered(_, d) => {
                    let d = d as usize;
                    for deeper in lists.iter_mut().skip(d + 1) {
                        *deeper = None;
                    }
                    let start = match kind {
                        LineKind::Numbered(n, _) => (true, n),
                        _ => (false, 1),
                    };
                    let (ordered, n) = lists[d].get_or_insert(start);
                    let out = if *ordered { LineKind::Numbered(*n, d as u8) } else { LineKind::Bullet(d as u8) };
                    *n += 1;
                    out
                }
                other => {
                    lists = [None; 3];
                    other
                }
            };
            self.rows.push(Row { quote, part: Part::Line(kind, body.to_string()) });
        }
    }

    /// Reads the styles, over all the rows at once.
    fn read(self) -> Vec<Block> {
        // One text: the lines without their marks, a code block as one character.
        let mut text = Text { chars: Vec::new(), ends: Vec::new(), starts: Vec::new(), code: Vec::new() };
        for row in &self.rows {
            text.starts.push(text.chars.len());
            text.code.push(matches!(row.part, Part::Code { .. }));
            match &row.part {
                Part::Line(_, body) => text.chars.extend(body.chars()),
                Part::Code { .. } => text.chars.push(CODE),
            }
            text.chars.push('\n');
        }
        text.chars.pop();
        let last = |n: usize| text.starts.get(n + 1).map_or(text.chars.len(), |s| s - 1);
        let mut quote_ends = 0;
        let mut ends = vec![0; self.rows.len()];
        for (n, row) in self.rows.iter().enumerate().rev() {
            if self.rows.get(n + 1).is_none_or(|next| next.quote != row.quote) {
                quote_ends = last(n);
            }
            ends[n] = match (&row.part, row.quote) {
                // An ordinary line's styles may close on any line after it, a
                // quote's in the quote, and an item's or a heading's with itself.
                (Part::Line(LineKind::Normal, _), 0) => text.chars.len(),
                (Part::Line(LineKind::Normal, _), _) => quote_ends,
                _ => last(n),
            };
        }
        text.ends = ends;
        let mut reader = Reader { text: &text, row: 0, spoilers: 0, out: vec![Vec::new()], code_in: vec![None; self.rows.len()] };
        reader.read(0, text.chars.len(), &Style::default(), 0);
        let Reader { out, code_in, .. } = reader;

        let rows = self.rows.len();
        let is_code: Vec<bool> = text.code.clone();
        self.rows
            .into_iter()
            .zip(out)
            .enumerate()
            .filter_map(|(n, (row, inlines))| {
                let quote = row.quote != 0;
                match row.part {
                    Part::Code { lang, code } => Some(Block::Code { lang, code, quote, spoiler: code_in[n] }),
                    Part::Line(kind, body) => {
                        // A line of nothing but a style's marks, like the "||" round a
                        // hidden code block or under hidden lines, isn't a line.
                        let beside_code = is_code.get(n + 1) == Some(&true) || n > 0 && is_code[n - 1];
                        let marks_only = inlines.is_empty() && !body.is_empty() && (beside_code || n + 1 == rows);
                        (!marks_only).then_some(Block::Line { kind, quote, inlines })
                    }
                }
            })
            .collect()
    }
}

/// Stands for a code block among a message's characters (which one it is
/// follows from where it is, so the same character in a message is no code).
const CODE: char = '\u{FFFC}';

/// All of a message's characters, and its rows in them.
struct Text {
    chars: Vec<char>,
    /// Where each row starts, and how far a style opened on it may reach.
    starts: Vec<usize>,
    ends: Vec<usize>,
    /// Which rows are code blocks.
    code: Vec<bool>,
}

/// A code block in a text: "```lang", its lines, "```".
struct Fence<'a> {
    start: usize,
    end: usize,
    lang: &'a str,
    code: &'a str,
}

/// The first code block of `text`, by Discord's rule: a language is one
/// word on the first line, and there must be something in it.
fn fence(text: &str) -> Option<Fence<'_>> {
    let mut from = 0;
    while let Some(start) = text[from..].find("```").map(|n| from + n) {
        let inside = start + 3;
        let len = text[inside..].find("```")?;
        let whole = &text[inside..inside + len];
        let (lang, code) = match whole.split_once('\n') {
            Some((first, body)) if !first.is_empty() && first.chars().all(|c| c.is_ascii_alphanumeric() || "_+-.#".contains(c)) && !body.trim_matches('\n').is_empty() => (first, body),
            _ => ("", whole),
        };
        let code = code.trim_matches('\n');
        if !code.is_empty() {
            return Some(Fence { start, end: inside + len + 3, lang, code });
        }
        from = inside;
    }
    None
}

/// A "> quoted" line without its mark.
fn quoted(line: &str) -> Option<&str> {
    let body = line.trim_start_matches(' ').strip_prefix('>')?;
    if body.starts_with(">>") {
        return None;
    }
    // (A lone ">" is what's left of an empty quoted line whose space was trimmed.)
    if body.is_empty() { Some(body) } else { body.strip_prefix(' ') }
}

/// What follows ">>> ", which quotes everything after it.
fn long_quote(line: &str) -> Option<&str> {
    let body = line.trim_start_matches(' ').strip_prefix(">>>")?;
    body.strip_prefix(' ')
}

fn line_kind(line: &str) -> (LineKind, &str) {
    for (mark, kind) in [("### ", LineKind::Heading(3)), ("## ", LineKind::Heading(2)), ("# ", LineKind::Heading(1)), ("-# ", LineKind::Subtext)] {
        if let Some(body) = line.strip_prefix(mark) {
            return (kind, body);
        }
    }
    list_item(line).unwrap_or((LineKind::Normal, line))
}

/// A list line: "- x", "* x", "1. x", indented two spaces per level.
fn list_item(line: &str) -> Option<(LineKind, &str)> {
    let body = line.trim_start_matches(' ');
    let depth = (((line.len() - body.len()) / 2).min(2)) as u8;
    if let Some(b) = body.strip_prefix("- ").or_else(|| body.strip_prefix("* ")) {
        return Some((LineKind::Bullet(depth), b));
    }
    let digits = body.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=9).contains(&digits) {
        if let Some(b) = body[digits..].strip_prefix(". ") {
            return Some((LineKind::Numbered(body[..digits].parse().ok()?, depth), b));
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
enum Marker {
    Bold,
    Underline,
    Strike,
    Spoiler,
    Italic,
    ItalicUnderscore,
}

fn starts(chars: &[char], i: usize, s: &str) -> bool {
    let mut j = i;
    for c in s.chars() {
        if chars.get(j) != Some(&c) {
            return false;
        }
        j += 1;
    }
    true
}

fn find(chars: &[char], from: usize, s: &str) -> Option<usize> {
    (from..chars.len()).find(|&i| starts(chars, i, s))
}

/// Where the style opened by `mark` at `i` closes in `chars`, by Discord's
/// rules (its markdown's regular expressions): None when it doesn't, and the
/// mark is only text.
fn closing(chars: &[char], i: usize, mark: &str, kind: Marker) -> Option<usize> {
    let len = mark.len();
    let at = |j: usize| chars.get(j).copied();
    match kind {
        Marker::Spoiler => find(chars, i + len + 1, mark),
        Marker::Bold | Marker::Underline | Marker::Strike => {
            // `**…**` not followed by a third, `~~…~~` not by a `_`.
            let not = if kind == Marker::Bold { '*' } else { '_' };
            let mut j = i + len;
            while j < chars.len() {
                if kind != Marker::Strike && chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if j > i + len && starts(chars, j, mark) && at(j + len) != Some(not) {
                    return Some(j);
                }
                j += 1;
            }
            None
        }
        Marker::Italic => {
            // Nothing blank right after it; a `**` inside is a pair, not its end.
            let mut j = i + 1;
            if at(j).is_none_or(char::is_whitespace) {
                return None;
            }
            while let Some(c) = at(j) {
                match c {
                    '\\' => j += 2,
                    '*' if at(j + 1) == Some('*') => j += 2,
                    '*' => return (j > i + 1).then_some(j),
                    _ if c.is_whitespace() => {
                        let blanks = chars[j..].iter().take_while(|c| c.is_whitespace()).count();
                        let next = j + blanks;
                        if at(next) == Some('*') && at(next + 1) != Some('*') {
                            // Discord forgives a space or two before the closing one.
                            return (blanks <= 2 && chars[j..next].iter().all(|c| *c == ' ')).then_some(next);
                        }
                        j = next;
                    }
                    _ => j += 1,
                }
            }
            None
        }
        Marker::ItalicUnderscore => {
            // `_…_` before something that isn't a letter: `snake_case_name` is a name.
            let mut j = i + 1;
            while let Some(c) = at(j) {
                match c {
                    '\\' => j += 2,
                    '_' if at(j + 1) == Some('_') => j += 2,
                    '_' => return (j > i + 1 && !at(j + 1).is_some_and(|c| c.is_ascii_alphanumeric())).then_some(j),
                    _ => j += 1,
                }
            }
            None
        }
    }
}

fn parse_angle(chars: &[char]) -> Option<(Inline, usize)> {
    let end = chars.iter().take(120).position(|c| matches!(c, '>' | '\n')).filter(|end| chars[*end] == '>')?;
    let inner: String = chars[1..end].iter().collect();
    let len = end + 1;
    let digits = |s: &str| s.parse::<u64>().ok().map(Id);

    let inline = if let Some(cmd) = inner.strip_prefix('/') {
        // </name:id> or </name sub:id>
        let (name, id) = cmd.rsplit_once(':')?;
        digits(id)?;
        Inline::Command(name.to_string())
    } else if let Some(nav) = inner.strip_prefix("id:") {
        Inline::Nav(match nav {
            "customize" => "Channels & Roles",
            "browse" => "Browse Channels",
            "guide" => "Server Guide",
            "home" => "Server Guide",
            "linked-roles" => "Linked Roles",
            _ => return None,
        })
    } else if let Some(r) = inner.strip_prefix("@&") {
        Inline::Role(digits(r)?)
    } else if let Some(g) = inner.strip_prefix("@$") {
        Inline::Game(digits(g)?)
    } else if let Some(u) = inner.strip_prefix("@!").or_else(|| inner.strip_prefix('@')) {
        Inline::User(digits(u)?)
    } else if let Some(c) = inner.strip_prefix('#') {
        Inline::Channel(digits(c)?)
    } else if let Some(t) = inner.strip_prefix("t:") {
        let (unix, style) = match t.split_once(':') {
            Some((u, s)) => (u, s.chars().next().unwrap_or('f')),
            None => (t, 'f'),
        };
        Inline::Timestamp { unix: unix.parse().ok()?, style }
    } else if inner.starts_with(':') || inner.starts_with("a:") {
        let animated = inner.starts_with("a:");
        let body = inner.trim_start_matches("a:").trim_start_matches(':');
        let (name, id) = body.split_once(':')?;
        Inline::Emoji { name: name.to_string(), id: digits(id)?, animated }
    } else if (inner.starts_with("http://") || inner.starts_with("https://")) && !inner.contains(char::is_whitespace) {
        Inline::Link { text: inner.clone(), url: inner, style: Style::default() }
    } else {
        return None;
    };
    Some((inline, len))
}

/// `[text](https://url)`, also with `<…>` round the address (no preview) or
/// a "title" after it: the text, the address and how long it all is.
fn parse_masked(chars: &[char]) -> Option<(String, String, usize)> {
    // (Brackets inside the text come in pairs.)
    let mut open = 0;
    let close = chars.iter().take(1000).position(|c| {
        match c {
            '[' => open += 1,
            ']' => open -= 1,
            _ => {}
        }
        open == 0 || *c == '\n'
    })?;
    if chars[close] != ']' || chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let blank = |i: usize| i + chars[i.min(chars.len())..].iter().take_while(|c| c.is_whitespace()).count();
    let mut i = blank(close + 2);
    let angled = chars.get(i) == Some(&'<');
    i += usize::from(angled);
    let from = i;
    let mut inner = 0;
    while let Some(c) = chars.get(i) {
        match c {
            '>' if angled => break,
            ')' if inner == 0 && !angled => break,
            '(' => inner += 1,
            ')' if inner > 0 => inner -= 1,
            c if c.is_whitespace() => break,
            _ => {}
        }
        i += 1;
    }
    let url: String = chars[from..i].iter().collect();
    if angled {
        if chars.get(i) != Some(&'>') {
            return None;
        }
        i += 1;
    }
    let after = blank(i);
    if let Some(quote) = chars.get(after).filter(|c| after > i && matches!(c, '"' | '\'')) {
        i = after + 2 + chars[after + 1..].iter().position(|c| c == quote)?;
    }
    i = blank(i);
    if chars.get(i) != Some(&')') || !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    Some((chars[1..close].iter().collect(), url, i + 1))
}

/// What opens and closes a style. The longest match wins, and of two as long the later one, as on Discord.
const MARKERS: [(&str, Marker); 6] = [
    ("__", Marker::Underline),
    ("**", Marker::Bold),
    ("~~", Marker::Strike),
    ("||", Marker::Spoiler),
    ("*", Marker::Italic),
    ("_", Marker::ItalicUnderscore),
];

/// Styles inside styles are read this deep; what's deeper is plain text.
const DEEPEST: u8 = 10;

/// Its arm is no escape and its hands are no italics.
const SHRUG: &str = "¯\\_(ツ)_/¯";

/// Reads the styles of a message, line by line into `out`.
struct Reader<'a> {
    text: &'a Text,
    row: usize,
    spoilers: usize,
    out: Vec<Vec<Inline>>,
    /// The spoiler each code block is in.
    code_in: Vec<Option<usize>>,
}

impl Reader<'_> {
    fn put(&mut self, inline: Inline, st: &Style) {
        let inline = match (inline, st.spoiler) {
            (Inline::Link { text, url, .. }, _) => Inline::Link { text, url, style: st.clone() },
            (inline @ (Inline::Text(..) | Inline::Unicode { .. }), _) | (inline, None) => inline,
            (inline, Some(spoiler)) => Inline::Covered(spoiler, Box::new(inline)),
        };
        if let Some(line) = self.out.last_mut() {
            line.push(inline);
        }
    }

    /// Text, over as many lines as it has.
    fn put_text(&mut self, text: &str, st: &Style) {
        for (n, line) in text.split('\n').enumerate() {
            if n > 0 {
                self.next_row();
            }
            if !line.is_empty() {
                self.put(Inline::Text(line.to_string(), st.clone()), st);
            }
        }
    }

    fn next_row(&mut self) {
        self.row += 1;
        self.out.push(Vec::new());
    }

    /// The characters from `i` on that what opens there may use, of those
    /// before `to`.
    fn reach(&self, i: usize, to: usize) -> std::ops::Range<usize> {
        i..to.min(self.text.ends.get(self.row).copied().unwrap_or(to)).max(i)
    }

    /// Reads the characters `from..to`, all of them in the style `st`.
    fn read(&mut self, from: usize, to: usize, st: &Style, depth: u8) {
        let text = self.text;
        let chars = &text.chars[..to];
        let mut buf = String::new();
        let mut i = from;

        macro_rules! flush {
            () => {
                if !buf.is_empty() {
                    let done = std::mem::take(&mut buf);
                    self.put(Inline::Text(done, st.clone()), st);
                }
            };
        }

        while i < to {
            let c = chars[i];

            if c == '\n' {
                flush!();
                self.next_row();
                i += 1;
                continue;
            }

            if c == CODE && text.code[self.row] {
                self.code_in[self.row] = st.spoiler;
                i += 1;
                continue;
            }

            if c == '¯' && starts(chars, i, SHRUG) {
                buf.push_str(SHRUG);
                i += SHRUG.chars().count();
                continue;
            }

            if c == '\\' {
                if let Some(next) = chars.get(i + 1).filter(|n| !n.is_ascii_alphanumeric() && !n.is_whitespace()) {
                    i += 1;
                    // (An escaped emoji stays its picture: a letter of it isn't in the fonts.)
                    if crate::emoji::emoji_len(chars, i).is_none() {
                        buf.push(*next);
                        i += 1;
                    }
                    continue;
                }
            }

            if c == '`' {
                if let Some((code, len)) = inline_code(&chars[self.reach(i, to)]) {
                    flush!();
                    self.put_text(&code, &Style { code: true, ..st.clone() });
                    i += len;
                    continue;
                }
            }

            if c == '<' {
                if let Some((inline, len)) = parse_angle(&chars[i..]) {
                    flush!();
                    self.put(inline, st);
                    i += len;
                    continue;
                }
            }

            if c == '[' {
                if let Some((text, url, len)) = parse_masked(&chars[self.reach(i, to)]) {
                    flush!();
                    // Formatting inside the link text: [**bold**](…), [*it*](…).
                    let mut style = st.clone();
                    let mut text = text.trim().to_string();
                    for (mark, bold) in [("**", true), ("__", false), ("*", false), ("_", false)] {
                        if text.len() > 2 * mark.len() && text.starts_with(mark) && text.ends_with(mark) {
                            text = text[mark.len()..text.len() - mark.len()].to_string();
                            if bold {
                                style.bold = true;
                            } else if mark == "__" {
                                style.underline = true;
                            } else {
                                style.italic = true;
                            }
                        }
                    }
                    self.put(Inline::Link { text, url, style: Style::default() }, &style);
                    // (Its address may stand on a line of its own.)
                    for _ in chars[i..i + len].iter().filter(|c| **c == '\n') {
                        self.next_row();
                    }
                    i += len;
                    continue;
                }
            }

            if (starts(chars, i, "https://") || starts(chars, i, "http://")) && (i == from || !chars[i - 1].is_alphanumeric()) {
                let mut j = i;
                while j < chars.len() && !chars[j].is_whitespace() && chars[j] != '<' && chars[j] != '>' {
                    j += 1;
                }
                // A ')' ends the link only when it closes nothing inside it.
                let opened = chars[i..j].iter().filter(|c| **c == '(').count();
                let mut closed = chars[i..j].iter().filter(|c| **c == ')').count();
                while j > i {
                    let last = chars[j - 1];
                    let strip = match last {
                        '.' | ',' | '!' | '?' | ':' | ';' | '\'' | '"' | ']' | '*' | '~' | '|' => true,
                        ')' => opened < closed,
                        _ => false,
                    };
                    if !strip {
                        break;
                    }
                    if last == ')' {
                        closed -= 1;
                    }
                    j -= 1;
                }
                flush!();
                let url: String = chars[i..j].iter().collect();
                match channel_link(&url) {
                    Some((guild, channel, message)) => self.put(Inline::ChannelLink { guild, channel, message, url }, st),
                    None => self.put(Inline::Link { text: url.clone(), url, style: Style::default() }, st),
                }
                i = j;
                continue;
            }

            if c == '@' {
                if let Some(word) = ["@everyone", "@here"].into_iter().find(|w| starts(chars, i, w)) {
                    flush!();
                    self.put(Inline::Everyone(word), st);
                    i += word.len();
                    continue;
                }
            }

            if let Some(len) = crate::emoji::emoji_len(chars, i) {
                flush!();
                self.put(Inline::Unicode { seq: chars[i..i + len].iter().collect(), style: st.clone() }, st);
                i += len;
                continue;
            }

            if depth < DEEPEST && matches!(c, '*' | '_' | '~' | '|') {
                let reach = &chars[..self.reach(i, to).end];
                let opens = MARKERS
                    .into_iter()
                    .filter(|(mark, _)| starts(chars, i, mark))
                    .filter_map(|(mark, kind)| Some((mark, kind, closing(reach, i, mark, kind)?)))
                    .max_by_key(|(mark, _, end)| end + mark.len());
                if let Some((mark, kind, end)) = opens {
                    flush!();
                    let mut inner = st.clone();
                    match kind {
                        Marker::Bold => inner.bold = true,
                        Marker::Underline => inner.underline = true,
                        Marker::Strike => inner.strike = true,
                        Marker::Italic | Marker::ItalicUnderscore => inner.italic = true,
                        Marker::Spoiler => {
                            if inner.spoiler.is_none() {
                                inner.spoiler = Some(self.spoilers);
                                self.spoilers += 1;
                            }
                        }
                    }
                    self.read(i + mark.len(), end, &inner, depth + 1);
                    i = end + mark.len();
                    continue;
                }
            }

            buf.push(c);
            i += 1;
        }
        flush!();
    }
}

/// Code between backticks at the start of `chars`, as many before it as
/// after it, and how long it all is.
fn inline_code(chars: &[char]) -> Option<(String, usize)> {
    let run = |i: usize| chars[i..].iter().take_while(|c| **c == '`').count();
    let most = run(0);
    // (How many there are, and where they close: the most that close anywhere.)
    let mut closed: Option<(usize, usize)> = None;
    let mut i = most;
    while i < chars.len() && closed.is_none_or(|(best, _)| best < most) {
        let n = run(i);
        if (1..=most).contains(&n) && closed.is_none_or(|(best, _)| n > best) {
            closed = Some((n, i));
        }
        i += n.max(1);
    }
    let (n, end) = closed?;
    let code: String = chars[n..end].iter().collect();
    // (A space keeps a backtick apart from the ones around the code.)
    let code = if code.trim_start_matches(' ').starts_with('`') { code.strip_prefix(' ').unwrap_or(&code) } else { &code };
    let code = if code.trim_end_matches(' ').ends_with('`') { code.strip_suffix(' ').unwrap_or(code) } else { code };
    Some((code.to_string(), end + n))
}

/// How long the code is that `text` starts with, its backticks included: a
/// block, or a piece of a line. `None`: the backticks there open none.
pub fn code_len(text: &str) -> Option<usize> {
    if let Some(end) = text.strip_prefix("```").and_then(|block| block.find("```")) {
        return Some(end + 6);
    }
    let chars: Vec<char> = text.chars().collect();
    let (_, len) = inline_code(&chars)?;
    Some(chars[..len].iter().map(|c| c.len_utf8()).sum())
}

/// True if a parsed message is only emoji (Discord shows these "jumbo").
pub fn is_emoji_only(blocks: &[Block]) -> bool {
    let mut count = 0;
    for b in blocks {
        let Block::Line { inlines, kind: LineKind::Normal, quote: false } = b else { return false };
        for i in inlines {
            match i {
                Inline::Unicode { style, .. } if style.spoiler.is_none() => count += 1,
                Inline::Emoji { .. } => count += 1,
                Inline::Text(t, _) if t.trim().is_empty() => {}
                _ => return false,
            }
        }
    }
    (1..=27).contains(&count)
}

/// What stands for a spoiler where it can't be covered.
pub fn spoiler_word() -> String {
    format!("<{}>", crate::i18n::tr("spoiler"))
}

/// A message in plain words, as Discord's notifications put it: `name` says
/// how a mention, a channel or a time reads, an emoji is `:name:`, and a
/// spoiler is only named. Bold and the like keep their marks.
pub fn plain(text: &str, name: impl Fn(&Inline) -> Option<String>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            // What's escaped opens nothing: no code that would show a spoiler in it.
            '\\' if chars.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                out.extend(&chars[i..i + 2]);
                i += 2;
                continue;
            }
            '`' => {
                let len = match inline_code(&chars[i..]) {
                    Some((_, len)) => len,
                    None => chars[i..].iter().take_while(|c| **c == '`').count(),
                };
                out.extend(&chars[i..i + len]);
                i += len;
                continue;
            }
            '|' => {
                if let Some(end) = starts(&chars, i, "||").then(|| closing(&chars, i, "||", Marker::Spoiler)).flatten() {
                    out.push_str(&spoiler_word());
                    i = end + 2;
                    continue;
                }
            }
            '<' => {
                if let Some((inline, len)) = parse_angle(&chars[i..]) {
                    let words = match &inline {
                        Inline::Emoji { name, .. } => Some(format!(":{name}:")),
                        Inline::Command(name) => Some(format!("/{name}")),
                        Inline::Nav(page) => Some(crate::i18n::tr(page).to_string()),
                        Inline::Link { url, .. } => Some(url.clone()),
                        other => name(other),
                    };
                    match words {
                        Some(words) => out.push_str(&words),
                        None => out.extend(&chars[i..i + len]),
                    }
                    i += len;
                    continue;
                }
            }
            _ => {}
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one line `text` is.
    fn line(text: &str) -> Vec<Inline> {
        match parse(text).pop() {
            Some(Block::Line { inlines, .. }) => inlines,
            other => panic!("{other:?}"),
        }
    }

    /// Each line of `text`: its kind, whether it's quoted, and its texts with
    /// a letter per style (b, i, u, s, c, and "|" in a spoiler).
    fn lines(text: &str) -> Vec<String> {
        let marks = |s: &Style| [(s.bold, 'b'), (s.italic, 'i'), (s.underline, 'u'), (s.strike, 's'), (s.code, 'c'), (s.spoiler.is_some(), '|')].into_iter().filter(|(on, _)| *on).map(|(_, c)| c).collect::<String>();
        let words = |i: &Inline| match i {
            Inline::Text(t, s) if marks(s).is_empty() => t.clone(),
            Inline::Text(t, s) => format!("[{} {t}]", marks(s)),
            Inline::Link { text, url, style } => format!("({}{text}→{url})", marks(style)),
            Inline::Covered(_, inner) => format!("[| {inner:?}]"),
            other => format!("{other:?}"),
        };
        parse(text)
            .iter()
            .map(|b| match b {
                Block::Line { kind, quote, inlines } => {
                    let kind = match kind {
                        LineKind::Normal => String::new(),
                        LineKind::Heading(n) => format!("h{n} "),
                        LineKind::Bullet(d) => format!("•{d} "),
                        LineKind::Numbered(n, d) => format!("{n}.{d} "),
                        LineKind::Subtext => "small ".into(),
                    };
                    format!("{}{kind}{}", if *quote { "> " } else { "" }, inlines.iter().map(words).collect::<String>())
                }
                Block::Code { lang, code, quote, spoiler } => format!("{}code {lang}: {code:?}{}", if *quote { "> " } else { "" }, if spoiler.is_some() { " hidden" } else { "" }),
            })
            .collect()
    }

    #[test]
    fn a_style_may_run_over_several_lines() {
        assert_eq!(lines("**one\ntwo** three"), ["[b one]", "[b two] three"]);
        assert_eq!(lines("||one\n\n*two*|| three"), ["[| one]", "", "[i| two] three"]);
        // The usual way to hide a paragraph: nothing under the last line.
        assert_eq!(lines("||\nhidden\n||"), ["", "[| hidden]"]);
        assert_eq!(lines("||a\n- b\n> c||"), ["[| a]", "•0 [| b]", "> [| c]"]);
        // A mark that closes nowhere, or in an item or quote of its own, is text.
        assert_eq!(lines("**one\ntwo"), ["**one", "two"]);
        assert_eq!(lines("- ||a\n- b||"), ["•0 ||a", "•0 b||"]);
        assert_eq!(lines("> ||a\nb||"), ["> ||a", "b||"]);
        assert_eq!(lines("> ||a\n> b||"), ["> [| a]", "> [| b]"]);
    }

    #[test]
    fn what_a_spoiler_holds_is_hidden_with_it() {
        assert_eq!(lines("||it was <@5>||"), ["[| it was ][| User(Id(5))]"]);
        assert_eq!(lines("||<https://a.b/c>||"), ["(|https://a.b/c→https://a.b/c)"]);
        assert_eq!(lines("||```rust\nfn x() {}\n```||"), ["code rust: \"fn x() {}\" hidden"]);
        assert_eq!(lines("see:\n||```\na\n```||\nend"), ["see:", "code : \"a\" hidden", "end"]);
        assert!(!is_emoji_only(&parse("||🎉||")) && is_emoji_only(&parse("🎉")));
        // Two spoilers open one at a time.
        let Block::Line { inlines, .. } = &parse("||a|| ||b||")[0] else { panic!() };
        let which: Vec<_> = texts(inlines).into_iter().filter_map(|(_, s)| s.spoiler).collect();
        assert_eq!(which, [0, 1]);
    }

    #[test]
    fn code_is_as_long_as_it_shows() {
        for (code, after) in [("`:a:`", " :b:"), ("``a ` :b:``", ":c:"), ("```rs\n`:a:`\n```", "`"), ("`é`", "é"), ("``` a```", "```")] {
            assert_eq!(code_len(&format!("{code}{after}")), Some(code.len()), "{code}");
        }
        assert!(["`", "``` :a:", "`:a:", "``"].iter().all(|text| code_len(text).is_none()));
    }

    #[test]
    fn quotes_hold_what_messages_hold() {
        assert_eq!(lines("hi\n>>> one\n# two\n\n- three\n```\ncode\n```"), ["hi", "> one", "> h1 two", "> ", "> •0 three", "> code : \"code\""]);
        assert_eq!(lines("> ```\n> code\n> ```\nafter"), ["> code : \"code\"", "after"]);
        assert_eq!(lines("> a\n\n> b\nc"), ["> a", "", "> b", "c"]);
        assert_eq!(lines("> a\n>\n> b"), ["> a", "> ", "> b"]);
        // Not quotes: no space after the mark, or a code block's lines.
        assert_eq!(lines(">a\n>>> "), [">a", "> "]);
        assert_eq!(lines("```\n> x\n```"), ["code : \"> x\""]);
        assert_eq!(lines("a ```b``` ```\n> x\n```\n> y"), ["a ", "code : \"b\"", "code : \"> x\"", "> y"]);
    }

    #[test]
    fn marks_mean_what_they_mean_on_discord() {
        assert_eq!(lines("***a***"), ["[bi a]"]);
        assert_eq!(lines("***a** b*"), ["[bi a][i  b]"]);
        assert_eq!(lines("**a*"), ["*[i a]"]);
        assert_eq!(lines("5 * 3 * 2 = 30"), ["5 * 3 * 2 = 30"]);
        assert_eq!(lines("*a * b"), ["[i a ] b"]);
        assert_eq!(lines("snake_case_name _it_ my_var_"), ["snake_case_name [i it] my[i var]"]);
        assert_eq!(lines("__a__ ~~b~~ `*c*`"), ["[u a] [s b] [c *c*]"]);
        assert_eq!(lines("``a`b`` ` `` `"), ["[c a`b] [c ``]"]);
        assert_eq!(lines("¯\\_(ツ)_/¯ \\*no\\*"), ["¯\\_(ツ)_/¯ *no*"]);
        assert_eq!(lines("|||| ||||a||"), ["[| || ][| a]"]);
        assert_eq!(lines("||||"), ["||||"]);
    }

    #[test]
    fn masked_links_may_hide_their_preview_or_have_a_title() {
        assert_eq!(lines("[a](https://x.y) [b](<https://x.y/(z)>) [c](https://x.y/(z) \"d\")"), ["(a→https://x.y) (b→https://x.y/(z)) (c→https://x.y/(z))"]);
        assert_eq!(lines("[a [b]](https://x.y)"), ["(a [b]→https://x.y)"]);
        assert_eq!(lines("[a](x.y) [b](<https://x.y)"), ["[a](x.y) [b](<(https://x.y→https://x.y))"]);
    }

    #[test]
    fn a_message_in_plain_words() {
        let name = |i: &Inline| match i {
            Inline::User(Id(5)) => Some("@Lars".to_string()),
            Inline::Channel(Id(6)) => Some("#general".to_string()),
            _ => None,
        };
        assert_eq!(plain("hi <@5>, see <#6> <:wave:123> <a:dance:45>!", name), "hi @Lars, see #general :wave: :dance:!");
        assert_eq!(plain("he ||dies\nthere|| at the end", name), "he <spoiler> at the end");
        for same in ["a < b || c", "1 <2> 3", "||||", "<", "|", "é<ü", "<#7>", "`||a||` ``", "**bold**"] {
            assert_eq!(plain(same, name), same);
        }
    }

    #[test]
    fn a_link_with_its_address_on_the_next_line() {
        assert_eq!(lines("[x](\nhttps://a.b) `c`"), ["(x→https://a.b)", " [c c]"]);
        assert_eq!(lines("[x](\nhttps://a.b)\n**d\ne**"), ["(x→https://a.b)", "", "[b d]", "[b e]"]);
        // A heading ends with its line, and so does what's in it.
        assert_eq!(lines("# [x](\nhttps://a.b) `c`"), ["h1 [x](", "(https://a.b→https://a.b)) [c c]"]);
        assert_eq!(lines("<:a\nb:123> <t:1:\nR>"), ["<:a", "b:123> <t:1:", "R>"]);
    }

    /// Whatever is sent is only text to read: no message, however odd, may
    /// stop RustCord, lose a line or take long.
    #[test]
    fn no_message_is_too_odd_to_read() {
        const PIECES: [&str; 44] = [
            "`", "``", "```", "\n", "\n", "\n", "> ", ">>> ", ">", "# ", "### ", "-# ", "- ", "  * ", "1. ", "||", "|", "**", "*", "_", "__", "~~", "[x](", "[", "](", "https://a.b/c", ")", "(", "<", ">", "<:a:1>", "<@5>",
            "<t:1:R>", "</a b:1>", "\\", "¯\\_(ツ)_/¯", "\u{FFFC}", " ", "a", "é", "👍", "\"", "https://discord.com/channels/1/2", "@everyone",
        ];
        // (Always the same ones, so a failure can be looked at again.)
        let mut seed = 7u64;
        let mut next = |below: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };
        for _ in 0..30_000 {
            let text: String = (0..next(24) + 1).map(|_| PIECES[next(PIECES.len())]).collect();
            let read = std::panic::catch_unwind(|| (parse(&text), plain(&text, |_| None)));
            assert!(read.is_ok(), "{text:?}");
        }
    }

    #[test]
    fn a_message_of_nothing_but_marks_is_read_quickly() {
        for text in ["*".repeat(4000), "~~_".repeat(1333), "**a".repeat(1333), "||".repeat(2000), "_a ".repeat(1333), "[".repeat(4000), "`".repeat(3999), "> ".repeat(2000), "```".repeat(1333)] {
            let began = std::time::Instant::now();
            parse(&text);
            assert!(began.elapsed().as_secs() < 3, "{}", &text[..6]);
        }
    }

    #[test]
    fn discord_links_are_read_as_discord_web_reads_them() {
        assert_eq!(channel_link("https://discord.com/channels/1/2/3"), Some((Some(Id(1)), Id(2), Some(Id(3)))));
        assert_eq!(channel_link("https://canary.discordapp.com/channels/@me/2"), Some((None, Id(2), None)));
        assert_eq!(channel_link("https://discord.com/channels/1/2?foo=bar"), Some((Some(Id(1)), Id(2), None)));
        // A server alone, a page name, more after it, or another site: links.
        for url in ["https://discord.com/channels/1", "https://discord.com/channels/1/browse", "https://discord.com/channels/1/2/3/4", "https://example.com/channels/1/2", "http://discord.com/channels/1/2"] {
            assert_eq!(channel_link(url), None, "{url}");
        }
        let v = line("see https://discord.com/channels/1/2/3.");
        assert!(v.iter().any(|i| matches!(i, Inline::ChannelLink { guild: Some(Id(1)), channel: Id(2), message: Some(Id(3)), .. })));
        // A masked link stays a link.
        let v = line("[here](https://discord.com/channels/1/2/3)");
        assert!(v.iter().any(|i| matches!(i, Inline::Link { .. })));
    }

    #[test]
    fn unicode_emoji_split_out() {
        let v = line("hi 🦀🦀");
        assert_eq!(v.len(), 3);
        assert!(matches!(&v[1], Inline::Unicode { seq, .. } if seq == "🦀"));
        assert!(is_emoji_only(&parse("🦀 🦀")));
        assert!(!is_emoji_only(&parse("hi 🦀")));
    }

    fn texts(v: &[Inline]) -> Vec<(String, Style)> {
        v.iter()
            .filter_map(|i| match i {
                Inline::Text(t, s) => Some((t.clone(), s.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn bold_and_italic() {
        let v = line("a **b** *c* d");
        let t = texts(&v);
        assert_eq!(t[1].0, "b");
        assert!(t[1].1.bold);
        assert_eq!(t[3].0, "c");
        assert!(t[3].1.italic);
    }

    #[test]
    fn lone_asterisk_is_text() {
        let v = line("2*3 = 6");
        assert_eq!(v, vec![Inline::Text("2*3 = 6".into(), Style::default())]);
    }

    #[test]
    fn snake_case_not_italic() {
        let v = line("my_var_name");
        assert_eq!(v, vec![Inline::Text("my_var_name".into(), Style::default())]);
    }

    #[test]
    fn mentions_links_emoji() {
        let v = line("hi <@123> see https://x.com/a. <:wave:456> <@$789>");
        assert!(v.contains(&Inline::User(Id(123))));
        assert!(v.contains(&Inline::Game(Id(789))));
        assert!(v.iter().any(|i| matches!(i, Inline::Link { url, .. } if url == "https://x.com/a")));
        assert!(v.iter().any(|i| matches!(i, Inline::Emoji { id, .. } if *id == Id(456))));
    }

    #[test]
    fn code_block() {
        let b = parse("before\n```rust\nfn x() {}\n```\nafter");
        assert_eq!(b.len(), 3);
        assert_eq!(b[1], Block::Code { lang: "rust".into(), code: "fn x() {}".into(), quote: false, spoiler: None });
    }
}
