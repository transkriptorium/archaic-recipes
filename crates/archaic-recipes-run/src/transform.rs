use crate::items::{Items, Needs};
use crate::layout_http::HttpLayout;
use crate::pool::{AnyPool, LineId, RegionId, Threshold, UnitNotes};
use crate::service::{Pool, ServiceMap};
use crate::value::Value;
use crate::vllm_http::{Conc, HttpChat};
use archaic_recipes_core::chat::{ChatClient, ChatReply, ChatRequest};
use archaic_recipes_core::{Contract, PortType, TransformSig};
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub type Ports = BTreeMap<String, Value>;

/// A transform's output ports, the tokens its model calls used, and its own stats (the counters it computes, when it has any).
pub type Applied = (Ports, Option<(u64, u64)>, Option<serde_json::Value>);

/// One unit of a per-unit node (`each: line | region`): the pool as the unit sees it and the unit's id in it.
/// A line unit of a node reading another `each: line` node sees that node's results only on the lines of `window(order, id, window)`; every other
/// line is as it was before that node ran, whether or not that node has finished it. A node reading any other pool sees it whole.
pub enum Unit<'a> {
    Line {
        pool: &'a dyn AnyPool,
        id: &'a LineId,
    },
    Region {
        pool: &'a dyn AnyPool,
        id: &'a RegionId,
    },
}

/// A unit's result: a line unit gives its new line (of the pool's line type) and its notes, a region unit its notes.
pub enum UnitOut {
    Line(Arc<dyn Any + Send + Sync>, UnitNotes),
    Region(UnitNotes),
}

/// The transforms a host brings: the engine runs recipes made of services and the set it is given (plus the public `pero.to_doc`, `pero.lm` and `lines.policy`).
pub trait TransformSet: Send + Sync {
    /// Name to port types, for the recipe check.
    fn signatures(&self) -> BTreeMap<String, TransformSig>;
    /// The services the set declares as contracts, by name; the engine's generic client calls them. A name may not be `layout` or `pero`.
    fn services(&self) -> BTreeMap<String, Contract> {
        BTreeMap::new()
    }
    /// A page document a service gave back, read by the host's reader when it arrives, so that what is no page document fails the step of the service that
    /// gave it, not the one that opens it later. The default reads nothing; a host that reads page documents calls `doc.page(..)` with its reader, which also
    /// keeps the parsed page for the steps after.
    fn read_tsdo(&self, _doc: &crate::value::TsdoDoc) -> Result<(), String> {
        Ok(())
    }
    /// Needs the model server: the engine takes `priority` out of its params and counts the tokens of its calls.
    fn is_model(&self, _name: &str) -> bool {
        false
    }
    /// Wants `deps.layout` (the layout client).
    fn needs_layout(&self, _name: &str) -> bool {
        false
    }
    /// Run on the blocking pool. `chat` is the counting client, present when a model server is configured. Tokens in the answer are the engine's to fill.
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        params: &serde_json::Value,
        deps: &Deps,
        chat: Option<&dyn ChatClient>,
    ) -> Result<Applied, String>;
    /// One unit of an `each` node, run like `apply` (blocking pool, counting client). `ins` holds the unit's view of the pool as `page` and the node's other inputs as wired; see `Unit`
    /// for which lines in it are current.
    fn apply_unit(
        &self,
        name: &str,
        _unit: Unit<'_>,
        _ins: &Ports,
        _params: &serde_json::Value,
        _deps: &Deps,
        _chat: Option<&dyn ChatClient>,
    ) -> Result<(UnitOut, Option<(u64, u64)>), String> {
        Err(format!("`{name}` is not a per-unit transform"))
    }
    /// How a value of this type is shown when a host asks for the page after each step (`RunOptions::steps`). `None`: nobody can show it, and
    /// `steps::check` refuses a recipe with such an output. A set that says `Page` for a type makes the page in `page_state`.
    fn shown(&self, t: PortType) -> Option<crate::steps::Shown> {
        crate::steps::Shown::of(t)
    }
    /// The page after a step, made of the value it gave. It changes nothing the run goes on with, and is asked on a thread that is not the run's.
    fn page_state(
        &self,
        of: &crate::steps::StateOf<'_>,
    ) -> Result<crate::steps::PageState, String> {
        let _ = of;
        Err("this set makes no pages".into())
    }
    /// The ports of transform `name` that carry many values; one with such an output is a one-to-many step, run through `needs` and `start`.
    fn many(&self, _name: &str) -> BTreeSet<String> {
        BTreeSet::new()
    }
    /// The inputs of transform `name` that a recipe may leave unwired; `apply` then gets its ports without them. The image, for one, of a step that also works on a
    /// document alone. A set that wraps another passes this on.
    fn optional(&self, _name: &str) -> BTreeSet<String> {
        BTreeSet::new()
    }
    /// What to say of a transform that this set does not have, when it knows more than that: other versions there are, or why one can't be used. A set that wraps another
    /// passes this on.
    fn why_unknown(&self, _name: &str) -> Option<String> {
        None
    }
    /// The JSON Schema of the transform's params; the recipe check holds a node's `params` against it (without a model transform's `priority`).
    /// A transform with one, or with a many port, gets `{}` when its node has no params.
    fn options(&self, _name: &str) -> Option<serde_json::Value> {
        None
    }
    /// The most memory `needs` takes for this page, in bytes, if it has to read a document to know what the page needs. It is reserved before `needs` is asked,
    /// with the page's input files, which the engine counts by itself. Tell it from names, lengths and headers (`TsdoDoc::name`, `TsdoDoc::bytes`), and
    /// read nothing here: nothing is reserved yet. An error refuses the page unread. 0, the default, is for a step whose `needs` reads headers only.
    /// While the document is read, other pages may wait: the run's time limit for a call holds for it too. A set that wraps another passes this on.
    fn reading(
        &self,
        _name: &str,
        _ins: &Ports,
        _params: &serde_json::Value,
    ) -> Result<u64, String> {
        Ok(0)
    }
    /// What a one-to-many step needs for this page, asked before the page starts, without the page's input files. It may take as much memory as `reading`
    /// said; with 0 it reads headers and sizes and decodes nothing. What it keeps for `start`, such as a parsed document, belongs to `Needs::page`.
    /// Images are never decoded here. It must not wait for another run on the same budget, which could be waiting for this page.
    fn needs(
        &self,
        name: &str,
        _ins: &Ports,
        _params: &serde_json::Value,
    ) -> Result<Needs, String> {
        Err(format!("`{name}` is not a one-to-many transform"))
    }
    /// Starts a one-to-many step on a page: its list, and the means to make each item.
    fn start(
        &self,
        name: &str,
        _ins: &Ports,
        _params: &serde_json::Value,
        _deps: &Deps,
    ) -> Result<Arc<dyn Items>, String> {
        Err(format!("`{name}` is not a one-to-many transform"))
    }
}

/// The empty set: the engine alone.
pub struct NoTransforms;

impl TransformSet for NoTransforms {
    fn signatures(&self) -> BTreeMap<String, TransformSig> {
        BTreeMap::new()
    }
    fn apply(
        &self,
        name: &str,
        _: &Ports,
        _: &serde_json::Value,
        _: &Deps,
        _: Option<&dyn ChatClient>,
    ) -> Result<Applied, String> {
        Err(format!("unknown transform `{name}`"))
    }
}

/// The layout client: `LAYOUT_URL` if set, else the `layout` entry of the services map (one URL or several). Neither: one warning.
pub fn layout_client(services: &ServiceMap, client: &reqwest::Client) -> Option<HttpLayout> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let pool = pool("LAYOUT_URL", "layout", services);
    if pool.is_none() {
        WARNED.call_once(|| {
            eprintln!("warning: no LAYOUT_URL and no `layout` service: the layout fallback is off")
        });
    }
    pool.map(|p| HttpLayout::with_pool(p, client.clone()))
}

/// The env var if set (one URL), else the service's entry.
fn pool(var: &str, service: &str, services: &ServiceMap) -> Option<Pool> {
    let mut p = pool_at(std::env::var(var).ok(), services.0.get(service))?;
    p.answer.service = service.to_string();
    Some(p)
}

/// `url`, if there is a good one, in the place of `entry`'s: its calls are still those of the service, so its watch stays.
fn pool_at(url: Option<String>, entry: Option<&Pool>) -> Option<Pool> {
    let own = url
        .filter(|u| !u.is_empty())
        .and_then(|u| Pool::single(&u).ok());
    match own {
        Some(mut p) => {
            if let Some(e) = entry {
                (p.watch, p.answer) = (e.watch.clone(), e.answer.clone());
            }
            Some(p)
        }
        None => entry.cloned(),
    }
}

/// What a transform may call besides its inputs, built per page.
pub struct Deps {
    pub layout: Option<HttpLayout>,
    /// The client of the node's model (`model:`, else `vllm`).
    pub chat: Option<Arc<HttpChat>>,
    /// The node's `uses` services that services.yaml has, by name; see `service`.
    pub services: BTreeMap<String, crate::service::ServiceClient>,
    pub page_id: String,
}

impl Deps {
    /// The client of a contract service the node lists in `uses`.
    pub fn service(&self, name: &str) -> Result<&crate::service::ServiceClient, String> {
        self.services.get(name).ok_or(format!(
            "service `{name}` is not in this node's `uses`, or not in services.yaml"
        ))
    }
}

/// The model server: `VLLM_URL` if set, else the `vllm` entry of the services map (one URL or several).
pub fn vllm_pool(services: &ServiceMap) -> Option<Pool> {
    pool("VLLM_URL", "vllm", services)
}

/// The `vllm` client of `chats`.
pub fn chat(
    services: &ServiceMap,
    models: &BTreeMap<String, archaic_recipes_core::ModelReq>,
    client: &reqwest::Client,
    timeout: Duration,
) -> Option<Arc<HttpChat>> {
    chats(services, models, client, timeout).remove("vllm")
}

/// One chat client per run and model key (`vllm` and every `models:` key of a model server): the services entry of that name (`VLLM_URL` first for `vllm`), sending its
/// `served_as`, else the declared model. A key without a server or without either name gets none. Must be called inside the runtime.
pub fn chats(
    services: &ServiceMap,
    models: &BTreeMap<String, archaic_recipes_core::ModelReq>,
    client: &reqwest::Client,
    timeout: Duration,
) -> BTreeMap<String, Arc<HttpChat>> {
    let served =
        |m: &archaic_recipes_core::ModelReq| m.service.as_deref().is_none_or(|s| s == "vllm");
    let keys = models.iter().filter(|(_, m)| served(m));
    let keys = keys.map(|(k, _)| k.as_str()).chain(["vllm"]);
    keys.filter_map(|k| {
        let mut p = match k {
            "vllm" => vllm_pool(services),
            _ => services.0.get(k).cloned(),
        }?;
        p.answer.service = k.to_string();
        let model = services
            .0
            .get(k)
            .and_then(|v| v.served_as.clone())
            .or_else(|| models.get(k).map(|m| m.model.clone()))?;
        let c = HttpChat::with_pool(p, client.clone(), timeout, Conc::default()).with_model(model);
        Some((k.to_string(), Arc::new(c)))
    })
    .collect()
}

/// Sums the tokens of every call a transform makes.
struct Counting<'a> {
    inner: &'a dyn ChatClient,
    priority: Option<i64>,
    tokens_in: AtomicU64,
    tokens_out: AtomicU64,
    calls: AtomicU64,
}

impl ChatClient for Counting<'_> {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        let out = self.inner.chat_many_priority(reqs, self.priority);
        for r in out.iter().flatten() {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.tokens_in.fetch_add(r.prompt_tokens, Ordering::Relaxed);
            self.tokens_out
                .fetch_add(r.token_ids.len() as u64, Ordering::Relaxed);
        }
        out
    }

    fn chat_raw_many(
        &self,
        bodies: &[serde_json::Value],
    ) -> Vec<Result<serde_json::Value, String>> {
        let out = self.inner.chat_raw_many_priority(bodies, self.priority);
        for r in out.iter().flatten() {
            let n = |k: &str| r["usage"][k].as_u64().unwrap_or(0);
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.tokens_in
                .fetch_add(n("prompt_tokens"), Ordering::Relaxed);
            self.tokens_out
                .fetch_add(n("completion_tokens"), Ordering::Relaxed);
        }
        out
    }
}

/// The set's transform by name (or the public `pero.to_doc`), run on the blocking pool so XML work does not stall the executor and a panic fails only its page.
pub async fn apply(
    set: Arc<dyn TransformSet>,
    name: String,
    ins: Ports,
    params: serde_json::Value,
    deps: Deps,
) -> Result<Applied, String> {
    tokio::task::spawn_blocking(move || apply_sync(&*set, &name, &ins, &params, &deps))
        .await
        .map_err(|e| format!("transform panicked: {e}"))?
}

/// `pero.to_doc`, the public basic merge: the PERO result's regions as they are.
/// shortcut: passes PERO's own ALTO through (v1 shape), no id normalising; the typed `PeroPage` builder replaces it.
fn pero_to_doc(ins: &Ports, params: &serde_json::Value) -> Result<Applied, String> {
    if !(params.is_null() || params.as_object().is_some_and(|m| m.is_empty())) {
        return Err("pero.to_doc takes no params".into());
    }
    let Some(Value::PeroResult(pero)) = ins.get("pero") else {
        return Err("input `pero` is not a PERO result".into());
    };
    let alto = pero["alto"]
        .as_str()
        .ok_or("PERO result has no usable `alto`")?;
    Ok((
        BTreeMap::from([(
            "alto".to_string(),
            Value::Alto(Arc::new(alto.to_string().into())),
        )]),
        None,
        None,
    ))
}

/// `pero.lm`, the public line decoder: every line of a PERO v2 result with a matrix gets the text of a CTC beam search with the character LM
/// `params.name` (`ctc_lm::relabel`), read from `$CHAR_LM_DIR/<name>.arpa.gz` or `.arpa` once per process. Optional: `map` (an object, PERO class
/// to LM token, for an LM written with other characters) and `neutral` (a list of tokens the LM may lack without being banned).
fn pero_lm(ins: &Ports, params: &serde_json::Value) -> Result<Applied, String> {
    let bad = "pero.lm takes `name` (a string), `map` (an object of strings) and `neutral` (a list of strings)";
    let m = params.as_object().ok_or(bad)?;
    if m.keys()
        .any(|k| !["name", "map", "neutral"].contains(&k.as_str()))
    {
        return Err(bad.into());
    }
    let name = m.get("name").and_then(|v| v.as_str()).ok_or(bad)?;
    let map: HashMap<String, String> = match m.get("map") {
        None => HashMap::new(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|_| bad)?,
    };
    let neutral: Vec<String> = match m.get("neutral") {
        None => vec![],
        Some(v) => serde_json::from_value(v.clone()).map_err(|_| bad)?,
    };
    // the name becomes a file name: no path in it
    if name.is_empty()
        || name.starts_with('.')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return Err(format!("pero.lm: bad LM name `{name}`"));
    }
    let dir = std::env::var_os("CHAR_LM_DIR")
        .filter(|d| !d.is_empty())
        .ok_or("pero.lm: set CHAR_LM_DIR to the directory of the LM files")?;
    let dir = std::path::Path::new(&dir);
    let path = [".arpa.gz", ".arpa"]
        .iter()
        .map(|ext| dir.join(format!("{name}{ext}")))
        .find(|p| p.is_file())
        .ok_or(format!(
            "pero.lm: no {name}.arpa.gz or {name}.arpa in {}",
            dir.display()
        ))?;
    let lm = crate::ctc_lm::load(&path)?;
    let Some(Value::PeroResult(pero)) = ins.get("pero") else {
        return Err("input `pero` is not a PERO result".into());
    };
    let mut pero = (**pero).clone();
    let neutral: Vec<&str> = neutral.iter().map(String::as_str).collect();
    let stats = crate::ctc_lm::relabel(
        &mut pero,
        &lm,
        crate::ctc_lm::Beam::default(),
        &map,
        &neutral,
    )?;
    if stats.get("no_matrix").is_none() {
        // the ALTO header names the LM
        pero["engine"]["lm"] = name.into();
    }
    Ok((
        BTreeMap::from([("pero".to_string(), Value::PeroResult(Arc::new(pero)))]),
        None,
        Some(stats),
    ))
}

/// `lines.policy`, the public line policy: the pool with the selection `params.name` set to every line (`mode: on`), none (`off`), or the lines
/// scoring under `params.below` plus the lines without a score (`below`).
fn lines_policy(ins: &Ports, params: &serde_json::Value) -> Result<Applied, String> {
    let bad = "lines.policy takes `name` (a string), `mode` (on, off or below) and `below` (a number in 0..=1, needed by `mode: below`)";
    let m = params.as_object().ok_or(bad)?;
    if m.keys()
        .any(|k| !["name", "mode", "below"].contains(&k.as_str()))
    {
        return Err(bad.into());
    }
    let name = m.get("name").and_then(|v| v.as_str()).ok_or(bad)?;
    let below = match m.get("below") {
        None => None,
        Some(v) => Some(
            v.as_f64()
                .and_then(|f| Threshold::try_new(f).ok())
                .ok_or(format!(
                    "lines.policy: `below` must be a number in 0..=1, not {v}"
                ))?,
        ),
    };
    let Some(Value::Pool(pool)) = ins.get("page") else {
        return Err("input `page` is not a pool".into());
    };
    let order = pool.order().iter();
    let picked: BTreeSet<LineId> = match m.get("mode").and_then(|v| v.as_str()) {
        Some("on") => order.cloned().collect(),
        Some("off") => BTreeSet::new(),
        Some("below") => {
            // compared in f32, the scores' own precision: widened to f64, 0.7f32 would count as below 0.7
            let below = below
                .ok_or("lines.policy: `mode: below` needs `below`")?
                .into_inner() as f32;
            order
                .filter(|l| pool.score(l).is_none_or(|s| s < below))
                .cloned()
                .collect()
        }
        _ => return Err(bad.into()),
    };
    Ok((
        BTreeMap::from([(
            "page".to_string(),
            Value::Pool(pool.with_selection(name, picked)),
        )]),
        None,
        None,
    ))
}

/// The model-calling transforms take an optional integer `priority` (the vLLM request priority, lower first); it is not one of their own knobs, so it is taken out before they read their params.
fn split_priority(
    set: &dyn TransformSet,
    name: &str,
    params: &serde_json::Value,
) -> Result<(serde_json::Value, Option<i64>), String> {
    let (true, Some(m)) = (set.is_model(name), params.as_object()) else {
        return Ok((params.clone(), None));
    };
    let mut m = m.clone();
    let p = match m.remove("priority") {
        None => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or(format!("{name}: `priority` must be an integer"))?,
        ),
    };
    Ok((serde_json::Value::Object(m), p))
}

fn apply_sync(
    set: &dyn TransformSet,
    name: &str,
    ins: &Ports,
    params: &serde_json::Value,
    deps: &Deps,
) -> Result<Applied, String> {
    match name {
        "pero.to_doc" => return pero_to_doc(ins, params),
        "pero.lm" => return pero_lm(ins, params),
        "lines.policy" => return lines_policy(ins, params),
        _ => {}
    }
    let ((ports, _, stats), tokens) = counted(set, name, params, deps, |params, chat| {
        set.apply(name, ins, params, deps, chat)
    })?;
    Ok((ports, tokens, stats))
}

/// Runs `f` with the counting client (priority taken out of the params) and returns its answer with the tokens its calls used.
fn counted<T>(
    set: &dyn TransformSet,
    name: &str,
    params: &serde_json::Value,
    deps: &Deps,
    f: impl FnOnce(&serde_json::Value, Option<&dyn ChatClient>) -> Result<T, String>,
) -> Result<(T, Option<(u64, u64)>), String> {
    let (params, priority) = split_priority(set, name, params)?;
    let counting = deps.chat.as_deref().map(|c| Counting {
        inner: c,
        priority,
        tokens_in: 0.into(),
        tokens_out: 0.into(),
        calls: 0.into(),
    });
    if set.is_model(name) && counting.is_none() {
        return Err(
            "no model server or no declared model for this node (`models:`, the services entry)"
                .into(),
        );
    }
    let out = f(&params, counting.as_ref().map(|c| c as &dyn ChatClient))?;
    let tokens = counting
        .filter(|c| c.calls.load(Ordering::Relaxed) > 0)
        .map(|c| (c.tokens_in.into_inner(), c.tokens_out.into_inner()));
    Ok((out, tokens))
}

/// Which unit of a pool an `each` node runs.
#[derive(Clone)]
pub(crate) enum UnitId {
    Line(LineId),
    Region(RegionId),
}

/// One unit of the set's per-unit transform on the blocking pool, as `apply` runs a transform: a panic fails only its page. The tokens are the engine's count.
pub(crate) async fn apply_unit(
    set: Arc<dyn TransformSet>,
    name: String,
    pool: Arc<dyn AnyPool>,
    id: UnitId,
    extra: Arc<Ports>,
    params: serde_json::Value,
    deps: Deps,
) -> Result<(UnitOut, Option<(u64, u64)>), String> {
    tokio::task::spawn_blocking(move || {
        let unit = match &id {
            UnitId::Line(id) => Unit::Line { pool: &*pool, id },
            UnitId::Region(id) => Unit::Region { pool: &*pool, id },
        };
        let mut ins = (*extra).clone();
        ins.insert("page".to_string(), Value::Pool(pool.clone()));
        let ((out, _), tokens) = counted(&*set, &name, &params, &deps, |params, chat| {
            set.apply_unit(&name, unit, &ins, params, &deps, chat)
        })?;
        Ok((out, tokens))
    })
    .await
    .map_err(|e| format!("transform panicked: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Deaf;

    impl crate::service::CallWatch for Deaf {
        fn started(&self) -> Box<dyn Send + Sync> {
            Box::new(())
        }
    }

    #[test]
    fn a_url_from_the_environment_takes_the_place_of_the_servers_and_keeps_the_watch() {
        let mut entry = Pool::single("http://127.0.0.1:1/").unwrap();
        entry.watch = Some(Arc::new(Deaf));
        let at = |url: Option<&str>| pool_at(url.map(str::to_owned), Some(&entry)).unwrap();
        let own = at(Some("http://127.0.0.1:2/"));
        assert_eq!((own.first().port(), own.watch.is_some()), (Some(2), true));
        for url in [None, Some(""), Some("no url")] {
            let p = at(url);
            assert_eq!((p.first().port(), p.watch.is_some()), (Some(1), true));
        }
        assert!(pool_at(None, None).is_none());
        assert!(pool_at(Some("http://127.0.0.1:2/".into()), None).is_some());
    }
    use serde_json::json;

    struct Model;
    impl TransformSet for Model {
        fn signatures(&self) -> BTreeMap<String, TransformSig> {
            BTreeMap::new()
        }
        fn is_model(&self, n: &str) -> bool {
            n == "m"
        }
        fn apply(
            &self,
            _: &str,
            _: &Ports,
            _: &serde_json::Value,
            _: &Deps,
            _: Option<&dyn ChatClient>,
        ) -> Result<Applied, String> {
            unreachable!()
        }
    }

    #[test]
    fn priority_is_taken_out_of_the_params_of_model_transforms_only() {
        let (p, prio) =
            split_priority(&Model, "m", &json!({"priority": 2, "tight": true})).unwrap();
        assert_eq!((p, prio), (json!({"tight": true}), Some(2)));
        assert_eq!(split_priority(&Model, "m", &json!({})).unwrap().1, None);
        assert!(split_priority(&Model, "m", &json!({"priority": "high"})).is_err());
        // not a model transform: left alone, so its own param check rejects it
        assert_eq!(
            split_priority(&Model, "w", &json!({"priority": 1}))
                .unwrap()
                .1,
            None
        );
    }

    #[test]
    fn pero_to_doc_passes_the_pero_alto_and_takes_no_params() {
        let ins = Ports::from([(
            "pero".into(),
            Value::PeroResult(Arc::new(json!({"alto": "<alto/>"}))),
        )]);
        let (out, _, _) = pero_to_doc(&ins, &json!(null)).unwrap();
        assert!(matches!(&out["alto"], Value::Alto(a) if a.as_str() == "<alto/>"));
        assert!(pero_to_doc(&ins, &json!({"x": 1})).is_err());
        assert!(pero_to_doc(&Ports::new(), &json!({})).is_err());
    }
}
