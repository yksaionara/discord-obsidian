//! A server's AutoMod rules, as AutoMod in Discord's server settings has
//! them: `GET /guilds/{id}/auto-moderation/rules` lists them, `POST` there
//! sets one up, and `PATCH` and `DELETE
//! /guilds/{id}/auto-moderation/rules/{rule}` change or delete one. See
//! <https://docs.discord.food/resources/auto-moderation>.

use serde_json::{Value, json};

/// What a rule looks for, by Discord's `trigger_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// Block Custom Words: words and phrases in messages.
    Keyword,
    /// Block Suspected Spam Content.
    Spam,
    /// Block Commonly Flagged Words: Discord's lists.
    Preset,
    /// Block Mention Spam: too many mentions in a message.
    MentionSpam,
    /// Block Words in Member Profile Names.
    MemberProfile,
}

impl Trigger {
    pub const ALL: [Trigger; 5] = [
        Trigger::Preset,
        Trigger::MentionSpam,
        Trigger::Spam,
        Trigger::Keyword,
        Trigger::MemberProfile,
    ];

    pub fn code(self) -> u64 {
        match self {
            Trigger::Keyword => 1,
            Trigger::Spam => 3,
            Trigger::Preset => 4,
            Trigger::MentionSpam => 5,
            Trigger::MemberProfile => 6,
        }
    }

    pub fn from_code(code: u64) -> Option<Self> {
        Some(match code {
            1 => Trigger::Keyword,
            3 => Trigger::Spam,
            4 => Trigger::Preset,
            5 => Trigger::MentionSpam,
            6 => Trigger::MemberProfile,
            _ => return None,
        })
    }

    /// Discord's name for a new rule of the kind, and its card's title.
    pub fn title(self) -> &'static str {
        match self {
            Trigger::Keyword => "Block Custom Words",
            Trigger::Spam => "Block Suspected Spam Content",
            Trigger::Preset => "Block Commonly Flagged Words",
            Trigger::MentionSpam => "Block Mention Spam",
            Trigger::MemberProfile => "Block Words in Member Profile Names",
        }
    }

    /// The event a rule of the kind watches: a member's profile for
    /// MemberProfile (2), else a message sent (1).
    fn event(self) -> u64 {
        if self == Trigger::MemberProfile { 2 } else { 1 }
    }
}

/// Discord's lists Block Commonly Flagged Words offers: Profanity, Sexual
/// Content and Slurs, by their `presets` code.
pub const PRESETS: [(u64, &str); 3] = [(1, "Profanity"), (2, "Sexual Content"), (3, "Slurs")];

/// A rule, with Discord's object kept so a change keeps what Discord
/// Obsidian doesn't show.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub trigger: Trigger,
    pub enabled: bool,
    pub keywords: Vec<String>,
    pub presets: Vec<u64>,
    pub mention_limit: Option<u64>,
    raw: Value,
}

impl Rule {
    pub fn parse(value: &Value) -> Option<Self> {
        let metadata = &value["trigger_metadata"];
        let strings = |key: &str| -> Vec<String> {
            metadata[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|text| text.as_str().map(str::to_owned))
                .collect()
        };
        Some(Self {
            id: value["id"].as_str()?.to_owned(),
            name: value["name"].as_str().unwrap_or_default().to_owned(),
            trigger: Trigger::from_code(value["trigger_type"].as_u64()?)?,
            enabled: value["enabled"].as_bool().unwrap_or(false),
            keywords: strings("keyword_filter"),
            presets: metadata["presets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .collect(),
            mention_limit: metadata["mention_total_limit"].as_u64(),
            raw: value.clone(),
        })
    }

    pub fn list(value: &Value) -> Vec<Self> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Self::parse)
            .collect()
    }

    /// The body that changes what the rule looks for, its trigger's
    /// metadata as it was with these in place.
    pub fn change_body(
        &self,
        keywords: &[String],
        presets: &[u64],
        mention_limit: Option<u64>,
    ) -> Value {
        let mut metadata = self.raw["trigger_metadata"].clone();
        if !metadata.is_object() {
            metadata = json!({});
        }
        match self.trigger {
            Trigger::Keyword | Trigger::MemberProfile => {
                metadata["keyword_filter"] = json!(keywords)
            }
            Trigger::Preset => metadata["presets"] = json!(presets),
            Trigger::MentionSpam => {
                if let Some(limit) = mention_limit {
                    metadata["mention_total_limit"] = json!(limit);
                }
            }
            Trigger::Spam => {}
        }
        json!({"trigger_metadata": metadata})
    }
}

/// The body of a new rule of `trigger`, as Discord's client sets one up:
/// on, blocking the message, or for a profile, the member's interactions.
pub fn create_body(
    trigger: Trigger,
    keywords: &[String],
    presets: &[u64],
    mention_limit: u64,
) -> Value {
    let metadata = match trigger {
        Trigger::Keyword | Trigger::MemberProfile => json!({"keyword_filter": keywords}),
        Trigger::Preset => json!({"presets": presets}),
        Trigger::MentionSpam => {
            json!({"mention_total_limit": mention_limit, "mention_raid_protection_enabled": true})
        }
        Trigger::Spam => json!({}),
    };
    let action = if trigger == Trigger::MemberProfile {
        json!({"type": 4, "metadata": {}})
    } else {
        json!({"type": 1, "metadata": {}})
    };
    json!({
        "name": trigger.title(),
        "event_type": trigger.event(),
        "trigger_type": trigger.code(),
        "trigger_metadata": metadata,
        "actions": [action],
        "enabled": true,
        "exempt_roles": [],
        "exempt_channels": [],
    })
}

/// Words typed one to a line or between commas, as the rule keeps them.
pub fn words(text: &str) -> Vec<String> {
    text.split([',', '\n'])
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_keeps_what_the_rule_had_beyond_it() {
        let rule = Rule::parse(&json!({
            "id": "9", "name": "Words", "trigger_type": 1, "enabled": true,
            "trigger_metadata": {"keyword_filter": ["spoiler"], "allow_list": ["ok"]},
        }))
        .unwrap();
        assert_eq!(rule.keywords, ["spoiler"]);
        let body = rule.change_body(&words("one, two\nthree"), &[], None);
        assert_eq!(
            body["trigger_metadata"]["keyword_filter"],
            json!(["one", "two", "three"])
        );
        assert_eq!(body["trigger_metadata"]["allow_list"], json!(["ok"]));
        let new = create_body(Trigger::MemberProfile, &["bad".into()], &[], 0);
        assert_eq!(new["event_type"], 2);
        assert_eq!(new["actions"][0]["type"], 4);
        assert_eq!(Rule::parse(&json!({"id": "1", "trigger_type": 2})), None);
    }
}
