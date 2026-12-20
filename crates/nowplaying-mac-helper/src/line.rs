//! What one reading of Now Playing writes: a JSON line, or nothing when it
//! says what the last one said. Plain Rust, so it's tested on any system.

use base64::Engine as _;
use std::fmt::Write as _;

/// The biggest cover sent (`nowplaying::MAX_COVER`, which RustCord checks too).
pub(crate) const MAX_COVER: usize = 4 * 1024 * 1024;

/// What MediaRemote's now playing info says.
#[derive(Debug, Default)]
pub(crate) struct Info {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Seconds, where the player says.
    pub duration: Option<f64>,
    pub elapsed: Option<f64>,
    /// How fast it plays (0 when paused), where the player says.
    pub rate: Option<f64>,
    /// When `elapsed` was true (Unix ms).
    pub timestamp_ms: Option<u64>,
    /// The cover's bytes (a JPEG or PNG), at most `MAX_COVER`.
    pub artwork: Option<Vec<u8>>,
}

/// One read of Now Playing: MediaRemote's answers, as they come.
#[derive(Debug, Default)]
pub(crate) struct Reading {
    pub round: u64,
    /// The info once it came: None inside when nothing plays.
    pub info: Option<Option<Info>>,
    pub playing: Option<bool>,
    /// The app's bundle ID once it came: None inside when MediaRemote doesn't say.
    pub bundle: Option<Option<String>>,
    /// Whether the read asked for these (the calls may be missing on some
    /// macOS; only the info is a must).
    pub asks_playing: bool,
    pub asks_bundle: bool,
}

/// Which track: a cover gone for a moment from the same track is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Track {
    bundle: String,
    title: String,
    artist: String,
    album: String,
}

/// What was written last.
#[derive(Debug)]
pub(crate) struct Sent {
    /// The line without its cover; empty before the first.
    body: String,
    track: Option<Track>,
    artwork_id: Option<String>,
}

impl Sent {
    pub(crate) const fn new() -> Sent {
        Sent { body: String::new(), track: None, artwork_id: None }
    }
}

impl Reading {
    /// Whether every answer asked for has come.
    pub(crate) fn complete(&self) -> bool {
        self.info.is_some() && (self.playing.is_some() || !self.asks_playing) && (self.bundle.is_some() || !self.asks_bundle)
    }

    /// The line this reading writes, None when it says what the last one said.
    pub(crate) fn line(self, sent: &mut Sent, now_ms: u64) -> Option<String> {
        // Media without a title is nothing playing (as mediaremote-adapter has it).
        let Some(info) = self.info.flatten().filter(|i| !i.title.is_empty()) else {
            if sent.body == "null" {
                return None;
            }
            *sent = Sent { body: "null".into(), track: None, artwork_id: None };
            return Some("null".into());
        };
        let track = Track { bundle: self.bundle.flatten().unwrap_or_default(), title: info.title, artist: info.artist, album: info.album };
        // MediaRemote's word on whether it plays, else the player's rate.
        let playing = self.playing.or(info.rate.map(|rate| rate > 0.0)).unwrap_or(false);
        let (artwork_id, artwork) = match info.artwork {
            Some(bytes) => (Some(hash(&bytes)), Some(bytes)),
            // MediaRemote drops the cover for a moment now and then (on a
            // seek): the same track keeps the one it had.
            None if sent.track.as_ref() == Some(&track) => (sent.artwork_id.clone(), None),
            None => (None, None),
        };
        let new_artwork = artwork.filter(|_| artwork_id != sent.artwork_id);

        let mut body = String::with_capacity(256);
        body.push_str("\"bundle\":");
        text(&mut body, &track.bundle);
        body.push_str(",\"title\":");
        text(&mut body, &track.title);
        body.push_str(",\"artist\":");
        text(&mut body, &track.artist);
        body.push_str(",\"album\":");
        text(&mut body, &track.album);
        body.push_str(",\"duration\":");
        number(&mut body, info.duration);
        body.push_str(",\"elapsed\":");
        number(&mut body, info.elapsed);
        let _ = write!(body, ",\"timestamp\":{},\"playing\":{playing},\"artwork_id\":", info.timestamp_ms.unwrap_or(now_ms));
        match &artwork_id {
            Some(id) => text(&mut body, id),
            None => body.push_str("null"),
        }

        if body == sent.body && new_artwork.is_none() {
            return None;
        }
        let line = match new_artwork {
            Some(bytes) => format!("{{{body},\"artwork\":\"{}\"}}", base64::engine::general_purpose::STANDARD.encode(bytes)),
            None => format!("{{{body}}}"),
        };
        *sent = Sent { body, track: Some(track), artwork_id };
        Some(line)
    }
}

/// `s` as a JSON string.
fn text(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A JSON number, or null for none (JSON has no NaN or infinity).
fn number(out: &mut String, v: Option<f64>) {
    match v.filter(|v| v.is_finite()) {
        // Rust writes floats without exponents: valid JSON.
        Some(v) => {
            let _ = write!(out, "{v}");
        }
        None => out.push_str("null"),
    }
}

/// A short name for a cover (FNV-1a, 64 bits, in hex): whether it changed.
fn hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artwork: Option<&[u8]>) -> Reading {
        Reading {
            round: 1,
            info: Some(Some(Info {
                title: title.into(),
                artist: "Artist".into(),
                album: "Album".into(),
                duration: Some(215.5),
                elapsed: Some(12.25),
                rate: Some(1.0),
                timestamp_ms: Some(1_734_550_000_000),
                artwork: artwork.map(<[u8]>::to_vec),
            })),
            playing: Some(true),
            bundle: Some(Some("com.spotify.client".into())),
            asks_playing: true,
            asks_bundle: true,
        }
    }

    #[test]
    fn a_track_is_one_line() {
        let mut sent = Sent::new();
        let line = song("Song", None).line(&mut sent, 5).unwrap();
        assert_eq!(
            line,
            r#"{"bundle":"com.spotify.client","title":"Song","artist":"Artist","album":"Album","duration":215.5,"elapsed":12.25,"timestamp":1734550000000,"playing":true,"artwork_id":null}"#
        );
        assert_eq!(song("Song", None).line(&mut sent, 6), None, "the same again writes nothing");
    }

    #[test]
    fn the_cover_goes_once_and_stays_with_its_track() {
        let mut sent = Sent::new();
        let first = song("Song", Some(b"cover")).line(&mut sent, 5).unwrap();
        // FNV-1a 64 of "cover", and "cover" in base64.
        assert!(first.ends_with(r#","artwork_id":"aa19a78e404dea20","artwork":"Y292ZXI="}"#), "{first}");
        assert_eq!(song("Song", Some(b"cover")).line(&mut sent, 6), None, "the same cover isn't sent again");
        assert_eq!(song("Song", None).line(&mut sent, 7), None, "a cover gone for a moment is kept");
        let next = song("Next", None).line(&mut sent, 8).unwrap();
        assert!(next.ends_with(r#""artwork_id":null}"#), "{next}");
        let again = song("Next", Some(b"cover")).line(&mut sent, 9).unwrap();
        assert!(again.ends_with(r#""artwork":"Y292ZXI="}"#), "a cover that's back is sent again: {again}");
    }

    #[test]
    fn nothing_playing_is_null_once() {
        let mut sent = Sent::new();
        let nothing = Reading { info: Some(None), ..Reading::default() };
        assert!(nothing.complete());
        assert_eq!(nothing.line(&mut sent, 5).as_deref(), Some("null"));
        assert_eq!(Reading { info: Some(None), ..Reading::default() }.line(&mut sent, 6), None);
        let untitled = song("", Some(b"cover"));
        assert_eq!(untitled.line(&mut sent, 7), None, "no title is nothing playing");
        assert!(song("Song", None).line(&mut sent, 8).is_some());
    }

    #[test]
    fn a_reading_waits_for_what_it_asked() {
        let mut r = Reading { asks_playing: true, asks_bundle: true, ..Reading::default() };
        r.info = Some(None);
        assert!(!r.complete());
        r.playing = Some(false);
        assert!(!r.complete());
        r.bundle = Some(None);
        assert!(r.complete());
        assert!(Reading { info: Some(None), asks_playing: false, asks_bundle: false, ..Reading::default() }.complete());
    }

    #[test]
    fn text_and_numbers_are_valid_json() {
        let mut out = String::new();
        text(&mut out, "a\"b\\c\nd\u{1}é");
        assert_eq!(out, r#""a\"b\\c\nd\u0001é""#);
        let mut out = String::new();
        number(&mut out, Some(f64::NAN));
        number(&mut out, None);
        number(&mut out, Some(-0.5));
        number(&mut out, Some(1e21));
        assert_eq!(out, "nullnull-0.51000000000000000000000");
    }

    #[test]
    fn playing_falls_back_to_the_rate() {
        let mut paused = song("Song", None);
        paused.playing = None;
        paused.asks_playing = false;
        if let Some(Some(info)) = paused.info.as_mut() {
            info.rate = Some(0.0);
            info.duration = None;
            info.timestamp_ms = None;
        }
        let line = paused.line(&mut Sent::new(), 42).unwrap();
        assert!(line.contains(r#""duration":null,"elapsed":12.25,"timestamp":42,"playing":false,"#), "{line}");
    }
}
