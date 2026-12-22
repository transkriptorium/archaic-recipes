//! `archaic-recipes block`: one transform by its name, without a recipe.
mod common;
use common::{cli, tiles::png};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Dir {
    /// `in` holds two pages of 3 and 2 tiles.
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("ar-block-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("in")).unwrap();
        for (n, w) in [("p1.png", 30), ("p2.png", 20)] {
            std::fs::write(d.join("in").join(n), png(w, 20)).unwrap();
        }
        Dir(d)
    }
    fn at(&self, n: &str) -> String {
        self.0.join(n).to_str().unwrap().into()
    }
}

/// Every file under `dir` but the summary, whose times differ, and the run's lock.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let (mut out, mut todo) = (BTreeMap::new(), vec![dir.to_path_buf()]);
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                if !p.ends_with(".archaic-tmp") {
                    todo.push(p);
                }
            } else if !p.ends_with("summary.json") {
                let name = p.strip_prefix(dir).unwrap().to_path_buf();
                out.insert(name, std::fs::read(p).unwrap());
            }
        }
    }
    out
}

/// Exit code, standard output and standard error of `block`.
fn block(args: &[&str]) -> (i32, String, String) {
    let args: Vec<_> = ["block"].iter().chain(args).copied().collect();
    let o = cli(&args, &[]);
    let text = |b| String::from_utf8(b).unwrap();
    (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
}

#[test]
fn it_writes_what_a_recipe_of_one_node_writes() {
    let d = Dir::new("same");
    let recipe =
        common::recipe("{invert: true, fail: [1]}", "", "").replace("lines, type", "tiles, type");
    std::fs::write(d.at("r.yaml"), recipe).unwrap();
    let (i, a, b) = (d.at("in"), d.at("a"), d.at("b"));
    let o = cli(&["run", &d.at("r.yaml"), "--input", &i, "--out", &a], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let params = "{\"invert\": true, \"fail\": [1]}";
    let go = |more: &[&str]| {
        let mut args = vec!["test.tiles", "--input", &i, "--out", &b];
        args.extend(more);
        let (code, _, err) = block(&args);
        let s = std::fs::read(d.0.join("b/summary.json")).unwrap();
        let s: Value = serde_json::from_slice(&s).unwrap();
        assert_eq!(code, 0, "{err}");
        (s["pages_ok"].as_u64().unwrap(), s)
    };
    let (ok, s) = go(&["--params", params, "--memory-budget", "3M"]);
    assert_eq!((ok, &s["memory"]["budget_bytes"]), (2, &json!(3 << 20)));
    let (a, b) = (files(Path::new(&a)), files(Path::new(&b)));
    assert_eq!(a.len(), 2 + 3);
    assert_eq!(a, b);
    // resume and --force as in a run; the params from a file
    assert_eq!(go(&["--params", params]).0, 0);
    std::fs::write(d.at("p.json"), params).unwrap();
    let file = format!("@{}", d.at("p.json"));
    assert_eq!(go(&["--params", &file, "--force", "--only", "1"]).0, 1);
}

#[test]
fn documents_and_altos_go_in_and_out() {
    let d = Dir::new("docs");
    std::fs::write(d.at("p2.json"), "{\"a\": 1}").unwrap();
    let (i, o) = (d.at("in"), d.at("out"));
    let (code, _, err) = block(&[
        "test.doc",
        "--input",
        &i,
        "--tsdo",
        &d.at("p2.json"),
        "--out",
        &o,
    ]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read(d.0.join("out/p2.page.tsdo.json")).unwrap(),
        b"{\"a\": 1}"
    );
    // an ALTO has one name, whatever its port is called (a page under 32 px would get an empty one)
    std::fs::write(d.at("in/p1.png"), png(40, 40)).unwrap();
    let (code, _, err) = block(&["test.alto", "--input", &i, "--out", &o]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read(d.0.join("out/p1.alto.xml")).unwrap(),
        b"<alto/>"
    );
}

#[test]
fn without_input_it_describes_the_transform() {
    let (code, out, err) = block(&["test.tiles"]);
    assert_eq!(code, 0, "{err}");
    // the test harness writes before it
    let json = &out[out.find('{').unwrap()..];
    let v: Value = serde_json::from_str(json).unwrap();
    assert_eq!(v["name"], "test.tiles");
    assert_eq!(
        v["inputs"],
        json!({"image": {"type": "image", "many": false}})
    );
    assert_eq!(
        v["outputs"],
        json!({"tiles": {"type": "image", "many": true}})
    );
    assert_eq!(
        v["options"]["properties"]["fail"]["description"],
        "Tiles that fail"
    );
    // how to call it and what comes out, or why it needs a recipe
    let described = |name: &str| -> Value {
        let (code, out, _) = block(&[name]);
        assert_eq!(code, 0);
        serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap()
    };
    let run = |v: &Value| v["run"].as_str().unwrap_or_default().to_string();
    assert!(
        run(&v).ends_with(" block test.tiles --input <images> --out <folder>"),
        "{v}"
    );
    assert_eq!(
        v["files"],
        json!(["<page>/<name>.png", "<page>.tiles.jsonl"])
    );
    let v = described("test.doc");
    assert!(
        run(&v).ends_with(" --input <images> --tsdo <documents> --out <folder>"),
        "{v}"
    );
    assert_eq!(v["files"], json!(["<page>.page.tsdo.json"]));
    assert_eq!(described("test.alto")["files"], json!(["<page>.alto.xml"]));
    assert_eq!(
        described("test.size")["files"],
        json!(["<page>.size.json or, for a list, <page>.size.jsonl"])
    );
    for (name, why) in [
        ("test.pool", "`lines`"),
        ("test.model", "models:"),
        ("test.crop", "`crop`"),
        ("pero.to_doc", "`pero`"),
    ] {
        let v = described(name);
        assert!(v["run"].is_null() && v["files"].is_null(), "{v}");
        assert!(v["only_in_a_recipe"].as_str().unwrap().contains(why), "{v}");
    }
}

#[test]
fn without_a_name_it_lists_the_transforms() {
    let (code, out, err) = block(&[]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("test.tiles: image -> tiles (many)\n"), "{out}");
    assert!(
        out.contains("test.doc: image, page -> page\n")
            && out.contains("pero.to_doc: pero -> alto\n"),
        "{out}"
    );
    let (code, _, err) = block(&["--input", "a", "--out", "b"]);
    assert!(code == 2 && err.contains("NAME"), "{err}");
}

/// What it cannot do it says before it makes the output folder.
#[test]
fn it_refuses_with_a_reason() {
    let d = Dir::new("refuse");
    let (i, o) = (d.at("in"), d.at("out"));
    let run = |name: &str, more: &[&str]| {
        let mut args = vec![name, "--input", &i, "--out", &o];
        args.extend(more);
        let (code, _, err) = block(&args);
        assert_eq!(code, 2, "{err}");
        assert!(!Path::new(&o).exists(), "{name}");
        err
    };
    let e = run("test.tile", &[]);
    assert!(
        e.contains("`test.tile`") && e.contains("test.tiles") && e.contains("pero.to_doc"),
        "{e}"
    );
    for (name, port) in [
        ("test.pool", "`lines`"),
        ("test.two", "`b`"),
        ("test.crop", "`crop`"),
        ("test.names", "`source`"),
    ] {
        let e = run(name, &[]);
        assert!(e.contains(port), "{name}: {e}");
    }
    let e = run("test.model", &[]);
    assert!(e.contains("models:"), "{e}");
    let e = run("test.tiles", &["--params", "{\"flaten\": true}"]);
    assert!(e.contains("flaten"), "{e}");
    let e = run("test.tiles", &["--params", "{\"fail\": 3}"]);
    assert!(e.contains("/fail"), "{e}");
    for (bad, says) in [
        ("{", "--params"),
        ("@/no/such.json", "/no/such.json"),
        ("{\"invert\": \"${params.x}\"}", "params.x"),
    ] {
        let e = run("test.tiles", &["--params", bad]);
        assert!(e.contains(says), "{e}");
    }
    run("test.tiles", &["--concurrency", "0"]);
    // one of the two places alone
    let (code, _, err) = block(&["test.tiles", "--input", &i]);
    assert!(code == 2 && err.contains("--out"), "{err}");
    let (code, _, err) = block(&["test.tiles", "--force"]);
    assert!(code == 2 && err.contains("--input"), "{err}");
}
