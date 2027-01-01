//! Whether another program has a file, or something in a folder, open.

use std::borrow::Borrow;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Instant;

use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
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
pub(super) const THREADS: usize = 8;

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

/// What the answers so far say of one item.
#[derive(Default)]
struct Found {
    open: AtomicBool,
    doubt: AtomicBool,
    late: AtomicBool,
}

impl Found {
    /// Whether nothing more asked about the item can change what is said of it.
    fn settled(&self) -> bool {
        [&self.open, &self.doubt, &self.late]
            .iter()
            .any(|end| end.load(Ordering::Relaxed))
    }

    fn verdict(&self) -> Result<bool, Untold> {
        if self.open.load(Ordering::Relaxed) {
            return Ok(true);
        }
        // A doubt is one however much time there had been.
        if self.doubt.load(Ordering::Relaxed) {
            return Err(Untold::Doubt);
        }
        if self.late.load(Ordering::Relaxed) {
            return Err(Untold::TooMuch);
        }
        Ok(false)
    }
}

impl Entries {
    /// Asks about one entry, the item itself being the first.
    fn ask(&self, number: usize, ask: &impl Fn(&File) -> io::Result<bool>) -> io::Result<bool> {
        // Looked at again: it can have gone away since its folder was listed.
        let asked = |file: &File| here(file).and_then(|_| ask(file));
        let Some(below) = number.checked_sub(1) else {
            return asked(&self.item);
        };
        let (folder, name) = &self.below[below];
        let file = open_at(
            folder,
            name,
            FILE_READ_ATTRIBUTES,
            SHARE_ALL,
            FILE_OPEN_NO_RECALL,
        )?;
        asked(&file)
    }
}

/// Whether another program has one of the entries of each item open, or runs or maps one. Of
/// each item no more is asked once one is found open. About [`THREADS`] questions are under way
/// at a time, whichever items they are about. `items` are taken one by one, as there is room.
///
/// Windows is asked who uses each entry, through a handle that asks for nothing of the content:
/// it keeps no other program out, whatever that one shares.
pub(super) fn used_each<E: Borrow<Entries> + Send + Sync>(
    items: impl Iterator<Item = Result<E, Untold>>,
    deadline: Instant,
    stop: &Progress,
) -> Vec<Result<bool, Untold>> {
    used_each_by(items, deadline, stop, &others_use)
}

/// [`used_each`] with the question that is put to each entry.
pub(super) fn used_each_by<E: Borrow<Entries> + Send + Sync>(
    items: impl Iterator<Item = Result<E, Untold>>,
    deadline: Instant,
    stop: &Progress,
    ask: &(impl Fn(&File) -> io::Result<bool> + Sync),
) -> Vec<Result<bool, Untold>> {
    // Room for one for each thread: the handles of an item are held only while it is asked about.
    let (jobs, queue) = mpsc::sync_channel::<(Arc<E>, Arc<Found>, usize)>(THREADS);
    let queue = Mutex::new(queue);
    let work = || {
        loop {
            // Not held while the question is asked.
            let job = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
            let Ok((entries, found, number)) = job else {
                break;
            };
            if found.settled() {
                continue;
            }
            if Instant::now() >= deadline || stop.is_cancelled() {
                found.late.store(true, Ordering::Relaxed);
                continue;
            }
            match (*entries).borrow().ask(number, ask) {
                Ok(true) => found.open.store(true, Ordering::Relaxed),
                Ok(false) => {}
                Err(_) => found.doubt.store(true, Ordering::Relaxed),
            }
        }
    };
    let asked: Vec<Result<Arc<Found>, Untold>> = std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(work);
        }
        // Owned here, so that the threads end when all is sent.
        let jobs = jobs;
        items
            .map(|item| {
                let entries = Arc::new(item?);
                let found = Arc::<Found>::default();
                for number in 0..=(*entries).borrow().below.len() {
                    if found.settled() {
                        break;
                    }
                    let job = (Arc::clone(&entries), Arc::clone(&found), number);
                    // The queue lives as long as this function.
                    if jobs.send(job).is_err() {
                        found.late.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                Ok(found)
            })
            .collect()
    });
    asked
        .into_iter()
        .map(|found| found.and_then(|found| found.verdict()))
        .collect()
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
