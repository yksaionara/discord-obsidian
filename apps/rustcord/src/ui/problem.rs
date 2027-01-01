//! "Report a Problem" (the title bar's Help button, Settings → Voice &
//! Video): what went wrong in the person's words, with this run's log and the
//! one before it, sent to Discord Obsidian's developer as a direct message
//! from them. It is a message like any other: they see it go, and can delete
//! it.
//!
//! The logs hold no messages or logins, but they do name accounts, servers
//! and folders. [`clean`] takes those out before anything leaves the PC, and
//! "See What's Sent" opens the very file.

use super::button::{Alert, Button};
use crate::app::RustCord;
use crate::i18n::tr;
use discord::model::{channel_kind, Id, Upload, UploadData};
use eframe::egui::{self, RichText, TextEdit};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError};

/// The account reports go to.
const DEVELOPER: Id = Id(396448446740955136);
const FILE: &str = "discord-obsidian-report.txt";
/// The most of each log that is sent, its end: together under Discord's 10 MB.
const THIS_RUN: u64 = 6 << 20;
const LAST_RUN: u64 = 1 << 20;
const MAX_NOTE: usize = 1500;

/// The dialog, while it's open.
pub struct Problem {
    note: String,
    /// The cleaned logs, made on a thread of their own.
    logs: Result<String, Receiver<String>>,
}

impl RustCord {
    pub fn open_problem(&mut self) {
        let Some(log) = crate::diagnostics::log_path() else {
            self.toast(tr("There is no log to send."), true);
            return;
        };
        log::info!("report: {}", self.problem_details());
        let (send, logs) = std::sync::mpsc::channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let mut names = Names::default();
            let mut text = String::new();
            for (title, path, most) in [("This run", log.clone(), THIS_RUN), ("The run before", crate::diagnostics::previous_log(log), LAST_RUN)] {
                if let Some(tail) = tail(&path, most) {
                    text += &format!("===== {title} =====\n{}\n", clean(&tail, &mut names));
                }
            }
            let _ = send.send(text);
            ctx.request_repaint();
        });
        self.problem = Some(Problem { note: String::new(), logs: Err(logs) });
    }

    /// What is asked first about a call that echoes or a stream that stops.
    fn problem_details(&self) -> String {
        let audio = self.voice_ui.prefs.audio();
        let on = |on: bool| if on { "on" } else { "off" };
        format!(
            "Discord Obsidian {} on {}; input profile {}, echo cancellation {}, noise suppression {}, automatic gain {}, video hardware acceleration {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            self.voice_ui.prefs.profile_name(),
            on(audio.echo_cancellation),
            on(audio.voice_isolation),
            on(audio.automatic_gain_control),
            on(self.voice_ui.prefs.video_hardware_acceleration),
        )
    }

    pub(super) fn problem_ui(&mut self, ctx: &egui::Context) {
        let Some(report) = self.problem.as_mut() else { return };
        if let Err(coming) = &report.logs {
            match coming.try_recv() {
                Ok(text) => report.logs = Ok(text),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => report.logs = Ok(String::new()),
            }
        }
        let t = self.theme.clone();
        // (Nobody can write to themselves.)
        let mine = self.store.me_id() == Some(DEVELOPER);
        let ready = report.logs.is_ok();
        let (mut see, mut help) = (false, false);
        let answer = Alert::new("problem", tr("Report a Problem"), Button::primary(if mine { "See What's Sent" } else { "Send Report" }).enabled(ready).loading(!ready))
            .subtitle(tr("It goes to Discord Obsidian's developer as a direct message from you, with this app's log. The log has no messages or passwords, and names, IDs and addresses are taken out."))
            .show(ctx, &t, |ui| {
                super::settings::field_label(ui, &t, "What went wrong, and when?");
                ui.add(
                    TextEdit::multiline(&mut report.note)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY)
                        .char_limit(MAX_NOTE)
                        .hint_text(RichText::new(tr("My friend's screen froze around 9:30, and I heard myself echo")).color(t.text_muted)),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if !mine {
                        see = ui.add_enabled(ready, egui::Link::new(RichText::new(tr("See What's Sent")).size(14.0))).clicked();
                        ui.add_space(12.0);
                    }
                    help = ui.link(RichText::new(tr("Discord Help Center")).size(14.0)).clicked();
                });
            });
        if help {
            ctx.open_url(egui::OpenUrl::new_tab("https://support.discord.com"));
        }
        if answer.cancel {
            self.problem = None;
        } else if see || (mine && answer.confirm && ready) {
            self.see_problem();
        } else if answer.confirm && ready {
            self.send_problem();
        }
    }

    /// The file as it would be sent: the note, the details and the logs.
    fn problem_text(&self) -> Option<(String, String)> {
        let report = self.problem.as_ref()?;
        let logs = report.logs.as_ref().ok()?;
        let note = report.note.trim();
        let details = self.problem_details();
        Some((format!("{note}\n\n{details}\n\n{logs}"), if note.is_empty() { details } else { format!("{note}\n-# {details}") }))
    }

    fn see_problem(&mut self) {
        let Some((text, _)) = self.problem_text() else { return };
        let Some(path) = crate::diagnostics::log_path().map(|log| log.with_file_name(FILE)) else { return };
        match std::fs::write(&path, text) {
            Ok(()) => super::settings::open_folder(&path),
            Err(e) => self.toast(crate::i18n::trf("Couldn't save the file: {e}", &[("e", &e)]), true),
        }
    }

    fn send_problem(&mut self) {
        let Some((text, message)) = self.problem_text() else { return };
        self.problem = None;
        let file = Upload { filename: FILE.into(), description: None, data: UploadData::Memory(text.into_bytes().into()), anonymise: Some(false) };
        self.send_file_to(DEVELOPER, message, file);
    }

    /// Opens the DM with `user` and sends `file` there.
    fn send_file_to(&mut self, user: Id, text: String, file: Upload) {
        let dm = self.store.channels.private().find(|c| c.kind == channel_kind::DM && c.recipients.first().is_some_and(|u| u.id == user)).map(|c| c.id);
        match dm {
            Some(dm) => {
                self.current_guild = None;
                self.select_channel(Some(dm));
                self.ensure_loaded(dm);
                self.send_prepared(dm, text, Some(vec![file]), None);
            }
            None => {
                self.pending_dm_file = Some((user, text, file));
                self.backend.send(crate::backend::Command::OpenDm(user));
            }
        }
    }
}

/// The last `most` bytes of the file at `path`, from the start of a line.
fn tail(path: &Path, most: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let from = file.metadata().ok()?.len().saturating_sub(most);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(most).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(match text.split_once('\n') {
        Some((_, rest)) if from > 0 => rest.to_owned(),
        _ => text.into_owned(),
    })
}

/// The stand-ins given to Discord's IDs: the same one for the same ID, so a
/// log can still be followed.
#[derive(Default)]
struct Names(HashMap<String, usize>);

impl Names {
    fn of(&mut self, id: &str) -> String {
        let next = self.0.len() + 1;
        format!("id{}", self.0.entry(id.to_owned()).or_insert(next))
    }
}

/// `log` without what says who someone is: Discord's IDs, e-mail and IP
/// addresses, the account's folder name, all of a link but its site, and
/// anything that looks like a key.
fn clean(log: &str, names: &mut Names) -> String {
    let mut out = String::with_capacity(log.len());
    let mut rest = log;
    while let Some(first) = rest.chars().next() {
        let word = |c: char| c.is_alphanumeric() || "_-.@+%".contains(c);
        if !word(first) {
            // An IPv6 address may start with its colons.
            let end = address_end(rest);
            if end > 0 {
                out += "[address]";
                rest = &rest[end..];
            } else {
                out.push(first);
                rest = &rest[first.len_utf8()..];
            }
            continue;
        }
        let end = address_end(rest);
        if end > 0 {
            out += "[address]";
            rest = &rest[end..];
            continue;
        }
        let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
        let token = &rest[..end];
        let after = &rest[end..];
        let folders = matches!(token.to_ascii_lowercase().as_str(), "users" | "home") && out.ends_with(['\\', '/']) && after.starts_with(['\\', '/']);
        if folders {
            let name = after.trim_start_matches(['\\', '/']);
            out += token;
            out += &after[..after.len() - name.len()];
            out += "[you]";
            rest = &name[name.find(['\\', '/', '"', '\'', '\n']).unwrap_or(name.len())..];
            continue;
        }
        if matches!(token, "http" | "https" | "ws" | "wss") && after.starts_with("://") {
            let link = &after[3..];
            let link = &link[..link.find(|c: char| c.is_whitespace() || "\"'<>)".contains(c)).unwrap_or(link.len())];
            // (A name and password may come before the site.)
            let site = link.split(['/', '?', '#']).next().unwrap_or_default().rsplit('@').next().unwrap_or_default();
            out += &format!("{token}://{}", clean(site, names));
            if link.len() > site.len() {
                out += "/…";
            }
            rest = &after[3 + link.len()..];
            continue;
        }
        out += &clean_word(token, names);
        rest = after;
    }
    out
}

/// How much of the start of `text` is an IP address (0: none).
fn address_end(text: &str) -> usize {
    let end = text.find(|c: char| !(c.is_ascii_hexdigit() || c == ':')).unwrap_or(text.len());
    // (Times and Rust's paths have colons too.)
    if text[..end].matches(':').count() >= 4 && text[..end].parse::<std::net::Ipv6Addr>().is_ok() {
        return end;
    }
    let end = text.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(text.len());
    let address = text[..end].trim_end_matches('.');
    if address.parse::<std::net::Ipv4Addr>().is_ok() { address.len() } else { 0 }
}

fn clean_word(word: &str, names: &mut Names) -> String {
    if word.find('@').is_some_and(|at| at > 0 && word[at..].contains('.')) {
        return "[e-mail]".into();
    }
    let count = |is: fn(&char) -> bool| word.chars().filter(is).count();
    if word.len() >= 24 && count(char::is_ascii_digit) >= 3 && count(char::is_ascii_uppercase) >= 3 && count(char::is_ascii_lowercase) >= 3 {
        return "[key]".into();
    }
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let (number, after) = rest.split_at(digits);
        out += &if (17..=20).contains(&digits) { names.of(number) } else { number.to_owned() };
        let next = after.find(|c: char| c.is_ascii_digit()).unwrap_or(after.len());
        out += &after[..next];
        rest = &after[next..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaned(text: &str) -> String {
        clean(text, &mut Names::default())
    }

    #[test]
    fn a_report_names_nobody() {
        for (line, sent) in [
            ("watch: requesting guild:396448446740955136:518180805093359638:396448446740955136", "watch: requesting guild:id1:id2:id1"),
            ("nonce123456789012345678x", "nonceid1x"),
            (r"C:\Users\Jane Doe\AppData\Roaming\x.log", r"C:\Users\[you]\AppData\Roaming\x.log"),
            (r#"path "C:\\Users\\jane""#, r#"path "C:\\Users\\[you]""#),
            ("/home/jane/.config and /Users/jane", "/home/[you]/.config and /Users/[you]"),
            ("from jane.doe@example.com.", "from [e-mail]"),
            ("voice server 203.0.113.7:50001, 2001:db8:0:0:1:0:0:1 too", "voice server [address]:50001, [address] too"),
            ("GET https://jane:pw@cdn.discordapp.com/avatars/5/a.png?ex=1 failed", "GET https://cdn.discordapp.com/… failed"),
            ("https://203.0.113.7/x", "https://[address]/…"),
            ("login MTIzNDU2Nzg5.Gx1y2z.AbCdEfGhIjKlMnOpQrStUvWx01", "login [key]"),
            ("ünï 🦀 “quoted”", "ünï 🦀 “quoted”"),
        ] {
            assert_eq!(cleaned(line), sent);
        }
    }

    #[test]
    fn what_tells_of_the_problem_stays() {
        for line in [
            "[2026-12-27T17:26:00.717Z INFO  obsidian::golive] watch stats: H264 1720x1080 7fps 456kbps (dropped 80)",
            "voice::bwe: 9000 kbit/s, 0.0% lost, probes [2, 3]\nPANIC on thread 'main': a::b::c at 0x00007ff6a1b2c3d4",
            "Discord Obsidian 0.6.28 starting (pid 22108)",
            "microphone opened: Microphone (BlackShark V2 Pro PS - Chat) (48000 Hz, 1 ch)",
        ] {
            assert_eq!(cleaned(line), line);
        }
    }

    #[test]
    fn the_end_of_a_long_log_is_sent_from_a_whole_line() {
        let path = std::env::temp_dir().join(format!("obsidian-report-{}.log", std::process::id()));
        std::fs::write(&path, "first line\nsecond\nthird\n").unwrap();
        assert_eq!(tail(&path, 100).unwrap(), "first line\nsecond\nthird\n");
        assert_eq!(tail(&path, 9).unwrap(), "third\n");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(tail(&path, 9), None);
    }
}
