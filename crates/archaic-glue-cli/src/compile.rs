//! From the files of a function to the program that serves it. Nothing here trusts them: cargo runs behind walls, without network, on sources that were
//! fetched before, and so does the program it makes.
use crate::audit::Finding;
use crate::check::check;
use crate::problem::{Problem, Reader, head_of};
use crate::program::{NoAnswer, Program, Signature};
use crate::rustc::{CALLED, Places};
use crate::walled::{Job, Stop, run};
use crate::walls::{LIBRARIES, Walls};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use toml::{Table, Value};

const BUILD_TIME: Duration = Duration::from_secs(300);
/// Address space of each process: what the compiler may use is this times `JOBS`, if nothing around it says less.
const BUILD_MEMORY: u64 = 4 << 30;
const JOBS: u64 = 4;
/// Processes and threads beside those the user has when a build starts. Only a backstop: the kernel counts all of the user's, the compiler runs none of
/// the function's code, and it fails or hangs when it gets no thread. The exact limit is the container's.
const PROCESSES: u64 = 4096;
const BUILD_FILE: u64 = 256 << 20;
/// The compiler says everything twice, for people and for programs.
const BUILD_OUTPUT: usize = 4 << 20;
/// The largest program that is kept.
const BINARY_MAX: u64 = 64 << 20;
const CALL_TIME: Duration = Duration::from_secs(10);

/// A line without the folders it was made in: those of the job, and where the sources lie. `/v/own/0/crates/archaic-ports` is `archaic-ports`.
fn shown(line: &str, job: &[&str], vendor: &str) -> String {
    let line = job.iter().fold(line.to_string(), |l, j| l.replace(j, ""));
    let mut parts = line.split(vendor);
    let mut out = parts.next().unwrap_or_default().to_string();
    for p in parts {
        let own = p.strip_prefix("own/").and_then(|p| p.split_once('/'));
        let p = own.map_or(p, |(_, p)| p.strip_prefix("crates/").unwrap_or(p));
        out.push_str(p.strip_prefix("sources/").unwrap_or(p));
    }
    out
}

/// Why nothing came of a build, for whoever says it in another language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// A rule of `check` is broken.
    Check,
    Compile,
    Timeout,
    /// It compiles and is not allowed: too large, or with something in it that is in none of its files.
    Refused,
    Cancelled,
    /// Not because of the function.
    Builder,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub reason: Reason,
    pub message: String,
}

impl Failure {
    pub fn new(reason: Reason, message: impl Into<String>) -> Self {
        let message = message.into();
        match message.contains(FULL) {
            true => Self {
                reason: Reason::Builder,
                message: NO_ROOM.into(),
            },
            false => Self { reason, message },
        }
    }
}

/// What has no reason of its own is the builder's.
impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::new(Reason::Builder, message)
    }
}

impl From<Failure> for String {
    fn from(f: Failure) -> Self {
        f.message
    }
}

/// What a build says while it goes on.
pub enum Said {
    Line(String),
    Problem(Box<Problem>),
}

/// The system's words for a full disk.
pub const FULL: &str = "No space left on device";
pub const NO_ROOM: &str = "the builder has no room left in its folder: this is not about the code";

pub fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Built {
    pub signature: Signature,
    pub fingerprint: String,
    /// What it was made with, which the fingerprint does not cover: the sha256 of the list of all dependencies with their versions, and the compiler.
    pub lock: String,
    pub compiler: String,
    /// Of the program.
    pub sha256: String,
    pub program: PathBuf,
}

/// The dependencies a function can take: the `[workspace.dependencies]` of a `Cargo.toml`.
pub struct Workspace {
    table: Table,
}

fn manifest(path: &Path) -> Result<Table, String> {
    let of = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| of(&e))?;
    text.parse().map_err(|e: toml::de::Error| of(&e))
}

impl Workspace {
    pub fn read(root: &Path) -> Result<Self, String> {
        let all = manifest(&root.join("Cargo.toml"))?;
        let deps = all.get("workspace").and_then(|w| w.get("dependencies"));
        let table = deps.and_then(Value::as_table).cloned();
        let none = || format!("{}: no [workspace.dependencies]", root.display());
        let mut table = table.ok_or_else(none)?;
        for (name, v) in &mut table {
            if let Some(Value::String(p)) = v.get_mut("path") {
                let dir = root.join(&*p).canonicalize();
                *p = dir
                    .map_err(|e| format!("`{name}`: {e}"))?
                    .display()
                    .to_string();
            }
        }
        Ok(Self { table })
    }

    pub fn offered(&self) -> BTreeSet<String> {
        self.table.keys().cloned().collect()
    }

    /// A workspace with the service `svc` around the crate `member`, which takes `used` of what is offered.
    fn write(
        &self,
        at: &Path,
        member: &str,
        used: &BTreeSet<String>,
        main: &str,
    ) -> std::io::Result<()> {
        let all: Vec<Value> = vec!["svc".into(), member.into()];
        let table = self
            .table
            .iter()
            .filter(|(k, _)| used.contains(*k) || *k == "archaic-glue");
        let table: Table = table.map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut w = Table::new();
        w.insert("resolver".into(), "3".into());
        w.insert("members".into(), all.into());
        w.insert("dependencies".into(), table.into());
        let mut release = Table::new();
        release.insert("strip".into(), true.into());
        let mut top = Table::new();
        top.insert("workspace".into(), w.into());
        let profile: Table = [("release".to_string(), release.into())]
            .into_iter()
            .collect();
        top.insert("profile".into(), profile.into());
        std::fs::create_dir_all(at.join("svc/src"))?;
        std::fs::write(at.join("Cargo.toml"), top.to_string())?;
        let svc = format!(
            "[package]\nname = \"svc\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\narchaic-glue.workspace = true\n{member} = {{ path = \"../{member}\" }}\n"
        );
        std::fs::write(at.join("svc/Cargo.toml"), svc)?;
        std::fs::write(at.join("svc/src/main.rs"), main)
    }
}

/// The `main` of the service of a function.
pub fn main_rs(name: &str) -> String {
    let word = |w: &str| {
        let (first, rest) = w.split_at(w.len().min(1));
        first.to_ascii_uppercase() + rest
    };
    let pascal: String = name.split('_').map(word).collect();
    format!("fn main() {{\n    archaic_glue::program::<glue_{name}::{pascal}Function>();\n}}\n")
}

fn rustc(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("rustc").args(args).output();
    let out = out.map_err(|e| format!("rustc: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}

fn sysroot() -> Result<PathBuf, String> {
    let path = PathBuf::from(rustc(&["--print", "sysroot"])?);
    match path.join("bin/cargo").is_file() {
        true => Ok(path),
        false => Err(format!("no cargo in {}", path.display())),
    }
}

/// The nearest folder from `dir` up that is a workspace, or `dir`.
fn root_of(dir: &Path) -> &Path {
    let is = |d: &&Path| manifest(&d.join("Cargo.toml")).is_ok_and(|t| t.contains_key("workspace"));
    dir.ancestors().find(is).unwrap_or(dir)
}

fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let kind = e.file_type()?;
        let hidden = e.file_name().to_string_lossy().starts_with('.');
        if hidden || e.file_name() == "target" {
            continue;
        } else if kind.is_dir() {
            copy_all(&e.path(), &to.join(e.file_name()))?;
        } else if kind.is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// Copies the crates at `dirs`, which come from no registry, into `out/own/`, each workspace as one with these crates only: a build must not see what else is
/// beside them. Gives the new place of each.
fn copy_own(dirs: &BTreeSet<PathBuf>, out: &Path) -> Result<BTreeMap<PathBuf, PathBuf>, String> {
    let of = |e: std::io::Error| format!("vendor: {e}");
    let mut roots: BTreeMap<&Path, Vec<&Path>> = BTreeMap::new();
    for d in dirs {
        roots.entry(root_of(d)).or_default().push(d);
    }
    let mut places = BTreeMap::new();
    for (n, (root, dirs)) in roots.into_iter().enumerate() {
        let to = out.join("own").join(n.to_string());
        let mut members: Vec<Value> = vec![];
        for d in dirs {
            let at = d.strip_prefix(root).expect("the root is above it");
            copy_all(d, &to.join(at)).map_err(of)?;
            places.insert(d.to_path_buf(), to.join(at));
            if !at.as_os_str().is_empty() {
                members.push(at.display().to_string().into());
            }
        }
        let mut m = manifest(&root.join("Cargo.toml"))?;
        if let Some(w) = m.get_mut("workspace").and_then(Value::as_table_mut) {
            w.insert("members".into(), members.into());
            w.remove("default-members");
            w.remove("exclude");
        }
        std::fs::create_dir_all(&to).map_err(of)?;
        std::fs::write(to.join("Cargo.toml"), m.to_string()).map_err(of)?;
    }
    Ok(places)
}

/// `gather`, and an error when a crate among them has a macro that could write unsafe code for a function (`audit`).
pub fn vendor(workspace: &Path, only: Option<&BTreeSet<String>>, out: &Path) -> Result<(), String> {
    let found = gather(workspace, only, out)?;
    let found: Vec<String> = found
        .iter()
        .filter(|f| !crate::audit::allowed(f))
        .map(|f| format!("{}: {} has {}", f.krate, f.at, f.what))
        .collect();
    match found.is_empty() {
        true => Ok(()),
        false => Err(format!(
            "these macros could write unsafe code in the name of a function, which the compiler does not tell; read them, or do not offer the crate:\n{}",
            found.join("\n")
        )),
    }
}

/// Gathers in `out` all that a build needs of what the workspace offers, or of `only` those: the sources, so that no network is needed, and which there are.
/// Runs no code of any of them. Gives the macros that a person must read.
#[doc(hidden)]
pub fn gather(
    workspace: &Path,
    only: Option<&BTreeSet<String>>,
    out: &Path,
) -> Result<Vec<Finding>, String> {
    let mut w = Workspace::read(workspace)?;
    if let Some(only) = only {
        w.table
            .retain(|k, _| only.contains(k) || k == "archaic-glue");
    }
    let of = |e: std::io::Error| format!("vendor: {e}");
    std::fs::create_dir_all(out).map_err(of)?;
    let out = out.canonicalize().map_err(of)?;
    let tmp = tempfile::tempdir().map_err(of)?;
    let probe = tmp.path().join("offered");
    std::fs::create_dir_all(probe.join("src")).map_err(of)?;
    std::fs::write(probe.join("src/lib.rs"), "").map_err(of)?;
    let used = w.offered();
    let deps: String = used
        .iter()
        .map(|d| format!("{d}.workspace = true\n"))
        .collect();
    let text = format!(
        "[package]\nname = \"offered\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
    );
    std::fs::write(probe.join("Cargo.toml"), text).map_err(of)?;
    // the versions the workspace itself runs with, as far as it has them
    let lock = workspace.join("Cargo.lock");
    if lock.is_file() {
        std::fs::copy(lock, tmp.path().join("Cargo.lock")).map_err(of)?;
    }
    let sysroot = sysroot()?;
    let cargo = |args: &[&str]| {
        let c = std::process::Command::new(sysroot.join("bin/cargo"))
            .args(args)
            .current_dir(tmp.path())
            .output()
            .map_err(of)?;
        match c.status.success() {
            true => Ok(c.stdout),
            false => Err(String::from_utf8_lossy(&c.stderr).into_owned()),
        }
    };
    w.write(tmp.path(), "offered", &used, "fn main() {}")
        .map_err(of)?;
    let all = cargo(&["metadata", "--format-version", "1"])?;
    let all: Json = serde_json::from_slice(&all).map_err(|e| format!("vendor: {e}"))?;
    let here = tmp.path().canonicalize().map_err(of)?;
    let own = all["packages"].as_array().into_iter().flatten();
    let own = own.filter(|p| p["source"].is_null());
    let own = own.filter_map(|p| Path::new(p["manifest_path"].as_str()?).parent());
    let own = own.map(Path::to_path_buf).filter(|d| !d.starts_with(&here));
    let places = copy_own(&own.collect(), &out)?;
    for (name, v) in &mut w.table {
        if let Some(Value::String(p)) = v.get_mut("path") {
            let new = places.get(Path::new(p));
            let new = new.ok_or_else(|| format!("vendor: `{name}` was not copied"))?;
            *p = new.display().to_string();
        }
    }
    let mut top = Table::new();
    let deps: Table = [("dependencies".to_string(), w.table.clone().into())]
        .into_iter()
        .collect();
    top.insert("workspace".into(), deps.into());
    std::fs::write(out.join("Cargo.toml"), top.to_string()).map_err(of)?;
    w.write(tmp.path(), "offered", &used, "fn main() {}")
        .map_err(of)?;
    let sources = out.join("sources").display().to_string();
    let config = cargo(&["vendor", "--versioned-dirs", &sources])?;
    std::fs::write(out.join("config.toml"), config).map_err(of)?;
    std::fs::copy(tmp.path().join("Cargo.lock"), out.join("Cargo.lock")).map_err(of)?;
    // again, now that the sources are where a build finds them
    let all = cargo(&["metadata", "--format-version", "1"])?;
    let all: Json = serde_json::from_slice(&all).map_err(|e| format!("vendor: {e}"))?;
    for p in crate::audit::procedural(&all)? {
        eprintln!(
            "offered, for you to know: the macro crate {p}, whenever a function that has it is compiled"
        );
    }
    crate::audit::reachable(&all, "offered")
}

/// Everything a build needs that is not the function's.
pub struct Compiler {
    glue: PathBuf,
    sysroot: PathBuf,
    /// `rustc 1.100.0 (0ef1bc386 2026-11-09)`
    rustc: String,
    workspace: Workspace,
    vendor: PathBuf,
}

impl Compiler {
    /// `glue`: this program. `vendor`: what `vendor` made, all that a build sees beside the function. Fails where the walls can't be put up.
    pub async fn new(glue: &Path, vendor: &Path) -> Result<Self, String> {
        let vendor = vendor.canonicalize().map_err(|e| format!("vendor: {e}"))?;
        let c = Self {
            glue: glue.into(),
            sysroot: sysroot()?,
            rustc: rustc(&["--version"])?,
            workspace: Workspace::read(&vendor)?,
            vendor,
        };
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let mut why = vec![];
        let mut job = c.cargo(tmp.path(), BUILD_TIME);
        job.args = vec!["--version".into()];
        job.dir = tmp.path();
        match run(job, |l| why.push(l)).await {
            Ok((s, _)) if s.success() => Ok(c),
            Ok(_) => Err(why.join("\n")),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Which programs these are the makers of: the compiler, the sources it was given and this program. The fingerprint of a function covers none of them.
    pub fn makers(&self) -> Result<String, String> {
        let lock =
            std::fs::read(self.vendor.join("Cargo.lock")).map_err(|e| format!("vendor: {e}"))?;
        let own = env!("CARGO_PKG_VERSION");
        let all = format!("{}\n{own}\n{}", self.rustc, hex(Sha256::digest(lock)));
        Ok(hex(Sha256::digest(all)))
    }

    pub fn offered(&self) -> BTreeSet<String> {
        self.workspace.offered()
    }

    /// cargo behind the walls of a build, that may write in `job` only.
    #[doc(hidden)]
    pub fn cargo<'a>(&'a self, job: &'a Path, time: Duration) -> Job<'a> {
        let system = ["/usr", "/bin", "/dev/urandom"].iter().chain(&LIBRARIES);
        let mut read: Vec<PathBuf> = system.map(Into::into).collect();
        // this program too: it stands between cargo and rustc
        read.extend([self.sysroot.clone(), self.vendor.clone(), self.glue.clone()]);
        let in_job = |d: &str| job.join(d).display().to_string();
        let bin = self.sysroot.join("bin");
        Job {
            glue: &self.glue,
            walls: Walls {
                read,
                write: vec![job.into(), "/dev/null".into()],
                processes: Some(PROCESSES),
                memory: BUILD_MEMORY,
                file: BUILD_FILE,
            },
            program: bin.join("cargo"),
            args: vec![],
            env: vec![
                ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
                ("HOME", in_job("home")),
                ("TMPDIR", in_job("tmp")),
                ("CARGO_HOME", in_job("cargo")),
                ("CARGO_TARGET_DIR", in_job("target")),
                ("CARGO_BUILD_JOBS", JOBS.to_string()),
                ("CARGO_INCREMENTAL", "0".into()),
                ("CARGO_TERM_COLOR", "never".into()),
            ],
            dir: job,
            stdin: vec![],
            time,
            output: BUILD_OUTPUT,
        }
    }

    /// Checks the crate in `dir` and makes its program in `job`, an empty folder. `say` gets the compiler's words line by line.
    /// `offered`: as in `check`.
    pub async fn build(
        &self,
        dir: &Path,
        job: &Path,
        offered: Option<&BTreeSet<String>>,
        mut say: impl FnMut(Said),
    ) -> Result<Built, Failure> {
        let c = check(dir, offered).map_err(|w| Failure::new(Reason::Check, w))?;
        let c = &c;
        let of = |e: std::io::Error| Failure::from(format!("build: {e}"));
        let job = &job.canonicalize().map_err(of)?;
        let fingerprint = archaic_glue::fingerprint(dir).map_err(of)?;
        for d in ["home", "tmp", "cargo"] {
            std::fs::create_dir(job.join(d)).map_err(of)?;
        }
        let ws = job.join("ws");
        self.workspace
            .write(&ws, &c.krate, &c.dependencies, &main_rs(&c.name))
            .map_err(of)?;
        // only what the fingerprint covers: a function that needs another file does not compile
        copy(dir, &ws.join(&c.krate), Path::new("")).map_err(of)?;
        for (from, to) in [
            ("Cargo.lock", ws.join("Cargo.lock")),
            ("config.toml", job.join("cargo/config.toml")),
        ] {
            std::fs::copy(self.vendor.join(from), to).map_err(of)?;
        }
        let mut run_cargo = self.cargo(job, BUILD_TIME);
        let map = job.join("tmp/linked");
        let list = format!("link-arg=-Wl,-Map={}", map.display());
        let args = [
            "rustc",
            "--release",
            "--message-format=json",
            "--offline",
            "-p",
            "svc",
            "--",
            "-C",
            &list,
        ];
        run_cargo.args = args.map(String::from).into();
        run_cargo.dir = &ws;
        let places = Places {
            sysroot: self.sysroot.clone(),
            vendor: self.vendor.clone(),
            krate: ws.join(&c.krate),
            svc: ws.join("svc"),
            target: job.join("target"),
            tmp: job.join("tmp"),
        };
        std::fs::create_dir(&places.target).map_err(of)?;
        let places = serde_json::to_string(&places).map_err(|e| e.to_string())?;
        run_cargo.env.push((CALLED, places));
        run_cargo
            .env
            .push(("RUSTC", self.glue.display().to_string()));
        let here = format!("{}/", ws.display());
        let around = format!("{}/", job.display());
        let vendor = format!("{}/", self.vendor.display());
        let mut full = false;
        let mut line = |l: &str| {
            full |= l.contains(FULL);
            say(Said::Line(shown(l, &[&here, &around], &vendor)));
        };
        let ended = run(run_cargo, |l| line(&l)).await;
        let (status, out) = ended.map_err(|e| match e {
            Stop::Timeout => Failure::new(Reason::Timeout, "it took too long to compile"),
            Stop::TooMuchOutput => {
                Failure::new(Reason::Compile, "the compiler says too much about it")
            }
            e => e.to_string().into(),
        })?;
        // cargo says one thing a line
        let messages = out
            .split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<Json>(l).ok());
        let messages: Vec<Json> = messages
            .filter(|m| m["reason"] == "compiler-message")
            .collect();
        for m in &messages {
            let text = m["message"]["rendered"].as_str().unwrap_or_default();
            text.lines()
                .for_each(|l| line(&crate::walled::clean(l.as_bytes())));
        }
        let lib = std::fs::read_to_string(dir.join("src/lib.rs")).map_err(of)?;
        let reader = Reader {
            krate: &c.krate,
            head: head_of(&lib),
        };
        let problems = messages
            .iter()
            .filter_map(|m| reader.problem(&m["message"]));
        let mut problems: Vec<Problem> = problems.collect();
        problems.sort_by_key(|p| p.severity != "error");
        problems
            .into_iter()
            .for_each(|p| say(Said::Problem(Box::new(p))));
        if !status.success() {
            return Err(match full {
                true => NO_ROOM.to_string().into(),
                false => Failure::new(Reason::Compile, "it does not compile"),
            });
        }
        let program = job.join("svc");
        let made = job.join("target/release/svc");
        let size = std::fs::symlink_metadata(&made).map_err(of)?;
        if !size.is_file() || size.len() > BINARY_MAX {
            let e = format!("the program is larger than {} MiB", BINARY_MAX >> 20);
            return Err(Failure::new(Reason::Refused, e));
        }
        // what the fingerprint does not cover must not be in it, however the source asked for it
        let ident = c.krate.replace('-', "_");
        let target = job.join("target");
        let mut accounts = vec![];
        dep_info(&target, &ident, &mut accounts).map_err(of)?;
        let [account] = &accounts[..] else {
            let n = accounts.len();
            return Err(format!("build: {n} accounts of what the compiler read, not one").into());
        };
        let mut more = archaic_glue::brought_in(account, &ws, &ws.join(&c.krate)).map_err(of)?;
        let list = std::fs::read(&map).map_err(of)?;
        let list = String::from_utf8_lossy(&list);
        more.extend(linked_in(&list, &target, &self.sysroot, &ident)?);
        if !more.is_empty() {
            let more = more.join(", ").replace(&job.display().to_string(), "");
            let more = crate::walled::clean(more.as_bytes());
            let e = format!("it brings in what is in none of its files: {more}");
            return Err(Failure::new(Reason::Refused, e));
        }
        // nor what the linker only names, for the system to load
        crate::loaded::nothing_else(&std::fs::read(&made).map_err(of)?)?;
        std::fs::copy(made, &program).map_err(of)?;
        let sha256 = hex(Sha256::digest(std::fs::read(&program).map_err(of)?));
        let signature = self.program(&program, 512).signature().await?;
        if signature.name != c.name || signature.version != c.version {
            let e = "its signature is not that of this function";
            return Err(Failure::new(Reason::Refused, e));
        }
        let lock = std::fs::read(self.vendor.join("Cargo.lock")).map_err(of)?;
        Ok(Built {
            signature,
            fingerprint,
            lock: hex(Sha256::digest(lock)),
            compiler: self.rustc.clone(),
            sha256,
            program,
        })
    }

    fn program<'a>(&'a self, path: &'a Path, memory_mib: u64) -> Program<'a> {
        Program {
            glue: &self.glue,
            path,
            time: CALL_TIME,
            memory_mib,
        }
    }

    /// One call of a program that was built: its output, or its error with `false`.
    pub async fn call(
        &self,
        built: &Built,
        inputs: &Json,
        params: &Json,
        images: &[(String, Vec<u8>)],
    ) -> Result<(bool, Json), NoAnswer> {
        let (inputs, params) = (inputs.to_string(), params.to_string());
        let stdin = archaic_glue::pack(inputs.as_bytes(), params.as_bytes(), images);
        let program = self.program(&built.program, built.signature.memory_mib());
        program.ask("call", stdin).await
    }
}

/// The texts of the `.d` files rustc wrote for a crate, wherever cargo keeps them. The target folder is new, so there is one.
fn dep_info(dir: &Path, ident: &str, out: &mut Vec<String>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type()?.is_dir() {
            dep_info(&e.path(), ident, out)?;
        } else if name.starts_with(&format!("{ident}-")) && name.ends_with(".d") {
            out.push(std::fs::read_to_string(e.path())?);
        }
    }
    Ok(())
}

/// The parts of the C library every program starts with.
const STARTS: [&str; 7] = [
    "Scrt1.o",
    "crt1.o",
    "crti.o",
    "crtbeginS.o",
    "crtendS.o",
    "crtn.o",
    "libc_nonshared.a",
];

/// The head of the list of LLVM's linker, which is the one Rust uses here. After four numbers in columns of their own comes a name: at once for a part of the
/// program, 8 further for what went into it, 16 further for a symbol.
const MAP_HEAD: &str = "             VMA              LMA     Size Align Out     In      Symbol";
const MAP_COLUMNS: [usize; 4] = [16, 17, 9, 6];

/// What the linker put into the program that is neither the function, nor a crate it is offered, nor Rust's own: a library someone names with `#[link]`, which
/// the compiler's account leaves out. `map` is the linker's list, `<path>(<member>):(<section>)` for each thing that went in. The names in it are anybody's,
/// so a line that is not as it should be is an error and never passed over.
fn linked_in(map: &str, target: &Path, sysroot: &Path, ident: &str) -> Result<Vec<String>, String> {
    let odd = |line: &str| {
        let line: String = line.chars().take(200).collect();
        format!(
            "build: the linker's list can't be read: {}",
            crate::walled::clean(line.as_bytes())
        )
    };
    let mut lines = map.lines();
    match lines.next() {
        Some(head) if head == MAP_HEAD => {}
        head => return Err(odd(head.unwrap_or("it is empty"))),
    }
    let mut out = BTreeSet::new();
    let mut own = false;
    let rlib = format!("lib{ident}-");
    for line in lines {
        let mut rest = line;
        for n in MAP_COLUMNS {
            let (number, more) = rest.split_at_checked(n).ok_or_else(|| odd(line))?;
            let number = number.trim_start();
            if number.is_empty() || !number.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(odd(line));
            }
            rest = more;
        }
        let name = rest.strip_prefix(' ').ok_or_else(|| odd(line))?;
        let deep = name.len() - name.trim_start_matches(' ').len();
        match deep {
            0 | 16.. => continue,
            8 => {}
            _ => return Err(odd(line)),
        }
        let (part, _) = name[8..].split_once(":(").ok_or_else(|| odd(line))?;
        let (file, member) = match part.strip_suffix(')').and_then(|p| p.split_once('(')) {
            Some(both) => both,
            None => (part, ""),
        };
        let path = Path::new(file);
        // `..` is only what the C compiler writes for its own folders
        let up = path
            .components()
            .any(|c| c == std::path::Component::ParentDir);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let fine = if path.starts_with(target) && !up {
            own = true;
            // a library that was packed into the function's own crate
            !name.starts_with(&rlib) || member.ends_with(".rcgu.o")
        } else {
            let made = path.starts_with(target.with_file_name("tmp")) || file == "<internal>";
            !up && (made || path.starts_with(sysroot)) || STARTS.contains(&&*name)
        };
        if !fine {
            out.insert(part.to_string());
        }
    }
    match own {
        true => Ok(out.into_iter().collect()),
        false => Err("build: the linker gave no account of what it took".into()),
    }
}

/// `Cargo.toml`, `params.schema.json` and `src/**/*.rs`, links not followed.
fn copy(from: &Path, to: &Path, at: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to.join(at))?;
    for e in std::fs::read_dir(from.join(at))? {
        let e = e?;
        let path = at.join(e.file_name());
        let kind = e.file_type()?;
        let wanted = path.extension().is_some_and(|x| x == "rs") && path.starts_with("src")
            || path == Path::new("Cargo.toml")
            || path == Path::new("params.schema.json");
        if kind.is_dir() && path.starts_with("src") {
            copy(from, to, &path)?;
        } else if kind.is_file() && wanted {
            std::fs::copy(from.join(&path), to.join(&path))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(lines: &[&str]) -> String {
        let column = "             2fc              2fc       20     4 ";
        let line = |l: &&str| format!("{column}{l}\n");
        format!("{MAP_HEAD}\n{}", lines.iter().map(line).collect::<String>())
    }

    #[test]
    fn a_line_shows_no_folder_of_ours() {
        let of = |l: &str| shown(l, &["/w/job-1/job/ws/", "/w/job-1/job/"], "/v/");
        assert_eq!(
            of("   Compiling a v1 (/v/own/0/crates/a)"),
            "   Compiling a v1 (a)"
        );
        assert_eq!(
            of("   Compiling h v1 (/v/own/12/h)"),
            "   Compiling h v1 (h)"
        );
        assert_eq!(
            of(" --> /v/sources/syn-3.0.10/src/x.rs:1:2"),
            " --> syn-3.0.10/src/x.rs:1:2"
        );
        assert_eq!(
            of(" --> /w/job-1/job/ws/glue-x/src/lib.rs:1:2"),
            " --> glue-x/src/lib.rs:1:2"
        );
        assert_eq!(
            of("\"/w/job-1/job/target/a\" \"/v/own/0/crates/b\""),
            "\"target/a\" \"b\""
        );
        assert_eq!(of("nothing"), "nothing");
    }

    fn read(map: &str) -> Result<Vec<String>, String> {
        linked_in(map, Path::new("/job/target"), Path::new("/rust"), "glue_x")
    }

    #[test]
    fn the_linkers_list_is_read_line_by_line_or_refused() {
        let own = "        /job/target/a/libglue_x-12.rlib(glue_x-12.34.rcgu.o):(.text.f)";
        let fine = [
            ".text",
            own,
            "                a symbol /usr/lib/libz.a(x.o):(.text)",
            "        <internal>:(.interp)",
            "        /rust/lib/libstd-1.rlib(std-1.rcgu.o):(.text)",
            "        /usr/lib/gcc/x86_64-linux-gnu/13/../../../x86_64-linux-gnu/Scrt1.o:(.text)",
        ];
        assert_eq!(read(&map(&fine)), Ok(vec![]));
        for (line, what) in [
            (
                "        /usr/lib/libz.a(adler32.o):(.text)",
                "/usr/lib/libz.a(adler32.o)",
            ),
            (
                "        /a path/with spaces/lib x.a(y.o):(.text)",
                "/a path/with spaces/lib x.a(y.o)",
            ),
            (
                "        /job/target/a/libglue_x-12.rlib(foo.o):(.text)",
                "/job/target/a/libglue_x-12.rlib(foo.o)",
            ),
            (
                "        /job/target/../../usr/lib/libz.a(y.o):(.text)",
                "/job/target/../../usr/lib/libz.a(y.o)",
            ),
            (
                "        /rust/../usr/lib/libz.a(y.o):(.text)",
                "/rust/../usr/lib/libz.a(y.o)",
            ),
        ] {
            assert_eq!(read(&map(&[own, line])), Ok(vec![what.to_string()]));
        }
        for line in [
            "    /usr/lib/libz.a(y.o):(.text)",
            "        /usr/lib/libz.a",
        ] {
            assert!(
                read(&map(&[own, line]))
                    .unwrap_err()
                    .contains("can't be read"),
                "{line}"
            );
        }
        // what a name with a line break in it would leave
        let broken = map(&[own]) + "/usr/lib/libz.a(y.o):(.text)\n";
        assert!(read(&broken).unwrap_err().contains("can't be read"));
        assert!(
            read("Archive member included\n")
                .unwrap_err()
                .contains("can't be read")
        );
        assert!(read("").is_err());
        assert!(
            read(&map(&["        <internal>:(.interp)"]))
                .unwrap_err()
                .contains("gave no account")
        );
    }
}
