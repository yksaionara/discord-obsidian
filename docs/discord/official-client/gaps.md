# Where Discord Obsidian differs from the official client

Discord Obsidian presents itself as the web client in Firefox. The web client
runs the same `GatewaySocket` and `RTCControlSocket` code as desktop, minus
the native modules, so the web paths below are the ones to match. Snapshot:
web build 673764.

## Wire differences a server can see

Matched now:

- Heartbeats go as op 40 `QOS_HEARTBEAT` `{seq, qos}`, `qos` reporting
  `foregrounded` and `rtc_connected` since the last beat, with an extra
  beat when the client goes from unused to used (`qos.rs`, `gateway.rs`).
- IDENTIFY sends `qos_token`, and keeps READY's signed `qos_token` per
  account for the next identify (`cache.rs` `discord-qos-token`).
- The voice gateway is `?v=9`. It sends op 16 after READY from a version 6
  server, caps the heartbeat at 5 s as the web client does, and sends
  SELECT_PROTOCOL's address, port and mode at the top level with an
  `rtc_connection_id` (`voice_connection.rs`).
- `VOICE_STATE_UPDATE_BATCH` and `PRESENCES_REPLACE` are handled, split
  into the single events.
- Voice channel statuses: op 43 `REQUEST_CHANNEL_INFO` the first time a
  server opens, `CHANNEL_INFO` and `VOICE_CHANNEL_STATUS_UPDATE`.
- `GUILD_SCHEDULED_EVENT_USER_ADD/REMOVE` keep interested counts current.
- `CHANNEL_PINS_UPDATE` reloads pins while they're open.
- Stage topics show under stage channels (`STAGE_INSTANCE_*`), and
  `GUILD_MEMBER_ADD` teaches the new member's name. The member count stays
  as READY said, since counting would copy the server on every join.
- Apps' buttons press (`POST /interactions`, type 3), and
  `INTERACTION_SUCCESS`/`FAILURE` answer them.
- Slash commands run (`POST /interactions`, type 2) from the server's, the
  DM's and the account's command indexes, and
  `GUILD_APPLICATION_COMMAND_INDEX_UPDATE` drops a server's kept index.
  Options apps suggest values for ask them (type 4), answered by
  `APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE`.
- Apps' modals (`INTERACTION_MODAL_CREATE`) open, and submit as type 5.
- The Apps menu of a message and of a person runs the apps' message and
  user commands on them (type 2 with `target_id`).

- `GUILD_JOIN_REQUEST_UPDATE` tells this account its membership
  application was decided; `WEBHOOKS_UPDATE` and
  `GUILD_INTEGRATIONS_UPDATE` refresh an open Webhooks or Apps page.

Different on purpose, each for a reason given:

| Area | Official client (web path) | Discord Obsidian, and why |
|---|---|---|
| Voice transport | the web client speaks WebRTC (`protocol: "webrtc"`, SDP); desktop speaks UDP | UDP with RTP, as Discord's desktop app does, while presenting as the web client: the voice servers serve both, and Discord Obsidian's voice, DAVE end-to-end encryption and streams are built on the UDP path |
| Voice v10 | with the SFU-update experiment, plus op 33 | `?v=9`: the experiment is optional, and Discord's voice servers still take v9 |
| SELECT_PROTOCOL `experiments` | the voice server's experiments the client supports | `[]`, as it supports none of them |

## Gateway events Discord Obsidian leaves alone

`data/gateway-events-unhandled.txt` lists the dispatches the official client
handles and `obsidian-discord` never names. Most concern billing, quests,
Activities, the notification center, OAuth, game servers and developer
features, which are left out with those features. Of those a chat-and-voice
client could show:

- `CHANNEL_PINS_ACK`: the pins' unread dot, which Discord Obsidian's pin
  button doesn't have; new pins show as their system message does.
- `SESSIONS_REPLACE`: the account's other sessions, for "active on mobile"
  on its own profile; Settings › Devices lists them from `/auth/sessions`.
- `THREAD_MEMBER_LIST_UPDATE`: a thread's member sidebar; a thread shows
  its member count and avatars from THREAD_MEMBERS_UPDATE instead.
- `RECENT_MENTION_DELETE`: the inbox's Mentions tab lists channels by their
  mention counts, not Discord's recent-mentions feed, so there's nothing to
  take out.
- `LAST_MESSAGES` and `FORUM_UNREADS`: the answers to ops 34 and 28, below.
- `GUILD_JOIN_REQUEST_CREATE` and `DELETE`: the moderators' list of
  applications, which stays in Discord's own app.
- `USER_CONNECTIONS_UPDATE`: connected accounts on this account's profile,
  which shows them fresh after the five minutes a profile is kept.

## Gateway commands Discord Obsidian doesn't send

Compare with the command table in [gateway.md](gateway.md). Discord Obsidian
sends 1–6, 8, 13, 18–22, 31, 37, 40 and 43 (`gateway.rs`). The rest:

- 28 `REQUEST_FORUM_UNREADS`: each forum post's count of new messages. A
  card already marks an unread post, from its read state, and a new one
  with its NEW pill; only the count is left out, for a request each time a
  forum opens.
- 34 `REQUEST_LAST_MESSAGES`: the last message of many channels at once,
  for previews the channel list doesn't show; READY's and MESSAGE_CREATE's
  `last_message_id` sort the DMs.
- 35 `SEARCH_RECENT_MEMBERS`: the moderation views' member search, which
  Members does with `POST /guilds/{id}/members-search` as Discord's client
  also does.
- 39 `REQUEST_CHANNEL_MEMBER_COUNT`: a count the channel header doesn't
  show.
- 41 `UPDATE_TIME_SPENT_SESSION_ID`: analytics, optional, and never sent.

## What the official client shows that Discord Obsidian doesn't yet

Nothing a chat-and-voice client shows is left on this list; each feature
has its own doc section. Where Discord Obsidian differs from Discord's client
in how it shows one, that section says so.

Nitro, the Shop, Quests and billing are left out on purpose, and so are
Activities: they run in Discord's embedded web runtime, which would take an
embedded browser engine and its hundreds of megabytes.
