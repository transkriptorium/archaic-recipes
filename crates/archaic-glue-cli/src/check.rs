//! What a glue crate may be. The rules are a list of what is allowed: a key nobody thought of is refused.
use std::collections::BTreeSet;
use std::path::Path;
use toml::{Table, Value};

/// A crate that keeps the rules.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    /// The function, `reading_vote`.
    pub name: String,
    pub version: String,
    /// `glue-reading-vote`.
    pub krate: String,
    pub dependencies: BTreeSet<String>,
}

pub fn good_name(n: &str) -> bool {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    n.starts_with(|c: char| c.is_ascii_lowercase()) && n.chars().all(ok) && n.len() <= 48
}

pub fn good_version(v: &str) -> bool {
    let part = |p: &str| {
        let digits = !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit());
        digits && (p == "0" || !p.starts_with('0'))
    };
    v.split('.').count() == 3 && v.split('.').all(part)
}

const PACKAGE: [&str; 8] = [
    "name",
    "version",
    "edition",
    "rust-version",
    "publish",
    "description",
    "license",
    "repository",
];

fn dependency(name: &str, v: &Value, offered: Option<&BTreeSet<String>>) -> Result<(), String> {
    let none = Table::new();
    let t = v.as_table().unwrap_or(&none);
    if t.get("workspace") != Some(&Value::Boolean(true)) {
        return Err(format!(
            "dependency `{name}`: write `{name}.workspace = true`, its version is that of the workspace"
        ));
    }
    let known = ["workspace", "features", "default-features"];
    if let Some(k) = t.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(format!("dependency `{name}`: `{k}` is not allowed"));
    }
    match offered {
        Some(all) if !all.contains(name) => {
            let all: Vec<_> = all.iter().map(String::as_str).collect();
            Err(format!(
                "dependency `{name}` is not offered here; there are {}",
                all.join(", ")
            ))
        }
        _ => Ok(()),
    }
}

/// Checks the crate in `dir`. `offered`: the only dependencies it may have; for code that comes from a website.
pub fn check(dir: &Path, offered: Option<&BTreeSet<String>>) -> Result<Checked, String> {
    let read = |f: &str| {
        let text = std::fs::read_to_string(dir.join(f));
        text.map_err(|e| format!("{f}: {e}"))
    };
    let manifest: Table = read("Cargo.toml")?
        .parse()
        .map_err(|e: toml::de::Error| format!("Cargo.toml: {}", e.message()))?;
    if dir.join("build.rs").exists() {
        return Err("build.rs: a glue function has no build script".into());
    }
    let allowed = ["package", "dependencies", "dev-dependencies", "lints"];
    if let Some(k) = manifest.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("Cargo.toml: `[{k}]` is not allowed"));
    }
    // unsafe code could do what no list of the compiler names: the assembler opens files by itself, and a section can hold code that runs before `main`.
    // Here and not only in our build, so that it holds wherever the crate is compiled and is in its fingerprint
    let forbids = "[lints.rust]\nunsafe_code = \"forbid\"\n".parse::<Table>();
    if manifest.get("lints") != forbids.expect("ours").get("lints") {
        return Err(
            "Cargo.toml: it needs [lints.rust] with unsafe_code = \"forbid\", and no other lints"
                .into(),
        );
    }
    let table = |k: &str| manifest.get(k).and_then(Value::as_table);
    let package = table("package").ok_or("Cargo.toml: no [package]")?;
    if let Some(k) = package.keys().find(|k| !PACKAGE.contains(&k.as_str())) {
        return Err(format!("Cargo.toml: `{k}` in [package] is not allowed"));
    }
    let text = |k: &str| package.get(k).and_then(Value::as_str);
    let krate = text("name").ok_or("Cargo.toml: no name")?;
    let kebab = krate.strip_prefix("glue-").unwrap_or_default();
    let name = kebab.replace('-', "_");
    if !good_name(&name) || kebab.contains('_') {
        return Err(format!(
            "`{krate}`: the crate of the function `read_it` is called `glue-read-it`"
        ));
    }
    let version = text("version").ok_or("Cargo.toml: no version of its own")?;
    if !good_version(version) {
        return Err(format!("version `{version}` is not MAJOR.MINOR.PATCH"));
    }
    let mut dependencies = BTreeSet::new();
    for section in ["dependencies", "dev-dependencies"] {
        for (n, v) in table(section).into_iter().flatten() {
            dependency(n, v, offered)?;
            dependencies.insert(n.clone());
        }
    }
    // what the function is must be whole in its files: no links, and nothing brought in from elsewhere
    archaic_glue::fingerprint(dir).map_err(|e| e.to_string())?;

    let mut all = String::new();
    sources(&dir.join("src"), &mut all)?;
    let found: Vec<_> = all.split("#[archaic_glue::function").skip(1).collect();
    let [one] = found[..] else {
        return Err(format!(
            "src/ has {} functions with #[archaic_glue::function], and must have one",
            found.len()
        ));
    };
    let head = one.split(")]").next().unwrap_or_default();
    if !head.contains(&format!("name = \"{name}\"")) {
        return Err(format!(
            "the function of `{krate}` must have name = \"{name}\""
        ));
    }
    Ok(Checked {
        name,
        version: version.into(),
        krate: krate.into(),
        dependencies,
    })
}

fn sources(dir: &Path, out: &mut String) -> Result<(), String> {
    let of = |e: std::io::Error| format!("{}: {e}", dir.display());
    for e in std::fs::read_dir(dir).map_err(of)? {
        let e = e.map_err(of)?;
        if e.path().is_dir() {
            sources(&e.path(), out)?;
        } else if e.path().extension().is_some_and(|x| x == "rs") {
            out.push_str(&std::fs::read_to_string(e.path()).map_err(of)?);
        }
    }
    Ok(())
}
