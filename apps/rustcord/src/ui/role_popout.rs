//! Who has a role: clicking its mention in a message opens the list beside
//! it, as in Discord (web's `rolePopout`): the role's name and how many have
//! it, the members RustCord knows by name, and "+N more" for the others. In
//! RustCord a click on a role in someone's profile opens it too.

use super::{icon, paint_avatar};
use crate::app::RustCord;
use crate::backend::Command;
use crate::i18n::trf;
use crate::style::{icon_font, medium, rgb};
use discord::model::{Id, User};
use eframe::egui::{self, pos2, vec2, Align2, CursorIcon, Frame, Key, Order, Rect, Sense, Stroke, Ui};
use std::sync::atomic::Ordering;

/// Discord's sizes: a list 240 px wide, a 40 px line on top, and the member
/// list's rows (42 px, 1 px above and below).
const W: f32 = 240.0;
const TITLE: f32 = 40.0;
const ROW: f32 = 44.0;
/// Discord asks who has a role again after this long.
const ASK_AGAIN: std::time::Duration = std::time::Duration::from_secs(10);
/// How often the names are put in order again while members keep coming in.
const SORT_EVERY: f64 = 0.5;

/// The open list.
pub struct RolePopout {
    guild: Id,
    /// None: everyone in the server.
    role: Option<Id>,
    /// The mention it was opened from.
    anchor: Rect,
    /// Opened from a profile, which stays open with it.
    pub(super) on_card: bool,
    /// The frame it opened (that click doesn't close it).
    opened: u64,
    /// Who RustCord knows to have it, by name; and when that was last worked
    /// out, from which state of the store.
    people: Vec<(Id, String)>,
    sorted: Option<(u64, f64)>,
}

fn ids_tag(guild: Id, role: Id) -> String {
    format!("role-popout:{guild}:{role}")
}

fn counts_tag(guild: Id) -> String {
    format!("role-popout-counts:{guild}")
}

impl RustCord {
    /// A role's mention was clicked, or @everyone (`role`: None).
    pub(super) fn open_role_popout(&mut self, guild: Id, role: Option<Id>, anchor: Rect) {
        if self.role_popout.as_ref().is_some_and(|p| (p.guild, p.role, p.anchor) == (guild, role, anchor)) {
            self.role_popout = None;
            return;
        }
        if let Some(role) = role {
            let now = std::time::Instant::now();
            let asked = self.role_members_asked.get(&(guild, role)).is_some_and(|at| now.duration_since(*at) < ASK_AGAIN);
            if !asked {
                self.role_members_asked.insert((guild, role), now);
                self.api(&ids_tag(guild, role), reqwest::Method::GET, format!("/guilds/{guild}/roles/{role}/member-ids"), None);
            }
        }
        if !self.api_busy(&counts_tag(guild)) {
            self.api(&counts_tag(guild), reqwest::Method::GET, format!("/guilds/{guild}/roles/member-counts"), None);
        }
        self.role_popout = Some(RolePopout { guild, role, anchor, on_card: false, opened: self.ctx.cumulative_pass_nr(), people: Vec::new(), sorted: None });
    }

    /// Who has it, by name: everyone RustCord knows, and Discord's answer
    /// (whose unknown ones are asked for).
    fn role_people(&mut self, guild: Id, role: Option<Id>) -> Vec<(Id, String)> {
        if let Some(role) = role {
            let ids: Vec<Id> = match self.api_result(&ids_tag(guild, role)) {
                Some(Ok(v)) => v.as_array().into_iter().flatten().filter_map(Id::from_value).collect(),
                _ => Vec::new(),
            };
            let unknown: Vec<Id> = ids.into_iter().filter(|u| !self.store.members.contains_key(&(guild, *u)) && !self.store.members_requested.contains(&(guild, *u))).collect();
            for chunk in unknown.chunks(100) {
                self.store.members_requested.extend(chunk.iter().map(|u| (guild, *u)));
                self.backend.send(Command::RequestMembers { guild, users: chunk.to_vec(), presences: false });
            }
        }
        let has_it = self.store.members.iter().filter(|((g, _), m)| *g == guild && role.is_none_or(|r| m.roles.contains(&r)));
        let mut people: Vec<(Id, String)> = has_it.filter_map(|((_, id), _)| self.store.users.get(id).map(|u| (*id, discord::looks::name(*id).map_or_else(|| self.store.name_in(Some(guild), None, u), str::to_owned)))).collect();
        people.sort_by_cached_key(|(id, name)| (name.to_lowercase(), *id));
        people
    }

    pub fn role_popout_ui(&mut self, ctx: &egui::Context) {
        let Some(mut p) = self.role_popout.take() else { return };
        let (now, frame) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
        let version = self.store.version;
        if p.sorted.is_none_or(|(of, at)| of != version && now - at >= SORT_EVERY) {
            p.people = self.role_people(p.guild, p.role);
            p.sorted = Some((version, now));
        } else if p.sorted.is_some_and(|(of, _)| of != version) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(SORT_EVERY));
        }
        let t = self.theme.clone();
        let Some(name) = p.role.map_or_else(|| Some("@everyone".to_string()), |r| self.store.role_name(Some(p.guild), r)) else { return };
        let count = p.role.and_then(|r| self.api_result(&counts_tag(p.guild))?.as_ref().ok()?.get(r.to_string())?.as_u64());
        let loading = p.people.is_empty() && p.role.is_some_and(|r| self.api_busy(&ids_tag(p.guild, r)));
        let more = count.map_or(0, |n| n.saturating_sub(p.people.len() as u64));

        let (mut open, mut menu) = (None, None);
        let room = ctx.screen_rect().height() - 20.0;
        let area = egui::Area::new(egui::Id::new("role_popout"))
            .order(Order::Foreground)
            .fixed_pos(pos2(p.anchor.right() + 8.0, p.anchor.top()))
            .constrain_to(ctx.screen_rect().shrink(10.0))
            .show(ctx, |ui| {
                // (Over the profile it was opened from.)
                if frame <= p.opened + 1 {
                    ui.ctx().move_to_top(ui.layer_id());
                }
                Frame::none().fill(t.bg_floating).rounding(8.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).shadow(super::popups::popup_shadow()).show(ui, |ui| {
                    ui.set_width(W);
                    ui.set_max_height(room);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.add_space(4.0);
                    super::scroll::vertical().id_salt("role_popout").max_height(room - 12.0).show(ui, |ui| {
                        let line = |ui: &mut Ui, picture: Option<String>, text: String| {
                            let (r, _) = ui.allocate_exact_size(vec2(W, TITLE), Sense::hover());
                            let mut x = r.left() + 16.0;
                            let y = r.top() + 21.0;
                            if let Some(url) = picture {
                                egui::Image::new(url).paint_at(ui, Rect::from_center_size(pos2(x + 8.0, y), vec2(16.0, 16.0)));
                                x += 20.0;
                            }
                            let galley = super::media_viewer::elided(ui, &text, medium(14.0), t.channel_default, r.right() - 8.0 - x);
                            ui.painter().galley(pos2(x, y - galley.size().y / 2.0), galley, t.channel_default);
                        };
                        let picture = p.role.and_then(|r| self.store.role_icon(Some(p.guild), &[r]));
                        line(ui, picture, count.map_or_else(|| name.clone(), |n| format!("{name} — {}", super::popups::group_digits(n))));
                        if loading {
                            super::chat_placeholder::user_rows(ui, p.guild.0, t.text_normal, 32.0, false);
                        }
                        // (Only the rows in view: a server can have many thousands.)
                        let first = ui.cursor().top();
                        let clip = ui.clip_rect();
                        let from = (((clip.top() - first) / ROW).floor().max(0.0) as usize).min(p.people.len());
                        let to = (((clip.bottom() - first) / ROW).ceil().max(0.0) as usize).min(p.people.len());
                        ui.add_space(from as f32 * ROW);
                        for (id, name) in &p.people[from..to] {
                            let Some(user) = self.store.users.get(id) else { continue };
                            let r = self.role_popout_row(ui, p.guild, user, name);
                            if r.clicked() {
                                open = Some((user.clone(), r.rect));
                            } else if r.secondary_clicked() {
                                menu = Some((user.clone(), r.interact_pointer_pos().unwrap_or(r.rect.center())));
                            }
                        }
                        ui.add_space((p.people.len() - to) as f32 * ROW);
                        if more > 0 && !loading {
                            line(ui, None, trf("+{count} more", &[("count", &super::popups::group_digits(more))]));
                        }
                    });
                    ui.add_space(8.0);
                });
            });

        let away = area.response.clicked_elsewhere() && frame > p.opened + 1;
        if !away && !ctx.input(|i| i.key_pressed(Key::Escape)) {
            let guild = p.guild;
            // (One in the list has the card's place from here on.)
            p.on_card &= open.is_none();
            // From the big profile, someone in the list opens as big.
            let full = open.is_some() && self.full_profile.is_some();
            self.role_popout = Some(p).filter(|_| !full);
            match open {
                Some((user, _)) if full => self.open_full_profile(user, Some(guild)),
                Some((user, row)) => self.open_profile(user, Some(guild), pos2(area.response.rect.right() + 8.0, row.top())),
                None => {}
            }
            if let Some((user, at)) = menu {
                self.open_member_menu(guild, user, at);
            }
        }
    }

    /// Someone with the role: the member list's row, without what they do.
    fn role_popout_row(&self, ui: &mut Ui, guild: Id, user: &User, name: &str) -> egui::Response {
        let t = &self.theme;
        let (rect, resp) = ui.allocate_exact_size(vec2(W, ROW), Sense::click());
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        let inner = rect.shrink2(vec2(8.0, 1.0));
        if resp.hovered() {
            ui.painter().rect_filled(inner, 6.0, t.bg_hover);
        }
        if super::pressed_with_mouse(&resp) {
            self.profiles_wanted.borrow_mut().push((user.id, Some(guild), discord::http::ProfilePlace::Card));
        }
        let user = &*self.user_in(user, Some(guild));
        let av = Rect::from_center_size(pos2(inner.left() + 24.0, inner.center().y), vec2(32.0, 32.0));
        paint_avatar(ui, av, Some(super::avatar_uri(user, 64, resp.hovered())), name);
        if let Some(deco) = super::decoration_uri(user, resp.hovered()) {
            egui::Image::new(deco).paint_at(ui, av.expand(av.width() * 0.1));
        }

        let painter = ui.painter_at(inner.with_max_x(inner.right() - 4.0));
        let roles = self.store.members.get(&(guild, user.id)).map_or(&[][..], |m| &m.roles);
        let in_names = super::ROLE_COLORS.load(Ordering::Relaxed) == 0;
        let own = discord::looks::color(user.id).map(rgb);
        let color = own.or_else(|| self.store.role_color(Some(guild), roles).filter(|_| in_names).map(rgb)).unwrap_or(t.interactive_normal);
        let gradient = self.store.role_gradient(Some(guild), roles).filter(|_| in_names && own.is_none()).and_then(|c| super::role_style::RoleGradient::new(c, t.light));
        let owner = self.store.guilds.get(&guild).is_some_and(|g| g.guild.owner_id == Some(user.id));
        let after = super::bot_badge_width(&painter, user).map_or(0.0, |w| w + 4.0) + if owner { 18.0 } else { 0.0 };
        let left = av.right() + 12.0;
        let y = inner.center().y;
        let galley = super::media_viewer::elided(ui, name, super::name_font(user, medium(16.0)), color, (inner.right() - 4.0 - left - after).max(24.0));
        let at = pos2(left, y - galley.size().y / 2.0);
        let mut x = left + galley.size().x;
        match gradient {
            Some(g) => super::role_style::paint(&painter, at, &galley, g, resp.hovered(), resp.hovered()),
            None => painter.galley(at, galley, color),
        }
        if let Some(right) = super::paint_bot_badge(&painter, x + 4.0, y, user, t) {
            x = right;
        }
        if owner {
            painter.text(pos2(x + 11.0, y), Align2::CENTER_CENTER, icon::CROWN, icon_font(14.0), super::group_dm::CROWN);
        }
        resp
    }
}
