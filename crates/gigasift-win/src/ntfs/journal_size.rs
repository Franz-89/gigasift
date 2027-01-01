//! How far a change journal can grow, and the only thing this program does to one: let it grow
//! further.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use gigasift_app::change_journal::{ChangeJournal, Enlargement, JournalError};
use gigasift_core::scan::ScanError;
use windows_sys::Win32::Foundation::{
    ERROR_DISK_FULL, ERROR_INVALID_FUNCTION, ERROR_JOURNAL_DELETE_IN_PROGRESS,
    ERROR_JOURNAL_NOT_ACTIVE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    CREATE_USN_JOURNAL_DATA, FSCTL_CREATE_USN_JOURNAL, FSCTL_QUERY_USN_JOURNAL, USN_JOURNAL_DATA_V0,
};

use super::reader::{geometry, is_one_of};
use crate::volume::{QuietErrors, volume_name};

/// The journal of the NTFS volume mounted at `root`.
pub fn change_journal(root: &str) -> Result<ChangeJournal, JournalError> {
    let _quiet = QuietErrors::new();
    geometry(root).map_err(|error| match error {
        ScanError::AccessDenied => JournalError::Denied,
        ScanError::Io(error) => failure(&error),
        _ => JournalError::Failed,
    })?;
    query(&open(root, false)?)
}

/// Lets the journal grow as far as the user confirmed. `free` is the free space of the volume.
pub fn enlarge_change_journal(
    root: &str,
    asked: &Enlargement,
    free: u64,
) -> Result<ChangeJournal, JournalError> {
    let _quiet = QuietErrors::new();
    let volume = open(root, true)?;
    let before = query(&volume)?;
    asked.check(before, free)?;
    let input = CREATE_USN_JOURNAL_DATA {
        MaximumSize: asked.to(),
        // What goes at a time once the limit is reached, as large a part as Windows itself uses.
        AllocationDelta: asked.to() / 4,
    };
    let mut written = 0;
    // For a journal that exists this changes only its limits: what it holds stays.
    // SAFETY: the handle is open and not overlapped, `input` is readable for its size, and there
    // is no output.
    let changed = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            FSCTL_CREATE_USN_JOURNAL,
            (&raw const input).cast(),
            size_of_val(&input) as u32,
            ptr::null_mut(),
            0,
            &mut written,
            ptr::null_mut(),
        )
    };
    if changed == 0 {
        return Err(failure(&io::Error::last_os_error()));
    }
    let after = query(&volume)?;
    if after.id != before.id || after.limit < asked.to() {
        return Err(JournalError::Failed);
    }
    Ok(after)
}

fn open(root: &str, write: bool) -> Result<File, JournalError> {
    let name = volume_name(root).map_err(|error| failure(&error))?;
    OpenOptions::new()
        .read(true)
        .write(write)
        .open(name.trim_end_matches('\\'))
        .map_err(|error| failure(&error))
}

fn query(volume: &File) -> Result<ChangeJournal, JournalError> {
    let mut answer = USN_JOURNAL_DATA_V0::default();
    let mut written = 0;
    // SAFETY: the handle is open and not overlapped, and `answer`, a structure of integers, is
    // writable for its size.
    let asked = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            FSCTL_QUERY_USN_JOURNAL,
            ptr::null(),
            0,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut written,
            ptr::null_mut(),
        )
    };
    if asked == 0 {
        return Err(failure(&io::Error::last_os_error()));
    }
    if (written as usize) < size_of_val(&answer) {
        return Err(JournalError::Failed);
    }
    Ok(ChangeJournal {
        id: answer.UsnJournalID,
        limit: answer.MaximumSize,
    })
}

fn failure(error: &io::Error) -> JournalError {
    let absent = [
        ERROR_JOURNAL_NOT_ACTIVE,
        ERROR_JOURNAL_DELETE_IN_PROGRESS,
        ERROR_INVALID_FUNCTION,
    ];
    if error.kind() == io::ErrorKind::PermissionDenied {
        JournalError::Denied
    } else if is_one_of(error, &absent) {
        JournalError::Absent
    } else if is_one_of(error, &[ERROR_DISK_FULL]) {
        JournalError::NoSpace
    } else {
        JournalError::Failed
    }
}
