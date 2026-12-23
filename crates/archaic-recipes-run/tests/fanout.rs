//! One page to many items: the list, the files, and above all the memory budget. Every test ends with `Seen::whole`: nothing reserved, no page or item left.
use archaic_recipes_core::{Plan, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{
    AnyTsdo, Budget, Item, Items, Needs, OutputWriter, PageInput, RunOptions, RunSummary,
    ServiceMap, TransformSet, TsdoDoc, UsageEvent, UsageSink, Value, catalogue, run_with,
};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{Stream, StreamExt, stream};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KIB: u64 = 1024;

/// What the toy step did, and the memory it had in use by its own count.
#[derive(Default)]
struct Seen {
    started: Mutex<Vec<String>>,
    made: Mutex<Vec<(String, usize)>>,
    pages: AtomicUsize,
    items: AtomicUsize,
    items_peak: AtomicUsize,
    in_use: AtomicU64,
    in_use_peak: AtomicU64,
    /// Pages whose `needs` was asked, and how many read their document at once at most.
    asked: Mutex<Vec<String>>,
    reading: AtomicUsize,
    reading_peak: AtomicUsize,
    /// What was reserved when a read document was dropped.
    left_with: Mutex<Vec<u64>>,
    /// While it is set, whatever waits at the `gate` stays there.
    shut: AtomicBool,
}

impl Seen {
    /// With an end, so that a failed test does not hang.
    fn gate(&self) {
        for _ in 0..30_000 {
            if !self.shut.load(SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn take(&self, bytes: u64) {
        let now = self.in_use.fetch_add(bytes, SeqCst) + bytes;
        self.in_use_peak.fetch_max(now, SeqCst);
    }

    /// The budget is whole again, no page or item is left open, and the step never had more in use than was reserved.
    fn whole(&self, budget: &Budget) {
        assert_eq!(budget.reserved(), 0, "memory still reserved");
        assert_eq!(self.pages.load(SeqCst), 0, "a page is still held");
        assert_eq!(self.items.load(SeqCst), 0, "an item is still open");
        assert_eq!(self.in_use.load(SeqCst), 0);
        assert!(budget.peak() <= budget.total());
        assert!(self.in_use_peak.load(SeqCst) <= budget.peak());
    }

    /// `whole`, once the threads of a dropped run are done.
    async fn whole_soon(&self, budget: &Budget) {
        for _ in 0..500 {
            if budget.reserved() == 0 && self.items.load(SeqCst) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.whole(budget);
    }
}

/// `test.tiles` makes `n` tiny PNGs of a page. The page is a JSON text that says how it behaves: `page` and `item` bytes needed (`needs` for single
/// items), what `reading` it takes and for how many `read_ms`, tiles that `fail`, `panic` or are `left_out`, `ms` a tile takes, whether its tiles and its reading wait at the `gate`, and what is `broken`. `test.note` fails when the page says so.
struct Tiles(Arc<Seen>);

fn spec(ins: &Ports) -> Json {
    let Some(Value::Text(t)) = ins.get("page") else {
        panic!("no page")
    };
    serde_json::from_str(t).unwrap()
}

fn has(s: &Json, key: &str, place: usize) -> bool {
    let list = s[key].as_array();
    list.is_some_and(|l| l.contains(&json!(place)))
}

fn need(s: &Json, place: usize) -> u64 {
    let own = s["needs"][place.to_string()].as_u64();
    own.unwrap_or(s["item"].as_u64().unwrap_or(1))
}

struct Page {
    id: String,
    s: Json,
    list: Vec<Item>,
    seen: Arc<Seen>,
}

impl Drop for Page {
    fn drop(&mut self) {
        self.seen.in_use.fetch_sub(own(&self.s), SeqCst);
        self.seen.pages.fetch_sub(1, SeqCst);
    }
}

fn own(s: &Json) -> u64 {
    s["page"].as_u64().unwrap_or(1)
}

struct Open<'a>(&'a Seen, u64);
impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.in_use.fetch_sub(self.1, SeqCst);
        self.0.items.fetch_sub(1, SeqCst);
    }
}

impl Items for Page {
    fn list(&self) -> &[Item] {
        &self.list
    }
    fn make(&self, place: usize) -> Result<Option<Value>, String> {
        self.seen
            .made
            .lock()
            .unwrap()
            .push((self.id.clone(), place));
        let now = self.seen.items.fetch_add(1, SeqCst) + 1;
        self.seen.items_peak.fetch_max(now, SeqCst);
        self.seen.take(need(&self.s, place));
        let _open = Open(&self.seen, need(&self.s, place));
        if let Some(ms) = self.s["ms"].as_u64() {
            // uneven, so items end in another order than they start
            std::thread::sleep(Duration::from_millis(ms * (1 + (place as u64 * 7) % 5) / 3));
        }
        if self.s["gate"] == true {
            self.seen.gate();
        }
        assert!(!has(&self.s, "panic", place), "boom");
        if has(&self.s, "fail", place) {
            return Err(format!("tile {place} is broken"));
        }
        if has(&self.s, "left_out", place) {
            return Ok(None);
        }
        if self.s["broken"] == "png" {
            return Ok(Some(Value::Image(Arc::new(Bytes::from_static(b"GIF89a")))));
        }
        let mut b = std::io::Cursor::new(vec![]);
        image::RgbImage::new(place as u32 % 50 + 1, 2)
            .write_to(&mut b, image::ImageFormat::Png)
            .unwrap();
        Ok(Some(Value::Image(Arc::new(b.into_inner().into()))))
    }
}

/// A document being read.
struct Reading<'a>(&'a Seen, u64);
impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0.in_use.fetch_sub(self.1, SeqCst);
        if self.1 > 0 {
            self.0.reading.fetch_sub(1, SeqCst);
        }
    }
}

impl TransformSet for Tiles {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let sig = |port: &str, ty| ServiceSig {
            inputs: [("page".to_string(), PortType::Text)].into(),
            outputs: [(port.to_string(), ty)].into(),
        };
        [
            ("test.tiles".into(), sig("tiles", PortType::Image)),
            ("test.note".into(), sig("note", PortType::Text)),
        ]
        .into()
    }
    fn many(&self, name: &str) -> BTreeSet<String> {
        BTreeSet::from_iter((name == "test.tiles").then(|| "tiles".to_string()))
    }
    fn reading(&self, _: &str, ins: &Ports, params: &Json) -> Result<u64, String> {
        assert!(params.is_object(), "no params are no null");
        let s = spec(ins);
        assert!(s["broken"] != "reading", "boom");
        if s["broken"] == "refused" {
            return Err("a document this large is not read".into());
        }
        Ok(s["reading"].as_u64().unwrap_or(0))
    }
    fn needs(&self, _: &str, ins: &Ports, params: &Json) -> Result<Needs, String> {
        assert!(params.is_object(), "no params are no null");
        let s = spec(ins);
        self.0.asked.lock().unwrap().push(s["id"].to_string());
        let reading = s["reading"].as_u64().unwrap_or(0);
        self.0.take(reading);
        let _done = Reading(&self.0, reading);
        if reading > 0 {
            let now = self.0.reading.fetch_add(1, SeqCst) + 1;
            self.0.reading_peak.fetch_max(now, SeqCst);
        }
        std::thread::sleep(Duration::from_millis(s["read_ms"].as_u64().unwrap_or(0)));
        if reading > 0 && s["gate"] == true {
            self.0.gate();
        }
        assert!(s["broken"] != "needs", "boom");
        let n = s["n"].as_u64().unwrap() as usize;
        Ok(Needs {
            page: own(&s),
            items: (0..n).map(|i| need(&s, i)).collect(),
        })
    }
    fn start(
        &self,
        _: &str,
        ins: &Ports,
        params: &Json,
        d: &Deps,
    ) -> Result<Arc<dyn Items>, String> {
        assert!(params.is_object(), "no params are no null");
        let s = spec(ins);
        self.0.started.lock().unwrap().push(d.page_id.clone());
        assert!(s["broken"] != "start", "boom");
        let n = s["n"].as_u64().unwrap() as usize + usize::from(s["broken"] == "list");
        self.0.pages.fetch_add(1, SeqCst);
        self.0.take(own(&s));
        Ok(Arc::new(Page {
            id: d.page_id.clone(),
            list: (0..n)
                .map(|i| Item {
                    id: format!("t{i}"),
                    fields: json!({"tile": i}).as_object().unwrap().clone(),
                })
                .collect(),
            s,
            seen: self.0.clone(),
        }))
    }
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        _: &Json,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        assert_eq!(name, "test.note");
        if spec(ins)["broken"] == "note" {
            std::thread::sleep(Duration::from_millis(30));
            return Err("no note".into());
        }
        let note = Value::Text(Arc::new("n".into()));
        Ok(([("note".to_string(), note)].into(), None, None))
    }
}

/// Keeps what it is given; may be slow, or fail on one name.
#[derive(Default)]
struct Rec {
    files: Mutex<BTreeMap<String, Bytes>>,
    lists: Mutex<Vec<(String, Json)>>,
    discarded: Mutex<Vec<(String, Vec<String>)>>,
    fails_on: Option<&'static str>,
    /// Its gate opens when a file fails.
    opens: Option<Arc<Seen>>,
    /// The planned names of each page, and how many files were written before they came.
    planned: Mutex<Vec<(String, usize, usize)>>,
    slow: Duration,
    /// Asserted to be in use while a page's list is written.
    budget: Option<Arc<Budget>>,
    writing: AtomicUsize,
    writing_peak: AtomicUsize,
}

impl OutputWriter for Rec {
    fn write<'a>(
        &'a self,
        id: &'a str,
        outputs: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async move {
            tokio::time::sleep(self.slow).await;
            assert!(self.budget.as_ref().is_none_or(|b| b.reserved() > 0));
            if self.fails_on == Some(id) {
                return Err(std::io::Error::other("disk full"));
            }
            let list = outputs.get("cut.tiles").and_then(Value::to_json);
            let list = list.unwrap_or_default();
            self.lists.lock().unwrap().push((id.into(), list));
            Ok(())
        })
    }
    fn write_file<'a>(
        &'a self,
        _: &'a str,
        name: &'a str,
        body: Bytes,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async move {
            let now = self.writing.fetch_add(1, SeqCst) + 1;
            self.writing_peak.fetch_max(now, SeqCst);
            tokio::time::sleep(self.slow).await;
            self.writing.fetch_sub(1, SeqCst);
            if self.fails_on == Some(name) {
                if let Some(seen) = &self.opens {
                    seen.shut.store(false, SeqCst);
                }
                return Err(std::io::Error::other("disk full"));
            }
            self.files.lock().unwrap().insert(name.into(), body);
            Ok(())
        })
    }
    fn begin_files<'a>(
        &'a self,
        id: &'a str,
        names: &'a [String],
    ) -> BoxFuture<'a, std::io::Result<()>> {
        let mine = |n: &&String| n.starts_with(&format!("{id}/"));
        let before = self.files.lock().unwrap().keys().filter(mine).count();
        let row = (id.into(), names.len(), before);
        self.planned.lock().unwrap().push(row);
        let r = match self.fails_on {
            Some("begin") => Err(std::io::Error::other("disk full")),
            _ => Ok(()),
        };
        Box::pin(async { r })
    }
    fn discard<'a>(&'a self, id: &'a str, names: &'a [String]) -> BoxFuture<'a, ()> {
        self.files.lock().unwrap().retain(|n, _| !names.contains(n));
        self.discarded
            .lock()
            .unwrap()
            .push((id.into(), names.into()));
        Box::pin(async {})
    }
}

impl Rec {
    fn list(&self, id: &str) -> Vec<Json> {
        let lists = self.lists.lock().unwrap();
        let (_, l) = lists.iter().find(|(i, _)| i == id).expect("a list");
        l.as_array().unwrap().clone()
    }
}

struct Null;
impl UsageSink for Null {
    fn record(&self, _: UsageEvent) {}
}

fn plan(concurrency: u32, note: bool) -> Plan {
    let (out, node) = if note {
        (
            ", {name: note, type: text, wire: n.note}",
            "  - {id: n, name: test.note, inputs: {page: input.page}, outputs: {note: text}}\n",
        )
    } else {
        ("", "")
    };
    let y = format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: page, type: text}}]\noutputs: [{{name: tiles, type: files, wire: cut.tiles}}{out}]\nnodes:\n  - {{id: cut, name: test.tiles, concurrency: {concurrency}, inputs: {{page: input.page}}, outputs: {{tiles: image}}}}\n{node}"
    );
    let r = Recipe::from_yaml(&y).unwrap();
    check(&r, &catalogue(&Tiles(Arc::default()))).unwrap()
}

fn page(id: impl ToString, s: Json) -> PageInput {
    PageInput {
        id: id.to_string(),
        inputs: [("page".to_string(), Value::Text(Arc::new(s.to_string())))].into(),
    }
}

async fn go(
    seen: &Arc<Seen>,
    plan: &Plan,
    pages: impl Stream<Item = PageInput>,
    out: &Rec,
    budget: &Arc<Budget>,
) -> RunSummary {
    let options = RunOptions {
        timeout: Duration::from_secs(5),
        budget: budget.clone(),
        max_items: 5000,
        ..Default::default()
    };
    let set = Arc::new(Tiles(seen.clone()));
    let map = ServiceMap::default();
    run_with(set, plan, pages, &map, Arc::new(Null), out, options).await
}

/// One page through a run on a budget of `kib`.
async fn one(concurrency: u32, kib: u64, s: Json) -> (RunSummary, Rec, Arc<Seen>, Arc<Budget>) {
    let (seen, budget) = (Arc::default(), Budget::new(kib * KIB));
    let out = Rec {
        budget: Some(budget.clone()),
        ..Default::default()
    };
    let pages = stream::iter([page("p1", s)]);
    let sum = go(&seen, &plan(concurrency, false), pages, &out, &budget).await;
    seen.whole(&budget);
    (sum, out, seen, budget)
}

fn status(rows: &[Json], place: usize) -> &str {
    rows[place]["status"].as_str().expect("an ended item")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_keeps_the_order_whatever_finishes_first() {
    let (sum, out, seen, _) = one(8, 1000, json!({"n": 40, "ms": 5})).await;
    assert_eq!((sum.pages_ok, sum.items["cut"]), (1, (40, 0, 0)));
    let rows = out.list("p1");
    let places: Vec<_> = rows.iter().map(|r| r["order"].as_u64().unwrap()).collect();
    assert_eq!(places, (0..40).collect::<Vec<_>>());
    let peak = seen.items_peak.load(SeqCst);
    assert!(peak <= 8 && sum.items_in_flight_peak == 8, "{peak}");
    let png = &out.files.lock().unwrap()["p1/t3.png"];
    assert_eq!(
        rows[3],
        json!({"order": 3, "tile": 3, "status": "done", "file": "p1/t3.png", "width": 4, "height": 2, "bytes": png.len()})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_item_is_ticked_off() {
    let s = json!({"n": 10, "fail": [2], "panic": [5], "left_out": [7]});
    let (sum, out, ..) = one(4, 1000, s).await;
    assert_eq!((sum.pages_ok, sum.items["cut"]), (1, (7, 1, 2)));
    let rows = out.list("p1");
    assert_eq!(status(&rows, 2), "failed");
    assert_eq!(rows[2]["error"], "tile 2 is broken");
    assert_eq!(status(&rows, 5), "failed");
    assert_eq!(rows[5]["error"], "panicked: boom");
    assert_eq!(status(&rows, 7), "left_out");
    assert_eq!(rows.iter().filter(|r| r["status"] == "done").count(), 7);
    assert_eq!(out.files.lock().unwrap().len(), 7);
}

/// The writer hears the names of a page's files once, before the first of them; if it cannot take that, nothing is made.
#[tokio::test(flavor = "multi_thread")]
async fn the_planned_names_come_first() {
    let (_, out, ..) = one(4, 1000, json!({"n": 10, "fail": [3]})).await;
    assert_eq!(*out.planned.lock().unwrap(), [("p1".to_string(), 10, 0)]);
    let (seen, budget) = (Arc::<Seen>::default(), Budget::new(100 * KIB));
    let out = Rec {
        fails_on: Some("begin"),
        ..Default::default()
    };
    let pages = stream::iter([page("p1", json!({"n": 3}))]);
    let sum = go(&seen, &plan(2, false), pages, &out, &budget).await;
    assert!(sum.pages_failed[0].1.contains("disk full"), "{sum:?}");
    assert!(seen.made.lock().unwrap().is_empty());
    seen.whole(&budget);
}

/// The engine knows the size of what it hands a step, so it counts that itself, whatever the step says it needs.
#[tokio::test(flavor = "multi_thread")]
async fn the_input_files_count_in_the_budget() {
    let long = "x".repeat(50 * 1024);
    let (sum, _, _, budget) = one(2, 100, json!({"n": 1, "page": 10 * KIB, "long": long})).await;
    assert_eq!((sum.pages_ok, budget.peak() / KIB), (1, 61));
    let (sum, ..) = one(2, 55, json!({"n": 1, "page": 10 * KIB, "long": long})).await;
    assert!(sum.pages_failed[0].1.contains("60.0 KiB"), "{sum:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_without_items_is_done_with_an_empty_list() {
    let (sum, out, ..) = one(4, 1000, json!({"n": 0})).await;
    assert_eq!(sum.pages_ok, 1);
    assert!(out.list("p1").is_empty() && out.discarded.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn all_failed_fails_the_page() {
    let (sum, out, ..) = one(2, 1000, json!({"n": 3, "fail": [0, 1, 2]})).await;
    assert_eq!(sum.pages_ok, 0);
    // nobody misses them because their page failed
    assert_eq!(sum.items["cut"], (0, 0, 3));
    let (id, e) = &sum.pages_failed[0];
    assert!(
        id == "p1" && e.contains("cut: ") && e.contains("tile 0 is broken"),
        "{e}"
    );
    assert!(out.lists.lock().unwrap().is_empty());
    // what is not a PNG is a failed item
    let (sum, ..) = one(2, 1000, json!({"n": 1, "broken": "png"})).await;
    assert!(sum.pages_failed[0].1.contains("PNG"), "{sum:?}");
    // all left out is a result
    let (sum, ..) = one(2, 1000, json!({"n": 2, "left_out": [0, 1]})).await;
    assert_eq!(sum.pages_ok, 1);
}

/// A write that fails, of a file or of the list, or another node that fails: the page's planned files go, and the next page is fine.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_page_discards_the_planned_names() {
    for (fails_on, broken) in [(Some("p1/t5.png"), ""), (Some("p1"), ""), (None, "note")] {
        let (seen, budget) = (Arc::default(), Budget::new(1000 * KIB));
        let out = Rec {
            fails_on,
            slow: Duration::from_millis(2),
            ..Default::default()
        };
        let pages = [
            page("p1", json!({"n": 60, "ms": 6, "broken": broken})),
            page("p2", json!({"n": 3})),
        ];
        let sum = go(&seen, &plan(2, true), stream::iter(pages), &out, &budget).await;
        assert_eq!((sum.pages_ok, sum.pages_failed.len()), (1, 1), "{sum:?}");
        let why = &sum.pages_failed[0].1;
        assert!(
            why.contains(if broken.is_empty() {
                "disk full"
            } else {
                "no note"
            }),
            "{why}"
        );
        // the files of a failed page are gone, so they do not count
        assert_eq!(sum.items["cut"], (3, 0, 0));
        let gone = out.discarded.lock().unwrap();
        assert_eq!(
            (gone.len(), gone[0].0.as_str(), gone[0].1.len()),
            (1, "p1", 60)
        );
        let files = out.files.lock().unwrap();
        assert!(files.len() == 3 && files.keys().all(|n| n.starts_with("p2/")));
        if fails_on != Some("p1") {
            let made = seen.made.lock().unwrap().len();
            assert!(made < 60, "items started after the failure: {made}");
        }
        seen.whole(&budget);
    }
}

/// A writer that hands its files to a thread, as a disk does: they land even if nobody waits for them.
#[derive(Default)]
struct Late(Arc<Mutex<BTreeSet<String>>>);

impl OutputWriter for Late {
    fn write<'a>(
        &'a self,
        _: &'a str,
        _: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn write_file<'a>(
        &'a self,
        _: &'a str,
        name: &'a str,
        _: Bytes,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        let (files, name) = (self.0.clone(), name.to_string());
        Box::pin(async move {
            let write = tokio::task::spawn_blocking(move || {
                let fails = name.ends_with("t0.png");
                std::thread::sleep(Duration::from_millis(if fails { 15 } else { 40 }));
                if fails {
                    return Err(std::io::Error::other("disk full"));
                }
                files.lock().unwrap().insert(name);
                Ok(())
            });
            write.await.unwrap()
        })
    }
    fn discard<'a>(&'a self, _: &'a str, names: &'a [String]) -> BoxFuture<'a, ()> {
        self.0.lock().unwrap().retain(|n| !names.contains(n));
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_file_lands_after_the_discard() {
    let (seen, out, budget) = (
        Arc::<Seen>::default(),
        Late::default(),
        Budget::new(100 * KIB),
    );
    let options = RunOptions {
        budget: budget.clone(),
        ..Default::default()
    };
    let sum = run_with(
        Arc::new(Tiles(seen.clone())),
        &plan(4, false),
        stream::iter([page("p1", json!({"n": 8}))]),
        &ServiceMap::default(),
        Arc::new(Null),
        &out,
        options,
    )
    .await;
    assert!(sum.pages_failed[0].1.contains("disk full"), "{sum:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let left = out.0.lock().unwrap();
    assert!(left.is_empty(), "{left:?}");
    seen.whole(&budget);
}

/// Pages whose files would share a folder, on a file system that ignores case too: the first keeps its files, the later ones fail and name both.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_page_with_the_same_folder_fails_and_touches_nothing() {
    for (first, second) in [("p1", "p1"), ("p1", "P1"), ("", "_")] {
        let (seen, out, budget) = (Arc::default(), Rec::default(), Budget::new(100 * KIB));
        // even if it would have failed, and discarded, by itself
        let pages = [
            page(first, json!({"n": 3, "ms": 5})),
            page(second, json!({"n": 3, "fail": [0, 1, 2]})),
            page("p2", json!({"n": 1})),
        ];
        let sum = go(&seen, &plan(2, false), stream::iter(pages), &out, &budget).await;
        assert_eq!((sum.pages_ok, sum.pages_failed.len()), (2, 1), "{sum:?}");
        let (id, e) = &sum.pages_failed[0];
        assert_eq!(id, second);
        assert!(
            e.contains(&format!("`{first}`")) && e.contains(&format!("`{second}`")),
            "{e}"
        );
        assert!(out.discarded.lock().unwrap().is_empty());
        assert_eq!(out.files.lock().unwrap().len(), 4);
        assert_eq!(seen.started.lock().unwrap().len(), 2);
        seen.whole(&budget);
    }
}

/// An item that waits for a permit when its page fails is never made.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_page_starts_no_waiting_item() {
    let (seen, budget) = (Arc::<Seen>::default(), Budget::new(1000 * KIB));
    let out = Rec {
        fails_on: Some("p1/t0.png"),
        opens: Some(seen.clone()),
        ..Default::default()
    };
    seen.shut.store(true, SeqCst);
    // p0 holds one of the two permits until p1 has failed; p1 comes once it does, and its second item has to wait
    let pages = stream::iter(0..2).then(|i| {
        let seen = seen.clone();
        async move {
            while i == 1 && seen.items.load(SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let s = [json!({"n": 1, "gate": true}), json!({"n": 3})];
            page(format!("p{i}"), s[i].clone())
        }
    });
    let sum = go(&seen, &plan(2, false), pages, &out, &budget).await;
    assert_eq!((sum.pages_ok, sum.pages_failed.len()), (1, 1));
    let made = seen.made.lock().unwrap().clone();
    assert_eq!(made, [("p0".to_string(), 0), ("p1".to_string(), 0)]);
    seen.whole(&budget);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_writer_without_files_fails_the_page() {
    struct Plain;
    impl OutputWriter for Plain {
        fn write<'a>(
            &'a self,
            _: &'a str,
            _: &'a BTreeMap<String, Value>,
        ) -> BoxFuture<'a, std::io::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }
    let options = RunOptions {
        budget: Budget::new(100 * KIB),
        ..Default::default()
    };
    let sum = run_with(
        Arc::new(Tiles(Arc::default())),
        &plan(2, false),
        stream::iter([page("p1", json!({"n": 3}))]),
        &ServiceMap::default(),
        Arc::new(Null),
        &Plain,
        options,
    )
    .await;
    let e = &sum.pages_failed[0].1;
    assert!(e.contains("this host writes no files"), "{e}");
}

/// Thirty pages on a budget for two and a half; at most one page beside those with memory has been read.
#[tokio::test(flavor = "multi_thread")]
async fn pages_wait_and_all_finish() {
    let (seen, out, budget) = (
        Arc::<Seen>::default(),
        Rec::default(),
        Budget::new(250 * KIB),
    );
    let ahead = AtomicUsize::new(0);
    // each needs 60 + 4 x 10 KiB
    let pages = stream::iter(0..30).map(|i| {
        let waiting = i - seen.started.lock().unwrap().len();
        ahead.fetch_max(waiting, SeqCst);
        page(
            i,
            json!({"n": 6, "page": 60 * KIB, "item": 10 * KIB, "ms": 3}),
        )
    });
    let sum = go(&seen, &plan(4, false), pages, &out, &budget).await;
    assert_eq!((sum.pages_ok, sum.items["cut"]), (30, (180, 0, 0)));
    assert!(sum.waited_ms > 0);
    assert_eq!(budget.peak(), 202 * KIB);
    // two may hold memory and wait for a thread, one is at the door
    assert!(ahead.load(SeqCst) <= 3, "{ahead:?}");
    let ids: Vec<_> = out
        .lists
        .lock()
        .unwrap()
        .iter()
        .map(|l| l.0.clone())
        .collect();
    assert_eq!(ids.len(), 30);
    seen.whole(&budget);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_runs_share_one_budget() {
    let (a, b, budget) = (
        Arc::<Seen>::default(),
        Arc::<Seen>::default(),
        Budget::new(250 * KIB),
    );
    let pages = |n: u64| {
        stream::iter(0..20).map(move |i| {
            page(
                i,
                json!({"n": 5, "page": n * KIB, "item": 10 * KIB, "ms": 3}),
            )
        })
    };
    let (out_a, out_b, plan) = (Rec::default(), Rec::default(), plan(4, false));
    let (x, y) = tokio::join!(
        go(&a, &plan, pages(60), &out_a, &budget),
        go(&b, &plan, pages(200), &out_b, &budget),
    );
    assert_eq!((x.pages_ok, y.pages_ok), (20, 20));
    assert!(x.waited_ms > 0 && y.waited_ms > 0);
    a.whole(&budget);
    b.whole(&budget);
}

/// Pages that need the whole budget among tiny ones: none starves, and what is in use never exceeds what is reserved.
#[tokio::test(flavor = "multi_thread")]
async fn very_large_pages_next_to_very_small_ones() {
    let (seen, out, budget) = (
        Arc::<Seen>::default(),
        Rec::default(),
        Budget::new(1000 * KIB),
    );
    let pages = stream::iter(0..60).map(|i| {
        let s = match i % 10 {
            3 => json!({"n": 8, "page": 989 * KIB, "item": 5 * KIB, "ms": 3}),
            6 => json!({"n": 8, "page": 10, "item": 500 * KIB, "ms": 3}),
            _ => json!({"n": 2, "page": 10, "item": 10, "ms": 1}),
        };
        page(i, s)
    });
    let sum = go(&seen, &plan(4, false), pages, &out, &budget).await;
    assert_eq!((sum.pages_ok, sum.items["cut"].0), (60, 48 * 2 + 12 * 8));
    // 989 + 2 x 5, and the page's text
    assert_eq!(budget.peak(), 1000 * KIB);
    seen.whole(&budget);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tight_budget_lowers_the_items_in_flight() {
    let s = json!({"n": 12, "page": 10 * KIB, "item": 40 * KIB, "ms": 5});
    let (sum, _, seen, budget) = one(8, 100, s).await;
    assert_eq!((sum.pages_ok, sum.items_in_flight_peak), (1, 2));
    assert_eq!(seen.items_peak.load(SeqCst), 2);
    assert_eq!(budget.peak(), 91 * KIB);
}

/// Five small items, then three large ones: room is made for the largest that run at once, not for the first. `whole` holds what was used against it.
#[tokio::test(flavor = "multi_thread")]
async fn the_largest_items_size_the_reservation() {
    let large = json!({"5": 40 * KIB, "6": 40 * KIB, "7": 40 * KIB});
    let s = json!({"n": 8, "page": 10 * KIB, "item": KIB, "needs": large, "ms": 5});
    let (sum, _, _, budget) = one(4, 100, s).await;
    assert_eq!((sum.pages_ok, sum.items_in_flight_peak), (1, 2));
    assert_eq!(budget.peak(), 91 * KIB);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_absurd_item_fails_alone() {
    let s = json!({"n": 5, "page": 10 * KIB, "item": KIB, "needs": {"1": u64::MAX, "3": 91 * KIB}});
    let (sum, out, seen, _) = one(4, 100, s).await;
    assert_eq!((sum.pages_ok, sum.items["cut"]), (1, (3, 0, 2)));
    let rows = out.list("p1");
    let e = rows[1]["error"].as_str().unwrap();
    assert!(e.contains("16.0 EiB") && e.contains("100.0 KiB"), "{e}");
    assert!(rows[3]["error"].as_str().unwrap().contains("101.1 KiB"));
    // neither was ever made
    let made: BTreeSet<_> = seen.made.lock().unwrap().iter().map(|m| m.1).collect();
    assert_eq!(made, [0, 2, 4].into());
    // nothing but absurd items: the page fails, and still none is made
    let (sum, _, seen, _) = one(4, 100, json!({"n": 2, "item": u64::MAX})).await;
    assert_eq!(sum.pages_ok, 0);
    assert!(seen.made.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_over_the_budget_is_refused_before_start() {
    let (sum, _, seen, budget) = one(4, 100, json!({"n": 2, "page": 101 * KIB})).await;
    let e = &sum.pages_failed[0].1;
    assert!(
        e.contains("cut: ") && e.contains("101.0 KiB") && e.contains("100.0 KiB"),
        "{e}"
    );
    assert!(seen.started.lock().unwrap().is_empty() && budget.peak() == 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn too_many_items() {
    let (sum, _, seen, _) = one(4, 100_000, json!({"n": 5001})).await;
    let e = &sum.pages_failed[0].1;
    assert!(e.contains("5001") && e.contains("5000"), "{e}");
    assert!(seen.started.lock().unwrap().is_empty());
}

/// A panic before the first item, or a list that is not the one announced, fails that page by name; the pages around it are fine.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_start_fails_its_page_only() {
    for (broken, says) in [
        ("needs", "of page p1 panicked: boom"),
        ("start", "of page p1 panicked: boom"),
        ("list", "4 items and announced 3"),
    ] {
        let (seen, out, budget) = (Arc::default(), Rec::default(), Budget::new(100 * KIB));
        let state = ["", broken, ""];
        let pages = (0..3).map(|i| page(format!("p{i}"), json!({"n": 3, "broken": state[i]})));
        let sum = go(&seen, &plan(2, false), stream::iter(pages), &out, &budget).await;
        assert_eq!((sum.pages_ok, sum.pages_failed.len()), (2, 1), "{broken}");
        let (id, e) = &sum.pages_failed[0];
        assert!(id == "p1" && e.contains(says), "{e}");
        seen.whole(&budget);
    }
}

/// The run is dropped at many moments, as a host's own time limit does. The memory of an item still on a thread stays reserved until it ends, nothing new
/// starts, and the next run finds the budget whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_run_gives_everything_back() {
    let (seen, budget) = (Arc::<Seen>::default(), Budget::new(250 * KIB));
    let plan = plan(4, false);
    let pages = || {
        stream::iter(0..30).map(|i| {
            page(
                i,
                json!({"n": 6, "page": 60 * KIB, "item": 10 * KIB, "ms": 20}),
            )
        })
    };
    let mut held = 0;
    for ms in [0, 1, 3, 10, 20, 30, 45, 60, 100] {
        let out = Rec::default();
        let run = go(&seen, &plan, pages(), &out, &budget);
        let cut = tokio::time::timeout(Duration::from_millis(ms), run).await;
        assert!(cut.is_err());
        // whatever is on a thread is covered
        let in_use = seen.in_use.load(SeqCst);
        held += usize::from(in_use > 0);
        assert!(budget.reserved() >= in_use || seen.in_use.load(SeqCst) < in_use);
        seen.whole_soon(&budget).await;
        let made = seen.made.lock().unwrap().len();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            seen.made.lock().unwrap().len(),
            made,
            "an item started later"
        );
    }
    assert!(held > 0, "no run was dropped while an item was on a thread");
    let out = Rec::default();
    let sum = go(&seen, &plan, pages(), &out, &budget).await;
    assert_eq!(sum.pages_ok, 30);
    seen.whole(&budget);
}

/// A slow disk slows the step down: made images do not pile up, and pages are not read ahead.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_writer_holds_the_run_back() {
    let (seen, budget) = (Arc::<Seen>::default(), Budget::new(250 * KIB));
    let out = Rec {
        slow: Duration::from_millis(10),
        ..Default::default()
    };
    let ahead = AtomicUsize::new(0);
    let pages = stream::iter(0..12).map(|i| {
        let written = out.lists.lock().unwrap().len();
        ahead.fetch_max(i - written, SeqCst);
        page(i, json!({"n": 8, "page": 60 * KIB, "item": 10 * KIB}))
    });
    let sum = go(&seen, &plan(4, false), pages, &out, &budget).await;
    assert_eq!((sum.pages_ok, sum.items["cut"].0), (12, 96));
    // the node's permits cover the write, over all pages
    assert!(out.writing_peak.load(SeqCst) <= 4 && sum.items_in_flight_peak <= 4);
    // two pages with memory, one at the door
    assert!(ahead.load(SeqCst) <= 3, "{ahead:?}");
    seen.whole(&budget);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recipe_without_many_skips_the_door() {
    let r = Recipe::from_yaml("name: t\nversion: 1\nmeter: page\ninputs: [{name: page, type: text}]\noutputs: [{name: note, type: text, wire: n.note}]\nnodes:\n  - {id: n, name: test.note, inputs: {page: input.page}, outputs: {note: text}}\n").unwrap();
    let plan = check(&r, &catalogue(&Tiles(Arc::default()))).unwrap();
    let (seen, out, budget) = (Arc::default(), Rec::default(), Budget::new(KIB));
    // five times the budget, had it been asked
    let pages = stream::iter((0..5).map(|i| page(i, json!({"page": 5 * KIB}))));
    let sum = go(&seen, &plan, pages, &out, &budget).await;
    assert_eq!((sum.pages_ok, sum.waited_ms, budget.peak()), (5, 0, 0));
    assert!(sum.items.is_empty());
}

/// What reading takes is reserved before the step reads; then the page has what its work takes, more or less than that.
#[tokio::test(flavor = "multi_thread")]
async fn reading_a_document_is_reserved_first() {
    let less = json!({"n": 4, "page": 10 * KIB, "item": KIB, "reading": 80 * KIB, "read_ms": 5});
    let (sum, _, seen, budget) = one(2, 100, less).await;
    assert_eq!((sum.pages_ok, budget.peak()), (1, 81 * KIB));
    assert_eq!(seen.in_use_peak.load(SeqCst), 80 * KIB);
    let more = json!({"n": 4, "page": 60 * KIB, "item": 10 * KIB, "reading": 20 * KIB});
    let (sum, _, _, budget) = one(2, 100, more).await;
    assert_eq!((sum.pages_ok, budget.peak()), (1, 81 * KIB));
}

/// A document that the budget cannot hold while it is read is refused before that; one whose work does not fit, after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_over_the_budget_is_not_read() {
    let (sum, _, seen, budget) = one(2, 100, json!({"n": 1, "reading": 101 * KIB})).await;
    let e = &sum.pages_failed[0].1;
    assert!(
        e.contains("reading") && e.contains("101.") && e.contains("100.0 KiB"),
        "{e}"
    );
    assert!(seen.asked.lock().unwrap().is_empty() && budget.peak() == 0);
    let (sum, _, seen, _) = one(
        2,
        100,
        json!({"n": 1, "reading": 10 * KIB, "page": 200 * KIB}),
    )
    .await;
    assert!(
        sum.pages_failed[0].1.contains("the page needs 200."),
        "{sum:?}"
    );
    assert_eq!(seen.asked.lock().unwrap().len(), 1);
    // the step itself refuses, or panics, at either point
    for (broken, says, asked) in [
        ("refused", "not read", 0),
        ("reading", "of page p1 panicked: boom", 0),
        ("needs", "of page p1 panicked: boom", 1),
    ] {
        let (sum, _, seen, _) =
            one(2, 100, json!({"n": 1, "reading": KIB, "broken": broken})).await;
        assert!(sum.pages_failed[0].1.contains(says), "{sum:?}");
        assert_eq!(seen.asked.lock().unwrap().len(), asked);
    }
}

/// Runs whose pages each hold a first part and want more, beside a run that asks for nearly everything at once: without an order among them they would wait
/// for each other for ever.
#[tokio::test(flavor = "multi_thread")]
async fn first_and_second_reservations_never_block_each_other() {
    let budget = Budget::new(100 * KIB);
    let seen: Vec<_> = (0..4).map(|_| Arc::<Seen>::default()).collect();
    let pages = |run: usize| {
        stream::iter(0..12).map(move |i| {
            page(i, match run {
                // plain pages, as from a step that reads nothing beforehand
                3 => json!({"n": 2, "page": 80 * KIB, "item": 5 * KIB, "ms": 1}),
                _ => json!({"n": 2, "page": 60 * KIB, "item": 10 * KIB, "ms": 1, "reading": (30 + 10 * (i % 3)) * KIB, "read_ms": 2}),
            })
        })
    };
    let (plan, out) = (plan(2, false), [(); 4].map(|()| Rec::default()));
    let runs = (0..4).map(|r| go(&seen[r], &plan, pages(r), &out[r], &budget));
    let all = tokio::time::timeout(Duration::from_secs(20), futures::future::join_all(runs));
    for sum in all.await.expect("the runs block each other") {
        assert_eq!(sum.pages_ok, 12, "{sum:?}");
    }
    assert!(seen.iter().all(|s| s.reading_peak.load(SeqCst) <= 1));
    assert!(budget.reserved() == 0 && budget.peak() <= budget.total());
}

/// Dropped while a document is read: its memory stays reserved until the thread is done, and the next run waits for that, not for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_dropped_while_reading_gives_it_back() {
    let (seen, budget, plan) = (
        Arc::<Seen>::default(),
        Budget::new(100 * KIB),
        plan(2, false),
    );
    let doc = || {
        stream::iter([page(
            "p1",
            json!({"n": 1, "page": 60 * KIB, "reading": 80 * KIB, "read_ms": 400}),
        )])
    };
    let out = Rec::default();
    tokio::select! {
        sum = go(&seen, &plan, doc(), &out, &budget) => panic!("not dropped: {sum:?}"),
        () = async {
            while seen.reading.load(SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        } => {}
    }
    assert_eq!(seen.reading.load(SeqCst), 1);
    assert_eq!(budget.reserved(), 81 * KIB);
    let next = tokio::time::timeout(
        Duration::from_secs(5),
        go(&seen, &plan, doc(), &out, &budget),
    );
    assert_eq!(next.await.expect("the lock is free").pages_ok, 1);
    assert_eq!(seen.reading_peak.load(SeqCst), 1);
    seen.whole(&budget);
}

/// `test.tiles` for a page document, which says when it is dropped how much is reserved then. Reading it takes 30 KiB, the work `page` bytes.
struct Reader {
    seen: Arc<Seen>,
    budget: Arc<Budget>,
    page: u64,
    panics: bool,
}

struct Doc(Arc<Seen>, Arc<Budget>);
impl AnyTsdo for Doc {
    fn to_json(&self) -> Result<Vec<u8>, String> {
        unreachable!()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
impl Drop for Doc {
    fn drop(&mut self) {
        self.0.left_with.lock().unwrap().push(self.1.reserved());
    }
}

impl TransformSet for Reader {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        Tiles(self.seen.clone()).signatures()
    }
    fn many(&self, name: &str) -> BTreeSet<String> {
        Tiles(self.seen.clone()).many(name)
    }
    fn reading(&self, _: &str, ins: &Ports, _: &Json) -> Result<u64, String> {
        // told by name and content, without reading it
        let Some(Value::Tsdo(d)) = ins.get("page") else {
            panic!("no document")
        };
        assert_eq!((d.name(), &d.bytes()[..]), ("p1.tsdo.json", &b"{}"[..]));
        Ok(30 * KIB)
    }
    fn needs(&self, _: &str, ins: &Ports, _: &Json) -> Result<Needs, String> {
        let Some(Value::Tsdo(d)) = ins.get("page") else {
            panic!("no document")
        };
        let (seen, budget) = (self.seen.clone(), self.budget.clone());
        d.page(|_, _| Ok(Arc::new(Doc(seen, budget))))?;
        self.seen.asked.lock().unwrap().push("p1".into());
        self.seen.gate();
        assert!(!self.panics, "boom");
        Ok(Needs {
            page: self.page,
            items: vec![],
        })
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

/// One page document through a run of `Reader`.
async fn read(
    seen: &Arc<Seen>,
    budget: &Arc<Budget>,
    page: u64,
    panics: bool,
    timeout: Duration,
) -> RunSummary {
    let doc = TsdoDoc::from_file("p1.tsdo.json".into(), Bytes::from_static(b"{}"));
    let input = PageInput {
        id: "p1".into(),
        inputs: [("page".to_string(), Value::Tsdo(Arc::new(doc)))].into(),
    };
    let options = RunOptions {
        budget: budget.clone(),
        timeout,
        ..Default::default()
    };
    let set = Arc::new(Reader {
        seen: seen.clone(),
        budget: budget.clone(),
        page,
        panics,
    });
    let (plan, out, map) = (plan(2, false), Rec::default(), ServiceMap::default());
    let pages = stream::iter([input]);
    run_with(set, &plan, pages, &map, Arc::new(Null), &out, options).await
}

/// A document that was read is gone before its memory is given back: when the page is refused, when the step panics, and when the run is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_document_goes_before_its_memory() {
    for (page, panics, says) in [
        (200 * KIB, false, "the page needs 200."),
        (KIB, true, "panicked: boom"),
    ] {
        let (seen, budget) = (Arc::<Seen>::default(), Budget::new(100 * KIB));
        let sum = read(&seen, &budget, page, panics, LONG).await;
        assert!(sum.pages_failed[0].1.contains(says), "{sum:?}");
        assert_eq!(*seen.left_with.lock().unwrap(), [31 * KIB], "{says}");
        assert_eq!(budget.reserved(), 0);
    }
    // 61 KiB are in use, so the page waits for its second part
    let (seen, budget, plan, out) = (
        Arc::<Seen>::default(),
        Budget::new(100 * KIB),
        plan(2, false),
        Rec::default(),
    );
    let busy = stream::iter([page(0, json!({"n": 1, "page": 60 * KIB, "ms": 1500}))]);
    let dropped = async {
        until(|| seen.items.load(SeqCst) == 1).await;
        tokio::select! {
            sum = read(&seen, &budget, 80 * KIB, false, LONG) => panic!("not dropped: {sum:?}"),
            () = until(|| seen.asked.lock().unwrap().len() == 2) => {}
        }
    };
    let (sum, ()) = tokio::join!(go(&seen, &plan, busy, &out, &budget), dropped);
    assert_eq!(sum.pages_ok, 1);
    assert_eq!(*seen.left_with.lock().unwrap(), [92 * KIB]);
    seen.whole(&budget);
}

/// The same for a thread that is still reading when its page has run out of time or its run was dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_reader_frees_its_document_before_its_memory() {
    for dropped in [false, true] {
        let (seen, budget) = (Arc::<Seen>::default(), Budget::new(100 * KIB));
        seen.shut.store(true, SeqCst);
        let read_it = || !seen.asked.lock().unwrap().is_empty();
        if dropped {
            tokio::select! {
                sum = read(&seen, &budget, KIB, false, LONG) => panic!("not dropped: {sum:?}"),
                () = until(read_it) => {}
            }
        } else {
            let sum = read(&seen, &budget, KIB, false, Duration::from_millis(50)).await;
            assert!(sum.pages_failed[0].1.contains("longer than"), "{sum:?}");
            until(read_it).await;
        }
        assert_eq!(budget.reserved(), 31 * KIB);
        seen.shut.store(false, SeqCst);
        until(|| budget.reserved() == 0 && !seen.left_with.lock().unwrap().is_empty()).await;
        assert_eq!(*seen.left_with.lock().unwrap(), [31 * KIB], "{dropped}");
    }
}

/// More than any step of a test takes, also on a busy machine.
const LONG: Duration = Duration::from_secs(20);

async fn until(so: impl Fn() -> bool) {
    while !so() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// While one run reads a slow document, a page of another run that reads none and fits starts and ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_document_does_not_hold_up_a_page_that_fits() {
    let (slow, seen, budget) = (
        Arc::<Seen>::default(),
        Arc::<Seen>::default(),
        Budget::new(100 * KIB),
    );
    let (plan, out) = (plan(2, false), Rec::default());
    slow.shut.store(true, SeqCst);
    let doc = stream::iter([page(0, json!({"n": 1, "reading": 50 * KIB, "gate": true}))]);
    let other = async {
        until(|| slow.reading.load(SeqCst) == 1).await;
        let small = stream::iter([page(1, json!({"n": 1, "page": KIB}))]);
        let sum = go(&seen, &plan, small, &out, &budget).await;
        let reading = slow.reading.load(SeqCst);
        slow.shut.store(false, SeqCst);
        (sum, reading)
    };
    let (first, (sum, reading)) = tokio::join!(go(&slow, &plan, doc, &out, &budget), other);
    assert_eq!((first.pages_ok, sum.pages_ok, reading), (1, 1, 1));
    seen.whole(&budget);
}

/// A document that takes too long fails its page and lets the next be read; its memory stays reserved until its thread is done.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_is_read_for_so_long_and_no_longer() {
    let (seen, budget, out) = (
        Arc::<Seen>::default(),
        Budget::new(100 * KIB),
        Rec::default(),
    );
    let mut plan = plan(2, false);
    plan.nodes[0].timeout_secs = Some(2);
    seen.shut.store(true, SeqCst);
    let doc = |id, gate| page(id, json!({"n": 1, "reading": 40 * KIB, "gate": gate}));
    let pages = stream::iter([doc(0, true), doc(1, false)]);
    let sum = go(&seen, &plan, pages, &out, &budget).await;
    assert_eq!(sum.pages_ok, 1, "{sum:?}");
    let e = &sum.pages_failed[0].1;
    assert!(e.contains("reading") && e.contains("longer than 2s"), "{e}");
    assert_eq!(seen.reading.load(SeqCst), 1);
    assert_eq!(budget.reserved(), 41 * KIB);
    seen.shut.store(false, SeqCst);
    seen.whole_soon(&budget).await;
}

/// A run that nobody polls gets its turn and cannot use it. Pages that fit and read no document pass it by; the others wait until it is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_nobody_polls_holds_up_only_those_that_need_a_turn() {
    let (seen, budget) = (Arc::<Seen>::default(), Budget::new(100 * KIB));
    let (plan, out) = (plan(2, false), Rec::default());
    let doc = || stream::iter([page(0, json!({"n": 1, "reading": 50 * KIB, "gate": true}))]);
    seen.shut.store(true, SeqCst);
    let mut left = Box::pin(go(&seen, &plan, doc(), &out, &budget));
    let first = async {
        until(|| seen.reading.load(SeqCst) == 1).await;
        // in the queue behind the first, which reads until the gate opens, and then never polled again
        let short = Duration::from_millis(500);
        assert!(tokio::time::timeout(short, &mut left).await.is_err());
        seen.shut.store(false, SeqCst);
    };
    tokio::join!(go(&seen, &plan, doc(), &out, &budget), first);
    let small = stream::iter([page(1, json!({"n": 1, "page": KIB}))]);
    let small = go(&seen, &plan, small, &out, &budget);
    let small = tokio::time::timeout(LONG, small).await;
    assert_eq!(small.expect("it needs no turn").pages_ok, 1);
    let mut next = Box::pin(go(&seen, &plan, doc(), &out, &budget));
    let short = Duration::from_millis(100);
    assert!(tokio::time::timeout(short, &mut next).await.is_err());
    drop(left);
    let next = tokio::time::timeout(LONG, next).await;
    assert_eq!(next.expect("the turn is free").pages_ok, 1);
    seen.whole(&budget);
}
