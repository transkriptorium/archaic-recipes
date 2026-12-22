//! One page to many items: what a one-to-many step announces, makes and ends up with.
use crate::value::Value;
use serde_json::{Map, Value as Json, json};

/// One thing a step will make of the page. Two items may share an id, so an item is known by its place in the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Names its file. It is not in the row: put it in `fields` if the list should have it.
    pub id: String,
    /// What its row in the list says besides how it ended. `order`, `status` and `error` are the engine's: a field of that name is dropped.
    pub fields: Map<String, Json>,
}

/// A started one-to-many step: its list first, then item by item on request, from several threads at once.
pub trait Items: Send + Sync {
    fn list(&self) -> &[Item];
    /// The item at `place` in the list; `None` leaves it out.
    fn make(&self, place: usize) -> Result<Option<Value>, String>;
}

/// The memory a step needs, in bytes: for the page as long as it runs, and on top of that for each item, in list order, while it is made.
/// The step's own memory only: the page's input files are counted by the engine. That is, for the page: its pixels, any copy the decoder holds beside them,
/// and a parsed document; for an item: its pixels and its encoded file.
#[derive(Debug, Clone, PartialEq)]
pub struct Needs {
    pub page: u64,
    pub items: Vec<u64>,
}

/// How an item ended.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    /// Made; the fields its row gets, over the item's own (see `Item::fields` for the reserved names).
    Done(Map<String, Json>),
    LeftOut,
    Failed(String),
}

/// What became of each item of a page, by its place in the list.
pub struct Ledger(Vec<(Map<String, Json>, Option<End>)>);

impl Ledger {
    pub fn new(items: &[Item]) -> Self {
        Ledger(items.iter().map(|i| (i.fields.clone(), None)).collect())
    }

    /// Records how the item at `place` ended. A place ends once: a second end is a bug, and the first one stays.
    pub fn tick(&mut self, place: usize, end: End) {
        match self.0.get_mut(place) {
            Some((_, e @ None)) => *e = Some(end),
            _ => debug_assert!(false, "place {place} is ticked twice or not in the list"),
        }
    }

    /// Items that have not ended yet.
    pub fn open(&self) -> usize {
        self.0.iter().filter(|(_, e)| e.is_none()).count()
    }

    /// One row per item in list order: the item's fields, what `End::Done` brought, and the engine's own `order` (from 0), `status` (`done`, `left_out` or
    /// `failed`; none while the item is open) and, when it failed, `error`.
    pub fn rows(&self) -> Vec<Json> {
        self.0
            .iter()
            .enumerate()
            .map(|(order, (fields, end))| {
                let mut row = fields.clone();
                if let Some(End::Done(more)) = end {
                    row.extend(more.clone());
                }
                // last, so a host's column never changes an item's place or state
                row.insert("order".into(), json!(order));
                row.remove("status");
                row.remove("error");
                let status = match end {
                    None => return Json::Object(row),
                    Some(End::Done(_)) => "done",
                    Some(End::LeftOut) => "left_out",
                    Some(End::Failed(e)) => {
                        row.insert("error".into(), json!(e));
                        "failed"
                    }
                };
                row.insert("status".into(), json!(status));
                Json::Object(row)
            })
            .collect()
    }

    /// Items done, left out and failed.
    pub fn counts(&self) -> (usize, usize, usize) {
        self.0
            .iter()
            .fold((0, 0, 0), |(d, l, f), (_, end)| match end {
                Some(End::Done(_)) => (d + 1, l, f),
                Some(End::LeftOut) => (d, l + 1, f),
                Some(End::Failed(_)) => (d, l, f + 1),
                None => (d, l, f),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(v: Json) -> Map<String, Json> {
        v.as_object().unwrap().clone()
    }

    fn items(ids: &[&str]) -> Vec<Item> {
        ids.iter()
            .enumerate()
            .map(|(i, id)| Item {
                id: id.to_string(),
                fields: map(json!({"tile": id, "x": i})),
            })
            .collect()
    }

    #[test]
    fn rows_keep_the_list_order_whatever_ends_first() {
        let mut l = Ledger::new(&items(&["a", "b", "c"]));
        assert_eq!(l.open(), 3);
        l.tick(2, End::Failed("too big".into()));
        assert_eq!(l.open(), 2);
        l.tick(0, End::Done(map(json!({"file": "p/a.png"}))));
        l.tick(1, End::LeftOut);
        assert_eq!((l.open(), l.counts()), (0, (1, 1, 1)));
        assert_eq!(
            l.rows(),
            [
                json!({"order": 0, "tile": "a", "x": 0, "status": "done", "file": "p/a.png"}),
                json!({"order": 1, "tile": "b", "x": 1, "status": "left_out"}),
                json!({"order": 2, "tile": "c", "x": 2, "status": "failed", "error": "too big"}),
            ]
        );
    }

    #[test]
    fn an_items_own_fields_never_change_its_place_or_state() {
        let own = json!({"order": 9, "status": "mine", "error": "mine", "x": 1});
        let item = Item {
            id: "a".into(),
            fields: map(own.clone()),
        };
        let mut l = Ledger::new(&[item.clone(), item.clone(), item]);
        assert_eq!(l.rows()[1], json!({"order": 1, "x": 1}));
        l.tick(0, End::Done(map(own)));
        l.tick(1, End::LeftOut);
        l.tick(2, End::Failed("too big".into()));
        assert_eq!(
            l.rows(),
            [
                json!({"order": 0, "x": 1, "status": "done"}),
                json!({"order": 1, "x": 1, "status": "left_out"}),
                json!({"order": 2, "x": 1, "status": "failed", "error": "too big"}),
            ]
        );
    }

    #[test]
    fn a_second_tick_of_a_place_panics_in_debug_and_is_ignored_in_release() {
        let mut l = Ledger::new(&items(&["a", "b"]));
        l.tick(0, End::LeftOut);
        let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            l.tick(0, End::Failed("late".into()))
        }));
        assert_eq!(again.is_err(), cfg!(debug_assertions));
        assert_eq!((l.open(), l.counts()), (1, (0, 1, 0)));
    }

    #[test]
    fn two_items_with_one_id_are_two_rows() {
        let mut l = Ledger::new(&items(&["a", "a"]));
        l.tick(1, End::LeftOut);
        assert_eq!(l.open(), 1);
        l.tick(0, End::Done(Map::new()));
        let status: Vec<_> = l.rows().iter().map(|r| r["status"].clone()).collect();
        assert_eq!(status, ["done", "left_out"]);
    }
}
