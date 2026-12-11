//! read_lines against the recorded Python pass: every request the transform builds is one the Python sent (images within the decode
//! tolerance), and from the model's answers on the ALTO, sidecar and stats are exact.
use archaic_recipes_testkit::{
    ModelCalls, PixelTol, ReplayChat, image, normalise_request, pids, read,
};
use archaic_recipes_transforms::chat::{ChatClient, ChatReply, ChatRequest, Content, Part};
use archaic_recipes_transforms::read_lines::{ReadLinesOut, ReadLinesParams, read_lines};
use archaic_recipes_transforms::tokenizer::Pieces;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};

const MODEL: &str = "Qwen/Qwen3-VL-8B-Instruct";

/// The recorded pieces by token ids: recorded in the order of the model calls, which is not the line order the transform asks in.
struct RecordedPieces(HashMap<Vec<u32>, Vec<String>>);

impl RecordedPieces {
    fn load(pid: &str) -> Self {
        let calls: Vec<Value> = serde_json::from_str(&read(&format!(
            "recorded/{pid}.read_lines.model_calls.json"
        )))
        .unwrap();
        let pieces: Vec<Vec<String>> =
            serde_json::from_str(&read(&format!("recorded/{pid}.read_lines.pieces.json"))).unwrap();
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
    out: ReadLinesOut,
    seen: Vec<Value>,
    recorded: Vec<Value>,
}

static RUNS: LazyLock<Vec<Run>> = LazyLock::new(|| {
    pids()
        .into_iter()
        .map(|pid| {
            let alto = read(&format!("oracle/{pid}.layoutfix.alto.xml"));
            let pero: Value =
                serde_json::from_str(&read(&format!("recorded/{pid}.pero.json"))).unwrap();
            let raw: BTreeMap<String, String> =
                serde_json::from_value(pero["raw"].clone()).unwrap();
            let calls = ModelCalls::load(&pid, "read_lines").expect("recorded read_lines calls");
            let recorded = calls.requests();
            let spy = Spy {
                inner: ReplayChat::new(calls, MODEL, PixelTol::Thumb(2.0)),
                seen: Mutex::default(),
            };
            let out = read_lines(
                &alto,
                &image(&pid),
                &raw,
                &spy,
                &RecordedPieces::load(&pid),
                &pid,
                &ReadLinesParams::default(),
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
        // the replay matched every request to a recorded call (it panics otherwise) and used each one (`done`), so the counts must agree
        assert_eq!(r.seen.len(), r.recorded.len(), "{}: request count", r.pid);
        for b in &r.seen {
            let cap = b["max_tokens"].as_u64().unwrap();
            let img = &b["messages"][0]["content"][0]["image_url"];
            let (w, h) = (img["w"].as_u64().unwrap(), img["h"].as_u64().unwrap());
            assert_eq!(
                cap,
                512.min(32 + 4 * w.div_ceil(h.max(1))),
                "{}: max_tokens",
                r.pid
            );
            assert_eq!(
                b["messages"][0]["content"][1]["text"],
                "transcribe only the one text line in this image; output exactly one line"
            );
        }
    }
}

#[test]
fn parts_match_the_oracle() {
    for r in RUNS.iter() {
        let want: Vec<Value> = serde_json::from_str(&read(&format!(
            "oracle/{}.read_lines.pero_lines.json",
            r.pid
        )))
        .unwrap();
        assert_eq!(r.out.sidecar.len(), want.len(), "{}: lines", r.pid);
        for (g, w) in r.out.sidecar.iter().zip(&want) {
            assert_eq!(g, w, "{}: line {}", r.pid, w["line_id"]);
        }
    }
}

#[test]
fn read_lines_matches_python_on_every_page() {
    let (mut fallbacks, mut proportional) = (0, 0);
    for r in RUNS.iter() {
        let want: Value =
            serde_json::from_str(&read(&format!("recorded/{}.pass.read_lines.json", r.pid)))
                .unwrap();
        assert!(
            r.out.alto == want["alto"].as_str().unwrap(),
            "{}: ALTO differs",
            r.pid
        );
        let ids: Vec<&str> = r.out.pero_fallback_ids.iter().map(String::as_str).collect();
        assert_eq!(
            json!(ids),
            want["extra"]["pero_fallback_ids"],
            "{}: pero_fallback_ids",
            r.pid
        );
        let mut stats = want["stats"].clone();
        for k in ["wall_s", "s_per_page", "gpu_peak_mb", "vllm"] {
            stats.as_object_mut().unwrap().remove(k);
        }
        assert_eq!(r.out.stats, stats, "{}: stats", r.pid);
        fallbacks += ids.len();
        proportional += want["stats"]["words_proportional_geometry"]
            .as_u64()
            .unwrap();
    }
    assert!(
        fallbacks > 0 && proportional > 0,
        "the fixtures exercise no fallback or proportional geometry"
    );
}

// ---- hand-made pages

fn alto(lines: &str) -> String {
    format!(
        "<?xml version='1.0' encoding='UTF-8'?>\n<alto xmlns=\"http://www.loc.gov/standards/alto/ns-v4#\"><Layout><Page WIDTH=\"100\" HEIGHT=\"60\"><PrintSpace>{lines}</PrintSpace></Page></Layout></alto>"
    )
}

fn line(id: &str, hpos: i64, poly: Option<&str>, text: &str) -> String {
    let shape = poly.map_or(String::new(), |p| {
        format!("<Shape><Polygon POINTS=\"{p}\"/></Shape>")
    });
    format!(
        "<TextLine ID=\"{id}\" HPOS=\"{hpos}\" VPOS=\"10\" WIDTH=\"40\" HEIGHT=\"20\">{shape}<String CONTENT=\"{text}\" HPOS=\"{hpos}\" VPOS=\"10\" WIDTH=\"40\" HEIGHT=\"20\" WC=\"0.50\"/></TextLine>"
    )
}

const BOX: &str = "10,10 50,10 50,30 10,30";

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

struct Fake<F: Fn(&ChatRequest) -> Result<ChatReply, String> + Send + Sync>(F);
impl<F: Fn(&ChatRequest) -> Result<ChatReply, String> + Send + Sync> ChatClient for Fake<F> {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        reqs.iter().map(|r| (self.0)(r)).collect()
    }
}

fn reply(text: &str, finish: &str) -> ChatReply {
    ChatReply {
        text: text.into(),
        token_ids: text.chars().map(|c| c as u32).collect(),
        logprobs: text.chars().map(|_| Some(-0.25)).collect(),
        finish_reason: Some(finish.into()),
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

fn run(
    a: &str,
    c: &dyn ChatClient,
) -> Result<ReadLinesOut, archaic_recipes_transforms::TransformError> {
    read_lines(
        a,
        &page(),
        &BTreeMap::new(),
        c,
        &Chars,
        "p",
        &ReadLinesParams::default(),
    )
}

#[test]
fn undecodable_polygon_and_tiny_lines_are_skipped_like_python() {
    let sizes = Mutex::new(vec![]);
    let c = Fake(|r: &ChatRequest| {
        let Content::Parts(ps) = &r.messages[0].content else {
            panic!()
        };
        let Part::Image(im) = &ps[0] else { panic!() };
        sizes.lock().unwrap().push((im.width(), im.height()));
        Ok(reply("ab", "stop"))
    });
    let lines = [
        line("no_shape", 0, None, "x"),
        line("two_points", 0, Some("1,1 5,5"), "x"),
        line("ok", 0, Some(BOX), "ab"),
        line("tiny", 0, Some("5,5 5,5 5,5"), "x"),
        // a table cell is read per cell by another pass: not a line of this pass at all
        format!(
            "<TextBlock TYPE=\"table_cell\">{}</TextBlock>",
            line("cell", 0, Some(BOX), "x")
        ),
    ]
    .concat();
    let out = run(&alto(&lines), &c).unwrap();
    // the tiny crop (3x3 with the pad) is resized up to 4x4, the two polygonless lines are not read
    assert_eq!(*sizes.lock().unwrap(), vec![(43, 23), (4, 4)]);
    let src: Vec<(&str, &str)> = out
        .sidecar
        .iter()
        .map(|r| {
            (
                r["line_id"].as_str().unwrap(),
                r["source"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        src,
        [
            ("no_shape", "pero"),
            ("two_points", "pero"),
            ("ok", "qwen"),
            ("tiny", "qwen")
        ]
    );
    assert_eq!(out.sidecar[0]["guard"], json!({"not_read": true}));
    assert_eq!(
        (out.stats["lines"].as_u64(), out.stats["textlines"].as_u64()),
        (Some(2), Some(4))
    );
    assert_eq!(out.stats["empty_fallback_pero"], 2);
    assert_eq!(out.pero_fallback_ids, ["no_shape", "two_points"]);
}

#[test]
fn finish_reason_length_feeds_the_loop_guard() {
    let a = alto(&line("l1", 0, Some(BOX), "hola mundo"));
    let out = run(
        &a,
        &Fake(|_: &ChatRequest| Ok(reply("hola mundo", "length"))),
    )
    .unwrap();
    assert_eq!(out.sidecar[0]["guard"], json!({"loop": ["cap_hit"]}));
    assert_eq!(out.sidecar[0]["source"], "pero_fallback");
    assert_eq!(
        (
            out.stats["cap_hit"].as_u64(),
            out.stats["loop_fallback"].as_u64()
        ),
        (Some(1), Some(1))
    );
    assert_eq!(out.pero_fallback_ids, ["l1"]);
    // the same answer without the cut is accepted, with Qwen's confidences
    let ok = run(&a, &Fake(|_: &ChatRequest| Ok(reply("hola mundo", "stop")))).unwrap();
    assert_eq!(ok.sidecar[0]["source"], "qwen");
    assert!(
        ok.alto.contains("CONTENT=\"hola\"") && ok.alto.contains("WC=\"0.7788\""),
        "{}",
        ok.alto
    );
}

#[test]
fn request_failure_fails_the_page() {
    let a = alto(&line("l1", 0, Some(BOX), "hola"));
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
    assert!(ReadLinesParams::from_json(&json!({"LINE_PROMPT": "json_pure"})).is_err());
    assert!(ReadLinesParams::from_json(&json!({"CROP": "band"})).is_err());
    assert!(ReadLinesParams::from_json(&json!({"nope": 1})).is_err());
    assert!(ReadLinesParams::from_json(&json!({"tall_line": -1})).is_err());
    assert!(ReadLinesParams::from_json(&json!({"LINE_PROMPT": "current", "CROP": "polygon", "tall_line": 0, "tokenizer": "t.json"})).is_ok());
}
