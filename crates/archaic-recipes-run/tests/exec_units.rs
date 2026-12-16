//! Per-unit nodes (`each: line | region`, `select`, `window`) and the built-in `lines.policy`, run through the executor over a `Pool<String, ()>`.
use archaic_recipes_core::chat::{ChatClient, ChatRequest};
use archaic_recipes_core::{Plan, Recipe, ServiceSig, check};
use archaic_recipes_run::pool::{
    AnyPool, LineId, Pool, PoolParts, RegionId, RegionInfo, UnitNotes, window,
};
use archaic_recipes_run::transform::{Applied, Deps, Ports, Unit, UnitOut};
use archaic_recipes_run::{
    OutputWriter, PageInput, RunSummary, ServiceMap, TransformSet, UsageEvent, UsageSink, Value,
    catalogue, run_with_timeout,
};
use futures::future::BoxFuture;
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type P = Pool<String, ()>;

/// One unit as it ran: page, node name, unit id, start, end.
type Ran = (String, String, String, Instant, Instant);

/// `test.x` and `test.y` append their letter to a line after sleeping `params.sleep[<line>]` ms; a line `boom` panics; `params.window` makes
/// `test.y` check that its neighbours already carry the `x`. `test.r` notes the region it saw. `test.chat` makes one model call per line.
#[derive(Default)]
struct Units {
    ran: Mutex<Vec<Ran>>,
    in_flight: Mutex<HashMap<String, usize>>,
    max_in_flight: Mutex<HashMap<String, usize>>,
}

impl Units {
    fn max(&self, name: &str) -> usize {
        self.max_in_flight
            .lock()
            .unwrap()
            .get(name)
            .copied()
            .unwrap_or(0)
    }
    fn ran(&self, page: &str, name: &str) -> HashMap<String, (Instant, Instant)> {
        self.ran
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.0 == page && r.1 == name)
            .map(|r| (r.2.clone(), (r.3, r.4)))
            .collect()
    }
}

impl TransformSet for Units {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let sig = ServiceSig {
            inputs: [("page".to_string(), archaic_recipes_core::PortType::Pool)].into(),
            outputs: [("page".to_string(), archaic_recipes_core::PortType::Pool)].into(),
        };
        ["test.x", "test.y", "test.r", "test.chat"]
            .map(|n| (n.to_string(), sig.clone()))
            .into()
    }
    fn is_model(&self, name: &str) -> bool {
        name == "test.chat"
    }
    fn apply(
        &self,
        name: &str,
        _: &Ports,
        _: &Json,
        _: &Deps,
        _: Option<&dyn ChatClient>,
    ) -> Result<Applied, String> {
        Err(format!("{name} runs per unit only"))
    }
    fn apply_unit(
        &self,
        name: &str,
        unit: Unit<'_>,
        _: &Ports,
        params: &Json,
        deps: &Deps,
        chat: Option<&dyn ChatClient>,
    ) -> Result<(UnitOut, Option<(u64, u64)>), String> {
        let start = Instant::now();
        {
            let mut f = self.in_flight.lock().unwrap();
            let n = f.entry(name.to_string()).or_default();
            *n += 1;
            let mut m = self.max_in_flight.lock().unwrap();
            let m = m.entry(name.to_string()).or_default();
            *m = (*m).max(*n);
        }
        let out = (|| match unit {
            Unit::Region { pool, id } => {
                let mut notes = UnitNotes::default();
                notes
                    .notes
                    .insert("kind".into(), pool.regions()[id].kind.clone().into());
                Ok((id.to_string(), UnitOut::Region(notes)))
            }
            Unit::Line { pool, id } => {
                let p = pool.as_any().downcast_ref::<P>().ok_or("not a test pool")?;
                let text = &p.lines()[id];
                assert!(text.as_str() != "boom", "boom");
                if let Some(ms) = params["sleep"][id.as_ref() as &str].as_u64() {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                if let Some(w) = params["window"].as_u64() {
                    for n in window(pool.order(), id, w as usize) {
                        if !p.lines()[n].ends_with('x') {
                            return Err(format!("{id} ran before {n} had its x"));
                        }
                    }
                }
                if name == "test.chat" {
                    chat.ok_or("no chat client")?.chat(&ChatRequest {
                        messages: vec![],
                        max_tokens: 1,
                        regex: None,
                    })?;
                }
                let letter = if name == "test.y" { "y" } else { "x" };
                let line: Arc<dyn std::any::Any + Send + Sync> =
                    Arc::new(format!("{text}{letter}"));
                Ok((id.to_string(), UnitOut::Line(line, UnitNotes::default())))
            }
        })();
        *self.in_flight.lock().unwrap().get_mut(name).unwrap() -= 1;
        let (unit_id, out) = out?;
        self.ran.lock().unwrap().push((
            deps.page_id.clone(),
            name.to_string(),
            unit_id,
            start,
            Instant::now(),
        ));
        Ok((out, Some((99, 99))))
    }
}

fn lid(s: &str) -> LineId {
    LineId::try_new(s).unwrap()
}

/// Lines `l1..` with these texts; region `r1` (kind `text`) holds every line, `r2` is a `figure` of class `photo`, `r3` a `table`.
fn pool(texts: &[&str], score: &[(&str, f32)]) -> Arc<dyn AnyPool> {
    let ids: Vec<LineId> = (1..=texts.len()).map(|i| lid(&format!("l{i}"))).collect();
    let info = |kind: &str, class: Option<&str>| RegionInfo {
        kind: kind.into(),
        class: class.map(str::to_string),
        bbox: [0, 0, 1, 1],
    };
    let rid = |s: &str| RegionId::try_new(s).unwrap();
    Arc::new(
        Pool::try_new(PoolParts {
            shell: (),
            lines: ids
                .iter()
                .cloned()
                .zip(texts.iter().map(|t| t.to_string()))
                .collect(),
            order: ids.clone(),
            regions: [
                (rid("r1"), info("text", None)),
                (rid("r2"), info("figure", Some("photo"))),
                (rid("r3"), info("table", None)),
            ]
            .into(),
            members: [(rid("r1"), ids)].into(),
            cells: HashMap::new(),
            score: score.iter().map(|(l, s)| (lid(l), *s)).collect(),
        })
        .unwrap(),
    )
}

fn plan(set: &Units, nodes: &str) -> Plan {
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: page, type: pool}}]\nmodels: {{vllm: {{model: m}}}}\nnodes:\n{nodes}"
    ))
    .unwrap();
    check(&r, &catalogue(set)).unwrap()
}

/// Every page's written pools, by wire.
#[derive(Default)]
struct Keep(Mutex<Vec<(String, BTreeMap<String, Value>)>>);
impl OutputWriter for Keep {
    fn write<'a>(
        &'a self,
        id: &'a str,
        out: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        self.0.lock().unwrap().push((id.into(), out.clone()));
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<UsageEvent>>);
impl UsageSink for Events {
    fn record(&self, e: UsageEvent) {
        self.0.lock().unwrap().push(e);
    }
}

async fn run_on(
    set: Arc<Units>,
    plan: &Plan,
    pages: Vec<(&str, Arc<dyn AnyPool>)>,
    services: &ServiceMap,
) -> (RunSummary, Keep, Arc<Events>) {
    let keep = Keep::default();
    let events = Arc::new(Events::default());
    let pages = pages.into_iter().map(|(id, p)| PageInput {
        id: id.into(),
        inputs: [("page".to_string(), Value::Pool(p))].into(),
    });
    let s = run_with_timeout(
        set,
        plan,
        futures::stream::iter(pages),
        services,
        events.clone(),
        &keep,
        Duration::from_secs(10),
    )
    .await;
    (s, keep, events)
}

fn texts(out: &Value) -> Vec<String> {
    let Value::Pool(p) = out else {
        panic!("not a pool")
    };
    let t = p.as_any().downcast_ref::<P>().unwrap();
    p.order().iter().map(|l| (*t.lines()[l]).clone()).collect()
}

fn the_pool(out: &Value) -> &P {
    let Value::Pool(p) = out else {
        panic!("not a pool")
    };
    p.as_any().downcast_ref::<P>().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_line_runs_one_unit_per_line_and_keeps_order() {
    let set = Arc::new(Units::default());
    let plan = plan(
        &set,
        "- {id: a, name: test.x, each: line, concurrency: 4, inputs: {page: input.page}, outputs: {page: pool}, params: {sleep: {l1: 60, l2: 30}}}\n",
    );
    let (s, keep, _) = run_on(
        set.clone(),
        &plan,
        vec![("p1", pool(&["a", "b", "c", "d"], &[]))],
        &ServiceMap::default(),
    )
    .await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let out = &keep.0.lock().unwrap()[0].1["a.page"];
    assert_eq!(texts(out), ["ax", "bx", "cx", "dx"]);
    assert_eq!(set.ran("p1", "test.x").len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn select_runs_only_the_selected_lines() {
    let set = Arc::new(Units::default());
    let plan = plan(
        &set,
        "- {id: pol, name: lines.policy, inputs: {page: input.page}, outputs: {page: pool}, params: {name: low, mode: below, below: 0.5}}\n\
         - {id: a, name: test.x, each: line, select: low, concurrency: 4, inputs: {page: pol.page}, outputs: {page: pool}}\n",
    );
    let input = pool(&["a", "b", "c"], &[("l1", 0.9), ("l2", 0.1), ("l3", 0.8)]);
    let (s, keep, _) = run_on(
        set.clone(),
        &plan,
        vec![("p1", input.clone())],
        &ServiceMap::default(),
    )
    .await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let out = the_pool(&keep.0.lock().unwrap()[0].1["a.page"]).clone();
    let before = input.as_any().downcast_ref::<P>().unwrap();
    assert_eq!(*out.lines()[&lid("l2")], "bx");
    for l in ["l1", "l3"] {
        assert!(Arc::ptr_eq(&out.lines()[&lid(l)], &before.lines()[&lid(l)]));
    }
    assert_eq!(set.ran("p1", "test.x").len(), 1);

    // an unknown selection fails the page
    let plan = self::plan(
        &set,
        "- {id: a, name: test.x, each: line, select: nope, inputs: {page: input.page}, outputs: {page: pool}}\n",
    );
    let (s, _, _) = run_on(set, &plan, vec![("p2", input)], &ServiceMap::default()).await;
    assert_eq!(s.pages_failed[0].1, "a: no selection nope on the page");
}

#[tokio::test(flavor = "multi_thread")]
async fn window_waits_for_the_neighbours() {
    let set = Arc::new(Units::default());
    let plan = plan(
        &set,
        "- {id: a, name: test.x, each: line, concurrency: 8, inputs: {page: input.page}, outputs: {page: pool}, params: {sleep: {l3: 300}}}\n\
         - {id: b, name: test.y, each: line, window: 1, concurrency: 8, inputs: {page: a.page}, outputs: {page: pool}, params: {window: 1}}\n",
    );
    let (s, keep, _) = run_on(
        set.clone(),
        &plan,
        vec![("p1", pool(&["a", "b", "c", "d", "e", "f"], &[]))],
        &ServiceMap::default(),
    )
    .await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    assert_eq!(
        texts(&keep.0.lock().unwrap()[0].1["b.page"]),
        ["axy", "bxy", "cxy", "dxy", "exy", "fxy"]
    );
    let (a, b) = (set.ran("p1", "test.x"), set.ran("p1", "test.y"));
    let slow_end = a["l3"].1;
    // l2..l4 wait for l3; l1 and l5, l6 do not
    for l in ["l2", "l3", "l4"] {
        assert!(b[l].0 >= slow_end, "{l} started before l3 ended");
    }
    for l in ["l1", "l5", "l6"] {
        assert!(b[l].1 < slow_end, "{l} waited for l3");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn window_units_never_deadlock_and_respect_the_limit() {
    for conc in [1, 4] {
        let set = Arc::new(Units::default());
        let plan = plan(
            &set,
            &format!(
                "- {{id: a, name: test.x, each: line, concurrency: {conc}, inputs: {{page: input.page}}, outputs: {{page: pool}}, params: {{sleep: {{l1: 5, l4: 5, l7: 5}}}}}}\n\
                 - {{id: b, name: test.y, each: line, window: 3, concurrency: {conc}, inputs: {{page: a.page}}, outputs: {{page: pool}}, params: {{window: 3, sleep: {{l2: 5}}}}}}\n"
            ),
        );
        let lines = ["a", "b", "c", "d", "e", "f", "g"];
        let pages = ["p1", "p2", "p3"].map(|p| (p, pool(&lines, &[]))).to_vec();
        let (s, _, _) = tokio::time::timeout(
            Duration::from_secs(5),
            run_on(set.clone(), &plan, pages, &ServiceMap::default()),
        )
        .await
        .expect("the run finishes");
        assert_eq!(s.pages_ok, 3, "{:?}", s.pages_failed);
        assert!(set.max("test.x") <= conc && set.max("test.y") <= conc);
        assert_eq!(set.ran.lock().unwrap().len(), 42);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_region_runs_for_the_selected_kind_or_class() {
    let set = Arc::new(Units::default());
    let plan = plan(
        &set,
        "- {id: f, name: test.r, each: region, select: photo, concurrency: 4, inputs: {page: input.page}, outputs: {page: pool}}\n\
         - {id: t, name: test.r, each: region, select: table, inputs: {page: f.page}, outputs: {page: pool}}\n\
         - {id: all, name: test.r, each: region, inputs: {page: input.page}, outputs: {page: pool}}\n",
    );
    let (s, keep, _) = run_on(
        set.clone(),
        &plan,
        vec![("p1", pool(&["a"], &[]))],
        &ServiceMap::default(),
    )
    .await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let out = &keep.0.lock().unwrap()[0].1;
    let results = |w: &str| {
        let mut r: Vec<String> = the_pool(&out[w])
            .results()
            .iter()
            .map(|(k, v)| format!("{k}:{}", v.notes["kind"].as_str().unwrap()))
            .collect();
        r.sort();
        r
    };
    assert_eq!(results("t.page"), ["r2:figure", "r3:table"]);
    assert_eq!(results("all.page"), ["r1:text", "r2:figure", "r3:table"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_line_node_on_a_page_without_lines_finishes() {
    let set = Arc::new(Units::default());
    let plan = plan(
        &set,
        "- {id: a, name: test.x, each: line, inputs: {page: input.page}, outputs: {page: pool}}\n\
         - {id: b, name: test.y, each: line, window: 2, inputs: {page: a.page}, outputs: {page: pool}}\n\
         - {id: r, name: test.r, each: region, inputs: {page: b.page}, outputs: {page: pool}}\n",
    );
    let (s, keep, _) = run_on(
        set.clone(),
        &plan,
        vec![("p1", pool(&[], &[]))],
        &ServiceMap::default(),
    )
    .await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let out = the_pool(&keep.0.lock().unwrap()[0].1["r.page"]).clone();
    assert!(out.lines().is_empty());
    assert_eq!(out.results().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_unit_fails_only_its_page() {
    let set = Arc::new(Units::default());
    let plan = plan(
        &set,
        "- {id: a, name: test.x, each: line, concurrency: 2, inputs: {page: input.page}, outputs: {page: pool}}\n",
    );
    let pages = vec![
        ("p1", pool(&["a", "b"], &[])),
        ("p2", pool(&["a", "boom", "c"], &[])),
        ("p3", pool(&["a"], &[])),
    ];
    let (s, keep, events) = run_on(set, &plan, pages, &ServiceMap::default()).await;
    assert_eq!(s.pages_ok, 2);
    assert_eq!(s.pages_failed.len(), 1);
    assert_eq!(s.pages_failed[0].0, "p2");
    assert!(
        s.pages_failed[0].1.starts_with("a: ") && s.pages_failed[0].1.contains("panicked"),
        "{:?}",
        s.pages_failed
    );
    let written: Vec<String> = keep.0.lock().unwrap().iter().map(|w| w.0.clone()).collect();
    assert_eq!(written, ["p1", "p3"]);
    let ev = events.0.lock().unwrap();
    let p2: Vec<_> = ev.iter().filter(|e| e.page_id == "p2").collect();
    assert_eq!(p2.len(), 1);
    assert!(matches!(
        p2[0].outcome,
        archaic_recipes_run::usage::Outcome::Failed(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn one_usage_event_per_node_and_page_with_summed_tokens() {
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            axum::Json(json!({"choices": [{"message": {"content": "x"},
                "logprobs": {"content": [{"token": "token_id:1", "logprob": -1.0}, {"token": "token_id:2", "logprob": -1.0}]}}],
                "usage": {"prompt_tokens": 11}}))
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let set = Arc::new(Units::default());
    let plan = plan(
        &set,
        "- {id: c, name: test.chat, each: line, concurrency: 3, inputs: {page: input.page}, outputs: {page: pool}, params: {sleep: {l1: 50}}}\n",
    );
    let (s, _, events) = run_on(
        set,
        &plan,
        vec![
            ("p1", pool(&["a", "b", "c"], &[])),
            ("p2", pool(&["a"], &[])),
        ],
        &ServiceMap::from_yaml(&format!("vllm: {url}\n")).unwrap(),
    )
    .await;
    assert_eq!(s.pages_ok, 2, "{:?}", s.pages_failed);
    let ev = events.0.lock().unwrap();
    assert_eq!(ev.len(), 2);
    let p1 = ev.iter().find(|e| e.page_id == "p1").unwrap();
    // the engine's count, not the set's own (99, 99)
    assert_eq!((p1.tokens_in, p1.tokens_out), (Some(33), Some(6)));
    assert!(p1.ms >= 50 && p1.stats.is_none() && p1.node == "c");
    assert_eq!(s.per_node_ms.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_modes() {
    let set = Arc::new(Units::default());
    let input = pool(
        &["a", "b", "c"],
        &[("l1", 0.4), ("l2", 0.6)], // l3 has no score
    );
    let picked = |mode: &str| {
        let set = set.clone();
        let input = input.clone();
        let plan = plan(
            &set,
            &format!(
                "- {{id: pol, name: lines.policy, inputs: {{page: input.page}}, outputs: {{page: pool}}, params: {{name: second, {mode}}}}}\n"
            ),
        );
        async move {
            let (s, keep, _) = run_on(set, &plan, vec![("p", input)], &ServiceMap::default()).await;
            if let Some((_, e)) = s.pages_failed.first() {
                return Err(e.clone());
            }
            let w = keep.0.lock().unwrap();
            let Value::Pool(p) = &w[0].1["pol.page"] else {
                panic!()
            };
            Ok(p.selection("second")
                .unwrap()
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>())
        }
    };
    assert_eq!(picked("mode: on").await.unwrap(), ["l1", "l2", "l3"]);
    assert!(picked("mode: off").await.unwrap().is_empty());
    assert_eq!(
        picked("mode: below, below: 0.5").await.unwrap(),
        ["l1", "l3"]
    );
    let e = picked("mode: below, below: 1.5").await.unwrap_err();
    assert!(e.starts_with("pol: ") && e.contains("below"), "{e}");
    assert!(picked("mode: below").await.unwrap_err().contains("below"));
    assert!(picked("mode: sometimes").await.is_err());
}
