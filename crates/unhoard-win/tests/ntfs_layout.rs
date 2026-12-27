#![cfg(windows)]

// Only part of the builder is needed here.
#[allow(dead_code)]
#[path = "support/record_builder.rs"]
mod record_builder;

use std::io;
use std::sync::Mutex;
use std::time::Instant;

use record_builder::*;
use unhoard_core::scan::ScanError;
use unhoard_win::ntfs::layout::{
    BlockSource, Extent, Geometry, MftLayout, ReadChunk, load_layout, plan_reads,
};
use unhoard_win::ntfs::record::{Run, attribute_runs, parse_record};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;

/// A volume in memory that refuses what an unbuffered handle would refuse.
struct Disk {
    bytes: Vec<u8>,
    sector: u64,
    reads: Mutex<Vec<(u64, usize)>>,
}

impl BlockSource for Disk {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert_eq!(offset % self.sector, 0, "unaligned offset");
        assert_eq!(buf.len() as u64 % self.sector, 0, "unaligned length");
        self.reads.lock().unwrap().push((offset, buf.len()));
        let start = offset as usize;
        let source = self
            .bytes
            .get(start..start + buf.len())
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buf.copy_from_slice(source);
        Ok(())
    }
}

fn geometry(cluster: u64, record: u64, sector: u64, records: u64, clusters: u64) -> Geometry {
    Geometry {
        bytes_per_cluster: cluster as u32,
        bytes_per_record: record as u32,
        bytes_per_sector: sector as u32,
        mft_start_lcn: 0,
        mft_valid_len: records * record,
        total_clusters: clusters,
    }
}

fn run(lcn: u64, clusters: u64) -> Run {
    Run {
        lcn: Some(lcn),
        clusters,
    }
}

fn pairs(runs: &[Run]) -> Vec<(Option<u64>, u64)> {
    runs.iter().map(|run| (run.lcn, run.clusters)).collect()
}

fn clusters_of(runs: &[Run]) -> u64 {
    runs.iter().map(|run| run.clusters).sum()
}

fn extent(start_vcn: u64, runs: &[Run], real: u64) -> NonResident {
    let clusters = clusters_of(runs);
    NonResident {
        start_vcn,
        last_vcn: (start_vcn + clusters).wrapping_sub(1),
        allocated: clusters * 4096,
        real,
        runs: encode_runs(&pairs(runs)),
        ..NonResident::default()
    }
}

/// Disk offset of every byte of the stream the runs hold, sector by sector.
fn disk_of(runs: &[Run], cluster: u64, stream: u64) -> u64 {
    let mut start = 0;
    for run in runs {
        let len = run.clusters * cluster;
        if stream < start + len {
            return run.lcn.unwrap() * cluster + (stream - start);
        }
        start += len;
    }
    panic!("offset {stream} is beyond the runs");
}

fn write_stream(disk: &mut [u8], runs: &[Run], cluster: u64, at: u64, bytes: &[u8]) {
    for (i, sector) in bytes.chunks(512).enumerate() {
        let to = disk_of(runs, cluster, at + i as u64 * 512) as usize;
        disk[to..to + sector.len()].copy_from_slice(sector);
    }
}

/// An MFT of 1 KiB records on 4 KiB clusters, contiguous or not.
struct Volume {
    disk: Disk,
    geometry: Geometry,
}

const CLUSTER: u64 = 4096;
const RECORD: u64 = 1024;
const TOTAL: u64 = 2048;

impl Volume {
    fn new(mft_start_lcn: u64, records: u64) -> Self {
        let mut geometry = geometry(CLUSTER, RECORD, 512, records, TOTAL);
        geometry.mft_start_lcn = mft_start_lcn;
        Self {
            disk: Disk {
                bytes: vec![0; (TOTAL * CLUSTER) as usize],
                sector: 512,
                reads: Mutex::new(Vec::new()),
            },
            geometry,
        }
    }

    fn record(&mut self, runs: &[Run], number: u64, record: RecordBuilder) {
        let bytes = record.build();
        write_stream(&mut self.disk.bytes, runs, CLUSTER, number * RECORD, &bytes);
    }

    fn clusters(&mut self, runs: &[Run], bytes: &[u8]) {
        write_stream(&mut self.disk.bytes, runs, CLUSTER, 0, bytes);
    }

    fn load(&self) -> Result<MftLayout, ScanError> {
        load_layout(&self.disk, &self.geometry)
    }
}

/// Record 0 of an MFT in `data` whose bitmap is in cluster 1000.
fn mft_record(data: &[Run], bitmap_len: u64) -> RecordBuilder {
    RecordBuilder::new()
        .non_resident(DATA, "", extent(0, data, clusters_of(data) * CLUSTER))
        .non_resident(BITMAP, "", extent(0, &[run(1000, 1)], bitmap_len))
}

fn simple_volume(data: &[Run], records: u64, bitmap: &[u8]) -> Volume {
    let mut volume = Volume::new(data[0].lcn.unwrap(), records);
    volume.record(data, 0, mft_record(data, bitmap.len() as u64));
    volume.clusters(&[run(1000, 1)], bitmap);
    volume
}

fn chunk(disk_offset: u64, first_record: u64, records: u32) -> ReadChunk {
    ReadChunk {
        disk_offset,
        first_record,
        records,
        tail: Vec::new(),
    }
}

fn bitmap(records: u64, used: impl Fn(u64) -> bool) -> Vec<u8> {
    let mut bytes = vec![0; records.div_ceil(8) as usize];
    for record in (0..records).filter(|&record| used(record)) {
        bytes[(record / 8) as usize] |= 1 << (record % 8);
    }
    bytes
}

#[test]
fn contiguous_mft() {
    let volume = simple_volume(&[run(4, 16)], 64, &[0xFF; 8]);
    let layout = volume.load().unwrap();
    assert_eq!(layout.runs, [run(4, 16)]);
    assert_eq!(layout.in_use, [0xFF; 8]);
    assert_eq!(
        plan_reads(&layout, &volume.geometry),
        [chunk(4 * CLUSTER, 0, 64)]
    );
}

#[test]
fn fragmented_mft_in_disk_order() {
    let data = [run(500, 2), run(100, 3), run(300, 1)];
    let volume = simple_volume(&data, 24, &[0xFF; 3]);
    let layout = volume.load().unwrap();
    assert_eq!(layout.runs, data);
    assert_eq!(
        plan_reads(&layout, &volume.geometry),
        [
            chunk(100 * CLUSTER, 8, 12),
            chunk(300 * CLUSTER, 20, 4),
            chunk(500 * CLUSTER, 0, 8),
        ]
    );
}

#[test]
fn adjacent_runs_are_read_together() {
    let layout = MftLayout {
        runs: vec![run(10, 2), run(12, 2)],
        in_use: vec![0xFF; 2],
    };
    let geometry = geometry(CLUSTER, RECORD, 512, 16, TOTAL);
    assert_eq!(plan_reads(&layout, &geometry), [chunk(10 * CLUSTER, 0, 16)]);
}

/// One entry of an attribute list, for an unnamed attribute.
fn list_entry(kind: u32, start_vcn: u64, record: u64) -> [u8; 0x20] {
    let mut entry = [0; 0x20];
    put32(&mut entry, 0, kind);
    put16(&mut entry, 4, 0x20);
    entry[7] = 0x1A;
    put64(&mut entry, 8, start_vcn);
    put64(&mut entry, 0x10, reference(record, 1));
    entry
}

/// An MFT in three parts: the second is described by record 3, which lies in
/// the first; the third and the bitmap by record 20, which lies in the second.
fn extended_volume(resident_list: bool) -> (Volume, Vec<Run>) {
    let data = vec![run(4, 4), run(200, 4), run(50, 4)];
    let mut volume = Volume::new(4, 48);
    let entries: Vec<u8> = [
        list_entry(DATA, 0, 0),
        list_entry(DATA, 4, 3),
        list_entry(DATA, 8, 20),
        list_entry(BITMAP, 0, 20),
    ]
    .concat();
    let base = RecordBuilder::new();
    let base = if resident_list {
        base.resident(ATTRIBUTE_LIST, "", &entries)
    } else {
        volume.clusters(&[run(900, 1)], &entries);
        base.non_resident(
            ATTRIBUTE_LIST,
            "",
            extent(0, &[run(900, 1)], entries.len() as u64),
        )
    };
    volume.record(
        &data,
        0,
        base.non_resident(DATA, "", extent(0, &data[..1], 12 * CLUSTER)),
    );
    volume.record(
        &data,
        3,
        RecordBuilder::new().base(reference(0, 1)).non_resident(
            DATA,
            "",
            extent(4, &data[1..2], 0),
        ),
    );
    volume.record(
        &data,
        20,
        RecordBuilder::new()
            .base(reference(0, 1))
            .non_resident(DATA, "", extent(8, &data[2..], 0))
            .non_resident(BITMAP, "", extent(0, &[run(1000, 1)], 6)),
    );
    volume.clusters(&[run(1000, 1)], &[0xFF, 0, 0xFF, 0, 0, 0x80]);
    (volume, data)
}

#[test]
fn mft_described_by_extension_records() {
    for resident_list in [true, false] {
        let (volume, data) = extended_volume(resident_list);
        let layout = volume.load().unwrap();
        assert_eq!(layout.runs, data, "resident list: {resident_list}");
        assert_eq!(layout.in_use, [0xFF, 0, 0xFF, 0, 0, 0x80]);
    }
}

fn refused(volume: &Volume) -> String {
    match volume.load() {
        Err(ScanError::Unsupported(what)) => what,
        other => panic!("expected a refusal, got {:?}", other.map(|l| l.runs)),
    }
}

#[test]
fn extension_record_beyond_the_known_runs_is_an_error() {
    let data = [run(4, 4)];
    let mut volume = Volume::new(4, 48);
    // Record 30 would be in the very part that only record 30 describes.
    volume.record(
        &data,
        0,
        mft_record(&data, 6).resident(ATTRIBUTE_LIST, "", &list_entry(DATA, 4, 30)),
    );
    assert!(refused(&volume).contains("record 30"));
}

#[test]
fn wrong_extension_records_are_errors() {
    let cases: [(&str, RecordBuilder); 3] = [
        ("unused", RecordBuilder::new().unused()),
        (
            "of another file",
            RecordBuilder::new().base(reference(7, 1)),
        ),
        (
            "reused",
            RecordBuilder::new().sequence(2).base(reference(0, 1)),
        ),
    ];
    for (what, extension) in cases {
        let data = [run(4, 4)];
        let mut volume = simple_volume(&data, 16, &[0xFF; 2]);
        volume.record(
            &data,
            0,
            mft_record(&data, 2).resident(ATTRIBUTE_LIST, "", &list_entry(DATA, 4, 3)),
        );
        volume.record(&data, 3, extension);
        assert!(refused(&volume).contains("record 3"), "{what}");
    }
}

#[test]
fn a_part_missing_from_the_extension_records_is_an_error() {
    let data = [run(4, 4)];
    let mut volume = simple_volume(&data, 16, &[0xFF; 2]);
    volume.record(
        &data,
        0,
        mft_record(&data, 2).resident(ATTRIBUTE_LIST, "", &list_entry(DATA, 8, 3)),
    );
    // Starts at cluster 8 of the stream; nothing describes clusters 4 to 7.
    volume.record(
        &data,
        3,
        RecordBuilder::new().base(reference(0, 1)).non_resident(
            DATA,
            "",
            extent(8, &[run(60, 1)], 0),
        ),
    );
    refused(&volume);
}

#[test]
fn oversized_attribute_list_is_an_error() {
    let data = [run(4, 4)];
    let mut volume = simple_volume(&data, 16, &[0xFF; 2]);
    volume.record(
        &data,
        0,
        mft_record(&data, 2).non_resident(
            ATTRIBUTE_LIST,
            "",
            extent(0, &[run(900, 100)], 100 * CLUSTER),
        ),
    );
    assert!(refused(&volume).contains("attribute list"));
}

#[test]
fn runs_past_the_end_of_volume_are_an_error() {
    let cases = [
        vec![run(4, 4), run(TOTAL - 1, 2)],
        vec![run(4, 4), run(TOTAL, 1)],
        vec![run(4, 4), run(u64::MAX >> 2, 1)],
    ];
    for data in cases {
        let mut volume = Volume::new(4, 16);
        volume.record(&data[..1], 0, mft_record(&data, 2));
        assert!(refused(&volume).contains("beyond the volume"), "{data:?}");
    }
    // The bitmap is checked too.
    let data = [run(4, 4)];
    let mut volume = Volume::new(4, 16);
    volume.record(
        &data,
        0,
        RecordBuilder::new()
            .non_resident(DATA, "", extent(0, &data, 4 * CLUSTER))
            .non_resident(BITMAP, "", extent(0, &[run(TOTAL, 1)], 2)),
    );
    assert!(refused(&volume).contains("beyond the volume"));
}

#[test]
fn holes_overlaps_and_short_runs_are_errors() {
    let sparse = Run {
        lcn: None,
        clusters: 1,
    };
    let cases = [
        ("sparse", vec![run(4, 4), sparse]),
        ("twice", vec![run(4, 8), run(7, 1)]),
        // Too short for the 32 records, which need 8 clusters.
        ("shorter", vec![run(4, 4), run(20, 3)]),
        ("starts", vec![run(5, 8)]),
    ];
    for (what, data) in cases {
        let mut volume = Volume::new(4, 32);
        volume.record(&[run(4, 4)], 0, mft_record(&data, 4));
        let message = refused(&volume);
        assert!(message.contains(what), "{what}: {message}");
    }
}

#[test]
fn record_zero_that_cannot_be_used_is_an_error() {
    // Never written.
    refused(&Volume::new(4, 16));
    // Without a bitmap.
    let data = [run(4, 4)];
    let mut volume = Volume::new(4, 16);
    volume.record(
        &data,
        0,
        RecordBuilder::new().non_resident(DATA, "", extent(0, &data, 4 * CLUSTER)),
    );
    assert!(refused(&volume).contains("bitmap"));
}

#[test]
fn impossible_geometry_is_an_error() {
    let good = simple_volume(&[run(4, 4)], 16, &[0xFF; 2]);
    let edits: [fn(&mut Geometry); 9] = [
        |g| g.bytes_per_cluster = 0,
        |g| g.bytes_per_cluster = 3000,
        |g| g.bytes_per_record = 0,
        |g| g.bytes_per_record = 8192,
        |g| g.bytes_per_sector = 0,
        |g| g.bytes_per_sector = 8192,
        |g| g.total_clusters = u64::MAX,
        |g| g.mft_start_lcn = u64::MAX,
        |g| g.mft_valid_len = u64::MAX,
    ];
    for edit in edits {
        let mut geometry = good.geometry;
        edit(&mut geometry);
        let result = load_layout(&good.disk, &geometry);
        assert!(
            matches!(result, Err(ScanError::Unsupported(_))),
            "{geometry:?}"
        );
    }
}

#[test]
fn read_failure_is_an_io_error() {
    let mut volume = simple_volume(&[run(4, 4)], 16, &[0xFF; 2]);
    volume.disk.bytes.truncate(1000 * CLUSTER as usize);
    assert!(matches!(volume.load(), Err(ScanError::Io(_))));
}

#[test]
fn only_the_needed_part_of_the_bitmap_is_read() {
    let data = [run(4, 4)];
    let mut volume = Volume::new(4, 16);
    volume.record(
        &data,
        0,
        RecordBuilder::new()
            .non_resident(DATA, "", extent(0, &data, 4 * CLUSTER))
            .non_resident(BITMAP, "", extent(0, &[run(1000, 500)], 500 * CLUSTER)),
    );
    volume.clusters(&[run(1000, 1)], &[0x0F, 0xF0, 0xAA]);
    assert_eq!(volume.load().unwrap().in_use, [0x0F, 0xF0]);
    let reads = volume.disk.reads.lock().unwrap();
    assert_eq!(reads.last(), Some(&(1000 * CLUSTER, 512)));
}

#[test]
fn records_without_a_bitmap_bit_are_in_use() {
    let geometry = geometry(CLUSTER, CLUSTER, 512, 400, TOTAL);
    let layout = MftLayout {
        runs: vec![run(10, 400)],
        in_use: vec![0x01],
    };
    // Records 1 to 7 are free, but too few to skip; 8 onwards have no bit.
    assert_eq!(
        plan_reads(&layout, &geometry),
        [chunk(10 * CLUSTER, 0, 400)]
    );
}

#[test]
fn nothing_past_the_valid_length_is_read() {
    let geometry = geometry(CLUSTER, RECORD, 512, 6, TOTAL);
    let layout = MftLayout {
        runs: vec![run(10, 8)],
        in_use: vec![0xFF; 16],
    };
    let plan = plan_reads(&layout, &geometry);
    assert_eq!(plan, [chunk(10 * CLUSTER, 0, 6)]);
    assert_eq!(
        plan[0].extents(&geometry).collect::<Vec<_>>(),
        [Extent {
            disk_offset: 10 * CLUSTER,
            len: 6 * RECORD
        }]
    );
}

#[test]
fn gap_over_256_kib_is_skipped() {
    // 257 KiB of free records between records 3 and 261.
    let geometry = geometry(CLUSTER, RECORD, 512, 512, TOTAL);
    let layout = MftLayout {
        runs: vec![run(10, 128)],
        in_use: bitmap(512, |record| record == 3 || record == 261),
    };
    assert_eq!(
        plan_reads(&layout, &geometry),
        [
            chunk(10 * CLUSTER + 3 * RECORD, 3, 1),
            chunk(10 * CLUSTER + 261 * RECORD, 261, 1),
        ]
    );
}

#[test]
fn small_gap_is_read_through() {
    // Exactly 256 KiB of free records between records 3 and 260.
    let geometry = geometry(CLUSTER, RECORD, 512, 512, TOTAL);
    let layout = MftLayout {
        runs: vec![run(10, 128)],
        in_use: bitmap(512, |record| record == 3 || record == 260),
    };
    assert_eq!(
        plan_reads(&layout, &geometry),
        [chunk(10 * CLUSTER + 3 * RECORD, 3, 258)]
    );
}

#[test]
fn chunks_are_at_most_4_mib() {
    let geometry = geometry(CLUSTER, RECORD, 512, 10_000, 1 << 20);
    let layout = MftLayout {
        runs: vec![run(0, 2500)],
        in_use: vec![0xFF; 1250],
    };
    assert_eq!(
        plan_reads(&layout, &geometry),
        [
            chunk(0, 0, 4096),
            chunk(4 * MIB, 4096, 4096),
            chunk(8 * MIB, 8192, 1808),
        ]
    );
}

#[test]
fn records_smaller_than_the_sector_are_read_by_whole_sectors() {
    let geometry = geometry(CLUSTER, RECORD, 4096, 130, TOTAL);
    let layout = MftLayout {
        runs: vec![run(10, 33)],
        in_use: bitmap(130, |record| record == 6 || record == 129),
    };
    let plan = plan_reads(&layout, &geometry);
    assert_eq!(plan, [chunk(10 * CLUSTER + 4 * RECORD, 4, 126)]);
    assert_eq!(
        plan[0].extents(&geometry).collect::<Vec<_>>(),
        [Extent {
            disk_offset: 11 * CLUSTER,
            len: 128 * RECORD
        }]
    );
}

#[test]
fn record_larger_than_cluster_split_across_runs() {
    let geometry = geometry(512, 4096, 512, 4, TOTAL);
    let layout = MftLayout {
        runs: vec![run(100, 11), run(40, 2), run(20, 19)],
        in_use: vec![0x0F],
    };
    let plan = plan_reads(&layout, &geometry);
    let split = ReadChunk {
        disk_offset: 108 * 512,
        first_record: 1,
        records: 1,
        tail: vec![
            Extent {
                disk_offset: 40 * 512,
                len: 1024,
            },
            Extent {
                disk_offset: 20 * 512,
                len: 1536,
            },
        ],
    };
    assert_eq!(
        plan,
        [chunk(23 * 512, 2, 2), chunk(100 * 512, 0, 1), split.clone()]
    );
    assert_eq!(
        split.extents(&geometry).collect::<Vec<_>>(),
        [
            Extent {
                disk_offset: 108 * 512,
                len: 1536
            },
            split.tail[0],
            split.tail[1],
        ]
    );
}

#[test]
fn extension_record_split_across_runs_is_read() {
    // 4 KiB records on 512-byte clusters; record 2 straddles the two runs.
    let data = [run(8, 20), run(100, 12)];
    let mut geometry = geometry(512, 4096, 512, 4, 2048);
    geometry.mft_start_lcn = 8;
    let mut disk = vec![0; 2048 * 512];
    let entries = [list_entry(BITMAP, 0, 2)].concat();
    let base = RecordBuilder::with_size(4096)
        .resident(ATTRIBUTE_LIST, "", &entries)
        .non_resident(DATA, "", extent(0, &data, 4 * 4096));
    let extension = RecordBuilder::with_size(4096)
        .base(reference(0, 1))
        .non_resident(BITMAP, "", extent(0, &[run(300, 1)], 1));
    write_stream(&mut disk, &data, 512, 0, &base.build());
    write_stream(&mut disk, &data, 512, 2 * 4096, &extension.build());
    disk[300 * 512] = 0x05;
    let disk = Disk {
        bytes: disk,
        sector: 512,
        reads: Mutex::new(Vec::new()),
    };
    let layout = load_layout(&disk, &geometry).unwrap();
    assert_eq!(layout.in_use, [0x05]);
}

/// A xorshift generator: the same layouts on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }

    fn pick(&mut self, values: &[u64]) -> u64 {
        values[self.below(values.len() as u64) as usize]
    }
}

#[test]
fn every_in_use_record_is_covered_exactly_once() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let (mut split, mut skipped) = (0, 0);
    for case in 0..500 {
        let sector = random.pick(&[512, 4096]);
        let cluster = random.pick(&[512, 4096, 65536]).max(sector);
        let record = random.pick(&[1024, 4096]);
        let records = 1 + random.below(4000);

        // Runs of any length, in any disk order, some of them touching.
        let mut left = (records * record).div_ceil(cluster) + random.below(3);
        let mut lengths = Vec::new();
        while left > 0 {
            let limit = 1 + random.pick(&[3, 40, 2000]);
            let length = (1 + random.below(limit)).min(left);
            lengths.push(length);
            left -= length;
        }
        let mut order: Vec<usize> = (0..lengths.len()).collect();
        for i in (1..order.len()).rev() {
            if random.below(2) == 0 {
                order.swap(i, random.below(i as u64 + 1) as usize);
            }
        }
        let mut runs = vec![run(0, 0); lengths.len()];
        let mut next = 0;
        for &i in &order {
            next += random.pick(&[0, 0, 1, 500]);
            runs[i] = run(next, lengths[i]);
            next += lengths[i];
        }
        let geometry = geometry(cluster, record, sector, records, next);

        let mut used = vec![false; records as usize];
        let mut at = 0;
        let mut value = random.below(2) == 0;
        while at < used.len() {
            let length = 1 + random.below(600) as usize;
            let end = used.len().min(at + length);
            used[at..end].fill(value);
            value = !value;
            at = end;
        }
        let mut bits = bitmap(records, |i| used[i as usize]);
        // Shorter and longer bitmaps.
        match random.below(3) {
            0 => bits.truncate(random.below(bits.len() as u64 + 1) as usize),
            1 => bits.extend([0xFF; 9]),
            _ => {}
        }
        let in_use = |i: u64| {
            bits.get(i as usize / 8)
                .is_none_or(|b| b >> (i % 8) & 1 != 0)
        };
        let layout = MftLayout {
            runs: runs.clone(),
            in_use: bits.clone(),
        };

        let plan = plan_reads(&layout, &geometry);

        let mut covered = vec![0u32; records as usize];
        let mut read_up_to = 0;
        for chunk in &plan {
            assert!(chunk.records > 0, "case {case}");
            let extents: Vec<Extent> = chunk.extents(&geometry).collect();
            let total: u64 = extents.iter().map(|e| e.len).sum();
            assert!(total <= 4 * MIB, "case {case}");
            for extent in &extents {
                assert!(extent.len > 0, "case {case}");
                assert_eq!(extent.disk_offset % sector, 0, "case {case}");
                assert_eq!(extent.len % sector, 0, "case {case}");
            }
            // In disk order, and nothing is read twice.
            assert!(extents[0].disk_offset >= read_up_to, "case {case}");
            read_up_to = extents[0].disk_offset + extents[0].len;
            split += u32::from(extents.len() > 1);

            // The bytes read are those of the records, in order.
            let mut stream = chunk.first_record * record;
            assert!(chunk.first_record + u64::from(chunk.records) <= records);
            assert!(total >= u64::from(chunk.records) * record, "case {case}");
            assert!(total < u64::from(chunk.records) * record + sector);
            for extent in &extents {
                for offset in (0..extent.len).step_by(512) {
                    assert_eq!(
                        extent.disk_offset + offset,
                        disk_of(&runs, cluster, stream),
                        "case {case}"
                    );
                    stream += 512;
                }
            }

            let mut free = 0;
            let mut needed = false;
            for i in chunk.first_record..chunk.first_record + u64::from(chunk.records) {
                covered[i as usize] += 1;
                if in_use(i) {
                    needed = true;
                    free = 0;
                } else {
                    free += record;
                }
                // Whole sectors are skipped, so up to one unit on each side stays.
                let slack = 2 * (sector.max(record) - record);
                assert!(free <= 256 * KIB + slack, "case {case}: free stretch read");
            }
            assert!(needed, "case {case}: chunk with nothing in use");
        }
        // The list is as short as it can be: two reads of one stretch of the disk
        // are apart because of the gap or of the size limit.
        let unit = record.max(sector);
        for pair in plan.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let apart = (b.first_record.wrapping_sub(a.first_record)).wrapping_mul(record);
            let contiguous = a.tail.is_empty()
                && b.tail.is_empty()
                && b.first_record > a.first_record
                && (0..=apart).step_by(512).all(|at| {
                    disk_of(&runs, cluster, a.first_record * record + at) == a.disk_offset + at
                });
            if !contiguous {
                continue;
            }
            let end = (a.first_record + u64::from(a.records)).div_ceil(unit / record);
            let next = b.first_record / (unit / record);
            assert!(
                (next - end) * unit > 256 * KIB
                    || (next + 1 - a.first_record * record / unit) * unit > 4 * MIB,
                "case {case}: {a:?} and {b:?} could be one read"
            );
        }

        for i in 0..records {
            let times = covered[i as usize];
            assert!(times <= 1, "case {case}: record {i} read {times} times");
            assert!(!in_use(i) || times == 1, "case {case}: record {i} missed");
            skipped += u32::from(times == 0);
        }
    }
    // The cases reach what they are meant to test.
    assert!(split > 50 && skipped > 1000, "{split} {skipped}");
}

#[test]
fn attribute_runs_returns_the_named_non_resident_attribute() {
    let mut buf = RecordBuilder::new()
        .non_resident(DATA, "Bad", extent(0, &[run(7, 1)], 10))
        .non_resident(DATA, "", extent(5, &[run(30, 2), run(3, 1)], 100))
        .resident(BITMAP, "", &[1])
        .build();
    parse_record(&mut buf, 0).unwrap();

    let data = attribute_runs(&buf, DATA, "").unwrap();
    assert_eq!(data.len(), 1);
    assert_eq!(data[0].start_vcn, 5);
    assert_eq!(data[0].runs, [run(30, 2), run(3, 1)]);
    // Only the first extent of an attribute has its sizes.
    assert_eq!((data[0].real, data[0].initialized), (0, 0));
    assert_eq!(
        attribute_runs(&buf, DATA, "Bad").unwrap()[0].runs,
        [run(7, 1)]
    );
    let bad = attribute_runs(&buf, DATA, "Bad").unwrap();
    assert_eq!((bad[0].real, bad[0].initialized), (10, 10));
    assert!(
        attribute_runs(&buf, INDEX_ALLOCATION, "")
            .unwrap()
            .is_empty()
    );
    // A resident attribute has no runs to give.
    assert!(attribute_runs(&buf, BITMAP, "").is_err());
}

#[test]
#[ignore = "timing: run with --release -- --ignored --nocapture"]
fn time_to_plan_five_million_records() {
    let records = 5_000_000;
    let geometry = geometry(CLUSTER, RECORD, 512, records, 1 << 24);
    let runs: Vec<Run> = (0..1221).map(|i| run(i * 2000, 1024)).collect();
    for (name, pattern) in [
        ("all in use", 0xFF),
        ("every other record", 0x55),
        ("one in eight", 0x01),
        ("all free", 0),
    ] {
        let layout = MftLayout {
            runs: runs.clone(),
            in_use: vec![pattern; records as usize / 8],
        };
        let start = Instant::now();
        let plan = plan_reads(&layout, &geometry);
        println!("{name}: {:?}, {} chunks", start.elapsed(), plan.len());
    }
}
