//! CompressToFit (RustCord's own, issue #375): an attachment too big for the
//! account's upload limit is made smaller before it is sent, instead of
//! Discord refusing it. The work is RustCord's (apps/rustcord/src/compress.rs);
//! this is its switch.

use crate::{Category, Plugin, PluginMeta};

pub struct CompressToFit;

impl Plugin for CompressToFit {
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
