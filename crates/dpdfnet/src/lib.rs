// Discord Obsidian's own Rust (Apache-2.0) for DPDFNet, whose network and weights are
// Ceva's (Apache-2.0, https://github.com/ceva-ip/DPDFNet). See THIRD_PARTY_NOTICES.md.
//! "Voice Isolation": DPDFNet (`dpdfnet2_48khz_hr`), a network that keeps a voice and takes
//! everything else out, at 48 kHz in 10 ms hops, each sample 50 ms late.
//!
//! A hop's spectrum goes through two encoders (loudness over 481 bins, and the lowest 96 bins
//! as they are), each ending in two blocks that look along the frequencies and then along
//! time. From both come a gain for every bin and, for the lowest 96, a five-hop filter.
//!
//! The weights (`model/`) are half floats, in the order of the weight file of
//! https://github.com/perennialtech/DPDFNet. The ten matrices of the wide GRUs, three
//! quarters of them, are used from the executable as they are where the CPU has F16C, so
//! they take no memory of a call's own.
use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// Samples in and out per call (10 ms).
pub const HOP: usize = 480;
/// How much later a sample comes out.
pub const DELAY: usize = 2400;
const FFT: usize = 2 * HOP;
const BINS: usize = HOP + 1;
/// Bins with a filter of their own, and the hops it spans.
const LOW: usize = 96;
const TAPS: usize = 5;
/// Channels of the encoders, and the width of the wide GRUs.
const CH: usize = 64;
const WIDE: usize = 256;

static WEIGHTS: &[u8] = include_bytes!("../model/dpdfnet2_48khz_hr.f16");
/// The running means the network starts from: 481 levels in dB, then 96 magnitudes.
static MEANS: &[u8] = include_bytes!("../model/dpdfnet2_48khz_hr.norm");

/// A half float's value (none of the weights is infinite or NaN).
fn half(bits: u16) -> f32 {
    let magnitude = f32::from_bits(u32::from(bits & 0x7fff) << 13) * f32::from_bits(0x7780_0000);
    if bits & 0x8000 == 0 { magnitude } else { -magnitude }
}

fn weights(range: std::ops::Range<usize>) -> impl Iterator<Item = f32> {
    WEIGHTS.as_chunks::<2>().0[range].iter().map(|b| half(u16::from_le_bytes(*b)))
}

/// Eight numbers side by side.
type Eight = [f32; 8];

/// What the CPU can do, chosen once: the same code is compiled for each. The hot loops name
/// their vectors, because the compiler finds them in some of the copies it makes of a loop
/// and not in others, and are plain loops: a closure given to `map` or `array::from_fn` is
/// compiled without what the CPU can do, and called for every number.
trait Cpu: Copy {
    const FMA: bool;
    type V: Copy;
    fn load(from: &Eight) -> Self::V;
    fn store(v: Self::V) -> Eight;
    fn splat(x: f32) -> Self::V;
    /// `a * b + sum`.
    fn add_product(a: Self::V, b: Self::V, sum: Self::V) -> Self::V;
    fn load_half(from: &[[u8; 2]; 8]) -> Self::V;
    #[inline(always)]
    fn madd(a: f32, b: f32, sum: f32) -> f32 {
        if Self::FMA { a.mul_add(b, sum) } else { a * b + sum }
    }
}

/// Any CPU. (Every 64-bit Arm has fused multiply-add.)
#[derive(Clone, Copy)]
struct Plain;
impl Cpu for Plain {
    const FMA: bool = cfg!(target_arch = "aarch64");
    type V = Eight;
    #[inline(always)]
    fn load(from: &Eight) -> Eight {
        *from
    }
    #[inline(always)]
    fn store(v: Eight) -> Eight {
        v
    }
    #[inline(always)]
    fn splat(x: f32) -> Eight {
        [x; 8]
    }
    #[inline(always)]
    fn add_product(a: Eight, b: Eight, sum: Eight) -> Eight {
        std::array::from_fn(|i| Self::madd(a[i], b[i], sum[i]))
    }
    #[inline(always)]
    fn load_half(from: &[[u8; 2]; 8]) -> Eight {
        from.map(|b| half(u16::from_le_bytes(b)))
    }
}

/// AVX2, FMA and F16C: only used inside [`Network::run_avx2`], which requires them, so the
/// CPU has every instruction here.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
struct Avx2;
#[cfg(target_arch = "x86_64")]
impl Cpu for Avx2 {
    const FMA: bool = true;
    type V = std::arch::x86_64::__m256;
    #[inline(always)]
    fn load(from: &Eight) -> Self::V {
        // SAFETY: see above; 32 bytes are read, all of the array.
        unsafe { std::arch::x86_64::_mm256_loadu_ps(from.as_ptr()) }
    }
    #[inline(always)]
    fn store(v: Self::V) -> Eight {
        let mut out = [0.0; 8];
        // SAFETY: see above; 32 bytes are written, all of the array.
        unsafe { std::arch::x86_64::_mm256_storeu_ps(out.as_mut_ptr(), v) };
        out
    }
    #[inline(always)]
    fn splat(x: f32) -> Self::V {
        // SAFETY: see above.
        unsafe { std::arch::x86_64::_mm256_set1_ps(x) }
    }
    #[inline(always)]
    fn add_product(a: Self::V, b: Self::V, sum: Self::V) -> Self::V {
        // SAFETY: see above.
        unsafe { std::arch::x86_64::_mm256_fmadd_ps(a, b, sum) }
    }
    #[inline(always)]
    fn load_half(from: &[[u8; 2]; 8]) -> Self::V {
        use std::arch::x86_64::{_mm_loadu_si128, _mm256_cvtph_ps};
        // SAFETY: see above; 16 bytes are read, all of the array.
        unsafe { _mm256_cvtph_ps(_mm_loadu_si128(from.as_ptr().cast())) }
    }
}

/// `R` rows of `8 * N` columns of `x · w`. Row `r` of `x` starts at `r * ldx`, row `i` of `w`
/// at `i * ldw`.
#[inline(always)]
fn tile<C: Cpu, const R: usize, const N: usize>(k: usize, x: &[f32], ldx: usize, w: &[f32], ldw: usize) -> [[Eight; N]; R] {
    assert!(x.len() >= (R - 1) * ldx + k);
    let mut sum = [[C::splat(0.0); N]; R];
    for (i, w) in w.chunks(ldw).take(k).enumerate() {
        let w = w.as_chunks::<8>().0.first_chunk::<N>().expect("a whole tile");
        let mut row = [C::splat(0.0); N];
        for n in 0..N {
            row[n] = C::load(&w[n]);
        }
        for r in 0..R {
            let x = C::splat(x[r * ldx + i]);
            for n in 0..N {
                sum[r][n] = C::add_product(x, row[n], sum[r][n]);
            }
        }
    }
    let mut out = [[[0.0; 8]; N]; R];
    for r in 0..R {
        for n in 0..N {
            out[r][n] = C::store(sum[r][n]);
        }
    }
    out
}

/// `out = sum + bias`, from column `c` on.
#[inline(always)]
fn put(out: &mut [f32], bias: &[f32], sum: &[f32], c: usize) {
    for ((out, sum), bias) in out[c..].iter_mut().zip(sum).zip(&bias[c..]) {
        *out = sum + bias;
    }
}

/// `out[r] = x[r] · w + bias` for rows of `k` in and `n` out; `w` has `k` rows of `n`.
#[inline(always)]
fn dense<C: Cpu>(k: usize, n: usize, x: &[f32], w: &[f32], bias: &[f32], out: &mut [f32]) {
    let whole = n - n % 16;
    let rows = x.len() / k;
    // One row alone goes 64 columns at a time: eight sums side by side keep the CPU busy.
    if rows == 1 && n.is_multiple_of(64) {
        for c in (0..n).step_by(64) {
            put(out, bias, tile::<C, 1, 8>(k, x, k, &w[c..], n)[0].as_flattened(), c);
        }
        return;
    }
    for c in (0..whole).step_by(16) {
        let mut r = 0;
        while r + 4 <= rows {
            for (i, sum) in tile::<C, 4, 2>(k, &x[r * k..], k, &w[c..], n).iter().enumerate() {
                put(&mut out[(r + i) * n..], bias, sum.as_flattened(), c);
            }
            r += 4;
        }
        while r < rows {
            put(&mut out[r * n..], bias, tile::<C, 1, 2>(k, &x[r * k..], k, &w[c..], n)[0].as_flattened(), c);
            r += 1;
        }
    }
    if whole == n {
        return;
    }
    for (x, out) in x.chunks_exact(k).zip(out.chunks_exact_mut(n)) {
        let out = &mut out[whole..];
        out.fill(0.0);
        for (x, w) in x.iter().zip(w.chunks_exact(n)) {
            for (out, w) in out.iter_mut().zip(&w[whole..]) {
                *out = C::madd(*x, *w, *out);
            }
        }
        for (out, bias) in out.iter_mut().zip(&bias[whole..]) {
            *out += bias;
        }
    }
}

/// Every group of `k` numbers through a matrix of its own, to `n`.
#[inline(always)]
fn grouped<C: Cpu>(k: usize, n: usize, x: &[f32], w: &[f32], bias: &[f32], out: &mut [f32]) {
    for (((x, w), bias), out) in x.chunks_exact(k).zip(w.chunks_exact(k * n)).zip(bias.chunks_exact(n)).zip(out.chunks_exact_mut(n)) {
        dense::<C>(k, n, x, w, bias, out);
    }
}

#[inline(always)]
fn relu(x: &mut [f32]) {
    for x in x {
        *x = if *x > 0.0 { *x } else { 0.0 };
    }
}

/// 64 channels to 64 at every one of `width` frequencies, then what is above zero. `w` is
/// one row per channel out.
#[inline(always)]
fn mix<C: Cpu>(width: usize, x: &[f32], w: &[f32], bias: &[f32], out: &mut [f32]) {
    for c in (0..width).step_by(16) {
        // (40 frequencies: the last tile overlaps the one before.)
        let c = c.min(width - 16);
        for o in (0..CH).step_by(4) {
            for (r, sum) in tile::<C, 4, 2>(CH, &w[o * CH..], CH, &x[c..], width).iter().enumerate() {
                for (out, sum) in out[(o + r) * width + c..][..16].iter_mut().zip(sum.as_flattened()) {
                    let y = sum + bias[o + r];
                    *out = if y > 0.0 { y } else { 0.0 };
                }
            }
        }
    }
}

/// Each of 64 channels with three weights of its own along the frequencies, every `STEP`th.
#[inline(always)]
fn along<C: Cpu, const STEP: usize>(width: usize, x: &[f32], w: &[f32], out: &mut [f32]) {
    let wide = width / STEP;
    let mut padded = [0.0; HOP + 2];
    for ((x, w), out) in x.chunks_exact(width).zip(w.as_chunks::<3>().0).zip(out.chunks_exact_mut(wide)) {
        padded[1..=width].copy_from_slice(x);
        padded[width + 1] = 0.0;
        for (o, out) in out.iter_mut().enumerate() {
            let x: &[f32; 3] = padded[o * STEP..].first_chunk().expect("within the padding");
            *out = C::madd(w[2], x[2], C::madd(w[1], x[1], w[0] * x[0]));
        }
    }
}

/// The last three hops of one channel through 3x3 weights per channel out.
#[inline(always)]
fn begin<C: Cpu>(width: usize, hops: [&[f32]; 3], w: &[f32], out: &mut [f32]) {
    let mut padded = [[0.0; HOP + 2]; 3];
    for (padded, hop) in padded.iter_mut().zip(hops) {
        padded[1..=width].copy_from_slice(&hop[..width]);
    }
    for (w, out) in w.as_chunks::<9>().0.iter().zip(out.chunks_exact_mut(width)) {
        out.fill(0.0);
        for (row, w) in padded.iter().zip(w.as_chunks::<3>().0) {
            let shifted = row.iter().zip(&row[1..]).zip(&row[2..]);
            for (out, ((a, b), c)) in out.iter_mut().zip(shifted) {
                *out = C::madd(w[2], *c, C::madd(w[1], *b, C::madd(w[0], *a, *out)));
            }
        }
    }
}

/// e^x to about seven digits, without branches so that it runs eight at a time.
#[inline(always)]
fn exp<C: Cpu>(x: f32) -> f32 {
    // Adding this leaves the whole number in the lowest bits.
    const WHOLE: f32 = 12_582_912.0;
    let x = x.clamp(-87.0, 88.0);
    let n = x * std::f32::consts::LOG2_E + WHOLE;
    let scale = f32::from_bits((n.to_bits() << 23).wrapping_add(0x3f80_0000));
    let n = n - WHOLE;
    let f = C::madd(n, 2.121_944_4e-4, C::madd(n, -0.693_359_4, x));
    let mut p = 1.987_569_1e-4;
    for c in [1.398_199_9e-3, 8.333_452e-3, 4.166_579_6e-2, 0.166_666_65, 0.5, 1.0, 1.0] {
        p = C::madd(p, f, c);
    }
    p * scale
}
#[inline(always)]
fn sigmoid<C: Cpu>(x: f32) -> f32 {
    1.0 / (1.0 + exp::<C>(-x))
}
#[inline(always)]
fn tanh<C: Cpu>(x: f32) -> f32 {
    2.0 * sigmoid::<C>(2.0 * x) - 1.0
}

/// A GRU's step: `x` and `h` are its input's and its state's projections, each the reset
/// gate's, the update gate's and the candidate's share one after the other.
#[inline(always)]
fn step<C: Cpu, const N: usize>(x: &[f32], h: &[f32], state: &mut [f32]) {
    let (x, h) = (x.as_chunks::<8>().0, h.as_chunks::<8>().0);
    let share = N / 8;
    for (i, state) in state.as_chunks_mut::<8>().0.iter_mut().enumerate().take(share) {
        let (xr, xu, xc) = (x[i], x[share + i], x[2 * share + i]);
        let (hr, hu, hc) = (h[i], h[share + i], h[2 * share + i]);
        let (mut reset, mut update, mut new) = ([0.0; 8], [0.0; 8], [0.0; 8]);
        for j in 0..8 {
            reset[j] = sigmoid::<C>(xr[j] + hr[j]);
        }
        for j in 0..8 {
            update[j] = sigmoid::<C>(xu[j] + hu[j]);
        }
        for j in 0..8 {
            new[j] = tanh::<C>(C::madd(reset[j], hc[j], xc[j]));
        }
        for j in 0..8 {
            state[j] = C::madd(update[j], state[j] - new[j], new[j]);
        }
    }
}

/// `skip` plus `x` with each row of 64 brought to mean 0 and variance 1, scaled and offset.
#[inline(always)]
fn norm_onto<C: Cpu>(x: &mut [f32], skip: &[f32], scale: &[f32], offset: &[f32]) {
    let (scale, offset): (&[f32; CH], &[f32; CH]) = (scale.first_chunk().unwrap(), offset.first_chunk().unwrap());
    for (row, skip) in x.as_chunks_mut::<CH>().0.iter_mut().zip(skip.as_chunks::<CH>().0) {
        // Eight sums side by side.
        let mut sums = [0.0; 8];
        for part in row.as_chunks::<8>().0 {
            for (sum, x) in sums.iter_mut().zip(part) {
                *sum += x;
            }
        }
        let mean = sums.iter().sum::<f32>() / CH as f32;
        let mut sums = [0.0; 8];
        for part in row.as_chunks::<8>().0 {
            for (sum, x) in sums.iter_mut().zip(part) {
                *sum = C::madd(x - mean, x - mean, *sum);
            }
        }
        let unit = 1.0 / (sums.iter().sum::<f32>() / CH as f32 + 1e-5).sqrt();
        for i in 0..CH {
            row[i] = C::madd((row[i] - mean) * unit, scale[i], skip[i] + offset[i]);
        }
    }
}

/// A 256x768 matrix, 64 columns after another: half floats from the executable, or whole ones
/// where the CPU has no instruction for those.
enum Wide {
    Half(&'static [[u8; 2]]),
    Full(Vec<f32>),
}
impl Wide {
    #[inline(always)]
    fn times<C: Cpu>(&self, x: &[f32; WIDE], bias: &[f32], out: &mut [f32; 3 * WIDE]) {
        for (t, (out, bias)) in out.as_chunks_mut::<64>().0.iter_mut().zip(bias.as_chunks::<64>().0).enumerate() {
            let tile = t * WIDE * 64..(t + 1) * WIDE * 64;
            let bias = bias.as_chunks::<8>().0;
            let mut sum = [C::splat(0.0); 8];
            for (sum, bias) in sum.iter_mut().zip(bias) {
                *sum = C::load(bias);
            }
            match self {
                Wide::Half(w) => {
                    for (x, w) in x.iter().zip(w[tile].as_chunks::<8>().0.as_chunks::<8>().0) {
                        let x = C::splat(*x);
                        for (sum, w) in sum.iter_mut().zip(w) {
                            *sum = C::add_product(x, C::load_half(w), *sum);
                        }
                    }
                }
                Wide::Full(w) => {
                    for (x, w) in x.iter().zip(w[tile].as_chunks::<8>().0.as_chunks::<8>().0) {
                        let x = C::splat(*x);
                        for (sum, w) in sum.iter_mut().zip(w) {
                            *sum = C::add_product(x, C::load(w), *sum);
                        }
                    }
                }
            }
            for (out, sum) in out.as_chunks_mut::<8>().0.iter_mut().zip(sum) {
                *out = C::store(sum);
            }
        }
    }
}

/// Weights of one time-and-frequency block, and where the file's parts start.
const BLOCK: usize = 87_552;
const LOUD_BLOCKS: usize = 245_256;
const LOW_BLOCKS: usize = LOUD_BLOCKS + 2 * BLOCK + 2 * CH * CH;
/// The wide GRUs' matrices start here, with the last few small ones between and after them.
const TAIL: usize = LOW_BLOCKS + 2 * BLOCK;
const MATRIX: usize = WIDE * 3 * WIDE;

struct WideGru {
    input: Wide,
    recurrent: Wide,
    bias: Vec<f32>,
    state: [f32; WIDE],
}
impl WideGru {
    fn new(at: usize, bias: usize, expand: bool) -> Self {
        let matrix = |at: usize| {
            let range = at..at + MATRIX;
            if expand { Wide::Full(weights(range).collect()) } else { Wide::Half(&WEIGHTS.as_chunks::<2>().0[range]) }
        };
        Self {
            input: matrix(TAIL + at),
            recurrent: matrix(TAIL + at + MATRIX),
            bias: weights(bias..bias + 6 * WIDE).collect(),
            state: [0.0; WIDE],
        }
    }
    #[inline(always)]
    fn run<C: Cpu>(&mut self, x: &[f32; WIDE]) {
        let (mut a, mut b) = ([0.0; 3 * WIDE], [0.0; 3 * WIDE]);
        self.input.times::<C>(x, &self.bias[..3 * WIDE], &mut a);
        self.recurrent.times::<C>(&self.state, &self.bias[3 * WIDE..], &mut b);
        step::<C, WIDE>(&a, &b, &mut self.state);
    }
}

/// Along the frequencies in both directions, then each frequency along time.
/// `x`: `F` rows of 64.
#[inline(always)]
fn block<C: Cpu, const F: usize>(w: &[f32], x: &mut [[f32; CH]; F], state: &mut [[f32; CH]; F]) {
    let w = |start: usize, length: usize| &w[start..start + length];
    let mut both = [[0.0f32; 2 * CH]; F];
    let mut a = [[0.0f32; 3 * CH]; F];
    let mut b = [[0.0f32; 3 * CH]; F];
    let mut mid = [[0.0f32; CH]; F];
    for way in 0..2 {
        let bias = 49_152 + way * 384;
        dense::<C>(CH, 3 * CH, x.as_flattened(), w(way * 12_288, 12_288), w(bias, 192), a.as_flattened_mut());
        let mut h = [0.0; CH];
        for i in 0..F {
            let f = if way == 0 { i } else { F - 1 - i };
            let mut p = [0.0; 3 * CH];
            dense::<C>(CH, 3 * CH, &h, w(24_576 + way * 12_288, 12_288), w(bias + 192, 192), &mut p);
            step::<C, CH>(&a[f], &p, &mut h);
            both[f][way * CH..][..CH].copy_from_slice(&h);
        }
    }
    dense::<C>(2 * CH, CH, both.as_flattened(), w(49_920, 8192), w(58_112, 64), mid.as_flattened_mut());
    norm_onto::<C>(mid.as_flattened_mut(), x.as_flattened(), w(58_176, 64), w(58_240, 64));
    dense::<C>(CH, 3 * CH, mid.as_flattened(), w(58_304, 12_288), w(82_880, 192), a.as_flattened_mut());
    dense::<C>(CH, 3 * CH, state.as_flattened(), w(70_592, 12_288), w(83_072, 192), b.as_flattened_mut());
    for f in 0..F {
        step::<C, CH>(&a[f], &b[f], &mut state[f]);
    }
    dense::<C>(CH, CH, state.as_flattened(), w(83_264, 4096), w(87_360, 64), x.as_flattened_mut());
    norm_onto::<C>(x.as_flattened_mut(), mid.as_flattened(), w(87_424, 64), w(87_488, 64));
}

/// `x`'s rows of `cols` turned into columns.
#[inline(always)]
fn turn(cols: usize, x: &[f32], out: &mut [f32]) {
    let rows = x.len() / cols;
    for (r, row) in x.chunks_exact(cols).enumerate() {
        for (c, x) in row.iter().enumerate() {
            out[c * rows + r] = *x;
        }
    }
}

/// The network and its state for one voice.
struct Network {
    #[cfg(target_arch = "x86_64")]
    avx2: bool,
    /// The file's weights up to [`TAIL`].
    small: Vec<f32>,
    /// `mix`'s eight matrices, a row per channel out (the file has a row per channel in).
    mixes: Vec<f32>,
    /// What turns ten features of a low bin into its filter's ten numbers.
    ten: Vec<f32>,
    /// The encoder's, two for the gains, two for the filter.
    wide: [WideGru; 5],
    /// What the levels (dB) and the lowest bins' magnitudes have been lately.
    levels: Vec<f32>,
    magnitudes: Vec<f32>,
    /// The last three hops' levels, and the real and imaginary parts of the lowest bins.
    loud: Vec<[f32; BINS]>,
    low: Vec<[[f32; LOW]; 2]>,
    loud_state: Vec<[[f32; CH]; 40]>,
    low_state: Vec<[[f32; CH]; 48]>,
    /// The low encoder's first features over [`TAPS`] hops, a ring; `newest` is the last.
    features: Vec<[[f32; LOW]; CH]>,
    newest: usize,
    /// Spectra waiting for their gains, then for their filter, oldest first.
    waiting: Vec<[Complex32; BINS]>,
    masked: Vec<[Complex32; BINS]>,
    filters: Vec<[[Complex32; TAPS]; LOW]>,
    work: Work,
}
/// Room for one hop's numbers, so that a hop allocates nothing.
struct Work {
    /// The loudness encoder's features at 480, 160, 80 and 40 frequencies.
    skips: [Vec<f32>; 4],
    a: Vec<f32>,
    b: Vec<f32>,
}

impl Network {
    fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        let avx2 = is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") && is_x86_feature_detected!("f16c");
        #[cfg(not(target_arch = "x86_64"))]
        let avx2 = false;
        Self::for_cpu(avx2)
    }

    fn for_cpu(avx2: bool) -> Self {
        let low_mix = LOW_BLOCKS - 2 * CH * CH;
        let mut mixes = vec![0.0; 8 * CH * CH];
        for (i, mix) in mixes.as_chunks_mut::<{ CH * CH }>().0.iter_mut().enumerate() {
            let at = match i {
                0..3 => 232_968 + i * CH * CH,
                3..5 => low_mix + (i - 3) * CH * CH,
                _ => TAIL + 1_179_856 + (i - 5) * CH * CH,
            };
            turn(CH, &weights(at..at + CH * CH).collect::<Vec<_>>(), mix);
        }
        let mut means = MEANS.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b));
        let none = Complex32::default();
        Self {
            #[cfg(target_arch = "x86_64")]
            avx2,
            small: weights(0..TAIL).collect(),
            mixes,
            ten: weights(TAIL + 1_978_624..TAIL + 1_978_724).collect(),
            wide: [(48, 109_136), (393_312, 127_824), (786_528, 129_360), (1_192_176, 202_704), (1_585_392, 204_240)]
                .map(|(at, bias)| WideGru::new(at, bias, !avx2)),
            levels: means.by_ref().take(BINS).collect(),
            magnitudes: means.collect(),
            loud: vec![[0.0; BINS]; 3],
            low: vec![[[0.0; LOW]; 2]; 3],
            loud_state: vec![[[0.0; CH]; 40]; 2],
            low_state: vec![[[0.0; CH]; 48]; 2],
            features: vec![[[0.0; LOW]; CH]; TAPS],
            newest: 0,
            waiting: vec![[none; BINS]; 3],
            masked: vec![[none; BINS]; TAPS],
            filters: vec![[[none; TAPS]; LOW]; 3],
            work: Work { skips: [480, 160, 80, 40].map(|n| vec![0.0; CH * n]), a: vec![0.0; CH * 480], b: vec![0.0; CH * 480] },
        }
    }

    /// Takes one hop's spectrum (of its 960 samples, divided by 960) and leaves the one
    /// four hops before it, cleaned.
    fn process(&mut self, spectrum: &mut [Complex32; BINS]) {
        #[cfg(target_arch = "x86_64")]
        if self.avx2 {
            // SAFETY: the CPU has all three (`Network::new`).
            return unsafe { self.run_avx2(spectrum) };
        }
        self.run::<Plain>(spectrum);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma,f16c")]
    fn run_avx2(&mut self, spectrum: &mut [Complex32; BINS]) {
        self.run::<Avx2>(spectrum);
    }

    #[inline(always)]
    fn run<C: Cpu>(&mut self, spectrum: &mut [Complex32; BINS]) {
        self.normalize(spectrum);
        let mut both = [0.0; 1024];
        let (loud, low) = both.split_at_mut(512);
        self.encode_loud::<C>(loud);
        self.encode_low::<C>(low);
        let w = |start: usize, length: usize| &self.small[start..start + length];
        let mut x = [0.0; WIDE];
        grouped::<C>(64, 16, &both, w(92_496, 16_384), w(108_880, 256), &mut x);
        relu(&mut x);
        self.wide[0].run::<C>(&x);
        let mut combined = [0.0; 512];
        grouped::<C>(16, 32, &self.wide[0].state, w(110_672, 8192), w(118_864, 512), &mut combined);
        relu(&mut combined);
        self.filters.copy_within(1.., 0);
        self.filter::<C>(&combined);
        let gains = self.gains::<C>(&combined);

        self.waiting.copy_within(1.., 0);
        self.waiting[2] = *spectrum;
        self.masked.copy_within(1.., 0);
        for ((masked, waiting), gain) in self.masked[TAPS - 1].iter_mut().zip(&self.waiting[0]).zip(&gains) {
            *masked = waiting * gain;
        }
        *spectrum = self.masked[2];
        for (bin, taps) in self.filters[0].iter().enumerate() {
            spectrum[bin] = taps.iter().zip(&self.masked).map(|(tap, hop)| tap * hop[bin]).sum();
        }
    }

    /// The hop's levels and lowest bins, against what they have been lately.
    #[inline(always)]
    fn normalize(&mut self, spectrum: &[Complex32; BINS]) {
        const KEEP: f32 = 0.98;
        self.loud.copy_within(1.., 0);
        self.low.copy_within(1.., 0);
        for (i, bin) in spectrum.iter().enumerate() {
            let magnitude = bin.norm_sqr().sqrt();
            let level = 10.0 * (magnitude + 1e-10).log10();
            self.levels[i] = self.levels[i] * KEEP + level * (1.0 - KEEP);
            self.loud[2][i] = (level - self.levels[i]) / self.small[232_472 + i];
            if i < LOW {
                self.magnitudes[i] = self.magnitudes[i] * KEEP + magnitude * (1.0 - KEEP);
                let unit = 1.0 / (self.magnitudes[i] + 1e-12).sqrt();
                self.low[2][0][i] = bin.re * unit;
                self.low[2][1][i] = bin.im * unit;
            }
        }
    }

    /// Levels to 512 numbers, with the features on the way kept for [`Network::gains`].
    #[inline(always)]
    fn encode_loud<C: Cpu>(&mut self, out: &mut [f32]) {
        let w = |start: usize, length: usize| &self.small[start..start + length];
        let Work { skips, a, .. } = &mut self.work;
        begin::<C>(480, [&self.loud[0], &self.loud[1], &self.loud[2]], w(230_544, 576), &mut skips[0]);
        for (row, bias) in skips[0].as_chunks_mut::<480>().0.iter_mut().zip(w(231_120, 64)) {
            for x in row.iter_mut() {
                *x = (*x + bias).max(0.0);
            }
        }
        for (i, (width, at)) in [(480, 16), (160, 208), (80, 400)].into_iter().enumerate() {
            let (from, to) = skips.split_at_mut(i + 1);
            let (from, to) = (&from[i], &mut to[0]);
            let next = to.len() / CH;
            if i == 0 {
                along::<C, 3>(width, from, w(at, 192), &mut a[..CH * next]);
            } else {
                along::<C, 2>(width, from, w(at, 192), &mut a[..CH * next]);
            }
            mix::<C>(next, &a[..CH * next], &self.mixes[i * CH * CH..], w(231_184 + i * CH, CH), to);
        }
        let mut x = [[0.0; CH]; 40];
        turn(40, &skips[3], x.as_flattened_mut());
        for (i, state) in self.loud_state.iter_mut().enumerate() {
            block::<C, 40>(w(LOUD_BLOCKS + i * BLOCK, BLOCK), &mut x, state);
        }
        grouped::<C>(80, 16, x.as_flattened(), w(1360, 40_960), w(42_320, 512), out);
        relu(out);
    }

    /// The lowest bins to 512 numbers, with their first features kept for
    /// [`Network::filter`].
    #[inline(always)]
    fn encode_low<C: Cpu>(&mut self, out: &mut [f32]) {
        let w = |start: usize, length: usize| &self.small[start..start + length];
        let Work { a, b, .. } = &mut self.work;
        for part in 0..2 {
            let hops = [0, 1, 2].map(|hop| &self.low[hop][part][..]);
            begin::<C>(LOW, hops, w(592 + part * 288, 288), &mut a[part * 32 * LOW..][..32 * LOW]);
        }
        self.newest = (self.newest + 1) % TAPS;
        let features = self.features[self.newest].as_flattened_mut();
        mix::<C>(LOW, &a[..CH * LOW], &self.mixes[3 * CH * CH..], w(231_376, CH), features);
        along::<C, 2>(LOW, features, w(1168, 192), &mut a[..CH * 48]);
        mix::<C>(48, &a[..CH * 48], &self.mixes[4 * CH * CH..], w(231_440, CH), &mut b[..CH * 48]);
        let mut x = [[0.0; CH]; 48];
        turn(48, &b[..CH * 48], x.as_flattened_mut());
        for (i, state) in self.low_state.iter_mut().enumerate() {
            block::<C, 48>(w(LOW_BLOCKS + i * BLOCK, BLOCK), &mut x, state);
        }
        grouped::<C>(96, 16, x.as_flattened(), w(42_832, 49_152), w(91_984, 512), out);
        relu(out);
    }

    /// Every bin's gain, for the hop two before this one.
    #[inline(always)]
    fn gains<C: Cpu>(&mut self, combined: &[f32; 512]) -> [f32; BINS] {
        let w = |start: usize, length: usize| &self.small[start..start + length];
        let Work { skips, a, b } = &mut self.work;
        let mut x = [0.0; WIDE];
        grouped::<C>(32, 16, combined, w(119_376, 8192), w(127_568, 256), &mut x);
        relu(&mut x);
        self.wide[1].run::<C>(&x);
        x = self.wide[1].state;
        self.wide[2].run::<C>(&x);
        let mut wider = [0.0; 512];
        grouped::<C>(16, 32, &self.wide[2].state, w(130_896, 8192), w(139_088, 512), &mut wider);
        relu(&mut wider);
        grouped::<C>(16, 80, &wider, w(140_944, 40_960), w(181_904, 2560), &mut a[..CH * 40]);
        relu(&mut a[..CH * 40]);
        turn(CH, &a[..CH * 40], &mut b[..CH * 40]);

        // Up to 480 frequencies again, with the encoder's features added at each size.
        const UP: [(usize, usize, usize, usize); 4] =
            [(40, 231_504, 139_600, 2), (80, 231_696, 139_984, 2), (160, 231_888, 140_368, 3), (480, 232_080, 0, 0)];
        for (stage, (width, scales, kernels, pieces)) in UP.into_iter().enumerate() {
            let size = CH * width;
            let (scales, offsets) = (w(scales, CH), w(scales + CH, CH));
            let rows = a[..size].chunks_exact_mut(width).zip(b[..size].chunks_exact(width)).zip(skips[3 - stage].chunks_exact(width));
            for (((a, b), skip), (scale, offset)) in rows.zip(scales.iter().zip(offsets)) {
                for ((a, b), skip) in a.iter_mut().zip(b).zip(skip) {
                    *a = C::madd(*skip, *scale, *offset).max(0.0) + b;
                }
            }
            if pieces == 0 {
                break;
            }
            // Each frequency becomes `pieces`, from as many sets of weights.
            for (piece, b) in b.chunks_exact_mut(size).take(pieces).enumerate() {
                along::<C, 1>(width, &a[..size], w(kernels + piece * 192, 192), b);
            }
            let wide = width * pieces;
            for (c, row) in a[..size * pieces].chunks_exact_mut(wide).enumerate() {
                for (piece, b) in b.chunks_exact(size).take(pieces).enumerate() {
                    for (i, x) in b[c * width..][..width].iter().enumerate() {
                        row[i * pieces + piece] = *x;
                    }
                }
            }
            mix::<C>(wide, &a[..size * pieces], &self.mixes[(5 + stage) * CH * CH..], w(231_632 + stage * 192, CH), &mut b[..size * pieces]);
        }
        let mut gains = [w(232_400, 1)[0]; BINS];
        let mut padded = [0.0; 482];
        for (row, w) in a.as_chunks::<480>().0.iter().zip(w(232_208, 192).as_chunks::<3>().0) {
            padded[1..=480].copy_from_slice(row);
            for (gain, x) in gains.iter_mut().zip(padded.windows(3)) {
                *gain = C::madd(w[2], x[2], C::madd(w[1], x[1], C::madd(w[0], x[0], *gain)));
            }
        }
        for gain in &mut gains {
            *gain = sigmoid::<C>(*gain);
        }
        gains[480] = gains[478];
        gains
    }

    /// The lowest bins' filter, for the masked hop two before the last.
    #[inline(always)]
    fn filter<C: Cpu>(&mut self, combined: &[f32; 512]) {
        let w = |start: usize, length: usize| &self.small[start..start + length];
        let mut x = [0.0; WIDE];
        grouped::<C>(64, 32, combined, w(186_064, 16_384), w(202_448, 256), &mut x);
        relu(&mut x);
        self.wide[3].run::<C>(&x);
        x = self.wide[3].state;
        self.wide[4].run::<C>(&x);
        grouped::<C>(32, 16, combined, w(205_776, 8192), w(213_968, 256), &mut x);
        for (x, state) in x.iter_mut().zip(&self.wide[4].state) {
            *x += state;
        }
        let mut coefficients = [0.0; 2 * TAPS * LOW];
        grouped::<C>(16, 60, &x, w(214_224, 15_360), w(229_584, 960), &mut coefficients);

        // Ten sums over the last hops' features, five from each half of the channels.
        let mut sums = [[0.0; LOW]; 2 * TAPS];
        for (i, sum) in sums.iter_mut().enumerate() {
            let w = w(184_464 + i * 160, 160).as_chunks::<TAPS>().0;
            for (c, w) in w.iter().enumerate() {
                for (t, w) in w.iter().enumerate() {
                    let hop = &self.features[(self.newest + 1 + t) % TAPS][i / TAPS * 32 + c];
                    for (sum, x) in sum.iter_mut().zip(hop) {
                        *sum = C::madd(*w, *x, *sum);
                    }
                }
            }
        }
        let mut by_bin = [0.0; 2 * TAPS * LOW];
        turn(LOW, sums.as_flattened(), &mut by_bin);
        let mut added = [0.0; 2 * TAPS * LOW];
        dense::<C>(10, 10, &by_bin, &self.ten, w(232_408, 10), &mut added);
        relu(&mut added);
        for (x, added) in coefficients.iter_mut().zip(&added) {
            *x = tanh::<C>(*x) + added;
        }
        let numbers = coefficients.as_chunks::<2>().0;
        for (tap, [re, im]) in self.filters[2].as_flattened_mut().iter_mut().zip(numbers) {
            *tap = Complex32::new(*re, *im);
        }
    }
}

/// Voice Isolation for one microphone.
pub struct Denoiser {
    network: Network,
    window: Vec<f32>,
    forward: Arc<dyn RealToComplex<f32>>,
    backward: Arc<dyn ComplexToReal<f32>>,
    scratch: Vec<Complex32>,
    /// The hop before, as it came in, and the second half of the last one that went out.
    before: [f32; HOP],
    rest: [f32; HOP],
}

impl Default for Denoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl Denoiser {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::new();
        let (forward, backward) = (planner.plan_fft_forward(FFT), planner.plan_fft_inverse(FFT));
        let window = (0..FFT)
            .map(|i| {
                let half = (std::f32::consts::PI * (i as f32 + 0.5) / FFT as f32).sin();
                (std::f32::consts::FRAC_PI_2 * half * half).sin()
            })
            .collect();
        let scratch = vec![Complex32::default(); forward.get_scratch_len().max(backward.get_scratch_len())];
        Self { network: Network::new(), window, forward, backward, scratch, before: [0.0; HOP], rest: [0.0; HOP] }
    }

    /// The next 10 ms in place: what comes out is from [`DELAY`] samples before. A sample
    /// that isn't a number would stay in the network's state for good, so it counts as
    /// silence; what comes out is within full scale.
    pub fn process(&mut self, hop: &mut [f32; HOP]) {
        for sample in hop.iter_mut() {
            *sample = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
        }
        let mut samples = [0.0; FFT];
        for ((sample, x), window) in samples.iter_mut().zip(self.before.iter().chain(hop.iter())).zip(&self.window) {
            *sample = x * window;
        }
        self.before = *hop;
        let mut spectrum = [Complex32::default(); BINS];
        // (Only buffers of the wrong length fail, and these are fixed.)
        let _ = self.forward.process_with_scratch(&mut samples, &mut spectrum, &mut self.scratch);
        for bin in &mut spectrum {
            *bin /= FFT as f32;
        }
        self.network.process(&mut spectrum);
        // A real sound has no imaginary part there, and realfft refuses one.
        spectrum[0].im = 0.0;
        spectrum[BINS - 1].im = 0.0;
        let _ = self.backward.process_with_scratch(&mut spectrum, &mut samples, &mut self.scratch);
        for (i, out) in hop.iter_mut().enumerate() {
            let sample = self.rest[i] + samples[i] * self.window[i];
            *out = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
            self.rest[i] = samples[HOP + i] * self.window[HOP + i];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same sound through both kinds of code: what a CPU without AVX2 (or an Arm one)
    /// runs gives the same result.
    #[test]
    fn every_cpu_gives_the_same_sound() {
        let mut networks = [Network::new(), Network::for_cpu(false)];
        let mut seed = 1u32;
        for hop in 0..12 {
            let input: [Complex32; BINS] = std::array::from_fn(|bin| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let phase = seed as f32 / u32::MAX as f32 * std::f32::consts::TAU;
                Complex32::from_polar(0.01 / (1.0 + bin as f32 * 0.1), phase)
            });
            let [a, b] = networks.each_mut().map(|network| {
                let mut spectrum = input;
                network.process(&mut spectrum);
                spectrum
            });
            let off = a.iter().zip(&b).map(|(a, b)| (a - b).norm()).fold(0.0, f32::max);
            assert!(off < 1e-5, "hop {hop}: {off}");
        }
    }

    /// 10 ms at a time: `cargo test -p dpdfnet --release -- --ignored --nocapture denoise_cost`.
    #[test]
    #[ignore]
    fn denoise_cost() {
        let mut denoiser = Denoiser::new();
        let start = std::time::Instant::now();
        for hop in 0..1000 {
            let mut hop: [f32; HOP] = std::array::from_fn(|i| ((hop * HOP + i) as f32 * 0.05).sin() * 0.2);
            denoiser.process(&mut hop);
        }
        let each = start.elapsed() / 1000;
        println!("DPDFNet: {each:?} per 10 ms = {:.1}% of one core", each.as_secs_f64() * 1e4);
    }
}
