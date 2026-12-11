//! Port of the BNE `watermark` pass: library stamp lines (`Biblioteca Nacional de Espana`, `(c) Biblioteca`, a clipped stamp in the
//! bottom 5%) move into their own `TextBlock TYPE="stamp"`. ALTO only, no model call. A bare `Biblioteca` without (c) is a heading and stays text.
//! shortcut: the classifier uses `regex`, whose `\s` and `\w` differ from Python's `re` only on exotic characters (U+001C..1F, marks); upgrade to fancy-regex if a corpus shows one.
use crate::TransformError;
use crate::alto_merge::{El, parse, ser};
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    A,
    B,
    A2,
    Bare,
}

static RE_A: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(©|\(c\))?\s*Biblioteca\s+Nacional(\s+de\s+Espa\w*)?\.?\s*$").unwrap()
});
static RE_B: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*(©|\(c\))\s*Biblioteca\.?\s*$").unwrap());
static RE_A2: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(©|\(c\))?\s*Biblioteca(\s+N\w*(\s+de(\s+E\w*)?)?)?\.?\s*$").unwrap()
});
static RE_BARE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*Biblioteca\.?\s*$").unwrap());
const BOTTOM: f64 = 0.95;

/// `y_centre` is the line's polygon centre over the page height; `None` (unknown) never matches the clipped stamp.
pub fn classify(text: &str, y_centre: Option<f64>) -> Option<Class> {
    let t: String = text
        .nfkd()
        .filter(|&c| canonical_combining_class(c) == 0)
        .collect();
    if RE_A.is_match(&t) {
        Some(Class::A)
    } else if RE_B.is_match(&t) {
        Some(Class::B)
    } else if y_centre.is_some_and(|y| y >= BOTTOM) && RE_A2.is_match(&t) {
        Some(Class::A2)
    } else if RE_BARE.is_match(&t) {
        Some(Class::Bare)
    } else {
        None
    }
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Example {
    pub page: String,
    pub text: String,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct BareExample {
    pub page: String,
    pub text: String,
    pub bottom10: bool,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct WatermarkStats {
    pub pages: u32,
    pub watermark_lines: u32,
    #[serde(rename = "hits_A")]
    pub hits_a: u32,
    #[serde(rename = "hits_B")]
    pub hits_b: u32,
    #[serde(rename = "hits_A2")]
    pub hits_a2: u32,
    pub watermark_splits: u32,
    pub already_stamp: u32,
    pub blocks_removed: u32,
    pub bare_biblioteca_text: u32,
    pub bare_biblioteca_bottom10: u32,
    #[serde(rename = "examples_A")]
    pub examples_a: Vec<Example>,
    #[serde(rename = "examples_B")]
    pub examples_b: Vec<Example>,
    #[serde(rename = "examples_A2")]
    pub examples_a2: Vec<Example>,
    pub examples_bare: Vec<BareExample>,
}

fn num(e: &El, k: &str) -> Result<f64, TransformError> {
    e.get(k)
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| TransformError::Input(format!("{} lacks a number in {k}", e.name)))
}

fn polygon(tl: &El) -> Option<&El> {
    tl.kids
        .iter()
        .find(|k| k.name == "Shape")?
        .kids
        .iter()
        .find(|k| k.name == "Polygon")
}

fn y_centre(tl: &El, ph: f64) -> Result<f64, TransformError> {
    let Some(pe) = polygon(tl) else {
        return Ok((num(tl, "VPOS")? + num(tl, "HEIGHT")? / 2.0) / ph);
    };
    let ys = pe
        .get("POINTS")
        .unwrap_or("")
        .split_whitespace()
        .map(|p| {
            p.split(',')
                .nth(1)
                .and_then(|y| y.trim().parse::<f64>().ok())
                .ok_or_else(|| TransformError::Input(format!("bad polygon point `{p}`")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let lo = ys.iter().cloned().fold(f64::INFINITY, f64::min);
    let hi = ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    Ok((lo + hi) / 2.0 / ph)
}

fn line_text(tl: &El) -> String {
    let parts: Vec<&str> = tl
        .kids
        .iter()
        .filter(|s| s.name == "String")
        .map(|s| s.get("CONTENT").unwrap_or(""))
        .collect();
    parts.join(" ")
}

struct Ctx<'a> {
    st: WatermarkStats,
    ph: f64,
    page: &'a str,
}

impl Ctx<'_> {
    fn class_of(&self, tl: &El) -> Result<Option<Class>, TransformError> {
        Ok(classify(&line_text(tl), Some(y_centre(tl, self.ph)?)))
    }

    /// Handles the lines of one block; returns the new stamp blocks in creation order and whether the block is left without lines.
    fn block(&mut self, blk: &mut El) -> Result<(Vec<El>, bool), TransformError> {
        let mut made = vec![];
        let mut j = 0;
        let mut emptied = false;
        while j < blk.kids.len() {
            if blk.kids[j].name != "TextLine" {
                j += 1;
                continue;
            }
            let tl = &blk.kids[j];
            let txt = line_text(tl);
            let Some(c) = self.class_of(tl)? else {
                j += 1;
                continue;
            };
            if c == Class::Bare {
                self.st.bare_biblioteca_text += 1;
                let bottom = num(tl, "VPOS")? > 0.9 * self.ph;
                self.st.bare_biblioteca_bottom10 += u32::from(bottom);
                if self.st.examples_bare.len() < 5 {
                    self.st.examples_bare.push(BareExample {
                        page: self.page.into(),
                        text: txt,
                        bottom10: bottom,
                    });
                }
                j += 1;
                continue;
            }
            self.st.watermark_lines += 1;
            let (hits, ex) = match c {
                Class::A => (&mut self.st.hits_a, &mut self.st.examples_a),
                Class::B => (&mut self.st.hits_b, &mut self.st.examples_b),
                _ => (&mut self.st.hits_a2, &mut self.st.examples_a2),
            };
            *hits += 1;
            if ex.len() < 5 {
                ex.push(Example {
                    page: self.page.into(),
                    text: txt,
                });
            }
            if blk.get("TYPE") == Some("stamp") {
                let mut all = true;
                for (i, x) in blk.kids.iter().enumerate() {
                    if i != j && x.name == "TextLine" {
                        all &= matches!(self.class_of(x)?, Some(Class::A | Class::B | Class::A2));
                    }
                }
                if all {
                    self.st.already_stamp += 1;
                    j += 1;
                    continue;
                }
            }
            let tl = blk.kids.remove(j);
            let mut nb = El::new("TextBlock");
            nb.set(
                "ID",
                format!(
                    "{}_wm{}",
                    blk.get("ID").unwrap_or(""),
                    self.st.watermark_splits
                ),
            );
            nb.set("TYPE", "stamp");
            nb.set("TAGREFS", "LT_stamp");
            for k in ["HPOS", "VPOS", "WIDTH", "HEIGHT"] {
                let v = tl
                    .get(k)
                    .ok_or_else(|| TransformError::Input(format!("TextLine lacks {k}")))?;
                nb.set(k, v);
            }
            if let Some(pe) = polygon(&tl) {
                let mut poly = El::new("Polygon");
                poly.set("POINTS", pe.get("POINTS").unwrap_or(""));
                let mut shape = El::new("Shape");
                shape.kids.push(poly);
                nb.kids.push(shape);
            }
            nb.kids.push(tl);
            // lxml's addnext leaves the old block's tail text after the new block
            nb.tail = std::mem::take(&mut blk.tail);
            made.push(nb);
            self.st.watermark_splits += 1;
            emptied = !blk.kids.iter().any(|k| k.name == "TextLine");
        }
        Ok((made, emptied))
    }

    fn walk(&mut self, p: &mut El) -> Result<(), TransformError> {
        let mut i = 0;
        while i < p.kids.len() {
            if !p.kids[i].kids.iter().any(|k| k.name == "TextLine") {
                self.walk(&mut p.kids[i])?;
                i += 1;
                continue;
            }
            let (made, emptied) = self.block(&mut p.kids[i])?;
            let n = made.len();
            for nb in made {
                p.kids.insert(i + 1, nb);
            }
            if emptied {
                p.kids.remove(i);
                self.st.blocks_removed += 1;
                i += n;
            } else {
                i += n + 1;
            }
        }
        Ok(())
    }
}

/// `page_id` only labels the stats examples. An ALTO without a stamp comes back untouched.
pub fn watermark(alto: &str, page_id: &str) -> Result<(String, WatermarkStats), TransformError> {
    let mut root = parse(alto)?;
    fn first<'a>(e: &'a El, name: &str) -> Option<&'a El> {
        e.kids.iter().find_map(|k| {
            if k.name == name {
                Some(k)
            } else {
                first(k, name)
            }
        })
    }
    let page =
        first(&root, "Page").ok_or_else(|| TransformError::Input("no Page element".into()))?;
    let ph = match page.get("HEIGHT") {
        None | Some("") => 1.0,
        Some(_) => num(page, "HEIGHT")?,
    };
    let mut cx = Ctx {
        st: WatermarkStats {
            pages: 1,
            ..Default::default()
        },
        ph,
        page: page_id,
    };
    cx.walk(&mut root)?;
    if cx.st.watermark_splits == 0 {
        return Ok((alto.to_string(), cx.st));
    }
    if let Some(tags) = root.kids.iter_mut().find(|k| k.name == "Tags")
        && !tags.kids.iter().any(|t| t.get("ID") == Some("LT_stamp"))
    {
        let mut t = El::new("LayoutTag");
        t.set("ID", "LT_stamp");
        t.set("TYPE", "pp_doclayout_plus_l");
        t.set("LABEL", "stamp");
        tags.kids.push(t);
    }
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
    ser(&root, &mut out);
    Ok((out, cx.st))
}
