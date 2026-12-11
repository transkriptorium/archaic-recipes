//! The geometry helpers of `table_matrix.py` (`_runs`, `_slant`, `_slant_words`, `_lattice`, `_lattice_cells`, `_row_points`, `_line_points`,
//! `curvature`, `_pitch`, `drift_field`, `chain_field`) with the Python names. Each follows the Python line by line, including numpy's
//! summation order where a float sum can move a decision; fits (`np.polyfit`) are a column-scaled Jacobi SVD, equal to LAPACK to ~1e-12.
//! shortcut: `_rule_slant` (cv2.HoughLinesP, only with a Gipuzkoa book template) is not ported: the recipe never sets a book template.
use super::cv::{self, Img, Plane};
use crate::TransformError;
use crate::text::category;
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// `table_matrix.P`, the keys the live (non-book) paths read. Defaults are the Python's.
#[derive(Clone, Debug)]
pub struct TmParams {
    pub max_skew: f64,
    pub skew_step: f64,
    pub slant_span: f64,
    pub slant_min_lines: usize,
    pub row_tol: f64,
    pub row_pitch_frac: f64,
    pub dw_bl_pts: usize,
    pub bin_block_frac: f64,
    pub bin_c: f64,
    pub vrule_min_lh: f64,
    pub vrule_frac: f64,
    pub hrule_frac: f64,
    pub lat_h: f64,
    pub lat_v: f64,
    pub lat_merge: f64,
    pub lat_min_h: usize,
    pub lat_min_v: usize,
    pub lat_cv: f64,
    pub edge_frac: f64,
    pub edge_lh: f64,
    pub vrule_min: f64,
    pub min_gap_frac: f64,
    pub drift_strip_lh: f64,
    pub drift_win_rows: f64,
    pub drift_max_pitch: f64,
    pub drift_lambda: f64,
    pub chain_max_pitch: f64,
    pub chain_tilt_min: usize,
    pub chain_nsub: usize,
    pub close_px: usize,
    pub hrule_min: f64,
    pub vrule_weak: f64,
    pub hdr_max_frac: f64,
    pub hdr_num_max: f64,
    pub hdr_strong: f64,
    pub cover_tol: f64,
    pub strong_gap_frac: f64,
    pub weak_gap_frac: f64,
    pub row_shrink: f64,
    pub key_fill: f64,
    pub key_cofill: f64,
    pub key_sparse: f64,
    pub group_gap_frac: f64,
    pub dup_frac: f64,
    pub content_min_rows: usize,
    pub row_tail_frac: f64,
    pub empty_gap: f64,
    pub pitch_max_lh: f64,
    pub seam_bin_c: f64,
    pub col_row_dev: f64,
    pub seam_step: usize,
    pub seam_dev: f64,
    pub seam_step_cost: f64,
    pub seam_maxstep: usize,
    pub key_num_frac: f64,
    pub cont_indent_frac: f64,
    pub word_gap_frac: f64,
    pub span_min_frac: f64,
    pub double_frac: f64,
    pub hdr_gap_lh: f64,
    pub qwen_drop_max: f64,
    pub num_gap_frac: f64,
    pub num_gap_share: f64,
    pub snap_lh: f64,
    pub numcol_fill: f64,
    pub panel_rule: f64,
    pub panel_mid_lo: f64,
    pub panel_mid_hi: f64,
    pub panel_align: f64,
    pub panel_head_frac: f64,
    pub panel_alpha: f64,
    pub panel_sim: f64,
    pub slant_split: f64,
    pub gutter_max_lh: f64,
    pub curve_min: f64,
    pub dw_step_frac: f64,
    pub dw_gain: f64,
    pub drift_min_lh: f64,
    pub drift_sharp: f64,
    /// `DW_MODE`: `chain` (the default) or `drift`; the polynomial field of the Python (any other value) is not ported.
    pub dw_mode: DwMode,
    /// `ENTRY_NUMBERS` and `WBOX_INK` are Gipuzkoa and book-template switches that are not ported: `true` makes the fit an error.
    pub entry_numbers: bool,
    pub wbox_ink: bool,
}

/// `P['DW_MODE']`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DwMode {
    Chain,
    Drift,
}

impl Default for TmParams {
    fn default() -> Self {
        TmParams {
            max_skew: 2.0,
            skew_step: 0.1,
            slant_span: 0.2,
            slant_min_lines: 5,
            row_tol: 0.5,
            row_pitch_frac: 0.45,
            dw_bl_pts: 2,
            bin_block_frac: 1.5,
            bin_c: 12.0,
            vrule_min_lh: 2.5,
            vrule_frac: 0.05,
            hrule_frac: 0.06,
            lat_h: 0.5,
            lat_v: 0.3,
            lat_merge: 1.0,
            lat_min_h: 4,
            lat_min_v: 3,
            lat_cv: 0.35,
            edge_frac: 0.015,
            edge_lh: 1.0,
            vrule_min: 0.25,
            min_gap_frac: 0.8,
            drift_strip_lh: 2.0,
            drift_win_rows: 8.0,
            drift_max_pitch: 0.35,
            drift_lambda: 0.3,
            chain_max_pitch: 0.5,
            chain_tilt_min: 3,
            chain_nsub: 1,
            close_px: 3,
            hrule_min: 0.15,
            vrule_weak: 0.10,
            hdr_max_frac: 0.45,
            hdr_num_max: 0.1,
            hdr_strong: 0.7,
            cover_tol: 0.08,
            strong_gap_frac: 2.0,
            weak_gap_frac: 0.4,
            row_shrink: 0.18,
            key_fill: 0.5,
            key_cofill: 0.8,
            key_sparse: 0.6,
            group_gap_frac: 1.5,
            dup_frac: 1.0,
            content_min_rows: 2,
            row_tail_frac: 0.3,
            empty_gap: 3.0,
            pitch_max_lh: 2.5,
            seam_bin_c: 5.0,
            col_row_dev: 0.45,
            seam_step: 3,
            seam_dev: 0.5,
            seam_step_cost: 0.3,
            seam_maxstep: 4,
            key_num_frac: 0.6,
            cont_indent_frac: 0.5,
            word_gap_frac: 0.6,
            span_min_frac: 0.3,
            double_frac: 1.0,
            hdr_gap_lh: 6.0,
            qwen_drop_max: 0.95,
            num_gap_frac: 0.25,
            num_gap_share: 0.8,
            snap_lh: 0.6,
            numcol_fill: 0.2,
            panel_rule: 0.6,
            panel_mid_lo: 0.3,
            panel_mid_hi: 0.7,
            panel_align: 0.85,
            panel_head_frac: 0.2,
            panel_alpha: 0.5,
            panel_sim: 0.5,
            slant_split: 1.0,
            gutter_max_lh: 4.0,
            curve_min: 0.15,
            dw_step_frac: 0.02,
            dw_gain: 0.7,
            drift_min_lh: 0.5,
            drift_sharp: 1.02,
            dw_mode: DwMode::Chain,
            entry_numbers: false,
            wbox_ink: false,
        }
    }
}

/// A word of a table line: its box in the crop (after tightening when `tight`), its text, and its index among the line's Strings.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub bx: [f64; 4],
    pub text: String,
    pub idx: usize,
    pub tight: bool,
}

/// A text line of a table (`L` of table_pass.py): box and baseline relative to the crop.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub id: String,
    pub foreign: bool,
    pub bx: [f64; 4],
    pub baseline: Vec<[f64; 2]>,
    pub words: Vec<Word>,
}

pub(crate) static LEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[.·•∙…_\-\x{2013}\x{2014},:;\s]+$").unwrap());
pub(crate) static DITTO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)^([“”"„〃'`´,]+|id\.?|idem\.?|ídem\.?|»+|«+)$"#).unwrap());

/// `str.isalnum` as Python sees it: letters and numbers.
pub(crate) fn any_alnum(t: &str) -> bool {
    t.chars().any(|c| {
        let cat = category(c);
        cat.starts_with('L') || cat.starts_with('N')
    })
}

pub fn is_content(t: &str) -> bool {
    !t.is_empty() && !LEADER.is_match(t) && !DITTO.is_match(t) && any_alnum(t)
}

pub fn is_entry(t: &str) -> bool {
    !t.is_empty() && !LEADER.is_match(t) && (any_alnum(t) || DITTO.is_match(t))
}

// ---- numpy, where its arithmetic decides ----

/// `np.add.reduce` over a contiguous float32 array (pairwise, 128-element blocks, eight accumulators).
fn pairwise32(a: &[f32]) -> f32 {
    let n = a.len();
    if n < 8 {
        a.iter().fold(0.0, |s, v| s + v)
    } else if n <= 128 {
        let mut r: [f32; 8] = a[..8].try_into().unwrap();
        let mut i = 8;
        while i + 8 <= n {
            for (j, rj) in r.iter_mut().enumerate() {
                *rj += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        for v in &a[i..] {
            res += v;
        }
        res
    } else {
        let mut n2 = n / 2;
        n2 -= n2 % 8;
        pairwise32(&a[..n2]) + pairwise32(&a[n2..])
    }
}

pub fn np_sum(a: &[f64]) -> f64 {
    let n = a.len();
    if n < 8 {
        a.iter().fold(0.0, |s, v| s + v)
    } else if n <= 128 {
        let mut r: [f64; 8] = a[..8].try_into().unwrap();
        let mut i = 8;
        while i + 8 <= n {
            for (j, rj) in r.iter_mut().enumerate() {
                *rj += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        for v in &a[i..] {
            res += v;
        }
        res
    } else {
        let mut n2 = n / 2;
        n2 -= n2 % 8;
        np_sum(&a[..n2]) + np_sum(&a[n2..])
    }
}

pub fn np_mean(a: &[f64]) -> f64 {
    np_sum(a) / a.len() as f64
}

pub(crate) fn np_std(a: &[f64]) -> f64 {
    let m = np_mean(a);
    let sq: Vec<f64> = a.iter().map(|v| (v - m) * (v - m)).collect();
    (np_sum(&sq) / a.len() as f64).sqrt()
}

pub fn np_median(a: &[f64]) -> f64 {
    let mut s = a.to_vec();
    s.sort_by(|x, y| x.total_cmp(y));
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

/// `np.percentile(a, q)` (linear).
fn np_percentile(a: &[f64], q: f64) -> f64 {
    let mut s = a.to_vec();
    s.sort_by(|x, y| x.total_cmp(y));
    let virt = q / 100.0 * (s.len() - 1) as f64;
    let prev = virt.floor();
    let t = virt - prev;
    let (lo, hi) = (s[prev as usize], s[(prev as usize + 1).min(s.len() - 1)]);
    let diff = hi - lo;
    if t >= 0.5 {
        hi - diff * (1.0 - t)
    } else {
        lo + diff * t
    }
}

/// `np.searchsorted(a, v, side)`.
pub(crate) fn searchsorted(a: &[f64], v: f64, right: bool) -> usize {
    if right {
        a.partition_point(|&x| x <= v)
    } else {
        a.partition_point(|&x| x < v)
    }
}

/// `np.interp(x, xp, fp)`.
pub(crate) fn interp(x: f64, xp: &[f64], fp: &[f64]) -> f64 {
    let n = xp.len();
    if x > xp[n - 1] {
        return fp[n - 1];
    }
    if x < xp[0] {
        return fp[0];
    }
    let j = xp.partition_point(|&v| v <= x).saturating_sub(1);
    if j == n - 1 || xp[j] == x {
        fp[j]
    } else {
        let slope = (fp[j + 1] - fp[j]) / (xp[j + 1] - xp[j]);
        let r = slope * (x - xp[j]) + fp[j];
        if r.is_nan() {
            slope * (x - xp[j + 1]) + fp[j + 1]
        } else {
            r
        }
    }
}

/// `np.polyfit(x, y, deg)`: columns scaled to unit norm, least squares through a one-sided Jacobi SVD with numpy's `rcond`, highest power first.
pub fn polyfit(x: &[f64], y: &[f64], deg: usize) -> Vec<f64> {
    let (n, d) = (x.len(), deg + 1);
    // columns of the Vandermonde matrix, highest power first
    let mut cols: Vec<Vec<f64>> = (0..d)
        .map(|j| x.iter().map(|&v| v.powi((deg - j) as i32)).collect())
        .collect();
    let scale: Vec<f64> = cols
        .iter()
        .map(|c| c.iter().map(|v| v * v).sum::<f64>().sqrt())
        .collect();
    for (c, s) in cols.iter_mut().zip(&scale) {
        c.iter_mut().for_each(|v| *v /= s);
    }
    // V accumulates the rotations
    let mut v = vec![vec![0.0f64; d]; d];
    for (i, row) in v.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    for _ in 0..60 {
        let mut rotated = false;
        for p in 0..d {
            for q in p + 1..d {
                let (mut a, mut b, mut c) = (0.0, 0.0, 0.0);
                for k in 0..n {
                    a += cols[p][k] * cols[p][k];
                    b += cols[q][k] * cols[q][k];
                    c += cols[p][k] * cols[q][k];
                }
                if c.abs() <= 1e-15 * (a * b).sqrt() || c == 0.0 {
                    continue;
                }
                rotated = true;
                let zeta = (b - a) / (2.0 * c);
                let t = zeta.signum() / (zeta.abs() + (1.0 + zeta * zeta).sqrt());
                let (cs, sn) = (1.0 / (1.0 + t * t).sqrt(), t / (1.0 + t * t).sqrt());
                for k in 0..n {
                    let (u, w) = (cols[p][k], cols[q][k]);
                    cols[p][k] = cs * u - sn * w;
                    cols[q][k] = sn * u + cs * w;
                }
                for row in v.iter_mut() {
                    let (u, w) = (row[p], row[q]);
                    row[p] = cs * u - sn * w;
                    row[q] = sn * u + cs * w;
                }
            }
        }
        if !rotated {
            break;
        }
    }
    let sig: Vec<f64> = cols
        .iter()
        .map(|c| c.iter().map(|v| v * v).sum::<f64>().sqrt())
        .collect();
    let smax = sig.iter().cloned().fold(0.0, f64::max);
    let rcond = n as f64 * f64::EPSILON;
    let mut coef = vec![0.0f64; d];
    for i in 0..d {
        if sig[i] > rcond * smax && sig[i] > 0.0 {
            let proj: f64 =
                cols[i].iter().zip(y).map(|(a, b)| a * b).sum::<f64>() / (sig[i] * sig[i]);
            for (j, cj) in coef.iter_mut().enumerate() {
                *cj += v[j][i] * proj;
            }
        }
    }
    coef.iter().zip(&scale).map(|(c, s)| c / s).collect()
}

// ---- table_matrix ----

/// `_runs`: `[(start, end_exclusive)]` of the True runs.
pub fn runs(mask: &[bool]) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut s = None;
    for (i, &m) in mask.iter().enumerate() {
        match (m, s) {
            (true, None) => s = Some(i),
            (false, Some(a)) => {
                out.push((a, i));
                s = None;
            }
            _ => {}
        }
    }
    if let Some(a) = s {
        out.push((a, mask.len()));
    }
    out
}

/// `np.arange(-m, m + 1e-9, step)`: numpy fills `start + i * ((start + step) - start)`.
fn arange_angles(m: f64, step: f64) -> Vec<f64> {
    let (start, stop) = (-m, m + 1e-9);
    let delta = (start + step) - start;
    let n = ((stop - start) / step).ceil() as usize;
    (0..n).map(|i| start + i as f64 * delta).collect()
}

/// `_slant`: the angle (degrees) whose rotation of the downscaled ink gives the sharpest row profile.
/// There is no `_rule_slant` here: the Python reads the slant of printed rules with cv2.HoughLinesP only for a Gipuzkoa book template
/// (`TM.BOOK`), which this port does not carry; `tables::reject_book_template` refuses the params that would select it.
pub fn slant(ink: &Plane, p: &TmParams) -> Result<f64, TransformError> {
    let (w, h) = (ink.w, ink.h);
    let sc = (800.0 / w.max(h) as f64).min(1.0);
    let (dw, dh) = (
        ((w as f64 * sc) as usize).max(1),
        ((h as f64 * sc) as usize).max(1),
    );
    let small = cv::resize_area(ink, dw, dh)?;
    let small = Img::from_raw(dw, dh, small.d.iter().map(|&v| f32::from(v)).collect());
    let mut best = (0.0, -1.0f64);
    for a in arange_angles(p.max_skew, p.skew_step) {
        let m = cv::rotation_matrix_2d((dw as f64 / 2.0, dh as f64 / 2.0), a, 1.0);
        let r = cv::warp_affine_nearest(&small, &m, dw, dh);
        let pr: Vec<f32> = (0..dh)
            .map(|y| pairwise32(&r.d[y * dw..(y + 1) * dw]))
            .collect();
        let sq: Vec<f32> = pr.iter().map(|v| v * v).collect();
        let v = f64::from(pairwise32(&sq));
        if v > best.1 {
            best = (a, v);
        }
    }
    Ok(best.0)
}

fn median_line_height(lines: &[Line]) -> f64 {
    let mut hs: Vec<f64> = lines.iter().map(|l| l.bx[3] - l.bx[1]).collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    if hs.is_empty() {
        10.0
    } else {
        hs[hs.len() / 2]
    }
    .max(6.0)
}

/// `mh` of `_build_one` and the drift fields: the median line height, at least 6.
pub fn mh(lines: &[Line]) -> f64 {
    median_line_height(lines)
}

/// `_slant_words`: the slant of the text itself, `None` when too few rows qualify.
pub fn slant_words(lines: &[Line], w: usize, h: usize, p: &TmParams) -> Option<f64> {
    let mh_ = median_line_height(lines);
    let mut sl = vec![];
    for pts in row_points(lines, mh_, p) {
        let xs: Vec<f64> = pts.iter().map(|q| q.0).collect();
        let ys: Vec<f64> = pts.iter().map(|q| q.1).collect();
        let span = xs.iter().cloned().fold(f64::MIN, f64::max)
            - xs.iter().cloned().fold(f64::MAX, f64::min);
        if pts.len() < 3 || span < p.slant_span * w as f64 {
            continue;
        }
        sl.push(polyfit(&xs, &ys, 1)[0]);
    }
    if sl.len() < p.slant_min_lines {
        return None;
    }
    let m = np_median(&sl);
    let a = m.atan().to_degrees();
    let mut best: Option<(f64, f64)> = None;
    for cand in [a, -a] {
        let mm = cv::rotation_matrix_2d((w as f64 / 2.0, h as f64 / 2.0), cand, 1.0);
        let at = |x: f64, y: f64| {
            (
                mm[0][0] * x + mm[0][1] * y + mm[0][2],
                mm[1][0] * x + mm[1][1] * y + mm[1][2],
            )
        };
        let (p0, p1) = (at(0.0, 0.0), at(1000.0, 1000.0 * m));
        let res = ((p1.1 - p0.1) / (p1.0 - p0.0).max(1e-6)).abs();
        if best.is_none_or(|b| res < b.1) {
            best = Some((cand, res));
        }
    }
    best.map(|b| b.0.min(p.max_skew).max(-p.max_skew))
}

/// `_lattice`: rule positions `(ys, xs)` when the long-line profiles of `hr` and `vr` form a regular grid.
pub fn lattice(hr: &Plane, vr: &Plane, mh: f64, p: &TmParams) -> Option<(Vec<f64>, Vec<f64>)> {
    let lines_ = |prof: &[f64], thr: f64| -> Vec<f64> {
        let mut out: Vec<[f64; 2]> = vec![];
        let mask: Vec<bool> = prof.iter().map(|&v| v >= thr).collect();
        for (s, e) in runs(&mask) {
            let c = (s + e - 1) as f64 / 2.0;
            match out.last_mut() {
                Some(last) if c - last[1] <= p.lat_merge * mh => last[1] = c,
                _ => out.push([c, c]),
            }
        }
        out.iter().map(|r| (r[0] + r[1]) / 2.0).collect()
    };
    let row_mean: Vec<f64> = (0..hr.h)
        .map(|y| {
            np_sum(
                &hr.d[y * hr.w..(y + 1) * hr.w]
                    .iter()
                    .map(|&v| f64::from(v))
                    .collect::<Vec<_>>(),
            ) / hr.w as f64
        })
        .collect();
    let col_mean: Vec<f64> = (0..vr.w)
        .map(|x| {
            np_sum(
                &(0..vr.h)
                    .map(|y| f64::from(vr.d[y * vr.w + x]))
                    .collect::<Vec<_>>(),
            ) / vr.h as f64
        })
        .collect();
    let ys = lines_(&row_mean, p.lat_h);
    let xs = lines_(&col_mean, p.lat_v);
    if ys.len() < p.lat_min_h || xs.len() < p.lat_min_v {
        return None;
    }
    let bh: Vec<f64> = ys.windows(2).map(|w| w[1] - w[0]).collect();
    let bw: Vec<f64> = xs.windows(2).map(|w| w[1] - w[0]).collect();
    let min = |a: &[f64]| a.iter().cloned().fold(f64::MAX, f64::min);
    if min(&bh) < 1.2 * mh || min(&bw) < 1.2 * mh {
        return None;
    }
    if np_std(&bh) / np_mean(&bh) > p.lat_cv || np_std(&bw) / np_mean(&bw) > p.lat_cv {
        return None;
    }
    Some((ys, xs))
}

/// `_lattice_cells`: every square of the lattice one cell; a word goes to the square holding its centre. `words` are
/// `(has_text, deskewed box)`; the result is the (possibly extended) rules and, per `(row, col)`, the word indices.
#[allow(clippy::type_complexity)]
pub fn lattice_cells(
    words: &[(bool, [f64; 4])],
    ys: &[f64],
    xs: &[f64],
    w: usize,
    h: usize,
) -> (Vec<f64>, Vec<f64>, BTreeMap<(usize, usize), Vec<usize>>) {
    let (mut ys, mut xs) = (ys.to_vec(), xs.to_vec());
    if ys.is_empty() || xs.is_empty() {
        return (ys, xs, BTreeMap::new());
    }
    let ent: Vec<&[f64; 4]> = words.iter().filter(|(t, _)| *t).map(|(_, b)| b).collect();
    let cy = |b: &[f64; 4]| (b[1] + b[3]) / 2.0;
    let cx = |b: &[f64; 4]| (b[0] + b[2]) / 2.0;
    if ent.iter().any(|b| cy(b) < ys[0]) {
        ys.insert(0, 0.0);
    }
    if ent.iter().any(|b| cy(b) > *ys.last().unwrap()) {
        ys.push(h as f64);
    }
    if ent.iter().any(|b| cx(b) < xs[0]) {
        xs.insert(0, 0.0);
    }
    if ent.iter().any(|b| cx(b) > *xs.last().unwrap()) {
        xs.push(w as f64);
    }
    let (nr, nc) = (ys.len() as i64 - 1, xs.len() as i64 - 1);
    let mut g: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    for (i, (_, b)) in words.iter().enumerate() {
        let r = (searchsorted(&ys, cy(b), true) as i64 - 1)
            .min(nr - 1)
            .max(0) as usize;
        let c = (searchsorted(&xs, cx(b), true) as i64 - 1)
            .min(nc - 1)
            .max(0) as usize;
        g.entry((r, c)).or_default().push(i);
    }
    (ys, xs, g)
}

/// `_row_points`: baseline points per printed row (lines clustered by their centres).
pub fn row_points(lines: &[Line], mh: f64, p: &TmParams) -> Vec<Vec<(f64, f64)>> {
    let mut ls: Vec<&Line> = lines.iter().collect();
    ls.sort_by(|a, b| ((a.bx[1] + a.bx[3]) / 2.0).total_cmp(&((b.bx[1] + b.bx[3]) / 2.0)));
    let cen: Vec<f64> = ls.iter().map(|l| (l.bx[1] + l.bx[3]) / 2.0).collect();
    let dif: Vec<f64> = cen
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&d| d > 0.3 * mh)
        .collect();
    let pitch = if dif.is_empty() { mh } else { np_median(&dif) };
    let tol = (0.25 * mh).max((p.row_tol * mh).min(p.row_pitch_frac * pitch));
    let mut groups: Vec<Vec<(&Line, f64)>> = vec![];
    for (l, c) in ls.iter().zip(&cen) {
        match groups.last_mut() {
            Some(g) if c - g.last().unwrap().1 <= tol => g.push((l, *c)),
            _ => groups.push(vec![(l, *c)]),
        }
    }
    let mut out = vec![];
    for g in groups {
        let mut pts: Vec<(f64, f64)> = vec![];
        for (l, _) in g {
            if l.baseline.len() >= 3 {
                pts.extend(l.baseline.iter().map(|q| (q[0], q[1])));
            } else {
                pts.extend(
                    l.words
                        .iter()
                        .filter(|w| is_entry(&w.text))
                        .map(|w| ((w.bx[0] + w.bx[2]) / 2.0, w.bx[3])),
                );
            }
        }
        if pts.len() >= 3 {
            pts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
            out.push(pts);
        }
    }
    out
}

/// `_line_points`: per line, the points along its baseline (a PERO polyline of 3 or more points, else the centres of its content words).
pub fn line_points(lines: &[Line], p: &TmParams) -> Vec<Vec<(f64, f64)>> {
    lines
        .iter()
        .filter_map(|l| {
            let pts: Vec<(f64, f64)> = if l.baseline.len() >= 3 {
                l.baseline.iter().map(|q| (q[0], q[1])).collect()
            } else {
                l.words
                    .iter()
                    .filter(|w| is_content(&w.text))
                    .map(|w| ((w.bx[0] + w.bx[2]) / 2.0, (w.bx[1] + w.bx[3]) / 2.0))
                    .collect()
            };
            (pts.len() >= p.dw_bl_pts).then_some(pts)
        })
        .collect()
}

/// `curvature`: the median sagitta of the baselines in line heights, and how many rows it rests on.
pub fn curvature(lines: &[Line], w: usize, mh: f64, p: &TmParams) -> (f64, usize) {
    let mut sg = vec![];
    for pts in row_points(lines, mh, p) {
        let xs: Vec<f64> = pts.iter().map(|q| q.0).collect();
        let ys: Vec<f64> = pts.iter().map(|q| q.1).collect();
        let span = xs.iter().cloned().fold(f64::MIN, f64::max)
            - xs.iter().cloned().fold(f64::MAX, f64::min);
        if span < 0.4 * w as f64 || pts.len() < 4 {
            continue;
        }
        let a = polyfit(&xs, &ys, 2)[0];
        sg.push(a.abs() * (span / 2.0).powi(2));
    }
    if sg.is_empty() {
        (0.0, 0)
    } else {
        (np_median(&sg) / mh, sg.len())
    }
}

/// `_pitch`: the row pitch from vertically stacked lines.
pub fn pitch(lines: &[Line], mh: f64) -> f64 {
    let mut dif = vec![];
    for l in lines {
        let (b, cy) = (l.bx, (l.bx[1] + l.bx[3]) / 2.0);
        let mut best: Option<f64> = None;
        for m in lines {
            let (c, cy2) = (m.bx, (m.bx[1] + m.bx[3]) / 2.0);
            if cy2 - cy > 0.5 * mh
                && b[2].min(c[2]) - b[0].max(c[0]) >= 0.5 * (b[2] - b[0]).min(c[2] - c[0])
                && best.is_none_or(|v| cy2 - cy < v)
            {
                best = Some(cy2 - cy);
            }
        }
        if let Some(v) = best.filter(|&v| v < 4.0 * mh) {
            dif.push(v);
        }
    }
    if dif.len() >= 3 {
        np_median(&dif)
    } else {
        1.3 * mh
    }
}

/// The ink of `_slant`'s kin (`drift_field`, `chain_field`): adaptive threshold, 0/1.
pub(crate) fn ink_of(g: &Plane, mh: f64, p: &TmParams) -> Result<Plane, TransformError> {
    let blk = (((p.bin_block_frac * mh) as i64 | 1).max(15)) as usize;
    let mut ink = cv::adaptive_threshold_gaussian_inv(g, blk, p.bin_c)?;
    ink.d.iter_mut().for_each(|v| *v = u8::from(*v > 0));
    Ok(ink)
}

/// What `drift_field` returns: the displacement samples, `dy(x, y)`, the range, the sharpness gain and the pitch.
pub struct Drift {
    xc: Vec<f64>,
    yc: Vec<f64>,
    d: Vec<Vec<f64>>,
    pub range: f64,
    pub gain: f64,
    pub pitch: f64,
}

impl Drift {
    pub fn dy(&self, x: f64, y: f64) -> f64 {
        if self.yc.len() == 1 {
            return interp(x, &self.xc, &self.d[0]);
        }
        let yy = y.max(self.yc[0]).min(self.yc[self.yc.len() - 1]);
        let j1 = searchsorted(&self.yc, yy, false).clamp(1, self.yc.len() - 1);
        let j0 = j1 - 1;
        let t = (yy - self.yc[j0]) / (self.yc[j1] - self.yc[j0]).max(1e-6);
        interp(x, &self.xc, &self.d[j0]) * (1.0 - t) + interp(x, &self.xc, &self.d[j1]) * t
    }
}

/// `np.convolve(a, k, mode="same")` for an odd, symmetric kernel no longer than `a`.
fn convolve_same(a: &[f64], k: &[f64]) -> Vec<f64> {
    let half = (k.len() / 2) as i64;
    (0..a.len() as i64)
        .map(|i| {
            let mut s = 0.0;
            for (j, kj) in k.iter().enumerate() {
                let idx = i + half - j as i64;
                if idx >= 0 && idx < a.len() as i64 {
                    s += a[idx as usize] * kj;
                }
            }
            s
        })
        .collect()
}

fn ncc(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb) = (np_mean(a), np_mean(b));
    let a: Vec<f64> = a.iter().map(|v| v - ma).collect();
    let b: Vec<f64> = b.iter().map(|v| v - mb).collect();
    let prod =
        |x: &[f64], y: &[f64]| np_sum(&x.iter().zip(y).map(|(p, q)| p * q).collect::<Vec<_>>());
    let d = (prod(&a, &a) * prod(&b, &b)).sqrt();
    if d > 0.0 { prod(&a, &b) / d } else { 0.0 }
}

/// `drift_field`: the vertical drift of the printed rows from left to right, measured on the image. `g` is the grey crop.
pub fn drift_field(
    g: &Plane,
    lines: &[Line],
    mh: f64,
    p: &TmParams,
) -> Result<Option<Drift>, TransformError> {
    let (w, h) = (g.w, g.h);
    let ink = ink_of(g, mh, p)?;
    let vr = cv::morph_open(
        &ink,
        1,
        ((p.vrule_min_lh * mh) as usize).max((p.vrule_frac * h as f64) as usize),
    );
    let hr = cv::morph_open(&ink, ((p.hrule_frac * w as f64) as usize).max(3), 1);
    let mut rules = vr;
    rules
        .d
        .iter_mut()
        .zip(&hr.d)
        .for_each(|(a, b)| *a = (*a).max(*b));
    let rules = cv::dilate(&rules, 3, 3);
    let txt: Vec<f32> = ink
        .d
        .iter()
        .zip(&rules.d)
        .map(|(&i, &r)| f32::from(i * (1 - r)))
        .collect();
    let pitch_ = pitch(lines, mh);
    let sw = ((p.drift_strip_lh * mh) as usize).max(4);
    let ns = w / sw;
    if ns < 4 {
        return Ok(None);
    }
    let wh = (p.drift_win_rows * pitch_) as usize;
    let wins: Vec<usize> = if wh < h {
        (0..(h - wh / 2).max(1)).step_by((wh / 2).max(1)).collect()
    } else {
        vec![0]
    };
    let sig = (mh / 4.0).max(1.0);
    let hs = 3 * sig as i64;
    let mut k_: Vec<f64> = (-hs..=hs)
        .map(|i| (-0.5 * (i as f64 / sig).powi(2)).exp())
        .collect();
    let ksum = np_sum(&k_);
    k_.iter_mut().for_each(|v| *v /= ksum);
    let prof: Vec<Vec<f64>> = (0..ns)
        .map(|i| {
            let col: Vec<f64> = (0..h)
                .map(|y| f64::from(pairwise32(&txt[y * w + i * sw..y * w + (i + 1) * sw])))
                .collect();
            convolve_same(&col, &k_)
        })
        .collect(); // ns x H
    let mx = ((p.drift_max_pitch * pitch_) as i64).max(1);
    let mut dmat: Vec<Vec<f64>> = vec![];
    let mut yc = vec![];
    let mut prev: Option<Vec<f64>> = None;
    for &y0 in &wins {
        let y1 = h.min(y0 + wh);
        let pr: Vec<&[f64]> = prof.iter().map(|c| &c[y0..y1]).collect();
        let mut d = vec![0.0f64; ns];
        let mut rf: Option<Vec<f64>> = None;
        let mut cur = 0.0f64;
        let mut last: Option<usize> = None;
        let tot: Vec<f64> = pr.iter().map(|c| np_sum(c)).collect();
        let pos: Vec<f64> = tot.iter().cloned().filter(|&t| t > 0.0).collect();
        let minink = if pos.is_empty() {
            1.0
        } else {
            0.15 * np_median(&pos)
        };
        for i in 0..ns {
            let p_ = pr[i];
            if tot[i] < minink {
                d[i] = cur;
                continue;
            }
            if rf.is_none() {
                rf = Some(p_.to_vec());
                d[i] = cur;
                last = Some(i);
                continue;
            }
            let rfv = rf.as_ref().unwrap();
            let c0 = match (&prev, last) {
                (Some(pv), Some(l)) => cur + (pv[i] - pv[l]),
                _ => cur,
            };
            let mut best = (-1e18f64, 0i64);
            let r0 = c0.round_ties_even() as i64;
            for sft in r0 - mx..=r0 + mx {
                let (ra, rb) = (0.max(-sft) as usize, rfv.len() as i64 - 0.max(sft));
                let (pa, pb) = (0.max(sft) as usize, p_.len() as i64 - 0.max(-sft));
                if rb < ra as i64 || pb < pa as i64 {
                    continue;
                }
                let (a_, b_) = (&rfv[ra..rb as usize], &p_[pa..pb as usize]);
                if (a_.len() as f64) < 0.5 * rfv.len() as f64 {
                    continue;
                }
                let v = ncc(a_, b_) - p.drift_lambda * (sft as f64 - c0).abs() / mx as f64;
                if v > best.0 {
                    best = (v, sft);
                }
            }
            cur = best.1 as f64;
            d[i] = cur;
            last = Some(i);
            // np.roll(p_, -round(cur))
            let sh = cur.round_ties_even() as i64;
            let n = p_.len() as i64;
            let q: Vec<f64> = (0..n)
                .map(|j| p_[(j + sh).rem_euclid(n) as usize])
                .collect();
            rf = Some(rfv.iter().zip(&q).map(|(r, q)| 0.7 * r + 0.3 * q).collect());
        }
        prev = Some(d.clone());
        dmat.push(d);
        yc.push((y0 + y1) as f64 / 2.0);
    }
    if dmat.len() >= 3 {
        dmat = (0..dmat.len())
            .map(|j| {
                let lo = j.saturating_sub(1);
                let hi = (j + 2).min(dmat.len());
                (0..ns)
                    .map(|i| np_median(&dmat[lo..hi].iter().map(|r| r[i]).collect::<Vec<_>>()))
                    .collect()
            })
            .collect();
    }
    for row in dmat.iter_mut() {
        let m = np_mean(row);
        row.iter_mut().for_each(|v| *v -= m);
    }
    let xc: Vec<f64> = (0..ns).map(|i| (i as f64 + 0.5) * sw as f64).collect();
    let flat: Vec<f64> = dmat.iter().flatten().cloned().collect();
    let range = np_percentile(&flat, 95.0) - np_percentile(&flat, 5.0);
    let mut dr = Drift {
        xc,
        yc,
        d: dmat,
        range,
        gain: 0.0,
        pitch: pitch_,
    };
    // the straightened ink's row-profile sharpness against the original's
    let sharp = |im: &[f32]| -> f64 {
        let rows: Vec<f32> = (0..h)
            .map(|y| pairwise32(&im[y * w..(y + 1) * w]))
            .collect();
        let sq: Vec<f32> = rows.iter().map(|v| v * v).collect();
        f64::from(pairwise32(&sq))
    };
    let mapx: Vec<f32> = (0..h).flat_map(|_| (0..w).map(|x| x as f32)).collect();
    let mapy: Vec<f32> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| (y as f32 as f64 + dr.dy(x as f64, y as f64)) as f32)
        .collect();
    let st = cv::remap_linear_f32(&Img::from_raw(w, h, txt.clone()), &mapx, &mapy, w, h);
    dr.gain = sharp(&st.d) / sharp(&txt).max(1e-6);
    Ok(Some(dr))
}

/// What `chain_field` returns: the displacement field `dy(x, y)`, its range, the links between column bands and the pitch.
pub struct Chain {
    xp: Vec<f64>,
    vp: Vec<Vec<f64>>, // per XP sample, over `ys`
    ys: Vec<f64>,
    pub range: f64,
    pub links: Vec<(usize, usize, usize, f64)>,
    pub pitch: f64,
}

impl Chain {
    pub fn dy(&self, x: f64, y: f64) -> f64 {
        let yy = y.max(self.ys[0]).min(self.ys[self.ys.len() - 1]);
        let j1 = searchsorted(&self.ys, yy, false).clamp(1, self.ys.len() - 1);
        let j0 = j1 - 1;
        let t = (yy - self.ys[j0]) / (self.ys[j1] - self.ys[j0]).max(1e-6);
        let col = |j: usize| {
            let v: Vec<f64> = self.vp.iter().map(|r| r[j]).collect();
            interp(x, &self.xp, &v)
        };
        col(j0) * (1.0 - t) + col(j1) * t
    }
}

struct Entry {
    yl: f64,
    yr: f64,
    tilted: bool,
    pts: Vec<(f64, f64)>,
}

fn linspace(a: f64, b: f64, n: usize) -> Vec<f64> {
    if n == 1 {
        return vec![a];
    }
    let step = (b - a) / (n - 1) as f64;
    let mut v: Vec<f64> = (0..n).map(|i| i as f64 * step + a).collect();
    v[n - 1] = b;
    v
}

fn add(a: &[f64], b: &[f64]) -> Vec<f64> {
    a.iter().zip(b).map(|(x, y)| x + y).collect()
}

/// `chain_field`: rows follow the curved lines across the width; the offset of each column band is chained to its neighbour's from the
/// entries that face each other across the boundary. `g` is the grey crop.
pub fn chain_field(
    g: &Plane,
    lines: &[Line],
    mh: f64,
    p: &TmParams,
) -> Result<Option<Chain>, TransformError> {
    let (w, h) = (g.w, g.h);
    let pitch_ = pitch(lines, mh);
    let ink = ink_of(g, mh, p)?;
    let vr = cv::morph_open(
        &cv::morph_close(&ink, 1, 3),
        1,
        ((p.vrule_min_lh * mh) as usize).max((p.vrule_frac * h as f64) as usize),
    );
    let vr = cv::dilate(&vr, 7, 1);
    let vp: Vec<f64> = (0..w)
        .map(|x| {
            np_sum(
                &(0..h)
                    .map(|y| f64::from(vr.d[y * w + x]))
                    .collect::<Vec<_>>(),
            ) / h as f64
        })
        .collect();
    let edge = (p.edge_frac * w as f64).max(p.edge_lh * mh);
    let mask: Vec<bool> = vp.iter().map(|&v| v >= p.vrule_min).collect();
    let mut seps: Vec<f64> = runs(&mask)
        .into_iter()
        .map(|(s, e)| (s + e) as f64 / 2.0)
        .filter(|&c| edge < c && c < w as f64 - edge)
        .collect();
    let cw: Vec<&Word> = lines
        .iter()
        .flat_map(|l| &l.words)
        .filter(|q| is_content(&q.text))
        .collect();
    if seps.is_empty() {
        let mut cov = vec![0.0f64; w + 1];
        for q in &cw {
            let a = (q.bx[0] as i64).max(0) as usize;
            let b = ((w as f64).min(q.bx[2].ceil()) as i64 + 1).max(0) as usize;
            for c in cov.iter_mut().take(b.min(w + 1)).skip(a) {
                *c += 1.0;
            }
        }
        let lo = cw.iter().map(|q| q.bx[0]).fold(f64::MAX, f64::min);
        let hi = cw.iter().map(|q| q.bx[2]).fold(f64::MIN, f64::max);
        let (lo, hi) = if cw.is_empty() {
            (0.0, w as f64)
        } else {
            (lo, hi)
        };
        let mask: Vec<bool> = cov.iter().map(|&v| v <= 0.0).collect();
        seps = runs(&mask)
            .into_iter()
            .filter(|&(s, e)| {
                (e - s) as f64 >= p.min_gap_frac * mh && s as f64 > lo && (e as f64) < hi
            })
            .map(|(s, e)| (s + e) as f64 / 2.0)
            .collect();
    }
    seps.sort_by(|a, b| a.total_cmp(b));
    let mut xs = vec![0.0];
    xs.extend(seps);
    xs.push(w as f64);
    let nb = xs.len() - 1;
    if nb < 2 {
        return Ok(None);
    }
    let mut ent: Vec<Vec<Entry>> = (0..nb).map(|_| vec![]).collect();
    for l in lines {
        let mut by: Vec<(usize, Vec<&Word>)> = vec![];
        for q in &l.words {
            let t = q.text.trim();
            if t.is_empty() || t == "|" || t == "¦" {
                continue;
            }
            let cx = (q.bx[0] + q.bx[2]) / 2.0;
            let b_ = (searchsorted(&xs, cx, true) as i64 - 1).clamp(0, nb as i64 - 1) as usize;
            match by.iter_mut().find(|(k, _)| *k == b_) {
                Some((_, v)) => v.push(q),
                None => by.push((b_, vec![q])),
            }
        }
        for (b_, ws) in by {
            if !ws.iter().any(|q| is_entry(&q.text)) {
                continue;
            }
            let xc: Vec<f64> = ws.iter().map(|q| (q.bx[0] + q.bx[2]) / 2.0).collect();
            let yb: Vec<f64> = ws.iter().map(|q| q.bx[3]).collect();
            let ecs: Vec<f64> = ws
                .iter()
                .filter(|q| is_entry(&q.text))
                .map(|q| (q.bx[1] + q.bx[3]) / 2.0)
                .collect();
            let yc = np_mean(&ecs);
            let (xmin, xmax) = (
                xc.iter().cloned().fold(f64::MAX, f64::min),
                xc.iter().cloned().fold(f64::MIN, f64::max),
            );
            let (mut k_, tl_) = if ws.len() >= 2 && xmax - xmin >= 1.5 * mh {
                (polyfit(&xc, &yb, 1)[0], true)
            } else {
                (0.0, false)
            };
            k_ = k_.clamp(-0.15, 0.15);
            let xm = np_mean(
                &ws.iter()
                    .filter(|q| is_entry(&q.text))
                    .map(|q| (q.bx[0] + q.bx[2]) / 2.0)
                    .collect::<Vec<_>>(),
            );
            let mut pts: Vec<(f64, f64)> = xc.iter().cloned().zip(yb.iter().cloned()).collect();
            pts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
            ent[b_].push(Entry {
                yl: yc + k_ * (xs[b_] - xm),
                yr: yc + k_ * (xs[b_ + 1] - xm),
                tilted: tl_,
                pts,
            });
        }
    }
    if ent.iter().map(Vec::len).max().unwrap_or(0) < 5 {
        return Ok(None);
    }
    let lens: Vec<usize> = ent.iter().map(Vec::len).collect();
    let anc = lens
        .iter()
        .enumerate()
        .fold(0, |b, (i, &n)| if n > lens[b] { i } else { b });
    // np.arange(0, H + pitch, pitch)
    let nys = (((h as f64 + pitch_) - 0.0) / pitch_).ceil() as usize;
    let ys: Vec<f64> = (0..nys).map(|i| i as f64 * pitch_).collect();
    let ny = ys.len();
    let ns = p.chain_nsub.max(1);
    let prof = |b_: usize| -> Vec<Vec<f64>> {
        let ex = linspace(xs[b_], xs[b_ + 1], ns + 1);
        let e_: Vec<&Entry> = ent[b_].iter().filter(|e| e.tilted).collect();
        let mut out = vec![vec![0.0f64; ny]; ns + 1];
        if e_.len() < p.chain_tilt_min {
            return out;
        }
        for k in 0..ns {
            let (mut yy, mut ii) = (vec![], vec![]);
            for e in &e_ {
                let px: Vec<f64> = e.pts.iter().map(|q| q.0).collect();
                let py: Vec<f64> = e.pts.iter().map(|q| q.1).collect();
                let (lo_, hi_) = (
                    px.iter().cloned().fold(f64::MAX, f64::min),
                    px.iter().cloned().fold(f64::MIN, f64::max),
                );
                let span = ex[k + 1] - ex[k];
                if hi_.min(ex[k + 1]) - lo_.max(ex[k]) < 0.5 * span {
                    continue;
                }
                let a_ = if px.len() >= 2 {
                    polyfit(&px, &py, 1)[0]
                } else {
                    0.0
                };
                let sel: Vec<usize> = (0..px.len())
                    .filter(|&i| px[i] >= ex[k] - span && px[i] <= ex[k + 1] + span)
                    .collect();
                let spx: Vec<f64> = sel.iter().map(|&i| px[i]).collect();
                let spy: Vec<f64> = sel.iter().map(|&i| py[i]).collect();
                let sl = if sel.len() >= 2
                    && spx.iter().cloned().fold(f64::MIN, f64::max)
                        - spx.iter().cloned().fold(f64::MAX, f64::min)
                        >= 0.5 * span
                {
                    polyfit(&spx, &spy, 1)[0]
                } else {
                    a_
                };
                yy.push(np_mean(&py));
                ii.push(sl.clamp(-0.2, 0.2) * span);
            }
            if ii.len() >= 2 {
                let mut o: Vec<usize> = (0..yy.len()).collect();
                o.sort_by(|&a, &b| yy[a].total_cmp(&yy[b]));
                let (yy, ii): (Vec<f64>, Vec<f64>) = o.iter().map(|&i| (yy[i], ii[i])).unzip();
                let sm: Vec<f64> = yy
                    .iter()
                    .map(|&y_| {
                        np_median(
                            &yy.iter()
                                .zip(&ii)
                                .filter(|(yv, _)| (**yv - y_).abs() <= 4.0 * pitch_)
                                .map(|(_, iv)| *iv)
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect();
                let inter: Vec<f64> = ys.iter().map(|&y| interp(y, &yy, &sm)).collect();
                out[k + 1] = add(&out[k], &inter);
            } else {
                out[k + 1] = out[k].clone();
            }
        }
        out
    };
    let profs: Vec<Vec<Vec<f64>>> = (0..nb).map(prof).collect();
    let tilt = |b_: usize| profs[b_][ns].clone();
    let mut off: BTreeMap<(usize, usize), Vec<f64>> = BTreeMap::new();
    off.insert((anc, 0), vec![0.0; ny]);
    off.insert((anc, 1), tilt(anc));
    let mut links = vec![];
    for dirn in [1i64, -1] {
        let mut b_ = anc;
        while 0 <= b_ as i64 + dirn && b_ as i64 + dirn < nb as i64 {
            let nb_ = (b_ as i64 + dirn) as usize;
            let (near, far) = if dirn == 1 { (0, 1) } else { (1, 0) };
            if ent[nb_].is_empty() || ent[b_].is_empty() {
                let src = off[&(b_, far)].clone();
                off.insert((nb_, near), src.clone());
                let t_ = tilt(nb_);
                let moved = if dirn == 1 {
                    add(&src, &t_)
                } else {
                    src.iter().zip(&t_).map(|(a, b)| a + -b).collect()
                };
                off.insert((nb_, far), moved);
                b_ = nb_;
                continue;
            }
            let mut rb = b_;
            while rb != anc && (ent[rb].len() as f64) < 0.5 * ent[anc].len() as f64 {
                rb = (rb as i64 - dirn) as usize;
            }
            let ya: Vec<f64> = ent[rb]
                .iter()
                .map(|e| if dirn == 1 { e.yr } else { e.yl })
                .collect();
            let yb: Vec<f64> = ent[nb_]
                .iter()
                .map(|e| if dirn == 1 { e.yl } else { e.yr })
                .collect();
            let base = off[&(rb, far)].clone();
            let mut dif: Vec<(f64, f64)> = vec![];
            for &y_ in &yb {
                let j_ = ya.iter().enumerate().fold(0, |b, (i, v)| {
                    if (v - y_).abs() < (ya[b] - y_).abs() {
                        i
                    } else {
                        b
                    }
                });
                let d_ = y_ - ya[j_];
                if d_.abs() <= p.chain_max_pitch * pitch_ {
                    dif.push(((y_ + ya[j_]) / 2.0, d_));
                }
            }
            let rel: Vec<f64> = if dif.len() < 3 {
                vec![0.0; ny]
            } else {
                ys.iter()
                    .map(|&y_| {
                        let near_: Vec<f64> = dif
                            .iter()
                            .filter(|d| (d.0 - y_).abs() <= 4.0 * pitch_)
                            .map(|d| d.1)
                            .collect();
                        if near_.len() >= 2 {
                            np_median(&near_)
                        } else {
                            np_median(&dif.iter().map(|d| d.1).collect::<Vec<_>>())
                        }
                    })
                    .collect()
            };
            let med: f64 = format!("{:.1}", np_median(&rel)).parse().unwrap();
            links.push((b_, nb_, dif.len(), med));
            let first = add(&base, &rel);
            off.insert((nb_, near), first.clone());
            let t_ = tilt(nb_);
            let second = if dirn == 1 {
                add(&first, &t_)
            } else {
                first.iter().zip(&t_).map(|(a, b)| a + -b).collect()
            };
            off.insert((nb_, far), second);
            b_ = nb_;
        }
    }
    let (mut xp, mut vpv): (Vec<f64>, Vec<Vec<f64>>) = (vec![], vec![]);
    for b_ in 0..nb {
        let ex = linspace(xs[b_], xs[b_ + 1], ns + 1);
        for k in 0..=ns {
            xp.push(
                ex[k]
                    + if k == 0 {
                        0.01
                    } else if k == ns {
                        -0.01
                    } else {
                        0.0
                    },
            );
            vpv.push(if k < ns {
                add(&off[&(b_, 0)], &profs[b_][k])
            } else {
                off[&(b_, 1)].clone()
            });
        }
    }
    let flat: Vec<f64> = vpv.iter().flatten().cloned().collect();
    let m = np_mean(&flat);
    vpv.iter_mut()
        .for_each(|r| r.iter_mut().for_each(|v| *v -= m));
    let flat: Vec<f64> = vpv.iter().flatten().cloned().collect();
    let range = flat.iter().cloned().fold(f64::MIN, f64::max)
        - flat.iter().cloned().fold(f64::MAX, f64::min);
    Ok(Some(Chain {
        xp,
        vp: vpv,
        ys,
        range,
        links,
        pitch: pitch_,
    }))
}
