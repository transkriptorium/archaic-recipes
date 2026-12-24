use archaic_glue_cli::check::check;
use archaic_glue_cli::compile::main_rs;
use archaic_glue_cli::image::catalogue;
use archaic_glue_cli::program::Signature;
use archaic_glue_cli::receipt::Facts;
use archaic_glue_cli::scaffold::{new, sync, synced};
use archaic_glue_cli::walled::clean;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn root() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("crates/glue-registry")).unwrap();
    let text = "[package]\nname = \"glue-registry\" # ours\n\n[dependencies]\n# glue:begin\nglue-old = 1\n# glue:end\nserde = \"1\"\n";
    std::fs::write(t.path().join("crates/glue-registry/Cargo.toml"), text).unwrap();
    t
}

#[test]
fn sync_rewrites_only_the_block() {
    let text = "a # glue\n# glue:begin (written by glue sync)\nx\ny\n# glue:end\nz";
    let out = synced(text, &["b-two".into(), "a-one".into()]).unwrap();
    assert_eq!(
        out,
        "a # glue\n# glue:begin (written by glue sync)\nglue-a-one = { path = \"../../glue/a-one\" }\nglue-b-two = { path = \"../../glue/b-two\" }\n# glue:end\nz"
    );
    assert_eq!(
        synced(&out, &["b-two".into(), "a-one".into()]).unwrap(),
        out
    );
    assert!(
        synced("# glue:begin\n", &[])
            .unwrap_err()
            .contains("glue:end")
    );
    let t = root();
    std::fs::create_dir_all(t.path().join("glue/no-crate")).unwrap();
    sync(t.path()).unwrap();
    let now = std::fs::read_to_string(t.path().join("crates/glue-registry/Cargo.toml")).unwrap();
    assert!(!now.contains("glue-old") && !now.contains("no-crate"));
    assert!(
        now.starts_with("[package]\nname = \"glue-registry\" # ours\n")
            && now.ends_with("serde = \"1\"\n")
    );
}

#[test]
fn a_new_function_keeps_the_rules() {
    let t = root();
    new(t.path(), "probe_fn").unwrap();
    let c = check(&t.path().join("glue/probe-fn"), None).unwrap();
    assert_eq!(
        (c.name.as_str(), c.version.as_str(), c.krate.as_str()),
        ("probe_fn", "0.1.0", "glue-probe-fn")
    );
    let now = std::fs::read_to_string(t.path().join("crates/glue-registry/Cargo.toml")).unwrap();
    assert!(now.contains("glue-probe-fn = { path = \"../../glue/probe-fn\" }"));
    assert!(
        new(t.path(), "probe_fn")
            .unwrap_err()
            .contains("is there already")
    );
    for bad in ["Probe", "", "../x", "a-b", "1a"] {
        assert!(new(t.path(), bad).is_err(), "{bad}");
    }
}

/// The template with `from` in one of its files replaced.
fn changed(t: &Path, file: &str, from: &str, to: &str) -> PathBuf {
    let dir = t.join("glue/probe-fn");
    let _ = std::fs::remove_dir_all(&dir);
    new(t, "probe_fn").unwrap();
    let text = std::fs::read_to_string(dir.join(file)).unwrap();
    assert!(text.contains(from), "{from}");
    std::fs::write(dir.join(file), text.replace(from, to)).unwrap();
    dir
}

#[test]
fn check_names_what_breaks_the_rules() {
    let t = root();
    let toml = "Cargo.toml";
    let deps = "[dependencies]\n";
    let dep = |d: &str| format!("{deps}{d}\n");
    let forbid = "unsafe_code = \"forbid\"";
    let cases: Vec<(&str, &str, String, &str)> = vec![
        (
            toml,
            forbid,
            "unsafe_code = \"deny\"".into(),
            "[lints.rust]",
        ),
        (
            toml,
            forbid,
            format!("{forbid}\nwarnings = \"allow\""),
            "no other lints",
        ),
        (
            toml,
            "[lints.rust]",
            "[lints.clippy]".into(),
            "[lints.rust]",
        ),
        (
            toml,
            "publish = false",
            "build = \"src/x.rs\"".into(),
            "`build`",
        ),
        (toml, "publish = false", "links = \"z\"".into(), "`links`"),
        (
            toml,
            "publish = false",
            "version.workspace = true".into(),
            "Cargo.toml",
        ),
        (toml, "0.1.0", "0.1.0-rc1".into(), "0.1.0-rc1"),
        (toml, "0.1.0", "0.01.0".into(), "0.01.0"),
        (toml, "glue-probe-fn", "probe".into(), "`probe`"),
        (
            toml,
            "glue-probe-fn",
            "glue-other".into(),
            "name = \"other\"",
        ),
        (
            toml,
            deps,
            format!("[lib]\nproc-macro = true\n{deps}"),
            "[lib]",
        ),
        (
            toml,
            deps,
            format!("[build-dependencies]\ncc = \"1\"\n{deps}"),
            "[build-dependencies]",
        ),
        (
            toml,
            deps,
            format!("[patch.crates-io]\nserde = {{ path = \"/x\" }}\n{deps}"),
            "[patch]",
        ),
        (toml, deps, format!("[workspace]\n{deps}"), "[workspace]"),
        (
            toml,
            deps,
            format!("[target.x86_64-unknown-linux-gnu.dependencies]\ncc = \"1\"\n{deps}"),
            "[target]",
        ),
        (
            toml,
            deps,
            dep("regex = \"1\""),
            "write `regex.workspace = true`",
        ),
        (
            toml,
            deps,
            dep("regex = { git = \"https://example.org/x\" }"),
            "write `regex.workspace = true`",
        ),
        (
            toml,
            deps,
            dep("regex = { workspace = true, path = \"/x\" }"),
            "`regex`: `path`",
        ),
        (
            toml,
            deps,
            dep("regex = { workspace = true, package = \"serde\" }"),
            "`regex`: `package`",
        ),
        (
            toml,
            "edition = \"2024\"",
            "edition = \"2021\"".into(),
            "edition = \"2024\"",
        ),
        (
            toml,
            "edition = \"2024\"\n",
            "".into(),
            "edition = \"2024\"",
        ),
        (
            "src/lib.rs",
            "#[archaic_glue::function",
            "#[other".into(),
            "0 functions",
        ),
        (
            "src/lib.rs",
            "\n#[cfg(test)]",
            "\n#[archaic_glue::function(name = \"b\")]\nfn b() {}\n#[cfg(test)]".into(),
            "2 functions",
        ),
    ];
    for (file, from, to, why) in cases {
        let e = check(&changed(t.path(), file, from, &to), None)
            .unwrap_err()
            .to_string();
        assert!(e.contains(why), "{to}: {e}");
    }
    let dir = changed(t.path(), toml, deps, deps).join("build.rs");
    std::fs::write(&dir, "fn main() {}").unwrap();
    assert!(
        check(dir.parent().unwrap(), None)
            .unwrap_err()
            .to_string()
            .contains("build.rs")
    );
}

#[test]
fn code_from_a_website_takes_only_what_is_offered() {
    let t = root();
    let offered: BTreeSet<_> = ["archaic-glue", "archaic-ports", "serde"]
        .map(String::from)
        .into();
    let with = |d: &str| {
        let dir = changed(
            t.path(),
            "Cargo.toml",
            "[dependencies]\n",
            &format!("[dependencies]\n{d}\n"),
        );
        check(&dir, Some(&offered))
    };
    assert!(with("").is_ok());
    assert!(
        with("regex.workspace = true")
            .unwrap_err()
            .message
            .contains("`regex` is not offered here; there are archaic-glue, ")
    );
}

fn facts() -> Facts {
    let page = || [("page".to_string(), "pool".to_string())].into();
    Facts {
        signature: Signature {
            name: "reading_vote".into(),
            version: "0.1.0".into(),
            inputs: page(),
            optional: Default::default(),
            outputs: page(),
            params_schema: serde_json::json!({}),
        },
        fingerprint: format!("sha256:{}", "2".repeat(64)),
        lock: "lock".into(),
        compiler: "rustc 1.0.0".into(),
        sha256: String::new(),
        at: 0,
    }
}

#[test]
fn what_is_generated_is_as_agreed() {
    assert_eq!(main_rs("reading_vote"), include_str!("golden/main.rs.txt"));
    let image = format!(
        "registry.example/archaic/glue-reading-vote@sha256:{}",
        "1".repeat(64)
    );
    assert_eq!(
        catalogue(&facts(), &image),
        include_str!("golden/catalogue.yaml")
    );
    // one that takes images has other walls, and may do without them
    let mut f = facts();
    f.signature.inputs.insert("image".into(), "image".into());
    f.signature.optional.insert("image".into());
    let entry = catalogue(&f, &image);
    assert!(
        entry.contains("closed: image_function\n") && entry.contains(r#""optional":["image"]"#),
        "{entry}"
    );
}

#[test]
fn lines_are_shown_and_never_obeyed() {
    let line = "a\u{1b}[31mb\u{202e}c\td\r\u{7}\u{9b}e\u{2066}ñ";
    assert_eq!(clean(line.as_bytes()), "a[31mbc\tdeñ");
    assert_eq!(clean(b"\xff\xfe"), "\u{fffd}\u{fffd}");
}

/// A function that builds and can't be placed would be found out only when it is published.
#[test]
fn a_name_leaves_room_for_the_version_behind_it() {
    let t = root();
    let with = |n: usize, version: &str| {
        let name = "a".repeat(n);
        let dir = changed(
            t.path(),
            "Cargo.toml",
            "glue-probe-fn",
            &format!("glue-{name}"),
        );
        for (f, from, to) in [
            ("Cargo.toml", "0.1.0", version),
            ("src/lib.rs", "probe_fn", &name),
        ] {
            let text = std::fs::read_to_string(dir.join(f)).unwrap();
            std::fs::write(dir.join(f), text.replace(from, to)).unwrap();
        }
        check(&dir, None).map(drop).map_err(|e| e.message)
    };
    assert_eq!(with(47, "0.1.0"), Ok(()));
    let e = with(48, "0.1.0").unwrap_err();
    assert!(e.contains("it may have 47 characters"), "{e}");
    let e = with(47, "0.10.0").unwrap_err();
    assert!(e.contains("it may have 46 characters"), "{e}");
}

/// It sees nothing but pages, and what it prints is in the log of its host.
#[test]
fn a_function_prints_nothing() {
    let t = root();
    let with = |more: &str| {
        let from = "archaic_glue::params!();";
        check(
            &changed(t.path(), "src/lib.rs", from, &format!("{more}\n{from}")),
            None,
        )
    };
    for (what, name) in [
        ("fn f() { println!(\"{}\", 1); }", "println!"),
        ("fn f() { let _ = dbg!(1); }", "dbg!"),
        ("fn f() { std::eprint ! (\"a\"); }", "eprint!"),
        ("macro_rules! m { () => { print!(\"a\") } }", "print!"),
    ] {
        let e = with(what).unwrap_err();
        assert!(e.message.contains(&format!("`{name}`")), "{what}: {e}");
    }
    // no macros, and what runs in its tests only is in nobody's log
    with("fn a(print: u8, s: (u8,)) -> bool { let dbg = 1; print != 1 && dbg != 2 && s.0 != 1 }")
        .unwrap();
    with("#[cfg(test)] mod more { use super::*; #[test] fn a() { println!(\"{:?}\", dbg!(1)); } }")
        .unwrap();
    with("#[cfg(test)] use std::fmt; #[test] fn b() { eprintln!(\"b\"); }").unwrap();
    let e = with("#[cfg(test)] use std::fmt; fn b() { eprintln!(\"b\"); }").unwrap_err();
    assert!(e.message.contains("`eprintln!`"), "{e}");
    with("/// `println!`\nfn print(dbg: bool) -> bool { let s = \"println!()\"; !dbg && s.is_empty() }").unwrap();
}

/// Linked into a host, the next call finds it there, and that can be another client's page.
#[test]
fn nothing_of_a_call_stays() {
    let t = root();
    let with = |more: &str| {
        let from = "archaic_glue::params!();";
        check(
            &changed(t.path(), "src/lib.rs", from, &format!("{more}\n{from}")),
            None,
        )
    };
    for (what, name) in [
        (
            "static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);",
            "static N",
        ),
        (
            "fn f() { static LAST: Mutex<String> = Mutex::new(String::new()); }",
            "static LAST",
        ),
        (
            "static A: LazyLock<RwLock<u8>> = LazyLock::new(|| RwLock::new(0));",
            "static A",
        ),
        ("fn f() { std::thread::spawn(|| ()); }", "thread::spawn"),
        (
            "use std::thread::{self, spawn}; fn f() { spawn(|| ()); }",
            "thread::spawn",
        ),
        ("fn f() { std::thread::Builder::new(); }", "thread::Builder"),
        (
            "use std::thread::{Builder, sleep}; fn f() { Builder::new(); }",
            "thread::Builder",
        ),
        ("static HEAD: Mutex2<Cell<u8>> = x;", "static HEAD"),
        (
            "use archaic_ports::Cell; static HEAD: M<std::cell::Cell<u8>> = x;",
            "static HEAD",
        ),
    ] {
        let e = with(what).unwrap_err();
        assert!(e.message.contains(&format!("`{name}`")), "{what}: {e}");
    }
    let e = with("static LAST: std::sync::OnceLock<u8> = std::sync::OnceLock::new();").unwrap_err();
    assert!(e.message.contains("use a `LazyLock`"), "{e}");
    for fine in [
        "use archaic_ports::Cell; static HEAD: LazyLock<Vec<Cell>> = LazyLock::new(Vec::new);",
        "use archaic_ports::{Table, Cell}; static HEAD: LazyLock<Vec<Cell>> = LazyLock::new(Vec::new);",
        "static HEAD: LazyLock<Vec<archaic_ports::Cell>> = LazyLock::new(Vec::new);",
        "static WORDS: [&str; 2] = [\"a\", \"b\"];",
        "static RE: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(Vec::new);",
        "fn f(a: &'static str) { let m = std::cell::RefCell::new(a); std::thread::scope(|s| { s.spawn(|| ()); }); }",
        "#[cfg(test)] mod more { static N: Mutex<u8> = Mutex::new(0); }",
    ] {
        with(fine).unwrap();
    }
}

/// These say to the compiler what it is to make, where from, and what the linker gets. A function has no use for them.
#[test]
fn no_attribute_may_choose_what_is_compiled_or_linked() {
    let t = root();
    let with = |more: &str| {
        let whole = |a: &str| format!("{more}\n{a}");
        let from = "archaic_glue::params!();";
        check(&changed(t.path(), "src/lib.rs", from, &whole(from)), None)
    };
    for (what, name) in [
        ("#[link(name = \"x\")] unsafe extern \"C\" {}", "link"),
        ("# [ r#link(name = \"x\") ] unsafe extern \"C\" {}", "link"),
        ("#![crate_name = \"svc\"]", "crate_name"),
        ("#![crate_type = \"proc-macro\"]", "crate_type"),
        ("#[path = \"/etc/passwd\"] mod x;", "path"),
        (
            "mod y { fn f() { #[cfg_attr(all(), path = \"x\")] mod x; } }",
            "path",
        ),
        (
            "macro_rules! m { () => { #[link(name = \"x\")] unsafe extern \"C\" {} } }",
            "link",
        ),
    ] {
        let e = with(what).unwrap_err();
        assert!(e.message.contains(&format!("`{name}`")), "{what}: {e}");
    }
    // the words themselves are ordinary ones
    with("/// `#[path]`\nfn path(link: &str) -> &str { let crate_name = \"#[link]\"; if link.is_empty() { crate_name } else { link } }").unwrap();
    // what is no Rust yet is for the compiler to say, with its place
    with("fn f() { (").unwrap();
}
