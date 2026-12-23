//! The service that compiles and runs what people type on a website. It has no network, no token and no way to publish; every process it starts for
//! them is behind walls (`compile`).
use crate::compile::{Built, Compiler, FULL, NO_ROOM};
use crate::program::NoAnswer;
use crate::receipt::{Facts, Key, Receipt, now};
use axum::extract::{DefaultBodyLimit, Path as Part, State};
use axum::http::{HeaderName, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, KeepAliveStream, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

/// All files of a function together, in bytes.
const FILES_MAX: usize = 256 << 10;
const BODY_MAX: usize = 32 << 20;
const CAPTURES_MAX: usize = 20;
const DIFFS_MAX: usize = 50;
/// Characters of a value in a diff.
const SHOWN_MAX: usize = 2000;
/// Programs that are kept, the newest.
const KEPT: usize = 16;
/// A gateway ends an answer in which nothing comes for a while.
const ALIVE: Duration = Duration::from_secs(10);

pub const RECEIPT: HeaderName = HeaderName::from_static("x-receipt");

type Files = BTreeMap<String, String>;

pub struct Builder {
    compiler: Compiler,
    /// `job-*` in it is the folder of the build that runs.
    work: PathBuf,
    /// Has `<fingerprint>/` for each program that is kept. Another compiler or other sources make other programs of the same function, so its name says which.
    built: PathBuf,
    key: Key,
    one: Arc<Semaphore>,
}

impl Builder {
    pub fn new(compiler: Compiler, work: &Path, key: Key) -> Result<Self, String> {
        let of = |e: std::io::Error| format!("{}: {e}", work.display());
        let built = format!("built-{}", compiler.makers()?);
        std::fs::create_dir_all(work.join(&built)).map_err(of)?;
        let flags = rustix::fs::statvfs(work).map_err(|e| of(e.into()))?.f_flag;
        if flags.contains(rustix::fs::StatVfsMountFlags::NOEXEC) {
            return Err(format!(
                "{}: it is mounted `noexec`, and a build runs programs it has made there",
                work.display()
            ));
        }
        // what a stop in the middle of a build has left, and what other makers made
        for e in std::fs::read_dir(work).map_err(of)?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("job-") || name.starts_with("built") && name != built {
                std::fs::remove_dir_all(e.path()).map_err(of)?;
            }
        }
        let work = work.canonicalize().map_err(of)?;
        Ok(Self {
            compiler,
            built: work.join(built),
            work,
            key,
            one: Arc::new(Semaphore::new(1)),
        })
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/build", post(build))
            .route("/replay", post(replay))
            .route("/program/{fingerprint}", get(program))
            .route("/health", get(async || Json(json!({"ok": true}))))
            .layer(DefaultBodyLimit::max(BODY_MAX))
            .with_state(Arc::new(self))
    }

    fn kept(&self, fingerprint: &str) -> Option<Built> {
        let hex = fingerprint.strip_prefix("sha256:")?;
        let good = hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        let dir = good.then(|| self.built.join(hex))?;
        let facts = std::fs::read(dir.join("built.json")).ok()?;
        serde_json::from_slice(&facts).ok()
    }

    /// Compiles the files, or finds the program they made before.
    async fn make(&self, files: &Files, say: impl FnMut(String)) -> Result<Built, String> {
        let made = self.made(files, say).await;
        made.map_err(|e| if e.contains(FULL) { NO_ROOM.into() } else { e })
    }

    async fn made(&self, files: &Files, mut say: impl FnMut(String)) -> Result<Built, String> {
        let of = |e: std::io::Error| format!("build: {e}");
        good_files(files)?;
        let job = tempfile::Builder::new()
            .prefix("job-")
            .tempdir_in(&self.work);
        let job = job.map_err(of)?;
        let dir = job.path().join("crate");
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap_or(&dir)).map_err(of)?;
            std::fs::write(path, text).map_err(of)?;
        }
        let offered = self.compiler.offered();
        crate::check::check(&dir, Some(&offered))?;
        let fingerprint = archaic_glue::fingerprint(&dir).map_err(of)?;
        if let Some(b) = self.kept(&fingerprint) {
            say("nothing has changed since it was last built".into());
            return Ok(b);
        }
        let inner = job.path().join("job");
        std::fs::create_dir(&inner).map_err(of)?;
        let mut b = self
            .compiler
            .build(&dir, &inner, Some(&offered), say)
            .await?;
        let to = self.built.join(&b.fingerprint["sha256:".len()..]);
        std::fs::create_dir_all(&to).map_err(of)?;
        std::fs::copy(&b.program, to.join("svc")).map_err(of)?;
        b.program = to.join("svc");
        // last, so that a folder with it is whole
        let facts = serde_json::to_vec(&b).map_err(|e| e.to_string())?;
        std::fs::write(to.join("built.json"), facts).map_err(of)?;
        self.tidy();
        Ok(b)
    }

    fn tidy(&self) {
        let dirs = std::fs::read_dir(&self.built);
        let age = |e: std::fs::DirEntry| Some((e.metadata().ok()?.modified().ok()?, e.path()));
        let mut all: Vec<_> = dirs
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(age)
            .collect();
        all.sort();
        let old = all.len().saturating_sub(KEPT);
        for (_, dir) in &all[..old] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn turn(&self) -> Result<OwnedSemaphorePermit, Response> {
        let busy = || {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error": "busy"})),
            )
        };
        let turn = self.one.clone().try_acquire_owned();
        turn.map_err(|_| busy().into_response())
    }
}

fn good_files(files: &Files) -> Result<(), String> {
    let word = |w: &str| {
        let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
        !w.is_empty() && w.len() <= 64 && w.chars().all(ok)
    };
    let source = |p: &str| {
        let inner = p.strip_prefix("src/").and_then(|p| p.strip_suffix(".rs"));
        inner.is_some_and(|p| p.split('/').count() <= 4 && p.split('/').all(word))
    };
    let known = |p: &str| p == "Cargo.toml" || p == "params.schema.json" || source(p);
    if let Some(p) = files.keys().find(|p| !known(p)) {
        let p = crate::walled::clean(p.as_bytes());
        return Err(format!(
            "`{p}`: a function has only Cargo.toml, params.schema.json and src/*.rs"
        ));
    }
    let size: usize = files.iter().map(|(p, t)| p.len() + t.len()).sum();
    if size > FILES_MAX {
        return Err(format!("the files have more than {} KiB", FILES_MAX >> 10));
    }
    Ok(())
}

fn result(r: &Result<Built, String>) -> Value {
    match r {
        Ok(b) => json!({
            "ok": true,
            "fingerprint": b.fingerprint,
            "signature": b.signature,
            "sha256": b.sha256,
            "error": null,
        }),
        Err(e) => {
            json!({"ok": false, "fingerprint": null, "signature": null, "sha256": null, "error": e})
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildAsked {
    files: Files,
}

type Events = Sse<KeepAliveStream<BoxStream<'static, Result<Event, Infallible>>>>;
type Say = mpsc::UnboundedSender<Event>;

fn event(name: &str, v: Value) -> Event {
    Event::default().event(name).data(v.to_string())
}

/// The compiler's words as events `line`.
fn lines(to: &Say) -> impl FnMut(String) {
    |l| {
        let _ = to.send(event("line", json!({"stream": "stderr", "text": l})));
    }
}

/// Answers at once and lets `work` go on: its events as they come, and one `result` at the end. It goes on also when nobody listens any more.
fn answer<F>(turn: OwnedSemaphorePermit, work: impl FnOnce(Say) -> F) -> Events
where
    F: Future<Output = Value> + Send + 'static,
{
    // the output has a limit, so what waits for a slow reader has one too
    let (to, from) = mpsc::unbounded_channel();
    let work = work(to.clone());
    tokio::spawn(async move {
        let _turn = turn;
        let _ = to.send(event("result", work.await));
    });
    let events = futures::stream::unfold(from, |mut from| async {
        let e = from.recv().await?;
        Some((Ok(e), from))
    });
    Sse::new(events.boxed()).keep_alive(KeepAlive::new().interval(ALIVE))
}

async fn build(
    State(b): State<Arc<Builder>>,
    Json(asked): Json<BuildAsked>,
) -> Result<Events, Response> {
    let turn = b.turn()?;
    Ok(answer(turn, |to| async move {
        result(&b.make(&asked.files, lines(&to)).await)
    }))
}

#[derive(Deserialize)]
struct Capture {
    inputs: Value,
    #[serde(default)]
    params: Value,
    output: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayAsked {
    files: Files,
    captures: Vec<Capture>,
}

async fn replay(
    State(b): State<Arc<Builder>>,
    Json(asked): Json<ReplayAsked>,
) -> Result<Events, Response> {
    if asked.captures.len() > CAPTURES_MAX {
        let e = json!({"error": format!("more than {CAPTURES_MAX} captures")});
        return Err((StatusCode::PAYLOAD_TOO_LARGE, Json(e)).into_response());
    }
    let turn = b.turn()?;
    Ok(answer(turn, |to| async move {
        let built = match b.make(&asked.files, lines(&to)).await {
            Ok(built) => built,
            Err(e) => return json!({"ok": false, "error": e, "results": []}),
        };
        let mut results = vec![];
        for c in &asked.captures {
            results.push(b.again(&built, c).await);
        }
        json!({"ok": true, "error": null, "results": results})
    }))
}

impl Builder {
    /// Runs a call again and says where its output is another one.
    async fn again(&self, built: &Built, c: &Capture) -> Value {
        match self.compiler.call(built, &c.inputs, &c.params).await {
            Ok((true, now)) => {
                let mut diff = vec![];
                differences(&c.output, &now, "", &mut diff);
                json!({"equal": diff.is_empty(), "diff": diff, "error": null})
            }
            Ok((false, e)) => json!({"equal": false, "diff": [], "error": short(&e)}),
            Err(e) => {
                // whoever replays their own captures may see what it said
                let said = match &e {
                    NoAnswer::Ended(_, said) if !said.is_empty() => format!("{e}: {said}"),
                    e => e.to_string(),
                };
                let e = json!({"error": "failed", "message": said});
                json!({"equal": false, "diff": [], "error": e})
            }
        }
    }
}

/// A value that is too long to be shown, as the start of its text.
fn short(v: &Value) -> Value {
    let text = v.to_string();
    match text.char_indices().nth(SHOWN_MAX) {
        Some((end, _)) => format!("{}...", &text[..end]).into(),
        None => v.clone(),
    }
}

/// Where two values differ, by JSON pointer, up to `DIFFS_MAX` places. A value that only one of them has is `null` in the other.
fn differences(was: &Value, now: &Value, at: &str, out: &mut Vec<Value>) {
    if out.len() >= DIFFS_MAX || was == now {
        return;
    }
    let none = Value::Null;
    match (was, now) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: std::collections::BTreeSet<_> = a.keys().chain(b.keys()).collect();
            for k in keys {
                let (a, b) = (a.get(k).unwrap_or(&none), b.get(k).unwrap_or(&none));
                let k = k.replace('~', "~0").replace('/', "~1");
                differences(a, b, &format!("{at}/{k}"), out);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for i in 0..a.len().max(b.len()) {
                let (a, b) = (a.get(i).unwrap_or(&none), b.get(i).unwrap_or(&none));
                differences(a, b, &format!("{at}/{i}"), out);
            }
        }
        _ => out.push(json!({"path": at, "was": short(was), "now": short(now)})),
    }
}

/// A program that is kept, with the receipt the publisher asks for.
async fn program(State(b): State<Arc<Builder>>, Part(print): Part<String>) -> Response {
    let found = b.kept(&print);
    let found = found.and_then(|f| Some((std::fs::read(&f.program).ok()?, f)));
    let Some((bytes, f)) = found else {
        let e = json!({"error": "it is not here any more: build it again"});
        return (StatusCode::NOT_FOUND, Json(e)).into_response();
    };
    let facts = Facts {
        signature: f.signature,
        fingerprint: f.fingerprint,
        lock: f.lock,
        compiler: f.compiler,
        sha256: f.sha256,
        at: now(),
    };
    let receipt = Receipt::write(&b.key, &facts);
    let receipt = crate::receipt::encode(&receipt);
    let kind = "application/octet-stream".to_string();
    ([(header::CONTENT_TYPE, kind), (RECEIPT, receipt)], bytes).into_response()
}
