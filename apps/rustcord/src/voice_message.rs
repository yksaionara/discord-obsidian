//! The VoiceMessages plugin (off by default): hold the microphone button in the message
//! box to record a voice message, let go to send it, as in Discord's mobile apps. Dragging
//! the pointer away before letting go, or pressing Escape, throws the recording away.
//!
//! The recording itself (microphone, Opus, Ogg, waveform) is `voice::VoiceMessageRecorder`,
//! on a thread that exists only while a recording does. This file decides what the hold
//! means and sends the result the way Discord's apps do; `ui::voice_message` draws the
//! button and the recording strip.

use crate::app::RustCord;
use discord::model::{channel_kind, permissions, Channel, Id, Upload, UploadData, VoiceMessageMeta};
use eframe::egui;
use std::time::{Duration, Instant};
use voice::{VoiceMessageRecorder, VoiceMessageSource, VoiceMessageStatus};

/// Shorter recordings are dropped, as Discord's apps drop them (under 0.5 s).
pub const MIN_SECS: f64 = 0.5;
/// Further than this from the button (in points), letting go cancels...
pub const CANCEL_DISTANCE: f32 = 120.0;
/// ...until the pointer comes back nearer than this.
pub const RESUME_DISTANCE: f32 = 96.0;
/// How long "Hold to record" shows after a tap too short to keep.
pub const TAP_HINT: Duration = Duration::from_secs(2);
/// The name Discord's apps give the file.
pub const FILE_NAME: &str = "voice-message.ogg";
/// Discord's IS_VOICE_MESSAGE message flag.
pub const IS_VOICE_MESSAGE: u64 = 1 << 13;
/// Discord's SEND_VOICE_MESSAGES permission.
pub const SEND_VOICE_MESSAGES: u64 = 1 << 46;
const SEND_MESSAGES_IN_THREADS: u64 = 1 << 38;
/// A synthetic tone instead of the microphone, for testing (debug builds only): its
/// pitch in Hz, or anything else for 440 Hz.
const DEV_TONE: &str = "RUSTCORD_DEV_VOICE_MESSAGE_TONE";

/// The plugin's state on [`RustCord`]: empty unless a recording is under way.
#[derive(Default)]
pub struct VoiceMessages {
    pub hold: Option<Hold>,
    /// Released to send: the file is being finished (a few milliseconds).
    pub finishing: Option<(Id, VoiceMessageRecorder)>,
    /// "Hold to record", after a tap too short to keep: where and when.
    pub tap_hint: Option<(Id, Instant)>,
}

/// The button held down: a recording in `channel`.
pub struct Hold {
    pub channel: Id,
    pub recorder: VoiceMessageRecorder,
    pub gesture: Gesture,
    /// Where the button is, for the cancel zone.
    pub button: egui::Pos2,
    /// The window has had the keyboard during the hold (losing it stops the recording).
    pub had_focus: bool,
    /// A dev-input hold (`voice-message <secs>`): let go at this time, wherever the
    /// pointer is.
    pub dev_release: Option<Instant>,
    /// The strip's moving waveform.
    pub strip: crate::ui::voice_message::Strip,
}

/// Where the pointer is while the button is held: letting go sends, unless it was
/// dragged clearly away (more than [`CANCEL_DISTANCE`] from the button; it has to come
/// back within [`RESUME_DISTANCE`] to send again, so the edge doesn't flicker).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gesture {
    pub cancelling: bool,
}

/// What letting go of the button does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Release {
    Send,
    Cancel,
}

/// What a finished recording becomes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Finished {
    Send,
    /// Under [`MIN_SECS`]: dropped, and "Hold to record" shows.
    TooShort,
}

impl Gesture {
    /// The pointer moved to `distance` points from the button.
    pub fn pointer_at(&mut self, distance: f32) {
        if self.cancelling {
            self.cancelling = distance > RESUME_DISTANCE;
        } else {
            self.cancelling = distance > CANCEL_DISTANCE;
        }
    }

    pub fn release(&self) -> Release {
        if self.cancelling {
            Release::Cancel
        } else {
            Release::Send
        }
    }

    /// The hint in the strip: Discord's own words, with "Limit reached!" once the
    /// recording is as long as Discord allows.
    pub fn hint(&self, full: bool) -> &'static str {
        match (full, self.cancelling) {
            (false, false) => "Release to Send",
            (false, true) => "Release to Cancel",
            (true, false) => "Limit reached! Release to Send",
            (true, true) => "Limit reached! Release to Cancel",
        }
    }
}

pub fn finished(duration_secs: f64) -> Finished {
    if duration_secs < MIN_SECS {
        Finished::TooShort
    } else {
        Finished::Send
    }
}

/// Whether you may send a voice message in `ch`, given your permissions there (None:
/// not known yet, or not a server channel). Discord's rule (web module 87207): always in
/// DMs and group DMs; in a server, Send Voice Messages, which also needs Attach Files (its
/// description says so) and leave to talk there at all. Never in a forum or media channel
/// itself (only in its posts).
pub fn may_send(ch: &Channel, perms: Option<u64>) -> bool {
    if channel_kind::is_forum(ch.kind) {
        return false;
    }
    if ch.guild_id.is_none() {
        return true;
    }
    let talk = if channel_kind::is_thread(ch.kind) { SEND_MESSAGES_IN_THREADS } else { permissions::SEND_MESSAGES };
    let need = SEND_VOICE_MESSAGES | permissions::ATTACH_FILES | talk;
    perms.is_none_or(|p| p & need == need)
}

/// What travels with the file: its length, and the waveform as Base64.
pub fn meta(duration_secs: f64, waveform: &[u8]) -> VoiceMessageMeta {
    use base64::Engine;
    VoiceMessageMeta { duration_secs, waveform: base64::engine::general_purpose::STANDARD.encode(waveform) }
}

/// Where the sound comes from: the microphone, or in a debug build with
/// `RUSTCORD_DEV_VOICE_MESSAGE_TONE` set, a synthetic tone (nobody's microphone).
fn source() -> VoiceMessageSource {
    match crate::diagnostics::dev_var(DEV_TONE) {
        Ok(hz) => VoiceMessageSource::Tone(hz.trim().parse().unwrap_or(440.0)),
        Err(_) => VoiceMessageSource::Microphone,
    }
}

impl RustCord {
    /// The microphone button shows in `ch`'s message box: the plugin is on, Discord would
    /// take a voice message there, and no files or slash command are waiting in the box
    /// (Discord hides it then too). Always while it is recording there.
    pub fn voice_message_button_shown(&self, ch: Id, channel: &Channel, has_uploads: bool) -> bool {
        if self.voice_messages.hold.as_ref().is_some_and(|h| h.channel == ch) {
            return true;
        }
        self.rencord.enabled(rencord::plugins::voice_messages::ID).is_some()
            && !has_uploads
            && !self.compose.command.as_ref().is_some_and(|c| c.channel == ch)
            && !self.compose.schedule.is_some_and(|(c, _)| c == ch)
            && may_send(channel, self.store.channel_perms(channel))
    }

    /// The button was pressed: start recording in `ch` (unless slowmode says to wait).
    pub fn start_voice_message(&mut self, ctx: &egui::Context, ch: Id, button: egui::Pos2) {
        if self.slowmode_left(ch).is_some() {
            // Like a message sent too soon: the timer flashes red.
            self.slowmode_flash = Some((ch, Instant::now()));
            return;
        }
        self.voice_messages.tap_hint = None;
        let wake = ctx.clone();
        match VoiceMessageRecorder::start(source(), move || wake.request_repaint()) {
            Ok(recorder) => {
                self.voice_messages.hold = Some(Hold { channel: ch, recorder, gesture: Gesture::default(), button, had_focus: false, dev_release: None, strip: Default::default() });
            }
            Err(e) => {
                log::warn!("voice message: {e}");
                self.toast(crate::i18n::tr("Failed to start recording"), true);
            }
        }
    }

    /// Once a frame from each message box, before it reads the keyboard: follows the held
    /// button, sends or cancels on release, and while `ch` records keeps the keyboard away
    /// from its draft (Escape cancels). True while `ch` is recording (the strip replaces
    /// the text).
    pub fn voice_message_frame(&mut self, ui: &egui::Ui, ch: Id) -> bool {
        self.poll_finished_voice_message();
        let Some(hold) = &mut self.voice_messages.hold else { return false };
        let status = hold.recorder.status();
        if status == VoiceMessageStatus::Done {
            // Over before it was let go: the microphone failed, or it was left behind.
            let failed = hold.recorder.take().is_some_and(|r| r.is_err());
            let nothing = hold.recorder.length().is_zero();
            self.voice_messages.hold = None;
            if failed {
                let text = if nothing { "Failed to start recording" } else { "Couldn't send your voice message. Please try again." };
                self.toast(crate::i18n::tr(text), true);
            }
            return false;
        }
        if hold.channel != ch {
            return false;
        }
        hold.recorder.keep_alive();
        let (escape, focused, down, pointer) = ui.input_mut(|i| {
            let escape = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            // Typing doesn't reach the draft while recording (Enter would send it).
            i.events.retain(|e| !matches!(e, egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Key { .. } | egui::Event::Copy | egui::Event::Cut | egui::Event::Ime(_)));
            (escape, i.focused, i.pointer.primary_down(), i.pointer.latest_pos())
        });
        let dev_held = hold.dev_release.map(|at| Instant::now() < at);
        let down = dev_held.unwrap_or(down);
        if let (Some(p), None) = (pointer, dev_held) {
            hold.gesture.pointer_at(p.distance(hold.button));
        }
        if escape {
            self.voice_messages.hold = None;
            return false;
        }
        hold.had_focus |= focused;
        if hold.had_focus && !focused {
            // The window lost the keyboard (another window came up, Alt+Tab): the release
            // won't come here, so the recording stops, as Discord's does.
            self.voice_messages.hold = None;
            self.toast(crate::i18n::tr("Voice message recording stopped."), false);
            return false;
        }
        let full = status == VoiceMessageStatus::Full;
        // At Discord's limit the recording stops and goes, unless you are cancelling it.
        if !down || (full && !hold.gesture.cancelling) {
            let hold = self.voice_messages.hold.take().expect("checked above");
            if hold.gesture.release() == Release::Send {
                hold.recorder.finish();
                self.voice_messages.finishing = Some((hold.channel, hold.recorder));
                self.poll_finished_voice_message();
            }
            return false;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        true
    }

    /// Dev aid (`voice-message <secs>` in dev input): `ch`'s microphone button held for
    /// `secs` seconds and let go over it, through the same steps as a real hold.
    pub fn dev_voice_message(&mut self, ctx: &egui::Context, ch: Id, secs: f32) {
        let has_uploads = self.uploads.get(&ch).is_some_and(|u| !u.is_empty());
        if !self.store.channels.get(&ch).is_some_and(|c| self.voice_message_button_shown(ch, c, has_uploads)) {
            log::warn!("voice message: no microphone button in this channel (is the VoiceMessages plugin on?)");
            return;
        }
        if self.voice_messages.hold.is_some() || self.voice_messages.finishing.is_some() {
            return;
        }
        log::info!("voice message: dev input holds the button for {secs} s");
        self.start_voice_message(ctx, ch, egui::Pos2::ZERO);
        if let Some(hold) = &mut self.voice_messages.hold {
            hold.dev_release = Some(Instant::now() + Duration::from_secs_f32(secs.clamp(0.0, 1200.0)));
        }
    }

    /// A released recording's file is ready: send it, or say why not.
    fn poll_finished_voice_message(&mut self) {
        let Some((ch, recorder)) = &self.voice_messages.finishing else { return };
        let ch = *ch;
        let result = match recorder.take() {
            Some(result) => result,
            None if recorder.status() == VoiceMessageStatus::Done => Err("nothing recorded"),
            None => return,
        };
        self.voice_messages.finishing = None;
        match result {
            Ok(rec) if finished(rec.duration_secs) == Finished::TooShort => {
                self.voice_messages.tap_hint = Some((ch, Instant::now()));
            }
            Ok(rec) => self.send_voice_message(ch, rec),
            Err(e) => {
                log::warn!("voice message: {e}");
                self.toast(crate::i18n::tr("Couldn't send your voice message. Please try again."), true);
            }
        }
    }

    /// Send a finished recording to `ch` as Discord's apps do: the file, an empty
    /// message with the voice message flag, its length and waveform.
    fn send_voice_message(&mut self, ch: Id, rec: voice::VoiceMessage) {
        if self.slowmode_left(ch).is_some() {
            self.slowmode_flash = Some((ch, Instant::now()));
            return;
        }
        log::info!("voice message: sending {} bytes, {:.2} s, {} waveform values", rec.ogg.len(), rec.duration_secs, rec.waveform.len());
        let file = Upload { filename: FILE_NAME.into(), description: None, data: UploadData::Memory(rec.ogg.into()), anonymise: Some(false) };
        self.send_prepared_with(ch, String::new(), Some(vec![file]), None, Some(meta(rec.duration_secs, &rec.waveform)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letting_go_sends_unless_dragged_away() {
        let mut g = Gesture::default();
        assert_eq!(g.release(), Release::Send);
        assert_eq!(g.hint(false), "Release to Send");
        // Wandering near the button still sends.
        g.pointer_at(CANCEL_DISTANCE);
        assert_eq!(g.release(), Release::Send);
        // Clearly away: cancel.
        g.pointer_at(CANCEL_DISTANCE + 1.0);
        assert_eq!(g.release(), Release::Cancel);
        assert_eq!(g.hint(false), "Release to Cancel");
        // Back towards the button, but not far enough yet: still cancels (no flicker at
        // the edge).
        g.pointer_at(RESUME_DISTANCE + 10.0);
        assert_eq!(g.release(), Release::Cancel);
        g.pointer_at(RESUME_DISTANCE - 1.0);
        assert_eq!(g.release(), Release::Send);
    }

    #[test]
    fn the_limit_says_so() {
        let mut g = Gesture::default();
        assert_eq!(g.hint(true), "Limit reached! Release to Send");
        g.pointer_at(500.0);
        assert_eq!(g.hint(true), "Limit reached! Release to Cancel");
    }

    #[test]
    fn taps_are_too_short_to_keep() {
        assert_eq!(finished(0.0), Finished::TooShort);
        assert_eq!(finished(0.48), Finished::TooShort);
        assert_eq!(finished(0.5), Finished::Send);
        assert_eq!(finished(1199.5), Finished::Send);
    }

    #[test]
    fn voice_messages_go_where_discord_takes_them() {
        let guild = |kind| Channel { kind, guild_id: Some(Id(1)), ..Default::default() };
        let text = guild(channel_kind::GUILD_TEXT);
        let all = SEND_VOICE_MESSAGES | permissions::ATTACH_FILES | permissions::SEND_MESSAGES;
        // DMs and group DMs: always.
        assert!(may_send(&Channel { kind: channel_kind::DM, ..Default::default() }, None));
        assert!(may_send(&Channel { kind: channel_kind::GROUP_DM, ..Default::default() }, Some(0)));
        // A server channel: all three permissions.
        assert!(may_send(&text, Some(all)));
        assert!(!may_send(&text, Some(all & !SEND_VOICE_MESSAGES)));
        assert!(!may_send(&text, Some(all & !permissions::ATTACH_FILES)));
        assert!(!may_send(&text, Some(all & !permissions::SEND_MESSAGES)));
        // Not known yet: shown, like the rest of the message box.
        assert!(may_send(&text, None));
        // Threads go by Send Messages in Threads.
        let thread = guild(channel_kind::PUBLIC_THREAD);
        assert!(!may_send(&thread, Some(all)));
        assert!(may_send(&thread, Some(SEND_VOICE_MESSAGES | permissions::ATTACH_FILES | SEND_MESSAGES_IN_THREADS)));
        // A forum itself takes posts, not messages.
        assert!(!may_send(&guild(channel_kind::GUILD_FORUM), Some(u64::MAX)));
    }

    #[test]
    fn the_waveform_travels_as_base64() {
        let m = meta(3.5, &[0, 128, 255]);
        assert_eq!(m, VoiceMessageMeta { duration_secs: 3.5, waveform: "AID/".into() });
        assert_eq!(meta(0.6, &[]).waveform, "");
        // RustCord's own player reads it back.
        assert_eq!(crate::audio::waveform_bars(&m.waveform, 3), vec![0.0, 128.0 / 255.0, 1.0]);
    }
}
