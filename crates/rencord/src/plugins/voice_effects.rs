//! VoiceEffects only changes the microphone. RustCord's Mic Test uses
//! the same signal path, so a call isn't needed to try the effects.

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef};

pub const ID: &str = "VoiceEffects";

pub struct VoiceEffects;

impl Plugin for VoiceEffects {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID, name: ID, authors: &["RustCord"], vencord_equivalent: None,
            default_enabled: false, category: Category::VoiceAndVideo,
            description: "Change your microphone sound. Listen with Mic Test in Voice & Video.",
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::select("preset", "Preset", "Choose Custom to use the controls below.", "custom",
                &[("custom", "Custom"), ("deep", "Deep voice"), ("bright", "Bright voice"), ("robot", "Robot"), ("radio", "Radio")]),
            SettingDef::number("bass", "Bass (dB)", "", 0.0, -12.0, 12.0),
            SettingDef::number("middle", "Middle (dB)", "", 0.0, -12.0, 12.0),
            SettingDef::number("treble", "Treble (dB)", "", 0.0, -12.0, 12.0),
            SettingDef::number("pitch", "Pitch (semitones)", "", 0.0, -12.0, 12.0),
            SettingDef::number("echo", "Echo (%)", "", 0.0, 0.0, 100.0),
            SettingDef::bool("robot", "Robot", "", false),
            SettingDef::bool("radio", "Radio", "", false),
        ]
    }
}

#[derive(Default, Debug, PartialEq)]
pub struct Options {
    pub eq: [i8; 3],
    pub pitch: i8,
    pub echo: u8,
    pub robot: bool,
    pub radio: bool,
}

pub fn options(s: &PluginSettings) -> Options {
    let signed = |key| s.number(key).round().clamp(-12.0, 12.0) as i8;
    match s.text("preset").as_str() {
        "deep" => Options { eq: [4, 0, -2], pitch: -4, ..Default::default() },
        "bright" => Options { eq: [-2, 1, 3], pitch: 3, ..Default::default() },
        "robot" => Options { robot: true, echo: 18, ..Default::default() },
        "radio" => Options { radio: true, ..Default::default() },
        _ => Options {
            eq: [signed("bass"), signed("middle"), signed("treble")],
            pitch: signed("pitch"), echo: s.number("echo").round().clamp(0.0, 100.0) as u8,
            robot: s.bool("robot"), radio: s.bool("radio"),
        },
    }
}

#[test]
fn default_is_dry_and_presets_override_the_controls() {
    let mut s = PluginSettings::new(VoiceEffects.settings(), Default::default());
    assert_eq!(options(&s), Options::default());
    s.set("preset", crate::SettingValue::Text("deep".into()));
    assert_eq!(options(&s).pitch, -4);
}
