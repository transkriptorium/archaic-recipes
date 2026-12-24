//! A transform calling a contract service through `Deps::service`: once per region a whole-page transform selected, with the node's retries.
use archaic_recipes_core::{Contract, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::pool::{AnyPool, Pool, PoolParts, RegionId, RegionInfo, UnitNotes};
use archaic_recipes_run::transform::{Applied, Deps, Ports, Unit, UnitOut};
use archaic_recipes_run::{
    OutputWriter, PageInput, RunSummary, ServiceMap, TransformSet, UsageEvent, UsageSink, Value,
    catalogue, run_with_timeout,
};
use axum::{Router, body::Bytes, extract::State, http::StatusCode, routing::post};
use futures::future::BoxFuture;
use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;

/// `test.pick` selects regions r2 and r3 as `todo` (nothing else changes); `test.seg` sends its region's id as the image to `segmenter` and notes
/// how many lines came back.
struct Set;
impl TransformSet for Set {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let sig = ServiceSig {
            inputs: [("page".to_string(), PortType::Pool)].into(),
            outputs: [("page".to_string(), PortType::Pool)].into(),
        };
        ["test.pick", "test.seg", "test.raw"]
            .map(|n| (n.to_string(), sig.clone()))
            .into()
    }
    fn services(&self) -> BTreeMap<String, Contract> {
        serde_yaml::from_str(
            "segmenter: {path: /page, request: image, inputs: {image: image}, outputs: {lines: json}}",
        )
        .unwrap()
    }
    fn is_model(&self, name: &str) -> bool {
        name == "test.raw"
    }
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        _: &serde_json::Value,
        _: &Deps,
        chat: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        if name == "test.raw" {
            chat.ok_or("no chat")?
                .chat_raw(&serde_json::json!({"messages": []}))?;
            return Ok((ins.clone(), None, None));
        }
        let Some(Value::Pool(p)) = ins.get("page") else {
            return Err("no page".into());
        };
        let todo = ["r2", "r3"].map(|r| RegionId::try_new(r).unwrap()).into();
        let page = Value::Pool(p.with_region_selection("todo", todo));
        Ok(([("page".to_string(), page)].into(), None, None))
    }
    fn apply_unit(
        &self,
        _: &str,
        unit: Unit<'_>,
        _: &Ports,
        _: &serde_json::Value,
        deps: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<(UnitOut, Option<(u64, u64)>), String> {
        let Unit::Region { id, .. } = unit else {
            return Err("regions only".into());
        };
        let crop = Value::Image(Arc::new(Bytes::from(id.to_string())));
        let out = deps
            .service("segmenter")?
            .call(&[("image".to_string(), crop)].into())?;
        let Some(Value::Json(lines)) = out.get("lines") else {
            return Err("no lines".into());
        };
        let mut notes = UnitNotes::default();
        notes
            .notes
            .insert("n".into(), lines.as_array().unwrap().len().into());
        Ok((UnitOut::Region(notes), None))
    }
}

#[derive(Default)]
struct Mock {
    calls: AtomicUsize,
    fail_first: AtomicUsize,
    bodies: Mutex<Vec<String>>,
    params: Mutex<Vec<String>>,
}

async fn page(
    State(m): State<Arc<Mock>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    if m.calls.fetch_add(1, SeqCst) < m.fail_first.load(SeqCst) {
        return (StatusCode::SERVICE_UNAVAILABLE, String::new());
    }
    m.params.lock().unwrap().push(
        headers
            .get("x-params")
            .map_or("", |v| v.to_str().unwrap())
            .to_string(),
    );
    m.bodies
        .lock()
        .unwrap()
        .push(String::from_utf8(body.to_vec()).unwrap());
    (
        StatusCode::OK,
        r#"{"lines": [1, 2], "usage": {"prompt_tokens": 3, "completion_tokens": 4}}"#.into(),
    )
}

async fn serve(m: Arc<Mock>) -> ServiceMap {
    let app = Router::new()
        .route("/page", post(page))
        .route(
            "/v1/chat/completions",
            post(|| async {
                axum::Json(
                    serde_json::json!({"choices": [{"message": {"content": "x"}}],
                    "usage": {"prompt_tokens": 5, "completion_tokens": 6}}),
                )
            }),
        )
        .with_state(m);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    ServiceMap::from_yaml(&format!("segmenter: {url}\nvllm: {url}\n")).unwrap()
}

type P = Pool<String, ()>;

/// No lines; region r1 a `text`, r2 a `figure` of class `photo`, r3 a `table`.
fn regions() -> HashMap<RegionId, RegionInfo> {
    let info = |kind: &str, class: Option<&str>| RegionInfo {
        kind: kind.into(),
        class: class.map(str::to_string),
        bbox: [0, 0, 1, 1],
    };
    let rid = |s: &str| RegionId::try_new(s).unwrap();
    [
        (rid("r1"), info("text", None)),
        (rid("r2"), info("figure", Some("photo"))),
        (rid("r3"), info("table", None)),
    ]
    .into()
}

#[derive(Default)]
struct Keep(Mutex<Vec<BTreeMap<String, Value>>>);
impl OutputWriter for Keep {
    fn write<'a>(
        &'a self,
        _: &'a str,
        out: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        self.0.lock().unwrap().push(out.clone());
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct Usage(Mutex<Vec<UsageEvent>>);
impl UsageSink for Usage {
    fn record(&self, e: UsageEvent) {
        self.0.lock().unwrap().push(e);
    }
}

const NODES: &str = "\
- {id: pick, name: test.pick, inputs: {page: input.page}, outputs: {page: pool}}\n\
- {id: seg, name: test.seg, each: region, select: todo, uses: [segmenter], retries: 1, concurrency: 2, inputs: {page: pick.page}, outputs: {page: pool}}\n";

async fn run(m: Arc<Mock>, nodes: &str) -> (RunSummary, Keep) {
    let (s, keep, _) = run_metered(m, nodes).await;
    (s, keep)
}

async fn run_metered(m: Arc<Mock>, nodes: &str) -> (RunSummary, Keep, Arc<Usage>) {
    let services = serve(m).await;
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\nmodels: {{vllm: {{model: m}}}}\ninputs: [{{name: page, type: pool}}]\nnodes:\n{nodes}"
    ))
    .unwrap();
    let plan = check(&r, &catalogue(&Set)).unwrap();
    let pool: Arc<dyn AnyPool> = Arc::new(
        P::try_new(PoolParts {
            shell: (),
            lines: HashMap::new(),
            order: vec![],
            regions: regions(),
            members: HashMap::new(),
            cells: HashMap::new(),
            score: HashMap::new(),
        })
        .unwrap(),
    );
    let keep = Keep::default();
    let usage = Arc::new(Usage::default());
    let page = PageInput {
        id: "p1".into(),
        inputs: [("page".to_string(), Value::Pool(pool))].into(),
    };
    let s = run_with_timeout(
        Arc::new(Set),
        &plan,
        futures::stream::iter([page]),
        &services,
        usage.clone(),
        &keep,
        Duration::from_secs(10),
    )
    .await;
    (s, keep, usage)
}

fn the_pool(out: &Value) -> &P {
    let Value::Pool(p) = out else {
        panic!("not a pool")
    };
    p.as_any().downcast_ref::<P>().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_selected_region_calls_the_service_and_the_selection_leaves_no_trace() {
    let m = Arc::new(Mock::default());
    let (s, keep) = run(m.clone(), NODES).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let mut bodies = m.bodies.lock().unwrap().clone();
    bodies.sort();
    assert_eq!(bodies, ["r2", "r3"]);
    let out = the_pool(&keep.0.lock().unwrap()[0]["seg.page"]).clone();
    let mut results: Vec<String> = out
        .results()
        .iter()
        .map(|(k, v)| format!("{k}:{}", v.notes["n"]))
        .collect();
    results.sort();
    assert_eq!(results, ["r2:2", "r3:2"]);
    // the selection is internal: kinds and classes are as they came in, and no line selection was made
    assert_eq!(*AnyPool::regions(&out), regions());
    assert!(out.selection("todo").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_5xx_from_a_service_a_transform_calls_is_retried() {
    let m = Arc::new(Mock::default());
    m.fail_first.store(1, SeqCst);
    let (s, keep) = run(m.clone(), NODES).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    assert_eq!(m.calls.load(SeqCst), 3);
    assert_eq!(
        the_pool(&keep.0.lock().unwrap()[0]["seg.page"])
            .results()
            .len(),
        2
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_the_node_does_not_use_is_refused() {
    let m = Arc::new(Mock::default());
    let (s, _) = run(m.clone(), &NODES.replace("uses: [segmenter], ", "")).await;
    assert_eq!(s.pages_failed.len(), 1);
    assert!(
        s.pages_failed[0].1.contains("`segmenter`"),
        "{:?}",
        s.pages_failed
    );
    assert_eq!(m.calls.load(SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transform_sends_its_node_params_as_x_params() {
    let m = Arc::new(Mock::default());
    let nodes = NODES.replace("retries: 1,", "retries: 1, params: {k: 1, s: año},");
    let (s, _) = run(m.clone(), &nodes).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    assert_eq!(*m.params.lock().unwrap(), [r#"{"k":1,"s":"a\u00f1o"}"#; 2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_service_call_of_a_transform_is_a_usage_record_like_a_service_node() {
    let m = Arc::new(Mock::default());
    m.fail_first.store(1, SeqCst);
    let (s, _, usage) = run_metered(m.clone(), NODES).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let ev = usage.0.lock().unwrap();
    let calls: Vec<_> = ev
        .iter()
        .filter(|e| e.kind == archaic_recipes_run::usage::Kind::Service)
        .collect();
    // one record per region, the retry inside it; on the node and the page, with the server and the tokens of the reply
    assert_eq!(calls.len(), 2, "{ev:?}");
    for e in calls {
        assert_eq!((e.node.as_str(), e.page_id.as_str()), ("seg", "p1"));
        assert_eq!(e.service.as_deref(), Some("segmenter"));
        assert_eq!(e.outcome, archaic_recipes_run::usage::Outcome::Ok);
        assert!(
            e.url
                .as_deref()
                .is_some_and(|u| u.starts_with("http://127.0.0.1:"))
        );
        assert_eq!((e.tokens_in, e.tokens_out), (Some(3), Some(4)));
    }
    // the nodes' own records name no service
    assert!(
        ev.iter()
            .filter(|e| e.kind != archaic_recipes_run::usage::Kind::Service)
            .all(|e| e.service.is_none()),
        "{ev:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_service_call_of_a_transform_is_recorded_as_failed() {
    let m = Arc::new(Mock::default());
    m.fail_first.store(100, SeqCst);
    let (s, _, usage) = run_metered(m.clone(), NODES).await;
    assert_eq!(s.pages_failed.len(), 1);
    let ev = usage.0.lock().unwrap();
    let failed = ev.iter().find(|e| {
        e.kind == archaic_recipes_run::usage::Kind::Service
            && matches!(&e.outcome, archaic_recipes_run::usage::Outcome::Failed(w) if w.contains("503"))
    });
    assert!(
        failed.is_some_and(|e| e.node == "seg" && e.url.is_some()),
        "{ev:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_raw_call_of_a_transform_reaches_the_usage_record_of_its_node() {
    let m = Arc::new(Mock::default());
    let nodes = format!(
        "{NODES}- {{id: raw, name: test.raw, inputs: {{page: seg.page}}, outputs: {{page: pool}}}}\n"
    );
    let (s, _, usage) = run_metered(m, &nodes).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let ev = usage.0.lock().unwrap();
    let raw = ev.iter().find(|e| e.node == "raw").unwrap();
    assert_eq!((raw.tokens_in, raw.tokens_out), (Some(5), Some(6)));
    assert_eq!(raw.outcome, archaic_recipes_run::usage::Outcome::Ok);
}
