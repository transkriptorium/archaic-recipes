use crate::ports::{Catalogue, PortType};
use crate::recipe::{Each, Node, NodeKind, PortDecl, Recipe};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    UnknownService(String),
    /// A service node with no `path`, calling a service that declares none.
    NoPath(String),
    UnknownTransform(String),
    /// An output of a type nobody says how to show, in a recipe that is to give the page after each step.
    NoState {
        node: String,
        port: String,
        ty: crate::PortType,
    },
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
    /// A step that is a recipe, in a recipe that `Recipe::compose` has not put together.
    NotComposed(String),
    /// A node naming a model (`model:`, else `vllm` for a model-calling transform) the recipe's `models:` lacks.
    UndeclaredModel(String),
    /// A node naming a `models:` entry that is served by another service than the one the node calls.
    ModelService {
        node: String,
        model: String,
        why: &'static str,
    },
    /// A `models:` entry with the name of another service: its server would be looked up as that service's.
    ModelName(String),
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
    /// A contract service the transform set declares wrongly: `field` is `name`, `inputs` or `outputs`.
    BadContract {
        service: String,
        field: &'static str,
        why: &'static str,
    },
    /// A misused port that carries many; `node` is `output` for a recipe output.
    Many {
        node: String,
        port: String,
        why: &'static str,
    },
    /// A node's `params` break its transform's options at `path` (a JSON pointer).
    BadParams {
        node: String,
        path: String,
        why: String,
    },
    /// An empty text, one without a language, or a bad language code; `at` says whose it is, as in "node `cut`, title".
    BadText {
        at: String,
        why: String,
    },
    /// A node in a stage that `stages:` does not declare.
    UnknownStage {
        node: String,
        stage: String,
    },
    DuplicateStage(String),
    /// A parameter's `when` that uses an unknown parameter or itself, or is no condition.
    BadParamWhen {
        param: String,
        why: String,
    },
    /// A model in `service_models:` with neither a name nor a title, with an empty one, or with a `when` that uses an unknown parameter or is no condition.
    BadServiceModel {
        service: String,
        why: String,
    },
    /// Words in `types:` for a type that does not exist.
    UnknownType(String),
    /// A title for a value that is not one of the parameter's `values`.
    UnknownValue {
        param: String,
        value: String,
    },
}

const ONLY_FILES: &str =
    "this wire or port carries many values; only a recipe output of type `files` takes them yet";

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
    if k.outputs
        .values()
        .any(|t| matches!(t, PortType::Files | PortType::File))
    {
        return Some(("outputs", "a service returns no file and no files"));
    }
    // the settings go under this name (a part of the form, the header `X-Params`): an input of the same name would be taken for them
    if k.inputs.contains_key("params") {
        return Some((
            "inputs",
            "an input called `params` clashes with the settings, which go under that name",
        ));
    }
    match k.request {
        Request::Image if images != 1 || k.inputs.len() != 1 => {
            Some(("inputs", "`request: image` takes exactly one image input"))
        }
        Request::Json if images > 0 || k.inputs.values().any(|t| matches!(t, PortType::Pool)) => {
            Some(("inputs", "`request: json` takes no image or pool input"))
        }
        Request::Multipart if k.inputs.values().any(|t| matches!(t, PortType::Pool)) => {
            Some(("inputs", "`request: multipart` takes no pool input"))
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

/// The type of what a wire carries.
pub(crate) fn type_of(r: &Recipe, wire: &str) -> Option<PortType> {
    resolve(r, wire).map(|(t, _)| t)
}

/// Whether transform `n` carries many on its port `port`.
fn is_many(cat: &Catalogue, n: &Node, port: &str) -> bool {
    matches!(&n.kind, NodeKind::Transform { name } if cat.many.get(name).is_some_and(|p| p.contains(port)))
}

/// Whether a node or a recipe output reads this wire.
fn is_read(r: &Recipe, wire: &str) -> bool {
    r.nodes
        .iter()
        .flat_map(|n| n.inputs.values())
        .chain(r.outputs.iter().filter_map(|o| o.wire.as_ref()))
        .any(|w| w.from == wire)
}

/// Whether what a wire points at is many values.
fn carries_many(r: &Recipe, cat: &Catalogue, wire: &str) -> bool {
    wire.split_once('.')
        .is_some_and(|(id, port)| r.nodes.iter().any(|n| n.id == id && is_many(cat, n, port)))
}

/// A node's `params` against its transform's options, if it declares them; nothing is checked while a `${params.}` is not resolved.
fn params_problem(n: &Node, cat: &Catalogue) -> Option<CheckError> {
    let NodeKind::Transform { name } = &n.kind else {
        return None;
    };
    let schema = cat.options.get(name)?;
    let mut params = n.params.clone();
    if params.is_null() {
        params = serde_json::json!({});
    }
    if params.to_string().contains("${params.") {
        return None;
    }
    // the engine's own param: it takes `priority` out before a model transform reads the rest
    if cat.model_transforms.contains(name)
        && let Some(p) = params.as_object_mut().and_then(|m| m.remove("priority"))
        && p.as_i64().is_none()
    {
        return Some(CheckError::BadParams {
            node: n.id.clone(),
            path: "/priority".into(),
            why: format!("{p} is not a whole number"),
        });
    }
    let (path, why) = crate::params::schema_error(schema, &params)?;
    Some(CheckError::BadParams {
        node: n.id.clone(),
        path,
        why,
    })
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

    for d in r.inputs.iter().filter(|d| d.ty == PortType::Files) {
        errs.push(CheckError::UnknownPort {
            node: "input".into(),
            port: d.name.clone(),
        });
    }
    errs.extend(crate::words::problems(r));
    // a server is looked up by the entry's name, whether a step names the entry or not
    let misnamed = |key: &str, m: &crate::ModelReq| {
        cat.services.contains_key(key) && m.service.as_deref() != Some(key)
    };
    let wrong = r.models.iter().filter(|(k, m)| misnamed(k, m));
    errs.extend(wrong.map(|(k, _)| CheckError::ModelName(k.clone())));
    let mut one_to_many = false;
    let mut seen = BTreeSet::new();
    for n in &r.nodes {
        if ["input", "output"].contains(&n.id.as_str()) {
            errs.push(CheckError::BadText {
                at: format!("node `{}`, id", n.id),
                why: "this is what the recipe's own inputs and outputs are called".into(),
            });
        }
        // it stands in front of everything the step says, and in the names of its outputs
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if n.id.is_empty() || !n.id.chars().all(plain) {
            errs.push(CheckError::BadText {
                at: format!("node `{}`, id", n.id),
                why: "an id has letters without accents, digits, `-` and `_`".into(),
            });
        }
        for (field, words) in [("gives", &n.gives), ("needs", &n.needs)] {
            let word = |w: &str| {
                w.starts_with(|c: char| c.is_ascii_lowercase())
                    && w.chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            };
            if let Some(bad) = words.iter().find(|w| !word(w)) {
                errs.push(CheckError::BadText {
                    at: format!("node `{}`, {field}", n.id),
                    why: format!("`{bad}` is not a word: lower-case letters, digits and `_`, beginning with a letter"),
                });
            }
        }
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
            NodeKind::Recipe { .. } => {
                errs.push(CheckError::NotComposed(n.id.clone()));
                None
            }
        };
        if matches!(&n.kind, NodeKind::Service { .. }) && n.inputs.contains_key("params") {
            errs.push(CheckError::BadText {
                at: format!("node `{}`, inputs", n.id),
                why: "an input called `params` clashes with the settings, which a service gets under that name".into(),
            });
        }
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
        if let Some((key, m)) = model.and_then(|k| r.models.get_key_value(k)) {
            let of = m.service.as_deref();
            let why = match &n.kind {
                // said above, once
                _ if misnamed(key, m) => None,
                NodeKind::Service { service, .. } if of != Some(service) => {
                    Some("the entry's `service` is not the one this step calls")
                }
                NodeKind::Transform { .. } if of.is_some_and(|s| s != "vllm") => Some(
                    "this step asks a model server, `vllm`, and the entry's `service` is another",
                ),
                _ => None,
            };
            errs.extend(why.map(|why| CheckError::ModelService {
                node: n.id.clone(),
                model: key.clone(),
                why,
            }));
        }
        // `layout` is no contract: a transform that calls it has its client from the engine, and names it for whoever reads the recipe
        for s in n
            .uses
            .iter()
            .filter(|s| !cat.contracts.contains_key(*s) && *s != "layout")
        {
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
                    _ if found == PortType::Files => errs.push(CheckError::UnknownPort {
                        node: n.id.clone(),
                        port: port.clone(),
                    }),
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
        errs.extend(params_problem(n, cat));
        let many = |port: &str, why| CheckError::Many {
            node: n.id.clone(),
            port: port.into(),
            why,
        };
        let makes_many = sig
            .iter()
            .flat_map(|s| s.outputs.keys())
            .find(|p| is_many(cat, n, p));
        if let Some(port) = makes_many {
            if sig.is_some_and(|s| s.outputs.len() != 1) {
                errs.push(many(port, "a one-to-many step has exactly one output"));
            }
            if matches!(&n.kind, NodeKind::Transform { name } if cat.model_transforms.contains(name))
            {
                // its tokens and `priority` are handled around `apply` only
                errs.push(many(
                    port,
                    "a one-to-many step cannot be a model transform yet",
                ));
            }
            if std::mem::replace(&mut one_to_many, true) {
                errs.push(many(port, "a recipe has at most one one-to-many step"));
            } else if !is_read(r, &format!("{}.{port}", n.id)) {
                // a reader other than a `files` output is refused where it reads
                errs.push(many(
                    port,
                    "no output lists what this step makes: add `{name: <name>, type: files, wire: <node>.<port>}` to the recipe's `outputs`",
                ));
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
            if carries_many(r, cat, &wire.from) || is_many(cat, n, port) {
                errs.push(many(port, ONLY_FILES));
            } else if makes_many.is_some() && from.is_some() {
                // what it needs must be known before the page starts
                errs.push(many(port, "a one-to-many step reads recipe inputs only"));
            }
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
        let without = match &n.kind {
            NodeKind::Transform { name } => cat.optional.get(name),
            NodeKind::Service { .. } | NodeKind::Recipe { .. } => None,
        };
        for port in sig.iter().flat_map(|s| s.inputs.keys()) {
            if !n.inputs.contains_key(port) && !without.is_some_and(|w| w.contains(port)) {
                errs.push(CheckError::UnwiredInput {
                    node: n.id.clone(),
                    port: port.clone(),
                });
            }
        }
    }

    for o in &r.outputs {
        // `Recipe::compose` takes these out; a program that only resolves would write them for every page
        if o.internal {
            errs.push(CheckError::NotAnOutput {
                output: o.name.clone(),
                why: "an internal output is for a recipe that composes this one: put the recipe together with `Recipe::compose` before `check`",
            });
            continue;
        }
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
        let is_many = carries_many(r, cat, &w.from);
        let many = |why| CheckError::Many {
            node: "output".into(),
            port: o.name.clone(),
            why,
        };
        match resolve(r, &w.from) {
            None => errs.push(CheckError::DanglingWire {
                node: "output".into(),
                wire: w.from.clone(),
            }),
            Some((found, _)) if o.ty == PortType::Files => {
                if !is_many || found != PortType::Image {
                    errs.push(many("a `files` output takes a wire of many `image`"));
                }
            }
            Some(_) if is_many => errs.push(many(ONLY_FILES)),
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
    let mut done: BTreeSet<&str> = BTreeSet::new();
    while order.len() < deps.len() {
        let ready: Vec<&str> = deps
            .iter()
            .filter(|(id, d)| !done.contains(*id) && d.iter().all(|x| done.contains(x)))
            .map(|(id, _)| *id)
            .collect();
        if ready.is_empty() {
            errs.push(CheckError::Cycle);
            break;
        }
        done.extend(&ready);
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
