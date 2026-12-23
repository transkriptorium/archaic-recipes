use archaic_recipes_core::chat::{ChatClient, ChatRequest, Content, Msg, Part, Role};
use archaic_recipes_run::vllm_http::{Conc, HttpChat};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use image::RgbImage;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

type Seen = Arc<Mutex<Vec<Value>>>;

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

fn reply(token: &str) -> Value {
    json!({"choices": [{"message": {"content": "hola"}, "finish_reason": "stop",
        "logprobs": {"content": [{"token": token, "logprob": -0.5}]}}], "usage": {"prompt_tokens": 7}})
}

fn req() -> ChatRequest {
    ChatRequest {
        messages: vec![Msg {
            role: Role::User,
            content: Content::Parts(vec![Part::Text("hi".into())]),
        }],
        max_tokens: 9,
        regex: None,
    }
}

fn chat(url: &str, conc: usize) -> Arc<HttpChat> {
    Arc::new(
        HttpChat::new(
            url,
            reqwest::Client::new(),
            Duration::from_secs(10),
            Conc::try_from(conc).unwrap(),
        )
        .with_backoff(|_| Duration::ZERO),
    )
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn body_matches_the_python_client() {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(s): State<Seen>, Json(b): Json<Value>| async move {
                s.lock().unwrap().push(b);
                Json(reply("token_id:5"))
            }),
        )
        .with_state(seen.clone());
    let url = serve(app).await;
    let mut im = RgbImage::new(1, 1);
    im.put_pixel(0, 0, image::Rgb([10, 20, 30]));
    let r = ChatRequest {
        messages: vec![
            Msg {
                role: Role::System,
                content: Content::Text("sys".into()),
            },
            Msg {
                role: Role::User,
                content: Content::Parts(vec![Part::Image(im), Part::Text("read".into())]),
            },
        ],
        max_tokens: 33,
        regex: Some("a+".into()),
    };
    let c = chat(&url, 4);
    blocking(move || c.chat(&r)).await.unwrap();
    let mut body = seen.lock().unwrap()[0].clone();
    let data = body["messages"][1]["content"][0]["image_url"]["url"]
        .as_str()
        .unwrap()
        .strip_prefix("data:image/png;base64,")
        .unwrap()
        .to_string();
    use base64::{Engine, engine::general_purpose::STANDARD};
    let px = image::load_from_memory(&STANDARD.decode(data).unwrap())
        .unwrap()
        .to_rgb8();
    assert_eq!(px.get_pixel(0, 0).0, [10, 20, 30]);
    body["messages"][1]["content"][0]["image_url"]["url"] = json!("PNG");
    assert_eq!(
        body,
        json!({
            "model": "default",
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "PNG"}}, {"type": "text", "text": "read"}]},
            ],
            "temperature": 0.0, "max_tokens": 33, "n": 1, "logprobs": true, "top_logprobs": 0,
            "return_tokens_as_token_ids": true, "structured_outputs": {"regex": "a+"},
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn retries_five_times_then_fails() {
    let hits = Arc::new(AtomicUsize::new(0));
    let fail_first = Arc::new(AtomicUsize::new(4));
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State((h, f)): State<(Arc<AtomicUsize>, Arc<AtomicUsize>)>| async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    if f.load(Ordering::SeqCst) > 0 {
                        f.fetch_sub(1, Ordering::SeqCst);
                        return Err(StatusCode::INTERNAL_SERVER_ERROR);
                    }
                    Ok(Json(reply("token_id:1")))
                },
            ),
        )
        .with_state((hits.clone(), fail_first.clone()));
    let url = serve(app).await;
    let c = chat(&url, 1);
    let c2 = c.clone();
    assert!(blocking(move || c2.chat(&req())).await.is_ok());
    assert_eq!(hits.load(Ordering::SeqCst), 5);
    hits.store(0, Ordering::SeqCst);
    fail_first.store(5, Ordering::SeqCst);
    let e = blocking(move || c.chat(&req())).await.unwrap_err();
    assert!(e.contains("vLLM service request failed"), "{e}");
    assert_eq!(hits.load(Ordering::SeqCst), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_many_caps_in_flight() {
    let now = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State((n, m)): State<(Arc<AtomicUsize>, Arc<AtomicUsize>)>| async move {
                    m.fetch_max(n.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    n.fetch_sub(1, Ordering::SeqCst);
                    Json(reply("token_id:1"))
                },
            ),
        )
        .with_state((now, max.clone()));
    let url = serve(app).await;
    let c = chat(&url, 3);
    let reqs: Vec<_> = (0..20).map(|_| req()).collect();
    let out = blocking(move || c.chat_many(&reqs)).await;
    assert!(out.iter().all(Result::is_ok));
    assert_eq!(max.load(Ordering::SeqCst), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn reply_ids_come_from_token_strings() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async { Json(reply("token_id:151644")) }),
    );
    let url = serve(app).await;
    let c = chat(&url, 1);
    let r = blocking(move || c.chat(&req())).await.unwrap();
    assert_eq!(r.token_ids, [151644]);
    assert_eq!(r.logprobs, [Some(-0.5)]);
    assert_eq!(
        (r.text.as_str(), r.finish_reason.as_deref(), r.prompt_tokens),
        ("hola", Some("stop"), 7)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn null_logprob_is_kept() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let mut r = reply("token_id:3");
            r["choices"][0]["logprobs"]["content"][0]["logprob"] = Value::Null;
            Json(r)
        }),
    );
    let url = serve(app).await;
    let c = chat(&url, 1);
    let r = blocking(move || c.chat(&req())).await.unwrap();
    assert_eq!((r.token_ids, r.logprobs), (vec![3], vec![None]));
}

fn counting_server() -> (Router, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(h): State<Arc<AtomicUsize>>| async move {
                h.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(30)).await;
                Json(reply("token_id:1"))
            }),
        )
        .with_state(hits.clone());
    (app, hits)
}

fn pooled(urls: &[String]) -> Arc<HttpChat> {
    let pool = archaic_recipes_run::Pool::new(urls.iter().map(|u| u.parse().unwrap()).collect());
    Arc::new(
        HttpChat::with_pool(
            pool,
            reqwest::Client::new(),
            Duration::from_secs(10),
            Conc::try_from(8).unwrap(),
        )
        .with_backoff(|_| Duration::ZERO),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn several_servers_share_the_requests() {
    let ((a, ha), (b, hb)) = (counting_server(), counting_server());
    let urls = vec![serve(a).await, serve(b).await];
    let c = pooled(&urls);
    let reqs: Vec<_> = (0..20).map(|_| req()).collect();
    let out = blocking(move || c.chat_many(&reqs)).await;
    assert!(out.iter().all(|r| r.is_ok()));
    let (x, y) = (ha.load(Ordering::SeqCst), hb.load(Ordering::SeqCst));
    assert_eq!(x + y, 20);
    assert!(x >= 6 && y >= 6, "{x} {y}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_server_is_replaced_by_the_next_one() {
    // not a port that was just free: another test's server may get it
    let dead = "http://127.0.0.1:1".to_string();
    let (app, hits) = counting_server();
    let c = pooled(&[dead, serve(app).await]);
    let reqs: Vec<_> = (0..6).map(|_| req()).collect();
    let out = blocking(move || c.chat_many(&reqs)).await;
    assert!(out.iter().all(|r| r.is_ok()));
    assert_eq!(hits.load(Ordering::SeqCst), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn priority_is_in_the_body_only_when_set() {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(s): State<Seen>, Json(b): Json<Value>| async move {
                s.lock().unwrap().push(b);
                Json(reply("token_id:1"))
            }),
        )
        .with_state(seen.clone());
    let c = chat(&serve(app).await, 1);
    let c2 = c.clone();
    blocking(move || {
        c2.chat_many_priority(&[req()], Some(3));
        c2.chat_many_priority(&[req()], Some(0));
        c2.chat_many_priority(&[req()], None);
        c2.chat(&req())
    })
    .await
    .unwrap();
    let s = seen.lock().unwrap();
    assert_eq!(s[0]["priority"], 3);
    assert_eq!(s[1]["priority"], 0);
    assert!(s[2].get("priority").is_none() && s[3].get("priority").is_none());
}

/// The model name a run sends, for a services entry and the recipe's declared models.
async fn sent_model(services: &str, declared: Option<&str>) -> String {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(s): State<Seen>, Json(b): Json<Value>| async move {
                s.lock().unwrap().push(b);
                Json(reply("token_id:5"))
            }),
        )
        .with_state(seen.clone());
    let url = serve(app).await;
    let map = archaic_recipes_run::ServiceMap::from_yaml(&services.replace("URL", &url)).unwrap();
    let models = declared
        .map(|m| {
            let r = archaic_recipes_core::recipe::ModelReq {
                model: m.into(),
                licence: None,
                kind: None,
                min_context: None,
                service: None,
                source: None,
                version: None,
            };
            [("vllm".to_string(), r)].into()
        })
        .unwrap_or_default();
    let c = archaic_recipes_run::transform::chat(
        &map,
        &models,
        &reqwest::Client::new(),
        Duration::from_secs(10),
    )
    .expect("a chat client");
    blocking(move || c.chat(&req())).await.unwrap();
    let v = seen.lock().unwrap()[0]["model"].clone();
    v.as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_declared_model_is_what_is_sent() {
    assert_eq!(sent_model("vllm: URL", Some("org/m")).await, "org/m");
}

#[tokio::test(flavor = "multi_thread")]
async fn served_as_overrides_the_declared_model() {
    let y = "vllm: {url: URL, served_as: local-name}";
    assert_eq!(sent_model(y, Some("org/m")).await, "local-name");
    let y = "vllm: {urls: [URL], served_as: local-name}";
    assert_eq!(sent_model(y, Some("org/m")).await, "local-name");
}

#[test]
fn no_declared_model_and_no_served_as_gives_no_client() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _g = rt.enter();
    let map = archaic_recipes_run::ServiceMap::from_yaml("vllm: http://h:1").unwrap();
    assert!(
        archaic_recipes_run::transform::chat(
            &map,
            &Default::default(),
            &reqwest::Client::new(),
            Duration::from_secs(1)
        )
        .is_none()
    );
}

/// A reply shaped as vLLM gives it with `logprobs: true, top_logprobs: n`.
fn raw_reply() -> Value {
    json!({"id": "c1", "choices": [{"index": 0, "finish_reason": "stop",
        "message": {"role": "assistant", "content": "{\"text\":\"ab\"}"},
        "logprobs": {"content": [
            {"token": "a", "logprob": -0.1, "bytes": [97], "top_logprobs": [
                {"token": "a", "logprob": -0.1, "bytes": [97]}, {"token": "o", "logprob": -2.5, "bytes": [111]}]},
            {"token": "b", "logprob": -0.2, "bytes": [98], "top_logprobs": [
                {"token": "b", "logprob": -0.2, "bytes": [98]}, {"token": "h", "logprob": -3.0, "bytes": [104]}]}]}}],
        "usage": {"prompt_tokens": 40, "completion_tokens": 2, "total_tokens": 42}})
}

fn raw_body() -> Value {
    json!({"model": "whatever", "temperature": 0.0, "max_tokens": 64, "seed": 7,
        "logprobs": true, "top_logprobs": 8,
        "response_format": {"type": "json_schema", "json_schema": {"name": "line",
            "schema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}},
        "chat_template_kwargs": {"enable_thinking": false},
        "messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,/9j/4AAQSkZJRg=="}},
            {"type": "text", "text": "read the line"}]}]})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_raw_body_goes_out_whole_and_its_reply_comes_back_whole() {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(s): State<Seen>, Json(b): Json<Value>| async move {
                s.lock().unwrap().push(b);
                Json(raw_reply())
            }),
        )
        .with_state(seen.clone());
    let url = serve(app).await;
    let c = Arc::new(
        HttpChat::new(
            &url,
            reqwest::Client::new(),
            Duration::from_secs(10),
            Conc::default(),
        )
        .with_model("org/reader".into()),
    );
    let got = blocking(move || c.chat_raw_many_priority(&[raw_body()], Some(3))).await;
    assert_eq!(got[0].as_ref().unwrap(), &raw_reply());
    let mut want = raw_body();
    // the model is the node's, the priority the run's; nothing else changes
    want["model"] = "org/reader".into();
    want["priority"] = 3.into();
    assert_eq!(seen.lock().unwrap().as_slice(), [want]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_raw_call_is_retried_on_a_5xx() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(h): State<Arc<AtomicUsize>>| async move {
                if h.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(StatusCode::SERVICE_UNAVAILABLE)
                } else {
                    Ok(Json(raw_reply()))
                }
            }),
        )
        .with_state(hits.clone());
    let c = chat(&serve(app).await, 4);
    let got = blocking(move || c.chat_raw(&raw_body())).await;
    assert_eq!(got.unwrap(), raw_reply());
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}
