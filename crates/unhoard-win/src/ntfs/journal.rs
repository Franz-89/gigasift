//! The change journal of a volume, which tells what has changed since a scan.

use std::collections::HashSet;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use unhoard_core::change::{Change, OwnedLink, OwnedRecord};
use unhoard_core::record::{Flags, Record};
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

use super::layout::{Geometry, read_attribute_list};
use super::reader::{Collector, Sink, VolumeReader, thread_failed};
use super::record::{AttributeList, ParsedRecord, list_entries, parse_restored_record};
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

/// What a volume can tell about its changes since a scan.
pub trait ChangeSource: Sync {
    /// `None` if there is no journal.
    fn journal(&self) -> Result<Option<JournalInfo>, ScanError>;

    /// The ids of the files that changed, each once. [`ScanError::Unsupported`] if the journal
    /// cannot tell.
    fn changed_since(&self, cursor: &Cursor) -> Result<Vec<u64>, ScanError>;

    /// The file as it is now; `None` if it is gone or its record holds another one by now.
    /// A record that cannot be made sense of comes back without any name.
    fn read_record(&self, file_id: u64) -> Result<Option<OwnedRecord>, ScanError>;
}

/// Beyond this share of the entries, in percent, a full scan is the quicker way.
const MOST_CHANGED_PERCENT: usize = 10;
/// A file that is held open can grow without the journal saying so again, so the largest ones
/// are always looked at.
const LARGEST_REREAD: usize = 256;
/// The threads that read records: each read waits for the disk on its own.
const READERS: usize = 32;
const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// Records below this number belong to the file system.
const FIRST_USER_RECORD: u64 = 16;
/// The folder of the file system's own files, the journal among them.
const EXTEND_RECORD: u64 = 11;

/// Brings `tree` up to date with what the journal says has changed since `meta` was made. If it
/// cannot, or fails, `tree` and `meta` are left as they were.
pub fn refresh_tree(
    source: &dyn ChangeSource,
    tree: &mut Tree,
    meta: &mut SnapshotMeta,
) -> Result<Refresh, ScanError> {
    let full = |reason| Ok(Refresh::FullScanNeeded(reason));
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
    if journal.id != cursor.journal_id
        || cursor.next_usn < journal.first_usn
        || cursor.next_usn > journal.next_usn
    {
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

    let mut ids = unannounced(tree);
    ids.extend_from_slice(&changed);
    ids.sort_unstable();
    ids.dedup();
    let records = read_records(source, &ids)?;

    let root = tree.file_id(tree.root());
    let changes: Vec<Change> = ids
        .into_iter()
        .zip(records)
        .filter_map(|(file_id, record)| match record {
            // The root keeps what it had rather than lose it to a damaged record.
            record if file_id == root => record
                .filter(|record| !record.links.is_empty())
                .map(Change::Set),
            Some(record) => Some(Change::Set(record)),
            None => (!tree.nodes_of(file_id).is_empty()).then_some(Change::Remove { file_id }),
        })
        .collect();
    tree.apply(&changes);
    meta.cursor = next.to_bytes();
    meta.taken_at = taken_at;
    Ok(Refresh::Updated {
        changed: changed.len() as u64,
    })
}

/// How many changed files a tree of this size is still refreshed with.
pub(crate) fn most_changed(entries: usize) -> usize {
    entries / 100 * MOST_CHANGED_PERCENT + entries % 100 * MOST_CHANGED_PERCENT / 100
}

/// The files that can change without an entry in the journal: those of the file system, those
/// a scan could not place, as it may have caught them half made, and the largest ones.
fn unannounced(tree: &Tree) -> Vec<u64> {
    let mut ids = Vec::new();
    let mut files = Vec::new();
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
            }
            if flags.contains(Flags::DIRECTORY) {
                pending.push((id, special));
            } else if !flags.contains(Flags::EXTRA_NAME) {
                files.push((tree.totals(id).allocated, file_id));
            }
        }
    }
    ids.push(tree.file_id(tree.root()));
    if files.len() > LARGEST_REREAD {
        files.select_nth_unstable_by(LARGEST_REREAD, |a, b| b.cmp(a));
        files.truncate(LARGEST_REREAD);
    }
    ids.extend(files.into_iter().map(|(_, file_id)| file_id));
    ids
}

/// What [`ChangeSource::read_record`] says of each id, in the same order.
fn read_records(
    source: &dyn ChangeSource,
    ids: &[u64],
) -> Result<Vec<Option<OwnedRecord>>, ScanError> {
    let failed = AtomicBool::new(false);
    let failed = &failed;
    let read = move |ids: &[u64]| {
        let _quiet = QuietErrors::new();
        let mut records = Vec::with_capacity(ids.len());
        for &file_id in ids {
            if failed.load(Ordering::Relaxed) {
                break;
            }
            let record = source.read_record(file_id);
            if record.is_err() {
                failed.store(true, Ordering::Relaxed);
            }
            records.push(record?);
        }
        Ok::<_, ScanError>(records)
    };
    thread::scope(|scope| {
        let parts = ids.chunks(ids.len().div_ceil(READERS).max(1));
        let mut workers = Vec::with_capacity(READERS);
        for part in parts {
            let worker = thread::Builder::new().spawn_scoped(scope, move || read(part));
            workers.push(worker?);
        }
        let mut records = Vec::with_capacity(ids.len());
        let mut failure = None;
        for worker in workers {
            match worker.join() {
                Ok(Ok(part)) => records.extend(part),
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
/// NTFS does not let an attribute list grow beyond this.
const MAX_LIST_LEN: u64 = 256 * 1024;
/// What precedes the record in the answer to `FSCTL_GET_NTFS_FILE_RECORD`.
const RECORD_HEADER: usize = 12;

/// The changes of an NTFS volume: its journal, and its records as the file system has them
/// now, written to disk or not.
pub(crate) struct VolumeChanges<'a> {
    pub source: &'a dyn VolumeReader,
    pub geometry: &'a Geometry,
    pub progress: &'a Progress,
    /// Collecting stops once more files than this have changed.
    pub limit: usize,
}

impl VolumeChanges<'_> {
    fn check_cancelled(&self) -> Result<(), ScanError> {
        if self.progress.is_cancelled() {
            Err(ScanError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Record `number` with its bytes, or why it could not be made sense of; `None` if it is
    /// not in use.
    fn fetch(&self, number: u64) -> Result<Option<Fetched>, ScanError> {
        self.check_cancelled()?;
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
            .map_err(scan_error)?;
        let answer = answer.get_mut(..written).unwrap_or_default();
        let Some((header, bytes)) = answer.split_at_mut_checked(RECORD_HEADER) else {
            return Err(ScanError::Io(io::ErrorKind::InvalidData.into()));
        };
        // For a record that is free the nearest one in use before it is handed out.
        if u64_at(header, 0).is_none_or(|found| found & RECORD_NUMBER_MASK != number) {
            return Ok(None);
        }
        let length = bytes.len().min(record_len);
        let bytes = &mut bytes[..length];
        self.progress.add_items(1);
        Ok(match parse_restored_record(bytes, number) {
            Ok(None) => None,
            Ok(Some(record)) => Some(Fetched::Record(record)),
            Err(_) => Some(Fetched::Damaged),
        })
    }

    /// The records that hold parts of `base`, which lists them.
    fn extensions(
        &self,
        base: &ParsedRecord,
        list: &AttributeList,
    ) -> Result<Vec<ParsedRecord>, ScanError> {
        let references = match list {
            AttributeList::Resident(references) => references.clone(),
            AttributeList::NonResident { runs, len } => {
                if *len > MAX_LIST_LEN {
                    return Err(bad_list());
                }
                let list = read_attribute_list(self.source, self.geometry, runs.clone(), *len)
                    .map_err(|error| match error {
                        ScanError::Unsupported(_) => bad_list(),
                        error => error,
                    })?;
                let entries = list_entries(&list).map_err(|_| bad_list())?;
                let mut references: Vec<u64> = entries.iter().map(|e| e.reference).collect();
                references.sort_unstable();
                references.dedup();
                references
            }
        };
        let own = base.file_id & RECORD_NUMBER_MASK;
        let mut extensions = Vec::new();
        for reference in references {
            let number = reference & RECORD_NUMBER_MASK;
            if number == own {
                continue;
            }
            if let Some(Fetched::Record(record)) = self.fetch(number)?
                && record.base_id == Some(base.file_id)
            {
                extensions.push(record);
            }
        }
        Ok(extensions)
    }
}

enum Fetched {
    Record(ParsedRecord),
    Damaged,
}

/// Keeps what the records of one file describe.
impl Sink for Vec<OwnedRecord> {
    fn add(&mut self, record: &Record<'_>) {
        self.push(OwnedRecord {
            file_id: record.file_id,
            links: record
                .links
                .iter()
                .map(|link| OwnedLink {
                    parent_id: link.parent_id,
                    name: link.name.to_vec(),
                })
                .collect(),
            logical: record.logical,
            allocated: record.allocated,
            modified: record.modified,
            flags: record.flags,
        });
    }
}

/// Leaving the file out, or with part of its sizes, would be wrong: the refresh fails instead.
fn bad_list() -> ScanError {
    ScanError::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        "an attribute list cannot be made sense of",
    ))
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
        let answer = answer.get(..written).unwrap_or_default();
        let field = |at| u64_at(answer, at);
        let (Some(id), Some(first), Some(next), Some(lowest)) =
            (field(0), field(8), field(16), field(24))
        else {
            return Err(ScanError::Io(io::ErrorKind::InvalidData.into()));
        };
        Ok(Some(JournalInfo {
            id,
            first_usn: (first as i64).max(lowest as i64),
            next_usn: next as i64,
        }))
    }

    fn changed_since(&self, cursor: &Cursor) -> Result<Vec<u64>, ScanError> {
        let Some(journal) = self.journal()? else {
            return Err(history_lost());
        };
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
            if entries.is_empty() && next <= start {
                break;
            }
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
        let record = match self.fetch(file_id & RECORD_NUMBER_MASK)? {
            None => return Ok(None),
            // Its sequence number cannot be trusted either.
            Some(Fetched::Damaged) => return Ok(Some(damaged(file_id))),
            Some(Fetched::Record(record)) if record.file_id != file_id => return Ok(None),
            Some(Fetched::Record(record)) => record,
        };
        // The records are put together by the code of the full scan.
        let mut collector = Collector::new(Vec::new());
        if let Some(base_id) = record.base_id {
            // A part of another file has no entry of its own, unless that file is not there to
            // take it.
            if let Some(Fetched::Record(base)) = self.fetch(base_id & RECORD_NUMBER_MASK)?
                && base.file_id == base_id
                && base.base_id.is_none()
                && base.attribute_list.is_some()
            {
                return Ok(None);
            }
        } else if let Some(list) = &record.attribute_list {
            for extension in self.extensions(&record, list)? {
                collector.add(extension);
            }
        }
        collector.add(record);
        let (files, _) = collector.finish();
        Ok(files.into_iter().find(|file| file.file_id == file_id))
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

    #[test]
    fn no_bytes_make_the_journal_parser_panic() {
        let good = entry(1, 10, USN_REASON_FILE_CREATE);
        for cut in 1..good.len() {
            assert_eq!(collect(&good[..cut], 100, &mut HashSet::new()), None);
        }
        for at in 0..good.len() {
            for value in [0, 1, 3, 4, 7, 0x40, 0xFF] {
                let mut bytes = [good.clone(), good.clone()].concat();
                bytes[at] = value;
                collect(&bytes, 100, &mut HashSet::new());
            }
        }
    }
}
