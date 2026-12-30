//! # Rencord
//!
//! RustCord's built-in client-mod system: a native take on Vencord.
//!
//! Vencord plugins patch Discord's web bundle and React tree, which a native
//! client doesn't have. Rencord instead exposes typed hooks at the points
//! Vencord plugins usually patch (sending, editing, incoming messages,
//! deletions, typing and message context menus), so Vencord plugins can be
//! ported natively. Settings are declarative and rendered by the client.

pub mod plugins;
pub mod profiles;
pub use profiles::{for_backup, restored};
pub mod settings;
pub mod theme;
pub mod wasm;

pub use settings::{PluginSettings, SettingDef, SettingKind, SettingValue};

use discord::model::{Id, Message, OutgoingMessage};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct PluginMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub authors: &'static [&'static str],
    /// The Vencord plugin this recreates, if any.
    pub vencord_equivalent: Option<&'static str>,
    pub default_enabled: bool,
    /// Where Settings > Plugins lists it.
    pub category: Category,
}

/// The groups Settings > Plugins sorts plugins into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    /// Writing, reading and keeping messages.
    Chat,
    /// How RustCord looks.
    Appearance,
    ServersAndChannels,
    FriendsAndProfiles,
    VoiceAndVideo,
    /// Pictures, files, GIFs, emojis and music.
    Media,
    PrivacyAndSafety,
    /// Everything else.
    Utility,
}

impl Category {
    /// In the order Settings shows them.
    pub const ALL: [Category; 8] = [
        Category::Chat,
        Category::Appearance,
        Category::ServersAndChannels,
        Category::FriendsAndProfiles,
        Category::VoiceAndVideo,
        Category::Media,
        Category::PrivacyAndSafety,
        Category::Utility,
    ];
}

/// Context handed to every hook.
pub struct Cx<'a> {
    /// The logged-in user's id.
    pub me: Option<Id>,
    pub settings: &'a PluginSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteAction {
    /// Drop the message from the client (default Discord behaviour).
    Remove,
    /// Keep the message; the plugin has marked it in `msg.meta`.
    Keep,
}

#[derive(Clone, Debug)]
pub struct MessageAction {
    pub id: &'static str,
    pub label: String,
    pub danger: bool,
    /// Also a button on the message's hover bar (Vencord's message popover
    /// buttons), drawn with this icon.
    pub hover_bar: Option<ActionIcon>,
}

/// The icons a plugin's message action can have on the hover bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionIcon {
    Translate,
    Mention,
    /// "<>": the message as Discord sent it.
    Raw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionOutcome {
    Nothing,
    RemoveMessage,
    /// Open this address in the browser (the client opens https ones only).
    OpenUrl(String),
    /// Insert a user mention into a draft without sending it.
    InsertMention(Id),
    /// Copy text to the local clipboard, only on a user action.
    CopyText(String),
    /// Show a message's text and its data (JSON) as Discord sent them.
    ShowRaw { text: String, data: String },
    /// Translate the message's text on this PC, or with `online` by MyMemory
    /// and Google: from a language tag ("pt") or the one it's in (`None`),
    /// into one or RustCord's language (`None`). It takes the text's place, or
    /// with `below` shows under it.
    Translate { from: Option<String>, to: Option<String>, below: bool, online: bool },
}

/// A Rencord plugin. Every hook has a no-op default, so a plugin only
/// implements what it needs.
pub trait Plugin: Send + Any {
    fn meta(&self) -> PluginMeta;

    fn settings(&self) -> Vec<SettingDef> {
        Vec::new()
    }

    /// Saved per-plugin state (not shown in settings), handed back on the next
    /// start through `load_state`.
    fn load_state(&mut self, _state: &str, _cx: &Cx) {}
    fn save_state(&self, _cx: &Cx) -> Option<String> {
        None
    }

    /// A setting was changed by the user (or a button setting was clicked).
    fn setting_changed(&mut self, _cx: &Cx, _key: &str, _value: &SettingValue) {}

    fn start(&mut self, _cx: &Cx) {}
    fn stop(&mut self, _cx: &Cx) {}

    /// Fake messages to draw in `channel`, merged into its history by the
    /// client without touching the real store (Rencord's FakeMessage).
    fn fake_messages(&self, _cx: &Cx, _channel: Id) -> Vec<Message> {
        Vec::new()
    }

    /// Called before a message is sent. Mutate it, or return `false` to cancel.
    fn before_send(&mut self, _cx: &Cx, _msg: &mut OutgoingMessage) -> bool {
        true
    }

    /// Files are about to be uploaded: choose the names they get. (A
    /// message's own files come with [`Plugin::before_send`].)
    fn name_uploads(&mut self, _cx: &Cx, _uploads: &mut [discord::model::Upload]) {}

    /// Called before an edit is submitted. Return `false` to cancel.
    fn before_edit(&mut self, _cx: &Cx, _channel: Id, _content: &mut String) -> bool {
        true
    }

    /// A message arrived over the gateway.
    fn message_create(&mut self, _cx: &Cx, _msg: &mut Message) {}

    /// A message was edited. `new` starts as a copy of `old` with the update applied.
    fn message_update(&mut self, _cx: &Cx, _old: &Message, _new: &mut Message) {}

    /// A message was deleted.
    fn message_delete(&mut self, _cx: &Cx, _msg: &mut Message) -> DeleteAction {
        DeleteAction::Remove
    }

    /// RustCord is about to send a typing indicator. Return `false` to suppress it.
    fn typing(&mut self, _cx: &Cx, _channel: Id) -> bool {
        true
    }

    /// A reply to `author`'s message in `channel` is being started. Return
    /// `false` to start it with the reply bar's "@" (ping the author) off;
    /// the bar's toggle still has the last word.
    fn reply_mention(&mut self, _cx: &Cx, _channel: Id, _author: Id) -> bool {
        true
    }

    /// Extra entries for a message's context menu.
    fn message_actions(&self, _cx: &Cx, _msg: &Message) -> Vec<MessageAction> {
        Vec::new()
    }

    fn run_message_action(&mut self, _cx: &Cx, _action: &str, _msg: &mut Message) -> ActionOutcome {
        ActionOutcome::Nothing
    }
}

/// How often a plugin's own code ran since RustCord started, and how long
/// that took.
#[derive(Clone, Copy, Debug, Default)]
pub struct Used {
    pub calls: u64,
    pub time: std::time::Duration,
    pub longest: std::time::Duration,
}

impl Used {
    fn since(&mut self, began: std::time::Instant) {
        let took = began.elapsed();
        self.calls += 1;
        self.time += took;
        self.longest = self.longest.max(took);
    }
}

pub struct Entry {
    pub used: Used,
    pub plugin: Box<dyn Plugin>,
    pub meta: PluginMeta,
    pub enabled: bool,
    /// On, but not running: Safe Mode.
    pub paused: bool,
    pub settings: PluginSettings,
    /// Set if the plugin panicked; it is disabled until restart.
    pub crashed: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginConfig {
    pub enabled: bool,
    #[serde(default)]
    pub settings: BTreeMap<String, SettingValue>,
    /// A plugin's own saved state (e.g. FakeMessage's fakes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ThemeConfig {
    /// URL or local file path of the active theme.
    #[serde(default)]
    pub source: Option<String>,
    /// QuickCSS, translated after the theme so it wins.
    #[serde(default)]
    pub quick_css: String,
    /// Base appearance: "dark" (default), "ash" or "onyx".
    #[serde(default)]
    pub base: String,
}

#[derive(Default, Serialize, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    profiles: BTreeMap<String, profiles::Profile>,
    #[serde(default)]
    plugins: BTreeMap<String, PluginConfig>,
    #[serde(default)]
    theme: ThemeConfig,
}

pub struct Rencord {
    /// Safe Mode: no plugin runs, and which ones are on stays saved.
    paused: bool,
    /// The theme and QuickCSS Safe Mode keeps off, for `save`.
    paused_theme: Option<ThemeConfig>,
    pub profiles: BTreeMap<String, profiles::Profile>,
    pub external: wasm::External,
    entries: Vec<Entry>,
    path: Option<PathBuf>,
    me: Option<Id>,
    pub theme: ThemeConfig,
}

impl Entry {
    /// Whether its switch is on: it runs, or would without Safe Mode.
    pub fn on(&self) -> bool {
        self.enabled || self.paused
    }

    /// Run one of the plugin's hooks. A plugin that panics is disabled
    /// instead of taking the client down, and the hook gives `fallback`.
    fn guarded<R>(&mut self, me: Option<Id>, fallback: R, f: impl FnOnce(&mut dyn Plugin, &Cx) -> R) -> R {
        let cx = Cx { me, settings: &self.settings };
        let plugin = self.plugin.as_mut();
        let began = std::time::Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| f(plugin, &cx)));
        self.used.since(began);
        match result {
            Ok(r) => r,
            Err(_) => {
                log::error!("Rencord plugin {} panicked and was disabled", self.meta.id);
                self.enabled = false;
                self.crashed = Some("This plugin crashed and was disabled.".into());
                fallback
            }
        }
    }
}

impl Rencord {
    /// Load built-in plugins and saved settings from `path` (if any).
    pub fn load(path: Option<PathBuf>) -> Self {
        Self::load_as(path, false)
    }

    /// [`Self::load`]; `paused`: no plugin is started (Safe Mode). Their
    /// switches still show and change what is saved.
    pub fn load_as(path: Option<PathBuf>, paused: bool) -> Self {
        let file: ConfigFile = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let entries = plugins::builtin()
            .into_iter()
            .map(|mut plugin| {
                let meta = plugin.meta();
                let saved = file.plugins.get(meta.id);
                let settings = PluginSettings::new(
                    plugin.settings(),
                    saved.map(|s| s.settings.clone()).unwrap_or_default(),
                );
                if let Some(state) = saved.and_then(|s| s.state.as_deref()) {
                    plugin.load_state(state, &Cx { me: None, settings: &settings });
                }
                let on = saved.map(|s| s.enabled).unwrap_or(meta.default_enabled);
                Entry {
                    used: Used::default(),
                    enabled: on && !paused,
                    paused: on && paused,
                    settings,
                    plugin,
                    meta,
                    crashed: None,
                }
            })
            .collect();

        let profiles = file.profiles.into_iter().take(20).collect();
        let mut r = Self { paused, paused_theme: None, profiles, entries, path, me: None, theme: file.theme, external: Default::default() };
        let me = r.me;
        for e in r.entries.iter_mut().filter(|e| e.enabled) {
            e.guarded(me, (), |p, cx| p.start(cx));
        }
        r
    }

    pub fn save(&self) {
        let Some(path) = &self.path else { return };
        let file = ConfigFile {
            profiles: self.profiles.clone(),
            plugins: self
                .entries
                .iter()
                .map(|e| {
                    let state = e.plugin.save_state(&Cx { me: self.me, settings: &e.settings });
                    (
                        e.meta.id.to_string(),
                        PluginConfig { enabled: e.on(), settings: e.settings.values().clone(), state },
                    )
                })
                .collect(),
            theme: self.saved_theme(),
        };
        match serde_json::to_string_pretty(&file) {
            Ok(json) => {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Err(e) = std::fs::write(path, json) {
                    log::error!("couldn't save Rencord config: {e}");
                }
            }
            Err(e) => log::error!("couldn't serialize Rencord config: {e}"),
        }
    }

    /// Safe Mode: RustCord's own look until the next start. The theme and
    /// QuickCSS that were picked stay saved.
    pub fn pause_theme(&mut self) {
        let base = self.theme.base.clone();
        self.paused_theme = Some(std::mem::replace(&mut self.theme, ThemeConfig { base, ..Default::default() }));
    }

    /// What Safe Mode keeps off, to show it and take parts of it away.
    pub fn paused_theme(&mut self) -> Option<&mut ThemeConfig> {
        self.paused_theme.as_mut()
    }

    /// The theme to save: what is picked now, else what Safe Mode keeps off.
    fn saved_theme(&self) -> ThemeConfig {
        let mut theme = self.theme.clone();
        if let Some(off) = &self.paused_theme {
            theme.source = theme.source.or_else(|| off.source.clone());
            if theme.quick_css.is_empty() {
                theme.quick_css.clone_from(&off.quick_css);
            }
        }
        theme
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn set_me(&mut self, me: Option<Id>) {
        if self.me != me {
            self.external = Default::default();
        }
        self.me = me;
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The plugin with this id, if it's enabled (for features the client
    /// implements itself, like MessageSelect).
    pub fn enabled(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.enabled && e.meta.id == id)
    }

    pub fn set_enabled(&mut self, index: usize, enabled: bool) {
        let me = self.me;
        let paused = self.paused;
        let Some(e) = self.entries.get_mut(index) else { return };
        if paused {
            e.paused = enabled;
            return self.save();
        }
        if e.enabled == enabled {
            return;
        }
        e.enabled = enabled;
        if enabled {
            e.crashed = None;
        }
        if enabled {
            e.guarded(me, (), |p, cx| p.start(cx));
        } else {
            e.guarded(me, (), |p, cx| p.stop(cx));
        }
        self.save();
    }

    /// Apply a preset as one change on disk.
    pub fn set_settings(&mut self, index: usize, values: BTreeMap<String, SettingValue>) {
        let Some(e) = self.entries.get_mut(index) else { return };
        for (key, value) in &values {
            e.settings.set(key, value.clone());
        }
        for (key, value) in values {
            e.guarded(self.me, (), |p, cx| p.setting_changed(cx, &key, &value));
        }
        self.save();
    }

    pub fn set_setting(&mut self, index: usize, key: &str, value: SettingValue) {
        if let Some(e) = self.entries.get_mut(index) {
            e.settings.set(key, value.clone());
            let me = self.me;
            e.guarded(me, (), |p, cx| p.setting_changed(cx, key, &value));
            self.save();
        }
    }

    /// The enabled plugin with this id, if it's of type `T`.
    pub fn plugin_mut<T: Plugin + 'static>(&mut self, id: &str) -> Option<&mut T> {
        let e = self.entries.iter_mut().find(|e| e.enabled && e.meta.id == id)?;
        let any: &mut dyn Any = &mut *e.plugin;
        any.downcast_mut::<T>()
    }

    /// Fake messages of every enabled plugin for `channel`, sorted by id.
    pub fn fake_messages(&self, channel: Id) -> Vec<Message> {
        let me = self.me;
        let mut out = Vec::new();
        for e in self.entries.iter().filter(|e| e.enabled) {
            let cx = Cx { me, settings: &e.settings };
            if let Ok(mut list) = catch_unwind(AssertUnwindSafe(|| e.plugin.fake_messages(&cx, channel))) {
                out.append(&mut list);
            }
        }
        out.sort_by_key(|m| m.id);
        out
    }

    /// One fake message by id, if an enabled plugin provides it.
    pub fn fake_message(&self, channel: Id, id: Id) -> Option<Message> {
        self.fake_messages(channel).into_iter().find(|m| m.id == id)
    }

    /// Run `f` for every enabled plugin, isolating panics: a crashing plugin
    /// is disabled instead of taking the client down.
    fn each(&mut self, mut f: impl FnMut(&mut dyn Plugin, &Cx) -> bool) -> bool {
        let me = self.me;
        for e in self.entries.iter_mut().filter(|e| e.enabled) {
            if !e.guarded(me, true, &mut f) {
                return false;
            }
        }
        true
    }

    pub fn before_send(&mut self, msg: &mut OutgoingMessage) -> bool {
        let allowed = self.each(|p, cx| p.before_send(cx, msg));
        if allowed && msg.voice.is_none() {
            self.external.filter(false, &mut msg.content);
        }
        allowed
    }

    /// Files uploaded without a message of their own (a forum post's, a
    /// command's or a bot form's) get their names.
    pub fn name_uploads(&mut self, uploads: &mut [discord::model::Upload]) {
        self.each(|p, cx| {
            p.name_uploads(cx, uploads);
            true
        });
    }

    pub fn before_edit(&mut self, channel: Id, content: &mut String) -> bool {
        let allowed = self.each(|p, cx| p.before_edit(cx, channel, content));
        if allowed {
            self.external.filter(true, content);
        }
        allowed
    }

    pub fn message_create(&mut self, msg: &mut Message) {
        self.each(|p, cx| {
            p.message_create(cx, msg);
            true
        });
    }

    pub fn message_update(&mut self, old: &Message, new: &mut Message) {
        self.each(|p, cx| {
            p.message_update(cx, old, new);
            true
        });
    }

    /// `Keep` if any plugin wants to keep the message.
    pub fn message_delete(&mut self, msg: &mut Message) -> DeleteAction {
        let mut action = DeleteAction::Remove;
        self.each(|p, cx| {
            if p.message_delete(cx, msg) == DeleteAction::Keep {
                action = DeleteAction::Keep;
            }
            true
        });
        action
    }

    pub fn typing(&mut self, channel: Id) -> bool {
        self.each(|p, cx| p.typing(cx, channel))
    }

    /// Whether a new reply to `author` starts with its ping on.
    pub fn reply_mention(&mut self, channel: Id, author: Id) -> bool {
        self.each(|p, cx| p.reply_mention(cx, channel, author))
    }

    /// (plugin index, action) pairs for a message's context menu.
    pub fn message_actions(&self, msg: &Message) -> Vec<(usize, MessageAction)> {
        let me = self.me;
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.enabled)
            .flat_map(|(i, e)| {
                let cx = Cx { me, settings: &e.settings };
                // (A menu is drawn from `&self`: a plugin that panics here
                // just offers nothing, and is disabled by its next hook.)
                catch_unwind(AssertUnwindSafe(|| e.plugin.message_actions(&cx, msg)))
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |a| (i, a))
            })
            .collect()
    }

    pub fn run_message_action(&mut self, index: usize, action: &str, msg: &mut Message) -> ActionOutcome {
        let me = self.me;
        match self.entries.get_mut(index) {
            Some(e) if e.enabled => e.guarded(me, ActionOutcome::Nothing, |p, cx| p.run_message_action(cx, action, msg)),
            _ => ActionOutcome::Nothing,
        }
    }
}
