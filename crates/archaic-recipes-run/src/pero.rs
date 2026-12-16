//! The PERO result as typed data: the compact v2 page (`docs/PERO_V2.md`), its conversion from the v1 shape (the whole PERO ALTO plus `raw` and `ids`),
//! and the ALTO v2 tree PERO's own writer produced, rebuilt from it.
use crate::tree::{AltoTree as El, parse};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value as Json};
use std::collections::BTreeMap;

pub const VERSION: u64 = 2;
type Pt = [i64; 2];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageInfo {
    pub id: String,
    pub w: u32,
    pub h: u32,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Engine {
    pub creator: String,
    pub name: String,
    pub version: String,
    pub model: String,
    pub processed_at: String,
    /// The character LM the line texts were decoded with (`ctc_lm`, set by `pero.lm`); the ALTO header names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lm: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
    /// Word confidence. The JSON shape is the ALTO text: an integer writes `WC="1"`, a float `WC="1.0"` (Python's `str`).
    pub wc: Number,
    #[serde(default)]
    pub chars: Vec<f64>,
    /// Where the ALTO `SP` after this word starts (its right edge rounded from the unrounded box, which can differ by one pixel from `x + w`). Absent: `x + w`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_end: Option<i64>,
    /// Other readings of the word, written as its ALTO `ALTERNATIVE`s (`ctc_lm` gives the LM beam's runners-up).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<Alternative>,
}

/// One `ALTERNATIVE`: its text and its `PURPOSE` (`<source> WC=<x>`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alternative {
    pub text: String,
    pub purpose: String,
}

/// PERO's CTC recognition matrix for one line, pruned (opt-in: request header `X-Logits: true`; see `docs/PERO_V2.md`). The numbers are not in the JSON: the reply
/// is `u32 LE json length`, the JSON, then one binary blob, and `off`/`len` locate this line's bytes in the blob: `frames * k` u16 little endian class indices (frame-major,
/// each frame's `k` best first, an index into the page's `alphabet`, blank the last), then `frames * k` u8 `q = min(255, round(-ln(p) * 16))`, `p = exp(-q / 16)`, p from the
/// log-softmax of the dense logits (the pruned mass is not renormalised; 255 means p <= e^-15.9). `len` is `3 * frames * k`.
/// `fx[t]`, `fy[t]` are the page pixel of frame `t`'s centre on the baseline, computed by the service from its own line cropper. Frames are the tight slice (no padding frames).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Logits {
    pub frames: u32,
    pub k: u32,
    pub fx: Vec<i32>,
    pub fy: Vec<i32>,
    pub off: u64,
    pub len: u64,
}

impl Logits {
    /// This line's class indices and quantised log-probabilities (`frames * k` each) from the reply's blob.
    pub fn matrix(&self, blob: &[u8]) -> Result<(Vec<u16>, Vec<u8>), String> {
        let n = self.frames as usize * self.k as usize;
        let bytes = (self.off as usize)
            .checked_add(self.len as usize)
            .and_then(|e| blob.get(self.off as usize..e))
            .filter(|b| self.len as usize == 3 * n && b.len() == 3 * n)
            .ok_or("PERO v2 logits: `off`/`len` do not fit the blob or `3 * frames * k`")?;
        let idx = (0..n)
            .map(|i| u16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]))
            .collect::<Vec<u16>>();
        Ok((idx, bytes[2 * n..].to_vec()))
    }
}

/// The key under which `read_binary` keeps the blob (base64) inside the page JSON, so the reply travels the wires as one `PeroResult`.
pub const BLOB_KEY: &str = "logits_blob";

/// A binary `/page/v2` reply as one JSON value: the page, with the blob base64 under `BLOB_KEY` (read it back with `blob`).
pub fn read_binary(body: &[u8]) -> Result<Json, String> {
    use base64::Engine;
    let (mut v, blob) = split_binary(body)?;
    let m = v
        .as_object_mut()
        .ok_or("PERO v2 reply: the JSON is not an object")?;
    m.insert(
        BLOB_KEY.into(),
        base64::engine::general_purpose::STANDARD
            .encode(blob)
            .into(),
    );
    Ok(v)
}

/// The blob `read_binary` kept; empty when the reply had none.
pub fn blob(v: &Json) -> Result<Vec<u8>, String> {
    use base64::Engine;
    v.get(BLOB_KEY)
        .and_then(Json::as_str)
        .map_or(Ok(vec![]), |s| {
            base64::engine::general_purpose::STANDARD
                .decode(s)
                .map_err(|e| format!("PERO v2 `{BLOB_KEY}`: {e}"))
        })
}

/// Splits a `/page/v2` reply sent with `X-Logits: true` (`Content-Type: application/x-pero-v2`): `u32 LE json length`, the JSON, the blob.
pub fn split_binary(body: &[u8]) -> Result<(Json, &[u8]), String> {
    let n = body
        .get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .ok_or("PERO v2 reply: no length prefix")?;
    let json = body
        .get(4..4 + n)
        .ok_or("PERO v2 reply: shorter than its JSON length")?;
    Ok((
        serde_json::from_slice(json).map_err(|e| format!("PERO v2 reply: {e}"))?,
        &body[4 + n..],
    ))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub id: String,
    pub order: u32,
    pub baseline: Vec<Pt>,
    pub polygon: Vec<Pt>,
    pub bbox: Rect,
    pub text: String,
    #[serde(default)]
    pub conf: f64,
    #[serde(default)]
    pub words: Vec<Word>,
    #[serde(default)]
    pub char_conf: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logits: Option<Logits>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub id: String,
    pub order: u32,
    pub polygon: Vec<Pt>,
    pub bbox: Rect,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeroPage {
    pub version: u64,
    pub page: PageInfo,
    pub engine: Engine,
    pub print_space: Rect,
    /// The classes `Logits::idx` points into, once per reply (present only when the request asked for logits).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alphabet: Vec<String>,
    /// Set instead of the matrix when the line engine cannot give one (`"model_type transformer"`: its logits are per character, not per frame).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logits_unavailable: Option<String>,
    pub regions: Vec<Region>,
}

fn blank(l: &Line) -> bool {
    l.text.trim().is_empty()
}

impl PeroPage {
    /// A v2 page, or a v1 reply (`alto`, `raw`, `ids`, `W`, `H`, `format`, `truncated`) converted. Any other version is refused with its number.
    pub fn from_value(v: &Json) -> Result<PeroPage, String> {
        match v.get("version") {
            Some(n) if n.as_u64() == Some(VERSION) => {
                serde_json::from_value(v.clone()).map_err(|e| format!("PERO v2 page: {e}"))
            }
            Some(n) => Err(format!("unsupported PERO page version {n}")),
            None => {
                let get = |k: &str| v.get(k).ok_or(format!("PERO result lacks `{k}`"));
                let bad = |k: &str| format!("PERO result has an unusable `{k}`");
                let n = |k: &str| get(k)?.as_u64().map(|n| n as u32).ok_or(bad(k));
                let mut p = PeroPage::from_v1(
                    get("alto")?.as_str().ok_or(bad("alto"))?,
                    &serde_json::from_value(get("raw")?.clone()).map_err(|_| bad("raw"))?,
                    &serde_json::from_value::<Vec<String>>(get("ids")?.clone())
                        .map_err(|_| bad("ids"))?,
                    n("W")?,
                    n("H")?,
                    v.get("truncated").and_then(Json::as_bool).unwrap_or(false),
                )?;
                p.page.format = v["format"].as_str().unwrap_or_default().into();
                Ok(p)
            }
        }
    }

    /// The v1 reply as a page. `ids` are the ids of the lines with text, in the order of the ALTO's `TextLine`s; blank lines never reached the v1 ALTO.
    pub fn from_v1(
        alto: &str,
        raw: &BTreeMap<String, String>,
        ids: &[String],
        w: u32,
        h: u32,
        truncated: bool,
    ) -> Result<PeroPage, String> {
        let root = parse(alto)?;
        let at = |e: &El, k: &str| -> Result<i64, String> {
            e.get(k)
                .and_then(|v| v.trim().parse().ok())
                .ok_or(format!("{} lacks integer {k}", e.name))
        };
        let rect = |e: &El| -> Result<Rect, String> {
            Ok(Rect {
                x: at(e, "HPOS")?,
                y: at(e, "VPOS")?,
                w: at(e, "WIDTH")?,
                h: at(e, "HEIGHT")?,
            })
        };
        let find = |e: &El, name: &str| -> Option<El> { descend(e, name).cloned() };
        let ps = find(&root, "PrintSpace").ok_or("PERO ALTO has no PrintSpace")?;
        let text = |name: &str| find(&root, name).map(|e| e.text).unwrap_or_default();
        let mut next = ids.iter();
        let mut regions = vec![];
        for (ri, tb) in ps.kids.iter().filter(|k| k.name == "TextBlock").enumerate() {
            let b = rect(tb)?;
            let mut lines = vec![];
            for tl in tb.kids.iter().filter(|k| k.name == "TextLine") {
                let id = next.next().ok_or("fewer ids than TextLines")?.clone();
                let bbox = rect(tl)?;
                let polygon =
                    match find(tl, "Polygon").and_then(|p| p.get("POINTS").map(String::from)) {
                        Some(s) => s
                            .split_whitespace()
                            .map(|p| {
                                let (x, y) = p.split_once(',').ok_or("bad POINTS")?;
                                Ok([
                                    x.parse().map_err(|_| "bad POINTS")?,
                                    y.parse().map_err(|_| "bad POINTS")?,
                                ])
                            })
                            .collect::<Result<_, String>>()?,
                        None => vec![],
                    };
                let by = at(tl, "BASELINE")?;
                let mut words: Vec<Word> = vec![];
                for k in &tl.kids {
                    match k.name.as_str() {
                        "String" => {
                            let wc = k.get("WC").ok_or("String lacks WC")?;
                            let wc = if wc.contains(['.', 'e', 'E']) {
                                wc.parse().ok().and_then(Number::from_f64)
                            } else {
                                wc.parse::<i64>().ok().map(Number::from)
                            };
                            let r = rect(k)?;
                            words.push(Word {
                                text: k.get("CONTENT").unwrap_or_default().into(),
                                x: r.x,
                                y: r.y,
                                w: r.w,
                                h: r.h,
                                wc: wc.ok_or("bad WC")?,
                                chars: vec![],
                                x_end: None,
                                alternatives: vec![],
                            });
                        }
                        "SP" => {
                            if let Some(p) = words.last_mut() {
                                p.x_end = Some(at(k, "HPOS")?);
                            }
                        }
                        _ => {}
                    }
                }
                lines.push(Line {
                    text: raw.get(&id).cloned().unwrap_or_default(),
                    id,
                    order: lines.len() as u32,
                    baseline: vec![[bbox.x, by], [bbox.x + bbox.w, by]],
                    polygon,
                    bbox,
                    conf: 0.0,
                    words,
                    char_conf: vec![],
                    logits: None,
                });
            }
            let poly = vec![
                [b.x, b.y],
                [b.x + b.w, b.y],
                [b.x + b.w, b.y + b.h],
                [b.x, b.y + b.h],
            ];
            regions.push(Region {
                id: tb.get("ID").unwrap_or_default().into(),
                order: ri as u32,
                polygon: poly,
                bbox: b,
                lines,
            });
        }
        if next.next().is_some() {
            return Err("more ids than TextLines".into());
        }
        Ok(PeroPage {
            version: VERSION,
            page: PageInfo {
                id: text("fileName"),
                w,
                h,
                format: String::new(),
                truncated,
            },
            engine: Engine {
                creator: text("softwareCreator"),
                name: text("softwareName"),
                version: text("softwareVersion"),
                model: String::new(),
                processed_at: text("processingDateTime"),
                lm: None,
            },
            print_space: rect(&ps)?,
            alphabet: vec![],
            logits_unavailable: None,
            regions,
        })
    }

    /// `{line id: text}` of the lines with text.
    pub fn raw(&self) -> BTreeMap<String, String> {
        self.lines()
            .map(|l| (l.id.clone(), l.text.clone()))
            .collect()
    }
    /// Ids of the lines with text, in PERO's order.
    pub fn ids(&self) -> Vec<String> {
        self.lines().map(|l| l.id.clone()).collect()
    }
    pub fn truncated(&self) -> bool {
        self.page.truncated
    }
    pub fn size(&self) -> (u32, u32) {
        (self.page.w, self.page.h)
    }
    fn lines(&self) -> impl Iterator<Item = &Line> {
        self.regions
            .iter()
            .flat_map(|r| &r.lines)
            .filter(|l| !blank(l))
    }
}

fn descend<'a>(e: &'a El, name: &str) -> Option<&'a El> {
    e.kids.iter().find_map(|k| {
        if k.name == name {
            Some(k)
        } else {
            descend(k, name)
        }
    })
}

fn wc_text(n: &Number) -> String {
    match (n.as_i64(), n.as_f64()) {
        (Some(i), _) => i.to_string(),
        (None, Some(f)) if f.fract() == 0.0 => format!("{f:.1}"),
        (None, Some(f)) => f.to_string(),
        _ => n.to_string(),
    }
}

/// `_clamp_box` of the PERO service: the box inside the image, on every element that has HPOS and VPOS.
fn clamp_box(e: &mut El, w: i64, h: i64) {
    let g = |e: &El, k: &str| e.get(k).and_then(|v| v.parse::<i64>().ok());
    let (Some(x), Some(y)) = (g(e, "HPOS"), g(e, "VPOS")) else {
        return;
    };
    let (bw, bh) = (g(e, "WIDTH").unwrap_or(0), g(e, "HEIGHT").unwrap_or(0));
    let (x0, y0) = (x.clamp(0, w - 1), y.clamp(0, h - 1));
    let (x1, y1) = ((x + bw).max(x0).min(w), (y + bh).max(y0).min(h));
    e.set("HPOS", x0.to_string());
    e.set("VPOS", y0.to_string());
    e.set("WIDTH", (x1 - x0).to_string());
    e.set("HEIGHT", (y1 - y0).to_string());
}

fn el(name: &str, attrs: &[(&str, String)]) -> El {
    let mut e = El::new(name);
    e.attrs = attrs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    e
}

fn leaf(name: &str, text: &str) -> El {
    let mut e = El::new(name);
    e.text = text.into();
    e
}

fn with(mut e: El, kids: Vec<El>) -> El {
    e.kids = kids;
    e
}

/// lxml's `pretty_print`: two spaces per level, on elements that have children.
fn indent(e: &mut El, d: usize) {
    if e.kids.is_empty() {
        return;
    }
    let pad = format!("\n{}", "  ".repeat(d + 1));
    e.text = pad.clone();
    for k in &mut e.kids {
        indent(k, d + 1);
        k.tail = pad.clone();
    }
    if let Some(k) = e.kids.last_mut() {
        k.tail = format!("\n{}", "  ".repeat(d));
    }
}

fn box_attrs(r: &Rect) -> [(&'static str, String); 4] {
    [
        ("HEIGHT", r.h.to_string()),
        ("WIDTH", r.w.to_string()),
        ("VPOS", r.y.to_string()),
        ("HPOS", r.x.to_string()),
    ]
}

/// The ALTO v2 tree PERO's `to_altoxml` plus the service's `add_polygons` give for this page: ALTO v2 namespace, pretty printed, a `TextLine` only for a line with text,
/// the `Shape/Polygon` first in each line (no tail, as the service inserted it), every box clamped to the image, the single `BASELINE` the first baseline point's y.
pub fn pero_to_tree(p: &PeroPage) -> El {
    let (w, h) = (p.page.w as i64, p.page.h as i64);
    let ps = &p.print_space;
    let mut page = el(
        "Page",
        &[
            ("ID", format!("id_{}", p.page.id)),
            ("PHYSICAL_IMG_NR", "1".into()),
            ("HEIGHT", h.to_string()),
            ("WIDTH", w.to_string()),
        ],
    );
    let margin = |name: &str, hh: i64, ww: i64, v: i64, x: i64| {
        el(
            name,
            &[
                ("HEIGHT", hh.to_string()),
                ("WIDTH", ww.to_string()),
                ("VPOS", v.to_string()),
                ("HPOS", x.to_string()),
            ],
        )
    };
    page.kids = vec![
        margin("TopMargin", ps.y, w, 0, 0),
        margin("LeftMargin", h, ps.x, 0, 0),
        margin("RightMargin", h, w - (ps.x + ps.w), 0, ps.x + ps.w),
        margin("BottomMargin", h - (ps.y + ps.h), w, ps.y + ps.h, 0),
    ];
    let mut space = el("PrintSpace", &box_attrs(ps));
    for r in &p.regions {
        let mut block = el("TextBlock", &[("ID", r.id.clone())]);
        block
            .attrs
            .extend(box_attrs(&r.bbox).map(|(k, v)| (k.to_string(), v)));
        for l in r.lines.iter().filter(|l| !blank(l)) {
            let by = l
                .baseline
                .first()
                .map_or(l.bbox.y, |b| b[1])
                .clamp(0, h - 1);
            let mut tl = el(
                "TextLine",
                &[
                    ("BASELINE", by.to_string()),
                    ("VPOS", l.bbox.y.to_string()),
                    ("HPOS", l.bbox.x.to_string()),
                    ("HEIGHT", l.bbox.h.to_string()),
                    ("WIDTH", l.bbox.w.to_string()),
                ],
            );
            for (i, wd) in l.words.iter().enumerate() {
                if i > 0 {
                    let prev = &l.words[i - 1];
                    let mut sp = el(
                        "SP",
                        &[
                            ("WIDTH", "4".into()),
                            ("VPOS", prev.y.to_string()),
                            ("HPOS", prev.x_end.unwrap_or(prev.x + prev.w).to_string()),
                            ("HEIGHT", "0".into()),
                        ],
                    );
                    clamp_box(&mut sp, w, h);
                    tl.kids.push(sp);
                }
                let mut s = el(
                    "String",
                    &[
                        ("CONTENT", wd.text.clone()),
                        ("HEIGHT", wd.h.to_string()),
                        ("WIDTH", wd.w.to_string()),
                        ("VPOS", wd.y.to_string()),
                        ("HPOS", wd.x.to_string()),
                        ("WC", wc_text(&wd.wc)),
                    ],
                );
                for a in &wd.alternatives {
                    let mut alt = el("ALTERNATIVE", &[("PURPOSE", a.purpose.clone())]);
                    alt.text = a.text.clone();
                    s.kids.push(alt);
                }
                tl.kids.push(s);
            }
            clamp_box(&mut tl, w, h);
            block.kids.push(tl);
        }
        clamp_box(&mut block, w, h);
        space.kids.push(block);
    }
    clamp_box(&mut space, w, h);
    page.kids.iter_mut().for_each(|m| clamp_box(m, w, h));
    page.kids.push(space);

    let e = &p.engine;
    let software = with(
        El::new("processingSoftware"),
        vec![
            leaf("softwareCreator", &e.creator),
            leaf("softwareName", &e.name),
            leaf("softwareVersion", &e.version),
        ],
    );
    let mut ocr = el("OCRProcessing", &[("ID", "IdOcr".into())]);
    ocr.kids = vec![with(
        El::new("ocrProcessingStep"),
        [leaf("processingDateTime", &e.processed_at)]
            .into_iter()
            .chain(e.lm.as_ref().map(|lm| {
                leaf(
                    "processingStepSettings",
                    &format!("line text: CTC prefix beam search on the recognition matrix with the character LM {lm}"),
                )
            }))
            .chain([software])
            .collect(),
    )];
    let description = with(
        El::new("Description"),
        vec![
            leaf("MeasurementUnit", "pixel"),
            with(
                El::new("sourceImageInformation"),
                vec![leaf("fileName", &p.page.id)],
            ),
            ocr,
        ],
    );
    let mut root = el(
        "alto",
        &[
            ("xmlns:xlink", "http://www.w3.org/1999/xlink".into()),
            (
                "xmlns:xsi",
                "http://www.w3.org/2001/XMLSchema-instance".into(),
            ),
            ("xmlns", "http://www.loc.gov/standards/alto/ns-v2#".into()),
        ],
    );
    root.kids = vec![description, with(El::new("Layout"), vec![page])];
    indent(&mut root, 0);
    // the service inserts each Shape after the pretty print: first child, no tail
    let mut shapes = p
        .regions
        .iter()
        .flat_map(|r| r.lines.iter().filter(|l| !blank(l)))
        .map(|l| {
            let pts: Vec<String> = l.polygon.iter().map(|[x, y]| format!("{x},{y}")).collect();
            with(
                El::new("Shape"),
                vec![el("Polygon", &[("POINTS", pts.join(" "))])],
            )
        });
    fn put(e: &mut El, shapes: &mut impl Iterator<Item = El>) {
        if e.name == "TextLine"
            && let Some(s) = shapes.next()
        {
            e.kids.insert(0, s);
        }
        e.kids.iter_mut().for_each(|k| put(k, shapes));
    }
    put(&mut root, &mut shapes);
    root
}
