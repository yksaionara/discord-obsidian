//! Streamer Mode's rules for names, as Discord web applies them (its
//! user-name utilities, web module 427262): while Streamer Mode hides your
//! personal information, a username is cut to its first letter and "…", and
//! an old `name#1234` tag loses its number.
//!
//! Every place RustCord shows a person's name goes through [`name`] (the
//! name in big letters: a display name, or the username when there's none)
//! or [`username`] / [`tag`] (the username line). Searching and matching
//! keep using the real names.

use discord::model::{Message, User};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Streamer Mode is on with "Hide my personal information" (Discord's
/// `StreamerModeStore.hidePersonalInformation`); set by `features::apply_prefs`.
static HIDE_PERSONAL: AtomicBool = AtomicBool::new(false);

pub fn set_hides_personal(on: bool) {
    HIDE_PERSONAL.store(on, Relaxed);
}

/// Is Streamer Mode hiding personal information now?
pub fn hides_personal() -> bool {
    HIDE_PERSONAL.load(Relaxed)
}

/// Whether a tag may show who someone is (Discord's `identifiable` option).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identifiable {
    /// Hidden while Streamer Mode hides personal information.
    Auto,
    Always,
    Never,
}

/// A name cut to its first letter and an ellipsis: "a…".
pub fn conceal(name: &str) -> String {
    let mut out = String::with_capacity(8);
    out.extend(name.chars().next());
    out.push('…');
    out
}

/// Discord's `isNameConcealed`: two characters, the second an ellipsis.
pub fn is_concealed(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some() && chars.next() == Some('…') && chars.next().is_none()
}

/// The same name, case aside (Discord compares `toLocaleLowerCase()`s).
fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || (!a.is_ascii() && a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase)))
}

/// An account with a unique username: discriminator "0". (RustCord's
/// partial users without one count too; an old tagged account has four
/// digits that aren't all zero.)
fn has_unique_username(u: &User) -> bool {
    u.discriminator.as_deref().is_none_or(|d| d.bytes().all(|b| b == b'0'))
}

/// Discord's `getName`: the display name (else the username), cut to "a…"
/// while personal information is hidden when it's only the username of an
/// account with a unique one.
pub fn name(u: &User) -> Cow<'_, str> {
    name_with(u, hides_personal())
}

fn name_with(u: &User, hide: bool) -> Cow<'_, str> {
    let shown = u.display_name();
    if cuts_name_with(u, hide) {
        Cow::Owned(conceal(shown))
    } else {
        Cow::Borrowed(shown)
    }
}

/// Whether [`name`] cuts this person's name: for a caller that keeps the
/// real one and cuts it only where it's drawn.
pub fn cuts_name(u: &User) -> bool {
    cuts_name_with(u, hides_personal())
}

fn cuts_name_with(u: &User, hide: bool) -> bool {
    let shown = u.display_name();
    // (Discord's check is for discriminator "0" exactly: a webhook's "0000" name stays.)
    let unique = u.discriminator.as_deref().is_none_or(|d| d.is_empty() || d == "0");
    hide && !shown.is_empty() && unique && same_name(shown, &u.username)
}

/// A message's author as its header names them: the server nickname it
/// came with, else [`name`] (a nickname is never cut, as in Discord).
pub fn author(m: &Message) -> Cow<'_, str> {
    let own = discord::looks::name(m.author.id);
    match own.or_else(|| m.member.as_ref().and_then(|mem| mem.nick.as_deref())).filter(|n| !n.is_empty()) {
        Some(nick) => Cow::Borrowed(nick),
        None => name(&m.author),
    }
}

/// A username where it's shown alone (under a name, beside it): cut to
/// "a…" while personal information is hidden. An old tagged account's name
/// stays whole, as in Discord (it's its number that goes).
pub fn username(u: &User) -> Cow<'_, str> {
    username_with(u, hides_personal())
}

fn username_with(u: &User, hide: bool) -> Cow<'_, str> {
    if hide && !u.username.is_empty() && has_unique_username(u) {
        Cow::Owned(conceal(&u.username))
    } else {
        Cow::Borrowed(&u.username)
    }
}

/// Discord's `getUserTag` (without the "@"): the username, or `name#1234`
/// for an account that still has a tag. Not identifiable (`Never`, or
/// `Auto` while personal information is hidden), the username is cut to
/// "a…" and a tag loses its number.
pub fn tag(u: &User, how: Identifiable) -> String {
    tag_with(u, how, hides_personal())
}

fn tag_with(u: &User, how: Identifiable, hide: bool) -> String {
    if u.username.is_empty() {
        return "???".into();
    }
    let hidden = match how {
        Identifiable::Always => false,
        Identifiable::Never => true,
        Identifiable::Auto => hide,
    };
    match u.discriminator.as_deref().filter(|_| !has_unique_username(u)) {
        Some(d) if !hidden => format!("{}#{d}", u.username),
        Some(_) => u.username.clone(),
        None if hidden => conceal(&u.username),
        None => u.username.clone(),
    }
}

/// Discord's streaming programs (its RunningGameStore's `streamerTool`
/// applications: OBS, XSplit, Bebo, Streamlabs Desktop, Twitch Studio), by
/// this system's executables, in `crate::games`' form: lowercase, a folder
/// before the name where Discord gives one; on macOS the app bundle.
pub const STREAMER_TOOLS: &[&str] = if cfg!(windows) {
    &["obs/obs.exe", "obs32.exe", "obs64.exe", "xsplit.gamecaster.exe", "xsplit.core.exe", "gamecaster.exe", "bebo.exe", "streamlabs obs.exe", "streamlabs desktop.exe", "twitchstudio.exe"]
} else if cfg!(target_os = "macos") {
    &["obs.app", "streamlabs desktop.app", "twitch studio.app"]
} else {
    &["obs"]
};

#[cfg(test)]
mod tests {
    use super::*;

    fn user(username: &str, global: Option<&str>, discriminator: &str) -> User {
        User { username: username.into(), global_name: global.map(String::from), discriminator: Some(discriminator.into()), ..Default::default() }
    }

    #[test]
    fn a_username_is_cut_to_its_first_letter() {
        assert_eq!(conceal("someusername"), "s…");
        assert_eq!(conceal("éclair"), "é…");
        assert!(is_concealed("s…"));
        assert!(is_concealed("😀…"));
        assert!(!is_concealed("so…"));
        assert!(!is_concealed("…"));
        assert!(!is_concealed("s."));
    }

    #[test]
    fn a_name_is_hidden_only_when_it_is_the_username() {
        let plain = user("someusername", None, "0");
        assert_eq!(name_with(&plain, true), "s…");
        assert_eq!(name_with(&plain, false), "someusername");
        // A display name that is the username in other letters is hidden too.
        assert_eq!(name_with(&user("someusername", Some("SomeUsername"), "0"), true), "S…");
        // Any other display name shows as it is.
        assert_eq!(name_with(&user("someusername", Some("Sam"), "0"), true), "Sam");
        // An old tagged account and a webhook ("0000") keep their names.
        assert_eq!(name_with(&user("Oldie", None, "1234"), true), "Oldie");
        assert_eq!(name_with(&user("Hook", None, "0000"), true), "Hook");
        // (`cuts_name` says the same without making the cut name.)
        assert!(cuts_name_with(&plain, true));
        assert!(!cuts_name_with(&plain, false));
        assert!(!cuts_name_with(&user("someusername", Some("Sam"), "0"), true));
    }

    #[test]
    fn a_tag_loses_what_identifies_it() {
        let plain = user("someusername", Some("Sam"), "0");
        let old = user("Oldie", None, "1234");
        assert_eq!(tag_with(&plain, Identifiable::Auto, false), "someusername");
        assert_eq!(tag_with(&plain, Identifiable::Auto, true), "s…");
        assert_eq!(tag_with(&plain, Identifiable::Always, true), "someusername");
        assert_eq!(tag_with(&plain, Identifiable::Never, false), "s…");
        assert_eq!(tag_with(&old, Identifiable::Auto, false), "Oldie#1234");
        assert_eq!(tag_with(&old, Identifiable::Auto, true), "Oldie");
        assert_eq!(tag_with(&user("Hook", None, "0000"), Identifiable::Never, false), "H…");
        assert_eq!(tag_with(&User::default(), Identifiable::Auto, true), "???");
    }

    #[test]
    fn a_username_alone_is_cut_like_the_tag() {
        assert_eq!(username_with(&user("someusername", Some("Sam"), "0"), true), "s…");
        assert_eq!(username_with(&user("someusername", Some("Sam"), "0"), false), "someusername");
        assert_eq!(username_with(&user("Oldie", None, "1234"), true), "Oldie");
        // (A user RustCord knows only in part, without a discriminator.)
        let partial = User { username: "partial".into(), ..Default::default() };
        assert_eq!(username_with(&partial, true), "p…");
        assert_eq!(name_with(&partial, true), "p…");
    }

    #[test]
    fn names_compare_without_case() {
        assert!(same_name("Someone", "someone"));
        assert!(same_name("ÉCLAIR", "éclair"));
        assert!(!same_name("someone", "someone2"));
    }
}
