// RustCord addition (not from Serein); MIT OR Apache-2.0 like the rest of the crate.
//! Audio preferences shared by every call (Settings → Voice & Video): which microphone and
//! speakers, their volumes, echo cancellation and "Voice Isolation" noise suppression, plus
//! the device list and the settings page's mic test.
//!
//! The preferences are process-wide: a running call picks a change up within one audio
//! worker turn (5 ms). Volumes and processing apply to the next 20 ms frame; a new
//! microphone reopens only the microphone, a new speaker reopens both directions.
use crate::Frame;
use cpal::traits::{DeviceTrait, HostTrait};
use dpdfnet::Denoiser;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

/// The microphone, speaker, volume and processing choices of Voice & Video.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioSettings {
    /// Microphone ([`AudioDevice::id`]); `None` follows the system default. A chosen device
    /// that is unplugged falls back to the default until it returns.
    pub input_device: Option<String>,
    /// Speakers ([`AudioDevice::id`]); `None` follows the system default.
    pub output_device: Option<String>,
    /// Microphone gain, `0.0..=1.0` (Discord's Microphone Volume).
    pub input_volume: f32,
    /// Manual gain in dB, counted by the meter and send gate.
    pub microphone_boost: f32,
    /// Playback gain, `0.0..=2.0` (Discord's Speaker Volume).
    pub output_volume: f32,
    /// Category gains, before the master speaker volume.
    pub voices: f32,
    pub streams: f32,
    /// DPDFNet noise suppression on the microphone ("Voice Isolation"); off is
    /// "Studio": the microphone as it is.
    pub voice_isolation: bool,
    /// Echo cancellation (WebRTC's AEC3): what the speakers play is taken back out of the
    /// microphone, so the others don't hear themselves.
    pub echo_cancellation: bool,
    /// Automatic gain control: a quiet microphone raised toward a steady speech level.
    pub automatic_gain_control: bool,
    /// Play your own microphone (after processing, before the send gate) on the speakers
    /// while a call captures it: off while muted or deafened.
    pub listen_to_mic: bool,
    /// Input sensitivity: the microphone level (dBFS, `-100.0..=0.0`) above which you are sent
    /// and shown as speaking. Quieter sound, such as headphone bleed, is dropped.
    pub input_sensitivity_db: f32,
    /// "Automatically determine input sensitivity" (Discord's default): a speech detector
    /// (RNNoise's) decides when you're talking, instead of `input_sensitivity_db`.
    pub auto_sensitivity: bool,
    /// An open microphone ("Studio", or Custom without its gate). The send gate lets everything through, whatever the
    /// input sensitivity; mute and Push to Talk still decide.
    pub open_mic: bool,
    /// Discord's "Stream Attenuation": how much (`0.0..=1.0`) watched Go Live audio is
    /// lowered while someone else in the call talks; `0.0` leaves it alone.
    pub stream_attenuation: f32,
}
impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            input_volume: 1.0,
            microphone_boost: 0.0,
            output_volume: 1.0,
            voices: 1.0,
            streams: 1.0,
            voice_isolation: false,
            echo_cancellation: false,
            automatic_gain_control: false,
            listen_to_mic: false,
            input_sensitivity_db: f32::from(crate::audio::SEND_THRESHOLD_DB),
            auto_sensitivity: true,
            open_mic: false,
            stream_attenuation: 0.0,
        }
    }
}

static SENSITIVITY: std::sync::atomic::AtomicI16 =
    std::sync::atomic::AtomicI16::new(crate::audio::SEND_THRESHOLD_DB);
static OPEN_MIC: AtomicBool = AtomicBool::new(false);
static LISTEN: AtomicBool = AtomicBool::new(false);
static DEVICES: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));
/// Bumped when a chosen device changes, so the worker only reopens on real changes.
static DEVICE_REVISION: AtomicU64 = AtomicU64::new(0);
static BOOST_GAIN: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static INPUT_GAIN: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static VOICES: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static STREAMS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static OUTPUT_GAIN: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static ISOLATION: AtomicBool = AtomicBool::new(false);
static ECHO_CANCELLATION: AtomicBool = AtomicBool::new(false);
static GAIN_CONTROL: AtomicBool = AtomicBool::new(false);
static AUTO_SENSITIVITY: AtomicBool = AtomicBool::new(true);
static STREAM_ATTENUATION: AtomicU32 = AtomicU32::new(0);

fn devices() -> std::sync::MutexGuard<'static, (Option<String>, Option<String>)> {
    DEVICES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Apply audio preferences to running and future calls (and a running mic test).
/// Out-of-range or non-finite volumes are clamped (non-finite ones become 100%).
pub fn set_audio_settings(settings: &AudioSettings) {
    let gain = |value: f32, max: f32| {
        if value.is_finite() {
            value.clamp(0.0, max)
        } else {
            1.0
        }
    };
    let db = if settings.microphone_boost.is_finite() { settings.microphone_boost.clamp(0.0, 24.0) } else { 0.0 };
    BOOST_GAIN.store(10.0f32.powf(db / 20.0).to_bits(), Ordering::Release);
    INPUT_GAIN.store(gain(settings.input_volume, 1.0).to_bits(), Ordering::Release);
    VOICES.store(gain(settings.voices, 1.0).to_bits(), Ordering::Release);
    STREAMS.store(gain(settings.streams, 1.0).to_bits(), Ordering::Release);
    OUTPUT_GAIN.store(gain(settings.output_volume, 2.0).to_bits(), Ordering::Release);
    ISOLATION.store(settings.voice_isolation, Ordering::Release);
    ECHO_CANCELLATION.store(settings.echo_cancellation, Ordering::Release);
    GAIN_CONTROL.store(settings.automatic_gain_control, Ordering::Release);
    LISTEN.store(settings.listen_to_mic, Ordering::Release);
    AUTO_SENSITIVITY.store(settings.auto_sensitivity, Ordering::Release);
    let sensitivity = if settings.input_sensitivity_db.is_finite() {
        settings.input_sensitivity_db.clamp(-100.0, 0.0).round() as i16
    } else {
        crate::audio::SEND_THRESHOLD_DB
    };
    SENSITIVITY.store(sensitivity, Ordering::Release);
    OPEN_MIC.store(settings.open_mic, Ordering::Release);
    let attenuation = if settings.stream_attenuation.is_finite() {
        settings.stream_attenuation.clamp(0.0, 1.0)
    } else {
        0.0
    };
    STREAM_ATTENUATION.store(attenuation.to_bits(), Ordering::Release);
    let mut chosen = devices();
    let wanted = (settings.input_device.clone(), settings.output_device.clone());
    if *chosen != wanted {
        *chosen = wanted;
        DEVICE_REVISION.fetch_add(1, Ordering::AcqRel);
    }
}

/// The preferences currently in effect.
pub fn audio_settings() -> AudioSettings {
    let (input_device, output_device) = devices().clone();
    AudioSettings {
        input_device,
        output_device,
        input_volume: input_gain(),
        microphone_boost: 20.0 * f32::from_bits(BOOST_GAIN.load(Ordering::Acquire)).log10(),
        output_volume: output_gain(),
        voices: voices(),
        streams: streams(),
        voice_isolation: ISOLATION.load(Ordering::Acquire),
        echo_cancellation: ECHO_CANCELLATION.load(Ordering::Acquire),
        automatic_gain_control: GAIN_CONTROL.load(Ordering::Acquire),
        listen_to_mic: listen_to_mic(),
        input_sensitivity_db: f32::from(send_threshold_db()),
        auto_sensitivity: auto_sensitivity(),
        open_mic: open_mic(),
        stream_attenuation: stream_attenuation(),
    }
}

/// How much watched streams are lowered while others talk (`0.0..=1.0`).
pub(crate) fn stream_attenuation() -> f32 {
    f32::from_bits(STREAM_ATTENUATION.load(Ordering::Acquire))
}

/// The microphone is sent as it is, without a send gate ("Studio", or Custom
/// without its gate).
pub(crate) fn open_mic() -> bool {
    OPEN_MIC.load(Ordering::Acquire)
}

/// "Video Hardware Acceleration" (on unless turned off).
static VIDEO_HARDWARE: AtomicBool = AtomicBool::new(true);

/// "Video Hardware Acceleration": H.264 encoded and decoded on the GPU. Off, video runs on
/// the CPU instead: a watched 1080p stream then takes about 80 MB less memory (the GPU
/// driver's video device) and about three times the decoding time. Applies to the next
/// stream or camera started or watched.
pub fn set_video_hardware_acceleration(on: bool) {
    VIDEO_HARDWARE.store(on, Ordering::Release);
}

/// Whether "Video Hardware Acceleration" is on.
pub fn video_hardware_acceleration() -> bool {
    VIDEO_HARDWARE.load(Ordering::Acquire)
}

/// Whether the application takes [`crate::PixelLayout::Nv12`].
static NV12: AtomicBool = AtomicBool::new(false);

/// Whether the application shows [`crate::PixelLayout::Nv12`] pictures. Decoded ones are then
/// handed over as they are: turning them into RGBA is most of the work of a watched stream
/// that is decoded on the GPU, and takes nearly three times the memory. Off unless asked for.
pub fn set_takes_nv12(takes: bool) {
    NV12.store(takes, Ordering::Release);
}

pub(crate) fn takes_nv12() -> bool {
    NV12.load(Ordering::Acquire)
}

/// Cameras on macOS, which are experimental (off unless turned on).
static MACOS_CAMERAS: AtomicBool = AtomicBool::new(false);

/// macOS: cameras are experimental there and stay hidden (no list, nothing opens) until
/// this turns them on. No effect on other systems, where cameras are always available.
pub fn set_macos_cameras(on: bool) {
    MACOS_CAMERAS.store(on, Ordering::Release);
}

/// Whether cameras may be listed and opened on this system.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn cameras_enabled() -> bool {
    !cfg!(target_os = "macos") || MACOS_CAMERAS.load(Ordering::Acquire)
}

/// Push to Talk: 0 = off (voice activity), 1 = on and the key is up, 2 = held.
static PUSH_TO_TALK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Input mode: `None` sends while you speak (voice activity); `Some(held)` is Push to
/// Talk, sending everything while the key is held and nothing otherwise. The mic test
/// keeps using the input sensitivity.
pub fn set_push_to_talk(mode: Option<bool>) {
    let value = match mode {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    PUSH_TO_TALK.store(value, Ordering::Release);
}

/// How often Push to Mute's shortcut went down or up: odd while it is held. (A count, so
/// the audio worker also notices a press that came and went between two of its looks.)
static HELD_MUTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Push to Mute: `true` while its shortcut is held. Calls send nothing meanwhile, as
/// while you are muted; nobody is told, as with Discord's.
pub fn set_held_mute(held: bool) {
    let _ = HELD_MUTE.try_update(Ordering::AcqRel, Ordering::Acquire, |turns| (held_at(turns) != held).then_some(turns + 1));
}

/// Whether the shortcut is held after going down or up `turns` times.
pub(crate) fn held_at(turns: u64) -> bool {
    turns % 2 == 1
}

pub(crate) fn held_mute_turns() -> u64 {
    HELD_MUTE.load(Ordering::Acquire)
}

/// The call's send threshold: the input sensitivity, or with Push to Talk a level
/// nothing reaches (key up) or everything does (key held). With automatic sensitivity
/// the speech detector has already decided what is sent, so anything audible counts.
pub(crate) fn call_threshold_db() -> i16 {
    match PUSH_TO_TALK.load(Ordering::Acquire) {
        1 => i16::MAX,
        2 => i16::MIN,
        _ if auto_sensitivity() => AUDIBLE_DB,
        _ => send_threshold_db(),
    }
}

/// The send gate's threshold for one frame: `speech` is the speech detector's verdict,
/// there while automatic sensitivity is on without Voice Isolation. The mic test ignores Push to Talk.
pub(crate) fn gate_threshold_db(mic_test: bool, speech: Option<bool>) -> i16 {
    let push_to_talk = !mic_test && push_to_talk_on();
    match speech {
        Some(speech) if !push_to_talk => {
            if speech {
                AUDIBLE_DB
            } else {
                i16::MAX
            }
        }
        _ if mic_test => send_threshold_db(),
        _ => call_threshold_db(),
    }
}

/// With automatic sensitivity: the level a frame the detector passed counts as sound.
const AUDIBLE_DB: i16 = -80;

/// The level your own speaking indicator lights up at. With automatic sensitivity whatever
/// the gate let through counts; an open microphone sends all the time, so there it is the
/// level others are shown as speaking at.
pub(crate) fn speaking_threshold_db() -> i16 {
    if open_mic() && !push_to_talk_on() {
        crate::activity::SPEAKING_DB
    } else {
        gate_threshold_db(false, auto_sensitivity().then_some(true))
    }
}

pub(crate) fn auto_sensitivity() -> bool {
    AUTO_SENSITIVITY.load(Ordering::Acquire)
}

/// Push to Talk decides what a call hears, held or not.
pub(crate) fn push_to_talk_on() -> bool {
    PUSH_TO_TALK.load(Ordering::Acquire) != 0
}

/// The send gate's and the speaking indicator's threshold, in dBFS.
pub(crate) fn send_threshold_db() -> i16 {
    SENSITIVITY.load(Ordering::Acquire)
}

pub(crate) fn listen_to_mic() -> bool {
    LISTEN.load(Ordering::Acquire)
}

pub(crate) fn input_gain() -> f32 {
    f32::from_bits(INPUT_GAIN.load(Ordering::Acquire))
}
pub(crate) fn voices() -> f32 {
    f32::from_bits(VOICES.load(Ordering::Acquire))
}
pub(crate) fn streams() -> f32 {
    f32::from_bits(STREAMS.load(Ordering::Acquire))
}
pub(crate) fn output_gain() -> f32 {
    f32::from_bits(OUTPUT_GAIN.load(Ordering::Acquire))
}
pub(crate) fn device_revision() -> u64 {
    DEVICE_REVISION.load(Ordering::Acquire)
}
/// (microphone, speakers) chosen; `None` is the system default.
pub(crate) fn wanted_devices() -> (Option<String>, Option<String>) {
    devices().clone()
}

/// Whether `id` is the speakers chosen now (`None`: the system default), for
/// the app's own sounds, which play where the call does.
pub fn speakers_chosen_are(id: Option<&str>) -> bool {
    devices().1.as_deref() == id
}

/// The speakers with this id, if they are plugged in.
pub fn plugged_in_speakers(id: &str) -> Option<cpal::Device> {
    crate::audio::chosen_device(&cpal::default_host(), id, false)
}

/// Scale a frame in place (skipped at unity gain).
pub(crate) fn scale(samples: &mut [f32], gain: f32) {
    if gain != 1.0 {
        for sample in samples {
            *sample *= gain;
        }
    }
}

/// Microphone processing before the send gate, in WebRTC's order as Discord runs it: echo
/// cancellation with its high-pass filter (`echo.rs`, about 9 ms of added latency), "Voice
/// Isolation" (DPDFNet at 48 kHz, `crates/dpdfnet`, two 10 ms hops per 20 ms frame,
/// 50 ms of added latency; Discord's client uses Krisp here), automatic gain control
/// (WebRTC's AGC2, `agc.rs`) and the microphone volume. What Voice Isolation
/// leaves is a voice; without it, automatic sensitivity has RNNoise's speech detector judge
/// each frame. Each stage only exists while it is on.
/// The mic test runs this same processing, so it plays what a call would send.
#[derive(Default)]
pub(crate) struct Processing {
    echo: Option<Box<crate::echo::Canceller>>,
    /// The microphone and speakers in use.
    devices: Devices,
    agc: Option<Box<crate::agc::Agc>>,
    denoiser: Option<Box<Denoiser>>,
    /// RNNoise, run only for its speech detector.
    detector: Option<Box<nnnoiseless::DenoiseState<'static>>>,
    /// Frames the detector's verdict still holds after it last heard speech.
    speech_hold: u8,
    /// The detector's verdict on the last frame (automatic sensitivity without Voice
    /// Isolation).
    detected: Option<bool>,
    /// Whether the last frame can open the send gate (None in Studio).
    speech: Option<bool>,
}

/// Ids of a microphone and speakers.
type Devices = (Option<String>, Option<String>);

/// The devices used last and the most echo there can be between them ([`Canceller::known`]),
/// for the next call or a reopened microphone: a headset doesn't start over as a possible echo.
///
/// [`Canceller::known`]: crate::echo::Canceller::known
static KNOWN_ECHO: Mutex<Option<(Devices, f32)>> = Mutex::new(None);

/// Voice Isolation takes a room, a fan or typing below this level (dBFS); what is above it
/// is a voice.
const VOICE_DB: f32 = -68.0;
/// RNNoise's speech probability from which a 10 ms hop counts as speech.
const SPEECH_PROBABILITY: f32 = 0.6;
/// Frames (20 ms) the verdict holds after the last speech, before the send gate's own
/// 200 ms release: the ends of words and short pauses inside a sentence are kept.
const SPEECH_HOLD: u8 = 8;

/// RNNoise's speech detector over `frame` in 10 ms hops: the highest speech probability of
/// the hops (its denoised sound is thrown away).
fn speech_probability(state: &mut nnnoiseless::DenoiseState<'static>, frame: &Frame) -> f32 {
    const HOP: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
    // RNNoise works on 16-bit-scaled samples.
    let mut input = [0.0f32; HOP];
    let mut output = [0.0f32; HOP];
    let mut speech = 0.0f32;
    for hop in frame.as_chunks::<HOP>().0 {
        for (scaled, sample) in input.iter_mut().zip(hop.iter()) {
            *scaled = sample * 32_768.0;
        }
        let probability = state.process_frame(&mut output, &input);
        if probability.is_finite() {
            speech = speech.max(probability);
        }
    }
    speech
}

/// How much later than the microphone Voice Isolation makes the sound (nothing in Studio):
/// two and a half frames.
pub(crate) fn isolation_delay() -> std::time::Duration {
    const DELAY: std::time::Duration = std::time::Duration::from_millis((dpdfnet::DELAY / 48) as u64);
    if ISOLATION.load(Ordering::Acquire) { DELAY } else { std::time::Duration::ZERO }
}

/// Voice Isolation over `frame` in place.
fn isolate(denoiser: &mut Denoiser, frame: &mut Frame) {
    for hop in frame.as_chunks_mut::<{ dpdfnet::HOP }>().0 {
        denoiser.process(hop);
    }
}

impl Processing {
    /// 20 ms the speakers played: the echo canceller's reference (ignored while it is off).
    pub fn played(&mut self, frame: &Frame) {
        if ECHO_CANCELLATION.load(Ordering::Acquire) {
            self.canceller().played(frame);
        }
    }
    /// Devices were opened: the canceller has an echo path and delay to learn from scratch.
    pub fn opened(&mut self, microphone: Option<&str>, speakers: Option<&str>) {
        self.forget_echo();
        self.devices = (microphone.map(str::to_owned), speakers.map(str::to_owned));
    }
    fn canceller(&mut self) -> &mut crate::echo::Canceller {
        self.echo.get_or_insert_with(|| {
            let known = KNOWN_ECHO.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            Box::new(match &*known {
                Some((devices, echo)) if *devices == self.devices => crate::echo::Canceller::knowing(*echo),
                _ => crate::echo::Canceller::default(),
            })
        })
    }
    /// Frees the canceller, keeping what it knows about these devices.
    fn forget_echo(&mut self) {
        if let Some(echo) = self.echo.take() {
            *KNOWN_ECHO.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some((std::mem::take(&mut self.devices), echo.known()));
        }
    }
    /// Processes `frame` in place; returns the automatic gain it was raised by (dB), which
    /// the send gate discounts so the input sensitivity keeps meaning the microphone's level.
    pub fn apply(&mut self, frame: &mut Frame) -> f32 {
        // First, as in WebRTC: the gain control and denoiser would change the echo path the
        // canceller learns.
        if ECHO_CANCELLATION.load(Ordering::Acquire) {
            self.canceller().capture(frame);
        } else {
            self.echo = None;
        }
        if ISOLATION.load(Ordering::Acquire) {
            isolate(self.denoiser.get_or_insert_with(|| Box::new(Denoiser::new())), frame);
            // What is left is a voice, if anything is.
            self.speech = Some(crate::activity::level_db(frame) > VOICE_DB);
        } else {
            self.denoiser = None;
            self.speech = None;
        }
        if self.speech.is_some() {
            self.speech_hold = 0;
            self.detected = None;
        } else if auto_sensitivity() {
            let detector = self.detector.get_or_insert_with(nnnoiseless::DenoiseState::new);
            self.speech_hold = if speech_probability(detector, frame) >= SPEECH_PROBABILITY {
                SPEECH_HOLD
            } else {
                self.speech_hold.saturating_sub(1)
            };
            self.detected = Some(self.speech_hold > 0);
        } else {
            self.detector = None;
            self.speech_hold = 0;
            self.detected = None;
        }
        // After noise suppression, as in WebRTC: the gain follows the voice, not the room.
        let raised = if GAIN_CONTROL.load(Ordering::Acquire) {
            self.agc.get_or_insert_default().apply(frame)
        } else {
            self.agc = None;
            0.0
        };
        scale(frame, input_gain());
        let boost = f32::from_bits(BOOST_GAIN.load(Ordering::Acquire));
        if boost > 1.0 {
            for sample in frame {
                *sample = crate::limiter::soft(*sample * boost);
            }
        }
        raised
    }

    /// With automatic sensitivity and no Voice Isolation: whether the last frame is speech.
    pub fn detected_speech(&self) -> Option<bool> {
        self.detected
    }

    /// Voice Isolation's verdict. Use the processing state for this frame, even if the setting changed meanwhile.
    pub fn isolation_speech(&self) -> Option<bool> {
        self.speech
    }
}

impl Drop for Processing {
    fn drop(&mut self) {
        self.forget_echo();
    }
}

/// One microphone or speaker device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    /// Stable identifier to store in [`AudioSettings`] (survives restarts and replugging).
    pub id: String,
    /// The name Windows shows, e.g. "Microphone (fifine Microphone)".
    pub name: String,
}

/// The system's audio devices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioDevices {
    pub inputs: Vec<AudioDevice>,
    pub outputs: Vec<AudioDevice>,
    /// Names of the current system default microphone and speakers.
    pub default_input: Option<String>,
    pub default_output: Option<String>,
}

/// List the active microphones and speakers. Blocking (a few to tens of milliseconds of
/// system calls): call it off the UI thread.
pub fn audio_devices() -> AudioDevices {
    let host = cpal::default_host();
    let name = |device: &cpal::Device| device.description().ok().map(|d| d.name().to_string());
    let mut out = AudioDevices {
        default_input: host.default_input_device().as_ref().and_then(name),
        default_output: host.default_output_device().as_ref().and_then(name),
        ..AudioDevices::default()
    };
    let Ok(all) = host.devices() else {
        return out;
    };
    for device in all.take(128) {
        let (Ok(id), Some(name)) = (device.id(), name(&device)) else {
            continue;
        };
        let entry = AudioDevice {
            id: id.to_string(),
            name,
        };
        // (PulseAudio's "Monitor of …" sources are what the speakers play, not microphones.)
        if device.supports_input() && !(cfg!(target_os = "linux") && entry.id.ends_with(".monitor")) {
            out.inputs.push(entry.clone());
        }
        if device.supports_output() {
            out.outputs.push(entry);
        }
    }
    out
}

/// Voice & Video's "Mic Test": the chosen microphone with the call's processing and send
/// gate, played back on the chosen speakers so you hear what others would. Runs until
/// dropped, or stops by itself once [`MicTest::level_db`] has not been read for two seconds
/// (the settings page closed).
pub struct MicTest {
    audio: crate::audio::Audio,
    failure: std::sync::Arc<std::sync::OnceLock<&'static str>>,
}
impl MicTest {
    pub fn start() -> MicTest {
        let failure: std::sync::Arc<std::sync::OnceLock<&'static str>> = Default::default();
        let failed = failure.clone();
        let audio = crate::audio::Audio::start_test(move |error| {
            let _ = failed.set(error);
        });
        MicTest { audio, failure }
    }
    /// Microphone level after processing, in dBFS (-100 when silent or not open yet).
    pub fn level_db(&self) -> f32 {
        self.audio.test_level()
    }
    /// Still capturing (false after a failure or the idle stop).
    pub fn is_running(&self) -> bool {
        self.failure.get().is_none() && self.audio.running()
    }
    /// Why the test cannot hear anything, if it cannot.
    pub fn problem(&self) -> Option<MicTestProblem> {
        if self.failure.get().is_some() {
            return Some(MicTestProblem::Speakers);
        }
        self.audio.microphone_problem().map(MicTestProblem::Microphone)
    }
}

/// What stops a [`MicTest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicTestProblem {
    /// The speakers to play your voice on didn't open.
    Speakers,
    Microphone(crate::MicrophoneProblem),
}

/// The preferences are process-wide: tests that change them take turns.
#[cfg(test)]
pub(crate) fn test_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A deep voice (around 90 Hz) saying three syllables a second, at some -26 dBFS. Its pitch
/// and vowels keep moving like a real one's: Voice Isolation takes a steady buzz for a machine.
#[cfg(test)]
pub(crate) fn deep_voice(i: usize) -> f32 {
    const TURN: f32 = std::f32::consts::TAU;
    let t = i as f32 / 48_000.0;
    let melody = |hz: f32, by: f32| (by * (TURN * hz * t).sin(), by * (1.0 - (TURN * hz * t).cos()) / (TURN * hz));
    let ((slow, slow_phase), (fast, fast_phase)) = (melody(0.9, 0.12), melody(5.0, 0.02));
    let pitch = 90.0 * (1.0 + slow + fast);
    let phase = TURN * 90.0 * (t + slow_phase + fast_phase);
    let vowel = 0.5 + 0.5 * (TURN * 1.7 * t).sin();
    // Its resonances: where, how wide, how strong.
    let throat = [
        (700.0 - 400.0 * vowel, 90.0, 1.0),
        (1200.0 + 900.0 * vowel, 120.0, 0.6),
        (2600.0 + 200.0 * vowel, 180.0, 0.3),
        (3500.0, 250.0, 0.15),
    ];
    let sound: f32 = (1u8..60)
        .map(|n| {
            let hz = f32::from(n) * pitch;
            let level: f32 = throat.iter().map(|(at, wide, strong)| strong / (1.0 + ((hz - at) / wide).powi(2))).sum();
            (level + 0.02) / f32::from(n).powf(0.3) * (f32::from(n) * phase).sin()
        })
        .sum();
    0.12 * sound * (1.6 * (TURN * 3.3 * t).sin()).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_boost_counts_for_the_gate_and_limits_peaks() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        let mut frame = [0.01; 960];
        let before = crate::activity::level_db(&frame);
        set_audio_settings(&AudioSettings {
            microphone_boost: 12.0, automatic_gain_control: false, echo_cancellation: false,
            voice_isolation: false, ..Default::default()
        });
        assert_eq!(processing.apply(&mut frame), 0.0);
        assert!((crate::activity::level_db(&frame) - before - 12.0).abs() < 0.01);
        frame.fill(-0.9);
        processing.apply(&mut frame);
        assert!(frame.iter().all(|s| *s > -1.0 && *s < -0.9));
        set_audio_settings(&AudioSettings::default());
    }

    #[test]
    fn preferences_round_trip_and_clamp() {
        let _serial = test_serial();
        let before = device_revision();
        set_audio_settings(&AudioSettings {
            input_device: Some("wasapi:mic".into()),
            output_device: None,
            input_volume: 3.0,
            microphone_boost: 32.0,
            output_volume: f32::NAN,
            voices: 0.75,
            streams: -1.0,
            voice_isolation: true,
            echo_cancellation: true,
            automatic_gain_control: true,
            listen_to_mic: true,
            input_sensitivity_db: -200.0,
            auto_sensitivity: true,
            open_mic: true,
            stream_attenuation: 7.0,
        });
        let now = audio_settings();
        assert!((now.microphone_boost - 24.0).abs() < 0.001);
        assert_eq!((now.voices, now.streams), (0.75, 0.0));
        assert!(now.listen_to_mic && now.echo_cancellation);
        assert_eq!(now.input_sensitivity_db, -100.0);
        assert_eq!(now.input_device.as_deref(), Some("wasapi:mic"));
        assert_eq!((now.input_volume, now.output_volume), (1.0, 1.0));
        assert!(now.voice_isolation && now.automatic_gain_control && now.auto_sensitivity);
        assert!(now.open_mic);
        assert_eq!(now.stream_attenuation, 1.0);
        assert!(device_revision() > before);
        // Changing only volumes keeps the device revision (no device reopen).
        let revision = device_revision();
        set_audio_settings(&AudioSettings {
            output_volume: 1.5,
            ..now.clone()
        });
        assert_eq!(device_revision(), revision);
        assert_eq!(output_gain(), 1.5);
        set_audio_settings(&AudioSettings::default());
    }

    #[test]
    fn an_open_mic_lights_up_like_others_and_yields_to_push_to_talk() {
        let _serial = test_serial();
        set_audio_settings(&AudioSettings { open_mic: true, input_sensitivity_db: -20.0, ..AudioSettings::default() });
        assert_eq!(speaking_threshold_db(), -45, "not the input sensitivity, which it ignores");
        set_push_to_talk(Some(false));
        assert_eq!(speaking_threshold_db(), i16::MAX);
        set_push_to_talk(Some(true));
        assert_eq!(speaking_threshold_db(), i16::MIN);
        set_push_to_talk(None);
        set_audio_settings(&AudioSettings { input_sensitivity_db: -20.0, auto_sensitivity: false, ..AudioSettings::default() });
        assert_eq!(speaking_threshold_db(), -20);
        set_audio_settings(&AudioSettings::default());
    }

    /// A key strike every 300 ms, or low-pass noise swelling with each breath.
    fn noise(clicks: bool, filtered: bool) -> impl FnMut(usize) -> f32 {
        let mut seed = 1u32;
        let (mut first, mut second, mut bass) = (0.0, 0.0, 0.0);
        move |i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let white = seed as i32 as f32 / i32::MAX as f32;
            first += 0.24 * (white - first);
            second += 0.24 * (first - second);
            bass += 0.02 * (second - bass);
            if clicks && filtered {
                let t = (i % 7900) as f32 / 48_000.0;
                let phase = t * std::f32::consts::TAU;
                let ring = (1300.0 * phase).sin() + (3100.0 * phase).sin() + (5600.0 * phase).sin();
                0.1 * ring * (-t / 0.003).exp() + 0.2 * white * (-t / 0.001).exp()
            } else if clicks {
                white * 0.6 * (-((i % 14_400) as f32) / 150.0).exp()
            } else {
                let band = if filtered { second - bass } else { first };
                band * 0.12 * (1.0 - (i as f32 * std::f32::consts::TAU / 72_000.0).cos())
            }
        }
    }

    #[test]
    fn isolation_rejects_clicks_and_breaths_above_manual_sensitivity() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        GAIN_CONTROL.store(true, Ordering::Release);
        for (clicks, filtered) in [(true, false), (false, false), (true, true), (false, true)] {
            let mut sample = noise(clicks, filtered);
            let mut processing = Processing::default();
            let mut gates = [crate::activity::InputGate::default(), crate::activity::InputGate::default()];
            let mut energy = [0.0f32; 2];
            for n in 0..150 {
                let heard: Frame = std::array::from_fn(|i| sample(n * 960 + i));
                let mut frame = heard;
                let threshold = -55 + processing.apply(&mut frame).round() as i16;
                for (i, gate) in gates.iter_mut().enumerate() {
                    // (The microphone's own sound through a plain gate, to compare with.)
                    let mut out = if i == 0 { heard } else { frame };
                    let speech = if i == 0 { None } else { processing.isolation_speech() };
                    gate.apply(&mut out, Some(threshold), speech);
                    for sent in gate.take_lead().iter().chain([&out]) {
                        energy[i] += sent.iter().map(|s| s * s).sum::<f32>();
                    }
                }
            }
            assert!(energy[0] > 0.0 && energy[1] < energy[0] * 0.01,
                "clicks={clicks}, filtered={filtered}, energy before and after: {energy:?}");
        }
        GAIN_CONTROL.store(false, Ordering::Release);
        ISOLATION.store(false, Ordering::Release);
    }

    #[test]
    fn isolation_keeps_noise_onset_before_a_voiced_harmonic() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        let mut gate = crate::activity::InputGate::default();
        let mut seed = 3u32;
        let mut onset = std::array::from_fn(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed as i32 as f32 / i32::MAX as f32 * 0.04
        });
        processing.apply(&mut onset);
        let mut sent = gate.apply(&mut onset, Some(-55), processing.isolation_speech());
        let mut voiced = 0;
        // (Ten frames, and the two that Voice Isolation gives them out late.)
        for n in 0..12 {
            let mut frame = std::array::from_fn(|i| {
                let phase = (n * 960 + i) as f32 * std::f32::consts::TAU * 175.0 / 48_000.0;
                0.1 * (phase.sin() + 0.5 * (2.0 * phase).sin() + 0.3 * (3.0 * phase).sin())
            });
            processing.apply(&mut frame);
            if gate.apply(&mut frame, Some(-55), processing.isolation_speech()) {
                voiced += 1;
            }
            if n <= 2 {
                sent |= gate.take_lead().iter().any(|lead| crate::activity::level_db(lead) > -90.0);
            }
        }
        ISOLATION.store(false, Ordering::Release);
        assert!(sent && voiced >= 9, "onset sent: {sent}, voiced frames: {voiced}");
    }

    /// Frames of three seconds the gate would open on (Voice Isolation's verdict).
    fn speech_frames(mut sample: impl FnMut(usize) -> f32) -> usize {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        let mut seed = 1u32;
        let count = (0..150)
            .filter(|n| {
                let mut frame: Frame = std::array::from_fn(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    // A quiet room, at about -65 dBFS.
                    sample(n * 960 + i) + seed as i32 as f32 / i32::MAX as f32 * 0.001
                });
                processing.apply(&mut frame);
                processing.isolation_speech() == Some(true)
            })
            .count();
        ISOLATION.store(false, Ordering::Release);
        count
    }

    /// Typing on a desk the microphone stands on: each stroke is a thump at some 90 Hz that
    /// rings for a while, pitched and low like a voice, but with next to nothing above it.
    #[test]
    fn typing_that_shakes_the_desk_is_not_speech() {
        let frames = speech_frames(|i| {
            let t = (i % 8_160) as f32 / 48_000.0;
            let phase = t * std::f32::consts::TAU;
            0.08 * (92.0 * phase).sin() * (-t / 0.06).exp() + 0.004 * (184.0 * phase).sin() * (-t / 0.03).exp()
        });
        assert!(frames <= 3, "thumps taken for a voice in {frames} of 150 frames");
    }

    #[test]
    fn a_deep_voice_is_speech() {
        let frames = speech_frames(deep_voice);
        assert!(frames >= 75, "a voice in only {frames} of 150 frames");
    }

    /// Some sound cards add a constant offset. It is no sound, so it doesn't make a voice a thump.
    #[test]
    fn a_voice_on_an_offset_is_speech() {
        let frames = speech_frames(|i| deep_voice(i) + 0.1);
        assert!(frames >= 75, "a voice in only {frames} of 150 frames");
    }

    #[test]
    fn white_noise_is_not_speech() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        ISOLATION.store(true, Ordering::Release);
        // Fresh white noise each frame: RNNoise's detector doesn't call it speech.
        let mut seed = 1u32;
        for _ in 0..50 {
            let mut frame: Frame = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / 16_777_216.0 * 0.1 - 0.05
            });
            processing.apply(&mut frame);
        }
        assert!(processing.isolation_speech() == Some(false), "steady noise isn't speech");
        ISOLATION.store(false, Ordering::Release);
    }

    /// Just above the 15 dB the automatic gain starts with: noise must not raise it further.
    const AGC_START: f32 = 15.5;

    /// Broadband + 400 Hz low-pass fan noise, optionally with a tonal motor hum and overtones.
    fn fan_noise(level_db: f32, hum_hz: f32, hum_ratio: f32) -> impl FnMut(usize) -> f32 {
        let amp = 10f32.powf(level_db / 20.0);
        let mut seed = 1u32;
        let mut lp = 0.0f32;
        move |i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let w = seed as i32 as f32 / i32::MAX as f32;
            lp += 0.05 * (w - lp);
            let hum = if hum_hz > 0.0 {
                let p = std::f32::consts::TAU * hum_hz * i as f32 / 48_000.0;
                hum_ratio * (p.sin() + 0.35 * (2.0 * p).sin() + 0.15 * (3.0 * p).sin())
            } else {
                0.0
            };
            amp * (0.6 * w + 1.8 * lp + hum)
        }
    }

    #[test]
    fn a_steady_or_tonal_fan_is_not_speech() {
        let _serial = test_serial();
        for (level_db, hum_hz, hum_ratio, agc_on, leading_zeros) in [
            (-45.0, 0.0, 0.0, false, 0usize),
            (-30.0, 0.0, 0.0, false, 0),
            (-45.0, 180.0, 0.5, false, 0),
            (-35.0, 180.0, 0.5, true, 0),
            (-45.0, 220.0, 0.4, true, 0),
            (-30.0, 220.0, 0.4, true, 3),
            (-35.0, 250.0, 0.3, true, 0),
        ] {
            ISOLATION.store(true, Ordering::Release);
            GAIN_CONTROL.store(agc_on, Ordering::Release);
            ECHO_CANCELLATION.store(false, Ordering::Release);
            let mut processing = Processing::default();
            let mut gate = crate::activity::InputGate::default();
            let mut fan = fan_noise(level_db, hum_hz, hum_ratio);
            let mut speech_true = 0usize;
            let mut gate_open = 0usize;
            let mut max_agc = 0.0f32;
            for n in 0..(500 + leading_zeros) {
                let mut frame: Frame = if n < leading_zeros {
                    [0.0; 960]
                } else {
                    std::array::from_fn(|i| fan(n * 960 + i))
                };
                max_agc = max_agc.max(processing.apply(&mut frame));
                // (DPDFNet takes the first second to learn a tone.)
                let learned = n >= 50;
                if learned && processing.isolation_speech() == Some(true) {
                    speech_true += 1;
                }
                if gate.apply(&mut frame, Some(-80), processing.isolation_speech()) && learned {
                    gate_open += 1;
                }
            }
            assert_eq!(
                (speech_true, gate_open),
                (0, 0),
                "fan ({level_db} dB, {hum_hz} Hz, agc={agc_on}) opened the gate: speech={speech_true}, open={gate_open}",
            );
            assert!(max_agc < AGC_START, "fan ({level_db} dB, {hum_hz} Hz) raised AGC by {max_agc} dB");
        }
        // A fan ramping smoothly up from a quiet room stays below the speech gate too.
        ISOLATION.store(true, Ordering::Release);
        GAIN_CONTROL.store(true, Ordering::Release);
        let mut processing = Processing::default();
        let mut gate = crate::activity::InputGate::default();
        let mut fan = fan_noise(0.0, 200.0, 0.4);
        let mut open = 0usize;
        let mut max_agc = 0.0f32;
        for n in 0..600 {
            let db = if n < 100 {
                -65.0
            } else if n < 500 {
                -65.0 + 30.0 * (n - 100) as f32 / 400.0
            } else {
                -35.0
            };
            let gain = 10f32.powf(db / 20.0);
            let mut frame: Frame = std::array::from_fn(|i| fan(n * 960 + i) * gain);
            max_agc = max_agc.max(processing.apply(&mut frame));
            if gate.apply(&mut frame, Some(-80), processing.isolation_speech()) {
                open += 1;
            }
        }
        ISOLATION.store(false, Ordering::Release);
        GAIN_CONTROL.store(false, Ordering::Release);
        assert_eq!(open, 0, "ramping fan opened the gate in {open} of 600 frames");
        assert!(max_agc < AGC_START, "ramping fan raised AGC by {max_agc} dB");
    }

    #[test]
    fn a_voice_over_a_tonal_fan_opens_and_closes_without_buildup() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        GAIN_CONTROL.store(true, Ordering::Release);
        ECHO_CANCELLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        let mut gate = crate::activity::InputGate::default();
        let mut fan = fan_noise(-40.0, 220.0, 0.4);
        let mut ring = std::collections::VecDeque::from([[0.0; 960]; 10]);
        let (mut pre_open, mut voice_open, mut post_open) = (0usize, 0usize, 0usize);
        for n in 0..450 {
            let played = ring.pop_front().unwrap();
            processing.played(&played);
            let speaking = (150..300).contains(&n);
            let mut frame: Frame = std::array::from_fn(|i| {
                let idx = n * 960 + i;
                let voice = if speaking { deep_voice(idx) } else { 0.0 };
                (fan(idx) + voice + 0.1 * played[i]).clamp(-1.0, 1.0)
            });
            processing.apply(&mut frame);
            let open = gate.apply(&mut frame, Some(-80), processing.isolation_speech());
            if open {
                if n < 150 {
                    pre_open += 1;
                } else if n < 300 {
                    voice_open += 1;
                } else if n >= 315 {
                    post_open += 1;
                }
                ring.push_back(frame);
            } else {
                ring.push_back([0.0; 960]);
            }
        }
        ISOLATION.store(false, Ordering::Release);
        GAIN_CONTROL.store(false, Ordering::Release);
        ECHO_CANCELLATION.store(false, Ordering::Release);
        assert_eq!(pre_open, 0, "fan before speech opened the gate in {pre_open} frames");
        assert!(voice_open >= 100, "voice over fan opened only {voice_open} of 150 frames");
        assert_eq!(post_open, 0, "fan after speech kept the gate open in {post_open} frames");
    }

    #[test]
    fn dropouts_wobble_inverted_array_and_non_finite_samples_stay_safe() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        GAIN_CONTROL.store(true, Ordering::Release);
        ECHO_CANCELLATION.store(false, Ordering::Release);

        // 1. Mid-call 60 ms digital-zero dropout during a steady tonal fan must not collapse
        // the floor and trigger false opens or AGC pumping.
        {
            let mut processing = Processing::default();
            let mut gate = crate::activity::InputGate::default();
            let mut fan = fan_noise(-35.0, 220.0, 0.4);
            let (mut open, mut max_agc) = (0usize, 0.0f32);
            for n in 0..300 {
                let mut frame: Frame = if (100..103).contains(&n) {
                    [0.0; 960]
                } else {
                    std::array::from_fn(|i| fan(n * 960 + i))
                };
                max_agc = max_agc.max(processing.apply(&mut frame));
                if gate.apply(&mut frame, Some(-80), processing.isolation_speech()) {
                    open += 1;
                }
            }
            assert_eq!(open, 0, "mid-call dropout reopened gate on fan ({open} frames)");
            assert!(max_agc < AGC_START, "mid-call dropout raised AGC by {max_agc} dB");
        }

        // 2. +/- 3 dB turbulent airflow wobble on a tonal fan stays closed.
        {
            let mut processing = Processing::default();
            let mut gate = crate::activity::InputGate::default();
            let mut fan = fan_noise(-38.0, 220.0, 0.4);
            let (mut open, mut max_agc) = (0usize, 0.0f32);
            for n in 0..500 {
                let gain = 10f32.powf((3.0 * (std::f32::consts::TAU * 0.6 * n as f32 * 0.02).sin()) / 20.0);
                let mut frame: Frame = std::array::from_fn(|i| (fan(n * 960 + i) * gain).clamp(-1.0, 1.0));
                max_agc = max_agc.max(processing.apply(&mut frame));
                if gate.apply(&mut frame, Some(-80), processing.isolation_speech()) {
                    open += 1;
                }
            }
            assert_eq!(open, 0, "wobbling fan opened gate ({open} frames)");
            assert!(max_agc < AGC_START, "wobbling fan raised AGC by {max_agc} dB");
        }

        // 3. Inverted 2-channel mic array through Downmix (+26 dB jump at 100 ms when the
        // opposing channel is dropped) settles and closes cleanly instead of staying open.
        {
            let mut mix = crate::mic::Downmix::new(2, 48_000);
            let mut processing = Processing::default();
            let mut gate = crate::activity::InputGate::default();
            let mut fan = fan_noise(-38.0, 220.0, 0.4);
            let mut late_open = 0usize;
            for n in 0..250 {
                let mut frame: Frame = std::array::from_fn(|i| {
                    let x = fan(n * 960 + i);
                    mix.mix(&[x, -x * 0.9])
                });
                processing.apply(&mut frame);
                if gate.apply(&mut frame, Some(-80), processing.isolation_speech()) && n >= 100 {
                    late_open += 1;
                }
            }
            assert_eq!(late_open, 0, "inverted 2-channel array stayed open after settling ({late_open} frames)");
        }

        // 4. Non-finite samples are sanitised first (no panic or NaN goes on).
        {
            let mut processing = Processing::default();
            let mut bad = [f32::NAN; 960];
            bad[0] = f32::INFINITY;
            bad[1] = f32::NEG_INFINITY;
            processing.apply(&mut bad);
            assert!(bad.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            ISOLATION.store(false, Ordering::Release);
            processing.apply(&mut [0.0; 960]);
        }

        ISOLATION.store(false, Ordering::Release);
        GAIN_CONTROL.store(false, Ordering::Release);
    }

    #[test]
    fn processing_scales_and_denoises_finitely() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        INPUT_GAIN.store(0.5f32.to_bits(), Ordering::Release);
        let mut frame = [0.4f32; 960];
        processing.apply(&mut frame);
        assert!(frame.iter().all(|s| (*s - 0.2).abs() < 1e-6));
        ISOLATION.store(true, Ordering::Release);
        let mut noisy: Frame = std::array::from_fn(|i| ((i * 7919) % 200) as f32 / 1000.0 - 0.1);
        for _ in 0..10 {
            processing.apply(&mut noisy);
        }
        assert!(noisy.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(processing.denoiser.is_some());
        ISOLATION.store(false, Ordering::Release);
        processing.apply(&mut noisy);
        assert!(processing.denoiser.is_none(), "Studio frees the denoiser");
        assert!(processing.isolation_speech().is_none(), "no verdict without it");
        INPUT_GAIN.store(1.0f32.to_bits(), Ordering::Release);
    }

    /// Room noise (white noise, as a fan or hiss) is taken out with Voice Isolation on and
    /// left alone with it off: what the mic test plays back and a call sends.
    #[test]
    fn voice_isolation_removes_noise() {
        let _serial = test_serial();
        let energy = |frame: &Frame| frame.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
        let run = |isolation: bool| {
            ISOLATION.store(isolation, Ordering::Release);
            let mut processing = Processing::default();
            let mut seed = 1u32;
            let (mut heard, mut sent) = (0.0, 0.0);
            // One second; the first 100 ms are the denoiser's delay and warm-up.
            for k in 0..50 {
                let input: Frame = std::array::from_fn(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    seed as i32 as f32 / i32::MAX as f32 * 0.05
                });
                let mut frame = input;
                processing.apply(&mut frame);
                if k >= 5 {
                    heard += energy(&input);
                    sent += energy(&frame);
                }
            }
            10.0 * (heard / sent.max(1e-12)).log10()
        };
        let (off, on) = (run(false), run(true));
        ISOLATION.store(false, Ordering::Release);
        assert!(off.abs() < 0.5, "Studio leaves the microphone as it is ({off:.1} dB)");
        assert!(on > 20.0, "Voice Isolation should take the noise out ({on:.1} dB down)");
    }

    /// A voice over a microphone's own hiss keeps its overtones: filtering them away with the
    /// noise is what makes someone sound muffled.
    #[test]
    fn voice_isolation_keeps_a_voice_clear() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        let mut seed = 1u32;
        let (mut clean, mut sent) = (Vec::new(), Vec::new());
        for n in 0..100 {
            let voice: Frame = std::array::from_fn(|i| deep_voice(i + n * 960));
            let mut frame = voice.map(|sample| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                sample + seed as i32 as f32 / i32::MAX as f32 * 0.005
            });
            processing.apply(&mut frame);
            clean.extend(voice);
            sent.extend(frame);
        }
        ISOLATION.store(false, Ordering::Release);
        // How much of the voice's overtones (its steep parts) is in what is sent.
        let steep = |samples: &[f32]| samples.windows(3).map(|w| f64::from(w[0] - 2.0 * w[1] + w[2])).collect::<Vec<_>>();
        let (clean, sent) = (steep(&clean[24_000..90_000]), steep(&sent[24_000 + dpdfnet::DELAY..90_000 + dpdfnet::DELAY]));
        let kept = clean.iter().zip(&sent).map(|(a, b)| a * b).sum::<f64>() / clean.iter().map(|a| a * a).sum::<f64>();
        assert!((0.8..1.2).contains(&kept), "{kept:.2} of the overtones are left");
    }

    /// The gate's verdict and the sound it is about come out of the denoiser together.
    #[test]
    fn the_verdict_waits_for_its_sound() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        assert_eq!(isolation_delay(), std::time::Duration::from_millis(50));
        let mut processing = Processing::default();
        let mut judged = Vec::new();
        for n in 0..40 {
            // A second of silence with a voice from its middle on.
            let mut frame: Frame = std::array::from_fn(|i| if n < 20 { 0.0 } else { deep_voice(i + (n - 20) * 960) });
            processing.apply(&mut frame);
            judged.push((processing.isolation_speech() == Some(true), crate::activity::level_db(&frame) > -50.0));
        }
        ISOLATION.store(false, Ordering::Release);
        assert_eq!(isolation_delay(), std::time::Duration::ZERO);
        let verdict = judged.iter().position(|(speech, _)| *speech).expect("a voice");
        let sound = judged.iter().position(|(_, heard)| *heard).expect("its sound");
        assert!(sound > 20 && verdict.abs_diff(sound) <= 2, "verdict at frame {verdict}, sound at {sound}");
    }

    #[test]
    fn echo_is_cancelled_first_and_freed_when_off() {
        let _serial = test_serial();
        let (far, echo) = crate::echo::test_call(3, 60);
        let frame = |samples: &[f32], k: usize| -> Frame { samples[k * 960..(k + 1) * 960].try_into().unwrap() };
        let mut processing = Processing::default();
        // Off: nothing is kept for the speakers' audio, and the echo goes through.
        processing.played(&frame(&far, 0));
        assert!(processing.echo.is_none());
        ECHO_CANCELLATION.store(true, Ordering::Release);
        let (mut heard, mut cleaned) = (0.0f64, 0.0f64);
        for k in 0..far.len() / 960 {
            processing.played(&frame(&far, k));
            let mut mic = frame(&echo, k);
            processing.apply(&mut mic);
            if k >= 100 {
                heard += frame(&echo, k).iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
                cleaned += mic.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
            }
        }
        assert!(10.0 * (heard / cleaned).log10() > 25.0, "the echo should be gone after two seconds");
        // A new device starts the canceller over; turning it off frees it.
        processing.opened(None, None);
        assert!(processing.echo.is_none());
        processing.played(&frame(&far, 0));
        assert!(processing.echo.is_some());
        ECHO_CANCELLATION.store(false, Ordering::Release);
        let mut mic = frame(&echo, 0);
        processing.apply(&mut mic);
        assert!(processing.echo.is_none());
        assert_eq!(mic, frame(&echo, 0), "off leaves the microphone as it is");
    }

    #[test]
    fn a_headset_is_known_in_the_next_call() {
        let _serial = test_serial();
        ECHO_CANCELLATION.store(true, Ordering::Release);
        let (far, _) = crate::echo::test_call(2, 80);
        let known = |microphone, listen: usize| {
            let mut processing = Processing::default();
            processing.opened(Some(microphone), Some("headset"));
            for played in &far.as_chunks::<960>().0[..listen] {
                processing.played(played);
                processing.apply(&mut std::array::from_fn(|i| if i % 2 == 0 { 0.0005 } else { -0.0005 }));
            }
            processing.canceller().known()
        };
        assert_eq!(known("headset", 0), 0.0, "nothing is known at first");
        let learnt = known("headset", 100);
        assert!(learnt < -30.0, "{learnt:.0} dB after a pause");
        assert_eq!(known("headset", 0), learnt);
        assert_eq!(known("webcam", 0), 0.0, "another microphone may hear the speakers");
        ECHO_CANCELLATION.store(false, Ordering::Release);
    }

    #[test]
    fn automatic_sensitivity_judges_frames_and_keeps_silence_out() {
        let _serial = test_serial();
        let mut processing = Processing::default();
        AUTO_SENSITIVITY.store(true, Ordering::Release);
        for _ in 0..20 {
            let mut frame = [0.0; 960];
            processing.apply(&mut frame);
            assert_eq!(processing.detected_speech(), Some(false));
        }
        assert!(processing.detector.is_some(), "Voice Isolation off: a detector of its own");
        assert_eq!(gate_threshold_db(false, Some(false)), i16::MAX, "no speech: nothing is sent");
        assert_eq!(gate_threshold_db(false, Some(true)), AUDIBLE_DB);
        AUTO_SENSITIVITY.store(false, Ordering::Release);
        let mut frame = [0.0; 960];
        processing.apply(&mut frame);
        assert_eq!(processing.detected_speech(), None);
        assert!(processing.detector.is_none());
        assert_eq!(gate_threshold_db(true, None), send_threshold_db());
        AUTO_SENSITIVITY.store(true, Ordering::Release);
    }

    /// This machine's device list as RustCord sees it:
    /// `cargo test -p voice --lib -- --ignored --nocapture list_devices`.
    #[test]
    #[ignore]
    fn list_devices() {
        let start = std::time::Instant::now();
        let devices = audio_devices();
        println!("listed in {:?}", start.elapsed());
        println!("default input: {:?}", devices.default_input);
        println!("default output: {:?}", devices.default_output);
        for (kind, list) in [("input", &devices.inputs), ("output", &devices.outputs)] {
            for device in list {
                println!("{kind}: {} [{}]", device.name, device.id);
            }
        }
    }

    /// Runs recordings through the microphone's processing and send gate, to see what a call
    /// would send. `VOICE_FILES` is a folder of 48 kHz mono `.f32` files, each with what the
    /// speakers played as `.far` if anything; each gets a `.pre` (after the processing), an
    /// `.out` (what is sent, silent where the gate is shut) and a `.gate` (a byte per 20 ms).
    /// `VOICE_MANUAL_DB` is an input sensitivity instead of the automatic one:
    /// `cargo test -p voice --lib -- --ignored --nocapture isolation_on_recordings`.
    #[test]
    #[ignore]
    fn isolation_on_recordings() {
        let _serial = test_serial();
        let folder = std::env::var("VOICE_FILES").expect("VOICE_FILES");
        let auto = std::env::var("VOICE_MANUAL_DB").ok().map(|db| db.parse::<i16>().unwrap());
        ISOLATION.store(true, Ordering::Release);
        GAIN_CONTROL.store(true, Ordering::Release);
        ECHO_CANCELLATION.store(true, Ordering::Release);
        for file in std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()) {
            if file.extension().is_none_or(|extension| extension != "f32") {
                continue;
            }
            let bytes = std::fs::read(&file).unwrap();
            let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            // Each recording is a first call, unless `VOICE_CALLS_BEFORE` is set.
            if std::env::var_os("VOICE_CALLS_BEFORE").is_none() {
                *KNOWN_ECHO.lock().unwrap() = None;
            }
            let mut processing = Processing::default();
            let mut gate = crate::activity::InputGate::default();
            let (mut out, mut open): (Vec<Frame>, Vec<u8>) = Default::default();
            let mut pre = Vec::new();
            let far: Vec<f32> = std::fs::read(file.with_extension("far")).unwrap_or_default().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            for (n, frame) in samples.as_chunks::<960>().0.iter().enumerate() {
                processing.played(far.as_chunks::<960>().0.get(n).unwrap_or(&[0.0; 960]));
                let mut frame = *frame;
                let raised = processing.apply(&mut frame);
                pre.extend(frame.iter().flat_map(|s| s.to_le_bytes()));
                let threshold = auto.map_or(-80, |db| db.saturating_add(raised.round() as i16));
                let sent = gate.apply(&mut frame, Some(threshold), processing.isolation_speech());
                let lead = gate.take_lead();
                let start = out.len() - lead.len();
                out[start..].copy_from_slice(lead);
                open[start..].fill(1);
                out.push(frame);
                open.push(sent.into());
            }
            let sent: Vec<u8> = out.as_flattened().iter().flat_map(|s| s.to_le_bytes()).collect();
            std::fs::write(file.with_extension("pre"), pre).unwrap();
            std::fs::write(file.with_extension("out"), sent).unwrap();
            std::fs::write(file.with_extension("gate"), open).unwrap();
        }
        ISOLATION.store(false, Ordering::Release);
        GAIN_CONTROL.store(false, Ordering::Release);
        ECHO_CANCELLATION.store(false, Ordering::Release);
    }

    /// CPU cost of Voice Isolation: `cargo test -p voice --release -- --ignored --nocapture voice_isolation_cost`.
    #[test]
    #[ignore]
    fn voice_isolation_cost() {
        let _serial = test_serial();
        ISOLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        // A tone over noise, fresh each frame (the denoiser sleeps through silence).
        let input: Frame = std::array::from_fn(|i| (i as f32 * 0.05).sin() * 0.2 + ((i * 7919) % 200) as f32 / 4000.0);
        let frames = 500; // 10 s of audio
        let start = std::time::Instant::now();
        for _ in 0..frames {
            let mut frame = input;
            processing.apply(&mut frame);
        }
        let per_frame = start.elapsed() / frames;
        ISOLATION.store(false, Ordering::Release);
        println!("Voice Isolation: {per_frame:?} per 20 ms frame = {:.2}% of one core", per_frame.as_secs_f64() / 0.02 * 100.0);
    }

    /// CPU cost of Echo Cancellation (the played audio and the microphone, while the far end
    /// talks): `cargo test -p voice --release -- --ignored --nocapture echo_cancellation_cost`.
    #[test]
    #[ignore]
    fn echo_cancellation_cost() {
        let _serial = test_serial();
        ECHO_CANCELLATION.store(true, Ordering::Release);
        let mut processing = Processing::default();
        let (far, echo) = crate::echo::test_call(10, 80);
        let frames: Vec<(Frame, Frame)> = (0..far.len() / 960)
            .map(|k| {
                let range = k * 960..(k + 1) * 960;
                (far[range.clone()].try_into().unwrap(), echo[range].try_into().unwrap())
            })
            .collect();
        let start = std::time::Instant::now();
        for (played, heard) in &frames {
            processing.played(played);
            let mut frame = *heard;
            processing.apply(&mut frame);
        }
        let per_frame = start.elapsed() / frames.len() as u32;
        ECHO_CANCELLATION.store(false, Ordering::Release);
        println!("Echo cancellation: {per_frame:?} per 20 ms frame = {:.2}% of one core", per_frame.as_secs_f64() / 0.02 * 100.0);
    }
}
