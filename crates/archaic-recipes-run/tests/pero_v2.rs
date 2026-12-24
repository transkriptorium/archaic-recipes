use archaic_recipes_run::pero::{PeroPage, pero_to_tree};
use archaic_recipes_run::tree::ser;
use serde_json::{Value, json};

const V1: &str = include_str!("../../../examples/pero-basic/fixtures/page.pero.json");

fn v1() -> Value {
    serde_json::from_str(V1).unwrap()
}

fn alto_of(p: &PeroPage) -> String {
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
    ser(&pero_to_tree(p), &mut out);
    out
}

#[test]
fn the_tree_from_v2_is_the_alto_pero_wrote() {
    let v = v1();
    let p = PeroPage::from_value(&v).unwrap();
    assert_eq!(alto_of(&p), v["alto"].as_str().unwrap());
}

#[test]
fn v2_json_round_trips_and_validates_against_the_schema() {
    let p = PeroPage::from_value(&v1()).unwrap();
    let j = serde_json::to_value(&p).unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("../../../docs/pero-v2.schema.json")).unwrap();
    let v = jsonschema::validator_for(&schema).unwrap();
    let errs: Vec<String> = v.iter_errors(&j).map(|e| e.to_string()).collect();
    assert!(errs.is_empty(), "{errs:?}");
    let back = PeroPage::from_value(&serde_json::from_str(&j.to_string()).unwrap()).unwrap();
    assert_eq!(back, p);
    assert_eq!(alto_of(&back), alto_of(&p));
    assert!(!v.is_valid(&json!({"version": 2})));
}

#[test]
fn blank_lines_are_not_in_ids_or_raw() {
    let mut p = PeroPage::from_value(&v1()).unwrap();
    let (ids, n) = (p.ids(), p.ids().len());
    let mut blank = p.regions[0].lines[0].clone();
    (blank.id, blank.text, blank.words) = ("blank".into(), " ".into(), vec![]);
    p.regions[0].lines.insert(0, blank);
    assert_eq!(p.ids(), ids);
    assert_eq!(p.raw().len(), n);
    assert!(!p.raw().contains_key("blank"));
    assert_eq!(alto_of(&p).matches("<TextLine").count(), n);
}

#[test]
fn missing_per_char_data_is_allowed() {
    let mut j = serde_json::to_value(PeroPage::from_value(&v1()).unwrap()).unwrap();
    for r in j["regions"].as_array_mut().unwrap() {
        for l in r["lines"].as_array_mut().unwrap() {
            l.as_object_mut().unwrap().remove("char_conf");
            for w in l["words"].as_array_mut().unwrap() {
                w.as_object_mut().unwrap().remove("chars");
            }
        }
    }
    assert!(PeroPage::from_value(&j).is_ok());
}

#[test]
fn unknown_version_is_refused_with_its_number() {
    let e = PeroPage::from_value(&json!({"version": 3})).unwrap_err();
    assert!(e.contains('3'), "{e}");
}

#[test]
fn v1_accessors_match_the_old_fields() {
    let v = v1();
    let p = PeroPage::from_value(&v).unwrap();
    assert_eq!(serde_json::to_value(p.ids()).unwrap(), v["ids"]);
    assert_eq!(serde_json::to_value(p.raw()).unwrap(), v["raw"]);
    assert_eq!(p.truncated(), v["truncated"].as_bool().unwrap());
    assert_eq!(
        p.size(),
        (
            v["W"].as_u64().unwrap() as u32,
            v["H"].as_u64().unwrap() as u32
        )
    );
}

#[test]
fn the_optional_recognition_matrix_validates_and_round_trips() {
    let mut j = serde_json::to_value(PeroPage::from_value(&v1()).unwrap()).unwrap();
    j["alphabet"] = json!(["a", "b", ""]);
    j["regions"][0]["lines"][0]["logits"] = json!({"frames": 2, "k": 2, "fx": [10, 14], "fy": [20, 21],
        "off": 0, "len": 12});
    j["logits_unavailable"] = json!("model_type transformer");
    let schema: Value =
        serde_json::from_str(include_str!("../../../docs/pero-v2.schema.json")).unwrap();
    assert!(jsonschema::validator_for(&schema).unwrap().is_valid(&j));
    let p = PeroPage::from_value(&j).unwrap();
    assert_eq!(serde_json::to_value(&p).unwrap(), j);
}

#[test]
fn confidences_survive_the_round_trip() {
    let mut j = serde_json::to_value(PeroPage::from_value(&v1()).unwrap()).unwrap();
    let l = &mut j["regions"][0]["lines"][0];
    l["conf"] = json!(0.875);
    l["char_conf"] = json!([1.0, 0.5, 0.25]);
    l["words"][0]["chars"] = json!([0.999, 0.5]);
    let p = PeroPage::from_value(&j).unwrap();
    let w = &p.regions[0].lines[0];
    assert_eq!(
        (w.conf, w.char_conf.clone(), w.words[0].chars.clone()),
        (0.875, vec![1.0, 0.5, 0.25], vec![0.999, 0.5])
    );
    assert_eq!(serde_json::to_value(&p).unwrap(), j);
}

#[test]
fn the_binary_reply_splits_and_its_matrix_decodes() {
    use archaic_recipes_run::pero::{Logits, split_binary};
    let json = br#"{"version":2}"#;
    let mut body = (json.len() as u32).to_le_bytes().to_vec();
    body.extend_from_slice(json);
    body.extend_from_slice(&[9, 9, 1, 0, 2, 0, 3, 0, 4, 0, 0, 16, 32, 255]);
    let (j, blob) = split_binary(&body).unwrap();
    assert_eq!(j["version"], 2);
    let l = Logits {
        frames: 2,
        k: 2,
        fx: vec![1, 2],
        fy: vec![3, 4],
        off: 2,
        len: 12,
    };
    assert_eq!(
        l.matrix(blob).unwrap(),
        (vec![1, 2, 3, 4], vec![0, 16, 32, 255])
    );
    assert!(
        Logits {
            off: 3,
            ..l.clone()
        }
        .matrix(blob)
        .is_err()
    );
    assert!(Logits { len: 11, ..l }.matrix(blob).is_err());
    assert!(split_binary(&[5, 0, 0, 0, 1]).is_err());
}

#[tokio::test]
async fn a_node_sends_its_headers_and_a_binary_reply_keeps_its_blob() {
    use archaic_recipes_core::PortType;
    use archaic_recipes_run::{Value as V, pero::blob, service::call};
    use axum::{Router, http::HeaderMap, routing::post};
    use bytes::Bytes;
    use std::{collections::BTreeMap, sync::Arc};
    let app = Router::new().route(
        "/page/v2",
        post(|h: HeaderMap| async move {
            assert_eq!(h["x-logits"], "true");
            let json = br#"{"version":2}"#;
            let mut body = (json.len() as u32).to_le_bytes().to_vec();
            body.extend_from_slice(json);
            body.extend_from_slice(&[1, 2, 255]);
            ([("content-type", "application/x-pero-v2")], body)
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/page/v2", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let ins = BTreeMap::from([(
        "image".to_string(),
        V::Image(Arc::new(Bytes::from_static(b"img"))),
    )]);
    let outs = BTreeMap::from([("pero".to_string(), PortType::PeroResult)]);
    let headers = BTreeMap::from([("X-Logits".to_string(), "true".to_string())]);
    let r = call(
        &reqwest::Client::new(),
        url.parse().unwrap(),
        "p1",
        &ins,
        &outs,
        &json!({}),
        &headers,
        None,
        &Default::default(),
    )
    .await
    .unwrap();
    let Some(V::PeroResult(p)) = r.outputs.get("pero") else {
        panic!("no pero")
    };
    assert_eq!(p["version"], 2);
    assert_eq!(blob(p).unwrap(), [1, 2, 255]);
    assert_eq!(blob(&json!({})).unwrap(), Vec::<u8>::new());
}
