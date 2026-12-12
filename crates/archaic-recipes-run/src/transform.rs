use crate::layout_http::HttpLayout;
use crate::service::ServiceMap;
use crate::value::Value;
use crate::vllm_http::{Conc, HttpChat};
use archaic_recipes_transforms::chat::{ChatClient, ChatReply, ChatRequest};
use archaic_recipes_transforms::tokenizer::QwenPieces;
use archaic_recipes_transforms::{
    AbbrParams, DescribeParams, LayoutFixParams, Provenance, ReadLinesParams, TablesParams, abbr,
    alto_merge, alto_to_v4, describe, finalise, layout_fix, read_lines, tables, watermark,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

type Ports = BTreeMap<String, Value>;

fn alto<'a>(ins: &'a Ports, port: &str) -> Result<&'a str, String> {
    match ins.get(port) {
        Some(Value::Alto(s)) => Ok(s),
        _ => Err(format!("input `{port}` is not an alto")),
    }
}

/// The tier-2 client of `layout_fix`: `LAYOUT_URL` if set, else the `layout` entry of the services map. Neither: one warning, tier 1 only.
pub fn tier2(services: &ServiceMap, client: &reqwest::Client) -> Option<HttpLayout> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let url = std::env::var("LAYOUT_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| services.0.get("layout").map(|u| u.to_string()));
    if url.is_none() {
        WARNED.call_once(|| {
            eprintln!("warning: no LAYOUT_URL and no `layout` service: layout_fix runs tier 1 only")
        });
    }
    url.map(|u| HttpLayout::new(&u, client.clone()))
}

/// The Qwen tokenizer, loaded once per run by the first page that needs it.
#[derive(Default)]
pub struct Tokenizer(OnceLock<Result<QwenPieces, String>>);

impl Tokenizer {
    /// `path` is the node's `tokenizer` param; without it `QWEN_TOKENIZER`. The first call decides for the run.
    pub fn get(&self, path: Option<&Path>) -> Result<&QwenPieces, String> {
        self.0
            .get_or_init(|| {
                let p = path
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("QWEN_TOKENIZER")
                            .filter(|v| !v.is_empty())
                            .map(PathBuf::from)
                    })
                    .ok_or("the Qwen tokenizer is needed: set the node's `tokenizer` param or QWEN_TOKENIZER to the model's tokenizer.json")?;
                QwenPieces::from_file(&p)
            })
            .as_ref()
            .map_err(String::clone)
    }
}

/// What a transform may call besides its inputs, built per page.
pub struct Deps {
    pub layout: Option<HttpLayout>,
    pub chat: Option<Arc<HttpChat>>,
    pub pieces: Arc<Tokenizer>,
    pub page_id: String,
}

/// The transforms that need the model server.
pub const MODEL_TRANSFORMS: [&str; 4] = ["read_lines", "abbr", "tables", "describe"];

/// The model server: `VLLM_URL` if set, else the `vllm` entry of the services map.
pub fn vllm_url(services: &ServiceMap) -> Option<String> {
    std::env::var("VLLM_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| services.0.get("vllm").map(|u| u.to_string()))
}

/// One chat client per run. Must be called inside the runtime.
pub fn chat(
    services: &ServiceMap,
    client: &reqwest::Client,
    timeout: Duration,
) -> Option<Arc<HttpChat>> {
    vllm_url(services)
        .map(|u| Arc::new(HttpChat::new(&u, client.clone(), timeout, Conc::default())))
}

/// PERO's raw line text by line id; a result without `raw` gives an empty map, so every line falls back to its own PERO text (Python's `RAW = {}`).
fn pero_raw(pero: &serde_json::Value) -> Result<BTreeMap<String, String>, String> {
    match pero.get("raw") {
        None | Some(serde_json::Value::Null) => Ok(BTreeMap::new()),
        Some(r) => serde_json::from_value(r.clone())
            .map_err(|_| "PERO result has an unusable `raw`".to_string()),
    }
}

/// Sums the tokens of every call a transform makes.
struct Counting<'a> {
    inner: &'a dyn ChatClient,
    tokens_in: AtomicU64,
    tokens_out: AtomicU64,
    calls: AtomicU64,
}

impl ChatClient for Counting<'_> {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        let out = self.inner.chat_many(reqs);
        for r in out.iter().flatten() {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.tokens_in.fetch_add(r.prompt_tokens, Ordering::Relaxed);
            self.tokens_out
                .fetch_add(r.token_ids.len() as u64, Ordering::Relaxed);
        }
        out
    }
}

/// Registry by name, run on the blocking pool so XML work does not stall the executor and a panic fails only its page.
pub async fn apply(
    name: String,
    ins: Ports,
    params: serde_json::Value,
    deps: Deps,
) -> Result<(Ports, Option<(u64, u64)>), String> {
    tokio::task::spawn_blocking(move || apply_sync(&name, &ins, &params, &deps))
        .await
        .map_err(|e| format!("transform panicked: {e}"))?
}

fn apply_sync(
    name: &str,
    ins: &Ports,
    params: &serde_json::Value,
    deps: &Deps,
) -> Result<(Ports, Option<(u64, u64)>), String> {
    let layout = deps.layout.as_ref();
    let counting = deps.chat.as_deref().map(|c| Counting {
        inner: c,
        tokens_in: 0.into(),
        tokens_out: 0.into(),
        calls: 0.into(),
    });
    let mut extra = None;
    let out = match name {
        n if MODEL_TRANSFORMS.contains(&n) && counting.is_none() => {
            return Err("no `vllm` service".into());
        }
        "alto.to_v4" => alto_to_v4(alto(ins, "alto")?).map_err(|e| e.to_string())?,
        "alto.merge" => {
            let Some(Value::Layout(regions)) = ins.get("layout") else {
                return Err("input `layout` is not a layout".into());
            };
            let Some(Value::PeroResult(pero)) = ins.get("pero") else {
                return Err("input `pero` is not a PERO result".into());
            };
            let bad = |k: &str| format!("PERO result has no usable `{k}`");
            let dim = |k: &str| {
                pero[k]
                    .as_u64()
                    .or_else(|| pero[k].as_str()?.parse().ok())
                    .map(|v| v as u32)
                    .ok_or(bad(k))
            };
            let ids: Vec<String> =
                serde_json::from_value(pero["ids"].clone()).map_err(|_| bad("ids"))?;
            let raw: BTreeMap<String, String> =
                serde_json::from_value(pero["raw"].clone()).map_err(|_| bad("raw"))?;
            let alto = pero["alto"].as_str().ok_or(bad("alto"))?;
            alto_merge(alto, regions, dim("W")?, dim("H")?, &ids, &raw)
                .map_err(|e| e.to_string())?
                .0
        }
        "layout_fix" => {
            let Some(Value::Image(bytes)) = ins.get("image") else {
                return Err("input `image` is not an image".into());
            };
            let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
            let lf = LayoutFixParams::from_json(params)?;
            layout_fix(
                alto(ins, "alto")?,
                &img,
                layout.map(|h| h as &dyn archaic_recipes_transforms::LayoutClient),
                &lf,
            )
            .map_err(|e| e.to_string())?
            .0
        }
        "read_lines" => {
            let Some(Value::Image(bytes)) = ins.get("image") else {
                return Err("input `image` is not an image".into());
            };
            let Some(Value::PeroResult(pero)) = ins.get("pero") else {
                return Err("input `pero` is not a PERO result".into());
            };
            let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
            let raw = pero_raw(pero)?;
            let rp = ReadLinesParams::from_json(params)?;
            let pieces = deps.pieces.get(rp.tokenizer.as_deref())?;
            let chat = counting.as_ref().ok_or("no `vllm` service")?;
            let r = read_lines(
                alto(ins, "alto")?,
                &img,
                &raw,
                chat,
                pieces,
                &deps.page_id,
                &rp,
            )
            .map_err(|e| e.to_string())?;
            extra = Some(serde_json::json!({"pero_fallback_ids": r.pero_fallback_ids}));
            r.alto
        }
        "abbr" => {
            let Some(Value::Image(bytes)) = ins.get("image") else {
                return Err("input `image` is not an image".into());
            };
            let img = || {
                image::load_from_memory(bytes)
                    .map_err(|e| archaic_recipes_transforms::TransformError::Input(e.to_string()))
            };
            let ap = AbbrParams::from_json(params)?;
            let pieces = deps.pieces.get(ap.tokenizer.as_deref())?;
            let chat = counting.as_ref().ok_or("no `vllm` service")?;
            abbr(alto(ins, "alto")?, &img, chat, pieces, &ap)
                .map_err(|e| e.to_string())?
                .alto
        }
        "tables" => {
            let Some(Value::Image(bytes)) = ins.get("image") else {
                return Err("input `image` is not an image".into());
            };
            let img = || {
                image::load_from_memory(bytes)
                    .map_err(|e| archaic_recipes_transforms::TransformError::Input(e.to_string()))
            };
            let tp = TablesParams::from_json(params)?;
            let chat = counting.as_ref().ok_or("no `vllm` service")?;
            tables(alto(ins, "alto")?, &img, &deps.page_id, chat, &tp)
                .map_err(|e| e.to_string())?
                .0
        }
        "describe" => {
            let Some(Value::Image(bytes)) = ins.get("image") else {
                return Err("input `image` is not an image".into());
            };
            let img = || {
                image::load_from_memory(bytes)
                    .map_err(|e| archaic_recipes_transforms::TransformError::Input(e.to_string()))
            };
            let dp = DescribeParams::from_json(params)?;
            let chat = counting.as_ref().ok_or("no `vllm` service")?;
            let (alto, records, _) = describe(alto(ins, "alto")?, &img, &deps.page_id, chat, &dp)
                .map_err(|e| e.to_string())?;
            extra = Some(serde_json::json!({ "descriptions": records }));
            alto
        }
        "watermark" => {
            if params.as_object().is_some_and(|o| !o.is_empty()) {
                return Err("watermark takes no params".into());
            }
            watermark(alto(ins, "alto")?, &deps.page_id)
                .map_err(|e| e.to_string())?
                .0
        }
        "finalise" => {
            let Some(Value::Json(extra)) = ins.get("pero_lines") else {
                return Err("input `pero_lines` is not json".into());
            };
            let pero_line_ids = extra["pero_fallback_ids"]
                .as_array()
                .ok_or("`pero_lines` has no `pero_fallback_ids` list")?
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            let date = params["date"].as_str().map_or_else(now_utc, String::from);
            finalise(
                alto(ins, "alto")?,
                &Provenance {
                    date,
                    pero_line_ids,
                },
            )
            .map_err(|e| e.to_string())?
        }
        #[cfg(test)]
        "test.panic" => {
            let Some(Value::Text(t)) = ins.get("text") else {
                return Err("no text".into());
            };
            assert!(**t != "boom", "boom");
            return Ok((
                BTreeMap::from([("text".to_string(), Value::Text(t.clone()))]),
                None,
            ));
        }
        #[cfg(test)]
        "test.chat" => {
            let c = counting.as_ref().ok_or("no `vllm` service")?;
            c.chat(&ChatRequest {
                messages: vec![],
                max_tokens: 1,
                regex: None,
            })?;
            String::new()
        }
        _ => return Err(format!("unknown transform `{name}`")),
    };
    let tokens = counting
        .filter(|c| c.calls.load(Ordering::Relaxed) > 0)
        .map(|c| (c.tokens_in.into_inner(), c.tokens_out.into_inner()));
    let mut ports = BTreeMap::from([("alto".to_string(), Value::Alto(Arc::new(out)))]);
    if let Some(e) = extra {
        ports.insert("extra".to_string(), Value::Json(Arc::new(e)));
    }
    Ok((ports, tokens))
}

use archaic_recipes_transforms::describe::format_utc;

fn now_utc() -> String {
    format_utc(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_raw_is_an_empty_map_and_a_bad_one_an_error() {
        use serde_json::json;
        assert!(super::pero_raw(&json!({"alto": ""})).unwrap().is_empty());
        assert_eq!(
            super::pero_raw(&json!({"raw": {"l1": "x"}})).unwrap()["l1"],
            "x"
        );
        assert!(super::pero_raw(&json!({"raw": [1]})).is_err());
    }

    #[test]
    fn utc_date_format() {
        for (t, want) in [
            (0, "1970-01-01T00:00:00"),
            (951_782_400, "2000-02-29T00:00:00"),
            (4_102_444_799, "2099-12-31T23:59:59"),
            (1_735_689_600, "2025-01-01T00:00:00"),
        ] {
            assert_eq!(super::format_utc(t), want);
        }
        assert_eq!(super::now_utc().len(), 19);
    }
}
