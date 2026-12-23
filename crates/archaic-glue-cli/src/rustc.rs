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
    /// cargo's target folder: a folder for each crate, with what was compiled of it.
    pub target: PathBuf,
    /// For the linker.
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

/// The folder this crate is compiled into: its own, so that nothing of another crate can be changed from here. A macro runs inside the compiler, and the last
/// step reads every other crate. `None` when it is not told, as for a question to rustc.
fn own_folder(args: &[String], target: &Path) -> Result<Option<PathBuf>, String> {
    let Some(at) = args.iter().position(|a| a == "--out-dir") else {
        return Ok(None);
    };
    let dir = PathBuf::from(args.get(at + 1).ok_or("--out-dir: which?")?);
    let of = |e: std::io::Error| format!("{}: {e}", dir.display());
    let real = dir.canonicalize().map_err(of)?;
    let empty = real.read_dir().map_err(of)?.next().is_none();
    match empty && real != target && real.starts_with(target) {
        true => Ok(Some(real)),
        false => Err(format!(
            "{}: it is not a new folder for this crate",
            dir.display()
        )),
    }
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
        read.extend([p.sysroot.clone(), p.target.clone()]);
        let mut write = vec!["/dev/null".into()];
        match own_folder(args, &p.target) {
            Ok(own) => write.extend(own),
            Err(e) => return e,
        }
        let ours = args
            .iter()
            .any(|a| here.join(a).starts_with(&p.svc) && a.ends_with(".rs"));
        if ours {
            // the C compiler, which calls the linker
            read.extend(["/usr/bin", "/usr/libexec"].map(PathBuf::from));
            read.push(p.svc);
            write.push(p.tmp);
        } else {
            read.push(p.krate);
        }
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
    fn a_crate_writes_only_in_a_new_folder_of_its_own() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().canonicalize().unwrap().join("target");
        std::fs::create_dir_all(target.join("a/out")).unwrap();
        std::fs::create_dir_all(target.join("b/out")).unwrap();
        std::fs::write(target.join("b/out/libb.rlib"), "").unwrap();
        std::fs::create_dir(target.join("../elsewhere")).unwrap();
        let own = |d: &str| {
            let dir = target.join(d).display().to_string();
            own_folder(&["--out-dir".into(), dir], &target)
        };
        assert_eq!(own("a/out"), Ok(Some(target.join("a/out"))));
        // where cargo puts all crates together, as it did, nothing is compiled
        for bad in [
            "b/out",
            ".",
            "../elsewhere",
            "a/out/../../../elsewhere",
            "none",
        ] {
            assert!(own(bad).is_err(), "{bad}");
        }
        assert_eq!(own_folder(&["-vV".into()], &target), Ok(None));
    }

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
