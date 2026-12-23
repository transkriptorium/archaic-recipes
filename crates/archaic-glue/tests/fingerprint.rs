use std::path::Path;
use std::process::Command;

fn put(dir: &Path, p: &str, text: &str) {
    let p = dir.join(p);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn now(dir: &Path) -> Result<String, String> {
    archaic_glue::fingerprint(dir).map_err(|e| e.to_string())
}

fn a_crate() -> tempfile::TempDir {
    let t = tempfile::Builder::new()
        .prefix("a crate")
        .tempdir()
        .unwrap();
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
fn a_link_or_a_build_script_is_refused() {
    let t = a_crate();
    let dir = t.path();
    put(dir, "elsewhere/b.rs", "");
    for (link, to) in [
        ("src/b.rs", "elsewhere/b.rs"),
        ("src/sub", "elsewhere"),
        ("src/gone.rs", "nowhere"),
    ] {
        std::os::unix::fs::symlink(dir.join(to), dir.join(link)).unwrap();
        let e = now(dir).unwrap_err();
        assert!(e.contains(&format!("{link} is a link")), "{e}");
        std::fs::remove_file(dir.join(link)).unwrap();
    }
    put(dir, "build.rs", "fn main() {}");
    assert!(now(dir).unwrap_err().contains("no build script"));
    std::fs::remove_file(dir.join("build.rs")).unwrap();
    put(dir, "Cargo.toml", "[package]\nbuild = \"elsewhere/b.rs\"\n");
    assert!(now(dir).unwrap_err().contains("no build script"));
    put(dir, "Cargo.toml", "[package]\n");
    std::fs::rename(dir.join("src"), dir.join("other")).unwrap();
    std::os::unix::fs::symlink(dir.join("other"), dir.join("src")).unwrap();
    assert!(now(dir).unwrap_err().contains("src is a link"));
}

/// Compiles `root` of the crate as cargo would, and says what came in from outside.
fn compiled(dir: &Path, root: &str) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let out = Command::new("rustc")
        .args(["--crate-type=lib", "--crate-name=x", "--edition=2024"])
        .args(["--emit=metadata,dep-info", "--out-dir=out", root])
        .env("SECRET", "s")
        .current_dir(dir)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    let dep_info = std::fs::read_to_string(dir.join("out/x.d")).unwrap();
    archaic_glue::brought_in(&dep_info, dir, dir).map_err(|e| e.to_string())
}

/// By the compiler's account, so that no disguise in the source helps.
#[test]
fn whatever_comes_in_from_outside_is_named() {
    let t = a_crate();
    let dir = t.path();
    put(dir, "x.txt", "x");
    put(dir, "y.rs", "");
    put(dir, "src/data.txt", "x");
    let brings = |code: &str| {
        put(dir, "src/lib.rs", code);
        compiled(dir, "src/lib.rs").unwrap()
    };
    let cases = [
        ("const _: &str = include_str!(\"../x.txt\");", "x.txt"),
        (
            "const _: &str = include_str!(\"data.txt\");",
            "src/data.txt",
        ),
        (
            "use core::include_bytes as f;\nconst _: &[u8] = f!(\"../x.txt\");",
            "x.txt",
        ),
        ("#[path = \"../y.rs\"] mod b;", "y.rs"),
        ("#[cfg_attr(all(), path = \"../y.rs\")] mod b;", "y.rs"),
        (
            "macro_rules! m { ($p:ident $f:literal) => { #[$p = $f] mod b; } }\nm!(path \"../y.rs\");",
            "y.rs",
        ),
        (
            "macro_rules! m { ($i:ident) => { $i!(\"../y.rs\"); } }\nm!(include);",
            "y.rs",
        ),
        (
            "use std::env as e;\nconst _: &str = e!(\"SECRET\");",
            "$SECRET",
        ),
        (
            "const _: Option<&str> = option_env!(\"NOT_THERE\");",
            "$NOT_THERE",
        ),
    ];
    for (code, what) in cases {
        let got = brings(code);
        assert!(got.len() == 1 && got[0].ends_with(what), "{code}: {got:?}");
    }
    let fine = "mod sub;\npub fn a(path: &str) -> usize { let include = \"include_str!(x)\"; let _ = std::env::args(); path.len() + include.len() }";
    put(dir, "src/sub/mod.rs", "pub mod deep;");
    put(dir, "src/sub/deep.rs", "");
    assert_eq!(brings(fine), Vec::<String>::new());
    // `[lib] path = "../y.rs"` in Cargo.toml: what was compiled is not this crate
    assert!(
        compiled(dir, "y.rs")
            .unwrap_err()
            .contains("does not name src/lib.rs")
    );
}

#[test]
fn an_account_of_something_else_is_no_account() {
    let t = a_crate();
    let dir = t.path();
    let lib = dir
        .join("src/lib.rs")
        .display()
        .to_string()
        .replace(' ', "\\ ");
    // the form of cargo's own file, one rule and no line per file
    let cargos = format!(
        "{}/target/release/libx.rlib: {lib} /etc/passwd\n",
        dir.display()
    );
    for nothing in [
        "",
        "\n",
        "# env-dep:HOME=/\n",
        &cargos,
        "x.d: src/lib.rs\n\nother/src/lib.rs:\n",
    ] {
        let e = archaic_glue::brought_in(nothing, dir, dir).unwrap_err();
        assert!(
            e.to_string().contains("does not name src/lib.rs"),
            "{nothing}"
        );
    }
}
