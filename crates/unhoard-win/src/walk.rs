//! Scanning directory by directory, for what the index of a volume cannot be read for.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{self, MaybeUninit, offset_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::{Tree, TreeBuilder};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE,
    ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_NOT_READY, ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FULL_DIR_INFO, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_STANDARD_INFO, FileFullDirectoryInfo,
    FileFullDirectoryRestartInfo, FileIdExtdDirectoryInfo, FileIdInfo, FileStandardInfo,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemServices::{
    FILE_SUPPORTS_HARD_LINKS, IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK,
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::volume::{DriveKind, Volume};

/// The tree's id of the scanned folder; entries are numbered from the next one.
const ROOT_ID: u64 = 0;
/// One read of a directory, in 8-byte units so that entries are aligned.
const BUFFER_WORDS: usize = 8 * 1024;
const MAX_THREADS: usize = 256;

/// Scans a folder, or a volume, by listing its directories.
pub struct WalkScanner {
    pub root: PathBuf,
    pub threads: usize,
}

/// Threads suited to the disk: seeking disks slow down when asked for many places at once.
pub fn default_threads(volume: &Volume) -> usize {
    if volume.kind == DriveKind::Network {
        4
    } else if volume.kind == DriveKind::Removable || volume.rotational == Some(true) {
        2
    } else {
        let cores = thread::available_parallelism().map_or(1, |cores| cores.get());
        cores.saturating_mul(2).min(32)
    }
}

/// The most memory this process has had in use, in bytes; zero if Windows does not say.
pub fn peak_memory() -> u64 {
    let size = mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = MaybeUninit::<PROCESS_MEMORY_COUNTERS>::zeroed();
    // SAFETY: the pseudo handle of this process is always valid and `counters` is writable
    // for the size passed.
    let read = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), counters.as_mut_ptr(), size) };
    if read == 0 {
        return 0;
    }
    // SAFETY: plain integers, zeroed before the call filled them.
    unsafe { counters.assume_init() }.PeakWorkingSetSize as u64
}

impl Scanner for WalkScanner {
    fn scan(&self, progress: &Progress) -> Result<ScanOutcome, ScanError> {
        let taken_at = unix_now();
        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let root = absolute(&self.root)?;
        let opened = verbatim(&root);
        // Followed even if it is a junction: it is what the user chose.
        let directory = open_directory(&opened, 0).map_err(open_error)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() {
            return Err(ScanError::Unsupported(format!(
                "{} is not a folder",
                root.display()
            )));
        }
        let volume = volume_facts(&directory)?;

        let mut builder = TreeBuilder::new(ROOT_ID, root.as_os_str().as_encoded_bytes());
        builder.add(&Record {
            file_id: ROOT_ID,
            links: &[],
            logical: 0,
            allocated: 0,
            modified: unix_time(metadata.last_write_time() as i64),
            flags: flags(metadata.file_attributes(), 0) | Flags::DIRECTORY,
        });
        let walk = Walk {
            progress,
            hard_links: volume.hard_links,
            state: Mutex::new(State {
                builder,
                ids: HashMap::new(),
                next_id: ROOT_ID + 1,
                pending: Vec::new(),
                busy: 0,
                stopped: false,
                unreadable: 0,
            }),
            changed: Condvar::new(),
        };

        // Here, so that a root that cannot be listed is an error and not an empty result.
        let mut buffer = vec![0u64; BUFFER_WORDS];
        walk.list(&directory, &Arc::new(opened.clone()), ROOT_ID, &mut buffer)
            .map_err(open_error)?;
        drop(directory);
        walk.run(self.threads.clamp(1, MAX_THREADS))?;

        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let state = walk
            .state
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        // A drive unplugged on the way would otherwise look like many closed folders.
        if state.unreadable > 0 {
            open_directory(&opened, 0).map_err(open_error)?;
        }
        let tree = state.builder.finish();
        Ok(ScanOutcome {
            unreadable: state.unreadable.saturating_add(tree.skipped()),
            tree,
            meta: SnapshotMeta {
                volume_id: volume.id,
                taken_at,
                cursor: Vec::new(),
            },
            method: Method::Walk,
        })
    }

    fn refresh(
        &self,
        _tree: &mut Tree,
        _meta: &mut SnapshotMeta,
        _progress: &Progress,
    ) -> Result<Refresh, ScanError> {
        Ok(Refresh::FullScanNeeded(FullScanReason::NotSupported))
    }
}

/// A directory that is still to be listed.
struct Pending {
    /// Shared by the directories next to each other, so that the queue stays small.
    parent: Arc<OsString>,
    name: OsString,
    id: u64,
    /// Whether opening it must go through its reparse point, as for a cloud folder.
    follow: bool,
}

struct State {
    builder: TreeBuilder,
    /// The tree's id of every file seen, by the file system's id.
    ids: HashMap<[u8; 16], u64>,
    next_id: u64,
    /// A stack: going deep first keeps it short.
    pending: Vec<Pending>,
    /// Workers that may still add to `pending`.
    busy: usize,
    stopped: bool,
    unreadable: u64,
}

struct Walk<'a> {
    progress: &'a Progress,
    /// Without them a repeated id is not a second name of a file.
    hard_links: bool,
    state: Mutex<State>,
    changed: Condvar,
}

/// Marks a worker as idle again, however it stops being busy.
struct Busy<'a, 'b>(&'a Walk<'b>);

impl Drop for Busy<'_, '_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.busy -= 1;
        // A worker that panicked must not leave the others waiting for its directories.
        state.stopped |= thread::panicking();
        if state.stopped || (state.busy == 0 && state.pending.is_empty()) {
            self.0.changed.notify_all();
        }
    }
}

impl Walk<'_> {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lists every pending directory, and those found on the way, on `threads` threads.
    fn run(&self, threads: usize) -> Result<(), ScanError> {
        thread::scope(|scope| {
            let mut workers = Vec::with_capacity(threads);
            let mut failure = None;
            for _ in 0..threads {
                match thread::Builder::new().spawn_scoped(scope, || self.work()) {
                    Ok(worker) => workers.push(worker),
                    // Fewer threads only make the scan slower.
                    Err(error) => {
                        failure = Some(ScanError::Io(error));
                        break;
                    }
                }
            }
            if !workers.is_empty() {
                failure = None;
            }
            for worker in workers {
                if worker.join().is_err() {
                    failure = Some(ScanError::Io(io::Error::other("a scan thread failed")));
                }
            }
            failure.map_or(Ok(()), Err)
        })
    }

    fn work(&self) {
        let mut buffer = vec![0u64; BUFFER_WORDS];
        loop {
            let next = {
                let mut state = self.lock();
                loop {
                    state.stopped |= self.progress.is_cancelled();
                    if state.stopped {
                        break None;
                    }
                    if let Some(next) = state.pending.pop() {
                        state.busy += 1;
                        break Some(next);
                    }
                    if state.busy == 0 {
                        break None;
                    }
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            let Some(next) = next else {
                self.changed.notify_all();
                return;
            };
            let _busy = Busy(self);
            let path = Arc::new(join(&next.parent, &next.name));
            // A junction put here since the listing is opened itself, not what it points to.
            let through = if next.follow {
                0
            } else {
                FILE_FLAG_OPEN_REPARSE_POINT
            };
            let listed = open_directory(&path, through)
                .and_then(|directory| self.list(&directory, &path, next.id, &mut buffer));
            if listed.is_err() {
                self.lock().unreadable += 1;
            }
        }
    }

    /// Adds the entries of one open directory, a buffer at a time.
    fn list(
        &self,
        directory: &File,
        path: &Arc<OsString>,
        id: u64,
        buffer: &mut [u64],
    ) -> io::Result<()> {
        let mut class = Class::Extended;
        let mut first = true;
        let mut damaged = false;
        while !self.progress.is_cancelled() {
            if let Err(error) = read_entries(directory, class.of(first), buffer) {
                let code = error.raw_os_error().map(|code| code as u32);
                match code {
                    Some(ERROR_NO_MORE_FILES) => break,
                    // What an empty directory without `.` and `..` may answer.
                    Some(ERROR_FILE_NOT_FOUND) if first => break,
                    Some(
                        ERROR_INVALID_PARAMETER
                        | ERROR_NOT_SUPPORTED
                        | ERROR_INVALID_LEVEL
                        | ERROR_INVALID_FUNCTION,
                    ) if first && class == Class::Extended => {
                        class = Class::Full;
                        continue;
                    }
                    _ => return Err(error),
                }
            }
            first = false;
            let (mut entries, whole) = parse(bytes(buffer), class);
            for entry in &mut entries {
                if entry.needs_real_size()
                    && let Some(allocated) = real_size(&join(path, &entry.name))
                {
                    entry.allocated = allocated;
                }
            }
            self.add(&entries, path, id);
            damaged |= !whole;
        }
        if damaged {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn add(&self, entries: &[Entry], path: &Arc<OsString>, parent_id: u64) {
        let mut guard = self.lock();
        let state = &mut *guard;
        let waiting = state.pending.len();
        let mut allocated = 0u64;
        for entry in entries {
            let directory = entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
            let flags = flags(entry.attributes, entry.tag);
            let known = entry.file_id.filter(|_| self.hard_links && !directory);
            let (id, extra) = match known.and_then(|key| state.ids.get(&key)) {
                Some(&id) => (id, true),
                None => {
                    let id = state.next_id;
                    state.next_id += 1;
                    if let Some(key) = known {
                        state.ids.insert(key, id);
                    }
                    (id, false)
                }
            };
            if !extra {
                allocated = allocated.saturating_add(entry.allocated);
            }
            state.builder.add(&Record {
                file_id: id,
                links: &[Link {
                    parent_id,
                    name: entry.name.as_encoded_bytes(),
                }],
                // The size of a directory is that of its own bookkeeping, not of any content.
                logical: if directory { 0 } else { entry.logical },
                allocated: entry.allocated,
                modified: entry.modified,
                flags,
            });
            if directory && !flags.contains(Flags::LINK) {
                state.pending.push(Pending {
                    parent: Arc::clone(path),
                    name: entry.name.clone(),
                    id,
                    follow: entry.attributes
                        & (FILE_ATTRIBUTE_REPARSE_POINT
                            | FILE_ATTRIBUTE_RECALL_ON_OPEN
                            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                        != 0,
                });
            }
        }
        let found = state.pending.len() > waiting;
        drop(guard);
        if found {
            self.changed.notify_all();
        }
        self.progress.add_items(entries.len() as u64);
        self.progress.add_bytes(allocated);
    }
}

/// How directories are listed: with file ids, or without where the file system has none.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    Extended,
    Full,
}

impl Class {
    fn of(self, first: bool) -> FILE_INFO_BY_HANDLE_CLASS {
        match self {
            Self::Extended => FileIdExtdDirectoryInfo,
            // The listing with ids has been refused on this handle: start over.
            Self::Full if first => FileFullDirectoryRestartInfo,
            Self::Full => FileFullDirectoryInfo,
        }
    }
}

/// What a listing says about one name.
#[derive(Debug)]
struct Entry {
    name: OsString,
    /// `None` where the file system gives no stable id.
    file_id: Option<[u8; 16]>,
    attributes: u32,
    /// The reparse tag, zero if the entry is not a reparse point.
    tag: u32,
    logical: u64,
    allocated: u64,
    modified: i64,
}

impl Entry {
    /// Whether the listed allocation can be wrong. Files compressed for programs show no
    /// attribute at all, only content that takes no space.
    fn needs_real_size(&self) -> bool {
        const SPECIAL: u32 = FILE_ATTRIBUTE_SPARSE_FILE
            | FILE_ATTRIBUTE_COMPRESSED
            | FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        self.attributes & FILE_ATTRIBUTE_DIRECTORY == 0
            && !flags(self.attributes, self.tag).contains(Flags::LINK)
            && (self.attributes & SPECIAL != 0 || (self.allocated == 0 && self.logical > 0))
    }
}

fn flags(attributes: u32, tag: u32) -> Flags {
    let reparse = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    let cloud_tag = reparse && tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD;
    let recall = FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    [
        (attributes & FILE_ATTRIBUTE_DIRECTORY != 0, Flags::DIRECTORY),
        (
            reparse && matches!(tag, IO_REPARSE_TAG_MOUNT_POINT | IO_REPARSE_TAG_SYMLINK),
            Flags::LINK,
        ),
        (cloud_tag || attributes & recall != 0, Flags::CLOUD),
        (
            attributes & FILE_ATTRIBUTE_COMPRESSED != 0,
            Flags::COMPRESSED,
        ),
        (attributes & FILE_ATTRIBUTE_SYSTEM != 0, Flags::SYSTEM),
        (attributes & FILE_ATTRIBUTE_HIDDEN != 0, Flags::HIDDEN),
    ]
    .into_iter()
    .filter(|&(set, _)| set)
    .fold(Flags::default(), |all, (_, flag)| all | flag)
}

/// The entries in one filled buffer, `.` and `..` left out. The second value is false if
/// something in it could not be understood: a server may send anything.
fn parse(buffer: &[u8], class: Class) -> (Vec<Entry>, bool) {
    // The two layouts agree up to the size of the extended attributes.
    let name_at = match class {
        Class::Extended => offset_of!(FILE_ID_EXTD_DIR_INFO, FileName),
        Class::Full => offset_of!(FILE_FULL_DIR_INFO, FileName),
    };
    let mut entries = Vec::new();
    let mut whole = true;
    let mut rest = buffer;
    loop {
        if rest.len() < name_at {
            return (entries, false);
        }
        let next = u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset)) as usize;
        let length = u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, FileNameLength)) as usize;
        let Some(name) = rest[name_at..].get(..length) else {
            return (entries, false);
        };
        let name: Vec<u16> = name
            .as_chunks::<2>()
            .0
            .iter()
            .map(|unit| u16::from_le_bytes(*unit))
            .collect();

        let dots = matches!(name[..], [0x2e] | [0x2e, 0x2e]);
        // A separator would make the path lead somewhere else.
        let usable = !name.is_empty()
            && !name
                .iter()
                .any(|&unit| unit == 0 || unit == u16::from(b'\\') || unit == u16::from(b'/'));
        whole &= dots || usable;
        if !dots && usable {
            let attributes = u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, FileAttributes));
            let reparse = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            let (tag, file_id) = match class {
                Class::Extended => {
                    let mut id = [0; 16];
                    id.copy_from_slice(&rest[offset_of!(FILE_ID_EXTD_DIR_INFO, FileId)..][..16]);
                    (
                        u32_at(rest, offset_of!(FILE_ID_EXTD_DIR_INFO, ReparsePointTag)),
                        // All zeros or all ones stand for "no id".
                        Some(id).filter(|id| *id != [0; 16] && *id != [0xff; 16]),
                    )
                }
                // Without ids, the size of the extended attributes holds the tag.
                Class::Full => (u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, EaSize)), None),
            };
            let size = |at| u64::try_from(i64_at(rest, at)).unwrap_or(0);
            entries.push(Entry {
                name: OsString::from_wide(&name),
                file_id,
                attributes,
                tag: if reparse { tag } else { 0 },
                logical: size(offset_of!(FILE_FULL_DIR_INFO, EndOfFile)),
                allocated: size(offset_of!(FILE_FULL_DIR_INFO, AllocationSize)),
                modified: unix_time(i64_at(rest, offset_of!(FILE_FULL_DIR_INFO, LastWriteTime))),
            });
        }
        if next == 0 {
            return (entries, whole);
        }
        match rest.get(next..) {
            Some(after) => rest = after,
            None => return (entries, false),
        }
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    let mut value = [0; 4];
    value.copy_from_slice(&bytes[at..at + 4]);
    u32::from_le_bytes(value)
}

fn i64_at(bytes: &[u8], at: usize) -> i64 {
    let mut value = [0; 8];
    value.copy_from_slice(&bytes[at..at + 8]);
    i64::from_le_bytes(value)
}

fn bytes(buffer: &[u64]) -> &[u8] {
    // SAFETY: the same memory, and every byte of an integer is a valid `u8`.
    unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), mem::size_of_val(buffer)) }
}

fn read_entries(
    directory: &File,
    class: FILE_INFO_BY_HANDLE_CLASS,
    buffer: &mut [u64],
) -> io::Result<()> {
    // Entries of an earlier read must not be taken for new ones.
    buffer.fill(0);
    // SAFETY: the handle is open and `buffer` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            directory.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            mem::size_of_val(buffer) as u32,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_directory(path: &OsStr, extra_flags: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | extra_flags)
        .open(path)
}

/// The space a file takes, asked without reading it and so without downloading it.
fn real_size(path: &OsStr) -> Option<u64> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)
        .ok()?;
    let mut info = MaybeUninit::<FILE_STANDARD_INFO>::zeroed();
    // SAFETY: the handle is open and `info` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            info.as_mut_ptr().cast(),
            mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if read == 0 {
        return None;
    }
    // SAFETY: integers and booleans that are zero or were set by the call.
    u64::try_from(unsafe { info.assume_init() }.AllocationSize).ok()
}

struct VolumeFacts {
    id: u64,
    hard_links: bool,
}

/// About the volume that holds an open directory.
fn volume_facts(directory: &File) -> Result<VolumeFacts, ScanError> {
    let mut serial = 0;
    let mut features = 0;
    // SAFETY: the handle is open, the two outputs are writable and the others may be null.
    let read = unsafe {
        GetVolumeInformationByHandleW(
            directory.as_raw_handle(),
            ptr::null_mut(),
            0,
            &mut serial,
            ptr::null_mut(),
            &mut features,
            ptr::null_mut(),
            0,
        )
    };
    // Some network file systems do not answer: their files then count name by name.
    let (serial, features) = if read == 0 {
        (0, 0)
    } else {
        (serial, features)
    };

    let mut info = MaybeUninit::<FILE_ID_INFO>::zeroed();
    // SAFETY: the handle is open and `info` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            directory.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    // SAFETY: plain integers, zeroed before the call.
    let long = unsafe { info.assume_init() }.VolumeSerialNumber;
    Ok(VolumeFacts {
        // The same number as for the volume list: 64 bits where the file system has them.
        id: if read != 0 && long != 0 {
            long
        } else {
            u64::from(serial)
        },
        hard_links: features & FILE_SUPPORTS_HARD_LINKS != 0,
    })
}

/// The full path, with `C:` meaning the drive and not the current directory on it.
pub fn absolute(path: &Path) -> io::Result<PathBuf> {
    match path.as_os_str().as_encoded_bytes() {
        [letter, b':'] if letter.is_ascii_alphabetic() => {
            Ok(format!("{}:\\", *letter as char).into())
        }
        _ => std::path::absolute(path),
    }
}

/// The `\\?\` spelling, which has no length limit and takes names as they are.
fn verbatim(absolute: &Path) -> OsString {
    let units: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let separator = u16::from(b'\\');
    let (prefix, rest) = match units[..] {
        [a, b, c, ..]
            if a == separator
                && b == separator
                && (c == u16::from(b'?') || c == u16::from(b'.')) =>
        {
            ("", &units[..])
        }
        [a, b, ..] if a == separator && b == separator => (r"\\?\UNC\", &units[2..]),
        _ => (r"\\?\", &units[..]),
    };
    let mut path = OsString::from(prefix);
    path.push(OsString::from_wide(rest));
    path
}

/// By hand: `PathBuf::push` would let a name such as `C:` replace the path.
fn join(directory: &OsStr, name: &OsStr) -> OsString {
    let mut path = OsString::with_capacity(directory.len() + 1 + name.len());
    path.push(directory);
    if !directory.as_encoded_bytes().ends_with(b"\\") {
        path.push("\\");
    }
    path.push(name);
    path
}

fn open_error(error: io::Error) -> ScanError {
    let gone = [
        ERROR_NOT_READY,
        ERROR_BAD_NETPATH,
        ERROR_BAD_NET_NAME,
        ERROR_INVALID_DRIVE,
        ERROR_INVALID_NAME,
    ];
    match error.raw_os_error() {
        Some(code) if gone.contains(&(code as u32)) => ScanError::NotFound,
        _ => error.into(),
    }
}

/// From hundreds of nanoseconds since 1601; zero means unknown.
fn unix_time(file_time: i64) -> i64 {
    const TO_1970: i64 = 116_444_736_000_000_000;
    if file_time <= 0 {
        return i64::MIN;
    }
    (file_time - TO_1970).div_euclid(10_000_000)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;

    use super::*;

    /// One entry as the system would lay it out.
    fn raw(class: Class, name: &str, attributes: u32, tag: u32, id: u8, next: u32) -> Vec<u8> {
        let name_at = match class {
            Class::Extended => offset_of!(FILE_ID_EXTD_DIR_INFO, FileName),
            Class::Full => offset_of!(FILE_FULL_DIR_INFO, FileName),
        };
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut bytes = vec![0; (name_at + name.len()).next_multiple_of(8)];
        let mut put = |at: usize, value: &[u8]| bytes[at..at + value.len()].copy_from_slice(value);
        put(0, &next.to_le_bytes());
        put(
            offset_of!(FILE_FULL_DIR_INFO, EndOfFile),
            &10i64.to_le_bytes(),
        );
        put(
            offset_of!(FILE_FULL_DIR_INFO, AllocationSize),
            &16i64.to_le_bytes(),
        );
        put(
            offset_of!(FILE_FULL_DIR_INFO, FileAttributes),
            &attributes.to_le_bytes(),
        );
        put(
            offset_of!(FILE_FULL_DIR_INFO, FileNameLength),
            &(name.len() as u32).to_le_bytes(),
        );
        match class {
            Class::Extended => {
                put(
                    offset_of!(FILE_ID_EXTD_DIR_INFO, ReparsePointTag),
                    &tag.to_le_bytes(),
                );
                put(offset_of!(FILE_ID_EXTD_DIR_INFO, FileId), &[id; 16]);
            }
            Class::Full => put(offset_of!(FILE_FULL_DIR_INFO, EaSize), &tag.to_le_bytes()),
        }
        put(name_at, &name);
        bytes
    }

    #[test]
    fn both_layouts_are_read() {
        for (class, id) in [(Class::Extended, Some([7; 16])), (Class::Full, None)] {
            let size = raw(class, "..", 0, 0, 0, 0).len() as u32;
            let mut buffer = raw(class, "..", FILE_ATTRIBUTE_DIRECTORY, 0, 1, size);
            buffer.extend(raw(
                class,
                "link",
                FILE_ATTRIBUTE_REPARSE_POINT,
                IO_REPARSE_TAG_SYMLINK,
                7,
                0,
            ));

            let (entries, whole) = parse(&buffer, class);

            assert!(whole, "{class:?}");
            assert_eq!(entries.len(), 1, "{class:?}");
            assert_eq!(entries[0].name, "link");
            assert_eq!(entries[0].file_id, id);
            assert_eq!(entries[0].tag, IO_REPARSE_TAG_SYMLINK);
            assert_eq!((entries[0].logical, entries[0].allocated), (10, 16));
        }
    }

    #[test]
    fn missing_ids_are_not_ids() {
        for byte in [0, 0xff] {
            let buffer = raw(Class::Extended, "a", FILE_ATTRIBUTE_NORMAL, 0, byte, 0);

            assert_eq!(parse(&buffer, Class::Extended).0[0].file_id, None);
        }
    }

    #[test]
    fn malformed_buffers_are_reported_without_a_panic() {
        let good = raw(Class::Extended, "a", 0, 0, 1, 0);
        let outside = raw(Class::Extended, "a", 0, 0, 1, u32::MAX);
        let mut long = good.clone();
        long[offset_of!(FILE_FULL_DIR_INFO, FileNameLength)..][..4]
            .copy_from_slice(&u32::MAX.to_le_bytes());

        for (buffer, read) in [
            (&good[..40], 0),
            (&long[..], 0),
            (&outside[..], 1),
            (&raw(Class::Extended, r"..\up", 0, 0, 1, 0)[..], 0),
            (&raw(Class::Extended, "", 0, 0, 1, 0)[..], 0),
        ] {
            let (entries, whole) = parse(buffer, Class::Extended);

            assert!(!whole);
            assert_eq!(entries.len(), read);
        }
    }

    #[test]
    fn a_bad_name_does_not_hide_the_ones_after_it() {
        let size = raw(Class::Extended, "a/b", 0, 0, 1, 0).len() as u32;
        let mut buffer = raw(Class::Extended, "a/b", 0, 0, 1, size);
        buffer.extend(raw(Class::Extended, "good", 0, 0, 2, 0));

        let (entries, whole) = parse(&buffer, Class::Extended);

        assert!(!whole);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "good");
    }

    /// File systems without ids are not at hand, so the listing they get is asked of NTFS.
    #[test]
    fn a_listing_without_ids_names_the_same_files() {
        let folder = tempfile::TempDir::new().unwrap();
        std::fs::write(folder.path().join("one"), [0; 20]).unwrap();
        std::fs::create_dir(folder.path().join("two")).unwrap();
        let directory = open_directory(folder.path().as_os_str(), 0).unwrap();
        let mut buffer = vec![0u64; BUFFER_WORDS];

        read_entries(&directory, Class::Full.of(true), &mut buffer).unwrap();
        let (mut entries, whole) = parse(bytes(&buffer), Class::Full);
        entries.sort_by(|a, b| a.name.cmp(&b.name));

        assert!(whole);
        let listed: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name.to_str().unwrap(), entry.logical))
            .collect();
        assert_eq!(listed, [("one", 20), ("two", 0)]);
    }

    #[test]
    fn only_junctions_and_symbolic_links_are_links() {
        let point = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        for tag in [IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK] {
            assert!(flags(point, tag).contains(Flags::LINK));
        }
        // The cloud tags differ in one nibble.
        for tag in [IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD | 0x7000] {
            assert!(!flags(point, tag).contains(Flags::LINK));
            assert!(flags(point, tag).contains(Flags::CLOUD));
        }
        assert_eq!(flags(point, 0x8000_0017), Flags::DIRECTORY);
    }

    #[test]
    fn only_doubtful_sizes_are_asked_again() {
        let entry = |attributes, logical, allocated| Entry {
            name: "a".into(),
            file_id: None,
            attributes,
            tag: 0,
            logical,
            allocated,
            modified: 0,
        };

        assert!(!entry(FILE_ATTRIBUTE_NORMAL, 10, 16).needs_real_size());
        assert!(!entry(FILE_ATTRIBUTE_NORMAL, 0, 0).needs_real_size());
        assert!(entry(FILE_ATTRIBUTE_NORMAL, 10, 0).needs_real_size());
        assert!(entry(FILE_ATTRIBUTE_SPARSE_FILE, 10, 16).needs_real_size());
        assert!(entry(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, 10, 16).needs_real_size());
        assert!(!entry(FILE_ATTRIBUTE_DIRECTORY, 10, 0).needs_real_size());
    }

    #[test]
    fn paths_are_spelled_without_limits() {
        for (path, spelled) in [
            (r"C:\", r"\\?\C:\"),
            (r"C:\a\b", r"\\?\C:\a\b"),
            (r"\\server\share\a", r"\\?\UNC\server\share\a"),
            (r"\\?\C:\a", r"\\?\C:\a"),
        ] {
            assert_eq!(verbatim(Path::new(path)), spelled);
        }
        assert_eq!(join(r"\\?\C:\".as_ref(), "a".as_ref()), r"\\?\C:\a");
        assert_eq!(join(r"\\?\C:\a".as_ref(), "C:".as_ref()), r"\\?\C:\a\C:");
        assert_eq!(absolute(Path::new("c:")).unwrap(), Path::new(r"c:\"));
    }

    #[test]
    fn times_are_counted_from_1970() {
        assert_eq!(unix_time(0), i64::MIN);
        assert_eq!(unix_time(116_444_736_000_000_000), 0);
        assert_eq!(unix_time(116_444_736_000_000_000 - 1), -1);
        assert_eq!(unix_time(116_444_736_000_000_000 + 25_000_000), 2);
    }
}
