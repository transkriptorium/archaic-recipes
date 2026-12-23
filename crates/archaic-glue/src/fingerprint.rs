use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

/// The Rust files under `dir`, as `/`-separated paths from the crate's folder.
fn sources(dir: &Path, at: &str, out: &mut Vec<String>) -> io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().into_string();
        let name = name.map_err(|n| io::Error::other(format!("{n:?} is not UTF-8")))?;
        let path = format!("{at}/{name}");
        if e.path().is_dir() {
            sources(&e.path(), &path, out)?;
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// What a function's crate in `dir` is, as `sha256:<hex>`: over its `Cargo.toml`, `params.schema.json` and `src/**/*.rs`. Two crates with the same name,
/// version and fingerprint are the same function.
pub fn fingerprint(dir: &Path) -> io::Result<String> {
    let mut files = vec!["Cargo.toml".to_string(), "params.schema.json".into()];
    sources(&dir.join("src"), "src", &mut files)?;
    files.sort();
    let mut h = Sha256::new();
    for f in files {
        let bytes = std::fs::read(dir.join(&f))
            .map_err(|e| io::Error::new(e.kind(), format!("{f}: {e}")))?;
        h.update(f.as_bytes());
        h.update([0]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("sha256:{hex}"))
}
