//! The CLI of a host that brings the toy set of `tiles.rs`: this test binary runs itself, so each run is a process of its own with its own environment.
#![allow(dead_code)]
pub mod tiles;

use std::process::{Command, Output};

const ARGS: &str = "TILES_CLI_ARGS";

/// Not a test: the CLI, when `cli` started this binary.
#[test]
fn as_cli() {
    let Ok(args) = std::env::var(ARGS) else {
        return;
    };
    let args = std::iter::once("tiles").chain(args.split('\n'));
    let set = std::sync::Arc::new(tiles::Tiles);
    let code = archaic_recipes_cli::main_from(set, args.map(Into::into));
    use std::process::ExitCode;
    let codes = [
        (ExitCode::SUCCESS, 0),
        (ExitCode::FAILURE, 1),
        (ExitCode::from(2), 2),
    ];
    std::process::exit(codes.iter().find(|(c, _)| *c == code).map_or(99, |c| c.1));
}

pub fn cli(args: &[&str], envs: &[(&str, &str)]) -> Output {
    command(args, envs).output().unwrap()
}

pub fn command(args: &[&str], envs: &[(&str, &str)]) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "common::as_cli", "--nocapture"])
        .env(ARGS, args.join("\n"))
        .envs(envs.iter().copied());
    c
}

/// A recipe that cuts tiles; `params` are the step's, `outputs` and `nodes` come beside it.
pub fn recipe(params: &str, outputs: &str, nodes: &str) -> String {
    format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\noutputs: [{{name: lines, type: files, wire: cut.tiles}}{outputs}]\nnodes:\n  - {{id: cut, name: test.tiles, concurrency: 4, params: {params}, inputs: {{image: input.image}}, outputs: {{tiles: image}}}}\n{nodes}"
    )
}

/// A page of tiles on a store: files and list, resume, a run after a killed one, a user's file in the way, `--force`. `out` is `<base>/out` on `op`.
pub async fn files_on_a_store(
    op: &opendal::Operator,
    input: &str,
    out: &str,
    envs: &[(&str, &str)],
) {
    use serde_json::{Value, json};
    op.write("in/p1.png", tiles::png(30, 20)).await.unwrap();
    // a page without tiles: its list is an empty file
    op.write("in/p2.png", tiles::png(5, 20)).await.unwrap();
    let r = std::env::temp_dir().join(format!(
        "ar-store-{}-{}.yaml",
        std::process::id(),
        input.len()
    ));
    std::fs::write(&r, recipe("{}", "", "")).unwrap();
    let run = async |more: &[&str]| {
        let mut args = vec!["run", r.to_str().unwrap(), "--input", input, "--out", out];
        args.extend(more);
        let o = tokio::task::block_in_place(|| cli(&args, envs));
        let s = op.read("out/summary.json").await.unwrap().to_vec();
        let s: Value = serde_json::from_slice(&s).unwrap();
        let pages = json!([
            s["pages_ok"],
            s["skipped"],
            s["pages_failed"].as_array().unwrap().len()
        ]);
        (pages, String::from_utf8(o.stderr).unwrap())
    };
    let there = async |n: &str| op.exists(n).await.unwrap();
    let (pages, err) = run(&[]).await;
    assert_eq!(pages, json!([2, 0, 0]), "{err}");
    for n in [
        "out/p1/t0.png",
        "out/p1/t2.png",
        "out/p1.lines.jsonl",
        "out/p2.lines.jsonl",
    ] {
        assert!(there(n).await, "{n}");
    }
    assert_eq!(run(&[]).await.0, json!([0, 2, 0]));
    op.delete("out/p1.lines.jsonl").await.unwrap();
    assert_eq!(run(&[]).await.0, json!([1, 1, 0]));
    assert_eq!(run(&["--force"]).await.0, json!([2, 0, 0]));
    // as a killed run leaves it: a record, files with other bytes, one the page no longer has, and a cut-off upload
    let list = op.read("out/p1.lines.jsonl").await.unwrap().to_vec();
    op.delete("out/p1.lines.jsonl").await.unwrap();
    for n in ["out/p1/t0.png", "out/p1/t9.png", "out/p1/t1.png.part"] {
        op.write(n, "other").await.unwrap();
    }
    let names = ["p1/t0.png", "p1/t1.png", "p1/t9.png", "p1.lines.jsonl"]
        .map(|n| (n.to_string(), json!([])));
    let record = json!({"run": "1", "page": "p1", "files": serde_json::Map::from_iter(names)});
    op.write("out/.archaic-open/p1.open", record.to_string())
        .await
        .unwrap();
    let (pages, err) = run(&[]).await;
    assert_eq!(pages, json!([1, 1, 0]), "{err}");
    assert!(err.contains("1 unfinished pages taken over"), "{err}");
    assert_eq!(op.read("out/p1.lines.jsonl").await.unwrap().to_vec(), list);
    assert_ne!(op.read("out/p1/t0.png").await.unwrap().to_vec(), b"other");
    for n in ["out/p1/t9.png", "out/.archaic-open/p1.open"] {
        assert!(!there(n).await, "{n}");
    }
    assert!(out.starts_with("s3") || !there("out/p1/t1.png.part").await);
    let _ = op.delete("out/p1/t1.png.part").await;
    // the user's own file, and the list gone: only what this run wrote goes
    for n in ["out/p1.lines.jsonl", "out/p1/t0.png", "out/p1/t1.png"] {
        op.delete(n).await.unwrap();
    }
    op.write("out/p1/t2.png", "mine").await.unwrap();
    let (pages, err) = run(&[]).await;
    assert_eq!(pages, json!([0, 1, 1]), "{err}");
    assert_eq!(op.read("out/p1/t2.png").await.unwrap().to_vec(), b"mine");
    for n in ["out/p1/t0.png", "out/p1/t1.png", "out/p1.lines.jsonl"] {
        assert!(!there(n).await, "{n}");
    }
    std::fs::remove_file(&r).unwrap();
}
