//! Entries that keep a folder from being archived faithfully.

use std::path::{Path, PathBuf};

/// Refusals kept with their path; the rest are only counted.
const LISTED: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Link,
    /// A file with more than one hard link.
    SeveralNames,
    Encrypted,
    Cloud,
    ExtraStreams,
    NotUnicode,
    /// A name that another program would extract differently, or not at all.
    AmbiguousName,
    /// Neither a file nor a folder.
    Special,
    /// The path inside the archive is longer than a zip entry can hold.
    NameTooLong,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Refusal {
    pub path: PathBuf,
    pub reason: Reason,
}

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Refusals {
    listed: Vec<Refusal>,
    total: u64,
}

impl Refusals {
    /// The first refusals found.
    pub fn listed(&self) -> &[Refusal] {
        &self.listed
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub(crate) fn add(&mut self, path: &Path, reason: Reason) {
        self.total = self.total.saturating_add(1);
        if self.listed.len() < LISTED {
            self.listed.push(Refusal {
                path: path.to_owned(),
                reason,
            });
        }
    }
}
