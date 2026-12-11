use axum::{
    Router,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Json},
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

/// Same pin as FIXED_DATE in oracle/record_fixtures.py.
const DATE: &str = "2026-01-01T00:00:00";
const SAMPLE_PERO: &str =
    include_str!("../../archaic-recipes-transforms/tests/data/sample.pero.xml");
const SAMPLE_MERGED: &str =
    include_str!("../../archaic-recipes-transforms/tests/data/sample.merged.alto.xml");

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A mock service: `f(page id, request path)`; Err becomes a 500. The request body is read so the client never sees a reset.
async fn serve(
    f: impl Fn(&str, &str) -> Result<Value, String> + Clone + Send + Sync + 'static,
) -> String {
    serve_body(move |pid, path, _| f(pid, path)).await
}

/// `serve` whose handler also sees the request body.
async fn serve_body(
    f: impl Fn(&str, &str, &[u8]) -> Result<Value, String> + Clone + Send + Sync + 'static,
) -> String {
    let app = Router::new()
        .fallback(move |uri: Uri, h: HeaderMap, body: axum::body::Bytes| {
            let f = f.clone();
            async move {
                let pid = h["x-page-id"].to_str().unwrap().to_string();
                match f(&pid, uri.path(), &body) {
                    Ok(v) => Json(v).into_response(),
                    Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
                }
            }
        })
        .layer(axum::extract::DefaultBodyLimit::disable());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

fn services_yaml(layout: &str, pero: &str, pass: &str) -> String {
    format!("layout: {layout}\npero: {pero}\nabbr: &p {pass}\ntables: *p\ndescribe: *p\n")
}

/// The shipped recipe with the finalise date pinned.
fn pinned_recipe(dir: &Path) -> PathBuf {
    let mut r: serde_yaml::Value = serde_yaml::from_str(
        &std::fs::read_to_string(repo().join("recipes/printed-docs/recipe.yaml")).unwrap(),
    )
    .unwrap();
    for n in r["nodes"].as_sequence_mut().unwrap() {
        if n["id"] == "finalise" {
            n["params"] = serde_yaml::from_str(&format!("{{date: \"{DATE}\"}}")).unwrap();
        }
    }
    let p = dir.join("recipe.yaml");
    std::fs::write(&p, serde_yaml::to_string(&r).unwrap()).unwrap();
    p
}

async fn cli(args: Vec<String>) -> Output {
    cli_env(args, None).await
}

async fn cli_env(args: Vec<String>, layout_url: Option<String>) -> Output {
    tokio::task::spawn_blocking(move || {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_archaic-recipes"));
        // the decode-only slice of the model's tokenizer that the recorded answers need
        c.args(args).env_remove("LAYOUT_URL").env(
            "QWEN_TOKENIZER",
            repo().join("fixtures/bne/tokenizer.min.json"),
        );
        if let Some(u) = layout_url {
            c.env("LAYOUT_URL", u);
        }
        c.output().unwrap()
    })
    .await
    .unwrap()
}

/// The layout service as layout_fix's tier 2 sees it: crops carry no page id, so each recorded call is found by its crop size (unique over the 32 calls).
async fn tier2_layout(rec: &Path, pids: &[String]) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let mut by_size = std::collections::HashMap::new();
    for pid in pids {
        let Ok(s) = std::fs::read_to_string(rec.join(format!("{pid}.layoutfix_calls.json"))) else {
            continue;
        };
        let calls: Vec<Value> = serde_json::from_str(&s).unwrap();
        for c in calls {
            let size = (
                c["size"][0].as_u64().unwrap(),
                c["size"][1].as_u64().unwrap(),
            );
            assert!(
                by_size.insert(size, c["regions"].clone()).is_none(),
                "crop size {size:?} is not unique"
            );
        }
    }
    let by_size = Arc::new(by_size);
    let (served, misses) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (sv, ms) = (served.clone(), misses.clone());
    let app = Router::new()
        .fallback(move |body: axum::body::Bytes| {
            let (by_size, sv, ms) = (by_size.clone(), sv.clone(), ms.clone());
            async move {
                let im = image::load_from_memory(&body).unwrap();
                match by_size.get(&(u64::from(im.width()), u64::from(im.height()))) {
                    Some(r) => {
                        sv.fetch_add(1, SeqCst);
                        Json(json!({ "regions": r })).into_response()
                    }
                    None => {
                        ms.fetch_add(1, SeqCst);
                        (StatusCode::NOT_FOUND, "unrecorded crop").into_response()
                    }
                }
            }
        })
        .layer(axum::extract::DefaultBodyLimit::disable());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, served, misses)
}

async fn run_cli(
    recipe: &Path,
    input: &Path,
    out: &Path,
    services: &str,
    extra: &[&str],
) -> Output {
    run_cli_env(recipe, input, out, services, extra, None).await
}

async fn run_cli_env(
    recipe: &Path,
    input: &Path,
    out: &Path,
    services: &str,
    extra: &[&str],
    layout_url: Option<String>,
) -> Output {
    let sp = out.parent().unwrap().join("services.yaml");
    std::fs::write(&sp, services).unwrap();
    let mut a: Vec<String> = [
        "run",
        recipe.to_str().unwrap(),
        "--input",
        input.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--services",
        sp.to_str().unwrap(),
    ]
    .map(String::from)
    .into();
    a.extend(extra.iter().map(|s| s.to_string()));
    cli_env(a, layout_url).await
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("archaic-recipes-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn summary(out: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(out.join("summary.json")).unwrap()).unwrap()
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x * 4) as u8, (y * 4) as u8, (x ^ y) as u8])
    });
    let mut b = std::io::Cursor::new(vec![]);
    img.write_to(&mut b, image::ImageFormat::Jpeg).unwrap();
    b.into_inner()
}

/// A vLLM server that answers every chat request with the same one-token reading.
async fn canned_vllm() -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            Json(json!({"choices": [{"message": {"content": "Hola"}, "finish_reason": "stop",
                                     "logprobs": {"content": [{"token": "token_id:1", "logprob": -0.1}]}}],
                        "usage": {"prompt_tokens": 5}}))
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

/// Services that answer with canned, well-formed responses (no fixtures needed).
async fn synthetic(truncated: bool) -> String {
    let layout = serve(move |_, _| {
        Ok(json!({"W": 800, "H": 1000, "seconds": 0.0, "regions": [], "truncated": truncated}))
    })
    .await;
    let pero = serve(move |_, _| {
        Ok(json!({"alto": SAMPLE_PERO, "W": 800, "H": 1000, "format": "JPEG", "truncated": truncated,
                  "ids": ["L0", "L1", "L2"], "raw": {"L0": "Hola", "L1": "BNE", "L2": "otra"}}))
    })
    .await;
    let pass = serve(|pid, path| {
        let extra = match path.rsplit('/').next().unwrap() {
            "read_lines" => json!({"pero_fallback_ids": ["L1"]}),
            "describe" => json!({"descriptions": [{"page_key": pid, "region_id": "r1"}]}),
            _ => json!({}),
        };
        Ok(json!({"alto": SAMPLE_MERGED, "extra": extra, "stats": {}}))
    })
    .await;
    services_yaml(&layout, &pero, &pass) + &format!("vllm: {}\n", canned_vllm().await)
}

#[tokio::test(flavor = "multi_thread")]
async fn degenerate_page_gives_empty_alto_with_size() {
    let d = tmp("degenerate");
    let (imgs, out) = (d.join("in"), d.join("out"));
    std::fs::create_dir_all(&imgs).unwrap();
    let mut png = std::io::Cursor::new(vec![]);
    image::RgbImage::new(40, 3)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    std::fs::write(imgs.join("th__u__p0001.png"), png.into_inner()).unwrap();
    // A service that was never started: a degenerate page must not call it.
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let o = run_cli(
        &pinned_recipe(&d),
        &imgs,
        &out,
        &(services_yaml(&dead, &dead, &dead) + &format!("vllm: {dead}\n")),
        &[],
    )
    .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let alto = std::fs::read_to_string(out.join("th__u__p0001.alto.xml")).unwrap();
    assert!(
        alto.contains(r#"HEIGHT="3" WIDTH="40""#) && !alto.contains("TextBlock"),
        "{alto}"
    );
    let s = summary(&out);
    assert_eq!(s["degenerate_pages"], json!(["th__u__p0001"]));
    assert_eq!(s["pages_failed"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn truncated_image_is_flagged_not_failed() {
    let d = tmp("truncated");
    let (imgs, out) = (d.join("in"), d.join("out"));
    std::fs::create_dir_all(&imgs).unwrap();
    let full = jpeg(320, 64);
    std::fs::write(imgs.join("th__u__p0002.jpg"), &full[..full.len() * 7 / 10]).unwrap();
    let o = run_cli(
        &pinned_recipe(&d),
        &imgs,
        &out,
        &synthetic(true).await,
        &["--usage", d.join("usage.jsonl").to_str().unwrap()],
    )
    .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let s = summary(&out);
    assert_eq!(s["truncated_pages"], json!(["th__u__p0002"]));
    assert_eq!(s["pages_failed"], json!([]));
    let alto = std::fs::read_to_string(out.join("th__u__p0002.alto.xml")).unwrap();
    // The mock passes after watermark return fixed ALTO, so finalise's effect is covered in the transforms tests; here it must run, in order.
    let nodes: Vec<String> = std::fs::read_to_string(d.join("usage.jsonl"))
        .unwrap()
        .lines()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["node"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    let at = |n: &str| nodes.iter().position(|x| x == n).unwrap();
    assert!(
        at("watermark") < at("finalise") && at("finalise") < at("abbr"),
        "{nodes:?}"
    );
    assert!(alto.contains("<TextLine"));
    assert_eq!(
        std::fs::read_to_string(out.join("descriptions.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn parquet_shard_gives_page_ids_and_only_limits() {
    use parquet::{
        data_type::{ByteArray, ByteArrayType, Int64Type},
        file::writer::SerializedFileWriter,
        schema::parser::parse_message_type,
    };
    let d = tmp("parquet");
    let path = d.join("theme-00000-of-00002.parquet");
    let schema = std::sync::Arc::new(
        parse_message_type("message m { required group image { required binary bytes; } required binary issue_uuid (UTF8); required int64 page; }").unwrap(),
    );
    let mut w = SerializedFileWriter::new(
        std::fs::File::create(&path).unwrap(),
        schema,
        Default::default(),
    )
    .unwrap();
    let mut rg = w.next_row_group().unwrap();
    let mut c = rg.next_column().unwrap().unwrap();
    c.typed::<ByteArrayType>()
        .write_batch(
            &[
                ByteArray::from(jpeg(320, 64)),
                ByteArray::from(jpeg(320, 64)),
            ],
            None,
            None,
        )
        .unwrap();
    c.close().unwrap();
    let mut c = rg.next_column().unwrap().unwrap();
    c.typed::<ByteArrayType>()
        .write_batch(&[ByteArray::from("uu"), ByteArray::from("uu")], None, None)
        .unwrap();
    c.close().unwrap();
    let mut c = rg.next_column().unwrap().unwrap();
    c.typed::<Int64Type>()
        .write_batch(&[7, 8], None, None)
        .unwrap();
    c.close().unwrap();
    rg.close().unwrap();
    w.close().unwrap();
    let out = d.join("out");
    let o = run_cli(
        &pinned_recipe(&d),
        &path,
        &out,
        &synthetic(false).await,
        &["--only", "1"],
    )
    .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(out.join("theme__uu__p0007.alto.xml").exists());
    assert!(!out.join("theme__uu__p0008.alto.xml").exists());
    assert_eq!(summary(&out)["truncated_pages"], json!([]));
    assert_eq!(summary(&out)["skipped_rows"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn check_reports_a_service_missing_from_the_services_file() {
    let d = tmp("check");
    std::fs::write(d.join("s.yaml"), "layout: http://127.0.0.1:1\n").unwrap();
    let recipe = repo().join("recipes/printed-docs/recipe.yaml");
    let o = cli(vec![
        "check".into(),
        recipe.to_str().unwrap().into(),
        "--services".into(),
        d.join("s.yaml").to_str().unwrap().into(),
    ])
    .await;
    assert!(
        !o.status.success() && String::from_utf8_lossy(&o.stderr).contains("service `pero`"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let ok = cli(vec![
        "check".into(),
        recipe.to_str().unwrap().into(),
        "--services".into(),
        repo()
            .join("recipes/printed-docs/services.example.yaml")
            .to_str()
            .unwrap()
            .into(),
    ])
    .await;
    assert!(ok.status.success());
}

/// Replays fixtures/bne/recorded (layout, PERO and the pass responses; layout_fix and read_lines run for real, their tier-2 and model calls replayed) and demands the Python pipeline's final ALTO byte for byte. The downstream passes replay recorded answers, so the run also checks that all 32 recorded tier-2 calls were served.
#[tokio::test(flavor = "multi_thread")]
async fn recorded_pages_match_the_final_oracle() {
    let fx = repo().join("fixtures/bne");
    let rec = fx.join("recorded");
    let pids: Vec<String> = {
        let mut v: Vec<String> = std::fs::read_dir(fx.join("pages"))
            .unwrap()
            .filter_map(|e| Some(e.ok()?.path().file_stem()?.to_str()?.to_string()))
            .collect();
        v.sort();
        v
    };
    const PASSES: [&str; 6] = [
        "layout_fix",
        "read_lines",
        "watermark",
        "abbr",
        "tables",
        "describe",
    ];
    let have = |pid: &str| {
        PASSES
            .iter()
            .all(|p| rec.join(format!("{pid}.pass.{p}.json")).exists())
            && fx.join(format!("oracle/{pid}.final.alto.xml")).exists()
    };
    if !pids.iter().any(|p| have(p)) {
        assert!(
            std::env::var_os("CI").is_none(),
            "no pass fixtures but CI is set"
        );
        eprintln!(
            "SKIPPED recorded e2e: no pass fixtures yet (run oracle/record_fixtures.py --passes on the GPU host)"
        );
        return;
    }
    let missing: Vec<_> = pids.iter().filter(|p| !have(p)).collect();
    assert!(
        missing.is_empty(),
        "pass fixtures are incomplete (CI={:?}): {missing:?}",
        std::env::var_os("CI")
    );
    let replay = |name: &'static str| {
        let rec = rec.clone();
        move |pid: &str, path: &str| -> Result<Value, String> {
            let file = match name {
                "pass" => format!("{pid}.pass.{}.json", path.rsplit('/').next().unwrap()),
                n => format!("{pid}.{n}.json"),
            };
            std::fs::read_to_string(rec.join(&file))
                .map_err(|e| format!("{file}: {e}"))
                .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
        }
    };
    // abbr is fed what read_lines, watermark and finalise made of layout_fix's output: keep the `alto` part of each of its requests
    let fed: Arc<Mutex<std::collections::BTreeMap<String, String>>> = Arc::default();
    let pass = {
        let (replay, fed) = (replay("pass"), fed.clone());
        serve_body(move |pid, path, body| {
            if path.ends_with("/abbr") {
                let t = String::from_utf8_lossy(body);
                let a = t.find("name=\"alto\"\r\n\r\n").unwrap() + "name=\"alto\"\r\n\r\n".len();
                let z = a + t[a..].find("\r\n--archaic-recipes-").unwrap();
                fed.lock()
                    .unwrap()
                    .insert(pid.to_string(), t[a..z].to_string());
            }
            replay(pid, path)
        })
        .await
    };
    // read_lines is a transform: the model server answers its recorded calls (images matched within the decode tolerance, see fixtures/bne/README.md)
    let vllm = {
        let calls: Vec<Value> = pids
            .iter()
            .flat_map(|pid| {
                let f = rec.join(format!("{pid}.read_lines.model_calls.json"));
                serde_json::from_slice::<Vec<Value>>(&std::fs::read(f).unwrap()).unwrap()
            })
            .collect();
        let app = archaic_recipes_testkit::mock_vllm(
            Arc::new(archaic_recipes_testkit::ModelCalls::from_values(calls)),
            archaic_recipes_testkit::PixelTol::Thumb(2.0),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        url
    };
    let services = services_yaml(
        &serve(replay("layout")).await,
        &serve(replay("pero")).await,
        &pass,
    ) + &format!("vllm: {vllm}\n");
    let d = tmp("recorded");
    let out = d.join("out");
    let (lu, served, misses) = tier2_layout(&rec, &pids).await;
    let o = run_cli_env(
        &pinned_recipe(&d),
        &fx.join("pages"),
        &out,
        &services,
        &[],
        Some(lu),
    )
    .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(summary(&out)["pages_failed"], json!([]));
    // layout_fix swallows a failed tier-2 call into tier 1, so count them: every one of the 32 recorded calls, no unrecorded one
    assert_eq!(
        (served.load(SeqCst), misses.load(SeqCst)),
        (32, 0),
        "tier-2 layout calls served / missed"
    );
    // and abbr must have been fed what the Python read_lines made of layout_fix's output, after watermark and finalise
    let fed = fed.lock().unwrap();
    for pid in &pids {
        let rl: Value = serde_json::from_str(
            &std::fs::read_to_string(rec.join(format!("{pid}.pass.read_lines.json"))).unwrap(),
        )
        .unwrap();
        let (stamped, _) =
            archaic_recipes_transforms::watermark(rl["alto"].as_str().unwrap(), pid).unwrap();
        let want = archaic_recipes_transforms::finalise(
            &stamped,
            &archaic_recipes_transforms::Provenance {
                date: DATE.into(),
                pero_line_ids: rl["extra"]["pero_fallback_ids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_string())
                    .collect(),
            },
        )
        .unwrap();
        assert!(
            fed.get(pid) == Some(&want),
            "{pid}: the ALTO abbr is fed differs from the Python read_lines chain"
        );
    }
    let mut want_desc = String::new();
    for pid in &pids {
        let got = std::fs::read_to_string(out.join(format!("{pid}.alto.xml"))).unwrap();
        let want =
            std::fs::read_to_string(fx.join(format!("oracle/{pid}.final.alto.xml"))).unwrap();
        assert!(
            got == want,
            "{pid}: final ALTO differs from the Python oracle"
        );
        let describe: Value = serde_json::from_str(
            &std::fs::read_to_string(rec.join(format!("{pid}.pass.describe.json"))).unwrap(),
        )
        .unwrap();
        for dsc in describe["extra"]["descriptions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            want_desc += &format!("{dsc}\n");
        }
    }
    assert_eq!(
        std::fs::read_to_string(out.join("descriptions.jsonl")).unwrap(),
        want_desc
    );
}
