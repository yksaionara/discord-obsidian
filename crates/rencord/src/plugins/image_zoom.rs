//! Settings for the media viewer's magnifier.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub struct ImageZoom;

impl Plugin for ImageZoom {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "ImageZoom", name: "ImageZoom",
            description: "Hold the left mouse button over a picture in the viewer. Scroll to zoom or hold Shift and scroll to resize the lens.",
            authors: &["RustCord"], vencord_equivalent: Some("ImageZoom"), default_enabled: false, category: Category::Media,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::number("zoom", "Magnification", "How many times larger the picture looks inside the lens.", 3.0, 1.25, 16.0),
            SettingDef::number("size", "Lens size", "Width of the lens in pixels.", 200.0, 64.0, 600.0),
            SettingDef::bool("square", "Square lens", "", false),
            SettingDef::bool("nearest", "Nearest neighbour", "Keep individual pixels sharp.", false),
            SettingDef::bool("remember", "Remember the last magnification", "Use the last zoom level the next time you open the lens.", false),
        ]
    }
}
