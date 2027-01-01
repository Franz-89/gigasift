//! Differences between a tree and the disk, held apart from the buffers they were read from.

use crate::record::{Flags, Link, Record};

/// A [`Link`] that owns its name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OwnedLink {
    pub parent_id: u64,
    pub name: Vec<u8>,
}

/// A [`Record`] that owns its links.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OwnedRecord {
    pub file_id: u64,
    pub links: Vec<OwnedLink>,
    pub logical: u64,
    pub allocated: u64,
    /// Unix seconds.
    pub modified: i64,
    pub flags: Flags,
}

impl OwnedRecord {
    /// Lends the record to code that takes a [`Record`], whose links are borrowed.
    pub fn with_record<R>(&self, f: impl FnOnce(&Record<'_>) -> R) -> R {
        let links: Vec<Link<'_>> = self
            .links
            .iter()
            .map(|link| Link {
                parent_id: link.parent_id,
                name: &link.name,
            })
            .collect();
        f(&Record {
            file_id: self.file_id,
            links: &links,
            logical: self.logical,
            allocated: self.allocated,
            modified: self.modified,
            flags: self.flags,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Change {
    /// Creates, updates, renames or moves: replaces every name of the file.
    Set(OwnedRecord),
    Remove {
        file_id: u64,
    },
}
