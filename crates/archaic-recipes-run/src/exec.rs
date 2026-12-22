use crate::pool::{AnyPool, LineId, RegionId, UnitNotes, window};
use crate::service::{self, ServiceMap};
use crate::transform::{self, Ports, UnitId, UnitOut};
use crate::usage::{Kind, Outcome, UsageEvent, UsageSink};
use crate::value::Value;
use archaic_recipes_core::{Each, Node, NodeKind, Plan};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt};
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
                Value::Tsdo(d) => (
                    "tsdo.json",
                    d.to_json().map_err(std::io::Error::other)?.into(),
                ),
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
    chats: BTreeMap<String, Arc<crate::vllm_http::HttpChat>>,
    set: Arc<dyn transform::TransformSet>,
    contracts: BTreeMap<String, archaic_recipes_core::Contract>,
}

impl Ctx<'_> {
    fn deps(&self, n: &archaic_recipes_core::Node, name: &str, page_id: &str) -> transform::Deps {
        transform::Deps {
            layout: self
                .set
                .needs_layout(name)
                .then(|| transform::layout_client(self.services, &self.client))
                .flatten(),
            chat: self
                .chats
                .get(n.model.as_deref().unwrap_or("vllm"))
                .cloned(),
            services: n
                .uses
                .iter()
                .filter_map(|s| {
                    let mut c = self.client_for(n, s, "", page_id).ok()?;
                    c.meter = Some(service::Meter {
                        sink: self.sink.clone(),
                        run_id: self.run_id.clone(),
                        node: n.id.clone(),
                        service: s.clone(),
                    });
                    Some((s.clone(), c))
                })
                .collect(),
            page_id: page_id.to_string(),
        }
    }

    /// `service` as node `n` calls it for `page_id`: a contract service's declaration fills what the node leaves out (`path` empty, headers, timeout).
    fn client_for(
        &self,
        n: &Node,
        service: &str,
        path: &str,
        page_id: &str,
    ) -> Result<service::ServiceClient, String> {
        let pool = self
            .services
            .0
            .get(service)
            .ok_or(format!("service `{service}` is not in services.yaml"))?;
        let k = self.contracts.get(service);
        let mut headers = k.map(|k| k.headers.clone()).unwrap_or_default();
        headers.extend(n.headers.clone());
        Ok(service::ServiceClient {
            client: self.client.clone(),
            pool: pool.clone(),
            path: match k {
                Some(k) if path.is_empty() => k.path.clone(),
                _ => path.to_string(),
            },
            headers,
            json: k.is_some_and(|k| k.request == archaic_recipes_core::Request::Json),
            // a service node reads its declared ports, a transform gets every port the contract declares
            outputs: match (&n.kind, k) {
                (NodeKind::Transform { .. }, Some(k)) => k.outputs.clone(),
                _ => n.outputs.clone(),
            },
            retries: n.retries,
            limit: n
                .timeout_secs
                .or(k.and_then(|k| k.timeout_secs))
                .map_or(self.timeout, Duration::from_secs),
            page_id: page_id.to_string(),
            params: n.params.clone(),
            meter: None,
        })
    }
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
                    cx.deps(n, name, page_id),
                )
                .await
                .map(|(ports, tokens, st)| {
                    stats = st;
                    (ports, tokens)
                })
            }),
            NodeKind::Service { service, path } => (Kind::Service, {
                let c = cx
                    .client_for(n, service, path, page_id)
                    .map_err(|e| format!("{}: {e}", n.id))?;
                c.send(&ins, Some(&cx.sems[&n.id]), &mut url_used)
                    .await
                    .map(|r| (r.outputs, r.tokens))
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
            service: None,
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

/// A line unit's result, kept until the node's output pool is built.
type LineOut = (Arc<dyn Any + Send + Sync>, Arc<UnitNotes>);

/// What finished on a page: a whole node, or one unit of an `each` node (with when it started and ended).
enum Event {
    Node(usize, (Result<BTreeMap<String, Value>, String>, u64)),
    Unit(
        usize,
        UnitId,
        Result<(UnitOut, Option<(u64, u64)>), String>,
        Instant,
        Instant,
    ),
}

/// An `each` node's progress on one page.
struct UnitRun {
    /// The complete pool its results go on: its input, or the root of the `each: line` node it streams from.
    root: Arc<dyn AnyPool>,
    /// The node's other inputs, shared read-only by every unit.
    extra: Arc<Ports>,
    /// The `each: line` node it reads, if it reads one: its units see that node's results on their window only.
    from: Option<usize>,
    /// Units not started yet, in page order.
    todo: Vec<UnitId>,
    /// Unselected lines waiting for `from` to finish them.
    passing: Vec<LineId>,
    /// Lines as of this node's output, over `root`, and the lines it has finished.
    lines: HashMap<LineId, LineOut>,
    done: HashSet<LineId>,
    regions: Vec<(RegionId, Arc<UnitNotes>)>,
    running: usize,
    span: Option<(Instant, Instant)>,
    tokens: Option<(u64, u64)>,
    err: Option<String>,
    finished: bool,
}

impl UnitRun {
    /// `input` is the complete input pool, or the `each: line` node streamed from.
    fn new(
        n: &Node,
        input: Result<Arc<dyn AnyPool>, (usize, &UnitRun)>,
        extra: Ports,
    ) -> Result<Self, String> {
        let (root, from) = match input {
            Ok(p) => (p, None),
            Err((i, u)) => (u.root.clone(), Some(i)),
        };
        let mut run = UnitRun {
            root: root.clone(),
            extra: Arc::new(extra),
            from,
            todo: vec![],
            passing: vec![],
            lines: HashMap::new(),
            done: HashSet::new(),
            regions: vec![],
            running: 0,
            span: None,
            tokens: None,
            err: None,
            finished: false,
        };
        let sel = n.select.as_deref();
        if n.each == Some(Each::Region) {
            // a region selection of that name, else a kind or class
            let picked = sel.and_then(|s| root.region_selection(s));
            let mut ids: Vec<&RegionId> = root
                .regions()
                .iter()
                .filter(|(id, r)| match (picked, sel) {
                    (Some(p), _) => p.contains(*id),
                    (None, Some(s)) => r.kind == s || r.class.as_deref() == Some(s),
                    (None, None) => true,
                })
                .map(|(id, _)| id)
                .collect();
            ids.sort();
            run.todo = ids.into_iter().cloned().map(UnitId::Region).collect();
            return Ok(run);
        }
        let picked = match sel {
            None => None,
            Some(s) => Some(
                root.selection(s)
                    .ok_or(format!("{}: no selection {s} on the page", n.id))?,
            ),
        };
        for l in root.order() {
            if picked.is_none_or(|p| p.contains(l)) {
                run.todo.push(UnitId::Line(l.clone()));
            } else if from.is_some() {
                run.passing.push(l.clone());
            } else {
                run.done.insert(l.clone());
            }
        }
        Ok(run)
    }
}

/// The usage line of an `each` node on a page: its units' span, their tokens summed. A node whose setup failed (an unknown selection) has no `UnitRun`
/// and so writes none.
fn record_units(cx: &Ctx<'_>, page_id: &str, n: &Node, u: &UnitRun, outcome: Outcome) -> u64 {
    let ms = u.span.map_or(0, |(a, b)| (b - a).as_millis() as u64);
    cx.sink.record(UsageEvent {
        run_id: cx.run_id.clone(),
        page_id: page_id.to_string(),
        node: n.id.clone(),
        kind: Kind::Transform,
        ms,
        outcome,
        url: None,
        service: None,
        stats: None,
        tokens_in: u.tokens.map(|t| t.0),
        tokens_out: u.tokens.map(|t| t.1),
    });
    ms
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
    let page_id = page.id.as_str();
    let mut started = vec![false; nodes.len()];
    // Wires a node finished without a value (an `optional` output a transform left out). A node reading one is skipped, and passes on the inputs that
    // share a name with its outputs.
    let mut absent: BTreeSet<String> = BTreeSet::new();
    // `each` nodes by index, from when their input exists (or, streaming, when the `each: line` node they read has started)
    let mut units: BTreeMap<usize, UnitRun> = BTreeMap::new();
    // set once the page has failed: a unit that gets its permit after that does not run
    let failed = AtomicBool::new(false);
    let mut running: FuturesUnordered<BoxFuture<'_, Event>> = FuturesUnordered::new();
    loop {
        // Start what can start until nothing changes: a skipped node or a finished `each` node may ready others. None after a failure: what runs finishes,
        // nothing new starts.
        let mut changed = true;
        while changed && result.is_ok() {
            changed = false;
            for (i, n) in nodes.iter().enumerate() {
                if started[i] {
                    continue;
                }
                let ready = n
                    .inputs
                    .values()
                    .all(|w| vals.contains_key(&w.from) || absent.contains(&w.from));
                if ready && n.inputs.values().any(|w| absent.contains(&w.from)) {
                    started[i] = true;
                    changed = true;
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
                if n.each.is_some() {
                    let from = &n.inputs["page"].from;
                    // the other inputs are shared with every unit, so they must exist first
                    let mut extra = Ports::new();
                    for (p, w) in n.inputs.iter().filter(|(p, _)| *p != "page") {
                        if let Some(v) = vals.get(&w.from) {
                            extra.insert(p.clone(), v.clone());
                        }
                    }
                    if extra.len() + 1 != n.inputs.len() {
                        continue;
                    }
                    // reading an `each: line` node always goes through its units, finished or not, so a unit's view never depends on timing
                    let producer = (n.each == Some(Each::Line))
                        .then(|| {
                            nodes.iter().position(|m| {
                                m.each == Some(Each::Line) && *from == format!("{}.page", m.id)
                            })
                        })
                        .flatten()
                        .and_then(|p| units.get(&p).map(|u| (p, u)));
                    let input = match (producer, vals.get(from)) {
                        (Some(pu), _) => Err(pu),
                        (None, Some(Value::Pool(p))) => Ok(p.clone()),
                        (None, Some(_)) => {
                            result = Err(format!("{}: input `page` is not a pool", n.id));
                            break;
                        }
                        (None, None) => continue,
                    };
                    started[i] = true;
                    changed = true;
                    match UnitRun::new(n, input, extra) {
                        Ok(u) => {
                            units.insert(i, u);
                        }
                        Err(e) => {
                            result = Err(e);
                            break;
                        }
                    }
                    continue;
                }
                if !ready {
                    continue;
                }
                started[i] = true;
                let ins: BTreeMap<String, Value> = n
                    .inputs
                    .iter()
                    .map(|(p, w)| (p.clone(), vals[&w.from].clone()))
                    .collect();
                running.push(Box::pin(async move {
                    Event::Node(i, run_node(cx, n, page_id, ins).await)
                }));
            }
            let ids: Vec<usize> = units.keys().copied().collect();
            for i in ids {
                if result.is_err() {
                    break;
                }
                let n = &nodes[i];
                let mut u = units.remove(&i).expect("listed");
                if !u.finished {
                    let from = u.from.map(|p| &units[&p]);
                    if let Some(f) = from {
                        let before = u.passing.len();
                        u.passing.retain(|l| {
                            if !f.done.contains(l) {
                                return true;
                            }
                            if let Some(v) = f.lines.get(l) {
                                u.lines.insert(l.clone(), v.clone());
                            }
                            u.done.insert(l.clone());
                            false
                        });
                        changed |= u.passing.len() != before;
                    }
                    let order = u.root.order();
                    let (ready, wait): (Vec<UnitId>, Vec<UnitId>) = std::mem::take(&mut u.todo)
                        .into_iter()
                        .partition(|id| match (id, from) {
                            (UnitId::Line(l), Some(f)) => window(order, l, n.window as usize)
                                .iter()
                                .all(|w| f.done.contains(w)),
                            _ => true,
                        });
                    u.todo = wait;
                    for id in ready {
                        // the streamed node's results on the unit's window: the only lines it sees as that node left them
                        let near: Vec<_> = match (&id, from) {
                            (UnitId::Line(l), Some(f)) => window(order, l, n.window as usize)
                                .iter()
                                .filter_map(|w| {
                                    f.lines
                                        .get(w)
                                        .map(|(v, notes)| (w.clone(), v.clone(), notes.clone()))
                                })
                                .collect(),
                            _ => vec![],
                        };
                        let root = u.root.clone();
                        let extra = u.extra.clone();
                        let NodeKind::Transform { name } = &n.kind else {
                            unreachable!("the checker allows `each` on transforms only")
                        };
                        u.running += 1;
                        let failed = &failed;
                        running.push(Box::pin(async move {
                            let start = Instant::now();
                            // taken once the unit is ready, so a unit waiting on its window holds no permit
                            let _permit = cx.sems[&n.id].acquire().await.unwrap();
                            let r = if failed.load(Ordering::Relaxed) {
                                Err("stopped: the page failed".to_string())
                            } else {
                                // nothing to put on: share the pool, a `with_units` copy per unit is quadratic in the page's lines
                                let view = if near.is_empty() {
                                    Ok(root)
                                } else {
                                    root.with_units(near, vec![])
                                };
                                match view {
                                    Ok(view) => {
                                        transform::apply_unit(
                                            cx.set.clone(),
                                            name.clone(),
                                            view,
                                            id.clone(),
                                            extra,
                                            n.params.clone(),
                                            cx.deps(n, name, page_id),
                                        )
                                        .await
                                    }
                                    Err(e) => Err(e),
                                }
                            };
                            Event::Unit(i, id, r, start, Instant::now())
                        }));
                    }
                    if result.is_ok() && u.todo.is_empty() && u.passing.is_empty() && u.running == 0
                    {
                        u.finished = true;
                        changed = true;
                        // kept: a node streaming from this one still reads them
                        let lines = u
                            .lines
                            .iter()
                            .map(|(l, (v, notes))| (l.clone(), v.clone(), notes.clone()))
                            .collect();
                        let regions = std::mem::take(&mut u.regions);
                        let out = u.root.with_units(lines, regions);
                        let outcome = match &out {
                            Ok(_) => Outcome::Ok,
                            Err(e) => Outcome::Failed(e.clone()),
                        };
                        ms.insert(n.id.clone(), record_units(cx, page_id, n, &u, outcome));
                        match out {
                            Ok(p) => {
                                vals.insert(format!("{}.page", n.id), Value::Pool(p));
                            }
                            Err(e) => result = Err(format!("{}: {e}", n.id)),
                        }
                    }
                }
                units.insert(i, u);
            }
        }
        failed.store(result.is_err(), Ordering::Relaxed);
        let Some(ev) = running.next().await else {
            break;
        };
        match ev {
            Event::Node(i, (res, elapsed)) => {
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
            Event::Unit(i, id, res, start, end) => {
                let u = units.get_mut(&i).expect("a unit's node is listed");
                u.running -= 1;
                u.span = Some(
                    u.span
                        .map_or((start, end), |(a, b)| (a.min(start), b.max(end))),
                );
                let res = res.and_then(|(out, t)| {
                    if let Some((a, b)) = t {
                        let (x, y) = u.tokens.unwrap_or_default();
                        u.tokens = Some((x + a, y + b));
                    }
                    match (id, out) {
                        (UnitId::Line(l), UnitOut::Line(v, notes)) => {
                            u.done.insert(l.clone());
                            u.lines.insert(l, (v, Arc::new(notes)));
                            Ok(())
                        }
                        (UnitId::Region(r), UnitOut::Region(notes)) => {
                            u.regions.push((r, Arc::new(notes)));
                            Ok(())
                        }
                        _ => Err("a line unit answered for a region, or the reverse".to_string()),
                    }
                });
                if let Err(e) = res {
                    let e = format!("{}: {e}", nodes[i].id);
                    u.err.get_or_insert(e.clone());
                    if result.is_ok() {
                        result = Err(e);
                    }
                }
            }
        }
    }
    drop(running);
    // an `each` node the page's failure stopped still gets its one usage line
    for (i, u) in units.iter().filter(|(_, u)| !u.finished) {
        let why = u
            .err
            .clone()
            .unwrap_or_else(|| "stopped: the page failed".to_string());
        ms.insert(
            nodes[*i].id.clone(),
            record_units(cx, page_id, &nodes[*i], u, Outcome::Failed(why)),
        );
    }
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
        chats: transform::chats(services, &plan.models, &client, timeout),
        contracts: set.services(),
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

    #[tokio::test]
    async fn dir_writer_writes_a_tsdo_as_its_json() {
        let dir = std::env::temp_dir().join(format!("ar-dir-tsdo-{}", std::process::id()));
        let doc = |name: &str| {
            let d = crate::value::TsdoDoc::from_file(name.into(), Bytes::from_static(b"{}"));
            BTreeMap::from([("a.page".to_string(), Value::Tsdo(Arc::new(d)))])
        };
        let w = DirWriter(dir.clone());
        w.write("p1", &doc("p1.json")).await.unwrap();
        assert_eq!(
            std::fs::read(dir.join("p1.a.page.tsdo.json")).unwrap(),
            b"{}"
        );
        assert!(w.write("p2", &doc("p2.cbor")).await.is_err());
        assert!(!dir.join("p2.a.page.tsdo.json").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
