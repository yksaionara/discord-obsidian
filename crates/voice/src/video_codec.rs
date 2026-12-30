// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/video_codec.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: free functions for H.264; the codec enum carries the RTP payload types
// this client offers.
//! The video codecs a stream may use, and Annex-B inspection for the sender and viewer.

/// A codec a watched stream may arrive in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Codec {
    #[default]
    H264 = 0,
    H265 = 1,
    Av1 = 2,
}
impl Codec {
    /// As Discord prefers them (its client's list: AV1, H265, H264, VP8).
    pub const PREFERRED: [Self; 3] = [Self::Av1, Self::H265, Self::H264];
    /// Discord's name for it, also the one in Stream Info.
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "H264",
            Self::H265 => "H265",
            Self::Av1 => "AV1",
        }
    }
    /// By the name in `video_codec` (Discord's client calls AV1 AV1X inside).
    pub fn named(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("AV1X") {
            return Some(Self::Av1);
        }
        Self::PREFERRED.into_iter().find(|codec| name.eq_ignore_ascii_case(codec.name()))
    }
    /// The RTP payload types offered for it: the video, then its retransmissions.
    pub fn payload_types(self) -> (u8, u8) {
        match self {
            Self::H264 => (crate::crypto::H264_PAYLOAD_TYPE, crate::crypto::RTX_PAYLOAD_TYPE),
            Self::H265 => (103, 104),
            Self::Av1 => (crate::video_av1::AV1_PAYLOAD_TYPE, crate::video_av1::AV1_RTX_PAYLOAD_TYPE),
        }
    }
    /// The codec of an RTP payload type, and whether it's a retransmission.
    pub fn of_payload(payload_type: u8) -> Option<(Self, bool)> {
        Self::PREFERRED.into_iter().find_map(|codec| {
            let (video, rtx) = codec.payload_types();
            (payload_type == video || payload_type == rtx).then_some((codec, payload_type == rtx))
        })
    }
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::H265,
            2 => Self::Av1,
            _ => Self::H264,
        }
    }
    /// Whether a decrypted picture can start a decoder: it needs no earlier picture.
    pub fn is_keyframe(self, frame: &[u8]) -> bool {
        match self {
            Self::H264 => is_keyframe(frame),
            // IRAP pictures (BLA, IDR, CRA).
            Self::H265 => nals(frame).any(|nal| (16..=21).contains(&(nal[0] >> 1 & 63))),
            Self::Av1 => crate::video_av1::is_keyframe(frame),
        }
    }
}

/// Whether the access unit carries an IDR slice.
pub(crate) fn is_keyframe(frame: &[u8]) -> bool {
    nals(frame).any(|nal| nal[0] & 31 == 5)
}

/// Whether the access unit carries both an SPS and a PPS, so a fresh decoder can start.
#[cfg(test)]
pub(crate) fn has_parameter_sets(frame: &[u8]) -> bool {
    let mut found = 0u8;
    for nal in nals(frame) {
        match nal[0] & 31 {
            7 => found |= 1,
            8 => found |= 2,
            _ => {}
        }
    }
    found == 3
}

/// Non-empty NAL units of an Annex-B access unit (3- or 4-byte start codes).
pub(crate) fn nals(frame: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = 0;
    std::iter::from_fn(move || {
        while let Some((start, size)) = start_code(frame, at) {
            let nal = start + size;
            at = start_code(frame, nal).map_or(frame.len(), |(end, _)| end);
            if at > nal {
                return Some(&frame[nal..at]);
            }
        }
        None
    })
}

/// The next start code from `at` on, and its length.
pub(crate) fn start_code(frame: &[u8], mut at: usize) -> Option<(usize, usize)> {
    while at + 3 <= frame.len() {
        if frame[at..].starts_with(&[0, 0, 0, 1]) {
            return Some((at, 4));
        }
        if frame[at..].starts_with(&[0, 0, 1]) {
            return Some((at, 3));
        }
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nal_inspection_finds_idr_and_parameter_sets() {
        let frame = [0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 7];
        assert_eq!(
            nals(&frame).collect::<Vec<_>>(),
            [&[0x67, 1][..], &[0x68, 2], &[0x65, 7]]
        );
        assert!(is_keyframe(&frame) && has_parameter_sets(&frame));
        let delta = [0, 0, 0, 1, 0x41, 9];
        assert!(!is_keyframe(&delta) && !has_parameter_sets(&delta));
        assert_eq!(nals(&[0, 0, 0, 1]).count(), 0);
    }

    #[test]
    fn codecs_are_told_apart_by_name_payload_type_and_keyframe() {
        for codec in Codec::PREFERRED {
            let (video, rtx) = codec.payload_types();
            assert_eq!(Codec::of_payload(video), Some((codec, false)));
            assert_eq!(Codec::of_payload(rtx), Some((codec, true)));
            assert_eq!(Codec::named(&codec.name().to_lowercase()), Some(codec));
            assert_eq!(Codec::from_u8(codec as u8), codec);
        }
        assert_eq!(Codec::of_payload(crate::crypto::OPUS_PAYLOAD_TYPE), None);
        assert_eq!((Codec::named("AV1X"), Codec::named("VP8")), (Some(Codec::Av1), None));
        // H.265: an IDR slice (type 19) after its parameter sets, then a predicted one (1).
        assert!(Codec::H265.is_keyframe(&[0, 0, 0, 1, 0x40, 1, 9, 0, 0, 0, 1, 19 << 1, 1, 9]));
        assert!(!Codec::H265.is_keyframe(&[0, 0, 0, 1, 1 << 1, 1, 9]));
    }
}
