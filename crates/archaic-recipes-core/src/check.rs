use crate::ports::{Catalogue, PortType};
use crate::recipe::{Each, Node, NodeKind, PortDecl, Recipe};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    UnknownService(String),
    /// A service node with no `path`, calling a service that declares none.
    NoPath(String),
    UnknownTransform(String),
    UnwiredInput {
        node: String,
        port: String,
    },
    DanglingWire {
        node: String,
        wire: String,
    },
    TypeMismatch {
        node: String,
        port: String,
        expected: PortType,
        found: PortType,
    },
    UnknownPort {
        node: String,
        port: String,
    },
    Cycle,
    DuplicateNode(String),
    /// A node naming a model (`model:`, else `vllm` for a model-calling transform) the recipe's `models:` lacks.
    UndeclaredModel(String),
    /// A recipe output of a type that only flows between nodes.
    NotAnOutput {
        output: String,
        why: &'static str,
    },
    /// A `uses` entry that is not one of the catalogue's contract services.
    UnknownUses {
        node: String,
        service: String,
    },
    /// A misused `each`, `select` or `window`.
    PerUnit {
        node: String,
        why: &'static str,
    },
    /// A contract service the transform set declares wrongly: `field` is `name` or `inputs`.
    BadContract {
        service: String,
        field: &'static str,
        why: &'static str,
    },
}

/// What is wrong with a contract declaration, as (field, why).
fn contract_problem(
    name: &str,
    k: &crate::ports::Contract,
) -> Option<(&'static str, &'static str)> {
    use crate::ports::Request;
    let images = k.inputs.values().filter(|t| **t == PortType::Image).count();
    if name == "layout" || name == "pero" {
        return Some(("name", "layout and pero are the engine's own services"));
    }
    match k.request {
        Request::Image if images != 1 || k.inputs.len() != 1 => {
            Some(("inputs", "`request: image` takes exactly one image input"))
        }
        Request::Json if images > 0 || k.inputs.values().any(|t| *t == PortType::Pool) => {
            Some(("inputs", "`request: json` takes no image or pool input"))
        }
        _ => None,
    }
}

/// Nodes in an order where every node follows the nodes it reads from.
#[derive(Debug, Clone)]
pub struct Plan {
    pub nodes: Vec<Node>,
    /// The recipe's declared outputs; the executor writes exactly these wires.
    pub outputs: Vec<PortDecl>,
    /// The recipe's declared models; a node's calls send `models.<its model>.model`.
    pub models: BTreeMap<String, crate::recipe::ModelReq>,
}

/// Type of what a wire points at, plus the node it comes from (None for recipe inputs).
fn resolve<'a>(r: &'a Recipe, wire: &str) -> Option<(PortType, Option<&'a str>)> {
    let (head, port) = wire.split_once('.')?;
    if head == "input" {
        let d = r.inputs.iter().find(|d| d.name == port)?;
        return Some((d.ty, None));
    }
    let n = r.nodes.iter().find(|n| n.id == head)?;
    Some((*n.outputs.get(port)?, Some(n.id.as_str())))
}

pub fn check(r: &Recipe, cat: &Catalogue) -> Result<Plan, Vec<CheckError>> {
    let mut errs: Vec<CheckError> = cat
        .contracts
        .iter()
        .filter_map(|(name, k)| {
            let (field, why) = contract_problem(name, k)?;
            Some(CheckError::BadContract {
                service: name.clone(),
                field,
                why,
            })
        })
        .collect();
    let mut deps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    let mut seen = BTreeSet::new();
    for n in &r.nodes {
        if !seen.insert(n.id.as_str()) {
            errs.push(CheckError::DuplicateNode(n.id.clone()));
        }
        let sig = match &n.kind {
            NodeKind::Service { service, .. } => cat.services.get(service).or_else(|| {
                errs.push(CheckError::UnknownService(service.clone()));
                None
            }),
            NodeKind::Transform { name } => cat.transforms.get(name).or_else(|| {
                errs.push(CheckError::UnknownTransform(name.clone()));
                None
            }),
        };
        if matches!(&n.kind, NodeKind::Service { service, path } if path.is_empty() && cat.services.contains_key(service) && !cat.contracts.contains_key(service))
        {
            errs.push(CheckError::NoPath(n.id.clone()));
        }
        let model = n.model.as_deref().or(
            matches!(&n.kind, NodeKind::Transform { name } if cat.model_transforms.contains(name))
                .then_some("vllm"),
        );
        if model.is_some_and(|m| !r.models.contains_key(m)) {
            errs.push(CheckError::UndeclaredModel(n.id.clone()));
        }
        for s in n.uses.iter().filter(|s| !cat.contracts.contains_key(*s)) {
            errs.push(CheckError::UnknownUses {
                node: n.id.clone(),
                service: s.clone(),
            });
        }
        for port in n.optional.iter().filter(|p| !n.outputs.contains_key(*p)) {
            errs.push(CheckError::UnknownPort {
                node: n.id.clone(),
                port: port.clone(),
            });
        }
        if let Some(sig) = sig {
            for (port, &found) in &n.outputs {
                match sig.outputs.get(port) {
                    None => errs.push(CheckError::UnknownPort {
                        node: n.id.clone(),
                        port: port.clone(),
                    }),
                    Some(&expected) if expected != found => errs.push(CheckError::TypeMismatch {
                        node: n.id.clone(),
                        port: port.clone(),
                        expected,
                        found,
                    }),
                    _ => {}
                }
            }
            for port in n.inputs.keys().filter(|p| !sig.inputs.contains_key(*p)) {
                errs.push(CheckError::UnknownPort {
                    node: n.id.clone(),
                    port: port.clone(),
                });
            }
        }
        let per_unit = |why| CheckError::PerUnit {
            node: n.id.clone(),
            why,
        };
        if n.each.is_some() {
            // the pool the units are cut from is the one input of type pool, and it is `page`; any others are shared with every unit
            let pools: Vec<&String> = n
                .inputs
                .iter()
                .filter(|(_, w)| resolve(r, &w.from).is_some_and(|(t, _)| t == PortType::Pool))
                .map(|(p, _)| p)
                .collect();
            let pool_in = pools == ["page"];
            if !matches!(n.kind, NodeKind::Transform { .. })
                || !pool_in
                || n.outputs != BTreeMap::from([("page".to_string(), PortType::Pool)])
            {
                errs.push(per_unit(
                    "an `each` node is a transform with one input `page: pool`, plus any others shared with every unit, and one output `page: pool`",
                ));
            }
        } else if n.select.is_some() {
            errs.push(per_unit("`select` needs `each`"));
        }
        if n.window > 0 && n.each != Some(Each::Line) {
            errs.push(per_unit("`window` needs `each: line`"));
        } else if n.window > 0 {
            let from_each_line = n
                .inputs
                .get("page")
                .and_then(|w| resolve(r, &w.from))
                .and_then(|(_, from)| r.nodes.iter().find(|m| Some(m.id.as_str()) == from))
                .is_some_and(|m| m.each == Some(Each::Line));
            if !from_each_line {
                errs.push(per_unit(
                    "`window` needs an input from an `each: line` node",
                ));
            }
        }
        let d = deps.entry(n.id.as_str()).or_default();
        for (port, wire) in &n.inputs {
            let Some((found, from)) = resolve(r, &wire.from) else {
                errs.push(CheckError::DanglingWire {
                    node: n.id.clone(),
                    wire: wire.from.clone(),
                });
                continue;
            };
            d.extend(from);
            if let Some(&expected) = sig.and_then(|s| s.inputs.get(port))
                && expected != found
            {
                errs.push(CheckError::TypeMismatch {
                    node: n.id.clone(),
                    port: port.clone(),
                    expected,
                    found,
                });
            }
        }
        for port in sig.iter().flat_map(|s| s.inputs.keys()) {
            if !n.inputs.contains_key(port) {
                errs.push(CheckError::UnwiredInput {
                    node: n.id.clone(),
                    port: port.clone(),
                });
            }
        }
    }

    for o in &r.outputs {
        if o.ty == PortType::Pool {
            errs.push(CheckError::NotAnOutput {
                output: o.name.clone(),
                why: "pool is an internal wire, not an output",
            });
            continue;
        }
        let Some(w) = &o.wire else {
            errs.push(CheckError::UnwiredInput {
                node: "output".into(),
                port: o.name.clone(),
            });
            continue;
        };
        match resolve(r, &w.from) {
            None => errs.push(CheckError::DanglingWire {
                node: "output".into(),
                wire: w.from.clone(),
            }),
            Some((found, _)) if found != o.ty => errs.push(CheckError::TypeMismatch {
                node: "output".into(),
                port: o.name.clone(),
                expected: o.ty,
                found,
            }),
            _ => {}
        }
    }

    // Kahn's algorithm; whatever never becomes ready is on or behind a cycle.
    let mut order: Vec<&str> = Vec::new();
    while order.len() < deps.len() {
        let ready: Vec<&str> = deps
            .iter()
            .filter(|(id, d)| !order.contains(id) && d.iter().all(|x| order.contains(x)))
            .map(|(id, _)| *id)
            .collect();
        if ready.is_empty() {
            errs.push(CheckError::Cycle);
            break;
        }
        order.extend(ready);
    }

    if !errs.is_empty() {
        return Err(errs);
    }
    let nodes = order
        .iter()
        .map(|id| r.nodes.iter().find(|n| n.id == *id).unwrap().clone())
        .collect();
    Ok(Plan {
        nodes,
        outputs: r.outputs.clone(),
        models: r.models.clone(),
    })
}
