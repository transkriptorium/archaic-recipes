//! Shared test support: the fixture paths, the request normaliser, `ReplayChat` and a mock vLLM.
//! The normaliser is the Rust twin of `oracle/record_proxy.py`; the two must agree (tests/data holds a vector made by the Python).
use archaic_recipes_run::vllm_http::parse;
use archaic_recipes_transforms::chat::{
    ChatClient, ChatReply, ChatRequest, Content, Msg, Part, Role,
};
use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const PNG_URL: &str = "data:image/png;base64,";

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn bne() -> PathBuf {
    repo().join("fixtures/bne")
}

/// The 12 fixture page ids from selection.json.
pub fn pids() -> Vec<String> {
    let sel: Value =
        serde_json::from_str(&std::fs::read_to_string(bne().join("selection.json")).unwrap())
            .unwrap();
    let v: Vec<String> = sel
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            format!(
                "{}__{}__p{:04}",
                c["theme"].as_str().unwrap(),
                c["issue_uuid"].as_str().unwrap(),
                c["page"].as_u64().unwrap()
            )
        })
        .collect();
    assert_eq!(v.len(), 12, "fixtures/bne must hold the 12 recorded pages");
    v
}

/// A text file under fixtures/bne.
pub fn read(rel: &str) -> String {
    std::fs::read_to_string(bne().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

pub fn image(pid: &str) -> image::DynamicImage {
    image::open(bne().join(format!("pages/{pid}.jpg"))).unwrap()
}

/// Missing fixtures: panic under CI, otherwise say so and let the test return.
pub fn skip(what: &str) {
    assert!(
        std::env::var_os("CI").is_none(),
        "{what}: fixtures missing but CI is set"
    );
    eprintln!("SKIPPED {what}: fixtures not recorded yet (see oracle/record_fixtures.py --models)");
}

#[derive(Clone, Copy, Debug)]
pub enum PixelTol {
    /// Same decoded pixels: size and sha256 equal.
    Exact,
    /// Same size and every thumbnail value within the given distance; the hash is ignored.
    Thumb(f64),
}

/// The 16x16 grey thumbnail the recorder stores for an image (PIL `L`, rounded block means).
pub fn thumb(im: &image::RgbImage) -> Vec<u8> {
    let (w, h) = im.dimensions();
    let gray = |x, y| {
        let [r, g, b] = im.get_pixel(x, y).0.map(u64::from);
        (19595 * r + 38470 * g + 7471 * b + 0x8000) >> 16 // PIL's "L" conversion
    };
    let mut out = Vec::with_capacity(256);
    for j in 0..16u32 {
        let (y0, y1) = (j * h / 16, ((j + 1) * h / 16).max(j * h / 16 + 1));
        for i in 0..16u32 {
            let (x0, x1) = (i * w / 16, ((i + 1) * w / 16).max(i * w / 16 + 1));
            let n = u64::from((x1 - x0) * (y1 - y0));
            let s: u64 = (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .map(|(x, y)| gray(x, y))
                .sum();
            out.push(((2 * s + n) / (2 * n)) as u8);
        }
    }
    out
}

fn normalise_url(url: &str) -> Value {
    let png = STANDARD
        .decode(
            url.strip_prefix(PNG_URL)
                .expect("image url is a PNG data URL"),
        )
        .expect("base64");
    let im = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .expect("PNG")
        .to_rgb8();
    let hash: String = Sha256::digest(im.as_raw())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    json!({"w": im.width(), "h": im.height(), "rgb_sha256": hash, "thumb": thumb(&im)})
}

/// Image parts' `image_url` becomes {w, h, rgb_sha256, thumb}; everything else is untouched.
pub fn normalise_request(body: &Value) -> Value {
    let mut b = body.clone();
    for m in b["messages"].as_array_mut().into_iter().flatten() {
        for p in m["content"].as_array_mut().into_iter().flatten() {
            if p["type"] == "image_url" {
                p["image_url"] = normalise_url(p["image_url"]["url"].as_str().expect("url"));
            }
        }
    }
    b
}

/// The ChatRequest a recorded (normalised) request stands for; images come back blank at the recorded size.
pub fn request_from_body(body: &Value) -> ChatRequest {
    let messages = body["messages"].as_array().expect("messages");
    ChatRequest {
        messages: messages
            .iter()
            .map(|m| Msg {
                role: match m["role"].as_str() {
                    Some("system") => Role::System,
                    Some("assistant") => Role::Assistant,
                    _ => Role::User,
                },
                content: match m["content"].as_array() {
                    None => Content::Text(m["content"].as_str().expect("string content").into()),
                    Some(ps) => Content::Parts(
                        ps.iter()
                            .map(|p| match p["type"].as_str() {
                                Some("image_url") => Part::Image(image::RgbImage::new(
                                    p["image_url"]["w"].as_u64().unwrap() as u32,
                                    p["image_url"]["h"].as_u64().unwrap() as u32,
                                )),
                                _ => Part::Text(p["text"].as_str().expect("text").into()),
                            })
                            .collect(),
                    ),
                },
            })
            .collect(),
        max_tokens: body["max_tokens"].as_u64().expect("max_tokens") as u32,
        regex: body["structured_outputs"]["regex"]
            .as_str()
            .map(String::from),
    }
}

fn is_image(v: &Value) -> bool {
    v.get("rgb_sha256").is_some()
}

/// The path of the first difference between two normalised bodies, None when they agree under `tol`.
fn diff(a: &Value, b: &Value, path: &str, tol: PixelTol) -> Option<String> {
    if is_image(a) && is_image(b) {
        let same = a["w"] == b["w"]
            && a["h"] == b["h"]
            && match tol {
                PixelTol::Exact => a["rgb_sha256"] == b["rgb_sha256"],
                PixelTol::Thumb(t) => {
                    let (x, y) = (
                        a["thumb"].as_array().unwrap(),
                        b["thumb"].as_array().unwrap(),
                    );
                    x.len() == y.len()
                        && x.iter()
                            .zip(y)
                            .all(|(p, q)| (p.as_f64().unwrap() - q.as_f64().unwrap()).abs() <= t)
                }
            };
        return (!same).then(|| path.to_string());
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: std::collections::BTreeSet<_> = x.keys().chain(y.keys()).collect();
            keys.into_iter().find_map(|k| {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match (x.get(k), y.get(k)) {
                    (Some(u), Some(v)) => diff(u, v, &p, tol),
                    _ => Some(p),
                }
            })
        }
        (Value::Array(x), Value::Array(y)) => (0..x.len().max(y.len())).find_map(|i| {
            let p = format!("{path}[{i}]");
            match (x.get(i), y.get(i)) {
                (Some(u), Some(v)) => diff(u, v, &p, tol),
                _ => Some(p),
            }
        }),
        _ => (a != b).then(|| path.to_string()),
    }
}

/// `[{request: <normalised>, response: <verbatim vLLM JSON>}]` of one page and pass, with which calls were used.
pub struct ModelCalls {
    calls: Vec<(Value, Value)>,
    used: Mutex<Vec<bool>>,
}

impl ModelCalls {
    pub fn from_values(calls: Vec<Value>) -> Self {
        let calls: Vec<_> = calls
            .into_iter()
            .map(|c| (c["request"].clone(), c["response"].clone()))
            .collect();
        ModelCalls {
            used: Mutex::new(vec![false; calls.len()]),
            calls,
        }
    }

    /// None when `recorded/<pid>.<pass>.model_calls.json` does not exist.
    pub fn load(pid: &str, pass: &str) -> Option<Self> {
        let s =
            std::fs::read_to_string(bne().join(format!("recorded/{pid}.{pass}.model_calls.json")))
                .ok()?;
        Some(Self::from_values(
            serde_json::from_str(&s).expect("model_calls.json"),
        ))
    }

    /// The recorded response for a normalised request; marks the call used. The error names the first differing path of the closest call.
    pub fn answer(&self, req: &Value, tol: PixelTol) -> Result<Value, String> {
        let mut best: Option<(usize, String)> = None;
        let mut hit: Option<usize> = None;
        // one lock for the pick and the mark, so concurrent identical requests take different calls
        let mut used = self.used.lock().unwrap();
        for (i, (r, _)) in self.calls.iter().enumerate() {
            match diff(req, r, "", tol) {
                None => {
                    // identical requests recorded twice: hand out the unused one first so done() can pass
                    if hit.is_none_or(|h| used[h]) {
                        hit = Some(i);
                    }
                }
                Some(p) => {
                    if best.as_ref().is_none_or(|(_, q)| p.len() > q.len()) {
                        best = Some((i, p));
                    }
                }
            }
        }
        if let Some(i) = hit {
            used[i] = true;
            return Ok(self.calls[i].1.clone());
        }
        Err(match best {
            Some((i, p)) => format!("no recorded call matches; closest is #{i}, differing at {p}"),
            None => "no recorded calls".into(),
        })
    }

    /// The recorded (normalised) requests, in order.
    pub fn requests(&self) -> Vec<Value> {
        self.calls.iter().map(|c| c.0.clone()).collect()
    }

    pub fn unused(&self) -> Vec<usize> {
        let u = self.used.lock().unwrap();
        (0..u.len()).filter(|&i| !u[i]).collect()
    }
}

/// A `ChatClient` that answers from recorded calls; an unrecorded request panics.
pub struct ReplayChat {
    calls: ModelCalls,
    model: String,
    tol: PixelTol,
}

impl ReplayChat {
    pub fn new(calls: ModelCalls, model: &str, tol: PixelTol) -> Self {
        ReplayChat {
            calls,
            model: model.into(),
            tol,
        }
    }

    /// Every recorded call was used at least once.
    pub fn done(&self) {
        let u = self.calls.unused();
        assert!(u.is_empty(), "recorded calls never used: {u:?}");
    }
}

impl ChatClient for ReplayChat {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        reqs.iter()
            .map(|r| {
                let n = normalise_request(&r.to_body(&self.model));
                match self.calls.answer(&n, self.tol) {
                    Ok(resp) => parse(&resp),
                    Err(e) => panic!("{e}"),
                }
            })
            .collect()
    }
}

/// POST /v1/chat/completions answered from the recorded calls (500 with the differing path on a miss).
pub fn mock_vllm(calls: Arc<ModelCalls>, tol: PixelTol) -> Router {
    Router::new()
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let calls = calls.clone();
                async move {
                    match calls.answer(&normalise_request(&body), tol) {
                        Ok(v) => Json(v).into_response(),
                        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
                    }
                }
            }),
        )
        // a crop is a PNG of several MB
        .layer(axum::extract::DefaultBodyLimit::max(64 << 20))
}

// ---- two table-pass ALTO compared the way the tolerance gate allows (see tests/parity_tables.rs)
/// The `<...` pieces of the `<...` pieces of an XML text.
fn tokens(x: &str) -> Vec<&str> {
    x.split('<').collect()
}

fn attr<'a>(t: &'a str, k: &str) -> Option<&'a str> {
    let i = t.find(&format!(" {k}=\""))? + k.len() + 3;
    t[i..].split('"').next()
}

const GEOM: [&str; 5] = ["HPOS", "VPOS", "WIDTH", "HEIGHT", "BASELINE"];

fn strip_attrs(t: &str) -> String {
    let mut s = t.to_string();
    for k in GEOM {
        if let Some(v) = attr(t, k) {
            s = s.replacen(&format!(" {k}=\"{v}\""), "", 1);
        }
    }
    s
}

fn points(t: &str) -> Vec<(i64, i64)> {
    attr(t, "POINTS")
        .unwrap()
        .split(' ')
        .map(|p| {
            let (a, b) = p.split_once(',').unwrap();
            (a.parse().unwrap(), b.parse().unwrap())
        })
        .collect()
}

fn bbox(p: &[(i64, i64)]) -> [i64; 4] {
    [
        p.iter().map(|q| q.0).min().unwrap(),
        p.iter().map(|q| q.1).min().unwrap(),
        p.iter().map(|q| q.0).max().unwrap(),
        p.iter().map(|q| q.1).max().unwrap(),
    ]
}

/// (cells whose geometry differs, largest polygon point difference); anything outside the cell geometry must be equal.
pub fn compare_table_cells(got: &str, want: &str) -> (usize, i64, usize) {
    let (a, b) = (tokens(got), tokens(want));
    assert_eq!(a.len(), b.len(), "the two ALTO have different structure");
    let (mut cells, mut worst) = (std::collections::BTreeSet::new(), 0);
    let mut far = 0usize;
    // the open TextBlocks, each with the id of the table_cell it is (None for any other block)
    let mut open: Vec<Option<String>> = vec![];
    for (x, y) in a.iter().zip(&b) {
        if x.starts_with("TextBlock") {
            let is_cell = attr(x, "TYPE") == Some("table_cell");
            let cell = is_cell.then(|| attr(x, "ID").unwrap().to_string());
            if !x.split('>').next().unwrap().ends_with('/') {
                open.push(cell);
            } else if is_cell {
                open.push(cell);
                open.pop();
            }
        }
        // the table_cell the element belongs to: a cell's own start tag is inside it, its end tag is not yet popped
        let cell = open.iter().rev().find_map(|c| c.clone());
        if x.starts_with("/TextBlock") {
            open.pop();
        }
        if x == y {
            continue;
        }
        let cell = cell.unwrap_or_else(|| panic!("differs outside a table cell: {x:?} vs {y:?}"));
        if x.starts_with("Polygon POINTS") {
            let (p, q) = (points(x), points(y));
            let d = if p.len() == q.len() {
                far += p
                    .iter()
                    .zip(&q)
                    .filter(|(u, v)| (u.0 - v.0).abs().max((u.1 - v.1).abs()) > 2)
                    .count();
                p.iter()
                    .zip(&q)
                    .map(|(u, v)| (u.0 - v.0).abs().max((u.1 - v.1).abs()))
                    .max()
                    .unwrap()
            } else {
                let (u, v) = (bbox(&p), bbox(&q));
                (0..4).map(|i| (u[i] - v[i]).abs()).max().unwrap()
            };
            worst = worst.max(d);
        } else {
            // a box that moved: the same element, the same attributes, only HPOS/VPOS/WIDTH/HEIGHT/BASELINE differ, by a few px
            assert_eq!(
                strip_attrs(x),
                strip_attrs(y),
                "{cell}: more than a box differs"
            );
            for k in GEOM {
                let n = |t: &str| -> Vec<i64> {
                    attr(t, k).map_or(vec![], |v| {
                        v.split([' ', ',']).map(|n| n.parse().unwrap()).collect()
                    })
                };
                for (u, v) in n(x).iter().zip(n(y)) {
                    assert!(
                        (u - v).abs() <= 4,
                        "{cell}: {k} differs by {}",
                        (u - v).abs()
                    );
                }
            }
        }
        cells.insert(cell);
    }
    (cells.len(), worst, far)
}
