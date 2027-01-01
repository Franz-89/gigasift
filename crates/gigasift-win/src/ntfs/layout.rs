//! Where the index of files lies on the volume, and how to read it quickly.
//!
//! The index is itself a file, `$MFT`, described by its own record 0 and, when
//! it is very fragmented, by further records inside it. Records are identified by
//! their position in that file, its stream, not by their position on the disk.
//!
//! Nothing here is guessed: runs with holes, clusters used twice or beyond the
//! volume refuse the whole index with [`ScanError::Unsupported`].

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Range;

use gigasift_core::scan::{Progress, ScanError};

use super::record::{
    AttributeExtent, AttributeList, ListEntry, RecordError, Run, attribute_runs, list_entries,
    parse_record, resident_attribute_list,
};

const DATA: u32 = 0x80;
const BITMAP: u32 = 0xB0;

/// NTFS does not let an attribute list grow beyond this.
pub(super) const MAX_LIST_LEN: u64 = 256 * 1024;
const MAX_CHUNK_LEN: u64 = 4 * 1024 * 1024;
/// Reading through a free stretch up to this long is quicker than seeking over it.
pub const MAX_GAP_LEN: u64 = 256 * 1024;

/// A plan with more chunks than this, 24 MiB of them, is made again with fewer. A disk with ten
/// million files needs some hundred thousand.
const MANY_CHUNKS: usize = 1 << 20;
/// Records in several pieces have to be read one by one. Only a table in this many fragments has
/// so many, and reading the folders is quicker then.
const MAX_SPLIT_RECORDS: usize = 1 << 18;

const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// A volume opened for reading. Every offset and length asked for here is a
/// multiple of the logical sector size, but the memory of `buf` is not aligned:
/// an implementation that reads unbuffered must read into an aligned buffer of
/// its own and copy from there.
pub trait BlockSource: Sync {
    /// Fills the whole of `buf`.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Geometry {
    pub bytes_per_cluster: u32,
    pub bytes_per_record: u32,
    /// The logical sector: what Windows requires unbuffered reads to be aligned
    /// to, whatever the physical sector of the disk is.
    pub bytes_per_sector: u32,
    pub mft_start_lcn: u64,
    /// Bytes of `$MFT` that hold records.
    pub mft_valid_len: u64,
    /// Clusters of the volume; no run may reach beyond them.
    pub total_clusters: u64,
}

/// The clusters of a volume, to tell whether the sizes of files can be true.
#[derive(Clone, Copy)]
pub(super) struct Space {
    pub bytes_per_cluster: u64,
    pub clusters: u64,
}

impl Space {
    pub fn of(geometry: &Geometry) -> Self {
        Self {
            bytes_per_cluster: u64::from(geometry.bytes_per_cluster),
            clusters: geometry.total_clusters,
        }
    }

    /// The most that files with so many clusters can take.
    pub fn bytes(&self, mapped: u64) -> u64 {
        let clusters = mapped.min(self.clusters);
        clusters.saturating_mul(self.bytes_per_cluster)
    }

    pub fn fits(&self, mapped: u64, allocated: u64) -> bool {
        mapped <= self.clusters && allocated <= self.bytes(mapped)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MftLayout {
    /// The stream of `$MFT`, in its own order.
    pub runs: Vec<Run>,
    /// `$MFT:$BITMAP`: bit `n % 8` of byte `n / 8` is set if record `n` is in use.
    pub in_use: Vec<u8>,
}

impl MftLayout {
    /// The bytes of one record as they are on the disk, whether it is in use or not.
    pub fn read_record(
        &self,
        source: &dyn BlockSource,
        geometry: &Geometry,
        number: u64,
    ) -> Result<Vec<u8>, ScanError> {
        self.records(geometry)?
            .read(source, number)?
            .ok_or_else(|| refused(format!("the file table has no record {number}")))
    }

    /// To read many records one by one.
    pub(super) fn records<'a>(&self, geometry: &'a Geometry) -> Result<Records<'a>, ScanError> {
        geometry.check_sizes()?;
        let mut stream = Stream::new(u64::from(geometry.bytes_per_cluster));
        for &run in &self.runs {
            stream
                .push(run)
                .ok_or_else(|| refused("the file table has an invalid run"))?;
        }
        Ok(Records { stream, geometry })
    }
}

/// The records of the index, each to be found by its number.
pub(super) struct Records<'a> {
    stream: Stream,
    geometry: &'a Geometry,
}

impl Records<'_> {
    /// `None` if the index has no such record.
    pub fn read(
        &self,
        source: &dyn BlockSource,
        number: u64,
    ) -> Result<Option<Vec<u8>>, ScanError> {
        let record_len = u64::from(self.geometry.bytes_per_record);
        let end = self.geometry.mft_valid_len.min(self.stream.len());
        if number >= end / record_len {
            return Ok(None);
        }
        let range = number * record_len..(number + 1) * record_len;
        let mut bytes = self.stream.read(source, self.geometry, range)?;
        bytes.truncate(record_len as usize);
        Ok(Some(bytes))
    }
}

/// A stretch of the volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Extent {
    pub disk_offset: u64,
    pub len: u64,
}

/// Records that follow one another both in the stream and on the volume, to be
/// read in one go: record `first_record + i` starts at byte
/// `i * bytes_per_record` of what is read at `disk_offset`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReadChunk {
    pub disk_offset: u64,
    pub first_record: u64,
    pub records: u32,
}

impl ReadChunk {
    /// How much to read: the records, and whatever it takes to end on a sector.
    pub fn byte_len(&self, geometry: &Geometry) -> u64 {
        (u64::from(self.records) * u64::from(geometry.bytes_per_record))
            .next_multiple_of(u64::from(geometry.bytes_per_sector))
    }
}

/// A record larger than a cluster whose clusters are not contiguous. Reading the
/// `parts` in order, one after the other into the same buffer, gives the record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SplitRecord {
    pub record: u64,
    pub parts: Vec<Extent>,
}

/// The reads that cover every record in use, each exactly once.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct ReadPlan {
    /// In disk order.
    pub chunks: Vec<ReadChunk>,
    /// Few, and in no particular disk order: to be read one by one after the
    /// chunks.
    pub split: Vec<SplitRecord>,
}

/// Reads record 0 and whatever it points to.
///
/// A file made after the bitmap has been read may be missing from the scan, as there is always
/// such a moment on a disk in use. A refresh brings it in: the position in the change journal is
/// taken before. A file that only grows meanwhile is whole, as its list leads to what is new.
pub fn load_layout(source: &dyn BlockSource, geometry: &Geometry) -> Result<MftLayout, ScanError> {
    geometry.check()?;
    let cluster = u64::from(geometry.bytes_per_cluster);
    let record_len = u64::from(geometry.bytes_per_record);

    // Record 0 is found without knowing the runs: it starts the first of them.
    // Both products fit: the geometry has been checked.
    let start = geometry.mft_start_lcn * cluster;
    let len = record_len.next_multiple_of(u64::from(geometry.bytes_per_sector));
    if len > geometry.total_clusters * cluster - start {
        return Err(refused(
            "record 0 of the file table would end past the volume",
        ));
    }
    let mut buf = vec![0; len as usize];
    // Not converted by kind: here a lack of rights is an error like any other.
    source.read_at(start, &mut buf).map_err(ScanError::Io)?;
    buf.truncate(record_len as usize);
    let base = parse_record(&mut buf, 0)
        .map_err(|error| invalid(0, error))?
        .ok_or_else(|| refused("record 0 of the file table is not in use"))?;

    let mut data = Chain::new(geometry);
    let mut bitmap = Chain::new(geometry);
    let base_data = runs_of(&buf, DATA, 0)?;
    let base_bitmap = runs_of(&buf, BITMAP, 0)?;
    data.add_all(base_data.clone())?;
    bitmap.add_all(base_bitmap.clone())?;
    let Some(&first) = data.stream.runs.first() else {
        return Err(refused("record 0 of the file table describes no runs"));
    };
    if first.lcn != Some(geometry.mft_start_lcn) {
        return Err(refused("the file table starts away from where it should"));
    }
    if data.stream.ends[0] < record_len {
        return Err(refused("the first run does not hold the whole of record 0"));
    }

    let list = match base.attribute_list {
        None => Vec::new(),
        Some(AttributeList::Resident(_)) => resident_attribute_list(&buf)
            .map_err(|error| invalid(0, error))?
            .unwrap_or_default()
            .to_vec(),
        Some(AttributeList::NonResident { runs, len }) => {
            read_attribute_list(source, geometry, &runs, len)?
        }
    };
    let sequence = base.file_id >> 48;
    // The runs known so far cover a prefix of the stream, which each record read
    // can only extend: in ascending order, a record out of reach stays so.
    for (number, listed) in listed_records(&list)? {
        if number == 0 {
            if !refers_to(listed.sequence, sequence) {
                return Err(refused("record 0 is listed with another sequence number"));
            }
            for (kind, start_vcn) in listed.parts {
                let held = if kind == DATA {
                    &base_data
                } else {
                    &base_bitmap
                };
                listed_part(held, start_vcn, 0)?;
            }
            continue;
        }
        if listed.parts.is_empty() {
            continue;
        }
        let known = data.stream.len().min(geometry.mft_valid_len);
        let range = number
            .checked_mul(record_len)
            .and_then(|at| Some(at..at.checked_add(record_len)?))
            .filter(|range| range.end <= known)
            .ok_or_else(|| {
                refused(format!(
                    "record {number} of the file table lies beyond the runs that are known"
                ))
            })?;
        let mut buf = data.stream.read(source, geometry, range)?;
        buf.truncate(record_len as usize);
        let extends = parse_record(&mut buf, number)
            .map_err(|error| invalid(number, error))?
            .is_some_and(|record| {
                record.base_id.is_some_and(|base| {
                    base & RECORD_NUMBER_MASK == 0 && refers_to(base >> 48, sequence)
                }) && refers_to(listed.sequence, record.file_id >> 48)
            });
        if !extends {
            return Err(refused(format!(
                "record {number} does not extend the file table"
            )));
        }

        // Only the parts the list names are taken.
        let data_parts = runs_of(&buf, DATA, number)?;
        let bitmap_parts = runs_of(&buf, BITMAP, number)?;
        for (kind, start_vcn) in listed.parts {
            let (held, chain) = if kind == DATA {
                (&data_parts, &mut data)
            } else {
                (&bitmap_parts, &mut bitmap)
            };
            chain.add(listed_part(held, start_vcn, number)?.clone())?;
        }
    }

    data.finish()?;
    bitmap.finish()?;
    if data.stream.len() < geometry.mft_valid_len {
        return Err(refused("the file table is shorter than its records"));
    }
    let Some((real, initialized)) = bitmap.sizes else {
        return Err(refused("the file table has no bitmap"));
    };
    check_overlaps(data.stream.runs.iter().chain(&bitmap.stream.runs))?;

    // What lies beyond the written part is not bits: those records count as in use.
    let records = geometry.mft_valid_len / record_len;
    let len = real.min(initialized).min(records.div_ceil(8));
    if len > bitmap.stream.len() {
        return Err(refused(
            "the bitmap of the file table is shorter than it says",
        ));
    }
    let mut in_use = bitmap.stream.read(source, geometry, 0..len)?;
    in_use.truncate(len as usize);

    Ok(MftLayout {
        runs: data.stream.runs,
        in_use,
    })
}

/// Plans the reads of every record in use. Expects a layout and a geometry that
/// [`load_layout`] accepts. The work grows with the size of the bitmap and the
/// number of runs, not with their product.
pub fn plan_reads(layout: &MftLayout, geometry: &Geometry) -> Result<ReadPlan, ScanError> {
    plan_reads_with_gap(layout, geometry, MAX_GAP_LEN, &Progress::default())
}

/// [`plan_reads`] for a disk that does better with another limit: free stretches of up to
/// `max_gap_len` bytes are read through. Longer ones are too where the plan would take too much
/// memory otherwise.
pub fn plan_reads_with_gap(
    layout: &MftLayout,
    geometry: &Geometry,
    max_gap_len: u64,
    progress: &Progress,
) -> Result<ReadPlan, ScanError> {
    geometry.check_sizes()?;
    let cluster = u64::from(geometry.bytes_per_cluster);
    // Runs that touch on the disk too are read as one.
    let mut stream = Stream::new(cluster);
    stream.reserve(layout.runs.len())?;
    for &run in &layout.runs {
        stream
            .push(run)
            .ok_or_else(|| refused("the file table has an invalid run"))?;
    }
    let mut max_gap_len = max_gap_len;
    // With no gap left to skip there is one chunk for each run and each 4 MiB at most.
    while max_gap_len < geometry.mft_valid_len {
        let plan = plan_within(
            layout,
            geometry,
            &stream,
            max_gap_len,
            MANY_CHUNKS,
            progress,
        )?;
        if let Some(plan) = plan {
            return Ok(plan);
        }
        max_gap_len = max_gap_len.max(1024).saturating_mul(4);
    }
    let plan = plan_within(layout, geometry, &stream, max_gap_len, usize::MAX, progress)?;
    plan.ok_or_else(|| refused("the file table needs too many reads"))
}

/// `None` if it takes more than `max_chunks`.
fn plan_within(
    layout: &MftLayout,
    geometry: &Geometry,
    stream: &Stream,
    max_gap_len: u64,
    max_chunks: usize,
    progress: &Progress,
) -> Result<Option<ReadPlan>, ScanError> {
    let cluster = u64::from(geometry.bytes_per_cluster);
    let record_len = u64::from(geometry.bytes_per_record);
    // The smallest piece that can be read: a record, or the sector around it.
    let unit = record_len.max(u64::from(geometry.bytes_per_sector));
    let per_unit = unit / record_len;
    let records = geometry.mft_valid_len / record_len;
    let units = records.div_ceil(per_unit);
    let max_units = MAX_CHUNK_LEN / unit;
    let max_gap = max_gap_len / unit;

    let mut chunks = Vec::new();
    let mut split_records = Vec::new();
    let mut last_split = None;
    let mut start = 0;
    for (run, &end) in stream.runs.iter().zip(&stream.ends) {
        check(progress)?;
        let Some(lcn) = run.lcn else { break };
        let chunk = |(from, to): (u64, u64)| ReadChunk {
            disk_offset: lcn * cluster + (from * unit - start),
            first_record: from * per_unit,
            // At most 4 MiB of records.
            records: (records.min(to * per_unit) - from * per_unit) as u32,
        };
        // The units that lie entirely in this run.
        let last = units.min(end / unit);
        let limit = records.min(last * per_unit);
        let mut position = start.div_ceil(unit);
        while position < last {
            let used = next_in_use(&layout.in_use, position * per_unit, limit);
            if used >= limit {
                break;
            }
            // Which gaps to read through is settled first, and only then the
            // stretch is cut to size.
            let to = stretch_end(&layout.in_use, used, limit, per_unit, max_gap, progress)?;
            let to = to.div_ceil(per_unit);
            for from in (used / per_unit..to).step_by(max_units as usize) {
                let chunk = chunk((from, to.min(from + max_units)));
                let end = chunk.first_record + u64::from(chunk.records);
                // A gap can be longer than a chunk.
                if next_in_use(&layout.in_use, chunk.first_record, end) == end {
                    continue;
                }
                if chunks.len() == max_chunks {
                    return Ok(None);
                }
                push(&mut chunks, chunk)?;
            }
            position = to;
        }

        // A record larger than a cluster can go on in another run. Each is
        // looked at once, however many runs it spans.
        let split = end / unit;
        if end % unit != 0
            && split < units
            && last_split != Some(split)
            && (split + 1) * unit <= stream.len()
        {
            last_split = Some(split);
            let first = split * per_unit;
            let limit = records.min(first + per_unit);
            if next_in_use(&layout.in_use, first, limit) < limit {
                if split_records.len() == MAX_SPLIT_RECORDS {
                    return Err(refused("the file table is in too many pieces"));
                }
                let split = SplitRecord {
                    record: first,
                    parts: stream.extents(split * unit..(split + 1) * unit).collect(),
                };
                push(&mut split_records, split)?;
            }
        }
        start = end;
    }
    chunks.sort_unstable_by_key(|chunk| chunk.disk_offset);
    Ok(Some(ReadPlan {
        chunks,
        split: split_records,
    }))
}

fn push<T>(items: &mut Vec<T>, item: T) -> Result<(), ScanError> {
    items.try_reserve(1).map_err(|_| no_memory())?;
    items.push(item);
    Ok(())
}

/// Whether the bitmap has a record as in use. One beyond it counts as such.
pub(super) fn is_in_use(bitmap: &[u8], number: u64) -> bool {
    bitmap
        .get((number / 8) as usize)
        .is_none_or(|bits| bits >> (number % 8) & 1 != 0)
}

/// The bits of the 64 records around `record` that are in `record..limit`. A
/// record beyond the bitmap counts as in use.
fn in_use_word(bitmap: &[u8], record: u64, limit: u64) -> u64 {
    let base = record / 64 * 64;
    let mut bytes = [0xFF; 8];
    let rest = bitmap.get((base / 8) as usize..).unwrap_or_default();
    let have = rest.len().min(8);
    bytes[..have].copy_from_slice(&rest[..have]);
    let below_limit = u64::MAX >> (64 - (limit - base).min(64));
    u64::from_le_bytes(bytes) & (u64::MAX << (record - base)) & below_limit
}

/// The first record in use in `from..limit`, or `limit`.
fn next_in_use(bitmap: &[u8], from: u64, limit: u64) -> u64 {
    let mut at = from;
    while at < limit {
        let word = in_use_word(bitmap, at, limit);
        if word != 0 {
            return at / 64 * 64 + u64::from(word.trailing_zeros());
        }
        at = (at / 64 + 1) * 64;
    }
    limit
}

/// Where the stretch worth reading in one go from the record in use `start` ends:
/// after the last record in use, before `limit`, that no run of more than
/// `max_gap` free units separates from `start`.
fn stretch_end(
    bitmap: &[u8],
    start: u64,
    limit: u64,
    per_unit: u64,
    max_gap: u64,
    progress: &Progress,
) -> Result<u64, ScanError> {
    let mut end = start + 1;
    let mut at = start;
    while at < limit {
        check(progress)?;
        let mut word = in_use_word(bitmap, at, limit);
        let base = at / 64 * 64;
        // One turn for each group of neighbours in use.
        while word != 0 {
            let first = word.trailing_zeros();
            if (base + u64::from(first)) / per_unit > end.div_ceil(per_unit) + max_gap {
                return Ok(end);
            }
            let past = first + (word >> first).trailing_ones();
            end = base + u64::from(past);
            word &= u64::MAX.checked_shl(past).unwrap_or(0);
        }
        at = base + 64;
    }
    Ok(end)
}

/// The bytes that a list of runs holds, one run after the other.
struct Stream {
    cluster: u64,
    /// Adjacent runs are merged.
    runs: Vec<Run>,
    /// Where each run ends in the stream.
    ends: Vec<u64>,
}

impl Stream {
    fn new(cluster: u64) -> Self {
        Self {
            cluster,
            runs: Vec::new(),
            ends: Vec::new(),
        }
    }

    fn reserve(&mut self, runs: usize) -> Result<(), ScanError> {
        let reserved = self.runs.try_reserve_exact(runs);
        let reserved = reserved.and_then(|()| self.ends.try_reserve_exact(runs));
        reserved.map_err(|_| no_memory())
    }

    fn len(&self) -> u64 {
        self.ends.last().copied().unwrap_or(0)
    }

    /// `None` if the run is sparse or too large to be on any volume.
    fn push(&mut self, run: Run) -> Option<()> {
        let lcn = run.lcn?;
        lcn.checked_add(run.clusters)?.checked_mul(self.cluster)?;
        let end = self
            .len()
            .checked_add(run.clusters.checked_mul(self.cluster)?)?;
        match (self.runs.last_mut(), self.ends.last_mut()) {
            (Some(last), Some(last_end))
                if last.lcn.map(|lcn| lcn + last.clusters) == Some(lcn) =>
            {
                last.clusters += run.clusters;
                *last_end = end;
            }
            _ => {
                self.runs.push(run);
                self.ends.push(end);
            }
        }
        Some(())
    }

    /// Where a range of the stream lies on the volume.
    fn extents(&self, range: Range<u64>) -> impl Iterator<Item = Extent> {
        let first = self.ends.partition_point(|&end| end <= range.start);
        let mut at = range.start;
        self.runs[first..]
            .iter()
            .zip(&self.ends[first..])
            .map_while(move |(run, &end)| {
                if at >= range.end {
                    return None;
                }
                let start = end - run.clusters * self.cluster;
                let extent = Extent {
                    disk_offset: run.lcn? * self.cluster + (at - start),
                    len: end.min(range.end) - at,
                };
                at += extent.len;
                Some(extent)
            })
    }

    /// The bytes of `range`, which must lie within the stream, followed by the
    /// rest of its last sector.
    fn read(
        &self,
        source: &dyn BlockSource,
        geometry: &Geometry,
        range: Range<u64>,
    ) -> Result<Vec<u8>, ScanError> {
        let sector = u64::from(geometry.bytes_per_sector);
        // Runs are whole clusters, so whole sectors: rounding stays inside them.
        let from = range.start - range.start % sector;
        let to = range.end.next_multiple_of(sector);
        let size = (to - from) as usize;
        let mut buf = Vec::new();
        buf.try_reserve_exact(size).map_err(|_| no_memory())?;
        buf.resize(size, 0);
        let mut filled = 0;
        for extent in self.extents(from..to) {
            let end = filled + extent.len as usize;
            let pieces = buf[filled..end].chunks_mut(MAX_CHUNK_LEN as usize);
            for (piece, at) in pieces.zip((extent.disk_offset..).step_by(MAX_CHUNK_LEN as usize)) {
                source.read_at(at, piece).map_err(ScanError::Io)?;
            }
            filled = end;
        }
        buf.drain(..(range.start - from) as usize);
        Ok(buf)
    }
}

/// An attribute put together from the extents found in several records.
struct Chain {
    total_clusters: u64,
    stream: Stream,
    /// Clusters of the attribute placed in the stream so far.
    clusters: u64,
    /// Extents that do not follow on yet, by their first cluster.
    waiting: BTreeMap<u64, Vec<Run>>,
    /// Real and initialized length, from the extent that starts the attribute.
    sizes: Option<(u64, u64)>,
}

impl Chain {
    fn new(geometry: &Geometry) -> Self {
        Self {
            total_clusters: geometry.total_clusters,
            stream: Stream::new(u64::from(geometry.bytes_per_cluster)),
            clusters: 0,
            waiting: BTreeMap::new(),
            sizes: None,
        }
    }

    fn add_all(&mut self, extents: Vec<AttributeExtent>) -> Result<(), ScanError> {
        extents.into_iter().try_for_each(|extent| self.add(extent))
    }

    fn add(&mut self, extent: AttributeExtent) -> Result<(), ScanError> {
        let twice = || refused("a part of the file table is described twice");
        if extent.start_vcn == 0 {
            self.sizes = Some((extent.real, extent.initialized));
        }
        if self.waiting.insert(extent.start_vcn, extent.runs).is_some() {
            return Err(twice());
        }
        while let Some(next) = self.waiting.first_entry() {
            if *next.key() > self.clusters {
                break;
            }
            if *next.key() < self.clusters {
                return Err(twice());
            }
            for run in next.remove() {
                self.push(run)?;
            }
        }
        Ok(())
    }

    fn push(&mut self, run: Run) -> Result<(), ScanError> {
        let lcn = run
            .lcn
            .ok_or_else(|| refused("the file table has a sparse run"))?;
        let end = lcn.checked_add(run.clusters);
        if end.is_none_or(|end| end > self.total_clusters) {
            return Err(refused("the file table has a run beyond the volume"));
        }
        // More clusters than the volume has: some are used twice. Stopping here
        // also bounds the sums.
        self.clusters = self.clusters.saturating_add(run.clusters);
        if self.clusters > self.total_clusters || self.stream.push(run).is_none() {
            return Err(refused("the file table uses clusters twice"));
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), ScanError> {
        if self.waiting.is_empty() {
            Ok(())
        } else {
            Err(refused("a part of the file table is not described"))
        }
    }
}

fn check_overlaps<'a>(runs: impl Iterator<Item = &'a Run>) -> Result<(), ScanError> {
    let mut spans: Vec<(u64, u64)> = runs
        .filter_map(|run| Some((run.lcn?, run.clusters)))
        .collect();
    spans.sort_unstable();
    if spans
        .windows(2)
        .any(|pair| pair[0].0 + pair[0].1 > pair[1].0)
    {
        return Err(refused("the file table uses clusters twice"));
    }
    Ok(())
}

fn read_attribute_list(
    source: &dyn BlockSource,
    geometry: &Geometry,
    runs: &[Run],
    len: u64,
) -> Result<Vec<u8>, ScanError> {
    OutsideList::new(geometry, runs, len)?.read(source, geometry)
}

/// An attribute list outside of its record that can be read.
pub(super) struct OutsideList {
    stream: Stream,
    len: u64,
}

impl OutsideList {
    /// Of `len` bytes in these clusters.
    pub fn new(geometry: &Geometry, runs: &[Run], len: u64) -> Result<Self, ScanError> {
        if len > MAX_LIST_LEN {
            return Err(refused("the attribute list of the file table is too long"));
        }
        let mut list = Chain::new(geometry);
        runs.iter().try_for_each(|&run| list.push(run))?;
        if len > list.stream.len() {
            return Err(refused(
                "the attribute list of the file table is shorter than it says",
            ));
        }
        let stream = list.stream;
        Ok(Self { stream, len })
    }

    /// How many bytes reading it takes from the disk, and in how many reads.
    pub fn cost(&self, geometry: &Geometry) -> (u64, u64) {
        let sector = u64::from(geometry.bytes_per_sector);
        let bytes = self.len.next_multiple_of(sector);
        (bytes, self.stream.extents(0..bytes).count() as u64)
    }

    pub fn read(
        &self,
        source: &dyn BlockSource,
        geometry: &Geometry,
    ) -> Result<Vec<u8>, ScanError> {
        let mut bytes = self.stream.read(source, geometry, 0..self.len)?;
        bytes.truncate(self.len as usize);
        Ok(bytes)
    }
}

/// What the attribute list says about one record.
struct Listed {
    /// 0 stands for any.
    sequence: u64,
    /// Attribute type and first cluster of each part of `$MFT` the record holds.
    parts: Vec<(u32, u64)>,
}

/// The one extent in record `number` that a list entry can mean.
fn listed_part(
    held: &[AttributeExtent],
    start_vcn: u64,
    number: u64,
) -> Result<&AttributeExtent, ScanError> {
    let mut found = held.iter().filter(|extent| extent.start_vcn == start_vcn);
    match (found.next(), found.next()) {
        (Some(extent), None) => Ok(extent),
        _ => Err(refused(format!(
            "record {number} does not hold what the attribute list says"
        ))),
    }
}

/// The records of an attribute list by their number, each once however often and
/// however it is referred to.
fn listed_records(list: &[u8]) -> Result<BTreeMap<u64, Listed>, ScanError> {
    let entries = list_entries(list).map_err(|error| {
        refused(format!(
            "invalid attribute list in the file table: {error:?}"
        ))
    })?;
    let mut records = BTreeMap::new();
    let mut parts = BTreeSet::new();
    for ListEntry {
        kind,
        name,
        start_vcn,
        reference,
    } in entries
    {
        let number = reference & RECORD_NUMBER_MASK;
        let sequence = reference >> 48;
        let listed = records.entry(number).or_insert(Listed {
            sequence,
            parts: Vec::new(),
        });
        if listed.sequence != 0 && !(sequence == 0 || sequence == listed.sequence) {
            return Err(refused(format!(
                "record {number} is listed with two sequence numbers"
            )));
        }
        listed.sequence = listed.sequence.max(sequence);
        if name.is_empty() && (kind == DATA || kind == BITMAP) {
            if !parts.insert((kind, start_vcn)) {
                return Err(refused("a part of the file table is listed twice"));
            }
            listed.parts.push((kind, start_vcn));
        }
    }
    Ok(records)
}

/// Whether a reference with sequence number `reference` points to a record that
/// has `record`: only 0 in the reference stands for any.
fn refers_to(reference: u64, record: u64) -> bool {
    reference == 0 || reference == record
}

fn runs_of(buf: &[u8], kind: u32, number: u64) -> Result<Vec<AttributeExtent>, ScanError> {
    attribute_runs(buf, number, kind, "").map_err(|error| invalid(number, error))
}

fn invalid(number: u64, error: RecordError) -> ScanError {
    refused(format!(
        "record {number} of the file table is invalid: {error:?}"
    ))
}

fn no_memory() -> ScanError {
    refused("not enough memory to read the file table")
}

/// Fails once the scan is cancelled.
pub(crate) fn check(progress: &Progress) -> Result<(), ScanError> {
    if progress.is_cancelled() {
        return Err(ScanError::Cancelled);
    }
    Ok(())
}

fn refused(what: impl Into<String>) -> ScanError {
    ScanError::Unsupported(what.into())
}

impl Geometry {
    /// The sizes that everything else divides and multiplies by.
    fn check_sizes(&self) -> Result<(), ScanError> {
        let sector = self.bytes_per_sector;
        let cluster = self.bytes_per_cluster;
        let record = self.bytes_per_record;
        let valid = sector.is_power_of_two()
            && (512..=64 * 1024).contains(&sector)
            && cluster.is_power_of_two()
            && (sector..=2 * 1024 * 1024).contains(&cluster)
            && record.is_power_of_two()
            // The most this program reads: the planning relies on the bound.
            && (512..=4096).contains(&record);
        if !valid {
            return Err(refused("unsupported sector, cluster or record size"));
        }
        // The tree numbers its entries with 32 bits.
        if self.mft_valid_len / u64::from(record) > u64::from(u32::MAX) {
            return Err(refused("the file table has too many records"));
        }
        Ok(())
    }

    pub(crate) fn check(&self) -> Result<(), ScanError> {
        self.check_sizes()?;
        let volume = self
            .total_clusters
            .checked_mul(u64::from(self.bytes_per_cluster));
        match volume {
            Some(volume)
                if self.mft_start_lcn < self.total_clusters
                    && self.mft_valid_len <= volume
                    && self.mft_valid_len >= u64::from(self.bytes_per_record) =>
            {
                Ok(())
            }
            _ => Err(refused("the file table does not fit the volume")),
        }
    }
}
