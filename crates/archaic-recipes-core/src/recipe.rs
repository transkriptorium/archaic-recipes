use crate::ports::PortType;
use crate::words::{Stage, Text};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum RecipeError {
    #[error("invalid recipe: {0}")]
    Yaml(#[from] serde_yaml::Error),
    /// A text for people that is neither a text nor a map of texts; `at` says whose it is, as in "node `cut`, title".
    #[error("invalid recipe: {at}: {why}")]
    Text { at: String, why: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeterUnit {
    Page,
    Token,
}

/// `"node.port"`, or `"input.<name>"` for the recipe's own inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Wire {
    pub from: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortDecl {
    pub name: String,
    /// What it is called for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
    #[serde(rename = "type")]
    pub ty: PortType,
    /// Required on outputs, absent on inputs.
    #[serde(default)]
    pub wire: Option<Wire>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NodeKind {
    /// `path` may be left out for a contract service: its declared path is used.
    Service {
        service: String,
        #[serde(default)]
        path: String,
    },
    Transform {
        name: String,
    },
}

/// What a per-unit node runs once for, inside a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Each {
    Line,
    Region,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    /// What the step is called for people, what it does, and the stage it is shown in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(flatten)]
    pub kind: NodeKind,
    #[serde(default)]
    pub inputs: BTreeMap<String, Wire>,
    #[serde(default)]
    pub outputs: BTreeMap<String, PortType>,
    #[serde(default = "one")]
    pub concurrency: u32,
    #[serde(default)]
    pub retries: u32,
    /// The `models:` entry a model-calling transform calls (its served name and its services entry); `vllm` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Total time one service call may take; the run's default applies when absent.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub params: serde_json::Value,
    /// Request headers a service node sends besides `X-Page-Id` (e.g. `X-Logits: "true"` for PERO's matrix).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Headers whose value is a `when` condition (`{ne: ["${params.x}", y]}`): `Recipe::resolve` sends `true` or `false` as the header's value.
    /// `{if: <condition>, then: "<value>"}` sends that value when the condition holds and no header otherwise.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers_when: BTreeMap<String, serde_json::Value>,
    /// Output ports a transform may leave out of its answer. A node reading one is skipped for that page and passes on its same-named inputs; any other output
    /// a transform leaves out fails the page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<String>,
    /// `${params.<name>}` or a boolean: when false the node is left out of the run (see `Recipe::resolve`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<serde_json::Value>,
    /// Run once per line or per region of the input pool instead of once per page; `concurrency` then counts units in flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub each: Option<Each>,
    /// The units to run: a line selection's name (`each: line`), or a region kind or class (`each: region`). All without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<String>,
    /// `each: line` reading another `each: line` node: lines on each side, in page order, that node must have finished before a line runs.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub window: u32,
    /// Contract services a transform may call through `Deps::service`, with this node's `retries`, `timeout_secs` and `headers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A model a recipe needs from a service (`models: vllm: {model: ...}`). The deployer reads it (`Recipe::model_requirements`); the runtime sends `model`
/// unless the deployment says the server serves it as something else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelReq {
    pub model: String,
    /// The licence of its weights, for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub licence: Option<String>,
    /// The wire protocol, e.g. `openai-chat`; informational.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Smallest context window, in tokens, the recipe works with; informational.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_context: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    pub name: String,
    pub version: u32,
    /// What the recipe is called for people, and what it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<Text>,
    /// The parts its steps are shown in, in this order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<Stage>,
    /// The models its services run, by service.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service_models: BTreeMap<String, Vec<ServiceModel>>,
    /// What a port type is in this recipe, by the type's name, where the engine's own words (`types.yaml`) say too little.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub types: BTreeMap<String, crate::types::TypeWords>,
    #[serde(default)]
    pub standalone: bool,
    pub meter: MeterUnit,
    #[serde(default)]
    pub inputs: Vec<PortDecl>,
    #[serde(default)]
    pub outputs: Vec<PortDecl>,
    pub nodes: Vec<Node>,
    /// Declared parameters (see `Recipe::resolve`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<crate::params::ParamDecl>,
    /// The models the recipe's model-calling transforms need, keyed by service name: `vllm`, and any other a node names with `model:`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelReq>,
}

/// A model a service runs by itself, for people to read: no run, check or deployer asks it of anyone (that is `ModelReq`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceModel {
    /// The model's own name. Absent when only the running service knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What to call it where it has no name, or none that says enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
    /// What it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub licence: Option<String>,
    /// As a node's: the service runs it only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<serde_json::Value>,
}

/// What a recipe asks of one service it calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceReq {
    /// The largest `concurrency` among the nodes calling the service (a hint).
    pub concurrency: u32,
}

impl Recipe {
    /// Every distinct service a node calls, as a service node or through `uses`; `when` is ignored, so a conditional node counts.
    pub fn service_requirements(&self) -> BTreeMap<String, ServiceReq> {
        let mut out: BTreeMap<String, ServiceReq> = BTreeMap::new();
        for n in &self.nodes {
            let own = match &n.kind {
                NodeKind::Service { service, .. } => Some(service),
                NodeKind::Transform { .. } => None,
            };
            for service in own.into_iter().chain(&n.uses) {
                let e = out
                    .entry(service.clone())
                    .or_insert(ServiceReq { concurrency: 0 });
                e.concurrency = e.concurrency.max(n.concurrency);
            }
        }
        out
    }

    pub fn model_requirements(&self) -> &BTreeMap<String, ModelReq> {
        &self.models
    }

    /// Syntactic only; `check` validates.
    pub fn from_yaml(s: &str) -> Result<Recipe, RecipeError> {
        serde_yaml::from_str(s).map_err(|e| match crate::words::unreadable(s) {
            Some((at, why)) => RecipeError::Text { at, why },
            None => e.into(),
        })
    }
}
