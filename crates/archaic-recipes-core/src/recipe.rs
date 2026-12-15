use crate::ports::PortType;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum RecipeError {
    #[error("invalid recipe: {0}")]
    Yaml(#[from] serde_yaml::Error),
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
    #[serde(rename = "type")]
    pub ty: PortType,
    /// Required on outputs, absent on inputs.
    #[serde(default)]
    pub wire: Option<Wire>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NodeKind {
    Service { service: String, path: String },
    Transform { name: String },
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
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
    /// Total time one service call may take; the run's default applies when absent.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub params: serde_json::Value,
    /// `${params.<name>}` or a boolean: when false the node is left out of the run (see `Recipe::resolve`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    pub name: String,
    pub version: u32,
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
}

impl Recipe {
    /// Syntactic only; `check` validates.
    pub fn from_yaml(s: &str) -> Result<Recipe, RecipeError> {
        Ok(serde_yaml::from_str(s)?)
    }
}
