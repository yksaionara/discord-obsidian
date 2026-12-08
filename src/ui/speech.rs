//! Reads a message aloud with the system's voice, for the Speak Message
//! add-on: speech-dispatcher's `spd-say` on Linux and the BSDs, `say` on
//! macOS, and Windows's own synthesizer through PowerShell. Each runs apart
//! from the app, which keeps no voice of its own in memory.

use std::process::{Command, Stdio};

/// What's read for a message: who wrote it, then its text.
pub fn utterance(author: &str, body: &str) -> String {
    let body = body.trim();
    if author.trim().is_empty() {
        body.to_owned()
    } else {
        format!("{} said {body}", author.trim())
    }
}

/// Starts reading `text`, and returns.
pub fn speak(text: &str) {
    let mut command = command(text);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match command.spawn() {
        // Reaped when it's done, so no process is left behind.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(error) => {
            let program = command.get_program().to_string_lossy();
            tracing::warn!(%error, %program, "could not read a message aloud");
        }
    }
}

#[cfg(windows)]
fn command(text: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new("powershell");
    // The text goes through the environment, never the command line.
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.Speech; \
             (New-Object System.Speech.Synthesis.SpeechSynthesizer).Speak($env:OBSIDIAN_SPEAK)",
        ])
        .env("OBSIDIAN_SPEAK", text)
        .creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(target_os = "macos")]
fn command(text: &str) -> Command {
    let mut command = Command::new("say");
    command.args(["--", text]);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn command(text: &str) -> Command {
    let mut command = Command::new("spd-say");
    command.args(["--", text]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_who_wrote_it_first() {
        assert_eq!(utterance("Ann", " hi there\n"), "Ann said hi there");
        assert_eq!(utterance("", "hi"), "hi");
    }
}
