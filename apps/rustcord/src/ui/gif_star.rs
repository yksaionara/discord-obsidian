//! How Discord keeps a GIF as a favourite and asks its media proxy for a picture
//! that moves: the rules of its web client (modules 343552, 373570, 497685 and
//! 679164), read 2026-12-16.

use discord::settings_proto::FavoriteGif;
use url::Url;

/// Discord's GIF formats.
const IMAGE: u32 = 1;
const VIDEO: u32 = 2;
/// An attachment's or embed picture's flag for "animated".
pub(super) const ANIMATED: u64 = 32;

/// A GIF to favourite: the link that keys it, the media to show for it, and its size.
#[derive(Clone, Debug, PartialEq)]
pub struct StarGif {
    pub url: String,
    pub src: String,
    /// Klipy's GIF, kept in place of its video.
    pub gif_src: Option<String>,
    /// 1 image, 2 video.
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

impl StarGif {
    /// A GIF the picker found.
    pub(super) fn of_result(g: &discord::model::Gif) -> Self {
        let src = g.animated().to_string();
        let format = if has_ext(&src, &["mp4", "webm"], b"?") { VIDEO } else { IMAGE };
        Self { url: g.url.clone(), src, gif_src: g.gif_src.clone(), format, width: g.width as u32, height: g.height as u32 }
    }

    /// The favourite it becomes (Discord's store, module 497685): keyed by
    /// [`favourite_key`]; Klipy's GIF in place of its video; a picture on
    /// Discord's image proxy or CDN kept as an animated WebP.
    pub fn favourite(&self) -> FavoriteGif {
        let on_discord = Url::parse(&self.src).is_ok_and(|u| on_image_proxy(&u) || is_attachment(&u));
        let gif_src = self.gif_src.as_deref().filter(|g| !g.is_empty());
        let src = match gif_src {
            Some(g) if on_discord || (has_ext(&self.src, &["mp4", "webm"], b"?") && g != self.src) => g,
            _ => &self.src,
        };
        let mut src = if on_discord && has_ext(src, &["webp", "avif", "gif"], b"?") { animated_webp(src) } else { src.to_string() };
        if src.starts_with("//") {
            src.insert_str(0, "https:");
        }
        let format = if has_ext(&src, &["webp", "avif", "gif"], b"?") { IMAGE } else { self.format };
        FavoriteGif { url: favourite_key(&self.url), src, format, width: self.width, height: self.height, order: 0 }
    }
}

/// Discord's key for a favourite GIF (module 497685): an attachment's link
/// without its signature (`ex`, `is`, `hm`), which changes each time Discord
/// signs it again; any other link as it is.
pub fn favourite_key(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut u) if is_attachment(&u) => {
            edit_query(&mut u, |q| q.retain(|(k, _)| !matches!(k.as_str(), "ex" | "is" | "hm")));
            u.into()
        }
        _ => url.to_string(),
    }
}

/// Whether `s` has `.ext` (one of `exts`, any case) at its end or just
/// before one of `stops`, anywhere in it, as Discord's patterns look.
fn has_ext(s: &str, exts: &[&str], stops: &[u8]) -> bool {
    let b = s.as_bytes();
    (0..b.len()).filter(|&i| b[i] == b'.').any(|i| {
        exts.iter().any(|ext| {
            let end = i + 1 + ext.len();
            b.get(i + 1..end).is_some_and(|x| x.eq_ignore_ascii_case(ext.as_bytes())) && b.get(end).is_none_or(|c| stops.contains(c))
        })
    })
}

/// Discord's CDN or media proxy (module 679164): `cdn.discordapp.com`,
/// `media.discordapp.net`, a subdomain of either, or a sibling such as
/// `media-2.discordapp.net`.
fn discord_media_host(host: &str) -> bool {
    ["cdn.discordapp.com", "media.discordapp.net"].iter().any(|t| {
        if host == *t || host.strip_suffix(t).is_some_and(|p| p.ends_with('.')) {
            return true;
        }
        let (Some((label, rest)), Some((t_label, t_rest))) = (host.split_once('.'), t.split_once('.')) else { return false };
        rest == t_rest && label.len() > t_label.len() + 1 && label.starts_with(t_label) && label.as_bytes()[t_label.len()] == b'-'
    })
}

/// A file sent on Discord, on its CDN or media proxy.
fn is_attachment(u: &Url) -> bool {
    u.host_str().is_some_and(discord_media_host) && ["/attachments/", "/ephemeral-attachments/"].iter().any(|p| u.path().starts_with(p))
}

/// A picture Discord's image proxy fetched from another site (module 534573).
fn on_image_proxy(u: &Url) -> bool {
    matches!(u.host_str(), Some("images-ext-1.discordapp.net" | "images-ext-2.discordapp.net")) && u.path().starts_with("/external/")
}

/// An animated picture on Discord's image proxy or CDN, asked for as an
/// animated WebP (modules 343552 and 373570); a GIF stays as it is.
pub(super) fn proxied_src(src: &str, animated: bool) -> String {
    match Url::parse(src) {
        Ok(mut u) if animated && (on_image_proxy(&u) || is_attachment(&u)) && !has_ext(u.path(), &["gif"], b"") => {
            let webp = has_ext(u.path(), &["webp"], b"");
            edit_query(&mut u, |q| {
                if !webp {
                    set_param(q, "format", "webp");
                }
                set_param(q, "animated", "true");
            });
            u.into()
        }
        _ => src.to_string(),
    }
}

/// How Discord's store keeps a picture from its image proxy or CDN: a GIF
/// or AVIF as WebP, and those and a WebP animated.
fn animated_webp(src: &str) -> String {
    let Ok(mut u) = Url::parse(src) else { return src.to_string() };
    let path = u.path().to_ascii_lowercase();
    let convert = path.ends_with(".avif") || path.ends_with(".gif");
    if !convert && !path.ends_with(".webp") {
        return src.to_string();
    }
    edit_query(&mut u, |q| {
        if convert {
            set_param(q, "format", "webp");
        }
        set_param(q, "animated", "true");
    });
    u.into()
}

/// `u`'s query changed by `edit`, written back the way a browser's
/// `URLSearchParams` writes it (with no `?` once it's empty).
fn edit_query(u: &mut Url, edit: impl FnOnce(&mut Vec<(String, String)>)) {
    let mut pairs: Vec<(String, String)> = u.query_pairs().into_owned().collect();
    edit(&mut pairs);
    if pairs.is_empty() {
        u.set_query(None);
    } else {
        let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(&pairs).finish();
        u.set_query(Some(&query));
    }
}

/// `URLSearchParams.set`: the first `name` takes `value` and any others go,
/// or it's added at the end.
fn set_param(pairs: &mut Vec<(String, String)>, name: &str, value: &str) {
    match pairs.iter().position(|(k, _)| k == name) {
        Some(i) => {
            pairs[i].1 = value.to_string();
            let mut first = true;
            pairs.retain(|(k, _)| k != name || std::mem::replace(&mut first, false));
        }
        None => pairs.push((name.to_string(), value.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attachment_gif_is_kept_as_discord_keeps_it() {
        let cdn = "https://cdn.discordapp.com/attachments/1/2/dance.gif?ex=6789abcd&is=6788abcd&hm=0123ef&";
        let proxy = "https://media.discordapp.net/attachments/1/2/dance.gif?ex=6789abcd&is=6788abcd&hm=0123ef&";
        let star = StarGif { url: cdn.into(), src: proxied_src(proxy, true), gif_src: None, format: IMAGE, width: 220, height: 200 };
        // Keyed by its link without the signature; shown from the proxy as an animated WebP.
        let fav = star.favourite();
        assert_eq!(fav.url, "https://cdn.discordapp.com/attachments/1/2/dance.gif");
        assert_eq!(fav.src, "https://media.discordapp.net/attachments/1/2/dance.gif?ex=6789abcd&is=6788abcd&hm=0123ef&format=webp&animated=true");
        assert_eq!((fav.format, fav.width, fav.height), (IMAGE, 220, 200));
        // An animated PNG is asked for as WebP straight away; a still one as it is.
        let png = proxy.replace("dance.gif", "wave.png");
        assert!(proxied_src(&png, true).ends_with("&format=webp&animated=true"));
        assert_eq!(proxied_src(&png, false), png);
    }
}
