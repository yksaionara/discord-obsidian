//! Sounds of your own for new messages, and Quiet Mode (both under Settings →
//! Notifications), and one for joining a call (Voice & Video → Soundboard).
//!
//! A sound can be for everything, for the channel you're reading, or for one
//! person, channel or server ("Notification Sound…" in their right-click
//! menu): the person's own comes before the channel's, that before the
//! server's. Picked files are copied into RustCord's config folder, so that
//! they still play once the original is moved.

use super::guild_menu::{self, footer, primary};
use super::settings::{field_label, note, section, subheading, toggle_row, volume_slider};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::quiet::{Hours, MAX_HOURS};
use crate::style::{icon, medium, Theme};
use discord::model::{channel_kind, Id};
use eframe::egui::{self, vec2, Align, FontId, Layout, RichText, Sense, Ui};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// The largest file taken for a sound.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// How many people, channels and servers can have a sound of their own.
const MAX_SOUNDS: usize = 200;
const AUDIO_EXTS: [&str; 6] = ["mp3", "ogg", "wav", "flac", "m4a", "aac"];

/// Whose messages a sound is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundFor {
    /// Every message that alerts.
    All,
    /// Those in the channel you're reading.
    Reading,
    /// Not messages: you joining a server's voice channel.
    Joining,
    Guild(Id),
    Channel(Id),
    User(Id),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageSound {
    pub of: SoundFor,
    /// What the person, channel or server was called when it was picked.
    pub label: String,
    /// The file in RustCord's sounds folder; empty: no sound at all.
    pub file: String,
    /// What the file was called.
    pub name: String,
    /// 0 to 100 %, on top of the notification volume.
    pub volume: f32,
}

impl Default for MessageSound {
    fn default() -> Self {
        MessageSound { of: SoundFor::All, label: String::new(), file: String::new(), name: String::new(), volume: 100.0 }
    }
}

/// The sound for a message (None: Discord's): the closest one to it.
/// `parent` is the channel a thread belongs to.
fn pick(sounds: &[MessageSound], guild: Option<Id>, channel: Id, parent: Option<Id>, author: Id, reading: bool) -> Option<&MessageSound> {
    let of = |wanted: SoundFor| sounds.iter().find(|s| s.of == wanted);
    of(SoundFor::User(author))
        .or_else(|| of(SoundFor::Channel(channel)))
        .or_else(|| parent.and_then(|p| of(SoundFor::Channel(p))))
        .or_else(|| guild.and_then(|g| of(SoundFor::Guild(g))))
        .or_else(|| if reading { of(SoundFor::Reading) } else { None })
        .or_else(|| of(SoundFor::All))
}

/// The dialog of one person, channel or server.
#[derive(Clone)]
pub struct SoundDialog {
    of: SoundFor,
    label: String,
}

/// What a row's drop-down was asked for.
enum Choice {
    Discord,
    Silent,
    File,
}

impl RustCord {
    fn sounds_dir(&self) -> Option<PathBuf> {
        Some(self.config_dir.as_ref()?.join("notification-sounds"))
    }

    /// The new message's sound: your own for it, or Discord's.
    pub(crate) fn message_sound(&mut self, guild: Option<Id>, channel: Id, author: Id, reading: bool) {
        let parent = self.store.channels.get(&channel).filter(|c| channel_kind::is_thread(c.kind)).and_then(|c| c.parent_id);
        match pick(&self.prefs.message_sounds, guild, channel, parent, author, reading).cloned() {
            Some(sound) => self.play_own_sound(&sound),
            None => self.audio.cue(crate::audio::Cue::Message, self.cue_volume(crate::audio::Cue::Message)),
        }
    }

    /// A sound's file, as long as it's still in the folder.
    fn sound_bytes(&mut self, file: &str) -> Option<Arc<[u8]>> {
        if let Some((_, bytes)) = self.sound_files.iter().find(|(f, _)| f == file) {
            return Some(bytes.clone());
        }
        let bytes: Arc<[u8]> = std::fs::read(self.sounds_dir()?.join(file)).ok()?.into();
        if self.sound_files.len() >= 4 {
            self.sound_files.remove(0);
        }
        self.sound_files.push((file.to_string(), bytes.clone()));
        Some(bytes)
    }

    /// Your own sound for joining a server's voice channel, if you picked one.
    pub(crate) fn join_sound(&self) -> Option<&MessageSound> {
        self.prefs.message_sounds.iter().find(|s| s.of == SoundFor::Joining && !s.file.is_empty())
    }

    /// Plays it to the call you've just joined, as your voice: nothing while
    /// you're muted or can't speak there. You hear it too.
    pub(crate) fn play_join_sound(&mut self) {
        let Some(sound) = self.join_sound().cloned() else { return };
        let Some(bytes) = self.sound_bytes(&sound.file) else { return };
        let volume = (sound.volume / 100.0).clamp(0.0, 1.0);
        if volume > 0.0 && self.sound_file_to_mic(bytes.clone(), volume) {
            self.audio.own_sound(bytes, self.own_volume(&sound));
        }
    }

    /// How loud you hear a sound of yours.
    fn own_volume(&self, sound: &MessageSound) -> f32 {
        let volume = (sound.volume / 100.0).clamp(0.0, 1.0);
        if sound.of == SoundFor::Joining {
            // (As a soundboard sound, which is how the others get it.)
            return volume * self.voice_ui.prefs.soundboard_volume / 100.0 * self.voice_ui.prefs.output_volume / 100.0;
        }
        // (As loud as Discord plays its own message sound.)
        crate::audio::Cue::Message.gain(self.cue_volume(crate::audio::Cue::Message)) * volume
    }

    /// Settings → Voice & Video → Soundboard: that sound.
    pub(super) fn join_sound_ui(&mut self, ui: &mut Ui, t: &Theme) {
        ui.add_space(24.0);
        field_label(ui, t, "Your Own Entrance Sound");
        note(ui, t, "A sound file of yours, played through your microphone when you join a server's voice channel: its first 10 seconds, in place of the one above. The others hear it as your voice, and nothing plays while you're muted. No Nitro needed.");
        ui.add_space(8.0);
        self.sound_row(ui, t, SoundFor::Joining, "", None);
    }

    fn play_own_sound(&mut self, sound: &MessageSound) {
        if sound.file.is_empty() {
            return;
        }
        // Gone from the folder: Discord's sound rather than none.
        let Some(bytes) = self.sound_bytes(&sound.file) else { return self.audio.cue(crate::audio::Cue::Message, self.cue_volume(crate::audio::Cue::Message)) };
        self.audio.own_sound(bytes, self.own_volume(sound));
    }

    /// "Notification Sound…" of a person, channel or server.
    pub(crate) fn open_sound_dialog(&mut self, of: SoundFor) {
        let label = match of {
            SoundFor::Guild(g) => self.store.guilds.get(&g).map(|gs| gs.guild.name.clone()),
            SoundFor::Channel(c) => self.store.channels.get(&c).map(|c| if c.guild_id.is_some() { format!("#{}", crate::store::Store::channel_label(c)) } else { self.store.label(c) }),
            SoundFor::User(u) => self.store.users.get(&u).map(|u| u.display_name().to_string()),
            SoundFor::All | SoundFor::Reading | SoundFor::Joining => None,
        };
        self.sound_dialog = Some(SoundDialog { of, label: label.unwrap_or_default() });
    }

    pub(crate) fn sound_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.sound_dialog.clone() else { return };
        let t = self.theme.clone();
        let mut done = false;
        let out = guild_menu::dialog(ctx, &t, tr("Notification Sound"), Some(&dialog.label), 460.0, |ui| {
            ui.label(RichText::new(tr("Plays for messages from here that notify you.")).size(14.0).color(t.text_muted));
            ui.add_space(12.0);
            self.sound_row(ui, &t, dialog.of, &dialog.label, None);
            ui.add_space(20.0);
            footer(ui, |ui| done |= primary(ui, &t, "Done").clicked());
        });
        if done || out {
            self.sound_dialog = None;
        }
    }

    /// One sound: `title` (none in its own dialog), a drop-down with Discord's
    /// sound, none and a file of yours, a button to hear it, its volume.
    fn sound_row(&mut self, ui: &mut Ui, t: &Theme, of: SoundFor, label: &str, title: Option<&str>) {
        let at = self.prefs.message_sounds.iter().position(|s| s.of == of);
        let now = at.map(|i| self.prefs.message_sounds[i].clone());
        let own = !matches!(of, SoundFor::All | SoundFor::Reading | SoundFor::Joining);
        let joining = of == SoundFor::Joining;
        let unset = if joining { tr("None") } else if own { tr("Same as everywhere else") } else { tr("Discord's sound") };
        let mut choice = None;
        let mut play = false;
        let mut remove = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if let Some(title) = title {
                let (r, _) = ui.allocate_exact_size(vec2((ui.available_width() - 300.0).max(80.0), 36.0), Sense::hover());
                let shown = super::elide_text_emoji(ui, title, &medium(16.0), r.width());
                super::paint_text_emoji(ui, ui.painter(), r.left_center(), &shown, medium(16.0), t.header_primary);
            }
            let buttons = 40.0 + if title.is_some() && own { 40.0 } else { 0.0 };
            let text = match &now {
                None => unset.to_string(),
                Some(s) if s.file.is_empty() => tr("No sound").to_string(),
                Some(s) => s.name.clone(),
            };
            super::select::Select::from_id_salt(("message_sound", label, format!("{of:?}"))).width((ui.available_width() - buttons).max(120.0)).selected_text(text).show_ui(ui, |ui| {
                if super::select::option(ui, now.is_none(), unset).clicked() {
                    choice = Some(Choice::Discord);
                }
                if !joining && super::select::option(ui, now.as_ref().is_some_and(|s| s.file.is_empty()), tr("No sound")).clicked() {
                    choice = Some(Choice::Silent);
                }
                if super::select::option(ui, now.as_ref().is_some_and(|s| !s.file.is_empty()), tr("Choose a file…")).clicked() {
                    choice = Some(Choice::File);
                }
            });
            play = super::button::icon_button(ui, t, icon::PLAY, super::button::Size::Sm, tr("Play")).on_hover_text(tr("Play")).clicked();
            if title.is_some() && own {
                remove = super::button::icon_button(ui, t, icon::CLOSE, super::button::Size::Sm, tr("Remove")).on_hover_text(tr("Remove")).clicked();
            }
        });
        if let Some(i) = at.filter(|&i| !self.prefs.message_sounds[i].file.is_empty()) {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr("Volume")).size(13.0).color(t.text_muted));
                let r = volume_slider(ui, t, &mut self.prefs.message_sounds[i].volume, 100.0, 200.0);
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    self.save_prefs();
                    play = true;
                }
            });
        }
        ui.add_space(8.0);
        match choice {
            Some(Choice::Discord) => remove = true,
            Some(Choice::Silent) => {
                self.set_message_sound(MessageSound { of, label: label.to_string(), ..Default::default() });
            }
            Some(Choice::File) => match self.pick_sound_file() {
                Some(Ok((file, name))) => {
                    self.set_message_sound(MessageSound { of, label: label.to_string(), file, name, volume: now.as_ref().map_or(100.0, |s| s.volume) });
                    play = true;
                }
                Some(Err(e)) => self.toast(e, true),
                None => {}
            },
            None => {}
        }
        if remove {
            self.prefs.message_sounds.retain(|s| s.of != of);
            self.tidy_sounds();
        }
        if play {
            match self.prefs.message_sounds.iter().find(|s| s.of == of).cloned() {
                Some(s) => self.play_own_sound(&s),
                None if joining => {}
                None if own => {
                    match self.prefs.message_sounds.iter().find(|s| s.of == SoundFor::All).cloned() {
                        Some(s) => self.play_own_sound(&s),
                        None => self.audio.cue(crate::audio::Cue::Message, self.cue_volume(crate::audio::Cue::Message)),
                    }
                }
                None => self.audio.cue(crate::audio::Cue::Message, self.cue_volume(crate::audio::Cue::Message)),
            }
        }
    }

    fn set_message_sound(&mut self, sound: MessageSound) {
        let sounds = &mut self.prefs.message_sounds;
        match sounds.iter().position(|s| s.of == sound.of) {
            Some(i) => sounds[i] = sound,
            None if sounds.len() < MAX_SOUNDS => sounds.push(sound),
            None => return,
        }
        self.tidy_sounds();
    }

    /// Saves the choices, and deletes files none of them uses any more.
    fn tidy_sounds(&mut self) {
        self.save_prefs();
        self.sound_files.retain(|(f, _)| self.prefs.message_sounds.iter().any(|s| s.file == *f));
        let Some(files) = self.sounds_dir().and_then(|d| std::fs::read_dir(d).ok()) else { return };
        for entry in files.flatten() {
            let name = entry.file_name();
            if !self.prefs.message_sounds.iter().any(|s| name == s.file.as_str()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Lets you choose a file and copies it into RustCord's folder: (its name
    /// there, what it was called), or why it can't be used.
    fn pick_sound_file(&self) -> Option<Result<(String, String), String>> {
        let path = crate::file_dialog::new().set_title(tr("Choose a sound")).add_filter(tr("Sounds"), &AUDIO_EXTS).pick_file()?;
        let name = path.file_name()?.to_string_lossy().into_owned();
        Some(self.keep_sound(&path, name))
    }

    fn keep_sound(&self, path: &std::path::Path, name: String) -> Result<(String, String), String> {
        let cant = |e: String| trf("Couldn't use this sound: {error}", &[("error", &e)]);
        if std::fs::metadata(path).map_err(|e| cant(e.to_string()))?.len() > MAX_BYTES {
            return Err(cant(trf("it is larger than {n} MB", &[("n", &(MAX_BYTES / 1024 / 1024))])));
        }
        let bytes: Arc<[u8]> = std::fs::read(path).map_err(|e| cant(e.to_string()))?.into();
        crate::audio::playable(bytes.clone()).map_err(cant)?;
        // Named by what's in it: the same file picked twice is kept once.
        let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).filter(|e| AUDIO_EXTS.contains(&e.as_str())).unwrap_or_else(|| "mp3".into());
        let file = format!("{hash:016x}.{ext}");
        let dir = self.sounds_dir().ok_or_else(|| cant(tr("Discord Obsidian has no folder to keep it in").into()))?;
        std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(&file), &bytes)).map_err(|e| cant(e.to_string()))?;
        Ok((file, name))
    }

    /// Settings → Notifications → Sounds: the sounds of your own.
    pub(super) fn message_sounds_ui(&mut self, ui: &mut Ui, t: &Theme) {
        subheading(ui, t, "Your Own Sounds");
        note(ui, t, "Play a file of yours for new messages. For one person, channel or server: right-click them and select Notification Sound.");
        ui.add_space(8.0);
        self.sound_row(ui, t, SoundFor::All, "", Some(tr("New Message")));
        self.sound_row(ui, t, SoundFor::Reading, "", Some(tr("In the channel I'm reading")));
        let own: Vec<(SoundFor, String)> = self.prefs.message_sounds.iter().filter(|s| !matches!(s.of, SoundFor::All | SoundFor::Reading | SoundFor::Joining)).map(|s| (s.of, s.label.clone())).collect();
        for (of, label) in own {
            self.sound_row(ui, t, of, &label, Some(&label));
        }
        ui.add_space(16.0);
    }

    /// Settings → Notifications → Quiet Mode, section `i`.
    pub(super) fn quiet_ui(&mut self, ui: &mut Ui, t: &Theme, i: usize) {
        section(ui, t, i, "Quiet Mode");
        let now = chrono::Local::now();
        let until = self.prefs.quiet.quiet_until(now);
        let clock = |end: chrono::DateTime<chrono::Local>| crate::dates::format(&end, crate::dates::Format::ClockTime);
        let state = match until {
            None => tr("No notifications, message sounds or flashing taskbar button on this PC, while your status stays as it is. Nobody can see that it's on.").to_string(),
            Some(None) => tr("On until you turn it off.").to_string(),
            Some(Some(end)) => trf("On until {time}.", &[("time", &clock(end))]),
        };
        let mut changed = false;
        if let Some(on) = toggle_row(ui, t, "Quiet Mode", &state, until.is_some()) {
            if on {
                self.prefs.quiet.turn_on(now, None);
            } else {
                self.prefs.quiet.turn_off(now);
            }
            changed = true;
        }
        if until.is_some() && self.prefs.quiet.on {
            let left = self.prefs.quiet.until.is_some();
            super::select::Select::from_id_salt("quiet_for").width(ui.available_width().min(280.0)).selected_text(if left { state.clone() } else { tr("Until I turn it back on").to_string() }).show_ui(ui, |ui| {
                for (seconds, label) in guild_menu::MUTE_TIMES {
                    // (Mute's last choice is "Until I turn it back on": here, off.)
                    if super::select::option(ui, false, if seconds < 0 { tr("Until I turn it off") } else { tr(label) }).clicked() {
                        self.prefs.quiet.turn_on(now, (seconds > 0).then_some(seconds));
                        changed = true;
                    }
                }
            });
            ui.add_space(16.0);
        }
        if let Some(on) = toggle_row(ui, t, "Let Calls Ring", "Incoming calls ring in Quiet Mode too.", self.prefs.quiet.calls) {
            self.prefs.quiet.calls = on;
            changed = true;
        }
        field_label(ui, t, "Quiet Hours");
        note(ui, t, "Quiet Mode turns itself on at these times.");
        ui.add_space(8.0);
        let mut gone = None;
        for (n, hours) in self.prefs.quiet.hours.iter_mut().enumerate() {
            let before = *hours;
            hours_row(ui, t, n, hours, &mut gone);
            changed |= *hours != before;
        }
        if let Some(n) = gone {
            self.prefs.quiet.hours.remove(n);
            changed = true;
        }
        if self.prefs.quiet.hours.len() < MAX_HOURS && super::button::Button::secondary(tr("Add Hours")).size(super::button::Size::Sm).icon(icon::ADD).show(ui, t).clicked() {
            self.prefs.quiet.hours.push(Hours::default());
            changed = true;
        }
        if changed {
            self.save_prefs();
        }
        ui.add_space(8.0);
    }
}

/// One set of hours: the days as round buttons, from, to, and remove.
fn hours_row(ui: &mut Ui, t: &Theme, n: usize, hours: &mut Hours, gone: &mut Option<usize>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for day in 0..7u8 {
            let (r, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
            let on = hours.days & (1 << day) != 0;
            let name = chrono::NaiveDate::from_ymd_opt(2026, 6, 1 + u32::from(day)).map_or("", |d| crate::dates::weekday(&d));
            super::a11y(&resp, egui::WidgetType::Checkbox, name);
            let fill = if on { t.accent } else if resp.hovered() { t.bg_hover } else { crate::style::overlay(0.12) };
            ui.painter().circle_filled(r.center(), 16.0, fill);
            // (Two letters are enough to tell them apart.)
            let short: String = name.chars().take(2).collect();
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, short, medium(13.0), if on { egui::Color32::WHITE } else { t.text_normal });
            if resp.on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                hours.days ^= 1 << day;
            }
        }
        ui.add_space(6.0);
        time_pick(ui, ("quiet_from", n), &mut hours.from);
        ui.label(RichText::new("–").color(t.text_muted));
        time_pick(ui, ("quiet_to", n), &mut hours.to);
        if super::button::icon_button(ui, t, icon::CLOSE, super::button::Size::Sm, tr("Remove")).on_hover_text(tr("Remove")).clicked() {
            *gone = Some(n);
        }
    });
    ui.add_space(10.0);
}

/// A time of day, every half hour, written the way your clock is.
fn time_pick(ui: &mut Ui, salt: impl std::hash::Hash, minutes: &mut u16) {
    let label = |m: u16| {
        let at = chrono::Local::now().date_naive().and_hms_opt(u32::from(m / 60) % 24, u32::from(m % 60), 0).and_then(|d| d.and_local_timezone(chrono::Local).earliest());
        at.map_or_else(|| format!("{:02}:{:02}", m / 60, m % 60), |at| crate::dates::format(&at, crate::dates::Format::ClockTime))
    };
    super::select::Select::from_id_salt(salt).width(112.0).selected_text(RichText::new(label(*minutes)).font(FontId::proportional(14.0))).show_ui(ui, |ui| {
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            for half in 0..48u16 {
                if super::select::option(ui, *minutes == half * 30, label(half * 30)).clicked() {
                    *minutes = half * 30;
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closest_sound_wins() {
        let sound = |of: SoundFor| MessageSound { of, name: format!("{of:?}"), ..Default::default() };
        let (guild, channel, thread, person) = (Id(1), Id(2), Id(3), Id(4));
        let mut sounds = vec![sound(SoundFor::All)];
        let of = |s: &[MessageSound], reading: bool| pick(s, Some(guild), thread, Some(channel), person, reading).map(|s| s.of);
        assert_eq!(of(&[], false), None);
        assert_eq!(of(&sounds, true), Some(SoundFor::All));
        for (closer, while_reading_only) in [(SoundFor::Reading, true), (SoundFor::Guild(guild), false), (SoundFor::Channel(channel), false), (SoundFor::Channel(thread), false), (SoundFor::User(person), false)] {
            let before = of(&sounds, false);
            sounds.push(sound(closer));
            assert_eq!(of(&sounds, true), Some(closer));
            assert_eq!(of(&sounds, false), if while_reading_only { before } else { Some(closer) });
        }
        // Someone else, elsewhere.
        assert_eq!(pick(&sounds, None, Id(9), None, Id(8), false).map(|s| s.of), Some(SoundFor::All));
    }

    #[test]
    fn sounds_are_saved_with_their_ids_as_text() {
        let sound = MessageSound { of: SoundFor::Channel(Id(123)), label: "#general".into(), file: "a.mp3".into(), name: "ding.mp3".into(), volume: 60.0 };
        let json = serde_json::to_string(&sound).unwrap();
        assert!(json.contains(r#"{"channel":"123"}"#), "{json}");
        assert_eq!(serde_json::from_str::<MessageSound>(&json).unwrap(), sound);
    }
}
