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

/// The public set makes no pages: a recipe with one is refused by name before any page runs, and only when the steps are asked for.
#[test]
fn a_type_nobody_can_show_is_refused_only_with_steps() {
    let work = std::env::temp_dir().join(format!("ar-steps-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let services = work.join("services.yaml");
    std::fs::write(&services, "pero: http://127.0.0.1:9\n").unwrap();
    let cli = |args: &[&str]| {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_archaic-recipes"));
        c.arg(args[0]).arg(example().join("recipe.yaml"));
        c.arg("--services").arg(&services).args(&args[1..]);
        c.output().unwrap()
    };
    assert!(cli(&["check"]).status.success());
    let (input, out) = (example().join("fixtures"), work.join("out"));
    let run = [
        "run",
        "--input",
        input.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--steps",
        work.to_str().unwrap(),
    ];
    for args in [&["check", "--steps"][..], &run[..]] {
        let o = cli(args);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            !o.status.success() && err.contains("how to show a `"),
            "{err}"
        );
    }
    std::fs::remove_dir_all(&work).ok();
}

/// A recipe whose one step is `pero-basic`, found beside it, gives the same ALTO as `pero-basic` run alone, and only its own outputs are in `--out`.
#[tokio::test(flavor = "multi_thread")]
async fn a_recipe_that_names_pero_basic_as_a_step_gives_its_alto_and_nothing_else() {
    let fx = example().join("fixtures");
    let reply: Value =
        serde_json::from_slice(&std::fs::read(fx.join("page.pero.json")).unwrap()).unwrap();
    let app = Router::new().fallback(move || {
        let r = reply.clone();
        async move { Json(r) }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let work = std::env::temp_dir().join(format!("ar-compose-e2e-{}", std::process::id()));
    let (input, recipes) = (work.join("in"), work.join("recipes"));
    std::fs::create_dir_all(&input).unwrap();
    std::fs::create_dir_all(recipes.join("pero-basic")).unwrap();
    std::fs::create_dir_all(recipes.join("outer")).unwrap();
    std::fs::copy(fx.join("page.jpg"), input.join("page.jpg")).unwrap();
    std::fs::copy(
        example().join("recipe.yaml"),
        recipes.join("pero-basic/recipe.yaml"),
    )
    .unwrap();
    std::fs::write(
        recipes.join("outer/recipe.yaml"),
        "name: outer\nversion: 1\nmeter: page\ninputs: [{name: scan, type: image}]\noutputs: [{name: alto, type: alto, wire: read.alto}]\nnodes:\n  - {id: read, recipe: pero-basic, version: 1, inputs: {pages: input.scan}, outputs: {alto: alto}}\n",
    )
    .unwrap();
    std::fs::write(work.join("services.yaml"), format!("pero: {url}\n")).unwrap();
    let cli = |args: &[&std::ffi::OsStr]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_archaic-recipes"))
            .args(args)
            .output()
            .unwrap()
    };
    let (outer, services, out) = (
        recipes.join("outer/recipe.yaml"),
        work.join("services.yaml"),
        work.join("out"),
    );
    let os = |s: &'static str| std::ffi::OsStr::new(s);
    let o = cli(&[
        os("run"),
        outer.as_os_str(),
        os("--input"),
        input.as_os_str(),
        os("--out"),
        out.as_os_str(),
        os("--services"),
        services.as_os_str(),
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let alto = std::fs::read_to_string(out.join("page.alto.xml")).unwrap();
    let reply: Value =
        serde_json::from_slice(&std::fs::read(fx.join("page.pero.json")).unwrap()).unwrap();
    assert_eq!(alto, reply["alto"].as_str().unwrap());
    let mut names: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        // the store's own folder for files in the making
        .filter(|n| n != ".archaic-tmp")
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "composition.json",
            "page.alto.xml",
            "page.composition.json",
            "summary.json"
        ]
    );
    // the requirements are the inner recipe's service, and a missing recipe is said
    let o = cli(&[os("requirements"), outer.as_os_str()]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        v["services"],
        serde_json::json!({"pero": {"concurrency": 2}})
    );
    std::fs::remove_dir_all(recipes.join("pero-basic")).unwrap();
    let o = cli(&[os("check"), outer.as_os_str()]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("pero-basic"));
    std::fs::remove_dir_all(&work).ok();
}
