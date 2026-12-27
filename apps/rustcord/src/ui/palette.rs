//! The command palette: `>` in the Quick Switcher, or Ctrl + Shift + P
//! (⌘⇧P on macOS). What RustCord can do, by its name: the pages of Settings
//! and their sections, your status and accounts, the shortcuts' actions,
//! themes, plugins, and restarting or quitting RustCord.

use super::shortcuts::{self, Action};
use crate::app::{RustCord, SettingsTab};
use crate::features::{FriendsTab, StorePage};
use crate::hibernate::GameMode;
use crate::i18n::{tr, trf};
use crate::style::icon;
use discord::model::Id;
use eframe::egui;

/// What a command does.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Cmd {
    /// A shortcut's action.
    Run(Action),
    /// A page of Settings, at one of its sections.
    Page(SettingsTab, usize),
    /// A single setting, in that section.
    Setting(SettingsTab, usize, &'static str),
    Status(&'static str),
    CustomStatus,
    Account(Id),
    Friends(FriendsTab),
    Requests,
    NewMessage,
    Store(StorePage),
    LeaveCall,
    Camera,
    Quiet,
    Streamer,
    GameMode(GameMode),
    /// Discord's Dark, Ash, Onyx or Light.
    Theme(&'static str),
    Plugin(&'static str, bool),
    /// One of Settings → System → Window Layouts.
    Layout(usize),
    MessageLog,
    WhatsNew,
    CheckUpdates,
    Restart,
    SafeMode,
    Quit,
}

/// A command as listed: its name, what's written on the right, its icon.
pub(super) struct Entry {
    pub label: String,
    pub sub: String,
    pub glyph: &'static str,
    pub cmd: Cmd,
    /// Its name in English, which finds it too.
    english: &'static str,
}

/// How well `q` (lower case) finds a command: a name that starts with it, one
/// that has it, or one whose words (with what's on the right) are all in it.
fn rank(e: &Entry, q: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(0);
    }
    let (label, english) = (e.label.to_lowercase(), e.english.to_lowercase());
    if label.starts_with(q) || english.starts_with(q) {
        Some(0)
    } else if label.contains(q) || english.contains(q) {
        Some(1)
    } else {
        let sub = e.sub.to_lowercase();
        q.split_whitespace().all(|w| label.contains(w) || english.contains(w) || sub.contains(w)).then_some(2)
    }
}

fn glyph(act: Action) -> &'static str {
    match act {
        Action::Mute => icon::MIC,
        Action::Deafen => icon::HEADPHONES,
        Action::CurrentCall => icon::PHONE_CALL,
        Action::Soundboard => icon::MUSIC,
        Action::Search => icon::SEARCH,
        Action::Pins => icon::PIN,
        Action::Members => icon::PEOPLE,
        Action::Upload => icon::FILE,
        Action::CopyChannelLink => icon::LINK,
        Action::MarkServerRead | Action::OldestUnread => icon::UNREAD,
        Action::Expression(crate::features::ExpressionTab::Gifs) => icon::GIF,
        Action::Expression(crate::features::ExpressionTab::Stickers) => icon::STICKER,
        Action::Expression(_) => icon::EMOJI,
        Action::CreateServer => icon::ADD,
        Action::ZoomReset => icon::ZOOM_OUT,
        Action::Settings => icon::SETTINGS,
        Action::Help => icon::HELP,
        _ => icon::BOLT,
    }
}

impl RustCord {
    /// The commands `q` (lower case) finds, best first. With nothing typed:
    /// the everyday ones, without every section and plugin.
    pub(super) fn palette(&self, q: &str) -> Vec<Entry> {
        let mut all: Vec<Entry> = Vec::new();
        let mut add = |english: &'static str, sub: String, glyph: &'static str, cmd: Cmd| all.push(Entry { label: tr(english).to_string(), sub, glyph, cmd, english });
        let status = || tr("Status").to_string();
        for (name, value, glyph) in [("Online", "online", icon::USER), ("Idle", "idle", icon::USER), ("Do Not Disturb", "dnd", icon::BELL_SLASH), ("Invisible", "invisible", icon::EYE_SLASH)] {
            if self.store.chosen_status != value {
                add(name, status(), glyph, Cmd::Status(value));
            }
        }
        add("Set a custom status", status(), icon::EMOJI, Cmd::CustomStatus);
        // (The one switched to with a click: it says what it is now.)
        let state = |on: bool| tr(if on { "On" } else { "Off" }).to_string();
        add("Quiet Mode", state(self.prefs.quiet.now()), icon::BELL_SLASH, Cmd::Quiet);
        add("Streamer Mode", state(self.prefs.streaming()), icon::EYE_SLASH, Cmd::Streamer);
        if self.voice.is_some() {
            add("Disconnect", tr("Voice and Video").to_string(), icon::LEAVE, Cmd::LeaveCall);
        }
        if self.voice.is_some() || self.camera.on.is_some() {
            add(if self.camera.on.is_some() { "Turn Off Camera" } else { "Turn On Camera" }, tr("Voice and Video").to_string(), icon::TV, Cmd::Camera);
        }
        for (label, act, keys) in shortcuts::commands(&self.prefs.keybinds) {
            add(label, keys, glyph(act), Cmd::Run(act));
        }
        let home = || tr("Direct Messages").to_string();
        add("New Message", home(), icon::MESSAGE, Cmd::NewMessage);
        add("Friends", home(), icon::FRIENDS, Cmd::Friends(FriendsTab::Online));
        add("Add Friend", tr("Friends").to_string(), icon::USER_PLUS, Cmd::Friends(FriendsTab::AddFriend));
        add("Message Requests", home(), icon::MAIL, Cmd::Requests);
        add("Shop", home(), icon::SHOP, Cmd::Store(StorePage::Shop));
        add("Quests", home(), icon::BOLT, Cmd::Store(StorePage::Quests));
        if self.rencord.enabled("MessageLogger").is_some() {
            add("Message Log", "MessageLogger".into(), icon::MESSAGE, Cmd::MessageLog);
        }
        for (name, base) in [("Dark", "dark"), ("Ash", "ash"), ("Onyx", "onyx"), ("Light", "light")] {
            if self.rencord.theme.base != base {
                add(name, tr("Theme").to_string(), "appearance", Cmd::Theme(base));
            }
        }
        for (tab, label, icon) in super::settings::pages() {
            add(label, tr("User Settings").to_string(), icon, Cmd::Page(tab, 0));
        }
        let layouts = self.prefs.window_layouts.iter().enumerate();
        let layouts: Vec<Entry> = layouts.map(|(i, l)| Entry { label: l.name.clone(), sub: tr("Window Layouts").to_string(), glyph: icon::TV, cmd: Cmd::Layout(i), english: "" }).collect();
        let app = || "Discord Obsidian".to_string();
        add("What's New", app(), icon::STAR, Cmd::WhatsNew);
        if self.updater.is_some() {
            add("Check for Updates", app(), icon::DOWNLOAD, Cmd::CheckUpdates);
        }
        add("Restart", app(), icon::BOLT, Cmd::Restart);
        add("Restart in Safe Mode", app(), icon::SHIELD, Cmd::SafeMode);
        add("Quit Discord Obsidian", app(), icon::CLOSE, Cmd::Quit);
        if !q.is_empty() {
            for (mode, name) in [(GameMode::Off, "Off"), (GameMode::Blank, "Blank window"), (GameMode::Text, "One chat, text only")] {
                if self.prefs.game_mode != mode {
                    add(name, tr("Game Mode").to_string(), icon::GAME_CONTROLLER, Cmd::GameMode(mode));
                }
            }
            for (tab, page, icon, i, name) in super::settings::sections() {
                add(name, tr(page).to_string(), icon, Cmd::Page(tab, i));
            }
            for (tab, page, icon, i, name) in super::settings::single_settings() {
                add(name, tr(page).to_string(), icon, Cmd::Setting(tab, i, name));
            }
            for e in self.rencord.entries() {
                let label = if e.enabled { trf("Turn off {name}", &[("name", &e.meta.name)]) } else { trf("Turn on {name}", &[("name", &e.meta.name)]) };
                all.push(Entry { label, sub: tr("Rencord Plugins").to_string(), glyph: icon::PLUGIN, cmd: Cmd::Plugin(e.meta.id, !e.enabled), english: e.meta.name });
            }
        }
        all.extend(layouts);
        for a in super::switch_accounts::listed_accounts(self) {
            if self.account != Some(a.id) && !self.demo {
                let user = a.user();
                all.push(Entry { label: crate::streamer::name(&user).into_owned(), sub: tr("Switch Accounts").to_string(), glyph: icon::PROFILE, cmd: Cmd::Account(a.id), english: "" });
            }
        }
        // (Stable: within a rank, in the order above.)
        let mut found: Vec<(u8, Entry)> = all.into_iter().filter_map(|e| Some((rank(&e, q)?, e))).collect();
        found.sort_by_key(|(r, _)| *r);
        found.into_iter().map(|(_, e)| e).collect()
    }

    pub(super) fn run_palette(&mut self, ctx: &egui::Context, cmd: Cmd) {
        match cmd {
            Cmd::Run(act) => self.run_action(ctx, act),
            Cmd::Page(tab, section) => {
                super::settings::jump_to(ctx, section);
                self.settings_tab = tab;
                self.settings_open = true;
            }
            Cmd::Setting(tab, section, name) => {
                super::settings::jump_to_setting(ctx, section, name);
                self.settings_tab = tab;
                self.settings_open = true;
            }
            Cmd::Status(status) => {
                let custom = self.store.my_custom.clone();
                self.set_status(status, custom);
            }
            Cmd::CustomStatus => self.open_custom_status_dialog(),
            Cmd::Account(id) => self.switch_account(id),
            Cmd::Friends(tab) => {
                self.select_guild(None);
                self.select_channel(None);
                self.friends_open = true;
                self.requests_open = false;
                self.store_page = None;
                self.friends_tab = tab;
            }
            Cmd::Requests => {
                self.select_guild(None);
                self.open_message_requests();
            }
            Cmd::NewMessage => {
                self.select_guild(None);
                self.open_create_dm();
            }
            Cmd::Store(page) => {
                self.select_guild(None);
                self.open_store_page(page);
            }
            Cmd::LeaveCall => self.leave_voice(),
            Cmd::Camera => self.toggle_camera(),
            Cmd::Quiet => {
                let now = chrono::Local::now();
                if self.prefs.quiet.now() {
                    self.prefs.quiet.turn_off(now);
                } else {
                    self.prefs.quiet.turn_on(now, None);
                }
                self.save_prefs();
            }
            Cmd::Streamer => self.set_streamer_mode(!self.prefs.streaming()),
            Cmd::GameMode(mode) => {
                self.prefs.game_mode = mode;
                self.save_prefs();
            }
            Cmd::Theme(base) => self.set_base_theme(base),
            Cmd::Plugin(id, on) => {
                if let Some(i) = self.rencord.entries().iter().position(|e| e.meta.id == id) {
                    self.switch_plugin(i, on);
                    let name = self.rencord.entries()[i].meta.name;
                    self.toast_success(if on { trf("{name} is on.", &[("name", &name)]) } else { trf("{name} is off.", &[("name", &name)]) });
                }
            }
            Cmd::Layout(i) => self.use_window_layout(ctx, i),
            Cmd::MessageLog => super::message_log::open(ctx),
            Cmd::WhatsNew => self.whats_new = true,
            Cmd::CheckUpdates => {
                self.settings_tab = SettingsTab::About;
                self.settings_open = true;
                if let Some(u) = &self.updater {
                    u.check_now();
                }
            }
            Cmd::Restart => self.restart(ctx),
            Cmd::SafeMode => self.restart_with(ctx, &[crate::safe_mode::FLAG]),
            Cmd::Quit => self.quit(ctx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str, sub: &str, english: &'static str) -> Entry {
        Entry { label: label.into(), sub: sub.into(), glyph: "", cmd: Cmd::Quit, english }
    }

    #[test]
    fn a_command_is_found_by_its_name_its_page_and_in_english() {
        let e = entry("Klänge", "Benachrichtigungen", "Sounds");
        assert_eq!(rank(&e, ""), Some(0));
        assert_eq!(rank(&e, "klä"), Some(0));
        assert_eq!(rank(&e, "sound"), Some(0));
        assert_eq!(rank(&e, "änge"), Some(1));
        assert_eq!(rank(&e, "benach klä"), Some(2));
        assert_eq!(rank(&e, "benach mute"), None);
    }

    /// The single settings it finds are in a section that exists, once, and
    /// still have that name on their page (it's also in the table itself).
    #[test]
    fn single_settings_are_where_they_say() {
        let pages = [
            include_str!("settings.rs"),
            include_str!("own_look.rs"),
            include_str!("theme_builder.rs"),
            include_str!("notify_sounds.rs"),
            include_str!("speaking_ring.rs"),
            include_str!("backup.rs"),
            include_str!("game_mode.rs"),
            include_str!("registered_games.rs"),
            include_str!("process_viewer.rs"),
            include_str!("experimental.rs"),
        ];
        let mut seen = std::collections::HashSet::new();
        for (tab, page, _, section, name) in crate::ui::settings::single_settings() {
            let sections = crate::ui::settings::sections().filter(|s| s.0 == tab).count();
            assert!(section < sections.max(1), "{page} has no section {section} for {name}");
            assert!(seen.insert((page, name)), "{name} is listed twice");
            let quoted = format!("\"{name}\"");
            assert!(pages.iter().map(|p| p.matches(&quoted).count()).sum::<usize>() > 1, "no setting is called {name}");
        }
    }
}
