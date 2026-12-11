pub mod abbr;
pub mod alto_merge;
pub mod alto_v4;
pub mod chat;
pub mod finalise;
pub mod layout_fix;
pub mod pil;
pub mod read_lines;
pub mod tables;
pub mod text;
pub mod tokenizer;
pub mod watermark;

pub use alto_merge::{LayoutRegion, MergeStats, alto_merge};
pub use alto_v4::alto_to_v4;
pub use finalise::{Provenance, finalise};
pub use layout_fix::{
    LayoutClient, LayoutFixParams, LayoutFixStats, Part, Region, layout_fix, layout_fix_until,
};

pub use abbr::{AbbrOut, AbbrParams, abbr};
pub use read_lines::{ReadLinesOut, ReadLinesParams, read_lines};
pub use tables::{TablesParams, TablesStats, tables};
pub use watermark::{Class, WatermarkStats, classify, watermark};

#[derive(Debug, thiserror::Error)]
pub enum TransformError {
    #[error("xml: {0}")]
    Xml(String),
    #[error("{0}")]
    Input(String),
}
