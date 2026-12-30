//! When to tell Discord you're typing, as its web client does: a moment after
//! you start (a message sent before then never says it), then again every few
//! seconds while you keep typing.

use discord::model::Id;
use std::time::{Duration, Instant};

/// How long after the first key the signal goes.
const DELAY: Duration = Duration::from_millis(1500);
/// Others see "is typing" for about ten seconds: said again a little before.
const REPEAT: Duration = Duration::from_secs(8);

/// The signal of the message you're writing.
#[derive(Clone, Copy)]
struct Signal {
    channel: Id,
    /// The key it was planned at (the next one counts from there).
    typed: Instant,
    /// When it goes; None once it has gone.
    due: Option<Instant>,
}

#[derive(Default)]
pub struct TypingSignal(Option<Signal>);

impl TypingSignal {
    /// You typed in `channel`. (Another channel's signal is forgotten.)
    pub fn typed(&mut self, channel: Id, now: Instant) {
        let last = self.0.filter(|s| s.channel == channel);
        let since = last.map(|s| now.saturating_duration_since(s.typed));
        if last.is_some_and(|s| s.due.is_some()) || since.is_some_and(|t| t < REPEAT) {
            return;
        }
        // After a pause in the same message it is said at once.
        let wait = if since.is_some_and(|t| t >= REPEAT * 2) { Duration::ZERO } else { DELAY };
        self.0 = Some(Signal { channel, typed: now, due: Some(now + wait) });
    }

    /// The channel to say it in now, if its signal is due (noted as sent).
    pub fn due(&mut self, now: Instant) -> Option<Id> {
        let signal = self.0.as_mut().filter(|s| s.due.is_some_and(|at| at <= now))?;
        signal.due = None;
        Some(signal.channel)
    }

    /// When the waiting signal goes.
    pub fn next(&self) -> Option<Instant> {
        self.0?.due
    }

    /// You took back all you had written in `channel`: a signal still waiting
    /// doesn't go.
    pub fn emptied(&mut self, channel: Id) {
        self.0 = self.0.filter(|s| s.channel != channel || s.due.is_none());
    }

    /// You sent a message in `channel`: it ends "is typing" for everyone, so
    /// the next one starts afresh, and a signal still waiting doesn't go.
    pub fn message_sent(&mut self, channel: Id) {
        self.0 = self.0.filter(|s| s.channel != channel);
    }
}

/// Whether `text` is something you say to the others: not a command, nor a
/// reaction to the newest message ("+:tada:").
pub fn says_something(text: &str) -> bool {
    !text.is_empty() && !text.starts_with('/') && !is_reaction(text)
}

/// "+", "+:", "+:ta", "+:tada:" (but not "+1").
fn is_reaction(text: &str) -> bool {
    let Some(name) = text.strip_prefix('+') else { return false };
    let Some(name) = name.strip_prefix(':') else { return name.is_empty() };
    let word = name.strip_suffix(':').unwrap_or(name);
    name != ":" && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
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
    fn one_long_message_says_it_after_a_moment_then_every_few_seconds() {
        let times: Vec<u64> = (0..=20).map(|s| s * 1000).collect();
        // Due at 1.5 s (seen at 2 s), again from the key at 8 s, 1.5 s later
        // (seen at 10 s), and from the one at 16 s.
        assert_eq!(run(&times, false), [2000, 10000, 18000]);
    }

    #[test]
    fn after_a_pause_it_is_said_at_once() {
        let (mut signal, t0) = (TypingSignal::default(), Instant::now());
        let at = |s| t0 + Duration::from_secs(s);
        signal.typed(Id(1), at(0));
        assert_eq!(signal.due(at(2)), Some(Id(1)));
        signal.typed(Id(1), at(16));
        assert_eq!(signal.due(at(16)), Some(Id(1)));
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

    #[test]
    fn an_emptied_message_box_says_nothing() {
        let (mut signal, t0) = (TypingSignal::default(), Instant::now());
        signal.typed(Id(1), t0);
        signal.emptied(Id(1));
        assert_eq!(signal.next(), None);
        // Said already: still said, and not again for a while.
        signal.typed(Id(1), t0);
        assert!(signal.due(t0 + Duration::from_secs(2)).is_some());
        signal.emptied(Id(1));
        signal.typed(Id(1), t0 + Duration::from_secs(3));
        assert_eq!(signal.next(), None);
    }

    #[test]
    fn commands_and_reactions_are_not_typing() {
        for text in ["", "/", "/shrug hi", "+", "+:", "+:ta", "+:tada:"] {
            assert!(!says_something(text), "{text}");
        }
        for text in ["h", "+1", "+::", "+:ta da:", "a/b", ":tada:"] {
            assert!(says_something(text), "{text}");
        }
    }
}
