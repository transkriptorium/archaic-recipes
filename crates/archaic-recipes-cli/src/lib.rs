use archaic_recipes_core::{CheckError, NodeKind, PortDecl, PortType, Recipe, RunParams, check};
use archaic_recipes_run::{
    Budget, JsonlSink, OutputWriter, PageInput, RunOptions, ServiceMap, StatsSink, TsdoDoc,
    UsageEvent, UsageSink, Value, run_with, safe_name,
};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, LocalBoxStream};
use opendal::Operator;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

mod pairs;
mod store;
#[cfg(test)]
#[path = "../tests/common/tiles.rs"]
mod tiles;
use archaic_recipes_run::TransformSet;
use pairs::Paired;
use store::put;

/// A page whose shorter side is below this is degenerate: no services, an empty ALTO page.
const MIN_PAGE_SIDE: u32 = 32;

#[derive(Parser)]
#[command(name = "archaic-recipes", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a recipe over a directory of page images, `s3://bucket/prefix`, or a local parquet shard of page images (columns image, issue_uuid, page).
    Run {
        recipe: PathBuf,
        #[arg(long)]
        input: String,
        /// Where the page documents are, for a recipe with a `tsdo` or `alto` input beside its image: a file or a folder, as `--input`. Without it they are
        /// looked for beside the images. Here plain `<page>.json` and `<page>.cbor` count too.
        #[arg(long)]
        tsdo: Option<String>,
        /// A directory or `s3://bucket/prefix`. Pages that are already done here are skipped: those with an ALTO, or, for a recipe without the output `alto`,
        /// with its last `files`, `text` or `tsdo` output.
        #[arg(long)]
        out: String,
        /// Reprocess pages that are already done. Their old outputs are replaced, and of their folders only the files their old lists name.
        #[arg(long)]
        force: bool,
        /// Needed only by a recipe that calls services.
        #[arg(long)]
        services: Option<PathBuf>,
        /// Append one JSON line per node call here.
        #[arg(long)]
        usage: Option<PathBuf>,
        /// Append one JSON line per page per transform with that transform's stats (guard and fallback counters, ...), keyed by page_id and node.
        #[arg(long)]
        stats: Option<PathBuf>,
        /// Memory the pages of a step that makes many files may need together: bytes, or a number with K, M or G. Without it, half of the machine's memory or
        /// of the container's limit.
        #[arg(long, value_parser = size)]
        memory_budget: Option<u64>,
        /// Process only the first N pages.
        #[arg(long)]
        only: Option<usize>,
        /// Total seconds one service call may take before it counts as a retryable failure.
        #[arg(long, default_value_t = 600)]
        timeout_secs: u64,
        /// A recipe parameter, `name=value` (see the recipe's `params:`); repeatable. Unknown names, wrong types and out-of-range values stop the run before any page.
        #[arg(long = "param")]
        params: Vec<String>,
    },
    /// Print the models a recipe declares (`models:`) as JSON, for a deployer to provision or verify.
    Requirements { recipe: PathBuf },
    /// Type-check a recipe against the node catalogue and the services file.
    Check {
        recipe: PathBuf,
        /// Needed only by a recipe that calls services.
        #[arg(long)]
        services: Option<PathBuf>,
        /// A recipe parameter, `name=value`; repeatable.
        #[arg(long = "param")]
        params: Vec<String>,
    },
}

/// A check error for the recipe's author.
fn say(e: &CheckError) -> String {
    match e {
        CheckError::Many { node, port, why } => format!("`{node}.{port}`: {why}"),
        CheckError::BadParams { node, path, why } => {
            format!("node `{node}`, params at `{path}`: {why}")
        }
        e => format!("{e:?}"),
    }
}

fn load(
    set: &dyn TransformSet,
    recipe: &Path,
    services: Option<&Path>,
    params: &[String],
) -> Result<(Recipe, archaic_recipes_core::Plan, ServiceMap), String> {
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
    let r = Recipe::from_yaml(&read(recipe)?).map_err(|e| e.to_string())?;
    // the declared parameters, checked before any page runs
    let r = r
        .resolve(&RunParams::from_pairs(&r, params).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let plan = check(&r, &archaic_recipes_run::catalogue(set))
        .map_err(|errs| errs.iter().map(say).collect::<Vec<_>>().join("\n"))?;
    let map = match services {
        Some(p) => ServiceMap::from_yaml(&read(p)?)?,
        None => ServiceMap::default(),
    };
    let missing: Vec<_> = r
        .nodes
        .iter()
        .filter_map(|n| match &n.kind {
            NodeKind::Service { service, .. } if !map.0.contains_key(service) => Some(format!(
                "service `{service}` (node {}) is not in the services file",
                n.id
            )),
            _ => None,
        })
        .collect();
    if !missing.is_empty() {
        return Err(missing.join("\n"));
    }
    // besides `alto` and `source`, an output must have a JSON form: it is written beside the ALTO (see `Writer`)
    use archaic_recipes_core::PortType::{Files, Json, Layout, PeroResult, Text, Tsdo};
    for o in &r.outputs {
        let reserved = ["alto", "source"].contains(&o.name.as_str());
        let new = [Files, Text, Tsdo].contains(&o.ty);
        if (reserved && new) || !(reserved || new || [Json, Layout, PeroResult].contains(&o.ty)) {
            return Err(format!(
                "recipe output `{}`: this CLI writes files, text, tsdo, json, layout and pero_result outputs, and an ALTO only as `alto`; the names `alto` and `source` are for an ALTO and its source",
                o.name
            ));
        }
    }
    Ok((r, plan, map))
}

/// Every event to each sink (none: dropped).
struct Both(Vec<Arc<dyn UsageSink>>);
impl UsageSink for Both {
    fn record(&self, ev: UsageEvent) {
        for s in &self.0 {
            s.record(ev.clone());
        }
    }
}

/// Writes a page's outputs, each as `<pid>.<output>.<extension>`: `alto.xml` (the output `alto`, without its name), `txt`, `tsdo.json`, `jsonl` for the list
/// of a `files` output and for any JSON value that is a list (one element per line), else `json`. The output `source` is not written. The files of a `files`
/// output go into the page's folder as they are made. What marks a page as done is written last (see `marker`).
///
/// Nothing of the user's is overwritten or deleted: everything is only written where nothing is, or where the same bytes are (a killed run's), and a failed page takes back only what this run wrote.
struct Writer {
    out: Operator,
    /// The recipe's outputs that have a wire.
    outputs: Vec<PortDecl>,
    truncated: Mutex<Vec<String>>,
    /// What this run wrote for the pages in flight, in order: all that a failed page takes back.
    wrote: Mutex<HashMap<String, Vec<String>>>,
}

/// What follows the page id in the names an output may get.
fn suffixes(o: &PortDecl) -> Vec<String> {
    let n = &o.name;
    match (n.as_str(), o.ty) {
        ("alto", _) => vec![".alto.xml".into()],
        ("source", _) => vec![],
        (_, PortType::Files) => vec![format!(".{n}.jsonl")],
        (_, PortType::Text) => vec![format!(".{n}.txt")],
        (_, PortType::Tsdo) => vec![format!(".{n}.tsdo.json")],
        _ => vec![format!(".{n}.json"), format!(".{n}.jsonl")],
    }
}

impl OutputWriter for Writer {
    fn write<'a>(
        &'a self,
        pid: &'a str,
        outputs: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async move {
            let r = self.write_all(pid, outputs).await;
            if r.is_err() {
                // extras written before a failed ALTO must not look like a page's results
                self.take_back(pid).await;
            }
            self.wrote.lock().unwrap().remove(pid);
            r
        })
    }

    fn write_file<'a>(
        &'a self,
        pid: &'a str,
        name: &'a str,
        body: Bytes,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(self.write_new(pid, name, body.into(), "remove it or choose another --out"))
    }

    /// By what was written, not by the planned names: one of those may be the user's own file, the reason why the page failed.
    fn discard<'a>(&'a self, pid: &'a str, _names: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(self.take_back(pid))
    }
}

impl Writer {
    fn has(&self, output: &str) -> bool {
        self.outputs.iter().any(|o| o.name == output)
    }

    fn has_files(&self) -> bool {
        self.outputs.iter().any(|o| o.ty == PortType::Files)
    }

    /// The output that marks a page as done: `alto`, else the last `files`, `text` or `tsdo` output; without either no page is ever done.
    fn marker(&self) -> Option<&PortDecl> {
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
    fn names(&self, pid: &str) -> Vec<String> {
        let all = self.in_order().flat_map(suffixes);
        all.map(|s| format!("{pid}{s}")).collect()
    }

    /// Every name a run with these pages writes or may delete, by its key (`pairs::same_file_key`): the outputs, the summary, and the folder of each page
    /// that has files.
    fn all_names<'a>(&self, pages: impl Iterator<Item = &'a str>) -> HashMap<String, String> {
        let of = |pid| {
            let folder = self.has_files().then(|| safe_name(pid));
            self.names(pid).into_iter().chain(folder)
        };
        pages
            .flat_map(of)
            .chain(["summary.json".to_string()])
            .map(|n| (pairs::same_file_key(&n), n))
            .collect()
    }

    /// Writes `name` where nothing is. The same bytes are left as they are; anything else stays too, and is an error that ends in `advice`.
    async fn write_new(
        &self,
        pid: &str,
        name: &str,
        body: Vec<u8>,
        advice: &str,
    ) -> std::io::Result<()> {
        let other = |e: String| std::io::Error::other(e);
        match self.out.stat(name).await {
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => {}
            Err(e) => return Err(other(store::err(e))),
            Ok(m) => {
                let same = m.is_file()
                    && m.content_length() == body.len() as u64
                    && self
                        .out
                        .read(name)
                        .await
                        .map_err(|e| other(store::err(e)))?
                        .to_vec()
                        == body;
                return if same {
                    Ok(())
                } else {
                    Err(other(format!(
                        "{name} is already there with other content and may not be a result: {advice}"
                    )))
                };
            }
        }
        // before the write: one that reports an error may have landed
        let note = |mut all: std::sync::MutexGuard<HashMap<String, Vec<String>>>| {
            all.entry(pid.into()).or_default().push(name.into())
        };
        note(self.wrote.lock().unwrap());
        put(&self.out, name, body).await
    }

    /// Deletes what this run wrote for a page, the last first: the list goes before the files it names.
    async fn take_back(&self, pid: &str) {
        let wrote = self.wrote.lock().unwrap().remove(pid).unwrap_or_default();
        for n in wrote.iter().rev() {
            if let Err(e) = self.out.delete(n).await {
                eprintln!("{pid}: {n} could not be removed: {}", store::err(e));
            }
        }
        if wrote.iter().any(|n| n.contains('/')) {
            store::remove_empty(&self.out, &safe_name(pid)).await;
        }
    }

    /// Before `--force` reprocesses a page: drops its old outputs, and of its folder the files its old list names. The list goes first: a run killed in between
    /// then leaves files without a list, not a page that counts as done without its files.
    async fn clear(&self, pid: &str) -> Result<(), String> {
        let folder = safe_name(pid);
        let mut files = vec![];
        for o in self.outputs.iter().filter(|o| o.ty == PortType::Files) {
            for s in suffixes(o) {
                let list = match self.out.read(&format!("{pid}{s}")).await {
                    Ok(b) => b.to_vec(),
                    Err(e) if e.kind() == opendal::ErrorKind::NotFound => continue,
                    Err(e) => return Err(store::err(e)),
                };
                let list = String::from_utf8_lossy(&list);
                files.extend(list.lines().filter_map(|l| own_file(l, &folder)));
            }
        }
        for n in self.names(pid).iter().chain(&files) {
            self.out.delete(n).await.map_err(store::err)?;
        }
        if !files.is_empty() {
            store::remove_empty(&self.out, &folder).await;
        }
        Ok(())
    }

    async fn write_all(&self, pid: &str, outputs: &BTreeMap<String, Value>) -> std::io::Result<()> {
        for o in self.in_order() {
            let Some(v) = o.wire.as_ref().and_then(|w| outputs.get(&w.from)) else {
                continue;
            };
            // a JSON value has two names: the second is a list's
            let mut list = false;
            let body = match (o.name.as_str(), v) {
                ("source", _) => None,
                ("alto", v) => v.alto_xml().map(String::into_bytes),
                (_, Value::Text(t)) => Some(t.as_bytes().to_vec()),
                (_, Value::Tsdo(d)) => Some(d.to_json().map_err(std::io::Error::other)?),
                (_, v) => v.to_json().map(|j| match &j {
                    serde_json::Value::Array(rows) => {
                        list = true;
                        let lines = rows.iter().map(|r| format!("{r}\n"));
                        lines.collect::<String>().into_bytes()
                    }
                    j => j.to_string().into_bytes(),
                }),
            };
            let all = suffixes(o);
            let (Some(body), Some(s)) = (body, if list { all.last() } else { all.first() }) else {
                continue;
            };
            let name = format!("{pid}{s}");
            self.write_new(pid, &name, body, "--force replaces it")
                .await?;
        }
        let source = self.outputs.iter().find(|o| o.name == "source");
        if let Some(Value::PeroResult(p)) = source
            .and_then(|o| o.wire.as_ref())
            .and_then(|w| outputs.get(&w.from))
            && archaic_recipes_run::pero::PeroPage::from_value(p).is_ok_and(|p| p.truncated())
        {
            self.truncated.lock().unwrap().push(pid.to_string());
        }
        Ok(())
    }
}

/// The file a line of a page's list names, if it lies in the page's folder itself.
fn own_file(line: &str, folder: &str) -> Option<String> {
    let row: serde_json::Value = serde_json::from_str(line).ok()?;
    let file = row["file"].as_str()?;
    let name = file.strip_prefix(folder)?.strip_prefix('/')?;
    // every name we give is its own safe name, so a path or `..` never is
    let stem = name.strip_suffix(".png")?;
    (!stem.is_empty() && !stem.starts_with('.') && !name.contains(['/', '\\'])).then(|| file.into())
}

/// The most memory this process has used, where the system tells.
fn process_peak() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let l = s.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    Some(l.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

/// A size as a person writes it: bytes, or with K, M or G for powers of 1024.
fn size(s: &str) -> Result<u64, String> {
    let bad = || format!("`{s}` is not a size: give bytes, or a number with K, M or G");
    let end = s.chars().last().ok_or_else(bad)?;
    let (n, unit) = match end.to_ascii_uppercase() {
        'K' => (&s[..s.len() - 1], 1 << 10),
        'M' => (&s[..s.len() - 1], 1 << 20),
        'G' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    let n: u64 = n.parse().map_err(|_| bad())?;
    n.checked_mul(unit).ok_or_else(bad)
}

fn empty_alto(pid: &str, w: u32, h: u32) -> String {
    format!(
        "<?xml version='1.0' encoding='UTF-8'?>\n<alto xmlns:xlink=\"http://www.w3.org/1999/xlink\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" \
         xmlns=\"http://www.loc.gov/standards/alto/ns-v4#\" xsi:schemaLocation=\"http://www.loc.gov/standards/alto/ns-v4# http://www.loc.gov/standards/alto/v4/alto-4-4.xsd\">\n\
         \x20 <Description>\n    <MeasurementUnit>pixel</MeasurementUnit>\n    <sourceImageInformation>\n      <fileName>{pid}</fileName>\n    </sourceImageInformation>\n  </Description>\n\
         \x20 <Layout>\n    <Page ID=\"id_{pid}\" PHYSICAL_IMG_NR=\"1\" HEIGHT=\"{h}\" WIDTH=\"{w}\"/>\n  </Layout>\n</alto>\n"
    )
}

/// Unreadable rows: (row index, error), reported in summary.json.
type Skipped = Arc<Mutex<Vec<(usize, String)>>>;
type Rows = Box<dyn Iterator<Item = (String, Vec<u8>)>>;
/// Pages that failed before they reached the runner: (page id, error).
type Failed = Arc<Mutex<Vec<(String, String)>>>;
type Pages = LocalBoxStream<'static, PageFiles>;

/// One page as read: its image, its document (file name and bytes), or both.
struct PageFiles {
    id: String,
    image: Option<Bytes>,
    partner: Option<(String, Bytes)>,
}

/// Page id `<theme>__<uuid>__p<NNNN>` as the production batch runner builds it; theme is the shard name without its `-NNNNN-of-NNNNN`.
fn parquet_pages(path: &Path, skipped: Skipped) -> Result<Rows, String> {
    use parquet::file::reader::SerializedFileReader;
    use parquet::record::Field;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("shard");
    let theme = stem.rsplitn(4, '-').last().unwrap_or(stem).to_string();
    let rd = SerializedFileReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let rows = rd.into_iter();
    // shortcut: rows are read on the executor thread, so a slow disk stalls polling; fine for shard-sized runs.
    Ok(Box::new(rows.enumerate().filter_map(move |(i, row)| {
        let row = match row {
            Ok(r) => r,
            Err(e) => {
                skipped.lock().unwrap().push((i, e.to_string()));
                return None;
            }
        };
        let (mut img, mut uuid, mut page) = (None, None, None);
        for (name, f) in row.get_column_iter() {
            match (name.as_str(), f) {
                ("image", Field::Group(g)) => {
                    for (n, v) in g.get_column_iter() {
                        if let ("bytes", Field::Bytes(b)) = (n.as_str(), v) {
                            img = Some(b.data().to_vec());
                        }
                    }
                }
                ("issue_uuid", Field::Str(s)) => uuid = Some(s.clone()),
                ("page", Field::Long(p)) => page = Some(*p),
                ("page", Field::Int(p)) => page = Some(i64::from(*p)),
                _ => {}
            }
        }
        match (img, uuid, page) {
            (Some(i), Some(u), Some(p)) => Some((format!("{theme}__{u}__p{p:04}"), i)),
            _ => {
                skipped
                    .lock()
                    .unwrap()
                    .push((i, "row lacks image, issue_uuid or page".into()));
                None
            }
        }
    })))
}

/// Where files are read: a folder or prefix, and the one file in it when only one is meant.
type Place = (Operator, Option<String>);

/// The files of `at` as names: the one that is meant, or all.
async fn listed(at: &Place) -> Result<Vec<String>, String> {
    match &at.1 {
        Some(n) => {
            at.0.stat(n).await.map_err(|_| format!("{n}: not found"))?;
            Ok(vec![n.clone()])
        }
        None => store::names(&at.0).await,
    }
}

/// The run's pages. `images` is where the recipe's image comes from, `docs` where its page document does (`plain`
/// when the user named that place for them), None for an input the recipe lacks.
async fn find_pages(
    images: Option<&Place>,
    docs: Option<(&Place, bool)>,
    alto: bool,
) -> Result<Paired, String> {
    let mut all = match images {
        None => vec![],
        Some((_, Some(n))) if !store::is_image(n) => {
            return Err(format!("{n}: not a page image (jpg, jpeg or png)"));
        }
        Some((op, None)) if docs.is_none() => store::images(op).await?,
        Some(at) => listed(at).await?,
    };
    all.sort();
    let mut imgs: Vec<_> = all.iter().filter(|n| store::is_image(n)).cloned().collect();
    let Some((at, plain)) = docs else {
        return Ok(pairs::images_only(&imgs));
    };
    let stem = |n: &str| n.rsplit_once('.').map_or(n, |(s, _)| s).to_string();
    if let Some(n) = &at.1 {
        listed(at).await?;
        if store::is_image(n) {
            return Err(format!("{n}: an image, not a page document"));
        }
        // two files named one by one belong together whatever their names
        let id = match images {
            Some((_, Some(image))) => Some(stem(image)),
            Some(_) => None,
            None => Some(pairs::document(n, true).map_or(stem(n), |(id, _)| id.into())),
        };
        if let Some(id) = id {
            let page = (id, imgs.pop(), Some(n.clone()));
            return Ok(Paired {
                pages: vec![page],
                ..Default::default()
            });
        }
    }
    // one listing serves a folder with both
    let shared = images.is_some_and(|i| {
        i.1.is_none() && at.1.is_none() && store::inside(&i.0, &at.0).as_deref() == Some("")
    });
    let mut names = if shared { all } else { listed(at).await? };
    names.retain(|n| {
        pairs::document(n, plain || images.is_none())
            .is_some_and(|(_, rank)| !alto || rank == pairs::ALTO)
    });
    if images.is_none() {
        return Ok(pairs::documents_only(&names));
    }
    let p = match images {
        // the folder's other documents have nothing to do with this page
        Some((_, Some(_))) => {
            let mut p = pairs::pair(&imgs, &names, plain)?;
            p.unpaired.retain(|n| store::is_image(n));
            p
        }
        _ => pairs::pair(&imgs, &names, plain)?,
    };
    if p.pages.is_empty() {
        let suffixes = if alto {
            ".alto.xml".into()
        } else {
            pairs::SUFFIXES.join(", ")
        };
        let more = if plain && !alto { ", .json, .cbor" } else { "" };
        let what = match images {
            Some((_, Some(image))) => format!("{image} has no page document"),
            _ => "no image has a page document".into(),
        };
        return Err(format!(
            "{what}: looked for <image name without its extension> and one of {suffixes}{more}; --tsdo names another file or folder"
        ));
    }
    Ok(p)
}

/// Keeps the run's results and its input apart. An image or document of the run whose name is among those the run writes or deletes, for any page, is an
/// error, before anything is written. Another document with such a name is most likely an earlier run's result: it is no input and not reported. `at` is where the documents or images lie, as seen from `--out` (see `store::inside`).
fn keep_apart(
    found: &mut Paired,
    w: &Writer,
    images_at: Option<String>,
    docs_at: Option<String>,
) -> Result<(), String> {
    if images_at.is_none() && docs_at.is_none() {
        return Ok(());
    }
    let written = w.all_names(found.pages.iter().map(|p| p.0.as_str()));
    let hit = |at: &Option<String>, n: &str| {
        let key = pairs::same_file_key(&format!("{}{n}", at.as_ref()?));
        // a file in a page's folder counts as the folder
        written.get(key.split_once('/').map_or(key.as_str(), |(f, _)| f))
    };
    for (_, image, doc) in &found.pages {
        for (at, n) in [(&images_at, image), (&docs_at, doc)] {
            let Some(n) = n else { continue };
            if let Some(own) = hit(at, n) {
                return Err(format!(
                    "{n} is an input of this run, and the run would write {own} over it: choose another --out"
                ));
            }
        }
    }
    found
        .unpaired
        .retain(|u| store::is_image(u) || hit(&docs_at, u).is_none());
    Ok(())
}

/// Whether a `summary.json` is one of ours.
fn is_summary(b: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(b).is_ok_and(|s| s.get("pages_ok").is_some())
}

/// What a person should see before the pages run: one pair as an example, for the names are all that was compared, then what is ignored or not run. Of
/// each kind the first 20; `summary.json` has every unpaired name.
fn notes(found: &Paired) -> Vec<String> {
    let mut out = vec![];
    if let Some((_, Some(image), Some(doc))) = found.pages.first() {
        let n = found.pages.len();
        out.push(format!(
            "{n} pages paired by name, for example {image} with {doc}"
        ));
    }
    let warnings = found
        .warnings
        .iter()
        .map(|m| format!("warning: {m}"))
        .collect();
    let unpaired = found.unpaired.iter().map(|n| {
        let lacks = if store::is_image(n) {
            "page document"
        } else {
            "image"
        };
        format!("{n}: has no {lacks}, not run")
    });
    for mut lines in [warnings, unpaired.collect::<Vec<_>>()] {
        let more = lines.len().saturating_sub(20);
        lines.truncate(20);
        out.append(&mut lines);
        if more > 0 {
            out.push(format!("and {more} more like this"));
        }
    }
    out
}

/// Reads each page's files when the runner pulls the page (a few ahead), so a slow GET never stalls pages in flight. `--force` drops a page's old results first. A page that cannot be read goes to `unread`.
fn read_pages(
    pages: Vec<(String, Option<String>, Option<String>)>,
    images: Option<Operator>,
    docs: Option<Operator>,
    force_out: Option<Arc<Writer>>,
    unread: Failed,
) -> Pages {
    stream::iter(pages)
        .map(move |(id, image, doc)| {
            let (images, docs) = (images.clone(), docs.clone());
            let (out, unread) = (force_out.clone(), unread.clone());
            async move {
                if let Some(out) = out
                    && let Err(e) = out.clear(&id).await
                {
                    eprintln!("{id}: {e}");
                }
                let read = |op: Option<Operator>, n: Option<String>| async {
                    let Some((op, n)) = op.zip(n) else {
                        return Ok(None);
                    };
                    match op.read(&n).await {
                        Ok(b) => Ok(Some((n, b.to_bytes()))),
                        Err(e) => Err(format!("{n}: {}", store::err(e))),
                    }
                };
                match futures::try_join!(read(images, image), read(docs, doc)) {
                    Ok((image, partner)) => Some(PageFiles {
                        id,
                        image: image.map(|(_, b)| b),
                        partner,
                    }),
                    Err(e) => {
                        eprintln!("failed to read {e}");
                        unread.lock().unwrap().push((id, e));
                        None
                    }
                }
            }
        })
        .buffered(4)
        .filter_map(|p| async move { p })
        .boxed_local()
}

/// Header-only size check; None when the header is unreadable (the services then decide).
fn size_of(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

enum Input {
    /// A folder or prefix, or one file in it.
    Store(Operator, Option<String>),
    Parquet(PathBuf),
}

fn open_input(spec: &str) -> Result<Input, String> {
    let remote = spec.starts_with("s3://") || spec.starts_with("sftp://");
    if !remote && !Path::new(spec).exists() {
        return Err(format!("{spec}: not found"));
    }
    // an image or a page document is a single page, read from its folder
    let name = spec.rsplit('/').next().unwrap_or(spec);
    if (store::is_image(spec) || pairs::document(name, true).is_some())
        && (remote || Path::new(spec).is_file())
    {
        let (dir, name) = spec.rsplit_once('/').unwrap_or((".", spec));
        let dir = if dir.is_empty() { "/" } else { dir };
        if dir.ends_with(":/") {
            return Err(format!(
                "{spec}: a remote file needs a bucket or host, and a key"
            ));
        }
        return Ok(Input::Store(store::open(dir, false)?, Some(name.into())));
    }
    if remote || Path::new(spec).is_dir() {
        return Ok(Input::Store(store::open(spec, false)?, None));
    }
    Ok(Input::Parquet(PathBuf::from(spec)))
}

/// `--tsdo`: a folder, or a file of any name.
fn open_docs(spec: &str) -> Result<Place, String> {
    if Path::new(spec).is_file() {
        let (dir, name) = spec.rsplit_once('/').unwrap_or((".", spec));
        let dir = if dir.is_empty() { "/" } else { dir };
        return Ok((store::open(dir, false)?, Some(name.into())));
    }
    match open_input(spec)? {
        Input::Store(op, one) => Ok((op, one)),
        Input::Parquet(_) => Err(format!("{spec}: neither a file nor a folder")),
    }
}

/// The recipe's image input and its page document input, by type; it has one of them or both, and nothing else.
fn inputs_of(r: &Recipe) -> Result<(Option<String>, Option<PortDecl>), String> {
    let (mut image, mut doc) = (None, None);
    for d in &r.inputs {
        let taken = match d.ty {
            PortType::Image => image.replace(d.name.clone()).is_some(),
            PortType::Tsdo | PortType::Alto | PortType::Doc => doc.replace(d.clone()).is_some(),
            _ => true,
        };
        if taken {
            return Err(format!(
                "recipe input `{}`: this CLI gives a recipe one `image`, one page document (`tsdo` or `alto`), or one of each",
                d.name
            ));
        }
    }
    if image.is_none() && doc.is_none() {
        return Err("the recipe has no input".into());
    }
    Ok((image, doc))
}

#[allow(clippy::too_many_arguments)]
async fn run_cmd(
    set: Arc<dyn TransformSet>,
    recipe: &Path,
    input: Input,
    tsdo: Option<Place>,
    out: Operator,
    force: bool,
    services: Option<&Path>,
    usage: Option<&Path>,
    stats: Option<&Path>,
    only: Option<usize>,
    timeout_secs: u64,
    params: &[String],
    memory_budget: Option<u64>,
) -> Result<bool, String> {
    let (r, plan, map) = load(&*set, recipe, services, params)?;
    let (image_input, doc_input) = inputs_of(&r)?;
    if tsdo.is_some() && (doc_input.is_none() || image_input.is_none()) {
        return Err(
            "--tsdo is for a recipe with an image and a page document; this one reads --input only"
                .into(),
        );
    }
    for n in r
        .nodes
        .iter()
        .filter(|n| matches!(&n.kind, NodeKind::Transform { name } if set.is_model(name)))
    {
        match n.model.as_deref() {
            None | Some("vllm") if archaic_recipes_run::transform::vllm_pool(&map).is_none() => {
                return Err(format!("{}: no `vllm` service and no VLLM_URL", n.id));
            }
            Some(m) if m != "vllm" && !map.0.contains_key(m) => {
                return Err(format!("{}: no `{m}` service for its model", n.id));
            }
            _ => {}
        }
    }
    let w = Arc::new(Writer {
        out: out.clone(),
        outputs: r
            .outputs
            .iter()
            .filter(|o| o.wire.is_some())
            .cloned()
            .collect(),
        truncated: Mutex::default(),
        wrote: Mutex::default(),
    });
    // the one name every run writes: a file of the user's stays, unless `--force`
    match out.read("summary.json").await {
        _ if force => {}
        Ok(b) if !is_summary(&b.to_vec()) => {
            return Err("summary.json in --out is not from a run: choose another --out, or --force replaces it".into());
        }
        Err(e) if e.kind() != opendal::ErrorKind::NotFound => return Err(store::err(e)),
        _ => {}
    }
    let skipped = Skipped::default();
    let earlier = match w.marker().map(suffixes) {
        Some(s) => store::done(&out, &s[0]).await?,
        None => HashSet::new(),
    };
    // the page that has a folder of files, by the folder's key: one of an earlier run, or the first of this one
    let mut folders: HashMap<String, String> = HashMap::new();
    if w.has_files() {
        let key = |id: &String| (pairs::same_file_key(&safe_name(id)), id.clone());
        folders.extend(earlier.iter().map(key));
    }
    let done = if force { HashSet::new() } else { earlier };
    let clashes = Failed::default();
    let (c, has_files) = (clashes.clone(), w.has_files());
    let mut own_folder = move |id: &String| {
        if !has_files {
            return true;
        }
        let first = folders
            .entry(pairs::same_file_key(&safe_name(id)))
            .or_insert_with(|| id.clone());
        if first != id {
            let e = format!(
                "page `{id}` has the same folder for its files as page `{first}`, which came first"
            );
            c.lock().unwrap().push((id.clone(), e));
        }
        first == id
    };
    let force_out = force.then(|| w.clone());
    let n_skipped = Arc::new(AtomicUsize::new(0));
    let limit = only.unwrap_or(usize::MAX);
    let unread = Failed::default();
    let mut unpaired = vec![];
    let pages: Pages = match input {
        Input::Store(op, one) => {
            let at = (op, one);
            let images = image_input.as_ref().map(|_| &at);
            // beside the images: in their folder, whichever image was named
            let beside = (at.0.clone(), at.1.clone().filter(|_| image_input.is_none()));
            let docs = doc_input
                .as_ref()
                .map(|_| (tsdo.as_ref().unwrap_or(&beside), tsdo.is_some()));
            let alto = doc_input.as_ref().is_some_and(|d| d.ty == PortType::Alto);
            let docs_at = docs.and_then(|(d, _)| store::inside(&out, &d.0));
            // documents alone, from the output folder: a result would be a page of the next run
            if images.is_none() && beside.1.is_none() && docs_at.as_deref() == Some("") {
                let page =
                    |n: &String| pairs::document(n, true).is_some_and(|(id, _)| id != "<page>");
                if let Some(n) = w.names("<page>").into_iter().find(page) {
                    return Err(format!(
                        "--out is the folder of the page documents, where the next run would take {n} for one of them: choose another --out"
                    ));
                }
            }
            let mut found = find_pages(images, docs, alto).await?;
            let images_at = images.and_then(|i| store::inside(&out, &i.0));
            keep_apart(&mut found, &w, images_at, docs_at)?;
            // two files named one by one are a pair because the user says so
            let named = at.1.is_some() && tsdo.as_ref().is_some_and(|t| t.1.is_some());
            for l in notes(&found).into_iter().skip(usize::from(named)) {
                eprintln!("{l}");
            }
            if force {
                let own = w.all_names(found.pages.iter().map(|p| p.0.as_str()));
                let mut old = store::names(&out).await?;
                old.retain(|n| n != "summary.json" && own.contains_key(&pairs::same_file_key(n)));
                if let Some(n) = old.first() {
                    eprintln!(
                        "--force replaces {} files in --out, for example {n}",
                        old.len()
                    );
                }
            }
            unpaired = found.unpaired;
            // pages already done are not read
            let todo = found.pages.into_iter().filter(|(id, ..)| {
                let hit = done.contains(id);
                n_skipped.fetch_add(usize::from(hit), SeqCst);
                !hit && own_folder(id)
            });
            read_pages(
                todo.take(limit).collect(),
                images.map(|a| a.0.clone()),
                docs.map(|(d, _)| d.0.clone()),
                force_out.clone(),
                unread.clone(),
            )
        }
        Input::Parquet(p) if doc_input.is_some() => {
            return Err(format!(
                "{}: a parquet shard has images only, and the recipe needs a page document",
                p.display()
            ));
        }
        Input::Parquet(p) => {
            let (n, fo) = (n_skipped.clone(), force_out.clone());
            // shortcut: a parquet row is decoded before the resume check, on the executor thread; fine for shard-sized runs.
            let rows = parquet_pages(&p, skipped.clone())?.filter(move |(id, _)| {
                let hit = done.contains(id);
                if hit {
                    n.fetch_add(1, SeqCst);
                }
                !hit && own_folder(id)
            });
            stream::iter(rows)
                .take(limit)
                .then(move |(id, b)| {
                    let fo = fo.clone();
                    async move {
                        if let Some(o) = fo
                            && let Err(e) = o.clear(&id).await
                        {
                            eprintln!("{id}: {e}");
                        }
                        PageFiles {
                            id,
                            image: Some(b.into()),
                            partner: None,
                        }
                    }
                })
                .boxed_local()
        }
    };
    let degenerate = Arc::new(Mutex::new(Vec::<String>::new()));
    let (w2, d2) = (w.clone(), degenerate.clone());
    let reads_images = image_input.is_some();
    let (image_name, doc_name) = (image_input, doc_input.as_ref().map(|d| d.name.clone()));
    let (writes_alto, reads_tsdo) = (
        w.has("alto"),
        doc_input.as_ref().is_some_and(|d| d.ty == PortType::Tsdo),
    );
    let failed = unread.clone();
    let refused = Failed::default();
    let no_room = refused.clone();
    let feed = pages.filter_map(move |PageFiles { id, image, partner }| {
        let (w2, d2, failed) = (w2.clone(), d2.clone(), failed.clone());
        let refused = no_room.clone();
        let (image_name, doc_name) = (image_name.clone(), doc_name.clone());
        async move {
            if writes_alto
                && let Some((pw, ph)) = image.as_ref().and_then(|b| size_of(b))
                && pw.min(ph) < MIN_PAGE_SIDE
            {
                let alto = empty_alto(&id, pw, ph).into();
                if let Err(e) = w2
                    .write_new(&id, &format!("{id}.alto.xml"), alto, "--force replaces it")
                    .await
                {
                    refused.lock().unwrap().push((id, e.to_string()));
                    return None;
                }
                w2.wrote.lock().unwrap().remove(&id);
                d2.lock().unwrap().push(id);
                return None;
            }
            let mut inputs = BTreeMap::new();
            if let Some((port, b)) = image_name.zip(image) {
                inputs.insert(port, Value::Image(Arc::new(b)));
            }
            if let Some((port, (name, b))) = doc_name.zip(partner) {
                let v = if reads_tsdo {
                    Value::Tsdo(Arc::new(TsdoDoc::from_file(name, b)))
                } else {
                    match String::from_utf8(b.into()) {
                        Ok(s) => Value::Alto(Arc::new(s.into())),
                        Err(e) => {
                            failed.lock().unwrap().push((id, format!("{name}: {e}")));
                            return None;
                        }
                    }
                };
                inputs.insert(port, v);
            }
            Some(PageInput { id, inputs })
        }
    });
    let mut sinks: Vec<Arc<dyn UsageSink>> = vec![];
    if let Some(p) = usage {
        sinks.push(Arc::new(
            JsonlSink::new(p).map_err(|e| format!("{}: {e}", p.display()))?,
        ));
    }
    if let Some(p) = stats {
        sinks.push(Arc::new(
            StatsSink::new(p).map_err(|e| format!("{}: {e}", p.display()))?,
        ));
    }
    let sink: Arc<dyn UsageSink> = Arc::new(Both(sinks));
    let budget = memory_budget.map_or_else(Budget::process, Budget::new);
    let mut s = run_with(
        set,
        &plan,
        feed,
        &map,
        sink,
        &*w,
        RunOptions {
            timeout: std::time::Duration::from_secs(timeout_secs),
            budget: budget.clone(),
            ..Default::default()
        },
    )
    .await;
    s.pages_failed.append(&mut refused.lock().unwrap());
    s.pages_failed.append(&mut clashes.lock().unwrap());
    // an image that cannot be read alone is skipped, as ever; half a pair is a failed page
    if doc_input.is_some() {
        s.pages_failed.append(&mut unread.lock().unwrap());
    }
    let mut summary = serde_json::json!({
        // this run only: pages_ok, degenerate_pages and pages_failed; skipped are the pages that were done before; pages_done is every page that is done now
        "pages_ok": s.pages_ok,
        "skipped": n_skipped.load(SeqCst),
        "pages_done": s.pages_ok + n_skipped.load(SeqCst) + degenerate.lock().unwrap().len(),
        "pages_failed": s.pages_failed.iter().map(|(p, e)| serde_json::json!({"page_id": p, "error": e})).collect::<Vec<_>>(),
        "degenerate_pages": *degenerate.lock().unwrap(),
        "skipped_rows": skipped.lock().unwrap().iter().map(|(r, e)| serde_json::json!({"row": r, "error": e})).collect::<Vec<_>>(),
        "truncated_pages": *w.truncated.lock().unwrap(),
        "per_node_ms": s.per_node_ms,
        // whole-document parses and serialisations in this run
        "stats": {"parses": archaic_recipes_run::tree::PARSES.load(SeqCst), "serialises": archaic_recipes_run::tree::SERIALISES.load(SeqCst)},
    });
    let mut without = String::new();
    if !s.items.is_empty() {
        let item = |(n, (d, l, f)): (&String, &(usize, usize, usize))| {
            (
                n.clone(),
                serde_json::json!({"done": d, "left_out": l, "failed": f}),
            )
        };
        summary["items"] = s
            .items
            .iter()
            .map(item)
            .collect::<serde_json::Map<_, _>>()
            .into();
        // what the steps said they need, and what the whole process used: that also holds the files of the few pages read ahead
        summary["memory"] = serde_json::json!({
            "budget_bytes": budget.total(),
            "reserved_peak_bytes": budget.peak(),
            "process_peak_bytes": process_peak(),
            "waited_ms": s.waited_ms,
            "items_in_flight_peak": s.items_in_flight_peak,
        });
        let failed: usize = s.items.values().map(|i| i.2).sum();
        if failed > 0 {
            without = format!(", {failed} items failed");
        }
    }
    if doc_input.is_some() {
        summary["unpaired"] = serde_json::json!(unpaired);
        let images = unpaired.iter().filter(|n| store::is_image(n)).count();
        if reads_images {
            without += &format!(", {images} without their page document");
        }
        if unpaired.len() > images {
            without += &format!(", {} without their image", unpaired.len() - images);
        }
    }
    put(
        &out,
        "summary.json",
        serde_json::to_vec_pretty(&summary).unwrap(),
    )
    .await
    .map_err(|e| e.to_string())?;
    eprintln!(
        "{} pages ok, {} already done, {} failed, {} degenerate, {} truncated{without}",
        s.pages_ok,
        n_skipped.load(SeqCst),
        s.pages_failed.len(),
        degenerate.lock().unwrap().len(),
        w.truncated.lock().unwrap().len()
    );
    // a run that did nothing is a success only if all there was to do is done
    let ran = s.pages_ok + degenerate.lock().unwrap().len() > 0;
    let lost = !unread.lock().unwrap().is_empty() || !skipped.lock().unwrap().is_empty();
    if s.pages_failed.is_empty() && !ran && (lost || n_skipped.load(SeqCst) == 0) {
        eprintln!("no page was run");
        return Ok(false);
    }
    Ok(s.pages_failed.is_empty())
}

/// The CLI of a host: the engine's runner over the transforms of `set`.
pub fn main_with(set: Arc<dyn TransformSet>) -> ExitCode {
    main_from(set, std::env::args_os())
}

/// `main_with` on the given arguments, the program's name first. A usage error ends the process.
pub fn main_from(
    set: Arc<dyn TransformSet>,
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let cli = Cli::parse_from(args);
    // before the runtime (and so before any thread): the SFTP host-key setup changes HOME
    if let Cmd::Run {
        input, tsdo, out, ..
    } = &cli.cmd
        && let Err(e) = store::prepare_ssh_home(&[
            (input, false),
            (tsdo.as_deref().unwrap_or(""), false),
            (out, true),
        ])
    {
        eprintln!("error: {e}");
        return ExitCode::from(2);
    }
    tokio::runtime::Runtime::new()
        .expect("tokio runtime")
        .block_on(run(set, cli))
}

async fn run(set: Arc<dyn TransformSet>, cli: Cli) -> ExitCode {
    let res = match cli.cmd {
        Cmd::Requirements { recipe } => std::fs::read_to_string(&recipe)
            .map_err(|e| format!("{}: {e}", recipe.display()))
            .and_then(|s| Recipe::from_yaml(&s).map_err(|e| e.to_string()))
            .map(|r| {
                println!("{}", serde_json::json!({"recipe": r.name, "models": r.model_requirements(), "services": r.service_requirements()}));
                true
            }),
        Cmd::Check {
            recipe,
            services,
            params,
        } => load(&*set, &recipe, services.as_deref(), &params).map(|(r, plan, map)| {
            println!(
                "ok: {} v{}, {} nodes, {} services",
                r.name,
                r.version,
                plan.nodes.len(),
                map.0.len()
            );
            true
        }),
        Cmd::Run {
            recipe,
            input,
            tsdo,
            out,
            force,
            services,
            usage,
            stats,
            only,
            timeout_secs,
            params,
            memory_budget,
        } => {
            let docs = tsdo.as_deref().map(open_docs).transpose();
            let (input, docs, out) = match (open_input(&input), docs, store::open(&out, true)) {
                (Ok(i), Ok(d), Ok(o)) => (i, d, o),
                (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => {
                    store::cleanup();
                    eprintln!("error: {e}");
                    return ExitCode::from(2);
                }
            };
            run_cmd(
                set,
                &recipe,
                input,
                docs,
                out,
                force,
                services.as_deref(),
                usage.as_deref(),
                stats.as_deref(),
                only,
                timeout_secs,
                &params,
                memory_budget,
            )
            .await
        }
    };
    store::cleanup();
    match res {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::HeaderMap, http::StatusCode, response::IntoResponse};
    use opendal::services::Memory;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    const PERO: &str = include_str!("../tests/data/sample.pero.xml");
    const RECIPE: &str = "name: t\nversion: 1\nstandalone: true\nmeter: page\ninputs:\n  - {name: pages, type: image}\noutputs:\n  - {name: alto, type: alto, wire: merge.alto}\nnodes:\n  - {id: layout, service: layout, path: /l, retries: 0, inputs: {image: input.pages}, outputs: {regions: layout}}\n  - {id: pero, service: pero, path: /p, retries: 0, inputs: {image: input.pages}, outputs: {pero: pero_result}}\n  - {id: merge, name: pero.to_doc, inputs: {pero: pero.pero}, outputs: {alto: alto}}\n";

    fn jpeg() -> Vec<u8> {
        let mut b = std::io::Cursor::new(vec![]);
        image::RgbImage::new(64, 64)
            .write_to(&mut b, image::ImageFormat::Jpeg)
            .unwrap();
        b.into_inner()
    }

    /// Serves layout and PERO; the page `bad` fails until `fixed` is set.
    async fn mock(fixed: Arc<AtomicBool>) -> String {
        let app = Router::new().fallback(move |uri: axum::http::Uri, h: HeaderMap| {
            let fixed = fixed.clone();
            async move {
                if h["x-page-id"] == "bad" && !fixed.load(SeqCst) {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                let body = if uri.path() == "/l" {
                    json!({"regions": [{"label": "text", "score": 0.5, "bbox": [1, 2, 3, 4]}, {"label": "title", "score": 0.25, "bbox": [5, 6, 7, 8]}]})
                } else {
                    json!({"alto": PERO, "W": 64, "H": 64, "ids": ["L0", "L1", "L2"], "raw": {"L0": "a", "L1": "b", "L2": "c"}})
                };
                axum::Json(body).into_response()
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        url
    }

    fn mem() -> Operator {
        Operator::new(Memory::default()).unwrap()
    }

    async fn exists(op: &Operator, n: &str) -> bool {
        op.exists(n).await.unwrap()
    }

    async fn go(
        d: &Path,
        input: &Operator,
        out: &Operator,
        force: bool,
        only: Option<String>,
    ) -> (bool, serde_json::Value) {
        let ok = run_cmd(
            std::sync::Arc::new(archaic_recipes_run::NoTransforms),
            &d.join("recipe.yaml"),
            Input::Store(input.clone(), only.clone()),
            None,
            out.clone(),
            force,
            Some(&d.join("services.yaml")),
            None,
            None,
            None,
            60,
            &[],
            None,
        )
        .await
        .unwrap();
        let s = out.read("summary.json").await.unwrap().to_vec();
        (ok, serde_json::from_slice(&s).unwrap())
    }

    /// List, upload on success only, resume, `--force`, over any output store.
    async fn scenario(tag: &str, out: Operator) {
        let d = std::env::temp_dir().join(format!("ar-s3-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let fixed = Arc::new(AtomicBool::new(false));
        let url = mock(fixed.clone()).await;
        std::fs::write(d.join("recipe.yaml"), RECIPE).unwrap();
        std::fs::write(
            d.join("services.yaml"),
            format!("layout: {url}\npero: {url}\n"),
        )
        .unwrap();
        let input = mem();
        for n in ["a.jpg", "bad.jpg", "b.png", "notes.txt", "página-ñ.jpg"] {
            input.write(n, jpeg()).await.unwrap();
        }
        let (ok, s) = go(&d, &input, &out, false, None).await;
        assert!(!ok);
        assert_eq!(
            (s["pages_ok"].clone(), s["skipped"].clone()),
            (json!(3), json!(0))
        );
        // this run writes the ALTO string as it came: no tree is parsed, and other tests share the process counters
        assert!(s["stats"]["parses"].is_u64() && s["stats"]["serialises"].is_u64());
        assert!(exists(&out, "a.alto.xml").await && exists(&out, "b.alto.xml").await);
        assert!(exists(&out, "página-ñ.alto.xml").await, "non-ASCII key");
        assert!(
            !exists(&out, "bad.alto.xml").await,
            "a failed page left an ALTO"
        );
        assert!(!exists(&out, "notes.alto.xml").await);
        fixed.store(true, SeqCst);
        let (ok, s) = go(&d, &input, &out, false, None).await;
        assert!(ok);
        assert_eq!(
            (
                s["pages_ok"].clone(),
                s["skipped"].clone(),
                s["pages_done"].clone()
            ),
            (json!(1), json!(3), json!(4))
        );
        assert!(exists(&out, "bad.alto.xml").await);
        let (_, s) = go(&d, &input, &out, true, None).await;
        assert_eq!(
            (s["pages_ok"].clone(), s["skipped"].clone()),
            (json!(4), json!(0))
        );
        // --force on a page that now fails drops its stale ALTO
        fixed.store(false, SeqCst);
        let (ok, s) = go(&d, &input, &out, true, None).await;
        assert!(!ok && s["pages_ok"] == json!(3));
        assert!(!exists(&out, "bad.alto.xml").await);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn memory_to_memory() {
        scenario("mem", mem()).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn memory_to_local_directory() {
        let dir = std::env::temp_dir().join(format!("ar-s3-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        scenario("fs", store::open(dir.to_str().unwrap(), true).unwrap()).await;
        assert!(dir.join("a.alto.xml").exists());
    }

    /// `--out` the same folder as `--input`, or a folder inside it: the listing never takes our own files, and a rerun skips everything.
    #[tokio::test(flavor = "multi_thread")]
    async fn out_may_be_the_input_folder_or_inside_it() {
        for (tag, sub) in [("same", ""), ("inside", "out")] {
            let dir = std::env::temp_dir().join(format!("ar-s3-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let url = mock(Arc::new(AtomicBool::new(true))).await;
            std::fs::write(dir.join("recipe.yaml"), RECIPE).unwrap();
            std::fs::write(
                dir.join("services.yaml"),
                format!("layout: {url}\npero: {url}\n"),
            )
            .unwrap();
            let pages = dir.join("pages");
            std::fs::create_dir_all(&pages).unwrap();
            for n in ["a.jpg", "b.png"] {
                std::fs::write(pages.join(n), jpeg()).unwrap();
            }
            let out = store::open(pages.join(sub).to_str().unwrap(), true).unwrap();
            let input = || Input::Store(store::open(pages.to_str().unwrap(), false).unwrap(), None);
            let (recipe, services) = (dir.join("recipe.yaml"), dir.join("services.yaml"));
            let go = |force| {
                run_cmd(
                    std::sync::Arc::new(archaic_recipes_run::NoTransforms),
                    &recipe,
                    input(),
                    None,
                    out.clone(),
                    force,
                    Some(&services),
                    None,
                    None,
                    None,
                    60,
                    &[],
                    None,
                )
            };
            assert!(go(false).await.unwrap());
            let s: serde_json::Value =
                serde_json::from_slice(&out.read("summary.json").await.unwrap().to_vec()).unwrap();
            assert_eq!(
                (s["pages_ok"].clone(), s["skipped"].clone()),
                (json!(2), json!(0)),
                "{tag}"
            );
            // what the run wrote is not an input page
            let names = store::images(&store::open(pages.to_str().unwrap(), false).unwrap())
                .await
                .unwrap();
            assert_eq!(names, ["a.jpg", "b.png"], "{tag}");
            assert!(go(false).await.unwrap());
            let s: serde_json::Value =
                serde_json::from_slice(&out.read("summary.json").await.unwrap().to_vec()).unwrap();
            assert_eq!(
                (s["pages_ok"].clone(), s["skipped"].clone()),
                (json!(0), json!(2)),
                "{tag}"
            );
        }
    }

    /// A page that fails leaves none of its extra outputs: not those of an earlier run under `--force`, not those written before its ALTO failed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_page_leaves_no_extra_outputs() {
        let d = std::env::temp_dir().join(format!("ar-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let fixed = Arc::new(AtomicBool::new(true));
        let url = mock(fixed.clone()).await;
        let recipe = RECIPE.replace(
            "outputs:\n  - {name: alto, type: alto, wire: merge.alto}\n",
            "outputs:\n  - {name: alto, type: alto, wire: merge.alto}\n  - {name: regions, type: layout, wire: layout.regions}\n  - {name: raw, type: pero_result, wire: pero.pero}\n",
        );
        std::fs::write(d.join("recipe.yaml"), &recipe).unwrap();
        std::fs::write(
            d.join("services.yaml"),
            format!("layout: {url}\npero: {url}\n"),
        )
        .unwrap();
        let input = mem();
        input.write("bad.jpg", jpeg()).await.unwrap();
        let out = mem();
        assert!(go(&d, &input, &out, false, None).await.0);
        assert!(exists(&out, "bad.raw.json").await && exists(&out, "bad.regions.jsonl").await);
        // --force, and the page now fails
        fixed.store(false, SeqCst);
        assert!(!go(&d, &input, &out, true, None).await.0);
        for n in ["bad.alto.xml", "bad.raw.json", "bad.regions.jsonl"] {
            assert!(!exists(&out, n).await, "{n} is stale");
        }
        // the extras are written, then the ALTO cannot be (a directory holds its name)
        fixed.store(true, SeqCst);
        let dir = d.join("out");
        std::fs::create_dir_all(dir.join("bad.alto.xml/x")).unwrap();
        let out = store::open(dir.to_str().unwrap(), true).unwrap();
        assert!(!go(&d, &input, &out, false, None).await.0);
        for n in ["bad.raw.json", "bad.regions.jsonl"] {
            assert!(!dir.join(n).exists(), "{n} left behind");
        }
    }

    /// A JSON output beside the ALTO: `<page>.<output>.jsonl` (one element per line) when its value is a list, else `<page>.<output>.json`.
    #[tokio::test(flavor = "multi_thread")]
    async fn extra_json_outputs_are_written_beside_the_alto() {
        let d = std::env::temp_dir().join(format!("ar-extra-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let url = mock(Arc::new(AtomicBool::new(true))).await;
        let recipe = RECIPE.replace(
            "outputs:\n  - {name: alto, type: alto, wire: merge.alto}\n",
            "outputs:\n  - {name: alto, type: alto, wire: merge.alto}\n  - {name: regions, type: layout, wire: layout.regions}\n  - {name: raw, type: pero_result, wire: pero.pero}\n",
        );
        std::fs::write(d.join("recipe.yaml"), &recipe).unwrap();
        std::fs::write(
            d.join("services.yaml"),
            format!("layout: {url}\npero: {url}\n"),
        )
        .unwrap();
        // `check` accepts them
        let set = archaic_recipes_run::NoTransforms;
        load(
            &set,
            &d.join("recipe.yaml"),
            Some(&d.join("services.yaml")),
            &[],
        )
        .unwrap();
        let input = mem();
        input.write("a.jpg", jpeg()).await.unwrap();
        let out = mem();
        let (ok, _) = go(&d, &input, &out, false, None).await;
        assert!(ok);
        assert!(exists(&out, "a.alto.xml").await);
        let rows = String::from_utf8(out.read("a.regions.jsonl").await.unwrap().to_vec()).unwrap();
        let rows: Vec<serde_json::Value> = rows
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["label"], "title");
        let raw: serde_json::Value =
            serde_json::from_slice(&out.read("a.raw.json").await.unwrap().to_vec()).unwrap();
        assert_eq!(raw["W"], 64);
        // an output with no JSON form is still refused
        let img = recipe.replace(
            "  - {name: raw, type: pero_result, wire: pero.pero}\n",
            "  - {name: raw, type: pero_result, wire: pero.pero}\n  - {name: page, type: image, wire: input.pages}\n",
        );
        std::fs::write(d.join("img.yaml"), img).unwrap();
        let e = load(
            &set,
            &d.join("img.yaml"),
            Some(&d.join("services.yaml")),
            &[],
        )
        .unwrap_err();
        assert!(e.contains("`page`"), "{e}");
        // nor does the name `alto` let a page document through: it would be written nowhere and the page count as done
        let doc = RECIPE
            .replace(
                "type: image}\noutputs:",
                "type: image}\n  - {name: doc, type: tsdo}\noutputs:",
            )
            .replace(
                "type: alto, wire: merge.alto",
                "type: tsdo, wire: input.doc",
            );
        std::fs::write(d.join("doc.yaml"), doc).unwrap();
        let e = load(
            &set,
            &d.join("doc.yaml"),
            Some(&d.join("services.yaml")),
            &[],
        )
        .unwrap_err();
        assert!(e.contains("`alto`") && !e.contains("besides alto"), "{e}");
    }

    #[test]
    fn a_check_error_about_many_or_params_reads_as_a_sentence() {
        let many = CheckError::Many {
            node: "a".into(),
            port: "tiles".into(),
            why: "why",
        };
        assert_eq!(say(&many), "`a.tiles`: why");
        let params = CheckError::BadParams {
            node: "a".into(),
            path: "/pad".into(),
            why: "\"3\" is not of type \"integer\"".into(),
        };
        assert_eq!(
            say(&params),
            "node `a`, params at `/pad`: \"3\" is not of type \"integer\""
        );
        assert_eq!(say(&CheckError::Cycle), "Cycle");
    }

    /// Joins a page image and its document: the ALTO names the document's file and holds its text.
    struct Join;
    struct Raw(String);
    impl archaic_recipes_run::AnyTsdo for Raw {
        fn to_json(&self) -> Result<Vec<u8>, String> {
            Err("not asked for".into())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    impl TransformSet for Join {
        fn signatures(&self) -> BTreeMap<String, archaic_recipes_core::TransformSig> {
            let sig = |ins: &[(&str, PortType)]| archaic_recipes_core::TransformSig {
                inputs: ins.iter().map(|(n, t)| (n.to_string(), *t)).collect(),
                outputs: [("alto".to_string(), PortType::Alto)].into(),
            };
            let json = |ins: &[(&str, PortType)]| archaic_recipes_core::TransformSig {
                outputs: [("raw".to_string(), PortType::Json)].into(),
                ..sig(ins)
            };
            let (image, page) = (("image", PortType::Image), ("page", PortType::Tsdo));
            [
                ("test.join".into(), sig(&[image, page])),
                ("test.doc".into(), sig(&[page])),
                ("test.alto".into(), sig(&[image, ("page", PortType::Alto)])),
                ("test.image".into(), sig(&[image])),
                ("test.raw".into(), json(&[image, page])),
                ("test.rawdoc".into(), json(&[page])),
                ("test.rawimage".into(), json(&[image])),
                (
                    "test.rawalto".into(),
                    json(&[image, ("page", PortType::Alto)]),
                ),
            ]
            .into()
        }
        fn apply(
            &self,
            name: &str,
            ins: &archaic_recipes_run::transform::Ports,
            _: &serde_json::Value,
            _: &archaic_recipes_run::transform::Deps,
            _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
        ) -> Result<archaic_recipes_run::transform::Applied, String> {
            let text = match ins.get("page") {
                Some(Value::Tsdo(d)) => {
                    let page = d.page(|name, b| {
                        Ok(Arc::new(Raw(format!(
                            "{name} {}",
                            String::from_utf8_lossy(b)
                        ))))
                    })?;
                    page.as_any().downcast_ref::<Raw>().unwrap().0.clone()
                }
                Some(v) => v.alto_xml().unwrap(),
                None => "alone".into(),
            };
            if name.starts_with("test.raw") {
                let raw = Value::Json(Arc::new(json!(text)));
                return Ok(([("raw".to_string(), raw)].into(), None, None));
            }
            let alto = Value::Alto(Arc::new(text.into()));
            Ok(([("alto".to_string(), alto)].into(), None, None))
        }
    }

    const IMAGE: &str = "{name: scan, type: image}";
    const DOC: &str = "{name: doc, type: tsdo}";

    /// A recipe of one `Join` step; `inputs` are declarations and `wires` the step's.
    fn join_recipe(name: &str, inputs: &[&str], wires: &str) -> String {
        format!(
            "name: t\nversion: 1\nmeter: page\ninputs: [{}]\noutputs: [{{name: alto, type: alto, wire: j.alto}}]\nnodes:\n  - {{id: j, name: {name}, inputs: {{{wires}}}, outputs: {{alto: alto}}}}\n",
            inputs.join(", ")
        )
    }

    fn both() -> String {
        join_recipe(
            "test.join",
            &[IMAGE, DOC],
            "image: input.scan, page: input.doc",
        )
    }

    async fn folder(files: &[&str]) -> Operator {
        let op = mem();
        for n in files {
            let body = if store::is_image(n) {
                jpeg()
            } else {
                b"doc".to_vec()
            };
            op.write(n, body).await.unwrap();
        }
        op
    }

    /// `run_cmd` without services; the summary when it ran.
    async fn join(
        recipe: &str,
        input: Place,
        tsdo: Option<Place>,
        out: &Operator,
        only: Option<usize>,
        force: bool,
    ) -> Result<(bool, serde_json::Value), String> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, SeqCst);
        let f = std::env::temp_dir().join(format!("ar-join-{}-{n}.yaml", std::process::id()));
        std::fs::write(&f, recipe).unwrap();
        let input = Input::Store(input.0, input.1);
        let out = out.clone();
        let ok = run_cmd(
            Arc::new(Join),
            &f,
            input,
            tsdo,
            out.clone(),
            force,
            None,
            None,
            None,
            only,
            60,
            &[],
            None,
        )
        .await?;
        std::fs::remove_file(&f).unwrap();
        let s = out.read("summary.json").await.unwrap().to_vec();
        Ok((ok, serde_json::from_slice(&s).unwrap()))
    }

    trait IntoPlace {
        fn into_place(self) -> Place;
    }
    impl IntoPlace for Operator {
        fn into_place(self) -> Place {
            (self, None)
        }
    }

    async fn text(op: &Operator, n: &str) -> String {
        String::from_utf8(op.read(n).await.unwrap().to_vec()).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_of_pairs_runs_and_names_what_has_no_partner() {
        let input = folder(&[
            "a.jpg",
            "b.jpg",
            "c.jpg",
            "a.tsdo.json",
            "c.alto.xml",
            "c.page.xml",
        ])
        .await;
        let out = mem();
        let (ok, s) = join(&both(), (input.clone(), None), None, &out, None, false)
            .await
            .unwrap();
        assert!(ok);
        assert_eq!(
            (&s["pages_ok"], &s["unpaired"]),
            (&json!(2), &json!(["b.jpg"]))
        );
        assert_eq!(text(&out, "a.alto.xml").await, "a.tsdo.json doc");
        assert_eq!(text(&out, "c.alto.xml").await, "c.alto.xml doc");
        // the first N pages are pairs
        let (_, s) = join(&both(), (input.clone(), None), None, &mem(), Some(1), false)
            .await
            .unwrap();
        assert_eq!(s["pages_ok"], 1);
        // resume, with the documents elsewhere under plain names
        let docs = folder(&["a.json", "b.cbor", "z.json"]).await;
        let (_, s) = join(
            &both(),
            (input, None),
            Some((docs, None)),
            &out,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!((&s["pages_ok"], &s["skipped"]), (&json!(1), &json!(1)));
        assert_eq!(s["unpaired"], json!(["c.jpg", "z.json"]));
        assert_eq!(text(&out, "b.alto.xml").await, "b.cbor doc");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_single_page_pairs_with_the_file_named_for_it() {
        let input = folder(&[
            "p0003.jpg",
            "p0003.json",
            "p0004.jpg",
            "p0004.tsdo.json",
            "other.xml",
        ])
        .await;
        let one = |n: &str| (input.clone(), Some(n.to_string()));
        for doc in ["p0003.json", "other.xml"] {
            let out = mem();
            let (ok, s) = join(&both(), one("p0003.jpg"), Some(one(doc)), &out, None, false)
                .await
                .unwrap();
            assert!(ok && s["pages_ok"] == 1);
            assert_eq!(text(&out, "p0003.alto.xml").await, format!("{doc} doc"));
        }
        // beside its image, without a word about the folder's other files
        let (_, s) = join(&both(), one("p0004.jpg"), None, &mem(), None, false)
            .await
            .unwrap();
        assert_eq!((&s["pages_ok"], &s["unpaired"]), (&json!(1), &json!([])));
        let e = join(&both(), one("p0003.jpg"), None, &mem(), None, false)
            .await
            .unwrap_err();
        assert!(
            e.contains("p0003.jpg") && pairs::SUFFIXES.iter().all(|s| e.contains(s)),
            "{e}"
        );
        // nothing pairs in the whole folder
        let input = folder(&["a.jpg", "b.tsdo.json"]).await;
        let e = join(&both(), (input, None), None, &mem(), None, false)
            .await
            .unwrap_err();
        assert!(e.contains("no image has a page document"), "{e}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_recipe_takes_documents_alone_or_as_alto() {
        let input = folder(&["a.jpg", "a.tsdo.json", "a.alto.xml", "b.json"]).await;
        let recipe = join_recipe("test.doc", &[DOC], "page: input.doc");
        let out = mem();
        let (_, s) = join(&recipe, (input.clone(), None), None, &out, None, false)
            .await
            .unwrap();
        assert_eq!(s["pages_ok"], 2);
        assert_eq!(text(&out, "a.alto.xml").await, "a.tsdo.json doc");
        let one = (input.clone(), Some("b.json".to_string()));
        assert_eq!(
            join(&recipe, one.clone(), None, &mem(), None, false)
                .await
                .unwrap()
                .1["pages_ok"],
            1
        );
        let e = join(&recipe, one.clone(), Some(one), &mem(), None, false)
            .await
            .unwrap_err();
        assert!(e.contains("--tsdo"), "{e}");
        // an `alto` input gets the ALTO though a better document is there, whatever the order of the inputs
        let alto = "{name: doc, type: alto}";
        let recipe = join_recipe(
            "test.alto",
            &[alto, IMAGE],
            "image: input.scan, page: input.doc",
        );
        let out = mem();
        let (_, s) = join(&recipe, (input, None), None, &out, None, false)
            .await
            .unwrap();
        assert_eq!(s["pages_ok"], 1);
        assert_eq!(text(&out, "a.alto.xml").await, "doc");
    }

    /// `--out` where the documents are: the run neither reads nor overwrites them as its own results.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_never_takes_its_own_output_for_a_document() {
        let dir = std::env::temp_dir().join(format!("ar-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (n, b) in [
            ("a.jpg", jpeg()),
            ("a.tsdo.json", b"doc".to_vec()),
            ("b.jpg", jpeg()),
        ] {
            std::fs::write(dir.join(n), b).unwrap();
        }
        let input = || (store::open(dir.to_str().unwrap(), false).unwrap(), None);
        // another spelling of the same folder
        let same = format!(
            "{}/../{}",
            dir.display(),
            dir.file_name().unwrap().display()
        );
        let out = store::open(&same, true).unwrap();
        for force in [false, false, true] {
            let (ok, s) = join(&both(), input(), None, &out, None, force)
                .await
                .unwrap();
            assert!(ok && s["unpaired"] == json!(["b.jpg"]), "{s}");
            assert_eq!(text(&out, "a.alto.xml").await, "a.tsdo.json doc");
        }
        // the only document of a page has the name of what the run writes for it
        out.write("b.alto.xml", "mine").await.unwrap();
        let e = join(&both(), input(), None, &out, None, true).await;
        assert!(e.unwrap_err().contains("b.alto.xml"));
        assert_eq!(text(&out, "b.alto.xml").await, "mine");
        let one = |n: &str| (input().0, Some(n.to_string()));
        let e = join(
            &both(),
            one("b.jpg"),
            Some(one("b.alto.xml")),
            &out,
            None,
            true,
        )
        .await
        .unwrap_err();
        assert!(e.contains("--out"), "{e}");
        assert_eq!(text(&out, "b.alto.xml").await, "mine");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A folder of its own on disk, as the place of input and output.
    fn shared(tag: &str, files: &[&str]) -> (PathBuf, impl Fn(Option<&str>) -> Place, Operator) {
        let dir = std::env::temp_dir().join(format!("ar-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in files {
            let body = if store::is_image(n) {
                jpeg()
            } else {
                format!("mine {n}").into_bytes()
            };
            std::fs::write(dir.join(n), body).unwrap();
        }
        let d = dir.to_str().unwrap().to_string();
        let out = store::open(&d, true).unwrap();
        let place =
            move |one: Option<&str>| (store::open(&d, false).unwrap(), one.map(String::from));
        (dir, place, out)
    }

    /// `both`, with a JSON output `raw` and no ALTO.
    fn raw() -> String {
        both()
            .replace("name: test.join", "name: test.raw")
            .replace(
                "name: alto, type: alto, wire: j.alto",
                "name: raw, type: json, wire: j.raw",
            )
            .replace("outputs: {alto: alto}", "outputs: {raw: json}")
    }

    /// Page `a` writes `a.raw.json`, which is the document of page `a.raw`: the run stops before it writes or deletes anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_stops_if_any_page_would_overwrite_an_input() {
        for doc in ["a.raw.json", "A.Raw.JSON"] {
            let image = doc.replace(".json", ".jpg").replace(".JSON", ".jpg");
            let files = ["a.jpg", "a.json", &image, doc];
            let (dir, at, out) = shared("loss", &files);
            for (images, docs) in [
                (at(None), Some(at(None))),
                (
                    folder(&["a.jpg", &image]).await.into_place(),
                    Some(at(None)),
                ),
            ] {
                for force in [false, true] {
                    let e = join(&raw(), images.clone(), docs.clone(), &out, None, force)
                        .await
                        .unwrap_err();
                    assert!(
                        e.contains(doc) && e.contains("a.raw.json") && e.contains("--out"),
                        "{e}"
                    );
                }
            }
            let mut there: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|n| n != ".archaic-tmp")
                .collect();
            there.sort();
            let mut files = files.to_vec();
            files.sort();
            assert_eq!(there, files);
            assert_eq!(text(&out, doc).await, format!("mine {doc}"));
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // the summary is one of the names
        let (dir, at, out) = shared("loss2", &["a.jpg", "summary.json"]);
        let e = join(
            &raw(),
            at(Some("a.jpg")),
            Some(at(Some("summary.json"))),
            &out,
            None,
            false,
        )
        .await;
        assert!(e.unwrap_err().contains("summary.json"));
        assert_eq!(text(&out, "summary.json").await, "mine summary.json");
        std::fs::remove_dir_all(&dir).unwrap();
        // the output folder may hold the input folder
        let (dir, at, out) = shared("loss3", &["a.jpg", "a.json", "a.raw.jpg", "a.raw.json"]);
        let up = store::open(dir.parent().unwrap().to_str().unwrap(), true).unwrap();
        assert_eq!(
            store::inside(&up, &at(None).0).unwrap(),
            format!("{}/", dir.file_name().unwrap().display())
        );
        assert_eq!(store::inside(&out, &at(None).0).as_deref(), Some(""));
        assert_eq!(store::inside(&at(None).0, &up), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Reruns where input and output are one folder: the pages stay the same, and a file that may be the user's is not overwritten without `--force`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rerun_does_not_read_its_own_results() {
        let (dir, at, out) = shared("again", &["a.jpg", "a.json", "z.raw.json"]);
        for force in [false, false, true, false] {
            let (ok, s) = join(&raw(), at(None), Some(at(None)), &out, None, force)
                .await
                .unwrap();
            assert!(ok, "{s}");
            assert_eq!(
                (&s["pages_ok"], &s["unpaired"]),
                (&json!(1), &json!(["z.raw.json"]))
            );
        }
        std::fs::write(dir.join("a.raw.json"), "\"other\"").unwrap();
        let (ok, s) = join(&raw(), at(None), Some(at(None)), &out, None, false)
            .await
            .unwrap();
        let e = s["pages_failed"][0]["error"].as_str().unwrap();
        assert!(
            !ok && e.contains("a.raw.json") && e.contains("--force"),
            "{e}"
        );
        assert_eq!(text(&out, "a.raw.json").await, "\"other\"");
        assert!(
            join(&raw(), at(None), Some(at(None)), &out, None, true)
                .await
                .unwrap()
                .0
        );
        assert_ne!(text(&out, "a.raw.json").await, "\"other\"");
        std::fs::remove_dir_all(&dir).unwrap();
        // documents alone: what the run writes could not be told from a page the next time
        let recipe = raw()
            .replace(IMAGE, "")
            .replace("[, ", "[")
            .replace("image: input.scan, ", "")
            .replace("test.raw", "test.rawdoc");
        let (dir, at, out) = shared("again2", &["a.json"]);
        let e = join(&recipe, at(None), None, &out, None, false)
            .await
            .unwrap_err();
        assert!(e.contains(".raw.json") && e.contains("--out"), "{e}");
        assert!(
            join(&recipe, at(None), None, &mem(), None, false)
                .await
                .unwrap()
                .0
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// One page or a folder, for each kind of input: a file that is there and is no input is not overwritten without `--force`, nor taken away when the page
    /// fails. With `--force` it is replaced, an input never.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_that_is_there_is_not_overwritten_unasked() {
        let alto = "{name: doc, type: alto}";
        let image = raw()
            .replace("test.raw", "test.rawimage")
            .replace(&format!(", {DOC}"), "")
            .replace(", page: input.doc", "");
        let doc = raw()
            .replace("test.raw", "test.rawdoc")
            .replace(&format!("{IMAGE}, "), "")
            .replace("image: input.scan, ", "");
        let of_alto = raw().replace(DOC, alto).replace("test.raw", "test.rawalto");
        let one = |n: &'static str| Some(Some(n));
        // recipe, --input, --tsdo
        let forms = [
            (raw(), Some("a.jpg"), one("a.json")),
            (raw(), None, one("a.json")),
            (raw(), Some("a.jpg"), Some(None)),
            (raw(), Some("a.jpg"), None),
            (of_alto, Some("a.jpg"), one("a.alto.xml")),
            (doc, Some("a.json"), None),
            (image.clone(), Some("a.jpg"), None),
            (image, None, None),
        ];
        for (i, (recipe, input, tsdo)) in forms.into_iter().enumerate() {
            let (dir, at, out) = shared(
                "there",
                &["a.jpg", "a.json", "a.tsdo.json", "a.alto.xml", "a.raw.json"],
            );
            let docs = || tsdo.map(&at);
            let (ok, s) = join(&recipe, at(input), docs(), &out, None, false)
                .await
                .unwrap();
            assert!(
                !ok && s["pages_failed"].as_array().unwrap().len() == 1,
                "{i}: {s}"
            );
            let e = s["pages_failed"][0]["error"].as_str().unwrap();
            assert!(
                e.contains("a.raw.json") && e.contains("--force"),
                "{i}: {e}"
            );
            assert_eq!(text(&out, "a.raw.json").await, "mine a.raw.json", "{i}");
            assert!(
                join(&recipe, at(input), docs(), &out, None, true)
                    .await
                    .unwrap()
                    .0,
                "{i}"
            );
            assert_ne!(text(&out, "a.raw.json").await, "mine a.raw.json", "{i}");
            for n in ["a.json", "a.tsdo.json", "a.alto.xml"] {
                assert_eq!(text(&out, n).await, format!("mine {n}"), "{i}");
            }
            // our own result is no obstacle
            assert!(
                join(&recipe, at(input), docs(), &out, None, false)
                    .await
                    .unwrap()
                    .0,
                "{i}"
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // the named document itself is what would be overwritten
        let (dir, at, out) = shared("there2", &["a.jpg", "a.raw.json"]);
        for force in [false, true] {
            let e = join(
                &raw(),
                at(Some("a.jpg")),
                Some(at(Some("a.raw.json"))),
                &out,
                None,
                force,
            )
            .await;
            assert!(e.unwrap_err().contains("--out"));
            assert_eq!(text(&out, "a.raw.json").await, "mine a.raw.json");
        }
        std::fs::remove_dir_all(&dir).unwrap();
        // a folder of its own, and a summary that is not ours
        let out = mem();
        out.write("summary.json", "{\"mine\": 1}").await.unwrap();
        let input = || async { folder(&["a.jpg", "a.tsdo.json"]).await.into_place() };
        let e = join(&raw(), input().await, None, &out, None, false)
            .await
            .unwrap_err();
        assert!(e.contains("summary.json"), "{e}");
        assert_eq!(text(&out, "summary.json").await, "{\"mine\": 1}");
        assert!(
            join(&raw(), input().await, None, &out, None, true)
                .await
                .unwrap()
                .0
        );
        assert!(
            join(&raw(), input().await, None, &out, None, false)
                .await
                .unwrap()
                .0
        );
        // the same name in capitals is another file here
        let out = mem();
        out.write("a.RAW.json", "mine").await.unwrap();
        assert!(
            join(&raw(), input().await, None, &out, None, false)
                .await
                .unwrap()
                .0
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_that_did_nothing_is_no_success() {
        // the ALTO is the input, not a result
        let alto = "{name: doc, type: alto}";
        let recipe = raw().replace(DOC, alto).replace("test.raw", "test.rawalto");
        let (dir, at, out) = shared("noalto", &["a.jpg", "a.alto.xml"]);
        for _ in 0..2 {
            let (ok, s) = join(&recipe, at(None), None, &out, None, false)
                .await
                .unwrap();
            assert!(ok);
            assert_eq!((&s["pages_ok"], &s["skipped"]), (&json!(1), &json!(0)));
        }
        std::fs::remove_dir_all(&dir).unwrap();
        // no page at all, or none that can be read
        let recipe = join_recipe("test.image", &[IMAGE], "image: input.scan");
        assert!(
            !join(
                &recipe,
                folder(&["a.txt"]).await.into_place(),
                None,
                &mem(),
                None,
                false
            )
            .await
            .unwrap()
            .0
        );
        // all done is a success
        let (input, out) = (folder(&["a.jpg"]).await.into_place(), mem());
        assert!(
            join(&recipe, input.clone(), None, &out, None, false)
                .await
                .unwrap()
                .0
        );
        let (ok, s) = join(&recipe, input, None, &out, None, false).await.unwrap();
        assert!(ok && s["skipped"] == 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn accents_pair_however_they_are_stored() {
        // one letter, or a letter and its accent, as a Mac stores it
        let (one, two) = ("p\u{e1}gina", "pa\u{301}gina");
        for (image, doc) in [(one, two), (two, one)] {
            let input = folder(&[&format!("{image}.jpg"), &format!("{doc}.TSDO.JSON")]).await;
            let out = mem();
            let (ok, s) = join(&both(), input.into_place(), None, &out, None, false)
                .await
                .unwrap();
            assert!(
                ok && s["pages_ok"] == 1 && s["unpaired"] == json!([]),
                "{s}"
            );
            // the page keeps its image's own name
            assert_eq!(
                text(&out, &format!("{image}.alto.xml")).await,
                format!("{doc}.TSDO.JSON doc")
            );
        }
        let input = folder(&[
            &format!("{one}.jpg"),
            &format!("{two}.jpg"),
            &format!("{one}.tsdo.json"),
        ])
        .await;
        let e = join(&both(), input.into_place(), None, &mem(), None, false)
            .await
            .unwrap_err();
        assert!(
            e.contains(&format!("{one}.jpg")) && e.contains(&format!("{two}.jpg")),
            "{e}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unreadable_document_is_a_failed_page_and_other_inputs_are_refused() {
        let input = folder(&["a.jpg", "b.jpg", "b.alto.xml"]).await;
        input.write("a.alto.xml", vec![0xff, 0xfe]).await.unwrap();
        let alto = "{name: doc, type: alto}";
        let recipe = join_recipe(
            "test.alto",
            &[IMAGE, alto],
            "image: input.scan, page: input.doc",
        );
        let (ok, s) = join(&recipe, (input.clone(), None), None, &mem(), None, false)
            .await
            .unwrap();
        assert!(!ok && s["pages_ok"] == 1);
        assert_eq!(s["pages_failed"][0]["page_id"], "a");
        assert!(
            s["pages_failed"][0]["error"]
                .as_str()
                .unwrap()
                .contains("a.alto.xml")
        );
        let two = join_recipe(
            "test.join",
            &[IMAGE, DOC, "{name: x, type: tsdo}"],
            "image: input.scan, page: input.doc",
        );
        let e = join(&two, (input.clone(), None), None, &mem(), None, false)
            .await
            .unwrap_err();
        assert!(e.contains("`x`"), "{e}");
        // a shard has no documents
        let f = std::env::temp_dir().join(format!("ar-shard-{}.yaml", std::process::id()));
        std::fs::write(&f, both()).unwrap();
        let shard = Input::Parquet("s.parquet".into());
        let e = run_cmd(
            Arc::new(Join),
            &f,
            shard,
            None,
            mem(),
            false,
            None,
            None,
            None,
            None,
            60,
            &[],
            None,
        )
        .await;
        assert!(e.unwrap_err().contains("parquet"));
        std::fs::remove_file(&f).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_image_recipe_needs_no_services_and_keeps_its_summary() {
        let recipe = join_recipe("test.image", &[IMAGE], "image: input.scan");
        let input = folder(&["a.jpg", "a.tsdo.json"]).await;
        let (ok, s) = join(&recipe, (input.clone(), None), None, &mem(), None, false)
            .await
            .unwrap();
        assert!(ok);
        let keys: Vec<_> = s.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "degenerate_pages",
                "pages_done",
                "pages_failed",
                "pages_ok",
                "per_node_ms",
                "skipped",
                "skipped_rows",
                "stats",
                "truncated_pages"
            ]
        );
        let doc = (input.clone(), Some("a.tsdo.json".to_string()));
        let e = join(&recipe, doc, None, &mem(), None, false)
            .await
            .unwrap_err();
        assert!(e.contains("not a page image"), "{e}");
        // a service still has to be in a services file
        let f = std::env::temp_dir().join(format!("ar-nosvc-{}.yaml", std::process::id()));
        std::fs::write(&f, RECIPE).unwrap();
        let e = load(&archaic_recipes_run::NoTransforms, &f, None, &[]).unwrap_err();
        assert!(e.contains("is not in the services file"), "{e}");
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn a_run_first_shows_a_pair_and_no_endless_list() {
        let page = |i: usize| {
            (
                format!("p{i}"),
                Some(format!("p{i}.jpg")),
                Some(format!("p{i}.json")),
            )
        };
        let found = Paired {
            pages: (1..4).map(page).collect(),
            unpaired: (0..50).map(|i| format!("x{i}.jpg")).collect(),
            warnings: vec!["w".into()],
        };
        let lines = notes(&found);
        assert_eq!(
            lines[0],
            "3 pages paired by name, for example p1.jpg with p1.json"
        );
        assert_eq!(lines[1], "warning: w");
        assert_eq!(
            (lines.len(), lines[22].as_str()),
            (23, "and 30 more like this")
        );
        assert!(notes(&pairs::images_only(&["a.jpg".into()])).is_empty());
    }

    /// Files on a store without folders.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_on_a_memory_store() {
        let (input, out) = (mem(), mem());
        input.write("p1.png", tiles::png(30, 20)).await.unwrap();
        let f = std::env::temp_dir().join(format!("ar-memfiles-{}.yaml", std::process::id()));
        std::fs::write(&f, "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: lines, type: files, wire: cut.tiles}]\nnodes:\n  - {id: cut, name: test.tiles, inputs: {image: input.image}, outputs: {tiles: image}}\n").unwrap();
        for (force, ok) in [(false, 1), (false, 0), (true, 1)] {
            let input = Input::Store(input.clone(), None);
            let ran = run_cmd(
                Arc::new(tiles::Tiles),
                &f,
                input,
                None,
                out.clone(),
                force,
                None,
                None,
                None,
                None,
                60,
                &[],
                None,
            )
            .await;
            assert!(ran.unwrap());
            let s: serde_json::Value =
                serde_json::from_slice(&out.read("summary.json").await.unwrap().to_vec()).unwrap();
            assert_eq!(s["pages_ok"], ok);
            assert_eq!(text(&out, "p1.lines.jsonl").await.lines().count(), 3);
            assert!(exists(&out, "p1/t2.png").await);
        }
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn one_file_is_read_from_its_folder() {
        for spec in ["s3://bkt/x/p1.tsdo.json", "s3://bkt/x/p1.json"] {
            assert!(matches!(open_docs(spec), Ok((_, Some(n))) if spec.ends_with(&n)));
        }
        assert!(matches!(open_docs("s3://bkt/x"), Ok((_, None))));
        let d = std::env::temp_dir().join(format!("ar-docs-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("odd.txt"), "x").unwrap();
        let spec = d.join("odd.txt");
        assert!(matches!(open_docs(spec.to_str().unwrap()), Ok((_, Some(n))) if n == "odd.txt"));
        assert!(matches!(open_docs(d.to_str().unwrap()), Ok((_, None))));
        assert!(open_docs("/no/such/dir").is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_side_setting_beats_the_plain_one() {
        let env = |k: &str| match k {
            "ARCHAIC_IN_AWS_REGION" => Some("in-1".to_string()),
            "ARCHAIC_OUT_AWS_REGION" => Some(String::new()), // empty counts as unset
            "AWS_REGION" => Some("plain-1".to_string()),
            "AWS_ENDPOINT_URL" => Some("http://plain".to_string()),
            _ => None,
        };
        assert_eq!(
            store::pick(false, "AWS_REGION", env).as_deref(),
            Some("in-1")
        );
        assert_eq!(
            store::pick(true, "AWS_REGION", env).as_deref(),
            Some("plain-1")
        );
        assert_eq!(
            store::pick(true, "AWS_ENDPOINT_URL", env).as_deref(),
            Some("http://plain")
        );
        assert_eq!(store::pick(true, "SFTP_KEY", env), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_single_image_is_one_page() {
        let out = mem();
        let d = std::env::temp_dir().join(format!("ar-s3-one-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let url = mock(Arc::new(AtomicBool::new(true))).await;
        std::fs::write(d.join("recipe.yaml"), RECIPE).unwrap();
        std::fs::write(
            d.join("services.yaml"),
            format!("layout: {url}\npero: {url}\n"),
        )
        .unwrap();
        let input = mem();
        for n in ["a.jpg", "b.jpg"] {
            input.write(n, jpeg()).await.unwrap();
        }
        let (ok, s) = go(&d, &input, &out, false, Some("b.jpg".into())).await;
        assert!(ok && s["pages_ok"] == json!(1));
        assert!(exists(&out, "b.alto.xml").await && !exists(&out, "a.alto.xml").await);
        // the spec forms
        std::fs::write(d.join("one.png"), jpeg()).unwrap();
        let spec = d.join("one.png");
        assert!(
            matches!(open_input(spec.to_str().unwrap()), Ok(Input::Store(_, Some(n))) if n == "one.png")
        );
        assert!(
            matches!(open_input("s3://bkt/x/y.JPG"), Ok(Input::Store(_, Some(n))) if n == "y.JPG")
        );
        assert!(matches!(
            open_input("s3://bkt/x"),
            Ok(Input::Store(_, None))
        ));
        assert!(open_input("s3://bkt.jpg").is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn listing_takes_images_only_and_warns_on_a_shared_page_id() {
        let op = mem();
        for n in [
            "b.PNG",
            "a.jpeg",
            "a.png",
            "c.txt",
            "d.alto.xml",
            "sub/e.jpg",
        ] {
            op.write(n, vec![1]).await.unwrap();
        }
        assert_eq!(
            store::images(&op).await.unwrap(),
            ["a.jpeg", "a.png", "b.PNG"]
        );
        assert_eq!(
            store::done(&op, ".alto.xml")
                .await
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["d"]
        );
        let pages = async |only: Option<&str>| {
            let at = (op.clone(), only.map(String::from));
            find_pages(Some(&at), None, false).await
        };
        let found = pages(None).await.unwrap();
        let ids: Vec<_> = found.pages.iter().map(|p| p.0.as_str()).collect();
        assert_eq!(ids, ["a", "b"], "a.png shares a page id with a.jpeg");
        assert_eq!(found.warnings.len(), 1);
        let e = pages(Some("zz.jpg")).await.unwrap_err();
        assert!(e.contains("not found"), "{e}");
        assert!(
            open_input("/no/such/page.jpg")
                .err()
                .unwrap()
                .contains("not found")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn local_writes_go_through_a_temp_file() {
        let dir = std::env::temp_dir().join(format!("ar-s3-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let op = store::open(dir.to_str().unwrap(), true).unwrap();
        put(&op, "p.alto.xml", b"<alto/>".to_vec()).await.unwrap();
        assert_eq!(std::fs::read(dir.join("p.alto.xml")).unwrap(), b"<alto/>");
        // the staging directory exists only if the write went through it, and it is empty again after the rename
        assert!(
            dir.join(".archaic-tmp").is_dir(),
            "the write bypassed the temp dir"
        );
        let left = std::fs::read_dir(dir.join(".archaic-tmp")).map_or(0, Iterator::count);
        assert_eq!(left, 0, "temp files left behind");
        assert_eq!(store::done(&op, ".alto.xml").await.unwrap().len(), 1);
        // an input folder is only read: no staging directory appears in it
        let input = store::open(dir.to_str().unwrap(), false).unwrap();
        store::images(&input).await.unwrap();
        let ro = std::env::temp_dir().join(format!("ar-s3-ro-{}", std::process::id()));
        std::fs::create_dir_all(&ro).unwrap();
        store::images(&store::open(ro.to_str().unwrap(), false).unwrap())
            .await
            .unwrap();
        assert!(!ro.join(".archaic-tmp").exists());
    }

    #[test]
    fn s3_url_without_bucket_is_refused() {
        assert!(store::open("s3:///x", false).is_err());
    }
}
