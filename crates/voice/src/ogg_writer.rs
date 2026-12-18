// RustCord addition (not from Serein); MIT OR Apache-2.0 like the rest of the crate.
//! Ogg Opus files written a packet at a time (RFC 3533 pages, RFC 7845 mapping): the
//! voice messages RustCord sends. The two headers come first, each on a page of its own,
//! then the audio packets, a page about every second, the last page marked as the end
//! of the stream. Every page carries its checksum: Discord's apps and browsers check it,
//! even though RustCord's own reader (`ogg_opus.rs`) doesn't.

/// Ogg's page checksum: CRC-32 with the polynomial 0x04C11DB7, most significant bit first,
/// starting from zero and not inverted at the end (RFC 3533 section 6).
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04C1_1DB7 } else { r << 1 };
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
};

/// The checksum of `bytes` (a whole page, its checksum field zeroed).
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0u32, |crc, &b| (crc << 8) ^ CRC_TABLE[usize::from((crc >> 24) as u8 ^ b)])
}

/// Most lacing values (segments) one page holds.
const MAX_SEGMENTS: usize = 255;
/// An audio page is closed once it holds this much sound (one second at 48 kHz, libopusenc's
/// default), so a player seeking in the file reads at most about a second before the target.
const PAGE_SAMPLES: u64 = 48_000;
/// Page header flags.
const CONTINUED: u8 = 0x01;
const FIRST: u8 = 0x02;
const LAST: u8 = 0x04;

/// An Ogg Opus stream built in memory.
pub struct OggOpusWriter {
    out: Vec<u8>,
    serial: u32,
    sequence: u32,
    /// The page being filled: its lacing values and its data.
    lacing: Vec<u8>,
    body: Vec<u8>,
    /// The page being filled starts with the rest of a packet begun on the page before.
    continued: bool,
    /// Whether a packet ends on the page being filled.
    packet_ended: bool,
    /// Samples per channel at 48 kHz (the pre-skip included) of every packet added.
    granule: u64,
    /// Samples of the packets that end on the page being filled.
    page_samples: u64,
}

impl OggOpusWriter {
    /// A stream of `channels` channels whose first `pre_skip` samples are the encoder's
    /// warm-up (its lookahead), recorded at 48 kHz. `serial` tells this stream apart from
    /// others in a file; `vendor` names the encoder in the comment header.
    pub fn new(channels: u8, pre_skip: u16, serial: u32, vendor: &str) -> Self {
        let mut w = Self {
            out: Vec::with_capacity(16 * 1024),
            serial,
            sequence: 0,
            lacing: Vec::with_capacity(MAX_SEGMENTS),
            body: Vec::with_capacity(8 * 1024),
            continued: false,
            packet_ended: false,
            granule: 0,
            page_samples: 0,
        };
        // Identification header (RFC 7845 section 5.1): version 1, mapping family 0.
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(channels);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        w.add(&head);
        w.close_page(FIRST);
        // Comment header (section 5.2): the vendor and no comments.
        let mut tags = Vec::with_capacity(16 + vendor.len());
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor.as_bytes());
        tags.extend_from_slice(&0u32.to_le_bytes());
        w.add(&tags);
        w.close_page(0);
        w
    }

    /// Add one Opus packet holding `samples` samples per channel (at 48 kHz).
    pub fn push(&mut self, packet: &[u8], samples: u32) {
        let segments = packet.len() / 255 + 1;
        // After a full second, or without room for the packet, it starts a new page (one
        // too big for any page goes on across the pages after it).
        if !self.lacing.is_empty() && (self.page_samples >= PAGE_SAMPLES || self.lacing.len() + segments > MAX_SEGMENTS) {
            self.close_page(0);
        }
        self.granule += u64::from(samples);
        self.add(packet);
        self.page_samples += u64::from(samples);
    }

    /// The finished file. `end` is where the sound ends (the pre-skip plus the samples
    /// recorded): the samples after it in the last packet are padding a player drops.
    pub fn finish(mut self, end: u64) -> Vec<u8> {
        self.granule = end.min(self.granule);
        self.close_page(LAST);
        self.out
    }

    /// Lace one packet into the page being filled: 255-byte segments and a last, shorter
    /// one (0 bytes when the length is a multiple of 255), continuing on a new page when
    /// this one runs out of segments.
    fn add(&mut self, packet: &[u8]) {
        let mut rest = packet;
        loop {
            if self.lacing.len() == MAX_SEGMENTS {
                self.close_page(0);
                self.continued = true;
            }
            let take = rest.len().min(255);
            self.lacing.push(take as u8);
            self.body.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if take < 255 {
                break;
            }
        }
        self.packet_ended = true;
    }

    /// Write the page being filled (with `flags`) and start an empty one.
    fn close_page(&mut self, flags: u8) {
        let start = self.out.len();
        // No packet ends on a page that only carries part of one: its granule position is -1.
        let granule = if self.packet_ended { self.granule } else { u64::MAX };
        self.out.extend_from_slice(b"OggS");
        self.out.push(0);
        self.out.push(flags | if self.continued { CONTINUED } else { 0 });
        self.out.extend_from_slice(&granule.to_le_bytes());
        self.out.extend_from_slice(&self.serial.to_le_bytes());
        self.out.extend_from_slice(&self.sequence.to_le_bytes());
        self.out.extend_from_slice(&[0; 4]);
        self.out.push(self.lacing.len() as u8);
        self.out.extend_from_slice(&self.lacing);
        self.out.extend_from_slice(&self.body);
        let crc = crc32(&self.out[start..]);
        self.out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
        self.sequence += 1;
        self.lacing.clear();
        self.body.clear();
        self.continued = false;
        self.packet_ended = false;
        self.page_samples = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ogg_opus::{OPUS_RATE, OggOpus, ogg_packets};
    use opus2::{Application, Bitrate, Channels, Encoder};
    use std::time::Duration;

    /// One page as written: (flags, granule, serial, sequence, lacing, body).
    struct Page {
        flags: u8,
        granule: u64,
        serial: u32,
        sequence: u32,
        lacing: Vec<u8>,
    }

    /// Every page of `file`, after checking that each one's checksum is right.
    fn pages(file: &[u8]) -> Vec<Page> {
        let mut pages = Vec::new();
        let mut at = 0;
        while at < file.len() {
            assert_eq!(&file[at..at + 4], b"OggS", "a page starts at {at}");
            assert_eq!(file[at + 4], 0, "version 0");
            let segments = usize::from(file[at + 26]);
            let lacing = file[at + 27..at + 27 + segments].to_vec();
            let end = at + 27 + segments + lacing.iter().map(|&l| usize::from(l)).sum::<usize>();
            let mut page = file[at..end].to_vec();
            let stored = u32::from_le_bytes(page[22..26].try_into().unwrap());
            page[22..26].fill(0);
            assert_eq!(crc32(&page), stored, "page {} checksum", pages.len());
            pages.push(Page {
                flags: file[at + 5],
                granule: u64::from_le_bytes(file[at + 6..at + 14].try_into().unwrap()),
                serial: u32::from_le_bytes(file[at + 14..at + 18].try_into().unwrap()),
                sequence: u32::from_le_bytes(file[at + 18..at + 22].try_into().unwrap()),
                lacing,
            });
            at = end;
        }
        pages
    }

    /// `frames` 20 ms frames of a 440 Hz tone through libopus at `bitrate`, then one silent
    /// frame that flushes the encoder's lookahead, in a file whose sound ends after `frames`.
    fn tone_file(frames: usize, bitrate: i32) -> (Vec<u8>, u16) {
        let mut encoder = Encoder::new(OPUS_RATE, Channels::Mono, Application::Voip).unwrap();
        encoder.set_bitrate(Bitrate::Bits(bitrate)).unwrap();
        let pre_skip = encoder.get_lookahead().unwrap() as u16;
        let mut writer = OggOpusWriter::new(1, pre_skip, 0x5EED, "test");
        let mut packet = [0u8; 1275];
        for f in 0..=frames {
            let pcm: Vec<f32> = (0..960).map(|i| if f == frames { 0.0 } else { ((f * 960 + i) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5 }).collect();
            let n = encoder.encode_float(&pcm, &mut packet).unwrap();
            writer.push(&packet[..n], 960);
        }
        (writer.finish(u64::from(pre_skip) + frames as u64 * 960), pre_skip)
    }

    #[test]
    fn checksum_is_oggs() {
        // CRC-32/CKSUM's parameters without its final inversion: its check value 0x765E7680,
        // inverted.
        assert_eq!(crc32(b"123456789"), 0x89A1_897F);
        assert_eq!(crc32(b""), 0);
        // The table against the plain bit-by-bit definition.
        let bitwise = |bytes: &[u8]| {
            let mut crc = 0u32;
            for &b in bytes {
                crc ^= u32::from(b) << 24;
                for _ in 0..8 {
                    crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
                }
            }
            crc
        };
        let data: Vec<u8> = (0..=255u8).chain((0..=255u8).rev()).collect();
        assert_eq!(crc32(&data), bitwise(&data));
    }

    #[test]
    fn a_recording_round_trips_through_the_reader() {
        // 3 s: the two header pages and three pages of sound, a second each.
        let (file, pre_skip) = tone_file(150, 32_000);
        let mut stream = OggOpus::new(&file).expect("a valid Ogg Opus file");
        assert_eq!(stream.channels(), 1);
        assert_eq!(stream.duration(), Duration::from_secs(3), "the padding after the sound is trimmed");
        let (mut all, mut buf) = (Vec::new(), Vec::new());
        while stream.decode_next(&mut buf) {
            all.extend_from_slice(&buf);
        }
        assert_eq!(all.len(), 150 * 960, "every recorded sample and nothing more");
        // The tone survives 32 kbps: its level in the middle, after the codec settled.
        let middle = &all[48_000..96_000];
        let rms = (middle.iter().map(|s| s * s).sum::<f32>() / middle.len() as f32).sqrt();
        assert!((0.25..0.45).contains(&rms), "a 0.5 sine is about 0.35 RMS: {rms}");

        let pages = pages(&file);
        assert_eq!(pages.len(), 2 + 3 + 1, "headers, three full seconds, and the last packets");
        assert_eq!(pages[0].flags, FIRST);
        assert_eq!(pages[0].granule, 0);
        assert_eq!(pages[1].flags, 0);
        assert_eq!(pages[1].granule, 0);
        assert!(pages[2..pages.len() - 1].iter().all(|p| p.flags == 0));
        assert_eq!(pages.last().unwrap().flags, LAST, "only the last page ends the stream");
        assert_eq!(pages[2].granule, 48_000, "a second of packets, the pre-skip among them");
        assert_eq!(pages.last().unwrap().granule, u64::from(pre_skip) + 150 * 960);
        for (i, p) in pages.iter().enumerate() {
            assert_eq!(p.sequence, i as u32);
            assert_eq!(p.serial, 0x5EED);
        }
        assert!(pages.windows(2).all(|w| w[0].granule <= w[1].granule), "granules never go back");
        // The header pages hold one packet each.
        assert_eq!(pages[0].lacing, [19]);
        assert_eq!(&file[28..36], b"OpusHead");
        assert_eq!(u16::from_le_bytes([file[38], file[39]]), pre_skip);
    }

    #[test]
    fn packets_of_255_bytes_and_more_are_laced() {
        // At 510 kbps libopus makes packets of several hundred bytes: laced in 255-byte
        // segments, and still decoded.
        let (file, _) = tone_file(60, 510_000);
        let tone = pages(&file);
        assert!(tone.iter().flat_map(|p| &p.lacing).any(|&l| l == 255), "some packets span several segments");
        let mut stream = OggOpus::new(&file).expect("decodes");
        assert_eq!(stream.duration(), Duration::from_millis(1_200));
        let mut buf = Vec::new();
        let mut decoded = 0;
        while stream.decode_next(&mut buf) {
            decoded += buf.len();
        }
        assert_eq!(decoded, 60 * 960);

        // Exact multiples of 255 end with an empty segment; a packet too big for one page
        // continues on the next.
        let mut w = OggOpusWriter::new(1, 312, 1, "test");
        let sizes = [0usize, 254, 255, 256, 510, 70_000, 3];
        let packets: Vec<Vec<u8>> = sizes.iter().map(|&n| (0..n).map(|i| (i % 251) as u8).collect()).collect();
        for p in &packets {
            w.push(p, 960);
        }
        let file = w.finish(312 + 7 * 960);
        let read = ogg_packets(&file).expect("the packets come back");
        let mut from = 0;
        let mut back = Vec::new();
        for &end in &read.ends {
            back.push(read.data[from..end].to_vec());
            from = end;
        }
        assert_eq!(back.len(), 2 + packets.len());
        assert_eq!(&back[2..], &packets[..], "every packet, byte for byte");
        let pages = pages(&file);
        let laced = |n: usize| {
            let mut v = vec![255u8; n / 255];
            v.push((n % 255) as u8);
            v
        };
        assert_eq!(pages[2].lacing, [laced(0), laced(254), laced(255), laced(256), laced(510)].concat());
        assert_eq!(pages[2].granule, 5 * 960, "five packets end on it");
        // 70 000 bytes: 274 segments of 255 and one of 130, over two pages.
        assert_eq!(pages[3].lacing.len(), MAX_SEGMENTS);
        assert_eq!(pages[3].granule, u64::MAX, "no packet ends on the first part");
        assert_eq!(pages[4].flags & CONTINUED, CONTINUED);
        assert_eq!(pages[4].lacing.len(), 275 - 255 + 1, "the rest, then the 3-byte packet");
        assert_eq!(pages[4].flags & LAST, LAST);
    }

    #[test]
    fn the_end_is_never_past_the_packets() {
        let mut w = OggOpusWriter::new(1, 312, 9, "test");
        w.push(&[1, 2, 3], 960);
        let file = w.finish(10_000);
        assert_eq!(pages(&file).last().unwrap().granule, 960);
    }
}
