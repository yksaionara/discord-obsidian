//! Onboarding for a server's new members, as Discord web runs it (its
//! modules 197463, 215764, 669953 and 140354, read 2026-12-16).
//!
//! A server with onboarding marks a member who joins STARTED_ONBOARDING.
//! Until the member is COMPLETED_ONBOARDING too, opening one of the server's
//! channels takes over everything right of the server list: a cover ("Let's
//! customize your experience", 3 s), the server's onboarding questions one
//! at a time, its rules when it screens members, then the answers go to
//! Discord (POST onboarding-responses) and the server opens. Meanwhile
//! members who joined after onboarding came out (Discord's cut-off date) see
//! the server's channels only through "You must complete onboarding to view
//! this community.", with a button to start it.
//!
//! Left out: the optional "Connect your account" step.

use super::{Prompt, Questions};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::store::Store;
use crate::style::{bold_font, medium, overlay, rgba, Theme};
use crate::ui::button::{Button, Look};
use crate::ui::chat::UiAction;
use discord::model::{Id, Message};
use eframe::egui::{self, pos2, vec2, Align, Color32, CursorIcon, FontId, Galley, Margin, Pos2, Rect, Rounding, Sense, Shape, Stroke, Ui, Vec2};
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Member flags: onboarding done, and begun.
pub(crate) const COMPLETED_ONBOARDING: u64 = 2;
pub(crate) const STARTED_ONBOARDING: u64 = 8;
/// Discord blocks the channels of members who joined from 2023-04-26
/// 06:00 UTC on (older members only get the onboarding).
const BLOCKED_SINCE_MS: i64 = 1_682_488_800_000;
/// The cover moves on by itself after this.
const COVER_TIME: Duration = Duration::from_secs(3);
/// How long an option's "+N people in common" shows once it's picked.
const COUNT_TIME: f32 = 3.0;
/// How long a step takes to come in (Discord's spring, roughly).
const FADE: f32 = 0.3;
/// --bg-animated-gradient-background-not-black, behind the artwork.
const NOT_BLACK: Color32 = Color32::from_rgb(13, 13, 15);
/// --brand-500: the ticks and the member counts.
const BRAND_500: Color32 = Color32::from_rgb(88, 101, 242);
/// --text-brand ("Required"), dark and light.
const TEXT_BRAND: Color32 = Color32::from_rgb(121, 141, 249);
const TEXT_BRAND_LIGHT: Color32 = Color32::from_rgb(0x46, 0x4c, 0xd5);
/// Around the items (a role, a channel, a link) inside a translated
/// sentence, which are drawn apart from the rest.
const ITEM: char = '\u{2}';
const ITEM_END: char = '\u{3}';

/// Discord's artwork behind onboarding when the server has no splash (its
/// module 426660): blurred blurple and pink light on black, stretched to the
/// page's width and 1000 px tall from its bottom.
const ARTWORK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000" fill="none" viewBox="0 0 1000 1000">
<path fill="#000" d="M1000 0H0v1000h1000V0Z"/>
<g filter="url(#b)" opacity=".8"><path fill="#201E6E" d="M500 1922.1c349.485 0 632.8-379.26 632.8-847.1 0-467.841-283.315-847.101-632.8-847.101-349.486 0-632.8 379.26-632.8 847.101 0 467.84 283.314 847.1 632.8 847.1Z"/></g>
<g filter="url(#c)" opacity=".5"><path fill="#EB459E" d="M500 1428c177.283 0 321-179.98 321-402 0-222.018-143.717-402-321-402s-321 179.982-321 402c0 222.02 143.717 402 321 402Z"/></g>
<g filter="url(#d)"><path stroke="#5865F2" stroke-width="14.648" d="M500 1664.5c368.098 0 666.5-298.4 666.5-666.5 0-368.098-298.402-666.5-666.5-666.5S-166.5 629.902-166.5 998c0 368.1 298.402 666.5 666.5 666.5Z"/></g>
<g filter="url(#e)"><path fill="#5865F2" d="M500 1379c166.79 0 302-123.35 302-275.5C802 951.346 666.79 828 500 828s-302 123.346-302 275.5c0 152.15 135.21 275.5 302 275.5Z"/></g>
<defs>
<filter id="b" x="-376.941" y="-16.241" width="1753.88" height="2182.48" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB"><feGaussianBlur stdDeviation="122.07"/></filter>
<filter id="c" x="-113.969" y="331.031" width="1227.94" height="1389.94" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB"><feGaussianBlur stdDeviation="146.484"/></filter>
<filter id="d" x="-369.137" y="128.863" width="1738.27" height="1738.27" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB"><feGaussianBlur stdDeviation="97.656"/></filter>
<filter id="e" x="-143.796" y="486.204" width="1287.592" height="1234.592" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB"><feGaussianBlur stdDeviation="170.898"/></filter>
</defs>
</svg>"##;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Step {
    Cover,
    /// The n-th of the questions onboarding asks.
    Question(usize),
    Rules,
}

/// One server's onboarding, under way.
pub(super) struct Flow {
    pub(super) guild: Id,
    step: Step,
    /// When the step came up (the cover's 3 s, the fade in).
    since: Instant,
    /// The step fades in (as Discord's grow in only from the cover).
    fade: bool,
    /// The options picked so far.
    answers: HashSet<Id>,
    /// The channel it was started from, opened again at the end.
    return_to: Option<Id>,
    /// The last rule has been on screen (Discord's Finish waits for it).
    read: bool,
    /// Finish was pressed: the rules, then the answers, are on their way.
    finishing: bool,
    /// The option picked last and when: its member count shows a while.
    picked: Option<(Id, Instant)>,
    /// The page has come up (the answers given before are picked).
    shown: bool,
}

impl Flow {
    fn new(guild: Id, return_to: Option<Id>) -> Self {
        Flow { guild, step: Step::Cover, since: Instant::now(), fade: true, answers: HashSet::new(), return_to, read: false, finishing: false, picked: None, shown: false }
    }

    fn go(&mut self, step: Step) {
        self.fade = self.step == Step::Cover;
        self.step = step;
        self.since = Instant::now();
    }
}

/// A Finish on its way: the answers and where to go after, as they were
/// when Finish was pressed.
pub(super) struct Sending {
    answers: HashSet<Id>,
    return_to: Option<Id>,
    /// Sent by the cover on its own (onboarding without questions): if it
    /// fails, the page goes, so it isn't sent again and again.
    by_itself: bool,
}

/// The server's rules, from its member verification form.
pub(super) struct Rules {
    version: String,
    /// The TERMS field as Discord sent it (sent back agreed to).
    field: Value,
    rules: Vec<String>,
}

impl Rules {
    /// The form's TERMS field (Discord's getRulesPrompt); None without one.
    fn parse(v: &Value) -> Option<Self> {
        let field = v["form_fields"].as_array()?.iter().find(|f| f["field_type"] == "TERMS")?.clone();
        let rules = field["values"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
        Some(Rules { version: v["version"].as_str().unwrap_or_default().to_string(), field, rules })
    }

    /// The PUT that agrees to them (Discord sends only the TERMS field).
    fn body(&self) -> Value {
        let mut field = self.field.clone();
        field["response"] = json!(true);
        json!({ "version": self.version, "form_fields": [field] })
    }
}

/// Onboarding Discord still waits for: begun, not done (in a Community
/// server, the only kind that has it).
pub(crate) fn pending(store: &Store, gid: Id) -> bool {
    !store.lurking.contains(&gid)
        && store.guilds.get(&gid).is_some_and(|gs| gs.guild.has_feature("COMMUNITY") && gs.guild.has_feature("GUILD_ONBOARDING"))
        && store.my_member.get(&gid).is_some_and(|m| m.flags & STARTED_ONBOARDING != 0 && m.flags & COMPLETED_ONBOARDING == 0)
}

/// Onboarding ends with the server's rules (a member verification form
/// that lets you in without an application).
fn asks_rules(guild: &discord::model::Guild) -> bool {
    guild.has_feature("MEMBER_VERIFICATION_GATE_ENABLED") && !guild.has_feature("MEMBER_VERIFICATION_MANUAL_APPROVAL")
}

/// The questions onboarding asks (in Discord's order): the ones marked for
/// it, of the two kinds Discord has.
fn asked(q: &Questions) -> Vec<usize> {
    q.prompts.iter().enumerate().filter(|(_, p)| p.in_onboarding && p.kind <= 1).map(|(i, _)| i).collect()
}

/// Discord's selectOption: a picked option comes off again; picking one of
/// a pick-one question drops the others. True when it's picked now.
fn pick(answers: &mut HashSet<Id>, p: &Prompt, id: Id) -> bool {
    if answers.remove(&id) {
        return false;
    }
    if p.single_select {
        for o in &p.options {
            answers.remove(&o.id);
        }
    }
    answers.insert(id);
    true
}

/// Discord's completeOnboarding body: the answers to onboarding's
/// questions, and those questions and their options seen now.
fn answers_body(q: &Questions, answers: &HashSet<Id>, now: i64) -> Value {
    let mut picked = Vec::new();
    let mut prompts = serde_json::Map::new();
    let mut options = serde_json::Map::new();
    for &i in &asked(q) {
        let p = &q.prompts[i];
        prompts.insert(p.id.to_string(), now.into());
        for o in &p.options {
            options.insert(o.id.to_string(), now.into());
            if answers.contains(&o.id) {
                picked.push(o.id.to_string());
            }
        }
    }
    json!({ "onboarding_responses": picked, "onboarding_prompts_seen": prompts, "onboarding_responses_seen": options })
}

fn item(s: &str) -> String {
    format!("{ITEM}{s}{ITEM_END}")
}

/// "A, B, and N others" as Discord's help text has it: the first two and a
/// count, picked by how many there are.
fn listed(items: &[String], one: &str, two: &str, more: (&str, &str), key: &str) -> String {
    match items {
        [] => String::new(),
        [a] => trf(one, &[(key, a)]),
        [a, b] => trf(two, &[(&format!("{key}1"), a), (&format!("{key}2"), b)]),
        [a, b, rest @ ..] => {
            let count = rest.len();
            trf(if count == 1 { more.0 } else { more.1 }, &[(&format!("{key}1"), a), (&format!("{key}2"), b), ("count", &count)])
        }
    }
}

/// Discord's help beside Next (its module 218785): what the answers give,
/// roles and channels marked as items.
fn help(store: &Store, gid: Id, p: &Prompt, answers: &HashSet<Id>) -> String {
    let (mut role_ids, mut channel_ids) = (Vec::new(), Vec::new());
    for o in p.options.iter().filter(|o| answers.contains(&o.id)) {
        for r in &o.role_ids {
            if !role_ids.contains(r) {
                role_ids.push(*r);
            }
        }
        for c in &o.channel_ids {
            if !channel_ids.contains(c) {
                channel_ids.push(*c);
            }
        }
    }
    let roles: Vec<String> = role_ids.iter().filter_map(|&r| store.role_name(Some(gid), r)).map(|n| item(&format!("@{n}"))).collect();
    let channels: Vec<String> = channel_ids
        .iter()
        .filter_map(|id| store.channels.get(id).filter(|c| c.guild_id == Some(gid) && !store.is_hidden(c)))
        .map(|c| item(&format!("#{}", c.name.as_deref().unwrap_or_default())))
        .collect();
    if channels.is_empty() && roles.is_empty() {
        return if p.single_select { String::new() } else { tr("Choose all that apply.").to_string() };
    }
    if channels.is_empty() {
        return listed(
            &roles,
            "You will receive the {role} role.",
            "You will receive the {role1} and {role2} roles.",
            ("You will receive the {role1}, {role2}, and {count} other role.", "You will receive the {role1}, {role2}, and {count} other roles."),
            "role",
        );
    }
    let added = listed(
        &channels,
        "You will be added to {channel}.",
        "You will be added to {channel1} and {channel2}.",
        ("You will be added to {channel1}, {channel2}, and {count} other.", "You will be added to {channel1}, {channel2}, and {count} others."),
        "channel",
    );
    let also = listed(
        &roles,
        "You will also receive the {role} role.",
        "You will also receive the {role1} and {role2} roles.",
        ("You will also receive the {role1}, {role2}, and {count} other role.", "You will also receive the {role1}, {role2}, and {count} other roles."),
        "role",
    );
    if also.is_empty() { added } else { format!("{added} {also}") }
}

/// `text` wrapped at `width`, lines `line` px apart, aligned `align` (a
/// centred or right-aligned galley is painted at its centre or right edge).
fn text(ui: &Ui, s: &str, font: FontId, line: f32, color: Color32, width: f32, align: Align) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(s, 0.0, egui::TextFormat { font_id: font, color, line_height: Some(line), ..Default::default() });
    job.wrap.max_width = width.max(1.0);
    job.halign = align;
    ui.fonts(|f| f.layout_job(job))
}

/// A sentence with its items (see [`ITEM`]) drawn in `strong`.
fn marked(ui: &Ui, s: &str, plain: (FontId, Color32), strong: (FontId, Color32), line: f32, width: f32, align: Align) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::default();
    for (k, part) in s.split([ITEM, ITEM_END]).enumerate() {
        if part.is_empty() {
            continue;
        }
        let (font_id, color) = if k % 2 == 1 { strong.clone() } else { plain.clone() };
        job.append(part, 0.0, egui::TextFormat { font_id, color, line_height: Some(line), ..Default::default() });
    }
    job.wrap.max_width = width.max(1.0);
    job.halign = align;
    ui.fonts(|f| f.layout_job(job))
}

/// What lies outside a `radius` round corner at `corner`, filled with
/// `color`; `into` points into the rect (±1, ±1).
fn corner_fill(p: &egui::Painter, corner: Pos2, radius: f32, into: Vec2, color: Color32) {
    let centre = corner + into * radius;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(corner, color);
    const STEPS: u32 = 8;
    for i in 0..=STEPS {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / STEPS as f32;
        mesh.colored_vertex(centre - vec2(into.x * radius * a.cos(), into.y * radius * a.sin()), color);
        if i > 0 {
            mesh.add_triangle(0, i, i + 1);
        }
    }
    p.add(Shape::mesh(mesh));
}

/// Discord's tick (CheckmarkLargeIcon) `size` px wide around `c`.
fn tick(p: &egui::Painter, c: Pos2, size: f32, color: Color32) {
    let k = size / 24.0;
    let at = |x: f32, y: f32| c + vec2((x - 12.0) * k, (y - 12.0) * k);
    p.add(Shape::line(vec![at(4.0, 12.5), at(9.5, 18.0), at(20.0, 6.5)], egui::epaint::PathStroke::new(2.6 * k, color)));
}

/// The question box (min(800px, 90vw) × min(640px, 90vh)) in the middle of
/// `page`, and its nav bar along the bottom.
fn prompt_box(ui: &Ui, page: Rect) -> (Rect, Rect) {
    let screen = ui.ctx().screen_rect();
    let b = Rect::from_center_size(page.center(), vec2(800f32.min(0.9 * screen.width()), 640f32.min(0.9 * screen.height())));
    (b, Rect::from_min_max(pos2(b.left(), b.bottom() - 80.0), b.max))
}

/// The box's scrolling part: Discord's clamp(24px, 8vh, 80px) above,
/// clamp(24px, 10vw, 100px) either side, clamp(16px, 5vh, 40px) below.
fn prompt_margin(ui: &Ui) -> Margin {
    let s = ui.ctx().screen_rect();
    let side = (0.1 * s.width()).clamp(24.0, 100.0);
    Margin { left: side, right: side, top: (0.08 * s.height()).clamp(24.0, 80.0), bottom: (0.05 * s.height()).clamp(16.0, 40.0) }
}

enum Act {
    /// The cover is done.
    Start,
    Pick(usize, Id),
    Next,
    Back,
    Finish,
    /// The last rule came into view.
    Read,
    /// A click in a rule (a link, a mention).
    Chat(Box<UiAction>),
}

/// The bar under a question: Back, the help text, and the step's button.
/// (back clicked, button clicked)
fn nav_bar(ui: &mut Ui, t: &Theme, nav: Rect, back: bool, help: &str, button: Button, tip: Option<&str>) -> (bool, bool) {
    ui.painter().rect_filled(nav, Rounding { sw: 12.0, se: 12.0, ..Default::default() }, t.bg_primary);
    let inner = nav.shrink(20.0);
    let mut left = inner.left();
    let mut went_back = false;
    if back {
        let b = Button::secondary("Back").arrow(true);
        let r = Rect::from_min_size(inner.min, vec2(b.measure(ui), 40.0));
        went_back = b.show_at(ui, t, r, egui::Id::new("onboarding-back")).clicked();
        left = r.right() + 12.0;
    }
    let bw = button.measure(ui);
    let br = Rect::from_min_size(pos2(inner.right() - bw, inner.top()), vec2(bw, 40.0));
    let resp = button.show_at(ui, t, br, egui::Id::new("onboarding-next"));
    if !help.is_empty() {
        let room = (br.left() - 16.0 - left).min(300.0);
        let g = marked(ui, help, (FontId::proportional(12.0), t.text_muted), (bold_font(12.0), t.header_primary), 16.0, room, Align::RIGHT);
        ui.painter().galley(pos2(br.left() - 16.0, inner.center().y - g.size().y / 2.0), g, t.text_muted);
    }
    let resp = match tip {
        Some(tip) => resp.on_hover_text(tr(tip)),
        None => resp,
    };
    (went_back, resp.clicked())
}

impl RustCord {
    /// This server's onboarding is still to do (and wasn't finished here).
    pub(crate) fn onboarding_due(&self, gid: Id) -> bool {
        let state = &self.guild_pages.onboarding;
        pending(&self.store, gid) && !state.finished.contains(&gid) && !matches!(state.questions.get(&gid), Some(Ok(q)) if !q.enabled)
    }

    /// The server whose channel is open: the open server, or in Favorites
    /// the server of the favorite that's open.
    fn onboarding_here(&self) -> Option<Id> {
        if self.current_guild == Some(crate::app::FAVORITES) {
            self.current_channel.and_then(|c| self.store.channels.get(&c)?.guild_id)
        } else {
            self.current_guild
        }
    }

    /// The server whose onboarding takes the window right of the server list.
    pub(crate) fn onboarding_shown(&self) -> Option<Id> {
        let state = &self.guild_pages.onboarding;
        let g = state.flow.as_ref()?.guild;
        (self.onboarding_here() == Some(g) && matches!(state.questions.get(&g), Some(Ok(q)) if q.enabled)).then_some(g)
    }

    /// Onboarding is in front of the open channel: keys and dropped files
    /// don't reach that channel, and it isn't being read (no read marks,
    /// its notifications not held back).
    pub(crate) fn onboarding_covers_chat(&self) -> bool {
        self.onboarding_shown().is_some() || self.onboarding_blocked().is_some()
    }

    /// The open server, when its channels wait behind Discord's "You must
    /// complete onboarding" (while onboarding loads, or after it failed to).
    pub(crate) fn onboarding_blocked(&self) -> Option<Id> {
        let g = self.onboarding_here()?;
        let joined = self.store.my_member.get(&g).is_some_and(|m| m.joined_ms >= BLOCKED_SINCE_MS);
        (joined && self.onboarding_due(g) && self.onboarding_shown().is_none()).then_some(g)
    }

    /// Once a frame: onboarding starts when a server that wants it is
    /// opened (Discord's CHANNEL_SELECT check), or starts to want it while
    /// open; one finished elsewhere goes.
    pub(crate) fn onboarding_tick(&mut self) {
        if let Some(g) = self.guild_pages.onboarding.flow.as_ref().filter(|f| !f.finishing).map(|f| f.guild) {
            if !self.onboarding_due(g) {
                self.guild_pages.onboarding.flow = None;
            }
        }
        let guild = self.onboarding_here();
        let due = guild.is_some_and(|g| self.onboarding_due(g));
        let here = (guild, self.current_channel, due);
        if self.guild_pages.onboarding.seen != Some(here) {
            self.guild_pages.onboarding.seen = Some(here);
            if let Some(g) = guild.filter(|_| due) {
                self.start_onboarding(g, self.current_channel);
            }
        }
        // Rules dropped after a failed agree, or asked for since (screening
        // turned on): fetched again while the questions show.
        if let Some(g) = self.guild_pages.onboarding.flow.as_ref().filter(|f| !f.finishing).map(|f| f.guild) {
            let wanted = self.store.guilds.get(&g).is_some_and(|gs| asks_rules(&gs.guild));
            if wanted && !self.guild_pages.onboarding.rules.contains_key(&g) {
                self.api_get_once(&format!("onboard:{g}:rules"), format!("/guilds/{g}/member-verification?with_guild=false"));
            }
        }
        if self.guild_pages.onboarding.art.is_some() && self.onboarding_shown().is_none() && self.onboarding_blocked().is_none() {
            self.guild_pages.onboarding.art = None;
        }
    }

    /// Where the onboarding flow is, to tell whether something changed it.
    fn onboarding_progress(&self) -> Option<(Id, Step, bool, bool, usize, Option<Id>)> {
        let f = self.guild_pages.onboarding.flow.as_ref()?;
        Some((f.guild, f.step, f.finishing, f.read, f.answers.len(), f.picked.map(|(id, _)| id)))
    }

    /// A Finish whose server went away before the answer came (left, or
    /// not back yet after a reconnect): its page can be used again.
    pub(super) fn onboarding_send_lost(&mut self, g: Id) {
        let state = &mut self.guild_pages.onboarding;
        state.sending.remove(&g);
        if let Some(f) = state.flow.as_mut().filter(|f| f.guild == g) {
            f.finishing = false;
        }
    }

    /// Discord's 197463: onboarding for a Community server that has it,
    /// with what it needs fetched.
    pub(crate) fn start_onboarding(&mut self, g: Id, return_to: Option<Id>) {
        let Some(guild) = self.store.guilds.get(&g).map(|gs| &gs.guild) else { return };
        if !guild.has_feature("COMMUNITY") || !guild.has_feature("GUILD_ONBOARDING") {
            return;
        }
        let rules = asks_rules(guild);
        let state = &mut self.guild_pages.onboarding;
        if matches!(state.questions.get(&g), Some(Err(_))) {
            state.questions.remove(&g);
        }
        // (Rules that couldn't be fetched are asked for again.)
        if rules && matches!(state.rules.get(&g), Some(None)) {
            state.rules.remove(&g);
        }
        if state.flow.as_ref().is_none_or(|f| f.guild != g) {
            let mut flow = Flow::new(g, return_to);
            // A Finish of this server's still on its way: nothing more goes
            // out until it's answered.
            flow.finishing = state.sending.contains_key(&g);
            state.flow = Some(flow);
        }
        let (questions, counts, rules) = (!state.questions.contains_key(&g), !state.counts.contains_key(&g), rules && !state.rules.contains_key(&g));
        if questions {
            self.api_get_once(&format!("onboard:{g}:prompts"), format!("/guilds/{g}/onboarding"));
        }
        if counts {
            self.api_get_once(&format!("onboard:{g}:counts"), format!("/guilds/{g}/roles/member-counts"));
        }
        if rules {
            self.api_get_once(&format!("onboard:{g}:rules"), format!("/guilds/{g}/member-verification?with_guild=false"));
        }
    }

    /// Finish: agree to the rules when that's the step and still needed,
    /// then send the answers.
    fn finish_onboarding(&mut self, g: Id) {
        let pending_rules = self.store.my_member.get(&g).is_some_and(|m| m.pending);
        let state = &mut self.guild_pages.onboarding;
        if state.sending.contains_key(&g) {
            return;
        }
        let Some(flow) = state.flow.as_mut().filter(|f| f.guild == g && !f.finishing) else { return };
        flow.finishing = true;
        let step = flow.step;
        state.sending.insert(g, Sending { answers: flow.answers.clone(), return_to: flow.return_to, by_itself: step == Step::Cover });
        match state.rules.get(&g) {
            Some(Some(rules)) if step == Step::Rules && pending_rules => {
                let body = rules.body();
                self.api(&format!("onboard:{g}:agree"), Method::PUT, format!("/guilds/{g}/requests/@me"), Some(body));
            }
            _ => self.send_onboarding_answers(g),
        }
    }

    fn send_onboarding_answers(&mut self, g: Id) {
        let state = &mut self.guild_pages.onboarding;
        let (Some(sent), Some(Ok(q))) = (state.sending.get(&g), state.questions.get(&g)) else {
            // (Nothing to send after all: the page can be used again.)
            state.sending.remove(&g);
            if let Some(f) = state.flow.as_mut().filter(|f| f.guild == g) {
                f.finishing = false;
            }
            return;
        };
        let body = answers_body(q, &sent.answers, chrono::Utc::now().timestamp_millis());
        self.api(&format!("onboard:{g}:join"), Method::POST, format!("/guilds/{g}/onboarding-responses"), Some(body));
    }

    /// The answers to onboarding's own requests (`onboard:{g}:…`).
    pub(super) fn onboarding_flow_result(&mut self, g: Id, op: &str, result: Result<Value, String>) {
        let state = &mut self.guild_pages.onboarding;
        match op {
            "counts" => {
                let counts = result.ok().and_then(|v| v.as_object().map(|m| m.iter().filter_map(|(k, n)| Some((Id(k.parse().ok()?), n.as_u64()?))).collect()));
                state.counts.insert(g, counts.unwrap_or_default());
            }
            "rules" => {
                // (Without them onboarding ends with the questions; the
                // member verification bar still asks for the rules then.)
                let rules = result.map_err(|e| log::warn!("onboarding: the rules didn't load: {e}")).ok().and_then(|v| Rules::parse(&v));
                state.rules.insert(g, rules);
            }
            "agree" => {
                // (Discord moves on whatever the answer: if it didn't take,
                // the member verification bar still asks for the rules.)
                match result {
                    Ok(mut r) => {
                        if r.get("guild_id").is_none() {
                            r["guild_id"] = json!(g.to_string());
                        }
                        self.store.join_request_update(&r);
                        if self.store.join_requests.get(&g).is_none_or(|r| r.status == "APPROVED") {
                            if let Some(m) = self.store.my_member.get_mut(&g) {
                                m.pending = false;
                            }
                        }
                    }
                    Err(e) => {
                        log::warn!("onboarding: agreeing to the rules failed: {e}");
                        // (Maybe they changed: fetched again, and read again.)
                        let state = &mut self.guild_pages.onboarding;
                        state.rules.remove(&g);
                        if let Some(f) = state.flow.as_mut().filter(|f| f.guild == g) {
                            f.read = false;
                        }
                    }
                }
                self.send_onboarding_answers(g);
            }
            "join" => match result {
                Ok(v) => self.onboarding_done(g, v),
                Err(e) => {
                    if state.sending.remove(&g).is_some_and(|s| s.by_itself) {
                        // (Not sent again by itself: the blocked page's
                        // Start Onboarding tries again.)
                        state.flow.take_if(|f| f.guild == g);
                    } else if let Some(f) = state.flow.as_mut().filter(|f| f.guild == g) {
                        f.finishing = false;
                    }
                    self.toast(e, true);
                }
            },
            _ => {}
        }
    }

    /// Discord took the answers: the server opens, with what they give.
    fn onboarding_done(&mut self, g: Id, mut echo: Value) {
        let state = &mut self.guild_pages.onboarding;
        state.finished.insert(g);
        let flow = state.flow.take_if(|f| f.guild == g);
        let sent = state.sending.remove(&g).or_else(|| flow.map(|f| Sending { answers: f.answers, return_to: f.return_to, by_itself: false }));
        if let (Some(sent), Some(Ok(q))) = (&sent, state.questions.get_mut(&g)) {
            // Answers to questions onboarding didn't ask stay as they were.
            let asked_options: HashSet<Id> = asked(q).iter().flat_map(|&i| q.prompts[i].options.iter().map(|o| o.id)).collect();
            let mut answers: HashSet<Id> = q.saved.difference(&asked_options).copied().collect();
            answers.extend(sent.answers.iter().copied());
            for (key, map) in [("onboarding_prompts_seen", &mut q.onboarding_prompts_seen), ("onboarding_responses_seen", &mut q.onboarding_responses_seen)] {
                if let Ok(seen) = serde_json::from_value::<HashMap<Id, i64>>(echo[key].take()) {
                    map.extend(seen);
                }
            }
            q.responses.clone_from(&answers);
            q.accept(&mut self.store, g, answers);
            q.sort_questions();
        }
        if let Some(m) = self.store.my_member.get_mut(&g) {
            m.flags |= COMPLETED_ONBOARDING;
        }
        if self.onboarding_here() == Some(g) {
            let open = |c: &Option<Id>| c.filter(|&c| self.store.can_open_unasked(c) && self.store.channels.get(&c).is_some_and(|ch| ch.guild_id == Some(g)));
            match open(&sent.and_then(|s| s.return_to)).or_else(|| open(&self.current_channel)) {
                Some(c) if Some(c) != self.current_channel => self.select_channel(Some(c)),
                Some(_) => {}
                None => self.select_guild(Some(g)),
            }
        }
    }

    /// The splash, shaded as Discord's, or its artwork.
    fn onboarding_backdrop(&mut self, ui: &Ui, rect: Rect, g: Id, round: Rounding) {
        let p = ui.painter().clone();
        match self.store.guilds.get(&g).and_then(|gs| gs.guild.splash.clone()) {
            Some(hash) => {
                let size = crate::ui::cdn_size(rect.width() * ui.ctx().pixels_per_point());
                let url = format!("https://cdn.discordapp.com/splashes/{g}/{hash}.jpg?size={size}");
                p.rect_filled(rect, round, crate::ui::applications::PRIMARY_800);
                crate::ui::paint_cover(ui, rect, &url, round);
                if let Some([r, gr, b]) = crate::palette::get(&url) {
                    crate::ui::applications::vertical(&p, rect, Color32::from_rgba_unmultiplied(r, gr, b, 41), Color32::from_rgb(r, gr, b));
                }
                crate::ui::applications::vertical(&p, rect, Color32::from_rgba_unmultiplied(18, 18, 20, 128), crate::ui::applications::PRIMARY_800);
            }
            None => {
                p.rect_filled(rect, round, NOT_BLACK);
                let art = self.guild_pages.onboarding.art.get_or_insert_with(|| {
                    // (Small: it's all blur. Drawn once while onboarding shows.)
                    crate::svg::rasterize(ARTWORK.as_bytes(), egui::load::SizeHint::Size(256, 256))
                        .map_err(|e| log::warn!("onboarding: the artwork didn't draw: {e}"))
                        .ok()
                        .map(|img| ui.ctx().load_texture("onboarding-art", img, egui::TextureOptions::LINEAR))
                });
                if let Some(tex) = art {
                    let at = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1000.0), rect.max);
                    p.with_clip_rect(rect.intersect(p.clip_rect())).image(tex.id(), at, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
            }
        }
    }

    /// Discord's GuildOnboardingBlockedPage, in place of the channel.
    pub(in crate::ui) fn onboarding_blocked_ui(&mut self, ui: &mut Ui, g: Id) {
        let t = self.theme.clone();
        let full = ui.max_rect();
        let rect = full.shrink(24.0);
        if rect.width() < 48.0 || rect.height() < 48.0 {
            return;
        }
        self.onboarding_backdrop(ui, rect, g, Rounding { nw: 16.0, ne: 16.0, ..Default::default() });
        let p = ui.painter();
        let ctx = ui.ctx().clone();
        for (corner, into) in [(rect.left_top(), vec2(1.0, 1.0)), (rect.right_top(), vec2(-1.0, 1.0))] {
            let under = crate::ui::theme_surface_color(&ctx, corner, crate::ui::surface::CHAT, &t, t.page(t.bg_primary));
            corner_fill(p, corner, 16.0, into, under);
        }
        // The explainer: 500 px at most with 32 px inside.
        let w = (rect.width() - 64.0).min(436.0);
        let title = text(ui, tr("Welcome!"), medium(32.0), 40.0, Color32::WHITE, w, Align::Center);
        let sub = text(ui, tr("You must complete onboarding to view this community."), FontId::proportional(20.0), 24.0, Color32::WHITE, w, Align::Center);
        let button = Button::new(Look::OverlayPrimary, "Start Onboarding");
        let bw = button.measure(ui);
        let h = title.size().y + 12.0 + sub.size().y + 32.0 + 40.0;
        let mut y = rect.center().y - h / 2.0;
        let x = rect.center().x;
        let p = ui.painter();
        p.galley(pos2(x, y), title.clone(), Color32::WHITE);
        y += title.size().y + 12.0;
        p.galley(pos2(x, y), sub.clone(), Color32::WHITE);
        y += sub.size().y + 32.0;
        let r = Rect::from_min_size(pos2(x - bw / 2.0, y), vec2(bw, 40.0));
        if button.show_at(ui, &t, r, egui::Id::new(("onboarding-start", g))).clicked() {
            self.start_onboarding(g, self.current_channel);
        }
    }

    /// Discord's GuildOnboardingPage, filling everything right of the
    /// server list.
    pub(in crate::ui) fn onboarding_page_ui(&mut self, ui: &mut Ui, g: Id) {
        let t = self.theme.clone();
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        crate::ui::paint_theme_surface(&ctx, ui.painter(), rect, 0.0, crate::ui::surface::FRAME, &t);
        self.onboarding_backdrop(ui, rect, g, Rounding { nw: 8.0, ..Default::default() });
        let frame = crate::ui::theme_surface_color(&ctx, rect.min, crate::ui::surface::FRAME, &t, t.bg_tertiary);
        corner_fill(ui.painter(), rect.min, 8.0, vec2(1.0, 1.0), frame);
        let state = &mut self.guild_pages.onboarding;
        let (Some(flow), Some(Ok(q))) = (state.flow.as_mut(), state.questions.get(&g)) else { return };
        if !flow.shown {
            // Answers given before (another device) start picked; the
            // cover's 3 s start now.
            flow.shown = true;
            flow.since = Instant::now();
            let options: HashSet<Id> = asked(q).iter().flat_map(|&i| q.prompts[i].options.iter().map(|o| o.id)).collect();
            flow.answers = q.responses.intersection(&options).copied().collect();
        }
        let (step, fade, since) = (flow.step, flow.fade, flow.since);
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(Align::Min)));
        content.set_clip_rect(rect.intersect(ui.clip_rect()));
        if fade {
            let k = (since.elapsed().as_secs_f32() / FADE).min(1.0);
            if k < 1.0 {
                ctx.request_repaint();
            }
            content.multiply_opacity(1.0 - (1.0 - k).powi(3));
        }
        let acts = match step {
            Step::Cover => self.onboarding_cover(&mut content, &t, rect, g),
            Step::Question(i) => self.onboarding_question(&mut content, &t, rect, g, i),
            Step::Rules => self.onboarding_rules(&mut content, &t, rect, g),
        };
        // What they change shows at once, even on an idle client (and the
        // ones that change nothing, like a Start or Back repeated while
        // the answers are on their way, don't keep it drawing).
        let before = self.onboarding_progress();
        let chat = acts.iter().any(|a| matches!(a, Act::Chat(_)));
        for act in acts {
            self.onboarding_act(g, act);
        }
        if chat || self.onboarding_progress() != before {
            self.ctx.request_repaint();
        }
    }

    fn onboarding_act(&mut self, g: Id, act: Act) {
        match act {
            Act::Start => {
                let state = &mut self.guild_pages.onboarding;
                let (Some(flow), Some(Ok(q))) = (state.flow.as_mut(), state.questions.get(&g)) else { return };
                if flow.step != Step::Cover {
                    return;
                }
                // Discord's onStart: the first question, or done at once.
                if q.enabled && !asked(q).is_empty() {
                    flow.go(Step::Question(0));
                } else {
                    self.finish_onboarding(g);
                }
            }
            Act::Finish => self.finish_onboarding(g),
            Act::Chat(a) => self.apply_action(*a),
            act => {
                let state = &mut self.guild_pages.onboarding;
                let rules = matches!(state.rules.get(&g), Some(Some(_)));
                let (Some(flow), Some(Ok(q))) = (state.flow.as_mut(), state.questions.get(&g)) else { return };
                if flow.finishing {
                    return;
                }
                let n = asked(q).len();
                match (act, flow.step) {
                    (Act::Pick(i, id), _) => {
                        if pick(&mut flow.answers, &q.prompts[i], id) {
                            flow.picked = Some((id, Instant::now()));
                        } else if flow.picked.is_some_and(|(p, _)| p == id) {
                            flow.picked = None;
                        }
                    }
                    (Act::Next, Step::Question(i)) if i + 1 < n => flow.go(Step::Question(i + 1)),
                    (Act::Next, Step::Question(_)) if rules => flow.go(Step::Rules),
                    (Act::Back, Step::Question(i)) if i > 0 => flow.go(Step::Question(i - 1)),
                    (Act::Back, Step::Rules) if n > 0 => flow.go(Step::Question(n - 1)),
                    (Act::Read, _) => flow.read = true,
                    _ => {}
                }
            }
        }
    }

    /// The cover: the server's icon, "Welcome to …", "Let's customize your
    /// experience", and the privacy line along the bottom.
    fn onboarding_cover(&self, ui: &mut Ui, t: &Theme, rect: Rect, g: Id) -> Vec<Act> {
        let state = &self.guild_pages.onboarding;
        let (Some(flow), Some(gs)) = (state.flow.as_ref(), self.store.guilds.get(&g)) else { return Vec::new() };
        let left = COVER_TIME.saturating_sub(flow.since.elapsed());
        if left.is_zero() {
            return vec![Act::Start];
        }
        ui.ctx().request_repaint_after(left);
        let guild = &gs.guild;
        let w = (rect.width() - 96.0).min(452.0);
        let welcome = text(ui, &trf("Welcome to {guildName}", &[("guildName", &guild.name)]), FontId::proportional(20.0), 24.0, Color32::WHITE, w, Align::Center);
        let title = text(ui, tr("Let's customize your experience"), medium(32.0), 40.0, Color32::WHITE, w, Align::Center);
        let h = 135.0 + 12.0 + 24.0 + welcome.size().y + 16.0 + title.size().y + 24.0;
        let x = rect.center().x;
        let mut y = rect.center().y - h / 2.0;
        let icon = Rect::from_min_size(pos2(x - 67.5, y), vec2(135.0, 135.0));
        match &guild.icon {
            Some(hash) => {
                egui::Image::new(format!("https://cdn.discordapp.com/icons/{g}/{hash}.png?size=160")).rounding(42.0).show_loading_spinner(false).paint_at(ui, icon);
            }
            None => {
                ui.painter().rect_filled(icon, 42.0, t.bg_primary);
                ui.painter().text(icon.center(), egui::Align2::CENTER_CENTER, crate::ui::acronym(&guild.name), medium(40.0), t.header_primary);
            }
        }
        y += 135.0 + 12.0 + 24.0;
        let p = ui.painter();
        p.galley(pos2(x, y), welcome.clone(), Color32::WHITE);
        y += welcome.size().y + 16.0;
        p.galley(pos2(x, y), title, Color32::WHITE);
        // "Your responses will be treated in accordance with Discord's Privacy Policy", its link underlined.
        let line = trf("Your responses will be treated in accordance with Discord's {privacyPolicy}", &[("privacyPolicy", &item(tr("Privacy Policy")))]);
        let font = medium(12.0);
        let parts: Vec<(Arc<Galley>, bool)> = line
            .split([ITEM, ITEM_END])
            .enumerate()
            .filter(|(_, s)| !s.is_empty())
            .map(|(k, s)| (ui.painter().layout_no_wrap(s.to_owned(), font.clone(), t.text_normal), k % 2 == 1))
            .collect();
        let total: f32 = parts.iter().map(|(g, _)| g.size().x).sum();
        let mut x = rect.center().x - total / 2.0;
        let y = rect.bottom() - 16.0 - 16.0;
        for (g, link) in parts {
            let r = Rect::from_min_size(pos2(x, y), vec2(g.size().x, 16.0));
            x = r.right();
            let p = ui.painter();
            p.galley(pos2(r.left(), r.center().y - g.size().y / 2.0), g, t.text_normal);
            if link {
                p.hline(r.x_range(), r.bottom() - 1.5, Stroke::new(1.0_f32, t.text_normal));
                let resp = ui.interact(r, egui::Id::new("onboarding-privacy"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                if resp.clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab("https://discord.com/privacy"));
                }
            }
        }
        Vec::new()
    }

    /// One question: Discord's MULTIPLE_CHOICE grid or DROPDOWN, in the box.
    fn onboarding_question(&self, ui: &mut Ui, t: &Theme, rect: Rect, g: Id, i: usize) -> Vec<Act> {
        let state = &self.guild_pages.onboarding;
        let (Some(flow), Some(Ok(q))) = (state.flow.as_ref(), state.questions.get(&g)) else { return Vec::new() };
        let asked = asked(q);
        let Some(&pi) = asked.get(i) else { return vec![Act::Back] };
        let p = &q.prompts[pi];
        let counts = state.counts.get(&g);
        let rules = matches!(state.rules.get(&g), Some(Some(_)));
        // (The last question waits while the rules are on their way.)
        let waiting = i + 1 >= asked.len() && !state.rules.contains_key(&g) && self.store.guilds.get(&g).is_some_and(|gs| asks_rules(&gs.guild));
        let mut acts = Vec::new();
        let (boxr, nav) = prompt_box(ui, rect);
        ui.painter().rect_filled(boxr, 12.0, t.surface_high);
        let view = Rect::from_min_max(boxr.min, pos2(boxr.right(), nav.top()));
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(view).layout(egui::Layout::top_down(Align::Min)));
        inner.set_clip_rect(view.intersect(ui.clip_rect()));
        crate::ui::scroll::vertical().id_salt(("onboarding-question", g, p.id)).auto_shrink([false, false]).show(&mut inner, |ui| {
            egui::Frame::none().inner_margin(prompt_margin(ui)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let w = ui.available_width();
                // "Question 1 of 3 · Required"
                let (head, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
                let count = text(ui, &trf("Question {currentQuestion} of {questionCount}", &[("currentQuestion", &(i + 1)), ("questionCount", &asked.len())]), medium(14.0), 18.0, t.text_muted, w, Align::Min);
                let mut x = head.left() + count.size().x;
                ui.painter().galley(head.min, count, t.text_muted);
                if p.required {
                    ui.painter().circle_filled(pos2(x + 10.0, head.center().y), 2.0, t.border_subtle);
                    x += 20.0;
                    let brand = t.brand_shade(if t.light { TEXT_BRAND_LIGHT } else { TEXT_BRAND });
                    let req = text(ui, tr("Required"), medium(14.0), 18.0, brand, w, Align::Min);
                    ui.painter().galley(pos2(x, head.top()), req, brand);
                }
                ui.add_space(8.0);
                let title = text(ui, &p.title, bold_font(24.0), 32.0, t.header_primary, w, Align::Min);
                let (r, _) = ui.allocate_exact_size(vec2(w, title.size().y), Sense::hover());
                ui.painter().galley(r.min, title, t.header_primary);
                ui.add_space(24.0);
                if p.kind == 1 {
                    dropdown(ui, g, pi, p, &flow.answers, w, &mut acts);
                } else {
                    options(ui, t, pi, p, flow, counts, w, &mut acts);
                }
                ui.add_space(24.0);
            });
        });
        let none = !p.options.iter().any(|o| flow.answers.contains(&o.id));
        let last = i + 1 >= asked.len() && !rules && !waiting;
        let blocked = none && p.required;
        let look = if none { Look::Secondary } else { Look::Primary };
        let tada = crate::emoji::twemoji_url("🎉");
        let button = if last {
            Button::new(look, "Finish").emoji(&tada).enabled(!blocked).loading(flow.finishing)
        } else {
            Button::new(look, if none { "Skip" } else { "Next" }).arrow(false).enabled(!blocked && !flow.finishing && !waiting).loading(waiting)
        };
        let help = help(&self.store, g, p, &flow.answers);
        let (back, go) = nav_bar(ui, t, nav, i > 0, &help, button, blocked.then_some("This is a required question."));
        if back {
            acts.push(Act::Back);
        }
        if go {
            acts.push(if last { Act::Finish } else { Act::Next });
        }
        acts
    }

    /// The last step: the server's rules, read to the end before Finish.
    fn onboarding_rules(&self, ui: &mut Ui, t: &Theme, rect: Rect, g: Id) -> Vec<Act> {
        let state = &self.guild_pages.onboarding;
        let (Some(flow), Some(Some(rules)), Some(Ok(q))) = (state.flow.as_ref(), state.rules.get(&g), state.questions.get(&g)) else { return vec![Act::Back] };
        let mut acts = Vec::new();
        let mut chat = Vec::new();
        let (boxr, nav) = prompt_box(ui, rect);
        ui.painter().rect_filled(boxr, 12.0, t.surface_high);
        let view = Rect::from_min_max(boxr.min, pos2(boxr.right(), nav.top()));
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(view).layout(egui::Layout::top_down(Align::Min)));
        inner.set_clip_rect(view.intersect(ui.clip_rect()));
        let message = Message { guild_id: Some(g), ..Default::default() };
        // (A new version of the rules starts at the top again.)
        crate::ui::scroll::vertical().id_salt(("onboarding-rules", g, &rules.version)).auto_shrink([false, false]).show(&mut inner, |ui| {
            egui::Frame::none().inner_margin(prompt_margin(ui)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let w = ui.available_width();
                let step = text(ui, tr("One last step!"), medium(14.0), 18.0, t.text_muted, w, Align::Min);
                let (r, _) = ui.allocate_exact_size(vec2(w, step.size().y), Sense::hover());
                ui.painter().galley(r.min, step, t.text_muted);
                let title = text(ui, tr("Read & Agree to Server Rules"), bold_font(24.0), 32.0, t.header_primary, w, Align::Min);
                let (r, _) = ui.allocate_exact_size(vec2(w, title.size().y), Sense::hover());
                ui.painter().galley(r.min, title, t.header_primary);
                ui.add_space(32.0);
                egui::Frame::none().fill(t.bg_primary).rounding(12.0).inner_margin(Margin::symmetric(16.0, 0.0)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let mut last = None;
                    for (n, rule) in rules.rules.iter().enumerate() {
                        let top = ui.cursor().top();
                        ui.add_space(16.0);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            let number = text(ui, &format!("{}.", n + 1), FontId::proportional(14.0), 18.0, t.text_muted, 40.0, Align::Min);
                            let (r, _) = ui.allocate_exact_size(number.size(), Sense::hover());
                            ui.painter().galley(r.min, number, t.text_muted);
                            ui.add_space(16.0);
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                self.render_markdown_sized(ui, &message, rule, 14.0, t.text_normal, &mut chat);
                            });
                        });
                        ui.add_space(16.0);
                        let row = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
                        if n + 1 < rules.rules.len() {
                            ui.painter().hline(row.x_range(), row.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
                        }
                        last = Some(row);
                    }
                    if !flow.read && last.is_none_or(|r| r.intersects(view)) {
                        acts.push(Act::Read);
                    }
                });
            });
        });
        // The fade over the rules' end, above the bar.
        let fade = Rect::from_min_max(pos2(boxr.left(), nav.top() + 2.0 - 80.0), pos2(boxr.right(), nav.top() + 2.0));
        crate::ui::applications::vertical(ui.painter(), fade, Color32::TRANSPARENT, t.surface_high);
        let help = item(if flow.read { tr("By clicking \"Finish\", you have read and agreed to the Server Rules.") } else { tr("You must finish reading the rules to join.") });
        // (The whole help line is plain here: no items in it.)
        let help = help.trim_matches([ITEM, ITEM_END]);
        let tada = crate::emoji::twemoji_url("🎉");
        let button = Button::primary("Finish").emoji(&tada).enabled(flow.read).loading(flow.finishing);
        let (back, go) = nav_bar(ui, t, nav, !asked(q).is_empty(), help, button, None);
        if back {
            acts.push(Act::Back);
        }
        if go {
            acts.push(Act::Finish);
        }
        acts.extend(chat.into_iter().map(|a| Act::Chat(Box::new(a))));
        acts
    }
}

/// A MULTIPLE_CHOICE question: Discord's two columns of cards, every row as
/// tall as the tallest.
#[allow(clippy::too_many_arguments)]
fn options(ui: &mut Ui, t: &Theme, pi: usize, p: &Prompt, flow: &Flow, counts: Option<&HashMap<Id, u64>>, w: f32, acts: &mut Vec<Act>) {
    let col = (w - 12.0) / 2.0;
    let laid: Vec<_> = p
        .options
        .iter()
        .map(|o| {
            let room = col - 2.0 - 32.0 - if o.image.is_some() { 34.0 } else { 0.0 };
            let title = text(ui, &o.title, medium(16.0), 20.0, t.header_primary, room, Align::Min);
            let detail = o.description.as_deref().filter(|d| !d.is_empty()).map(|d| text(ui, d, FontId::proportional(12.0), 16.0, t.text_normal, room, Align::Min));
            (title, detail)
        })
        .collect();
    let row = laid
        .iter()
        .zip(&p.options)
        .map(|((title, detail), o)| {
            let words = title.size().y + detail.as_ref().map_or(0.0, |d| 4.0 + d.size().y);
            2.0 + 24.0 + words.max(if o.image.is_some() { 22.0 } else { 0.0 })
        })
        .fold(0.0_f32, f32::max);
    let rows = p.options.len().div_ceil(2);
    let (grid, _) = ui.allocate_exact_size(vec2(w, rows as f32 * row + rows.saturating_sub(1) as f32 * 12.0), Sense::hover());
    for (k, (o, (title, detail))) in p.options.iter().zip(laid).enumerate() {
        let r = Rect::from_min_size(grid.min + vec2((k % 2) as f32 * (col + 12.0), (k / 2) as f32 * (row + 12.0)), vec2(col, row));
        let resp = ui.interact(r, egui::Id::new(("onboarding-option", o.id)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        if resp.clicked() {
            acts.push(Act::Pick(pi, o.id));
        }
        let on = flow.answers.contains(&o.id);
        let accent = t.accent;
        let blurple = |a: u8| rgba(accent.r(), accent.g(), accent.b(), a);
        let (fill, edge) = match (on, resp.is_pointer_button_down_on(), resp.hovered()) {
            (true, true, _) => (blurple(31), accent),
            (true, false, _) => (blurple(20), accent),
            (false, true, _) => (overlay(0.16), overlay(0.2)),
            (false, false, true) => (overlay(0.12), overlay(0.2)),
            _ => (overlay(0.08), t.border_subtle),
        };
        if !ui.is_rect_visible(r.expand(12.0)) {
            continue;
        }
        let p = ui.painter();
        p.rect_filled(r, 12.0, fill);
        p.rect_stroke(r.shrink(0.5), 12.0, Stroke::new(1.0_f32, edge));
        let mut x = r.left() + 17.0;
        if let Some(src) = &o.image {
            super::super::paint_contained(ui, Rect::from_min_size(pos2(x, r.center().y - 11.0), vec2(22.0, 22.0)), egui::Image::new(src.as_str()).show_loading_spinner(false));
            x += 34.0;
        }
        let words = title.size().y + detail.as_ref().map_or(0.0, |d| 4.0 + d.size().y);
        let mut y = r.center().y - words / 2.0;
        let p = ui.painter();
        let title_h = title.size().y;
        p.galley(pos2(x, y), title, t.header_primary);
        y += title_h + 4.0;
        if let Some(d) = detail {
            p.galley(pos2(x, y), d, t.text_normal);
        }
        // The tick on the top right corner, popping in.
        let s = ui.ctx().animate_bool_with_time(egui::Id::new(("onboarding-tick", o.id)), on, 0.15);
        if s > 0.0 {
            let size = 0.7 + 0.3 * s;
            p.circle_filled(r.right_top(), 10.0 * size, BRAND_500.gamma_multiply(s));
            tick(p, r.right_top(), 10.0 * size, Color32::WHITE.gamma_multiply(s));
        }
        // "+N people in common" beside it, for 3 s after picking.
        let count = counts.and_then(|c| o.role_ids.iter().map(|r| c.get(r).copied()).collect::<Option<Vec<u64>>>()).and_then(|n| n.into_iter().max()).unwrap_or(0);
        if let Some((_, at)) = flow.picked.filter(|(id, _)| *id == o.id && on && count > 0) {
            let age = at.elapsed().as_secs_f32();
            if age < COUNT_TIME + 0.15 {
                // Frames only while it slides in and fades out.
                if age < 0.15 || age > COUNT_TIME {
                    ui.ctx().request_repaint();
                } else {
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32(COUNT_TIME - age));
                }
                let shown = (age / 0.15).min(1.0);
                let a = shown.min(((COUNT_TIME + 0.15 - age) / 0.15).clamp(0.0, 1.0));
                let white = Color32::WHITE.gamma_multiply(a);
                let label = trf("{memberCount} people in common", &[("memberCount", &item(&format!("+{count}")))]);
                let g = marked(ui, &label, (FontId::proportional(12.0), white), (bold_font(12.0), white), 16.0, f32::INFINITY, Align::Min);
                let right = r.right() - 20.0 + 8.0 * (1.0 - shown);
                let pill = Rect::from_min_max(pos2(right - g.size().x - 16.0, r.top() - 10.0), pos2(right, r.top() + 10.0));
                let p = ui.painter();
                p.rect_filled(pill, 10.0, BRAND_500.gamma_multiply(a));
                p.galley(pos2(pill.left() + 8.0, pill.center().y - g.size().y / 2.0), g, white);
            }
        }
    }
}

/// A DROPDOWN question: Discord's select of the options.
fn dropdown(ui: &mut Ui, g: Id, pi: usize, p: &Prompt, answers: &HashSet<Id>, w: f32, acts: &mut Vec<Act>) {
    let picked: Vec<&str> = p.options.iter().filter(|o| answers.contains(&o.id)).map(|o| o.title.as_str()).collect();
    let label = if picked.is_empty() {
        tr(if p.single_select { "Select one answer" } else { "Select one or more answers" }).to_string()
    } else {
        picked.join(", ")
    };
    crate::ui::select::Select::from_id_salt(("onboarding-dropdown", g, p.id)).width(w).selected_text(label).show_ui(ui, |ui| {
        for o in &p.options {
            let on = answers.contains(&o.id);
            let unicode = o.emoji.as_ref().filter(|e| e.id.is_none()).and_then(|e| e.name.as_deref());
            let r = match unicode {
                Some(e) => crate::ui::select::option_emoji(ui, on, e, o.title.as_str()),
                None => crate::ui::select::option(ui, on, o.title.as_str()),
            };
            if r.clicked() {
                acts.push(Act::Pick(pi, o.id));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MyMember;

    fn questions() -> Questions {
        let mut q: Questions = serde_json::from_value(json!({
            "enabled": true, "responses": ["31"],
            "prompts": [
                {"id":"1", "title":"Why are you here?", "required":true, "in_onboarding":true, "options":[
                    {"id":"11", "title":"A", "role_ids":["8"], "channel_ids":["10"]},
                    {"id":"12", "title":"B", "role_ids":["9"]}
                ]},
                {"id":"2", "title":"Pick one", "single_select":true, "in_onboarding":true, "type":1, "options":[
                    {"id":"21", "title":"C"}, {"id":"22", "title":"D"}
                ]},
                {"id":"3", "title":"Customize only", "options":[{"id":"31", "title":"E"}]}
            ]
        }))
        .unwrap();
        q.prepare();
        q
    }

    #[test]
    fn onboarding_asks_its_own_questions_and_sends_only_their_answers() {
        let q = questions();
        assert_eq!(asked(&q), [0, 1]);
        let mut answers = HashSet::new();
        assert!(pick(&mut answers, &q.prompts[0], Id(11)));
        assert!(pick(&mut answers, &q.prompts[0], Id(12)));
        assert!(pick(&mut answers, &q.prompts[1], Id(21)));
        // Pick-one: the other answer goes.
        assert!(pick(&mut answers, &q.prompts[1], Id(22)));
        assert!(!answers.contains(&Id(21)));
        // Picked again: off.
        assert!(!pick(&mut answers, &q.prompts[0], Id(11)));
        answers.insert(Id(31));
        assert_eq!(answers_body(&q, &answers, 7), json!({
            "onboarding_responses": ["12", "22"],
            "onboarding_prompts_seen": {"1": 7, "2": 7},
            "onboarding_responses_seen": {"11": 7, "12": 7, "21": 7, "22": 7}
        }));
    }

    #[test]
    fn pending_needs_started_not_completed_onboarding() {
        let mut store = Store::default();
        let gid = store.upsert_guild(&json!({ "id": "50", "name": "S", "features": ["COMMUNITY", "GUILD_ONBOARDING"], "channels": [] })).unwrap();
        assert!(!pending(&store, gid));
        store.my_member.insert(gid, MyMember { flags: STARTED_ONBOARDING, ..Default::default() });
        assert!(pending(&store, gid));
        store.my_member.get_mut(&gid).unwrap().flags |= COMPLETED_ONBOARDING;
        assert!(!pending(&store, gid));
        store.my_member.get_mut(&gid).unwrap().flags = STARTED_ONBOARDING;
        store.lurking.insert(gid);
        assert!(!pending(&store, gid));
        // Onboarding is a Community server's: without it nothing waits.
        let other = store.upsert_guild(&json!({ "id": "51", "name": "T", "features": ["GUILD_ONBOARDING"], "channels": [] })).unwrap();
        store.my_member.insert(other, MyMember { flags: STARTED_ONBOARDING, ..Default::default() });
        assert!(!pending(&store, other));
    }

    #[test]
    fn rules_come_from_the_terms_field_and_are_agreed_to_alone() {
        let form = json!({ "version": "v1", "form_fields": [
            { "field_type": "TEXT_INPUT", "label": "Why?", "required": true },
            { "field_type": "TERMS", "label": "Rules", "values": [" Be kind ", "", "No spam"], "required": true }
        ]});
        let rules = Rules::parse(&form).unwrap();
        assert_eq!(rules.rules, ["Be kind", "No spam"]);
        let body = rules.body();
        assert_eq!(body["version"], "v1");
        assert_eq!(body["form_fields"].as_array().unwrap().len(), 1);
        assert_eq!(body["form_fields"][0]["field_type"], "TERMS");
        assert_eq!(body["form_fields"][0]["response"], true);
        assert!(Rules::parse(&json!({ "version": "v1", "form_fields": [] })).is_none());
    }

    #[test]
    fn help_names_what_the_answers_give() {
        let mut store = Store::default();
        let gid = store
            .upsert_guild(&json!({
                "id": "50", "name": "S",
                "roles": [{ "id": "8", "name": "Crab", "permissions": "0", "position": 1 }, { "id": "9", "name": "Fish", "permissions": "0", "position": 2 }],
                "channels": [{ "id": "10", "type": 0, "name": "help" }]
            }))
            .unwrap();
        let q = questions();
        let strip = |s: String| s.replace([ITEM, ITEM_END], "");
        assert_eq!(help(&store, gid, &q.prompts[0], &HashSet::new()), "Choose all that apply.");
        assert_eq!(help(&store, gid, &q.prompts[1], &HashSet::new()), "");
        assert_eq!(strip(help(&store, gid, &q.prompts[0], &HashSet::from([Id(12)]))), "You will receive the @Fish role.");
        assert_eq!(strip(help(&store, gid, &q.prompts[0], &HashSet::from([Id(11)]))), "You will be added to #help. You will also receive the @Crab role.");
        assert_eq!(strip(help(&store, gid, &q.prompts[0], &HashSet::from([Id(11), Id(12)]))), "You will be added to #help. You will also receive the @Crab and @Fish roles.");
        let three = ["@a", "@b", "@c"].map(item);
        assert_eq!(strip(listed(&three, "{role}", "{role1}+{role2}", ("{role1}, {role2}, and {count} other role.", "x"), "role")), "@a, @b, and 1 other role.");
    }
}
