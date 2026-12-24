//! Rencord's StaffTag: who gets a crown, and in which colour.

use crate::app::RustCord;
use discord::model::{channel_kind, Id};
use eframe::egui::Color32;
use rencord::plugins::staff_tag::{Staff, ID};

impl RustCord {
    /// `user`'s tag in `guild` (or the group or thread `channel`) and its
    /// colour: their role's, else one per tag. `roles` are theirs, looked up
    /// when empty.
    pub(super) fn staff_tag(&self, guild: Option<Id>, channel: Option<Id>, user: Id, roles: &[Id]) -> Option<(&'static str, Color32)> {
        if self.rencord.enabled(rencord::plugins::force_owner_crown::ID).is_some() {
            let owner = guild.and_then(|gid| self.store.guilds.get(&gid)).and_then(|g| g.guild.owner_id);
            if rencord::plugins::force_owner_crown::is_owner(owner, user) {
                return Some((crate::i18n::tr(Staff::ServerOwner.label()), super::group_dm::CROWN));
            }
        }
        self.rencord.enabled(ID)?;
        let owned = channel.and_then(|id| self.store.channels.get(&id)).filter(|c| c.guild_id == guild && c.owner_id == Some(user));
        if owned.is_some_and(|c| c.kind == channel_kind::GROUP_DM) {
            return Some((crate::i18n::tr(Staff::GroupOwner.label()), super::group_dm::CROWN));
        }
        let gid = guild?;
        let g = &self.store.guilds.get(&gid)?.guild;
        let known = if !roles.is_empty() {
            Some(roles)
        } else if self.store.me_id() == Some(user) {
            self.store.my_roles.get(&gid).map(Vec::as_slice)
        } else {
            self.store.members.get(&(gid, user)).map(|m| m.roles.as_slice())
        };
        let roles = known.unwrap_or_default();
        let staff = if g.owner_id == Some(user) {
            Staff::ServerOwner
        } else if owned.is_some_and(|c| channel_kind::is_thread(c.kind)) {
            Staff::ThreadOwner
        } else {
            // (The role everyone has goes by the server's own ID.)
            let bits = g.roles.iter().filter(|r| r.id == gid || roles.contains(&r.id)).fold(0, |bits, r| bits | r.permission_bits());
            Staff::of_permissions(bits)?
        };
        let color = self.store.role_color(guild, roles).map(crate::style::rgb).unwrap_or(match staff {
            Staff::ServerOwner | Staff::GroupOwner => super::group_dm::CROWN,
            Staff::ThreadOwner => Color32::from_rgb(90, 180, 255),
            Staff::Administrator => Color32::from_rgb(250, 110, 115),
            Staff::Moderator => Color32::from_rgb(70, 206, 160),
        });
        Some((crate::i18n::tr(staff.label()), color))
    }
}
