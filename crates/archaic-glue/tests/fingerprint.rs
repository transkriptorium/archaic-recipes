use std::path::Path;

fn put(dir: &Path, p: &str, text: &str) {
    let p = dir.join(p);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn now(dir: &Path) -> Result<String, String> {
    archaic_glue::fingerprint(dir).map_err(|e| e.to_string())
}

fn a_crate() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    put(t.path(), "Cargo.toml", "[package]\n");
    put(t.path(), "params.schema.json", "{}\n");
    put(t.path(), "src/lib.rs", "fn a() {}\n");
    t
}

#[test]
fn it_is_stable_and_covers_every_source() {
    let t = a_crate();
    let dir = t.path();
    let first = now(dir).unwrap();
    assert!(first.starts_with("sha256:") && first.len() == 71, "{first}");
    put(dir, "target/debug/x.rs", "x");
    put(dir, "README.md", "x");
    assert_eq!(now(dir).unwrap(), first);
    // a browser sends other line ends than an editor writes
    put(dir, "Cargo.toml", "[package]\r\n");
    put(dir, "src/lib.rs", "fn a() {}\r\n");
    assert_eq!(now(dir).unwrap(), first);
    put(dir, "src/sub/b.rs", "");
    let second = now(dir).unwrap();
    assert_ne!(second, first);
    put(dir, "src/lib.rs", "fn b() {}");
    assert_ne!(now(dir).unwrap(), second);
    std::fs::remove_file(dir.join("params.schema.json")).unwrap();
    assert!(now(dir).unwrap_err().contains("params.schema.json"));
}

#[test]
fn what_it_can_not_cover_is_refused() {
    let t = a_crate();
    for (code, what) in [
        (
            "const A: &str = include_str!(\"../a.txt\");",
            "include_str!",
        ),
        (
            "const A: &str = core::r#include_str /* x */ ! (\"a\");",
            "include_str!",
        ),
        ("use core::include_bytes as x;", "include_bytes!"),
        ("fn a() { include!(\"b.in\") }", "include!"),
        (
            "macro_rules! m { () => { include_str!(\"a\") } }",
            "include_str!",
        ),
        ("#[path = \"../../x.rs\"] mod b;", "#[path]"),
        (
            "#[cfg_attr(all(), path = \"../../x.rs\")] mod b;",
            "#[path]",
        ),
        ("const A: &str = env!(\"HOME\");", "env!"),
        (
            "const A: Option<&str> = option_env!(\"HOME\");",
            "option_env!",
        ),
        ("fn (", "not Rust"),
    ] {
        put(t.path(), "src/lib.rs", code);
        let e = now(t.path()).unwrap_err();
        assert!(
            e.starts_with("src/lib.rs: ") && e.contains(what),
            "{code}: {e}"
        );
    }
    let fine = "//! include_str!(\"a\") and #[path = \"b\"]\nfn a(path: &str) { let path = \"include!(x)\"; let _ = std::env::args(); }";
    put(t.path(), "src/lib.rs", fine);
    now(t.path()).unwrap();
    for f in ["src/linked.rs", "params.schema.json"] {
        let _ = std::fs::remove_file(t.path().join(f));
        std::os::unix::fs::symlink("/etc/hostname", t.path().join(f)).unwrap();
        assert!(
            now(t.path())
                .unwrap_err()
                .contains(&format!("{f} is a link"))
        );
        std::fs::remove_file(t.path().join(f)).unwrap();
        put(t.path(), "params.schema.json", "{}");
    }
}
