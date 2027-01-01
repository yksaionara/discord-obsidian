//! Discord Rich Presence over local IPC: what games use to show "Playing …"
//! with their art, details and elapsed time.
//!
//! RustCord serves Discord's `\\.\pipe\discord-ipc-N` pipe the way the desktop
//! app (and Vesktop's arRPC) does. A game connects, says hello with its
//! application ID, gets READY with your user, and sends SET_ACTIVITY; the
//! activity goes into your presence next to your status and custom status. The
//! first free pipe is used, so with the official app open, games keep talking
//! to it.
//!
//! Nothing is served before your account is in: READY must carry your user,
//! and Discord's Social SDK (`discord_partner_sdk.dll`, in the Riot Client and
//! VALORANT) kills its whole program when READY comes without one. So the pipe
//! opens once you're logged in, and a program that connects while the user is
//! unknown (logged out since) waits for it.
//!
//! Only Rich Presence is served. The rest of the RPC API (OAuth authorize,
//! guild and voice control) answers with an error: it would hand your account
//! to any program on the PC.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Biggest frame RustCord accepts (activities are a few hundred bytes).
const MAX_FRAME: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub enum RpcEvent {
    /// A program set (Some) or cleared (None) its activity.
    Activity { socket: u64, client_id: String, activity: Option<Value> },
    /// It disconnected (its activity goes with it).
    Closed { socket: u64 },
}

/// The user READY reports to games (set once you're logged in).
pub type SharedUser = Arc<Mutex<Value>>;

/// How often the user is looked at while it's unknown, and how long a
/// program that connected then is kept waiting for it.
const USER_POLL: std::time::Duration = std::time::Duration::from_millis(250);
const USER_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn known_user(user: &SharedUser) -> Option<Value> {
    user.lock().ok().map(|u| u.clone()).filter(|u| u.is_object())
}

/// The user, once there is one (`None` after `limit`).
async fn wait_for_user(user: &SharedUser, limit: Option<std::time::Duration>) -> Option<Value> {
    let start = std::time::Instant::now();
    loop {
        if let Some(u) = known_user(user) {
            return Some(u);
        }
        if limit.is_some_and(|l| start.elapsed() >= l) {
            return None;
        }
        tokio::time::sleep(USER_POLL).await;
    }
}

#[cfg(windows)]
pub async fn serve<F>(user: SharedUser, on_event: F)
where
    F: Fn(RpcEvent) + Send + Sync + Clone + 'static,
{
    use tokio::net::windows::named_pipe::ServerOptions;
    // Games find the pipe only once READY can say who you are (module docs).
    wait_for_user(&user, None).await;
    let mut chosen = None;
    for n in 0..10 {
        let name = format!(r"\\.\pipe\discord-ipc-{n}");
        if let Ok(server) = ServerOptions::new().first_pipe_instance(true).create(&name) {
            chosen = Some((name, server));
            break;
        }
    }
    let Some((name, mut server)) = chosen else {
        log::warn!("rpc: every discord-ipc pipe is in use; Rich Presence is off");
        return;
    };
    log::info!("rpc: serving Rich Presence on {name}");
    // (Dropped with this task, which hangs up on the games.)
    let mut games = tokio::task::JoinSet::new();
    let mut next = 1u64;
    loop {
        if let Err(e) = server.connect().await {
            log::warn!("rpc: accept failed: {e}");
        } else {
            let id = next;
            next += 1;
            let (user, on_event) = (user.clone(), on_event.clone());
            let conn = server;
            while games.try_join_next().is_some() {}
            games.spawn(async move { handle(conn, id, user, on_event).await });
        }
        server = match ServerOptions::new().create(&name) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("rpc: couldn't reopen {name}: {e}");
                return;
            }
        };
    }
}

/// Linux and macOS: Discord's `discord-ipc-N` Unix socket, in the runtime folder
/// where games look for it.
#[cfg(unix)]
pub async fn serve<F>(user: SharedUser, on_event: F)
where
    F: Fn(RpcEvent) + Send + Sync + Clone + 'static,
{
    use tokio::net::UnixListener;
    wait_for_user(&user, None).await;
    let dir = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .find_map(std::env::var_os)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/tmp".into());
    let mut chosen = None;
    for n in 0..10 {
        let path = dir.join(format!("discord-ipc-{n}"));
        // A socket left behind by a client that quit without cleaning up:
        // nobody answers on it any more, so it can go.
        if path.exists() && std::os::unix::net::UnixStream::connect(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        }
        if let Ok(listener) = UnixListener::bind(&path) {
            chosen = Some((path, listener));
            break;
        }
    }
    let Some((path, listener)) = chosen else {
        log::warn!("rpc: every discord-ipc socket is in use; Rich Presence is off");
        return;
    };
    // Only this user may connect. Without XDG_RUNTIME_DIR the socket sits in
    // a shared folder, and its mode would otherwise depend on the umask. Games
    // run as the same user, so nothing changes for them.
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
            log::warn!("rpc: could not make {} private: {e}", path.display());
        }
    }
    log::info!("rpc: serving Rich Presence on {}", path.display());
    // (Dropped with this task, which hangs up on the games.)
    let mut games = tokio::task::JoinSet::new();
    let mut next = 1u64;
    loop {
        match listener.accept().await {
            Ok((conn, _)) => {
                let id = next;
                next += 1;
                let (user, on_event) = (user.clone(), on_event.clone());
                while games.try_join_next().is_some() {}
                games.spawn(async move { handle(conn, id, user, on_event).await });
            }
            Err(e) => {
                log::warn!("rpc: accept failed: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
}

async fn read_frame<S: tokio::io::AsyncRead + Unpin>(s: &mut S) -> std::io::Result<(u32, Value)> {
    use tokio::io::AsyncReadExt;
    let mut head = [0u8; 8];
    s.read_exact(&mut head).await?;
    let op = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "frame too big"));
    }
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).await?;
    Ok((op, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

async fn write_frame<S: tokio::io::AsyncWrite + Unpin>(s: &mut S, op: u32, payload: &Value) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let body = payload.to_string().into_bytes();
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend_from_slice(&op.to_le_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    s.write_all(&frame).await?;
    s.flush().await
}

/// One program's connection: handshake, then commands until it goes away.
async fn handle<S, F>(mut s: S, socket: u64, user: SharedUser, on_event: F)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: Fn(RpcEvent),
{
    let mut client_id: Option<String> = None;
    while let Ok((op, payload)) = read_frame(&mut s).await {
        let reply = match op {
            // Handshake: {"v": 1, "client_id": "…"}
            0 => {
                let id = payload["client_id"].as_str().filter(|c| !c.is_empty() && c.chars().all(|ch| ch.is_ascii_digit())).map(String::from);
                let Some(id) = id else {
                    let _ = write_frame(&mut s, 2, &json!({ "code": 4000, "message": "Invalid Client ID" })).await;
                    break;
                };
                log::info!("rpc: program connected (application {id})");
                let Some(u) = wait_for_user(&user, Some(USER_WAIT)).await else {
                    log::info!("rpc: no account to report to application {id}; letting it go");
                    break;
                };
                client_id = Some(id);
                Some((1, ready(u)))
            }
            1 => {
                let Some(cid) = client_id.clone() else { break };
                let cmd = payload["cmd"].as_str().unwrap_or("").to_string();
                if !matches!(cmd.as_str(), "SET_ACTIVITY" | "SUBSCRIBE" | "UNSUBSCRIBE") {
                    log::info!("rpc: application {cid} asked for {cmd} (not served)");
                }
                let nonce = payload["nonce"].clone();
                Some((1, command(&cmd, &payload, nonce, socket, &cid, &on_event)))
            }
            2 => break,
            // Ping → pong with the same body.
            3 => Some((4, payload)),
            _ => None,
        };
        if let Some((op, body)) = reply {
            if write_frame(&mut s, op, &body).await.is_err() {
                break;
            }
        }
    }
    if client_id.is_some() {
        on_event(RpcEvent::Closed { socket });
    }
}

fn ready(user: Value) -> Value {
    json!({
        "cmd": "DISPATCH",
        "evt": "READY",
        "data": {
            "v": 1,
            "config": { "cdn_host": "cdn.discordapp.com", "api_endpoint": "//discord.com/api", "environment": "production" },
            "user": user,
        },
        "nonce": Value::Null,
    })
}

/// Answer one command (SET_ACTIVITY does the work; SUBSCRIBE is acknowledged).
fn command(cmd: &str, payload: &Value, nonce: Value, socket: u64, client_id: &str, on_event: &impl Fn(RpcEvent)) -> Value {
    match cmd {
        "SET_ACTIVITY" => {
            if let Err((code, message)) = check(&payload["args"]) {
                log::info!("rpc: application {client_id}'s activity refused ({message})");
                return json!({ "cmd": cmd, "evt": "ERROR", "data": { "code": code, "message": message }, "nonce": nonce });
            }
            let activity = payload["args"]["activity"].clone();
            let activity = (activity.is_object()).then_some(activity);
            on_event(RpcEvent::Activity { socket, client_id: client_id.to_string(), activity: activity.clone() });
            let mut data = activity.unwrap_or(Value::Null);
            if data.is_object() {
                data["application_id"] = json!(client_id);
                data["type"] = json!(activity_type(&data));
            }
            json!({ "cmd": "SET_ACTIVITY", "data": data, "evt": Value::Null, "nonce": nonce })
        }
        "SUBSCRIBE" | "UNSUBSCRIBE" => json!({ "cmd": cmd, "data": { "evt": payload["evt"] }, "evt": Value::Null, "nonce": nonce }),
        _ => json!({ "cmd": cmd, "evt": "ERROR", "data": { "code": 1000, "message": "Discord Obsidian only supports Rich Presence" }, "nonce": nonce }),
    }
}

/// Activity types a game may set: Playing (the default), Listening, Watching, Competing.
fn activity_type(a: &Value) -> u64 {
    a["type"].as_u64().unwrap_or(0)
}

/// Discord's RPC error for a payload that fails its schema, and for secrets it won't take.
const INVALID_PAYLOAD: u64 = 4000;
const INVALID_COMMAND: u64 = 4002;
const INVALID_ACTIVITY_SECRET: u64 = 5005;

/// SET_ACTIVITY's arguments as Discord's client checks them (its RPC schema, then its
/// handler): an activity that fails isn't shown, and the program is told why.
fn check(args: &Value) -> Result<(), (u64, String)> {
    let bad = |what: String| Err((INVALID_PAYLOAD, what));
    // ("nonzero pid required": Discord asks it of every program on the pipe.)
    match &args["pid"] {
        Value::Null => return Err((INVALID_COMMAND, "nonzero pid required".into())),
        p if p.as_f64().is_none_or(|p| p < 0.0) => return bad("pid must be a number of 0 or more".into()),
        _ => {}
    }
    let a = &args["activity"];
    if a.is_null() {
        return Ok(());
    }
    if !a.is_object() {
        return bad("activity must be an object".into());
    }
    // A string of `min..=max` characters (counted as JavaScript does), or a link.
    let text = |v: &Value, path: &str, min: usize, max: usize| -> Result<(), (u64, String)> {
        match v {
            Value::Null => Ok(()),
            Value::String(t) if (min..=max).contains(&t.encode_utf16().count()) => Ok(()),
            Value::String(_) => bad(format!("{path} must be {min} to {max} characters")),
            _ => bad(format!("{path} must be a string")),
        }
    };
    let link = |v: &Value, path: &str, max: usize| -> Result<(), (u64, String)> {
        text(v, path, 1, max)?;
        match v.as_str() {
            Some(u) if url::Url::parse(u).is_err() => bad(format!("{path} must be a valid uri")),
            _ => Ok(()),
        }
    };
    let object = |v: &Value, path: &str| -> Result<(), (u64, String)> {
        if v.is_null() || v.is_object() { Ok(()) } else { bad(format!("{path} must be an object")) }
    };
    text(&a["name"], "name", 1, 128)?;
    text(&a["state"], "state", 2, 128)?;
    link(&a["state_url"], "state_url", 256)?;
    text(&a["details"], "details", 2, 128)?;
    link(&a["details_url"], "details_url", 256)?;
    object(&a["timestamps"], "timestamps")?;
    for k in ["start", "end"] {
        match &a["timestamps"][k] {
            Value::Null => {}
            t if t.as_f64().is_some_and(|t| t >= 1.0) => {}
            _ => return bad(format!("timestamps.{k} must be a number of 1 or more")),
        }
    }
    let assets = &a["assets"];
    object(assets, "assets")?;
    for k in ["large_image", "small_image", "invite_cover_image"] {
        text(&assets[k], &format!("assets.{k}"), 1, 300)?;
    }
    for k in ["large_text", "small_text"] {
        text(&assets[k], &format!("assets.{k}"), 2, 128)?;
    }
    for k in ["large_url", "small_url"] {
        link(&assets[k], &format!("assets.{k}"), 256)?;
    }
    let party = &a["party"];
    object(party, "party")?;
    text(&party["id"], "party.id", 2, 128)?;
    match &party["size"] {
        Value::Null => {}
        Value::Array(n) if n.len() == 2 && n.iter().all(|n| n.as_f64().is_some_and(|n| n >= 0.0)) => {}
        _ => return bad("party.size must be two numbers of 0 or more".into()),
    }
    if !matches!(party["privacy"].as_u64(), Some(0 | 1)) && !party["privacy"].is_null() {
        return bad("party.privacy must be 0 or 1".into());
    }
    let secrets = &a["secrets"];
    object(secrets, "secrets")?;
    for k in ["match", "join", "spectate"] {
        text(&secrets[k], &format!("secrets.{k}"), 2, 128)?;
    }
    match &a["buttons"] {
        Value::Null => {}
        Value::Array(list) if (1..=2).contains(&list.len()) => {
            for (i, b) in list.iter().enumerate() {
                object(b, &format!("buttons[{i}]"))?;
                if b["label"].is_null() || b["url"].is_null() {
                    return bad(format!("buttons[{i}] needs a label and a url"));
                }
                text(&b["label"], &format!("buttons[{i}].label"), 1, 32)?;
                link(&b["url"], &format!("buttons[{i}].url"), 512)?;
            }
        }
        _ => return bad("buttons must be a list of 1 or 2".into()),
    }
    if !a["instance"].is_null() && !a["instance"].is_boolean() {
        return bad("instance must be a boolean".into());
    }
    if !a["type"].is_null() && !matches!(a["type"].as_u64(), Some(0 | 2 | 3 | 5)) {
        return bad("type must be one of [0, 2, 3, 5]".into());
    }
    if !a["status_display_type"].is_null() && !matches!(a["status_display_type"].as_u64(), Some(0..=2)) {
        return bad("status_display_type must be one of [0, 1, 2]".into());
    }
    // Then the handler's own rules for secrets.
    if let Some(secrets) = secrets.as_object() {
        let given: Vec<&str> = secrets.values().filter_map(Value::as_str).filter(|s| !s.is_empty()).collect();
        if party["id"].as_str().is_some_and(|id| given.contains(&id)) {
            return Err((INVALID_ACTIVITY_SECRET, "secrets cannot match the party id".into()));
        }
        if given.iter().enumerate().any(|(i, s)| given[..i].contains(s)) {
            return Err((INVALID_ACTIVITY_SECRET, "secrets must be unique".into()));
        }
        if !a["buttons"].is_null() {
            return Err((INVALID_ACTIVITY_SECRET, "secrets cannot currently be sent with buttons".into()));
        }
    }
    Ok(())
}

/// Your Activity Privacy settings for games' parties: "Allow friends to join my game" and
/// "Allow voice channel participants to join my game".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JoinPrivacy {
    pub friends: bool,
    pub voice_channel: bool,
}

/// Activity flags (Discord's `ActivityFlags`).
const INSTANCE: u64 = 1;
const JOIN: u64 = 2;
const PARTY_PRIVACY_FRIENDS: u64 = 64;
const PARTY_PRIVACY_VOICE_CHANNEL: u64 = 128;

/// The asset fields that name a picture (the rest are texts and links).
const IMAGE_KEYS: [&str; 3] = ["large_image", "small_image", "invite_cover_image"];

/// An activity's assets as the gateway takes them: texts and links pass
/// through, image URLs and asset keys become media-proxy paths and asset IDs
/// from `assets`. Pictures that aren't in `assets` are left out, as Discord's
/// client does.
fn gateway_assets(a: &Value, assets: &HashMap<String, String>) -> Option<Value> {
    let src = a["assets"].as_object()?;
    let mut dst = serde_json::Map::new();
    for (k, v) in src {
        if !IMAGE_KEYS.contains(&k.as_str()) {
            // Hover texts, and the links the pictures open.
            if v.is_string() {
                dst.insert(k.clone(), v.clone());
            }
            continue;
        }
        let Some(key) = v.as_str().filter(|s| !s.is_empty()) else { continue };
        // Already what the gateway takes: an asset ID or a media-proxy path.
        let ready = key.starts_with("mp:") || key.chars().all(|c| c.is_ascii_digit());
        match (ready, assets.get(key)) {
            (true, _) => drop(dst.insert(k.clone(), json!(key))),
            (false, Some(resolved)) => drop(dst.insert(k.clone(), json!(resolved))),
            (false, None) => {}
        }
    }
    if dst.is_empty() { None } else { Some(Value::Object(dst)) }
}

/// Turn an RPC activity (one [`check`] let through) into a gateway one, as Discord's
/// client's SET_ACTIVITY handler does: the game's own name or else the application's, its
/// ID, `platform` "desktop", flags for `instance`, a join secret and a public party (as your
/// `join` settings allow) in place of `instance` and `party.privacy`, timestamps in
/// milliseconds, buttons as labels + `metadata.button_urls` (`metadata` always there), and
/// its pictures the way the gateway wants them. A game names a picture by the *key* it was
/// uploaded under ("map_forest") or by an image URL; presences carry the asset's ID or an
/// `mp:` external-asset path. `assets` maps both: key → ID (this application's) and URL →
/// `mp:…`. A picture that is in neither is left out, as Discord's client does.
pub fn to_gateway(client_id: &str, name: &str, a: &Value, assets: &HashMap<String, String>, join: JoinPrivacy) -> Value {
    let name = a["name"].as_str().unwrap_or(name);
    let mut out = json!({ "application_id": client_id, "name": name, "type": activity_type(a), "platform": "desktop" });
    for k in ["details", "state", "party", "secrets", "details_url", "state_url", "status_display_type", "supported_platforms"] {
        if !a[k].is_null() {
            out[k] = a[k].clone();
        }
    }
    let public = out["party"]["privacy"].as_u64() == Some(1);
    if let Some(party) = out["party"].as_object_mut() {
        party.remove("privacy");
    }
    let mut flags = 0;
    if a["instance"].as_bool() == Some(true) {
        flags |= INSTANCE;
    }
    if !a["secrets"]["join"].is_null() {
        flags |= JOIN;
    }
    if public {
        if join.friends {
            flags |= PARTY_PRIVACY_FRIENDS;
        }
        if join.voice_channel {
            flags |= PARTY_PRIVACY_VOICE_CHANNEL;
        }
    }
    if flags > 0 {
        out["flags"] = json!(flags);
    }
    // Seconds (as most games send) become milliseconds: Discord's test is a number with
    // more than two digits fewer than the time now in milliseconds.
    let ms = |v: &Value| {
        let t = v.as_f64()?;
        let digits = crate::app::now_ms().to_string().len();
        let seconds = digits.saturating_sub(v.to_string().len()) > 2;
        Some(if seconds { json!((t * 1000.0).floor() as i64) } else { v.clone() })
    };
    let mut ts = serde_json::Map::new();
    for k in ["start", "end"] {
        if let Some(v) = ms(&a["timestamps"][k]) {
            ts.insert(k.into(), v);
        }
    }
    if !ts.is_empty() {
        out["timestamps"] = Value::Object(ts);
    }
    if let Some(assets) = gateway_assets(a, assets) {
        out["assets"] = assets;
    }
    out["metadata"] = json!({});
    if let Some(buttons) = a["buttons"].as_array() {
        // A button is nothing without both its label and its URL: a partial one is
        // left out rather than paired with another's half.
        let (labels, urls): (Vec<&str>, Vec<&str>) = buttons
            .iter()
            .filter_map(|b| Some((b["label"].as_str()?, b["url"].as_str()?)))
            .take(2)
            .unzip();
        if !labels.is_empty() {
            out["buttons"] = json!(labels);
            out["metadata"] = json!({ "button_urls": urls });
        }
    }
    out
}

/// Turn a CustomRPC activity (Vencord's local Activity shape) into a gateway
/// one. Unlike a game's RPC activity, it keeps the configured application
/// name, streaming URL, flags, clickable text links and already-millisecond
/// timestamps. Its buttons are labels with `metadata.button_urls`, and its
/// pictures resolve through `assets` like a game's.
pub fn custom_to_gateway(a: &Value, assets: &HashMap<String, String>) -> Value {
    let kind = a["type"].as_u64().filter(|t| matches!(t, 0 | 1 | 2 | 3 | 5)).unwrap_or(0);
    let mut out = serde_json::Map::new();
    out.insert("application_id".into(), json!(a["application_id"].as_str().unwrap_or("0")));
    out.insert("name".into(), json!(a["name"].as_str().unwrap_or("")));
    out.insert("type".into(), json!(kind));
    for k in ["details", "state", "details_url", "state_url", "url"] {
        if let Some(v) = a[k].as_str().filter(|s| !s.is_empty()) {
            out.insert(k.into(), json!(v));
        }
    }
    if let Some(flags) = a["flags"].as_u64() {
        out.insert("flags".into(), json!(flags));
    }
    if let Some(ts) = a["timestamps"].as_object() {
        let mut copy = serde_json::Map::new();
        for k in ["start", "end"] {
            if let Some(v) = ts.get(k).and_then(Value::as_u64) {
                copy.insert(k.into(), json!(v));
            }
        }
        if !copy.is_empty() {
            out.insert("timestamps".into(), Value::Object(copy));
        }
    }
    if let Some(assets) = gateway_assets(a, assets) {
        out.insert("assets".into(), assets);
    }
    if let Some(party) = a["party"].as_object().filter(|p| !p.is_empty()) {
        out.insert("party".into(), Value::Object(party.clone()));
    }
    let labels: Vec<Value> = a["buttons"].as_array().into_iter().flatten().filter_map(Value::as_str).take(2).map(|s| json!(s)).collect();
    let urls: Vec<Value> = a["metadata"]["button_urls"].as_array().into_iter().flatten().filter_map(Value::as_str).take(2).map(|s| json!(s)).collect();
    if !labels.is_empty() && labels.len() == urls.len() {
        out.insert("buttons".into(), Value::Array(labels));
        out.insert("metadata".into(), json!({ "button_urls": urls }));
    }
    Value::Object(out)
}

/// Image URLs an activity uses (they need converting to external assets).
pub fn image_urls(a: &Value) -> Vec<String> {
    IMAGE_KEYS.iter().filter_map(|k| a["assets"][k].as_str()).filter(|s| s.starts_with("http")).map(String::from).collect()
}

/// Does the activity name a picture by its key (to look up among the
/// application's uploaded assets)?
pub fn names_asset_keys(a: &Value) -> bool {
    IMAGE_KEYS
        .iter()
        .filter_map(|k| a["assets"][k].as_str())
        .any(|s| !s.is_empty() && !s.starts_with("http") && !s.starts_with("mp:") && !s.chars().all(|c| c.is_ascii_digit()))
}

/// An application's uploaded pictures (`GET /oauth2/applications/{id}/assets`)
/// as key → asset ID.
pub fn asset_ids(list: &Value) -> HashMap<String, String> {
    list.as_array().into_iter().flatten().filter_map(|a| Some((a["name"].as_str()?.to_string(), a["id"].as_str()?.to_string()))).collect()
}

/// "Listening to Spotify", as Discord's own client builds it from Spotify's "currently
/// playing" object: the track, its artists, the album art, when it started and ends.
/// `None` when nothing is playing (or it isn't a track: podcasts aren't shown).
pub fn spotify_activity(playing: &Value, user: u64, now_ms: u64) -> Option<Value> {
    if playing["is_playing"].as_bool() != Some(true) || playing["currently_playing_type"].as_str().is_some_and(|t| t != "track") {
        return None;
    }
    let item = &playing["item"];
    let id = item["id"].as_str()?;
    let name = item["name"].as_str()?;
    let duration = item["duration_ms"].as_u64()?;
    let start = now_ms.saturating_sub(playing["progress_ms"].as_u64().unwrap_or(0));
    let artists: Vec<&str> = item["artists"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect();
    let artist_ids: Vec<&str> = item["artists"].as_array().into_iter().flatten().filter_map(|a| a["id"].as_str()).collect();
    let mut assets = json!({});
    if let Some(album) = item["album"]["name"].as_str() {
        assets["large_text"] = json!(album);
    }
    // Album art: Discord names it by Spotify's image id.
    if let Some(art) = item["album"]["images"][0]["url"].as_str().and_then(|u| u.rsplit('/').next()).filter(|a| !a.is_empty()) {
        assets["large_image"] = json!(format!("spotify:{art}"));
    }
    let mut activity = json!({
        "type": 2,
        "name": "Spotify",
        "details": name,
        "assets": assets,
        "timestamps": { "start": start, "end": start + duration },
        "party": { "id": format!("spotify:{user}") },
        "sync_id": id,
        // Sync + Play: the "Listen Along" and "Play on Spotify" buttons.
        "flags": 48,
        "metadata": { "context_uri": playing["context"]["uri"], "album_id": item["album"]["id"], "artist_ids": artist_ids },
    });
    if !artists.is_empty() {
        activity["state"] = json!(artists.join("; "));
    }
    Some(activity)
}

/// Is `b` the same listening as `a` (same track, started within three seconds)? Polls
/// jitter by a second or so; a seek or a new track is a change.
pub fn spotify_same(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a["sync_id"] == b["sync_id"]
                && a["timestamps"]["start"].as_u64().zip(b["timestamps"]["start"].as_u64()).is_some_and(|(x, y)| x.abs_diff(y) < 3000)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_tracks_become_listening_activities() {
        let playing = json!({
            "is_playing": true, "currently_playing_type": "track", "progress_ms": 30_000,
            "context": { "uri": "spotify:playlist:abc" },
            "item": {
                "id": "track1", "name": "Song", "duration_ms": 200_000,
                "artists": [{ "name": "One", "id": "a1" }, { "name": "Two", "id": "a2" }],
                "album": { "id": "al1", "name": "Album", "images": [{ "url": "https://i.scdn.co/image/ab67616d0000b273deadbeef" }] }
            }
        });
        let a = spotify_activity(&playing, 42, 1_000_000).unwrap();
        assert_eq!(a["type"], 2);
        assert_eq!(a["name"], "Spotify");
        assert_eq!(a["details"], "Song");
        assert_eq!(a["state"], "One; Two");
        assert_eq!(a["assets"]["large_image"], "spotify:ab67616d0000b273deadbeef");
        assert_eq!(a["assets"]["large_text"], "Album");
        assert_eq!(a["timestamps"]["start"], 970_000);
        assert_eq!(a["timestamps"]["end"], 1_170_000);
        assert_eq!(a["party"]["id"], "spotify:42");
        assert_eq!(a["sync_id"], "track1");
        // Paused, or a podcast: nothing to show.
        let mut paused = playing.clone();
        paused["is_playing"] = json!(false);
        assert!(spotify_activity(&paused, 42, 1_000_000).is_none());
        let mut episode = playing.clone();
        episode["currently_playing_type"] = json!("episode");
        assert!(spotify_activity(&episode, 42, 1_000_000).is_none());
        // A second look a moment later is the same listening; a seek or a new track is not.
        let later = spotify_activity(&playing, 42, 1_001_200).unwrap();
        assert!(spotify_same(Some(&a), Some(&later)));
        let sought = spotify_activity(&playing, 42, 1_060_000).unwrap();
        assert!(!spotify_same(Some(&a), Some(&sought)));
        assert!(!spotify_same(Some(&a), None));
        assert!(spotify_same(None, None));
    }

    #[test]
    fn activities_convert_like_discords_client() {
        let a = json!({
            "details": "Ranked", "state": "In queue",
            "timestamps": { "start": 1_700_000_000u64 },
            "assets": { "large_image": "map_icon", "small_image": "https://example.com/a.png", "large_text": "Map", "large_url": "https://example.com/map" },
            "buttons": [{ "label": "Watch", "url": "https://example.com/w" }],
            "instance": true,
        });
        assert!(names_asset_keys(&a));
        let mut assets = asset_ids(&json!([{ "id": "555", "type": 1, "name": "map_icon" }, { "id": "556", "type": 1, "name": "other" }]));
        assets.insert("https://example.com/a.png".to_string(), "mp:external/abc".to_string());
        let join = JoinPrivacy { friends: true, voice_channel: true };
        let g = to_gateway("123", "Some Game", &a, &assets, join);
        assert_eq!(g["name"], "Some Game");
        assert_eq!(g["application_id"], "123");
        assert_eq!(g["type"], 0, "Playing when none is given");
        assert_eq!(g["platform"], "desktop");
        assert!(g["instance"].is_null(), "instance becomes a flag");
        assert_eq!(g["timestamps"]["start"], 1_700_000_000_000i64);
        // The key becomes the asset's ID; the link stays a link.
        assert_eq!(g["assets"]["large_image"], "555");
        assert_eq!(g["assets"]["large_text"], "Map");
        assert_eq!(g["assets"]["large_url"], "https://example.com/map");
        // A key the application never uploaded is left out; IDs pass through.
        let bare = to_gateway("123", "Some Game", &json!({ "assets": { "large_image": "nope", "small_image": "987654321" } }), &assets, join);
        assert!(bare["assets"]["large_image"].is_null());
        assert_eq!(bare["assets"]["small_image"], "987654321");
        assert_eq!(bare["metadata"], json!({}), "metadata goes out even without buttons");
        assert_eq!(g["assets"]["small_image"], "mp:external/abc");
        assert_eq!(g["buttons"], json!(["Watch"]));
        assert_eq!(g["metadata"]["button_urls"], json!(["https://example.com/w"]));
        assert_eq!(g["flags"], 1);
        assert_eq!(image_urls(&a), vec!["https://example.com/a.png".to_string()]);
        // Milliseconds stay; the game's own name wins over the application's.
        let named = to_gateway("123", "Some Game", &json!({ "name": "Mine", "timestamps": { "end": 1_700_000_000_123u64 } }), &assets, join);
        assert_eq!(named["name"], "Mine");
        assert_eq!(named["timestamps"]["end"], 1_700_000_000_123u64);
    }

    /// osu!lazer in a multiplayer room, as its own code builds the activity (party and a join
    /// secret, no buttons): Discord's client sends the join flag, and the party-privacy
    /// flags only for a public party, as your Activity Privacy settings allow.
    #[test]
    fn a_joinable_party_gets_discords_flags() {
        let a = json!({
            "state": "In a lobby", "details": "Room name",
            "party": { "id": "room-1", "size": [3, 16], "privacy": 1 },
            "secrets": { "join": "secret-1" },
        });
        assert_eq!(check(&json!({ "pid": 4, "activity": a })), Ok(()));
        let all = to_gateway("1", "osu!", &a, &HashMap::new(), JoinPrivacy { friends: true, voice_channel: true });
        assert_eq!(all["flags"], JOIN | PARTY_PRIVACY_FRIENDS | PARTY_PRIVACY_VOICE_CHANNEL);
        assert_eq!(all["party"], json!({ "id": "room-1", "size": [3, 16] }), "privacy becomes flags");
        let friends = to_gateway("1", "osu!", &a, &HashMap::new(), JoinPrivacy { friends: true, voice_channel: false });
        assert_eq!(friends["flags"], JOIN | PARTY_PRIVACY_FRIENDS);
        let mut private = a.clone();
        private["party"]["privacy"] = json!(0);
        assert_eq!(to_gateway("1", "osu!", &private, &HashMap::new(), JoinPrivacy { friends: true, voice_channel: true })["flags"], JOIN);
    }

    /// What Discord's client refuses, the program hears about and nobody sees.
    #[test]
    fn activities_discord_refuses_are_refused() {
        let refused = |activity: Value| check(&json!({ "pid": 1, "activity": activity })).err().map(|e| e.0);
        assert_eq!(check(&json!({ "activity": { "state": "hi" } })).unwrap_err().0, INVALID_COMMAND, "no pid");
        assert_eq!(check(&json!({ "pid": 1, "activity": null })), Ok(()), "clearing");
        assert_eq!(refused(json!({ "state": "x" })), Some(INVALID_PAYLOAD), "one character");
        assert_eq!(refused(json!({ "details": "" })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "state": "a".repeat(129) })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "type": 7 })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "type": 1 })), Some(INVALID_PAYLOAD), "Streaming isn't a game's");
        assert_eq!(refused(json!({ "buttons": [{ "label": "Go", "url": "not a link" }] })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "buttons": [{ "label": "", "url": "https://a.b" }] })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "buttons": [1, 2, 3] })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "party": { "size": [1] } })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "assets": { "large_text": "M" } })), Some(INVALID_PAYLOAD));
        assert_eq!(refused(json!({ "secrets": { "join": "abc" }, "buttons": [{ "label": "Go", "url": "https://a.b" }] })), Some(INVALID_ACTIVITY_SECRET));
        assert_eq!(refused(json!({ "secrets": { "join": "abc", "match": "abc" } })), Some(INVALID_ACTIVITY_SECRET));
        assert_eq!(refused(json!({ "party": { "id": "abc" }, "secrets": { "join": "abc" } })), Some(INVALID_ACTIVITY_SECRET));
        // osu!lazer playing a beatmap alone, as it builds the activity.
        let osu = json!({
            "state": "Clicking circles", "details": "Camellia - Exit This Earth's Atomosphere [Evolution]",
            "timestamps": { "start": 1_765_000_000u64 },
            "assets": { "large_image": "osu_logo_lazer", "large_text": "someone (rank #12,345)", "small_image": "mode_0", "small_text": "osu!" },
            "buttons": [{ "label": "View beatmap", "url": "https://osu.ppy.sh/beatmaps/123?mode=osu" }],
        });
        assert_eq!(refused(osu), None);
    }

    #[test]
    fn rpc_buttons_need_both_a_label_and_a_url() {
        let assets = HashMap::new();
        // A label without a URL and a URL without a label don't make a button between them.
        let split = json!({ "buttons": [{ "label": "One" }, { "url": "https://example.com/two" }] });
        let g = to_gateway("123", "Some Game", &split, &assets, JoinPrivacy::default());
        assert!(g["buttons"].is_null());
        assert!(g["metadata"]["button_urls"].is_null());

        // An incomplete button is skipped; the complete ones keep their own label and URL, up to two.
        let mixed = json!({ "buttons": [
            { "label": "One", "url": "https://example.com/1" },
            { "label": "Two" },
            { "label": "Three", "url": "https://example.com/3" },
            { "label": "Four", "url": "https://example.com/4" },
        ] });
        let g = to_gateway("123", "Some Game", &mixed, &assets, JoinPrivacy::default());
        assert_eq!(g["buttons"], json!(["One", "Three"]));
        assert_eq!(g["metadata"]["button_urls"], json!(["https://example.com/1", "https://example.com/3"]));
    }

    #[test]
    fn custom_rpc_activity_keeps_its_links_buttons_and_resolves_pictures() {
        let a = json!({
            "application_id": "123",
            "name": "My App",
            "type": 1,
            "flags": 1,
            "details": "Line 1",
            "details_url": "https://example.com/one",
            "state": "Line 2",
            "state_url": "https://example.com/two",
            "url": "https://twitch.tv/channel",
            "timestamps": { "start": 1_700_000_000_000u64, "end": 1_700_003_600_000u64 },
            "assets": {
                "large_image": "big_asset",
                "large_text": "Large",
                "large_url": "https://example.com/big",
                "small_image": "https://i.imgur.com/abc.png",
                "small_text": "Small",
            },
            "buttons": ["One", "Two"],
            "metadata": { "button_urls": ["https://example.com/1", "https://example.com/2"] },
            "party": { "size": [2, 5] },
        });
        let mut assets = HashMap::new();
        assets.insert("big_asset".into(), "555".into());
        assets.insert("https://i.imgur.com/abc.png".into(), "mp:external/abc".into());
        let g = custom_to_gateway(&a, &assets);
        assert_eq!(g["application_id"], "123");
        assert_eq!(g["name"], "My App");
        assert_eq!(g["type"], 1);
        assert_eq!(g["flags"], 1);
        assert_eq!(g["details"], "Line 1");
        assert_eq!(g["details_url"], "https://example.com/one");
        assert_eq!(g["state"], "Line 2");
        assert_eq!(g["state_url"], "https://example.com/two");
        assert_eq!(g["url"], "https://twitch.tv/channel");
        assert_eq!(g["timestamps"], json!({ "start": 1_700_000_000_000u64, "end": 1_700_003_600_000u64 }));
        assert_eq!(g["assets"]["large_image"], "555");
        assert_eq!(g["assets"]["large_text"], "Large");
        assert_eq!(g["assets"]["large_url"], "https://example.com/big");
        assert_eq!(g["assets"]["small_image"], "mp:external/abc");
        assert_eq!(g["buttons"], json!(["One", "Two"]));
        assert_eq!(g["metadata"]["button_urls"], json!(["https://example.com/1", "https://example.com/2"]));
        assert_eq!(g["party"], json!({ "size": [2, 5] }));
        // A picture that didn't resolve is left out; mismatched buttons are dropped.
        let bare = json!({
            "application_id": "123",
            "name": "App",
            "assets": { "large_image": "missing" },
            "buttons": ["One", "Two"],
            "metadata": { "button_urls": ["https://example.com/1"] },
        });
        let g = custom_to_gateway(&bare, &assets);
        assert!(g["assets"].is_null());
        assert!(g["buttons"].is_null());
        assert_eq!(g["application_id"], "123");
        assert_eq!(g["name"], "App");
    }

    #[tokio::test]
    async fn handshake_then_set_activity_round_trip() {
        let (mut client, server) = tokio::io::duplex(4096);
        let user: SharedUser = Arc::new(Mutex::new(json!({ "id": "1", "username": "me" })));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let task = tokio::spawn(handle(server, 7, user, move |e| s2.lock().unwrap().push(e)));
        write_frame(&mut client, 0, &json!({ "v": 1, "client_id": "42" })).await.unwrap();
        let (op, ready) = read_frame(&mut client).await.unwrap();
        assert_eq!(op, 1);
        assert_eq!(ready["evt"], "READY");
        assert_eq!(ready["data"]["user"]["username"], "me");
        write_frame(&mut client, 1, &json!({ "cmd": "SET_ACTIVITY", "args": { "pid": 1, "activity": { "state": "hi" } }, "nonce": "n1" })).await.unwrap();
        let (_, reply) = read_frame(&mut client).await.unwrap();
        assert_eq!(reply["nonce"], "n1");
        assert_eq!(reply["data"]["application_id"], "42");
        write_frame(&mut client, 1, &json!({ "cmd": "AUTHORIZE", "args": {}, "nonce": "n2" })).await.unwrap();
        let (_, err) = read_frame(&mut client).await.unwrap();
        assert_eq!(err["evt"], "ERROR");
        drop(client);
        task.await.unwrap();
        let seen = seen.lock().unwrap();
        assert!(matches!(&seen[0], RpcEvent::Activity { socket: 7, client_id, activity: Some(_) } if client_id == "42"));
        assert!(matches!(seen.last(), Some(RpcEvent::Closed { socket: 7 })));
    }

    #[tokio::test]
    async fn ready_waits_for_the_user() {
        // Discord's Social SDK aborts its program on a READY without a user.
        let (mut client, server) = tokio::io::duplex(4096);
        let user: SharedUser = Arc::new(Mutex::new(Value::Null));
        let task = tokio::spawn(handle(server, 8, user.clone(), |_| {}));
        write_frame(&mut client, 0, &json!({ "v": 1, "client_id": "42" })).await.unwrap();
        let early = tokio::time::timeout(USER_POLL * 2, read_frame(&mut client)).await;
        assert!(early.is_err(), "no READY while the user is unknown");
        *user.lock().unwrap() = json!({ "id": "1", "username": "me" });
        let (op, ready) = read_frame(&mut client).await.unwrap();
        assert_eq!(op, 1);
        assert_eq!(ready["data"]["user"]["username"], "me");
        drop(client);
        task.await.unwrap();
    }
}
