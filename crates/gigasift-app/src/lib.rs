//! Shared application logic.

pub mod change_journal;
pub mod display;
pub mod duplicates;
pub mod host;
mod journal;
pub mod map;
pub mod programs;
pub mod removal;
mod rows;
mod search;
mod selection;
mod session;
pub mod settings;
pub mod shrink;
pub mod suggest;
pub mod text;
mod worker;

pub use journal::JournalPage;
pub use rows::{Page, Row, RowCells, RowKey, SortColumn, SortOrder, Viewport, share_of};
pub use selection::{CheckState, SelectionSummary};
pub use session::{
    Command, Envelope, Event, PathAction, Phase, Problem, RetainedScan, RowMove, ScanInfo,
    ScanProgress, SearchState, Submit, ToIgnore, ViewState, Warning, WindowApp, start_worker,
};
