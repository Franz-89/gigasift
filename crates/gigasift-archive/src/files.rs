//! Opening the surveyed files.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::Path;

use crate::error::{Error, ErrorKind, entry_failure};
use crate::survey::Entry;

#[cfg(windows)]
pub(crate) const FILE_SHARE_READ: u32 = 0x1;
#[cfg(windows)]
pub(crate) const FILE_SHARE_DELETE: u32 = 0x4;

/// Opens a surveyed file, failing if it is no longer what the survey saw. One that
/// is only in the cloud by now is not read, which would download it.
pub(crate) fn open_surveyed(path: &Path, entry: &Entry) -> Result<File, Error> {
    let failure = |e| entry_failure(path, e);
    // Before opening: a pipe put in its place would block, a link lead elsewhere.
    let listed = fs::symlink_metadata(path).map_err(failure)?;
    if !listed.is_file() || is_away(&listed) {
        return Err(ErrorKind::Changed(path.to_owned()).into());
    }
    let file = open_for_reading(path).map_err(failure)?;
    if is_away(&file.metadata().map_err(failure)?) {
        return Err(ErrorKind::Changed(path.to_owned()).into());
    }
    check_same(&file, path, entry)?;
    Ok(file)
}

/// Whether not all of the file is on this disk, as far as its metadata tell.
fn is_away(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    return recalls(std::os::windows::fs::MetadataExt::file_attributes(metadata));
    #[cfg(target_os = "macos")]
    return is_dataless(std::os::macos::fs::MetadataExt::st_flags(metadata));
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = metadata;
        false
    }
}

#[cfg(windows)]
fn recalls(attributes: u32) -> bool {
    // As old storage software marks what it took away, and anybody can.
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let away = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    attributes & away != 0
}

#[cfg(target_os = "macos")]
fn is_dataless(flags: u32) -> bool {
    const SF_DATALESS: u32 = 0x4000_0000;
    flags & SF_DATALESS != 0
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

/// On Windows, fails while another program has the file open for writing, and
/// fetches nothing from the cloud.
pub(crate) fn open_for_reading(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_OPEN_NO_RECALL: u32 = 0x10_0000;
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_on_the_disk_is_not_away() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file");
        fs::write(&path, "text").unwrap();
        let file = open_for_reading(&path).unwrap();
        assert!(!is_away(&file.metadata().unwrap()));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_opening_or_reading_would_fetch_is_away() {
        // The same as `gigasift-win` is tested with: the two go by the same bits.
        // Archive, and synced but kept on the disk.
        for here in [0x20, 0x8_0020] {
            assert!(!recalls(here), "{here:x}");
        }
        // Offline, and what asks for a recall.
        for away in [0x1000, 0x4_0020, 0x40_0020, 0x50_0420] {
            assert!(recalls(away), "{away:x}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_without_its_data_is_away() {
        assert!(!is_dataless(0x20));
        assert!(is_dataless(0x4000_0020));
    }
}
