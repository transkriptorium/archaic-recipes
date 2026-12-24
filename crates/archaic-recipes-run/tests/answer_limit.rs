//! A server that sends without end is cut off, however it is asked, and named.
use archaic_recipes_core::{LayoutClient, PortType, chat::ChatClient};
use archaic_recipes_run::{
    Value as V,
    layout_http::HttpLayout,
    service::{Pool, ServiceMap, call},
    vllm_http::{Conc, HttpChat},
};
use axum::{Router, body::Body, extract::State, response::IntoResponse};
use bytes::Bytes;
use futures::StreamExt;
use image::{DynamicImage, RgbImage};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

/// Bytes that were sent, and requests.
type Seen = Arc<(AtomicUsize, AtomicUsize)>;

/// `{"lines": [0,0,0,...` for ever.
async fn endless(State(s): State<Seen>) -> impl IntoResponse {
    s.1.fetch_add(1, SeqCst);
    let more = futures::stream::repeat_with(move || {
        s.0.fetch_add(64 << 10, SeqCst);
        Ok::<_, std::io::Error>(Bytes::from("0,".repeat(32 << 10)))
    });
    let first = futures::stream::iter([Ok(Bytes::from("{\"lines\": ["))]);
    Body::from_stream(first.chain(more))
}

/// As a `services.yaml` has it, with 2 MiB.
async fn servers() -> (Pool, Seen) {
    let seen = Seen::default();
    let app = Router::new().fallback(endless).with_state(seen.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let map = format!("reader: {{url: '{url}', max_answer_mib: 2}}");
    let map = ServiceMap::from_yaml(&map).unwrap();
    (map.0["reader"].clone(), seen)
}

const SAID: &str = "the answer of `reader` is larger than 2 MiB";

/// What lies in the sockets on the way comes on top.
fn cut_off(seen: &Seen) {
    let (sent, calls) = (seen.0.load(SeqCst), seen.1.load(SeqCst));
    assert_eq!(calls, 1, "it was asked again");
    assert!((2 << 20..32 << 20).contains(&sent), "{sent}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_is_cut_off() {
    let (pool, seen) = servers().await;
    let e = call(
        &reqwest::Client::new(),
        pool.first().clone(),
        "p1",
        &BTreeMap::from([("image".into(), V::Image(Arc::new(Bytes::from_static(b"i"))))]),
        &BTreeMap::from([("lines".into(), PortType::Json)]),
        &json!({}),
        &BTreeMap::new(),
        None,
        &pool.answer,
    )
    .await
    .err()
    .unwrap();
    assert_eq!(e, (SAID.to_owned(), false));
    cut_off(&seen);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_layout_and_the_model_are_too() {
    let (pool, seen) = servers().await;
    let layout = HttpLayout::with_pool(pool, reqwest::Client::new());
    let crop = DynamicImage::ImageRgb8(RgbImage::new(8, 8));
    let e = tokio::task::spawn_blocking(move || layout.regions(&crop, (0, 0)));
    assert_eq!(e.await.unwrap().unwrap_err(), SAID);
    cut_off(&seen);

    let (pool, seen) = servers().await;
    let time = Duration::from_secs(60);
    let chat = HttpChat::with_pool(pool, reqwest::Client::new(), time, Conc::default());
    let chat = chat.with_backoff(|_| Duration::ZERO);
    let all = tokio::task::spawn_blocking(move || chat.chat_raw_many(&[json!({})]));
    let e = all.await.unwrap().remove(0).unwrap_err();
    assert_eq!(e, format!("vLLM service request failed: {SAID}"));
    cut_off(&seen);
}

/// 200 MiB of nulls in 0.2 MiB: what counts is what would lie in memory. A host whose client unpacks nothing gets the packed bytes, and they are no JSON.
#[tokio::test(flavor = "multi_thread")]
async fn a_packed_answer_counts_unpacked() {
    use std::io::Write;
    let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::best());
    let zeros = "0,".repeat(1 << 19);
    z.write_all(b"{\"lines\": [").unwrap();
    (0..200).for_each(|_| z.write_all(zeros.as_bytes()).unwrap());
    z.write_all(b"0]}").unwrap();
    let packed = Bytes::from(z.finish().unwrap());
    assert!(packed.len() < 1 << 20);
    let answer = move || async move { ([("content-encoding", "gzip")], packed.clone()) };
    let app = Router::new().fallback(answer);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let map = ServiceMap::from_yaml(&format!("reader: {{url: '{url}', max_answer_mib: 2}}"));
    let pool = map.unwrap().0["reader"].clone();
    let layout = HttpLayout::with_pool(pool, reqwest::Client::new());
    let crop = DynamicImage::ImageRgb8(RgbImage::new(8, 8));
    let e = tokio::task::spawn_blocking(move || layout.regions(&crop, (0, 0)));
    assert_eq!(e.await.unwrap().unwrap_err(), SAID);
}

#[test]
fn the_limit_of_a_service_stands_in_the_services_file() {
    let map = ServiceMap::from_yaml("a: 'http://h/'\nb: {url: 'http://h/', max_answer_mib: 300}");
    let map = map.unwrap().0;
    assert_eq!(
        (map["a"].answer.most, map["b"].answer.most),
        (64 << 20, 300 << 20)
    );
    assert_eq!(map["b"].answer.service, "b");
    for wrong in ["0", "-1", "many"] {
        assert!(
            ServiceMap::from_yaml(&format!("b: {{url: 'http://h/', max_answer_mib: {wrong}}}"))
                .is_err()
        );
    }
}
