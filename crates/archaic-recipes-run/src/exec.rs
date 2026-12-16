use crate::service::{self, ServiceMap};
use crate::transform;
use crate::usage::{Kind, Outcome, UsageEvent, UsageSink};
use crate::value::Value;
use archaic_recipes_core::{NodeKind, Plan};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// One page entering the run: values for the recipe's `input.<name>` wires.
pub struct PageInput {
    pub id: String,
    pub inputs: BTreeMap<String, Value>,
}

/// Receives each finished page, always in page order. `outputs` is keyed `node.port`.
pub trait OutputWriter: Send + Sync {
    /// Async so a slow store never stalls the pages in flight; the runner starts writes in page order.
    fn write<'a>(
        &'a self,
        page_id: &'a str,
        outputs: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>>;
}

/// `<dir>/<page_id>.<node>.<port>.<ext>`.
pub struct DirWriter(pub PathBuf);

impl OutputWriter for DirWriter {
    fn write<'a>(
        &'a self,
        page_id: &'a str,
        outputs: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async move { self.write_now(page_id, outputs) })
    }
}

impl DirWriter {
    fn write_now(&self, page_id: &str, outputs: &BTreeMap<String, Value>) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.0)?;
        for (wire, v) in outputs {
            let (ext, body): (_, Bytes) = match v {
                Value::Image(b) => ("bin", (**b).clone()),
                Value::Alto(_) | Value::Doc(_) => ("xml", v.alto_xml().unwrap_or_default().into()),
                Value::Text(s) => ("txt", s.as_bytes().to_vec().into()),
                Value::Layout(_) | Value::Json(_) | Value::PeroResult(_) => {
                    ("json", serde_json::to_vec(&v.to_json())?.into())
                }
                // the checker refuses a pool output; this guards a hand-built plan
                Value::Pool(_) => {
                    return Err(std::io::Error::other(
                        "pool is an internal wire, not an output",
                    ));
                }
            };
            std::fs::write(self.0.join(format!("{page_id}.{wire}.{ext}")), body)?;
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct RunSummary {
    pub pages_ok: usize,
    pub pages_failed: Vec<(String, String)>,
    pub per_node_ms: BTreeMap<String, u64>,
}

/// Pages in flight at once; bounds memory on long streams.
const PAGES_IN_FLIGHT: usize = 64;

struct Ctx<'a> {
    plan: &'a Plan,
    services: &'a ServiceMap,
    client: reqwest::Client,
    timeout: Duration,
    sems: BTreeMap<String, Arc<Semaphore>>,
    sink: Arc<dyn UsageSink>,
    run_id: String,
    chat: Option<Arc<crate::vllm_http::HttpChat>>,
    set: Arc<dyn transform::TransformSet>,
}

struct PageDone {
    seq: usize,
    id: String,
    result: Result<BTreeMap<String, Value>, String>,
    ms: BTreeMap<String, u64>,
}

/// One node of one page: its outputs (or the error) and the milliseconds it took. Nodes of a page run as soon as their inputs exist, so independent branches overlap.
async fn run_node(
    cx: &Ctx<'_>,
    n: &archaic_recipes_core::Node,
    page_id: &str,
    ins: BTreeMap<String, Value>,
) -> (Result<BTreeMap<String, Value>, String>, u64) {
    let t = Instant::now();
    let res = async {
        // the server the call went to (after failover; the last one tried when it failed)
        let mut url_used: Option<String> = None;
        let mut stats = None;
        let (kind, res) = match &n.kind {
            NodeKind::Transform { name } => (Kind::Transform, {
                let _permit = cx.sems[&n.id].acquire().await.unwrap();
                transform::apply(
                    cx.set.clone(),
                    name.clone(),
                    ins.clone(),
                    n.params.clone(),
                    transform::Deps {
                        layout: cx
                            .set
                            .needs_layout(name)
                            .then(|| transform::layout_client(cx.services, &cx.client))
                            .flatten(),
                        chat: cx.chat.clone(),
                        page_id: page_id.to_string(),
                    },
                )
                .await
                .map(|(ports, tokens, st)| {
                    stats = st;
                    (ports, tokens)
                })
            }),
            NodeKind::Service { service, path } => (Kind::Service, {
                let pool = cx.services.0.get(service).ok_or(format!(
                    "{}: service `{service}` is not in services.yaml",
                    n.id
                ))?;
                let limit = n.timeout_secs.map_or(cx.timeout, Duration::from_secs);
                let mut last = String::new();
                let mut ok = None;
                'attempts: for attempt in 0..=n.retries {
                    if attempt > 0 {
                        // The permit is not held while backing off.
                        tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
                    }
                    let _permit = cx.sems[&n.id].acquire().await.unwrap();
                    // A URL that fails is replaced by another before the attempt counts as failed.
                    let mut tried = vec![];
                    while let Some(lease) = pool.pick(&tried) {
                        url_used = Some(lease.url.to_string());
                        let url = lease.url.join(path).map_err(|e| format!("{}: {e}", n.id))?;
                        let call = service::call(
                            &cx.client, url, page_id, &ins, &n.outputs, &n.params, &n.headers,
                        );
                        let call = tokio::time::timeout(limit, call).await.unwrap_or_else(|_| {
                            Err((format!("timed out after {}s", limit.as_secs_f64()), true))
                        });
                        match call {
                            Ok(r) => {
                                ok = Some((r.outputs, r.tokens));
                                break 'attempts;
                            }
                            Err((e, retry)) => {
                                last = e;
                                if !retry {
                                    break 'attempts;
                                }
                                tried.push(lease.index);
                            }
                        }
                    }
                }
                ok.ok_or(last)
            }),
        };
        let elapsed = t.elapsed().as_millis() as u64;
        cx.sink.record(UsageEvent {
            run_id: cx.run_id.clone(),
            page_id: page_id.to_string(),
            node: n.id.clone(),
            kind,
            ms: elapsed,
            outcome: res
                .as_ref()
                .map_or_else(|e| Outcome::Failed(e.clone()), |_| Outcome::Ok),
            url: url_used,
            stats,
            tokens_in: res.as_ref().ok().and_then(|(_, t)| t.map(|t| t.0)),
            tokens_out: res.as_ref().ok().and_then(|(_, t)| t.map(|t| t.1)),
        });
        let (outs, _) = res.map_err(|e| format!("{}: {e}", n.id))?;
        Ok::<_, String>(outs)
    }
    .await;
    (res, t.elapsed().as_millis() as u64)
}

async fn run_page(cx: &Ctx<'_>, seq: usize, page: PageInput, sinks: &BTreeSet<String>) -> PageDone {
    let mut vals: BTreeMap<String, Value> = page
        .inputs
        .into_iter()
        .map(|(k, v)| (format!("input.{k}"), v))
        .collect();
    let mut ms = BTreeMap::new();
    let mut result = Ok(());
    let nodes = &cx.plan.nodes;
    let mut started = vec![false; nodes.len()];
    // Wires a node finished without a value (an `optional` output a transform left out). A node reading one is skipped, and passes on the inputs that
    // share a name with its outputs. `nodes` is in dependency order, so one pass readies everything a skip unblocks.
    let mut absent: BTreeSet<String> = BTreeSet::new();
    let mut running = FuturesUnordered::new();
    loop {
        // start every node whose inputs exist (none after a failure: what runs finishes, nothing new starts)
        for (i, n) in nodes.iter().enumerate().filter(|_| result.is_ok()) {
            if started[i]
                || !n
                    .inputs
                    .values()
                    .all(|w| vals.contains_key(&w.from) || absent.contains(&w.from))
            {
                continue;
            }
            started[i] = true;
            if n.inputs.values().any(|w| absent.contains(&w.from)) {
                for port in n.outputs.keys() {
                    let out = format!("{}.{port}", n.id);
                    match n.inputs.get(port).and_then(|w| vals.get(&w.from)) {
                        Some(v) => {
                            let v = v.clone();
                            vals.insert(out, v);
                        }
                        None => {
                            absent.insert(out);
                        }
                    }
                }
                continue;
            }
            let ins: BTreeMap<String, Value> = n
                .inputs
                .iter()
                .map(|(p, w)| (p.clone(), vals[&w.from].clone()))
                .collect();
            let page_id = page.id.as_str();
            running.push(async move { (i, run_node(cx, n, page_id, ins).await) });
        }
        let Some((i, (res, elapsed))) = running.next().await else {
            break;
        };
        *ms.entry(nodes[i].id.clone()).or_insert(0) += elapsed;
        match res {
            Ok(outs) => {
                absent.extend(
                    nodes[i]
                        .optional
                        .iter()
                        .filter(|p| !outs.contains_key(*p))
                        .map(|p| format!("{}.{p}", nodes[i].id)),
                );
                for (port, v) in outs {
                    vals.insert(format!("{}.{port}", nodes[i].id), v);
                }
            }
            Err(e) if result.is_ok() => result = Err(e),
            Err(_) => {}
        }
    }
    drop(running);
    if result.is_ok()
        && let Some(i) = started.iter().position(|s| !s)
    {
        let missing = nodes[i]
            .inputs
            .values()
            .find(|w| !vals.contains_key(&w.from));
        result = Err(format!(
            "{}: no value on {}",
            nodes[i].id,
            missing.map_or("?", |w| w.from.as_str())
        ));
    }
    // a declared output a skip left without a value is a failed page, never an empty one counted ok
    if result.is_ok()
        && let Some(w) = sinks.iter().find(|w| !vals.contains_key(*w))
    {
        result = Err(format!("no value on {w} (its node was skipped)"));
    }
    let result = result.map(|()| {
        vals.into_iter()
            .filter(|(k, _)| sinks.contains(k))
            .collect()
    });
    PageDone {
        seq,
        id: page.id,
        result,
        ms,
    }
}

/// Total time one service call may take unless overridden.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);

/// `run_with_timeout` with `DEFAULT_TIMEOUT` and no transforms beyond the public ones.
pub async fn run(
    plan: &Plan,
    pages: impl Stream<Item = PageInput>,
    services: &ServiceMap,
    sink: Arc<dyn UsageSink>,
    out: &dyn OutputWriter,
) -> RunSummary {
    run_with_timeout(
        Arc::new(transform::NoTransforms),
        plan,
        pages,
        services,
        sink,
        out,
        DEFAULT_TIMEOUT,
    )
    .await
}

/// Runs every page through the plan. Pages overlap; each node admits `concurrency` calls at once.
/// Written outputs are the recipe's declared outputs. A service call that exceeds its timeout
/// (a node's `timeout_secs`, else `timeout`) is a retryable error.
pub async fn run_with_timeout(
    set: Arc<dyn transform::TransformSet>,
    plan: &Plan,
    pages: impl Stream<Item = PageInput>,
    services: &ServiceMap,
    sink: Arc<dyn UsageSink>,
    out: &dyn OutputWriter,
    timeout: Duration,
) -> RunSummary {
    let read: BTreeSet<&str> = plan
        .nodes
        .iter()
        .flat_map(|n| n.inputs.values().map(|w| w.from.as_str()))
        .collect();
    // Declared recipe outputs; a recipe without any falls back to the ports no node reads.
    let sinks: BTreeSet<String> = if plan.outputs.is_empty() {
        plan.nodes
            .iter()
            .flat_map(|n| n.outputs.keys().map(|p| format!("{}.{p}", n.id)))
            .filter(|w| !read.contains(w.as_str()))
            .collect()
    } else {
        plan.outputs
            .iter()
            .filter_map(|o| o.wire.as_ref().map(|w| w.from.clone()))
            .collect()
    };
    let client = reqwest::Client::new();
    let cx = Ctx {
        plan,
        services,
        chat: transform::chat(services, &plan.models, &client, timeout),
        set,
        client,
        timeout,
        sems: plan
            .nodes
            .iter()
            .map(|n| {
                (
                    n.id.clone(),
                    Arc::new(Semaphore::new(n.concurrency.max(1) as usize)),
                )
            })
            .collect(),
        sink,
        run_id: format!(
            "run-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis())
        ),
    };
    let mut summary = RunSummary::default();
    let (cx, sinks) = (&cx, &sinks);
    let mut input = Box::pin(pages.enumerate());
    let mut running = FuturesUnordered::new();
    let mut writing = FuturesUnordered::new();
    let (mut next, mut waiting, mut exhausted) = (0, BTreeMap::new(), false);
    // Only pull a page while in-flight plus finished-but-unwritten pages are under the cap.
    loop {
        let room = !exhausted && running.len() + waiting.len() + writing.len() < PAGES_IN_FLIGHT;
        tokio::select! {
            p = input.next(), if room => {
                match p {
                    Some((seq, p)) => running.push(run_page(cx, seq, p, sinks)),
                    None => exhausted = true,
                }
            }
            Some(d) = running.next() => {
                waiting.insert(d.seq, d);
                while let Some(d) = waiting.remove(&next) {
                    next += 1;
                    for (k, v) in d.ms {
                        *summary.per_node_ms.entry(k).or_insert(0) += v;
                    }
                    match d.result {
                        Ok(o) => {
                            let id = d.id;
                            writing.push(async move {
                                let r = out.write(&id, &o).await.map_err(|e| format!("write: {e}"));
                                (id, r)
                            });
                        }
                        Err(e) => summary.pages_failed.push((d.id, e)),
                    }
                }
            }
            Some((id, r)) = writing.next() => match r {
                Ok(()) => summary.pages_ok += 1,
                Err(e) => summary.pages_failed.push((id, e)),
            },
            else => break,
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    /// `test.chat` makes one model call; `test.panic` panics on the text "boom".
    struct TestSet;
    impl transform::TransformSet for TestSet {
        fn signatures(&self) -> BTreeMap<String, archaic_recipes_core::TransformSig> {
            BTreeMap::new()
        }
        fn is_model(&self, n: &str) -> bool {
            n == "test.chat"
        }
        fn apply(
            &self,
            name: &str,
            ins: &BTreeMap<String, Value>,
            _: &serde_json::Value,
            _: &transform::Deps,
            chat: Option<&dyn archaic_recipes_core::chat::ChatClient>,
        ) -> Result<transform::Applied, String> {
            if name == "test.chat" {
                chat.ok_or("no `vllm` service or no declared `models: vllm`")?
                    .chat(&archaic_recipes_core::chat::ChatRequest {
                        messages: vec![],
                        max_tokens: 1,
                        regex: None,
                    })?;
                return Ok((
                    BTreeMap::from([(
                        "alto".to_string(),
                        Value::Alto(Arc::new(String::new().into())),
                    )]),
                    None,
                    None,
                ));
            }
            let Some(Value::Text(t)) = ins.get("text") else {
                return Err("no text".into());
            };
            assert!(**t != "boom", "boom");
            Ok((
                BTreeMap::from([("text".to_string(), Value::Text(t.clone()))]),
                None,
                None,
            ))
        }
    }
    use super::*;
    use archaic_recipes_core::{Catalogue, PortType, Recipe, ServiceSig, check};
    use std::sync::Mutex;

    struct Ids(std::sync::Mutex<Vec<String>>);
    impl OutputWriter for Ids {
        fn write<'a>(
            &'a self,
            id: &'a str,
            _: &'a BTreeMap<String, Value>,
        ) -> BoxFuture<'a, std::io::Result<()>> {
            self.0.lock().unwrap().push(id.into());
            Box::pin(async { Ok(()) })
        }
    }
    struct Null;
    impl UsageSink for Null {
        fn record(&self, _: UsageEvent) {}
    }

    #[tokio::test]
    async fn stalled_service_times_out_after_retries() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            let mut held = vec![];
            while let Ok((s, _)) = l.accept().await {
                h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                held.push(s); // accepted, never answered
            }
        });
        let r = Recipe::from_yaml(
            "name: t\nversion: 1\nmeter: page\ninputs: [{name: text, type: text}]\n\
             nodes:\n- {id: x, service: svc, path: /, retries: 1, inputs: {text: input.text}, outputs: {text: text}}\n",
        )
        .unwrap();
        let sig = ServiceSig {
            inputs: [("text".to_string(), PortType::Text)].into(),
            outputs: [("text".to_string(), PortType::Text)].into(),
        };
        let mut cat = Catalogue::default();
        cat.services.insert("svc".into(), sig);
        let plan = check(&r, &cat).unwrap();
        let map = ServiceMap::from_yaml(&format!("svc: {url}\n")).unwrap();
        let page = PageInput {
            id: "p1".into(),
            inputs: [("text".to_string(), Value::Text(Arc::new("a".into())))].into(),
        };
        let w = Ids(Default::default());
        let s = run_with_timeout(
            Arc::new(transform::NoTransforms),
            &plan,
            futures::stream::iter([page]),
            &map,
            Arc::new(Null),
            &w,
            Duration::from_millis(150),
        )
        .await;
        assert_eq!(s.pages_ok, 0);
        assert!(
            s.pages_failed[0].1.contains("timed out"),
            "{:?}",
            s.pages_failed
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tokens_reach_the_usage_sink() {
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({"choices": [{"message": {"content": "x"},
                    "logprobs": {"content": [{"token": "token_id:1", "logprob": -1.0}, {"token": "token_id:2", "logprob": -1.0}]}}],
                    "usage": {"prompt_tokens": 11}}))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let r = Recipe::from_yaml(
            "name: t\nversion: 1\nmeter: page\ninputs: [{name: text, type: text}]\n\
             nodes:\n- {id: x, name: test.chat, inputs: {text: input.text}, outputs: {alto: alto}}\n",
        )
        .unwrap();
        let sig = ServiceSig {
            inputs: [("text".to_string(), PortType::Text)].into(),
            outputs: [("alto".to_string(), PortType::Alto)].into(),
        };
        let mut cat = Catalogue::default();
        cat.transforms.insert("test.chat".into(), sig);
        let mut plan = check(&r, &cat).unwrap();
        plan.models.insert(
            "vllm".into(),
            archaic_recipes_core::ModelReq {
                model: "m".into(),
                kind: None,
                min_context: None,
            },
        );
        struct Keep(Mutex<Vec<UsageEvent>>);
        impl UsageSink for Keep {
            fn record(&self, e: UsageEvent) {
                self.0.lock().unwrap().push(e);
            }
        }
        let keep = Arc::new(Keep(Mutex::default()));
        let page = PageInput {
            id: "p1".into(),
            inputs: [("text".to_string(), Value::Text(Arc::new("a".into())))].into(),
        };
        let w = Ids(Default::default());
        let s = run_with_timeout(
            Arc::new(TestSet),
            &plan,
            futures::stream::iter([page]),
            &ServiceMap::from_yaml(&format!("vllm: {url}\n")).unwrap(),
            keep.clone(),
            &w,
            DEFAULT_TIMEOUT,
        )
        .await;
        assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
        let ev = keep.0.lock().unwrap();
        assert_eq!((ev[0].tokens_in, ev[0].tokens_out), (Some(11), Some(2)));
    }

    #[tokio::test]
    async fn panicking_transform_fails_only_that_page() {
        let r = Recipe::from_yaml(
            "name: t\nversion: 1\nmeter: page\ninputs: [{name: text, type: text}]\n\
             nodes:\n- {id: x, name: test.panic, inputs: {text: input.text}, outputs: {text: text}}\n",
        )
        .unwrap();
        let sig = ServiceSig {
            inputs: [("text".to_string(), PortType::Text)].into(),
            outputs: [("text".to_string(), PortType::Text)].into(),
        };
        let mut cat = Catalogue::default();
        cat.transforms.insert("test.panic".into(), sig);
        let plan = check(&r, &cat).unwrap();
        let page = |id: &str, t: &str| PageInput {
            id: id.into(),
            inputs: [("text".to_string(), Value::Text(Arc::new(t.into())))].into(),
        };
        let w = Ids(Default::default());
        let pages = futures::stream::iter([page("p1", "ok"), page("p2", "boom"), page("p3", "ok")]);
        let s = run_with_timeout(
            Arc::new(TestSet),
            &plan,
            pages,
            &ServiceMap::default(),
            Arc::new(Null),
            &w,
            DEFAULT_TIMEOUT,
        )
        .await;
        assert_eq!(s.pages_ok, 2);
        assert_eq!(s.pages_failed.len(), 1);
        assert_eq!(s.pages_failed[0].0, "p2");
        assert!(
            s.pages_failed[0].1.contains("panicked"),
            "{:?}",
            s.pages_failed
        );
        assert_eq!(*w.0.lock().unwrap(), ["p1", "p3"]);
    }
}
