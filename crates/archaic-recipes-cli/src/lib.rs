use archaic_recipes_core::{
    Catalogue, CheckError, MeterUnit, NodeKind, ParamError, Part, PortDecl, PortType, Recipe,
    RunParams, TransformSig, Wire, check,
};
use archaic_recipes_run::{
    Budget, JsonlSink, PageInput, RunOptions, ServiceMap, StatsSink, TsdoDoc, UsageEvent,
    UsageSink, Value, run_with, safe_name,
};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use futures::StreamExt;
use futures::stream::{self, LocalBoxStream};
use opendal::Operator;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

mod steps;
mod store;
#[cfg(test)]
#[path = "../tests/common/tiles.rs"]
mod tiles;
mod writer;
use archaic_recipes_run::TransformSet;
use archaic_recipes_run::pairs::{self, Paired};
use store::put;
use writer::{OPEN, Writer, suffixes};

/// A page whose shorter side is below this is degenerate: no services, an empty ALTO page.
const MIN_PAGE_SIDE: u32 = 32;

/// What one service call may take, in seconds, if nothing else is said.
const TIMEOUT_SECS: u64 = 600;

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
        /// Write the page as it was after each step to this folder, `<page>/<number>-<step>.tsdo.json`, and what each step was to
        /// `<page>/steps.jsonl`; `....half.tsdo.json` is the page of a step that is not done. It changes no result, and a file that can't be written fails no
        /// page. The folder must be empty or new. Needs a set that can show every type of the recipe.
        #[arg(long)]
        steps: Option<PathBuf>,
        /// For tests: wait so long before each of these files.
        #[arg(long, hide = true, default_value_t = 0, requires = "steps")]
        steps_delay_ms: u64,
        /// Memory the pages of a step that makes many files may need together: bytes, or a number with K, M or G. Without it, half of the machine's memory or
        /// of the container's limit.
        #[arg(long, value_parser = size)]
        memory_budget: Option<u64>,
        /// Process only the first N pages.
        #[arg(long)]
        only: Option<usize>,
        /// Total seconds one service call may take before it counts as a retryable failure.
        #[arg(long, default_value_t = TIMEOUT_SECS)]
        timeout_secs: u64,
        /// A recipe parameter, `name=value` (see the recipe's `params:`); repeatable. Unknown names, wrong types and out-of-range values stop the run before any page.
        #[arg(long = "param")]
        params: Vec<String>,
        /// Where the recipes that a step of this one names are: `<dir>/<name>/recipe.yaml`, and for another version `<dir>/<name>/v<N>/recipe.yaml`. Without
        /// it, the folder that holds this recipe's folder.
        #[arg(long)]
        recipes: Option<PathBuf>,
    },
    /// Run one transform by its name, as a recipe with this one step would: `block <name> --input .. --out ..`. Without them, print its ports and
    /// options as JSON, how to run it, and the files it writes. Without a name, list the transforms.
    Block {
        /// The transform. Without it, all of them are listed.
        name: Option<String>,
        /// The page images, or the page documents of a transform that reads no image: a folder, one file, `s3://bucket/prefix` or `sftp://user@host/path`.
        #[arg(long, requires_all = ["name", "out"])]
        input: Option<String>,
        /// Where the page documents are, for a transform that reads an image and its document: a file or a folder. Without it they are looked for beside the
        /// images.
        #[arg(long, requires = "input")]
        tsdo: Option<String>,
        /// The folder for the results. Pages that are already done here are skipped.
        #[arg(long, requires = "input")]
        out: Option<String>,
        /// The transform's options, as a JSON object or `@file.json`.
        #[arg(long, requires = "input")]
        params: Option<String>,
        /// Run pages that are already done again, and replace their results.
        #[arg(long, requires = "input")]
        force: bool,
        /// Process only the first N pages.
        #[arg(long, requires = "input")]
        only: Option<usize>,
        /// Memory for the pages of a transform that makes many files: bytes, or a number with K, M or G. Without it, half of the machine's memory or of the
        /// container's limit.
        #[arg(long, value_parser = size, requires = "input")]
        memory_budget: Option<u64>,
        /// Pages, or files of a step that makes many, worked on at once.
        #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u32).range(1..))]
        concurrency: u32,
    },
    /// Print the models a recipe declares (`models:`) as JSON, for a deployer to provision or verify.
    Requirements {
        recipe: PathBuf,
        /// Where the recipes that a step of this one names are (see `run`).
        #[arg(long)]
        recipes: Option<PathBuf>,
    },
    /// Type-check a recipe against the node catalogue and the services file.
    Check {
        recipe: PathBuf,
        /// Needed only by a recipe that calls services.
        #[arg(long)]
        services: Option<PathBuf>,
        /// A recipe parameter, `name=value`; repeatable.
        #[arg(long = "param")]
        params: Vec<String>,
        /// Also refuse an output of a type that `run --steps` could not show, and say which page is shown of a step that gives several.
        #[arg(long)]
        steps: bool,
        /// Where the recipes that a step of this one names are (see `run`).
        #[arg(long)]
        recipes: Option<PathBuf>,
    },
}

/// A check error for the recipe's author.
fn say(set: &dyn TransformSet, e: &CheckError) -> String {
    match e {
        CheckError::UnknownTransform(t) => {
            let why = set.why_unknown(t).map(|w| format!(": {w}"));
            format!("there is no transform `{t}`{}", why.unwrap_or_default())
        }
        CheckError::Many { node, port, why } => format!("`{node}.{port}`: {why}"),
        CheckError::BadParams { node, path, why } => {
            format!("node `{node}`, params at `{path}`: {why}")
        }
        CheckError::BadText { at, why } => format!("{at}: {why}"),
        CheckError::NoState { node, port, ty } => {
            format!(
                "`{node}.{port}`: nothing says how to show a `{}` after a step",
                ty.name()
            )
        }
        CheckError::BadParamWhen { param, why } => format!("param `{param}`, when: {why}"),
        e => format!("{e:?}"),
    }
}

fn read(p: &Path) -> Result<String, String> {
    std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn read_recipe(p: &Path) -> Result<Recipe, String> {
    Recipe::from_yaml(&read(p)?).map_err(|e| e.to_string())
}

/// Where the recipes that a step names are looked for. shortcut: one per process, set by the command before it loads; a program that serves many
/// would pass a `Find` to `Recipe::compose` itself.
static RECIPES: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// `<dir>/<name>/recipe.yaml` when it is that version, else `<dir>/<name>/v<version>/recipe.yaml`. A name is a folder's name, never a path.
fn find_recipe(name: &str, version: u32) -> Option<Recipe> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    if name.is_empty() || name.starts_with('.') || !name.chars().all(plain) {
        return None;
    }
    let at = RECIPES.get()?.join(name);
    [
        at.join("recipe.yaml"),
        at.join(format!("v{version}/recipe.yaml")),
    ]
    .iter()
    .filter_map(|p| {
        // a file that is there and can't be read is not "no such recipe": say which one
        let text = std::fs::read_to_string(p).ok()?;
        Recipe::from_yaml(&text)
            .map_err(|e| eprintln!("{}: {e}", p.display()))
            .ok()
    })
    .find(|r| r.name == name && r.version == version)
}

/// Where recipes named by a step are: `--recipes`, else beside the folder of this recipe.
fn recipes_at(recipe: &Path, given: Option<PathBuf>) {
    let beside = recipe
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    if let Some(d) = given.or(beside) {
        let _ = RECIPES.set(d);
    }
}

/// What tells one composition from another: the steps that run, their values and models, and each inner recipe with its version and values.
fn composition(r: &Recipe, parts: &[Part]) -> serde_json::Value {
    use sha2::{Digest, Sha256};
    let nodes: Vec<_> = r
        .nodes
        .iter()
        .map(|n| {
            let mut n = n.clone();
            (n.title, n.doc, n.stage) = (None, None, None);
            n
        })
        .collect();
    let parts: Vec<_> = parts
        .iter()
        .map(|p| serde_json::json!({"id": p.id, "recipe": p.recipe, "version": p.version, "params": p.params}))
        .collect();
    let whole = serde_json::json!({"nodes": nodes, "models": r.models, "outputs": r.outputs, "parts": parts});
    let sum = Sha256::digest(serde_json::to_vec(&whole).unwrap_or_default());
    let fingerprint: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    serde_json::json!({"recipe": r.name, "version": r.version, "fingerprint": fingerprint, "parts": parts})
}

/// The transform's signature in the catalogue; an unknown name lists those there are.
fn signature<'a>(cat: &'a Catalogue, name: &str) -> Result<&'a TransformSig, String> {
    cat.transforms.get(name).ok_or_else(|| {
        let known: Vec<_> = cat.transforms.keys().map(String::as_str).collect();
        format!("no transform `{name}`; there are: {}", known.join(", "))
    })
}

/// The transforms, one per line with their inputs and outputs.
fn list(set: &dyn TransformSet) -> String {
    let cat = archaic_recipes_run::catalogue(set);
    let line = |(name, sig): (&String, &TransformSig)| {
        let many = |p: &String| cat.many.get(name).is_some_and(|m| m.contains(p));
        let ports = |ports: &BTreeMap<String, PortType>| {
            let one = |p: &String| format!("{p}{}", if many(p) { " (many)" } else { "" });
            ports.keys().map(one).collect::<Vec<_>>().join(", ")
        };
        format!(
            "{name}: {} -> {}\n",
            ports(&sig.inputs),
            ports(&sig.outputs)
        )
    };
    cat.transforms.iter().map(line).collect()
}

/// A transform's ports, the JSON Schema of its options, and how to run it by itself with the files that gives, or why it needs a recipe; for `block <name>`.
fn describe(set: &dyn TransformSet, name: &str) -> Result<serde_json::Value, String> {
    let cat = archaic_recipes_run::catalogue(set);
    let sig = signature(&cat, name)?;
    let ports = |ports: &BTreeMap<String, PortType>| {
        let one = |(p, ty): (&String, &PortType)| {
            let many = cat.many.get(name).is_some_and(|m| m.contains(p));
            (p.clone(), serde_json::json!({"type": ty, "many": many}))
        };
        ports.iter().map(one).collect::<serde_json::Map<_, _>>()
    };
    let options = cat.options.get(name);
    let mut out = serde_json::json!({
        "name": name,
        "inputs": ports(&sig.inputs),
        "outputs": ports(&sig.outputs),
        "options": options,
    });
    let alone = block_recipe(set, name, None, 1).and_then(|r| Ok((inputs_of(&r)?, r)));
    let ((image, doc), recipe) = match alone {
        Ok(a) => a,
        Err(why) => {
            out["only_in_a_recipe"] = why.into();
            return Ok(out);
        }
    };
    let exe = std::env::current_exe().ok();
    let exe = exe.as_ref().and_then(|e| e.file_name()?.to_str());
    let places = match (image, doc) {
        (Some(_), Some(_)) => "--input <images> --tsdo <documents>",
        (Some(_), None) => "--input <images>",
        _ => "--input <documents>",
    };
    let needed = options.and_then(|o| o["required"].as_array());
    let params = match needed.is_some_and(|r| !r.is_empty()) {
        true => " --params <options>",
        false => "",
    };
    let run = format!(
        "{} block {name} {places} --out <folder>{params}",
        exe.unwrap_or("archaic-recipes")
    );
    let files = recipe.outputs.iter().flat_map(|o| {
        let names: Vec<_> = suffixes(o).iter().map(|s| format!("<page>{s}")).collect();
        let folder = (o.ty == PortType::Files).then(|| "<page>/<name>.png".to_string());
        folder.into_iter().chain([names.join(" or, for a list, ")])
    });
    out["files"] = files.collect::<Vec<_>>().into();
    out["run"] = run.into();
    Ok(out)
}

/// The recipe with this transform as its one step: its ports are the recipe's inputs and outputs, a port with many images a `files` output, an ALTO the output
/// `alto`. `params` is JSON or `@file.json`.
fn block_recipe(
    set: &dyn TransformSet,
    name: &str,
    params: Option<&str>,
    concurrency: u32,
) -> Result<Recipe, String> {
    let cat = archaic_recipes_run::catalogue(set);
    let sig = signature(&cat, name)?;
    if set.is_model(name) {
        return Err(format!(
            "`{name}` calls a model server: run it in a recipe, which declares the model (`models:`)"
        ));
    }
    let params = match params {
        None => serde_json::Value::Null,
        Some(p) => {
            let text = match p.strip_prefix('@') {
                Some(f) => read(Path::new(f))?,
                None => p.into(),
            };
            serde_json::from_str(&text).map_err(|e| format!("--params: {e}"))?
        }
    };
    // a wire is `<node>.<port>`, so the node's own name has no dot
    let node = name.replace('.', "_");
    let mut outputs: Vec<PortDecl> = vec![];
    for (port, &ty) in &sig.outputs {
        let many = cat.many.get(name).is_some_and(|m| m.contains(port));
        let (name, ty) = match ty {
            PortType::Image if many => (port.as_str(), PortType::Files),
            PortType::Alto | PortType::Doc => ("alto", ty),
            _ if ["alto", "source"].contains(&port.as_str()) => {
                return Err(format!(
                    "output `{port}`: this CLI keeps that name for an ALTO and its source, so run the transform in a recipe that gives it another"
                ));
            }
            ty => (port.as_str(), ty),
        };
        if outputs.iter().any(|o| o.name == name) {
            return Err(format!("output `{port}`: a page has one file `{name}`"));
        }
        outputs.push(PortDecl {
            name: name.into(),
            ty,
            title: None,
            wire: Some(Wire {
                from: format!("{node}.{port}"),
            }),
            internal: false,
        });
    }
    let input = |(port, &ty): (&String, &PortType)| PortDecl {
        name: port.clone(),
        ty,
        title: None,
        wire: None,
        internal: false,
    };
    let wire = |port: &String| {
        let from = format!("input.{port}");
        (port.clone(), Wire { from })
    };
    let step = serde_json::json!({
        "id": node, "name": name, "concurrency": concurrency, "params": params, "outputs": sig.outputs,
        "inputs": sig.inputs.keys().map(wire).collect::<BTreeMap<_, _>>(),
    });
    let r = Recipe {
        name: name.into(),
        version: 1,
        title: None,
        doc: None,
        service_models: BTreeMap::new(),
        types: BTreeMap::new(),
        stages: vec![],
        standalone: true,
        meter: MeterUnit::Page,
        inputs: sig.inputs.iter().map(input).collect(),
        outputs,
        nodes: vec![serde_json::from_value(step).map_err(|e| e.to_string())?],
        params: vec![],
        models: BTreeMap::new(),
    };
    inputs_of(&r)?;
    writable(&r)?;
    Ok(r)
}

/// `run` and `block` open the same places.
fn open_places(
    input: &str,
    tsdo: Option<&str>,
    out: &str,
) -> Result<(Input, Option<Place>, Operator), String> {
    let docs = tsdo.map(open_docs).transpose()?;
    Ok((open_input(input)?, docs, store::open(out, true)?))
}

/// Whether the page can be shown after every step; of a step with several, which one is said.
fn shows_all(plan: &archaic_recipes_core::Plan, set: &dyn TransformSet) -> Result<(), String> {
    let errs = archaic_recipes_run::steps::check(plan, set);
    if errs.is_empty() {
        for (node, shown, not) in archaic_recipes_run::steps::one_of_many(plan, set) {
            let not = not.join("`, `");
            eprintln!("step `{node}`: `{shown}` is shown, not `{not}`");
        }
        return Ok(());
    }
    Err(errs
        .iter()
        .map(|e| say(set, e))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn load(
    set: &dyn TransformSet,
    r: &Recipe,
    services: Option<&Path>,
    params: &[String],
) -> Result<(Recipe, archaic_recipes_core::Plan, ServiceMap, Vec<Part>), String> {
    // the declared parameters, checked before any page runs; the steps that are recipes become their steps
    let (r, parts) = r
        .compose(
            &RunParams::from_pairs(r, params).map_err(|e| e.to_string())?,
            &find_recipe,
        )
        .map_err(|e| e.to_string())?;
    let plan = check(&r, &archaic_recipes_run::catalogue(set)).map_err(|errs| {
        errs.iter()
            .map(|e| say(set, e))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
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
    writable(&r)?;
    Ok((r, plan, map, parts))
}

/// Whether each output has a form as a file (see `Writer`).
fn writable(r: &Recipe) -> Result<(), String> {
    use archaic_recipes_core::PortType::{File, Files, Json, Layout, PeroResult, Text, Tsdo};
    for o in &r.outputs {
        if o.name == "composition" {
            return Err("output `composition`: this name is for the file in which a page of a composed recipe says how it was made".into());
        }
        let reserved = ["alto", "source"].contains(&o.name.as_str());
        let new = [File, Files, Text, Tsdo].contains(&o.ty);
        if (reserved && new) || !(reserved || new || [Json, Layout, PeroResult].contains(&o.ty)) {
            return Err(format!(
                "output `{}`: this CLI writes files, text, tsdo, json, layout and pero_result outputs, and an ALTO only as `alto`; the names `alto` and `source` are for an ALTO and its source",
                o.name
            ));
        }
    }
    Ok(())
}

/// A step that reads a page whose image the reader cut off says so in its stats (`"truncated": true`), wherever it sits, also inside a recipe used as a step: the run
/// counts the page as truncated, as it does for the output `source` (a PERO result), which older recipes still give.
struct TruncatedSink(Arc<Writer>);

impl UsageSink for TruncatedSink {
    fn record(&self, ev: UsageEvent) {
        if ev.stats.as_ref().is_some_and(|s| s["truncated"] == true) {
            self.0.note_truncated(&ev.page_id);
        }
    }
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

/// The most memory this process has used, where the system tells.
fn process_peak() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let l = s.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    Some(l.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

/// The memory of a run in words. The budget only adds up what the steps say, so the process's own figure is where a wrong one shows.
fn memory_line(budget: &Budget, process: Option<u64>, waited_ms: u64) -> String {
    use archaic_recipes_run::budget::size;
    let used = process.map_or("unknown".into(), size);
    let mut line = format!(
        "memory: {} reserved at most of {}, the whole process used {used} at most, pages waited {:.1} s",
        size(budget.peak()),
        size(budget.total()),
        waited_ms as f64 / 1000.0
    );
    if process.is_some_and(|p| p > budget.total()) {
        line += "\nwarning: the process used more memory than the budget. The program itself and one or two input files are never in it; if the difference is larger, a step needs more than it says";
    }
    line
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
/// error, before anything is written. Another document with such a name is most likely an earlier run's result: it is no input and not reported. Gives the keys of the inputs that lie in `--out`. `at` is where the documents or images lie, as seen from `--out` (see `store::inside`).
fn keep_apart(
    found: &mut Paired,
    w: &Writer,
    images_at: Option<String>,
    docs_at: Option<String>,
) -> Result<HashSet<String>, String> {
    let mut inputs = HashSet::new();
    if images_at.is_none() && docs_at.is_none() {
        return Ok(inputs);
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
            if let Some(at) = at {
                inputs.insert(pairs::same_file_key(&format!("{at}{n}")));
            }
        }
    }
    found
        .unpaired
        .retain(|u| store::is_image(u) || hit(&docs_at, u).is_none());
    Ok(inputs)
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

/// Reads each page's files when the runner pulls the page (`ahead` at once), so a slow GET never stalls pages in flight. `--force` drops a page's old results first. A page that cannot be read goes to `unread`, one whose old results
/// stay to `failed`.
fn read_pages(
    pages: Vec<(String, Option<String>, Option<String>)>,
    images: Option<Operator>,
    docs: Option<Operator>,
    force_out: Option<Arc<Writer>>,
    unread: Failed,
    failed: Failed,
    ahead: usize,
) -> Pages {
    stream::iter(pages)
        .map(move |(id, image, doc)| {
            let (images, docs) = (images.clone(), docs.clone());
            let (out, unread) = (force_out.clone(), unread.clone());
            let failed = failed.clone();
            async move {
                if let Some(out) = out
                    && let Err(e) = out.clear(&id).await
                {
                    // run now, what stays could count as its result
                    let e = format!("its old results could not be removed: {e}");
                    failed.lock().unwrap().push((id, e));
                    return None;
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
        .buffered(ahead)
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
                "input `{}`: this CLI gives a recipe one `image`, one page document (`tsdo` or `alto`), or one of each",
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
    recipe: &Recipe,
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
    steps: Option<(&Path, u64)>,
) -> Result<bool, String> {
    let (r, plan, map, parts) = load(&*set, recipe, services, params)?;
    if let Some(name) = r.not_chosen().into_iter().next() {
        return Err(ParamError::NotChosen { name }.to_string());
    }
    if steps.is_some() {
        shows_all(&plan, &*set)?;
    }
    if let Some((dir, _)) = steps {
        steps::free(dir)?;
    }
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
    // each page of a composed recipe says with which composition it was made, and is done only if it is this one
    let composed = (!parts.is_empty()).then(|| composition(&r, &parts));
    let mut writer = Writer::new(out.clone(), &r.outputs);
    if let Some(c) = &composed {
        writer = writer.stamped(c["fingerprint"].as_str().unwrap_or_default());
    }
    let w = Arc::new(writer);
    // held until the run ends
    let _lock = store::lock(&out)?;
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
    let mut earlier = w.done().await?;
    let stale = w.stale();
    if !force && !stale.is_empty() {
        return Err(format!(
            "{} pages in --out are finished, but were made with another composition of recipes, versions and values, or none (for example {}; composition.json says what this run is made of): choose another --out, or --force runs every page again",
            stale.len(),
            stale[0]
        ));
    }
    // for reading only: what the pages of this run are made of
    if let Some(c) = &composed {
        put(
            &out,
            "composition.json",
            serde_json::to_vec_pretty(c).unwrap(),
        )
        .await
        .map_err(|e| e.to_string())?;
    }
    let open = w.tidy(&mut earlier).await?;
    // the page that has a folder of files, by the folder's key: one of an earlier run, or the first of this one
    let mut folders: HashMap<String, String> = HashMap::new();
    if w.has_files() {
        let key = |id: &String| (pairs::same_file_key(&safe_name(id)), id.clone());
        folders.extend(earlier.iter().map(key));
    }
    let done = if force { HashSet::new() } else { earlier };
    let clashes = Failed::default();
    let (c, has_files) = (clashes.clone(), w.has_files());
    let mut seen = HashSet::new();
    // asked once per page, before anything of it is touched
    let mut is_new = move |id: &String| {
        let why = if !seen.insert(id.clone()) {
            "comes twice in this run; only the first is run".to_string()
        } else if has_files {
            let first = folders
                .entry(pairs::same_file_key(&safe_name(id)))
                .or_insert_with(|| id.clone());
            if first == id {
                return true;
            }
            format!("has the same folder for its files as page `{first}`, which came first")
        } else {
            return true;
        };
        c.lock()
            .unwrap()
            .push((id.clone(), format!("page `{id}` {why}")));
        false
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
            let _ = w
                .inputs
                .set(keep_apart(&mut found, &w, images_at, docs_at)?);
            // two files named one by one are a pair because the user says so
            let named = at.1.is_some() && tsdo.as_ref().is_some_and(|t| t.1.is_some());
            for l in notes(&found).into_iter().skip(usize::from(named)) {
                eprintln!("{l}");
            }
            // files with a result's name that nothing proves to be one: of an older version, or somebody's
            let there: HashSet<String> = store::names(&out).await?.into_iter().collect();
            let names = found.pages.iter().filter(|p| !done.contains(&p.0));
            let mut old = names
                .filter(|p| force || !Writer::is_open(&open, &p.0))
                .flat_map(|p| w.names(&p.0))
                .filter(|n| there.contains(n));
            if let Some(n) = old.next() {
                let more = old.count();
                if force {
                    eprintln!(
                        "--force replaces {} files in --out, for example {n}",
                        more + 1
                    );
                } else {
                    eprintln!(
                        "{} files in --out have the name of a result, but nothing shows that a run of this tool left them, for example {n}. A page that gives other content fails. Remove them to have it done; --force replaces them, and runs every page again",
                        more + 1
                    );
                }
            }
            unpaired = found.unpaired;
            // pages already done are not read
            let todo = found.pages.into_iter().filter(|(id, ..)| {
                let hit = done.contains(id);
                n_skipped.fetch_add(usize::from(hit), SeqCst);
                !hit && is_new(id)
            });
            read_pages(
                todo.take(limit).collect(),
                images.map(|a| a.0.clone()),
                docs.map(|(d, _)| d.0.clone()),
                force_out.clone(),
                unread.clone(),
                clashes.clone(),
                // the pages of a step that makes many files wait for their memory: more of them ahead would only fill it
                if w.has_files() { 1 } else { 4 },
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
            let failed = clashes.clone();
            // shortcut: a parquet row is decoded before the resume check, on the executor thread; fine for shard-sized runs.
            let rows = parquet_pages(&p, skipped.clone())?.filter(move |(id, _)| {
                let hit = done.contains(id);
                if hit {
                    n.fetch_add(1, SeqCst);
                }
                !hit && is_new(id)
            });
            stream::iter(rows)
                .take(limit)
                .then(move |(id, b)| {
                    let (fo, failed) = (fo.clone(), failed.clone());
                    async move {
                        if let Some(o) = fo
                            && let Err(e) = o.clear(&id).await
                        {
                            let e = format!("its old results could not be removed: {e}");
                            failed.lock().unwrap().push((id, e));
                            return None;
                        }
                        Some(PageFiles {
                            id,
                            image: Some(b.into()),
                            partner: None,
                        })
                    }
                })
                .filter_map(|p| async move { p })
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
                if let Err(e) = w2.put_alone(&id, &format!("{id}.alto.xml"), alto).await {
                    refused.lock().unwrap().push((id, e.to_string()));
                    return None;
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
    sinks.push(Arc::new(TruncatedSink(w.clone())));
    let budget = memory_budget.map_or_else(Budget::process, Budget::new);
    let (tell, told) = std::sync::mpsc::channel();
    let steps = steps.map(|(dir, delay)| {
        let delay = std::time::Duration::from_millis(delay);
        Arc::new(steps::StepDir::new(dir.into(), &plan, delay, tell))
    });
    sinks.extend(steps.iter().map(|s| s.clone() as Arc<dyn UsageSink>));
    let sink: Arc<dyn UsageSink> = Arc::new(Both(sinks));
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
            steps: steps
                .clone()
                .map(|s| s as Arc<dyn archaic_recipes_run::StepSink>),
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
    if let Some(c) = composed {
        summary["composition"] = c;
    }
    let (mut without, mut memory) = (String::new(), String::new());
    let taken_over = w.taken_over.load(SeqCst);
    if taken_over > 0 {
        without = format!(", {taken_over} unfinished pages taken over");
    }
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
        memory = memory_line(&budget, process_peak(), s.waited_ms);
        let failed: usize = s.items.values().map(|i| i.2).sum();
        if failed > 0 {
            without += &format!(", {failed} items failed");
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
    if !memory.is_empty() {
        eprintln!("{memory}");
    }
    store::remove_empty(&out, OPEN).await;
    // the run is written; only its steps may still be on their way to the disk
    if let Some(said) = steps.and_then(|s| s.finish(&told, steps::PATIENCE)) {
        eprintln!("{said}");
    }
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
    let places = match &cli.cmd {
        Cmd::Run {
            input, tsdo, out, ..
        } => [Some(input), tsdo.as_ref(), Some(out)],
        Cmd::Block {
            input, tsdo, out, ..
        } => [input.as_ref(), tsdo.as_ref(), out.as_ref()],
        _ => [None; 3],
    };
    let [input, tsdo, out] = places.map(|p| p.map_or("", String::as_str));
    if let Err(e) = store::prepare_ssh_home(&[(input, false), (tsdo, false), (out, true)]) {
        eprintln!("error: {e}");
        return ExitCode::from(2);
    }
    tokio::runtime::Runtime::new()
        .expect("tokio runtime")
        .block_on(run(set, cli))
}

async fn run(set: Arc<dyn TransformSet>, cli: Cli) -> ExitCode {
    let res = match cli.cmd {
        Cmd::Requirements { recipe, recipes } => {
            recipes_at(&recipe, recipes);
            read_recipe(&recipe).and_then(|r| {
                let (c, _) = r
                    .compose(&RunParams::default(), &find_recipe)
                    .map_err(|e| e.to_string())?;
                println!("{}", serde_json::json!({"recipe": r.name, "models": c.model_requirements(), "services": c.service_requirements()}));
                Ok(true)
            })
        }
        Cmd::Check {
            recipe,
            services,
            params,
            steps,
            recipes,
        } => {
            recipes_at(&recipe, recipes);
            read_recipe(&recipe)
        }
        .and_then(|r| load(&*set, &r, services.as_deref(), &params))
        .and_then(|l| {
            if steps {
                shows_all(&l.1, &*set)?;
            }
            Ok(l)
        })
        .map(|(r, plan, map, _)| {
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
            steps,
            steps_delay_ms,
            recipes,
        } => {
            recipes_at(&recipe, recipes);
            async {
                let (input, docs, out) = open_places(&input, tsdo.as_deref(), &out)?;
                run_cmd(
                    set,
                    &read_recipe(&recipe)?,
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
                    steps.as_deref().map(|d| (d, steps_delay_ms)),
                )
                .await
            }
            .await
        }
        Cmd::Block {
            name,
            input,
            tsdo,
            out,
            params,
            force,
            only,
            memory_budget,
            concurrency,
        } => {
            async {
                let Some(name) = name else {
                    print!("{}", list(&*set));
                    return Ok(true);
                };
                let Some((input, out)) = input.zip(out) else {
                    println!("{:#}", describe(&*set, &name)?);
                    return Ok(true);
                };
                let recipe = block_recipe(&*set, &name, params.as_deref(), concurrency)?;
                // every reason to refuse comes before the output folder is made
                load(&*set, &recipe, None, &[])?;
                let (input, docs, out) = open_places(&input, tsdo.as_deref(), &out)?;
                run_cmd(
                    set,
                    &recipe,
                    input,
                    docs,
                    out,
                    force,
                    None,
                    None,
                    None,
                    only,
                    TIMEOUT_SECS,
                    &[],
                    memory_budget,
                    None,
                )
                .await
            }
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
            &read_recipe(&d.join("recipe.yaml")).unwrap(),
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
            let recipe = read_recipe(&dir.join("recipe.yaml")).unwrap();
            let services = dir.join("services.yaml");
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
            &read_recipe(&d.join("recipe.yaml")).unwrap(),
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
            &read_recipe(&d.join("img.yaml")).unwrap(),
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
            &read_recipe(&d.join("doc.yaml")).unwrap(),
            Some(&d.join("services.yaml")),
            &[],
        )
        .unwrap_err();
        assert!(e.contains("`alto`") && !e.contains("besides alto"), "{e}");
    }

    #[test]
    fn a_check_error_about_many_or_params_reads_as_a_sentence() {
        struct Knows;
        impl TransformSet for Knows {
            fn signatures(&self) -> BTreeMap<String, archaic_recipes_core::TransformSig> {
                BTreeMap::new()
            }
            fn apply(
                &self,
                _: &str,
                _: &archaic_recipes_run::transform::Ports,
                _: &serde_json::Value,
                _: &archaic_recipes_run::transform::Deps,
                _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
            ) -> Result<archaic_recipes_run::transform::Applied, String> {
                unreachable!()
            }
            fn why_unknown(&self, _: &str) -> Option<String> {
                Some("there is 1.0.0".into())
            }
        }
        let say = |e: &CheckError| super::say(&Knows, e);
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
        let say = say(&CheckError::UnknownTransform("vote@2.0.0".into()));
        assert_eq!(say, "there is no transform `vote@2.0.0`: there is 1.0.0");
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
            &read_recipe(&f).unwrap(),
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
            &read_recipe(&f).unwrap(),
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
        let e = load(
            &archaic_recipes_run::NoTransforms,
            &read_recipe(&f).unwrap(),
            None,
            &[],
        )
        .unwrap_err();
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

    /// Everything in a store but the summary, whose times differ, and the records.
    async fn state(op: &Operator) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for e in op.list_with("/").recursive(true).await.unwrap() {
            let n = e.path().to_string();
            if e.metadata().is_file() && n != "summary.json" {
                out.insert(n.clone(), op.read(&n).await.unwrap().to_vec());
            }
        }
        out
    }

    /// Runs `recipe` on the one page `p1`.
    async fn tiles_run(
        recipe: &str,
        page: &[u8],
        out: &Operator,
        force: bool,
    ) -> Result<(bool, serde_json::Value), String> {
        let input = mem();
        input.write("p1.png", page.to_vec()).await.unwrap();
        let r = Recipe::from_yaml(recipe).unwrap();
        let f =
            std::env::temp_dir().join(format!("ar-tiles-{}-{:p}.yaml", std::process::id(), &input));
        std::fs::write(&f, serde_yaml::to_string(&r).unwrap()).unwrap();
        let ran = run_cmd(
            Arc::new(tiles::Tiles),
            &read_recipe(&f).unwrap(),
            Input::Store(input, None),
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
            None,
        )
        .await;
        std::fs::remove_file(&f).unwrap();
        let s = out
            .read("summary.json")
            .await
            .map(|b| b.to_vec())
            .unwrap_or_default();
        ran.map(|ok| (ok, serde_json::from_slice(&s).unwrap_or_default()))
    }

    /// A step's wire and the step.
    const NODES: [(&str, &str); 3] = [
        (
            "wire: cut.tiles",
            "  - {id: cut, name: test.tiles, concurrency: 1, inputs: {image: input.image}, outputs: {tiles: image}}\n",
        ),
        (
            "wire: n.note",
            "  - {id: n, name: test.note, inputs: {image: input.image}, outputs: {note: text}}\n",
        ),
        (
            "wire: s.size",
            "  - {id: s, name: test.size, inputs: {image: input.image}, outputs: {size: json}}\n",
        ),
    ];

    fn tiles_recipe(outputs: &str) -> String {
        let used = NODES.iter().filter(|n| outputs.contains(n.0));
        let nodes: String = used.map(|n| n.1).collect();
        format!(
            "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\noutputs: [{outputs}]\nnodes:\n{nodes}"
        )
    }

    const LINES: &str = "{name: lines, type: files, wire: cut.tiles}";
    const NOTE: &str = "{name: note, type: text, wire: n.note}";
    const SIZE: &str = "{name: size, type: json, wire: s.size}";

    /// A run is killed after every single step of a page, then again at every step of the rerun, which has another image: other bytes and fewer files. The
    /// run after that finishes the page without help, nothing is left over, and the user's files are as they were.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_kill_at_any_point_costs_nothing() {
        let (a, b, c) = (tiles::png(40, 20), tiles::png(20, 30), tiles::png(30, 10));
        let mine = [
            ("p1/own.png", "mine"),
            ("p1.other.json", "mine"),
            ("notes.txt", "mine"),
        ];
        for outputs in [
            LINES.to_string(),
            format!("{LINES}, {NOTE}, {SIZE}"),
            format!("{SIZE}, {NOTE}"),
            format!("{SIZE}, {}", SIZE.replace("name: size", "name: again")),
            SIZE.to_string(),
            NOTE.to_string(),
        ] {
            let recipe = tiles_recipe(&outputs);
            let marked = outputs.contains("files") || outputs.contains("text");
            let mut wanted = vec![];
            for image in [&a, &b, &c] {
                let out = mem();
                assert!(tiles_run(&recipe, image, &out, false).await.unwrap().0);
                let mut s = state(&out).await;
                s.retain(|n, _| !n.starts_with(OPEN));
                wanted.push(s);
            }
            let mut points = 0;
            for forced in [false, true] {
                for first in 0.. {
                    let mut second = 0;
                    let whole = loop {
                        let out = mem();
                        if forced {
                            assert!(tiles_run(&recipe, &c, &out, false).await.unwrap().0);
                        }
                        for (n, body) in mine {
                            out.write(n, body).await.unwrap();
                        }
                        store::kill::after(&out, Some(first));
                        let done = tiles_run(&recipe, &a, &out, forced).await.is_ok();
                        store::kill::after(&out, Some(second));
                        let again = tiles_run(&recipe, &b, &out, false).await.is_ok();
                        store::kill::after(&out, None);
                        let at = format!(
                            "{outputs}, --force {forced}, killed after {first} and {second}"
                        );
                        let (ok, s) = tiles_run(&recipe, &b, &out, false).await.unwrap();
                        assert!(ok, "{at}: {s}");
                        let mut got = state(&out).await;
                        for (n, body) in mine {
                            assert_eq!(
                                got.remove(n).as_deref(),
                                Some(body.as_bytes()),
                                "{at}: {n}"
                            );
                        }
                        let open = got.keys().filter(|n| n.starts_with(OPEN)).count();
                        assert_eq!(open, usize::from(!marked), "{at}");
                        got.retain(|n, _| !n.starts_with(OPEN));
                        // whole pages only: of the first run, of the rerun, or, before `--force` touched it, the old one
                        let names =
                            |s: &BTreeMap<String, Vec<u8>>| s.keys().cloned().collect::<Vec<_>>();
                        assert!(wanted.contains(&got), "{at}: {:?}", names(&got));
                        assert!(marked || got == wanted[1], "{at}");
                        points += 1;
                        if again {
                            break done;
                        }
                        second += 1;
                    };
                    if whole {
                        break;
                    }
                }
            }
            assert!(points > 10, "{outputs}: {points}");
        }
    }

    /// A run is killed at any step of a page; then a recipe with one output, the marker of both, finishes the page or is killed too. The page is not done
    /// for the first recipe, which runs it again and leaves it whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_another_recipe_finished_is_not_done_for_the_killed_one() {
        let (a, b, c) = (tiles::png(40, 20), tiles::png(20, 30), tiles::png(30, 10));
        let (both, one) = (tiles_recipe(&format!("{SIZE}, {NOTE}")), tiles_recipe(NOTE));
        // both files, of one image: of the first run's if it had only its record left to remove
        let mut wanted = vec![];
        for image in [&a, &b] {
            let out = mem();
            assert!(tiles_run(&both, image, &out, false).await.unwrap().0);
            wanted.push(state(&out).await);
        }
        let mut points = 0;
        for (old, forced) in [(false, false), (true, false), (true, true)] {
            for first in 0.. {
                let mut second = 0;
                let whole = loop {
                    let out = mem();
                    if old {
                        assert!(tiles_run(&both, &c, &out, false).await.unwrap().0);
                    }
                    store::kill::after(&out, Some(first));
                    let whole = tiles_run(&both, &a, &out, old).await.is_ok();
                    let mut left = state(&out).await;
                    let open = left.remove(".archaic-open/p1.open").is_some();
                    // `--force` may give a page that was whole one file of another image, killed run or not
                    let checked = open && !(forced && left == wanted[0]);
                    store::kill::after(&out, Some(second));
                    let other = tiles_run(&one, &b, &out, forced).await.is_ok();
                    store::kill::after(&out, None);
                    if checked {
                        let at = format!(
                            "old {old}, --force {forced}, killed after {first} and {second}"
                        );
                        let (ok, s) = tiles_run(&both, &b, &out, false).await.unwrap();
                        assert!(ok, "{at}: {s}");
                        let got = state(&out).await;
                        assert!(wanted.contains(&got), "{at}: {s} {:?}", got.keys());
                        points += 1;
                    }
                    if other {
                        break whole;
                    }
                    second += 1;
                };
                if whole {
                    break;
                }
            }
        }
        assert!(points > 10, "{points}");
    }

    /// As above, but the other recipe gave another result: the page is refused in every run, and nothing is overwritten, until the file goes or `--force`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_another_recipe_finished_differently_is_refused_until_forced() {
        let (a, b) = (tiles::png(40, 20), tiles::png(20, 30));
        let (both, one) = (tiles_recipe(&format!("{SIZE}, {NOTE}")), tiles_recipe(NOTE));
        let fresh = mem();
        assert!(tiles_run(&both, &b, &fresh, false).await.unwrap().0);
        for forced in [true, false] {
            let out = mem();
            // killed when only its record is there
            store::kill::after(&out, Some(1));
            assert!(tiles_run(&both, &b, &out, false).await.is_err());
            store::kill::after(&out, None);
            assert!(tiles_run(&one, &a, &out, false).await.unwrap().0);
            let theirs = text(&out, "p1.note.txt").await;
            for _ in 0..2 {
                let (ok, s) = tiles_run(&both, &b, &out, false).await.unwrap();
                assert!(!ok && s["skipped"] == 0, "{s}");
                let e = s["pages_failed"][0]["error"].as_str().unwrap();
                assert!(
                    e.contains("p1.note.txt is already there with other content"),
                    "{e}"
                );
                assert_eq!(text(&out, "p1.note.txt").await, theirs);
                assert!(!exists(&out, "p1.size.json").await);
            }
            if !forced {
                out.delete("p1.note.txt").await.unwrap();
            }
            assert!(tiles_run(&both, &b, &out, forced).await.unwrap().0);
            assert_eq!(state(&out).await, state(&fresh).await, "--force {forced}");
        }
    }

    /// A shard with these pages, each as (issue, page, image).
    fn shard(rows: &[(&str, i64, Vec<u8>)]) -> PathBuf {
        use parquet::data_type::{ByteArrayType, Int64Type};
        let schema = "message m { required group image { required binary bytes; } required binary issue_uuid (UTF8); required int64 page; }";
        let schema = Arc::new(parquet::schema::parser::parse_message_type(schema).unwrap());
        static N: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "shard{}-{}.parquet",
            N.fetch_add(1, SeqCst),
            std::process::id()
        );
        let path = std::env::temp_dir().join(name);
        let file = std::fs::File::create(&path).unwrap();
        let mut w =
            parquet::file::writer::SerializedFileWriter::new(file, schema, Default::default())
                .unwrap();
        let mut g = w.next_row_group().unwrap();
        for texts in [
            rows.iter().map(|r| r.2.clone().into()).collect::<Vec<_>>(),
            rows.iter().map(|r| r.0.into()).collect(),
        ] {
            let mut c = g.next_column().unwrap().unwrap();
            c.typed::<ByteArrayType>()
                .write_batch(&texts, None, None)
                .unwrap();
            c.close().unwrap();
        }
        let mut c = g.next_column().unwrap().unwrap();
        let pages: Vec<_> = rows.iter().map(|r| r.1).collect();
        c.typed::<Int64Type>()
            .write_batch(&pages, None, None)
            .unwrap();
        c.close().unwrap();
        g.close().unwrap();
        w.close().unwrap();
        path
    }

    /// The second row of a page is refused before anything of the first is touched.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_twice_in_a_shard_is_run_once() {
        let mut rows = vec![("u", 1, tiles::png(30, 20))];
        rows.extend((2..9).map(|p| ("u", p, tiles::png(10, 20))));
        rows.push(("u", 1, tiles::png(20, 20)));
        let path = shard(&rows);
        for (outputs, file) in [(LINES, "lines.jsonl"), (NOTE, "note.txt")] {
            let f = std::env::temp_dir().join(format!("ar-twice-{}.yaml", std::process::id()));
            std::fs::write(&f, tiles_recipe(outputs)).unwrap();
            let recipe = read_recipe(&f).unwrap();
            let out = mem();
            for force in [false, true] {
                let run = run_cmd(
                    Arc::new(tiles::Tiles),
                    &recipe,
                    Input::Parquet(path.clone()),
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
                    None,
                );
                assert!(!run.await.unwrap());
                let s: serde_json::Value =
                    serde_json::from_str(&text(&out, "summary.json").await).unwrap();
                assert_eq!(
                    (&s["pages_ok"], s["pages_failed"].as_array().unwrap().len()),
                    (&json!(8), 1),
                    "{s}"
                );
                assert!(
                    s["pages_failed"][0]["error"]
                        .as_str()
                        .unwrap()
                        .contains("comes twice"),
                    "{s}"
                );
                let all = state(&out).await;
                let first = all
                    .iter()
                    .find(|(n, _)| n.contains("p0001") && n.ends_with(file))
                    .unwrap();
                let body = String::from_utf8(first.1.clone()).unwrap();
                assert!(
                    if file == "note.txt" {
                        body == "30 x 20"
                    } else {
                        body.lines().count() == 3
                    },
                    "{body}"
                );
                assert_eq!(
                    all.keys().filter(|n| n.contains("p0001/")).count(),
                    if file == "note.txt" { 0 } else { 3 }
                );
            }
            std::fs::remove_file(&f).unwrap();
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// A corrected copy of a page's list is the user's: `--force`, or the rerun of an unfinished page, fails and names it, and touches nothing of the page.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_corrected_copy_of_a_list_is_never_touched() {
        let recipe = tiles_recipe(LINES);
        for force in [true, false] {
            let out = mem();
            assert!(
                tiles_run(&recipe, &tiles::png(30, 20), &out, false)
                    .await
                    .unwrap()
                    .0
            );
            let list = text(&out, "p1.lines.jsonl").await;
            let corrected = list.replace("\"tile\"", "\"text\":\"mine\",\"tile\"");
            out.write("p1.corrected.jsonl", corrected).await.unwrap();
            if !force {
                out.delete("p1.lines.jsonl").await.unwrap();
            }
            let before = state(&out).await;
            let (ok, s) = tiles_run(&recipe, &tiles::png(20, 30), &out, force)
                .await
                .unwrap();
            assert_eq!(state(&out).await, before, "force {force}");
            assert!(!ok);
            let e = s["pages_failed"][0]["error"].as_str().unwrap();
            assert!(
                e.contains("p1.corrected.jsonl") && e.contains("--out"),
                "{e}"
            );
        }
    }

    /// Sessions of runs on one `--out`, killed at any point, with changing outputs, images and `--force`: whatever a run calls done is whole and of one image.
    /// `KILL_SESSIONS` sets their number.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_page_counts_as_done_that_is_not_whole() {
        let sessions = std::env::var("KILL_SESSIONS").map_or(60, |n| n.parse().unwrap());
        let sizes = [(40, 20), (20, 30), (30, 10), (50, 12)];
        let mut tiles_of = vec![];
        for (w, h) in sizes {
            let out = mem();
            assert!(
                tiles_run(&tiles_recipe(LINES), &tiles::png(w, h), &out, false)
                    .await
                    .unwrap()
                    .0
            );
            tiles_of.push(state(&out).await);
        }
        let recipes = [
            LINES.to_string(),
            format!("{LINES}, {NOTE}"),
            SIZE.to_string(),
            format!("{SIZE}, {NOTE}, {LINES}"),
            LINES.replace("name: lines", "name: cuts"),
            NOTE.to_string(),
        ];
        let (mut done, mut killed, mut corrected) = (0, 0, 0);
        for session in 0..sessions {
            let mut seed = session as u64 * 7919 + 1;
            let mut random = |n: u64| {
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (seed >> 33) % n
            };
            let out = mem();
            // the user's files: notes, an extra PNG, and later a corrected copy of the list
            let names = [
                "p1/t3.png.txt",
                "p1/own.png",
                "p1.other.json",
                "p1.notes.txt",
            ];
            let mut mine = BTreeMap::from(names.map(|n| (n.to_string(), b"mine".to_vec())));
            for (n, body) in &mine {
                out.write(n, body.clone()).await.unwrap();
            }
            let mut log = vec![];
            for _ in 0..8 {
                let (r, i, force) = (random(6) as usize, random(4) as usize, random(3) == 0);
                let kill = (random(4) > 0).then(|| random(24) as usize);
                log.push(format!(
                    "{} on {:?}, force {force}, kill {kill:?}",
                    recipes[r], sizes[i]
                ));
                store::kill::after(&out, kill);
                let ran = tiles_run(
                    &tiles_recipe(&recipes[r]),
                    &tiles::png(sizes[i].0, sizes[i].1),
                    &out,
                    force,
                )
                .await;
                store::kill::after(&out, None);
                let at = format!("session {session}: {log:#?}");
                let now = state(&out).await;
                for (n, body) in &mine {
                    assert_eq!(now.get(n), Some(body), "{n}, {at}");
                }
                // what this recipe takes for done
                let before = now.clone();
                let Ok((_, s)) = ran else {
                    killed += 1;
                    continue;
                };
                if s["pages_ok"] != 1 && s["skipped"] != 1 {
                    let e = s["pages_failed"][0]["error"].as_str().unwrap();
                    assert!(e.contains("nothing shows"), "{e}, {at}");
                    continue;
                }
                done += 1;
                if recipes[r].contains("files") {
                    let list = if recipes[r].contains("cuts") {
                        "p1.cuts.jsonl"
                    } else {
                        "p1.lines.jsonl"
                    };
                    let rows = before.get(list).unwrap_or_else(|| panic!("no list, {at}"));
                    if random(5) == 0 && !mine.contains_key("p1.corrected.jsonl") {
                        let copy = String::from_utf8(rows.clone())
                            .unwrap()
                            .replace("done", "read");
                        out.write("p1.corrected.jsonl", copy.clone()).await.unwrap();
                        mine.insert("p1.corrected.jsonl".into(), copy.into_bytes());
                        log.push("the user corrects a copy of the list".into());
                        corrected += 1;
                    }
                    let mut page = before.clone();
                    page.retain(|n, _| n.starts_with("p1/t") && n.ends_with(".png"));
                    page.insert("p1.lines.jsonl".into(), rows.clone());
                    assert!(
                        tiles_of.contains(&page),
                        "{} files, {} rows, {at}",
                        page.len(),
                        String::from_utf8_lossy(rows).lines().count()
                    );
                }
                for (output, name) in [("text", "p1.note.txt"), ("json", "p1.size.json")] {
                    // a page that another recipe finished has only that one's outputs
                    assert!(
                        s["pages_ok"] != 1
                            || !recipes[r].contains(output)
                            || before.contains_key(name),
                        "{name}, {at}"
                    );
                }
            }
        }
        assert!(
            done > sessions && killed > sessions / 2 && corrected > sessions / 8,
            "{done} done, {killed} killed, {corrected} corrected"
        );
    }

    /// What a record says counts only for this page's own files; a damaged one protects everything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_record_that_is_not_right_allows_nothing() {
        let recipe = tiles_recipe(&format!("{LINES}, {SIZE}"));
        let files = |names: &[&str]| -> serde_json::Value {
            names
                .iter()
                .map(|n| (n.to_string(), json!([])))
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        let own = files(&["p1/t1.png", "p1.size.json"]);
        for (record, page_ok) in [
            (json!({"run": "1", "page": "p1", "files": own}).to_string(), true),
            (json!({"run": "1", "page": "p2", "files": own}).to_string(), false),
            (json!({"page": "p1", "files": own}).to_string(), false),
            (json!({"run": "1", "page": "p1", "files": own}).to_string()[..40].to_string(), false),
            (String::new(), false),
            (json!({"run": "1", "page": "p1", "files": {"p1/t1.png": "x", "p1.size.json": 1}}).to_string(), false),
            (json!({"run": "1", "page": "p1", "files": files(&["p1/../p1/t1.png", "/p1/t1.png", "p2/t0.png", "x.png", "p2.size.json", "../x.png", "p1.other.json"])}).to_string(), false),
            // the content it speaks of is not the one that is there
            (json!({"run": "1", "page": "p1", "files": {"p1/t1.png": [], "p1.size.json": ["4-00"]}}).to_string(), false),
        ] {
            let out = mem();
            let others = ["p2/t0.png", "x.png", "p2.size.json", "p1.other.json"];
            for n in others.iter().chain(&["p1/t1.png", "p1.size.json"]) {
                out.write(n, "mine").await.unwrap();
            }
            out.write(".archaic-open/p1.open", record.clone()).await.unwrap();
            let (ok, s) = tiles_run(&recipe, &tiles::png(30, 20), &out, false).await.unwrap();
            assert_eq!(ok, page_ok, "{record}: {s}");
            for n in others {
                assert_eq!(text(&out, n).await, "mine", "{record}: {n}");
            }
            if !page_ok {
                let e = s["pages_failed"][0]["error"].as_str().unwrap();
                assert!(e.contains("nothing shows that a run of this tool left it"), "{e}");
                assert_eq!(text(&out, "p1.size.json").await, "mine", "{record}");
                assert!(!exists(&out, "p1/t0.png").await && !exists(&out, "p1.lines.jsonl").await);
            }
        }
    }

    /// Without a lock, a second run may take a page for a dead run's. The first sees it before it marks the page, and removes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_that_lost_its_page_marks_and_removes_nothing() {
        use archaic_recipes_run::OutputWriter;
        let r = Recipe::from_yaml(&tiles_recipe(LINES)).unwrap();
        let out = mem();
        let (first, second) = (
            Writer::new(out.clone(), &r.outputs),
            Writer::new(out.clone(), &r.outputs),
        );
        let names = ["p1/t0.png".to_string(), "p1/t1.png".to_string()];
        let rows = |n: &str| {
            BTreeMap::from([(
                "cut.tiles".to_string(),
                Value::Json(Arc::new(json!([{"file": n}]))),
            )])
        };
        first.begin_files("p1", &names).await.unwrap();
        first
            .write_file("p1", &names[0], Bytes::from_static(b"1"))
            .await
            .unwrap();
        second.begin_files("p1", &names).await.unwrap();
        second
            .write_file("p1", &names[0], Bytes::from_static(b"2"))
            .await
            .unwrap();
        let e = first
            .write("p1", &rows("p1/t0.png"))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("another run"), "{e}");
        assert_eq!(text(&out, "p1/t0.png").await, "2");
        assert!(!exists(&out, "p1.lines.jsonl").await);
        second.write("p1", &rows("p1/t0.png")).await.unwrap();
        assert_eq!(
            state(&out).await.keys().collect::<Vec<_>>(),
            ["p1.lines.jsonl", "p1/t0.png"]
        );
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
                &read_recipe(&f).unwrap(),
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
        let r =
            Recipe::from_yaml(&join_recipe("test.image", &[IMAGE], "image: input.scan")).unwrap();
        let done = Writer::new(op.clone(), &r.outputs).done().await.unwrap();
        assert_eq!(done, HashSet::from(["d".to_string()]));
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
        assert_eq!(store::names(&op).await.unwrap(), ["p.alto.xml"]);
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

    /// Steps for the composition tests: `c.read` and `c.note` make text of an image, `c.late` fails while `LATE_FAILS` is set.
    struct Chain;
    static NOTES: AtomicUsize = AtomicUsize::new(0);
    static LATE_FAILS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    impl TransformSet for Chain {
        fn signatures(&self) -> BTreeMap<String, archaic_recipes_core::TransformSig> {
            let sig = |i: PortType| archaic_recipes_core::TransformSig {
                inputs: [("in".to_string(), i)].into(),
                outputs: [("alto".to_string(), PortType::Alto)].into(),
            };
            [
                ("c.read".into(), sig(PortType::Image)),
                ("c.note".into(), sig(PortType::Image)),
                ("c.up".into(), sig(PortType::Alto)),
                ("c.late".into(), sig(PortType::Alto)),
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
            let text = match (name, &ins["in"]) {
                ("c.read", Value::Image(b)) => format!("read {}", b.len()),
                ("c.note", _) => {
                    NOTES.fetch_add(1, SeqCst);
                    "note".to_string()
                }
                ("c.up", v) => v.alto_xml().unwrap().to_uppercase(),
                // only a page one byte longer than the plain test image, so that the other tests running beside this one are not touched
                ("c.late", v)
                    if LATE_FAILS.load(SeqCst)
                        && v.alto_xml().unwrap() == format!("read {}", jpeg().len() + 1) =>
                {
                    return Err("late failed".into());
                }
                ("c.late", v) => format!("{}+late", v.alto_xml().unwrap()),
                _ => return Err("no".into()),
            };
            let alto = Value::Alto(Arc::new(text.into()));
            Ok(([("alto".to_string(), alto)].into(), None, None))
        }
    }

    const INNER: &str = "name: inner
version: 2
meter: page
params:
  - {name: n, type: int, default: 1, min: 1, max: 9, doc: a count}
inputs: [{name: pages, type: image}]
outputs:
  - {name: alto, type: alto, wire: up.alto}
  - {name: raw, type: alto, wire: read.alto}
  - {name: noted, type: alto, wire: note.alto}
nodes:
  - {id: read, name: c.read, params: {n: \"${params.n}\"}, inputs: {in: input.pages}, outputs: {alto: alto}}
  - {id: note, name: c.note, inputs: {in: input.pages}, outputs: {alto: alto}}
  - {id: up, name: c.up, inputs: {in: read.alto}, outputs: {alto: alto}}
";

    fn composed(version: u32) -> String {
        format!(
            "name: outer
version: 1
meter: page
params:
  - {{name: n, type: int, default: 1, min: 1, max: 9, doc: a count}}
inputs: [{{name: scan, type: image}}]
outputs: [{{name: alto, type: alto, wire: late.alto}}]
nodes:
  - {{id: r, recipe: inner, version: {version}, params: {{n: \"${{params.n}}\"}}, inputs: {{pages: input.scan}}, outputs: {{raw: alto}}}}
  - {{id: late, name: c.late, inputs: {{in: r.raw}}, outputs: {{alto: alto}}}}
"
        )
    }

    const FLAT: &str = "name: outer
version: 1
meter: page
inputs: [{name: scan, type: image}]
outputs: [{name: alto, type: alto, wire: late.alto}]
nodes:
  - {id: read, name: c.read, inputs: {in: input.scan}, outputs: {alto: alto}}
  - {id: late, name: c.late, inputs: {in: read.alto}, outputs: {alto: alto}}
";

    /// The folder the recipes of the composition tests are in, the same for all of them: the current version of `inner` and an older one beside it.
    fn recipes_dir() -> PathBuf {
        static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            let d = std::env::temp_dir().join(format!("ar-compose-{}", std::process::id()));
            std::fs::create_dir_all(d.join("inner/v1")).unwrap();
            std::fs::write(d.join("inner/recipe.yaml"), INNER).unwrap();
            std::fs::write(
                d.join("inner/v1/recipe.yaml"),
                INNER.replace("version: 2", "version: 1"),
            )
            .unwrap();
            let _ = RECIPES.set(d.clone());
            d
        })
        .clone()
    }

    fn unique_store() -> Operator {
        static N: AtomicUsize = AtomicUsize::new(0);
        let root = format!("/compose{}/", N.fetch_add(1, SeqCst));
        Operator::new(Memory::default().root(&root)).unwrap()
    }

    /// One run of `recipe` over the pages in `input`; Ok(whether it went well).
    async fn chain(
        recipe: &str,
        input: &Operator,
        out: &Operator,
        params: &[String],
        force: bool,
    ) -> Result<bool, String> {
        chain_only(recipe, input, out, params, force, None).await
    }

    async fn chain_only(
        recipe: &str,
        input: &Operator,
        out: &Operator,
        params: &[String],
        force: bool,
        only: Option<usize>,
    ) -> Result<bool, String> {
        recipes_dir();
        static N: AtomicUsize = AtomicUsize::new(0);
        let f = std::env::temp_dir().join(format!(
            "ar-chain-{}-{}.yaml",
            std::process::id(),
            N.fetch_add(1, SeqCst)
        ));
        std::fs::write(&f, recipe).unwrap();
        let r = run_cmd(
            Arc::new(Chain),
            &read_recipe(&f).unwrap(),
            Input::Store(input.clone(), None),
            None,
            out.clone(),
            force,
            None,
            None,
            None,
            only,
            60,
            params,
            None,
            None,
        )
        .await;
        std::fs::remove_file(&f).unwrap();
        r
    }

    /// What a run may write for these pages: their outputs, the run's own files and the records of pages in the making.
    fn only_the_outer_ones(wrote: &[String]) -> bool {
        wrote.iter().all(|n| {
            [
                "p1.alto.xml",
                "p2.alto.xml",
                "p1.composition.json",
                "p2.composition.json",
                "summary.json",
                "composition.json",
            ]
            .contains(&n.as_str())
                || n.starts_with(OPEN)
        })
    }

    async fn alto_of(out: &Operator, page: &str) -> String {
        text(out, &format!("{page}.alto.xml")).await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_composed_recipe_gives_what_the_same_steps_written_flat_give_and_writes_nothing_of_the_inner_one()
     {
        let input = folder(&["p1.jpg", "p2.jpg"]).await;
        let (flat, comp) = (unique_store(), unique_store());
        store::kill::written(&comp);
        assert!(chain(FLAT, &input, &flat, &[], false).await.unwrap());
        assert!(
            chain(&composed(2), &input, &comp, &[], false)
                .await
                .unwrap()
        );
        let wrote = store::kill::written(&comp);
        assert!(only_the_outer_ones(&wrote), "{wrote:?}");
        for p in ["p1", "p2"] {
            assert_eq!(alto_of(&comp, p).await, alto_of(&flat, p).await);
        }
        // what nobody asked for did not run
        assert_eq!(NOTES.load(SeqCst), 0);
        let names = store::names(&comp).await.unwrap();
        assert!(
            names
                .iter()
                .all(|n| only_the_outer_ones(std::slice::from_ref(n))),
            "{names:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_step_that_fails_leaves_no_file_of_the_inner_recipe_and_the_resume_finishes_the_pages()
     {
        let input = mem();
        for n in ["p1.jpg", "p2.jpg"] {
            let mut b = jpeg();
            b.push(0);
            input.write(n, b).await.unwrap();
        }
        let (flat, out) = (unique_store(), unique_store());
        assert!(chain(FLAT, &input, &flat, &[], false).await.unwrap());
        store::kill::written(&out);
        LATE_FAILS.store(true, SeqCst);
        let first = chain(&composed(2), &input, &out, &[], false).await;
        LATE_FAILS.store(false, SeqCst);
        assert!(!first.unwrap(), "the pages should have failed");
        let wrote = store::kill::written(&out);
        assert!(only_the_outer_ones(&wrote), "{wrote:?}");
        assert!(!exists(&out, "p1.alto.xml").await && !exists(&out, "p2.alto.xml").await);
        // the resume: the same recipe over the same folder
        assert!(chain(&composed(2), &input, &out, &[], false).await.unwrap());
        let wrote = store::kill::written(&out);
        assert!(only_the_outer_ones(&wrote), "{wrote:?}");
        for p in ["p1", "p2"] {
            assert_eq!(alto_of(&out, p).await, alto_of(&flat, p).await);
        }
        // pages that are done are not run again, and only the outermost outputs say so
        let before = store::kill::written(&out);
        assert!(before.is_empty());
        assert!(chain(&composed(2), &input, &out, &[], false).await.unwrap());
        let wrote = store::kill::written(&out);
        assert!(
            wrote
                .iter()
                .all(|n| n == "summary.json" || n == "composition.json"),
            "{wrote:?}"
        );
        assert_eq!(NOTES.load(SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn each_page_says_with_which_composition_it_was_made_and_a_resume_keeps_only_those_of_this_one()
     {
        let input = folder(&["p1.jpg", "p2.jpg"]).await;
        let out = unique_store();
        assert!(chain(&composed(2), &input, &out, &[], false).await.unwrap());
        let was = text(&out, "composition.json").await;
        assert!(
            was.contains("\"inner\"")
                && was.contains("\"version\": 2")
                && was.contains("fingerprint"),
            "{was}"
        );
        let s: serde_json::Value = serde_json::from_str(&text(&out, "summary.json").await).unwrap();
        assert_eq!(s["composition"]["parts"][0]["recipe"], "inner");
        assert!(
            text(&out, "p1.composition.json")
                .await
                .contains("fingerprint")
        );
        // another version, or another value: the pages are not this run's, and nothing is touched
        for (recipe, params) in [
            (composed(1), vec![]),
            (composed(2), vec!["n=2".to_string()]),
        ] {
            let e = chain(&recipe, &input, &out, &params, false)
                .await
                .unwrap_err();
            assert!(e.contains("2 pages") && e.contains("composition"), "{e}");
        }
        assert_eq!(text(&out, "composition.json").await, was);
        // `--force` for one page only: the other is left with its stamp, and the folder is refused again, not taken for the new one's
        assert!(
            chain_only(&composed(1), &input, &out, &[], true, Some(1))
                .await
                .unwrap()
        );
        let e = chain(&composed(1), &input, &out, &[], false)
            .await
            .unwrap_err();
        assert!(e.contains("1 pages"), "{e}");
        assert!(chain(&composed(1), &input, &out, &[], true).await.unwrap());
        assert!(chain(&composed(1), &input, &out, &[], false).await.unwrap());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pages_of_the_same_recipe_written_flat_are_not_taken_for_a_composed_ones() {
        let input = folder(&["p1.jpg"]).await;
        let out = unique_store();
        assert!(chain(FLAT, &input, &out, &[], false).await.unwrap());
        let e = chain(&composed(2), &input, &out, &[], false)
            .await
            .unwrap_err();
        assert!(e.contains("1 pages"), "{e}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_flat_run_over_composed_pages_is_refused_and_with_force_takes_their_stamp_away() {
        let input = folder(&["p1.jpg"]).await;
        let out = unique_store();
        assert!(chain(&composed(2), &input, &out, &[], false).await.unwrap());
        // the same recipe written flat is not the one that made them
        let e = chain(FLAT, &input, &out, &[], false).await.unwrap_err();
        assert!(e.contains("1 pages"), "{e}");
        assert!(chain(FLAT, &input, &out, &[], true).await.unwrap());
        assert!(!exists(&out, "p1.composition.json").await);
        // so the page is not taken for a composed one when that comes again
        let e = chain(&composed(2), &input, &out, &[], false)
            .await
            .unwrap_err();
        assert!(e.contains("1 pages"), "{e}");
        assert!(chain(&composed(2), &input, &out, &[], true).await.unwrap());
        assert!(chain(&composed(2), &input, &out, &[], false).await.unwrap());
    }

    /// A composed run is stopped after each of its writes; a flat run, or the same again, comes next. A page ends with its stamp only if a composed run made it.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_stamp_of_a_page_tells_who_made_it_whatever_write_a_run_was_stopped_after() {
        let input = folder(&["p1.jpg"]).await;
        let mut wrong = vec![];
        for k in 0..10 {
            for next_flat in [false, true] {
                let out = unique_store();
                store::kill::after(&out, Some(k));
                let _ = chain(&composed(2), &input, &out, &[], false).await;
                store::kill::after(&out, None);
                let next = if next_flat {
                    FLAT.to_string()
                } else {
                    composed(2)
                };
                let mut ok = chain(&next, &input, &out, &[], false).await;
                if !matches!(ok, Ok(true)) {
                    ok = chain(&next, &input, &out, &[], true).await;
                }
                let names = store::names(&out).await.unwrap();
                let (alto, stamp) = (
                    names.contains(&"p1.alto.xml".to_string()),
                    names.contains(&"p1.composition.json".to_string()),
                );
                let open = names.iter().any(|n| n.starts_with(OPEN));
                if !matches!(ok, Ok(true)) || !alto || stamp == next_flat || open {
                    wrong.push(format!("stopped after {k}, then flat {next_flat}: {ok:?}, alto {alto}, stamp {stamp}, open {open}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn the_name_composition_is_not_for_an_output() {
        let r = Recipe::from_yaml(
            "name: t\nversion: 1\nmeter: page\ninputs: [{name: p, type: image}]\noutputs: [{name: composition, type: json, wire: a.j}]\nnodes:\n  - {id: a, name: x, inputs: {i: input.p}, outputs: {j: json}}\n",
        )
        .unwrap();
        assert!(writable(&r).unwrap_err().contains("composition"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_recipe_without_such_a_step_writes_no_composition_file() {
        let input = folder(&["p1.jpg"]).await;
        let out = unique_store();
        assert!(chain(FLAT, &input, &out, &[], false).await.unwrap());
        assert!(!exists(&out, "composition.json").await);
        let s: serde_json::Value = serde_json::from_str(&text(&out, "summary.json").await).unwrap();
        assert!(s.get("composition").is_none());
    }

    /// `f.read` makes text of an image, `f.report` makes a file of it with the extension its option says.
    struct Filer;
    static REPORTS: AtomicUsize = AtomicUsize::new(0);
    impl TransformSet for Filer {
        fn signatures(&self) -> BTreeMap<String, archaic_recipes_core::TransformSig> {
            let sig = |i: PortType, o: PortType| archaic_recipes_core::TransformSig {
                inputs: [("in".to_string(), i)].into(),
                outputs: [("out".to_string(), o)].into(),
            };
            [
                ("f.read".into(), sig(PortType::Image, PortType::Alto)),
                ("f.report".into(), sig(PortType::Alto, PortType::File)),
            ]
            .into()
        }
        fn apply(
            &self,
            name: &str,
            ins: &archaic_recipes_run::transform::Ports,
            params: &serde_json::Value,
            _: &archaic_recipes_run::transform::Deps,
            _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
        ) -> Result<archaic_recipes_run::transform::Applied, String> {
            let out = if name == "f.read" {
                Value::Alto(Arc::new("read".to_string().into()))
            } else {
                let ext = params["ext"].as_str().unwrap_or("pdf");
                // a report with its date, as a PDF has: its bytes differ at each run
                let body = format!(
                    "report {} of {}",
                    REPORTS.fetch_add(1, SeqCst),
                    ins["in"].alto_xml().unwrap()
                );
                Value::File(Arc::new(archaic_recipes_run::FileData::new(
                    ext,
                    body.into(),
                )?))
            };
            Ok(([("out".to_string(), out)].into(), None, None))
        }
    }

    fn filing(ext_values: &str) -> String {
        format!(
            "name: f
version: 1
meter: page
params:
  - {{name: ext, type: enum, default: pdf, values: [{ext_values}], doc: the extension}}
inputs: [{{name: scan, type: image}}]
outputs:
  - {{name: alto, type: alto, wire: r.out}}
  - {{name: report, type: file, wire: rep.out}}
nodes:
  - {{id: r, name: f.read, inputs: {{in: input.scan}}, outputs: {{out: alto}}}}
  - {{id: rep, name: f.report, params: {{ext: \"${{params.ext}}\"}}, inputs: {{in: r.out}}, outputs: {{out: file}}}}
"
        )
    }

    async fn file_run(
        input: &Operator,
        out: &Operator,
        ext: &str,
        force: bool,
    ) -> Result<bool, String> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let f = std::env::temp_dir().join(format!(
            "ar-file-{}-{}.yaml",
            std::process::id(),
            N.fetch_add(1, SeqCst)
        ));
        std::fs::write(&f, filing("pdf, xlsx, exe")).unwrap();
        let r = run_cmd(
            Arc::new(Filer),
            &read_recipe(&f).unwrap(),
            Input::Store(input.clone(), None),
            None,
            out.clone(),
            force,
            None,
            None,
            None,
            None,
            60,
            &[format!("ext={ext}")],
            None,
            None,
        )
        .await;
        std::fs::remove_file(&f).unwrap();
        r
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_output_is_written_by_its_own_extension_and_counted_by_resume_and_force() {
        let input = folder(&["p1.jpg", "p2.jpg"]).await;
        let out = mem();
        assert!(file_run(&input, &out, "pdf", false).await.unwrap());
        assert!(text(&out, "p1.report.pdf").await.ends_with(" of read"));
        assert!(exists(&out, "p2.report.pdf").await && exists(&out, "p1.alto.xml").await);
        // a page that is done is not run again: its file stays, whatever the option says now
        assert!(file_run(&input, &out, "xlsx", false).await.unwrap());
        assert!(exists(&out, "p1.report.pdf").await && !exists(&out, "p1.report.xlsx").await);
        // `--force` makes it again, and the file that the page's own note names, of the other extension, goes
        assert!(file_run(&input, &out, "xlsx", true).await.unwrap());
        assert!(exists(&out, "p1.report.xlsx").await && !exists(&out, "p1.report.pdf").await);
        assert!(
            text(&out, "p1.report.file.json")
                .await
                .contains("p1.report.xlsx")
        );
    }

    /// What a person put beside the files is theirs, whatever name it has: no run takes it away, by a pattern of extensions or any other.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_that_somebody_put_beside_the_output_stays_also_with_force() {
        let input = folder(&["p1.jpg"]).await;
        let out = mem();
        assert!(file_run(&input, &out, "pdf", false).await.unwrap());
        out.write("p1.report.csv", "corrected by hand")
            .await
            .unwrap();
        assert!(file_run(&input, &out, "pdf", true).await.unwrap());
        assert_eq!(text(&out, "p1.report.csv").await, "corrected by hand");
        assert!(exists(&out, "p1.report.pdf").await);
        // and one with the name of the file but another content, with no note that a run made it, is not overwritten unasked
        let alone = mem();
        alone.write("p1.report.pdf", "mine").await.unwrap();
        assert!(!file_run(&input, &alone, "pdf", false).await.unwrap());
        assert_eq!(text(&alone, "p1.report.pdf").await, "mine");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_with_an_extension_that_is_not_allowed_fails_its_page_and_writes_nothing_of_it()
    {
        let input = folder(&["p1.jpg"]).await;
        let out = mem();
        store::kill::written(&out);
        assert!(!file_run(&input, &out, "exe", false).await.unwrap());
        let wrote = store::kill::written(&out);
        assert!(wrote.iter().all(|n| n == "summary.json"), "{wrote:?}");
        assert!(!exists(&out, "p1.alto.xml").await && !exists(&out, "p1.report.exe").await);
        let s: serde_json::Value = serde_json::from_str(&text(&out, "summary.json").await).unwrap();
        assert!(
            s["pages_failed"][0]["error"]
                .as_str()
                .unwrap()
                .contains("exe"),
            "{s}"
        );
    }

    /// A run is stopped after each of its writes; the next run, with another extension or the same, with or without `--force`, ends with one report and no
    /// record of a page in the making.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_that_is_stopped_after_any_write_leaves_a_page_that_the_next_run_finishes() {
        let input = folder(&["p1.jpg"]).await;
        let mut stuck = vec![];
        for (first, second) in [("pdf", "pdf"), ("pdf", "xlsx")] {
            for force_first in [false, true] {
                for force_second in [false, true] {
                    for k in 0..14 {
                        let out = mem();
                        // something earlier, so that `--force` has a page to take
                        if force_first {
                            assert!(file_run(&input, &out, "pdf", false).await.unwrap());
                        }
                        store::kill::after(&out, Some(k));
                        let _ = file_run(&input, &out, first, force_first).await;
                        store::kill::after(&out, None);
                        let again = file_run(&input, &out, second, force_second).await;
                        let mut why = String::new();
                        if !matches!(again, Ok(true)) {
                            // what the message promises: `--force` replaces it
                            let forced = file_run(&input, &out, second, true).await;
                            why = format!("run again: {again:?}, with --force: {forced:?}; ");
                        }
                        let names = store::names(&out).await.unwrap();
                        let reports: Vec<_> = names
                            .iter()
                            .filter(|n| n.starts_with("p1.report.") && !n.ends_with(".file.json"))
                            .collect();
                        if reports.len() != 1 {
                            why += &format!("reports {reports:?}; ");
                        }
                        if names.iter().any(|n| n.starts_with(OPEN)) {
                            why += "a record of a page in the making is left; ";
                        }
                        if !why.is_empty() {
                            stuck.push(format!("{first}->{second} first force {force_first} then force {force_second}, stopped after {k}: {why}"));
                        }
                    }
                }
            }
        }
        assert!(
            stuck.is_empty(),
            "{} cases:\n{}",
            stuck.len(),
            stuck.join("\n")
        );
    }

    /// A file somebody put there with the name of a stamp is theirs: a flat run takes away only what carries our fingerprint.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_flat_run_leaves_a_file_with_the_name_of_a_stamp_that_is_not_one() {
        let input = folder(&["p1.jpg"]).await;
        let out = unique_store();
        out.write("p1.composition.json", "{\"mine\": 1}")
            .await
            .unwrap();
        assert!(chain(FLAT, &input, &out, &[], false).await.unwrap());
        assert_eq!(text(&out, "p1.composition.json").await, "{\"mine\": 1}");
        assert!(chain(FLAT, &input, &out, &[], true).await.unwrap());
        assert_eq!(text(&out, "p1.composition.json").await, "{\"mine\": 1}");
    }

    /// `--force` takes the old file of a `file` output by the page's note only: a file with the report's very name that no note names stays, and the words say so.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_with_the_name_of_the_report_that_no_note_names_stays_also_with_force() {
        let input = folder(&["p1.jpg"]).await;
        let out = mem();
        out.write("p1.report.pdf", "mine").await.unwrap();
        for force in [false, true] {
            assert!(!file_run(&input, &out, "pdf", force).await.unwrap());
            assert_eq!(text(&out, "p1.report.pdf").await, "mine");
            let s: serde_json::Value =
                serde_json::from_str(&text(&out, "summary.json").await).unwrap();
            let why = s["pages_failed"][0]["error"].as_str().unwrap();
            assert!(
                why.contains("Remove it") && !why.contains("--force"),
                "{why}"
            );
        }
    }

    /// A step that says in its stats that the reader cut a page's image off makes the run count the page, once, whether the step is the run's own or sits inside a
    /// recipe used as a step; a step that says nothing, or says it did not, counts nothing. The output `source` says it the old way, and the two never count a page twice.
    #[test]
    fn a_page_a_step_says_was_cut_off_is_counted_once() {
        use archaic_recipes_run::usage::{Kind, Outcome};
        let w = Arc::new(Writer::new(mem(), &[]));
        let sink = TruncatedSink(w.clone());
        let event = |page: &str, node: &str, stats: Option<serde_json::Value>| UsageEvent {
            run_id: "r".into(),
            page_id: page.into(),
            node: node.into(),
            kind: Kind::Transform,
            ms: 1,
            outcome: Outcome::Ok,
            url: None,
            service: None,
            tokens_in: None,
            tokens_out: None,
            stats,
        };
        sink.record(event(
            "a",
            "lines--to_page",
            Some(serde_json::json!({"truncated": true})),
        ));
        sink.record(event(
            "a",
            "other",
            Some(serde_json::json!({"truncated": true})),
        ));
        sink.record(event(
            "b",
            "to_page",
            Some(serde_json::json!({"truncated": false})),
        ));
        sink.record(event("c", "to_page", None));
        sink.record(event("d", "to_page", Some(serde_json::json!({"lines": 3}))));
        w.note_truncated("a");
        w.note_truncated("e");
        assert_eq!(*w.truncated.lock().unwrap(), ["a", "e"]);
    }

    /// A read of the stamp that fails is not "no stamp": the listing stops, and the page that a flat run makes fails, instead of a composed page being taken
    /// for a flat one's, or a composed stamp staying on a flat page.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stamp_that_cannot_be_read_stops_the_run_and_is_not_taken_for_none() {
        let input = folder(&["p1.jpg"]).await;
        let out = unique_store();
        assert!(chain(&composed(2), &input, &out, &[], false).await.unwrap());
        // in the listing
        store::kill::fail_next_read(&out, "p1.composition.json");
        let e = chain(FLAT, &input, &out, &[], false).await.unwrap_err();
        assert!(e.contains("the read failed"), "{e}");
        // the same read, then, finds a composed page and refuses it as it should
        let e = chain(FLAT, &input, &out, &[], false).await.unwrap_err();
        assert!(e.contains("1 pages"), "{e}");
        // while a flat run clears the page for `--force`, or writes it: the step fails and the stamp stays, to be told for what it is
        let flat = Recipe::from_yaml(FLAT).unwrap();
        let w = Writer::new(out.clone(), &flat.outputs);
        store::kill::fail_next_read(&out, "p1.composition.json");
        assert!(w.clear("p1").await.unwrap_err().contains("the read failed"));
        assert!(exists(&out, "p1.composition.json").await);
        store::kill::fail_next_read(&out, "p1.composition.json");
        let alto: BTreeMap<String, Value> = [(
            "late.alto".to_string(),
            Value::Alto(Arc::new("x".to_string().into())),
        )]
        .into();
        assert!(
            archaic_recipes_run::OutputWriter::write(&w, "p1", &alto)
                .await
                .is_err()
        );
        assert!(exists(&out, "p1.composition.json").await);
        assert!(chain(FLAT, &input, &out, &[], true).await.unwrap());
        assert!(!exists(&out, "p1.composition.json").await);
    }
}
