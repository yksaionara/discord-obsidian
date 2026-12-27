//! Local chat filtering. Rules never change relationships or the message store.
//! Compile on first use after a change, and share the result with the editor.

use crate::{Category, Cx, Entry, Plugin, PluginMeta, PluginSettings, SettingDef, SettingValue};
use discord::model::{Id, Message};
use regex::{Regex, RegexBuilder};
use std::{any::Any, cell::{OnceCell, RefCell}, collections::HashMap, hash::{DefaultHasher, Hash, Hasher}};

#[derive(Default)]
pub struct MessageFilter(OnceCell<Rules>);

impl Plugin for MessageFilter {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "MessageFilter", name: "MessageFilter",
            description: "Filters messages on this PC. Nothing is sent and nobody is blocked on Discord.",
            authors: &["RustCord"], vencord_equivalent: None, default_enabled: false, category: Category::PrivacyAndSafety,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("hide", "Hide completely", "Otherwise click a filtered message to read it.", false),
            SettingDef::text("words", "Words or phrases", "One per line, ignoring case. In any list, start a line with server:ID or channel:ID and a space to limit it to that place.", "channel:123456 spoiler", true),
            SettingDef::text("patterns", "Regular expressions", "One per line. Use (?i) to ignore case. Each list takes up to 64 entries of 256 characters each.", "server:123456 (?i)giveaway", true),
            SettingDef::text("people", "User IDs", "One user ID per line.", "123456789", true),
        ]
    }

    fn setting_changed(&mut self, _: &Cx, _: &str, _: &SettingValue) { self.0.take(); }
    fn stop(&mut self, _: &Cx) { self.0.take(); }
}

pub fn rules(entry: &Entry) -> Option<&Rules> {
    let plugin: &dyn Any = &*entry.plugin;
    Some(plugin.downcast_ref::<MessageFilter>()?.0.get_or_init(|| Rules::new(&entry.settings)))
}

enum Match { Person(Id), Text(Regex) }
enum Scope { Everywhere, Server(Id), Channel(Id) }

fn parse(key: &str, line: &str) -> Result<(Scope, Match), &'static str> {
    let id = |s: &str| s.parse::<u64>().ok().filter(|n| *n > 0).map(Id).ok_or("Expected a numeric ID.");
    let (scope, value) = if line.starts_with("server:") || line.starts_with("channel:") {
        let (prefix, value) = line.split_once(char::is_whitespace).ok_or("Add a space and a rule after the ID.")?;
        let scope = if let Some(s) = prefix.strip_prefix("server:") { Scope::Server(id(s)?) }
            else { Scope::Channel(id(prefix.trim_start_matches("channel:"))?) };
        (scope, value.trim())
    } else { (Scope::Everywhere, line) };
    if value.is_empty() || value.chars().count() > 256 { return Err("Use 1 to 256 characters."); }
    if key == "people" { return Ok((scope, Match::Person(id(value)?))); }
    let literal = key == "words";
    let escaped;
    let pattern = if literal { escaped = regex::escape(value); &escaped } else { value };
    let re = RegexBuilder::new(pattern).case_insensitive(literal).nest_limit(32)
        .size_limit(128 * 1024).dfa_size_limit(64 * 1024).build()
        .map_err(|_| "Invalid or overly complex regular expression.")?;
    Ok((scope, Match::Text(re)))
}

#[derive(Default)]
pub struct Rules {
    pub hide: bool,
    pub errors: Vec<(&'static str, usize, &'static str)>,
    entries: Vec<(Scope, Match)>,
    cache: RefCell<HashMap<Id, (u64, bool)>>,
}

impl Rules {
    fn new(settings: &PluginSettings) -> Self {
        let mut rules = Self { hide: settings.bool("hide"), ..Default::default() };
        for key in ["words", "patterns", "people"] {
            for (n, line) in settings.text(key).lines().enumerate().filter(|(_, l)| !l.trim().is_empty()).take(65).enumerate() {
                let (row, text) = line;
                if n == 64 {
                    rules.errors.push((key, row + 1, "Only the first 64 entries are used."));
                    break;
                }
                match parse(key, text.trim()) {
                    Ok(rule) => rules.entries.push(rule),
                    Err(error) => rules.errors.push((key, row + 1, error)),
                }
            }
        }
        rules
    }

    pub fn matches(&self, m: &Message, guild: Option<Id>) -> bool {
        if self.entries.is_empty() { return false; }
        let mut h = DefaultHasher::new();
        (m.author.id, m.channel_id, guild, &m.content).hash(&mut h);
        let hash = h.finish();
        let mut cache = self.cache.borrow_mut();
        if let Some(&(prev, matched)) = cache.get(&m.id) {
            if hash == prev { return matched; }
        }
        let matched = self.entries.iter().any(|(scope, rule)| {
            let here = match scope {
                Scope::Everywhere => true,
                Scope::Server(id) => guild == Some(*id),
                Scope::Channel(id) => m.channel_id == *id,
            };
            here && match rule {
                Match::Person(id) => m.author.id == *id,
                Match::Text(re) => re.is_match(&m.content),
            }
        });
        if cache.len() >= 8192 { cache.clear(); }
        cache.insert(m.id, (hash, matched));
        matched
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_and_edits() {
        let mut settings = PluginSettings::default();
        settings.set("words", SettingValue::Text("channel:1 a.b".into()));
        settings.set("patterns", SettingValue::Text("server:2 ^abc\n[\n(a{1000}){1000}".into()));
        settings.set("people", SettingValue::Text("42".into()));
        let rules = Rules::new(&settings);
        assert_eq!(rules.errors.len(), 2);
        let mut m = Message::default();
        m.content = "A.B".into();
        assert!(!rules.matches(&m, None));
        m.channel_id = Id(1);
        assert!(rules.matches(&m, None));
        m.content = "abc".into();
        assert!(!rules.matches(&m, None));
        assert!(rules.matches(&m, Some(Id(2))));
        m.author.id = Id(42);
        assert!(rules.matches(&m, None));
    }
}
