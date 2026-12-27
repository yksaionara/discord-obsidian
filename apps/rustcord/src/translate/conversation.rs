//! A viewport is the queue. Once a translation finishes, only a message
//! that's still on screen can be next. No backlog builds up while scrolling.

use super::*;
use std::collections::HashSet;

#[derive(Default)]
pub(crate) struct Conversation {
    pub channel: Option<Id>,
    pub active: bool,
    pub send: bool,
    pub language: Option<&'static str>,
    visible: Vec<Id>,
    settled: Option<Instant>,
    cache: HashMap<Id, Shown>,
    hidden: HashSet<Id>,
    busy: Option<(Id, u64)>,
    target: Option<(&'static str, bool)>,
    permits: online::Permits,
}

impl Conversation {
    pub fn leave(&mut self) {
        self.permits.hold_for(None);
        *self = Self::default();
    }

    pub fn check_engine(&mut self, online: bool) {
        if self.target.is_some_and(|(_, was)| was != online) {
            self.permits.hold_for(None);
            self.target = None;
            self.cache.clear();
            self.busy = None;
            self.permits.hold_for(self.channel.filter(|_| self.active));
        }
    }

    pub fn watching(&self, ch: Id) -> bool { self.channel == Some(ch) }
    pub fn outgoing(&self, ch: Id) -> bool { self.watching(ch) && self.send }

    pub fn toggle(&mut self, active: bool) {
        self.active = active;
        self.hidden.clear();
        self.permits.hold_for(self.channel.filter(|_| active));
        if !active {
            if let Some((id, _)) = self.busy.take() {
                self.cache.remove(&id);
            }
        }
    }

    pub(super) fn hide(&mut self, msg: Id) {
        if self.cache.contains_key(&msg) { self.hidden.insert(msg); }
    }

    pub(super) fn get(&self, msg: Id, content: &str) -> Option<(&State, bool)> {
        if !self.active || self.hidden.contains(&msg) { return None; }
        let entry = self.cache.get(&msg)?;
        if entry.source != fingerprint(content) || matches!(entry.state, State::Same(_)) { return None; }
        Some((&entry.state, entry.below))
    }

    pub(super) fn finish(&mut self, msg: Id, source: u64, state: State) {
        if self.busy != Some((msg, source)) { return; }
        if !matches!(state, State::Working | State::Downloading { .. }) {
            self.busy = None;
        }
        if let Some(entry) = self.cache.get_mut(&msg) { entry.state = state; }
    }

    pub fn ready(&mut self, ctx: &egui::Context, ids: Vec<Id>) -> bool {
        const REST: Duration = Duration::from_millis(300);
        if ids != self.visible {
            self.visible = ids;
            self.settled = Some(Instant::now());
        }
        if let Some(start) = self.settled {
            if let Some(wait) = REST.checked_sub(start.elapsed()) {
                ctx.request_repaint_after(wait);
                return false;
            }
        }
        true
    }

    pub fn detect(&mut self, store: &crate::store::Store, ch: Id) {
        if self.settled.take().is_none() { return; }
        let mut sample = String::new();
        for m in self.visible.iter().rev().filter_map(|&id| store.message(ch, id)) {
            if Some(m.author.id) == store.me_id() { continue; }
            sample.push_str(&prose(&pieces(&m.content, &[])));
            sample.push(' ');
            if sample.len() >= 2048 { break; }
        }
        if sample.trim().chars().count() >= 12 {
            self.language = guess(&sample).or(self.language);
        }
    }
}

impl Translator {
    pub(crate) fn next_visible(&mut self, ctx: &egui::Context, store: &crate::store::Store, ch: Id, settings: &rencord::PluginSettings) {
        let c = &mut self.conversation;
        if !c.active || c.busy.is_some() { return; }
        let to = tag(&settings.text("target")).unwrap_or_else(interface_language);
        let online = rencord::plugins::translate::online(settings);
        if c.target != Some((to, online)) {
            c.cache.clear();
            c.hidden.clear();
            c.target = Some((to, online));
        }
        for &id in &c.visible {
            let Some(m) = store.message(ch, id) else { continue };
            if self.shown.contains_key(&id) { continue; }
            let source = fingerprint(&m.content);
            if c.cache.get(&id).is_some_and(|e| e.source == source) { continue; }
            if c.cache.len() >= 256 {
                c.cache.retain(|id, _| c.visible.contains(id));
                c.hidden.retain(|id| c.visible.contains(id));
            }
            let prose = has_prose(&m.content, &[]);
            let state = if prose { State::Working } else { State::Same(to) };
            c.cache.insert(id, Shown { source, below: settings.bool("below"), state });
            if !prose { continue; }
            c.busy = Some((id, source));
            let job = Job {
                key: Key::Visible(id, source), text: m.content.clone(), kept: Vec::new(), context: String::new(),
                from: tag(&settings.text("source")), to, online: online.then(|| c.permits.give()),
            };
            let state = self.queue(ctx, job);
            self.conversation.finish(id, source, state);
            break;
        }
    }
}

#[test]
fn showing_an_original_survives_scroll_and_a_late_result_cannot_reopen_it() {
    let mut c = Conversation { channel: Some(Id(1)), ..Default::default() };
    c.toggle(true);
    let id = Id(2);
    let source = fingerprint("bonjour");
    c.cache.insert(id, Shown { source, below: false, state: State::Working });
    c.busy = Some((id, source));
    c.hide(id);
    c.finish(id, source, State::Done { text: "hello".into(), from: "fr" });
    assert!(c.get(id, "bonjour").is_none());
    c.toggle(false);
    c.toggle(true);
    assert!(c.get(id, "bonjour").is_some());
    assert!(c.get(id, "edited").is_none());
    c.leave();
    assert!(!c.watching(Id(1)));
}
