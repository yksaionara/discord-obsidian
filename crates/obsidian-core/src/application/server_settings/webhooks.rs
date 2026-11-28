//! Integrations › Webhooks, as Discord's server settings list them: New
//! Webhook, then each webhook, which opens to its name, its channel, Copy
//! Webhook URL and Delete Webhook. A name saves as it's committed and a
//! channel as it's picked; Discord answers with the list again.

use super::*;
use crate::chat::{ServerWebhook, WebhooksAction};

/// Something done on Webhooks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebhookInput {
    /// New Webhook, in the server's first channel that takes one.
    Create,
    /// Opens a webhook's row, by its id, or closes it when open.
    Open(String),
    /// The open webhook's name as it's typed, and committed.
    Name(String),
    SaveName,
    /// The open webhook's channel, by its Discord id.
    Channel(String),
    /// Delete Webhook asks first; the question's answer.
    Delete,
    ConfirmDelete,
    CancelDelete,
}

/// The server's webhooks, as Discord listed them.
#[derive(Clone, Debug, Default)]
pub struct WebhooksPage {
    pub webhooks: Vec<ServerWebhook>,
    /// The open row, by the webhook's id, and its name as typed.
    pub open: Option<String>,
    pub name: String,
    /// Delete Webhook's question is showing.
    pub deleting: bool,
    /// A change is on its way, and why the last didn't go.
    pub busy: bool,
    pub error: Option<String>,
}

impl WebhooksPage {
    pub fn new(webhooks: Vec<ServerWebhook>) -> Self {
        Self {
            webhooks,
            ..Self::default()
        }
    }

    /// The open webhook.
    pub fn opened(&self) -> Option<&ServerWebhook> {
        let open = self.open.as_deref()?;
        self.webhooks.iter().find(|webhook| webhook.id == open)
    }

    /// What `input` asks of Discord, if anything; `channel` is where New
    /// Webhook makes one.
    pub(super) fn input(
        &mut self,
        input: WebhookInput,
        channel: Option<String>,
    ) -> Option<WebhooksAction> {
        if self.busy && !matches!(input, WebhookInput::Name(_) | WebhookInput::CancelDelete) {
            return None;
        }
        let action = match input {
            WebhookInput::Create => WebhooksAction::Create { channel: channel? },
            WebhookInput::Open(id) => {
                self.deleting = false;
                if self.open.as_deref() == Some(&id) {
                    self.open = None;
                } else {
                    self.name = self
                        .webhooks
                        .iter()
                        .find(|webhook| webhook.id == id)?
                        .name
                        .clone();
                    self.open = Some(id);
                }
                return None;
            }
            WebhookInput::Name(name) => {
                self.name = name;
                return None;
            }
            WebhookInput::SaveName => {
                let webhook = self.opened()?;
                let name = self.name.trim();
                // Discord takes 1 to 80 characters.
                if name.is_empty() || name.chars().count() > 80 || name == webhook.name {
                    return None;
                }
                WebhooksAction::Change {
                    id: webhook.id.clone(),
                    name: Some(name.to_owned()),
                    channel: None,
                }
            }
            WebhookInput::Channel(channel) => {
                let webhook = self.opened()?;
                if channel == webhook.channel {
                    return None;
                }
                WebhooksAction::Change {
                    id: webhook.id.clone(),
                    name: None,
                    channel: Some(channel),
                }
            }
            WebhookInput::Delete => {
                self.opened()?;
                self.deleting = true;
                return None;
            }
            WebhookInput::CancelDelete => {
                self.deleting = false;
                return None;
            }
            WebhookInput::ConfirmDelete => {
                let id = self.opened()?.id.clone();
                WebhooksAction::Delete(id)
            }
        };
        self.busy = true;
        self.error = None;
        Some(action)
    }

    /// Discord answered a change with the list again, or why not; a new
    /// webhook opens, as in Discord's client.
    pub(super) fn changed(&mut self, result: Result<Vec<ServerWebhook>, String>, made: bool) {
        self.busy = false;
        match result {
            Ok(webhooks) => {
                if made
                    && let Some(new) = webhooks
                        .iter()
                        .filter(|webhook| !self.webhooks.iter().any(|old| old.id == webhook.id))
                        .max_by_key(|webhook| webhook.created_ms)
                {
                    self.open = Some(new.id.clone());
                    self.name = new.name.clone();
                }
                self.webhooks = webhooks;
                if self.opened().is_none() {
                    self.open = None;
                }
                self.deleting = false;
            }
            Err(error) => {
                self.error = Some(error);
                self.deleting = false;
            }
        }
    }
}

impl Application {
    /// The open Webhooks, with its server.
    fn webhooks_page(&mut self, server: Option<&str>) -> Option<(String, &mut WebhooksPage)> {
        let settings = self
            .state
            .server_settings
            .as_mut()
            .filter(|settings| server.is_none_or(|server| settings.server == server))?;
        match settings.page.as_mut()? {
            Page::Webhooks(page) => Some((settings.server.clone(), page)),
            _ => None,
        }
    }

    /// The text channels of a server a webhook may post to, by their
    /// Discord ids, with their names, in the channel list's order.
    pub fn webhook_channels(&self, server: &str) -> Vec<(String, String)> {
        let Some(server) = self.state.servers.iter().find(|known| known.id == server) else {
            return vec![];
        };
        server
            .channels
            .iter()
            .filter_map(|room| {
                let room = self.state.rooms.iter().find(|listed| listed.id == *room)?;
                if room.voice || room.parent.is_some() || room.forum {
                    return None;
                }
                if !self.may(&room.id, Permission::ManageWebhooks) {
                    return None;
                }
                let (_, channel) = discord::parse_room(&room.id)?;
                Some((channel.to_owned(), room.name.clone()))
            })
            .collect()
    }

    /// The first of them, where New Webhook makes one.
    fn webhook_channel(&self, server: &str) -> Option<String> {
        self.webhook_channels(server)
            .into_iter()
            .next()
            .map(|(channel, _)| channel)
    }

    pub(in crate::application) fn webhook_input(&mut self, input: WebhookInput) -> Vec<Effect> {
        let server = match &self.state.server_settings {
            Some(settings) => settings.server.clone(),
            None => return vec![],
        };
        let channel = matches!(input, WebhookInput::Create)
            .then(|| self.webhook_channel(&server))
            .flatten();
        let Some((server, page)) = self.webhooks_page(None) else {
            return vec![];
        };
        match page.input(input, channel) {
            Some(action) => vec![Effect::Backend(Command::Discord(
                DiscordCommand::Webhooks { server, action },
            ))],
            None => vec![],
        }
    }

    /// A server's webhooks or apps changed elsewhere: its open Webhooks
    /// or Apps asks again, unless its own change is on its way, whose
    /// answer is the list.
    pub(in crate::application) fn server_list_changed(
        &mut self,
        server: &str,
        webhooks: bool,
    ) -> Vec<Effect> {
        let Some(settings) = self
            .state
            .server_settings
            .as_ref()
            .filter(|settings| settings.server == server)
        else {
            return vec![];
        };
        match &settings.page {
            Some(Page::Webhooks(page)) if webhooks && !page.busy => {
                vec![Effect::Backend(Command::Discord(
                    DiscordCommand::Webhooks {
                        server: server.to_owned(),
                        action: WebhooksAction::Reload,
                    },
                ))]
            }
            Some(Page::Apps(page)) if !webhooks && !page.busy => {
                load(server.to_owned(), SettingsSection::Apps)
            }
            _ => vec![],
        }
    }

    pub(in crate::application) fn webhooks_changed(
        &mut self,
        server: String,
        made: bool,
        result: Result<Vec<ServerWebhook>, String>,
    ) {
        if let Some((_, page)) = self.webhooks_page(Some(&server)) {
            page.changed(result, made);
        }
    }
}
