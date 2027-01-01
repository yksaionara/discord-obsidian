//! Home → Quests, as Discord web's: the page with its tiles, the window a
//! quest's video plays in and the one its reward is claimed in. (What Discord
//! is asked is in `discord::commerce`, the rules of watching in
//! `quest_video.rs`.)
//!
//! A quest to play or stream a game only counts with Discord's desktop app,
//! which finds the running game and vouches for it. RustCord shows those
//! quests, how far they are, and claims what they give.

use super::activity_invite::lines;
use super::button::{icon_button, Button, Look, Size};
use super::store::{button_at, hgradient_rrect, loading_or_error, orbs_chip, page_header, paint_orb, parse_time, NITRO_PINK};
use super::{guild_pages, select, SMOOTH};
use crate::app::RustCord;
use crate::backend::Command;
use crate::features::StorePage;
use crate::i18n::{tr, trf};
use crate::quest_video::QuestVideo;
use crate::style::{bold_font, icon, icon_font, medium, overlay, Theme};
use crate::video_player::VideoPlayer;
use discord::commerce::{quest_asset, reward, Quest, QuestClaim, QuestList, QuestTask, QuestUserStatus};
use discord::model::Id;
use eframe::egui::{
    self, pos2, vec2, Align2, CentralPanel, Color32, CursorIcon, FontId, Frame, Galley, Key, Margin, Order, Pos2, Rect, RichText, Rounding, Sense, Stroke, Ui,
};
use rencord::plugins::quest_helper;
use reqwest::Method;
use serde_json::Value;
use std::collections::hash_map::{Entry, HashMap};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

/// The requests made here, by the names their answers come back under. (The
/// ones about one quest have its ID after them, see [`RustCord::ask_about`].)
const ENROLL: &str = "quest:enroll";
const CLAIM: &str = "quest:claim";
const CODE: &str = "quest:code";
const PROGRESS: &str = "quest:progress";
const ORBS: &str = "quest:orbs";
const WEAR: &str = "quest:wear";

const GREEN: Color32 = Color32::from_rgb(0x23, 0xa5, 0x5a);

/// What the page keeps, beside the quests themselves.
#[derive(Default)]
pub struct QuestPage {
    claimed_tab: bool,
    sort: Sort,
    filters: [bool; FILTERS.len()],
    filters_open: Option<Popup<()>>,
    /// A tile's right-click menu.
    menu: Option<Popup<Id>>,
    claim: Option<ClaimWindow>,
    /// What Discord was asked about which quest, and hasn't answered yet.
    waiting: Vec<(&'static str, Id)>,
    /// Quests whose watch time is on its way to Discord, and the second it is
    /// told next. One after the other: its answers come in that order then.
    telling: HashMap<Id, Option<f64>>,
    /// Rewards the QuestHelper plugin asked for: each one once.
    asked: HashSet<Id>,
    /// "Watch All" (QuestHelper): the videos to play after this one.
    queue: VecDeque<Id>,
}

/// Something open at a place, since a frame.
struct Popup<T> {
    at: Pos2,
    opened: u64,
    of: T,
}

/// The window a reward is claimed (or looked at again) in.
struct ClaimWindow {
    quest: Id,
    got: Got,
    /// How a code is redeemed shows in its place.
    help: bool,
}

enum Got {
    /// Discord was asked.
    Waiting,
    /// It's yours, with its code if it is one.
    Yours { code: Option<String> },
    Failed,
}

/// Web's orders of the tiles.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Sort {
    #[default]
    Suggested,
    Recent,
    Expiring,
    Started,
}

const SORTS: [(Sort, &str); 4] = [(Sort::Suggested, "Suggested"), (Sort::Recent, "Most Recent"), (Sort::Expiring, "Expiring Soon"), (Sort::Started, "Started")];

/// Web's filters: the group each is in, its name and what it lets through.
type Filter = (&'static str, &'static str, fn(&Quest) -> bool);

const FILTERS: [Filter; 5] = [
    ("Reward", "Orbs", |q| gives(q, &[reward::ORBS])),
    ("Reward", "Avatar Decoration", |q| gives(q, &[reward::COLLECTIBLE])),
    ("Reward", "In-Game Rewards", |q| gives(q, &[reward::IN_GAME, reward::CODE])),
    ("Quest Type", "Play", |q| !q.is_video()),
    ("Quest Type", "Watch", Quest::is_video),
];

fn gives(q: &Quest, kinds: &[u8]) -> bool {
    q.reward().is_some_and(|r| kinds.contains(&r.kind))
}

/// Of each group with a filter on, one lets it through.
fn passes(q: &Quest, on: &[bool; FILTERS.len()]) -> bool {
    ["Reward", "Quest Type"].iter().all(|group| {
        let mut of_group = FILTERS.iter().zip(on).filter(|((g, ..), on)| g == group && **on).peekable();
        of_group.peek().is_none() || of_group.any(|((.., lets), _)| lets(q))
    })
}

/// Whether a finished quest's reward can still be claimed: it can for a while
/// after the quest's end.
fn claimable(q: &Quest, now: chrono::DateTime<chrono::Utc>) -> bool {
    let until = q.config.rewards_config.rewards_expire_at.as_deref().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    q.completed() && !q.claimed() && until.is_none_or(|t| t > now)
}

/// The tab's quests, filtered and in order. All: what can still be done or
/// claimed. Claimed: the rest that was yours.
fn shown<'a>(list: &'a QuestList, claimed: bool, sort: Sort, filters: &[bool; FILTERS.len()], now: chrono::DateTime<chrono::Utc>) -> Vec<&'a Quest> {
    let mut quests: Vec<&Quest> = list
        .quests
        .iter()
        .filter(|q| match (claimed, q.claimed()) {
            (true, mine) => mine,
            (false, true) => false,
            (false, false) if q.completed() => claimable(q, now),
            (false, false) => !q.over(now) && !chrono::DateTime::parse_from_rfc3339(&q.config.starts_at).is_ok_and(|t| t > now),
        })
        .filter(|q| passes(q, filters))
        .collect();
    let enrolled_at = |q: &Quest| q.user_status.as_ref().and_then(|s| s.enrolled_at.clone());
    // (Discord's times are all written alike, so they compare as text.)
    quests.sort_by(|a, b| {
        a.over(now).cmp(&b.over(now)).then_with(|| {
            let (ends_a, ends_b) = (&a.config.expires_at, &b.config.expires_at);
            match sort {
                Sort::Suggested if a.over(now) => b.enrolled().cmp(&a.enrolled()).then(ends_b.cmp(ends_a)),
                Sort::Suggested => b.enrolled().cmp(&a.enrolled()).then(ends_a.cmp(ends_b)),
                Sort::Recent => b.config.starts_at.cmp(&a.config.starts_at),
                Sort::Expiring => ends_a.cmp(ends_b),
                Sort::Started => enrolled_at(b).cmp(&enrolled_at(a)).then(ends_b.cmp(ends_a)),
            }
        })
    });
    quests
}

enum Act {
    Open(String),
    Accept(Id),
    Watch(Id),
    WatchAll,
    Claim(Id),
    CopyLink(Id),
    Tab(bool),
    Menu(Id, Pos2),
    Filters(Pos2),
    Retry,
    Shop,
}

// ---- What Discord is asked, and says ----------------------------------------------

impl RustCord {
    fn quest(&self, id: Id) -> Option<&Quest> {
        self.quests.as_ref()?.as_ref().ok()?.quests.iter().find(|q| q.id == id)
    }

    /// Your part in a quest, as Discord says it is now (its answer, or an
    /// update from another of your devices).
    pub fn quest_status(&mut self, status: QuestUserStatus) {
        let Some(Ok(list)) = &mut self.quests else { return };
        let Some(q) = list.quests.iter_mut().find(|q| q.id == status.quest_id) else { return };
        // (Written before what is known by now: nothing done is taken back.)
        if (q.completed() && status.completed_at.is_none()) || (q.claimed() && status.claimed_at.is_none()) {
            return;
        }
        let finished = !q.completed() && status.completed_at.is_some();
        let name = q.config.messages.quest_name.clone();
        q.user_status = Some(status);
        if finished {
            self.toast_success(format!("{} {}", trf("{questName} Quest", &[("questName", &name)]), tr("Quest completed!")));
            self.claim_finished_quests();
        }
    }

    /// Ask Discord something about a quest, unless that is on its way already.
    fn ask_about(&mut self, what: &'static str, id: Id, method: Method, path: String, body: Option<Value>) {
        if !self.quest_page.waiting.contains(&(what, id)) {
            self.quest_page.waiting.push((what, id));
            self.api(&format!("{what}:{id}"), method, path, body);
        }
    }

    fn accept_quest(&mut self, id: Id) {
        let Some(q) = self.quest(id) else { return };
        let body = Quest::enroll_body(q.traffic_metadata_sealed.as_deref());
        self.ask_about(ENROLL, id, Method::POST, format!("/quests/{id}/enroll"), Some(body));
    }

    fn ask_for_reward(&mut self, id: Id) {
        let Some(q) = self.quest(id) else { return };
        let body = q.claim_body();
        self.ask_about(CLAIM, id, Method::POST, format!("/quests/{id}/claim-reward"), Some(body));
    }

    /// The QuestHelper plugin claims finished quests by itself, one at a time.
    /// (One that Discord refuses ends it until the next quest is finished or
    /// the list is loaded again: the others may be refused as well.)
    pub fn claim_finished_quests(&mut self) {
        let wanted = self.rencord.enabled(quest_helper::ID).is_some_and(|p| p.settings.bool(quest_helper::CLAIM));
        if !wanted || self.quest_page.waiting.iter().any(|(what, _)| *what == CLAIM) || self.quest_page.claim.is_some() {
            return;
        }
        let Some(Ok(list)) = &self.quests else { return };
        let now = chrono::Utc::now();
        let next = list.quests.iter().find(|q| claimable(q, now) && !self.quest_page.asked.contains(&q.id)).map(|q| q.id);
        if let Some(id) = next {
            self.quest_page.asked.insert(id);
            self.ask_for_reward(id);
        }
    }

    /// Discord's answers to all of that.
    fn quest_answers(&mut self) {
        let mut came = Vec::new();
        let mut waiting = std::mem::take(&mut self.quest_page.waiting);
        waiting.retain(|&(what, id)| match self.api_take(&format!("{what}:{id}")) {
            Some(answer) => {
                came.push((what, id, answer));
                false
            }
            None => true,
        });
        self.quest_page.waiting = waiting;
        for (what, id, answer) in came {
            match (what, answer) {
                (CLAIM, answer) => self.reward_came(id, answer.map(|v| QuestClaim::read(&v))),
                (CODE, answer) => {
                    if let Some(w) = self.quest_page.claim.as_mut().filter(|w| w.quest == id) {
                        w.got = match answer.ok().and_then(|v| v["code"].as_str().map(String::from)) {
                            Some(code) => Got::Yours { code: Some(code) },
                            None => Got::Failed,
                        };
                    }
                }
                (_, Ok(status)) => {
                    if let Ok(status) = serde_json::from_value(status) {
                        self.quest_status(status);
                    }
                }
                (_, Err(e)) => {
                    // (Its video doesn't count then: it goes.)
                    if self.quest_video.as_ref().is_some_and(|v| !v.plain && v.quest == id) {
                        self.close_quest_video();
                    }
                    self.toast(trf("Couldn't accept the quest: {e}", &[("e", &e)]), true);
                }
            }
        }
        let telling: Vec<Id> = self.quest_page.telling.keys().copied().collect();
        for id in telling {
            let Some(answer) = self.api_take(&format!("{PROGRESS}:{id}")) else { continue };
            let next = self.quest_page.telling.remove(&id).flatten();
            match answer.map(serde_json::from_value) {
                Ok(Ok(status)) => self.quest_status(status),
                Ok(Err(_)) => {}
                Err(e) => self.toast(trf("Discord didn't count that watch time: {e}", &[("e", &e)]), true),
            }
            if let Some(second) = next.filter(|_| self.quest(id).is_some_and(|q| !q.completed())) {
                self.tell_watched(id, second);
            }
        }
        if let Some(Ok(v)) = self.api_take(ORBS) {
            self.orbs = v["balance"].as_u64().or(self.orbs);
        }
        if let Some(Err(e)) = self.api_take(WEAR) {
            self.toast(e, true);
        }
    }

    /// What claiming a quest's reward gave.
    fn reward_came(&mut self, id: Id, answer: Result<Option<QuestClaim>, String>) {
        let nitro = self.has_nitro();
        let window = self.quest_page.claim.as_mut().filter(|w| w.quest == id);
        let claim = match answer {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                log::warn!("quests: Discord gave nothing for {id}");
                match window {
                    Some(w) => w.got = Got::Failed,
                    None => self.toast(tr("Reward Error"), true),
                }
                return;
            }
            Err(e) => {
                match window {
                    Some(w) => w.got = Got::Failed,
                    None => self.toast(e, true),
                }
                return;
            }
        };
        let quiet = window.map(|w| w.got = Got::Yours { code: claim.code.clone() }).is_none();
        let Some(q) = self.quests.as_mut().and_then(|l| l.as_mut().ok()).and_then(|l| l.quests.iter_mut().find(|q| q.id == id)) else { return };
        let status = q.user_status.get_or_insert_with(Default::default);
        status.claimed_at = claim.claimed_at.or_else(|| Some(chrono::Utc::now().to_rfc3339()));
        let (orbs, name) = (gives(q, &[reward::ORBS]), reward_name(q, nitro));
        if orbs {
            self.api(ORBS, Method::GET, "/users/@me/virtual-currency/balance", None);
        }
        if quiet {
            self.toast_success(trf("Claimed: {reward}", &[("reward", &name)]));
            self.claim_finished_quests();
        }
    }

    // ---- The video window ---------------------------------------------------------

    /// Play a quest's video, accepting the quest first if that's to do.
    fn watch_quest(&mut self, id: Id) {
        let Some(q) = self.quest(id) else { return };
        let Some((task, url)) = q.video() else { return };
        // (There's no video player in RustCord on Macs yet.)
        if !VideoPlayer::PLAYS {
            let link = q.link();
            self.ctx.open_url(egui::OpenUrl::new_tab(link));
            return;
        }
        let size = task.assets.as_ref().and_then(|a| a.video_low_res.as_ref().or(a.video.as_ref())).map_or((1280, 720), |v| (v.width, v.height));
        let (enrolled, done) = (q.enrolled(), q.progress_seconds());
        // It goes on where it was left, and from the start once it's through.
        let from = if !q.completed() && done + 2.0 < task.target { done } else { 0.0 };
        let video = QuestVideo::new(id, q.config.messages.quest_name.clone(), url, size, from);
        if !enrolled {
            self.accept_quest(id);
        }
        self.play_quest_video(video);
    }

    /// Open the window with a quest's video, or any clip's, playing.
    pub fn play_quest_video(&mut self, video: QuestVideo) {
        if let Some(embed) = &mut self.embed_view {
            embed.stop();
        }
        self.video_channel = self.current_channel;
        self.video_player = Some(VideoPlayer::start_at(&self.ctx, video.url.clone(), self.prefs.media_muted, self.prefs.media_volume, video.furthest));
        self.quest_video = Some(video);
    }

    /// The video window goes. Discord hears how far the video was watched.
    fn close_quest_video(&mut self) {
        let Some(v) = self.quest_video.take() else { return };
        self.video_player = None;
        self.quest_page.queue.clear();
        let counts = !v.plain && v.furthest > 0.0 && self.quest(v.quest).is_some_and(|q| q.enrolled() && !q.completed());
        if counts {
            self.tell_watched(v.quest, v.furthest);
        }
    }

    fn tell_watched(&mut self, quest: Id, second: f64) {
        match self.quest_page.telling.entry(quest) {
            // (The furthest: a video that starts again by then has still ended.)
            Entry::Occupied(mut next) => {
                let furthest = next.get().map_or(second, |next| next.max(second));
                next.insert(Some(furthest));
            }
            Entry::Vacant(first) => {
                first.insert(None);
                self.api(&format!("{PROGRESS}:{quest}"), Method::POST, format!("/quests/{quest}/video-progress"), Some(serde_json::json!({ "timestamp": second })));
            }
        }
    }

    /// Whether the open quest's video may go anywhere: it was watched through.
    pub fn quest_video_free(&self) -> bool {
        self.quest_video.as_ref().and_then(|v| self.quest(v.quest)).is_some_and(Quest::completed)
    }

    /// The video window: the clip in RustCord's player, and under it what it
    /// gives and how far it is, whose it is, and the two buttons.
    pub fn quest_video_ui(&mut self, ctx: &egui::Context) {
        self.quest_answers();
        self.quest_claim_ui(ctx);
        let dev = self.dev_quest_video();
        let Some(url) = self.quest_video.as_ref().map(|v| v.url.clone()) else { return };
        let Some(player) = self.video_player.as_mut().filter(|p| p.url == url) else {
            // (Another channel was opened with the keyboard: the player went with it.)
            return self.close_quest_video();
        };
        // It waits while RustCord isn't in front, as on the web.
        let front = ctx.input(|i| i.focused) || dev;
        if let Some(v) = self.quest_video.as_mut().filter(|v| !v.plain) {
            if !front && player.state().playing {
                v.waiting = true;
                player.toggle();
            } else if front && std::mem::take(&mut v.waiting) && !player.state().playing {
                player.toggle();
            }
        }
        let (st, finished, full) = (player.state(), player.finished(), player.fullscreen);
        if st.playing {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        let Some((id, plain, title)) = self.quest_video.as_ref().map(|v| (v.quest, v.plain, v.title.clone())) else { return };
        let quest = self.quest(id).cloned();
        let counts = !dev && quest.as_ref().is_some_and(|q| q.enrolled() && !q.completed());
        if let (true, Some(v)) = (counts, self.quest_video.as_mut()) {
            let told = if finished {
                v.finished(st.duration.unwrap_or(st.position))
            } else if st.playing && !st.loading {
                v.playing(st.position, rand::random())
            } else {
                None
            };
            if let Some(second) = told {
                self.tell_watched(id, second);
            }
        }
        // "Watch All" goes on by itself once this one is through.
        let done = quest.as_ref().is_some_and(Quest::completed);
        if done && finished {
            if let Some(next) = self.quest_page.queue.pop_front() {
                let rest = std::mem::take(&mut self.quest_page.queue);
                self.watch_quest(next);
                self.quest_page.queue = rest;
                return;
            }
        }

        let t = self.theme.clone();
        let screen = ctx.screen_rect();
        let mut close = !full && ctx.input(|i| i.key_pressed(Key::Escape));
        crate::style::backdrop(ctx, "quest_video_bg", Order::Foreground, 217);
        let (vw, vh) = self.quest_video.as_ref().map_or((1280, 720), |v| v.size);
        let foot_h = if plain { 56.0 } else { 80.0 };
        let video = video_size(screen.size(), vw as f32 / vh.max(1) as f32, foot_h);
        let w = video.x.max(MIN_W.min(screen.width() - 32.0));
        let more = self.quest_page.queue.len();
        let nitro = self.has_nitro();
        let (mut actions, mut act) = (Vec::new(), None);
        let area = egui::Area::new(egui::Id::new("quest_video")).order(Order::Foreground).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            Frame::none().fill(t.bg_secondary).rounding(16.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.set_width(w);
                let (at, _) = ui.allocate_exact_size(vec2(w, video.y), Sense::hover());
                ui.painter().rect_filled(at, Rounding { nw: 16.0, ne: 16.0, sw: 0.0, se: 0.0 }, Color32::BLACK);
                let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_center_size(at.center(), video)));
                self.video_box(&mut inner, &url, None, video, 0.0, &mut actions);
                close |= close_on_picture(ui, pos2(at.right() - 28.0, at.top() + 28.0), if plain { "Close" } else { "Close (progress so far is kept)" });

                let (foot, _) = ui.allocate_exact_size(vec2(w, foot_h), Sense::hover());
                match &quest {
                    Some(q) => act = video_foot(ui, &t, foot, q, st.position, more, nitro),
                    None => {
                        ui.painter().with_clip_rect(foot).text(pos2(foot.left() + 16.0, foot.center().y), Align2::LEFT_CENTER, &title, medium(16.0), t.header_primary);
                    }
                }
            });
        });
        // Clicking off the window closes it (the progress so far is kept).
        close |= !full && super::pressed_outside(ctx, area.response.rect);
        for a in actions {
            self.apply_action(a);
        }
        if act.is_some() || close {
            self.close_quest_video();
        }
        self.quest_act(act);
    }

    /// Dev aid: RUSTCORD_DEV_VIEW=quest-video plays the first video quest
    /// without telling Discord anything.
    fn dev_quest_video(&mut self) -> bool {
        if crate::diagnostics::dev_var("RUSTCORD_DEV_VIEW").as_deref() != Ok("quest-video") {
            return false;
        }
        static STARTED: std::sync::Once = std::sync::Once::new();
        if let (false, Some(Ok(list))) = (STARTED.is_completed(), &self.quests) {
            let pick = list.quests.iter().find_map(|q| q.video().map(|(_, url)| QuestVideo::new(q.id, q.config.messages.quest_name.clone(), url, (1280, 720), 0.0)));
            if let Some(video) = pick {
                STARTED.call_once(|| self.play_quest_video(video));
            }
        }
        true
    }

    // ---- The claim window ---------------------------------------------------------

    /// The window that claims a finished quest's reward as it opens, or shows
    /// what one gave before.
    fn open_claim(&mut self, id: Id) {
        let Some(q) = self.quest(id) else { return };
        let got = match (q.claimed(), gives(q, &[reward::CODE])) {
            (true, false) => Got::Yours { code: None },
            (true, true) => {
                self.ask_about(CODE, id, Method::GET, format!("/quests/{id}/reward-code"), None);
                Got::Waiting
            }
            (false, _) => {
                self.ask_for_reward(id);
                Got::Waiting
            }
        };
        self.quest_page.claim = Some(ClaimWindow { quest: id, got, help: false });
    }

    fn quest_claim_ui(&mut self, ctx: &egui::Context) {
        let Some(w) = &self.quest_page.claim else { return };
        let (id, help) = (w.quest, w.help);
        let (waiting, failed, code) = match &w.got {
            Got::Waiting => (true, false, None),
            Got::Yours { code } => (false, false, code.clone()),
            Got::Failed => (false, true, None),
        };
        let Some(q) = self.quest(id).cloned() else {
            self.quest_page.claim = None;
            return;
        };
        let t = self.theme.clone();
        if failed {
            let text = tr("You've completed this Quest, but something went wrong with pulling up your reward. Refresh your Discord client before trying to claim again.");
            let answer = super::button::Alert::new("quest_claim_failed", tr("Reward Error"), Button::primary("Close")).alone().subtitle(text).show(ctx, &t, |_| {});
            if answer.cancel || answer.confirm {
                self.quest_page.claim = None;
            }
            return;
        }

        let kind = q.reward().map_or(0, |r| r.kind);
        let nitro = self.has_nitro();
        let name = reward_name(&q, nitro);
        let sku = q.reward().and_then(|r| r.sku_id);
        let me = self.store.me.clone().unwrap_or_default();
        let wearing = sku.is_some() && me.avatar_decoration_data.as_ref().and_then(|d| d.sku_id) == sku;
        let hidden = self.prefs.streaming_hides(|p| p.streamer_hide_personal);
        let busy = self.api_busy(WEAR);
        let screen = ctx.screen_rect();
        let size = vec2(754.0_f32.min(screen.width() - 32.0), 524.0_f32.min(screen.height() - 32.0));
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape)) && !super::checks::in_front(ctx);
        let (mut act, mut go_help, mut wear) = (None, None, false);
        close |= guild_pages::modal_frame(ctx, &t, "quest_claim", size.x, |ui| {
            let (card, _) = ui.allocate_exact_size(size, Sense::hover());
            let left = card.with_max_x(card.left() + 300.0);
            glow(ui.painter(), &t, left);
            let inside = left.shrink(24.0);
            let head = format!("{}  |  {name}", tr("Reward"));
            let head = one_line(ui, &head, medium(12.0), t.text_muted, inside.width());
            ui.painter().galley(pos2(inside.center().x - head.size().x / 2.0, inside.top()), head, t.text_muted);
            let mut low = Below { rect: inside, y: inside.bottom() };
            if waiting {
                super::interactions::loading_dots(ui, low.row(32.0).center(), t.interactive_normal);
            } else if help {
                if Button::secondary("Go Back").size(Size::Sm).show_at(ui, &t, low.row(32.0), egui::Id::new("quest_claim_back")).clicked() {
                    go_help = Some(false);
                }
                low.y -= 16.0;
                code_field(ui, &t, low.row(48.0), code.as_deref(), hidden);
                low.text(ui, tr("Your Reward Code"), medium(14.0), t.header_primary, 8.0);
                low.y -= 16.0;
                let mut top = inside.top() + 40.0;
                let title = wrapped(ui, tr("Code Claim Instructions"), bold_font(20.0), t.header_primary, inside.width());
                let title_h = title.size().y;
                ui.painter().galley(pos2(inside.center().x, top), title, t.header_primary);
                top += title_h + 8.0;
                let room = Rect::from_min_max(pos2(inside.left(), top), pos2(inside.right(), low.y));
                let mut text = ui.new_child(egui::UiBuilder::new().max_rect(room));
                crate::ui::scroll::vertical().id_salt("quest_claim_help").max_height(room.height()).show(&mut text, |ui| {
                    let plain = super::standing::format(FontId::proportional(14.0), t.header_secondary, 18.0);
                    let said = q.code_instructions().unwrap_or_default().replace("**", "");
                    let links = links_in(&said);
                    super::standing::marked_row(ui, "quest_help", &said, inside.width(), plain.clone(), plain, t.text_link, &links);
                });
            } else {
                match kind {
                    reward::CODE => {
                        if let Some(link) = q.redeem_link(code.as_deref()) {
                            if Button::primary("Redeem").size(Size::Sm).show_at(ui, &t, low.row(32.0), egui::Id::new("quest_claim_redeem")).clicked() {
                                act = Some(Act::Open(link));
                            }
                            low.y -= 12.0;
                        }
                        code_field(ui, &t, low.row(48.0), code.as_deref(), hidden);
                        low.y -= 16.0;
                        if q.code_instructions().is_some() {
                            let said = tr("Congratulations! Be sure to follow the [claim instructions] to get your reward.");
                            if low.linked(ui, &t, said, "quest_claim_help_link") {
                                go_help = Some(true);
                            }
                        } else {
                            low.text(ui, tr("Congratulations!"), FontId::proportional(14.0), t.header_secondary, 0.0);
                        }
                        low.text(ui, tr("Your Reward Code!"), bold_font(20.0), t.header_primary, 8.0);
                    }
                    reward::ORBS => {
                        if Button::secondary("Explore the Shop").size(Size::Sm).show_at(ui, &t, low.row(32.0), egui::Id::new("quest_claim_shop")).clicked() {
                            act = Some(Act::Shop);
                        }
                        low.y -= 16.0;
                        if let Some(balance) = self.orbs {
                            let said = trf("Your Orbs balance is now {orbsBalance}. Great work, let's get spending.", &[("orbsBalance", &balance)]);
                            low.text(ui, &said, FontId::proportional(14.0), t.header_secondary, 0.0);
                        }
                        low.text(ui, &name, bold_font(20.0), t.header_primary, 8.0);
                    }
                    reward::COLLECTIBLE => {
                        let label = if wearing { "Decoration Applied" } else { "Use Now" };
                        let b = Button::secondary(label).size(Size::Sm).enabled(!wearing && sku.is_some()).loading(busy);
                        wear = b.show_at(ui, &t, low.row(32.0), egui::Id::new("quest_claim_wear")).clicked();
                        low.y -= 16.0;
                        let until = q.reward().and_then(|r| r.expires_at.as_deref()).and_then(parse_time);
                        let said = match until {
                            Some(at) => trf("{name} is yours to show off until {date}.", &[("name", &name), ("date", &crate::dates::format(&at, crate::dates::Format::DayMonth))]),
                            None => trf("{decorationName} is now yours FOR-EV-ERRRR! You can use it anytime on your profile page.", &[("decorationName", &name)]),
                        };
                        low.text(ui, &said, FontId::proportional(14.0), t.header_secondary, 0.0);
                        low.text(ui, tr("Congratulations!"), bold_font(20.0), t.header_primary, 8.0);
                    }
                    _ => {
                        let _ = Button::secondary("Claimed").size(Size::Sm).enabled(false).show_at(ui, &t, low.row(32.0), egui::Id::new("quest_claim_done"));
                        low.y -= 16.0;
                        if kind == reward::IN_GAME {
                            let said = trf("{rewardName} is all yours. Check it out in-game!", &[("rewardName", &name)]);
                            low.text(ui, &said, FontId::proportional(14.0), t.header_secondary, 0.0);
                        } else {
                            low.text(ui, &name, FontId::proportional(14.0), t.header_secondary, 0.0);
                        }
                        low.text(ui, tr("Congratulations!"), bold_font(20.0), t.header_primary, 8.0);
                    }
                }
            }
            if !help {
                // The reward, in what is left between the two.
                let room = Rect::from_min_max(pos2(inside.left(), inside.top() + 32.0), pos2(inside.right(), low.y - 16.0));
                let side = room.height().min(152.0);
                claim_art(ui, &q, &me, Rect::from_center_size(room.center(), vec2(side, side)), kind);
            }
            if let Some(a) = claim_partner(ui, &t, card.with_min_x(left.right()), &q) {
                act = Some(a);
            }
            close |= close_on_picture(ui, pos2(card.right() - 28.0, card.top() + 28.0), "Close");
        });
        if let (Some(on), Some(w)) = (go_help, &mut self.quest_page.claim) {
            w.help = on;
        }
        if let (true, Some(sku)) = (wear, sku) {
            self.api(WEAR, Method::PATCH, "/users/@me", Some(serde_json::json!({ "avatar_decoration_sku_id": sku.to_string() })));
        }
        if close || matches!(act, Some(Act::Shop)) {
            self.quest_page.claim = None;
            self.claim_finished_quests();
        }
        self.quest_act(act);
    }

    // ---- The page -----------------------------------------------------------------

    fn quest_act(&mut self, act: Option<Act>) {
        let opened = self.ctx.cumulative_pass_nr();
        match act {
            None => {}
            Some(Act::Open(url)) => self.ctx.open_url(egui::OpenUrl::new_tab(url)),
            Some(Act::Accept(id)) => self.accept_quest(id),
            Some(Act::Watch(id)) => self.watch_quest(id),
            Some(Act::WatchAll) => {
                let now = chrono::Utc::now();
                let Some(Ok(list)) = &self.quests else { return };
                let mut queue: VecDeque<Id> = shown(list, false, self.quest_page.sort, &self.quest_page.filters, now).into_iter().filter(|q| to_watch(q)).map(|q| q.id).collect();
                if let Some(first) = queue.pop_front() {
                    self.watch_quest(first);
                    self.quest_page.queue = queue;
                }
            }
            Some(Act::Claim(id)) => self.open_claim(id),
            Some(Act::CopyLink(id)) => self.copy_quest_link(id),
            Some(Act::Tab(claimed)) => self.quest_page.claimed_tab = claimed,
            Some(Act::Menu(of, at)) => self.quest_page.menu = Some(Popup { at, opened, of }),
            Some(Act::Filters(at)) => self.quest_page.filters_open = Some(Popup { at, opened, of: () }),
            Some(Act::Retry) => {
                self.quests = None;
                self.backend.send(Command::FetchQuests);
            }
            Some(Act::Shop) => self.open_store_page(StorePage::Shop),
        }
    }

    pub fn quests_ui(&mut self, ui: &mut Ui) {
        let t = self.theme.clone();
        let mut act = None;
        let claimed_tab = self.quest_page.claimed_tab;
        page_header(ui, &t, "quests_header", icon::QUESTS, "Quests", |ui| {
            ui.add_space(16.0);
            for (label, on) in [("All Quests", false), ("Claimed Quests", true)] {
                let selected = claimed_tab == on;
                let g = ui.painter().layout_no_wrap(tr(label).into(), FontId::proportional(16.0), Color32::PLACEHOLDER);
                let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 8.0, 48.0), Sense::click());
                let fg = if selected || resp.hovered() { t.header_primary } else { t.interactive_normal };
                ui.painter().galley(pos2(r.left() + 4.0, r.center().y - g.size().y / 2.0), g, fg);
                if selected {
                    ui.painter().rect_filled(Rect::from_min_max(pos2(r.left(), r.bottom() - 2.0), r.right_bottom()), 1.0, t.header_primary);
                }
                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    act = Some(Act::Tab(on));
                }
                ui.add_space(12.0);
            }
            orbs_chip(ui, &t, self.orbs);
        });

        // Discord's column: at most 1300 px wide, centred, 20 px padding.
        let side = ((ui.available_width() - 1300.0) / 2.0).max(0.0) + 20.0;
        let (mut sort, filters) = (self.quest_page.sort, self.quest_page.filters);
        let helper = self.rencord.enabled(quest_helper::ID).is_some();
        CentralPanel::default().frame(Frame::none().fill(t.bg_primary).inner_margin(Margin::symmetric(side, 0.0))).show_inside(ui, |ui| {
            if loading_or_error(ui, &t, &self.quests, "Quests") {
                if matches!(self.quests, Some(Err(_))) && Button::secondary("Try again").size(Size::Sm).show(ui, &t).clicked() {
                    act = Some(Act::Retry);
                }
                return;
            }
            let Some(Ok(list)) = &self.quests else { return };
            let now = chrono::Utc::now();
            let quests = shown(list, claimed_tab, sort, &filters, now);
            crate::ui::scroll::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(24.0);
                if let Some((title, text)) = notice(list, now) {
                    notice_card(ui, &t, title, &text);
                    ui.add_space(24.0);
                }
                if !claimed_tab {
                    if orbs_banner(ui) {
                        act = Some(Act::Shop);
                    }
                    ui.add_space(28.0);
                }
                let title = if claimed_tab { trf("Claimed Quests – {count}", &[("count", &quests.len())]) } else { tr("Available Quests").to_string() };
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
                let mut tools = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::right_to_left(egui::Align::Center)));
                tools.spacing_mut().item_spacing.x = 8.0;
                let on = filters.iter().filter(|f| **f).count();
                let label = if on > 0 { format!("{} ({on})", tr("Filter")) } else { tr("Filter").to_string() };
                let b = Button::secondary(&label).size(Size::Sm).show(&mut tools, &t);
                if b.clicked() {
                    act = Some(Act::Filters(b.rect.right_bottom()));
                }
                let picked = SORTS.iter().find(|(s, _)| *s == sort).map_or("", |(_, name)| name);
                select::Select::from_id_salt("quest_sort").width(180.0).field_height(32.0).selected_text(RichText::new(tr(picked)).size(14.0)).show_ui(&mut tools, |ui| {
                    for (s, name) in SORTS {
                        select::option_value(ui, &mut sort, s, tr(name));
                    }
                });
                let left = quests.iter().filter(|q| to_watch(q)).count();
                if helper && VideoPlayer::PLAYS && !claimed_tab && left > 0 {
                    let label = trf("Watch All ({count})", &[("count", &left)]);
                    let b = Button::primary(&label).size(Size::Sm).show(&mut tools, &t);
                    if b.on_hover_text(tr("Plays these quests' videos one after the other")).clicked() {
                        act = Some(Act::WatchAll);
                    }
                }
                let room = row.with_max_x(tools.min_rect().left() - 16.0);
                ui.painter().with_clip_rect(room.intersect(ui.clip_rect())).text(row.left_center(), Align2::LEFT_CENTER, title, bold_font(20.0), t.header_primary);
                ui.add_space(16.0);
                if quests.is_empty() {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| {
                        let msg = if claimed_tab { "Quests you claim will show up here." } else { "No quests right now. Check back soon!" };
                        ui.label(RichText::new(tr(msg)).size(15.0).color(t.text_muted));
                    });
                    return;
                }
                // Discord's grid: as many 336 px (or wider) tiles as fit, 24 px apart.
                let gap = 24.0;
                let w = ui.available_width();
                let cols = quest_cols(w);
                let tile_w = ((w - gap * (cols as f32 - 1.0)) / cols as f32).floor();
                let nitro = self.has_nitro();
                for row in quests.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for q in row {
                            if let Some(a) = quest_tile(ui, &t, q, tile_w, nitro) {
                                act = Some(a);
                            }
                        }
                    });
                    ui.add_space(gap);
                }
                ui.add_space(16.0);
            });
        });
        self.quest_page.sort = sort;
        self.quest_popups_ui(&ui.ctx().clone());
        self.quest_act(act);
    }

    /// The filters, and a tile's menu.
    fn quest_popups_ui(&mut self, ctx: &egui::Context) {
        let t = self.theme.clone();
        let page = &mut self.quest_page;
        let gone = |area: &egui::Response, opened: u64| ctx.cumulative_pass_nr() > opened + 1 && area.clicked_elsewhere() || ctx.input(|i| i.key_pressed(Key::Escape));
        if let Some(open) = &page.filters_open {
            let area = egui::Area::new(egui::Id::new("quest_filters")).order(Order::Foreground).pivot(Align2::RIGHT_TOP).fixed_pos(open.at + vec2(0.0, 8.0)).constrain(true).show(ctx, |ui| {
                super::ctx_menu_frame(&t).show(ui, |ui| {
                    ui.set_width(200.0);
                    let mut group = "";
                    for ((of, name, _), on) in FILTERS.iter().zip(&mut page.filters) {
                        if *of != group {
                            ui.add_space(if group.is_empty() { 4.0 } else { 12.0 });
                            ui.label(RichText::new(tr(of)).font(medium(12.0)).color(t.text_muted));
                            ui.add_space(4.0);
                            group = of;
                        }
                        super::compose_tools::checkbox(ui, &t, on, name);
                    }
                    ui.add_space(4.0);
                });
            });
            if gone(&area.response, open.opened) {
                page.filters_open = None;
            }
        }
        if let Some(menu) = &page.menu {
            let (id, at, opened) = (menu.of, menu.at, menu.opened);
            let mut copy = false;
            let area = egui::Area::new(egui::Id::new("quest_menu")).order(Order::Foreground).fixed_pos(at).constrain(true).show(ctx, |ui| {
                super::ctx_menu_frame(&t).show(ui, |ui| {
                    ui.set_width(188.0);
                    copy = super::ctx_row(ui, &t, Some(icon::LINK), "Copy Quest Link", None, false, true).clicked();
                });
            });
            if copy || gone(&area.response, opened) {
                page.menu = None;
            }
            if copy {
                self.copy_quest_link(id);
            }
        }
    }

    fn copy_quest_link(&mut self, id: Id) {
        let Some(link) = self.quest(id).map(Quest::link) else { return };
        self.ctx.copy_text(link);
        self.toast_success(tr("Link Copied!"));
    }
}

/// A video quest that is still to do.
fn to_watch(q: &Quest) -> bool {
    q.video().is_some() && !q.completed()
}

/// "200 Orbs", "A 15m 2XP Token": what it gives.
fn reward_name(q: &Quest, nitro: bool) -> String {
    let claimed = q.user_status.as_ref().and_then(|s| s.orb_quantity_claimed);
    match (q.orbs(nitro), q.reward()) {
        (Some(n), _) => trf("{n} Orbs", &[("n", &claimed.unwrap_or(n))]),
        (None, Some(r)) => r.messages.name.clone(),
        (None, None) => String::new(),
    }
}

/// What Discord keeps an account from doing here, if anything: a title and a
/// line under it.
fn notice(list: &QuestList, now: chrono::DateTime<chrono::Utc>) -> Option<(&'static str, String)> {
    let left = |time: &Option<String>| {
        let until = chrono::DateTime::parse_from_rfc3339(time.as_deref()?).ok()?;
        (until > now).then_some(until)
    };
    if let Some(until) = left(&list.suspended_until) {
        let date = crate::dates::format(&until.with_timezone(&chrono::Local), crate::dates::Format::DayMonth);
        return Some((tr("Quests access suspended"), trf("Discord has suspended your access to Quests until {date}.", &[("date", &date)])));
    }
    let until = left(&list.blocked_until)?;
    let wait = crate::play_time::short((until.to_utc() - now).num_seconds().max(60) as u64);
    Some((tr("You've done a lot of Quests today!"), trf("Come back in {countdownString} to do more!", &[("countdownString", &wait)])))
}

fn notice_card(ui: &mut Ui, t: &Theme, title: &str, text: &str) {
    Frame::none().fill(t.accent_alpha(26)).stroke(Stroke::new(1.0_f32, t.accent)).rounding(8.0).inner_margin(Margin::same(16.0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(title).font(bold_font(16.0)).color(t.header_primary));
        ui.label(RichText::new(text).size(14.0).color(t.text_normal));
    });
}

// ---- The page's parts --------------------------------------------------------------

/// The "Introducing Discord Orbs" banner at the top; true: to the Shop.
fn orbs_banner(ui: &mut Ui) -> bool {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 190.0), Sense::hover());
    hgradient_rrect(ui.painter(), rect, 12.0, Color32::from_rgb(0x0b, 0x0c, 0x1e), Color32::from_rgb(0x2a, 0x1f, 0x6e));
    // A few orbs floating on the right.
    for (dx, dy, r) in [(0.78, 0.45, 46.0), (0.92, 0.25, 22.0), (0.64, 0.25, 14.0)] {
        paint_orb(ui, pos2(rect.left() + rect.width() * dx, rect.top() + rect.height() * dy), r);
    }
    let x = rect.left() + 28.0;
    ui.painter().text(pos2(x, rect.top() + 48.0), Align2::LEFT_CENTER, tr("INTRODUCING"), bold_font(30.0), Color32::WHITE);
    ui.painter().text(pos2(x, rect.top() + 84.0), Align2::LEFT_CENTER, "DISCORD ORBS", bold_font(30.0), Color32::WHITE);
    ui.painter().text(pos2(x, rect.top() + 116.0), Align2::LEFT_CENTER, tr("Reward Your Play. Earn through Quests. Spend in the Shop."), FontId::proportional(14.0), crate::style::rgba(255, 255, 255, 220));
    let label = ui.painter().layout_no_wrap(tr("Explore Orbs Shop").into(), bold_font(14.0), Color32::WHITE).size().x;
    let br = Rect::from_min_size(pos2(x, rect.top() + 136.0), vec2((label + 32.0).max(150.0), 36.0));
    button_at(ui, br, egui::Id::new("orbs_shop"), "Explore Orbs Shop", Color32::WHITE, Color32::from_gray(225), Color32::from_rgb(0x1e, 0x1f, 0x22)).clicked()
}

/// `rect` from clear at `from` (0 to 1 of its height) to `color` at `to`.
fn fade(p: &egui::Painter, rect: Rect, r: f32, from: f32, to: f32, color: Color32) {
    super::gradient::rounded_rect(p, rect, r, 180.0, &[(from, color.gamma_multiply(0.0)), (to, color)]);
}

/// The reward's picture over `rect`: an Orb, a still or a moving picture
/// (`moving`: it plays), else the game's own.
fn paint_reward(ui: &Ui, q: &Quest, rect: Rect, rounding: f32, moving: bool) {
    let Some(r) = q.reward() else { return };
    if r.kind == reward::ORBS {
        return paint_orb(ui, rect.center(), rect.width() * 0.325);
    }
    let there = |path: &Option<String>| path.as_deref().filter(|p| !p.is_empty() && *p != "PLACEHOLDER").map(quest_asset);
    let (video, still) = match there(&r.asset) {
        Some(a) if a.ends_with(".mp4") => (Some(a), None),
        a => (None, a),
    };
    let frame = video.and_then(|v| crate::video::current_frame(ui.ctx(), &v, moving));
    if let Some(src) = frame.or(still).or_else(|| there(&q.config.assets.game_tile_dark)) {
        egui::Image::new(src).texture_options(SMOOTH).rounding(rounding).paint_at(ui, rect);
    }
}

/// One quest tile: its picture, what to do, the reward and the buttons.
fn quest_tile(ui: &mut Ui, t: &Theme, q: &Quest, w: f32, nitro: bool) -> Option<Act> {
    let mut act = None;
    // Discord's card: 316 px tall, corners of 10.
    let h = 316.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    if let Some(at) = resp.interact_pointer_pos().filter(|_| resp.secondary_clicked()) {
        act = Some(Act::Menu(q.id, at));
    }
    ui.painter().rect(rect, 10.0, t.bg_secondary, Stroke::new(1.0_f32, overlay(0.12)));
    // Hero.
    let hero = Rect::from_min_size(rect.min, vec2(w, 140.0));
    let top_round = Rounding { nw: 10.0, ne: 10.0, sw: 0.0, se: 0.0 };
    if let Some(url) = q.hero_url() {
        super::paint_cover(ui, hero, &url, top_round);
    } else {
        ui.painter().rect_filled(hero, top_round, t.bg_tertiary);
    }
    // Darken the bottom for the logo and text.
    fade(ui.painter(), hero.with_min_y(hero.top() + 50.0), 0.0, 0.0, 1.0, Color32::from_black_alpha(200));
    if let Some(logo) = q.logo_url() {
        let lr = Rect::from_min_size(pos2(hero.left() + 14.0, hero.bottom() - 70.0), vec2(w * 0.4, 44.0));
        egui::Image::new(logo).maintain_aspect_ratio(true).fit_to_exact_size(lr.size()).paint_at(ui, lr);
    }
    let small = FontId::proportional(12.0);
    let ink = crate::style::rgba(255, 255, 255, 204);
    let publisher = &q.config.messages.game_publisher;
    if !publisher.is_empty() {
        // Discord's "Promoted by ✓ publisher": its green verified mark between.
        let at = pos2(hero.left() + 12.0, hero.bottom() - 14.0);
        let lead = ui.painter().text(at, Align2::LEFT_CENTER, tr("Promoted by"), FontId::proportional(14.0), ink);
        let check = pos2(lead.right() + 11.0, at.y);
        ui.painter().circle_filled(check, 8.0, GREEN);
        ui.painter().text(check, Align2::CENTER_CENTER, icon::CHECK, icon_font(9.0), Color32::WHITE);
        let room = Rect::from_min_max(pos2(check.x + 11.0, hero.top()), pos2(hero.center().x + w * 0.2, hero.bottom()));
        ui.painter().with_clip_rect(room.intersect(ui.clip_rect())).text(pos2(room.left(), at.y), Align2::LEFT_CENTER, publisher, medium(14.0), ink);
    }
    if let Some(end) = parse_time(&q.config.expires_at) {
        let left = end - chrono::Local::now();
        let date = crate::dates::format(&end, crate::dates::Format::DayMonth);
        let text = match left.num_hours() {
            hours if left.num_seconds() < 0 || hours >= 48 => trf("Ends {date}", &[("date", &date)]),
            hours => trf("Ends in {hours}h", &[("hours", &hours.max(1))]),
        };
        ui.painter().text(pos2(hero.right() - 12.0, hero.bottom() - 14.0), Align2::RIGHT_CENTER, text, FontId::proportional(14.0), ink);
    }

    // Body: the reward's picture, and beside it the quest, what it gives and how
    // (closer together with the progress of an accepted quest under them).
    let by = rect.bottom() - 12.0 - 40.0;
    let started = q.enrolled() && !q.claimed();
    let (y, side, end) = if started { (hero.bottom() + 8.0, 72.0, by - 38.0) } else { (hero.bottom() + 18.0, 80.0, by - 8.0) };
    let x = rect.left() + 16.0;
    let thumb = Rect::from_min_size(pos2(x, y), vec2(side, side));
    ui.painter().rect_filled(thumb, 8.0, t.bg_tertiary);
    paint_reward(ui, q, thumb, 8.0, resp.contains_pointer());
    let tx = thumb.right() + 12.0;
    let text_w = rect.right() - 16.0 - tx;
    let clip = |ui: &Ui, r: Rect| ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    let name = trf("{name} QUEST", &[("name", &q.config.messages.quest_name.trim().to_uppercase())]);
    clip(ui, Rect::from_min_size(pos2(tx, y), vec2(text_w, 18.0))).text(pos2(tx, y + 8.0), Align2::LEFT_CENTER, name, bold_font(12.0), t.accent_text());
    let y = y + 18.0;
    let title = lines(ui, trf("Claim {reward}", &[("reward", &reward_name(q, nitro))]), bold_font(16.0), t.header_primary, text_w, 2);
    let (title_w, title_h) = (title.size().x, title.size().y);
    ui.painter().galley(pos2(tx, y), title, t.header_primary);
    // Orbs: Nitro members get the boosted amount (Discord's "x1.2").
    if let (Some(boosted), Some(base)) = (q.orbs(nitro), q.orbs(false).filter(|b| *b > 0)) {
        if boosted != base {
            let g = ui.painter().layout_no_wrap(format!("x{:.1}", boosted as f64 / base as f64), bold_font(11.0), NITRO_PINK);
            let cr = Rect::from_min_size(pos2(tx + title_w + 6.0, y + 2.0), g.size() + vec2(10.0, 4.0));
            if cr.right() < rect.right() - 16.0 {
                ui.painter().rect_filled(cr, 4.0, NITRO_PINK.gamma_multiply(0.18));
                ui.painter().galley(cr.min + vec2(5.0, 2.0), g, NITRO_PINK);
            }
        }
    }
    let given = match q.reward() {
        Some(r) if r.kind != reward::ORBS || r.orb_quantity.is_none() => r.messages.name_with_article.clone(),
        _ => reward_name(q, nitro),
    };
    let y = y + title_h + 4.0;
    let font = FontId::proportional(13.0);
    let rows = if end - y < 2.0 * ui.fonts(|f| f.row_height(&font)) { 1 } else { 2 };
    ui.painter().galley(pos2(tx, y), lines(ui, quest_text(q, &given), font, t.text_muted, text_w, rows), t.text_muted);

    // Progress (accepted quests).
    if started {
        let frac = if q.completed() { 1.0 } else { q.progress() };
        let track = Rect::from_min_max(pos2(x, by - 20.0), pos2(rect.right() - 16.0, by - 14.0));
        ui.painter().rect_filled(track, 3.0, overlay(0.2));
        ui.painter().rect_filled(track.with_max_x(track.left() + track.width() * frac), 3.0, t.accent);
        let label = if q.completed() { tr("Quest completed!").to_string() } else { trf("{percent}% complete", &[("percent", &(frac * 100.0).floor())]) };
        ui.painter().text(pos2(x, by - 30.0), Align2::LEFT_CENTER, label, bold_font(12.0), t.header_primary);
    }
    if q.mobile_only() && !q.enrolled() {
        ui.painter().text(pos2(rect.right() - 16.0, by - 14.0), Align2::RIGHT_CENTER, tr("Complete on mobile"), small, t.text_muted);
    }

    // Buttons.
    let half = (w - 24.0 - 8.0) / 2.0;
    let left = Rect::from_min_size(pos2(rect.left() + 12.0, by), vec2(half, 40.0));
    let (cta_label, cta_link) = call_to_action(q);
    if Button::secondary(&cta_label).show_at(ui, t, left, egui::Id::new(("quest_cta", q.id.0))).on_hover_text(tr("Opens in your browser")).clicked() {
        act = Some(Act::Open(cta_link));
    }
    let (label, look, tip) = main_button(q);
    let b = Button::new(look, label).show_at(ui, t, left.translate(vec2(half + 8.0, 0.0)), egui::Id::new(("quest_main", q.id.0)));
    let b = if tip.is_empty() { b } else { b.on_hover_text(tr(tip)) };
    if b.clicked() {
        act = match label {
            "Accept Quest" => Some(Act::Accept(q.id)),
            "Watch Video" => Some(Act::Watch(q.id)),
            "Claim Reward" | "See Code" | "View Reward" => Some(Act::Claim(q.id)),
            "Explore the Shop" => Some(Act::Shop),
            _ => None,
        };
    }
    act
}

/// A tile's main button now: its label, its look and its tooltip.
fn main_button(q: &Quest) -> (&'static str, Look, &'static str) {
    if q.claimed() {
        let label = match q.reward().map(|r| r.kind) {
            Some(reward::ORBS) => "Explore the Shop",
            Some(reward::CODE) => "See Code",
            _ => "View Reward",
        };
        return (label, Look::Secondary, "");
    }
    match (q.completed(), q.video().is_some(), q.enrolled()) {
        (true, ..) => ("Claim Reward", Look::Primary, ""),
        // Video quests play right here (accepting them first if needed).
        (_, true, false) => ("Watch Video", Look::Primary, "Accepts the quest and plays the video here"),
        (_, true, true) => ("Watch Video", Look::Primary, ""),
        (_, _, true) => ("Quest Accepted", Look::Secondary, "Progress counts while you play with Discord's desktop app running"),
        _ => ("Accept Quest", Look::Primary, ""),
    }
}

/// The advertiser's own button: its label and where it leads.
fn call_to_action(q: &Quest) -> (String, String) {
    let cta = q.config.cta_config.as_ref();
    let label = cta.and_then(|c| c.button_label.clone()).unwrap_or_else(|| if q.is_video() { "Learn More" } else { "Play Now" }.into());
    let link = cta.and_then(|c| c.link.clone()).or_else(|| q.config.application.link.clone()).unwrap_or_else(|| q.link());
    (label, link)
}

/// "Play Call of Duty for 15 minutes and win A 15m 2XP Token."
fn quest_text(q: &Quest, reward: &str) -> String {
    let game = &q.config.messages.game_title;
    let minutes = |t: &QuestTask| (t.target / 60.0).ceil().max(1.0);
    match q.task() {
        Some(t) if t.kind.starts_with("WATCH_VIDEO") => trf("Watch the video to win {reward}!", &[("reward", &reward)]),
        Some(t) if t.kind.starts_with("PLAY") => trf("Play {game} for {minutes} minutes and win {reward}.", &[("game", game), ("minutes", &minutes(t)), ("reward", &reward)]),
        Some(t) if t.kind.starts_with("STREAM") => trf("Stream {game} to a friend for {minutes} minutes and win {reward}.", &[("game", game), ("minutes", &minutes(t)), ("reward", &reward)]),
        _ => trf("Complete the quest in {game} and win {reward}.", &[("game", game), ("reward", &reward)]),
    }
}

/// Quest tiles per row: Discord's `repeat(auto-fill, minmax(336px, 1fr))`
/// with 24 px gaps.
fn quest_cols(w: f32) -> usize {
    (((w + 24.0) / (336.0 + 24.0)).floor() as usize).max(1)
}

// ---- The windows' parts -------------------------------------------------------------

/// The video window's least width.
const MIN_W: f32 = 500.0;

/// The video's size in its window: as big as web's (110 px of the window left
/// free beside it, 230 above and below with its foot).
fn video_size(screen: egui::Vec2, ratio: f32, foot: f32) -> egui::Vec2 {
    let ratio = if ratio.is_finite() && ratio > 0.0 { ratio } else { 16.0 / 9.0 };
    let h = (screen.y - 230.0 - foot).max(180.0).min(((screen.x - 110.0).clamp(240.0, 1900.0) / ratio).max(1.0));
    vec2((h * ratio).round(), h.round())
}

/// The video window's foot, as web's: the reward in a circle that fills as
/// the video plays, whose quest it is, and Claim Reward beside the
/// advertiser's button.
fn video_foot(ui: &mut Ui, t: &Theme, foot: Rect, q: &Quest, watched: f64, more: usize, nitro: bool) -> Option<Act> {
    let mut act = None;
    let circle = Rect::from_center_size(pos2(foot.left() + 16.0 + 24.0, foot.center().y), vec2(48.0, 48.0));
    let target = q.task().map_or(0.0, |t| t.target).max(1.0);
    let done = if q.completed() { 1.0 } else { (watched.max(q.progress_seconds()) / target).min(0.99) as f32 };
    let claimable = q.completed() && !q.claimed();
    let r = ui.interact(circle, egui::Id::new("quest_video_reward"), if claimable { Sense::click() } else { Sense::hover() });
    paint_reward(ui, q, circle.shrink(7.0), 17.0, false);
    if r.hovered() {
        ui.painter().circle_filled(circle.center(), 17.0, Color32::from_black_alpha(178));
        ui.painter().text(circle.center(), Align2::CENTER_CENTER, format!("{}%", (done * 100.0).floor()), medium(12.0), Color32::WHITE);
    }
    ring(ui.painter(), circle.center(), 22.0, done, overlay(0.2), if q.completed() { GREEN } else { t.accent });
    let name = reward_name(q, nitro);
    let tip = if claimable { trf("Claim reward: {rewardName}", &[("rewardName", &name)]) } else { trf("Reward: {rewardName}", &[("rewardName", &name)]) };
    let r = r.on_hover_text(tip);
    if claimable && r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        act = Some(Act::Claim(q.id));
    }

    // The two buttons, from the right.
    let (cta_label, cta_link) = call_to_action(q);
    let cta = Button::primary(&cta_label);
    let mut at = foot.right() - 16.0;
    let mut place = |b: &Button| {
        let w = b.measure(ui).min(200.0);
        at -= w;
        let r = Rect::from_min_size(pos2(at, foot.center().y - 20.0), vec2(w, 40.0));
        at -= 8.0;
        r
    };
    let cta_at = place(&cta);
    let (label, ..) = if claimable || q.claimed() { main_button(q) } else { ("Claim Reward", Look::Secondary, "") };
    let claim = Button::secondary(label).enabled(q.completed());
    let claim_at = place(&claim);
    let room = at - 8.0;
    if cta.show_at(ui, t, cta_at, egui::Id::new("quest_video_cta")).on_hover_text(tr("Opens in your browser")).clicked() {
        act = Some(Act::Open(cta_link.clone()));
    }
    let b = claim.show_at(ui, t, claim_at, egui::Id::new("quest_video_claim"));
    let b = if q.completed() { b } else { b.on_hover_text(tr("Complete the video to unlock and claim!")) };
    if b.clicked() {
        act = Some(if label == "Explore the Shop" { Act::Shop } else { Act::Claim(q.id) });
    }

    // Between them: the quest's name over its advertiser's, both one link.
    let x = circle.right() + 16.0;
    if room - x > 40.0 {
        let title = trf("{questName} Quest", &[("questName", &q.config.messages.quest_name)]);
        let title = one_line(ui, &title, medium(14.0), t.header_primary, room - x);
        let below = if more > 0 { trf("{count} more after this one", &[("count", &more)]) } else { q.config.messages.game_publisher.clone() };
        let below = one_line(ui, &below, medium(12.0), t.header_secondary, room - x);
        let top = foot.center().y - (title.size().y + 2.0 + below.size().y) / 2.0;
        let title_h = title.size().y;
        ui.painter().galley(pos2(x, top), title, t.header_primary);
        ui.painter().galley(pos2(x, top + title_h + 2.0), below, t.header_secondary);
    }
    act
}

/// Discord's progress circle: `done` (0 to 1) of a ring, clockwise from the top.
fn ring(p: &egui::Painter, centre: Pos2, r: f32, done: f32, track: Color32, fill: Color32) {
    p.circle_stroke(centre, r, Stroke::new(4.0_f32, track));
    let turn = done.clamp(0.0, 1.0) * std::f32::consts::TAU;
    if turn <= 0.0 {
        return;
    }
    let steps = ((turn * r / 2.0).ceil() as usize).max(2);
    let points = (0..=steps)
        .map(|i| {
            let a = turn * i as f32 / steps as f32;
            centre + r * vec2(a.sin(), -a.cos())
        })
        .collect();
    p.add(egui::Shape::line(points, Stroke::new(4.0_f32, fill)));
}

/// A round ✕ over a picture.
fn close_on_picture(ui: &mut Ui, at: Pos2, name: &str) -> bool {
    let r = Rect::from_center_size(at, vec2(32.0, 32.0));
    let resp = ui.interact(r, ui.id().with("close_on_picture"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    super::a11y(&resp, egui::WidgetType::Button, tr(name));
    ui.painter().circle_filled(at, 16.0, Color32::from_black_alpha(if resp.hovered() { 204 } else { 153 }));
    ui.painter().text(at, Align2::CENTER_CENTER, icon::CLOSE, icon_font(12.0), Color32::WHITE);
    resp.on_hover_text(tr(name)).clicked()
}

/// `text` on one line, cut with "…" where it's wider than `width`.
fn one_line(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping { max_width: width.max(1.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    ui.fonts(|f| f.layout_job(job))
}

/// `text` in centred lines at most `width` wide.
fn wrapped(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width);
    job.halign = egui::Align::Center;
    ui.fonts(|f| f.layout_job(job))
}

/// Fills a column from its foot up.
struct Below {
    rect: Rect,
    y: f32,
}

impl Below {
    /// The next `h` points.
    fn row(&mut self, h: f32) -> Rect {
        self.y -= h;
        Rect::from_min_size(pos2(self.rect.left(), self.y), vec2(self.rect.width(), h))
    }

    /// `text`, centred, `gap` above what is under it.
    fn text(&mut self, ui: &Ui, text: &str, font: FontId, color: Color32, gap: f32) {
        let g = wrapped(ui, text, font, color, self.rect.width());
        self.y -= gap;
        let r = self.row(g.size().y);
        ui.painter().galley(r.center_top(), g, color);
    }

    /// `text` with one `[link]` in it; true when clicked.
    fn linked(&mut self, ui: &mut Ui, t: &Theme, text: &str, id: &str) -> bool {
        let (before, rest) = text.split_once('[').unwrap_or((text, ""));
        let (link, after) = rest.split_once(']').unwrap_or((rest, ""));
        let mut job = egui::text::LayoutJob { halign: egui::Align::Center, ..Default::default() };
        job.wrap.max_width = self.rect.width();
        for (part, color) in [(before, t.header_secondary), (link, t.text_link), (after, t.header_secondary)] {
            job.append(part, 0.0, egui::TextFormat { font_id: FontId::proportional(14.0), color, ..Default::default() });
        }
        let g = ui.fonts(|f| f.layout_job(job));
        let r = self.row(g.size().y);
        let resp = ui.interact(r, egui::Id::new(id), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        super::a11y(&resp, egui::WidgetType::Link, link);
        ui.painter().galley(r.center_top(), g, t.header_secondary);
        resp.clicked()
    }
}

/// The links in Markdown `text`, by their addresses.
fn links_in(text: &str) -> Vec<(&str, &str)> {
    text.match_indices("](")
        .filter_map(|(i, _)| {
            let rest = &text[i + 2..];
            let link = &rest[..rest.find(')')?];
            link.starts_with("https://").then_some((link, link))
        })
        .collect()
}

/// The claim window's left side: the accent glowing in from the corner.
fn glow(p: &egui::Painter, t: &Theme, rect: Rect) {
    let corner = rect.left_top();
    // (Its right corners lie under the picture beside it.)
    super::gradient::shaded(p, rect.with_max_x(rect.right() + 12.0), 12.0, 12, 16, |q| {
        let near = 1.0 - ((q - corner).length() / 460.0).min(1.0);
        t.accent.gamma_multiply(0.45 * near)
    });
}

/// A code, with the button that copies it.
fn code_field(ui: &mut Ui, t: &Theme, rect: Rect, code: Option<&str>, hidden: bool) {
    ui.painter().rect(rect, 8.0, t.input_bg, Stroke::new(1.0_f32, t.border_subtle));
    let Some(code) = code else { return };
    let button = Rect::from_center_size(pos2(rect.right() - 24.0, rect.center().y), vec2(32.0, 32.0));
    let id = egui::Id::new("quest_code_copy");
    let now = ui.input(|i| i.time);
    let copied = ui.data(|d| d.get_temp::<f64>(id)).is_some_and(|at| now - at < 2.0);
    let b = ui.interact(button, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    super::a11y(&b, egui::WidgetType::Button, tr("Copy"));
    if b.hovered() {
        ui.painter().rect_filled(button, 6.0, t.controls.hover);
    }
    let (glyph, ink) = if copied { (icon::CHECK, GREEN) } else { (icon::COPY, t.interactive_normal) };
    ui.painter().text(button.center(), Align2::CENTER_CENTER, glyph, icon_font(16.0), ink);
    let (text, font) = if hidden { (tr("Reward code hidden. Use copy button."), FontId::proportional(12.0)) } else { (code, medium(if code.len() > 18 { 13.0 } else { 16.0 })) };
    let g = one_line(ui, text, font, t.header_primary, button.left() - rect.left() - 16.0);
    ui.painter().galley(pos2(rect.left() + 12.0, rect.center().y - g.size().y / 2.0), g, t.header_primary);
    if b.on_hover_text(tr("Copy")).clicked() {
        ui.ctx().copy_text(code.to_string());
        ui.data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint_after(Duration::from_secs(2));
    }
}

/// The reward in the claim window: a decoration on your own picture, Orbs
/// with small ones around, anything else in a frame.
fn claim_art(ui: &Ui, q: &Quest, me: &discord::model::User, rect: Rect, kind: u8) {
    match kind {
        reward::ORBS => {
            for (dx, dy, r) in [(-0.62, -0.18, 0.09), (0.6, -0.3, 0.07), (0.5, 0.34, 0.1), (-0.48, 0.36, 0.06)] {
                paint_orb(ui, rect.center() + rect.width() * vec2(dx, dy), rect.width() * r);
            }
            paint_orb(ui, rect.center(), rect.width() * 0.36);
        }
        reward::COLLECTIBLE => {
            let still = q.reward().and_then(|r| r.asset.as_deref()).is_some_and(|a| !a.ends_with(".mp4") && a != "PLACEHOLDER");
            if still {
                super::paint_avatar(ui, rect.shrink(rect.width() * 0.08), Some(me.avatar_or_default(160)), &me.username);
            }
            paint_reward(ui, q, rect, if still { 0.0 } else { 12.0 }, true);
        }
        _ => {
            paint_reward(ui, q, rect, 12.0, true);
            ui.painter().rect_stroke(rect, 12.0, Stroke::new(1.0_f32, overlay(0.2)));
        }
    }
}

/// The claim window's right side: whose quest it was, over its picture.
fn claim_partner(ui: &mut Ui, t: &Theme, rect: Rect, q: &Quest) -> Option<Act> {
    let mut act = None;
    let round = Rounding { nw: 0.0, ne: 12.0, sw: 0.0, se: 12.0 };
    ui.painter().rect_filled(rect, round, t.bg_tertiary);
    if let Some(url) = q.hero_url() {
        super::paint_cover(ui, rect, &url, round);
    }
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    fade(&p, rect.with_min_x(rect.left() - 12.0), 12.0, 0.4, 0.78, t.surface_high);
    // From the foot up: the buttons, then the quest's name beside its game's picture.
    let row = Rect::from_min_max(pos2(rect.left() + 24.0, rect.bottom() - 24.0 - 32.0), rect.max - vec2(24.0, 24.0));
    let link = Rect::from_min_size(row.min, vec2(32.0, 32.0));
    let mut at_link = ui.new_child(egui::UiBuilder::new().max_rect(link));
    at_link.spacing_mut().item_spacing = vec2(0.0, 0.0);
    if icon_button(&mut at_link, t, icon::LINK, Size::Sm, "Copy Quest Link").on_hover_text(tr("Copy Quest Link")).clicked() {
        act = Some(Act::CopyLink(q.id));
    }
    let (label, cta_link) = call_to_action(q);
    let cta = Button::primary(&label).size(Size::Sm).show_at(ui, t, row.with_min_x(link.right() + 8.0), egui::Id::new("quest_claim_cta"));
    if cta.on_hover_text(tr("Opens in your browser")).clicked() {
        act = Some(Act::Open(cta_link));
    }
    let words = Rect::from_min_max(pos2(row.left(), row.top() - 24.0 - 42.0), pos2(row.right(), row.top() - 24.0));
    let tile = Rect::from_min_size(pos2(words.right() - 42.0, words.top()), vec2(42.0, 42.0));
    if let Some(src) = q.config.assets.game_tile_dark.as_deref().filter(|p| !p.is_empty() && *p != "PLACEHOLDER") {
        egui::Image::new(quest_asset(src)).texture_options(SMOOTH).rounding(8.0).paint_at(ui, tile);
    }
    let width = tile.left() - 16.0 - words.left();
    let title = one_line(ui, &trf("{questName} Quest", &[("questName", &q.config.messages.quest_name)]), bold_font(14.0), t.header_primary, width);
    let own = q.config.cta_config.as_ref().and_then(|c| c.subtitle.clone()).filter(|s| !s.trim().is_empty());
    let said = own.unwrap_or_else(|| tr(if q.is_video() { "Check it out and discover more!" } else { "Keep the fun going and check out the game!" }).to_string());
    let said = one_line(ui, &said, medium(14.0), t.header_secondary, width);
    ui.painter().galley(words.min, title, t.header_primary);
    ui.painter().galley(pos2(words.left(), words.bottom() - said.size().y), said, t.header_secondary);
    if let Some(logo) = q.logo_url() {
        let room = Rect::from_min_max(rect.min, pos2(rect.right(), words.top()));
        let lr = Rect::from_center_size(room.center(), vec2(rect.width() * 0.5, 69.0));
        egui::Image::new(logo).maintain_aspect_ratio(true).fit_to_exact_size(lr.size()).paint_at(ui, lr);
    }
    act
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A quest of `task`, for `kind`, that starts and ends on these days of December 2026.
    fn quest(id: &str, task: &str, kind: u8, days: (u8, u8), status: serde_json::Value) -> Quest {
        let day = |d: u8| format!("2026-12-{d:02}T00:00:00+00:00");
        serde_json::from_value(json!({
            "id": id,
            "config": {
                "starts_at": day(days.0),
                "expires_at": day(days.1),
                "task_config_v2": { "tasks": { task: { "type": task, "target": 30, "assets": { "video": { "url": "quests/1/a.mp4", "width": 1280, "height": 720 } } } } },
                "rewards_config": { "rewards": [{ "type": kind, "orb_quantity": 200 }], "rewards_expire_at": day(28) },
            },
            "user_status": status,
        }))
        .expect("quest")
    }

    fn list() -> QuestList {
        QuestList {
            quests: vec![
                quest("1", "PLAY_ON_DESKTOP", reward::IN_GAME, (1, 30), json!(null)),
                quest("2", "WATCH_VIDEO", reward::ORBS, (5, 25), json!(null)),
                quest("3", "WATCH_VIDEO", reward::COLLECTIBLE, (3, 27), json!({ "enrolled_at": "2026-12-04T00:00:00+00:00" })),
                // Over: one never done, one finished, one claimed.
                quest("4", "WATCH_VIDEO", reward::ORBS, (1, 10), json!(null)),
                quest("5", "WATCH_VIDEO", reward::ORBS, (1, 10), json!({ "enrolled_at": "2026-12-02T00:00:00+00:00", "completed_at": "2026-12-03T00:00:00+00:00" })),
                quest("6", "WATCH_VIDEO", reward::CODE, (1, 10), json!({ "enrolled_at": "x", "completed_at": "x", "claimed_at": "x" })),
                // Not begun.
                quest("7", "WATCH_VIDEO", reward::ORBS, (26, 30), json!(null)),
            ],
            ..Default::default()
        }
    }

    fn ids(claimed: bool, sort: Sort, filters: [bool; 5]) -> Vec<u64> {
        let now = "2026-12-20T00:00:00Z".parse().expect("time");
        shown(&list(), claimed, sort, &filters, now).iter().map(|q| q.id.0).collect()
    }

    #[test]
    fn the_page_lists_what_can_be_done_or_claimed_in_order() {
        let all = [false; 5];
        assert_eq!(ids(false, Sort::Suggested, all), [3, 2, 1, 5], "started first, then what ends soonest, what is over last");
        assert_eq!(ids(false, Sort::Recent, all), [2, 3, 1, 5]);
        assert_eq!(ids(false, Sort::Expiring, all), [2, 3, 1, 5]);
        assert_eq!(ids(false, Sort::Started, all), [3, 1, 2, 5]);
        assert_eq!(ids(true, Sort::Suggested, all), [6]);
    }

    #[test]
    fn a_filter_of_each_group_has_to_fit() {
        assert_eq!(ids(false, Sort::Suggested, [true, false, false, false, false]), [2, 5], "Orbs");
        assert_eq!(ids(false, Sort::Suggested, [true, true, false, false, false]), [3, 2, 5], "Orbs or a decoration");
        assert_eq!(ids(false, Sort::Suggested, [true, false, true, true, false]), [1], "one of the two, to play");
        assert_eq!(ids(false, Sort::Suggested, [false, false, false, false, true]), [3, 2, 5], "to watch");
    }

    #[test]
    fn the_main_button_says_what_comes_next() {
        let l = list();
        let label = |i: usize| main_button(&l.quests[i]).0;
        assert_eq!((label(0), label(1), label(2)), ("Accept Quest", "Watch Video", "Watch Video"));
        assert_eq!((label(4), label(5)), ("Claim Reward", "See Code"));
        assert!(to_watch(&l.quests[1]) && !to_watch(&l.quests[4]) && !to_watch(&l.quests[0]));
    }

    #[test]
    fn a_suspension_and_a_pause_are_told() {
        let now: chrono::DateTime<chrono::Utc> = "2026-12-20T00:00:00Z".parse().expect("time");
        let mut l = QuestList { blocked_until: Some("2026-12-20T05:00:00+00:00".into()), ..Default::default() };
        assert_eq!(notice(&l, now).map(|n| n.0), Some("You've done a lot of Quests today!"));
        l.suspended_until = Some("2027-01-20T05:00:00+00:00".into());
        assert_eq!(notice(&l, now).map(|n| n.0), Some("Quests access suspended"));
        let later = "2027-02-20T00:00:00Z".parse().expect("time");
        assert!(notice(&l, later).is_none());
    }

    #[test]
    fn tiles_fill_rows_as_discords_do() {
        // Three in Discord's 1260 px column, two from 696 px.
        assert_eq!((quest_cols(1260.0), quest_cols(696.0), quest_cols(695.0), quest_cols(300.0)), (3, 2, 1, 1));
    }

    #[test]
    fn the_video_fits_the_window() {
        // Web's width in a 1920 × 1080 window: 177.8 vh - 551.
        assert_eq!(video_size(vec2(1920.0, 1080.0), 16.0 / 9.0, 80.0), vec2(1369.0, 770.0));
        assert_eq!(video_size(vec2(900.0, 1080.0), 16.0 / 9.0, 80.0).x, 790.0);
        let tall = video_size(vec2(1920.0, 1080.0), 9.0 / 16.0, 80.0);
        assert_eq!((tall.y, tall.x.round()), (770.0, 433.0));
        assert!(video_size(vec2(940.0, 500.0), f32::NAN, 80.0).x > 300.0);
    }

    #[test]
    fn instructions_links_open() {
        let text = "Go to [the site](https://game.example/redeem) or [nowhere](javascript:x).";
        assert_eq!(links_in(text), [("https://game.example/redeem", "https://game.example/redeem")]);
    }
}
