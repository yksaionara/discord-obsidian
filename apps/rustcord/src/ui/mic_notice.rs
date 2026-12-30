//! A notice while you're in a call and RustCord has no sound from your
//! microphone, as Discord's "isn't detecting any input from your mic". RustCord
//! says why, because each reason has a different way out.

use super::voice_notice::nagbar;
use crate::app::{RustCord, SettingsTab};
use crate::i18n::tr;
use eframe::egui::{self, Color32};
use std::time::{Duration, Instant};
use voice::{MicTestProblem, MicrophoneProblem};

/// How long the microphone may be gone before the notice: a headset that
/// changes its Bluetooth profile is back sooner.
const PATIENCE: Duration = Duration::from_secs(3);

/// The bar's colour: Discord's warning yellow, with black on it.
const YELLOW: Color32 = Color32::from_rgb(0xf0, 0xb2, 0x32);

/// The notice in the call you're in. Calls are told apart by their generation.
#[derive(Default)]
pub struct MicNotice {
    /// The call without a microphone, and since when it has none.
    since: Option<(u64, Instant)>,
    /// The call whose notice you closed.
    closed: Option<u64>,
}

impl MicNotice {
    /// Whether the notice shows for `call`, whose microphone is `missing`, or
    /// how long until it does.
    fn due(&mut self, call: Option<u64>, missing: bool, now: Instant) -> Result<bool, Duration> {
        let Some(call) = call.filter(|call| missing && self.closed != Some(*call)) else {
            self.since = None;
            return Ok(false);
        };
        let since = match self.since {
            Some((of, since)) if of == call => since,
            _ => self.since.insert((call, now)).1,
        };
        match PATIENCE.checked_sub(now.saturating_duration_since(since)) {
            Some(left) if !left.is_zero() => Err(left),
            _ => Ok(true),
        }
    }
}

/// Why RustCord has no sound from your microphone, and what helps.
fn microphone_text(problem: MicrophoneProblem) -> &'static str {
    match problem {
        MicrophoneProblem::Missing => tr("Discord Obsidian found no microphone. Connect one, or choose another input device."),
        MicrophoneProblem::NotAllowed if cfg!(windows) => {
            tr("Windows doesn't let Discord Obsidian use your microphone. Turn on \u{201c}Let desktop apps access your microphone\u{201d} in Windows' privacy settings.")
        }
        MicrophoneProblem::NotAllowed => tr("Your computer doesn't let Discord Obsidian use your microphone. Allow it in the system's privacy settings."),
        MicrophoneProblem::Busy => tr("Another program has your microphone to itself. Close that program, or choose another input device."),
        MicrophoneProblem::Failed => tr("Discord Obsidian can't hear your microphone. Reconnect it, or choose another input device."),
    }
}

/// What stops the Mic Test.
pub(crate) fn test_text(problem: MicTestProblem) -> &'static str {
    match problem {
        MicTestProblem::Speakers => tr("Discord Obsidian can't play your voice back, because your speakers didn't open. Choose another output device."),
        MicTestProblem::Microphone(problem) => microphone_text(problem),
    }
}

/// Pretend trouble with the microphone, for looking at the notice.
fn pretended() -> Option<MicrophoneProblem> {
    Some(match crate::diagnostics::dev_var("RUSTCORD_DEV_MICROPHONE").ok()?.as_str() {
        "missing" => MicrophoneProblem::Missing,
        "blocked" => MicrophoneProblem::NotAllowed,
        "busy" => MicrophoneProblem::Busy,
        _ => MicrophoneProblem::Failed,
    })
}

impl RustCord {
    /// The bar, while it's due. True when it shows.
    pub(super) fn mic_notice_ui(&mut self, ctx: &egui::Context) -> bool {
        // (Muted, or listening to a Stage: nobody waits for your voice.)
        let speaking = !self.self_mute && !self.self_deaf && !matches!(self.my_stage(), Some((_, role)) if role != crate::store::StageRole::Speaker);
        let call = self.voice.as_ref().filter(|v| v.connected && speaking).map(|v| v.gen);
        let problem = call.and_then(|_| pretended().or_else(voice::call_microphone_problem));
        match self.mic_notice.due(call, problem.is_some(), Instant::now()) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(left) => {
                ctx.request_repaint_after(left);
                return false;
            }
        }
        let Some(problem) = problem else { return false };
        let t = self.theme.clone();
        let blocked = problem == MicrophoneProblem::NotAllowed && cfg!(any(windows, target_os = "macos"));
        let button = if blocked { tr("Open Settings") } else { tr("Voice Settings") };
        let answer = nagbar(ctx, &t, "mic_notice", (YELLOW, Color32::BLACK), Color32::from_black_alpha(30), microphone_text(problem), Some(button));
        if answer.action {
            if blocked {
                crate::app_links::microphone_privacy();
            } else {
                self.settings_tab = SettingsTab::VoiceVideo;
                self.settings_open = true;
            }
        } else if answer.dismiss {
            self.mic_notice.closed = call;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_shows_and_stays_closed_for_that_call() {
        let mut notice = MicNotice::default();
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        assert_eq!(notice.due(None, false, at(0)), Ok(false));
        assert_eq!(notice.due(Some(1), true, at(0)), Err(PATIENCE));
        assert_eq!(notice.due(Some(1), true, at(2)), Err(Duration::from_secs(1)));
        // Back in time: the next loss waits again.
        assert_eq!(notice.due(Some(1), false, at(2)), Ok(false));
        assert_eq!(notice.due(Some(1), true, at(4)), Err(PATIENCE));
        assert_eq!(notice.due(Some(1), true, at(7)), Ok(true));
        notice.closed = Some(1);
        assert_eq!(notice.due(Some(1), true, at(8)), Ok(false));
        // The next call is a new one.
        assert_eq!(notice.due(Some(2), true, at(9)), Err(PATIENCE));
        assert_eq!(notice.due(Some(2), true, at(12)), Ok(true));
    }
}
