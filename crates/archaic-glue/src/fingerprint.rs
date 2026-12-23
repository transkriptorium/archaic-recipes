use sha2::{Digest, Sha256};
use std::io;
use std::path::{Component, Path, PathBuf};

fn no(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// The Rust files under `dir`, as `/`-separated paths from the crate's folder.
fn sources(dir: &Path, at: &str, out: &mut Vec<String>) -> io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().into_string();
        let name = name.map_err(|n| no(format!("{n:?} is not UTF-8")))?;
        let path = format!("{at}/{name}");
        let kind = e.file_type()?;
        if kind.is_symlink() {
            return Err(no(format!("{path} is a link: put the file itself there")));
        } else if kind.is_dir() {
            sources(&e.path(), &path, out)?;
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn counted(dir: &Path) -> io::Result<Vec<String>> {
    let mut files = vec!["Cargo.toml".to_string(), "params.schema.json".into()];
    for f in files.iter().map(String::as_str).chain(["src"]) {
        let kind = std::fs::symlink_metadata(dir.join(f));
        let kind = kind.map_err(|e| io::Error::new(e.kind(), format!("{f}: {e}")))?;
        if kind.is_symlink() {
            return Err(no(format!("{f} is a link: put the file itself there")));
        }
    }
    if dir.join("build.rs").exists() {
        return Err(no("build.rs: a glue function has no build script".into()));
    }
    sources(&dir.join("src"), "src", &mut files)?;
    files.sort();
    Ok(files)
}

/// What a function's crate in `dir` is, as `sha256:<hex>`: over its `Cargo.toml`, `params.schema.json` and `src/**/*.rs`. Line ends count as one, however
/// they are written. Two crates with the same name, version and fingerprint are the same function, if nothing else goes into them: `brought_in` says so once
/// they are compiled.
pub fn fingerprint(dir: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    for f in counted(dir)? {
        let text = std::fs::read_to_string(dir.join(&f));
        let text = text.map_err(|e| io::Error::new(e.kind(), format!("{f}: {e}")))?;
        let text = text.replace("\r\n", "\n");
        h.update(f.as_bytes());
        h.update([0]);
        h.update((text.len() as u64).to_le_bytes());
        h.update(text);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("sha256:{hex}"))
}

/// A path without `.` and `..`, by its text alone.
fn plain(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => drop(out.pop()),
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// What went into the compiled crate of `dir` that its fingerprint does not cover, by the compiler's own account: `dep_info` is the text of the `.d` file
/// rustc wrote for it, with paths from `base`. Files it read, however they were asked for, and `$NAME` for what it read of the environment.
pub fn brought_in(dep_info: &str, base: &Path, dir: &Path) -> io::Result<Vec<String>> {
    let known: Vec<PathBuf> = counted(dir)?.iter().map(|f| plain(&dir.join(f))).collect();
    let mut out = vec![];
    for line in dep_info.lines() {
        if let Some(e) = line.strip_prefix("# env-dep:") {
            out.push(format!("${}", e.split('=').next().unwrap_or(e)));
        } else if let Some(f) = line.strip_suffix(':').filter(|l| !l.starts_with('#')) {
            // each file it read has a line of its own, with nothing after the colon
            let f = f.replace("\\ ", " ");
            if !known.contains(&plain(&base.join(&f))) {
                out.push(f);
            }
        }
    }
    Ok(out)
}
