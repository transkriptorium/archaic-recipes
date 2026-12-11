//! `_build_one` of `table_matrix.py`: the straight-line matrix fit of one table frame (ruled lattice or rules and whitespace valleys,
//! rows and groups, key columns, header phrases and spans), returning the cells in crop coordinates and the `info` dict.
//! Follows the Python line by line, numpy semantics included: the float sums of `np.mean`/`np.sum` are numpy's pairwise ones, a matrix
//! product `pts @ M.T` is an FMA chain as OpenBLAS computes it, `sorted` and `Counter.most_common` keep their stable order.
//! Not ported (the recipe never sets them): the Gipuzkoa book branches (`BOOK`, `ENTRY_NUMBERS`, `BOOK_ROW_RULES`, template separators,
//! `_rule_slant`); `TmParams::entry_numbers` and `wbox_ink` make the fit an error instead of a silent default.
//! shortcut: a window or slice that numpy would reject (empty `max`, mismatched broadcast) is an `Err`, where the Python raises.
use super::cv::{self, Img, Plane};
use super::geom::{
    DITTO, LEADER, Line, TmParams, interp, is_content, is_entry, lattice, lattice_cells,
    mh as median_mh, np_mean, np_median, pitch, runs, searchsorted, slant, slant_words,
};
use crate::TransformError;
use crate::text::category;
use image::RgbImage;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// A word of the input lines: its line and position in `lines`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WordRef {
    pub line: usize,
    pub word: usize,
}

/// One cell of the `table_grid` shape: rows and columns it spans, its polygon and bbox in crop coordinates, and its words.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub row_nums: Vec<i64>,
    pub column_nums: Vec<i64>,
    pub polygon: Vec<[f64; 2]>,
    pub bbox: [f64; 4],
    pub words: Vec<WordRef>,
}

/// The Python's `info` dict, same keys; numbers keep their int or float type (a JSON `3` is not `3.0`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FitInfo(pub Map<String, Value>);

impl FitInfo {
    pub fn get(&self, k: &str) -> Option<&Value> {
        self.0.get(k)
    }
    pub(crate) fn set(&mut self, k: &str, v: Value) {
        self.0.insert(k.to_string(), v);
    }
    /// `dict.get(k) or default` for a number: `None`, `null` and zero all give the default.
    pub(crate) fn num(&self, k: &str) -> Option<f64> {
        self.0.get(k).and_then(Value::as_f64).filter(|v| *v != 0.0)
    }
}

fn err(m: &str) -> TransformError {
    TransformError::Input(m.to_string())
}

/// Python `round(x, n)`: the exact binary value rounded half to even, as Rust's exact decimal formatting does.
pub(crate) fn pyround(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.n$}").parse().unwrap_or(x)
}

fn tr(x: f64) -> i64 {
    x as i64
}

/// `pts @ M.T` for one point: numpy hands the product to OpenBLAS gemm, which accumulates `x*m0`, then `fma(y, m1, ..)`, then adds `m2`.
fn aff(m: &[[f64; 3]; 2], x: f64, y: f64) -> (f64, f64) {
    (
        y.mul_add(m[0][1], x * m[0][0]) + m[0][2],
        y.mul_add(m[1][1], x * m[1][0]) + m[1][2],
    )
}

static NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\d\s.,:;\-\x{2013}/()°ºª'\x{2019}¼½¾⅓⅔⅛]+$").unwrap());
static PIPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[|¦│!lI]{1,2}$").unwrap());
static TRAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([.·•∙…_]{2,}[.·•∙…_\s]*)$").unwrap());
static ENDS_PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.:;]$").unwrap());
static ENDS_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d$").unwrap());

fn is_num(t: &str) -> bool {
    NUM.is_match(t)
}

/// `str.isdigit()` for one character: decimal digits and the other digit-valued characters (superscripts).
fn is_digit_ch(c: char) -> bool {
    category(c) == "Nd" || "²³¹".contains(c)
}

fn is_alpha_ch(c: char) -> bool {
    category(c).starts_with('L')
}

/// `_cbox`: the word box without a trailing run of leader dots, by the share of characters before them.
fn cbox(t: &str, b: [f64; 4]) -> [f64; 4] {
    match TRAIL.find(t) {
        Some(m) if m.start() > 0 => {
            let at = t[..m.start()].chars().count() as f64;
            [
                b[0],
                b[1],
                b[0] + (b[2] - b[0]) * at / (t.chars().count().max(1) as f64),
                b[3],
            ]
        }
        _ => b,
    }
}

struct Wd {
    li: usize,
    wi: usize,
    text: String,
    b: [f64; 4],
    c: [f64; 4],
    content: bool,
    entry: bool,
}

impl Wd {
    fn t(&self) -> &str {
        self.text.trim()
    }
    fn cyb(&self) -> f64 {
        (self.b[1] + self.b[3]) / 2.0
    }
    fn cxc(&self) -> f64 {
        (self.c[0] + self.c[2]) / 2.0
    }
}

/// A dict with insertion order, as `G` of the Python: `(row, column)` to the word indices.
#[derive(Default)]
struct Grid {
    order: Vec<(usize, usize)>,
    map: HashMap<(usize, usize), Vec<usize>>,
}

impl Grid {
    fn get(&self, k: (usize, usize)) -> &[usize] {
        self.map.get(&k).map_or(&[], Vec::as_slice)
    }
    fn push(&mut self, k: (usize, usize), w: usize) {
        if !self.map.contains_key(&k) {
            self.order.push(k);
        }
        self.map.entry(k).or_default().push(w);
    }
    fn remove_word(&mut self, k: (usize, usize), w: usize) {
        if let Some(v) = self.map.get_mut(&k)
            && let Some(i) = v.iter().position(|&x| x == w)
        {
            v.remove(i);
        }
    }
    fn drop_if_empty(&mut self, k: (usize, usize)) {
        if self.map.get(&k).is_some_and(Vec::is_empty) {
            self.map.remove(&k);
            self.order.retain(|x| *x != k);
        }
    }
}

/// A cell before its polygon: `rng` (row start, row end, first column, last column) for body cells, `rect` always.
struct Pre {
    rng: Option<(usize, usize, usize, usize)>,
    rows: Vec<i64>,
    cols: Vec<i64>,
    rect: [f64; 4],
    words: Vec<usize>,
}

struct Valley {
    x: f64,
    w: f64,
    rule: bool,
    weak: bool,
    num: bool,
}

fn mean_u8(it: impl Iterator<Item = u8>) -> f64 {
    let (mut s, mut n) = (0u64, 0u64);
    for v in it {
        s += u64::from(v);
        n += 1;
    }
    if n == 0 {
        f64::NAN
    } else {
        s as f64 / n as f64
    }
}

/// The components of a 0/1 plane (8-connectivity) as `(x, y, w, h)` in OpenCV's label order: the block-raster order of BBDT.
pub type Bbox = (usize, usize, usize, usize);

#[doc(hidden)]
pub fn components(p: &Plane) -> Vec<Bbox> {
    let mut seen = vec![false; p.w * p.h];
    let mut out: Vec<((usize, usize), Bbox)> = vec![];
    for y0 in 0..p.h {
        for x0 in 0..p.w {
            if p.d[y0 * p.w + x0] == 0 || seen[y0 * p.w + x0] {
                continue;
            }
            let (mut xa, mut xb, mut ya, mut yb) = (x0, x0, y0, y0);
            let mut key = (y0 >> 1, x0 >> 1);
            let mut stack = vec![(x0, y0)];
            seen[y0 * p.w + x0] = true;
            while let Some((x, y)) = stack.pop() {
                xa = xa.min(x);
                xb = xb.max(x);
                ya = ya.min(y);
                yb = yb.max(y);
                key = key.min((y >> 1, x >> 1));
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                        if nx < 0 || ny < 0 || nx >= p.w as i64 || ny >= p.h as i64 {
                            continue;
                        }
                        let i = ny as usize * p.w + nx as usize;
                        if p.d[i] != 0 && !seen[i] {
                            seen[i] = true;
                            stack.push((nx as usize, ny as usize));
                        }
                    }
                }
            }
            out.push((key, (xa, ya, xb - xa + 1, yb - ya + 1)));
        }
    }
    out.sort_by_key(|(k, _)| *k);
    out.into_iter().map(|(_, b)| b).collect()
}

/// `np.convolve(a, ones(3) / 3, mode="same")`: numpy correlates with the flipped kernel, so each window sums its terms in index order.
fn smooth3(a: &[f64]) -> Vec<f64> {
    let k = 1.0 / 3.0;
    (0..a.len())
        .map(|i| {
            let mut s = 0.0;
            for idx in [i as i64 - 1, i as i64, i as i64 + 1] {
                if idx >= 0 && (idx as usize) < a.len() {
                    s += a[idx as usize] * k;
                }
            }
            s
        })
        .collect()
}

fn max_f(it: impl Iterator<Item = f64>) -> f64 {
    it.fold(f64::NEG_INFINITY, f64::max)
}

fn min_f(it: impl Iterator<Item = f64>) -> f64 {
    it.fold(f64::INFINITY, f64::min)
}

/// `build_one` (`_build_one`): the matrix fit of `crop` (`w` x `h`) with its `lines`; `qwen_k` is Qwen's column count, `straight` skips
/// the slant (the crop was straightened already). `None` cells carry a `note` in the info, as the Python's `(None, info)`.
pub fn build_one(
    crop: &RgbImage,
    lines: &[Line],
    w: u32,
    h: u32,
    qwen_k: Option<u32>,
    straight: bool,
    p: &TmParams,
) -> Result<(Option<Vec<Cell>>, FitInfo), TransformError> {
    if p.entry_numbers || p.wbox_ink {
        return Err(err(
            "ENTRY_NUMBERS and WBOX_INK belong to the book-template paths, which are not ported",
        ));
    }
    if crop.width() != w || crop.height() != h {
        return Err(err("the crop is not w x h"));
    }
    let (wu, hu) = (w as usize, h as usize);
    let mut info = FitInfo::default();
    info.set("method", json!("matrix"));
    let mut words: Vec<Wd> = vec![];
    for (li, l) in lines.iter().enumerate() {
        for (wi, q) in l.words.iter().enumerate() {
            words.push(Wd {
                li,
                wi,
                text: q.text.clone(),
                b: q.bx,
                c: q.bx,
                content: is_content(&q.text),
                entry: is_entry(&q.text),
            });
        }
    }
    if words.is_empty() {
        info.set("note", json!("no words"));
        return Ok((None, info));
    }
    if wu < 2 || hu < 2 {
        info.set("note", json!("degenerate crop"));
        return Ok((None, info));
    }
    let mh = median_mh(lines);
    let g: Plane = {
        let gray = crate::pil::to_gray(crop);
        Img::from_raw(wu, hu, gray.into_raw())
    };
    let blk = (((p.bin_block_frac * mh) as i64 | 1).max(15)) as usize;
    let ink0 = {
        let mut a = cv::adaptive_threshold_gaussian_inv(&g, blk, p.bin_c)?;
        a.d.iter_mut().for_each(|v| *v = u8::from(*v > 0));
        a
    };
    let ang_w = if straight {
        None
    } else {
        slant_words(lines, wu, hu, p)
    };
    let ang = if straight {
        0.0
    } else if let Some(a) = ang_w {
        a
    } else {
        slant(&ink0, p)?
    };
    info.set("slant_deg", json!(pyround(ang, 2)));
    info.set(
        "slant_src",
        json!(if straight {
            "dewarped"
        } else if ang_w.is_some() {
            "text lines"
        } else {
            "ink profile"
        }),
    );
    let m = cv::rotation_matrix_2d((wu as f64 / 2.0, hu as f64 / 2.0), ang, 1.0);
    let mi = cv::invert_affine(&m);
    let ink = cv::warp_affine_nearest(&ink0, &m, wu, hu);
    let tb = |b: [f64; 4]| -> [f64; 4] {
        let pts =
            [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])].map(|(x, y)| aff(&m, x, y));
        [
            min_f(pts.iter().map(|q| q.0)),
            min_f(pts.iter().map(|q| q.1)),
            max_f(pts.iter().map(|q| q.0)),
            max_f(pts.iter().map(|q| q.1)),
        ]
    };
    for q in words.iter_mut() {
        let orig = q.b;
        q.b = tb(orig);
        q.c = tb(cbox(&q.text, orig));
    }
    // rules
    let cl = p.close_px.max(1);
    let vlen = ((p.vrule_min_lh * mh) as usize).max((p.vrule_frac * hu as f64) as usize);
    let vr = cv::morph_open(&cv::morph_close(&ink, 1, cl), 1, vlen);
    let hr = cv::morph_open(
        &cv::morph_close(&ink, cl, 1),
        ((p.hrule_frac * wu as f64) as usize).max(3),
        1,
    );
    let mut rules = vr.clone();
    rules
        .d
        .iter_mut()
        .zip(&hr.d)
        .for_each(|(a, b)| *a = (*a).max(*b));
    let halo = cv::dilate(&rules, 3, 3);
    let mut text_ink = ink.clone();
    text_ink
        .d
        .iter_mut()
        .zip(&halo.d)
        .for_each(|(i, r)| *i *= 1 - r);
    if let Some((lat_y, lat_x)) = lattice(&hr, &vr, mh, p) {
        return lattice_fit(&words, &lat_y, &lat_x, &rules, &mi, wu, hu, qwen_k, info);
    }
    // header ruler
    let hprof: Vec<f64> = (0..hu)
        .map(|y| {
            hr.d[y * wu..(y + 1) * wu]
                .iter()
                .map(|&v| u64::from(v))
                .sum::<u64>() as f64
                / wu as f64
        })
        .collect();
    let hmask: Vec<bool> = hprof.iter().map(|&v| v >= p.hrule_min).collect();
    let hruns = runs(&hmask);
    let mut cand: Vec<i64> = hruns
        .iter()
        .filter_map(|&(s, e)| {
            let c = (s + e) as f64 / 2.0;
            (c > 0.02 * hu as f64 && c < p.hdr_max_frac * hu as f64).then(|| tr(c))
        })
        .collect();
    cand.retain(|&y| words.iter().any(|q| q.content && q.b[3] <= y as f64));
    let numfrac = |y: i64| {
        let ab: Vec<&Wd> = words
            .iter()
            .filter(|q| q.content && q.b[3] <= y as f64)
            .collect();
        ab.iter().filter(|q| is_num(q.t())).count() as f64 / ab.len().max(1) as f64
    };
    cand.retain(|&y| numfrac(y) <= p.hdr_num_max);
    if !cand.is_empty() {
        let smax = max_f(cand.iter().map(|&y| hprof[y as usize]));
        cand.retain(|&y| hprof[y as usize] >= p.hdr_strong * smax);
    }
    let hdr_y: i64 = cand.iter().copied().max().unwrap_or(0);
    info.set("header_ruler", json!(!cand.is_empty()));
    info.set(
        "hdr_cands",
        json!(
            cand.iter()
                .map(|&y| json!([y, pyround(hprof[y as usize], 2)]))
                .collect::<Vec<_>>()
        ),
    );
    info.set(
        "hdr_runs",
        json!(
            hruns
                .iter()
                .map(|&(s, e)| json!([s, e, pyround(max_f(hprof[s..e].iter().copied()), 2)]))
                .collect::<Vec<_>>()
        ),
    );
    let hdy = hdr_y as f64;
    let body: Vec<usize> = (0..words.len()).filter(|&i| words[i].cyb() > hdy).collect();
    let head: Vec<usize> = (0..words.len())
        .filter(|&i| words[i].cyb() <= hdy)
        .collect();
    let bc: Vec<usize> = body.iter().copied().filter(|&i| words[i].content).collect();
    if bc.is_empty() {
        info.set("note", json!("no body content"));
        return Ok((None, info));
    }
    let by0 = tr(hdy.max(min_f(body.iter().map(|&i| words[i].b[1])))).max(0) as usize;
    let by1 = tr((hu as f64).min(max_f(bc.iter().map(|&i| words[i].b[3])))).max(0) as usize;
    // rows
    let rink = smooth3(
        &(0..hu)
            .map(|y| {
                text_ink.d[y * wu..(y + 1) * wu]
                    .iter()
                    .map(|&v| u64::from(v))
                    .sum::<u64>() as f64
            })
            .collect::<Vec<_>>(),
    );
    let mut lc: Vec<usize> = body
        .iter()
        .filter(|&&i| words[i].entry)
        .map(|&i| words[i].li)
        .collect();
    lc.sort_unstable();
    lc.dedup();
    let cen: Vec<f64> = {
        let mut c: Vec<f64> = lc
            .iter()
            .map(|&li| {
                let b1: Vec<f64> = body
                    .iter()
                    .filter(|&&i| words[i].li == li)
                    .map(|&i| words[i].b[1])
                    .collect();
                let b3: Vec<f64> = body
                    .iter()
                    .filter(|&&i| words[i].li == li)
                    .map(|&i| words[i].b[3])
                    .collect();
                (np_mean(&b1) + np_mean(&b3)) / 2.0
            })
            .collect();
        c.sort_by(|a, b| a.total_cmp(b));
        c
    };
    let lset: HashSet<usize> = lc.iter().copied().collect();
    let sel: Vec<Line> = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| lset.contains(i))
        .map(|(_, l)| l.clone())
        .collect();
    let pitch_v = pitch(if sel.is_empty() { lines } else { &sel }, mh).min(p.pitch_max_lh * mh);
    let tol = (0.25 * mh).max((p.row_tol * mh).min(p.row_pitch_frac * pitch_v));
    info.set("row_pitch", json!(pyround(pitch_v, 1)));
    let mut cl_: Vec<Vec<f64>> = vec![];
    for &y in &cen {
        match cl_.last_mut() {
            Some(c) if y - np_median(c) <= tol => c.push(y),
            _ => cl_.push(vec![y]),
        }
    }
    let mut ysep: Vec<f64> = vec![];
    let mut empty_bands: Vec<usize> = vec![];
    for pair in cl_.windows(2) {
        let (y0, y1) = (
            tr(max_f(pair[0].iter().copied())),
            tr(min_f(pair[1].iter().copied())),
        );
        if y1 <= y0 + 1 {
            ysep.push((y0 + y1) as f64 / 2.0);
            continue;
        }
        if (y1 - y0) as f64 > p.empty_gap * pitch_v {
            ysep.push(y0 as f64 + 0.5 * pitch_v);
            ysep.push(y1 as f64 - 0.5 * pitch_v);
            empty_bands.push(ysep.len() - 1);
            continue;
        }
        let (a, b) = (y0.max(0) as usize, ((y1 + 1) as usize).min(rink.len()));
        let seg = &rink[a.min(b)..b];
        let mn = min_f(seg.iter().copied());
        let idx: Vec<usize> = (0..seg.len()).filter(|&i| seg[i] <= mn).collect();
        if idx.is_empty() {
            return Err(err("row gap outside the crop"));
        }
        ysep.push(y0 as f64 + (idx[0] + idx[idx.len() - 1]) as f64 / 2.0);
    }
    let first_y = if hdr_y != 0 {
        hdy
    } else {
        0f64.min(min_f(words.iter().map(|q| q.b[1])) - 1.0)
    };
    let last_y = (hu as f64)
        .min(by1 as f64 + p.row_tail_frac * mh)
        .max(max_f(body.iter().map(|&i| words[i].b[3])) + 1.0);
    let mut ys: Vec<f64> = vec![first_y];
    ys.extend(&ysep);
    ys.push(last_y);
    let nr = ys.len() - 1;
    let rowof = |ys: &[f64], y: f64| {
        (searchsorted(ys, y, true) as i64 - 1)
            .min(nr as i64 - 1)
            .max(0) as usize
    };
    // columns
    let vrx = cv::dilate(&vr, 7, 1);
    let (r0, r1) = if by1 > by0 { (by0, by1 + 1) } else { (0, hu) };
    let r1 = r1.min(hu);
    let vprof: Vec<f64> = (0..wu)
        .map(|x| {
            (r0..r1).map(|y| u64::from(vrx.d[y * wu + x])).sum::<u64>() as f64
                / (r1 - r0).max(1) as f64
        })
        .collect();
    let edge = (p.edge_frac * wu as f64).max(p.edge_lh * mh);
    let dbl = p.double_frac * mh;
    let vmask: Vec<bool> = vprof.iter().map(|&v| v >= p.vrule_min).collect();
    let peaks: Vec<(f64, f64)> = runs(&vmask)
        .into_iter()
        .filter_map(|(s, e)| {
            let c = (s + e) as f64 / 2.0;
            (edge < c && c < wu as f64 - edge).then(|| (c, max_f(vprof[s..e].iter().copied())))
        })
        .collect();
    let mut merged: Vec<(f64, f64)> = vec![];
    for (x, v) in peaks {
        match merged.last_mut() {
            Some(l) if x - l.0 <= dbl => *l = ((l.0 + x) / 2.0, l.1.max(v)),
            _ => merged.push((x, v)),
        }
    }
    let be: Vec<usize> = body.iter().copied().filter(|&i| words[i].entry).collect();
    let rows_with = be
        .iter()
        .map(|&i| rowof(&ys, words[i].cyb()))
        .collect::<HashSet<_>>()
        .len()
        .max(1);
    let mut xcov = vec![0.0f64; wu + 1];
    for r in 0..nr {
        let mut m_ = vec![false; wu + 1];
        for &i in &be {
            if rowof(&ys, words[i].cyb()) == r {
                let a = tr(words[i].c[0]).max(0) as usize;
                let b = ((wu as i64).min(tr(words[i].c[2].ceil())) + 1).max(0) as usize;
                for v in m_.iter_mut().take(b.min(wu + 1)).skip(a) {
                    *v = true;
                }
            }
        }
        for (c, on) in xcov.iter_mut().zip(&m_) {
            if *on {
                *c += 1.0;
            }
        }
    }
    xcov.iter_mut().for_each(|c| *c /= rows_with as f64);
    let lo = 0f64.max(min_f(be.iter().map(|&i| words[i].c[0])));
    let hi = (wu as f64).min(max_f(be.iter().map(|&i| words[i].c[2])));
    let cink: Vec<f64> = (0..wu)
        .map(|x| {
            (0..hu)
                .map(|y| u64::from(text_ink.d[y * wu + x]))
                .sum::<u64>() as f64
        })
        .collect();
    let mut valleys: Vec<Valley> = vec![];
    let xmask: Vec<bool> = xcov.iter().map(|&v| v <= p.cover_tol).collect();
    for (s, e) in runs(&xmask) {
        if s as f64 <= lo || e as f64 >= hi {
            continue;
        }
        let rr: Vec<f64> = merged
            .iter()
            .map(|m| m.0)
            .filter(|&x| s as f64 <= x && x <= e as f64)
            .collect();
        let wk = if e > s {
            max_f(vprof[s..e].iter().copied())
        } else {
            0.0
        };
        let xv = if let Some(&x) = rr.first() {
            x
        } else if wk >= p.vrule_weak {
            let seg = &vprof[s..e];
            let mut best = 0;
            for (i, v) in seg.iter().enumerate() {
                if *v > seg[best] {
                    best = i;
                }
            }
            (s + best) as f64
        } else {
            let seg = &cink[s..e];
            let mn = min_f(seg.iter().copied());
            let sm: Vec<bool> = seg.iter().map(|&v| v <= mn).collect();
            let mut best = (0, 0);
            for (a, b) in runs(&sm) {
                if b - a > best.1 - best.0 {
                    best = (a, b);
                }
            }
            s as f64 + (best.0 + best.1) as f64 / 2.0 - 0.5
        };
        let (sf, ef) = (s as f64, e as f64);
        let lw: Vec<&Wd> = be
            .iter()
            .map(|&i| &words[i])
            .filter(|q| sf - 3.0 * mh <= q.c[2] && q.c[2] <= sf + 1.0)
            .collect();
        let rw: Vec<&Wd> = be
            .iter()
            .map(|&i| &words[i])
            .filter(|q| ef - 1.0 <= q.c[0] && q.c[0] <= ef + 3.0 * mh)
            .collect();
        let isnum = |ws: &[&Wd]| {
            ws.len() >= 3
                && ws
                    .iter()
                    .filter(|q| is_num(q.t()) || DITTO.is_match(q.t()))
                    .count() as f64
                    >= p.num_gap_share * ws.len() as f64
        };
        let wl = (e - s) as f64 / mh;
        valleys.push(Valley {
            x: xv,
            w: wl,
            rule: !rr.is_empty(),
            weak: wk >= p.vrule_weak,
            num: wl >= p.num_gap_frac && isnum(&lw) && isnum(&rw),
        });
    }
    let rule_x: Vec<f64> = merged.iter().map(|m| m.0).collect();
    info.set(
        "valleys",
        json!(
            valleys
                .iter()
                .map(|v| json!([tr(v.x), pyround(v.w, 2), v.rule, v.num]))
                .collect::<Vec<_>>()
        ),
    );
    info.set(
        "rule_x",
        json!(rule_x.iter().map(|&x| tr(x)).collect::<Vec<_>>()),
    );
    info.set("xcov_lohi", json!([tr(lo), tr(hi)]));
    let strong: Vec<&Valley> = valleys
        .iter()
        .filter(|v| !v.rule && (v.w >= p.strong_gap_frac || (v.weak && v.w >= p.min_gap_frac)))
        .collect();
    let mut src = "whitespace";
    let mut seps: Vec<f64>;
    if !rule_x.is_empty() {
        seps = rule_x
            .iter()
            .copied()
            .chain(strong.iter().map(|v| v.x))
            .collect();
        seps.sort_by(|a, b| a.total_cmp(b));
        seps.dedup();
        src = "rules";
    } else {
        let mut base: Vec<&Valley> = valleys
            .iter()
            .filter(|v| v.w >= p.min_gap_frac || v.num)
            .collect();
        if let Some(k) = qwen_k.filter(|&k| k != 0) {
            let want = i64::from(k) - 1;
            if base.len() as i64 > want {
                let keep: Vec<&Valley> = base
                    .iter()
                    .copied()
                    .filter(|v| v.w >= p.qwen_drop_max || v.num)
                    .collect();
                let mut rest: Vec<&Valley> = base
                    .iter()
                    .copied()
                    .filter(|v| v.w < p.qwen_drop_max && !v.num)
                    .collect();
                rest.sort_by(|a, b| (-a.w).total_cmp(&(-b.w)));
                let take = (want - keep.len() as i64).max(0) as usize;
                base = keep;
                base.extend(rest.into_iter().take(take));
                src = "whitespace+qwen";
            } else if (base.len() as i64) < want {
                let mut extra: Vec<&Valley> = valleys
                    .iter()
                    .filter(|v| p.weak_gap_frac <= v.w && v.w < p.min_gap_frac)
                    .collect();
                extra.sort_by(|a, b| (-a.w).total_cmp(&(-b.w)));
                let take = (want - base.len() as i64) as usize;
                base.extend(extra.into_iter().take(take));
                src = "whitespace+qwen";
            }
        }
        seps = base.iter().map(|v| v.x).collect();
        seps.sort_by(|a, b| a.total_cmp(b));
    }
    let mut dd: Vec<f64> = vec![];
    for &x in &seps {
        match dd.last_mut() {
            Some(l) if x - *l < p.dup_frac * mh => *l = (*l + x) / 2.0,
            _ => dd.push(x),
        }
    }
    let mut xs: Vec<f64> = vec![0f64.min(min_f(words.iter().map(|q| q.b[0])) - 1.0)];
    xs.extend(&dd);
    xs.push((wu as f64).max(max_f(words.iter().map(|q| q.b[2])) + 1.0));
    // a column with entries in fewer than CONTENT_MIN_ROWS body rows merges into its neighbour
    let onrule = |rule_x: &[f64], x: f64| rule_x.iter().any(|r| (x - r).abs() <= 4.0);
    let mut merge_log: Vec<Value> = vec![];
    let mut merged_empty = 0i64;
    while xs.len() > 2 {
        let mut cnt: Vec<HashSet<usize>> = vec![HashSet::new(); xs.len() - 1];
        for &i in &be {
            let q = &words[i];
            let t = q.text.as_str();
            if !(DITTO.is_match(t)
                || t.chars().any(is_digit_ch)
                || t.chars().filter(|&c| is_alpha_ch(c)).count() >= 2)
            {
                continue;
            }
            let ci = (searchsorted(&xs, q.cxc(), true) as i64 - 1)
                .min(xs.len() as i64 - 2)
                .max(0) as usize;
            cnt[ci].insert(rowof(&ys, q.cyb()));
        }
        let weak: Vec<usize> = (0..xs.len() - 1)
            .filter(|&c| {
                cnt[c].len() < p.content_min_rows && ((c > 0 && !onrule(&rule_x, xs[c])) || c == 0)
            })
            .collect();
        let Some(&c) = weak.first() else { break };
        merge_log.push(json!([
            c,
            xs.iter().map(|&v| tr(v)).collect::<Vec<_>>(),
            cnt.iter().map(HashSet::len).collect::<Vec<_>>()
        ]));
        xs.remove(if c > 0 && !onrule(&rule_x, xs[c]) {
            c
        } else {
            c + 1
        });
        merged_empty += 1;
    }
    if !merge_log.is_empty() {
        info.set("merge_log", Value::Array(merge_log));
        info.set("merged_empty", json!(merged_empty));
    }
    let nc = xs.len() - 1;
    let seps: Vec<f64> = xs[1..xs.len() - 1].to_vec();
    info.set("cols", json!(nc));
    info.set("col_source", json!(src));
    info.set("qwen_k", json!(qwen_k));
    info.set(
        "qwen_agrees",
        match qwen_k.filter(|&k| k != 0) {
            Some(k) => json!(k as usize == nc),
            None => Value::Null,
        },
    );
    info.set("rules_v", json!(rule_x.len()));
    info.set("mh", json!(mh));
    let colof = |xs: &[f64], x: f64| {
        (searchsorted(xs, x, true) as i64 - 1)
            .min(nc as i64 - 1)
            .max(0) as usize
    };
    // the body grid
    let mut grid = Grid::default();
    let mut body_lines: Vec<usize> = body.iter().map(|&i| words[i].li).collect();
    body_lines.sort_unstable();
    body_lines.dedup();
    for li in body_lines {
        let mut lw: Vec<usize> = body
            .iter()
            .copied()
            .filter(|&i| words[i].li == li)
            .collect();
        lw.sort_by(|&a, &b| words[a].b[0].total_cmp(&words[b].b[0]));
        let mut lrow: Vec<(usize, Vec<(usize, f64)>)> = vec![];
        for &i in &lw {
            let q = &words[i];
            if !q.entry {
                continue;
            }
            let (c0, r0) = (colof(&xs, q.cxc()), rowof(&ys, q.cyb()));
            let slot = match lrow.iter().position(|(c, _)| *c == c0) {
                Some(s) => s,
                None => {
                    lrow.push((c0, vec![]));
                    lrow.len() - 1
                }
            };
            let cnts = &mut lrow[slot].1;
            match cnts.iter_mut().find(|(r, _)| *r == r0) {
                Some((_, v)) => *v += q.b[2] - q.b[0],
                None => cnts.push((r0, q.b[2] - q.b[0])),
            }
        }
        let mut prev: Option<(usize, usize)> = None;
        for &i in &lw {
            let q = &words[i];
            let mut c = colof(&xs, q.cxc());
            let r = match lrow.iter().find(|(cc, _)| *cc == c) {
                Some((_, cnts)) => {
                    let mut best = cnts[0];
                    for e in cnts {
                        if e.1 > best.1 {
                            best = *e;
                        }
                    }
                    best.0
                }
                None => rowof(&ys, q.cyb()),
            };
            let lt = if q.text.is_empty() {
                "."
            } else {
                q.text.as_str()
            };
            if !q.content && LEADER.is_match(lt) && prev.is_some_and(|pv| pv.0 == r) {
                c = prev.map_or(c, |pv| pv.1);
            }
            grid.push((r, c), i);
            prev = Some((r, c));
        }
    }
    // a lone pipe on a printed rule joins the nearest filled cell of its row
    let mut pipes_moved = 0i64;
    for key in grid.order.clone() {
        let (r, c) = key;
        let ws_ = grid.get(key).to_vec();
        if ws_
            .iter()
            .any(|&i| words[i].entry && !PIPE.is_match(words[i].t()))
        {
            continue;
        }
        let pipes: Vec<usize> = ws_
            .iter()
            .copied()
            .filter(|&i| PIPE.is_match(words[i].t()))
            .collect();
        if pipes.is_empty() {
            continue;
        }
        for i in pipes {
            let cx = (words[i].b[0] + words[i].b[2]) / 2.0;
            let mut best: Option<(f64, usize)> = None;
            for c2 in [c as i64 - 1, c as i64 + 1] {
                if c2 < 0 {
                    continue;
                }
                let ws2: Vec<usize> = grid
                    .get((r, c2 as usize))
                    .iter()
                    .copied()
                    .filter(|&q| words[q].entry && !PIPE.is_match(words[q].t()))
                    .collect();
                if !ws2.is_empty() {
                    let d = min_f(
                        ws2.iter()
                            .map(|&q| (cx - words[q].b[0]).abs().min((cx - words[q].b[2]).abs())),
                    );
                    if best.is_none_or(|b| d < b.0) {
                        best = Some((d, c2 as usize));
                    }
                }
            }
            if let Some((d, c2)) = best
                && d <= 2.0 * mh
            {
                grid.remove_word((r, c), i);
                grid.push((r, c2), i);
                pipes_moved += 1;
            }
        }
        grid.drop_if_empty(key);
    }
    if pipes_moved > 0 {
        info.set("pipes_moved", json!(pipes_moved));
    }
    // body spans: phrases that cross a separator
    let mut bspan: Vec<Vec<(usize, usize)>> = vec![vec![]; nr];
    for (r, spans) in bspan.iter_mut().enumerate() {
        let mut ws: Vec<usize> = (0..nc)
            .flat_map(|c| grid.get((r, c)).to_vec())
            .filter(|&i| words[i].content)
            .collect();
        ws.sort_by(|&a, &b| words[a].c[0].total_cmp(&words[b].c[0]));
        let mut ph: Vec<Vec<usize>> = vec![];
        for i in ws {
            match ph.last_mut() {
                Some(l)
                    if words[i].c[0] - words[*l.last().unwrap_or(&i)].c[2]
                        < p.word_gap_frac * mh =>
                {
                    l.push(i)
                }
                _ => ph.push(vec![i]),
            }
        }
        for ph1 in ph {
            let (x0, x1) = (
                words[ph1[0]].c[0],
                max_f(ph1.iter().map(|&i| words[i].c[2])),
            );
            let cs: Vec<usize> = (0..nc)
                .filter(|&c| x1.min(xs[c + 1]) - x0.max(xs[c]) > p.span_min_frac * mh)
                .collect();
            if cs.len() >= 2 {
                spans.push((cs[0], cs[cs.len() - 1]));
            }
        }
    }
    let filled = |r: usize, c: usize| grid.get((r, c)).iter().any(|&i| words[i].entry);
    let txt = |r: usize, c: usize| -> String {
        let mut v = grid.get((r, c)).to_vec();
        v.sort_by(|&a, &b| words[a].b[0].total_cmp(&words[b].b[0]));
        v.iter()
            .map(|&i| words[i].text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let fill: Vec<f64> = (0..nc)
        .map(|c| (0..nr).filter(|&r| filled(r, c)).count() as f64 / nr.max(1) as f64)
        .collect();
    let numc: Vec<f64> = (0..nc)
        .map(|c| {
            let f: Vec<usize> = (0..nr).filter(|&r| filled(r, c)).collect();
            f.iter().filter(|&&r| is_num(txt(r, c).trim())).count() as f64 / f.len().max(1) as f64
        })
        .collect();
    let mut key: Vec<usize> = vec![];
    if nc > 0 && fill[0] >= p.key_fill {
        let f0: HashSet<usize> = (0..nr).filter(|&r| filled(r, 0)).collect();
        key.push(0);
        for c in 1..nc {
            let fc: HashSet<usize> = (0..nr).filter(|&r| filled(r, c)).collect();
            if !fc.is_empty()
                && fc.is_subset(&f0)
                && fc.len() as f64 >= p.key_cofill * f0.len() as f64
            {
                key.push(c);
            } else {
                break;
            }
        }
    } else {
        for c in 0..nc {
            if numc[c] >= p.key_num_frac && fill[c] > 0.0 {
                key.push(c);
            } else {
                break;
            }
        }
        if key.is_empty() && nc > 0 && (0..nr).filter(|&r| filled(r, 0)).count() >= 2 {
            key = vec![0];
        }
    }
    info.set("key_cols", json!(key));
    let left_edge: Vec<f64> = (0..nc)
        .map(|c| {
            let v: Vec<f64> = (0..nr)
                .filter(|&r| filled(r, c))
                .map(|r| {
                    min_f(
                        grid.get((r, c))
                            .iter()
                            .filter(|&&i| words[i].entry)
                            .map(|&i| words[i].c[0]),
                    )
                })
                .collect();
            if v.is_empty() {
                xs[c]
            } else {
                min_f(v.into_iter())
            }
        })
        .collect();
    let keyrows: Vec<usize> = (0..nr)
        .filter(|&r| !key.is_empty() && key.iter().any(|&k| filled(r, k)))
        .collect();
    let ranges = |starts: &[usize]| -> Vec<Vec<usize>> {
        (0..starts.len())
            .map(|i| (starts[i]..starts.get(i + 1).copied().unwrap_or(nr)).collect())
            .collect()
    };
    let group_mode;
    let mut groups: Vec<Vec<usize>>;
    let mut num_anchor_merged = 0i64;
    if !key.is_empty() && nr >= 3 && keyrows.len() as f64 <= p.key_sparse * nr as f64 {
        let rc: Vec<f64> = (0..nr).map(|r| (ys[r] + ys[r + 1]) / 2.0).collect();
        let gp: Vec<f64> = rc.windows(2).map(|w| w[1] - w[0]).collect();
        let mg = if gp.is_empty() { mh } else { np_median(&gp) };
        let mut blocks: Vec<Vec<usize>> = vec![vec![0]];
        for r in 1..nr {
            if rc[r] - rc[r - 1] > p.group_gap_frac * mg {
                blocks.push(vec![r]);
            } else if let Some(b) = blocks.last_mut() {
                b.push(r);
            }
        }
        groups = vec![];
        for bl in blocks {
            let ks: Vec<usize> = bl.iter().copied().filter(|r| keyrows.contains(r)).collect();
            if ks.len() <= 1 {
                groups.push(bl);
                continue;
            }
            let near = |r: usize| {
                let mut best = (f64::INFINITY, ks[0]);
                for &k in &ks {
                    let d = (rc[k] - rc[r]).abs();
                    if d < best.0 {
                        best = (d, k);
                    }
                }
                best.1
            };
            for &k in &ks {
                groups.push(bl.iter().copied().filter(|&r| near(r) == k).collect());
            }
        }
        group_mode = "gap blocks";
    } else {
        let mut starts: Vec<usize> = (0..nr)
            .filter(|&r| r == 0 || (!key.is_empty() && key.iter().any(|&k| filled(r, k))))
            .collect();
        let skip_col = key.first().copied().unwrap_or(0);
        let numcols: Vec<usize> = (0..nc)
            .filter(|&c| c != skip_col && numc[c] >= p.key_num_frac && fill[c] >= p.numcol_fill)
            .collect();
        if !numcols.is_empty() && !key.is_empty() {
            let k0 = key[0];
            let hasnum = |r: usize| numcols.iter().any(|&c| filled(r, c));
            let firstw = |r: usize| {
                let mut v: Vec<usize> = grid
                    .get((r, k0))
                    .iter()
                    .copied()
                    .filter(|&i| words[i].entry)
                    .collect();
                v.sort_by(|&a, &b| words[a].c[0].total_cmp(&words[b].c[0]));
                v.first().copied()
            };
            for r in 1..nr {
                if !starts.contains(&r) || hasnum(r - 1) || !filled(r - 1, k0) || !filled(r, k0) {
                    continue;
                }
                let t = txt(r - 1, k0);
                let t = t.trim_end();
                let (a, b) = (firstw(r - 1), firstw(r));
                let (Some(a), Some(b)) = (a, b) else { continue };
                if t.ends_with(':') {
                    continue;
                }
                let low = words[b].text.chars().next().is_some_and(char::is_lowercase);
                let ind = words[b].c[0] - words[a].c[0] >= p.cont_indent_frac * mh;
                if t.ends_with(['-', '¬', '=']) || low || ind {
                    starts.retain(|&x| x != r);
                    num_anchor_merged += 1;
                }
            }
        }
        if key.is_empty() {
            starts = (0..nr).collect();
        }
        groups = ranges(&starts);
        group_mode = "key starts";
    }
    info.set("group_mode", json!(group_mode));
    if num_anchor_merged > 0 {
        info.set("num_anchor_merged", json!(num_anchor_merged));
    }
    // header cells
    let mut cells: Vec<Pre> = vec![];
    let mut hoff = 0i64;
    let mut ncm = 0i64;
    if hdr_y != 0 && !head.is_empty() {
        let mut hw: Vec<usize> = head.iter().copied().filter(|&i| words[i].content).collect();
        hw.sort_by(|&a, &b| {
            let ka = (words[a].cyb() / mh).round_ties_even() as i64;
            let kb = (words[b].cyb() / mh).round_ties_even() as i64;
            ka.cmp(&kb).then(words[a].c[0].total_cmp(&words[b].c[0]))
        });
        let mut ph: Vec<Vec<usize>> = vec![];
        for &i in &hw {
            let w_ = &words[i];
            let last = ph.last().and_then(|l| l.last()).copied();
            let gap = last.map_or(1e9, |l| w_.c[0] - words[l].c[2]);
            let free = match last {
                Some(l) if gap < p.hdr_gap_lh * mh => {
                    if gap > 0.0 {
                        let (ya, yb) = (tr(w_.b[1]).max(0), (tr(w_.b[1]) + 1).max(tr(w_.b[3])));
                        let (xa, xb) = (
                            tr(words[l].c[2]).max(0),
                            (tr(words[l].c[2]) + 1).max(tr(w_.c[0])),
                        );
                        let (yb, xb) = (yb.min(hu as i64), xb.min(wu as i64));
                        if ya >= yb || xa >= xb {
                            return Err(err("header gap outside the crop"));
                        }
                        let mut mx = 0u8;
                        for y in ya..yb {
                            for x in xa..xb {
                                mx = mx.max(vr.d[y as usize * wu + x as usize]);
                            }
                        }
                        mx == 0
                    } else {
                        true
                    }
                }
                _ => false,
            };
            match last {
                Some(l)
                    if (w_.cyb() - words[l].cyb()).abs() < 0.5 * mh
                        && (gap < p.word_gap_frac * mh || free) =>
                {
                    if let Some(lp) = ph.last_mut() {
                        lp.push(i);
                    }
                }
                _ => ph.push(vec![i]),
            }
        }
        let mut labels: Vec<(usize, usize, Vec<usize>)> = vec![];
        let mut used: HashSet<usize> = HashSet::new();
        let mut segs: Vec<(f64, f64, f64)> = vec![];
        if hdr_y > 4 {
            let rows = ((hdr_y - 3).max(1) as usize).min(hu);
            let top = Img::from_raw(wu, rows, hr.d[..rows * wu].to_vec());
            for (x, y, w_, _) in components(&top) {
                if (w_ as f64) < 0.9 * wu as f64 {
                    segs.push((x as f64, (x + w_) as f64, y as f64));
                }
            }
        }
        for p_ in &ph {
            let x0 = min_f(p_.iter().map(|&i| words[i].c[0]));
            let x1 = max_f(p_.iter().map(|&i| words[i].c[2]));
            let yb = max_f(p_.iter().map(|&i| words[i].b[3]));
            let mut cs: Vec<usize> = (0..nc)
                .filter(|&c| x1.min(xs[c + 1]) - x0.max(xs[c]) > p.span_min_frac * mh)
                .collect();
            for &(sx0, sx1, sy) in &segs {
                if 0.0 <= sy - yb
                    && sy - yb <= 2.0 * mh
                    && ((x0 + x1) / 2.0 - (sx0 + sx1) / 2.0).abs() <= 0.25 * (sx1 - sx0)
                {
                    let cs2: Vec<usize> = (0..nc)
                        .filter(|&c| {
                            sx1.min(xs[c + 1]) - sx0.max(xs[c]) >= 0.5 * (xs[c + 1] - xs[c])
                        })
                        .collect();
                    if cs2.len() > cs.len() {
                        cs = cs2;
                    }
                }
            }
            let yt = min_f(p_.iter().map(|&i| words[i].b[1]));
            let ruled = cs.iter().skip(1).any(|&c| {
                let (ya, yb2) = (tr(yt).max(0), (tr(yt) + 1).max(tr(yb)));
                let x = tr(xs[c]).min(wu as i64 - 1).max(0) as usize;
                let m = mean_u8(
                    (ya.max(0) as usize..(yb2.max(0) as usize).min(hu)).map(|y| vrx.d[y * wu + x]),
                );
                m >= 0.5
            });
            if ruled {
                continue;
            }
            if cs.len() >= 2 {
                labels.push((cs[0], cs[cs.len() - 1], p_.clone()));
                used.extend(p_.iter().copied());
            }
        }
        let top = 0f64.min(min_f(head.iter().map(|&i| words[i].b[1])) - 1.0);
        loop {
            let mut pair = None;
            'o: for i in 0..labels.len() {
                for j in i + 1..labels.len() {
                    if !(labels[i].1 < labels[j].0 || labels[j].1 < labels[i].0) {
                        pair = Some((i, j));
                        break 'o;
                    }
                }
            }
            let Some((i, j)) = pair else { break };
            let (a1, b1, p1) = labels[i].clone();
            let (a2, b2, p2) = labels[j].clone();
            let mut next: Vec<_> = labels
                .iter()
                .enumerate()
                .filter(|(k, _)| *k != i && *k != j)
                .map(|(_, l)| l.clone())
                .collect();
            next.push((a1.min(a2), b1.max(b2), p1.into_iter().chain(p2).collect()));
            labels = next;
        }
        if !labels.is_empty() {
            let lab_y = max_f(
                labels
                    .iter()
                    .map(|(_, _, p_)| max_f(p_.iter().map(|&i| words[i].b[3]))),
            );
            for (a, b, p_) in &labels {
                cells.push(Pre {
                    rng: None,
                    rows: vec![0],
                    cols: (*a as i64..=*b as i64).collect(),
                    rect: [xs[*a], top, xs[*b + 1], lab_y],
                    words: p_.clone(),
                });
            }
            let under: HashSet<usize> = labels.iter().flat_map(|(a, b, _)| *a..=*b).collect();
            for c in 0..nc {
                let ws: Vec<usize> = head
                    .iter()
                    .copied()
                    .filter(|i| !used.contains(i) && colof(&xs, words[*i].cxc()) == c)
                    .collect();
                if under.contains(&c) {
                    cells.push(Pre {
                        rng: None,
                        rows: vec![1],
                        cols: vec![c as i64],
                        rect: [xs[c], lab_y, xs[c + 1], hdy],
                        words: ws,
                    });
                } else {
                    cells.push(Pre {
                        rng: None,
                        rows: vec![0, 1],
                        cols: vec![c as i64],
                        rect: [xs[c], top, xs[c + 1], hdy],
                        words: ws,
                    });
                }
            }
            hoff = 2;
        } else {
            for c in 0..nc {
                let ws: Vec<usize> = head
                    .iter()
                    .copied()
                    .filter(|&i| colof(&xs, words[i].cxc()) == c)
                    .collect();
                cells.push(Pre {
                    rng: None,
                    rows: vec![0],
                    cols: vec![c as i64],
                    rect: [xs[c], top, xs[c + 1], hdy],
                    words: ws,
                });
            }
            hoff = 1;
        }
        info.set("header_labels", json!(labels.len()));
    }
    // body cells
    let empty_rows: HashSet<usize> = empty_bands.iter().copied().collect();
    for gr in &groups {
        let gr: Vec<usize> = gr
            .iter()
            .copied()
            .filter(|r| !empty_rows.contains(r))
            .collect();
        if gr.is_empty() {
            continue;
        }
        let mut done: HashSet<(usize, usize)> = HashSet::new();
        for &r in &gr {
            for &(a, b) in &bspan[r] {
                if (a..=b).any(|c| done.contains(&(r, c))) {
                    continue;
                }
                cells.push(Pre {
                    rng: Some((r, r + 1, a, b)),
                    rows: vec![r as i64 + hoff],
                    cols: (a as i64..=b as i64).collect(),
                    rect: [xs[a], ys[r], xs[b + 1], ys[r + 1]],
                    words: (a..=b).flat_map(|c| grid.get((r, c)).to_vec()).collect(),
                });
                for c in a..=b {
                    done.insert((r, c));
                }
            }
        }
        for c in 0..nc {
            let rr: Vec<usize> = gr
                .iter()
                .copied()
                .filter(|&r| !done.contains(&(r, c)))
                .collect();
            if rr.is_empty() {
                continue;
            }
            let ent: Vec<usize> = rr.iter().copied().filter(|&r| filled(r, c)).collect();
            let runs_: Vec<Vec<usize>> = if key.contains(&c)
                || ent.len() <= 1
                || (group_mode == "gap blocks"
                    && gr.len() >= 3
                    && (ent.len() as f64) < gr.len() as f64 / 2.0)
            {
                vec![rr]
            } else {
                let mut runs_: Vec<Vec<usize>> = vec![];
                for &r in &rr {
                    let Some(last) = runs_.last_mut() else {
                        runs_.push(vec![r]);
                        continue;
                    };
                    if !filled(r, c) {
                        last.push(r);
                        continue;
                    }
                    let above: Vec<usize> =
                        last.iter().copied().filter(|&x| filled(x, c)).collect();
                    let t = above
                        .last()
                        .map_or(String::new(), |&a| txt(a, c).trim_end().to_string());
                    let ends = ENDS_PUNCT.is_match(&t) || ENDS_DIGIT.is_match(&t);
                    let indent = min_f(
                        grid.get((r, c))
                            .iter()
                            .filter(|&&i| words[i].entry)
                            .map(|&i| words[i].c[0]),
                    ) - left_edge[c]
                        >= p.cont_indent_frac * mh;
                    let cur = txt(r, c);
                    let numeric = is_num(cur.trim()) || is_num(&t);
                    if !above.is_empty()
                        && !numeric
                        && (t.ends_with(['-', '¬', '=']) || !ends || indent)
                    {
                        last.push(r);
                        ncm += 1;
                    } else {
                        runs_.push(vec![r]);
                    }
                }
                runs_
            };
            for run in runs_ {
                let mut seg: Vec<Vec<usize>> = vec![vec![run[0]]];
                for &r in &run[1..] {
                    match seg.last_mut() {
                        Some(l) if l.last().is_some_and(|&x| r == x + 1) => l.push(r),
                        _ => seg.push(vec![r]),
                    }
                }
                for sg in seg {
                    let (f, l) = (sg[0], sg[sg.len() - 1]);
                    cells.push(Pre {
                        rng: Some((f, l + 1, c, c)),
                        rows: sg.iter().map(|&r| r as i64 + hoff).collect(),
                        cols: vec![c as i64],
                        rect: [xs[c], ys[f], xs[c + 1], ys[l + 1]],
                        words: sg.iter().flat_map(|&r| grid.get((r, c)).to_vec()).collect(),
                    });
                }
            }
        }
    }
    // the seams: the minimum-ink path between two rows inside each column
    let pitch_ = info.num("row_pitch").unwrap_or(mh);
    let dev = ((p.col_row_dev * pitch_) as i64).max(1);
    let mut roww: Vec<Vec<usize>> = vec![vec![]; nr];
    for &(r, c) in &grid.order {
        for &i in grid.get((r, c)) {
            let t = words[i].t();
            if !t.is_empty() && !PIPE.is_match(t) {
                roww[r].push(i);
            }
        }
    }
    let g2 = cv::warp_affine_linear_replicate(&g, &m, wu, hu);
    let seam_ink = {
        let mut a = cv::adaptive_threshold_gaussian_inv(&g2, blk, p.seam_bin_c)?;
        a.d.iter_mut().for_each(|v| *v = u8::from(*v > 0));
        let h3 = cv::dilate(&rules, 3, 3);
        a.d.iter_mut().zip(&h3.d).for_each(|(i, r)| *i *= 1 - r);
        a
    };
    let head_words: Vec<usize> = head
        .iter()
        .copied()
        .filter(|&i| !words[i].t().is_empty())
        .collect();
    let mut seams: HashMap<(usize, usize), Vec<(f64, f64)>> = HashMap::new();
    let mut touch = 0i64;
    let mut seam = |r: usize, c: usize| -> Result<Vec<(f64, f64)>, TransformError> {
        if (r == 0 && hdr_y <= 0) || r >= nr {
            return Ok(vec![(xs[c], ys[r]), (xs[c + 1], ys[r])]);
        }
        if let Some(s) = seams.get(&(r, c)) {
            return Ok(s.clone());
        }
        let g0 = tr(ys[r]);
        let x0_ = tr(xs[c]).max(0);
        let x1_ = (wu as i64).min((tr(xs[c]) + 1).max(tr(xs[c + 1])));
        let st = p.seam_step.max(1) as i64;
        let ov =
            |q: &Wd| q.b[2].min(xs[c + 1]) - q.b[0].max(xs[c]) >= 0.3 * (q.b[2] - q.b[0]).max(1.0);
        let up: Vec<usize> = (if r > 0 {
            roww[r - 1].clone()
        } else {
            head_words.clone()
        })
        .into_iter()
        .filter(|&i| ov(&words[i]))
        .collect();
        let dn: Vec<usize> = roww[r].iter().copied().filter(|&i| ov(&words[i])).collect();
        if x1_ - x0_ < 2 * st {
            let ub = max_f(up.iter().map(|&i| words[i].b[3]).chain([-1e9]));
            let lt = min_f(dn.iter().map(|&i| words[i].b[1]).chain([1e9]));
            let yy = if ub > -1e9 && (lt <= ub || lt >= 1e9) {
                ub
            } else if lt < 1e9 && ub <= -1e9 {
                lt
            } else if ub > -1e9 {
                (ub + lt) / 2.0
            } else {
                ys[r]
            };
            let v = vec![(xs[c], yy), (xs[c + 1], yy)];
            seams.insert((r, c), v.clone());
            return Ok(v);
        }
        let nb = ((x1_ - x0_) / st) as usize;
        let bx0: Vec<f64> = (0..nb).map(|j| (x0_ + j as i64 * st) as f64).collect();
        let bx1: Vec<f64> = bx0.iter().map(|v| v + st as f64).collect();
        let mut lo = vec![-1e9f64; nb];
        let mut hi = vec![1e9f64; nb];
        for &i in &up {
            let q = &words[i];
            for j in 0..nb {
                if bx1[j] > q.b[0] && bx0[j] < q.b[2] {
                    lo[j] = lo[j].max(q.b[3]);
                }
            }
        }
        for &i in &dn {
            let q = &words[i];
            for j in 0..nb {
                if bx1[j] > q.b[0] && bx0[j] < q.b[2] {
                    hi[j] = hi[j].min(q.b[1]);
                }
            }
        }
        let g0f = g0 as f64;
        let lo_w: Vec<f64> = lo.iter().map(|&v| if v > -1e9 { v } else { g0f }).collect();
        let hi_w: Vec<f64> = hi.iter().map(|&v| if v < 1e9 { v } else { g0f }).collect();
        let a0 = if r > 0 { tr(ys[r - 1]) + 1 } else { 0 };
        let wlo = a0.max(
            (g0 - dev)
                .min(tr(min_f(lo_w.iter().copied())))
                .min(tr(min_f(hi_w.iter().copied()))),
        );
        let whi = (tr(ys[r + 1]) - 1).min(
            (g0 + dev)
                .max(tr(max_f(lo_w.iter().copied()).ceil()) + 1)
                .max(tr(max_f(hi_w.iter().copied()))),
        );
        if whi <= wlo {
            let v = vec![(xs[c], ys[r]), (xs[c + 1], ys[r])];
            seams.insert((r, c), v.clone());
            return Ok(v);
        }
        if wlo < 0 || whi >= hu as i64 {
            return Err(err("seam window outside the crop"));
        }
        let rows = (whi - wlo + 1) as usize;
        let mut cost: Vec<Vec<f64>> = (0..nb)
            .map(|j| {
                (0..rows)
                    .map(|i| {
                        let y = wlo as usize + i;
                        let s: u64 = (0..st as usize)
                            .map(|k| {
                                u64::from(seam_ink.d[y * wu + x0_ as usize + j * st as usize + k])
                            })
                            .sum();
                        s as f64
                    })
                    .collect()
            })
            .collect();
        let tch: Vec<bool> = (0..nb).map(|j| lo[j] > hi[j]).collect();
        if tch.iter().any(|&t| t) {
            touch += 1;
        }
        let dv = (dev as f64).max(1.0);
        for j in 0..nb {
            let (lo2, hi2) = (lo[j], if tch[j] { lo[j] + 1.0 } else { hi[j] });
            for (i, cv) in cost[j].iter_mut().enumerate() {
                let yr = (wlo + i as i64) as f64;
                *cv += p.seam_dev * (yr - ys[r]).abs() / dv;
                *cv += 1e6 * f64::from(u8::from(yr < lo2.ceil() || yr > hi2.floor()));
            }
        }
        let kmax = p.seam_maxstep;
        let mut d = cost.clone();
        let mut back: Vec<Vec<i8>> = vec![vec![0; rows]; nb];
        for j in 1..nb {
            let prev = d[j - 1].clone();
            let mut best = prev.clone();
            let mut arg = vec![0i8; rows];
            for k in 1..=kmax {
                if k > rows {
                    return Err(err("seam window narrower than the step"));
                }
                let add = k as f64 * p.seam_step_cost;
                let upk: Vec<f64> = (0..rows)
                    .map(|i| if i < k { f64::INFINITY } else { prev[i - k] } + add)
                    .collect();
                let dnk: Vec<f64> = (0..rows).map(|i| if i + k >= rows { f64::INFINITY } else { prev[i + k] } + add).collect();
                for i in 0..rows {
                    if upk[i] < best[i] {
                        best[i] = upk[i];
                        arg[i] = k as i8;
                    }
                }
                for i in 0..rows {
                    if dnk[i] < best[i] {
                        best[i] = dnk[i];
                        arg[i] = -(k as i8);
                    }
                }
            }
            for i in 0..rows {
                d[j][i] += best[i];
            }
            back[j] = arg;
        }
        let mut y_ = {
            let last = &d[nb - 1];
            let mut b = 0;
            for (i, v) in last.iter().enumerate() {
                if *v < last[b] {
                    b = i;
                }
            }
            b as i64
        };
        let mut path = vec![0i64; nb];
        for j in (0..nb).rev() {
            path[j] = y_;
            if j > 0 {
                y_ -= i64::from(back[j][y_ as usize]);
            }
        }
        let pts: Vec<(f64, f64)> = (0..nb)
            .map(|j| {
                (
                    (x0_ + j as i64 * st) as f64 + st as f64 / 2.0,
                    (wlo + path[j]) as f64,
                )
            })
            .collect();
        let mut v = vec![(xs[c], pts[0].1)];
        v.extend(&pts);
        v.push((xs[c + 1], pts[nb - 1].1));
        seams.insert((r, c), v.clone());
        Ok(v)
    };
    // column borders snap to the printed vertical rules
    let vstep = ((0.5 * mh) as usize).max(2);
    let mut rx: Vec<(usize, Vec<f64>, Vec<f64>)> = vec![];
    for (si, &x_) in xs.iter().enumerate().take(xs.len() - 1).skip(1) {
        if !onrule(&rule_x, x_) {
            continue;
        }
        let a0 = tr(x_ - p.snap_lh * mh).max(0) as usize;
        let a1 = (wu as i64).min(tr(x_ + p.snap_lh * mh) + 1).max(0) as usize;
        let mut pts_: Vec<(f64, f64)> = vec![];
        let mut y_ = 0;
        while y_ < hu {
            let ye = (y_ + vstep).min(hu);
            if a1 > a0 && ye > y_ {
                let cs: Vec<u64> = (a0..a1)
                    .map(|x| (y_..ye).map(|y| u64::from(vr.d[y * wu + x])).sum())
                    .collect();
                let mx = cs.iter().copied().max().unwrap_or(0);
                if mx as f64 >= 0.5 * (ye - y_) as f64 {
                    let sel: Vec<usize> = (0..cs.len())
                        .filter(|&i| cs[i] as f64 >= 0.5 * mx as f64)
                        .collect();
                    pts_.push((
                        y_ as f64 + vstep as f64 / 2.0,
                        a0 as f64 + sel.iter().sum::<usize>() as f64 / sel.len() as f64,
                    ));
                }
            }
            y_ += vstep;
        }
        if pts_.len() >= 3 {
            let py: Vec<f64> = pts_.iter().map(|q| q.0).collect();
            let pxr: Vec<f64> = pts_.iter().map(|q| q.1).collect();
            let px: Vec<f64> = (0..pxr.len())
                .map(|i| np_median(&pxr[i.saturating_sub(2)..(i + 3).min(pxr.len())]))
                .collect();
            rx.push((si, py, px));
        }
    }
    info.set("rules_snapped", json!(rx.len()));
    let snap = |pts: &[(f64, f64)]| -> Vec<(f64, f64)> {
        let mut out: Vec<(f64, f64)> = vec![];
        for (i, &(x0, y0)) in pts.iter().enumerate() {
            let (x1, y1) = pts[(i + 1) % pts.len()];
            out.push((x0, y0));
            if (x1 - x0).abs() < 0.5 && (y1 - y0).abs() > vstep as f64 {
                let n = ((y1 - y0).abs() / vstep as f64) as i64;
                for t in 1..n {
                    out.push((x0, y0 + (y1 - y0) * t as f64 / n as f64));
                }
            }
        }
        out.into_iter()
            .map(
                |(x, y)| match rx.iter().find(|(si, _, _)| (x - xs[*si]).abs() < 0.5) {
                    Some((_, py, px)) => (interp(y, py, px), y),
                    None => (x, y),
                },
            )
            .collect()
    };
    let back_pts = |pts: &[(f64, f64)]| -> Vec<[f64; 2]> {
        pts.iter()
            .map(|&(x, y)| {
                let (a, b) = aff(&mi, x, y);
                [pyround(a, 1), pyround(b, 1)]
            })
            .collect()
    };
    let mut out: Vec<Cell> = vec![];
    for c in &cells {
        if c.rng.is_some_and(|r| r.1 - r.0 >= 2) && c.words.is_empty() {
            continue;
        }
        let poly = if let Some((r0, r1, a, b)) = c.rng {
            let mut pts: Vec<(f64, f64)> = vec![];
            for col in a..=b {
                pts.extend(seam(r0, col)?);
            }
            for col in (a..=b).rev() {
                let mut s = seam(r1, col)?;
                s.reverse();
                pts.extend(s);
            }
            back_pts(&snap(&pts))
        } else if hdr_y > 0 && (c.rect[3] - hdy).abs() < 0.5 {
            let mut pts = vec![(c.rect[0], c.rect[1]), (c.rect[2], c.rect[1])];
            for &cc in c.cols.iter().rev() {
                let mut s = seam(0, cc as usize)?;
                s.reverse();
                pts.extend(s);
            }
            back_pts(&snap(&pts))
        } else {
            back_pts(&snap(&[
                (c.rect[0], c.rect[1]),
                (c.rect[2], c.rect[1]),
                (c.rect[2], c.rect[3]),
                (c.rect[0], c.rect[3]),
            ]))
        };
        let (px, py): (Vec<f64>, Vec<f64>) = poly.iter().map(|q| (q[0], q[1])).unzip();
        out.push(Cell {
            row_nums: c.rows.clone(),
            column_nums: c.cols.clone(),
            polygon: poly,
            bbox: [
                min_f(px.iter().copied()),
                min_f(py.iter().copied()),
                max_f(px.iter().copied()),
                max_f(py.iter().copied()),
            ],
            words: c
                .words
                .iter()
                .map(|&i| WordRef {
                    line: words[i].li,
                    word: words[i].wi,
                })
                .collect(),
        });
    }
    // quality metrics
    let mut cut = 0i64;
    for q in words.iter().filter(|q| q.content) {
        let b0 = q.c;
        let sh = p.row_shrink * (b0[3] - b0[1]);
        let b = [b0[0], b0[1] + sh, b0[2], b0[3] - sh];
        let a = ((b[2] - b[0]) * (b[3] - b[1])).max(1.0);
        let n = cells
            .iter()
            .filter(|c| {
                let ov = (b[2].min(c.rect[2]) - b[0].max(c.rect[0])).max(0.0)
                    * (b[3].min(c.rect[3]) - b[1].max(c.rect[1])).max(0.0);
                ov / a > 0.15
            })
            .count();
        cut += i64::from(n > 1);
    }
    let vrd = cv::dilate(&vr, 5, 1);
    let (mut iou, mut inkc): (Vec<f64>, Vec<f64>) = (vec![], vec![]);
    for &x in &seps {
        let xi = x.round_ties_even() as i64;
        let xc = xi.max(0) as usize;
        if xc >= wu {
            return Err(err("separator outside the crop"));
        }
        let col: Vec<u8> = (by0..(by1 + 1).min(hu))
            .map(|y| vrd.d[y * wu + xc])
            .collect();
        iou.push(if col.is_empty() {
            0.0
        } else {
            mean_u8(col.into_iter())
        });
        inkc.push(if by1 > by0 {
            mean_u8(
                (by0..(by1 + 1).min(hu))
                    .map(|y| text_ink.d[y * wu + xi.min(wu as i64 - 1).max(0) as usize]),
            )
        } else {
            0.0
        });
    }
    for &y in &ysep {
        let yi = (y.round_ties_even() as i64).min(hu as i64 - 1).max(0) as usize;
        inkc.push(mean_u8(text_ink.d[yi * wu..(yi + 1) * wu].iter().copied()));
    }
    info.set("rows_touching", json!(touch));
    info.set("rows", json!(nr as i64 + hoff));
    info.set("body_rows", json!(nr));
    info.set("header_rows", json!(hoff));
    info.set("words", json!(words.iter().filter(|q| q.content).count()));
    info.set("words_cut", json!(cut));
    info.set("cont_merged", json!(ncm));
    info.set(
        "rule_iou",
        if iou.is_empty() {
            Value::Null
        } else {
            json!(pyround(np_mean(&iou), 3))
        },
    );
    info.set(
        "ink_cut",
        json!(if inkc.is_empty() {
            0.0
        } else {
            pyround(np_mean(&inkc), 4)
        }),
    );
    info.set(
        "groups",
        json!(groups.iter().filter(|g| g.len() >= 2).count()),
    );
    info.set(
        "body_spans",
        json!(bspan.iter().map(Vec::len).sum::<usize>()),
    );
    info.set("words_crossing_separator", json!(0));
    let hl = info.get("header_labels").cloned().unwrap_or(json!(0));
    info.set("header_spans", hl);
    let mut filled_rows: HashMap<i64, i64> = HashMap::new();
    for c in &out {
        if !c.words.is_empty() && c.row_nums.len() == 1 {
            *filled_rows.entry(c.row_nums[0]).or_insert(0) += 1;
        }
    }
    info.set(
        "orphan_body_rows",
        json!(
            (hoff..nr as i64 + hoff)
                .filter(|r| filled_rows.get(r).copied().unwrap_or(0) == 1)
                .count()
        ),
    );
    Ok((Some(out), info))
}

/// The lattice branch: the ruling is the grid, every square one cell.
#[allow(clippy::too_many_arguments)]
fn lattice_fit(
    words: &[Wd],
    lat_y: &[f64],
    lat_x: &[f64],
    rules: &Plane,
    mi: &[[f64; 3]; 2],
    wu: usize,
    hu: usize,
    qwen_k: Option<u32>,
    mut info: FitInfo,
) -> Result<(Option<Vec<Cell>>, FitInfo), TransformError> {
    let ws_in: Vec<(bool, [f64; 4])> = words.iter().map(|q| (!q.t().is_empty(), q.b)).collect();
    let (lys, lxs, lg) = lattice_cells(&ws_in, lat_y, lat_x, wu, hu);
    let dy: Vec<f64> = lat_y.windows(2).map(|w| w[1] - w[0]).collect();
    let mb = np_median(&dy);
    let rr = cv::dilate(rules, 7, 7);
    let mut out: Vec<Cell> = vec![];
    for r in 0..lys.len() - 1 {
        for c in 0..lxs.len() - 1 {
            let bh = lys[r + 1] - lys[r];
            let ext = (r == 0 && lys[0] == 0.0 && lat_y[0] > 0.0)
                || (r == lys.len() - 2
                    && lys[lys.len() - 1] == hu as f64
                    && lat_y[lat_y.len() - 1] < hu as f64);
            let full = ext && !(0.6 * mb <= bh && bh <= 1.4 * mb);
            if full && c > 0 {
                continue;
            }
            let cc = if full { (0, lxs.len() - 2) } else { (c, c) };
            let ws: Vec<usize> = if full {
                (cc.0..=cc.1)
                    .flat_map(|c2| lg.get(&(r, c2)).cloned().unwrap_or_default())
                    .collect()
            } else {
                lg.get(&(r, c)).cloned().unwrap_or_default()
            };
            if ws.is_empty() && !full {
                let (x0e, x1e, y0e, y1e) = (tr(lxs[c]), tr(lxs[c + 1]), tr(lys[r]), tr(lys[r + 1]));
                let row = |y: i64| {
                    let y = y.clamp(0, hu as i64 - 1) as usize;
                    mean_u8(
                        (x0e.max(0) as usize..(x1e.max(0) as usize).min(wu))
                            .map(|x| rr.d[y * wu + x]),
                    )
                };
                let colm = |x: i64| {
                    let x = x.clamp(0, wu as i64 - 1) as usize;
                    mean_u8(
                        (y0e.max(0) as usize..(y1e.max(0) as usize).min(hu))
                            .map(|y| rr.d[y * wu + x]),
                    )
                };
                let ed = [row(y0e), row(y1e), colm(x0e), colm(x1e)];
                if np_mean(&ed) < 0.6 {
                    continue;
                }
            }
            let pts = [
                (lxs[cc.0], lys[r]),
                (lxs[cc.1 + 1], lys[r]),
                (lxs[cc.1 + 1], lys[r + 1]),
                (lxs[cc.0], lys[r + 1]),
            ]
            .map(|(x, y)| {
                let (a, b) = aff(mi, x, y);
                [pyround(a, 1), pyround(b, 1)]
            });
            let (px, py): (Vec<f64>, Vec<f64>) = pts.iter().map(|q| (q[0], q[1])).unzip();
            out.push(Cell {
                row_nums: vec![r as i64],
                column_nums: (cc.0 as i64..=cc.1 as i64).collect(),
                polygon: pts.to_vec(),
                bbox: [
                    min_f(px.iter().copied()),
                    min_f(py.iter().copied()),
                    max_f(px.iter().copied()),
                    max_f(py.iter().copied()),
                ],
                words: ws
                    .iter()
                    .map(|&i| WordRef {
                        line: words[i].li,
                        word: words[i].wi,
                    })
                    .collect(),
            });
        }
    }
    info.set("lattice", json!([lat_y.len(), lat_x.len()]));
    info.set("cols", json!(lxs.len() - 1));
    info.set("rows", json!(lys.len() - 1));
    info.set("body_rows", json!(lys.len() - 1));
    info.set("header_rows", json!(0));
    info.set("col_source", json!("lattice"));
    info.set("key_cols", json!([]));
    info.set("words", json!(words.iter().filter(|q| q.content).count()));
    info.set("words_cut", json!(0));
    info.set("cont_merged", json!(0));
    info.set("groups", json!(0));
    info.set("body_spans", json!(0));
    info.set("words_crossing_separator", json!(0));
    info.set("header_spans", json!(0));
    info.set("rule_iou", json!(1.0));
    info.set("ink_cut", json!(0.0));
    info.set("qwen_k", json!(qwen_k));
    info.set(
        "qwen_agrees",
        match qwen_k.filter(|&k| k != 0) {
            Some(k) => json!(k as usize == lxs.len() - 1),
            None => Value::Null,
        },
    );
    info.set("rows_touching", json!(0));
    info.set("orphan_body_rows", json!(0));
    Ok((Some(out), info))
}
