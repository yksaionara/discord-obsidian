//! Port of Vencord's PinDMs: your own groups of direct messages, each with a
//! name and a colour, above the rest of the DM list and in the order you put
//! them in. (Discord's own "Pin" is separate: one group, newest first.)
//!
//! The groups are kept per account in the plugin's settings, in the shape
//! Vencord keeps them, so a Vencord settings export can be read as it is. The
//! list itself is drawn by the app (`ui::pin_dms`).

use crate::{Category, Plugin, PluginMeta, PluginSettings, SettingDef, SettingValue};
use discord::model::Id;
use serde::{Deserialize, Serialize};

pub const ID: &str = "PinDMs";

/// The colours a group can have (Discord's role colours), the first for a
/// new one.
pub const COLORS: [u32; 10] = [0x949ba4, 0x1abc9c, 0x2ecc71, 0x3498db, 0x9b59b6, 0xe91e63, 0xf1c40f, 0xe67e22, 0xe74c3c, 0x5865f2];

/// More than this in one list is a broken file, not somebody's groups.
const MOST: usize = 200;

pub struct PinDms;

impl Plugin for PinDms {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: "PinDMs",
            description: "Sorts direct messages into groups of your own, with names and colours, above the rest of the list. Right-click a direct message to put it in one.",
            authors: &["RustCord"],
            vencord_equivalent: Some("PinDMs"),
            default_enabled: false,
            category: Category::Appearance,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select(
            "pinOrder",
            "Order in a group",
            "Drag groups or move direct messages between them. With your own order you can also drag messages within a group or right-click to move them.",
            "LastMessage",
            &[("LastMessage", "Newest message first"), ("Custom", "Your own order")],
        )]
    }
}

/// One group of direct messages.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct Group {
    pub name: String,
    pub color: u32,
    pub channels: Vec<Id>,
    pub collapsed: bool,
}

fn key(account: Id) -> String {
    format!("groups:{account}")
}

/// This account's groups, from the top.
pub fn groups(settings: &PluginSettings, account: Id) -> Vec<Group> {
    match settings.values().get(&key(account)) {
        Some(SettingValue::Text(json)) => serde_json::from_str(json).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The setting that keeps `groups` for this account.
pub fn stored(account: Id, groups: &[Group]) -> (String, SettingValue) {
    (key(account), SettingValue::Text(serde_json::to_string(groups).unwrap_or_default()))
}

/// Whether groups keep the order you put their messages in.
pub fn own_order(settings: &PluginSettings) -> bool {
    settings.text("pinOrder") == "Custom"
}

/// Which group a direct message is in.
pub fn group_of(groups: &[Group], channel: Id) -> Option<usize> {
    groups.iter().position(|g| g.channels.contains(&channel))
}

/// Put a direct message in group `to` (None: in no group), at its top.
pub fn put(groups: &mut [Group], channel: Id, to: Option<usize>) {
    for g in groups.iter_mut() {
        g.channels.retain(|c| *c != channel);
    }
    if let Some(g) = to.and_then(|i| groups.get_mut(i)) {
        g.channels.insert(0, channel);
    }
}

/// Move the item at `at` one place up or down; whether there was room.
pub fn shift<T>(list: &mut [T], at: usize, up: bool) -> bool {
    let to = if up { at.checked_sub(1) } else { Some(at + 1) };
    match to.filter(|to| at < list.len() && *to < list.len()) {
        Some(to) => {
            list.swap(at, to);
            true
        }
        None => false,
    }
}

/// The groups in a Vencord settings export (Settings → Backup & Restore) or
/// its settings.json: this account's, or the only ones there are.
pub fn from_vencord(json: &str, account: Id) -> Option<Vec<Group>> {
    let file: serde_json::Value = serde_json::from_str(json).ok()?;
    // The export holds the settings file one level down.
    let plugins = [&file["settings"]["plugins"], &file["plugins"]].into_iter().find(|p| p.is_object())?;
    let by_user = plugins["PinDMs"]["userBasedCategoryList"].as_object()?;
    let list = match by_user.get(&account.to_string()) {
        Some(list) => list,
        None if by_user.len() == 1 => by_user.values().next()?,
        None => return None,
    };
    let groups: Vec<Group> = list.as_array()?.iter().take(MOST).filter_map(|g| Group::deserialize(g).ok()).collect();
    (!groups.is_empty()).then_some(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, channels: &[u64]) -> Group {
        Group { name: name.into(), channels: channels.iter().map(|c| Id(*c)).collect(), ..Default::default() }
    }

    #[test]
    fn a_message_is_in_one_group_at_most() {
        let mut groups = vec![group("Family", &[1, 2]), group("Work", &[3])];
        put(&mut groups, Id(2), Some(1));
        assert_eq!(groups, [group("Family", &[1]), group("Work", &[2, 3])]);
        assert_eq!((group_of(&groups, Id(2)), group_of(&groups, Id(9))), (Some(1), None));
        put(&mut groups, Id(2), None);
        assert_eq!(group_of(&groups, Id(2)), None);
    }

    #[test]
    fn moving_stops_at_the_ends() {
        let mut list = [1, 2, 3];
        assert!(!shift(&mut list, 0, true) && !shift(&mut list, 2, false) && !shift(&mut list, 7, true));
        assert!(shift(&mut list, 0, false));
        assert_eq!(list, [2, 1, 3]);
    }

    #[test]
    fn groups_survive_being_kept_and_are_per_account() {
        let mut settings = PluginSettings::new(PinDms.settings(), Default::default());
        let mine = vec![Group { collapsed: true, color: 0x3498db, ..group("Friends", &[5]) }];
        let (key, value) = stored(Id(7), &mine);
        settings.set(&key, value);
        assert_eq!(groups(&settings, Id(7)), mine);
        assert!(groups(&settings, Id(8)).is_empty());
    }

    #[test]
    fn vencords_groups_are_read_from_its_export() {
        let list = r#"{"7": [{"id": "a", "name": "Friends", "color": 3447003, "channels": ["5", "6"], "collapsed": false}]}"#;
        let export = format!(r#"{{"settings": {{"plugins": {{"PinDMs": {{"enabled": true, "userBasedCategoryList": {list}}}}}}}, "quickCss": ""}}"#);
        let expected = vec![Group { color: 3447003, ..group("Friends", &[5, 6]) }];
        assert_eq!(from_vencord(&export, Id(7)), Some(expected.clone()));
        // The settings file itself, and an account that isn't in it when there's just one.
        let file = format!(r#"{{"plugins": {{"PinDMs": {{"userBasedCategoryList": {list}}}}}}}"#);
        assert_eq!(from_vencord(&file, Id(1)), Some(expected));
        assert_eq!(from_vencord("not json", Id(7)), None);
        assert_eq!(from_vencord("{}", Id(7)), None);
    }
}
