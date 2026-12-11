//! The matrix stage of the table pass against the Python (`<pid>.tables.matrix.json` and `tables_matrix_synthetic.json`, from
//! oracle/tables_oracle.py): `_build_one` (straight and not) on the nine tables of the fixture page and on
//! synthetic crops that reach the branches the real ones do not (lattice, whitespace columns with Qwen's prior, header labels, a slanted
//! page, a curved page, a two-column index). Cells and every `info` key must be equal, numbers included (a JSON 3 is not a 3.0).
use archaic_recipes_testkit::{pids, read};
use archaic_recipes_transforms::tables::fit::{self, Cell, FitInfo};
use archaic_recipes_transforms::tables::geom::{Line, TmParams, Word};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::RgbImage;
use serde_json::Value;

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap()
}

fn box4(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap();
    [f(&a[0]), f(&a[1]), f(&a[2]), f(&a[3])]
}

fn crop(t: &Value) -> RgbImage {
    let png = STANDARD.decode(t["crop_png"].as_str().unwrap()).unwrap();
    image::load_from_memory(&png).unwrap().to_rgb8()
}

/// Lines from an oracle `lines` array; `boxes` replaces the word boxes (the tightened ones) when given.
fn lines(ls: &Value, boxes: Option<&Value>) -> Vec<Line> {
    ls.as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, l)| Line {
            id: l["id"].as_str().unwrap().into(),
            foreign: l["foreign"].as_bool().unwrap(),
            bx: box4(&l["box"]),
            baseline: l["baseline"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| [f(&p[0]), f(&p[1])])
                .collect(),
            words: l["words"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(j, w)| Word {
                    bx: box4(boxes.map_or(&w["box"], |b| &b[i][j])),
                    text: w["text"].as_str().unwrap().into(),
                    idx: w["idx"].as_u64().unwrap() as usize,
                    tight: false,
                })
                .collect(),
        })
        .collect()
}

fn diff(a: &Value, b: &Value, path: &str) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys()) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => {
                        if let Some(d) = diff(p, q, &format!("{path}.{k}")) {
                            return Some(d);
                        }
                    }
                    (p, q) => return Some(format!("{path}.{k}: {p:?} vs {q:?}")),
                }
            }
            None
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                return Some(format!("{path}: length {} vs {}", x.len(), y.len()));
            }
            x.iter()
                .zip(y)
                .enumerate()
                .find_map(|(i, (p, q))| diff(p, q, &format!("{path}[{i}]")))
        }
        _ if a == b => None,
        _ => Some(format!("{path}: {a} vs {b}")),
    }
}

fn cell_json(c: &Cell) -> Value {
    serde_json::json!({
        "row_nums": c.row_nums, "column_nums": c.column_nums, "polygon": c.polygon, "bbox": c.bbox,
        "words": c.words.iter().map(|w| format!("{}:{}", w.line, w.word)).collect::<Vec<_>>(),
    })
}

/// Cells and info equal to the oracle's `{cells, info}`; the first difference by path.
fn same(got: &(Option<Vec<Cell>>, FitInfo), want: &Value, what: &str) {
    let g = serde_json::json!({
        "cells": got.0.as_ref().map(|c| c.iter().map(cell_json).collect::<Vec<_>>()),
        "info": Value::Object(got.1.0.clone()),
    });
    // the dewarp note carries the Python's exception text: only its presence is compared
    if let Some(d) = diff(&g["info"], &want["info"], "info") {
        panic!("{what}: {d}");
    }
    if let Some(d) = diff(&g["cells"], &want["cells"], "cells") {
        if let Some(i) = d
            .strip_prefix("cells[")
            .and_then(|r| r.split(']').next())
            .and_then(|n| n.parse::<usize>().ok())
        {
            eprintln!("rust  : {}\npython: {}", g["cells"][i], want["cells"][i]);
        }
        panic!("{what}: {d}");
    }
}

fn p() -> TmParams {
    TmParams::default()
}

fn run(c: &Value, ls: &[Line], what: &str) {
    let im = crop(c);
    let (w, h) = im.dimensions();
    let qk = c["qk"].as_u64().map(|k| k as u32);
    let one_s = fit::build_one(&im, ls, w, h, qk, true, &p()).unwrap();
    same(
        &one_s,
        &c["one_straight"],
        &format!("{what} _build_one(straight)"),
    );
    let one = fit::build_one(&im, ls, w, h, qk, false, &p()).unwrap();
    same(&one, &c["one"], &format!("{what} _build_one"));
}

fn real() {
    let mut n = 0;
    for pid in pids() {
        let Ok(m) = serde_json::from_str::<Value>(
            &std::fs::read_to_string(
                archaic_recipes_testkit::bne().join(format!("oracle/{pid}.tables.matrix.json")),
            )
            .unwrap_or_default(),
        ) else {
            continue;
        };
        let g: Value =
            serde_json::from_str(&read(&format!("oracle/{pid}.tables.grid.json"))).unwrap();
        for (t, gt) in m["tables"]
            .as_array()
            .unwrap()
            .iter()
            .zip(g["tables"].as_array().unwrap())
        {
            let ls = lines(&gt["lines"], Some(&gt["boxes_after"]));
            run(t, &ls, &format!("{pid} table {}", t["k"]));
            n += 1;
        }
    }
    assert_eq!(n, 9);
}

fn synthetic() {
    let s: Value = serde_json::from_str(&read("oracle/tables_matrix_synthetic.json")).unwrap();
    for c in s["cases"].as_array().unwrap() {
        let ls = lines(&c["lines"], None);
        run(c, &ls, &format!("{} qk {}", c["name"], c["qk"]));
    }
}

#[test]
fn fit_matches_python_on_every_table() {
    real();
}

#[test]
fn fit_matches_python_on_synthetic_tables() {
    synthetic();
}
