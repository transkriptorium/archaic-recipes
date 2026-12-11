//! Port of the BNE runner's `alto_engine.fix_tree`: name the text engine in the ALTO header and mark the lines whose text fell back to PERO.
//! The first `processingSoftware` is the engine of the String CONTENT (Qwen3-VL); PERO's former step follows as `proc_pero`.
use crate::TransformError;
use crate::alto_merge::{El, parse, ser};
use std::collections::BTreeSet;

pub struct Provenance {
    /// `processingDateTime` of the Qwen step, `%Y-%m-%dT%H:%M:%S`.
    pub date: String,
    /// Ids of TextLines whose text came from PERO (not Qwen); they get PROCESSINGREFS="proc_pero".
    pub pero_line_ids: BTreeSet<String>,
}

const QWEN_DESC: &str = "line text (String CONTENT) read by Qwen3-VL from PERO line crops; PERO line text kept as ALTERNATIVE";
const PERO_DESC: &str = "text lines, polygons and reading order; line text where Qwen fell back (TextLine PROCESSINGREFS=\"proc_pero\")";

fn leaf(name: &str, text: &str) -> El {
    let mut e = El::new(name);
    e.text = text.into();
    e
}

fn software(creator: &str, name: &str, version: &str) -> El {
    let mut s = El::new("processingSoftware");
    s.kids = vec![
        leaf("softwareCreator", creator),
        leaf("softwareName", name),
        leaf("softwareVersion", version),
    ];
    s
}

fn step(id: &str, desc: &str, date: &str, sw: El) -> El {
    let mut p = El::new("Processing");
    p.set("ID", id);
    p.kids = vec![
        leaf("processingDateTime", date),
        leaf("processingStepDescription", desc),
        sw,
    ];
    p
}

/// A copy of `src`'s children in schema order (category, date, agency first) with a description added if missing.
fn step_from(id: &str, desc: &str, src: El) -> El {
    let mut p = El::new("Processing");
    p.set("ID", id);
    let has_desc = src
        .kids
        .iter()
        .any(|k| k.name == "processingStepDescription");
    let (head, rest): (Vec<El>, Vec<El>) = src.kids.into_iter().partition(|k| {
        matches!(
            k.name.as_str(),
            "processingCategory" | "processingDateTime" | "processingAgency"
        )
    });
    p.kids = head;
    if !has_desc {
        p.kids.push(leaf("processingStepDescription", desc));
    }
    p.kids.extend(rest);
    p
}

fn any_software(e: &El, f: &dyn Fn(&str) -> bool) -> bool {
    (e.name == "softwareName" && f(&e.text)) || e.kids.iter().any(|k| any_software(k, f))
}

fn mark_lines(e: &mut El, ids: &BTreeSet<String>) -> usize {
    let mut n = 0;
    if e.name == "TextLine" {
        let want = e.get("ID").is_some_and(|i| ids.contains(i));
        let has = e.get("PROCESSINGREFS") == Some("proc_pero");
        if want && !has {
            e.set("PROCESSINGREFS", "proc_pero");
            n += 1;
        } else if has && !want {
            e.attrs.retain(|(k, _)| k != "PROCESSINGREFS");
            n += 1;
        }
    }
    n + e.kids.iter_mut().map(|k| mark_lines(k, ids)).sum::<usize>()
}

/// Idempotent. Returns the input untouched when there is nothing to change, as the Python does not rewrite such a file.
pub fn finalise(alto: &str, p: &Provenance) -> Result<String, TransformError> {
    let mut root = parse(alto)?;
    let mut changed = false;
    if let Some(desc) = root.kids.iter_mut().find(|k| k.name == "Description")
        && !desc
            .kids
            .iter()
            .any(|k| k.name == "Processing" && k.get("ID") == Some("proc_qwen"))
    {
        let mut steps = vec![];
        let mut keep = vec![];
        for k in std::mem::take(&mut desc.kids) {
            match k.name.as_str() {
                "OCRProcessing" => steps.extend(k.kids),
                "Processing" => steps.push(k),
                _ => keep.push(k),
            }
        }
        desc.kids = keep;
        let is_pero = |s: &El| any_software(s, &|t| t.contains("PERO"));
        let is_qwen = |s: &El| any_software(s, &|t| t.starts_with("Qwen3-VL"));
        let (pero, others): (Vec<El>, Vec<El>) = steps.into_iter().partition(is_pero);
        let others: Vec<El> = others.into_iter().filter(|s| !is_qwen(s)).collect();
        desc.kids.push(step(
            "proc_qwen",
            QWEN_DESC,
            &p.date,
            software("Qwen (Alibaba Cloud)", "Qwen3-VL", "Qwen3-VL-8B-Instruct"),
        ));
        desc.kids.push(match pero.into_iter().next() {
            Some(src) => step_from("proc_pero", PERO_DESC, src),
            None => step(
                "proc_pero",
                PERO_DESC,
                &p.date,
                software("Project PERO", "PERO OCR", "v0.1.0"),
            ),
        });
        for (i, s) in others.into_iter().enumerate() {
            desc.kids.push(step_from(
                &format!("proc_other{}", i + 1),
                "earlier processing step",
                s,
            ));
        }
        changed = true;
    }
    changed |= mark_lines(&mut root, &p.pero_line_ids) > 0;
    if !changed {
        return Ok(alto.to_string());
    }
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
    ser(&root, &mut out);
    Ok(out)
}
