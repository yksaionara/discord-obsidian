//! Roles given and taken, which show before Discord has said so.
//!
//! A change sends all the roles someone will have, as Discord's web client
//! does. Two on their way at once could undo each other, and one made from an
//! old list what somebody else changed since. So each member's changes go one
//! at a time, made from what Discord last said; and where that is a while ago,
//! RustCord looks them up first (see [`Store::sure_of_roles`]).

use crate::store::{MemberInfo, Store};
use discord::model::Id;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long the gateway may take to tell of a change Discord has answered.
const TOLD_WITHIN: Duration = Duration::from_secs(30);
/// How long what Discord said of someone's roles is good for sending them all
/// back: it tells only of changes to those on screen.
const SURE_FOR: Duration = Duration::from_secs(60);

/// A role given (true) or taken.
pub type Change = (Id, bool);

/// Someone's changes on their way.
#[derive(Default)]
pub struct RoleChanges {
    /// Their roles as Discord last said (None: RustCord doesn't know them).
    real: Option<Vec<Id>>,
    /// The changes Discord hasn't answered, the one asked for now first.
    asked: VecDeque<Change>,
    /// The answer to that one changes nothing more: the gateway told of it
    /// already, or the role is gone.
    told: bool,
    /// The ones it has answered, which the gateway hasn't told of yet.
    done: VecDeque<(Change, Instant)>,
}

/// One role given or taken, and all they'll have then (None: RustCord isn't
/// sure of them).
pub struct NextChange {
    pub role: Id,
    pub add: bool,
    pub roles: Option<Vec<Id>>,
}

fn apply(roles: &mut Vec<Id>, (role, add): Change) {
    roles.retain(|r| *r != role);
    if add {
        roles.push(role);
    }
}

fn shows(roles: &[Id], (role, add): Change) -> bool {
    roles.contains(&role) == add
}

impl RoleChanges {
    fn new(roles: Option<Vec<Id>>) -> Self {
        Self { real: roles, ..Default::default() }
    }

    /// The gateway's word on someone's roles. It tells of the changes in their
    /// order, but may be behind the answers: `roles` are then from before the
    /// first change they don't show.
    fn heard(&mut self, mut roles: Vec<Id>) {
        while self.done.front().is_some_and(|(change, at)| shows(&roles, *change) || at.elapsed() > TOLD_WITHIN) {
            self.done.pop_front();
        }
        self.told |= self.done.is_empty() && self.asked.front().is_some_and(|change| shows(&roles, *change));
        self.done.iter().for_each(|(change, _)| apply(&mut roles, *change));
        self.real = Some(roles);
    }

    /// Discord has made `change`.
    fn made(&mut self, change: Change) {
        if let Some(roles) = self.real.as_mut() {
            apply(roles, change);
        }
        self.done.push_back((change, Instant::now()));
    }

    /// Their roles with the changes on their way.
    fn shown(&self) -> Option<Vec<Id>> {
        let mut roles = self.real.clone()?;
        self.asked.iter().for_each(|change| apply(&mut roles, *change));
        Some(roles)
    }

    fn over(&self) -> bool {
        self.asked.is_empty() && self.done.iter().all(|(_, at)| at.elapsed() > TOLD_WITHIN)
    }
}

impl Store {
    /// Give someone a role or take it, shown at once. Whether it can be asked
    /// for now (else once the ones before it are answered).
    pub fn change_role(&mut self, guild: Id, user: Id, role: Id, add: bool) -> bool {
        let key = (guild, user);
        self.role_changes.retain(|_, changes| !changes.over());
        let roles = self.members.get(&key).map(|m| m.roles.clone());
        let changes = self.role_changes.entry(key).or_insert_with(|| RoleChanges::new(roles));
        changes.asked.push_back((role, add));
        let now = changes.asked.len() == 1;
        self.show_roles(key);
        now
    }

    /// The change to ask for next.
    pub fn next_role_change(&self, guild: Id, user: Id) -> Option<NextChange> {
        let changes = self.role_changes.get(&(guild, user))?;
        let &(role, add) = changes.asked.front()?;
        let sure = self.sure_of_roles(guild, user);
        let roles = changes.real.clone().filter(|_| sure).map(|mut roles| {
            apply(&mut roles, (role, add));
            roles
        });
        Some(NextChange { role, add, roles })
    }

    /// Discord's answer to that one: `made`, or refused and shown no longer.
    pub fn role_change_answered(&mut self, guild: Id, user: Id, change: Change, made: bool) {
        let key = (guild, user);
        // (None: they have left meanwhile.)
        let Some(changes) = self.role_changes.get_mut(&key).filter(|c| c.asked.front() == Some(&change)) else { return };
        changes.asked.pop_front();
        if !std::mem::take(&mut changes.told) && made {
            changes.made(change);
        }
        if made {
            self.member_changed(guild, user);
        }
        self.show_roles(key);
    }

    /// Whether RustCord has someone's roles as they are now.
    pub fn sure_of_roles(&self, guild: Id, user: Id) -> bool {
        self.knows_member(guild, user) && Instant::now().checked_sub(SURE_FOR).is_none_or(|since| self.heard_since(guild, user, since))
    }

    /// Whether the gateway spoke of a member after `asked`, be it nothing new.
    pub fn heard_since(&self, guild: Id, user: Id, asked: Instant) -> bool {
        self.members.get(&(guild, user)).and_then(|m| m.heard).is_some_and(|at| at > asked)
    }

    /// Whether a role is being taken from someone.
    pub fn taking_role(&self, guild: Id, user: Id, role: Id) -> bool {
        self.role_changes.get(&(guild, user)).is_some_and(|changes| changes.asked.contains(&(role, false)))
    }

    fn show_roles(&mut self, key: (Id, Id)) {
        let roles = self.role_changes.get(&key).and_then(RoleChanges::shown);
        if let (Some(m), Some(roles)) = (self.members.get_mut(&key), roles) {
            m.roles = roles;
        }
    }

    /// Keep what the gateway says of a member. (Changes on their way still
    /// show.)
    pub(crate) fn keep_member(&mut self, guild: Id, user: Id, mut info: MemberInfo) {
        let key = (guild, user);
        if let Some(changes) = self.role_changes.get_mut(&key) {
            changes.heard(std::mem::take(&mut info.roles));
            info.roles = changes.shown().unwrap_or_default();
        }
        info.heard = Some(Instant::now());
        self.put_member(key, info);
    }

    /// Keep what the answer to a request says of a member. (One that is newer
    /// than the gateway's word, see [`Self::told_since`], and so than every
    /// change made. But others may have changed something since it was made.)
    pub(crate) fn keep_answered_member(&mut self, guild: Id, user: Id, mut info: MemberInfo) {
        let key = (guild, user);
        if let Some(changes) = self.role_changes.get_mut(&key) {
            changes.real = Some(std::mem::take(&mut info.roles));
            info.roles = changes.shown().unwrap_or_default();
        }
        let known = self.knows_member(guild, user);
        info.heard = self.members.get(&key).filter(|_| known).and_then(|m| m.heard);
        self.put_member(key, info);
    }

    fn put_member(&mut self, key: (Id, Id), mut info: MemberInfo) {
        let now = Some(Instant::now());
        info.changed = self.members.get(&key).and_then(|m| if m.same(&info) { m.changed } else { now });
        self.old_members.remove(&key);
        self.members.insert(key, info);
    }

    /// Someone isn't in a server (any more).
    pub fn member_left(&mut self, guild: Id, user: Id) {
        let key = (guild, user);
        self.members.remove(&key);
        self.old_members.remove(&key);
        self.role_changes.remove(&key);
    }

    /// A new session: the gateway tells of nothing from before it any more.
    pub(crate) fn role_changes_told(&mut self) {
        self.role_changes.values_mut().for_each(|changes| changes.done.clear());
    }

    /// A role of a server is gone, and nobody has it any more.
    pub(crate) fn drop_role(&mut self, guild: Id, role: Id) {
        for m in self.members.iter_mut().filter(|((g, _), m)| *g == guild && m.roles.contains(&role)).map(|(_, m)| m) {
            m.roles.retain(|r| *r != role);
            m.changed = Some(Instant::now());
        }
        for changes in self.role_changes.iter_mut().filter(|((g, _), _)| *g == guild).map(|(_, c)| c) {
            if let Some(roles) = changes.real.as_mut() {
                roles.retain(|r| *r != role);
            }
            changes.done.retain(|((r, _), _)| *r != role);
            // (The one on its way still gets an answer.)
            changes.told |= changes.asked.front().is_some_and(|(r, _)| *r == role);
            let mut first = true;
            changes.asked.retain(|(r, _)| std::mem::take(&mut first) || *r != role);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUILD: Id = Id(1);
    const USER: Id = Id(2);
    const A: Id = Id(10);
    const B: Id = Id(11);
    const C: Id = Id(12);
    const D: Id = Id(13);

    fn store(roles: &[Id]) -> Store {
        let mut s = Store::default();
        says(&mut s, roles);
        s
    }

    fn member(roles: &[Id]) -> MemberInfo {
        MemberInfo { roles: roles.to_vec(), ..Default::default() }
    }

    /// The gateway says these are their roles.
    fn says(s: &mut Store, roles: &[Id]) {
        s.keep_member(GUILD, USER, member(roles));
    }

    fn change(s: &mut Store, role: Id, add: bool) -> bool {
        s.change_role(GUILD, USER, role, add)
    }

    /// Discord's answer to the change on its way.
    fn answers(s: &mut Store, made: bool) {
        let next = s.next_role_change(GUILD, USER).unwrap();
        s.role_change_answered(GUILD, USER, (next.role, next.add), made);
    }

    fn shown(s: &Store) -> &[Id] {
        &s.members[&(GUILD, USER)].roles
    }

    /// The roles that go out with the next request.
    fn next(s: &Store) -> Option<Vec<Id>> {
        s.next_role_change(GUILD, USER)?.roles
    }

    #[test]
    fn quick_changes_go_one_after_the_other() {
        let mut s = store(&[]);
        assert!(change(&mut s, A, true));
        assert!(!change(&mut s, B, true), "it waits for the first");
        assert_eq!(shown(&s), [A, B]);
        assert_eq!(next(&s), Some(vec![A]));
        answers(&mut s, true);
        assert_eq!(next(&s), Some(vec![A, B]));
        answers(&mut s, true);
        assert_eq!(shown(&s), [A, B]);
        assert!(s.next_role_change(GUILD, USER).is_none());
        assert!(change(&mut s, A, false), "nothing is on its way any more");
        assert_eq!(next(&s), Some(vec![B]));
    }

    #[test]
    fn the_gateway_may_be_behind_the_answers() {
        let mut s = store(&[]);
        for role in [A, B, C, D] {
            change(&mut s, role, true);
        }
        answers(&mut s, true);
        answers(&mut s, true);
        // C is on its way as the gateway tells of A, then of B.
        says(&mut s, &[A]);
        assert_eq!(shown(&s), [A, B, C, D]);
        answers(&mut s, true);
        assert_eq!(next(&s), Some(vec![A, B, C, D]));
        says(&mut s, &[A, B]);
        answers(&mut s, true);
        assert_eq!(shown(&s), [A, B, C, D]);
        // All answered: a new change isn't made from an old word either.
        says(&mut s, &[A, B, C]);
        assert_eq!(shown(&s), [A, B, C, D]);
        change(&mut s, A, false);
        assert_eq!(next(&s), Some(vec![B, C, D]));
        says(&mut s, &[A, B, C, D]);
        answers(&mut s, true);
        says(&mut s, &[B, C, D]);
        // Told of them all: from now on it's what the gateway says.
        says(&mut s, &[B]);
        assert_eq!(shown(&s), [B]);
    }

    #[test]
    fn given_and_taken_again() {
        let mut s = store(&[]);
        change(&mut s, A, true);
        change(&mut s, A, false);
        answers(&mut s, true);
        answers(&mut s, true);
        // Somebody's new nickname, then the two changes.
        for told in [&[][..], &[A], &[]] {
            says(&mut s, told);
            assert_eq!(shown(&s), []);
        }
        says(&mut s, &[A]);
        assert_eq!(shown(&s), [A], "somebody else gave it");
    }

    #[test]
    fn what_others_change_meanwhile_stays() {
        let mut s = store(&[A]);
        change(&mut s, B, true);
        change(&mut s, A, false);
        // Somebody else gives them C, and Discord tells RustCord.
        says(&mut s, &[A, C]);
        assert_eq!(shown(&s), [C, B]);
        answers(&mut s, true);
        assert_eq!(next(&s), Some(vec![C, B]));
    }

    #[test]
    fn a_refused_change_leaves_what_discord_said_last() {
        let mut s = store(&[A, B]);
        change(&mut s, A, false);
        assert_eq!(shown(&s), [B]);
        answers(&mut s, false);
        assert_eq!(shown(&s), [A, B]);
        // Refused because somebody else was first: A isn't put back.
        change(&mut s, A, false);
        says(&mut s, &[B]);
        answers(&mut s, false);
        assert_eq!(shown(&s), [B]);
    }

    #[test]
    fn a_late_answer_undoes_nothing_newer() {
        let mut s = store(&[]);
        change(&mut s, A, true);
        says(&mut s, &[A]);
        says(&mut s, &[]);
        answers(&mut s, true);
        assert_eq!(shown(&s), []);
    }

    #[test]
    fn an_answer_older_than_the_gateways_word_isnt_taken() {
        let before = Instant::now();
        let mut s = store(&[A]);
        assert!(!s.told_since(GUILD, USER, before), "nothing changed since");
        says(&mut s, &[A, B]);
        assert!(s.told_since(GUILD, USER, before));
        // RustCord's own change counts too, however the gateway tells of it.
        let before = Instant::now();
        change(&mut s, C, true);
        says(&mut s, &[A, B, C]);
        answers(&mut s, true);
        assert!(s.told_since(GUILD, USER, before));
        // One asked for after that is newer than the gateway, which is behind.
        assert!(!s.told_since(GUILD, USER, Instant::now()));
        change(&mut s, D, true);
        answers(&mut s, true);
        s.keep_answered_member(GUILD, USER, member(&[A, D]));
        assert_eq!(shown(&s), [A, D]);
    }

    #[test]
    fn all_the_roles_go_out_only_where_rustcord_is_sure_of_them() {
        let alone = |s: &Store| s.next_role_change(GUILD, USER).is_some_and(|c| c.roles.is_none());
        // Somebody RustCord hasn't heard of.
        let mut s = Store::default();
        change(&mut s, A, true);
        assert!(alone(&s) && s.members.is_empty());
        // Somebody from before a new session, until Discord speaks of them.
        let mut s = store(&[B]);
        s.load_ready(&serde_json::json!({}));
        change(&mut s, A, true);
        assert!(alone(&s));
        assert_eq!(shown(&s), [B, A]);
        says(&mut s, &[B, C]);
        assert_eq!(next(&s), Some(vec![B, C, A]));
    }

    #[test]
    fn someone_not_heard_of_for_a_while_is_looked_up_first() {
        let mut s = Store::default();
        assert!(!s.sure_of_roles(GUILD, USER));
        let asked = Instant::now();
        says(&mut s, &[A]);
        assert!(s.sure_of_roles(GUILD, USER) && s.heard_since(GUILD, USER, asked));
        let Some(before) = Instant::now().checked_sub(SURE_FOR) else { return };
        s.members.get_mut(&(GUILD, USER)).unwrap().heard = Some(before);
        change(&mut s, B, true);
        assert!(!s.sure_of_roles(GUILD, USER) && next(&s).is_none());
        // Their profile may be from before that, the gateway's answer isn't.
        let asked = Instant::now();
        s.keep_answered_member(GUILD, USER, member(&[A, C]));
        assert!(!s.heard_since(GUILD, USER, asked) && next(&s).is_none());
        says(&mut s, &[A]);
        assert!(s.heard_since(GUILD, USER, asked) && s.sure_of_roles(GUILD, USER));
        assert_eq!(next(&s), Some(vec![A, B]));
        // From before a new session, it doesn't, also once their profile is there.
        s.load_ready(&serde_json::json!({}));
        assert!(!s.sure_of_roles(GUILD, USER));
        s.keep_answered_member(GUILD, USER, member(&[A]));
        assert!(!s.sure_of_roles(GUILD, USER) && next(&s).is_none());
    }

    #[test]
    fn a_deleted_role_is_nobodys() {
        let deleted = |s: &mut Store| s.remove_role(&serde_json::json!({ "guild_id": "1", "role_id": "10" }));
        let mut s = store(&[A, B]);
        change(&mut s, C, true);
        deleted(&mut s);
        assert_eq!(shown(&s), [B, C]);
        assert_eq!(next(&s), Some(vec![B, C]));
        // An answer from before that doesn't bring it back.
        let mut s = store(&[A]);
        let before = Instant::now();
        deleted(&mut s);
        assert!(s.told_since(GUILD, USER, before));
        // While it's being given: it doesn't come back with the answer.
        let mut s = store(&[]);
        for role in [A, B, A] {
            change(&mut s, role, true);
        }
        deleted(&mut s);
        answers(&mut s, true);
        assert_eq!(next(&s), Some(vec![B]));
        answers(&mut s, true);
        assert!(s.next_role_change(GUILD, USER).is_none());
    }

    #[test]
    fn nothing_more_is_asked_about_somebody_who_left() {
        let mut s = store(&[]);
        change(&mut s, A, true);
        change(&mut s, B, true);
        s.member_left(GUILD, USER);
        s.role_change_answered(GUILD, USER, (A, true), true);
        assert!(s.next_role_change(GUILD, USER).is_none());
        assert!(s.members.is_empty());
    }
}
