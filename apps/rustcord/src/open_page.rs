//! The page you have open, by its address on Discord's website. A browser says
//! with each request which page made it, and so does RustCord
//! (`discord::http::set_page`).

use crate::app::{RustCord, Screen, FAVORITES};
use crate::features::StorePage;
use crate::ui::guild_pages::GuildPage;
use discord::model::Id;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenPage {
    /// No account is signed in.
    #[default]
    None,
    Fixed(&'static str),
    /// A server's page in place of its chat.
    Server(Id, &'static str),
    /// A chat: one of a server, or a DM.
    Chat(Option<Id>, Id),
    /// A thread beside its channel.
    Thread(Id, Id, Id),
}

impl OpenPage {
    fn address(self) -> String {
        match self {
            OpenPage::None => String::new(),
            OpenPage::Fixed(path) => path.into(),
            OpenPage::Server(server, page) => format!("/channels/{server}/{page}"),
            OpenPage::Chat(Some(FAVORITES), channel) => format!("/channels/@favorites/{channel}"),
            OpenPage::Chat(Some(server), channel) => format!("/channels/{server}/{channel}"),
            OpenPage::Chat(None, channel) => format!("/channels/@me/{channel}"),
            OpenPage::Thread(server, channel, thread) => {
                format!("/channels/{server}/{channel}/threads/{thread}")
            }
        }
    }
}

impl RustCord {
    fn open_page(&self) -> OpenPage {
        let home = self.current_guild.is_none();
        if self.screen != Screen::Main {
            OpenPage::None
        } else if self.discover.is_some() {
            OpenPage::Fixed("/discovery/servers")
        } else if home && (self.friends_open || self.current_channel.is_none()) {
            OpenPage::Fixed(match self.store_page {
                _ if self.requests_open => "/message-requests",
                Some(StorePage::Nitro) => "/store",
                Some(StorePage::Shop) => "/shop",
                Some(StorePage::Quests) => "/quest-home",
                None => "/channels/@me",
            })
        } else if let Some((server, page, _)) = self.guild_pages.open.filter(|_| self.guild_page_active()) {
            let page = match page {
                GuildPage::Members => "member-safety",
                GuildPage::Boosts => "boosts",
                GuildPage::Shop => "shop",
                GuildPage::Customize => "customize-community",
                GuildPage::Browse => "channel-browser",
                GuildPage::Guide => "@home",
            };
            OpenPage::Server(server, page)
        } else {
            match (self.current_guild, self.current_channel, self.split_thread()) {
                (Some(server), Some(channel), Some(thread)) if server != FAVORITES => {
                    OpenPage::Thread(server, channel, thread)
                }
                (server, Some(channel), _) => OpenPage::Chat(server, channel),
                _ => OpenPage::Fixed("/channels/@me"),
            }
        }
    }

    /// Whichever page is open now is the one the next requests come from.
    pub fn note_open_page(&mut self) {
        let page = self.open_page();
        if page != self.page_noted {
            self.page_noted = page;
            discord::http::set_page(page.address());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_the_websites() {
        assert_eq!(OpenPage::Chat(None, Id(5)).address(), "/channels/@me/5");
        assert_eq!(OpenPage::Chat(Some(Id(3)), Id(5)).address(), "/channels/3/5");
        assert_eq!(OpenPage::Chat(Some(FAVORITES), Id(5)).address(), "/channels/@favorites/5");
        assert_eq!(OpenPage::Thread(Id(3), Id(5), Id(8)).address(), "/channels/3/5/threads/8");
        assert_eq!(OpenPage::Server(Id(3), "boosts").address(), "/channels/3/boosts");
    }
}
