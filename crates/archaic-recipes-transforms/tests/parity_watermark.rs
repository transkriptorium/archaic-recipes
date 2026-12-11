//! watermark against the recorded pass output. The pass reads no pixels, so there is no decode-dependent quantity: ALTO and stats match exactly.
use archaic_recipes_testkit::{pids, read};
use archaic_recipes_transforms::{Class, classify, watermark};

#[test]
fn watermark_matches_python_on_every_page() {
    let mut stamped = 0;
    for pid in pids() {
        let input: serde_json::Value =
            serde_json::from_str(&read(&format!("recorded/{pid}.pass.read_lines.json"))).unwrap();
        let want: serde_json::Value =
            serde_json::from_str(&read(&format!("recorded/{pid}.pass.watermark.json"))).unwrap();
        let (out, stats) = watermark(input["alto"].as_str().unwrap(), &pid).unwrap();
        assert!(out == want["alto"].as_str().unwrap(), "{pid}: ALTO differs");
        assert_eq!(
            serde_json::to_value(&stats).unwrap(),
            want["stats"],
            "{pid}: stats"
        );
        stamped += stats.watermark_splits;
    }
    assert!(stamped > 0, "no page in the fixtures carries a stamp");
}

#[test]
fn classify_table() {
    use Class::*;
    for (t, y, want) in [
        ("Biblioteca Nacional de España", None, Some(A)),
        ("(c) BIBLIOTECA NACIONAL.", None, Some(A)),
        ("© Biblioteca Nacional de Espana", Some(0.5), Some(A)),
        ("© Biblioteca", None, Some(B)),
        ("(C) Biblioteca.", None, Some(B)),
        ("Biblioteca Nac de E", Some(0.97), Some(A2)),
        ("Biblioteca Nac de E", Some(0.5), None),
        ("Biblioteca Nac de E", None, None),
        ("Biblioteca", Some(0.97), Some(A2)),
        ("Biblioteca", Some(0.5), Some(Bare)),
        ("Biblioteca.", None, Some(Bare)),
        ("Biblioteca municipal", Some(0.97), None),
        ("texto", Some(0.97), None),
    ] {
        assert_eq!(classify(t, y), want, "{t:?} at {y:?}");
    }
}

const PAGE: &str = "<alto xmlns=\"http://www.loc.gov/standards/alto/ns-v4#\"><Layout><Page HEIGHT=\"1000\">{B}</Page></Layout></alto>";
const LINE: &str = "<TextLine ID=\"l1\" HPOS=\"1\" VPOS=\"10\" WIDTH=\"5\" HEIGHT=\"4\"><String CONTENT=\"Biblioteca\"/><String CONTENT=\"Nacional\"/></TextLine>";

#[test]
fn page_without_lines_is_unchanged() {
    let alto = PAGE.replace("{B}", "<TextBlock ID=\"b\"/>");
    let (out, st) = watermark(&alto, "p").unwrap();
    assert_eq!(out, alto);
    assert_eq!((st.pages, st.watermark_lines), (1, 0));
}

#[test]
fn already_stamp_block_is_left_alone() {
    let alto = PAGE.replace(
        "{B}",
        &format!("<TextBlock ID=\"b\" TYPE=\"stamp\">{LINE}</TextBlock>"),
    );
    let (out, st) = watermark(&alto, "p").unwrap();
    assert_eq!(out, alto);
    assert_eq!((st.already_stamp, st.watermark_splits), (1, 0));
}

#[test]
fn stamp_line_splits_into_its_own_block() {
    let alto = PAGE.replace("{B}", &format!("<TextBlock ID=\"b\">{LINE}</TextBlock>"));
    let (out, st) = watermark(&alto, "p").unwrap();
    assert!(out.contains("<TextBlock ID=\"b_wm0\" TYPE=\"stamp\" TAGREFS=\"LT_stamp\" HPOS=\"1\""));
    assert!(!out.contains("<TextBlock ID=\"b\">"));
    assert_eq!(
        (st.watermark_splits, st.blocks_removed, st.hits_a),
        (1, 1, 1)
    );
}
