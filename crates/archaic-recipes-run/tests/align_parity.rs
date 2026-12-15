//! Our alignment against pero-ocr 0.7.0's own `align_text` and `get_line_confidence` on synthetic top-k matrices (`data/align_parity.py` records
//! them, with ties and unfit texts): the same peak frame per character, the same confidences.
use archaic_recipes_run::align::{Matrix, confidences, peaks, viterbi};

#[derive(serde::Deserialize)]
struct Case {
    classes: usize,
    k: usize,
    labels: Vec<u16>,
    idx: Vec<u16>,
    lp: Vec<u8>,
    peaks: Option<Vec<usize>>,
    conf: Option<Vec<f64>>,
}

#[test]
fn peaks_and_confidences_equal_pero() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("data/align_parity.json")).unwrap();
    assert!(cases.len() > 50);
    for (n, c) in cases.iter().enumerate() {
        let m = Matrix {
            idx: &c.idx,
            lp: &c.lp,
            k: c.k,
        };
        let labels: Vec<Option<u16>> = c.labels.iter().map(|&l| Some(l)).collect();
        let path = viterbi(&m, &labels, c.classes as u16 - 1);
        let got = path.as_ref().map(|p| peaks(&m, p, labels.len()));
        assert_eq!(got, c.peaks, "case {n}");
        if let (Some(p), Some(want)) = (got, &c.conf) {
            let conf = confidences(&m, &labels, &p, c.classes);
            for (a, b) in conf.iter().zip(want) {
                assert!((a - b).abs() < 1e-12, "case {n}: {conf:?} vs {want:?}");
            }
        }
    }
}
