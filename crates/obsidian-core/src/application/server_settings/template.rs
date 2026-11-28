//! Server Template, as Discord's server settings have it: with no template,
//! its Template Title and Template Description and Generate Template; with
//! one, its Template Link to copy, the title and description to change, and
//! Sync Template while the server has changed since, then Delete Template,
//! which asks first.

use super::*;
use crate::chat::{ServerTemplate, TemplateAction};

/// The longest title and description Discord takes.
pub const TEMPLATE_NAME_LIMIT: usize = 100;
pub const TEMPLATE_DESCRIPTION_LIMIT: usize = 120;

/// Something done on Server Template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateInput {
    Name(String),
    Description(String),
    /// Generate Template, or Save Changes for one there is.
    Save,
    Sync,
    Delete,
    ConfirmDelete,
    CancelDelete,
}

/// The server's template, if it has one, and the fields as typed.
#[derive(Clone, Debug, Default)]
pub struct TemplatePage {
    pub template: Option<ServerTemplate>,
    pub name: String,
    pub description: String,
    pub deleting: bool,
    pub busy: bool,
    pub error: Option<String>,
}

impl TemplatePage {
    pub fn new(template: Option<ServerTemplate>) -> Self {
        let mut page = Self::default();
        page.take(template);
        page
    }

    fn take(&mut self, template: Option<ServerTemplate>) {
        self.name = template
            .as_ref()
            .map(|template| template.name.clone())
            .unwrap_or_default();
        self.description = template
            .as_ref()
            .map(|template| template.description.clone())
            .unwrap_or_default();
        self.template = template;
    }

    /// Whether Generate Template or Save Changes may go: a title of 1 to
    /// 100, a description of up to 120, and for a template there is, a
    /// change.
    pub fn may_save(&self) -> bool {
        let name = self.name.trim().chars().count();
        let fits = (1..=TEMPLATE_NAME_LIMIT).contains(&name)
            && self.description.trim().chars().count() <= TEMPLATE_DESCRIPTION_LIMIT;
        let changed = self.template.as_ref().is_none_or(|template| {
            template.name != self.name.trim() || template.description != self.description.trim()
        });
        !self.busy && fits && changed
    }

    pub(super) fn input(&mut self, input: TemplateInput) -> Option<TemplateAction> {
        let action = match input {
            TemplateInput::Name(name) => {
                self.name = name;
                return None;
            }
            TemplateInput::Description(description) => {
                self.description = description;
                return None;
            }
            TemplateInput::Save => {
                if !self.may_save() {
                    return None;
                }
                let (name, description) = (
                    self.name.trim().to_owned(),
                    self.description.trim().to_owned(),
                );
                match &self.template {
                    Some(template) => TemplateAction::Change {
                        code: template.code.clone(),
                        name,
                        description,
                    },
                    None => TemplateAction::Create { name, description },
                }
            }
            TemplateInput::Sync => {
                let template = self.template.as_ref().filter(|template| template.dirty)?;
                TemplateAction::Sync(template.code.clone())
            }
            TemplateInput::Delete => {
                self.template.as_ref()?;
                self.deleting = true;
                return None;
            }
            TemplateInput::CancelDelete => {
                self.deleting = false;
                return None;
            }
            TemplateInput::ConfirmDelete => {
                TemplateAction::Delete(self.template.as_ref()?.code.clone())
            }
        };
        if self.busy {
            return None;
        }
        self.busy = true;
        self.error = None;
        Some(action)
    }

    /// Discord answered with the template as it is now, none once deleted,
    /// or why the change didn't go.
    pub(super) fn changed(&mut self, result: Result<Option<ServerTemplate>, String>) {
        self.busy = false;
        self.deleting = false;
        match result {
            Ok(template) => self.take(template),
            Err(error) => self.error = Some(error),
        }
    }
}

impl Application {
    fn template_page(&mut self, server: Option<&str>) -> Option<(String, &mut TemplatePage)> {
        let settings = self
            .state
            .server_settings
            .as_mut()
            .filter(|settings| server.is_none_or(|server| settings.server == server))?;
        match settings.page.as_mut()? {
            Page::Template(page) => Some((settings.server.clone(), page)),
            _ => None,
        }
    }

    pub(in crate::application) fn template_input(&mut self, input: TemplateInput) -> Vec<Effect> {
        let Some((server, page)) = self.template_page(None) else {
            return vec![];
        };
        match page.input(input) {
            Some(action) => vec![Effect::Backend(Command::Discord(
                DiscordCommand::Template { server, action },
            ))],
            None => vec![],
        }
    }

    pub(in crate::application) fn template_changed(
        &mut self,
        server: String,
        result: Result<Option<ServerTemplate>, String>,
    ) {
        if let Some((_, page)) = self.template_page(Some(&server)) {
            page.changed(result);
        }
    }
}
