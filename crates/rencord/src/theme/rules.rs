//! A theme's CSS as a plain list of rules. Rules nested in another rule get
//! its selector in front (`.a { &:hover { … } }` is `.a:hover { … }`), those
//! inside `@media`, `@supports`, `@container` and `@layer` count like the
//! rest, and what is no rule (`@import …;`, `@font-face`, `@keyframes`) is
//! left out.

use super::resolve;
use std::borrow::Cow;
use std::collections::HashMap;

pub(super) struct Rule<'a> {
    pub selector: Cow<'a, str>,
    /// Its own declarations, without the rules nested in it.
    pub body: &'a str,
}

/// Most selectors two nested lists may multiply into.
const MAX_ALTERNATIVES: usize = 64;
/// How deep rules may nest: no real theme gets near it.
const MAX_DEPTH: usize = 32;

/// Whose declarations an open block holds.
#[derive(Clone)]
enum Of<'a> {
    /// No rule's: the file itself, or an at-rule in it.
    Page,
    Rule(Cow<'a, str>),
    /// Something that isn't read (`@font-face`, a step of `@keyframes`,
    /// what a switch leaves off).
    Nothing,
}

/// The rules of `css` (without comments), in order. With `switches` (the
/// theme's variables), what is inside `@container style(--name: value)`
/// counts only if the variable has that value.
pub(super) fn parse<'a>(css: &'a str, switches: Option<&HashMap<String, String>>) -> Vec<Rule<'a>> {
    let bytes = css.as_bytes();
    let mut out: Vec<Rule<'a>> = Vec::new();
    let mut open: Vec<Of<'a>> = vec![Of::Page];
    // What comes since the last brace, and since the last `;` in it.
    let (mut from, mut after) = (0, 0);
    let (mut i, mut quote, mut parens) = (0, None, 0usize);
    while i < bytes.len() {
        let c = bytes[i];
        match (quote, c) {
            (_, b'\\') => i += 1,
            (Some(q), _) if c == q || c == b'\n' => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(c),
            (None, b'(') => parens += 1,
            (None, b')') => parens = parens.saturating_sub(1),
            (None, b';') if parens == 0 => {
                after = i + 1;
                if open.len() == 1 {
                    from = after;
                }
            }
            (None, b'{') if parens == 0 => {
                let of = open.last().cloned().unwrap_or(Of::Page);
                push(&mut out, &of, &css[from..after]);
                let inner = if open.len() > MAX_DEPTH { Of::Nothing } else { inside(of, css[after..i].trim(), switches) };
                open.push(inner);
                (from, after) = (i + 1, i + 1);
            }
            (None, b'}') if parens == 0 => {
                if let Some(of) = open.last() {
                    push(&mut out, of, &css[from..i]);
                }
                if open.len() > 1 {
                    open.pop();
                }
                (from, after) = (i + 1, i + 1);
            }
            _ => {}
        }
        i += 1;
    }
    // (A rule still open at the end of the file ends there, as in a browser.)
    if let Some(of) = open.last() {
        push(&mut out, of, &css[from..]);
    }
    out
}

fn push<'a>(out: &mut Vec<Rule<'a>>, of: &Of<'a>, body: &'a str) {
    if let (Of::Rule(selector), false) = (of, body.trim().is_empty()) {
        out.push(Rule { selector: selector.clone(), body });
    }
}

/// Whose declarations the block `head { … }` holds, inside `of`'s.
fn inside<'a>(of: Of<'a>, head: &'a str, switches: Option<&HashMap<String, String>>) -> Of<'a> {
    if let Some(at) = head.strip_prefix('@') {
        let name = at.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).next().unwrap_or_default().to_ascii_lowercase();
        let grouping = ["media", "supports", "container", "layer", "scope", "starting-style", "document"].contains(&name.as_str());
        let on = switches.is_none_or(|vars| name != "container" || switched_on(at, vars));
        return if grouping && on { of } else { Of::Nothing };
    }
    match of {
        Of::Page => Of::Rule(Cow::Borrowed(head)),
        Of::Rule(outer) => Of::Rule(Cow::Owned(nested(&outer, head))),
        Of::Nothing => Of::Nothing,
    }
}

/// A nested rule's whole selector: `&` stands for the outer one, which
/// comes in front of a selector that doesn't name it.
fn nested(outer: &str, inner: &str) -> String {
    let (outer, inner) = (alternatives(outer), alternatives(inner));
    let mut out = Vec::new();
    for i in &inner {
        for o in &outer {
            if out.len() >= MAX_ALTERNATIVES {
                break;
            }
            out.push(if i.contains('&') { i.replace('&', o) } else { format!("{o} {i}") });
        }
    }
    out.join(", ")
}

fn alternatives(selector: &str) -> Vec<&str> {
    split_top(selector, |c| c == ',').into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// Whether every `style(--name: value)` a `@container` rule asks for holds
/// (`not` and the sizes such a rule may ask for aren't looked at).
fn switched_on(rule: &str, vars: &HashMap<String, String>) -> bool {
    if rule.contains(" not ") || rule.contains(" or ") {
        return true;
    }
    rule.split("style(").skip(1).all(|q| {
        let Some((name, value)) = q.split_once(')').and_then(|(q, _)| q.split_once(':')) else { return true };
        let name = name.trim();
        !name.starts_with("--") || vars.get(name).is_some_and(|v| resolve(v, vars, 0).trim().eq_ignore_ascii_case(value.trim()))
    })
}

/// Calls `f(selector, declarations)` for every rule, in order.
pub(super) fn each_rule<'a>(rules: &'a [Rule<'_>], mut f: impl FnMut(&'a str, &'a str)) {
    for r in rules {
        f(&r.selector, r.body);
    }
}

/// A rule's declarations: (property, value without `!important`).
pub(super) fn declarations(body: &str) -> impl Iterator<Item = (&str, &str)> {
    declarations_flagged(body).map(|(name, value, _)| (name, value))
}

/// [`declarations`], each with whether it is `!important`.
pub(super) fn declarations_flagged(body: &str) -> impl Iterator<Item = (&str, &str, bool)> {
    // (The `;` inside `url(data:image/png;base64,…)` ends nothing.)
    split_top(body, |c| c == ';').into_iter().filter_map(|decl| decl.split_once(':')).map(|(name, value)| {
        let value = value.trim();
        (name.trim(), value.trim_end_matches("!important").trim(), value.ends_with("!important"))
    })
}

/// `s` cut where `at` says, outside brackets, parentheses and quotes.
pub(super) fn split_top(s: &str, at: impl Fn(char) -> bool) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut from) = (0i32, 0);
    let (mut quote, mut escaped) = (None, false);
    for (i, ch) in s.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match (quote, ch) {
            (_, '\\') => escaped = true,
            (Some(q), _) if ch == q || ch == '\n' => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth -= 1,
            _ if depth <= 0 && at(ch) => {
                out.push(&s[from..i]);
                from = i + ch.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(css: &str) -> Vec<(String, String)> {
        parse(css, None).into_iter().map(|r| (r.selector.into_owned(), r.body.split_whitespace().collect::<Vec<_>>().join(" "))).collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn a_rule_left_open_ends_with_the_file() {
        assert_eq!(flat(".a { color: red } .b { color: blue"), pairs(&[(".a", "color: red"), (".b", "color: blue")]));
        assert_eq!(flat(".a { color: red; &:hover { color: blue;"), pairs(&[(".a", "color: red;"), (".a:hover", "color: blue;")]));
        assert_eq!(flat(".a { color: red } @media (min-width: 1px) {"), pairs(&[(".a", "color: red")]));
        assert_eq!(flat(".a { color: red } \\"), pairs(&[(".a", "color: red")]));
    }

    #[test]
    fn statements_and_at_rules_are_no_selectors() {
        let css = r#"@charset "utf-8";@import url("https://a.example/x;y.css");.a{color:red}@media (min-width:1px){.b{color:blue}}
            @font-face { font-family: X; src: url(x.woff2) } @keyframes k { from { top: 0 } 50% { top: 1px } } .c { color: green }"#;
        assert_eq!(flat(css), pairs(&[(".a", "color:red"), (".b", "color:blue"), (".c", "color: green")]));
    }

    #[test]
    fn nested_rules_get_their_parents() {
        let css = ".a, .b { color: red; &:hover { color: blue; } .c { top: 0 } @media print { left: 0 } > .d { top: 1px } bottom: 0 }";
        assert_eq!(
            flat(css),
            pairs(&[(".a, .b", "color: red;"), (".a:hover, .b:hover", "color: blue;"), (".a .c, .b .c", "top: 0"), (".a, .b", "left: 0"), (".a > .d, .b > .d", "top: 1px"), (".a, .b", "bottom: 0")])
        );
    }

    #[test]
    fn braces_and_semicolons_in_links_are_text() {
        let css = r##".a { background: url("data:image/svg+xml;utf8,<svg><style>a{b:c;}</style></svg>"); color: red } .b { background: url(data:image/png;base64,AA==) }"##;
        let rules = parse(css, None);
        assert_eq!(rules.len(), 2);
        let first: Vec<_> = declarations(rules[0].body).collect();
        assert_eq!(first.len(), 2);
        assert_eq!(first[1], ("color", "red"));
        assert_eq!(declarations(rules[1].body).next(), Some(("background", "url(data:image/png;base64,AA==)")));
    }

    #[test]
    fn switches_leave_rules_out() {
        let css = "body { --blur: off; --pic: on } @container body style(--blur: on) { .a { top: 0 } } @container body style(--pic: on) { .b { top: 0 } }";
        let vars: HashMap<String, String> = [("--blur", "off"), ("--pic", "on")].map(|(a, b)| (a.to_string(), b.to_string())).into();
        let kept: Vec<String> = parse(css, Some(&vars)).into_iter().map(|r| r.selector.into_owned()).collect();
        assert_eq!(kept, ["body", ".b"]);
        assert_eq!(parse(css, None).len(), 3);
    }

    #[test]
    fn broken_css_ends_somewhere() {
        for css in ["{", "}", "}}}.a{b:c}", ".a{b:c", ".a{b:(c}", "@media{", "\\", "'", ".a{b:'c}\n.d{e:f}"] {
            let _ = parse(css, None);
        }
        assert_eq!(flat("}}.a{b:c}").len(), 1);
        // Deep nesting is left out, not followed for ever.
        let deep = ".a{".repeat(5000) + "b:c" + &"}".repeat(5000);
        assert!(parse(&deep, None).is_empty());
    }
}
