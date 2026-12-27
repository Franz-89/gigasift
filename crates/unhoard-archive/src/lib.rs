//! Turns a folder into a zip archive and proves that the archive is complete.
//! The original files are never changed.

mod error;
mod names;
mod platform;
mod refusal;
mod survey;

pub use error::{Error, ErrorKind};
pub use platform::{Facts, Platform};
pub use refusal::{Reason, Refusal, Refusals};
pub use survey::{Entry, Survey, survey};
