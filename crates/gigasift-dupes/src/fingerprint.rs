//! What a search learns about each file, and keeps for the next one.

use std::io;

use gigasift_core::tree::NodeId;

use crate::Stamp;

/// Digests of one file, valid as long as its stamp stays the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fingerprint {
    pub file_id: u64,
    pub stamp: Stamp,
    /// BLAKE3 of the size and of the first and last bytes, cut short.
    pub edges: [u8; 16],
    /// BLAKE3 of the whole content, if it was needed.
    pub full: Option<[u8; 32]>,
}

/// A file that could not be compared.
#[derive(Debug)]
pub struct Unread {
    pub node: NodeId,
    pub cause: UnreadCause,
}

#[derive(Debug)]
pub enum UnreadCause {
    /// The file is not the one the tree describes, or changed while being read.
    Changed,
    Io(io::Error),
}

/// Fingerprints of an earlier search, searchable by file id.
pub(crate) struct Known<'a> {
    all: &'a [Fingerprint],
    by_file_id: Vec<usize>,
}

impl<'a> Known<'a> {
    pub(crate) fn new(all: &'a [Fingerprint]) -> Self {
        let mut by_file_id: Vec<usize> = (0..all.len()).collect();
        by_file_id.sort_unstable_by_key(|&i| all[i].file_id);
        Self { all, by_file_id }
    }

    /// An entry that still describes the file, with a full digest if any has one.
    pub(crate) fn matching(&self, file_id: u64, stamp: Stamp) -> Option<Fingerprint> {
        let first = self
            .by_file_id
            .partition_point(|&i| self.all[i].file_id < file_id);
        self.by_file_id[first..]
            .iter()
            .map(|&i| self.all[i])
            .take_while(|print| print.file_id == file_id)
            .filter(|print| print.stamp == stamp)
            .max_by_key(|print| print.full.is_some())
    }

    /// The entries of every file that is not among `examined`, which is sorted.
    pub(crate) fn unexamined(&self, examined: &[u64]) -> impl Iterator<Item = Fingerprint> {
        self.all
            .iter()
            .copied()
            .filter(|print| examined.binary_search(&print.file_id).is_err())
    }
}
