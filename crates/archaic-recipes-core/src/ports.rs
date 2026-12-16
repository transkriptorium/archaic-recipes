use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortType {
    Image,
    Layout,
    PeroResult,
    /// The old name of `Doc`: equal to it, kept so a recipe declaring `alto` lists as `alto`.
    Alto,
    /// A page document.
    Doc,
    Json,
    Text,
    /// A page as a pool of lines, between per-unit nodes; never a recipe output.
    Pool,
}

impl PortType {
    fn canonical(self) -> Self {
        match self {
            Self::Alto => Self::Doc,
            t => t,
        }
    }
}

impl PartialEq for PortType {
    fn eq(&self, other: &Self) -> bool {
        std::mem::discriminant(&self.canonical()) == std::mem::discriminant(&other.canonical())
    }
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
