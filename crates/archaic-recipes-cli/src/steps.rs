//! `run --steps <dir>`: the page after each step as a file, `<dir>/<page>/<step number>-<step>.tsdo.json`, and a line for each step in
//! `<dir>/<page>/steps.jsonl`. What can't be written is counted and said at the end; it fails no page.
use archaic_recipes_core::Plan;
use archaic_recipes_run::{StepEnd, StepReport, StepSink, safe_name};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub(crate) struct StepDir {
    dir: PathBuf,
    /// The steps in the recipe's order, for the files' numbers.
    order: Vec<String>,
    delay: Duration,
    failed: AtomicUsize,
    /// Told when everything is written: what to say of it.
    done: Mutex<Option<Sender<String>>>,
}

impl StepDir {
    pub(crate) fn new(dir: PathBuf, plan: &Plan, delay: Duration, done: Sender<String>) -> Self {
        StepDir {
            dir,
            order: plan.nodes.iter().map(|n| n.id.clone()).collect(),
            delay,
            failed: AtomicUsize::new(0),
            done: Mutex::new(Some(done)),
        }
    }

    fn write(&self, r: &StepReport) -> Result<(), String> {
        let at = self.dir.join(safe_name(&r.page_id));
        std::fs::create_dir_all(&at).map_err(|e| e.to_string())?;
        let mut line = serde_json::json!({
            "node": r.node, "base": r.base, "ms": r.took.as_secs_f64() * 1000.0,
            "end": match &r.end {
                StepEnd::Open(_) => "open",
                StepEnd::Done => "done",
                StepEnd::Skipped => "skipped",
                StepEnd::Failed(_) => "failed",
            },
        });
        match &r.state {
            None => {}
            Some(Err(e)) => line["error"] = e.as_str().into(),
            Some(Ok(s)) => {
                let began = Instant::now();
                let body = s.page.to_json()?;
                line["json_ms"] = (began.elapsed().as_secs_f64() * 1000.0).into();
                let n = self.order.iter().position(|n| *n == r.node).unwrap_or(0) + 1;
                let name = format!("{n:02}-{}.tsdo.json", safe_name(&r.node));
                line["file"] = name.as_str().into();
                line["bytes"] = body.len().into();
                line["came_from"] = serde_json::json!(s.came_from);
                std::fs::write(at.join(name), body).map_err(|e| e.to_string())?;
            }
        }
        let log = at.join("steps.jsonl");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|e| e.to_string())?;
        writeln!(f, "{line}").map_err(|e| e.to_string())
    }
}

impl StepSink for StepDir {
    fn step(&self, r: StepReport) {
        std::thread::sleep(self.delay);
        if self.write(&r).is_err() {
            self.failed.fetch_add(1, SeqCst);
        }
    }

    fn end(&self, lost: &[(String, String)]) {
        let failed = self.failed.load(SeqCst);
        let mut said = String::new();
        if failed + lost.len() > 0 {
            let dir = self.dir.display();
            said = format!(
                "--steps {dir}: {failed} steps could not be written, {} came too fast",
                lost.len()
            );
        }
        if let Some(done) = self.done.lock().unwrap().take() {
            let _ = done.send(said);
        }
    }
}
