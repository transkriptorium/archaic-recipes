//! The service tier: HTTP in front of the program of one function. Nothing of the function is in this program. It fetches what a call needs and starts the
//! function's own program for it, so no call sees another one's page, and one that never ends is ended.
use crate::program::{Program, Signature};
use archaic_glue::{GlueError, pack};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;

/// The largest body of a call. An image comes as a link.
pub const BODY_MAX: usize = 1 << 20;
/// Calls that may wait, for each that runs. One more is told to come back: each holds its inputs in memory.
const WAITING: usize = 8;
const FETCH_TIME: Duration = Duration::from_secs(30);
/// The longest a call may take.
pub const CALL_TIME: Duration = Duration::from_secs(60);

/// Where images may be fetched from: these origins and no other.
pub struct Images {
    from: Vec<url::Origin>,
    /// The largest one, in bytes.
    max: usize,
    /// For a test: where a store of images really is.
    at: Option<(url::Origin, Url)>,
    http: reqwest::Client,
}

impl Images {
    pub fn new(from: &[String], max: usize) -> Result<Self, String> {
        let origin = |u: &String| {
            let url = Url::parse(u).map_err(|e| format!("{u}: {e}"))?;
            let bare = url.path() == "/" && url.query().is_none() && url.username().is_empty();
            match bare && url.has_host() {
                true => Ok(url.origin()),
                false => Err(format!("{u}: write it as https://store.example")),
            }
        };
        let http = reqwest::Client::builder()
            // the next address would be the store's word, not ours
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(FETCH_TIME)
            .no_proxy()
            .build();
        Ok(Self {
            from: from.iter().map(origin).collect::<Result<_, _>>()?,
            max,
            at: None,
            http: http.map_err(|e| e.to_string())?,
        })
    }

    #[doc(hidden)]
    pub fn really_at(mut self, store: &str, here: &str) -> Self {
        let parse = |u: &str| Url::parse(u).expect("a test's own");
        self.at = Some((parse(store).origin(), parse(here)));
        self
    }

    /// The error names no address: it goes to whoever asked.
    pub async fn fetch(&self, uri: &str, sha256: Option<&str>) -> Result<Vec<u8>, &'static str> {
        let mut url = Url::parse(uri).map_err(|_| "it is no address")?;
        if !self.from.contains(&url.origin()) {
            return Err("images are not fetched from there");
        }
        if let Some((_, here)) = self.at.as_ref().filter(|(store, _)| *store == url.origin()) {
            url = here.join(url.path()).map_err(|_| "it is no address")?;
        }
        const GONE: &str = "the image can't be fetched";
        let mut r = self.http.get(url).send().await.map_err(|_| GONE)?;
        if r.status() != StatusCode::OK {
            return Err(GONE);
        }
        let mut out = vec![];
        while let Some(c) = r.chunk().await.map_err(|_| GONE)? {
            out.extend_from_slice(&c);
            if out.len() > self.max {
                return Err("the image is too large");
            }
        }
        let is = || crate::compile::hex(Sha256::digest(&out));
        match sha256.is_none_or(|s| s == is()) {
            true => Ok(out),
            false => Err("it is another image than the link says"),
        }
    }
}

pub struct Service {
    glue: PathBuf,
    program: PathBuf,
    signature: Signature,
    openapi: Value,
    images: Images,
    calls: Semaphore,
    /// Calls that are here, those that wait among them.
    here: AtomicUsize,
    time: Duration,
}

/// Counts a call while it is here.
struct Here<'a>(&'a AtomicUsize);

impl Drop for Here<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// An error as the answer to a call.
struct Failed(GlueError);

impl IntoResponse for Failed {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.status()).expect("a status of ours");
        (status, Json(self.0)).into_response()
    }
}

impl Service {
    /// `glue`: this program. `program`: that of the function.
    pub async fn new(
        glue: &Path,
        program: &Path,
        images: Images,
        time: Duration,
    ) -> Result<Self, String> {
        let p = Program {
            glue,
            path: program,
            time,
            memory_mib: 512,
        };
        // what it loads runs before the walls are known to it
        let bytes = std::fs::read(program).map_err(|e| format!("{}: {e}", program.display()))?;
        crate::loaded::nothing_else(&bytes)?;
        let signature = p.signature().await?;
        let openapi = p.ask("openapi", vec![]).await;
        // the others wait
        let calls = Semaphore::new(signature.at_once());
        Ok(Self {
            signature,
            openapi: openapi.map_err(|e| e.to_string())?.1,
            glue: glue.into(),
            program: program.into(),
            images,
            calls,
            here: AtomicUsize::new(0),
            time,
        })
    }

    pub fn takes_an_image(&self) -> bool {
        self.signature.takes_an_image()
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/run", post(run))
            .route("/health", get(health))
            .route("/openapi.json", get(openapi))
            .with_state(Arc::new(self))
    }

    /// The images the inputs link to, by link.
    async fn images(&self, inputs: &[u8]) -> Result<Vec<(String, Vec<u8>)>, GlueError> {
        let takes = self.signature.inputs.iter().filter(|(_, t)| *t == "image");
        let ports: Vec<&String> = takes.map(|(p, _)| p).collect();
        if ports.is_empty() {
            return Ok(vec![]);
        }
        let bad = |field: String, message: &str| GlueError::Input {
            field,
            message: message.into(),
        };
        let all: Value =
            serde_json::from_slice(inputs).map_err(|e| bad("/".into(), &e.to_string()))?;
        let mut out = vec![];
        for p in ports {
            // what is no link is told by the function's own program
            let Some(link) = all.get(p).filter(|l| l.is_object()) else {
                continue;
            };
            let Some(uri) = link["uri"].as_str() else {
                continue;
            };
            let bytes = self.images.fetch(uri, link["sha256"].as_str()).await;
            out.push((
                uri.to_string(),
                bytes.map_err(|e| bad(format!("/{p}/uri"), e))?,
            ));
        }
        Ok(out)
    }
}

/// The body of a call. One that is too large is read on for a while and dropped: a client that is still sending would not hear why it is refused.
async fn read(body: Body) -> Result<Vec<u8>, GlueError> {
    const DROPPED_MAX: usize = 64 << 20;
    let (mut body, mut out, mut seen) = (body.into_data_stream(), vec![], 0);
    while let Some(c) = body.next().await {
        let c = c.map_err(|e| GlueError::failed(format!("the body: {e}")))?;
        seen += c.len();
        if seen <= BODY_MAX {
            out.extend_from_slice(&c);
        } else if seen > DROPPED_MAX {
            break;
        }
    }
    match seen > BODY_MAX {
        true => Err(GlueError::TooLarge {
            limit_bytes: BODY_MAX,
        }),
        false => Ok(out),
    }
}

async fn run(State(s): State<Arc<Service>>, headers: HeaderMap, body: Body) -> Response {
    let before = s.here.fetch_add(1, Ordering::SeqCst);
    let _here = Here(&s.here);
    if before >= s.signature.at_once() * (1 + WAITING) {
        let e = json!({"error": "busy", "message": "too many calls wait already"});
        return (StatusCode::SERVICE_UNAVAILABLE, Json(e)).into_response();
    }
    call(&s, headers, body).await.into_response()
}

async fn call(s: &Service, headers: HeaderMap, body: Body) -> Result<Response, Failed> {
    let inputs = read(body).await.map_err(Failed)?;
    // as bytes: JSON may hold more than ASCII
    let params = headers.get("X-Params").map_or(&b""[..], |v| v.as_bytes());
    let failed = |e: String| Failed(GlueError::failed(e));
    // before the image is in memory
    let _turn = s.calls.acquire().await.map_err(|e| failed(e.to_string()))?;
    let images = s.images(&inputs).await.map_err(Failed)?;
    let program = Program {
        glue: &s.glue,
        path: &s.program,
        time: s.time,
        memory_mib: s.signature.memory_mib(),
    };
    // what it says on stderr can quote the page: not in an answer and not in a log
    let answer = program.ask("call", pack(&inputs, params, &images)).await;
    let (ok, v) = answer.map_err(|e| failed(format!("the function's program: {e}")))?;
    if ok {
        let is_output =
            |m: &serde_json::Map<String, Value>| m.keys().eq(s.signature.outputs.keys());
        if !v.as_object().is_some_and(is_output) {
            return Err(failed(
                "the function's program: its answer is no output".into(),
            ));
        }
        return Ok(([(header::CONTENT_TYPE, "application/json")], v.to_string()).into_response());
    }
    let e = serde_json::from_value(v).map_err(|_| failed("an error that can't be read".into()))?;
    Err(Failed(e))
}

async fn health(State(s): State<Arc<Service>>) -> Json<Value> {
    let print = std::env::var("GLUE_FINGERPRINT").unwrap_or_else(|_| "unknown".into());
    let f = &s.signature;
    Json(json!({"function": f.name, "version": f.version, "fingerprint": print}))
}

async fn openapi(State(s): State<Arc<Service>>) -> Json<Value> {
    Json(s.openapi.clone())
}
