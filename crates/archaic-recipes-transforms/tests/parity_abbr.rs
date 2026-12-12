//! abbr against the recorded Python pass: every request the transform builds is one the Python sent (images within the decode tolerance),
//! and from the model's answers on the ALTO and the stats are exact.
use archaic_recipes_testkit::{
    ModelCalls, PixelTol, ReplayChat, image, normalise_request, pids, read,
};
use archaic_recipes_transforms::abbr::{ALT_RE, AbbrOut, AbbrParams, abbr};
use archaic_recipes_transforms::chat::{ChatClient, ChatReply, ChatRequest, Content, Part};
use archaic_recipes_transforms::tokenizer::Pieces;
use archaic_recipes_transforms::{Provenance, finalise, watermark};
use serde_json::{Value, json};
use std::sync::{LazyLock, Mutex};

mod common;
use common::RecordedPieces;

const MODEL: &str = "Qwen/Qwen3-VL-8B-Instruct";
/// Same pin as FIXED_DATE in oracle/record_fixtures.py.
const DATE: &str = "2026-01-01T00:00:00";

/// Answers from the recording and keeps every request body it was asked.
struct Spy {
    inner: ReplayChat,
    seen: Mutex<Vec<Value>>,
}

impl ChatClient for Spy {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        self.seen
            .lock()
            .unwrap()
            .extend(reqs.iter().map(|r| normalise_request(&r.to_body(MODEL))));
        self.inner.chat_many(reqs)
    }
}

struct Run {
    pid: String,
    out: AbbrOut,
    seen: Vec<Value>,
    recorded: Vec<Value>,
}

/// What the recipe feeds abbr: the Python read_lines output, watermarked and finalised with the pinned date.
fn input(pid: &str) -> String {
    let rl: Value =
        serde_json::from_str(&read(&format!("recorded/{pid}.pass.read_lines.json"))).unwrap();
    let (stamped, _) = watermark(rl["alto"].as_str().unwrap(), pid).unwrap();
    finalise(
        &stamped,
        &Provenance {
            date: DATE.into(),
            pero_line_ids: rl["extra"]["pero_fallback_ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect(),
        },
    )
    .unwrap()
}

static RUNS: LazyLock<Vec<Run>> = LazyLock::new(|| {
    pids()
        .into_iter()
        .map(|pid| {
            let calls = ModelCalls::load(&pid, "abbr").expect("recorded abbr calls");
            let recorded = calls.requests();
            let spy = Spy {
                inner: ReplayChat::new(calls, MODEL, PixelTol::Thumb(2.0)),
                seen: Mutex::default(),
            };
            let out = abbr(
                &input(&pid),
                &|| Ok(image(&pid)),
                &spy,
                &RecordedPieces::load(&pid, "abbr"),
                &AbbrParams::default(),
            )
            .unwrap();
            spy.inner.done();
            Run {
                seen: spy.seen.into_inner().unwrap(),
                pid,
                out,
                recorded,
            }
        })
        .collect()
});

#[test]
fn requests_match_the_recording() {
    for r in RUNS.iter() {
        // the replay matched every request to a recorded call (it panics otherwise) and used each one (`done`)
        assert_eq!(r.seen.len(), r.recorded.len(), "{}: request count", r.pid);
        for b in &r.seen {
            assert_eq!(b["max_tokens"], 600, "{}", r.pid);
            assert_eq!(
                b["structured_outputs"]["regex"],
                ALT_RE.as_str(),
                "{}",
                r.pid
            );
            let text = b["messages"][0]["content"][0]["text"].as_str().unwrap();
            assert!(text.starts_with("Previous line: "), "{}: {text}", r.pid);
            assert!(text.contains("\nWords: 1:"), "{}: {text}", r.pid);
            assert!(
                text.ends_with("\"candidates\":[{\"expansion\":\"...\",\"conf\":0.9}]}]}."),
                "{}",
                r.pid
            );
        }
    }
}

#[test]
fn abbr_matches_python_on_every_page() {
    let (mut calls, mut expansions) = (0, 0);
    for r in RUNS.iter() {
        let want: Value =
            serde_json::from_str(&read(&format!("recorded/{}.pass.abbr.json", r.pid))).unwrap();
        assert!(
            r.out.alto == want["alto"].as_str().unwrap(),
            "{}: ALTO differs",
            r.pid
        );
        let mut stats = want["stats"].clone();
        for k in ["wall_s", "s_per_page"] {
            stats.as_object_mut().unwrap().remove(k);
        }
        assert_eq!(r.out.stats, stats, "{}: stats", r.pid);
        calls += r.seen.len();
        expansions += want["stats"]["expansions"].as_u64().unwrap();
    }
    assert!(
        calls > 0 && expansions > 0,
        "the fixtures exercise no expansion"
    );
}

// ---- hand-made pages

fn alto(blocks: &str) -> String {
    format!(
        "<?xml version='1.0' encoding='UTF-8'?>\n<alto xmlns=\"http://www.loc.gov/standards/alto/ns-v4#\"><Layout><Page WIDTH=\"100\" HEIGHT=\"60\"><PrintSpace>{blocks}</PrintSpace></Page></Layout></alto>"
    )
}

fn line(id: &str, words: &[&str]) -> String {
    let strs: String = words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            format!(
                "<String CONTENT=\"{w}\" HPOS=\"{}\" VPOS=\"10\" WIDTH=\"10\" HEIGHT=\"20\" WC=\"0.50\"><Glyph CONTENT=\"{}\"/></String>",
                10 + 12 * i,
                &w[..1]
            )
        })
        .collect();
    format!(
        "<TextLine ID=\"{id}\" HPOS=\"10\" VPOS=\"10\" WIDTH=\"40\" HEIGHT=\"20\"><Shape><Polygon POINTS=\"10,10 50,10 50,30 10,30\"/></Shape>{strs}</TextLine>"
    )
}

struct Fake<F: Fn(&ChatRequest) -> Result<ChatReply, String> + Send + Sync>(F);
impl<F: Fn(&ChatRequest) -> Result<ChatReply, String> + Send + Sync> ChatClient for Fake<F> {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        reqs.iter().map(|r| (self.0)(r)).collect()
    }
}

/// One token per character; the piece of a token is that character.
struct Chars;
impl Pieces for Chars {
    fn pieces(&self, ids: &[u32]) -> Result<Vec<String>, String> {
        Ok(ids
            .iter()
            .map(|&i| char::from_u32(i).unwrap().to_string())
            .collect())
    }
}

fn reply(text: &str) -> ChatReply {
    ChatReply {
        text: text.into(),
        token_ids: text.chars().map(|c| c as u32).collect(),
        logprobs: text.chars().map(|_| Some(-0.1)).collect(),
        finish_reason: Some("stop".into()),
        prompt_tokens: 7,
    }
}

fn page() -> image::DynamicImage {
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        100,
        60,
        image::Rgb([200, 200, 200]),
    ))
}

fn run(a: &str, c: &dyn ChatClient) -> Result<AbbrOut, archaic_recipes_transforms::TransformError> {
    abbr(a, &|| Ok(page()), c, &Chars, &AbbrParams::default())
}

#[test]
fn no_candidates_sends_nothing() {
    let a = alto(&format!(
        "<TextBlock>{}</TextBlock>",
        line("l1", &["hola", "mundo"])
    ));
    let o = run(&a, &Fake(|_: &ChatRequest| panic!("no request expected"))).unwrap();
    assert_eq!(o.alto, a);
    assert_eq!(o.stats["abbr_lines_called"], 0);
    assert_eq!(o.stats["expansions"], 0);
}

#[test]
fn stamp_blocks_are_not_read_and_formula_words_are_written_before_the_glyphs() {
    let a = alto(&format!(
        "<TextBlock TYPE=\"stamp\">{}</TextBlock><TextBlock>{}</TextBlock>",
        line("st", &["Sr."]),
        line("l1", &["S.", "M.", "hola"])
    ));
    // the model lists nothing: the formula table alone gives "Su Majestad" to S. M.
    let o = run(
        &a,
        &Fake(|_: &ChatRequest| Ok(reply("{\"text\":\"S. M. hola\",\"expansions\":[]}"))),
    )
    .unwrap();
    assert_eq!(o.stats["abbr_lines_called"], 1);
    assert_eq!(o.stats["formula_only_words"], 2);
    assert_eq!(o.stats["abbr_words"], 2);
    assert!(
        o.alto.contains("<String CONTENT=\"S.\" HPOS=\"10\" VPOS=\"10\" WIDTH=\"10\" HEIGHT=\"20\" WC=\"0.50\"><ALTERNATIVE PURPOSE=\"qwen-expansion WC=0.95\">Su</ALTERNATIVE><Glyph"),
        "{}",
        o.alto
    );
    assert!(
        o.alto.contains(">Majestad</ALTERNATIVE><Glyph"),
        "{}",
        o.alto
    );
    assert!(
        !o.alto.contains(">Señor<"),
        "the stamp line is not expanded"
    );
}

/// The formula path, the fem tag on a real write and the WC floor, against the Python pass run on the same page (oracle/abbr_cases.py).
#[test]
fn formula_gender_and_floor_match_python() {
    let v: Value = serde_json::from_str(&read("oracle/abbr_cases.json")).unwrap();
    let input = v["input"].as_str().unwrap();
    let fake = Fake(|r: &ChatRequest| {
        let Content::Parts(ps) = &r.messages[0].content else {
            panic!()
        };
        let Part::Text(t) = &ps[0] else { panic!() };
        let l = t
            .lines()
            .find_map(|l| l.strip_prefix("This printed line reads: "));
        let a = v["answers"][l.unwrap()].as_str().unwrap();
        let mut r = reply(a);
        r.logprobs = vec![Some(-0.5); a.chars().count()];
        Ok(r)
    });
    for c in v["cases"].as_array().unwrap() {
        let p = AbbrParams::from_json(&json!({"min_wc": c["min_wc"]})).unwrap();
        let o = abbr(input, &|| Ok(page()), &fake, &Chars, &p).unwrap();
        assert_eq!(
            o.alto,
            c["alto"].as_str().unwrap(),
            "min_wc {}",
            c["min_wc"]
        );
        assert_eq!(o.stats, c["stats"], "min_wc {}", c["min_wc"]);
    }
}

#[test]
fn request_failure_fails_the_page() {
    let a = alto(&format!(
        "<TextBlock>{}</TextBlock>",
        line("l1", &["Sr.", "Pérez"])
    ));
    let e = run(
        &a,
        &Fake(|_: &ChatRequest| Err("connection refused".into())),
    )
    .err()
    .expect("a failed request fails the page");
    assert!(e.to_string().contains("connection refused"), "{e}");
}

#[test]
fn params_reject_what_is_not_ported() {
    for bad in [
        json!({"prompt_layout": "block"}),
        json!({"schema": "notext"}),
        json!({"langs": {"p": "en"}}),
        json!({"inflight": 3}),
        json!({"min_wc": 1.5}),
    ] {
        assert!(AbbrParams::from_json(&bad).is_err(), "{bad}");
    }
    assert!(
        AbbrParams::from_json(
            &json!({"prompt_layout": "r5", "schema": "r5", "min_wc": 0.7, "tokenizer": "t.json"})
        )
        .is_ok()
    );
}

#[test]
fn a_page_without_candidate_lines_never_decodes_the_image() {
    let alto = r#"<alto xmlns="http://www.loc.gov/standards/alto/ns-v4#"><Layout><Page WIDTH="10" HEIGHT="10"><PrintSpace/></Page></Layout></alto>"#;
    let bad = || {
        Err(archaic_recipes_transforms::TransformError::Input(
            "bad JPEG".into(),
        ))
    };
    let c = ReplayChat::new(ModelCalls::from_values(vec![]), MODEL, PixelTol::Exact);
    assert!(abbr(alto, &bad, &c, &Chars, &AbbrParams::default()).is_ok());
}
