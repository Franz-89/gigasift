//! Where the index of files lies on the volume, and how to read it quickly.
//!
//! The index is itself a file, `$MFT`, described by its own record 0 and, when
//! it is very fragmented, by further records inside it. Records are identified by
//! their position in that file, its stream, not by their position on the disk.
//!
//! Nothing here is guessed: runs with holes, clusters used twice or beyond the
//! volume refuse the whole index with [`ScanError::Unsupported`].

use std::collections::BTreeMap;
use std::io;
use std::ops::Range;

use unhoard_core::scan::ScanError;

use super::record::{
    AttributeExtent, AttributeList, RecordError, Run, attribute_runs, list_references, parse_record,
};

const DATA: u32 = 0x80;
const BITMAP: u32 = 0xB0;

/// NTFS does not let an attribute list grow beyond this.
const MAX_LIST_LEN: u64 = 256 * 1024;
const MAX_CHUNK_LEN: u64 = 4 * 1024 * 1024;
/// Reading through a free stretch up to this long is quicker than seeking over it.
const MAX_GAP_LEN: u64 = 256 * 1024;

const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// A volume opened for reading. Every offset and length asked for here is a
/// multiple of the sector size; the memory of `buf` has no particular alignment.
pub trait BlockSource: Sync {
    /// Fills the whole of `buf`.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Geometry {
    pub bytes_per_cluster: u32,
    pub bytes_per_record: u32,
    /// The physical sector, to which reads are aligned.
    pub bytes_per_sector: u32,
    pub mft_start_lcn: u64,
    /// Bytes of `$MFT` that hold records.
    pub mft_valid_len: u64,
    /// Clusters of the volume; no run may reach beyond them.
    pub total_clusters: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MftLayout {
    /// The stream of `$MFT`, in its own order.
    pub runs: Vec<Run>,
    /// `$MFT:$BITMAP`: bit `n % 8` of byte `n / 8` is set if record `n` is in use.
    pub in_use: Vec<u8>,
}

/// A stretch of the volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Extent {
    pub disk_offset: u64,
    pub len: u64,
}

/// Records that follow one another in the stream, to be read into one buffer.
///
/// Read the stretches that [`ReadChunk::extents`] gives, one after the other,
/// into the same buffer: record `first_record + i` then starts at byte
/// `i * bytes_per_record`. Bytes after the last record are there only to end on a
/// sector.
///
/// There is one stretch, starting at `disk_offset`, unless the chunk is a single
/// record larger than a cluster whose clusters are not contiguous: `tail` then
/// holds the stretches after the first one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ReadChunk {
    pub disk_offset: u64,
    pub first_record: u64,
    pub records: u32,
    pub tail: Vec<Extent>,
}

impl ReadChunk {
    pub fn extents(&self, geometry: &Geometry) -> impl Iterator<Item = Extent> {
        let len = (u64::from(self.records) * u64::from(geometry.bytes_per_record))
            .next_multiple_of(u64::from(geometry.bytes_per_sector));
        let tail: u64 = self.tail.iter().map(|extent| extent.len).sum();
        let first = Extent {
            disk_offset: self.disk_offset,
            len: len - tail,
        };
        std::iter::once(first).chain(self.tail.iter().copied())
    }
}

/// Reads record 0 and whatever it points to.
pub fn load_layout(source: &dyn BlockSource, geometry: &Geometry) -> Result<MftLayout, ScanError> {
    geometry.check()?;
    let cluster = u64::from(geometry.bytes_per_cluster);
    let record_len = u64::from(geometry.bytes_per_record);

    // Record 0 is found without knowing the runs: it starts the first of them.
    let len = record_len.next_multiple_of(u64::from(geometry.bytes_per_sector));
    let mut buf = vec![0; len as usize];
    source.read_at(geometry.mft_start_lcn * cluster, &mut buf)?;
    buf.truncate(record_len as usize);
    let base = parse_record(&mut buf, 0)
        .map_err(|error| refused(format!("record 0 of the file table is invalid: {error:?}")))?
        .ok_or_else(|| refused("record 0 of the file table is not in use"))?;

    let mut data = Chain::new(geometry);
    let mut bitmap = Chain::new(geometry);
    data.add_all(runs_of(&buf, DATA, 0)?)?;
    bitmap.add_all(runs_of(&buf, BITMAP, 0)?)?;
    let first = data.stream.runs.first().and_then(|run| run.lcn);
    if first != Some(geometry.mft_start_lcn) {
        return Err(refused("the file table starts away from where it should"));
    }

    let mut references = match base.attribute_list {
        None => Vec::new(),
        Some(AttributeList::Resident(references)) => references,
        Some(AttributeList::NonResident { runs, len }) => {
            read_attribute_list(source, geometry, runs, len)?
        }
    };
    references.retain(|reference| reference & RECORD_NUMBER_MASK != 0);
    // The runs known so far cover a prefix of the stream, which each record read
    // can only extend: in ascending order, a record out of reach stays so.
    references.sort_unstable_by_key(|reference| reference & RECORD_NUMBER_MASK);

    for reference in references {
        let number = reference & RECORD_NUMBER_MASK;
        let range = number
            .checked_mul(record_len)
            .and_then(|at| Some(at..at.checked_add(record_len)?))
            .filter(|range| range.end <= data.stream.len())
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
                record
                    .base_id
                    .is_some_and(|base| base & RECORD_NUMBER_MASK == 0)
                    // A sequence number of 0 stands for any.
                    && (reference >> 48 == 0 || record.file_id == reference)
            });
        if !extends {
            return Err(refused(format!(
                "record {number} does not extend the file table"
            )));
        }
        data.add_all(runs_of(&buf, DATA, number)?)?;
        bitmap.add_all(runs_of(&buf, BITMAP, number)?)?;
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

/// The reads that cover every record in use, in disk order. Expects a layout and
/// a geometry that [`load_layout`] accepts.
pub fn plan_reads(layout: &MftLayout, geometry: &Geometry) -> Vec<ReadChunk> {
    if geometry.check_sizes().is_err() {
        return Vec::new();
    }
    let cluster = u64::from(geometry.bytes_per_cluster);
    let record_len = u64::from(geometry.bytes_per_record);
    // The smallest piece that can be read: a record, or the sector around it.
    let unit = record_len.max(u64::from(geometry.bytes_per_sector));
    let per_unit = unit / record_len;
    let records = geometry.mft_valid_len / record_len;
    let units = records.div_ceil(per_unit);
    let max_units = MAX_CHUNK_LEN / unit;
    let max_gap = MAX_GAP_LEN / unit;

    // Runs that touch on the disk too are read as one.
    let mut stream = Stream::new(cluster);
    for &run in &layout.runs {
        if stream.push(run).is_none() {
            break;
        }
    }

    let mut plan = Vec::new();
    let mut last_split = None;
    let mut start = 0;
    for (run, &end) in stream.runs.iter().zip(&stream.ends) {
        let Some(lcn) = run.lcn else { break };
        let chunk = |(from, to): (u64, u64)| ReadChunk {
            disk_offset: lcn * cluster + (from * unit - start),
            first_record: from * per_unit,
            // At most 4 MiB of records.
            records: (records.min(to * per_unit) - from * per_unit) as u32,
            tail: Vec::new(),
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
            let from = used / per_unit;
            let cap = limit.min((from + max_units) * per_unit);
            let to = stretch_end(&layout.in_use, used, cap, per_unit, max_gap).div_ceil(per_unit);
            plan.push(chunk((from, to)));
            position = to;
        }

        // A record larger than a cluster can go on in another run.
        let split = end / unit;
        if end % unit != 0
            && split < units
            && last_split != Some(split)
            && (split + 1) * unit <= stream.len()
            && next_in_use(&layout.in_use, split * per_unit, records) < (split + 1) * per_unit
        {
            last_split = Some(split);
            let mut extents = stream.extents(split * unit..(split + 1) * unit);
            if let Some(first) = extents.next() {
                plan.push(ReadChunk {
                    disk_offset: first.disk_offset,
                    first_record: split,
                    records: 1,
                    tail: extents.collect(),
                });
            }
        }
        start = end;
    }
    plan.sort_unstable_by_key(|chunk| chunk.disk_offset);
    plan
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
///
/// Looks only at the ends of each word of the bitmap: what lies between is at
/// most 62 records, less than any gap worth skipping.
fn stretch_end(bitmap: &[u8], start: u64, limit: u64, per_unit: u64, max_gap: u64) -> u64 {
    let mut end = start + 1;
    let mut at = start;
    while at < limit {
        let word = in_use_word(bitmap, at, limit);
        let base = at / 64 * 64;
        if word != 0 {
            let first = base + u64::from(word.trailing_zeros());
            if first / per_unit > end.div_ceil(per_unit) + max_gap {
                break;
            }
            end = base + 64 - u64::from(word.leading_zeros());
        }
        at = base + 64;
    }
    end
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
        let mut buf = vec![0; (to - from) as usize];
        let mut filled = 0;
        for extent in self.extents(from..to) {
            let end = filled + extent.len as usize;
            source.read_at(extent.disk_offset, &mut buf[filled..end])?;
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
    runs: Vec<Run>,
    len: u64,
) -> Result<Vec<u64>, ScanError> {
    if len > MAX_LIST_LEN {
        return Err(refused("the attribute list of the file table is too long"));
    }
    let mut list = Chain::new(geometry);
    runs.into_iter().try_for_each(|run| list.push(run))?;
    if len > list.stream.len() {
        return Err(refused(
            "the attribute list of the file table is shorter than it says",
        ));
    }
    let mut bytes = list.stream.read(source, geometry, 0..len)?;
    bytes.truncate(len as usize);
    list_references(&bytes).map_err(|error| {
        refused(format!(
            "invalid attribute list in the file table: {error:?}"
        ))
    })
}

fn runs_of(buf: &[u8], kind: u32, number: u64) -> Result<Vec<AttributeExtent>, ScanError> {
    attribute_runs(buf, kind, "").map_err(|error| invalid(number, error))
}

fn invalid(number: u64, error: RecordError) -> ScanError {
    refused(format!(
        "record {number} of the file table is invalid: {error:?}"
    ))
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
            // NTFS records are 1 or 4 KiB; the planning relies on the upper bound.
            && (512..=4096).contains(&record);
        if valid {
            Ok(())
        } else {
            Err(refused("unexpected sector, cluster or record size"))
        }
    }

    fn check(&self) -> Result<(), ScanError> {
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
