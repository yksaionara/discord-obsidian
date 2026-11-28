//! A server's webhooks, as Integrations › Webhooks lists them in Discord's
//! client: `GET /guilds/{id}/webhooks`, a new one with
//! `POST /channels/{id}/webhooks` named as Discord's client names it, and
//! each changed with `PATCH /webhooks/{id}` or deleted with
//! `DELETE /webhooks/{id}`. See <https://docs.discord.food/resources/webhook>.

use serde_json::Value;

use crate::{message::snowflake_ms, ready::avatar};

/// The names Discord's client gives a new webhook, one at random.
pub const NAMES: [&str; 2] = ["Spidey Bot", "Captain Hook"];

/// A webhook, as its row shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Webhook {
    pub id: String,
    pub name: String,
    /// The channel it posts to.
    pub channel: String,
    /// Its picture, or Discord's default for its id.
    pub avatar: String,
    /// Who made it, by their name, and when.
    pub creator: Option<String>,
    pub created_ms: u64,
    /// Its address, for one that takes messages (type 1).
    pub url: Option<String>,
    /// What a channel follower (type 2) posts from: "Server #channel".
    pub source: Option<String>,
}

impl Webhook {
    pub fn parse(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let url = match (value["type"].as_u64(), value["token"].as_str()) {
            (Some(1), Some(token)) => {
                Some(format!("https://discord.com/api/webhooks/{id}/{token}"))
            }
            _ => None,
        };
        let source = value["source_guild"]["name"].as_str().map(|server| {
            match value["source_channel"]["name"].as_str() {
                Some(channel) => format!("{server} #{channel}"),
                None => server.to_owned(),
            }
        });
        let user = &value["user"];
        Some(Self {
            name: value["name"].as_str().unwrap_or_default().to_owned(),
            channel: value["channel_id"].as_str().unwrap_or_default().to_owned(),
            avatar: avatar(&id, value["avatar"].as_str()),
            creator: user["global_name"]
                .as_str()
                .or_else(|| user["username"].as_str())
                .map(str::to_owned),
            created_ms: snowflake_ms(&id),
            url,
            source,
            id,
        })
    }

    /// The webhooks of `GET /guilds/{id}/webhooks`, as Discord lists them.
    pub fn list(value: &Value) -> Vec<Self> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Self::parse)
            .collect()
    }
}

/// What Discord's client says when a new webhook isn't made, by Discord's
/// error code or status.
pub fn create_error(code: Option<u64>, status: u16) -> &'static str {
    match (code, status) {
        // TOO_MANY_WEBHOOKS
        (Some(30007), _) => "You have reached the maximum number of webhooks.",
        (_, 429) => "You're creating webhooks too quickly! Slow down.",
        _ => "An internal server error has occurred.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_webhook_has_its_address_and_a_follower_its_source() {
        let listed = Webhook::list(&json!([
            {"id": "900", "type": 1, "token": "abc", "name": "Spidey Bot", "channel_id": "11",
             "avatar": null, "user": {"id": "1", "username": "alice", "global_name": "Alice"}},
            {"id": "901", "type": 2, "name": "News", "channel_id": "11",
             "source_guild": {"id": "5", "name": "Elsewhere"}, "source_channel": {"id": "6", "name": "updates"}},
        ]));
        assert_eq!(
            listed[0].url.as_deref(),
            Some("https://discord.com/api/webhooks/900/abc")
        );
        assert_eq!(listed[0].creator.as_deref(), Some("Alice"));
        assert!(listed[0].avatar.contains("/embed/avatars/"));
        assert_eq!(listed[1].url, None);
        assert_eq!(listed[1].source.as_deref(), Some("Elsewhere #updates"));
    }
}
