//! The table pass's grid stage (port of `table_pass.py` and `table_matrix.py`, tasks 8 to 10): OpenCV primitives, page prep, geometry.
pub mod assemble;
pub mod comillas;
pub mod cv;
pub mod dewarp;
pub mod fit;
pub mod geom;
pub mod prep;

pub use assemble::{
    Probability, TablesParams, TablesStats, table_pass, tables, words_outside_alto,
};
pub use comillas::comillas;

/// The Python reads `_rule_slant` (cv2.HoughLinesP) and the book-grid paths only when a Gipuzkoa book template is set
/// (`TABLE_BOOK_K`, which sets `TM.BOOK`); none of that is ported. Task 10's params call this with every key they are given, so a
/// param that would select a book path is an error, never a silent default.
pub fn reject_book_template<'a>(
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<(), crate::TransformError> {
    const BOOK: [&str; 11] = [
        "TABLE_BOOK_K",
        "table_book_k",
        "book_k",
        "BOOK",
        "book",
        "TABLE_BOOK_FRAME",
        "BOOK_GRID",
        "book_grid",
        "BG_OVERRIDE",
        "bg_override",
        "TABLE_SAUVOLA",
    ];
    match keys
        .into_iter()
        .find(|k| BOOK.contains(k) || k.to_ascii_lowercase().starts_with("book_"))
    {
        Some(k) => Err(crate::TransformError::Input(format!(
            "param {k} selects the book-template path of the table pass, which is not ported"
        ))),
        None => Ok(()),
    }
}
