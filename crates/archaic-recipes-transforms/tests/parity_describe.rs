//! describe against the recorded Python pass (the 12 fixture pages: every request is one the Python sent, the records equal the recorded ones),
//! against the real Python on hand-made pages (`oracle/describe_cases.py`) and the grounding functions against `oracle/describe_vectors.py`.
use archaic_recipes_testkit::{ModelCalls, PixelTol, ReplayChat, image, pids, read};
use archaic_recipes_transforms::chat::{ChatClient, ChatReply, ChatRequest, Content, Part};
use archaic_recipes_transforms::describe::{DescribeParams, MODEL, describe};
use archaic_recipes_transforms::describe_grounding::{date_es, ground, ground2};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{LazyLock, Mutex};

/// What the transform sent: prompt, token limit, crop size and the hash of its pixels.
#[derive(Clone, Debug, PartialEq)]
struct Sent {
    text: String,
    max_tokens: u32,
    size: (u32, u32),
    sha256: String,
}

fn sent(r: &ChatRequest) -> Sent {
    let Content::Parts(ps) = &r.messages[0].content else {
        panic!("parts expected")
    };
    let (mut text, mut size, mut sha256) = (String::new(), (0, 0), String::new());
    for p in ps {
        match p {
            Part::Text(t) => text = t.clone(),
            Part::Image(im) => {
                size = im.dimensions();
                sha256 = format!("{:x}", Sha256::digest(im.as_raw()));
            }
        }
    }
    Sent {
        text,
        max_tokens: r.max_tokens,
        size,
        sha256,
    }
}

/// Answers from the recording and keeps what it was asked.
struct Spy {
    inner: ReplayChat,
    seen: Mutex<Vec<Sent>>,
}

impl ChatClient for Spy {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        self.seen.lock().unwrap().extend(reqs.iter().map(sent));
        self.inner.chat_many(reqs)
    }
}

/// Answers in order from a table: the first batch is the descriptions, the second the lettering.
struct Script {
    replies: Vec<Vec<(String, u64, usize)>>,
    batch: Mutex<usize>,
    seen: Mutex<Vec<Sent>>,
}

impl ChatClient for Script {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        self.seen.lock().unwrap().extend(reqs.iter().map(sent));
        let mut b = self.batch.lock().unwrap();
        let rs = &self.replies[*b];
        *b += 1;
        assert_eq!(rs.len(), reqs.len());
        rs.iter()
            .map(|(t, n_in, n_out)| {
                Ok(ChatReply {
                    text: t.clone(),
                    token_ids: vec![0; *n_out],
                    logprobs: vec![],
                    finish_reason: None,
                    prompt_tokens: *n_in,
                })
            })
            .collect()
    }
}

fn masked(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("seconds");
        o.remove("generated_at");
    }
    v
}

struct Run {
    pid: String,
    seen: Vec<Sent>,
    recorded: Vec<Value>,
    records: Vec<Value>,
    stats: Value,
    alto: String,
}

fn recorded(pid: &str) -> Value {
    serde_json::from_str(&read(&format!("recorded/{pid}.pass.describe.json"))).unwrap()
}

/// The model snapshot the recording names.
static REVISION: LazyLock<String> = LazyLock::new(|| {
    pids()
        .iter()
        .find_map(|p| {
            recorded(p)["extra"]["descriptions"][0]["model_revision"]
                .as_str()
                .map(String::from)
        })
        .expect("a recorded description")
});

static RUNS: LazyLock<Vec<Run>> = LazyLock::new(|| {
    pids()
        .into_iter()
        .map(|pid| {
            let calls = ModelCalls::load(&pid, "describe").expect("recorded describe calls");
            let recorded = calls.requests();
            let spy = Spy {
                inner: ReplayChat::new(calls, MODEL, PixelTol::Thumb(2.0)),
                seen: Mutex::default(),
            };
            // what the recipe feeds describe: the Python tables output
            let tables: Value =
                serde_json::from_str(&read(&format!("recorded/{pid}.pass.tables.json"))).unwrap();
            let p = DescribeParams {
                model_revision: Some(REVISION.clone()),
                ..Default::default()
            };
            let (alto, records, stats) = describe(
                tables["alto"].as_str().unwrap(),
                &|| Ok(image(&pid)),
                &pid,
                &spy,
                &p,
            )
            .unwrap();
            spy.inner.done();
            assert_eq!(
                alto,
                tables["alto"].as_str().unwrap(),
                "{pid}: ALTO changed"
            );
            Run {
                seen: spy.seen.into_inner().unwrap(),
                pid,
                recorded,
                records,
                stats,
                alto,
            }
        })
        .collect()
});

#[test]
fn requests_match_the_recording() {
    let mut total = 0;
    for r in RUNS.iter() {
        // the replay matched every request to a recorded call (it panics otherwise) and used each one (`done`)
        assert_eq!(r.seen.len(), r.recorded.len(), "{}: request count", r.pid);
        let n = r.seen.len() / 2;
        assert_eq!(n, r.records.len(), "{}: two calls per illustration", r.pid);
        for (i, (d, lt)) in r.seen[..n].iter().zip(&r.seen[n..]).enumerate() {
            let theme = r.pid.split("__").next().unwrap();
            assert_eq!(d.max_tokens, 400, "{}", r.pid);
            assert!(
                d.text.starts_with(&format!(
                    "Esta es una ilustración de una página de «{theme}», .\n"
                )),
                "{}: {}",
                r.pid,
                d.text
            );
            assert!(
                d.text
                    .contains("Texto de la página (primero el texto más cercano")
            );
            assert_eq!(
                r.records[i]["caption"].is_string(),
                d.text.contains("Pie de la ilustración: «")
            );
            assert_eq!(
                (lt.max_tokens, lt.text.as_str()),
                (
                    128,
                    "transcribe any lettering visible in this image; output only the text, or nothing"
                )
            );
            assert_eq!(d.size, lt.size);
        }
        total += n;
    }
    assert!(total >= 2, "the fixtures exercise no illustration");
}

#[test]
fn records_match_python() {
    let mut n = 0;
    for r in RUNS.iter() {
        let want = recorded(&r.pid);
        let want_recs: Vec<Value> = want["extra"]["descriptions"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(masked)
            .collect();
        let got: Vec<Value> = r.records.iter().cloned().map(masked).collect();
        assert_eq!(got, want_recs, "{}: records", r.pid);
        assert_eq!(r.alto, want["alto"].as_str().unwrap_or(&r.alto));
        let mut stats = want["stats"].clone();
        for k in [
            "wall_s",
            "region_text_wall_s",
            "s_per_region",
            "gpu_peak_mb",
            "vllm",
        ] {
            stats.as_object_mut().unwrap().remove(k);
        }
        let mut mine = r.stats.clone();
        for k in ["wall_s", "region_text_wall_s", "s_per_region"] {
            mine.as_object_mut().unwrap().remove(k);
        }
        assert_eq!(mine, stats, "{}: stats", r.pid);
        n += got.len();
    }
    assert!(n >= 2, "the fixtures exercise no illustration");
}

#[test]
fn grounding_table() {
    let v: Value = serde_json::from_str(&read("oracle/describe_vectors.json")).unwrap();
    let strs = |x: &Value| -> Vec<String> {
        x.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    let pair = |(a, b): (Vec<String>, Vec<String>)| json!([a, b]);
    let (mut flagged, mut impossible) = (0, 0);
    for c in v["cases"].as_array().unwrap() {
        let (d, s) = (c["desc"].as_str().unwrap(), c["src"].as_str().unwrap());
        assert_eq!(pair(ground(d, s)), c["ground"], "ground({d:?}, {s:?})");
        assert_eq!(pair(ground2(d, s)), c["ground2"], "ground2({d:?}, {s:?})");
        flagged += usize::from(!strs(&c["ground2"][0]).is_empty());
        impossible += usize::from(!strs(&c["ground2"][1]).is_empty());
    }
    assert!(flagged > 20 && impossible > 5, "{flagged} {impossible}");
    for c in v["date_es"].as_array().unwrap() {
        assert_eq!(
            date_es(c["iso"].as_str().unwrap()),
            c["want"],
            "{}",
            c["iso"]
        );
    }
}

// ---- hand-made pages, against the real Python

struct Case {
    name: String,
    out: Vec<Value>,
    want: Vec<Value>,
    sent: Vec<Sent>,
    want_sent: Vec<Sent>,
    alto: String,
    want_alto: String,
}

static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    let cases: Vec<Value> = serde_json::from_str(&read("oracle/describe_cases.json")).unwrap();
    cases
        .iter()
        .map(|c| {
            let rep = |k: &str| -> Vec<(String, u64, usize)> {
                c[k].as_array()
                    .unwrap()
                    .iter()
                    .map(|r| {
                        (
                            r[0].as_str().unwrap().into(),
                            r[1].as_u64().unwrap(),
                            r[2].as_u64().unwrap() as usize,
                        )
                    })
                    .collect()
            };
            let chat = Script {
                replies: vec![rep("desc"), rep("lt")],
                batch: Mutex::new(0),
                seen: Mutex::default(),
            };
            let png = archaic_recipes_testkit::bne()
                .join("oracle")
                .join(c["image"].as_str().unwrap());
            let p = DescribeParams {
                max_len: c["max_len"].as_u64().unwrap() as usize,
                ..Default::default()
            };
            let alto = c["alto"].as_str().unwrap();
            let (got_alto, recs, _) = describe(
                alto,
                &|| Ok(image::open(&png).unwrap()),
                c["key"].as_str().unwrap(),
                &chat,
                &p,
            )
            .unwrap();
            let seen = chat.seen.into_inner().unwrap();
            let want_sent = c["calls"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| Sent {
                    text: k["text"].as_str().unwrap().into(),
                    max_tokens: k["max_tokens"].as_u64().unwrap() as u32,
                    size: (
                        k["size"][0].as_u64().unwrap() as u32,
                        k["size"][1].as_u64().unwrap() as u32,
                    ),
                    sha256: k["sha256"].as_str().unwrap().into(),
                })
                .collect();
            Case {
                name: c["name"].as_str().unwrap().into(),
                out: recs.into_iter().map(masked).collect(),
                want: c["records"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .cloned()
                    .map(masked)
                    .collect(),
                sent: seen,
                want_sent,
                alto: got_alto,
                want_alto: alto.into(),
            }
        })
        .collect()
});

fn case(name: &str) -> &'static Case {
    CASES.iter().find(|c| c.name == name).unwrap()
}

#[test]
fn hand_pages_match_the_python() {
    for c in CASES.iter() {
        assert_eq!(c.out, c.want, "{}: records", c.name);
        assert_eq!(
            c.sent, c.want_sent,
            "{}: requests (prompt, size and crop pixels)",
            c.name
        );
        assert_eq!(c.alto, c.want_alto, "{}: ALTO", c.name);
    }
}

#[test]
fn caption_pairing_by_gap() {
    let c = case("captions");
    // the near figure title (two lines) pairs with the first illustration; the only other one is farther than the limit from the second
    assert_eq!(
        c.out[0]["caption"],
        "Fig. 1. El taller de Gumersindo Azcarate"
    );
    assert_eq!(c.out[1]["caption"], Value::Null);
    // the strip of the facing page is no context, and the page key is the sanitised id
    assert!(c.sent.iter().all(|s| !s.text.contains("Zutano")));
    assert_eq!(c.out[0]["page_key"], "mi_tema__u_1__p0001");
    assert!(
        c.sent[0]
            .text
            .starts_with("Esta es una ilustración de una página de «mi_tema», .\n")
    );
}

#[test]
fn big_crop_is_lanczos_downscaled_and_flagged() {
    let c = case("downscaled");
    assert_eq!(c.sent[0].size, (35, 28));
    assert_eq!(c.out[0]["downscaled"], true);
    assert!(c.out[1].get("downscaled").is_none());
    assert_eq!(c.sent[0].sha256, c.want_sent[0].sha256);
}

#[test]
fn page_without_illustrations_gives_empty_list() {
    let c = case("no_illustrations");
    assert!(c.out.is_empty() && c.sent.is_empty());
    assert_eq!(c.alto, c.want_alto);
}

#[test]
fn title_is_the_theme_of_the_page_id() {
    for r in RUNS.iter().filter(|r| !r.records.is_empty()) {
        assert!(
            r.seen[0]
                .text
                .contains(&format!("«{}»", r.pid.split("__").next().unwrap()))
        );
    }
}

#[test]
fn page_text_is_capped_with_an_ellipsis() {
    let c = case("long_context");
    assert!(c.sent[0].text.contains(" …»"));
    assert_eq!(c.out[0]["context_chars"], c.want[0]["context_chars"]);
}

#[test]
fn unknown_param_is_rejected() {
    for k in [
        "zones",
        "desc_wc",
        "rescore",
        "reflag",
        "desc_langs",
        "anything",
    ] {
        assert!(
            DescribeParams::from_json(&json!({ k: true })).is_err(),
            "{k}"
        );
    }
    assert!(DescribeParams::from_json(&json!({"model": "other"})).is_err());
    assert!(DescribeParams::from_json(&json!({"max_len": 4096})).is_err());
    let p = DescribeParams::from_json(
        &json!({"max_len": 8192, "ctx_cap": 10, "now": "x", "model_revision": "r"}),
    )
    .unwrap();
    assert_eq!((p.max_len, p.ctx_cap), (8192, 10));
    assert!(DescribeParams::from_json(&Value::Null).is_ok());
}
