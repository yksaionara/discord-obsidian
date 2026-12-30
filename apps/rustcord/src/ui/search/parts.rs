//! The search box's text cut into filters, their values and words, and which
//! of them is being typed: what Discord web's search tokenizer does (read
//! 2026-12-28). A filter's name starts a word here, where Discord also takes
//! the "in:" out of "admin:".

use super::Filter;
use discord::model::Id;

/// A word of the text, or a filter with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Token<'a> {
    pub start: usize,
    pub filter: Option<Filter>,
    /// Where the filter's name ends (`start`, for a word).
    pub named: usize,
    /// Where `value` starts.
    pub from: usize,
    /// The word, or the value as typed: with its quotes, "" while it's missing.
    pub value: &'a str,
}

impl Token<'_> {
    /// Where it ends, its value included.
    pub fn end(&self) -> usize {
        self.from + self.value.len()
    }
}

/// How long a person's name with an old tag ("Some Bot#1234") is at the
/// start of `text`: up to its four digits, with no other "@", "#" or ":".
fn tagged(text: &str) -> Option<usize> {
    let at = text.find(['@', '#', ':'])?;
    let digits = text[at..].strip_prefix('#')?;
    let four = digits.len() >= 4 && digits.bytes().take(4).all(|b| b.is_ascii_digit());
    let ends = digits.chars().nth(4).is_none_or(char::is_whitespace);
    (at > 0 && four && ends).then_some(at + 5)
}

/// The text's words and filters, in order.
pub(super) fn tokens(text: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    // The next word's start, from `at` on.
    let word_at = |at: usize| Some(at + text[at..].find(|c: char| !c.is_whitespace())?);
    let word_end = |start: usize| text[start..].find(char::is_whitespace).map_or(text.len(), |n| start + n);
    while let Some(start) = word_at(at) {
        let end = word_end(start);
        let Some((filter, name)) = Filter::split(&text[start..end]) else {
            out.push(Token { start, filter: None, named: start, from: start, value: &text[start..end] });
            at = end;
            continue;
        };
        let named = start + name;
        // The value: right after the colon, or the next word when that isn't
        // a filter of its own.
        let begin = match word_at(named) {
            Some(b) if b == named || Filter::split(&text[b..word_end(b)]).is_none() => b,
            _ => {
                out.push(Token { start, filter: Some(filter), named, from: named, value: "" });
                at = named;
                continue;
            }
        };
        let rest = &text[begin..];
        let len = if let Some(quoted) = rest.strip_prefix('"') {
            // To the closing quote (and what's stuck to it), or all of it.
            let mut escaped = false;
            let closes = |c: char| {
                let quote = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                quote
            };
            let close = quoted.find(closes).map(|i| i + 2);
            close.map_or(rest.len(), |c| c + rest[c..].find(char::is_whitespace).unwrap_or(rest.len() - c))
        } else if matches!(filter, Filter::From | Filter::Mentions) {
            tagged(rest).unwrap_or_else(|| word_end(begin) - begin)
        } else {
            word_end(begin) - begin
        };
        out.push(Token { start, filter: Some(filter), named, from: begin, value: &text[begin..begin + len] });
        at = begin + len;
    }
    out
}

/// A value without the quotes it was typed in.
pub(super) fn unquoted(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"') else { return value.to_string() };
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' { chars.next().unwrap_or(c) } else { c });
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the list under the box is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asks<'a> {
    /// Nothing is typed.
    Nothing,
    /// The value of a filter, which goes in `from..to`.
    Value { filter: Filter, value: &'a str, from: usize, to: usize },
    /// Words (none, after a filter with its value), which are `from..to`.
    Words { words: &'a str, from: usize, to: usize },
}

/// What's typed at `caret`, a byte in `text`. `stands` says whether a filter
/// has a value it can use: one that isn't yet goes on over the next words, as
/// a name with a space does ("from: Jane Do"). A pick replaces the part it
/// answers, up to the end of the caret's word.
pub(super) fn asks(text: &str, caret: usize, stands: impl Fn(Filter, &str) -> bool) -> Asks<'_> {
    if text.trim().is_empty() {
        return Asks::Nothing;
    }
    let mut caret = caret.min(text.len());
    while !text.is_char_boundary(caret) {
        caret -= 1;
    }
    let here = caret + text[caret..].find(char::is_whitespace).unwrap_or(text.len() - caret);
    // Where the words at the caret start, and the filter they're for.
    let mut from = 0;
    let mut waiting: Option<(Filter, usize)> = None;
    let words = |from: usize, to: usize, waiting: Option<(Filter, usize)>| {
        let words = text[from..to].trim();
        match waiting {
            Some((filter, named)) => Asks::Value { filter, value: words, from: named, to },
            None => Asks::Words { words, from, to },
        }
    };
    let all = tokens(text);
    for (i, t) in all.iter().enumerate() {
        let Some(filter) = t.filter else { continue };
        if caret <= t.start {
            return words(from, here.min(t.start), waiting);
        }
        // In the filter's own name.
        if caret < t.named {
            return Asks::Words { words: "", from: t.start, to: t.start };
        }
        if t.value.is_empty() {
            // (Only another filter, or nothing, can follow.)
            let next = all.get(i + 1).map_or(text.len(), |n| n.start);
            if caret <= next {
                return Asks::Value { filter, value: "", from: t.named, to: here.min(next) };
            }
            (from, waiting) = (t.named, None);
            continue;
        }
        let end = t.end();
        if caret <= end {
            return Asks::Value { filter, value: t.value, from: t.named, to: end };
        }
        let open = !t.value.starts_with('"') && !stands(filter, t.value);
        (from, waiting) = if open { (t.from, Some((filter, t.named))) } else { (end, None) };
    }
    words(from, here, waiting)
}

/// The ID `text` is, alone or as a mention ("<@123>"): 17 to 20 digits.
pub(super) fn pasted_id(text: &str) -> Option<Id> {
    let text = text.trim();
    let inner = text.strip_prefix('<').and_then(|t| t.strip_suffix('>')).map(|t| t.trim_start_matches(['@', '!', '#']));
    let digits = inner.unwrap_or(text).trim_start_matches(['@', '#']);
    let is_id = (17..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    is_id.then(|| digits.parse().ok().map(Id)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(text: &str) -> Vec<(Option<Filter>, String)> {
        tokens(text).into_iter().map(|t| (t.filter, unquoted(t.value))).collect()
    }

    #[test]
    fn filters_and_words_are_told_apart() {
        assert_eq!(
            cut("hello from: vr has:IMAGE world in:#general pinned:"),
            [
                (None, "hello".into()),
                (Some(Filter::From), "vr".into()),
                (Some(Filter::Has), "IMAGE".into()),
                (None, "world".into()),
                (Some(Filter::In), "#general".into()),
                (Some(Filter::Pinned), String::new()),
            ]
        );
        // A filter straight after a filter isn't the first one's value.
        assert_eq!(cut("from: has:link"), [(Some(Filter::From), String::new()), (Some(Filter::Has), "link".into())]);
        // "on:" is "during:", as on Discord; "admin:" is a word.
        assert_eq!(cut("on:today admin: hi"), [(Some(Filter::During), "today".into()), (None, "admin:".into()), (None, "hi".into())]);
    }

    #[test]
    fn values_with_spaces_stay_whole() {
        assert_eq!(cut("in:\"Road Trip\" hi"), [(Some(Filter::In), "Road Trip".into()), (None, "hi".into())]);
        assert_eq!(cut("in: \"a b\""), [(Some(Filter::In), "a b".into())]);
        assert_eq!(cut("in:\"Road "), [(Some(Filter::In), "Road".into())]);
        assert_eq!(cut(r#"in:"a \"b\" c" d"#), [(Some(Filter::In), "a \"b\" c".into()), (None, "d".into())]);
        // A bot's old tag, as a pick writes it.
        assert_eq!(cut("from: Carl Bot#1234 hi"), [(Some(Filter::From), "Carl Bot#1234".into()), (None, "hi".into())]);
        assert_eq!(cut("from: jo in:#general#1234"), [(Some(Filter::From), "jo".into()), (Some(Filter::In), "#general#1234".into())]);
        assert_eq!(cut("from: jo #1234567"), [(Some(Filter::From), "jo".into()), (None, "#1234567".into())]);
    }

    /// Everyone and every channel in these tests is known by one of these.
    fn known(_: Filter, value: &str) -> bool {
        ["vr", "jo", "general", "link", "900000000000000555"].contains(&value)
    }

    fn at(text: &str, caret: usize) -> Asks<'_> {
        asks(text, caret, known)
    }

    fn value(filter: Filter, value: &str, from: usize, to: usize) -> Asks<'_> {
        Asks::Value { filter, value, from, to }
    }

    fn free(words: &str, from: usize, to: usize) -> Asks<'_> {
        Asks::Words { words, from, to }
    }

    #[test]
    fn what_is_being_typed_is_found() {
        let end = |text: &'static str| at(text, text.len());
        assert_eq!(end(""), Asks::Nothing);
        assert_eq!(end("  "), Asks::Nothing);
        assert_eq!(end("hello wor"), free("hello wor", 0, 9));
        assert_eq!(end("from:"), value(Filter::From, "", 5, 5));
        assert_eq!(end("from: "), value(Filter::From, "", 5, 6));
        assert_eq!(end("hi from: v"), value(Filter::From, "v", 8, 10));
        // A space after a value that stands: it's done, and words start.
        assert_eq!(end("from: vr "), free("", 8, 9));
        assert_eq!(end("from: vr 900000000000000555"), free("900000000000000555", 8, 27));
        // One that doesn't goes on: the name may have a space in it.
        assert_eq!(end("from: Jane D"), value(Filter::From, "Jane D", 5, 12));
        assert_eq!(end("hi from: Jane "), value(Filter::From, "Jane", 8, 14));
        assert_eq!(end("in:\"Road Tr"), value(Filter::In, "\"Road Tr", 3, 11));
        assert_eq!(end("in:\"Road Trip\" "), free("", 14, 15));
        // A no-break space (two bytes) between words, as pasted from a page.
        assert_eq!(end("hello\u{a0}world"), free("hello\u{a0}world", 0, 12));
        assert_eq!(end("hello\u{a0}from:\u{a0}v"), value(Filter::From, "v", 12, 15));
    }

    #[test]
    fn the_caret_says_which_part_is_being_typed() {
        // In the middle of a longer search, what follows is left alone.
        let text = "from: jo has: link cats";
        assert_eq!(at(text, 8), value(Filter::From, "jo", 5, 8));
        assert_eq!(at(text, 7), value(Filter::From, "jo", 5, 8));
        assert_eq!(at(text, 16), value(Filter::Has, "link", 13, 18));
        assert_eq!(at(text, 23), free("cats", 18, 23));
        // In a filter's name: nothing to pick from.
        assert_eq!(at(text, 2), free("", 0, 0));
        // Before a filter: the words in front of it, or the one without a value.
        assert_eq!(at("cats has:link", 2), free("cats", 0, 4));
        assert_eq!(at("from: has:link cats", 6), value(Filter::From, "", 5, 6));
        assert_eq!(at("from: has:link cats", 19), free("cats", 14, 19));
        // Never inside a letter.
        assert_eq!(at("n\u{e9}", 2), free("n\u{e9}", 0, 3));
    }

    #[test]
    fn pasted_ids_are_recognised() {
        let id = Some(Id(900000000000000555));
        for text in ["900000000000000555", " 900000000000000555 ", "<@900000000000000555>", "<@!900000000000000555>", "@900000000000000555", "<#900000000000000555>"] {
            assert_eq!(pasted_id(text), id, "{text}");
        }
        for text in ["", "9000000000000005", "900000000000000555x", "123456789012345678901", "ferris_the_crab", "<@>", "99999999999999999999"] {
            assert_eq!(pasted_id(text), None, "{text}");
        }
    }
}
