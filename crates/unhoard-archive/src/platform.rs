//! What the caller knows about files and volumes and `std` does not.

use std::fs::{File, Metadata};
use std::io;
use std::path::Path;

pub trait Platform: Sync {
    /// Must neither follow a link nor read the contents of the entry.
    ///
    /// Look at `metadata` first: it comes from the directory listing (except for
    /// the chosen folder), and only there is a cloud placeholder visible before
    /// an open recalls it. Such a placeholder must be reported without being opened.
    fn facts(&self, path: &Path, metadata: &Metadata) -> io::Result<Facts>;

    /// Bytes that can still be written under `folder`.
    fn free_space(&self, folder: &Path) -> io::Result<u64>;

    /// Seconds to add to UTC to get the local time at that moment: zip dates are local.
    fn utc_offset(&self, unix_seconds: i64) -> i32;

    /// The archive is written under its temporary name and is about to be checked. `file` is
    /// the handle it was written through, still open, which tells which file it is whatever
    /// has the name by now. A caller that has to know the archive stays as checked closes it,
    /// keeps the same file from being written to, and returns a handle to check it through;
    /// with none, what has the name is checked. It must stay free to be renamed and removed.
    fn written(&self, _temporary: &Path, _file: File) -> Option<File> {
        None
    }

    /// Renames a file to a name that must be free, in one atomic system call that
    /// fails with [`io::ErrorKind::AlreadyExists`] if `to` exists: `MoveFileExW`
    /// without `MOVEFILE_REPLACE_EXISTING` on Windows, `renamex_np` with
    /// `RENAME_EXCL` on macOS.
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Facts {
    /// Names the file has on its volume (hard links).
    pub names: u64,
    /// Also set for reparse points that `std` does not report as symbolic links.
    pub link: bool,
    pub encrypted: bool,
    /// A placeholder whose contents would have to be downloaded.
    pub cloud: bool,
    /// Has named data streams, which an archive would drop. `Zone.Identifier`,
    /// the "downloaded from the internet" mark, does not count: it may be lost.
    pub extra_streams: bool,
    /// An opaque stamp that differs after any change to the entry.
    pub changed: i64,
}
