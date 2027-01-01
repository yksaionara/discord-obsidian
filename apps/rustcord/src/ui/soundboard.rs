//! Discord's soundboard: the picker (call bar / Voice Connected panel), sending
//! a sound to the call, and playing the sounds people send
//! (VOICE_CHANNEL_EFFECT_SEND). Sounds aren't part of the voice stream: every
//! client downloads and plays them itself, so without this RustCord users heard
//! nothing when someone used the soundboard.
//!
//! With the MicSoundboard plugin on, a sound Discord's soundboard won't play
//! in the call (`rencord::plugins::mic_soundboard` decides) is decoded here
//! and mixed into your outgoing voice by the call (`voice::VoiceHandle::play_mic_sound`).

use super::SizedOffScreen;
use crate::app::RustCord;
use crate::style::{bold_font, icon, icon_font, overlay, Theme};
use discord::model::Id;
use rencord::plugins::mic_soundboard::{self as mic, Blocked, Facts, Route};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Margin, Order, Rect, Sense, Stroke, TextEdit, Ui};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Segoe Fluent "Audio" (a speaker with waves): the soundboard button.
pub const SOUNDBOARD: &str = "\u{E995}";
/// Temp data: the voice panel's soundboard button, as last drawn.
pub const BUTTON_RECT: &str = "voice_panel_soundboard_rect";
const PICKER_W: f32 = 500.0;
const PICKER_H: f32 = 480.0;
/// Discord's USE_EXTERNAL_SOUNDS: other servers' sounds in this server's calls.
const USE_EXTERNAL_SOUNDS: u64 = 1 << 45;
/// MicSoundboard's send to Discord, answered whatever the status.
const SEND_CHECKED: &str = "soundboard-send-checked";
/// A sound's tooltip line when it goes through your mic (MicSoundboard).
const THROUGH_MIC: &str = "Plays through your mic: the others in the call hear it as your voice.";

#[derive(Clone, Debug)]
pub struct Sound {
    pub id: Id,
    pub name: String,
    /// Discord's per-sound volume (0–1).
    pub volume: f32,
    pub emoji_id: Option<Id>,
    pub emoji_name: Option<String>,
    /// `None` for Discord's default sounds.
    pub guild: Option<Id>,
    pub available: bool,
}

impl Sound {
    fn parse(v: &Value, guild: Option<Id>) -> Option<Sound> {
        Some(Sound {
            id: Id::from_value(&v["sound_id"])?,
            name: v["name"].as_str().unwrap_or("Sound").to_string(),
            volume: v["volume"].as_f64().unwrap_or(1.0) as f32,
            emoji_id: Id::from_value(&v["emoji_id"]),
            emoji_name: v["emoji_name"].as_str().filter(|s| !s.is_empty()).map(String::from),
            guild: guild.or_else(|| Id::from_value(&v["guild_id"])),
            available: v["available"].as_bool().unwrap_or(true),
        })
    }

    pub fn url(id: Id) -> String {
        format!("https://cdn.discordapp.com/soundboard-sounds/{id}")
    }
}

/// What Discord is sent to play `sound` in a call, with the name of its emoji
/// (left out when RustCord doesn't know it), as its web client sends it.
fn sent(sound: &Sound, emoji: Option<String>) -> Value {
    let mut body = serde_json::json!({ "sound_id": sound.id.to_string(), "emoji_id": sound.emoji_id.map(|id| id.to_string()) });
    if let Some(name) = emoji {
        body["emoji_name"] = name.into();
    }
    if let Some(guild) = sound.guild {
        body["source_guild_id"] = guild.to_string().into();
    }
    body
}

/// A downloaded sound keeps its sender and call until it is actually played.
struct PendingSound {
    emoji: Option<String>,
    gain: f32,
    user: Option<Id>,
    /// The call it was played in: its channel and when you joined it (`None`:
    /// the picker's preview).
    call: Option<(Id, Option<Instant>)>,
}

impl PendingSound {
    fn allowed(&self, call: Option<(Id, Option<Instant>)>, deafened: bool, muted: bool) -> bool {
        self.call.is_none() || (self.call == call && !deafened && !muted)
    }
}

/// The call a sound for your mic was played in: its connection
/// (`VoiceSession::gen`) and channel. A moderator may move you on the same one.
type MicCall = (u64, Id);

struct Effect {
    call: MicCall,
    user: Id,
    emoji: Option<String>,
    start: Instant,
    duration: Duration,
    sound: bool,
    premium: bool,
}

fn reaction_body(emoji: &str) -> Value {
    serde_json::json!({ "emoji_id": null, "emoji_name": emoji, "animation_type": 1, "animation_id": 0 })
}

#[derive(Default)]
pub struct Soundboard {
    effects: Vec<Effect>,
    /// The picker: the button it hangs from and the frame it opened.
    pub open: Option<(Rect, u64)>,
    pub search: String,
    /// Each server's sounds (SOUNDBOARD_SOUNDS), once asked for.
    pub guild_sounds: HashMap<Id, Vec<Sound>>,
    pub requested: bool,
    /// Downloads to play when they land: URL → sounds with their sender and call.
    pending: HashMap<String, Vec<PendingSound>>,
    /// Downloads to send through your mic when they land (MicSoundboard):
    /// URL → volume and the call they were played in ([`MicCall`]).
    mic_pending: HashMap<String, (f32, MicCall)>,
    /// Sounds sent to Discord with MicSoundboard on: the request's tag, the
    /// sound and its call, kept until Discord answers. A refused one goes
    /// through your mic instead.
    sent: Vec<(String, Sound, MicCall)>,
    /// How many were sent so, for their tags.
    sends: u64,
    /// The last sound you sent, so its echo from the gateway doesn't play twice.
    last_sent: Option<(Id, Instant)>,
    volume_open: bool,
    /// Your entrance sound, waiting for the server's sounds to arrive:
    /// (call channel, sound, the server it's from (0: Discord's), asked at).
    entrance: Option<(Id, Id, Id, Instant)>,
    /// "Join Without Entrance Sound": the channel joined that way (Discord's
    /// tempMutedChannel), so its first connect stays quiet.
    pub quiet_join: Option<Id>,
    /// The picker is choosing an entrance sound for this server (0: All
    /// Servers) instead of playing one.
    choose_for: Option<Id>,
    /// The other applications playing sound, for MicSoundboard's app picker.
    pub mic_apps: MicApps,
    /// The last live application audio state sent to the backend: call gen,
    /// channel, application and volume.
    mic_app_sent: Option<(u64, Id, String, f32)>,
}

/// MicSoundboard's note for a sound that can't play.
fn blocked_note(why: Blocked) -> &'static str {
    match why {
        Blocked::Deafened => "You can't use the soundboard while deafened.",
        Blocked::Muted => "You're muted. Unmute to play sounds through your mic.",
        Blocked::ServerMuted => "You're server muted, so sounds can't play through your mic.",
        Blocked::CantSpeak => "You can't speak in this channel, so sounds can't play through your mic.",
    }
}

impl Soundboard {
    fn cancel_pending(&mut self, user: Id) {
        self.pending.retain(|_, sounds| {
            sounds.retain(|sound| sound.user != Some(user));
            !sounds.is_empty()
        });
    }

    /// A download some sound waits for.
    pub fn waiting(&self, url: &str) -> bool {
        self.pending.contains_key(url) || self.mic_pending.contains_key(url)
    }
}

/// The other applications playing sound, listed off the UI thread for
/// MicSoundboard's application picker.
#[derive(Default)]
pub struct MicApps {
    listing: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    pub names: Vec<String>,
    listed: bool,
}

impl MicApps {
    /// Collect the last listing, and keep repainting while one runs.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.listing else { return };
        match rx.try_recv() {
            Ok(names) => {
                self.names = names;
                self.listed = true;
                self.listing = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.listing = None;
                self.listed = true;
            }
        }
    }

    /// List the applications playing sound now (if a listing isn't running).
    pub fn refresh(&mut self) {
        if self.listing.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.listing = Some(rx);
        let spawned = std::thread::Builder::new().name("rustcord-mic-apps".into()).spawn(move || {
            let _ = tx.send(voice::stream_audio_apps());
        });
        if spawned.is_err() {
            self.listing = None;
        }
    }

    /// List once, the first time the picker is shown.
    pub fn ensure_listed(&mut self) {
        if !self.listed && self.listing.is_none() {
            self.refresh();
        }
    }
}

/// A call's MicSoundboard facts for one sound (`call_guild`: the call's server).
fn for_sound(call: Facts, s: &Sound, call_guild: Option<Id>) -> Facts {
    Facts { own_sound: s.guild.is_none() || s.guild == call_guild, available: s.available, ..call }
}

/// Look up a sound among Discord's (`from` 0) or a server's.
fn find_sound<'a>(defaults: &'a [Sound], guild_sounds: &'a HashMap<Id, Vec<Sound>>, id: Id, from: Id) -> Option<&'a Sound> {
    if from == Id(0) { defaults.iter().find(|s| s.id == id) } else { guild_sounds.get(&from)?.iter().find(|s| s.id == id) }
}

impl RustCord {
    pub fn soundboard_open(&self) -> bool {
        self.soundboard.open.is_some()
    }

    pub fn soundboard_anchor(&mut self, anchor: Rect) {
        if let Some(o) = self.soundboard.open.as_mut() {
            if o.0.center().distance(anchor.center()) < 400.0 {
                o.0 = anchor;
            }
        }
    }

    /// The soundboard button: open the picker above it (or close it).
    pub fn toggle_soundboard(&mut self, anchor: Rect) {
        if self.soundboard.open.take().is_some() {
            return;
        }
        self.soundboard.choose_for = None;
        self.soundboard.open = Some((anchor, self.ctx.cumulative_pass_nr()));
        self.soundboard.search.clear();
        self.want_default_sounds();
        self.request_guild_sounds();
    }

    /// Ask Discord for its own sounds, once.
    fn want_default_sounds(&mut self) {
        self.api_get_once("soundboard-defaults", "/soundboard-sounds/catalog");
    }

    /// Ask Discord for every server's sounds (gateway op 31), once.
    fn request_guild_sounds(&mut self) {
        if !self.soundboard.requested {
            self.soundboard.requested = true;
            let ids: Vec<String> = self.store.guilds.keys().map(|g| g.to_string()).collect();
            self.backend.send(crate::backend::Command::GatewaySend(serde_json::json!({ "op": 31, "d": { "guild_ids": ids } })));
        }
    }

    /// Your entrance sound (Nitro), when a call in a server first connects, as
    /// in Discord: the sound picked for that server, else the one for All
    /// Servers. "Join Without Entrance Sound" skips it once.
    pub fn entrance_sound(&mut self) {
        let Some((guild, channel)) = self.voice.as_ref().and_then(|v| Some((v.guild?, v.channel))) else { return };
        if self.soundboard.quiet_join.take() == Some(channel) {
            return;
        }
        if self.join_sound().is_some() {
            return self.play_join_sound();
        }
        if !self.can_use_entrance_sounds() {
            return;
        }
        let Some((sound, from)) = self.account_proto.join_sound(guild).or_else(|| self.account_proto.join_sound(Id(0))) else { return };
        if from == Id(0) {
            self.want_default_sounds();
        } else {
            self.request_guild_sounds();
        }
        self.soundboard.entrance = Some((channel, sound, from, Instant::now()));
        self.entrance_ready();
    }

    /// Play the waiting entrance sound once its server's sounds are known
    /// (Discord checks it's still there, usable here, and that you're not
    /// server-muted or suppressed), then show it to the call.
    fn entrance_ready(&mut self) {
        let Some((channel, id, from, asked)) = self.soundboard.entrance else { return };
        let in_call = self.voice.as_ref().is_some_and(|v| v.channel == channel && v.connected);
        if !in_call || asked.elapsed() > Duration::from_secs(15) {
            self.soundboard.entrance = None;
            return;
        }
        let sound = if from == Id(0) {
            match self.default_sounds() {
                Some(list) => list.into_iter().find(|s| s.id == id),
                None => return,
            }
        } else {
            match self.soundboard.guild_sounds.get(&from) {
                Some(list) => list.iter().find(|s| s.id == id).cloned(),
                None => return,
            }
        };
        self.soundboard.entrance = None;
        let Some(sound) = sound.filter(|s| s.available) else { return };
        let Some(ch) = self.store.channels.get(&channel) else { return };
        let own = sound.guild.is_none() || sound.guild == ch.guild_id;
        if !own && !self.store.channel_perms(ch).is_some_and(|p| p & USE_EXTERNAL_SOUNDS != 0) {
            return;
        }
        let me = self.store.me_id().unwrap_or_default();
        let flags = self.store.voice_flags_in(channel, me);
        if flags.server_mute || flags.suppress {
            return;
        }
        self.soundboard.last_sent = Some((sound.id, Instant::now()));
        self.play_sound_from(sound.id, sound.volume, Some(me), super::emoji_image(sound.emoji_id, sound.emoji_name.as_deref(), false));
        // Discord's premium entrance animation, one of ids 10-15 at random.
        let body = serde_json::json!({ "animation_type": 0, "animation_id": 10 + rand::random::<u8>() % 6 });
        self.api("entrance-sound", reqwest::Method::POST, format!("/channels/{channel}/custom-call-sounds"), Some(body));
    }

    /// Entrance sounds are full Nitro's (Discord's CUSTOM_CALL_SOUNDS, tier 2
    /// only: not Nitro Basic or Classic).
    fn can_use_entrance_sounds(&self) -> bool {
        self.store.me.as_ref().and_then(|m| m.premium_type) == Some(2)
    }

    /// Discord's own sounds. None: the answer isn't here yet.
    fn default_sounds(&self) -> Option<Vec<Sound>> {
        let answer = self.api_result("soundboard-defaults")?;
        let list = answer.as_ref().ok().and_then(|v| v["default_sounds"].as_array());
        Some(list.into_iter().flatten().filter_map(|s| Sound::parse(s, None)).collect())
    }

    /// Save the entrance sound for a server (0: All Servers) to your Discord
    /// settings, or take it away.
    fn set_entrance_sound(&mut self, guild: Id, sound: Option<(Id, Id)>) {
        match self.account_proto.set_join_sound(guild, sound) {
            Ok(patch) => {
                self.apply_proto_settings();
                self.api("us:proto", reqwest::Method::PATCH, "/users/@me/settings-proto/1", Some(serde_json::json!({ "settings": patch })));
            }
            Err(e) => self.toast(crate::i18n::trf("Couldn't change that setting: {e}", &[("e", &e)]), true),
        }
    }

    /// Settings → Voice & Video → Entrance Sounds, as in Discord: pick a
    /// server (or All Servers), then see, preview, change or remove its sound.
    pub fn entrance_sounds_setting(&mut self, ui: &mut Ui, t: &Theme) {
        super::settings::field_label(ui, t, "Entrance Sounds");
        super::settings::note(ui, t, "Choose a Soundboard sound to automatically play whenever you join a voice channel. Right-click on a voice channel to join without playing your entrance sound.");
        ui.add_space(8.0);
        // (Discord loads every sound when the setting shows, to name them.)
        self.want_default_sounds();
        self.request_guild_sounds();
        let defaults = self.default_sounds().unwrap_or_default();
        let key_id = egui::Id::new("entrance_sound_guild");
        let mut key = Id(ui.data(|d| d.get_temp::<u64>(key_id)).unwrap_or(0));
        if key != Id(0) && !self.store.guilds.contains_key(&key) {
            key = Id(0);
        }
        let name_of = |g: Id| if g == Id(0) { crate::i18n::tr("All Servers").to_string() } else { self.store.guilds.get(&g).map(|s| s.guild.name.clone()).unwrap_or_default() };
        let mut guilds: Vec<Id> = self.store.guild_order.iter().copied().filter(|g| self.store.guilds.contains_key(g)).collect();
        guilds.extend(self.store.guilds.keys().copied().filter(|g| !self.store.guild_order.contains(g)));
        let w = ui.available_width().min(660.0);
        let mut picked = key;
        crate::ui::select::Select::from_id_salt("entrance_sound_guild").width(w).selected_text(name_of(key)).show_ui(ui, |ui| {
            for g in std::iter::once(Id(0)).chain(guilds.iter().copied()) {
                let r = crate::ui::select::option(ui, g == key, name_of(g));
                // The sound each server has, as a pill at the row's end.
                if let Some(s) = self.account_proto.join_sound(g).and_then(|(id, from)| find_sound(&defaults, &self.soundboard.guild_sounds, id, from)) {
                    sound_pill(ui, t, r.rect, s);
                }
                if r.clicked() {
                    picked = g;
                }
            }
        });
        if picked != key {
            ui.data_mut(|d| d.insert_temp(key_id, picked.0));
            key = picked;
        }
        ui.add_space(16.0);
        // "Choose a sound", with Nitro's wheel.
        let title = crate::i18n::tr("Choose a sound");
        let galley = ui.painter().layout_no_wrap(title.to_string(), bold_font(14.0), t.header_primary);
        let (head, _) = ui.allocate_exact_size(vec2(w, galley.size().y.max(16.0)), Sense::hover());
        let gw = galley.size().x;
        ui.painter().galley(pos2(head.left(), head.center().y - galley.size().y / 2.0), galley, t.header_primary);
        ui.painter().text(pos2(head.left() + gw + 4.0 + 8.0, head.center().y), Align2::CENTER_CENTER, icon::NITRO, icon_font(16.0), t.interactive_normal);
        ui.add_space(8.0);

        // The server's own sound, else the one for All Servers ("(All Servers)").
        let own = self.account_proto.join_sound(key);
        let global = (key != Id(0) && own.is_none()).then(|| self.account_proto.join_sound(Id(0))).flatten();
        let chosen = own.or(global);
        let sound = chosen.and_then(|(id, from)| find_sound(&defaults, &self.soundboard.guild_sounds, id, from)).cloned();
        // Gone from its server: Discord's warning, once the sounds are in.
        let fetched = chosen.is_some_and(|(_, from)| if from == Id(0) { !defaults.is_empty() } else { self.soundboard.guild_sounds.contains_key(&from) || !self.store.guilds.contains_key(&from) });
        let removed = chosen.is_some() && sound.is_none() && fetched;

        let (row, _) = ui.allocate_exact_size(vec2(w / 2.0, 40.0), Sense::hover());
        let p = ui.painter();
        p.rect(row, 8.0, crate::ui::select::field_fill(t), Stroke::new(1.0_f32, overlay(0.2)));
        let mut x = row.left() + 12.0;
        if let Some(s) = &sound {
            x += paint_sound_emoji(ui, s, pos2(x, row.center().y), 20.0) + 8.0;
        }
        let buttons = if sound.is_some() && global.is_none() { 2.0 } else { 1.0 };
        let text_right = row.right() - 12.0 - buttons * 28.0 - 28.0;
        let text = sound.as_ref().map_or_else(|| crate::i18n::tr("None").to_string(), |s| s.name.clone());
        let clip = ui.painter_at(Rect::from_min_max(row.min, pos2(text_right.min(x + 190.0), row.bottom())));
        let r = super::paint_text_emoji(ui, &clip, pos2(x, row.center().y), &text, FontId::proportional(16.0), t.header_primary);
        let mut after = r.right().min(text_right) + 4.0;
        if sound.is_some() && global.is_some() {
            let sub = format!("({})", crate::i18n::tr("All Servers"));
            let g = ui.painter().layout_no_wrap(sub, bold_font(12.0), t.text_normal);
            let sw = g.size().x;
            if after + sw < text_right {
                ui.painter().galley(pos2(after, row.center().y - g.size().y / 2.0), g, t.text_normal);
                after += sw + 4.0;
            }
        }
        // Preview (the waveform), dimmed without a sound.
        let wave = Rect::from_center_size(pos2(after + 4.0 + 10.0, row.center().y), vec2(20.0, 20.0));
        if let Some(s) = &sound {
            let resp = ui.interact(wave, egui::Id::new("entrance_preview"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            ui.painter().text(wave.center(), Align2::CENTER_CENTER, icon::AUDIO, icon_font(18.0), if resp.hovered() { t.header_primary } else { t.interactive_normal });
            let silent = self.voice_ui.prefs.soundboard_volume <= 0.0;
            let emoji = s.emoji_name.clone().unwrap_or_default();
            let tip = if silent { crate::i18n::tr("Increase your Soundboard volume setting to preview").to_string() } else { crate::i18n::trf("Preview {emojiName} {soundName}", &[("emojiName", &emoji), ("soundName", &s.name)]).split_whitespace().collect::<Vec<_>>().join(" ") };
            if resp.on_hover_text(tip).clicked() && !silent {
                self.play_sound(s.id, s.volume);
            }
        } else {
            ui.painter().text(wave.center(), Align2::CENTER_CENTER, icon::AUDIO, icon_font(18.0), t.text_muted);
        }
        // Change sound (the picker opens to its left) and Remove sound.
        let edit = Rect::from_center_size(pos2(row.right() - 12.0 - 14.0 - if buttons > 1.0 { 28.0 } else { 0.0 }, row.center().y), vec2(24.0, 24.0));
        let resp = ui.interact(edit, egui::Id::new("entrance_change"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        ui.painter().text(edit.center(), Align2::CENTER_CENTER, icon::EDIT, icon_font(18.0), if resp.hovered() { t.header_primary } else { t.interactive_normal });
        if resp.on_hover_text(crate::i18n::tr("Change sound")).clicked() {
            self.open_entrance_picker(edit, key);
        }
        if buttons > 1.0 {
            let bin = Rect::from_center_size(pos2(row.right() - 12.0 - 14.0, row.center().y), vec2(24.0, 24.0));
            let resp = ui.interact(bin, egui::Id::new("entrance_remove"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            let red = Color32::from_rgb(0xf5, 0x73, 0x76);
            ui.painter().text(bin.center(), Align2::CENTER_CENTER, icon::DELETE, icon_font(18.0), if resp.hovered() { red } else { red.gamma_multiply(0.85) });
            if resp.on_hover_text(crate::i18n::tr("Remove sound")).clicked() {
                self.set_entrance_sound(key, None);
            }
        }
        if removed {
            ui.add_space(8.0);
            let yellow = Color32::from_rgb(0xf0, 0xb2, 0x32);
            Frame::none().fill(yellow.gamma_multiply(0.1)).stroke(Stroke::new(1.0_f32, yellow)).rounding(8.0).inner_margin(Margin::symmetric(12.0, 10.0)).show(ui, |ui| {
                ui.set_width(w - 24.0);
                ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr("The sound used has been removed from the server it came from. Choose another sound.")).size(14.0).color(t.text_normal)).wrap());
            });
        }
    }

    /// "Change sound": the soundboard picker, choosing for `guild` (0: All
    /// Servers), beside the button.
    fn open_entrance_picker(&mut self, anchor: Rect, guild: Id) {
        if self.soundboard.open.take().is_some() && self.soundboard.choose_for.is_some() {
            self.soundboard.choose_for = None;
            return;
        }
        self.soundboard.choose_for = Some(guild);
        self.soundboard.open = Some((anchor, self.ctx.cumulative_pass_nr()));
        self.soundboard.search.clear();
    }

    /// SOUNDBOARD_SOUNDS and the sound create / update / delete dispatches.
    pub fn soundboard_dispatch(&mut self, name: &str, d: &Value) {
        match name {
            "SOUNDBOARD_SOUNDS" | "GUILD_SOUNDBOARD_SOUNDS_UPDATE" => {
                let Some(g) = Id::from_value(&d["guild_id"]) else { return };
                let list = d["soundboard_sounds"].as_array().into_iter().flatten().filter_map(|s| Sound::parse(s, Some(g))).collect();
                self.soundboard.guild_sounds.insert(g, list);
            }
            "GUILD_SOUNDBOARD_SOUND_CREATE" | "GUILD_SOUNDBOARD_SOUND_UPDATE" => {
                let Some(g) = Id::from_value(&d["guild_id"]) else { return };
                let Some(sound) = Sound::parse(d, Some(g)) else { return };
                let list = self.soundboard.guild_sounds.entry(g).or_default();
                match list.iter_mut().find(|s| s.id == sound.id) {
                    Some(s) => *s = sound,
                    None => list.push(sound),
                }
            }
            "GUILD_SOUNDBOARD_SOUND_DELETE" => {
                let (Some(g), Some(id)) = (Id::from_value(&d["guild_id"]), Id::from_value(&d["sound_id"])) else { return };
                if let Some(list) = self.soundboard.guild_sounds.get_mut(&g) {
                    list.retain(|s| s.id != id);
                }
            }
            // Someone (maybe you) played a sound in a call.
            "VOICE_CHANNEL_EFFECT_SEND" => {
                let Some(channel) = Id::from_value(&d["channel_id"]) else { return };
                if self.voice.as_ref().map(|v| v.channel) != Some(channel) {
                    return;
                }
                let Some(user) = Id::from_value(&d["user_id"]) else { return };
                let emoji = super::emoji_image(Id::from_value(&d["emoji"]["id"]), d["emoji"]["name"].as_str(), false);
                let Some(sound) = Id::from_value(&d["sound_id"]) else {
                    if emoji.is_some() && !self.store.shunned(user).0 {
                        let premium = d["animation_type"].as_u64() == Some(0);
                        self.add_call_effect(user, emoji, false, premium, Duration::from_millis(if premium { 1650 } else { 1320 }));
                    }
                    return;
                };
                if self.self_deaf || self.voice_ui.locally_muted(user) || self.voice_ui.soundboard_muted(user) {
                    return;
                }
                let ours = Some(user) == self.store.me_id();
                if ours && self.soundboard.last_sent.is_some_and(|(id, at)| id == sound && at.elapsed() < Duration::from_secs(4)) {
                    return;
                }
                let volume = d["sound_volume"].as_f64().unwrap_or(1.0) as f32;
                self.play_sound_from(sound, volume, Some(user), emoji);
            }
            _ => {}
        }
    }

    /// Play a sound locally at Discord's volume × the soundboard and output volumes.
    pub fn play_sound(&mut self, id: Id, volume: f32) {
        self.play_sound_from(id, volume, None, None);
    }

    /// The call you're in, as [`PendingSound`] keeps it.
    fn sound_call(&self) -> Option<(Id, Option<Instant>)> {
        self.voice.as_ref().map(|v| (v.channel, v.connected_at))
    }

    /// `user`: who played it in the call you're in (`None`: a preview).
    fn play_sound_from(&mut self, id: Id, volume: f32, user: Option<Id>, emoji: Option<String>) {
        let gain = volume.clamp(0.0, 1.0) * self.voice_ui.prefs.soundboard_volume / 100.0 * self.voice_ui.prefs.output_volume / 100.0;
        let url = Sound::url(id);
        match self.audio.cache.get(&url).cloned() {
            Some(bytes) => self.play_board_clip(bytes, gain, user, emoji),
            None => {
                let call = user.and_then(|_| self.sound_call());
                let waiting = self.soundboard.pending.entry(url.clone()).or_default();
                // (Pressed again and again while it downloads, it plays once.)
                waiting.retain(|s| s.user != user);
                waiting.push(PendingSound { gain, user, call, emoji });
                self.backend.send(crate::backend::Command::FetchBytes(url));
            }
        }
    }

    fn play_board_clip(&mut self, bytes: std::sync::Arc<[u8]>, gain: f32, user: Option<Id>, emoji: Option<String>) {
        let duration = self.audio.play_user_effect(bytes, gain, user.map(|u| u.0));
        if let (Some(user), Some(duration)) = (user, duration) {
            self.add_call_effect(user, emoji, true, false, duration);
        }
    }

    fn add_call_effect(&mut self, user: Id, emoji: Option<String>, sound: bool, premium: bool, duration: Duration) {
        let Some(call) = self.mic_call() else { return };
        let effects = &mut self.soundboard.effects;
        effects.retain(|e| e.call == call && e.start.elapsed() < e.duration && (e.user != user || e.sound != sound));
        effects.push(Effect { call, user, emoji, start: Instant::now(), duration, sound, premium });
    }

    pub(super) fn call_effects(&self, ui: &Ui, channel: Id, user: Id, rect: Rect, circle: bool, sidebar: bool) {
        if self.soundboard.effects.is_empty() || !ui.is_rect_visible(rect) {
            return;
        }
        let Some(call) = self.mic_call().filter(|(_, ch)| *ch == channel) else { return };
        for e in self.soundboard.effects.iter().filter(|e| e.call == call && e.user == user && (!sidebar || e.sound)) {
            let elapsed = e.start.elapsed();
            if elapsed >= e.duration {
                continue;
            }
            let (center, size) = if e.sound {
                let color = Color32::from_rgb(88, 101, 242);
                let stroke = Stroke::new(if sidebar { 2.0_f32 } else { 3.0 }, color);
                if circle {
                    ui.painter().circle_stroke(rect.center(), rect.width() * 0.5 + 1.0, stroke);
                } else {
                    ui.painter().rect_stroke(rect.shrink(1.5), 8.0, stroke);
                }
                let size = if sidebar { 14.0 } else { 22.0 };
                let center = if circle { rect.center() + vec2(0.36, -0.36) * rect.width() } else { rect.left_top() + vec2(21.0, 21.0) };
                ui.painter().circle_filled(center, size * 0.5 + 2.0, color);
                ui.ctx().request_repaint_after(e.duration - elapsed);
                (center, size)
            } else {
                let moving = super::motion::enabled() && super::animating();
                let t = if moving {
                    ui.ctx().request_repaint_after(Duration::from_millis(16));
                    elapsed.as_secs_f32() / e.duration.as_secs_f32()
                } else {
                    ui.ctx().request_repaint_after(e.duration - elapsed);
                    0.65
                };
                let size = (rect.height() * 0.42).clamp(16.0, 64.0);
                let sway = if e.premium { (t * std::f32::consts::TAU).sin() * size * 0.35 } else { 0.0 };
                (rect.center() + vec2(sway, (0.5 - t) * (rect.height() - size).max(0.0)), size)
            };
            if let Some(url) = &e.emoji {
                egui::Image::new(url.as_str()).paint_at(ui, Rect::from_center_size(center, vec2(size, size)));
            } else {
                ui.painter().text(center, Align2::CENTER_CENTER, SOUNDBOARD, icon_font(size * 0.8), Color32::WHITE);
            }
        }
    }

    pub(super) fn reaction_bar(&mut self, ui: &Ui, button: &egui::Response) {
        let popup = egui::Id::new(("call_react", ui.ctx().viewport_id()));
        if button.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        egui::popup_above_or_below_widget(ui, popup, button, egui::AboveOrBelow::Above, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            ui.set_width(216.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for emoji in ["\u{1f44d}", "\u{2764}\u{fe0f}", "\u{1f602}", "\u{1f62e}", "\u{1f622}", "\u{1f389}"] {
                    let (r, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
                    if resp.hovered() {
                        ui.painter().rect_filled(r, 8.0, overlay(0.16));
                    }
                    egui::Image::new(crate::emoji::twemoji_url(emoji)).paint_at(ui, r.shrink(8.0));
                    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        if let Some((_, channel)) = self.mic_call().filter(|_| !self.demo && crate::diagnostics::dev_var_os("RUSTCORD_DEV_CALL").is_none()) {
                            self.api("call-reaction", reqwest::Method::POST, format!("/channels/{channel}/voice-channel-effects"), Some(reaction_body(emoji)));
                        }
                    }
                }
            });
        });
    }

    /// Cancel sounds already playing or waiting for a download from this person.
    pub fn stop_user_soundboard(&mut self, user: Id) {
        self.soundboard.effects.retain(|e| e.user != user || !e.sound);
        self.audio.stop_user_effects(user.0);
        self.soundboard.cancel_pending(user);
    }

    /// A download finished: true if it was a sound waiting to play (here,
    /// through your mic, or both).
    pub fn soundboard_bytes(&mut self, url: &str, bytes: Option<std::sync::Arc<[u8]>>) -> bool {
        let (local, mic) = (self.soundboard.pending.remove(url), self.soundboard.mic_pending.remove(url));
        if local.is_none() && mic.is_none() {
            return false;
        }
        let Some(b) = bytes else {
            log::warn!("soundboard: couldn't download {}", crate::net_images::log_url(url));
            return true;
        };
        if let Some((gain, call)) = mic.filter(|(_, call)| self.mic_open_in(*call)) {
            self.decode_for_mic(b.clone(), gain, call);
        }
        for sound in local.into_iter().flatten() {
            let muted = sound.user.is_some_and(|user| self.voice_ui.locally_muted(user) || self.voice_ui.soundboard_muted(user));
            if sound.allowed(self.sound_call(), self.self_deaf, muted) {
                self.play_board_clip(b.clone(), sound.gain, sound.user, sound.emoji);
            }
        }
        true
    }

    /// What MicSoundboard decides by in the call you're in, for `s`.
    fn sound_facts(&self, s: &Sound) -> Option<Facts> {
        Some(for_sound(self.call_facts()?, s, self.voice.as_ref()?.guild))
    }

    /// What MicSoundboard decides by in the call you're in, the sound aside
    /// (see [`for_sound`]).
    fn call_facts(&self) -> Option<Facts> {
        let v = self.voice.as_ref()?;
        let flags = self.store.voice_flags_in(v.channel, self.store.me_id().unwrap_or_default());
        Some(Facts {
            in_server: v.guild.is_some(),
            perms: self.store.channels.get(&v.channel).and_then(|c| self.store.channel_perms(c)),
            own_sound: true,
            available: true,
            // (Other servers' sounds anywhere are full Nitro's, not Basic's.)
            nitro: self.store.me.as_ref().and_then(|m| m.premium_type) == Some(2),
            self_mute: self.self_mute,
            self_deaf: self.self_deaf,
            server_mute: flags.server_mute,
            server_deaf: flags.server_deaf,
            suppress: flags.suppress,
        })
    }

    /// The call that's connected now.
    fn mic_call(&self) -> Option<MicCall> {
        self.voice.as_ref().filter(|v| v.connected).map(|v| (v.gen, v.channel))
    }

    /// Whether you're still in that call and your mic sends: you may have left
    /// or muted yourself while a sound was on its way.
    fn mic_open_in(&self, call: MicCall) -> bool {
        self.mic_call() == Some(call) && self.call_facts().is_some_and(|f| mic::route(&f, true) == Route::Mic)
    }

    /// Send `sound` through your mic (MicSoundboard), once it's downloaded.
    /// You hear it through the normal soundboard playback, not this.
    fn sound_to_mic(&mut self, sound: &Sound, o: &mic::Options) {
        let Some(call) = self.mic_call() else { return };
        let gain = o.gain(sound.volume, self.voice_ui.prefs.soundboard_volume);
        if gain <= 0.0 {
            return;
        }
        let url = Sound::url(sound.id);
        match self.audio.cache.get(&url).cloned() {
            Some(bytes) => self.decode_for_mic(bytes, gain, call),
            None => {
                // (Already on its way when it's also to be heard here.)
                if !self.soundboard.waiting(&url) {
                    self.backend.send(crate::backend::Command::FetchBytes(url.clone()));
                }
                self.soundboard.mic_pending.insert(url, (gain, call));
            }
        }
    }

    /// A file of yours for the call you're in, as your voice. False if your
    /// mic doesn't send there.
    pub(super) fn sound_file_to_mic(&self, bytes: std::sync::Arc<[u8]>, gain: f32) -> bool {
        let Some(call) = self.mic_call().filter(|call| self.mic_open_in(*call)) else { return false };
        self.decode_for_mic(bytes, gain, call);
        true
    }

    /// Decode a sound for the mic on its own thread (mono, 48 kHz, at `gain`),
    /// then hand it to `call` (another one drops it): the audio thread only adds it.
    fn decode_for_mic(&self, bytes: std::sync::Arc<[u8]>, gain: f32, (gen, channel): MicCall) {
        let commands = self.backend.commands();
        let spawned = std::thread::Builder::new().name("rustcord-mic-sound".into()).spawn(move || match crate::audio::mic_sound(bytes, gain) {
            Ok(samples) if !samples.is_empty() => {
                let _ = commands.send(crate::backend::Command::VoiceMicSound { gen, channel, sound: samples.into() });
            }
            Ok(_) => log::warn!("soundboard: the sound for the mic is empty"),
            Err(e) => log::warn!("soundboard: can't decode the sound for the mic: {e}"),
        });
        if let Err(e) = spawned {
            log::warn!("soundboard: couldn't start decoding the sound for the mic: {e}");
        }
    }

    /// Discord refused a sound sent with MicSoundboard on: through your mic
    /// instead, if you're still in that call and can be heard. You already
    /// hear it.
    fn refused_to_mic(&mut self, sound: &Sound, call: MicCall) {
        let Some(o) = self.mic_soundboard() else { return };
        if self.mic_call() != Some(call) {
            return;
        }
        let Some(f) = self.sound_facts(sound) else { return };
        match mic::route(&f, true) {
            Route::Mic => {
                log::info!("soundboard: Discord refused the sound, so it plays through the mic");
                self.sound_to_mic(sound, &o);
            }
            Route::Blocked(why) => self.toast(crate::i18n::tr(blocked_note(why)), true),
            Route::Discord => {}
        }
    }

    /// Play `sound` for everyone in the call: through Discord's soundboard,
    /// or with MicSoundboard on, where Discord's won't play it, through your mic.
    fn send_sound(&mut self, sound: &Sound) {
        let Some(call @ (_, channel)) = self.mic_call() else {
            self.toast(crate::i18n::tr("Join a voice channel to use the soundboard."), true);
            return;
        };
        let plugin = self.mic_soundboard();
        let route = match (&plugin, self.sound_facts(sound)) {
            (Some(o), Some(f)) => mic::route(&f, o.always_mic),
            _ if self.self_deaf => Route::Blocked(Blocked::Deafened),
            _ => Route::Discord,
        };
        match route {
            Route::Blocked(why) => {
                self.toast(crate::i18n::tr(blocked_note(why)), true);
                return;
            }
            Route::Mic => {}
            Route::Discord => {
                let custom = |id: Id| self.store.guilds.values().flat_map(|g| &g.guild.emojis).find(|e| e.id == Some(id)).and_then(|e| e.name.clone());
                let body = sent(sound, sound.emoji_name.clone().or_else(|| sound.emoji_id.and_then(custom)));
                let path = format!("/channels/{channel}/send-soundboard-sound");
                if plugin.is_some() {
                    // (Its status tells a refusal, which the mic takes over, from other failures.)
                    self.soundboard.sends += 1;
                    let tag = format!("{SEND_CHECKED}-{}", self.soundboard.sends);
                    self.api_raw(&tag, reqwest::Method::POST, path, Some(body));
                    self.soundboard.sent.push((tag, sound.clone(), call));
                } else {
                    self.api("soundboard-send", reqwest::Method::POST, path, Some(body));
                }
                self.soundboard.last_sent = Some((sound.id, Instant::now()));
            }
        }
        *self.voice_ui.prefs.sound_uses.entry(sound.id.0).or_default() += 1;
        self.voice_ui.changed();
        // (From you: heard in this call only, like everyone's.)
        self.play_sound_from(sound.id, sound.volume, self.store.me_id(), super::emoji_image(sound.emoji_id, sound.emoji_name.as_deref(), false));
        if let (Route::Mic, Some(o)) = (route, plugin) {
            self.sound_to_mic(sound, &o);
        }
    }

    /// Keep the backend's live application audio capture in step with the
    /// MicSoundboard plugin, the call and your mute state.
    fn mic_app_sync(&mut self) {
        let plugin = self.mic_soundboard();
        let route = plugin.as_ref().and_then(|o| {
            let app = o.app.as_deref()?;
            let facts = self.call_facts()?;
            (mic::app_route(&facts, Some(app)) == mic::AppRoute::Mic).then_some((app.to_string(), o.app_volume))
        });
        let call = self.voice.as_ref().filter(|v| v.connected).map(|v| (v.gen, v.channel));
        let desired = match (call, route) {
            (Some((gen, channel)), Some((app, volume))) => Some((gen, channel, app, volume)),
            _ => None,
        };
        if self.soundboard.mic_app_sent == desired {
            return;
        }
        self.soundboard.mic_app_sent = desired.clone();
        let (gen, channel, app, volume) = match desired {
            Some((gen, channel, app, volume)) => (gen, channel, Some(app), volume),
            None => (0, Id(0), None, 1.0),
        };
        self.backend.send(crate::backend::Command::VoiceMicApp { gen, channel, app, volume });
    }

    /// The picker: search, Frequently Used, then each server's sounds and
    /// Discord's defaults, three to a row.
    pub fn soundboard_ui(&mut self, ctx: &egui::Context) {
        self.mic_app_sync();
        if !self.soundboard.effects.is_empty() {
            let call = self.mic_call();
            self.soundboard.effects.retain(|e| Some(e.call) == call && e.start.elapsed() < e.duration);
        }
        if let Some(Err(e)) = self.api_take("soundboard-send") {
            self.toast(crate::i18n::trf("Couldn't play the sound: {e}", &[("e", &e)]), true);
        }
        // MicSoundboard on: Discord's answers to the sounds sent through it.
        for (tag, sound, call) in std::mem::take(&mut self.soundboard.sent) {
            let Some(answer) = self.api_take(&tag) else {
                self.soundboard.sent.push((tag, sound, call));
                continue;
            };
            match answer {
                Ok(v) => {
                    let status = v["status"].as_u64().and_then(|s| u16::try_from(s).ok()).unwrap_or(0);
                    if mic::refused(status) {
                        self.refused_to_mic(&sound, call);
                    } else if !(200..300).contains(&status) {
                        let e = discord::http::Http::error_message(&v["body"]);
                        self.toast(crate::i18n::trf("Couldn't play the sound: {e}", &[("e", &e)]), true);
                    }
                }
                Err(e) => self.toast(crate::i18n::trf("Couldn't play the sound: {e}", &[("e", &e)]), true),
            }
        }
        if let Some(Err(e)) = self.api_take("entrance-sound") {
            log::warn!("soundboard: the entrance sound wasn't shown to the call: {e}");
        }
        self.entrance_ready();
        let Some((anchor, opened)) = self.soundboard.open else { return };
        // Choosing an entrance sound (Settings) needs no call.
        let choosing = self.soundboard.choose_for;
        if self.voice.is_none() && choosing.is_none() {
            self.soundboard.open = None;
            return;
        }
        let t = self.theme.clone();
        let defaults = self.default_sounds().unwrap_or_default();
        let call_guild = if choosing.is_some() { None } else { self.voice.as_ref().and_then(|v| v.guild) };
        let nitro = self.store.me.as_ref().and_then(|m| m.premium_type).is_some_and(|p| p > 0);
        let entrance_nitro = self.can_use_entrance_sounds();
        // Sections: the call's server first, then the rest by name.
        let mut guilds: Vec<(Id, String, Option<String>)> = self
            .soundboard
            .guild_sounds
            .iter()
            .filter(|(_, s)| !s.is_empty())
            .filter_map(|(g, _)| self.store.guilds.get(g).map(|gs| (*g, gs.guild.name.clone(), gs.guild.icon_url(64))))
            .collect();
        guilds.sort_by(|a, b| (Some(a.0) != call_guild).cmp(&(Some(b.0) != call_guild)).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
        let query = self.soundboard.search.trim().to_lowercase();
        let matches = |s: &Sound| query.is_empty() || s.name.to_lowercase().contains(&query);
        // FakeNitro makes every sound available, as Vencord's does (other
        // servers' still need Nitro: Discord plays them, not RustCord).
        let all_available = self.fake_nitro().is_some();
        // MicSoundboard makes every sound usable: those Discord's soundboard
        // won't play here go through your mic, and say so.
        let plugin = self.mic_soundboard().filter(|_| choosing.is_none());
        let facts = plugin.as_ref().and_then(|_| self.call_facts());
        let through_mic = |s: &Sound| match (&plugin, facts) {
            (Some(o), Some(f)) => o.always_mic || !mic::discord_allows(&for_sound(f, s, call_guild)),
            _ => false,
        };
        // (An entrance sound can come from any server, with Nitro; Discord
        // hides the sounds you couldn't play there.)
        let usable = |s: &Sound| match choosing {
            Some(_) => s.available && entrance_nitro,
            None if plugin.is_some() => true,
            None => (s.available || all_available) && (s.guild.is_none() || s.guild == call_guild || nitro),
        };
        let hidden = |s: &Sound| choosing.is_some() && !s.available;
        let mut all: HashMap<Id, Sound> = HashMap::new();
        for s in self.soundboard.guild_sounds.values().flatten().chain(defaults.iter()) {
            all.insert(s.id, s.clone());
        }
        let mut frequent: Vec<(u32, Sound)> = self
            .voice_ui
            .prefs
            .sound_uses
            .iter()
            .filter_map(|(id, n)| all.get(&Id(*id)).filter(|s| usable(s)).map(|s| (*n, s.clone())))
            .collect();
        frequent.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        frequent.truncate(6);
        let loading = self.soundboard.guild_sounds.is_empty() && defaults.is_empty();
        // Your favourites (Discord's frecency settings), first in the picker.
        self.want_frecency();
        let fav_ids: Vec<Id> = self.compose.frecency.as_ref().map(|f| f.favorite_sounds.clone()).unwrap_or_default();
        let favourites: Vec<Sound> = fav_ids.iter().filter_map(|id| all.get(id).cloned()).collect();
        let can_favourite = self.compose.frecency.is_some() && !self.api_busy("expr:fav");
        let mut fav_click: Option<(Id, bool)> = None;

        let mut send: Option<Sound> = None;
        let mut preview: Option<Sound> = None;
        let mut search = std::mem::take(&mut self.soundboard.search);
        let mut volume = self.voice_ui.prefs.soundboard_volume;
        let mut volume_open = self.soundboard.volume_open;
        let mut volume_done = false;
        let screen = ctx.screen_rect();
        // min/max, not clamp: a window narrower than the picker (or minimized)
        // makes the range empty, and f32::clamp panics on that.
        let x = (anchor.center().x - PICKER_W / 2.0).min(screen.right() - PICKER_W - 8.0).max(screen.left() + 8.0);
        // Above the call bar's button, or to the left of Settings' "Change sound".
        let (pivot, pos) = match choosing {
            Some(_) => (Align2::RIGHT_CENTER, pos2(anchor.left() - 8.0, anchor.center().y)),
            None => (Align2::LEFT_BOTTOM, pos2(x, anchor.top() - 8.0)),
        };
        let mut get_nitro = false;
        let area = egui::Area::new(egui::Id::new("soundboard_picker")).order(Order::Foreground).pivot(pivot).fixed_pos(pos).constrain(true).sized_off_screen(ctx).show(ctx, |ui| {
            Frame::none()
                .fill(t.bg_floating)
                .rounding(8.0)
                .stroke(Stroke::new(1.0_f32, t.border_subtle))
                .shadow(egui::epaint::Shadow { offset: vec2(0.0, 12.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(90) })
                .inner_margin(Margin::same(10.0))
                .show(ui, |ui| {
                    ui.set_width(PICKER_W - 20.0);
                    ui.set_height(PICKER_H - 20.0);
                    // Search, and the soundboard volume.
                    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
                    let field = bar.with_max_x(bar.right() - 40.0);
                    let id = egui::Id::new("soundboard_search");
                    let focused = ui.memory(|m| m.has_focus(id));
                    ui.painter().rect(field, 8.0, t.bg_tertiary, Stroke::new(1.0_f32, if focused { t.accent } else { t.border_subtle }));
                    ui.painter().text(pos2(field.left() + 16.0, field.center().y), Align2::CENTER_CENTER, icon::SEARCH, icon_font(14.0), t.text_muted);
                    let edit = Rect::from_min_max(pos2(field.left() + 30.0, field.top()), pos2(field.right() - 8.0, field.bottom()));
                    let mut eui = ui.new_child(egui::UiBuilder::new().max_rect(edit).layout(egui::Layout::left_to_right(egui::Align::Center)));
                    let r = eui.add(
                        TextEdit::singleline(&mut search)
                            .id(id)
                            .frame(false)
                            .hint_text(egui::RichText::new(crate::i18n::tr("Find the perfect sound")).color(t.text_muted))
                            .font(FontId::proportional(15.0))
                            .text_color(t.text_normal)
                            .desired_width(edit.width()),
                    );
                    if ctx.cumulative_pass_nr() <= opened + 1 {
                        r.request_focus();
                    }
                    let vb = Rect::from_center_size(pos2(bar.right() - 18.0, bar.center().y), vec2(32.0, 32.0));
                    let vr = ui.interact(vb, egui::Id::new("soundboard_volume"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    if vr.hovered() || volume_open {
                        ui.painter().rect_filled(vb, 8.0, overlay(0.16));
                    }
                    ui.painter().text(vb.center(), Align2::CENTER_CENTER, icon::SPEAK, icon_font(18.0), if vr.hovered() || volume_open { t.header_primary } else { t.interactive_normal });
                    if vr.on_hover_text(crate::i18n::tr("Soundboard Volume")).clicked() {
                        volume_open = !volume_open;
                    }
                    if volume_open {
                        ui.add_space(6.0);
                        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                        ui.painter().text(pos2(row.left() + 4.0, row.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Soundboard Volume"), bold_font(13.0), t.text_normal);
                        let track = Rect::from_min_max(pos2(row.left() + 150.0, row.top() + 3.0), pos2(row.right() - 8.0, row.bottom() - 3.0));
                        let (_, done) = super::voice_menu::paint_slider(ui, &t, egui::Id::new("soundboard_volume_slider"), track, &mut volume, 100.0);
                        volume_done = done;
                    }
                    ui.add_space(8.0);
                    // Choosing an entrance sound without full Nitro: Discord's notice over the sounds.
                    if choosing.is_some() && !entrance_nitro {
                        let body = if nitro {
                            "Upgrade your Nitro to automatically play a Soundboard sound whenever you join a voice channel."
                        } else {
                            "Choose a Soundboard sound to automatically play whenever you join a voice channel. Only with Nitro."
                        };
                        Frame::none().fill(overlay(0.08)).rounding(8.0).inner_margin(Margin::same(12.0)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(icon::NITRO).font(icon_font(20.0)).color(Color32::from_rgb(0xff, 0x73, 0xfa)));
                                ui.add_space(4.0);
                                ui.label(egui::RichText::new(crate::i18n::tr("Drop into voice channels in style")).font(bold_font(15.0)).color(t.header_primary));
                            });
                            ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr(body)).size(14.0).color(t.text_normal)).wrap());
                            ui.add_space(8.0);
                            if super::button::Button::primary(crate::i18n::tr("Get Nitro")).show(ui, &t).clicked() {
                                get_nitro = true;
                            }
                        });
                        ui.add_space(8.0);
                    }
                    crate::ui::scroll::vertical().id_salt("soundboard_scroll").auto_shrink([false, false]).show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                        let mut section = |ui: &mut Ui, title: &str, icon_url: Option<String>, glyph: Option<&str>, sounds: Vec<&Sound>| {
                            let sounds: Vec<&Sound> = sounds.into_iter().filter(|s| matches(s) && !hidden(s)).collect();
                            if sounds.is_empty() {
                                return;
                            }
                            let (h, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                            let mut x = h.left() + 4.0;
                            if let Some(url) = icon_url {
                                let r = Rect::from_center_size(pos2(x + 9.0, h.center().y), vec2(18.0, 18.0));
                                egui::Image::new(url).rounding(5.0).paint_at(ui, r);
                                x += 24.0;
                            } else if let Some(g) = glyph {
                                ui.painter().text(pos2(x + 8.0, h.center().y), Align2::CENTER_CENTER, g, icon_font(14.0), t.text_muted);
                                x += 22.0;
                            }
                            let clip = ui.painter_at(h);
                            super::paint_text_emoji(ui, &clip, pos2(x, h.center().y), crate::i18n::tr(title), bold_font(13.0), t.text_muted);
                            let cols = 3;
                            let gap = 8.0;
                            let w = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
                            for chunk in sounds.chunks(cols) {
                                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                                for (i, s) in chunk.iter().enumerate() {
                                    let r = Rect::from_min_size(pos2(row.left() + i as f32 * (w + gap), row.top()), vec2(w, 32.0));
                                    let ok = usable(s);
                                    let resp = ui.interact(r, egui::Id::new(("sound", s.id.0, title)), Sense::click());
                                    let resp = if ok { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
                                    // Hover by position: the preview button on top would otherwise take the
                                    // tile's hover away, hide itself, and let the click play the sound.
                                    let over = eframe::pointer_over(ui, r);
                                    let fill = if over && ok { overlay(0.24) } else { overlay(0.12) };
                                    ui.painter().rect_filled(r, 8.0, fill);
                                    let fg = if ok { t.header_primary } else { t.text_muted };
                                    let mut x = r.left() + 10.0;
                                    if let Some(e) = s.emoji_id {
                                        let er = Rect::from_center_size(pos2(x + 9.0, r.center().y), vec2(18.0, 18.0));
                                        egui::Image::new(format!("https://cdn.discordapp.com/emojis/{e}.webp?size=48")).paint_at(ui, er);
                                        x += 24.0;
                                    } else if let Some(e) = &s.emoji_name {
                                        let er = super::paint_text_emoji(ui, &ui.painter_at(r), pos2(x, r.center().y), e, FontId::proportional(15.0), fg);
                                        x = er.right() + 6.0;
                                    }
                                    let preview_w = if over && ok { 26.0 } else { 0.0 };
                                    // Discord's star: on hover, and gold on a favourite.
                                    let fav = fav_ids.contains(&s.id);
                                    let star_w = if (over || fav) && can_favourite { 24.0 } else { 0.0 };
                                    // MicSoundboard: a small microphone on sounds that go through yours.
                                    let via_mic = through_mic(s);
                                    let mic_w = if via_mic { 18.0 } else { 0.0 };
                                    if via_mic {
                                        let at = pos2(r.right() - 14.0 - preview_w - star_w, r.center().y);
                                        ui.painter().text(at, Align2::CENTER_CENTER, icon::MIC, icon_font(12.0), t.text_muted);
                                    }
                                    let clip = ui.painter_at(Rect::from_min_max(r.min, pos2(r.right() - 6.0 - preview_w - star_w - mic_w, r.bottom())));
                                    super::paint_text_emoji(ui, &clip, pos2(x, r.center().y), &s.name, bold_font(13.5), fg);
                                    // Preview: hear it yourself without playing it to the call.
                                    let mut previewed = false;
                                    if preview_w > 0.0 {
                                        let pr = Rect::from_center_size(pos2(r.right() - 16.0, r.center().y), vec2(22.0, 22.0));
                                        let p = ui.interact(pr, egui::Id::new(("sound_preview", s.id.0, title)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                                        ui.painter().text(pr.center(), Align2::CENTER_CENTER, icon::AUDIO, icon_font(13.0), if p.hovered() { t.header_primary } else { t.interactive_normal });
                                        if p.on_hover_text(crate::i18n::tr("Preview")).clicked() {
                                            preview = Some((*s).clone());
                                            previewed = true;
                                        }
                                    }
                                    if star_w > 0.0 {
                                        let sr = Rect::from_center_size(pos2(r.right() - 16.0 - preview_w, r.center().y), vec2(22.0, 22.0));
                                        let b = ui.interact(sr, egui::Id::new(("sound_fav", s.id.0, title)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                                        let c = if fav { Color32::from_rgb(0xf0, 0xb2, 0x32) } else if b.hovered() { t.header_primary } else { t.interactive_normal };
                                        ui.painter().text(sr.center(), Align2::CENTER_CENTER, icon::STAR, icon_font(13.0), c);
                                        let emoji = s.emoji_name.as_deref().unwrap_or_default();
                                        let tip = if fav { "Unfavorite {emojiName} {soundName}" } else { "Favorite {emojiName} {soundName}" };
                                        if b.on_hover_text(crate::i18n::trf(tip, &[("emojiName", &emoji), ("soundName", &s.name)]).trim().to_string()).clicked() {
                                            fav_click = Some((s.id, !fav));
                                            previewed = true;
                                        }
                                    }
                                    let resp = if via_mic {
                                        resp.on_hover_text(format!("{}\n{}", s.name, crate::i18n::tr(THROUGH_MIC)))
                                    } else if ok {
                                        resp.on_hover_text(&s.name)
                                    } else if choosing.is_some() {
                                        resp
                                    } else {
                                        resp.on_hover_text(crate::i18n::tr("Get Nitro to use sounds from other servers"))
                                    };
                                    if resp.clicked() && ok && !previewed {
                                        send = Some((*s).clone());
                                    }
                                }
                            }
                            ui.add_space(6.0);
                        };
                        if !favourites.is_empty() {
                            section(ui, "Favourites", None, Some(icon::STAR), favourites.iter().collect());
                        }
                        if !frequent.is_empty() {
                            section(ui, "Frequently Used", None, Some("\u{E823}"), frequent.iter().map(|(_, s)| s).collect());
                        }
                        // Discord web's order: the call's server first. With Nitro every
                        // server's sounds can play, so they come next and Discord's own
                        // last; without it Discord's come before the servers you can't
                        // play from, which otherwise buried them.
                        let sounds_of = |g: &Id| -> Vec<&Sound> { self.soundboard.guild_sounds.get(g).map(|l| l.iter().collect()).unwrap_or_default() };
                        let (here, elsewhere): (Vec<_>, Vec<_>) = guilds.iter().partition(|(g, _, _)| Some(*g) == call_guild);
                        for (g, name, icon_url) in here {
                            section(ui, name, icon_url.clone(), None, sounds_of(g));
                        }
                        if !nitro && !defaults.is_empty() {
                            section(ui, "Discord", None, Some(SOUNDBOARD), defaults.iter().collect());
                        }
                        for (g, name, icon_url) in elsewhere {
                            section(ui, name, icon_url.clone(), None, sounds_of(g));
                        }
                        if nitro && !defaults.is_empty() {
                            section(ui, "Discord", None, Some(SOUNDBOARD), defaults.iter().collect());
                        }
                        if loading {
                            // Stand-in sounds, three to a row like the real ones.
                            ui.add_space(8.0);
                            super::chat_placeholder::tiles(ui, t.text_normal, vec2((ui.available_width() - 16.0) / 3.0, 32.0), 8.0, 6, 8.0);
                        }
                    });
                });
        });
        self.soundboard.search = search;
        self.soundboard.volume_open = volume_open;
        if (volume - self.voice_ui.prefs.soundboard_volume).abs() > f32::EPSILON || volume_done {
            self.voice_ui.prefs.soundboard_volume = volume;
            if volume_done {
                self.voice_ui.changed();
            }
        }
        if let Some(s) = preview {
            self.play_sound(s.id, s.volume);
        }
        if get_nitro {
            self.soundboard.open = None;
            self.open_store_page(crate::features::StorePage::Nitro);
            return;
        }
        if let (Some(guild), Some(s)) = (choosing, &send) {
            self.set_entrance_sound(guild, Some((s.id, s.guild.unwrap_or(Id(0)))));
            self.soundboard.open = None;
            self.soundboard.choose_for = None;
            return;
        }
        if let Some(s) = send {
            self.send_sound(&s);
        }
        if let Some((id, add)) = fav_click {
            self.edit_favorites(super::expression_favorites::FavEdit::Sound(id, add), false);
        }
        let rect = area.response.rect;
        let frame = ctx.cumulative_pass_nr();
        let outside = frame > opened && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p) && !anchor.contains(p)));
        if outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.soundboard.open = None;
        }
    }
}

/// A sound's emoji (custom or Unicode) with its left edge at `left`, `size`
/// square; returns the width it took (0 without one).
fn paint_sound_emoji(ui: &Ui, s: &Sound, left: egui::Pos2, size: f32) -> f32 {
    if let Some(e) = s.emoji_id {
        let r = Rect::from_min_size(pos2(left.x, left.y - size / 2.0), vec2(size, size));
        egui::Image::new(format!("https://cdn.discordapp.com/emojis/{e}.webp?size=48")).paint_at(ui, r);
        size
    } else if let Some(e) = &s.emoji_name {
        let r = Rect::from_min_size(pos2(left.x, left.y - size / 2.0), vec2(size, size));
        egui::Image::new(crate::emoji::twemoji_url(e)).paint_at(ui, r);
        size
    } else {
        0.0
    }
}

/// The entrance sound a server has, as Discord's pill at the end of its row
/// in the server list: the sound's emoji (or a speaker) and its name.
fn sound_pill(ui: &Ui, t: &Theme, row: Rect, s: &Sound) {
    let g = ui.painter().layout_no_wrap(s.name.clone(), bold_font(12.0), t.text_normal);
    let text_w = g.size().x.min(150.0);
    let w = 8.0 + 16.0 + 4.0 + text_w + 8.0;
    let pill = Rect::from_min_size(pos2(row.right() - 36.0 - w, row.center().y - 12.0), vec2(w, 24.0));
    ui.painter().rect_filled(pill, 8.0, overlay(0.12));
    let left = pos2(pill.left() + 8.0, pill.center().y);
    if paint_sound_emoji(ui, s, left, 16.0) == 0.0 {
        ui.painter().text(pos2(left.x + 8.0, left.y), Align2::CENTER_CENTER, icon::SPEAK, icon_font(14.0), t.text_normal);
    }
    let clip = ui.painter_at(Rect::from_min_max(pos2(left.x + 20.0, pill.top()), pos2(left.x + 20.0 + text_w, pill.bottom())));
    clip.galley(pos2(left.x + 20.0, pill.center().y - g.size().y / 2.0), g, t.text_normal);
}

/// The soundboard button's colour in the panels.
pub fn button_fill(open: bool, hovered: bool, t: &Theme) -> Color32 {
    if open || hovered {
        overlay(0.2)
    } else {
        t.bg_tertiary.gamma_multiply(0.6)
    }
}

#[cfg(test)]
mod mute_tests {
    use super::*;

    #[test]
    fn a_unicode_reaction_uses_the_basic_animation_without_a_sound() {
        let emoji = "\u{1f44d}";
        let body = reaction_body(emoji);
        assert_eq!(body["emoji_name"], emoji);
        assert_eq!(body["animation_type"], 1);
        assert_eq!(body["animation_id"], 0);
        assert!(body.get("sound_id").is_none());
    }

    #[test]
    fn cancelling_one_sender_preserves_other_senders_of_the_same_sound() {
        let mut board = Soundboard::default();
        let sound = |user| PendingSound { emoji: None, gain: 1.0, user: Some(Id(user)), call: Some((Id(10), None)) };
        board.pending.insert("shared.mp3".into(), vec![sound(7), sound(8)]);
        board.pending.insert("only-muted.mp3".into(), vec![sound(7)]);
        board.cancel_pending(Id(7));
        assert!(!board.pending.contains_key("only-muted.mp3"));
        let remaining = &board.pending["shared.mp3"];
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].user, Some(Id(8)));
    }

    #[test]
    fn a_sound_is_sent_with_its_emoji_and_its_server() {
        let own = serde_json::json!({ "sound_id": "1", "name": "quack", "emoji_id": null, "emoji_name": "🦆", "volume": 1.0, "available": true });
        let own = Sound::parse(&own, None).unwrap();
        assert_eq!(sent(&own, own.emoji_name.clone()).to_string(), r#"{"sound_id":"1","emoji_id":null,"emoji_name":"🦆"}"#);
        let theirs = serde_json::json!({ "sound_id": "5", "name": "boing", "emoji_id": "77", "emoji_name": null, "volume": 1.0, "available": true });
        let theirs = Sound::parse(&theirs, Some(Id(9))).unwrap();
        assert_eq!(sent(&theirs, Some("spring".into())).to_string(), r#"{"sound_id":"5","emoji_id":"77","emoji_name":"spring","source_guild_id":"9"}"#);
        assert_eq!(sent(&theirs, None).to_string(), r#"{"sound_id":"5","emoji_id":"77","source_guild_id":"9"}"#);
    }

    #[test]
    fn downloaded_soundboard_sound_checks_mute_and_call_again() {
        let joined = Instant::now();
        let call = Some((Id(10), Some(joined)));
        let sound = PendingSound { emoji: None, gain: 1.0, user: Some(Id(7)), call };
        assert!(sound.allowed(call, false, false));
        assert!(!sound.allowed(call, false, true));
        assert!(!sound.allowed(call, true, false));
        assert!(!sound.allowed(None, false, false));
        assert!(!sound.allowed(Some((Id(11), Some(joined))), false, false));
        // Left and joined again before it was downloaded.
        assert!(!sound.allowed(Some((Id(10), Some(joined + Duration::from_secs(5)))), false, false));
        let preview = PendingSound { emoji: None, gain: 1.0, user: None, call: None };
        assert!(preview.allowed(None, true, true), "local picker previews are independent of call playback");
    }
}
