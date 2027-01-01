//! Watching a quest's video in RustCord's own player (`video_player.rs`), by
//! the rules of Discord web's: the seconds told to Discord are the ones that
//! really played, going forward stops at the furthest second watched, and
//! the video waits while the window isn't in front.

use discord::model::Id;

pub struct QuestVideo {
    pub quest: Id,
    pub title: String,
    pub url: String,
    pub size: (u32, u32),
    /// The furthest second watched.
    pub furthest: f64,
    /// The second at which Discord hears of the progress again.
    next: f64,
    /// Its end was told.
    ended: bool,
    /// Stopped because the window isn't in front: it goes on by itself.
    pub waiting: bool,
    /// Not a quest: any clip shown in this window (Discord's "How Boosting
    /// Works" on the Server Boosts page). Nothing is told to Discord.
    pub plain: bool,
}

impl QuestVideo {
    /// The video of `quest`, of which `watched` seconds count already.
    pub fn new(quest: Id, title: String, url: String, size: (u32, u32), watched: f64) -> Self {
        Self { quest, title, url, size, furthest: watched, next: 0.0, ended: false, waiting: false, plain: false }
    }

    /// Any clip, in the same window.
    pub fn clip(title: String, url: String, size: (u32, u32)) -> Self {
        Self { plain: true, ..Self::new(Id(0), title, url, size, 0.0) }
    }

    /// The video plays at second `at`. What Discord is to be told now, if
    /// anything: web tells it at the start and then every six to eight
    /// seconds of video (`spread`: 0 to 1).
    pub fn playing(&mut self, at: f64, spread: f64) -> Option<f64> {
        self.furthest = self.furthest.max(at);
        self.ended = false;
        if at < self.next {
            return None;
        }
        self.next = at + 6.0 + 2.0 * spread;
        Some(at)
    }

    /// The video played to its end: that is told once, as a second past it.
    pub fn finished(&mut self, length: f64) -> Option<f64> {
        self.furthest = self.furthest.max(length);
        if std::mem::replace(&mut self.ended, true) {
            return None;
        }
        self.next = 0.0;
        Some(length + 1.0)
    }

    /// Where a jump to `fraction` of a video of `length` seconds ends up: no
    /// further than it was watched.
    pub fn allowed(&self, fraction: f32, length: f64) -> f32 {
        if self.plain || length <= 0.0 {
            return fraction;
        }
        fraction.min((self.furthest / length) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(watched: f64) -> QuestVideo {
        QuestVideo::new(Id(1), "Quest".into(), "https://cdn.example/v.mp4".into(), (1280, 720), watched)
    }

    #[test]
    fn progress_is_told_as_the_video_plays() {
        let mut v = video(0.0);
        let told: Vec<f64> = (0..200).filter_map(|n| v.playing(n as f64 / 10.0, 0.5)).collect();
        assert_eq!(told, [0.0, 7.0, 14.0]);
        // Going back tells nothing twice.
        assert_eq!(v.playing(3.0, 0.5), None);
        assert!((v.furthest - 19.9).abs() < 1e-9);
        // The end, once; from the start again it begins anew.
        assert_eq!(v.finished(30.0), Some(31.0));
        assert_eq!(v.finished(30.0), None);
        assert_eq!(v.playing(0.1, 0.0), Some(0.1));
        assert_eq!(v.finished(30.0), Some(31.0));
    }

    #[test]
    fn it_never_jumps_past_what_was_watched() {
        let mut v = video(12.0);
        assert_eq!(v.allowed(0.9, 60.0), 0.2);
        assert_eq!(v.allowed(0.1, 60.0), 0.1);
        v.playing(30.0, 0.0);
        assert_eq!(v.allowed(0.9, 60.0), 0.5);
        assert_eq!(QuestVideo::clip("Clip".into(), "x".into(), (16, 9)).allowed(0.9, 60.0), 0.9);
    }
}
