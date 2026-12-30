//! A step whose output is given: it is not run, and what its output would have been comes from outside.
//!
//! `Recipe::given(&[(step, port)])` turns each named output into an input of the recipe, `given.<step>.<port>`, of the same type. Whatever read the output now reads the input, the
//! step is left out, and so is every step that only fed it (a step nobody reads any more calls no service and needs no model). The host puts a value in each of those inputs for each page,
//! as it does for any input; where the values come from is its business, and the engine knows nothing of it.
use crate::ports::PortType;
use crate::recipe::{PortDecl, Recipe, Wire};
use std::collections::BTreeSet;

/// Why a step's output cannot be given.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GivenError {
    #[error("no step called `{0}`")]
    UnknownNode(String),
    #[error("step `{node}` has no output `{port}`")]
    UnknownPort { node: String, port: String },
    /// A type that a recipe cannot take as an input: a pool of lines between steps, or the files of a page.
    #[error("the output `{port}` of step `{node}` is of a type that cannot be given")]
    WrongType { node: String, port: String },
    /// Another output of the step is read by a step that stays, so the step would have to run.
    #[error(
        "the output `{port}` of step `{node}` is read by a step that stays, and is not given: the step would have to run"
    )]
    StillRead { node: String, port: String },
    #[error("the recipe has an input called `{0}` already")]
    Taken(String),
}

/// The name of the input that stands for a given output.
#[must_use]
pub fn input_name(node: &str, port: &str) -> String {
    format!("given.{node}.{port}")
}

fn head(w: &Wire) -> Option<&str> {
    w.from.split_once('.').map(|(h, _)| h)
}

impl Recipe {
    /// The recipe with these outputs given (see the module). It is made for a resolved or composed recipe, whose steps have their final ids. With nothing given it is the recipe as it is.
    pub fn given(&self, given: &[(&str, &str)]) -> Result<Recipe, GivenError> {
        let mut r = self.clone();
        let mut want: Vec<(String, String)> = vec![];
        for (node, port) in given {
            let n = r
                .nodes
                .iter()
                .find(|n| n.id == *node)
                .ok_or_else(|| GivenError::UnknownNode((*node).to_owned()))?;
            let ty = *n
                .outputs
                .get(*port)
                .ok_or_else(|| GivenError::UnknownPort {
                    node: (*node).to_owned(),
                    port: (*port).to_owned(),
                })?;
            if matches!(ty, PortType::Pool | PortType::Files | PortType::File) {
                return Err(GivenError::WrongType {
                    node: (*node).to_owned(),
                    port: (*port).to_owned(),
                });
            }
            let pair = ((*node).to_owned(), (*port).to_owned());
            if !want.contains(&pair) {
                want.push(pair);
            }
        }
        if want.is_empty() {
            return Ok(r);
        }
        for (node, port) in &want {
            let name = input_name(node, port);
            if r.inputs.iter().any(|d| d.name == name) {
                return Err(GivenError::Taken(name));
            }
            let ty = r
                .nodes
                .iter()
                .find(|n| &n.id == node)
                .and_then(|n| n.outputs.get(port))
                .copied()
                .expect("checked above");
            r.inputs.push(PortDecl {
                name: name.clone(),
                title: None,
                ty,
                wire: None,
                internal: false,
            });
            let (from, to) = (format!("{node}.{port}"), format!("input.{name}"));
            for w in r
                .nodes
                .iter_mut()
                .flat_map(|n| n.inputs.values_mut())
                .chain(r.outputs.iter_mut().filter_map(|o| o.wire.as_mut()))
            {
                if w.from == from {
                    w.from = to.clone();
                }
            }
        }
        // a step whose outputs are all given, or whose other outputs nobody reads, is left out; a step that stays and still reads one of its outputs is an error
        let reads = |r: &Recipe, gone: &BTreeSet<String>| -> BTreeSet<String> {
            r.nodes
                .iter()
                .filter(|n| !gone.contains(&n.id))
                .flat_map(|n| n.inputs.values())
                .chain(r.outputs.iter().filter_map(|o| o.wire.as_ref()))
                .map(|w| w.from.clone())
                .collect()
        };
        let mut gone: BTreeSet<String> = want.iter().map(|(n, _)| n.clone()).collect();
        let read = reads(&r, &gone);
        for (node, _) in &want {
            let n = r
                .nodes
                .iter()
                .find(|n| &n.id == node)
                .expect("checked above");
            if let Some(port) = n
                .outputs
                .keys()
                .find(|p| read.contains(&format!("{node}.{p}")))
            {
                return Err(GivenError::StillRead {
                    node: node.clone(),
                    port: port.clone(),
                });
            }
        }
        // what fed a step that is gone, and nothing else reads, is gone with it
        let mut feeders: BTreeSet<String> = r
            .nodes
            .iter()
            .filter(|n| gone.contains(&n.id))
            .flat_map(|n| n.inputs.values())
            .filter_map(head)
            .filter(|h| *h != "input")
            .map(str::to_owned)
            .collect();
        loop {
            let read = reads(&r, &gone);
            let next: Vec<String> = feeders
                .iter()
                .filter(|f| !gone.contains(*f))
                .filter(|f| {
                    r.nodes.iter().find(|n| &n.id == *f).is_some_and(|n| {
                        !n.outputs.keys().any(|p| read.contains(&format!("{f}.{p}")))
                    })
                })
                .cloned()
                .collect();
            if next.is_empty() {
                break;
            }
            for f in next {
                if let Some(n) = r.nodes.iter().find(|n| n.id == f) {
                    feeders.extend(
                        n.inputs
                            .values()
                            .filter_map(head)
                            .filter(|h| *h != "input")
                            .map(str::to_owned),
                    );
                }
                gone.insert(f);
            }
        }
        r.nodes.retain(|n| !gone.contains(&n.id));
        Ok(r)
    }
}
