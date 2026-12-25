//! The OpenAI-compatible chat client (vLLM), as `ServiceLLM` in the Python model servers.
use crate::service::Pool;
use archaic_recipes_core::chat::{ChatClient, ChatReply, ChatRequest};
use futures::future::join_all;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// Requests in flight at once; at least one.
#[nutype::nutype(
    validate(greater = 0),
    default = 256,
    derive(Debug, Clone, Copy, PartialEq, Eq, Default, AsRef, TryFrom)
)]
pub struct Conc(usize);

pub struct HttpChat {
    pool: Pool,
    model: String,
    client: reqwest::Client,
    timeout: Duration,
    gate: Arc<Semaphore>,
    rt: tokio::runtime::Handle,
    backoff: fn(u32) -> Duration,
}

const ATTEMPTS: u32 = 5;

impl HttpChat {
    /// `client` and `timeout` are the run's. `base` is the server root; requests go to `<base>/v1/chat/completions`. Must be built inside the runtime (the transform runs
    /// on the blocking pool, so `chat_many` can block on it).
    pub fn new(base: &str, client: reqwest::Client, timeout: Duration, conc: Conc) -> Self {
        let pool = Pool::single(base).unwrap_or_else(|e| panic!("vllm url {base:?}: {e}"));
        Self::with_pool(pool, client, timeout, conc)
    }

    /// Several servers: each request goes to the one with the fewest requests in flight, and to another when that one fails (before the attempt counts as failed).
    pub fn with_pool(pool: Pool, client: reqwest::Client, timeout: Duration, conc: Conc) -> Self {
        HttpChat {
            pool,
            model: "default".into(), // replaced by `with_model`; the engine always sets it
            client,
            timeout,
            gate: Arc::new(Semaphore::new(*conc.as_ref())),
            rt: tokio::runtime::Handle::current(),
            backoff: |attempt| Duration::from_secs(5 * (u64::from(attempt) + 1)),
        }
    }

    /// The model name sent in every request.
    pub fn with_model(mut self, model: String) -> Self {
        self.model = model;
        self
    }

    pub fn with_backoff(mut self, f: fn(u32) -> Duration) -> Self {
        self.backoff = f;
        self
    }

    async fn one(&self, req: &ChatRequest, priority: Option<i64>) -> Result<ChatReply, String> {
        parse(&self.post(req.to_body(&self.model), priority).await?)
    }

    async fn raw(&self, body: &Value, priority: Option<i64>) -> Result<Value, String> {
        let mut body = body.clone();
        body.as_object_mut()
            .ok_or("a raw chat body is a JSON object")?
            .insert("model".into(), self.model.clone().into());
        self.post(body, priority).await
    }

    /// Posts `body` through the pool with failover and retries; the reply JSON.
    async fn post(&self, mut body: Value, priority: Option<i64>) -> Result<Value, String> {
        // vLLM: lower is served first. Any value but 0 is an error unless the server runs `--scheduling-policy priority`, so nothing is sent unless asked.
        if let (Some(p), Some(o)) = (priority, body.as_object_mut()) {
            o.insert("priority".into(), p.into());
        }
        let _slot = self.gate.acquire().await.map_err(|e| e.to_string())?;
        let mut last = String::new();
        for attempt in 0..ATTEMPTS {
            let mut tried = vec![];
            while let Some(lease) = self.pool.pick(&tried) {
                let url = format!(
                    "{}/v1/chat/completions",
                    lease.url.as_str().trim_end_matches('/')
                );
                let sent = async {
                    self.client
                        .post(&url)
                        .timeout(self.timeout)
                        .json(&body)
                        .send()
                        .await?
                        .error_for_status()
                };
                let limit = &self.pool.answer;
                let got = async {
                    let r = sent.await.map_err(|e| (e.to_string(), true))?;
                    limit.json(&limit.read(r).await?)
                };
                let got = got.await;
                lease.ended(&got);
                match got {
                    Ok(v) => return Ok(v),
                    // too large: another try would bring the same again
                    Err((e, false)) => return Err(format!("vLLM service request failed: {e}")),
                    Err((e, true)) => {
                        last = e;
                        tried.push(lease.index);
                    }
                }
            }
            tokio::time::sleep((self.backoff)(attempt)).await;
        }
        Err(format!("vLLM service request failed: {last}"))
    }
}

pub fn parse(r: &Value) -> Result<ChatReply, String> {
    let ch = &r["choices"][0];
    let (mut token_ids, mut logprobs) = (vec![], vec![]);
    for t in ch["logprobs"]["content"].as_array().into_iter().flatten() {
        let id = t["token"]
            .as_str()
            .and_then(|s| s.split_once(':')?.1.parse().ok())
            .ok_or_else(|| format!("token `{}` is not token_id:<n>", t["token"]))?;
        token_ids.push(id);
        logprobs.push(t["logprob"].as_f64());
    }
    Ok(ChatReply {
        text: ch["message"]["content"].as_str().unwrap_or("").into(),
        token_ids,
        logprobs,
        finish_reason: ch["finish_reason"].as_str().map(String::from),
        prompt_tokens: r["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
    })
}

impl ChatClient for HttpChat {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        self.chat_many_priority(reqs, None)
    }

    fn chat_many_priority(
        &self,
        reqs: &[ChatRequest],
        priority: Option<i64>,
    ) -> Vec<Result<ChatReply, String>> {
        self.rt
            .block_on(join_all(reqs.iter().map(|r| self.one(r, priority))))
    }

    fn chat_raw_many(&self, bodies: &[Value]) -> Vec<Result<Value, String>> {
        self.chat_raw_many_priority(bodies, None)
    }

    fn chat_raw_many_priority(
        &self,
        bodies: &[Value],
        priority: Option<i64>,
    ) -> Vec<Result<Value, String>> {
        self.rt
            .block_on(join_all(bodies.iter().map(|b| self.raw(b, priority))))
    }
}
