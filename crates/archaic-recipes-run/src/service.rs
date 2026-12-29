use crate::answer::Limit;
use crate::value::Value;
use archaic_recipes_core::{PortType, Request};
use reqwest::{Client, Url};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Is told of every call to a service as it starts, failed ones and further tries included; what it returns is dropped when the call ends.
/// It is asked on the way to the server, so it must not block. A panic in `started` is caught and that call goes on uncounted; what it returns must not
/// panic when dropped.
pub trait CallWatch: Send + Sync + std::fmt::Debug {
    fn started(&self) -> Box<dyn Send + Sync>;

    /// Is asked in the place of `started`, by a host that also needs the server's address or how the call ended. `end` is filled in when what this returns is
    /// dropped, not before.
    fn started_at(&self, _url: &Url, _end: &Arc<CallEnd>) -> Box<dyn Send + Sync> {
        self.started()
    }
}

/// How a call to a service ended.
#[derive(Debug, Default)]
pub struct CallEnd(OnceLock<bool>);

impl CallEnd {
    /// Whether it brought an answer that could be used. None: it was given up before its end, as when its run is cancelled.
    pub fn answered(&self) -> Option<bool> {
        self.0.get().copied()
    }
}

/// The base URLs of one service and how many calls are in flight on each. Cheap to clone (the counters are shared).
#[derive(Debug, Clone)]
pub struct Pool {
    urls: Vec<Url>,
    inflight: Arc<Vec<AtomicUsize>>,
    next: Arc<AtomicUsize>,
    /// The name the server serves its model under, when not the one the recipe declares.
    pub served_as: Option<String>,
    /// How much an answer may have, and what an error calls the service.
    pub answer: Limit,
    /// For a caller that counts the calls.
    pub watch: Option<Arc<dyn CallWatch>>,
}

/// One URL picked from a pool; the call counts as in flight until it is dropped.
pub struct Lease {
    pub index: usize,
    pub url: Url,
    inflight: Arc<Vec<AtomicUsize>>,
    end: Arc<CallEnd>,
    _seen: Option<Box<dyn Send + Sync>>,
}

impl Lease {
    /// Says how the call ended, for whoever watches; without it the call counts as given up.
    pub fn ended<T, E>(&self, got: &Result<T, E>) {
        // the first word stands
        let _ = self.end.0.set(got.is_ok());
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.inflight[self.index].fetch_sub(1, Ordering::SeqCst);
    }
}

impl Pool {
    pub fn new(urls: Vec<Url>) -> Self {
        let inflight = Arc::new(urls.iter().map(|_| AtomicUsize::new(0)).collect());
        Pool {
            urls,
            inflight,
            next: Arc::default(),
            served_as: None,
            answer: Limit::default(),
            watch: None,
        }
    }

    pub fn single(url: &str) -> Result<Self, String> {
        Url::parse(url)
            .map(|u| Self::new(vec![u]))
            .map_err(|e| e.to_string())
    }

    pub fn len(&self) -> usize {
        self.urls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.urls.is_empty()
    }

    /// The first URL (what a single-URL service is).
    pub fn first(&self) -> &Url {
        &self.urls[0]
    }

    /// The URL with the fewest calls in flight, round-robin among ties; `tried` are indexes this call already failed on. None when every URL was tried.
    pub fn pick(&self, tried: &[usize]) -> Option<Lease> {
        let n = self.urls.len();
        let start = self.next.fetch_add(1, Ordering::SeqCst);
        let index = (0..n)
            .map(|k| (start + k) % n)
            .filter(|i| !tried.contains(i))
            .min_by_key(|i| self.inflight[*i].load(Ordering::SeqCst))?;
        // before the call counts as in flight: nothing a watch does can leave it counted for good
        let end = Arc::<CallEnd>::default();
        let url = self.urls[index].clone();
        let started = |w: &Arc<dyn CallWatch>| {
            catch_unwind(AssertUnwindSafe(|| w.started_at(&url, &end))).ok()
        };
        let _seen = self.watch.as_ref().and_then(started);
        self.inflight[index].fetch_add(1, Ordering::SeqCst);
        Some(Lease {
            index,
            url,
            inflight: self.inflight.clone(),
            end,
            _seen,
        })
    }
}

/// `services.yaml`: `name: url`, or `name: {urls: [url, ...]}` to spread the calls over several servers. `vllm` may add `served_as: <name>` (with `url` or `urls`)
/// when the server serves its model under a name other than the recipe's declared one. `max_answer_mib` is the most a service may answer (64).
#[derive(Debug, Clone, Default)]
pub struct ServiceMap(pub BTreeMap<String, Pool>);

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Entry {
    One(String),
    Full {
        url: Option<String>,
        urls: Option<Vec<String>>,
        served_as: Option<String>,
        max_answer_mib: Option<std::num::NonZeroU16>,
    },
}

impl ServiceMap {
    pub fn from_yaml(s: &str) -> Result<Self, String> {
        let raw: BTreeMap<String, Entry> = serde_yaml::from_str(s).map_err(|e| e.to_string())?;
        raw.into_iter()
            .map(|(k, v)| {
                let (urls, served_as, most) = match v {
                    Entry::One(u) => (vec![u], None, None),
                    Entry::Full {
                        url,
                        urls,
                        served_as,
                        max_answer_mib,
                    } => (
                        url.into_iter().chain(urls.into_iter().flatten()).collect(),
                        served_as,
                        max_answer_mib,
                    ),
                };
                if urls.is_empty() {
                    return Err(format!("{k}: `urls` is empty"));
                }
                urls.iter()
                    .map(|u| Url::parse(u).map_err(|e| format!("{k}: {e}")))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|v| {
                        let mut p = Pool::new(v);
                        p.served_as = served_as;
                        p.answer.service = k.clone();
                        if let Some(n) = most {
                            p.answer.most = usize::from(n.get()) << 20;
                        }
                        (k, p)
                    })
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

pub struct Reply {
    pub outputs: BTreeMap<String, Value>,
    pub tokens: Option<(u64, u64)>,
}

fn text_of(v: &Value) -> Option<String> {
    Some(match v {
        Value::Text(s) => s.to_string(),
        Value::Alto(_) | Value::Doc(_) => v.alto_xml()?,
        Value::Layout(_) | Value::PeroResult(_) | Value::Json(_) => v.to_json()?.to_string(),
        // a page document goes to a service as its JSON text; one that has none is refused before this is asked
        Value::Tsdo(d) => String::from_utf8(d.to_json().ok()?).ok()?,
        Value::Image(_) | Value::Pool(_) | Value::File(_) => return None,
    })
}

fn decode(ty: PortType, j: &Json) -> Result<Value, String> {
    let s = || j.as_str().map(str::to_string).ok_or("expected a string");
    Ok(match ty {
        PortType::Alto | PortType::Doc => Value::Alto(Arc::new(s()?.into())),
        PortType::Text => Value::Text(Arc::new(s()?)),
        PortType::Json => Value::Json(Arc::new(j.clone())),
        PortType::PeroResult => Value::PeroResult(Arc::new(j.clone())),
        PortType::Layout => Value::Layout(Arc::new(
            serde_json::from_value(j.clone()).map_err(|e| e.to_string())?,
        )),
        PortType::Image => return Err("a service cannot return an image".into()),
        PortType::Pool => return Err("a service cannot return a pool".into()),
        // the engine does not read a page document: the host's reader does, when the step that took it from the service is done (see `TransformSet::read_tsdo`)
        PortType::Tsdo => match j.is_object() {
            true => Value::Tsdo(Arc::new(crate::value::TsdoDoc::from_file(
                "page.json".into(),
                serde_json::to_vec(j).map_err(|e| e.to_string())?.into(),
            ))),
            false => return Err("expected a page document (a JSON object)".into()),
        },
        PortType::Files => return Err("a service cannot return files".into()),
        PortType::File => return Err("a service cannot return a file".into()),
    })
}

/// The multipart body built by hand: reqwest's `multipart::Form` goes out chunked without a Content-Length, which plain HTTP/1.0 servers
/// (the Python pass service) read as empty. A `Vec` body is sent with its length.
pub(crate) fn multipart_body(params: &Json, ins: &BTreeMap<String, Value>) -> (Vec<u8>, String) {
    // of the system's own random keys, so that no image can hold it on purpose
    let random = || RandomState::new().hash_one(0);
    let boundary = format!("archaic-recipes-{:016x}{:016x}", random(), random());
    let mut body = Vec::new();
    let mut part = |name: &str, data: &[u8]| {
        body.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                .as_bytes(),
        );
        body.extend(data);
        body.extend(b"\r\n");
    };
    part("params", params.to_string().as_bytes());
    for (name, v) in ins {
        match v {
            Value::Image(b) => part(name, b),
            v => part(name, text_of(v).unwrap_or_default().as_bytes()),
        }
    }
    body.extend(format!("--{boundary}--\r\n").as_bytes());
    (body, boundary)
}

/// The most params as JSON: servers take no longer headers, and few of them say so.
const PARAMS_MAX: usize = 64 << 10;

/// The params for `X-Params`, or why they can't go there. A second try would not help.
fn in_a_header(params: &Json) -> Result<String, (String, bool)> {
    let size = params.to_string().len();
    match size > PARAMS_MAX {
        true => Err((
            format!("the params have {size} bytes, and {PARAMS_MAX} are the most a service gets"),
            false,
        )),
        false => Ok(ascii(params)),
    }
}

/// JSON for a header, which holds ASCII only: any other letter as `\u00e9`, which every reader of JSON takes for the same. Outside of strings JSON has none.
fn ascii(v: &Json) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() && c != '\u{7f}' {
            out.push(c);
        } else {
            for u in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// The start of what a service says about its error.
async fn start_of(mut r: reqwest::Response) -> String {
    const MOST: usize = 512;
    let mut b = vec![];
    while b.len() < MOST
        && let Ok(Some(c)) = r.chunk().await
    {
        b.extend_from_slice(&c);
    }
    b.truncate(MOST);
    String::from_utf8_lossy(&b).trim().into()
}

/// One attempt. A contract service says how it takes its inputs (`Request`); without that one image input is the raw body and anything else goes as multipart. An error string covers transport errors, non-2xx and undecodable replies.
/// `Err((message, retryable))`: transport errors and 5xx are retryable, the rest are not.
#[allow(clippy::too_many_arguments)]
pub async fn call(
    client: &Client,
    url: Url,
    page_id: &str,
    ins: &BTreeMap<String, Value>,
    outs: &BTreeMap<String, PortType>,
    params: &Json,
    headers: &BTreeMap<String, String>,
    how: Option<Request>,
    limit: &Limit,
) -> Result<Reply, (String, bool)> {
    // raw bytes: a page id from a non-ASCII file name is valid UTF-8 but not a visible-ASCII header string
    let id = reqwest::header::HeaderValue::from_bytes(page_id.as_bytes()).map_err(|e| {
        (
            format!("page id {page_id:?} is not a valid header value: {e}"),
            false,
        )
    })?;
    let url_path = url.path().to_string();
    let req = headers
        .iter()
        .fold(client.post(url).header("X-Page-Id", id), |r, (k, v)| {
            r.header(k, v)
        });
    // a page document that cannot say what it holds is no input: said here, never sent as an empty part
    for (k, v) in ins {
        if let Value::Tsdo(d) = v {
            d.to_json().map_err(|e| (format!("`{k}`: {e}"), false))?;
        }
    }
    let req = match ins.values().collect::<Vec<_>>().as_slice() {
        _ if how == Some(Request::Json) => {
            let body: serde_json::Map<String, Json> = ins
                .iter()
                .map(|(k, v)| {
                    let doc = match v {
                        Value::Tsdo(d) => d
                            .to_json()
                            .ok()
                            .and_then(|b| serde_json::from_slice::<Json>(&b).ok()),
                        _ => None,
                    };
                    let j = doc
                        .or_else(|| v.to_json())
                        .or_else(|| text_of(v).map(Json::String));
                    Ok((
                        k.clone(),
                        j.ok_or((format!("`{k}` has no JSON form"), false))?,
                    ))
                })
                .collect::<Result<_, (String, bool)>>()?;
            req.header("content-type", "application/json")
                .header("X-Params", in_a_header(params)?)
                .body(Json::Object(body).to_string())
        }
        [Value::Image(b)] if how != Some(Request::Multipart) => req
            .header("content-type", "application/octet-stream")
            .header("X-Params", in_a_header(params)?)
            .body((**b).clone()),
        _ => {
            let (body, boundary) = multipart_body(params, ins);
            req.header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
        }
    };
    let resp = req
        .send()
        .await
        .map_err(|e| (format!("request failed: {e}"), true))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND && url_path.ends_with("/page/v2") {
        return Err((
            "pero: the PERO image does not serve /page/v2 (needs archaic-deploy deploy-pero >= 0.2.0)".into(),
            false,
        ));
    }
    if !status.is_success() {
        let said = start_of(resp).await;
        let colon = if said.is_empty() { "" } else { ": " };
        return Err((
            format!("service returned {status}{colon}{said}"),
            status.is_server_error(),
        ));
    }
    let binary = resp
        .headers()
        .get("content-type")
        .is_some_and(|v| v.as_bytes().starts_with(b"application/x-pero-v2"));
    let bytes = limit.read(resp).await.map_err(|(e, _)| (e, false))?;
    let body: Json = if binary {
        limit.fits(&bytes)?;
        crate::pero::read_binary(&bytes).map_err(|e| (e, false))?
    } else {
        limit.json(&bytes).map_err(|(e, _)| (e, false))?
    };
    let tokens = body.get("usage").map(|u| {
        let n = |k| u[k].as_u64().unwrap_or(0);
        (n("prompt_tokens"), n("completion_tokens"))
    });
    let mut outputs = BTreeMap::new();
    for (port, &ty) in outs {
        // A PeroResult is the whole response; every other port is one field of it.
        let field = if ty == PortType::PeroResult {
            &body
        } else {
            body.get(port)
                .ok_or((format!("response has no `{port}` field"), false))?
        };
        outputs.insert(
            port.clone(),
            decode(ty, field).map_err(|e| (format!("`{port}`: {e}"), false))?,
        );
    }
    Ok(Reply { outputs, tokens })
}

/// One service as a node calls it: its URLs, path, headers, retries and per-call timeout. A service node calls it for its page; a transform gets one per
/// `uses` entry (`Deps::service`) and calls it from the blocking pool.
#[derive(Clone)]
pub struct ServiceClient {
    pub(crate) client: Client,
    pub(crate) pool: Pool,
    pub(crate) path: String,
    pub(crate) headers: BTreeMap<String, String>,
    /// None for a service without a contract.
    pub(crate) how: Option<Request>,
    pub(crate) outputs: BTreeMap<String, PortType>,
    pub(crate) retries: u32,
    pub(crate) limit: std::time::Duration,
    pub(crate) page_id: String,
    /// Sent as `X-Params`: the node's resolved params.
    pub(crate) params: Json,
    /// Where a transform's calls are recorded; a service node records its own call.
    pub(crate) meter: Option<Meter>,
}

/// The usage sink a transform's service calls go to, as the node's.
#[derive(Clone)]
pub(crate) struct Meter {
    pub(crate) sink: Arc<dyn crate::usage::UsageSink>,
    pub(crate) run_id: String,
    pub(crate) node: String,
    pub(crate) service: String,
}

impl ServiceClient {
    /// The service's output ports for these inputs, after up to `retries` more attempts on a transport error, a timeout or a 5xx, each moving on
    /// to the pool's other URLs first. Sends the node's params as `X-Params` and writes one usage record per call, as a service node does.
    /// Blocks: call it from a transform, never from async code.
    pub fn call(&self, ins: &BTreeMap<String, Value>) -> Result<BTreeMap<String, Value>, String> {
        let rt = tokio::runtime::Handle::current();
        let t = std::time::Instant::now();
        let mut url = None;
        let res = rt.block_on(self.send(ins, None, &mut url));
        if let Some(m) = &self.meter {
            let tokens = res.as_ref().ok().and_then(|r| r.tokens);
            m.sink.record(crate::usage::UsageEvent {
                run_id: m.run_id.clone(),
                page_id: self.page_id.clone(),
                node: m.node.clone(),
                kind: crate::usage::Kind::Service,
                ms: t.elapsed().as_millis() as u64,
                outcome: res.as_ref().map_or_else(
                    |e| crate::usage::Outcome::Failed(e.clone()),
                    |_| crate::usage::Outcome::Ok,
                ),
                url,
                service: Some(m.service.clone()),
                tokens_in: tokens.map(|t| t.0),
                tokens_out: tokens.map(|t| t.1),
                stats: None,
            });
        }
        res.map(|r| r.outputs)
    }

    /// `permit` is taken per attempt (not while backing off); `url_used` is the last server tried.
    pub(crate) async fn send(
        &self,
        ins: &BTreeMap<String, Value>,
        permit: Option<&tokio::sync::Semaphore>,
        url_used: &mut Option<String>,
    ) -> Result<Reply, String> {
        let mut last = String::new();
        for attempt in 0..=self.retries {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(200 * u64::from(attempt)))
                    .await;
            }
            let _permit = match permit {
                Some(s) => Some(s.acquire().await.map_err(|e| e.to_string())?),
                None => None,
            };
            // A URL that fails is replaced by another before the attempt counts as failed.
            let mut tried = vec![];
            while let Some(lease) = self.pool.pick(&tried) {
                *url_used = Some(lease.url.to_string());
                let url = lease.url.join(&self.path).map_err(|e| e.to_string())?;
                let call = call(
                    &self.client,
                    url,
                    &self.page_id,
                    ins,
                    &self.outputs,
                    &self.params,
                    &self.headers,
                    self.how,
                    &self.pool.answer,
                );
                let call = tokio::time::timeout(self.limit, call)
                    .await
                    .unwrap_or_else(|_| {
                        Err((
                            format!("timed out after {}s", self.limit.as_secs_f64()),
                            true,
                        ))
                    });
                lease.ended(&call);
                match call {
                    Ok(r) => return Ok(r),
                    Err((e, retry)) => {
                        last = e;
                        if !retry {
                            return Err(last);
                        }
                        tried.push(lease.index);
                    }
                }
            }
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[derive(Debug, Default)]
    struct Count(Arc<(AtomicUsize, AtomicUsize)>);

    struct Ends(Arc<(AtomicUsize, AtomicUsize)>);

    impl Drop for Ends {
        fn drop(&mut self) {
            self.0.1.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl CallWatch for Count {
        fn started(&self) -> Box<dyn Send + Sync> {
            self.0.0.fetch_add(1, Ordering::SeqCst);
            Box::new(Ends(self.0.clone()))
        }
    }

    #[test]
    fn a_watch_is_told_when_each_call_starts_and_ends() {
        let seen = Arc::<(AtomicUsize, AtomicUsize)>::default();
        let now = || (seen.0.load(Ordering::SeqCst), seen.1.load(Ordering::SeqCst));
        let mut pool = Pool::single("http://127.0.0.1:1/").unwrap();
        pool.watch = Some(Arc::new(Count(seen.clone())));
        // a client holds a clone
        let pool = pool.clone();
        let (a, b) = (pool.pick(&[]), pool.pick(&[]));
        assert_eq!(now(), (2, 0));
        drop(a);
        assert_eq!(now(), (2, 1));
        // no server left to try is no call
        assert!(pool.pick(&[0]).is_none());
        drop(b);
        assert_eq!(now(), (2, 2));
    }

    /// The port and the end of each call.
    type PortAndEnd = Vec<(Option<u16>, Option<bool>)>;

    #[derive(Debug, Default)]
    struct Ended(Arc<std::sync::Mutex<PortAndEnd>>);

    struct Tell(Ended, Option<u16>, Arc<CallEnd>);

    impl Drop for Tell {
        fn drop(&mut self) {
            self.0.0.lock().unwrap().push((self.1, self.2.answered()));
        }
    }

    impl CallWatch for Ended {
        fn started(&self) -> Box<dyn Send + Sync> {
            unreachable!("`started_at` is asked in its place")
        }

        fn started_at(&self, url: &Url, end: &Arc<CallEnd>) -> Box<dyn Send + Sync> {
            Box::new(Tell(Ended(self.0.clone()), url.port(), end.clone()))
        }
    }

    #[test]
    fn a_watch_hears_which_server_it_was_and_how_the_call_ended() {
        let seen = Ended::default();
        let urls = ["http://127.0.0.1:1/", "http://127.0.0.1:2/"];
        let mut pool = Pool::new(urls.map(|u| Url::parse(u).unwrap()).to_vec());
        pool.watch = Some(Arc::new(Ended(seen.0.clone())));
        let first = pool.pick(&[]).unwrap();
        first.ended(&Err::<(), _>("down"));
        // moved on to the other, which answers
        let other = pool.pick(&[first.index]).unwrap();
        drop(first);
        other.ended(&Ok::<_, ()>(()));
        drop(other);
        // and one that nobody waited for
        drop(pool.pick(&[1]));
        let all = seen.0.lock().unwrap().clone();
        assert_eq!(
            all,
            [
                (Some(1), Some(false)),
                (Some(2), Some(true)),
                (Some(1), None)
            ]
        );
    }

    #[derive(Debug)]
    struct Broken;

    impl CallWatch for Broken {
        fn started(&self) -> Box<dyn Send + Sync> {
            panic!("a watch that fails")
        }
    }

    #[test]
    fn a_watch_that_panics_stops_no_call_and_leaves_none_in_flight() {
        let mut pool = Pool::single("http://127.0.0.1:1/").unwrap();
        pool.watch = Some(Arc::new(Broken));
        let lease = pool.pick(&[]).expect("the call goes on");
        assert_eq!(pool.inflight[0].load(Ordering::SeqCst), 1);
        drop(lease);
        assert_eq!(pool.inflight[0].load(Ordering::SeqCst), 0);
    }

    #[test]
    fn multipart_body_has_every_part_and_a_closing_boundary() {
        let ins = BTreeMap::from([
            (
                "alto".to_string(),
                Value::Alto(Arc::new(String::from("<a/>").into())),
            ),
            (
                "image".to_string(),
                Value::Image(Arc::new(Bytes::from_static(b"\xff\x00img"))),
            ),
        ]);
        let (body, b) = multipart_body(&serde_json::json!({"k": 1}), &ins);
        let t = String::from_utf8_lossy(&body);
        for name in ["params", "alto", "image"] {
            assert!(t.contains(&format!("name=\"{name}\"")), "{name}");
        }
        assert!(
            t.contains("{\"k\":1}") && t.contains("<a/>") && t.ends_with(&format!("--{b}--\r\n"))
        );
        assert!(body.windows(5).any(|w| w == b"\xff\x00img"));
    }

    #[test]
    fn params_of_any_language_go_into_a_header() {
        let large = serde_json::json!({"a": "x".repeat(PARAMS_MAX)});
        let (e, again) = in_a_header(&large).unwrap_err();
        assert!(e.contains("65536 are the most") && !again, "{e}");
        assert!(in_a_header(&serde_json::json!({"a": "ñ".repeat(PARAMS_MAX / 3)})).is_ok());
        let v =
            serde_json::json!({"año": "ñandú \"quoted\" \\ \n", "eu": "etxea 🦀\u{7f}", "n": 1.5});
        let s = ascii(&v);
        reqwest::header::HeaderValue::from_str(&s).unwrap();
        assert!(s.is_ascii(), "{s}");
        assert_eq!(serde_json::from_str::<Json>(&s).unwrap(), v);
    }

    #[tokio::test]
    async fn a_call_refuses_a_page_document_with_no_json_and_a_service_returns_none() {
        // a file in another format that nothing has read has no JSON form
        let doc = crate::value::TsdoDoc::from_file("p.xml".into(), Bytes::from_static(b"<a/>"));
        let ins = BTreeMap::from([("page".to_string(), Value::Tsdo(Arc::new(doc)))]);
        let none = BTreeMap::new();
        // refused before anything is sent: nothing listens there
        let url = Url::parse("http://127.0.0.1:1/").unwrap();
        let (client, headers, limit) = (Client::new(), BTreeMap::new(), Limit::default());
        let r = call(
            &client,
            url,
            "p",
            &ins,
            &none,
            &Json::Null,
            &headers,
            Some(Request::Json),
            &limit,
        );
        let (e, retry) = r.await.err().unwrap();
        assert!(
            e.starts_with("`page`: p.xml: no JSON form") && !retry,
            "{e}"
        );
        assert!(decode(PortType::Tsdo, &Json::Null).is_err());
        assert!(decode(PortType::Tsdo, &serde_json::json!({})).is_ok());
        assert!(decode(PortType::Files, &Json::Null).is_err());
    }
}
