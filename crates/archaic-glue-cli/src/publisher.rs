//! The service that pushes the images of glue functions. It has the push account and takes only what the builder made, by its receipt. It runs nothing
//! of what it gets.
use crate::builder::RECEIPT;
use crate::image::{PushError, Registry, catalogue};
use crate::receipt::{Key, decode, now};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct Publisher {
    pub registry: Registry,
    pub key: Key,
}

struct Shared {
    p: Publisher,
    /// Two pushes of one version must not both find it free.
    one: Mutex<()>,
}

pub fn router(p: Publisher) -> Router {
    let shared = Shared {
        p,
        one: Mutex::default(),
    };
    Router::new()
        .route("/publish", post(publish))
        .route("/health", get(async || Json(json!({"ok": true}))))
        .layer(DefaultBodyLimit::max(64 << 20))
        .with_state(Arc::new(shared))
}

async fn publish(
    State(s): State<Arc<Shared>>,
    headers: HeaderMap,
    program: Bytes,
) -> (StatusCode, Json<Value>) {
    let no = |status, e: String| (status, Json(json!({"error": e})));
    let receipt = headers.get(RECEIPT).and_then(|v| decode(v.to_str().ok()?));
    let Some(receipt) = receipt else {
        return no(StatusCode::FORBIDDEN, "no receipt of the builder".into());
    };
    let facts = match receipt.read(&s.p.key, &program, now()) {
        Ok(f) => f,
        Err(e) => return no(StatusCode::FORBIDDEN, e.into()),
    };
    if let Err(e) = crate::loaded::nothing_else(&program) {
        return no(StatusCode::FORBIDDEN, e);
    }
    let _one = s.one.lock().await;
    match s.p.registry.push(&facts, &program).await {
        Ok(image) => {
            let entry = catalogue(&facts, &image);
            let v = json!({"image": image, "catalogue": entry, "fingerprint": facts.fingerprint});
            (StatusCode::OK, Json(v))
        }
        Err(e @ PushError::Taken { .. }) => no(StatusCode::CONFLICT, e.to_string()),
        Err(e) => no(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}
