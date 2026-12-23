//! What a program that draws a recipe has to ask: which source fits an input, which step gives a type, and which one turns one type into another. The answers
//! are `check`'s own; nothing here knows a rule.
use crate::check::{CheckError, check, type_of};
use crate::ports::{Catalogue, PortType, ServiceSig};
use crate::recipe::{Node, NodeKind, Recipe, Wire};
use std::collections::BTreeMap;

/// A step that a recipe could have, with its ports.
#[derive(Debug, Clone)]
pub struct StepType<'a> {
    /// A service, else a transform.
    pub service: bool,
    pub name: &'a str,
    pub sig: &'a ServiceSig,
}

/// A wire of the recipe, and what connecting an input to it would bring about: with no problems it fits.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub wire: String,
    pub problems: Vec<CheckError>,
}

/// A step that would make what an input needs out of what a wire carries.
#[derive(Debug, Clone, PartialEq)]
pub struct Between<'a> {
    pub service: bool,
    pub name: &'a str,
    /// Its output for the input that asked.
    pub output: String,
    /// The source of each of its inputs: the wire itself, and for the others the only one that fits. None: there is no such one, someone has to choose.
    pub inputs: BTreeMap<String, Option<String>>,
}

fn steps(cat: &Catalogue) -> impl Iterator<Item = StepType<'_>> {
    let of = |service| move |(name, sig)| StepType { service, name, sig };
    let services = cat.services.iter().map(|(n, s)| (n.as_str(), s));
    let transforms = cat.transforms.iter().map(|(n, s)| (n.as_str(), s));
    services.map(of(true)).chain(transforms.map(of(false)))
}

/// The steps with an output of this type.
pub fn gives(cat: &Catalogue, ty: PortType) -> Vec<StepType<'_>> {
    let has = |s: &StepType| s.sig.outputs.values().any(|t| *t == ty);
    steps(cat).filter(has).collect()
}

/// The steps that take `from` and give `to`.
pub fn turns(cat: &Catalogue, from: PortType, to: PortType) -> Vec<StepType<'_>> {
    let takes = |s: &StepType| s.sig.inputs.values().any(|t| *t == from);
    gives(cat, to).into_iter().filter(takes).collect()
}

/// `cat` without the steps' options: no wire depends on them, and reading each step's schema again for every wire takes long.
fn for_wires(cat: &Catalogue) -> Catalogue {
    Catalogue {
        options: BTreeMap::new(),
        ..cat.clone()
    }
}

/// Every wire of the recipe that could go into input `port` of step `node`, its own outputs left out. Each is tried in the recipe, and `check` says what is wrong
/// then. What is wrong without any wire is not blamed on one.
pub fn sources(r: &Recipe, cat: &Catalogue, node: &str, port: &str) -> Vec<Source> {
    tried(r, &for_wires(cat), node, port)
}

fn tried(r: &Recipe, cat: &Catalogue, node: &str, port: &str) -> Vec<Source> {
    let mut with = r.clone();
    let Some(at) = with.nodes.iter().position(|n| n.id == node) else {
        return vec![];
    };
    with.nodes[at].inputs.remove(port);
    let wrong = |r: &Recipe| check(r, cat).err().unwrap_or_default();
    let without = wrong(&with);
    let inputs = r.inputs.iter().map(|d| format!("input.{}", d.name));
    let others = r.nodes.iter().filter(|n| n.id != node);
    let outputs = others.flat_map(|n| n.outputs.keys().map(move |p| format!("{}.{p}", n.id)));
    let all: Vec<Source> = inputs
        .chain(outputs)
        .map(|wire| {
            let from = wire.clone();
            with.nodes[at].inputs.insert(port.into(), Wire { from });
            let problems = wrong(&with);
            Source { wire, problems }
        })
        .collect();
    // a rule of this very step, such as `window`, is broken without any wire too: it is a wire's fault when another one keeps it
    let kept_by_another = |e: &CheckError| {
        matches!(e, CheckError::PerUnit { node: n, .. } if n == node)
            && all.iter().any(|s| !s.problems.contains(e))
    };
    let mut common = without;
    common.retain(|e| !kept_by_another(e));
    all.into_iter()
        .map(|mut s| {
            s.problems.retain(|e| !common.contains(e));
            s
        })
        .collect()
}

/// The steps that could stand between `wire` and input `port` of step `node`.
pub fn between<'a>(
    r: &Recipe,
    cat: &'a Catalogue,
    wire: &str,
    node: &str,
    port: &str,
) -> Vec<Between<'a>> {
    let to = r.nodes.iter().find(|n| n.id == node).and_then(|n| {
        let sig = match &n.kind {
            NodeKind::Service { service, .. } => cat.services.get(service),
            NodeKind::Transform { name } => cat.transforms.get(name),
        };
        sig?.inputs.get(port).copied()
    });
    let (Some(from), Some(to)) = (type_of(r, wire), to) else {
        return vec![];
    };
    // a name no step of the recipe has
    let mut id = String::from("between");
    while r.nodes.iter().any(|n| n.id == id) {
        id.push('_');
    }
    let light = for_wires(cat);
    let fits = |r: &Recipe, node: &str, port: &str| -> Vec<String> {
        let all = tried(r, &light, node, port).into_iter();
        all.filter(|s| s.problems.is_empty())
            .map(|s| s.wire)
            .collect()
    };
    let mut out = vec![];
    for step in turns(cat, from, to) {
        let of = |ports: &BTreeMap<String, PortType>, ty| {
            let port = ports.iter().find(|(_, t)| **t == ty);
            port.map(|(p, _)| p.clone())
        };
        let (Some(takes), Some(output)) = (of(&step.sig.inputs, from), of(&step.sig.outputs, to))
        else {
            continue;
        };
        let mut with = r.clone();
        with.nodes.push(new_node(&id, &step, &takes, wire));
        // the input that asked reads the new step: a circle through it shows now
        if let Some(n) = with.nodes.iter_mut().find(|n| n.id == node) {
            let from = format!("{id}.{output}");
            n.inputs.insert(port.into(), Wire { from });
        }
        if !fits(&with, &id, &takes).iter().any(|w| w == wire) {
            continue;
        }
        let mut inputs = BTreeMap::new();
        for p in step.sig.inputs.keys() {
            let only = match *p == takes {
                true => Some(wire.to_owned()),
                false => Some(fits(&with, &id, p))
                    .filter(|all| all.len() == 1)
                    .and_then(|mut all| all.pop()),
            };
            inputs.insert(p.clone(), only);
        }
        out.push(Between {
            service: step.service,
            name: step.name,
            output,
            inputs,
        });
    }
    out
}

fn new_node(id: &str, step: &StepType, takes: &str, wire: &str) -> Node {
    let kind = match step.service {
        true => NodeKind::Service {
            service: step.name.into(),
            path: "/".into(),
        },
        false => NodeKind::Transform {
            name: step.name.into(),
        },
    };
    let from = wire.to_owned();
    Node {
        id: id.into(),
        title: None,
        doc: None,
        stage: None,
        kind,
        inputs: [(takes.to_owned(), Wire { from })].into(),
        outputs: step.sig.outputs.clone(),
        concurrency: 1,
        retries: 0,
        model: None,
        timeout_secs: None,
        params: serde_json::Value::Null,
        headers: BTreeMap::new(),
        headers_when: BTreeMap::new(),
        optional: vec![],
        when: None,
        each: None,
        select: None,
        window: 0,
        uses: vec![],
    }
}
