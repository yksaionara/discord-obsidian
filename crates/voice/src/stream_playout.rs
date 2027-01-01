// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/stream_playout.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord adjusts the bridge delay to the scheduling gaps between the two clocks.
//! Bridge stream/call ticks without cutting PCM during ordinary scheduling bursts.
use crate::PlaybackFrame;
use std::{collections::VecDeque, sync::mpsc::Receiver};

/// The frame being played leaves 40 to 80 ms in reserve for the next call ticks.
const START: usize = 3;
const MAX_START: usize = 5;
const CAPACITY: usize = 8;
const CALM: usize = 500;

pub(crate) struct Playout {
    pending: VecDeque<PlaybackFrame>,
    started: bool,
    target: usize,
    empty: usize,
    waited: usize,
    calm: usize,
    deep: usize,
    offset: usize,
}
impl Default for Playout {
    fn default() -> Self {
        Self {
            pending: VecDeque::with_capacity(CAPACITY),
            started: false,
            target: START,
            empty: 0,
            waited: 0,
            calm: 0,
            deep: 0,
            offset: 0,
        }
    }
}
impl Playout {
    fn reset(&mut self) {
        self.pending.clear();
        self.started = false;
        self.target = START;
        self.empty = 0;
        self.waited = 0;
        self.calm = 0;
        self.deep = 0;
        self.offset = 0;
    }

    /// Shed one frame of sustained excess over 240 ticks. Reading four extra
    /// samples per tick changes the rate by 0.42% and keeps both channels together.
    fn read(&mut self) -> PlaybackFrame {
        let mut frame = self.pending.pop_front().unwrap();
        if self.offset == 0 && self.deep < CALM {
            return frame;
        }
        let Some(next) = self.pending.front() else {
            frame.samples.copy_within(self.offset.., 0);
            frame.samples[960 - self.offset..].fill([0.0; 2]);
            self.offset = 0;
            self.deep = 0;
            return frame;
        };
        if let Some(stamp) = &mut frame.presentation {
            stamp.at += std::time::Duration::from_secs_f64(self.offset as f64 / 48_000.0);
        }
        // Read ahead of the write position, so the frame can be shortened in place.
        for i in 0..960 {
            let left = self.offset + i + i / 240;
            let fraction = (i % 240) as f32 / 240.0;
            let sample = |n: usize| if n < 960 { frame.samples[n] } else { next.samples[n - 960] };
            let a = sample(left);
            let b = sample(left + 1);
            frame.samples[i] = std::array::from_fn(|side| a[side] + (b[side] - a[side]) * fraction);
        }
        self.offset += 4;
        if self.offset == 960 {
            self.pending.pop_front();
            self.offset = 0;
            self.deep = 0;
        }
        frame
    }

    pub fn next(
        &mut self,
        source: &Receiver<PlaybackFrame>,
        volume: u16,
        enabled: bool,
        stalled: bool,
    ) -> Option<PlaybackFrame> {
        for _ in 0..CAPACITY {
            let Ok(frame) = source.try_recv() else { break };
            if self.pending.len() == CAPACITY {
                self.pending.pop_front();
                self.offset = 0;
                self.deep = 0;
            }
            self.pending.push_back(frame);
        }
        if !enabled || stalled || volume == 0 {
            self.reset();
            return None;
        }
        let before = self.pending.len();
        self.pending.retain(|frame| {
            frame.presentation.as_ref().is_none_or(crate::Presentation::is_current)
        });
        if self.pending.len() != before {
            self.started = false;
            self.offset = 0;
            self.deep = 0;
            self.waited = 0;
            self.empty = 0;
        }
        if self.pending.is_empty() {
            if self.started || self.empty != 0 {
                self.empty = (self.empty + 1).min(MAX_START);
            }
            self.started = false;
            self.calm = 0;
            self.deep = 0;
            return None;
        }
        // A quick return indicates a scheduling gap. A sender that stopped
        // during silence should not increase the delay of every later sound.
        if self.empty != 0 {
            self.target = if self.empty < MAX_START {
                (self.target + self.empty).min(MAX_START)
            } else {
                START
            };
            self.empty = 0;
        }
        if !self.started && self.pending.len() < self.target && self.waited + 1 < self.target {
            self.waited += 1;
            return None;
        }
        self.waited = 0;
        self.started = true;
        self.calm += 1;
        if self.calm >= CALM {
            self.target = self.target.saturating_sub(1).max(START);
            self.calm = 0;
        }
        if self.pending.len() > self.target {
            self.deep += 1;
        } else if self.offset == 0 {
            self.deep = 0;
        }
        let mut frame = self.read();
        let limit = crate::volume_limit();
        let gain = f32::from(volume.min(limit)) / 100.0;
        for sample in frame.samples.as_flattened_mut() {
            *sample = if sample.is_finite() {
                let value = *sample * gain;
                if limit == 200 { value.clamp(-1.0, 1.0) } else { value }
            } else {
                0.0
            };
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_gap_grows_the_reserve_and_steady_playback_sheds_the_extra_frame() {
        let (send, receive) = std::sync::mpsc::sync_channel(8);
        let mut playout = Playout::default();
        let mut tick = |count| {
            for _ in 0..count {
                send.send([0.25; 960].into()).unwrap();
            }
            playout.next(&receive, 100, true, false).map(|frame| frame.samples[959])
        };
        assert!(tick(3).is_some());
        assert!(tick(0).is_some());
        assert!(tick(0).is_some());
        assert!(tick(0).is_none());
        assert!(tick(3).is_none());
        assert!(tick(1).is_some());
        for count in [0, 0, 0, 4] {
            assert_eq!(tick(count), Some([0.25; 2]));
        }
        for _ in 0..1300 {
            assert_eq!(tick(1), Some([0.25; 2]));
        }
        assert_eq!(playout.target, START);
        assert_eq!(playout.pending.len(), START - 1);
        assert_eq!(playout.offset, 0);
    }

    #[test]
    fn a_single_short_sound_cannot_wait_for_the_next_sound() {
        let (send, receive) = std::sync::mpsc::sync_channel(8);
        let mut playout = Playout::default();
        send.send([0.25; 960].into()).unwrap();
        for _ in 0..2 {
            assert!(playout.next(&receive, 100, true, false).is_none());
        }
        assert_eq!(playout.next(&receive, 100, true, false).unwrap().samples[0], [0.25; 2]);
    }

    #[test]
    fn retired_stream_frames_do_not_delay_or_mix_with_the_replacement() {
        let clock = std::sync::Arc::new(crate::presentation::Clock::default());
        let (send, receive) = std::sync::mpsc::sync_channel(8);
        let mut playout = Playout::default();
        for _ in 0..3 {
            send.send(PlaybackFrame {
                samples: crate::both(&[0.8; 960]),
                presentation: Some(clock.stamp(std::time::Instant::now())),
            })
            .unwrap();
        }
        assert_eq!(
            playout.next(&receive, 100, true, false).unwrap().samples[0],
            [0.8; 2]
        );
        clock.reset();
        assert!(playout.next(&receive, 100, true, false).is_none());
        for _ in 0..3 {
            send.send([0.2; 960].into()).unwrap();
        }
        assert_eq!(
            playout.next(&receive, 100, true, false).unwrap().samples[0],
            [0.2; 2]
        );
    }
    #[test]
    fn scheduler_bursts_preserve_sample_order_and_a_continuous_output_cadence() {
        let (send, receive) = std::sync::mpsc::sync_channel(8);
        let mut playout = Playout::default();
        let mut expected = 0;
        for tick in 0..100u32 {
            let first = if tick % 10 == 7 { tick - 2 } else { tick };
            if !(5..7).contains(&(tick % 10)) {
                for n in first..=tick {
                    send.send(([n as f32 / 100.0; 960]).into()).unwrap();
                }
            }
            let frame = playout.next(&receive, 100, true, false);
            if let Some(frame) = frame {
                assert_eq!((frame.samples[0][0] * 100.0).round() as u32, expected);
                expected += 1;
            } else {
                assert!(tick < 2, "a sub-stall scheduling burst interrupted PCM");
            }
        }
        assert!(playout.next(&receive, 0, false, false).is_none());
        assert!(playout.pending.is_empty());
        send.send([0.2; 960].into()).unwrap();
        assert!(playout.next(&receive, 100, true, true).is_none());
        assert!(playout.pending.is_empty());
    }
}
