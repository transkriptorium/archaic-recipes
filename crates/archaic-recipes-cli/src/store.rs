//! One `Operator` per location: a local directory, `s3://bucket/prefix` or `sftp://user@host/path`. Names are relative to its root.
//! A finished write is all-or-nothing: an S3 PUT of an object is atomic, and a local write goes through a temp file and a rename (`atomic_write_dir`), so a killed run never leaves a truncated `.alto.xml` for resume to trust.
use opendal::{
    ErrorKind, Operator,
    layers::{RetryLayer, TimeoutLayer},
    services,
};

pub const STORE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
pub const STORE_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A store error as a message; a missing credential says what to set.
pub fn err(e: opendal::Error) -> String {
    let m = e.to_string();
    if m.to_lowercase().contains("credential") || e.kind() == ErrorKind::PermissionDenied {
        format!(
            "{m}\nhint: check the credentials for this side (AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, plus AWS_ENDPOINT_URL for a non-AWS store; or SFTP_KEY), also as ARCHAIC_IN_* / ARCHAIC_OUT_*"
        )
    } else {
        m
    }
}

/// A setting for one side: `ARCHAIC_IN_<NAME>` (input) or `ARCHAIC_OUT_<NAME>` (output) first, then the plain `<NAME>`. Empty counts as unset.
pub fn pick(out_side: bool, name: &str, get: impl Fn(&str) -> Option<String>) -> Option<String> {
    let side = if out_side { "OUT" } else { "IN" };
    [format!("ARCHAIC_{side}_{name}"), name.to_string()]
        .iter()
        .find_map(|k| get(k).filter(|v| !v.is_empty()))
}

fn setting(out_side: bool, name: &str) -> Option<String> {
    pick(out_side, name, |k| std::env::var(k).ok())
}

/// Directories made to hold a `.ssh/known_hosts` for one SFTP operator; `cleanup` removes them at exit.
static HOMES: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

pub fn cleanup() {
    for d in HOMES.lock().unwrap().drain(..) {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The SFTP client reads host keys from `~/.ssh/known_hosts` only, with no path option, so `main` calls this once, before the runtime and any thread exist: it writes the `SFTP_KNOWN_HOSTS` file of each SFTP side (`ARCHAIC_IN_`/`ARCHAIC_OUT_` first) into a private `.ssh/known_hosts`, concatenated, and points HOME there for the rest of the process. Checking stays strict (an unknown or changed key refuses the run, nothing is recorded, no trust on first use); each side only connects to its own host. HOME changes for the whole process, so an S3 profile in `~/.aws` is not found in a run that uses SFTP: give S3 its keys in the environment.
/// shortcut: the client also trusts the system-wide `/etc/ssh/ssh_known_hosts`; drop that if a deployment must pin only its own files.
pub fn prepare_ssh_home(sides: &[(&str, bool)]) -> Result<(), String> {
    let mut hosts = String::new();
    for (spec, out_side) in sides.iter().filter(|(s, _)| s.starts_with("sftp://")) {
        let kh = need(spec, *out_side, "SFTP_KNOWN_HOSTS")?;
        let text =
            std::fs::read_to_string(&kh).map_err(|e| format!("SFTP_KNOWN_HOSTS {kh}: {e}"))?;
        hosts.push_str(&text);
        if !text.ends_with('\n') {
            hosts.push('\n');
        }
    }
    if hosts.is_empty() {
        return Ok(());
    }
    let home = std::env::temp_dir().join(format!("archaic-recipes-ssh-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".ssh")).map_err(|e| e.to_string())?;
    std::fs::write(home.join(".ssh/known_hosts"), hosts).map_err(|e| e.to_string())?;
    HOMES.lock().unwrap().push(home.clone());
    // SAFETY: called from the start of `main`, before the runtime and any other thread exist
    unsafe { std::env::set_var("HOME", &home) };
    Ok(())
}

fn need(spec: &str, out_side: bool, n: &str) -> Result<String, String> {
    setting(out_side, n).ok_or(format!(
        "{spec}: set {n} (or ARCHAIC_{}_{n}); SFTP uses a key file and a pinned host key, never a password",
        if out_side { "OUT" } else { "IN" }
    ))
}

/// `sftp://user@host[:port]/path`, key authentication only: `SFTP_KEY` is the private key file; the host key is checked strictly against `SFTP_KNOWN_HOSTS` (see `prepare_ssh_home`).
fn sftp(spec: &str, out_side: bool) -> Result<Operator, String> {
    let rest = spec.strip_prefix("sftp://").unwrap_or(spec);
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() || authority.ends_with('@') {
        return Err(format!("{spec}: expected sftp://user@host[:port]/path"));
    }
    let key = need(spec, out_side, "SFTP_KEY")?;
    need(spec, out_side, "SFTP_KNOWN_HOSTS")?;
    std::fs::metadata(&key).map_err(|e| format!("SFTP_KEY {key}: {e}"))?;
    Operator::new(
        services::Sftp::default()
            .endpoint(&format!("ssh://{authority}"))
            .root(&format!("/{path}"))
            .key(&key)
            .known_hosts_strategy("strict"),
    )
    .map_err(|e| format!("{spec}: {}", err(e)))
}

/// Credentials per side (see `pick`): `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_REGION`, `AWS_ENDPOINT_URL`. An S3-compatible endpoint means path-style addressing; without one the bucket is addressed virtual-host style, as AWS wants.
fn s3(spec: &str, rest: &str, out_side: bool) -> Result<Operator, String> {
    let (bucket, root) = rest.split_once('/').unwrap_or((rest, ""));
    if bucket.is_empty() {
        return Err(format!("{spec}: no bucket"));
    }
    let var = |n: &str| setting(out_side, n);
    let mut b = services::S3::default()
        .bucket(bucket)
        .root(&format!("/{root}"))
        // Only the fallback when AWS_REGION is unset: a real AWS bucket in another region fails until AWS_REGION is set; MinIO ignores it.
        .default_region("us-east-1");
    b = match var("AWS_ENDPOINT_URL") {
        Some(e) => b.endpoint(&e),
        None => b.enable_virtual_host_style(),
    };
    if let Some(r) = var("AWS_REGION") {
        b = b.region(&r);
    }
    // unset keys fall through to OpenDAL's own chain (plain environment, profile, instance role)
    if let Some(k) = var("AWS_ACCESS_KEY_ID") {
        b = b.access_key_id(&k);
    }
    if let Some(k) = var("AWS_SECRET_ACCESS_KEY") {
        b = b.secret_access_key(&k);
    }
    if let Some(t) = var("AWS_SESSION_TOKEN") {
        b = b.session_token(&t);
    }
    Operator::new(b).map_err(|e| format!("{spec}: {}", err(e)))
}

/// A directory, `s3://bucket/prefix` or `sftp://user@host[:port]/path`. `create` marks the output side: its directory is made and written through a temp file; settings are looked up as `ARCHAIC_OUT_*` (else `ARCHAIC_IN_*` for the input) before the plain names.
pub fn open(spec: &str, create: bool) -> Result<Operator, String> {
    let op = if let Some(rest) = spec.strip_prefix("s3://") {
        s3(spec, rest, create)?
    } else if spec.starts_with("sftp://") {
        sftp(spec, create)?
    } else {
        if create {
            std::fs::create_dir_all(spec).map_err(|e| format!("{spec}: {e}"))?;
        }
        let abs = std::path::absolute(spec).map_err(|e| format!("{spec}: {e}"))?;
        let b = services::Fs::default().root(&abs.to_string_lossy());
        // only an output is written, and the temp dir must not appear in an input folder
        Operator::new(if create {
            b.atomic_write_dir(&abs.join(".archaic-tmp").to_string_lossy())
        } else {
            b
        })
        .map_err(|e| format!("{spec}: {}", err(e)))?
    }
    // a stalled request fails after STORE_TIMEOUT (a whole operation) or STORE_IO_TIMEOUT (one read or write chunk) and the retry layer tries again
    .layer(
        TimeoutLayer::new()
            .with_timeout(STORE_TIMEOUT)
            .with_io_timeout(STORE_IO_TIMEOUT),
    )
    .layer(RetryLayer::new());
    Ok(op)
}

/// Writes `name` all-or-nothing. S3 and the local directory do it themselves (single PUT, `atomic_write_dir`). The SFTP writer streams into the final name, so it is staged under `<name>.part` and renamed; a server without `posix-rename` cannot replace an existing file, so then the old one is deleted first (a crash in that gap leaves the page without an ALTO, which resume redoes, never a truncated one).
pub async fn put(op: &Operator, name: &str, bytes: Vec<u8>) -> std::io::Result<()> {
    #[cfg(test)]
    kill::step(op)?;
    #[cfg(test)]
    kill::wrote(op, name);
    let r = if op.info().scheme() == "sftp" {
        let tmp = format!("{name}.part");
        let r = async {
            op.write(&tmp, bytes).await?;
            if op.rename(&tmp, name).await.is_err() {
                op.delete(name).await?;
                op.rename(&tmp, name).await?;
            }
            Ok(())
        }
        .await;
        if r.is_err() {
            let _ = op.delete(&tmp).await;
        }
        r
    } else {
        op.write(name, bytes).await.map(drop)
    };
    r.map_err(|e| std::io::Error::other(err(e)))
}

/// The bytes of a file, or none when it is not there. Any other failure is an error: a file that can't be read is not a file that is not there.
pub async fn read_of(op: &Operator, name: &str) -> std::io::Result<Option<Vec<u8>>> {
    #[cfg(test)]
    kill::read_fault(op, name)?;
    match op.read(name).await {
        Ok(b) => Ok(Some(b.to_vec())),
        Err(e) if e.kind() == opendal::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(std::io::Error::other(err(e))),
    }
}

/// Removes a folder if nothing is in it. An object store has no folders, and the delete of a full one fails.
pub async fn remove_empty(op: &Operator, folder: &str) {
    if ["fs", "sftp"].contains(&op.info().scheme()) {
        let _ = op.delete(&format!("{folder}/")).await;
    }
}

pub async fn delete(op: &Operator, name: &str) -> std::io::Result<()> {
    #[cfg(test)]
    kill::step(op)?;
    let r = op.delete(name).await;
    r.map_err(|e| std::io::Error::other(err(e)))
}

/// Deletes many files, on S3 with few requests.
pub async fn delete_all(op: &Operator, names: Vec<String>) -> std::io::Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    // a test kills between any two of them
    #[cfg(test)]
    for n in &names {
        delete(op, n).await?;
    }
    let r = op.delete_iter(names).await;
    r.map_err(|e| std::io::Error::other(err(e)))
}

/// Holds a local `--out` for one run. The system gives it back when the process ends, however it ends. An object store or an SFTP server has no such lock.
pub fn lock(op: &Operator) -> Result<Option<std::fs::File>, String> {
    if op.info().scheme() != "fs" {
        return Ok(None);
    }
    let dir = std::path::Path::new(&op.info().root()).join(".archaic-tmp");
    let path = dir.join("lock");
    let open = || {
        std::fs::create_dir_all(&dir)?;
        std::fs::File::create(&path)
    };
    let f = open().map_err(|e| format!("{}: {e}", path.display()))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Err(format!(
            "another run is writing to {}: wait until it ends, or choose another --out",
            op.info().root()
        )),
        Err(std::fs::TryLockError::Error(e)) => {
            eprintln!(
                "warning: this disk has no locks ({e}): see that no other run writes to the same --out"
            );
            Ok(None)
        }
    }
}

/// What is directly in a folder, as `<folder>/<name>`, folders too; none if there is no folder.
pub async fn names_in(op: &Operator, folder: &str) -> Result<Vec<String>, String> {
    let entries = match op.list(&format!("{folder}/")).await {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(err(e)),
    };
    let names = entries.iter().map(|e| e.name().trim_end_matches('/'));
    // some stores list the folder itself too
    let inside = names.filter(|n| !n.is_empty() && *n != folder);
    Ok(inside.map(|n| format!("{folder}/{n}")).collect())
}

/// File names directly under the root.
pub async fn names(op: &Operator) -> Result<Vec<String>, String> {
    let entries = op.list("/").await.map_err(err)?;
    Ok(entries
        .into_iter()
        .filter(|e| e.metadata().is_file())
        .map(|e| e.name().to_string())
        .collect())
}

pub fn is_image(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| ["jpg", "jpeg", "png"].contains(&e.to_lowercase().as_str()))
}

/// Image names, sorted.
pub async fn images(op: &Operator) -> Result<Vec<String>, String> {
    let mut v = names(op).await?;
    v.retain(|n| is_image(n));
    v.sort();
    Ok(v)
}

/// The path of `place` as seen from `out`: empty when they are one folder or prefix, `sub/` when it lies in it, None when it lies elsewhere. The store
/// resolves links and `..` in a local root.
pub fn inside(out: &Operator, place: &Operator) -> Option<String> {
    let (out, place) = (out.info(), place.info());
    let root = |r: String| format!("{}/", r.trim_end_matches('/'));
    ((out.scheme(), out.name()) == (place.scheme(), place.name()))
        .then(|| {
            root(place.root())
                .strip_prefix(&root(out.root()))
                .map(String::from)
        })
        .flatten()
}

/// Ends all writing to one store after some steps, as the kill of the process does.
#[cfg(test)]
pub mod kill {
    use opendal::Operator;
    use std::collections::HashMap;
    use std::sync::Mutex;
    static LEFT: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

    fn key(op: &Operator) -> String {
        format!("{} {}", op.info().name(), op.info().root())
    }

    /// None: alive again.
    pub fn after(op: &Operator, steps: Option<usize>) {
        let mut all = LEFT.lock().unwrap();
        let all = all.get_or_insert_default();
        match steps {
            Some(n) => all.insert(key(op), n),
            None => all.remove(&key(op)),
        };
    }

    static LOG: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);
    static FAULT: Mutex<Option<(String, String)>> = Mutex::new(None);

    /// The next read of this file of this store fails, once.
    pub fn fail_next_read(op: &Operator, name: &str) {
        *FAULT.lock().unwrap() = Some((key(op), name.to_string()));
    }

    pub fn read_fault(op: &Operator, name: &str) -> std::io::Result<()> {
        let mut f = FAULT.lock().unwrap();
        match &*f {
            Some((k, n)) if *k == key(op) && n == name => {
                *f = None;
                Err(std::io::Error::other("the read failed"))
            }
            _ => Ok(()),
        }
    }

    /// Every name written to this store since `forget`, each time it was written.
    pub fn wrote(op: &Operator, name: &str) {
        let mut all = LOG.lock().unwrap();
        let all = all.get_or_insert_default();
        all.entry(key(op)).or_default().push(name.to_string());
    }

    pub fn written(op: &Operator) -> Vec<String> {
        let mut all = LOG.lock().unwrap();
        all.get_or_insert_default()
            .remove(&key(op))
            .unwrap_or_default()
    }

    pub fn step(op: &Operator) -> std::io::Result<()> {
        match LEFT
            .lock()
            .unwrap()
            .get_or_insert_default()
            .get_mut(&key(op))
        {
            Some(0) => Err(std::io::Error::other("killed")),
            Some(n) => {
                *n -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}
