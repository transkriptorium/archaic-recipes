use archaic_recipes_run::vllm_http::{Conc, HttpChat};
use archaic_recipes_testkit::*;
use archaic_recipes_transforms::chat::{ChatClient, ChatRequest, Content, Msg, Part, Role};
use image::{ImageEncoder, RgbImage, codecs::png};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn pic(tweak: bool) -> RgbImage {
    let mut im = RgbImage::from_fn(40, 20, |x, y| {
        image::Rgb([(x * 6) as u8, (y * 12) as u8, ((x + y) % 256) as u8])
    });
    if tweak {
        im.get_pixel_mut(3, 3).0[0] ^= 1;
    }
    im
}

fn req(im: RgbImage, text: &str) -> ChatRequest {
    ChatRequest {
        messages: vec![Msg {
            role: Role::User,
            content: Content::Parts(vec![Part::Image(im), Part::Text(text.into())]),
        }],
        max_tokens: 5,
        regex: None,
    }
}

fn norm(r: &ChatRequest) -> Value {
    normalise_request(&r.to_body("Qwen/Qwen3-VL-8B-Instruct"))
}

fn png_at(im: &RgbImage, c: png::CompressionType) -> String {
    let mut b = vec![];
    png::PngEncoder::new_with_quality(&mut b, c, png::FilterType::NoFilter)
        .write_image(im, im.width(), im.height(), image::ExtendedColorType::Rgb8)
        .unwrap();
    use base64::{Engine, engine::general_purpose::STANDARD};
    format!("data:image/png;base64,{}", STANDARD.encode(b))
}

fn body_with(url: String) -> Value {
    json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": url}}]}]})
}

fn calls_for(r: &ChatRequest, answer: &str) -> ModelCalls {
    ModelCalls::from_values(vec![json!({"request": norm(r), "response": {
        "choices": [{"message": {"content": answer}, "finish_reason": "stop",
            "logprobs": {"content": [{"token": "token_id:7", "logprob": -0.1}]}}], "usage": {"prompt_tokens": 3}}})])
}

#[test]
fn png_and_resaved_png_normalise_equal() {
    let im = pic(false);
    let a = normalise_request(&body_with(png_at(&im, png::CompressionType::Fast)));
    let b = normalise_request(&body_with(png_at(&im, png::CompressionType::Best)));
    assert_eq!(a, b);
}

#[test]
fn one_pixel_change_changes_the_hash() {
    let (a, b) = (norm(&req(pic(false), "x")), norm(&req(pic(true), "x")));
    let (a, b) = (
        &a["messages"][0]["content"][0]["image_url"],
        &b["messages"][0]["content"][0]["image_url"],
    );
    assert_ne!(a["rgb_sha256"], b["rgb_sha256"]);
}

#[test]
fn normaliser_agrees_with_the_python_vectors() {
    // vector: 40x20; small: 5x3, below 16 px, so cells collapse to one pixel
    for name in ["vector", "small"] {
        let d = repo().join("crates/archaic-recipes-testkit/tests/data");
        let png = std::fs::read(d.join(format!("{name}.png"))).unwrap();
        use base64::{Engine, engine::general_purpose::STANDARD};
        let got = normalise_request(&body_with(format!(
            "data:image/png;base64,{}",
            STANDARD.encode(png)
        )));
        let want: Value = serde_json::from_str(
            &std::fs::read_to_string(d.join(format!("{name}.normalised.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            got["messages"][0]["content"][0]["image_url"], want,
            "{name}"
        );
    }
}

#[test]
fn thumb_tolerance_accepts_one_unit_and_rejects_ten() {
    let r = req(pic(false), "x");
    let recorded = |d: u8| {
        let mut n = norm(&r);
        for t in n["messages"][0]["content"][0]["image_url"]["thumb"]
            .as_array_mut()
            .unwrap()
        {
            *t = json!(t.as_u64().unwrap() + u64::from(d));
        }
        n["messages"][0]["content"][0]["image_url"]["rgb_sha256"] = json!("other");
        ModelCalls::from_values(vec![json!({"request": n, "response": {}})])
    };
    let n = norm(&r);
    assert!(recorded(1).answer(&n, PixelTol::Thumb(1.0)).is_ok());
    assert!(recorded(10).answer(&n, PixelTol::Thumb(1.0)).is_err());
    assert!(recorded(1).answer(&n, PixelTol::Exact).is_err());
}

#[test]
#[should_panic(expected = "messages[0].content[1].text")]
fn miss_panics_with_the_differing_path() {
    let chat = ReplayChat::new(
        calls_for(&req(pic(false), "a"), "ok"),
        "Qwen/Qwen3-VL-8B-Instruct",
        PixelTol::Exact,
    );
    let _ = chat.chat(&req(pic(false), "b"));
}

#[test]
#[should_panic(expected = "never used")]
fn unused_recorded_call_fails_done() {
    ReplayChat::new(
        calls_for(&req(pic(false), "a"), "ok"),
        "Qwen/Qwen3-VL-8B-Instruct",
        PixelTol::Exact,
    )
    .done();
}

#[test]
fn replay_answers_and_done_passes() {
    let r = req(pic(false), "a");
    let chat = ReplayChat::new(
        calls_for(&r, "hola"),
        "Qwen/Qwen3-VL-8B-Instruct",
        PixelTol::Exact,
    );
    let a = chat.chat(&r).unwrap();
    assert_eq!((a.text.as_str(), a.token_ids), ("hola", vec![7]));
    chat.done();
}

/// Bodies shaped as the Python passes build them (qwen_lines.py, abbr_pass.py, table_pass.py): string system and assistant turns, string user turns, mixed parts.
fn python_bodies() -> Vec<Value> {
    let img = png_at(&pic(false), png::CompressionType::Fast);
    let im = || json!({"type": "image_url", "image_url": {"url": img}});
    let t = |x: &str| json!({"type": "text", "text": x});
    let base = |messages: Vec<Value>, extra: Value| {
        let mut b = json!({"model": "Qwen/Qwen3-VL-8B-Instruct", "messages": messages, "temperature": 0.0,
            "max_tokens": 64, "n": 1, "logprobs": true, "top_logprobs": 0, "return_tokens_as_token_ids": true});
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    vec![
        // LINE_PROMPT current
        base(
            vec![json!({"role": "user", "content": [im(), t("Read")]})],
            json!({}),
        ),
        // json prompts: system string, text then image, regex
        base(
            vec![
                json!({"role": "system", "content": "paleographer"}),
                json!({"role": "user", "content": [t("instr"), im()]}),
            ],
            json!({"structured_outputs": {"regex": "a+"}}),
        ),
        // abbr dialog: system string, string user, assistant string, then the user turn with parts
        base(
            vec![
                json!({"role": "system", "content": "rules"}),
                json!({"role": "user", "content": "This printed line reads: x\nWords: 1:x"}),
                json!({"role": "assistant", "content": "{\"a\": 1}"}),
                json!({"role": "user", "content": [t("var"), im()]}),
            ],
            json!({}),
        ),
        // abbr block layout: one stacked-crops image after the text, with a regex
        base(
            vec![json!({"role": "user", "content": [t("[1]\nx\n\n[2]\ny"), im()]})],
            json!({"structured_outputs": {"regex": "b+"}}),
        ),
        // sysrepeat: system string, user text then crop; systail: text, crop, then the short task
        base(
            vec![
                json!({"role": "system", "content": "instr"}),
                json!({"role": "user", "content": [t("var\n\nshort"), im()]}),
            ],
            json!({}),
        ),
        base(
            vec![
                json!({"role": "system", "content": "instr"}),
                json!({"role": "user", "content": [t("var"), im(), t("short")]}),
            ],
            json!({}),
        ),
        // rulesuser: several text parts around the crop
        base(
            vec![json!({"role": "user", "content": [t("rules"), im(), t("var")]})],
            json!({}),
        ),
    ]
}

#[test]
fn to_body_round_trips_the_python_shapes() {
    for (i, body) in python_bodies().iter().enumerate() {
        let recorded = normalise_request(body);
        let ours =
            normalise_request(&request_from_body(&recorded).to_body("Qwen/Qwen3-VL-8B-Instruct"));
        // the rebuilt crop is blank: only the pixels may differ
        let ok = ModelCalls::from_values(vec![json!({"request": recorded, "response": {}})])
            .answer(&ours, PixelTol::Thumb(f64::INFINITY));
        assert!(ok.is_ok(), "shape {i}: {ok:?}");
    }
}

#[test]
fn to_body_matches_the_recorded_python_requests() {
    let (mut files, mut n) = (0, 0);
    for pid in pids() {
        for pass in ["read_lines", "abbr", "tables", "describe"] {
            let Some(c) = ModelCalls::load(&pid, pass) else {
                continue;
            };
            files += 1;
            for (i, call) in c.requests().iter().enumerate() {
                let ours = normalise_request(
                    &request_from_body(call).to_body("Qwen/Qwen3-VL-8B-Instruct"),
                );
                let ok = ModelCalls::from_values(vec![json!({"request": call, "response": {}})])
                    .answer(&ours, PixelTol::Thumb(f64::INFINITY));
                assert!(ok.is_ok(), "{pid} {pass} call {i}: {ok:?}");
                n += 1;
            }
        }
    }
    if files == 0 {
        // phase B: switch to `skip(..)` (panics under CI) once the model calls are recorded
        eprintln!("SKIPPED to_body vs recorded Python requests: no model_calls.json yet");
    } else {
        assert_eq!(
            files,
            12 * 4,
            "12 pages x the four passes that call the model"
        );
        assert!(n > 0);
    }
}

#[test]
fn identical_requests_each_get_their_recorded_call() {
    let r = req(pic(false), "a");
    let resp =
        |t: &str| json!({"choices": [{"message": {"content": t}, "logprobs": {"content": []}}]});
    let c = ModelCalls::from_values(vec![
        json!({"request": norm(&r), "response": resp("one")}),
        json!({"request": norm(&r), "response": resp("two")}),
    ]);
    let chat = ReplayChat::new(c, "Qwen/Qwen3-VL-8B-Instruct", PixelTol::Exact);
    assert_eq!(chat.chat(&r).unwrap().text, "one");
    assert_eq!(chat.chat(&r).unwrap().text, "two");
    assert_eq!(chat.chat(&r).unwrap().text, "two"); // a repeat past the recorded count falls back to a used call
    chat.done();
}

#[test]
fn concurrent_identical_requests_take_different_calls() {
    let r = req(pic(false), "a");
    let resp =
        |t: &str| json!({"choices": [{"message": {"content": t}, "logprobs": {"content": []}}]});
    for _ in 0..50 {
        let c = ModelCalls::from_values(vec![
            json!({"request": norm(&r), "response": resp("one")}),
            json!({"request": norm(&r), "response": resp("two")}),
        ]);
        let n = norm(&r);
        let got: Vec<Value> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..2)
                .map(|_| s.spawn(|| c.answer(&n, PixelTol::Exact).unwrap()))
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_ne!(got[0], got[1]);
        assert!(c.unused().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mock_vllm_answers_the_http_client_and_reports_a_miss() {
    let r = req(pic(false), "a");
    let app = mock_vllm(Arc::new(calls_for(&r, "hola")), PixelTol::Exact);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let chat = HttpChat::new(
        &url,
        reqwest::Client::new(),
        Duration::from_secs(5),
        Conc::default(),
    )
    .with_backoff(|_| Duration::ZERO);
    let miss = req(pic(false), "b");
    let (hit, bad) = tokio::task::spawn_blocking(move || (chat.chat(&r), chat.chat(&miss)))
        .await
        .unwrap();
    assert_eq!(hit.unwrap().text, "hola");
    assert!(bad.is_err());
}
