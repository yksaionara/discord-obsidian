//! What the "What's New" window (`ui::whats_new`) says about this version.
//!
//! Rewritten for every release, betas too, in the commit that raises the
//! version (a test fails until it is). Everything people can notice is in it,
//! the most important first, one plain sentence each: the window scrolls. More
//! about a change, and who made it, belongs in the release notes on GitHub,
//! which the window links to.
//!
//! The texts go through `i18n::tr`: with an entry in `i18n/<locale>.json` they
//! are shown in that language, and in English without one.

/// The headings of Discord's change logs, each in its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // (Not every release has all of them.)
pub enum Kind {
    New,
    Improved,
    Fixed,
}

pub struct Section {
    pub kind: Kind,
    /// Each change: what it is, and a sentence about it.
    pub changes: &'static [(&'static str, &'static str)],
}

pub struct ReleaseNotes {
    /// The version they are for: with any other one running, nothing shows.
    pub version: &'static str,
    /// The release day: year, month, day.
    pub date: (i32, u32, u32),
    pub sections: &'static [Section],
}

pub const NOTES: ReleaseNotes = ReleaseNotes {
    version: "0.6.31",
    date: (2027, 1, 2),
    sections: &[
        Section {
            kind: Kind::New,
            changes: &[
                ("Discord's checks, everywhere.", "A captcha or a request to verify it's you now shows for every action, as in Discord's own app."),
                ("Quests from start to finish.", "Claim rewards, codes and Orbs in Discord Obsidian. The new plugin QuestHelper plays the videos and claims for you."),
                ("Report to Discord.", "Messages and profiles can be reported from their menus, with Discord's own form."),
                ("Call timers in the channel list.", "Voice channels with people in them show in green how long the call has been going, whether you're in it or not."),
            ],
        },
        Section {
            kind: Kind::Improved,
            changes: &[("Connects like today's browsers.", "That may help against accounts being suspended for no reason, but it isn't proven.")],
        },
        Section {
            kind: Kind::Fixed,
            changes: &[
                ("NVIDIA clips.", "NVIDIA no longer records Discord Obsidian as a game, which could make a clip flicker between it and your game."),
                ("A freeze while typing.", "Backspace and Delete no longer freeze Discord Obsidian when the message has an animated emoji in it."),
                ("Streams that crashed.", "Discord Obsidian no longer closes when your graphics card is busy for a moment."),
                ("Sound of streams.", "Streams you watch no longer stutter, and sharing a program run as administrator has sound or says why not."),
                ("Pictures that stayed blurred.", "They load the way a browser loads them, and from a second server where the first is blocked."),
            ],
        },
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    /// A new version comes with its own notes.
    #[test]
    fn they_are_this_versions() {
        assert_eq!(NOTES.version, env!("CARGO_PKG_VERSION"), "write what's new in this version in release_notes.rs");
        let (year, month, day) = NOTES.date;
        assert!(chrono::NaiveDate::from_ymd_opt(year, month, day).is_some());
    }

    #[test]
    fn each_change_stays_short() {
        let changes = || NOTES.sections.iter().flat_map(|s| s.changes);
        assert!(changes().count() > 0);
        for (what, about) in changes() {
            assert!(!what.is_empty() && what.len() <= 50, "{what}");
            assert!(about.len() <= 120, "{about}");
        }
    }
}
