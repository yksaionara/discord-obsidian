//! A server's template, as Server Template in Discord's server settings
//! has it: one a server may have, made from its channels, roles and
//! settings, which a link at `https://discord.new/{code}` copies into a new
//! server. `GET /guilds/{id}/templates` finds it, `POST` makes it,
//! `PATCH /guilds/{id}/templates/{code}` renames it, `PUT` there syncs it
//! with the server as it is now, and `DELETE` there deletes it. See
//! <https://docs.discord.food/resources/guild-template>.

use serde_json::Value;

/// The longest title and description Discord takes.
pub const NAME_LIMIT: usize = 100;
pub const DESCRIPTION_LIMIT: usize = 120;

/// A server's template.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Template {
    pub code: String,
    pub name: String,
    pub description: String,
    pub usage_count: u64,
    /// The server has changed since it was last synced.
    pub dirty: bool,
}

impl Template {
    pub fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            code: value["code"].as_str()?.to_owned(),
            name: value["name"].as_str().unwrap_or_default().to_owned(),
            description: value["description"].as_str().unwrap_or_default().to_owned(),
            usage_count: value["usage_count"].as_u64().unwrap_or(0),
            dirty: value["is_dirty"].as_bool().unwrap_or(false),
        })
    }

    /// The server's template from `GET /guilds/{id}/templates`, a list
    /// of at most one.
    pub fn first(value: &Value) -> Option<Self> {
        value.as_array()?.iter().find_map(Self::parse)
    }

    /// The link that copies it.
    pub fn link(&self) -> String {
        format!("https://discord.new/{}", self.code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_servers_template_has_its_link_and_says_when_its_out_of_sync() {
        let template = Template::first(&json!([
            {"code": "hgM48av5Q69A", "name": "Friends", "description": null,
             "usage_count": 3, "is_dirty": true, "source_guild_id": "10"},
        ]))
        .unwrap();
        assert_eq!(template.link(), "https://discord.new/hgM48av5Q69A");
        assert!(template.dirty && template.description.is_empty());
        assert_eq!(Template::first(&json!([])), None);
    }
}
