//! `relabel_content`: an original PP-DocLayout block TYPE="content" becomes `P.content_type` (a layout_fix synthetic block, TAGREFS SYN_*, keeps it).
use super::{Counts, LayoutFixParams, bump, text_lines};
use crate::alto_merge::El;

pub(crate) fn relabel_content(root: &mut El, p: &LayoutFixParams) -> Counts {
    fn walk(e: &mut El, p: &LayoutFixParams, st: &mut Counts) {
        if e.name == "TextBlock"
            && e.get("TYPE") == Some("content")
            && !e.get("TAGREFS").unwrap_or("").starts_with("SYN_")
        {
            e.set("TYPE", p.content_type.clone());
            bump(st, "content_relabelled", 1);
            bump(st, "content_relabelled_lines", text_lines(e).count() as u64);
        }
        e.kids.iter_mut().for_each(|k| walk(k, p, st));
    }
    let mut st = Counts::new();
    walk(root, p, &mut st);
    st
}
