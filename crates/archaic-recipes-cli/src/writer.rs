//! Writes a page's outputs so that a kill at any moment loses nothing: neither a result, nor a file that is somebody else's.
use crate::{pairs, store};
use archaic_recipes_core::{PortDecl, PortType};
use archaic_recipes_run::{FILE_TYPES, OutputWriter, Value, safe_name};
use bytes::Bytes;
use futures::future::BoxFuture;
use opendal::{ErrorKind, Operator};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Error, Result as IoResult};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// The folder of the records of pages that are being written (see `Record`).
pub const OPEN: &str = ".archaic-open";
/// More names than any page has, counting what is left of an earlier try.
const MAX_NAMES: usize = 20_000;

/// Names, and for each the fingerprints of the contents a run may have given it; none where only the name was known.
type Files = BTreeMap<String, Vec<String>>;

/// What one run says it writes for one page, stored before the first of these files. It names a file only if nothing was there, or if an earlier record or a
/// page's list proves that a run made it. So whoever finds it later may replace exactly these files.
struct Record {
    run: String,
    /// The file that marks the page as done for the recipe of that run. None if it was there already when the record was stored, or if the record passes on
    /// files of another recipe, which may have the same marker: then its presence proves nothing, and the page is done only when the record is gone.
    marker: Option<String>,
    files: Files,
    /// Names that another recipe writes and this one does not. They are passed on, so that recipe still knows its files; this one never acts on them.
    others: Files,
}

impl Record {
    fn to_bytes(&self, page: &str) -> Vec<u8> {
        let all: Files = self
            .files
            .clone()
            .into_iter()
            .chain(self.others.clone())
            .collect();
        json!({"run": self.run, "page": page, "marker": self.marker, "files": all})
            .to_string()
            .into_bytes()
    }

    /// None when it is damaged or another page's. `mine` tells the names this recipe may act on.
    fn read(b: &[u8], page: &str, mine: impl Fn(&str) -> bool) -> Option<Record> {
        let v: Json = serde_json::from_slice(b).ok()?;
        let files = v["files"].as_object()?;
        if v["page"] != page || files.len() > MAX_NAMES {
            return None;
        }
        let prints = |v: &Json| -> Option<Vec<String>> {
            let all = v.as_array()?.iter();
            all.map(|p| p.as_str().map(String::from)).collect()
        };
        let all = files
            .iter()
            .filter_map(|(n, p)| Some((n.clone(), prints(p)?)));
        let (files, others) = all.partition(|(n, _)| mine(n));
        Some(Record {
            run: v["run"].as_str()?.into(),
            marker: v["marker"].as_str().map(String::from),
            files,
            others,
        })
    }
}

/// Tells one content from another: the length and FNV-1a.
fn fingerprint(b: &[u8]) -> String {
    let hash = b.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{}-{hash:016x}", b.len())
}

/// A page whose record is stored.
struct Page {
    files: Files,
    /// Files of an earlier try that this one replaces.
    had: Vec<String>,
    /// Files of an earlier try that this one does not write again.
    leftovers: Vec<String>,
    wrote: Vec<String>,
    others: Files,
    /// Files of the page were there before. If it fails they are gone, and another recipe's marker may still say that it is done: so the record stays.
    was_there: bool,
}

/// Writes each output as `<pid>.<output>.<extension>`: `alto.xml` (the output `alto`, without its name), `txt`, `tsdo.json`, `jsonl` for the list of a `files`
/// output and for any JSON value that is a list (one element per line), else `json`. The output `source` is not written. The files of a `files` output go
/// into the page's folder as they are made. What marks a page as done is written last (see `marker`).
///
/// A file that is there and that no record or list proves to be a run's is never overwritten or deleted, unless the same bytes are written or `--force` is
/// given; an input of the run not even then.
pub struct Writer {
    out: Operator,
    /// The recipe's outputs that have a wire.
    outputs: Vec<PortDecl>,
    /// This run, as its records name it.
    run: String,
    /// The pages whose image the reader cut off (`truncated_pages` of the summary); see `note_truncated`.
    pub truncated: Mutex<Vec<String>>,
    /// Keys of the run's input files that lie in `--out`.
    pub inputs: std::sync::OnceLock<HashSet<String>>,
    pages: Mutex<HashMap<String, Page>>,
    /// The `.jsonl` files that were in `--out` at the start.
    lists: std::sync::OnceLock<BTreeSet<String>>,
    /// The records that were in `--out` at the start.
    open: std::sync::OnceLock<HashSet<String>>,
    /// Unfinished pages of earlier runs that this one took over.
    pub taken_over: AtomicUsize,
    /// The fingerprint of a composed recipe (see `composition` in the CLI): each page of it says in `<page>.composition.json` with which one it was made.
    stamp: Option<String>,
    /// The pages with their marker that `done` did not take because their stamp is another or none.
    stale: Mutex<Vec<String>>,
}

/// What follows the page id in the names an output may get.
pub fn suffixes(o: &PortDecl) -> Vec<String> {
    let n = &o.name;
    match (n.as_str(), o.ty) {
        ("alto", _) => vec![".alto.xml".into()],
        ("source", _) => vec![],
        (_, PortType::Files) => vec![format!(".{n}.jsonl")],
        (_, PortType::Text) => vec![format!(".{n}.txt")],
        (_, PortType::Tsdo) => vec![format!(".{n}.tsdo.json")],
        // its name has the file's own extension, which only the file knows: this is the note that names it, written after it, which is what `--force` and a
        // second try take away with it, and nothing else of this output (see `named_by_note`)
        (_, PortType::File) => vec![format!(".{n}.file.json")],
        _ => vec![format!(".{n}.json"), format!(".{n}.jsonl")],
    }
}

/// `<folder>/<one name>.png`, as every file we make: a path or `..` never passes.
fn in_folder(file: &str, folder: &str) -> bool {
    let name = file.strip_prefix(folder).and_then(|n| n.strip_prefix('/'));
    let stem = name.and_then(|n| n.strip_suffix(".png"));
    stem.is_some_and(|s| !s.is_empty() && !s.starts_with('.') && !s.contains(['/', '\\']))
}

fn record_name(pid: &str) -> String {
    format!("{OPEN}/{}.open", safe_name(pid))
}

fn failed(e: opendal::Error) -> Error {
    Error::other(store::err(e))
}

impl OutputWriter for Writer {
    fn write<'a>(
        &'a self,
        pid: &'a str,
        outputs: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, IoResult<()>> {
        Box::pin(async move {
            let r = self.write_all(pid, outputs).await;
            if r.is_err() {
                self.take_back(pid).await;
            }
            self.pages.lock().unwrap().remove(pid);
            r
        })
    }

    fn begin_files<'a>(&'a self, pid: &'a str, names: &'a [String]) -> BoxFuture<'a, IoResult<()>> {
        Box::pin(async move {
            let own = self.names(pid);
            let plan = names.iter().chain(&own).map(|n| (n.clone(), None));
            self.begin(pid, plan.collect()).await
        })
    }

    fn write_file<'a>(
        &'a self,
        pid: &'a str,
        name: &'a str,
        body: Bytes,
    ) -> BoxFuture<'a, IoResult<()>> {
        Box::pin(self.put(pid, name, body.into(), "Remove it or choose another --out"))
    }

    /// By what was written, not by the planned names: one of those may be the user's own file, the reason why the page failed.
    fn discard<'a>(&'a self, pid: &'a str, _names: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(self.take_back(pid))
    }
}

impl Writer {
    pub fn new(out: Operator, outputs: &[PortDecl]) -> Self {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        Writer {
            out,
            outputs: outputs
                .iter()
                .filter(|o| o.wire.is_some())
                .cloned()
                .collect(),
            run: format!("{}-{}", now.map_or(0, |d| d.as_nanos()), std::process::id()),
            truncated: Mutex::default(),
            inputs: Default::default(),
            pages: Mutex::default(),
            lists: Default::default(),
            open: Default::default(),
            taken_over: AtomicUsize::new(0),
            stamp: None,
            stale: Mutex::default(),
        }
    }

    /// For the pages of a composed recipe: each is done only with a stamp of this fingerprint, and writes one.
    pub fn stamped(mut self, fingerprint: &str) -> Self {
        self.stamp = Some(fingerprint.to_string());
        self
    }

    fn stamp_name(pid: &str) -> String {
        format!("{pid}.composition.json")
    }

    /// Whether the page's `<page>.composition.json` is what this tool writes, a record with a fingerprint and nothing else, and not somebody's file of that name.
    /// A file that is not there, or is not ours, is false; a read that fails is an error, and nothing is taken for what it is not.
    async fn our_stamp(&self, pid: &str) -> IoResult<bool> {
        let Some(b) = store::read_of(&self.out, &Self::stamp_name(pid)).await? else {
            return Ok(false);
        };
        let said: Option<Json> = serde_json::from_slice(&b).ok();
        Ok(said
            .and_then(|s| s.as_object().cloned())
            .is_some_and(|m| m.len() == 1 && m.get("fingerprint").is_some_and(Json::is_string)))
    }

    /// The pages that were finished with another composition or none: they are not done, and a run says so before it touches them.
    pub fn stale(&self) -> Vec<String> {
        let mut all = self.stale.lock().unwrap().clone();
        all.sort();
        all
    }

    pub fn has(&self, output: &str) -> bool {
        self.outputs.iter().any(|o| o.name == output)
    }

    pub fn has_files(&self) -> bool {
        self.outputs.iter().any(|o| o.ty == PortType::Files)
    }

    /// The output that marks a page as done: `alto`, else the last `files`, `text` or `tsdo` output; without either no page is ever done.
    pub fn marker(&self) -> Option<&PortDecl> {
        let alto = self.outputs.iter().find(|o| o.name == "alto");
        let marks = [PortType::Files, PortType::Text, PortType::Tsdo];
        alto.or(self.outputs.iter().rfind(|o| marks.contains(&o.ty)))
    }

    /// The outputs in the order they are written, the marker last.
    fn in_order(&self) -> impl Iterator<Item = &PortDecl> {
        let marker = self.marker();
        let others = self.outputs.iter().filter(move |o| Some(*o) != marker);
        others.chain(marker)
    }

    /// Every file `write` may leave for `pid`, in the order they are written.
    pub fn names(&self, pid: &str) -> Vec<String> {
        let all = self.in_order().flat_map(suffixes);
        let own = self.stamp.iter().map(|_| Self::stamp_name(pid));
        own.chain(all.map(|s| format!("{pid}{s}"))).collect()
    }

    /// Every name a run with these pages writes or may delete, by its key (`pairs::same_file_key`): the outputs, the folder of each page that has files, the
    /// summary and the records.
    pub fn all_names<'a>(&self, pages: impl Iterator<Item = &'a str>) -> HashMap<String, String> {
        let of = |pid| {
            let folder = self.has_files().then(|| safe_name(pid));
            self.names(pid).into_iter().chain(folder)
        };
        pages
            .flat_map(of)
            .chain(["summary.json".to_string(), OPEN.to_string()])
            .map(|n| (pairs::same_file_key(&n), n))
            .collect()
    }

    /// Whether a page needs a record. One that writes a single file, its marker, does not: either the file is there or it is not. Unless another recipe left
    /// the page unfinished: its record takes the marker for its own, so it has to be replaced by one that does not.
    fn needs_record(&self, pid: &str) -> bool {
        let files = self.outputs.iter().filter(|o| o.name != "source").count();
        let left = self.open.get().is_some_and(|o| Self::is_open(o, pid));
        self.has_files() || self.marker().is_none() || files > 1 || left
    }

    /// The pages that are done by their files: the marker is there, and the list of every `files` output. A recipe with other outputs may have taken a list away
    /// and does not know this one's marker.
    pub async fn done(&self) -> Result<HashSet<String>, String> {
        let names: HashSet<String> = store::names(&self.out).await?.into_iter().collect();
        let lists = names.iter().filter(|n| n.ends_with(".jsonl")).cloned();
        let _ = self.lists.set(lists.collect());
        let Some(marker) = self.marker().and_then(|m| suffixes(m).pop()) else {
            return Ok(HashSet::new());
        };
        let lists: Vec<_> = self.lists_of("");
        let whole = |p: &&str| lists.iter().all(|l| names.contains(&format!("{p}{l}")));
        let pages = names
            .iter()
            .filter_map(|n| n.strip_suffix(&marker))
            .filter(whole);
        let marked: Vec<String> = pages.map(String::from).collect();
        let Some(stamp) = &self.stamp else {
            // pages that a composed run finished carry its stamp: this recipe, written flat or otherwise, did not make them. A file of that name that is not
            // a stamp is somebody's, and says nothing.
            let mut stale = vec![];
            for p in marked
                .iter()
                .filter(|p| names.contains(&Self::stamp_name(p)))
            {
                if self.our_stamp(p).await.map_err(|e| e.to_string())? {
                    stale.push(p.clone());
                }
            }
            let fresh = marked.into_iter().filter(|p| !stale.contains(p));
            let fresh: Vec<String> = fresh.collect();
            *self.stale.lock().unwrap() = stale;
            return Ok(fresh.into_iter().collect());
        };
        // a composed recipe's page is done only if it says that it was made with this composition
        use futures::StreamExt;
        let reads = marked.into_iter().map(|p| async move {
            let b = self.out.read(&Self::stamp_name(&p)).await.ok();
            let said: Option<Json> = b.and_then(|b| serde_json::from_slice(&b.to_vec()).ok());
            let same = said.is_some_and(|s| s["fingerprint"] == stamp.as_str());
            (p, same)
        });
        let all: Vec<(String, bool)> = futures::stream::iter(reads)
            .buffer_unordered(16)
            .collect()
            .await;
        *self.stale.lock().unwrap() = all
            .iter()
            .filter(|(_, s)| !s)
            .map(|(p, _)| p.clone())
            .collect();
        Ok(all
            .into_iter()
            .filter(|(_, s)| *s)
            .map(|(p, _)| p)
            .collect())
    }

    /// The names of the page's lists, one per `files` output.
    fn lists_of(&self, pid: &str) -> Vec<String> {
        let files = self.outputs.iter().filter(|o| o.ty == PortType::Files);
        files
            .flat_map(suffixes)
            .map(|s| format!("{pid}{s}"))
            .collect()
    }

    /// Before the first page: takes from `done` the pages that a record says are not finished, though their marker is there: a run with other outputs, or a
    /// second try, was killed while it replaced their files. A record that only was not deleted yet is. Gives the names of the records.
    pub async fn tidy(&self, done: &mut HashSet<String>) -> Result<HashSet<String>, String> {
        let mut open = HashSet::new();
        for n in store::names_in(&self.out, OPEN).await? {
            // `.part`: an upload that a kill cut off
            if n.ends_with(".part") {
                store::delete(&self.out, &n)
                    .await
                    .map_err(|e| e.to_string())?;
            } else {
                open.insert(n);
            }
        }
        let doubtful: Vec<_> = done
            .iter()
            .filter(|p| Self::is_open(&open, p))
            .cloned()
            .collect();
        for pid in doubtful {
            let finished = match self.record(&pid).await.map_err(|e| e.to_string())? {
                // the marker was not there when this was stored, and it is written last: all the files are whole, also those that this recipe does not have
                Some(r) if r.marker.as_ref().is_some_and(|m| self.marks(&pid, m)) => {
                    store::delete(&self.out, &record_name(&pid))
                        .await
                        .map_err(|e| e.to_string())?;
                    true
                }
                // about files that this recipe does not have
                Some(r) => r.files.is_empty(),
                None => false,
            };
            if !finished {
                done.remove(&pid);
            }
        }
        let _ = self.open.set(open.clone());
        Ok(open)
    }

    /// The page is finished: its record goes, or keeps only what another recipe has to know.
    async fn close(&self, pid: &str, others: Files) -> IoResult<()> {
        let name = record_name(pid);
        if others.is_empty() {
            return store::delete(&self.out, &name).await;
        }
        let record = Record {
            run: self.run.clone(),
            marker: None,
            files: Files::new(),
            others,
        };
        store::put(&self.out, &name, record.to_bytes(pid)).await
    }

    pub fn is_open(open: &HashSet<String>, pid: &str) -> bool {
        open.contains(&record_name(pid))
    }

    async fn record(&self, pid: &str) -> IoResult<Option<Record>> {
        let name = record_name(pid);
        let b = match self.out.read(&name).await {
            Ok(b) => b.to_vec(),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(failed(e)),
        };
        let (names, folder) = (self.names(pid), safe_name(pid));
        let r = Record::read(&b, pid, |n| {
            names.iter().any(|x| x == n)
                || self.is_file_of_output(pid, n)
                || (self.has_files() && in_folder(n, &folder))
        });
        if r.is_none() {
            eprintln!("{pid}: {name} cannot be read, so the files it may name are left alone");
        }
        Ok(r)
    }

    /// The files of a page that a run made, as its record and its own lists prove; and the record, without them. Another list that names files in the page's
    /// folder would be wrong once they are replaced. If the record names it, a recipe with another list left it, and it goes with them. Otherwise it may be
    /// somebody's own, a corrected copy for example, and that is an error.
    async fn proven(&self, pid: &str) -> IoResult<(Files, Option<Record>)> {
        let mut record = self.record(pid).await?;
        let mut files = record
            .as_mut()
            .map(|r| std::mem::take(&mut r.files))
            .unwrap_or_default();
        let folder = safe_name(pid);
        let mut lists = self.lists_of(pid);
        if let (true, Some(all)) = (self.has_files(), self.lists.get()) {
            let start = format!("{pid}.");
            let theirs = all
                .range(start.clone()..)
                .take_while(|n| n.starts_with(&start));
            lists.extend(theirs.cloned());
        }
        for name in lists {
            let list = match self.out.read(&name).await {
                Ok(b) => b.to_vec(),
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(failed(e)),
            };
            let list = String::from_utf8_lossy(&list);
            let file = |l: &str| {
                let row = serde_json::from_str::<Json>(l).ok()?;
                row["file"].as_str().map(String::from)
            };
            let own: Vec<_> = list
                .lines()
                .filter_map(file)
                .filter(|f| in_folder(f, &folder))
                .collect();
            if !own.is_empty() {
                let recorded = |r: &mut Record| r.others.remove(&name).is_some();
                if !self.names(pid).contains(&name) && !record.as_mut().is_some_and(recorded) {
                    return Err(Error::other(format!(
                        "{name} lists files in this page's folder, and nothing shows that a run of this tool left it. Move it away or choose another --out"
                    )));
                }
                files.insert(name, vec![]);
                files.extend(own.into_iter().map(|f| (f, vec![])));
            }
        }
        if let Some(inputs) = self.inputs.get() {
            files.retain(|n, _| !inputs.contains(&pairs::same_file_key(n)));
        }
        Ok((files, record))
    }

    /// The names of `all` that exist. The page's folder is listed once, whatever the number of its files.
    async fn there(
        &self,
        pid: &str,
        all: impl Iterator<Item = &String>,
    ) -> IoResult<HashSet<String>> {
        let folder = safe_name(pid);
        let (inside, outside): (Vec<_>, Vec<_>) = all.partition(|n| n.contains('/'));
        let listed = match inside.is_empty() {
            true => vec![],
            false => store::names_in(&self.out, &folder)
                .await
                .map_err(Error::other)?,
        };
        let exact: HashSet<&String> = listed.iter().collect();
        let keys: HashSet<_> = listed.iter().map(|n| pairs::same_file_key(n)).collect();
        let mut there = HashSet::new();
        for n in inside {
            // another spelling of the name is this file on some disks only, so the disk is asked
            if exact.contains(n)
                || (keys.contains(&pairs::same_file_key(n)) && self.exists(n).await?)
            {
                there.insert(n.clone());
            }
        }
        for n in outside {
            if self.exists(n).await? {
                there.insert(n.clone());
            }
        }
        Ok(there)
    }

    async fn exists(&self, n: &str) -> IoResult<bool> {
        self.out.exists(n).await.map_err(failed)
    }

    async fn print_of(&self, n: &str) -> IoResult<String> {
        Ok(fingerprint(
            &self.out.read(n).await.map_err(failed)?.to_vec(),
        ))
    }

    /// Whether the file `n`, which is there, is the one `proven` speaks of.
    async fn is_ours(&self, proven: &Files, n: &str) -> IoResult<bool> {
        match proven.get(n) {
            None => Ok(false),
            Some(p) => Ok(p.is_empty() || p.contains(&self.print_of(n).await?)),
        }
    }

    /// Stores the page's record: the names of `plan` (each with its content's fingerprint, if known) that are free or a run's, and what an earlier try left.
    async fn begin(&self, pid: &str, plan: Vec<(String, Option<String>)>) -> IoResult<()> {
        let (proven, old) = self.proven(pid).await?;
        let open = old.is_some();
        let others = old.map(|r| r.others).unwrap_or_default();
        let there = self
            .there(pid, plan.iter().map(|p| &p.0).chain(proven.keys()))
            .await?;
        let (mut files, mut had, mut leftovers) = (Files::new(), vec![], vec![]);
        for (n, print) in &plan {
            if !there.contains(n) {
                files.insert(n.clone(), print.iter().cloned().collect());
            } else if self.is_ours(&proven, n).await? {
                let prints = match print {
                    // until it is replaced it has the old content
                    Some(p) => vec![self.print_of(n).await?, p.clone()],
                    None => vec![],
                };
                files.insert(n.clone(), prints);
                had.push(n.clone());
            }
        }
        let planned: HashSet<_> = plan.iter().map(|p| &p.0).collect();
        for (n, prints) in &proven {
            if there.contains(n) && !planned.contains(n) && self.is_ours(&proven, n).await? {
                files.insert(n.clone(), prints.clone());
                leftovers.push(n.clone());
            }
        }
        if open && self.marker().is_some() && had.len() + leftovers.len() > 0 {
            self.taken_over.fetch_add(1, SeqCst);
        }
        let own = self.names(pid);
        let own_marker = own.iter().rev().find(|n| self.marks(pid, n));
        let record = Record {
            run: self.run.clone(),
            marker: own_marker
                .filter(|m| others.is_empty() && !there.contains(*m))
                .cloned(),
            files,
            others,
        };
        store::put(&self.out, &record_name(pid), record.to_bytes(pid)).await?;
        // From here on the page is not done for anybody, whatever is replaced next: markers and lists go first.
        let lists = self.lists_of(pid);
        let speaks = |n: &&String| {
            (!own.contains(n) && !self.is_file_of_output(pid, n))
                || self.marks(pid, n)
                || lists.contains(n)
        };
        for m in had
            .iter()
            .chain(&leftovers)
            .filter(|n| !n.contains('/'))
            .filter(speaks)
        {
            store::delete(&self.out, m).await?;
        }
        if open && self.out.info().scheme() == "sftp" {
            // an upload that a kill cut off lies beside its name
            let parts = proven.keys().map(|n| format!("{n}.part")).collect();
            store::delete_all(&self.out, parts).await?;
        }
        let page = Page {
            files: record.files,
            was_there: open || had.len() + leftovers.len() > 0,
            had,
            leftovers,
            wrote: vec![],
            others: record.others,
        };
        self.pages.lock().unwrap().insert(pid.into(), page);
        Ok(())
    }

    /// Whether the page's record is still this run's. Another run on the same `--out` may have taken the page for a dead run's.
    async fn is_mine(&self, pid: &str) -> IoResult<bool> {
        let r = self.record(pid).await?;
        Ok(r.is_some_and(|r| r.run == self.run))
    }

    /// Writes a file that the record names, or one where nothing is. The same bytes are left as they are; anything else stays, and is an error with `advice`.
    async fn put(&self, pid: &str, name: &str, body: Vec<u8>, advice: &str) -> IoResult<()> {
        let recorded = match self.pages.lock().unwrap().get_mut(pid) {
            Some(p) if p.files.contains_key(name) => {
                // before the write: one that reports an error may have landed
                p.wrote.push(name.into());
                true
            }
            _ => false,
        };
        if recorded {
            return store::put(&self.out, name, body).await;
        }
        match self.out.stat(name).await {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let r = store::put(&self.out, name, body).await;
                if r.is_err() {
                    let _ = store::delete(&self.out, name).await;
                }
                r
            }
            Err(e) => Err(failed(e)),
            Ok(m) if m.is_file() && self.out.read(name).await.map_err(failed)?.to_vec() == body => {
                Ok(())
            }
            Ok(_) => Err(Error::other(format!(
                "{name} is already there with other content, and nothing shows that a run of this tool left it. {advice}"
            ))),
        }
    }

    /// Deletes what this run wrote for a page and what it found of an earlier try: the last written first, so that a list goes before the files it names, and the
    /// record at the end (see `Page::was_there`). If another run has the page now, nothing.
    async fn take_back(&self, pid: &str) {
        let Some(page) = self.pages.lock().unwrap().remove(pid) else {
            return;
        };
        let r = async {
            if !self.is_mine(pid).await? {
                return Ok(());
            }
            let (mut names, mut seen) = (vec![], HashSet::new());
            for n in page
                .wrote
                .into_iter()
                .rev()
                .chain(page.had)
                .chain(page.leftovers)
            {
                if seen.insert(n.clone()) {
                    names.push(n);
                }
            }
            // what marks the page is not among many others in one request
            if let Some(i) = names.iter().position(|n| self.marks(pid, n)) {
                store::delete(&self.out, &names.remove(i)).await?;
            }
            store::delete_all(&self.out, names).await?;
            if page.was_there {
                return Ok(());
            }
            self.close(pid, page.others).await
        };
        if let Err(e) = r.await {
            eprintln!("{pid}: its unfinished files could not be removed: {e}");
        }
        if self.has_files() {
            store::remove_empty(&self.out, &safe_name(pid)).await;
        }
    }

    fn marks(&self, pid: &str, name: &str) -> bool {
        let s = self.marker().map(suffixes).unwrap_or_default();
        s.iter().any(|s| name == format!("{pid}{s}"))
    }

    /// Whether `name` is the file of one of the page's `file` outputs, with whichever extension of the list: its name is not known before it is made.
    fn is_file_of_output(&self, pid: &str, name: &str) -> bool {
        self.outputs
            .iter()
            .filter(|o| o.ty == PortType::File)
            .any(|o| {
                let ext = name.strip_prefix(&format!("{pid}.{}.", o.name));
                ext.is_some_and(|e| FILE_TYPES.iter().any(|(t, _)| *t == e))
            })
    }

    /// The files that the notes of the page's `file` outputs name, when they are there: what an earlier run made, whatever its extension was. A name that is
    /// not this output's own, or has an extension that is not in the list, is nobody's to delete.
    async fn named_by_note(&self, pid: &str) -> IoResult<Vec<String>> {
        let mut named = vec![];
        for o in self.outputs.iter().filter(|o| o.ty == PortType::File) {
            let note = format!("{pid}.{}.file.json", o.name);
            let Ok(b) = self.out.read(&note).await else {
                continue;
            };
            let said: Option<Json> = serde_json::from_slice(&b.to_vec()).ok();
            let name = said.and_then(|s| s["file"].as_str().map(String::from));
            let own = |n: &str| {
                let ext = n.strip_prefix(&format!("{pid}.{}.", o.name));
                ext.is_some_and(|e| FILE_TYPES.iter().any(|(t, _)| *t == e))
            };
            named.extend(name.filter(|n| own(n)));
        }
        Ok(named)
    }

    /// Before `--force` reprocesses a page: drops its old outputs, and of its folder the files that its list or record names. They are recorded first, and
    /// the record stays until the page is written: other outputs may have another marker, which is still there. This recipe's marker is the first to go.
    pub async fn clear(&self, pid: &str) -> Result<(), String> {
        let r = async {
            let (mut files, old) = self.proven(pid).await?;
            files.extend(self.names(pid).into_iter().map(|n| (n, vec![])));
            files.extend(
                self.named_by_note(pid)
                    .await?
                    .into_iter()
                    .map(|n| (n, vec![])),
            );
            // a page that is made again is no longer what a composed run made
            if self.our_stamp(pid).await? {
                files.insert(Self::stamp_name(pid), vec![]);
            }
            if let Some(inputs) = self.inputs.get() {
                files.retain(|n, _| !inputs.contains(&pairs::same_file_key(n)));
            }
            let there = self.there(pid, files.keys()).await?;
            files.retain(|n, _| there.contains(n));
            if files.is_empty() {
                return Ok(());
            }
            let mut names: Vec<_> = files.keys().cloned().collect();
            if self.needs_record(pid) {
                let record = Record {
                    run: self.run.clone(),
                    // it is there, and may be another recipe's too
                    marker: None,
                    files,
                    others: old.map(|r| r.others).unwrap_or_default(),
                };
                store::put(&self.out, &record_name(pid), record.to_bytes(pid)).await?;
            }
            if let Some(i) = names.iter().position(|n| self.marks(pid, n)) {
                store::delete(&self.out, &names.remove(i)).await?;
            }
            store::delete_all(&self.out, names).await?;
            IoResult::Ok(())
        };
        r.await.map_err(|e| e.to_string())?;
        if self.has_files() {
            store::remove_empty(&self.out, &safe_name(pid)).await;
        }
        Ok(())
    }

    /// The page's outputs as files, the marker last.
    fn bodies(
        &self,
        pid: &str,
        outputs: &BTreeMap<String, Value>,
    ) -> IoResult<Vec<(String, Vec<u8>)>> {
        let mut out = vec![];
        for o in self.in_order() {
            let Some(v) = o.wire.as_ref().and_then(|w| outputs.get(&w.from)) else {
                continue;
            };
            // a file has the name of its own extension
            if let Value::File(f) = v {
                let name = format!("{pid}.{}.{}", o.name, f.ext());
                let note = json!({"file": name}).to_string().into_bytes();
                out.push((name, f.bytes().to_vec()));
                out.push((format!("{pid}.{}.file.json", o.name), note));
                continue;
            }
            // a JSON value has two names: the second is a list's
            let mut list = false;
            let body = match (o.name.as_str(), v) {
                ("source", _) => None,
                ("alto", v) => v.alto_xml().map(String::into_bytes),
                (_, Value::Text(t)) => Some(t.as_bytes().to_vec()),
                (_, Value::Tsdo(d)) => Some(d.to_json().map_err(Error::other)?),
                (_, v) => v.to_json().map(|j| match &j {
                    Json::Array(rows) => {
                        list = true;
                        let lines = rows.iter().map(|r| format!("{r}\n"));
                        lines.collect::<String>().into_bytes()
                    }
                    j => j.to_string().into_bytes(),
                }),
            };
            let all = suffixes(o);
            if let (Some(b), Some(s)) = (body, if list { all.last() } else { all.first() }) {
                out.push((format!("{pid}{s}"), b));
            }
        }
        if let Some(stamp) = &self.stamp {
            // before the marker, which is last: a page with its marker has its stamp
            let body = json!({"fingerprint": stamp}).to_string().into_bytes();
            let at = match out.last() {
                Some((n, _)) if self.marks(pid, n) => out.len() - 1,
                _ => out.len(),
            };
            out.insert(at, (Self::stamp_name(pid), body));
        }
        Ok(out)
    }

    async fn write_all(&self, pid: &str, outputs: &BTreeMap<String, Value>) -> IoResult<()> {
        let mut bodies = self.bodies(pid, outputs)?;
        // a stamp that a composed run left of an unfinished page is not this page's
        if self.stamp.is_none() && self.our_stamp(pid).await? {
            store::delete(&self.out, &Self::stamp_name(pid)).await?;
        }
        if self.needs_record(pid) && !self.pages.lock().unwrap().contains_key(pid) {
            let plan = bodies
                .iter()
                .map(|(n, b)| (n.clone(), Some(fingerprint(b))));
            self.begin(pid, plan.collect()).await?;
        }
        let advice = "Remove it, or --force replaces it and runs every page again";
        // `--force` takes a `file` output's old file only when the page's note names it: another with that name is somebody's, and stays
        let advice_of = |n: &str| match self.is_file_of_output(pid, n) {
            true => "Remove it, or choose another --out",
            false => advice,
        };
        let last = bodies.pop();
        for (n, b) in bodies {
            self.put(pid, &n, b, advice_of(&n)).await?;
        }
        if self.needs_record(pid) {
            // the page is done with the next write, so this is the last moment to see that another run has it
            if !self.is_mine(pid).await? {
                return Err(Error::other(
                    "another run on the same --out has taken this page: only one run at a time may write there",
                ));
            }
            let leftovers = self
                .pages
                .lock()
                .unwrap()
                .get(pid)
                .map(|p| p.leftovers.clone());
            store::delete_all(&self.out, leftovers.unwrap_or_default()).await?;
        }
        if let Some((n, b)) = last {
            self.put(pid, &n, b, advice_of(&n)).await?;
        }
        // without a marker the record stays: it is what proves the page's files the next time
        let page = self.pages.lock().unwrap().remove(pid);
        if let Some(page) = page
            && self.marker().is_some()
            && let Err(e) = self.close(pid, page.others).await
        {
            eprintln!("{pid}: done, but its record could not be removed: {e}");
        }
        let source = self.outputs.iter().find(|o| o.name == "source");
        if let Some(Value::PeroResult(p)) = source
            .and_then(|o| o.wire.as_ref())
            .and_then(|w| outputs.get(&w.from))
            && archaic_recipes_run::pero::PeroPage::from_value(p).is_ok_and(|p| p.truncated())
        {
            self.note_truncated(pid);
        }
        Ok(())
    }

    /// A page whose image the reader cut off, told once however many ways say it (the output `source`, a step's stats).
    pub fn note_truncated(&self, pid: &str) {
        let mut t = self.truncated.lock().unwrap();
        if !t.iter().any(|p| p == pid) {
            t.push(pid.to_string());
        }
    }

    /// One file of a page that is not run, the empty ALTO of a tiny image.
    pub async fn put_alone(&self, pid: &str, name: &str, body: Vec<u8>) -> IoResult<()> {
        self.put(pid, name, body, "Remove it, or --force replaces it")
            .await
    }
}
