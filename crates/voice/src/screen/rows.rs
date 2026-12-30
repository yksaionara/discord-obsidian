// RustCord's own (MIT OR Apache-2.0, like the rest of this crate).
//! The steps of `convert.rs`, each over a whole row: two of the source's rows blended into
//! one, the picture's pixels made out of that one's, and their brightness and colours.
//!
//! All of it is whole-number arithmetic with the same outcome everywhere. The compiler does
//! the blending many pixels at a time by itself, but not the rest, which takes most of the
//! time: on x86-64 that is written out for SSE2, which every such processor has. It costs a
//! third of the plain way, for a share's every picture.
#![cfg_attr(target_arch = "x86_64", allow(unsafe_code))]

/// A blue, a green and a red, and a byte that says nothing.
pub(super) type Pixel = [u8; 4];

/// What one of the picture's pixels (or rows) is made of: two of the source's, `weight` of
/// 256 parts from `far`.
#[derive(Clone, Copy)]
pub(super) struct Tap {
    pub near: u32,
    pub far: u32,
    pub weight: u16,
}

/// Blends two of the source's rows, into values 256 times as large.
pub(super) fn blend(near: &[u8], far: &[u8], weight: u16, out: &mut [u16]) {
    let (near_parts, far_parts) = (256 - weight, weight);
    for ((out, near), far) in out.iter_mut().zip(near).zip(far) {
        *out = u16::from(*near) * near_parts + u16::from(*far) * far_parts;
    }
}

/// The picture's row out of a blended one.
pub(super) fn pick(row: &[[u16; 4]], taps: &[Tap], out: &mut [Pixel]) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is part of x86-64.
    unsafe {
        sse2::pick(row, taps, out);
    }
    #[cfg(not(target_arch = "x86_64"))]
    plain::pick(row, taps, out);
}

/// A row's brightness (BT.601, limited range).
pub(super) fn luma(pixels: &[Pixel], out: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is part of x86-64.
    unsafe {
        sse2::luma(pixels, out);
    }
    #[cfg(not(target_arch = "x86_64"))]
    plain::luma(pixels, out);
}

/// Two rows' colours, one pair for each four pixels.
pub(super) fn chroma(top: &[Pixel], bottom: &[Pixel], out: &mut [[u8; 2]]) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is part of x86-64.
    unsafe {
        sse2::chroma(top, bottom, out);
    }
    #[cfg(not(target_arch = "x86_64"))]
    plain::chroma(top, bottom, out);
}

/// For other processors, the ends of rows, and what the tests compare with.
#[cfg_attr(all(target_arch = "x86_64", not(test)), allow(dead_code))]
mod plain {
    use super::{Pixel, Tap};

    pub(super) fn pick(row: &[[u16; 4]], taps: &[Tap], out: &mut [Pixel]) {
        for (out, tap) in out.iter_mut().zip(taps) {
            let (near, far) = (row[tap.near as usize], row[tap.far as usize]);
            let (near_parts, far_parts) = (256 - u32::from(tap.weight), u32::from(tap.weight));
            *out = std::array::from_fn(|channel| {
                let sum = u32::from(near[channel]) * near_parts + u32::from(far[channel]) * far_parts;
                ((sum + 32_768) >> 16) as u8
            });
        }
    }

    pub(super) fn luma(pixels: &[Pixel], out: &mut [u8]) {
        for (out, [b, g, r, _]) in out.iter_mut().zip(pixels) {
            let sum = 66 * u32::from(*r) + 129 * u32::from(*g) + 25 * u32::from(*b);
            *out = (((sum + 128) >> 8) + 16) as u8;
        }
    }

    pub(super) fn chroma(top: &[Pixel], bottom: &[Pixel], out: &mut [[u8; 2]]) {
        let blocks = top.as_chunks::<2>().0.iter().zip(bottom.as_chunks::<2>().0);
        for (out, ([a, b], [c, d])) in out.iter_mut().zip(blocks) {
            let [b, g, r, _]: [i32; 4] = std::array::from_fn(|channel| {
                let sum = [a, b, c, d].iter().map(|pixel| i32::from(pixel[channel])).sum::<i32>();
                (sum + 2) >> 2
            });
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            *out = [u as u8, v as u8];
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod sse2 {
    use super::{Pixel, Tap, plain};
    use std::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "sse2")]
    fn load(pixels: &[Pixel; 4]) -> __m128i {
        // SAFETY: four pixels are 16 bytes to read; they may lie anywhere.
        unsafe { _mm_loadu_si128(pixels.as_ptr().cast()) }
    }

    #[target_feature(enable = "sse2")]
    pub(super) fn pick(row: &[[u16; 4]], taps: &[Tap], out: &mut [Pixel]) {
        // The multiplication takes signed values: the blended ones less 32768, which is put
        // back afterwards (256 parts of it), along with what rounds.
        let (less, back) = (_mm_set1_epi16(i16::MIN), _mm_set1_epi32((32_768 << 8) + 32_768));
        let pixel = |values: &[u16; 4]| {
            // SAFETY: four values are 8 bytes to read; they may lie anywhere.
            unsafe { _mm_loadl_epi64(values.as_ptr().cast()) }
        };
        let one = |tap: &Tap| {
            let pair = _mm_unpacklo_epi16(pixel(&row[tap.near as usize]), pixel(&row[tap.far as usize]));
            let parts = _mm_set1_epi32(256 - i32::from(tap.weight) | i32::from(tap.weight) << 16);
            let sum = _mm_madd_epi16(_mm_xor_si128(pair, less), parts);
            _mm_srli_epi32::<16>(_mm_add_epi32(sum, back))
        };
        let (fours, rest) = out.as_chunks_mut::<4>();
        let (tap_fours, tap_rest) = taps.as_chunks::<4>();
        for (out, [a, b, c, d]) in fours.iter_mut().zip(tap_fours) {
            let (left, right) = (_mm_packs_epi32(one(a), one(b)), _mm_packs_epi32(one(c), one(d)));
            // SAFETY: four pixels are 16 bytes to write to; they may lie anywhere.
            unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_packus_epi16(left, right)) };
        }
        plain::pick(row, tap_rest, rest);
    }

    /// Four pixels' channels (16 bits each, two pixels in `low`, two in `high`), each times
    /// its factor and added up.
    #[inline]
    #[target_feature(enable = "sse2")]
    fn sums(low: __m128i, high: __m128i, factors: __m128i) -> __m128i {
        let low = _mm_castsi128_ps(_mm_madd_epi16(low, factors));
        let high = _mm_castsi128_ps(_mm_madd_epi16(high, factors));
        let blue_and_green = _mm_castps_si128(_mm_shuffle_ps::<0b10_00_10_00>(low, high));
        let red = _mm_castps_si128(_mm_shuffle_ps::<0b11_01_11_01>(low, high));
        _mm_add_epi32(blue_and_green, red)
    }

    #[target_feature(enable = "sse2")]
    pub(super) fn luma(pixels: &[Pixel], out: &mut [u8]) {
        let (zero, factors) = (_mm_setzero_si128(), _mm_setr_epi16(25, 129, 66, 0, 25, 129, 66, 0));
        let round = _mm_set1_epi32(128 + (16 << 8));
        let four = |pixels: &[Pixel; 4]| {
            let pixels = load(pixels);
            let sum = sums(_mm_unpacklo_epi8(pixels, zero), _mm_unpackhi_epi8(pixels, zero), factors);
            _mm_srli_epi32::<8>(_mm_add_epi32(sum, round))
        };
        let (outs, out_rest) = out.as_chunks_mut::<16>();
        let sixteens = pixels.as_chunks::<4>().0.as_chunks::<4>().0;
        for (out, [a, b, c, d]) in outs.iter_mut().zip(sixteens) {
            let (left, right) = (_mm_packs_epi32(four(a), four(b)), _mm_packs_epi32(four(c), four(d)));
            // SAFETY: 16 bytes to write to; they may lie anywhere.
            unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_packus_epi16(left, right)) };
        }
        plain::luma(&pixels[pixels.len() - pixels.len() % 16..], out_rest);
    }

    #[target_feature(enable = "sse2")]
    pub(super) fn chroma(top: &[Pixel], bottom: &[Pixel], out: &mut [[u8; 2]]) {
        let (zero, two) = (_mm_setzero_si128(), _mm_set1_epi16(2));
        let to_u = _mm_setr_epi16(112, -74, -38, 0, 112, -74, -38, 0);
        let to_v = _mm_setr_epi16(-18, -94, 112, 0, -18, -94, 112, 0);
        let round = _mm_set1_epi32(128 + (128 << 8));
        // The averages of two blocks of four pixels.
        let averages = |top: &[Pixel; 4], bottom: &[Pixel; 4]| {
            let (top, bottom) = (load(top), load(bottom));
            let left = _mm_add_epi16(_mm_unpacklo_epi8(top, zero), _mm_unpacklo_epi8(bottom, zero));
            let right = _mm_add_epi16(_mm_unpackhi_epi8(top, zero), _mm_unpackhi_epi8(bottom, zero));
            let sum = _mm_add_epi16(_mm_unpacklo_epi64(left, right), _mm_unpackhi_epi64(left, right));
            _mm_srli_epi16::<2>(_mm_add_epi16(sum, two))
        };
        let (tops, bottoms) = (top.as_chunks::<4>().0, bottom.as_chunks::<4>().0);
        let sixteens = tops.as_chunks::<4>().0.iter().zip(bottoms.as_chunks::<4>().0);
        for (out, (top, bottom)) in out.as_chunks_mut::<8>().0.iter_mut().zip(sixteens) {
            let four = |first: usize| {
                let low = averages(&top[first], &bottom[first]);
                let high = averages(&top[first + 1], &bottom[first + 1]);
                let u = _mm_srai_epi32::<8>(_mm_add_epi32(sums(low, high, to_u), round));
                let v = _mm_srai_epi32::<8>(_mm_add_epi32(sums(low, high, to_v), round));
                // (Both are 16 to 240.)
                _mm_or_si128(u, _mm_slli_epi32::<16>(v))
            };
            // SAFETY: eight pairs are 16 bytes to write to; they may lie anywhere.
            unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_packus_epi16(four(0), four(2))) };
        }
        let done = top.len() - top.len() % 16;
        plain::chroma(&top[done..], &bottom[done..], &mut out[done / 2..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every way gives the same picture, whatever a row's length.
    #[test]
    fn rows_come_out_the_same_in_every_way() {
        let mut seed = 0x9e37_79b9_u32;
        let mut byte = || {
            (seed ^= seed << 13, seed ^= seed >> 17, seed ^= seed << 5);
            // (Black and white often enough: the ends of the range.)
            match seed >> 28 {
                0 => 0,
                1 => 255,
                _ => (seed >> 8) as u8,
            }
        };
        for width in (2..=70).step_by(2) {
            let mut row = || (0..width).map(|_| [byte(), byte(), byte(), byte()]).collect::<Vec<Pixel>>();
            let (top, bottom) = (row(), row());
            let (mut out, mut expected) = (vec![0; width], vec![0; width]);
            (luma(&top, &mut out), plain::luma(&top, &mut expected));
            assert_eq!(out, expected);
            let (mut out, mut expected) = (vec![[0; 2]; width / 2], vec![[0; 2]; width / 2]);
            (chroma(&top, &bottom, &mut out), plain::chroma(&top, &bottom, &mut expected));
            assert_eq!(out, expected);
            for weight in [0, 1, 128, 255] {
                let mut mixed = vec![0; width * 4];
                blend(top.as_flattened(), bottom.as_flattened(), weight, &mut mixed);
                let taps: Vec<Tap> = (0..width as u32)
                    .map(|x| Tap { near: x, far: (x + 1).min(width as u32 - 1), weight: (x * 37 % 256) as u16 })
                    .collect();
                let (mut out, mut expected) = (vec![[0; 4]; width], vec![[0; 4]; width]);
                let mixed = mixed.as_chunks::<4>().0;
                (pick(mixed, &taps, &mut out), plain::pick(mixed, &taps, &mut expected));
                assert_eq!(out, expected);
            }
        }
    }

    /// The coefficients are OpenH264's own converter's, so both encoders look the same.
    #[test]
    fn colours_are_limited_range_bt601() {
        for ([b, g, r], expected) in [
            ([0, 0, 0], (16, [128, 128])),
            ([255, 255, 255], (235, [128, 128])),
            ([0, 0, 255], (82, [90, 240])),
            ([0, 255, 0], (144, [54, 34])),
            ([255, 0, 0], (41, [240, 110])),
        ] {
            let row = [[b, g, r, 7]; 32];
            let (mut brightness, mut colours) = ([0; 32], [[0; 2]; 16]);
            luma(&row, &mut brightness);
            chroma(&row, &row, &mut colours);
            assert_eq!((brightness, colours), ([expected.0; 32], [expected.1; 16]));
        }
    }
}
