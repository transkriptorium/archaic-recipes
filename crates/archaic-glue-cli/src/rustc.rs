//! The compiler as cargo sees it. cargo calls this program for each crate (`RUSTC`, which it has no way around), and it becomes rustc. For the sources that
//! were gathered beforehand nothing changes. For anything else, so for the function's own crate however it is compiled, a second, narrower set of walls goes
//! up first: whatever a source asks for, and in whose name, the compiler, the assembler in it and the linker find only what is listed here.
use crate::walls::{LIBRARIES, narrow};
use serde::{Deserialize, Serialize};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

/// The variable that says this program is called as rustc, and holds `Places`.
pub const CALLED: &str = "GLUE_RUSTC";

#[derive(Debug, Serialize, Deserialize)]
pub struct Places {
    pub sysroot: PathBuf,
    /// What was gathered: the only sources compiled without the narrower walls.
    pub vendor: PathBuf,
    /// The function's crate.
    pub krate: PathBuf,
    /// Our crate with its `main`, for which the linker runs.
    pub svc: PathBuf,
    /// cargo's target folder: the compiled dependencies, and where the result goes.
    pub target: PathBuf,
    pub tmp: PathBuf,
}

/// Whether every source on this command line is one that was gathered.
fn gathered(args: &[String], here: &Path, vendor: &Path) -> bool {
    let sources = args
        .iter()
        .filter(|a| !a.starts_with('-') && a.ends_with(".rs"));
    let mut inside = sources.map(|s| {
        let real = here.join(s).canonicalize();
        real.is_ok_and(|p| p.starts_with(vendor))
    });
    // a question to rustc has no source: the narrow way is good for it
    inside
        .next()
        .is_some_and(|first| first && inside.all(|i| i))
}

/// Becomes rustc. Comes back only with an error.
pub fn inside(args: &[String], places: &str) -> String {
    let p: Places = match serde_json::from_str(places) {
        Ok(p) => p,
        Err(e) => return format!("{CALLED}: {e}"),
    };
    let here = std::env::current_dir().unwrap_or_default();
    if !gathered(args, &here, &p.vendor) {
        let mut read: Vec<PathBuf> = LIBRARIES.iter().map(Into::into).collect();
        read.push(p.sysroot.clone());
        let ours = args
            .iter()
            .any(|a| here.join(a).starts_with(&p.svc) && a.ends_with(".rs"));
        if ours {
            // the C compiler, which calls the linker
            read.extend(["/usr/bin", "/usr/libexec"].map(PathBuf::from));
            read.push(p.svc);
        } else {
            read.push(p.krate);
        }
        let write = [p.target, p.tmp, "/dev/null".into()];
        if let Err(e) = narrow(&read, &write) {
            return e;
        }
    }
    let rustc = p.sysroot.join("bin/rustc");
    let e = std::process::Command::new(&rustc)
        .args(args)
        .env_remove(CALLED)
        .exec();
    format!("{}: {e}", rustc.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_gathered_is_compiled_without_the_narrow_walls() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        for f in ["v/a/src/lib.rs", "ws/f/src/lib.rs"] {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), "").unwrap();
        }
        std::os::unix::fs::symlink(root.join("ws/f/src/lib.rs"), root.join("v/a/link.rs")).unwrap();
        let is = |here: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            gathered(&args, &root.join(here), &root.join("v"))
        };
        assert!(is("v/a", &["--crate-name", "a", "src/lib.rs", "--test"]));
        for (here, args) in [
            ("ws", &["--crate-name", "f", "f/src/lib.rs"][..]),
            ("ws", &["--crate-name", "f", "--test", "f/src/lib.rs"]),
            ("v/a", &["src/lib.rs", "../../ws/f/src/lib.rs"]),
            ("v/a", &["link.rs"]),
            ("v/a", &["not-there.rs"]),
            ("v/a", &["-vV"]),
            ("v/a", &["-", "--print=cfg"]),
        ] {
            assert!(!is(here, args), "{here} {args:?}");
        }
    }
}
