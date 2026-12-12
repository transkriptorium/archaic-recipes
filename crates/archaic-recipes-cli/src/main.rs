use archaic_recipes_core::{Catalogue, NodeKind, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::{
    JsonlSink, OutputWriter, PageInput, ServiceMap, UsageEvent, UsageSink, Value, run_with_timeout,
};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use futures::stream;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

/// A page whose shorter side is below this is degenerate (run_bne5): no services, an empty ALTO page.
const MIN_PAGE_SIDE: u32 = 32;

#[derive(Parser)]
#[command(name = "archaic-recipes", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a recipe over a directory of page images or a BNE parquet shard (columns image, issue_uuid, page).
    Run {
        recipe: PathBuf,
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        services: PathBuf,
        /// Append one JSON line per node call here.
        #[arg(long)]
        usage: Option<PathBuf>,
        /// Process only the first N pages.
        #[arg(long)]
        only: Option<usize>,
        /// Total seconds one service call may take before it counts as a retryable failure.
        #[arg(long, default_value_t = 600)]
        timeout_secs: u64,
    },
    /// Type-check a recipe against the node catalogue and the services file.
    Check {
        recipe: PathBuf,
        #[arg(long)]
        services: PathBuf,
    },
}

fn sig(i: &[(&str, PortType)], o: &[(&str, PortType)]) -> ServiceSig {
    let m = |p: &[(&str, PortType)]| p.iter().map(|(n, t)| (n.to_string(), *t)).collect();
    ServiceSig {
        inputs: m(i),
        outputs: m(o),
    }
}

/// What the recipe may name: the printed-docs services and transforms.
fn catalogue() -> Catalogue {
    use PortType::{Alto, Image, Json, Layout, PeroResult};
    let mut c = Catalogue::default();
    let s = &mut c.services;
    s.insert(
        "layout".into(),
        sig(&[("image", Image)], &[("regions", Layout)]),
    );
    s.insert(
        "pero".into(),
        sig(&[("image", Image)], &[("pero", PeroResult)]),
    );
    let pass_out = [("alto", Alto), ("extra", Json)];
    let t = &mut c.transforms;
    t.insert(
        "alto.merge".into(),
        sig(
            &[("pero", PeroResult), ("layout", Layout)],
            &[("alto", Alto)],
        ),
    );
    t.insert(
        "alto.to_v4".into(),
        sig(&[("alto", Alto)], &[("alto", Alto)]),
    );
    t.insert(
        "layout_fix".into(),
        sig(&[("alto", Alto), ("image", Image)], &[("alto", Alto)]),
    );
    t.insert(
        "describe".into(),
        sig(&[("alto", Alto), ("image", Image)], &pass_out),
    );
    t.insert(
        "tables".into(),
        sig(&[("alto", Alto), ("image", Image)], &[("alto", Alto)]),
    );
    t.insert(
        "abbr".into(),
        sig(&[("alto", Alto), ("image", Image)], &[("alto", Alto)]),
    );
    t.insert(
        "read_lines".into(),
        sig(
            &[("alto", Alto), ("image", Image), ("pero", PeroResult)],
            &pass_out,
        ),
    );
    t.insert(
        "watermark".into(),
        sig(&[("alto", Alto)], &[("alto", Alto)]),
    );
    t.insert(
        "finalise".into(),
        sig(&[("alto", Alto), ("pero_lines", Json)], &[("alto", Alto)]),
    );
    c
}

fn load(
    recipe: &Path,
    services: &Path,
) -> Result<(Recipe, archaic_recipes_core::Plan, ServiceMap), String> {
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
    let r = Recipe::from_yaml(&read(recipe)?).map_err(|e| e.to_string())?;
    let plan = check(&r, &catalogue()).map_err(|errs| {
        errs.iter()
            .map(|e| format!("{e:?}"))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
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
    for o in &r.outputs {
        if !["alto", "descriptions", "source"].contains(&o.name.as_str()) {
            return Err(format!(
                "recipe output `{}` is not supported by this CLI",
                o.name
            ));
        }
    }
    Ok((r, plan, map))
}

struct Null;
impl UsageSink for Null {
    fn record(&self, _: UsageEvent) {}
}

/// Writes `<out>/<pid>.alto.xml`, appends descriptions to `<out>/descriptions.jsonl`, and remembers truncated pages.
struct Writer {
    out: PathBuf,
    /// output name -> wire
    wires: BTreeMap<String, String>,
    descriptions: Mutex<std::fs::File>,
    truncated: Mutex<Vec<String>>,
}

impl OutputWriter for Writer {
    fn write(&self, pid: &str, outputs: &BTreeMap<String, Value>) -> std::io::Result<()> {
        let get = |name: &str| self.wires.get(name).and_then(|w| outputs.get(w));
        if let Some(Value::Alto(a)) = get("alto") {
            std::fs::write(self.out.join(format!("{pid}.alto.xml")), a.as_bytes())?;
        }
        if let Some(Value::Json(j)) = get("descriptions") {
            let mut f = self.descriptions.lock().unwrap();
            for d in j["descriptions"].as_array().into_iter().flatten() {
                writeln!(f, "{d}")?;
            }
        }
        if let Some(Value::PeroResult(p)) = get("source")
            && p["truncated"].as_bool() == Some(true)
        {
            self.truncated.lock().unwrap().push(pid.to_string());
        }
        Ok(())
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
type Pages = Box<dyn Iterator<Item = (String, Vec<u8>)>>;

/// Page id `<theme>__<uuid>__p<NNNN>` as run_bne5 builds it; theme is the shard name without its `-NNNNN-of-NNNNN`.
fn parquet_pages(path: &Path, skipped: Skipped) -> Result<Pages, String> {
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

fn dir_pages(dir: &Path) -> Result<Pages, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| ["jpg", "jpeg", "png"].contains(&e.to_lowercase().as_str()))
        })
        .collect();
    files.sort();
    Ok(Box::new(files.into_iter().filter_map(|p| {
        let id = p.file_stem()?.to_str()?.to_string();
        std::fs::read(&p)
            .map_err(|e| eprintln!("skipping {}: {e}", p.display()))
            .ok()
            .map(|b| (id, b))
    })))
}

/// Header-only size check; None when the header is unreadable (the services then decide).
fn size_of(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

async fn run_cmd(
    recipe: &Path,
    input: &Path,
    out: &Path,
    services: &Path,
    usage: Option<&Path>,
    only: Option<usize>,
    timeout_secs: u64,
) -> Result<bool, String> {
    let (r, plan, map) = load(recipe, services)?;
    let [input_decl] = r.inputs.as_slice() else {
        return Err("the recipe must have exactly one input".into());
    };
    if let Some(n) = r.nodes.iter().find(|n| {
        matches!(&n.kind, NodeKind::Transform { name } if archaic_recipes_run::transform::MODEL_TRANSFORMS.contains(&name.as_str()))
    }) && archaic_recipes_run::transform::vllm_url(&map).is_none()
    {
        return Err(format!("{}: no `vllm` service and no VLLM_URL", n.id));
    }
    let input_name = input_decl.name.clone();
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let w = Arc::new(Writer {
        out: out.to_path_buf(),
        wires: r
            .outputs
            .iter()
            .filter_map(|o| Some((o.name.clone(), o.wire.as_ref()?.from.clone())))
            .collect(),
        descriptions: Mutex::new(
            std::fs::File::create(out.join("descriptions.jsonl")).map_err(|e| e.to_string())?,
        ),
        truncated: Mutex::default(),
    });
    let skipped = Skipped::default();
    let pages = if input.is_dir() {
        dir_pages(input)?
    } else {
        parquet_pages(input, skipped.clone())?
    };
    let degenerate = Arc::new(Mutex::new(Vec::<String>::new()));
    let (w2, d2) = (w.clone(), degenerate.clone());
    let feed = pages
        .take(only.unwrap_or(usize::MAX))
        .filter_map(move |(id, bytes)| {
            if let Some((pw, ph)) = size_of(&bytes)
                && pw.min(ph) < MIN_PAGE_SIDE
            {
                let wrote = std::fs::write(
                    w2.out.join(format!("{id}.alto.xml")),
                    empty_alto(&id, pw, ph),
                );
                if let Err(e) = wrote {
                    eprintln!("{id}: {e}");
                }
                d2.lock().unwrap().push(id);
                return None;
            }
            Some(PageInput {
                id,
                inputs: BTreeMap::from([(
                    input_name.clone(),
                    Value::Image(Arc::new(Bytes::from(bytes))),
                )]),
            })
        });
    let sink: Arc<dyn UsageSink> = match usage {
        Some(p) => Arc::new(JsonlSink::new(p).map_err(|e| format!("{}: {e}", p.display()))?),
        None => Arc::new(Null),
    };
    let s = run_with_timeout(
        &plan,
        stream::iter(feed),
        &map,
        sink,
        &*w,
        std::time::Duration::from_secs(timeout_secs),
    )
    .await;
    let summary = serde_json::json!({
        "pages_ok": s.pages_ok,
        "pages_failed": s.pages_failed.iter().map(|(p, e)| serde_json::json!({"page_id": p, "error": e})).collect::<Vec<_>>(),
        "degenerate_pages": *degenerate.lock().unwrap(),
        "skipped_rows": skipped.lock().unwrap().iter().map(|(r, e)| serde_json::json!({"row": r, "error": e})).collect::<Vec<_>>(),
        "truncated_pages": *w.truncated.lock().unwrap(),
        "per_node_ms": s.per_node_ms,
    });
    std::fs::write(
        out.join("summary.json"),
        serde_json::to_vec_pretty(&summary).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    eprintln!(
        "{} pages ok, {} failed, {} degenerate, {} truncated",
        s.pages_ok,
        s.pages_failed.len(),
        degenerate.lock().unwrap().len(),
        w.truncated.lock().unwrap().len()
    );
    Ok(s.pages_failed.is_empty())
}

#[tokio::main]
async fn main() -> ExitCode {
    let res = match Cli::parse().cmd {
        Cmd::Check { recipe, services } => load(&recipe, &services).map(|(r, plan, map)| {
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
            services,
            usage,
            only,
            timeout_secs,
        } => {
            run_cmd(
                &recipe,
                &input,
                &out,
                &services,
                usage.as_deref(),
                only,
                timeout_secs,
            )
            .await
        }
    };
    match res {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}
