//! Four runs at once in one process of its own, each with a large page document that the step has to read before it knows what the page needs. With `reading`
//! only one is read at a time and inside the budget; without it all four are, before anything is reserved.
//! `READING_MB=150 cargo test -p archaic-recipes-run --test reading -- --nocapture` prints the figures for documents of 150 MB; the suite takes small ones.
#![cfg(target_os = "linux")]
use archaic_recipes_core::{PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{
    AnyTsdo, Budget, Item, Items, Needs, OutputWriter, PageInput, RunOptions, ServiceMap,
    TransformSet, TsdoDoc, UsageEvent, UsageSink, Value, catalogue, run_with,
};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream;
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

const MIB: u64 = 1 << 20;
/// What a document of `document()` takes when it is parsed, in lengths of its file; measured. Many small objects make it so much: a bad case, not a usual one.
const PARSED: u64 = 25;

/// A parsed document. `Held` counts it from before the first byte is parsed until its memory is given back.
struct Doc(Json, #[allow(dead_code)] Held);

/// Documents in memory now, and the most there have been since `HELD_MOST` was set to 0.
static HELD: AtomicUsize = AtomicUsize::new(0);
static HELD_MOST: AtomicUsize = AtomicUsize::new(0);

struct Held;
impl Held {
    fn new() -> Self {
        HELD_MOST.fetch_max(HELD.fetch_add(1, SeqCst) + 1, SeqCst);
        Held
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        // a document that is slow to go: whoever is let in before it is gone is counted beside it
        std::thread::sleep(std::time::Duration::from_millis(200));
        HELD.fetch_sub(1, SeqCst);
    }
}

impl AnyTsdo for Doc {
    fn to_json(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&self.0).map_err(|e| e.to_string())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Counts the lines of a document; `tells` says beforehand what reading it takes.
struct Lines {
    tells: bool,
    /// The documents read so far, over all runs.
    read: Arc<AtomicUsize>,
}

fn doc(ins: &Ports) -> &TsdoDoc {
    let Some(Value::Tsdo(d)) = ins.get("page") else {
        panic!("no document")
    };
    d
}

struct None_(Vec<Item>);
impl Items for None_ {
    fn list(&self) -> &[Item] {
        &self.0
    }
    fn make(&self, _: usize) -> Result<Option<Value>, String> {
        Ok(None)
    }
}

impl TransformSet for Lines {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let sig = ServiceSig {
            inputs: [("page".to_string(), PortType::Tsdo)].into(),
            outputs: [("lines".to_string(), PortType::Image)].into(),
        };
        [("test.lines".to_string(), sig)].into()
    }
    fn many(&self, _: &str) -> BTreeSet<String> {
        ["lines".to_string()].into()
    }
    fn reading(&self, _: &str, ins: &Ports, _: &Json) -> Result<u64, String> {
        let len = doc(ins).bytes().len() as u64;
        Ok(if self.tells { len * PARSED } else { 0 })
    }
    fn needs(&self, _: &str, ins: &Ports, _: &Json) -> Result<Needs, String> {
        let d = doc(ins);
        d.page(|_, b| {
            let held = Held::new();
            let page = serde_json::from_slice(b).map_err(|e| e.to_string())?;
            Ok(Arc::new(Doc(page, held)))
        })?;
        self.read.fetch_add(1, SeqCst);
        // Nothing keeps the four apart, so they may all be in memory at once. Here they are, however busy the machine is.
        for _ in 0..60_000 {
            if self.tells || self.read.load(SeqCst) == 4 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Ok(Needs {
            page: d.bytes().len() as u64 * PARSED,
            items: vec![],
        })
    }
    fn start(&self, _: &str, _: &Ports, _: &Json, _: &Deps) -> Result<Arc<dyn Items>, String> {
        // the page is worked on for a while
        std::thread::sleep(std::time::Duration::from_millis(100));
        Ok(Arc::new(None_(vec![])))
    }
    fn apply(
        &self,
        _: &str,
        _: &Ports,
        _: &Json,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        unreachable!()
    }
}

struct Away;
impl OutputWriter for Away {
    fn write<'a>(
        &'a self,
        _: &'a str,
        _: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

struct Null;
impl UsageSink for Null {
    fn record(&self, _: UsageEvent) {}
}

/// Lines with a text and a contour, about `len` bytes in all.
fn document(len: usize) -> Vec<u8> {
    let mut out = b"{\"lines\":[".to_vec();
    let mut i = 0;
    while out.len() < len {
        let points: Vec<_> = (0..12)
            .map(|p| format!("{{\"x\":{},\"y\":{}}}", i % 3000 + p * 40, i % 4000))
            .collect();
        let line = format!(
            "{{\"id\":\"l{i}\",\"text\":\"some words of a printed line\",\"contour\":[{}]}},",
            points.join(",")
        );
        out.extend(line.bytes());
        i += 1;
    }
    out.pop();
    out.extend(b"]}");
    out
}

fn status(key: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with(key)).unwrap();
    l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() * 1024
}

/// The memory the process took on top of the four files, and the most that was reserved.
async fn measure(tells: bool, file: &[u8], budget: u64) -> (u64, u64) {
    let budget = Budget::new(budget);
    let r = Recipe::from_yaml("name: t\nversion: 1\nmeter: page\ninputs: [{name: page, type: tsdo}]\noutputs: [{name: lines, type: files, wire: cut.lines}]\nnodes:\n  - {id: cut, name: test.lines, inputs: {page: input.page}, outputs: {lines: image}}\n").unwrap();
    let set = Arc::new(Lines {
        tells,
        read: Arc::default(),
    });
    let plan = check(&r, &catalogue(&*set)).unwrap();
    let pages: Vec<_> = (0..4)
        .map(|_| {
            let d = TsdoDoc::from_file("p.tsdo.json".into(), Bytes::copy_from_slice(file));
            PageInput {
                id: "p".into(),
                inputs: [("page".to_string(), Value::Tsdo(Arc::new(d)))].into(),
            }
        })
        .collect();
    HELD_MOST.store(0, SeqCst);
    // where the peak can't be reset, only the figure of the process is wrong
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    let before = status("VmRSS:");
    let map = ServiceMap::default();
    let runs = pages.into_iter().map(|p| {
        let options = RunOptions {
            budget: budget.clone(),
            ..Default::default()
        };
        run_with(
            set.clone(),
            &plan,
            stream::iter([p]),
            &map,
            Arc::new(Null),
            &Away,
            options,
        )
    });
    for sum in futures::future::join_all(runs).await {
        assert_eq!(sum.pages_ok, 1, "{sum:?}");
    }
    assert_eq!(budget.reserved(), 0);
    (status("VmHWM:").saturating_sub(before), budget.peak())
}

#[tokio::test(flavor = "multi_thread")]
async fn documents_are_read_inside_the_budget() {
    let mb = std::env::var("READING_MB").map_or(12, |n| n.parse().unwrap());
    let file = document(mb << 20);
    // room for one document and its reading, not for two
    let budget = file.len() as u64 * (PARSED + 1) * 3 / 2;
    for (tells, at_once) in [(true, 1), (false, 4)] {
        let (process, reserved) = measure(tells, &file, budget).await;
        let held = HELD_MOST.load(SeqCst);
        println!(
            "document {} MiB, `reading` {tells}: {held} at once, process {} MiB, reserved {} MiB, budget {} MiB",
            file.len() as u64 / MIB,
            process / MIB,
            reserved / MIB,
            budget / MIB
        );
        // The process says less: the allocator (glibc) keeps some of what a document gave back when the next one is read in another thread, so one
        // document at a time can look like two. With `MALLOC_ARENA_MAX=1` it does not.
        assert_eq!(held, at_once, "documents at once, `reading` {tells}");
    }
}
