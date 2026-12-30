//! Shared application logic.

pub mod display;
pub mod host;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "The worker will use the folder projection.")
)]
mod rows;
pub mod text;

pub use rows::{Page, Row, RowCells, RowKey, SortColumn, SortOrder, Viewport, parent_share};
