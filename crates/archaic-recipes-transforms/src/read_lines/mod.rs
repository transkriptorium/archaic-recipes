//! Port of the BNE `read_lines` pass (`qwen_lines.py`, `qwen_lines_svc.py`, `loop_guard.py`): Qwen reads the text of every PERO line
//! from the line's polygon crop; PERO keeps the geometry, the order and a fallback for lines Qwen garbles. One chat request per line,
//! all in one batch; the answers are consumed in line order, so the output does not depend on the order they arrive in.
//! shortcut: `LINE_PROMPT` (the JSON prompts) and `CROP=band` are research cells of the Python and stay unported; `from_json` rejects them.
mod loop_guard;

use crate::TransformError;
use crate::alto_merge::{El, parse, round_even, ser};
use crate::chat::{ChatClient, ChatRequest, Content, Msg, Part, Role};
use crate::pil::{self, Filter};
use crate::text::{category, is_latin, name, opcodes, ratio};
use crate::tokenizer::Pieces;
use crate::watermark::{Class, classify};
use image::{DynamicImage, Rgb, RgbImage};
use loop_guard::{cap_bytes, cap_trim, lead_tail_start, loop_reasons, trunc_word};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::LazyLock;
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

const PAD: i64 = 1;
const PROMPT: &str = "transcribe only the one text line in this image; output exactly one line";
const MODEL: &str = "Qwen/Qwen3-VL-8B-Instruct";
/// Cyrillic and Greek look-alikes and their Latin twins (zipped, so the longer string's tail would be dropped as in Python).
const HOMO_FROM: &str = "АВЕКМНОРСТХУЅІЈаеорсухіјѕԁмтнкΑΒΕΖΗΙΚΜΝΟΡΤΥΧοιρνκ";
const HOMO_TO: &str = "ABEKMHOPCTXYSIJaeopcyxijsdmthkABEZHIKMNOPTYXoipvk";
const DASHES: &str = "\u{4e00}\u{30fc}\u{2500}\u{2015}\u{2501}\u{ff0d}";

static HOMO: LazyLock<HashMap<char, char>> =
    LazyLock::new(|| HOMO_FROM.chars().zip(HOMO_TO.chars()).collect());

/// A line taller than this many times the page's median line height is cropped as a widened box (0 = off).
#[nutype::nutype(
    validate(finite, greater_or_equal = 0.0),
    default = 2.0,
    derive(Debug, Clone, Copy, PartialEq, Default, TryFrom)
)]
pub struct TallLine(f64);

/// A tall line's box grows by this many heights on each side.
#[nutype::nutype(
    validate(finite, greater_or_equal = 0.0),
    default = 1.0,
    derive(Debug, Clone, Copy, PartialEq, Default, TryFrom)
)]
pub struct TallWiden(f64);

#[derive(Debug, Clone, Default)]
pub struct ReadLinesParams {
    pub tall_line: TallLine,
    pub tall_widen: TallWiden,
    /// The model's `tokenizer.json`; the transform falls back to `QWEN_TOKENIZER`.
    pub tokenizer: Option<PathBuf>,
}

impl ReadLinesParams {
    /// `TALL_LINE`, `TALL_WIDEN` as `tall_line`, `tall_widen`; `LINE_PROMPT` and `CROP` only at their one supported value. An unknown key is an error.
    pub fn from_json(j: &Value) -> Result<Self, String> {
        let mut p = Self::default();
        let Some(m) = j.as_object() else {
            return if j.is_null() {
                Ok(p)
            } else {
                Err("read_lines params must be an object".into())
            };
        };
        for (k, v) in m {
            let num = || {
                v.as_f64()
                    .ok_or(format!("read_lines param `{k}` must be a number"))
            };
            match k.as_str() {
                "tall_line" => {
                    p.tall_line =
                        TallLine::try_new(num()?).map_err(|e| format!("tall_line: {e}"))?
                }
                "tall_widen" => {
                    p.tall_widen =
                        TallWiden::try_new(num()?).map_err(|e| format!("tall_widen: {e}"))?
                }
                "tokenizer" => {
                    p.tokenizer = Some(v.as_str().ok_or("`tokenizer` must be a path")?.into())
                }
                "LINE_PROMPT" if v == "current" => {}
                "CROP" if v == "polygon" => {}
                "LINE_PROMPT" | "CROP" => {
                    return Err(format!(
                        "read_lines supports only {k}={}",
                        if k == "CROP" { "polygon" } else { "current" }
                    ));
                }
                _ => return Err(format!("unknown read_lines param `{k}`")),
            }
        }
        Ok(p)
    }
}

pub struct ReadLinesOut {
    pub alto: String,
    /// Lines whose text is PERO's (`source != "qwen"` in the Python sidecar): `finalise` records them as the PERO engine's.
    pub pero_fallback_ids: Vec<String>,
    pub stats: Value,
    /// The Python's `pero_lines.jsonl` rows: line_id, page_key, text, qwen_text, source, guard.
    pub sidecar: Vec<Value>,
}

// ---- Python string semantics

/// `str.isspace`: Unicode White_Space plus U+001C..U+001F.
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub(crate) fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.isalnum`: a letter or a number.
pub(crate) fn py_isalnum(c: char) -> bool {
    let k = category(c);
    k.starts_with('L') || k.starts_with('N')
}

/// `re.finditer(r'\S+', s)`: (start, end, word), positions in characters.
fn words_of(s: &str) -> Vec<(usize, usize, String)> {
    let (mut out, mut cur): (Vec<_>, Option<(usize, String)>) = (vec![], None);
    let mut n = 0;
    for (i, c) in s.chars().enumerate() {
        n = i + 1;
        if is_space(c) {
            if let Some((a, w)) = cur.take() {
                out.push((a, i, w));
            }
        } else {
            cur.get_or_insert((i, String::new())).1.push(c);
        }
    }
    if let Some((a, w)) = cur {
        out.push((a, n, w));
    }
    out
}

pub(crate) fn split_ws(s: &str) -> Vec<String> {
    words_of(s).into_iter().map(|w| w.2).collect()
}

/// `fold`: NFKD without combining marks, lower case, white space collapsed, stripped.
pub(crate) fn fold(s: &str) -> String {
    let t: String = s
        .nfkd()
        .filter(|&c| canonical_combining_class(c) == 0)
        .collect::<String>()
        .to_lowercase();
    split_ws(&t).join(" ")
}

/// Letters outside Latin script; `ºª`, punctuation, digits and marks are ignored.
fn nonlatin(t: &str) -> Vec<char> {
    t.chars()
        .filter(|&c| {
            !"ºª".contains(c)
                && category(c).starts_with('L')
                && !name(c).is_some_and(|n| n.contains("LATIN"))
        })
        .collect()
}

/// Python `round(v, 5)`: the float nearest the correctly rounded decimal.
fn round5(v: f64) -> f64 {
    format!("{v:.5}").parse().unwrap_or(v)
}

fn homofold(txt: &str, pero: &str) -> (String, u64, u64) {
    // re.split(r'(\s+)', txt): words and white-space separators alternate
    let mut parts: Vec<String> = vec![];
    let mut sep = false;
    for c in txt.chars() {
        if parts.is_empty() || is_space(c) != sep {
            if parts.is_empty() && is_space(c) {
                parts.push(String::new());
            }
            parts.push(String::new());
            sep = is_space(c);
        }
        parts.last_mut().unwrap().push(c);
    }
    let pw = split_ws(pero);
    let (mut n, mut nc) = (0, 0);
    for i in 0..parts.len() {
        let nl = nonlatin(&parts[i]);
        if nl.is_empty() || !nl.iter().all(|c| HOMO.contains_key(c)) {
            continue;
        }
        let ctx = parts[i].chars().any(is_latin)
            || parts
                .iter()
                .enumerate()
                .any(|(j, x)| j != i && x.chars().any(is_latin))
            || pero.chars().any(is_latin);
        if !ctx {
            continue;
        }
        let mut f: String = parts[i]
            .chars()
            .map(|c| *HOMO.get(&c).unwrap_or(&c))
            .collect();
        n += 1;
        if let Some(s) = pw
            .iter()
            .find(|p| **p != f && p.to_lowercase() == f.to_lowercase())
        {
            f = s.clone();
            nc += 1;
        }
        parts[i] = f;
    }
    (parts.concat(), n, nc)
}

/// The dash look-alikes become an EM DASH (one to one, so character offsets stay).
fn dashes(txt: &str) -> (String, u64) {
    let n = txt.chars().filter(|c| DASHES.contains(*c)).count() as u64;
    (
        txt.chars()
            .map(|c| if DASHES.contains(c) { '\u{2014}' } else { c })
            .collect(),
        n,
    )
}

/// Cyrillic б next to a digit or a dot is a 6 (the look-around reads the original text).
fn be6(txt: &str) -> (String, u64) {
    let cs: Vec<char> = txt.chars().collect();
    let dd = |c: char| c.is_ascii_digit() || c == '.';
    let mut n = 0;
    let out = (0..cs.len())
        .map(|i| {
            if cs[i] == '\u{431}'
                && ((i > 0 && dd(cs[i - 1])) || (i + 1 < cs.len() && dd(cs[i + 1])))
            {
                n += 1;
                '6'
            } else {
                cs[i]
            }
        })
        .collect();
    (out, n)
}

/// `REP = (.)\1{40,}`: where the first run of 41 equal characters (not a newline) starts.
fn rep_start(txt: &str) -> Option<usize> {
    let cs: Vec<char> = txt.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let mut j = i + 1;
        while j < cs.len() && cs[j] == cs[i] {
            j += 1;
        }
        if j - i >= 41 && cs[i] != '\n' {
            return Some(i);
        }
        i = j;
    }
    None
}

/// The segment of a multi-line answer closest to PERO's text: `(char offset in the answer, segment)`.
fn best_segment(txt: &str, pero: &str) -> (usize, String, usize) {
    let (mut segs, mut start, mut cur): (Vec<(usize, String)>, usize, String) =
        (vec![], 0, String::new());
    for (i, c) in txt.chars().chain(['\n']).enumerate() {
        if c == '\n' {
            if !strip(&cur).is_empty() {
                segs.push((start, std::mem::take(&mut cur)));
            }
            cur.clear();
            start = i + 1;
        } else {
            cur.push(c);
        }
    }
    let n = segs.len();
    let mut best = 0;
    if !pero.is_empty() {
        let mut top = f64::NEG_INFINITY;
        for (k, (_, s)) in segs.iter().enumerate() {
            let r = ratio(&fold(s), &fold(pero));
            if r > top {
                (top, best) = (r, k);
            }
        }
    }
    let (off, s) = segs.swap_remove(best);
    (off, s, n)
}

/// `np.add.reduce` on a float64 vector (pairwise summation, blocks of 8 below 128 values).
fn np_sum(a: &[f64]) -> f64 {
    if a.len() < 8 {
        return a.iter().fold(0.0, |s, v| s + v);
    }
    if a.len() <= 128 {
        let mut r: [f64; 8] = a[..8].try_into().unwrap();
        let mut i = 8;
        while i < a.len() - a.len() % 8 {
            for (j, rj) in r.iter_mut().enumerate() {
                *rj += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        for v in &a[i..] {
            res += v;
        }
        return res;
    }
    let mut n2 = a.len() / 2;
    n2 -= n2 % 8;
    np_sum(&a[..n2]) + np_sum(&a[n2..])
}

pub(crate) fn np_median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

// ---- lines

struct Word {
    text: String,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    wc: Option<String>,
}

struct Line {
    path: Vec<usize>,
    id: String,
    poly: Option<Vec<(f64, f64)>>,
    words: Vec<Word>,
    pero: String,
    bx: [i64; 4],
    qwen: String,
    guard: Map<String, Value>,
    wc: Vec<f64>,
    fallback: bool,
    cap_tail_n: usize,
    read: bool,
}

fn int(e: &El, k: &str) -> Result<i64, TransformError> {
    e.get(k)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v as i64)
        .ok_or_else(|| TransformError::Input(format!("{} lacks a number in {k}", e.name)))
}

fn collect(e: &El, path: &mut Vec<usize>, out: &mut Vec<Line>) -> Result<(), TransformError> {
    for (i, k) in e.kids.iter().enumerate() {
        path.push(i);
        if k.name == "TextLine" && e.get("TYPE") != Some("table_cell") {
            let poly = match k
                .kids
                .iter()
                .find(|s| s.name == "Shape")
                .and_then(|s| s.kids.iter().find(|p| p.name == "Polygon"))
            {
                None => None,
                Some(pe) => Some(
                    pe.get("POINTS")
                        .unwrap_or("")
                        .split_whitespace()
                        .map(|p| {
                            let mut it = p.split(',').map(|v| v.trim().parse::<f64>());
                            match (it.next(), it.next()) {
                                (Some(Ok(x)), Some(Ok(y))) => Ok((x, y)),
                                _ => Err(TransformError::Input(format!("bad polygon point `{p}`"))),
                            }
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                ),
            };
            let mut words = vec![];
            for s in k.kids.iter().filter(|s| s.name == "String") {
                words.push(Word {
                    text: s.get("CONTENT").unwrap_or("").into(),
                    x: int(s, "HPOS")?,
                    y: int(s, "VPOS")?,
                    w: int(s, "WIDTH")?,
                    h: int(s, "HEIGHT")?,
                    wc: s.get("WC").map(String::from),
                });
            }
            let pero = words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            out.push(Line {
                path: path.clone(),
                id: k.get("ID").unwrap_or("").into(),
                poly,
                words,
                pero,
                bx: [
                    int(k, "HPOS")?,
                    int(k, "VPOS")?,
                    int(k, "WIDTH")?,
                    int(k, "HEIGHT")?,
                ],
                qwen: String::new(),
                guard: Map::new(),
                wc: vec![],
                fallback: false,
                cap_tail_n: 0,
                read: false,
            });
        }
        collect(k, path, out)?;
        path.pop();
    }
    Ok(())
}

fn at_mut<'a>(root: &'a mut El, path: &[usize]) -> &'a mut El {
    path.iter().fold(root, |e, &i| &mut e.kids[i])
}

// ---- crops

fn crop_err() -> TransformError {
    TransformError::Input("line crop is outside the image".into())
}

/// `crop()`: the polygon's box plus PAD, the outside of the polygon filled with the crop's 90th percentile colour.
pub(crate) fn crop_polygon(im: &RgbImage, poly: &[(f64, f64)]) -> Result<RgbImage, TransformError> {
    let (w, h) = (i64::from(im.width()), i64::from(im.height()));
    let xs = poly.iter().map(|p| p.0);
    let ys = poly.iter().map(|p| p.1);
    let (x0, x1) = (
        xs.clone().fold(f64::INFINITY, f64::min),
        xs.fold(f64::NEG_INFINITY, f64::max),
    );
    let (y0, y1) = (
        ys.clone().fold(f64::INFINITY, f64::min),
        ys.fold(f64::NEG_INFINITY, f64::max),
    );
    let (cx0, cy0) = (
        (x0.floor() as i64 - PAD).max(0),
        (y0.floor() as i64 - PAD).max(0),
    );
    let c = pil::crop_clamped(
        im,
        cx0,
        cy0,
        w.min(x1.ceil() as i64 + PAD + 1),
        h.min(y1.ceil() as i64 + PAD + 1),
    )
    .ok_or_else(crop_err)?;
    if c.width() < 4 || c.height() < 4 {
        return pil::resize(&c, c.width().max(4), c.height().max(4), Filter::Bicubic)
            .ok_or_else(crop_err);
    }
    let pts: Vec<(f64, f64)> = poly
        .iter()
        .map(|&(x, y)| (x - cx0 as f64, y - cy0 as f64))
        .collect();
    let mask = pil::polygon_mask(c.width(), c.height(), &pts);
    let bg = pil::percentile_per_channel(&c, 90.0).ok_or_else(crop_err)?;
    let fill = RgbImage::from_pixel(c.width(), c.height(), Rgb(bg));
    Ok(pil::composite(&c, &fill, &mask))
}

/// A display line (masthead): the box widened by `widen` heights on each side, not masked.
pub(crate) fn crop_tall(
    im: &RgbImage,
    b: [i64; 4],
    widen: f64,
) -> Result<RgbImage, TransformError> {
    let [x, y, w, h] = b;
    let m = (widen * h as f64) as i64;
    pil::crop_clamped(
        im,
        (x - m).max(0),
        (y - PAD).max(0),
        i64::from(im.width()).min(x + w + m),
        i64::from(im.height()).min(y + h + PAD + 1),
    )
    .ok_or_else(crop_err)
}

// ---- counters

const COUNTERS: [&str; 33] = [
    "json_salvaged",
    "lines",
    "dash_normalised",
    "homoglyph_folded_words",
    "homoglyph_case_from_pero",
    "be_to_6",
    "pero_fallback_lines",
    "loop_fallback",
    "cap_trimmed",
    "loop_len_only",
    "loop_len_exempt_watermark",
    "bytes_capped",
    "tall_lines",
    "bleed_fallback",
    "qwen_alternatives",
    "nonlatin_chars",
    "nonlatin_lines",
    "qwen_words_inserted",
    "pero_words_dropped_by_qwen",
    "rebuild_eq_pero_raw",
    "rebuild_eq_pero_alto",
    "newline_guard",
    "overlong_flag",
    "repeat_stop",
    "cap_hit",
    "empty_fallback_pero",
    "bleed",
    "alternatives",
    "words",
    "words_1to1_geometry",
    "words_proportional_geometry",
    "wc_from_tokens",
    "wc_fallback_line_mean",
];

struct Stats {
    n: BTreeMap<&'static str, u64>,
    examples: Vec<Value>,
}

impl Stats {
    fn add(&mut self, k: &'static str, v: u64) {
        *self
            .n
            .get_mut(k)
            .unwrap_or_else(|| panic!("no counter {k}")) += v;
    }
}

// ---- the reply of one line

struct Reply<'a> {
    text: &'a str,
    length_cut: bool,
    toks: Vec<(usize, usize, Option<f64>)>,
    aligned: bool,
}

/// Guards, folds and word confidences of one line's answer (`for (key, l, _, sp), o in zip(jobs, outs)`).
fn digest(
    l: &mut Line,
    r: &Reply,
    page: &str,
    cpp_median: f64,
    st: &mut Stats,
) -> Result<(), TransformError> {
    st.add("cap_hit", u64::from(r.length_cut));
    let mut txt = r.text.to_string();
    let mut off = 0;
    if let Some(s) = rep_start(&txt) {
        txt = txt.chars().take(s + 40).collect();
        st.add("repeat_stop", 1);
    }
    if strip(&txt).contains('\n') {
        let (o, s, n) = best_segment(&txt, &l.pero);
        (off, txt) = (o, s);
        l.guard.insert("newline".into(), json!(n));
        st.add("newline_guard", 1);
    }
    off += txt.chars().count() - txt.trim_start_matches(is_space).chars().count();
    txt = strip(&txt).to_string();
    let (t, nd) = dashes(&txt);
    txt = t;
    st.add("dash_normalised", nd);
    let (t, nb) = be6(&txt);
    txt = t;
    st.add("be_to_6", nb);
    let (t, nh, nc) = homofold(&txt, &l.pero);
    txt = t;
    st.add("homoglyph_folded_words", nh);
    st.add("homoglyph_case_from_pero", nc);
    if nonlatin(&txt).iter().any(|c| !HOMO.contains_key(c))
        && !strip(&l.pero).is_empty()
        && nonlatin(&l.pero).is_empty()
    {
        l.fallback = true;
        st.add("pero_fallback_lines", 1);
    }
    let mut lr = loop_reasons(&txt, &l.pero, r.length_cut);
    if lr == ["len>2xPERO+20"] && matches!(classify(&txt, None), Some(Class::A | Class::B)) {
        lr.clear();
        st.add("loop_len_exempt_watermark", 1);
    }
    if lr == ["len>2xPERO+20"] {
        st.add("loop_len_only", 1);
    }
    if lr == ["cap_hit"]
        && let Some(ct) = cap_trim(&txt, &l.pero)
    {
        let cut = lead_tail_start(&txt).unwrap_or(0);
        let n_content = words_of(&txt.chars().take(cut).collect::<String>()).len();
        txt = ct;
        lr.clear();
        l.cap_tail_n = split_ws(&txt).len().saturating_sub(n_content);
        l.guard.insert("cap_trimmed".into(), json!(true));
        st.add("cap_trimmed", 1);
    }
    if !lr.is_empty() {
        st.add("loop_fallback", 1);
        l.guard.insert("loop".into(), json!(lr));
        l.fallback = true;
    }
    let nl = nonlatin(&txt);
    if !nl.is_empty() {
        st.add("nonlatin_chars", nl.len() as u64);
        st.add("nonlatin_lines", 1);
        if st.examples.len() < 10 {
            let mut set = nl.clone();
            set.sort_unstable();
            set.dedup();
            st.examples.push(json!({
                "page": page, "line": l.id,
                "qwen": txt.chars().take(80).collect::<String>(),
                "pero": l.pero.chars().take(80).collect::<String>(),
                "chars": set.iter().take(4).map(|c| format!("{c} {}", name(*c).unwrap_or_else(|| "?".into()))).collect::<Vec<_>>(),
            }));
        }
    }
    let tl = txt.chars().count() as f64;
    if !txt.is_empty()
        && cpp_median != 0.0
        && tl / l.bx[2].max(1) as f64 > 2.5 * cpp_median
        && tl > 1.8 * l.pero.chars().count() as f64 + 10.0
    {
        l.guard.insert("overlong".into(), json!(true));
        st.add("overlong_flag", 1);
    }
    let mut wc: Vec<Option<f64>> = words_of(&txt)
        .iter()
        .map(|(s, e, _)| {
            let (a, b) = (off + s, off + e);
            let lps: Vec<f64> = if r.aligned {
                r.toks
                    .iter()
                    .filter(|(ts, te, lp)| lp.is_some() && *ts < b && *te > a)
                    .map(|t| t.2.unwrap().exp())
                    .collect()
            } else {
                vec![]
            };
            lps.into_iter().reduce(f64::min)
        })
        .collect();
    if l.cap_tail_n > 0 {
        // cap_trim's tail words come from PERO's reading: PERO's word confidence
        let tw = split_ws(&txt);
        for k in wc.len() - l.cap_tail_n..wc.len() {
            let m = l
                .words
                .iter()
                .rev()
                .find(|w| w.text == tw[k] && w.wc.as_deref().is_some_and(|v| !v.is_empty()));
            if let Some(w) = m {
                let v = w.wc.as_deref().unwrap();
                wc[k] = Some(
                    v.trim()
                        .parse()
                        .map_err(|_| TransformError::Input(format!("bad WC `{v}`")))?,
                );
            }
        }
    }
    let wc: Vec<f64> = if !r.aligned || wc.iter().any(Option::is_none) {
        let all: Vec<f64> = r.toks.iter().filter_map(|t| t.2).map(f64::exp).collect();
        let fb = if all.is_empty() {
            0.0
        } else {
            np_sum(&all) / all.len() as f64
        };
        st.add(
            "wc_fallback_line_mean",
            wc.iter().filter(|v| v.is_none()).count() as u64,
        );
        wc.into_iter().map(|v| v.unwrap_or(fb)).collect()
    } else {
        wc.into_iter().map(Option::unwrap).collect()
    };
    st.add("wc_from_tokens", wc.len() as u64);
    l.wc = wc;
    l.qwen = txt;
    Ok(())
}

// ---- the ALTO rewrite

/// x, y, width, height of a Qwen word's box, and whether it is PERO's own box (one to one).
type Geo = (i64, i64, i64, i64, bool);

fn pur(prefix: &str, v: f64) -> String {
    format!("{prefix} WC={v:.2}")
}

fn alt(purpose: String, text: &str) -> El {
    let mut a = El::new("ALTERNATIVE");
    a.set("PURPOSE", purpose);
    a.text = text.into();
    a.open = text.is_empty();
    a
}

fn pf(s: &str) -> Result<f64, TransformError> {
    s.trim()
        .parse()
        .map_err(|_| TransformError::Input(format!("bad WC `{s}`")))
}

/// One String per Qwen word, geometry from PERO's words, PERO's reading kept as ALTERNATIVEs; returns the sidecar `source`.
fn rewrite(tl: &mut El, l: &Line, st: &mut Stats) -> Result<&'static str, TransformError> {
    let qw = split_ws(&l.qwen);
    let pw = &l.words;
    if qw.is_empty() {
        return Ok("pero");
    }
    if l.fallback {
        let ps: Vec<usize> = (0..tl.kids.len())
            .filter(|&i| tl.kids[i].name == "String")
            .collect();
        if ps.is_empty() {
            return Ok("pero");
        }
        for (k, w) in qw.iter().enumerate() {
            let s = ps[if qw.len() != ps.len() {
                (ps.len() - 1).min(k * ps.len() / qw.len())
            } else {
                k
            }];
            if tl.kids[s].get("CONTENT") == Some(w.as_str()) {
                continue;
            }
            tl.kids[s]
                .kids
                .push(alt(pur("qwen", l.wc[k]), &trunc_word(w)));
            st.add("qwen_alternatives", 1);
        }
        st.add("words", ps.len() as u64);
        return Ok("pero_fallback");
    }
    tl.kids
        .retain(|e| !matches!(e.name.as_str(), "String" | "SP" | "HYP"));
    let [lx, ly, lw, lh] = l.bx;
    let a: Vec<String> = pw.iter().map(|w| fold(&w.text)).collect();
    let b: Vec<String> = qw.iter().map(|w| fold(w)).collect();
    // geo: x, y, w, h, one-to-one; mapped[k]: the PERO words assigned to Qwen word k
    let mut geo: Vec<Option<Geo>> = vec![None; qw.len()];
    let mut mapped: Vec<Vec<usize>> = vec![vec![]; qw.len()];
    for (tag, i1, i2, j1, j2) in opcodes(&a, &b) {
        if matches!(tag, "equal" | "replace") && i2 - i1 == j2 - j1 {
            for k in 0..j2 - j1 {
                let p = &pw[i1 + k];
                geo[j1 + k] = Some((p.x, p.y, p.w, p.h, true));
                mapped[j1 + k].push(i1 + k);
            }
            continue;
        }
        if j2 > j1 {
            let (x0, x1, ys): (i64, i64, Vec<(i64, i64)>);
            if i2 > i1 {
                x0 = pw[i1].x;
                x1 = pw[i2 - 1].x + pw[i2 - 1].w;
                ys = pw[i1..i2].iter().map(|p| (p.y, p.h)).collect();
            } else {
                x0 = if i1 > 0 {
                    pw[i1 - 1].x + pw[i1 - 1].w
                } else {
                    lx
                };
                let mut e = if i1 < pw.len() { pw[i1].x } else { lx + lw };
                if e - x0 < 2 * (j2 - j1) as i64 {
                    e = x0 + 2 * (j2 - j1) as i64;
                }
                x1 = e;
                ys = vec![(ly, lh)];
            }
            let y = ys.iter().map(|p| p.0).min().unwrap();
            let hh = ys.iter().map(|p| p.0 + p.1).max().unwrap() - y;
            let n = qw[j1..j2].iter().map(|w| w.chars().count()).sum::<usize>() + (j2 - j1 - 1);
            let mut cur = x0 as f64;
            for k in j1..j2 {
                let wd = ((x1 - x0) * qw[k].chars().count() as i64) as f64 / n.max(1) as f64;
                geo[k] = Some((
                    round_even(cur) as i64,
                    y,
                    (round_even(wd) as i64).max(1),
                    hh,
                    false,
                ));
                cur += wd + (x1 - x0) as f64 / n.max(1) as f64;
            }
            for (i, p) in pw.iter().enumerate().take(i2).skip(i1) {
                let cx = p.x as f64 + p.w as f64 / 2.0;
                let dist = |k: usize| {
                    let g = geo[k].unwrap();
                    let (lo, hi) = (g.0 as f64, (g.0 + g.2) as f64);
                    if lo <= cx && cx <= hi {
                        0.0
                    } else {
                        (cx - lo).abs().min((cx - hi).abs())
                    }
                };
                let k = (j1..j2).fold((j1, f64::INFINITY), |(bk, bd), k| {
                    let d = dist(k);
                    if d < bd { (k, d) } else { (bk, bd) }
                });
                mapped[k.0].push(i);
            }
        } else {
            let k = if j1 > 0 { j1 - 1 } else { 0 };
            for i in i1..i2 {
                mapped[k].push(i);
                st.add("pero_words_dropped_by_qwen", 1);
            }
        }
    }
    let mut prev_end: Option<i64> = None;
    for (k, w) in qw.iter().enumerate() {
        let (x, y, wd, hh, one) = geo[k].expect("every Qwen word gets a box");
        if let Some(pe) = prev_end {
            let mut sp = El::new("SP");
            sp.set("HPOS", pe.to_string());
            sp.set("VPOS", y.to_string());
            sp.set("WIDTH", (x - pe).max(0).to_string());
            tl.kids.push(sp);
        }
        let mut s = El::new("String");
        s.set("CONTENT", w.as_str());
        s.set("HPOS", x.to_string());
        s.set("VPOS", y.to_string());
        s.set("WIDTH", wd.to_string());
        s.set("HEIGHT", hh.to_string());
        s.set("WC", format!("{:.4}", l.wc[k]));
        let mut mp = mapped[k].clone();
        mp.sort_unstable();
        if mp.is_empty() {
            s.kids.push(alt("pero WC=0".into(), ""));
            st.add("qwen_words_inserted", 1);
        } else if mp.iter().map(|&i| pw[i].text.as_str()).ne([w.as_str()]) {
            for &i in &mp {
                let v = match pw[i].wc.as_deref() {
                    None | Some("") => 0.0,
                    Some(v) => pf(v)?,
                };
                s.kids.push(alt(pur("pero", v), &pw[i].text));
                st.add("alternatives", 1);
            }
        }
        tl.kids.push(s);
        st.add("words", 1);
        st.add(
            if one {
                "words_1to1_geometry"
            } else {
                "words_proportional_geometry"
            },
            1,
        );
        prev_end = Some(x + wd);
    }
    Ok("qwen")
}

/// A remote rule: per String the pero ALTERNATIVE words if any, else CONTENT.
fn rebuild(tl: &El) -> String {
    let mut out: Vec<&str> = vec![];
    for s in tl.kids.iter().filter(|s| s.name == "String") {
        let alts: Vec<&El> = s
            .kids
            .iter()
            .filter(|a| {
                a.name == "ALTERNATIVE" && a.get("PURPOSE").unwrap_or("").starts_with("pero")
            })
            .collect();
        if alts.is_empty() {
            out.push(s.get("CONTENT").unwrap_or(""));
        } else {
            out.extend(
                alts.iter()
                    .map(|a| a.text.as_str())
                    .filter(|t| !t.is_empty()),
            );
        }
    }
    out.join(" ")
}

/// The writer guard: no CONTENT or ALTERNATIVE text over 200 UTF-8 bytes.
fn cap_all(e: &mut El, st: &mut Stats) {
    if e.name == "String"
        && let Some(c) = e.get("CONTENT").filter(|c| !c.is_empty())
    {
        let (v, cut) = cap_bytes(c);
        if cut {
            e.set("CONTENT", v);
            st.add("bytes_capped", 1);
        }
    } else if e.name == "ALTERNATIVE" && !e.text.is_empty() {
        let (v, cut) = cap_bytes(&e.text);
        if cut {
            e.text = v;
            st.add("bytes_capped", 1);
        }
    }
    for k in &mut e.kids {
        cap_all(k, st);
    }
}

/// Reads every line of one page's ALTO with Qwen. `page_id` labels the sidecar and the stats examples, `pero_raw` is PERO's raw line text by line id.
pub fn read_lines(
    alto: &str,
    image: &DynamicImage,
    pero_raw: &BTreeMap<String, String>,
    chat: &dyn ChatClient,
    pieces: &dyn Pieces,
    page_id: &str,
    p: &ReadLinesParams,
) -> Result<ReadLinesOut, TransformError> {
    let mut root = parse(alto)?;
    let mut lines = vec![];
    collect(&root, &mut vec![], &mut lines)?;
    let h_median = np_median(
        lines
            .iter()
            .filter(|l| l.bx[3] > 0)
            .map(|l| l.bx[3] as f64)
            .collect(),
    );
    let cpp_median = np_median(
        lines
            .iter()
            .filter(|l| !l.pero.is_empty())
            .map(|l| l.pero.chars().count() as f64 / l.bx[2].max(1) as f64)
            .collect(),
    );
    let mut st = Stats {
        n: COUNTERS.iter().map(|k| (*k, 0)).collect(),
        examples: vec![],
    };
    let im = image.to_rgb8();
    let (tall_line, tall_widen) = (p.tall_line.into_inner(), p.tall_widen.into_inner());
    let (mut jobs, mut reqs) = (vec![], vec![]);
    for (n, l) in lines.iter().enumerate() {
        let Some(poly) = l.poly.as_ref().filter(|p| p.len() >= 3) else {
            continue;
        };
        let tall = tall_line != 0.0 && h_median != 0.0 && l.bx[3] as f64 > tall_line * h_median;
        let c = if tall {
            st.add("tall_lines", 1);
            crop_tall(&im, l.bx, tall_widen)?
        } else {
            crop_polygon(&im, poly)?
        };
        let ratio = (f64::from(c.width()) / f64::from(c.height().max(1))).ceil() as u32;
        jobs.push(n);
        reqs.push(ChatRequest {
            messages: vec![Msg {
                role: Role::User,
                content: Content::Parts(vec![Part::Image(c), Part::Text(PROMPT.into())]),
            }],
            max_tokens: 512.min(32 + 4 * ratio),
            regex: None,
        });
    }
    st.add("lines", jobs.len() as u64);
    if !reqs.is_empty() {
        for (n, reply) in jobs.iter().zip(chat.chat_many(&reqs)) {
            let reply = reply
                .map_err(|e| TransformError::Input(format!("vLLM service request failed: {e}")))?;
            let ps = pieces
                .pieces(&reply.token_ids)
                .map_err(TransformError::Input)?;
            let mut pos = 0;
            let toks: Vec<_> = ps
                .iter()
                .zip(&reply.logprobs)
                .map(|(s, lp)| {
                    let a = pos;
                    pos += s.chars().count();
                    (a, pos, *lp)
                })
                .collect();
            let aligned =
                ps.concat().trim_end_matches(is_space) == reply.text.trim_end_matches(is_space);
            let r = Reply {
                text: &reply.text,
                length_cut: reply.finish_reason.as_deref() == Some("length"),
                toks,
                aligned,
            };
            digest(&mut lines[*n], &r, page_id, cpp_median, &mut st)?;
            lines[*n].read = true;
        }
    }
    let mut sidecar = vec![];
    for n in 0..lines.len() {
        if !lines[n].read {
            lines[n].guard.insert("not_read".into(), json!(true));
        }
        let fq = fold(&lines[n].qwen);
        let fp = fold(&lines[n].pero);
        let neighbours = [n.checked_sub(1), Some(n + 1)]
            .into_iter()
            .flatten()
            .filter(|&k| k < lines.len())
            .map(|k| fold(&lines[k].pero));
        let bleed = !fq.is_empty()
            && neighbours
                .into_iter()
                .any(|t| t.chars().count() >= 8 && fq.contains(&t) && !fp.contains(&t));
        let l = &mut lines[n];
        if bleed {
            st.add("bleed", 1);
            l.guard.insert("bleed".into(), json!(true));
            // only when Qwen's line is also longer than PERO's (extra words), so repeated table rows never fire
            if split_ws(&l.qwen).len() > split_ws(&l.pero).len() && !l.fallback {
                l.fallback = true;
                l.guard.insert("bleed_fallback".into(), json!(true));
                st.add("bleed_fallback", 1);
            }
        }
        let l = &lines[n];
        let tl = at_mut(&mut root, &l.path);
        let src = rewrite(tl, l, &mut st)?;
        if src == "pero" {
            st.add("empty_fallback_pero", 1);
        }
        let raw = pero_raw.get(&l.id).unwrap_or(&l.pero);
        let rb = rebuild(tl);
        st.add("rebuild_eq_pero_raw", u64::from(&rb == raw));
        st.add("rebuild_eq_pero_alto", u64::from(rb == l.pero));
        sidecar.push(json!({"line_id": l.id, "page_key": page_id, "text": raw, "qwen_text": l.qwen, "source": src, "guard": l.guard}));
    }
    cap_all(&mut root, &mut st);
    let textlines = lines.len() as f64;
    let rate = |k: &str| round5(st.n[k] as f64 / textlines.max(1.0));
    let mut stats = Map::new();
    stats.insert("line_prompt".into(), json!("current"));
    for (k, v) in &st.n {
        stats.insert((*k).into(), json!(v));
    }
    stats.extend([
        ("nonlatin_examples".to_string(), json!(st.examples)),
        ("pages".into(), json!(1)),
        ("model".into(), json!(MODEL)),
        ("prompt".into(), json!(PROMPT)),
        ("token_cap".into(), json!("min(512, 32 + 4*ceil(w/h))")),
        ("wc".into(), json!("min over the word tokens of exp(logprob)")),
        ("geometry".into(), json!("PERO word box where 1:1, else PERO span split by character counts")),
        ("crop".into(), json!("PERO polygon, PAD 1, no dilation, p90 fill")),
        ("bleed_definition".into(), json!("Qwen output contains a neighbour line's PERO text (>= 8 chars, folded) not in its own PERO text")),
        ("textlines".into(), json!(lines.len())),
        ("rebuild_rate_vs_pero_raw".into(), json!(rate("rebuild_eq_pero_raw"))),
        ("rebuild_rate_vs_pero_alto_words".into(), json!(rate("rebuild_eq_pero_alto"))),
    ]);
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
    ser(&root, &mut out);
    let pero_fallback_ids = sidecar
        .iter()
        .filter(|r| r["source"] != "qwen")
        .map(|r| r["line_id"].as_str().unwrap_or("").to_string())
        .collect();
    Ok(ReadLinesOut {
        alto: out,
        pero_fallback_ids,
        stats: Value::Object(stats),
        sidecar,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> Value {
        serde_json::from_str(&archaic_recipes_testkit::read(
            "oracle/read_lines_guard_vectors.json",
        ))
        .unwrap()
    }

    /// The text rules of `qwen_lines.py` against the Python run on the same inputs: the 41-repeat cut, dash look-alikes, the BE6 look-around,
    /// the homoglyph fold with case from PERO, and the non-Latin letters left.
    #[test]
    fn text_rules_match_python() {
        for c in vectors()["text"].as_array().unwrap() {
            let (txt, pero) = (c["txt"].as_str().unwrap(), c["pero"].as_str().unwrap());
            let rep = rep_start(txt);
            assert_eq!(json!(rep), c["rep"], "{txt:?}");
            let cut: String = match rep {
                Some(s) => txt.chars().take(s + 40).collect(),
                None => txt.into(),
            };
            assert_eq!(json!(cut), c["cut"], "{txt:?}");
            let (d, nd) = dashes(&cut);
            assert_eq!(
                (json!(d), json!(nd)),
                (c["dashed"].clone(), c["dashes"].clone()),
                "{txt:?}"
            );
            let (b, nb) = be6(&d);
            assert_eq!(
                (json!(b), json!(nb)),
                (c["be6"].clone(), c["nb"].clone()),
                "{txt:?}"
            );
            let (h, nh, nc) = homofold(&b, pero);
            assert_eq!(
                (json!(h), json!(nh), json!(nc)),
                (c["fold"].clone(), c["nh"].clone(), c["nc"].clone()),
                "{txt:?} / {pero:?}"
            );
            let nl: Vec<String> = nonlatin(&h).iter().map(char::to_string).collect();
            assert_eq!(json!(nl), c["nonlatin"], "{txt:?}");
        }
    }

    #[test]
    fn fold_and_segment_match_python() {
        for c in vectors()["fold"].as_array().unwrap() {
            assert_eq!(
                json!(fold(c["s"].as_str().unwrap())),
                c["want"],
                "{:?}",
                c["s"]
            );
        }
        for c in vectors()["segment"].as_array().unwrap() {
            let (off, s, n) = best_segment(c["txt"].as_str().unwrap(), c["pero"].as_str().unwrap());
            assert_eq!(json!([off, s, n]), c["want"], "{:?}", c["txt"]);
        }
    }

    #[test]
    fn numpy_sum_is_pairwise() {
        // 0.1 repeated: a left-to-right sum and numpy's blocked sum differ in the last place
        let a = vec![0.1; 100];
        assert_eq!(np_sum(&a), 9.999999999999998);
        assert_eq!(np_sum(&a) / 100.0, 0.09999999999999998);
        assert_eq!(np_sum(&[1.0, 2.0, 3.0]), 6.0);
        assert_eq!(np_median(vec![3.0, 1.0, 2.0, 10.0]), 2.5);
    }
}
