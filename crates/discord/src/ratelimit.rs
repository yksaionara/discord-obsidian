//! Pacing for Discord's REST API.
//!
//! Every response says how many more requests its route may make
//! (`X-RateLimit-Remaining`) and when that count resets
//! (`X-RateLimit-Reset-After`). Requests wait for the reset instead of
//! running into a 429; a 429 holds back every request on its route, or all of
//! them for the global limit. Pages of older messages are paced on top of
//! that: scrolling back through years of history at network speed stays under
//! every per-route limit, yet looks like scraping to Discord's anti-spam,
//! which suspends accounts for it.

use reqwest::header::HeaderMap;
use reqwest::Method;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Longest hold a request waits out. Where Discord asks for more it isn't
/// sent at all: asking again early counts against the account, and a message
/// written now shouldn't go out many minutes later.
const PATIENCE: Duration = Duration::from_secs(61);
/// Longest Discord is taken at its word.
const MAX_HOLD: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a hold is when Discord doesn't say it.
const UNSAID: Duration = Duration::from_secs(60);
/// How long the answer to the first request after a hold is waited for.
const FIRST_ANSWER: Duration = Duration::from_secs(5);

/// What Discord last said about a route.
struct Route {
    remaining: u32,
    reset_at: Instant,
    /// Discord itself takes nothing more until then. (A count that only ran
    /// out here is for the next answer to correct.)
    used_up: bool,
    /// Its hold is over, and one request is out to hear what may follow.
    asking: bool,
}

impl Route {
    fn new(remaining: u32, reset_at: Instant, used_up: bool) -> Self {
        Self { remaining, reset_at, used_up, asking: false }
    }
}

/// What Discord said about the routes of one login: the next one has its own.
#[derive(Default)]
pub struct Limits {
    routes: Mutex<HashMap<String, Route>>,
    /// An answer came: whoever waits looks again.
    answered: tokio::sync::Notify,
}

/// Until when every request waits (a global 429), whoever is logged in: the
/// network in front of Discord goes by the address.
static GLOBAL_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// The route a request counts against: its method and path, with every ID
/// but the first channel, guild or webhook ID (Discord's "major parameter",
/// which gets its own limits) replaced, and without the query string.
pub fn route_key(method: &Method, path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    let mut key = String::with_capacity(path.len() + 8);
    key.push_str(method.as_str());
    let mut prev = "";
    let mut major_seen = false;
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        key.push('/');
        let is_id = seg.bytes().all(|b| b.is_ascii_digit());
        if is_id && !major_seen && matches!(prev, "channels" | "guilds" | "webhooks") {
            major_seen = true;
            key.push_str(seg);
        } else if is_id {
            key.push_str(":id");
        } else {
            key.push_str(seg);
        }
        prev = seg;
    }
    key
}

/// How long a request on `route` waits from `now` on: for the route itself or
/// for the end of a `global` hold, whichever is later.
fn hold(route: Option<&Route>, global: Option<Instant>, now: Instant) -> Duration {
    let own = route.filter(|r| r.remaining == 0).map(|r| r.reset_at);
    own.max(global).map_or(Duration::ZERO, |until| until.saturating_duration_since(now))
}

impl Limits {
    /// How long `route` must wait now; zero means go, and counts the request.
    fn reserve(&self, route: &str, now: Instant) -> Duration {
        let mut routes = self.routes.lock().unwrap();
        let wait = hold(routes.get(route), *GLOBAL_UNTIL.lock().unwrap(), now);
        if !wait.is_zero() {
            return wait;
        }
        let Some(r) = routes.get_mut(route) else { return Duration::ZERO };
        if r.reset_at <= now && r.remaining == 0 {
            // Its hold is over. One request hears what the new window allows, and
            // whoever else waited goes by that: all at once would only be the next
            // thing Discord has to slow down.
            *r = Route { asking: true, ..Route::new(0, now + FIRST_ANSWER, false) };
        } else if r.reset_at <= now {
            // Its window is over; the next response says what the new one allows.
            routes.remove(route);
        } else {
            r.remaining -= 1;
            if r.remaining == 0 {
                // (Whether more may follow is for the answer to say. Not all do.)
                r.reset_at = r.reset_at.min(now + UNSAID);
            }
        }
        Duration::ZERO
    }

    /// Wait until `route` (and the API as a whole) may take another request,
    /// and count this one against it. If that takes longer than [`PATIENCE`],
    /// how long it is still held.
    pub async fn acquire(&self, route: &str) -> Result<(), Duration> {
        let asked = Instant::now();
        let mut told = false;
        loop {
            // (From before the look on, so that no answer is missed.)
            let answered = self.answered.notified();
            let now = Instant::now();
            let delay = self.reserve(route, now);
            if delay.is_zero() {
                return Ok(());
            }
            if now + delay > asked + PATIENCE {
                log::warn!("rate limit: {route} is held for another {:.0}s, not sent", delay.as_secs_f64());
                return Err(delay);
            }
            if !std::mem::replace(&mut told, true) {
                log::info!("rate limit: holding {route} for {:.1}s", delay.as_secs_f64());
            }
            let _ = tokio::time::timeout(delay, answered).await;
        }
    }

    /// [`Limits::acquire`] for a request that is dropped rather than held
    /// back: go (and counted), or how long `route` (or the whole API) is held,
    /// counting nothing.
    pub fn try_acquire(&self, route: &str) -> Result<(), Duration> {
        let wait = self.reserve(route, Instant::now());
        if wait.is_zero() {
            Ok(())
        } else {
            Err(wait)
        }
    }

    /// How long `route` (or the whole API) is held now, counting nothing.
    pub fn held(&self, route: &str) -> Duration {
        hold(self.routes.lock().unwrap().get(route), *GLOBAL_UNTIL.lock().unwrap(), Instant::now())
    }

    /// How long Discord itself takes nothing more on `route` (or at all), as
    /// it said since a request for it was counted.
    pub fn stopped(&self, route: &str) -> Duration {
        let routes = self.routes.lock().unwrap();
        hold(routes.get(route).filter(|r| r.used_up), *GLOBAL_UNTIL.lock().unwrap(), Instant::now())
    }

    /// Remember what a response's headers say about its route. (A 429's own
    /// answer says more: see [`Limits::limited`].)
    pub fn update(&self, route: &str, headers: &HeaderMap) {
        let num = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<f64>().ok()).filter(|n| n.is_finite());
        let now = Instant::now();
        let mut routes = self.routes.lock().unwrap();
        let (Some(remaining), Some(reset_after)) = (num("x-ratelimit-remaining"), num("x-ratelimit-reset-after")) else {
            // Nothing is said. After a hold the next one goes then, still alone.
            if let Some(r) = routes.get_mut(route).filter(|r| r.asking) {
                r.reset_at = now;
                self.answered.notify_waiters();
            }
            return;
        };
        let remaining = remaining as u32;
        let reset_at = now + Duration::from_secs_f64(reset_after.clamp(0.0, MAX_HOLD.as_secs_f64()));
        // What Discord said is used up stays so until its time. The answer to
        // a request made before can put that off, but never ends it.
        if routes.get(route).is_some_and(|r| r.used_up && r.reset_at > now && (remaining > 0 || r.reset_at > reset_at)) {
            return;
        }
        // Routes whose window is over say nothing any more: drop them now and
        // then, so the map doesn't keep one per channel ever opened.
        if routes.len() >= 256 {
            routes.retain(|_, r| r.reset_at > now);
        }
        routes.insert(route.to_string(), Route::new(remaining, reset_at, remaining == 0));
        self.answered.notify_waiters();
    }

    /// Discord answered 429: hold the route (or, for the global limit, every
    /// request) for `retry_after` seconds.
    pub fn limited(&self, route: &str, retry_after: f64, global: bool) {
        let retry_after = if retry_after.is_finite() { retry_after } else { UNSAID.as_secs_f64() };
        let until = Instant::now() + Duration::from_secs_f64(retry_after.clamp(0.0, MAX_HOLD.as_secs_f64()) + 0.05);
        if global {
            let mut g = GLOBAL_UNTIL.lock().unwrap();
            *g = (*g).max(Some(until));
        } else {
            // (Of two holds the longer one counts.)
            let mut routes = self.routes.lock().unwrap();
            let reset_at = routes.get(route).filter(|r| r.used_up).map_or(until, |r| r.reset_at.max(until));
            routes.insert(route.to_string(), Route::new(0, reset_at, true));
        }
    }
}

/// A token bucket: `capacity` at once, refilled at `per_sec`. Taking from an
/// empty one reserves the next token, so callers queue up instead of racing.
struct Bucket {
    tokens: f64,
    capacity: f64,
    per_sec: f64,
    at: Instant,
}

impl Bucket {
    fn new(capacity: f64, per_sec: f64) -> Self {
        Self { tokens: capacity, capacity, per_sec, at: Instant::now() }
    }

    /// Take a token; how long to wait before using it.
    fn take(&mut self, now: Instant) -> Duration {
        let refill = now.saturating_duration_since(self.at).as_secs_f64() * self.per_sec;
        self.tokens = (self.tokens + refill).min(self.capacity) - 1.0;
        self.at = now;
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-self.tokens / self.per_sec)
        }
    }
}

/// Older-message pages, across all channels: 3 at once, then one every 2 s;
/// a long scroll back (30 pages, about 1,500 messages, within a few minutes)
/// slows to one every 10 s. Discord's own client never pages faster than a
/// person reads, so neither does this.
static HISTORY: LazyLock<Mutex<(Bucket, Bucket)>> =
    LazyLock::new(|| Mutex::new((Bucket::new(3.0, 0.5), Bucket::new(30.0, 0.1))));

/// Wait for the turn of the next page of older messages; how long that was.
pub async fn history_page() -> Duration {
    let delay = {
        let now = Instant::now();
        let mut h = HISTORY.lock().unwrap();
        let (short, long) = &mut *h;
        short.take(now).max(long.take(now))
    };
    if !delay.is_zero() {
        log::info!("history: next older page in {:.1}s", delay.as_secs_f64());
        tokio::time::sleep(delay).await;
    }
    delay
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_keys_keep_only_the_major_id() {
        assert_eq!(route_key(&Method::GET, "/channels/123/messages?limit=50&before=9"), "GET/channels/123/messages");
        assert_eq!(route_key(&Method::DELETE, "/channels/123/messages/456"), "DELETE/channels/123/messages/:id");
        assert_eq!(route_key(&Method::GET, "/users/42/profile"), "GET/users/:id/profile");
        assert_eq!(route_key(&Method::POST, "/channels/7/call/ring"), "POST/channels/7/call/ring");
    }

    #[test]
    fn bucket_bursts_then_spaces_out() {
        let t0 = Instant::now();
        let mut b = Bucket { tokens: 3.0, capacity: 3.0, per_sec: 0.5, at: t0 };
        for _ in 0..3 {
            assert!(b.take(t0).is_zero());
        }
        assert_eq!(b.take(t0), Duration::from_secs(2));
        // The next caller queues behind the one already waiting.
        assert_eq!(b.take(t0), Duration::from_secs(4));
    }

    /// Discord's headers: `remaining` more requests, a new window in `reset_after` seconds.
    fn says(remaining: u32, reset_after: u32) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining", remaining.into());
        headers.insert("x-ratelimit-reset-after", reset_after.into());
        headers
    }

    #[test]
    fn try_acquire_drops_instead_of_waiting() {
        let limits = Limits::default();
        limits.update("GET/a", &says(1, 30));
        assert!(limits.try_acquire("GET/a").is_ok());
        let held_for = limits.try_acquire("GET/a").unwrap_err();
        assert!(held_for > Duration::from_secs(25) && held_for <= Duration::from_secs(30));
        // Asking again counted nothing: still held, not "over the limit twice".
        assert!(limits.held("GET/a") > Duration::from_secs(25));
        assert_eq!(limits.held("GET/b"), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_long_hold_is_neither_cut_short_nor_waited_for() {
        let limits = Limits::default();
        limits.limited("POST/a", 600.0, false);
        let wait = limits.acquire("POST/a").await.unwrap_err();
        assert!(wait > Duration::from_secs(590) && wait <= Duration::from_secs(601), "{wait:?}");
        // Neither a shorter hold nor an answer that was on its way ends it,
        // whether that says its window is over sooner or later.
        limits.limited("POST/a", 2.0, false);
        limits.update("POST/a", &says(3, 1));
        limits.update("POST/a", &says(3, 900));
        limits.update("POST/a", &says(0, 1));
        assert!(limits.held("POST/a") > Duration::from_secs(590) && limits.held("POST/a") <= Duration::from_secs(601));
        // One that says it is used up for longer puts it off.
        limits.update("POST/a", &says(0, 900));
        assert!(limits.held("POST/a") > Duration::from_secs(890));
        // A short one is waited for, then the request goes.
        limits.limited("POST/b", 0.1, false);
        let asked = Instant::now();
        assert_eq!(limits.acquire("POST/b").await, Ok(()));
        assert!(asked.elapsed() >= Duration::from_millis(100));
    }

    /// Several of Discord's limits can share a route here: a count that ran
    /// out for one says nothing once the answer tells of another.
    #[tokio::test]
    async fn an_answer_corrects_the_count() {
        let limits = Limits::default();
        limits.update("PATCH/a", &says(1, 300));
        assert!(limits.try_acquire("PATCH/a").is_ok() && limits.try_acquire("PATCH/a").is_err());
        // (An answer without a count can't, so it isn't held to the end.)
        assert!(limits.held("PATCH/a") <= UNSAID);
        // Whoever waits for it goes as soon as it is here.
        let asked = Instant::now();
        let (went, ()) = tokio::join!(limits.acquire("PATCH/a"), async { limits.update("PATCH/a", &says(4, 300)) });
        assert!(went.is_ok() && asked.elapsed() < Duration::from_secs(5));
        // Discord's own word is another matter.
        limits.update("PATCH/a", &says(0, 300));
        limits.update("PATCH/a", &says(4, 300));
        assert!(limits.try_acquire("PATCH/a").is_err());
    }

    /// Whoever waited for the end of a hold goes one by one, or as the first
    /// one's answer says.
    #[tokio::test]
    async fn a_hold_ends_with_one_request() {
        let limits = Limits::default();
        limits.limited("POST/a", 0.05, false);
        let out = std::sync::atomic::AtomicU32::new(0);
        let go = || async {
            limits.acquire("POST/a").await.unwrap();
            out.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        };
        let is_out = || out.load(std::sync::atomic::Ordering::SeqCst);
        let answers = async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert_eq!(is_out(), 1);
            // An answer without a count lets the next one go, not all.
            limits.update("POST/a", &HeaderMap::new());
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(is_out(), 2);
            // One with a count says how many.
            limits.update("POST/a", &says(2, 1));
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(is_out(), 4);
            limits.update("POST/a", &says(5, 1));
        };
        tokio::join!(go(), go(), go(), go(), go(), answers);
        assert!(limits.stopped("POST/a").is_zero());
        limits.limited("POST/a", 30.0, false);
        assert!(limits.stopped("POST/a") > Duration::from_secs(25));
    }

    #[test]
    fn the_longer_of_two_holds_counts() {
        let now = Instant::now();
        let after = |secs| now + Duration::from_secs(secs);
        let route = |remaining| Route::new(remaining, after(600), remaining == 0);
        assert_eq!(hold(Some(&route(0)), None, now), Duration::from_secs(600));
        assert_eq!(hold(Some(&route(0)), Some(after(30)), now), Duration::from_secs(600));
        assert_eq!(hold(Some(&route(0)), Some(after(900)), now), Duration::from_secs(900));
        assert_eq!(hold(Some(&route(2)), Some(after(30)), now), Duration::from_secs(30));
        assert_eq!(hold(None, Some(after(30)), now), Duration::from_secs(30));
        assert_eq!(hold(Some(&route(2)), None, now), Duration::ZERO);
        assert_eq!(hold(Some(&route(0)), Some(after(30)), after(601)), Duration::ZERO);
    }

    #[test]
    fn exhausted_route_waits_for_its_reset() {
        let limits = Limits::default();
        let now = Instant::now();
        limits.routes.lock().unwrap().insert("GET/a".into(), Route::new(1, now + Duration::from_secs(5), false));
        assert!(limits.reserve("GET/a", now).is_zero());
        assert_eq!(limits.reserve("GET/a", now), Duration::from_secs(5));
        assert!(limits.reserve("GET/a", now + Duration::from_secs(6)).is_zero());
    }
}
