//! The service tier: HTTP in front of the program of one function. Nothing of the function is in this program. It reads what a call brings, fetches
//! nothing, and starts the function's own program for it, so no call sees another one's page, and one that never ends is ended.
use crate::form;
use crate::program::{Program, Signature};
use archaic_glue::{GlueError, IMAGES_MAX, JSON_MAX, OUTPUT_MAX, TIME_MAX, gave_too_much, pack};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;

/// Calls that may wait, for each that runs. One more is told to come back: each holds its inputs in memory.
const WAITING: usize = 8;
/// For a body to arrive. Whoever sends it holds a place among those that run.
const READ_TIME: Duration = Duration::from_secs(30);
/// For a call to get its turn. With `READ_TIME` and the longest a call may take it is less than the 120 s a host waits, so none is given up that would have been
/// answered.
const TURN_TIME: Duration = Duration::from_secs(20);
const _: () = assert!(TURN_TIME.as_secs() + READ_TIME.as_secs() + TIME_MAX.as_secs() < 120);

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
struct Failed(StatusCode, Value);

impl From<GlueError> for Failed {
    fn from(e: GlueError) -> Self {
        let status = StatusCode::from_u16(e.status()).expect("a status of ours");
        Self(status, json!(e))
    }
}

/// Not the function's fault: another try may do.
fn fault(message: String) -> Failed {
    let e = json!({"error": "service", "message": message});
    Failed(StatusCode::INTERNAL_SERVER_ERROR, e)
}

fn busy(message: &str) -> Failed {
    let e = json!({"error": "busy", "message": message});
    Failed(StatusCode::SERVICE_UNAVAILABLE, e)
}

impl IntoResponse for Failed {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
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
async fn read(body: Body, most: usize) -> Result<Vec<u8>, Failed> {
    const DROPPED_MAX: usize = 128 << 20;
    let (mut body, mut out, mut seen) = (body.into_data_stream(), vec![], 0);
    while let Some(c) = body.next().await {
        let c = c.map_err(|e| fault(format!("the body: {e}")))?;
        seen += c.len();
        if seen <= most {
            out.extend_from_slice(&c);
        } else if seen > DROPPED_MAX {
            break;
        }
    }
    match seen > most {
        // which of the two it was is not known unread; of a form it is hardly the JSON
        true => Err(Failed::from(GlueError::TooLarge {
            limit_bytes: if most > JSON_MAX { IMAGES_MAX } else { most },
        })),
        false => Ok(out),
    }
}

async fn run(State(s): State<Arc<Service>>, headers: HeaderMap, body: Body) -> Response {
    let before = s.here.fetch_add(1, Ordering::SeqCst);
    let _here = Here(&s.here);
    if before >= s.signature.at_once() * (1 + WAITING) {
        return busy("too many calls wait already").into_response();
    }
    call(&s, headers, body).await.into_response()
}

async fn call(s: &Service, headers: HeaderMap, body: Body) -> Result<Response, Failed> {
    // before a body with images is in memory
    let turn = tokio::time::timeout(TURN_TIME, s.calls.acquire()).await;
    let turn = turn.map_err(|_| busy("it got no turn in time"))?;
    let _turn = turn.map_err(|e| fault(e.to_string()))?;
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let form = kind.and_then(form::boundary);
    let most = match form.is_some() && s.signature.takes_an_image() {
        true => JSON_MAX + IMAGES_MAX,
        false => JSON_MAX,
    };
    let body = tokio::time::timeout(READ_TIME, read(body, most)).await;
    let body = body.map_err(|_| fault("the body did not arrive in time".into()))??;
    let c = match form {
        Some(b) => {
            let c = form::call(&body, b, &s.signature);
            drop(body);
            c
        }
        None => {
            // as bytes: JSON may hold more than ASCII
            let params = headers
                .get("X-Params")
                .map_or(vec![], |v| v.as_bytes().to_vec());
            form::json(body, params, &s.signature)
        }
    };
    let c = c?;
    let program = Program {
        glue: &s.glue,
        path: &s.program,
        time: s.time,
        memory_mib: s.signature.memory_mib(),
    };
    // what it says on stderr can quote the page: not in an answer and not in a log
    let answer = program
        .text("call", pack(&c.inputs, &c.params, &c.images))
        .await;
    let (ok, text) = answer.map_err(|e| match e.own(s.time) {
        Some(e) => Failed::from(e),
        None => fault(format!("the function's program: {e}")),
    })?;
    let broken = || Failed::from(GlueError::failed("its answer can't be read"));
    if ok {
        let all: BTreeMap<&str, &RawValue> =
            serde_json::from_str(text.get()).map_err(|_| broken())?;
        if !all.keys().copied().eq(s.signature.outputs.keys()) {
            return Err(broken());
        }
        if text.get().len() > OUTPUT_MAX {
            return Err(gave_too_much().into());
        }
        let text = String::from(Box::<str>::from(text));
        return Ok(([(header::CONTENT_TYPE, "application/json")], text).into_response());
    }
    let e: GlueError = serde_json::from_str(text.get()).map_err(|_| broken())?;
    Err(e.into())
}

async fn health(State(s): State<Arc<Service>>) -> Json<Value> {
    let print = std::env::var("GLUE_FINGERPRINT").unwrap_or_else(|_| "unknown".into());
    let f = &s.signature;
    Json(json!({"function": f.name, "version": f.version, "fingerprint": print}))
}

async fn openapi(State(s): State<Arc<Service>>) -> Json<Value> {
    Json(s.openapi.clone())
}
