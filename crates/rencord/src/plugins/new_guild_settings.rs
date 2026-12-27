//! Apply a single settings patch only after a join started here succeeds.
//! The gateway may announce membership before or after the HTTP response.

use crate::{Category, Plugin, PluginMeta, SettingDef, Cx};
use discord::model::Id;
use std::{collections::{HashMap, HashSet}, time::Instant};

#[derive(Default)]
pub struct NewGuildSettings {
    started: HashMap<String, (Id, HashSet<Id>)>,
    waiting: HashMap<(Id, Id), Instant>,
}

impl NewGuildSettings {
    pub fn begin(&mut self, account: Id, key: String, existing: impl Iterator<Item = Id>) {
        if self.started.len() >= 16 { self.started.clear(); }
        self.started.insert(key, (account, existing.take(512).collect()));
    }

    pub fn accepted(&mut self, account: Id, key: &str, guild: Id) {
        let Some((me, before)) = self.started.remove(key) else { return };
        if me != account || before.len() == 512 || before.contains(&guild) { return; }
        if self.waiting.len() >= 16 { self.waiting.clear(); }
        self.waiting.insert((me, guild), Instant::now());
    }

    pub fn take(&mut self, account: Id, guild: Id) -> bool {
        self.waiting.remove(&(account, guild)).is_some_and(|start| start.elapsed().as_secs() < 120)
    }
}

impl Plugin for NewGuildSettings {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "NewGuildSettings", name: "NewGuildSettings",
            description: "Applies your notification and channel choices once when you join a server in Discord Obsidian. These settings sync with Discord.",
            authors: &["RustCord"], vencord_equivalent: Some("NewGuildSettings"), default_enabled: false, category: Category::ServersAndChannels,
        }
    }

    fn stop(&mut self, _: &Cx) { *self = Self::default(); }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("mute", "Mute Server", "", false),
            SettingDef::select("level", "Notification Settings", "", "default", &[("default", "Server Default"), ("0", "All Messages"), ("1", "Only @mentions"), ("2", "Nothing")]),
            SettingDef::bool("everyone", "Suppress @everyone and @here", "", false),
            SettingDef::bool("roles", "Suppress All Role @mentions", "", false),
            SettingDef::bool("highlights", "Turn off highlights", "", false),
            SettingDef::bool("push", "Turn off mobile push notifications", "", false),
            SettingDef::bool("channels", "Show All Channels", "", false),
        ]
    }
}

#[test]
fn only_confirmed_new_membership_once() {
    let mut joins = NewGuildSettings::default();
    joins.begin(Id(1), "abc".into(), [Id(2)].into_iter());
    joins.accepted(Id(1), "abc", Id(2));
    assert!(!joins.take(Id(1), Id(2)));
    joins.begin(Id(1), "xyz".into(), [Id(2)].into_iter());
    joins.accepted(Id(1), "xyz", Id(3));
    assert!(!joins.take(Id(2), Id(3)));
    assert!(joins.take(Id(1), Id(3)));
    assert!(!joins.take(Id(1), Id(3)));
}
