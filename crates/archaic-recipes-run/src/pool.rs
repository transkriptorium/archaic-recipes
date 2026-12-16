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

/// A page as lines keyed by id plus a shell `S` (the page without its lines). Cloning shares every line, note and the shell.
#[derive(Debug)]
pub struct Pool<L, S> {
    pub shell: Arc<S>,
    pub lines: HashMap<LineId, Arc<L>>,
    /// Page line order.
    pub order: Vec<LineId>,
    pub regions: HashMap<RegionId, RegionInfo>,
    /// Each region's lines, in line order.
    pub members: HashMap<RegionId, Vec<LineId>>,
    pub cells: HashMap<CellId, Vec<LineId>>,
    pub score: HashMap<LineId, f32>,
    pub line_notes: HashMap<LineId, Arc<UnitNotes>>,
    /// Per-region results (figure descriptions, table structure).
    pub results: HashMap<RegionId, Arc<UnitNotes>>,
    /// Named line selections, as a policy node writes them.
    pub select: BTreeMap<String, BTreeSet<LineId>>,
}

impl<L, S> Pool<L, S> {
    pub fn new(shell: S) -> Self {
        Pool {
            shell: Arc::new(shell),
            lines: HashMap::new(),
            order: vec![],
            regions: HashMap::new(),
            members: HashMap::new(),
            cells: HashMap::new(),
            score: HashMap::new(),
            line_notes: HashMap::new(),
            results: HashMap::new(),
            select: BTreeMap::new(),
        }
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
        }
    }
}

/// A pool seen without its line and shell types: what the executor schedules through.
pub trait AnyPool: Send + Sync + std::fmt::Debug {
    fn order(&self) -> &[LineId];
    fn regions(&self) -> &HashMap<RegionId, RegionInfo>;
    fn score(&self, id: &LineId) -> Option<f32>;
    fn selection(&self, name: &str) -> Option<&BTreeSet<LineId>>;
    fn with_selection(&self, name: &str, ids: BTreeSet<LineId>) -> Arc<dyn AnyPool>;
    /// A new pool with these lines replaced and these notes set; every line must be one of the pool's, of its type.
    #[allow(clippy::type_complexity)]
    fn with_units(
        &self,
        lines: Vec<(LineId, Arc<dyn Any + Send + Sync>, UnitNotes)>,
        regions: Vec<(RegionId, UnitNotes)>,
    ) -> Result<Arc<dyn AnyPool>, String>;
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
    fn with_units(
        &self,
        lines: Vec<(LineId, Arc<dyn Any + Send + Sync>, UnitNotes)>,
        regions: Vec<(RegionId, UnitNotes)>,
    ) -> Result<Arc<dyn AnyPool>, String> {
        let mut p = self.clone();
        for (id, line, notes) in lines {
            if !p.lines.contains_key(&id) {
                return Err(format!("line {id} is not in the pool"));
            }
            let line = line
                .downcast::<L>()
                .map_err(|_| format!("line {id} is not a {} line", std::any::type_name::<L>()))?;
            p.lines.insert(id.clone(), line);
            p.line_notes.insert(id, Arc::new(notes));
        }
        for (id, notes) in regions {
            if !p.regions.contains_key(&id) {
                return Err(format!("region {id} is not in the pool"));
            }
            p.results.insert(id, Arc::new(notes));
        }
        Ok(Arc::new(p))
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

/// A chat client that answers an equal request from the prefetched replies and sends any other to `inner`.
pub struct PrefetchChat<'a> {
    inner: Option<&'a dyn ChatClient>,
    ready: Vec<&'a Prefetched>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl<'a> PrefetchChat<'a> {
    pub fn new(inner: Option<&'a dyn ChatClient>, ready: Vec<&'a Prefetched>) -> Self {
        PrefetchChat {
            inner,
            ready,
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
                let p = self.ready.iter().find(|p| p.req == *r)?;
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
            for (i, a) in miss.into_iter().zip(answers) {
                out[i] = Some(a);
            }
        }
        out.into_iter()
            .map(|o| o.expect("every request is a hit or a miss"))
            .collect()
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

    fn page() -> Pool<String, String> {
        let mut p = Pool::new("shell".to_string());
        for l in ["l1", "l2", "l3"] {
            p.lines.insert(id(l), Arc::new(format!("text of {l}")));
            p.order.push(id(l));
        }
        let r = RegionId::try_new("r1").unwrap();
        p.regions.insert(
            r.clone(),
            RegionInfo {
                kind: "text".into(),
                class: None,
                bbox: [0, 0, 10, 10],
            },
        );
        p.members.insert(r, p.order.clone());
        p.score.insert(id("l1"), 0.5);
        p
    }

    #[test]
    fn pool_clone_shares_lines() {
        let p = page();
        let q = p.clone();
        assert!(Arc::ptr_eq(&p.shell, &q.shell));
        assert!(Arc::ptr_eq(&p.lines[&id("l2")], &q.lines[&id("l2")]));
        // a selection makes a new pool over the same lines
        let any: &dyn AnyPool = &p;
        let s = any.with_selection("low", [id("l1")].into());
        assert_eq!(s.selection("low").unwrap().len(), 1);
        assert!(any.selection("low").is_none());
        let typed = s.as_any().downcast_ref::<Pool<String, String>>().unwrap();
        assert!(Arc::ptr_eq(&p.lines[&id("l2")], &typed.lines[&id("l2")]));
        assert_eq!(any.score(&id("l1")), Some(0.5));
        assert_eq!(any.score(&id("l2")), None);
    }

    #[test]
    fn with_units_refuses_a_line_of_another_type() {
        let p = page();
        let notes = || UnitNotes {
            notes: serde_json::Map::new(),
            prefetched: vec![],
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
        // the right type replaces the line and keeps its notes; the original pool is unchanged
        let good: Arc<dyn Any + Send + Sync> = Arc::new("new".to_string());
        let r = RegionId::try_new("r1").unwrap();
        let q = p
            .with_units(vec![(id("l2"), good, notes())], vec![(r.clone(), notes())])
            .unwrap();
        let q = q.as_any().downcast_ref::<Pool<String, String>>().unwrap();
        assert_eq!(*q.lines[&id("l2")], "new");
        assert!(q.line_notes.contains_key(&id("l2")) && q.results.contains_key(&r));
        assert_eq!(*p.lines[&id("l2")], "text of l2");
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
