//! `run --steps <dir>`: the page after each step as a file, `<dir>/<page>/<step number>-<step>.tsdo.json`, and a line for each step in
//! `<dir>/<page>/steps.jsonl`. What can't be written is named at the end; it fails no page.
use archaic_recipes_core::Plan;
use archaic_recipes_run::{
    Lost, StepEnd, StepReport, StepSink, StepsEnd, UsageEvent, UsageSink, safe_name,
};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long the end of a run waits while no file gets done.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);
/// So many of the missing steps are named.
const NAMED: usize = 20;

pub(crate) struct StepDir {
    dir: PathBuf,
    /// The steps in the recipe's order, for the files' numbers.
    order: Vec<String>,
    delay: Duration,
    state: Mutex<State>,
    /// Told of every step that is done with, and closed when the run's steps are.
    tell: Mutex<Option<Sender<()>>>,
}

#[derive(Default)]
struct State {
    /// The steps the run made, by page and step, and what is wrong with them: at first that nothing is there yet.
    steps: BTreeMap<(String, String), Option<String>>,
    error: Option<String>,
}

/// A folder from another run would mix its steps with these. One that is missing is made with the first page.
pub(crate) fn free(dir: &Path) -> Result<(), String> {
    match std::fs::read_dir(dir).map(|mut d| d.next().is_some()) {
        Ok(true) => Err(format!(
            "--steps {}: the folder is not empty; give each run its own",
            dir.display()
        )),
        _ => Ok(()),
    }
}

impl StepDir {
    pub(crate) fn new(dir: PathBuf, plan: &Plan, delay: Duration, tell: Sender<()>) -> Self {
        StepDir {
            dir,
            order: plan.nodes.iter().map(|n| n.id.clone()).collect(),
            delay,
            state: Mutex::default(),
            tell: Mutex::new(Some(tell)),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, page: &str, node: &str, wrong: Option<String>) {
        let at = (page.to_string(), node.to_string());
        self.state().steps.insert(at, wrong);
    }

    fn write(&self, r: &StepReport, waited: Duration) -> Result<(), String> {
        let at = self.dir.join(safe_name(&r.page_id));
        std::fs::create_dir_all(&at).map_err(|e| e.to_string())?;
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let mut line = serde_json::json!({
            "node": r.node, "base": r.base, "shown": r.shown, "ms": ms(r.took),
            "end": match &r.end {
                StepEnd::Open(_) => "open",
                StepEnd::Done => "done",
                StepEnd::Skipped => "skipped",
                StepEnd::Failed(_) => "failed",
            },
        });
        if let StepEnd::Open(units) = &r.end {
            line["open"] = units.as_slice().into();
        }
        if !waited.is_zero() {
            line["waited_ms"] = ms(waited).into();
        }
        let n = self.order.iter().position(|n| *n == r.node).unwrap_or(0) + 1;
        let name = format!("{n:02}-{}", safe_name(&r.node));
        let half = format!("{name}.half.tsdo.json");
        let mut wrong = None;
        match &r.state {
            None => {}
            Some(Err(e)) => {
                line["error"] = e.as_str().into();
                wrong = Some(format!("no page could be made: {e}"));
            }
            Some(Ok(s)) => {
                let began = Instant::now();
                let body = s.page.to_json()?;
                line["json_ms"] = ms(began.elapsed()).into();
                let name = match r.end {
                    StepEnd::Open(_) => half.clone(),
                    _ => format!("{name}.tsdo.json"),
                };
                line["file"] = name.as_str().into();
                line["bytes"] = body.len().into();
                line["came_from"] = serde_json::json!(s.came_from);
                std::fs::write(at.join(name), body).map_err(|e| e.to_string())?;
                if r.end == StepEnd::Done {
                    let _ = std::fs::remove_file(at.join(half));
                }
            }
        }
        let log = at.join("steps.jsonl");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|e| e.to_string())?;
        writeln!(f, "{line}").map_err(|e| e.to_string())?;
        wrong.map_or(Ok(()), Err)
    }

    /// Waits for the steps still on their way to the disk, as long as one gets done every `patience`, and says what is missing.
    pub(crate) fn finish(&self, told: &Receiver<()>, patience: Duration) -> Option<String> {
        while told.recv_timeout(patience).is_ok() {}
        let state = self.state();
        let wrong = state.steps.iter();
        let wrong: Vec<_> = wrong
            .filter_map(|((p, n), w)| Some(format!("  {p} {n}: {}", w.as_ref()?)))
            .collect();
        if wrong.is_empty() && state.error.is_none() {
            return None;
        }
        let dir = self.dir.display();
        let mut said = format!("--steps {dir}: {} steps are missing", wrong.len());
        if let Some(e) = &state.error {
            said += &format!(" ({e})");
        }
        for w in wrong.iter().take(NAMED) {
            said += &format!("\n{w}");
        }
        if wrong.len() > NAMED {
            said += &format!("\n  and {} more", wrong.len() - NAMED);
        }
        Some(said)
    }
}

/// Hears of each step as it ends, before its page is written: so that a step nothing was heard of since is known by name.
impl UsageSink for StepDir {
    fn record(&self, ev: UsageEvent) {
        // a transform's own service call is no step
        if ev.service.is_none() {
            let at = (ev.page_id, ev.node);
            let not_yet = || Some("not written before the end".into());
            self.state().steps.entry(at).or_insert_with(not_yet);
        }
    }
}

impl StepSink for StepDir {
    fn step(&self, r: StepReport) {
        let began = Instant::now();
        std::thread::sleep(self.delay);
        let written = match self.delay.is_zero() {
            true => self.write(&r, Duration::ZERO),
            false => self.write(&r, began.elapsed()),
        };
        if !matches!(r.end, StepEnd::Open(_)) || written.is_err() {
            self.set(&r.page_id, &r.node, written.err());
        }
        if let Some(t) = &*self.tell.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = t.send(());
        }
    }

    fn end(&self, end: StepsEnd) {
        for (page, node, why) in end.lost {
            let why = match why {
                Lost::TooSlow => "it came too fast to be written",
                Lost::Cancelled => "the run was stopped",
                Lost::Panicked => "writing it panicked",
            };
            self.set(&page, &node, Some(why.into()));
        }
        self.state().error = end.error;
        self.tell.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archaic_recipes_run::usage::{Kind, Outcome};
    use archaic_recipes_run::{AnyTsdo, NoTransforms, PageState, catalogue};
    use std::sync::{Arc, mpsc::channel};

    struct Page(&'static str);
    impl AnyTsdo for Page {
        fn to_json(&self) -> Result<Vec<u8>, String> {
            Ok(self.0.into())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn report(node: &str, end: StepEnd, page: Option<&'static str>) -> StepReport {
        let state = page.map(|p| {
            Ok(PageState {
                page: Arc::new(Page(p)),
                came_from: BTreeMap::new(),
            })
        });
        StepReport {
            page_id: "p1".into(),
            node: node.into(),
            end,
            base: None,
            inputs: Default::default(),
            outputs: Default::default(),
            shown: page.map(|_| "page".into()),
            state,
            took: Duration::ZERO,
        }
    }

    fn event(node: &str) -> UsageEvent {
        UsageEvent {
            run_id: "r".into(),
            page_id: "p1".into(),
            node: node.into(),
            kind: Kind::Transform,
            ms: 0,
            outcome: Outcome::Ok,
            url: None,
            service: None,
            stats: None,
            tokens_in: None,
            tokens_out: None,
        }
    }

    fn dir(name: &str) -> (PathBuf, StepDir, Receiver<()>) {
        let at = std::env::temp_dir().join(format!("ar-stepdir-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        let r =
            "name: t\nversion: 1\nmeter: page\ninputs: [{name: page, type: image}]\nnodes: []\n";
        let r = archaic_recipes_core::Recipe::from_yaml(r).unwrap();
        let plan = archaic_recipes_core::check(&r, &catalogue(&NoTransforms)).unwrap();
        let (tell, told) = channel();
        let d = StepDir::new(at.clone(), &plan, Duration::ZERO, tell);
        (at, d, told)
    }

    #[test]
    fn a_page_half_way_has_a_name_of_its_own_and_a_failed_step_no_page() {
        let (at, d, told) = dir("half");
        assert!(free(&at).is_ok());
        let names = || {
            let all = std::fs::read_dir(at.join("p1")).unwrap();
            let mut all: Vec<_> = all
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .collect();
            all.sort();
            all
        };
        let half = || StepEnd::Open(vec!["l2".into()]);
        d.step(report("a", half(), Some("1")));
        assert_eq!(names(), ["01-a.half.tsdo.json", "steps.jsonl"]);
        d.step(report("a", StepEnd::Done, Some("2")));
        assert_eq!(names(), ["01-a.tsdo.json", "steps.jsonl"]);
        d.step(report("b", half(), Some("3")));
        d.step(report("b", StepEnd::Failed("no".into()), None));
        let want = ["01-a.tsdo.json", "01-b.half.tsdo.json", "steps.jsonl"];
        assert_eq!(names(), want);
        let log = std::fs::read_to_string(at.join("p1/steps.jsonl")).unwrap();
        assert!(log.lines().next().unwrap().contains(r#""open":["l2"]"#));
        d.end(StepsEnd::default());
        assert_eq!(d.finish(&told, Duration::from_secs(9)), None);
        // the next run may not write between these
        assert!(free(&at).unwrap_err().contains("not empty"));
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn what_is_missing_is_named_and_a_writer_that_hangs_is_not_waited_for() {
        let (at, d, told) = dir("missing");
        for n in ["a", "b", "c"] {
            d.record(event(n));
        }
        d.step(report("a", StepEnd::Done, Some("1")));
        // `b` was lost, nothing is ever heard of `c`, and the end never comes
        d.set("p1", "b", Some("it came too fast to be written".into()));
        let began = Instant::now();
        let said = d.finish(&told, Duration::from_millis(50)).unwrap();
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(said.contains("2 steps are missing"), "{said}");
        assert!(said.contains("p1 b: it came too fast") && said.contains("p1 c: not written"));
        std::fs::remove_dir_all(&at).unwrap();
        // a folder that can't be made
        let (at, d, told) = dir("broken");
        std::fs::write(&at, "").unwrap();
        assert!(free(&at).is_ok());
        d.step(report("a", StepEnd::Done, Some("1")));
        d.end(StepsEnd::default());
        let said = d.finish(&told, Duration::from_secs(9)).unwrap();
        assert!(said.contains("p1 a: "), "{said}");
        std::fs::remove_file(&at).unwrap();
    }
}
