//! Interpreting one record of the index.
//!
//! The bytes come straight from the disk: every read is bounds checked and a
//! value that cannot be right refuses the whole record. Offsets are those of the
//! on-disk structures; all numbers are little endian.

use std::hash::{DefaultHasher, Hash, Hasher};

use gigasift_core::change::OwnedLink;
use gigasift_core::record::Flags;

use crate::reparse::{is_cloud, is_link};

/// The update sequence protects the record in blocks of this size, whatever the
/// sector and record sizes are.
const BLOCK: usize = 512;
const END_OF_ATTRIBUTES: u32 = u32::MAX;
const SMALLEST_CLUSTER: u64 = 512;

const STANDARD_INFORMATION: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const REPARSE_POINT: u32 = 0xC0;

const RECORD_IN_USE: u16 = 0x0001;
const RECORD_IS_DIRECTORY: u16 = 0x0002;

/// Attribute header flags.
const COMPRESSION_MASK: u16 = 0x00FF;
const SPARSE: u16 = 0x8000;

/// File attributes, as Windows defines them.
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0002;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0004;
const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x0200;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x0800;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
/// Opening the file, or reading it, brings its content back from elsewhere.
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Program compression (CompactOS and `compact /exe`).
const TAG_WOF: u32 = 0x8000_0017;

const NAMESPACE_DOS: u8 = 2;

const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const ROOT_RECORD: u64 = 5;
const BAD_CLUSTERS_RECORD: u64 = 8;
/// Records below this number hold the metadata of the file system.
const FIRST_USER_RECORD: u64 = 16;

/// `$Bad` in UTF-16.
const BAD_CLUSTERS_STREAM: &[u8] = b"$\0B\0a\0d\0";

const FILETIME_PER_SECOND: u64 = 10_000_000;
/// From 1601-01-01 to 1970-01-01.
const FILETIME_EPOCH_SECONDS: i64 = 11_644_473_600;

/// Contiguous clusters of a non-resident attribute.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Run {
    /// First cluster on the volume; `None`: sparse.
    pub lcn: Option<u64>,
    pub clusters: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AttributeList {
    /// References of the records that hold attributes of the file, each once;
    /// the base record is among them.
    Resident(Vec<u64>),
    /// The list is stored outside the record: `len` bytes in these clusters.
    NonResident { runs: Vec<Run>, len: u64 },
}

/// What one record holds. A file with extension records is spread over several.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ParsedRecord {
    /// Record number in the low 48 bits, sequence number above them.
    pub file_id: u64,
    /// Set on extension records.
    pub base_id: Option<u64>,
    pub links: Vec<OwnedLink>,
    pub logical: u64,
    pub allocated: u64,
    /// Clusters that the runs in this record have on the volume. The attributes say themselves
    /// how much is allocated, which can be no more than this in all records of the file.
    pub mapped: u64,
    /// Unix seconds.
    pub modified: Option<i64>,
    pub flags: Flags,
    pub attribute_list: Option<AttributeList>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecordError {
    BadSignature,
    BadFixup,
    BadAttribute,
}

/// Interprets record `number`, restoring in `buf` the bytes that the update
/// sequence replaced. `None`: the record is not in use.
pub fn parse_record(buf: &mut [u8], number: u64) -> Result<Option<ParsedRecord>, RecordError> {
    parse(buf, number, true)
}

/// [`parse_record`] for a record as the file system hands it out, with those bytes already in
/// place.
pub(super) fn parse_restored_record(
    buf: &mut [u8],
    number: u64,
) -> Result<Option<ParsedRecord>, RecordError> {
    parse(buf, number, false)
}

fn parse(buf: &mut [u8], number: u64, on_disk: bool) -> Result<Option<ParsedRecord>, RecordError> {
    if !buf.starts_with(b"FILE") {
        // A slot that was never written holds nothing that could be lost.
        return if !buf.is_empty() && buf.iter().all(|&byte| byte == 0) {
            Ok(None)
        } else {
            Err(RecordError::BadSignature)
        };
    }
    if buf.len() < BLOCK || !buf.len().is_multiple_of(BLOCK) {
        return Err(RecordError::BadFixup);
    }
    // In the first block and before its protected end, so valid before the fixup.
    let record_flags = u16_at(buf, 0x16)?;
    if record_flags & RECORD_IN_USE == 0 {
        return Ok(None);
    }
    if on_disk {
        apply_fixup(buf)?;
    }

    let base = u64_at(buf, 0x20)?;
    let base_id = (base != 0).then_some(base);
    let owner = owner(number, base);

    let mut parser = Parser {
        record: ParsedRecord {
            file_id: number | u64::from(u16_at(buf, 0x10)?) << 48,
            base_id,
            links: Vec::new(),
            logical: 0,
            allocated: 0,
            mapped: 0,
            modified: None,
            flags: Flags::default(),
            attribute_list: None,
        },
        owner,
        file_attributes: 0,
        has_standard_information: false,
        has_attribute_list: false,
        resident_tag: None,
        name_tag: None,
    };

    let used = u32_at(buf, 0x18)? as usize;
    let used = buf.get(..used).ok_or(RecordError::BadAttribute)?;
    let first = usize::from(u16_at(used, 0x14)?);
    let mut at = first;
    // NTFS orders attributes by type, so a repeat is normally next to the
    // original: `group` is where the attributes of the highest type begin.
    let (mut highest, mut group) = (0, first);
    while let Some((kind, attribute)) = attribute_at(used, at)? {
        let parts = parts(attribute)?;
        // A file has one `$FILE_NAME` for each of its names.
        if kind != FILE_NAME && starts_the_stream(attribute)? {
            // Out of order, the original can be anywhere before.
            let from = match kind {
                _ if kind > highest => at,
                _ if kind == highest => group,
                _ => first,
            };
            if repeats(used, from, at, kind, parts.name)? {
                return Err(RecordError::BadAttribute);
            }
        }
        if kind > highest {
            (highest, group) = (kind, at);
        }
        parser.attribute(kind, attribute, parts)?;
        at += attribute.len();
    }

    let mut record = parser.record;
    if record_flags & RECORD_IS_DIRECTORY != 0 {
        record.flags = record.flags | Flags::DIRECTORY;
    }
    // The tag of a cloud stays on a file that has been downloaded. Whether Windows keeps the
    // attributes that ask for a recall in the index is not documented, while a file without its
    // content has holes there. What a folder lacks, and a record without the attributes of its
    // file, cannot be told.
    let partly_here = record.flags.contains(Flags::DIRECTORY)
        || !parser.has_standard_information
        || parser.file_attributes & FILE_ATTRIBUTE_SPARSE_FILE != 0;
    match parser.resident_tag.or(parser.name_tag) {
        Some(tag) if is_link(tag) => record.flags = record.flags | Flags::LINK,
        Some(TAG_WOF) => record.flags = record.flags | Flags::COMPRESSED,
        Some(tag) if is_cloud(tag) && partly_here => record.flags = record.flags | Flags::CLOUD,
        _ => {}
    }
    let away = FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_OFFLINE;
    if parser.file_attributes & away != 0 {
        record.flags = record.flags | Flags::CLOUD;
    }
    if parser.file_attributes & FILE_ATTRIBUTE_COMPRESSED != 0 {
        record.flags = record.flags | Flags::COMPRESSED;
    }
    // Windows marks the root hidden and system; for the user it is neither.
    if owner != ROOT_RECORD {
        if parser.file_attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
            record.flags = record.flags | Flags::HIDDEN;
        }
        if parser.file_attributes & FILE_ATTRIBUTE_SYSTEM != 0 || owner < FIRST_USER_RECORD {
            record.flags = record.flags | Flags::SYSTEM;
        }
    }
    Ok(Some(record))
}

/// The part of a non-resident attribute that one record holds.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AttributeExtent {
    /// First cluster of the attribute that `runs` describes.
    pub start_vcn: u64,
    pub runs: Vec<Run>,
    /// Bytes of the whole attribute, and how many of them have been written.
    /// Only the extent that starts at cluster 0 has them.
    pub real: u64,
    pub initialized: u64,
}

/// The extents of the non-resident attribute with this type and name in record
/// `number`, which [`parse_record`] has accepted. A resident one is an error.
pub fn attribute_runs(
    buf: &[u8],
    number: u64,
    type_code: u32,
    name: &str,
) -> Result<Vec<AttributeExtent>, RecordError> {
    let used = u32_at(buf, 0x18)? as usize;
    let used = buf.get(..used).ok_or(RecordError::BadAttribute)?;
    let mut at = usize::from(u16_at(used, 0x14)?);
    let owner = owner(number, u64_at(buf, 0x20)?);
    let mut extents = Vec::new();
    while let Some((kind, attribute)) = attribute_at(used, at)? {
        at += attribute.len();
        if kind != type_code {
            continue;
        }
        let parts = parts(attribute)?;
        let units = parts.name.as_chunks::<2>().0.iter();
        if !units
            .map(|&unit| u16::from_le_bytes(unit))
            .eq(name.encode_utf16())
        {
            continue;
        }
        if attribute[8] == 0 {
            return Err(RecordError::BadAttribute);
        }
        let start_vcn = u64_at(attribute, 0x10)?;
        let trusted = !is_bad_clusters(owner, kind, parts.name);
        check_runs(parts.body, attribute, trusted)?;
        let (real, initialized) = if start_vcn == 0 && trusted {
            (size_at(attribute, 0x30)?, size_at(attribute, 0x38)?)
        } else {
            (0, 0)
        };
        extents.push(AttributeExtent {
            start_vcn,
            runs: decode_runs(parts.body)?,
            real,
            initialized,
        });
    }
    Ok(extents)
}

/// The part of an attribute that one record holds, to tell whether the records of
/// a file belong together. A resident attribute is a whole one without clusters.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct StreamPart {
    /// Stands for the type and the name of the attribute.
    pub stream: u64,
    /// The clusters of the attribute, from the first to the one after the last.
    pub start: u64,
    pub end: u64,
    /// Bytes of the whole attribute with its holes, if this part starts it and
    /// they are worth believing.
    pub allocated: Option<u64>,
    /// How many of the clusters are on the volume.
    pub mapped: u64,
    /// Bytes that the whole attribute says it takes, without its holes, if this
    /// part starts it.
    pub taken: u64,
}

/// Which attributes a record holds: a sum over their types, names and first
/// clusters, so that their order does not matter. An attribute list says the same
/// of each record it refers to, itself left out.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct Held {
    pub reference: u64,
    pub attributes: u64,
}

fn stream_hash(kind: u32, name: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    (kind, name).hash(&mut hasher);
    hasher.finish()
}

fn part_hash(stream: u64, start: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    (stream, start).hash(&mut hasher);
    hasher.finish()
}

/// What an attribute list says about each of its records, by their references.
pub(super) fn listed_records(list: &[u8]) -> Result<Vec<Held>, RecordError> {
    let mut records: Vec<_> = list_entries(list)?
        .iter()
        .map(|entry| Held {
            reference: entry.reference,
            attributes: part_hash(stream_hash(entry.kind, entry.name), entry.start_vcn),
        })
        .collect();
    records.sort_unstable();
    records.dedup_by(|next, record| {
        let same = next.reference == record.reference;
        if same {
            record.attributes = record.attributes.wrapping_add(next.attributes);
        }
        same
    });
    Ok(records)
}

/// The attributes in record `number`, which [`parse_record`] has accepted, with
/// their sum for [`Held`]. Names of the file are only in the sum, as it can have
/// several.
pub(super) fn stream_parts(buf: &[u8], number: u64) -> Result<(Vec<StreamPart>, u64), RecordError> {
    let used = u32_at(buf, 0x18)? as usize;
    let used = buf.get(..used).ok_or(RecordError::BadAttribute)?;
    let mut at = usize::from(u16_at(used, 0x14)?);
    let owner = owner(number, u64_at(buf, 0x20)?);
    let mut found = Vec::new();
    let mut sum = 0_u64;
    while let Some((kind, attribute)) = attribute_at(used, at)? {
        at += attribute.len();
        let parts = parts(attribute)?;
        let mut part = StreamPart {
            stream: stream_hash(kind, parts.name),
            start: 0,
            end: 0,
            allocated: Some(0),
            mapped: 0,
            taken: 0,
        };
        if attribute[8] != 0 {
            let mut runs = Runs::new(parts.body);
            let mut mapped = 0;
            for run in &mut runs {
                let run = run?;
                if run.lcn.is_some() {
                    mapped += run.clusters;
                }
            }
            part.start = u64_at(attribute, 0x10)?;
            part.end = part
                .start
                .checked_add(runs.covered.unsigned_abs())
                .ok_or(RecordError::BadAttribute)?;
            let bad_clusters = is_bad_clusters(owner, kind, parts.name);
            part.allocated = None;
            if !bad_clusters {
                part.mapped = mapped;
                if part.start == 0 {
                    part.allocated = Some(size_at(attribute, 0x28)?);
                    part.taken = size_taken(attribute)?;
                }
            }
        }
        if kind != ATTRIBUTE_LIST {
            sum = sum.wrapping_add(part_hash(part.stream, part.start));
        }
        if kind != FILE_NAME {
            found.push(part);
        }
    }
    Ok((found, sum))
}

/// What an attribute says it takes, from the record where it starts. Compressed
/// and sparse ones take less than their allocated size: a further field holds
/// what they do take.
fn size_taken(attribute: &[u8]) -> Result<u64, RecordError> {
    let extended = u16_at(attribute, 0x0C)? & (COMPRESSION_MASK | SPARSE) != 0;
    size_at(attribute, if extended { 0x40 } else { 0x28 })
}

/// The number of the file that record `number` describes, itself or through
/// `base`, its base reference.
fn owner(number: u64, base: u64) -> u64 {
    if base == 0 {
        number
    } else {
        base & RECORD_NUMBER_MASK
    }
}

/// `$BadClus:$Bad`, which states the size of the volume and takes none of it
/// that any file could free: its sizes are never read.
fn is_bad_clusters(owner: u64, kind: u32, name: &[u8]) -> bool {
    owner == BAD_CLUSTERS_RECORD && kind == DATA && name == BAD_CLUSTERS_STREAM
}

/// Decodes the run list of a non-resident attribute, up to its end marker.
pub fn decode_runs(bytes: &[u8]) -> Result<Vec<Run>, RecordError> {
    Runs::new(bytes).collect()
}

/// The runs of a run list, decoded one at a time and without allocating. The
/// first error is the last item worth reading.
struct Runs<'a> {
    rest: &'a [u8],
    /// Each offset is relative to the cluster of the previous run that has one.
    previous: i64,
    /// Clusters of the attribute covered so far.
    covered: i64,
}

impl<'a> Runs<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            rest: bytes,
            previous: 0,
            covered: 0,
        }
    }

    fn decode(&mut self) -> Result<Option<Run>, RecordError> {
        loop {
            let (&header, tail) = self.rest.split_first().ok_or(RecordError::BadAttribute)?;
            if header == 0 {
                return Ok(None);
            }
            let length_size = usize::from(header & 0x0F);
            let offset_size = usize::from(header >> 4);
            if !(1..=8).contains(&length_size) || offset_size > 8 {
                return Err(RecordError::BadAttribute);
            }
            let (length, tail) = tail
                .split_at_checked(length_size)
                .ok_or(RecordError::BadAttribute)?;
            let (offset, tail) = tail
                .split_at_checked(offset_size)
                .ok_or(RecordError::BadAttribute)?;
            self.rest = tail;

            // Lengths and cluster numbers are signed on disk, so none passes i64.
            let length = signed(length);
            // Windows accepts an empty hole; it stands for nothing.
            if length == 0 && offset_size == 0 {
                continue;
            }
            if length <= 0 {
                return Err(RecordError::BadAttribute);
            }
            self.covered = self
                .covered
                .checked_add(length)
                .ok_or(RecordError::BadAttribute)?;
            let lcn = if offset_size == 0 {
                None
            } else {
                self.previous = self
                    .previous
                    .checked_add(signed(offset))
                    .filter(|&lcn| lcn >= 0 && lcn.checked_add(length).is_some())
                    .ok_or(RecordError::BadAttribute)?;
                Some(self.previous.unsigned_abs())
            };
            return Ok(Some(Run {
                lcn,
                clusters: length.unsigned_abs(),
            }));
        }
    }
}

impl Iterator for Runs<'_> {
    type Item = Result<Run, RecordError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.decode().transpose()
    }
}

/// A signed number of one to eight bytes.
fn signed(bytes: &[u8]) -> i64 {
    let mut wide = [0; 8];
    wide[8 - bytes.len()..].copy_from_slice(bytes);
    // The arithmetic shift extends the sign.
    i64::from_le_bytes(wide) >> (64 - 8 * bytes.len())
}

/// The attribute at `at`, header included and at least 0x18 bytes long; `None`
/// at the end marker.
fn attribute_at(used: &[u8], at: usize) -> Result<Option<(u32, &[u8])>, RecordError> {
    let kind = u32_at(used, at)?;
    if kind == END_OF_ATTRIBUTES {
        return Ok(None);
    }
    let length = u32_at(used, at + 4)? as usize;
    // The shortest header; it also makes a walk over the attributes advance.
    if length < 0x18 {
        return Err(RecordError::BadAttribute);
    }
    Ok(Some((kind, bytes_at(used, at, length)?)))
}

/// The variable parts of an attribute.
struct Parts<'a> {
    /// UTF-16; empty for an unnamed attribute.
    name: &'a [u8],
    /// The value of a resident attribute, else the run list and its padding.
    body: &'a [u8],
}

/// Finds the parts of an attribute. NTFS lays out the fixed header, the name and
/// the body in this order; anything else would have one read as another.
fn parts(attribute: &[u8]) -> Result<Parts<'_>, RecordError> {
    let (header, offset, body) = if attribute[8] == 0 {
        let length = u32_at(attribute, 0x10)? as usize;
        let offset = usize::from(u16_at(attribute, 0x14)?);
        (0x18, offset, bytes_at(attribute, offset, length)?)
    } else {
        // The first part of a compressed or sparse attribute has one more
        // field, for the size it takes.
        let extended = u16_at(attribute, 0x0C)? & (COMPRESSION_MASK | SPARSE) != 0
            && u64_at(attribute, 0x10)? == 0;
        let header = if extended { 0x48 } else { 0x40 };
        let offset = usize::from(u16_at(attribute, 0x20)?);
        let body = attribute.get(offset..).ok_or(RecordError::BadAttribute)?;
        (header, offset, body)
    };
    if offset < header {
        return Err(RecordError::BadAttribute);
    }
    let length = 2 * usize::from(attribute[9]);
    let name = if length == 0 {
        &[]
    } else {
        let start = usize::from(u16_at(attribute, 0x0A)?);
        if start < header || start + length > offset {
            return Err(RecordError::BadAttribute);
        }
        bytes_at(attribute, start, length)?
    };
    Ok(Parts { name, body })
}

/// Whether this is the whole attribute or its first part.
fn starts_the_stream(attribute: &[u8]) -> Result<bool, RecordError> {
    Ok(attribute[8] == 0 || u64_at(attribute, 0x10)? == 0)
}

/// Whether an attribute of this type and name starts between `from` and `until`.
fn repeats(
    used: &[u8],
    mut from: usize,
    until: usize,
    kind: u32,
    name: &[u8],
) -> Result<bool, RecordError> {
    while from < until {
        let Some((other_kind, other)) = attribute_at(used, from)? else {
            break;
        };
        if other_kind == kind && starts_the_stream(other)? && parts(other)?.name == name {
            return Ok(true);
        }
        from += other.len();
    }
    Ok(false)
}

/// Walks the run list of a non-resident attribute: it must end inside the
/// attribute and cover exactly the clusters that its header states. If the sizes
/// of the attribute are not `trusted`, they are not read. Returns how many of the clusters are on
/// the volume.
fn check_runs(bytes: &[u8], attribute: &[u8], trusted: bool) -> Result<u64, RecordError> {
    let first = u64_at(attribute, 0x10)?;
    let last = u64_at(attribute, 0x18)?;
    let mut runs = Runs::new(bytes);
    let mut mapped = 0;
    for run in &mut runs {
        let run = run?;
        if run.lcn.is_some() {
            // No more than all that is covered, which has been summed up.
            mapped += run.clusters;
        }
    }
    let covered = runs.covered.unsigned_abs();
    // In the first part, a last cluster of zero can mean that none is stated.
    // The runs must still fit in the allocated size, and as the record does not
    // tell the cluster size, the smallest one of NTFS gives the loosest count.
    let fits = if first == 0 && last == 0 {
        !trusted || covered <= size_at(attribute, 0x28)? / SMALLEST_CLUSTER
    } else {
        // An empty attribute has the cluster before the first as its last one.
        covered == last.wrapping_add(1).wrapping_sub(first)
    };
    // The virtual cluster numbers are signed too.
    match first.checked_add(covered) {
        Some(end) if fits && i64::try_from(end).is_ok() => Ok(mapped),
        _ => Err(RecordError::BadAttribute),
    }
}

/// Checks the end of every block and restores the two bytes it stands for.
fn apply_fixup(buf: &mut [u8]) -> Result<(), RecordError> {
    let offset = usize::from(u16_at(buf, 0x04)?);
    let count = usize::from(u16_at(buf, 0x06)?);
    let blocks = buf.len() / BLOCK;
    // One sequence number and one saved pair per block, before the first block end.
    if count != blocks + 1 || offset + 2 * count > BLOCK - 2 {
        return Err(RecordError::BadFixup);
    }
    let sequence = [buf[offset], buf[offset + 1]];
    for block in 1..=blocks {
        let tail = block * BLOCK - 2;
        if buf[tail..tail + 2] != sequence {
            return Err(RecordError::BadFixup);
        }
        let saved = offset + 2 * block;
        buf.copy_within(saved..saved + 2, tail);
    }
    Ok(())
}

struct Parser {
    record: ParsedRecord,
    /// The number of the file the record describes.
    owner: u64,
    /// From `$STANDARD_INFORMATION`.
    file_attributes: u32,
    has_standard_information: bool,
    has_attribute_list: bool,
    resident_tag: Option<u32>,
    /// The copy of the reparse tag in `$FILE_NAME`.
    name_tag: Option<u32>,
}

impl Parser {
    fn attribute(
        &mut self,
        kind: u32,
        attribute: &[u8],
        parts: Parts<'_>,
    ) -> Result<(), RecordError> {
        let unnamed = parts.name.is_empty();
        let flags = u16_at(attribute, 0x0C)?;
        if kind == DATA && flags & COMPRESSION_MASK != 0 {
            self.record.flags = self.record.flags | Flags::COMPRESSED;
        }
        if kind == ATTRIBUTE_LIST {
            // One, unnamed and whole: anything else would leave open which list
            // to follow.
            let later_part = attribute[8] != 0 && u64_at(attribute, 0x10)? != 0;
            if !unnamed || later_part || self.has_attribute_list {
                return Err(RecordError::BadAttribute);
            }
            self.has_attribute_list = true;
        }
        if attribute[8] != 0 {
            return self.non_resident(kind, attribute, parts);
        }

        let value = parts.body;
        match kind {
            STANDARD_INFORMATION => {
                self.record.modified = Some(unix_time(u64_at(value, 0x08)?));
                self.file_attributes = u32_at(value, 0x20)?;
                self.has_standard_information = true;
            }
            ATTRIBUTE_LIST => {
                self.record.attribute_list = Some(AttributeList::Resident(list_references(value)?));
            }
            FILE_NAME => self.file_name(value)?,
            DATA if unnamed => self.record.logical = value.len() as u64,
            REPARSE_POINT => self.resident_tag = Some(u32_at(value, 0)?),
            _ => {}
        }
        Ok(())
    }

    fn non_resident(
        &mut self,
        kind: u32,
        attribute: &[u8],
        parts: Parts<'_>,
    ) -> Result<(), RecordError> {
        // These two are never resident.
        if kind == STANDARD_INFORMATION || kind == FILE_NAME {
            return Err(RecordError::BadAttribute);
        }
        let bad_clusters = is_bad_clusters(self.owner, kind, parts.name);
        let mapped = check_runs(parts.body, attribute, !bad_clusters)?;
        if bad_clusters {
            return Ok(());
        }
        self.record.mapped = self.record.mapped.saturating_add(mapped);
        // A later part of an attribute: the sizes are in the first one.
        if u64_at(attribute, 0x10)? != 0 {
            return Ok(());
        }
        let allocated = size_taken(attribute)?;
        let real = size_at(attribute, 0x30)?;
        match kind {
            DATA if parts.name.is_empty() => self.record.logical = real,
            ATTRIBUTE_LIST => {
                self.record.attribute_list = Some(AttributeList::NonResident {
                    runs: decode_runs(parts.body)?,
                    len: real,
                });
            }
            _ => {}
        }
        self.record.allocated = self.record.allocated.saturating_add(allocated);
        Ok(())
    }

    fn file_name(&mut self, value: &[u8]) -> Result<(), RecordError> {
        let parent_id = u64_at(value, 0)?;
        // Without the reparse attribute bit the field holds the size of the
        // extended attributes.
        if u32_at(value, 0x38)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            self.name_tag = Some(u32_at(value, 0x3C)?);
        }
        let [units, namespace] = chunk_at(value, 0x40)?;
        let name = bytes_at(value, 0x42, 2 * usize::from(units))?;
        // No file can have these as a name, and a path made with one would lead
        // somewhere else.
        let forbidden = |&unit: &[u8; 2]| matches!(u16::from_le_bytes(unit), 0 | 0x2F | 0x5C);
        if name.is_empty() || name.as_chunks::<2>().0.iter().any(forbidden) {
            return Err(RecordError::BadAttribute);
        }
        if namespace != NAMESPACE_DOS {
            // Most files have one name; the default growth would reserve four.
            self.record.links.reserve_exact(1);
            self.record.links.push(OwnedLink {
                parent_id,
                name: wtf8(name),
            });
        }
        Ok(())
    }
}

/// From hundreds of nanoseconds since 1601 to Unix seconds. Unlike a listing, the index has no
/// value that means unknown.
pub(crate) fn unix_time(filetime: u64) -> i64 {
    // At most 1.9e12 seconds, far inside the range of i64.
    (filetime / FILETIME_PER_SECOND) as i64 - FILETIME_EPOCH_SECONDS
}

fn list_references(mut entries: &[u8]) -> Result<Vec<u64>, RecordError> {
    // Entries are 0x20 bytes unless the attribute they point to has a name.
    let mut references = Vec::with_capacity(entries.len() / 0x20);
    while !entries.is_empty() {
        references.push(u64_at(next_entry(&mut entries)?, 0x10)?);
    }
    references.sort_unstable();
    references.dedup();
    Ok(references)
}

/// Takes one entry off an attribute list.
fn next_entry<'a>(entries: &mut &'a [u8]) -> Result<&'a [u8], RecordError> {
    let length = usize::from(u16_at(entries, 0x04)?);
    if length < 0x1A {
        return Err(RecordError::BadAttribute);
    }
    let (entry, rest) = entries
        .split_at_checked(length)
        .ok_or(RecordError::BadAttribute)?;
    *entries = rest;
    Ok(entry)
}

/// One entry of an attribute list: where a part of an attribute is described.
pub(super) struct ListEntry<'a> {
    pub kind: u32,
    /// UTF-16; empty for an unnamed attribute.
    pub name: &'a [u8],
    pub start_vcn: u64,
    /// The record that holds the part.
    pub reference: u64,
}

pub(super) fn list_entries(mut bytes: &[u8]) -> Result<Vec<ListEntry<'_>>, RecordError> {
    let mut entries = Vec::new();
    while !bytes.is_empty() {
        let entry = next_entry(&mut bytes)?;
        let [units, name_at] = chunk_at(entry, 0x06)?;
        let name = if units == 0 {
            &[]
        } else {
            bytes_at(entry, usize::from(name_at), 2 * usize::from(units))?
        };
        entries.push(ListEntry {
            kind: u32_at(entry, 0)?,
            name,
            start_vcn: u64_at(entry, 0x08)?,
            reference: u64_at(entry, 0x10)?,
        });
    }
    Ok(entries)
}

/// The bytes of the attribute list held in a record that [`parse_record`] has
/// accepted; `None` if the record has none, or holds it elsewhere.
pub(super) fn resident_attribute_list(buf: &[u8]) -> Result<Option<&[u8]>, RecordError> {
    let used = u32_at(buf, 0x18)? as usize;
    let used = buf.get(..used).ok_or(RecordError::BadAttribute)?;
    let mut at = usize::from(u16_at(used, 0x14)?);
    while let Some((kind, attribute)) = attribute_at(used, at)? {
        if kind == ATTRIBUTE_LIST && attribute[8] == 0 {
            return Ok(Some(parts(attribute)?.body));
        }
        at += attribute.len();
    }
    Ok(None)
}

/// NTFS names are any 16-bit units: an unpaired surrogate is kept, encoded as if
/// it were a character.
fn wtf8(utf16: &[u8]) -> Vec<u8> {
    let units = utf16
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&unit| u16::from_le_bytes(unit));
    // No unit becomes more than three bytes.
    let mut name = Vec::with_capacity(utf16.len() / 2 * 3);
    for decoded in char::decode_utf16(units) {
        match decoded {
            Ok(character) => {
                name.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
            }
            Err(error) => {
                let unit = error.unpaired_surrogate();
                name.extend([
                    0xE0 | (unit >> 12) as u8,
                    0x80 | (unit >> 6 & 0x3F) as u8,
                    0x80 | (unit & 0x3F) as u8,
                ]);
            }
        }
    }
    name
}

fn bytes_at(buf: &[u8], at: usize, length: usize) -> Result<&[u8], RecordError> {
    buf.get(at..)
        .and_then(|rest| rest.get(..length))
        .ok_or(RecordError::BadAttribute)
}

fn chunk_at<const N: usize>(buf: &[u8], at: usize) -> Result<[u8; N], RecordError> {
    buf.get(at..)
        .and_then(|rest| rest.first_chunk::<N>())
        .copied()
        .ok_or(RecordError::BadAttribute)
}

fn u16_at(buf: &[u8], at: usize) -> Result<u16, RecordError> {
    chunk_at(buf, at).map(u16::from_le_bytes)
}

fn u32_at(buf: &[u8], at: usize) -> Result<u32, RecordError> {
    chunk_at(buf, at).map(u32::from_le_bytes)
}

fn u64_at(buf: &[u8], at: usize) -> Result<u64, RecordError> {
    chunk_at(buf, at).map(u64::from_le_bytes)
}

/// A size of a file. NTFS keeps them signed, so the top bit is never set.
fn size_at(buf: &[u8], at: usize) -> Result<u64, RecordError> {
    let size = u64_at(buf, at)?;
    i64::try_from(size).map_err(|_| RecordError::BadAttribute)?;
    Ok(size)
}
