//! The change journal of a volume, which tells what has changed since a scan.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use gigasift_core::change::{Change, OwnedRecord};
use gigasift_core::record::Flags;
use gigasift_core::scan::{FullScanReason, Progress, Refresh, ScanError};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::{NodeId, Tree};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_JOURNAL_DELETE_IN_PROGRESS,
    ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE,
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
    USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_HARD_LINK_CHANGE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};

use super::assembly::{List, Piece, RECORD_NUMBER_MASK, names};
use super::collect::{
    Again, Batch, Failures, Lists, Now, Reread, Slot, look_closely, read_list, settle,
};
use super::layout::{Geometry, MAX_LIST_LEN, Space, check};
use super::reader::{VolumeReader, discard, thread_failed, watch};
use super::record::{Held, ParsedRecord, Run};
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

    /// What is now in the record of a file, or of an extension of one.
    fn read_record(&self, file_id: u64) -> Result<Found, ScanError>;

    /// An error if no record at all could be read so far.
    fn check_readable(&self) -> Result<(), ScanError> {
        Ok(())
    }

    /// Needed for files of several records.
    fn bytes_per_cluster(&self) -> u64 {
        4096
    }

    /// Clusters of the volume, which no file can have more of.
    fn total_clusters(&self) -> u64 {
        u64::MAX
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

/// What is in the place of a record.
pub struct Found(Slot);

/// A file that a single record describes, or none if it is gone.
impl From<Option<OwnedRecord>> for Found {
    fn from(file: Option<OwnedRecord>) -> Self {
        Self(file.map_or(Slot::Free, |file| {
            Slot::Record(Piece::whole(ParsedRecord {
                file_id: file.file_id,
                base_id: None,
                links: file.links,
                logical: file.logical,
                allocated: file.allocated,
                // Enough for any size, as the clusters are not known.
                mapped: file.allocated,
                modified: Some(file.modified),
                flags: file.flags,
                attribute_list: None,
            }))
        }))
    }
}

/// Beyond this share of the entries, in percent, a full scan is the quicker way.
const MOST_CHANGED_PERCENT: usize = 10;
/// A file that is held open can grow without the journal saying so again, so the largest ones
/// are always looked at.
const LARGEST_REREAD: usize = 256;
/// The most threads that read records, and the records that make one more of them worth it.
pub(crate) const MOST_READERS: usize = 32;
const RECORDS_PER_READER: usize = 64;
/// Records read before what they lead to is looked at.
const READ_AT_A_TIME: usize = 65_536;
/// What the answer to `FSCTL_QUERY_USN_JOURNAL` takes at least.
const JOURNAL_DATA_LEN: usize = 56;
/// Records below this number belong to the file system.
const FIRST_USER_RECORD: u64 = 16;
/// The folder of the file system's own files, the journal among them.
const EXTEND_RECORD: u64 = 11;

/// How often a refresh reads again what does not fit together.
#[derive(Clone, Copy)]
pub(crate) struct Retries {
    /// How long to wait before each further round: Windows can take a moment to write down all
    /// the records it has changed.
    pub pauses: [Duration; 2],
    /// How many of these rounds there can be.
    pub rounds: usize,
    /// Records read again at most, in all rounds. Those that a file lists without having them
    /// count from the first round on.
    pub records: usize,
    /// Entries of attribute lists that are kept at most.
    pub listed: usize,
}

pub(crate) const RETRIES: Retries = Retries {
    pauses: [Duration::from_millis(100), Duration::from_millis(400)],
    rounds: 2,
    records: 20_000,
    // Some 350 MB with what is made of them. The largest files alone, which are always read, can
    // have lists of eight thousand each.
    listed: 4_000_000,
};

/// Brings `tree` up to date with what the journal says has changed since `meta` was made. If it
/// cannot, or fails, `tree` and `meta` are left as they were.
///
/// Records are first only read, and settled all at once after the last read, so that a file and
/// its extensions are always seen together. A file whose records do not fit together, or cannot
/// be read, keeps what the tree has of it. If the journal named one of them, the position in the
/// journal stays where it was, so that the next refresh reads it again. With too much that cannot
/// be read a full scan is needed.
///
/// A file held open for writing can keep an old size and time until it is closed: the journal
/// does not mention it again while it grows. Only the largest files are read anyway.
pub fn refresh_tree(
    source: &dyn ChangeSource,
    tree: &mut Tree,
    meta: &mut SnapshotMeta,
) -> Result<Refresh, ScanError> {
    let gathered = gather(source, tree, meta, RETRIES, &|| {})?;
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
        /// Files and records that could not be made sense of.
        unreadable: u64,
        /// Whether a file was not consistent, or not readable, to the end.
        in_doubt: bool,
    },
}

/// Everything about a refresh that can fail. `cancel_reads` ends the reads in progress, for
/// when one of them has failed and the others are of no use.
pub(crate) fn gather(
    source: &dyn ChangeSource,
    tree: &Tree,
    meta: &SnapshotMeta,
    retries: Retries,
    cancel_reads: &(dyn Fn() + Sync),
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

    let Some(mut ids) = unannounced(tree) else {
        return full(FullScanReason::TooManyChanges);
    };
    ids.extend_from_slice(&changed);
    let (readings, doubtful) = match read_in_rounds(source, ids, retries, cancel_reads) {
        Ok(read) => read,
        Err(ScanError::Unsupported(_)) => return full(FullScanReason::TooManyChanges),
        Err(error) => return Err(error),
    };
    let named: HashSet<u64> = changed.iter().copied().collect();
    let held = doubtful
        .iter()
        .any(|group| group.ids.iter().any(|id| named.contains(id)));
    let (changes, unreadable) = readings.changes(tree, &doubtful)?;
    Ok(Gathered::Changes {
        changes,
        cursor: (!held).then_some(next),
        taken_at,
        changed: changed.len() as u64,
        unreadable,
        in_doubt: !doubtful.is_empty(),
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
            unreadable,
            in_doubt: _,
        } => {
            // What stays damaged is found by each refresh and may have been counted by the scan
            // too, so it only counts as far as it is more than what is known.
            tree.add_skipped(unreadable.saturating_sub(tree.skipped()));
            tree.apply(&changes);
            if let Some(cursor) = cursor {
                meta.cursor = cursor.to_bytes();
            }
            meta.taken_at = taken_at;
            Refresh::Updated { changed }
        }
    }
}

/// The records read for a refresh. Nothing is decided while there is still something to read.
struct Readings<'a> {
    source: &'a dyn ChangeSource,
    /// The round in which each record was read last, and what was there, by its number.
    records: HashMap<u64, (u32, Slot)>,
    /// Every file and extension that was asked for or that a record has named.
    ids: HashSet<u64>,
    round: u32,
}

/// A file with everything that says it is a part of it or that its list names.
struct Group {
    base_id: u64,
    ids: Vec<u64>,
}

/// Reads the files with these ids and whatever belongs to them, and then again, after each
/// pause, those that are not consistent. Returns with the readings the files that never were.
fn read_in_rounds<'a>(
    source: &'a dyn ChangeSource,
    mut ids: Vec<u64>,
    retries: Retries,
    cancel_reads: &(dyn Fn() + Sync),
) -> Result<(Readings<'a>, Vec<Group>), ScanError> {
    let mut readings = Readings {
        source,
        records: HashMap::new(),
        ids: HashSet::new(),
        round: 0,
    };
    let mut strays = HashSet::new();
    let mut left = retries.records;
    let mut pauses = retries.pauses.into_iter().take(retries.rounds);
    loop {
        readings.read_all(ids, &mut left, cancel_reads)?;
        if readings.round == 0 {
            source.check_readable()?;
        }
        let doubtful = readings.doubtful(&mut strays)?;
        let pause = pauses.next().filter(|_| !doubtful.is_empty());
        let Some(pause) = pause else {
            return Ok((readings, doubtful));
        };
        wait(source, pause)?;
        ids = doubtful.into_iter().flat_map(|group| group.ids).collect();
        ids.retain(|id| readings.ids.contains(id));
        readings.round += 1;
    }
}

impl Readings<'_> {
    /// The record of a file or extension, if that is what is in its place.
    fn piece(&self, id: u64) -> Option<&Piece> {
        match self.records.get(&(id & RECORD_NUMBER_MASK)) {
            Some((_, Slot::Record(piece))) if piece.record.file_id == id => Some(piece),
            _ => None,
        }
    }

    /// The round in which the record of `id` was read last.
    fn round_of(&self, id: u64) -> Option<u32> {
        let read = self.records.get(&(id & RECORD_NUMBER_MASK));
        read.map(|&(round, _)| round)
    }

    /// Whether `id` can be what `from` has named it as: its file, or an extension of it.
    fn fits(&self, from: u64, id: u64) -> bool {
        let base_of = |id| self.piece(id).and_then(|piece| piece.record.base_id);
        match base_of(from) {
            Some(_) => base_of(id).is_none(),
            None => base_of(id) == Some(from),
        }
    }

    /// Reads these in this round, with the file of each extension and the extensions in the list
    /// of each file. What turns out not to be that leads nowhere, and only counts towards `left`,
    /// which is how many records may still be read for nothing or again.
    fn read_all(
        &mut self,
        ids: Vec<u64>,
        left: &mut usize,
        cancel_reads: &(dyn Fn() + Sync),
    ) -> Result<(), ScanError> {
        let mut spend = |records| {
            *left = left.checked_sub(records).ok_or_else(too_much_to_read)?;
            Ok::<_, ScanError>(())
        };
        // Each with the one that led to it.
        let mut pending: Vec<(u64, Option<u64>)> = ids.into_iter().map(|id| (id, None)).collect();
        let mut followed = HashSet::new();
        loop {
            self.source.check_cancelled()?;
            let mut unread = Vec::new();
            while let Some((id, from)) = pending.pop() {
                if self.round_of(id) != Some(self.round) {
                    unread.push((id, from));
                    continue;
                }
                if from.is_some_and(|from| !self.fits(from, id)) {
                    // Later rounds have paid for reading it.
                    if self.round == 0 {
                        spend(1)?;
                    }
                    continue;
                }
                self.ids.insert(id);
                if let Some(piece) = self.piece(id)
                    && followed.insert(id)
                {
                    let next = match piece.record.base_id {
                        Some(base_id) => vec![base_id],
                        None => listed(piece).iter().map(|held| held.reference).collect(),
                    };
                    let next = next.into_iter().filter(|&next| next != id);
                    pending.extend(next.map(|next| (next, Some(id))));
                }
            }
            if unread.is_empty() {
                return Ok(());
            }
            pending.clone_from(&unread);
            // By where the records are: the sequence number is above the record number in an id.
            unread.sort_unstable_by_key(|&(id, _)| (id & RECORD_NUMBER_MASK, id));
            unread.dedup_by_key(|(id, _)| *id & RECORD_NUMBER_MASK);
            unread.truncate(READ_AT_A_TIME);
            if self.round > 0 {
                spend(unread.len())?;
            }
            let unread: Vec<u64> = unread.into_iter().map(|(id, _)| id).collect();
            let records = read_records(self.source, &unread, cancel_reads)?;
            for (id, slot) in unread.into_iter().zip(records) {
                self.records
                    .insert(id & RECORD_NUMBER_MASK, (self.round, slot));
            }
        }
    }

    /// The files that are not consistent, or not readable, with what was read last of them.
    /// `strays` are the extensions that their file did not name in an earlier round: only the
    /// second time is it certain that it was not about to.
    fn doubtful(&self, strays: &mut HashSet<u64>) -> Result<Vec<Group>, ScanError> {
        let mut doubtful = Vec::new();
        let mut spread: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for &id in &self.ids {
            match self.records.get(&(id & RECORD_NUMBER_MASK)) {
                Some((_, Slot::Damaged)) => doubtful.push(Group {
                    base_id: id,
                    ids: vec![id],
                }),
                Some((_, Slot::Record(piece)))
                    if piece.record.file_id == id && !piece.is_whole() =>
                {
                    let base_id = piece.record.base_id.unwrap_or(id);
                    spread.entry(base_id).or_default().push(id);
                }
                _ => {}
            }
        }
        let progress = Progress::default();
        let mut again = Again::known(self, space(self.source), &progress);
        for (base_id, mut ids) in spread {
            let base = self.piece(base_id);
            let list = base.map_or(&[][..], listed);
            let broken = matches!(again.file(base_id)?, Now::Broken);
            let round = self.round_of(base_id);
            let mut in_doubt = broken || ids.iter().any(|&id| self.round_of(id) != round);
            for &id in &ids {
                if !broken && id != base_id && !names(list, id) {
                    in_doubt |= strays.insert(id);
                }
            }
            if in_doubt {
                ids.push(base_id);
                ids.extend(list.iter().map(|held| held.reference));
                doubtful.push(Group { base_id, ids });
            }
        }
        Ok(doubtful)
    }

    /// Settles everything that was read, but leaves the files in `doubtful` as they are in
    /// `tree`. Those that are new come in by what is readable of them. Returns with the changes
    /// how many files and records could not be made sense of.
    fn changes(&self, tree: &Tree, doubtful: &[Group]) -> Result<(Vec<Change>, u64), ScanError> {
        let known = |id: u64| !tree.nodes_of(id).is_empty();
        let mut kept = HashSet::new();
        // A file whose base record is damaged can be in doubt because of its extensions too.
        let mut damaged = HashSet::new();
        for group in doubtful {
            let base = self.piece(group.base_id);
            let readable = base.is_some_and(|base| base.record.base_id.is_none());
            if readable && !group.ids.iter().any(|&id| known(id)) {
                continue;
            }
            damaged.insert(group.base_id);
            // A list may name what has become a part of another file.
            kept.extend(group.ids.iter().filter(|&&id| {
                let now = self.piece(id);
                now.is_none_or(|now| now.record.base_id.unwrap_or(id) == group.base_id)
            }));
        }

        let mut ids: Vec<u64> = self.ids.difference(&kept).copied().collect();
        ids.sort_unstable_by_key(|&id| (id & RECORD_NUMBER_MASK, id));
        let mut batch = Batch::default();
        for piece in ids.iter().filter_map(|&id| self.piece(id)) {
            if piece.is_whole() {
                batch.whole.push(piece.record.clone());
            } else {
                batch.pieces.push(piece.clone());
            }
        }
        let (settled, unreadable) = settle(batch, self, space(self.source))?;
        let present: HashSet<u64> = settled.iter().map(|file| file.file_id).collect();
        ids.retain(|&id| !present.contains(&id) && known(id));
        let gone = ids.into_iter().map(|file_id| Change::Remove { file_id });
        let changes = gone.chain(settled.into_iter().map(Change::Set)).collect();
        Ok((changes, damaged.len() as u64 + unreadable))
    }
}

/// What has been read stays as it is. Attribute lists have been read with their records.
impl Reread for &Readings<'_> {
    fn record(&mut self, number: u64) -> Result<Slot, ScanError> {
        let read = self.records.get(&number);
        Ok(read.map_or(Slot::Damaged, |(_, slot)| slot.clone()))
    }

    fn list(&mut self, _runs: &[Run], _len: u64) -> Result<Option<Arc<[Held]>>, ScanError> {
        Ok(None)
    }
}

/// What the attribute list of a file says, as far as it could be read.
fn listed(base: &Piece) -> &[Held] {
    match &base.list {
        Some(List::Here(listed)) => listed,
        _ => &[],
    }
}

fn space(source: &dyn ChangeSource) -> Space {
    Space {
        bytes_per_cluster: source.bytes_per_cluster(),
        clusters: source.total_clusters(),
    }
}

fn wait(source: &dyn ChangeSource, mut pause: Duration) -> Result<(), ScanError> {
    while !pause.is_zero() {
        source.check_cancelled()?;
        let step = pause.min(Duration::from_millis(20));
        thread::sleep(step);
        pause -= step;
    }
    source.check_cancelled()
}

/// How many changed files a tree of this size is still refreshed with.
pub(crate) fn most_changed(entries: usize) -> usize {
    entries / 100 * MOST_CHANGED_PERCENT + entries % 100 * MOST_CHANGED_PERCENT / 100
}

/// The files that can change without an entry in the journal: those of the file system, those
/// a scan could not place, as it may have caught them half made, with the folders or files
/// they belong to, and the largest ones. `None` if a full scan is the quicker way to so many.
fn unannounced(tree: &Tree) -> Option<Vec<u64>> {
    let number = |id| tree.file_id(id) & RECORD_NUMBER_MASK;
    let is_extend = |id| number(id) == EXTEND_RECORD && tree.flags(id).contains(Flags::DIRECTORY);
    let mut ids = Vec::new();
    // On a small volume the files of the file system can be more than its share.
    let most = most_changed(tree.len()) + LARGEST_REREAD;
    let mut add = |id: NodeId| {
        ids.push(tree.file_id(id));
        // What could not be read then would not have an entry of its own now.
        ids.extend(tree.adopted_parent_id(id));
        (ids.len() <= most).then_some(())
    };
    // What is in a folder that has no place itself is where it belongs.
    for id in tree
        .orphans()
        .iter()
        .flat_map(|&orphans| tree.children(orphans))
    {
        if number(id) >= FIRST_USER_RECORD {
            add(id)?;
        }
    }

    // The smallest of the largest is on top.
    let mut largest = BinaryHeap::with_capacity(LARGEST_REREAD + 1);
    // In the order of the memory: from folder to folder takes several times as long.
    for id in (1..tree.id_limit() as u32).map(NodeId) {
        if !tree.contains(id) {
            continue;
        }
        let flags = tree.flags(id);
        if flags.contains(Flags::SYNTHETIC) {
            continue;
        }
        if number(id) < FIRST_USER_RECORD {
            add(id)?;
        }
        if is_extend(id) {
            let mut pending = vec![id];
            while let Some(folder) = pending.pop() {
                for id in tree.children(folder) {
                    if number(id) >= FIRST_USER_RECORD {
                        add(id)?;
                    }
                    // A saved scan can have such folders inside each other. Each of them has a
                    // turn of its own.
                    if !is_extend(id) {
                        pending.push(id);
                    }
                }
            }
        } else if !flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::EXTRA_NAME) {
            let file = Reverse((tree.totals(id).allocated, tree.file_id(id)));
            if largest.len() < LARGEST_REREAD {
                largest.push(file);
            } else if largest.peek().is_some_and(|smallest| file < *smallest) {
                largest.pop();
                largest.push(file);
            }
        }
    }
    ids.push(tree.file_id(tree.root()));
    ids.extend(largest.into_iter().map(|Reverse((_, file_id))| file_id));
    Some(ids)
}

fn reader_threads(records: usize, processors: usize, readers: usize) -> usize {
    // A read mostly waits, so there can be more of them than processors.
    let most = readers.min(processors.saturating_mul(4)).max(1);
    (records / RECORDS_PER_READER).clamp(1, most)
}

/// Why the reading of a batch has stopped.
#[derive(Default)]
struct Stop {
    /// Cancelled as soon as one thread cannot go on.
    stopped: Progress,
    /// What went wrong first: whatever follows is a read that was cancelled because of it.
    cause: Mutex<Option<ScanError>>,
}

impl Stop {
    fn fail(&self, error: ScanError) {
        lock(&self.cause).get_or_insert(error);
        self.stopped.cancel();
    }
}

/// Stops the others if its thread unwinds.
struct StopOnPanic<'a>(&'a Stop);

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.fail(thread_failed());
        }
    }
}

/// What [`ChangeSource::read_record`] says of each id, in the same order.
fn read_records(
    source: &dyn ChangeSource,
    ids: &[u64],
    cancel_reads: &(dyn Fn() + Sync),
) -> Result<Vec<Slot>, ScanError> {
    let next = AtomicUsize::new(0);
    let stop = Stop::default();
    // Each thread takes the next id in turn, so that together they go along the file table.
    let read = || {
        let _quiet = QuietErrors::new();
        let _stop = StopOnPanic(&stop);
        let mut records = Vec::new();
        while !stop.stopped.is_cancelled() {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(&file_id) = ids.get(at) else {
                break;
            };
            match source.read_record(file_id) {
                Ok(Found(slot)) => records.push((at, slot)),
                Err(error) => stop.fail(error),
            }
        }
        records
    };
    let processors = thread::available_parallelism().map_or(1, usize::from);
    let threads = reader_threads(ids.len(), processors, source.most_readers());
    let mut records = vec![Slot::Damaged; ids.len()];
    thread::scope(|scope| {
        // Each thread holds a sender, so that the channel closes when the last one ends.
        let (sender, ended) = mpsc::sync_channel::<()>(0);
        let mut workers = Vec::with_capacity(threads);
        for _ in 0..threads {
            let (sender, read) = (sender.clone(), &read);
            let worker = thread::Builder::new().spawn_scoped(scope, move || {
                let _ended = sender;
                read()
            });
            match worker {
                Ok(worker) => workers.push(worker),
                Err(error) => {
                    stop.fail(ScanError::Io(error));
                    break;
                }
            }
        }
        drop(sender);
        watch(&ended, &stop.stopped, cancel_reads);
        for worker in workers {
            match worker.join() {
                Ok(part) => {
                    for (at, slot) in part {
                        records[at] = slot;
                    }
                }
                Err(cause) => discard(cause),
            }
        }
    });
    let cause = lock(&stop.cause).take();
    cause.map_or(Ok(records), Err)
}

/// Changes that alter the folder an entry is named in too: its list of names and its time.
const CHANGES_THE_FOLDER: u32 = USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_OLD_NAME
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_HARD_LINK_CHANGE;
/// Journal entries asked for at a time.
const JOURNAL_BUFFER: usize = 64 * 1024;
/// Of an attribute list, for an attribute without a name.
const SMALLEST_LIST_ENTRY: usize = 0x1A;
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
    /// How many entries of attribute lists may still be kept.
    listed_left: AtomicUsize,
    /// The numbers of the records whose attribute list was read from the volume.
    lists_read: Mutex<HashSet<u64>>,
    failures: Failures,
    records_read: AtomicUsize,
    /// The code of the last record read that failed.
    last_failure: Mutex<Option<i32>>,
}

impl<'a> VolumeChanges<'a> {
    pub fn new(
        source: &'a dyn VolumeReader,
        geometry: &'a Geometry,
        progress: &'a Progress,
        limit: usize,
        readers: usize,
        listed: usize,
    ) -> Self {
        Self {
            source,
            geometry,
            progress,
            limit,
            readers,
            listed_left: AtomicUsize::new(listed),
            lists_read: Mutex::default(),
            failures: Failures::default(),
            records_read: AtomicUsize::new(0),
            last_failure: Mutex::default(),
        }
    }

    /// Whether no attribute list that was read from the volume belongs to a file that has
    /// changed since `position`.
    pub fn lists_unchanged_since(&self, position: &Cursor) -> Result<bool, ScanError> {
        let lists_read = lock(&self.lists_read);
        if lists_read.is_empty() {
            return Ok(true);
        }
        let changed = self.changed_since(position)?;
        // Beyond the limit there can be more than these.
        let named = |id: &u64| lists_read.contains(&(id & RECORD_NUMBER_MASK));
        Ok(changed.len() <= self.limit && !changed.iter().any(named))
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
            Space::of(self.geometry),
            Piece::parse_restored,
        ))
    }

    /// Record `number` with its attribute list, wherever that is.
    fn look(&self, number: u64) -> Result<Slot, ScanError> {
        let mut slot = match self.fetch(number) {
            Err(ScanError::Io(error)) => {
                self.failures.note(error).map_err(ScanError::Io)?;
                Slot::Damaged
            }
            fetched => fetched?,
        };
        let Slot::Record(piece) = &mut slot else {
            return Ok(slot);
        };
        let entries = match &piece.list {
            None => 0,
            Some(List::Here(listed)) => listed.len(),
            // Before it is read, and not less than the read is worth.
            Some(List::Elsewhere { len, .. }) => {
                1 + (*len).min(MAX_LIST_LEN) as usize / SMALLEST_LIST_ENTRY
            }
        };
        let take = |left: usize| left.checked_sub(entries);
        self.listed_left
            .try_update(Ordering::Relaxed, Ordering::Relaxed, take)
            .map_err(|_| too_much_to_read())?;
        if let Some(List::Elsewhere { runs, len }) = &piece.list {
            lock(&self.lists_read).insert(number);
            let (source, geometry) = (self.source, self.geometry);
            // Its entries have been counted.
            let mut lists = Lists::NO_LIMIT;
            let list = read_list(source, geometry, &self.failures, runs, *len, &mut lists)?;
            // Without it, the file is not consistent.
            piece.list = list.map(List::Here).or(piece.list.take());
        }
        Ok(slot)
    }
}

/// A full scan is the quicker way through a volume with so much that will not read, or files in
/// so many pieces.
fn too_much_to_read() -> ScanError {
    ScanError::Unsupported("too much of the volume to read one by one".to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ChangeSource for VolumeChanges<'_> {
    fn check_cancelled(&self) -> Result<(), ScanError> {
        check(self.progress)
    }

    fn most_readers(&self) -> usize {
        self.readers
    }

    fn bytes_per_cluster(&self) -> u64 {
        u64::from(self.geometry.bytes_per_cluster)
    }

    fn total_clusters(&self) -> u64 {
        self.geometry.total_clusters
    }

    fn check_readable(&self) -> Result<(), ScanError> {
        // A volume that gives no record at all is failing, not damaged in places.
        if self.records_read.load(Ordering::Relaxed) == 0
            && let Some(code) = *lock(&self.last_failure)
        {
            return Err(ScanError::Io(io::Error::from_raw_os_error(code)));
        }
        Ok(())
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

    fn read_record(&self, file_id: u64) -> Result<Found, ScanError> {
        self.check_cancelled()?;
        match self.look(file_id & RECORD_NUMBER_MASK) {
            // A volume that gives no record at all is failing, which is an error.
            Err(ScanError::Io(error))
                if !Failures::is_fatal(&error) && self.records_read.load(Ordering::Relaxed) > 0 =>
            {
                Err(too_much_to_read())
            }
            slot => slot.map(Found),
        }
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
    use gigasift_core::record::{Link, Record};
    use gigasift_core::tree::TreeBuilder;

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
    fn a_refresh_pauses_for_a_second_at_most() {
        assert!(RETRIES.pauses.iter().sum::<Duration>() <= Duration::from_secs(1));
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

    #[test]
    fn what_the_journal_can_be_silent_about_is_found_wherever_it_is() {
        const FOLDER: Flags = Flags::DIRECTORY;
        const FILE: Flags = Flags(0);
        let mut builder = TreeBuilder::new(5, b"T:\\");
        let mut add = |file_id, parents: &[u64], allocated, flags| {
            let name = format!("{file_id}");
            let link = |&parent_id| Link {
                parent_id,
                name: name.as_bytes(),
            };
            builder.add(&Record {
                file_id,
                links: &parents.iter().map(link).collect::<Vec<_>>(),
                logical: allocated,
                allocated,
                modified: 0,
                flags,
            });
        };
        // The sequence number is above the number of the record.
        let sequence = 3 << 48;
        add(sequence | 8, &[5], 0, FILE);
        add(EXTEND_RECORD, &[5], 0, FOLDER);
        add(24, &[EXTEND_RECORD], 0, FOLDER);
        add(25, &[24], 0, FILE);
        add(26, &[24, EXTEND_RECORD], 0, FILE);
        // Without a place: a file, and a folder with a file of its own.
        add(30, &[999], 0, FILE);
        add(31, &[998], 0, FOLDER);
        add(32, &[31], 0, FILE);
        // Folders are not among the largest files, however large.
        add(40, &[5], 1 << 40, FOLDER);
        // Of two as large as each other the one with the higher id is taken, and a file with two
        // names once.
        add(1_000, &[40], 100, FILE);
        add(1_001, &[40, 5], 100, FILE);
        for n in 0..255 {
            add(2_000 + n, &[40], 1_000 + n, FILE);
        }
        add(9, &[5], 0, FILE);
        add(27, &[24], 0, FILE);
        add(3_000, &[40], 1 << 30, FILE);
        let mut tree = builder.finish();
        // The places of removed files stay in between.
        tree.apply(&[9, 27, 3_000].map(|file_id| Change::Remove { file_id }));

        let mut found = unannounced(&tree).unwrap();
        found.sort_unstable();
        let special = [5, EXTEND_RECORD, 24, 25, 26, 26, 30, 31, 998, 999];
        let mut expected = special.to_vec();
        expected.extend([1_001, sequence | 8]);
        expected.extend(2_000..2_255);
        expected.sort_unstable();
        assert_eq!(found, expected);
    }

    #[test]
    fn folders_of_the_file_system_inside_each_other_are_walked_once() {
        // What a saved scan can say, as nothing in it is taken on trust: the same record number
        // again and again, each time with another sequence number.
        const DEPTH: u64 = 2_000;
        let extend = |n: u64| n << 48 | EXTEND_RECORD;
        let mut builder = TreeBuilder::new(5, b"T:\\");
        let mut add = |file_id, parent_id, flags| {
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id,
                    name: b"name",
                }],
                logical: 0,
                allocated: 0,
                modified: 0,
                flags,
            });
        };
        for n in 0..DEPTH {
            let parent = if n == 0 { 5 } else { 1_000 + n - 1 };
            add(extend(n), parent, Flags::DIRECTORY);
            add(1_000 + n, extend(n), Flags::DIRECTORY);
        }
        // So many that a share of them is more than the folders above.
        for n in 0..20 * DEPTH {
            add(100_000 + n, 5, Flags(0));
        }
        let tree = builder.finish();

        let found = unannounced(&tree).unwrap();

        let mut times = HashMap::new();
        for id in found {
            *times.entry(id).or_insert(0) += 1;
        }
        for n in 0..DEPTH {
            assert_eq!(times.get(&extend(n)), Some(&1), "{n}");
            assert_eq!(times.get(&(1_000 + n)), Some(&1), "{n}");
        }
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
