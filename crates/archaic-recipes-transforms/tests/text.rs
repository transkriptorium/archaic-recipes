//! difflib and unicodedata against Python 3.13 (fixtures/bne/oracle/text_vectors.json, from oracle/textvec.py).
use archaic_recipes_transforms::text::{category, is_latin, name, opcodes, ratio};
use serde_json::Value;

fn vectors() -> Value {
    let p = archaic_recipes_testkit::bne().join("oracle/text_vectors.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

#[test]
fn ratio_matches_python_on_pairs() {
    let v = vectors();
    let pairs = v["ratio"].as_array().unwrap();
    assert_eq!(pairs.len(), 200);
    for p in pairs {
        let (a, b) = (p[0].as_str().unwrap(), p[1].as_str().unwrap());
        assert_eq!(ratio(a, b), p[2].as_f64().unwrap(), "{a:?} vs {b:?}");
    }
}

#[test]
fn opcodes_match_python_on_word_lists() {
    for o in vectors()["opcodes"].as_array().unwrap() {
        let words = |k: &str| -> Vec<String> {
            o[k].as_array()
                .unwrap()
                .iter()
                .map(|w| w.as_str().unwrap().to_string())
                .collect()
        };
        let got: Vec<Value> = opcodes(&words("a"), &words("b"))
            .into_iter()
            .map(|(t, i1, i2, j1, j2)| serde_json::json!([t, i1, i2, j1, j2]))
            .collect();
        assert_eq!(Value::Array(got), o["ops"], "{:?} vs {:?}", o["a"], o["b"]);
    }
}

#[test]
fn category_and_name_match_python_on_every_char_in_the_recorded_answers() {
    let table = vectors()["chars"].as_object().unwrap().clone();
    let mut seen = 0;
    for f in std::fs::read_dir(archaic_recipes_testkit::bne().join("recorded")).unwrap() {
        let f = f.unwrap().path();
        if !f.to_string_lossy().ends_with(".model_calls.json") {
            continue;
        }
        let calls: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        for call in calls.as_array().unwrap() {
            for ch in call["response"]["choices"].as_array().unwrap() {
                for c in ch["message"]["content"].as_str().unwrap_or("").chars() {
                    assert!(
                        table.contains_key(&c.to_string()),
                        "{c:?} missing from the vectors"
                    );
                    seen += 1;
                }
            }
        }
    }
    assert!(seen > 1000);
    for (k, want) in &table {
        let c = k.chars().next().unwrap();
        assert_eq!(
            category(c),
            want[0].as_str().unwrap(),
            "category of U+{:04X}",
            c as u32
        );
        let n = want[1].as_str().unwrap();
        assert_eq!(name(c).unwrap_or_default(), n, "name of U+{:04X}", c as u32);
        assert_eq!(
            is_latin(c),
            want[0].as_str().unwrap().starts_with('L') && n.contains("LATIN")
        );
    }
}
