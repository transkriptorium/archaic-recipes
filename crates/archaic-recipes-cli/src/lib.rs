use archaic_recipes_core::{CheckError, NodeKind, PortDecl, PortType, Recipe, RunParams, check};
use archaic_recipes_run::{
    JsonlSink, OutputWriter, PageInput, ServiceMap, StatsSink, TsdoDoc, UsageEvent, UsageSink,
    Value, run_with_timeout,
};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, LocalBoxStream};
use opendal::Operator;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

mod pairs;
mod store;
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
        /// A directory or `s3://bucket/prefix`. Pages that already have an ALTO here are skipped.
        #[arg(long)]
        out: String,
        /// Reprocess pages that already have an ALTO.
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
    use archaic_recipes_core::PortType::{Files, Json, Layout, PeroResult, Tsdo};
    for o in &r.outputs {
        if ![Json, Layout, PeroResult].contains(&o.ty)
            && (!["alto", "source"].contains(&o.name.as_str()) || [Tsdo, Files].contains(&o.ty))
        {
            return Err(format!(
                "recipe output `{}`: this CLI writes json, layout and pero_result outputs only, besides an ALTO named `alto` and a `source`",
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

/// Writes `<pid>.alto.xml` (the whole page) and remembers truncated pages. Every other output but `source` goes beside it as
/// `<pid>.<output>.jsonl` (one element per line) when its JSON value is a list, else as `<pid>.<output>.json`; they are written first, since
/// the ALTO marks the page done.
struct Writer {
    out: Operator,
    /// output name -> wire
    wires: BTreeMap<String, String>,
    truncated: Mutex<Vec<String>>,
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
                if let Err(e) = self.clear(pid).await {
                    eprintln!("{pid}: {e}");
                }
            }
            r
        })
    }
}

impl Writer {
    /// Every file `write` may leave for `pid`: each extra output in either form, and the ALTO last.
    fn names(&self, pid: &str) -> Vec<String> {
        let extras = self
            .wires
            .keys()
            .filter(|n| !["alto", "source"].contains(&n.as_str()))
            .flat_map(|n| [format!("{pid}.{n}.json"), format!("{pid}.{n}.jsonl")]);
        let alto = self.wires.contains_key("alto");
        extras
            .chain(alto.then(|| format!("{pid}.alto.xml")))
            .collect()
    }

    /// Drops those files, so a page that fails leaves nothing
    /// stale: before `--force` reprocesses it, and after a failed write.
    async fn clear(&self, pid: &str) -> Result<(), String> {
        for n in self.names(pid) {
            self.out.delete(&n).await.map_err(store::err)?;
        }
        Ok(())
    }

    async fn write_all(&self, pid: &str, outputs: &BTreeMap<String, Value>) -> std::io::Result<()> {
        {
            let get = |name: &str| self.wires.get(name).and_then(|w| outputs.get(w));
            for name in self
                .wires
                .keys()
                .filter(|n| !["alto", "source"].contains(&n.as_str()))
            {
                let Some(j) = get(name).and_then(Value::to_json) else {
                    continue;
                };
                let (ext, body) = match &j {
                    serde_json::Value::Array(rows) => (
                        "jsonl",
                        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
                    ),
                    j => ("json", j.to_string()),
                };
                put(&self.out, &format!("{pid}.{name}.{ext}"), body.into_bytes()).await?;
            }
            if let Some(a) = get("alto").and_then(Value::alto_xml) {
                put(&self.out, &format!("{pid}.alto.xml"), a.into_bytes()).await?;
            }
            if let Some(Value::PeroResult(p)) = get("source")
                && archaic_recipes_run::pero::PeroPage::from_value(p).is_ok_and(|p| p.truncated())
            {
                self.truncated.lock().unwrap().push(pid.to_string());
            }
            Ok(())
        }
    }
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

/// The run's pages. `images` is where the recipe's image comes from, `docs` where its page document does (`plain` when the user named that place for them),
/// None for an input the recipe lacks. `own` tells whether this run writes a file of that name into the documents' place.
async fn find_pages(
    images: Option<&Place>,
    docs: Option<(&Place, bool)>,
    alto: bool,
    own: impl Fn(&str, &str) -> bool,
) -> Result<Paired, String> {
    let mut imgs = match images {
        None => vec![],
        Some((op, None)) => store::images(op).await?,
        Some((_, Some(n))) if !store::is_image(n) => {
            return Err(format!("{n}: not a page image (jpg, jpeg or png)"));
        }
        Some(at) => listed(at).await?,
    };
    let Some((at, plain)) = docs else {
        return Ok(pairs::images_only(&imgs));
    };
    let stem = |n: &str| n.rsplit_once('.').map_or(n, |(s, _)| s).to_string();
    let mut names = listed(at).await?;
    if let Some(n) = &at.1 {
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
            if own(&id, n) {
                return Err(format!(
                    "{n}: this run would overwrite it, choose another --out"
                ));
            }
            return Ok(Paired {
                pages: vec![(id, imgs.pop(), Some(n.clone()))],
                ..Default::default()
            });
        }
    }
    // what a run writes is never its input
    names.retain(|n| {
        let doc = pairs::document(n, plain || images.is_none());
        doc.is_some_and(|(id, _)| !own(id, n)) && (!alto || n.ends_with(".alto.xml"))
    });
    if images.is_none() {
        return Ok(pairs::documents_only(&names));
    }
    if let Some((_, Some(image))) = images {
        // the folder's other documents have nothing to do with this page
        let id = stem(image);
        names.retain(|n| pairs::document(n, plain).is_some_and(|(i, _)| i == id));
    }
    let p = pairs::pair(&imgs, &names, plain);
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
                        eprintln!("skipping {e}");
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
        wires: r
            .outputs
            .iter()
            .filter_map(|o| Some((o.name.clone(), o.wire.as_ref()?.from.clone())))
            .collect(),
        truncated: Mutex::default(),
    });
    let skipped = Skipped::default();
    let done = if force {
        HashSet::new()
    } else {
        store::done(&out).await?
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
            let same = docs.is_some_and(|(d, _)| store::same_place(&d.0, &out));
            let own = |id: &str, n: &str| same && w.names(id).iter().any(|x| x == n);
            let found = find_pages(images, docs, alto, own).await?;
            for m in &found.warnings {
                eprintln!("warning: {m}");
            }
            for n in &found.unpaired {
                let lacks = if store::is_image(n) {
                    "page document"
                } else {
                    "image"
                };
                eprintln!("{n}: has no {lacks}, not run");
            }
            unpaired = found.unpaired;
            // pages with an ALTO already are not read
            let todo = found.pages.into_iter().filter(|(id, ..)| {
                let hit = done.contains(id);
                n_skipped.fetch_add(usize::from(hit), SeqCst);
                !hit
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
                !hit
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
    let (image_name, doc_name) = (image_input, doc_input.as_ref().map(|d| d.name.clone()));
    let (writes_alto, reads_tsdo) = (
        w.wires.contains_key("alto"),
        doc_input.as_ref().is_some_and(|d| d.ty == PortType::Tsdo),
    );
    let failed = unread.clone();
    let feed = pages.filter_map(move |PageFiles { id, image, partner }| {
        let (w2, d2, failed) = (w2.clone(), d2.clone(), failed.clone());
        let (image_name, doc_name) = (image_name.clone(), doc_name.clone());
        async move {
            if writes_alto
                && let Some((pw, ph)) = image.as_ref().and_then(|b| size_of(b))
                && pw.min(ph) < MIN_PAGE_SIDE
            {
                let wrote = put(
                    &w2.out,
                    &format!("{id}.alto.xml"),
                    empty_alto(&id, pw, ph).into(),
                )
                .await;
                if let Err(e) = wrote {
                    eprintln!("{id}: {e}");
                }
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
    let mut s = run_with_timeout(
        set,
        &plan,
        feed,
        &map,
        sink,
        &*w,
        std::time::Duration::from_secs(timeout_secs),
    )
    .await;
    // an image that cannot be read alone is skipped, as ever; half a pair is a failed page
    if doc_input.is_some() {
        s.pages_failed.append(&mut unread.lock().unwrap());
    }
    let mut summary = serde_json::json!({
        // this run only: pages_ok, degenerate_pages and pages_failed; skipped are the pages that already had an ALTO; pages_done is every page that has one now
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
    if doc_input.is_some() {
        summary["unpaired"] = serde_json::json!(unpaired);
        let images = unpaired.iter().filter(|n| store::is_image(n)).count();
        without = format!(", {images} without their TSDO");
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
        "{} pages ok, {} skipped, {} failed, {} degenerate, {} truncated{without}",
        s.pages_ok,
        n_skipped.load(SeqCst),
        s.pages_failed.len(),
        degenerate.lock().unwrap().len(),
        w.truncated.lock().unwrap().len()
    );
    Ok(s.pages_failed.is_empty())
}

/// The CLI of a host: the engine's runner over the transforms of `set`.
pub fn main_with(set: Arc<dyn TransformSet>) -> ExitCode {
    let cli = Cli::parse();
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
            let (image, page) = (("image", PortType::Image), ("page", PortType::Tsdo));
            [
                ("test.join".into(), sig(&[image, page])),
                ("test.doc".into(), sig(&[page])),
                ("test.alto".into(), sig(&[image, ("page", PortType::Alto)])),
                ("test.image".into(), sig(&[image])),
            ]
            .into()
        }
        fn apply(
            &self,
            _: &str,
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
        )
        .await?;
        std::fs::remove_file(&f).unwrap();
        let s = out.read("summary.json").await.unwrap().to_vec();
        Ok((ok, serde_json::from_slice(&s).unwrap()))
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
            ("b.alto.xml", b"mine".to_vec()),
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
            assert_eq!(text(&out, "b.alto.xml").await, "mine");
        }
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
        assert!(e.contains("overwrite"), "{e}");
        assert_eq!(text(&out, "b.alto.xml").await, "mine");
        std::fs::remove_dir_all(&dir).unwrap();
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
            store::done(&op)
                .await
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["d"]
        );
        let pages = async |only: Option<&str>| {
            let at = (op.clone(), only.map(String::from));
            find_pages(Some(&at), None, false, |_, _| false).await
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
        assert_eq!(store::done(&op).await.unwrap().len(), 1);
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
