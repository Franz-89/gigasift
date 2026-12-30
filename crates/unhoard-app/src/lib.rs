//! Shared application logic.

pub mod display;
pub mod host;
mod rows;
mod search;
mod session;
pub mod text;
mod worker;

pub use rows::{Page, Row, RowCells, RowKey, SortColumn, SortOrder, Viewport, parent_share};
pub use session::{
    Command, Envelope, Event, PathAction, Phase, Problem, RetainedScan, RowMove, ScanInfo,
    ScanProgress, SearchState, Submit, ViewState, Warning, WindowApp, start_worker,
};
