//! Composes valid MFT records, byte by byte, from the on-disk layout.

pub const STANDARD_INFORMATION: u32 = 0x10;
pub const ATTRIBUTE_LIST: u32 = 0x20;
pub const FILE_NAME: u32 = 0x30;
pub const DATA: u32 = 0x80;
pub const INDEX_ALLOCATION: u32 = 0xA0;
pub const BITMAP: u32 = 0xB0;
pub const REPARSE_POINT: u32 = 0xC0;

pub const COMPRESSED: u16 = 0x0001;
pub const SPARSE: u16 = 0x8000;

pub const POSIX: u8 = 0;
pub const WIN32: u8 = 1;
pub const DOS: u8 = 2;
pub const WIN32_AND_DOS: u8 = 3;

/// The update sequence number every built record uses.
const USN: u16 = 0x0007;
const FIRST_ATTRIBUTE: usize = 0x48;

pub fn reference(number: u64, sequence: u16) -> u64 {
    number | u64::from(sequence) << 48
}

pub fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

pub fn put16(buf: &mut [u8], at: usize, value: u16) {
    buf[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

pub fn put32(buf: &mut [u8], at: usize, value: u32) {
    buf[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

pub fn put64(buf: &mut [u8], at: usize, value: u64) {
    buf[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// Encodes runs given as (cluster number, or `None` if sparse, and length).
pub fn encode_runs(runs: &[(Option<u64>, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut previous = 0i64;
    for &(lcn, clusters) in runs {
        let length = clusters.to_le_bytes();
        // Lengths are signed on disk: the top bit of the last byte stays clear.
        let length_size = (72 - clusters.leading_zeros() as usize) / 8;
        let delta = lcn.map(|lcn| {
            let delta = lcn as i64 - previous;
            previous = lcn as i64;
            delta
        });
        let offset_size = delta.map_or(0, |delta| {
            (1..8)
                .find(|&n| {
                    let shift = 64 - 8 * n;
                    delta << shift >> shift == delta
                })
                .unwrap_or(8)
        });
        out.push((offset_size << 4 | length_size) as u8);
        out.extend_from_slice(&length[..length_size]);
        if let Some(delta) = delta {
            out.extend_from_slice(&delta.to_le_bytes()[..offset_size]);
        }
    }
    out.push(0);
    out
}

/// The fields of a non-resident attribute.
#[derive(Clone, Default)]
pub struct NonResident {
    pub start_vcn: u64,
    pub last_vcn: u64,
    pub flags: u16,
    pub allocated: u64,
    pub real: u64,
    /// Written only for compressed and sparse attributes, as on disk.
    pub compressed: u64,
    pub runs: Vec<u8>,
}

impl NonResident {
    /// A compressed or sparse stream of `clusters` clusters of which only the
    /// first `mapped` take space on the disk.
    pub fn with_holes(flags: u16, clusters: u64, mapped: u64, real: u64) -> Self {
        let mut runs = Vec::new();
        if mapped > 0 {
            // Away from the clusters of `plain`, so that two streams never share any.
            runs.push((Some(200), mapped));
        }
        runs.push((None, clusters - mapped));
        Self {
            flags,
            compressed: mapped * 4096,
            runs: encode_runs(&runs),
            ..Self::plain(clusters, real)
        }
    }

    /// One contiguous extent of `clusters` clusters of 4 KB holding `real` bytes.
    pub fn plain(clusters: u64, real: u64) -> Self {
        Self {
            last_vcn: clusters.wrapping_sub(1),
            allocated: clusters * 4096,
            real,
            runs: encode_runs(&[(Some(100), clusters)]),
            ..Self::default()
        }
    }
}

pub struct RecordBuilder {
    size: usize,
    sequence: u16,
    flags: u16,
    base: u64,
    attributes: Vec<u8>,
    instance: u16,
}

impl RecordBuilder {
    pub fn new() -> Self {
        Self::with_size(1024)
    }

    pub fn with_size(size: usize) -> Self {
        Self {
            size,
            sequence: 1,
            flags: 1,
            base: 0,
            attributes: Vec::new(),
            instance: 0,
        }
    }

    pub fn sequence(mut self, sequence: u16) -> Self {
        self.sequence = sequence;
        self
    }

    pub fn directory(mut self) -> Self {
        self.flags |= 2;
        self
    }

    pub fn unused(mut self) -> Self {
        self.flags &= !1;
        self
    }

    /// The number that the attributes added from here on carry, by which an
    /// attribute list tells them apart.
    #[allow(dead_code)] // Only the layout tests tell attributes apart.
    pub fn instance(mut self, instance: u16) -> Self {
        self.instance = instance;
        self
    }

    pub fn base(mut self, reference: u64) -> Self {
        self.base = reference;
        self
    }

    /// Lays out an attribute as NTFS does: fixed header, name, then the value or
    /// the run list, each on 8 bytes. `fields` is the header from offset 0x10.
    fn attribute(
        mut self,
        kind: u32,
        name: &str,
        non_resident: bool,
        flags: u16,
        fields: &[u8],
        payload: &[u8],
    ) -> Self {
        let name = utf16(name);
        let mut attribute = vec![0; 0x10];
        put32(&mut attribute, 0, kind);
        attribute[8] = u8::from(non_resident);
        attribute[9] = name.len() as u8;
        put16(&mut attribute, 0x0C, flags);
        put16(&mut attribute, 0x0E, self.instance);
        attribute.extend_from_slice(fields);
        let name_offset = attribute.len();
        put16(&mut attribute, 0x0A, name_offset as u16);
        attribute.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
        attribute.resize(attribute.len().next_multiple_of(8), 0);
        let payload_offset = attribute.len() as u16;
        let offset_field = if non_resident { 0x20 } else { 0x14 };
        put16(&mut attribute, offset_field, payload_offset);
        attribute.extend_from_slice(payload);
        attribute.resize(attribute.len().next_multiple_of(8), 0);
        let length = attribute.len() as u32;
        put32(&mut attribute, 4, length);
        self.attributes.extend(attribute);
        self
    }

    pub fn resident(self, kind: u32, name: &str, value: &[u8]) -> Self {
        let mut fields = [0; 8];
        put32(&mut fields, 0, value.len() as u32);
        self.attribute(kind, name, false, 0, &fields, value)
    }

    pub fn non_resident(self, kind: u32, name: &str, attribute: NonResident) -> Self {
        // Only the first part of a compressed or sparse attribute has the field
        // for the size it takes.
        let extended = attribute.flags & (COMPRESSED | SPARSE) != 0 && attribute.start_vcn == 0;
        let header = if extended { 0x48 } else { 0x40 };
        let mut fields = vec![0; header - 0x10];
        put64(&mut fields, 0, attribute.start_vcn);
        put64(&mut fields, 0x08, attribute.last_vcn);
        put16(&mut fields, 0x12, if extended { 4 } else { 0 });
        put64(&mut fields, 0x18, attribute.allocated);
        put64(&mut fields, 0x20, attribute.real);
        put64(&mut fields, 0x28, attribute.real);
        if extended {
            put64(&mut fields, 0x30, attribute.compressed);
        }
        self.attribute(kind, name, true, attribute.flags, &fields, &attribute.runs)
    }

    pub fn standard_information(self, modified: u64, file_attributes: u32) -> Self {
        let mut value = [0; 0x48];
        put64(&mut value, 0x00, 1);
        put64(&mut value, 0x08, modified);
        put64(&mut value, 0x10, 2);
        put64(&mut value, 0x18, 3);
        put32(&mut value, 0x20, file_attributes);
        self.resident(STANDARD_INFORMATION, "", &value)
    }

    pub fn file_name_units(
        self,
        parent: u64,
        name: &[u16],
        namespace: u8,
        file_attributes: u32,
        reparse_or_ea: u32,
    ) -> Self {
        let mut value = vec![0; 0x42];
        put64(&mut value, 0, parent);
        put32(&mut value, 0x38, file_attributes);
        put32(&mut value, 0x3C, reparse_or_ea);
        value[0x40] = name.len() as u8;
        value[0x41] = namespace;
        value.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
        self.resident(FILE_NAME, "", &value)
    }

    pub fn file_name(self, parent: u64, name: &str, namespace: u8) -> Self {
        self.file_name_units(parent, &utf16(name), namespace, 0, 0)
    }

    pub fn reparse_point(self, tag: u32) -> Self {
        let mut value = [0; 8];
        put32(&mut value, 0, tag);
        self.resident(REPARSE_POINT, "", &value)
    }

    pub fn build(self) -> Vec<u8> {
        let mut buf = vec![0; self.size];
        let sectors = self.size / 512;
        buf[..4].copy_from_slice(b"FILE");
        put16(&mut buf, 0x04, 0x30);
        put16(&mut buf, 0x06, sectors as u16 + 1);
        put16(&mut buf, 0x10, self.sequence);
        put16(&mut buf, 0x14, FIRST_ATTRIBUTE as u16);
        put16(&mut buf, 0x16, self.flags);
        put32(&mut buf, 0x1C, self.size as u32);
        put64(&mut buf, 0x20, self.base);
        let end = FIRST_ATTRIBUTE + self.attributes.len();
        buf[FIRST_ATTRIBUTE..end].copy_from_slice(&self.attributes);
        put32(&mut buf, end, u32::MAX);
        put32(&mut buf, 0x18, end as u32 + 8);
        put16(&mut buf, 0x30, USN);
        for sector in 1..=sectors {
            let tail = sector * 512 - 2;
            buf.copy_within(tail..tail + 2, 0x30 + 2 * sector);
            put16(&mut buf, tail, USN);
        }
        buf
    }
}
