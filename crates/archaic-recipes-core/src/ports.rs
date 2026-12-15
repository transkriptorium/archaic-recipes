use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortType {
    Image,
    Layout,
    PeroResult,
    Alto,
    Json,
    Text,
}

/// Port names to types, as a service or transform declares them.
#[derive(Debug, Clone, Default)]
pub struct ServiceSig {
    pub inputs: BTreeMap<String, PortType>,
    pub outputs: BTreeMap<String, PortType>,
}

pub type TransformSig = ServiceSig;

#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    pub services: BTreeMap<String, ServiceSig>,
    pub transforms: BTreeMap<String, TransformSig>,
    /// The transforms that call the `vllm` service; a recipe using one must declare `models: vllm`.
    pub model_transforms: std::collections::BTreeSet<String>,
}
