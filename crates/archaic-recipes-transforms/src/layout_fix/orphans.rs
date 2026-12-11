//! `fix_orphans`: PERO lines no PP-DocLayout box overlaps (the catch-all TextBlock without TYPE) are clustered, then each cluster gets a block:
//! tier 2 = the label PP-DocLayout gives a crop around it, tier 1 = extend the block above or a new synthetic block.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

static NUMRX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*([-—–]?\s*\d{1,4}\s*[-—–]?|p[áàa]g(ina)?\.?[\s\-—–.]*\d+|n[úùu]m(ero)?\.?[\s\-—–.]*\d+|n\.?\s*[º°o]\.?\s*\d+)\s*[.,]?\s*$").unwrap()
});

const ILLU: [&str; 3] = ["image", "chart", "figure"];

struct Ln {
    el: Option<El>,
    b: Box4,
    /// index among the PrintSpace's children (at the start) of the orphan block it came from
    origin: usize,
}

fn clusters(lns: &[Ln], p: &LayoutFixParams) -> Vec<Vec<usize>> {
    let mut cl: Vec<Vec<usize>> = vec![];
    for (i, l) in lns.iter().enumerate() {
        let (b, h) = (l.b, (l.b[3] - l.b[1]).max(1.0));
        if let Some(last) = cl.last_mut() {
            let pb = lns[*last.last().unwrap()].b;
            let ph = (pb[3] - pb[1]).max(1.0);
            let gap = b[1] - pb[3];
            if -0.5 * h.min(ph) <= gap
                && gap < p.cluster_gap * h.max(ph)
                && xov(&b, &pb) >= p.cluster_xov * (b[2] - b[0]).min(pb[2] - pb[0])
            {
                last.push(i);
                continue;
            }
        }
        cl.push(vec![i]);
    }
    cl
}

fn cbox(lns: &[Ln], c: &[usize]) -> Box4 {
    let f = |g: fn(f64, f64) -> f64, i: usize| c.iter().map(|&k| lns[k].b[i]).reduce(g).unwrap();
    [
        f(f64::min, 0),
        f(f64::min, 1),
        f(f64::max, 2),
        f(f64::max, 3),
    ]
}

/// Upper median of the line heights (`sorted(...)[len // 2]`).
fn lh(heights: Vec<f64>) -> f64 {
    let mut h: Vec<f64> = heights.into_iter().map(|v| v.max(1.0)).collect();
    h.sort_by(|a, b| a.partial_cmp(b).unwrap());
    h[h.len() / 2]
}

fn titleish(tl: &El, ref_w: f64, p: &LayoutFixParams) -> bool {
    let t = line_text(tl);
    let b = xyxy(tl);
    let letters: Vec<char> = t.chars().filter(|c| c.is_alphabetic()).collect();
    let upper = letters.len() >= 3
        && letters.iter().filter(|c| c.is_uppercase()).count() as f64 / letters.len() as f64 > 0.7;
    (b[2] - b[0]) < p.title_frac * ref_w || upper
}

pub(crate) fn fix_orphans(
    root: &mut El,
    w: f64,
    h: f64,
    p: &LayoutFixParams,
    page: &Page,
    layout: Option<&dyn LayoutClient>,
) -> Result<Counts, TransformError> {
    let mut st = Counts::new();
    // ps children by role, as `_blocks`
    let mut obstacles: Vec<(usize, bool, Box4)> = vec![]; // (child index, is TextBlock, box)
    let mut illus = vec![];
    let mut orph = vec![];
    for (i, b) in ps_of(root)?.kids.iter().enumerate() {
        match b.name.as_str() {
            "TextBlock" if type_of(b).is_some() && b.get("TYPE") != Some("stamp") => {
                obstacles.push((i, true, xyxy(b)))
            }
            "TextBlock" if type_of(b).is_none() => orph.push(i),
            "Illustration" => illus.push((i, false, xyxy(b))),
            _ => {}
        }
    }
    obstacles.extend(illus);
    // every orphan line leaves its block now: each cluster ends in exactly one move, so the order is all that matters
    let mut lns: Vec<Ln> = vec![];
    for &oi in &orph {
        let kids = std::mem::take(&mut ps_of(root)?.kids[oi].kids);
        let (ls, rest): (Vec<El>, Vec<El>) = kids.into_iter().partition(|k| k.name == "TextLine");
        ps_of(root)?.kids[oi].kids = rest;
        lns.extend(ls.into_iter().map(|l| Ln {
            b: xyxy(&l),
            el: Some(l),
            origin: oi,
        }));
    }
    st.insert("orphan_lines".into(), lns.len() as u64);
    if lns.is_empty() {
        return Ok(st);
    }
    let cls = clusters(&lns, p);
    st.insert("clusters".into(), cls.len() as u64);
    let mut cur: Vec<usize> = (0..ps_of(root)?.kids.len()).collect(); // original child index -> current index
    let mut nsyn = 0;
    for c in &cls {
        let cb = cbox(&lns, c);
        let lhc = lh(c.iter().map(|&k| lns[k].b[3] - lns[k].b[1]).collect());
        let (mut rule, mut label): (Option<String>, String) = (None, String::new());
        // ---- tier 2
        if let Some(layout) = layout {
            let m = p.t2_min_px.max(p.t2_margin * (cb[3] - cb[1]));
            let (x0, y0, x1, y1) = (
                (cb[0] - m).max(0.0),
                (cb[1] - m).max(0.0),
                (cb[2] + m).min(w),
                (cb[3] + m).min(h),
            );
            let bx = [x0 as i64, y0 as i64, x1 as i64, y1 as i64];
            let regs =
                match layout.regions(&page.crop(bx), (bx[0].max(0) as u32, bx[1].max(0) as u32)) {
                    Ok(r) => r,
                    Err(_) => {
                        bump(&mut st, "tier2_errors", 1);
                        vec![]
                    }
                };
            let ca = ((cb[2] - cb[0]) * (cb[3] - cb[1])).max(1.0);
            let mut best: Option<(f64, &str)> = None;
            for r in &regs {
                if ILLU.contains(&r.label.as_str()) {
                    continue;
                }
                let rb = [
                    r.bbox[0] + x0,
                    r.bbox[1] + y0,
                    r.bbox[2] + x0,
                    r.bbox[3] + y0,
                ];
                let inter = xov(&cb, &rb) * (cb[3].min(rb[3]) - cb[1].max(rb[1])).max(0.0);
                if inter / ca >= p.t2_cover && best.is_none_or(|b| inter > b.0) {
                    best = Some((inter, &r.label));
                }
            }
            if let Some((_, lab)) = best {
                let src = if lab == "seal" { "stamp" } else { lab };
                label = p
                    .t2_label_map
                    .iter()
                    .find(|(k, _)| k == src)
                    .map_or(src, |(_, v)| v.as_str())
                    .to_string();
                rule = Some(format!("t2_{src}"));
                bump(&mut st, &format!("tier2_label:{src}"), 1);
                bump(&mut st, "tier2_resolved", 1);
            }
        }
        // ---- tier 1
        if rule.is_none() {
            let mut above: Vec<&(usize, bool, Box4)> = obstacles
                .iter()
                .filter(|(_, tb, bb)| *tb && bb[3] <= cb[1] + 0.5 * lhc && xov(&cb, bb) > 0.0)
                .collect();
            above.sort_by(|a, b| (cb[1] - a.2[3]).partial_cmp(&(cb[1] - b.2[3])).unwrap());
            let mut ext = None;
            if let Some(&&(bi, _, bb)) = above.first() {
                let blk = &ps_of(root)?.kids[cur[bi]];
                let blines: Vec<&El> = text_lines(blk).collect();
                let mut ok = type_of(blk).is_some_and(|t| p.extend_types.iter().any(|e| e == t))
                    && !blines.is_empty()
                    && xov(&cb, &bb) >= p.ext_xov * (cb[2] - cb[0]).min(bb[2] - bb[0])
                    && (cb[1] - bb[3]) < p.ext_gap * lhc;
                if ok {
                    let r = lhc / lh(blines.iter().map(|l| xyxy(l)[3] - xyxy(l)[1]).collect());
                    ok = p.ext_hratio.0 <= r
                        && r <= p.ext_hratio.1
                        && !titleish(lns[c[0]].el.as_ref().unwrap(), bb[2] - bb[0], p);
                }
                if ok {
                    let band = [cb[0].max(bb[0]), bb[3], cb[2].min(bb[2]), cb[1]];
                    if band[3] > band[1] {
                        ok = !obstacles.iter().any(|(oi, _, ob)| {
                            *oi != bi
                                && xov(&band, ob) > 0.0
                                && band[3].min(ob[3]) > band[1].max(ob[1])
                        });
                    }
                }
                if ok {
                    ext = Some(bi);
                }
            }
            if let Some(bi) = ext {
                let tid = tag(root, "t1_extend");
                let blk = &mut ps_of(root)?.kids[cur[bi]];
                for &k in c {
                    let mut l = lns[k].el.take().unwrap();
                    let refs = format!("{} {tid}", l.get("TAGREFS").unwrap_or(""));
                    l.set("TAGREFS", refs.trim());
                    blk.kids.push(l);
                }
                refit(blk);
                bump(&mut st, "extended", 1);
                bump(&mut st, "extended_lines", c.len() as u64);
                continue;
            }
            let top = cb[1] < p.band_frac * h;
            let short = c.len() <= 2;
            let band = cb[1] < p.num_band_frac * h || cb[3] > (1.0 - p.num_band_frac) * h;
            let (l, r) = if short
                && band
                && c.iter()
                    .all(|&k| NUMRX.is_match(&line_text(lns[k].el.as_ref().unwrap())))
            {
                ("number", "t1_number")
            } else if short && top {
                ("header", "t1_header")
            } else {
                ("text", "t1_new")
            };
            label = l.into();
            rule = Some(r.into());
        }
        let rule = rule.unwrap();
        let tid = tag(root, &rule);
        let mut nb = El::new("TextBlock");
        nb.set("ID", format!("block_syn{nsyn}"));
        nsyn += 1;
        nb.set("TYPE", label.clone());
        nb.set("TAGREFS", tid);
        let mut sh = El::new("Shape");
        let mut pg = El::new("Polygon");
        let i = |v: f64| v as i64; // Python int(): truncation
        pg.set(
            "POINTS",
            format!(
                "{},{} {},{} {},{} {},{}",
                i(cb[0]),
                i(cb[1]),
                i(cb[2]),
                i(cb[1]),
                i(cb[2]),
                i(cb[3]),
                i(cb[0]),
                i(cb[3])
            ),
        );
        sh.kids.push(pg);
        nb.kids.push(sh);
        let pos = cur[lns[c[0]].origin];
        for &k in c {
            nb.kids.push(lns[k].el.take().unwrap());
        }
        refit(&mut nb);
        ps_of(root)?.kids.insert(pos, nb);
        cur.iter_mut().filter(|x| **x >= pos).for_each(|x| *x += 1);
        if rule.starts_with("t1") {
            bump(&mut st, &format!("synthetic_{label}"), 1);
        } else {
            bump(&mut st, "tier2_blocks", 1);
        }
        bump(&mut st, "synthetic_lines", c.len() as u64);
    }
    // the catch-all blocks the fix emptied go
    let ps = ps_of(root)?;
    let mut gone: Vec<usize> = orph.iter().map(|&oi| cur[oi]).collect();
    gone.sort_unstable_by(|a, b| b.cmp(a));
    for g in gone {
        ps.kids.remove(g);
    }
    Ok(st)
}
