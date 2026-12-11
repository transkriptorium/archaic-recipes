use archaic_recipes_transforms::LayoutRegion;
use bytes::Bytes;
use serde_json::Value as Json;
use std::sync::Arc;

/// What flows along a wire; cloning shares the payload.
#[derive(Debug, Clone)]
pub enum Value {
    Image(Arc<Bytes>),
    Layout(Arc<Vec<LayoutRegion>>),
    PeroResult(Arc<Json>),
    Alto(Arc<String>),
    Json(Arc<Json>),
    Text(Arc<String>),
}

impl Value {
    /// JSON form of a structured value (LayoutRegion has no Serialize; transforms is not ours to edit here).
    pub fn to_json(&self) -> Option<Json> {
        match self {
            Value::Layout(l) => Some(Json::Array(
                l.iter()
                    .map(
                        |r| serde_json::json!({"label": r.label, "score": r.score, "bbox": r.bbox}),
                    )
                    .collect(),
            )),
            Value::PeroResult(j) | Value::Json(j) => Some((**j).clone()),
            _ => None,
        }
    }
}
