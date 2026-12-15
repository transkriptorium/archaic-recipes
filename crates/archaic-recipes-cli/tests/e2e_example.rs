//! The public example end to end: the CLI runs `examples/pero-basic` against a mock PERO service that replays a recorded reply.
use axum::{Router, response::Json};
use serde_json::Value;
use std::path::PathBuf;

fn example() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/pero-basic")
}

#[tokio::test(flavor = "multi_thread")]
async fn pero_basic_writes_the_pero_alto_for_the_recorded_page() {
    let fx = example().join("fixtures");
    let reply: Value =
        serde_json::from_slice(&std::fs::read(fx.join("page.pero.json")).unwrap()).unwrap();
    let served = reply.clone();
    let app = Router::new().fallback(move || {
        let r = served.clone();
        async move { Json(r) }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let work = std::env::temp_dir().join(format!("ar-example-{}", std::process::id()));
    let (input, out) = (work.join("in"), work.join("out"));
    std::fs::create_dir_all(&input).unwrap();
    std::fs::copy(fx.join("page.jpg"), input.join("page.jpg")).unwrap();
    std::fs::write(work.join("services.yaml"), format!("pero: {url}\n")).unwrap();
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_archaic-recipes"))
        .args(["run"])
        .arg(example().join("recipe.yaml"))
        .arg("--input")
        .arg(&input)
        .arg("--out")
        .arg(&out)
        .arg("--services")
        .arg(work.join("services.yaml"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));

    let alto = std::fs::read_to_string(out.join("page.alto.xml")).unwrap();
    assert_eq!(alto, reply["alto"].as_str().unwrap());
    let ids = reply["ids"].as_array().unwrap();
    assert_eq!(alto.matches("<TextLine ").count(), ids.len());
    let s: Value =
        serde_json::from_slice(&std::fs::read(out.join("summary.json")).unwrap()).unwrap();
    assert_eq!(s["pages_ok"], 1);
    assert_eq!(s["truncated_pages"].as_array().unwrap().len(), 0);
    std::fs::remove_dir_all(&work).ok();
}

#[test]
fn requirements_for_pero_basic_lists_pero_and_the_recipe_name() {
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_archaic-recipes"))
        .arg("requirements")
        .arg(example().join("recipe.yaml"))
        .output()
        .unwrap();
    assert!(o.status.success());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"recipe":"pero-basic","models":{},"services":{"pero":{"concurrency":2}}})
    );
}
