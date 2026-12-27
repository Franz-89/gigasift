#![cfg(windows)]

#[path = "support/record_builder.rs"]
mod record_builder;

use record_builder::*;
use unhoard_core::change::OwnedLink;
use unhoard_core::record::Flags;
use unhoard_win::ntfs::record::{
    AttributeList, ParsedRecord, RecordError, Run, decode_runs, parse_record,
};

/// 2001-09-09T01:46:40Z as a FILETIME.
const FILETIME: u64 = (1_000_000_000 + 11_644_473_600) * 10_000_000;
const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;
const REPARSE: u32 = 0x400;

fn parse(mut buf: Vec<u8>, number: u64) -> ParsedRecord {
    parse_record(&mut buf, number)
        .expect("valid record")
        .expect("record in use")
}

fn link(parent_id: u64, name: &str) -> OwnedLink {
    OwnedLink {
        parent_id,
        name: name.as_bytes().to_vec(),
    }
}

fn root() -> u64 {
    reference(5, 5)
}

fn file() -> RecordBuilder {
    RecordBuilder::new()
        .standard_information(FILETIME, 0x20)
        .file_name(root(), "a.bin", WIN32)
}

#[test]
fn resident_file() {
    let record = parse(file().sequence(3).resident(DATA, "", &[7; 100]).build(), 40);
    assert_eq!(
        record,
        ParsedRecord {
            file_id: reference(40, 3),
            base_id: None,
            links: vec![link(root(), "a.bin")],
            logical: 100,
            allocated: 0,
            modified: Some(1_000_000_000),
            flags: Flags::default(),
            attribute_list: None,
        }
    );
}

#[test]
fn non_resident_file() {
    let record = parse(
        file()
            .non_resident(DATA, "", NonResident::plain(3, 10_000))
            .build(),
        40,
    );
    assert_eq!((record.logical, record.allocated), (10_000, 12_288));
}

#[test]
fn continued_attribute_adds_nothing() {
    let mut continued = NonResident::plain(3, 10_000);
    continued.start_vcn = 8;
    continued.last_vcn = 10;
    let record = parse(file().non_resident(DATA, "", continued).build(), 40);
    assert_eq!((record.logical, record.allocated), (0, 0));
}

#[test]
fn directory_with_index_allocation() {
    let buf = RecordBuilder::new()
        .directory()
        .standard_information(FILETIME, 0)
        .file_name(root(), "folder", WIN32_AND_DOS)
        .non_resident(INDEX_ALLOCATION, "$I30", NonResident::plain(2, 8192))
        .non_resident(BITMAP, "$I30", NonResident::plain(1, 8))
        .build();
    let record = parse(buf, 40);
    assert_eq!(record.flags, Flags::DIRECTORY);
    assert_eq!((record.logical, record.allocated), (0, 12_288));
    assert_eq!(record.links, [link(root(), "folder")]);
}

#[test]
fn dos_name_is_ignored() {
    let buf = RecordBuilder::new()
        .file_name(root(), "LONGNA~1.TXT", DOS)
        .file_name(root(), "long name.txt", WIN32)
        .build();
    assert_eq!(parse(buf, 40).links, [link(root(), "long name.txt")]);
}

#[test]
fn two_hard_links_give_two_links() {
    let other = reference(77, 2);
    let buf = RecordBuilder::new()
        .file_name(root(), "one", WIN32)
        .file_name(other, "two", POSIX)
        .resident(DATA, "", b"abc")
        .build();
    let record = parse(buf, 40);
    assert_eq!(record.links, [link(root(), "one"), link(other, "two")]);
    assert_eq!(record.logical, 3);
}

#[test]
fn sparse_and_compressed_use_compressed_size() {
    for (flags, expected) in [(SPARSE, Flags::default()), (COMPRESSED, Flags::COMPRESSED)] {
        let mut data = NonResident::plain(256, 1_000_000);
        data.flags = flags;
        data.compressed = 65_536;
        let record = parse(file().non_resident(DATA, "", data).build(), 40);
        assert_eq!((record.logical, record.allocated), (1_000_000, 65_536));
        assert_eq!(record.flags, expected);
    }
}

#[test]
fn alternate_stream_adds_allocated_not_logical() {
    let buf = file()
        .non_resident(DATA, "", NonResident::plain(1, 100))
        .non_resident(DATA, "extra", NonResident::plain(2, 5000))
        .resident(DATA, "small", &[1; 16])
        .build();
    let record = parse(buf, 40);
    assert_eq!((record.logical, record.allocated), (100, 12_288));
}

#[test]
fn program_compressed_file_is_not_a_link() {
    let mut data = NonResident::plain(100, 400_000);
    data.flags = SPARSE;
    data.compressed = 0;
    let buf = file()
        .non_resident(DATA, "", data)
        .non_resident(DATA, "WofCompressedData", NonResident::plain(20, 80_000))
        .reparse_point(0x8000_0017)
        .build();
    let record = parse(buf, 40);
    assert_eq!((record.logical, record.allocated), (400_000, 81_920));
    assert_eq!(record.flags, Flags::COMPRESSED);
}

#[test]
fn junction_and_symlink_are_links() {
    for tag in [0xA000_0003, 0xA000_000C] {
        let record = parse(file().reparse_point(tag).build(), 40);
        assert_eq!(record.flags, Flags::LINK, "tag {tag:#x}");
    }
}

#[test]
fn cloud_placeholder_is_cloud() {
    for variant in 0..=0xF {
        let tag = 0x9000_001A | variant << 12;
        let record = parse(file().reparse_point(tag).build(), 40);
        assert_eq!(record.flags, Flags::CLOUD, "tag {tag:#x}");
    }
    let record = parse(file().reparse_point(0x9001_001A).build(), 40);
    assert_eq!(record.flags, Flags::default());
}

#[test]
fn file_name_gives_the_reparse_tag_when_the_attribute_does_not() {
    let name = utf16("link");
    let buf = RecordBuilder::new()
        .file_name_units(root(), &name, WIN32, REPARSE, 0xA000_000C)
        .non_resident(REPARSE_POINT, "", NonResident::plain(1, 100))
        .build();
    let record = parse(buf, 40);
    assert_eq!(record.flags, Flags::LINK);
    assert_eq!(record.allocated, 4096);
}

#[test]
fn extended_attribute_size_is_not_a_reparse_tag() {
    let buf = RecordBuilder::new()
        .file_name_units(root(), &utf16("ea"), WIN32, 0x20, 0xA000_000C)
        .build();
    assert_eq!(parse(buf, 40).flags, Flags::default());
}

#[test]
fn resident_reparse_tag_wins_over_the_file_name() {
    let buf = RecordBuilder::new()
        .file_name_units(root(), &utf16("x"), WIN32, REPARSE, 0xA000_000C)
        .reparse_point(0x8000_0017)
        .build();
    assert_eq!(parse(buf, 40).flags, Flags::COMPRESSED);
}

#[test]
fn hidden_and_system_come_from_standard_information() {
    let buf = RecordBuilder::new()
        .standard_information(FILETIME, HIDDEN | SYSTEM)
        .file_name(root(), "pagefile.sys", WIN32)
        .build();
    assert_eq!(parse(buf, 40).flags, Flags::HIDDEN | Flags::SYSTEM);
}

#[test]
fn metadata_records_are_system_except_the_root() {
    for number in 0..16 {
        let expected = if number == 5 {
            Flags::default()
        } else {
            Flags::SYSTEM
        };
        assert_eq!(parse(file().build(), number).flags, expected, "{number}");
    }
    assert_eq!(parse(file().build(), 16).flags, Flags::default());

    // Windows marks the root hidden and system; it is neither for the user.
    let buf = RecordBuilder::new()
        .directory()
        .standard_information(FILETIME, HIDDEN | SYSTEM)
        .build();
    assert_eq!(parse(buf, 5).flags, Flags::DIRECTORY);

    let extension = RecordBuilder::new().base(reference(0, 1)).build();
    assert_eq!(parse(extension, 900).flags, Flags::SYSTEM);
}

#[test]
fn modified_time_never_overflows() {
    for (filetime, unix) in [
        (0, -11_644_473_600),
        (116_444_736_000_000_000, 0),
        (u64::MAX, 1_833_029_933_770),
    ] {
        let buf = RecordBuilder::new()
            .standard_information(filetime, 0)
            .build();
        assert_eq!(parse(buf, 40).modified, Some(unix), "{filetime}");
    }
    assert_eq!(parse(RecordBuilder::new().build(), 40).modified, None);
}

#[test]
fn names_keep_unpaired_surrogates() {
    let units = [0x0061, 0xD800, 0x0062, 0xDC00, 0xD800];
    let buf = RecordBuilder::new()
        .file_name_units(root(), &units, WIN32, 0, 0)
        .build();
    assert_eq!(
        parse(buf, 40).links[0].name,
        b"a\xED\xA0\x80b\xED\xB0\x80\xED\xA0\x80"
    );
}

#[test]
fn names_join_surrogate_pairs() {
    let buf = RecordBuilder::new()
        .file_name(root(), "è€😀", WIN32)
        .build();
    assert_eq!(parse(buf, 40).links[0].name, "è€😀".as_bytes());
}

#[test]
fn extension_record_has_base_id() {
    let base = reference(40, 3);
    let mut data = NonResident::plain(4, 16_000);
    data.start_vcn = 0;
    let buf = RecordBuilder::new()
        .base(base)
        .non_resident(DATA, "", data)
        .build();
    let record = parse(buf, 900);
    assert_eq!(record.base_id, Some(base));
    assert_eq!(record.file_id, reference(900, 1));
    assert!(record.links.is_empty());
    assert_eq!((record.logical, record.allocated), (16_000, 16_384));
}

fn list_entry(kind: u32, reference: u64) -> Vec<u8> {
    let mut entry = vec![0; 0x20];
    put32(&mut entry, 0, kind);
    put16(&mut entry, 4, 0x20);
    entry[7] = 0x1A;
    put64(&mut entry, 0x10, reference);
    entry
}

#[test]
fn attribute_list_is_returned() {
    let (own, other) = (reference(40, 1), reference(900, 2));
    let list = [
        list_entry(STANDARD_INFORMATION, own),
        list_entry(FILE_NAME, own),
        list_entry(DATA, other),
    ]
    .concat();
    let record = parse(file().resident(ATTRIBUTE_LIST, "", &list).build(), 40);
    assert_eq!(
        record.attribute_list,
        Some(AttributeList::Resident(vec![own, other]))
    );

    let mut non_resident = NonResident::plain(1, 320);
    non_resident.runs = encode_runs(&[(Some(5000), 1)]);
    let buf = file()
        .non_resident(ATTRIBUTE_LIST, "", non_resident)
        .build();
    let record = parse(buf, 40);
    assert_eq!(
        record.attribute_list,
        Some(AttributeList::NonResident {
            runs: vec![Run {
                lcn: Some(5000),
                clusters: 1
            }],
            len: 320
        })
    );
    assert_eq!(record.allocated, 4096);
}

#[test]
fn broken_attribute_list_is_an_error() {
    for length in [0, 8, 0x40] {
        let mut list = list_entry(DATA, 1);
        put16(&mut list, 4, length);
        let mut buf = file().resident(ATTRIBUTE_LIST, "", &list).build();
        assert_eq!(parse_record(&mut buf, 40), Err(RecordError::BadAttribute));
    }
}

#[test]
fn bad_clusters_stream_is_not_counted() {
    let volume_clusters = 1 << 20;
    let stream = |runs: &[(Option<u64>, u64)]| NonResident {
        last_vcn: volume_clusters - 1,
        allocated: volume_clusters * 4096,
        real: volume_clusters * 4096,
        runs: encode_runs(runs),
        ..NonResident::default()
    };
    let bad_clus = |attribute: NonResident| {
        RecordBuilder::new()
            .file_name(root(), "$BadClus", WIN32_AND_DOS)
            .resident(DATA, "", &[])
            .non_resident(DATA, "$Bad", attribute)
            .build()
    };

    let healthy = parse(bad_clus(stream(&[(None, volume_clusters)])), 8);
    assert_eq!((healthy.logical, healthy.allocated), (0, 0));

    let damaged = [
        (None, 1000),
        (Some(1000), 3),
        (None, volume_clusters - 1003),
    ];
    assert_eq!(parse(bad_clus(stream(&damaged)), 8).allocated, 3 * 4096);

    let extension = RecordBuilder::new()
        .base(reference(8, 8))
        .non_resident(DATA, "$Bad", stream(&[(None, volume_clusters)]))
        .build();
    assert_eq!(parse(extension, 900).allocated, 0);

    // Any other file keeps the size the attribute declares.
    let other = parse(bad_clus(stream(&[(None, volume_clusters)])), 40);
    assert_eq!(other.allocated, volume_clusters * 4096);
}

#[test]
fn unused_record_is_none() {
    let mut buf = file().unused().build();
    assert_eq!(parse_record(&mut buf, 40), Ok(None));
    assert_eq!(parse_record(&mut vec![0; 1024], 40), Ok(None));
}

#[test]
fn wrong_signature_is_an_error() {
    let mut buf = file().build();
    buf[..4].copy_from_slice(b"BAAD");
    assert_eq!(parse_record(&mut buf, 40), Err(RecordError::BadSignature));
    assert_eq!(
        parse_record(&mut [1, 2], 40),
        Err(RecordError::BadSignature)
    );
}

#[test]
fn wrong_fixup_is_an_error() {
    for tail in [510, 1022] {
        let mut buf = file().build();
        buf[tail] ^= 1;
        assert_eq!(parse_record(&mut buf, 40), Err(RecordError::BadFixup));
    }
    // An array that does not cover the whole record.
    let mut buf = file().build();
    put16(&mut buf, 0x06, 2);
    assert_eq!(parse_record(&mut buf, 40), Err(RecordError::BadFixup));
}

#[test]
fn four_kilobyte_record() {
    // The resident value crosses the first three sector ends.
    let value: Vec<u8> = (0..2000).map(|i| i as u8).collect();
    let list: Vec<u8> = (0..40).flat_map(|i| list_entry(DATA, 1000 + i)).collect();
    let buf = RecordBuilder::with_size(4096)
        .resident(ATTRIBUTE_LIST, "", &list)
        .file_name(root(), "big", WIN32)
        .resident(DATA, "", &value)
        .build();
    let record = parse(buf, 40);
    assert_eq!(record.logical, 2000);
    assert_eq!(record.links, [link(root(), "big")]);
    // These references sit across sector ends, so they prove the bytes were restored.
    assert_eq!(
        record.attribute_list,
        Some(AttributeList::Resident((1000..1040).collect()))
    );
}

#[test]
fn broken_attributes_are_errors() {
    let cases: [fn(&mut [u8]); 6] = [
        // First attribute outside the record.
        |buf| put16(buf, 0x14, 2000),
        // Used size larger than the record.
        |buf| put32(buf, 0x18, 4096),
        // Zero length, which would not advance.
        |buf| put32(buf, 0x48 + 4, 0),
        // Length past the used size.
        |buf| put32(buf, 0x48 + 4, 0x1000),
        // Resident value past the attribute.
        |buf| put32(buf, 0x48 + 0x10, 0x1000),
        // No end marker inside the used size.
        |buf| put32(buf, 0x18, 0x50),
    ];
    for (case, damage) in cases.into_iter().enumerate() {
        let mut buf = file().build();
        damage(&mut buf);
        assert_eq!(
            parse_record(&mut buf, 40),
            Err(RecordError::BadAttribute),
            "case {case}"
        );
    }
}

#[test]
fn impossible_size_is_an_error() {
    let mut data = NonResident::plain(1, 100);
    data.allocated = u64::MAX;
    let mut buf = file().non_resident(DATA, "", data).build();
    assert_eq!(parse_record(&mut buf, 40), Err(RecordError::BadAttribute));
}

#[test]
fn compressed_size_overlapping_the_runs_is_an_error() {
    // Flagged as compressed, but with the short header: no room for the size.
    let mut buf = file()
        .non_resident(DATA, "long stream name", NonResident::plain(1, 100))
        .build();
    let data = buf.windows(4).position(|w| w == [0x80, 0, 0, 0]).unwrap();
    put16(&mut buf, data + 0x0C, COMPRESSED);
    assert_eq!(parse_record(&mut buf, 40), Err(RecordError::BadAttribute));
}

#[test]
fn negative_run_offsets_decode() {
    // 16 clusters at 0x1000, 8 at 0x1000 - 0x100, a hole, 4 at 0x0F00 + 0x10.
    let bytes = [
        0x21, 0x10, 0x00, 0x10, 0x21, 0x08, 0x00, 0xFF, 0x01, 0x20, 0x11, 0x04, 0x10, 0x00,
    ];
    let run = |lcn, clusters| Run { lcn, clusters };
    assert_eq!(
        decode_runs(&bytes),
        Ok(vec![
            run(Some(0x1000), 16),
            run(Some(0x0F00), 8),
            run(None, 32),
            run(Some(0x0F10), 4),
        ])
    );
}

#[test]
fn broken_runs_are_errors() {
    let cases: [&[u8]; 7] = [
        // No end marker.
        &[0x11, 0x01, 0x01],
        &[],
        // Truncated offset.
        &[0x21, 0x01, 0x01],
        // No length field.
        &[0x10, 0x01, 0x00],
        // Field wider than 64 bits.
        &[0x19, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0x00],
        // Cluster before the start of the volume.
        &[0x11, 0x01, 0xFF, 0x00],
        // Empty run.
        &[0x11, 0x00, 0x01, 0x00],
    ];
    for bytes in cases {
        assert_eq!(
            decode_runs(bytes),
            Err(RecordError::BadAttribute),
            "{bytes:?}"
        );
    }
}

/// xorshift64: repeatable without a dependency.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}

#[test]
fn random_and_mutated_buffers_never_panic() {
    let list = list_entry(DATA, 9);
    let mut compressed = NonResident::plain(16, 60_000);
    compressed.flags = COMPRESSED;
    let samples = [
        file()
            .resident(ATTRIBUTE_LIST, "", &list)
            .non_resident(DATA, "", compressed.clone())
            .reparse_point(0xA000_000C)
            .build(),
        file()
            .non_resident(ATTRIBUTE_LIST, "", NonResident::plain(2, 64))
            .non_resident(DATA, "$Bad", NonResident::plain(2, 64))
            .build(),
        RecordBuilder::with_size(4096)
            .standard_information(FILETIME, 0)
            .file_name(root(), "name", WIN32)
            .non_resident(DATA, "s", compressed)
            .build(),
    ];
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let (mut parsed, mut refused) = (0, 0);
    for case in 0..200_000 {
        let mut buf = if case % 8 == 0 {
            let size = [0, 3, 24, 512, 700, 1024, 4096][random.below(7)];
            let mut buf: Vec<u8> = (0..size).map(|_| random.next() as u8).collect();
            // Half of them get past the signature.
            if size >= 4 && case % 16 == 0 {
                buf[..4].copy_from_slice(b"FILE");
            }
            buf
        } else {
            let mut buf = samples[random.below(samples.len())].clone();
            for _ in 0..=random.below(8) {
                // Mostly where the attributes are.
                let span = if random.below(4) == 0 { buf.len() } else { 512 };
                let at = random.below(span);
                buf[at] = match random.below(4) {
                    0 => 0,
                    1 => 0xFF,
                    2 => buf[at].wrapping_add(1),
                    _ => random.next() as u8,
                };
            }
            buf
        };
        let _ = decode_runs(&buf[buf.len().min(random.below(600))..]);
        let number = [0, 8, 40][random.below(3)];
        match parse_record(&mut buf, number) {
            Ok(_) => parsed += 1,
            Err(_) => refused += 1,
        }
    }
    // Both paths must be exercised, or the mutations test nothing.
    assert!(parsed > 20_000 && refused > 20_000, "{parsed} {refused}");
}
