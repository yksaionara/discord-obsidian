// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/video_sps.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: reading and writing the bits became functions of their own, and `in_order` is
// RustCord's.
//! Normalize SPS before DAVE so WebRTC's receive-side VUI rewrite preserves authentication.
//! H.264 sections 7.3.2.1 and E.1; WebRTC common_video/h264/sps_vui_rewriter.cc.
use std::borrow::Cow;

use crate::video_codec::start_code;

const INVALID: &str = "Invalid H264 sequence parameter set";
const MAX_FRAME: usize = 2 * 1024 * 1024;
const MAX_SPS: usize = 4096;

pub(crate) fn normalize(frame: &[u8]) -> Result<Cow<'_, [u8]>, &'static str> {
    if frame.len() > MAX_FRAME {
        return Err(INVALID);
    }
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= frame.len() {
        let size = if frame[at..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if frame[at..].starts_with(&[0, 0, 1]) {
            3
        } else {
            at += 1;
            continue;
        };
        if starts.len() == 2048 {
            return Err(INVALID);
        }
        starts.push((at, at + size));
        at += size;
    }
    if starts.first().is_none_or(|&(start, _)| start != 0) {
        return Err(INVALID);
    }
    let mut output = Vec::new();
    let mut copied = 0;
    for (index, &(_, start)) in starts.iter().enumerate() {
        let end = starts
            .get(index + 1)
            .map_or(frame.len(), |&(start, _)| start);
        let nal = &frame[start..end];
        if nal.is_empty() || nal[0] & 0x80 != 0 || !(1..=23).contains(&(nal[0] & 31)) {
            return Err(INVALID);
        }
        if nal[0] & 31 == 7
            && let Some(rewritten) = rewrite(&nal[1..])?
        {
            output.extend_from_slice(&frame[copied..start + 1]);
            output.extend_from_slice(&rewritten);
            copied = end;
            if output.len() > MAX_FRAME {
                return Err(INVALID);
            }
        }
    }
    if copied == 0 {
        Ok(Cow::Borrowed(frame))
    } else {
        output.extend_from_slice(&frame[copied..]);
        if output.len() > MAX_FRAME {
            return Err(INVALID);
        }
        Ok(Cow::Owned(output))
    }
}

/// The access unit as OpenH264's decoder gets it: its stream announced as one of the baseline
/// profile.
///
/// That decoder holds back each picture of any other profile, in case a later one is to be shown
/// before it. One that is asked for at once, as the viewer does, never returns to its pool
/// (`ReleaseBufferedReadyPictureNoReorder` without a context), so after a few pictures the pool is
/// empty and it fails until the next keyframe. Apple's encoder on Intel Macs makes such streams,
/// and so do others. A live stream's pictures come in the order they are shown, and nothing else
/// in that decoder goes by the profile: CABAC and the 8x8 transform are the picture parameter
/// set's.
pub(crate) fn in_order(frame: &[u8]) -> Cow<'_, [u8]> {
    let mut output = Vec::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some((start, size)) = start_code(frame, at) {
        let nal = start + size;
        // The parameter sets come before the first slice.
        if frame.get(nal).is_none_or(|head| (1..=5).contains(&(head & 31))) {
            break;
        }
        at = start_code(frame, nal).map_or(frame.len(), |(end, _)| end);
        if frame[nal] & 31 == 7
            && let Some(sps) = baseline(&frame[nal + 1..at])
        {
            output.extend_from_slice(&frame[copied..=nal]);
            output.extend_from_slice(&sps);
            copied = at;
        }
    }
    if copied == 0 {
        return Cow::Borrowed(frame);
    }
    output.extend_from_slice(&frame[copied..]);
    Cow::Owned(output)
}

/// An SPS as one of the baseline profile; `None` when it is one already or can't be.
fn baseline(escaped: &[u8]) -> Option<Vec<u8>> {
    let mut bits = Bits::new(escaped).ok()?;
    let profile = bits.read(8).ok()?;
    bits.read(16).ok()?;
    bits.ue().ok()?;
    let added = bits.at;
    match profile {
        77 | 88 => {}
        // What a high profile says besides has to be what the baseline one always is: 4:2:0
        // pictures of 8 bits, without scaling lists.
        100 => {
            let plain = bits.ue().ok()? == 1
                && bits.ue().ok()? == 0
                && bits.ue().ok()? == 0
                && !bits.flag().ok()?
                && !bits.flag().ok()?;
            if !plain {
                return None;
            }
        }
        _ => return None,
    }
    let mut data: Vec<bool> = (0..8).rev().map(|bit| 66 & (1 << bit) != 0).collect();
    data.extend_from_slice(&bits.data[8..added]);
    data.extend_from_slice(&bits.data[bits.at..]);
    Some(pack(data))
}

struct Bits {
    data: Vec<bool>,
    at: usize,
}
impl Bits {
    /// The bits of an SPS up to its stop bit, without the bytes that keep start codes out.
    fn new(escaped: &[u8]) -> Result<Self, &'static str> {
        if escaped.is_empty() || escaped.len() > MAX_SPS {
            return Err(INVALID);
        }
        let mut bytes = Vec::with_capacity(escaped.len());
        let mut zeros = 0;
        for (index, &byte) in escaped.iter().enumerate() {
            if zeros == 2 && byte == 3 {
                if escaped.get(index + 1).is_none_or(|&next| next > 3) {
                    return Err(INVALID);
                }
                zeros = 0;
                continue;
            }
            bytes.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        let mut data: Vec<bool> = bytes
            .iter()
            .flat_map(|byte| (0..8).rev().map(move |bit| byte & (1 << bit) != 0))
            .collect();
        // Exclude rbsp_stop_one_bit and padding from the parser's readable input.
        let stop = data.iter().rposition(|&bit| bit).ok_or(INVALID)?;
        data.truncate(stop);
        Ok(Self { data, at: 0 })
    }
    fn read(&mut self, count: usize) -> Result<u32, &'static str> {
        if count > 32 || count > self.data.len().saturating_sub(self.at) {
            return Err(INVALID);
        }
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | u32::from(self.data[self.at]);
            self.at += 1;
        }
        Ok(value)
    }
    fn flag(&mut self) -> Result<bool, &'static str> {
        Ok(self.read(1)? != 0)
    }
    fn ue(&mut self) -> Result<u32, &'static str> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return Err(INVALID);
            }
        }
        Ok(((1u32 << zeros) - 1) + self.read(zeros)?)
    }
    fn se(&mut self) -> Result<i64, &'static str> {
        let code = i64::from(self.ue()?);
        Ok(if code & 1 == 0 {
            -(code / 2)
        } else {
            (code + 1) / 2
        })
    }
    fn hrd(&mut self) -> Result<(), &'static str> {
        let count = self.ue()?;
        if count > 31 {
            return Err(INVALID);
        }
        self.read(8)?;
        for _ in 0..=count {
            self.ue()?;
            self.ue()?;
            self.read(1)?;
        }
        self.read(20)?;
        Ok(())
    }
}

fn ue(bits: &mut Vec<bool>, value: u32) {
    let code = u64::from(value) + 1;
    let width = 64 - code.leading_zeros();
    bits.extend(std::iter::repeat_n(false, width as usize - 1));
    bits.extend((0..width).rev().map(|shift| code & (1 << shift) != 0));
}

/// The bytes of an SPS from its bits: the stop bit, and the bytes that keep start codes out.
fn pack(mut bits: Vec<bool>) -> Vec<u8> {
    bits.push(true);
    let mut result = Vec::new();
    let mut zeros = 0;
    for chunk in bits.chunks(8) {
        let byte = chunk
            .iter()
            .enumerate()
            .fold(0, |value, (i, &bit)| value | (u8::from(bit) << (7 - i)));
        if zeros == 2 && byte <= 3 {
            result.push(3);
            zeros = 0;
        }
        result.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    result
}

fn rewrite(escaped: &[u8]) -> Result<Option<Vec<u8>>, &'static str> {
    let mut bits = Bits::new(escaped)?;
    let profile = bits.read(8)?;
    bits.read(16)?;
    if bits.ue()? > 31 {
        return Err(INVALID);
    }
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma = bits.ue()?;
        if chroma > 3 {
            return Err(INVALID);
        }
        if chroma == 3 {
            bits.read(1)?;
        }
        if bits.ue()? > 6 || bits.ue()? > 6 {
            return Err(INVALID);
        }
        bits.read(1)?;
        if bits.flag()? {
            for index in 0..if chroma == 3 { 12 } else { 8 } {
                if bits.flag()? {
                    let mut last = 8i64;
                    let mut next = 8i64;
                    for _ in 0..if index < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + bits.se()?).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    } else if !matches!(profile, 66 | 77 | 88) {
        return Err(INVALID);
    }
    if bits.ue()? > 12 {
        return Err(INVALID);
    }
    match bits.ue()? {
        0 => {
            if bits.ue()? > 12 {
                return Err(INVALID);
            }
        }
        1 => {
            bits.read(1)?;
            bits.se()?;
            bits.se()?;
            let cycle = bits.ue()?;
            if cycle > 255 {
                return Err(INVALID);
            }
            for _ in 0..cycle {
                bits.se()?;
            }
        }
        2 => {}
        _ => return Err(INVALID),
    }
    let refs = bits.ue()?;
    if refs > 16 {
        return Err(INVALID);
    }
    bits.read(1)?;
    bits.ue()?;
    bits.ue()?;
    if !bits.flag()? {
        bits.read(1)?;
    }
    bits.read(1)?;
    if bits.flag()? {
        for _ in 0..4 {
            bits.ue()?;
        }
    }
    let mut start = bits.at;
    let mut replacement = vec![true];
    if bits.flag()? {
        if bits.flag()? && bits.read(8)? == 255 {
            bits.read(32)?;
        }
        if bits.flag()? {
            bits.read(1)?;
        }
        if bits.flag()? {
            bits.read(4)?;
            if bits.flag()? {
                bits.read(24)?;
            }
        }
        if bits.flag()? {
            bits.ue()?;
            bits.ue()?;
        }
        if bits.flag()? {
            bits.read(32)?;
            bits.read(32)?;
            bits.read(1)?;
        }
        let nal_hrd = bits.flag()?;
        if nal_hrd {
            bits.hrd()?;
        }
        let vcl_hrd = bits.flag()?;
        if vcl_hrd {
            bits.hrd()?;
        }
        if nal_hrd || vcl_hrd {
            bits.read(1)?;
        }
        bits.read(1)?;
        start = bits.at;
        if bits.flag()? {
            bits.read(1)?;
            for _ in 0..4 {
                bits.ue()?;
            }
            let values_start = bits.at;
            let reorder = bits.ue()?;
            let buffering = bits.ue()?;
            if bits.at != bits.data.len() {
                return Err(INVALID);
            }
            if reorder == 0 && buffering <= refs {
                return Ok(None);
            }
            start = values_start;
            replacement.clear();
            ue(&mut replacement, 0);
            ue(&mut replacement, refs);
        } else {
            restrictions(&mut replacement, refs);
        }
    } else {
        replacement.extend([false; 8]);
        replacement.push(true);
        restrictions(&mut replacement, refs);
    }
    if bits.at != bits.data.len() {
        return Err(INVALID);
    }
    bits.data.truncate(start);
    bits.data.extend(replacement);
    Ok(Some(pack(bits.data)))
}

fn restrictions(bits: &mut Vec<bool>, refs: u32) {
    bits.push(true); // motion_vectors_over_pic_boundaries_flag
    for value in [2, 1, 16, 16, 0, refs] {
        ue(bits, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video_codec::nals;

    /// 1280x720, high profile, as x264 writes it.
    const HIGH: [u8; 24] = [
        0x67, 0x64, 0x00, 0x1f, 0xac, 0xb2, 0x00, 0xa0, 0x0b, 0x76, 0x02, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x20, 0x00, 0x00, 0x07, 0x81, 0xe3, 0x06, 0x49,
    ];

    #[test]
    fn a_stream_is_announced_as_one_in_order() {
        let mut frame = vec![0, 0, 0, 1];
        frame.extend_from_slice(&HIGH);
        frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80, 0, 0, 1, 0x65, 0x88, 0x84]);
        let ordered = in_order(&frame);
        let (before, after): (Vec<_>, Vec<_>) = (nals(&frame).collect(), nals(&ordered).collect());
        assert_eq!(after.len(), 3);
        assert_eq!(after[1..], before[1..]);
        let mut sps = Bits::new(&after[0][1..]).unwrap();
        assert_eq!(sps.read(8), Ok(66));
        assert_eq!(sps.read(16), Ok(0x001f), "the level and the constraints stay");
        assert_eq!(sps.ue(), Ok(0));
        // What follows is what follows the five fields only the high profile has.
        let mut high = Bits::new(&HIGH[1..]).unwrap();
        assert_eq!(high.read(24), Ok(0x0064_001f));
        for field in [0, 1, 0, 0] {
            assert_eq!(high.ue(), Ok(field));
        }
        assert_eq!(high.read(2), Ok(0));
        assert_eq!(sps.data[sps.at..], high.data[high.at..]);
        // Once is enough, and pictures without parameter sets are left alone.
        assert!(matches!(in_order(&ordered), Cow::Borrowed(_)));
        assert!(matches!(in_order(&[0, 0, 0, 1, 0x41, 0x9a, 0x67, 0x64]), Cow::Borrowed(_)));
        assert!(matches!(in_order(&[]), Cow::Borrowed(_)));
    }

    #[test]
    fn a_stream_the_baseline_profile_cannot_describe_stays_as_it_is() {
        // The same with 4:2:2 chroma: "2" instead of "1" for the first field after the id.
        let mut bits = Bits::new(&HIGH[1..]).unwrap();
        bits.read(24).unwrap();
        bits.ue().unwrap();
        bits.data[bits.at + 2] = true;
        assert_eq!(baseline(&pack(bits.data)), None);
        for broken in [&[][..], &[0x64], &[0x64, 0, 0x1f], &[0, 0, 3, 9], &[0xff; 5000]] {
            assert_eq!(baseline(broken), None);
        }
    }
}
