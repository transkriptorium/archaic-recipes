//! The Qwen tokenizer against the pieces recorded with the HF tokenizer on the GPU host.
//! QWEN_TOKENIZER (the model's tokenizer.json, 11 MB, not committed) runs the full parity; without it the committed decode-only slice
//! (fixtures/bne/tokenizer.min.json, made by oracle/min_tokenizer.py) checks the same pieces for the ids the recordings use.
use archaic_recipes_transforms::tokenizer::{Pieces, QwenPieces};
use serde_json::Value;

fn json(p: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

#[test]
fn pieces_match_recorded() {
    let path = std::env::var("QWEN_TOKENIZER").unwrap_or_else(|_| {
        archaic_recipes_testkit::bne()
            .join("tokenizer.min.json")
            .to_string_lossy()
            .into_owned()
    });
    let tok = QwenPieces::from_file(std::path::Path::new(&path)).unwrap();
    let dir = archaic_recipes_testkit::bne().join("recorded");
    let mut files = 0;
    for f in std::fs::read_dir(&dir).unwrap() {
        let f = f.unwrap().path();
        let Some(stem) = f
            .to_string_lossy()
            .strip_suffix(".pieces.json")
            .map(str::to_string)
        else {
            continue;
        };
        let want = json(&f);
        let calls = json(std::path::Path::new(&format!("{stem}.model_calls.json")));
        let (want, calls) = (want.as_array().unwrap(), calls.as_array().unwrap());
        assert_eq!(want.len(), calls.len(), "{stem}");
        for (w, c) in want.iter().zip(calls) {
            let ids: Vec<u32> = c["response"]["choices"][0]["logprobs"]["content"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| {
                    t["token"]
                        .as_str()
                        .unwrap()
                        .strip_prefix("token_id:")
                        .unwrap()
                        .parse()
                        .unwrap()
                })
                .collect();
            let got = tok.pieces(&ids).unwrap();
            let w: Vec<&str> = w
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect();
            assert_eq!(got, w, "{stem}");
        }
        files += 1;
    }
    assert!(files > 0);
}

#[test]
fn an_id_outside_the_vocabulary_is_an_error() {
    let path = archaic_recipes_testkit::bne().join("tokenizer.min.json");
    let tok = QwenPieces::from_file(&path).unwrap();
    let e = tok.pieces(&[11, 4_000_000]).unwrap_err();
    assert!(e.contains("4000000"), "{e}");
}
