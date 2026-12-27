//! Finds files and folders with the same content. It never deletes anything.

mod bits;
mod find;
mod fingerprint;
mod options;
mod parallel;
mod read;
mod select;
mod source;
#[cfg(test)]
mod testing;

pub use find::{Cancelled, Group, Kind, Report, find};
pub use fingerprint::{Fingerprint, Unread, UnreadCause};
pub use options::Options;
pub use source::{Source, Stamp};
