use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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
    /// A page document of the host's own type, which the engine only carries.
    Tsdo,
    /// The files a step makes of one page and their list; recipe outputs only.
    Files,
    /// One file of a page, made whole in memory: its bytes with an extension from a fixed list. The recipe's last step gives it; only the run writes it.
    File,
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

/// How a contract service takes its inputs: `image` posts the one image input as the raw body, `json` posts the inputs as one JSON object keyed by port,
/// `multipart` posts a form with the params first and then a part for each input that is wired, an image as its file and anything else as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Image,
    Json,
    Multipart,
}

/// A service declared as data by a transform set, called by the engine's one generic client: POST `<base url><path>` with `X-Page-Id` (and the
/// node's params as `X-Params`); the reply is a JSON object and each output port is its field of that name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    /// Used when the node gives no `path`.
    pub path: String,
    pub request: Request,
    pub inputs: BTreeMap<String, PortType>,
    pub outputs: BTreeMap<String, PortType>,
    /// Sent on every call; a node's own `headers` win.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Used when the node gives no `timeout_secs`.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    pub services: BTreeMap<String, ServiceSig>,
    pub transforms: BTreeMap<String, TransformSig>,
    /// The transforms that call the `vllm` service; a recipe using one must declare `models: vllm`.
    pub model_transforms: BTreeSet<String>,
    /// The services declared as contracts (their signatures are in `services` too).
    pub contracts: BTreeMap<String, Contract>,
    /// The ports that carry many values, by transform; a transform with an output here is a one-to-many step.
    pub many: BTreeMap<String, BTreeSet<String>>,
    /// The inputs a recipe may leave unwired, by transform.
    pub optional: BTreeMap<String, BTreeSet<String>>,
    /// The JSON Schema of a transform's params, for the transforms that declare one.
    pub options: BTreeMap<String, serde_json::Value>,
}
