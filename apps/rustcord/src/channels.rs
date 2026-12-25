//! Every channel RustCord knows. A large account has thousands in its
//! servers and a hundred that are in none (DMs, groups, message requests), and
//! those few are what is gone through again whenever a message arrives: they
//! have a list of their own.

use crate::box_map::BoxMap;
use discord::model::{Channel, Id};
use std::collections::HashSet;

#[derive(Default)]
pub struct Channels {
    all: BoxMap<Id, Channel>,
    /// The ones in no server.
    private: HashSet<Id>,
}

impl Channels {
    pub fn insert(&mut self, id: Id, channel: Channel) -> Option<Channel> {
        if channel.guild_id.is_none() {
            self.private.insert(id);
        } else {
            self.private.remove(&id);
        }
        self.all.insert(id, channel)
    }

    /// (To change anything but its server, which no channel ever leaves.)
    pub fn get_mut(&mut self, id: &Id) -> Option<&mut Channel> {
        self.all.get_mut(id)
    }

    pub fn remove(&mut self, id: &Id) -> Option<Channel> {
        self.private.remove(id);
        self.all.remove(id)
    }

    pub fn clear(&mut self) {
        self.private.clear();
        self.all.clear();
    }

    /// DMs, group DMs and message requests.
    pub fn private(&self) -> impl Iterator<Item = &Channel> {
        self.private.iter().filter_map(|id| self.all.get(id))
    }
}

/// (To look things up: what changes the list goes through the above.)
impl std::ops::Deref for Channels {
    type Target = BoxMap<Id, Channel>;

    fn deref(&self) -> &Self::Target {
        &self.all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_channels_are_listed() {
        let mut channels = Channels::default();
        let channel = |id, guild_id: Option<u64>| Channel { id: Id(id), guild_id: guild_id.map(Id), ..Default::default() };
        let listed = |channels: &Channels| {
            let mut ids: Vec<_> = channels.private().map(|c| c.id.0).collect();
            ids.sort_unstable();
            ids
        };
        for (id, guild) in [(1, None), (2, Some(9)), (3, None)] {
            channels.insert(Id(id), channel(id, guild));
        }
        assert_eq!((listed(&channels), channels.len()), (vec![1, 3], 3));
        channels.insert(Id(1), channel(1, Some(9)));
        channels.insert(Id(2), channel(2, None));
        assert_eq!(listed(&channels), [2, 3]);
        assert!(channels.remove(&Id(2)).is_some());
        assert_eq!((listed(&channels), channels.len()), (vec![3], 2));
        channels.clear();
        assert_eq!((listed(&channels), channels.is_empty()), (vec![], true));
    }
}
