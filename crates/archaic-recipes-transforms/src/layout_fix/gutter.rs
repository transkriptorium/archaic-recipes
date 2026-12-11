//! `split_gutter_lines`: a TextLine that crosses a column gutter (an edge of a typed block strictly inside it, with the page showing the gutter)
//! becomes two lines `<id>_a` / `<id>_b`, split at the least-ink column of the page image.
use super::*;

#[derive(Clone)]
struct Word {
    text: String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    wc: f64,
}

/// `_ink_gap`: the column of least ink within +-win of the edge `ex`, from the page image (5-px smoothed; the widest flat minimum's centre).
fn ink_gap(g: &Gray, lb: Box4, ex: f64, win: f64) -> f64 {
    let (x0, x1) = (lb[0].max(ex - win) as i64, lb[2].min(ex + win) as i64);
    let (y0, y1) = (lb[1] as i64, lb[3] as i64);
    if x1 - x0 < 5 || y1 - y0 < 3 {
        return ex;
    }
    let mut vals: Vec<f64> = vec![];
    for y in y0..y1 {
        for x in x0..x1 {
            vals.push(f64::from(g.at(x, y)));
        }
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // numpy percentile 90, linear: virtual index (n-1)*0.9, lerp as numpy does
    let vi = (vals.len() - 1) as f64 * 0.9;
    let (lo, t) = (vi.floor() as usize, vi - vi.floor());
    let hi = (lo + 1).min(vals.len() - 1);
    let diff = vals[hi] - vals[lo];
    let p90 = if t >= 0.5 {
        vals[hi] - diff * (1.0 - t)
    } else {
        vals[lo] + diff * t
    };
    let thr = 200f64.min(p90 - 40.0);
    let n = (x1 - x0) as usize;
    let ink: Vec<f64> = (x0..x1)
        .map(|x| (y0..y1).filter(|&y| f64::from(g.at(x, y)) < thr).count() as f64)
        .collect();
    // np.convolve(ink, ones(5)/5, 'same')
    let sm: Vec<f64> = (0..n as i64)
        .map(|i| {
            (-2..=2)
                .filter(|d| (0..n as i64).contains(&(i + d)))
                .map(|d| ink[(i + d) as usize] * 0.2)
                .sum()
        })
        .collect();
    let m = sm.iter().copied().fold(f64::INFINITY, f64::min);
    let cand: Vec<usize> = (0..n).filter(|&i| sm[i] <= m + 1e-9).collect();
    let mut runs: Vec<&[usize]> = vec![];
    let mut s = 0;
    for i in 1..=cand.len() {
        if i == cand.len() || cand[i] - cand[i - 1] > 1 {
            runs.push(&cand[s..i]);
            s = i;
        }
    }
    let centre = |r: &[usize]| x0 as f64 + r.iter().sum::<usize>() as f64 / r.len() as f64;
    let key = |r: &[usize]| (r.len(), -(centre(r) - ex).abs());
    let mut best = runs[0];
    for r in &runs[1..] {
        let (a, b) = (key(r), key(best));
        if a.0 > b.0 || (a.0 == b.0 && a.1 > b.1) {
            best = r;
        }
    }
    centre(best)
}

/// `_words`: the PERO words of a line, boxes split by characters.
fn words(tl: &El) -> Vec<Word> {
    let mut out = vec![];
    for s in tl.kids.iter().filter(|s| s.name == "String") {
        let (x, y, w, h) = (
            fnum(s, "HPOS"),
            fnum(s, "VPOS"),
            fnum(s, "WIDTH"),
            fnum(s, "HEIGHT"),
        );
        let alts: Vec<&El> = s
            .kids
            .iter()
            .filter(|a| {
                a.name == "ALTERNATIVE" && a.get("PURPOSE").unwrap_or("").starts_with("pero")
            })
            .collect();
        let texts: Vec<String> = if alts.is_empty() {
            vec![s.get("CONTENT").unwrap_or("").to_string()]
        } else {
            alts.iter()
                .filter(|a| !a.text.is_empty())
                .map(|a| a.text.clone())
                .collect()
        };
        let wc = if alts.is_empty() {
            fnum(s, "WC")
        } else {
            alts.iter()
                .find_map(|a| {
                    let pu = a.get("PURPOSE").unwrap_or("");
                    let i = pu.find("WC=")? + 3;
                    let num: String = pu[i..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit() || *c == '.')
                        .collect();
                    num.parse().ok()
                })
                .unwrap_or_else(|| fnum(s, "WC"))
        };
        let n =
            texts.iter().map(|t| t.chars().count()).sum::<usize>() + texts.len().saturating_sub(1);
        let mut cur = x;
        for t in texts {
            let ww = w * t.chars().count() as f64 / n.max(1) as f64;
            out.push(Word {
                text: t,
                x: cur,
                y,
                w: ww,
                h,
                wc,
            });
            cur += ww + w / n.max(1) as f64;
        }
    }
    out
}

/// Sutherland-Hodgman clip of a polygon to a box.
/// shortcut: shapely/GEOS may start the ring elsewhere and wind it the other way, and repairs invalid polygons with buffer(0); none of the 12 fixture pages splits a line, upgrade when one does.
fn clip(poly: &[(f64, f64)], b: Box4) -> Vec<(f64, f64)> {
    let mut pts = poly.to_vec();
    for edge in 0..4 {
        let inside = |p: (f64, f64)| match edge {
            0 => p.0 >= b[0],
            1 => p.0 <= b[2],
            2 => p.1 >= b[1],
            _ => p.1 <= b[3],
        };
        let cross = |p: (f64, f64), q: (f64, f64)| {
            let (c, v) = match edge {
                0 => (b[0], true),
                1 => (b[2], true),
                2 => (b[1], false),
                _ => (b[3], false),
            };
            if v {
                let t = (c - p.0) / (q.0 - p.0);
                (c, p.1 + t * (q.1 - p.1))
            } else {
                let t = (c - p.1) / (q.1 - p.1);
                (p.0 + t * (q.0 - p.0), c)
            }
        };
        let mut out = vec![];
        for i in 0..pts.len() {
            let (cur, prev) = (pts[i], pts[(i + pts.len() - 1) % pts.len()]);
            match (inside(prev), inside(cur)) {
                (true, true) => out.push(cur),
                (true, false) => out.push(cross(prev, cur)),
                (false, true) => {
                    out.push(cross(prev, cur));
                    out.push(cur);
                }
                _ => {}
            }
        }
        pts = out;
        if pts.is_empty() {
            break;
        }
    }
    pts
}

/// `_poly`: the line's Polygon points, else its box ring (shapely `box`: starts at (maxx, miny)).
fn poly(tl: &El) -> Vec<(f64, f64)> {
    fn find(e: &El) -> Option<&El> {
        if e.name == "Polygon" {
            return Some(e);
        }
        e.kids.iter().find_map(find)
    }
    let parsed = find(tl).and_then(|pe| {
        let v: Option<Vec<(f64, f64)>> = pe
            .get("POINTS")?
            .split_whitespace()
            .map(|s| {
                let mut it = s.split(',');
                Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
            })
            .collect();
        v.filter(|v| v.len() >= 3)
    });
    parsed.unwrap_or_else(|| ring(xyxy(tl)))
}

fn ring(b: Box4) -> Vec<(f64, f64)> {
    vec![(b[2], b[1]), (b[2], b[3]), (b[0], b[3]), (b[0], b[1])]
}

const Q: &str = "__q";

fn qof(e: &El) -> Option<usize> {
    e.get(Q).and_then(|v| v.parse().ok())
}

fn unmark(e: &mut El) {
    e.attrs.retain(|(k, _)| k != Q);
    e.kids.iter_mut().for_each(unmark);
}

pub(crate) fn split_gutter_lines(
    root: &mut El,
    p: &LayoutFixParams,
    g: &Gray,
) -> Result<(Counts, Vec<String>), TransformError> {
    let mut st = Counts::new();
    let mut halves = vec![];
    let ps = ps_of(root)?;
    let tb: Vec<(usize, Box4)> = ps
        .kids
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            b.name == "TextBlock" && type_of(b).is_some() && b.get("TYPE") != Some("stamp")
        })
        .map(|(i, b)| (i, xyxy(b)))
        .collect();
    // every original line gets a marker (identity for `o is tl`) and a box snapshot
    let mut all: Vec<Box4> = vec![];
    for b in ps.kids.iter_mut().filter(|b| b.name == "TextBlock") {
        for l in b.kids.iter_mut().filter(|l| l.name == "TextLine") {
            l.set(Q, all.len().to_string());
            all.push(xyxy(l));
        }
    }
    let mut next_q = all.len();
    for bi in 0..ps.kids.len() {
        if ps.kids[bi].name != "TextBlock"
            || matches!(ps.kids[bi].get("TYPE"), Some("stamp" | "table"))
        {
            continue;
        }
        let mut qs = vec![];
        for l in ps.kids[bi].kids.iter_mut().filter(|l| l.name == "TextLine") {
            if qof(l).is_none() {
                l.set(Q, next_q.to_string());
                next_q += 1;
            }
            qs.push(qof(l).unwrap());
        }
        for q in qs {
            let Some(idx) = ps.kids[bi].kids.iter().position(|k| qof(k) == Some(q)) else {
                continue;
            };
            let tl = ps.kids[bi].kids[idx].clone();
            let lb = xyxy(&tl);
            let (lw, lh) = (lb[2] - lb[0], (lb[3] - lb[1]).max(1.0));
            if lw < 4.0 * lh {
                continue;
            }
            let mut edges: Vec<f64> = vec![];
            for (bj, bb) in &tb {
                if ps.kids[*bj].get("TYPE") == Some("table")
                    || lb[3].min(bb[3]) - lb[1].max(bb[1]) < 0.3 * lh
                {
                    continue;
                }
                for e in [bb[0], bb[2]] {
                    if lb[0] + p.min_side_frac * lw < e && e < lb[2] - p.min_side_frac * lw {
                        edges.push(e);
                    }
                }
            }
            // a real gutter: lines END near e (left column) AND START near e (right column)
            let evidence = |e: f64| {
                let (mut ends, mut starts) = (0u32, 0u32);
                for (i, ob) in all.iter().enumerate() {
                    if i == q {
                        continue;
                    }
                    ends += u32::from((ob[2] - e).abs() < 1.5 * lh && ob[0] < e - 3.0 * lh);
                    starts += u32::from((ob[0] - e).abs() < 1.5 * lh && ob[2] > e + 3.0 * lh);
                }
                ends.min(starts)
            };
            edges.retain(|&e| evidence(e) >= p.col_evidence);
            if edges.is_empty() {
                continue;
            }
            let mid = (lb[0] + lb[2]) / 2.0;
            let mut ex = edges[0];
            for &e in &edges[1..] {
                if (e - mid).abs() < (ex - mid).abs() {
                    ex = e;
                }
            }
            let ws = words(&tl);
            if ws.len() < 2 {
                continue;
            }
            let x = ink_gap(g, lb, ex, p.edge_win * lh);
            let l_: Vec<&Word> = ws.iter().filter(|w| w.x + w.w / 2.0 < x).collect();
            let r_: Vec<&Word> = ws.iter().filter(|w| w.x + w.w / 2.0 >= x).collect();
            if l_.is_empty() || r_.is_empty() {
                continue;
            }
            let pl = poly(&tl);
            let mut new = vec![];
            for (tag_, part, cb) in [
                ("a", l_, [lb[0] - 5.0, lb[1] - 5.0, x, lb[3] + 5.0]),
                ("b", r_, [x, lb[1] - 5.0, lb[2] + 5.0, lb[3] + 5.0]),
            ] {
                let mut nl = El::new("TextLine");
                nl.set("ID", format!("{}_{tag_}", tl.get("ID").unwrap_or("")));
                if let Some(bl) = tl.get("BASELINE").filter(|b| !b.is_empty()) {
                    nl.set("BASELINE", bl);
                }
                let mut pp = clip(&pl, cb);
                if pp.len() < 3 {
                    pp = ring(cb);
                }
                let mut pg = El::new("Polygon");
                pg.set(
                    "POINTS",
                    pp.iter()
                        .map(|(a, b)| format!("{},{}", int_str(*a), int_str(*b)))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                let mut sh = El::new("Shape");
                sh.kids.push(pg);
                nl.kids.push(sh);
                for w in part {
                    let mut s = El::new("String");
                    s.set("CONTENT", w.text.clone());
                    for (k, v) in [
                        ("HPOS", w.x),
                        ("VPOS", w.y),
                        ("WIDTH", w.w),
                        ("HEIGHT", w.h),
                    ] {
                        s.set(k, int_str(v));
                    }
                    s.set("WC", format!("{:.4}", w.wc));
                    nl.kids.push(s);
                }
                refit(&mut nl);
                new.push(nl);
            }
            // each half goes to the typed block whose box holds its centre (the smallest), else stays
            ps.kids[bi].kids.remove(idx);
            let mut at = idx;
            for nl in new {
                let nb = xyxy(&nl);
                let c = ((nb[0] + nb[2]) / 2.0, (nb[1] + nb[3]) / 2.0);
                let tgt = tb
                    .iter()
                    .filter(|(_, bb)| bb[0] <= c.0 && c.0 <= bb[2] && bb[1] <= c.1 && c.1 <= bb[3])
                    .min_by(|a, b| {
                        ((a.1[2] - a.1[0]) * (a.1[3] - a.1[1]))
                            .partial_cmp(&((b.1[2] - b.1[0]) * (b.1[3] - b.1[1])))
                            .unwrap()
                    })
                    .map(|t| t.0);
                halves.push(nl.get("ID").unwrap_or("").to_string());
                match tgt {
                    Some(t) if t != bi => {
                        let kids = &mut ps.kids[t].kids;
                        let pos = kids
                            .iter()
                            .enumerate()
                            .filter(|(_, l)| l.name == "TextLine")
                            .find(|(_, l)| xyxy(l)[1] > nb[1])
                            .map_or(kids.len(), |(k, _)| k);
                        kids.insert(pos, nl);
                    }
                    _ => {
                        ps.kids[bi].kids.insert(at, nl);
                        at += 1;
                    }
                }
            }
            bump(&mut st, "gutter_lines_split", 1);
        }
    }
    unmark(ps);
    Ok((st, halves))
}
