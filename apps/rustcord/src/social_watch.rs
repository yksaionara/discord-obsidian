//! Port of Vencord's RelationshipNotifier: notices when a friend, a friend
//! request, a group or a server goes away without you doing it. What you had
//! is compared with what is there now, after every event that can change it;
//! a copy on disk (sealed like the account's other cached data)
//! tells what went while RustCord wasn't running.

use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::store::Store;
use discord::model::{channel_kind, Id};
use rencord::plugins::vencord_ui::RELATIONSHIP_NOTIFIER_ID;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// How long a removal of your own explains something going missing.
const OWN_FOR: Duration = Duration::from_secs(120);
/// Notices shown one by one; the rest are counted in one more.
const SHOWN: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Friend,
    Request,
    Group,
    Server,
}

/// Names by id, so a notice can name what is already gone.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Social {
    friends: BTreeMap<u64, String>,
    requests: BTreeMap<u64, String>,
    groups: BTreeMap<u64, String>,
    servers: BTreeMap<u64, String>,
}

impl Social {
    fn of(store: &Store) -> Self {
        let mut out = Self::default();
        for r in store.relationships.values() {
            let list = match r.kind {
                1 => &mut out.friends,
                3 => &mut out.requests,
                _ => continue,
            };
            let user = r.user.as_ref().or_else(|| store.users.get(&r.id));
            list.insert(r.id.0, user.map_or_else(|| r.id.to_string(), |u| u.display_name().to_string()));
        }
        for c in store.channels.private().filter(|c| c.kind == channel_kind::GROUP_DM) {
            out.groups.insert(c.id.0, store.label(c));
        }
        // (A server you are only previewing isn't one of yours.)
        for (id, g) in store.guilds.iter().filter(|(id, _)| !store.lurking.contains(id)) {
            out.servers.insert(id.0, g.guild.name.clone());
        }
        out
    }

    /// What `self` had and `now` doesn't. `explained`: still around in
    /// another way (blocked, a request accepted, an outage).
    fn gone(&self, now: &Self, explained: impl Fn(Kind, Id) -> bool) -> Vec<(Kind, Id, String)> {
        let lists = [
            (Kind::Friend, &self.friends, &now.friends),
            (Kind::Request, &self.requests, &now.requests),
            (Kind::Group, &self.groups, &now.groups),
            (Kind::Server, &self.servers, &now.servers),
        ];
        let mut out = Vec::new();
        for (kind, before, after) in lists {
            for (id, name) in before.iter().filter(|(id, _)| !after.contains_key(id)) {
                if !explained(kind, Id(*id)) {
                    out.push((kind, Id(*id), name.clone()));
                }
            }
        }
        out
    }
}

/// Whether something missing from the lists is accounted for by `store`.
fn explained(store: &Store, kind: Kind, id: Id) -> bool {
    match kind {
        // Blocked, accepted or asked again: still an entry of its own. (An
        // entry of kind 0 only keeps an "Ignore".)
        Kind::Friend | Kind::Request => store.relationships.get(&id).is_some_and(|r| r.kind != 0),
        Kind::Group => false,
        Kind::Server => store.unavailable_guilds.contains(&id) || store.guilds.contains_key(&id),
    }
}

fn wording(kind: Kind, name: &str) -> String {
    let template = match kind {
        Kind::Friend => "{name} is no longer your friend.",
        Kind::Request => "{name} took back their friend request.",
        Kind::Group => "You are no longer in the group {name}.",
        Kind::Server => "You are no longer in the server {name}.",
    };
    trf(template, &[("name", &name)])
}

/// What you had when last looked at.
#[derive(Default)]
pub struct SocialWatch {
    /// The account `known` is about, and its lists.
    known: Option<(Option<Id>, Social)>,
    /// Removals you made yourself, and when.
    own: HashMap<Id, Instant>,
    /// Between READY and READY_SUPPLEMENTAL, which brings the last DMs, the
    /// lists aren't complete.
    loading: bool,
}

impl RustCord {
    /// You are removing this friend or request, or leaving this group or
    /// server: no notice for it.
    pub(crate) fn social_own(&mut self, id: Id) {
        self.social.own.insert(id, Instant::now());
    }

    pub(crate) fn social_loading(&mut self) {
        self.social.loading = true;
    }

    /// The account is loaded: compare it with the copy on disk.
    pub(crate) fn social_ready(&mut self) {
        self.social.loading = false;
        let account = self.account;
        let Some(plugin) = self.rencord.enabled(RELATIONSHIP_NOTIFIER_ID) else {
            // (An old copy would report everything since it was made.)
            self.social.known = None;
            if let (Some(a), false) = (account, self.demo) {
                crate::cache::forget_social(a);
            }
            return;
        };
        let offline = plugin.settings.bool("offlineRemovals");
        if self.social.known.as_ref().is_none_or(|(a, _)| *a != account) {
            let saved = account.filter(|_| offline && !self.demo).and_then(crate::cache::load_social);
            self.social.known = saved.and_then(|json| serde_json::from_slice(&json).ok()).map(|s| (account, s));
            self.social.own.clear();
        }
        self.social_check();
    }

    /// Something that can end a friendship or a membership happened.
    pub(crate) fn social_check(&mut self) {
        if self.social.loading || self.store.me.is_none() {
            return;
        }
        let Some(plugin) = self.rencord.enabled(RELATIONSHIP_NOTIFIER_ID) else {
            if self.social.known.take().is_some() {
                if let (Some(a), false) = (self.account, self.demo) {
                    crate::cache::forget_social(a);
                }
            }
            return;
        };
        let wants = |kind| {
            plugin.settings.bool(match kind {
                Kind::Friend => "friends",
                Kind::Request => "friendRequestCancels",
                Kind::Group => "groups",
                Kind::Server => "servers",
            })
        };
        let mut now = Social::of(&self.store);
        self.social.own.retain(|_, at| at.elapsed() < OWN_FOR);
        let gone = match &self.social.known {
            Some((account, known)) if *account == self.account => {
                if *known == now {
                    return;
                }
                let (store, own) = (&self.store, &self.social.own);
                known.gone(&now, |kind, id| !wants(kind) || own.contains_key(&id) || explained(store, kind, id))
            }
            _ => Vec::new(),
        };
        // (An outage isn't a goodbye: the server stays known until it's back
        // or gone for good.)
        if let Some((_, known)) = &self.social.known {
            for id in &self.store.unavailable_guilds {
                if let Some(name) = known.servers.get(&id.0) {
                    now.servers.entry(id.0).or_insert_with(|| name.clone());
                }
            }
        }
        if let (Some(a), false) = (self.account, self.demo) {
            if let Ok(json) = serde_json::to_vec(&now) {
                crate::cache::save_social(a, &json);
            }
        }
        self.social.known = Some((self.account, now));
        self.social_tell(gone);
    }

    fn social_tell(&mut self, gone: Vec<(Kind, Id, String)>) {
        if gone.is_empty() {
            return;
        }
        let mut lines: Vec<String> = gone.iter().take(SHOWN).map(|(kind, _, name)| wording(*kind, name)).collect();
        if gone.len() > SHOWN {
            lines.push(trf("{n} more friends, groups or servers are gone.", &[("n", &(gone.len() - SHOWN))]));
        }
        let quiet = !self.prefs.desktop_notifications || self.store.my_status == "dnd" || self.prefs.streaming_hides(|p| p.streamer_no_notifications);
        if !quiet && !self.ctx.input(|i| i.focused) {
            // (Nothing to open: a click only brings the window forward.)
            crate::tray::notify(crate::tray::Notification { title: tr("Friends and servers").into(), text: lines.join("\n"), avatar: None, target: None });
        }
        for line in lines {
            self.toast(line, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> Store {
        let mut s = Store::default();
        s.relationship_add(&json!({ "id": "2", "type": 1, "user": { "id": "2", "username": "pat", "global_name": "Pat" } }));
        s.relationship_add(&json!({ "id": "3", "type": 3, "user": { "id": "3", "username": "sam" } }));
        s.relationship_add(&json!({ "id": "4", "type": 4, "user": { "id": "4", "username": "out" } }));
        s.upsert_guild(&json!({ "id": "10", "name": "Rust" }));
        s.upsert_channel(&json!({ "id": "20", "type": 3, "name": "Trio", "recipients": [] }));
        s
    }

    fn gone(before: &Social, s: &Store) -> Vec<(Kind, u64, String)> {
        before.gone(&Social::of(s), |kind, id| explained(s, kind, id)).into_iter().map(|(k, id, n)| (k, id.0, n)).collect()
    }

    #[test]
    fn removals_are_named_and_nothing_else_is_reported() {
        let mut s = store();
        let before = Social::of(&s);
        assert!(gone(&before, &s).is_empty());
        // A new friend is no news; your own outgoing request isn't watched.
        s.relationship_add(&json!({ "id": "5", "type": 1, "user": { "id": "5", "username": "new" } }));
        s.relationship_remove(&json!({ "id": "4" }));
        assert!(gone(&before, &s).is_empty());

        s.relationship_remove(&json!({ "id": "2" }));
        s.relationship_remove(&json!({ "id": "3" }));
        s.remove_guild(Id(10));
        s.remove_channel_by_id(Id(20));
        assert_eq!(
            gone(&before, &s),
            vec![
                (Kind::Friend, 2, "Pat".to_string()),
                (Kind::Request, 3, "sam".to_string()),
                (Kind::Group, 20, "Trio".to_string()),
                (Kind::Server, 10, "Rust".to_string()),
            ]
        );
    }

    #[test]
    fn blocking_accepting_and_outages_are_not_removals() {
        let mut s = store();
        let before = Social::of(&s);
        s.relationship_add(&json!({ "id": "2", "type": 2 }));
        s.relationship_add(&json!({ "id": "3", "type": 1 }));
        s.guilds.remove(&Id(10));
        s.unavailable_guilds.insert(Id(10));
        assert!(gone(&before, &s).is_empty());
        // Only the "Ignore" left: the friendship itself is over.
        s.relationship_add(&json!({ "id": "2", "type": 0, "user_ignored": true }));
        assert_eq!(gone(&before, &s), vec![(Kind::Friend, 2, "Pat".to_string())]);
    }

    #[test]
    fn the_copy_on_disk_reads_back() {
        let before = Social::of(&store());
        let json = serde_json::to_vec(&before).unwrap();
        assert_eq!(serde_json::from_slice::<Social>(&json).unwrap(), before);
    }
}
