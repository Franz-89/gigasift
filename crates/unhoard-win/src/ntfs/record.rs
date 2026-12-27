//! Interpreting one record of the index.
//!
//! The bytes come straight from the disk: every read is bounds checked and a
//! value that cannot be right refuses the whole record. Offsets are those of the
//! on-disk structures; all numbers are little endian.

use unhoard_core::change::OwnedLink;
use unhoard_core::record::Flags;

/// The update sequence protects the record in blocks of this size, whatever the
/// sector and record sizes are.
const BLOCK: usize = 512;
const END_OF_ATTRIBUTES: u32 = u32::MAX;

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
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x0800;

const TAG_MOUNT_POINT: u32 = 0xA000_0003;
const TAG_SYMLINK: u32 = 0xA000_000C;
/// Program compression (CompactOS and `compact /exe`).
const TAG_WOF: u32 = 0x8000_0017;
/// Cloud placeholders: one tag per provider variant, which differ only in bits 12 to 15.
const TAG_CLOUD: u32 = 0x9000_001A;
const TAG_CLOUD_MASK: u32 = 0xFFFF_0FFF;

const NAMESPACE_DOS: u8 = 2;

const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const ROOT_RECORD: u64 = 5;
const BAD_CLUSTERS_RECORD: u64 = 8;
/// Records below this number hold the metadata of the file system.
const FIRST_USER_RECORD: u64 = 16;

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
    apply_fixup(buf)?;

    let base = u64_at(buf, 0x20)?;
    let base_id = (base != 0).then_some(base);
    // The number of the file this record describes, itself or through its base.
    let owner = base_id.map_or(number, |base| base & RECORD_NUMBER_MASK);

    let mut parser = Parser {
        record: ParsedRecord {
            file_id: number | u64::from(u16_at(buf, 0x10)?) << 48,
            base_id,
            links: Vec::new(),
            logical: 0,
            allocated: 0,
            modified: None,
            flags: Flags::default(),
            attribute_list: None,
        },
        bad_clusters: owner == BAD_CLUSTERS_RECORD,
        file_attributes: 0,
        resident_tag: None,
        name_tag: None,
    };

    for_each_attribute(buf, |kind, attribute| parser.attribute(kind, attribute))?;

    let mut record = parser.record;
    if record_flags & RECORD_IS_DIRECTORY != 0 {
        record.flags = record.flags | Flags::DIRECTORY;
    }
    match parser.resident_tag.or(parser.name_tag) {
        Some(TAG_MOUNT_POINT | TAG_SYMLINK) => record.flags = record.flags | Flags::LINK,
        Some(TAG_WOF) => record.flags = record.flags | Flags::COMPRESSED,
        Some(tag) if tag & TAG_CLOUD_MASK == TAG_CLOUD => {
            record.flags = record.flags | Flags::CLOUD;
        }
        _ => {}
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

/// The extents of the non-resident attribute with this type and name in a record
/// that [`parse_record`] has accepted. A resident one is an error.
pub fn attribute_runs(
    buf: &[u8],
    type_code: u32,
    name: &str,
) -> Result<Vec<AttributeExtent>, RecordError> {
    let mut extents = Vec::new();
    for_each_attribute(buf, |kind, attribute| {
        if kind != type_code {
            return Ok(());
        }
        let name_at = usize::from(u16_at(attribute, 0x0A)?);
        let units = bytes_at(attribute, name_at, 2 * usize::from(attribute[9]))?;
        let units = units.as_chunks::<2>().0.iter();
        if !units
            .map(|&unit| u16::from_le_bytes(unit))
            .eq(name.encode_utf16())
        {
            return Ok(());
        }
        if attribute[8] == 0 || attribute.len() < 0x40 {
            return Err(RecordError::BadAttribute);
        }
        extents.push(AttributeExtent {
            start_vcn: u64_at(attribute, 0x10)?,
            runs: decode_runs(run_bytes(attribute)?)?,
            real: size_at(attribute, 0x30)?,
            initialized: size_at(attribute, 0x38)?,
        });
        Ok(())
    })?;
    Ok(extents)
}

/// Calls `visit` with the type and bytes, header included, of every attribute.
fn for_each_attribute(
    buf: &[u8],
    mut visit: impl FnMut(u32, &[u8]) -> Result<(), RecordError>,
) -> Result<(), RecordError> {
    let used = u32_at(buf, 0x18)? as usize;
    let used = buf.get(..used).ok_or(RecordError::BadAttribute)?;
    let mut at = usize::from(u16_at(used, 0x14)?);
    loop {
        let kind = u32_at(used, at)?;
        if kind == END_OF_ATTRIBUTES {
            return Ok(());
        }
        let length = u32_at(used, at + 4)? as usize;
        // The shortest header; it also makes every turn of the loop advance.
        if length < 0x18 {
            return Err(RecordError::BadAttribute);
        }
        visit(kind, bytes_at(used, at, length)?)?;
        at += length;
    }
}

/// Decodes the run list of a non-resident attribute, up to its end marker.
pub fn decode_runs(bytes: &[u8]) -> Result<Vec<Run>, RecordError> {
    let mut runs = Vec::new();
    let mut rest = bytes;
    // Each offset is relative to the cluster of the previous run that has one.
    let mut previous = 0i64;
    loop {
        let (&header, tail) = rest.split_first().ok_or(RecordError::BadAttribute)?;
        if header == 0 {
            return Ok(runs);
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
        rest = tail;

        let mut wide = [0; 8];
        wide[..length_size].copy_from_slice(length);
        let clusters = u64::from_le_bytes(wide);
        if clusters == 0 {
            return Err(RecordError::BadAttribute);
        }
        let lcn = if offset_size == 0 {
            None
        } else {
            let mut wide = [0; 8];
            wide[8 - offset_size..].copy_from_slice(offset);
            // The arithmetic shift extends the sign.
            let delta = i64::from_le_bytes(wide) >> (64 - 8 * offset_size);
            previous = previous
                .checked_add(delta)
                .ok_or(RecordError::BadAttribute)?;
            Some(u64::try_from(previous).map_err(|_| RecordError::BadAttribute)?)
        };
        runs.push(Run { lcn, clusters });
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
    bad_clusters: bool,
    /// From `$STANDARD_INFORMATION`.
    file_attributes: u32,
    resident_tag: Option<u32>,
    /// The copy of the reparse tag in `$FILE_NAME`.
    name_tag: Option<u32>,
}

impl Parser {
    /// `attribute` is the whole attribute, header included, at least 0x18 bytes.
    fn attribute(&mut self, kind: u32, attribute: &[u8]) -> Result<(), RecordError> {
        let non_resident = attribute[8] != 0;
        let unnamed = attribute[9] == 0;
        let flags = u16_at(attribute, 0x0C)?;
        if kind == DATA && unnamed && flags & COMPRESSION_MASK != 0 {
            self.record.flags = self.record.flags | Flags::COMPRESSED;
        }
        if non_resident {
            return self.non_resident(kind, unnamed, flags, attribute);
        }

        let length = u32_at(attribute, 0x10)? as usize;
        let offset = usize::from(u16_at(attribute, 0x14)?);
        let value = bytes_at(attribute, offset, length)?;
        match kind {
            STANDARD_INFORMATION => {
                let filetime = u64_at(value, 0x08)?;
                // At most 1.9e12 seconds, far inside the range of i64.
                let seconds = (filetime / FILETIME_PER_SECOND) as i64;
                self.record.modified = Some(seconds - FILETIME_EPOCH_SECONDS);
                self.file_attributes = u32_at(value, 0x20)?;
            }
            ATTRIBUTE_LIST => {
                self.record.attribute_list = Some(AttributeList::Resident(list_references(value)?));
            }
            FILE_NAME => self.file_name(value)?,
            DATA if unnamed => self.record.logical = length as u64,
            REPARSE_POINT => self.resident_tag = Some(u32_at(value, 0)?),
            _ => {}
        }
        Ok(())
    }

    fn non_resident(
        &mut self,
        kind: u32,
        unnamed: bool,
        flags: u16,
        attribute: &[u8],
    ) -> Result<(), RecordError> {
        // These two are never resident.
        if kind == STANDARD_INFORMATION || kind == FILE_NAME || attribute.len() < 0x40 {
            return Err(RecordError::BadAttribute);
        }
        // A later part of an attribute: the sizes are in the first one.
        if u64_at(attribute, 0x10)? != 0 {
            return Ok(());
        }
        // Compressed and sparse attributes take less than their allocated size:
        // a further field holds what they do take.
        let extended = flags & (COMPRESSION_MASK | SPARSE) != 0;
        // The run list cannot start where that field would be.
        if extended && u16_at(attribute, 0x20)? < 0x48 {
            return Err(RecordError::BadAttribute);
        }
        let mut allocated = size_at(attribute, if extended { 0x40 } else { 0x28 })?;
        let real = size_at(attribute, 0x30)?;
        match kind {
            DATA if unnamed => self.record.logical = real,
            DATA if self.bad_clusters => allocated = bad_clusters_size(attribute, allocated)?,
            ATTRIBUTE_LIST => {
                self.record.attribute_list = Some(AttributeList::NonResident {
                    runs: decode_runs(run_bytes(attribute)?)?,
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
        if name.is_empty() {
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

/// What `$BadClus:$Bad` really takes. The stream is as large as the volume and
/// sparse except for the bad clusters, and it is not flagged as sparse.
fn bad_clusters_size(attribute: &[u8], allocated: u64) -> Result<u64, RecordError> {
    let bad = decode_runs(run_bytes(attribute)?)?
        .iter()
        .filter(|run| run.lcn.is_some())
        .fold(0u64, |sum, run| sum.saturating_add(run.clusters));
    // The record does not say how large a cluster is; the sizes of the stream do.
    let clusters = u64_at(attribute, 0x18)?.wrapping_add(1);
    let cluster_size = allocated.checked_div(clusters).unwrap_or(0);
    if !cluster_size.is_power_of_two() {
        // Unknown: better to leave a few bad clusters out than to count the volume.
        return Ok(0);
    }
    Ok(bad.saturating_mul(cluster_size).min(allocated))
}

fn run_bytes(attribute: &[u8]) -> Result<&[u8], RecordError> {
    let offset = usize::from(u16_at(attribute, 0x20)?);
    attribute.get(offset..).ok_or(RecordError::BadAttribute)
}

pub(super) fn list_references(mut entries: &[u8]) -> Result<Vec<u64>, RecordError> {
    // Entries are 0x20 bytes unless the attribute they point to has a name.
    let mut references = Vec::with_capacity(entries.len() / 0x20);
    while !entries.is_empty() {
        let length = usize::from(u16_at(entries, 0x04)?);
        if length < 0x1A {
            return Err(RecordError::BadAttribute);
        }
        let (entry, rest) = entries
            .split_at_checked(length)
            .ok_or(RecordError::BadAttribute)?;
        references.push(u64_at(entry, 0x10)?);
        entries = rest;
    }
    references.sort_unstable();
    references.dedup();
    Ok(references)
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
