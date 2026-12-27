use std::io::{self, Read, Seek};

use unhoard_core::tree::NodeId;

/// The files of the tree, as the caller reads them from the disk.
pub trait Source: Sync {
    type File: Read + Seek;

    /// Fails if the path no longer leads to the file with this node's file id.
    fn open(&self, node: NodeId) -> io::Result<Self::File>;

    fn stamp(&self, file: &Self::File) -> io::Result<Stamp>;

    /// Names in a directory as they are on the disk now. Used only before a deletion.
    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>>;
}

/// The state of a file, in the units of the system: only compared for equality.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub size: u64,
    pub modified: i64,
    pub changed: i64,
}
