//! The service that pushes the images of glue functions. It has the push account and takes only what the builder made, by its receipt. It runs nothing
//! of what it gets.
use crate::builder::RECEIPT;
use crate::image::{PushError, Registry, catalogue};
use crate::receipt::{Facts, Key, decode, now};
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

pub struct Publisher {
    pub registry: Registry,
    pub key: Key,
}

/// The largest program.
const PROGRAM_MAX: usize = 64 << 20;
/// For one publication, from its first byte to the registry's last answer.
const TIME: Duration = Duration::from_secs(180);

struct Shared {
    p: Publisher,
    /// One at a time: a program is held in memory, and two pushes of one version must not both find it free.
    one: Semaphore,
    time: Duration,
}

pub fn router(p: Publisher) -> Router {
    within(p, TIME)
}

/// `router`, with another limit for one publication.
#[doc(hidden)]
pub fn within(p: Publisher, time: Duration) -> Router {
    let one = Semaphore::new(1);
    let shared = Shared { p, one, time };
    Router::new()
        .route("/publish", post(publish))
        .route("/health", get(async || Json(json!({"ok": true}))))
        .with_state(Arc::new(shared))
}

type Answer = (StatusCode, Json<Value>);

fn no(status: StatusCode, e: &str) -> Answer {
    (status, Json(json!({"error": e})))
}

/// Nothing of the body is read before the receipt is known to be the builder's.
async fn publish(State(s): State<Arc<Shared>>, headers: HeaderMap, body: Body) -> Answer {
    let receipt = headers.get(RECEIPT).and_then(|v| decode(v.to_str().ok()?));
    let Some(receipt) = receipt else {
        return no(StatusCode::FORBIDDEN, "no receipt of the builder");
    };
    let facts = match receipt.read(&s.p.key, now()) {
        Ok(f) => f,
        Err(e) => return no(StatusCode::FORBIDDEN, e),
    };
    let Ok(_one) = s.one.try_acquire() else {
        return no(StatusCode::TOO_MANY_REQUESTS, "busy");
    };
    let slow = no(StatusCode::GATEWAY_TIMEOUT, "it took too long");
    let done = tokio::time::timeout(s.time, push(&s.p, facts, body)).await;
    done.unwrap_or(slow)
}

async fn push(p: &Publisher, facts: Facts, body: Body) -> Answer {
    let Ok(program) = to_bytes(body, PROGRAM_MAX).await else {
        return no(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the program is too large, or did not arrive whole",
        );
    };
    if let Err(e) = facts.are_of(&program) {
        return no(StatusCode::FORBIDDEN, e);
    }
    if let Err(e) = crate::loaded::nothing_else(&program) {
        return no(StatusCode::FORBIDDEN, &e);
    }
    match p.registry.push(&facts, &program).await {
        Ok(image) => {
            let entry = catalogue(&facts, &image);
            let v = json!({"image": image, "catalogue": entry, "fingerprint": facts.fingerprint});
            (StatusCode::OK, Json(v))
        }
        Err(e @ PushError::Taken { .. }) => no(StatusCode::CONFLICT, &e.to_string()),
        Err(PushError::Registry(e)) => {
            // it names the registry's address, which is for whoever runs this and not for who asked
            eprintln!("publish {}: the registry: {e}", facts.fingerprint);
            no(StatusCode::BAD_GATEWAY, "the registry did not take it")
        }
    }
}
