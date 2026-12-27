//! Short lines said aloud (Rencord's VcNarrator: "Corro joined"), with the
//! voice the system brings: Windows' speech synthesis, played like any other
//! sound of RustCord's; speech-dispatcher on Linux; `say` on macOS. One line
//! after the other, on a thread that ends once nothing was said for a while.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

/// How long the thread waits for another line.
const IDLE: Duration = Duration::from_secs(60);
/// Lines waiting to be said: a crowd coming in isn't read out one by one.
pub const WAITING: usize = 4;

struct Line {
    text: String,
    /// Settings → Accessibility → Text-to-Speech Rate, -10 to 10.
    rate: i32,
    /// 0 to 1.
    volume: f32,
}

#[derive(Default)]
pub struct Narrator {
    lines: Option<Sender<Line>>,
    /// Lines ready to be played, on Windows.
    sounds: Option<Receiver<(Arc<[u8]>, f32)>>,
    waiting: Arc<std::sync::atomic::AtomicUsize>,
}

impl Narrator {
    pub fn say(&mut self, ctx: &eframe::egui::Context, text: String, rate: i32, volume: f32) {
        use std::sync::atomic::Ordering::Relaxed;
        if volume <= 0.0 || self.waiting.load(Relaxed) >= WAITING {
            return;
        }
        let mut line = Line { text, rate: rate.clamp(-10, 10), volume };
        self.waiting.fetch_add(1, Relaxed);
        if let Some(tx) = &self.lines {
            match tx.send(line) {
                Ok(()) => return,
                // (The thread had nothing to do and ended.)
                Err(back) => line = back.0,
            }
        }
        let (tx, rx) = mpsc::channel();
        let (sound_tx, sound_rx) = mpsc::channel();
        let (ctx, waiting) = (ctx.clone(), self.waiting.clone());
        let started = std::thread::Builder::new().name("rustcord-narrator".into()).spawn(move || {
            // (Until nothing came for a while, or nothing can come any more.)
            while let Ok(line) = rx.recv_timeout(IDLE) {
                if let Some(sound) = system::say(&line) {
                    let _ = sound_tx.send((sound, line.volume));
                    ctx.request_repaint();
                }
                waiting.fetch_sub(1, Relaxed);
            }
        });
        if started.is_ok() && tx.send(line).is_ok() {
            (self.lines, self.sounds) = (Some(tx), Some(sound_rx));
        } else {
            self.waiting.store(0, Relaxed);
        }
    }

    /// A line to play now (Windows; the other systems play them themselves).
    pub fn ready(&mut self) -> Option<(Arc<[u8]>, f32)> {
        self.sounds.as_ref()?.try_recv().ok()
    }
}

#[cfg(windows)]
mod system {
    use super::Line;
    use std::sync::Arc;
    use windows::core::{Result, HSTRING};
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    use windows::Storage::Streams::DataReader;

    /// The line as a WAV file, in the voice picked in Windows' settings.
    pub fn say(line: &Line) -> Option<Arc<[u8]>> {
        spoken(line).map_err(|e| log::warn!("narrator: {e}")).ok()
    }

    fn spoken(line: &Line) -> Result<Arc<[u8]>> {
        let voice = SpeechSynthesizer::new()?;
        // (A third of the usual speed to three times it, as for Speak Message.)
        voice.Options()?.SetSpeakingRate(3f64.powf(line.rate as f64 / 10.0).clamp(0.5, 6.0))?;
        let stream = voice.SynthesizeTextToStreamAsync(&HSTRING::from(line.text.as_str()))?.get()?;
        let size = stream.Size()?.min(16 << 20) as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.get()?;
        let mut wav = vec![0; size as usize];
        reader.ReadBytes(&mut wav)?;
        Ok(wav.into())
    }

    #[test]
    fn a_line_becomes_a_sound() {
        let line = Line { text: "Corro joined".into(), rate: 0, volume: 1.0 };
        // (A Windows without voices, such as a server's, says nothing.)
        if let Some(wav) = say(&line) {
            assert!(wav.starts_with(b"RIFF"));
            assert!(crate::audio::playable(wav).is_ok());
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::Line;
    use std::process::Command;
    use std::sync::Arc;

    /// Says the line and waits until it's over.
    pub fn say(line: &Line) -> Option<Arc<[u8]>> {
        let mut command;
        if cfg!(target_os = "macos") {
            // (Its volume is a command inside the text; "[[" can't come from a name.)
            command = Command::new("say");
            let words_per_minute = (175.0 * 3f32.powf(line.rate as f32 / 10.0)).round().to_string();
            command.args(["-r", &words_per_minute, "--"]).arg(format!("[[volm {:.2}]] {}", line.volume, line.text));
        } else {
            // speech-dispatcher, which most desktops have. Its volume runs -100..100.
            command = Command::new("spd-say");
            let (rate, volume) = ((line.rate * 10).to_string(), ((line.volume * 200.0) as i32 - 100).to_string());
            command.args(["-w", "-r", &rate, "-i", &volume, "--", &line.text]);
        }
        if let Err(e) = command.status() {
            log::warn!("narrator: {e}");
        }
        None
    }
}
