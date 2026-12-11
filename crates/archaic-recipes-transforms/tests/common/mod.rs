#![allow(dead_code)]
use archaic_recipes_testkit::read;
use archaic_recipes_transforms::tokenizer::Pieces;
use serde_json::Value;
use std::collections::HashMap;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use archaic_recipes_testkit::repo;

/// Raw xmllint error lines; None when xmllint is missing.
/// The xlink import is rewritten to the vendored xsd/xlink.xsd so validation is offline.
pub fn xsd_errors(xml: &str) -> Option<Vec<String>> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let tmp = std::env::temp_dir().join(format!(
        "archaic-recipes-xsd-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let xsd = std::fs::read_to_string(repo().join("xsd/alto-4-4.xsd"))
        .unwrap()
        .replace("http://www.loc.gov/standards/xlink/xlink.xsd", "xlink.xsd");
    std::fs::write(tmp.join("alto-4-4.xsd"), xsd).unwrap();
    std::fs::copy(repo().join("xsd/xlink.xsd"), tmp.join("xlink.xsd")).unwrap();
    std::fs::write(tmp.join("doc.xml"), xml).unwrap();
    let out = Command::new("xmllint")
        .args(["--noout", "--nonet", "--schema"])
        .arg(tmp.join("alto-4-4.xsd"))
        .arg(tmp.join("doc.xml"))
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    let err = String::from_utf8_lossy(&out.ok()?.stderr).into_owned();
    Some(
        err.lines()
            .filter(|l| l.contains("error"))
            .map(String::from)
            .collect(),
    )
}

/// docs/ALTO_SPEC.md allows exactly one schema deviation: TYPE on TextBlock.
pub fn without_documented_textblock_type(errs: Vec<String>) -> Vec<String> {
    errs.into_iter()
        .filter(|l| !(l.contains("'TYPE'") && l.contains("TextBlock")))
        .collect()
}

/// The recorded pieces by token ids: recorded in the order of the model calls, which is not the line order the transform asks in.
pub struct RecordedPieces(HashMap<Vec<u32>, Vec<String>>);

impl RecordedPieces {
    pub fn load(pid: &str, pass: &str) -> Self {
        let calls: Vec<Value> =
            serde_json::from_str(&read(&format!("recorded/{pid}.{pass}.model_calls.json")))
                .unwrap();
        let pieces: Vec<Vec<String>> =
            serde_json::from_str(&read(&format!("recorded/{pid}.{pass}.pieces.json"))).unwrap();
        assert_eq!(calls.len(), pieces.len());
        RecordedPieces(
            calls
                .iter()
                .zip(pieces)
                .map(|(c, p)| (ids(&c["response"]), p))
                .collect(),
        )
    }
}

fn ids(resp: &Value) -> Vec<u32> {
    resp["choices"][0]["logprobs"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            t["token"]
                .as_str()
                .unwrap()
                .strip_prefix("token_id:")
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect()
}

impl Pieces for RecordedPieces {
    fn pieces(&self, ids: &[u32]) -> Result<Vec<String>, String> {
        self.0
            .get(ids)
            .cloned()
            .ok_or_else(|| format!("no recorded pieces for {ids:?}"))
    }
}
