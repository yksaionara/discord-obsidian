//! The voice regions nearest you, as Discord's client finds them: at each
//! gateway connection it fetches the regions' test servers, times a UDP ping to
//! each (`voice::regions`), and keeps the regions fastest first. Joining a call
//! sends them as `preferred_region`/`preferred_regions` in the voice state
//! update, and Discord starts a call whose channel has no fixed region on the
//! first. Without them Discord picked Western Europe for a caller in the Gulf,
//! where Dubai answers in 8 ms.
//!
//! Like Discord's, the test runs again only when an hour has passed or the
//! fetched list (which comes nearest by geography first) changed order, and a
//! test where nothing answered keeps the last ranking.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RETEST: Duration = Duration::from_secs(60 * 60);
/// The list is 5 regions of 5 addresses, under 1 KB.
const MAX_LIST: usize = 64 * 1024;

#[derive(Default)]
pub struct State {
    /// Region names, fastest first; empty until a test got an answer.
    ranked: Vec<String>,
    /// The fetched list's order when `ranked` was measured.
    geo: Vec<String>,
    tested: Option<Instant>,
    running: bool,
}

pub type Shared = Arc<Mutex<State>>;

/// Whether `ranked` needs measuring again, given the list just fetched.
fn due(state: &State, geo: &[String], now: Instant) -> bool {
    state.ranked.is_empty()
        || state.geo != geo
        || state
            .tested
            .is_none_or(|at| now.duration_since(at) >= RETEST)
}

/// Start a test unless one is running (from inside the runtime).
pub fn refresh(shared: &Shared) {
    {
        let Ok(mut state) = shared.lock() else { return };
        if state.running {
            return;
        }
        state.running = true;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        let regions = match fetch().await {
            Ok(regions) => regions,
            Err(e) => {
                log::warn!("voice regions: the latency list didn't load: {e}");
                Vec::new()
            }
        };
        let geo: Vec<String> = regions.iter().map(|r| r.name.clone()).collect();
        let measure =
            !regions.is_empty() && shared.lock().is_ok_and(|s| due(&s, &geo, Instant::now()));
        let ranked = if measure {
            voice::regions::rank(&regions).await
        } else {
            Vec::new()
        };
        if let Ok(mut state) = shared.lock() {
            if measure {
                if ranked.is_empty() {
                    log::warn!(
                        "voice regions: no region answered; keeping {:?}",
                        state.ranked
                    );
                } else {
                    log::info!("voice regions: preferring {ranked:?}");
                    state.ranked = ranked;
                    state.geo = geo;
                }
                state.tested = Some(Instant::now());
            }
            state.running = false;
        }
    });
}

/// Every region and how fast it answers now, for the connection popover
/// (`None`: it didn't). The ranking calls are joined with stays as it is.
pub async fn compare() -> Vec<(String, Option<Duration>)> {
    let regions = fetch().await.unwrap_or_default();
    let times = voice::regions::measure(&regions).await;
    let mut rows: Vec<_> = regions.into_iter().map(|r| r.name).zip(times).collect();
    rows.sort_by_key(|(_, rtt)| rtt.unwrap_or(Duration::MAX));
    rows
}

async fn fetch() -> Result<Vec<voice::regions::Region>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let body = client
        .get(voice::regions::LATENCY_URL)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    if body.len() > MAX_LIST {
        return Err("the list is too long".into());
    }
    let list: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(voice::regions::parse_regions(&list))
}

/// Add the preferred regions to a voice state update that joins a channel, as
/// Discord does once it has a ranking.
pub fn add_to(shared: &Shared, voice_state: &mut serde_json::Value) {
    if voice_state["channel_id"].is_null() {
        return;
    }
    let Ok(state) = shared.lock() else { return };
    if let (Some(first), Some(d)) = (state.ranked.first(), voice_state.as_object_mut()) {
        d.insert("preferred_region".into(), first.as_str().into());
        d.insert(
            "preferred_regions".into(),
            state
                .ranked
                .iter()
                .map(|r| serde_json::Value::from(r.as_str()))
                .collect(),
        );
    }
}

/// The nearest region, for a Go Live stream's `preferred_region`.
pub fn nearest(shared: &Shared) -> Option<String> {
    shared.lock().ok()?.ranked.first().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn retests_hourly_or_when_the_list_changes() {
        let now = Instant::now();
        assert!(due(&State::default(), &names(&["dubai"]), now));
        let state = State {
            ranked: names(&["dubai", "india"]),
            geo: names(&["dubai", "india"]),
            tested: Some(now),
            running: false,
        };
        assert!(!due(
            &state,
            &names(&["dubai", "india"]),
            now + Duration::from_secs(60)
        ));
        assert!(due(
            &state,
            &names(&["india", "dubai"]),
            now + Duration::from_secs(60)
        ));
        assert!(due(&state, &names(&["dubai", "india"]), now + RETEST));
    }

    #[test]
    fn joins_carry_the_ranking_and_leaves_dont() {
        let shared: Shared = Default::default();
        let mut join = json!({"guild_id": "1", "channel_id": "2", "self_mute": false});
        add_to(&shared, &mut join);
        assert!(
            join.get("preferred_regions").is_none(),
            "nothing before a ranking"
        );
        shared.lock().unwrap().ranked = names(&["dubai", "india"]);
        add_to(&shared, &mut join);
        assert_eq!(join["preferred_region"], "dubai");
        assert_eq!(join["preferred_regions"], json!(["dubai", "india"]));
        let mut leave = json!({"guild_id": "1", "channel_id": null});
        add_to(&shared, &mut leave);
        assert!(leave.get("preferred_region").is_none());
        assert_eq!(nearest(&shared).as_deref(), Some("dubai"));
    }

    /// Against Discord's own test servers (network; no account):
    /// `cargo test -p rustcord live_region_ranking -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "contacts latency.discord.media"]
    async fn live_region_ranking() {
        let regions = fetch().await.unwrap();
        println!(
            "latency list (nearest by geography first): {:?}",
            regions.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        let shared: Shared = Default::default();
        shared.lock().unwrap().ranked = voice::regions::rank(&regions).await;
        let mut join = serde_json::json!({"op": 4, "d": {"guild_id": "1", "channel_id": "2", "self_mute": false, "self_deaf": false, "self_video": false}});
        add_to(&shared, &mut join["d"]);
        println!("voice state update sent on join: {join}");
        assert!(join["d"]["preferred_region"].is_string());
    }
}
