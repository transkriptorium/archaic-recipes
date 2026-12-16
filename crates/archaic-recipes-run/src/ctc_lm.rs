//! Line text from PERO's v2 recognition matrix (`docs/PERO_V2.md`) by CTC prefix beam search with a character n-gram LM (ARPA) fused in, the
//! decoder the fast tier was measured with (same arithmetic in f32 natural log, same hash map, so ties break the same way). `relabel`
//! puts the decoded text on every line of a PERO result, its words cut from the CTC alignment of that text (`align`).
use crate::align::{self, FLOOR, Matrix};
use crate::pero::{self, Line, PeroPage, Word};
use rustc_hash::FxHashMap;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const NEG_INF: f32 = f32::NEG_INFINITY;
const LN10: f32 = std::f32::consts::LN_10;
/// LM id of a token the LM does not know.
const UNK: u32 = u32::MAX;
/// How a space is written in the LM's text (the PyLaia/Kaldi convention).
pub const SPACE: &str = "<space>";

/// Back-off n-gram LM read from ARPA text (any order); scores are natural-log probabilities.
pub struct ArpaLm {
    vocab: FxHashMap<String, u32>,
    prob: FxHashMap<Vec<u32>, f32>, // log10
    bow: FxHashMap<Vec<u32>, f32>,  // log10
    order: usize,
    unk_logp: f32,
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

    /// ARPA text from any reader (`name` is for the error messages).
    pub fn from_reader(r: impl BufRead, name: &str) -> Result<Self, String> {
        let bad = |what: &str, line: &str| format!("{name}: bad {what}: {line}");
        let mut vocab: FxHashMap<String, u32> = FxHashMap::default();
        let (mut prob, mut bow) = (FxHashMap::default(), FxHashMap::default());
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
            .and_then(|&u| prob.get(&vec![u]).copied())
            .unwrap_or(-99.0);
        Ok(ArpaLm {
            vocab,
            prob,
            bow,
            order,
            unk_logp,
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
            back += self.bow.get(h).copied().unwrap_or(0.0);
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
    /// `symbols[c]` is class `c`'s token as the LM writes it (the space as [`SPACE`]).
    pub fn new(lm: &'a ArpaLm, symbols: &[&str]) -> Self {
        let sym2lm = symbols.iter().map(|w| lm.id(w).unwrap_or(UNK)).collect();
        Fusion { lm, sym2lm }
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

/// The best labelling (class ids, blanks and repeats removed) of a dense `frames x c` matrix of natural-log posteriors, row-major.
pub fn beam_search(
    lp: &[f32],
    c: usize,
    blank: usize,
    p: Beam,
    fusion: Option<&Fusion>,
) -> Vec<u32> {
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
                                let w = f.sym2lm[k];
                                (
                                    f.lm.push(&b.lm_state, w),
                                    b.lm_score + f.lm.score(&b.lm_state, w),
                                )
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
    out.into_iter().next().map(|h| h.0).unwrap_or_default()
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

/// The words of `text` cut from its CTC alignment on the line's matrix: a word's box spans the page x of its frames (`align::spans`) and the line's
/// height, its WC the mean of its characters' PERO confidences. `None` when the text does not fit the frames.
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
        let wc = conf[a..b].iter().sum::<f64>() / (b - a) as f64;
        out.push(Word {
            text: chars[a..b].iter().collect(),
            x: x0,
            y: l.bbox.y,
            w: (x1 - x0).max(1),
            h: l.bbox.h,
            wc: serde_json::Number::from_f64((wc * 1e4).round() / 1e4)?,
            chars: conf[a..b].to_vec(),
            x_end: None,
        });
        a = b;
    }
    Some(out)
}

/// Every line of a PERO v2 result (read with its blob) that has a matrix gets the LM decode as its text, its words cut from the alignment of that
/// text, its `char_conf` emptied (it was PERO's text's). A line whose decode is PERO's own text, or does not fit the frames, is left as
/// it is. A result without a matrix is left as it is (stats `no_matrix` say why).
pub fn relabel(pero: &mut Json, lm: &ArpaLm, p: Beam) -> Result<Json, String> {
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
        .map(|s| if s == " " { SPACE } else { s.as_str() })
        .collect();
    let fusion = Fusion::new(lm, &symbols);
    let alphabet: HashMap<char, u16> = page.alphabet[..blank]
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let mut c = s.chars();
            let ch = c.next()?;
            c.next().is_none().then_some((ch, i as u16))
        })
        .collect();
    let (mut lines, mut changed, mut unaligned) = (0, 0, 0);
    for (ri, r) in page.regions.iter().enumerate() {
        for (li, l) in r.lines.iter().enumerate() {
            let Some(lg) = &l.logits else { continue };
            let (idx, lp) = lg.matrix(&blob)?;
            let m = Matrix {
                idx: &idx,
                lp: &lp,
                k: lg.k as usize,
            };
            lines += 1;
            let Some(rows) = dense_rows(&m, classes, blank) else {
                continue;
            };
            let text: String = beam_search(&rows, classes, blank, p, Some(&fusion))
                .into_iter()
                .map(|c| page.alphabet[c as usize].as_str())
                .collect();
            if text == l.text {
                continue;
            }
            // an empty decode empties the line (the merge then drops it)
            let ws = match text.trim().is_empty() {
                true => Some(vec![]),
                false => words(&m, l, &text, &alphabet, classes),
            };
            let Some(ws) = ws else {
                unaligned += 1;
                continue;
            };
            let at = &mut pero["regions"][ri]["lines"][li];
            at["text"] = text.into();
            at["words"] = serde_json::to_value(ws).map_err(|e| e.to_string())?;
            at["char_conf"] = json!([]);
            changed += 1;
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
        assert_eq!(beam_search(&m, 3, 0, Beam::default(), None), [1, 1, 2]);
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
        let f = Fusion::new(&lm, &["a", "b", "<blank>"]);
        let p = Beam {
            beta: 0.0,
            ..Beam::default()
        };
        assert_eq!(beam_search(&rows, 3, 2, p, Some(&f)), [0, 1]);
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
}
