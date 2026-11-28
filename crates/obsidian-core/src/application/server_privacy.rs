//! A Discord server's Privacy Settings, from its menu, as Discord's dialog
//! has them: Direct Messages, Message Requests, Share my activity and
//! Activity joining, each on unless the account's settings list the
//! server. They're asked for as the dialog opens and kept only while it
//! shows; a switch shows its new place at once, and Discord's answer
//! settles it.

use obsidian_discord::privacy::{ServerPrivacy, Switch};

use super::*;

/// The dialog while it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivacyDialog {
    /// The server, by its server id, and its name.
    pub server: String,
    pub name: String,
    /// The switches, once Discord's settings came.
    pub privacy: Option<ServerPrivacy>,
    /// Why they didn't come, or the last change didn't go.
    pub error: Option<String>,
    /// The switches before the change on its way, which come back if
    /// Discord doesn't take it.
    pub before: Option<ServerPrivacy>,
}

impl PrivacyDialog {
    /// Whether a switch may change: all once they came, but Message
    /// Requests while the server's members may not send DMs, as in
    /// Discord's.
    pub fn enabled(&self, switch: Switch) -> bool {
        self.privacy
            .is_some_and(|privacy| switch != Switch::MessageRequests || privacy.direct_messages)
    }
}

impl Application {
    /// Opens the dialog for a server, asking for the settings.
    pub(super) fn open_server_privacy(&mut self, server: String) -> Vec<Effect> {
        let Some(guild) = discord::parse_server(&server).map(str::to_owned) else {
            return vec![];
        };
        if !self.state.discord_online {
            return vec![];
        }
        let name = self
            .state
            .servers
            .iter()
            .find(|known| known.id == server)
            .map(|known| known.name.clone())
            .unwrap_or_default();
        self.state.server_privacy = Some(PrivacyDialog {
            server,
            name,
            privacy: None,
            error: None,
            before: None,
        });
        vec![Effect::Backend(Command::Discord(
            DiscordCommand::ServerPrivacy {
                guild,
                change: None,
            },
        ))]
    }

    /// A switch turned, showing its new place before Discord answers.
    pub(super) fn set_server_privacy(&mut self, switch: Switch, on: bool) -> Vec<Effect> {
        let Some(dialog) = &mut self.state.server_privacy else {
            return vec![];
        };
        if !dialog.enabled(switch) {
            return vec![];
        }
        let Some(guild) = discord::parse_server(&dialog.server).map(str::to_owned) else {
            return vec![];
        };
        dialog.before = dialog.privacy;
        if let Some(privacy) = &mut dialog.privacy {
            match switch {
                Switch::DirectMessages => privacy.direct_messages = on,
                Switch::MessageRequests => privacy.message_requests = on,
                Switch::Activity => privacy.activity = on,
                Switch::Joining => privacy.joining = on,
            }
        }
        dialog.error = None;
        vec![Effect::Backend(Command::Discord(
            DiscordCommand::ServerPrivacy {
                guild,
                change: Some((switch, on)),
            },
        ))]
    }

    /// Discord's settings came, or the change was taken, or why not.
    pub(super) fn server_privacy_came(
        &mut self,
        server: String,
        result: Result<ServerPrivacy, String>,
    ) {
        let Some(dialog) = self
            .state
            .server_privacy
            .as_mut()
            .filter(|dialog| dialog.server == server)
        else {
            return;
        };
        match result {
            Ok(privacy) => {
                dialog.privacy = Some(privacy);
                dialog.error = None;
                dialog.before = None;
            }
            Err(error) => {
                if let Some(before) = dialog.before.take() {
                    dialog.privacy = Some(before);
                }
                dialog.error = Some(if dialog.privacy.is_some() {
                    format!("Couldn't change your privacy settings: {error}")
                } else {
                    format!("Couldn't load your privacy settings: {error}")
                });
            }
        }
    }
}
