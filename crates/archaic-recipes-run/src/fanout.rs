//! A one-to-many step on one page: its memory first, then item by item, each written as it is made and ticked off in the page's ledger.
use crate::budget::{Budget, Reservation, size};
use crate::exec::OutputWriter;
use crate::files::{file_names, safe_name};
use crate::items::{End, Items, Ledger, Needs};
use crate::transform::{Deps, Ports, TransformSet};
use crate::value::Value;
use archaic_recipes_core::{Node, NodeKind, Plan};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use serde_json::{Map, Value as Json, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

pub(crate) const STOPPED: &str = "stopped: the page failed";

/// The one-to-many step of a run and what all its pages share.
pub(crate) struct Fan<'a> {
    /// The node's place in the plan.
    pub index: usize,
    pub node: &'a Node,
    pub name: &'a str,
    set: Arc<dyn TransformSet>,
    out: &'a dyn OutputWriter,
    budget: Arc<Budget>,
    max_items: usize,
    /// The longest a page's document may take to read: while it is read, others may wait for their turn.
    limit: Duration,
    /// The node's permits: a start or an item each hold one, over all pages.
    permits: Arc<Semaphore>,
    pub waited_ms: AtomicU64,
    going: AtomicUsize,
    pub peak: AtomicUsize,
}

/// What a step says when it is asked about a page: what it needs, or what it takes to read the document first, and the reading.
enum Ask<F> {
    Needs(Needs),
    Reading(u64, F),
}

/// A page past the door: its memory is reserved.
pub(crate) struct Admitted {
    /// The items the step announced to need memory for.
    items: usize,
    /// Those that do not fit the budget even alone, and why.
    too_big: BTreeMap<usize, String>,
    /// Items of this page made at once.
    at_once: usize,
    /// Whoever holds the page's data holds this too, a thread still busy after the run was cancelled included.
    pub hold: Arc<Reservation>,
}

/// What a page leaves for the runner, also when it fails.
#[derive(Default)]
pub(crate) struct Trace {
    /// Every file planned for the page, set before the first write.
    pub files: OnceLock<Vec<String>>,
    /// Items done, left out and failed.
    pub counts: OnceLock<(usize, usize, usize)>,
}

/// Counts an item in flight.
struct Going<'a>(&'a AtomicUsize);

impl Drop for Going<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// `f` on the blocking pool; a panic is an error that names the page.
async fn blocking<T: Send + 'static>(
    what: &str,
    page_id: &str,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(format!("{what} of page {page_id} {}", panicked(e))))
}

/// What a panic said, without the runtime's task number, which differs from run to run.
fn panicked(e: tokio::task::JoinError) -> String {
    let Ok(p) = e.try_into_panic() else {
        return "was stopped".into();
    };
    let said = p.downcast_ref::<&str>().map(|s| s.to_string());
    let said = said.or_else(|| p.downcast_ref::<String>().cloned());
    format!("panicked: {}", said.unwrap_or_default())
}

/// The page's list. An item without an end is an error: a list must account for every item. So is a page of which nothing came.
fn finish(ledger: &Ledger) -> Result<Vec<Json>, String> {
    if ledger.open() > 0 {
        return Err(format!("{} item(s) never ended", ledger.open()));
    }
    let (rows, counts) = (ledger.rows(), ledger.counts());
    if !rows.is_empty() && counts.0 + counts.1 == 0 {
        let first = rows[0]["error"].as_str().unwrap_or_default();
        return Err(format!("all {} items failed, first: {first}", rows.len()));
    }
    Ok(rows)
}

fn png(v: Value) -> Result<(Bytes, u32, u32), String> {
    let Value::Image(b) = v else {
        return Err("the step made no image".into());
    };
    let header = std::io::Cursor::new(&**b);
    let (w, h) = image::ImageReader::with_format(header, image::ImageFormat::Png)
        .into_dimensions()
        .map_err(|e| format!("the step made no PNG: {e}"))?;
    Ok(((*b).clone(), w, h))
}

impl<'a> Fan<'a> {
    /// The plan's one-to-many step, if it has one.
    pub fn of(
        plan: &'a Plan,
        set: &Arc<dyn TransformSet>,
        out: &'a dyn OutputWriter,
        budget: Arc<Budget>,
        max_items: usize,
        limit: Duration,
        permits: &BTreeMap<String, Arc<Semaphore>>,
    ) -> Option<Self> {
        plan.nodes.iter().enumerate().find_map(|(index, node)| {
            let NodeKind::Transform { name } = &node.kind else {
                return None;
            };
            let many = set.many(name);
            node.outputs.keys().any(|p| many.contains(p)).then(|| Fan {
                index,
                node,
                name,
                set: set.clone(),
                out,
                budget: budget.clone(),
                max_items,
                limit: node.timeout_secs.map_or(limit, Duration::from_secs),
                permits: permits[&node.id].clone(),
                waited_ms: 0.into(),
                going: 0.into(),
                peak: 0.into(),
            })
        })
    }

    /// The door: asks what the page needs and waits until it is free. If the step has to read a document for that, room for the reading is reserved first and
    /// then changed to what the page needs. No image is decoded before, and a page that can never fit is refused. A refused page loses its inputs. `hold` has
    /// the memory meanwhile: it must outlive the inputs, so that a dropped run frees them first.
    pub async fn admit(
        &self,
        page_id: &str,
        inputs: &mut BTreeMap<String, Value>,
        hold: &mut Option<Arc<Reservation>>,
    ) -> Result<Admitted, String> {
        let asked = self.ask(page_id, inputs, hold).await;
        if asked.is_err() {
            // a document that was read goes before its memory
            inputs.clear();
        }
        let (items, too_big, at_once) = asked?;
        Ok(Admitted {
            items,
            too_big,
            at_once,
            hold: hold.take().expect("reserved when asked"),
        })
    }

    /// Leaves the page's memory in `hold` and gives the number of its items, those that are too big, and how many are made at once.
    async fn ask(
        &self,
        page_id: &str,
        inputs: &BTreeMap<String, Value>,
        hold: &mut Option<Arc<Reservation>>,
    ) -> Result<(usize, BTreeMap<usize, String>, usize), String> {
        let ins = self
            .node
            .inputs
            .iter()
            .map(|(port, w)| {
                let v = w.from.strip_prefix("input.").and_then(|i| inputs.get(i));
                let v = v.ok_or(format!("no value on {}", w.from))?;
                Ok((port.clone(), v.clone()))
            })
            .collect::<Result<Ports, String>>()?;
        let total = self.budget.total();
        let over = |need| format!("needs {}, the memory budget is {}", size(need), size(total));
        // what the engine hands over it counts itself: the step declares only what it makes of it
        let files = inputs.values().map(Value::file_len).sum::<u64>();
        let (set, name, params) = (
            self.set.clone(),
            self.name.to_string(),
            self.node.params.clone(),
        );
        // one trip for the many steps that read nothing beforehand
        let first = blocking("the needs", page_id, move || {
            let reading = set.reading(&name, &ins, &params)?;
            if reading == 0 {
                return Ok(Ask::Needs(set.needs(&name, &ins, &params)?));
            }
            Ok(Ask::Reading(reading, move || {
                set.needs(&name, &ins, &params)
            }))
        });
        let (needs, turn) = match first.await? {
            Ask::Needs(n) => (n, None),
            Ask::Reading(reading, needs) => {
                let first = files.saturating_add(reading);
                if first > total {
                    return Err(format!("reading the page {}", over(first)));
                }
                let t = Instant::now();
                let turn = self.budget.turn().await;
                let held = Arc::new(self.budget.reserve(first).await);
                self.waited(t);
                *hold = Some(held.clone());
                // the thread holds the memory too while it reads: nothing stops it when the time is up or the run is dropped
                let read = blocking("the needs", page_id, move || {
                    // what it captured has the document, which goes before its memory
                    let read = needs;
                    let needs = read();
                    drop(read);
                    drop(held);
                    needs
                });
                let needs = tokio::time::timeout(self.limit, read).await;
                let needs = needs
                    .map_err(|_| format!("reading the page took longer than {:?}", self.limit))?;
                (needs?, Some(turn))
            }
        };
        let Needs { page, items } = needs;
        let page = page.saturating_add(files);
        if items.len() > self.max_items {
            return Err(format!(
                "{} items on the page, at most {} are allowed",
                items.len(),
                self.max_items
            ));
        }
        if page > total {
            return Err(format!("the page {}", over(page)));
        }
        let (mut fit, mut too_big) = (vec![], BTreeMap::new());
        for (place, &need) in items.iter().enumerate() {
            let with_page = page.saturating_add(need);
            if with_page > total {
                too_big.insert(place, over(with_page));
            } else {
                fit.push(need);
            }
        }
        // room for the largest items, as many as fit at once: then any others fit too
        fit.sort_unstable_by(|a, b| b.cmp(a));
        let (mut sum, mut at_once) = (page, 0);
        for need in fit.iter().take(self.node.concurrency.max(1) as usize) {
            let more = sum.saturating_add(*need);
            if more > total {
                break;
            }
            (sum, at_once) = (more, at_once + 1);
        }
        let t = Instant::now();
        match hold {
            Some(h) => {
                let h = Arc::get_mut(h).expect("the thread gave its part back");
                h.resize(sum).await;
            }
            None => {
                let got = match self.budget.try_reserve(sum) {
                    Some(got) => got,
                    None => {
                        let _turn = self.budget.turn().await;
                        self.budget.reserve(sum).await
                    }
                };
                *hold = Some(Arc::new(got));
            }
        }
        drop(turn);
        self.waited(t);
        Ok((items.len(), too_big, at_once))
    }

    fn waited(&self, since: Instant) {
        let ms = since.elapsed().as_millis() as u64;
        self.waited_ms.fetch_add(ms, SeqCst);
    }

    /// Runs the step on an admitted page; the answer is the page's list. `failed` is set when another node fails the page.
    pub async fn run(
        &self,
        page_id: &str,
        ins: Ports,
        deps: Deps,
        admitted: Admitted,
        failed: &AtomicBool,
        trace: &Trace,
    ) -> Result<Json, String> {
        let Admitted {
            items: announced,
            mut too_big,
            at_once,
            hold,
        } = admitted;
        let permit = self.permits.acquire().await.unwrap();
        if failed.load(SeqCst) {
            return Err(STOPPED.into());
        }
        let (set, name, params) = (
            self.set.clone(),
            self.name.to_string(),
            self.node.params.clone(),
        );
        let (items, list, hold) = blocking("the start", page_id, move || {
            let items = set.start(&name, &ins, &params, &deps);
            drop((ins, deps));
            let items = items?;
            let list = items.list().to_vec();
            Ok((items, list, hold))
        })
        .await?;
        drop(permit);
        if list.len() != announced {
            return Err(format!(
                "the step lists {} items and announced {announced}",
                list.len()
            ));
        }
        let folder = safe_name(page_id);
        let files = trace.files.get_or_init(|| {
            let names = file_names(&list, "png").into_iter();
            names.map(|n| format!("{folder}/{n}")).collect()
        });
        let begun = self.out.begin_files(page_id, files).await;
        begun.map_err(|e| format!("write: {e}"))?;
        let mut ledger = Ledger::new(&list);
        let mut todo = Vec::with_capacity(list.len());
        for place in 0..list.len() {
            match too_big.remove(&place) {
                Some(why) => ledger.tick(place, End::Failed(why)),
                None => todo.push(place),
            }
        }
        let mut todo = todo.into_iter();
        // set by the first failed write: what waits for a permit then does not run
        let halted = AtomicBool::new(false);
        let mut going = FuturesUnordered::new();
        let mut result = Ok(());
        loop {
            if result.is_ok() && failed.load(SeqCst) {
                result = Err(STOPPED.to_string());
            }
            while result.is_ok() && going.len() < at_once {
                let Some(place) = todo.next() else { break };
                let stop = || halted.load(SeqCst) || failed.load(SeqCst);
                let file = &files[place];
                let (items, hold) = (items.clone(), hold.clone());
                let halted = &halted;
                going.push(async move {
                    let end = self.item(page_id, items, place, file, hold, stop).await;
                    if end.is_err() {
                        halted.store(true, SeqCst);
                    }
                    (place, end)
                });
            }
            match going.next().await {
                None => break,
                Some((place, Ok(end))) => ledger.tick(place, end),
                Some((_, Err(e))) => result = result.and(Err(e)),
            }
        }
        drop(going);
        // the decoded page goes with its last item
        drop(items);
        let _ = trace.counts.set(ledger.counts());
        result?;
        let rows = finish(&ledger)?;
        Ok(Json::Array(rows))
    }

    /// One item from its permit to its file. An error fails the page.
    async fn item(
        &self,
        page_id: &str,
        items: Arc<dyn Items>,
        place: usize,
        file: &str,
        hold: Arc<Reservation>,
        stop: impl Fn() -> bool,
    ) -> Result<End, String> {
        let _permit = self.permits.acquire().await.unwrap();
        if stop() {
            return Err(STOPPED.into());
        }
        let _going = Going(&self.going);
        self.peak
            .fetch_max(self.going.fetch_add(1, SeqCst) + 1, SeqCst);
        // `hold` comes back behind the item, so a cancelled run frees the memory first and the budget second
        let made = tokio::task::spawn_blocking(move || {
            let made = items.make(place).and_then(|v| v.map(png).transpose());
            drop(items);
            (made, hold)
        })
        .await;
        let (made, _hold) = match made {
            Ok(m) => m,
            Err(e) => return Ok(End::Failed(panicked(e))),
        };
        let (body, width, height) = match made {
            Ok(Some(m)) => m,
            Ok(None) => return Ok(End::LeftOut),
            Err(e) => return Ok(End::Failed(e)),
        };
        let bytes = body.len();
        self.out
            .write_file(page_id, file, body)
            .await
            .map_err(|e| format!("write {file}: {e}"))?;
        Ok(End::Done(Map::from_iter([
            ("file".to_string(), json!(file)),
            ("width".to_string(), json!(width)),
            ("height".to_string(), json!(height)),
            ("bytes".to_string(), json!(bytes)),
        ])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::Item;

    #[test]
    fn a_list_with_an_open_item_is_an_error() {
        let item = Item {
            id: "a".into(),
            fields: Map::new(),
        };
        let mut l = Ledger::new(&[item.clone(), item]);
        l.tick(1, End::LeftOut);
        assert_eq!(finish(&l).unwrap_err(), "1 item(s) never ended");
        l.tick(0, End::LeftOut);
        assert_eq!(finish(&l).unwrap().len(), 2);
    }
}
