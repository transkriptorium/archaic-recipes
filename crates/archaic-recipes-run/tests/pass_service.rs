//! The executor against the REAL services/pass_service.py (a subprocess), the path mocks cannot cover:
//! reqwest bodies, headers and multipart framing as the Python http.server reads them.
use archaic_recipes_core::{Catalogue, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::{OutputWriter, PageInput, ServiceMap, UsageEvent, UsageSink, Value, run};
use futures::stream;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

struct Null;
impl UsageSink for Null {
    fn record(&self, _: UsageEvent) {}
}

#[derive(Default)]
struct Keep(Mutex<BTreeMap<String, Value>>);
impl OutputWriter for Keep {
    fn write(&self, _: &str, o: &BTreeMap<String, Value>) -> std::io::Result<()> {
        self.0.lock().unwrap().extend(o.clone());
        Ok(())
    }
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_fix_through_the_real_pass_service() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let root =
        std::env::temp_dir().join(format!("archaic-recipes-pass-root-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let child = Command::new("uv")
        .args([
            "run",
            "--project",
            "services",
            "python",
            "services/pass_service.py",
        ])
        .current_dir(repo())
        .env("PASS_PORT", port.to_string())
        .env("PRINTAIC_ROOT", &root)
        .env_remove("VLLM_URL")
        .env_remove("TATR_URL")
        .env_remove("LAYOUT_URL")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(child) = child else {
        assert!(
            std::env::var_os("CI").is_none(),
            "uv is missing but CI is set"
        );
        eprintln!("SKIPPED: uv is not installed");
        return;
    };
    let _server = Server(child);
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let mut up = false;
    for _ in 0..600 {
        if client
            .get(format!("{base}/health"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            up = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(up, "pass_service did not come up");

    let fx = repo().join("fixtures/bne");
    let mut pids: Vec<String> = std::fs::read_dir(fx.join("pages"))
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path().file_stem()?.to_str()?.to_string()))
        .collect();
    pids.sort();
    // Recorded with a live layout service for tier 2; this server has none, so take a page that needed tier 1 only (and has orphans to fix).
    let load = |pid: &str| -> Option<serde_json::Value> {
        serde_json::from_str(
            &std::fs::read_to_string(fx.join(format!("recorded/{pid}.pass.layout_fix.json")))
                .ok()?,
        )
        .ok()
    };
    let pick = pids.iter().find_map(|p| {
        let r = load(p)?;
        (r["stats"]["tier2_blocks"].as_u64().unwrap_or(0) == 0
            && r["stats"]["orphan_lines"].as_u64().unwrap_or(0) > 0)
            .then(|| (p.clone(), r))
    });
    let Some((pid, want)) = pick else {
        assert!(
            std::env::var_os("CI").is_none(),
            "no tier-1 layout_fix fixture but CI is set"
        );
        eprintln!("SKIPPED: no recorded tier-1 layout_fix output");
        return;
    };

    let recipe = Recipe::from_yaml(concat!(
        "name: t\nversion: 1\nmeter: page\n",
        "inputs: [{name: alto, type: alto}, {name: image, type: image}]\n",
        "outputs: [{name: alto, type: alto, wire: lf.alto}]\n",
        "nodes:\n- {id: lf, service: layout_fix, path: /pass/layout_fix, ",
        "inputs: {alto: input.alto, image: input.image}, outputs: {alto: alto}}\n"
    ))
    .unwrap();
    let mut cat = Catalogue::default();
    cat.services.insert(
        "layout_fix".into(),
        ServiceSig {
            inputs: [
                ("alto".to_string(), PortType::Alto),
                ("image".to_string(), PortType::Image),
            ]
            .into(),
            outputs: [("alto".to_string(), PortType::Alto)].into(),
        },
    );
    let plan = check(&recipe, &cat).unwrap();
    let services = ServiceMap::from_yaml(&format!("layout_fix: {base}\n")).unwrap();
    let alto = std::fs::read_to_string(fx.join(format!("oracle/{pid}.merged.alto.xml"))).unwrap();
    let image = std::fs::read(fx.join(format!("pages/{pid}.jpg"))).unwrap();
    let page = PageInput {
        id: pid.clone(),
        inputs: [
            ("alto".to_string(), Value::Alto(Arc::new(alto))),
            ("image".to_string(), Value::Image(Arc::new(image.into()))),
        ]
        .into(),
    };
    let keep = Keep::default();
    let s = run(
        &plan,
        stream::iter([page]),
        &services,
        Arc::new(Null),
        &keep,
    )
    .await;
    assert!(s.pages_failed.is_empty(), "{:?}", s.pages_failed);
    let got = keep.0.lock().unwrap();
    let Some(Value::Alto(a)) = got.get("lf.alto") else {
        panic!("no lf.alto: {:?}", got.keys())
    };
    assert_eq!(a.as_str(), want["alto"].as_str().unwrap());
}
