//! Dev aid for measuring: the demo account grown to the size of a long-used
//! one. `RUSTCORD_DEMO_SERVERS=130` adds that many servers (60 channels, 25
//! roles and 40 emoji each, some in folders, a third of the channels unread),
//! DMs and friends, and a full member list; `RUSTCORD_DEMO_TRAFFIC=20` that
//! many gateway events a second from them. Nothing in it is random from run
//! to run, so two builds can be compared.

use super::{dispatch, ME};
use crate::backend::Emitter;
use discord::model::Id;
use serde_json::{json, Value};
use std::time::Duration;

const CHANNELS: u64 = 60;
const ROLES: u64 = 25;
const EMOJI: u64 = 40;
const DMS: u64 = 80;
const FRIENDS: u64 = 150;
const MEMBERS: u64 = 95;
/// Where the made-up ids start: servers are 1,000 apart, people follow theirs.
const FIRST_SERVER: u64 = 1_000_000;
const FIRST_PERSON: u64 = 5_000_000;
const FIRST_DM: u64 = 6_000_000;

const WORDS: &[&str] = &[
    "crab", "lounge", "pixel", "harbour", "night", "garden", "signal", "copper", "lantern", "orbit", "maple", "velvet", "static", "ember", "willow", "comet", "granite", "echo",
    "saffron", "drift", "meadow", "cobalt", "thistle", "voyage",
];

fn number(name: &str) -> u64 {
    crate::diagnostics::dev_var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// How many servers to add (0, the usual demo, unless asked for).
fn servers() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| number("RUSTCORD_DEMO_SERVERS").min(1_000))
}

fn server_id(i: u64) -> u64 {
    FIRST_SERVER + i * 1_000
}

/// The channel `n` (0..60) of a server: every eighth is a category, and the
/// last of each group of eight is a voice channel.
fn channel_id(server: u64, n: u64) -> u64 {
    server_id(server) + 1 + n
}

fn words(seed: u64) -> String {
    let word = |n: u64| WORDS[(n % WORDS.len() as u64) as usize];
    format!("{} {}", word(seed * 7 + 3), word(seed * 11 + seed / 5))
}

fn message_id(ago_ms: u64) -> String {
    Id::from_timestamp_ms(crate::app::now_ms().saturating_sub(ago_ms)).0.to_string()
}

fn person(i: u64) -> Value {
    json!({
        "id": (FIRST_PERSON + i).to_string(), "username": format!("{}{i}", WORDS[(i % WORDS.len() as u64) as usize]),
        "global_name": if i.is_multiple_of(3) { Value::Null } else { json!(words(i)) }, "avatar": null, "discriminator": format!("{:04}", i % 5 + 1), "public_flags": 0,
    })
}

fn activities(i: u64) -> Value {
    match i % 5 {
        0 => json!([{ "type": 0, "name": words(i), "timestamps": { "start": crate::app::now_ms() - i * 60_000 } }]),
        1 => json!([{ "type": 4, "name": "Custom Status", "state": words(i * 3), "emoji": { "name": "🦀" } }]),
        _ => json!([]),
    }
}

fn presence(i: u64) -> Value {
    let status = ["online", "idle", "dnd"][(i % 3) as usize];
    json!({ "user": { "id": (FIRST_PERSON + i).to_string() }, "status": status, "activities": activities(i) })
}

fn server(i: u64) -> Value {
    let id = server_id(i);
    let role = |n: u64| (id + 200 + n).to_string();
    let mut roles = vec![json!({ "id": id.to_string(), "name": "@everyone", "permissions": "3148800", "position": 0 })];
    roles.extend((1..ROLES).map(|n| json!({ "id": role(n), "name": words(i + n), "color": (n * 0x0A_3B_57) & 0xFF_FF_FF, "position": n, "permissions": "0", "hoist": n % 4 == 0 })));
    let channels: Vec<Value> = (0..CHANNELS)
        .map(|n| {
            let (kind, parent) = match n % 8 {
                0 => (4, None),
                7 => (2, Some(n - n % 8)),
                _ => (0, Some(n - n % 8)),
            };
            // (One in nine is for a role you don't have, so it isn't shown.)
            let overwrites = match n % 9 {
                4 => json!([{ "id": id.to_string(), "type": 0, "allow": "0", "deny": "1024" }, { "id": role(3), "type": 0, "allow": "1024", "deny": "0" }]),
                2 => json!([{ "id": role(2), "type": 0, "allow": "2048", "deny": "0" }]),
                _ => json!([]),
            };
            json!({
                "id": channel_id(i, n).to_string(), "type": kind, "name": words(i * 3 + n).replace(' ', "-"), "position": n,
                "parent_id": parent.map(|p| channel_id(i, p).to_string()), "permission_overwrites": overwrites,
                "last_message_id": (kind == 0).then(|| message_id(60_000 * (1 + (i * 31 + n * 17) % 5_000))),
                "topic": (n % 6 == 1).then(|| words(i + n * 5)),
            })
        })
        .collect();
    let emojis: Vec<Value> = (0..EMOJI).map(|n| json!({ "id": (id + 400 + n).to_string(), "name": format!("{}_{n}", WORDS[(n % WORDS.len() as u64) as usize]), "animated": n % 4 == 0, "available": true })).collect();
    let in_voice: Vec<Value> = if i.is_multiple_of(6) { (0..3).map(|n| json!({ "user_id": (FIRST_PERSON + i + n).to_string(), "channel_id": channel_id(i, 7).to_string() })).collect() } else { Vec::new() };
    json!({
        "id": id.to_string(), "name": words(i), "icon": null, "owner_id": (FIRST_PERSON + i).to_string(), "member_count": 500 + i * 137,
        "roles": roles, "channels": channels, "emojis": emojis, "voice_states": in_voice,
    })
}

/// Grows the demo's READY to the asked-for size.
pub fn grow_ready(ready: &mut Value) {
    let n = servers();
    if n == 0 {
        return;
    }
    let mut add = |key: &str, more: Vec<Value>| {
        if let Some(list) = ready[key].as_array_mut() {
            list.extend(more);
        }
    };
    add("guilds", (0..n).map(server).collect());
    add("merged_members", (0..n).map(|i| json!([{ "user_id": ME.to_string(), "roles": [(server_id(i) + 201).to_string()] }])).collect());
    add(
        "private_channels",
        (0..DMS).map(|i| json!({ "id": (FIRST_DM + i).to_string(), "type": 1, "recipients": [person(i)], "last_message_id": message_id(3_600_000 * (i + 24)) })).collect(),
    );
    add("relationships", (0..FRIENDS).map(|i| json!({ "id": (FIRST_PERSON + i).to_string(), "type": 1, "user": person(i) })).collect());
    add("presences", (0..FRIENDS / 2).map(presence).collect());
    // A third of the text channels unread, one in forty of those with a mention.
    let read = |i: u64, c: u64| {
        let unread = (i + c) % 3 == 0;
        let last = if unread { "1".to_string() } else { message_id(0) };
        json!({ "id": channel_id(i, c).to_string(), "last_message_id": last, "mention_count": u64::from(unread && (i * 7 + c) % 40 == 0) })
    };
    add("read_state", (0..n).flat_map(|i| (0..CHANNELS).filter(|c| !matches!(c % 8, 0 | 7)).map(move |c| read(i, c))).collect());
}

/// The server a made-up channel is in.
fn server_of(channel: u64) -> Option<u64> {
    let server = channel / 1_000 * 1_000;
    (FIRST_SERVER..FIRST_SERVER + servers() * 1_000).contains(&server).then_some(server)
}

/// A page of 50 messages of a made-up channel (four pages in all), newest
/// first: mostly one-liners, some long, with replies, mentions, code, lists,
/// emoji and reactions among them. `None`: not one of these channels.
pub fn history(channel: u64, before: Option<u64>) -> Option<Vec<Value>> {
    const PAGE: u64 = 50;
    /// Between two messages: every third one is by the same person.
    const GAP_MS: u64 = 47_000;
    let guild = server_of(channel)?;
    let newest = super::history_now() - 60_000;
    let skip = before.map_or(0, |b| (newest.saturating_sub(Id(b).timestamp_ms())) / GAP_MS + 1);
    if skip >= PAGE * 4 {
        return Some(Vec::new());
    }
    let id = |k: u64| Id::from_timestamp_ms(newest - k * GAP_MS).0 + k;
    let one = |k: u64| {
        let seed = channel + k * 13;
        let line = |n: u64| (0..n).map(|j| words(seed + j * 3)).collect::<Vec<_>>().join(" ");
        let text = match k % 12 {
            1 => format!("{}, {}. {}: https://example.com/{}", line(9), line(6), line(4), WORDS[(seed % 24) as usize]),
            3 => format!("<@{}> {} **{}** and *{}*", FIRST_PERSON + seed % 90, line(3), line(1), line(1)),
            5 => format!("```rust\nfn {}() {{\n    println!(\"{}\");\n}}\n```", WORDS[(seed % 24) as usize], line(2)),
            7 => format!("- {}\n- {}\n> {}", line(2), line(3), line(4)),
            9 => format!("{} 🦀🔥 <:crab:{}>", line(1), guild + 400 + seed % EMOJI),
            10 => line(30),
            n => line(1 + n % 5),
        };
        let mut author = person((seed / 26 + k / 3) % 90);
        author["bot"] = json!(false);
        let reactions: Vec<Value> = (0..if k % 6 == 2 { 1 + k % 4 } else { 0 })
            .map(|n| {
                let emoji = ["👍", "🔥", "🦀", "😂"][n as usize];
                json!({ "emoji": { "id": null, "name": emoji }, "count": 1 + (seed + n) % 9, "me": n == 1 })
            })
            .collect();
        let mut m = json!({
            "id": id(k).to_string(), "channel_id": channel.to_string(), "guild_id": guild.to_string(), "type": 0, "author": author, "content": text,
            "member": { "roles": [(guild + 201 + seed % (ROLES - 1)).to_string()] }, "timestamp": super::iso(newest - k * GAP_MS), "edited_timestamp": null,
            "attachments": [], "embeds": [], "mentions": [], "mention_roles": [], "reactions": reactions,
        });
        if k % 8 == 6 {
            m["type"] = json!(19);
            m["message_reference"] = json!({ "message_id": id(k + 3).to_string(), "channel_id": channel.to_string(), "guild_id": guild.to_string() });
            m["referenced_message"] = json!({
                "id": id(k + 3).to_string(), "channel_id": channel.to_string(), "type": 0, "author": person(seed % 90), "content": line(3),
                "timestamp": super::iso(newest - (k + 3) * GAP_MS), "attachments": [], "embeds": [], "mentions": [],
            });
        }
        m
    };
    Some((skip..skip + PAGE).map(one).collect())
}

/// The added servers in the server list: a folder of five, then five on
/// their own, and so on.
pub fn folders() -> Vec<discord::settings_proto::Folder> {
    use discord::settings_proto::Folder;
    let ids: Vec<Id> = (0..servers()).map(|i| Id(server_id(i))).collect();
    let mut out = Vec::new();
    for (n, group) in ids.chunks(5).enumerate() {
        if n % 2 == 0 {
            out.push(Folder { id: Some(100 + n as u64), name: Some(words(n as u64)), color: Some(0x5865F2), guild_ids: group.to_vec() });
        } else {
            out.extend(group.iter().map(|id| Folder { id: None, name: None, color: None, guild_ids: vec![*id] }));
        }
    }
    out
}

/// A full first window of members for any server, when the account is big.
pub fn member_list(guild: u64) -> Option<Value> {
    if servers() == 0 {
        return None;
    }
    let mut items = vec![json!({ "group": { "id": "online", "count": MEMBERS } })];
    items.extend((0..MEMBERS).map(|i| {
        let mut user = person(i);
        user["bot"] = json!(i % 20 == 19);
        json!({ "member": { "user": user, "roles": [(guild + 200 + 1 + i % (ROLES - 1)).to_string()], "presence": presence(i) } })
    }));
    Some(json!({
        "guild_id": guild.to_string(), "id": "everyone", "member_count": 4_000, "online_count": MEMBERS,
        "groups": [{ "id": "online", "count": MEMBERS }],
        "ops": [{ "op": "SYNC", "range": [0, 99], "items": items }],
    }))
}

/// `RUSTCORD_DEMO_TRAFFIC=20`: that many events a second, in the mix a big
/// account gets: mostly presences, then messages and typing elsewhere.
pub async fn traffic(em: Emitter) {
    let (rate, servers) = (number("RUSTCORD_DEMO_TRAFFIC").min(1_000), servers());
    if rate == 0 || servers == 0 {
        return;
    }
    let mut tick = tokio::time::interval(Duration::from_micros(1_000_000 / rate));
    for i in 0u64.. {
        tick.tick().await;
        let (server, text) = (i * 13 % servers, channel_id(i * 13 % servers, 1 + i % 6));
        match i % 20 {
            0..=2 => {
                let mut author = person(i % 90);
                author["bot"] = json!(false);
                dispatch(&em, "MESSAGE_CREATE", json!({
                    "id": message_id(0), "type": 0, "channel_id": text.to_string(), "guild_id": server_id(server).to_string(), "author": author, "content": words(i),
                    "timestamp": super::iso(crate::app::now_ms()), "attachments": [], "embeds": [], "mentions": [], "mention_roles": [],
                }));
            }
            3 | 4 => dispatch(&em, "TYPING_START", json!({ "channel_id": text.to_string(), "guild_id": server_id(server).to_string(), "user_id": (FIRST_PERSON + i % 90).to_string() })),
            5 => dispatch(&em, "VOICE_STATE_UPDATE", json!({
                "user_id": (FIRST_PERSON + 200 + i % 7).to_string(), "guild_id": server_id(server).to_string(),
                "channel_id": if i.is_multiple_of(40) { Value::Null } else { json!(channel_id(server, 7).to_string()) },
            })),
            _ => {
                let mut p = presence(i % 150);
                p["status"] = json!(["online", "idle", "dnd", "offline"][(i / 20 % 4) as usize]);
                dispatch(&em, "PRESENCE_UPDATE", p);
            }
        }
    }
}
