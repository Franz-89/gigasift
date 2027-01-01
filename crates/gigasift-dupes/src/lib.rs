//! Finds files and folders with the same content. It never deletes anything.
//!
//! The caller gives access to the files through [`Source`]: [`find`] compares
//! them, and [`verify`] checks again each copy just before it is deleted.
//!
//! A program for Windows does not delete by itself what is found here: `operate`
//! in `gigasift_win::act` does that, with these checks and those of the places
//! that must stay. What follows is for whoever writes the like for another
//! system.
//!
//! ```no_run
//! use gigasift_core::{scan::Progress, tree::Tree};
//! use gigasift_dupes::{Options, Source, find, verify};
//!
//! fn clean<S: Source>(tree: &Tree, disk: &S) {
//!     let options = Options::default();
//!     let Ok(report) = find(tree, disk, &options, &[], &Progress::default()) else {
//!         return;
//!     };
//!     for group in &report.groups {
//!         let mut doomed = group.members.clone();
//!         doomed.retain(|&member| member != group.keep);
//!         let progress = Progress::default();
//!         let Ok(checked) = verify(tree, disk, group, group.keep, &doomed, &progress) else {
//!             continue;
//!         };
//!         for copy in checked.iter().filter(|copy| copy.outcome.is_ok()) {
//!             // Delete `copy.node` now.
//!         }
//!     }
//! }
//! ```

mod bits;
mod find;
mod fingerprint;
mod folders;
mod groups;
mod keep;
mod options;
mod parallel;
mod read;
mod seen;
mod select;
mod source;
#[cfg(test)]
mod testing;
mod verify;

pub use find::{Cancelled, Group, Kind, Report, find};
pub use fingerprint::{Fingerprint, Unread, UnreadCause};
pub use groups::{AlreadyApplied, remove_gone};
pub use keep::KeepReason;
pub use options::Options;
pub use seen::Sums;
pub use source::{Source, Stamp};
pub use verify::{Checked, Mismatch, VerifyError, verify};
