use archaic_recipes_run::vllm_http::{Conc, HttpChat};
use archaic_recipes_testkit::*;
use archaic_recipes_transforms::chat::{ChatClient, ChatRequest, Msg, Part};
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
            system: false,
            parts: vec![Part::Image(im), Part::Text(text.into())],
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
fn normaliser_agrees_with_the_python_vector() {
    let png =
        std::fs::read(repo().join("crates/archaic-recipes-testkit/tests/data/vector.png")).unwrap();
    use base64::{Engine, engine::general_purpose::STANDARD};
    let got = normalise_request(&body_with(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(png)
    )));
    let want: Value = serde_json::from_str(
        &std::fs::read_to_string(
            repo().join("crates/archaic-recipes-testkit/tests/data/vector.normalised.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(got["messages"][0]["content"][0]["image_url"], want);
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

#[test]
fn to_body_matches_the_recorded_python_requests() {
    let mut n = 0;
    for pid in pids() {
        for pass in ["read_lines", "abbr", "tables", "describe"] {
            let Some(c) = ModelCalls::load(&pid, pass) else {
                continue;
            };
            for (i, call) in c.requests().iter().enumerate() {
                // blank images of the recorded size: only the data URL differs from the Python body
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
    if n == 0 {
        // phase B: switch to `skip(..)` (panics under CI) once the model calls are recorded
        eprintln!("SKIPPED to_body vs recorded Python requests: no model_calls.json yet");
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
