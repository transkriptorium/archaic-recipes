//! The page-side half of `table_pass.py`: which TextBlocks are tables, the lines inside a table's frame, the text ink that tightens the word
//! boxes, and the Qwen column-count prior (a request, and the reading of its answer).
use super::cv::{self, Plane};
use super::geom::{Line, Word};
use crate::TransformError;
use crate::alto_merge::{El, parse};
use crate::chat::{ChatClient, ChatReply, ChatRequest, Content, Msg, Part, Role};
use crate::pil::{self, Filter};
use image::RgbImage;

pub const QPROMPT: &str = "This image is a printed table; each blue box is one detected text line. Count the columns of the table body (the data rows), and give the x-positions of the boundaries between adjacent columns, from left to right, on a 0-1000 scale of the image width. A run of leader dots belongs to the column on its left; it is not a column. Answer only with JSON of the form {\"columns\": <number>, \"boundaries\": [<x>, ...]} with columns-1 boundaries.";
pub const QRE: &str =
    r#"\{"columns": ([1-9]|[1-3][0-9]), "boundaries": \[([0-9]{1,4}(, [0-9]{1,4}){0,38})?\]\}"#;

/// A TextBlock TYPE="table" with enough lines, its frame as integers (`int(float(attr))`) and its place among the page's TextBlocks.
#[derive(Clone, Debug, PartialEq)]
pub struct TableBlock {
    pub id: String,
    /// Position of the block among all TextBlocks of the page, in document order.
    pub index: usize,
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

/// A parsed ALTO page.
pub struct Alto(pub(super) El);

impl Alto {
    pub fn parse(xml: &str) -> Result<Alto, TransformError> {
        parse(xml).map(Alto)
    }
}

fn walk<'a>(e: &'a El, out: &mut Vec<&'a El>) {
    if e.name == "TextBlock" {
        out.push(e);
    }
    for k in &e.kids {
        walk(k, out);
    }
}

pub(super) fn blocks(alto: &El) -> Vec<&El> {
    let mut v = vec![];
    walk(alto, &mut v);
    v
}

pub(super) fn lines_of(b: &El) -> impl Iterator<Item = &El> {
    b.kids.iter().filter(|k| k.name == "TextLine")
}

fn attr(e: &El, k: &str) -> Result<f64, TransformError> {
    e.get(k)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .ok_or_else(|| TransformError::Input(format!("{} lacks a number {k}", e.name)))
}

/// The table blocks of a page with at least `t_min_lines` lines, in document order (`root.iter()` of table_pass.py).
pub fn table_blocks(alto: &Alto, t_min_lines: usize) -> Result<Vec<TableBlock>, TransformError> {
    let mut out = vec![];
    for (index, b) in blocks(&alto.0).into_iter().enumerate() {
        if b.get("TYPE").unwrap_or("") != "table" || lines_of(b).count() < t_min_lines {
            continue;
        }
        let [x, y, w, h] = ["HPOS", "VPOS", "WIDTH", "HEIGHT"].map(|a| attr(b, a));
        out.push(TableBlock {
            id: b.get("ID").unwrap_or("").to_string(),
            index,
            x: x? as i64,
            y: y? as i64,
            w: w? as i64,
            h: h? as i64,
        });
    }
    Ok(out)
}

fn line_of(tl: &El, b: &TableBlock, foreign: bool) -> Result<Line, TransformError> {
    let (x, y) = (b.x as f64, b.y as f64);
    let [lx, ly, lw, lh] = ["HPOS", "VPOS", "WIDTH", "HEIGHT"].map(|a| attr(tl, a));
    let (lx, ly, lw, lh) = (lx?, ly?, lw?, lh?);
    let bl = tl.get("BASELINE").unwrap_or("").trim();
    let baseline: Vec<[f64; 2]> = if bl.contains(',') {
        bl.split_whitespace()
            .map(|p| {
                let (a, c) = p.split_once(',').unwrap_or((p, ""));
                let num = |s: &str| {
                    s.parse::<f64>()
                        .map_err(|_| TransformError::Input(format!("bad BASELINE {bl}")))
                };
                Ok([num(a)? - x, num(c)? - y])
            })
            .collect::<Result<_, TransformError>>()?
    } else {
        let yy = if bl.is_empty() {
            ly + lh
        } else {
            bl.parse::<f64>()
                .map_err(|_| TransformError::Input(format!("bad BASELINE {bl}")))?
        };
        vec![[lx - x, yy - y], [lx + lw - x, yy - y]]
    };
    let mut words = vec![];
    for (idx, s) in tl.kids.iter().filter(|k| k.name == "String").enumerate() {
        if s.get("HPOS").is_none() {
            continue;
        }
        let [sx, sy, sw, sh] = ["HPOS", "VPOS", "WIDTH", "HEIGHT"].map(|a| attr(s, a));
        let (sx, sy, sw, sh) = (sx?, sy?, sw?, sh?);
        words.push(Word {
            bx: [sx - x, sy - y, sx + sw - x, sy + sh - y],
            text: s.get("CONTENT").unwrap_or("").to_string(),
            idx,
            tight: false,
        });
    }
    Ok(Line {
        id: tl.get("ID").unwrap_or("").to_string(),
        foreign,
        bx: [lx - x, ly - y, lx + lw - x, ly + lh - y],
        baseline,
        words,
    })
}

/// The block's own lines, then the lines other blocks hold whose centre lies inside the frame (closing blocks, tables, table cells,
/// neighbour pages and stamps excluded), with boxes and baselines relative to the crop.
pub fn gather_lines(alto: &Alto, block: &TableBlock) -> Result<Vec<Line>, TransformError> {
    Ok(gather(alto, block)?.into_iter().map(|(l, _)| l).collect())
}

/// `gather_lines` with the TextLine element each line came from.
pub(super) fn gather<'a>(
    alto: &'a Alto,
    block: &TableBlock,
) -> Result<Vec<(Line, &'a El)>, TransformError> {
    let all = blocks(&alto.0);
    let mut out = vec![];
    for tl in lines_of(all[block.index]) {
        out.push((line_of(tl, block, false)?, tl));
    }
    let (x, y, w, h) = (
        block.x as f64,
        block.y as f64,
        block.w as f64,
        block.h as f64,
    );
    for (i, ob) in all.iter().enumerate() {
        let ty = ob.get("TYPE").unwrap_or("");
        if i == block.index
            || ob.get("ID").unwrap_or("").starts_with("closing_block")
            || ["table", "table_cell", "neighbour_page", "stamp"].contains(&ty)
        {
            continue;
        }
        for tl in lines_of(ob) {
            let [lx, ly, lw, lh] = ["HPOS", "VPOS", "WIDTH", "HEIGHT"].map(|a| attr(tl, a));
            let (lx, ly, lw, lh) = (lx?, ly?, lw?, lh?);
            let (cx, cy) = (lx + lw / 2.0, ly + lh / 2.0);
            if x <= cx && cx <= x + w && y <= cy && cy <= y + h {
                out.push((line_of(tl, block, true)?, tl));
            }
        }
    }
    Ok(out)
}

/// The crop of the page at the block's frame (`im.crop`: black where the frame overhangs).
pub fn table_crop(im: &RgbImage, b: &TableBlock) -> Result<RgbImage, TransformError> {
    pil::crop_clamped(im, b.x, b.y, b.x + b.w, b.y + b.h)
        .ok_or_else(|| TransformError::Input(format!("table {} has a negative frame", b.id)))
}

/// `_text_ink`: the 0/1 ink with the long rules (and a 3x3 halo) taken out.
pub fn text_ink(g: &Plane, lines: &[Line]) -> Result<Plane, TransformError> {
    let mut hs: Vec<f64> = lines.iter().map(|l| l.bx[3] - l.bx[1]).collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    let mh = if hs.is_empty() {
        10.0
    } else {
        hs[hs.len() / 2]
    }
    .max(6.0);
    let blk = (((1.5 * mh) as i64 | 1).max(15)) as usize;
    let mut ink = cv::adaptive_threshold_gaussian_inv(g, blk, 12.0)?;
    ink.d.iter_mut().for_each(|v| *v = u8::from(*v > 0));
    let vr = cv::morph_open(
        &ink,
        1,
        ((2.5 * mh) as usize).max((0.05 * g.h as f64) as usize),
    );
    let hr = cv::morph_open(&ink, ((0.06 * g.w as f64) as usize).max(3), 1);
    let mut rules = vr;
    rules
        .d
        .iter_mut()
        .zip(&hr.d)
        .for_each(|(a, b)| *a = (*a).max(*b));
    let halo = cv::dilate(&rules, 3, 3);
    ink.d.iter_mut().zip(&halo.d).for_each(|(i, r)| *i *= 1 - r);
    Ok(ink)
}

/// `_ink_box`: the word box shrunk to the ink inside it (never grown); `None` when it holds no ink or would shrink to a sliver.
pub fn ink_box(ink: &Plane, b: [f64; 4]) -> Option<[f64; 4]> {
    let (hh, ww) = (ink.h as i64, ink.w as i64);
    let (x0, y0) = ((b[0] as i64).max(0), (b[1] as i64).max(0));
    let (x1, y1) = (ww.min(b[2].ceil() as i64), hh.min(b[3].ceil() as i64));
    if x1 - x0 < 2 || y1 - y0 < 2 {
        return None;
    }
    let (mut total, mut rmin, mut rmax, mut cmin, mut cmax) =
        (0u64, i64::MAX, i64::MIN, i64::MAX, i64::MIN);
    for y in y0..y1 {
        for x in x0..x1 {
            if ink.d[(y * ww + x) as usize] != 0 {
                total += u64::from(ink.d[(y * ww + x) as usize]);
                rmin = rmin.min(y);
                rmax = rmax.max(y);
                cmin = cmin.min(x);
                cmax = cmax.max(x);
            }
        }
    }
    if total < 3 {
        return None;
    }
    let nb = [
        cmin as f64,
        rmin as f64,
        (cmax + 1) as f64,
        (rmax + 1) as f64,
    ];
    (!(nb[3] - nb[1] < 0.25 * (b[3] - b[1]) && nb[3] - nb[1] < 3.0)).then_some(nb)
}

/// The `TIGHT` step of the matrix path: every word box shrunk to its ink; returns how many changed (`words_tightened`).
pub fn tighten(ink: &Plane, lines: &mut [Line]) -> usize {
    let mut n = 0;
    for l in lines {
        for q in &mut l.words {
            if let Some(nb) = ink_box(ink, q.bx).filter(|nb| *nb != q.bx) {
                q.bx = nb;
                q.tight = true;
                n += 1;
            }
        }
    }
    n
}

/// `qwen_cols` up to the call: the crop with the text-line boxes drawn in blue, shrunk to 1600 px on its long side.
pub fn qwen_cols_request(crop: &RgbImage, lines: &[Line]) -> Result<ChatRequest, TransformError> {
    let mut c = crop.clone();
    let width = ((2.0 * c.width().max(c.height()) as f64 / 1600.0) as u32).max(1);
    for l in lines {
        pil::rectangle_outline(&mut c, l.bx.map(|v| v as i64), [0, 90, 255], width);
    }
    let long = c.width().max(c.height()) as f64;
    let s = (1600.0 / long).min(1.0);
    if s < 1.0 {
        let r = |v: u32| ((v as f64 * s).round_ties_even() as u32).max(1);
        c = pil::resize(&c, r(c.width()), r(c.height()), Filter::Bicubic)
            .ok_or_else(|| TransformError::Input("empty table crop".into()))?;
    }
    Ok(ChatRequest {
        messages: vec![Msg {
            role: Role::User,
            content: Content::Parts(vec![Part::Image(c), Part::Text(QPROMPT.into())]),
        }],
        max_tokens: 300,
        regex: Some(QRE.into()),
    })
}

/// `int(json.loads(text)['columns'])`, `None` when the answer does not parse (the Python swallows it).
pub fn parse_qwen_cols(r: &ChatReply) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_str(&r.text).ok()?;
    let c = &v["columns"];
    c.as_u64()
        .or_else(|| c.as_f64().map(|f| f as u64))
        .and_then(|k| u32::try_from(k).ok())
}

/// The prior and what table_pass counts about asking for it (`qwen_col_calls`, `qwen_col_tokens_in`, `qwen_col_errors`).
#[derive(Debug, Default, PartialEq)]
pub struct QwenPrior {
    pub k: Option<u32>,
    pub called: bool,
    pub tokens_in: u64,
    pub error: bool,
}

/// `qwen_cols` as the pass calls it: a failed request is no prior and one error, an answer that does not parse is no prior.
pub fn qwen_cols(client: &dyn ChatClient, crop: &RgbImage, lines: &[Line]) -> QwenPrior {
    let Ok(req) = qwen_cols_request(crop, lines) else {
        return QwenPrior {
            error: true,
            ..Default::default()
        };
    };
    match client.chat(&req) {
        Ok(r) => QwenPrior {
            k: parse_qwen_cols(&r),
            called: true,
            tokens_in: r.prompt_tokens,
            error: false,
        },
        Err(_) => QwenPrior {
            error: true,
            ..Default::default()
        },
    }
}
