//! Discord's report window, for a message ("Report Message") and for a
//! person's profile ("Report User Profile"). Its pages come from Discord's
//! server: what each one says, what can be picked on it and where that leads.
//! The window draws them, then sends back the pages passed and what was picked
//! on them, as Discord's web client does (modules 901625 and 369053, read on
//! 28 December 2026). It leaves out the shortcuts to your filter settings that
//! may stand on the last page.

use super::button::{Button, Look, Size};
use super::guild_menu::{paint_check, radio_row};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::markdown::{self, Block, Inline};
use crate::style::{bold_font, icon, icon_font, medium, overlay, rgba, Theme};
use discord::model::{channel_kind, Id, Message, User};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Key, Margin, Rect, Sense, Stroke,
    TextFormat, Ui,
};
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

const WIDTH: f32 = 440.0;
const PAD: f32 = 24.0;
/// What the requests' names in RustCord's list of answers start with. (Each has
/// a number after it: the answer to one from a window closed since, or from a
/// page gone back from, says nothing about the next.)
const REPORT: &str = "report:";

/// What is reported.
pub enum About {
    Message(Box<Message>),
    /// A person, and the server their profile was opened in.
    User(Box<User>, Option<Id>),
}

impl About {
    /// The form's name on Discord's server.
    fn kind(&self) -> &'static str {
        match self {
            About::Message(_) => "message",
            About::User(..) => "user",
        }
    }

    fn person(&self) -> &User {
        match self {
            About::Message(m) => &m.author,
            About::User(u, _) => u,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Press {
    Next,
    Submit,
    Cancel,
    Done,
}

/// Something a page shows, by the name Discord's server gives it.
struct Element {
    kind: String,
    name: String,
    data: Value,
    /// Something has to be picked.
    required: bool,
    /// All of it has to be picked.
    all: bool,
}

/// A page.
#[derive(Default)]
struct Node {
    header: String,
    subheader: String,
    info: String,
    /// What can be picked, and the page it opens.
    children: Vec<(String, i64)>,
    elements: Vec<Element>,
    button: Option<(Press, i64)>,
    /// Being shown is enough to send the report.
    sends_itself: bool,
}

impl Node {
    fn element(&self, kind: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.kind == kind)
    }

    fn has(&self, kind: &str) -> bool {
        self.element(kind).is_some()
    }

    fn ends(&self) -> bool {
        matches!(self.button, Some((Press::Done, _)))
    }

    fn read(v: &Value) -> Self {
        let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
        let list = |key: &str| v[key].as_array().map(Vec::as_slice).unwrap_or_default();
        let press = |kind: &str| match kind {
            "next" => Some(Press::Next),
            "submit" => Some(Press::Submit),
            "cancel" => Some(Press::Cancel),
            "done" => Some(Press::Done),
            _ => None,
        };
        Node {
            header: text("header"),
            subheader: text("subheader"),
            info: text("info"),
            children: list("children")
                .iter()
                .filter_map(|c| Some((c[0].as_str()?.to_owned(), c[1].as_i64()?)))
                .collect(),
            elements: list("elements")
                .iter()
                .map(|e| Element {
                    kind: e["type"].as_str().unwrap_or_default().to_owned(),
                    name: e["name"].as_str().unwrap_or_default().to_owned(),
                    data: e["data"].clone(),
                    required: e["should_submit_data"] == true,
                    all: e["require_all_options"] == true,
                })
                .collect(),
            button: v["button"]["type"]
                .as_str()
                .and_then(press)
                .map(|p| (p, v["button"]["target"].as_i64().unwrap_or(-1))),
            sends_itself: v["is_auto_submit"] == true,
        }
    }
}

/// What is picked on a page: the ticked boxes (Discord's key, their text) and
/// the choices between several (the choice's name, the value).
#[derive(Clone, Default, PartialEq, Debug)]
struct Picks {
    ticked: Vec<(String, String)>,
    chosen: Vec<(String, String)>,
}

/// A page passed: what was picked there, and the text that led on.
struct Step {
    node: i64,
    label: String,
    picks: Picks,
}

/// The form, and how far it is filled in.
struct Form {
    /// Its version, variant and language, sent back as they came.
    marks: Map<String, Value>,
    nodes: HashMap<i64, Node>,
    success: i64,
    at: i64,
    passed: Vec<Step>,
    picks: Picks,
}

impl Form {
    fn read(v: &Value) -> Option<Self> {
        let nodes: HashMap<i64, Node> = v["nodes"]
            .as_object()?
            .values()
            .filter_map(|n| Some((n["id"].as_i64()?, Node::read(n))))
            .collect();
        let at = v["root_node_id"].as_i64()?;
        nodes.get(&at)?;
        let mut marks = Map::new();
        for key in ["version", "variant", "language"] {
            if let Some(value) = v.get(key) {
                marks.insert(key.to_owned(), value.clone());
            }
        }
        // (Discord's client says English where the form doesn't say.)
        if marks.get("language").is_none_or(Value::is_null) {
            marks.insert("language".into(), json!("en"));
        }
        let success = v["success_node_id"].as_i64().unwrap_or(-1);
        let mut form = Form {
            marks,
            nodes,
            success,
            at,
            passed: Vec::new(),
            picks: Picks::default(),
        };
        form.tick_beforehand();
        Some(form)
    }

    fn node(&self) -> &Node {
        &self.nodes[&self.at]
    }

    /// The boxes Discord ticks itself.
    fn tick_beforehand(&mut self) {
        let ticked = self.node().element("checkbox").map(|e| {
            options(&e.data)
                .filter(|o| o.ticked)
                .map(|o| (o.key.to_owned(), o.label.to_owned()))
                .collect()
        });
        self.picks = Picks {
            ticked: ticked.unwrap_or_default(),
            chosen: Vec::new(),
        };
    }

    fn tick(&mut self, key: &str, label: &str) {
        let ticked = &mut self.picks.ticked;
        match ticked.iter().position(|(k, _)| k == key) {
            Some(i) => drop(ticked.remove(i)),
            None => ticked.push((key.to_owned(), label.to_owned())),
        }
    }

    fn choose(&mut self, name: &str, value: &str) {
        let chosen = &mut self.picks.chosen;
        match chosen.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = value.to_owned(),
            None => chosen.push((name.to_owned(), value.to_owned())),
        }
    }

    fn chosen(&self, name: &str) -> Option<&str> {
        let slot = self.picks.chosen.iter().find(|(n, _)| n == name);
        slot.map(|(_, value)| value.as_str())
    }

    /// On to page `to`, by the row `label` ("": by a button). Pages to be
    /// skipped are passed over, as Discord's client does.
    fn go(&mut self, label: &str, to: i64) {
        let (mut label, mut to) = (label, to);
        for _ in 0..self.nodes.len() {
            match self.nodes.get(&to) {
                Some(Node { button: Some((Press::Next, target)), elements, .. }) if elements.iter().any(|e| e.kind == "skip") => {
                    (label, to) = ("", *target);
                }
                _ => break,
            }
        }
        if !self.nodes.contains_key(&to) {
            log::warn!("report: the form has no page {to}");
            return;
        }
        let picks = std::mem::take(&mut self.picks);
        self.passed.push(Step { node: self.at, label: label.to_owned(), picks });
        self.at = to;
        self.tick_beforehand();
    }

    /// The page before, as it was left.
    fn back(&mut self) {
        if let Some(step) = self.passed.pop() {
            self.at = step.node;
            self.picks = step.picks;
        }
    }

    /// Whether something still has to be picked before going on.
    fn stuck(&self) -> bool {
        self.node().elements.iter().any(|e| match e.kind.as_str() {
            "radio_group" => e.required && self.chosen(&e.name).is_none_or(str::is_empty),
            "checkbox" => {
                let ticked = &self.picks.ticked;
                (e.required && ticked.is_empty())
                    || (e.all && options(&e.data).any(|o| !ticked.iter().any(|(k, _)| k == o.key)))
            }
            _ => false,
        })
    }

    /// What was picked up to here, in words.
    fn crumbs(&self) -> Vec<String> {
        let mut crumbs = Vec::new();
        for step in &self.passed {
            let ticked: Vec<&str> = step.picks.ticked.iter().map(|(_, l)| l.as_str()).collect();
            crumbs.extend((!ticked.is_empty()).then(|| ticked.join(", ")));
            crumbs.extend((!step.label.is_empty()).then(|| step.label.clone()));
        }
        crumbs
    }

    /// The report: every page passed and this one, with what was picked.
    fn body(&self, about: &About) -> Value {
        let here = [(self.at, &self.picks)];
        let mut pages = Vec::new();
        let mut elements = Map::new();
        for (node, picks) in self.passed.iter().map(|s| (s.node, &s.picks)).chain(here) {
            pages.push(node);
            if let Some(boxes) = self.nodes[&node].element("checkbox") {
                let keys: Vec<&str> = picks.ticked.iter().map(|(k, _)| k.as_str()).collect();
                elements.insert(boxes.name.clone(), json!(keys));
            }
            for (name, value) in &picks.chosen {
                elements.insert(name.clone(), json!(value));
            }
        }
        let mut body = self.marks.clone();
        body.insert("breadcrumbs".into(), json!(pages));
        body.insert("elements".into(), Value::Object(elements));
        match about {
            About::Message(m) => {
                body.insert("channel_id".into(), json!(m.channel_id.to_string()));
                body.insert("message_id".into(), json!(m.id.to_string()));
            }
            About::User(user, guild) => {
                if let Some(guild) = guild {
                    body.insert("guild_id".into(), json!(guild.to_string()));
                }
                body.insert("user_id".into(), json!(user.id.to_string()));
            }
        }
        body.insert("name".into(), json!(about.kind()));
        Value::Object(body)
    }
}

/// A box to tick: `[key, label, second line, ticked beforehand]`.
struct Tick<'a> {
    key: &'a str,
    label: &'a str,
    sub: &'a str,
    ticked: bool,
}

fn options(data: &Value) -> impl Iterator<Item = Tick<'_>> {
    data.as_array().into_iter().flatten().filter_map(|o| {
        Some(Tick {
            key: o[0].as_str()?,
            label: o[1].as_str()?,
            sub: o[2].as_str().unwrap_or_default(),
            ticked: o[3] == true,
        })
    })
}

/// The open window.
pub struct Report {
    about: About,
    form: Form,
    /// It is on its way to Discord, and the page waits for it.
    sending: bool,
    /// The last sending's name.
    sent: String,
    /// Discord refused it.
    failed: bool,
    /// Someone's DM muted and the message deleted from here, so their buttons
    /// say so.
    muted: bool,
    deleted: bool,
}

/// What a click in the window does.
enum Act {
    Go(String, i64),
    Back,
    Send,
    Close,
    Tick(String, String),
    Choose(String, String),
    Ignore,
    Block,
    Mute(Id),
    DeleteMessage,
}

/// A request's name.
fn numbered() -> String {
    static REQUESTS: AtomicU64 = AtomicU64::new(1);
    format!("{REPORT}{}", REQUESTS.fetch_add(1, Ordering::Relaxed))
}

impl RustCord {
    /// "Report Message" and "Report User Profile": asks Discord for the form.
    pub(super) fn open_report(&mut self, about: About) {
        self.api_results.retain(|tag, _| !tag.starts_with(REPORT));
        let form = numbered();
        self.api(&form, Method::GET, format!("/reporting/menu/{}", about.kind()), None);
        self.report_asked = Some((form, about));
        self.report = None;
    }

    /// Discord's answers: the form, and what became of the report.
    fn report_answers(&mut self) {
        let answer = self.report_asked.as_ref().map(|(form, _)| form.clone()).and_then(|form| self.api_take(&form));
        if let (Some(answer), Some((_, about))) = (&answer, self.report_asked.take_if(|_| answer.is_some())) {
            match answer {
                Ok(v) => match Form::read(v) {
                    Some(form) => self.report = Some(Report { about, form, sending: false, sent: String::new(), failed: false, muted: false, deleted: false }),
                    None => self.toast(tr("Something went wrong. Try again."), true),
                },
                Err(e) => self.toast(trf("Couldn't load this: {e}", &[("e", e)]), true),
            }
        }
        let Some(sent) = self.report.as_ref().map(|r| r.sent.clone()).filter(|sent| !sent.is_empty()) else { return };
        if let (Some(answer), Some(r)) = (self.api_take(&sent), self.report.as_mut()) {
            r.failed = answer.is_err();
            // (A page that sent it by being shown stays.)
            let waited = std::mem::take(&mut r.sending);
            match answer {
                Ok(_) if waited => {
                    let success = r.form.success;
                    r.form.go("", success);
                }
                Ok(_) => {}
                Err(e) => log::warn!("report: not sent: {e}"),
            }
        }
    }

    fn send_report(&mut self) {
        let Some(r) = &mut self.report else { return };
        let sent = numbered();
        r.sent.clone_from(&sent);
        let (path, body) = (format!("/reporting/{}", r.about.kind()), r.form.body(&r.about));
        self.api(&sent, Method::POST, path, Some(body));
    }

    /// The report window (called every frame).
    pub fn report_ui(&mut self, ctx: &egui::Context) {
        if self.report_asked.is_none() && self.report.is_none() {
            return;
        }
        self.report_answers();
        let Some(r) = self.report.take() else { return };
        let t = self.theme.clone();
        let mut act = None;
        if !super::checks::in_front(ctx) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            act = Some(Act::Close);
        }
        let most = (ctx.screen_rect().height() * 0.95 - 180.0).max(160.0);
        let outside = super::guild_pages::modal_frame(ctx, &t, "report", WIDTH, |ui| {
            act = act.take().or(self.report_page(ui, &t, &r, most));
        });
        if outside {
            act = Some(Act::Close);
        }
        self.report = Some(r);
        self.report_act(act);
    }

    fn report_act(&mut self, act: Option<Act>) {
        let Some(r) = self.report.as_mut() else { return };
        let person = r.about.person().id;
        match act {
            None => {}
            Some(Act::Close) => self.report = None,
            Some(Act::Go(label, to)) => {
                r.failed = false;
                r.form.go(&label, to);
                if r.form.node().sends_itself {
                    self.send_report();
                }
            }
            Some(Act::Back) => {
                r.failed = false;
                r.form.back();
            }
            Some(Act::Send) => {
                (r.sending, r.failed) = (true, false);
                self.send_report();
            }
            Some(Act::Tick(key, label)) => r.form.tick(&key, &label),
            Some(Act::Choose(name, value)) => r.form.choose(&name, &value),
            Some(Act::Ignore) => self.backend.send(crate::backend::Command::Ignore { user: person, on: true, location: "web_iar_ignore_user_element" }),
            Some(Act::Block) => self.set_blocked(person, true, "ReportMenuBlockUser-iOS"),
            Some(Act::Mute(dm)) => {
                r.muted = true;
                self.mute_channel(dm, Some(super::guild_menu::MUTE_FOR_GOOD));
            }
            Some(Act::DeleteMessage) => {
                r.deleted = true;
                if let About::Message(m) = &r.about {
                    let (channel, id) = (m.channel_id, m.id);
                    self.delete_message(channel, id);
                }
            }
        }
    }

    /// The page shown: its head, what is on it, and its buttons.
    fn report_page(&self, ui: &mut Ui, t: &Theme, r: &Report, most: f32) -> Option<Act> {
        let node = r.form.node();
        let mut act = None;
        let top = ui.cursor().min;
        let inner = WIDTH - 2.0 * PAD;
        Frame::none().inner_margin(Margin { left: PAD, right: PAD, top: PAD, bottom: 0.0 }).show(ui, |ui| {
            ui.set_width(inner);
            if node.has("success") {
                let (badge, _) = ui.allocate_exact_size(vec2(inner, 88.0), Sense::hover());
                ui.painter().circle_filled(badge.center(), 32.0, rgba(61, 158, 96, 51));
                ui.painter().text(badge.center(), Align2::CENTER_CENTER, icon::CHECK, icon_font(32.0), Color32::from_rgb(61, 158, 96));
            }
            if !node.header.is_empty() {
                text(ui, t, &node.header, bold_font(20.0), t.header_primary, inner - 32.0);
                ui.add_space(8.0);
            }
            if !node.subheader.is_empty() {
                text(ui, t, &node.subheader, FontId::proportional(16.0), t.header_secondary, inner);
                ui.add_space(8.0);
            }
            if matches!(node.button, Some((Press::Submit, _))) {
                let truth = tr("By submitting this report you confirm that it is truthful and made in good faith. Please follow our [Community Guidelines](https://discord.com/guidelines) and do not submit false or duplicate reports.");
                text(ui, t, truth, FontId::proportional(14.0), t.text_normal, inner);
                ui.add_space(8.0);
            }
            if !node.info.is_empty() {
                ui.add_space(8.0);
                notice(ui, t, &node.info, "info");
                ui.add_space(8.0);
            }
        });
        if super::guild_pages::close_button(ui, t, pos2(top.x + WIDTH - 28.0, top.y + 34.0), "report") {
            act = Some(Act::Close);
        }
        super::scroll::vertical().id_salt(("report_page", r.form.at)).max_height(most).show(ui, |ui| {
            Frame::none().inner_margin(Margin { left: PAD, right: PAD, top: 8.0, bottom: 8.0 }).show(ui, |ui| {
                ui.set_width(inner);
                ui.spacing_mut().item_spacing.y = 0.0;
                act = act.take().or(self.report_elements(ui, t, r));
            });
        });
        if r.failed {
            Frame::none().inner_margin(Margin { left: PAD, right: PAD, top: 8.0, bottom: 0.0 }).show(ui, |ui| {
                ui.set_width(inner);
                notice(ui, t, tr("There was an error trying to submit this report. Please try again!"), "critical");
            });
        }
        act.or(buttons(ui, t, r))
    }

    fn report_elements(&self, ui: &mut Ui, t: &Theme, r: &Report) -> Option<Act> {
        let node = r.form.node();
        let width = ui.available_width();
        let mut act = None;
        let localized = |e: &Element| e.data["is_localized"] == true;
        if let Some(e) = node.element("text_line_resource").filter(|e| localized(e)) {
            text(ui, t, field(e, "title"), bold_font(12.0), t.text_normal, width);
            ui.add_space(8.0);
            text(ui, t, field(e, "body"), FontId::proportional(14.0), t.text_normal, width);
            ui.add_space(8.0);
            boxed(ui, t, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(field(e, "sms")).size(16.0).color(t.header_primary)).selectable(true));
            });
            ui.add_space(16.0);
        }
        if let Some(e) = node.element("text").filter(|e| localized(e)) {
            text(ui, t, field(e, "header"), bold_font(14.0), t.text_normal, width);
            ui.add_space(4.0);
            text(ui, t, field(e, "body"), FontId::proportional(16.0), t.header_secondary, width);
            ui.add_space(16.0);
        }
        match &r.about {
            About::Message(m) if node.has("message_preview") => {
                heading(ui, t, tr("Selected Message"));
                super::scroll::vertical().id_salt("report_message").max_height(240.0).show(ui, |ui| {
                    let card = self.message_card(ui, t, m, &mut Vec::new());
                    // (Only to look at: this takes the clicks meant for what is in it.)
                    ui.interact(card, egui::Id::new("report_message_cover"), Sense::click());
                });
                ui.add_space(24.0);
            }
            About::User(user, _) if node.has("user_preview") => {
                heading(ui, t, tr("Selected User"));
                boxed(ui, t, |ui| {
                    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                    let picture = Rect::from_min_size(row.min, vec2(40.0, 40.0));
                    let name = crate::streamer::name(user);
                    super::paint_avatar(ui, picture, Some(user.avatar_or_default(80)), &name);
                    let clip = ui.painter().with_clip_rect(row.intersect(ui.clip_rect()));
                    let x = picture.right() + 8.0;
                    let y = |d: f32| pos2(x, row.center().y + d);
                    clip.text(y(-10.0), Align2::LEFT_CENTER, name, bold_font(16.0), t.header_primary);
                    clip.text(y(10.0), Align2::LEFT_CENTER, crate::streamer::username(user), FontId::proportional(14.0), t.text_normal);
                });
                ui.add_space(24.0);
            }
            _ => {}
        }
        if let Some(e) = node.element("info_rows").filter(|e| localized(e)) {
            info_rows(ui, t, e);
        }
        if node.has("breadcrumbs") {
            let crumbs = r.form.crumbs();
            if !crumbs.is_empty() {
                heading(ui, t, tr("Report Category"));
                for crumb in crumbs {
                    let start = ui.cursor().min;
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(16.0);
                        text(ui, t, &crumb, FontId::proportional(16.0), t.header_secondary, width - 16.0);
                    });
                    ui.painter().circle_filled(start + vec2(5.0, 15.0), 3.0, t.text_muted);
                    ui.add_space(4.0);
                }
                ui.add_space(16.0);
            }
        }
        act = act.or(self.report_more(ui, t, r));
        if let Some(e) = node.element("checkbox") {
            for o in options(&e.data) {
                let on = r.form.picks.ticked.iter().any(|(k, _)| k == o.key);
                if tick_row(ui, t, &o, on) {
                    act = Some(Act::Tick(o.key.to_owned(), o.label.to_owned()));
                }
            }
            ui.add_space(8.0);
        }
        for e in node.elements.iter().filter(|e| e.kind == "radio_group") {
            text(ui, t, field(e, "title"), medium(16.0), t.header_primary, width);
            ui.add_space(8.0);
            for o in e.data["options"].as_array().into_iter().flatten() {
                let (Some(label), Some(value)) = (o["label"].as_str(), o["value"].as_str()) else { continue };
                if radio_row(ui, t, label, r.form.chosen(&e.name) == Some(value)) {
                    act = Some(Act::Choose(e.name.clone(), value.to_owned()));
                }
            }
            ui.add_space(8.0);
        }
        if let Some(e) = node.element("inline_notice").filter(|e| r.form.shows(e)) {
            notice(ui, t, field(e, "body"), field(e, "notice_type"));
            ui.add_space(16.0);
        }
        for (label, to) in &node.children {
            if child_row(ui, t, label, "", icon::CHEVRON) {
                act = Some(Act::Go(label.clone(), *to));
            }
        }
        let outside: Vec<&Element> = node.elements.iter().filter(|e| e.kind == "external_link" && localized(e)).collect();
        if !outside.is_empty() {
            ui.add_space(8.0);
            if !outside.iter().any(|e| e.data["is_header_hidden"] == true) {
                heading(ui, t, tr("Learn More"));
            }
            for e in outside {
                let url = field(e, "url");
                if child_row(ui, t, field(e, "link_text"), field(e, "link_description"), icon::OPEN_EXTERNAL) && url.starts_with("https://") {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
            }
        }
        act
    }

    /// "More you can do": keeping away from the person, and the message gone
    /// where you may delete it.
    fn report_more(&self, ui: &mut Ui, t: &Theme, r: &Report) -> Option<Act> {
        let node = r.form.node();
        let person = r.about.person();
        let name = crate::streamer::name(person);
        let (blocked, ignored) = self.store.shunned(person.id);
        let mut rows = Vec::new();
        if node.has("ignore_users") {
            let done = blocked || ignored;
            rows.push((trf("Ignore {username}", &[("username", &name)]), tr("Get space without letting them know").to_owned(), if done { "Ignored" } else { "Ignore" }, Look::Secondary, done, Act::Ignore));
        }
        if node.has("block_users") {
            rows.push((trf("Block {username}", &[("username", &name)]), tr("Stop seeing their messages").to_owned(), if blocked { "Blocked" } else { "Block" }, Look::Critical, blocked, Act::Block));
        }
        if node.has("mute_users") && !node.has("ignore_users") {
            let dm = self.store.channels.private().find(|c| c.kind == channel_kind::DM && c.recipients.first().is_some_and(|u| u.id == person.id)).map(|c| c.id);
            let muted = r.muted || dm.is_some_and(|dm| self.store.muted_channels.contains(&dm));
            // (Without a DM there is nothing to mute.)
            if let Some(dm) = dm {
                rows.push((trf("Mute {username}", &[("username", &name)]), tr("Stop seeing their message notifications").to_owned(), if muted { "Muted" } else { "Mute" }, Look::Secondary, muted, Act::Mute(dm)));
            }
        }
        if let About::Message(m) = &r.about {
            if node.has("delete_message") && self.can_manage_messages(m.channel_id) {
                let gone = r.deleted || self.store.message(m.channel_id, m.id).is_none();
                rows.push((tr("Delete message").to_owned(), tr("Prevents others from seeing this message").to_owned(), if gone { "Deleted" } else { "Delete" }, Look::Critical, gone, Act::DeleteMessage));
            }
        }
        if rows.is_empty() {
            return None;
        }
        heading(ui, t, tr("More you can do"));
        let mut act = None;
        for (title, about, label, look, done, does) in rows {
            boxed(ui, t, |ui| {
                let button = Button::new(look, label).size(Size::Sm).enabled(!done);
                let w = button.measure(ui);
                let room = ui.available_width() - w - 12.0;
                let title = layout(ui, t, &title, medium(16.0), t.header_primary, room);
                let about = layout(ui, t, &about, FontId::proportional(14.0), t.text_muted, room);
                let h = title.galley.size().y + 2.0 + about.galley.size().y;
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), h.max(32.0)), Sense::hover());
                let y = row.center().y - h / 2.0;
                let below = y + title.galley.size().y + 2.0;
                ui.painter().galley(pos2(row.left(), y), title.galley, t.header_primary);
                ui.painter().galley(pos2(row.left(), below), about.galley, t.text_muted);
                let place = Rect::from_center_size(pos2(row.right() - w / 2.0, row.center().y), vec2(w, 32.0));
                if button.show_at(ui, t, place, egui::Id::new(("report_more", label))).clicked() {
                    act = Some(does);
                }
            });
            ui.add_space(8.0);
        }
        ui.add_space(16.0);
        act
    }
}

impl Form {
    /// Whether a notice that belongs to a choice has its choice made.
    fn shows(&self, notice: &Element) -> bool {
        let when = &notice.data["visible_when"];
        if when.is_null() {
            return true;
        }
        let kind = when["element_type"].as_str().unwrap_or_default();
        let of = when["element_name"].as_str().or_else(|| self.node().element(kind).map(|e| e.name.as_str()));
        of.and_then(|name| self.chosen(name)) == when["value"].as_str()
    }
}

/// Back, and the page's own button, sharing the window's width.
fn buttons(ui: &mut Ui, t: &Theme, r: &Report) -> Option<Act> {
    let (node, sending) = (r.form.node(), r.sending);
    let own = node.button.filter(|(p, _)| *p != Press::Cancel);
    let back = !r.form.passed.is_empty() && !node.ends();
    let count = usize::from(back) + usize::from(own.is_some());
    if count == 0 {
        ui.add_space(PAD - 8.0);
        return None;
    }
    let mut act = None;
    let (foot, _) = ui.allocate_exact_size(vec2(WIDTH, 16.0 + 40.0 + PAD), Sense::hover());
    let w = (WIDTH - 2.0 * PAD - 8.0 * (count - 1) as f32) / count as f32;
    let place = |n: usize| Rect::from_min_size(pos2(foot.left() + PAD + n as f32 * (w + 8.0), foot.top() + 16.0), vec2(w, 40.0));
    if back && Button::secondary("Back").enabled(!sending).show_at(ui, t, place(0), egui::Id::new("report_back")).clicked() {
        act = Some(Act::Back);
    }
    if let Some((press, target)) = own {
        let button = match press {
            Press::Submit => Button::critical("Submit Report"),
            Press::Next => Button::primary("Next"),
            Press::Done | Press::Cancel => Button::primary("Done"),
        };
        let button = button.enabled(sending || !r.form.stuck()).loading(sending);
        if button.show_at(ui, t, place(count - 1), egui::Id::new("report_go")).clicked() {
            act = Some(match press {
                Press::Submit => Act::Send,
                Press::Next => Act::Go(String::new(), target),
                Press::Done | Press::Cancel => Act::Close,
            });
        }
    }
    act
}

fn field<'a>(e: &'a Element, key: &str) -> &'a str {
    e.data[key].as_str().unwrap_or_default()
}

fn heading(ui: &mut Ui, t: &Theme, label: &str) {
    text(ui, t, label, medium(12.0), t.text_normal, ui.available_width());
    ui.add_space(8.0);
}

/// Discord's outlined box around a preview or a row with a button.
fn boxed(ui: &mut Ui, t: &Theme, body: impl FnOnce(&mut Ui)) {
    let edge = Stroke::new(1.0_f32, t.border_subtle);
    Frame::none().stroke(edge).rounding(8.0).inner_margin(Margin::same(16.0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        body(ui);
    });
}

/// A notice: "info", "warn", "critical" or "positive".
fn notice(ui: &mut Ui, t: &Theme, body: &str, kind: &str) {
    let color = match kind {
        "critical" | "danger" => t.danger,
        "warn" | "warning" => Color32::from_rgb(240, 178, 50),
        "positive" => Color32::from_rgb(61, 158, 96),
        _ => t.accent,
    };
    let fill = rgba(color.r(), color.g(), color.b(), 26);
    let edge = Stroke::new(1.0_f32, rgba(color.r(), color.g(), color.b(), 128));
    Frame::none().fill(fill).stroke(edge).rounding(8.0).inner_margin(Margin::symmetric(12.0, 10.0)).show(ui, |ui| {
        let w = ui.available_width();
        ui.set_width(w);
        let start = ui.cursor().min;
        ui.painter().text(start + vec2(8.0, 9.0), Align2::CENTER_CENTER, icon::CIRCLE_INFO, icon_font(16.0), color);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(24.0);
            text(ui, t, body, FontId::proportional(14.0), t.text_normal, w - 24.0);
        });
    });
}

/// Something that can be picked and leads on.
fn child_row(ui: &mut Ui, t: &Theme, label: &str, sub: &str, glyph: &str) -> bool {
    let width = ui.available_width();
    let label = layout(ui, t, label, FontId::proportional(16.0), t.header_primary, width - 56.0);
    let sub = (!sub.is_empty()).then(|| layout(ui, t, sub, FontId::proportional(12.0), t.text_muted, width - 56.0));
    let h = label.galley.size().y + sub.as_ref().map_or(0.0, |s| 2.0 + s.galley.size().y);
    let (row, resp) = ui.allocate_exact_size(vec2(width, h + 24.0), Sense::click());
    super::a11y(&resp, egui::WidgetType::Button, label.galley.text());
    ui.painter().rect_filled(row, 8.0, if resp.hovered() { overlay(0.16) } else { overlay(0.08) });
    let (left, mut y) = (row.left() + 16.0, row.top() + 12.0);
    let used = label.galley.size().y;
    ui.painter().galley(pos2(left, y), label.galley, t.header_primary);
    if let Some(sub) = sub {
        y += used + 2.0;
        ui.painter().galley(pos2(left, y), sub.galley, t.text_muted);
    }
    ui.painter().text(pos2(row.right() - 20.0, row.center().y), Align2::CENTER_CENTER, glyph, icon_font(14.0), t.interactive_normal);
    ui.add_space(8.0);
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn tick_row(ui: &mut Ui, t: &Theme, o: &Tick, on: bool) -> bool {
    let width = ui.available_width();
    let label = layout(ui, t, o.label, FontId::proportional(16.0), t.header_primary, width - 32.0);
    let sub = (!o.sub.is_empty()).then(|| layout(ui, t, o.sub, FontId::proportional(14.0), t.text_muted, width - 32.0));
    let first = label.galley.size().y;
    let h = first + sub.as_ref().map_or(0.0, |s| 2.0 + s.galley.size().y);
    let (row, resp) = ui.allocate_exact_size(vec2(width, h + 16.0), Sense::click());
    super::a11y(&resp, egui::WidgetType::Checkbox, o.label);
    let y = row.top() + 8.0;
    paint_check(ui, t, Rect::from_center_size(pos2(row.left() + 10.0, y + first / 2.0), vec2(20.0, 20.0)), on);
    ui.painter().galley(pos2(row.left() + 32.0, y), label.galley, t.header_primary);
    if let Some(sub) = sub {
        ui.painter().galley(pos2(row.left() + 32.0, y + first + 2.0), sub.galley, t.text_muted);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// What a report comes with, a line of its own each.
fn info_rows(ui: &mut Ui, t: &Theme, e: &Element) {
    heading(ui, t, field(e, "header"));
    let rows = e.data["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
    Frame::none().fill(overlay(0.08)).rounding(8.0).inner_margin(Margin::symmetric(12.0, 0.0)).show(ui, |ui| {
        let width = ui.available_width();
        ui.set_width(width);
        for (i, row) in rows.iter().enumerate() {
            let glyph = match row["icon"].as_str().unwrap_or_default() {
                "eye_slash" => icon::EYE_SLASH,
                "microphone_warning" => icon::MIC,
                "voice" => icon::VOICE,
                _ => icon::CIRCLE_INFO,
            };
            let words = |key: &str| row[key].as_str().unwrap_or_default();
            let title = layout(ui, t, words("title"), medium(14.0), t.header_primary, width - 32.0);
            let about = layout(ui, t, words("description"), medium(12.0), t.text_muted, width - 32.0);
            let first = title.galley.size().y;
            let h = first + 2.0 + about.galley.size().y;
            let (r, _) = ui.allocate_exact_size(vec2(width, h + 24.0), Sense::hover());
            ui.painter().text(pos2(r.left() + 10.0, r.center().y), Align2::CENTER_CENTER, glyph, icon_font(20.0), t.interactive_normal);
            ui.painter().galley(pos2(r.left() + 32.0, r.top() + 12.0), title.galley, t.header_primary);
            ui.painter().galley(pos2(r.left() + 32.0, r.top() + 14.0 + first), about.galley, t.text_muted);
            if i + 1 < rows.len() {
                ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0_f32, t.border_subtle));
            }
        }
    });
    ui.add_space(8.0);
    text(ui, t, field(e, "footer"), FontId::proportional(12.0), t.text_muted, ui.available_width());
    ui.add_space(16.0);
}

/// Text laid out, and where its links lead (by their place in the galley).
struct Laid {
    galley: std::sync::Arc<egui::Galley>,
    links: Vec<(u32, String)>,
}

/// Discord's Markdown text, wrapped at `width`: links and bold words.
fn layout(ui: &Ui, t: &Theme, src: &str, font: FontId, color: Color32, width: f32) -> Laid {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    let mut links = Vec::new();
    let plain = TextFormat { font_id: font.clone(), color, ..Default::default() };
    for (i, block) in markdown::parse(src).iter().enumerate() {
        if i > 0 {
            job.append("\n", 0.0, plain.clone());
        }
        let Block::Line { inlines, .. } = block else { continue };
        for inline in inlines {
            match inline {
                Inline::Text(words, style) => {
                    let font_id = if style.bold { bold_font(font.size) } else { font.clone() };
                    job.append(words, 0.0, TextFormat { font_id, ..plain.clone() });
                }
                Inline::Link { text, url, .. } => {
                    links.push((job.sections.len() as u32, url.clone()));
                    job.append(text, 0.0, TextFormat { color: t.text_link, ..plain.clone() });
                }
                Inline::Unicode { seq, .. } => job.append(seq, 0.0, plain.clone()),
                _ => {}
            }
        }
    }
    Laid { galley: ui.fonts(|f| f.layout_job(job)), links }
}

/// [`layout`]'s text, drawn where the layout puts it. Its links open.
fn text(ui: &mut Ui, t: &Theme, src: &str, font: FontId, color: Color32, width: f32) {
    if src.is_empty() {
        return;
    }
    let Laid { galley, links } = layout(ui, t, src, font, color, width);
    let (r, resp) = ui.allocate_exact_size(galley.size(), Sense::hover());
    super::a11y(&resp, egui::WidgetType::Label, galley.text());
    for (n, (section, url)) in links.iter().enumerate() {
        let glyphs = galley.rows.iter().enumerate().flat_map(|(line, row)| row.glyphs.iter().map(move |g| (line, g)));
        let mut lines: Vec<(usize, Rect)> = Vec::new();
        for (line, g) in glyphs.filter(|(_, g)| g.section_index == *section) {
            let spot = Rect::from_min_size(r.min + g.pos.to_vec2() - vec2(0.0, g.font_ascent), vec2(g.advance_width, g.font_height));
            match lines.last_mut() {
                Some((l, rect)) if *l == line => *rect = rect.union(spot),
                _ => lines.push((line, spot)),
            }
        }
        for (line, rect) in lines {
            let link = ui.interact(rect, resp.id.with((n, line)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            if link.hovered() {
                ui.painter().hline(rect.x_range(), rect.bottom() - 1.0, Stroke::new(1.0_f32, t.text_link));
            }
            if link.clicked() && url.starts_with("https://") {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
        }
    }
    ui.painter().galley(r.min, galley, color);
}

/// A form for the demo: a few of the pages Discord's has.
pub(crate) fn demo_form(kind: &str) -> Value {
    let preview = if kind == "user" { "user_preview" } else { "message_preview" };
    let element = |kind: &str| json!({ "type": kind, "name": kind, "data": null, "should_submit_data": false });
    let submit = |id: i64, key: &str| {
        json!({
            "id": id, "key": key, "header": "Report summary", "subheader": "Review your report before you send it.", "info": null, "children": [],
            "elements": [element(preview), element("breadcrumbs")], "button": { "type": "submit", "target": 9 }, "is_auto_submit": false,
        })
    };
    json!({
        "name": kind, "variant": "demo", "version": "1.0", "postback_url": format!("/api/v9/reporting/{kind}"), "language": "en",
        "root_node_id": 1, "success_node_id": 9, "fail_node_id": 10,
        "nodes": {
            "1": {
                "id": 1, "key": "ROOT", "header": "What is wrong?", "subheader": "Pick what fits best. Your report is [anonymous](https://discord.com/safety).", "info": null,
                "children": [["Spam", 2], ["Abuse or harassment", 3], ["Something else", 4]],
                "elements": [element(preview)], "button": { "type": "cancel", "target": null },
            },
            "2": submit(2, "SPAM_SUBMIT"),
            "3": {
                "id": 3, "key": "ABUSE", "header": "Tell Discord more", "subheader": "Pick all that apply.", "info": "If someone is in danger, call your local emergency number first.", "children": [],
                "elements": [{ "type": "checkbox", "name": "abuse", "should_submit_data": true, "data": [["insult", "Insults"], ["threat", "Threats", "Against a person or a group"], ["dox", "Shares private details"]] }],
                "button": { "type": "next", "target": 5 },
            },
            "4": {
                "id": 4, "key": "ELSE", "header": "Not against the rules", "subheader": "Not everything unpleasant is against Discord's rules.", "info": null, "children": [],
                "elements": [element("ignore_users"), element("block_users"), { "type": "external_link", "name": "link", "data": { "url": "https://discord.com/guidelines", "link_text": "Community Guidelines", "link_description": "What is allowed and what isn't", "is_localized": true } }],
                "button": { "type": "done", "target": null }, "is_auto_submit": false,
            },
            "5": submit(5, "ABUSE_SUBMIT"),
            "9": {
                "id": 9, "key": "SUCCESS", "header": "Thank you for your report", "subheader": "Discord's safety team will look at it.", "info": null, "children": [],
                "elements": [element("success"), element("ignore_users"), element("block_users"), element("delete_message")],
                "button": { "type": "done", "target": null },
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form::read(&demo_form("message")).expect("a form")
    }

    fn message() -> About {
        About::Message(Box::new(Message { id: Id(7), channel_id: Id(5), ..Default::default() }))
    }

    #[test]
    fn a_report_carries_the_pages_passed_and_what_was_picked() {
        let mut f = form();
        assert_eq!((f.at, f.stuck()), (1, false));
        f.go("Abuse or harassment", 3);
        assert!(f.stuck(), "something has to be ticked");
        f.tick("threat", "Threats");
        f.tick("insult", "Insults");
        f.tick("dox", "Shares private details");
        f.tick("dox", "Shares private details");
        assert!(!f.stuck());
        f.go("", 5);
        assert_eq!(f.crumbs(), ["Abuse or harassment", "Threats, Insults"]);
        let sent = f.body(&message()).to_string();
        assert_eq!(
            sent,
            r#"{"version":"1.0","variant":"demo","language":"en","breadcrumbs":[1,3,5],"elements":{"abuse":["threat","insult"]},"channel_id":"5","message_id":"7","name":"message"}"#
        );
    }

    #[test]
    fn a_profile_is_reported_with_its_server() {
        let mut f = Form::read(&demo_form("user")).expect("a form");
        f.go("Spam", 2);
        let person = || Box::new(User { id: Id(42), ..Default::default() });
        let sent = f.body(&About::User(person(), Some(Id(6))));
        assert_eq!((&sent["guild_id"], &sent["user_id"], &sent["name"]), (&json!("6"), &json!("42"), &json!("user")));
        assert_eq!(sent["breadcrumbs"], json!([1, 2]));
        assert!(f.body(&About::User(person(), None)).get("guild_id").is_none());
    }

    #[test]
    fn going_back_brings_the_picks_back() {
        let mut f = form();
        f.go("Abuse or harassment", 3);
        f.tick("insult", "Insults");
        f.go("", 5);
        assert!(f.picks.ticked.is_empty());
        f.back();
        assert_eq!((f.at, f.picks.ticked.len()), (3, 1));
        f.back();
        f.back();
        assert_eq!((f.at, f.passed.len()), (1, 0));
    }

    #[test]
    fn pages_to_skip_are_passed_over_and_missing_ones_ignored() {
        let mut v = demo_form("message");
        v["nodes"]["3"]["elements"] = json!([{ "type": "skip", "name": "skip", "data": null }]);
        let mut f = Form::read(&v).expect("a form");
        f.go("Abuse or harassment", 3);
        assert_eq!((f.at, f.crumbs().len()), (5, 0));
        assert_eq!(f.body(&message())["breadcrumbs"], json!([1, 5]));
        f.go("", 1234);
        assert_eq!(f.at, 5);
        // Two pages that lead to each other don't hang.
        v["nodes"]["5"] = json!({ "id": 5, "elements": [{ "type": "skip" }], "button": { "type": "next", "target": 3 } });
        let mut f = Form::read(&v).expect("a form");
        f.go("Abuse or harassment", 3);
        assert!([3, 5].contains(&f.at));
    }

    #[test]
    fn boxes_ticked_beforehand_and_choices_count() {
        let mut v = demo_form("message");
        v["nodes"]["1"]["elements"] = json!([
            { "type": "checkbox", "name": "all", "require_all_options": true, "data": [["a", "A", null, true], ["b", "B"]] },
            { "type": "radio_group", "name": "who", "should_submit_data": true, "data": { "title": "Who?", "options": [{ "label": "Me", "value": "me" }] } },
            { "type": "inline_notice", "name": "n", "data": { "body": "Hello", "notice_type": "info", "visible_when": { "element_type": "radio_group", "value": "me" } } },
        ]);
        let mut f = Form::read(&v).expect("a form");
        assert_eq!(f.picks.ticked, [("a".to_owned(), "A".to_owned())]);
        assert!(f.stuck());
        f.tick("b", "B");
        assert!(f.stuck() && !f.shows(f.node().element("inline_notice").expect("a notice")));
        f.choose("who", "me");
        assert!(!f.stuck() && f.shows(f.node().element("inline_notice").expect("a notice")));
        assert_eq!(f.body(&message())["elements"], json!({ "all": ["a", "b"], "who": "me" }));
        assert!(Form::read(&json!({ "nodes": {} })).is_none());
    }
}
