//! Which language a message is in, the way Firefox Translations tells:
//! fastText's language identification model (`lid.176.ftz`, 176
//! languages, CC BY-SA 3.0), read and run here. Only what a prediction
//! needs: the dictionary, the (quantized) word and character n-gram
//! vectors, and the output layer over the languages.
//!
//! The steps are fastText's own (`Dictionary::getLine`, `computeSubwords`,
//! `Model::predict`), hashes and rounding included, so the answers are
//! the ones Firefox gets. A model takes ~1 MB of RAM; fastText's own
//! loader reserves a 120 MB word table.

use std::collections::HashMap;

const MAGIC: i32 = 793_712_314;
/// Product quantization's codebook size (8-bit codes).
const KSUB: usize = 256;
const EOS: &str = "</s>";
const LABEL: &[u8] = b"__label__";
/// fastText's count for a tree node not built yet.
const UNBUILT: i64 = 1_000_000_000_000_000;
/// Far above any real model's character n-gram length (fastText's default
/// is 6) or word n-grams: a damaged file can't make predicting slow.
const MAX_NGRAM: usize = 16;

/// A loaded model.
pub struct LangId {
    dim: usize,
    minn: usize,
    maxn: usize,
    bucket: u32,
    word_ngrams: usize,
    nwords: i32,
    /// Every word and label, to its id.
    ids: HashMap<Box<[u8]>, i32>,
    /// The labels' names ("de" for `__label__de`), in id order.
    labels: Vec<Box<str>>,
    /// Which n-gram buckets were kept (`None`: all; empty: none).
    pruned: Option<HashMap<i32, i32>>,
    input: Matrix,
    output: Matrix,
    loss: Loss,
}

enum Loss {
    /// Hierarchical softmax over a Huffman tree of the labels.
    Tree(Vec<Node>),
    Softmax,
    /// One-vs-all (and negative sampling): a sigmoid each.
    Sigmoid,
}

#[derive(Clone, Copy)]
struct Node {
    left: i32,
    right: i32,
    count: i64,
}

enum Matrix {
    Dense { rows: usize, data: Vec<f32> },
    Quantized { rows: usize, pq: Quantizer, codes: Vec<u8>, norms: Option<(Vec<u8>, Quantizer)> },
}

struct Quantizer {
    nsubq: usize,
    dsub: usize,
    lastdsub: usize,
    centroids: Vec<f32>,
}

impl Quantizer {
    fn read(r: &mut Reader, dim: usize) -> Result<Self, String> {
        let qdim = r.count()?;
        let (nsubq, dsub, lastdsub) = (r.count()?, r.count()?, r.count()?);
        if qdim != dim || nsubq == 0 || dsub == 0 || lastdsub == 0 || (nsubq - 1) * dsub + lastdsub != dim {
            return Err("its quantizer doesn't fit".into());
        }
        Ok(Self { nsubq, dsub, lastdsub, centroids: r.floats(dim * KSUB)? })
    }

    /// Sub-quantizer `m`'s centroid `i` (fastText's `get_centroids`).
    fn centroid(&self, m: usize, i: u8) -> &[f32] {
        let i = i as usize;
        let (start, len) = if m == self.nsubq - 1 { (m * KSUB * self.dsub + i * self.lastdsub, self.lastdsub) } else { ((m * KSUB + i) * self.dsub, self.dsub) };
        &self.centroids[start..start + len]
    }
}

impl Matrix {
    fn read(r: &mut Reader, quantized: bool, dim: usize) -> Result<Self, String> {
        if !quantized {
            let (rows, cols) = (r.count64()?, r.count64()?);
            if cols != dim {
                return Err("its matrix doesn't fit".into());
            }
            let len = rows.checked_mul(cols).ok_or("its matrix is too big")?;
            return Ok(Matrix::Dense { rows, data: r.floats(len)? });
        }
        let qnorm = r.u8()? != 0;
        let (rows, cols) = (r.count64()?, r.count64()?);
        let size = r.count()?;
        if cols != dim {
            return Err("its matrix doesn't fit".into());
        }
        let codes = r.bytes(size)?.to_vec();
        let pq = Quantizer::read(r, dim)?;
        if Some(codes.len()) != rows.checked_mul(pq.nsubq) {
            return Err("its codes don't fit".into());
        }
        let norms = if qnorm {
            let codes = r.bytes(rows)?.to_vec();
            Some((codes, Quantizer::read(r, 1)?))
        } else {
            None
        };
        Ok(Matrix::Quantized { rows, pq, codes, norms })
    }

    fn rows(&self) -> usize {
        match self {
            Matrix::Dense { rows, .. } | Matrix::Quantized { rows, .. } => *rows,
        }
    }

    fn norm(norms: &Option<(Vec<u8>, Quantizer)>, row: usize) -> f32 {
        norms.as_ref().map_or(1.0, |(codes, npq)| npq.centroid(0, codes[row])[0])
    }

    /// `x += row` (fastText's `addRowToVector`).
    fn add_row(&self, x: &mut [f32], row: usize) {
        match self {
            Matrix::Dense { data, .. } => {
                let dim = x.len();
                for (v, w) in x.iter_mut().zip(&data[row * dim..]) {
                    *v += w;
                }
            }
            Matrix::Quantized { pq, codes, norms, .. } => {
                let alpha = Self::norm(norms, row);
                let code = &codes[row * pq.nsubq..][..pq.nsubq];
                for (m, &c) in code.iter().enumerate() {
                    for (n, w) in pq.centroid(m, c).iter().enumerate() {
                        x[m * pq.dsub + n] += alpha * w;
                    }
                }
            }
        }
    }

    /// `x · row` (fastText's `dotRow`).
    fn dot_row(&self, x: &[f32], row: usize) -> f32 {
        match self {
            Matrix::Dense { data, .. } => x.iter().zip(&data[row * x.len()..]).map(|(a, b)| a * b).sum(),
            Matrix::Quantized { pq, codes, norms, .. } => {
                let code = &codes[row * pq.nsubq..][..pq.nsubq];
                let mut sum = 0.0;
                for (m, &c) in code.iter().enumerate() {
                    for (n, w) in pq.centroid(m, c).iter().enumerate() {
                        sum += x[m * pq.dsub + n] * w;
                    }
                }
                sum * Self::norm(norms, row)
            }
        }
    }
}

/// fastText's string hash: FNV-1a over the bytes, each sign-extended.
fn hash(bytes: &[u8]) -> u32 {
    bytes.iter().fold(2_166_136_261u32, |h, &b| (h ^ b as i8 as u32).wrapping_mul(16_777_619))
}

/// fastText's `std_log` (the sum and the log in double precision, as C++
/// promotes them).
fn std_log(x: f32) -> f32 {
    (f64::from(x) + 1e-5).ln() as f32
}

/// fastText's `1. / (1 + std::exp(-f))`: the exponent in single precision,
/// the division in double.
fn sigmoid(x: f32) -> f32 {
    (1.0 / f64::from(1.0 + (-x).exp())) as f32
}

impl LangId {
    /// Read a model file (fastText's format, versions 11 and 12, supervised).
    pub fn read(data: &[u8]) -> Result<Self, String> {
        let r = &mut Reader(data);
        if r.i32()? != MAGIC {
            return Err("not a fastText model".into());
        }
        let version = r.i32()?;
        if !(11..=12).contains(&version) {
            return Err(format!("fastText model version {version}"));
        }
        let dim = r.count()?;
        let _ws = r.i32()?;
        let _epoch = r.i32()?;
        let _min_count = r.i32()?;
        let _neg = r.i32()?;
        let word_ngrams = r.count()?;
        let loss = r.i32()?;
        let model = r.i32()?;
        let bucket = r.i32()?;
        let minn = r.count()?;
        let mut maxn = r.count()?;
        let _lr_update_rate = r.i32()?;
        let _t = r.f64()?;
        if model != 3 {
            return Err("not a classifier".into());
        }
        if version == 11 {
            // (fastText: old classifiers have no character n-grams.)
            maxn = 0;
        }
        let ngrams = maxn > 0 || word_ngrams > 1;
        if dim == 0 || bucket < 0 || (ngrams && bucket == 0) || maxn > MAX_NGRAM || word_ngrams > MAX_NGRAM {
            return Err("its settings don't fit".into());
        }

        let size = r.count()?;
        let nwords = r.i32()?;
        let nlabels = r.count()?;
        let _ntokens = r.i64()?;
        let pruned_size = r.i64()?;
        if nwords < 0 || nwords as usize + nlabels != size || nlabels == 0 {
            return Err("its dictionary doesn't fit".into());
        }
        // (Each entry takes 10 bytes at least: none is made up.)
        r.need(size.saturating_mul(10))?;
        let mut ids = HashMap::with_capacity(size);
        let mut labels = Vec::with_capacity(nlabels);
        let mut counts = Vec::with_capacity(nlabels);
        for id in 0..size as i32 {
            let word = r.cstr()?;
            let count = r.i64()?;
            let label = r.u8()? == 1;
            if label != (id >= nwords) {
                return Err("its dictionary is out of order".into());
            }
            if label {
                let name = word.strip_prefix(LABEL).unwrap_or(word);
                labels.push(String::from_utf8_lossy(name).into());
                counts.push(count);
            }
            ids.insert(word.into(), id);
        }
        let pruned = match pruned_size {
            ..0 => None,
            n => {
                let n = usize::try_from(n).map_err(|_| "its dictionary doesn't fit")?;
                r.need(n.saturating_mul(8))?;
                Some((0..n).map(|_| Ok((r.i32()?, r.i32()?))).collect::<Result<HashMap<_, _>, String>>()?)
            }
        };

        let quantized = r.u8()? != 0;
        let input = Matrix::read(r, quantized, dim)?;
        // Rows for the words, then for the n-gram buckets (those kept).
        let buckets = input.rows().checked_sub(nwords as usize).ok_or("its matrix doesn't fit")?;
        let fits = |b: i32| usize::try_from(b).is_ok_and(|b| b < buckets);
        let buckets_fit = match &pruned {
            Some(kept) => kept.iter().all(|(&from, &to)| from >= 0 && fits(to)),
            None => !ngrams || buckets >= bucket as usize,
        };
        if !buckets_fit {
            return Err("its n-grams don't fit".into());
        }
        let qout = r.u8()? != 0;
        let output = Matrix::read(r, quantized && qout, dim)?;
        let loss = match loss {
            1 => Loss::Tree(tree(&counts)?),
            3 => Loss::Softmax,
            2 | 4 => Loss::Sigmoid,
            _ => return Err("its output layer is unknown".into()),
        };
        let outputs = if matches!(loss, Loss::Tree(_)) { nlabels - 1 } else { nlabels };
        if output.rows() < outputs {
            return Err("its output layer doesn't fit".into());
        }
        Ok(Self { dim, minn, maxn, bucket: bucket as u32, word_ngrams, nwords, ids, labels, pruned, input, output, loss })
    }

    /// How likely `text` is in each language (by label, see [`label`]),
    /// as fastText's `predict` scores them. None for text with no words.
    ///
    /// [`label`]: Self::label
    pub fn probabilities(&self, text: &str) -> Option<Vec<f32>> {
        let mut rows: Vec<i64> = Vec::new();
        let mut hashes = Vec::new();
        // (Firefox puts a message on one line; fastText ends it with EOS,
        // and stops at the first.)
        let tokens = text.split([' ', '\n', '\r', '\t', '\x0b', '\x0c', '\0']).filter(|t| !t.is_empty()).chain([EOS]);
        for token in tokens {
            let bytes = token.as_bytes();
            let id = self.ids.get(bytes).copied();
            let label = match id {
                Some(id) => id >= self.nwords,
                None => bytes.starts_with(LABEL),
            };
            if label {
                continue;
            }
            if let Some(id) = id {
                rows.push(id.into());
            }
            if self.maxn > 0 && token != EOS {
                self.subwords(&[b"<", bytes, b">"].concat(), &mut rows);
            }
            hashes.push(hash(bytes) as i32);
            if token == EOS {
                break;
            }
        }
        self.word_ngrams(&hashes, &mut rows);
        let rows: Vec<usize> = rows.into_iter().filter_map(|r| usize::try_from(r).ok()).filter(|&r| r < self.input.rows()).collect();
        if rows.is_empty() {
            return None;
        }
        let mut hidden = vec![0.0f32; self.dim];
        for &row in &rows {
            self.input.add_row(&mut hidden, row);
        }
        let scale = (1.0 / rows.len() as f64) as f32;
        hidden.iter_mut().for_each(|v| *v *= scale);
        Some(self.scores(&hidden))
    }

    /// A label's name, such as "de".
    pub fn label(&self, label: usize) -> &str {
        &self.labels[label]
    }

    /// fastText's `computeSubwords`: the word's character n-grams (counted
    /// in characters), hashed into the buckets.
    fn subwords(&self, word: &[u8], out: &mut Vec<i64>) {
        for i in 0..word.len() {
            if word[i] & 0xC0 == 0x80 {
                continue;
            }
            let mut j = i;
            for n in 1..=self.maxn {
                if j >= word.len() {
                    break;
                }
                j += 1;
                while j < word.len() && word[j] & 0xC0 == 0x80 {
                    j += 1;
                }
                if n >= self.minn && !(n == 1 && (i == 0 || j == word.len())) {
                    self.push_hash(out, (hash(&word[i..j]) % self.bucket) as i32);
                }
            }
        }
    }

    /// fastText's `addWordNgrams` (C++'s integer conversions kept).
    fn word_ngrams(&self, hashes: &[i32], out: &mut Vec<i64>) {
        if self.word_ngrams <= 1 {
            return;
        }
        for i in 0..hashes.len() {
            let mut h = hashes[i] as i64 as u64;
            for &next in hashes.iter().take(i + self.word_ngrams).skip(i + 1) {
                h = h.wrapping_mul(116_049_371).wrapping_add(next as i64 as u64);
                self.push_hash(out, (h % u64::from(self.bucket)) as i32);
            }
        }
    }

    fn push_hash(&self, out: &mut Vec<i64>, bucket: i32) {
        let bucket = match &self.pruned {
            None => bucket,
            Some(kept) => match kept.get(&bucket) {
                Some(&b) => b,
                None => return,
            },
        };
        out.push(i64::from(self.nwords) + i64::from(bucket));
    }

    /// Each label's probability for the hidden vector.
    fn scores(&self, hidden: &[f32]) -> Vec<f32> {
        let labels = self.labels.len();
        match &self.loss {
            Loss::Tree(tree) => {
                // Every leaf's probability, as fastText's `dfs` with no
                // threshold finds them (it drops those below 1e-5).
                let mut out = vec![0.0; labels];
                let floor = std_log(0.0);
                let mut stack = vec![(2 * labels - 2, 0.0f32)];
                while let Some((node, score)) = stack.pop() {
                    if score < floor {
                        continue;
                    }
                    let n = tree[node];
                    if n.left < 0 {
                        out[node] = score.exp();
                        continue;
                    }
                    let f = sigmoid(self.output.dot_row(hidden, node - labels));
                    stack.push((n.left as usize, score + std_log(1.0 - f)));
                    stack.push((n.right as usize, score + std_log(f)));
                }
                out
            }
            Loss::Softmax => {
                let scores: Vec<f32> = (0..labels).map(|l| self.output.dot_row(hidden, l)).collect();
                let max = scores.iter().copied().fold(f32::MIN, f32::max);
                let exp: Vec<f32> = scores.iter().map(|s| (s - max).exp()).collect();
                let total: f32 = exp.iter().sum();
                exp.into_iter().map(|e| e / total).collect()
            }
            Loss::Sigmoid => (0..labels).map(|l| sigmoid(self.output.dot_row(hidden, l))).collect(),
        }
    }
}

/// fastText's `buildTree`: a Huffman tree over the labels' counts (leaves
/// first, by count, largest first). Every child comes before its parent.
fn tree(counts: &[i64]) -> Result<Vec<Node>, String> {
    if counts.iter().any(|c| !(0..UNBUILT).contains(c)) {
        return Err("its label counts don't fit".into());
    }
    let n = counts.len();
    let mut tree = vec![Node { left: -1, right: -1, count: UNBUILT }; 2 * n - 1];
    for (node, &count) in tree.iter_mut().zip(counts) {
        node.count = count;
    }
    let (mut leaf, mut node) = (n as i64 - 1, n);
    for i in n..2 * n - 1 {
        let mut pick = [0usize; 2];
        for p in &mut pick {
            if leaf >= 0 && tree[leaf as usize].count < tree[node].count {
                *p = leaf as usize;
                leaf -= 1;
            } else {
                *p = node;
                node += 1;
            }
            if *p >= i {
                return Err("its label counts don't fit".into());
            }
        }
        let count = tree[pick[0]].count.saturating_add(tree[pick[1]].count);
        tree[i] = Node { left: pick[0] as i32, right: pick[1] as i32, count };
    }
    Ok(tree)
}

/// Little-endian reads from the model file, every length checked.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn need(&self, n: usize) -> Result<(), String> {
        if self.0.len() < n { Err("the model file is cut short".into()) } else { Ok(()) }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        self.need(n)?;
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.bytes(1)?[0])
    }

    fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.bytes(4)?.try_into().expect("4 bytes")))
    }

    fn i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.bytes(8)?.try_into().expect("8 bytes")))
    }

    fn f64(&mut self) -> Result<f64, String> {
        Ok(f64::from_le_bytes(self.bytes(8)?.try_into().expect("8 bytes")))
    }

    /// A size or count (an i32 that mustn't be negative).
    fn count(&mut self) -> Result<usize, String> {
        usize::try_from(self.i32()?).map_err(|_| "a negative size".to_string())
    }

    fn count64(&mut self) -> Result<usize, String> {
        usize::try_from(self.i64()?).map_err(|_| "a negative size".to_string())
    }

    fn floats(&mut self, n: usize) -> Result<Vec<f32>, String> {
        let bytes = self.bytes(n.checked_mul(4).ok_or("too big")?)?;
        Ok(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
    }

    /// A NUL-terminated string.
    fn cstr(&mut self) -> Result<&'a [u8], String> {
        let end = self.0.iter().position(|&b| b == 0).ok_or("the model file is cut short")?;
        let word = &self.0[..end];
        self.0 = &self.0[end + 1..];
        Ok(word)
    }
}

/// A tiny classifier in fastText's format, for tests: the words "hallo"
/// and "hello" (and EOS), labels "de" and "en", two dimensions, no
/// n-grams, softmax.
#[cfg(test)]
pub(super) fn tiny_model() -> Vec<u8> {
    let mut b = Vec::new();
    let ints = |b: &mut Vec<u8>, v: &[i32]| v.iter().for_each(|x| b.extend(x.to_le_bytes()));
    let floats = |b: &mut Vec<u8>, v: &[f32]| v.iter().for_each(|x| b.extend(x.to_le_bytes()));
    ints(&mut b, &[MAGIC, 12]);
    // dim, ws, epoch, minCount, neg, wordNgrams, loss (softmax), model
    // (supervised), bucket, minn, maxn, lrUpdateRate; then t.
    ints(&mut b, &[2, 5, 5, 1, 5, 1, 3, 3, 0, 0, 0, 100]);
    b.extend(1e-4f64.to_le_bytes());
    ints(&mut b, &[5, 3, 2]);
    b.extend(10i64.to_le_bytes());
    b.extend((-1i64).to_le_bytes());
    for (word, label) in [(EOS, 0u8), ("hallo", 0), ("hello", 0), ("__label__de", 1), ("__label__en", 1)] {
        b.extend(word.as_bytes());
        b.push(0);
        b.extend(1i64.to_le_bytes());
        b.push(label);
    }
    // The words' vectors (dense): EOS (0, 0), hallo (4, 0), hello (0, 4).
    b.push(0);
    b.extend(3i64.to_le_bytes());
    b.extend(2i64.to_le_bytes());
    floats(&mut b, &[0.0, 0.0, 4.0, 0.0, 0.0, 4.0]);
    // The labels' (dense): de (1, 0), en (0, 1).
    b.push(0);
    b.extend(2i64.to_le_bytes());
    b.extend(2i64.to_le_bytes());
    floats(&mut b, &[1.0, 0.0, 0.0, 1.0]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_bytes_as_fasttext_does() {
        assert_eq!(hash(b""), 2_166_136_261);
        // Bytes past ASCII are sign-extended, as C++'s int8_t makes them.
        assert_eq!(hash(&[0xC3]), 3_321_057_138);
        assert_eq!(hash(b"a\xC3"), 4_024_130_109);
    }

    #[test]
    fn labels_get_a_huffman_tree() {
        let tree = tree(&[5, 3, 1]).unwrap();
        assert_eq!((tree[3].left, tree[3].right, tree[3].count), (2, 1, 4));
        assert_eq!((tree[4].left, tree[4].right, tree[4].count), (3, 0, 9));
    }

    #[test]
    fn a_model_is_read_and_predicts() {
        let model = LangId::read(&tiny_model()).unwrap();
        let top = |text: &str| {
            let p = model.probabilities(text).unwrap();
            let best = (0..p.len()).max_by(|&a, &b| p[a].total_cmp(&p[b])).unwrap();
            (model.label(best).to_string(), p[best])
        };
        // "hallo" and EOS averaged: (2, 0), so de at e² / (e² + 1).
        let (label, p) = top("hallo");
        assert_eq!(label, "de");
        assert!((p - 0.880_797).abs() < 1e-5, "{p}");
        assert_eq!(top("hello  hello\nhello").0, "en");
        // A label in the text is no word.
        assert_eq!(top("__label__en hallo").1, p);
    }

    #[test]
    fn a_damaged_model_is_refused() {
        let model = tiny_model();
        assert!(LangId::read(&model[..model.len() - 1]).is_err());
        assert!(LangId::read(&model[4..]).is_err());
        assert!(LangId::read(&[]).is_err());
        // A dictionary far bigger than the file: refused before any memory
        // is set aside for it.
        let mut huge = model.clone();
        let at = 8 + 12 * 4 + 8;
        huge[at..at + 12].copy_from_slice(&[i32::MAX.to_le_bytes(), (i32::MAX - 2).to_le_bytes(), 2i32.to_le_bytes()].concat());
        assert!(LangId::read(&huge).is_err());
        // Word n-grams with no buckets to hash them into.
        let mut ngrams = model.clone();
        ngrams[8 + 5 * 4..8 + 6 * 4].copy_from_slice(&2i32.to_le_bytes());
        assert!(LangId::read(&ngrams).is_err());
        // Label counts no Huffman tree can be built from.
        assert!(tree(&[UNBUILT, 1]).is_err());
        assert!(tree(&[-1, 1]).is_err());
    }

    #[test]
    fn prediction_stops_at_the_first_end_of_line_as_fasttext_does() {
        let model = LangId::read(&tiny_model()).unwrap();
        assert_eq!(model.probabilities("hallo </s> hello hello hello"), model.probabilities("hallo"));
    }
}
