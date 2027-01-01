//! Puts the records of a volume into a tree.
//!
//! A volume in use changes while it is read. Files of several records are put together once
//! everything has been read, in a fixed order, so it does not matter in which one the records
//! have come. What does not fit together then is read again, one record at a time, and only what
//! stays that way is counted as unreadable.

use std::collections::{HashMap, HashSet};
use std::io;
use std::mem;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use gigasift_core::change::{OwnedLink, OwnedRecord};
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::{Progress, ScanError};
use gigasift_core::tree::{Tree, TreeBuilder};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_UNIT, ERROR_DEV_NOT_EXIST, ERROR_DEVICE_NOT_CONNECTED, ERROR_DEVICE_REMOVED,
    ERROR_DEVICE_UNREACHABLE, ERROR_FILE_INVALID, ERROR_INVALID_HANDLE, ERROR_MEDIA_CHANGED,
    ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_SUCH_DEVICE, ERROR_NOT_READY, ERROR_UNRECOGNIZED_VOLUME,
    ERROR_WRONG_DISK,
};

use super::assembly::{
    List, Packed, Piece, RECORD_NUMBER_MASK, StreamClusters, assemble, names, starts,
};
use super::layout::{
    BlockSource, Geometry, MftLayout, OutsideList, Records, Space, check, is_in_use,
};
use super::record::{Held, ParsedRecord, RecordError, Run, listed_records};

/// Records below this number belong to the file system, some of them reserved and empty.
const FIRST_USER_RECORD: u64 = 16;

/// Failed reads with which a scan gives up. A disk can try for several seconds before it calls
/// a sector lost, so this many already take the better part of an hour, and a tree with so many
/// holes would say little about the volume.
const MAX_FAILED_READS: usize = 512;
/// Records read again at most. In use, a volume has a few that need it. With so many it is
/// damaged, and reading one by one would take a disk that seeks more than minutes.
const MAX_RECORDS_READ_AGAIN: u32 = 20_000;
/// What a scan may read of attribute lists outside of their records in any case. Small tables
/// need more than their lists take, as those of files that change are read at each attempt.
const SOME_LISTS: Lists = Lists {
    bytes: 256 * 1024 * 1024,
    reads: 10_000,
};
/// How long to wait before each attempt to read a file again: Windows can take a moment to write
/// down all the records it has changed.
const ATTEMPTS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_millis(400),
];

/// What the system answers once the disk is gone, or another one is in its place. After any
/// other error the rest may be fine.
const GONE: [u32; 13] = [
    ERROR_INVALID_HANDLE,
    ERROR_BAD_UNIT,
    ERROR_NOT_READY,
    ERROR_WRONG_DISK,
    ERROR_DEV_NOT_EXIST,
    ERROR_DEVICE_UNREACHABLE,
    ERROR_NO_SUCH_DEVICE,
    ERROR_UNRECOGNIZED_VOLUME,
    ERROR_FILE_INVALID,
    ERROR_MEDIA_CHANGED,
    ERROR_NO_MEDIA_IN_DRIVE,
    ERROR_DEVICE_NOT_CONNECTED,
    ERROR_DEVICE_REMOVED,
];

/// The reads of a scan that have failed so far.
#[derive(Default)]
pub(super) struct Failures(AtomicUsize);

impl Failures {
    /// Gives the error back if the scan cannot go on after it: the disk is gone, or this was one
    /// failure too many. A disk that is gone does not count as a failure.
    pub fn note(&self, error: io::Error) -> io::Result<()> {
        if Self::is_fatal(&error) || self.0.fetch_add(1, Ordering::Relaxed) + 1 >= MAX_FAILED_READS
        {
            Err(error)
        } else {
            Ok(())
        }
    }

    /// The disk is gone, or an answer of the file system makes no sense.
    pub fn is_fatal(error: &io::Error) -> bool {
        match error.raw_os_error() {
            Some(code) => GONE.contains(&(code as u32)),
            None => error.kind() == io::ErrorKind::InvalidData,
        }
    }
}

/// What came out of one read.
#[derive(Default)]
pub(super) struct Batch {
    /// Files that one record describes entirely.
    pub whole: Vec<ParsedRecord>,
    pub pieces: Vec<Piece>,
    /// Records in use that hold nothing, or nonsense. They may just have been written.
    pub suspicious: Vec<u64>,
    /// Records in use that the disk cannot read.
    pub lost: Vec<u64>,
}

impl Batch {
    /// Interprets record `number`, which `in_use` says the bitmap has as such.
    pub fn add(&mut self, bytes: &mut [u8], number: u64, in_use: bool, space: Space) {
        // Which of the others are read depends on the disk, so none of them counts. A file made
        // since the bitmap was read is in the change journal.
        if !in_use {
            return;
        }
        match slot(Piece::parse(bytes, number), bytes, space) {
            Slot::Record(piece) if piece.is_whole() => self.whole.push(piece.record),
            Slot::Record(piece) => self.pieces.push(piece),
            Slot::Damaged => self.suspicious.push(number),
            Slot::Free => {}
        }
    }

    pub fn names(&self) -> usize {
        let pieces = self.pieces.iter().map(|piece| &piece.record);
        let records = self.whole.iter().chain(pieces);
        records.map(|record| record.links.len()).sum()
    }
}

/// What is in the place of a record.
#[derive(Clone)]
pub(super) enum Slot {
    /// Marked as no longer in use: its file has been deleted.
    Free,
    /// Not a record, or none that could be read.
    Damaged,
    Record(Piece),
}

/// Looks at a record again. `parse` is [`Piece::parse`] or [`Piece::parse_restored`].
pub(super) fn look_closely(
    bytes: &mut [u8],
    number: u64,
    space: Space,
    parse: impl FnOnce(&mut [u8], u64) -> Result<Option<Piece>, RecordError>,
) -> Slot {
    let parsed = parse(bytes, number);
    match slot(parsed, bytes, space) {
        // Of a whole file too: a stray record may claim one of its streams.
        Slot::Record(piece) if piece.is_whole() => {
            Piece::with_parts(piece.record, bytes, number).map_or(Slot::Damaged, Slot::Record)
        }
        other => other,
    }
}

fn slot(parsed: Result<Option<Piece>, RecordError>, bytes: &[u8], space: Space) -> Slot {
    match parsed {
        // The clusters of a file in several records are only known with all of them.
        Ok(Some(piece))
            if piece.is_whole() && !space.fits(piece.record.mapped, piece.record.allocated) =>
        {
            Slot::Damaged
        }
        Ok(Some(piece)) => Slot::Record(piece),
        // All zeros: nothing was ever written here.
        Ok(None) if !bytes.starts_with(b"FILE") => Slot::Damaged,
        Ok(None) => Slot::Free,
        Err(_) => Slot::Damaged,
    }
}

/// Where the files go once it is settled what they are.
pub(super) trait Settled {
    fn add(&mut self, record: &ParsedRecord);
    fn ids(&self) -> impl Iterator<Item = u64>;
}

impl Settled for TreeBuilder {
    fn add(&mut self, record: &ParsedRecord) {
        add_to_tree(self, record);
    }

    fn ids(&self) -> impl Iterator<Item = u64> {
        self.file_ids()
    }
}

impl Settled for Vec<OwnedRecord> {
    fn add(&mut self, record: &ParsedRecord) {
        self.push(OwnedRecord {
            file_id: record.file_id,
            links: record.links.clone(),
            logical: record.logical,
            allocated: record.allocated,
            modified: record.modified.unwrap_or(i64::MIN),
            flags: record.flags,
        });
    }

    fn ids(&self) -> impl Iterator<Item = u64> {
        self.iter().map(|record| record.file_id)
    }
}

/// Settles records with the rules of a full scan. What would be read again there is looked up
/// in `records`. Returns with the files the number of those that could not be made sense of.
pub(super) fn settle(
    batch: Batch,
    records: impl Reread,
    space: Space,
) -> Result<(Vec<OwnedRecord>, u64), ScanError> {
    let mut collector = Collector::new(Vec::new());
    collector.add(batch);
    let progress = Progress::default();
    collector.settle(&mut Again::known(records, space, &progress))?;
    Ok((collector.files, collector.unreadable))
}

/// The lowest of the numbers added, as many as are read again at most. The others are only
/// counted. Which ones they are does not depend on the order in which they come.
#[derive(Default)]
struct Lowest {
    /// Up to twice as many until they are trimmed.
    numbers: Vec<u64>,
    left_out: u64,
}

impl Lowest {
    const MOST: usize = MAX_RECORDS_READ_AGAIN as usize;

    fn add(&mut self, number: u64) {
        self.numbers.push(number);
        if self.numbers.len() == 2 * Self::MOST {
            self.trim();
        }
    }

    /// Leaves the numbers in order.
    fn trim(&mut self) {
        self.numbers.sort_unstable();
        self.left_out += self.numbers.len().saturating_sub(Self::MOST) as u64;
        self.numbers.truncate(Self::MOST);
    }

    fn count(&self) -> u64 {
        self.numbers.len() as u64 + self.left_out
    }
}

pub(super) struct Collector<T = TreeBuilder> {
    files: T,
    /// What belongs to files of several records.
    pieces: Vec<Packed>,
    suspicious: Lowest,
    /// Records that could not be read or made sense of. Those found again later stay in it.
    lost: Lowest,
    found_again: HashSet<u64>,
    /// What else could not be made sense of.
    unreadable: u64,
}

impl Collector {
    /// Settles what is in doubt and builds the tree. Returns with it the number of records that
    /// could not be made sense of.
    pub fn finish(
        self,
        source: &dyn BlockSource,
        geometry: &Geometry,
        layout: &MftLayout,
        failures: &Failures,
        progress: &Progress,
    ) -> Result<(Tree, u64), ScanError> {
        self.finish_with(Again {
            records: OnDisk {
                source,
                geometry,
                records: layout.records(geometry)?,
                in_use: &layout.in_use,
                failures,
                lists: Lists::for_table(geometry),
            },
            space: Space::of(geometry),
            progress,
            left: MAX_RECORDS_READ_AGAIN,
            attempts: ATTEMPTS,
        })
    }

    fn finish_with(mut self, mut again: Again<'_, OnDisk<'_>>) -> Result<(Tree, u64), ScanError> {
        self.settle(&mut again)?;
        let progress = again.progress;
        let tree = self.files.try_finish(|| check(progress))?;
        let lost = self.lost.count() - self.found_again.len() as u64;
        let unreadable = self.unreadable + lost;
        let unreadable = unreadable.saturating_add(tree.skipped());
        Ok((tree, unreadable))
    }
}

impl<T: Settled> Collector<T> {
    pub fn new(files: T) -> Self {
        Self {
            files,
            pieces: Vec::new(),
            suspicious: Lowest::default(),
            lost: Lowest::default(),
            found_again: HashSet::new(),
            unreadable: 0,
        }
    }

    pub fn add(&mut self, batch: Batch) {
        batch.lost.iter().for_each(|&n| self.lost.add(n));
        batch
            .suspicious
            .iter()
            .for_each(|&n| self.suspicious.add(n));
        for record in &batch.whole {
            self.place(record);
        }
        self.pieces.extend(batch.pieces.iter().map(Packed::new));
    }

    /// Puts the files of several records together and settles what is in doubt. As only so many
    /// records are read again, everything here goes by the numbers of the records, never by the
    /// order in which they have come.
    fn settle<R: Reread>(&mut self, again: &mut Again<'_, R>) -> Result<(), ScanError> {
        let mut suspicious = mem::take(&mut self.suspicious);
        suspicious.trim();
        self.unreadable += suspicious.left_out;
        for number in suspicious.numbers {
            match again.look(number)? {
                Slot::Free => {}
                Slot::Damaged => self.lost.add(number),
                Slot::Record(piece) if piece.is_whole() => self.place(&piece.record),
                Slot::Record(piece) => self.pieces.push(Packed::new(&piece)),
            }
        }
        self.lost.trim();

        let mut pieces = mem::take(&mut self.pieces);
        let number = |id: u64| id & RECORD_NUMBER_MASK;
        pieces.sort_unstable_by_key(|p| (number(p.base_id), p.base_id, number(p.file_id)));
        let mut strays = Strays::default();
        let doubtful = self.put_together(again, &pieces, &mut strays)?;
        self.settle_doubtful(again, &pieces, doubtful, &mut strays)?;
        self.settle_strays(again, &pieces, strays)
    }

    /// Places the files whose records are all there and fit. Returns where in `pieces` the
    /// others are.
    fn put_together<R: Reread>(
        &mut self,
        again: &mut Again<'_, R>,
        pieces: &[Packed],
        strays: &mut Strays,
    ) -> Result<Vec<Range<usize>>, ScanError> {
        let mut doubtful = Vec::new();
        let mut elsewhere = Vec::new();
        let mut start = 0;
        for group in pieces.chunk_by(|a, b| a.base_id == b.base_id) {
            check(again.progress)?;
            let range = start..start + group.len();
            start = range.end;
            let Some(base) = base_of(group) else {
                strays.pieces.extend(range);
                continue;
            };
            match base.list {
                Some(List::Elsewhere { ref runs, .. }) => {
                    elsewhere.push((runs.first().and_then(|run| run.lcn), range));
                }
                Some(List::Here(ref listed)) => {
                    let listed = listed.clone();
                    if !self.fits(again, pieces, range.clone(), base, &listed, strays) {
                        doubtful.push(range);
                    }
                }
                None => doubtful.push(range),
            }
        }
        // As they are on the disk, for those that have to seek.
        elsewhere.sort_unstable_by_key(|(cluster, range)| (*cluster, range.start));
        for (_, range) in elsewhere {
            check(again.progress)?;
            let fits = match base_of(&pieces[range.clone()]) {
                Some(base) => again.listed(&base)?.is_some_and(|listed| {
                    self.fits(again, pieces, range.clone(), base, &listed, strays)
                }),
                None => false,
            };
            if !fits {
                doubtful.push(range);
            }
        }
        doubtful.sort_unstable_by_key(|range| range.start);
        Ok(doubtful)
    }

    /// Places a file if the pieces its list names are there and fit. The others of the group are
    /// strays then.
    fn fits<R: Reread>(
        &mut self,
        again: &Again<'_, R>,
        pieces: &[Packed],
        group: Range<usize>,
        base: Piece,
        listed: &[Held],
        strays: &mut Strays,
    ) -> bool {
        let base_id = base.record.file_id;
        let mut extensions = Vec::new();
        let mut others = Vec::new();
        for index in group.filter(|&index| pieces[index].file_id != base_id) {
            if names(listed, pieces[index].file_id) {
                extensions.extend(pieces[index].unpack());
            } else {
                others.push(index);
            }
        }
        let streams = (!others.is_empty()).then(|| starts(extensions.iter().chain([&base])));
        let Some(file) = assemble(base, extensions, listed, again.space) else {
            return false;
        };
        self.place(&file);
        if let Some(streams) = streams {
            strays.add(base_id, others, streams);
        }
        true
    }

    /// Reads files again whose records do not belong together. If that does not help, what the
    /// base record holds itself is kept.
    fn settle_doubtful<R: Reread>(
        &mut self,
        again: &mut Again<'_, R>,
        pieces: &[Packed],
        mut doubtful: Vec<Range<usize>>,
        strays: &mut Strays,
    ) -> Result<(), ScanError> {
        for pause in again.attempts {
            if doubtful.is_empty() || again.left == 0 {
                break;
            }
            pause_for(pause, again.progress)?;
            let mut still = Vec::new();
            for group in doubtful {
                let base_id = pieces[group.start].base_id;
                match again.file(base_id)? {
                    Now::Gone => {}
                    Now::Broken => still.push(group),
                    Now::Whole(now) => {
                        self.place_again(&now);
                        let is_other = |&index: &usize| {
                            let id = pieces[index].file_id;
                            id != base_id && !names(&now.listed, id)
                        };
                        let others: Vec<_> = group.filter(is_other).collect();
                        if !others.is_empty() {
                            strays.add(base_id, others, now.streams);
                        }
                    }
                }
            }
            doubtful = still;
        }
        for group in doubtful {
            check(again.progress)?;
            let group = &pieces[group];
            if let Some(mut base) = base_of(group) {
                let clusters = StreamClusters::of(group.iter().filter_map(Packed::unpack));
                let taken = base.taken(&clusters, again.space);
                base.record.allocated = taken.min(again.space.bytes(u64::MAX));
                if base.record.links.is_empty() {
                    self.place_apart(base.record);
                } else {
                    self.unreadable += 1;
                    self.files.add(&base.record);
                }
            }
        }
        Ok(())
    }

    /// Finds out about extensions that no file is known to have.
    fn settle_strays<R: Reread>(
        &mut self,
        again: &mut Again<'_, R>,
        pieces: &[Packed],
        mut strays: Strays,
    ) -> Result<(), ScanError> {
        if strays.pieces.is_empty() {
            return Ok(());
        }
        strays.pieces.sort_unstable();
        let base_id = |&index: &usize| pieces[index].base_id;
        let mut in_tree: HashSet<u64> = strays.pieces.iter().map(base_id).collect();
        let placed = self.files.ids().filter(|id| in_tree.contains(id));
        in_tree = placed.collect();

        for group in strays.pieces.chunk_by(|a, b| base_id(a) == base_id(b)) {
            let base_id = base_id(&group[0]);
            let mut is_in_tree = in_tree.contains(&base_id);
            // The streams that the file is known to have.
            let mut streams = strays.streams.remove(&base_id);
            let mut listed = Arc::default();
            if let Now::Whole(now) = again.file(base_id)? {
                if !is_in_tree {
                    self.place_again(&now);
                    is_in_tree = true;
                }
                streams.get_or_insert_default().extend(now.streams);
                listed = now.listed;
            }
            // Of a file in the tree nothing may be counted twice, so in doubt it is left out.
            let unknown = is_in_tree && streams.is_none();
            let mut taken = streams.unwrap_or_default();
            // One can say the size of a stream that goes on in the others.
            let all = group.iter().filter_map(|&at| pieces[at].unpack());
            let clusters = StreamClusters::of(all);
            let mut most = again.space.bytes(u64::MAX);
            for &index in group {
                // The file has grown since it was read, or has only now been read.
                if names(&listed, pieces[index].file_id) {
                    continue;
                }
                if let Some(mut stray) = self.still_there(again, &pieces[index])? {
                    let own = starts([&stray]);
                    stray.record.allocated = stray.taken(&clusters, again.space).min(most);
                    if unknown || !taken.is_disjoint(&own) {
                        stray.record.allocated = 0;
                        stray.record.logical = 0;
                    }
                    most -= stray.record.allocated;
                    taken.extend(own);
                    stray.record.flags = Flags(stray.record.flags.0 & !Flags::DIRECTORY.0);
                    self.place_apart(stray.record);
                }
            }
        }
        Ok(())
    }

    /// The piece, unless its record is known to have become something else: a change like any
    /// other.
    fn still_there<R: Reread>(
        &self,
        again: &mut Again<'_, R>,
        piece: &Packed,
    ) -> Result<Option<Piece>, ScanError> {
        let same = match again.look(piece.file_id & RECORD_NUMBER_MASK)? {
            Slot::Free => false,
            Slot::Record(now) => {
                now.record.file_id == piece.file_id && now.record.base_id == Some(piece.base_id)
            }
            Slot::Damaged => true,
        };
        Ok(if same { piece.unpack() } else { None })
    }

    /// Places a file that has been read again. Records of it that could not be read before no
    /// longer count as such.
    fn place_again(&mut self, now: &Whole) {
        self.place(&now.file);
        let listed = now.listed.iter().map(|held| held.reference);
        for id in listed.chain([now.file.file_id]) {
            let number = id & RECORD_NUMBER_MASK;
            if self.lost.numbers.binary_search(&number).is_ok() {
                self.found_again.insert(number);
            }
        }
    }

    fn place(&mut self, record: &ParsedRecord) {
        if !record.links.is_empty() {
            self.files.add(record);
            return;
        }
        // The records NTFS reserves for later are in use, without a name or content.
        let reserved = record.file_id & RECORD_NUMBER_MASK < FIRST_USER_RECORD;
        if !reserved || record.allocated > 0 {
            self.place_apart(record.clone());
        }
    }

    /// Keeps the space of a record that belongs to no known name: with a made-up one, among the
    /// orphans of the tree. It is there as it names itself as its parent, and never a real
    /// folder, where it would look like something that can be opened.
    fn place_apart(&mut self, mut record: ParsedRecord) {
        self.unreadable += 1;
        let name = format!("<record {}>", record.file_id & RECORD_NUMBER_MASK);
        record.links = vec![OwnedLink {
            parent_id: record.file_id,
            name: name.into_bytes(),
        }];
        self.files.add(&record);
    }
}

/// The base record among the pieces of a file.
fn base_of(group: &[Packed]) -> Option<Piece> {
    let base = group.iter().find(|piece| piece.file_id == piece.base_id)?;
    // Damaged, an extension could name itself.
    base.unpack().filter(|base| base.record.base_id.is_none())
}

/// Extensions that no file is known to have, by their places among the pieces.
#[derive(Default)]
struct Strays {
    pieces: Vec<usize>,
    /// The streams of files in the tree that some of them name as theirs.
    streams: HashMap<u64, HashSet<u64>>,
}

impl Strays {
    fn add(&mut self, base_id: u64, pieces: Vec<usize>, streams: HashSet<u64>) {
        self.pieces.extend(pieces);
        self.streams.insert(base_id, streams);
    }
}

/// How a file is now.
pub(super) enum Now {
    Gone,
    Whole(Whole),
    /// Some of it is damaged or does not fit the rest.
    Broken,
}

pub(super) struct Whole {
    file: ParsedRecord,
    /// What its attribute list says, if it has one.
    listed: Arc<[Held]>,
    /// The streams that start in its records.
    streams: HashSet<u64>,
}

/// Where a second look at a record is taken.
pub(super) trait Reread {
    fn record(&mut self, number: u64) -> Result<Slot, ScanError>;

    /// Whether the base record of a file can be there at all.
    fn may_be_base(&self, _number: u64) -> bool {
        true
    }

    /// What an attribute list says that is `len` bytes in these clusters. `None` if that cannot
    /// be told.
    fn list(&mut self, runs: &[Run], len: u64) -> Result<Option<Arc<[Held]>>, ScanError>;
}

/// The table of files as it is on the disk now.
struct OnDisk<'a> {
    source: &'a dyn BlockSource,
    geometry: &'a Geometry,
    records: Records<'a>,
    /// The bitmap of the table, as it was when the scan began.
    in_use: &'a [u8],
    failures: &'a Failures,
    /// Files whose list is too much for what is left of these count as damaged.
    lists: Lists,
}

impl Reread for OnDisk<'_> {
    fn record(&mut self, number: u64) -> Result<Slot, ScanError> {
        match self.records.read(self.source, number) {
            Ok(Some(mut bytes)) => Ok(look_closely(
                &mut bytes,
                number,
                Space::of(self.geometry),
                Piece::parse,
            )),
            Ok(None) => Ok(Slot::Damaged),
            Err(ScanError::Io(error)) => {
                self.failures.note(error).map_err(ScanError::Io)?;
                Ok(Slot::Damaged)
            }
            Err(error) => Err(error),
        }
    }

    /// Which files there are must not depend on what leads to them. The extensions of a file can
    /// be newer than the bitmap: one that grows gets more.
    fn may_be_base(&self, number: u64) -> bool {
        is_in_use(self.in_use, number)
    }

    fn list(&mut self, runs: &[Run], len: u64) -> Result<Option<Arc<[Held]>>, ScanError> {
        let (source, geometry) = (self.source, self.geometry);
        read_list(source, geometry, self.failures, runs, len, &mut self.lists)
    }
}

/// [`Reread::list`] from the disk, if `lists` has enough left for it.
pub(super) fn read_list(
    source: &dyn BlockSource,
    geometry: &Geometry,
    failures: &Failures,
    runs: &[Run],
    len: u64,
    lists: &mut Lists,
) -> Result<Option<Arc<[Held]>>, ScanError> {
    let read = OutsideList::new(geometry, runs, len).and_then(|list| {
        let (bytes, reads) = list.cost(geometry);
        let enough = lists.take(bytes, reads);
        enough.then(|| list.read(source, geometry)).transpose()
    });
    match read {
        Ok(list) => Ok(list.and_then(|list| Some(listed_records(&list).ok()?.into()))),
        Err(ScanError::Io(error)) => {
            failures.note(error).map_err(ScanError::Io)?;
            Ok(None)
        }
        Err(ScanError::Unsupported(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// What may still be read of attribute lists outside of their records.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lists {
    bytes: u64,
    reads: u64,
}

impl Lists {
    pub const NO_LIMIT: Self = Self {
        bytes: u64::MAX,
        reads: u64::MAX,
    };

    /// More than the lists of a healthy table can take, however its files are spread. But many
    /// records can point to the same clusters, and each claim the longest list there can be.
    ///
    /// An entry is at most a third larger than the attribute that it stands for, so all lists
    /// together are shorter than twice the table. Each file can have one, which is read up to
    /// the end of a sector, and at worst every cluster of it is in another place.
    fn for_table(geometry: &Geometry) -> Self {
        let record_len = u64::from(geometry.bytes_per_record);
        let records = geometry.mft_valid_len / record_len;
        let sector = u64::from(geometry.bytes_per_sector);
        let clusters = record_len.div_ceil(u64::from(geometry.bytes_per_cluster));
        let bytes = records.saturating_mul(2 * record_len + sector);
        let reads = records.saturating_mul(2 * clusters);
        Self {
            bytes: bytes.max(SOME_LISTS.bytes),
            reads: reads.max(SOME_LISTS.reads),
        }
    }

    /// Whether there is enough left for a list, which is then taken off.
    fn take(&mut self, bytes: u64, reads: u64) -> bool {
        let bytes = self.bytes.checked_sub(bytes);
        let reads = self.reads.checked_sub(reads);
        let (Some(bytes), Some(reads)) = (bytes, reads) else {
            return false;
        };
        *self = Self { bytes, reads };
        true
    }
}

/// Looks at single records again, after everything has been read.
pub(super) struct Again<'a, R> {
    records: R,
    space: Space,
    progress: &'a Progress,
    /// How many more records may be read.
    left: u32,
    attempts: [Duration; 3],
}

impl<'a, R: Reread> Again<'a, R> {
    /// For records that are at hand, and will not change by waiting.
    pub fn known(records: R, space: Space, progress: &'a Progress) -> Self {
        Self {
            records,
            space,
            progress,
            left: u32::MAX,
            attempts: [Duration::ZERO; 3],
        }
    }

    /// Once too many records have been read again, the others count as damaged.
    fn look(&mut self, number: u64) -> Result<Slot, ScanError> {
        check(self.progress)?;
        if self.left == 0 {
            return Ok(Slot::Damaged);
        }
        self.left -= 1;
        self.records.record(number)
    }

    /// Reads a file with all the records its attribute list names.
    pub fn file(&mut self, base_id: u64) -> Result<Now, ScanError> {
        let number = base_id & RECORD_NUMBER_MASK;
        if !self.records.may_be_base(number) {
            return Ok(Now::Gone);
        }
        let base = match self.look(number)? {
            Slot::Free => return Ok(Now::Gone),
            Slot::Damaged => return Ok(Now::Broken),
            // The place now belongs to another file, made after this scan has begun.
            Slot::Record(piece) if piece.record.file_id != base_id => return Ok(Now::Gone),
            Slot::Record(piece) if piece.record.base_id.is_some() => return Ok(Now::Gone),
            Slot::Record(piece) => piece,
        };
        let Some(listed) = self.listed(&base)? else {
            return Ok(Now::Broken);
        };
        let mut extensions = Vec::new();
        for &held in listed.iter().filter(|held| held.reference != base_id) {
            match self.look(held.reference & RECORD_NUMBER_MASK)? {
                // Before it is kept: a list can name one record under any number of ids.
                Slot::Record(piece) if piece.is_held(held, base_id) => extensions.push(piece),
                _ => return Ok(Now::Broken),
            }
        }
        let streams = starts(extensions.iter().chain([&base]));
        Ok(match assemble(base, extensions, &listed, self.space) {
            Some(file) => Now::Whole(Whole {
                file,
                listed,
                streams,
            }),
            None => Now::Broken,
        })
    }

    /// What the attribute list of a base record says, wherever it is stored. `None` if that
    /// cannot be told.
    fn listed(&mut self, base: &Piece) -> Result<Option<Arc<[Held]>>, ScanError> {
        match &base.list {
            None => Ok(Some(Arc::default())),
            Some(List::Here(listed)) => Ok(Some(Arc::clone(listed))),
            Some(List::Elsewhere { runs, len }) => self.records.list(runs, *len),
        }
    }
}

fn pause_for(mut pause: Duration, progress: &Progress) -> Result<(), ScanError> {
    while !pause.is_zero() {
        check(progress)?;
        let step = pause.min(Duration::from_millis(20));
        thread::sleep(step);
        pause -= step;
    }
    check(progress)
}

fn add_to_tree(builder: &mut TreeBuilder, record: &ParsedRecord) {
    let mut add = |links: &[Link<'_>]| {
        builder.add(&Record {
            file_id: record.file_id,
            links,
            logical: record.logical,
            allocated: record.allocated,
            modified: record.modified.unwrap_or(i64::MIN),
            flags: record.flags,
        });
    };
    let mut links = record.links.iter().map(|link| Link {
        parent_id: link.parent_id,
        name: &link.name,
    });
    // Nearly every file has one name, which needs no list.
    match (links.next(), links.len()) {
        (Some(only), 0) => add(&[only]),
        (first, _) => add(&first.into_iter().chain(links).collect::<Vec<_>>()),
    }
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../tests/support/record_builder.rs"]
mod record_builder;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use windows_sys::Win32::Foundation::ERROR_CRC;

    use super::record_builder::*;
    use super::*;
    use crate::ntfs::record::Run;

    const CLUSTER: u64 = 4096;
    const TABLE: u64 = 4;
    const RECORDS: u64 = 256;
    /// Where an attribute list is that is not in its record.
    const LIST: u64 = 100;
    /// A record that was still empty when it was read first.
    const NEW: u64 = 210;
    const FILETIME: u64 = 132_000_000_000_000_000;

    struct Disk(Vec<u8>);

    impl BlockSource for Disk {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            buf.copy_from_slice(&self.0[offset as usize..][..buf.len()]);
            Ok(())
        }
    }

    impl Disk {
        fn record(&mut self, number: u64) -> &mut [u8] {
            &mut self.0[(TABLE * CLUSTER + number * 1024) as usize..][..1024]
        }
    }

    fn root() -> u64 {
        reference(5, 5)
    }

    fn list(entries: &[(u32, u64)]) -> Vec<u8> {
        let entry = |&(kind, reference): &(u32, u64)| {
            let mut entry = vec![0; 0x20];
            put32(&mut entry, 0, kind);
            put16(&mut entry, 4, 0x20);
            entry[7] = 0x1A;
            put64(&mut entry, 0x10, reference);
            entry
        };
        entries.iter().flat_map(entry).collect()
    }

    fn named(name: &str) -> RecordBuilder {
        RecordBuilder::new()
            .standard_information(FILETIME, 0)
            .file_name(root(), name, WIN32)
    }

    fn with_list(name: &str, entries: &[(u32, u64)]) -> RecordBuilder {
        RecordBuilder::new()
            .standard_information(FILETIME, 0)
            .resident(ATTRIBUTE_LIST, "", &list(entries))
            .file_name(root(), name, WIN32)
    }

    fn extension(base: u64, kind: u32, clusters: u64) -> RecordBuilder {
        let stream = NonResident::plain(clusters, clusters * CLUSTER);
        RecordBuilder::new()
            .base(reference(base, 1))
            .non_resident(kind, "", stream)
    }

    /// A table with every kind of trouble, and the records that the first reads could not get.
    fn troubled() -> (Disk, Vec<u64>) {
        let mut disk = Disk(vec![0; (128 * CLUSTER) as usize]);
        let own = |base: u64| {
            let own = reference(base, 1);
            [(STANDARD_INFORMATION, own), (FILE_NAME, own)]
        };
        let base = |name: &str, base: u64, extensions: &[(u32, u64)]| {
            with_list(name, &[&own(base)[..], extensions].concat())
        };
        let names = |base: u64, name: &str| {
            RecordBuilder::new()
                .base(reference(base, 1))
                .file_name(root(), name, WIN32)
        };
        let data = |number: u64| (DATA, reference(number, 1));

        let outside = list(&[&own(80)[..], &[data(81), (BITMAP, reference(82, 1))]].concat());
        let at = (LIST * CLUSTER) as usize;
        disk.0[at..at + outside.len()].copy_from_slice(&outside);
        let outside = NonResident {
            allocated: CLUSTER,
            real: outside.len() as u64,
            runs: encode_runs(&[(Some(LIST), 1)]),
            ..NonResident::default()
        };
        let records = [
            // Whole, with an extension that claims its data and one that does not.
            (
                60,
                named("whole").non_resident(DATA, "", NonResident::plain(2, 8192)),
            ),
            (61, extension(60, DATA, 2)),
            (62, extension(60, BITMAP, 3)),
            // Spread over 100, 30 and 160. It does not know 40 and 170.
            (
                100,
                base("spread", 100, &[(FILE_NAME, reference(30, 1)), data(160)]),
            ),
            (30, names(100, "second name")),
            (160, extension(100, DATA, 5)),
            (40, extension(100, DATA, 7)),
            (170, extension(100, BITMAP, 1)),
            // One of its records has been used again.
            (70, base("broken", 70, &[(DATA, reference(71, 9))])),
            (71, extension(70, DATA, 4)),
            // The list is elsewhere, and does not name 83.
            (
                80,
                RecordBuilder::new()
                    .standard_information(FILETIME, 0)
                    .non_resident(ATTRIBUTE_LIST, "", outside)
                    .file_name(root(), "outside", WIN32),
            ),
            (81, extension(80, DATA, 6)),
            (82, extension(80, BITMAP, 1)),
            (83, extension(80, DATA, 9)),
            // Both claim the data of a file that is not there. The lower number counts, however
            // often its record has been used.
            (90, extension(95, DATA, 10).sequence(2)),
            (91, extension(95, DATA, 11)),
            // The base could not be read at first.
            (110, base("late", 110, &[data(111)])),
            (111, extension(110, DATA, 12)),
            (NEW, named("new")),
        ];
        for (number, record) in records {
            disk.record(number).copy_from_slice(&record.build());
        }
        (disk, vec![110])
    }

    type Entries = BTreeMap<String, (u64, u64, u64, u16, i64)>;

    fn entries(tree: &Tree) -> Entries {
        let mut entries = Entries::new();
        let mut pending = vec![tree.root()];
        while let Some(id) = pending.pop() {
            let names = tree.path(id).into_iter();
            let path: Vec<_> = names.map(|name| String::from_utf8_lossy(name)).collect();
            let own = tree.own(id);
            let values = (
                tree.file_id(id),
                own.logical,
                own.allocated,
                tree.flags(id).0,
                own.modified,
            );
            assert_eq!(entries.insert(path.join("/"), values), None);
            pending.extend(tree.children(id));
        }
        entries
    }

    /// Hands over one record at a time in the order of `numbers`.
    fn collect(disk: &Disk, lost: &[u64], numbers: &[u64], left: u32) -> (Entries, u64) {
        collect_within(disk, lost, numbers, left, SOME_LISTS)
    }

    fn collect_within(
        disk: &Disk,
        lost: &[u64],
        numbers: &[u64],
        left: u32,
        lists: Lists,
    ) -> (Entries, u64) {
        let geometry = Geometry {
            bytes_per_cluster: CLUSTER as u32,
            bytes_per_record: 1024,
            bytes_per_sector: 512,
            mft_start_lcn: TABLE,
            mft_valid_len: RECORDS * 1024,
            total_clusters: 128,
        };
        let layout = MftLayout {
            runs: vec![Run {
                lcn: Some(TABLE),
                clusters: RECORDS / 4,
            }],
            in_use: vec![0xFF; RECORDS as usize / 8],
        };
        let mut collector = Collector::new(TreeBuilder::new(root(), b"T:"));
        for &number in numbers {
            let mut batch = Batch::default();
            if lost.contains(&number) {
                batch.lost.push(number);
            } else {
                let mut bytes = vec![0; 1024];
                let at = TABLE * CLUSTER + number * 1024;
                if number != NEW {
                    disk.read_at(at, &mut bytes).unwrap();
                }
                batch.add(&mut bytes, number, true, Space::of(&geometry));
            }
            collector.add(batch);
        }
        let again = Again {
            records: OnDisk {
                source: disk,
                geometry: &geometry,
                records: layout.records(&geometry).unwrap(),
                in_use: &layout.in_use,
                failures: &Failures::default(),
                lists,
            },
            space: Space::of(&geometry),
            progress: &Progress::default(),
            left,
            attempts: [Duration::ZERO; 3],
        };
        let (tree, unreadable) = collector.finish_with(again).unwrap();
        (entries(&tree), unreadable)
    }

    #[test]
    fn the_order_of_arrival_does_not_matter() {
        let (disk, lost) = troubled();
        // The empty slots from 200 on use up what may be read again, at different points.
        let numbers: Vec<u64> = (24..220).filter(|n| !(112..150).contains(n)).collect();
        let empty = numbers
            .iter()
            .filter(|&&n| disk.0[(TABLE * CLUSTER + n * 1024) as usize] == 0);
        let empty = empty.count() as u32;
        let mut random = 0x9E37_79B9_7F4A_7C15_u64;
        for left in [
            0,
            1,
            empty / 2,
            empty,
            empty + 1,
            empty + 4,
            empty + 9,
            empty + 20,
            1000,
        ] {
            let expected = collect(&disk, &lost, &numbers, left);
            for (path, entry) in &expected.0 {
                // Clusters that a file in the tree has itself are not counted again.
                if ["40", "61", "83"]
                    .iter()
                    .any(|n| path.ends_with(&format!("record {n}>")))
                {
                    assert_eq!(entry.2, 0, "{left}: {path}");
                }
            }
            for round in 0..40 {
                let mut shuffled = numbers.clone();
                for last in (1..shuffled.len()).rev() {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    shuffled.swap(last, (random % (last as u64 + 1)) as usize);
                }
                let found = collect(&disk, &lost, &shuffled, left);
                assert_eq!(found, expected, "{left} left, round {round}");
            }
        }
    }

    #[test]
    fn every_kind_of_trouble_has_its_place() {
        let (disk, lost) = troubled();
        let numbers: Vec<u64> = (24..200)
            .filter(|&n| disk.0[(TABLE * CLUSTER + n * 1024) as usize] != 0)
            .collect();
        let (entries, unreadable) = collect(&disk, &lost, &numbers, 1000);
        let clusters: BTreeMap<_, _> = entries
            .iter()
            .filter(|(_, entry)| entry.3 & Flags::DIRECTORY.0 == 0)
            .map(|(path, entry)| (path.as_str(), entry.2 / CLUSTER))
            .collect();
        let expected = [
            ("T:/whole", 2),
            ("T:/spread", 5),
            ("T:/second name", 0),
            ("T:/broken", 0),
            ("T:/outside", 1 + 6 + 1),
            ("T:/late", 12),
            ("T:/<orphans>/<record 40>", 0),
            ("T:/<orphans>/<record 61>", 0),
            ("T:/<orphans>/<record 62>", 3),
            ("T:/<orphans>/<record 83>", 0),
            ("T:/<orphans>/<record 90>", 10),
            // The same data as 90 claims.
            ("T:/<orphans>/<record 91>", 0),
            ("T:/<orphans>/<record 170>", 1),
        ];
        assert_eq!(clusters, BTreeMap::from(expected));
        // The seven strays and the broken file. What was read in the end is not among them.
        assert_eq!(unreadable, 8);
    }

    #[test]
    fn a_list_that_may_not_be_read_costs_only_its_file() {
        let (disk, lost) = troubled();
        let numbers: Vec<u64> = (24..200)
            .filter(|&n| disk.0[(TABLE * CLUSTER + n * 1024) as usize] != 0)
            .collect();
        let whole = collect(&disk, &lost, &numbers, 1000);
        // Four entries, and the rest of their sector.
        let len = 512;
        let enough = Lists {
            bytes: len,
            reads: 1,
        };
        let found = collect_within(&disk, &lost, &numbers, 1000, enough);
        assert_eq!(found, whole);

        for lists in [
            Lists { reads: 0, ..enough },
            Lists {
                bytes: len - 1,
                ..enough
            },
        ] {
            let (mut entries, unreadable) = collect_within(&disk, &lost, &numbers, 1000, lists);
            // Only the cluster of the list itself is in the record of the file. Nothing says now
            // that record 83 is a stray.
            assert_eq!(entries["T:/outside"].2, CLUSTER);
            assert_eq!(unreadable, whole.1);
            let mut others = whole.0.clone();
            for entries in [&mut entries, &mut others] {
                for path in [
                    "T:",
                    "T:/<orphans>",
                    "T:/outside",
                    "T:/<orphans>/<record 83>",
                ] {
                    entries.remove(path);
                }
            }
            assert_eq!(entries, others);
        }
    }

    /// Records at hand, and how often one has been asked for.
    struct Known {
        slots: HashMap<u64, Slot>,
        asked: usize,
    }

    impl Reread for &mut Known {
        fn record(&mut self, number: u64) -> Result<Slot, ScanError> {
            self.asked += 1;
            Ok(self.slots.get(&number).cloned().unwrap_or(Slot::Damaged))
        }

        fn list(&mut self, _runs: &[Run], _len: u64) -> Result<Option<Arc<[Held]>>, ScanError> {
            Ok(None)
        }
    }

    fn table(records: u64, record_len: u32, sector: u32, cluster: u32) -> Geometry {
        Geometry {
            bytes_per_cluster: cluster,
            bytes_per_record: record_len,
            bytes_per_sector: sector,
            mft_start_lcn: TABLE,
            mft_valid_len: records * u64::from(record_len),
            total_clusters: 1 << 32,
        }
    }

    #[test]
    fn the_lists_of_a_healthy_table_are_all_read() {
        // Forty thousand lists of 8 KiB, whose 256 entries stand for 24 bytes each at least, and
        // lists in two pieces.
        for (files, bytes, reads, records) in [(40_000, 8192, 1, 7), (50_001, 8192, 2, 7)] {
            let mut lists = Lists::for_table(&table(files * records, 1024, 512, 4096));
            assert!((0..files).all(|_| lists.take(bytes, reads)), "{files}");
        }

        // Tables full of the smallest attributes there are, in files of few records and of many,
        // with every cluster of a list in another place.
        for (record_len, sector, cluster) in [
            (1024, 512, 512),
            (1024, 512, 4096),
            (1024, 4096, 4096),
            (4096, 512, 512),
            (4096, 4096, 4096),
            (4096, 4096, 65_536),
        ] {
            for records in [2, 3, 7, 100] {
                let files = 1_000_000 / records;
                let geometry = table(files * records, record_len, sector, cluster);
                let mut lists = Lists::for_table(&geometry);
                let len = records * u64::from(record_len) / 24 * 32;
                let bytes = len.next_multiple_of(u64::from(sector));
                let reads = len.div_ceil(u64::from(cluster));
                let enough = (0..files).all(|_| lists.take(bytes, reads));
                assert!(enough, "{records} of {geometry:?}");
            }
        }
    }

    #[test]
    fn records_that_share_a_long_list_do_not_all_read_it() {
        // 256 MiB, or 2.5 times the table.
        for (records, expected) in [(1_000, 1024), (100_000, 1024), (1_000_000, 9765)] {
            let mut lists = Lists::for_table(&table(records, 1024, 512, 4096));
            let read = (0..records * 2).filter(|_| lists.take(256 * 1024, 1));
            assert_eq!(read.count(), expected, "{records}");
        }
    }

    #[test]
    fn a_list_costs_what_is_read_of_it() {
        let run = |lcn, clusters| Run {
            lcn: Some(lcn),
            clusters,
        };
        let geometry = table(1000, 1024, 4096, 4096);
        for (runs, len, cost) in [
            (vec![run(100, 1)], 1024, (4096, 1)),
            (vec![run(100, 1), run(200, 1)], 4097, (8192, 2)),
            // Next to each other, and one that is not needed.
            (vec![run(100, 1), run(101, 1)], 8192, (8192, 1)),
            (vec![run(100, 1), run(200, 1)], 4096, (4096, 1)),
        ] {
            let list = OutsideList::new(&geometry, &runs, len).unwrap();
            assert_eq!(list.cost(&geometry), cost, "{runs:?}");
        }
    }

    #[test]
    fn a_reference_that_does_not_belong_ends_the_look_at_a_file() {
        let space = Space {
            bytes_per_cluster: CLUSTER,
            clusters: 128,
        };
        let slot = |number: u64, record: RecordBuilder| {
            let slot = look_closely(&mut record.build(), number, space, Piece::parse);
            assert!(matches!(slot, Slot::Record(_)));
            (number, slot)
        };
        // Record 30 under twenty sequence numbers, and records that belong to another file.
        let one = (2..22).map(|sequence| (DATA, reference(30, sequence)));
        let others = (31..51).map(|number| (DATA, reference(number, 1)));
        for entries in [one.collect::<Vec<_>>(), others.collect()] {
            let own = reference(24, 1);
            let own = [(STANDARD_INFORMATION, own), (FILE_NAME, own)];
            let base = with_list("file", &[&own[..], &entries].concat());
            let mut known = Known {
                slots: HashMap::from([slot(24, base)]),
                asked: 0,
            };
            let foreign = (30..51).map(|number| slot(number, extension(99, DATA, 1)));
            known.slots.extend(foreign);
            let progress = Progress::default();
            let now = Again::known(&mut known, space, &progress).file(reference(24, 1));
            assert!(matches!(now, Ok(Now::Broken)));
            // The file and the first of them.
            assert_eq!(known.asked, 2);
        }
    }

    #[test]
    fn what_cannot_be_read_has_a_limit_and_is_counted_all_the_same() {
        let most = u64::from(MAX_RECORDS_READ_AGAIN);
        let records = 5 * most;
        let mut kept = Vec::new();
        for backwards in [false, true] {
            let mut collector = Collector::new(TreeBuilder::new(root(), b"T:"));
            let mut starts: Vec<u64> = (0..records).step_by(1000).collect();
            if backwards {
                starts.reverse();
            }
            for start in starts {
                let numbers: Vec<u64> = (start..start + 1000).collect();
                collector.add(Batch {
                    suspicious: numbers.clone(),
                    lost: numbers,
                    ..Batch::default()
                });
                assert!(collector.suspicious.numbers.len() <= 2 * most as usize);
                assert!(collector.lost.numbers.len() <= 2 * most as usize);
            }
            collector.suspicious.trim();
            collector.lost.trim();
            for lowest in [&collector.suspicious, &collector.lost] {
                assert_eq!(lowest.count(), records);
                kept.push(lowest.numbers.clone());
            }
        }
        let lowest: Vec<u64> = (0..most).collect();
        assert!(kept.iter().all(|numbers| *numbers == lowest));
    }

    #[test]
    fn a_root_that_could_not_be_read_at_first_is_not_in_the_tree_yet() {
        let mut disk = Disk(vec![0; (128 * CLUSTER) as usize]);
        let entries = [
            (STANDARD_INFORMATION, root()),
            (FILE_NAME, root()),
            (INDEX_ALLOCATION, reference(30, 1)),
        ];
        let base = with_list(".", &entries).sequence(5).directory();
        disk.record(5).copy_from_slice(&base.build());
        let index = NonResident::plain(3, 3 * CLUSTER);
        let extension = RecordBuilder::new()
            .base(root())
            .non_resident(INDEX_ALLOCATION, "", index);
        disk.record(30).copy_from_slice(&extension.build());

        let (entries, unreadable) = collect(&disk, &[5], &[5, 30], 1000);
        assert_eq!((entries.len(), entries["T:"].2), (1, 3 * CLUSTER));
        assert_eq!(unreadable, 0);

        // Without another look at the root, its extension is all there is.
        let (entries, unreadable) = collect(&disk, &[5], &[5, 30], 0);
        assert_eq!(entries["T:"].2, 0);
        assert_eq!(entries["T:/<orphans>/<record 30>"].2, 3 * CLUSTER);
        assert_eq!(unreadable, 2);
    }

    #[test]
    fn the_last_failure_allowed_ends_the_scan() {
        let failures = Failures::default();
        let error = || io::Error::from_raw_os_error(ERROR_CRC as i32);
        for _ in 1..MAX_FAILED_READS {
            failures.note(error()).unwrap();
        }
        let last = failures.note(error()).unwrap_err();
        assert_eq!(last.raw_os_error(), Some(ERROR_CRC as i32));
    }

    #[test]
    fn a_disk_that_is_gone_is_not_a_read_that_failed() {
        let failures = Failures::default();
        for _ in 0..2 * MAX_FAILED_READS {
            let gone = io::Error::from_raw_os_error(ERROR_NOT_READY as i32);
            failures.note(gone).unwrap_err();
            let nonsense = io::Error::from(io::ErrorKind::InvalidData);
            failures.note(nonsense).unwrap_err();
        }
        let failed = io::Error::from_raw_os_error(ERROR_CRC as i32);
        failures.note(failed).unwrap();
    }
}
