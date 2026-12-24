use serde::Serialize;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Service,
    Transform,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Failed(String),
}

/// One call of a service step, a transform's work on one page (of one that works through units, from the first to the last), or one call that a transform makes of a
/// service. The last comes beside the transform's own event, whose `ms` has its time already. So whoever adds up `ms` leaves out the events that name a
/// `service`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageEvent {
    pub run_id: String,
    pub page_id: String,
    pub node: String,
    pub kind: Kind,
    pub ms: u64,
    pub outcome: Outcome,
    /// The server a service call went to, after failover; absent for transforms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The contract service a transform called (`Deps::service`); absent for a node's own record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    /// The transform's own counters (not part of the usage line; see `StatsSink`).
    #[serde(skip)]
    pub stats: Option<serde_json::Value>,
}

pub trait UsageSink: Send + Sync {
    fn record(&self, ev: UsageEvent);
}

/// One JSON object per line, appended.
pub struct JsonlSink(Mutex<std::fs::File>);

impl JsonlSink {
    pub fn new(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self(Mutex::new(f)))
    }
}

impl UsageSink for JsonlSink {
    fn record(&self, ev: UsageEvent) {
        let mut line = serde_json::to_string(&ev).unwrap_or_default();
        line.push('\n');
        // A full disk must not fail the page; the usage line is lost.
        let _ = self.0.lock().unwrap().write_all(line.as_bytes());
    }
}

/// One JSON line per page per transform that has stats: `{"page_id", "node", "stats"}`, appended (same file semantics as `JsonlSink`).
pub struct StatsSink(Mutex<std::fs::File>);

impl StatsSink {
    pub fn new(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self(Mutex::new(f)))
    }
}

impl UsageSink for StatsSink {
    fn record(&self, ev: UsageEvent) {
        let Some(stats) = ev.stats else { return };
        let mut line =
            serde_json::json!({"page_id": ev.page_id, "node": ev.node, "stats": stats}).to_string();
        line.push('\n');
        let _ = self.0.lock().unwrap().write_all(line.as_bytes());
    }
}
