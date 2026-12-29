//! Whether another program has a file, or something in a folder, open.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use unhoard_core::record::Flags;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN_NO_RECALL, FileProcessIdsUsingFileInformation, NtQueryInformationFile,
};
use windows_sys::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FileAttributeTagInfo,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::core::NTSTATUS;

use crate::relative::{SHARE_ALL, nt_result, open_at};
use crate::reparse::is_away;
use crate::walk::{BUFFER_WORDS, Listing, Read, flags, query};

/// Each entry is asked about on its own, and one question takes Windows tens of milliseconds
/// where many programs run, so a folder with more gets no answer.
pub(super) const MOST_ENTRIES: u64 = 500;

/// Windows answers each question on its own, and several at a time.
const THREADS: usize = 8;

/// Why there is no telling.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Untold {
    /// More than is looked through, or the time is up.
    TooMuch,
    /// It could not be looked at, or is not as it was.
    Doubt,
}

/// What a folder is opened with to be listed.
pub(super) const FOLDER_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;

/// An item and, if it is a folder, all that is in it. Every folder is held open, so that what is
/// asked about is what was listed, whatever takes its path meanwhile.
pub(super) struct Entries {
    item: File,
    /// Each with the folder that lists it.
    below: Vec<(Arc<File>, OsString)>,
}

/// What an open entry is, as the flags of a scan say it. Fails where not all of it is on this disk.
pub(super) fn here(file: &File) -> io::Result<Flags> {
    let attributes = file.metadata()?.file_attributes();
    let tag = if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        0
    } else {
        // SAFETY: the information class fills this type, which is made of integers only.
        let info: Option<FILE_ATTRIBUTE_TAG_INFO> = unsafe { query(file, FileAttributeTagInfo) };
        info.ok_or_else(io::Error::last_os_error)?.ReparseTag
    };
    if is_away(attributes, tag) {
        return Err(io::Error::other("not all of it is on this disk"));
    }
    Ok(flags(attributes, tag))
}

/// Lists `item`, a folder of which was opened with [`FOLDER_ACCESS`]. No link is followed, and
/// nothing that is away is listed. Too much is more than `most` entries, itself included.
pub(super) fn entries(item: File, most: u64, deadline: Instant) -> Result<Entries, Untold> {
    let doubt = |_| Untold::Doubt;
    let listable = |found: Flags| found.contains(Flags::DIRECTORY) && !found.contains(Flags::LINK);
    let mut below = Vec::new();
    let mut folders = Vec::new();
    if listable(here(&item).map_err(doubt)?) {
        // Its own handle, as the listing moves along with it.
        let folder = crate::relative::reopen(&item, FOLDER_ACCESS, SHARE_ALL, FILE_OPEN_NO_RECALL);
        folders.push(Arc::new(folder.map_err(doubt)?));
    }
    let mut buffer = vec![0u64; BUFFER_WORDS];
    while let Some(folder) = folders.pop() {
        let mut listing = Listing::new(true);
        loop {
            if Instant::now() >= deadline {
                return Err(Untold::TooMuch);
            }
            let listed = match listing.read(&folder, &mut buffer).map_err(doubt)? {
                Read::Entries(listed, 0) => listed,
                Read::Entries(..) => return Err(Untold::Doubt),
                Read::IdsRefused => continue,
                Read::End => break,
            };
            for entry in listed {
                if is_away(entry.attributes, entry.tag) {
                    return Err(Untold::Doubt);
                }
                if below.len() as u64 + 2 > most {
                    return Err(Untold::TooMuch);
                }
                if listable(flags(entry.attributes, entry.tag)) {
                    let inner = open_at(
                        &folder,
                        &entry.name,
                        FOLDER_ACCESS,
                        SHARE_ALL,
                        FILE_OPEN_NO_RECALL,
                    )
                    .map_err(doubt)?;
                    if !listable(here(&inner).map_err(doubt)?) {
                        return Err(Untold::Doubt);
                    }
                    folders.push(Arc::new(inner));
                }
                below.push((Arc::clone(&folder), entry.name));
            }
        }
    }
    Ok(Entries { item, below })
}

/// Whether another program has one of the entries open, or runs or maps one. Stops at the first
/// that is open.
///
/// Windows is asked who uses each, through a handle that asks for nothing of the content: it
/// keeps no other program out, whatever that one shares.
pub(super) fn used(entries: &Entries, deadline: Instant) -> Result<bool, Untold> {
    let next = AtomicUsize::new(0);
    let open = AtomicBool::new(false);
    let doubt = AtomicBool::new(false);
    let late = AtomicBool::new(false);
    // Looked at again: it can have gone away since its folder was listed.
    let asked = |file: &File| here(file).and_then(|_| others_use(file));
    let ask = || {
        while ![&open, &doubt, &late]
            .iter()
            .any(|end| end.load(Ordering::Relaxed))
        {
            let number = next.fetch_add(1, Ordering::Relaxed);
            if number > entries.below.len() {
                break;
            }
            if Instant::now() >= deadline {
                late.store(true, Ordering::Relaxed);
                break;
            }
            // The item itself comes first.
            let answer = match number.checked_sub(1) {
                None => asked(&entries.item),
                Some(below) => {
                    let (folder, name) = &entries.below[below];
                    let file = open_at(
                        folder,
                        name,
                        FILE_READ_ATTRIBUTES,
                        SHARE_ALL,
                        FILE_OPEN_NO_RECALL,
                    );
                    file.and_then(|file| asked(&file))
                }
            };
            match answer {
                Ok(true) => open.store(true, Ordering::Relaxed),
                Ok(false) => {}
                Err(_) => doubt.store(true, Ordering::Relaxed),
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..THREADS.min(entries.below.len() + 1) {
            scope.spawn(ask);
        }
        ask();
    });
    if open.into_inner() {
        return Ok(true);
    }
    // A doubt is one however much time there had been.
    if doubt.into_inner() {
        return Err(Untold::Doubt);
    }
    if late.into_inner() {
        return Err(Untold::TooMuch);
    }
    Ok(false)
}

/// Whether a process other than this one has the file open with access to its content, or has
/// mapped it, or works in it. Only NTFS and ReFS on this computer are known to answer truly: a
/// server says that nobody has, whoever does.
fn others_use(file: &File) -> io::Result<bool> {
    // The count, and after it the ids of the processes.
    let mut answer = [0usize; 64];
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open and synchronous, and both outputs are writable, the second for
    // the size passed.
    let result: NTSTATUS = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &mut status,
            answer.as_mut_ptr().cast(),
            size_of_val(&answer) as u32,
            FileProcessIdsUsingFileInformation,
        )
    };
    // More than fit, so more than this one alone.
    if result == STATUS_INFO_LENGTH_MISMATCH {
        return Ok(true);
    }
    nt_result(result)?;
    // SAFETY: takes nothing and cannot fail.
    let own = unsafe { GetCurrentProcessId() } as usize;
    let count = answer[0] as u32 as usize;
    let ids = answer[1..].get(..count).ok_or(io::ErrorKind::InvalidData)?;
    Ok(ids.iter().any(|&id| id != own))
}
