use crate::value::Value;
use archaic_recipes_core::PortType;
use reqwest::{Client, Url};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::sync::Arc;

/// `services.yaml`: `name: url`.
#[derive(Debug, Clone, Default)]
pub struct ServiceMap(pub BTreeMap<String, Url>);

impl ServiceMap {
    pub fn from_yaml(s: &str) -> Result<Self, String> {
        let raw: BTreeMap<String, String> = serde_yaml::from_str(s).map_err(|e| e.to_string())?;
        raw.into_iter()
            .map(|(k, v)| {
                Url::parse(&v)
                    .map(|u| (k.clone(), u))
                    .map_err(|e| format!("{k}: {e}"))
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
        Value::Alto(s) | Value::Text(s) => s.to_string(),
        Value::Layout(_) | Value::PeroResult(_) | Value::Json(_) => v.to_json()?.to_string(),
        Value::Image(_) => return None,
    })
}

fn decode(ty: PortType, j: &Json) -> Result<Value, String> {
    let s = || {
        j.as_str()
            .map(|s| Arc::new(s.to_string()))
            .ok_or("expected a string")
    };
    Ok(match ty {
        PortType::Alto => Value::Alto(s()?),
        PortType::Text => Value::Text(s()?),
        PortType::Json => Value::Json(Arc::new(j.clone())),
        PortType::PeroResult => Value::PeroResult(Arc::new(j.clone())),
        PortType::Layout => Value::Layout(Arc::new(
            serde_json::from_value(j.clone()).map_err(|e| e.to_string())?,
        )),
        PortType::Image => return Err("a service cannot return an image".into()),
    })
}

/// The multipart body built by hand: reqwest's `multipart::Form` goes out chunked without a Content-Length, which plain HTTP/1.0 servers
/// (the Python pass service) read as empty. A `Vec` body is sent with its length.
pub(crate) fn multipart_body(params: &Json, ins: &BTreeMap<String, Value>) -> (Vec<u8>, String) {
    let boundary = format!(
        "archaic-recipes-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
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

/// One attempt. An error string covers transport errors, non-2xx and undecodable replies.
/// `Err((message, retryable))`: transport errors and 5xx are retryable, the rest are not.
pub async fn call(
    client: &Client,
    url: Url,
    page_id: &str,
    ins: &BTreeMap<String, Value>,
    outs: &BTreeMap<String, PortType>,
    params: &Json,
) -> Result<Reply, (String, bool)> {
    let req = client.post(url).header("X-Page-Id", page_id);
    let req = match ins.values().collect::<Vec<_>>().as_slice() {
        [Value::Image(b)] => req
            .header("content-type", "application/octet-stream")
            .header("X-Params", params.to_string())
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
    if !status.is_success() {
        return Err((
            format!("service returned {status}"),
            status.is_server_error(),
        ));
    }
    let body: Json = resp
        .json()
        .await
        .map_err(|e| (format!("bad response body: {e}"), false))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[test]
    fn multipart_body_has_every_part_and_a_closing_boundary() {
        let ins = BTreeMap::from([
            ("alto".to_string(), Value::Alto(Arc::new("<a/>".into()))),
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
}
