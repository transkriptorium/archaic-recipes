//! A page as a pool of lines: the lines keyed by id, the regions without their lines, who belongs where, and per-unit results.
//! Generic over the line payload `L` and the page shell `S`; the engine never looks inside either.

use archaic_recipes_core::chat::{ChatClient, ChatReply, ChatRequest};
use serde_json::Value as Json;
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

fn no_inner_whitespace(s: &str) -> bool {
    !s.contains(char::is_whitespace)
}

/// A line's id on its page (PERO's `rNNN-lNNN`).
#[nutype::nutype(
    sanitize(trim),
    validate(not_empty, predicate = no_inner_whitespace),
    derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, AsRef, Display)
)]
pub struct LineId(String);

/// A layout block's id on its page.
#[nutype::nutype(
    sanitize(trim),
    validate(not_empty, predicate = no_inner_whitespace),
    derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, AsRef, Display)
)]
pub struct RegionId(String);

/// A table cell's id on its page.
#[nutype::nutype(
    sanitize(trim),
    validate(not_empty, predicate = no_inner_whitespace),
    derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, AsRef, Display)
)]
pub struct CellId(String);

fn unit_interval(f: &f64) -> bool {
    (0.0..=1.0).contains(f)
}

/// A score threshold, in 0..=1.
#[nutype::nutype(
    validate(finite, predicate = unit_interval),
    derive(Debug, Clone, Copy, PartialEq, PartialOrd)
)]
pub struct Threshold(f64);

/// What the scheduler knows of a region: its kind and class (data, never interpreted here) and its box.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionInfo {
    pub kind: String,
    pub class: Option<String>,
    pub bbox: [i64; 4],
}

/// A model answer obtained ahead of the pass that will ask for it.
#[derive(Clone)]
pub struct Prefetched {
    pub req: ChatRequest,
    pub reply: ChatReply,
}

impl std::fmt::Debug for Prefetched {
    // a request carries crops; the reply text is what a reader wants
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prefetched")
            .field("reply", &self.reply.text)
            .finish()
    }
}

/// Side data of one unit (a line or a region), kept beside it so the line stays a plain line.
#[derive(Debug, Clone, Default)]
pub struct UnitNotes {
    pub notes: serde_json::Map<String, Json>,
    pub prefetched: Vec<Prefetched>,
}

/// Why a pool cannot be built or changed: a broken invariant, named with its ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolError {
    /// In `order` (or a unit result) but not in `lines`.
    UnknownLine(LineId),
    /// In `lines` but not in `order`.
    LineNotInOrder(LineId),
    DuplicateInOrder(LineId),
    /// A `members` key or a unit result for a region the pool does not have.
    UnknownRegion(RegionId),
    MemberNotALine {
        region: RegionId,
        line: LineId,
    },
    LineInTwoRegions {
        line: LineId,
        first: RegionId,
        second: RegionId,
    },
    MembersOutOfOrder(RegionId),
    CellLineUnknown {
        cell: CellId,
        line: LineId,
    },
    /// A unit result whose line is not the pool's line type.
    WrongLineType {
        line: LineId,
        expected: &'static str,
    },
}

impl std::fmt::Display for PoolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownLine(l) => write!(f, "line {l} is not in the pool"),
            Self::LineNotInOrder(l) => write!(f, "line {l} is in the pool but not in the order"),
            Self::DuplicateInOrder(l) => write!(f, "line {l} is twice in the order"),
            Self::UnknownRegion(r) => write!(f, "region {r} is not in the pool"),
            Self::MemberNotALine { region, line } => {
                write!(
                    f,
                    "region {region} lists line {line}, which is not in the pool"
                )
            }
            Self::LineInTwoRegions {
                line,
                first,
                second,
            } => write!(f, "line {line} is in regions {first} and {second}"),
            Self::MembersOutOfOrder(r) => write!(f, "region {r}'s lines are not in page order"),
            Self::CellLineUnknown { cell, line } => {
                write!(f, "cell {cell} lists line {line}, which is not in the pool")
            }
            Self::WrongLineType { line, expected } => {
                write!(f, "line {line} is not a {expected} line")
            }
        }
    }
}

impl std::error::Error for PoolError {}

/// What a pool is built from; `Pool::try_new` checks it.
pub struct PoolParts<L, S> {
    pub shell: S,
    pub lines: HashMap<LineId, L>,
    /// Page line order: every line once.
    pub order: Vec<LineId>,
    pub regions: HashMap<RegionId, RegionInfo>,
    /// Each region's lines, in page order; a line is in at most one region.
    pub members: HashMap<RegionId, Vec<LineId>>,
    pub cells: HashMap<CellId, Vec<LineId>>,
    pub score: HashMap<LineId, f32>,
}

/// A page as lines keyed by id plus a shell `S` (the page without its lines). Cloning shares every line, note and the shell.
/// Its fields are private so the invariants `validate` checks hold for every pool there is.
pub struct Pool<L, S> {
    shell: Arc<S>,
    lines: HashMap<LineId, Arc<L>>,
    order: Vec<LineId>,
    regions: HashMap<RegionId, RegionInfo>,
    members: HashMap<RegionId, Vec<LineId>>,
    cells: HashMap<CellId, Vec<LineId>>,
    score: HashMap<LineId, f32>,
    line_notes: HashMap<LineId, Arc<UnitNotes>>,
    /// Per-region results (figure descriptions, table structure).
    results: HashMap<RegionId, Arc<UnitNotes>>,
    /// Named line selections, as a policy node writes them.
    select: BTreeMap<String, BTreeSet<LineId>>,
    /// Named region selections, for `each: region` nodes' `select`; never rendered.
    region_select: BTreeMap<String, BTreeSet<RegionId>>,
}

impl<L, S> Pool<L, S> {
    pub fn try_new(parts: PoolParts<L, S>) -> Result<Self, PoolError> {
        let p = Pool {
            shell: Arc::new(parts.shell),
            lines: parts
                .lines
                .into_iter()
                .map(|(k, v)| (k, Arc::new(v)))
                .collect(),
            order: parts.order,
            regions: parts.regions,
            members: parts.members,
            cells: parts.cells,
            score: parts.score,
            line_notes: HashMap::new(),
            results: HashMap::new(),
            select: BTreeMap::new(),
            region_select: BTreeMap::new(),
        };
        p.validate()?;
        Ok(p)
    }

    /// Order and lines are the same set, once each; members are known regions holding known lines in page order, no line in two;
    /// cells hold known lines.
    pub fn validate(&self) -> Result<(), PoolError> {
        let mut pos = HashMap::with_capacity(self.order.len());
        for (i, id) in self.order.iter().enumerate() {
            if !self.lines.contains_key(id) {
                return Err(PoolError::UnknownLine(id.clone()));
            }
            if pos.insert(id, i).is_some() {
                return Err(PoolError::DuplicateInOrder(id.clone()));
            }
        }
        if let Some(id) = self.lines.keys().filter(|k| !pos.contains_key(k)).min() {
            return Err(PoolError::LineNotInOrder(id.clone()));
        }
        // sorted, so the error names the same regions on every run
        let mut regions: Vec<_> = self.members.iter().collect();
        regions.sort_by_key(|(r, _)| *r);
        let mut owner: HashMap<&LineId, &RegionId> = HashMap::new();
        for (r, members) in regions {
            if !self.regions.contains_key(r) {
                return Err(PoolError::UnknownRegion(r.clone()));
            }
            let mut last = None;
            for l in members {
                let Some(&i) = pos.get(l) else {
                    return Err(PoolError::MemberNotALine {
                        region: r.clone(),
                        line: l.clone(),
                    });
                };
                if let Some(first) = owner.insert(l, r) {
                    return Err(PoolError::LineInTwoRegions {
                        line: l.clone(),
                        first: first.clone(),
                        second: r.clone(),
                    });
                }
                if last.is_some_and(|j| j >= i) {
                    return Err(PoolError::MembersOutOfOrder(r.clone()));
                }
                last = Some(i);
            }
        }
        let mut cells: Vec<_> = self.cells.iter().collect();
        cells.sort_by_key(|(c, _)| *c);
        for (c, ls) in cells {
            if let Some(l) = ls.iter().find(|l| !pos.contains_key(l)) {
                return Err(PoolError::CellLineUnknown {
                    cell: c.clone(),
                    line: l.clone(),
                });
            }
        }
        Ok(())
    }

    pub fn shell(&self) -> &Arc<S> {
        &self.shell
    }
    pub fn lines(&self) -> &HashMap<LineId, Arc<L>> {
        &self.lines
    }
    pub fn members(&self) -> &HashMap<RegionId, Vec<LineId>> {
        &self.members
    }
    pub fn cells(&self) -> &HashMap<CellId, Vec<LineId>> {
        &self.cells
    }
    pub fn line_notes(&self) -> &HashMap<LineId, Arc<UnitNotes>> {
        &self.line_notes
    }
    pub fn results(&self) -> &HashMap<RegionId, Arc<UnitNotes>> {
        &self.results
    }
}

impl<L, S> Clone for Pool<L, S> {
    fn clone(&self) -> Self {
        Pool {
            shell: self.shell.clone(),
            lines: self.lines.clone(),
            order: self.order.clone(),
            regions: self.regions.clone(),
            members: self.members.clone(),
            cells: self.cells.clone(),
            score: self.score.clone(),
            line_notes: self.line_notes.clone(),
            results: self.results.clone(),
            select: self.select.clone(),
            region_select: self.region_select.clone(),
        }
    }
}

impl<L, S> std::fmt::Debug for Pool<L, S> {
    // counts only: a page's lines would flood any log
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("lines", &self.lines.len())
            .field("regions", &self.regions.len())
            .field("cells", &self.cells.len())
            .field("line_notes", &self.line_notes.len())
            .field("results", &self.results.len())
            .field("selections", &self.select.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// A pool seen without its line and shell types: what the executor schedules through.
pub trait AnyPool: Send + Sync + std::fmt::Debug {
    fn order(&self) -> &[LineId];
    fn regions(&self) -> &HashMap<RegionId, RegionInfo>;
    fn score(&self, id: &LineId) -> Option<f32>;
    fn selection(&self, name: &str) -> Option<&BTreeSet<LineId>>;
    fn with_selection(&self, name: &str, ids: BTreeSet<LineId>) -> Arc<dyn AnyPool>;
    fn region_selection(&self, name: &str) -> Option<&BTreeSet<RegionId>>;
    fn with_region_selection(&self, name: &str, ids: BTreeSet<RegionId>) -> Arc<dyn AnyPool>;
    /// A new pool with these lines replaced and these notes set; every line must be one of the pool's, of its type.
    #[allow(clippy::type_complexity)]
    fn with_units(
        &self,
        lines: Vec<(LineId, Arc<dyn Any + Send + Sync>, Arc<UnitNotes>)>,
        regions: Vec<(RegionId, Arc<UnitNotes>)>,
    ) -> Result<Arc<dyn AnyPool>, String>;
    /// The pool without the model answers obtained ahead (`UnitNotes::prefetched`), whose requests hold images.
    fn without_requests(&self) -> Arc<dyn AnyPool>;
    fn as_any(&self) -> &dyn Any;
}

impl<L, S> AnyPool for Pool<L, S>
where
    L: Send + Sync + std::fmt::Debug + 'static,
    S: Send + Sync + std::fmt::Debug + 'static,
{
    fn order(&self) -> &[LineId] {
        &self.order
    }
    fn regions(&self) -> &HashMap<RegionId, RegionInfo> {
        &self.regions
    }
    fn score(&self, id: &LineId) -> Option<f32> {
        self.score.get(id).copied()
    }
    fn selection(&self, name: &str) -> Option<&BTreeSet<LineId>> {
        self.select.get(name)
    }
    fn with_selection(&self, name: &str, ids: BTreeSet<LineId>) -> Arc<dyn AnyPool> {
        let mut p = self.clone();
        p.select.insert(name.to_string(), ids);
        Arc::new(p)
    }
    fn region_selection(&self, name: &str) -> Option<&BTreeSet<RegionId>> {
        self.region_select.get(name)
    }
    fn with_region_selection(&self, name: &str, ids: BTreeSet<RegionId>) -> Arc<dyn AnyPool> {
        let mut p = self.clone();
        p.region_select.insert(name.to_string(), ids);
        Arc::new(p)
    }
    fn with_units(
        &self,
        lines: Vec<(LineId, Arc<dyn Any + Send + Sync>, Arc<UnitNotes>)>,
        regions: Vec<(RegionId, Arc<UnitNotes>)>,
    ) -> Result<Arc<dyn AnyPool>, String> {
        let mut p = self.clone();
        for (id, line, notes) in lines {
            if !p.lines.contains_key(&id) {
                return Err(PoolError::UnknownLine(id).to_string());
            }
            let line = line.downcast::<L>().map_err(|_| {
                PoolError::WrongLineType {
                    line: id.clone(),
                    expected: std::any::type_name::<L>(),
                }
                .to_string()
            })?;
            p.lines.insert(id.clone(), line);
            p.line_notes.insert(id, notes);
        }
        for (id, notes) in regions {
            if !p.regions.contains_key(&id) {
                return Err(PoolError::UnknownRegion(id).to_string());
            }
            p.results.insert(id, notes);
        }
        Ok(Arc::new(p))
    }
    fn without_requests(&self) -> Arc<dyn AnyPool> {
        let mut p = self.clone();
        let all = p.line_notes.values_mut().chain(p.results.values_mut());
        for n in all.filter(|n| !n.prefetched.is_empty()) {
            *n = Arc::new(UnitNotes {
                notes: n.notes.clone(),
                prefetched: vec![],
            });
        }
        Arc::new(p)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The lines within `radius` of `id` in page order, `id` included; empty when `id` is not in `order`.
pub fn window<'a>(order: &'a [LineId], id: &LineId, radius: usize) -> &'a [LineId] {
    let Some(i) = order.iter().position(|o| o == id) else {
        return &[];
    };
    &order[i.saturating_sub(radius)..order.len().min(i + radius + 1)]
}

/// A hash of everything `ChatRequest`'s equality compares (texts, roles, image sizes and pixels, `max_tokens`, `regex`): equal requests hash equal.
fn request_key(r: &ChatRequest) -> u64 {
    use archaic_recipes_core::chat::{Content, Part};
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (r.max_tokens, &r.regex, r.messages.len()).hash(&mut h);
    for m in &r.messages {
        std::mem::discriminant(&m.role).hash(&mut h);
        match &m.content {
            Content::Text(t) => (0u8, t).hash(&mut h),
            Content::Parts(ps) => {
                (1u8, ps.len()).hash(&mut h);
                for p in ps {
                    match p {
                        Part::Text(t) => (0u8, t).hash(&mut h),
                        Part::Image(i) => (1u8, i.dimensions(), i.as_raw()).hash(&mut h),
                    }
                }
            }
        }
    }
    h.finish()
}

/// A chat client that answers an equal request from the prefetched replies and sends any other to `inner`.
/// The replies are indexed by a hash of their request; a hit is confirmed by full equality, and among equal requests the first given answers.
pub struct PrefetchChat<'a> {
    inner: Option<&'a dyn ChatClient>,
    ready: HashMap<u64, Vec<&'a Prefetched>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl<'a> PrefetchChat<'a> {
    pub fn new(inner: Option<&'a dyn ChatClient>, ready: Vec<&'a Prefetched>) -> Self {
        let mut index: HashMap<u64, Vec<&'a Prefetched>> = HashMap::new();
        for p in ready {
            index.entry(request_key(&p.req)).or_default().push(p);
        }
        PrefetchChat {
            inner,
            ready: index,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }
    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }
}

impl ChatClient for PrefetchChat<'_> {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        self.chat_many_priority(reqs, None)
    }

    fn chat_many_priority(
        &self,
        reqs: &[ChatRequest],
        priority: Option<i64>,
    ) -> Vec<Result<ChatReply, String>> {
        let mut out: Vec<Option<Result<ChatReply, String>>> = reqs
            .iter()
            .map(|r| {
                let p = self
                    .ready
                    .get(&request_key(r))?
                    .iter()
                    .find(|p| p.req == *r)?;
                Some(Ok(p.reply.clone()))
            })
            .collect();
        let miss: Vec<usize> = (0..reqs.len()).filter(|&i| out[i].is_none()).collect();
        self.hits
            .fetch_add((reqs.len() - miss.len()) as u64, Ordering::Relaxed);
        self.misses.fetch_add(miss.len() as u64, Ordering::Relaxed);
        if !miss.is_empty() {
            let answers = match self.inner {
                None => miss
                    .iter()
                    .map(|_| Err("no model server for a request that was not prefetched".into()))
                    .collect(),
                Some(c) if miss.len() == reqs.len() => c.chat_many_priority(reqs, priority),
                Some(c) => {
                    let sent: Vec<ChatRequest> = miss.iter().map(|&i| reqs[i].clone()).collect();
                    c.chat_many_priority(&sent, priority)
                }
            };
            let (n, mut answers) = (answers.len(), answers.into_iter());
            for &i in &miss {
                out[i] = Some(answers.next().unwrap_or_else(|| {
                    Err(format!(
                        "the model server answered {n} of {} requests",
                        miss.len()
                    ))
                }));
            }
        }
        out.into_iter()
            .map(|o| o.expect("every request is a hit or a miss"))
            .collect()
    }
    /// Raw bodies are never prefetched: straight to `inner`.
    fn chat_raw_many_priority(
        &self,
        bodies: &[serde_json::Value],
        priority: Option<i64>,
    ) -> Vec<Result<serde_json::Value, String>> {
        match self.inner {
            Some(c) => c.chat_raw_many_priority(bodies, priority),
            None => bodies
                .iter()
                .map(|_| Err("no model server for a raw request".into()))
                .collect(),
        }
    }

    fn chat_raw_many(
        &self,
        bodies: &[serde_json::Value],
    ) -> Vec<Result<serde_json::Value, String>> {
        self.chat_raw_many_priority(bodies, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archaic_recipes_core::chat::{Content, Msg, Part, Role};
    use image::RgbImage;
    use std::sync::Mutex;

    fn req(text: &str, px: u8, max_tokens: u32, regex: Option<&str>) -> ChatRequest {
        ChatRequest {
            messages: vec![Msg {
                role: Role::User,
                content: Content::Parts(vec![
                    Part::Text(text.into()),
                    Part::Image(RgbImage::from_pixel(2, 2, image::Rgb([px, 0, 0]))),
                ]),
            }],
            max_tokens,
            regex: regex.map(str::to_string),
        }
    }

    fn reply(text: &str) -> ChatReply {
        ChatReply {
            text: text.into(),
            token_ids: vec![1],
            logprobs: vec![None],
            finish_reason: None,
            prompt_tokens: 3,
        }
    }

    /// Answers "model" and records the priority of each call.
    #[derive(Default)]
    struct Model(Mutex<Vec<(usize, Option<i64>)>>);

    impl ChatClient for Model {
        fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
            self.chat_many_priority(reqs, None)
        }
        fn chat_many_priority(
            &self,
            reqs: &[ChatRequest],
            priority: Option<i64>,
        ) -> Vec<Result<ChatReply, String>> {
            self.0.lock().unwrap().push((reqs.len(), priority));
            reqs.iter().map(|_| Ok(reply("model"))).collect()
        }
    }

    #[test]
    fn prefetch_matches_only_equal_requests() {
        let base = req("a", 1, 10, Some("x"));
        let ready = Prefetched {
            req: base.clone(),
            reply: reply("ready"),
        };
        let model = Model::default();
        let pc = PrefetchChat::new(Some(&model), vec![&ready]);
        let others = [
            req("a", 2, 10, Some("x")),
            req("a", 1, 11, Some("x")),
            req("a", 1, 10, None),
            req("b", 1, 10, Some("x")),
        ];
        for o in &others {
            assert_eq!(pc.chat(o).unwrap().text, "model");
        }
        // the priority is not part of the request: an equal request sent with one still hits
        let out = pc.chat_many_priority(&[base.clone(), others[0].clone()], Some(7));
        assert_eq!(out[0].as_ref().unwrap().text, "ready");
        assert_eq!(out[1].as_ref().unwrap().text, "model");
        assert_eq!((pc.hits(), pc.misses()), (1, 5));
        // only the miss reaches the model, with the caller's priority
        assert_eq!(model.0.lock().unwrap().last(), Some(&(1, Some(7))));
    }

    #[test]
    fn prefetch_finds_each_request_among_many_and_the_first_of_equal_ones() {
        let ready: Vec<Prefetched> = (0..300u32)
            .map(|i| Prefetched {
                req: req(&format!("line {i}"), (i % 7) as u8, 10, Some("x")),
                reply: reply(&format!("r{i}")),
            })
            .chain([Prefetched {
                req: req("line 5", 5, 10, Some("x")),
                reply: reply("second"),
            }])
            .collect();
        let pc = PrefetchChat::new(None, ready.iter().collect());
        for i in (0..300u32).rev() {
            let got = pc.chat(&req(&format!("line {i}"), (i % 7) as u8, 10, Some("x")));
            assert_eq!(got.unwrap().text, format!("r{i}"));
        }
        // equal text, another pixel: a miss
        assert!(pc.chat(&req("line 5", 6, 10, Some("x"))).is_err());
        assert_eq!((pc.hits(), pc.misses()), (300, 1));
    }

    #[test]
    fn prefetch_without_a_model_server_fails_on_a_miss() {
        let ready = Prefetched {
            req: req("a", 1, 10, None),
            reply: reply("ready"),
        };
        let pc = PrefetchChat::new(None, vec![&ready]);
        assert_eq!(pc.chat(&ready.req).unwrap().text, "ready");
        assert_eq!(
            pc.chat(&req("b", 1, 10, None)).unwrap_err(),
            "no model server for a request that was not prefetched"
        );
        assert_eq!((pc.hits(), pc.misses()), (1, 1));
    }

    /// Answers only the first request of a batch.
    struct Short;

    impl ChatClient for Short {
        fn chat_many(&self, _: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
            vec![Ok(reply("one"))]
        }
    }

    #[test]
    fn prefetch_turns_a_short_model_answer_into_errors() {
        let pc = PrefetchChat::new(Some(&Short), vec![]);
        let out = pc.chat_many(&[req("a", 1, 1, None), req("b", 1, 1, None)]);
        assert_eq!(out[0].as_ref().unwrap().text, "one");
        assert_eq!(
            out[1].as_ref().unwrap_err(),
            "the model server answered 1 of 2 requests"
        );
    }

    #[test]
    fn line_ids_refuse_empty_and_inner_whitespace() {
        assert_eq!(
            LineId::try_new(" r1-l2 ").unwrap().as_ref() as &str,
            "r1-l2"
        );
        assert!(LineId::try_new("").is_err());
        assert!(LineId::try_new("  ").is_err());
        assert!(LineId::try_new("r1 l2").is_err());
        assert!(RegionId::try_new("r1\tx").is_err());
        assert!(CellId::try_new("c1").is_ok());
    }

    fn id(s: &str) -> LineId {
        LineId::try_new(s).unwrap()
    }

    fn rid(s: &str) -> RegionId {
        RegionId::try_new(s).unwrap()
    }

    /// Lines l1..l3 in region r1, l4 in no region; cell c1 holds l2.
    fn parts() -> PoolParts<String, String> {
        let ls = ["l1", "l2", "l3", "l4"];
        let info = RegionInfo {
            kind: "text".into(),
            class: None,
            bbox: [0, 0, 10, 10],
        };
        PoolParts {
            shell: "shell".into(),
            lines: ls.map(|l| (id(l), format!("text of {l}"))).into(),
            order: ls.map(id).to_vec(),
            regions: [(rid("r1"), info.clone()), (rid("r2"), info)].into(),
            members: [(rid("r1"), ["l1", "l2", "l3"].map(id).to_vec())].into(),
            cells: [(CellId::try_new("c1").unwrap(), vec![id("l2")])].into(),
            score: [(id("l1"), 0.5)].into(),
        }
    }

    fn page() -> Pool<String, String> {
        Pool::try_new(parts()).unwrap()
    }

    fn refused(edit: impl FnOnce(&mut PoolParts<String, String>)) -> PoolError {
        let mut p = parts();
        edit(&mut p);
        Pool::try_new(p).unwrap_err()
    }

    #[test]
    fn pool_invariants_are_checked_at_construction() {
        assert_eq!(
            refused(|p| p.order.push(id("l9"))),
            PoolError::UnknownLine(id("l9"))
        );
        assert_eq!(
            refused(|p| {
                p.lines.insert(id("l9"), "x".into());
            }),
            PoolError::LineNotInOrder(id("l9"))
        );
        assert_eq!(
            refused(|p| p.order.push(id("l2"))),
            PoolError::DuplicateInOrder(id("l2"))
        );
        assert_eq!(
            refused(|p| {
                p.members.insert(rid("r2"), vec![id("l3"), id("l4")]);
            }),
            PoolError::LineInTwoRegions {
                line: id("l3"),
                first: rid("r1"),
                second: rid("r2")
            }
        );
        assert_eq!(
            refused(|p| {
                p.members.insert(rid("r2"), vec![id("l4"), id("l4")]);
            }),
            PoolError::LineInTwoRegions {
                line: id("l4"),
                first: rid("r2"),
                second: rid("r2")
            }
        );
        assert_eq!(
            refused(|p| p.members.get_mut(&rid("r1")).unwrap().swap(0, 2)),
            PoolError::MembersOutOfOrder(rid("r1"))
        );
        assert_eq!(
            refused(|p| {
                p.members.insert(rid("r2"), vec![id("l9")]);
            }),
            PoolError::MemberNotALine {
                region: rid("r2"),
                line: id("l9")
            }
        );
        assert_eq!(
            refused(|p| {
                p.members.insert(rid("r9"), vec![id("l4")]);
            }),
            PoolError::UnknownRegion(rid("r9"))
        );
        let e = refused(|p| {
            p.cells
                .insert(CellId::try_new("c2").unwrap(), vec![id("l9")]);
        });
        assert_eq!(
            e,
            PoolError::CellLineUnknown {
                cell: CellId::try_new("c2").unwrap(),
                line: id("l9")
            }
        );
        assert!(e.to_string().contains("c2") && e.to_string().contains("l9"));
        // an empty page is a valid pool
        let empty = PoolParts::<String, String> {
            shell: String::new(),
            lines: HashMap::new(),
            order: vec![],
            regions: HashMap::new(),
            members: HashMap::new(),
            cells: HashMap::new(),
            score: HashMap::new(),
        };
        assert!(Pool::try_new(empty).is_ok());
    }

    #[test]
    fn pool_debug_counts_and_hides_lines() {
        let d = format!("{:?}", page());
        assert!(d.contains("lines: 4") && !d.contains("text of"), "{d}");
    }

    #[test]
    fn pool_clone_shares_lines() {
        let p = page();
        let q = p.clone();
        assert!(Arc::ptr_eq(p.shell(), q.shell()));
        assert!(Arc::ptr_eq(&p.lines()[&id("l2")], &q.lines()[&id("l2")]));
        // a selection makes a new pool over the same lines
        let any: &dyn AnyPool = &p;
        let s = any.with_selection("low", [id("l1")].into());
        assert_eq!(s.selection("low").unwrap().len(), 1);
        assert!(any.selection("low").is_none());
        let typed = s.as_any().downcast_ref::<Pool<String, String>>().unwrap();
        assert!(Arc::ptr_eq(
            &p.lines()[&id("l2")],
            &typed.lines()[&id("l2")]
        ));
        assert_eq!(any.score(&id("l1")), Some(0.5));
        assert_eq!(any.score(&id("l2")), None);
    }

    #[test]
    fn with_units_refuses_a_line_of_another_type() {
        let p = page();
        let notes = || {
            Arc::new(UnitNotes {
                notes: serde_json::Map::new(),
                prefetched: vec![],
            })
        };
        let wrong: Arc<dyn Any + Send + Sync> = Arc::new(42u32);
        let e = p
            .with_units(vec![(id("l2"), wrong, notes())], vec![])
            .unwrap_err();
        assert!(e.contains("l2"), "{e}");
        let unknown: Arc<dyn Any + Send + Sync> = Arc::new("x".to_string());
        let e = p
            .with_units(vec![(id("l9"), unknown, notes())], vec![])
            .unwrap_err();
        assert!(e.contains("l9"), "{e}");
        let e = p
            .with_units(vec![], vec![(rid("r9"), notes())])
            .unwrap_err();
        assert_eq!(e, PoolError::UnknownRegion(rid("r9")).to_string());
        // the right type replaces the line and keeps its notes; the original pool is unchanged
        let good: Arc<dyn Any + Send + Sync> = Arc::new("new".to_string());
        let r = rid("r1");
        let q = p
            .with_units(vec![(id("l2"), good, notes())], vec![(r.clone(), notes())])
            .unwrap();
        let q = q.as_any().downcast_ref::<Pool<String, String>>().unwrap();
        assert_eq!(*q.lines()[&id("l2")], "new");
        assert!(q.line_notes().contains_key(&id("l2")) && q.results().contains_key(&r));
        assert_eq!(*p.lines()[&id("l2")], "text of l2");
        assert_eq!(q.validate(), Ok(()));
    }

    #[test]
    fn window_clamps_at_the_page_ends() {
        let order: Vec<_> = ["a", "b", "c", "d", "e"].map(id).to_vec();
        assert_eq!(window(&order, &id("a"), 2), &order[..3]);
        assert_eq!(window(&order, &id("c"), 1), &order[1..4]);
        assert_eq!(window(&order, &id("e"), 9), &order[..]);
        assert_eq!(window(&order, &id("d"), 0), &order[3..4]);
        assert!(window(&order, &id("z"), 1).is_empty());
    }
}
