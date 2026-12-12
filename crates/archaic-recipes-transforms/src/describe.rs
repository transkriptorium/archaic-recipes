//! Port of the BNE `describe` pass (`describe_shard.py`, one page, prompt `illus-desc-v1`): every `<Illustration>` is cropped from the page image
//! and sent to Qwen twice, once for a description (with the page text, nearest lines first, and the caption) and once for any lettering in
//! the crop; the description is then checked by the grounding filter (`describe_grounding`, v2). The ALTO is returned unchanged; the records
//! are what the recipe calls `extra.descriptions`.
//! shortcut: the research modes (`ZONES`, `DESC_WC`, `RESCORE`, `REFLAG`, `DESC_LANGS`, `PAGES_ONLY`) are not ported and `from_json` rejects
//! the keys that would select them; the process env knobs are not read.
use crate::TransformError;
use crate::alto_merge::{El, parse};
use crate::chat::{ChatClient, ChatRequest, Content, Msg, Part, Role};
use crate::describe_grounding::{date_es, ground2};
use crate::pil::{Filter, crop_clamped, resize};
use crate::read_lines::{py_isalnum, split_ws, strip};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use std::time::Instant;

pub const MODEL: &str = "Qwen/Qwen3-VL-8B-Instruct";
const PROMPT_VERSION: &str = "illus-desc-v1";
const LT_PROMPT: &str =
    "transcribe any lettering visible in this image; output only the text, or nothing";

#[derive(Debug, Clone)]
pub struct DescribeParams {
    pub model: String,
    /// The model snapshot the records name (the Python reads it from the HF cache).
    pub model_revision: Option<String>,
    /// Context length the crop is fitted to: a crop over `(max_len - 4096) * 1024` pixels is downscaled and flagged.
    pub max_len: usize,
    /// Characters of page text given to the model.
    pub ctx_cap: usize,
    /// RFC 3339 `generated_at` of the records; the clock when absent.
    pub now: Option<String>,
}

impl Default for DescribeParams {
    fn default() -> Self {
        DescribeParams {
            model: MODEL.into(),
            model_revision: None,
            max_len: 49152,
            ctx_cap: 6000,
            now: None,
        }
    }
}

impl DescribeParams {
    /// `model` (only the one the transport speaks), `model_revision`, `max_len` (`DESC_MAX_LEN`), `ctx_cap`, `now`. Anything else (`zones`, `desc_wc`,
    /// `rescore`, `reflag`, `desc_langs`, ...) is an error.
    pub fn from_json(j: &Value) -> Result<Self, String> {
        let mut p = Self::default();
        let Some(m) = j.as_object() else {
            return if j.is_null() {
                Ok(p)
            } else {
                Err("describe params must be an object".into())
            };
        };
        let size = |k: &str, v: &Value| {
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or(format!("describe param `{k}` must be a whole number"))
        };
        for (k, v) in m {
            let text = || {
                v.as_str()
                    .map(String::from)
                    .ok_or(format!("`{k}` must be a string"))
            };
            match k.as_str() {
                "model" if v == MODEL => {}
                "model" => return Err(format!("describe supports only the model {MODEL}")),
                "model_revision" => p.model_revision = Some(text()?),
                "now" => p.now = Some(text()?),
                "max_len" => {
                    p.max_len = size(k, v)?;
                    if p.max_len <= 4096 {
                        return Err("`max_len` must exceed 4096".into());
                    }
                }
                "ctx_cap" => p.ctx_cap = size(k, v)?,
                _ => return Err(format!("unknown describe param `{k}` (not ported)")),
            }
        }
        Ok(p)
    }
}

fn local(n: &str) -> &str {
    n.rsplit(':').next().unwrap_or(n)
}

/// `[x0, y0, x1, y1]` of an element, each corner built from `int(float(attr))` as the Python does.
fn bbox(e: &El) -> Result<[i64; 4], TransformError> {
    let n = |k: &str| {
        e.get(k)
            .and_then(|v| v.trim().parse::<f64>().ok())
            // 2^29 keeps every sum and square of the box arithmetic in i64
            .filter(|f| f.abs() < f64::from(1 << 29))
            .map(|f| f as i64)
            .ok_or_else(|| TransformError::Input(format!("{} lacks a numeric {k}", e.name)))
    };
    let (x, y) = (n("HPOS")?, n("VPOS")?);
    Ok([x, y, x + n("WIDTH")?, y + n("HEIGHT")?])
}

fn gap(a: [i64; 4], b: [i64; 4]) -> f64 {
    let dx = 0.max(a[0].max(b[0]) - a[2].min(b[2]));
    let dy = 0.max(a[1].max(b[1]) - a[3].min(b[3]));
    ((dx * dx + dy * dy) as f64).powf(0.5)
}

struct Line {
    text: String,
    bbox: [i64; 4],
}

struct Fig {
    text: String,
    bbox: [i64; 4],
}

struct Ill {
    id: Option<String>,
    label: Option<String>,
    bbox: [i64; 4],
}

#[derive(Default)]
struct Page {
    lines: Vec<Line>,
    figt: Vec<Fig>,
    ills: Vec<Ill>,
}

fn walk(e: &El, pg: &mut Page) -> Result<(), TransformError> {
    match local(&e.name) {
        "Illustration" => pg.ills.push(Ill {
            id: e.get("ID").map(String::from),
            label: e.get("TYPE").map(String::from),
            bbox: bbox(e)?,
        }),
        // a strip of the facing page is not this page's context
        "TextBlock" if e.get("TYPE") != Some("neighbour_page") => {
            let first = pg.lines.len();
            for tl in e.kids.iter().filter(|k| local(&k.name) == "TextLine") {
                let text = tl
                    .kids
                    .iter()
                    .filter(|s| local(&s.name) == "String")
                    .map(|s| s.get("CONTENT").unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(" ");
                bbox(e)?; // the block's box is read with every line, as the Python builds it
                pg.lines.push(Line {
                    text,
                    bbox: bbox(tl)?,
                });
            }
            if e.get("TYPE") == Some("figure_title") && pg.lines.len() > first {
                let text = pg.lines[first..]
                    .iter()
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                pg.figt.push(Fig {
                    text,
                    bbox: bbox(e)?,
                });
            }
        }
        _ => {}
    }
    e.kids.iter().try_for_each(|k| walk(k, pg))
}

/// `clean_lt`: the lettering reply as one line of text, or None when the model said there is none.
fn clean_lt(t: &str) -> Option<String> {
    static NONE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(no|not any|without)\b.{0,30}\b(lettering|text|letters|writing)\b")
            .unwrap()
    });
    let t = split_ws(t).join(" ");
    // runs of one character longer than 20 are cut to 20
    let mut cut = String::new();
    let (mut prev, mut n) = (None, 0);
    for c in t.chars() {
        n = if prev == Some(c) { n + 1 } else { 1 };
        prev = Some(c);
        if n <= 20 {
            cut.push(c);
        }
    }
    let t = cut;
    if t.is_empty() || t.chars().filter(|&c| py_isalnum(c)).count() < 2 {
        return None;
    }
    let bare = t
        .trim_matches(|c| " .,-\u{2014}\"'".contains(c))
        .to_lowercase();
    (NONE.find(&t).is_none() && !["nothing", "none", "nada", "n/a"].contains(&bare.as_str()))
        .then_some(t)
}

/// The crop, downscaled (Lanczos) and flagged when it passes `max_px`.
fn fit(c: image::RgbImage, max_px: u64) -> Result<(image::RgbImage, bool), TransformError> {
    let (w, h) = (u64::from(c.width()), u64::from(c.height()));
    if w * h <= max_px {
        return Ok((c, false));
    }
    let f = (max_px as f64 / (w * h) as f64).powf(0.5);
    let side = |n: u64| ((n as f64 * f) as u32).max(1);
    resize(&c, side(w), side(h), Filter::Lanczos)
        .map(|r| (r, true))
        .ok_or_else(|| TransformError::Input("cannot downscale the crop".into()))
}

/// `%Y-%m-%dT%H:%M:%S` in UTC (Hinnant's civil-from-days).
pub fn format_utc(t: u64) -> String {
    let t = t as i64;
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn now_rfc3339() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{}+00:00", format_utc(t))
}

struct Job {
    ill: Ill,
    cap: Option<String>,
    ctx: String,
    prompt: String,
    crop: image::RgbImage,
    downscaled: bool,
}

fn user(crop: image::RgbImage, text: String, max_tokens: u32) -> ChatRequest {
    ChatRequest {
        messages: vec![Msg {
            role: Role::User,
            content: Content::Parts(vec![Part::Image(crop), Part::Text(text)]),
        }],
        max_tokens,
        regex: None,
    }
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Describes the illustrations of one page. Returns the ALTO (unchanged), the records and the stats of the pass. `page_id` is the page key
/// (`<theme>__<uuid>__pNNNN`): its first part is the title the prompt names, and the date is empty, as for the Python's images mode.
pub fn describe(
    alto: &str,
    image: crate::PageImage,
    page_id: &str,
    chat: &dyn ChatClient,
    p: &DescribeParams,
) -> Result<(String, Vec<Value>, Value), TransformError> {
    let max_px = (p.max_len as u64).saturating_sub(4096) * 1024;
    let mut pg = Page::default();
    walk(&parse(alto)?, &mut pg)?;
    // the service's key: a file name, so anything but [A-Za-z0-9._-] becomes `_`
    if page_id.contains("..") {
        return Err(TransformError::Input("bad page key".into()));
    }
    let key: String = page_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let key = if key.is_empty() { "page".into() } else { key };
    let titulo = key.split("__").next().unwrap_or("").to_string();
    let full = pg
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let mut jobs: Vec<Job> = vec![];
    let mut im = None;
    for il in std::mem::take(&mut pg.ills) {
        let b = il.bbox;
        let rh = (b[3] - b[1]) as f64;
        let cap = pg
            .figt
            .iter()
            .fold(None::<&Fig>, |best, f| match best {
                Some(x) if gap(x.bbox, b) <= gap(f.bbox, b) => Some(x),
                _ => Some(f),
            })
            .filter(|f| gap(f.bbox, b) <= f64::max(150.0, 0.5 * rh) && !strip(&f.text).is_empty())
            .map(|f| strip(&f.text).to_string());
        let mut near: Vec<&Line> = pg
            .lines
            .iter()
            .filter(|l| b[2].min(l.bbox[2]) - b[0].max(l.bbox[0]) > 0 && gap(l.bbox, b) <= rh)
            .collect();
        near.sort_by(|x, y| gap(x.bbox, b).total_cmp(&gap(y.bbox, b)));
        let mut txt = near
            .iter()
            .copied()
            .chain(
                pg.lines
                    .iter()
                    .filter(|l| !near.iter().any(|n| std::ptr::eq(*n, *l))),
            )
            .filter(|l| !strip(&l.text).is_empty())
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if txt.chars().count() > p.ctx_cap {
            let cut: String = txt.chars().take(p.ctx_cap).collect();
            txt = format!(
                "{} …",
                cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a)
            );
        }
        let im = match &mut im {
            Some(i) => i,
            None => im.insert(image()?.to_rgb8()),
        };
        let big = |v: i64| v.unsigned_abs() > 1 << 20;
        let c = if big(b[2] - b[0]) || big(b[3] - b[1]) {
            None // Pillow would fail to allocate such a crop
        } else {
            crop_clamped(im, b[0], b[1], b[2], b[3])
        }
        .filter(|c| c.width() > 0 && c.height() > 0)
        .ok_or_else(|| TransformError::Input(format!("cannot crop the illustration at {b:?}")))?;
        let (crop, downscaled) = fit(c, max_px)?;
        let pie = cap.as_ref().map_or(String::new(), |c| {
            format!("Pie de la ilustración: «{c}».\n")
        });
        let prompt = format!(
            "Esta es una ilustración de una página de «{titulo}», .\n{pie}Texto de la página (primero el texto más cercano a la ilustración, luego el resto en orden de lectura): «{txt}»\n\
Describe la ilustración en 2–4 frases en español, relacionándola con el texto de la página: qué representa, a qué artículo o anuncio acompaña, y qué personas, lugares u objetos nombrados en el texto aparecen. Describe solo lo que se ve en la imagen y lo que afirman el pie o el texto de la página. No inventes datos: si un nombre, una fecha o un lugar no se puede saber por la imagen, el pie o el texto, escribe «no se puede determinar»."
        );
        jobs.push(Job {
            ill: il,
            cap,
            ctx: txt,
            prompt,
            crop,
            downscaled,
        });
    }
    let mut stats = Map::new();
    let n_pages = usize::from(!jobs.is_empty());
    stats.extend([
        ("pages_with_illustrations".into(), json!(n_pages)),
        ("regions".into(), json!(jobs.len())),
        ("model".into(), json!(p.model)),
        ("model_revision".into(), json!(p.model_revision)),
        ("prompt_version".into(), json!(PROMPT_VERSION)),
        ("grounding_version".into(), json!(2)),
        ("reflag".into(), json!(false)),
    ]);
    let mut records = vec![];
    if !jobs.is_empty() {
        let fail = |e: String| TransformError::Input(format!("vLLM service request failed: {e}"));
        let t = Instant::now();
        let reqs: Vec<_> = jobs
            .iter()
            .map(|j| user(j.crop.clone(), j.prompt.clone(), 400))
            .collect();
        let outs = chat.chat_many(&reqs);
        let wall = t.elapsed().as_secs_f64();
        let t = Instant::now();
        let reqs: Vec<_> = jobs
            .iter()
            .map(|j| user(j.crop.clone(), LT_PROMPT.into(), 128))
            .collect();
        let lts = chat.chat_many(&reqs);
        let wall_lt = t.elapsed().as_secs_f64();
        let per = (wall + wall_lt) / jobs.len() as f64;
        let now = p.now.clone().unwrap_or_else(now_rfc3339);
        let mut flagged = 0;
        for ((j, o), lt) in jobs.iter().zip(outs).zip(lts) {
            let (o, lt) = (o.map_err(fail)?, lt.map_err(fail)?);
            let rt = clean_lt(&lt.text);
            let d = strip(&o.text).to_string();
            let src = [
                titulo.as_str(),
                "",
                &date_es(""),
                j.cap.as_deref().unwrap_or(""),
                &full,
                rt.as_deref().unwrap_or(""),
            ]
            .join(" ");
            let (ung, imp) = ground2(&d, &src);
            flagged += usize::from(!ung.is_empty());
            let mut rec = json!({
                "page_key": key, "region_id": j.ill.id, "bbox": j.ill.bbox, "structure_type": j.ill.label,
                "description_es": d, "caption": j.cap, "context_chars": j.ctx.chars().count(),
                "model": p.model, "model_revision": p.model_revision, "prompt_version": PROMPT_VERSION,
                "generated_at": now, "seconds": round3(per), "tokens_in": o.prompt_tokens, "tokens_out": o.token_ids.len(),
                "ungrounded": ung, "impossible_dates": imp, "region_text": rt, "grounding_version": 2,
            });
            if j.downscaled {
                rec["downscaled"] = json!(true);
            }
            records.push(rec);
        }
        let n = jobs.len();
        stats.extend([
            (
                "wall_s".into(),
                json!(((wall + wall_lt) * 10.0).round() / 10.0),
            ),
            (
                "region_text_wall_s".into(),
                json!((wall_lt * 10.0).round() / 10.0),
            ),
            ("s_per_region".into(), json!(round3(per))),
            ("flagged".into(), json!(flagged)),
            (
                "flagged_rate".into(),
                json!((flagged as f64 / n as f64 * 1e4).round() / 1e4),
            ),
        ]);
    }
    stats.extend([
        ("zones".into(), json!(false)),
        ("min_zone_chars".into(), Value::Null),
        ("regions_zoned".into(), json!(0)),
        ("regions_zone_fallback".into(), json!(0)),
        ("zones_only".into(), json!(false)),
        (
            "regions_downscaled".into(),
            json!(jobs.iter().filter(|j| j.downscaled).count()),
        ),
        ("max_pixels".into(), json!(max_px)),
        ("max_model_len".into(), json!(p.max_len)),
    ]);
    Ok((alto.to_string(), records, Value::Object(stats)))
}
