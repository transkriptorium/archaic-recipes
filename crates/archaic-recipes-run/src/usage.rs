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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageEvent {
    pub run_id: String,
    pub page_id: String,
    pub node: String,
    pub kind: Kind,
    pub ms: u64,
    pub outcome: Outcome,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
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
