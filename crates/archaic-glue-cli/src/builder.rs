//! The service that compiles and runs what people type on a website. It has no network, no token and no way to publish; every process it starts for
//! them is behind walls (`compile`).
use crate::check::check;
use crate::compile::{Built, Compiler, Failure, Reason, Said, hex};
use crate::problem::{Problem, Wrong};
use crate::program::NoAnswer;
use crate::receipt::{Facts, Key, Receipt, now};
use archaic_glue::{GlueError, sent_with_the_call};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as Part, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, KeepAliveStream, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};

/// All files of a function together, in bytes.
const FILES_MAX: usize = 256 << 10;
/// The body of a build, and of a replay with its kept inputs and images: 20 pages of 5 MB. Only one is in memory at a time.
const BODY_MAX: usize = 2 << 20;
const REPLAY_MAX: usize = 160 << 20;
const CAPTURES_MAX: usize = 20;
const PROBLEMS_MAX: usize = 100;
const DIFFS_MAX: usize = 50;
/// Characters of a value in a diff.
const SHOWN_MAX: usize = 2000;
/// Programs that are kept, the newest.
const KEPT: usize = 16;
/// A gateway ends an answer in which nothing comes for a while.
const ALIVE: Duration = Duration::from_secs(10);
const READ_TIME: Duration = Duration::from_secs(60);

/// The name whoever asks gives to a build or a replay, to end it by.
const JOB: HeaderName = HeaderName::from_static("x-job");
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
    /// What is on, by its name, and how it is told to end.
    on: Mutex<Option<(String, Arc<Notify>)>>,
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
            on: Mutex::default(),
        })
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/check", post(checked))
            .route("/build", post(build))
            .route("/replay", post(replay))
            .route("/job/{job}", delete(end))
            .route("/program/{fingerprint}", get(program))
            .route("/health", get(async || Json(json!({"ok": true}))))
            .layer(DefaultBodyLimit::disable())
            .with_state(Arc::new(self))
    }

    fn kept(&self, fingerprint: &str) -> Option<Built> {
        let hex = fingerprint.strip_prefix("sha256:")?;
        let good = hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        let dir = good.then(|| self.built.join(hex))?;
        let facts = std::fs::read(dir.join("built.json")).ok()?;
        serde_json::from_slice(&facts).ok()
    }

    /// A folder with a job's files in `crate`.
    fn unpacked(&self, files: &Files) -> std::io::Result<tempfile::TempDir> {
        let job = tempfile::Builder::new()
            .prefix("job-")
            .tempdir_in(&self.work)?;
        let dir = job.path().join("crate");
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap_or(&dir))?;
            std::fs::write(path, text)?;
        }
        Ok(job)
    }

    /// Compiles the files, or finds the program they made before.
    async fn make(&self, files: &Files, mut say: impl FnMut(Said)) -> Result<Built, Failure> {
        let of = |e: std::io::Error| Failure::from(format!("build: {e}"));
        let mut broken = |w: Wrong| {
            say(Said::Problem(Box::new(Problem::from(&w))));
            Failure::new(Reason::Check, w)
        };
        good_files(files).map_err(&mut broken)?;
        let job = self.unpacked(files).map_err(of)?;
        let dir = job.path().join("crate");
        let offered = self.compiler.offered();
        check(&dir, Some(&offered)).map_err(&mut broken)?;
        let fingerprint = archaic_glue::fingerprint(&dir).map_err(of)?;
        if let Some(b) = self.kept(&fingerprint) {
            say(Said::Line(
                "nothing has changed since it was last built".into(),
            ));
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
        let facts = serde_json::to_vec(&b).map_err(|e| Failure::from(e.to_string()))?;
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

    /// The only turn, under the name of who asks from now on: a body that comes slowly is ended by it as well.
    fn turn(self: &Arc<Self>, h: &HeaderMap) -> Result<Turn, Response> {
        let busy = || {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error": "busy"})),
            )
        };
        let turn = self.one.clone().try_acquire_owned();
        let turn = turn.map_err(|_| busy().into_response())?;
        let stop = Arc::new(Notify::new());
        if let Some(job) = h.get(JOB).and_then(|j| j.to_str().ok()) {
            *self.on() = Some((job.into(), stop.clone()));
        }
        Ok(Turn {
            b: self.clone(),
            stop,
            _turn: turn,
        })
    }
}

/// A job from the moment it is asked for. Its name goes before the turn does.
struct Turn {
    b: Arc<Builder>,
    stop: Arc<Notify>,
    _turn: OwnedSemaphorePermit,
}

impl Turn {
    async fn asked<T: serde::de::DeserializeOwned>(
        &self,
        h: &HeaderMap,
        body: Body,
        most: usize,
    ) -> Result<T, Response> {
        tokio::select! {
            a = asked(h, body, most) => a,
            () = self.stop.notified() => Err((StatusCode::CONFLICT, Json(json!({"error": "cancelled"}))).into_response()),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *self.b.on() = None;
    }
}

fn good_files(files: &Files) -> Result<(), Wrong> {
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
        let e = format!("`{p}`: a function has only Cargo.toml, params.schema.json and src/*.rs");
        return Err(Wrong::new("file_not_allowed", "", &[("file", &p)], e));
    }
    let size: usize = files.iter().map(|(p, t)| p.len() + t.len()).sum();
    if size > FILES_MAX {
        let kib = (FILES_MAX >> 10).to_string();
        let e = format!("the files have more than {kib} KiB");
        return Err(Wrong::new("files_too_large", "", &[("limit_kib", &kib)], e));
    }
    Ok(())
}

fn failed(f: &Failure) -> Value {
    json!({"ok": false, "error": f.message, "reason": f.reason})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildAsked {
    files: Files,
}

/// What can be said without compiling. It needs no turn, so a page can ask while somebody else builds.
async fn checked(State(b): State<Arc<Builder>>, headers: HeaderMap, body: Body) -> Response {
    let asked: BuildAsked = match asked(&headers, body, BODY_MAX).await {
        Ok(a) => a,
        Err(no) => return no,
    };
    let done = tokio::task::spawn_blocking(move || b.look(&asked.files)).await;
    let done = done.map_err(|e| e.to_string()).and_then(|d| d);
    match done {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

impl Builder {
    fn look(&self, files: &Files) -> Result<Value, String> {
        let of = |e: std::io::Error| String::from(Failure::from(format!("check: {e}")));
        let say = |print: &str, wrong: Option<&Wrong>| {
            let toml = files
                .get("Cargo.toml")
                .and_then(|t| t.parse::<toml::Table>().ok());
            let text = |k: &str| {
                toml.as_ref()?
                    .get("package")?
                    .get(k)?
                    .as_str()
                    .map(String::from)
            };
            let name = text("name").and_then(|n| Some(n.strip_prefix("glue-")?.replace('-', "_")));
            let problems: Vec<_> = wrong.map(Problem::from).into_iter().collect();
            json!({"fingerprint": print, "name": name, "version": text("version"), "problems": problems})
        };
        // where a function can't be told apart, these files still can
        let all = serde_json::to_vec(files).map_err(|e| e.to_string())?;
        let of_files = format!("sha256:{}", hex(Sha256::digest(all)));
        if let Err(w) = good_files(files) {
            return Ok(say(&of_files, Some(&w)));
        }
        let job = self.unpacked(files).map_err(of)?;
        let dir = job.path().join("crate");
        let print = archaic_glue::fingerprint(&dir).unwrap_or(of_files);
        let wrong = check(&dir, Some(&self.compiler.offered())).err();
        Ok(say(&print, wrong.as_ref()))
    }

    fn on(&self) -> MutexGuard<'_, Option<(String, Arc<Notify>)>> {
        self.on.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Ends the build or replay of this name, with all it has started.
async fn end(State(b): State<Arc<Builder>>, Part(job): Part<String>) -> StatusCode {
    match &*b.on() {
        Some((on, stop)) if *on == job => {
            stop.notify_one();
            StatusCode::NO_CONTENT
        }
        _ => StatusCode::NOT_FOUND,
    }
}

/// Reads what is asked. What is too large by its own word is refused unread, and so is, for a job, whoever comes while another is on.
async fn asked<T: serde::de::DeserializeOwned>(
    h: &HeaderMap,
    body: Body,
    most: usize,
) -> Result<T, Response> {
    let no = |status, e: String| (status, Json(json!({"error": e}))).into_response();
    let large = || {
        no(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("more than {} MiB", most >> 20),
        )
    };
    let kind = h.get(header::CONTENT_TYPE).and_then(|k| k.to_str().ok());
    let kind = kind.and_then(|k| k.split(';').next()).unwrap_or_default();
    if !kind.trim().eq_ignore_ascii_case("application/json") {
        return Err(no(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "it must be application/json".into(),
        ));
    }
    let said = h
        .get(header::CONTENT_LENGTH)
        .and_then(|l| l.to_str().ok()?.parse().ok());
    if said.is_some_and(|n: usize| n > most) {
        return Err(large());
    }
    let read = tokio::time::timeout(READ_TIME, axum::body::to_bytes(body, most)).await;
    let slow = |_| {
        no(
            StatusCode::REQUEST_TIMEOUT,
            "it did not arrive in time".into(),
        )
    };
    let body = read.map_err(slow)?.map_err(|_| large())?;
    serde_json::from_slice(&body).map_err(|e| no(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))
}

type Events = Sse<KeepAliveStream<BoxStream<'static, Result<Event, Infallible>>>>;
type Say = mpsc::UnboundedSender<Event>;

fn event(name: &str, v: Value) -> Event {
    Event::default().event(name).data(v.to_string())
}

/// Events `line` for the compiler's words, and `problem` for what is wrong, the first `PROBLEMS_MAX`.
struct Teller {
    to: Say,
    problems: usize,
}

impl Teller {
    fn say(&mut self, s: Said) {
        let e = match s {
            Said::Line(l) => event("line", json!({"stream": "stderr", "text": l})),
            Said::Problem(p) => {
                self.problems += 1;
                if self.problems > PROBLEMS_MAX {
                    return;
                }
                event("problem", json!(p))
            }
        };
        let _ = self.to.send(e);
    }

    fn end(&self, mut result: Value) -> Value {
        result["problems_cut"] = (self.problems > PROBLEMS_MAX).into();
        result
    }
}

/// Answers at once and lets `work` go on: its events as they come, and one `result` at the end. It goes on also when nobody listens any more, until it is
/// ended by its name.
fn answer<F>(turn: Turn, work: impl FnOnce(Teller) -> F) -> Events
where
    F: Future<Output = Value> + Send + 'static,
{
    // the output has a limit, so what waits for a slow reader has one too
    let (to, from) = mpsc::unbounded_channel();
    let work = work(Teller {
        to: to.clone(),
        problems: 0,
    });
    tokio::spawn(async move {
        // what is not finished is dropped here, and its processes end with it
        let done = tokio::select! {
            v = work => v,
            () = turn.stop.notified() => failed(&Failure::new(Reason::Cancelled, "it was cancelled")),
        };
        drop(turn);
        let _ = to.send(event("result", done));
    });
    let events = futures::stream::unfold(from, |mut from| async {
        let e = from.recv().await?;
        Some((Ok(e), from))
    });
    Sse::new(events.boxed()).keep_alive(KeepAlive::new().interval(ALIVE))
}

async fn build(
    State(b): State<Arc<Builder>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Events, Response> {
    let turn = b.turn(&headers)?;
    let asked: BuildAsked = turn.asked(&headers, body, BODY_MAX).await?;
    Ok(answer(turn, |mut t| async move {
        let made = b.make(&asked.files, |s| t.say(s)).await;
        t.end(match made {
            Ok(b) => json!({"ok": true, "error": null, "reason": null, "fingerprint": b.fingerprint, "signature": b.signature, "sha256": b.sha256}),
            Err(f) => failed(&f),
        })
    }))
}

#[derive(Deserialize)]
struct Capture {
    inputs: Value,
    #[serde(default)]
    params: Value,
    /// The page's images by input, as base64: the builder can fetch none.
    #[serde(default)]
    images: BTreeMap<String, String>,
    /// What it gave before; without it there is nothing to compare with.
    output: Option<Value>,
}

impl Capture {
    /// The inputs as the service has them from a form: a link for each image, and its bytes by that link.
    #[allow(clippy::type_complexity)]
    fn with_images(&self, built: &Built) -> Result<(Value, Vec<(String, Vec<u8>)>), GlueError> {
        let no = |port: &str, message: &str| GlueError::Input {
            field: format!("/{port}"),
            message: message.into(),
        };
        let (mut inputs, mut out) = (self.inputs.clone(), vec![]);
        for (port, text) in &self.images {
            if built
                .signature
                .inputs
                .get(port)
                .is_none_or(|t| t != "image")
            {
                return Err(no(port, "there is no such image"));
            }
            let bytes = STANDARD
                .decode(text)
                .map_err(|_| no(port, "it is no base64"))?;
            let link = sent_with_the_call(port);
            let all = inputs
                .as_object_mut()
                .ok_or_else(|| no("", "the inputs are no object"))?;
            all.insert(port.clone(), json!({"uri": link}));
            out.push((link, bytes));
        }
        Ok((inputs, out))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayAsked {
    files: Files,
    captures: Vec<Capture>,
}

async fn replay(
    State(b): State<Arc<Builder>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Events, Response> {
    let turn = b.turn(&headers)?;
    let asked: ReplayAsked = turn.asked(&headers, body, REPLAY_MAX).await?;
    if asked.captures.len() > CAPTURES_MAX {
        let e = json!({"error": format!("more than {CAPTURES_MAX} captures")});
        return Err((StatusCode::PAYLOAD_TOO_LARGE, Json(e)).into_response());
    }
    Ok(answer(turn, |mut t| async move {
        let built = match b.make(&asked.files, |s| t.say(s)).await {
            Ok(built) => built,
            Err(f) => return t.end(failed(&f)),
        };
        for (i, c) in asked.captures.iter().enumerate() {
            let mut page = b.again(&built, c).await;
            page["index"] = i.into();
            let _ = t.to.send(event("page", page));
        }
        t.end(json!({"ok": true, "error": null, "reason": null}))
    }))
}

impl Builder {
    /// Runs a call again, and says what it gives now and where that is another thing than before.
    async fn again(&self, built: &Built, c: &Capture) -> Value {
        let failed = |e: Value| json!({"equal": null, "diff": [], "diff_cut": false, "output": null, "error": e});
        let (inputs, images) = match c.with_images(built) {
            Ok(all) => all,
            Err(e) => return failed(json!(e)),
        };
        match self.compiler.call(built, &inputs, &c.params, &images).await {
            Ok((true, now)) => {
                let mut diff = vec![];
                if let Some(was) = &c.output {
                    differences(was, &now, "", &mut diff);
                }
                let cut = diff.len() > DIFFS_MAX;
                diff.truncate(DIFFS_MAX);
                let equal = c.output.as_ref().map(|_| diff.is_empty());
                json!({"equal": equal, "diff": diff, "diff_cut": cut, "output": now, "error": null})
            }
            Ok((false, e)) => failed(short(&e).0),
            Err(e) => {
                // whoever replays their own captures may see what it said
                let said = match &e {
                    NoAnswer::Ended(_, said) if !said.is_empty() => format!("{e}: {said}"),
                    e => e.to_string(),
                };
                failed(json!({"error": "failed", "message": said}))
            }
        }
    }
}

/// A value that is too long to be shown, as the start of its text, and whether it is only that.
fn short(v: &Value) -> (Value, bool) {
    let text = v.to_string();
    match text.char_indices().nth(SHOWN_MAX) {
        Some((end, _)) => (format!("{}...", &text[..end]).into(), true),
        None => (v.clone(), false),
    }
}

/// Where two values differ, by JSON pointer, up to one place more than are shown. A value that only one of them has is `null` in the other.
fn differences(was: &Value, now: &Value, at: &str, out: &mut Vec<Value>) {
    if out.len() > DIFFS_MAX || was == now {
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
        _ => {
            let ((was, was_cut), (now, now_cut)) = (short(was), short(now));
            out.push(
                json!({"path": at, "was": was, "was_cut": was_cut, "now": now, "now_cut": now_cut}),
            );
        }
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
