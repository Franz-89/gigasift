//! The exact bytes of every header an archive of ours holds, worked out from
//! what was surveyed and read, so that no byte of them goes unchecked.

use crate::survey::Entry;
use crate::write::Record;

/// Made on "Unix", which fixes what the attributes mean on every system.
const UNIX: u16 = 3;
const FILE_ATTRIBUTES: u32 = 0o100_644 << 16;
const DIRECTORY_ATTRIBUTES: u32 = 0o040_755 << 16;
/// The general purpose bit saying that the name is UTF-8.
const UTF8: u16 = 1 << 11;
const WIDE: u32 = u32::MAX;

/// Little-endian fields, one after the other.
#[derive(Default)]
struct Bytes(Vec<u8>);

impl Bytes {
    fn short(mut self, value: u16) -> Self {
        self.0.extend(value.to_le_bytes());
        self
    }

    fn long(mut self, value: u32) -> Self {
        self.0.extend(value.to_le_bytes());
        self
    }

    fn wide(mut self, value: u64) -> Self {
        self.0.extend(value.to_le_bytes());
        self
    }

    fn raw(mut self, value: &[u8]) -> Self {
        self.0.extend_from_slice(value);
        self
    }
}

/// Everything known about one entry of the archive.
pub(crate) struct Expected<'a> {
    pub(crate) entry: &'a Entry,
    pub(crate) record: &'a Record,
    pub(crate) compressed: u64,
}

impl Expected<'_> {
    /// The header in front of the data. Tools that read an archive as a stream go
    /// by these alone.
    pub(crate) fn local_header(&self) -> Vec<u8> {
        let name = self.entry.archive_name().as_bytes();
        let extra = self.extra_fields(None);
        let header = Bytes::default().raw(b"PK\x03\x04").short(self.version());
        self.common(header)
            .short(length(name))
            .short(length(&extra))
            .raw(name)
            .raw(&extra)
            .0
    }

    /// The entry's record in the central directory, `offset` being where its
    /// local header starts.
    pub(crate) fn central_header(&self, offset: u64) -> Vec<u8> {
        let name = self.entry.archive_name().as_bytes();
        let extra = self.extra_fields(Some(offset));
        let attributes = if self.entry.is_dir() {
            DIRECTORY_ATTRIBUTES
        } else {
            FILE_ATTRIBUTES
        };
        let header = Bytes::default()
            .raw(b"PK\x01\x02")
            .short(UNIX << 8 | self.version())
            .short(self.version());
        self.common(header)
            .short(length(name))
            .short(length(&extra))
            // No comment, first disk, no internal attributes.
            .short(0)
            .short(0)
            .short(0)
            .long(attributes)
            .long(offset.min(u64::from(WIDE)) as u32)
            .raw(name)
            .raw(&extra)
            .0
    }

    /// The version needed to read the entry.
    pub(crate) fn version(&self) -> u16 {
        if self.record.large { 45 } else { 20 }
    }

    /// The fields both headers share, from the flags to the sizes.
    fn common(&self, header: Bytes) -> Bytes {
        let utf8 = if self.entry.archive_name().is_ascii() {
            0
        } else {
            UTF8
        };
        // Folders are stored, files deflated.
        let method = if self.entry.is_dir() { 0 } else { 8 };
        let size = |size: u64| {
            if self.record.large {
                WIDE
            } else {
                size.min(u64::from(WIDE)) as u32
            }
        };
        header
            .short(utf8)
            .short(method)
            .short(self.record.stamps.local.timepart())
            .short(self.record.stamps.local.datepart())
            .long(self.record.crc)
            .long(size(self.compressed))
            .long(size(self.entry.size()))
    }

    /// The 64-bit values, if any, then the UTC time, if it has one.
    fn extra_fields(&self, offset: Option<u64>) -> Vec<u8> {
        let mut values = Bytes::default();
        if self.record.large {
            values = values.wide(self.entry.size()).wide(self.compressed);
        }
        if let Some(offset) = offset.filter(|&offset| offset >= u64::from(WIDE)) {
            values = values.wide(offset);
        }
        let mut extra = Bytes::default();
        if !values.0.is_empty() {
            extra = extra.short(1).short(length(&values.0)).raw(&values.0);
        }
        if let Some(unix) = self.record.stamps.unix {
            // A flag byte saying that only the modification time follows.
            extra = extra
                .short(0x5455)
                .short(5)
                .raw(&[1])
                .raw(&unix.to_le_bytes());
        }
        extra.0
    }
}

/// Names and extra fields are far below the limit: the survey sees to it.
fn length(field: &[u8]) -> u16 {
    u16::try_from(field.len()).unwrap_or(u16::MAX)
}

/// What follows the central directory, which starts at `start` and is `size` long.
pub(crate) fn end_records(entries: u64, start: u64, size: u64, version: u16) -> Vec<u8> {
    let mut end = Bytes::default();
    let zip64 = entries > u64::from(u16::MAX) || start.max(size) > u64::from(WIDE);
    if zip64 {
        end = end
            .raw(b"PK\x06\x06")
            // The length of the rest of this record.
            .wide(44)
            .short(version)
            .short(version)
            .long(0)
            .long(0)
            .wide(entries)
            .wide(entries)
            .wide(size)
            .wide(start)
            // The locator: where the record above is, on the only disk.
            .raw(b"PK\x06\x07")
            .long(0)
            .wide(start.saturating_add(size))
            .long(1);
    }
    let entries = entries.min(u64::from(u16::MAX)) as u16;
    let size = if zip64 { WIDE } else { size as u32 };
    end.raw(b"PK\x05\x06")
        .short(0)
        .short(0)
        .short(entries)
        .short(entries)
        .long(size)
        .long(start.min(u64::from(WIDE)) as u32)
        // No comment.
        .short(0)
        .0
}
