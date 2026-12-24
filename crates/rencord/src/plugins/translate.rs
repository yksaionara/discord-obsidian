//! Translate: Vencord's Translate, done on this PC. "Translate" on a
//! message's menu or hover bar shows its text in your language, in place of
//! the original (or, with a setting, under it as Vencord does). RustCord
//! runs the translation itself, with Firefox's offline translation models:
//! no message is sent to a translation service, and each language's model
//! is downloaded once.
//!
//! Vencord's Auto Translate too: a button by the message box (a click opens
//! the languages, a right-click or Shift+click turns it on or off) and,
//! while it's on, your messages are translated before they're sent. The
//! client does that part (`ui/translate_send.rs`).

use crate::{ActionIcon, ActionOutcome, Category, Cx, MessageAction, Plugin, PluginMeta, PluginSettings, SettingDef};
use discord::model::Message;

pub struct Translate;

pub const ID: &str = "Translate";
/// The settings the message box's side reads.
pub const AUTO_TRANSLATE: &str = "auto_translate";
pub const CHAT_BAR_BUTTON: &str = "chat_bar_button";
pub const SEND_SOURCE: &str = "send_source";
pub const SEND_TARGET: &str = "send_target";
pub const ENGINE: &str = "engine";

/// The translation engines: Firefox's offline models (the default), or online
/// services, which cope better with slang but are sent the text.
pub const ENGINES: &[(&str, &str)] = &[("firefox", "Firefox (on this PC)"), ("online", "MyMemory and Google (online)")];

/// Whether the online services translate instead of the offline models.
pub fn online(settings: &PluginSettings) -> bool {
    settings.text(ENGINE) == "online"
}

/// Every language there are models for: its tag and English name (from
/// `Intl.DisplayNames`), by name.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("af", "Afrikaans"),
    ("sq", "Albanian"),
    ("ar", "Arabic"),
    ("az", "Azerbaijani"),
    ("bn", "Bangla"),
    ("eu", "Basque"),
    ("be", "Belarusian"),
    ("bs", "Bosnian"),
    ("bg", "Bulgarian"),
    ("ca", "Catalan"),
    ("zh-Hans", "Chinese, Simplified"),
    ("zh-Hant", "Chinese, Traditional"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("en", "English"),
    ("et", "Estonian"),
    ("tl", "Filipino"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("gl", "Galician"),
    ("de", "German"),
    ("el", "Greek"),
    ("gu", "Gujarati"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hu", "Hungarian"),
    ("is", "Icelandic"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("kn", "Kannada"),
    ("ko", "Korean"),
    ("lv", "Latvian"),
    ("lt", "Lithuanian"),
    ("ms", "Malay"),
    ("ml", "Malayalam"),
    ("mr", "Marathi"),
    ("nb", "Norwegian Bokmål"),
    ("fa", "Persian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sr", "Serbian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("es", "Spanish"),
    ("sv", "Swedish"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("ug", "Uyghur"),
    ("vi", "Vietnamese"),
];

/// The "Translate into" choices: RustCord's language, then every language.
pub static TARGETS: [(&str, &str); LANGUAGES.len() + 1] = with_first(("auto", "Discord Obsidian's language"));
/// The "Translate from" choices: whatever the message is in, then every language.
pub static SOURCES: [(&str, &str); LANGUAGES.len() + 1] = with_first(("auto", "Detect the language"));

const fn with_first(first: (&'static str, &'static str)) -> [(&'static str, &'static str); LANGUAGES.len() + 1] {
    let mut out = [first; LANGUAGES.len() + 1];
    let mut i = 0;
    while i < LANGUAGES.len() {
        out[i + 1] = LANGUAGES[i];
        i += 1;
    }
    out
}

/// A setting's language: one of [`LANGUAGES`], `None` for "auto" (and for
/// anything else, like an old free-text setting that isn't a tag).
fn language(setting: &str) -> Option<String> {
    let setting = setting.trim();
    LANGUAGES.iter().find(|(tag, _)| tag.eq_ignore_ascii_case(setting)).map(|(tag, _)| tag.to_string())
}

/// Auto Translate's languages: what your messages are in (`None`: detect
/// it) and what they're translated into (English, as Vencord's, unless set).
pub fn send_languages(settings: &PluginSettings) -> (Option<String>, String) {
    (language(&settings.text(SEND_SOURCE)), language(&settings.text(SEND_TARGET)).unwrap_or_else(|| "en".into()))
}

impl Plugin for Translate {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "Translate",
            description: "Adds \"Translate\" to messages: their text, in your language, in place of the original (or under it). With Auto Translate, your own messages are translated before they're sent. It's translated on this PC with Firefox's offline models, so no message is sent anywhere; each language is downloaded once (about 25 MB). A setting picks MyMemory and Google instead, which know more slang but are sent the text.",
            authors: &["RustCord", "MidnightKingg"],
            vencord_equivalent: Some("Translate"),
            default_enabled: false,
            category: Category::Chat,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::select(ENGINE, "Translation engine", "Firefox's models work on this PC, so no message is sent anywhere. MyMemory and Google know more slang and abbreviations, but every text you translate is sent to them: other people's messages, and with Auto Translate your own before you send them.", "firefox", ENGINES),
            SettingDef::select("target", "Translate into", "The language messages are translated into.", "auto", &TARGETS),
            SettingDef::select("source", "Translate from", "The language messages are in. Detecting it can mistake a very short message for another language.", "auto", &SOURCES),
            SettingDef::bool(
                "below",
                "Show the translation under the message",
                "Keep the original text and show the translation under it, as Vencord does. Off, the translation takes the text's place, marked as translated, until you show the original again.",
                false,
            ),
            SettingDef::bool(
                AUTO_TRANSLATE,
                "Auto Translate",
                "Translate your messages before they're sent: Enter puts the translation in the message box, and Enter again sends it. Right-click or Shift+click the translate button by the message box to turn this on or off.",
                false,
            ),
            SettingDef::select(SEND_TARGET, "Translate my messages into", "The language Auto Translate puts your messages in.", "en", LANGUAGES),
            SettingDef::select(SEND_SOURCE, "Translate my messages from", "The language you write in. Detecting it can mistake a very short message for another language.", "auto", &SOURCES),
            SettingDef::bool(CHAT_BAR_BUTTON, "Show the translate button in the message box", "A click opens these languages; a right-click or Shift+click turns Auto Translate on or off.", true),
        ]
    }

    fn message_actions(&self, _cx: &Cx, msg: &Message) -> Vec<MessageAction> {
        if msg.content.trim().is_empty() {
            return Vec::new();
        }
        vec![MessageAction { id: "translate", label: "Translate".into(), danger: false, hover_bar: Some(ActionIcon::Translate) }]
    }

    fn run_message_action(&mut self, cx: &Cx, action: &str, msg: &mut Message) -> ActionOutcome {
        if action != "translate" || msg.content.trim().is_empty() {
            return ActionOutcome::Nothing;
        }
        ActionOutcome::Translate {
            from: language(&cx.settings.text("source")),
            to: language(&cx.settings.text("target")),
            below: cx.settings.bool("below"),
            online: online(&cx.settings),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_name_a_language_or_auto() {
        assert_eq!(language("pt"), Some("pt".into()));
        assert_eq!(language(" ZH-hant "), Some("zh-Hant".into()), "the tag as the models spell it");
        assert_eq!(language("auto"), None);
        assert_eq!(language("en&x=1"), None, "an old free-text setting that isn't a tag");
        assert_eq!(TARGETS[0].0, "auto");
        assert_eq!(&TARGETS[1..], LANGUAGES);
    }

    #[test]
    fn your_messages_go_into_english_unless_set() {
        let mut settings = PluginSettings::new(Translate.settings(), Default::default());
        assert_eq!(send_languages(&settings), (None, "en".to_string()));
        assert!(!settings.bool(AUTO_TRANSLATE), "off until it's turned on");
        assert!(settings.bool(CHAT_BAR_BUTTON));
        settings.set(SEND_TARGET, crate::SettingValue::Text("fr".into()));
        settings.set(SEND_SOURCE, crate::SettingValue::Text("pt".into()));
        assert_eq!(send_languages(&settings), (Some("pt".to_string()), "fr".to_string()));
    }
}
