//! The page as it was after each step, for a host that shows it. Off unless `RunOptions::steps` is given; then it changes no result:
//! the run only hands over what flows on its wires, which is shared and never copied, and all the rest happens on a thread of its own.
use crate::pool::UnitNotes;
use crate::transform::{Ports, TransformSet};
use crate::value::{AnyTsdo, Value};
use archaic_recipes_core::{CheckError, Node, NodeKind, Plan, PortType};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Steps that may wait for the host. A run that is faster than its host loses the steps over this, never time.
const WAITING: usize = 256;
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
    /// What the step read.
    pub inputs: &'a Ports,
}

/// How a step stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepEnd {
    /// It works through its units, and these are not done: their text in the page is the one they had before.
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
    /// The wire (`node.port`) with the page this step worked on: what it changed is the difference to that one, which need not be the step before.
    pub base: Option<String>,
    pub inputs: Ports,
    /// Everything the step gave; what is no page is shown from here.
    pub outputs: Ports,
    /// The page after the step; `None` when it gave none, an error when it could not be made.
    pub state: Option<Result<PageState, String>>,
    /// The time it took to make `state`, on this thread and not in the run.
    pub took: Duration,
}

/// Hears of the steps, always on one thread that is not the run's: it may be slow, fail or panic, and the run neither waits nor fails.
pub trait StepSink: Send + Sync {
    fn step(&self, report: StepReport);
    /// The units of a step that are done, of how many; the latest figures, twice a second at most.
    fn progress(&self, _page_id: &str, _node: &str, _done: usize, _total: usize) {}
    /// The run has ended and nothing more comes. `lost`: the steps (page, node) the host was too slow for.
    fn end(&self, _lost: &[(String, String)]) {}
}

/// The outputs of a plan that nothing says how to show: a recipe has none, or it can't run with `RunOptions::steps`.
pub fn check(plan: &Plan, set: &dyn TransformSet) -> Vec<CheckError> {
    let outs = plan.nodes.iter().flat_map(|n| {
        let of = move |(p, t): (&String, &PortType)| (n.id.clone(), p.clone(), *t);
        n.outputs.iter().map(of)
    });
    outs.filter(|(.., t)| set.shown(*t).is_none())
        .map(|(node, port, ty)| CheckError::NoState { node, port, ty })
        .collect()
}

/// The output of a node that is a page, and the wire it worked on.
fn wires(plan: &Plan, set: &dyn TransformSet, n: &Node) -> (Option<String>, Option<String>) {
    let page = |t: PortType| set.shown(t) == Some(Shown::Page);
    let out = n.outputs.iter().find(|(_, t)| page(**t));
    let out = out.map(|(p, _)| p.clone());
    let same = out.as_ref().and_then(|p| n.inputs.get(p));
    let of_type = |wire: &str| {
        let (node, port) = wire.split_once('.')?;
        let from = plan.nodes.iter().find(|m| m.id == node)?;
        from.outputs.get(port).copied()
    };
    // a whole page before a part of one
    let rank = |t: PortType| match t {
        PortType::PeroResult => 1,
        PortType::Layout => 2,
        _ => 0,
    };
    let typed = n.inputs.values().filter_map(|w| {
        let t = of_type(&w.from).filter(|t| page(*t))?;
        Some((rank(t), w))
    });
    let base = same.or_else(|| typed.min_by_key(|(r, _)| *r).map(|(_, w)| w));
    (out, base.map(|w| w.from.clone()))
}

struct Said {
    page_id: String,
    node: usize,
    end: StepEnd,
    inputs: Ports,
    outputs: Ports,
}

type Counts = BTreeMap<(String, usize), (usize, usize)>;

#[derive(Default)]
struct Shared {
    /// Handed over and not yet taken by the host.
    waiting: AtomicUsize,
    counts: Mutex<Counts>,
    lost: Mutex<Vec<(String, usize)>>,
}

/// The run's end of it; dropping it ends the thread once the host has what waits.
pub(crate) struct Steps {
    to: SyncSender<Said>,
    shared: Arc<Shared>,
}

impl Steps {
    /// `None`, and the run goes on without, when no thread can be had.
    pub(crate) fn start(
        plan: &Plan,
        set: Arc<dyn TransformSet>,
        sink: Arc<dyn StepSink>,
    ) -> Option<Self> {
        let (to, from) = sync_channel(WAITING);
        let shared = Arc::new(Shared::default());
        let nodes = plan.nodes.iter().map(|n| {
            let name = match &n.kind {
                NodeKind::Transform { name } => Some(name.clone()),
                NodeKind::Service { .. } => None,
            };
            let (out, base) = wires(plan, &*set, n);
            Teller {
                id: n.id.clone(),
                name,
                out,
                base,
            }
        });
        let nodes: Vec<Teller> = nodes.collect();
        let (s, b) = (shared.clone(), std::thread::Builder::new());
        let run = move || tell(&nodes, &*set, &*sink, &from, &s);
        b.name("steps".into()).spawn(run).ok()?;
        Some(Steps { to, shared })
    }

    pub(crate) fn say(
        &self,
        page_id: &str,
        node: usize,
        end: StepEnd,
        inputs: Ports,
        outputs: Ports,
    ) {
        let open = matches!(end, StepEnd::Open(_));
        if !open {
            lock(&self.shared.counts).remove(&(page_id.to_string(), node));
        }
        let said = Said {
            page_id: page_id.to_string(),
            node,
            end,
            inputs,
            outputs,
        };
        self.shared.waiting.fetch_add(1, Ordering::Relaxed);
        if self.to.try_send(said).is_err() {
            self.shared.waiting.fetch_sub(1, Ordering::Relaxed);
            // a page half way is followed by another
            if !open {
                lock(&self.shared.lost).push((page_id.to_string(), node));
            }
        }
    }

    pub(crate) fn count(&self, page_id: &str, node: usize, done: usize, total: usize) {
        lock(&self.shared.counts).insert((page_id.to_string(), node), (done, total));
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
    // a host that panics is not asked again for that step; the thread stays for the next
    let safe = |f: &mut dyn FnMut()| drop(catch_unwind(AssertUnwindSafe(f)));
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
                safe(&mut || sink.progress(page, &nodes[*node].id, *done, *total));
            }
            told = now;
        }
        match next {
            Ok(s) => {
                let mut report = Some(report(&nodes[s.node], set, s));
                safe(&mut || {
                    if let Some(r) = report.take() {
                        sink.step(r);
                    }
                });
                shared.waiting.fetch_sub(1, Ordering::Relaxed);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let lost = std::mem::take(&mut *lock(&shared.lost));
    let lost: Vec<_> = lost
        .into_iter()
        .map(|(p, n)| (p, nodes[n].id.clone()))
        .collect();
    safe(&mut || sink.end(&lost));
}

fn report(t: &Teller, set: &dyn TransformSet, s: Said) -> StepReport {
    let value = t.out.as_ref().and_then(|p| s.outputs.get(p));
    // what a skipped step passed on is not its own
    let value = value.filter(|_| s.end != StepEnd::Skipped);
    let began = Instant::now();
    let state = value.map(|value| {
        let of = StateOf {
            page_id: &s.page_id,
            transform: t.name.as_deref(),
            value,
            inputs: &s.inputs,
        };
        catch_unwind(AssertUnwindSafe(|| set.page_state(&of)))
            .unwrap_or_else(|_| Err("making the page panicked".into()))
    });
    StepReport {
        page_id: s.page_id,
        node: t.id.clone(),
        end: s.end,
        base: t.base.clone(),
        inputs: s.inputs,
        outputs: s.outputs,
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
