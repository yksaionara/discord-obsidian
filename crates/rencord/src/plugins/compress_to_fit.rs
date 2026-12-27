//! CompressToFit (RustCord's own, issue #375): an attachment too big for the
//! account's upload limit is made smaller before it is sent, instead of
//! Discord refusing it. The work is RustCord's (apps/rustcord/src/compress.rs);
//! this is its switch.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub struct CompressToFit;

impl Plugin for CompressToFit {
    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::select("quality", "Compression quality", "Best starts with the most detail. Balanced leaves room under the upload limit. Smallest reduces picture quality and video bitrate to save data.", "balanced",
                &[("best", "Best quality that fits"), ("balanced", "Balanced"), ("small", "Smallest")]),
            #[cfg(windows)]
            SettingDef::select("height", "Maximum video height", "Taller videos shrink to this height without changing their proportions. Discord Obsidian may shrink them further to fit.", "1920",
                &[("360", "360p"), ("480", "480p"), ("720", "720p"), ("1080", "1080p"), ("1920", "1920p")]),
            #[cfg(windows)]
            SettingDef::select("fps", "Maximum frame rate", "Fewer frames per second leave more room for detail in each frame. Slower videos keep their original frame rate.", "30",
                &[("15", "15 fps"), ("24", "24 fps"), ("30", "30 fps"), ("60", "60 fps")]),
        ]
    }

    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "CompressToFit",
            name: "CompressToFit",
            description: "Files over your upload limit are compressed on this PC to fit before they are sent: still pictures become JPEGs, and on Windows videos become MP4s. The file on disk stays as it is.",
            authors: &["RustCord"],
            vencord_equivalent: None,
            default_enabled: false,
            category: Category::Media,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn off_until_turned_on() {
        let mut plugins = crate::Rencord::load(None);
        assert!(plugins.enabled("CompressToFit").is_none());
        let index = plugins
            .entries()
            .iter()
            .position(|p| p.meta.id == "CompressToFit")
            .unwrap();
        plugins.set_enabled(index, true);
        assert!(plugins.enabled("CompressToFit").is_some());
    }
}
