//! `RunOptions::steps`: the page after each step, on a thread of its own, and nothing of it reaches the run.
use archaic_recipes_core::chat::ChatClient;
use archaic_recipes_core::{CheckError, Plan, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::pool::{
    AnyPool, LineId, Pool, PoolParts, RegionId, RegionInfo, UnitNotes,
};
use archaic_recipes_run::transform::{Applied, Deps, Ports, Unit, UnitOut};
use archaic_recipes_run::{
    AnyTsdo, Lost, OutputWriter, PageInput, PageState, RunOptions, RunSummary, ServiceMap, Shown,
    StateOf, StepEnd, StepReport, StepSink, StepsEnd, TransformSet, UsageEvent, UsageSink, Value,
    catalogue, run_with, steps,
};
use futures::future::BoxFuture;
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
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

/// `each` appends `params.mark` (else `+`) to a line, or nothing to a region, after `params.ms`; `two` gives a page and PERO's result; `count` gives the number of lines as JSON; `maybe` leaves out its only output; `after` passes its
/// page on; `break` fails.
#[derive(Default)]
struct Set {
    /// Types this set does not know how to show.
    blind: bool,
    panics: bool,
    /// How many pages it made for the host.
    made: Arc<AtomicUsize>,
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
            (
                "two",
                sig(&[page], &[("a_part", PortType::PeroResult), page]),
            ),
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
        std::thread::sleep(Duration::from_millis(params["ms"].as_u64().unwrap_or(0)));
        let Unit::Line { pool, id } = unit else {
            return Ok((UnitOut::Region(UnitNotes::default()), None));
        };
        let p = pool.as_any().downcast_ref::<P>().unwrap();
        let line = Arc::new(format!(
            "{}{}",
            p.lines()[id],
            params["mark"].as_str().unwrap_or("+")
        ));
        Ok((UnitOut::Line(line, UnitNotes::default()), None))
    }
    fn shown(&self, t: PortType) -> Option<Shown> {
        match t {
            PortType::Pool | PortType::PeroResult if !self.blind => Some(Shown::Page),
            t => Shown::of(t),
        }
    }
    fn page_state(&self, of: &StateOf<'_>) -> Result<PageState, String> {
        assert!(!self.panics, "no page today");
        self.made.fetch_add(1, SeqCst);
        let Value::Pool(p) = of.value else {
            return Err("not a pool".into());
        };
        Ok(PageState {
            page: Arc::new(Lines(texts(&**p))),
            came_from: BTreeMap::new(),
        })
    }
}

fn region(i: usize) -> (RegionId, RegionInfo) {
    let info = RegionInfo {
        kind: "text".into(),
        class: None,
        bbox: [0; 4],
    };
    (RegionId::try_new(format!("r{i:03}")).unwrap(), info)
}

fn pool(n: usize) -> Arc<dyn AnyPool> {
    let ids: Vec<LineId> = (0..n)
        .map(|i| LineId::try_new(format!("l{i:03}")).unwrap())
        .collect();
    let parts = PoolParts {
        shell: (),
        lines: ids.iter().map(|l| (l.clone(), l.to_string())).collect(),
        order: ids,
        regions: (0..n).map(region).collect(),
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
    End(Missed),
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
    fn end(&self, end: StepsEnd) {
        let _ = self.0.lock().unwrap().send(Heard::End(end.lost));
    }
}
fn ear(wait: Duration) -> (Arc<Ear>, Receiver<Heard>) {
    let (to, from) = channel();
    (Arc::new(Ear(Mutex::new(to), wait)), from)
}
type Count = (String, usize, usize);
type Missed = Vec<(String, String, Lost)>;
/// Everything up to the end.
fn all(from: &Receiver<Heard>) -> (Vec<StepReport>, Vec<Count>, Missed) {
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
    assert!(lost.iter().all(|(.., why)| *why == Lost::TooSlow));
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

/// A step that reads another line by line is told against that one, half way and at its end.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_streams_from_another_is_told_against_what_it_gave() {
    let first = EACH.replace("ms: 0", "ms: 90");
    let second = "- {id: next, name: each, each: line, window: 1, concurrency: 1, inputs: {page: each.page}, outputs: {page: pool}, params: {ms: 60, mark: '-'}}\n";
    let p = plan(&Set::default(), &format!("{first}{second}"));
    let (to, from) = ear(Duration::ZERO);
    run(Set::default(), &p, 1, 60, Some(to)).await;
    let (steps, ..) = all(&from);
    let read = |r: &StepReport| match &r.inputs["page"] {
        Value::Pool(p) => texts(&**p),
        _ => panic!("no page"),
    };
    // the page of the step before, as the host heard it last
    let mut last = vec![];
    let (mut half, mut whole) = (0, 0);
    for r in &steps {
        let now = lines(r);
        if r.node == "each" {
            last = now;
            continue;
        }
        assert_eq!(r.base.as_deref(), Some("each.page"));
        assert_eq!(read(r), last, "{:?}", r.end);
        let mine = |(a, b): (&String, &String)| a == b || *a == format!("{b}-");
        assert!(now.iter().zip(&last).all(mine), "{now:?} {last:?}");
        match &r.end {
            StepEnd::Open(_) => half += usize::from(now.iter().any(|l| l.ends_with("+-"))),
            _ => whole += usize::from(now.iter().all(|l| l.ends_with("+-"))),
        }
    }
    assert!(half > 0 && whole == 1, "{half} {whole}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_over_regions_names_those_that_are_open() {
    let slow = EACH.replace("each: line", "each: region");
    let p = plan(&Set::default(), &slow.replace("ms: 0", "ms: 100"));
    let (to, from) = ear(Duration::ZERO);
    run(Set::default(), &p, 1, 28, Some(to)).await;
    let (steps, ..) = all(&from);
    let StepEnd::Open(open) = &steps[0].end else {
        panic!("{:?}", steps[0].end)
    };
    assert!((1..28).contains(&open.len()) && open.iter().all(|r| r.starts_with('r')));
    assert_eq!(open.last().unwrap(), "r027");
}

/// The run is dropped while the host is slow: it ends, and what still waits is dropped at once and named.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_run_drops_what_waits() {
    let slow = "- {id: slow, name: each, each: line, inputs: {page: after.page}, outputs: {page: pool}, params: {ms: 3000}}\n";
    let p = plan(&Set::default(), &format!("{EACH}{REST}{slow}"));
    let (to, from) = ear(Duration::from_millis(300));
    let run = run(Set::default(), &p, 10, 3, Some(to));
    let cut = tokio::time::timeout(Duration::from_millis(900), run).await;
    assert!(cut.is_err());
    let began = Instant::now();
    let (steps, _, lost) = all(&from);
    assert!(began.elapsed() < Duration::from_secs(2));
    assert!(steps.len() < 6 && steps.len() + lost.len() == 40);
    assert!(lost.iter().all(|(.., why)| *why == Lost::Cancelled));
}

/// Fails on one step, and hears which one it missed.
struct Once(Mutex<Sender<Missed>>);
impl StepSink for Once {
    fn step(&self, r: StepReport) {
        assert!(r.node != "count", "not this one");
    }
    fn end(&self, end: StepsEnd) {
        let _ = self.0.lock().unwrap().send(end.lost);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_the_host_panicked_on_is_named() {
    let p = plan(&Set::default(), &format!("{EACH}{REST}"));
    let (to, from) = channel();
    run(
        Set::default(),
        &p,
        1,
        2,
        Some(Arc::new(Once(Mutex::new(to)))),
    )
    .await;
    let lost = from.recv_timeout(Duration::from_secs(9)).unwrap();
    assert_eq!(lost, [("p0".into(), "count".into(), Lost::Panicked)]);
}

/// Takes nothing before the run is over.
struct Shut(Arc<Ear>, Arc<AtomicBool>);
impl StepSink for Shut {
    fn step(&self, r: StepReport) {
        while !self.1.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.0.step(r);
    }
    fn end(&self, end: StepsEnd) {
        self.0.end(end);
    }
}

/// Not only how many wait is bounded, also how much they hold: here about 20 MiB each.
#[tokio::test(flavor = "multi_thread")]
async fn large_pages_do_not_pile_up() {
    let p = plan(&Set::default(), EACH);
    let ((to, from), over) = (ear(Duration::ZERO), Arc::new(AtomicBool::new(false)));
    let host = Arc::new(Shut(to, over.clone()));
    let (s, _) = run(Set::default(), &p, 24, 5000, Some(host)).await;
    over.store(true, SeqCst);
    assert_eq!(s.pages_ok, 24);
    let (steps, _, lost) = all(&from);
    let done = steps.iter().filter(|s| s.end == StepEnd::Done).count();
    assert!((8..16).contains(&done), "{done}");
    assert_eq!(done + lost.len(), 24);
}

/// Wants the first page it is asked about, and no other.
struct Few(Arc<Ear>, Mutex<Vec<String>>);
impl StepSink for Few {
    fn wants(&self, page: &str) -> bool {
        let mut asked = self.1.lock().unwrap();
        asked.push(page.into());
        asked.len() == 1
    }
    fn step(&self, r: StepReport) {
        self.0.step(r);
    }
    fn progress(&self, page: &str, node: &str, done: usize, total: usize) {
        assert_eq!(self.1.lock().unwrap()[0], page);
        self.0.progress(page, node, done, total);
    }
    fn end(&self, end: StepsEnd) {
        self.0.end(end);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn of_a_page_the_host_does_not_want_it_hears_nothing() {
    let set = Set::default();
    let made = set.made.clone();
    let p = plan(&set, &format!("{EACH}{REST}"));
    let (to, from) = ear(Duration::ZERO);
    let few = Arc::new(Few(to, Mutex::default()));
    let (s, _) = run(set, &p, 9, 3, Some(few.clone())).await;
    assert_eq!(s.pages_ok, 9);
    let (steps, _, lost) = all(&from);
    let mut asked = few.1.lock().unwrap().clone();
    assert!(steps.len() == 4 && steps.iter().all(|r| r.page_id == asked[0]));
    assert!(lost.is_empty());
    // one page was made, for its one step that gives one
    assert_eq!(made.load(SeqCst), 1);
    asked.sort();
    asked.dedup();
    assert_eq!(asked.len(), 9);
}

#[test]
fn of_two_pages_the_whole_one_is_shown_and_it_is_said() {
    let set = Set::default();
    let two = "- {id: two, name: two, inputs: {page: input.page}, outputs: {a_part: pero_result, page: pool}}\n";
    let p = plan(&set, two);
    let want = ("two".into(), "page".into(), vec!["a_part".into()]);
    assert_eq!(steps::one_of_many(&p, &set), [want]);
    assert!(steps::one_of_many(&plan(&set, EACH), &set).is_empty());
}
