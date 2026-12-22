use archaic_recipes_core::{CheckError, NodeKind, Recipe, RunParams, check};
use archaic_recipes_run::{
    JsonlSink, OutputWriter, PageInput, ServiceMap, StatsSink, UsageEvent, UsageSink, Value,
    run_with_timeout,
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

mod store;
use archaic_recipes_run::TransformSet;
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
        /// A directory or `s3://bucket/prefix`. Pages that already have an ALTO here are skipped.
        #[arg(long)]
        out: String,
        /// Reprocess pages that already have an ALTO.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        services: PathBuf,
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
        #[arg(long)]
        services: PathBuf,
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
    services: &Path,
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
    let map = ServiceMap::from_yaml(&read(services)?)?;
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
    /// Drops every file `write` may leave for `pid` (the ALTO and each extra output in either form), so a page that fails leaves nothing
    /// stale: before `--force` reprocesses it, and after a failed write.
    async fn clear(&self, pid: &str) -> Result<(), String> {
        let extras = self
            .wires
            .keys()
            .filter(|n| !["alto", "source"].contains(&n.as_str()));
        let names = extras
            .flat_map(|n| [format!("{pid}.{n}.json"), format!("{pid}.{n}.jsonl")])
            .chain([format!("{pid}.alto.xml")]);
        for n in names {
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
type Pages = LocalBoxStream<'static, (String, Vec<u8>)>;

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

/// Reads each image when the runner pulls the page (a few ahead), so a slow GET never stalls pages in flight. Pages with an ALTO already are not read; `--force` drops a page's old results first.
/// Images that share a stem (`a.jpg`, `a.png`) are one page id: the first wins and the rest are reported.
async fn store_pages(
    op: Operator,
    only: Option<String>,
    done: HashSet<String>,
    force_out: Option<Arc<Writer>>,
    skipped: Arc<AtomicUsize>,
    limit: usize,
) -> Result<Pages, String> {
    let names = match only {
        Some(n) => {
            op.stat(&n).await.map_err(|_| format!("{n}: not found"))?;
            vec![n]
        }
        None => store::images(&op).await?,
    };
    let mut seen = HashSet::new();
    let todo: Vec<(String, String)> = names
        .into_iter()
        .filter_map(|n| {
            let id = n.rsplit_once('.')?.0.to_string();
            if !seen.insert(id.clone()) {
                eprintln!("warning: {n} has the same page id as another image and is ignored");
                return None;
            }
            if done.contains(&id) {
                skipped.fetch_add(1, SeqCst);
                return None;
            }
            Some((id, n))
        })
        .take(limit)
        .collect();
    Ok(stream::iter(todo)
        .map(move |(id, n)| {
            let (op, out) = (op.clone(), force_out.clone());
            async move {
                if let Some(out) = out
                    && let Err(e) = out.clear(&id).await
                {
                    eprintln!("{id}: {e}");
                }
                match op.read(&n).await {
                    Ok(b) => Some((id, b.to_vec())),
                    Err(e) => {
                        eprintln!("skipping {n}: {}", store::err(e));
                        None
                    }
                }
            }
        })
        .buffered(4)
        .filter_map(|p| async move { p })
        .boxed_local())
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
    /// A folder or prefix, or one image in it.
    Store(Operator, Option<String>),
    Parquet(PathBuf),
}

fn open_input(spec: &str) -> Result<Input, String> {
    let remote = spec.starts_with("s3://") || spec.starts_with("sftp://");
    if !remote && !Path::new(spec).exists() {
        return Err(format!("{spec}: not found"));
    }
    // an image object or file is a single page, read from its folder
    if store::is_image(spec) && (remote || Path::new(spec).is_file()) {
        let (dir, name) = spec.rsplit_once('/').unwrap_or((".", spec));
        let dir = if dir.is_empty() { "/" } else { dir };
        if dir.ends_with(":/") {
            return Err(format!(
                "{spec}: a remote image needs a bucket or host, and a key"
            ));
        }
        return Ok(Input::Store(store::open(dir, false)?, Some(name.into())));
    }
    if remote || Path::new(spec).is_dir() {
        return Ok(Input::Store(store::open(spec, false)?, None));
    }
    Ok(Input::Parquet(PathBuf::from(spec)))
}

#[allow(clippy::too_many_arguments)]
async fn run_cmd(
    set: Arc<dyn TransformSet>,
    recipe: &Path,
    input: Input,
    out: Operator,
    force: bool,
    services: &Path,
    usage: Option<&Path>,
    stats: Option<&Path>,
    only: Option<usize>,
    timeout_secs: u64,
    params: &[String],
) -> Result<bool, String> {
    let (r, plan, map) = load(&*set, recipe, services, params)?;
    let [input_decl] = r.inputs.as_slice() else {
        return Err("the recipe must have exactly one input".into());
    };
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
    let input_name = input_decl.name.clone();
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
    let pages: Pages = match input {
        Input::Store(op, one) => {
            store_pages(op, one, done, force_out.clone(), n_skipped.clone(), limit).await?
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
                        (id, b)
                    }
                })
                .boxed_local()
        }
    };
    let degenerate = Arc::new(Mutex::new(Vec::<String>::new()));
    let (w2, d2) = (w.clone(), degenerate.clone());
    let feed = pages.filter_map(move |(id, bytes)| {
        let (w2, d2, input_name) = (w2.clone(), d2.clone(), input_name.clone());
        async move {
            if let Some((pw, ph)) = size_of(&bytes)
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
            Some(PageInput {
                id,
                inputs: BTreeMap::from([(input_name, Value::Image(Arc::new(Bytes::from(bytes))))]),
            })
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
    let s = run_with_timeout(
        set,
        &plan,
        feed,
        &map,
        sink,
        &*w,
        std::time::Duration::from_secs(timeout_secs),
    )
    .await;
    let summary = serde_json::json!({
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
    put(
        &out,
        "summary.json",
        serde_json::to_vec_pretty(&summary).unwrap(),
    )
    .await
    .map_err(|e| e.to_string())?;
    eprintln!(
        "{} pages ok, {} skipped, {} failed, {} degenerate, {} truncated",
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
    if let Cmd::Run { input, out, .. } = &cli.cmd
        && let Err(e) = store::prepare_ssh_home(&[(input, false), (out, true)])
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
        } => load(&*set, &recipe, &services, &params).map(|(r, plan, map)| {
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
            out,
            force,
            services,
            usage,
            stats,
            only,
            timeout_secs,
            params,
        } => {
            let (input, out) = match (open_input(&input), store::open(&out, true)) {
                (Ok(i), Ok(o)) => (i, o),
                (Err(e), _) | (_, Err(e)) => {
                    store::cleanup();
                    eprintln!("error: {e}");
                    return ExitCode::from(2);
                }
            };
            run_cmd(
                set,
                &recipe,
                input,
                out,
                force,
                &services,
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
            out.clone(),
            force,
            &d.join("services.yaml"),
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
                    out.clone(),
                    force,
                    &services,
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
        load(&set, &d.join("recipe.yaml"), &d.join("services.yaml"), &[]).unwrap();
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
        let e = load(&set, &d.join("img.yaml"), &d.join("services.yaml"), &[]).unwrap_err();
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
        let e = load(&set, &d.join("doc.yaml"), &d.join("services.yaml"), &[]).unwrap_err();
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
        let pages = |only: Option<&str>| {
            store_pages(
                op.clone(),
                only.map(Into::into),
                HashSet::new(),
                None,
                Arc::default(),
                99,
            )
        };
        let ids: Vec<String> = pages(None).await.unwrap().map(|p| p.0).collect().await;
        assert_eq!(ids, ["a", "b"], "a.png shares a page id with a.jpeg");
        let e = pages(Some("zz.jpg")).await.err().unwrap();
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
