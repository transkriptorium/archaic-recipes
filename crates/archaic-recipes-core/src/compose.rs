//! A recipe as one step of another: `Recipe::compose` puts the steps of the named recipe, in its exact version, into the graph of the outer one, so that
//! running, waiting, retries and progress stay one mechanism. Nothing of an inner recipe is a recipe output, so nothing of it is ever saved.
use crate::check::type_of;
use crate::params::{ParamError, RunParams};
use crate::ports::PortType;
use crate::recipe::{ModelReq, Node, NodeKind, Recipe, Wire};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Recipes inside recipes inside recipes: deeper is refused.
pub const MAX_DEPTH: usize = 4;
/// Steps of a composed recipe, all together.
pub const MAX_NODES: usize = 500;

/// Finds a recipe by its name and exact version.
pub type Find<'a> = &'a dyn Fn(&str, u32) -> Option<Recipe>;

/// The steps one recipe step came from, for showing it as one step that opens.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    /// The id of the step in its recipe, for a nested one with the ids of the steps around it: `read--inner`.
    pub id: String,
    pub recipe: String,
    pub version: u32,
    /// The values the inner recipe runs with.
    pub params: Value,
    /// The ids, in the composed recipe, of the steps of it that are left after leaving out what nobody asks for.
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ComposeError {
    #[error("{0}")]
    Param(ParamError),
    #[error("node `{node}`: recipe `{recipe}` version {version} is not known")]
    NotFound {
        node: String,
        recipe: String,
        version: u32,
    },
    #[error("node `{node}`: a recipe cannot contain itself: {path}")]
    Cycle { node: String, path: String },
    #[error("node `{node}`: recipes are nested more than {MAX_DEPTH} deep")]
    Depth { node: String },
    #[error("the composed recipe has {0} steps; the limit is {MAX_NODES}")]
    Size(usize),
    /// `outer` is the parameter of the recipe that has the node, when it gave the value.
    #[error("node `{node}`: recipe `{recipe}` version {version}: {error}{}", outer.as_ref().map(|o| format!(" (the value comes from this recipe's parameter `{o}`)")).unwrap_or_default())]
    Inner {
        node: String,
        recipe: String,
        version: u32,
        outer: Option<String>,
        error: Box<ParamError>,
    },
    #[error("node `{node}`: `params` of a recipe step must be an object")]
    NotAnObject { node: String },
    #[error("node `{node}`, port `{port}`: {why}")]
    Port {
        node: String,
        port: String,
        why: &'static str,
    },
    #[error("node `{node}`, port `{port}`: the recipe has {expected:?}, this has {found:?}")]
    Type {
        node: String,
        port: String,
        expected: PortType,
        found: PortType,
    },
    #[error("two steps have the id `{0}` once the recipes are put together")]
    Collision(String),
    /// A recipe that is put together, or one that is put into another, with an id that `check` refuses of a step (`input`, `output`, an empty one), or that the
    /// ids of inner steps would blur: `--` in it, or `-` at its start or end.
    #[error(
        "node `{node}`: in a recipe that has recipe steps, or one put into another, a step's id cannot be empty, `input` or `output`, have `--` in it, or begin or end with `-`"
    )]
    Id { node: String },
    /// An inner recipe that is not a recipe: a drafted one, half written.
    #[error("node `{node}`: the recipe is not sound: {why}")]
    Broken { node: String, why: String },
    #[error("node `{node}`: a recipe step has no use for `{field}`")]
    Unusable { node: String, field: &'static str },
    #[error("node `{node}`: the recipe needs model `{model}` as another one than this recipe does")]
    Model { node: String, model: String },
}

/// The inner parameter a parameter error is about.
fn param_of(e: &ParamError) -> Option<&str> {
    use ParamError::*;
    match e {
        Unknown(n)
        | WrongType { name: n, .. }
        | OutOfRange { name: n, .. }
        | NotInValues { name: n, .. }
        | Schema { name: n, .. } => Some(n),
        _ => None,
    }
}

struct Ctx<'a> {
    find: Find<'a>,
    stack: Vec<(String, u32)>,
    /// Steps counted so far, outer ones and every recipe found, before any of it is put together.
    count: usize,
    /// The `models:` of each inner recipe, by the id of its step; they are merged once it is known what is left.
    models: Vec<(String, BTreeMap<String, ModelReq>)>,
}

/// Whether the wires and ids of a recipe that was found are sound, so that what reads them cannot fail.
fn sound(flat: &Recipe, node: &str) -> Result<(), ComposeError> {
    let bad = |why: String| ComposeError::Broken {
        node: node.into(),
        why,
    };
    let mut ids = BTreeSet::new();
    for m in &flat.nodes {
        if m.id.is_empty() {
            return Err(bad("a step has an empty id".into()));
        }
        if !ids.insert(&m.id) {
            return Err(bad(format!("two steps have the id `{}`", m.id)));
        }
    }
    let twice = |names: Vec<&String>, what: &str| {
        let mut seen = BTreeSet::new();
        names
            .into_iter()
            .find(|n| !seen.insert(*n))
            .map(|n| bad(format!("two {what} are called `{n}`")))
    };
    if let Some(e) = twice(flat.inputs.iter().map(|d| &d.name).collect(), "inputs")
        .or_else(|| twice(flat.outputs.iter().map(|d| &d.name).collect(), "outputs"))
    {
        return Err(e);
    }
    let there = |w: &str| match w.split_once('.') {
        Some(("input", p)) => flat.inputs.iter().any(|d| d.name == p),
        Some((h, p)) => flat
            .nodes
            .iter()
            .any(|m| m.id == h && m.outputs.contains_key(p)),
        None => false,
    };
    let reads = flat
        .nodes
        .iter()
        .flat_map(|m| {
            m.inputs
                .iter()
                .map(move |(p, w)| (format!("step `{}`, input `{p}`", m.id), w))
        })
        .chain(
            flat.outputs
                .iter()
                .filter_map(|o| Some((format!("output `{}`", o.name), o.wire.as_ref()?))),
        );
    for (who, w) in reads {
        if !there(&w.from) {
            return Err(bad(format!("{who} reads `{}`, which is nothing", w.from)));
        }
    }
    Ok(())
}

fn follow(rename: &BTreeMap<String, String>, mut w: String) -> String {
    for _ in 0..=rename.len() {
        match rename.get(&w) {
            Some(n) => w = n.clone(),
            None => break,
        }
    }
    w
}

/// What the models of an inner recipe still wait for, `${params.<name>}` because nobody has chosen, said in the names of the recipe that holds the step:
/// the step gives the inner parameter from an outer one (`model: ${params.words_model}`), and that outer name is the one a person can set. An inner
/// parameter that no outer one hands up is named with its step, `model in step `join``, so that a refusal says where it is. Several names are
/// joined by commas. A parameter with a value of its own in the step is not waiting: it is no placeholder any more.
fn hand_up(models: &mut BTreeMap<String, ModelReq>, outer: &Recipe, step: &str) {
    let given = outer
        .nodes
        .iter()
        .find(|m| m.id == step)
        .and_then(|m| m.params.as_object());
    let rename = |text: &str| -> Option<String> {
        let names = text.strip_prefix("${params.")?.strip_suffix('}')?;
        let mut out: Vec<String> = vec![];
        for name in names.split(',') {
            let up = match given.and_then(|g| g.get(name)) {
                _ if name.contains(" in step ") => name.to_string(),
                Some(Value::String(v)) => match v
                    .strip_prefix("${params.")
                    .and_then(|v| v.strip_suffix('}'))
                {
                    Some(y) => y.to_string(),
                    None => format!("{name} in step `{step}`"),
                },
                _ => format!("{name} in step `{step}`"),
            };
            if !out.contains(&up) {
                out.push(up);
            }
        }
        Some(format!("${{params.{}}}", out.join(",")))
    };
    for m in models.values_mut() {
        for t in [Some(&mut m.model), m.version.as_mut(), m.source.as_mut()]
            .into_iter()
            .flatten()
        {
            if let Some(up) = rename(t) {
                *t = up;
            }
        }
    }
}

/// `r` is resolved; `raw` is the same before, which says where a value came from.
fn expand(mut r: Recipe, raw: &Recipe, ctx: &mut Ctx) -> Result<(Recipe, Vec<Part>), ComposeError> {
    let has = r
        .nodes
        .iter()
        .any(|n| matches!(n.kind, NodeKind::Recipe { .. }));
    // what `check` refuses of a step, too, since a step that is a recipe is gone after this; and the dashes that the ids of inner steps are made with
    if has || ctx.stack.len() > 1 {
        let bad = |id: &str| {
            id.is_empty()
                || ["input", "output"].contains(&id)
                || id.contains("--")
                || id.starts_with('-')
                || id.ends_with('-')
        };
        if let Some(n) = r.nodes.iter().find(|n| bad(&n.id)) {
            return Err(ComposeError::Id { node: n.id.clone() });
        }
    }
    if !has {
        return Ok((r, vec![]));
    }
    let view = r.clone();
    let mut seen = BTreeSet::new();
    for n in &r.nodes {
        if !seen.insert(n.id.clone()) {
            return Err(ComposeError::Collision(n.id.clone()));
        }
    }
    let mut nodes: Vec<Node> = vec![];
    let mut parts = vec![];
    let mut rename: BTreeMap<String, String> = BTreeMap::new();
    for n in std::mem::take(&mut r.nodes) {
        let NodeKind::Recipe { recipe, version } = n.kind.clone() else {
            nodes.push(n);
            continue;
        };
        if ctx.stack.len() > MAX_DEPTH {
            return Err(ComposeError::Depth { node: n.id });
        }
        if ctx.stack.iter().any(|(r, v)| *r == recipe && *v == version) {
            let path: Vec<_> = ctx.stack.iter().map(|(r, v)| format!("{r} v{v}")).collect();
            return Err(ComposeError::Cycle {
                node: n.id,
                path: format!("{} -> {recipe} v{version}", path.join(" -> ")),
            });
        }
        let inner = (ctx.find)(&recipe, version).ok_or_else(|| ComposeError::NotFound {
            node: n.id.clone(),
            recipe: recipe.clone(),
            version,
        })?;
        ctx.count += inner.nodes.len();
        if ctx.count > MAX_NODES {
            return Err(ComposeError::Size(ctx.count));
        }
        let unusable = [
            ("concurrency", n.concurrency != 1),
            ("retries", n.retries != 0),
            ("model", n.model.is_some()),
            ("timeout_secs", n.timeout_secs.is_some()),
            ("headers", !n.headers.is_empty()),
            ("headers_when", !n.headers_when.is_empty()),
            ("optional", !n.optional.is_empty()),
            ("each", n.each.is_some()),
            ("select", n.select.is_some()),
            ("window", n.window != 0),
            ("uses", !n.uses.is_empty()),
        ];
        if let Some((field, _)) = unusable.into_iter().find(|(_, on)| *on) {
            return Err(ComposeError::Unusable { node: n.id, field });
        }
        let given = match &n.params {
            Value::Null => BTreeMap::new(),
            Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            _ => return Err(ComposeError::NotAnObject { node: n.id }),
        };
        let from = |e: &ParamError| {
            let was = raw
                .nodes
                .iter()
                .find(|m| m.id == n.id)?
                .params
                .get(param_of(e)?)?;
            Some(
                was.as_str()?
                    .strip_prefix("${params.")?
                    .strip_suffix('}')?
                    .to_string(),
            )
        };
        let resolved = inner
            .resolve_all(&RunParams(given.clone()))
            .map_err(|mut errs| {
                let error = Box::new(errs.swap_remove(0));
                ComposeError::Inner {
                    node: n.id.clone(),
                    recipe: recipe.clone(),
                    version,
                    outer: from(&error),
                    error,
                }
            })?;
        ctx.stack.push((recipe.clone(), version));
        let from_models = ctx.models.len();
        let done = expand(resolved, &inner, ctx);
        ctx.stack.pop();
        let (mut flat, nested) = done?;
        sound(&flat, &n.id)?;
        hand_up(&mut flat.models, raw, &n.id);
        let prefix = format!("{}--", n.id);
        let at = |port: &str, why| ComposeError::Port {
            node: n.id.clone(),
            port: port.into(),
            why,
        };
        for (port, wire) in &n.inputs {
            let d = flat
                .inputs
                .iter()
                .find(|d| d.name == *port)
                .ok_or_else(|| at(port, "the recipe has no such input"))?;
            if let Some(found) = type_of(&view, &wire.from)
                && found != d.ty
            {
                return Err(ComposeError::Type {
                    node: n.id,
                    port: port.clone(),
                    expected: d.ty,
                    found,
                });
            }
        }
        if let Some(d) = flat.inputs.iter().find(|d| !n.inputs.contains_key(&d.name)) {
            return Err(at(&d.name, "the recipe's input is not wired"));
        }
        let map = |w: &str| match w.strip_prefix("input.") {
            Some(p) => n.inputs[p].from.clone(),
            None => format!("{prefix}{w}"),
        };
        for (port, &ty) in &n.outputs {
            let d = flat
                .outputs
                .iter()
                .find(|d| d.name == *port)
                .ok_or_else(|| at(port, "the recipe has no such output"))?;
            let wire = d
                .wire
                .as_ref()
                .ok_or_else(|| at(port, "the recipe's output has no wire"))?;
            if d.ty == PortType::Files {
                return Err(at(port, "the files of a recipe cannot be taken"));
            }
            if d.ty != ty {
                return Err(ComposeError::Type {
                    node: n.id,
                    port: port.clone(),
                    expected: d.ty,
                    found: ty,
                });
            }
            rename.insert(format!("{}.{port}", n.id), map(&wire.from));
        }
        for mut m in flat.nodes {
            m.id = format!("{prefix}{}", m.id);
            for w in m.inputs.values_mut() {
                w.from = map(&w.from);
            }
            m.stage = n.stage.clone();
            nodes.push(m);
        }
        for e in &mut ctx.models[from_models..] {
            hand_up(&mut e.1, raw, &n.id);
            e.0 = format!("{prefix}{}", e.0);
        }
        ctx.models.push((n.id.clone(), flat.models.clone()));
        parts.push(Part {
            id: n.id.clone(),
            recipe,
            version,
            params: Value::Object(given.into_iter().collect()),
            nodes: vec![],
        });
        parts.extend(nested.into_iter().map(|mut p| {
            p.id = format!("{prefix}{}", p.id);
            p
        }));
    }
    let mut ids = BTreeSet::new();
    for n in &nodes {
        if !ids.insert(n.id.clone()) {
            return Err(ComposeError::Collision(n.id.clone()));
        }
    }
    for n in &mut nodes {
        for w in n.inputs.values_mut() {
            w.from = follow(&rename, std::mem::take(&mut w.from));
        }
    }
    for w in r.outputs.iter_mut().filter_map(|o| o.wire.as_mut()) {
        w.from = follow(&rename, std::mem::take(&mut w.from));
    }
    r.nodes = nodes;
    Ok((r, parts))
}

impl Recipe {
    /// What `resolve` gives, with each step that is a recipe replaced by that recipe's steps, ids prefixed by the step's id (`read--pero`). `run` gives the
    /// outer recipe's parameters (`RunParams::default()` for a drawing before anybody runs it). A recipe with no such step is exactly what `resolve` gives.
    ///
    /// Of the inner recipes only what an output asks for is kept: a step that nothing outside reads, directly or through other kept steps, is left out, so
    /// it calls no service and needs no model. The `Part`s say which steps came from which recipe.
    pub fn compose(
        &self,
        run: &RunParams,
        find: Find,
    ) -> Result<(Recipe, Vec<Part>), ComposeError> {
        let resolved = self.resolve(run).map_err(ComposeError::Param)?;
        let own: BTreeSet<String> = resolved
            .nodes
            .iter()
            .filter(|n| !matches!(n.kind, NodeKind::Recipe { .. }))
            .map(|n| n.id.clone())
            .collect();
        let mut ctx = Ctx {
            find,
            stack: vec![(self.name.clone(), self.version)],
            count: resolved.nodes.len(),
            models: vec![],
        };
        let (mut flat, mut parts) = expand(resolved, self, &mut ctx)?;
        // a recipe run itself has no use for what only a composer takes: that output goes, and the own steps that only fed it
        if flat.outputs.iter().any(|o| o.internal) {
            let head = |w: &Wire| w.from.split_once('.').map(|(h, _)| h.to_string());
            let mut gone: BTreeSet<String> = flat
                .outputs
                .iter()
                .filter(|o| o.internal)
                .filter_map(|o| o.wire.as_ref().and_then(head))
                .collect();
            flat.outputs.retain(|o| !o.internal);
            loop {
                // a step another step, or an output that stays, still reads is not gone; one that fed only what is gone is
                let read: BTreeSet<String> = flat
                    .nodes
                    .iter()
                    .filter(|n| !gone.contains(&n.id))
                    .flat_map(|n| n.inputs.values())
                    .chain(flat.outputs.iter().filter_map(|o| o.wire.as_ref()))
                    .filter_map(head)
                    .collect();
                let keep: Vec<String> =
                    gone.iter().filter(|g| read.contains(*g)).cloned().collect();
                if keep.is_empty() {
                    break;
                }
                keep.iter().for_each(|k| {
                    gone.remove(k);
                });
            }
            // what fed the ones that go, and nothing else, goes with them
            let mut more = true;
            while more {
                more = false;
                let read: BTreeSet<String> = flat
                    .nodes
                    .iter()
                    .filter(|n| !gone.contains(&n.id))
                    .flat_map(|n| n.inputs.values())
                    .chain(flat.outputs.iter().filter_map(|o| o.wire.as_ref()))
                    .filter_map(head)
                    .collect();
                let feeders: Vec<String> = flat
                    .nodes
                    .iter()
                    .filter(|n| gone.contains(&n.id))
                    .flat_map(|n| n.inputs.values())
                    .filter_map(head)
                    .filter(|h| h != "input" && !gone.contains(h) && !read.contains(h))
                    .collect();
                for f in feeders {
                    more |= gone.insert(f);
                }
            }
            flat.nodes.retain(|n| !gone.contains(&n.id));
        }
        if parts.is_empty() {
            return Ok((flat, parts));
        }
        if flat.nodes.len() > MAX_NODES {
            return Err(ComposeError::Size(flat.nodes.len()));
        }
        let head = |w: &str| w.split_once('.').map(|(h, _)| h.to_string());
        let by: BTreeMap<String, Vec<String>> = flat
            .nodes
            .iter()
            .map(|n| {
                (
                    n.id.clone(),
                    n.inputs.values().filter_map(|w| head(&w.from)).collect(),
                )
            })
            .collect();
        let mut todo: Vec<String> = flat
            .nodes
            .iter()
            .filter(|n| own.contains(&n.id))
            .flat_map(|n| n.inputs.values())
            .chain(flat.outputs.iter().filter_map(|o| o.wire.as_ref()))
            .filter_map(|w| head(&w.from))
            .collect();
        let mut needed = BTreeSet::new();
        while let Some(id) = todo.pop() {
            if by.contains_key(&id) && needed.insert(id.clone()) {
                todo.extend(by[&id].clone());
            }
        }
        flat.nodes
            .retain(|n| own.contains(&n.id) || needed.contains(&n.id));
        for p in &mut parts {
            let prefix = format!("{}--", p.id);
            p.nodes = flat
                .nodes
                .iter()
                .filter(|n| n.id.starts_with(&prefix))
                .map(|n| n.id.clone())
                .collect();
        }
        let names = |t: &str| {
            t.strip_prefix("${params.")
                .and_then(|t| t.strip_suffix('}'))
                .map(str::to_owned)
        };
        let waits = |m: &ModelReq| names(&m.model).is_some();
        // The models of an inner recipe come along when a step of its own that is left asks for one; two that differ are refused only then.
        for (id, models) in std::mem::take(&mut ctx.models) {
            let prefix = format!("{id}--");
            let deeper: Vec<String> = parts
                .iter()
                .filter(|q| q.id.len() > id.len() && q.id.starts_with(&prefix))
                .map(|q| format!("{}--", q.id))
                .collect();
            let mine: Vec<&Node> = flat
                .nodes
                .iter()
                .filter(|n| {
                    n.id.starts_with(&prefix) && !deeper.iter().any(|d| n.id.starts_with(d))
                })
                .collect();
            for (k, v) in models {
                let asked = mine.iter().any(|n| {
                    n.model.as_deref() == Some(k.as_str())
                        || (k == "vllm" && matches!(n.kind, NodeKind::Transform { .. }))
                });
                match flat.models.get(&k) {
                    _ if !asked => {}
                    // two that wait for a choice are one that waits for both: nobody has chosen yet, and the person is told of every parameter
                    Some(have) if waits(have) && waits(&v) => {
                        let mut v = v;
                        if let (Some(a), Some(b)) = (names(&have.model), names(&v.model)) {
                            let all: Vec<&str> = a.split(',').chain(b.split(',')).collect();
                            let mut one: Vec<&str> = vec![];
                            all.iter().for_each(|x| {
                                if !one.contains(x) {
                                    one.push(x)
                                }
                            });
                            v.model = format!("${{params.{}}}", one.join(","));
                        }
                        flat.models.insert(k, v);
                    }
                    // what is chosen yet meets what is not: the run is refused as not chosen, not as two models
                    Some(have) if waits(have) => {}
                    Some(_) if waits(&v) => {
                        flat.models.insert(k, v);
                    }
                    Some(have) if *have != v => {
                        return Err(ComposeError::Model { node: id, model: k });
                    }
                    _ => {
                        flat.models.insert(k, v);
                    }
                }
            }
        }
        Ok((flat, parts))
    }
}
