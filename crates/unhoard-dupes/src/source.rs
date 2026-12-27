use std::io::{self, Read, Seek};

use unhoard_core::tree::NodeId;

/// The files of the tree, as the caller reads them from the disk.
///
/// [`verify`](crate::verify) trusts these answers before a deletion.
pub trait Source: Sync {
    type File: Read + Seek;

    /// Fails if the path no longer leads to the file with this node's file id.
    /// It must also refuse a cloud placeholder: reading one downloads it.
    fn open(&self, node: NodeId) -> io::Result<Self::File>;

    fn stamp(&self, file: &Self::File) -> io::Result<Stamp>;

    /// Names in a directory as they are on the disk now, encoded as in the
    /// tree. Used only before a deletion. Fails, as [`open`](Self::open) does,
    /// if the path no longer leads to the directory with this node's file id.
    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>>;

    /// Whether a file or directory holds data that reading its content does not
    /// cover: on Windows an alternate stream other than `Zone.Identifier`, on
    /// macOS a resource fork. Fails as [`open`](Self::open) does.
    fn has_extra_data(&self, node: NodeId) -> io::Result<bool>;
}

/// The state of a file, in the units of the system: only compared for equality.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub size: u64,
    pub modified: i64,
    /// The system's own record of the last change, which programs cannot set
    /// back: `ChangeTime` or a change counter on Windows, `ctime` on Unix. A
    /// copy of `modified` would miss a change that restores the date.
    pub changed: i64,
}
