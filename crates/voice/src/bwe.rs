//! How fast a Go Live share is sent: send-side bandwidth estimation as libwebrtc's GoogCC
//! runs it in Discord's client. Its own log of a share shows the pieces and their settings:
//! "BWE Setting start bitrate to: 600 kbps", probe clusters at 2100 and 4200 kbit/s,
//! "Probing successful … [send: … bps] [receive: … bps]", "Using Trendline filter for delay
//! change estimation", "Using aimd rate control with back off factor 0.85", "Received REMB",
//! the stream's `min_bitrate_bps: 500000` and `min_transmit_bitrate_bps: 500000`.
//!
//! Every packet of the share (pictures, resends, padding) carries a transport-wide sequence
//! number (RTP header extension 5), and Discord's server reports when each one arrived
//! (RTCP transport-wide feedback). From that:
//!
//! - Delay: packets are grouped by 5 ms of sending; how much later each group arrives than
//!   it was sent, accumulated and smoothed, has its trend over the last 20 groups compared
//!   with an adaptive threshold (overuse, underuse, normal). The estimate grows 8% a second
//!   (near the link's last known capacity, a packet's worth each round trip), holds, or
//!   drops to 0.85 of the throughput the server confirmed. It never grows past one and a
//!   half times that throughput plus 10 kbit/s, so a calm screen doesn't run it up.
//! - Probes: short clusters sent at a higher rate (3.5 and 7 times the start, then twice
//!   what a successful probe measured, up to the share's cap; and every five seconds while
//!   the encoder uses under 80% of what it has) show what the path carries, and the
//!   estimate jumps there. Like Discord's (its clusters grow by about 1160 bytes a packet),
//!   each probe packet resends the latest video packet on the retransmission SSRC, with
//!   padding-only packets when none was sent in the last second.
//! - Loss: the server's receiver reports. Under 2% lost the loss limit grows 8% a second,
//!   from 2% to 10% it holds, above 10% it drops by half the share lost.
//!
//! The share is sent at the least of those and Discord's server's REMB (the most the server
//! takes for the share, as libwebrtc's receiver limit), between 500 kbit/s and its cap (a
//! camera in a call: from 150 kbit/s, without padding to a minimum). While the encoder
//! sends under 500 kbit/s, padding makes up the rest, so the server keeps reporting.
//! A server that sends no arrival feedback leaves the loss limit alone, growing half again
//! each second until loss is seen, as before transport feedback was used.
use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::Instant;

/// Where a share's estimate starts (Discord's "BWE Setting start bitrate to: 600 kbps").
pub(crate) const START_BITRATE: u32 = 600_000;
/// A share's `min_bitrate_bps`: the estimate never sends the encoder lower.
pub(crate) const MIN_BITRATE: u32 = 500_000;
/// A share's `min_transmit_bitrate_bps`: padding fills up to this.
const MIN_TRANSMIT: u32 = 500_000;
/// A camera's `min_bitrate_bps` in the same log; a camera has no minimum send rate.
const CAMERA_MIN_BITRATE: u32 = 150_000;
/// A padding packet's padding (the most one byte can count) and its size on the wire.
pub(crate) const PADDING: u8 = 255;
pub(crate) const PADDING_WIRE: usize = crate::video::WIRE_OVERHEAD + PADDING as usize;

/// Sending within this of a group's first packet belongs to the group.
const GROUP: Duration = Duration::from_millis(5);
/// A burst: arriving within this of the group's last packet, faster than it was sent.
const BURST: Duration = Duration::from_millis(5);
/// The longest a burst counts as one group.
const MAX_BURST: Duration = Duration::from_millis(100);
/// Trendline settings (libwebrtc's defaults).
const WINDOW: usize = 20;
const SMOOTHING: f64 = 0.9;
const THRESHOLD_GAIN: f64 = 4.0;
const OVERUSE_MS: f64 = 10.0;
const K_UP: f64 = 0.0087;
const K_DOWN: f64 = 0.039;
/// The AIMD's back-off (Discord's "back off factor 0.85").
const BACKOFF: f64 = 0.85;
/// Round trip assumed for the additive increase (libwebrtc's default before one is measured).
const RTT: Duration = Duration::from_millis(200);
/// The throughput the server confirmed is counted over this much of arrival time.
const ACKED_WINDOW: i64 = 500_000;
/// How long a sent packet waits for its feedback.
const SENT_MEMORY: Duration = Duration::from_secs(2);
/// A probe cluster: at least this long at its rate, and this many packets.
const PROBE_DURATION: Duration = Duration::from_millis(15);
const PROBE_PACKETS: usize = 5;
/// A probe's feedback is used once 80% of its packets and bytes arrived, within a second.
const PROBE_RECEIVED: f64 = 0.8;
const PROBE_MEMORY: Duration = Duration::from_secs(1);
/// A probe that measures more than this share of its rate asks for one twice as high.
const PROBE_FURTHER: f64 = 0.7;
/// While the encoder uses less than this share of the estimate, the path is probed every
/// [`ALR_PROBE_EVERY`].
const ALR_USAGE: f64 = 0.8;
const ALR_PROBE_EVERY: Duration = Duration::from_secs(5);
/// Without arrival feedback this long after the first packet, the loss limit runs alone.
const FEEDBACK_WAIT: Duration = Duration::from_secs(3);
/// Seconds between log lines of where the estimate stands.
const LOG_EVERY: u32 = 10;

/// What a sent packet was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Media,
    Repair,
    /// A packet of probe cluster `id`.
    Probe(u32),
    Padding,
}

/// Header extensions for one outgoing packet (crypto.rs writes them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Extensions {
    pub transport: u16,
    /// abs-send-time: seconds in 6.18 fixed point, 24 bits.
    pub send_time: u32,
}

/// One server report of arrivals (RTCP RTPFB FMT=15), parsed.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Arrivals {
    /// Each packet's transport-wide sequence number and when it arrived (µs on the server's
    /// clock), or `None` for a packet not received.
    pub packets: Vec<(u16, Option<i64>)>,
}

/// Read a transport-wide feedback packet's body (from the base sequence number on: after
/// the 12 bytes of RTCP header, sender and media SSRC). `None` if it is malformed.
pub(crate) fn parse_arrivals(fci: &[u8]) -> Option<Arrivals> {
    if fci.len() < 8 {
        return None;
    }
    let base = u16::from_be_bytes([fci[0], fci[1]]);
    let count = usize::from(u16::from_be_bytes([fci[2], fci[3]]));
    let reference = i64::from(u32::from_be_bytes([0, fci[4], fci[5], fci[6]]));
    let mut symbols = Vec::with_capacity(count);
    let mut at = 8;
    while symbols.len() < count {
        let chunk = u16::from_be_bytes(fci.get(at..at + 2)?.try_into().ok()?);
        at += 2;
        if chunk & 0x8000 == 0 {
            let symbol = ((chunk >> 13) & 3) as u8;
            let run = usize::from(chunk & 0x1fff);
            symbols.extend(std::iter::repeat_n(symbol, run.min(count - symbols.len())));
        } else if chunk & 0x4000 == 0 {
            for i in (0..14).rev() {
                if symbols.len() < count {
                    symbols.push(((chunk >> i) & 1) as u8);
                }
            }
        } else {
            for i in (0..7).rev() {
                if symbols.len() < count {
                    symbols.push(((chunk >> (i * 2)) & 3) as u8);
                }
            }
        }
    }
    let mut time = reference * 64_000;
    let mut packets = Vec::with_capacity(count);
    for (i, symbol) in symbols.into_iter().enumerate() {
        let sequence = base.wrapping_add(i as u16);
        let delta = match symbol {
            0 => {
                packets.push((sequence, None));
                continue;
            }
            1 => {
                let d = i64::from(*fci.get(at)?);
                at += 1;
                d
            }
            2 => {
                let d = i64::from(i16::from_be_bytes(fci.get(at..at + 2)?.try_into().ok()?));
                at += 2;
                d
            }
            _ => return None,
        };
        time += delta * 250;
        packets.push((sequence, Some(time)));
    }
    Some(Arrivals { packets })
}

struct SentPacket {
    at: Instant,
    bytes: usize,
    kind: Kind,
    arrived: bool,
}

/// One group of packets sent within [`GROUP`] (or arriving in a burst).
#[derive(Clone, Copy)]
struct Group {
    first_send: Instant,
    last_send: Instant,
    first_arrival: i64,
    last_arrival: i64,
}

/// Groups packets and gives the send and arrival time between each group and the one before.
#[derive(Default)]
struct InterArrival {
    current: Option<Group>,
    previous: Option<Group>,
}
impl InterArrival {
    /// The (send, arrival) deltas in ms and the arrival time of a group just completed.
    fn add(&mut self, send: Instant, arrival: i64) -> Option<(f64, f64, i64)> {
        let Some(mut current) = self.current else {
            self.current = Some(Group { first_send: send, last_send: send, first_arrival: arrival, last_arrival: arrival });
            return None;
        };
        let in_group = send.saturating_duration_since(current.first_send) <= GROUP;
        let burst = {
            let arrival_delta = arrival - current.last_arrival;
            let send_delta = send.saturating_duration_since(current.last_send).as_micros() as i64;
            send_delta == 0
                || (arrival_delta - send_delta < 0
                    && arrival_delta <= BURST.as_micros() as i64
                    && arrival - current.first_arrival < MAX_BURST.as_micros() as i64)
        };
        if send >= current.first_send && (in_group || burst) {
            current.last_send = current.last_send.max(send);
            current.last_arrival = current.last_arrival.max(arrival);
            self.current = Some(current);
            return None;
        }
        let deltas = self.previous.and_then(|previous| {
            let send_ms = current.last_send.saturating_duration_since(previous.last_send).as_secs_f64() * 1000.0;
            let arrival_ms = (current.last_arrival - previous.last_arrival) as f64 / 1000.0;
            (arrival_ms >= 0.0).then_some((send_ms, arrival_ms, current.last_arrival))
        });
        self.previous = Some(current);
        self.current = Some(Group { first_send: send, last_send: send, first_arrival: arrival, last_arrival: arrival });
        deltas
    }
}

/// What the delay says about the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Usage {
    Normal,
    Overusing,
    Underusing,
}

/// libwebrtc's TrendlineEstimator with its overuse detector.
struct Trendline {
    accumulated: f64,
    smoothed: f64,
    first_arrival: Option<f64>,
    history: VecDeque<(f64, f64)>,
    deltas: u32,
    trend: f64,
    threshold: f64,
    threshold_at: Option<f64>,
    over_ms: Option<f64>,
    overuses: u32,
    usage: Usage,
}
impl Default for Trendline {
    fn default() -> Self {
        Self {
            accumulated: 0.0,
            smoothed: 0.0,
            first_arrival: None,
            history: VecDeque::with_capacity(WINDOW + 1),
            deltas: 0,
            trend: 0.0,
            threshold: 12.5,
            threshold_at: None,
            over_ms: None,
            overuses: 0,
            usage: Usage::Normal,
        }
    }
}
impl Trendline {
    fn update(&mut self, send_ms: f64, arrival_ms: f64, arrival_us: i64) {
        let now_ms = arrival_us as f64 / 1000.0;
        self.deltas = (self.deltas + 1).min(1000);
        self.accumulated += arrival_ms - send_ms;
        self.smoothed = SMOOTHING * self.smoothed + (1.0 - SMOOTHING) * self.accumulated;
        let first = *self.first_arrival.get_or_insert(now_ms);
        self.history.push_back((now_ms - first, self.smoothed));
        if self.history.len() > WINDOW {
            self.history.pop_front();
        }
        let mut trend = self.trend;
        if self.history.len() == WINDOW
            && let Some(slope) = slope(&self.history)
        {
            trend = slope;
        }
        self.detect(trend, send_ms, now_ms);
    }

    fn detect(&mut self, trend: f64, send_ms: f64, now_ms: f64) {
        if self.deltas < 2 {
            self.usage = Usage::Normal;
            return;
        }
        let modified = f64::from(self.deltas.min(60)) * trend * THRESHOLD_GAIN;
        if modified > self.threshold {
            let over = match self.over_ms {
                None => send_ms / 2.0,
                Some(over) => over + send_ms,
            };
            self.over_ms = Some(over);
            self.overuses += 1;
            if over > OVERUSE_MS && self.overuses > 1 && trend >= self.trend {
                self.over_ms = Some(0.0);
                self.overuses = 0;
                self.usage = Usage::Overusing;
            }
        } else if modified < -self.threshold {
            self.over_ms = None;
            self.overuses = 0;
            self.usage = Usage::Underusing;
        } else {
            self.over_ms = None;
            self.overuses = 0;
            self.usage = Usage::Normal;
        }
        self.trend = trend;
        // The threshold follows the trend, slowly up and faster down, ignoring spikes.
        let last = *self.threshold_at.get_or_insert(now_ms);
        if modified.abs() <= self.threshold + 15.0 {
            let k = if modified.abs() < self.threshold { K_DOWN } else { K_UP };
            let dt = (now_ms - last).clamp(0.0, 100.0);
            self.threshold = (self.threshold + k * (modified.abs() - self.threshold) * dt).clamp(6.0, 600.0);
        }
        self.threshold_at = Some(now_ms);
    }
}

/// The least-squares slope of `points`.
fn slope(points: &VecDeque<(f64, f64)>) -> Option<f64> {
    let n = points.len() as f64;
    let (x_mean, y_mean) = points.iter().fold((0.0, 0.0), |(x, y), p| (x + p.0 / n, y + p.1 / n));
    let (mut numerator, mut denominator) = (0.0, 0.0);
    for (x, y) in points {
        numerator += (x - x_mean) * (y - y_mean);
        denominator += (x - x_mean) * (x - x_mean);
    }
    (denominator != 0.0).then(|| numerator / denominator)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Hold,
    Increase,
    Decrease,
}

/// libwebrtc's AimdRateControl with its link capacity estimate.
struct Aimd {
    estimate: f64,
    change: Change,
    updated: Option<Instant>,
    /// The link's capacity in bit/s and its variance (normalized), from the throughput at overuse.
    link: Option<(f64, f64)>,
}
impl Aimd {
    fn new(start: u32) -> Self {
        Self { estimate: f64::from(start), change: Change::Hold, updated: None, link: None }
    }

    fn deviation(&self) -> Option<(f64, f64)> {
        self.link.map(|(capacity, variance)| (capacity, (variance * capacity).sqrt()))
    }

    fn update(&mut self, usage: Usage, acked: Option<f64>, now: Instant, floor: f64, maximum: f64) -> f64 {
        match usage {
            Usage::Normal if self.change == Change::Hold => self.change = Change::Increase,
            Usage::Normal => {}
            Usage::Overusing => self.change = Change::Decrease,
            Usage::Underusing => self.change = Change::Hold,
        }
        let dt = self.updated.map_or(Duration::ZERO, |at| now.saturating_duration_since(at)).min(Duration::from_secs(1)).as_secs_f64();
        self.updated = Some(now);
        match self.change {
            Change::Hold => {}
            Change::Increase => {
                if let (Some((capacity, deviation)), Some(acked)) = (self.deviation(), acked)
                    && acked > capacity + 3.0 * deviation
                {
                    self.link = None;
                }
                let increased = if self.link.is_some() {
                    self.estimate + near_capacity_increase(self.estimate) * dt
                } else {
                    self.estimate + (self.estimate * (1.08f64.powf(dt) - 1.0)).max(1000.0 * dt)
                };
                let limit = acked.map_or(f64::INFINITY, |a| 1.5 * a + 10_000.0);
                // (Never lowered by the limit: only not raised past it.)
                if increased <= limit || increased <= self.estimate {
                    self.estimate = increased;
                } else if limit > self.estimate {
                    self.estimate = limit;
                }
            }
            Change::Decrease => {
                let acked = acked.unwrap_or(self.estimate);
                let mut decreased = BACKOFF * acked;
                if decreased > self.estimate
                    && let Some((capacity, _)) = self.link
                {
                    decreased = BACKOFF * capacity;
                }
                if decreased < self.estimate {
                    self.estimate = decreased;
                }
                if let Some((capacity, deviation)) = self.deviation()
                    && acked < capacity - 3.0 * deviation
                {
                    self.link = None;
                }
                self.link = Some(match self.link {
                    None => (acked, 0.4),
                    Some((capacity, variance)) => {
                        let capacity = 0.95 * capacity + 0.05 * acked;
                        let error = capacity - acked;
                        (capacity, (0.95 * variance + 0.05 * error * error / capacity.max(1.0)).clamp(0.4, 2.5))
                    }
                });
                self.change = Change::Hold;
            }
        }
        self.estimate = self.estimate.clamp(floor.min(maximum), maximum);
        self.estimate
    }
}

/// Near the link's capacity, about one packet more each round trip (bit/s a second).
fn near_capacity_increase(estimate: f64) -> f64 {
    let frame = estimate / 8.0 / 30.0;
    let packets = (frame / 1200.0).ceil().max(1.0);
    let packet_bits = frame / packets * 8.0;
    let response = (RTT + Duration::from_millis(100)).as_secs_f64();
    (packet_bits / response).max(4000.0)
}

/// One probe cluster: sent, then measured from the server's arrivals.
struct Cluster {
    id: u32,
    bitrate: u32,
    min_bytes: usize,
    sent_bytes: usize,
    sent_packets: usize,
    started: Option<Instant>,
    created: Instant,
    /// Arrivals: first and last send, the last sent packet's size; first and last arrival,
    /// the first arrival's size; bytes and packets arrived.
    first_send: Option<Instant>,
    last_send: Option<(Instant, usize)>,
    first_arrival: Option<(i64, usize)>,
    last_arrival: Option<i64>,
    bytes: usize,
    packets: usize,
}

/// libwebrtc's loss-based estimate (v1), from the server's receiver reports.
struct Loss {
    target: f64,
    /// The server's last running totals (lost, highest sequence) and the expected and lost
    /// packets since the last tick.
    totals: Option<(u32, u32)>,
    expected: u64,
    lost: u64,
    reported: Option<u8>,
    /// No arrival feedback: growing half again each second until loss is seen.
    alone: bool,
    starting: bool,
}

/// A share's send-side bandwidth estimate.
pub(crate) struct Estimator {
    /// What the encoder is given (bit/s).
    pub target: u32,
    maximum: u32,
    /// The least the encoder is given, and the least sent (padding fills the rest).
    floor: u32,
    min_transmit: u32,
    next_sequence: u64,
    /// The packets sent lately, by transport-wide sequence number from `first_sequence`.
    sent: VecDeque<SentPacket>,
    first_sequence: u64,
    first_sent: Option<Instant>,
    feedback_seen: bool,
    groups: InterArrival,
    trendline: Trendline,
    aimd: Aimd,
    /// The packets the server confirmed lately: (arrival µs, bytes).
    acked: VecDeque<(i64, usize)>,
    acked_bytes: usize,
    delay: f64,
    loss: Loss,
    remb: Option<u32>,
    /// Media (pictures and resends) sent lately: (when, bytes).
    media: VecDeque<(Instant, usize)>,
    media_bytes: usize,
    clusters: Vec<Cluster>,
    next_cluster: u32,
    probing_started: bool,
    probe_further: Option<f64>,
    last_alr_probe: Option<Instant>,
    /// Padding owed (bytes), counted up to `padding_counted`; the next padding is due at `padding_at`.
    padding_credit: f64,
    padding_counted: Instant,
    padding_at: Instant,
    ticked: Instant,
    logged: u32,
    probed: Vec<u32>,
}

impl Estimator {
    /// A Go Live share's.
    pub fn new(maximum: u32, now: Instant) -> Self {
        Self::with(maximum, MIN_BITRATE, MIN_TRANSMIT, now)
    }

    /// A camera's in a call.
    pub fn camera(maximum: u32, now: Instant) -> Self {
        Self::with(maximum, CAMERA_MIN_BITRATE, 0, now)
    }

    fn with(maximum: u32, floor: u32, min_transmit: u32, now: Instant) -> Self {
        let start = START_BITRATE.clamp(floor.min(maximum), maximum);
        Self {
            target: start,
            maximum,
            floor,
            min_transmit,
            next_sequence: 1,
            sent: VecDeque::new(),
            first_sequence: 1,
            first_sent: None,
            feedback_seen: false,
            groups: InterArrival::default(),
            trendline: Trendline::default(),
            aimd: Aimd::new(start),
            acked: VecDeque::new(),
            acked_bytes: 0,
            delay: f64::from(start),
            loss: Loss { target: f64::from(start), totals: None, expected: 0, lost: 0, reported: None, alone: false, starting: true },
            remb: None,
            media: VecDeque::new(),
            media_bytes: 0,
            clusters: Vec::new(),
            next_cluster: 1,
            probing_started: false,
            probe_further: None,
            last_alr_probe: None,
            padding_credit: 0.0,
            padding_counted: now,
            padding_at: now,
            ticked: now,
            logged: 0,
            probed: Vec::new(),
        }
    }

    /// Another quality: the cap changes, what the path carries doesn't.
    pub fn set_maximum(&mut self, maximum: u32) {
        self.maximum = maximum;
        self.recompute();
    }

    /// A packet of `bytes` on the wire is about to go out: its header extensions.
    pub fn send(&mut self, now: Instant, bytes: usize, kind: Kind) -> Extensions {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.first_sent.get_or_insert(now);
        if self.sent.is_empty() {
            self.first_sequence = sequence;
        }
        self.sent.push_back(SentPacket { at: now, bytes, kind, arrived: false });
        while self.sent.front().is_some_and(|p| now.saturating_duration_since(p.at) > SENT_MEMORY) {
            self.sent.pop_front();
            self.first_sequence += 1;
        }
        match kind {
            Kind::Media | Kind::Repair => {
                self.media.push_back((now, bytes));
                self.media_bytes += bytes;
            }
            Kind::Probe(id) => {
                if let Some(c) = self.clusters.iter_mut().find(|c| c.id == id) {
                    c.sent_bytes += bytes;
                    c.sent_packets += 1;
                }
            }
            Kind::Padding => self.padding_credit -= bytes as f64,
        }
        Extensions { transport: sequence as u16, send_time: abs_send_time(now) }
    }

    /// The bit/s of pictures and resends over the last half second.
    fn media_rate(&mut self, now: Instant) -> f64 {
        while self.media.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > Duration::from_millis(500)) {
            self.media_bytes -= self.media.pop_front().unwrap().1;
        }
        self.media_bytes as f64 * 8.0 / 0.5
    }

    /// The server's arrival feedback.
    pub fn arrivals(&mut self, report: &Arrivals, now: Instant) {
        let newest = self.next_sequence - 1;
        let mut arrived = Vec::new();
        for &(sequence, arrival) in &report.packets {
            // The sent sequence number nearest the newest that ends in these 16 bits.
            let behind = u64::from((newest as u16).wrapping_sub(sequence));
            let Some(full) = newest.checked_sub(behind) else { continue };
            let (Some(arrival), Some(index)) = (arrival, full.checked_sub(self.first_sequence)) else { continue };
            let Some(packet) = self.sent.get_mut(index as usize) else { continue };
            if packet.arrived {
                continue;
            }
            packet.arrived = true;
            arrived.push((packet.at, packet.bytes, packet.kind, arrival));
        }
        if arrived.is_empty() {
            return;
        }
        self.feedback_seen = true;
        self.loss.alone = false;
        arrived.sort_by_key(|p| p.0);
        for &(at, bytes, kind, arrival) in &arrived {
            self.acked.push_back((arrival, bytes));
            self.acked_bytes += bytes;
            if let Kind::Probe(id) = kind
                && let Some(c) = self.clusters.iter_mut().find(|c| c.id == id)
            {
                c.first_send = Some(c.first_send.map_or(at, |f| f.min(at)));
                if c.last_send.is_none_or(|(l, _)| at >= l) {
                    c.last_send = Some((at, bytes));
                }
                if c.first_arrival.is_none_or(|(f, _)| arrival < f) {
                    c.first_arrival = Some((arrival, bytes));
                }
                c.last_arrival = Some(c.last_arrival.map_or(arrival, |l| l.max(arrival)));
                c.bytes += bytes;
                c.packets += 1;
            }
            if let Some((send_ms, arrival_ms, at)) = self.groups.add(at, arrival) {
                self.trendline.update(send_ms, arrival_ms, at);
            }
        }
        let latest = self.acked.back().map_or(0, |a| a.0);
        while self.acked.front().is_some_and(|(at, _)| latest - at > ACKED_WINDOW) {
            self.acked_bytes -= self.acked.pop_front().unwrap().1;
        }
        let span = latest - self.acked.front().map_or(latest, |a| a.0);
        let acked = (span >= 150_000).then(|| self.acked_bytes as f64 * 8.0 / (ACKED_WINDOW as f64 / 1e6));
        self.delay = self.aimd.update(self.trendline.usage, acked, now, f64::from(self.floor), f64::from(self.maximum));
        if let Some(probe) = self.probe_result(now) {
            self.probed.push(probe as u32);
            if probe > self.delay {
                self.delay = probe.min(f64::from(self.maximum));
                self.aimd.estimate = self.delay;
                self.loss.target = self.loss.target.max(self.delay);
            }
            if self.probe_further.is_some_and(|f| probe > f) && probe < f64::from(self.maximum) {
                self.probe(&[probe * 2.0], now);
            }
        }
        self.recompute();
    }

    /// A probe cluster's measurement, once enough of it arrived (libwebrtc's ProbeBitrateEstimator).
    fn probe_result(&mut self, now: Instant) -> Option<f64> {
        self.clusters.retain(|c| now.saturating_duration_since(c.created) < PROBE_MEMORY || c.started.is_none());
        let mut result = None;
        self.clusters.retain(|c| {
            if c.started.is_none() || (c.packets as f64) < PROBE_PACKETS as f64 * PROBE_RECEIVED || (c.bytes as f64) < c.min_bytes as f64 * PROBE_RECEIVED {
                return true;
            }
            let (Some(first_send), Some((last_send, last_bytes)), Some((first_arrival, first_bytes)), Some(last_arrival)) =
                (c.first_send, c.last_send, c.first_arrival, c.last_arrival)
            else {
                return true;
            };
            let send = last_send.saturating_duration_since(first_send).as_secs_f64();
            let receive = (last_arrival - first_arrival) as f64 / 1e6;
            if send <= 0.0 || receive <= 0.0 || send > 1.0 || receive > 1.0 {
                return false;
            }
            let send_rate = (c.bytes - last_bytes) as f64 * 8.0 / send;
            let receive_rate = (c.bytes - first_bytes) as f64 * 8.0 / receive;
            if receive_rate > 2.0 * send_rate {
                return false;
            }
            let mut rate = send_rate.min(receive_rate);
            if receive_rate < 0.9 * send_rate {
                rate = 0.95 * receive_rate;
            }
            log::debug!("bwe: probe {} at {} kbit/s measured {:.0} kbit/s (sent {:.0}, received {:.0})", c.id, c.bitrate / 1000, rate / 1000.0, send_rate / 1000.0, receive_rate / 1000.0);
            result = Some(result.map_or(rate, |r: f64| r.max(rate)));
            false
        });
        result
    }

    /// Queue probe clusters at these bit/s (capped at the share's cap).
    fn probe(&mut self, bitrates: &[f64], now: Instant) {
        let mut last = 0.0;
        for &bitrate in bitrates {
            let bitrate = bitrate.min(f64::from(self.maximum)) as u32;
            if bitrate <= self.target {
                continue;
            }
            let id = self.next_cluster;
            self.next_cluster += 1;
            let min_bytes = (f64::from(bitrate) / 8.0 * PROBE_DURATION.as_secs_f64()) as usize;
            self.clusters.push(Cluster {
                id,
                bitrate,
                min_bytes,
                sent_bytes: 0,
                sent_packets: 0,
                started: None,
                created: now,
                first_send: None,
                last_send: None,
                first_arrival: None,
                last_arrival: None,
                bytes: 0,
                packets: 0,
            });
            last = f64::from(bitrate);
        }
        if last > 0.0 {
            self.probe_further = Some(PROBE_FURTHER * last);
        }
    }

    /// The server's receiver report for the share: fraction lost (/256) and running totals.
    pub fn receiver_report(&mut self, fraction: Option<u8>, totals: Option<(u32, u32)>) {
        if let Some(f) = fraction {
            self.loss.reported = Some(self.loss.reported.map_or(f, |old| old.max(f)));
        }
        if let Some((lost, highest)) = totals {
            if let Some((before_lost, before_highest)) = self.loss.totals {
                let expected = highest.wrapping_sub(before_highest);
                if expected < 1 << 20 {
                    self.loss.expected += u64::from(expected);
                    self.loss.lost += u64::from(lost.saturating_sub(before_lost).min(expected));
                }
            }
            self.loss.totals = Some((lost, highest));
        }
    }

    /// Discord's server's REMB for the share: the most it is sent.
    pub fn remb(&mut self, bitrate: u32) {
        self.remb = Some(bitrate);
        self.recompute();
    }

    fn recompute(&mut self) {
        let target = self.loss.target.min(self.delay).min(self.remb.map_or(f64::INFINITY, f64::from));
        let floor = self.floor.min(self.maximum);
        self.target = (target.round() as u32).clamp(floor, self.maximum);
    }

    /// Once a second: the loss limit moves, probes start (the first tick sending) or come
    /// every [`ALR_PROBE_EVERY`] while the encoder leaves the estimate unused, and the
    /// estimate is logged now and then. Returns the target when it changed.
    pub fn tick(&mut self, now: Instant) -> Option<u32> {
        let before = self.target;
        if !self.probing_started && self.first_sent.is_some() {
            self.probing_started = true;
            let start = f64::from(START_BITRATE);
            self.probe(&[3.5 * start, 7.0 * start], now);
        }
        let media = self.media_rate(now);
        if self.first_sent.is_some_and(|at| now.saturating_duration_since(at) >= FEEDBACK_WAIT) && !self.feedback_seen && !self.loss.alone {
            log::info!("bwe: Discord's server sends no arrival feedback; the share follows loss alone");
            self.loss.alone = true;
            self.delay = f64::from(self.maximum);
        }
        let elapsed = now.saturating_duration_since(self.ticked);
        if elapsed < Duration::from_secs(1) {
            self.recompute();
            return (self.target != before).then_some(self.target);
        }
        self.ticked = now;
        let reported = self.loss.reported.take().map(|l| f64::from(l) / 256.0);
        let loss = if self.loss.expected >= 50 { Some(self.loss.lost as f64 / self.loss.expected as f64) } else { reported };
        self.loss.expected = 0;
        self.loss.lost = 0;
        let rate = self.loss.target;
        self.loss.target = match loss {
            Some(l) if l > 0.10 => {
                self.loss.starting = false;
                rate * (1.0 - 0.5 * l.min(1.0))
            }
            Some(l) if l >= 0.02 => {
                self.loss.starting = false;
                rate
            }
            Some(_) | None => {
                if self.loss.alone {
                    let grown = if self.loss.starting { rate * 1.5 } else { rate * 1.08 + 1000.0 };
                    grown.min((1.5 * media + 10_000.0).max(rate))
                } else {
                    rate * 1.08 + 1000.0
                }
            }
        };
        // (libwebrtc keeps the loss limit within the delay estimate.)
        let floor = f64::from(self.floor.min(self.maximum));
        self.loss.target = self.loss.target.clamp(floor, self.delay.max(floor));
        if self.loss.target >= f64::from(self.maximum) {
            self.loss.starting = false;
        }
        // Probe while the encoder uses little of what it has.
        if self.feedback_seen
            && media < ALR_USAGE * f64::from(self.target)
            && self.target < self.maximum
            && self.last_alr_probe.is_none_or(|at| now.saturating_duration_since(at) >= ALR_PROBE_EVERY)
        {
            self.last_alr_probe = Some(now);
            let at = 2.0 * f64::from(self.target);
            self.probe(&[at], now);
        }
        self.recompute();
        self.logged += 1;
        if self.logged >= LOG_EVERY {
            self.logged = 0;
            log::info!(
                "bwe: target {} kbit/s (delay {:.0}, loss {:.0}, REMB {}), media {:.0} kbit/s, {:.1}% lost, delay trend {:?}, probes {:?} kbit/s",
                self.target / 1000,
                self.delay / 1000.0,
                self.loss.target / 1000.0,
                self.remb.map_or("none".to_string(), |r| (r / 1000).to_string()),
                media / 1000.0,
                loss.unwrap_or(0.0) * 100.0,
                self.trendline.usage,
                self.probed.iter().map(|p| p / 1000).collect::<Vec<_>>(),
            );
            self.probed.clear();
        }
        (self.target != before).then_some(self.target)
    }

    /// When padding is next due: a probe cluster being sent, or the encoder sending under
    /// the minimum send rate once sending started.
    pub fn padding_at(&mut self, now: Instant) -> Option<Instant> {
        if let Some(c) = self.clusters.iter().find(|c| c.started.is_some() && !Self::cluster_sent(c)).or_else(|| self.clusters.iter().find(|c| c.started.is_none())) {
            let Some(started) = c.started else { return Some(now) };
            let due = Duration::from_secs_f64((c.sent_bytes + PADDING_WIRE) as f64 * 8.0 / f64::from(c.bitrate));
            return Some((started + due).max(now));
        }
        (self.first_sent.is_some() && self.media_rate(now) < f64::from(self.min_transmit)).then(|| self.padding_at.max(now))
    }

    fn cluster_sent(c: &Cluster) -> bool {
        c.sent_bytes >= c.min_bytes && c.sent_packets >= PROBE_PACKETS
    }

    /// The bytes of padding to send now (whole packets, the last one may go over; none
    /// while it's 0), and of which probe cluster. Each packet sent goes through [`Self::send`].
    pub fn padding_due(&mut self, now: Instant) -> (usize, Kind) {
        if let Some(c) = self.clusters.iter_mut().find(|c| c.started.is_some() && !Self::cluster_sent(c)) {
            let started = c.started.unwrap_or(now);
            let owed = now.saturating_duration_since(started).as_secs_f64() * f64::from(c.bitrate) / 8.0 - c.sent_bytes as f64;
            let bytes = owed.clamp(1.0, 64.0 * PADDING_WIRE as f64) as usize;
            return (bytes, Kind::Probe(c.id));
        }
        if let Some(c) = self.clusters.iter_mut().find(|c| c.started.is_none()) {
            c.started = Some(now);
            return (1, Kind::Probe(c.id));
        }
        let media = self.media_rate(now);
        let gap = (f64::from(self.min_transmit) - media).max(0.0);
        let elapsed = now.saturating_duration_since(self.padding_counted).min(Duration::from_millis(100)).as_secs_f64();
        self.padding_counted = now;
        self.padding_credit = (self.padding_credit + elapsed * gap / 8.0).min(4.0 * PADDING_WIRE as f64);
        self.padding_at = now + Duration::from_millis(10);
        // (What's sent comes off the credit in `send`; a resent packet larger than the
        // credit leaves it below zero for a while.)
        let bytes = if self.padding_credit >= PADDING_WIRE as f64 { self.padding_credit as usize } else { 0 };
        (bytes, Kind::Padding)
    }
}

/// abs-send-time: seconds in 6.18 fixed point, the low 24 bits.
fn abs_send_time(now: Instant) -> u32 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let epoch = *EPOCH.get_or_init(std::time::Instant::now);
    let micros = now.into_std().saturating_duration_since(epoch).as_micros() as u64;
    (((micros << 18) / 1_000_000) & 0x00ff_ffff) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build feedback the way Discord's server does (two-bit status vectors and deltas).
    fn feedback(base: u16, arrivals: &[Option<i64>], reference: i64) -> Vec<u8> {
        let mut fci = Vec::new();
        fci.extend(base.to_be_bytes());
        fci.extend((arrivals.len() as u16).to_be_bytes());
        fci.extend(&(reference as u32).to_be_bytes()[1..]);
        fci.push(0);
        let mut last = reference * 64_000;
        let mut deltas = Vec::new();
        let mut symbols = Vec::new();
        for a in arrivals {
            match a {
                None => symbols.push(0u16),
                Some(t) => {
                    let d = (t - last) / 250;
                    last += d * 250;
                    if (0..=255).contains(&d) {
                        symbols.push(1);
                        deltas.push(d as u8);
                    } else {
                        symbols.push(2);
                        deltas.extend((d as i16).to_be_bytes());
                    }
                }
            }
        }
        for chunk in symbols.chunks(7) {
            let mut word = 0xc000u16;
            for (i, s) in chunk.iter().enumerate() {
                word |= s << (2 * (6 - i));
            }
            fci.extend(word.to_be_bytes());
        }
        fci.extend(deltas);
        fci
    }

    #[test]
    fn arrival_feedback_reads_back() {
        let reference = 100;
        let base_us = reference * 64_000;
        let arrivals = [Some(base_us + 1000), None, Some(base_us + 70_000), Some(base_us + 60_000)];
        let parsed = parse_arrivals(&feedback(65534, &arrivals, reference)).unwrap();
        assert_eq!(parsed.packets, vec![(65534, arrivals[0]), (65535, None), (0, arrivals[2]), (1, arrivals[3])]);
        // A run-length chunk: 3 packets received with small deltas.
        let mut fci = vec![0, 10, 0, 3, 0, 0, 1, 0];
        fci.extend((0x2000u16 | 3).to_be_bytes());
        fci.extend([4, 4, 4]);
        let parsed = parse_arrivals(&fci).unwrap();
        assert_eq!(parsed.packets, vec![(10, Some(65_000)), (11, Some(66_000)), (12, Some(67_000))]);
        assert!(parse_arrivals(&fci[..10]).is_none(), "deltas cut short");
    }

    /// A path of `capacity` bit/s with a queue: the server's view of every packet sent.
    struct Path {
        capacity: f64,
        queue_until: f64,
        base_delay: f64,
    }
    impl Path {
        fn arrive(&mut self, sent_s: f64, bytes: usize) -> i64 {
            let start = self.queue_until.max(sent_s);
            self.queue_until = start + bytes as f64 * 8.0 / self.capacity;
            ((self.queue_until + self.base_delay) * 1e6) as i64
        }
    }

    /// Run a share over `path` for `seconds`: the encoder sends its target in 1150-byte
    /// packets each 1/60 s, padding and probes as asked, feedback every 100 ms.
    fn run(path: &mut Path, maximum: u32, seconds: f64) -> Vec<u32> {
        let start = Instant::now();
        let mut e = Estimator::new(maximum, start);
        let mut pending: Vec<(u16, i64)> = Vec::new();
        let mut targets = Vec::new();
        let step = Duration::from_millis(1);
        let mut next_frame = 0.0;
        let mut next_feedback = 0.1;
        let mut next_second = 1.0;
        let mut t = 0.0;
        while t < seconds {
            let now = start + Duration::from_secs_f64(t);
            if t >= next_frame {
                next_frame += 1.0 / 60.0;
                let mut bytes = (f64::from(e.target) / 8.0 / 60.0) as usize;
                while bytes > 0 {
                    let size = bytes.min(1150) + crate::video::WIRE_OVERHEAD;
                    bytes = bytes.saturating_sub(1150);
                    let ext = e.send(now, size, Kind::Media);
                    pending.push((ext.transport, path.arrive(t, size)));
                }
            }
            if let Some(at) = e.padding_at(now)
                && at <= now
            {
                // (Resent video packets, as probes are, of the encoder's 1150 bytes.)
                let size = 1150 + crate::video::WIRE_OVERHEAD;
                let (budget, kind) = e.padding_due(now);
                let mut sent = 0;
                while sent < budget {
                    let ext = e.send(now, size, kind);
                    pending.push((ext.transport, path.arrive(t, size)));
                    sent += size;
                }
            }
            if t >= next_feedback {
                next_feedback += 0.1;
                let now_us = (t * 1e6) as i64;
                let ready: Vec<_> = pending.iter().copied().filter(|p| p.1 <= now_us).collect();
                pending.retain(|p| p.1 > now_us);
                if !ready.is_empty() {
                    let mut ready = ready;
                    let first = ready[0].0;
                    ready.sort_by_key(|p| p.0.wrapping_sub(first));
                    let report = Arrivals { packets: ready.iter().map(|&(s, a)| (s, Some(a))).collect() };
                    e.arrivals(&report, now);
                }
            }
            if t >= next_second {
                next_second += 1.0;
                e.tick(now);
                targets.push(e.target);
            }
            t += step.as_secs_f64();
        }
        targets
    }

    /// On a fast path the share starts at 600 kbit/s and probes its way to the cap within a
    /// few seconds, as Discord's client does.
    #[test]
    fn a_fast_path_reaches_the_cap_quickly() {
        let mut path = Path { capacity: 50e6, queue_until: 0.0, base_delay: 0.02 };
        let targets = run(&mut path, 9_000_000, 12.0);
        assert!(targets[2] >= 3_000_000, "{targets:?}");
        assert_eq!(*targets.last().unwrap(), 9_000_000, "{targets:?}");
    }

    /// On a 4 Mbit/s path it saw-tooths around what the path carries, as GoogCC does (a
    /// little over, back to 0.85 of what arrived), instead of filling the path's queue.
    #[test]
    fn a_slow_path_holds_near_its_capacity() {
        let mut path = Path { capacity: 4e6, queue_until: 0.0, base_delay: 0.02 };
        let targets = run(&mut path, 9_000_000, 30.0);
        let late = &targets[10..];
        let average = late.iter().map(|&t| f64::from(t)).sum::<f64>() / late.len() as f64;
        assert!((3.0e6..=4.0e6).contains(&average), "{average} {targets:?}");
        assert!(late.iter().all(|&t| t <= 4_700_000), "{targets:?}");
        // The queue stays short: under half a second behind.
        assert!(path.queue_until < 30.5, "queue {}", path.queue_until);
    }

    /// Without arrival feedback the loss limit runs alone and still climbs.
    #[test]
    fn no_feedback_falls_back_to_loss() {
        let start = Instant::now();
        let mut e = Estimator::new(9_000_000, start);
        let mut now = start;
        for _ in 0..20 {
            // The encoder sends its target, a tenth of a second at a time.
            for _ in 0..10 {
                for _ in 0..(e.target / 80 / 1150) {
                    e.send(now, 1150, Kind::Media);
                }
                now += Duration::from_millis(100);
            }
            e.tick(now);
        }
        assert_eq!(e.target, 9_000_000);
    }

    /// Discord's server's REMB caps the share, as it does Discord's client's: its log shows
    /// the stream sent at the REMB's 6919584 bit/s while its own estimate was 10 Mbit/s.
    #[test]
    fn remb_caps_the_target() {
        let mut path = Path { capacity: 50e6, queue_until: 0.0, base_delay: 0.02 };
        let start = Instant::now();
        let mut e = Estimator::new(9_000_000, start);
        e.remb(4_200_000);
        assert_eq!(e.target, START_BITRATE);
        let mut now = start;
        let mut sequence = Vec::new();
        for second in 1..=12u64 {
            for _ in 0..100 {
                now += Duration::from_millis(10);
                for _ in 0..(e.target / 800 / 1150).max(1) {
                    let ext = e.send(now, 1150, Kind::Media);
                    let t = now.saturating_duration_since(start).as_secs_f64();
                    sequence.push((ext.transport, Some(path.arrive(t, 1150))));
                }
                if e.padding_at(now).is_some_and(|at| at <= now) {
                    let (budget, kind) = e.padding_due(now);
                    let mut sent = 0;
                    while sent < budget {
                        let ext = e.send(now, 1150, kind);
                        let t = now.saturating_duration_since(start).as_secs_f64();
                        sequence.push((ext.transport, Some(path.arrive(t, 1150))));
                        sent += 1150;
                    }
                }
                e.arrivals(&Arrivals { packets: std::mem::take(&mut sequence) }, now);
            }
            e.tick(now);
            assert!(e.target <= 4_200_000, "second {second}: {}", e.target);
        }
        assert_eq!(e.target, 4_200_000);
        e.remb(9_000_000);
        e.tick(now + Duration::from_secs(1));
        assert!(e.target > 4_200_000, "{}", e.target);
    }

    /// Padding fills up to 500 kbit/s while the encoder sends little.
    #[test]
    fn padding_fills_to_the_minimum() {
        let start = Instant::now();
        let mut e = Estimator::new(9_000_000, start);
        e.send(start, 100, Kind::Media);
        e.probing_started = true;
        let mut bytes = 0;
        let mut now = start;
        for _ in 0..100 {
            now += Duration::from_millis(10);
            if e.padding_at(now).is_some_and(|at| at <= now) {
                let (budget, kind) = e.padding_due(now);
                assert_eq!(kind, Kind::Padding);
                let mut sent = 0;
                while sent < budget {
                    e.send(now, PADDING_WIRE, kind);
                    sent += PADDING_WIRE;
                }
                bytes += sent;
            }
        }
        let rate = bytes as f64 * 8.0;
        assert!((400_000.0..=520_000.0).contains(&rate), "{rate}");
    }
}
