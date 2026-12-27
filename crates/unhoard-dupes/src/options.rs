use std::num::NonZeroUsize;

use unhoard_core::tree::NodeId;

const DEFAULT_MIN_SIZE: u64 = 1 << 20;

/// What to search and how. Ids that are not in the tree are ignored.
#[derive(Clone, Copy, Debug)]
pub struct Options<'a> {
    /// The folder to search; the whole tree if `None`.
    pub within: Option<NodeId>,
    /// Left out of the search with everything below them.
    pub excluded: &'a [NodeId],
    /// Downloads, desktop and temporary folders: a worse place for the copy to keep.
    pub transient: &'a [NodeId],
    /// Smallest logical size of a duplicate file. Empty files never count.
    pub min_size: u64,
    /// Files read at the same time, 64 at most: one suits a hard disk.
    pub readers: NonZeroUsize,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            within: None,
            excluded: &[],
            transient: &[],
            min_size: DEFAULT_MIN_SIZE,
            readers: NonZeroUsize::MIN,
        }
    }
}
