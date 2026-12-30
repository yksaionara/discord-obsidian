//! Text cursor changes/interaction, without modifying the text.

use epaint::{
    emoji::emoji_at,
    text::{
        cursor::{CCursor, Cursor},
        Galley,
    },
};

use crate::{epaint, NumExt, Pos2, Rect, Response, Ui};

use super::{CCursorRange, CursorRange};

/// The state of a text cursor selection.
///
/// Used for [`crate::TextEdit`] and [`crate::Label`].
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct TextCursorState {
    cursor_range: Option<CursorRange>,

    /// This is what is easiest to work with when editing text,
    /// so users are more likely to read/write this.
    ccursor_range: Option<CCursorRange>,
}

impl From<CursorRange> for TextCursorState {
    fn from(cursor_range: CursorRange) -> Self {
        Self {
            cursor_range: Some(cursor_range),
            ccursor_range: Some(CCursorRange {
                primary: cursor_range.primary.ccursor,
                secondary: cursor_range.secondary.ccursor,
            }),
        }
    }
}

impl From<CCursorRange> for TextCursorState {
    fn from(ccursor_range: CCursorRange) -> Self {
        Self {
            cursor_range: None,
            ccursor_range: Some(ccursor_range),
        }
    }
}

impl TextCursorState {
    pub fn is_empty(&self) -> bool {
        self.cursor_range.is_none() && self.ccursor_range.is_none()
    }

    /// The currently selected range of characters.
    pub fn char_range(&self) -> Option<CCursorRange> {
        self.ccursor_range.or_else(|| {
            self.cursor_range
                .map(|cursor_range| cursor_range.as_ccursor_range())
        })
    }

    pub fn range(&self, galley: &Galley) -> Option<CursorRange> {
        self.cursor_range
            .map(|cursor_range| {
                // We only use the PCursor (paragraph number, and character offset within that paragraph).
                // This is so that if we resize the [`TextEdit`] region, and text wrapping changes,
                // we keep the same byte character offset from the beginning of the text,
                // even though the number of rows changes
                // (each paragraph can be several rows, due to word wrapping).
                // The column (character offset) should be able to extend beyond the last word so that we can
                // go down and still end up on the same column when we return.
                CursorRange {
                    primary: galley.from_pcursor(cursor_range.primary.pcursor),
                    secondary: galley.from_pcursor(cursor_range.secondary.pcursor),
                }
            })
            .or_else(|| {
                self.ccursor_range.map(|ccursor_range| CursorRange {
                    primary: galley.from_ccursor(ccursor_range.primary),
                    secondary: galley.from_ccursor(ccursor_range.secondary),
                })
            })
    }

    /// Sets the currently selected range of characters.
    pub fn set_char_range(&mut self, ccursor_range: Option<CCursorRange>) {
        self.cursor_range = None;
        self.ccursor_range = ccursor_range;
    }

    pub fn set_range(&mut self, cursor_range: Option<CursorRange>) {
        self.cursor_range = cursor_range;
        self.ccursor_range = None;
    }
}

impl TextCursorState {
    /// Handle clicking and/or dragging text.
    ///
    /// Returns `true` if there was interaction.
    pub fn pointer_interaction(
        &mut self,
        ui: &Ui,
        response: &Response,
        cursor_at_pointer: Cursor,
        galley: &Galley,
        is_being_dragged: bool,
    ) -> bool {
        let text = galley.text();

        if response.double_clicked() {
            // Select word:
            let ccursor_range = select_word_at(text, cursor_at_pointer.ccursor);
            self.set_range(Some(CursorRange {
                primary: galley.from_ccursor(ccursor_range.primary),
                secondary: galley.from_ccursor(ccursor_range.secondary),
            }));
            true
        } else if response.triple_clicked() {
            // Select line:
            let ccursor_range = select_line_at(text, cursor_at_pointer.ccursor);
            self.set_range(Some(CursorRange {
                primary: galley.from_ccursor(ccursor_range.primary),
                secondary: galley.from_ccursor(ccursor_range.secondary),
            }));
            true
        } else if response.sense.drag {
            if response.hovered() && ui.input(|i| i.pointer.any_pressed()) {
                // The start of a drag (or a click).
                if ui.input(|i| i.modifiers.shift) {
                    if let Some(mut cursor_range) = self.range(galley) {
                        cursor_range.primary = cursor_at_pointer;
                        self.set_range(Some(cursor_range));
                    } else {
                        self.set_range(Some(CursorRange::one(cursor_at_pointer)));
                    }
                } else {
                    self.set_range(Some(CursorRange::one(cursor_at_pointer)));
                }
                true
            } else if is_being_dragged {
                // Drag to select text:
                if let Some(mut cursor_range) = self.range(galley) {
                    cursor_range.primary = cursor_at_pointer;
                    self.set_range(Some(cursor_range));
                }
                true
            } else {
                false
            }
        } else {
            false
        }
    }
}

/// The word beside `ccursor` (what a double-click selects), or without one
/// there the spaces or the punctuation it is in, all within its line.
//
// RustCord: words of every script, and "don't" is one of them.
pub fn select_word_at(text: &str, ccursor: CCursor) -> CCursorRange {
    let chars: Vec<char> = text.chars().collect();
    let in_word = |i: usize| {
        is_word_char(chars[i])
            || is_apostrophe(chars[i])
                && i > 0
                && is_word_char(chars[i - 1])
                && chars.get(i + 1).is_some_and(|c| is_word_char(*c))
    };
    let after = ccursor.index;
    let before = after.wrapping_sub(1);
    let sides = [after, before].into_iter().filter(|i| *i < chars.len());
    let Some(at) = sides
        .clone()
        .find(|i| in_word(*i))
        .or_else(|| sides.clone().find(|i| !is_linebreak(chars[*i])))
    else {
        return CCursorRange::one(ccursor);
    };
    let (word, space) = (in_word(at), chars[at].is_whitespace());
    let same = |i: usize| {
        in_word(i) == word && chars[i].is_whitespace() == space && !is_linebreak(chars[i])
    };
    let start = (0..at).rev().take_while(|i| same(*i)).last().unwrap_or(at);
    let end = (at + 1..chars.len()).find(|i| !same(*i));
    CCursorRange::two(
        CCursor {
            index: before_emoji(text, start),
            prefer_next_row: true,
        },
        CCursor::new(behind_emoji(text, end.unwrap_or(chars.len()))),
    )
}

/// `index`, or the start of the emoji it is in the middle of. (RustCord: some
/// begin with punctuation, "‼️" and "#️⃣", where a word would end.)
fn before_emoji(text: &str, index: usize) -> usize {
    emoji_at(text, index).map_or(index, |emoji| emoji.start)
}

/// `index`, or the end of the emoji it is in the middle of.
fn behind_emoji(text: &str, index: usize) -> usize {
    emoji_at(text, index)
        .filter(|emoji| emoji.start < index)
        .map_or(index, |emoji| emoji.end)
}

fn select_line_at(text: &str, ccursor: CCursor) -> CCursorRange {
    if ccursor.index == 0 {
        CCursorRange::two(ccursor, ccursor_next_line(text, ccursor))
    } else {
        let it = text.chars();
        let mut it = it.skip(ccursor.index - 1);
        if let Some(char_before_cursor) = it.next() {
            if let Some(char_after_cursor) = it.next() {
                if (!is_linebreak(char_before_cursor)) && (!is_linebreak(char_after_cursor)) {
                    let min = ccursor_previous_line(text, ccursor + 1);
                    let max = ccursor_next_line(text, min);
                    CCursorRange::two(min, max)
                } else if !is_linebreak(char_before_cursor) {
                    let min = ccursor_previous_line(text, ccursor);
                    let max = ccursor_next_line(text, min);
                    CCursorRange::two(min, max)
                } else if !is_linebreak(char_after_cursor) {
                    let max = ccursor_next_line(text, ccursor);
                    CCursorRange::two(ccursor, max)
                } else {
                    let min = ccursor_previous_line(text, ccursor);
                    let max = ccursor_next_line(text, ccursor);
                    CCursorRange::two(min, max)
                }
            } else {
                let min = ccursor_previous_line(text, ccursor);
                CCursorRange::two(min, ccursor)
            }
        } else {
            let max = ccursor_next_line(text, ccursor);
            CCursorRange::two(ccursor, max)
        }
    }
}

pub fn ccursor_next_word(text: &str, ccursor: CCursor) -> CCursor {
    let rest = &text[byte_index_from_char_index(text, ccursor.index)..];
    CCursor {
        index: behind_emoji(text, ccursor.index + word_step(rest.chars())),
        prefer_next_row: false,
    }
}

fn ccursor_next_line(text: &str, ccursor: CCursor) -> CCursor {
    CCursor {
        index: next_line_boundary_char_index(text.chars(), ccursor.index),
        prefer_next_row: false,
    }
}

pub fn ccursor_previous_word(text: &str, ccursor: CCursor) -> CCursor {
    let rest = &text[..byte_index_from_char_index(text, ccursor.index)];
    CCursor {
        index: before_emoji(text, ccursor.index - word_step(rest.chars().rev())),
        prefer_next_row: true,
    }
}

fn ccursor_previous_line(text: &str, ccursor: CCursor) -> CCursor {
    let num_chars = text.chars().count();
    CCursor {
        index: num_chars
            - next_line_boundary_char_index(text.chars().rev(), num_chars - ccursor.index),
        prefer_next_row: true,
    }
}

/// How many of `chars`, read away from the cursor, a step by word passes
/// (Ctrl with an arrow key, Backspace or Delete).
//
// RustCord: egui took everything outside a-z and 0-9 for one long gap, so one
// Ctrl + Backspace removed a whole message written in Russian or Greek. This
// is the rule of Discord's message box: the spaces and punctuation on the way
// to a word, then the word; and no step leaves its line, except from the
// line's edge onto the next one.
fn word_step(chars: impl Iterator<Item = char>) -> usize {
    let mut chars = chars.peekable();
    let mut in_word = false;
    let mut steps = 0;
    while let Some(c) = chars.next() {
        if is_linebreak(c) {
            return steps.max(1);
        }
        // (An apostrophe is part of the word it is in.)
        let inside = is_apostrophe(c) && chars.peek().is_some_and(|c| is_part_of_word(*c));
        if is_part_of_word(c) || inside {
            in_word = true;
        } else if in_word {
            break;
        }
        steps += 1;
    }
    steps
}

fn next_line_boundary_char_index(it: impl Iterator<Item = char>, mut index: usize) -> usize {
    let mut it = it.skip(index);
    if let Some(_first) = it.next() {
        index += 1;

        if let Some(second) = it.next() {
            index += 1;
            for next in it {
                if is_linebreak(next) != is_linebreak(second) {
                    break;
                }
                index += 1;
            }
        }
    }
    index
}

/// RustCord: letters of every script, with the accents, vowel signs and
/// joiners between them.
pub fn is_word_char(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric() || c == '_'
    } else {
        is_part_of_word(c)
    }
}

/// What a step by word stops behind: everything but spaces and punctuation,
/// as in Discord's message box.
fn is_part_of_word(c: char) -> bool {
    !c.is_whitespace() && !is_punctuation(c)
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}' | '\u{2019}')
}

/// Unicode's punctuation (the general categories P…) up to U+FFFF.
fn is_punctuation(c: char) -> bool {
    let c = c as u32;
    let at = PUNCTUATION.partition_point(|(_, last)| u32::from(*last) < c);
    PUNCTUATION
        .get(at)
        .is_some_and(|(first, _)| u32::from(*first) <= c)
}

#[rustfmt::skip]
const PUNCTUATION: [(u16, u16); 134] = [
    (0x21, 0x23), (0x25, 0x2a), (0x2c, 0x2f), (0x3a, 0x3b), (0x3f, 0x40), (0x5b, 0x5d),
    (0x5f, 0x5f), (0x7b, 0x7b), (0x7d, 0x7d), (0xa1, 0xa1), (0xa7, 0xa7), (0xab, 0xab),
    (0xb6, 0xb7), (0xbb, 0xbb), (0xbf, 0xbf), (0x37e, 0x37e), (0x387, 0x387), (0x55a, 0x55f),
    (0x589, 0x58a), (0x5be, 0x5be), (0x5c0, 0x5c0), (0x5c3, 0x5c3), (0x5c6, 0x5c6), (0x5f3, 0x5f4),
    (0x609, 0x60a), (0x60c, 0x60d), (0x61b, 0x61b), (0x61d, 0x61f), (0x66a, 0x66d), (0x6d4, 0x6d4),
    (0x700, 0x70d), (0x7f7, 0x7f9), (0x830, 0x83e), (0x85e, 0x85e), (0x964, 0x965), (0x970, 0x970),
    (0x9fd, 0x9fd), (0xa76, 0xa76), (0xaf0, 0xaf0), (0xc77, 0xc77), (0xc84, 0xc84), (0xdf4, 0xdf4),
    (0xe4f, 0xe4f), (0xe5a, 0xe5b), (0xf04, 0xf12), (0xf14, 0xf14), (0xf3a, 0xf3d), (0xf85, 0xf85),
    (0xfd0, 0xfd4), (0xfd9, 0xfda), (0x104a, 0x104f), (0x10fb, 0x10fb), (0x1360, 0x1368),
    (0x1400, 0x1400), (0x166e, 0x166e), (0x169b, 0x169c), (0x16eb, 0x16ed), (0x1735, 0x1736),
    (0x17d4, 0x17d6), (0x17d8, 0x17da), (0x1800, 0x180a), (0x1944, 0x1945), (0x1a1e, 0x1a1f),
    (0x1aa0, 0x1aa6), (0x1aa8, 0x1aad), (0x1b4e, 0x1b4f), (0x1b5a, 0x1b60), (0x1b7d, 0x1b7f),
    (0x1bfc, 0x1bff), (0x1c3b, 0x1c3f), (0x1c7e, 0x1c7f), (0x1cc0, 0x1cc7), (0x1cd3, 0x1cd3),
    (0x2010, 0x2027), (0x2030, 0x2043), (0x2045, 0x2051), (0x2053, 0x205e), (0x207d, 0x207e),
    (0x208d, 0x208e), (0x2308, 0x230b), (0x2329, 0x232a), (0x2768, 0x2775), (0x27c5, 0x27c6),
    (0x27e6, 0x27ef), (0x2983, 0x2998), (0x29d8, 0x29db), (0x29fc, 0x29fd), (0x2cf9, 0x2cfc),
    (0x2cfe, 0x2cff), (0x2d70, 0x2d70), (0x2e00, 0x2e2e), (0x2e30, 0x2e4f), (0x2e52, 0x2e5d),
    (0x3001, 0x3003), (0x3008, 0x3011), (0x3014, 0x301f), (0x3030, 0x3030), (0x303d, 0x303d),
    (0x30a0, 0x30a0), (0x30fb, 0x30fb), (0xa4fe, 0xa4ff), (0xa60d, 0xa60f), (0xa673, 0xa673),
    (0xa67e, 0xa67e), (0xa6f2, 0xa6f7), (0xa874, 0xa877), (0xa8ce, 0xa8cf), (0xa8f8, 0xa8fa),
    (0xa8fc, 0xa8fc), (0xa92e, 0xa92f), (0xa95f, 0xa95f), (0xa9c1, 0xa9cd), (0xa9de, 0xa9df),
    (0xaa5c, 0xaa5f), (0xaade, 0xaadf), (0xaaf0, 0xaaf1), (0xabeb, 0xabeb), (0xfd3e, 0xfd3f),
    (0xfe10, 0xfe19), (0xfe30, 0xfe52), (0xfe54, 0xfe61), (0xfe63, 0xfe63), (0xfe68, 0xfe68),
    (0xfe6a, 0xfe6b), (0xff01, 0xff03), (0xff05, 0xff0a), (0xff0c, 0xff0f), (0xff1a, 0xff1b),
    (0xff1f, 0xff20), (0xff3b, 0xff3d), (0xff3f, 0xff3f), (0xff5b, 0xff5b), (0xff5d, 0xff5d),
    (0xff5f, 0xff65),
];

fn is_linebreak(c: char) -> bool {
    c == '\r' || c == '\n'
}

/// Accepts and returns character offset (NOT byte offset!).
pub fn find_line_start(text: &str, current_index: CCursor) -> CCursor {
    // We know that new lines, '\n', are a single byte char, but we have to
    // work with char offsets because before the new line there may be any
    // number of multi byte chars.
    // We need to know the char index to be able to correctly set the cursor
    // later.
    let chars_count = text.chars().count();

    let position = text
        .chars()
        .rev()
        .skip(chars_count - current_index.index)
        .position(|x| x == '\n');

    match position {
        Some(pos) => CCursor::new(current_index.index - pos),
        None => CCursor::new(0),
    }
}

pub fn byte_index_from_char_index(s: &str, char_index: usize) -> usize {
    for (ci, (bi, _)) in s.char_indices().enumerate() {
        if ci == char_index {
            return bi;
        }
    }
    s.len()
}

pub fn slice_char_range(s: &str, char_range: std::ops::Range<usize>) -> &str {
    assert!(char_range.start <= char_range.end);
    let start_byte = byte_index_from_char_index(s, char_range.start);
    let end_byte = byte_index_from_char_index(s, char_range.end);
    &s[start_byte..end_byte]
}

/// The thin rectangle of one end of the selection, e.g. the primary cursor.
pub fn cursor_rect(galley_pos: Pos2, galley: &Galley, cursor: &Cursor, row_height: f32) -> Rect {
    let mut cursor_pos = galley
        .pos_from_cursor(cursor)
        .translate(galley_pos.to_vec2());
    cursor_pos.max.y = cursor_pos.max.y.at_least(cursor_pos.min.y + row_height);
    // Handle completely empty galleys
    cursor_pos = cursor_pos.expand(1.5);
    // slightly above/below row
    cursor_pos
}

#[cfg(test)]
mod words {
    use super::*;

    /// `text` with `|` at the cursor, after Ctrl + Backspace and after
    /// Ctrl + Delete.
    fn deleted(text: &str) -> (String, String) {
        let at = CCursor::new(text.chars().position(|c| c == '|').unwrap());
        let text = text.replace('|', "");
        let (back, on) = (
            ccursor_previous_word(&text, at).index,
            ccursor_next_word(&text, at).index,
        );
        let part = |r: std::ops::Range<usize>| slice_char_range(&text, r).to_owned();
        let len = text.chars().count();
        (
            part(0..back) + &part(at.index..len),
            part(0..at.index) + &part(on..len),
        )
    }

    fn back(text: &str) -> String {
        deleted(text).0
    }

    fn on(text: &str) -> String {
        deleted(text).1
    }

    #[test]
    fn a_step_takes_one_word_in_every_script() {
        assert_eq!(back("hello big world|"), "hello big ");
        assert_eq!(back("привет большой мир|"), "привет большой ");
        assert_eq!(back("καλημέρα κόσμε|"), "καλημέρα ");
        assert_eq!(back("C'était déjà|"), "C'était ");
        assert_eq!(back("नमस्ते हिन्दी|"), "नमस्ते ");
        assert_eq!(back("مرحبا بالعالم|"), "مرحبا ");
        assert_eq!(back("안녕 세계|"), "안녕 ");
        assert_eq!(back("你好,世界|"), "你好,");
        assert_eq!(back("こんにちは。元気|"), "こんにちは。");
        assert_eq!(on("|привет большой мир"), " большой мир");
        assert_eq!(on("привет| большой мир"), "привет мир");
    }

    #[test]
    fn a_word_of_one_letter_goes_alone() {
        assert_eq!(back("я и|"), "я ");
        assert_eq!(back("a b|"), "a ");
        assert_eq!(on("|a b"), " b");
    }

    #[test]
    fn spaces_and_punctuation_go_with_the_word_behind_them() {
        assert_eq!(back("hello, world, |"), "hello, ");
        assert_eq!(back("wait...|"), "");
        assert_eq!(back("https://example.com|"), "https://example.");
        assert_eq!(on("hello|, world"), "hello");
        assert_eq!(back("I don't|"), "I ");
        assert_eq!(back("I don’t|"), "I ");
        assert_eq!(back("he|llo"), "llo");
        assert_eq!(on("he|llo"), "he");
        assert_eq!(back("   |"), "");
        assert_eq!(back("|x"), "x");
        assert_eq!(on("x|"), "x");
    }

    #[test]
    fn a_step_stays_in_its_line() {
        assert_eq!(back("one\ntwo|"), "one\n");
        assert_eq!(back("one\n|two"), "onetwo");
        assert_eq!(back("one\n  |two"), "one\ntwo");
        assert_eq!(on("one|\ntwo"), "onetwo");
        assert_eq!(on("one|  \ntwo"), "one\ntwo");
    }

    #[test]
    fn a_double_click_takes_the_word() {
        let selected = |text: &str, at: usize| {
            let [min, max] = select_word_at(text, CCursor::new(at)).sorted();
            slice_char_range(text, min.index..max.index).to_owned()
        };
        assert_eq!(selected("привет большой мир", 9), "большой");
        assert_eq!(selected("привет большой мир", 7), "большой");
        assert_eq!(selected("привет большой мир", 14), "большой");
        assert_eq!(selected("hello world", 0), "hello");
        assert_eq!(selected("hello world", 11), "world");
        assert_eq!(selected("I don't know", 4), "don't");
        assert_eq!(selected("use `foo_bar` here", 7), "foo_bar");
        assert_eq!(selected("एक हिन्दी शब्द", 5), "हिन्दी");
        assert_eq!(selected("one  ,.  two", 5), ",.");
        assert_eq!(selected("one  ,.  two", 4), "  ");
        assert_eq!(selected("one\ntwo", 3), "one");
        assert_eq!(selected("one\ntwo", 4), "two");
        assert_eq!(selected("one  \n  two", 5), "  ");
        assert_eq!(selected("one  \n  two", 6), "  ");
        assert_eq!(selected("", 0), "");
        assert_eq!(selected("\n", 0), "");
        assert_eq!(selected("\n\n", 1), "");
    }

    #[test]
    fn the_list_of_punctuation_is_in_order() {
        assert!(PUNCTUATION.iter().all(|(a, b)| a <= b));
        assert!(PUNCTUATION.windows(2).all(|w| w[0].1 < w[1].0));
        assert!("!\"#%&'()*,-./:;?@[\\]_{}«»…—–、。！？「」،؟।"
            .chars()
            .all(is_punctuation));
        assert!("$+<=>^`|~aZ0éяσ你あ한ا€😀 "
            .chars()
            .all(|c| !is_punctuation(c)));
    }
}
