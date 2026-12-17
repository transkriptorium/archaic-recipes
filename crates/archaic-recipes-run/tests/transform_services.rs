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
        ["test.pick", "test.seg"]
            .map(|n| (n.to_string(), sig.clone()))
            .into()
    }
    fn services(&self) -> BTreeMap<String, Contract> {
        serde_yaml::from_str(
            "segmenter: {path: /page, request: image, inputs: {image: image}, outputs: {lines: json}}",
        )
        .unwrap()
    }
    fn apply(
        &self,
        _: &str,
        ins: &Ports,
        _: &serde_json::Value,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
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
}

async fn page(State(m): State<Arc<Mock>>, body: Bytes) -> (StatusCode, String) {
    if m.calls.fetch_add(1, SeqCst) < m.fail_first.load(SeqCst) {
        return (StatusCode::SERVICE_UNAVAILABLE, String::new());
    }
    m.bodies
        .lock()
        .unwrap()
        .push(String::from_utf8(body.to_vec()).unwrap());
    (StatusCode::OK, r#"{"lines": [1, 2]}"#.into())
}

async fn serve(m: Arc<Mock>) -> ServiceMap {
    let app = Router::new().route("/page", post(page)).with_state(m);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    ServiceMap::from_yaml(&format!("segmenter: {url}\n")).unwrap()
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

struct Quiet;
impl UsageSink for Quiet {
    fn record(&self, _: UsageEvent) {}
}

const NODES: &str = "\
- {id: pick, name: test.pick, inputs: {page: input.page}, outputs: {page: pool}}\n\
- {id: seg, name: test.seg, each: region, select: todo, uses: [segmenter], retries: 1, concurrency: 2, inputs: {page: pick.page}, outputs: {page: pool}}\n";

async fn run(m: Arc<Mock>, nodes: &str) -> (RunSummary, Keep) {
    let services = serve(m).await;
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: page, type: pool}}]\nnodes:\n{nodes}"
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
    let page = PageInput {
        id: "p1".into(),
        inputs: [("page".to_string(), Value::Pool(pool))].into(),
    };
    let s = run_with_timeout(
        Arc::new(Set),
        &plan,
        futures::stream::iter([page]),
        &services,
        Arc::new(Quiet),
        &keep,
        Duration::from_secs(10),
    )
    .await;
    (s, keep)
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
