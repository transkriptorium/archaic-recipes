//! A glue function is one plain Rust function in a crate of its own, used as a step of a recipe:
//!
//! ```ignore
//! archaic_glue::import_types!(schema = "params.schema.json"); // the type `Params`
//!
//! #[archaic_glue::function(name = "scale", output = "page")]
//! pub fn scale(page: Lines, params: &Params) -> Result<Lines, GlueError> { ... }
//! ```
//!
//! Its inputs are ports by their names, its output the port `output` (`out` without it), its version that of the crate. `params.schema.json` declares the
//! params: every call is held against it, and its `title` must be the name of the type. The attribute registers the function (`find`) and makes the type
//! `Scale`, by which a program can serve it. A host calls it in its own process or as a service; both go through the same bytes.
mod call;
mod error;
#[cfg(feature = "build")]
mod fingerprint;
mod openapi;

pub use archaic_glue_macros::function;
pub use error::GlueError;
#[cfg(feature = "build")]
pub use fingerprint::fingerprint;
pub use typify::import_types;

/// Inputs and params in, output or error out, all as JSON.
pub type CallJson = fn(inputs: &[u8], params: &[u8]) -> Result<Vec<u8>, GlueError>;

/// A registered function. Ports are a name and the type a recipe gives it (`archaic_ports::Port::KIND`).
pub struct GlueFn {
    pub name: &'static str,
    pub version: &'static str,
    /// The crate it is in.
    pub krate: &'static str,
    pub inputs: &'static [(&'static str, &'static str)],
    pub output: (&'static str, &'static str),
    /// `params.schema.json` as it is.
    pub params_schema: &'static str,
    /// Inputs as one JSON object by port, params as JSON (nothing is `{}`); gives one JSON object with the output port.
    pub call_json: CallJson,
    pub openapi: fn() -> serde_json::Value,
}

/// Every function linked into this program. The linker drops a crate that nothing names: the program needs a `use glue_x as _;` for each.
#[linkme::distributed_slice]
pub static REGISTRY: [GlueFn];

pub fn registry() -> &'static [GlueFn] {
    &REGISTRY
}

pub fn find(name: &str, version: &str) -> Option<&'static GlueFn> {
    let is = |f: &&GlueFn| f.name == name && f.version == version;
    registry().iter().find(is)
}

/// The type `#[function]` makes for each function.
pub trait Function: 'static {
    const ENTRY: &'static GlueFn;
}

/// For the code the attribute writes.
#[doc(hidden)]
pub mod __private {
    pub use crate::call::{ParamsCheck, call};
    pub use crate::openapi::openapi;
    pub use archaic_ports::Port;
    pub use std::vec::Vec;
    pub use {linkme, schemars, serde};
}
