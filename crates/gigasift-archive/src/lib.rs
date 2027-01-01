//! Turns a folder into a zip archive and proves that the archive is complete.
//! The original files are never changed.
//!
//! The folder is surveyed, the saving estimated, and the archive created:
//!
//! ```no_run
//! use std::fs::{File, Metadata};
//! use std::io;
//! use std::path::Path;
//!
//! use gigasift_archive::{Facts, Options, Platform, check_unchanged, create, estimate, survey};
//! use gigasift_core::scan::Progress;
//!
//! /// Stands in for the answers of the operating system.
//! struct System;
//!
//! impl Platform for System {
//!     fn facts(&self, _: &Path, _: &Metadata) -> io::Result<Facts> {
//!         Ok(Facts {
//!             names: 1,
//!             link: false,
//!             encrypted: false,
//!             cloud: false,
//!             extra_streams: false,
//!             changed: 0,
//!         })
//!     }
//!
//!     fn free_space(&self, _: &Path) -> io::Result<u64> {
//!         Ok(u64::MAX)
//!     }
//!
//!     fn utc_offset(&self, _: i64) -> i32 {
//!         0
//!     }
//!
//!     fn rename_new(&self, _: &File, from: &Path, to: &Path) -> io::Result<()> {
//!         // A real one makes sure that it is the file: see `Platform::rename_new`.
//!         std::fs::hard_link(from, to)?;
//!         std::fs::remove_file(from)
//!     }
//!
//!     fn remove(&self, _: &File, path: &Path) -> io::Result<()> {
//!         // So does this one.
//!         std::fs::remove_file(path)
//!     }
//!
//!     fn lasting_id(&self, _: &File) -> Option<u64> {
//!         None
//!     }
//! }
//!
//! let progress = Progress::default();
//! let folder = survey(Path::new("/data/reports"), &System, &progress)?;
//! let expected = estimate(&folder, &progress)?;
//! println!("about {} bytes saved", expected.saving());
//! // A new counter: the bytes read for the estimate do not count here.
//! let progress = Progress::default();
//! let archive = create(&folder, &expected, &Options::default(), &System, &progress)?;
//! println!("{}", archive.path.display());
//! // Right before moving the originals away:
//! check_unchanged(&folder, &System, &progress)?;
//! # Ok::<(), gigasift_archive::Error>(())
//! ```

mod create;
mod dates;
mod error;
mod estimate;
mod files;
mod in_place;
mod layout;
mod names;
mod platform;
mod publish;
mod recheck;
mod refusal;
mod survey;
#[cfg(test)]
mod testing;
mod verify;
mod write;

pub use create::{Archive, Options, create};
pub use error::{Error, ErrorKind};
pub use estimate::{Estimate, estimate};
pub use in_place::{ReadAt, estimate_in_place};
pub use platform::{Facts, Platform};
pub use recheck::check_unchanged;
pub use refusal::{Reason, Refusal, Refusals};
pub use survey::{Entry, Survey, estimate_without, survey};
