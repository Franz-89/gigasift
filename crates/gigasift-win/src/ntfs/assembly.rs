//! Files whose description is spread over several records.
//!
//! The records of a volume in use are read at different moments, so the parts of a file may not
//! belong together: a record can be freed and used again in between. Parts are only put together
//! if they are those the attribute list of the file names and agree with each other. Otherwise it
//! is left to the caller to read them again.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gigasift_core::change::OwnedLink;
use gigasift_core::record::Flags;

use super::layout::Space;
use super::record::{
    AttributeList, Held, ParsedRecord, RecordError, Run, StreamPart, listed_records, parse_record,
    parse_restored_record, resident_attribute_list, stream_parts,
};

pub(super) const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// A record that is only a part of a file, and what tells whether it fits the others.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Piece {
    /// Its attribute list is moved to `list`.
    pub record: ParsedRecord,
    pub parts: Vec<StreamPart>,
    /// The sum of its attributes, as in [`Held`].
    pub attributes: u64,
    pub list: Option<List>,
}

/// The attribute list of a file.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum List {
    /// Shared, as many records can lead to the same long one.
    Here(Arc<[Held]>),
    /// Outside of the record: `len` bytes in these clusters.
    Elsewhere { runs: Vec<Run>, len: u64 },
}

impl Piece {
    /// Interprets a record like [`parse_record`]. Most files are whole, and need no looking
    /// after: for them this is all.
    pub fn parse(buf: &mut [u8], number: u64) -> Result<Option<Self>, RecordError> {
        Self::of(parse_record(buf, number)?, buf, number)
    }

    /// [`Piece::parse`] for a record whose replaced bytes are already back in place, as the file
    /// system hands it out.
    pub fn parse_restored(buf: &mut [u8], number: u64) -> Result<Option<Self>, RecordError> {
        Self::of(parse_restored_record(buf, number)?, buf, number)
    }

    fn of(
        record: Option<ParsedRecord>,
        buf: &[u8],
        number: u64,
    ) -> Result<Option<Self>, RecordError> {
        match record {
            Some(record) if record.base_id.is_some() || record.attribute_list.is_some() => {
                Self::with_parts(record, buf, number).map(Some)
            }
            record => Ok(record.map(Self::whole)),
        }
    }

    /// A file that `record` describes entirely.
    pub fn whole(record: ParsedRecord) -> Self {
        Self {
            record,
            parts: Vec::new(),
            attributes: 0,
            list: None,
        }
    }

    /// Adds to `record` the parts of streams that `buf`, from which it comes, says it holds.
    pub fn with_parts(
        mut record: ParsedRecord,
        buf: &[u8],
        number: u64,
    ) -> Result<Self, RecordError> {
        let (parts, attributes) = stream_parts(buf, number)?;
        let list = match record.attribute_list.take() {
            None => None,
            Some(AttributeList::Resident(_)) => {
                let list = resident_attribute_list(buf)?.ok_or(RecordError::BadAttribute)?;
                Some(List::Here(listed_records(list)?.into()))
            }
            Some(AttributeList::NonResident { runs, len }) => Some(List::Elsewhere { runs, len }),
        };
        Ok(Self {
            record,
            parts,
            attributes,
            list,
        })
    }

    pub fn is_whole(&self) -> bool {
        self.record.base_id.is_none() && self.list.is_none()
    }

    fn held(&self) -> Held {
        Held {
            reference: self.record.file_id,
            attributes: self.attributes,
        }
    }

    /// Whether this is the extension of file `base_id` that `held` in its list stands for.
    pub fn is_held(&self, held: Held, base_id: u64) -> bool {
        self.record.base_id == Some(base_id) && self.held() == held
    }

    /// What the streams that start here take, each with no more than its clusters.
    pub fn taken(&self, clusters: &StreamClusters, space: Space) -> u64 {
        let sizes = self.parts.iter().map(|part| {
            let mapped = clusters.0.get(&part.stream).copied().unwrap_or(0);
            part.taken.min(space.bytes(mapped))
        });
        sizes.fold(0, u64::saturating_add)
    }
}

/// How many clusters each stream has in some records of a file.
#[derive(Default)]
pub(super) struct StreamClusters(HashMap<u64, u64>);

impl StreamClusters {
    pub fn of(pieces: impl IntoIterator<Item = Piece>) -> Self {
        let mut clusters = Self::default();
        for piece in pieces {
            for part in piece.parts.iter().filter(|part| part.mapped > 0) {
                let sum = clusters.0.entry(part.stream).or_default();
                *sum = sum.saturating_add(part.mapped);
            }
        }
        clusters
    }
}

/// The streams that start in some records.
pub(super) fn starts<'a>(pieces: impl IntoIterator<Item = &'a Piece>) -> HashSet<u64> {
    let parts = pieces.into_iter().flat_map(|piece| &piece.parts);
    let first = parts.filter(|part| part.start == 0);
    first.map(|part| part.stream).collect()
}

/// Whether an attribute list, sorted by the references, names a record.
pub(super) fn names(listed: &[Held], reference: u64) -> bool {
    let found = listed.binary_search_by_key(&reference, |held| held.reference);
    found.is_ok()
}

/// Puts a file together, or returns `None` if its records do not belong together, are not
/// exactly those of its attribute list, or say that it takes more than its clusters. `listed` is
/// empty for a file that has no list.
pub(super) fn assemble(
    base: Piece,
    mut extensions: Vec<Piece>,
    listed: &[Held],
    space: Space,
) -> Option<ParsedRecord> {
    let base_id = base.record.file_id;
    if extensions.iter().any(|e| e.record.base_id != Some(base_id)) {
        return None;
    }
    if base.list.is_some() || !extensions.is_empty() {
        let mut held: Vec<_> = extensions.iter().chain([&base]).map(Piece::held).collect();
        held.sort_unstable();
        if held != listed {
            return None;
        }
    }
    let mut parts = base.parts;
    let mut file = base.record;
    // By their number, so that the names of a file always have the same order.
    extensions.sort_unstable_by_key(|e| e.record.file_id & RECORD_NUMBER_MASK);
    for extension in extensions {
        parts.extend(extension.parts);
        merge(&mut file, extension.record);
    }
    let whole = streams_join_up(&mut parts, space.bytes_per_cluster)
        && names_differ(&file.links)
        && space.fits(file.mapped, file.allocated);
    whole.then_some(file)
}

/// Adds to a file what another record holds of it.
fn merge(file: &mut ParsedRecord, extension: ParsedRecord) {
    file.links.extend(extension.links);
    // Each stream states its size once, in the record where it starts.
    file.logical = file.logical.saturating_add(extension.logical);
    file.allocated = file.allocated.saturating_add(extension.allocated);
    file.mapped = file.mapped.saturating_add(extension.mapped);
    file.modified = file.modified.or(extension.modified);
    let flags = extension.flags.0 & !Flags::DIRECTORY.0;
    file.flags = file.flags | Flags(flags);
}

/// Whether each stream starts once and goes on without holes or overlaps up to the size it
/// states.
fn streams_join_up(parts: &mut [StreamPart], bytes_per_cluster: u64) -> bool {
    parts.sort_unstable_by_key(|part| (part.stream, part.start));
    parts.chunk_by(|a, b| a.stream == b.stream).all(|parts| {
        let first = &parts[0];
        let mut end = first.end;
        for part in &parts[1..] {
            if part.start == 0 || part.start != end {
                return false;
            }
            end = part.end;
        }
        let stated = first.allocated;
        first.start == 0
            && stated.is_none_or(|stated| end.checked_mul(bytes_per_cluster) == Some(stated))
    })
}

fn names_differ(links: &[OwnedLink]) -> bool {
    let mut names: Vec<_> = links.iter().map(|l| (l.parent_id, &l.name)).collect();
    names.sort_unstable();
    names.windows(2).all(|pair| pair[0] != pair[1])
}

/// A piece in a fraction of the memory, to wait for the others of its file. On some volumes most
/// files have an extension.
#[derive(Debug)]
pub(super) struct Packed {
    /// The reference of the base record, also if this is it.
    pub base_id: u64,
    pub file_id: u64,
    bytes: Box<[u8]>,
}

const BASE: u8 = 0;
const EXTENSION: u8 = 1;

const LIST_NONE: u8 = 0;
const LIST_HERE: u8 = 1;
const LIST_ELSEWHERE: u8 = 2;

impl Packed {
    pub fn new(piece: &Piece) -> Self {
        let record = &piece.record;
        let mut out = Vec::new();
        out.push(if record.base_id.is_some() {
            EXTENSION
        } else {
            BASE
        });
        out.extend(record.modified.unwrap_or(i64::MIN).to_le_bytes());
        out.extend(record.flags.0.to_le_bytes());
        pack_number(record.logical, &mut out);
        pack_number(record.allocated, &mut out);
        pack_number(record.mapped, &mut out);
        pack_number(record.links.len() as u64, &mut out);
        for link in &record.links {
            out.extend(link.parent_id.to_le_bytes());
            pack_number(link.name.len() as u64, &mut out);
            out.extend(&link.name);
        }
        pack_number(piece.parts.len() as u64, &mut out);
        for part in &piece.parts {
            out.extend(part.stream.to_le_bytes());
            pack_number(part.start, &mut out);
            pack_number(part.end, &mut out);
            // Sizes are signed on the disk, so there is room for one more value.
            pack_number(part.allocated.map_or(0, |size| size + 1), &mut out);
            pack_number(part.mapped, &mut out);
            pack_number(part.taken, &mut out);
        }
        out.extend(piece.attributes.to_le_bytes());
        match &piece.list {
            None => out.push(LIST_NONE),
            Some(List::Here(records)) => {
                out.push(LIST_HERE);
                pack_number(records.len() as u64, &mut out);
                for held in records.iter() {
                    out.extend(held.reference.to_le_bytes());
                    out.extend(held.attributes.to_le_bytes());
                }
            }
            Some(List::Elsewhere { runs, len }) => {
                out.push(LIST_ELSEWHERE);
                pack_number(*len, &mut out);
                pack_number(runs.len() as u64, &mut out);
                for run in runs {
                    // No volume has a cluster with the highest number.
                    pack_number(run.lcn.map_or(0, |lcn| lcn.saturating_add(1)), &mut out);
                    pack_number(run.clusters, &mut out);
                }
            }
        }
        Self {
            base_id: record.base_id.unwrap_or(record.file_id),
            file_id: record.file_id,
            bytes: out.into(),
        }
    }

    /// `None` never comes: what has been packed is complete.
    pub fn unpack(&self) -> Option<Piece> {
        let mut rest = Rest(&self.bytes);
        let base_id = match rest.bytes()? {
            [BASE] => None,
            _ => Some(self.base_id),
        };
        let modified = Some(i64::from_le_bytes(rest.bytes()?)).filter(|&time| time != i64::MIN);
        let flags = Flags(u16::from_le_bytes(rest.bytes()?));
        let logical = rest.number()?;
        let allocated = rest.number()?;
        let mapped = rest.number()?;
        let links = rest.many(|rest| {
            let parent_id = rest.id()?;
            let length = rest.number()? as usize;
            let (name, after) = rest.0.split_at_checked(length)?;
            rest.0 = after;
            Some(OwnedLink {
                parent_id,
                name: name.to_vec(),
            })
        })?;
        let parts = rest.many(|rest| {
            Some(StreamPart {
                stream: rest.id()?,
                start: rest.number()?,
                end: rest.number()?,
                allocated: rest.number()?.checked_sub(1),
                mapped: rest.number()?,
                taken: rest.number()?,
            })
        })?;
        let attributes = rest.id()?;
        let list = match rest.bytes()? {
            [LIST_NONE] => None,
            [LIST_HERE] => {
                let listed = rest.many(|rest| {
                    Some(Held {
                        reference: rest.id()?,
                        attributes: rest.id()?,
                    })
                })?;
                Some(List::Here(listed.into()))
            }
            _ => Some(List::Elsewhere {
                len: rest.number()?,
                runs: rest.many(|rest| {
                    Some(Run {
                        lcn: rest.number()?.checked_sub(1),
                        clusters: rest.number()?,
                    })
                })?,
            }),
        };
        Some(Piece {
            record: ParsedRecord {
                file_id: self.file_id,
                base_id,
                links,
                logical,
                allocated,
                mapped,
                modified,
                flags,
                attribute_list: None,
            },
            parts,
            attributes,
            list,
        })
    }
}

/// Seven bits in each byte, the lowest first; the top bit says that more follow.
fn pack_number(mut number: u64, out: &mut Vec<u8>) {
    while number >= 0x80 {
        out.push(number as u8 | 0x80);
        number >>= 7;
    }
    out.push(number as u8);
}

/// What is left to unpack.
struct Rest<'a>(&'a [u8]);

impl Rest<'_> {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (bytes, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*bytes)
    }

    fn id(&mut self) -> Option<u64> {
        self.bytes().map(u64::from_le_bytes)
    }

    fn number(&mut self) -> Option<u64> {
        let mut number = 0;
        for shift in (0..64).step_by(7) {
            let [byte] = self.bytes()?;
            number |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(number);
            }
        }
        None
    }

    fn many<T>(&mut self, mut item: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        (0..self.number()?).map(|_| item(self)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 7 << 48 | 100;
    const EXTENSION: u64 = 2 << 48 | 30;

    fn piece(file_id: u64, base_id: Option<u64>, list: Option<List>) -> Piece {
        Piece {
            record: ParsedRecord {
                file_id,
                base_id,
                links: vec![OwnedLink {
                    parent_id: 5 << 48 | 5,
                    name: b"a name of usual length.txt".to_vec(),
                }],
                logical: 70_000,
                allocated: 73_728,
                mapped: 18,
                modified: Some(1_000_000_000),
                flags: Flags::HIDDEN | Flags::COMPRESSED,
                attribute_list: None,
            },
            parts: vec![StreamPart {
                stream: file_id.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                start: 0,
                end: 18,
                allocated: Some(73_728),
                mapped: 18,
                taken: 73_728,
            }],
            attributes: !file_id,
            list,
        }
    }

    /// A volume of so many clusters.
    fn space(clusters: u64) -> Space {
        Space {
            bytes_per_cluster: 4096,
            clusters,
        }
    }

    fn listed() -> Vec<Held> {
        [EXTENSION, BASE]
            .map(|reference| Held {
                reference,
                attributes: !reference,
            })
            .to_vec()
    }

    fn base() -> Piece {
        piece(BASE, None, Some(List::Here(listed().into())))
    }

    fn extension() -> Piece {
        let mut extension = piece(EXTENSION, Some(BASE), None);
        extension.record.links[0].name = b"another".to_vec();
        extension
    }

    #[test]
    fn packing_loses_nothing_and_takes_little() {
        let mut odd = extension();
        odd.record.modified = None;
        odd.record.logical = i64::MAX as u64;
        odd.record.links.clear();
        odd.parts[0].allocated = None;
        odd.parts[0].end = i64::MAX as u64;
        let mut elsewhere = base();
        let run = |lcn, clusters| Run { lcn, clusters };
        elsewhere.list = Some(List::Elsewhere {
            runs: vec![run(Some(0), 1), run(None, 300), run(Some(1 << 40), 2)],
            len: 70_000,
        });
        for piece in [base(), odd, extension(), elsewhere] {
            let packed = Packed::new(&piece);
            assert_eq!(packed.base_id, BASE);
            assert_eq!(packed.file_id, piece.record.file_id);
            assert_eq!(packed.unpack(), Some(piece));
        }

        // Unpacked, a file with one extension takes some 600 bytes.
        let packed = [base(), extension()].map(|piece| Packed::new(&piece));
        let size = |packed: &Packed| size_of::<Packed>() + packed.bytes.len();
        let bytes: usize = packed.iter().map(size).sum();
        assert!(bytes < 280, "{bytes} bytes");
    }

    #[test]
    fn only_the_records_of_the_list_make_a_file() {
        let file = assemble(base(), vec![extension()], &listed(), space(36)).unwrap();
        assert_eq!((file.file_id, file.links.len()), (BASE, 2));
        assert_eq!(file.allocated, 2 * 73_728);

        let mut reused = extension();
        reused.record.file_id += 1 << 48;
        let mut changed = extension();
        changed.attributes += 1;
        for extensions in [vec![], vec![reused], vec![changed]] {
            assert_eq!(assemble(base(), extensions, &listed(), space(36)), None);
        }
        let mut changed = base();
        changed.attributes += 1;
        assert_eq!(
            assemble(changed, vec![extension()], &listed(), space(36)),
            None
        );
    }

    #[test]
    fn a_file_takes_no_more_than_its_clusters() {
        let assembled = |extension: Piece, clusters| {
            let file = assemble(base(), vec![extension], &listed(), space(clusters));
            file.map(|file| (file.allocated, file.mapped))
        };
        assert_eq!(assembled(extension(), 36), Some((2 * 73_728, 36)));
        assert_eq!(assembled(extension(), 35), None);
        let mut inflated = extension();
        inflated.record.mapped -= 1;
        assert_eq!(assembled(inflated, 36), None);
        // Holes take nothing.
        let mut sparse = extension();
        sparse.record.allocated = 4096;
        sparse.record.mapped = 1;
        assert_eq!(assembled(sparse, 36), Some((73_728 + 4096, 19)));
    }

    #[test]
    fn a_list_that_names_the_base_with_another_sequence_is_not_its_own() {
        let mut listed = listed();
        listed[1].reference += 1 << 48;
        assert_eq!(
            assemble(base(), vec![extension()], &listed, space(36)),
            None
        );
    }

    #[test]
    fn a_name_that_comes_twice_is_not_two_names() {
        let mut twin = extension();
        twin.record.links = base().record.links;
        assert_eq!(assemble(base(), vec![twin], &listed(), space(36)), None);
    }
}
