//! Port of Vencord's AnonymiseFileNames: files you upload get a new name
//! (random letters, a name of your choice, or the time), keeping their
//! extension and Discord's "SPOILER_" mark. Each attachment has a button
//! to rename it or keep its name, against the default.

use crate::{Category, Cx, Plugin, PluginMeta, SettingDef};
use discord::model::{OutgoingMessage, Upload};
use std::hash::{BuildHasher, Hasher};

pub struct AnonymiseFileNames;

const SPOILER: &str = "SPOILER_";

impl Plugin for AnonymiseFileNames {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "AnonymiseFileNames",
            name: "AnonymiseFileNames",
            description: "Gives the files you upload a new name, so their original names (which can say who or where you are) aren't shared.",
            authors: &["RustCord", "MidnightKingg"],
            vencord_equivalent: Some("AnonymiseFileNames"),
            default_enabled: false,
            category: Category::PrivacyAndSafety,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::select("method", "Name", "What the files are called instead.", "random", &[("random", "Random letters"), ("consistent", "Always the same name"), ("timestamp", "The time")]),
            SettingDef::number("randomisedLength", "Random name length", "How many letters a random name has.", 7.0, 1.0, 64.0),
            SettingDef::text("consistent", "Same name", "The name every file gets with \"Always the same name\".", "image", false),
            SettingDef::bool("anonymiseByDefault", "Anonymise by default", "Whether files are renamed unless their own button says otherwise.", true),
        ]
    }

    fn before_send(&mut self, cx: &Cx, msg: &mut OutgoingMessage) -> bool {
        self.name_uploads(cx, &mut msg.uploads);
        true
    }

    fn name_uploads(&mut self, cx: &Cx, uploads: &mut [Upload]) {
        let method = cx.settings.text("method");
        let by_default = cx.settings.bool("anonymiseByDefault");
        // (Each attachment's own button can say otherwise.)
        for (i, u) in uploads.iter_mut().enumerate().filter(|(_, u)| u.anonymise.unwrap_or(by_default)) {
            let stem = match method.as_str() {
                "consistent" => Some(cx.settings.text("consistent")).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "image".into()),
                "timestamp" => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()).to_string(),
                _ => random_name(cx.settings.number("randomisedLength").clamp(1.0, 64.0) as usize, i as u64),
            };
            u.filename = renamed(&u.filename, &stem);
        }
    }
}

/// `name` with its stem replaced by `stem`: the extension and a leading
/// "SPOILER_" stay.
fn renamed(name: &str, stem: &str) -> String {
    let (spoiler, rest) = match name.strip_prefix(SPOILER) {
        Some(rest) => (SPOILER, rest),
        None => ("", name),
    };
    // (".bashrc" has no extension; "a.tar.gz" keeps only ".gz", as Vencord does.)
    let ext = rest.rfind('.').filter(|i| *i > 0).map_or("", |i| &rest[i..]);
    format!("{spoiler}{stem}{ext}")
}

/// `len` random letters and digits.
fn random_name(len: usize, salt: u64) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    // (std's per-instance random hash keys: enough randomness for a file name.)
    let state = std::collections::hash_map::RandomState::new();
    (0..len)
        .map(|i| {
            let mut h = state.build_hasher();
            h.write_u64(salt);
            h.write_usize(i);
            CHARS[(h.finish() % CHARS.len() as u64) as usize] as char
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PluginSettings, SettingValue};
    use discord::model::{Upload, UploadData};

    fn send(method: &str, names: &[&str]) -> Vec<String> {
        send_each(method, true, &names.iter().map(|n| (*n, None)).collect::<Vec<_>>())
    }

    /// Files with their own choice (None: the default, `by_default`).
    fn send_each(method: &str, by_default: bool, files: &[(&str, Option<bool>)]) -> Vec<String> {
        let mut values = std::collections::BTreeMap::new();
        values.insert("method".to_string(), SettingValue::Text(method.into()));
        values.insert("anonymiseByDefault".to_string(), SettingValue::Bool(by_default));
        let settings = PluginSettings::new(AnonymiseFileNames.settings(), values);
        let cx = Cx { me: None, settings: &settings };
        let mut msg = OutgoingMessage {
            uploads: files.iter().map(|(n, anonymise)| Upload { filename: n.to_string(), description: None, data: UploadData::Memory(std::sync::Arc::from(&b"x"[..])), anonymise: *anonymise }).collect(),
            ..Default::default()
        };
        assert!(AnonymiseFileNames.before_send(&cx, &mut msg));
        msg.uploads.into_iter().map(|u| u.filename).collect()
    }

    #[test]
    fn files_are_renamed_keeping_extension_and_spoiler() {
        assert_eq!(send("consistent", &["holiday at home.jpg", "SPOILER_my face.png", "notes"]), ["image.jpg", "SPOILER_image.png", "image"]);
        let random = send("random", &["IMG_2024.jpeg"]);
        assert_eq!(random[0].len(), 7 + ".jpeg".len());
        assert!(random[0].ends_with(".jpeg") && !random[0].contains("IMG"));
        assert!(send("timestamp", &["a.gif"])[0].trim_end_matches(".gif").parse::<u64>().is_ok());
    }

    #[test]
    fn each_file_can_keep_its_name_or_be_renamed_against_the_default() {
        // #458: the attachment's own button.
        let files = [("me.jpg", None), ("keep.png", Some(false)), ("SPOILER_x.gif", Some(true))];
        assert_eq!(send_each("consistent", true, &files), ["image.jpg", "keep.png", "SPOILER_image.gif"]);
        assert_eq!(send_each("consistent", false, &files), ["me.jpg", "keep.png", "SPOILER_image.gif"]);
        // Out of the box, every file is renamed, as before.
        assert!(PluginSettings::new(AnonymiseFileNames.settings(), Default::default()).bool("anonymiseByDefault"));
    }
}
