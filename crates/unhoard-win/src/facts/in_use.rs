//! Whether anything has a file, or something in a folder, open.

use std::fs::{self, Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
};

use crate::relative::SHARE_ALL;
use crate::reparse::is_away;

/// Each entry is opened on its own, so a folder with more gets no answer.
pub(super) const MOST_ENTRIES: u64 = 20_000;

/// Whether `path`, or anything below it, cannot be opened for deletion because something has it
/// open. `None` if that cannot be told of everything, or there are more than `most` entries.
/// Stops at the first that is open. No link is followed, and nothing that is away is opened.
pub(super) fn in_use(path: &Path, most: u64) -> Option<bool> {
    let metadata = fs::symlink_metadata(path).ok()?;
    let mut folders = Vec::new();
    let mut doubt = false;
    let mut seen = 1;
    match look(path, &metadata, &mut folders) {
        Ok(true) => return Some(true),
        Ok(false) => {}
        Err(_) => return None,
    }
    while let Some(folder) = folders.pop() {
        let Ok(listing) = fs::read_dir(&folder) else {
            doubt = true;
            continue;
        };
        for child in listing {
            seen += 1;
            if seen > most {
                return None;
            }
            // From the listing, which opens nothing.
            let looked = child.and_then(|child| Ok((child.path(), child.metadata()?)));
            match looked.and_then(|(path, metadata)| look(&path, &metadata, &mut folders)) {
                Ok(true) => return Some(true),
                Ok(false) => {}
                // Gone since it was listed, so nothing has it open.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => doubt = true,
            }
        }
    }
    (!doubt).then_some(false)
}

/// Whether the entry is open. A folder that is to be listed is added to `folders`.
fn look(path: &Path, metadata: &Metadata, folders: &mut Vec<PathBuf>) -> io::Result<bool> {
    if is_away(metadata.file_attributes(), 0) {
        return Err(io::Error::other("not all of it is on this disk"));
    }
    // Held for this instant alone, and nothing is asked of the content.
    let opened = OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(SHARE_ALL)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path);
    match opened {
        Ok(_) => {
            if metadata.is_dir() && !metadata.is_symlink() {
                folders.push(path.to_path_buf());
            }
            Ok(false)
        }
        Err(error) => match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => Ok(true),
            _ => Err(error),
        },
    }
}
