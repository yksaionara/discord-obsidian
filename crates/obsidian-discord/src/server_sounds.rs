//! A server's own soundboard sounds, as Soundboard in Discord's server
//! settings manages them: `GET /guilds/{id}/soundboard-sounds` lists them
//! with who added each, `POST` there adds one, its file as a base64 data
//! URI, and `PATCH` and `DELETE /guilds/{id}/soundboard-sounds/{sound}`
//! change or delete one. See <https://docs.discord.food/resources/soundboard>.

use base64::Engine;
use serde_json::{Value, json};

use crate::soundboard::{Sound, parse};

/// Sound slots by boost level, as Discord's client counts them.
pub const SLOTS: [usize; 4] = [8, 24, 36, 48];
/// The largest file Discord takes.
pub const MAX_BYTES: u64 = 512 * 1024;
/// The longest name Discord takes, and the shortest.
pub const NAME_LIMIT: usize = 32;
pub const NAME_MIN: usize = 2;

/// A server's sound, with who added it.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerSound {
    pub sound: Sound,
    pub uploader: Option<String>,
}

/// The sounds of `GET /guilds/{id}/soundboard-sounds`: `{items: [...]}`.
pub fn list(value: &Value) -> Vec<ServerSound> {
    value["items"]
        .as_array()
        .or_else(|| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let user = &item["user"];
            Some(ServerSound {
                sound: parse(item)?,
                uploader: user["global_name"]
                    .as_str()
                    .or_else(|| user["username"].as_str())
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// The type Discord takes for a file of this name: MP3 or Ogg.
pub fn mime(file_name: &str) -> Option<&'static str> {
    let lower = file_name.to_lowercase();
    if lower.ends_with(".mp3") {
        Some("audio/mpeg")
    } else if lower.ends_with(".ogg") || lower.ends_with(".oga") || lower.ends_with(".opus") {
        Some("audio/ogg")
    } else {
        None
    }
}

/// What a sound's emoji field holds: a custom emoji's id, or a Unicode
/// emoji, or nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoundEmoji {
    pub id: Option<String>,
    pub name: Option<String>,
}

/// The body of a new sound: its name, volume from 0 to 1, emoji and file.
pub fn create_body(name: &str, volume: f32, emoji: &SoundEmoji, mime: &str, bytes: &[u8]) -> Value {
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    json!({
        "name": name,
        "volume": volume.clamp(0.0, 1.0),
        "emoji_id": emoji.id,
        "emoji_name": emoji.name,
        "sound": format!("data:{mime};base64,{encoded}"),
    })
}

/// The body of a changed sound.
pub fn change_body(name: &str, volume: f32, emoji: &SoundEmoji) -> Value {
    json!({
        "name": name,
        "volume": volume.clamp(0.0, 1.0),
        "emoji_id": emoji.id,
        "emoji_name": emoji.name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_servers_sounds_come_with_who_added_them_and_go_as_data() {
        let listed = list(&json!({"items": [
            {"sound_id": "7", "name": "airhorn", "guild_id": "10", "volume": 0.5,
             "emoji_name": "📯", "user": {"id": "1", "username": "alice", "global_name": "Alice"}},
        ]}));
        assert_eq!(listed[0].sound.name, "airhorn");
        assert_eq!(listed[0].uploader.as_deref(), Some("Alice"));
        assert_eq!(mime("Horn.MP3"), Some("audio/mpeg"));
        assert_eq!(mime("horn.wav"), None);
        let body = create_body("horn", 2.0, &SoundEmoji::default(), "audio/mpeg", b"ID3");
        assert_eq!(body["sound"], "data:audio/mpeg;base64,SUQz");
        assert_eq!(body["volume"], 1.0);
    }
}
