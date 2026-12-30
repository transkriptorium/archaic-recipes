//! What a program that draws a recipe has to ask: which source fits an input, which step gives a type, and which one turns one type into another. The answers
//! are `check`'s own; nothing here knows a rule.
use crate::check::{CheckError, check, type_of};
use crate::params::{ParamError, RunParams};
use crate::ports::{Catalogue, PortType, ServiceSig};
use crate::recipe::{Each, Node, NodeKind, Recipe, Wire};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A step that a recipe could have, with its ports.
#[derive(Debug, Clone)]
pub struct StepType<'a> {
    /// A service, else a transform.
    pub service: bool,
    pub name: &'a str,
    pub sig: &'a ServiceSig,
}

/// A wire of the recipe, and what connecting an input to it would bring about.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub wire: String,
    pub problems: Vec<CheckError>,
    /// What comes up only with the default settings, when they switch a step off and it passes on what it reads.
    pub by_default: Vec<ByDefault>,
}

impl Source {
    pub fn fits(&self) -> bool {
        self.problems.is_empty() && self.by_default.is_empty()
    }
}

/// What is wrong with a recipe once its default settings are filled in.
#[derive(Debug, Clone, PartialEq)]
pub enum ByDefault {
    /// They can't be: a step that is off has nothing to pass on, for one.
    Params(ParamError),
    /// Of the recipe without the steps that are off.
    Check(CheckError),
}

fn by_default(r: &Recipe, cat: &Catalogue) -> Vec<ByDefault> {
    match r.resolve_all(&RunParams::default()) {
        Err(all) => all.into_iter().map(ByDefault::Params).collect(),
        Ok(r) => {
            let all = check(&r, cat).err().unwrap_or_default();
            all.into_iter().map(ByDefault::Check).collect()
        }
    }
}

/// A step that would make what an input needs out of what a wire carries.
#[derive(Debug, Clone, PartialEq)]
pub struct Between<'a> {
    pub service: bool,
    pub name: &'a str,
    /// Its output for the input that asked.
    pub output: String,
    pub inputs: BTreeMap<String, Feed>,
    /// The options it can't do without: somebody has to give them.
    pub needs: Vec<String>,
}

/// What an input of a step between gets.
#[derive(Debug, Clone, PartialEq)]
pub struct Feed {
    /// The wire that was asked for, or the only one that fits. None: someone has to choose, `fit` says out of how many.
    pub wire: Option<String>,
    /// How many wires of the recipe fit. 0: nothing in it gives this yet.
    pub fit: usize,
    /// It may stay unwired. Only the wire that was asked for goes into such an input: whether the step is to have more is for a person to say.
    pub optional: bool,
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

/// `cat` with nothing that no wire depends on: reading each step's options again for every wire takes long.
fn for_wires(cat: &Catalogue) -> Catalogue {
    Catalogue {
        options: BTreeMap::new(),
        ..cat.clone()
    }
}

/// Every wire of the recipe that could go into input `port` of step `node`, its own outputs left out. Each is tried, and `check` says what is wrong then. What is
/// wrong without any wire, or would be with the best of wires, is not blamed on one.
pub fn sources(r: &Recipe, cat: &Catalogue, node: &str, port: &str) -> Vec<Source> {
    tried(r, &for_wires(cat), node, port)
}

fn step_of(wire: &str) -> &str {
    wire.split_once('.').map_or(wire, |(step, _)| step)
}

/// The steps that read from `node`, over others too, and `node` itself.
fn behind<'a>(r: &'a Recipe, node: &'a str) -> HashSet<&'a str> {
    let mut readers: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in &r.nodes {
        for w in n.inputs.values() {
            readers.entry(step_of(&w.from)).or_default().push(&n.id);
        }
    }
    let (mut all, mut next) = (HashSet::from([node]), vec![node]);
    while let Some(n) = next.pop() {
        for reader in readers.get(n).into_iter().flatten() {
            if all.insert(reader) {
                next.push(reader);
            }
        }
    }
    all
}

/// What `check` says about a step depends on the step and on those it reads from. So each wire is tried in a recipe of these alone, however long the whole one is.
/// Only a circle can run through the rest, and that is asked of the whole.
fn tried(r: &Recipe, cat: &Catalogue, node: &str, port: &str) -> Vec<Source> {
    let Some(me) = r.nodes.iter().find(|n| n.id == node) else {
        return vec![];
    };
    let mut me = me.clone();
    me.inputs.remove(port);
    let reads: HashSet<&str> = me.inputs.values().map(|w| step_of(&w.from)).collect();
    let near = r.nodes.iter().filter(|n| reads.contains(n.id.as_str()));
    let near: Vec<Node> = near.filter(|n| n.id != node).map(alone).collect();
    // copied once and without its steps: a long recipe has hundreds of wires to try
    let mut bare = r.clone();
    bare.nodes.clear();
    bare.outputs.clear();
    bare.params.clear();
    bare.stages.clear();
    bare.service_models.clear();
    bare.types.clear();
    let small = |wire: Option<&str>, more: Option<Node>| {
        let mut me = me.clone();
        if let Some(from) = wire.map(str::to_owned) {
            me.inputs.insert(port.into(), Wire { from });
        }
        let more = more.filter(|m| near.iter().all(|n| n.id != m.id));
        let nodes = near.iter().cloned().chain(more).chain([me]).collect();
        let small = Recipe {
            nodes,
            ..bare.clone()
        };
        let errs = check(&small, cat).err().unwrap_or_default();
        let errs = errs.into_iter().filter(|e| of(e, node));
        errs.collect::<Vec<CheckError>>()
    };
    let without = small(None, None);
    // a rule of this very step, such as `window`, is broken without a wire: it is a wire's fault when a step that runs line by line would keep it
    let best = ideal(cat, &me, port).map(|(wire, n)| small(Some(&wire), Some(n)));
    let not_the_wires = |e: &CheckError| {
        without.contains(e)
            && !(matches!(e, CheckError::PerUnit { .. })
                && best.as_ref().is_some_and(|b| !b.contains(e)))
    };
    let behind = behind(r, node);
    // only a step that can be off changes what its readers get, or this one when it is off itself
    let can_be_off = |n: &Node| n.when.is_some();
    let mut with = r.clone();
    let at = r
        .nodes
        .iter()
        .position(|n| n.id == node)
        .expect("just found");
    let mut before = None;
    let mut switched = |wire: &str| {
        with.nodes[at].inputs.remove(port);
        let before = before.get_or_insert_with(|| by_default(&with, cat));
        let from = wire.to_owned();
        with.nodes[at].inputs.insert(port.into(), Wire { from });
        let mut new = by_default(&with, cat);
        new.retain(|e| !before.contains(e));
        new
    };
    let mut known: HashMap<String, Vec<ByDefault>> = HashMap::new();
    let mut try_one = |wire: String, from: Option<&Node>| {
        let mut problems = small(Some(&wire), from.map(alone));
        problems.retain(|e| !not_the_wires(e));
        if from.is_some_and(|n| behind.contains(n.id.as_str())) {
            problems.push(CheckError::Cycle);
        }
        let asks = problems.is_empty() && (can_be_off(&me) || from.is_some_and(can_be_off));
        // when this step is off, its readers get the wire: for them two steps that are on, of one kind, are the same
        let kind = from.filter(|n| !can_be_off(n)).map(|n| {
            let port = wire.split_once('.').map_or("", |(_, port)| port);
            format!(
                "{:?} {:?} {} {port} {:?}",
                n.kind,
                n.each,
                n.window,
                n.outputs.get(port)
            )
        });
        let by_default = match kind {
            _ if !asks => vec![],
            None => switched(&wire),
            Some(kind) => known.entry(kind).or_insert_with(|| switched(&wire)).clone(),
        };
        Source {
            wire,
            problems,
            by_default,
        }
    };
    let inputs = r.inputs.iter().map(|d| (format!("input.{}", d.name), None));
    let others = r.nodes.iter().filter(|n| n.id != node);
    let outputs = others.flat_map(|n| {
        let wires = n.outputs.keys().map(move |p| format!("{}.{p}", n.id));
        wires.map(move |w| (w, Some(n)))
    });
    inputs.chain(outputs).map(|(w, n)| try_one(w, n)).collect()
}

/// A step without what it reads: enough for whoever reads from it.
fn alone(n: &Node) -> Node {
    Node {
        inputs: BTreeMap::new(),
        ..n.clone()
    }
}

/// Whether an error is about this step.
fn of(e: &CheckError, node: &str) -> bool {
    match e {
        CheckError::DanglingWire { node: n, .. }
        | CheckError::TypeMismatch { node: n, .. }
        | CheckError::PerUnit { node: n, .. }
        | CheckError::Many { node: n, .. } => n == node,
        // without a wire none of the others comes or goes
        _ => false,
    }
}

/// A step made up for the purpose, with the best there could be for this input: of its type, and made line by line.
fn ideal(cat: &Catalogue, me: &Node, port: &str) -> Option<(String, Node)> {
    let ty = sig_of(cat, me)?.inputs.get(port)?;
    let sig = ServiceSig {
        inputs: BTreeMap::new(),
        outputs: [("best".to_owned(), *ty)].into(),
    };
    let step = StepType {
        service: false,
        name: "",
        sig: &sig,
    };
    let mut n = new_node("", &step);
    n.each = Some(Each::Line);
    Some((".best".into(), n))
}

fn sig_of<'a>(cat: &'a Catalogue, n: &Node) -> Option<&'a ServiceSig> {
    match &n.kind {
        NodeKind::Service { service, .. } => cat.services.get(service),
        NodeKind::Transform { name } => cat.transforms.get(name),
        NodeKind::Recipe { .. } => None,
    }
}

/// Of the inputs of a step that take type `ty`, the one that takes `wire`: the one called as the wire's own port (`find-blocks.regions` goes into
/// `regions`, not into another input of the same type), else the first; one that may stay empty comes last.
pub fn input_for(
    ports: &BTreeMap<String, PortType>,
    ty: PortType,
    wire: &str,
    optional: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let port = wire.split_once('.').map_or("", |(_, port)| port);
    let of_type = ports.iter().filter(|(_, t)| **t == ty);
    let (p, _) = of_type.min_by_key(|(p, _)| (optional(p), p.as_str() != port))?;
    Some(p.clone())
}

/// What the wires that fit an input come to: the wire it is connected to by itself, and how many wires there were to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub wire: Option<String>,
    pub fit: usize,
    /// It was told apart by name (or by being the newest state of one), where the type alone left more than one.
    pub named: bool,
}

fn port_of(wire: &str) -> &str {
    wire.split_once('.').map_or("", |(_, port)| port)
}

/// Which wire an input of step `me` is connected to by itself, of `fit`, the wires that fit it. `others` are the names of the step's other inputs.
///
/// A wire that is called as another input of the step is called is kept for that input (unless it is all there is). When the type leaves one wire, it is that. When it leaves
/// more, of those called as the input is called an older state of a thing is left out (a step that takes a wire and gives it on under the same name and type, such as `read` taking `page` and
/// giving `page`, makes what it took an older state when its own output is one of the wires), and when one is left, it is that one. Of page documents (`tsdo`) only. It goes by who takes what, not by where the steps stand in the list: two pages that do not come from each other
/// stay both, and nothing is guessed.
pub fn pick(r: &Recipe, port: &str, fit: Vec<String>, others: &[&str]) -> Pick {
    // not when that leaves nothing: a wire may be read by two inputs of a step, and the only one there is goes to both
    let apart: Vec<String> = fit
        .iter()
        .filter(|w| !others.contains(&port_of(w)))
        .cloned()
        .collect();
    let fit = if apart.is_empty() { fit } else { apart };
    let n = fit.len();
    if let [only] = &fit[..] {
        return Pick {
            wire: Some(only.clone()),
            fit: n,
            named: false,
        };
    }
    let ty = |wire: &str| {
        let (step, p) = wire.split_once('.')?;
        r.nodes
            .iter()
            .find(|n| n.id == step)?
            .outputs
            .get(p)
            .copied()
    };
    // only among the wires called as the input is called, and only when there is more than one of them to tell apart
    let called: Vec<&String> = fit.iter().filter(|w| port_of(w) == port).collect();
    // of our page documents only: of an image or a reading a later step makes another one, not a newer state of it
    if called.len() < 2 || called.iter().any(|w| ty(w) != Some(PortType::Tsdo)) {
        return Pick {
            wire: None,
            fit: n,
            named: false,
        };
    }
    // `old` is an older state of `new` when the step of `new` takes `old` and both are of one type
    let older = |old: &str, new: &str| {
        let step = new.split_once('.').map_or("", |(s, _)| s);
        let takes = |n: &Node| n.id == step && n.inputs.values().any(|w| w.from == old);
        old != new && ty(old) == ty(new) && r.nodes.iter().any(takes)
    };
    let newest: Vec<&String> = called
        .iter()
        .copied()
        .filter(|old| !called.iter().any(|new| older(old, new)))
        .collect();
    let wire = match &newest[..] {
        [only] => Some((*only).clone()),
        _ => None,
    };
    Pick {
        named: wire.is_some(),
        wire,
        fit: n,
    }
}

/// When two inputs of a step were both connected by name to one wire, neither is: that is for the person to say.
pub fn apart(inputs: &mut BTreeMap<String, Pick>) {
    let mut users: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (p, pick) in inputs.iter().filter(|(_, p)| p.named) {
        users
            .entry(pick.wire.clone().unwrap_or_default())
            .or_default()
            .push(p.clone());
    }
    for p in users.into_values().filter(|u| u.len() > 1).flatten() {
        if let Some(pick) = inputs.get_mut(&p) {
            pick.wire = None;
        }
    }
}

/// The steps that could stand between `wire` and input `port` of step `node`. With one of them there, `check` finds nothing new but the inputs that are left to choose.
pub fn between<'a>(
    r: &Recipe,
    cat: &'a Catalogue,
    wire: &str,
    node: &str,
    port: &str,
) -> Vec<Between<'a>> {
    between_while(r, cat, wire, node, port, &mut || true).0
}

/// `between`, for as long as `go_on` says so; it is asked before each step is tried. False beside the answer: there may be more.
pub fn between_while<'a>(
    r: &Recipe,
    cat: &'a Catalogue,
    wire: &str,
    node: &str,
    port: &str,
    go_on: &mut dyn FnMut() -> bool,
) -> (Vec<Between<'a>>, bool) {
    let to = r.nodes.iter().find(|n| n.id == node);
    let to = to.and_then(|n| sig_of(cat, n)?.inputs.get(port).copied());
    let (Some(from), Some(to)) = (type_of(r, wire), to) else {
        return (vec![], true);
    };
    // a name no step of the recipe has
    let mut id = String::from("between");
    while r.nodes.iter().any(|n| n.id == id) {
        id.push('_');
    }
    let light = for_wires(cat);
    let wrong = |r: &Recipe| check(r, &light).err().unwrap_or_default();
    let before = wrong(r);
    let off = r.nodes.iter().any(|n| n.when.is_some());
    let default = |r: &Recipe| if off { by_default(r, &light) } else { vec![] };
    let before_default = default(r);
    let mut out = vec![];
    for step in turns(cat, from, to) {
        if !go_on() {
            return (out, false);
        }
        // of a service every input is needed
        let optional = match step.service {
            true => None,
            false => cat.optional.get(step.name).cloned(),
        };
        let optional = optional.unwrap_or_default();
        // an input the step needs comes first, and one called as the wire is called goes before the others of its type
        let is_optional = |p: &str| optional.contains(p);
        let (Some(takes), Some(output)) = (
            input_for(&step.sig.inputs, from, wire, &is_optional),
            input_for(&step.sig.outputs, to, &format!("{node}.{port}"), &|_| false),
        ) else {
            continue;
        };
        let mut with = r.clone();
        // the input that asked reads the new step: a circle through it shows now
        if let Some(n) = with.nodes.iter_mut().find(|n| n.id == node) {
            let from = format!("{id}.{output}");
            n.inputs.insert(port.into(), Wire { from });
        }
        let at = with.nodes.len();
        with.nodes.push(new_node(&id, &step));
        let from = wire.to_owned();
        with.nodes[at].inputs.insert(takes.clone(), Wire { from });
        let mut picks: BTreeMap<String, Pick> = BTreeMap::new();
        for p in step.sig.inputs.keys() {
            let all = tried(&with, &light, &id, p).into_iter();
            let fit: Vec<String> = (all.filter(Source::fits).map(|s| s.wire)).collect();
            let others: Vec<&str> = step
                .sig
                .inputs
                .keys()
                .filter(|q| *q != p)
                .map(String::as_str)
                .collect();
            let optional = optional.contains(p);
            let pick = match fit.len() {
                _ if *p == takes => Pick {
                    wire: Some(wire.to_owned()),
                    fit: fit.len(),
                    named: false,
                },
                _ if optional => Pick {
                    wire: None,
                    fit: fit.len(),
                    named: false,
                },
                _ => pick(&with, p, fit, &others),
            };
            picks.insert(p.clone(), pick);
        }
        apart(&mut picks);
        let mut inputs = BTreeMap::new();
        for (p, pick) in picks {
            inputs.insert(
                p.clone(),
                Feed {
                    wire: pick.wire,
                    fit: pick.fit,
                    optional: optional.contains(&p),
                },
            );
        }
        for (p, feed) in &inputs {
            if let Some(from) = feed.wire.clone() {
                with.nodes[at].inputs.insert(p.clone(), Wire { from });
            }
        }
        let open =
            |e: &CheckError| matches!(e, CheckError::UnwiredInput { node: n, .. } if *n == id);
        let open_too = |e: &ByDefault| matches!(e, ByDefault::Check(e) if open(e));
        if wrong(&with).iter().all(|e| before.contains(e) || open(e))
            && default(&with)
                .iter()
                .all(|e| before_default.contains(e) || open_too(e))
        {
            let options = cat.options.get(step.name).filter(|_| !step.service);
            let needs = options.and_then(|o| o.get("required")?.as_array());
            let needs = needs.into_iter().flatten().filter_map(|n| n.as_str());
            let needs = needs.map(str::to_owned).collect();
            out.push(Between {
                service: step.service,
                name: step.name,
                output,
                inputs,
                needs,
            });
        }
    }
    (out, true)
}

fn new_node(id: &str, step: &StepType) -> Node {
    let kind = match step.service {
        true => NodeKind::Service {
            service: step.name.into(),
            path: "/".into(),
        },
        false => NodeKind::Transform {
            name: step.name.into(),
        },
    };
    Node {
        id: id.into(),
        title: None,
        doc: None,
        stage: None,
        kind,
        inputs: BTreeMap::new(),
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
        gives: vec![],
        needs: vec![],
    }
}
