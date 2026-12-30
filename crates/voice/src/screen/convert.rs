// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/screen/convert.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//
// RustCord changes: whole rows at a time (`rows.rs`), unscaled ones straight from the source,
// taps further apart for pictures that get less than half as large, only as many threads as a
// picture is worth, and the share's own preview.
//! One-pass letterboxed BGRA scaling and BT.601 limited-range 4:2:0 conversion, and the same
//! scaling to RGBA for previews.
//!
//! Screen sources rarely match the stream preset (a 1440p monitor streamed at 1080p), so
//! scaling, color conversion and chroma packing happen together in integer arithmetic, and
//! straight into the encoder's input buffer. Large pictures are split into bands of rows on a
//! few threads. Coefficients match openh264's converter, so both encoders look the same.
use super::rows::{self, Pixel, Tap};
use super::{RawFrame, validate_frame};

/// Destination chroma layout after the full-size luma plane.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chroma {
    /// NV12: one interleaved UV plane (Media Foundation input).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Interleaved,
    /// I420: separate U then V planes (openh264 input).
    Planar,
}

/// Destination axis mapping into a source axis, with letterbox bounds.
struct Axis {
    taps: Vec<Tap>,
    start: usize,
    end: usize,
}

impl Axis {
    fn new(source: usize, scaled: usize, destination: usize) -> Self {
        let start = (destination - scaled) / 2;
        let ratio = source as f64 / scaled as f64;
        let last = (source - 1) as f64;
        let taps = (0..scaled)
            .map(|index| {
                let position = ((index as f64 + 0.5) * ratio - 0.5).clamp(0.0, last);
                if ratio > 2.0 {
                    // Two neighbours would leave out most of the pixels that become this one,
                    // and thin lines would flicker as they move: one from each half of them.
                    let at = |offset: f64| (position + offset).round().clamp(0.0, last) as u32;
                    return Tap {
                        near: at(-ratio / 4.0),
                        far: at(ratio / 4.0),
                        weight: 128,
                    };
                }
                let near = position.floor();
                Tap {
                    near: near as u32,
                    far: (near + 1.0).min(last) as u32,
                    weight: ((position - near) * 256.0) as u16,
                }
            })
            .collect();
        Self {
            taps,
            start,
            end: start + scaled,
        }
    }

    fn tap(&self, index: usize) -> Option<Tap> {
        (self.start..self.end)
            .contains(&index)
            .then(|| self.taps[index - self.start])
    }
}

/// How a picture is made out of a source of another size.
struct Scaling<'a> {
    frame: &'a RawFrame,
    columns: Axis,
    rows: Axis,
}

impl<'a> Scaling<'a> {
    /// `frame` as `scaled`, in the middle of a picture as large as `whole`.
    fn new(frame: &'a RawFrame, scaled: (usize, usize), whole: (usize, usize)) -> Self {
        Self {
            columns: Axis::new(frame.width as usize, scaled.0, whole.0),
            rows: Axis::new(frame.height as usize, scaled.1, whole.1),
            frame,
        }
    }

    /// Memory for [`Self::row`]: one of the source's rows.
    fn mixed(&self) -> Vec<u16> {
        vec![0; self.frame.width as usize * 4]
    }

    /// One of the picture's rows. What is beside the scaled source is left as it is, and a
    /// row above or below it becomes black.
    fn row(&self, row: usize, mixed: &mut [u16], out: &mut [Pixel]) {
        let Some(tap) = self.rows.tap(row) else {
            out.fill([0; 4]);
            return;
        };
        let line = |row: u32| source_row(self.frame, row as usize).as_flattened();
        rows::blend(line(tap.near), line(tap.far), tap.weight, mixed);
        let out = &mut out[self.columns.start..self.columns.end];
        rows::pick(mixed.as_chunks().0, &self.columns.taps, out);
    }
}

fn source_row(frame: &RawFrame, row: usize) -> &[Pixel] {
    frame.data[row * frame.stride..][..frame.width as usize * 4].as_chunks().0
}

/// How many threads a picture of `pixels` is split among: one more for each that keeps a
/// processor of 2017 busy for two milliseconds. Every thread woken for a picture costs time
/// too, and in a game that keeps all of them busy, a picture waits for the last.
fn bands(pixels: usize, height: usize) -> usize {
    const PIXELS: usize = 1_300_000;
    pixels.div_ceil(PIXELS).min(height / 64).max(1)
}

/// Runs `jobs` at once: the last one here, the others on the threads that turn received
/// video into pictures (`video_rgba::pool`), not on threads started for each frame. Go Live
/// converts up to 60 frames a second, and starting and ending threads for each costs time and
/// can leave memory behind in each DLL's thread hooks (#276).
fn run<J: Send>(mut jobs: Vec<J>, job: impl Fn(J) + Sync) {
    let Some(pool) = (jobs.len() > 1).then(crate::video_rgba::pool).flatten() else {
        jobs.into_iter().for_each(job);
        return;
    };
    let (last, job) = (jobs.pop(), &job);
    pool.in_place_scope(|scope| {
        for one in jobs {
            scope.spawn(move |_| job(one));
        }
        last.map(job);
    });
}

/// Fit `frame` into `width`x`height` 4:2:0 `output` (exactly `width * height * 3 / 2` bytes).
pub(crate) fn bgra_to_yuv420(
    frame: &RawFrame,
    width: usize,
    height: usize,
    chroma: Chroma,
    output: &mut [u8],
) -> Result<(), &'static str> {
    validate_frame(frame)?;
    if width == 0
        || height == 0
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || output.len() != width * height * 3 / 2
    {
        return Err("Invalid screen encoder picture size");
    }
    let (source_width, source_height) = (frame.width as usize, frame.height as usize);
    let scale = (width as f64 / source_width as f64).min(height as f64 / source_height as f64);
    let scaled = (
        ((source_width as f64 * scale).round() as usize).clamp(1, width),
        ((source_height as f64 * scale).round() as usize).clamp(1, height),
    );
    let same = (source_width, source_height) == (width, height);
    let conversion = Conversion {
        frame,
        scaling: (!same).then(|| Scaling::new(frame, scaled, (width, height))),
        width,
    };
    let work = if same { width * height / 2 } else { width * height + source_width * source_height / 4 };
    conversion.run(height, bands(work, height), chroma, output);
    Ok(())
}

/// A picture on its way into 4:2:0.
struct Conversion<'a> {
    frame: &'a RawFrame,
    /// `None` when it has the source's size: its rows are the source's.
    scaling: Option<Scaling<'a>>,
    width: usize,
}

/// Rows of the picture: the first one, their brightness and their colours.
struct Band<'a> {
    first: usize,
    luma: &'a mut [u8],
    chroma: Colours<'a>,
}

enum Colours<'a> {
    Interleaved(&'a mut [u8]),
    Planar(&'a mut [u8], &'a mut [u8]),
}

impl Conversion<'_> {
    fn run(&self, height: usize, bands: usize, chroma: Chroma, output: &mut [u8]) {
        let width = self.width;
        let (luma, colours) = output.split_at_mut(width * height);
        // Even row counts keep every chroma row inside one band.
        let rows = height.div_ceil(bands).next_multiple_of(2);
        let lumas = luma.chunks_mut(rows * width).enumerate();
        let jobs = match chroma {
            Chroma::Interleaved => lumas
                .zip(colours.chunks_mut(rows / 2 * width))
                .map(|((index, luma), uv)| Band {
                    first: index * rows,
                    luma,
                    chroma: Colours::Interleaved(uv),
                })
                .collect::<Vec<_>>(),
            Chroma::Planar => {
                let (u, v) = colours.split_at_mut(width * height / 4);
                let half = rows / 2 * (width / 2);
                lumas
                    .zip(u.chunks_mut(half).zip(v.chunks_mut(half)))
                    .map(|((index, luma), (u, v))| Band {
                        first: index * rows,
                        luma,
                        chroma: Colours::Planar(u, v),
                    })
                    .collect()
            }
        };
        run(jobs, |band| self.band(band));
    }

    fn band(&self, band: Band<'_>) {
        let Band { first, luma, mut chroma } = band;
        let width = self.width;
        // What two scaled rows and their colours go through.
        let scaled = if self.scaling.is_some() { width } else { 0 };
        let (mut top, mut bottom) = (vec![[0; 4]; scaled], vec![[0; 4]; scaled]);
        let mut mixed = self.scaling.as_ref().map(Scaling::mixed).unwrap_or_default();
        let mut pairs = match chroma {
            Colours::Interleaved(_) => Vec::new(),
            Colours::Planar(..) => vec![[0; 2]; width / 2],
        };
        for (pair, luma) in luma.chunks_exact_mut(width * 2).enumerate() {
            let row = first + pair * 2;
            let (top, bottom) = match &self.scaling {
                Some(scaling) => {
                    scaling.row(row, &mut mixed, &mut top);
                    scaling.row(row + 1, &mut mixed, &mut bottom);
                    (&top[..], &bottom[..])
                }
                None => (source_row(self.frame, row), source_row(self.frame, row + 1)),
            };
            let (luma_top, luma_bottom) = luma.split_at_mut(width);
            rows::luma(top, luma_top);
            rows::luma(bottom, luma_bottom);
            match &mut chroma {
                Colours::Interleaved(uv) => {
                    rows::chroma(top, bottom, uv[pair * width..][..width].as_chunks_mut().0);
                }
                Colours::Planar(u, v) => {
                    rows::chroma(top, bottom, &mut pairs);
                    let (u, v) = (&mut u[pair * width / 2..], &mut v[pair * width / 2..]);
                    for ((pair, u), v) in pairs.iter().zip(u).zip(v) {
                        [*u, *v] = *pair;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, stride: usize, bgra: [u8; 4]) -> RawFrame {
        let mut data = vec![0xee; stride * height as usize];
        for row in data.chunks_exact_mut(stride) {
            for pixel in row[..width as usize * 4].as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&bgra);
            }
        }
        RawFrame {
            width,
            height,
            stride,
            data,
            gpu: None,
        }
    }

    #[test]
    fn scales_letterboxes_and_matches_bt601_limited_range() {
        // Padded 4:3 red source into 16:9: red picture with black pillars, both layouts.
        let frame = solid(64, 48, 64 * 4 + 12, [0, 0, 255, 255]);
        for chroma in [Chroma::Interleaved, Chroma::Planar] {
            let (width, height) = (128, 72);
            let mut out = vec![0; width * height * 3 / 2];
            bgra_to_yuv420(&frame, width, height, chroma, &mut out).unwrap();
            let (y, uv) = out.split_at(width * height);
            assert_eq!(y[36 * width + 64], 82);
            assert_eq!(y[36 * width], 16);
            let (u, v) = match chroma {
                Chroma::Interleaved => (uv[18 * width + 64], uv[18 * width + 65]),
                Chroma::Planar => (uv[18 * 64 + 32], uv[width * height / 4 + 18 * 64 + 32]),
            };
            assert_eq!((u, v), (90, 240));
            let black = match chroma {
                Chroma::Interleaved => (uv[18 * width], uv[18 * width + 1]),
                Chroma::Planar => (uv[18 * 64], uv[width * height / 4 + 18 * 64]),
            };
            assert_eq!(black, (128, 128));
        }
        // Identity size keeps a sharp one-pixel edge.
        let mut frame = solid(4, 2, 16, [0, 0, 0, 255]);
        frame.data[4..8].copy_from_slice(&[255, 255, 255, 255]);
        let mut out = vec![0; 12];
        bgra_to_yuv420(&frame, 4, 2, Chroma::Planar, &mut out).unwrap();
        assert_eq!(&out[..4], &[16, 235, 16, 16]);
        assert!(bgra_to_yuv420(&frame, 3, 2, Chroma::Planar, &mut out).is_err());
        assert!(bgra_to_yuv420(&frame, 4, 2, Chroma::Planar, &mut out[..11]).is_err());
    }

    /// A source of `width`x`height` with gaps between its rows, no two of which are alike.
    fn noise(width: u32, height: u32) -> RawFrame {
        let mut frame = solid(width, height, width as usize * 4 + 12, [0; 4]);
        for (index, byte) in frame.data.iter_mut().enumerate() {
            *byte = (index * 31 % 251) as u8;
        }
        frame
    }

    #[test]
    fn bands_make_one_picture() {
        assert_eq!([1, 1_300_000, 1_300_001, 9_000_000].map(|pixels| bands(pixels, 720)), [1, 1, 2, 7]);
        assert_eq!(bands(9_000_000, 64), 1);
        let frame = noise(333, 250);
        let (width, height) = (320, 180);
        for chroma in [Chroma::Interleaved, Chroma::Planar] {
            let picture = |bands| {
                let scaling = Some(Scaling::new(&frame, (240, 180), (width, height)));
                let mut out = vec![0; width * height * 3 / 2];
                Conversion { frame: &frame, scaling, width }.run(height, bands, chroma, &mut out);
                out
            };
            let one = picture(1);
            assert!([2, 3, 7].iter().all(|bands| picture(*bands) == one));
        }
    }

    #[test]
    fn unscaled_sources_take_the_direct_path_with_identical_output() {
        let (width, height) = (322, 182);
        let stride = width * 4 + 8;
        let mut frame = solid(width as u32, height as u32, stride, [0; 4]);
        for (index, byte) in frame.data.iter_mut().enumerate() {
            *byte = (index * 37 % 253) as u8;
        }
        for chroma in [Chroma::Interleaved, Chroma::Planar] {
            let mut direct = vec![0; width * height * 3 / 2];
            bgra_to_yuv420(&frame, width, height, chroma, &mut direct).unwrap();
            // The scaling path on the same 1:1 geometry.
            let scaling = Some(Scaling::new(&frame, (width, height), (width, height)));
            let mut interpolated = vec![0; width * height * 3 / 2];
            Conversion { frame: &frame, scaling, width }.run(height, 1, chroma, &mut interpolated);
            assert!(direct == interpolated);
        }
    }
}
