// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/video_playout.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: H.264 only; its statistics are read by the tests only, apart from a
// discarded-picture count for the application's stream statistics.
//! Bounded decode scheduling. RTP clock ownership lives only in stream_sync.
use crate::{
    Presentation,
    presentation::{DECODE_LEAD, MAX_AHEAD, MAX_LATE},
    video_receive::Encoded,
};
use std::{collections::VecDeque, time::Instant};
/// More than the fastest stream (360 fps) has waiting with its pictures `MAX_AHEAD` of their
/// time and the speakers up to a second behind; `MAX_BYTES` bounds the memory.
const MAX_FRAMES: usize = 640;
const MAX_BYTES: usize = 8 * 1024 * 1024;
pub(crate) struct Timed {
    pub frame: Encoded,
    pub source: u32,
}
struct Pending {
    frame: Encoded,
    source: u32,
    deadline: Instant,
    presentation: Option<Presentation>,
}
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Stats {
    pub late: u64,
    pub resets: u64,
    pub dropped: u64,
    pub depth: u64,
    pub rewinds: u64,
    pub source_changes: u64,
    pub expired: u64,
    pub pressure: u64,
    pub ahead: u64,
}
#[derive(Default)]
pub(crate) struct Playout {
    queue: VecDeque<Pending>,
    bytes: usize,
    stats: Stats,
    lead: std::time::Duration,
    /// Pictures discarded since `take_discarded` (the application's statistics).
    discarded: u64,
    late_decoded: u64,
}
impl Playout {
    pub fn take_discarded(&mut self) -> u64 {
        std::mem::take(&mut self.discarded)
    }
    /// Pictures decoded more than `MAX_LATE` behind their time since the last call.
    pub fn take_late(&mut self) -> u64 {
        std::mem::take(&mut self.late_decoded)
    }
    /// A codec change retires only the affected viewer's pending pictures.
    #[cfg(test)]
    pub fn remove(&mut self, user: u64) {
        if self
            .queue
            .front()
            .is_some_and(|pending| pending.frame.user == user)
        {
            self.clear();
        }
    }
    pub fn set_decode_lead(&mut self, lead: std::time::Duration) {
        self.lead = lead.clamp(
            std::time::Duration::from_millis(8),
            std::time::Duration::from_millis(100),
        );
    }
    #[cfg(test)]
    pub fn push_at(
        &mut self,
        timed: Timed,
        now: Instant,
        deadline: Option<Instant>,
    ) -> Result<(), u64> {
        self.insert(timed, now, deadline.unwrap_or(now), None)
    }
    pub fn push_presented(
        &mut self,
        timed: Timed,
        now: Instant,
        presentation: Presentation,
    ) -> Result<(), u64> {
        self.insert(timed, now, presentation.at, Some(presentation))
    }
    fn insert(
        &mut self,
        timed: Timed,
        now: Instant,
        deadline: Instant,
        presentation: Option<Presentation>,
    ) -> Result<(), u64> {
        let user = timed.frame.user;
        let rewind = self
            .queue
            .back()
            .is_some_and(|pending| deadline < pending.deadline);
        let source_change = self
            .queue
            .back()
            .is_some_and(|pending| pending.frame.user != user || pending.source != timed.source);
        let ahead = deadline > now + MAX_AHEAD;
        let expired = now.saturating_duration_since(deadline) > MAX_LATE;
        self.stats.rewinds += u64::from(rewind);
        self.stats.expired += u64::from(expired);
        // A late picture, or one timed a little before the last (the A/V clock moved), is
        // still decoded, in arrival order: the pictures after it predict from it, so
        // throwing it away (as RustCord did until 0.4.50) froze video until the next
        // keyframe. The queue is first in, first out, so it plays right after the last.
        if source_change || ahead {
            self.stats.source_changes += u64::from(source_change);
            self.stats.ahead += u64::from(ahead);
            self.clear();
            if !timed.frame.keyframe {
                return Err(user);
            }
        }
        if self.queue.len() >= MAX_FRAMES || timed.frame.data.capacity() > MAX_BYTES - self.bytes {
            self.stats.pressure += 1;
            self.clear();
            return Err(user);
        }
        self.stats.late += u64::from(deadline < now);
        self.bytes += timed.frame.data.capacity();
        self.queue.push_back(Pending {
            frame: timed.frame,
            source: timed.source,
            deadline,
            presentation,
        });
        self.stats.depth = self.stats.depth.max(self.queue.len() as u64);
        Ok(())
    }
    pub fn deadline(&self) -> Option<Instant> {
        let lead = if self.lead.is_zero() {
            DECODE_LEAD
        } else {
            self.lead
        };
        self.queue.front().map(|pending| {
            pending
                .presentation
                .as_ref()
                .map_or(pending.deadline, |stamp| {
                    stamp.decode_deadline(Instant::now(), lead)
                })
        })
    }
    pub fn pop_timed(
        &mut self,
        now: Instant,
    ) -> Result<Option<(Encoded, Option<Presentation>)>, u64> {
        let Some(due) = self.deadline() else {
            return Ok(None);
        };
        if now < due {
            return Ok(None);
        }
        let pending = self.queue.front().expect("deadline has a picture");
        let target = pending
            .presentation
            .as_ref()
            .map_or(pending.deadline, |stamp| stamp.deadline(now));
        // Late is decoded all the same (the decoder skips showing pictures it is catching
        // up through): later pictures predict from this one.
        let late = u64::from(now.saturating_duration_since(target) > MAX_LATE);
        self.stats.expired += late;
        self.late_decoded += late;
        let pending = self.queue.pop_front().expect("front is ready");
        self.bytes -= pending.frame.data.capacity();
        Ok(Some((pending.frame, pending.presentation)))
    }
    #[cfg(test)]
    pub fn pop(&mut self, now: Instant) -> Result<Option<Encoded>, u64> {
        self.pop_timed(now)
            .map(|frame| frame.map(|(frame, _)| frame))
    }
    pub fn clear(&mut self) -> bool {
        let discarded = !self.queue.is_empty();
        self.stats.resets += u64::from(discarded);
        self.stats.dropped += self.queue.len() as u64;
        self.discarded += self.queue.len() as u64;
        self.queue.clear();
        self.bytes = 0;
        discarded
    }
    #[cfg(test)]
    pub fn take_stats(&mut self) -> Stats {
        std::mem::take(&mut self.stats)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    fn frame(_timestamp: u32) -> Timed {
        Timed {
            frame: Encoded {
                user: 7,
                codec: crate::video_codec::Codec::H264,
                data: vec![1],
                keyframe: true,
                rotation: 0,
            },
            source: 70,
        }
    }
    #[test]
    fn decode_starts_before_presentation_without_reordering_reference_pictures() {
        let start = Instant::now();
        let clock = std::sync::Arc::new(crate::presentation::Clock::default());
        let mut queue = Playout::default();
        for n in 0..8 {
            let at = start + Duration::from_millis(100 + n * 16);
            queue
                .push_presented(frame(n as u32 * 1500), start, clock.stamp(at))
                .unwrap();
        }
        for n in 0..8 {
            let due = start + Duration::from_millis(60 + n * 16);
            assert_eq!(queue.deadline(), Some(due));
            assert!(
                queue
                    .pop_timed(due - Duration::from_nanos(1))
                    .unwrap()
                    .is_none()
            );
            let (_, tag) = queue.pop_timed(due).unwrap().unwrap();
            assert_eq!(tag.unwrap().at, due + DECODE_LEAD);
        }
    }
    /// The fastest stream there is, with its pictures timed as far ahead as they may be: the
    /// queue holds them all. Were it too short, it would empty itself again before the
    /// keyframe asked for came up, and nothing would show for as long as that lasted.
    #[test]
    fn the_fastest_stream_fits_as_far_ahead_as_pictures_may_be_timed() {
        let start = Instant::now();
        let clock = std::sync::Arc::new(crate::presentation::Clock::default());
        let fps = *crate::STREAM_FPS.last().unwrap();
        let mut queue = Playout::default();
        let mut shown = 0;
        for n in 0..fps * 2 {
            let now = start + Duration::from_secs(1) * n / fps;
            let mut picture = frame(0);
            picture.frame.keyframe = n == 0;
            assert!(queue.push_presented(picture, now, clock.stamp(now + MAX_AHEAD)).is_ok(), "picture {n} emptied the queue");
            while queue.pop_timed(now).unwrap().is_some() {
                shown += 1;
            }
        }
        assert!(shown > fps, "{shown} pictures shown");
        assert_eq!(queue.take_discarded(), 0);
    }
    #[test]
    fn queued_decode_deadlines_follow_device_playback_feedback() {
        let now = Instant::now();
        let clock = std::sync::Arc::new(crate::presentation::Clock::default());
        let mut queue = Playout::default();
        queue
            .push_presented(frame(0), now, clock.stamp(now + Duration::from_millis(100)))
            .unwrap();
        clock.stamp(now).played(now + Duration::from_millis(73));
        assert_eq!(queue.deadline(), Some(now + Duration::from_millis(133)));
        assert!(
            queue
                .pop_timed(now + Duration::from_millis(132))
                .unwrap()
                .is_none()
        );
        assert!(
            queue
                .pop_timed(now + Duration::from_millis(133))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn pressure_and_discontinuities_require_reference_chain_recovery() {
        let now = Instant::now();
        for large in [false, true] {
            let mut queue = Playout::default();
            for _ in 0..if large { 8 } else { MAX_FRAMES } {
                let mut frame = frame(0);
                if large {
                    frame.frame.data = vec![0; 1024 * 1024];
                }
                queue.push_at(frame, now, Some(now)).unwrap();
            }
            let mut extra = frame(0);
            if large {
                extra.frame.data = vec![0; 1024 * 1024];
            }
            assert_eq!(queue.push_at(extra, now, Some(now)), Err(7));
            assert!(queue.deadline().is_none());
        }
        let mut queue = Playout::default();
        queue
            .push_at(frame(0), now, Some(now + Duration::from_millis(100)))
            .unwrap();
        // A prediction timed before the last picture still decodes, after it.
        let mut prediction = frame(1500);
        prediction.frame.keyframe = false;
        prediction.frame.data = vec![2];
        assert!(queue.push_at(prediction, now, Some(now + Duration::from_millis(80))).is_ok());
        let late = now + Duration::from_millis(100) + MAX_LATE + Duration::from_millis(1);
        assert_eq!(queue.pop(late).unwrap().unwrap().data, [1]);
        // Late pictures are decoded, not thrown away with the queue.
        assert_eq!(queue.pop(late).unwrap().unwrap().data, [2]);
        assert!(queue.deadline().is_none());
        assert_eq!(queue.take_discarded(), 0);
        // A picture far ahead of its time is a discontinuity: only a keyframe restarts.
        queue.push_at(frame(0), now, Some(now)).unwrap();
        let mut ahead = frame(3000);
        ahead.frame.keyframe = false;
        assert_eq!(queue.push_at(ahead, now, Some(now + MAX_AHEAD + Duration::from_millis(1))), Err(7));
        assert!(queue.deadline().is_none());
        queue.push_at(frame(0), now, Some(now)).unwrap();
        queue.remove(8);
        assert!(
            queue.deadline().is_some(),
            "another source's codec change preserves this queue"
        );
        queue.remove(7);
        assert!(queue.deadline().is_none());
    }
}
