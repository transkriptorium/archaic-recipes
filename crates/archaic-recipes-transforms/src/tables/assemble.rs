//! The assembly half of `table_pass.py` (`TABLE_TEXT=line`, the matrix grid) and the `table_checks.py` count, on top of the grid stage
//! (`prep`) and the fit (`dewarp::build`): every accepted table block becomes `table_cell` TextBlocks holding the Strings the line read
//! produced, moved (not copied) into the cell that holds them; then `table_comillas.py` tags the dittos.
//! shortcut: the per-cell Qwen read (`TABLE_TEXT=cell`), `TABLE_PER_LINE`, the TATR grid (`TABLE_GRID` other than matrix), the book
//! templates and `TG_*` are not ported (the recipe never sets them); `from_json` rejects their keys. The sidecars the Python wrote beside the
//! ALTO (`table_line_map.jsonl`, `table_cells.jsonl`, the `abbr_expansions.jsonl` remap) are not produced: nothing in the recipe reads them.
//! A String claimed by two tables (overlapping frames around a line of a third block) is an error; lxml would move it twice.
use super::comillas::{comillas, to_xml};
use super::cv::{self, Img};
use super::dewarp;
use super::fit::{Cell, FitInfo};
use super::geom::{DwMode, Line, TmParams};
use super::prep::{self, Alto, TableBlock};
use super::reject_book_template;
use crate::alto_merge::{El, parse, round_even};
use crate::chat::ChatClient;
use crate::pil;
use crate::read_lines::{py_isalnum, strip};
use crate::{PageImage, TransformError};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// A value in `0..=1`.
#[nutype::nutype(
    validate(finite, greater_or_equal = 0.0, less_or_equal = 1.0),
    derive(Debug, Clone, Copy, PartialEq, TryFrom)
)]
pub struct Probability(f64);

fn prob(v: f64) -> Probability {
    Probability::try_new(v).expect("constant in 0..=1")
}

#[derive(Debug, Clone)]
pub struct TablesParams {
    /// `TABLE_QWEN_PRIOR`: ask Qwen for the column count before the fit.
    pub qwen_prior: bool,
    /// `TABLE_TIGHT`: shrink the word boxes to their ink.
    pub tight: bool,
    /// `T_MIN_LINES`: the fewest lines a table block needs.
    pub t_min_lines: usize,
    /// `CELL_FAIL_MAX`: only the per-cell read uses it; validated and kept for the record.
    pub cell_fail_max: Probability,
    /// `table_matrix.P`, with the `TM_*` overrides applied.
    pub matrix: TmParams,
    pub quote_middle_frac: Probability,
    pub edge_quote_conf: Probability,
}

impl Default for TablesParams {
    fn default() -> Self {
        TablesParams {
            qwen_prior: true,
            tight: true,
            t_min_lines: 20,
            cell_fail_max: prob(0.02),
            matrix: TmParams::default(),
            quote_middle_frac: prob(0.5),
            edge_quote_conf: prob(0.5),
        }
    }
}

fn as_flag(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) if n.as_f64() == Some(0.0) => Ok(false),
        Value::Number(n) if n.as_f64() == Some(1.0) => Ok(true),
        Value::String(s) if s == "0" => Ok(false),
        Value::String(s) if s == "1" => Ok(true),
        _ => Err("expected a boolean".into()),
    }
}

fn as_f(v: &Value) -> Result<f64, String> {
    v.as_f64().ok_or_else(|| "expected a number".to_string())
}

macro_rules! tm_set {
    ($p:ident, $name:expr, $v:expr; f64 [$($f:ident)*]; usize [$($u:ident)*]) => {
        match $name {
            $(stringify!($f) => $p.$f = as_f($v)?,)*
            $(stringify!($u) => $p.$u = $v.as_u64().ok_or("expected a non-negative integer")? as usize,)*
            _ => return Ok(false),
        }
    };
}

/// One `TM_<NAME>` override; false when the name is not a `table_matrix.P` key this port knows.
fn set_tm(p: &mut TmParams, name: &str, v: &Value) -> Result<bool, String> {
    match name {
        "entry_numbers" | "wbox_ink" => {
            if as_flag(v)? {
                return Err(format!("tm_{name} is not ported"));
            }
        }
        "dw_mode" => {
            p.dw_mode = match v.as_str() {
                Some("chain") => DwMode::Chain,
                Some("drift") => DwMode::Drift,
                _ => {
                    return Err(
                        "tm_dw_mode: only chain and drift are ported (no polynomial dewarp)".into(),
                    );
                }
            }
        }
        _ => tm_set!(p, name, v;
            f64 [max_skew skew_step slant_span row_tol row_pitch_frac bin_block_frac bin_c vrule_min_lh vrule_frac hrule_frac lat_h lat_v
                lat_merge lat_cv edge_frac edge_lh vrule_min min_gap_frac drift_strip_lh drift_win_rows drift_max_pitch drift_lambda
                chain_max_pitch hrule_min vrule_weak hdr_max_frac hdr_num_max hdr_strong cover_tol strong_gap_frac weak_gap_frac
                row_shrink key_fill key_cofill key_sparse group_gap_frac dup_frac row_tail_frac empty_gap pitch_max_lh seam_bin_c
                col_row_dev seam_dev seam_step_cost key_num_frac cont_indent_frac word_gap_frac span_min_frac double_frac hdr_gap_lh
                qwen_drop_max num_gap_frac num_gap_share snap_lh numcol_fill panel_rule panel_align panel_head_frac panel_alpha
                panel_sim slant_split gutter_max_lh curve_min dw_step_frac dw_gain drift_min_lh drift_sharp];
            usize [slant_min_lines dw_bl_pts lat_min_h lat_min_v chain_tilt_min chain_nsub close_px content_min_rows seam_step
                seam_maxstep]),
    }
    Ok(true)
}

impl TablesParams {
    /// Keys: `qwen_prior` (TABLE_QWEN_PRIOR), `tight` (TABLE_TIGHT), `t_min_lines`, `cell_fail_max`, `quote_middle_frac`,
    /// `edge_quote_conf`, `tm_<name>` (the `TM_<NAME>` overrides of `table_matrix.P`), and `table_text`=line, `table_grid`=matrix,
    /// `table_per_line`=false, which only restate what is ported. Any other key, every book-template key and every `TM_*` that selects
    /// an unported path is an error.
    pub fn from_json(j: &Value) -> Result<Self, String> {
        let mut p = Self::default();
        let Some(m) = j.as_object() else {
            return if j.is_null() {
                Ok(p)
            } else {
                Err("tables params must be an object".into())
            };
        };
        reject_book_template(m.keys().map(String::as_str)).map_err(|e| e.to_string())?;
        for (k, v) in m {
            let key = k.to_ascii_lowercase();
            let bad = |e: String| format!("tables param `{k}`: {e}");
            match key.as_str() {
                "qwen_prior" | "table_qwen_prior" => p.qwen_prior = as_flag(v).map_err(bad)?,
                "tight" | "table_tight" => p.tight = as_flag(v).map_err(bad)?,
                "t_min_lines" => {
                    p.t_min_lines = v
                        .as_u64()
                        .ok_or_else(|| bad("expected an integer".into()))?
                        as usize
                }
                "cell_fail_max" | "quote_middle_frac" | "edge_quote_conf" => {
                    let q = Probability::try_new(as_f(v).map_err(bad)?)
                        .map_err(|e| format!("tables param `{k}`: {e}"))?;
                    match key.as_str() {
                        "cell_fail_max" => p.cell_fail_max = q,
                        "quote_middle_frac" => p.quote_middle_frac = q,
                        _ => p.edge_quote_conf = q,
                    }
                }
                "table_text" if v == "line" => {}
                "table_grid" if v == "matrix" => {}
                "table_per_line" if !as_flag(v).map_err(bad)? => {}
                "table_text" | "table_grid" | "table_per_line" => {
                    return Err(format!(
                        "tables param `{k}`={v} is not ported (only table_text=line, table_grid=matrix)"
                    ));
                }
                _ => match key.strip_prefix("tm_") {
                    Some(name) if set_tm(&mut p.matrix, name, v).map_err(bad)? => {}
                    _ => return Err(format!("unknown tables param `{k}` (not ported)")),
                },
            }
        }
        Ok(p)
    }
}

/// `table_stats.json` plus `comillas`: every key exists once the Python's counter touched it.
#[derive(Debug, Clone, PartialEq)]
pub struct TablesStats(pub Map<String, Value>);

fn bump(st: &mut Map<String, Value>, k: &str, n: i64) {
    add(st, k, &json!(n));
}

/// `st[k] += v` on a Counter: integers stay integers.
fn add(st: &mut Map<String, Value>, k: &str, v: &Value) {
    let cur = st.get(k).cloned().unwrap_or(json!(0));
    let sum = match (cur.as_i64(), v.as_i64()) {
        (Some(a), Some(b)) => json!(a + b),
        _ => json!(cur.as_f64().unwrap_or(0.0) + v.as_f64().unwrap_or(0.0)),
    };
    st.insert(k.to_string(), sum);
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

const UID: &str = "_uid";

fn tag(e: &mut El, n: &mut usize) {
    e.set(UID, n.to_string());
    *n += 1;
    for k in &mut e.kids {
        tag(k, n);
    }
}

fn untag(e: &mut El) {
    e.attrs.retain(|(k, _)| k != UID);
    for k in &mut e.kids {
        untag(k);
    }
}

fn uid(e: &El) -> usize {
    e.get(UID)
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX)
}

fn path_of(e: &El, id: usize, path: &mut Vec<usize>) -> bool {
    if uid(e) == id {
        return true;
    }
    for (i, k) in e.kids.iter().enumerate() {
        path.push(i);
        if path_of(k, id, path) {
            return true;
        }
        path.pop();
    }
    false
}

fn at<'a>(root: &'a mut El, path: &[usize]) -> &'a mut El {
    path.iter().fold(root, |e, &i| &mut e.kids[i])
}

fn locate(root: &El, id: usize) -> Option<Vec<usize>> {
    let mut p = vec![];
    path_of(root, id, &mut p).then_some(p)
}

/// `lxml` `remove` + `append`: the element leaves its parent with its tail.
fn take(root: &mut El, id: usize) -> Option<El> {
    let mut p = locate(root, id)?;
    let i = p.pop()?;
    Some(at(root, &p).kids.remove(i))
}

fn strings_of(e: &El) -> Vec<&El> {
    e.kids.iter().filter(|k| k.name == "String").collect()
}

/// What the assembly needs of a source TextLine, read before anything moves.
struct Src {
    vpos: f64,
    proc_pero: bool,
    hyp: usize,
    strs: Vec<usize>,
}

struct Table {
    k: usize,
    nblocks: usize,
    x: i64,
    y: i64,
    block: usize,
    cells: Vec<Cell>,
    info: FitInfo,
    orphans: usize,
    lines: Vec<Line>,
    src: Vec<Src>,
    foreign: Vec<usize>,
}

fn err(m: String) -> TransformError {
    TransformError::Input(m)
}

fn num(e: &El, k: &str) -> Result<f64, TransformError> {
    e.get(k)
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| err(format!("{} lacks a number {k}", e.name)))
}

fn el(name: &str, attrs: &[(&str, String)]) -> El {
    let mut e = El::new(name);
    for (k, v) in attrs {
        e.set(k, v.clone());
    }
    e
}

fn with_polygon(parent: &mut El, pts: String) {
    let mut sh = El::new("Shape");
    sh.kids.push(el("Polygon", &[("POINTS", pts)]));
    parent.kids.push(sh);
}

/// `int(x)`: truncation toward zero.
fn int(x: f64) -> i64 {
    x as i64
}

/// `table_checks.words_outside` on one page tree: text words of table cells whose box leaves their cell polygon.
fn words_outside(root: &El) -> Result<Value, TransformError> {
    fn walk<'a>(e: &'a El, out: &mut Vec<&'a El>) {
        if e.name == "TextBlock" && e.get("TYPE") == Some("table_cell") {
            out.push(e);
        }
        for k in &e.kids {
            walk(k, out);
        }
    }
    fn strings<'a>(e: &'a El, out: &mut Vec<&'a El>) {
        for k in &e.kids {
            if k.name == "String" {
                out.push(k);
            }
            strings(k, out);
        }
    }
    type W = (f64, f64, f64, f64, bool);
    let mut bs = vec![];
    walk(root, &mut bs);
    let mut cells: Vec<(Vec<[f32; 2]>, Vec<W>)> = vec![];
    for b in bs {
        let Some(pg) = b
            .kids
            .iter()
            .find(|k| k.name == "Shape")
            .and_then(|s| s.kids.iter().find(|k| k.name == "Polygon"))
        else {
            continue;
        };
        let mut poly = vec![];
        for p in pg.get("POINTS").unwrap_or("").split_whitespace() {
            let (a, c) = p
                .split_once(',')
                .ok_or_else(|| err(format!("bad POINTS {p}")))?;
            let f = |s: &str| s.parse::<f64>().map_err(|_| err(format!("bad POINTS {p}")));
            poly.push([f(a)? as f32, f(c)? as f32]);
        }
        let mut ss = vec![];
        strings(b, &mut ss);
        let mut ws = vec![];
        for s in ss {
            let t = strip(s.get("CONTENT").unwrap_or(""));
            if t.is_empty() || ["|", "¦", "│"].contains(&t) || s.get("HPOS").is_none() {
                continue;
            }
            let [x, y, w, h] = ["HPOS", "VPOS", "WIDTH", "HEIGHT"].map(|a| num(s, a));
            let (x, y, w, h) = (x?, y?, w?, h?);
            ws.push((x, y, x + w, y + h, t.chars().any(py_isalnum)));
        }
        cells.push((poly, ws));
    }
    let allw: Vec<(usize, W)> = cells
        .iter()
        .enumerate()
        .flat_map(|(i, (_, ws))| ws.iter().filter(|w| w.4).map(move |w| (i, *w)))
        .collect();
    let (mut outside, mut interlock, mut nontext) = (0i64, 0i64, 0i64);
    for (i, (poly, ws)) in cells.iter().enumerate() {
        for w in ws {
            let inside = [(w.0, w.1), (w.2, w.1), (w.2, w.3), (w.0, w.3)]
                .iter()
                .all(|&(px, py)| cv::point_polygon_test(poly, [px as f32, py as f32]) >= -3.0);
            if inside {
                continue;
            }
            if !w.4 {
                nontext += 1;
                continue;
            }
            outside += 1;
            if allw.iter().any(|(j, v)| {
                *j != i && w.2.min(v.2) - w.0.max(v.0) > 1.0 && w.3.min(v.3) - w.1.max(v.1) > 1.0
            }) {
                interlock += 1;
            }
        }
    }
    Ok(
        json!({"text_outside": outside, "interlocking": interlock, "nontext_crossing": nontext,
        "text_words": allw.len(), "avoidable": outside - interlock}),
    )
}

/// `table_checks.words_outside` on an ALTO page.
pub fn words_outside_alto(alto: &str) -> Result<Value, TransformError> {
    words_outside(&parse(alto)?)
}

/// `table_pass.py` then `table_comillas.py` on one page (`TABLE_TEXT=line`, matrix grid): the ALTO, which is the input string itself when
/// no table was converted and nothing was tagged, and the stats.
pub fn tables(
    alto: &str,
    image: PageImage,
    page_id: &str,
    chat: &dyn ChatClient,
    p: &TablesParams,
) -> Result<(String, TablesStats), TransformError> {
    let (alto, mut st) = table_pass(alto, image, page_id, chat, p)?;
    let (alto, cst) = comillas(&alto, p)?;
    st.0.insert("comillas".into(), cst);
    Ok((alto, st))
}

/// `table_pass.py` alone (the tree the recorder dumps as `after_pass`).
pub fn table_pass(
    alto: &str,
    image: PageImage,
    page_id: &str,
    chat: &dyn ChatClient,
    p: &TablesParams,
) -> Result<(String, TablesStats), TransformError> {
    let t0 = std::time::Instant::now();
    let mut root = parse(alto)?;
    tag(&mut root, &mut 0);
    let mut al = Alto(root);
    let blocks = prep::table_blocks(&al, p.t_min_lines)?;
    let mut st = Map::new();
    st.insert(
        "pages_with_tables".into(),
        json!(i64::from(!blocks.is_empty())),
    );
    st.insert("table_blocks".into(), json!(blocks.len()));
    let mut tables: Vec<Table> = vec![];
    let im = if blocks.is_empty() {
        None
    } else {
        Some(image()?.to_rgb8())
    };
    for (k, tb) in blocks.iter().enumerate() {
        let Some(im) = im.as_ref() else { break };
        if let Some(t) = fit_block(&al, im, tb, k, blocks.len(), chat, p, &mut st, page_id)? {
            tables.push(t);
        }
    }
    st.insert("cells_read".into(), json!(0));
    st.insert("read_wall_s".into(), json!(0.0));
    let mut claimed = HashSet::new();
    let mut orphan_examples = 0;
    for t in &tables {
        convert(&mut al.0, t, &mut st, &mut claimed)?;
        if t.orphans > 0 && orphan_examples < 10 {
            orphan_examples += 1;
            bump(&mut st, "orphan_examples", 1);
        }
    }
    let mut root = al.0;
    st.insert("table_text".into(), json!("line"));
    // shortcut: the four `table_grid.PARAMS` constants the Python echoes; the grid mode is not ported.
    st.insert(
        "grid_params".into(),
        json!({"PRUNE": 1, "QFIT": 0, "CONT_MERGE": 1, "BODY_SPANS": 1}),
    );
    for (key, what) in [("cont_merged", "cont_merged"), ("cols_total", "cols")] {
        let mut sum = Map::new();
        for t in &tables {
            add(&mut sum, "s", t.info.get(what).unwrap_or(&json!(0)));
        }
        st.insert(key.into(), sum.remove("s").unwrap_or(json!(0)));
    }
    let wo = if tables.is_empty() {
        json!({"text_outside": 0, "interlocking": 0, "nontext_crossing": 0, "text_words": 0, "avoidable": 0})
    } else {
        words_outside(&root)?
    };
    st.insert("words_outside_cell".into(), wo);
    st.insert(
        "wall_s".into(),
        json!((t0.elapsed().as_secs_f64() * 10.0).round() / 10.0),
    );
    untag(&mut root);
    let out = if tables.is_empty() {
        alto.to_string()
    } else {
        to_xml(&root)
    };
    Ok((out, TablesStats(st)))
}

/// The first loop of `table_pass.py` for one block: lines, tightened boxes, Qwen prior, fit, the checks that send a block back to plain lines.
#[allow(clippy::too_many_arguments)]
fn fit_block(
    al: &Alto,
    im: &image::RgbImage,
    tb: &TableBlock,
    k: usize,
    nblocks: usize,
    chat: &dyn ChatClient,
    p: &TablesParams,
    st: &mut Map<String, Value>,
    page_id: &str,
) -> Result<Option<Table>, TransformError> {
    if tb.id.starts_with("book_table_") {
        return Err(TransformError::NotPorted(format!(
            "{page_id}: block {} (a book-template table)",
            tb.id
        )));
    }
    if tb.w <= 0 || tb.h <= 0 {
        // the Python raises in cv2 on the empty crop (the ink step is outside its try), which fails the page
        return Err(err(format!(
            "{page_id}: table {} has an empty frame",
            tb.id
        )));
    }
    if tb.w > i64::from(im.width()) || tb.h > i64::from(im.height()) {
        return Err(err(format!(
            "{page_id}: table {} is larger than the page image",
            tb.id
        )));
    }
    let crop = prep::table_crop(im, tb)?;
    let gathered = prep::gather(al, tb)?;
    let (mut lines, srcs): (Vec<Line>, Vec<&El>) = gathered.into_iter().unzip();
    if p.tight {
        let g = pil::to_gray(&crop);
        let ink = prep::text_ink(
            &Img::from_raw(g.width() as usize, g.height() as usize, g.into_raw()),
            &lines,
        )?;
        let n = prep::tighten(&ink, &mut lines);
        if n > 0 {
            bump(st, "words_tightened", n as i64);
        }
    }
    let mut qk = None;
    if p.qwen_prior {
        let pr = prep::qwen_cols(chat, &crop, &lines);
        if pr.called {
            bump(st, "qwen_col_calls", 1);
            bump(st, "qwen_col_tokens_in", pr.tokens_in as i64);
        }
        if pr.error {
            bump(st, "qwen_col_errors", 1);
        }
        qk = pr.k;
    }
    let (cells, info) = match dewarp::build(&crop, &lines, tb.w as u32, tb.h as u32, qk, &p.matrix)
    {
        Ok(r) => r,
        Err(e @ TransformError::NotPorted(_)) => return Err(e),
        Err(_) => {
            bump(st, "fallback_matrix_error", 1);
            return Ok(None);
        }
    };
    bump(st, "matrix_tables", 1);
    bump(st, "dewarped", i64::from(truthy(info.get("dewarped"))));
    bump(st, "panels", i64::from(truthy(info.get("panels"))));
    bump(
        st,
        "qwen_disagree",
        i64::from(info.get("qwen_agrees") == Some(&json!(false))),
    );
    let cols = info.get("cols").and_then(Value::as_f64).unwrap_or(0.0);
    let Some(cells) = cells.filter(|_| cols >= 2.0) else {
        bump(st, "fallback_lt2_cols", 1);
        return Ok(None);
    };
    let hdr = info.num("header_rows").unwrap_or(0.0);
    let mut byrow: BTreeMap<i64, Vec<&Cell>> = BTreeMap::new();
    for c in &cells {
        let r = *c
            .row_nums
            .first()
            .ok_or_else(|| err("a cell without a row".into()))?;
        byrow.entry(r).or_default().push(c);
    }
    let nstr: usize = srcs.iter().map(|l| strings_of(l).len()).sum();
    let ids: Vec<_> = cells
        .iter()
        .flat_map(|c| c.words.iter().map(|w| (w.line, w.word)))
        .collect();
    if ids.len() != nstr || ids.iter().collect::<HashSet<_>>().len() != nstr {
        bump(st, "fallback_word_loss", 1);
        return Ok(None);
    }
    let body: Vec<i64> = byrow
        .keys()
        .copied()
        .filter(|r| (*r as f64) >= hdr)
        .collect();
    if body.is_empty() {
        bump(st, "fallback_no_body", 1);
        return Ok(None);
    }
    let orphans = body
        .iter()
        .filter(|r| byrow[r].iter().filter(|c| !c.words.is_empty()).count() == 1)
        .count();
    bump(st, "body_rows", body.len() as i64);
    bump(st, "orphan_body_rows", orphans as i64);
    let src = srcs
        .iter()
        .map(|l| {
            Ok(Src {
                vpos: num(l, "VPOS")?,
                proc_pero: l.get("PROCESSINGREFS") == Some("proc_pero"),
                hyp: l.kids.iter().filter(|k| k.name == "HYP").count(),
                strs: strings_of(l).iter().map(|s| uid(s)).collect(),
            })
        })
        .collect::<Result<Vec<_>, TransformError>>()?;
    let foreign = lines
        .iter()
        .zip(&srcs)
        .filter(|(l, _)| l.foreign)
        .map(|(_, s)| uid(s))
        .collect();
    let block = uid(prep::blocks(&al.0)[tb.index]);
    Ok(Some(Table {
        k,
        nblocks,
        x: tb.x,
        y: tb.y,
        block,
        cells,
        info,
        orphans,
        lines,
        src,
        foreign,
    }))
}

fn at_ref<'a>(root: &'a El, path: &[usize]) -> &'a El {
    path.iter().fold(root, |e, &i| &e.kids[i])
}

/// The second loop of `table_pass.py` for one table: its block becomes the cell blocks.
fn convert(
    root: &mut El,
    t: &Table,
    st: &mut Map<String, Value>,
    claimed: &mut HashSet<usize>,
) -> Result<(), TransformError> {
    let (xf, yf) = (t.x as f64, t.y as f64);
    let pre = if t.nblocks > 1 {
        format!("t{}_", t.k)
    } else {
        String::new()
    };
    // `parent.index(b)` is read now, after the tables before this one were converted; the insert below uses it as is.
    let mut bpath = locate(root, t.block).ok_or_else(|| err("table block vanished".into()))?;
    let pos = bpath.pop().unwrap_or(0);
    let parent_uid = uid(at_ref(root, &bpath));
    let refs0: Vec<String> = {
        let b = &at_ref(root, &bpath).kids[pos];
        b.get("TAGREFS")
            .unwrap_or("")
            .split_whitespace()
            .filter(|r| r.starts_with("LT_"))
            .map(String::from)
            .collect()
    };
    let tags_at = root.kids.iter().position(|k| k.name == "Tags");
    let mut have: BTreeSet<String> = tags_at
        .map(|i| {
            root.kids[i]
                .kids
                .iter()
                .filter_map(|e| e.get("ID").map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let mut new: Vec<El> = vec![];
    let mut used: HashSet<String> = HashSet::new();
    for c in &t.cells {
        let (r, cc) = (
            c.row_nums[0],
            *c.column_nums
                .first()
                .ok_or_else(|| err("a cell without a column".into()))?,
        );
        let poly: Vec<[f64; 2]> = c.polygon.iter().map(|q| [q[0] + xf, q[1] + yf]).collect();
        let fold =
            |f: fn(f64, f64) -> f64, i: usize, init: f64| poly.iter().fold(init, |a, q| f(a, q[i]));
        let bx = [
            fold(f64::min, 0, f64::INFINITY),
            fold(f64::min, 1, f64::INFINITY),
            fold(f64::max, 0, f64::NEG_INFINITY),
            fold(f64::max, 1, f64::NEG_INFINITY),
        ];
        let mut cid = format!("{pre}tcell_r{r}_c{cc}");
        let mut nd = 1;
        while used.contains(&cid) {
            nd += 1;
            cid = format!("{pre}tcell_r{r}_c{cc}_d{nd}");
        }
        used.insert(cid.clone());
        bump(st, "dup_cell_ids", i64::from(nd > 1));
        let mut cb = el(
            "TextBlock",
            &[
                ("ID", cid.clone()),
                ("TYPE", "table_cell".into()),
                ("HPOS", int(bx[0]).to_string()),
                ("VPOS", int(bx[1]).to_string()),
                ("WIDTH", int(bx[2] - bx[0]).to_string()),
                ("HEIGHT", int(bx[3] - bx[1]).to_string()),
            ],
        );
        let mut refs = refs0.clone();
        if c.row_nums.len() > 1 || c.column_nums.len() > 1 {
            let sid = format!("TBL_span_r{}_c{}", c.row_nums.len(), c.column_nums.len());
            refs.push(sid.clone());
            if let Some(i) = tags_at
                && !have.contains(&sid)
            {
                root.kids[i].kids.push(el(
                    "OtherTag",
                    &[
                        ("ID", sid.clone()),
                        ("TYPE", "table".into()),
                        (
                            "LABEL",
                            format!(
                                "rowspan={} colspan={}",
                                c.row_nums.len(),
                                c.column_nums.len()
                            ),
                        ),
                    ],
                ));
                have.insert(sid);
            }
        }
        if !refs.is_empty() {
            cb.set("TAGREFS", refs.join(" "));
        }
        with_polygon(
            &mut cb,
            poly.iter()
                .map(|q| format!("{},{}", int(q[0]), int(q[1])))
                .collect::<Vec<_>>()
                .join(" "),
        );
        if !c.words.is_empty() {
            let mut wsr: Vec<_> = c.words.iter().collect();
            wsr.sort_by(|a, b| {
                let key = |w: &super::fit::WordRef| {
                    (t.src[w.line].vpos, t.lines[w.line].words[w.word].bx[0])
                };
                let (ka, kb) = (key(a), key(b));
                ka.0.total_cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
            });
            let boxes: Vec<[f64; 4]> = wsr
                .iter()
                .map(|w| t.lines[w.line].words[w.word].bx)
                .collect();
            let m = |i: usize, f: fn(f64, f64) -> f64, init: f64| {
                boxes.iter().fold(init, |a, b| f(a, b[i]))
            };
            let ux0 = int(m(0, f64::min, f64::INFINITY) + xf);
            let uy0 = int(m(1, f64::min, f64::INFINITY) + yf);
            let ux1 = int(m(2, f64::max, f64::NEG_INFINITY) + xf);
            let uy1 = int(m(3, f64::max, f64::NEG_INFINITY) + yf);
            let tid = cid.replacen("tcell_", "tline_", 1);
            let mut tl = el(
                "TextLine",
                &[
                    ("ID", tid),
                    ("HPOS", ux0.to_string()),
                    ("VPOS", uy0.to_string()),
                    ("WIDTH", (ux1 - ux0).max(1).to_string()),
                    ("HEIGHT", (uy1 - uy0).max(1).to_string()),
                    ("BASELINE", uy1.to_string()),
                ],
            );
            with_polygon(
                &mut tl,
                format!("{ux0},{uy0} {ux1},{uy0} {ux1},{uy1} {ux0},{uy1}"),
            );
            let inside = bx[0] - 1.0 <= ux0 as f64
                && bx[1] - 1.0 <= uy0 as f64
                && ux1 as f64 <= bx[2] + 1.0
                && uy1 as f64 <= bx[3] + 1.0;
            if !inside {
                bump(st, "cells_text_protruding", 1);
            }
            let mut proc_pero = false;
            for w in &wsr {
                let word = &t.lines[w.line].words[w.word];
                let src = &t.src[w.line];
                let sid = *src
                    .strs
                    .get(word.idx)
                    .ok_or_else(|| err("a word without its String".into()))?;
                if !claimed.insert(sid) {
                    return Err(err(
                        "a String is claimed by two tables (overlapping frames)".into(),
                    ));
                }
                let mut s =
                    take(root, sid).ok_or_else(|| err("a String is gone from its line".into()))?;
                if word.tight {
                    let o: Vec<f64> = ["HPOS", "VPOS", "WIDTH", "HEIGHT"]
                        .iter()
                        .map(|a| num(&s, a))
                        .collect::<Result<_, _>>()?;
                    let r = |v: f64| round_even(v);
                    let nx0 = o[0].max(r(word.bx[0] + xf));
                    let ny0 = o[1].max(r(word.bx[1] + yf));
                    let nx1 = (o[0] + o[2]).min(r(word.bx[2] + xf));
                    let ny1 = (o[1] + o[3]).min(r(word.bx[3] + yf));
                    if nx1 > nx0 && ny1 > ny0 {
                        s.set("HPOS", int(nx0).to_string());
                        s.set("VPOS", int(ny0).to_string());
                        s.set("WIDTH", int(nx1 - nx0).to_string());
                        s.set("HEIGHT", int(ny1 - ny0).to_string());
                    }
                }
                tl.kids.push(s);
                proc_pero |= src.proc_pero;
            }
            if proc_pero {
                tl.set("PROCESSINGREFS", "proc_pero");
            }
            let lines: BTreeSet<usize> = wsr.iter().map(|w| w.line).collect();
            bump(
                st,
                "hyp_dropped",
                lines.iter().map(|l| t.src[*l].hyp as i64).sum(),
            );
            bump(st, "cells_with_text", 1);
            bump(st, "cells_proc_pero", i64::from(proc_pero));
            cb.kids.push(tl);
        }
        new.push(cb);
    }
    take(root, t.block).ok_or_else(|| err("table block vanished".into()))?;
    for &lid in &t.foreign {
        let Some(mut lp) = locate(root, lid) else {
            continue;
        };
        let li = lp.pop().unwrap_or(0);
        let ob = at(root, &lp);
        if strings_of(&ob.kids[li]).is_empty() {
            ob.kids.remove(li);
            bump(st, "foreign_lines_moved", 1);
            if !ob.kids.iter().any(|k| k.name == "TextLine") && !lp.is_empty() {
                let oi = lp.pop().unwrap_or(0);
                at(root, &lp).kids.remove(oi);
                bump(st, "foreign_blocks_emptied", 1);
            }
        }
    }
    let pp = locate(root, parent_uid).ok_or_else(|| err("table parent vanished".into()))?;
    let parent = at(root, &pp);
    for (n, cb) in new.iter().cloned().enumerate() {
        let i = (pos + n).min(parent.kids.len());
        parent.kids.insert(i, cb);
    }
    bump(st, "tables_converted", 1);
    bump(st, "cells_written", new.len() as i64);
    for (k, what) in [
        ("header_spans", "header_spans"),
        ("words_crossing_separator", "words_crossing_separator"),
        ("words", "words"),
    ] {
        add(st, k, t.info.get(what).unwrap_or(&json!(0)));
    }
    Ok(())
}
