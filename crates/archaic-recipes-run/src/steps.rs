//! The page as it was after each step, for a host that shows it. Off unless `RunOptions::steps` is given; then it changes no result:
//! the run only hands over what flows on its wires, which is shared and never copied, and all the rest happens on a thread of its own.
use crate::pero::BLOB_KEY;
use crate::pool::UnitNotes;
use crate::transform::{Ports, TransformSet};
use crate::tree::{self, AltoTree};
use crate::value::{AnyTsdo, Doc, Value};
use archaic_recipes_core::{CheckError, Node, NodeKind, Plan, PortType};
use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Steps that may wait for the host, and the memory they may hold together by a rough count. A run that is faster than its host loses the steps over
/// this, never time. One step alone may be larger.
const WAITING: usize = 256;
const WAITING_BYTES: u64 = 256 << 20;
/// How often the page of a step that is still working through its units is handed over, and its counts are told.
const PARTIAL_EVERY: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(500);

/// How a value that flows between steps is shown to a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// As a page: `TransformSet::page_state` makes one of it.
    Page,
    /// It is no page: beside it, as it is.
    Beside,
}

impl Shown {
    /// What holds for every host. `None`: a page, or part of one, which only the host's set can make (`TransformSet::shown`). There is no other
    /// arm, so that a new type has to be placed here.
    pub fn of(t: PortType) -> Option<Shown> {
        match t {
            PortType::Image | PortType::Json | PortType::Text | PortType::Files => {
                Some(Shown::Beside)
            }
            PortType::Layout
            | PortType::PeroResult
            | PortType::Alto
            | PortType::Doc
            | PortType::Pool
            | PortType::Tsdo => None,
        }
    }
}

/// The page after a step.
pub struct PageState {
    pub page: Arc<dyn AnyTsdo>,
    /// Ids this step gave, and the ids they came from: a line cut in two, a line that went into a table's cell. An id that is not here is new, or is the
    /// one it was. Kept beside the page, so that the page is the one the run has.
    pub came_from: BTreeMap<String, Vec<String>>,
}

/// What `TransformSet::page_state` makes a page of.
pub struct StateOf<'a> {
    pub page_id: &'a str,
    /// The transform that gave the value; `None` for a service.
    pub transform: Option<&'a str>,
    pub value: &'a Value,
    /// The page the step worked on, by its port; none when it read none, or only a part of one.
    pub inputs: &'a Ports,
    /// Width and height of the page's image, for a step that gave a layout and read the image; the image itself is not kept.
    pub image: Option<(u32, u32)>,
}

/// How a step stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepEnd {
    /// It works through its units (lines or regions), and these are not done: they are in the page as the step got them.
    Open(Vec<String>),
    Done,
    /// It had nothing to work on, and passed on what it read.
    Skipped,
    Failed(String),
}

/// One step of one page.
pub struct StepReport {
    pub page_id: String,
    pub node: String,
    pub end: StepEnd,
    /// The wire (`node.port`) with the page this step worked on: what it changed is the difference to that one, which need not be the step before. When both
    /// steps are half way, the report of that one that came last is the page this one had.
    pub base: Option<String>,
    /// The page it worked on, as in `StateOf`.
    pub inputs: Ports,
    /// What the step gave: what is no page is shown from here. Without images, PERO's matrix and the requests made ahead for a later step.
    pub outputs: Ports,
    /// The output `state` is made of; `None` when the step gave no page.
    pub shown: Option<String>,
    /// The page after the step; `None` when it gave none, an error when it could not be made.
    pub state: Option<Result<PageState, String>>,
    /// The time it took to make `state`, on this thread and not in the run.
    pub took: Duration,
}

/// Why the host did not get a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    /// The host was too slow: too many steps waited for it, or too large ones.
    TooSlow,
    /// The run was dropped, and with it what still waited.
    Cancelled,
    /// The host panicked while it was told.
    Panicked,
}

/// What a host hears last.
#[derive(Debug, Default)]
pub struct StepsEnd {
    /// The steps (page, node) it did not get.
    pub lost: Vec<(String, String, Lost)>,
    /// Why it was told of no step at all.
    pub error: Option<String>,
}

/// Hears of the steps, always on one thread that is not the run's: it may be slow, fail or panic, and the run neither waits nor fails.
pub trait StepSink: Send + Sync {
    /// Whether it wants to hear of this page, asked once, before its first step. Of a page it does not want nothing is made, told or named as lost.
    fn wants(&self, _page_id: &str) -> bool {
        true
    }
    fn step(&self, report: StepReport);
    /// The units of a step that are done, of how many; the latest figures, twice a second at most.
    fn progress(&self, _page_id: &str, _node: &str, _done: usize, _total: usize) {}
    /// The run has ended and nothing more comes. When the steps could not be told at all, this is called at once, on the run's own thread.
    fn end(&self, _end: StepsEnd) {}
}

/// `set.shown`, whatever a set does in it.
fn shown(set: &dyn TransformSet, t: PortType) -> Option<Shown> {
    catch_unwind(AssertUnwindSafe(|| set.shown(t))).unwrap_or(None)
}

/// The outputs of a plan that nothing says how to show: a recipe has none, or it can't run with `RunOptions::steps`.
pub fn check(plan: &Plan, set: &dyn TransformSet) -> Vec<CheckError> {
    let outs = plan.nodes.iter().flat_map(|n| {
        let of = move |(p, t): (&String, &PortType)| (n.id.clone(), p.clone(), *t);
        n.outputs.iter().map(of)
    });
    outs.filter(|(.., t)| shown(set, *t).is_none())
        .map(|(node, port, ty)| CheckError::NoState { node, port, ty })
        .collect()
}

/// The steps with more than one output that is a page: the step, the output that is shown, and those that are not.
pub fn one_of_many(plan: &Plan, set: &dyn TransformSet) -> Vec<(String, String, Vec<String>)> {
    let of = |n: &Node| {
        let mut all = pages(set, n).into_iter();
        let (first, rest) = (all.next()?, all.collect::<Vec<_>>());
        (!rest.is_empty()).then(|| (n.id.clone(), first, rest))
    };
    plan.nodes.iter().filter_map(of).collect()
}

/// A whole page before a part of one.
fn rank(t: PortType) -> u8 {
    match t {
        PortType::PeroResult => 1,
        PortType::Layout => 2,
        _ => 0,
    }
}

/// The outputs of a node that are pages, the one that is shown first.
fn pages(set: &dyn TransformSet, n: &Node) -> Vec<String> {
    let is_page = |t: PortType| shown(set, t) == Some(Shown::Page);
    let outs = n.outputs.iter().filter(|(_, t)| is_page(**t));
    let mut outs: Vec<_> = outs.map(|(p, t)| (rank(*t), p.clone())).collect();
    outs.sort();
    outs.into_iter().map(|(_, p)| p).collect()
}

/// The output of a node that is a page, and the port it read the page it worked on from.
fn wires(plan: &Plan, set: &dyn TransformSet, n: &Node) -> (Option<String>, Option<String>) {
    let out = pages(set, n).into_iter().next();
    let same = out.as_ref().filter(|p| n.inputs.contains_key(*p));
    let of_type = |wire: &str| {
        let (node, port) = wire.split_once('.')?;
        let from = plan.nodes.iter().find(|m| m.id == node)?;
        from.outputs.get(port).copied()
    };
    let typed = n.inputs.iter().filter_map(|(p, w)| {
        let t = of_type(&w.from).filter(|t| shown(set, *t) == Some(Shown::Page))?;
        Some((rank(t), p))
    });
    let base = same.or_else(|| typed.min_by_key(|(r, _)| *r).map(|(_, p)| p));
    let base = base.cloned();
    (out, base)
}

/// What a step read, as far as its page is made of it.
#[derive(Default)]
pub(crate) struct Before {
    page: Ports,
    image: Option<(u32, u32)>,
}

/// A value without what no page is made of, which can be many times its size; `None` for an image.
fn light(v: &Value) -> Option<Value> {
    Some(match v {
        Value::Image(_) => return None,
        Value::PeroResult(j) => match j.as_object() {
            Some(m) if m.contains_key(BLOB_KEY) => {
                let m = m.iter().filter(|(k, _)| *k != BLOB_KEY);
                let m = m.map(|(k, v)| (k.clone(), v.clone())).collect();
                Value::PeroResult(Arc::new(serde_json::Value::Object(m)))
            }
            _ => v.clone(),
        },
        Value::Pool(p) => Value::Pool(p.without_requests()),
        v => v.clone(),
    })
}

/// About how much memory a value holds.
fn weight(v: &Value) -> u64 {
    fn json(v: &serde_json::Value) -> u64 {
        use serde_json::Value as J;
        32 + match v {
            J::String(s) => s.len() as u64,
            J::Array(a) => a.iter().map(json).sum(),
            J::Object(m) => m.iter().map(|(k, v)| 48 + k.len() as u64 + json(v)).sum(),
            _ => 0,
        }
    }
    fn tree(e: &AltoTree) -> u64 {
        let attrs = e.attrs.iter().map(|(k, v)| 48 + (k.len() + v.len()) as u64);
        128 + attrs.sum::<u64>() + e.kids.iter().map(tree).sum::<u64>()
    }
    match v {
        Value::Doc(d) => match &**d {
            Doc::Alto(t) => tree(t),
        },
        // a line with its words and their readings
        Value::Pool(p) => 4096 * (1 + p.order().len() as u64),
        Value::Json(j) | Value::PeroResult(j) => json(j),
        Value::Layout(l) => 128 * l.len() as u64,
        v => v.file_len(),
    }
}

struct Said {
    page_id: String,
    node: usize,
    end: StepEnd,
    before: Before,
    outputs: Ports,
    weight: u64,
}

type Counts = BTreeMap<(String, usize), (usize, usize)>;

#[derive(Default)]
struct Shared {
    /// Handed over and not yet taken by the host.
    waiting: AtomicUsize,
    bytes: AtomicU64,
    /// The run came to its end; without it, it was dropped.
    ended: AtomicBool,
    dropped: AtomicBool,
    counts: Mutex<Counts>,
    lost: Mutex<Vec<(String, usize, Lost)>>,
    /// The pages the host was asked about, and its answer.
    wanted: Mutex<HashMap<String, bool>>,
}

/// The run's end of it; dropping it ends the thread, at once unless the run has said `ended`.
pub(crate) struct Steps {
    to: SyncSender<Said>,
    shared: Arc<Shared>,
    /// Of each node: the port with the page it works on, and whether the size of its image is wanted.
    reads: Vec<(Option<String>, bool)>,
}

impl Drop for Steps {
    fn drop(&mut self) {
        let dropped = !self.shared.ended.load(Ordering::Relaxed);
        self.shared.dropped.store(dropped, Ordering::Relaxed);
    }
}

impl Steps {
    /// `None`, and the run goes on without, when no thread can be had; the host is told why.
    pub(crate) fn start(
        plan: &Plan,
        set: Arc<dyn TransformSet>,
        sink: Arc<dyn StepSink>,
    ) -> Option<Self> {
        Self::start_on(std::thread::Builder::new(), plan, set, sink)
    }

    fn start_on(
        thread: std::thread::Builder,
        plan: &Plan,
        set: Arc<dyn TransformSet>,
        sink: Arc<dyn StepSink>,
    ) -> Option<Self> {
        let (to, from) = sync_channel(WAITING);
        let shared = Arc::new(Shared::default());
        let mut reads = vec![];
        let nodes = plan.nodes.iter().map(|n| {
            let name = match &n.kind {
                NodeKind::Transform { name } => Some(name.clone()),
                NodeKind::Service { .. } => None,
            };
            let (out, base) = wires(plan, &*set, n);
            let layout = out.as_ref().and_then(|p| n.outputs.get(p)) == Some(&PortType::Layout);
            let wire = base.as_ref().map(|p| n.inputs[p].from.clone());
            reads.push((base, layout));
            Teller {
                id: n.id.clone(),
                name,
                out,
                base: wire,
            }
        });
        let nodes: Vec<Teller> = nodes.collect();
        let (s, host) = (shared.clone(), sink.clone());
        let run = move || tell(&nodes, &*set, &*host, &from, &s);
        if let Err(e) = thread.name("steps".into()).spawn(run) {
            let end = StepsEnd {
                lost: vec![],
                error: Some(format!("no thread for the steps: {e}")),
            };
            let _ = catch_unwind(AssertUnwindSafe(|| sink.end(end)));
            return None;
        }
        Some(Steps { to, shared, reads })
    }

    /// What to keep of a node's inputs until it is done.
    pub(crate) fn before(&self, node: usize, ins: &Ports) -> Before {
        let (base, size) = &self.reads[node];
        let page = base.as_ref().and_then(|p| {
            let whole = |v: &&Value| {
                use Value::*;
                matches!(v, Alto(_) | Doc(_) | Pool(_) | Tsdo(_))
            };
            Some((p.clone(), light(ins.get(p).filter(whole)?)?))
        });
        let image = ins.values().find_map(|v| match v {
            Value::Image(b) if *size => {
                let r = image::ImageReader::new(std::io::Cursor::new(&***b));
                r.with_guessed_format().ok()?.into_dimensions().ok()
            }
            _ => None,
        });
        Before {
            page: page.into_iter().collect(),
            image,
        }
    }

    pub(crate) fn say(
        &self,
        page_id: &str,
        node: usize,
        end: StepEnd,
        before: Before,
        outputs: &Ports,
    ) {
        if self.unwanted(page_id) {
            return;
        }
        let open = matches!(end, StepEnd::Open(_));
        if !open {
            lock(&self.shared.counts).remove(&(page_id.to_string(), node));
        }
        let outputs = outputs.iter();
        let outputs: Ports = outputs
            .filter_map(|(p, v)| Some((p.clone(), light(v)?)))
            .collect();
        let read = before.page.values().map(|v| match v {
            // its lines are the ones the step gave on, and are counted there
            Value::Pool(p) => 512 * p.order().len() as u64,
            v => weight(v),
        });
        let weight = read.chain(outputs.values().map(weight)).sum();
        let said = Said {
            page_id: page_id.to_string(),
            node,
            end,
            before,
            outputs,
            weight,
        };
        let shared = &self.shared;
        let held = shared.bytes.fetch_add(weight, Ordering::Relaxed);
        shared.waiting.fetch_add(1, Ordering::Relaxed);
        let room = held == 0 || held + weight <= WAITING_BYTES;
        if !room || self.to.try_send(said).is_err() {
            shared.waiting.fetch_sub(1, Ordering::Relaxed);
            shared.bytes.fetch_sub(weight, Ordering::Relaxed);
            // a page half way is followed by another
            if !open {
                lock(&shared.lost).push((page_id.to_string(), node, Lost::TooSlow));
            }
        }
    }

    /// The run is over: the host may take its time with what still waits.
    pub(crate) fn ended(&self) {
        self.shared.ended.store(true, Ordering::Relaxed);
    }

    pub(crate) fn count(&self, page_id: &str, node: usize, done: usize, total: usize) {
        if !self.unwanted(page_id) {
            lock(&self.shared.counts).insert((page_id.to_string(), node), (done, total));
        }
    }

    fn unwanted(&self, page_id: &str) -> bool {
        lock(&self.shared.wanted).get(page_id) == Some(&false)
    }

    /// Whether a page half way is worth handing over: some time after the last one, and only to a host that keeps up.
    pub(crate) fn wants_part(&self, last: Instant) -> bool {
        last.elapsed() >= PARTIAL_EVERY && self.shared.waiting.load(Ordering::Relaxed) == 0
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the thread knows of a node.
struct Teller {
    id: String,
    name: Option<String>,
    out: Option<String>,
    base: Option<String>,
}

fn tell(
    nodes: &[Teller],
    set: &dyn TransformSet,
    sink: &dyn StepSink,
    from: &Receiver<Said>,
    shared: &Shared,
) {
    // what is read and written here is not the run's
    tree::uncounted();
    // a host that panics is not asked again for that step; the thread stays for the next
    let safe = |f: &mut dyn FnMut()| catch_unwind(AssertUnwindSafe(f)).is_ok();
    let wants = |page: &str| {
        if let Some(w) = lock(&shared.wanted).get(page) {
            return *w;
        }
        let mut w = true;
        safe(&mut || w = sink.wants(page));
        lock(&shared.wanted).insert(page.to_string(), w);
        w
    };
    let mut told = Counts::new();
    let mut last = Instant::now();
    loop {
        let next = from.recv_timeout(TICK);
        if last.elapsed() >= TICK {
            last = Instant::now();
            let now = lock(&shared.counts).clone();
            for ((page, node), (done, total)) in
                now.iter().filter(|(k, v)| told.get(*k) != Some(*v))
            {
                if !wants(page) {
                    continue;
                }
                safe(&mut || sink.progress(page, &nodes[*node].id, *done, *total));
            }
            told = now;
        }
        match next {
            Ok(s) => {
                let (page, node, weight) = (s.page_id.clone(), s.node, s.weight);
                let half_way = matches!(s.end, StepEnd::Open(_));
                let mut why = Lost::Cancelled;
                let told = !wants(&page)
                    || !shared.dropped.load(Ordering::Relaxed) && {
                        why = Lost::Panicked;
                        let mut report = Some(report(&nodes[node], set, s));
                        safe(&mut || {
                            if let Some(r) = report.take() {
                                sink.step(r);
                            }
                        })
                    };
                if !told && !half_way {
                    lock(&shared.lost).push((page, node, why));
                }
                shared.waiting.fetch_sub(1, Ordering::Relaxed);
                shared.bytes.fetch_sub(weight, Ordering::Relaxed);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let lost = std::mem::take(&mut *lock(&shared.lost));
    let lost: Vec<_> = lost
        .into_iter()
        .filter(|(p, ..)| wants(p))
        .map(|(p, n, why)| (p, nodes[n].id.clone(), why))
        .collect();
    let mut end = Some(StepsEnd { lost, error: None });
    safe(&mut || {
        if let Some(e) = end.take() {
            sink.end(e);
        }
    });
}

fn report(t: &Teller, set: &dyn TransformSet, s: Said) -> StepReport {
    let value = t.out.as_ref().and_then(|p| s.outputs.get(p));
    // what a skipped step passed on is not its own
    let value = value.filter(|_| s.end != StepEnd::Skipped);
    let shown = value.and(t.out.clone());
    let began = Instant::now();
    let state = value.map(|value| {
        let of = StateOf {
            page_id: &s.page_id,
            transform: t.name.as_deref(),
            value,
            inputs: &s.before.page,
            image: s.before.image,
        };
        catch_unwind(AssertUnwindSafe(|| set.page_state(&of)))
            .unwrap_or_else(|_| Err("making the page panicked".into()))
    });
    StepReport {
        page_id: s.page_id,
        node: t.id.clone(),
        end: s.end,
        base: t.base.clone(),
        inputs: s.before.page,
        outputs: s.outputs,
        shown,
        state,
        took: began.elapsed(),
    }
}

/// The note of a line that a step gave a new id, with the ids it came from; `PageState::came_from` of a pool can be read from it.
pub const CAME_FROM: &str = "came_from";

/// The ids in a line's `CAME_FROM` note.
pub fn came_from(n: &UnitNotes) -> Option<Vec<String>> {
    let ids = n.notes.get(CAME_FROM)?.as_array()?;
    Some(
        ids.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transform::NoTransforms;

    struct Ear(Mutex<Vec<StepsEnd>>);
    impl StepSink for Ear {
        fn step(&self, _: StepReport) {}
        fn end(&self, end: StepsEnd) {
            lock(&self.0).push(end);
        }
    }

    #[test]
    fn a_thread_that_cannot_start_is_said() {
        let r =
            "name: t\nversion: 1\nmeter: page\ninputs: [{name: page, type: image}]\nnodes: []\n";
        let r = archaic_recipes_core::Recipe::from_yaml(r).unwrap();
        let plan = archaic_recipes_core::check(&r, &crate::catalogue(&NoTransforms)).unwrap();
        let ear = Arc::new(Ear(Mutex::default()));
        // no machine has so much
        let thread = std::thread::Builder::new().stack_size(1 << 60);
        let none = Steps::start_on(thread, &plan, Arc::new(NoTransforms), ear.clone());
        assert!(none.is_none());
        let told = lock(&ear.0);
        assert!(told.len() == 1 && told[0].error.as_ref().unwrap().contains("no thread"));
    }

    #[test]
    fn nothing_heavy_waits_that_no_page_is_made_of() {
        let blob = "x".repeat(1000);
        let pero = serde_json::json!({"version": 2, "lines": ["a"], BLOB_KEY: blob});
        let Some(Value::PeroResult(p)) = light(&Value::PeroResult(Arc::new(pero))) else {
            panic!("it is still there")
        };
        assert_eq!(*p, serde_json::json!({"version": 2, "lines": ["a"]}));
        assert!(light(&Value::Image(Arc::new(vec![0].into()))).is_none());
        let text = Value::Text(Arc::new("abc".into()));
        assert_eq!(weight(&text), 3);
    }
}
