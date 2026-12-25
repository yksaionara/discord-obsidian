//! ANSI SGR escapes in Discord's ```ansi code blocks: ESC[...m colours and
//! styles the visible text, other CSI sequences disappear without leaving
//! raw escape characters or broken glyphs behind.

use crate::style::{rgba, Theme};
use eframe::egui::text::LayoutJob;
use eframe::egui::{Color32, FontId, Stroke, TextFormat};

/// Standard 16-colour ANSI palette, readable on the chat's code-block fill.
const PALETTE: [Color32; 16] = [
    Color32::from_rgb(0x6e, 0x76, 0x81), // black
    Color32::from_rgb(0xff, 0x7b, 0x72), // red
    Color32::from_rgb(0x7e, 0xe7, 0x87), // green
    Color32::from_rgb(0xe3, 0xb3, 0x41), // yellow
    Color32::from_rgb(0x79, 0xc0, 0xff), // blue
    Color32::from_rgb(0xd2, 0xa8, 0xff), // magenta
    Color32::from_rgb(0x56, 0xd4, 0xdd), // cyan
    Color32::from_rgb(0xc9, 0xd1, 0xd9), // white
    Color32::from_rgb(0x8b, 0x94, 0x9e), // bright black
    Color32::from_rgb(0xff, 0xa1, 0x98), // bright red
    Color32::from_rgb(0xaf, 0xf5, 0xb4), // bright green
    Color32::from_rgb(0xf2, 0xcc, 0x60), // bright yellow
    Color32::from_rgb(0xa5, 0xd6, 0xff), // bright blue
    Color32::from_rgb(0xe2, 0xc5, 0xff), // bright magenta
    Color32::from_rgb(0xb3, 0xf0, 0xf5), // bright cyan
    Color32::from_rgb(0xff, 0xff, 0xff), // bright white
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnsiColor {
    Standard(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct AnsiStyle {
    fg: Option<AnsiColor>,
    bg: Option<AnsiColor>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    reverse: bool,
}

/// `code` laid out in 14 px monospace with its SGR escapes turned into text
/// colours and styles, wrapped at `wrap` (None: one row per line).
pub(crate) fn job(t: &Theme, code: &str, line_height: f32, wrap: Option<f32>) -> LayoutJob {
    let font = FontId::monospace(14.0);
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap.unwrap_or(f32::INFINITY);
    for (text, style) in spans(code) {
        let (color, background, italics) = format(t, style);
        job.append(
            &text,
            0.0,
            TextFormat {
                font_id: font.clone(),
                color,
                background,
                italics,
                underline: if style.underline {
                    Stroke::new(1.0_f32, color)
                } else {
                    Stroke::NONE
                },
                strikethrough: if style.strikethrough {
                    Stroke::new(1.0_f32, color)
                } else {
                    Stroke::NONE
                },
                line_height: Some(line_height),
                ..Default::default()
            },
        );
    }
    job
}

/// Visible runs of `code` (escape sequences removed) with the SGR state each
/// run was written in.
fn spans(code: &str) -> Vec<(String, AnsiStyle)> {
    let bytes = code.as_bytes();
    let mut out = Vec::new();
    let mut style = AnsiStyle::default();
    let mut run = String::new();
    let mut i = 0;
    while i < bytes.len() {
        // The 8-bit CSI (U+009B) starts a sequence directly, without '['.
        if bytes[i] == 0xc2 && bytes.get(i + 1) == Some(&0x9b) {
            let start = i + 2;
            let Some(end) = csi_end(bytes, start) else {
                break;
            };
            if bytes[end] == b'm' {
                let mut next_style = style;
                apply_sgr(&code[start..end], &mut next_style);
                if next_style != style {
                    flush(&mut out, &mut run, style);
                    style = next_style;
                }
            }
            i = end + 1;
            continue;
        }
        if bytes[i] == 0x1b {
            i += 1;
            let Some(&next) = bytes.get(i) else { break };
            if next == b'[' {
                let start = i + 1;
                let Some(end) = csi_end(bytes, start) else {
                    break;
                };
                if bytes[end] == b'm' {
                    let mut next_style = style;
                    apply_sgr(&code[start..end], &mut next_style);
                    if next_style != style {
                        flush(&mut out, &mut run, style);
                        style = next_style;
                    }
                }
                i = end + 1;
            } else if next == b']' || matches!(next, b'P' | b'X' | b'^' | b'_') {
                // OSC and DCS/SOS/PM/APC strings run to BEL or ST.
                i = skip_string(bytes, i + 1);
            } else if (0x20..=0x2f).contains(&next) {
                let mut j = i;
                while j < bytes.len() && (0x20..=0x2f).contains(&bytes[j]) {
                    j += 1;
                }
                i = if j < bytes.len() && (0x30..=0x7e).contains(&bytes[j]) {
                    j + 1
                } else {
                    j
                };
            } else if (0x30..=0x7e).contains(&next) {
                // Two-byte escape (ESC c and friends).
                i += 1;
            }
            // Else a lone ESC: already dropped, carry on at the next character.
            continue;
        }
        let Some(ch) = code[i..].chars().next() else {
            break;
        };
        run.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut out, &mut run, style);
    out
}

/// Byte index of the CSI final byte (0x40..=0x7E), or None when unterminated.
fn csi_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() {
        if (0x40..=0x7e).contains(&bytes[i]) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn flush(out: &mut Vec<(String, AnsiStyle)>, run: &mut String, style: AnsiStyle) {
    if !run.is_empty() {
        out.push((std::mem::take(run), style));
    }
}

fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == 0x07 {
            return i + 1;
        }
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
            return i + 2;
        }
        if bytes[i] == 0xc2 && bytes.get(i + 1) == Some(&0x9c) {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

fn apply_sgr(params: &str, style: &mut AnsiStyle) {
    let params = if params.is_empty() { "0" } else { params };
    let parts: Vec<&str> = params.split(';').collect();
    let mut i = 0;
    while i < parts.len() {
        let (head, subs) = match parts[i].split_once(':') {
            Some((head, tail)) => (head, tail.split(':').collect::<Vec<_>>()),
            None => (parts[i], Vec::new()),
        };
        let code = if head.is_empty() {
            0
        } else {
            head.parse::<u16>().unwrap_or(u16::MAX)
        };
        match code {
            38 | 48 if !subs.is_empty() => {
                set_color(style, code == 38, colon_color(&subs));
                i += 1;
            }
            38 | 48 => {
                let (color, used) = legacy_color(&parts[i + 1..]);
                set_color(style, code == 38, color);
                i += 1 + used;
            }
            4 if !subs.is_empty() => {
                style.underline = subs[0].parse::<u16>().map_or(true, |v| v != 0);
                i += 1;
            }
            _ => {
                apply_simple(code, style);
                i += 1;
            }
        }
    }
}

fn apply_simple(code: u16, style: &mut AnsiStyle) {
    match code {
        0 => *style = AnsiStyle::default(),
        1 => style.bold = true,
        2 => style.dim = true,
        3 => style.italic = true,
        4 => style.underline = true,
        5 | 6 | 8 | 25 | 28 => {}
        7 => style.reverse = true,
        9 => style.strikethrough = true,
        21 | 22 => {
            style.bold = false;
            style.dim = false;
        }
        23 => style.italic = false,
        24 => style.underline = false,
        27 => style.reverse = false,
        29 => style.strikethrough = false,
        30..=37 => style.fg = Some(AnsiColor::Standard((code - 30) as u8)),
        39 => style.fg = None,
        40..=47 => style.bg = Some(AnsiColor::Standard((code - 40) as u8)),
        49 => style.bg = None,
        90..=97 => style.fg = Some(AnsiColor::Standard((code - 90 + 8) as u8)),
        100..=107 => style.bg = Some(AnsiColor::Standard((code - 100 + 8) as u8)),
        _ => {}
    }
}

fn set_color(style: &mut AnsiStyle, foreground: bool, color: Option<AnsiColor>) {
    let Some(color) = color else { return };
    if foreground {
        style.fg = Some(color);
    } else {
        style.bg = Some(color);
    }
}

fn parse_u8(s: &str) -> Option<u8> {
    s.parse::<u16>().ok().filter(|v| *v <= 255).map(|v| v as u8)
}

/// `38:5:n`, `38:2:r:g:b` and xterm's `38:2:<space>:r:g:b`, where `subs`
/// holds what follows the 38/48.
fn colon_color(subs: &[&str]) -> Option<AnsiColor> {
    let mode = subs.first()?.parse::<u16>().ok()?;
    match mode {
        5 => Some(AnsiColor::Indexed(parse_u8(subs.get(1)?)?)),
        2 => {
            let rgb = if subs.len() >= 5 {
                &subs[2..5]
            } else if subs.len() == 4 {
                &subs[1..4]
            } else {
                return None;
            };
            Some(AnsiColor::Rgb(
                parse_u8(rgb[0])?,
                parse_u8(rgb[1])?,
                parse_u8(rgb[2])?,
            ))
        }
        _ => None,
    }
}

/// Semicolon form: `38;5;n` or `38;2;r;g;b`. Returns the colour and how many
/// arguments after 38/48 it consumed.
fn legacy_color(parts: &[&str]) -> (Option<AnsiColor>, usize) {
    let Some(mode) = parts.first().and_then(|s| s.parse::<u16>().ok()) else {
        return (None, 0);
    };
    match mode {
        5 => match parts.get(1) {
            Some(index) => (parse_u8(index).map(AnsiColor::Indexed), 2),
            None => (None, 1),
        },
        2 => match (parts.get(1), parts.get(2), parts.get(3)) {
            (Some(r), Some(g), Some(b)) => {
                let color = match (parse_u8(r), parse_u8(g), parse_u8(b)) {
                    (Some(r), Some(g), Some(b)) => Some(AnsiColor::Rgb(r, g, b)),
                    _ => None,
                };
                (color, 4)
            }
            _ => (None, parts.len()),
        },
        _ => (None, 1),
    }
}

fn indexed_color(index: u8) -> Color32 {
    match index {
        0..=15 => PALETTE[index as usize],
        16..=231 => {
            const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let n = index - 16;
            Color32::from_rgb(
                LEVELS[(n / 36) as usize],
                LEVELS[((n / 6) % 6) as usize],
                LEVELS[(n % 6) as usize],
            )
        }
        232..=255 => {
            let v = 8 + (index - 232) * 10;
            Color32::from_rgb(v, v, v)
        }
    }
}

fn resolve(color: AnsiColor, bold: bool) -> Color32 {
    match color {
        // Terminals show bold base colours as the bright variant.
        AnsiColor::Standard(i) if bold && i < 8 => PALETTE[(i + 8) as usize],
        AnsiColor::Standard(i) => PALETTE[i as usize],
        AnsiColor::Indexed(i) if bold && i < 8 => PALETTE[(i + 8) as usize],
        AnsiColor::Indexed(i) => indexed_color(i),
        AnsiColor::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

fn format(t: &Theme, style: AnsiStyle) -> (Color32, Color32, bool) {
    let default_fg = t.syntax.code;
    let default_bg = t.bg_primary;
    let fg = style.fg.map_or(default_fg, |c| resolve(c, style.bold));
    let bg = style.bg.map(|c| resolve(c, false));
    let (mut color, background) = if style.reverse {
        (bg.unwrap_or(default_bg), fg)
    } else {
        (fg, bg.unwrap_or(Color32::TRANSPARENT))
    };
    if style.dim {
        color = rgba(color.r(), color.g(), color.b(), 140);
    }
    (color, background, style.italic)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Theme;

    fn texts(spans: &[(String, AnsiStyle)]) -> Vec<&str> {
        spans.iter().map(|(t, _)| t.as_str()).collect()
    }

    #[test]
    fn escapes_are_stripped_and_colours_map_to_the_palette() {
        let runs = spans("\x1b[31mred\x1b[0m plain \x1b[1;32mgreen\x1b[0m");
        assert_eq!(texts(&runs), ["red", " plain ", "green"]);
        assert_eq!(runs[0].1.fg, Some(AnsiColor::Standard(1)));
        assert_eq!(runs[1].1, AnsiStyle::default());
        assert_eq!(runs[2].1.fg, Some(AnsiColor::Standard(2)));
        assert!(runs[2].1.bold);

        let runs = spans("\x1b[31m\x1b[91m\x1b[39ma\x1b[44mb\x1b[101mc\x1b[49md");
        assert_eq!(texts(&runs), ["a", "b", "c", "d"]);
        assert_eq!(runs[0].1.fg, None);
        assert_eq!(runs[1].1.bg, Some(AnsiColor::Standard(4)));
        assert_eq!(runs[2].1.bg, Some(AnsiColor::Standard(9)));
        assert_eq!(runs[3].1.bg, None);

        let runs = spans("\x1b[91mx\x1b[97my\x1b[0m");
        assert_eq!(runs[0].1.fg, Some(AnsiColor::Standard(9)));
        assert_eq!(runs[1].1.fg, Some(AnsiColor::Standard(15)));
    }

    #[test]
    fn styles_and_their_resets_are_understood() {
        let runs = spans("\x1b[1;2;3;4;7;9mstyled\x1b[22m\x1b[23;24;27;29mplain");
        assert_eq!(texts(&runs), ["styled", "plain"]);
        let styled = runs[0].1;
        assert!(
            styled.bold
                && styled.dim
                && styled.italic
                && styled.underline
                && styled.reverse
                && styled.strikethrough
        );
        assert_eq!(runs[1].1, AnsiStyle::default());

        // A reset clears colours and styles alike; 4:0 and 4:3 set underline.
        let runs = spans("\x1b[31;1;3;4mA\x1b[0mB\x1b[4:0mC\x1b[4:3mD");
        assert_eq!(texts(&runs), ["A", "BC", "D"]);
        assert_eq!(runs[0].1.fg, Some(AnsiColor::Standard(1)));
        assert_eq!(runs[1].1, AnsiStyle::default());
        assert!(runs[2].1.underline);
        let runs = spans("\x1b[4m\x1b[4:0mplain");
        assert!(!runs[0].1.underline);
    }

    #[test]
    fn extended_colours_work_in_semicolon_and_colon_forms() {
        let runs = spans("\x1b[38;5;196;48;5;21mA\x1b[38;2;1;2;3;48;2;4;5;6mB");
        assert_eq!(runs[0].1.fg, Some(AnsiColor::Indexed(196)));
        assert_eq!(runs[0].1.bg, Some(AnsiColor::Indexed(21)));
        assert_eq!(runs[1].1.fg, Some(AnsiColor::Rgb(1, 2, 3)));
        assert_eq!(runs[1].1.bg, Some(AnsiColor::Rgb(4, 5, 6)));

        let runs = spans("\x1b[38:5:196mA\x1b[48:2::1:2:3mB\x1b[38:2:4:5:6mC");
        assert_eq!(runs[0].1.fg, Some(AnsiColor::Indexed(196)));
        assert_eq!(runs[1].1.bg, Some(AnsiColor::Rgb(1, 2, 3)));
        assert_eq!(runs[2].1.fg, Some(AnsiColor::Rgb(4, 5, 6)));

        assert_eq!(indexed_color(3), PALETTE[3]);
        assert_eq!(indexed_color(196), Color32::from_rgb(255, 0, 0));
        assert_eq!(indexed_color(21), Color32::from_rgb(0, 0, 255));
        assert_eq!(indexed_color(232), Color32::from_rgb(8, 8, 8));
        assert_eq!(indexed_color(255), Color32::from_rgb(238, 238, 238));
        assert_eq!(resolve(AnsiColor::Standard(1), false), PALETTE[1]);
        assert_eq!(resolve(AnsiColor::Standard(1), true), PALETTE[9]);
    }

    #[test]
    fn other_csi_and_malformed_sequences_leave_no_raw_escapes() {
        // Other CSI finals, OSC titles and links, two-byte escapes, lone and
        // unterminated escapes all vanish; text around them stays readable.
        let runs = spans(
            "a\x1b[2Kb\x1b[?25lc\x1b]8;;https://example.com\x07link\x1b]8;;\x07\x1bzd\x1b[31",
        );
        let clean = texts(&runs);
        assert_eq!(clean, ["abclinkd"]);

        // Malformed or incomplete extended colours are ignored, not shown.
        let runs = spans("a\x1b[38;5mb\x1b[38;2;1;2mc\x1b[38m\x1b[48;9md\x1b[31;?m");
        assert_eq!(texts(&runs), ["abcd"]);
        assert_eq!(runs[0].1, AnsiStyle::default());

        // Non-ASCII text and the 8-bit CSI stay intact.
        let runs = spans("héllo 🚀 \u{9b}31mrouge\u{9b}0m");
        assert_eq!(texts(&runs), ["héllo 🚀 ", "rouge"]);
        assert_eq!(runs[0].1, AnsiStyle::default());
        assert_eq!(runs[1].1.fg, Some(AnsiColor::Standard(1)));
        assert_eq!(texts(&spans("\x1b[31m\x1b[0m")), Vec::<&str>::new());
    }

    #[test]
    fn job_formats_colours_styles_and_backgrounds() {
        let t = Theme::preset("dark");
        let job = job(
            &t,
            "\x1b[31;1;3;4;9mred\x1b[0m \x1b[42;7mrev\x1b[0m \x1b[2mdim\x1b[0m",
            18.0,
            Some(200.0),
        );
        assert_eq!(job.wrap.max_width, 200.0);
        let shown: String = job
            .sections
            .iter()
            .map(|s| &job.text[s.byte_range.clone()])
            .collect();
        assert_eq!(shown, "red rev dim");
        assert_eq!(job.sections.len(), 5);

        let red = &job.sections[0].format;
        assert_eq!(red.color, PALETTE[9]);
        assert_eq!(red.background, Color32::TRANSPARENT);
        assert!(red.italics);
        assert_ne!(red.underline, Stroke::NONE);
        assert_eq!(red.underline.color, PALETTE[9]);
        assert_eq!(red.strikethrough.color, PALETTE[9]);
        assert_eq!(red.line_height, Some(18.0));

        let plain = &job.sections[1].format;
        assert_eq!(plain.color, t.syntax.code);
        assert_eq!(plain.background, Color32::TRANSPARENT);
        assert!(!plain.italics);
        assert_eq!(plain.underline, Stroke::NONE);

        let reversed = &job.sections[2].format;
        assert_eq!(reversed.color, PALETTE[2]);
        assert_eq!(reversed.background, t.syntax.code);

        let dim = &job.sections[4].format;
        assert!(dim.color.a() < 255);
        assert_eq!(dim.color.a(), 140);
    }
}
