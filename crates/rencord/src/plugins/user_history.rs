//! UserHistory keeps only names and avatar hashes that came with ordinary
//! gateway events. An account never sees another account's history.

use crate::{Category, Cx, Plugin, PluginMeta, SettingDef, SettingValue};
use discord::model::{Id, User};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub username: String,
    pub display: Option<String>,
    pub avatar: Option<String>,
}

#[derive(Default)]
pub struct UserHistory {
    people: BTreeMap<Id, BTreeMap<Id, VecDeque<Identity>>>,
    pub contacts: HashSet<Id>,
}

impl UserHistory {
    pub fn observe(&mut self, account: Id, user: &User) {
        if user.id == account || !self.contacts.contains(&user.id) || user.username.is_empty() { return; }
        let next = Identity {
            username: user.username.chars().take(64).collect(),
            display: user.global_name.as_ref().map(|n| n.chars().take(64).collect()),
            avatar: user.avatar.as_ref().map(|a| a.chars().take(64).collect()),
        };
        if self.people.len() >= 8 && !self.people.contains_key(&account) { self.people.pop_first(); }
        let people = self.people.entry(account).or_default();
        if people.len() >= 1500 && !people.contains_key(&user.id) { return; }
        let records = people.entry(user.id).or_default();
        if records.front() == Some(&next) { return; }
        records.push_front(next);
        records.truncate(6);
    }

    pub fn earlier(&self, account: Id, user: Id) -> impl Iterator<Item = &Identity> {
        self.people.get(&account).and_then(|p| p.get(&user)).into_iter().flatten().skip(1).take(5)
    }
}

impl Plugin for UserHistory {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "UserHistory", name: "UserHistory",
            description: "Remembers up to five earlier names and avatar references for friends and direct message contacts on this PC. Only pictures already in the cache can be shown.",
            authors: &["RustCord"], vencord_equivalent: None, default_enabled: false, category: Category::FriendsAndProfiles,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::button("clear", "Clear name history", "Remove earlier names and avatar references for all accounts on this PC.")]
    }

    fn setting_changed(&mut self, _: &Cx, key: &str, _: &SettingValue) {
        if key == "clear" { self.people.clear(); }
    }

    fn load_state(&mut self, state: &str, _: &Cx) {
        if state.len() <= 12 * 1024 * 1024 {
            self.people = serde_json::from_str(state).unwrap_or_default();
            if self.people.len() > 8 || self.people.values().any(|p| p.len() > 1500 || p.values().any(|v| v.len() > 6)) {
                self.people.clear();
            }
        }
    }

    fn save_state(&self, _: &Cx) -> Option<String> {
        serde_json::to_string(&self.people).ok().filter(|s| s.len() <= 12 * 1024 * 1024)
    }

    fn stop(&mut self, _: &Cx) { self.contacts.clear(); }
}

#[test]
fn only_contacts_and_only_changes() {
    let mut history = UserHistory::default();
    let mut user = User { id: Id(2), username: "test".into(), ..Default::default() };
    history.observe(Id(1), &user);
    assert!(history.people.is_empty());
    history.contacts.insert(user.id);
    for i in 0..8 {
        user.avatar = Some(i.to_string());
        history.observe(Id(1), &user);
        history.observe(Id(1), &user);
    }
    assert_eq!(history.earlier(Id(1), user.id).count(), 5);
    assert_eq!(history.earlier(Id(1), user.id).next().unwrap().avatar.as_deref(), Some("6"));
    assert_eq!(history.earlier(Id(3), user.id).count(), 0);
    let saved = serde_json::to_string(&history.people).unwrap();
    assert!(serde_json::from_str::<BTreeMap<Id, BTreeMap<Id, VecDeque<Identity>>>>(&saved).is_ok());
}
