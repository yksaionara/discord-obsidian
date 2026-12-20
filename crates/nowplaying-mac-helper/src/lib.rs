//! What macOS's Now Playing shows (the song in Control Center: Music,
//! Spotify, a browser tab…), read for RustCord as it changes.
//!
//! Since macOS 15.4, MediaRemote (the private framework behind Now Playing)
//! answers only programs whose bundle ID starts with "com.apple.", so RustCord
//! itself gets nothing from it. Apple's own /usr/bin/perl is such a program
//! ("com.apple.perl5"): RustCord starts it with a short script that loads this
//! library and calls `rustcord_nowplaying_run`, which reads MediaRemote from
//! inside perl and writes what it finds to stdout. The same route works on
//! older macOS, so it's the only one.
//!
//! The approach is mediaremote-adapter's (github.com/ungive/mediaremote-adapter,
//! BSD-3-Clause, by Jonas van den Berg and contributors), and so are the
//! MediaRemote names used here; the code is RustCord's own.
//!
//! After each change (gathered for 150 ms: a new track changes its title,
//! state and cover one after another) it writes one JSON line:
//!
//! ```text
//! {"bundle":"com.spotify.client","title":"…","artist":"…","album":"…",
//!  "duration":215.2,"elapsed":12.5,"timestamp":1734550000000,"playing":true,
//!  "artwork_id":"aa19a78e404dea20","artwork":"<base64>"}
//! ```
//!
//! `duration` and `elapsed` in seconds (null where the player doesn't say),
//! `timestamp` the Unix ms when `elapsed` was true, `artwork_id` a hash of the
//! cover (null without one) and `artwork` the cover itself, only when
//! `artwork_id` changed. A line `null` when nothing plays. The process ends
//! when stdout or stdin closes, so it never outlives RustCord.

// Off macOS only the line format is built (for its tests).
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

mod line;
#[cfg(target_os = "macos")]
mod mac;

#[cfg(target_os = "macos")]
pub use mac::rustcord_nowplaying_run;
