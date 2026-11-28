//! A server's Community and Discovery, as Discord's server settings turn
//! them on: Community takes a rules channel and an updates channel, a
//! verification level of at least Low and media scanned for all members,
//! all in one `PATCH /guilds/{id}` with `COMMUNITY` among its features;
//! Discovery then adds `DISCOVERABLE` once
//! `GET /guilds/{id}/discovery-requirements` says the server qualifies. And
//! the apps a server has: `GET /guilds/{id}/integrations`, each removed with
//! `DELETE /guilds/{id}/integrations/{id}`. See
//! <https://docs.discord.food/resources/guild> and
//! <https://docs.discord.food/resources/integration>.

use serde_json::{Value, json};

pub const COMMUNITY: &str = "COMMUNITY";
pub const DISCOVERABLE: &str = "DISCOVERABLE";

/// The body that turns Community on, keeping the server's other features
/// and raising its safety settings to what Community takes.
pub fn enable_body(
    features: &[String],
    verification_level: u8,
    rules: &str,
    updates: &str,
) -> Value {
    let mut features: Vec<&str> = features.iter().map(String::as_str).collect();
    if !features.contains(&COMMUNITY) {
        features.push(COMMUNITY);
    }
    json!({
        "features": features,
        "verification_level": verification_level.max(1),
        "explicit_content_filter": 2,
        "rules_channel_id": rules,
        "public_updates_channel_id": updates,
    })
}

/// The body that turns Community off, and Discovery with it, as Discord's
/// client does.
pub fn disable_body(features: &[String]) -> Value {
    let kept: Vec<&str> = features
        .iter()
        .map(String::as_str)
        .filter(|feature| ![COMMUNITY, DISCOVERABLE, "WELCOME_SCREEN_ENABLED"].contains(feature))
        .collect();
    json!({
        "features": kept,
        "rules_channel_id": null,
        "public_updates_channel_id": null,
    })
}

/// The body that turns Discovery on or off.
pub fn discoverable_body(features: &[String], on: bool) -> Value {
    let mut kept: Vec<&str> = features
        .iter()
        .map(String::as_str)
        .filter(|feature| *feature != DISCOVERABLE)
        .collect();
    if on {
        kept.push(DISCOVERABLE);
    }
    json!({"features": kept})
}

/// What Discovery takes, and whether the server has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Requirements {
    pub sufficient: bool,
    pub size: bool,
    pub minimum_size: u64,
    pub age: bool,
    pub minimum_age_weeks: u64,
    pub safe_environment: bool,
    pub healthy: bool,
    pub valid_rules_channel: bool,
}

impl Requirements {
    pub fn parse(value: &Value) -> Self {
        let yes = |key: &str| value[key].as_bool().unwrap_or(false);
        Self {
            sufficient: yes("sufficient"),
            size: yes("size"),
            minimum_size: value["minimum_size"].as_u64().unwrap_or(1000),
            age: yes("age"),
            minimum_age_weeks: value["minimum_age"].as_u64().unwrap_or(56) / 7,
            safe_environment: yes("safe_environment"),
            // Pending counts as healthy until Discord says otherwise.
            healthy: yes("healthy") || yes("health_score_pending"),
            valid_rules_channel: yes("valid_rules_channel"),
        }
    }
}

/// An app in a server, as Integrations lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct App {
    /// The integration's id, which removing it takes.
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    /// Who added it.
    pub added_by: Option<String>,
}

impl App {
    /// The apps of `GET /guilds/{id}/integrations`: Discord's own kind,
    /// leaving out Twitch and YouTube links.
    pub fn list(value: &Value) -> Vec<Self> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter(|integration| integration["type"] == "discord")
            .filter_map(|integration| {
                let application = &integration["application"];
                let app_id = application["id"].as_str();
                let user = &integration["user"];
                Some(Self {
                    id: integration["id"].as_str()?.to_owned(),
                    name: application["name"]
                        .as_str()
                        .or_else(|| integration["name"].as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    icon: app_id.zip(application["icon"].as_str()).map(|(id, hash)| {
                        format!("{}/app-icons/{id}/{hash}.png?size=64", crate::ready::cdn())
                    }),
                    added_by: user["global_name"]
                        .as_str()
                        .or_else(|| user["username"].as_str())
                        .map(str::to_owned),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn community_keeps_the_other_features_and_off_takes_discovery_too() {
        let features = vec!["NEWS".to_owned()];
        let body = enable_body(&features, 0, "1", "2");
        assert_eq!(body["features"], json!(["NEWS", "COMMUNITY"]));
        assert_eq!(body["verification_level"], 1);
        assert_eq!(body["explicit_content_filter"], 2);
        let on = vec![
            "NEWS".to_owned(),
            "COMMUNITY".to_owned(),
            "DISCOVERABLE".to_owned(),
        ];
        assert_eq!(disable_body(&on)["features"], json!(["NEWS"]));
        assert_eq!(
            discoverable_body(&on, false)["features"],
            json!(["NEWS", "COMMUNITY"])
        );
    }

    #[test]
    fn integrations_list_discords_apps() {
        let apps = App::list(&json!([
            {"id": "5", "type": "discord", "name": "Helper",
             "application": {"id": "100", "name": "Helper", "icon": "abc"},
             "user": {"id": "1", "username": "alice", "global_name": "Alice"}},
            {"id": "6", "type": "twitch", "name": "stream"},
        ]));
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].added_by.as_deref(), Some("Alice"));
        assert!(
            apps[0]
                .icon
                .as_deref()
                .unwrap()
                .contains("/app-icons/100/abc.png")
        );
        let needs = Requirements::parse(&json!({"sufficient": false, "size": false,
                                                "minimum_size": 1000, "minimum_age": 56}));
        assert_eq!(needs.minimum_age_weeks, 8);
    }
}
