use std::io::{self, Read, Seek};

use gigasift_core::tree::NodeId;

/// The files of the tree, as the caller reads them from the disk.
///
/// [`verify`](crate::verify) trusts these answers before a deletion.
pub trait Source: Sync {
    type File: Read + Seek;

    /// Fails if the path no longer leads to the file with this node's file id.
    /// It must also refuse a cloud placeholder: reading one downloads it.
    fn open(&self, node: NodeId) -> io::Result<Self::File>;

    fn stamp(&self, file: &Self::File) -> io::Result<Stamp>;

    /// The date of a stamp as the scan has it in the tree: in seconds since 1970, `i64::MIN` for
    /// none. The search leaves out a file with another date than in the tree, as it was written
    /// to since the scan. So it leaves out each file for which a server tells another second in a
    /// listing than of the open file, also after a new scan.
    fn modified(&self, stamp: &Stamp) -> i64;

    /// Whether this id of the tree stays with its file as long as the file exists, and is given to
    /// no other after it. On FAT and exFAT an id is the place of an entry in its folder, and some
    /// ids are made up by the scan: neither lasts.
    ///
    /// A file whose id lasts is known again by it, wherever it is by then; any other by its path.
    /// So a wrong yes can cost the last copy: another file of the same size and date that was
    /// given the id of a copy counts as that copy, which stays, and the real last one is deleted.
    /// A wrong no costs that a copy that was moved or renamed no longer counts, and that another
    /// file of the same size and date that came to its path does.
    fn lasting_id(&self, file_id: u64) -> bool;

    /// Names in a directory as they are on the disk now, encoded as in the
    /// tree. Used only before a deletion. Fails, as [`open`](Self::open) does,
    /// if the path no longer leads to the directory with this node's file id.
    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>>;

    /// Whether a file or directory holds data that reading its content does not
    /// cover: on Windows an alternate stream other than `Zone.Identifier`, on
    /// macOS a resource fork. Fails as [`open`](Self::open) does.
    fn has_extra_data(&self, node: NodeId) -> io::Result<bool>;
}

/// The state of a file, in the units of the system: compared for equality, and with the tree by
/// what [`Source::modified`] makes of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub size: u64,
    pub modified: i64,
    /// The system's own record of the last change, which programs cannot set
    /// back: `ChangeTime` or a change counter on Windows, `ctime` on Unix. A
    /// copy of `modified` would miss a change that restores the date.
    pub changed: i64,
}
