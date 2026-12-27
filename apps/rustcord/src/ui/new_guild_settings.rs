//! NewGuildSettings shares the server menu's request and rollback path.

use crate::{app::RustCord, store::GuildNotify};
use discord::model::Id;
use rencord::plugins::new_guild_settings::NewGuildSettings;
use serde_json::json;

impl RustCord {
    pub(super) fn joining_server(&mut self, key: &str) {
        let Some(me) = self.store.me_id() else { return };
        let Some(plugin) = self.rencord.plugin_mut::<NewGuildSettings>("NewGuildSettings") else { return };
        let existing = self.store.guilds.keys().filter(|g| !self.store.lurking.contains(*g)).chain(self.store.unavailable_guilds.iter()).copied();
        plugin.begin(me, key.to_owned(), existing);
    }

    pub(super) fn joined_server(&mut self, key: &str, guild: Id) {
        let Some(me) = self.store.me_id() else { return };
        let Some(plugin) = self.rencord.plugin_mut::<NewGuildSettings>("NewGuildSettings") else { return };
        plugin.accepted(me, key, guild);
        self.apply_new_guild_settings(guild);
    }

    pub(crate) fn apply_new_guild_settings(&mut self, guild: Id) {
        if !self.member_of(guild) { return; }
        let Some(me) = self.store.me_id() else { return };
        let Some(plugin) = self.rencord.plugin_mut::<NewGuildSettings>("NewGuildSettings") else { return };
        if !plugin.take(me, guild) { return; }
        let Some(entry) = self.rencord.enabled("NewGuildSettings") else { return };
        let s = &entry.settings;
        let mut n = self.store.guild_notify.get(&guild).cloned().unwrap_or_default();
        let mut patch = json!({});
        let mute = s.bool("mute");
        if mute {
            patch["muted"] = json!(true);
            patch["mute_config"] = json!({ "selected_time_window": -1, "end_time": null });
            n.mute_until = None;
        }
        let level = s.text("level").parse::<u8>().ok().filter(|v| *v <= 2);
        if let Some(v) = level { patch["message_notifications"] = json!(v); }
        if s.bool("everyone") { n.suppress_everyone = true; patch["suppress_everyone"] = json!(true); }
        if s.bool("roles") { n.suppress_roles = true; patch["suppress_roles"] = json!(true); }
        if s.bool("highlights") { n.highlights = 1; patch["notify_highlights"] = json!(1); }
        if s.bool("push") { n.mobile_push = false; patch["mobile_push"] = json!(false); }
        if s.bool("channels") {
            n.flags &= !GuildNotify::OPT_IN_CHANNELS_ON;
            patch["flags"] = json!(n.flags);
        }
        if patch.as_object().is_none_or(|o| o.is_empty()) { return; }
        self.before_notify_change(guild);
        self.store.guild_notify.insert(guild, n);
        if mute { self.store.muted_guilds.insert(guild); }
        if let Some(v) = level { self.store.notify_level.insert(guild, v); }
        self.save_guild_settings(guild, patch);
    }
}
