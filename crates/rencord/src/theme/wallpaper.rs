//! The picture a theme lays behind the whole app, by the variable it is in.
//! (`surfaces` finds one laid on the page's root by a rule.)

use super::{matching_paren, resolve};
use std::collections::HashMap;

/// The longest link followed, and the most a picture inside the theme
/// itself (`data:image/…`) may be, as text.
const MAX_LINK: usize = 2048;
const MAX_INLINE: usize = 12 * 1024 * 1024;

/// `--background-image: url(…)`, as ClearVision and the "glass" themes name
/// it. In midnight and system24 it is a switch, and the picture is in
/// `--background-image-url`.
pub(super) fn named(vars: &HashMap<String, String>) -> Option<String> {
    let value = resolve(vars.get("--background-image")?, vars, 0);
    if value.trim().eq_ignore_ascii_case("on") {
        return picture_url(&resolve(vars.get("--background-image-url")?, vars, 0));
    }
    picture_url(&value)
}

/// Words that name the picture behind the app, and words that name one of
/// its parts, whose picture isn't it.
const NAMES: [&str; 8] = ["background", "backdrop", "wallpaper", "bgimage", "bgimg", "bgurl", "imagebg", "imgbg"];
const PARTS: [&str; 52] = [
    "popout", "profile", "login", "register", "auth", "crash", "server", "guild", "channel", "chat", "dm", "home", "button", "btn", "sidebar", "member", "modal", "setting", "card", "activit", "call", "voice", "user", "empty",
    "message", "icon", "pattern", "noise", "boost", "sticker", "emoji", "nitro", "shop", "invite", "hover", "download", "friend", "banner", "avatar", "status", "badge", "tooltip", "menu", "header", "footer", "spotify", "folder",
    "input", "textarea", "logo", "error", "light",
];

/// A picture in one of the theme's own variables whose name says it is the
/// background (`--app-background`, `--dplus-backdrop`, `--bg-image`), if
/// the theme uses it: themes lay it on their own elements, on one page's
/// parts, or on many elements at once.
pub(super) fn guessed(css: &str, vars: &HashMap<String, String>) -> Option<String> {
    if vars.get("--background-image").is_some_and(|v| ["off", "none"].iter().any(|k| resolve(v, vars, 0).trim().eq_ignore_ascii_case(k))) {
        return None;
    }
    let mut found: Vec<(usize, &String, String)> = vars
        .iter()
        .filter_map(|(name, value)| {
            let plain: String = name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
            let fits = plain == "bg" || NAMES.iter().any(|w| plain.contains(w));
            let part = PARTS.iter().any(|w| plain.contains(w)) || name.split(['-', '_']).any(|w| w.eq_ignore_ascii_case("vc"));
            if !fits || part || !uses(css, name) {
                return None;
            }
            Some((plain.len(), name, picture_url(&resolve(value, vars, 0))?))
        })
        .collect();
    // The plainest name first (`--background` before `--background-overlay`).
    found.sort();
    found.into_iter().next().map(|(_, _, url)| url)
}

/// Whether the theme has `var(--name)` anywhere.
fn uses(css: &str, name: &str) -> bool {
    css.match_indices("var(").any(|(i, _)| css[i + 4..].trim_start().strip_prefix(name).is_some_and(|rest| rest.trim_start().starts_with([')', ','])))
}

/// The first picture in a CSS value that RustCord can show: an https://
/// link, or one in the theme itself. (No SVG: those are drawings for icons.)
pub(super) fn picture_url(value: &str) -> Option<String> {
    let mut rest = value;
    while let Some(at) = rest.find("url(") {
        let start = at + 4;
        let end = link_end(rest, start)?;
        let url = rest[start..end].trim().trim_matches(['"', '\'']).trim();
        if showable(url) {
            return Some(url.to_string());
        }
        rest = &rest[end..];
    }
    None
}

/// Where the `url(` whose contents start at `start` closes: a quoted link
/// may have parentheses in it.
fn link_end(value: &str, start: usize) -> Option<usize> {
    let inner = value[start..].trim_start();
    let Some(quote) = inner.chars().next().filter(|c| matches!(c, '"' | '\'')) else { return matching_paren(value, start) };
    let from = value.len() - inner.len() + 1;
    let close = from + value[from..].find(quote)?;
    Some(close + value[close..].find(')')?)
}

fn showable(url: &str) -> bool {
    if let Some(inline) = url.strip_prefix("data:image/") {
        return !inline.starts_with("svg") && inline.contains(";base64,") && inline.len() <= MAX_INLINE;
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    url.starts_with("https://") && url.len() <= MAX_LINK && !url.contains(char::is_whitespace) && !path.to_ascii_lowercase().ends_with(".svg")
}

#[cfg(test)]
mod tests {
    use crate::theme::translate;

    fn wall(css: &str) -> Option<String> {
        translate(css).wallpaper
    }

    #[test]
    fn a_switch_and_its_picture() {
        let css = |on: &str| format!("body {{ --background-image: {on}; --background-image-url: url('https://a.example/b.png'); }} @container body style(--background-image: on) {{ #app-mount .bg_Fd0FEH {{ background: var(--background-image-url) }} }}");
        assert_eq!(wall(&css("on")).as_deref(), Some("https://a.example/b.png"));
        assert_eq!(wall(&css("off")), None);
    }

    #[test]
    fn a_picture_known_by_its_name() {
        // On elements of its own, or behind the chat only.
        let css = ":root { --popout-background: url(https://a.example/p.png); --app-background: url(\"https://a.example/a (1).png\"); --my-backdrop: url(https://a.example/c.png); } [class*=directoryModal] { background: var(--my-backdrop) } .x_abc123::before { background: var(--popout-background), var(--app-background) }";
        assert_eq!(wall(css).as_deref(), Some("https://a.example/c.png"), "a link with a space in it isn't followed");
        // One nothing uses, one that is a part's, one that is a drawing.
        assert_eq!(wall(":root { --background: url(https://a.example/a.png); }"), None);
        assert_eq!(wall(":root { --login-background: url(https://a.example/a.png); } .x_abc123 { background: var(--login-background) }"), None);
        assert_eq!(wall(":root { --background: url(https://a.example/a.svg?x=1); } .x_abc123 { background: var(--background) }"), None);
        assert_eq!(wall(":root { --background: #fff; } .x_abc123 { background: var(--background) }"), None);
    }

    #[test]
    fn a_picture_in_the_theme_itself() {
        let css = ":root { --bg-image: url('data:image/png;base64,iVBORw0KGgo='); } .x_abc123 { background: linear-gradient(red, blue), var(--bg-image) center / cover }";
        assert_eq!(wall(css).as_deref(), Some("data:image/png;base64,iVBORw0KGgo="));
        assert_eq!(wall(&css.replace("image/png", "image/svg+xml")), None);
    }
}
