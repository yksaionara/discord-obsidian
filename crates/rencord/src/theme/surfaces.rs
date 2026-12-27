//! What a theme paints on Discord's own elements, read from its rules for
//! Discord's class names (`.sidebar_pog62O { background-color: … }`), which
//! RustCord doesn't have: the wallpaper it lays on the page's root, what it
//! lays over that under the whole app, and the colours of the surfaces
//! RustCord has too. A class is known by its base name, the part before
//! Discord's hash, so a theme keeps working when the hashes change.
//!
//! Only a rule's last element decides what it paints, and every element
//! before it must be the page itself (`html`, `body`, `.theme-dark`,
//! `.mouse-mode` …): `.sidebar_pog62O` and `.theme-dark .sidebar_pog62O`
//! colour the channel list, `.container_xTP3zy .chat_z_gUBg` (the chat of
//! one particular page) doesn't. Later rules win, `!important` ones over the
//! rest, as in a browser (specificity aside).

use super::rules::split_top;
use super::wallpaper::picture_url;
use super::{declarations, declarations_flagged, each_rule, matching_paren, parse_color, resolve, Backdrop, Mapped, Rgba, Rule, Translation, SLOTS};
use std::collections::{HashMap, HashSet};

const CLEAR: Rgba = [0, 0, 0, 0];

/// One of Discord's elements, by its class's base name.
#[derive(Clone, Copy)]
struct Class {
    base: &'static str,
    /// For a name Discord gives several elements: base names one of which
    /// must be in the class's CSS module (the classes with the same hash).
    /// `wrapper_2i8Bfm` is a message because `cozy_2i8Bfm` is beside it.
    companions: &'static [&'static str],
    /// The companions only choose among the theme's modules with this name:
    /// one alone counts without them (`.sidebar_pog62O` is the channel list
    /// even in a theme that names nothing else of its module).
    preferred: bool,
    /// Discord hashes it (`user-profile-popout` is one it doesn't).
    hashed: bool,
}

const fn class(base: &'static str) -> Class {
    Class { base, companions: &[], preferred: false, hashed: true }
}

const fn beside(base: &'static str, companions: &'static [&'static str]) -> Class {
    Class { base, companions, preferred: false, hashed: true }
}

const fn preferring(base: &'static str, companions: &'static [&'static str]) -> Class {
    Class { base, companions, preferred: true, hashed: true }
}

impl Class {
    fn is(&self, token: &str, modules: &Modules) -> bool {
        let (base, hash) = split_hash(token);
        if base != self.base || hash.is_some() != self.hashed {
            return false;
        }
        if hash == Some("") {
            return self.companions.is_empty() || self.preferred;
        }
        let beside = |hash: &str| modules.get(hash).is_some_and(|m| self.companions.iter().any(|c| m.contains(c)));
        self.companions.is_empty() || hash.is_some_and(beside) || (self.preferred && !modules.iter().any(|(other, m)| m.contains(&self.base) && beside(other)))
    }
}

/// A message, at rest or under the pointer.
const MESSAGE: &[&[Class]] = &[&[beside("message", &["messageListItem", "groupStart", "cozyMessage"]), class("cozyMessage"), beside("wrapper", &["cozy", "compact"])]];

/// RustCord's surfaces (palette slots), the elements Discord draws each one
/// with, outermost first (the chat's content lies on the chat), and whether
/// it's their colour under the pointer (`:hover`).
const SURFACES: &[(&str, &[&[Class]], bool)] = &[
    ("bg_tertiary", &[&[class("guilds"), beside("wrapper", &["guilds", "unreadMentionsIndicatorTop", "unreadMentionsIndicatorBottom"])]], false),
    // (Settings has a `sidebar` of its own, and other pages a `chat`.)
    ("bg_secondary", &[&[preferring("sidebar", &["sidebarList", "panels", "activityPanel"])]], false),
    ("bg_primary", &[&[preferring("chat", &["chatContent", "channelBottomBarArea", "threadSidebarOpen"])], &[class("chatContent")]], false),
    ("bg_secondary_alt", &[&[class("panels")]], false),
    ("input_bg", &[&[class("channelTextArea")]], false),
    ("bg_floating", &[&[class("menu"), Class { base: "user-profile-popout", companions: &[], preferred: false, hashed: false }]], false),
    ("bg_message", MESSAGE, false),
    ("bg_message_hover", MESSAGE, true),
    ("bg_card", &[&[class("embedFull")]], false),
    ("surface_high", &[&[Class { base: "user-profile-popout", companions: &[], preferred: false, hashed: false }]], false),
];

/// The surfaces that lie on the page itself in RustCord, so over a theme's
/// wallpaper on what the page's root lays over the picture. (The user panel
/// lies on the channel list; the message box, messages and embeds on the
/// chat; menus on whatever is under them.)
const ON_PAGE: [&str; 3] = ["bg_tertiary", "bg_secondary", "bg_primary"];

/// The page's root elements by class, after `html` (0, `:root` too), `body`
/// (1) and `#app-mount` (2): `.appMount_…` is `#app-mount`, and each
/// `.app_…` and `.bg_…` lies inside the one before. What they paint lies
/// under the whole app, the wallpaper among it.
const ROOT_CLASSES: [(&str, u8); 3] = [("appMount", 2), ("app", 3), ("bg", 4)];

/// Elements whose `backdrop-filter` is the one over the wallpaper behind the
/// app's panels: the area right of the server list (`base` or `content`
/// beside `sidebar`), the channel list and the chat.
const BACKDROP: &[Class] = &[
    beside("base", &["sidebar", "panels"]),
    beside("content", &["sidebar", "panels"]),
    preferring("sidebar", &["sidebarList", "panels", "activityPanel"]),
    preferring("chat", &["chatContent", "channelBottomBarArea", "threadSidebarOpen"]),
];

/// Discord's CSS modules as the theme names them: base names by hash.
type Modules<'a> = HashMap<&'a str, HashSet<&'a str>>;

/// An element's own paint, or its `::before`'s or `::after`'s, which lie
/// over it (a theme that shades or blurs its wallpaper lays it on one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Own,
    Before,
    After,
}

/// One of the page's root elements, as the rules for it leave it.
struct Root<'a> {
    /// `html`, `body`, `appMount` or the class (`app_QbT-Jy`).
    key: &'a str,
    layer: Layer,
    /// How deep it is (see [`ROOT_CLASSES`]).
    depth: u8,
    picture: Option<Decided<Option<String>>>,
    colour: Option<Decided<Rgba>>,
    /// Below zero: painted under the elements around it, not over them.
    z_index: Option<Decided<i32>>,
    /// Its own `filter`: on the element with the picture, the picture's.
    filter: Option<Decided<Backdrop>>,
    opacity: Option<Decided<f32>>,
}

impl Root<'_> {
    /// A `::before` or `::after` that covers the app for a moment (a theme's
    /// start-up animation) or never shows: neither wallpaper nor shade.
    fn is_effect(&self) -> bool {
        self.layer != Layer::Own && (self.z_index.as_ref().is_some_and(|d| d.value > 10) || self.opacity.as_ref().is_some_and(|d| d.value <= 0.0))
    }

    /// Its colour as it shows.
    fn shade(&self) -> Option<(Rgba, &str)> {
        let d = self.colour.as_ref()?;
        let [r, g, b, a] = d.value;
        let a = (f32::from(a) * self.opacity.as_ref().map_or(1.0, |o| o.value)).round() as u8;
        Some(([r, g, b, a], &d.selector))
    }
}

/// Read what `css` paints on Discord's elements into `t`. `theme`: the base
/// theme's class (`theme-darker`, …); `vars`: the theme's variables.
pub(super) fn translate(css: &[Rule], theme: &str, vars: &HashMap<String, String>, t: &mut Translation) {
    let modules = modules(css);
    let mut roots: Vec<Root> = Vec::new();
    // Each surface's layers: their own colour and their `::before`'s.
    let mut surfaces: Vec<Vec<[Option<Decided<Rgba>>; 2]>> = SURFACES.iter().map(|(_, layers, _)| layers.iter().map(|_| [None, None]).collect()).collect();
    let mut filters: Vec<(&str, Option<Decided<Backdrop>>)> = Vec::new();
    let warnings = &mut t.warnings;
    each_rule(css, |selector, body| {
        if !["background", "backdrop-filter", "z-index", "filter", "opacity"].iter().any(|p| body.contains(p)) {
            return;
        }
        let matched: Vec<(&str, Vec<Target>)> = split_top(selector, |c| c == ',').into_iter().map(str::trim).map(|alt| (alt, targets(alt, theme, &modules))).filter(|(_, t)| !t.is_empty()).collect();
        if matched.is_empty() {
            return;
        }
        // The rule's own variables count in its declarations
        // (`.x { --bg: red; background: var(--bg) }`).
        let local = declarations(body).any(|(name, _)| name.starts_with("--")).then(|| {
            let mut local = vars.clone();
            local.extend(declarations(body).filter(|(name, _)| name.starts_with("--")).map(|(name, value)| (name.to_string(), value.to_string())));
            local
        });
        let vars = local.as_ref().unwrap_or(vars);
        let badge = is_small(body);
        for (name, value, important) in declarations_flagged(body) {
            let prop = name.to_ascii_lowercase();
            if !matches!(prop.as_str(), "background" | "background-color" | "background-image" | "backdrop-filter" | "z-index" | "filter" | "opacity") {
                continue;
            }
            let resolved = resolve(value, vars, 0);
            let (colour, picture) = (prop == "background" || prop == "background-color", prop == "background" || prop == "background-image");
            let paint = colour.then(|| if picture { shorthand_color(&resolved) } else { plain_color(&resolved) });
            for (alt, targets) in &matched {
                if paint == Some(None) && targets.iter().any(|t| !matches!(t, Target::Backdrop(_))) {
                    warnings.push(format!("{alt}: couldn't read \"{value}\" as a color"));
                }
                for target in targets {
                    match *target {
                        // (A logo or a text in the window's corner, not a wallpaper.)
                        Target::Root(_, _, Layer::Before | Layer::After) if badge => {}
                        Target::Root(depth, key, layer) => {
                            let at = match roots.iter().position(|r| r.key == key && r.layer == layer) {
                                Some(at) => at,
                                None => {
                                    roots.push(Root { key, layer, depth, picture: None, colour: None, z_index: None, filter: None, opacity: None });
                                    roots.len() - 1
                                }
                            };
                            let root = &mut roots[at];
                            if picture {
                                decide(&mut root.picture, picture_url(&resolved), important, alt);
                            }
                            if let Some(Some(c)) = paint {
                                decide(&mut root.colour, c, important, alt);
                            }
                            match prop.as_str() {
                                "z-index" => decide(&mut root.z_index, resolved.trim().parse().unwrap_or(0), important, alt),
                                "filter" => decide(&mut root.filter, backdrop(&resolved), important, alt),
                                "opacity" => decide(&mut root.opacity, share(&resolved), important, alt),
                                _ => {}
                            }
                        }
                        Target::Surface(i, layer, before) => {
                            if let Some(Some(c)) = paint {
                                decide(&mut surfaces[i][layer][usize::from(before)], c, important, alt);
                            }
                        }
                        Target::Backdrop(token) if prop == "backdrop-filter" => {
                            let at = match filters.iter().position(|(t, _)| *t == token) {
                                Some(at) => at,
                                None => {
                                    filters.push((token, None));
                                    filters.len() - 1
                                }
                            };
                            decide(&mut filters[at].1, backdrop(&resolved), important, alt);
                        }
                        Target::Backdrop(_) => {}
                    }
                }
            }
        }
    });

    // The wallpaper: the innermost root element's picture, as it lies over
    // the outer ones. What the root elements inside that one paint lies over
    // it (an element's own colour lies under its picture); with a negative
    // `z-index`, everything from `#app-mount` in does (ClearVision shades
    // its picture so).
    roots.retain(|r| !r.is_effect());
    roots.sort_by_key(|r| (r.depth, r.layer));
    let mut veil = (CLEAR, None);
    if let Some(at) = roots.iter().rposition(|r| r.picture.as_ref().is_some_and(|d| d.value.is_some())) {
        let (depth, under) = (roots[at].depth, roots[at].z_index.as_ref().is_some_and(|d| d.value < 0));
        t.wallpaper = roots[at].picture.as_ref().and_then(|d| d.value.clone());
        t.see_through = true;
        veil = roots
            .iter()
            .enumerate()
            .filter(|(i, r)| if under { *i != at && r.depth >= 2 } else { r.depth > depth || (r.depth == depth && *i > at) })
            .filter_map(|(_, r)| r.shade())
            .fold(veil, |(below, _), (colour, selector)| (over(below, colour), Some(selector.to_string())));
        // The panels' backdrop filter (the strongest blur among them), else
        // the picture's own filter.
        let panels = filters.iter().filter_map(|(_, d)| d.as_ref()).map(|d| d.value).fold(Backdrop::default(), |a, b| if b.blur > a.blur { b } else { a });
        t.backdrop = if panels.is_plain() { roots[at].filter.as_ref().map_or(panels, |d| d.value) } else { panels };
        // (A see-through picture lies over the dark page.)
        if let (Some(d), true) = (&roots[at].opacity, theme != "theme-light") {
            t.backdrop.brightness *= d.value;
        }
    } else if t.wallpaper.is_none() {
        // No picture, `body` cleared and nothing on the page's root painted:
        // a theme for a see-through window, which shows through where the
        // theme clears Discord's surfaces (the rest keep Discord's colours).
        let colours = || roots.iter().filter_map(|r| r.colour.as_ref());
        let body = roots.iter().find(|r| r.key == "body").and_then(|r| r.colour.as_ref());
        t.clear_window = body.is_some() && colours().all(|d| d.value[3] == 0);
    }

    for (i, (slot, _, _)) in SURFACES.iter().enumerate() {
        // Each layer's colour, laid over the one before. A clear element
        // shows its `::before` (Translucence's menus are clear under one).
        let mut own: Option<(Rgba, String)> = None;
        for [layer, before] in &surfaces[i] {
            let layer = match (layer, before) {
                (Some(l), Some(b)) if l.value[3] == 0 => Some(b),
                (None, b) => b.as_ref(),
                (l, _) => l.as_ref(),
            };
            if let Some(d) = layer {
                let under = own.map_or(CLEAR, |(c, _)| c);
                own = Some((over(under, d.value), d.selector.clone()));
            }
        }
        let (color, from) = match own {
            // Over the wallpaper a surface the theme leaves alone is clear:
            // in Discord the picture only shows where the theme clears
            // Discord's own colours.
            own if t.see_through && ON_PAGE.contains(slot) => {
                let (c, from) = own.map_or((CLEAR, None), |(c, from)| (c, Some(from)));
                (over(veil.0, c), from.or_else(|| veil.1.clone()))
            }
            own if t.see_through && *slot == "bg_secondary_alt" => own.map_or((CLEAR, None), |(c, from)| (c, Some(from))),
            Some((c, from)) => (c, Some(from)),
            None => continue,
        };
        set(t, slot, color, from);
    }
    // Panels that cover the picture whole: in Discord it shows in the gaps
    // midnight and its like leave between them, which RustCord's layout
    // doesn't have. RustCord makes them see-through itself.
    if t.see_through && ON_PAGE.iter().all(|slot| t.palette.get(slot).is_some_and(|c| c[3] >= 250)) {
        t.see_through = false;
    }
}

/// An `opacity`: `0.4` or `40%`.
fn share(value: &str) -> f32 {
    let value = super::eval_calcs(value.trim());
    let number = match value.trim().strip_suffix('%') {
        Some(percent) => percent.trim().parse::<f32>().map(|v| v / 100.0),
        None => value.trim().parse(),
    };
    number.unwrap_or(1.0).clamp(0.0, 1.0)
}

/// Whether a rule makes its element a small one, by a size in pixels.
fn is_small(body: &str) -> bool {
    declarations(body).any(|(name, value)| {
        (name.eq_ignore_ascii_case("width") || name.eq_ignore_ascii_case("height")) && value.strip_suffix("px").and_then(|v| v.trim().parse::<f32>().ok()).is_some_and(|px| px <= 400.0)
    })
}

/// Put `color` in `slot`, set by the rule `from` (None: by nothing in
/// particular, so it isn't listed as translated).
fn set(t: &mut Translation, slot: &str, color: Rgba, from: Option<String>) {
    let Some((slot, label, _)) = SLOTS.iter().find(|(s, _, _)| *s == slot) else { return };
    t.palette.0.insert(slot, color);
    let at = t.mapped.iter().position(|m| m.slot == *slot);
    match (from, at) {
        (Some(variable), Some(at)) => t.mapped[at] = Mapped { slot, label, variable, color },
        (Some(variable), None) => t.mapped.push(Mapped { slot, label, variable, color }),
        (None, Some(at)) => {
            t.mapped.remove(at);
        }
        (None, None) => {}
    }
}

/// `top` laid over `under` (straight alpha, as CSS writes colours).
fn over(under: Rgba, top: Rgba) -> Rgba {
    let (ta, ua) = (top[3] as f32 / 255.0, under[3] as f32 / 255.0);
    let a = ta + ua * (1.0 - ta);
    if a <= 0.0 {
        return CLEAR;
    }
    let ch = |i: usize| ((top[i] as f32 * ta + under[i] as f32 * ua * (1.0 - ta)) / a).round().clamp(0.0, 255.0) as u8;
    [ch(0), ch(1), ch(2), (a * 255.0).round() as u8]
}

/// What a rule's selector (one of its comma-separated alternatives) paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target<'a> {
    /// One of the page's root elements: its depth and key (see [`Root`]),
    /// and which of its layers.
    Root(u8, &'a str, Layer),
    /// A surface (see [`SURFACES`]): one of its layers, its own background
    /// or its `::before`'s.
    Surface(usize, usize, bool),
    /// An element whose `backdrop-filter` counts (see [`BACKDROP`]), by class.
    Backdrop(&'a str),
}

fn targets<'a>(selector: &'a str, theme: &str, modules: &Modules) -> Vec<Target<'a>> {
    let mut out = Vec::new();
    if !for_theme(selector, theme) || !for_platform(selector) {
        return out;
    }
    let Some(parts) = compounds(selector) else { return out };
    let Some((last, outer)) = parts.split_last() else { return out };
    if !outer.iter().all(|p| is_page(&compound(p))) {
        return out;
    }
    let c = compound(last);
    if let Some((depth, key)) = root(&c) {
        out.push(Target::Root(depth, key, if c.before { Layer::Before } else if c.after { Layer::After } else { Layer::Own }));
    }
    if let ([token], None, None, false) = (c.classes.as_slice(), c.name, c.id, c.other || c.after) {
        for (i, (_, layers, hover)) in SURFACES.iter().enumerate() {
            for (layer, classes) in layers.iter().enumerate() {
                if *hover == c.hover && classes.iter().any(|k| k.is(token, modules)) {
                    out.push(Target::Surface(i, layer, c.before));
                }
            }
        }
        if !c.hover && !c.before && BACKDROP.iter().any(|k| k.is(token, modules)) {
            out.push(Target::Backdrop(token));
        }
    }
    out
}

/// Whether a selector is for the base theme whose class is `class`: the
/// last `.theme-…` it names, if any, is the light one for the light base, a
/// dark one for a dark base (every dark theme's rules count for the others,
/// as with variables).
pub(super) fn for_theme(selector: &str, class: &str) -> bool {
    let lower = selector.to_ascii_lowercase();
    let Some(i) = lower.rfind(".theme-") else { return true };
    let name = &lower[i + 1..];
    (&name[..ident_end(name)] == "theme-light") == (class == "theme-light")
}

/// Whether a selector is for this system: Discord sets `.platform-win`,
/// `.platform-osx` or `.platform-linux` on `html` in its desktop app.
fn for_platform(selector: &str) -> bool {
    let ours = if cfg!(windows) { "win" } else if cfg!(target_os = "macos") { "osx" } else { "linux" };
    selector.match_indices(".platform-").all(|(i, k)| {
        let name = &selector[i + k.len()..];
        &name[..ident_end(name)] == ours
    })
}

/// A compound selector's parts that matter here.
#[derive(Default)]
struct Compound<'a> {
    /// The element's name (`html`, `body`; `:root` counts as `html`).
    name: Option<&'a str>,
    id: Option<&'a str>,
    classes: Vec<&'a str>,
    hover: bool,
    /// `::before`, `::after`.
    before: bool,
    after: bool,
    /// Something that picks some of the elements only, or another part of
    /// them: an attribute, `:focus-within`, `:is()` … (`:not()` doesn't
    /// count: it leaves the element the same one; nor does `[class*="chat_"]`,
    /// which is the class whatever its hash).
    other: bool,
}

fn compound(s: &str) -> Compound<'_> {
    let mut c = Compound::default();
    let mut rest = s;
    while let Some(ch) = rest.chars().next() {
        match ch {
            '.' | '#' => {
                let end = 1 + ident_end(&rest[1..]);
                if end == 1 {
                    c.other = true;
                    break;
                }
                if ch == '.' {
                    c.classes.push(&rest[1..end]);
                } else {
                    c.id = Some(&rest[1..end]);
                }
                rest = &rest[end..];
            }
            ':' => {
                let start = if rest.starts_with("::") { 2 } else { 1 };
                let end = start + ident_end(&rest[start..]);
                let pseudo = rest[start..end].to_ascii_lowercase();
                let mut next = end;
                if rest[end..].starts_with('(') {
                    match matching_paren(rest, end + 1) {
                        Some(close) => next = close + 1,
                        None => {
                            c.other = true;
                            break;
                        }
                    }
                }
                match pseudo.as_str() {
                    "not" if next > end => {}
                    "hover" => c.hover = true,
                    "before" => c.before = true,
                    "after" => c.after = true,
                    "root" => c.name = Some("html"),
                    _ => c.other = true,
                }
                rest = &rest[next..];
            }
            '*' => rest = &rest[1..],
            '[' => {
                let Some((class, after)) = class_attribute(rest) else {
                    c.other = true;
                    break;
                };
                c.classes.push(class);
                rest = after;
            }
            _ if ch.is_ascii_alphabetic() => {
                let end = ident_end(rest);
                c.name = Some(&rest[..end]);
                rest = &rest[end..];
            }
            _ => {
                c.other = true;
                break;
            }
        }
    }
    c
}

/// `[class*="chat_"]`, `[class^=chat-]`, as themes write a class without
/// its hash: the class with what ends its name (`chat_`), and what follows.
/// None: another attribute, or not a class's start (`[class*=Bar]`).
fn class_attribute(s: &str) -> Option<(&str, &str)> {
    let close = s.find(']')?;
    let inner = s[1..close].trim().strip_prefix("class")?.trim_start();
    let value = inner.strip_prefix("*=").or_else(|| inner.strip_prefix("^="))?.trim();
    let value = value.strip_suffix(" i").unwrap_or(value).trim().trim_matches(['"', '\'']).trim_start();
    (value.len() > 1 && value.ends_with(['_', '-']) && ident_end(value) == value.len()).then_some((value, &s[close + 1..]))
}

/// Whether a compound is the page itself, which every element is inside:
/// `html`, `body`, `#app-mount`, the page's root classes, and the classes
/// Discord sets on `html`, which have no hash (`.theme-dark`,
/// `.visual-refresh`, `.mouse-mode`).
fn is_page(c: &Compound) -> bool {
    !c.other
        && !c.hover
        && !c.before
        && !c.after
        && c.name.is_none_or(|n| n.eq_ignore_ascii_case("html") || n.eq_ignore_ascii_case("body"))
        && c.id.is_none_or(|id| id == "app-mount")
        && c.classes.iter().all(|cl| match split_hash(cl) {
            (_, None) => true,
            (base, Some(_)) => ROOT_CLASSES.iter().any(|(b, _)| *b == base),
        })
}

/// Which of the page's root elements a compound is, if one: its depth and
/// key (see [`Root`]). The classes Discord sets on `html` may be with it
/// (`body.theme-dark`), and `#app-mount` with its own.
fn root<'a>(c: &Compound<'a>) -> Option<(u8, &'a str)> {
    if c.other || c.hover {
        return None;
    }
    let mut hashed = c.classes.iter().filter(|t| split_hash(t).1.is_some());
    let class = hashed.next();
    if hashed.next().is_some() {
        return None;
    }
    let of_class = |token: &&'a str| ROOT_CLASSES.iter().find(|(b, _)| *b == split_hash(token).0).map(|(_, depth)| if *depth == 2 { (2, "appMount") } else { (*depth, *token) });
    match (c.name, c.id, class) {
        (Some(n), None, None) if n.eq_ignore_ascii_case("html") => Some((0, "html")),
        (Some(n), None, None) if n.eq_ignore_ascii_case("body") => Some((1, "body")),
        (None, Some("app-mount"), None) => Some((2, "appMount")),
        (None, Some("app-mount"), Some(token)) => of_class(token).filter(|(depth, _)| *depth == 2),
        (None, None, Some(token)) => of_class(token),
        _ => None,
    }
}

/// A selector's compound selectors, outermost first. None for one with a
/// sibling combinator (`+`, `~`): it picks elements by what is next to them.
pub(super) fn compounds(selector: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, None);
    for (i, ch) in selector.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '+' | '~' if depth == 0 => return None,
            _ => {}
        }
        let gap = depth == 0 && (ch.is_whitespace() || ch == '>');
        match (gap, start) {
            (true, Some(s)) => {
                out.push(&selector[s..i]);
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push(&selector[s..]);
    }
    Some(out)
}

/// The length of the CSS identifier `s` starts with.
fn ident_end(s: &str) -> usize {
    s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).unwrap_or(s.len())
}

/// A class name's base and Discord's hash: `chat_z_gUBg` → (`chat`,
/// `z_gUBg`), and the older `actionButton-2ae9DJ` → (`actionButton`,
/// `2ae9DJ`). A name without one (`theme-dark`) is its own base; one that
/// ends on the separator (from `[class*="chat_"]`) has an empty hash.
fn split_hash(token: &str) -> (&str, Option<&str>) {
    let n = token.len();
    if let Some(base) = token.strip_suffix(['_', '-']) {
        return (base.trim_end_matches('_'), Some(""));
    }
    if n > 7 && token.is_char_boundary(n - 7) && token.is_char_boundary(n - 6) {
        let (base, hash) = (&token[..n - 7], &token[n - 6..]);
        match token.as_bytes()[n - 7] {
            b'_' => return (base, Some(hash)),
            // (`full-motion`, `theme-midnight`: words, not hashes.)
            b'-' if hash.bytes().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()) => return (base, Some(hash)),
            _ => {}
        }
    }
    (token, None)
}

/// Every hashed class the CSS names, by hash: Discord's CSS modules, as far
/// as the theme shows them.
fn modules<'a>(css: &'a [Rule<'_>]) -> Modules<'a> {
    let mut out: Modules = HashMap::new();
    for rule in css {
        let mut rest: &str = &rule.selector;
        while let Some(dot) = rest.find('.') {
            let after = &rest[dot + 1..];
            let end = ident_end(after);
            if let (base, Some(hash)) = split_hash(&after[..end]) {
                if !hash.is_empty() {
                    out.entry(hash).or_default().insert(base);
                }
            }
            rest = &after[end..];
        }
    }
    out
}

/// The value a property ends up with on an element: later rules win, and an
/// `!important` declaration over the rest.
struct Decided<T> {
    value: T,
    important: bool,
    /// The selector that set it, as written.
    selector: String,
}

fn decide<T>(slot: &mut Option<Decided<T>>, value: T, important: bool, selector: &str) {
    if slot.as_ref().is_none_or(|d| important || !d.important) {
        *slot = Some(Decided { value, important, selector: selector.split_whitespace().collect::<Vec<_>>().join(" ") });
    }
}

/// Values that leave a background clear.
fn is_clear(value: &str) -> bool {
    ["initial", "unset", "revert", "revert-layer", "none"].iter().any(|k| value.eq_ignore_ascii_case(k))
}

/// What `background-color` is set to. None: a colour RustCord can't read
/// (`inherit` and `currentcolor` among them).
fn plain_color(value: &str) -> Option<Rgba> {
    let value = value.trim();
    if is_clear(value) {
        return Some(CLEAR);
    }
    parse_color(value)
}

/// The colour a `background` shorthand paints: its last layer's, clear when
/// it names none (the shorthand resets it). None: one RustCord can't read.
fn shorthand_color(value: &str) -> Option<Rgba> {
    let value = value.trim();
    if is_clear(value) {
        return Some(CLEAR);
    }
    let layers = split_top(value, |c| c == ',');
    let last = layers.last().copied().unwrap_or_default();
    for token in split_top(last, char::is_whitespace).into_iter().filter(|t| !t.is_empty()) {
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("url(") || lower.contains("gradient(") || lower.starts_with("image-set(") {
            continue;
        }
        if let Some(c) = parse_color(token) {
            return Some(c);
        }
        if lower.starts_with('#') || (lower.contains('(') && !lower.starts_with("calc(")) {
            return None;
        }
    }
    Some(CLEAR)
}

/// A `filter`'s or `backdrop-filter`'s blur, saturation and brightness
/// (anything else in it is left out; `none` is none of them).
fn backdrop(value: &str) -> Backdrop {
    let mut b = Backdrop::default();
    let mut rest = value.trim();
    while let Some(open) = rest.find('(') {
        let Some(close) = matching_paren(rest, open + 1) else { break };
        let name = rest[..open].trim().to_ascii_lowercase();
        let arg = super::eval_calcs(rest[open + 1..close].trim()).trim().to_ascii_lowercase();
        let number = || match arg.strip_suffix('%') {
            Some(pct) => pct.trim().parse::<f32>().ok().map(|v| v / 100.0),
            None => arg.parse::<f32>().ok(),
        };
        match name.as_str() {
            "blur" => {
                if let Some(px) = arg.strip_suffix("px").map(str::trim).or((arg == "0").then_some("0")).and_then(|v| v.parse::<f32>().ok()) {
                    b.blur = px.clamp(0.0, 100.0);
                }
            }
            "saturate" => b.saturate = number().map_or(b.saturate, |v| v.clamp(0.0, 10.0)),
            "brightness" => b.brightness = number().map_or(b.brightness, |v| v.clamp(0.0, 10.0)),
            _ => {}
        }
        rest = &rest[close + 1..];
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_names() {
        assert_eq!(split_hash("chat_z_gUBg"), ("chat", Some("z_gUBg")));
        assert_eq!(split_hash("root__KoJTP"), ("root", Some("_KoJTP")));
        assert_eq!(split_hash("actionButton-2ae9DJ"), ("actionButton", Some("2ae9DJ")));
        assert_eq!(split_hash("channelTextArea_2x8-Qn"), ("channelTextArea", Some("2x8-Qn")));
        for word in ["theme-dark", "full-motion", "theme-midnight", "user-profile-popout", "visual-refresh"] {
            assert_eq!(split_hash(word), (word, None));
        }
    }

    #[test]
    fn which_elements_a_rule_paints() {
        let css = ".cozy_2i8Bfm{} .wrapper_2i8Bfm{} .message_LE5yVN{} .unreadMentionsIndicatorTop_5dqHTG{} .sidebar_pog62O{} .sidebarList_pog62O{} .fixedContent_cR4ic2{}".replace("{}", "{a:b}");
        let css = css.as_str();
        let css = crate::theme::rules::parse(css, None);
        let modules = modules(&css);
        let t = |s: &'static str| targets(s, "theme-darker", &modules);
        assert_eq!(t(".sidebar_pog62O"), [Target::Surface(1, 0, false), Target::Backdrop("sidebar_pog62O")]);
        assert_eq!(t(".theme-dark .visual-refresh .sidebar_pog62O:not(.x_abc123)").len(), 2);
        assert_eq!(t(".chatContent_z_gUBg"), [Target::Surface(2, 1, false)]);
        assert_eq!(t(".menu_M3qk4j::before"), [Target::Surface(5, 0, true)]);
        assert_eq!(t(".mouse-mode.full-motion .wrapper_2i8Bfm:hover"), [Target::Surface(7, 0, false)]);
        assert_eq!(t(".wrapper_2i8Bfm"), [Target::Surface(6, 0, false)]);
        assert_eq!(t(".wrapper_5dqHTG"), [Target::Surface(0, 0, false)]);
        // Of two sidebars, the channel list's (Settings has the other); one
        // alone is the channel list.
        assert!(t(".sidebar_cR4ic2").is_empty());
        assert_eq!(targets(".chat_UU236g", "theme-darker", &modules), [Target::Surface(2, 0, false), Target::Backdrop("chat_UU236g")]);
        assert_eq!(t(".appMount_gEkNtR"), [Target::Root(2, "appMount", Layer::Own)]);
        assert_eq!(t("#app-mount"), [Target::Root(2, "appMount", Layer::Own)]);
        assert_eq!(t(".bg_Fd0FEH"), [Target::Root(4, "bg_Fd0FEH", Layer::Own)]);
        assert_eq!(t("body"), [Target::Root(1, "body", Layer::Own)]);
        assert_eq!(t(":root"), [Target::Root(0, "html", Layer::Own)]);
        assert_eq!(t("body.theme-dark::after"), [Target::Root(1, "body", Layer::After)]);
        assert_eq!(t("#app-mount.appMount_gEkNtR"), [Target::Root(2, "appMount", Layer::Own)]);
        assert_eq!(t(".appMount__51fd7::before"), [Target::Root(2, "appMount", Layer::Before)]);
        // Classes without their hashes, where the name alone says enough.
        assert_eq!(t("[class^=\"bg_\"]"), [Target::Root(4, "bg_", Layer::Own)]);
        assert_eq!(t("#app-mount [class*='panels_']"), [Target::Surface(3, 0, false)]);
        assert_eq!(t("[class*=\"chat-\"]").len(), 2);
        assert!(t("[class*=wrapper_]").is_empty() && t("[class*=panels]").is_empty() && t("[id*=chat_]").is_empty());
        // Not the main surfaces: a chat inside one page, a message elsewhere,
        // a focused box, a light-theme rule, a wrapper of anything.
        for other in [
            ".container_xTP3zy .chat_z_gUBg",
            ".message_LE5yVN",
            ".channelTextArea_2x8-Qn:focus-within",
            ".theme-light .chat_z_gUBg",
            ".wrapper_ST_Y69",
            ".menu_M3qk4j#image-context",
            ".a_bcdefg + .chat_z_gUBg",
            ".sidebar_pog62O::after",
            "#app-mount .x_abc123",
            ":is(html,body,.appMount_gEkNtR)",
        ] {
            assert!(t(other).is_empty(), "{other}");
        }
    }

    #[test]
    fn background_values() {
        assert_eq!(shorthand_color("0 0"), Some(CLEAR));
        assert_eq!(shorthand_color("url(https://a.example/b.png) center / cover no-repeat"), Some(CLEAR));
        assert_eq!(shorthand_color("rgba(255,255,255, 0.125)"), Some([255, 255, 255, 32]));
        assert_eq!(shorthand_color("linear-gradient(red, blue), #102030 url(x.png)"), Some([0x10, 0x20, 0x30, 255]));
        assert_eq!(shorthand_color("color-mix(in srgb, red, blue)"), None);
        assert_eq!(plain_color("initial"), Some(CLEAR));
        assert_eq!(plain_color("inherit"), None);
        let b = backdrop("blur(6px) saturate(150%) brightness(1.1)");
        assert_eq!((b.blur, b.saturate, b.brightness), (6.0, 1.5, 1.1));
        assert_eq!(backdrop("saturate(calc(1 * 1.2))").saturate, 1.2);
        assert!(backdrop("none").is_plain());
        assert_eq!(over([0, 0, 0, 204], [0, 0, 0, 153]), [0, 0, 0, 235]);
        assert_eq!(over([10, 20, 30, 0], [200, 100, 50, 0]), CLEAR);
    }

    #[test]
    fn a_picture_under_the_app() {
        // ClearVision's shape: the picture on `.bg_` with a negative
        // z-index, so the `.app_` elements around it shade it, and the
        // chat's content darker still.
        let css = r#"
            :root { --background-shading: rgba(0, 0, 0, 0.6); --background-image: url(https://example.com/sapphire.jpg); }
            :is(html,body,.appMount_gEkNtR) { background: none }
            .app_YRXZu0 { background: var(--background-shading) }
            .app_QbT-Jy { background: hsl(from var(--background-shading) h s l/calc(100% * 0.1)) }
            .bg_Fd0FEH { background: var(--background-image) center/cover no-repeat; z-index: -1 }
            .chat_z_gUBg { background: rgba(0,0,0,0) }
            .chatContent_z_gUBg { background: hsl(from var(--background-shading) h s l/calc(100% * 0.4)) }
            .sidebar_pog62O { background: rgba(0,0,0,0) }
        "#;
        let t = super::super::translate(css);
        assert_eq!(t.wallpaper.as_deref(), Some("https://example.com/sapphire.jpg"));
        assert_eq!(t.palette.get("bg_secondary"), Some([0, 0, 0, 163]));
        assert_eq!(t.palette.get("bg_primary"), Some([0, 0, 0, 200]));
        // Over panels that hide it all, RustCord sees to it that it shows.
        let opaque = css.replace("rgba(0,0,0,0)", "#101010").replace("rgba(0, 0, 0, 0.6)", "#101010") + ".wrapper_5dqHTG { background: #101010 } .guilds_5dqHTG { background: #101010 }";
        let covered = super::super::translate(&opaque);
        assert!(covered.wallpaper.is_some() && !covered.see_through);
        // The picture on a layer of the page's root, shaded by the app over it.
        let layer = super::super::translate("body::after { background: url(https://a.example/b.png); filter: blur(4px); } #app-mount { background: rgba(0,0,0,0.5) } #app-mount::before { width: 20px; background: url(https://a.example/logo.png) }");
        assert_eq!(layer.wallpaper.as_deref(), Some("https://a.example/b.png"));
        assert_eq!((layer.palette.get("bg_primary"), layer.backdrop.blur), (Some([0, 0, 0, 128]), 4.0));
        // A cover for an animation isn't a shade, half of one is, and what is
        // for another system isn't read.
        let effect = super::super::translate("body { background: url(https://a.example/b.png) } #app-mount::before { background: #000; z-index: 2500 } .bg_Fd0FEH::after { background: #000; opacity: 0 } .app_YRXZu0::after { background: #000; opacity: 50% } .platform-none .bg_Fd0FEH { background: red }");
        assert_eq!(effect.palette.get("bg_primary"), Some([0, 0, 0, 128]));
        // Without the z-index, `.bg_` lies inside the `.app_`s: nothing over it.
        let t = super::super::translate(&css.replace("z-index: -1", ""));
        assert_eq!(t.palette.get("bg_secondary"), Some(CLEAR));
    }
}
