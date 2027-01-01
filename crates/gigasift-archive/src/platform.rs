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

    /// The archive is all written, under its temporary name, and is about to be
    /// checked. `file` is the handle it was made with. The one returned must be of
    /// the same file, whatever has the name by now: the archive is checked,
    /// renamed and removed through it.
    ///
    /// A caller that has to know that the archive stays as checked exchanges the
    /// handle for one that keeps others from writing. If that fails, any handle of
    /// the file will do.
    fn written(&self, _temporary: &Path, file: File) -> File {
        file
    }

    /// Gives the file that `file` is a handle of the name `to`, which must be free,
    /// in one atomic system call that fails with [`io::ErrorKind::AlreadyExists`]
    /// if `to` exists. The file was made as `from`, but somebody else may have put
    /// another one there, which must be left alone.
    ///
    /// Windows renames through the handle. macOS and Linux rename by path only,
    /// with `renamex_np` and `RENAME_EXCL` or `renameat2` and `RENAME_NOREPLACE`.
    /// Look there right before that `from` leads to the file of the handle, by
    /// device and inode, and fail if not. Look right after that `to` does: if not,
    /// give what is there its old name back with the same call, and fail; if that
    /// call fails too, leave it, with both paths in the error. A file put there
    /// between the look and the call has the other name for that moment.
    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()>;

    /// Removes the file that `file` is a handle of, made as `path`, where another
    /// one can be by now, which must be left alone.
    ///
    /// Windows removes through the handle. macOS and Linux remove by path only: look
    /// there right before that `path` leads to the file of the handle, by device and
    /// inode, and fail with [`io::ErrorKind::NotFound`] if not. A file put there
    /// between the look and the call is lost, which no call can rule out.
    fn remove(&self, file: &File, path: &Path) -> io::Result<()>;

    /// The number of an open file on its volume. `None` in doubt, and where a
    /// number does not stay with its file.
    fn lasting_id(&self, file: &File) -> Option<u64>;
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
