//! Port of `table_comillas.py`: ditto tags on table cells. A cell String that is `id.`/`idem`/`ídem`, a leading dash followed by text, or a
//! quotation mark gets `TAGREFS="COMILLAS_c<100*conf>"` (conf 1.0, or `edge_quote_conf` for a quotation mark off the middle of a quote-only
//! cell), as does its cell block; the tags are declared once in `<Tags>`. CONTENT is unchanged.
use super::assemble::{Probability, TablesParams};
use crate::TransformError;
use crate::alto_merge::{El, parse, round_even, ser};
use crate::read_lines::strip;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

// Python's `$` also matches before a final newline; `\n?\z` is the same.
static DASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[—–-]+\n?\z").unwrap());
static QUOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^[“”"„〃'`´,]+\n?\z"#).unwrap());
static IDEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(id\.?|idem\.?|ídem\.?)\n?\z").unwrap());
static DASH_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[—–]\w").unwrap());
static LEADERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.·…_]{2,}[.·…_\s]*\n?\z").unwrap());

fn strings<'a>(e: &'a El, out: &mut Vec<&'a El>) {
    for k in &e.kids {
        if k.name == "String" {
            out.push(k);
        }
        strings(k, out);
    }
}

fn str_paths(e: &El, path: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    for (i, k) in e.kids.iter().enumerate() {
        path.push(i);
        if k.name == "String" {
            out.push(path.clone());
        }
        str_paths(k, path, out);
        path.pop();
    }
}

fn num(e: &El, k: &str) -> Result<f64, TransformError> {
    e.get(k)
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| TransformError::Input(format!("{} lacks a number {k}", e.name)))
}

fn blocks_mut<'a>(e: &'a mut El, out: &mut Vec<&'a mut El>) {
    for k in e.kids.iter_mut() {
        if k.name == "TextBlock" && k.get("TYPE") == Some("table_cell") {
            out.push(k);
        } else {
            blocks_mut(k, out);
        }
    }
}

fn tagid(c: f64) -> String {
    format!("COMILLAS_c{}", round_even(100.0 * c) as i64)
}

fn join(old: Option<&str>, add: &str) -> String {
    strip(&format!("{} {add}", old.unwrap_or(""))).to_string()
}

/// The pass on a parsed page; true when it tagged anything. Counts are `table_comillas.py`'s `st` (a key exists once it was incremented).
pub(crate) fn comillas_tree(
    root: &mut El,
    quote_middle: Probability,
    edge_conf: Probability,
    st: &mut BTreeMap<String, i64>,
) -> Result<bool, TransformError> {
    let (qm, ec) = (quote_middle.into_inner(), edge_conf.into_inner());
    let mut tagged: Vec<(String, f64)> = vec![];
    let mut cells: Vec<&mut El> = vec![];
    blocks_mut(root, &mut cells);
    for b in cells {
        let mut paths = vec![];
        str_paths(b, &mut vec![], &mut paths);
        let t: Vec<String> = {
            let mut ss = vec![];
            strings(b, &mut ss);
            ss.iter()
                .map(|s| s.get("CONTENT").unwrap_or("").to_string())
                .collect()
        };
        if t.is_empty() {
            continue;
        }
        let mut mid = false;
        if t.iter().all(|w| QUOTE.is_match(w)) {
            let mut ss = vec![];
            strings(b, &mut ss);
            let mut sum = 0.0;
            for s in &ss {
                sum += num(s, "HPOS")? + num(s, "WIDTH")? / 2.0;
            }
            let cx = sum / ss.len() as f64;
            let w = num(b, "WIDTH")?.max(1.0);
            mid = ((cx - num(b, "HPOS")?) / w - 0.5).abs() <= qm / 2.0;
            *st.entry(
                if mid {
                    "quote_cells_middle"
                } else {
                    "quote_cells_edge"
                }
                .into(),
            )
            .or_insert(0) += 1;
        }
        let mut confs: Vec<f64> = vec![];
        for (n, (path, w)) in paths.iter().zip(&t).enumerate() {
            let c = if n == 0 && DASH.is_match(w) && t.len() > 1 {
                *st.entry("leading_dash".into()).or_insert(0) += 1;
                Some(1.0)
            } else if n == 0 && DASH_WORD.is_match(w) {
                *st.entry("leading_dash_attached".into()).or_insert(0) += 1;
                Some(1.0)
            } else if IDEM.is_match(w) || IDEM.is_match(&LEADERS.replace(w, ".")) {
                Some(1.0)
            } else if QUOTE.is_match(w) {
                Some(if mid { 1.0 } else { ec })
            } else {
                None
            };
            let Some(c) = c else { continue };
            let tid = tagid(c);
            let mut s = &mut *b;
            for &i in path {
                s = &mut s.kids[i];
            }
            let v = join(s.get("TAGREFS"), &tid);
            s.set("TAGREFS", v);
            if !confs.contains(&c) {
                confs.push(c);
            }
            match tagged.iter_mut().find(|(i, _)| *i == tid) {
                Some(e) => e.1 = c,
                None => tagged.push((tid, c)),
            }
            *st.entry(
                if c == 1.0 {
                    "strings_conf_1"
                } else {
                    "strings_conf_edge"
                }
                .into(),
            )
            .or_insert(0) += 1;
        }
        if !confs.is_empty() {
            confs.sort_by(|a, b| b.total_cmp(a));
            let add = confs
                .iter()
                .map(|c| tagid(*c))
                .collect::<Vec<_>>()
                .join(" ");
            let v = join(b.get("TAGREFS"), &add);
            b.set("TAGREFS", v);
            *st.entry("cells_tagged".into()).or_insert(0) += 1;
            let plain = |w: &String| IDEM.is_match(w) || QUOTE.is_match(w);
            let partial = !t.iter().all(plain) && !(DASH.is_match(&t[0]) && t.len() > 1);
            *st.entry("partial_cells".into()).or_insert(0) += i64::from(partial);
        }
    }
    if tagged.is_empty() {
        return Ok(false);
    }
    let at = match root.kids.iter().position(|k| k.name == "Tags") {
        Some(i) => i,
        None => {
            let lay = root
                .kids
                .iter()
                .position(|k| k.name == "Layout")
                .ok_or_else(|| TransformError::Input("ALTO has neither Tags nor Layout".into()))?;
            root.kids.insert(lay, El::new("Tags"));
            lay
        }
    };
    let tags = &mut root.kids[at];
    let have: Vec<String> = tags
        .kids
        .iter()
        .filter_map(|e| e.get("ID").map(String::from))
        .collect();
    tagged.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (tid, c) in tagged {
        if !have.contains(&tid) {
            let mut e = El::new("OtherTag");
            e.set("ID", tid);
            e.set("TYPE", "ditto");
            e.set("LABEL", "$COMILLAS");
            e.set("DESCRIPTION", format!("confidence={c:.2}"));
            tags.kids.push(e);
        }
    }
    *st.entry("pages_tagged".into()).or_insert(0) += 1;
    Ok(true)
}

/// `table_comillas.py` on one page: the ALTO (re-serialised only when something was tagged) and `comillas_stats.json`.
pub fn comillas(alto: &str, p: &TablesParams) -> Result<(String, Value), TransformError> {
    let mut root = parse(alto)?;
    let mut st = BTreeMap::new();
    let tagged = comillas_tree(&mut root, p.quote_middle_frac, p.edge_quote_conf, &mut st)?;
    let out = if tagged {
        to_xml(&root)
    } else {
        alto.to_string()
    };
    Ok((out, stats(st, p)))
}

pub(crate) fn stats(st: BTreeMap<String, i64>, p: &TablesParams) -> Value {
    let mut m = Map::new();
    for (k, v) in st {
        m.insert(k, json!(v));
    }
    m.insert(
        "quote_middle_frac".into(),
        json!(p.quote_middle_frac.into_inner()),
    );
    m.insert(
        "edge_quote_conf".into(),
        json!(p.edge_quote_conf.into_inner()),
    );
    Value::Object(m)
}

pub(crate) fn to_xml(root: &El) -> String {
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
    ser(root, &mut out);
    out
}
