//! `layout_cleanup.cleanup`: (a) synthetic blocks lying beyond the print area at the image edge (or behind a gutter shadow) are a facing-page strip:
//! retyped `neighbour_page` and moved to the end of the PrintSpace; (b) fragmented synthetic text blocks that touch are merged into one.
use super::*;
use std::collections::BTreeMap;

const NB_PAD_LH: f64 = 0.5;
const NB_GAP_LH: f64 = 3.0;
const NB_GAP_MIN_LH: f64 = 1.0;
const NB_CUT_FRAC: f64 = 0.5;
const NB_EDGE_FRAC: f64 = 0.03;
const NB_SHADOW: f32 = 70.0;
const NB_SHADOW_W_LH: f64 = 1.0;
const MG_GAP_LH: f64 = 1.0;
const MG_XGAP_LH: f64 = 1.5;
const MG_FOREIGN: f64 = 0.05;
const MG_SIDE_MAX_LINES: usize = 3;

const Q: &str = "__q";

fn inter(a: &Box4, b: &Box4) -> f64 {
    (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0)
}

fn nlines(b: &El) -> usize {
    text_lines(b).count()
}

/// CPython `float // float`.
fn floordiv(a: f64, b: f64) -> f64 {
    let mut m = a % b;
    let mut d = (a - m) / b;
    if m != 0.0 && (b < 0.0) != (m < 0.0) {
        m += b;
        d -= 1.0;
    }
    let _ = m;
    if d != 0.0 {
        let f = d.floor();
        if d - f > 0.5 { f + 1.0 } else { f }
    } else {
        0f64.copysign(a / b)
    }
}

/// `np.median`.
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Current position of the PrintSpace child that was number `q` at the start.
fn find(ps: &El, q: usize) -> usize {
    ps.kids
        .iter()
        .position(|k| k.get(Q) == Some(&q.to_string()))
        .unwrap()
}

pub(crate) fn cleanup(
    root: &mut El,
    w: f64,
    _h: f64,
    g: Option<&Gray>,
) -> Result<Counts, TransformError> {
    let mut st = Counts::new();
    let Ok(ps0) = ps_of(root) else { return Ok(st) };
    let (mut syn, mut real, mut illus) = (vec![], vec![], vec![]); // original child numbers
    let mut lines: Vec<Box4> = vec![];
    for (i, b) in ps0.kids.iter_mut().enumerate() {
        b.set(Q, i.to_string());
        match b.name.as_str() {
            "TextBlock" => {
                lines.extend(text_lines(b).map(xyxy));
                if b.get("ID").unwrap_or("").starts_with("block_syn") {
                    syn.push(i);
                } else if b.get("TYPE") != Some("stamp") && nlines(b) >= 2 {
                    real.push(i);
                }
            }
            "Illustration" | "GraphicalElement" => illus.push(i),
            _ => {}
        }
    }
    let box_of = |ps: &El, q: usize| xyxy(&ps.kids[find(ps, q)]);
    if syn.is_empty() {
        unmark(ps0);
        return Ok(st);
    }
    let lh = if lines.is_empty() {
        20.0
    } else {
        median(lines.iter().map(|l| l[3] - l[1]).collect())
    };
    // (a) neighbour page
    if !real.is_empty() || g.is_some() {
        let ps = ps_of(root)?;
        let (px0, px1) = if real.is_empty() {
            (0.45 * w, 0.55 * w)
        } else {
            let bs: Vec<Box4> = real.iter().map(|&q| box_of(ps, q)).collect();
            (
                bs.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min),
                bs.iter().map(|b| b[2]).fold(f64::NEG_INFINITY, f64::max),
            )
        };
        let pad = NB_PAD_LH * lh;
        let mut side_hit: Vec<bool> = vec![];
        let mut pending: Vec<(usize, bool)> = vec![];
        let retype = |root: &mut El, q: usize, st: &mut Counts| -> Result<(), TransformError> {
            let tid = tag(root, "neighbour_page");
            let ps = ps_of(root)?;
            let i = find(ps, q);
            let mut b = ps.kids.remove(i);
            b.set("TYPE", "neighbour_page");
            let keep: Vec<&str> = b
                .get("TAGREFS")
                .unwrap_or("")
                .split_whitespace()
                .filter(|t| t.starts_with("LT_"))
                .collect();
            let refs = keep
                .into_iter()
                .chain([tid.as_str()])
                .collect::<Vec<_>>()
                .join(" ");
            b.set("TAGREFS", refs);
            bump(st, "neighbour_page_blocks", 1);
            bump(st, "neighbour_page_lines", nlines(&b) as u64);
            ps.kids.push(b);
            Ok(())
        };
        for &q in &syn {
            let ps = ps_of(root)?;
            let bx = box_of(ps, q);
            let (left, right) = (bx[2] <= px0 - pad, bx[0] >= px1 + pad);
            if !(left || right) {
                continue;
            }
            pending.push((q, left));
            let edge = bx[0] <= NB_EDGE_FRAC * w || bx[2] >= (1.0 - NB_EDGE_FRAC) * w;
            let mut shadow = false;
            if let Some(g) = g {
                let (a, z) = if left {
                    (bx[2] as i64, px0 as i64)
                } else {
                    (px1 as i64, bx[0] as i64)
                };
                let (y0, y1) = ((bx[1] as i64).max(0), (g.h as i64).min(bx[3] as i64 + 1));
                let (a, z) = (a.clamp(0, g.w as i64), z.clamp(0, g.w as i64));
                if z > a + 1 && y1 > y0 && a < z {
                    let (mut run, mut best) = (0usize, 0usize);
                    for x in a..z {
                        let sum: u64 = (y0..y1).map(|y| u64::from(g.at(x, y))).sum();
                        // numpy float32 mean over axis 0
                        let dark = (sum as f32) / ((y1 - y0) as f32) < NB_SHADOW;
                        run = if dark { run + 1 } else { 0 };
                        best = best.max(run);
                    }
                    shadow = best as f64 >= NB_SHADOW_W_LH * lh;
                }
            }
            let gap = if left { px0 - bx[2] } else { bx[0] - px1 };
            let ew = NB_EDGE_FRAC * w;
            let ls: Vec<Box4> = text_lines(&ps.kids[find(ps, q)]).map(xyxy).collect();
            let cut = ls
                .iter()
                .filter(|lb| if left { lb[0] <= ew } else { lb[2] >= w - ew })
                .count() as f64
                / ls.len().max(1) as f64;
            let strip = edge
                && !real.is_empty()
                && (gap >= NB_GAP_LH * lh || (gap >= NB_GAP_MIN_LH * lh && cut >= NB_CUT_FRAC));
            if !(strip || shadow) {
                continue;
            }
            retype(root, q, &mut st)?;
            if !side_hit.contains(&left) {
                side_hit.push(left);
            }
            bump(
                &mut st,
                if edge {
                    "neighbour_edge"
                } else {
                    "neighbour_shadow"
                },
                1,
            );
        }
        // once a strip on one side is the facing page, the other synthetic blocks beyond the print area on THAT side are too
        let mut inner: BTreeMap<bool, f64> = BTreeMap::new();
        for b in &ps_of(root)?.kids {
            if b.name == "TextBlock" && b.get("TYPE") == Some("neighbour_page") {
                let bx = xyxy(b);
                let lft = bx[2] <= px0;
                let v = inner.get(&lft).copied();
                inner.insert(
                    lft,
                    if lft {
                        v.unwrap_or(-1e9).max(bx[2])
                    } else {
                        v.unwrap_or(1e9).min(bx[0])
                    },
                );
            }
        }
        for (q, left) in pending {
            let ps = ps_of(root)?;
            if ps.kids[find(ps, q)].get("TYPE") == Some("neighbour_page")
                || !side_hit.contains(&left)
            {
                continue;
            }
            let bx = box_of(ps, q);
            let hit = if left {
                inner.get(&true).is_some_and(|i| bx[2] <= i + lh)
            } else {
                inner.get(&false).is_some_and(|i| bx[0] >= i - lh)
            };
            if hit {
                retype(root, q, &mut st)?;
                bump(&mut st, "neighbour_side", 1);
            }
        }
    }
    // (b) merge fragmented synthetic text blocks
    let ps = ps_of(root)?;
    let cand: Vec<usize> = syn
        .iter()
        .copied()
        .filter(|&q| ps.kids[find(ps, q)].get("TYPE") == Some("text"))
        .collect();
    let boxes: Vec<Box4> = cand.iter().map(|&q| box_of(ps, q)).collect();
    let mut par: Vec<usize> = (0..cand.len()).collect();
    fn root_of(par: &mut [usize], mut i: usize) -> usize {
        while par[i] != i {
            par[i] = par[par[i]];
            i = par[i];
        }
        i
    }
    let others: Vec<Box4> = real.iter().chain(&illus).map(|&q| box_of(ps, q)).collect();
    for i in 0..cand.len() {
        for j in i + 1..cand.len() {
            let (a, b) = (boxes[i], boxes[j]);
            let vg = a[1].max(b[1]) - a[3].min(b[3]);
            let hg = a[0].max(b[0]) - a[2].min(b[2]);
            if vg > MG_GAP_LH * lh || hg > MG_XGAP_LH * lh {
                continue;
            }
            if hg > 0.0 {
                let (na, nb) = (
                    nlines(&ps.kids[find(ps, cand[i])]),
                    nlines(&ps.kids[find(ps, cand[j])]),
                );
                if na.min(nb) > MG_SIDE_MAX_LINES {
                    continue;
                }
            }
            let u = [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ];
            let ua = ((u[2] - u[0]) * (u[3] - u[1])).max(1.0);
            if others.iter().any(|o| inter(&u, o) > MG_FOREIGN * ua) {
                continue;
            }
            let (ri, rj) = (root_of(&mut par, i), root_of(&mut par, j));
            par[ri] = rj;
        }
    }
    let mut groups: Vec<(usize, Vec<usize>)> = vec![]; // insertion-ordered by root's first appearance
    for i in 0..cand.len() {
        let r = root_of(&mut par, i);
        match groups.iter_mut().find(|g| g.0 == r) {
            Some(g) => g.1.push(i),
            None => groups.push((r, vec![i])),
        }
    }
    for (_, grp) in groups {
        if grp.len() < 2 {
            continue;
        }
        let ps = ps_of(root)?;
        let mut bl: Vec<usize> = grp.iter().map(|&i| cand[i]).collect();
        bl.sort_by_key(|&q| find(ps, q));
        let mut ls: Vec<El> = vec![];
        for &q in &bl {
            let i = find(ps, q);
            let kids = std::mem::take(&mut ps.kids[i].kids);
            let (l, rest): (Vec<El>, Vec<El>) =
                kids.into_iter().partition(|k| k.name == "TextLine");
            ps.kids[i].kids = rest;
            ls.extend(l);
        }
        let n = ls.len();
        let key = |l: &El| {
            let b = xyxy(l);
            (floordiv((b[1] + b[3]) / 2.0, (0.5 * lh).max(1.0)), b[0])
        };
        ls.sort_by(|a, b| {
            let (ka, kb) = (key(a), key(b));
            ka.0.partial_cmp(&kb.0)
                .unwrap()
                .then(ka.1.partial_cmp(&kb.1).unwrap())
        });
        let tid = tag(root, "t1_mergelist");
        let ps = ps_of(root)?;
        let hi = find(ps, bl[0]);
        let head = &mut ps.kids[hi];
        head.kids.extend(ls);
        let mut refs: Vec<String> = head
            .get("TAGREFS")
            .unwrap_or("")
            .split_whitespace()
            .map(String::from)
            .collect();
        refs.push(tid);
        refs.sort();
        refs.dedup();
        head.set("TAGREFS", refs.join(" "));
        head.kids.retain(|k| k.name != "Shape");
        refit(head);
        for &q in &bl[1..] {
            let i = find(ps, q);
            ps.kids.remove(i);
        }
        bump(&mut st, "merged_groups", 1);
        bump(&mut st, "merged_blocks", bl.len() as u64);
        bump(&mut st, "merged_lines", n as u64);
    }
    unmark(ps_of(root)?);
    Ok(st)
}

fn unmark(ps: &mut El) {
    ps.kids
        .iter_mut()
        .for_each(|k| k.attrs.retain(|(a, _)| a != Q));
}
