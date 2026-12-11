//! Port of `alto_layout.merge` (printAIc BNE runner): PP-DocLayout regions merged into a PERO ALTO.
//! The tree mirrors lxml (text/tail per element) so the output serialises like the Python oracle.
use crate::TransformError;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

#[derive(Debug, Clone, Deserialize)]
pub struct LayoutRegion {
    pub label: String,
    pub score: f32,
    pub bbox: [f32; 4],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Illustration {
    pub id: String,
    pub label: String,
    pub score: f32,
    pub bbox: [i32; 4],
}

/// Python's `stats` Counter plus the two lists it carries. Not ported: `lines_moved_vs_pero`
/// (difflib matching blocks; shortcut: nothing downstream reads it, `doc_order_eq_pero` is kept).
#[derive(Debug, Default, Clone)]
pub struct MergeStats {
    pub counts: BTreeMap<String, u32>,
    pub pero_order: Vec<String>,
    pub illustrations: Vec<Illustration>,
}

const STAMP_TXT: &str = "biblioteca nacional de espana";

#[derive(Clone)]
pub(crate) struct El {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) text: String,
    pub(crate) tail: String,
    pub(crate) kids: Vec<El>,
    /// lxml writes `<a></a>` for a text set to the empty string (not `<a/>`).
    pub(crate) open: bool,
}

impl El {
    pub(crate) fn new(name: &str) -> Self {
        El {
            name: name.into(),
            attrs: vec![],
            text: String::new(),
            tail: String::new(),
            kids: vec![],
            open: false,
        }
    }
    pub(crate) fn get(&self, k: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.as_str())
    }
    pub(crate) fn set(&mut self, k: &str, v: impl Into<String>) {
        let v = v.into();
        match self.attrs.iter_mut().find(|(a, _)| a == k) {
            Some(a) => a.1 = v,
            None => self.attrs.push((k.into(), v)),
        }
    }
    fn int(&self, k: &str) -> Result<i64, TransformError> {
        self.get(k)
            .and_then(|v| v.trim().parse().ok())
            .ok_or_else(|| TransformError::Input(format!("{} lacks integer {k}", self.name)))
    }
}

fn xml_err(e: impl std::fmt::Display) -> TransformError {
    TransformError::Xml(e.to_string())
}

pub(crate) fn parse(s: &str) -> Result<El, TransformError> {
    use quick_xml::events::{BytesStart, Event};
    fn open(e: &BytesStart) -> Result<El, TransformError> {
        let mut el = El::new(e.name().0);
        for a in e.attributes() {
            let a = a.map_err(xml_err)?;
            el.attrs.push((
                a.key.0.to_string(),
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map_err(xml_err)?
                    .into_owned(),
            ));
        }
        Ok(el)
    }
    fn text(stack: &mut [El], t: &str) {
        if let Some(top) = stack.last_mut() {
            match top.kids.last_mut() {
                Some(k) => k.tail.push_str(t),
                None => top.text.push_str(t),
            }
        }
    }
    fn close(stack: &mut [El], root: &mut Option<El>, el: El) {
        match stack.last_mut() {
            Some(p) => p.kids.push(el),
            None => *root = Some(el),
        }
    }
    let mut rd = quick_xml::Reader::from_str(s);
    let (mut stack, mut root): (Vec<El>, Option<El>) = (vec![], None);
    loop {
        match rd.read_event().map_err(xml_err)? {
            Event::Start(e) => stack.push(open(&e)?),
            Event::Empty(e) => close(&mut stack, &mut root, open(&e)?),
            Event::End(_) => {
                let el = stack.pop().ok_or_else(|| xml_err("unbalanced end tag"))?;
                close(&mut stack, &mut root, el);
            }
            Event::Text(t) => text(&mut stack, &t.xml10_content()),
            Event::CData(t) => text(&mut stack, &t.xml10_content()),
            Event::GeneralRef(r) => {
                let name: &str = r.as_ref();
                let ch = match r.resolve_char_ref().map_err(xml_err)? {
                    Some(c) => c,
                    None => match name {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        n => return Err(xml_err(format!("unknown entity &{n};"))),
                    },
                };
                text(&mut stack, &ch.to_string());
            }
            Event::Eof => break,
            _ => {}
        }
    }
    root.ok_or_else(|| xml_err("no root element"))
}

fn esc(s: &str, attr: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            '"' if attr => out.push_str("&quot;"),
            '\n' if attr => out.push_str("&#10;"),
            '\t' if attr => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
}

pub(crate) fn ser(e: &El, out: &mut String) {
    out.push('<');
    out.push_str(&e.name);
    // lxml writes namespace declarations before ordinary attributes
    let (ns, plain): (Vec<_>, Vec<_>) = e
        .attrs
        .iter()
        .partition(|(k, _)| k == "xmlns" || k.starts_with("xmlns:"));
    for (k, v) in ns.into_iter().chain(plain) {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        esc(v, true, out);
        out.push('"');
    }
    if e.text.is_empty() && e.kids.is_empty() && !e.open {
        out.push_str("/>");
        return;
    }
    out.push('>');
    esc(&e.text, false, out);
    for k in &e.kids {
        ser(k, out);
        esc(&k.tail, false, out);
    }
    out.push_str("</");
    out.push_str(&e.name);
    out.push('>');
}

pub(crate) fn find_mut<'a>(e: &'a mut El, name: &str) -> Option<&'a mut El> {
    for k in e.kids.iter_mut() {
        if k.name == name {
            return Some(k);
        }
        if let Some(r) = find_mut(k, name) {
            return Some(r);
        }
    }
    None
}

fn collect<'a>(e: &'a El, name: &str, out: &mut Vec<&'a El>) {
    for k in &e.kids {
        if k.name == name {
            out.push(k);
        }
        collect(k, name, out);
    }
}

/// Python `round()` on a float: half to even.
pub(crate) fn round_even(v: f64) -> f64 {
    let r = v.round();
    if (v - v.trunc()).abs() == 0.5 && r % 2.0 != 0.0 {
        r - v.signum()
    } else {
        r
    }
}

fn clamp(v: f32, hi: u32) -> i32 {
    round_even(f64::from(v)).clamp(0.0, f64::from(hi)) as i32
}

fn fold(s: &str) -> String {
    let t: String = s
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect();
    let t: String = t
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// rapidfuzz `fuzz.ratio(a, STAMP_TXT) >= 80`, i.e. 2*LCS/(la+lb) >= 0.8 in integers.
fn stamp_like(a: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), STAMP_TXT.chars().collect());
    let mut row = vec![0usize; b.len() + 1];
    for x in &a {
        let mut diag = 0;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = if x == y {
                diag + 1
            } else {
                row[j + 1].max(row[j])
            };
            diag = up;
        }
    }
    5 * row[b.len()] >= 2 * (a.len() + b.len())
}

/// Area of `poly` clipped to the axis-aligned box (Sutherland-Hodgman).
/// shortcut: a self-intersecting polygon is not repaired as shapely's buffer(0) does; upgrade if parity shows it.
fn clipped_area(poly: &[(f64, f64)], b: [f64; 4]) -> f64 {
    let mut pts = poly.to_vec();
    for edge in 0..4 {
        let inside = |p: (f64, f64)| match edge {
            0 => p.0 >= b[0],
            1 => p.0 <= b[2],
            2 => p.1 >= b[1],
            _ => p.1 <= b[3],
        };
        let cross = |p: (f64, f64), q: (f64, f64)| match edge {
            0 | 1 => {
                let x = if edge == 0 { b[0] } else { b[2] };
                (x, p.1 + (q.1 - p.1) * (x - p.0) / (q.0 - p.0))
            }
            _ => {
                let y = if edge == 2 { b[1] } else { b[3] };
                (p.0 + (q.0 - p.0) * (y - p.1) / (q.1 - p.1), y)
            }
        };
        let mut next = vec![];
        for i in 0..pts.len() {
            let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
            match (inside(p), inside(q)) {
                (true, true) => next.push(q),
                (true, false) => next.push(cross(p, q)),
                (false, true) => {
                    next.push(cross(p, q));
                    next.push(q);
                }
                _ => {}
            }
        }
        pts = next;
        if pts.is_empty() {
            return 0.0;
        }
    }
    let s: f64 = (0..pts.len())
        .map(|i| pts[i].0 * pts[(i + 1) % pts.len()].1 - pts[(i + 1) % pts.len()].0 * pts[i].1)
        .sum();
    s.abs() / 2.0
}

fn line_polygon(tl: &El) -> Result<Vec<(f64, f64)>, TransformError> {
    let parsed = tl
        .kids
        .iter()
        .find(|k| k.name == "Shape")
        .and_then(|s| s.kids.iter().find(|k| k.name == "Polygon"))
        .and_then(|p| p.get("POINTS"))
        .and_then(|p| {
            p.split_whitespace()
                .map(|pt| {
                    let (x, y) = pt.split_once(',')?;
                    Some((x.parse().ok()?, y.parse().ok()?))
                })
                .collect::<Option<Vec<(f64, f64)>>>()
        });
    match parsed {
        Some(p) if p.len() >= 3 => Ok(p),
        _ => {
            let (x, y, w, h) = (
                tl.int("HPOS")? as f64,
                tl.int("VPOS")? as f64,
                tl.int("WIDTH")? as f64,
                tl.int("HEIGHT")? as f64,
            );
            Ok(vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)])
        }
    }
}

struct Reg {
    label: String,
    src_label: String,
    score: f32,
    bx: [i32; 4],
    alto_id: Option<String>,
}

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
enum Key {
    Stamp(usize),
    Region(usize),
    Pero(usize),
}

fn poly_attrs(el: &mut El, b: [i32; 4], p: [i32; 4]) {
    for (a, v) in
        ["HPOS", "VPOS", "WIDTH", "HEIGHT"]
            .into_iter()
            .zip([b[0], b[1], b[2] - b[0], b[3] - b[1]])
    {
        el.set(a, v.to_string());
    }
    let mut sh = El::new("Shape");
    let mut pg = El::new("Polygon");
    pg.set(
        "POINTS",
        format!(
            "{},{} {},{} {},{} {},{}",
            p[0], p[1], p[2], p[1], p[2], p[3], p[0], p[3]
        ),
    );
    sh.kids.push(pg);
    el.kids.push(sh);
}

pub fn alto_merge(
    pero_alto: &str,
    regions: &[LayoutRegion],
    w: u32,
    h: u32,
    pero_order: &[String],
    raw: &BTreeMap<String, String>,
) -> Result<(String, MergeStats), TransformError> {
    let mut root = parse(pero_alto)?;
    let mut regs = vec![];
    for r in regions {
        let [x0, y0, x1, y1] = r.bbox;
        let (x0, x1, y0, y1) = (
            clamp(x0, w - 1),
            clamp(x1, w - 1),
            clamp(y0, h - 1),
            clamp(y1, h - 1),
        );
        if x1 > x0 && y1 > y0 {
            let label = if r.label == "seal" {
                "stamp".to_string()
            } else {
                r.label.clone()
            };
            regs.push(Reg {
                label,
                src_label: r.label.clone(),
                score: r.score,
                bx: [x0, y0, x1, y1],
                alto_id: None,
            });
        }
    }
    let pero_ids: Vec<&String> = pero_order
        .iter()
        .filter(|i| raw.get(*i).is_some_and(|t| !t.trim().is_empty()))
        .collect();
    fn illu(l: &str) -> bool {
        matches!(l, "image" | "chart")
    }
    let mut stats = MergeStats::default();
    let mut labels = BTreeSet::new();
    let ps = find_mut(&mut root, "PrintSpace")
        .ok_or_else(|| TransformError::Input("no PrintSpace".into()))?;

    // take the TextBlocks out of PrintSpace (the tail travels with the element, as in lxml)
    let mut blocks = vec![];
    let mut others = vec![];
    for k in std::mem::take(&mut ps.kids) {
        if k.name == "TextBlock" {
            blocks.push(k)
        } else {
            others.push(k)
        }
    }
    ps.kids = others;
    let mut lines: Vec<(El, usize)> = vec![];
    for (bi, b) in blocks.iter_mut().enumerate() {
        for k in std::mem::take(&mut b.kids) {
            if k.name == "TextLine" {
                lines.push((k, bi));
            }
        }
    }
    if pero_ids.len() == lines.len() {
        for ((tl, _), id) in lines.iter_mut().zip(&pero_ids) {
            tl.set("ID", id.as_str());
        }
    }
    let pero_before: Vec<String> = lines
        .iter()
        .map(|(tl, _)| tl.get("ID").unwrap_or("").to_string())
        .collect();
    let cand: Vec<usize> = (0..regs.len()).filter(|i| !illu(&regs[*i].label)).collect();
    let mut assign: HashMap<usize, Key> = HashMap::new();
    for (o, (tl, _)) in lines.iter().enumerate() {
        let mut strs = vec![];
        collect(tl, "String", &mut strs);
        let txt = strs
            .iter()
            .map(|s| s.get("CONTENT").unwrap_or(""))
            .collect::<Vec<_>>()
            .join(" ");
        if stamp_like(&fold(&txt)) {
            assign.insert(o, Key::Stamp(o));
            continue;
        }
        let poly = line_polygon(tl)?;
        let (mut best, mut bi) = (0.0, None);
        for &i in &cand {
            let b = regs[i].bx.map(f64::from);
            let a = clipped_area(&poly, b);
            if a > best {
                (best, bi) = (a, Some(i));
            }
        }
        if let Some(i) = bi {
            assign.insert(o, Key::Region(i));
        }
    }
    // groups in first-seen order
    let mut groups: Vec<(Key, Vec<usize>)> = vec![];
    let mut at: HashMap<Key, usize> = HashMap::new();
    for (o, (_, bi)) in lines.iter().enumerate() {
        let k = assign.get(&o).copied().unwrap_or(Key::Pero(*bi));
        let g = *at.entry(k).or_insert_with(|| {
            groups.push((k, vec![]));
            groups.len() - 1
        });
        groups[g].1.push(o);
    }
    let mut slots: Vec<Option<El>> = lines.into_iter().map(|(tl, _)| Some(tl)).collect();
    let mut newblocks: Vec<(usize, El)> = vec![];
    let mut nb = 0;
    for (k, members) in &groups {
        let first = members[0];
        let mut tl_of = |m: &usize| slots[*m].take().expect("line used once");
        if let Key::Pero(bi) = k {
            let mut b = std::mem::replace(&mut blocks[*bi], El::new(""));
            b.kids = members.iter().map(&mut tl_of).collect();
            newblocks.push((first, b));
            continue;
        }
        let mut tb = El::new("TextBlock");
        tb.set("ID", format!("block_dl{nb}"));
        nb += 1;
        let rb = match k {
            Key::Region(i) => {
                tb.set("TYPE", regs[*i].label.clone());
                tb.set("TAGREFS", format!("LT_{} DLS_{i}", regs[*i].label));
                Some(regs[*i].bx)
            }
            _ => {
                tb.set("TYPE", "stamp");
                tb.set("TAGREFS", "LT_stamp");
                None
            }
        };
        let kids: Vec<El> = members.iter().map(&mut tl_of).collect();
        let mut bx = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        for tl in &kids {
            let (x, y) = (tl.int("HPOS")? as i32, tl.int("VPOS")? as i32);
            bx = [
                bx[0].min(x),
                bx[1].min(y),
                bx[2].max(x + tl.int("WIDTH")? as i32),
                bx[3].max(y + tl.int("HEIGHT")? as i32),
            ];
        }
        if let Some(r) = rb {
            bx = [
                bx[0].min(r[0]),
                bx[1].min(r[1]),
                bx[2].max(r[2]),
                bx[3].max(r[3]),
            ];
        }
        poly_attrs(&mut tb, bx, rb.unwrap_or(bx));
        tb.kids.extend(kids);
        newblocks.push((first, tb));
    }
    newblocks.sort_by_key(|(f, _)| *f);
    ps.kids.extend(newblocks.into_iter().map(|(_, b)| b));

    let used: BTreeSet<usize> = groups
        .iter()
        .filter_map(|(k, _)| {
            if let Key::Region(i) = k {
                Some(*i)
            } else {
                None
            }
        })
        .collect();
    let stamp_lines = groups
        .iter()
        .filter(|(k, _)| matches!(k, Key::Stamp(_)))
        .count() as u32;
    if stamp_lines > 0 {
        labels.insert("stamp".to_string());
    }
    labels.extend(used.iter().map(|i| regs[*i].label.clone()));
    #[allow(clippy::needless_range_loop)] // regs[i] is mutated while illu()/used read it
    for i in 0..regs.len() {
        let [x0, y0, x1, y1] = regs[i].bx;
        let r10 = |v: i32| 10 * round_even(f64::from(v) / 10.0) as i32;
        let rid = format!(
            "DL_{i:03}_{}_{}_{}_{}_{}",
            regs[i].src_label,
            r10(x0),
            r10(y0),
            r10(x1),
            r10(y1)
        );
        let mut el;
        if illu(&regs[i].label) {
            el = El::new("Illustration");
            el.set("TYPE", regs[i].label.clone());
            *stats
                .counts
                .entry(format!("illustration:{}", regs[i].label))
                .or_default() += 1;
        } else if !used.contains(&i) {
            el = El::new("TextBlock");
            el.set("TYPE", regs[i].label.clone());
            *stats
                .counts
                .entry(format!("empty_block:{}", regs[i].label))
                .or_default() += 1;
        } else {
            *stats
                .counts
                .entry(format!("block:{}", regs[i].label))
                .or_default() += 1;
            continue;
        }
        el.set("ID", rid.clone());
        el.set("TAGREFS", format!("LT_{} DLS_{i}", regs[i].label));
        labels.insert(regs[i].label.clone());
        poly_attrs(&mut el, regs[i].bx, regs[i].bx);
        ps.kids.push(el);
        regs[i].alto_id = Some(rid);
    }
    let in_typed: usize = groups
        .iter()
        .filter(|(k, _)| !matches!(k, Key::Pero(_)))
        .map(|(_, v)| v.len())
        .sum();
    let untyped: usize = groups
        .iter()
        .filter(|(k, _)| matches!(k, Key::Pero(_)))
        .map(|(_, v)| v.len())
        .sum();
    let c = &mut stats.counts;
    c.insert("stamp_lines".into(), stamp_lines);
    c.insert("lines_in_typed_blocks".into(), in_typed as u32);
    c.insert("lines_untyped".into(), untyped as u32);
    c.insert("split_pieces".into(), 0);
    c.insert("lines_total".into(), (in_typed + untyped) as u32);

    let mut tags = El::new("Tags");
    for lab in &labels {
        let mut t = El::new("LayoutTag");
        t.set("ID", format!("LT_{lab}"));
        t.set("TYPE", "pp_doclayout_plus_l");
        t.set("LABEL", lab.clone());
        tags.kids.push(t);
    }
    for (i, r) in regs.iter().enumerate() {
        let mut t = El::new("OtherTag");
        t.set("ID", format!("DLS_{i}"));
        t.set("TYPE", "pp_doclayout_score");
        t.set("LABEL", "score");
        t.set("DESCRIPTION", format!("{:.4}", f64::from(r.score)));
        tags.kids.push(t);
    }
    let li = root
        .kids
        .iter()
        .position(|k| k.name == "Layout")
        .ok_or_else(|| TransformError::Input("no Layout".into()))?;
    root.kids.insert(li, tags);

    let mut doc = vec![];
    collect(&root, "TextLine", &mut doc);
    let doc_ids: Vec<String> = doc
        .iter()
        .map(|t| t.get("ID").unwrap_or("").to_string())
        .collect();
    stats.counts.insert(
        "doc_order_eq_pero".into(),
        u32::from(doc_ids == pero_before),
    );
    stats.pero_order = pero_before;
    stats.illustrations = regs
        .iter()
        .filter(|r| r.alto_id.is_some() && illu(&r.label))
        .map(|r| Illustration {
            id: r.alto_id.clone().unwrap_or_default(),
            label: r.src_label.clone(),
            score: r.score,
            bbox: r.bx,
        })
        .collect();
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
    ser(&root, &mut out);
    Ok((out, stats))
}
