//! Discord's own fonts: gg sans (its interface font), Ginto Nord (badge and
//! Nitro headings) and Pricedown (a display-name font). They are not part of
//! RustCord: it downloads the files Discord's web client uses from Discord,
//! once, and keeps them in its cache folder. Until they are there, and
//! wherever they can't be had, text is drawn in the built-in Hanken Grotesk.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// One of the files: its name in the cache folder, its name under
/// `discord.com/assets` and its SHA-256 (from Discord web's stylesheet, 2026-12-21).
pub struct DiscordFont {
    name: &'static str,
    asset: &'static str,
    sha256: &'static str,
}

const fn font(name: &'static str, asset: &'static str, sha256: &'static str) -> DiscordFont {
    DiscordFont { name, asset, sha256 }
}

/// gg sans in 400, 500, 600 and 700, then 400 and 700 italic.
pub const GG_SANS: [DiscordFont; 6] = [
    font("gg-sans-400", "66d715454104d24e", "8e401b056dc1eb48d44a01407ceb54372bbc44797d3259069ce96a96dfd8c104"),
    font("gg-sans-500", "b272b33815319bae", "440ad8b1449985479bc37265e9912bbf2bf56fe9ffd14709358a8e9c2d5f8e5b"),
    font("gg-sans-600", "2df2c3ff74408972", "ae99aaede2f373187a4fe442a2cb0ab9c2945efbab01cf33e01be517c0c4f813"),
    font("gg-sans-700", "189422196a4f8b53", "13da02ce62b1a388a7c8d6f3bd286fe774ee2b91ac63d281523e80b2a8a063bc"),
    font("gg-sans-400-italic", "dd24010f3cf7def7", "b78fb569265b01789e7edd88cfe02ecb2c3fee5e1999678255f9b78a3b2cc4e8"),
    font("gg-sans-700-italic", "ce3b8055f5114434", "5d225b25d66b30563a00f395476ed701130d3f749620a63531cea09fc537164e"),
];
pub const GG_MONO: DiscordFont = font("gg-mono-400", "249d0a057895c668", "e98e14320ed629319eb51b3b6c4dc70fe05155d24a626010e464b49da1cebf53");
/// "ABC Ginto Discord Nord" in 700, 700 italic and 900 italic.
pub const GINTO: [DiscordFont; 3] = [
    font("ginto-nord-700", "f83f3e7b5185847e", "661ba27bc63d07d5299600d43cce2e77f6547ae0919758082b8d8fbce1090639"),
    font("ginto-nord-700-italic", "404896f5b47121de", "0a89f2c255fbe23b8e75488b0504e2949ffe0ae0279db3d7bcede650de9d9ce2"),
    font("ginto-nord-900-italic", "09aa0c6f7bc0b851", "f604cfe8faefcd49ae40ab9e033ae870606517758f2a7b5eebbd8912879a35f6"),
];
pub const PRICEDOWN: DiscordFont = font("pricedown-700", "a7bafac436428e6c", "b636ebbae0324ddcd8c4d48d6959f91ae076d6845a13f7c805d9afa3c6065462");

fn all() -> impl Iterator<Item = &'static DiscordFont> {
    GG_SANS.iter().chain([&GG_MONO]).chain(&GINTO).chain([&PRICEDOWN])
}

/// The largest of the files is under 60 KB.
const MAX_DOWNLOAD: usize = 1024 * 1024;

impl DiscordFont {
    fn url(&self) -> String {
        format!("https://discord.com/assets/{}.woff2", self.asset)
    }

    /// Where the unpacked font is kept. (Named after Discord's file, so a
    /// newer one is downloaded beside it.)
    pub fn path(&self) -> Option<PathBuf> {
        crate::paths::cache_dir().map(|d| self.path_in(&d.join("fonts")))
    }

    fn path_in(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}-{}.ttf", self.name, self.asset))
    }

    /// Unpack the downloaded `woff2` into `dir`, if it is the file named here.
    /// The font appears there whole or not at all.
    fn save(&self, woff2: &[u8], dir: &Path) -> Result<(), String> {
        use sha2::Digest;
        let sha256: String = sha2::Sha256::digest(woff2).iter().map(|b| format!("{b:02x}")).collect();
        if sha256 != self.sha256 {
            return Err("not the file RustCord knows (its checksum differs)".into());
        }
        let font = wuff::decompress_woff2(woff2).map_err(|e| format!("can't unpack it: {e:?}"))?;
        // (egui panics on a font it can't read.)
        ttf_parser::Face::parse(&font, 0).map_err(|e| e.to_string())?;
        let path = self.path_in(dir);
        let part = path.with_extension(format!("{}.part", std::process::id()));
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let saved = std::fs::write(&part, font).and_then(|()| std::fs::rename(&part, &path));
        if saved.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        // (Another RustCord window may have saved it first and have it open.)
        saved.or_else(|e| if path.is_file() { Ok(()) } else { Err(e.to_string()) })
    }
}

/// Download the fonts that aren't on this PC yet, on a thread of their own,
/// and draw with them once they are. Tried again a few times (the PC may just
/// be connecting), then at the next start.
pub fn fetch_missing(ctx: &eframe::egui::Context) {
    let missing = || all().filter(|f| f.path().is_some_and(|p| !p.is_file())).collect::<Vec<_>>();
    if missing().is_empty() {
        return;
    }
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new().name("discord-fonts".into()).spawn(move || {
        for wait in [0, 5, 30, 300] {
            std::thread::sleep(Duration::from_secs(wait));
            let wanted = missing();
            let got = download(&wanted);
            if got > 0 {
                crate::style::reinstall_fonts(&ctx);
            }
            log::info!("fonts: downloaded {got} of {} from Discord", wanted.len());
            if got == wanted.len() {
                return;
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("fonts: can't start the download: {e}");
    }
}

/// How many of `fonts` were downloaded and saved.
fn download(fonts: &[&'static DiscordFont]) -> usize {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return 0 };
    let client = match discord::trust::client().timeout(Duration::from_secs(30)).user_agent(concat!("DiscordObsidian/", env!("CARGO_PKG_VERSION"))).build() {
        Ok(client) => client,
        Err(e) => {
            log::warn!("fonts: {e}");
            return 0;
        }
    };
    let fetch = |font: &'static DiscordFont| {
        let client = client.clone();
        async move {
            let failed = |e: reqwest::Error| e.without_url().to_string();
            let mut response = client.get(font.url()).send().await.and_then(reqwest::Response::error_for_status).map_err(failed)?;
            let mut woff2 = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(failed)? {
                if woff2.len() + chunk.len() > MAX_DOWNLOAD {
                    return Err("too big".to_string());
                }
                woff2.extend_from_slice(&chunk);
            }
            let path = font.path().ok_or("no cache folder")?;
            font.save(&woff2, path.parent().ok_or("no cache folder")?)
        }
    };
    runtime.block_on(async {
        let running: Vec<_> = fonts.iter().map(|&font| (font, tokio::task::spawn(fetch(font)))).collect();
        let mut got = 0;
        for (font, task) in running {
            match task.await.map_err(|e| e.to_string()).and_then(|r| r) {
                Ok(()) => got += 1,
                Err(e) => log::warn!("fonts: couldn't get {} from Discord: {e}", font.name),
            }
        }
        got
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_font_has_its_own_file() {
        let mut assets: Vec<_> = all().map(|f| f.asset).collect();
        assets.sort_unstable();
        assets.dedup();
        assert_eq!(assets.len(), 11);
        assert!(all().all(|f| f.asset.len() == 16 && f.sha256.len() == 64));
        assert_eq!(GG_SANS[0].url(), "https://discord.com/assets/66d715454104d24e.woff2");
    }

    /// Anything but the file named here (an error page, a changed font) is
    /// refused, and nothing is left behind.
    #[test]
    fn another_file_is_refused() {
        let dir = std::env::temp_dir().join(format!("rustcord-fonts-test-{}", std::process::id()));
        assert!(GG_SANS[0].save(b"<!DOCTYPE html>", &dir).is_err());
        assert!(!dir.exists());
    }

    /// The real files, from Discord: `cargo test -p rustcord -- --ignored discords_fonts`.
    #[test]
    #[ignore = "downloads from discord.com"]
    fn discords_fonts_are_unpacked() {
        let dir = std::env::temp_dir().join(format!("rustcord-fonts-real-{}", std::process::id()));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for font in all() {
            let woff2 = runtime.block_on(async { reqwest::get(font.url()).await.unwrap().error_for_status().unwrap().bytes().await.unwrap() });
            font.save(&woff2, &dir).unwrap_or_else(|e| panic!("{}: {e}", font.name));
            let saved = std::fs::read(font.path_in(&dir)).unwrap();
            assert!(ttf_parser::Face::parse(&saved, 0).unwrap().glyph_index('R').is_some(), "{}", font.name);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 11);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
