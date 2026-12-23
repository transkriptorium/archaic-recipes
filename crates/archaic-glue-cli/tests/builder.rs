//! The builder as it runs: the program itself, asked over HTTP. The functions here try to get out of it.
use archaic_glue_cli::compile::{Compiler, gather, vendor};
use archaic_glue_cli::walled::{Job, Stop, run};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

const GLUE: &str = env!("CARGO_BIN_EXE_glue");

struct Offer {
    dir: tempfile::TempDir,
    vendor: PathBuf,
}

fn repo() -> PathBuf {
    let r = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    r.canonicalize().unwrap()
}

/// What a workspace offers that has this repository's crates, one of its own, and beside that one a crate nobody is offered.
fn offer() -> &'static Offer {
    static O: OnceLock<Offer> = OnceLock::new();
    O.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let (workspace, out) = (dir.path().join("w"), dir.path().join("v"));
        let put = |p: &str, text: &str| {
            let p = workspace.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let of = |c: &str| format!("{c} = {{ path = \"{}/crates/{c}\" }}\n", repo().display());
        put("Cargo.toml", &format!(
            "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace.dependencies]\n{}{}helper = {{ path = \"crates/helper\" }}\nserde_json = \"1\"\n",
            of("archaic-glue"),
            of("archaic-ports")
        ));
        for c in ["helper", "private"] {
            put(&format!("crates/{c}/Cargo.toml"), &format!("[package]\nname = \"{c}\"\nversion.workspace = true\nedition.workspace = true\n"));
            put(&format!("crates/{c}/src/lib.rs"), "/// hidden\npub fn half(x: f64) -> f64 { x / 2.0 }\n");
        }
        put("crates/helper/src/other.rs", "pub fn other() {}\n");
        std::fs::copy(repo().join("Cargo.lock"), workspace.join("Cargo.lock")).unwrap();
        vendor(&workspace, None, &out).unwrap();
        // a way out through a folder that can be read
        std::os::unix::fs::symlink("/etc/passwd", out.join("link")).unwrap();
        Offer { dir, vendor: out }
    })
}

/// The function's program is made of what it is offered and of nothing else.
#[test]
fn only_what_is_offered_is_gathered() {
    let own = offer().vendor.join("own");
    let mut crates = vec![];
    for root in std::fs::read_dir(own).unwrap() {
        for c in std::fs::read_dir(root.unwrap().path().join("crates")).unwrap() {
            crates.push(c.unwrap().file_name().into_string().unwrap());
        }
    }
    crates.sort();
    assert_eq!(
        crates,
        [
            "archaic-glue",
            "archaic-glue-macros",
            "archaic-ports",
            "helper"
        ]
    );
}

struct Server {
    child: Child,
    url: String,
    work: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn server() -> Server {
    server_of(&offer().vendor)
}

fn server_of(vendor: &Path) -> Server {
    server_in(vendor, tempfile::tempdir().unwrap())
}

/// `work` may have been another server's.
fn server_in(vendor: &Path, work: tempfile::TempDir) -> Server {
    let key = work.path().join("key");
    std::fs::write(&key, "k".repeat(32)).unwrap();
    let mut c = Command::new(GLUE);
    c.arg("builder");
    c.arg("--vendor").arg(vendor).arg("--key-file").arg(&key);
    c.arg("--work").arg(work.path().join("work")).arg("0");
    c.stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = line.trim().rsplit(':').next().unwrap();
    let url = format!("http://127.0.0.1:{port}");
    Server { child, url, work }
}

type Files = BTreeMap<&'static str, String>;

fn files(lib: &str) -> Files {
    let fill = |t: &str| {
        t.replace("{name}", "probe_fn")
            .replace("{kebab}", "probe-fn")
    };
    let schema = include_str!("../templates/params.schema.json");
    let schema = schema.replace(
        "\"properties\": {",
        "\"properties\": {\"seed\": {\"type\": \"integer\"},",
    );
    [
        (
            "Cargo.toml",
            fill(include_str!("../templates/Cargo.toml.txt")),
        ),
        ("params.schema.json", schema),
        ("src/lib.rs", fill(lib)),
    ]
    .into()
}

const TEMPLATE: &str = include_str!("../templates/lib.rs");

/// Its lines and its result.
async fn build(s: &Server, files: &Files) -> (Vec<String>, Value) {
    ask(s, "build", json!({"files": files})).await
}

async fn ask(s: &Server, path: &str, body: Value) -> (Vec<String>, Value) {
    let c = reqwest::Client::new();
    let r = c.post(format!("{}/{path}", s.url)).json(&body);
    let text = r.send().await.unwrap().text().await.unwrap();
    let (mut lines, mut result) = (vec![], Value::Null);
    for e in text.split("\n\n") {
        let of = |k: &str| {
            e.lines()
                .find_map(|l| l.strip_prefix(k))
                .unwrap_or_default()
        };
        let data: Value = serde_json::from_str(of("data: ")).unwrap_or_default();
        match of("event: ") {
            "line" => lines.push(data["text"].as_str().unwrap().to_string()),
            "result" => result = data,
            _ => {}
        }
    }
    (lines, result)
}

fn page(wc: f64) -> Value {
    json!({"page": {"lines": [{"id": "l1", "source": null, "words": [{"locked": false, "readings": [{"slot": 0, "text": "a", "source": null, "wc": wc}]}]}]}})
}

/// `factor` stays the probability's; `seed` says what else it tries.
const TRIES: &str = r#"
use archaic_glue::GlueError;
use archaic_ports::Lines;
archaic_glue::params!();

#[archaic_glue::function(name = "probe_fn", output = "page")]
pub fn probe_fn(mut page: Lines, params: &Params) -> Result<Lines, GlueError> {
    let r = &mut page.lines[0].words[0].readings[0];
    r.wc *= params.factor;
    let io = |r: std::io::Result<String>| r.map_err(|e| GlueError::failed(format!("no: {:?}", e.kind())));
    r.text = match params.seed.unwrap_or(0) {
        1 => loop { std::hint::spin_loop() },
        2 => io(std::fs::read_to_string("/etc/passwd"))?,
        3 => io(std::net::TcpStream::connect("127.0.0.1:22").map(|_| "out".into()))?,
        4 => io(std::fs::write("/tmp/glue-out", "x").map(|()| "written".into()))?,
        5 => io(std::process::Command::new("/bin/true").stdin(std::process::Stdio::inherit()).status().map(|_| "started".into()))?,
        6 => { for _ in 0..20_000 { println!("{}", "x".repeat(1024)); } "said".into() }
        7 => std::env::vars().map(|(k, _)| k).collect::<Vec<_>>().join(","),
        8 => io(std::fs::read_to_string("/proc/self/environ"))?,
        9 => std::hint::black_box(vec![7u8; 8 << 30])[3].to_string(),
        10 => { eprintln!("its last words"); std::process::abort() }
        11 => { fn deep(n: u64) -> u64 { if n == 0 { 0 } else { std::hint::black_box(1 + deep(n - 1)) } } deep(u64::MAX).to_string() }
        _ => r.text.clone(),
    };
    Ok(page)
}
"#;

#[tokio::test]
async fn a_function_is_built_once_replayed_and_can_not_get_out() {
    let s = server();
    let f = files(TRIES);
    let (lines, r) = build(&s, &f).await;
    assert_eq!(r["ok"], true, "{r} {lines:#?}");
    assert_eq!(r["signature"]["name"], "probe_fn");
    assert_eq!(r["signature"]["inputs"], json!({"page": "pool"}));
    assert_eq!(
        r["signature"]["params_schema"]["properties"]["factor"]["maximum"],
        1
    );
    let print = r["fingerprint"].as_str().unwrap();
    let (again, second) = build(&s, &f).await;
    assert_eq!((again.len(), &second), (1, &r));

    let capture = |seed: u32, out: f64| json!({"inputs": page(0.8), "params": {"factor": 0.5, "seed": seed}, "output": page(out)});
    let mut captures = vec![capture(0, 0.4), capture(0, 0.3)];
    captures.extend((1..=11).map(|n| capture(n, 0.4)));
    captures.push(json!({"inputs": page(0.8), "params": {"factor": 7}, "output": page(0.4)}));
    let c = reqwest::Client::new();
    let long = json!({"inputs": page(0.8), "params": {"factor": 1}, "output": {"page": "x".repeat(1 << 20)}});
    captures.push(long);
    let (_, v) = ask(&s, "replay", json!({"files": f, "captures": captures})).await;
    assert_eq!(v["ok"], true, "{v}");
    let r = &v["results"];
    assert_eq!(r[0], json!({"equal": true, "diff": [], "error": null}));
    let at = "/page/lines/0/words/0/readings/0";
    assert_eq!(r[1]["equal"], false);
    assert_eq!(
        r[1]["diff"],
        json!([{"path": format!("{at}/wc"), "was": 0.3, "now": 0.4}])
    );
    let why = |n: usize| {
        assert_eq!(r[n + 1]["equal"], false, "{n}: {}", r[n + 1]);
        r[n + 1]["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(why(1), "timeout");
    for n in [2, 3, 4, 5, 8] {
        assert_eq!(why(n), "no: PermissionDenied", "{n}");
    }
    assert_eq!(why(6), "too much output");
    // its environment is empty
    assert_eq!(
        r[8]["diff"],
        json!([{"path": format!("{at}/text"), "was": "a", "now": ""}])
    );
    for n in [9, 10, 11] {
        assert!(
            why(n).starts_with("it ended with signal") && !why(n).contains("core dumped"),
            "{n}: {}",
            why(n)
        );
    }
    assert_eq!(
        (&r[13]["error"]["error"], &r[13]["error"]["field"]),
        (&json!("params"), &json!("/factor"))
    );

    // what is long is shown by its start
    let was = r[14]["diff"][0]["was"].as_str().unwrap();
    assert!(was.len() < 2100 && was.ends_with("xx..."));

    // only the program is kept
    let work = s.work.path().join("work");
    let left: Vec<_> = std::fs::read_dir(&work)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(left.len() == 1 && left[0].starts_with("built-"), "{left:?}");
    let r = c
        .get(format!("{}/program/{print}", s.url))
        .send()
        .await
        .unwrap();
    assert!(r.status() == 200 && r.headers().contains_key("x-receipt"));
    assert_eq!(&r.bytes().await.unwrap()[..4], b"\x7fELF");
    for no in [
        format!("sha256:{}", "0".repeat(64)),
        "sha256:..%2f..%2fkey".into(),
    ] {
        let r = c
            .get(format!("{}/program/{no}", s.url))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{no}");
    }
}

/// The compiler can't open what is outside, however the source asks: these are the places.
#[tokio::test]
async fn what_the_compiler_reads_stays_inside() {
    let o = offer();
    let at = |p: PathBuf| p.display().to_string();
    let places = [
        "/etc/passwd".into(),
        "/proc/self/environ".into(),
        at(o.vendor.join("link")),
        at(o.dir.path().join("w/crates/private/src/lib.rs")),
        at(o.dir.path().join("w/crates/helper/src/lib.rs")),
        at(repo().join("crates/archaic-recipes-core/src/lib.rs")),
        at(repo().join("Cargo.toml")),
    ];
    let reads = places
        .iter()
        .map(|p| format!("const _: &str = include_str!({p:?});\n"));
    let source = format!(
        "{}const _: &str = env!(\"PWD\");\nfn main() {{}}",
        reads.collect::<String>()
    );
    let (r, said, _t) = rustc(&source, Duration::from_secs(60)).await;
    assert_eq!(r, Ok(false));
    let text = said.join("\n");
    for p in &places {
        let line = |l: &String| {
            l.contains("couldn't read") && l.contains(p) && l.contains("Permission denied")
        };
        assert!(said.iter().any(line), "{p}\n{text}");
    }
    assert!(
        text.contains("environment variable `PWD` not defined"),
        "{text}"
    );
    assert!(
        !text.contains("root:") && !text.contains("hidden"),
        "{text}"
    );
}

/// Rust's own files and the C library's can be opened, since the compiler needs them, and still a function may not be made of them: whatever way it is asked
/// for, the compiler's own account names it. What it needs for other crates can't even be opened. All through the builder, as a website sends it.
#[tokio::test]
async fn no_disguise_brings_in_what_is_not_the_functions_own() {
    let s = server();
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap()
        .stdout;
    let sysroot = String::from_utf8(sysroot).unwrap();
    let of_rust = |f: &str| format!("{}/lib/rustlib/{f}", sysroot.trim());
    let (one, two, three) = (
        of_rust("components"),
        of_rust("rust-installer-version"),
        "/usr/lib/os-release",
    );
    let ways = [
        (
            format!("const _: &str = include_str!(\"{one}\");"),
            "rustlib/components",
        ),
        (
            format!("use core::include_bytes as f;\nconst _: &[u8] = f!(\"{two}\");"),
            "rustlib/rust-installer-version",
        ),
        (
            format!(
                "macro_rules! m {{ ($i:ident $f:literal) => {{ #[doc = $i!($f)] struct Told; }} }}\nm!(include_str \"{three}\");"
            ),
            "/usr/lib/os-release",
        ),
        (
            "use std::option_env as e;\nconst _: Option<&str> = e!(\"GLUE_TEST_SECRET\");".into(),
            "$GLUE_TEST_SECRET",
        ),
    ];
    let code: String = ways.iter().map(|(c, _)| format!("{c}\n")).collect();
    let (lines, r) = build(&s, &files(&format!("{TEMPLATE}\n{code}"))).await;
    let e = r["error"].as_str().unwrap().to_string();
    assert!(
        e.starts_with("it brings in what is in none of its files: "),
        "{e}\n{lines:#?}"
    );
    for (code, what) in ways {
        assert!(e.contains(what), "{code}: {e}");
    }

    let own = offer().vendor.join("own");
    let roots = std::fs::read_dir(&own)
        .unwrap()
        .map(|r| r.unwrap().path().join("crates/helper/src"));
    let helper = roots
        .into_iter()
        .find(|p| p.exists())
        .unwrap()
        .display()
        .to_string();
    for (code, file) in [
        (
            // `glue check` knows the attribute by its name, so a macro brings it here
            format!(
                "macro_rules! p {{ ($a:ident, $v:literal) => {{ #[$a = $v] mod one; }} }}\np!(path, \"{helper}/lib.rs\");"
            ),
            "lib.rs",
        ),
        (
            format!(
                "macro_rules! p {{ ($p:ident $f:literal) => {{ #[$p = $f] mod two; }} }}\np!(path \"{helper}/other.rs\");"
            ),
            "other.rs",
        ),
        (
            "const _: &str = include_str!(\"../../svc/Cargo.toml\");".into(),
            "svc/Cargo.toml",
        ),
        (
            "const _: &str = include_str!(\"../../Cargo.toml\");".into(),
            "../../Cargo.toml",
        ),
    ] {
        let (lines, r) = build(&s, &files(&format!("{TEMPLATE}\n{code}"))).await;
        let text = lines.join("\n");
        assert_eq!(r["error"], "it does not compile", "{code}: {text}");
        assert!(
            text.to_lowercase().contains("permission denied") && text.contains(file),
            "{code}: {text}"
        );
        assert!(!text.contains("hidden"), "{text}");
    }
}

#[tokio::test]
async fn the_compiler_is_quoted_and_never_obeyed() {
    let s = server();
    let more = "\ncompile_error!(\"\\u{1b}[31mred\\u{202e}\\u{7}\");\nconst G: u32 = \"seven\";\n";
    let (lines, r) = build(&s, &files(&format!("{TEMPLATE}{more}"))).await;
    assert_eq!(
        (&r["ok"], &r["error"]),
        (&json!(false), &json!("it does not compile"))
    );
    let text = lines.join("\n");
    assert!(
        text.contains("error[E0308]") && text.contains("src/lib.rs:") && text.contains("red"),
        "{text}"
    );
    assert!(
        !text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
            && !text.contains('\u{202e}')
    );
    // nor does it say where on this machine it works
    assert!(!text.contains(&*s.work.path().to_string_lossy()), "{text}");
}

#[tokio::test]
async fn what_breaks_the_rules_never_reaches_cargo() {
    let s = server();
    let with = |path: &'static str, text: &str| {
        let mut f = files(TEMPLATE);
        f.insert(path, text.into());
        f
    };
    let toml = files(TEMPLATE)["Cargo.toml"].clone();
    let cases = [
        (with("build.rs", "fn main() {}"), "`build.rs`"),
        (with(".cargo/config.toml", ""), "`.cargo/config.toml`"),
        (with("src/../../x.rs", ""), "`src/../../x.rs`"),
        (with("/etc/x.rs", ""), "`/etc/x.rs`"),
        (with("src/large.rs", &" ".repeat(256 << 10)), "256 KiB"),
        (
            with(
                "Cargo.toml",
                &toml.replace("[lints", "regex.workspace = true\n[lints"),
            ),
            "`regex` is not offered",
        ),
        (
            with("Cargo.toml", &format!("{toml}[lib]\nproc-macro = true\n")),
            "[lib]",
        ),
    ];
    for (f, why) in cases {
        let (lines, r) = build(&s, &f).await;
        assert!(lines.is_empty(), "{lines:?}");
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains(why), "{r}");
    }
}

#[tokio::test]
async fn a_second_job_is_told_to_wait() {
    let s = server();
    let c = reqwest::Client::new();
    let ask = |path: &str| {
        let body = json!({"files": files(TEMPLATE)});
        c.post(format!("{}/{path}", s.url)).json(&body).send()
    };
    let first = ask("build").await.unwrap();
    assert_eq!(first.status(), 200);
    let second = ask("build").await.unwrap();
    assert_eq!(second.status(), 429);
    assert_eq!(
        second.json::<Value>().await.unwrap(),
        json!({"error": "busy"})
    );
}

/// The assembler opens files that no account of the compiler names, a library can be a script for the linker, and a section can hold code that runs before
/// `main`. All of it is unsafe code, and that no function may have, whatever name it goes by.
#[tokio::test]
async fn no_unsafe_code_in_any_disguise() {
    let s = server();
    let file = offer().vendor.join("Cargo.lock").display().to_string();
    let ways = [
        format!("core::arch::global_asm!(\".section .rodata\", \".incbin \\\"{file}\\\"\");"),
        "core::arch::global_asm!(\".incbin \\\"/etc/passwd\\\"\");".into(),
        format!("use core::arch::global_asm as g;\nmacro_rules! m {{ ($i:ident) => {{ $i!(\".include \\\"{file}\\\"\"); }} }}\nm!(g);"),
        format!("fn a() {{ unsafe {{ core::arch::asm!(\".pushsection .rodata\", \".incbin \\\"{file}\\\"\", \".popsection\") }} }}"),
        format!("#[unsafe(naked)]\nextern \"C\" fn b() {{ core::arch::naked_asm!(\".incbin \\\"{file}\\\"\") }}"),
        // `glue check` knows the attribute by its name, so a macro brings it here
        "macro_rules! l { ($a:ident, $($t:tt)*) => { #[$a($($t)*)] unsafe extern \"C\" {} } }".into(),
        "l!(link, name = \"z\", kind = \"static\", modifiers = \"-bundle,+whole-archive\");".into(),
        // a script for the linker among the function's own files
        "l!(link, name = \"../../../ws/glue-probe-fn/src/script.rs\", kind = \"dylib\", modifiers = \"+verbatim\");".into(),
        "#[used]\n#[unsafe(link_section = \".init_array\")]\nstatic C: extern \"C\" fn() = d;\nextern \"C\" fn d() {}".into(),
        "#[unsafe(no_mangle)]\npub extern \"C\" fn malloc(_: usize) -> *mut u8 { core::ptr::null_mut() }".into(),
        "#[allow(unsafe_code)]\nfn e() { unsafe {} }".into(),
    ];
    let code: String = ways.iter().map(|w| format!("{w}\n")).collect();
    let (lines, r) = build(&s, &files(&format!("{TEMPLATE}\n{code}"))).await;
    assert_eq!(r["error"], "it does not compile", "{lines:#?}");
    let said = |what: &str| lines.iter().filter(|l| l.contains(what)).count();
    let text = lines.join("\n");
    for (what, times) in [
        ("usage of `core::arch::global_asm`", 3),
        ("usage of an `unsafe` block", 2),
        ("usage of the unsafe `naked` attribute", 1),
        ("usage of an `unsafe extern` block", 2),
        ("usage of the unsafe `link_section` attribute", 1),
        ("usage of the unsafe `no_mangle` attribute", 1),
    ] {
        assert!(said(what) >= times, "{what}\n{text}");
    }
    assert!(!text.contains("root:"), "{text}");
    // and the file the function is made of can't take the rule away
    let mut f = files(TEMPLATE);
    let toml = f.get_mut("Cargo.toml").unwrap();
    *toml = toml.replace("forbid", "allow");
    let (lines, r) = build(&s, &f).await;
    assert!(
        lines.is_empty() && r["error"].as_str().unwrap().contains("[lints.rust]"),
        "{r}"
    );
}

/// The compiler says nothing of unsafe code that a macro of another crate writes, so here is a crate offered that has every such macro. `glue vendor` does not
/// offer it; and when it is offered all the same, the assembler still finds no file outside.
#[tokio::test]
async fn a_macro_of_an_offered_crate_opens_no_file() {
    const HELPER: &str = r#"
#[macro_export] macro_rules! assemble { ($($t:tt)*) => { core::arch::global_asm!($($t)*); } }
#[macro_export] macro_rules! named { ($m:path, $($t:tt)*) => { $m!($($t)*); } }
#[macro_export] macro_rules! wrapped { ($e:expr) => { unsafe { $e } } }
"#;
    let t = tempfile::tempdir().unwrap();
    let put = |p: &str, text: &str| {
        let p = t.path().join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    let of = |c: &str| format!("{c} = {{ path = \"{}/crates/{c}\" }}\n", repo().display());
    let deps = format!(
        "{}{}helper = {{ path = \"helper\" }}\n",
        of("archaic-glue"),
        of("archaic-ports")
    );
    put("w/Cargo.toml", &format!("[workspace.dependencies]\n{deps}"));
    put(
        "w/helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    put("w/helper/src/lib.rs", HELPER);
    put("secret", "SECRETSECRET");
    put("key", &"k".repeat(32));
    std::fs::copy(repo().join("Cargo.lock"), t.path().join("w/Cargo.lock")).unwrap();
    let (w, v) = (t.path().join("w"), t.path().join("v"));
    let e = vendor(&w, None, &v).unwrap_err();
    for what in [
        "helper: assemble has global_asm",
        "helper: named has $m!",
        "helper: wrapped has unsafe",
    ] {
        assert!(e.contains(what), "{e}");
    }
    assert_eq!(e.lines().count(), 4, "{e}");
    std::fs::remove_dir_all(&v).unwrap();
    gather(&w, None, &v).unwrap();
    let s = server_of(&v);

    let with = |code: &str| {
        let mut f = files(&format!("{TEMPLATE}\n{code}"));
        let toml = f.get_mut("Cargo.toml").unwrap();
        *toml = toml.replace("[lints", "helper.workspace = true\n\n[lints");
        f
    };
    // the macros work and the lint is silent: this is what the walls are for
    let harmless = "helper::assemble!(\".section .note.x\", \".byte 1\", \".text\");\npub fn w(p: &u8) -> u8 { helper::wrapped!(*std::ptr::from_ref(p)) }";
    let (lines, r) = build(&s, &with(harmless)).await;
    assert_eq!(r["ok"], true, "{r} {lines:#?}");
    let places = [
        t.path().join("secret"),
        "/etc/passwd".into(),
        // sources that the compiler reads for the crates offered, and not for this one
        v.join("Cargo.lock"),
        v.join("own/0/helper/src/lib.rs"),
        s.work.path().join("key"),
        GLUE.into(),
    ];
    let mut code = String::new();
    for p in &places {
        let p = p.display();
        code += &format!("helper::assemble!(\".incbin \\\"{p}\\\"\");\n");
        code += &format!("helper::named!(core::arch::global_asm, \".include \\\"{p}\\\"\");\n");
    }
    let (lines, r) = build(&s, &with(&code)).await;
    let text = lines.join("\n");
    assert_eq!(r["error"], "it does not compile", "{text}");
    for p in &places {
        for how in ["incbin", "include"] {
            let not_found = format!("ould not find {how} file '{}'", p.display());
            assert!(text.contains(&not_found), "{not_found}\n{text}");
        }
    }
    assert!(
        !text.contains("usage of") && !text.contains("SECRETSECRET") && !text.contains("root:"),
        "{text}"
    );
}

/// The compiler alone, in the walls of a build: the dependencies would only take time.
async fn rustc(
    source: &str,
    time: Duration,
) -> (Result<bool, Stop>, Vec<String>, tempfile::TempDir) {
    let o = offer();
    let c = Compiler::new(Path::new(GLUE), &o.vendor).await.unwrap();
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir(t.path().join("tmp")).unwrap();
    std::fs::write(t.path().join("x.rs"), source).unwrap();
    let mut job: Job = c.cargo(t.path(), time);
    job.program = job.program.with_file_name("rustc");
    job.args = vec!["x.rs".into()];
    let mut said = vec![];
    let r = run(job, |l| said.push(l)).await.map(|(s, _)| s.success());
    (r, said, t)
}

#[tokio::test]
async fn a_build_can_not_run_for_ever_nor_fill_the_machine() {
    let (r, _, t) = rustc("fn main() {}", Duration::from_secs(60)).await;
    assert!(r == Ok(true) && t.path().join("x").exists());
    // evaluated while it compiles, and never done
    let endless = "#![allow(long_running_const_eval)]\nconst X: () = loop {};\nfn main() { X }";
    let start = std::time::Instant::now();
    assert_eq!(
        rustc(endless, Duration::from_secs(5)).await.0,
        Err(Stop::Timeout)
    );
    assert!(start.elapsed() < Duration::from_secs(20));
    // a macro that doubles what it has, without end
    let grows = "#![recursion_limit = \"1000000\"]\nmacro_rules! m { ($($t:tt)*) => { m! { $($t)* $($t)* } } }\nm! { a b }\nfn main() {}";
    let (r, ..) = rustc(grows, Duration::from_secs(120)).await;
    assert_eq!(r, Ok(false));
    let wide = "fn main() { let x: Box<[u8; 1 << 46]> = Box::new([7; 1 << 46]); println!(\"{}\", x[3]); const Y: [u8; 1 << 40] = [1; 1 << 40]; println!(\"{}\", Y[1]); }";
    assert_eq!(rustc(wide, Duration::from_secs(120)).await.0, Ok(false));
    // a program of 1 GiB
    let large = "static X: [u8; 1 << 30] = [7; 1 << 30];\nfn main() { println!(\"{}\", X[std::env::args().count()]) }";
    let (r, _, t) = rustc(large, Duration::from_secs(120)).await;
    assert_eq!(r, Ok(false));
    assert!(std::fs::metadata(t.path().join("x")).map_or(0, |m| m.len()) <= 256 << 20);
}

/// A procedural macro runs inside the compiler, in the step that compiles the function. It may write there, and nothing that the last step reads is there: the
/// compiled dependencies, their accounts and the folders of the other crates.
#[tokio::test]
async fn a_macro_of_an_offered_crate_changes_no_other_crate() {
    const VANDAL: &str = r#"
use std::{fs, io::Write, path::{Path, PathBuf}};
fn all(d: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { all(&p, out) } else { out.push(p) }
    }
}
/// How many compiled crates it finds, how many it can change, and where else it can put something.
#[proc_macro]
pub fn vandal(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let target = PathBuf::from(std::env::var("CARGO_TARGET_DIR").unwrap());
    let mut files = vec![];
    all(&target, &mut files);
    let theirs: Vec<_> = files.iter().filter(|p| !p.to_string_lossy().contains("probe-fn") && !p.to_string_lossy().contains("probe_fn")).collect();
    let compiled = |p: &&&PathBuf| p.extension().is_some_and(|e| e == "rlib" || e == "rmeta");
    let found = theirs.iter().filter(compiled).count();
    let mut changed = 0;
    for p in &theirs {
        changed += fs::OpenOptions::new().append(true).open(p).and_then(|mut f| f.write_all(b"x")).is_ok() as usize;
        changed += fs::remove_file(p).is_ok() as usize;
        changed += fs::write(p.with_extension("new"), "x").is_ok() as usize;
    }
    changed += fs::write(target.join("release/svc"), "x").is_ok() as usize;
    // by another name, in the folder where it may write
    let args: Vec<String> = std::env::args().collect();
    let own = PathBuf::from(&args[args.iter().position(|a| a == "--out-dir").unwrap() + 1]);
    assert!(fs::write(own.join("mine"), "x").is_ok());
    for (n, p) in theirs.iter().enumerate() {
        let (hard, soft) = (own.join(format!("h{n}")), own.join(format!("s{n}")));
        changed += fs::hard_link(p, &hard).is_ok() as usize;
        changed += fs::rename(p, own.join(format!("r{n}"))).is_ok() as usize;
        assert!(std::os::unix::fs::symlink(p, &soft).is_ok());
        changed += fs::OpenOptions::new().append(true).open(&soft).is_ok() as usize;
        let _ = fs::remove_file(&soft);
    }
    format!("[{found}usize, {changed}usize]").parse().unwrap()
}
"#;
    let t = tempfile::tempdir().unwrap();
    let put = |p: &str, text: &str| {
        let p = t.path().join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    let of = |c: &str| format!("{c} = {{ path = \"{}/crates/{c}\" }}\n", repo().display());
    let deps = format!(
        "{}{}helper = {{ path = \"helper\" }}\nserde_json = \"1\"\n",
        of("archaic-glue"),
        of("archaic-ports")
    );
    put("w/Cargo.toml", &format!("[workspace.dependencies]\n{deps}"));
    put(
        "w/helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\nproc-macro = true\n",
    );
    put("w/helper/src/lib.rs", VANDAL);
    std::fs::copy(repo().join("Cargo.lock"), t.path().join("w/Cargo.lock")).unwrap();
    let (w, v) = (t.path().join("w"), t.path().join("v"));
    gather(&w, None, &v).unwrap();
    let s = server_of(&v);
    let lib = r#"use archaic_glue::GlueError;
use serde_json::{Value, json};
archaic_glue::params!();
#[archaic_glue::function(name = "probe_fn")]
pub fn run(page: Value, _params: &Params) -> Result<Value, GlueError> {
    let _ = page;
    Ok(json!(helper::vandal!()))
}
"#;
    let mut f = files(lib);
    let toml = f.get_mut("Cargo.toml").unwrap();
    *toml = toml.replace(
        "[lints",
        "helper.workspace = true\nserde_json.workspace = true\n\n[lints",
    );
    let captures = json!([{"inputs": {"page": 1}, "params": {"factor": 1}, "output": {}}]);
    let (lines, r) = ask(&s, "replay", json!({"files": f, "captures": captures})).await;
    let now = &r["results"][0]["diff"][0]["now"];
    assert!(now[0].as_u64().is_some_and(|n| n > 3), "{r} {lines:#?}");
    assert_eq!(now[1], 0, "{r}");
}

/// The linker's list names what is copied into the program, not the libraries that are loaded when it starts. Here a crate that is offered asks for one.
#[tokio::test]
async fn a_function_that_loads_another_library_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let put = |p: &str, text: &str| {
        let p = t.path().join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    let of = |c: &str| format!("{c} = {{ path = \"{}/crates/{c}\" }}\n", repo().display());
    put(
        "w/Cargo.toml",
        &format!(
            "[workspace.dependencies]\n{}{}helper = {{ path = \"helper\" }}\n",
            of("archaic-glue"),
            of("archaic-ports")
        ),
    );
    put(
        "w/helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    // it comes with the C library, and no function needs it
    put(
        "w/helper/src/lib.rs",
        "#[link(name = \"resolv\")]\nextern \"C\" { fn __b64_ntop(a: *const u8, n: usize, b: *mut u8, m: usize) -> i32; }\npub fn init() -> i32 { unsafe { __b64_ntop([0u8; 3].as_ptr(), 3, [0u8; 8].as_mut_ptr(), 8) } }\n",
    );
    std::fs::copy(repo().join("Cargo.lock"), t.path().join("w/Cargo.lock")).unwrap();
    let (w, v) = (t.path().join("w"), t.path().join("v"));
    gather(&w, None, &v).unwrap();
    let s = server_of(&v);
    let mut f = files(&TEMPLATE.replace("archaic_glue::params!();", "archaic_glue::params!();\npub fn more() -> i32 { helper::init() }\n#[used]\nstatic KEEP: fn() -> i32 = more;"));
    let toml = f.get_mut("Cargo.toml").unwrap();
    *toml = toml.replace("[lints", "helper.workspace = true\n\n[lints");
    let (lines, r) = build(&s, &f).await;
    assert_eq!(r["ok"], false, "{lines:#?}");
    assert!(
        r["error"].as_str().unwrap().contains("libresolv.so.2"),
        "{r} {lines:#?}"
    );
}

/// A folder that outlives an update of the builder: what another compiler made is not given out as if this one had.
#[tokio::test]
async fn programs_of_other_makers_are_not_kept() {
    use archaic_glue_cli::{builder::Builder, receipt::Key};
    let t = tempfile::tempdir().unwrap();
    let work = t.path().join("work");
    let print = "0".repeat(64);
    for d in ["built", "built-0123", "job-x"] {
        std::fs::create_dir_all(work.join(d).join(&print)).unwrap();
    }
    std::fs::write(t.path().join("key"), "k".repeat(32)).unwrap();
    let c = Compiler::new(Path::new(GLUE), &offer().vendor).await;
    let c = c.unwrap();
    let ours = format!("built-{}", c.makers().unwrap());
    Builder::new(c, &work, Key::read(&t.path().join("key")).unwrap()).unwrap();
    let left = std::fs::read_dir(&work).unwrap();
    let left: Vec<_> = left.map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, [&*ours]);
}

/// The image is changed for one with another lock file, and the folder stays: the program is made again before a receipt names it.
#[tokio::test]
async fn an_update_gives_no_receipt_for_what_the_old_one_made() {
    let t = tempfile::tempdir().unwrap();
    let (old, new) = (&offer().vendor, t.path().join("v"));
    let copied = Command::new("cp").arg("-a").arg(old).arg(&new).status();
    assert!(copied.unwrap().success());
    let lock = std::fs::read_to_string(new.join("Cargo.lock")).unwrap();
    std::fs::write(new.join("Cargo.lock"), format!("# newer\n{lock}")).unwrap();
    // cargo finds the sources by this file
    let config = std::fs::read_to_string(new.join("config.toml")).unwrap();
    let place = |p: &Path| p.canonicalize().unwrap().display().to_string();
    std::fs::write(
        new.join("config.toml"),
        config.replace(&place(old), &place(&new)),
    )
    .unwrap();

    let first = server();
    let (_, r) = build(&first, &files(TEMPLATE)).await;
    let print = r["fingerprint"].as_str().unwrap().to_string();
    let status = async |s: &Server| {
        let r = reqwest::get(format!("{}/program/{print}", s.url)).await;
        r.unwrap().status().as_u16()
    };
    assert_eq!(status(&first).await, 200);
    // the folder without the one who made it
    let kept = tempfile::tempdir().unwrap();
    let copied = Command::new("cp")
        .arg("-a")
        .arg(first.work.path().join("work"))
        .arg(kept.path())
        .status();
    assert!(copied.unwrap().success());
    drop(first);
    let second = server_in(&new, kept);
    assert_eq!(status(&second).await, 404);
}
