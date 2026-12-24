//! Port of Vencord's AutoDNDWhilePlaying: another status while a game runs,
//! and yours back when it ends.

use crate::{Category, Plugin, PluginMeta, SettingDef};

pub const ID: &str = "AutoDNDWhilePlaying";
/// The setting: the status while you play.
pub const STATUS: &str = "statusToSet";

pub struct AutoDNDWhilePlaying;

impl Plugin for AutoDNDWhilePlaying {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Changes your status while a game is running and puts yours back afterwards. Needs Detect Running Games.",
            authors: &["RustCord", "blvckangel"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
            category: Category::Utility,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select(STATUS, "Status while playing", "Your status stays as it is while you're invisible.", "dnd", &[
            ("online", "Online"),
            ("idle", "Idle"),
            ("dnd", "Do Not Disturb"),
            ("invisible", "Invisible"),
        ])]
    }
}

/// A status the plugin changed, from what and to what. RustCord keeps it on
/// disk for each account, so yours comes back even when RustCord was closed
/// mid-game.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Changed {
    pub before: String,
    pub to: String,
}

/// One look at the game and your status: the status to set now, if any.
/// `playing` is None until it's known whether a game runs. `seen` says this
/// game was already dealt with, so a status you pick while you play stays.
/// `changed` is kept until your status is back: Discord can refuse it.
pub fn step(seen: &mut bool, changed: &mut Option<Changed>, current: &str, playing: Option<bool>, to: &str) -> Option<String> {
    // It's back, or was changed by hand since: nothing to put back.
    if changed.as_ref().is_some_and(|c| c.to != current || c.before == current) {
        *changed = None;
    }
    if !playing? {
        *seen = false;
        return changed.as_ref().map(|c| c.before.clone());
    }
    let first = !std::mem::replace(seen, true);
    match changed {
        Some(c) => {
            // Another status picked in the plugin's settings.
            let other = c.to != to;
            c.to = to.into();
            other.then(|| to.into())
        }
        _ if first && current != to && current != "invisible" => {
            *changed = Some(Changed { before: current.into(), to: to.into() });
            Some(to.into())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_changes_the_status_and_its_end_puts_it_back() {
        let (mut seen, mut changed) = (false, None);
        let mut look = |current: &str, playing| step(&mut seen, &mut changed, current, playing, "dnd");
        assert_eq!(look("online", None), None, "not known yet");
        assert_eq!(look("online", Some(false)), None);
        assert_eq!(look("online", Some(true)).as_deref(), Some("dnd"));
        assert_eq!(look("dnd", Some(true)), None);
        assert_eq!(look("dnd", Some(false)).as_deref(), Some("online"));
        assert_eq!(look("dnd", Some(false)).as_deref(), Some("online"), "until it went through");
        assert_eq!(look("online", Some(false)), None);
        assert_eq!(look("dnd", Some(false)), None, "set by hand later");
    }

    #[test]
    fn a_status_picked_while_playing_stays() {
        let (mut seen, mut changed) = (false, None);
        assert!(step(&mut seen, &mut changed, "online", Some(true), "dnd").is_some());
        assert_eq!(step(&mut seen, &mut changed, "idle", Some(true), "dnd"), None);
        assert_eq!(step(&mut seen, &mut changed, "idle", Some(false), "dnd"), None);
        assert_eq!(changed, None);
        // Already on it, or invisible: nothing to change or to put back.
        for current in ["dnd", "invisible"] {
            assert_eq!(step(&mut seen, &mut changed, current, Some(true), "dnd"), None);
            assert_eq!(step(&mut seen, &mut changed, current, Some(false), "dnd"), None);
        }
    }

    #[test]
    fn a_restart_in_the_middle_of_a_game_keeps_what_to_put_back() {
        let (mut seen, mut changed) = (false, None);
        assert!(step(&mut seen, &mut changed, "idle", Some(true), "dnd").is_some());
        seen = false;
        assert_eq!(step(&mut seen, &mut changed, "dnd", None, "dnd"), None);
        assert_eq!(step(&mut seen, &mut changed, "dnd", Some(true), "dnd"), None, "still playing");
        assert_eq!(step(&mut seen, &mut changed, "dnd", Some(false), "dnd").as_deref(), Some("idle"));
    }

    #[test]
    fn another_status_in_the_settings_applies_at_once() {
        let (mut seen, mut changed) = (false, None);
        assert!(step(&mut seen, &mut changed, "online", Some(true), "dnd").is_some());
        assert_eq!(step(&mut seen, &mut changed, "dnd", Some(true), "idle").as_deref(), Some("idle"));
        assert_eq!(step(&mut seen, &mut changed, "idle", Some(false), "idle").as_deref(), Some("online"));
    }
}
