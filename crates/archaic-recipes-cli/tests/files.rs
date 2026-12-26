//! `files`, `text` and `tsdo` outputs on a local folder: where they go, what resume and `--force` do, and that nothing of the user's is ever lost.
mod common;
use common::{cli, recipe, tiles::png};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const NOTE: &str = ", {name: note, type: text, wire: n.note}";
const NOTE_NODE: &str =
    "  - {id: n, name: test.note, inputs: {image: input.image}, outputs: {note: text}}\n";

/// A folder of its own with `in`, `out` and a recipe; removed at the end.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Ran {
    code: i32,
    err: String,
    summary: Value,
}

impl Dir {
    /// Pages by name and width: a page has a tile for every 10 pixels.
    fn new(tag: &str, pages: &[(&str, u32)]) -> Dir {
        let d = std::env::temp_dir().join(format!("ar-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("in")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        for (n, w) in pages {
            std::fs::write(d.join("in").join(n), png(*w, 20)).unwrap();
        }
        let d = Dir(d);
        d.recipe(&recipe("{}", "", ""));
        d
    }
    fn recipe(&self, r: &str) {
        self.write("recipe.yaml", r);
    }
    fn write(&self, n: &str, text: &str) {
        let p = self.0.join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    fn read(&self, n: &str) -> String {
        std::fs::read_to_string(self.0.join(n)).unwrap()
    }
    fn has(&self, n: &str) -> bool {
        self.0.join(n).exists()
    }
    /// Names in a folder, sorted.
    fn ls(&self, n: &str) -> Vec<String> {
        let Ok(d) = std::fs::read_dir(self.0.join(n)) else {
            return vec![];
        };
        let mut v: Vec<_> = d
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n != ".archaic-tmp")
            .collect();
        v.sort();
        v
    }
    fn list(&self, n: &str) -> Vec<Value> {
        let t = self.read(n);
        t.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn run_at(&self, out: &str, more: &[&str]) -> Ran {
        let p = |n: &str| self.0.join(n).to_str().unwrap().to_string();
        let (r, i, o) = (p("recipe.yaml"), p("in"), p(out));
        let mut args = vec!["run", &r, "--input", &i, "--out", &o];
        args.extend(more);
        let ran = cli(&args, &[]);
        let summary = std::fs::read(Path::new(&o).join("summary.json")).unwrap_or_default();
        Ran {
            code: ran.status.code().unwrap(),
            err: String::from_utf8(ran.stderr).unwrap(),
            summary: serde_json::from_slice(&summary).unwrap_or_default(),
        }
    }
    /// A run that goes on by itself.
    fn start(&self, out: &str) -> std::process::Child {
        let p = |n: &str| self.0.join(n).to_str().unwrap().to_string();
        let args = [
            "run",
            &p("recipe.yaml"),
            "--input",
            &p("in"),
            "--out",
            &p(out),
        ]
        .map(String::from);
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        common::command(&args, &[])
            .stderr(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }
    fn run(&self, more: &[&str]) -> Ran {
        self.run_at("out", more)
    }
}

impl Ran {
    /// Pages ok, skipped and failed.
    fn pages(&self) -> (u64, u64, usize) {
        let s = &self.summary;
        let n = |k: &str| s[k].as_u64().unwrap_or(99);
        let failed = s["pages_failed"].as_array().map_or(99, Vec::len);
        (n("pages_ok"), n("skipped"), failed)
    }
    fn why(&self) -> &str {
        self.summary["pages_failed"][0]["error"]
            .as_str()
            .unwrap_or(&self.err)
    }
}

#[test]
fn files_go_into_the_pages_folder_and_their_list_beside_it() {
    let d = Dir::new("layout", &[("p1.png", 120), ("p2.png", 30)]);
    let r = d.run(&[]);
    assert_eq!((r.code, r.pages()), (0, (2, 0, 0)), "{}", r.err);
    assert_eq!(
        d.ls("out"),
        [
            "p1",
            "p1.lines.jsonl",
            "p2",
            "p2.lines.jsonl",
            "summary.json"
        ]
    );
    let rows = d.list("out/p1.lines.jsonl");
    assert_eq!(rows.len(), 12);
    let mut named: Vec<_> = rows.iter().map(|r| r["file"].as_str().unwrap()).collect();
    assert_eq!(named[11], "p1/t11.png");
    named.sort();
    let there: Vec<_> = d.ls("out/p1").iter().map(|n| format!("p1/{n}")).collect();
    assert_eq!(there, named);
    let bytes = std::fs::metadata(d.0.join("out/p1/t3.png")).unwrap().len();
    assert_eq!(
        rows[3],
        json!({"order": 3, "tile": 3, "status": "done", "file": "p1/t3.png", "width": 10, "height": 20, "bytes": bytes})
    );
    let s = &r.summary;
    assert_eq!(
        s["items"],
        json!({"cut": {"done": 15, "left_out": 0, "failed": 0}})
    );
    let m = &s["memory"];
    assert!(m["budget_bytes"].as_u64() > m["reserved_peak_bytes"].as_u64());
    assert!(m["reserved_peak_bytes"].as_u64() >= Some(120 * 20 * 3));
    assert!(m["items_in_flight_peak"].as_u64() >= Some(1) && m["waited_ms"].is_u64());
    assert_eq!(m["process_peak_bytes"].is_u64(), cfg!(target_os = "linux"));
    assert!(!r.err.contains("items failed"), "{}", r.err);
    assert!(
        r.err.contains("memory: ") && !r.err.contains("warning"),
        "{}",
        r.err
    );
}

#[test]
fn a_page_with_a_list_is_done() {
    let d = Dir::new("resume", &[("p1.png", 30), ("p2.png", 5)]);
    assert_eq!(d.run(&[]).pages(), (2, 0, 0));
    // no tiles: an empty list and no folder
    assert_eq!(
        (d.read("out/p2.lines.jsonl").as_str(), d.has("out/p2")),
        ("", false)
    );
    assert_eq!(d.run(&[]).pages(), (0, 2, 0));
    // as after a killed run: some of the files are there, the list is not
    std::fs::remove_file(d.0.join("out/p1.lines.jsonl")).unwrap();
    std::fs::remove_file(d.0.join("out/p1/t1.png")).unwrap();
    let r = d.run(&[]);
    assert_eq!((r.code, r.pages()), (0, (1, 1, 0)), "{}", r.why());
    assert_eq!(d.ls("out/p1"), ["t0.png", "t1.png", "t2.png"]);
    assert_eq!(d.list("out/p1.lines.jsonl").len(), 3);
}

#[test]
fn a_failure_in_the_middle_leaves_no_file_and_no_list() {
    let d = Dir::new("middle", &[("p1.png", 120), ("p2.png", 30)]);
    d.write("out/p1/t5.png/x", "in the way");
    d.write("out/p1/notes.txt", "mine");
    let r = d.run(&[]);
    assert_eq!((r.code, r.pages()), (1, (1, 0, 1)));
    assert!(r.why().contains("p1/t5.png"), "{}", r.why());
    assert_eq!(d.ls("out/p1"), ["notes.txt", "t5.png"]);
    assert!(!d.has("out/p1.lines.jsonl") && d.has("out/p2.lines.jsonl"));
    // a page folder of its own goes with the last file
    let d = Dir::new("middle2", &[("p1.png", 30)]);
    d.write("out/p1.lines.jsonl/x", "in the way");
    assert_eq!(d.run(&[]).code, 1);
    assert!(!d.has("out/p1") && d.has("out/p1.lines.jsonl/x"));
}

/// The list is written before the output that marks the page, and that one fails: neither the list nor the files stay.
#[test]
fn a_failure_after_the_list_takes_the_list_too() {
    let d = Dir::new("after", &[("p1.png", 30)]);
    d.recipe(&recipe("{}", NOTE, NOTE_NODE));
    d.write("out/p1.note.txt/x", "in the way");
    let r = d.run(&[]);
    assert_eq!((r.code, r.pages()), (1, (0, 0, 1)));
    assert_eq!(d.ls("out"), ["p1.note.txt", "summary.json"]);
    std::fs::remove_dir_all(d.0.join("out/p1.note.txt")).unwrap();
    assert_eq!(d.run(&[]).pages(), (1, 0, 0));
}

#[test]
fn what_the_user_has_in_the_folder_stays() {
    let d = Dir::new("user", &[("p1.png", 30)]);
    for n in ["p1/notes.txt", "p1/own.png", "p2/x.png", "x.png"] {
        d.write(&format!("out/{n}"), "mine");
    }
    let mine = || {
        for n in ["p1/notes.txt", "p1/own.png", "p2/x.png", "x.png"] {
            assert_eq!(d.read(&format!("out/{n}")), "mine", "{n}");
        }
    };
    d.recipe(&recipe("{fail: [0, 1, 2]}", "", ""));
    assert_eq!(d.run(&[]).code, 1);
    mine();
    d.recipe(&recipe("{}", "", ""));
    assert_eq!(d.run(&[]).code, 0);
    // a list that names what is not the page's own
    let mut list = d.read("out/p1.lines.jsonl");
    for n in [
        "../x.png",
        "p2/x.png",
        "x.png",
        "p1/../x.png",
        "p1/",
        "p1/..",
        "/x.png",
    ] {
        list += &format!("{}\n", json!({"file": n}));
    }
    d.write("out/p1.lines.jsonl", &format!("{list}no json\n"));
    let r = d.run(&["--force"]);
    assert_eq!((r.code, r.pages()), (0, (1, 0, 0)), "{}", r.err);
    mine();
    assert_eq!(d.list("out/p1.lines.jsonl").len(), 3);
}

/// `--force` replaces what the old list names, a tile that is gone included, and nothing else.
#[test]
fn force_replaces_what_the_list_names() {
    let d = Dir::new("force", &[("p1.png", 50)]);
    assert_eq!(d.run(&[]).code, 0);
    let old = std::fs::read(d.0.join("out/p1/t0.png")).unwrap();
    std::fs::write(d.0.join("in/p1.png"), png(20, 20)).unwrap();
    d.recipe(&recipe("{invert: true}", "", ""));
    assert_eq!(d.run(&[]).pages(), (0, 1, 0));
    assert_eq!(d.run(&["--force"]).pages(), (1, 0, 0));
    assert_eq!(d.ls("out/p1"), ["t0.png", "t1.png"]);
    assert_ne!(std::fs::read(d.0.join("out/p1/t0.png")).unwrap(), old);
}

/// A file of the user's with the very name of a tile: the page fails and says so, with `--force` too; the file stays, also when the page is taken back.
#[test]
fn a_users_file_with_a_tiles_name_is_never_overwritten() {
    let d = Dir::new("same", &[("p1.png", 120)]);
    d.write("out/p1/t9.png", "mine");
    for more in [&[][..], &["--force"]] {
        let r = d.run(more);
        assert_eq!((r.code, r.pages()), (1, (0, 0, 1)));
        assert!(
            r.why().contains("p1/t9.png") && r.why().contains("already"),
            "{}",
            r.why()
        );
        assert_eq!(d.ls("out/p1"), ["t9.png"]);
        assert_eq!(d.read("out/p1/t9.png"), "mine");
    }
    // the same for a text output
    let d = Dir::new("same2", &[("p1.png", 20)]);
    d.recipe(&recipe(
        "{}",
        ", {name: a, type: text, wire: n.note}, {name: b, type: text, wire: n.note}",
        NOTE_NODE,
    ));
    d.write("out/p1.a.txt", "mine");
    assert_eq!(d.run(&[]).pages(), (0, 0, 1));
    assert_eq!(d.ls("out"), ["p1.a.txt", "summary.json"]);
    assert_eq!(d.read("out/p1.a.txt"), "mine");
}

#[test]
fn an_odd_page_name_stays_inside_the_output() {
    let d = Dir::new("odd", &[("...png", 20), ("a b.png", 20)]);
    assert_eq!(d.run(&[]).pages(), (2, 0, 0));
    assert_eq!(d.ls("out/%2E."), ["t0.png", "t1.png"]);
    assert_eq!(d.ls("out/a%20b"), ["t0.png", "t1.png"]);
    assert_eq!(d.ls(""), ["in", "out", "recipe.yaml"]);
    assert_eq!(d.run(&[]).pages(), (0, 2, 0));
    assert_eq!(d.run(&["--force"]).pages(), (2, 0, 0));
}

/// Two names of one folder on a disk that ignores case, the first done in an earlier run.
#[test]
fn a_page_whose_folder_an_earlier_run_filled_fails() {
    let d = Dir::new("case", &[("p1.png", 30)]);
    assert_eq!(d.run(&[]).code, 0);
    std::fs::remove_file(d.0.join("in/p1.png")).unwrap();
    std::fs::write(d.0.join("in/P1.png"), png(20, 20)).unwrap();
    for more in [&[][..], &["--force"]] {
        let r = d.run(more);
        assert_eq!((r.code, r.pages()), (1, (0, 0, 1)), "{}", r.err);
        assert!(
            r.why().contains("`P1`") && r.why().contains("`p1`"),
            "{}",
            r.why()
        );
        assert_eq!(d.ls("out"), ["p1", "p1.lines.jsonl", "summary.json"]);
        assert_eq!(d.ls("out/p1").len(), 3);
    }
}

#[test]
fn the_output_may_be_the_input_folder() {
    let d = Dir::new("inout", &[("p1.png", 30), ("p2.png", 30)]);
    assert_eq!(d.run_at("in", &[]).pages(), (2, 0, 0));
    assert_eq!(d.run_at("in", &[]).pages(), (0, 2, 0));
    assert_eq!(d.run_at("in", &["--force"]).pages(), (2, 0, 0));
    // documents too: a page document the run wrote is not a page's document the next time
    let d = Dir::new("inout2", &[("p1.png", 30), ("p2.png", 30)]);
    d.recipe("name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}, {name: doc, type: tsdo}]\noutputs: [{name: page, type: tsdo, wire: d.page}]\nnodes:\n  - {id: d, name: test.doc, inputs: {image: input.image, page: input.doc}, outputs: {page: tsdo}}\n");
    d.write("in/p1.tsdo.json", "{\"a\": 1}");
    for (more, pages) in [
        (&[][..], (1, 0, 0)),
        (&[], (0, 1, 0)),
        (&["--force"], (1, 0, 0)),
    ] {
        let r = d.run_at("in", more);
        assert_eq!((r.code, r.pages()), (0, pages), "{}", r.err);
        assert_eq!(r.summary["unpaired"], json!(["p2.png"]));
        assert_eq!(d.read("in/p1.page.tsdo.json"), "{\"a\": 1}");
        assert_eq!(d.read("in/p1.tsdo.json"), "{\"a\": 1}");
    }
    assert!(
        d.run_at("in", &[])
            .err
            .contains("1 without their page document")
    );
}

/// One run at a time on a local `--out`: the second stops before it touches anything, and a killed run holds nothing back. Its pages are finished by the next
/// run, with other params too.
#[test]
fn a_second_run_stops_and_a_killed_one_is_taken_over() {
    let d = Dir::new("lock", &[("p1.png", 200)]);
    d.write("out/p1/own.png", "mine");
    // it has to go on until the two others have come and gone, however busy the machine is; it is killed then
    d.recipe(&recipe("{ms: 1500}", "", ""));
    let mut first = d.start("out");
    let some = |n: usize| {
        for _ in 0..6_000 {
            if d.ls("out/p1").len() > n {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the first run writes nothing");
    };
    some(3);
    for more in [&[][..], &["--force"]] {
        let r = d.run(more);
        assert!(r.code == 2 && r.err.contains("another run"), "{}", r.err);
    }
    assert!(first.try_wait().unwrap().is_none(), "the first run goes on");
    // SIGKILL
    first.kill().unwrap();
    first.wait().unwrap();
    assert!(d.ls("out/p1").len() < 21 && !d.has("out/p1.lines.jsonl"));
    d.recipe(&recipe("{invert: true}", "", ""));
    std::fs::write(d.0.join("in/p1.png"), png(30, 20)).unwrap();
    let r = d.run(&[]);
    assert_eq!((r.code, r.pages()), (0, (1, 0, 0)), "{}", r.why());
    assert!(r.err.contains("1 unfinished pages taken over"), "{}", r.err);
    assert_eq!(d.ls("out/p1"), ["own.png", "t0.png", "t1.png", "t2.png"]);
    assert_eq!(d.ls("out"), ["p1", "p1.lines.jsonl", "summary.json"]);
    assert!(!d.run(&[]).err.contains("taken over"));
}

/// `--force` that cannot remove a page's old results does not run the page: what stays could count as its result.
#[test]
fn a_page_whose_old_results_stay_fails() {
    let d = Dir::new("stay", &[("p1.png", 20), ("p2.png", 20)]);
    d.recipe(&recipe("{}", NOTE, NOTE_NODE));
    assert_eq!(d.run(&[]).pages(), (2, 0, 0));
    std::fs::remove_file(d.0.join("out/p1.note.txt")).unwrap();
    d.write("out/p1.note.txt/x", "in the way");
    let r = d.run(&["--force"]);
    assert_eq!((r.code, r.pages()), (1, (1, 0, 1)), "{}", r.err);
    assert!(
        r.why().contains("old results could not be removed"),
        "{}",
        r.why()
    );
}

/// Results of a version without records: named before the run, not overwritten, and `--force` replaces them.
#[test]
fn files_that_nothing_proves_are_named() {
    let d = Dir::new("older", &[("p1.png", 20), ("p2.png", 20)]);
    d.recipe(&recipe("{}", NOTE, NOTE_NODE));
    d.write("out/p1.note.txt/../p1.lines.jsonl", "{\"old\": 1}\n");
    std::fs::remove_dir_all(d.0.join("out/p1.note.txt")).unwrap();
    let r = d.run(&[]);
    assert_eq!((r.code, r.pages()), (1, (1, 0, 1)));
    assert!(
        r.err.contains("1 files in --out")
            && r.err.contains("for example p1.lines.jsonl")
            && r.err.contains("--force"),
        "{}",
        r.err
    );
    assert!(
        r.why().contains("p1.lines.jsonl") && r.why().contains("--force"),
        "{}",
        r.why()
    );
    assert_eq!(d.read("out/p1.lines.jsonl"), "{\"old\": 1}\n");
    assert_eq!(d.run(&["--force"]).pages(), (2, 0, 0));
}

/// The input folder is the folder of a page's files.
#[test]
fn a_run_does_not_write_among_its_input_images() {
    let d = Dir::new("among", &[("t0.png", 30)]);
    std::fs::create_dir_all(d.0.join("out/t0")).unwrap();
    std::fs::rename(d.0.join("in"), d.0.join("out/t0")).unwrap();
    std::os::unix::fs::symlink(d.0.join("out/t0"), d.0.join("in")).unwrap();
    for more in [&[][..], &["--force"]] {
        let r = d.run(more);
        assert!(
            r.code == 2 && r.err.contains("choose another --out"),
            "{}",
            r.err
        );
        assert_eq!(
            (d.ls("out"), d.ls("out/t0")),
            (vec!["t0".to_string()], vec!["t0.png".to_string()])
        );
    }
}

/// One damaged tile neither stops nor repeats a page, and nobody misses it; a page of which nothing came has failed.
#[test]
fn failed_tiles_are_counted_and_the_page_is_done() {
    let d = Dir::new("tiles", &[("p1.png", 30), ("p2.png", 10)]);
    d.recipe(&recipe("{fail: [1, 2]}", "", ""));
    let r = d.run(&[]);
    assert_eq!((r.code, r.pages()), (0, (2, 0, 0)));
    assert_eq!(
        r.summary["items"]["cut"],
        json!({"done": 2, "left_out": 0, "failed": 2})
    );
    assert!(r.err.contains("2 items failed"), "{}", r.err);
    let row = &d.list("out/p1.lines.jsonl")[1];
    assert_eq!(
        (&row["status"], &row["error"]),
        (&json!("failed"), &json!("tile 1 is broken"))
    );
    assert_eq!(d.run(&[]).pages(), (0, 2, 0));
    d.recipe(&recipe("{fail: [0]}", "", ""));
    let r = d.run(&["--force"]);
    assert_eq!((r.code, r.pages()), (1, (1, 0, 1)));
    // those of the failed page count too
    assert!(r.err.contains("2 items failed"), "{}", r.err);
    assert!(!d.has("out/p2.lines.jsonl") && !d.has("out/p2"));
}

#[test]
fn text_beside_the_files_and_the_last_one_marks_the_page() {
    let d = Dir::new("text", &[("p1.png", 30)]);
    d.recipe(&recipe("{}", NOTE, NOTE_NODE));
    assert_eq!(d.run(&[]).pages(), (1, 0, 0));
    assert_eq!(d.read("out/p1.note.txt"), "30 x 20");
    assert_eq!(d.run(&[]).pages(), (0, 1, 0));
    // the list alone does not make it done
    std::fs::remove_file(d.0.join("out/p1.note.txt")).unwrap();
    assert_eq!(d.run(&[]).pages(), (1, 0, 0));
    // an ALTO's name is for an ALTO
    d.recipe(&recipe(
        "{}",
        &NOTE.replace("name: note", "name: alto"),
        NOTE_NODE,
    ));
    let r = d.run(&[]);
    assert!(r.code == 2 && r.err.contains("`alto`"), "{}", r.err);
}

#[test]
fn the_memory_budget_is_a_size() {
    let d = Dir::new("budget", &[("p1.png", 120)]);
    let r = d.run(&["--memory-budget", "1K"]);
    assert_eq!((r.code, r.pages()), (1, (0, 0, 1)));
    assert!(
        r.why().contains("14.4 KiB") && r.why().contains("1.0 KiB"),
        "{}",
        r.why()
    );
    assert_eq!(r.summary["memory"]["budget_bytes"], 1024);
    // a budget below what the program itself takes: the last lines say so
    assert!(
        r.err
            .contains("memory: 0 bytes reserved at most of 1.0 KiB, the whole process used")
            && r.err
                .contains("warning: the process used more memory than the budget"),
        "{}",
        r.err
    );
    for bad in ["12Q", "", "K", "-1", "99999999999G"] {
        let r = d.run(&[&format!("--memory-budget={bad}")]);
        assert!(
            r.code == 2 && r.err.contains("--memory-budget"),
            "{bad}: {}",
            r.err
        );
    }
    for (ok, bytes) in [
        ("20480", 20480),
        ("20k", 20480),
        ("3M", 3 << 20),
        ("2G", 2u64 << 30),
    ] {
        let r = d.run(&["--force", "--memory-budget", ok]);
        assert_eq!(
            (r.code, &r.summary["memory"]["budget_bytes"]),
            (0, &json!(bytes)),
            "{}",
            r.why()
        );
    }
}
