//! Spotify through its Web API, with the access token Discord keeps for this
//! account's Spotify connection, which Discord's own Listen Along uses: what
//! this account's Spotify plays, its controls, and playing someone else's
//! song from where they are in it. Nothing plays in Discord Obsidian; Spotify
//! plays on whichever of the account's devices it's open on.
//!
//! The token is asked of Discord once and kept for 45 minutes of the hour it
//! lasts, so the controls add almost nothing to Discord's traffic.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

use crate::{api::Api, client};

/// How long a token is used: Spotify's last an hour.
const TOKEN_FOR: Duration = Duration::from_secs(45 * 60);

/// Discord's token for the Spotify connection, and when it came.
#[derive(Default)]
pub(crate) struct TokenCache(Mutex<Option<(String, Instant)>>);

impl TokenCache {
    fn get(&self) -> Option<String> {
        let kept = self.0.lock().ok()?;
        let (token, at) = kept.as_ref()?;
        (at.elapsed() < TOKEN_FOR).then(|| token.clone())
    }

    fn set(&self, token: Option<String>) {
        if let Ok(mut kept) = self.0.lock() {
            *kept = token.map(|token| (token, Instant::now()));
        }
    }
}

/// Something for this account's Spotify to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Play,
    Pause,
    Next,
    Previous,
    /// Go to this many milliseconds into the song.
    Seek(u64),
}

/// What this account's Spotify plays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Player {
    pub playing: bool,
    pub track: String,
    /// Its artists, or an episode's show.
    pub artists: String,
    /// The address of its cover, the one nearest 64 pixels wide.
    pub art: Option<String>,
    pub progress_ms: u64,
    pub duration_ms: u64,
    /// The device it plays on, such as "DESKTOP-ABC" or "iPhone".
    pub device: Option<String>,
    /// Its page on open.spotify.com.
    pub link: Option<String>,
}

/// The Web API's base: Spotify's, or the test server's.
fn base() -> String {
    match client::test_server() {
        Some(server) => format!("{server}/spotify/v1"),
        None => "https://api.spotify.com/v1".to_owned(),
    }
}

/// A Spotify track id, such as `6kkwzB6hXLIONkEk9JciA6`: letters and digits.
pub fn track_id(link: &str) -> Option<&str> {
    let id = link
        .strip_prefix("https://open.spotify.com/track/")?
        .split(['?', '/'])
        .next()?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())).then_some(id)
}

/// The player in an answer from `/me/player`; none when nothing plays.
pub fn player(value: &Value) -> Option<Player> {
    let item = &value["item"];
    if !item.is_object() {
        return None;
    }
    let artists = item["artists"]
        .as_array()
        .map(|artists| {
            artists
                .iter()
                .filter_map(|artist| artist["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|artists| !artists.is_empty())
        .or_else(|| item["show"]["name"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let art = item["album"]["images"]
        .as_array()
        .or_else(|| item["images"].as_array())
        .and_then(|images| {
            images
                .iter()
                .filter_map(|image| {
                    Some((image["width"].as_u64().unwrap_or(0), image["url"].as_str()?))
                })
                .min_by_key(|(width, _)| width.abs_diff(64))
                .map(|(_, url)| url.to_owned())
        });
    Some(Player {
        playing: value["is_playing"].as_bool().unwrap_or(false),
        track: item["name"].as_str().unwrap_or_default().to_owned(),
        artists,
        art,
        progress_ms: value["progress_ms"].as_u64().unwrap_or(0),
        duration_ms: item["duration_ms"].as_u64().unwrap_or(0),
        device: value["device"]["name"].as_str().map(str::to_owned),
        link: item["external_urls"]["spotify"].as_str().map(str::to_owned),
    })
}

/// What Spotify's refusal means, from its status and `error.reason`.
fn refusal(status: StatusCode, body: &Value) -> anyhow::Error {
    let reason = body["error"]["reason"].as_str().unwrap_or_default();
    match (status, reason) {
        (StatusCode::NOT_FOUND, _) | (_, "NO_ACTIVE_DEVICE") => {
            anyhow!("Open Spotify on one of your devices first.")
        }
        (StatusCode::FORBIDDEN, _) | (_, "PREMIUM_REQUIRED") => {
            anyhow!("Spotify lets only Premium accounts be controlled.")
        }
        _ => anyhow!("Spotify refused ({status})."),
    }
}

impl Api {
    /// Discord's token for this account's Spotify connection, kept for
    /// [`TOKEN_FOR`].
    async fn spotify_token(&self) -> Result<String> {
        if let Some(token) = self.spotify.get() {
            return Ok(token);
        }
        let connections = self.connections().await?;
        let spotify = connections
            .as_array()
            .and_then(|all| {
                all.iter().find(|connection| {
                    connection["type"] == "spotify" && connection["revoked"] != true
                })
            })
            .ok_or_else(|| anyhow!("Connect Spotify to your Discord account first."))?;
        let id = spotify["id"]
            .as_str()
            .ok_or_else(|| anyhow!("Discord's Spotify connection has no id."))?;
        let token = self
            .connection_token("spotify", id)
            .await?
            .ok_or_else(|| anyhow!("Discord gave no Spotify token. Connect Spotify again."))?;
        self.spotify.set(Some(token.clone()));
        Ok(token)
    }

    /// One call to Spotify's Web API, under `/me/player`: its status and
    /// answer. A token that ran out is asked for again once.
    async fn spotify_call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value)> {
        let url = format!("{}/me/player{path}", base());
        for attempt in 0..2 {
            let token = self.spotify_token().await?;
            let mut request = self
                .plain()
                .request(method.clone(), &url)
                .bearer_auth(token);
            request = match body {
                Some(body) => request
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(body.to_string()),
                None if method != Method::GET => request.header(header::CONTENT_LENGTH, "0"),
                None => request,
            };
            let response = request
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(|_| anyhow!("Can't reach Spotify."))?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                self.spotify.set(None);
                continue;
            }
            let bytes = response.bytes().await.unwrap_or_default();
            let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Ok((status, value));
        }
        bail!("Spotify turned down Discord's token. Connect Spotify again.")
    }

    /// What this account's Spotify plays; none when nothing does.
    pub async fn spotify_player(&self) -> Result<Option<Player>> {
        let (status, value) = self.spotify_call(Method::GET, "", None).await?;
        match status {
            StatusCode::NO_CONTENT => Ok(None),
            status if status.is_success() => Ok(player(&value)),
            status => Err(refusal(status, &value)),
        }
    }

    /// Tells this account's Spotify to play, pause, skip or seek.
    pub async fn spotify_control(&self, control: Control) -> Result<()> {
        let (method, path) = match control {
            Control::Play => (Method::PUT, "/play".to_owned()),
            Control::Pause => (Method::PUT, "/pause".to_owned()),
            Control::Next => (Method::POST, "/next".to_owned()),
            Control::Previous => (Method::POST, "/previous".to_owned()),
            Control::Seek(at) => (Method::PUT, format!("/seek?position_ms={at}")),
        };
        let (status, value) = self.spotify_call(method, &path, None).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(refusal(status, &value))
        }
    }

    /// Listen Along: plays a Spotify track on this account's Spotify from
    /// `position_ms` in.
    pub async fn spotify_play(&self, track: &str, position_ms: u64) -> Result<()> {
        let body = json!({
            "uris": [format!("spotify:track:{track}")],
            "position_ms": position_ms,
        });
        let (status, value) = self.spotify_call(Method::PUT, "/play", Some(&body)).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(refusal(status, &value))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_track_id_from_its_page() {
        assert_eq!(
            track_id("https://open.spotify.com/track/6kkwzB6hXLIONkEk9JciA6"),
            Some("6kkwzB6hXLIONkEk9JciA6")
        );
        assert_eq!(
            track_id("https://open.spotify.com/track/6kkwzB6hXLIONkEk9JciA6?si=1"),
            Some("6kkwzB6hXLIONkEk9JciA6")
        );
        assert_eq!(
            track_id("https://open.spotify.com/episode/4rOoJ6Egrf8K2IrywzwOMk"),
            None
        );
        assert_eq!(track_id("https://open.spotify.com/track/../x"), None);
    }

    #[test]
    fn reads_what_plays() {
        let value = json!({
            "is_playing": true,
            "progress_ms": 61000,
            "device": {"name": "Desk"},
            "item": {
                "name": "Song",
                "duration_ms": 200000,
                "artists": [{"name": "One"}, {"name": "Two"}],
                "album": {"images": [
                    {"url": "https://i.scdn.co/640", "width": 640},
                    {"url": "https://i.scdn.co/64", "width": 64}
                ]},
                "external_urls": {"spotify": "https://open.spotify.com/track/abc"}
            }
        });
        let player = player(&value).unwrap();
        assert!(player.playing);
        assert_eq!(player.track, "Song");
        assert_eq!(player.artists, "One, Two");
        assert_eq!(player.art.as_deref(), Some("https://i.scdn.co/64"));
        assert_eq!((player.progress_ms, player.duration_ms), (61000, 200000));
        assert_eq!(player.device.as_deref(), Some("Desk"));
        assert!(super::player(&json!({"item": null})).is_none());
    }

    #[test]
    fn says_why_spotify_refused() {
        let no_device = refusal(StatusCode::NOT_FOUND, &Value::Null).to_string();
        assert!(no_device.contains("Open Spotify"));
        let premium = refusal(
            StatusCode::FORBIDDEN,
            &json!({"error": {"reason": "PREMIUM_REQUIRED"}}),
        )
        .to_string();
        assert!(premium.contains("Premium"));
    }
}
