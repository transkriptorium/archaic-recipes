//! `RunOptions::steps`: the page after each step, on a thread of its own, and nothing of it reaches the run.
use archaic_recipes_core::chat::ChatClient;
use archaic_recipes_core::{CheckError, Plan, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::pool::{AnyPool, LineId, Pool, PoolParts, UnitNotes};
use archaic_recipes_run::transform::{Applied, Deps, Ports, Unit, UnitOut};
use archaic_recipes_run::{
    AnyTsdo, OutputWriter, PageInput, PageState, RunOptions, RunSummary, ServiceMap, Shown,
    StateOf, StepEnd, StepReport, StepSink, TransformSet, UsageEvent, UsageSink, Value, catalogue,
    run_with, steps,
};
use futures::future::BoxFuture;
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type P = Pool<String, ()>;

/// The host's page here: its lines as text.
struct Lines(Vec<String>);
impl AnyTsdo for Lines {
    fn to_json(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&self.0).map_err(|e| e.to_string())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn texts(p: &dyn AnyPool) -> Vec<String> {
    let t = p.as_any().downcast_ref::<P>().unwrap();
    p.order().iter().map(|l| (*t.lines()[l]).clone()).collect()
}

/// `each` appends `+` to a line after `params.ms`; `count` gives the number of lines as JSON; `maybe` leaves out its only output; `after` passes its
/// page on; `break` fails.
#[derive(Default)]
struct Set {
    /// Types this set does not know how to show.
    blind: bool,
    panics: bool,
}

impl TransformSet for Set {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let sig = |i: &[(&str, PortType)], o: &[(&str, PortType)]| {
            let m = |p: &[(&str, PortType)]| p.iter().map(|(n, t)| (n.to_string(), *t)).collect();
            ServiceSig {
                inputs: m(i),
                outputs: m(o),
            }
        };
        let page = ("page", PortType::Pool);
        [
            ("each", sig(&[page], &[page])),
            ("count", sig(&[page], &[("n", PortType::Json)])),
            ("maybe", sig(&[page], &[("extra", PortType::Json)])),
            ("after", sig(&[page, ("extra", PortType::Json)], &[page])),
            ("break", sig(&[page], &[page])),
        ]
        .map(|(n, s)| (n.to_string(), s))
        .into()
    }
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        _: &Json,
        _: &Deps,
        _: Option<&dyn ChatClient>,
    ) -> Result<Applied, String> {
        let Some(Value::Pool(p)) = ins.get("page") else {
            return Err("no page".into());
        };
        let n = Value::Json(Arc::new(p.order().len().into()));
        let out = match name {
            "count" => Ports::from([("n".into(), n)]),
            "maybe" => Ports::new(),
            "after" => Ports::from([("page".into(), ins["page"].clone())]),
            _ => return Err("it breaks".into()),
        };
        Ok((out, None, None))
    }
    fn apply_unit(
        &self,
        _: &str,
        unit: Unit<'_>,
        _: &Ports,
        params: &Json,
        _: &Deps,
        _: Option<&dyn ChatClient>,
    ) -> Result<(UnitOut, Option<(u64, u64)>), String> {
        let Unit::Line { pool, id } = unit else {
            return Err("lines only".into());
        };
        std::thread::sleep(Duration::from_millis(params["ms"].as_u64().unwrap_or(0)));
        let p = pool.as_any().downcast_ref::<P>().unwrap();
        let line = Arc::new(format!("{}+", p.lines()[id]));
        Ok((UnitOut::Line(line, UnitNotes::default()), None))
    }
    fn shown(&self, t: PortType) -> Option<Shown> {
        match t {
            PortType::Pool if !self.blind => Some(Shown::Page),
            t => Shown::of(t),
        }
    }
    fn page_state(&self, of: &StateOf<'_>) -> Result<PageState, String> {
        assert!(!self.panics, "no page today");
        let Value::Pool(p) = of.value else {
            return Err("not a pool".into());
        };
        Ok(PageState {
            page: Arc::new(Lines(texts(&**p))),
            came_from: BTreeMap::new(),
        })
    }
}

fn pool(n: usize) -> Arc<dyn AnyPool> {
    let ids: Vec<LineId> = (0..n)
        .map(|i| LineId::try_new(format!("l{i:03}")).unwrap())
        .collect();
    let parts = PoolParts {
        shell: (),
        lines: ids.iter().map(|l| (l.clone(), l.to_string())).collect(),
        order: ids,
        regions: HashMap::new(),
        members: HashMap::new(),
        cells: HashMap::new(),
        score: HashMap::new(),
    };
    Arc::new(Pool::try_new(parts).unwrap())
}

fn plan(set: &Set, nodes: &str) -> Plan {
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: page, type: pool}}]\nnodes:\n{nodes}"
    ));
    check(&r.unwrap(), &catalogue(set)).unwrap()
}

const EACH: &str = "- {id: each, name: each, each: line, concurrency: 1, inputs: {page: input.page}, outputs: {page: pool}, params: {ms: 0}}\n";
const REST: &str = "- {id: count, name: count, inputs: {page: each.page}, outputs: {n: json}}\n\
     - {id: maybe, name: maybe, optional: [extra], inputs: {page: each.page}, outputs: {extra: json}}\n\
     - {id: after, name: after, inputs: {page: each.page, extra: maybe.extra}, outputs: {page: pool}}\n";

struct Null;
impl UsageSink for Null {
    fn record(&self, _: UsageEvent) {}
}
#[derive(Default)]
struct Keep(Mutex<Vec<(String, Vec<String>)>>);
impl OutputWriter for Keep {
    fn write<'a>(
        &'a self,
        id: &'a str,
        out: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        let pools = out.values().filter_map(|v| match v {
            Value::Pool(p) => Some(texts(&**p)),
            _ => None,
        });
        self.0
            .lock()
            .unwrap()
            .push((id.into(), pools.flatten().collect()));
        Box::pin(async { Ok(()) })
    }
}

enum Heard {
    Step(StepReport),
    Progress(String, usize, usize),
    End(Lost),
}
/// Tells the test everything, after `wait` for each step.
struct Ear(Mutex<Sender<Heard>>, Duration);
impl StepSink for Ear {
    fn step(&self, r: StepReport) {
        std::thread::sleep(self.1);
        let _ = self.0.lock().unwrap().send(Heard::Step(r));
    }
    fn progress(&self, _: &str, node: &str, done: usize, total: usize) {
        let _ = self
            .0
            .lock()
            .unwrap()
            .send(Heard::Progress(node.into(), done, total));
    }
    fn end(&self, lost: &[(String, String)]) {
        let _ = self.0.lock().unwrap().send(Heard::End(lost.to_vec()));
    }
}
fn ear(wait: Duration) -> (Arc<Ear>, Receiver<Heard>) {
    let (to, from) = channel();
    (Arc::new(Ear(Mutex::new(to), wait)), from)
}
type Count = (String, usize, usize);
type Lost = Vec<(String, String)>;
/// Everything up to the end.
fn all(from: &Receiver<Heard>) -> (Vec<StepReport>, Vec<Count>, Lost) {
    let (mut steps, mut counts) = (vec![], vec![]);
    loop {
        match from
            .recv_timeout(Duration::from_secs(30))
            .expect("the end comes")
        {
            Heard::Step(r) => steps.push(r),
            Heard::Progress(n, d, t) => counts.push((n, d, t)),
            Heard::End(lost) => return (steps, counts, lost),
        }
    }
}

async fn run(
    set: Set,
    plan: &Plan,
    pages: usize,
    lines: usize,
    steps: Option<Arc<dyn StepSink>>,
) -> (RunSummary, Vec<(String, Vec<String>)>) {
    let keep = Keep::default();
    let input = move |i| PageInput {
        id: format!("p{i}"),
        inputs: [("page".to_string(), Value::Pool(pool(lines)))].into(),
    };
    let options = RunOptions {
        steps,
        ..Default::default()
    };
    let s = run_with(
        Arc::new(set),
        plan,
        futures::stream::iter((0..pages).map(input)),
        &ServiceMap::default(),
        Arc::new(Null),
        &keep,
        options,
    )
    .await;
    (s, keep.0.into_inner().unwrap())
}

fn lines(r: &StepReport) -> Vec<String> {
    let s = r
        .state
        .as_ref()
        .unwrap()
        .as_ref()
        .unwrap_or_else(|e| panic!("{e}"));
    serde_json::from_slice(&s.page.to_json().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_step_is_told_with_the_page_after_it_and_what_it_worked_on() {
    let p = plan(&Set::default(), &format!("{EACH}{REST}"));
    let (to, from) = ear(Duration::ZERO);
    let (s, _) = run(Set::default(), &p, 1, 2, Some(to)).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let (steps, _, lost) = all(&from);
    assert!(lost.is_empty());
    let of = |n: &str| steps.iter().find(|r| r.node == n).unwrap();
    assert_eq!(steps.len(), 4);
    let each = of("each");
    assert_eq!(
        (&each.end, each.base.as_deref()),
        (&StepEnd::Done, Some("input.page"))
    );
    assert_eq!(lines(each), ["l000+", "l001+"]);
    // no page of its own: its value, beside the page it read
    let count = of("count");
    assert!(count.state.is_none() && matches!(&count.outputs["n"], Value::Json(n) if **n == 2));
    assert_eq!(count.base.as_deref(), Some("each.page"));
    assert_eq!(
        (&of("maybe").end, of("maybe").outputs.len()),
        (&StepEnd::Done, 0)
    );
    // it had nothing to read on one input: it passed its page on, which is not its work
    let after = of("after");
    assert_eq!(after.end, StepEnd::Skipped);
    assert!(after.state.is_none() && after.outputs.contains_key("page"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_half_way_shows_what_is_done_and_names_the_rest() {
    let slow = EACH.replace("ms: 0", "ms: 100");
    let p = plan(&Set::default(), &slow);
    let (to, from) = ear(Duration::ZERO);
    run(Set::default(), &p, 1, 28, Some(to)).await;
    let (steps, counts, _) = all(&from);
    let StepEnd::Open(open) = &steps[0].end else {
        panic!("{:?}", steps[0].end)
    };
    let now = lines(&steps[0]);
    let done = now.iter().filter(|l| l.ends_with('+')).count();
    assert!((1..28).contains(&done) && now.len() == 28, "{now:?}");
    let rest: Vec<_> = now.into_iter().filter(|l| !l.ends_with('+')).collect();
    assert_eq!(open, &rest);
    assert_eq!(steps.last().unwrap().end, StepEnd::Done);
    let mine: Vec<_> = counts
        .iter()
        .map(|(n, d, t)| (n.as_str(), *d, *t))
        .collect();
    assert!(
        mine.len() > 2
            && mine
                .iter()
                .all(|(n, d, t)| *n == "each" && d <= t && *t == 28)
    );
    assert!(mine.is_sorted_by_key(|c| c.1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_step_is_told_and_its_page_fails_as_without() {
    let p = plan(
        &Set::default(),
        "- {id: b, name: break, inputs: {page: input.page}, outputs: {page: pool}}\n",
    );
    let (to, from) = ear(Duration::ZERO);
    let (s, _) = run(Set::default(), &p, 1, 2, Some(to)).await;
    assert_eq!(
        s.pages_failed,
        run(Set::default(), &p, 1, 2, None).await.0.pages_failed
    );
    let (steps, ..) = all(&from);
    assert!(
        matches!(&steps[0].end, StepEnd::Failed(e) if e.contains("it breaks"))
            && steps[0].state.is_none()
    );
}

/// Fails in every way a host can.
struct Broken;
impl StepSink for Broken {
    fn step(&self, _: StepReport) {
        panic!("the host is broken")
    }
    fn progress(&self, _: &str, _: &str, _: usize, _: usize) {
        panic!("and here")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_result_depends_on_the_host_and_the_run_never_waits_for_it() {
    let p = plan(&Set::default(), &format!("{EACH}{REST}"));
    let (_, want) = run(Set::default(), &p, 100, 3, None).await;
    assert_eq!(want.len(), 100);
    let (s, got) = run(Set::default(), &p, 100, 3, Some(Arc::new(Broken))).await;
    assert_eq!((s.pages_ok, &got), (100, &want));
    let blind = Set {
        panics: true,
        ..Default::default()
    };
    let (to, from) = ear(Duration::ZERO);
    assert_eq!(run(blind, &p, 100, 3, Some(to)).await.1, want);
    assert!(
        all(&from)
            .0
            .iter()
            .any(|r| matches!(&r.state, Some(Err(e)) if e.contains("panicked")))
    );
    // 400 steps at 20 ms each: the run is over long before the host, which is told what it missed
    let (to, from) = ear(Duration::from_millis(20));
    let began = Instant::now();
    assert_eq!(run(Set::default(), &p, 100, 3, Some(to)).await.1, want);
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "{:?}",
        began.elapsed()
    );
    let (steps, _, lost) = all(&from);
    assert!(
        !lost.is_empty() && steps.len() + lost.len() == 400,
        "{} {}",
        steps.len(),
        lost.len()
    );
}

#[test]
fn a_type_nobody_shows_is_named() {
    let set = Set::default();
    let p = plan(&set, EACH);
    assert!(steps::check(&p, &set).is_empty());
    let blind = Set {
        blind: true,
        ..Default::default()
    };
    let want = CheckError::NoState {
        node: "each".into(),
        port: "page".into(),
        ty: PortType::Pool,
    };
    assert_eq!(steps::check(&p, &blind), [want]);
}
