//! `build` (the panel split), `_build_dw` (the dewarp gate) and `_dewarp_fit` of `table_matrix.py`: facing pages and two-column indexes are
//! fitted panel by panel; a page whose rows drift (the chain field of `geom`, or the image-measured drift field) is resampled straight,
//! fitted there and the grid mapped back. Cells carry `WordRef`s into the lines given to `build`.
//! shortcut: the polynomial dewarp of the Python (`DW_MODE` neither `chain` nor `drift`, or `drift` on a curved page) is not ported: it needs
//! `np.linalg.lstsq` and is off the recipe path (`DW_MODE` defaults to `chain`); it is an error here.
use super::cv::{self, Img, Plane};
use super::fit::{Cell, FitInfo, WordRef, build_one, pyround};
use super::geom::{
    DwMode, Line, TmParams, Word, chain_field, curvature, drift_field, is_content, lattice,
    mh as median_mh, np_mean, np_median, np_std, runs, slant,
};
use crate::TransformError;
use crate::pil;
use image::RgbImage;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

type Fit = (Option<Vec<Cell>>, FitInfo);

fn err(m: &str) -> TransformError {
    TransformError::Input(m.to_string())
}

fn gray(im: &RgbImage) -> Plane {
    Img::from_raw(
        im.width() as usize,
        im.height() as usize,
        pil::to_gray(im).into_raw(),
    )
}

fn ink_of(g: &Plane, mh: f64, p: &TmParams) -> Result<Plane, TransformError> {
    super::geom::ink_of(g, mh, p)
}

/// The columns `a..b` of a plane.
fn cols(p: &Plane, a: usize, b: usize) -> Plane {
    let (a, b) = (a.min(p.w), b.min(p.w));
    let mut d = Vec::with_capacity((b - a) * p.h);
    for y in 0..p.h {
        d.extend_from_slice(&p.d[y * p.w + a..y * p.w + b]);
    }
    Img::from_raw(b - a, p.h, d)
}

/// The (hr, vr) of the lattice test of `_build_dw` and `build`: the slanted ink, closed and opened with long kernels.
fn lattice_test(
    ink: &Plane,
    mh: f64,
    close_h: (usize, usize),
    close_v: (usize, usize),
    p: &TmParams,
) -> Result<bool, TransformError> {
    let (w, h) = (ink.w, ink.h);
    let a = slant(ink, p)?;
    let m = cv::rotation_matrix_2d((w as f64 / 2.0, h as f64 / 2.0), a, 1.0);
    let ink0 = cv::warp_affine_nearest(ink, &m, w, h);
    let hr0 = cv::morph_open(
        &cv::morph_close(&ink0, close_h.0, close_h.1),
        ((p.hrule_frac * w as f64) as usize).max(3),
        1,
    );
    let vlen = ((p.vrule_min_lh * mh) as usize).max((p.vrule_frac * h as f64) as usize);
    let vr0 = cv::morph_open(&cv::morph_close(&ink0, close_v.0, close_v.1), 1, vlen);
    Ok(lattice(&hr0, &vr0, mh, p).is_some())
}

/// `_dewarp_fit`: resample the crop with the displacement `dy` (the straight frame `(x, y')` samples the page at `y' + dy`), fit there and
/// map the grid back. `poly_gain` is the straightening gain of the polynomial field (always `None` here).
fn dewarp_fit(
    crop: &RgbImage,
    lines: &[Line],
    qk: Option<u32>,
    dy: &dyn Fn(f64, f64) -> f64,
    extra: &[(&str, Value)],
    p: &TmParams,
) -> Result<Fit, TransformError> {
    let (w, h) = crop.dimensions();
    let (wu, hu) = (w as usize, h as usize);
    let mx: Vec<f32> = (0..wu * hu).map(|i| (i % wu) as f32).collect();
    let my: Vec<f32> = (0..wu * hu)
        .map(|i| ((i / wu) as f32 as f64 + dy((i % wu) as f64, (i / wu) as f64)) as f32)
        .collect();
    let mut dcrop = RgbImage::new(w, h);
    for k in 0..3 {
        let ch = Img::from_raw(wu, hu, crop.pixels().map(|px| px.0[k]).collect());
        let r = cv::remap_linear_replicate_u8(&ch, &mx, &my, wu, hu);
        for (px, v) in dcrop.pixels_mut().zip(&r.d) {
            px.0[k] = *v;
        }
    }
    let fwd = |b: [f64; 4]| -> [f64; 4] {
        let xs3 = [b[0], (b[0] + b[2]) / 2.0, b[2]];
        let ys: Vec<f64> = xs3
            .iter()
            .map(|&x| b[1] - dy(x, b[1]))
            .chain(xs3.iter().map(|&x| b[3] - dy(x, b[3])))
            .collect();
        [
            b[0],
            ys.iter().copied().fold(f64::INFINITY, f64::min),
            b[2],
            ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        ]
    };
    let dl: Vec<Line> = lines
        .iter()
        .map(|l| Line {
            id: l.id.clone(),
            foreign: l.foreign,
            bx: fwd(l.bx),
            baseline: vec![],
            words: l
                .words
                .iter()
                .map(|q| Word {
                    bx: fwd(q.bx),
                    ..q.clone()
                })
                .collect(),
        })
        .collect();
    let (flat_cells, mut flat_inf) = build_one(crop, lines, w, h, qk, false, p)?;
    let (cells, mut inf) = match build_one(&dcrop, &dl, w, h, qk, true, p) {
        Ok(r) => r,
        Err(e) => {
            let mut i = FitInfo::default();
            i.set("note", json!(format!("dewarp failed: {e}")));
            (None, i)
        }
    };
    let (Some(mut cells), Some(_)) = (cells, &flat_cells) else {
        for (k, v) in extra {
            flat_inf.set(k, v.clone());
        }
        flat_inf.set("dewarped", json!(false));
        flat_inf.set("dewarp_tried", json!(true));
        flat_inf.set(
            "dewarp_ink_cut",
            inf.get("ink_cut").cloned().unwrap_or(Value::Null),
        );
        return Ok((flat_cells, flat_inf));
    };
    let step = (p.dw_step_frac * wu as f64).max(4.0);
    for c in cells.iter_mut() {
        let poly = &c.polygon;
        let mut out: Vec<[f64; 2]> = vec![];
        for (i, a) in poly.iter().enumerate() {
            let b = poly[(i + 1) % poly.len()];
            let n = ((((b[0] - a[0]).abs() / step) as i64).max(1)) as usize;
            for t in 0..n {
                let x = a[0] + (b[0] - a[0]) * t as f64 / n as f64;
                let y = a[1] + (b[1] - a[1]) * t as f64 / n as f64;
                out.push([pyround(x, 1), pyround(y + dy(x, y), 1)]);
            }
        }
        let (xs, ys): (Vec<f64>, Vec<f64>) = out.iter().map(|q| (q[0], q[1])).unzip();
        c.bbox = [
            xs.iter().copied().fold(f64::INFINITY, f64::min),
            ys.iter().copied().fold(f64::INFINITY, f64::min),
            xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        ];
        c.polygon = out;
    }
    for (k, v) in extra {
        inf.set(k, v.clone());
    }
    inf.set("dewarped", json!(true));
    Ok((Some(cells), inf))
}

/// `_build_dw`: the dewarp gate. A ruled lattice is its own grid; otherwise the displacement field decides.
fn build_dw(
    crop: &RgbImage,
    lines: &[Line],
    qk: Option<u32>,
    p: &TmParams,
) -> Result<Fit, TransformError> {
    let (w, h) = crop.dimensions();
    let wu = w as usize;
    let mh = median_mh(lines);
    let (cv_, _) = curvature(lines, wu, mh, p);
    let g = gray(crop);
    let ink = ink_of(&g, mh, p)?;
    let flat = |extra: Vec<(&str, Value)>| -> Result<Fit, TransformError> {
        let (cells, mut inf) = build_one(crop, lines, w, h, qk, false, p)?;
        for (k, v) in extra {
            inf.set(k, v);
        }
        inf.set("dewarped", json!(false));
        Ok((cells, inf))
    };
    if lattice_test(&ink, mh, (3, 1), (1, 3), p)? {
        return flat(vec![("curvature", json!(pyround(cv_, 3)))]);
    }
    match p.dw_mode {
        DwMode::Chain => {
            let cf = chain_field(&g, lines, mh, p)?;
            match cf {
                Some(c) if c.range >= p.drift_min_lh * mh => dewarp_fit(
                    crop,
                    lines,
                    qk,
                    &|x, y| c.dy(x, y),
                    &[
                        ("curvature", json!(pyround(cv_, 3))),
                        ("drift_lh", json!(pyround(c.range / mh, 2))),
                        (
                            "chain_links",
                            json!(
                                c.links
                                    .iter()
                                    .map(|l| json!([l.0, l.1, l.2, l.3]))
                                    .collect::<Vec<_>>()
                            ),
                        ),
                    ],
                    p,
                ),
                c => flat(vec![
                    ("curvature", json!(pyround(cv_, 3))),
                    (
                        "drift_lh",
                        c.map_or(Value::Null, |c| json!(pyround(c.range / mh, 2))),
                    ),
                ]),
            }
        }
        DwMode::Drift if cv_ < p.curve_min => {
            let d = drift_field(&g, lines, mh, p)?;
            match d {
                Some(d) if d.range >= p.drift_min_lh * mh && d.gain >= p.drift_sharp => dewarp_fit(
                    crop,
                    lines,
                    qk,
                    &|x, y| d.dy(x, y),
                    &[
                        ("curvature", json!(pyround(cv_, 3))),
                        ("drift_lh", json!(pyround(d.range / mh, 2))),
                        ("drift_sharp", json!(pyround(d.gain, 3))),
                    ],
                    p,
                ),
                d => flat(vec![
                    ("curvature", json!(pyround(cv_, 3))),
                    (
                        "drift_lh",
                        d.as_ref()
                            .map_or(Value::Null, |d| json!(pyround(d.range / mh, 2))),
                    ),
                    (
                        "drift_sharp",
                        d.as_ref()
                            .map_or(Value::Null, |d| json!(pyround(d.gain, 3))),
                    ),
                ]),
            }
        }
        DwMode::Drift => Err(TransformError::NotPorted(
            "the polynomial dewarp (drift mode on a curved page)".into(),
        )),
    }
}

static NONWORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\W").unwrap());

/// One panel's lines, the words of each line on one side of `x` (by word centre), with the way back to the original words.
fn side(lines: &[Line], x: f64, left: bool) -> (Vec<Line>, Vec<Vec<WordRef>>) {
    let (mut out, mut map) = (vec![], vec![]);
    for (li, l) in lines.iter().enumerate() {
        let keep: Vec<usize> = (0..l.words.len())
            .filter(|&j| (((l.words[j].bx[0] + l.words[j].bx[2]) / 2.0) < x) == left)
            .collect();
        if keep.is_empty() {
            continue;
        }
        let ws: Vec<Word> = keep.iter().map(|&j| l.words[j].clone()).collect();
        let f = |k: usize, mn: bool| {
            let it = ws.iter().map(|q| q.bx[k]);
            if mn {
                it.fold(f64::INFINITY, f64::min)
            } else {
                it.fold(f64::NEG_INFINITY, f64::max)
            }
        };
        out.push(Line {
            id: l.id.clone(),
            foreign: l.foreign,
            bx: [f(0, true), f(1, true), f(2, false), f(3, false)],
            baseline: l
                .baseline
                .iter()
                .copied()
                .filter(|q| (q[0] < x) == left)
                .collect(),
            words: ws,
        });
        map.push(
            keep.iter()
                .map(|&j| WordRef { line: li, word: j })
                .collect(),
        );
    }
    (out, map)
}

/// The x-coverage profile (40 bins over the side's width) of a panel's content words and the share of lines that open with a word.
fn prof(lines: &[Line], x0: f64, x1: f64) -> (Vec<f64>, f64) {
    let (mut hst, mut n, mut al) = (vec![0.0f64; 40], 0usize, 0usize);
    for l in lines {
        let mut ws: Vec<&Word> = l.words.iter().filter(|q| is_content(&q.text)).collect();
        ws.sort_by(|a, b| a.bx[0].total_cmp(&b.bx[0]));
        let Some(first) = ws.first() else { continue };
        n += 1;
        let letters = first
            .text
            .chars()
            .filter(|&c| crate::text::category(c).starts_with('L'))
            .count();
        let digits = first
            .text
            .chars()
            .filter(|&c| crate::text::category(c) == "Nd" || "²³¹".contains(c))
            .count();
        al += usize::from(letters > digits);
        let mut m = [false; 40];
        let span = (x1 - x0).max(1.0);
        for q in ws {
            let a = (40.0 * (q.bx[0] - x0) / span) as i64;
            let b = (40.0 * (q.bx[2] - x0) / span).ceil() as i64;
            for v in m
                .iter_mut()
                .take(b.clamp(0, 40) as usize)
                .skip(a.max(0) as usize)
            {
                *v = true;
            }
        }
        for (h, on) in hst.iter_mut().zip(m) {
            *h += f64::from(u8::from(on));
        }
    }
    let d = n.max(1) as f64;
    (hst.iter().map(|v| v / d).collect(), al as f64 / d)
}

/// `np.corrcoef(a, b)[0, 1]`: centred sums, scaled by `1 / (n - 1)`, divided by both standard deviations.
fn corrcoef(a: &[f64], b: &[f64]) -> Result<f64, TransformError> {
    if a.len() < 2 || a.len() != b.len() {
        return Err(err("corrcoef needs two profiles of at least 2 bins"));
    }
    let (ma, mb) = (np_mean(a), np_mean(b));
    let (a, b): (Vec<f64>, Vec<f64>) = (
        a.iter().map(|v| v - ma).collect(),
        b.iter().map(|v| v - mb).collect(),
    );
    let dot = |x: &[f64], y: &[f64]| x.iter().zip(y).fold(0.0, |s, (p, q)| s + p * q);
    let f = 1.0 / (a.len() - 1) as f64;
    let (c00, c01, c11) = (dot(&a, &a) * f, dot(&a, &b) * f, dot(&b, &b) * f);
    Ok((c01 / c00.sqrt() / c11.sqrt()).clamp(-1.0, 1.0))
}

/// A panel's fit: its frame, lines, the way back and the result.
struct PanelFit {
    x0: i64,
    x1: i64,
    sub: RgbImage,
    sl: Vec<Line>,
    map: Vec<Vec<WordRef>>,
    cells: Option<Vec<Cell>>,
    inf: FitInfo,
}

/// `build`: panels first (facing half-tables or a two-column index in one block), each fitted on its own; else `_build_dw` on the frame.
pub fn build(
    crop: &RgbImage,
    lines: &[Line],
    w: u32,
    h: u32,
    qk: Option<u32>,
    p: &TmParams,
) -> Result<Fit, TransformError> {
    if crop.width() != w || crop.height() != h {
        return Err(err("the crop is not w x h"));
    }
    let (wu, hu) = (w as usize, h as usize);
    let (wf, hf) = (wu as f64, hu as f64);
    if wu < 2 || hu < 2 {
        let mut info = FitInfo::default();
        info.set("method", json!("matrix"));
        info.set("note", json!("degenerate crop"));
        return Ok((None, info));
    }
    let mh = median_mh(lines);
    let g = gray(crop);
    let ink = ink_of(&g, mh, p)?;
    let vlen = ((p.vrule_min_lh * mh) as usize).max((p.vrule_frac * hf) as usize);
    let vr = cv::dilate(&cv::morph_open(&ink, 1, vlen), 7, 1);
    let vp: Vec<f64> = (0..wu)
        .map(|x| (0..hu).map(|y| u64::from(vr.d[y * wu + x])).sum::<u64>() as f64 / hf)
        .collect();
    let pmask: Vec<bool> = vp.iter().map(|&v| v >= p.panel_rule).collect();
    let mut cands: Vec<i64> = runs(&pmask)
        .into_iter()
        .filter(|&(s, e)| {
            p.panel_mid_lo * wf <= (s + e) as f64 / 2.0
                && (s + e) as f64 / 2.0 <= p.panel_mid_hi * wf
        })
        .map(|(s, e)| ((s + e) / 2) as i64)
        .collect();
    let cl = p.close_px.max(1);
    if lattice_test(&ink, mh, (cl, 1), (1, cl), p)? {
        cands.clear();
    }
    let flat = curvature(lines, wu, mh, p).0 < p.curve_min;
    // facing pages: two page borders a little apart with no text between them are the book's gutter, tried first
    let allr: Vec<f64> = runs(&pmask)
        .into_iter()
        .map(|(s, e)| (s + e) as f64 / 2.0)
        .collect();
    let mut gut: Vec<(i64, (i64, i64))> = vec![];
    for pair in allr.windows(2) {
        let (xa, xb) = (pair[0], pair[1]);
        if p.double_frac * mh < xb - xa
            && xb - xa <= p.gutter_max_lh * mh
            && p.panel_mid_lo * wf <= (xa + xb) / 2.0
            && (xa + xb) / 2.0 <= p.panel_mid_hi * wf
            && lines
                .iter()
                .flat_map(|l| &l.words)
                .filter(|q| {
                    is_content(&q.text)
                        && xa < (q.bx[0] + q.bx[2]) / 2.0
                        && (q.bx[0] + q.bx[2]) / 2.0 < xb
                })
                .count()
                <= 2
        {
            let k = ((xa + xb) / 2.0) as i64;
            gut.push((k, (xa as i64, xb as i64)));
            // the dict keeps one entry per centre: a later pair with the same centre replaces the page borders
        }
    }
    let gut_x: Vec<i64> = {
        let mut v: Vec<i64> = vec![];
        for (k, _) in &gut {
            if !v.contains(k) {
                v.push(*k);
            }
        }
        v
    };
    let gut_range = |x: i64| gut.iter().rev().find(|(k, _)| *k == x).map(|(_, r)| *r);
    let cands: Vec<i64> = gut_x
        .iter()
        .copied()
        .chain(cands.iter().copied().filter(|c| !gut_x.contains(c)))
        .collect();
    let n_cands = cands.len();
    let mut tried: Vec<Value> = vec![];
    for x in cands {
        let xf = x as f64;
        let (l_, lmap) = side(lines, xf, true);
        let (r_, rmap) = side(lines, xf, false);
        if l_.len() < 5 || r_.len() < 5 {
            continue;
        }
        let cen = |ls: &[Line]| {
            let mut c: Vec<f64> = ls.iter().map(|l| (l.bx[1] + l.bx[3]) / 2.0).collect();
            c.sort_by(|a, b| a.total_cmp(b));
            c
        };
        let (cl_, cr) = (cen(&l_), cen(&r_));
        let dif: Vec<f64> = cl_
            .windows(2)
            .map(|q| q[1] - q[0])
            .filter(|&d| d > 0.3 * mh)
            .collect();
        let pitch = if dif.is_empty() { mh } else { np_median(&dif) };
        let ok = cl_
            .iter()
            .filter(|&&y| {
                cr.iter()
                    .map(|&z| (y - z).abs())
                    .fold(f64::INFINITY, f64::min)
                    <= p.row_pitch_frac * pitch * 0.5
            })
            .count() as f64
            / cl_.len() as f64;
        let top = |ls: &[Line]| -> HashSet<String> {
            ls.iter()
                .filter(|l| l.bx[1] < p.panel_head_frac * hf)
                .flat_map(|l| &l.words)
                .filter(|q| is_content(&q.text))
                .map(|q| NONWORD.replace_all(&q.text.to_lowercase(), "").into_owned())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let (hl, hr_) = (top(&l_), top(&r_));
        let rep = hl.intersection(&hr_).count() as f64 / hl.len().min(hr_.len()).max(1) as f64;
        let sl_l = slant(&cols(&ink, 0, x.max(0) as usize), p)?;
        let sl_r = slant(&cols(&ink, x.max(0) as usize, wu), p)?;
        let (pl, al_l) = prof(&l_, 0.0, xf);
        let (pr, al_r) = prof(&r_, xf, wf);
        let sim = if np_std(&pl) > 0.0 && np_std(&pr) > 0.0 {
            corrcoef(&pl, &pr)?
        } else {
            0.0
        };
        let same = al_l >= p.panel_alpha && al_r >= p.panel_alpha && sim >= p.panel_sim;
        tried.push(json!([
            x,
            pyround(ok, 2),
            pyround(rep, 2),
            pyround(sl_l - sl_r, 2),
            pyround(sim, 2),
            pyround(al_l, 2),
            pyround(al_r, 2)
        ]));
        if !(same
            || (flat && (sl_l - sl_r).abs() > p.slant_split)
            || (gut_x.contains(&x) && ok < p.panel_align))
        {
            continue;
        }
        let mut info = FitInfo::default();
        info.set("method", json!("matrix"));
        info.set("panels", json!(2));
        info.set("panel_x", json!(x));
        info.set("panel_align", json!(pyround(ok, 2)));
        let (xl, xr) = gut_range(x).unwrap_or((x, x));
        let mut fits: Vec<PanelFit> = vec![];
        for (x0, x1, ll, map) in [(0, xl + 2, l_, lmap), (xr - 2, wu as i64, r_, rmap)] {
            let sub = pil::crop_clamped(crop, x0, 0, x1, hu as i64)
                .ok_or_else(|| err("panel outside the crop"))?;
            let sl: Vec<Line> = ll
                .iter()
                .map(|l| Line {
                    id: l.id.clone(),
                    foreign: l.foreign,
                    bx: [l.bx[0] - x0 as f64, l.bx[1], l.bx[2] - x0 as f64, l.bx[3]],
                    baseline: l.baseline.clone(),
                    words: l
                        .words
                        .iter()
                        .map(|q| Word {
                            bx: [q.bx[0] - x0 as f64, q.bx[1], q.bx[2] - x0 as f64, q.bx[3]],
                            ..q.clone()
                        })
                        .collect(),
                })
                .collect();
            let (cells, inf) = build_dw(&sub, &sl, None, p)?;
            fits.push(PanelFit {
                x0,
                x1,
                sub,
                sl,
                map,
                cells,
                inf,
            });
        }
        let colsn = |f: &PanelFit| f.inf.get("cols").and_then(Value::as_i64).unwrap_or(0);
        if same && fits.iter().all(|f| f.cells.is_some()) && colsn(&fits[0]) != colsn(&fits[1]) {
            let k_ = colsn(&fits[0]).max(colsn(&fits[1]));
            for f in fits.iter_mut() {
                if colsn(f) < k_ {
                    let (c2, i2) = build_dw(&f.sub, &f.sl, Some(k_ as u32), p)?;
                    if c2.is_some() && i2.get("cols").and_then(Value::as_i64) == Some(k_) {
                        f.cells = c2;
                        f.inf = i2;
                        info.set("panel_cols_from_twin", json!(true));
                    }
                }
            }
        }
        let mut out: Vec<Cell> = vec![];
        let mut coff = 0i64;
        let mut panel_info: Vec<Value> = vec![];
        let (mut rows, mut hrows) = (0i64, 0i64);
        let (mut sums, mut dewarped, mut curv) = ([0i64; 5], false, 0.0f64);
        for f in fits {
            let Some(mut cells) = f.cells else { continue };
            let left_ = f.x0 == 0;
            for c in cells.iter_mut() {
                c.column_nums.iter_mut().for_each(|k| *k += coff);
                for q in c.polygon.iter_mut() {
                    q[0] = if left_ && (q[0] + f.x0 as f64 - f.x1 as f64).abs() < 1.5 * mh {
                        f.x1 as f64
                    } else if !left_ && q[0].abs() < 1.5 * mh {
                        f.x0 as f64
                    } else {
                        q[0] + f.x0 as f64
                    };
                }
                c.bbox = [
                    c.bbox[0] + f.x0 as f64,
                    c.bbox[1],
                    c.bbox[2] + f.x0 as f64,
                    c.bbox[3],
                ];
                for wr in c.words.iter_mut() {
                    *wr = f.map[wr.line][wr.word];
                }
            }
            coff += f.inf.get("cols").and_then(Value::as_i64).unwrap_or(0);
            out.extend(cells);
            for (i, k) in [
                "words_cut",
                "cont_merged",
                "groups",
                "body_spans",
                "orphan_body_rows",
            ]
            .iter()
            .enumerate()
            {
                sums[i] += f.inf.get(k).and_then(Value::as_i64).unwrap_or(0);
            }
            rows = rows.max(f.inf.get("rows").and_then(Value::as_i64).unwrap_or(0));
            hrows = hrows.max(
                f.inf
                    .get("header_rows")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            );
            let keys = [
                "cols",
                "rows",
                "header_rows",
                "rule_iou",
                "ink_cut",
                "col_source",
                "slant_deg",
                "curvature",
                "dewarped",
                "valleys",
                "xcov_lohi",
                "merged_empty",
                "qwen_k",
            ];
            panel_info.push(Value::Object(
                keys.iter()
                    .map(|k| (k.to_string(), f.inf.get(k).cloned().unwrap_or(Value::Null)))
                    .collect(),
            ));
            dewarped = dewarped
                || f.inf
                    .get("dewarped")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            curv = curv.max(f.inf.num("curvature").unwrap_or(0.0));
        }
        for (i, k) in [
            "words_cut",
            "cont_merged",
            "groups",
            "body_spans",
            "orphan_body_rows",
        ]
        .iter()
        .enumerate()
        {
            info.set(k, json!(sums[i]));
        }
        info.set("rows", json!(rows));
        info.set("header_rows", json!(hrows));
        info.set("dewarped", json!(dewarped));
        info.set(
            "curvature",
            if curv == 0.0 { json!(0) } else { json!(curv) },
        );
        let ious: Vec<f64> = panel_info
            .iter()
            .filter_map(|pi| pi["rule_iou"].as_f64())
            .collect();
        info.set(
            "rule_iou",
            json!(pyround(
                if ious.is_empty() { 0.0 } else { np_mean(&ious) },
                3
            )),
        );
        let inks: Vec<f64> = panel_info
            .iter()
            .map(|pi| pi["ink_cut"].as_f64().unwrap_or(0.0))
            .collect();
        info.set("ink_cut", json!(pyround(np_mean(&inks), 4)));
        info.set("panel_info", Value::Array(panel_info));
        info.set("panel_tried", Value::Array(tried));
        info.set("cols", json!(coff));
        info.set("col_source", json!("panels"));
        info.set("qwen_k", json!(qk));
        info.set("qwen_agrees", Value::Null);
        info.set("slant_deg", Value::Null);
        info.set("key_cols", Value::Null);
        info.set("header_labels", Value::Null);
        info.set("words_crossing_separator", json!(0));
        info.set("header_spans", json!(0));
        return Ok((Some(out), info));
    }
    let (cells, mut inf) = build_dw(crop, lines, qk, p)?;
    inf.set("panel_tried", Value::Array(tried));
    inf.set("panel_cands", json!(n_cands));
    let (a, b) = (
        (p.panel_mid_lo * wf) as usize,
        ((p.panel_mid_hi * wf) as usize).min(wu),
    );
    if a >= b {
        return Err(err("crop too narrow for the panel profile"));
    }
    inf.set(
        "vp_mid_max",
        json!(pyround(
            vp[a..b].iter().copied().fold(f64::NEG_INFINITY, f64::max),
            2
        )),
    );
    Ok((cells, inf))
}
