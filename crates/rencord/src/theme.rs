//! Vencord / BetterDiscord theme translator.
//!
//! Discord themes are CSS, and most of what they change is a set of CSS custom
//! properties (`--background-primary`, `--text-normal`, …). RustCord has no
//! CSS engine, but it can read those variables, resolve `var()`, `calc()`,
//! `hsl()` and friends, and map the results onto its native palette. The
//! font a theme names is read too (`font-family`, `--font-primary`) and
//! looked up among the PC's fonts by the app, and so is the wallpaper
//! (`--background-image`, or a picture on the page's root), which the app
//! lays behind see-through panels. What a theme paints on Discord's own
//! elements through their class names is read too (see `surfaces`), and
//! the colours of a theme that has nothing else are told by what it paints
//! most (see `palette`).
//! Layout rules (sizes, positions) can't be translated.

use std::collections::{BTreeMap, HashMap};

mod palette;
mod rules;
mod surfaces;
mod wallpaper;

use rules::{declarations, declarations_flagged, each_rule, Rule};

pub type Rgba = [u8; 4];

/// (slot, human label, CSS variables in priority order). Discord's own
/// variables come first; after them, what ClearVision (`--main-color`,
/// `--normal-text`, …) and NotAnotherAnimeTheme (`--main-theme-color`) name
/// their colours, as most of their look is set through Discord's class
/// names; `--text-brand`, Discord's brand-coloured text, is the accent's last
/// resort (Translucence's accent is only there). The message slot has no
/// variable of Discord's: only a theme's rules for Discord's classes set it.
/// A theme that sets no colour for cards gives them its menus'.
pub const SLOTS: &[(&str, &str, &[&str])] = &[
    ("bg_primary", "Chat background", &["--background-primary", "--background-base-lower", "--bg-base-primary"]),
    ("bg_secondary", "Channel list", &["--background-secondary", "--background-base-lowest", "--bg-base-secondary"]),
    ("bg_secondary_alt", "User panel", &["--background-secondary-alt", "--bg-base-tertiary"]),
    ("bg_tertiary", "Server list", &["--background-tertiary", "--background-base-lowest", "--bg-base-tertiary"]),
    ("bg_floating", "Menus & popups", &["--background-floating", "--background-surface-high", "--bg-surface-overlay"]),
    ("surface_high", "Cards & profiles", &["--background-surface-high"]),
    ("bg_hover", "Hovered item", &["--background-modifier-hover", "--bg-mod-faint", "--background-mod-normal", "--background-mod-subtle"]),
    ("bg_selected", "Selected item", &["--background-modifier-selected", "--bg-mod-strong", "--background-mod-strong"]),
    ("bg_message_hover", "Hovered message", &["--background-message-hover"]),
    ("bg_mentioned", "Mentioned message", &["--background-mentioned"]),
    ("bg_message", "Message", &[]),
    ("bg_card", "Embeds", &["--card-background-default"]),
    ("input_bg", "Message box", &["--channeltextarea-background", "--input-background", "--input-background-default", "--bg-base-secondary"]),
    ("text_normal", "Text", &["--text-normal", "--text-default", "--normal-text"]),
    ("text_muted", "Muted text", &["--text-muted", "--muted-text"]),
    ("header_primary", "Headings", &["--header-primary", "--text-strong"]),
    ("header_secondary", "Subheadings", &["--header-secondary", "--text-subtle"]),
    ("channel_default", "Unselected channels", &["--channels-default"]),
    ("border_subtle", "Borders", &["--border-subtle", "--border-faint"]),
    ("interactive_normal", "Channel names", &["--interactive-normal", "--interactive-icon-default"]),
    ("interactive_hover", "Hovered channel", &["--interactive-hover", "--interactive-icon-hover"]),
    ("interactive_active", "Selected channel", &["--interactive-active", "--interactive-icon-active"]),
    ("interactive_muted", "Muted channel", &["--interactive-muted"]),
    ("text_link", "Links", &["--text-link", "--main-color"]),
    ("accent", "Accent", &["--brand-experiment", "--brand-500", "--bg-brand", "--brand-experiment-500", "--main-color", "--main-theme-color", "--text-brand"]),
    ("danger", "Danger", &["--status-danger", "--text-danger", "--red-400", "--danger-color"]),
];

#[derive(Clone, Debug, Default)]
pub struct Palette(pub BTreeMap<&'static str, Rgba>);

impl Palette {
    pub fn get(&self, slot: &str) -> Option<Rgba> {
        self.0.get(slot).copied()
    }
}

#[derive(Clone, Debug)]
pub struct Mapped {
    pub slot: &'static str,
    pub label: &'static str,
    pub variable: String,
    pub color: Rgba,
}

#[derive(Clone, Debug, Default)]
pub struct Translation {
    pub palette: Palette,
    pub mapped: Vec<Mapped>,
    pub variables_found: usize,
    pub warnings: Vec<String>,
    pub fonts: Fonts,
    /// The picture the theme lays behind everything: an https:// link, or the
    /// picture itself (`data:image/…;base64,…`).
    pub wallpaper: Option<String>,
    /// The theme puts its wallpaper on the page's root and lays its own
    /// see-through surfaces over it (Translucence, NotAnotherAnimeTheme):
    /// the server list's, channel list's and chat's slots are what each
    /// shows over the wallpaper, alpha kept, and the user panel's, message
    /// box's, messages', menus' and embeds' lie on one of those. False: the
    /// surfaces' alpha means nothing (RustCord makes them see-through itself).
    pub see_through: bool,
    /// The theme clears the page's own background and lays no wallpaper on
    /// it (Discord Mica and other themes made for BetterDiscord's and
    /// Vesktop's transparent window): the system's backdrop is to show
    /// wherever its surfaces let it through, and their alpha is kept.
    pub clear_window: bool,
    /// What the theme's `backdrop-filter` does to the wallpaper behind its
    /// panels.
    pub backdrop: Backdrop,
}

/// A `backdrop-filter`'s share RustCord can copy: the wallpaper behind the
/// panels never moves, so the filter is applied to the picture once, when
/// it loads, instead of every frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Backdrop {
    /// `blur()`: the Gaussian's standard deviation, in CSS pixels.
    pub blur: f32,
    /// `saturate()` and `brightness()`, 1 = unchanged.
    pub saturate: f32,
    pub brightness: f32,
}

impl Default for Backdrop {
    fn default() -> Self {
        Self { blur: 0.0, saturate: 1.0, brightness: 1.0 }
    }
}

impl Backdrop {
    /// Leaves the picture as it is.
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }
}

/// What a BetterDiscord theme's opening comment says about it (`@name`,
/// `@author`, `@description`, `@version`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub name: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub version: Option<String>,
}

/// How far into a file its header is looked for, and how long one of its
/// values may be.
const META_BYTES: usize = 8192;
const META_VALUE_CHARS: usize = 300;

/// The theme's header, from the comment the file opens with. Empty for a file
/// without one (QuickCSS, most Vencord themes).
pub fn meta(css: &str) -> Meta {
    let mut m = Meta::default();
    let head = css.trim_start_matches('\u{feff}').trim_start();
    let Some(body) = head.strip_prefix("/*") else { return m };
    let mut cut = body.find("*/").unwrap_or(body.len()).min(META_BYTES);
    while !body.is_char_boundary(cut) {
        cut -= 1;
    }
    for line in body[..cut].lines() {
        let Some(rest) = line.trim().trim_start_matches('*').trim().strip_prefix('@') else { continue };
        let (key, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let value: String = value.trim().chars().take(META_VALUE_CHARS).collect();
        if value.is_empty() {
            continue;
        }
        let slot = match key {
            "name" => &mut m.name,
            "author" => &mut m.author,
            "description" => &mut m.description,
            "version" => &mut m.version,
            _ => continue,
        };
        slot.get_or_insert(value);
    }
    m
}

/// URLs from `@import` rules, for the client to fetch and prepend.
pub fn extract_imports(css: &str) -> Vec<String> {
    let css = strip_comments(css);
    let mut out = Vec::new();
    for part in css.split("@import").skip(1) {
        let part = part.trim_start();
        let rest = part.strip_prefix("url(").unwrap_or(part).trim_start();
        let quote = rest.chars().next();
        let url: String = match quote {
            Some(q @ ('"' | '\'')) => rest[1..].chars().take_while(|c| *c != q).collect(),
            _ => rest.chars().take_while(|c| !matches!(c, ')' | ';' | ' ')).collect(),
        };
        // https only: a plain-http theme could be swapped by anyone on the network.
        if url.starts_with("https://") {
            out.push(url);
        }
    }
    out
}

/// [`translate_for`] RustCord's default base theme, Dark.
pub fn translate(css: &str) -> Translation {
    translate_for(css, "dark")
}

/// The theme's colours over `base`, RustCord's base theme ("dark", "ash",
/// "onyx" or "light"): where a theme gives each of Discord's themes colours
/// of their own, the base's are used.
pub fn translate_for(css: &str, base: &str) -> Translation {
    let css = strip_comments(css);
    let class = base_class(base);
    let mut rules = rules::parse(&css, None);
    let mut vars = collect_vars(&rules, class);
    if css.contains("style(--") {
        // (A theme with switches, `--panel-blur: off`, asks for them in
        // `@container style(--panel-blur: on)`: what is off stays out.)
        rules = rules::parse(&css, Some(&vars));
        vars = collect_vars(&rules, class);
    }
    let variables_found = vars.len();
    // Discord's own `:root` sets it (Accessibility → Saturation), and themes
    // scale their colours' saturation by it without a fallback.
    vars.entry("--saturation-factor".into()).or_insert_with(|| "1".into());
    let mut t = Translation { variables_found, fonts: collect_fonts(&rules, &vars), wallpaper: wallpaper::named(&vars), ..Default::default() };

    for (slot, label, candidates) in SLOTS {
        for var in *candidates {
            let Some(raw) = vars.get(*var) else { continue };
            let resolved = resolve(raw, &vars, 0);
            match parse_color(&resolved) {
                Some(color) => {
                    t.palette.0.insert(slot, color);
                    t.mapped.push(Mapped { slot, label, variable: var.to_string(), color });
                    break;
                }
                None => t.warnings.push(format!("{var}: couldn't read \"{}\" as a color", raw.trim())),
            }
        }
    }
    surfaces::translate(&rules, class, &vars, &mut t);
    if t.wallpaper.is_none() {
        // (Laid on elements RustCord can't follow: known by its name.)
        t.wallpaper = wallpaper::guessed(&css, &vars);
        t.clear_window &= t.wallpaper.is_none();
    }
    palette::infer(&rules, class, &vars, &mut t);
    layout_warnings(&vars, &mut t.warnings);
    t
}

/// A theme's own settings for sizes (`--app-margin: 24px`,
/// `--message-radius: 18px`): listed with what couldn't be translated, as
/// RustCord draws its own layout.
fn layout_warnings(vars: &HashMap<String, String>, warnings: &mut Vec<String>) {
    const WORDS: [&str; 5] = ["margin", "radius", "padding", "spacing", "gap"];
    const ENDS: [&str; 3] = ["-width", "-height", "-size"];
    let mut found: Vec<(&String, String)> = vars
        .iter()
        .filter(|(name, _)| WORDS.iter().any(|w| name.contains(w)) || ENDS.iter().any(|e| name.ends_with(e)))
        .map(|(name, value)| (name, resolve(value, vars, 0)))
        .filter(|(_, value)| !value.trim().is_empty() && parse_color(value).is_none())
        .collect();
    found.sort();
    for (name, value) in found {
        warnings.push(format!("{name}: \"{}\" is layout, which Discord Obsidian draws its own way", value.trim()));
    }
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Whether a rule is for the page itself, dark or either: one of its
/// alternatives names the page's root or a theme class in its last part
/// (`.theme-dark .sidebar_pog62O` is for the channel list), and no light
/// theme there (`.theme-dark .layer_1Ixpg3 .theme-light` is a light island).
fn is_root_like(selector: &str) -> bool {
    let lower = selector.to_ascii_lowercase();
    rules::split_top(&lower, |c| c == ',').into_iter().any(|alt| {
        let Some(last) = surfaces::compounds(alt).and_then(|parts| parts.last().copied()) else { return false };
        let named = |k: &str| last.match_indices(k).any(|(i, _)| {
            // (`body` isn't `.modalbody_1a2b3c`, nor `#app-mount` a longer name.)
            let before = last[..i].chars().next_back();
            let after = last[i + k.len()..].chars().next();
            let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            !(k.starts_with(char::is_alphabetic) && (word(before) || matches!(before, Some('.' | '#')))) && !word(after)
        });
        let dark = [":root", "html", "body", ".theme-dark", ".theme-darker", ".theme-midnight", ".visual-refresh", "#app-mount"].iter().any(|k| named(k)) || last == "*" || last.starts_with(".appmount_");
        dark && (!named(".theme-light") || named(".theme-dark"))
    })
}

/// The class Discord's web client gives the page for a RustCord base theme
/// (see `style::PRESETS`: Discord's Dark is `.theme-darker`).
fn base_class(base: &str) -> &'static str {
    match base {
        "ash" => "theme-dark",
        "onyx" => "theme-midnight",
        "light" => "theme-light",
        _ => "theme-darker",
    }
}

/// Whether a rule is for the page under the base theme whose class is
/// `class`: one of its selector's alternatives ends on that class (the
/// last one counts: `.theme-dark .theme-light` is a light island in a dark
/// page), or names no theme class and is the page's root.
fn for_base(selector: &str, class: &str) -> bool {
    let s = selector.to_ascii_lowercase().replace(":is(", ",").replace(":where(", ",").replace(')', ",");
    s.split(',').any(|alt| match alt.rfind(".theme-") {
        Some(i) => {
            let name = &alt[i + 1..];
            let end = name.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).unwrap_or(name.len());
            &name[..end] == class
        }
        None => [":root", "html", "body", ".visual-refresh"].iter().any(|k| alt.contains(k)),
    })
}

/// Custom properties declared in root-like rule blocks. Later wins. Every
/// dark rule counts (a theme made for one dark theme colours them all), and
/// then the rules for the base theme, whose class is `class`, are laid over
/// them in their order, so QuickCSS's `:root` still comes last.
fn collect_vars(css: &[Rule], class: &str) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    let mut take = |body: &str| {
        for (name, value) in declarations(body).filter(|(name, _)| name.starts_with("--")) {
            vars.insert(name.to_string(), value.to_string());
        }
    };
    each_rule(css, |selector, body| {
        if is_root_like(selector) {
            take(body);
        }
    });
    each_rule(css, |selector, body| {
        if for_base(selector, class) {
            take(body);
        }
    });
    vars
}

/// The fonts a theme asks for, as `font-family` lists in CSS order, before
/// anything is looked up. Empty: RustCord's own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fonts {
    /// The text font.
    pub text: Vec<String>,
    /// Code blocks and `inline code` (`--font-code`).
    pub code: Vec<String>,
}

/// The theme's fonts. `* { font-family }` sets every element's font and
/// wins; then `--font-primary` (`--font-display` without it), the one
/// Discord's own rules use; a `font-family` on `html`, `body` or `:root` comes
/// last, as Discord's rules set most elements' font over it.
fn collect_fonts(css: &[Rule], vars: &HashMap<String, String>) -> Fonts {
    let (mut every, mut root) = (None, None);
    each_rule(css, |selector, body| {
        let every_element = selector.split(',').map(str::trim).any(|s| s == "*" || s.ends_with(" *"));
        if !every_element && !is_root_like(selector) {
            return;
        }
        for (_, value) in declarations(body).filter(|(name, _)| name.eq_ignore_ascii_case("font-family")) {
            *(if every_element { &mut every } else { &mut root }) = Some(value.to_string());
        }
    });
    let var = |names: &[&str]| names.iter().find_map(|n| vars.get(*n)).cloned();
    let list = |value: Option<String>| value.map(|v| families(&resolve(&v, vars, 0))).unwrap_or_default();
    Fonts { text: list(every.or_else(|| var(&["--font-primary", "--font-display", "--font"])).or(root)), code: list(var(&["--font-code", "--code-font"])) }
}

/// `"Fira Sans", Arial, sans-serif` → its families, unquoted. At most 16,
/// each at most 64 bytes long (a font's name, not a paragraph).
fn families(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |name: &str| {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if !name.is_empty() && name.len() <= 64 && out.len() < 16 {
            out.push(name);
        }
    };
    let (mut current, mut quote) = (String::new(), None);
    for c in list.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, ',') => {
                push(&current);
                current.clear();
            }
            (None, c) => current.push(c),
        }
    }
    push(&current);
    out
}

/// Index of the ')' matching the '(' just before `start`.
fn matching_paren(s: &str, start: usize) -> Option<usize> {
    let mut depth = 1;
    for (i, c) in s[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(start + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// A resolved value longer than this is cut off: a theme whose variables
/// expand into each other many times over can't eat the memory.
const MAX_RESOLVED: usize = 4096;

/// Most `var()`s one value may substitute, counting those inside the
/// variables it uses: variables that fan out into each other (ten uses of the
/// next, twelve deep) would otherwise take hours while staying short.
const MAX_SUBSTITUTIONS: u32 = 2000;

/// Substitute `var(--x, fallback)` recursively. A variable that (through
/// others) refers to itself, nesting deeper than 12, or a value that needs
/// more than [`MAX_SUBSTITUTIONS`] resolves to nothing, as in a browser: a
/// theme can't make this loop or grow without end.
fn resolve(value: &str, vars: &HashMap<String, String>, depth: u8) -> String {
    let mut budget = MAX_SUBSTITUTIONS;
    resolve_in(value, vars, depth, &mut Vec::new(), &mut budget)
}

fn resolve_in<'a>(value: &str, vars: &'a HashMap<String, String>, depth: u8, stack: &mut Vec<&'a str>, budget: &mut u32) -> String {
    if depth > 12 {
        return String::new();
    }
    let mut out = value.to_string();
    while let Some(pos) = out.find("var(") {
        if out.len() > MAX_RESOLVED || *budget == 0 {
            return String::new();
        }
        *budget -= 1;
        let inner_start = pos + 4;
        let Some(end) = matching_paren(&out, inner_start) else { break };
        let inner = &out[inner_start..end];
        // Split at the first top-level comma.
        let mut level = 0;
        let mut split = None;
        for (i, c) in inner.char_indices() {
            match c {
                '(' => level += 1,
                ')' => level -= 1,
                ',' if level == 0 => {
                    split = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let (name, fallback) = match split {
            Some(i) => (inner[..i].trim(), Some(inner[i + 1..].trim())),
            None => (inner.trim(), None),
        };
        let replacement = match vars.get_key_value(name) {
            Some(_) if stack.iter().any(|s| *s == name) => String::new(),
            Some((key, v)) => {
                stack.push(key.as_str());
                let r = resolve_in(v, vars, depth + 1, stack, budget);
                stack.pop();
                r
            }
            None => fallback.map(|f| resolve_in(f, vars, depth + 1, stack, budget)).unwrap_or_default(),
        };
        out.replace_range(pos..=end, &replacement);
    }
    out
}

/// Evaluate every `calc(...)` in `s` to a plain number (keeping `%`/`deg`).
fn eval_calcs(s: &str) -> String {
    let mut out = s.to_string();
    while let Some(pos) = out.find("calc(") {
        let Some(end) = matching_paren(&out, pos + 5) else { break };
        let inner = out[pos + 5..end].to_string();
        let replacement = match Calc::new(&inner).eval() {
            Some((v, unit)) => format!("{v}{unit}"),
            None => inner,
        };
        out.replace_range(pos..=end, &replacement);
    }
    out
}

struct Calc<'a> {
    s: &'a [u8],
    i: usize,
    /// How many parentheses deep the parser is (it recurses per level).
    depth: u8,
}

impl<'a> Calc<'a> {
    fn new(s: &'a str) -> Self {
        Self { s: s.as_bytes(), i: 0, depth: 0 }
    }

    fn eval(mut self) -> Option<(f64, &'static str)> {
        let v = self.expr()?;
        self.ws();
        (self.i == self.s.len()).then_some(v)
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn expr(&mut self) -> Option<(f64, &'static str)> {
        let (mut v, mut unit) = self.term()?;
        loop {
            self.ws();
            let Some(&op) = self.s.get(self.i) else { return Some((v, unit)) };
            if op != b'+' && op != b'-' {
                return Some((v, unit));
            }
            self.i += 1;
            let (r, u) = self.term()?;
            v = if op == b'+' { v + r } else { v - r };
            if unit.is_empty() {
                unit = u;
            }
        }
    }

    fn term(&mut self) -> Option<(f64, &'static str)> {
        let (mut v, mut unit) = self.factor()?;
        loop {
            self.ws();
            let Some(&op) = self.s.get(self.i) else { return Some((v, unit)) };
            if op != b'*' && op != b'/' {
                return Some((v, unit));
            }
            self.i += 1;
            let (r, u) = self.factor()?;
            v = if op == b'*' { v * r } else if r != 0.0 { v / r } else { return None };
            if unit.is_empty() {
                unit = u;
            }
        }
    }

    fn factor(&mut self) -> Option<(f64, &'static str)> {
        self.ws();
        if self.s.get(self.i) == Some(&b'(') {
            // No real theme nests this far; a hostile one mustn't run the
            // stack out.
            if self.depth >= 32 {
                return None;
            }
            self.i += 1;
            self.depth += 1;
            let v = self.expr()?;
            self.depth -= 1;
            self.ws();
            if self.s.get(self.i) != Some(&b')') {
                return None;
            }
            self.i += 1;
            return Some(v);
        }
        let start = self.i;
        if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            self.i += 1;
        }
        let num: f64 = std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()?;
        let unit_start = self.i;
        while self.i < self.s.len() && (self.s[self.i].is_ascii_alphabetic() || self.s[self.i] == b'%') {
            self.i += 1;
        }
        let unit = match &self.s[unit_start..self.i] {
            b"%" => "%",
            b"deg" => "deg",
            _ => "",
        };
        Some((num, unit))
    }
}

/// The CSS named colours themes use for their text and panels.
const NAMED_COLORS: &[(&str, [u8; 3])] = &[
    ("white", [255, 255, 255]),
    ("black", [0, 0, 0]),
    ("lightgray", [211, 211, 211]),
    ("lightgrey", [211, 211, 211]),
    ("silver", [192, 192, 192]),
    ("darkgray", [169, 169, 169]),
    ("darkgrey", [169, 169, 169]),
    ("gray", [128, 128, 128]),
    ("grey", [128, 128, 128]),
    ("dimgray", [105, 105, 105]),
    ("dimgrey", [105, 105, 105]),
    ("gainsboro", [220, 220, 220]),
    ("whitesmoke", [245, 245, 245]),
    ("red", [255, 0, 0]),
    ("green", [0, 128, 0]),
    ("blue", [0, 0, 255]),
    ("yellow", [255, 255, 0]),
    ("orange", [255, 165, 0]),
    ("purple", [128, 0, 128]),
    ("pink", [255, 192, 203]),
    ("aqua", [0, 255, 255]),
    ("cyan", [0, 255, 255]),
    ("lime", [0, 255, 0]),
    ("navy", [0, 0, 128]),
    ("teal", [0, 128, 128]),
    ("maroon", [128, 0, 0]),
    ("olive", [128, 128, 0]),
    ("fuchsia", [255, 0, 255]),
    ("magenta", [255, 0, 255]),
    ("crimson", [220, 20, 60]),
    ("gold", [255, 215, 0]),
    ("coral", [255, 127, 80]),
    ("salmon", [250, 128, 114]),
    ("indigo", [75, 0, 130]),
    ("violet", [238, 130, 238]),
    ("brown", [165, 42, 42]),
    ("rebeccapurple", [102, 51, 153]),
];

/// Parse a CSS color. Supports hex, rgb[a](), hsl[a]() (both comma and space
/// syntax, with `/ alpha`, and relative colours: `hsl(from #2780e6 h s l / .5)`)
/// and a few keywords.
pub fn parse_color(input: &str) -> Option<Rgba> {
    parse_color_in(input, 0)
}

/// [`parse_color`], `depth` relative colours deep.
fn parse_color_in(input: &str, depth: u8) -> Option<Rgba> {
    // Longer than any colour is written: not worth the parsing.
    if input.len() > 1024 || depth > 4 {
        return None;
    }
    let lower = input.trim().to_ascii_lowercase();
    if let Some(relative) = relative_color(&lower, depth) {
        return relative;
    }
    let s = eval_calcs(&lower);
    let s = s.trim();

    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    if s == "transparent" {
        return Some([0, 0, 0, 0]);
    }
    if let Some((_, [r, g, b])) = NAMED_COLORS.iter().find(|(name, _)| *name == s) {
        return Some([*r, *g, *b, 255]);
    }

    let open = s.find('(')?;
    let func = &s[..open];
    let close = s.rfind(')')?;
    // (None when that `)` comes before the `(`.)
    let inside = s.get(open + 1..close)?;
    let args: Vec<&str> = inside
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|a| !a.is_empty())
        .collect();
    if args.len() < 3 {
        return None;
    }
    let alpha = match args.get(3) {
        Some(a) => parse_alpha(a)?,
        None => 255,
    };

    match func {
        "rgb" | "rgba" => {
            let ch = |a: &str| -> Option<u8> {
                Some(if let Some(p) = a.strip_suffix('%') {
                    (p.parse::<f64>().ok()? * 2.55).round().clamp(0.0, 255.0) as u8
                } else {
                    a.parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8
                })
            };
            Some([ch(args[0])?, ch(args[1])?, ch(args[2])?, alpha])
        }
        "hsl" | "hsla" => {
            let h = args[0]
                .trim_end_matches("deg")
                .parse::<f64>()
                .ok()?;
            let pct = |a: &str| a.trim_end_matches('%').parse::<f64>().ok().map(|v| (v / 100.0).clamp(0.0, 1.0));
            let (r, g, b) = hsl_to_rgb(h, pct(args[1])?, pct(args[2])?);
            Some([r, g, b, alpha])
        }
        _ => None,
    }
}

/// CSS's relative colour syntax, which ClearVision writes every colour in:
/// `hsl(from <colour> h calc(1 * s) l / alpha)`, where the letters stand
/// for the channels of the colour after `from`. `None`: not that syntax
/// (`Some(None)`: that syntax, but not a colour RustCord can read).
fn relative_color(s: &str, depth: u8) -> Option<Option<Rgba>> {
    let open = s.find('(')?;
    let func = s[..open].trim();
    if !matches!(func, "hsl" | "hsla" | "rgb" | "rgba") {
        return None;
    }
    let close = matching_paren(s, open + 1)?;
    let rest = s[open + 1..close].trim_start().strip_prefix("from")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    // The colour it starts from: a function to its ')', or one word.
    let origin_end = match rest.find(|c: char| c.is_whitespace() || c == '(') {
        Some(i) if rest[i..].starts_with('(') => matching_paren(rest, i + 1).map_or(rest.len(), |end| end + 1),
        Some(i) => i,
        None => rest.len(),
    };
    Some(parse_color_in(&rest[..origin_end], depth + 1).and_then(|[r, g, b, a]| {
        let alpha = a as f64 / 255.0;
        let channels: [(&str, f64); 4] = if func.starts_with("hsl") {
            let (h, sat, l) = rgb_to_hsl(r, g, b);
            [("h", h), ("s", sat * 100.0), ("l", l * 100.0), ("alpha", alpha)]
        } else {
            [("r", r as f64), ("g", g as f64), ("b", b as f64), ("alpha", alpha)]
        };
        let mut filled = fill_channels(&rest[origin_end..], &channels);
        // (Without its own alpha, the colour keeps the one it started from.)
        if !filled.contains('/') {
            filled.push_str(&format!(" / {alpha}"));
        }
        parse_color_in(&format!("{func}({filled})"), depth + 1)
    }))
}

/// `channels`' letters in `s` replaced by their values (whole words only:
/// the `deg` of `30deg` and `calc` stay).
fn fill_channels(s: &str, channels: &[(&str, f64)]) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let after_number = out.ends_with(|p: char| p.is_ascii_alphanumeric() || p == '.' || p == '%');
        if c.is_ascii_alphabetic() && !after_number {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).unwrap_or(rest.len());
            let word = &rest[..end];
            match channels.iter().find(|(name, _)| *name == word) {
                Some((_, v)) => out.push_str(&format!("{}", (v * 1000.0).round() / 1000.0)),
                None => out.push_str(word),
            }
            rest = &rest[end..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// (hue in degrees, saturation 0–1, lightness 0–1).
fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn parse_alpha(a: &str) -> Option<u8> {
    let v = match a.strip_suffix('%') {
        Some(p) => p.parse::<f64>().ok()? / 100.0,
        None => a.parse::<f64>().ok()?,
    };
    Some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn parse_hex(hex: &str) -> Option<Rgba> {
    // (A theme can write anything here: `hex` is only cut between letters
    // when each is one byte.)
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|d| d * 17);
    let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match hex.len() {
        3 => Some([digit(0)?, digit(1)?, digit(2)?, 255]),
        4 => Some([digit(0)?, digit(1)?, digit(2)?, digit(3)?]),
        6 => Some([pair(0)?, pair(2)?, pair(4)?, 255]),
        8 => Some([pair(0)?, pair(2)?, pair(4)?, pair(6)?]),
        _ => None,
    }
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 360.0;
    if s == 0.0 {
        let v = (l * 255.0).round() as u8;
        return (v, v, v);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f64| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let c = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    (c(hue(h + 1.0 / 3.0)), c(hue(h)), c(hue(h - 1.0 / 3.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("#11223380"), Some([0x11, 0x22, 0x33, 0x80]));
        assert_eq!(parse_color("rgba(10, 20, 30, 0.5)"), Some([10, 20, 30, 128]));
        assert_eq!(parse_color("rgb(10 20 30 / 50%)"), Some([10, 20, 30, 128]));
        assert_eq!(parse_color("hsl(0, 100%, 50%)"), Some([255, 0, 0, 255]));
        assert_eq!(parse_color("hsl(220 calc(1*7.7%) 22.9% / 1)"), Some([54, 57, 63, 255]));
    }

    #[test]
    fn hostile_values_are_given_up_on() {
        // Variables that fan out while staying empty: 10^12 substitutions
        // without the budget.
        let mut vars: HashMap<String, String> =
            (0..12).map(|i| (format!("--e{i}"), format!("var(--e{}) ", i + 1).repeat(10).trim().to_string())).collect();
        vars.insert("--e12".into(), String::new());
        let started = std::time::Instant::now();
        assert_eq!(resolve("var(--e0)", &vars, 0).trim(), "");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        // Parentheses nested past what the stack would hold.
        let deep = format!("calc({}1{})", "(".repeat(200), ")".repeat(200));
        assert_eq!(parse_color(&deep), None);
        assert_eq!(Calc::new(&format!("{}1{}", "(".repeat(100), ")".repeat(100))).eval(), None);
        assert_eq!(parse_color(&format!("calc({}1{})", "(".repeat(100_000), ")".repeat(100_000))), None);
    }

    #[test]
    fn self_referring_and_exploding_variables_resolve_quickly() {
        let vars: HashMap<String, String> = [
            ("--loop", "var(--loop)"),
            ("--a", "var(--b)"),
            ("--b", "var(--a) red"),
            ("--x0", "var(--x1) var(--x1) var(--x1) var(--x1)"),
            ("--x1", "var(--x2) var(--x2) var(--x2) var(--x2)"),
            ("--x2", "var(--x3) var(--x3) var(--x3) var(--x3)"),
            ("--x3", "var(--x4) var(--x4) var(--x4) var(--x4)"),
            ("--x4", "var(--x5) var(--x5) var(--x5) var(--x5)"),
            ("--x5", "var(--x6) var(--x6) var(--x6) var(--x6)"),
            ("--x6", "#123456"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let started = std::time::Instant::now();
        assert_eq!(resolve("var(--loop)", &vars, 0), "");
        assert_eq!(resolve("var(--a)", &vars, 0).trim(), "red");
        assert!(resolve("var(--x0)", &vars, 0).len() <= MAX_RESOLVED + 64);
        assert_eq!(resolve("var(--missing, blue)", &vars, 0), "blue");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // The one-liner from the audit no longer hangs.
        let t = translate(":root{--background-primary: var(--background-primary)}");
        assert!(t.variables_found >= 1);
        assert!(extract_imports("@import url('http://evil.example/x.css');").is_empty());
    }

    #[test]
    fn translates_vencord_style_theme() {
        let css = r#"
            @import url("https://example.com/base.css");
            /* comment { --background-primary: red; } */
            :root { --saturation-factor: 1; --primary-630-hsl: 220 calc(var(--saturation-factor, 1)*7.7%) 22.9%; }
            .theme-dark {
                --background-primary: hsl(var(--primary-630-hsl) / 1) !important;
                --text-normal: #e0e0e0;
                --brand-experiment: var(--my-accent, #ff00ff);
            }
            .theme-light { --background-secondary: #ffffff; }
            @media (min-width: 10px) { :root { --background-tertiary: rgb(1,2,3); } }
        "#;
        assert_eq!(extract_imports(css), vec!["https://example.com/base.css"]);
        let t = translate(css);
        assert_eq!(t.palette.get("bg_primary"), Some([54, 57, 63, 255]));
        assert_eq!(t.palette.get("text_normal"), Some([0xe0, 0xe0, 0xe0, 255]));
        assert_eq!(t.palette.get("accent"), Some([255, 0, 255, 255]));
        assert_eq!(t.palette.get("bg_tertiary"), Some([1, 2, 3, 255]));
        assert_eq!(t.palette.get("bg_secondary"), None, "light-only rules are ignored");
        assert_eq!(t.fonts, Fonts::default(), "no font named");
    }

    #[test]
    fn a_colour_with_its_brackets_the_wrong_way_round_is_none() {
        assert_eq!(parse_color(")("), None);
        assert_eq!(parse_color("1, 2, 3) rgb("), None);
        // (An open bracket takes what follows it along, as in a browser.)
        let t = translate(":root { --background-secondary: #112233; --background-primary: )(; }");
        assert_eq!(t.palette.get("bg_primary"), None);
        assert_eq!(t.palette.get("bg_secondary"), Some([0x11, 0x22, 0x33, 255]));
    }

    #[test]
    fn a_hex_colour_with_other_letters_is_none() {
        // As long as a colour in bytes, but cut inside a letter.
        for hex in ["#\u{e9}1", "#1\u{e9}1", "#1\u{20ac}\u{20ac}1", "#+1+1+1"] {
            assert_eq!(parse_color(hex), None, "{hex}");
        }
        // The rest of the theme still counts.
        let css = ":root { --background-primary: #1\u{e9}111; --background-secondary: #112233; }";
        let t = translate(css);
        assert_eq!(t.palette.get("bg_primary"), None);
        assert_eq!(t.palette.get("bg_secondary"), Some([0x11, 0x22, 0x33, 255]));
    }

    #[test]
    fn relative_colours() {
        // ClearVision's way: the origin's channels through calc().
        assert_eq!(parse_color("hsl(from #2780e6 h calc(1 * s) l/alpha)"), parse_color("#2780e6"));
        assert_eq!(parse_color("hsl(from #2780e6 h s l / .5)").map(|c| c[3]), Some(128));
        assert_eq!(parse_color("rgb(from rgba(0, 0, 0, 0.4) r g b)"), Some([0, 0, 0, 102]));
        assert_eq!(parse_color("rgb(from #102030 calc(r + 1) g b / 1)"), Some([0x11, 0x20, 0x30, 255]));
        assert_eq!(parse_color("hsl(from hsl(from #fff h s l) h s calc(l - 50))"), Some([128, 128, 128, 255]));
        // The `deg` of a number isn't a channel.
        assert_eq!(parse_color("hsl(from #000 120deg 100 50)"), Some([0, 255, 0, 255]));
        assert_eq!(parse_color("hsl(from nonsense h s l)"), None);
        // Letters that grow into long numbers stop at the length limit.
        assert_eq!(parse_color(&format!("hsl(from #2780e6 {})", "s ".repeat(400))), None);
        let nested = format!("{}#fff{}", "hsl(from ".repeat(50), " h s l)".repeat(50));
        assert_eq!(parse_color(&nested), None);
    }

    #[test]
    fn translates_clearvision() {
        // Its settings file and the shape of its main.css.
        let css = r#"
            :root {
              --main-color: #8728e6;
              --danger-color: #982929;
              --background-image: url(https://example.com/wall.jpg);
            }
            :root { --hsl-main-color: hsl(from var(--main-color) h calc(var(--saturation-factor, 1) * s) l/alpha); }
            :is(.theme-dark,.theme-light .theme-dark) { --normal-text: #d8d8db; --muted-text: #aeaeb4; }
            :is(.theme-light,.theme-dark):is(.theme-light,.theme-dark) {
              --text-default: hsl(from var(--normal-text) h calc(var(--saturation-factor, 1) * s) l/alpha);
              --text-link: var(--hsl-main-color);
            }
        "#;
        let t = translate(css);
        assert_eq!(t.palette.get("accent"), Some([0x87, 0x28, 0xe6, 255]));
        assert_eq!(t.palette.get("text_link"), Some([0x87, 0x28, 0xe6, 255]));
        assert_eq!(t.palette.get("danger"), Some([0x98, 0x29, 0x29, 255]));
        assert_eq!(t.palette.get("text_normal"), Some([0xd8, 0xd8, 0xdb, 255]));
        assert_eq!(t.palette.get("text_muted"), Some([0xae, 0xae, 0xb4, 255]));
        assert_eq!(t.wallpaper.as_deref(), Some("https://example.com/wall.jpg"));
    }

    #[test]
    fn the_base_themes_own_colours_win() {
        // ClearVision's shape: one rule per Discord theme, Onyx's last.
        let css = r#"
            :is(.theme-light,.theme-dark .theme-light) { --normal-text: #111111; }
            :is(.theme-dark,.theme-light .theme-dark) { --normal-text: #aaaaaa; }
            :is(.theme-darker,.theme-light .theme-darker) { --normal-text: #bbbbbb; }
            :is(.theme-midnight,.theme-light .theme-midnight) { --normal-text: #cccccc; }
        "#;
        let text = |base: &str| translate_for(css, base).palette.get("text_normal");
        assert_eq!(text("dark"), Some([0xbb, 0xbb, 0xbb, 255]));
        assert_eq!(text("ash"), Some([0xaa, 0xaa, 0xaa, 255]));
        assert_eq!(text("onyx"), Some([0xcc, 0xcc, 0xcc, 255]));
        // A theme for one dark theme still colours the others, and QuickCSS's
        // :root after it wins.
        let only_ash = ".theme-dark { --text-normal: #aaaaaa; --accent-x: 1 }";
        assert_eq!(translate_for(only_ash, "onyx").palette.get("text_normal"), Some([0xaa, 0xaa, 0xaa, 255]));
        let quick = format!("{only_ash}\n:root {{ --text-normal: #123456; }}");
        assert_eq!(translate_for(&quick, "ash").palette.get("text_normal"), Some([0x12, 0x34, 0x56, 255]));
    }

    #[test]
    fn wallpapers_are_https_pictures_only() {
        let wall = |css: &str| translate(css).wallpaper;
        assert_eq!(wall(r#":root { --background-image: url("https://a.example/b c.png"); }"#), None);
        assert_eq!(wall(":root { --background-image: url('http://a.example/b.png'); }"), None);
        assert_eq!(wall(":root { --background-image: none; }"), None);
        assert_eq!(wall(":root { --bg: url(https://a.example/b.png); --background-image: var(--bg); }").as_deref(), Some("https://a.example/b.png"));
        assert_eq!(wall(":root { --background-image: linear-gradient(red, blue), url( 'https://a.example/c.webp' ); }").as_deref(), Some("https://a.example/c.webp"));
    }

    /// The shape of Translucence 2.0.0's source.css (CapnKitten): its
    /// settings, and its rules for Discord's classes, with some that must
    /// not count (a chat inside one page, another module's message, a
    /// focused message box).
    const TRANSLUCENCE_SOURCE: &str = r#"
        :root {
          --app-bg: url(https://example.com/default.png);
          --app-blur: 6px;
          --app-margin: 24px;
          --main-rgb: 0,0,0;
          --main-content-opacity: 0.27;
          --sidebar-opacity: 0.34;
          --main-content-color: rgba(var(--main-rgb), var(--main-content-opacity));
          --sidebar-color: rgba(var(--main-rgb), var(--sidebar-opacity));
          --accent-hue: 260;
          --accent-saturation: 83%;
          --accent-lightness: 72%;
          --accent-hsl: var(--accent-hue),calc(var(--accent-saturation) * var(--saturation-factor)),var(--accent-lightness);
          --accent-opacity: 0.8;
          --message-color: hsl(0,0%,0%,0.19);
          --textarea-color: 255,255,255;
          --textarea-alpha: 0.125;
          --card-color: hsl(0,0%,100%,0.14);
          --popout-color: hsl(0,0%,0%,0.46);
          --liquid-glass-saturation: 150%;
          --text-normal: var(--interactive-normal);
        }
        @supports (color: color-mix(in lch, red, blue)) {
          .theme-dark { --interactive-normal: hsl(0,0%,79%); --background-primary: transparent; --text-link: hsl(var(--accent-hsl)); }
        }
        body, .app_QbT-Jy, .bg_Fd0FEH { background-color: transparent; }
        .appMount_gEkNtR { background: var(--app-bg) !important; background-repeat: no-repeat !important; background-size: cover !important; }
        .container_oDjP9R { background: var(--app-bg); }
        .content_pog62O { border-radius: var(--app-radius); background-color: transparent; backdrop-filter: blur(var(--app-blur)) saturate(var(--liquid-glass-saturation)) brightness(1.1); }
        .sidebar_pog62O { background-color: var(--sidebar-color); border-start-start-radius: var(--popout-radius); }
        .sidebar_pog62O:after { display: none; }
        .sidebarList_pog62O { backdrop-filter: none; }
        .panels_pog62O { background-color: transparent; }
        .chat_z_gUBg, .noChannel_RvzdCg { background-color: var(--main-content-color) !important; }
        .chatContent_z_gUBg { background-color: transparent; }
        .membersWrap_86es0b { background-color: transparent; }
        .channelTextArea_2x8-Qn, .wrapper_ST_Y69 { background: rgba(var(--textarea-color), var(--textarea-alpha)); }
        .channelTextArea_2x8-Qn:focus-within { background-color: rgb(var(--textarea-color), var(--textarea-alpha-focus)); }
        .container_owUmX8 .channelTextArea_2x8-Qn { background-color: transparent; }
        .menu_M3qk4j { border-radius: var(--popout-radius); background-color: transparent; }
        .menu_M3qk4j::before { background-color: var(--popout-color); }
        .menu_M3qk4j#image-context { background-color: var(--popout-color); }
        .message_LE5yVN { background-color: transparent !important; }
        .wrapper_2i8Bfm { background-color: var(--message-color) !important; border-radius: var(--message-radius); }
        .wrapper_2i8Bfm.cozy_2i8Bfm, .wrapper_2i8Bfm.compact_2i8Bfm { padding-block: var(--message-padding-top); }
        .mouse-mode.full-motion .wrapper_2i8Bfm:hover { background-color: var(--message-color-hover) !important; }
        .fileWrapper_-9z-XO, .embedFull_XyW1ZT { background-color: var(--card-color); }
        .wrapper_5dqHTG { background-color: transparent; }
        .unreadMentionsIndicatorTop_5dqHTG { padding: 0; }
        .container_xTP3zy .chat_z_gUBg { background-color: transparent !important; }
        .lookFilled_hfM7yP { --button-background: hsl(var(--accent-hsl),var(--accent-opacity)); background-color: var(--button-background) !important; }
    "#;

    /// The theme file the user loaded: Translucence's settings over it.
    const TRANSLUCENCE_FILE: &str = r#"
        @import url(https://capnkitten.github.io/BetterDiscord/Themes/Translucence/css/source.css);
        :root {
            --app-bg: url(https://i.ibb.co/WNrbr1Yz/Alpine-Amnesia.png);
            --app-blur: 6px;
            --app-radius: 8px;
            --accent-hue: 260;
            --accent-saturation: 83%;
            --accent-lightness: 72%;
            --sidebar-color: hsl(0,0%,0%,0.34);
            --main-content-color: hsl(0,0%,0%,0.27);
            --message-color: hsl(0,0%,0%,0.19);
            --message-color-hover: hsl(0,0%,0%,0.28);
            --message-radius: 18px;
            --textarea-color: 255,255,255;
            --textarea-alpha: 0.125;
            --card-color: hsl(0,0%,100%,0.14);
            --popout-color: hsl(0,0%,0%,0.46);
        }
        @supports (color: color-mix(in lch, red, blue)) {
            .theme-dark {
                --text-muted: hsl(0,0%,72%);
                --text-strong: hsl(0,0%,100%);
                --interactive-normal: hsl(0,0%,79%);
                --background-modifier-hover: hsl(0,0%,100%,0.075);
                --background-primary: transparent;
                --text-brand: hsl(var(--accent-hsl));
                --text-link: hsl(var(--accent-hsl));
            }
        }
    "#;

    #[test]
    fn translates_translucence() {
        // As the app joins them: the import first, then the file.
        let t = translate(&format!("{TRANSLUCENCE_SOURCE}\n{TRANSLUCENCE_FILE}"));
        assert_eq!(t.wallpaper.as_deref(), Some("https://i.ibb.co/WNrbr1Yz/Alpine-Amnesia.png"));
        assert!(t.see_through);
        // See-through over the wallpaper, which the server list shows bare.
        assert_eq!(t.palette.get("bg_secondary"), Some([0, 0, 0, 87]));
        assert_eq!(t.palette.get("bg_primary"), Some([0, 0, 0, 69]), "the chat's class rule, not --background-primary");
        assert_eq!(t.palette.get("bg_tertiary"), Some([0, 0, 0, 0]));
        assert_eq!(t.palette.get("bg_secondary_alt"), Some([0, 0, 0, 0]));
        assert_eq!(t.palette.get("input_bg"), Some([255, 255, 255, 32]));
        assert_eq!(t.palette.get("bg_floating"), Some([0, 0, 0, 117]), "the menu's ::before");
        assert_eq!(t.palette.get("bg_message"), Some([0, 0, 0, 48]));
        assert_eq!(t.palette.get("bg_message_hover"), Some([0, 0, 0, 71]));
        assert_eq!(t.palette.get("bg_card"), Some([255, 255, 255, 36]));
        // hsl(260, 83% × --saturation-factor (Discord's 1), 72%).
        assert_eq!(t.palette.get("accent"), Some([164, 124, 243, 255]));
        assert_eq!(t.palette.get("text_link"), Some([164, 124, 243, 255]));
        assert_eq!(t.palette.get("text_normal"), Some([201, 201, 201, 255]));
        assert_eq!(t.palette.get("text_muted"), Some([184, 184, 184, 255]));
        assert_eq!(t.backdrop, Backdrop { blur: 6.0, saturate: 1.5, brightness: 1.1 });
        let sidebar = t.mapped.iter().find(|m| m.slot == "bg_secondary").map(|m| m.variable.as_str());
        assert_eq!(sidebar, Some(".sidebar_pog62O"));
        // Its sizes are listed as layout; nothing is left unreadable.
        assert!(t.warnings.iter().any(|w| w.starts_with("--app-margin: \"24px\"")), "{:?}", t.warnings);
        assert!(!t.warnings.iter().any(|w| w.contains("as a color")), "{:?}", t.warnings);
    }

    #[test]
    fn translates_not_another_anime_theme() {
        // NotAnotherAnimeTheme 3.2 (puckzxz): its settings, and the shape of
        // the naat.v3.css it imports.
        let css = r#"
            .appMount_gEkNtR{background:0 0;background-image:var(--theme-background-image);background-size:cover}
            .app_QbT-Jy,.app_YRXZu0{background:0 0}
            .bg_Fd0FEH{background:var(--theme-transparency)}
            .wrapper_5dqHTG{background:0 0;width:var(--server-listing-width)}
            .panels_pog62O{background:var(--message-box-transparency);backdrop-filter:blur(5px)}
            .container_H5ozaj{background:0 0}
            .chat_z_gUBg{background:0 0}
            .members_86es0b{background:0 0}
            .channelTextArea_z_gUBg{background:var(--message-box-transparency)}
            .item__o8_Xq{border:2px solid var(--main-theme-color);background:0 0}
            .sidebar_pog62O:after{background:0 0}
            .layer_Fd0FEH{background:0 0}
            :root {
              --theme-background-image: url(https://i.imgur.com/j1Z6HVc.jpg);
              --main-theme-color: rgb(67, 181, 129);
              --theme-transparency: rgba(0, 0, 0, 0.8);
              --server-listing-width: 126px;
              --message-box-transparency: rgba(0, 0, 0, 0.6);
            }
        "#;
        let t = translate(css);
        assert_eq!(t.wallpaper.as_deref(), Some("https://i.imgur.com/j1Z6HVc.jpg"));
        assert!(t.see_through);
        // .bg_ darkens the whole app; the rest is clear over it, the user
        // panel and the message box darker still.
        for slot in ["bg_tertiary", "bg_secondary", "bg_primary"] {
            assert_eq!(t.palette.get(slot), Some([0, 0, 0, 204]), "{slot}");
        }
        assert_eq!(t.palette.get("bg_secondary_alt"), Some([0, 0, 0, 153]));
        assert_eq!(t.palette.get("input_bg"), Some([0, 0, 0, 153]));
        assert_eq!(t.palette.get("accent"), Some([67, 181, 129, 255]));
        assert!(t.backdrop.is_plain(), "only the user panel is blurred");
        assert!(t.warnings.iter().any(|w| w.starts_with("--server-listing-width:")));
    }

    #[test]
    fn class_rules_without_a_wallpaper() {
        // Colours on Discord's classes count without a wallpaper too, over
        // the variables, and nothing is see-through.
        let t = translate(":root { --background-secondary: #111111; } .sidebar_abc123 { background: #222222 } .theme-light .chat_abc123 { background: #ffffff }");
        assert!(!t.see_through && t.wallpaper.is_none() && !t.clear_window);
        assert_eq!(t.palette.get("bg_secondary"), Some([0x22, 0x22, 0x22, 255]));
        assert_eq!(t.palette.get("bg_primary"), None);
        // An http:// picture isn't one.
        assert!(translate(".appMount_abc123 { background: url(http://a.example/b.png) }").wallpaper.is_none());
    }

    /// Discord Mica 1.0.1 (PL7963): the shape of the main.css it imports.
    const MICA_SOURCE: &str = r#"
        :root { --dark-bg: transparent; --dark-layer1: 255,255,255; --dark-flyout: rgba(30,30,30); --light-bg: transparent; --light-layer1: 255,255,255; --light-flyout: rgb(255, 255, 255); }
        .theme-dark {
          --app-bg: var(--dark-bg);
          --background-primary: rgba(var(--dark-layer1),0.05);
          --background-secondary-alt: rgba(var(--dark-layer1),0.05);
          --background-secondary: rgba(var(--dark-layer1),0.05);
          --background-tertiary: rgba(var(--dark-layer1),0.06);
          --channeltextarea-background: rgba(var(--dark-layer1),0.05);
          --flyout: var(--dark-flyout);
          --status-panel: var(--background-gradient-highest, color-mix(in oklab,var(--neutral-66) 100%,var(--custom-theme-base-color,#000) var(--custom-theme-base-color-amount,0%)));
        }
        .theme-light { --app-bg: var(--light-bg); --background-primary: rgba(var(--light-layer1),0.7); --flyout: var(--light-flyout); }
        .app_QbT-Jy, .bg_Fd0FEH, .appMount_gEkNtR, .chat_z_gUBg, .chatContent_z_gUBg, .container_H5ozaj, .sidebar_pog62O, .sidebar_pog62O:after {
          background-color: transparent !important;
          background: transparent !important;
        }
        .channelTextArea_z_gUBg { background-color: var(--channeltextarea-background); }
        .menu_M3qk4j { background-color: var(--flyout); }
        .panels_pog62O { background: var(--status-panel); }
        body { background-color: var(--app-bg) !important; }
    "#;

    #[test]
    fn translates_discord_mica() {
        let t = translate(MICA_SOURCE);
        assert!(t.clear_window && !t.see_through && t.wallpaper.is_none());
        // The alpha stays: the window's backdrop is what shows under it.
        assert_eq!(t.palette.get("bg_tertiary"), Some([255, 255, 255, 15]));
        assert_eq!(t.palette.get("bg_secondary"), Some([0, 0, 0, 0]), "the channel list's class rule");
        assert_eq!(t.palette.get("bg_primary"), Some([0, 0, 0, 0]), "the chat's class rule");
        assert_eq!(t.palette.get("bg_secondary_alt"), Some([255, 255, 255, 13]));
        assert_eq!(t.palette.get("input_bg"), Some([255, 255, 255, 13]));
        assert_eq!(t.palette.get("bg_floating"), Some([30, 30, 30, 255]));
        // Over the light base, the light colours.
        let light = translate_for(MICA_SOURCE, "light");
        assert!(light.clear_window);
        assert_eq!(light.palette.get("bg_floating"), Some([255, 255, 255, 255]));
        // Something painted on the page's root covers the window.
        assert!(!translate(&format!("{MICA_SOURCE} .bg_Fd0FEH {{ background: #101010 !important }}")).clear_window);
        // So does a page whose `body` is left alone.
        assert!(!translate(".chat_z_gUBg { background: transparent }").clear_window);
    }

    #[test]
    fn reads_a_theme_header() {
        let css = "\u{feff}/**\n * @name ClearVision V7 for BetterDiscord\n * @author ClearVision Team\n * @version 7.0.1\n * @description Highly customizable theme.\n * @name Second\n */\n:root{}";
        let m = meta(css);
        assert_eq!(m.name.as_deref(), Some("ClearVision V7 for BetterDiscord"));
        assert_eq!(m.author.as_deref(), Some("ClearVision Team"));
        assert_eq!(m.version.as_deref(), Some("7.0.1"));
        assert_eq!(m.description.as_deref(), Some("Highly customizable theme."));
        assert_eq!(meta(":root { --a: 1 } /** @name Late */"), Meta::default());
        assert_eq!(meta("/* no tags */"), Meta::default());
        // An unclosed comment stops at the byte limit, mid-character or not.
        let long = format!("/**\n * @name {}", "é".repeat(10_000));
        assert_eq!(meta(&long).name.map(|n| n.chars().count()), Some(META_VALUE_CHARS));
    }

    #[test]
    fn reads_the_font_a_theme_names() {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // The QuickCSS of issue #45.
        let t = translate(r#"* { font-family: "FreeSerif", Helvetica, Arial, sans-serif; }"#);
        assert_eq!(t.fonts.text, list(&["FreeSerif", "Helvetica", "Arial", "sans-serif"]));
        // Discord's own variables, through var() and with !important.
        let t = translate(":root { --my-font: 'Fira Sans'; --font-primary: var(--my-font), sans-serif !important; --font-code: Consolas; }");
        assert_eq!((t.fonts.text, t.fonts.code), (list(&["Fira Sans", "sans-serif"]), list(&["Consolas"])));
        // `*` wins over --font-primary, which wins over body; later wins.
        let t = translate("body { font-family: A; } :root { --font-primary: B; } * { font-family: C; } * { font-family: D; }");
        assert_eq!(t.fonts.text, list(&["D"]));
        let t = translate("body { font-family: A; } .theme-light { --font-primary: B; }");
        assert_eq!(t.fonts.text, list(&["A"]));
        // Rules for other elements don't set RustCord's font.
        assert!(translate(".message { font-family: A; } h1 { font-family: B }").fonts.text.is_empty());
        // Names stay names: whitespace folded, the absurd dropped.
        assert_eq!(families(&format!("  Comic   Sans MS ,, {} ", "x".repeat(65))), list(&["Comic Sans MS"]));
        assert_eq!(families(&"a,".repeat(40)).len(), 16);
    }

    #[test]
    fn reads_css_named_colors() {
        assert_eq!(parse_color("lightgray"), Some([211, 211, 211, 255]));
        assert_eq!(parse_color("TRANSPARENT"), Some([0, 0, 0, 0]));
        assert_eq!(parse_color("notacolor"), None);
        let t = translate(":root { --text-normal: lightgray; }");
        assert_eq!(t.palette.get("text_normal"), Some([211, 211, 211, 255]));
    }

    #[test]
    fn reads_modern_discord_aliases_and_fonts() {
        let css = r#"
            :root, .theme-dark {
                --font: "Lato";
                --code-font: "Source Code Pro";
                --background-mod-normal: rgba(114, 234, 248, 0.1);
                --background-mod-strong: rgba(114, 234, 248, 0.16);
                --input-background-default: #170d16;
                --card-background-default: #231b25;
            }
        "#;
        let t = translate(css);
        assert_eq!(t.palette.get("bg_hover"), Some([114, 234, 248, 26]));
        assert_eq!(t.palette.get("bg_selected"), Some([114, 234, 248, 41]));
        assert_eq!(t.palette.get("input_bg"), Some([0x17, 0x0d, 0x16, 255]));
        assert_eq!(t.palette.get("bg_card"), Some([0x23, 0x1b, 0x25, 255]));
        assert_eq!(t.fonts.text, vec!["Lato".to_string()]);
        assert_eq!(t.fonts.code, vec!["Source Code Pro".to_string()]);
    }

    #[test]
    fn translates_channel_and_border_slots() {
        let t = translate(":root, .theme-dark { --channels-default: #4a4a52; --border-subtle: rgba(255, 0, 60, 0.25); }");
        assert_eq!(t.palette.get("channel_default"), Some([0x4a, 0x4a, 0x52, 255]));
        assert_eq!(t.palette.get("border_subtle"), Some([255, 0, 60, 64]));
    }
}
