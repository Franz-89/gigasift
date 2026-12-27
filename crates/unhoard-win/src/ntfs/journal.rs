//! The change journal of a volume, which tells what has changed since a scan.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;

use unhoard_core::change::{Change, OwnedRecord};
use unhoard_core::record::Flags;
use unhoard_core::scan::{FullScanReason, Progress, Refresh, ScanError};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::Tree;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_JOURNAL_DELETE_IN_PROGRESS,
    ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE,
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
    USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_HARD_LINK_CHANGE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};

use super::assembly::Piece;
use super::collect::{
    ATTEMPTS, Again, Failures, Now, Reread, Slot, check, entry, look_closely, pause_for, stray_part,
};
use super::layout::Geometry;
use super::reader::{VolumeReader, thread_failed};
use super::record::ParsedRecord;
use crate::volume::{QuietErrors, scan_error};
use crate::walk::unix_now;

/// A position in a change journal. Saved with a scan, it is where the search for later changes
/// starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cursor {
    /// A journal that was deleted and made again has another one.
    pub journal_id: u64,
    pub next_usn: i64,
}

impl Cursor {
    pub fn to_bytes(&self) -> Vec<u8> {
        [self.journal_id.to_le_bytes(), self.next_usn.to_le_bytes()].concat()
    }

    /// `None` if the bytes are not those of a cursor.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (&[journal_id, next_usn], []) = bytes.as_chunks::<8>() else {
            return None;
        };
        let cursor = Self {
            journal_id: u64::from_le_bytes(journal_id),
            next_usn: i64::from_le_bytes(next_usn),
        };
        (cursor.next_usn >= 0).then_some(cursor)
    }
}

/// What a change journal holds at the moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JournalInfo {
    pub id: u64,
    /// The oldest position that can still be read.
    pub first_usn: i64,
    /// Where the next change will be written.
    pub next_usn: i64,
}

impl JournalInfo {
    /// Whether everything written since `cursor` can still be read.
    fn holds(&self, cursor: &Cursor) -> bool {
        self.id == cursor.journal_id && (self.first_usn..=self.next_usn).contains(&cursor.next_usn)
    }
}

/// What a volume can tell about its changes since a scan.
pub trait ChangeSource: Sync {
    /// `None` if there is no journal.
    fn journal(&self) -> Result<Option<JournalInfo>, ScanError>;

    /// The ids of the files that changed, each once. [`ScanError::Unsupported`] if the journal
    /// cannot tell.
    fn changed_since(&self, cursor: &Cursor) -> Result<Vec<u64>, ScanError>;

    /// The file as it is now; `None` if it is gone or its record holds another one by now.
    /// A record that cannot be made sense of comes back without any name. If the records of a
    /// file do not fit together it is what its base record holds, and
    /// [`ChangeSource::aftermath`] names it.
    fn read_record(&self, file_id: u64) -> Result<Option<OwnedRecord>, ScanError>;

    /// What reading records has turned up besides them, since the last call. An error if the
    /// volume cannot be read at all.
    fn aftermath(&self) -> Result<Aftermath, ScanError> {
        Ok(Aftermath::default())
    }

    /// [`ScanError::Cancelled`] if the result is no longer wanted.
    fn check_cancelled(&self) -> Result<(), ScanError> {
        Ok(())
    }

    /// The most records that are worth reading at a time.
    fn most_readers(&self) -> usize {
        MOST_READERS
    }
}

#[derive(Default)]
pub struct Aftermath {
    pub unsettled: Vec<Unsettled>,
    /// Files that have to be read too.
    pub also_read: Vec<u64>,
}

/// A file that could not be read as a whole, though it was tried more than once.
#[derive(Clone, Copy, Debug)]
pub struct Unsettled {
    pub file_id: u64,
    /// What the tree has of it says more than what was read.
    pub keep_entry: bool,
}

/// Beyond this share of the entries, in percent, a full scan is the quicker way.
const MOST_CHANGED_PERCENT: usize = 10;
/// A file that is held open can grow without the journal saying so again, so the largest ones
/// are always looked at.
const LARGEST_REREAD: usize = 256;
/// The most threads that read records, and the records that make one more of them worth it.
pub(crate) const MOST_READERS: usize = 32;
const RECORDS_PER_READER: usize = 64;
/// What the answer to `FSCTL_QUERY_USN_JOURNAL` takes at least.
const JOURNAL_DATA_LEN: usize = 56;
const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// Records below this number belong to the file system.
const FIRST_USER_RECORD: u64 = 16;
/// The folder of the file system's own files, the journal among them.
const EXTEND_RECORD: u64 = 11;

/// Brings `tree` up to date with what the journal says has changed since `meta` was made. If it
/// cannot, or fails, `tree` and `meta` are left as they were.
///
/// A file whose records do not fit together, or cannot be read, keeps what the tree has of it.
/// If the journal named it, the position in the journal stays where it was, so that the next
/// refresh reads it again.
///
/// A file held open for writing can keep an old size and time until it is closed: the journal
/// does not mention it again while it grows. Only the largest files are read anyway.
pub fn refresh_tree(
    source: &dyn ChangeSource,
    tree: &mut Tree,
    meta: &mut SnapshotMeta,
) -> Result<Refresh, ScanError> {
    let gathered = gather(source, tree, meta)?;
    source.check_cancelled()?;
    Ok(commit(gathered, tree, meta))
}

/// What a refresh has found out, before anything is changed.
pub(crate) enum Gathered {
    FullScanNeeded(FullScanReason),
    Changes {
        changes: Vec<Change>,
        /// `None` to read the journal from the same place again.
        cursor: Option<Cursor>,
        taken_at: i64,
        changed: u64,
    },
}

/// Everything about a refresh that can fail.
pub(crate) fn gather(
    source: &dyn ChangeSource,
    tree: &Tree,
    meta: &SnapshotMeta,
) -> Result<Gathered, ScanError> {
    let full = |reason| Ok(Gathered::FullScanNeeded(reason));
    source.check_cancelled()?;
    // Only a scan of the index leaves a position behind, and only its file ids are the
    // volume's own.
    if meta.cursor.is_empty() {
        return full(FullScanReason::NotSupported);
    }
    let Some(cursor) = Cursor::from_bytes(&meta.cursor) else {
        return full(FullScanReason::SnapshotUnusable);
    };
    let Some(journal) = source.journal()? else {
        return full(FullScanReason::NotSupported);
    };
    if !journal.holds(&cursor) {
        return full(FullScanReason::HistoryLost);
    }
    // Before any record is read: what changes from here on is looked at again next time.
    let next = Cursor {
        journal_id: journal.id,
        next_usn: journal.next_usn,
    };
    let taken_at = unix_now();

    let changed = match source.changed_since(&cursor) {
        Ok(changed) => changed,
        Err(ScanError::Unsupported(_)) => return full(FullScanReason::HistoryLost),
        Err(error) => return Err(error),
    };
    if changed.len() > most_changed(tree.len()) {
        return full(FullScanReason::TooManyChanges);
    }

    source.check_cancelled()?;
    let mut ids = unannounced(tree);
    ids.extend_from_slice(&changed);
    by_place(&mut ids);
    let mut records = read_records(source, &ids)?;
    let mut aftermath = source.aftermath()?;

    source.check_cancelled()?;
    let read: HashSet<u64> = ids.iter().copied().collect();
    let mut more = std::mem::take(&mut aftermath.also_read);
    more.retain(|id| !read.contains(id));
    by_place(&mut more);
    if !more.is_empty() {
        records.extend(read_records(source, &more)?);
        ids.append(&mut more);
        aftermath.unsettled.extend(source.aftermath()?.unsettled);
    }

    let unsettled: HashMap<u64, bool> = aftermath
        .unsettled
        .iter()
        .map(|file| (file.file_id, file.keep_entry))
        .collect();
    let held = changed.iter().any(|id| unsettled.contains_key(id));
    let root = tree.file_id(tree.root());
    let changes = ids
        .into_iter()
        .zip(records)
        .filter_map(|(file_id, record)| {
            let known = !tree.nodes_of(file_id).is_empty();
            match unsettled.get(&file_id) {
                Some(true) if known => return None,
                // Nothing to take away, and it is read again.
                Some(false) if !known => return None,
                _ => {}
            }
            match record {
                // The root keeps what it had rather than lose it to a damaged record.
                record if file_id == root => record
                    .filter(|record| !record.links.is_empty())
                    .map(Change::Set),
                Some(record) => Some(Change::Set(record)),
                None => known.then_some(Change::Remove { file_id }),
            }
        })
        .collect();
    Ok(Gathered::Changes {
        changes,
        cursor: (!held).then_some(next),
        taken_at,
        changed: changed.len() as u64,
    })
}

/// Puts what was found into the tree.
pub(crate) fn commit(gathered: Gathered, tree: &mut Tree, meta: &mut SnapshotMeta) -> Refresh {
    match gathered {
        Gathered::FullScanNeeded(reason) => Refresh::FullScanNeeded(reason),
        Gathered::Changes {
            changes,
            cursor,
            taken_at,
            changed,
        } => {
            tree.apply(&changes);
            if let Some(cursor) = cursor {
                meta.cursor = cursor.to_bytes();
            }
            meta.taken_at = taken_at;
            Refresh::Updated { changed }
        }
    }
}

/// By where the records are: the sequence number is above the record number in an id.
fn by_place(ids: &mut Vec<u64>) {
    ids.sort_unstable_by_key(|&id| (id & RECORD_NUMBER_MASK, id));
    ids.dedup();
}

/// How many changed files a tree of this size is still refreshed with.
pub(crate) fn most_changed(entries: usize) -> usize {
    entries / 100 * MOST_CHANGED_PERCENT + entries % 100 * MOST_CHANGED_PERCENT / 100
}

/// The files that can change without an entry in the journal: those of the file system, those
/// a scan could not place, as it may have caught them half made, with the folders or files
/// they belong to, and the largest ones.
fn unannounced(tree: &Tree) -> Vec<u64> {
    let mut ids = Vec::new();
    // The smallest of the largest is on top.
    let mut largest = BinaryHeap::with_capacity(LARGEST_REREAD + 1);
    let mut pending = vec![(tree.root(), false)];
    while let Some((folder, within)) = pending.pop() {
        for id in tree.children(folder) {
            let file_id = tree.file_id(id);
            let number = file_id & RECORD_NUMBER_MASK;
            let flags = tree.flags(id);
            let synthetic = flags.contains(Flags::SYNTHETIC);
            let special = within || synthetic || number == EXTEND_RECORD;
            if !synthetic && (special || number < FIRST_USER_RECORD) {
                ids.push(file_id);
                // What could not be read then would not have an entry of its own now.
                ids.extend(tree.adopted_parent_id(id));
            }
            if flags.contains(Flags::DIRECTORY) {
                pending.push((id, special));
            } else if !flags.contains(Flags::EXTRA_NAME) {
                largest.push(Reverse((tree.totals(id).allocated, file_id)));
                if largest.len() > LARGEST_REREAD {
                    largest.pop();
                }
            }
        }
    }
    ids.push(tree.file_id(tree.root()));
    ids.extend(largest.into_iter().map(|Reverse((_, file_id))| file_id));
    ids
}

fn reader_threads(records: usize, processors: usize, readers: usize) -> usize {
    // A read mostly waits, so there can be more of them than processors.
    let most = readers.min(processors.saturating_mul(4)).max(1);
    (records / RECORDS_PER_READER).clamp(1, most)
}

/// Sets the flag if its thread unwinds, so that the other ones do not go on for nothing.
struct StopOnPanic<'a>(&'a AtomicBool);

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(true, Ordering::Relaxed);
        }
    }
}

/// What [`ChangeSource::read_record`] says of each id, in the same order.
fn read_records(
    source: &dyn ChangeSource,
    ids: &[u64],
) -> Result<Vec<Option<OwnedRecord>>, ScanError> {
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    // Each thread takes the next id in turn, so that together they go along the file table.
    let read = || {
        let _quiet = QuietErrors::new();
        let _stop = StopOnPanic(&stopped);
        let mut records = Vec::new();
        while !stopped.load(Ordering::Relaxed) {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(&file_id) = ids.get(at) else {
                break;
            };
            match source.read_record(file_id) {
                Ok(record) => records.push((at, record)),
                Err(error) => {
                    stopped.store(true, Ordering::Relaxed);
                    return Err(error);
                }
            }
        }
        Ok(records)
    };
    let processors = thread::available_parallelism().map_or(1, usize::from);
    let threads = reader_threads(ids.len(), processors, source.most_readers());
    thread::scope(|scope| {
        let mut workers = Vec::with_capacity(threads);
        let mut failure = None;
        for _ in 0..threads {
            match thread::Builder::new().spawn_scoped(scope, read) {
                Ok(worker) => workers.push(worker),
                Err(error) => {
                    stopped.store(true, Ordering::Relaxed);
                    failure = Some(ScanError::Io(error));
                    break;
                }
            }
        }
        let mut records = vec![None; ids.len()];
        for worker in workers {
            match worker.join() {
                Ok(Ok(part)) => {
                    for (at, record) in part {
                        records[at] = record;
                    }
                }
                Ok(Err(error)) => failure = failure.or(Some(error)),
                Err(_) => failure = Some(thread_failed()),
            }
        }
        failure.map_or(Ok(records), Err)
    })
}

/// Changes that alter the folder an entry is named in too: its list of names and its time.
const CHANGES_THE_FOLDER: u32 = USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_OLD_NAME
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_HARD_LINK_CHANGE;
/// Journal entries asked for at a time.
const JOURNAL_BUFFER: usize = 64 * 1024;
/// What precedes the record in the answer to `FSCTL_GET_NTFS_FILE_RECORD`.
const RECORD_HEADER: usize = 12;

/// The changes of an NTFS volume: its journal, and its records as the file system has them
/// now, written to disk or not.
pub(crate) struct VolumeChanges<'a> {
    source: &'a dyn VolumeReader,
    geometry: &'a Geometry,
    progress: &'a Progress,
    /// Collecting stops once more files than this have changed.
    limit: usize,
    readers: usize,
    failures: Failures,
    records_read: AtomicUsize,
    /// The code of the last record read that failed.
    last_failure: Mutex<Option<i32>>,
    unsettled: Mutex<Vec<Unsettled>>,
    also_read: Mutex<Vec<u64>>,
}

/// What one look at a file gives: what it is, or what to make of it if it stays unsettled.
enum Look {
    Settled(Option<OwnedRecord>),
    Unsettled(Option<OwnedRecord>, bool),
}

impl<'a> VolumeChanges<'a> {
    pub fn new(
        source: &'a dyn VolumeReader,
        geometry: &'a Geometry,
        progress: &'a Progress,
        limit: usize,
        readers: usize,
    ) -> Self {
        Self {
            source,
            geometry,
            progress,
            limit,
            readers,
            failures: Failures::default(),
            records_read: AtomicUsize::new(0),
            last_failure: Mutex::default(),
            unsettled: Mutex::default(),
            also_read: Mutex::default(),
        }
    }

    /// Record `number` as the file system has it.
    fn fetch(&self, number: u64) -> Result<Slot, ScanError> {
        let record_len = self.geometry.bytes_per_record as usize;
        // The structure ends in padding.
        let mut answer = vec![0; record_len + RECORD_HEADER + 4];
        let written = self
            .source
            .control(
                FSCTL_GET_NTFS_FILE_RECORD,
                &number.to_le_bytes(),
                &mut answer,
            )
            .map_err(|error| {
                *lock(&self.last_failure) = error.raw_os_error();
                ScanError::Io(error)
            })?;
        let answer = answer.get_mut(..written).unwrap_or_default();
        let invalid = || ScanError::Io(io::ErrorKind::InvalidData.into());
        let (header, bytes) = answer
            .split_at_mut_checked(RECORD_HEADER)
            .ok_or_else(invalid)?;
        if u32_at(header, 8) != Some(self.geometry.bytes_per_record) || bytes.len() < record_len {
            return Err(invalid());
        }
        self.records_read.fetch_add(1, Ordering::Relaxed);
        // For a record that is free the nearest one in use before it is handed out.
        if u64_at(header, 0).is_none_or(|found| found & RECORD_NUMBER_MASK != number) {
            return Ok(Slot::Free);
        }
        self.progress.add_items(1);
        Ok(look_closely(
            &mut bytes[..record_len],
            number,
            Piece::parse_restored,
        ))
    }

    /// The same rules as a full scan, for one file.
    fn look(&self, again: &mut Again<'_>, file_id: u64) -> Result<Look, ScanError> {
        let piece = match again.look(file_id & RECORD_NUMBER_MASK)? {
            Slot::Free => return Ok(Look::Settled(None)),
            // Its sequence number cannot be trusted either.
            Slot::Damaged => return Ok(Look::Unsettled(Some(damaged(file_id)), false)),
            Slot::Record(piece) if piece.record.file_id != file_id => {
                return Ok(Look::Settled(None));
            }
            Slot::Record(piece) => piece,
        };
        if let Some(base_id) = piece.record.base_id {
            let now = again.file(base_id)?;
            match &now {
                Now::Whole { listed, .. } if listed.binary_search(&file_id).is_ok() => {
                    // The file may be missing, if it could not be read before.
                    lock(&self.also_read).push(base_id);
                }
                // Whether it is a part of the file cannot be told.
                Now::Broken { .. }
                    if !matches!(again.look(base_id & RECORD_NUMBER_MASK)?, Slot::Damaged) =>
                {
                    return Ok(Look::Unsettled(None, true));
                }
                _ => {}
            }
            return Ok(Look::Settled(stray_part(piece, &now).map(owned)));
        }
        if piece.record.attribute_list.is_none() {
            return Ok(Look::Settled(entry(piece.record).map(owned)));
        }
        Ok(match again.file(file_id)? {
            Now::Gone => Look::Settled(None),
            Now::Whole { file, .. } => Look::Settled(entry(file).map(owned)),
            Now::Broken { .. } => Look::Unsettled(entry(piece.record).map(owned), true),
        })
    }
}

/// The records as the file system hands them out.
struct Live<'a>(&'a VolumeChanges<'a>);

impl Reread for Live<'_> {
    fn reread(&mut self, number: u64) -> Result<Slot, ScanError> {
        self.0.fetch(number)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn owned(record: ParsedRecord) -> OwnedRecord {
    OwnedRecord {
        file_id: record.file_id,
        links: record.links,
        logical: record.logical,
        allocated: record.allocated,
        modified: record.modified.unwrap_or(i64::MIN),
        flags: record.flags,
    }
}

/// A file that is there and cannot be read: the tree counts what comes without a name.
fn damaged(file_id: u64) -> OwnedRecord {
    OwnedRecord {
        file_id,
        links: Vec::new(),
        logical: 0,
        allocated: 0,
        modified: i64::MIN,
        flags: Flags::default(),
    }
}

impl ChangeSource for VolumeChanges<'_> {
    fn check_cancelled(&self) -> Result<(), ScanError> {
        check(self.progress)
    }

    fn most_readers(&self) -> usize {
        self.readers
    }

    fn aftermath(&self) -> Result<Aftermath, ScanError> {
        // A volume that gives no record at all is failing, not damaged in places.
        if self.records_read.load(Ordering::Relaxed) == 0
            && let Some(code) = *lock(&self.last_failure)
        {
            return Err(ScanError::Io(io::Error::from_raw_os_error(code)));
        }
        Ok(Aftermath {
            unsettled: std::mem::take(&mut *lock(&self.unsettled)),
            also_read: std::mem::take(&mut *lock(&self.also_read)),
        })
    }

    fn journal(&self) -> Result<Option<JournalInfo>, ScanError> {
        self.check_cancelled()?;
        let mut answer = [0; 80];
        let written = match self
            .source
            .control(FSCTL_QUERY_USN_JOURNAL, &[], &mut answer)
        {
            Ok(written) => written,
            Err(error) if says(&error, &NO_JOURNAL) => return Ok(None),
            Err(error) => return Err(scan_error(error)),
        };
        let invalid = || ScanError::Io(io::ErrorKind::InvalidData.into());
        let answer = answer
            .get(..written)
            .filter(|answer| answer.len() >= JOURNAL_DATA_LEN)
            .ok_or_else(invalid)?;
        // Positions are signed and count from zero.
        let position = |at| {
            u64_at(answer, at)
                .and_then(|value| i64::try_from(value).ok())
                .ok_or_else(invalid)
        };
        let first_usn = position(8)?.max(position(24)?);
        let next_usn = position(16)?;
        if first_usn > next_usn {
            return Err(invalid());
        }
        Ok(Some(JournalInfo {
            id: u64_at(answer, 0).ok_or_else(invalid)?,
            first_usn,
            next_usn,
        }))
    }

    fn changed_since(&self, cursor: &Cursor) -> Result<Vec<u64>, ScanError> {
        // Asked again: the journal can have been made anew since the last time.
        let journal = self.journal()?.filter(|journal| journal.holds(cursor));
        let journal = journal.ok_or_else(history_lost)?;
        let mut changed = HashSet::new();
        let mut buffer = vec![0; JOURNAL_BUFFER];
        let mut start = cursor.next_usn;
        // What is written from now on is for the next time, so a busy volume cannot keep
        // this going.
        while start < journal.next_usn && changed.len() <= self.limit {
            self.check_cancelled()?;
            let request = read_request(cursor.journal_id, start);
            let written = match self
                .source
                .control(FSCTL_READ_USN_JOURNAL, &request, &mut buffer)
            {
                Ok(written) => written,
                Err(error) if says(&error, &JOURNAL_LOST) => return Err(history_lost()),
                Err(error) => return Err(scan_error(error)),
            };
            let answer = buffer.get(..written).ok_or_else(history_lost)?;
            let next = u64_at(answer, 0).ok_or_else(history_lost)? as i64;
            let entries = &answer[8..];
            // There is more to read, so anything else would leave some of it out.
            if next <= start {
                return Err(history_lost());
            }
            collect(entries, self.limit, &mut changed).ok_or_else(history_lost)?;
            start = next;
        }
        let mut changed: Vec<u64> = changed.into_iter().collect();
        changed.sort_unstable();
        Ok(changed)
    }

    fn read_record(&self, file_id: u64) -> Result<Option<OwnedRecord>, ScanError> {
        let mut again = Again::new(
            self.source,
            self.geometry,
            Box::new(Live(self)),
            &self.failures,
            self.progress,
        );
        let mut last = (None, false);
        for pause in ATTEMPTS {
            pause_for(pause, self.progress)?;
            match self.look(&mut again, file_id)? {
                Look::Settled(record) => return Ok(record),
                Look::Unsettled(record, keep_entry) => last = (record, keep_entry),
            }
        }
        let (record, keep_entry) = last;
        lock(&self.unsettled).push(Unsettled {
            file_id,
            keep_entry,
        });
        Ok(record)
    }
}

/// What a volume without a journal answers.
const NO_JOURNAL: [u32; 3] = [
    ERROR_JOURNAL_NOT_ACTIVE,
    ERROR_JOURNAL_DELETE_IN_PROGRESS,
    ERROR_INVALID_FUNCTION,
];
/// What says that the journal no longer goes back to the position asked for.
const JOURNAL_LOST: [u32; 4] = [
    ERROR_JOURNAL_ENTRY_DELETED,
    ERROR_JOURNAL_NOT_ACTIVE,
    ERROR_JOURNAL_DELETE_IN_PROGRESS,
    // Another journal, or a position that is not the start of an entry.
    ERROR_INVALID_PARAMETER,
];

fn says(error: &io::Error, codes: &[u32]) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| codes.contains(&(code as u32)))
}

fn history_lost() -> ScanError {
    ScanError::Unsupported("the change journal does not tell what changed".to_string())
}

/// `READ_USN_JOURNAL_DATA_V1`: every reason, without waiting, in entries of version 2 or 3.
fn read_request(journal_id: u64, start: i64) -> [u8; 48] {
    let mut request = [0; 48];
    request[0..8].copy_from_slice(&start.to_le_bytes());
    request[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    request[32..40].copy_from_slice(&journal_id.to_le_bytes());
    request[40..42].copy_from_slice(&2u16.to_le_bytes());
    request[42..44].copy_from_slice(&3u16.to_le_bytes());
    request
}

/// Adds the files that journal entries name to `changed`, until there are more than `limit`.
/// `None` if something is not an entry this program knows.
fn collect(mut entries: &[u8], limit: usize, changed: &mut HashSet<u64>) -> Option<()> {
    while !entries.is_empty() && changed.len() <= limit {
        let length = u32_at(entries, 0)? as usize;
        let (entry, rest) = entries.split_at_checked(length)?;
        entries = rest;
        let version = u16_at(entry, 4)?;
        // Where the reason and the length of the name are, after ids of 8 or 16 bytes.
        let (parent_at, reason_at, name_at, header) = match version {
            2 => (16, 40, 56, 60),
            3 => (24, 56, 72, 76),
            _ => return None,
        };
        let name_len = usize::from(u16_at(entry, name_at)?);
        let name_offset = usize::from(u16_at(entry, name_at + 2)?);
        if !length.is_multiple_of(8)
            || length < header
            || name_offset < header
            || name_offset + name_len > length
        {
            return None;
        }
        // NTFS ids fill only the lower half of the wider ones.
        let id_at = |at| {
            if version == 3 && u64_at(entry, at + 8)? != 0 {
                return None;
            }
            u64_at(entry, at)
        };
        changed.insert(id_at(8)?);
        let parent = id_at(parent_at)?;
        if u32_at(entry, reason_at)? & CHANGES_THE_FOLDER != 0 {
            changed.insert(parent);
        }
    }
    Some(())
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes
        .get(at..)?
        .first_chunk()
        .copied()
        .map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..)?
        .first_chunk()
        .copied()
        .map(u32::from_le_bytes)
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    bytes
        .get(at..)?
        .first_chunk()
        .copied()
        .map(u64::from_le_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(file: u64, parent: u64, reason: u32) -> Vec<u8> {
        let mut entry = vec![0; 64];
        entry[0..4].copy_from_slice(&64u32.to_le_bytes());
        entry[4..6].copy_from_slice(&2u16.to_le_bytes());
        entry[8..16].copy_from_slice(&file.to_le_bytes());
        entry[16..24].copy_from_slice(&parent.to_le_bytes());
        entry[40..44].copy_from_slice(&reason.to_le_bytes());
        entry[56..58].copy_from_slice(&2u16.to_le_bytes());
        entry[58..60].copy_from_slice(&60u16.to_le_bytes());
        entry
    }

    #[test]
    fn the_readers_follow_the_batch_and_the_processors() {
        assert_eq!(reader_threads(0, 8, MOST_READERS), 1);
        assert_eq!(reader_threads(100, 8, MOST_READERS), 1);
        assert_eq!(reader_threads(700, 8, MOST_READERS), 10);
        assert_eq!(reader_threads(200_000, 8, MOST_READERS), 32);
        assert_eq!(reader_threads(200_000, 2, MOST_READERS), 8);
        // A disk that seeks is given no more reads at a time than a scan gives it.
        assert_eq!(reader_threads(200_000, 8, 2), 2);
    }

    #[test]
    fn a_folder_is_named_only_when_its_own_record_changed() {
        let entries = [
            entry(1, 10, USN_REASON_FILE_CREATE),
            entry(2, 20, 0x8000_0002),
            entry(1, 30, USN_REASON_HARD_LINK_CHANGE),
        ]
        .concat();
        let mut changed = HashSet::new();
        assert_eq!(collect(&entries, 100, &mut changed), Some(()));
        assert_eq!(changed, HashSet::from([1, 2, 10, 30]));
    }

    fn wide_entry(file: u64, parent: u64, reason: u32) -> Vec<u8> {
        let mut entry = vec![0; 80];
        entry[0..4].copy_from_slice(&80u32.to_le_bytes());
        entry[4..6].copy_from_slice(&3u16.to_le_bytes());
        entry[8..16].copy_from_slice(&file.to_le_bytes());
        entry[24..32].copy_from_slice(&parent.to_le_bytes());
        entry[56..60].copy_from_slice(&reason.to_le_bytes());
        entry[72..74].copy_from_slice(&2u16.to_le_bytes());
        entry[74..76].copy_from_slice(&76u16.to_le_bytes());
        entry
    }

    #[test]
    fn no_bytes_make_the_journal_parser_panic() {
        for good in [
            entry(1, 10, USN_REASON_FILE_CREATE),
            wide_entry(1, 10, USN_REASON_FILE_CREATE),
        ] {
            let mut changed = HashSet::new();
            assert_eq!(collect(&good, 100, &mut changed), Some(()));
            assert_eq!(changed, HashSet::from([1, 10]));
            for cut in 1..good.len() {
                assert_eq!(collect(&good[..cut], 100, &mut HashSet::new()), None);
            }
            for at in 0..good.len() {
                for value in [0, 1, 2, 3, 4, 7, 0x40, 0xFF] {
                    let mut bytes = [good.clone(), good.clone()].concat();
                    bytes[at] = value;
                    collect(&bytes, 100, &mut HashSet::new());
                }
            }
        }
    }
}
