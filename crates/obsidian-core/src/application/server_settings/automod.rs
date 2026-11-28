//! AutoMod, as Discord's server settings have it: a card for each kind of
//! rule, Block Commonly Flagged Words, Block Mention Spam, Block Suspected
//! Spam Content, Block Custom Words (up to six rules) and Block Words in
//! Member Profile Names. A kind with no rule offers Set Up; a rule has its
//! switch, Edit for what it looks for, and Delete, which asks first.

use super::*;
use crate::chat::{AutoModAction, AutoModRule};

/// Discord's `trigger_type`s, in the order its page shows them.
pub const AUTOMOD_KINDS: [u8; 5] = [4, 5, 3, 1, 6];
/// How many Block Custom Words rules a server may have.
pub const CUSTOM_WORD_RULES: usize = 6;
/// Discord's default and largest mention limit.
pub const MENTION_LIMIT: u64 = 20;
pub const MENTION_LIMIT_MAX: u64 = 50;

/// Something done on AutoMod.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoModInput {
    /// Set Up a rule of a kind, by its `trigger_type`.
    SetUp(u8),
    Edit(String),
    /// The words, one to a line or between commas.
    Words(String),
    /// One of Discord's lists, on or off.
    Preset(u64),
    /// The mention limit, as typed.
    Limit(String),
    Save,
    Cancel,
    Enable(String, bool),
    Delete(String),
    ConfirmDelete,
    CancelDelete,
}

/// The rule being set up or edited.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuleDraft {
    /// The rule edited; none for a new one of `trigger`.
    pub rule: Option<String>,
    pub trigger: u8,
    pub words: String,
    pub presets: Vec<u64>,
    pub limit: String,
    pub saving: bool,
    pub error: Option<String>,
}

impl RuleDraft {
    fn keywords(&self) -> Vec<String> {
        self.words
            .split([',', '\n'])
            .map(str::trim)
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn limit(&self) -> Option<u64> {
        self.limit
            .trim()
            .parse()
            .ok()
            .filter(|limit| (1..=MENTION_LIMIT_MAX).contains(limit))
    }

    /// Whether it may be saved: words for a words rule, a list for flagged
    /// words, and a limit of 1 to 50 for mention spam.
    pub fn ready(&self) -> bool {
        !self.saving
            && match self.trigger {
                1 | 6 => !self.keywords().is_empty(),
                4 => !self.presets.is_empty(),
                5 => self.limit().is_some(),
                _ => true,
            }
    }
}

/// The server's rules, as Discord sent them.
#[derive(Clone, Debug, Default)]
pub struct AutoModPage {
    pub rules: Vec<AutoModRule>,
    pub draft: Option<RuleDraft>,
    pub deleting: Option<String>,
    pub busy: bool,
    pub error: Option<String>,
}

impl AutoModPage {
    pub fn new(rules: Vec<AutoModRule>) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    /// The rules of a kind.
    pub fn of(&self, trigger: u8) -> impl Iterator<Item = &AutoModRule> {
        self.rules
            .iter()
            .filter(move |rule| rule.trigger == trigger)
    }

    /// Whether Set Up offers another rule of a kind.
    pub fn may_set_up(&self, trigger: u8) -> bool {
        let limit = if trigger == 1 { CUSTOM_WORD_RULES } else { 1 };
        !self.busy && self.of(trigger).count() < limit
    }

    fn draft_action(draft: &RuleDraft) -> AutoModAction {
        let (keywords, presets, limit) = (draft.keywords(), draft.presets.clone(), draft.limit());
        match &draft.rule {
            Some(id) => AutoModAction::Change {
                id: id.clone(),
                keywords,
                presets,
                mention_limit: limit,
            },
            None => AutoModAction::Create {
                trigger: draft.trigger,
                keywords,
                presets,
                mention_limit: limit.unwrap_or(MENTION_LIMIT),
            },
        }
    }

    pub(super) fn input(&mut self, input: AutoModInput) -> Option<AutoModAction> {
        let action = match input {
            AutoModInput::SetUp(trigger) => {
                if !AUTOMOD_KINDS.contains(&trigger) || !self.may_set_up(trigger) {
                    return None;
                }
                let draft = RuleDraft {
                    trigger,
                    presets: vec![1, 2, 3],
                    limit: MENTION_LIMIT.to_string(),
                    ..RuleDraft::default()
                };
                // Suspected spam has nothing to fill in.
                if trigger == 3 {
                    Self::draft_action(&draft)
                } else {
                    self.draft = Some(draft);
                    return None;
                }
            }
            AutoModInput::Edit(id) => {
                let rule = self.rules.iter().find(|rule| rule.id == id)?;
                if rule.trigger == 3 {
                    return None;
                }
                self.draft = Some(RuleDraft {
                    rule: Some(id),
                    trigger: rule.trigger,
                    words: rule.keywords.join(", "),
                    presets: rule.presets.clone(),
                    limit: rule.mention_limit.unwrap_or(MENTION_LIMIT).to_string(),
                    ..RuleDraft::default()
                });
                return None;
            }
            AutoModInput::Words(words) => {
                self.draft.as_mut()?.words = words;
                return None;
            }
            AutoModInput::Preset(preset) => {
                let presets = &mut self.draft.as_mut()?.presets;
                match presets.iter().position(|known| *known == preset) {
                    Some(at) => {
                        presets.remove(at);
                    }
                    None => {
                        presets.push(preset);
                        presets.sort_unstable();
                    }
                }
                return None;
            }
            AutoModInput::Limit(limit) => {
                self.draft.as_mut()?.limit = limit;
                return None;
            }
            AutoModInput::Cancel => {
                self.draft = None;
                return None;
            }
            AutoModInput::Save => {
                let draft = self.draft.as_mut().filter(|draft| draft.ready())?;
                draft.saving = true;
                draft.error = None;
                return Some(Self::draft_action(draft));
            }
            AutoModInput::Enable(id, enabled) => {
                self.rules.iter().find(|rule| rule.id == id)?;
                AutoModAction::Enable { id, enabled }
            }
            AutoModInput::Delete(id) => {
                self.rules.iter().find(|rule| rule.id == id)?;
                self.deleting = Some(id);
                return None;
            }
            AutoModInput::CancelDelete => {
                self.deleting = None;
                return None;
            }
            AutoModInput::ConfirmDelete => AutoModAction::Delete(self.deleting.clone()?),
        };
        if self.busy {
            return None;
        }
        self.busy = true;
        self.error = None;
        Some(action)
    }

    /// Discord answered with the rules as they are now, or why the change
    /// didn't go: in the dialog for its change, else on the page.
    pub(super) fn changed(&mut self, result: Result<Vec<AutoModRule>, String>) {
        self.busy = false;
        self.deleting = None;
        match result {
            Ok(rules) => {
                self.rules = rules;
                self.draft = None;
            }
            Err(error) => match self.draft.as_mut().filter(|draft| draft.saving) {
                Some(draft) => {
                    draft.saving = false;
                    draft.error = Some(error);
                }
                None => self.error = Some(error),
            },
        }
    }
}

impl Application {
    fn automod_page(&mut self, server: Option<&str>) -> Option<(String, &mut AutoModPage)> {
        let settings = self
            .state
            .server_settings
            .as_mut()
            .filter(|settings| server.is_none_or(|server| settings.server == server))?;
        match settings.page.as_mut()? {
            Page::AutoMod(page) => Some((settings.server.clone(), page)),
            _ => None,
        }
    }

    pub(in crate::application) fn automod_input(&mut self, input: AutoModInput) -> Vec<Effect> {
        let Some((server, page)) = self.automod_page(None) else {
            return vec![];
        };
        match page.input(input) {
            Some(action) => vec![Effect::Backend(Command::Discord(DiscordCommand::AutoMod {
                server,
                action: Box::new(action),
            }))],
            None => vec![],
        }
    }

    pub(in crate::application) fn automod_changed(
        &mut self,
        server: String,
        result: Result<Vec<AutoModRule>, String>,
    ) {
        if let Some((_, page)) = self.automod_page(Some(&server)) {
            page.changed(result);
        }
    }
}
