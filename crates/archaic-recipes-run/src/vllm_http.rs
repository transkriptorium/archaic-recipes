//! The OpenAI-compatible chat client (vLLM serving Qwen3-VL), as `ServiceLLM` in the Python model servers.
use archaic_recipes_transforms::chat::{ChatClient, ChatReply, ChatRequest};
use futures::future::join_all;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// Requests in flight at once; at least one.
#[nutype::nutype(
    validate(greater = 0),
    default = 64,
    derive(Debug, Clone, Copy, PartialEq, Eq, Default, AsRef, TryFrom)
)]
pub struct Conc(usize);

pub struct HttpChat {
    url: String,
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
        HttpChat {
            url: format!("{}/v1/chat/completions", base.trim_end_matches('/')),
            model: "Qwen/Qwen3-VL-8B-Instruct".into(),
            client,
            timeout,
            gate: Arc::new(Semaphore::new(*conc.as_ref())),
            rt: tokio::runtime::Handle::current(),
            backoff: |attempt| Duration::from_secs(5 * (u64::from(attempt) + 1)),
        }
    }

    pub fn with_backoff(mut self, f: fn(u32) -> Duration) -> Self {
        self.backoff = f;
        self
    }

    async fn one(&self, req: &ChatRequest) -> Result<ChatReply, String> {
        let body = req.to_body(&self.model);
        let _slot = self.gate.acquire().await.map_err(|e| e.to_string())?;
        let mut last = String::new();
        let mut r: Option<Value> = None;
        for attempt in 0..ATTEMPTS {
            let sent = async {
                self.client
                    .post(&self.url)
                    .timeout(self.timeout)
                    .json(&body)
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<Value>()
                    .await
            };
            match sent.await {
                Ok(v) => {
                    r = Some(v);
                    break;
                }
                Err(e) => {
                    last = e.to_string();
                    tokio::time::sleep((self.backoff)(attempt)).await;
                }
            }
        }
        let r = r.ok_or_else(|| format!("vLLM service request failed: {last}"))?;
        parse(&r)
    }
}

fn parse(r: &Value) -> Result<ChatReply, String> {
    let ch = &r["choices"][0];
    let (mut token_ids, mut logprobs) = (vec![], vec![]);
    for t in ch["logprobs"]["content"].as_array().into_iter().flatten() {
        let id = t["token"]
            .as_str()
            .and_then(|s| s.split_once(':')?.1.parse().ok())
            .ok_or_else(|| format!("token `{}` is not token_id:<n>", t["token"]))?;
        token_ids.push(id);
        logprobs.push(t["logprob"].as_f64().ok_or("token without a logprob")?);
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
        self.rt.block_on(join_all(reqs.iter().map(|r| self.one(r))))
    }
}
