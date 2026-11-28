//! A server's Privacy Settings, as its menu opens them in Discord: whether
//! its members may send this account direct messages, whether those from
//! members it may not know go to message requests, and whether they see
//! the account's activity and may join it. The settings protobuf keeps each
//! as a list of the servers it's turned off for, in `PrivacySettings`; a
//! PATCH puts each top-level field it carries in place of the old, so a
//! change sends the whole of `privacy` from the account's settings with the
//! one server added to or taken from one list, the rest as it was.

use base64::Engine;

use crate::settings::{Field, fields, put_bytes, put_field};

/// `PreloadedUserSettings.privacy`, a `PrivacySettings`.
const PRIVACY: u64 = 8;
/// `PrivacySettings`' lists of servers, each a repeated `fixed64`:
/// `restricted_guild_ids`, whose members may not send DMs;
/// `activity_restricted_guild_ids`, which don't see the activity;
/// `activity_joining_restricted_guild_ids`, which may not join it; and
/// `message_request_restricted_guild_ids`, whose members' DMs don't go to
/// message requests.
const DMS: u64 = 3;
const ACTIVITY: u64 = 13;
const JOINING: u64 = 15;
const REQUESTS: u64 = 16;

/// What a server's members may do, as its Privacy Settings' switches show
/// it: on unless the account's settings list the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerPrivacy {
    pub direct_messages: bool,
    pub message_requests: bool,
    pub activity: bool,
    pub joining: bool,
}

/// One of the switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    DirectMessages,
    MessageRequests,
    Activity,
    Joining,
}

impl Switch {
    fn field(self) -> u64 {
        match self {
            Switch::DirectMessages => DMS,
            Switch::MessageRequests => REQUESTS,
            Switch::Activity => ACTIVITY,
            Switch::Joining => JOINING,
        }
    }
}

impl ServerPrivacy {
    pub fn get(&self, switch: Switch) -> bool {
        match switch {
            Switch::DirectMessages => self.direct_messages,
            Switch::MessageRequests => self.message_requests,
            Switch::Activity => self.activity,
            Switch::Joining => self.joining,
        }
    }
}

fn decode(encoded: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap_or_default()
}

/// The `privacy` message of decoded settings; empty without one.
fn privacy(data: &[u8]) -> &[u8] {
    fields(data)
        .filter_map(|(number, value)| match (number, value) {
            (PRIVACY, Field::Bytes(bytes)) => Some(bytes),
            _ => None,
        })
        .last()
        .unwrap_or_default()
}

/// The servers a list of `privacy` holds: packed, or one by one.
fn listed(privacy: &[u8], list: u64) -> Vec<u64> {
    let mut servers = Vec::new();
    for (number, value) in fields(privacy) {
        if number != list {
            continue;
        }
        match value {
            Field::Fixed64(server) => servers.push(server),
            Field::Bytes(packed) => servers.extend(
                packed
                    .chunks_exact(8)
                    .map(|bytes| u64::from_le_bytes(bytes.try_into().expect("eight bytes"))),
            ),
            _ => {}
        }
    }
    servers
}

/// What the account's settings, base64 as GET settings-proto/1 gives
/// them, say of `server`'s members.
pub fn read(encoded: &str, server: &str) -> ServerPrivacy {
    let data = decode(encoded);
    let privacy = privacy(&data);
    let id: u64 = server.parse().unwrap_or(0);
    let allowed = |list| !listed(privacy, list).contains(&id);
    ServerPrivacy {
        direct_messages: allowed(DMS),
        message_requests: allowed(REQUESTS),
        activity: allowed(ACTIVITY),
        joining: allowed(JOINING),
    }
}

/// Base64 settings holding the whole of `privacy` from `current`, with
/// `server` taken from `switch`'s list when `on`, or added to it.
pub fn write(current: &str, server: &str, switch: Switch, on: bool) -> String {
    let data = decode(current);
    let privacy = privacy(&data);
    let id: u64 = server.parse().unwrap_or(0);
    let list = switch.field();
    let mut servers = listed(privacy, list);
    servers.retain(|known| *known != id);
    if !on {
        servers.push(id);
    }
    let mut kept = Vec::with_capacity(privacy.len() + 8);
    for (number, value) in fields(privacy) {
        if number != list {
            put_field(&mut kept, number, &value);
        }
    }
    if !servers.is_empty() {
        let packed: Vec<u8> = servers.iter().flat_map(|id| id.to_le_bytes()).collect();
        put_bytes(&mut kept, list, &packed);
    }
    let mut settings = Vec::new();
    put_bytes(&mut settings, PRIVACY, &kept);
    base64::engine::general_purpose::STANDARD.encode(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{put_fixed64, put_varint};

    fn encoded(privacy: &[u8]) -> String {
        let mut settings = Vec::new();
        put_bytes(&mut settings, PRIVACY, privacy);
        base64::engine::general_purpose::STANDARD.encode(settings)
    }

    #[test]
    fn a_server_listed_has_its_switch_off_and_the_rest_of_privacy_stays() {
        let mut privacy = Vec::new();
        // `friend_source_flags`, field 11, which a change must keep.
        put_bytes(&mut privacy, 11, &[8, 14]);
        put_fixed64(&mut privacy, DMS, 30);
        put_fixed64(&mut privacy, DMS, 31);
        put_varint(&mut privacy, 4 << 3);
        put_varint(&mut privacy, 1);
        let current = encoded(&privacy);
        let shown = read(&current, "30");
        assert!(!shown.direct_messages);
        assert!(shown.message_requests && shown.activity && shown.joining);
        assert!(read(&current, "32").direct_messages);

        // Turned on, 30 leaves the list and 31 stays, packed; off, the
        // activity list gains it.
        let written = write(&current, "30", Switch::DirectMessages, true);
        assert!(read(&written, "30").direct_messages);
        assert!(!read(&written, "31").direct_messages);
        let data = decode(&written);
        let kept = super::privacy(&data);
        assert!(
            fields(kept)
                .any(|(number, value)| number == 11 && matches!(value, Field::Bytes(&[8, 14])))
        );
        assert!(
            fields(kept).any(|(number, value)| number == 4 && matches!(value, Field::Varint(1)))
        );
        let written = write(&written, "30", Switch::Activity, false);
        let shown = read(&written, "30");
        assert!(shown.direct_messages && !shown.activity);
    }
}
