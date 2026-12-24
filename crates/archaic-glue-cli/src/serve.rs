//! The service tier: HTTP in front of the program of one function. Nothing of the function is in this program. It reads what a call brings, fetches
//! nothing, and starts the function's own program for it, so no call sees another one's page, and one that never ends is ended.
use crate::form;
use crate::program::{Program, Signature};
use archaic_glue::{GlueError, pack};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;

/// The largest body of a call, without its images.
pub const BODY_MAX: usize = 1 << 20;
/// All images of one call together.
pub const IMAGES_MAX: usize = 64 << 20;
/// Calls that may wait, for each that runs. One more is told to come back: each holds its inputs in memory.
const WAITING: usize = 8;
/// For a body to arrive. Whoever sends it holds a place among those that run.
const READ_TIME: Duration = Duration::from_secs(30);
/// The longest a call may take.
pub const CALL_TIME: Duration = Duration::from_secs(60);

pub struct Service {
    glue: PathBuf,
    program: PathBuf,
    signature: Signature,
    openapi: Value,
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
    pub async fn new(glue: &Path, program: &Path, time: Duration) -> Result<Self, String> {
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
}

/// The body of a call. One that is too large is read on for a while and dropped: a client that is still sending would not hear why it is refused.
async fn read(body: Body, most: usize) -> Result<Vec<u8>, GlueError> {
    const DROPPED_MAX: usize = 128 << 20;
    let (mut body, mut out, mut seen) = (body.into_data_stream(), vec![], 0);
    while let Some(c) = body.next().await {
        let c = c.map_err(|e| GlueError::failed(format!("the body: {e}")))?;
        seen += c.len();
        if seen <= most {
            out.extend_from_slice(&c);
        } else if seen > DROPPED_MAX {
            break;
        }
    }
    match seen > most {
        true => Err(GlueError::TooLarge { limit_bytes: most }),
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
    let failed = |e: String| Failed(GlueError::failed(e));
    // before a body with images is in memory
    let _turn = s.calls.acquire().await.map_err(|e| failed(e.to_string()))?;
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let form = kind.and_then(form::boundary);
    let most = match form.is_some() && s.signature.takes_an_image() {
        true => BODY_MAX + IMAGES_MAX,
        false => BODY_MAX,
    };
    let body = tokio::time::timeout(READ_TIME, read(body, most)).await;
    let body = body.map_err(|_| failed("the body did not arrive in time".into()))?;
    let body = body.map_err(Failed)?;
    let c = match form {
        Some(b) => form::call(&body, b, &s.signature),
        None => {
            // as bytes: JSON may hold more than ASCII
            let params = headers
                .get("X-Params")
                .map_or(vec![], |v| v.as_bytes().to_vec());
            form::json(body, params, &s.signature)
        }
    };
    let c = c.map_err(Failed)?;
    let program = Program {
        glue: &s.glue,
        path: &s.program,
        time: s.time,
        memory_mib: s.signature.memory_mib(),
    };
    // what it says on stderr can quote the page: not in an answer and not in a log
    let answer = program
        .ask("call", pack(&c.inputs, &c.params, &c.images))
        .await;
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
