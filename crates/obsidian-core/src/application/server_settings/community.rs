//! Community, Discovery and Apps, as Discord's server settings have them.
//! Community, off, lists what turning it on takes and sets: a verification
//! level of at least Low, media scanned for all members, and a rules and an
//! updates channel; on, its two channels and Disable Community. Discovery,
//! for a Community server, lists Discord's requirements and turns
//! Discovery on once they're met. Apps lists the server's apps, each
//! removed after asking.

use super::*;
use crate::chat::{CommunityAction, DiscoveryRequirements, ServerApp};

/// Something done on Community or Discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommunityInput {
    /// The rules or updates channel, by its Discord id.
    Rules(String),
    Updates(String),
    Enable,
    Disable,
    ConfirmDisable,
    CancelDisable,
    Discoverable(bool),
}

/// Community, or Discovery, with the server's settings as Discord sent
/// them.
#[derive(Clone, Debug, Default)]
pub struct CommunityPage {
    pub settings: GuildSettings,
    /// Discovery's requirements; none on Community.
    pub requirements: Option<DiscoveryRequirements>,
    /// The channels chosen before Community is on.
    pub rules: Option<String>,
    pub updates: Option<String>,
    /// Disable Community's question is showing.
    pub disabling: bool,
    pub busy: bool,
    pub error: Option<String>,
}

impl CommunityPage {
    pub fn new(settings: GuildSettings, requirements: Option<DiscoveryRequirements>) -> Self {
        Self {
            rules: settings.rules_channel.clone(),
            updates: settings.updates_channel.clone(),
            settings,
            requirements,
            ..Self::default()
        }
    }

    pub fn community(&self) -> bool {
        self.settings.has("COMMUNITY")
    }

    pub fn discoverable(&self) -> bool {
        self.settings.has("DISCOVERABLE")
    }

    /// Whether Enable Community may go: both channels chosen.
    pub fn may_enable(&self) -> bool {
        !self.busy && !self.community() && self.rules.is_some() && self.updates.is_some()
    }

    pub(super) fn input(&mut self, input: CommunityInput) -> Option<CommunityAction> {
        let action = match input {
            CommunityInput::Rules(channel) => {
                self.rules = Some(channel.clone());
                if !self.community() {
                    return None;
                }
                CommunityAction::Channels {
                    rules: Some(channel),
                    updates: None,
                }
            }
            CommunityInput::Updates(channel) => {
                self.updates = Some(channel.clone());
                if !self.community() {
                    return None;
                }
                CommunityAction::Channels {
                    rules: None,
                    updates: Some(channel),
                }
            }
            CommunityInput::Enable => {
                if !self.may_enable() {
                    return None;
                }
                CommunityAction::Enable {
                    rules: self.rules.clone()?,
                    updates: self.updates.clone()?,
                }
            }
            CommunityInput::Disable => {
                if self.community() {
                    self.disabling = true;
                }
                return None;
            }
            CommunityInput::CancelDisable => {
                self.disabling = false;
                return None;
            }
            CommunityInput::ConfirmDisable => {
                if !self.community() {
                    return None;
                }
                CommunityAction::Disable
            }
            CommunityInput::Discoverable(on) => {
                let may = self.community()
                    && (!on
                        || self
                            .requirements
                            .as_ref()
                            .is_some_and(|needs| needs.sufficient));
                if !may || on == self.discoverable() {
                    return None;
                }
                CommunityAction::Discoverable(on)
            }
        };
        if self.busy {
            return None;
        }
        self.busy = true;
        self.error = None;
        Some(action)
    }

    pub(super) fn changed(&mut self, result: Result<GuildSettings, String>) {
        self.busy = false;
        self.disabling = false;
        match result {
            Ok(settings) => {
                self.rules = settings.rules_channel.clone();
                self.updates = settings.updates_channel.clone();
                self.settings = settings;
            }
            Err(error) => self.error = Some(error),
        }
    }
}

/// The server's apps, as Discord sent them.
#[derive(Clone, Debug, Default)]
pub struct AppsPage {
    pub apps: Vec<ServerApp>,
    /// The app Remove asks about, by its integration's id.
    pub removing: Option<String>,
    pub busy: bool,
    pub error: Option<String>,
}

/// Something done on Apps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppInput {
    Remove(String),
    ConfirmRemove,
    CancelRemove,
}

impl AppsPage {
    pub fn new(apps: Vec<ServerApp>) -> Self {
        Self {
            apps,
            ..Self::default()
        }
    }

    pub(super) fn input(&mut self, input: AppInput) -> Option<String> {
        match input {
            AppInput::Remove(id) => {
                if self.apps.iter().any(|app| app.id == id) {
                    self.removing = Some(id);
                }
                None
            }
            AppInput::CancelRemove => {
                self.removing = None;
                None
            }
            AppInput::ConfirmRemove => {
                if self.busy {
                    return None;
                }
                let id = self.removing.clone()?;
                self.busy = true;
                self.error = None;
                Some(id)
            }
        }
    }

    pub(super) fn changed(&mut self, result: Result<Vec<ServerApp>, String>) {
        self.busy = false;
        self.removing = None;
        match result {
            Ok(apps) => self.apps = apps,
            Err(error) => self.error = Some(error),
        }
    }
}

impl Application {
    fn community_page(&mut self, server: Option<&str>) -> Option<(String, &mut CommunityPage)> {
        let settings = self
            .state
            .server_settings
            .as_mut()
            .filter(|settings| server.is_none_or(|server| settings.server == server))?;
        match settings.page.as_mut()? {
            Page::Community(page) | Page::Discovery(page) => Some((settings.server.clone(), page)),
            _ => None,
        }
    }

    fn apps_page(&mut self, server: Option<&str>) -> Option<(String, &mut AppsPage)> {
        let settings = self
            .state
            .server_settings
            .as_mut()
            .filter(|settings| server.is_none_or(|server| settings.server == server))?;
        match settings.page.as_mut()? {
            Page::Apps(page) => Some((settings.server.clone(), page)),
            _ => None,
        }
    }

    /// The server's text channels by their Discord ids and names, which
    /// Community's pickers offer.
    pub fn text_channels(&self, server: &str) -> Vec<(String, String)> {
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
                let (_, channel) = discord::parse_room(&room.id)?;
                Some((channel.to_owned(), room.name.clone()))
            })
            .collect()
    }

    pub(in crate::application) fn community_input(&mut self, input: CommunityInput) -> Vec<Effect> {
        let Some((server, page)) = self.community_page(None) else {
            return vec![];
        };
        let features = page.settings.features.clone();
        let verification = page.settings.verification_level;
        match page.input(input) {
            Some(action) => vec![Effect::Backend(Command::Discord(
                DiscordCommand::Community {
                    server,
                    action: Box::new(action),
                    features,
                    verification,
                },
            ))],
            None => vec![],
        }
    }

    pub(in crate::application) fn community_changed(
        &mut self,
        server: String,
        result: Result<GuildSettings, String>,
    ) {
        if let Some((_, page)) = self.community_page(Some(&server)) {
            page.changed(result);
        }
    }

    pub(in crate::application) fn app_input(&mut self, input: AppInput) -> Vec<Effect> {
        let Some((server, page)) = self.apps_page(None) else {
            return vec![];
        };
        match page.input(input) {
            Some(app) => vec![Effect::Backend(Command::Discord(
                DiscordCommand::RemoveApp { server, app },
            ))],
            None => vec![],
        }
    }

    pub(in crate::application) fn apps_changed(
        &mut self,
        server: String,
        result: Result<Vec<ServerApp>, String>,
    ) {
        if let Some((_, page)) = self.apps_page(Some(&server)) {
            page.changed(result);
        }
    }
}
