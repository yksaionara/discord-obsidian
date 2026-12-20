//! When to tell Discord you're typing, as Discord web does: a moment after
//! you start (a message sent before then never says it), then again every
//! few seconds while you keep typing.

use discord::model::Id;
use std::time::{Duration, Instant};

/// How long after the first key the signal goes.
const DELAY: Duration = Duration::from_millis(1500);
/// Others see "is typing" for about ten seconds: say it again a little before.
const REPEAT: Duration = Duration::from_secs(8);

/// The signal waiting to go, and the last one sent: where and when.
#[derive(Default)]
pub struct TypingSignal {
    due: Option<(Id, Instant)>,
    sent: Option<(Id, Instant)>,
}

impl TypingSignal {
    /// You typed in `channel`. (Another channel's waiting signal is dropped.)
    pub fn typed(&mut self, channel: Id, now: Instant) {
        let fresh = self.sent.is_some_and(|(c, at)| c == channel && now.saturating_duration_since(at) < REPEAT);
        if !fresh && !self.due.is_some_and(|(c, _)| c == channel) {
            self.due = Some((channel, now + DELAY));
        }
    }

    /// The channel to say it in now, if its signal is due (noted as sent).
    pub fn due(&mut self, now: Instant) -> Option<Id> {
        let (channel, at) = self.due.filter(|&(_, at)| at <= now)?;
        self.due = None;
        self.sent = Some((channel, at));
        Some(channel)
    }

    /// When the waiting signal goes.
    pub fn next(&self) -> Option<Instant> {
        self.due.map(|(_, at)| at)
    }

    /// You sent a message in `channel`: it ends "is typing" for everyone, so
    /// the next one starts afresh, and a signal still waiting doesn't go.
    pub fn message_sent(&mut self, channel: Id) {
        if self.due.is_some_and(|(c, _)| c == channel) {
            self.due = None;
        }
        if self.sent.is_some_and(|(c, _)| c == channel) {
            self.sent = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Types (and, with `send`, sends) at each of `times` (ms), looking for a
    /// due signal before each key as a frame would; the times it went.
    fn run(times: &[u64], send: bool) -> Vec<u64> {
        let (mut signal, t0) = (TypingSignal::default(), Instant::now());
        let mut said = Vec::new();
        for &ms in times {
            let now = t0 + Duration::from_millis(ms);
            if signal.due(now).is_some() {
                said.push(ms);
            }
            signal.typed(Id(1), now);
            if send {
                signal.message_sent(Id(1));
            }
        }
        said
    }

    #[test]
    fn many_short_messages_in_a_row_never_say_it() {
        let times: Vec<u64> = (0..20).map(|i| i * 500).collect();
        assert!(run(&times, true).is_empty());
    }

    #[test]
    fn one_long_message_says_it_after_a_moment_then_every_eight_seconds() {
        let times: Vec<u64> = (0..=20).map(|s| s * 1000).collect();
        // Due at 1.5 s (seen at 2 s), again at 1.5 s + 8 s (11 s, seen at 12 s).
        assert_eq!(run(&times, false), [2000, 12000]);
    }

    #[test]
    fn typing_elsewhere_drops_the_waiting_signal() {
        let (mut signal, t0) = (TypingSignal::default(), Instant::now());
        signal.typed(Id(1), t0);
        signal.typed(Id(2), t0 + Duration::from_millis(500));
        assert_eq!(signal.due(t0 + Duration::from_secs(1)), None);
        assert_eq!(signal.due(t0 + Duration::from_secs(2)), Some(Id(2)));
        assert_eq!(signal.next(), None);
    }
}
