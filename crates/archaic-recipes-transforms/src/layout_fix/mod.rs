//! Port of the BNE runner's `layout_fix.fix_page_file` plus `layout_cleanup.cleanup` (printAIc passes, services/passes/bne): relabel
//! `content` blocks, split lines that cross a column gutter, give orphan lines a block (tier 2: PP-DocLayout on a crop, else tier 1:
//! extend the block above or add a synthetic one), then retype facing-page strips and merge fragmented synthetic lists.
//! The tree is the lxml-faithful `El` of `alto_merge`, so the output serialises like the Python oracle.
use crate::TransformError;
use crate::alto_merge::{El, find_mut, parse, round_even, ser};
use image::{DynamicImage, RgbImage};
use std::collections::BTreeMap;

mod cleanup;
mod gutter;
mod orphans;
mod relabel;

/// One PP-DocLayout region of a crop (f64: the service's JSON numbers, as Python reads them).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Region {
    pub label: String,
    #[serde(default)]
    pub score: f64,
    pub bbox: [f64; 4],
}

/// The tier-2 layout service. `origin` is the crop's top-left corner in page pixels (the HTTP client ignores it; the replay client checks it).
pub trait LayoutClient: Send + Sync {
    fn regions(&self, crop: &DynamicImage, origin: (u32, u32)) -> Result<Vec<Region>, String>;
}

/// `layout_fix.DEFAULTS` (+ `cleanup`, the `getattr(P, 'cleanup', True)` switch). `min_side_px` and `gap_h` are unread by the Python too.
#[derive(Debug, Clone)]
pub struct LayoutFixParams {
    pub content_type: String,
    pub t2_label_map: Vec<(String, String)>,
    pub col_evidence: u32,
    pub min_side_frac: f64,
    pub edge_win: f64,
    pub cluster_gap: f64,
    pub cluster_xov: f64,
    pub t2_margin: f64,
    pub t2_min_px: f64,
    pub t2_cover: f64,
    pub extend_types: Vec<String>,
    pub ext_xov: f64,
    pub ext_gap: f64,
    pub ext_hratio: (f64, f64),
    pub title_frac: f64,
    pub band_frac: f64,
    pub num_band_frac: f64,
    pub cleanup: bool,
}

impl Default for LayoutFixParams {
    fn default() -> Self {
        LayoutFixParams {
            content_type: "reference_content".into(),
            t2_label_map: vec![("content".into(), "text".into())],
            col_evidence: 3,
            min_side_frac: 0.2,
            edge_win: 2.0,
            cluster_gap: 1.5,
            cluster_xov: 0.3,
            t2_margin: 1.0,
            t2_min_px: 40.0,
            t2_cover: 0.5,
            extend_types: vec!["text".into()],
            ext_xov: 0.7,
            ext_gap: 1.5,
            ext_hratio: (0.75, 1.33),
            title_frac: 0.5,
            band_frac: 0.08,
            num_band_frac: 0.12,
            cleanup: true,
        }
    }
}

impl LayoutFixParams {
    /// `layout_fix.params(**kw)`: the Python's override keys (null or `{}` = defaults). An unknown key is an error, where Python's `params()` would
    /// silently accept it.
    pub fn from_json(j: &serde_json::Value) -> Result<Self, String> {
        use serde_json::Value as J;
        let mut p = Self::default();
        let Some(m) = j.as_object() else {
            return if j.is_null() {
                Ok(p)
            } else {
                Err("layout_fix params must be an object".into())
            };
        };
        let num = |k: &str, v: &J| {
            v.as_f64()
                .ok_or(format!("layout_fix param `{k}` must be a number"))
        };
        let strs = |k: &str, v: &J| -> Result<Vec<String>, String> {
            v.as_array()
                .and_then(|a| a.iter().map(|s| s.as_str().map(String::from)).collect())
                .ok_or(format!("layout_fix param `{k}` must be a list of strings"))
        };
        for (k, v) in m {
            match k.as_str() {
                "content_type" => {
                    p.content_type = v.as_str().ok_or("`content_type` must be a string")?.into()
                }
                "t2_label_map" => {
                    p.t2_label_map = v
                        .as_object()
                        .and_then(|o| {
                            o.iter()
                                .map(|(a, b)| Some((a.clone(), b.as_str()?.to_string())))
                                .collect()
                        })
                        .ok_or("`t2_label_map` must be an object of strings")?
                }
                "col_evidence" => {
                    p.col_evidence = v
                        .as_u64()
                        .ok_or("`col_evidence` must be a non-negative integer")?
                        as u32
                }
                "min_side_frac" => p.min_side_frac = num(k, v)?,
                "edge_win" => p.edge_win = num(k, v)?,
                "cluster_gap" => p.cluster_gap = num(k, v)?,
                "cluster_xov" => p.cluster_xov = num(k, v)?,
                "t2_margin" => p.t2_margin = num(k, v)?,
                "t2_min_px" => p.t2_min_px = num(k, v)?,
                "t2_cover" => p.t2_cover = num(k, v)?,
                "extend_types" => p.extend_types = strs(k, v)?,
                "ext_xov" => p.ext_xov = num(k, v)?,
                "ext_gap" => p.ext_gap = num(k, v)?,
                "ext_hratio" => {
                    let a = v
                        .as_array()
                        .filter(|a| a.len() == 2)
                        .ok_or("`ext_hratio` must be [lo, hi]")?;
                    p.ext_hratio = (num(k, &a[0])?, num(k, &a[1])?);
                }
                "title_frac" => p.title_frac = num(k, v)?,
                "band_frac" => p.band_frac = num(k, v)?,
                "num_band_frac" => p.num_band_frac = num(k, v)?,
                "cleanup" => p.cleanup = v.as_bool().ok_or("`cleanup` must be a boolean")?,
                // in Python's DEFAULTS but read by nothing
                "min_side_px" | "gap_h" => {}
                _ => return Err(format!("unknown layout_fix param `{k}`")),
            }
        }
        Ok(p)
    }
}

/// Python's returned counters (`tier2_label:<label>` keys included).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct LayoutFixStats {
    pub counts: BTreeMap<String, u64>,
}

pub(crate) type Counts = BTreeMap<String, u64>;

pub(crate) fn bump(c: &mut Counts, k: &str, n: u64) {
    *c.entry(k.to_string()).or_insert(0) += n;
}

/// The parts of `fix_page_file`, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Relabel,
    Gutter,
    Orphans,
    Cleanup,
}

// ---------------------------------------------------------------- shared helpers (layout_fix.py's private functions)

/// `float(e.get(k) or 0)`. shortcut: an unparsable number reads as 0 where Python raises; ALTO from our own merge has none.
pub(crate) fn fnum(e: &El, k: &str) -> f64 {
    e.get(k).and_then(|s| s.trim().parse().ok()).unwrap_or(0.0)
}

pub(crate) type Box4 = [f64; 4];

pub(crate) fn xyxy(e: &El) -> Box4 {
    let (x, y, w, h) = (
        fnum(e, "HPOS"),
        fnum(e, "VPOS"),
        fnum(e, "WIDTH"),
        fnum(e, "HEIGHT"),
    );
    [x, y, x + w, y + h]
}

pub(crate) fn xov(a: &Box4, b: &Box4) -> f64 {
    (a[2].min(b[2]) - a[0].max(b[0])).max(0.0)
}

pub(crate) fn text_lines(e: &El) -> impl Iterator<Item = &El> {
    e.kids.iter().filter(|k| k.name == "TextLine")
}

pub(crate) fn line_text(tl: &El) -> String {
    tl.kids
        .iter()
        .filter(|s| s.name == "String")
        .map(|s| s.get("CONTENT").unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Python `str(int(round(v)))`.
pub(crate) fn int_str(v: f64) -> String {
    format!("{}", round_even(v) as i64)
}

/// `_refit`: recompute a TextLine/TextBlock box from its String / TextLine children.
pub(crate) fn refit(el: &mut El) {
    let xs: Vec<Box4> = el
        .kids
        .iter()
        .filter(|c| c.name == "String" || c.name == "TextLine")
        .map(xyxy)
        .collect();
    if xs.is_empty() {
        return;
    }
    let f = |g: fn(f64, f64) -> f64, i: usize| xs.iter().map(|a| a[i]).reduce(g).unwrap();
    let (x0, y0, x1, y1) = (
        f(f64::min, 0),
        f(f64::min, 1),
        f(f64::max, 2),
        f(f64::max, 3),
    );
    for (k, v) in [
        ("HPOS", x0),
        ("VPOS", y0),
        ("WIDTH", x1 - x0),
        ("HEIGHT", y1 - y0),
    ] {
        el.set(k, int_str(v));
    }
}

/// `_tag`: the provenance OtherTag `SYN_<rule>` under the root's Tags (created before Layout when missing); returns its id.
pub(crate) fn tag(root: &mut El, rule: &str) -> String {
    let tid = format!("SYN_{rule}");
    if !root.kids.iter().any(|e| e.name == "Tags") {
        let i = root
            .kids
            .iter()
            .position(|e| e.name == "Layout")
            .unwrap_or(root.kids.len());
        root.kids.insert(i, El::new("Tags"));
    }
    let tags = root.kids.iter_mut().find(|e| e.name == "Tags").unwrap();
    if !tags.kids.iter().any(|e| e.get("ID") == Some(&tid)) {
        let mut t = El::new("OtherTag");
        t.set("ID", tid.clone());
        t.set("TYPE", "layout_fix");
        t.set("LABEL", rule);
        t.set(
            "DESCRIPTION",
            format!("synthetic layout (layout_fix.py): {rule}"),
        );
        tags.kids.push(t);
    }
    tid
}

pub(crate) fn ps_of(root: &mut El) -> Result<&mut El, TransformError> {
    find_mut(root, "PrintSpace").ok_or_else(|| TransformError::Input("no PrintSpace".into()))
}

/// A block's TYPE when set and non-empty (Python truthiness of `b.get('TYPE')`).
pub(crate) fn type_of(b: &El) -> Option<&str> {
    b.get("TYPE").filter(|t| !t.is_empty())
}

/// The page as 8-bit grey, `Image.convert('L')` of the RGB page: PIL's L = (19595 R + 38470 G + 7471 B + 0x8000) >> 16.
pub(crate) struct Gray {
    pub w: usize,
    pub h: usize,
    px: Vec<u8>,
}

impl Gray {
    fn new(rgb: &RgbImage) -> Self {
        let px = rgb
            .pixels()
            .map(|p| {
                ((u32::from(p[0]) * 19595
                    + u32::from(p[1]) * 38470
                    + u32::from(p[2]) * 7471
                    + 0x8000)
                    >> 16) as u8
            })
            .collect();
        Gray {
            w: rgb.width() as usize,
            h: rgb.height() as usize,
            px,
        }
    }
    /// Pixels outside the image read 0, as PIL pads a crop that overhangs the page.
    pub fn at(&self, x: i64, y: i64) -> u8 {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            0
        } else {
            self.px[y as usize * self.w + x as usize]
        }
    }
}

/// PIL `image.crop((x0, y0, x1, y1))`, black where the box overhangs.
fn crop(rgb: &RgbImage, b: [i64; 4]) -> RgbImage {
    let (w, h) = ((b[2] - b[0]).max(1) as u32, (b[3] - b[1]).max(1) as u32);
    RgbImage::from_fn(w, h, |x, y| {
        let (sx, sy) = (b[0] + i64::from(x), b[1] + i64::from(y));
        if sx < 0 || sy < 0 || sx >= i64::from(rgb.width()) || sy >= i64::from(rgb.height()) {
            image::Rgb([0, 0, 0])
        } else {
            *rgb.get_pixel(sx as u32, sy as u32)
        }
    })
}

pub(crate) struct Page<'a> {
    pub rgb: &'a RgbImage,
    pub gray: &'a Gray,
}

impl Page<'_> {
    pub(crate) fn crop(&self, b: [i64; 4]) -> DynamicImage {
        DynamicImage::ImageRgb8(crop(self.rgb, b))
    }
}

fn run(
    alto: &str,
    image: &DynamicImage,
    layout: Option<&dyn LayoutClient>,
    p: &LayoutFixParams,
    stop: Option<Part>,
) -> Result<(El, LayoutFixStats, Vec<String>), TransformError> {
    let mut root = parse(alto)?;
    let (w, h) = {
        let pg =
            find_mut(&mut root, "Page").ok_or_else(|| TransformError::Input("no Page".into()))?;
        (fnum(pg, "WIDTH"), fnum(pg, "HEIGHT"))
    };
    let rgb = image.to_rgb8();
    let gray = Gray::new(&rgb);
    let page = Page {
        rgb: &rgb,
        gray: &gray,
    };
    let mut counts = Counts::new();
    let rc = relabel::relabel_content(&mut root, p);
    if stop == Some(Part::Relabel) {
        return Ok((root, LayoutFixStats::default(), vec![]));
    }
    let (s, halves) = gutter::split_gutter_lines(&mut root, p, page.gray)?;
    if stop == Some(Part::Gutter) {
        return Ok((root, LayoutFixStats::default(), halves));
    }
    let o = orphans::fix_orphans(&mut root, w, h, p, &page, layout)?;
    if stop == Some(Part::Orphans) {
        return Ok((root, LayoutFixStats::default(), halves));
    }
    let cl = if p.cleanup {
        cleanup::cleanup(&mut root, w, h, Some(page.gray))?
    } else {
        Counts::new()
    };
    // Python merges the four dicts (later wins, no overlapping keys), then adds the page counters.
    for part in [&s, &o, &rc, &cl] {
        for (k, v) in part {
            counts.insert(k.clone(), *v);
        }
    }
    counts.entry("content_relabelled".into()).or_insert(0);
    bump(&mut counts, "pages", 1);
    bump(
        &mut counts,
        "pages_with_orphans",
        u64::from(o.get("orphan_lines").copied().unwrap_or(0) > 0),
    );
    Ok((root, LayoutFixStats { counts }, halves))
}

fn to_xml(root: &El) -> String {
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
    ser(root, &mut out);
    out
}

/// `fix_page_file` + `layout_cleanup.cleanup`: -> (ALTO, counters, ids of the split halves).
pub fn layout_fix(
    alto: &str,
    image: &DynamicImage,
    layout: Option<&dyn LayoutClient>,
    p: &LayoutFixParams,
) -> Result<(String, LayoutFixStats, Vec<String>), TransformError> {
    let (root, stats, halves) = run(alto, image, layout, p, None)?;
    Ok((to_xml(&root), stats, halves))
}

/// The ALTO after `part` (the intermediate oracle dumps).
pub fn layout_fix_until(
    alto: &str,
    image: &DynamicImage,
    layout: Option<&dyn LayoutClient>,
    p: &LayoutFixParams,
    part: Part,
) -> Result<String, TransformError> {
    Ok(to_xml(&run(alto, image, layout, p, Some(part))?.0))
}
