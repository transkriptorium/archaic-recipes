//! Line text from PERO's v2 recognition matrix (`docs/PERO_V2.md`) by CTC prefix beam search with a character n-gram LM (ARPA) fused in, the
//! decoder the fast tier was measured with (same arithmetic in f32 natural log, same hash map, so ties break the same way). `relabel`
//! puts the decoded text on every line of a PERO result, its words cut from the CTC alignment of that text (`align`).
use crate::align::{self, FLOOR, Matrix};
use crate::pero::{self, Alternative, Line, PeroPage, Word};
use rustc_hash::FxHashMap;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};

const NEG_INF: f32 = f32::NEG_INFINITY;
const LN10: f32 = std::f32::consts::LN_10;
/// LM id of a token the LM does not know.
const UNK: u32 = u32::MAX;
/// LM "id" of a class the LM lacks but must not penalise: no LM cost, the context unchanged.
const NEUTRAL: u32 = u32::MAX - 1;
/// How a space is written in the LM's text (the PyLaia/Kaldi convention).
pub const SPACE: &str = "<space>";

/// N-gram keys: the ids packed a byte each (id + 1) into a u64 while every id is below 255 and no n-gram is longer than 8, else a vector per key
/// (a char LM's vocabulary is usually small, and a `Vec` key costs a heap block per n-gram).
enum Grams {
    Packed(FxHashMap<u64, f32>),
    Wide(FxHashMap<Vec<u32>, f32>),
}

fn pack(g: &[u32]) -> Option<u64> {
    if g.len() > 8 {
        return None;
    }
    g.iter()
        .try_fold(0u64, |k, &i| (i < 255).then(|| k << 8 | (u64::from(i) + 1)))
}

fn unpack(mut k: u64) -> Vec<u32> {
    let mut g = vec![];
    while k > 0 {
        g.push((k & 0xff) as u32 - 1);
        k >>= 8;
    }
    g.reverse();
    g
}

impl Grams {
    fn get(&self, g: &[u32]) -> Option<f32> {
        match self {
            Grams::Packed(m) => m.get(&pack(g)?).copied(),
            Grams::Wide(m) => m.get(g).copied(),
        }
    }

    fn insert(&mut self, g: Vec<u32>, v: f32) {
        if let Grams::Packed(m) = self {
            match pack(&g) {
                Some(k) => {
                    m.insert(k, v);
                    return;
                }
                // the first id or n-gram that does not fit: every key becomes a vector
                None => *self = Grams::Wide(m.drain().map(|(k, v)| (unpack(k), v)).collect()),
            }
        }
        if let Grams::Wide(m) = self {
            m.insert(g, v);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        match self {
            Grams::Packed(m) => m.len(),
            Grams::Wide(m) => m.len(),
        }
    }
}

/// Back-off n-gram LM read from ARPA text (any order); scores are natural-log probabilities.
pub struct ArpaLm {
    name: String,
    vocab: FxHashMap<String, u32>,
    prob: Grams, // log10
    bow: Grams,  // log10
    order: usize,
    unk_logp: f32,
    /// The classes it lacks are logged once.
    warned: Once,
}

impl ArpaLm {
    /// An ARPA file, gzipped or not (told by its first two bytes).
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let name = path.display().to_string();
        let mut r = BufReader::new(std::fs::File::open(path).map_err(|e| format!("{name}: {e}"))?);
        let gz = r
            .fill_buf()
            .map_err(|e| format!("{name}: {e}"))?
            .starts_with(&[0x1f, 0x8b]);
        if gz {
            Self::from_reader(BufReader::new(flate2::read::MultiGzDecoder::new(r)), &name)
        } else {
            Self::from_reader(r, &name)
        }
    }

    /// ARPA text from any reader (`name` is for the messages).
    pub fn from_reader(r: impl BufRead, name: &str) -> Result<Self, String> {
        let bad = |what: &str, line: &str| format!("{name}: bad {what}: {line}");
        let mut vocab: FxHashMap<String, u32> = FxHashMap::default();
        let (mut prob, mut bow) = (
            Grams::Packed(FxHashMap::default()),
            Grams::Packed(FxHashMap::default()),
        );
        let (mut n, mut order) = (0usize, 0usize);
        for line in r.lines() {
            let line = line.map_err(|e| format!("{name}: {e}"))?;
            let line = line.trim_end();
            if line.starts_with('\\') {
                n = match line
                    .strip_suffix("-grams:")
                    .and_then(|s| s.strip_prefix('\\'))
                {
                    Some(k) => k.parse().map_err(|_| bad("header", line))?,
                    None => 0,
                };
                order = order.max(n);
                continue;
            }
            if n == 0 || line.is_empty() {
                continue;
            }
            let mut f = line.split('\t');
            let (Some(p), Some(words)) = (f.next(), f.next()) else {
                return Err(bad("line", line));
            };
            let p: f32 = p.parse().map_err(|_| bad("logprob", line))?;
            let mut ids = Vec::with_capacity(n);
            for w in words.split(' ') {
                let next = vocab.len() as u32;
                ids.push(*vocab.entry(w.to_string()).or_insert(next));
            }
            if let Some(b) = f.next() {
                bow.insert(
                    ids.clone(),
                    b.parse::<f32>().map_err(|_| bad("backoff", line))?,
                );
            }
            prob.insert(ids, p);
        }
        if order == 0 {
            return Err(format!("{name}: no n-gram sections"));
        }
        let unk_logp = vocab
            .get("<unk>")
            .and_then(|&u| prob.get(&[u]))
            .unwrap_or(-99.0);
        Ok(ArpaLm {
            name: name.into(),
            vocab,
            prob,
            bow,
            order,
            unk_logp,
            warned: Once::new(),
        })
    }

    fn id(&self, w: &str) -> Option<u32> {
        self.vocab.get(w).copied()
    }

    /// ln P(w | ctx) with back-off; `ctx` holds at most order-1 ids.
    fn score(&self, ctx: &[u32], w: u32) -> f32 {
        let mut back = 0.0f32;
        let mut h = ctx;
        loop {
            let mut g = Vec::with_capacity(h.len() + 1);
            g.extend_from_slice(h);
            g.push(w);
            if let Some(p) = self.prob.get(&g) {
                return LN10 * (back + p);
            }
            if h.is_empty() {
                return LN10 * (back + self.unk_logp);
            }
            back += self.bow.get(h).unwrap_or(0.0);
            h = &h[1..];
        }
    }

    /// The context after `w`, cut to order-1 ids.
    fn push(&self, ctx: &[u32], w: u32) -> Vec<u32> {
        let mut s = ctx.to_vec();
        s.push(w);
        let keep = self.order.saturating_sub(1);
        if s.len() > keep {
            s.drain(..s.len() - keep);
        }
        s
    }
}

/// The ARPA at `path`, read once per process (a 6-gram is tens of MB of text) and shared after.
pub fn load(path: &Path) -> Result<Arc<ArpaLm>, String> {
    static LMS: Mutex<Option<HashMap<PathBuf, Arc<ArpaLm>>>> = Mutex::new(None);
    // held while reading, so two pages that want the same LM do not read it twice
    let mut lms = LMS.lock().unwrap_or_else(|e| e.into_inner());
    let lms = lms.get_or_insert_default();
    if let Some(lm) = lms.get(path) {
        return Ok(lm.clone());
    }
    let lm = Arc::new(ArpaLm::from_path(path)?);
    lms.insert(path.to_path_buf(), lm.clone());
    Ok(lm)
}

/// Beam search settings; the default is the measured fast tier (beam 16, prune 10, alpha 1, beta 2).
#[derive(Clone, Copy, Debug)]
pub struct Beam {
    /// Beam width (at least 1).
    pub beam: usize,
    /// Symbols this far (natural log) below the frame's best are not tried.
    pub prune: f32,
    /// LM weight.
    pub alpha: f32,
    /// Bonus per symbol.
    pub beta: f32,
}

impl Default for Beam {
    fn default() -> Self {
        Beam {
            beam: 16,
            prune: 10.0,
            alpha: 1.0,
            beta: 2.0,
        }
    }
}

/// The LM with the LM id of every CTC class.
pub struct Fusion<'a> {
    pub lm: &'a ArpaLm,
    pub sym2lm: Vec<u32>,
}

impl<'a> Fusion<'a> {
    /// `symbols[c]` is class `c`'s token as the LM writes it (the space as [`SPACE`]); `blank` is never scored. A class the LM lacks is scored as
    /// `<unk>`, except one in `neutral`, which costs nothing and leaves the context as it was (a sign the LM text never had, such as `¬`, is then
    /// not banned). The classes the LM lacks are logged once per LM.
    pub fn new(lm: &'a ArpaLm, symbols: &[&str], blank: usize, neutral: &[&str]) -> Self {
        let mut missing = vec![];
        let sym2lm = symbols
            .iter()
            .enumerate()
            .map(|(c, w)| match lm.id(w) {
                Some(id) => id,
                None if c == blank => UNK,
                None => {
                    missing.push(*w);
                    if neutral.contains(w) { NEUTRAL } else { UNK }
                }
            })
            .collect();
        if !missing.is_empty() {
            lm.warned.call_once(|| {
                eprintln!(
                    "warning: the char LM {} lacks {} classes, scored as <unk> except the neutral ones {:?}: {missing:?}",
                    lm.name,
                    missing.len(),
                    neutral
                )
            });
        }
        Fusion { lm, sym2lm }
    }

    /// The LM context and log-probability after class `k`.
    fn step(&self, state: &[u32], k: usize) -> (Vec<u32>, f32) {
        match self.sym2lm[k] {
            NEUTRAL => (state.to_vec(), 0.0),
            w => (self.lm.push(state, w), self.lm.score(state, w)),
        }
    }
}

struct Hyp {
    pb: f32,
    pnb: f32,
    lm_state: Vec<u32>,
    lm_score: f32,
}

fn lse(a: f32, b: f32) -> f32 {
    if a == NEG_INF {
        return b;
    }
    if b == NEG_INF {
        return a;
    }
    a.max(b) + (-(a - b).abs()).exp().ln_1p()
}

/// The final beam (class ids, blanks and repeats removed, with its total score), best first, of a dense `frames x c` matrix of natural-log
/// posteriors, row-major: at most `p.beam` labellings.
pub fn beam_search(
    lp: &[f32],
    c: usize,
    blank: usize,
    p: Beam,
    fusion: Option<&Fusion>,
) -> Vec<(Vec<u32>, f32)> {
    let alpha = if fusion.is_some() { p.alpha } else { 0.0 };
    let ids = |w: &str| fusion.map_or(UNK, |f| f.lm.id(w).unwrap_or(UNK));
    let (bos, eos) = (ids("<s>"), ids("</s>"));
    let start = fusion.map_or(vec![], |f| f.lm.push(&[], bos));
    let mut beams: FxHashMap<Vec<u32>, Hyp> = FxHashMap::default();
    beams.insert(
        vec![],
        Hyp {
            pb: 0.0,
            pnb: NEG_INF,
            lm_state: start,
            lm_score: 0.0,
        },
    );
    let rank =
        |q: &Vec<u32>, b: &Hyp| lse(b.pb, b.pnb) + alpha * b.lm_score + p.beta * q.len() as f32;
    for row in lp.chunks_exact(c) {
        let thr = row.iter().copied().fold(NEG_INF, f32::max) - p.prune;
        let cands: Vec<usize> = (0..c).filter(|&k| k != blank && row[k] >= thr).collect();
        let mut next: FxHashMap<Vec<u32>, Hyp> = FxHashMap::default();
        for (q, b) in &beams {
            let tot = lse(b.pb, b.pnb);
            let last = q.last().map(|&k| k as usize);
            // blank, and the repeated last symbol collapsing onto the same prefix
            let e = next.entry(q.clone()).or_insert_with(|| Hyp {
                pb: NEG_INF,
                pnb: NEG_INF,
                lm_state: b.lm_state.clone(),
                lm_score: b.lm_score,
            });
            e.pb = lse(e.pb, tot + row[blank]);
            if let Some(l) = last {
                e.pnb = lse(e.pnb, b.pnb + row[l]);
            }
            for &k in &cands {
                let ext = if Some(k) == last { b.pb } else { tot } + row[k];
                let mut q2 = q.clone();
                q2.push(k as u32);
                match next.get_mut(&q2) {
                    Some(e) => e.pnb = lse(e.pnb, ext),
                    None => {
                        let (lm_state, lm_score) = match fusion {
                            Some(f) => {
                                let (st, sc) = f.step(&b.lm_state, k);
                                (st, b.lm_score + sc)
                            }
                            None => (vec![], 0.0),
                        };
                        next.insert(
                            q2,
                            Hyp {
                                pb: NEG_INF,
                                pnb: ext,
                                lm_state,
                                lm_score,
                            },
                        );
                    }
                }
            }
        }
        let mut v: Vec<(Vec<u32>, Hyp)> = next.into_iter().collect();
        if v.len() > p.beam {
            v.select_nth_unstable_by(p.beam - 1, |a, b| {
                rank(&b.0, &b.1).total_cmp(&rank(&a.0, &a.1))
            });
            v.truncate(p.beam);
        }
        beams = v.into_iter().collect();
    }
    let mut out: Vec<(Vec<u32>, f32)> = beams
        .into_iter()
        .map(|(q, b)| {
            let end = fusion.map_or(0.0, |f| f.lm.score(&b.lm_state, eos));
            let s = lse(b.pb, b.pnb) + alpha * (b.lm_score + end) + p.beta * q.len() as f32;
            (q, s)
        })
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out
}

/// One line's pruned matrix as dense natural-log rows (a class outside a frame's top k at `-FLOOR`), cut to the frames from the first to the last
/// whose likeliest class is not the blank, two more on each side. `None` when every frame's likeliest class is the blank.
pub fn dense_rows(m: &Matrix, classes: usize, blank: usize) -> Option<Vec<f32>> {
    let mut d = vec![-FLOOR as f32; m.frames() * classes];
    for (t, row) in d.chunks_exact_mut(classes).enumerate() {
        for j in t * m.k..(t + 1) * m.k {
            row[m.idx[j] as usize] = -f32::from(m.lp[j]) / 16.0;
        }
    }
    // the first class wins a tie, as numpy's argmax
    let argmax = |row: &[f32]| (0..classes).fold(0, |b, k| if row[k] > row[b] { k } else { b });
    let ink: Vec<usize> = d
        .chunks_exact(classes)
        .enumerate()
        .filter(|(_, r)| argmax(r) != blank)
        .map(|(t, _)| t)
        .collect();
    let (lo, hi) = (
        ink.first()?.saturating_sub(2),
        (ink.last()? + 3).min(m.frames()),
    );
    Some(d[lo * classes..hi * classes].to_vec())
}

/// The words of `text` (split at `' '`) cut from its CTC alignment on the line's matrix: a word's box spans the page x of its frames
/// (`align::spans`) and the line's height; `chars` holds PERO's confidence per character. WC is left at 0 for the caller. `None` when the text
/// does not fit the frames.
fn words(
    m: &Matrix,
    l: &Line,
    text: &str,
    alphabet: &HashMap<char, u16>,
    classes: usize,
) -> Option<Vec<Word>> {
    let lg = l.logits.as_ref()?;
    let chars: Vec<char> = text.chars().collect();
    let labels: Vec<Option<u16>> = chars.iter().map(|c| alphabet.get(c).copied()).collect();
    let path = align::viterbi(m, &labels, classes as u16 - 1)?;
    let sp = align::spans(&path, &chars);
    let conf = align::confidences(m, &labels, &align::peaks(m, &path, chars.len()), classes);
    let mut out = vec![];
    let mut a = 0;
    while a < chars.len() {
        if chars[a] == ' ' {
            a += 1;
            continue;
        }
        let b = (a..chars.len())
            .find(|&i| chars[i] == ' ')
            .unwrap_or(chars.len());
        let xs = || {
            lg.fx
                .get(sp[a].0..sp[b - 1].1.min(lg.fx.len()))
                .into_iter()
                .flatten()
                .map(|&x| i64::from(x))
        };
        let (x0, x1) = (xs().min()?, xs().max()?);
        out.push(Word {
            text: chars[a..b].iter().collect(),
            x: x0,
            y: l.bbox.y,
            w: (x1 - x0).max(1),
            h: l.bbox.h,
            wc: 0.into(),
            chars: conf[a..b].to_vec(),
            x_end: None,
            alternatives: vec![],
        });
        a = b;
    }
    Some(out)
}

fn split(t: &str) -> Vec<&str> {
    t.split(' ').filter(|w| !w.is_empty()).collect()
}

/// For each word of `best`, the index of the word of `other` a word-level edit-distance alignment puts on it (a match or a substitution), if any.
fn align_words(best: &[&str], other: &[&str]) -> Vec<Option<usize>> {
    let (n, m) = (best.len(), other.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    d[0] = (0..=m).collect();
    for i in 1..=n {
        for j in 1..=m {
            let sub = d[i - 1][j - 1] + usize::from(best[i - 1] != other[j - 1]);
            d[i][j] = sub.min(d[i - 1][j] + 1).min(d[i][j - 1] + 1);
        }
    }
    let mut out = vec![None; n];
    let (mut i, mut j) = (n, m);
    while i > 0 {
        if j > 0 && d[i][j] == d[i - 1][j - 1] + usize::from(best[i - 1] != other[j - 1]) {
            out[i - 1] = Some(j - 1);
            (i, j) = (i - 1, j - 1);
        } else if d[i][j] == d[i - 1][j] + 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    out
}

/// Per word of the best hypothesis: its WC, the summed posterior of the hypotheses that have that word at its place, and the other words
/// hypotheses put there with their summed posteriors, likeliest first. `texts` are the beam's labellings, best first, `post` their posteriors.
pub fn word_posteriors(texts: &[String], post: &[f64]) -> Vec<(f64, Vec<(String, f64)>)> {
    let best = split(&texts[0]);
    let mut out: Vec<(f64, Vec<(String, f64)>)> = vec![(0.0, vec![]); best.len()];
    for (t, &p) in texts.iter().zip(post) {
        let other = split(t);
        for (i, j) in align_words(&best, &other).into_iter().enumerate() {
            let Some(j) = j else { continue };
            let o = &mut out[i];
            if other[j] == best[i] {
                o.0 += p;
            } else if let Some(a) = o.1.iter_mut().find(|a| a.0 == other[j]) {
                a.1 += p;
            } else {
                o.1.push((other[j].to_string(), p));
            }
        }
    }
    for o in &mut out {
        o.1.sort_by(|a, b| b.1.total_cmp(&a.1));
    }
    out
}

/// What one line's decode gives back: nothing to do, no alignment, or the new words and (when it changed) the new text.
enum Decoded {
    Skipped,
    Unaligned,
    Done(Vec<Word>, Option<String>),
}

fn wc4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

/// Every line of a PERO v2 result (read with its blob) that has a matrix gets the LM decode as its text. The words are cut from the alignment of
/// that text (PERO's own words when the text is PERO's, word for word), each word's WC is its posterior over the final beam (the beam's scores
/// softmaxed, summed over the hypotheses with the same word at that place, so never 0), and the other words of the beam at that place become
/// its alternatives (`lm WC=<x>`, rounded to 4 decimals, those that round to 0 dropped). A changed line's `char_conf` is emptied (it was PERO's
/// text's); an empty decode empties the line (the merge then drops it). A line whose decode does not fit the frames is left as it is. A result
/// without a matrix is left as it is (stats `no_matrix` say why).
///
/// `map` turns a PERO class into the LM's token (identity for the classes it does not name; the space is [`SPACE`] unless mapped); `neutral`
/// lists tokens the LM may lack without being banned (`Fusion::new`).
pub fn relabel(
    pero: &mut Json,
    lm: &ArpaLm,
    p: Beam,
    map: &HashMap<String, String>,
    neutral: &[&str],
) -> Result<Json, String> {
    let n = std::thread::available_parallelism().map_or(1, usize::from);
    // shortcut: the cap of 8 is untuned; Task 14 measures it.
    relabel_with(pero, lm, p, map, neutral, n.min(8))
}

/// [`relabel`] with the number of threads given; the result does not depend on it.
pub fn relabel_with(
    pero: &mut Json,
    lm: &ArpaLm,
    p: Beam,
    map: &HashMap<String, String>,
    neutral: &[&str],
    threads: usize,
) -> Result<Json, String> {
    let page = PeroPage::from_value(pero)?;
    let blob = pero::blob(pero)?;
    if page.alphabet.is_empty() || blob.is_empty() {
        let why = page
            .logits_unavailable
            .unwrap_or("no matrix in the reply".into());
        return Ok(json!({ "no_matrix": why }));
    }
    let classes = page.alphabet.len();
    let blank = classes - 1;
    let symbols: Vec<&str> = page
        .alphabet
        .iter()
        .map(|s| match map.get(s) {
            Some(m) => m.as_str(),
            None if s == " " => SPACE,
            None => s.as_str(),
        })
        .collect();
    let fusion = Fusion::new(lm, &symbols, blank, neutral);
    let alphabet: HashMap<char, u16> = page.alphabet[..blank]
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let mut c = s.chars();
            let ch = c.next()?;
            c.next().is_none().then_some((ch, i as u16))
        })
        .collect();
    let jobs: Vec<(usize, usize, &Line)> = page
        .regions
        .iter()
        .enumerate()
        .flat_map(|(ri, r)| r.lines.iter().enumerate().map(move |(li, l)| (ri, li, l)))
        .filter(|(_, _, l)| l.logits.is_some())
        .collect();
    let one = |&(_, _, l): &(usize, usize, &Line)| -> Result<Decoded, String> {
        let lg = l.logits.as_ref().ok_or("line without a matrix")?;
        let (idx, lp) = lg.matrix(&blob)?;
        let m = Matrix {
            idx: &idx,
            lp: &lp,
            k: lg.k as usize,
        };
        let Some(rows) = dense_rows(&m, classes, blank) else {
            return Ok(Decoded::Skipped);
        };
        let hyps = beam_search(&rows, classes, blank, p, Some(&fusion));
        let texts: Vec<String> = hyps
            .iter()
            .map(|(q, _)| {
                q.iter()
                    .map(|&c| page.alphabet[c as usize].as_str())
                    .collect()
            })
            .collect();
        let top = hyps[0].1;
        let e: Vec<f64> = hyps.iter().map(|h| f64::from(h.1 - top).exp()).collect();
        let post: Vec<f64> = e.iter().map(|x| x / e.iter().sum::<f64>()).collect();
        let text = &texts[0];
        let best = split(text);
        let same = text == &l.text;
        let ws = if same
            && l.words.len() == best.len()
            && l.words.iter().zip(&best).all(|(w, b)| w.text == *b)
        {
            Some(l.words.clone())
        } else if best.is_empty() {
            Some(vec![])
        } else {
            words(&m, l, text, &alphabet, classes)
        };
        let Some(mut ws) = ws else {
            return Ok(Decoded::Unaligned);
        };
        for (w, (wc, alts)) in ws.iter_mut().zip(word_posteriors(&texts, &post)) {
            w.wc = serde_json::Number::from_f64(wc4(wc)).ok_or("WC is not finite")?;
            w.alternatives = alts
                .into_iter()
                .filter(|a| wc4(a.1) > 0.0)
                .map(|(text, v)| Alternative {
                    text,
                    purpose: format!("lm WC={:.4}", wc4(v)),
                })
                .collect();
        }
        Ok(Decoded::Done(ws, (!same).then(|| text.clone())))
    };
    // lines are independent: each is decoded from its own matrix, so the chunks of a page can run side by side and the results come back in line
    // order (the first error in line order wins, as in a serial run)
    let per = jobs.len().div_ceil(threads.max(1)).max(1);
    let outs: Vec<Result<Decoded, String>> = std::thread::scope(|s| {
        let workers: Vec<_> = jobs
            .chunks(per)
            .map(|c| s.spawn(|| c.iter().map(one).collect::<Vec<_>>()))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    let (mut lines, mut changed, mut unaligned) = (0, 0, 0);
    for ((ri, li, _), out) in jobs.iter().zip(outs) {
        lines += 1;
        match out? {
            Decoded::Skipped => {}
            Decoded::Unaligned => unaligned += 1,
            Decoded::Done(ws, text) => {
                let at = &mut pero["regions"][*ri]["lines"][*li];
                at["words"] = serde_json::to_value(ws).map_err(|e| e.to_string())?;
                if let Some(text) = text {
                    at["text"] = text.into();
                    at["char_conf"] = json!([]);
                    changed += 1;
                }
            }
        }
    }
    Ok(json!({"lines": lines, "changed": changed, "unaligned": unaligned}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Peaked rows: the frame's class at p 0.98, the others at 0.01.
    fn peaked(seq: &[usize], c: usize) -> Vec<f32> {
        seq.iter()
            .flat_map(|&k| (0..c).map(move |j| if j == k { 0.98f32.ln() } else { 0.01f32.ln() }))
            .collect()
    }

    const ARPA: &str = "\\data\\\nngram 1=6\nngram 2=2\n\n\\1-grams:\n-1.0\t<s>\t-0.5\n-0.3\ta\t-0.2\n-0.3\tb\t-0.2\n-0.5\t</s>\n-2.0\t<unk>\n-0.6\t<space>\n\n\\2-grams:\n-0.1\ta b\n-0.05\tb </s>\n\n\\end\\\n";

    #[test]
    fn without_an_lm_a_peaked_matrix_decodes_as_its_best_path() {
        // classes: blank 0, a 1, b 2
        let m = peaked(&[1, 1, 0, 1, 2], 3);
        assert_eq!(beam_search(&m, 3, 0, Beam::default(), None)[0].0, [1, 1, 2]);
    }

    #[test]
    fn arpa_scores_back_off() {
        let lm = ArpaLm::from_reader(ARPA.as_bytes(), "t").unwrap();
        let (a, b, s) = (
            lm.id("a").unwrap(),
            lm.id("b").unwrap(),
            lm.id("<s>").unwrap(),
        );
        assert_eq!(lm.order, 2);
        assert!((lm.score(&[a], b) - LN10 * -0.1).abs() < 1e-6);
        // `<s> b` is unseen: the back-off of `<s>` plus the unigram of `b`
        assert!((lm.score(&[s], b) - LN10 * (-0.5 - 0.3)).abs() < 1e-6);
        assert!((lm.score(&[a], UNK) - LN10 * (-0.2 - 2.0)).abs() < 1e-6);
        assert_eq!(lm.push(&[s, a], b), [b]);
    }

    #[test]
    fn the_lm_settles_an_ambiguous_frame() {
        // classes: a 0, b 1, blank 2; the middle frame is a toss-up between a and b, the LM prefers `a b` over `a a`
        let (h, l) = (0.49f32.ln(), 0.02f32.ln());
        let rows = [[0.98f32.ln(), l, l], [l, l, 0.98f32.ln()], [h, h, l]].concat();
        let lm = ArpaLm::from_reader(ARPA.as_bytes(), "t").unwrap();
        let f = Fusion::new(&lm, &["a", "b", "<blank>"], 2, &[]);
        let p = Beam {
            beta: 0.0,
            ..Beam::default()
        };
        let hyps = beam_search(&rows, 3, 2, p, Some(&f));
        assert_eq!(hyps[0].0, [0, 1]);
        assert!(hyps.len() > 1 && hyps.windows(2).all(|w| w[0].1 >= w[1].1));
    }

    #[test]
    fn a_neutral_sign_the_lm_lacks_is_not_banned() {
        // classes: a 0, ¬ 1, blank 2; the LM has no `¬`: as <unk> it costs ln 10^-99 and the beam drops it, neutral it costs nothing
        let (h, l) = (0.9f32.ln(), 0.05f32.ln());
        let rows = [[h, l, l], [l, l, h], [l, h, l]].concat();
        let lm = ArpaLm::from_reader(ARPA.as_bytes(), "t").unwrap();
        let syms = ["a", "¬", "<blank>"];
        let decode = |neutral: &[&str]| {
            let f = Fusion::new(&lm, &syms, 2, neutral);
            beam_search(&rows, 3, 2, Beam::default(), Some(&f))[0]
                .0
                .clone()
        };
        assert_eq!(decode(&["¬"]), [0, 1]);
        assert!(!decode(&[]).contains(&1));
    }

    #[test]
    fn word_posteriors_sum_the_hypotheses_that_agree_at_each_place() {
        let texts = ["ab cd", "ab ce", "xb cd", "ab zz cd"].map(String::from);
        let got = word_posteriors(&texts, &[0.4, 0.3, 0.2, 0.1]);
        // the inserted `zz` lines up with no word of the best; `ab` and `cd` still count it
        let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
        assert!(close(got[0].0, 0.8) && close(got[1].0, 0.7), "{got:?}");
        assert_eq!(got[0].1.len(), 1);
        assert_eq!(got[0].1[0].0, "xb");
        assert!(close(got[0].1[0].1, 0.2));
        assert_eq!(got[1].1[0].0, "ce");
        assert_eq!(
            align_words(&["a", "b"], &["a", "x", "b"]),
            [Some(0), Some(2)]
        );
        assert_eq!(align_words(&["a", "b"], &["b"]), [None, Some(0)]);
    }

    #[test]
    fn keys_pack_into_a_u64_until_a_word_does_not_fit() {
        let lm = ArpaLm::from_reader(ARPA.as_bytes(), "t").unwrap();
        assert!(matches!(lm.prob, Grams::Packed(_)));
        assert_eq!(unpack(pack(&[0, 7, 254]).unwrap()), [0, 7, 254]);
        assert_eq!(pack(&[255]), None);
        // 300 unigrams: the table turns into vectors and scores the same
        let mut big = String::from("\\data\\\n\n\\1-grams:\n");
        for i in 0..300 {
            big += &format!("-2.5\tw{i}\t-0.1\n");
        }
        big += "\n\\2-grams:\n-0.2\tw299 w0\n\n\\end\\\n";
        let lm = ArpaLm::from_reader(big.as_bytes(), "big").unwrap();
        assert!(matches!(lm.prob, Grams::Wide(_)));
        let (a, b) = (lm.id("w299").unwrap(), lm.id("w0").unwrap());
        assert!((lm.score(&[a], b) - LN10 * -0.2).abs() < 1e-6);
        assert!((lm.score(&[b], a) - LN10 * (-0.1 - 2.5)).abs() < 1e-6);
    }

    #[test]
    fn gzipped_arpa_reads_the_same() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("ctc-lm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.arpa.gz");
        let mut e = flate2::write::GzEncoder::new(
            std::fs::File::create(&p).unwrap(),
            flate2::Compression::fast(),
        );
        e.write_all(ARPA.as_bytes()).unwrap();
        e.finish().unwrap();
        let lm = load(&p).unwrap();
        assert_eq!((lm.order, lm.prob.len()), (2, 8));
        assert!(Arc::ptr_eq(&lm, &load(&p).unwrap()), "read once");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rows_are_cut_to_the_inked_frames_plus_two() {
        // k 1: frames 0..10, class 0 (a letter) likeliest at 4 and 5 only, blank 1 elsewhere
        let idx: Vec<u16> = (0..10).map(|t| u16::from(!(4..6).contains(&t))).collect();
        let lp = vec![0u8; 10];
        let m = Matrix {
            idx: &idx,
            lp: &lp,
            k: 1,
        };
        let rows = dense_rows(&m, 2, 1).unwrap();
        assert_eq!(rows.len(), 2 * 6);
        assert_eq!(rows[..2], [-FLOOR as f32, 0.0]);
        let blank = vec![1u16; 4];
        assert!(
            dense_rows(
                &Matrix {
                    idx: &blank,
                    lp: &lp[..4],
                    k: 1
                },
                2,
                1
            )
            .is_none()
        );
    }

    #[test]
    fn relabel_in_parallel_equals_one_thread() {
        use base64::Engine as _;
        // classes: a 0, b 1, space 2, blank 3; each line's matrix is peaked on its own sequence, so the lines differ
        let seqs: [&[usize]; 7] = [
            &[0, 3, 1, 3, 0],
            &[1, 1, 3, 0, 1],
            &[0, 3, 2, 3, 1],
            &[1, 3, 0, 3, 3],
            &[0, 0, 3, 1, 1],
            &[3, 3, 3, 3, 3],
            &[0, 3, 1, 3, 1],
        ];
        let q = |p: f32| (-p.ln() * 16.0).round() as u8;
        let (mut blob, mut lines) = (vec![], vec![]);
        for (i, seq) in seqs.iter().enumerate() {
            let off = blob.len();
            let ids = seq
                .iter()
                .flat_map(|_| (0..4u16).flat_map(u16::to_le_bytes));
            let lp: Vec<u8> = seq
                .iter()
                .flat_map(|&c| (0..4).map(move |j| q(if j == c { 0.9 } else { 0.0333 })))
                .collect();
            blob.extend(ids);
            blob.extend(lp);
            lines.push(json!({
                "id": format!("l{i}"), "order": i, "baseline": [[0, 10], [50, 10]], "polygon": [[0, 0], [50, 0], [50, 10]],
                "bbox": {"x": 0, "y": 10 * i, "w": 50, "h": 10}, "text": "a", "conf": 0.5,
                "logits": {"frames": 5, "k": 4, "fx": [0, 10, 20, 30, 40], "fy": [5, 5, 5, 5, 5], "off": off, "len": 3 * 5 * 4}
            }));
        }
        let pero = json!({
            "version": 2, "page": {"id": "p", "w": 100, "h": 100},
            "engine": {"creator": "c", "name": "n", "version": "1", "model": "m", "processed_at": "t"},
            "print_space": {"x": 0, "y": 0, "w": 100, "h": 100}, "alphabet": ["a", "b", " ", "<blank>"],
            "regions": [{"id": "r", "order": 0, "polygon": [[0, 0], [100, 0], [100, 100]],
                "bbox": {"x": 0, "y": 0, "w": 100, "h": 100}, "lines": lines}],
            pero::BLOB_KEY: base64::engine::general_purpose::STANDARD.encode(&blob),
        });
        let lm = ArpaLm::from_reader(ARPA.as_bytes(), "t").unwrap();
        let run = |threads| {
            let mut v = pero.clone();
            let stats = relabel_with(&mut v, &lm, Beam::default(), &HashMap::new(), &[], threads);
            (v, stats.unwrap())
        };
        let one = run(1);
        assert!(one.1["changed"].as_u64().unwrap() > 1, "{}", one.1);
        // more threads than lines too
        for n in [2, 3, 7, 16] {
            assert_eq!(run(n), one, "{n} threads");
        }
    }
}
