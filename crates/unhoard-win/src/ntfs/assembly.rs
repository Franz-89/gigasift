//! Files whose description is spread over several records.
//!
//! The records of a volume in use are read at different moments, so the parts of a file may not
//! belong together: a record can be freed and used again in between. Parts are only put together
//! if they agree with each other, and otherwise left to the caller to read again.

use std::collections::HashMap;

use unhoard_core::change::OwnedLink;
use unhoard_core::record::Flags;

use super::record::{
    AttributeList, ParsedRecord, RecordError, StreamPart, parse_record, parse_restored_record,
    stream_parts,
};

pub(super) const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// A record that is only a part of a file, and what tells whether it fits the others.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Piece {
    pub record: ParsedRecord,
    pub parts: Vec<StreamPart>,
}

impl Piece {
    /// Interprets a record like [`parse_record`].
    pub fn parse(buf: &mut [u8], number: u64) -> Result<Option<Self>, RecordError> {
        let Some(record) = parse_record(buf, number)? else {
            return Ok(None);
        };
        Self::with_parts(record, buf, number)
    }

    /// Interprets a record whose replaced bytes are already back in place, as the file system
    /// hands it out.
    pub fn parse_restored(buf: &mut [u8], number: u64) -> Result<Option<Self>, RecordError> {
        let Some(record) = parse_restored_record(buf, number)? else {
            return Ok(None);
        };
        Self::with_parts(record, buf, number)
    }

    fn with_parts(
        record: ParsedRecord,
        buf: &[u8],
        number: u64,
    ) -> Result<Option<Self>, RecordError> {
        // Most files are whole, and need no looking after.
        let parts = if record.base_id.is_some() || record.attribute_list.is_some() {
            stream_parts(buf, number)?
        } else {
            Vec::new()
        };
        Ok(Some(Self { record, parts }))
    }

    pub fn is_whole(&self) -> bool {
        self.record.base_id.is_none() && self.record.attribute_list.is_none()
    }
}

/// The extensions that the records named by a list are, without the base itself. `None` if the
/// list is that of another file.
pub(super) fn listed_extensions(base_id: u64, references: &[u64]) -> Option<Vec<u64>> {
    let number = |id: u64| id & RECORD_NUMBER_MASK;
    let mut extensions = Vec::with_capacity(references.len());
    for &reference in references {
        if number(reference) != number(base_id) {
            extensions.push(reference);
        } else if reference != base_id {
            return None;
        }
    }
    extensions.sort_unstable();
    extensions.dedup();
    Some(extensions)
}

/// Puts a file together, or returns `None` if its records do not belong together. `listed` are
/// the extensions its attribute list names, if they are known.
pub(super) fn assemble(
    base: Piece,
    mut extensions: Vec<Piece>,
    listed: Option<&[u64]>,
    bytes_per_cluster: u64,
) -> Option<ParsedRecord> {
    let base_id = base.record.file_id;
    if extensions.iter().any(|e| e.record.base_id != Some(base_id)) {
        return None;
    }
    if let Some(listed) = listed {
        extensions.sort_unstable_by_key(|extension| extension.record.file_id);
        if !extensions.iter().map(|e| &e.record.file_id).eq(listed) {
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
    let whole = streams_join_up(&mut parts, bytes_per_cluster) && names_differ(&file.links);
    whole.then_some(file)
}

/// Adds to a file what another record holds of it.
fn merge(file: &mut ParsedRecord, extension: ParsedRecord) {
    file.links.extend(extension.links);
    // Each stream states its size once, in the record where it starts.
    file.logical = file.logical.saturating_add(extension.logical);
    file.allocated = file.allocated.saturating_add(extension.allocated);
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

/// The files of which some records are still to come.
///
/// On some volumes most files have an extension, and it may be read long after its base. So what
/// waits is packed into a few bytes, and a file is released as soon as it is complete. If its
/// attribute list is stored elsewhere, only the end of the scan tells.
pub(super) struct Groups {
    bytes_per_cluster: u64,
    /// By the reference of the base record.
    waiting: HashMap<u64, Waiting>,
    /// Complete, and yet the parts do not belong together.
    doubtful: Vec<(u64, Box<[u8]>)>,
}

struct Waiting {
    pieces: Vec<u8>,
    extensions: u32,
    /// How many extensions the attribute list names, once it is known.
    expected: Option<u32>,
}

impl Groups {
    pub fn new(bytes_per_cluster: u64) -> Self {
        Self {
            bytes_per_cluster,
            waiting: HashMap::new(),
            doubtful: Vec::new(),
        }
    }

    /// Takes a record that is part of a file, and returns the file if this completes it.
    pub fn add(&mut self, piece: &Piece) -> Option<ParsedRecord> {
        let record = &piece.record;
        let base_id = record.base_id.unwrap_or(record.file_id);
        let waiting = self.waiting.entry(base_id).or_insert(Waiting {
            pieces: Vec::new(),
            extensions: 0,
            expected: None,
        });
        pack(piece, &mut waiting.pieces);
        if record.base_id.is_some() {
            waiting.extensions += 1;
        } else if let Some(AttributeList::Resident(references)) = &record.attribute_list {
            let others = references
                .iter()
                .filter(|&reference| (reference ^ base_id) & RECORD_NUMBER_MASK != 0);
            waiting.expected = Some(others.count() as u32);
        }
        if waiting.expected != Some(waiting.extensions) {
            return None;
        }

        let packed = self.waiting.remove(&base_id)?.pieces;
        let (base, extensions) = split(unpack(&packed));
        let file = base.and_then(|base| {
            let listed = match &base.record.attribute_list {
                Some(AttributeList::Resident(list)) => listed_extensions(base_id, list)?,
                _ => Vec::new(),
            };
            assemble(base, extensions, Some(&listed), self.bytes_per_cluster)
        });
        if file.is_none() {
            self.doubtful.push((base_id, packed.into()));
        }
        file
    }

    /// What is left at the end: the base records, by their reference, with the packed pieces.
    pub fn into_rest(self) -> impl Iterator<Item = (u64, Box<[u8]>)> {
        let waiting = self.waiting.into_iter();
        self.doubtful
            .into_iter()
            .chain(waiting.map(|(id, waiting)| (id, waiting.pieces.into())))
    }
}

/// Tells the base from the extensions.
pub(super) fn split(pieces: Vec<Piece>) -> (Option<Piece>, Vec<Piece>) {
    let (mut bases, extensions): (Vec<_>, Vec<_>) = pieces
        .into_iter()
        .partition(|piece| piece.record.base_id.is_none());
    (bases.pop(), extensions)
}

const LIST_NONE: u8 = 0;
const LIST_RESIDENT: u8 = 1;
const LIST_ELSEWHERE: u8 = 2;

/// Appends a piece in a form that takes a fraction of the memory. Where an attribute list is
/// stored is left out: by the time it matters, the base is read again.
fn pack(piece: &Piece, out: &mut Vec<u8>) {
    let record = &piece.record;
    out.extend(record.file_id.to_le_bytes());
    out.extend(record.base_id.unwrap_or(0).to_le_bytes());
    out.extend(record.modified.unwrap_or(i64::MIN).to_le_bytes());
    out.extend(record.flags.0.to_le_bytes());
    pack_number(record.logical, out);
    pack_number(record.allocated, out);
    pack_number(record.links.len() as u64, out);
    for link in &record.links {
        out.extend(link.parent_id.to_le_bytes());
        pack_number(link.name.len() as u64, out);
        out.extend(&link.name);
    }
    match &record.attribute_list {
        None => out.push(LIST_NONE),
        Some(AttributeList::NonResident { .. }) => out.push(LIST_ELSEWHERE),
        Some(AttributeList::Resident(references)) => {
            out.push(LIST_RESIDENT);
            pack_number(references.len() as u64, out);
            out.extend(references.iter().flat_map(|id| id.to_le_bytes()));
        }
    }
    pack_number(piece.parts.len() as u64, out);
    for part in &piece.parts {
        out.extend(part.stream.to_le_bytes());
        pack_number(part.start, out);
        pack_number(part.end, out);
        // Sizes are signed on the disk, so there is room for one more value.
        pack_number(part.allocated.map_or(0, |size| size + 1), out);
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

pub(super) fn unpack(packed: &[u8]) -> Vec<Piece> {
    let mut rest = Packed(packed);
    let mut pieces = Vec::new();
    while !rest.0.is_empty() {
        // What `pack` has written is always complete.
        let Some(piece) = rest.piece() else { break };
        pieces.push(piece);
    }
    pieces
}

struct Packed<'a>(&'a [u8]);

impl Packed<'_> {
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

    fn piece(&mut self) -> Option<Piece> {
        let file_id = self.id()?;
        let base_id = Some(self.id()?).filter(|&id| id != 0);
        let modified = Some(i64::from_le_bytes(self.bytes()?)).filter(|&time| time != i64::MIN);
        let flags = Flags(u16::from_le_bytes(self.bytes()?));
        let logical = self.number()?;
        let allocated = self.number()?;
        let links = self.many(|packed| {
            let parent_id = packed.id()?;
            let length = packed.number()? as usize;
            let (name, rest) = packed.0.split_at_checked(length)?;
            packed.0 = rest;
            Some(OwnedLink {
                parent_id,
                name: name.to_vec(),
            })
        })?;
        let attribute_list = match self.bytes()? {
            [LIST_NONE] => None,
            [LIST_RESIDENT] => Some(AttributeList::Resident(self.many(Self::id)?)),
            _ => Some(AttributeList::NonResident {
                runs: Vec::new(),
                len: 0,
            }),
        };
        let parts = self.many(|packed| {
            Some(StreamPart {
                stream: packed.id()?,
                start: packed.number()?,
                end: packed.number()?,
                allocated: packed.number()?.checked_sub(1),
            })
        })?;
        Some(Piece {
            record: ParsedRecord {
                file_id,
                base_id,
                links,
                logical,
                allocated,
                modified,
                flags,
                attribute_list,
            },
            parts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 7 << 48 | 100;
    const EXTENSION: u64 = 2 << 48 | 30;

    fn piece(file_id: u64, base_id: Option<u64>, list: Option<AttributeList>) -> Piece {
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
                modified: Some(1_000_000_000),
                flags: Flags::HIDDEN | Flags::COMPRESSED,
                attribute_list: list,
            },
            parts: vec![StreamPart {
                stream: file_id.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                start: 0,
                end: 18,
                allocated: Some(73_728),
            }],
        }
    }

    fn base() -> Piece {
        piece(
            BASE,
            None,
            Some(AttributeList::Resident(vec![EXTENSION, BASE])),
        )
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
        let pieces = vec![base(), odd, extension()];
        let mut packed = Vec::new();
        for piece in &pieces {
            pack(piece, &mut packed);
        }
        assert_eq!(unpack(&packed), pieces);

        // Unpacked, a file with one extension takes some 500 bytes.
        let mut packed = Vec::new();
        pack(&base(), &mut packed);
        pack(&extension(), &mut packed);
        assert!(packed.len() < 200, "{} bytes", packed.len());
    }

    #[test]
    fn a_file_is_released_once_it_is_complete() {
        for pieces in [[base(), extension()], [extension(), base()]] {
            let mut groups = Groups::new(4096);
            assert_eq!(groups.add(&pieces[0]), None);
            let file = groups.add(&pieces[1]).unwrap();
            assert_eq!((file.file_id, file.links.len()), (BASE, 2));
            assert_eq!(file.allocated, 2 * 73_728);
            assert!(groups.waiting.is_empty());
            assert_eq!(groups.into_rest().count(), 0);
        }
    }

    #[test]
    fn a_file_whose_list_names_only_itself_does_not_wait() {
        let mut groups = Groups::new(4096);
        let list = AttributeList::Resident(vec![BASE]);
        assert!(groups.add(&piece(BASE, None, Some(list))).is_some());
    }

    #[test]
    fn what_does_not_fit_is_left_for_the_end() {
        let mut groups = Groups::new(4096);
        let mut other = extension();
        other.record.file_id += 1 << 48;
        assert_eq!(groups.add(&base()), None);
        assert_eq!(groups.add(&other), None);
        let rest: Vec<_> = groups.into_rest().collect();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].0, BASE);
        assert_eq!(unpack(&rest[0].1), [base(), other]);
    }

    #[test]
    fn a_name_that_comes_twice_is_not_two_names() {
        let mut twin = extension();
        twin.record.links = base().record.links;
        assert_eq!(assemble(base(), vec![twin], None, 4096), None);
        assert!(assemble(base(), vec![extension()], None, 4096).is_some());
    }

    #[test]
    fn a_list_that_names_the_base_with_another_sequence_is_not_its_own() {
        assert_eq!(
            listed_extensions(BASE, &[EXTENSION, BASE]),
            Some(vec![EXTENSION])
        );
        assert_eq!(
            listed_extensions(BASE, &[EXTENSION, BASE + (1 << 48)]),
            None
        );
    }
}
