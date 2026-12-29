//! Opening the surveyed files.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

use crate::error::{Error, ErrorKind, entry_failure};
use crate::survey::Entry;

#[cfg(windows)]
pub(crate) const FILE_SHARE_READ: u32 = 0x1;
#[cfg(windows)]
pub(crate) const FILE_SHARE_DELETE: u32 = 0x4;

/// Opens a surveyed file, failing if it is no longer what the survey saw.
pub(crate) fn open_surveyed(path: &Path, entry: &Entry) -> Result<File, Error> {
    let failure = |e| entry_failure(path, e);
    // Before opening: a pipe put in its place would block, a link lead elsewhere.
    if !fs::symlink_metadata(path).map_err(failure)?.is_file() {
        return Err(ErrorKind::Changed(path.to_owned()).into());
    }
    let file = open_for_reading(path).map_err(failure)?;
    check_same(&file, path, entry)?;
    Ok(file)
}

/// Fails if the size or date of the open file is no longer what the survey saw.
pub(crate) fn check_same(file: &File, path: &Path, entry: &Entry) -> Result<(), Error> {
    let failure = |e| entry_failure(path, e);
    let metadata = file.metadata().map_err(failure)?;
    if metadata.len() != entry.size() || metadata.modified().map_err(failure)? != entry.modified() {
        return Err(ErrorKind::Changed(path.to_owned()).into());
    }
    Ok(())
}

/// On Windows, fails while another program has the file open for writing.
pub(crate) fn open_for_reading(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    }
    options.open(path)
}
