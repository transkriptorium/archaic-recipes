//! The whole tables pass against the Python, on the stack production runs (OpenCV 5.0.0.93).
//! Exact gate: on Pillow's pixels (oracle/tables_page.png, the table frames of the one page with tables) the ALTO and the stats equal the
//! original recording (recorded/<pid>.pass.tables.json) byte for byte, and so does the reproducible run of table_pass.py + table_comillas.py
//! (oracle/tables_cases.py) that stands in for it.
//! Tolerance gate: on this stack's own JPEG decode, against the same recording, everything is equal but the cell polygons (seams of the
//! dewarped frame); the counts of what moved are pinned as ceilings at the observed values.
use archaic_recipes_testkit::{
    ModelCalls, PixelTol, ReplayChat, compare_table_cells as compare_cells, image, pids, read,
};
use archaic_recipes_transforms::chat::{ChatClient, ChatReply, ChatRequest};
use archaic_recipes_transforms::tables::{TablesParams, comillas, tables};
use serde_json::Value;

const MODEL: &str = "Qwen/Qwen3-VL-8B-Instruct";

fn input(pid: &str) -> String {
    let v: Value = serde_json::from_str(&read(&format!("recorded/{pid}.pass.abbr.json"))).unwrap();
    v["alto"].as_str().unwrap().to_string()
}

fn replay(pid: &str, tol: PixelTol) -> ReplayChat {
    ReplayChat::new(
        ModelCalls::load(pid, "tables").expect("recorded tables calls"),
        MODEL,
        tol,
    )
}

fn without_wall(mut v: Value) -> Value {
    v.as_object_mut().unwrap().remove("wall_s");
    v
}

const FAR_CEILING: usize = 12;

fn page_with_tables(pid: &str) -> bool {
    pid.ends_with("p0016")
}

#[test]
fn exact_on_pillow_pixels() {
    for pid in pids() {
        let img = if page_with_tables(&pid) {
            ::image::open(archaic_recipes_testkit::bne().join("oracle/tables_page.png")).unwrap()
        } else {
            image(&pid)
        };
        let chat = replay(&pid, PixelTol::Exact);
        let (alto, st) = tables(
            &input(&pid),
            &|| Ok(img.clone()),
            &pid,
            &chat,
            &TablesParams::default(),
        )
        .unwrap();
        chat.done();
        let rec: Value =
            serde_json::from_str(&read(&format!("recorded/{pid}.pass.tables.json"))).unwrap();
        let want = read(&format!("oracle/{pid}.tables.reproducible.alto.xml"));
        assert!(
            alto == want,
            "{pid}: ALTO differs from the reproducible run"
        );
        assert!(
            alto == rec["alto"].as_str().unwrap(),
            "{pid}: ALTO differs from the recording"
        );
        let want: Value = serde_json::from_str(&read(&format!(
            "oracle/{pid}.tables.reproducible.stats.json"
        )))
        .unwrap();
        let st = without_wall(Value::Object(st.0));
        assert_eq!(st, want, "{pid}: stats");
        assert_eq!(
            st,
            without_wall(rec["stats"].clone()),
            "{pid}: stats vs recording"
        );
    }
}

#[test]
fn own_decode_stays_close_to_the_recording() {
    let (mut cells, mut worst, mut far) = (0, 0, 0);
    for pid in pids() {
        let want: Value =
            serde_json::from_str(&read(&format!("recorded/{pid}.pass.tables.json"))).unwrap();
        let chat = replay(&pid, PixelTol::Thumb(2.0));
        let (alto, st) = tables(
            &input(&pid),
            &|| Ok(image(&pid)),
            &pid,
            &chat,
            &TablesParams::default(),
        )
        .unwrap();
        chat.done();
        let (c, w, f) = compare_cells(&alto, want["alto"].as_str().unwrap());
        cells += c;
        far += f;
        worst = worst.max(w);
        let (got, exp) = (
            without_wall(Value::Object(st.0)),
            without_wall(want["stats"].clone()),
        );
        assert_eq!(got, exp, "{pid}: stats");
    }
    // observed on p0016: 11 of 508 cells, 4 px at the worst seam point, 12 points beyond 2 px
    assert!(cells <= 11, "{cells} cells moved (observed 11)");
    assert!(
        worst <= 4,
        "a polygon point moved by {worst} px (observed 4)"
    );
    assert!(
        far <= FAR_CEILING,
        "{far} polygon points moved by more than 2 px"
    );
}

const LIVE: &str = "medicina__abb86aa1-4d64-4c5a-a256-f1c5f380ea27__p0019";

/// A page of a live run (fixtures/bne/live): the ALTO the production pass shipped, byte for byte, from its input ALTO, its recorded
/// column-prior reply and Pillow's pixels. Its seam sat on an exact tie that OpenCV 4.x rounded the other way (one table row more).
#[test]
fn live_page_equals_the_shipped_output() {
    let prior: Value = serde_json::from_str(&read(&format!("live/{LIVE}.prior.json"))).unwrap();
    let chat = Fixed(
        prior["text"].as_str().unwrap().to_string(),
        prior["prompt_tokens"].as_u64().unwrap(),
    );
    let img = ::image::open(archaic_recipes_testkit::bne().join(format!("live/{LIVE}.tables.png")))
        .unwrap();
    let (alto, _) = tables(
        &read(&format!("live/{LIVE}.input.alto.xml")),
        &|| Ok(img.clone()),
        LIVE,
        &chat,
        &TablesParams::default(),
    )
    .unwrap();
    assert!(
        alto == read(&format!("live/{LIVE}.output.alto.xml")),
        "ALTO differs from the shipped output"
    );
}

/// Refuses every request: a prior that fails must not fail the page.
struct Down;
impl ChatClient for Down {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        reqs.iter()
            .map(|_| Err("connection refused".to_string()))
            .collect()
    }
}

/// Answers every request with the same JSON and prompt token count.
struct Fixed(String, u64);
impl ChatClient for Fixed {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        reqs.iter()
            .map(|_| {
                Ok(ChatReply {
                    text: self.0.clone(),
                    token_ids: vec![],
                    logprobs: vec![],
                    finish_reason: None,
                    prompt_tokens: self.1,
                })
            })
            .collect()
    }
}

#[test]
fn page_without_tables_sends_nothing_and_is_unchanged() {
    struct Panic;
    impl ChatClient for Panic {
        fn chat_many(&self, _: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
            panic!("a page without tables sent a request");
        }
    }
    let pid = pids().into_iter().find(|p| !page_with_tables(p)).unwrap();
    let a = input(&pid);
    let (out, st) = tables(
        &a,
        &|| Ok(image(&pid)),
        &pid,
        &Panic,
        &TablesParams::default(),
    )
    .unwrap();
    assert_eq!(out, a);
    assert_eq!(st.0["pages_with_tables"], 0);
}

#[test]
fn a_failed_qwen_prior_does_not_fail_the_page() {
    let pid = pids().into_iter().find(|p| page_with_tables(p)).unwrap();
    let (alto, st) = tables(
        &input(&pid),
        &|| Ok(image(&pid)),
        &pid,
        &Down,
        &TablesParams::default(),
    )
    .unwrap();
    assert_eq!(st.0["qwen_col_errors"], 9);
    assert!(!st.0.contains_key("qwen_col_calls"));
    assert!(
        st.0["tables_converted"].as_i64().unwrap() > 0,
        "the fit still ran without the prior"
    );
    assert!(alto.contains("table_cell"));
}

#[test]
fn a_single_column_table_stays_plain_lines_and_is_counted() {
    let c: Value = serde_json::from_str(&read("oracle/tables_cases.json")).unwrap();
    let img = ::image::open(archaic_recipes_testkit::bne().join("oracle/tables_hand.png")).unwrap();
    for case in c["gate"].as_array().unwrap() {
        let k = case["columns"].as_u64().unwrap();
        let answer = format!(
            r#"{{"columns": {k}, "boundaries": {}}}"#,
            if k == 1 { "[]" } else { "[300, 600]" }
        );
        let input = case["input"].as_str().unwrap();
        let (alto, st) = tables(
            input,
            &|| Ok(img.clone()),
            "p__u__p0001",
            &Fixed(answer, 7),
            &TablesParams::default(),
        )
        .unwrap();
        assert_eq!(alto, case["alto"].as_str().unwrap());
        assert_eq!(
            alto, input,
            "a block that falls back leaves the page as it was"
        );
        assert_eq!(
            without_wall(Value::Object(st.0)),
            case["stats"],
            "columns {k}"
        );
        assert_eq!(case["stats"]["fallback_lt2_cols"], 1);
    }
}

#[test]
fn comillas_cases() {
    let c: Value = serde_json::from_str(&read("oracle/tables_cases.json")).unwrap();
    let input = c["comillas_input"].as_str().unwrap();
    for case in c["comillas"].as_array().unwrap() {
        let p = TablesParams::from_json(&serde_json::json!({
            "quote_middle_frac": case["quote_middle_frac"], "edge_quote_conf": case["edge_quote_conf"]
        }))
        .unwrap();
        let (alto, st) = comillas(input, &p).unwrap();
        assert_eq!(alto, case["alto"].as_str().unwrap());
        assert_eq!(st, case["stats"]);
    }
}

#[test]
fn unsupported_params_are_errors() {
    for (k, v) in [
        ("TABLE_BOOK_K", serde_json::json!("k.json")),
        ("book_row_rules", serde_json::json!(1)),
        ("BG_OVERRIDE", serde_json::json!("g.json")),
        ("TABLE_SAUVOLA", serde_json::json!(1)),
        ("tm_entry_numbers", serde_json::json!(1)),
        ("tm_wbox_ink", serde_json::json!(true)),
        ("tm_dw_mode", serde_json::json!("poly")),
        ("tm_book_row_rules", serde_json::json!(1)),
        ("tm_not_a_key", serde_json::json!(1)),
        ("table_grid", serde_json::json!("tatr")),
        ("table_text", serde_json::json!("cell")),
        ("table_per_line", serde_json::json!(1)),
        ("tg_prune", serde_json::json!(0)),
        ("cell_fail_max", serde_json::json!(2)),
        ("unknown", serde_json::json!(1)),
    ] {
        let e = TablesParams::from_json(&serde_json::json!({ k: v }));
        assert!(e.is_err(), "{k} must be rejected");
    }
    let ok = TablesParams::from_json(&serde_json::json!({
        "qwen_prior": false, "tight": 0, "t_min_lines": 10, "table_text": "line", "table_grid": "matrix", "table_per_line": 0,
        "tm_max_skew": 3.0, "TM_CLOSE_PX": 4, "tm_entry_numbers": 0, "tm_dw_mode": "drift"
    }))
    .unwrap();
    assert!(
        !ok.qwen_prior
            && !ok.tight
            && ok.t_min_lines == 10
            && ok.matrix.max_skew == 3.0
            && ok.matrix.close_px == 4
    );
}

#[test]
fn hand_made_pages_match_the_python() {
    let c: Value = serde_json::from_str(&read("oracle/tables_cases.json")).unwrap();
    for case in c["pages"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let img = ::image::open(
            archaic_recipes_testkit::bne().join(format!("oracle/tables_hand_{name}.png")),
        )
        .unwrap();
        let answer = r#"{"columns": 3, "boundaries": [330, 660]}"#.to_string();
        let (alto, st) = tables(
            case["input"].as_str().unwrap(),
            &|| Ok(img.clone()),
            "p__u__p0001",
            &Fixed(answer, 7),
            &TablesParams::default(),
        )
        .unwrap();

        assert!(alto == case["alto"].as_str().unwrap(), "{name}: ALTO");
        assert_eq!(
            without_wall(Value::Object(st.0)),
            case["stats"],
            "{name}: stats"
        );
    }
}

#[test]
fn the_page_image_is_decoded_only_for_a_page_with_tables() {
    let bad = || -> Result<::image::DynamicImage, archaic_recipes_transforms::TransformError> {
        Err(archaic_recipes_transforms::TransformError::Input(
            "bad JPEG".into(),
        ))
    };
    let none = pids().into_iter().find(|p| !page_with_tables(p)).unwrap();
    assert!(tables(&input(&none), &bad, &none, &Down, &TablesParams::default()).is_ok());
    let some = pids().into_iter().find(|p| page_with_tables(p)).unwrap();
    assert!(tables(&input(&some), &bad, &some, &Down, &TablesParams::default()).is_err());
}

#[test]
fn an_empty_or_oversized_frame_fails_the_page() {
    let c: Value = serde_json::from_str(&read("oracle/tables_cases.json")).unwrap();
    let case = &c["pages"][0];
    let img = ::image::open(archaic_recipes_testkit::bne().join("oracle/tables_hand_converts.png"))
        .unwrap();
    let input = case["input"].as_str().unwrap();
    for (from, to) in [
        (r#"WIDTH="360" HEIGHT="760""#, r#"WIDTH="0" HEIGHT="760""#),
        (
            r#"WIDTH="360" HEIGHT="760""#,
            r#"WIDTH="9000" HEIGHT="760""#,
        ),
    ] {
        let e = tables(
            &input.replace(from, to),
            &|| Ok(img.clone()),
            "p",
            &Down,
            &TablesParams::default(),
        );
        assert!(e.is_err(), "{to}");
    }
}

#[test]
fn not_ported_paths_are_typed_errors() {
    use archaic_recipes_transforms::TransformError;
    let e = TablesParams::from_json(&serde_json::json!({"tm_entry_numbers": 1})).unwrap_err();
    assert!(e.contains("not ported"), "{e}");
    assert!(matches!(
        archaic_recipes_transforms::tables::reject_book_template(["book_k"]),
        Err(TransformError::NotPorted(_))
    ));
}
