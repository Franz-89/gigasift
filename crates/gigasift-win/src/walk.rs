//! Scanning directory by directory, for what the index of a volume cannot be read for.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{self, MaybeUninit, offset_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::{NodeId, Own, Tree, TreeBuilder};
use windows_sys::Wdk::Storage::FileSystem::{
    FileFsDeviceInformation, FileFullDirectoryInformation, FileIdExtdDirectoryInformation,
    NtQueryVolumeInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE,
    ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_NOT_READY, ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FULL_DIR_INFO, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_STANDARD_INFO, FileAttributeTagInfo,
    FileBasicInfo, FileFullDirectoryInfo, FileFullDirectoryRestartInfo, FileIdExtdDirectoryInfo,
    FileIdExtdDirectoryRestartInfo, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx,
    GetVolumeInformationByHandleW,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemServices::{
    FILE_SUPPORTS_HARD_LINKS, FILE_SUPPORTS_OPEN_BY_FILE_ID,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::ntfs::reader::discard;
use crate::relative::list_named;
use crate::reparse::{is_away, is_link};
use crate::volume::{DriveKind, QuietErrors, Volume};

/// Ids from here up are the scanner's to give. NTFS does not reach them, and a system that does
/// has its id replaced like one that does not fit 64 bits.
pub(crate) const INVENTED_MIN: u64 = 0xFFFF_FFFF_0000_0000;
/// The tree's id of the scanned folder; entries without one are numbered downwards from here.
/// The tree keeps the value above it for itself.
const ROOT_ID: u64 = u64::MAX - 1;
/// One read of a directory, in 8-byte units so that entries are aligned.
pub(crate) const BUFFER_WORDS: usize = 8 * 1024;
const MAX_THREADS: usize = 256;

/// Scans a folder, or a volume, by listing its directories.
///
/// A file with several names has its size in the listing of each, but NTFS keeps up to date
/// only the one it was written through. Where the names found disagree, the file itself is
/// asked. A file with one name in the scanned folder is taken as listed, so its size and date can
/// be old if it has other names outside: asking every file how many it has would cost an open each.
/// The search for duplicates leaves out such a file as changed, also after a new scan, until it is
/// written to through the name in the folder.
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
        let _quiet = QuietErrors::new();
        let taken_at = unix_now();
        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let root = absolute(&self.root)?;
        let opened = verbatim(&root);
        // Followed even if it is a junction: it is what the user chose.
        let directory = open_root(&opened).map_err(open_error)?;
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
            checked: volume.checked,
            without_ids: AtomicBool::new(false),
            state: Mutex::new(State {
                builder,
                ids: HashMap::new(),
                next_id: ROOT_ID - 1,
                pending: Vec::new(),
                busy: 0,
                stopped: false,
                out_of_ids: false,
                unreadable: 0,
                unreadable_folders: Vec::new(),
            }),
            changed: Condvar::new(),
        };

        // Here, so that a root that cannot be listed is an error and not an empty result.
        let mut buffer = vec![0u64; BUFFER_WORDS];
        let threads = self.threads.clamp(1, MAX_THREADS);
        walk.list(&directory, &Arc::new(opened.clone()), ROOT_ID, &mut buffer)
            .map_err(open_error)?;
        drop(directory);
        walk.run(threads)?;

        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let State {
            builder,
            ids,
            pending,
            mut unreadable,
            unreadable_folders,
            out_of_ids,
            ..
        } = walk
            .state
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        if out_of_ids {
            return Err(ScanError::Unsupported(
                "too many entries without a file id".to_string(),
            ));
        }
        // Before the tree is linked, which needs memory of its own.
        drop(pending);
        // A drive unplugged on the way would otherwise look like many closed folders.
        if unreadable > 0 {
            open_root(&opened).map_err(open_error)?;
        }
        let cancelled = || match progress.is_cancelled() {
            true => Err(ScanError::Cancelled),
            false => Ok(()),
        };
        let tree = builder.try_finish_settling(cancelled, |tree, names| {
            // Opening many files takes a while.
            if progress.is_cancelled() {
                return None;
            }
            settle(
                &opened,
                &volume,
                &ids,
                tree,
                names,
                progress,
                &mut unreadable,
            )
        })?;
        let unreadable_folders = folders_of(&tree, &unreadable_folders);
        Ok(ScanOutcome {
            unreadable: unreadable.saturating_add(tree.skipped()),
            tree,
            meta: SnapshotMeta {
                volume_id: volume.id,
                taken_at,
                cursor: Vec::new(),
            },
            unreadable_folders,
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
    /// The file system's id in the parent's listing, if it gave one.
    listed: Option<[u8; 16]>,
}

struct State {
    builder: TreeBuilder,
    /// The tree's id of every file whose id does not fit 64 bits, as on ReFS. Elsewhere the
    /// file system's id is the tree's, and nothing has to be remembered.
    ids: HashMap<[u8; 16], u64>,
    next_id: u64,
    /// A stack: going deep first keeps it short.
    pending: Vec<Pending>,
    /// Workers that may still add to `pending`.
    busy: usize,
    stopped: bool,
    /// An entry needed an id and none was left: the tree would be wrong.
    out_of_ids: bool,
    unreadable: u64,
    /// The tree's ids of the folders that were not listed to the end.
    unreadable_folders: Vec<u64>,
}

struct Walk<'a> {
    progress: &'a Progress,
    /// Without them a repeated id is not a second name of a file.
    hard_links: bool,
    /// The volume every listed folder is on, where opened folders are held against their
    /// listing.
    checked: Option<u64>,
    /// Set once the file system has refused to list ids.
    without_ids: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
}

/// Stops every worker if the one holding it panics: the others would go on, or wait for its
/// directories.
struct StopOnPanic<'a, 'b>(&'a Walk<'b>);

impl Drop for StopOnPanic<'_, '_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.lock().stopped = true;
            self.0.changed.notify_all();
        }
    }
}

/// Marks a worker as idle again, however it stops being busy.
struct Busy<'a, 'b>(&'a Walk<'b>);

impl Drop for Busy<'_, '_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.busy -= 1;
        if state.stopped || (state.busy == 0 && state.pending.is_empty()) {
            self.0.changed.notify_all();
        }
    }
}

impl Walk<'_> {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether what was opened by path is what the listing named: a folder on the way may
    /// have been replaced since, by a junction too, which the open does not refuse.
    fn as_listed(&self, opened: &File, listed: Option<[u8; 16]>) -> bool {
        self.checked.is_none() || matches_listing(self.checked, listed, identity_of(opened))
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
                if let Err(cause) = worker.join() {
                    discard(cause);
                    failure = Some(ScanError::Io(io::Error::other("a scan thread failed")));
                }
            }
            failure.map_or(Ok(()), Err)
        })
    }

    fn work(&self) {
        // Dropped last, after the directory in hand is given back.
        let _stop = StopOnPanic(self);
        let _quiet = QuietErrors::new();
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
            let listed = open_below(&path).and_then(|directory| {
                if !self.as_listed(&directory, next.listed) {
                    return Err(io::Error::other("not the folder that was listed"));
                }
                self.list(&directory, &path, next.id, &mut buffer)
            });
            if listed.is_err() {
                let mut state = self.lock();
                state.unreadable += 1;
                state.unreadable_folders.push(next.id);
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
        let mut listing = Listing::new(!self.without_ids.load(Ordering::Relaxed));
        while !self.progress.is_cancelled() {
            let (mut entries, damaged) = match listing.read(directory, buffer)? {
                Read::Entries(entries, damaged) => (entries, damaged),
                Read::IdsRefused => {
                    self.without_ids.store(true, Ordering::Relaxed);
                    continue;
                }
                Read::End => break,
            };
            let unmeasured = measure(&mut entries, |entry| {
                real_size(&join(path, &entry.name), |file| {
                    self.as_listed(file, entry.file_id)
                })
            });
            // Also between the reads of a large folder, when another worker has had to stop.
            if self.add(&entries, path, id, damaged, unmeasured) {
                break;
            }
        }
        Ok(())
    }

    /// Returns whether the walk is to stop.
    fn add(
        &self,
        entries: &[Entry],
        path: &Arc<OsString>,
        parent_id: u64,
        damaged: u64,
        unmeasured: u64,
    ) -> bool {
        let mut guard = self.lock();
        let state = &mut *guard;
        state.unreadable = state
            .unreadable
            .saturating_add(damaged.saturating_add(unmeasured));
        // Named as often as it happens: what names the folders takes each once.
        if damaged > 0 {
            state.unreadable_folders.push(parent_id);
        }
        let waiting = state.pending.len();
        let mut allocated = 0u64;
        for entry in entries {
            let directory = entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
            let flags = flags(entry.attributes, entry.tag);
            // Directories have one name, and a number of their own keeps a server that
            // repeats ids from mixing up what they hold.
            let shared = entry.file_id.filter(|_| self.hard_links && !directory);
            let Some(id) = state.id_for(shared) else {
                state.out_of_ids = true;
                state.stopped = true;
                break;
            };
            // Every name counts here: telling the second ones apart would need all ids.
            allocated = allocated.saturating_add(entry.allocated);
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
            // Opening a folder that is all in the cloud would fetch it. One that is flagged as
            // away for another reason is listed: all below it would be missing from the tree
            // otherwise, and a listing fetches the content of no file.
            let remote = entry.attributes & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0;
            let folder = directory && !flags.contains(Flags::LINK);
            if folder && remote {
                // Not listed by choice: no error, but what is in it is not known.
                state.unreadable_folders.push(id);
            } else if folder {
                state.pending.push(Pending {
                    parent: Arc::clone(path),
                    name: entry.name.clone(),
                    id,
                    listed: entry.file_id,
                });
            }
        }
        let found = state.pending.len() - waiting;
        let stopped = state.stopped;
        drop(guard);
        for _ in 0..found.min(MAX_THREADS) {
            self.changed.notify_one();
        }
        self.progress.add_items(entries.len() as u64);
        self.progress.add_bytes(allocated);
        stopped
    }
}

impl State {
    /// The tree's id for a name, given the file system's id if names can share it. `None`
    /// once every invented id is taken.
    fn id_for(&mut self, shared: Option<[u8; 16]>) -> Option<u64> {
        if let Some(wide) = shared
            && let Some(id) = known_id(&self.ids, wide)
        {
            return Some(id);
        }
        let id = self.next_id;
        if id < INVENTED_MIN {
            return None;
        }
        // Cannot wrap: the lowest invented id is far above zero.
        self.next_id -= 1;
        if let Some(wide) = shared {
            self.ids.insert(wide, id);
        }
        Some(id)
    }
}

/// The folders of the tree that have one of the ids.
fn folders_of(tree: &Tree, ids: &[u64]) -> Vec<NodeId> {
    if ids.is_empty() {
        return Vec::new();
    }
    let ids: HashSet<u64> = ids.iter().copied().collect();
    (0..tree.id_limit() as u32)
        .map(NodeId)
        .filter(|&node| {
            tree.contains(node)
                && tree.flags(node).contains(Flags::DIRECTORY)
                && ids.contains(&tree.file_id(node))
        })
        .collect()
}

/// The tree's id for an id of the file system, if it has one already: the same number where
/// that fits.
fn known_id(ids: &HashMap<[u8; 16], u64>, wide: [u8; 16]) -> Option<u64> {
    narrow_id(wide).or_else(|| ids.get(&wide).copied())
}

/// An id of the file system as the tree has it, if it fits and is not one the scanner gives.
pub(crate) fn narrow_id(wide: [u8; 16]) -> Option<u64> {
    u64::try_from(u128::from_le_bytes(wide))
        .ok()
        .filter(|&narrow| narrow < INVENTED_MIN)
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

/// The listing of one directory through one handle, a buffer at a time.
pub(crate) struct Listing {
    class: Class,
    first: bool,
    /// Whether the handle may have been listed before.
    again: bool,
}

impl Listing {
    /// Without `ids`, they are not even asked for.
    pub(crate) fn new(ids: bool) -> Self {
        Self {
            class: if ids { Class::Extended } else { Class::Full },
            first: true,
            again: false,
        }
    }

    /// With ids and from the beginning, through a handle that may have been listed before.
    pub(crate) fn over_again() -> Self {
        Self {
            again: true,
            ..Self::new(true)
        }
    }

    /// Asks for more once.
    pub(crate) fn read(&mut self, directory: &File, buffer: &mut [u64]) -> io::Result<Read> {
        let class = match self.class {
            Class::Extended if self.first && self.again => FileIdExtdDirectoryRestartInfo,
            class => class.of(self.first),
        };
        let answer = read_entries(directory, class, buffer);
        self.answered(answer, buffer)
    }

    /// The same for the one entry `name`, and any that another spelling of it stands for. The
    /// directory must not have been listed through this handle, which keeps to the first name
    /// it is asked for.
    pub(crate) fn read_named(
        &mut self,
        directory: &File,
        name: &OsStr,
        buffer: &mut [u64],
    ) -> io::Result<Read> {
        buffer.fill(0);
        let class = match self.class {
            Class::Extended => FileIdExtdDirectoryInformation,
            Class::Full => FileFullDirectoryInformation,
        };
        let answer = list_named(directory, name, class, self.first, buffer);
        self.answered(answer, buffer)
    }

    fn answered(&mut self, answer: io::Result<()>, buffer: &[u64]) -> io::Result<Read> {
        let Err(error) = answer else {
            self.first = false;
            let (entries, damaged) = parse(bytes(buffer), self.class);
            return Ok(Read::Entries(entries, damaged));
        };
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_NO_MORE_FILES) => Ok(Read::End),
            // What an empty directory without `.` and `..` may answer.
            Some(ERROR_FILE_NOT_FOUND) if self.first => Ok(Read::End),
            Some(
                ERROR_INVALID_PARAMETER
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_LEVEL
                | ERROR_INVALID_FUNCTION,
            ) if self.first && self.class == Class::Extended => {
                self.class = Class::Full;
                Ok(Read::IdsRefused)
            }
            _ => Err(error),
        }
    }
}

/// What came of one question.
pub(crate) enum Read {
    /// The next entries and how many were damaged.
    Entries(Vec<Entry>, u64),
    /// Nothing yet: the next question is to be the first one without ids.
    IdsRefused,
    End,
}

/// What a listing says about one name.
#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) name: OsString,
    /// `None` where the file system gives no stable id.
    pub(crate) file_id: Option<[u8; 16]>,
    pub(crate) attributes: u32,
    /// The reparse tag, zero if the entry is not a reparse point.
    pub(crate) tag: u32,
    pub(crate) logical: u64,
    pub(crate) allocated: u64,
    pub(crate) modified: i64,
    /// The same, as Windows counts it.
    pub(crate) written: i64,
    /// When anything of it was last changed, the content or not, in the same count. Zero where
    /// the file system does not tell.
    pub(crate) changed: i64,
}

impl Entry {
    /// Whether the listed allocation can be wrong. It is right for compressed and sparse
    /// files, but zero for files compressed for programs, which show no attribute at all.
    /// Of a file kept in the cloud only what is listed as local is in doubt.
    fn needs_real_size(&self) -> bool {
        const RECALL: u32 = FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        if self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
            || flags(self.attributes, self.tag).contains(Flags::LINK)
        {
            false
        } else if self.attributes & RECALL != 0 {
            self.allocated > 0
        } else {
            self.allocated == 0 && self.logical > 0
        }
    }
}

/// Asks for the sizes in doubt. Returns how many could not be had; those keep what was listed.
fn measure(entries: &mut [Entry], ask: impl Fn(&Entry) -> Option<u64>) -> u64 {
    let mut failed = 0;
    for entry in entries.iter_mut().filter(|entry| entry.needs_real_size()) {
        match ask(entry) {
            Some(allocated) => entry.allocated = allocated,
            None => failed += 1,
        }
    }
    failed
}

pub(crate) fn flags(attributes: u32, tag: u32) -> Flags {
    let reparse = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    [
        (attributes & FILE_ATTRIBUTE_DIRECTORY != 0, Flags::DIRECTORY),
        (reparse && is_link(tag), Flags::LINK),
        (is_away(attributes, tag), Flags::CLOUD),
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

/// The entries in one filled buffer, `.` and `..` left out, and how many were damaged: a
/// server may send anything.
fn parse(buffer: &[u8], class: Class) -> (Vec<Entry>, u64) {
    // The two layouts agree up to the size of the extended attributes.
    let name_at = match class {
        Class::Extended => offset_of!(FILE_ID_EXTD_DIR_INFO, FileName),
        Class::Full => offset_of!(FILE_FULL_DIR_INFO, FileName),
    };
    let mut entries = Vec::new();
    let mut damaged = 0;
    let mut rest = buffer;
    loop {
        if rest.len() < name_at {
            return (entries, damaged + 1);
        }
        let next = u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset)) as usize;
        let length = u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, FileNameLength)) as usize;
        let Some(name) = rest[name_at..].get(..length) else {
            return (entries, damaged + 1);
        };
        let even = length.is_multiple_of(2);
        let name: Vec<u16> = name
            .as_chunks::<2>()
            .0
            .iter()
            .map(|unit| u16::from_le_bytes(*unit))
            .collect();

        let dots = even && matches!(name[..], [0x2e] | [0x2e, 0x2e]);
        // A separator would make the path lead somewhere else.
        let usable = even
            && !name.is_empty()
            && !name
                .iter()
                .any(|&unit| unit == 0 || unit == u16::from(b'\\') || unit == u16::from(b'/'));
        damaged += u64::from(!dots && !usable);
        if !dots && usable {
            let attributes = u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, FileAttributes));
            let reparse = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            let (tag, file_id) = match class {
                Class::Extended => {
                    let mut id = [0; 16];
                    id.copy_from_slice(&rest[offset_of!(FILE_ID_EXTD_DIR_INFO, FileId)..][..16]);
                    (
                        u32_at(rest, offset_of!(FILE_ID_EXTD_DIR_INFO, ReparsePointTag)),
                        Some(id).filter(is_id),
                    )
                }
                // Without ids, the size of the extended attributes holds the tag.
                Class::Full => (u32_at(rest, offset_of!(FILE_FULL_DIR_INFO, EaSize)), None),
            };
            let size = |at| u64::try_from(i64_at(rest, at)).unwrap_or(0);
            let written = i64_at(rest, offset_of!(FILE_FULL_DIR_INFO, LastWriteTime));
            entries.push(Entry {
                name: OsString::from_wide(&name),
                file_id,
                attributes,
                tag: if reparse { tag } else { 0 },
                logical: size(offset_of!(FILE_FULL_DIR_INFO, EndOfFile)),
                allocated: size(offset_of!(FILE_FULL_DIR_INFO, AllocationSize)),
                modified: unix_time(written),
                written,
                changed: i64_at(rest, offset_of!(FILE_FULL_DIR_INFO, ChangeTime)),
            });
        }
        if next == 0 {
            return (entries, damaged);
        }
        // An entry that starts inside this one is made of its bytes.
        match rest.get(next..) {
            Some(after) if next >= name_at + length => rest = after,
            _ => return (entries, damaged + 1),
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
    #[cfg(test)]
    if let Some(error) = tests::answer(class) {
        return Err(error);
    }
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

fn open_root(path: &OsStr) -> io::Result<File> {
    open_directory(path, FILE_FLAG_OPEN_NO_RECALL)
}

/// What is on this disk and nothing else: a reparse point is opened itself, so a junction put
/// here since the listing is not followed, and nothing is fetched from elsewhere.
fn open_below(path: &OsStr) -> io::Result<File> {
    open_directory(
        path,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
    )
}

fn open_directory(path: &OsStr, extra_flags: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | extra_flags)
        .open(path)
}

/// The values of a file whose names disagree: its own, asked through the first name that still
/// leads to it, or else those listed for the name modified last. Corrects `progress`, which has
/// counted what each name listed.
fn settle(
    root: &OsStr,
    volume: &VolumeFacts,
    ids: &HashMap<[u8; 16], u64>,
    tree: &Tree,
    names: &[(NodeId, Own)],
    progress: &Progress,
    unreadable: &mut u64,
) -> Option<Own> {
    let mut elsewhere = false;
    let asked = names.iter().find_map(|&(node, _)| {
        if tree.is_unplaced(node) {
            return None;
        }
        let below = tree.path(node).into_iter().skip(1);
        let path = below.fold(root.to_os_string(), |path, name| {
            join(&path, &os_name(name))
        });
        let file = open_attributes(&path)?;
        let own = ask_file(&file, volume.serial)
            .filter(|&(id, _)| known_id(ids, id) == Some(tree.file_id(node)))
            .map(|(_, own)| own);
        // Something else is there now, or the path leads elsewhere: told only by ids that can
        // be relied on.
        elsewhere |= own.is_none() && volume.checked.is_some() && identity_of(&file).is_some();
        own
    });
    if asked.is_none() && elsewhere {
        *unreadable = unreadable.saturating_add(1);
    }
    // The last of equals is taken, and so the first in the order of the paths.
    let listed = || names.iter().rev().map(|&(_, own)| own);
    let actual = asked.or_else(|| listed().max_by_key(|own| own.modified))?;
    let counted = listed().fold(0u64, |sum, own| sum.saturating_add(own.allocated));
    let count = names.len() as u64;
    progress.correct_bytes(counted, actual.allocated.saturating_mul(count));
    Some(actual)
}

/// The reverse of `OsStr::as_encoded_bytes`, which is UTF-8 that also takes lone surrogates.
pub(crate) fn os_name(bytes: &[u8]) -> OsString {
    let mut units = Vec::with_capacity(bytes.len());
    let mut rest = bytes.iter();
    while let Some(&lead) = rest.next() {
        let (mut point, more) = match lead {
            0..0x80 => (u32::from(lead), 0),
            0x80..0xe0 => (u32::from(lead & 0x1f), 1),
            0xe0..0xf0 => (u32::from(lead & 0x0f), 2),
            _ => (u32::from(lead & 0x07), 3),
        };
        for _ in 0..more {
            point = point << 6 | rest.next().map_or(0, |&byte| u32::from(byte & 0x3f));
        }
        match char::from_u32(point) {
            Some(whole) => units.extend_from_slice(whole.encode_utf16(&mut [0; 2])),
            None => units.push(point as u16),
        }
    }
    OsString::from_wide(&units)
}

/// The id and values of a file on the given volume, asked without reading it and so without
/// downloading it. `None` for folders and links too: they are not the file that was listed.
fn ask_file(file: &File, serial: Option<u64>) -> Option<([u8; 16], Own)> {
    // SAFETY (here and below): the information class fills the type asked for, which is made
    // of integers only.
    let id: FILE_ID_INFO = unsafe { query(file, FileIdInfo)? };
    let tag: FILE_ATTRIBUTE_TAG_INFO = unsafe { query(file, FileAttributeTagInfo)? };
    let what = flags(tag.FileAttributes, tag.ReparseTag);
    if serial.is_some_and(|serial| id.VolumeSerialNumber != serial)
        || what.contains(Flags::DIRECTORY)
        || what.contains(Flags::LINK)
    {
        return None;
    }
    let sizes: FILE_STANDARD_INFO = unsafe { query(file, FileStandardInfo)? };
    let times: FILE_BASIC_INFO = unsafe { query(file, FileBasicInfo)? };
    let own = Own {
        logical: u64::try_from(sizes.EndOfFile).ok()?,
        allocated: u64::try_from(sizes.AllocationSize).ok()?,
        modified: unix_time(times.LastWriteTime),
    };
    Some((id.FileId.Identifier, own))
}

/// The space a file takes, asked the same way.
fn real_size(path: &OsStr, expected: impl Fn(&File) -> bool) -> Option<u64> {
    let file = open_attributes(path).filter(|file| expected(file))?;
    // SAFETY: the information class fills this type, which is made of integers only.
    let sizes: FILE_STANDARD_INFO = unsafe { query(&file, FileStandardInfo)? };
    u64::try_from(sizes.AllocationSize).ok()
}

/// Opens what is at `path` itself, and only to ask about it.
fn open_attributes(path: &OsStr) -> Option<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)
        .ok()
}

/// One kind of information about an open file.
///
/// # Safety
///
/// `T` must be what Windows returns for `class`, and valid for any bytes.
pub(crate) unsafe fn query<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> Option<T> {
    let mut info = MaybeUninit::<T>::zeroed();
    // SAFETY: the handle is open and `info` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            info.as_mut_ptr().cast(),
            mem::size_of::<T>() as u32,
        )
    };
    // SAFETY: zeroed, then filled by the call, and any bytes make a `T`.
    (read != 0).then(|| unsafe { info.assume_init() })
}

/// Who a file is, as far as it tells.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Identity {
    pub(crate) serial: u64,
    pub(crate) id: [u8; 16],
}

/// All zeros or all ones stand for "no id".
fn is_id(id: &[u8; 16]) -> bool {
    *id != [0; 16] && *id != [0xff; 16]
}

/// `None` if the question failed, or if what came back is no id.
fn identity(answer: Option<(u64, [u8; 16])>) -> Option<Identity> {
    let (serial, id) = answer?;
    is_id(&id).then_some(Identity { serial, id })
}

pub(crate) fn identity_of(file: &File) -> Option<Identity> {
    #[cfg(test)]
    if fault::id_fails() {
        return None;
    }
    // SAFETY: the information class fills this type, which is made of integers only.
    let info: Option<FILE_ID_INFO> = unsafe { query(file, FileIdInfo) };
    identity(info.map(|info| (info.VolumeSerialNumber, info.FileId.Identifier)))
}

#[cfg(test)]
pub(crate) mod fault {
    use std::cell::Cell;

    thread_local! {
        static LEFT: Cell<u32> = const { Cell::new(0) };
    }

    /// Only the `nth` question for an id from now on fails, counted from one.
    pub fn fail_id(nth: u32) {
        LEFT.set(nth);
    }

    /// Whether the failure is still to come.
    pub fn is_ahead() -> bool {
        LEFT.get() > 0
    }

    pub fn id_fails() -> bool {
        let left = LEFT.get();
        LEFT.set(left.saturating_sub(1));
        left == 1
    }
}

/// The serial number that what is opened below the root is held against, only where ids can be
/// relied on: a server may make them up, change them or give none, and a healthy folder must
/// not be taken for another one.
fn trusted_serial(remote: bool, features: u32, root: Option<Identity>) -> Option<u64> {
    let lasting = !remote && features & FILE_SUPPORTS_OPEN_BY_FILE_ID != 0;
    root.filter(|_| lasting).map(|root| root.serial)
}

/// Whether what was found can be what was listed: only two ids that differ say otherwise.
pub(crate) fn matches_listing(
    serial: Option<u64>,
    listed: Option<[u8; 16]>,
    found: Option<Identity>,
) -> bool {
    let (Some(serial), Some(found)) = (serial, found) else {
        return true;
    };
    found.serial == serial && listed.is_none_or(|id| id == found.id)
}

pub(crate) struct VolumeFacts {
    pub(crate) id: u64,
    /// Whether the volume told its features, without which nothing below relies on ids.
    pub(crate) told: bool,
    /// The 64-bit number as the files of the volume tell it, if the root told one.
    serial: Option<u64>,
    /// See [`is_remote`].
    pub(crate) remote: bool,
    /// Whether the volume says that it opens files by their ids, and so gives them lasting ones.
    pub(crate) ids: bool,
    /// See [`trusted_serial`].
    pub(crate) checked: Option<u64>,
    pub(crate) hard_links: bool,
}

impl VolumeFacts {
    /// Whether an id stays with its file. Where files cannot have several names, as on FAT, it is
    /// only a place.
    pub(crate) fn lasting_ids(&self) -> bool {
        self.checked.is_some() && self.hard_links
    }
}

/// Whether the open directory is on another computer, however its path is spelled. What cannot say
/// is not relied on, and counts as if it were.
pub(crate) fn is_remote(directory: &File) -> bool {
    tells_remote(directory).unwrap_or(true)
}

/// [`is_remote`] for any open file or directory, `None` if it cannot be told.
pub(crate) fn tells_remote(file: &File) -> Option<bool> {
    /// `FILE_REMOTE_DEVICE` among the characteristics of a device.
    const REMOTE: u32 = 0x10;
    // The type of the device and its characteristics.
    let mut device = [0u32; 2];
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open and synchronous, and both outputs are writable for the sizes
    // of this information class.
    let asked = unsafe {
        NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &mut status,
            device.as_mut_ptr().cast(),
            mem::size_of_val(&device) as u32,
            FileFsDeviceInformation,
        )
    };
    (asked >= 0).then_some(device[1] & REMOTE != 0)
}

/// About the volume that holds an open directory.
pub(crate) fn volume_facts(directory: &File) -> Result<VolumeFacts, ScanError> {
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
    let told = read != 0;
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
    let remote = is_remote(directory);
    Ok(VolumeFacts {
        // The same number as for the volume list: 64 bits where the file system has them.
        id: if read != 0 && long != 0 {
            long
        } else {
            u64::from(serial)
        },
        told,
        serial: (read != 0 && long != 0).then_some(long),
        remote,
        ids: features & FILE_SUPPORTS_OPEN_BY_FILE_ID != 0,
        checked: trusted_serial(remote, features, identity_of(directory)),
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
pub(crate) fn verbatim(absolute: &Path) -> OsString {
    let units: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let separator = u16::from(b'\\');
    let (prefix, rest) = match units[..] {
        [a, b, c, d, ..]
            if a == separator
                && b == separator
                && (c == u16::from(b'?') || c == u16::from(b'.'))
                && d == separator =>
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
pub(crate) fn join(directory: &OsStr, name: &OsStr) -> OsString {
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
pub(crate) fn unix_time(file_time: i64) -> i64 {
    const TO_1970: i64 = 116_444_736_000_000_000;
    if file_time <= 0 {
        return i64::MIN;
    }
    (file_time - TO_1970).div_euclid(10_000_000)
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use crate::junction::junction;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_SPARSE_FILE,
    };
    use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_CLOUD;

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
                0xA000_000C,
                7,
                0,
            ));

            let (entries, damaged) = parse(&buffer, class);

            assert_eq!(damaged, 0, "{class:?}");
            assert_eq!(entries.len(), 1, "{class:?}");
            assert_eq!(entries[0].name, "link");
            assert_eq!(entries[0].file_id, id);
            assert_eq!(entries[0].tag, 0xA000_000C);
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
    fn malformed_buffers_are_counted_without_a_panic() {
        let good = raw(Class::Extended, "a", 0, 0, 1, 0);
        let outside = raw(Class::Extended, "a", 0, 0, 1, u32::MAX);
        let overlapping = raw(Class::Extended, "a", 0, 0, 1, 8);
        let length_at = offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
        let mut long = good.clone();
        long[length_at..][..4].copy_from_slice(&u32::MAX.to_le_bytes());

        for (buffer, read) in [
            (&good[..40], 0),
            (&long[..], 0),
            (&outside[..], 1),
            (&overlapping[..], 1),
        ] {
            let (entries, damaged) = parse(buffer, Class::Extended);

            assert_eq!((entries.len(), damaged), (read, 1));
        }
    }

    #[test]
    fn a_bad_entry_does_not_hide_the_ones_after_it() {
        let length_at = offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
        let mut odd = raw(Class::Extended, "abc", 0, 0, 1, 0);
        odd[length_at..][..4].copy_from_slice(&5u32.to_le_bytes());
        let mut bad = vec![
            raw(Class::Extended, "a/b", 0, 0, 1, 0),
            raw(Class::Extended, r"..\up", 0, 0, 1, 0),
            raw(Class::Extended, "", 0, 0, 1, 0),
            odd,
        ];
        let mut buffer = Vec::new();
        for entry in &mut bad {
            let size = entry.len() as u32;
            entry[..4].copy_from_slice(&size.to_le_bytes());
            buffer.extend_from_slice(entry);
        }
        buffer.extend(raw(Class::Extended, "good", 0, 0, 2, 0));

        let (entries, damaged) = parse(&buffer, Class::Extended);

        assert_eq!(damaged, 4);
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
        let (mut entries, damaged) = parse(bytes(&buffer), Class::Full);
        entries.sort_by(|a, b| a.name.cmp(&b.name));

        assert_eq!(damaged, 0);
        let listed: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name.to_str().unwrap(), entry.logical))
            .collect();
        assert_eq!(listed, [("one", 20), ("two", 0)]);
    }

    #[test]
    fn every_name_surrogate_and_dfs_referral_is_a_link() {
        let point = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        // Junction, symbolic link, WSL link, container link, DFS and DFSR.
        for tag in [
            0xA000_0003,
            0xA000_000C,
            0xA000_001D,
            0xA000_0027,
            0x8000_000A,
            0x8000_0012,
        ] {
            assert!(flags(point, tag).contains(Flags::LINK), "{tag:x}");
        }
        // The cloud tags differ in one nibble.
        for tag in [IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD | 0x7000] {
            assert!(!flags(point, tag).contains(Flags::LINK));
        }
        assert_eq!(flags(point, 0x8000_0017), Flags::DIRECTORY);
    }

    #[test]
    fn what_is_wholly_on_the_disk_is_not_cloud_whatever_its_tag() {
        let point = FILE_ATTRIBUTE_REPARSE_POINT;
        for tag in [IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD | 0x7000] {
            assert_eq!(flags(point, tag), Flags::default(), "{tag:x}");
            // Holes under the tag of a cloud are what is missing.
            let holes = flags(point | FILE_ATTRIBUTE_SPARSE_FILE, tag);
            assert_eq!(holes, Flags::CLOUD, "{tag:x}");
        }
        assert_eq!(flags(FILE_ATTRIBUTE_SPARSE_FILE, 0), Flags::default());
        for away in [
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_OFFLINE,
        ] {
            assert!(flags(away, 0).contains(Flags::CLOUD), "{away:x}");
        }
    }

    fn entry(attributes: u32, logical: u64, allocated: u64) -> Entry {
        Entry {
            name: "a".into(),
            file_id: None,
            attributes,
            tag: 0,
            logical,
            allocated,
            modified: 0,
            written: 0,
            changed: 0,
        }
    }

    /// The ids of the scan and the entries `a/f` and `b/f` of one file that grew through its
    /// second name, and what settling makes of them once `change` has been at the disk.
    fn settled(change: impl FnOnce(&Path)) -> (u64, u64, u64) {
        settled_on(|_| (), change)
    }

    fn settled_on(
        adjust: impl FnOnce(&mut VolumeFacts),
        change: impl FnOnce(&Path),
    ) -> (u64, u64, u64) {
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path();
        for name in ["a", "b"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        std::fs::write(root.join(r"a\f"), [0; 2000]).unwrap();
        std::fs::hard_link(root.join(r"a\f"), root.join(r"b\f")).unwrap();
        std::fs::write(root.join(r"b\f"), [0; 5000]).unwrap();

        let directory = open_directory(root.join("a").as_os_str(), 0).unwrap();
        let mut buffer = vec![0u64; BUFFER_WORDS];
        read_entries(&directory, Class::Extended.of(true), &mut buffer).unwrap();
        let id = parse(bytes(&buffer), Class::Extended).0[0].file_id;
        let id = u64::try_from(u128::from_le_bytes(id.unwrap())).unwrap();
        let mut facts = volume_facts(&directory).unwrap();
        adjust(&mut facts);
        drop(directory);

        let mut builder = TreeBuilder::new(ROOT_ID, root.as_os_str().as_encoded_bytes());
        let mut add = |file_id, parent_id, name: &str, logical, modified, flags| {
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id,
                    name: name.as_bytes(),
                }],
                logical,
                allocated: logical,
                modified,
                flags,
            });
        };
        add(1, ROOT_ID, "a", 0, 0, Flags::DIRECTORY);
        add(2, ROOT_ID, "b", 0, 0, Flags::DIRECTORY);
        add(id, 1, "f", 100, 7, Flags::default());
        add(id, 2, "f", 300, 8, Flags::default());

        change(root);
        let progress = Progress::default();
        let mut unreadable = 0;
        let Ok(tree) = builder.try_finish_settling(
            || Ok::<_, std::convert::Infallible>(()),
            |tree, names| {
                settle(
                    verbatim(root).as_os_str(),
                    &facts,
                    &HashMap::new(),
                    tree,
                    names,
                    &progress,
                    &mut unreadable,
                )
            },
        );
        let totals = tree.totals(tree.root());
        (totals.logical, totals.files, unreadable)
    }

    fn replace(path: &Path) {
        // Made before the old name goes, so that it cannot get the same record.
        let new = path.with_extension("new");
        std::fs::write(&new, [0; 9000]).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::rename(new, path).unwrap();
    }

    #[test]
    fn the_file_is_asked_by_its_first_name() {
        assert_eq!(settled(|_| ()), (5000, 1, 0));
    }

    #[test]
    fn another_file_under_the_name_is_not_taken_for_it() {
        assert_eq!(settled(|root| replace(&root.join(r"a\f"))), (5000, 1, 0));
    }

    #[test]
    fn a_folder_under_the_name_is_not_taken_for_the_file() {
        let into_folder = |root: &Path| {
            std::fs::remove_file(root.join(r"a\f")).unwrap();
            std::fs::create_dir(root.join(r"a\f")).unwrap();
        };

        assert_eq!(settled(into_folder), (5000, 1, 0));
    }

    #[test]
    fn without_the_file_the_latest_listed_name_counts() {
        let gone = |root: &Path| {
            replace(&root.join(r"a\f"));
            replace(&root.join(r"b\f"));
        };

        assert_eq!(settled(gone), (300, 1, 1));
    }

    #[test]
    fn without_a_volume_serial_no_name_is_turned_away_or_counted() {
        let unknown = |facts: &mut VolumeFacts| {
            // As where the folder told nothing and the number is the short one of the volume.
            facts.id = !facts.id;
            facts.serial = None;
            facts.checked = None;
        };

        assert_eq!(settled_on(unknown, |_| ()), (5000, 1, 0));
    }

    #[test]
    fn files_that_are_gone_are_counted_only_where_folders_are_checked() {
        let unchecked = |facts: &mut VolumeFacts| facts.checked = None;
        let gone = |root: &Path| {
            replace(&root.join(r"a\f"));
            replace(&root.join(r"b\f"));
        };

        assert_eq!(settled_on(unchecked, gone), (300, 1, 0));
    }

    #[test]
    fn only_a_file_of_the_same_volume_counts() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join("f");
        std::fs::write(&file, [0; 10]).unwrap();
        let volume = volume_facts(&open_directory(folder.path().as_os_str(), 0).unwrap()).unwrap();

        let opened = |path: &Path| open_attributes(path.as_os_str()).unwrap();
        let serial = volume.serial.unwrap();
        assert!(ask_file(&opened(&file), Some(serial)).is_some());
        assert!(ask_file(&opened(&file), Some(serial.wrapping_add(1))).is_none());
        assert!(ask_file(&opened(&file), None).is_some());
        assert!(ask_file(&opened(folder.path()), Some(serial)).is_none());
    }

    #[test]
    fn names_are_read_back_from_their_bytes() {
        let units = [0x61, 0xe9, 0x20ac, 0xd83d, 0xde00, 0xd800, 0x62, 0xdc00];
        let name = OsString::from_wide(&units);

        assert_eq!(os_name(name.as_encoded_bytes()), name);
    }

    #[test]
    fn only_sizes_the_listing_gets_wrong_are_asked_again() {
        for (attributes, logical, allocated, asked) in [
            (FILE_ATTRIBUTE_NORMAL, 10, 16, false),
            (FILE_ATTRIBUTE_NORMAL, 0, 0, false),
            (FILE_ATTRIBUTE_NORMAL, 10, 0, true),
            (FILE_ATTRIBUTE_COMPRESSED, 10, 16, false),
            (FILE_ATTRIBUTE_SPARSE_FILE, 10, 16, false),
            (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, 10, 0, false),
            (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, 10, 16, true),
            (FILE_ATTRIBUTE_DIRECTORY, 10, 0, false),
        ] {
            let needed = entry(attributes, logical, allocated).needs_real_size();

            assert_eq!(needed, asked, "{attributes:x} {logical} {allocated}");
        }
    }

    #[test]
    fn a_size_is_not_taken_from_a_file_that_was_not_listed() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join("f");
        std::fs::write(&file, [0; 5000]).unwrap();
        let progress = Progress::default();
        let walk = walk_of(folder.path(), &progress);
        let own = id_of(&file);
        let size = |listed| real_size(file.as_os_str(), |file| walk.as_listed(file, listed));

        assert!(size(Some(own)).is_some());
        assert!(size(None).is_some());
        assert_eq!(size(Some([1; 16])), None);
    }

    fn id_of(path: &Path) -> [u8; 16] {
        let file = open_attributes(path.as_os_str()).unwrap();
        // SAFETY: the information class fills this type, which is made of integers only.
        let info: FILE_ID_INFO = unsafe { query(&file, FileIdInfo) }.unwrap();
        info.FileId.Identifier
    }

    /// A walk of `root` as a scan makes it, before anything is listed.
    fn walk_of<'a>(root: &Path, progress: &'a Progress) -> Walk<'a> {
        let directory = open_root(root.as_os_str()).unwrap();
        let facts = volume_facts(&directory).unwrap();
        Walk {
            progress,
            hard_links: facts.hard_links,
            checked: facts.checked,
            without_ids: AtomicBool::new(false),
            state: Mutex::new(State {
                builder: TreeBuilder::new(ROOT_ID, b"root"),
                ids: HashMap::new(),
                next_id: ROOT_ID - 1,
                pending: Vec::new(),
                busy: 0,
                stopped: false,
                out_of_ids: false,
                unreadable: 0,
                unreadable_folders: Vec::new(),
            }),
            changed: Condvar::new(),
        }
    }

    fn list_root(walk: &Walk<'_>, root: &Path) {
        let path = Arc::new(verbatim(root));
        let directory = open_root(&path).unwrap();
        let mut buffer = vec![0u64; BUFFER_WORDS];
        walk.list(&directory, &path, ROOT_ID, &mut buffer).unwrap();
    }

    /// The files of the finished walk and how many entries it could not read.
    fn files_and_unreadable(walk: Walk<'_>) -> (u64, u64) {
        walk.run(1).unwrap();
        let state = walk.state.into_inner().unwrap();
        let tree = state.builder.finish();
        (tree.totals(tree.root()).files, state.unreadable)
    }

    /// Walks to the end and names the folders that stayed unread, `/` between the names.
    fn unreadable_names(walk: Walk<'_>) -> Vec<String> {
        walk.run(1).unwrap();
        let state = walk.state.into_inner().unwrap();
        let tree = state.builder.finish();
        folders_of(&tree, &state.unreadable_folders)
            .into_iter()
            .map(|node| {
                let names = tree.path(node).into_iter().skip(1);
                let names: Vec<_> = names.map(|name| String::from_utf8_lossy(name)).collect();
                names.join("/")
            })
            .collect()
    }

    #[test]
    fn a_folder_that_was_not_listed_is_named() {
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path().join("root");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        let progress = Progress::default();
        let walk = walk_of(&root, &progress);
        list_root(&walk, &root);
        replace_folder(folder.path());

        assert_eq!(unreadable_names(walk), ["a"]);
    }

    /// As a listing has a folder.
    fn folder_entry(name: &str, attributes: u32) -> Entry {
        Entry {
            name: name.into(),
            file_id: None,
            attributes: FILE_ATTRIBUTE_DIRECTORY | attributes,
            tag: 0,
            logical: 0,
            allocated: 0,
            modified: 0,
            written: 0,
            changed: 0,
        }
    }

    #[test]
    fn a_folder_left_to_the_cloud_is_named_and_is_no_error() {
        let folder = tempfile::TempDir::new().unwrap();
        let progress = Progress::default();
        let walk = walk_of(folder.path(), &progress);
        let path = Arc::new(verbatim(folder.path()));
        let entry = folder_entry("away", FILE_ATTRIBUTE_RECALL_ON_OPEN);
        walk.add(&[entry], &path, ROOT_ID, 0, 0);
        assert_eq!(walk.lock().unreadable, 0);

        assert_eq!(unreadable_names(walk), ["away"]);
    }

    #[test]
    fn a_folder_of_which_part_could_not_be_read_is_named_once() {
        let folder = tempfile::TempDir::new().unwrap();
        let progress = Progress::default();
        let walk = walk_of(folder.path(), &progress);
        let path = Arc::new(verbatim(folder.path()));
        // Two buffers of one listing, each with something that could not be read.
        walk.add(&[], &path, ROOT_ID, 1, 0);
        walk.add(&[], &path, ROOT_ID, 2, 1);
        assert_eq!(walk.lock().unreadable, 4);

        assert_eq!(unreadable_names(walk), [""]);
    }

    /// Lists a root that holds the folder `a`, lets `change` at the disk, and walks on.
    fn walked_after(change: impl FnOnce(&Path), adjust: impl FnOnce(&mut Walk<'_>)) -> (u64, u64) {
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path().join("root");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join(r"a\listed"), b"1").unwrap();
        let progress = Progress::default();
        let mut walk = walk_of(&root, &progress);
        list_root(&walk, &root);
        change(folder.path());
        adjust(&mut walk);
        files_and_unreadable(walk)
    }

    /// `a` moved away and another folder of that name in its place.
    fn replace_folder(folder: &Path) {
        std::fs::rename(folder.join(r"root\a"), folder.join("moved")).unwrap();
        std::fs::create_dir(folder.join(r"root\a")).unwrap();
        for name in ["one", "two"] {
            std::fs::write(folder.join(r"root\a").join(name), b"1").unwrap();
        }
    }

    #[test]
    fn folders_are_checked_only_where_the_ids_can_be_relied_on() {
        const OPEN_BY_ID: u32 = FILE_SUPPORTS_OPEN_BY_FILE_ID;
        let root = identity(Some((9, [1; 16])));

        assert_eq!(trusted_serial(false, OPEN_BY_ID, root), Some(9));
        assert_eq!(trusted_serial(true, OPEN_BY_ID, root), None, "remote");
        let other_features = !OPEN_BY_ID;
        assert_eq!(trusted_serial(false, other_features, root), None, "no flag");
        for (why, answer) in [
            ("zero id", Some((9, [0; 16]))),
            ("all-ones id", Some((9, [0xff; 16]))),
            ("no answer", None),
        ] {
            assert_eq!(identity(answer), None, "{why}");
            assert_eq!(
                trusted_serial(false, OPEN_BY_ID, identity(answer)),
                None,
                "{why}"
            );
        }
    }

    #[test]
    fn a_folder_is_turned_away_only_by_an_id_that_differs() {
        let listed = Some([1; 16]);
        let matches = |answer| matches_listing(Some(9), listed, identity(answer));

        assert!(matches(Some((9, [1; 16]))));
        assert!(!matches(Some((9, [2; 16]))), "another folder");
        assert!(!matches(Some((8, [1; 16]))), "another volume");
        assert!(matches(Some((9, [0; 16]))), "zero id");
        assert!(matches(Some((9, [0xff; 16]))), "all-ones id");
        assert!(matches(None), "no answer");
        assert!(matches_listing(Some(9), None, identity(Some((9, [2; 16])))));
        assert!(matches_listing(None, listed, identity(Some((8, [2; 16])))));
    }

    #[test]
    fn a_folder_of_this_pc_is_not_remote() {
        let folder = tempfile::TempDir::new().unwrap();
        let directory = open_root(folder.path().as_os_str()).unwrap();

        assert!(!is_remote(&directory));
        assert!(volume_facts(&directory).unwrap().checked.is_some());
    }

    #[test]
    fn a_folder_is_listed_if_it_is_still_the_one_that_was_named() {
        assert_eq!(walked_after(|_| (), |_| ()), (1, 0));
    }

    #[test]
    fn a_folder_replaced_after_its_listing_is_skipped_and_counted() {
        assert_eq!(walked_after(replace_folder, |_| ()), (0, 1));
    }

    #[test]
    fn without_stable_ids_the_folder_that_is_there_is_listed() {
        let without = |walk: &mut Walk<'_>| walk.checked = None;

        assert_eq!(walked_after(replace_folder, without), (2, 0));
    }

    #[test]
    fn a_folder_of_another_volume_is_skipped_and_counted() {
        let other = |walk: &mut Walk<'_>| walk.checked = walk.checked.map(|serial| !serial);

        assert_eq!(walked_after(|_| (), other), (0, 1));
    }

    #[test]
    fn a_junction_put_on_the_way_to_a_folder_is_not_walked_through() {
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path().join("root");
        std::fs::create_dir_all(root.join(r"a\b")).unwrap();
        std::fs::create_dir_all(folder.path().join(r"elsewhere\b")).unwrap();
        std::fs::write(folder.path().join(r"elsewhere\b\foreign"), b"1").unwrap();
        let progress = Progress::default();
        let walk = walk_of(&root, &progress);
        list_root(&walk, &root);
        // `a` is listed, so that `a\b` waits.
        let a = walk.lock().pending.pop().unwrap();
        let path = Arc::new(join(&a.parent, &a.name));
        let mut buffer = vec![0u64; BUFFER_WORDS];
        walk.list(&open_below(&path).unwrap(), &path, a.id, &mut buffer)
            .unwrap();
        std::fs::rename(root.join("a"), folder.path().join("moved")).unwrap();
        junction(&root.join("a"), &folder.path().join("elsewhere"));

        assert_eq!(unreadable_names(walk), ["a/b"]);
    }

    #[test]
    fn a_walk_that_is_told_to_stop_leaves_the_rest_of_a_large_folder() {
        let folder = tempfile::TempDir::new().unwrap();
        // More than one read of the directory returns.
        for n in 0..1000 {
            std::fs::write(folder.path().join(format!("{n:0100}")), []).unwrap();
        }
        let progress = Progress::default();
        let walk = walk_of(folder.path(), &progress);
        walk.lock().stopped = true;

        list_root(&walk, folder.path());

        assert!(
            (1..1000).contains(&progress.items()),
            "{}",
            progress.items()
        );
    }

    #[test]
    fn a_worker_that_panics_stops_the_others() {
        let folder = tempfile::TempDir::new().unwrap();
        let progress = Progress::default();
        let walk = walk_of(folder.path(), &progress);

        let ended = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let _stop = StopOnPanic(&walk);
                panic!("before any directory is taken");
            });
            worker.join()
        });

        assert!(ended.is_err());
        assert!(walk.lock().stopped);
    }

    #[test]
    fn a_size_that_cannot_be_had_is_kept_and_counted() {
        let mut entries = [entry(FILE_ATTRIBUTE_NORMAL, 10, 0)];
        assert_eq!(measure(&mut entries, |_| None), 1);
        assert_eq!(entries[0].allocated, 0);

        assert_eq!(measure(&mut entries, |_| Some(4096)), 0);
        assert_eq!(entries[0].allocated, 4096);
    }

    #[test]
    fn system_ids_never_land_on_invented_ones() {
        let mut state = State {
            builder: TreeBuilder::new(ROOT_ID, b"root"),
            ids: HashMap::new(),
            next_id: ROOT_ID - 1,
            pending: Vec::new(),
            busy: 0,
            stopped: false,
            out_of_ids: false,
            unreadable: 0,
            unreadable_folders: Vec::new(),
        };
        let narrow = |id: u64| Some(u128::from(id).to_le_bytes());
        const LIMIT: u64 = 0xFFFF_FFFF_0000_0000;
        assert_eq!(state.id_for(narrow(LIMIT - 1)), Some(LIMIT - 1));
        assert!(state.ids.is_empty());

        let mut given = vec![Some(ROOT_ID), state.id_for(None), state.id_for(None)];
        assert_eq!(given[1..], [Some(ROOT_ID - 1), Some(ROOT_ID - 2)]);
        for system in [
            LIMIT,
            LIMIT + 1,
            ROOT_ID,
            ROOT_ID - 1,
            ROOT_ID - 2,
            u64::MAX,
        ] {
            let id = state.id_for(narrow(system));
            assert_eq!(state.id_for(narrow(system)), id, "{system:x}");
            assert!(!given.contains(&id), "{system:x} got {id:x?}");
            given.push(id);
        }
    }

    #[test]
    fn running_out_of_invented_ids_stops_the_scan_without_reusing_one() {
        let progress = Progress::default();
        let walk = Walk {
            progress: &progress,
            hard_links: true,
            checked: None,
            without_ids: AtomicBool::new(false),
            state: Mutex::new(State {
                builder: TreeBuilder::new(ROOT_ID, b"root"),
                ids: HashMap::new(),
                next_id: INVENTED_MIN,
                pending: Vec::new(),
                busy: 0,
                stopped: false,
                out_of_ids: false,
                unreadable: 0,
                unreadable_folders: Vec::new(),
            }),
            changed: Condvar::new(),
        };
        let entries = [
            entry(FILE_ATTRIBUTE_NORMAL, 1, 8),
            entry(FILE_ATTRIBUTE_NORMAL, 1, 8),
        ];

        walk.add(&entries, &Arc::new(OsString::from("x")), ROOT_ID, 0, 0);

        let mut state = walk.lock();
        assert!(state.out_of_ids && state.stopped);
        assert_eq!(state.id_for(None), None);
        let builder = mem::replace(&mut state.builder, TreeBuilder::new(ROOT_ID, b"root"));
        let tree = builder.finish();
        assert_eq!(tree.len(), 2);
        assert_eq!(tree.nodes_of(INVENTED_MIN).len(), 1);
    }

    #[test]
    fn ids_that_fit_are_kept_and_the_others_numbered() {
        let mut state = State {
            builder: TreeBuilder::new(ROOT_ID, b"root"),
            ids: HashMap::new(),
            next_id: ROOT_ID - 1,
            pending: Vec::new(),
            busy: 0,
            stopped: false,
            out_of_ids: false,
            unreadable: 0,
            unreadable_folders: Vec::new(),
        };
        let mut narrow = [0; 16];
        narrow[0] = 7;
        let mut wide = narrow;
        wide[15] = 1;

        assert_eq!(state.id_for(Some(narrow)), Some(7));
        assert!(state.ids.is_empty());
        let first = state.id_for(Some(wide));
        assert_eq!(state.id_for(Some(wide)), first);
        assert_ne!(state.id_for(None), first);
        assert_eq!(state.ids.len(), 1);
    }

    #[test]
    fn paths_are_spelled_without_limits() {
        for (path, spelled) in [
            (r"C:\", r"\\?\C:\"),
            (r"C:\a\b", r"\\?\C:\a\b"),
            (r"\\server\share\a", r"\\?\UNC\server\share\a"),
            (r"\\?\C:\a", r"\\?\C:\a"),
            // Servers whose names only start like the prefix of a device.
            (r"\\.srv\share", r"\\?\UNC\.srv\share"),
            (r"\\?srv\share", r"\\?\UNC\?srv\share"),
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

    type Answer = Box<dyn FnMut(FILE_INFO_BY_HANDLE_CLASS) -> Option<io::Error>>;

    thread_local! {
        static ANSWER: std::cell::RefCell<Option<Answer>> = const { std::cell::RefCell::new(None) };
    }

    /// What a test wants a listing on its thread to fail with, if anything.
    pub fn answer(class: FILE_INFO_BY_HANDLE_CLASS) -> Option<io::Error> {
        ANSWER.with_borrow_mut(|answer| answer.as_mut()?(class))
    }

    #[test]
    fn a_scan_cancelled_while_ids_are_refused_asks_nothing_more() {
        let folder = tempfile::TempDir::new().unwrap();
        let progress = Arc::new(Progress::default());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (cancelled, seen) = (Arc::clone(&progress), Arc::clone(&asked));
        ANSWER.set(Some(Box::new(move |class| {
            seen.lock().unwrap().push(class);
            cancelled.cancel();
            Some(io::Error::from_raw_os_error(ERROR_NOT_SUPPORTED as i32))
        })));
        let scanner = WalkScanner {
            root: folder.path().to_path_buf(),
            threads: 1,
        };

        let scan = scanner.scan(&progress).map(|outcome| outcome.method);

        assert!(matches!(scan, Err(ScanError::Cancelled)), "{scan:?}");
        assert_eq!(*asked.lock().unwrap(), [FileIdExtdDirectoryInfo]);
    }
}
