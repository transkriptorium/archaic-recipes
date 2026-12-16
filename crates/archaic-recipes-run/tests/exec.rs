use archaic_recipes_core::{Catalogue, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{
    DirWriter, OutputWriter, PageInput, RunSummary, ServiceMap, TransformSet, UsageEvent,
    UsageSink, Value, run_with_timeout,
};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use bytes::Bytes;
use futures::{Stream, StreamExt, stream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;

/// The one transform these tests need: `alto.to_v4` as a namespace swap.
struct V4;
impl TransformSet for V4 {
    fn signatures(&self) -> std::collections::BTreeMap<String, ServiceSig> {
        std::collections::BTreeMap::new()
    }
    fn apply(
        &self,
        _: &str,
        ins: &Ports,
        _: &serde_json::Value,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        let Some(Value::Alto(a)) = ins.get("alto") else {
            return Err("no alto".into());
        };
        let a = a.replace("ns-v2#", "ns-v4#");
        Ok((
            [("alto".to_string(), Value::Alto(Arc::new(a.into())))].into(),
            None,
            None,
        ))
    }
}

async fn run(
    plan: &archaic_recipes_core::Plan,
    pages: impl Stream<Item = PageInput>,
    services: &ServiceMap,
    sink: Arc<dyn UsageSink>,
    out: &dyn OutputWriter,
) -> RunSummary {
    run_with_timeout(
        Arc::new(V4),
        plan,
        pages,
        services,
        sink,
        out,
        Duration::from_secs(600),
    )
    .await
}

#[derive(Default)]
struct Mock {
    inflight: AtomicUsize,
    max: AtomicUsize,
    calls: AtomicUsize,
    fail: Mutex<Vec<String>>, // page ids that always 500
    fail_first: AtomicUsize,
    fail_code: AtomicUsize,      // status for failures; 0 means 500
    slow: Mutex<Option<String>>, // page that takes 600 ms
    params: Mutex<Vec<String>>,  // first N calls 500
    served: Mutex<Vec<String>>,
    on_served: Mutex<Option<tokio::sync::mpsc::UnboundedSender<usize>>>,
}

async fn ocr(State(m): State<Arc<Mock>>, h: HeaderMap) -> impl IntoResponse {
    let id = h["x-page-id"].to_str().unwrap().to_string();
    if let Some(p) = h.get("x-params") {
        m.params
            .lock()
            .unwrap()
            .push(p.to_str().unwrap().to_string());
    }
    if m.slow.lock().unwrap().as_deref() == Some(&id) {
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    let now = m.inflight.fetch_add(1, SeqCst) + 1;
    m.max.fetch_max(now, SeqCst);
    tokio::time::sleep(Duration::from_millis(40)).await;
    m.inflight.fetch_sub(1, SeqCst);
    let n = m.calls.fetch_add(1, SeqCst);
    // Connection: close so a stopped listener means a refused connection, not a kept-alive one.
    let close = [(header::CONNECTION, "close")];
    if n < m.fail_first.load(SeqCst) || m.fail.lock().unwrap().contains(&id) {
        let code = match m.fail_code.load(SeqCst) {
            0 => 500,
            c => c as u16,
        };
        return (StatusCode::from_u16(code).unwrap(), close, String::new());
    }
    let mut served = m.served.lock().unwrap();
    served.push(id.clone());
    if let Some(tx) = &*m.on_served.lock().unwrap() {
        let _ = tx.send(served.len());
    }
    let body = format!(
        r#"{{"alto":"<alto xmlns=\"http://www.loc.gov/standards/alto/ns-v2#\"><!--{id}--></alto>","usage":{{"prompt_tokens":7,"completion_tokens":3}}}}"#
    );
    (StatusCode::OK, close, body)
}

/// Dropping or sending on the sender stops the listener; awaiting the handle means it is closed.
type Stop = (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
);

async fn serve(m: Arc<Mock>) -> (ServiceMap, Stop) {
    let app = Router::new()
        .route("/ocr", post(ocr))
        .route("/page/v2", post(ocr))
        .with_state(m);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let h = tokio::spawn(async move {
        axum::serve(l, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await
            .unwrap()
    });
    (
        ServiceMap::from_yaml(&format!("mock: {url}")).unwrap(),
        (tx, h),
    )
}

fn plan(concurrency: u32, retries: u32) -> archaic_recipes_core::Plan {
    plan_with(concurrency, retries, "{}")
}

fn plan_with(concurrency: u32, retries: u32, params: &str) -> archaic_recipes_core::Plan {
    plan_at("ocr", concurrency, retries, params)
}

fn plan_at(path: &str, concurrency: u32, retries: u32, params: &str) -> archaic_recipes_core::Plan {
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\n\
         nodes:\n\
         - {{id: ocr, service: mock, path: {path}, concurrency: {concurrency}, retries: {retries}, params: {params}, inputs: {{image: input.image}}, outputs: {{alto: alto}}}}\n\
         - {{id: v4, name: alto.to_v4, inputs: {{alto: ocr.alto}}, outputs: {{alto: alto}}}}\n"
    ))
    .unwrap();
    let sig = |i: &[(&str, PortType)], o: &[(&str, PortType)]| ServiceSig {
        inputs: i.iter().map(|(k, t)| (k.to_string(), *t)).collect(),
        outputs: o.iter().map(|(k, t)| (k.to_string(), *t)).collect(),
    };
    let mut cat = Catalogue::default();
    cat.services.insert(
        "mock".into(),
        sig(&[("image", PortType::Image)], &[("alto", PortType::Alto)]),
    );
    cat.transforms.insert(
        "alto.to_v4".into(),
        sig(&[("alto", PortType::Alto)], &[("alto", PortType::Alto)]),
    );
    check(&r, &cat).unwrap()
}

fn pages(n: usize) -> Vec<PageInput> {
    (1..=n)
        .map(|i| PageInput {
            id: format!("p{i}"),
            inputs: [(
                "image".to_string(),
                Value::Image(Arc::new(Bytes::from_static(b"img"))),
            )]
            .into(),
        })
        .collect()
}

#[derive(Default)]
struct Events(Mutex<Vec<UsageEvent>>);
impl UsageSink for Events {
    fn record(&self, ev: UsageEvent) {
        self.0.lock().unwrap().push(ev);
    }
}

fn outdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "archaic-recipes-exec-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[tokio::test]
async fn pages_stream_through_two_nodes() {
    let (svc, _h) = serve(Arc::default()).await;
    let dir = outdir("two");
    let ev = Arc::new(Events::default());
    let s = run(
        &plan(3, 0),
        stream::iter(pages(5)),
        &svc,
        ev.clone(),
        &DirWriter(dir.clone()),
    )
    .await;
    assert_eq!(s.pages_ok, 5);
    assert!(s.pages_failed.is_empty());
    for i in 1..=5 {
        let x = std::fs::read_to_string(dir.join(format!("p{i}.v4.alto.xml"))).unwrap();
        assert!(
            x.contains("ns-v4#") && x.contains(&format!("<!--p{i}-->")),
            "{x}"
        );
    }
    let evs = ev.0.lock().unwrap();
    assert_eq!(evs.len(), 10);
    assert!(
        evs.iter()
            .any(|e| e.tokens_in == Some(7) && e.tokens_out == Some(3))
    );
}

#[tokio::test]
async fn pages_are_written_in_order_when_they_finish_out_of_order() {
    struct Order(Mutex<Vec<String>>);
    impl archaic_recipes_run::OutputWriter for Order {
        fn write<'a>(
            &'a self,
            id: &'a str,
            _: &'a std::collections::BTreeMap<String, Value>,
        ) -> futures::future::BoxFuture<'a, std::io::Result<()>> {
            self.0.lock().unwrap().push(id.into());
            Box::pin(async { Ok(()) })
        }
    }
    let m = Arc::new(Mock::default());
    let (svc, _h) = serve(m).await;
    let w = Order(Mutex::default());
    run(
        &plan(5, 0),
        stream::iter(pages(5)),
        &svc,
        Arc::new(Events::default()),
        &w,
    )
    .await;
    assert_eq!(*w.0.lock().unwrap(), ["p1", "p2", "p3", "p4", "p5"]);
}

#[tokio::test]
async fn per_node_concurrency_is_respected() {
    let m = Arc::new(Mock::default());
    let (svc, _h) = serve(m.clone()).await;
    run(
        &plan(3, 0),
        stream::iter(pages(9)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("conc")),
    )
    .await;
    assert_eq!(m.max.load(SeqCst), 3);
}

#[tokio::test]
async fn failed_page_does_not_stop_the_run() {
    let m = Arc::new(Mock::default());
    m.fail.lock().unwrap().push("p2".into());
    let (svc, _h) = serve(m).await;
    let dir = outdir("fail");
    let ev = Arc::new(Events::default());
    let s = run(
        &plan(2, 0),
        stream::iter(pages(5)),
        &svc,
        ev.clone(),
        &DirWriter(dir.clone()),
    )
    .await;
    assert_eq!(s.pages_ok, 4);
    assert_eq!(s.pages_failed.len(), 1);
    assert_eq!(s.pages_failed[0].0, "p2");
    assert!(s.pages_failed[0].1.contains("500"), "{:?}", s.pages_failed);
    assert!(!dir.join("p2.v4.alto.xml").exists() && dir.join("p5.v4.alto.xml").exists());
    let evs = ev.0.lock().unwrap();
    assert!(evs.iter().any(|e| e.page_id == "p2"
        && matches!(e.outcome, archaic_recipes_run::usage::Outcome::Failed(_))));
}

#[tokio::test]
async fn retries_then_succeeds() {
    let m = Arc::new(Mock::default());
    m.fail_first.store(1, SeqCst);
    let (svc, _h) = serve(m).await;
    let s = run(
        &plan(1, 1),
        stream::iter(pages(1)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("retry")),
    )
    .await;
    assert_eq!((s.pages_ok, s.pages_failed.len()), (1, 0));
}

#[tokio::test]
async fn service_unreachable_mid_run() {
    let m = Arc::new(Mock::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    *m.on_served.lock().unwrap() = Some(tx);
    let (svc, server) = serve(m).await;
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
    let mut all = pages(5);
    let rest = all.split_off(3);
    let tail = stream::once(async move {
        let _ = gate_rx.await;
        stream::iter(rest)
    })
    .flatten();
    let input = stream::iter(all).chain(tail);
    let killer = tokio::spawn(async move {
        while rx.recv().await != Some(3) {}
        let (stop, done) = server;
        let _ = stop.send(());
        done.await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = gate_tx.send(());
    });
    let s = run(
        &plan(1, 0),
        input,
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("down")),
    )
    .await;
    killer.await.unwrap();
    assert_eq!(s.pages_ok, 3);
    let ids: Vec<_> = s.pages_failed.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(ids, ["p4", "p5"]);
    assert!(
        s.pages_failed[0].1.contains("request failed"),
        "{:?}",
        s.pages_failed
    );
}

#[tokio::test]
async fn octet_stream_service_receives_params() {
    let m = Arc::new(Mock::default());
    let (svc, _h) = serve(m.clone()).await;
    let p = plan_with(1, 0, r#"{"lang": "es"}"#);
    run(
        &p,
        stream::iter(pages(1)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("params")),
    )
    .await;
    assert_eq!(*m.params.lock().unwrap(), [r#"{"lang":"es"}"#]);
}

#[tokio::test]
async fn slow_head_page_bounds_buffer() {
    use std::sync::atomic::AtomicUsize;
    struct Count(Arc<AtomicUsize>);
    impl archaic_recipes_run::OutputWriter for Count {
        fn write<'a>(
            &'a self,
            _: &'a str,
            _: &'a std::collections::BTreeMap<String, Value>,
        ) -> futures::future::BoxFuture<'a, std::io::Result<()>> {
            self.0.fetch_add(1, SeqCst);
            Box::pin(async { Ok(()) })
        }
    }
    let m = Arc::new(Mock::default());
    *m.slow.lock().unwrap() = Some("p1".into());
    let (svc, _h) = serve(m).await;
    let (pulled, written, max) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let (p2, w2, m2) = (pulled.clone(), written.clone(), max.clone());
    let input = stream::iter(pages(200)).inspect(move |_| {
        let n = p2.fetch_add(1, SeqCst) + 1;
        m2.fetch_max(n - w2.load(SeqCst), SeqCst);
    });
    let s = run(
        &plan(8, 0),
        input,
        &svc,
        Arc::new(Events::default()),
        &Count(written),
    )
    .await;
    assert_eq!(s.pages_ok, 200);
    assert!(max.load(SeqCst) <= 64, "buffered {}", max.load(SeqCst));
}

#[tokio::test]
async fn no_retry_on_4xx() {
    let m = Arc::new(Mock::default());
    m.fail_first.store(10, SeqCst);
    m.fail_code.store(400, SeqCst);
    let (svc, _h) = serve(m.clone()).await;
    let s = run(
        &plan(1, 3),
        stream::iter(pages(1)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("4xx")),
    )
    .await;
    assert_eq!(s.pages_failed.len(), 1);
    assert_eq!(m.calls.load(SeqCst), 1);
}

#[tokio::test]
async fn old_image_404_names_the_fix() {
    let m = Arc::new(Mock::default());
    m.fail_first.store(10, SeqCst);
    m.fail_code.store(404, SeqCst);
    let (svc, _h) = serve(m.clone()).await;
    let s = run(
        &plan_at("/page/v2", 1, 3, "{}"),
        stream::iter(pages(1)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("404")),
    )
    .await;
    assert!(
        s.pages_failed[0].1.contains(
            "pero: the PERO image does not serve /page/v2 (needs archaic-deploy deploy-pero >= 0.2.0)"
        ),
        "{:?}",
        s.pages_failed
    );
    assert_eq!(m.calls.load(SeqCst), 1, "not retried");
}

/// `drop` leaves its `pic` output out; `alto.to_v4` is `V4`'s.
struct Drop;
impl TransformSet for Drop {
    fn signatures(&self) -> std::collections::BTreeMap<String, ServiceSig> {
        std::collections::BTreeMap::new()
    }
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        p: &serde_json::Value,
        d: &Deps,
        c: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        if name == "alto.to_v4" {
            return V4.apply(name, ins, p, d, c);
        }
        Ok((
            [("alto".to_string(), ins["alto"].clone())].into(),
            None,
            None,
        ))
    }
}

#[tokio::test]
async fn a_node_reading_an_output_that_was_left_out_is_skipped() {
    assert_eq!(
        drop_run("optional: [pic],", "d.alto").await,
        (1, 1, String::new())
    );
}

#[tokio::test]
async fn an_output_left_out_that_is_not_optional_fails_the_page() {
    let (ok, calls, err) = drop_run("", "d.alto").await;
    assert_eq!((ok, calls), (0, 1));
    assert!(err.contains("no value on d.pic"), "{err}");
}

#[tokio::test]
async fn a_recipe_output_left_without_a_value_by_a_skip_fails_the_page() {
    let (ok, calls, err) = drop_run("optional: [pic],", "v4.alto").await;
    assert_eq!((ok, calls), (0, 1));
    assert!(err.contains("no value on v4.alto"), "{err}");
}

/// The `drop` recipe with `out` as its one declared output: (pages ok, service calls, the failure of the page).
async fn drop_run(optional: &str, out: &str) -> (usize, usize, String) {
    let r = Recipe::from_yaml(
        &"name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\n\
         outputs: [{name: alto, type: alto, wire: OUT}]\n\
         nodes:\n\
         - {id: a, service: mock, path: ocr, inputs: {image: input.image}, outputs: {alto: alto}}\n\
         - {id: d, name: drop, OPT inputs: {alto: a.alto}, outputs: {alto: alto, pic: image}}\n\
         - {id: b, service: mock, path: ocr, inputs: {image: d.pic}, outputs: {alto: alto}}\n\
         - {id: v4, name: alto.to_v4, inputs: {alto: b.alto}, outputs: {alto: alto}}\n"
            .replace("OPT", optional)
            .replace("OUT", out),
    )
    .unwrap();
    let sig = |i: PortType, o: PortType| ServiceSig {
        inputs: [("alto".to_string(), i)].into(),
        outputs: [("alto".to_string(), o)].into(),
    };
    let mut cat = Catalogue::default();
    cat.services.insert(
        "mock".into(),
        ServiceSig {
            inputs: [("image".to_string(), PortType::Image)].into(),
            outputs: [("alto".to_string(), PortType::Alto)].into(),
        },
    );
    cat.transforms.insert(
        "drop".into(),
        ServiceSig {
            inputs: [("alto".to_string(), PortType::Alto)].into(),
            outputs: [
                ("alto".to_string(), PortType::Alto),
                ("pic".to_string(), PortType::Image),
            ]
            .into(),
        },
    );
    cat.transforms
        .insert("alto.to_v4".into(), sig(PortType::Alto, PortType::Alto));
    let plan = check(&r, &cat).unwrap();
    let m = Arc::new(Mock::default());
    let (svc, _h) = serve(m.clone()).await;
    let s = run_with_timeout(
        Arc::new(Drop),
        &plan,
        stream::iter(pages(1)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("absent")),
        Duration::from_secs(60),
    )
    .await;
    (
        s.pages_ok,
        m.calls.load(SeqCst),
        s.pages_failed
            .first()
            .map(|f| f.1.clone())
            .unwrap_or_default(),
    )
}

async fn url_of(m: Arc<Mock>) -> (String, Stop) {
    let (svc, stop) = serve(m).await;
    (svc.0["mock"].first().to_string(), stop)
}

#[tokio::test]
async fn several_urls_share_the_calls() {
    let mocks: Vec<Arc<Mock>> = (0..3).map(|_| Arc::new(Mock::default())).collect();
    let mut urls = vec![];
    let mut stops = vec![];
    for m in &mocks {
        let (u, s) = url_of(m.clone()).await;
        urls.push(u);
        stops.push(s);
    }
    let svc = ServiceMap::from_yaml(&format!("mock:\n  urls: [{}]\n", urls.join(", "))).unwrap();
    let s = run(
        &plan(6, 0),
        stream::iter(pages(30)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("spread")),
    )
    .await;
    assert_eq!(s.pages_ok, 30, "{:?}", s.pages_failed);
    let served: Vec<usize> = mocks
        .iter()
        .map(|m| m.served.lock().unwrap().len())
        .collect();
    assert_eq!(served.iter().sum::<usize>(), 30);
    // least in flight with round-robin ties: no server is idle or swamped
    assert!(served.iter().all(|&n| (6..=14).contains(&n)), "{served:?}");
    // the node's concurrency (6) is the total, not per server
    let peak: usize = mocks.iter().map(|m| m.max.load(SeqCst)).sum();
    assert!(peak <= 6 + 3, "{peak}");
}

#[tokio::test]
async fn a_dead_url_is_skipped_without_using_a_retry() {
    let good = Arc::new(Mock::default());
    let (good_url, _g) = url_of(good.clone()).await;
    // a port nothing listens on
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}/", l.local_addr().unwrap())
    };
    let svc = ServiceMap::from_yaml(&format!("mock:\n  urls: [{dead}, {good_url}]\n")).unwrap();
    // retries 0: the first URL failing must not fail the page
    let s = run(
        &plan(4, 0),
        stream::iter(pages(8)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("failover")),
    )
    .await;
    assert_eq!(s.pages_ok, 8, "{:?}", s.pages_failed);
    assert_eq!(good.served.lock().unwrap().len(), 8);
}

#[tokio::test]
async fn every_url_down_fails_the_page() {
    let dead = |_| {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}/", l.local_addr().unwrap())
    };
    let svc =
        ServiceMap::from_yaml(&format!("mock:\n  urls: [{}, {}]\n", dead(0), dead(1))).unwrap();
    let s = run(
        &plan(2, 0),
        stream::iter(pages(2)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("alldown")),
    )
    .await;
    assert_eq!((s.pages_ok, s.pages_failed.len()), (0, 2));
}

#[test]
fn services_file_forms() {
    let m = ServiceMap::from_yaml("a: http://h:1\nb: {urls: [http://h:2, http://h:3]}\n").unwrap();
    assert_eq!((m.0["a"].len(), m.0["b"].len()), (1, 2));
    assert!(ServiceMap::from_yaml("c: {urls: []}\n").is_err());
    assert!(ServiceMap::from_yaml("c: {urls: [not a url]}\n").is_err());
}

#[tokio::test]
async fn usage_lines_name_the_server_the_call_went_to() {
    let good = Arc::new(Mock::default());
    let (good_url, _g) = url_of(good).await;
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}/", l.local_addr().unwrap())
    };
    let svc = ServiceMap::from_yaml(&format!("mock:\n  urls: [{dead}, {good_url}]\n")).unwrap();
    let ev = Arc::new(Events::default());
    let s = run(
        &plan(2, 0),
        stream::iter(pages(4)),
        &svc,
        ev.clone(),
        &DirWriter(outdir("usage-url")),
    )
    .await;
    assert_eq!(s.pages_ok, 4);
    let evs = ev.0.lock().unwrap();
    // the dead first choice is replaced: every service line names the live server, transforms name none
    for e in evs.iter() {
        match e.node.as_str() {
            "ocr" => assert_eq!(e.url.as_deref(), Some(good_url.as_str()), "{e:?}"),
            _ => assert_eq!(e.url, None),
        }
    }
    let line = serde_json::to_string(&evs[0]).unwrap();
    assert_eq!(line.contains("\"url\""), evs[0].node == "ocr");
}

#[tokio::test]
async fn independent_nodes_of_one_page_overlap() {
    let r = Recipe::from_yaml(
        "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\n\
         nodes:\n\
         - {id: a, service: mock, path: ocr, concurrency: 2, inputs: {image: input.image}, outputs: {alto: alto}}\n\
         - {id: b, service: mock, path: ocr, concurrency: 2, inputs: {image: input.image}, outputs: {alto: alto}}\n",
    )
    .unwrap();
    let mut cat = Catalogue::default();
    cat.services.insert(
        "mock".into(),
        ServiceSig {
            inputs: [("image".to_string(), PortType::Image)].into(),
            outputs: [("alto".to_string(), PortType::Alto)].into(),
        },
    );
    let plan = check(&r, &cat).unwrap();
    let m = Arc::new(Mock::default());
    let (svc, _h) = serve(m.clone()).await;
    let s = run(
        &plan,
        stream::iter(pages(1)),
        &svc,
        Arc::new(Events::default()),
        &DirWriter(outdir("dag")),
    )
    .await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    // one page, two branches: both calls were in flight together
    assert_eq!(m.max.load(SeqCst), 2);
    assert_eq!(m.served.lock().unwrap().len(), 2);
}
