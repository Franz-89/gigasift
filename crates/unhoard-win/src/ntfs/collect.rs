//! Puts the records of a volume into a tree, in whatever order they come.
//!
//! A volume in use changes while it is read. What does not fit together at the end is read
//! again, one record at a time, and only what stays that way is counted as unreadable.

use std::io;
use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use unhoard_core::change::OwnedLink;
use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{Progress, ScanError};
use unhoard_core::tree::{Tree, TreeBuilder};
use windows_sys::Win32::Foundation::{
    ERROR_CRC, ERROR_DATA_CHECKSUM_ERROR, ERROR_DEVICE_HARDWARE_ERROR, ERROR_DISK_CORRUPT,
    ERROR_DISK_OPERATION_FAILED, ERROR_FILE_CORRUPT, ERROR_GEN_FAILURE, ERROR_IO_DEVICE,
    ERROR_NO_SYSTEM_RESOURCES, ERROR_READ_FAULT, ERROR_SECTOR_NOT_FOUND, ERROR_SEM_TIMEOUT,
};

use super::assembly::{
    Groups, Piece, RECORD_NUMBER_MASK, assemble, listed_extensions, split, unpack,
};
use super::layout::{BlockSource, Geometry, MftLayout, Records, read_attribute_list};
use super::record::{
    AttributeList, ParsedRecord, RecordError, StreamPart, list_entries, stream_parts,
};

/// Records below this number belong to the file system, some of them reserved and empty.
const FIRST_USER_RECORD: u64 = 16;

/// Failed reads after which a scan gives up. A disk can try for several seconds before it calls
/// a sector lost, so this many already take the better part of an hour, and a tree with so many
/// holes would say little about the volume.
const MAX_FAILED_READS: usize = 512;
/// Records read again at most. In use, a volume has a few that need it. With so many it is
/// damaged, and reading one by one would take a disk that seeks more than minutes.
const MAX_RECORDS_READ_AGAIN: u32 = 20_000;
/// How long to wait before each attempt to read a file again: Windows can take a moment to write
/// down all the records it has changed.
const ATTEMPTS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_millis(400),
];

/// What a disk answers when it cannot read a place, while the rest may be fine. The last one
/// means that the system could not take a read of that size.
const DAMAGE: [u32; 12] = [
    ERROR_CRC,
    ERROR_SECTOR_NOT_FOUND,
    ERROR_READ_FAULT,
    ERROR_GEN_FAILURE,
    ERROR_SEM_TIMEOUT,
    ERROR_DATA_CHECKSUM_ERROR,
    ERROR_DEVICE_HARDWARE_ERROR,
    ERROR_IO_DEVICE,
    ERROR_DISK_OPERATION_FAILED,
    ERROR_FILE_CORRUPT,
    ERROR_DISK_CORRUPT,
    ERROR_NO_SYSTEM_RESOURCES,
];

/// The reads of a scan that have failed so far.
#[derive(Default)]
pub(super) struct Failures(AtomicUsize);

impl Failures {
    /// Whether more reads have failed than a volume can lose.
    pub fn too_many(&self) -> bool {
        self.0.load(Ordering::Relaxed) > MAX_FAILED_READS
    }

    /// Gives the error back if the scan cannot go on after it: the device is gone, say, or this
    /// was one failure too many.
    pub fn note(&self, error: io::Error) -> io::Result<()> {
        // Anything else is not a place that was lost, and counts as none.
        if Self::is_damage(&error) && self.0.fetch_add(1, Ordering::Relaxed) < MAX_FAILED_READS {
            Ok(())
        } else {
            Err(error)
        }
    }

    pub fn is_damage(error: &io::Error) -> bool {
        error
            .raw_os_error()
            .is_some_and(|code| DAMAGE.contains(&(code as u32)))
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
    pub unreadable: u64,
}

impl Batch {
    /// Interprets record `number`, which `in_use` says the bitmap has as such.
    pub fn add(&mut self, bytes: &mut [u8], number: u64, in_use: bool) {
        match look_at(bytes, number) {
            Slot::Record(piece) if piece.is_whole() => self.whole.push(piece.record),
            Slot::Record(piece) => self.pieces.push(piece),
            // Reads go through records that are not in use, which may hold anything.
            Slot::Damaged if in_use => self.suspicious.push(number),
            Slot::Damaged | Slot::Free => {}
        }
    }

    pub fn names(&self) -> usize {
        let pieces = self.pieces.iter().map(|piece| &piece.record);
        let records = self.whole.iter().chain(pieces);
        records.map(|record| record.links.len()).sum()
    }
}

/// What is in the place of a record.
pub(super) enum Slot {
    /// Marked as no longer in use: its file has been deleted.
    Free,
    /// Not a record, or none that could be read.
    Damaged,
    Record(Piece),
}

fn look_at(bytes: &mut [u8], number: u64) -> Slot {
    let parsed = Piece::parse(bytes, number);
    slot(parsed, bytes)
}

/// Looks at a record again, to know its streams even if it is a whole file: a stray record
/// may claim one of them. `parse` is [`Piece::parse`] or [`Piece::parse_restored`].
pub(super) fn look_closely(
    bytes: &mut [u8],
    number: u64,
    parse: impl FnOnce(&mut [u8], u64) -> Result<Option<Piece>, RecordError>,
) -> Slot {
    let parsed = parse(bytes, number);
    match slot(parsed, bytes) {
        Slot::Record(mut piece) => match stream_parts(bytes, number) {
            Ok(parts) => {
                piece.parts = parts;
                Slot::Record(piece)
            }
            Err(_) => Slot::Damaged,
        },
        other => other,
    }
}

fn slot(parsed: Result<Option<Piece>, RecordError>, bytes: &[u8]) -> Slot {
    match parsed {
        Ok(Some(piece)) => Slot::Record(piece),
        // All zeros: nothing was ever written here.
        Ok(None) if !bytes.starts_with(b"FILE") => Slot::Damaged,
        Ok(None) => Slot::Free,
        Err(_) => Slot::Damaged,
    }
}

pub(super) struct Collector {
    builder: TreeBuilder,
    groups: Groups,
    suspicious: Vec<u64>,
    unreadable: u64,
}

impl Collector {
    pub fn new(builder: TreeBuilder, geometry: &Geometry) -> Self {
        Self {
            builder,
            groups: Groups::new(u64::from(geometry.bytes_per_cluster)),
            suspicious: Vec::new(),
            unreadable: 0,
        }
    }

    pub fn add(&mut self, batch: Batch) {
        self.unreadable += batch.unreadable;
        self.suspicious.extend(batch.suspicious);
        for record in &batch.whole {
            self.place(record);
        }
        for piece in &batch.pieces {
            self.add_piece(piece);
        }
    }

    fn add_piece(&mut self, piece: &Piece) {
        if let Some(file) = self.groups.add(piece) {
            self.place(&file);
        }
    }

    /// Settles what is still in doubt and builds the tree. Returns with it the number of
    /// records that could not be made sense of.
    pub fn finish(
        mut self,
        source: &dyn BlockSource,
        geometry: &Geometry,
        layout: &MftLayout,
        failures: &Failures,
        progress: &Progress,
    ) -> Result<(Tree, u64), ScanError> {
        let mut again = Again {
            source,
            geometry,
            records: Box::new(FromTable {
                source,
                records: layout.records(geometry)?,
            }),
            failures,
            progress,
            left: MAX_RECORDS_READ_AGAIN,
        };
        for number in mem::take(&mut self.suspicious) {
            match again.look(number)? {
                Slot::Free => {}
                Slot::Damaged => self.unreadable += 1,
                Slot::Record(piece) if piece.is_whole() => self.place(&piece.record),
                Slot::Record(piece) => self.add_piece(&piece),
            }
        }

        let cluster = u64::from(geometry.bytes_per_cluster);
        let groups = mem::replace(&mut self.groups, Groups::new(cluster));
        let (mut doubtful, mut strays) = (Vec::new(), Vec::new());
        for (base_id, packed) in groups.into_rest() {
            check(progress)?;
            let (base, extensions) = split(unpack(&packed));
            let Some(base) = base else {
                strays.push((base_id, extensions));
                continue;
            };
            // A list stored elsewhere has not been read. If the parts fit, nothing is missing.
            let elsewhere = matches!(
                base.record.attribute_list,
                Some(AttributeList::NonResident { .. })
            );
            match elsewhere
                .then(|| assemble(base, extensions, None, cluster))
                .flatten()
            {
                Some(file) => self.place(&file),
                None => doubtful.push((base_id, packed)),
            }
        }
        self.settle_doubtful(&mut again, doubtful, &mut strays)?;
        for (base_id, extensions) in strays {
            self.settle_strays(&mut again, base_id, extensions)?;
        }

        let tree = self.builder.try_finish(|| check(progress))?;
        let unreadable = self.unreadable.saturating_add(tree.skipped());
        Ok((tree, unreadable))
    }

    /// Reads files again whose records do not belong together. If that does not help, what the
    /// base record holds itself is kept.
    fn settle_doubtful(
        &mut self,
        again: &mut Again<'_>,
        mut doubtful: Vec<(u64, Box<[u8]>)>,
        strays: &mut Vec<(u64, Vec<Piece>)>,
    ) -> Result<(), ScanError> {
        for pause in ATTEMPTS {
            if doubtful.is_empty() || again.left == 0 {
                break;
            }
            pause_for(pause, again.progress)?;
            let mut still = Vec::new();
            for (base_id, packed) in doubtful {
                match again.file(base_id)? {
                    Now::Gone => {}
                    Now::Broken { .. } => still.push((base_id, packed)),
                    Now::Whole { file, listed, .. } => {
                        self.place(&file);
                        let (_, mut others) = split(unpack(&packed));
                        others.retain(|e| listed.binary_search(&e.record.file_id).is_err());
                        if !others.is_empty() {
                            strays.push((base_id, others));
                        }
                    }
                }
            }
            doubtful = still;
        }
        for (_, packed) in doubtful {
            check(again.progress)?;
            if let (Some(base), _) = split(unpack(&packed)) {
                if base.record.links.is_empty() {
                    self.place_apart(base.record);
                } else {
                    self.unreadable += 1;
                    add_to_tree(&mut self.builder, &base.record);
                }
            }
        }
        Ok(())
    }

    /// Finds out about extensions that no file is known to have.
    fn settle_strays(
        &mut self,
        again: &mut Again<'_>,
        base_id: u64,
        extensions: Vec<Piece>,
    ) -> Result<(), ScanError> {
        let now = again.file(base_id)?;
        for stray in extensions {
            let id = stray.record.file_id;
            match again.look(id & RECORD_NUMBER_MASK)? {
                // Read a second time, it is no longer what it was: a change like any other.
                Slot::Free => continue,
                Slot::Record(now)
                    if (now.record.file_id, now.record.base_id) != (id, Some(base_id)) =>
                {
                    continue;
                }
                Slot::Record(_) | Slot::Damaged => {}
            }
            if let Some(record) = stray_part(stray, &now) {
                self.unreadable += 1;
                add_to_tree(&mut self.builder, &record);
            }
        }
        Ok(())
    }

    fn place(&mut self, record: &ParsedRecord) {
        if !record.links.is_empty() {
            add_to_tree(&mut self.builder, record);
            return;
        }
        if !is_reserved_and_empty(record) {
            self.place_apart(record.clone());
        }
    }

    /// Keeps the space of a record that belongs to no known name: with a made-up one, among the
    /// orphans of the tree. It is there as it names itself as its parent, and never a real
    /// folder, where it would look like something that can be opened.
    fn place_apart(&mut self, record: ParsedRecord) {
        self.unreadable += 1;
        add_to_tree(&mut self.builder, &apart(record));
    }
}

/// The records NTFS reserves for later are in use, without a name or content.
fn is_reserved_and_empty(record: &ParsedRecord) -> bool {
    record.file_id & RECORD_NUMBER_MASK < FIRST_USER_RECORD && record.allocated == 0
}

/// What a tree is given for the record of a whole file, if anything.
pub(super) fn entry(record: ParsedRecord) -> Option<ParsedRecord> {
    if !record.links.is_empty() {
        Some(record)
    } else {
        (!is_reserved_and_empty(&record)).then(|| apart(record))
    }
}

fn apart(mut record: ParsedRecord) -> ParsedRecord {
    let name = format!("<record {}>", record.file_id & RECORD_NUMBER_MASK);
    record.links = vec![OwnedLink {
        parent_id: record.file_id,
        name: name.into_bytes(),
    }];
    record
}

/// What a tree is given for an extension whose file is `now`: nothing if the file names it.
pub(super) fn stray_part(mut stray: Piece, now: &Now) -> Option<ParsedRecord> {
    let id = stray.record.file_id;
    let streams = match now {
        // The file has grown since it was read. What it was then is in the tree.
        Now::Whole { listed, .. } if listed.binary_search(&id).is_ok() => return None,
        Now::Whole { streams, .. } | Now::Broken { streams } => &streams[..],
        Now::Gone => &[],
    };
    // What the file has itself is counted there, whatever this record says.
    let starts = |part: &StreamPart| part.start == 0 && streams.contains(&part.stream);
    if stray.parts.iter().any(starts) {
        stray.record.allocated = 0;
        stray.record.logical = 0;
    }
    stray.record.flags = Flags(stray.record.flags.0 & !Flags::DIRECTORY.0);
    Some(apart(stray.record))
}

/// How a file is now.
pub(super) enum Now {
    Gone,
    Whole {
        file: ParsedRecord,
        /// Its extensions, sorted.
        listed: Vec<u64>,
        /// The streams that start in its records.
        streams: Vec<u64>,
    },
    /// Some of it is damaged or does not fit the rest.
    Broken {
        streams: Vec<u64>,
    },
}

/// Where single records are read from.
pub(super) trait Reread {
    fn reread(&mut self, number: u64) -> Result<Slot, ScanError>;
}

/// The table of files, read from the disk.
struct FromTable<'a> {
    source: &'a dyn BlockSource,
    records: Records<'a>,
}

impl Reread for FromTable<'_> {
    fn reread(&mut self, number: u64) -> Result<Slot, ScanError> {
        Ok(match self.records.read(self.source, number)? {
            Some(mut bytes) => look_closely(&mut bytes, number, Piece::parse),
            None => Slot::Damaged,
        })
    }
}

/// Reads single records again, after the whole index has been read.
pub(super) struct Again<'a> {
    source: &'a dyn BlockSource,
    geometry: &'a Geometry,
    records: Box<dyn Reread + 'a>,
    failures: &'a Failures,
    progress: &'a Progress,
    left: u32,
}

impl<'a> Again<'a> {
    pub fn new(
        source: &'a dyn BlockSource,
        geometry: &'a Geometry,
        records: Box<dyn Reread + 'a>,
        failures: &'a Failures,
        progress: &'a Progress,
    ) -> Self {
        Self {
            source,
            geometry,
            records,
            failures,
            progress,
            left: MAX_RECORDS_READ_AGAIN,
        }
    }

    /// Once too many records have been read again, the others count as damaged.
    pub fn look(&mut self, number: u64) -> Result<Slot, ScanError> {
        check(self.progress)?;
        if self.left == 0 {
            return Ok(Slot::Damaged);
        }
        self.left -= 1;
        match self.records.reread(number) {
            Ok(slot) => Ok(slot),
            Err(ScanError::Io(error)) => {
                self.failures.note(error).map_err(ScanError::Io)?;
                Ok(Slot::Damaged)
            }
            Err(error) => Err(error),
        }
    }

    /// Reads a file with all the records its attribute list names.
    pub fn file(&mut self, base_id: u64) -> Result<Now, ScanError> {
        let base = match self.look(base_id & RECORD_NUMBER_MASK)? {
            Slot::Free => return Ok(Now::Gone),
            Slot::Damaged => {
                return Ok(Now::Broken {
                    streams: Vec::new(),
                });
            }
            // The place now belongs to another file, made after this scan has begun.
            Slot::Record(piece) if piece.record.file_id != base_id => return Ok(Now::Gone),
            Slot::Record(piece) if piece.record.base_id.is_some() => return Ok(Now::Gone),
            Slot::Record(piece) => piece,
        };
        let mut streams = starts(&base.parts);
        let Some(listed) = self.listed(&base)? else {
            return Ok(Now::Broken { streams });
        };
        let mut extensions = Vec::with_capacity(listed.len());
        for &id in &listed {
            match self.look(id & RECORD_NUMBER_MASK)? {
                Slot::Record(piece) => {
                    streams.extend(starts(&piece.parts));
                    extensions.push(piece);
                }
                Slot::Free | Slot::Damaged => return Ok(Now::Broken { streams }),
            }
        }
        let cluster = u64::from(self.geometry.bytes_per_cluster);
        Ok(match assemble(base, extensions, Some(&listed), cluster) {
            Some(file) => Now::Whole {
                file,
                listed,
                streams,
            },
            None => Now::Broken { streams },
        })
    }

    /// The extensions a base record has, wherever its list is stored. `None` if that cannot be
    /// told.
    fn listed(&self, base: &Piece) -> Result<Option<Vec<u64>>, ScanError> {
        let references = match &base.record.attribute_list {
            None => return Ok(Some(Vec::new())),
            Some(AttributeList::Resident(references)) => references.clone(),
            Some(AttributeList::NonResident { runs, len }) => {
                match read_attribute_list(self.source, self.geometry, runs.clone(), *len) {
                    Ok(list) => match list_entries(&list) {
                        Ok(entries) => entries.iter().map(|entry| entry.reference).collect(),
                        Err(_) => return Ok(None),
                    },
                    Err(ScanError::Io(error)) => {
                        self.failures.note(error).map_err(ScanError::Io)?;
                        return Ok(None);
                    }
                    Err(ScanError::Unsupported(_)) => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
        };
        Ok(listed_extensions(base.record.file_id, &references))
    }
}

fn starts(parts: &[StreamPart]) -> Vec<u64> {
    let first = parts.iter().filter(|part| part.start == 0);
    first.map(|part| part.stream).collect()
}

pub(super) fn check(progress: &Progress) -> Result<(), ScanError> {
    if progress.is_cancelled() {
        return Err(ScanError::Cancelled);
    }
    Ok(())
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
