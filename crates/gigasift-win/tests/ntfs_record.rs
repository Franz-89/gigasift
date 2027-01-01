#![cfg(windows)]

#[path = "support/record_builder.rs"]
mod record_builder;

use gigasift_core::change::OwnedLink;
use gigasift_core::record::Flags;
use gigasift_win::ntfs::record::{
    AttributeList, ParsedRecord, RecordError, Run, attribute_runs, decode_runs, parse_record,
};
use record_builder::*;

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
            mapped: 0,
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
    for flags in [0, SPARSE] {
        let mut continued = NonResident::plain(3, 10_000);
        continued.flags = flags;
        continued.start_vcn = 8;
        continued.last_vcn = 10;
        let record = parse(file().non_resident(DATA, "", continued).build(), 40);
        assert_eq!((record.logical, record.allocated), (0, 0));
    }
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
        let data = NonResident::with_holes(flags, 256, 16, 1_000_000);
        let record = parse(file().non_resident(DATA, "", data).build(), 40);
        assert_eq!((record.logical, record.allocated), (1_000_000, 65_536));
        assert_eq!(record.flags, expected);
    }
}

#[test]
fn compressed_alternate_stream_is_compressed() {
    let stream = NonResident::with_holes(COMPRESSED, 32, 4, 100_000);
    let buf = file()
        .non_resident(DATA, "", NonResident::plain(1, 100))
        .non_resident(DATA, "extra", stream)
        .build();
    let record = parse(buf, 40);
    assert_eq!((record.logical, record.allocated), (100, 20_480));
    assert_eq!(record.flags, Flags::COMPRESSED);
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
    let data = NonResident::with_holes(SPARSE, 98, 0, 400_000);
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
    // Junction, Win32 symbolic link, the symbolic link of the Linux subsystem, the link of
    // containers, and the two referrals of distributed file systems.
    for tag in [
        0xA000_0003,
        0xA000_000C,
        0xA000_001D,
        0xA000_0027,
        0x8000_000A,
        0x8000_0012,
    ] {
        let record = parse(file().reparse_point(tag).build(), 40);
        assert_eq!(record.flags, Flags::LINK, "tag {tag:#x}");
    }
}

/// A cloud file with these attributes, `ARCHIVE` and a reparse point among them.
fn cloud_file(attributes: u32, tag: u32) -> ParsedRecord {
    let record = RecordBuilder::new()
        .standard_information(FILETIME, 0x20 | REPARSE | attributes)
        .file_name(root(), "a.bin", WIN32)
        .reparse_point(tag);
    parse(record.build(), 40)
}

/// The tag stays on a file once it has been downloaded, so it takes more to say that the
/// content is away: what the index surely keeps is that it has holes, or is offline.
#[test]
fn a_cloud_placeholder_that_is_wholly_here_is_not_cloud() {
    const SPARSE_FILE: u32 = 0x200;
    const OFFLINE: u32 = 0x1000;
    for variant in 0..=0xF {
        let tag = 0x9000_001A | variant << 12;
        assert_eq!(cloud_file(0, tag).flags, Flags::default(), "tag {tag:#x}");
        for attributes in [SPARSE_FILE, OFFLINE, 0x0040_0000, SPARSE_FILE | OFFLINE] {
            let flags = cloud_file(attributes, tag).flags;
            assert_eq!(flags, Flags::CLOUD, "tag {tag:#x}, {attributes:#x}");
        }
    }
    // Neither holes nor the tag of another say anything by themselves.
    assert_eq!(cloud_file(SPARSE_FILE, 0x9001_001A).flags, Flags::default());
    let sparse = RecordBuilder::new()
        .standard_information(FILETIME, 0x20 | SPARSE_FILE)
        .file_name(root(), "a.bin", WIN32);
    assert_eq!(parse(sparse.build(), 40).flags, Flags::default());
    assert_eq!(cloud_file(OFFLINE, 0x9001_001A).flags, Flags::CLOUD);
}

/// What cannot be told from the index keeps the flag: whether a folder has all its entries,
/// and a record that has the reparse point without the attributes of the file.
#[test]
fn a_cloud_folder_and_a_record_without_attributes_stay_cloud() {
    let folder = RecordBuilder::new()
        .directory()
        .standard_information(FILETIME, REPARSE)
        .file_name(root(), "folder", WIN32)
        .reparse_point(0x9000_001A);
    assert_eq!(
        parse(folder.build(), 40).flags,
        Flags::DIRECTORY | Flags::CLOUD
    );
    let extension = RecordBuilder::new()
        .base(reference(40, 1))
        .reparse_point(0x9000_001A);
    assert_eq!(parse(extension.build(), 41).flags, Flags::CLOUD);
}

#[test]
fn what_says_that_reading_recalls_is_cloud() {
    // Others only say that reading the file, or opening it, brings it back.
    for recall in [0x0004_0000, 0x0040_0000] {
        for (attributes, flags) in [
            (recall, Flags::CLOUD),
            (recall | 0x2, Flags::CLOUD | Flags::HIDDEN),
        ] {
            let record = RecordBuilder::new()
                .standard_information(FILETIME, attributes)
                .file_name(root(), "file", WIN32)
                .reparse_point(0x9000_001C);
            assert_eq!(parse(record.build(), 40).flags, flags, "{attributes:#x}");
        }
    }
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
fn attribute_runs_trusts_the_sizes_of_bad_clusters_as_little_as_the_parser() {
    // No stated end and nothing allocated, but two clusters of runs.
    let stream = NonResident {
        runs: encode_runs(&[(None, 2)]),
        ..NonResident::default()
    };
    let record = file().non_resident(DATA, "$Bad", stream).build();
    for (number, accepted) in [(8, true), (40, false)] {
        let mut buf = record.clone();
        assert_eq!(parse_record(&mut buf, number).is_ok(), accepted, "{number}");
        // A record that was refused has had its fixup applied all the same.
        let extents = attribute_runs(&buf, number, DATA, "$Bad");
        assert_eq!(extents.is_ok(), accepted, "{number}");
    }
}

#[test]
fn a_record_has_one_unnamed_attribute_list() {
    let list = list_entry(DATA, 1);
    let mut non_resident = NonResident::plain(1, 32);
    non_resident.runs = encode_runs(&[(Some(5000), 1)]);
    let mut later_part = non_resident.clone();
    later_part.start_vcn = 1;
    later_part.last_vcn = 1;
    let cases = [
        ("named", file().resident(ATTRIBUTE_LIST, "x", &list)),
        (
            "named first",
            file()
                .resident(ATTRIBUTE_LIST, "x", &list)
                .resident(ATTRIBUTE_LIST, "", &list),
        ),
        (
            "twice",
            file()
                .resident(ATTRIBUTE_LIST, "", &list)
                .resident(ATTRIBUTE_LIST, "", &list),
        ),
        (
            "in two parts",
            file()
                .non_resident(ATTRIBUTE_LIST, "", non_resident)
                .non_resident(ATTRIBUTE_LIST, "", later_part.clone()),
        ),
        (
            "a later part alone",
            file().non_resident(ATTRIBUTE_LIST, "", later_part),
        ),
    ];
    for (what, record) in cases {
        assert_refused(record.build(), what);
    }
}

#[test]
fn bad_clusters_stream_is_not_counted() {
    let volume = 1 << 20;
    // `$Bad` as large as the volume, or one part of it.
    let stream = |start_vcn: u64, runs: &[(Option<u64>, u64)]| {
        let clusters: u64 = runs.iter().map(|run| run.1).sum();
        NonResident {
            start_vcn,
            last_vcn: start_vcn + clusters - 1,
            allocated: volume * 4096,
            real: volume * 4096,
            runs: encode_runs(runs),
            ..NonResident::default()
        }
    };
    let bad_clus = |bad: NonResident| {
        RecordBuilder::new()
            .file_name(root(), "$BadClus", WIN32_AND_DOS)
            .resident(DATA, "", &[])
            .non_resident(DATA, "$Bad", bad)
            .non_resident(DATA, "other", NonResident::plain(2, 5000))
            .build()
    };

    let healthy = bad_clus(stream(0, &[(None, volume)]));
    let mapped = [(None, 1000), (Some(1000), 3), (None, volume - 1003)];
    let damaged = bad_clus(stream(0, &mapped));
    let first_part = bad_clus(stream(0, &[(Some(7), 2), (None, 1022)]));
    for buf in [healthy.clone(), damaged, first_part] {
        let record = parse(buf, 8);
        assert_eq!((record.logical, record.allocated), (0, 8192));
    }

    let later_part = RecordBuilder::new()
        .base(reference(8, 8))
        .non_resident(DATA, "$Bad", stream(1024, &[(Some(2000), 1), (None, 100)]))
        .build();
    assert_eq!(parse(later_part, 900).allocated, 0);
    // The first part can be in an extension record too.
    let moved = RecordBuilder::new()
        .base(reference(8, 8))
        .non_resident(DATA, "$Bad", stream(0, &[(None, volume)]))
        .build();
    assert_eq!(parse(moved, 900).allocated, 0);

    // The sizes of the stream are never read, so they cannot refuse the record.
    let mut absurd = stream(0, &[(None, volume)]);
    absurd.allocated = u64::MAX;
    absurd.real = u64::MAX;
    assert_eq!(parse(bad_clus(absurd), 8).allocated, 8192);

    // Not even when the header states no last cluster.
    let unstated = |allocated, runs: &[u8]| {
        bad_clus(NonResident {
            allocated,
            runs: runs.to_vec(),
            ..NonResident::default()
        })
    };
    for allocated in [0, 4096, u64::MAX] {
        let buf = unstated(allocated, &[0x01, 0x02, 0x00]);
        assert_eq!(parse(buf, 8).allocated, 8192, "{allocated}");
    }
    assert_refused_as(unstated(0, &[0x01, 0x02, 0x00]), 40, "another file");
    // The runs still have to decode and to match a stated last cluster.
    assert_refused_as(unstated(0, &[0x01, 0x02].repeat(4)), 8, "no end marker");
    let mut short = stream(0, &[(None, volume)]);
    short.last_vcn -= 1;
    assert_refused_as(bad_clus(short), 8, "stated end");

    // Any other file keeps the size the attribute declares.
    assert_eq!(parse(healthy, 40).allocated, volume * 4096 + 8192);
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
    // The attribute list and the resident value cross the first sector ends.
    let value: Vec<u8> = (0..2800).map(|i| (i % 251) as u8).collect();
    let list: Vec<u8> = (0..30).flat_map(|i| list_entry(DATA, 1000 + i)).collect();
    let mut buf = RecordBuilder::with_size(4096)
        .resident(ATTRIBUTE_LIST, "", &list)
        .file_name(root(), "big", WIN32)
        .resident(DATA, "", &value)
        .build();
    // The words the update sequence array holds for the end of each block.
    let saved = buf[0x32..0x42].to_vec();
    let record = parse_record(&mut buf, 40).unwrap().unwrap();
    for (block, word) in saved.chunks(2).enumerate() {
        let tail = (block + 1) * 512 - 2;
        assert_eq!(&buf[tail..tail + 2], word, "block {block}");
    }
    assert_eq!(record.logical, 2800);
    assert_eq!(record.links, [link(root(), "big")]);
    assert_eq!(
        record.attribute_list,
        Some(AttributeList::Resident((1000..1030).collect()))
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

/// Offset of the first attribute of this type in a built record.
fn attribute_offset(buf: &[u8], kind: u32) -> usize {
    let mut at = 0x48;
    while u32::from_le_bytes(buf[at..at + 4].try_into().unwrap()) != kind {
        at += u32::from_le_bytes(buf[at + 4..at + 8].try_into().unwrap()) as usize;
    }
    at
}

fn assert_refused(buf: Vec<u8>, what: &str) {
    assert_refused_as(buf, 40, what);
}

fn assert_refused_as(mut buf: Vec<u8>, number: u64, what: &str) {
    assert_eq!(
        parse_record(&mut buf, number),
        Err(RecordError::BadAttribute),
        "{what}"
    );
}

#[test]
fn compressed_size_overlapping_the_name_or_runs_is_an_error() {
    // Flagged as compressed, but with the short header: no room for the size.
    for name in ["", "extra", "long stream name"] {
        let mut buf = file()
            .non_resident(DATA, name, NonResident::plain(1, 100))
            .build();
        let data = attribute_offset(&buf, DATA);
        put16(&mut buf, data + 0x0C, COMPRESSED);
        assert_refused(buf, name);
    }
}

#[test]
fn overlapping_parts_of_an_attribute_are_errors() {
    let non_resident = || {
        file()
            .non_resident(DATA, "extra", NonResident::plain(1, 100))
            .build()
    };
    let resident = || file().resident(DATA, "extra", &[1; 16]).build();
    // Offset of a field in the attribute and the value that damages it.
    let cases: [(&str, bool, usize, u16); 10] = [
        ("runs outside", true, 0x20, 0xFFFF),
        ("runs in the header", true, 0x20, 0x20),
        ("runs in the name", true, 0x20, 0x44),
        ("name in the header", true, 0x0A, 0x20),
        ("name over the runs", true, 0x0A, 0x48),
        ("name outside", true, 0x0A, 0xFFF0),
        ("value outside", false, 0x14, 0xFFFF),
        ("value in the header", false, 0x14, 0x08),
        ("value in the name", false, 0x14, 0x18),
        ("name in the header", false, 0x0A, 0x08),
    ];
    for (what, is_non_resident, field, value) in cases {
        let mut buf = if is_non_resident {
            non_resident()
        } else {
            resident()
        };
        let data = attribute_offset(&buf, DATA);
        put16(&mut buf, data + field, value);
        assert_refused(buf, what);
    }
}

#[test]
fn malformed_names_are_errors() {
    for name in ["", "other.txt\0.log", "a/b", "a\\b"] {
        for namespace in [POSIX, WIN32, DOS] {
            let buf = RecordBuilder::new()
                .file_name(root(), name, namespace)
                .build();
            assert_refused(buf, name);
        }
    }
    let buf = RecordBuilder::new()
        .directory()
        .file_name(root(), ".", WIN32_AND_DOS)
        .build();
    assert_eq!(parse(buf, 5).links, [link(root(), ".")]);
}

#[test]
fn repeated_attribute_is_an_error() {
    let data = || NonResident::plain(1, 100);
    let cases = [
        file()
            .non_resident(DATA, "", data())
            .non_resident(DATA, "", data()),
        file()
            .resident(DATA, "", b"a")
            .non_resident(DATA, "", data()),
        file()
            .non_resident(DATA, "a", data())
            .non_resident(DATA, "b", data())
            .non_resident(DATA, "a", data()),
        // Out of the order NTFS keeps, so that the two are apart.
        file()
            .resident(DATA, "", b"a")
            .non_resident(BITMAP, "", data())
            .resident(DATA, "", b"a"),
        file().standard_information(FILETIME, 0),
    ];
    for (case, builder) in cases.into_iter().enumerate() {
        assert_refused(builder.build(), &format!("case {case}"));
    }
}

#[test]
fn distinct_streams_and_later_parts_are_not_repeats() {
    let mut later = NonResident::plain(2, 100);
    later.start_vcn = 1;
    later.last_vcn = 2;
    let buf = file()
        .file_name(root(), "second", WIN32)
        .non_resident(DATA, "", NonResident::plain(1, 100))
        .non_resident(DATA, "", later)
        .non_resident(DATA, "a", NonResident::plain(1, 100))
        .non_resident(DATA, "A", NonResident::plain(1, 100))
        .non_resident(INDEX_ALLOCATION, "a", NonResident::plain(1, 100))
        .build();
    let record = parse(buf, 40);
    assert_eq!((record.logical, record.allocated), (100, 16_384));
    assert_eq!(record.links.len(), 2);
}

#[test]
fn runs_must_cover_the_stated_clusters() {
    let with = |start_vcn, last_vcn, runs: &[u8]| {
        let mut data = NonResident::plain(4, 100);
        data.start_vcn = start_vcn;
        data.last_vcn = last_vcn;
        data.runs = runs.to_vec();
        file().non_resident(DATA, "", data).build()
    };
    let four = encode_runs(&[(Some(100), 4)]);
    for (start, last) in [(0, 2), (0, 4), (0, u64::MAX), (2, 3), (9, 0)] {
        assert_refused(with(start, last, &four), &format!("{start}..={last}"));
    }
    // No end marker before the attribute ends.
    assert_refused(
        with(0, 3, &[0x11, 0x04, 0x64, 0x11, 0x01, 0x01, 0x11, 0x01]),
        "end",
    );
    // An empty stream states the cluster before the first, or zero.
    for last in [u64::MAX, 0] {
        let record = parse(with(0, last, &[0]), 40);
        assert_eq!(record.logical, 100);
    }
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
fn a_last_cluster_of_zero_in_the_first_part_states_nothing() {
    let mut data = NonResident::plain(2, 5000);
    data.last_vcn = 0;
    data.runs = vec![0x11, 0x02, 0x64, 0x00];
    let record = parse(file().non_resident(DATA, "", data).build(), 40);
    assert_eq!((record.logical, record.allocated), (5000, 8192));
}

#[test]
fn runs_without_a_stated_end_fit_in_the_allocated_size() {
    let list = |runs: &[u8]| {
        let mut list = NonResident::plain(1, 100);
        list.last_vcn = 0;
        list.runs = runs.to_vec();
        file().non_resident(ATTRIBUTE_LIST, "", list).build()
    };
    // 4096 bytes are at most 8 clusters, of 512 bytes each.
    for clusters in [2, 8] {
        let record = parse(list(&[0x11, clusters, 0x64, 0x00]), 40);
        assert_eq!(record.allocated, 4096, "{clusters}");
    }
    assert_refused(list(&[0x11, 9, 0x64, 0x00]), "one too many");
    assert_refused(list(&[0x14, 0, 0, 0, 1, 0x64, 0x00]), "16 million");
    // Holes take up the span too.
    assert_refused(list(&[0x01, 8, 0x11, 1, 0x64, 0x00]), "after a hole");
}

#[test]
fn zero_length_holes_are_skipped() {
    let bytes = [0x01, 0x00, 0x11, 0x02, 0x64, 0x00];
    assert_eq!(
        decode_runs(&bytes),
        Ok(vec![Run {
            lcn: Some(100),
            clusters: 2
        }])
    );

    let mut data = NonResident::plain(2, 5000);
    data.flags = SPARSE;
    data.compressed = 8192;
    data.runs = bytes.to_vec();
    let record = parse(file().non_resident(DATA, "", data).build(), 40);
    assert_eq!((record.logical, record.allocated), (5000, 8192));
}

#[test]
fn broken_runs_are_errors() {
    let cases: [&[u8]; 10] = [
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
        // Negative length.
        &[0x11, 0x80, 0x01, 0x00],
        // The run ends past the largest cluster number.
        &[
            0x81, 0x02, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0x00,
        ],
        // The runs together cover more clusters than a stream can have.
        &[
            0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0x01, 0x01, 0x00,
        ],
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
