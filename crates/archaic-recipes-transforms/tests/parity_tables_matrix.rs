//! The matrix stage of the table pass against the Python (`<pid>.tables.matrix.json` and `tables_matrix_synthetic.json`, from
//! oracle/tables_oracle.py): `_build_one` (straight and not) and `build` (panels, dewarp) on the nine tables of the fixture page and on
//! synthetic crops that reach the branches the real ones do not (lattice, whitespace columns with Qwen's prior, header labels, a slanted
//! page, a curved page, a two-column index). Cells and every `info` key must be equal, numbers included (a JSON 3 is not a 3.0).
use archaic_recipes_testkit::{pids, read};
use archaic_recipes_transforms::tables::dewarp;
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
    diff_with(a, b, path, true)
}

/// `strict`: a JSON 3 and a 3.0 differ (the info dict); cells compare numbers by value (the Python writes an int where a panel border is
/// an int, which the cell polygon does not need to preserve).
fn diff_with(a: &Value, b: &Value, path: &str, strict: bool) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys()) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => {
                        if let Some(d) = diff_with(p, q, &format!("{path}.{k}"), strict) {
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
                .find_map(|(i, (p, q))| diff_with(p, q, &format!("{path}[{i}]"), strict))
        }
        (Value::Number(x), Value::Number(y)) if !strict && x.as_f64() == y.as_f64() => None,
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
    if let Some(d) = diff_with(&g["cells"], &want["cells"], "cells", false) {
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

fn run(c: &Value, ls: &[Line], what: &str, builds: bool) {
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
    if builds {
        let b = dewarp::build(&im, ls, w, h, qk, &p()).unwrap();
        same(&b, &c["build"], &format!("{what} build"));
    }
}

fn real(builds: bool) {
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
            run(t, &ls, &format!("{pid} table {}", t["k"]), builds);
            n += 1;
        }
    }
    assert_eq!(n, 9);
}

fn synthetic(builds: bool) {
    let s: Value = serde_json::from_str(&read("oracle/tables_matrix_synthetic.json")).unwrap();
    for c in s["cases"].as_array().unwrap() {
        let ls = lines(&c["lines"], None);
        run(c, &ls, &format!("{} qk {}", c["name"], c["qk"]), builds);
    }
}

#[test]
fn fit_matches_python_on_every_table() {
    real(false);
}

#[test]
fn fit_matches_python_on_synthetic_tables() {
    synthetic(false);
}

#[test]
fn build_matches_python_on_every_table() {
    real(true);
}

#[test]
fn build_matches_python_on_synthetic_tables() {
    synthetic(true);
}

fn word(text: &str, bx: [f64; 4]) -> Word {
    Word {
        bx,
        text: text.into(),
        idx: 0,
        tight: false,
    }
}

fn line(text: &str, bx: [f64; 4]) -> Line {
    Line {
        id: "l".into(),
        foreign: false,
        bx,
        baseline: vec![],
        words: vec![word(text, bx)],
    }
}

fn blank(w: u32, h: u32) -> RgbImage {
    RgbImage::from_pixel(w, h, image::Rgb([235, 235, 235]))
}

#[test]
fn table_without_enough_columns_returns_none() {
    let (w, h) = (300, 200);
    // no words: nothing to fit
    let (cells, info) = fit::build_one(&blank(w, h), &[], w, h, None, true, &p()).unwrap();
    assert!(cells.is_none());
    assert_eq!(info.get("note").unwrap(), "no words");
    // words that are all leader dots: no body content, so no columns
    let dots: Vec<Line> = (0..6)
        .map(|i| {
            line(
                "....",
                [20.0, 20.0 + 30.0 * i as f64, 120.0, 40.0 + 30.0 * i as f64],
            )
        })
        .collect();
    let (cells, info) = fit::build_one(&blank(w, h), &dots, w, h, None, true, &p()).unwrap();
    assert!(cells.is_none());
    assert_eq!(info.get("note").unwrap(), "no body content");
    // the dewarp gate has nothing to straighten: the flat fit is returned as it is
    let (cells, info) = dewarp::build(&blank(w, h), &dots, w, h, None, &p()).unwrap();
    assert!(cells.is_none());
    assert_eq!(info.get("dewarped").unwrap(), false);
}

#[test]
fn degenerate_crop_is_none_not_panic() {
    for (w, h) in [(1u32, 120u32), (120, 1), (1, 1)] {
        let ls: Vec<Line> = (0..6)
            .map(|i| {
                line(
                    "palabra",
                    [0.0, 10.0 * i as f64, 1.0, 10.0 * i as f64 + 8.0],
                )
            })
            .collect();
        let (cells, info) = fit::build_one(&blank(w, h), &ls, w, h, Some(3), false, &p()).unwrap();
        assert!(cells.is_none(), "{w}x{h}");
        assert_eq!(info.get("note").unwrap(), "degenerate crop");
        let (cells, _) = dewarp::build(&blank(w, h), &ls, w, h, Some(3), &p()).unwrap();
        assert!(cells.is_none(), "{w}x{h}");
    }
    // a crop that does not match its stated size is an error, not a panic
    assert!(fit::build_one(&blank(10, 10), &[], 12, 10, None, true, &p()).is_err());
}

#[test]
fn rotation_zero_is_identity() {
    use archaic_recipes_transforms::tables::cv::{self, Img};
    let m = cv::rotation_matrix_2d((37.5, 20.0), 0.0, 1.0);
    assert_eq!(m, [[1.0, 0.0, 0.0], [-0.0, 1.0, 0.0]]);
    let src = Img::from_raw(75, 40, (0..75 * 40).map(|i| (i * 7 % 251) as u8).collect());
    assert_eq!(cv::warp_affine_nearest(&src, &m, 75, 40), src);
    assert_eq!(cv::warp_affine_linear_replicate(&src, &m, 75, 40), src);
}

#[test]
fn unsupported_params_are_errors() {
    let (w, h) = (300, 200);
    let ls = vec![line("uno", [20.0, 20.0, 80.0, 40.0])];
    for bad in [
        TmParams {
            entry_numbers: true,
            ..p()
        },
        TmParams {
            wbox_ink: true,
            ..p()
        },
    ] {
        assert!(fit::build_one(&blank(w, h), &ls, w, h, None, true, &bad).is_err());
    }
}
