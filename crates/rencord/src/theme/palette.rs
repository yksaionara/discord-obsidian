//! A theme that colours Discord only through its class names, on elements
//! RustCord has no match for (`.scroller_…`, `.container_…`, icons by the
//! dozen), as Dark+ does: its look is still a few colours repeated
//! all over. When neither the variables nor `surfaces` found a colour for
//! the chat, the colours the theme paints most often stand in wherever it
//! set none.

use super::{declarations, each_rule, parse_color, resolve, Mapped, Rgba, Translation, SLOTS};
use std::collections::HashMap;

/// How many rules must paint a background before it counts as the theme's,
/// and how many must use a colour before it counts as its accent.
const MIN_BACKGROUND: usize = 8;
const MIN_ACCENT: usize = 8;
/// A second background (cards, the message box) may be rarer.
const MIN_RAISED: usize = 3;
/// How colourful an accent is at least (HSV saturation): text greys aren't.
const MIN_SATURATION: f32 = 0.2;

/// Fill in the panels' colours and the accent, where nothing set them, from
/// what `css` paints most, if it gave the chat no colour. `class`: the base
/// theme's.
pub(super) fn infer(css: &str, class: &str, vars: &HashMap<String, String>, t: &mut Translation) {
    if t.see_through || t.clear_window || t.wallpaper.is_some() || t.palette.get("bg_primary").is_some() {
        return;
    }
    let light = class == "theme-light";
    let (mut backgrounds, mut inks) = (Tally::default(), Tally::default());
    each_rule(css, |selector, body| {
        // (Rules for the page itself were read already; these are for
        // Discord's elements, those the base theme shows.)
        if !selector.split(',').any(|s| s.contains('.') && super::surfaces::for_theme(s, class)) {
            return;
        }
        for (name, value) in declarations(body) {
            let tally = match name.to_ascii_lowercase().as_str() {
                "background" | "background-color" => &mut backgrounds,
                "color" | "fill" => &mut inks,
                _ => continue,
            };
            // (Opaque colours only: a see-through one is a tint over
            // something, not a surface.)
            if let Some(c) = parse_color(&resolve(value, vars, 0)).filter(|c| c[3] == 255) {
                tally.add(c);
            }
        }
    });

    // The panels': on the base theme's side of grey, or its text couldn't be
    // read on them.
    let fits = |c: &Rgba| (luma(c) > 0.5) == light;
    let Some((panel, _)) = backgrounds.most(|c, n| n >= MIN_BACKGROUND && fits(c)) else { return };
    for slot in ["bg_primary", "bg_secondary", "bg_secondary_alt", "bg_tertiary"] {
        fill(t, slot, panel);
    }
    if let Some((raised, _)) = backgrounds.most(|c, n| n >= MIN_RAISED && *c != panel && fits(c) && saturation(c) < 0.5) {
        for slot in ["bg_floating", "surface_high", "bg_card", "input_bg"] {
            fill(t, slot, raised);
        }
    }
    // The accent: what its text and icons are drawn in most.
    let accent = inks.most(|c, n| n >= MIN_ACCENT && saturation(c) >= MIN_SATURATION).map(|(c, _)| c);
    if let Some(accent) = accent {
        fill(t, "accent", accent);
        let link = inks.most(|c, n| n >= MIN_RAISED && *c != accent && saturation(c) >= MIN_SATURATION).map_or(accent, |(c, _)| c);
        fill(t, "text_link", link);
    }
}

/// Colours by how many declarations use them, in the order they came up.
#[derive(Default)]
struct Tally(Vec<(Rgba, usize)>);

impl Tally {
    fn add(&mut self, c: Rgba) {
        if let Some((_, n)) = self.0.iter_mut().find(|(have, _)| *have == c) {
            *n += 1;
        } else if self.0.len() < 256 {
            // (A theme has a palette, not a photograph.)
            self.0.push((c, 1));
        }
    }

    /// The most used colour that `ok` accepts; the first of several.
    fn most(&self, ok: impl Fn(&Rgba, usize) -> bool) -> Option<(Rgba, usize)> {
        self.0.iter().filter(|(c, n)| ok(c, *n)).fold(None, |best: Option<(Rgba, usize)>, &(c, n)| if best.is_some_and(|(_, most)| most >= n) { best } else { Some((c, n)) })
    }
}

fn fill(t: &mut Translation, slot: &str, color: Rgba) {
    let Some((slot, label, _)) = SLOTS.iter().find(|(s, _, _)| *s == slot) else { return };
    if t.palette.get(slot).is_some() {
        return;
    }
    t.palette.0.insert(slot, color);
    t.mapped.push(Mapped { slot, label, variable: "the colour the theme uses most".into(), color });
}

/// How light a colour is, 0 to 1.
fn luma(c: &Rgba) -> f32 {
    (0.299 * f32::from(c[0]) + 0.587 * f32::from(c[1]) + 0.114 * f32::from(c[2])) / 255.0
}

fn saturation(c: &Rgba) -> f32 {
    let (max, min) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    if max == 0 {
        0.0
    } else {
        f32::from(max - min) / f32::from(max)
    }
}

#[cfg(test)]
mod tests {
    use crate::theme::translate_for;

    /// The shape of Dark+: its palette in variables of its own, painted on
    /// elements RustCord has no match for.
    fn class_theme(bg: &str) -> String {
        let mut css = format!(":root {{ --t-bg: {bg}; --t-bg2: #302f2f; --t-sec: #bb86fc; --t-links: #cdaef3; }}\n");
        for i in 0..10 {
            css += &format!(".scroller_{i}AE1Qq {{ background-color: var(--t-bg) !important; }} .icon_{i}ea832 path {{ fill: var(--t-sec); }}\n");
        }
        for i in 0..4 {
            css += &format!(".tag_{i}T1Rfa {{ background: var(--t-bg2); color: var(--t-links); }}\n");
        }
        css
    }

    #[test]
    fn a_theme_that_only_names_discords_classes_still_gives_its_colours() {
        let t = translate_for(&class_theme("#212121"), "dark");
        for slot in ["bg_primary", "bg_secondary", "bg_secondary_alt", "bg_tertiary"] {
            assert_eq!(t.palette.get(slot), Some([0x21, 0x21, 0x21, 255]), "{slot}");
        }
        assert_eq!(t.palette.get("bg_card"), Some([0x30, 0x2f, 0x2f, 255]));
        assert_eq!(t.palette.get("accent"), Some([0xbb, 0x86, 0xfc, 255]));
        assert_eq!(t.palette.get("text_link"), Some([0xcd, 0xae, 0xf3, 255]));
        assert!(t.mapped.iter().any(|m| m.slot == "accent"));
    }

    #[test]
    fn only_a_theme_that_left_the_chat_alone_is_guessed_at() {
        // Its own variable for the chat: the theme said what it wants.
        let css = format!("{} :root {{ --background-primary: #101010; }}", class_theme("#212121"));
        let t = translate_for(&css, "dark");
        assert_eq!(t.palette.get("bg_primary"), Some([0x10, 0x10, 0x10, 255]));
        assert_eq!((t.palette.get("bg_secondary"), t.palette.get("accent")), (None, None));
        // One it did find (the channel list) stays as it is.
        let css = format!("{} .sidebar_pog62O {{ background-color: #181818; }}", class_theme("#212121"));
        let t = translate_for(&css, "dark");
        assert_eq!(t.palette.get("bg_secondary"), Some([0x18, 0x18, 0x18, 255]));
        assert_eq!(t.palette.get("bg_primary"), Some([0x21, 0x21, 0x21, 255]));
        // A dark theme's panels under the light base: its text would be dark on dark.
        assert_eq!(translate_for(&class_theme("#212121"), "light").palette.get("bg_primary"), None);
        // Colours only the light theme shows don't count for the dark one.
        let css = class_theme("#212121").replace(".scroller_", ".theme-light .scroller_");
        assert_eq!(translate_for(&css, "dark").palette.get("bg_primary"), None);
        // (One rule for both themes does.)
        let css = class_theme("#212121").replace(".scroller_", ".theme-dark .a_, .theme-light .scroller_");
        assert_eq!(translate_for(&css, "dark").palette.get("bg_primary"), Some([0x21, 0x21, 0x21, 255]));
        // A few rules are a tweak, not a theme.
        assert_eq!(translate_for(".a_3fea83 { background: #212121; color: #bb86fc; }", "dark").palette.0.len(), 0);
    }
}
