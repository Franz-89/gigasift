#![cfg(windows)]

// Only part of the builder is needed here.
#[allow(dead_code)]
#[path = "support/record_builder.rs"]
mod record_builder;

use std::io;
use std::sync::Mutex;
use std::time::Instant;

use gigasift_core::scan::{Progress, ScanError};
use gigasift_win::ntfs::layout::{
    BlockSource, Extent, Geometry, MftLayout, ReadChunk, ReadPlan, SplitRecord, load_layout,
    plan_reads, plan_reads_with_gap,
};
use gigasift_win::ntfs::record::{Run, attribute_runs, parse_record};
use record_builder::*;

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
    }
}

/// The plan of a layout that has no record split across runs.
fn chunks(layout: &MftLayout, geometry: &Geometry) -> Vec<ReadChunk> {
    let plan = plan_reads(layout, geometry).unwrap();
    assert_eq!(plan.split, []);
    plan.chunks
}

fn plan_with_gap(layout: &MftLayout, geometry: &Geometry, gap: u64) -> ReadPlan {
    plan_reads_with_gap(layout, geometry, gap, &Progress::default()).unwrap()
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
        chunks(&layout, &volume.geometry),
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
        chunks(&layout, &volume.geometry),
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
    assert_eq!(chunks(&layout, &geometry), [chunk(10 * CLUSTER, 0, 16)]);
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
    assert_eq!(chunks(&layout, &geometry), [chunk(10 * CLUSTER, 0, 400)]);
}

#[test]
fn nothing_past_the_valid_length_is_read() {
    let geometry = geometry(CLUSTER, RECORD, 512, 6, TOTAL);
    let layout = MftLayout {
        runs: vec![run(10, 8)],
        in_use: vec![0xFF; 16],
    };
    let plan = chunks(&layout, &geometry);
    assert_eq!(plan, [chunk(10 * CLUSTER, 0, 6)]);
    assert_eq!(plan[0].byte_len(&geometry), 6 * RECORD);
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
        chunks(&layout, &geometry),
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
        chunks(&layout, &geometry),
        [chunk(10 * CLUSTER + 3 * RECORD, 3, 258)]
    );
}

#[test]
fn the_longest_gap_to_read_through_can_be_chosen() {
    // 16 KiB of free records after record 3, 17 KiB after record 20.
    let geometry = geometry(CLUSTER, RECORD, 512, 512, TOTAL);
    let layout = MftLayout {
        runs: vec![run(10, 128)],
        in_use: bitmap(512, |record| [3, 20, 38].contains(&record)),
    };
    assert_eq!(
        plan_with_gap(&layout, &geometry, 16 * KIB).chunks,
        [
            chunk(10 * CLUSTER + 3 * RECORD, 3, 18),
            chunk(10 * CLUSTER + 38 * RECORD, 38, 1),
        ]
    );
}

/// A table of one record in use after every nine free ones, in one stretch of the disk.
fn scattered(records: u64) -> (MftLayout, Geometry) {
    let layout = MftLayout {
        runs: vec![run(0, records / 4)],
        in_use: bitmap(records, |record| record % 10 == 0),
    };
    let geometry = geometry(CLUSTER, RECORD, 512, records, records / 4);
    (layout, geometry)
}

#[test]
fn a_plan_that_would_get_too_long_reads_through_longer_gaps() {
    // Every gap is longer than the limit: that would be 1.2 million reads.
    let records = 12_000_000;
    let (layout, geometry) = scattered(records);
    let plan = plan_with_gap(&layout, &geometry, 8 * KIB);
    assert!(plan.chunks.len() <= 1 << 20, "{} reads", plan.chunks.len());

    let mut next = 0;
    for chunk in &plan.chunks {
        assert!(chunk.first_record <= next, "{next} is left out");
        let end = chunk.first_record + u64::from(chunk.records);
        next = end.next_multiple_of(10);
    }
    assert_eq!(next, records);

    // A healthy table stays as it is.
    let (layout, geometry) = scattered(1_000_000);
    let plan = plan_with_gap(&layout, &geometry, 8 * KIB);
    assert_eq!(plan.chunks.len(), 100_000);
}

#[test]
fn planning_can_be_cancelled() {
    let (layout, geometry) = scattered(1_000);
    let progress = Progress::default();
    progress.cancel();
    let result = plan_reads_with_gap(&layout, &geometry, 8 * KIB, &progress);
    assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
}

#[test]
fn a_table_in_too_many_pieces_is_refused() {
    // Each record of two clusters is in two places.
    let table = |records: u64| {
        let layout = MftLayout {
            runs: (0..records * 2).map(|i| run(i * 2, 1)).collect(),
            in_use: vec![0xFF; records.div_ceil(8) as usize],
        };
        (layout, geometry(512, RECORD, 512, records, records * 4))
    };
    let (layout, geometry) = table(1 << 18);
    let plan = plan_reads(&layout, &geometry).unwrap();
    assert_eq!((plan.chunks.len(), plan.split.len()), (0, 1 << 18));
    let (layout, geometry) = table((1 << 18) + 1);
    let result = plan_reads(&layout, &geometry);
    assert!(matches!(result, Err(ScanError::Unsupported(_))));
}

#[test]
fn every_gap_is_judged_wherever_it_lies() {
    let geometry = geometry(CLUSTER, RECORD, 512, 512, TOTAL);
    let mut random = 0x2545_F491_4F6C_DD1D_u64;
    for round in 0..200 {
        // From nearly empty to nearly full.
        let density = round % 10 + 1;
        let used: Vec<u64> = (0..512)
            .filter(|_| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                random % 11 < density
            })
            .collect();
        let layout = MftLayout {
            runs: vec![run(10, 128)],
            in_use: bitmap(512, |record| used.contains(&record)),
        };
        for gap in [0, 1, 4, 16, 63, 64] {
            let mut expected: Vec<(u64, u64)> = Vec::new();
            for &record in &used {
                match expected.last_mut() {
                    Some((_, end)) if record - *end <= gap => *end = record + 1,
                    _ => expected.push((record, record + 1)),
                }
            }
            let plan = plan_with_gap(&layout, &geometry, gap * RECORD);
            let found: Vec<_> = plan
                .chunks
                .iter()
                .map(|c| (c.first_record, c.first_record + u64::from(c.records)))
                .collect();
            assert_eq!(found, expected, "gap {gap}, round {round}");
        }
    }
}

#[test]
fn chunks_are_at_most_4_mib() {
    let geometry = geometry(CLUSTER, RECORD, 512, 10_000, 1 << 20);
    let layout = MftLayout {
        runs: vec![run(0, 2500)],
        in_use: vec![0xFF; 1250],
    };
    assert_eq!(
        chunks(&layout, &geometry),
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
    let plan = chunks(&layout, &geometry);
    assert_eq!(plan, [chunk(10 * CLUSTER + 4 * RECORD, 4, 126)]);
    // Two records past the last valid one, to end on a sector.
    assert_eq!(plan[0].byte_len(&geometry), 128 * RECORD);
}

#[test]
fn record_larger_than_cluster_split_across_runs() {
    let geometry = geometry(512, 4096, 512, 4, TOTAL);
    let layout = MftLayout {
        runs: vec![run(100, 11), run(40, 2), run(20, 19)],
        in_use: vec![0x0F],
    };
    let plan = plan_reads(&layout, &geometry).unwrap();
    assert_eq!(plan.chunks, [chunk(23 * 512, 2, 2), chunk(100 * 512, 0, 1)]);
    let part = |disk_offset, len| Extent { disk_offset, len };
    assert_eq!(
        plan.split,
        [SplitRecord {
            record: 1,
            parts: vec![
                part(108 * 512, 1536),
                part(40 * 512, 1024),
                part(20 * 512, 1536),
            ],
        }]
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

#[test]
fn short_gap_at_the_size_limit_is_read_through() {
    let geometry = geometry(CLUSTER, RECORD, 512, 8192, TOTAL);
    // Records 4095 and 4096 are free, around the first 4 MiB.
    let layout = MftLayout {
        runs: vec![run(10, 2048)],
        in_use: bitmap(8192, |record| record < 4095 || record == 4097),
    };
    assert_eq!(
        chunks(&layout, &geometry),
        [
            chunk(10 * CLUSTER, 0, 4096),
            chunk(10 * CLUSTER + 4 * MIB, 4096, 2),
        ]
    );
}

#[test]
fn logical_sectors_of_512_bytes_and_clusters_as_small() {
    // As on a disk with 4 KiB physical sectors, which alignment ignores.
    let geometry = geometry(512, RECORD, 512, 16, TOTAL);
    let layout = MftLayout {
        runs: vec![run(3, 6), run(21, 26)],
        in_use: vec![0xFF; 2],
    };
    assert_eq!(
        chunks(&layout, &geometry),
        [chunk(3 * 512, 0, 3), chunk(21 * 512, 3, 13)]
    );
}

#[test]
fn planning_time_does_not_depend_on_how_split_the_table_is() {
    // Ten million records of 4 KiB on clusters of 512 bytes, one split about
    // every hundred, and nothing in use: searching the rest of the bitmap at
    // each split would take billions of steps.
    let records = 10_000_000;
    let geometry = geometry(512, 4096, 512, records, 1 << 28);
    let layout = MftLayout {
        runs: (0..records * 8 / 801 + 1)
            .map(|i| run(i * 900, 801))
            .collect(),
        in_use: vec![0; records as usize / 8],
    };
    let start = Instant::now();
    let plan = plan_reads(&layout, &geometry).unwrap();
    let time = start.elapsed();
    assert!(plan.chunks.is_empty() && plan.split.is_empty());
    assert!(time.as_secs() < 2, "{time:?}");
}

/// Reads of a disk given only by its non-zero parts.
struct Sparse {
    parts: Vec<(u64, Vec<u8>)>,
    longest: Mutex<usize>,
}

impl BlockSource for Sparse {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut longest = self.longest.lock().unwrap();
        *longest = longest.max(buf.len());
        buf.fill(0);
        for (at, bytes) in &self.parts {
            if (*at..at + bytes.len() as u64).contains(&offset) {
                let bytes = &bytes[(offset - at) as usize..];
                let len = bytes.len().min(buf.len());
                buf[..len].copy_from_slice(&bytes[..len]);
            }
        }
        Ok(())
    }
}

#[test]
fn large_bitmap_is_read_in_bounded_pieces() {
    let records = 40_000_000;
    let geometry = geometry(CLUSTER, RECORD, 512, records, 1 << 26);
    let data = [run(0, records / 4)];
    let record = RecordBuilder::new()
        .non_resident(DATA, "", extent(0, &data, records * RECORD))
        .non_resident(BITMAP, "", extent(0, &[run(20_000_000, 2000)], records / 8))
        .build();
    let disk = Sparse {
        parts: vec![(0, record)],
        longest: Mutex::new(0),
    };
    let layout = load_layout(&disk, &geometry).unwrap();
    assert_eq!(layout.in_use.len() as u64, records / 8);
    assert_eq!(*disk.longest.lock().unwrap(), 4 * MIB as usize);
}

#[test]
fn more_records_than_the_tree_can_hold_are_refused() {
    let volume = simple_volume(&[run(4, 4)], 16, &[0xFF; 2]);
    let mut geometry = volume.geometry;
    geometry.total_clusters = 1 << 34;
    geometry.mft_valid_len = (1 << 32) * RECORD;
    let result = load_layout(&volume.disk, &geometry);
    assert!(matches!(result, Err(ScanError::Unsupported(_))));
    assert!(volume.disk.reads.lock().unwrap().is_empty());
}

#[test]
fn record_zero_is_not_read_past_the_end_of_the_volume() {
    let mut volume = Volume::new(4, 16);
    volume.geometry = geometry(512, 4096, 512, 16, 2048);
    volume.geometry.mft_start_lcn = 2047;
    assert!(refused(&volume).contains("volume"));
    assert!(volume.disk.reads.lock().unwrap().is_empty());
}

#[test]
fn first_run_shorter_than_record_zero_is_an_error() {
    let data = [run(8, 4), run(100, 28)];
    let mut geometry = geometry(512, 4096, 512, 4, 2048);
    geometry.mft_start_lcn = 8;
    let record = RecordBuilder::with_size(4096)
        .non_resident(DATA, "", extent(0, &data, 4 * 4096))
        .non_resident(BITMAP, "", extent(0, &[run(300, 1)], 1))
        .build();
    let mut bytes = vec![0; 2048 * 512];
    bytes[8 * 512..16 * 512].copy_from_slice(&record);
    let disk = Disk {
        bytes,
        sector: 512,
        reads: Mutex::new(Vec::new()),
    };
    match load_layout(&disk, &geometry) {
        Err(ScanError::Unsupported(what)) => assert!(what.contains("first run"), "{what}"),
        other => panic!("{:?}", other.map(|layout| layout.runs)),
    }
}

#[test]
fn extension_record_past_the_valid_length_is_not_read() {
    // The runs hold 32 records, but only 16 have been written.
    let data = [run(4, 8)];
    let mut volume = Volume::new(4, 16);
    volume.record(
        &data,
        0,
        mft_record(&data, 2).resident(ATTRIBUTE_LIST, "", &list_entry(DATA, 8, 20)),
    );
    assert!(refused(&volume).contains("record 20"));
    assert_eq!(volume.disk.reads.lock().unwrap().len(), 1);
}

#[test]
fn only_what_the_attribute_list_names_is_taken_from_a_record() {
    let cases = [
        ("another type", list_entry(BITMAP, 4, 3).to_vec()),
        ("another cluster", list_entry(DATA, 5, 3).to_vec()),
        ("a named stream", {
            let mut entry = list_entry(DATA, 4, 3);
            entry[6] = 1;
            put16(&mut entry, 0x1A, u16::from(b'x'));
            entry.to_vec()
        }),
        (
            "nothing of the table",
            list_entry(STANDARD_INFORMATION, 0, 3).to_vec(),
        ),
    ];
    for (what, entry) in cases {
        let data = [run(4, 4), run(60, 4)];
        let mut volume = Volume::new(4, 32);
        volume.record(
            &data,
            0,
            RecordBuilder::new()
                .resident(ATTRIBUTE_LIST, "", &entry)
                .non_resident(DATA, "", extent(0, &data[..1], 8 * CLUSTER))
                .non_resident(BITMAP, "", extent(0, &[run(1000, 1)], 4)),
        );
        volume.record(
            &data,
            3,
            RecordBuilder::new().base(reference(0, 1)).non_resident(
                DATA,
                "",
                extent(4, &data[1..], 0),
            ),
        );
        let result = volume.load();
        assert!(
            matches!(result, Err(ScanError::Unsupported(_))),
            "{what}: {:?}",
            result.map(|layout| layout.runs)
        );
    }
}

#[test]
fn extension_record_of_an_earlier_table_is_an_error() {
    let data = [run(4, 4), run(60, 4)];
    let mut volume = Volume::new(4, 32);
    volume.record(
        &data,
        0,
        mft_record(&data[..1], 4).resident(ATTRIBUTE_LIST, "", &list_entry(DATA, 4, 3)),
    );
    // Its base has the number of record 0, but not its sequence number.
    volume.record(
        &data,
        3,
        RecordBuilder::new()
            .base(reference(0, 2))
            .non_resident(DATA, "", extent(4, &data[1..], 0)),
    );
    assert!(refused(&volume).contains("record 3"));
}

/// A table whose second half record 3 describes, as `extension` has it, and the
/// attribute list as `entries` have it.
fn two_part_volume(
    base: RecordBuilder,
    entries: &[[u8; 0x20]],
    extension: RecordBuilder,
) -> (Volume, [Run; 2]) {
    let data = [run(4, 4), run(60, 4)];
    let mut volume = Volume::new(4, 32);
    volume.record(
        &data,
        0,
        base.resident(ATTRIBUTE_LIST, "", &entries.concat())
            .non_resident(DATA, "", extent(0, &data[..1], 8 * CLUSTER))
            .non_resident(BITMAP, "", extent(0, &[run(1000, 1)], 4)),
    );
    volume.record(&data, 3, extension);
    (volume, data)
}

fn second_half() -> NonResident {
    extent(4, &[run(60, 4)], 0)
}

#[test]
fn the_instance_of_an_attribute_is_ignored() {
    // Documented as reserved, and zero in the entries for later extents.
    let extension = RecordBuilder::new()
        .base(reference(0, 1))
        .instance(5)
        .non_resident(DATA, "", second_half());
    let entries = [list_entry(DATA, 4, 3)];
    let (volume, data) = two_part_volume(RecordBuilder::new(), &entries, extension);
    assert_eq!(volume.load().unwrap().runs, data);
}

#[test]
fn two_attributes_for_one_list_entry_are_an_error() {
    // Whatever their instances: the entry's is 0, like the first one's.
    let extension = RecordBuilder::new()
        .base(reference(0, 1))
        .non_resident(DATA, "", extent(4, &[run(80, 4)], 0))
        .instance(1)
        .non_resident(DATA, "", second_half());
    let entries = [list_entry(DATA, 4, 3)];
    let (volume, _) = two_part_volume(RecordBuilder::new(), &entries, extension);
    assert!(refused(&volume).contains("record 3"));
}

#[test]
fn a_part_listed_twice_is_an_error() {
    // An empty extent adds nothing, so nothing else would notice.
    let data = [run(4, 4)];
    let mut volume = Volume::new(4, 16);
    let entries = [list_entry(BITMAP, 0, 3), list_entry(BITMAP, 0, 3)].concat();
    volume.record(
        &data,
        0,
        RecordBuilder::new()
            .resident(ATTRIBUTE_LIST, "", &entries)
            .non_resident(DATA, "", extent(0, &data, 4 * CLUSTER)),
    );
    volume.record(
        &data,
        3,
        RecordBuilder::new()
            .base(reference(0, 1))
            .non_resident(BITMAP, "", extent(0, &[], 0)),
    );
    assert!(refused(&volume).contains("twice"));
}

#[test]
fn a_part_that_record_zero_does_not_hold_is_an_error() {
    let data = [run(4, 4)];
    let mut volume = Volume::new(4, 16);
    volume.record(
        &data,
        0,
        mft_record(&data, 2).resident(ATTRIBUTE_LIST, "", &list_entry(DATA, 4, 0)),
    );
    assert!(refused(&volume).contains("record 0"));
}

#[test]
fn only_a_listed_sequence_of_zero_matches_any_record() {
    // (listed for record 3, of record 3, in its base reference, of record 0)
    let cases = [
        (0, 2, 1, 1, true),
        (1, 0, 1, 1, false),
        (2, 1, 1, 1, false),
        (1, 1, 1, 0, false),
        (1, 1, 2, 1, false),
    ];
    for (listed, own, in_base, of_base, accepted) in cases {
        let mut entry = list_entry(DATA, 4, 3);
        put64(&mut entry, 0x10, reference(3, listed));
        let extension = RecordBuilder::new()
            .sequence(own)
            .base(reference(0, in_base))
            .non_resident(DATA, "", second_half());
        let base = RecordBuilder::new().sequence(of_base);
        let (volume, _) = two_part_volume(base, &[entry], extension);
        assert_eq!(
            volume.load().is_ok(),
            accepted,
            "{listed} {own} {in_base} {of_base}"
        );
    }
}

#[test]
fn record_zero_listed_with_a_sequence_it_does_not_have_is_an_error() {
    // `list_entry` gives the sequence 1.
    let extension = RecordBuilder::new().unused();
    let entries = [list_entry(DATA, 0, 0)];
    let (mut volume, data) = two_part_volume(RecordBuilder::new().sequence(0), &entries, extension);
    volume.geometry.mft_valid_len = 16 * RECORD;
    assert!(refused(&volume).contains("record 0"), "{data:?}");
}

#[test]
fn a_named_attribute_list_is_not_taken_for_the_list() {
    // The named one, first, would lead to record 4 and its other clusters.
    let base = RecordBuilder::new().resident(ATTRIBUTE_LIST, "x", &list_entry(DATA, 4, 4));
    let extension =
        RecordBuilder::new()
            .base(reference(0, 1))
            .non_resident(DATA, "", second_half());
    let entries = [list_entry(DATA, 4, 3)];
    let (mut volume, data) = two_part_volume(base, &entries, extension);
    volume.record(
        &data,
        4,
        RecordBuilder::new().base(reference(0, 1)).non_resident(
            DATA,
            "",
            extent(4, &[run(80, 4)], 0),
        ),
    );
    assert!(refused(&volume).contains("record 0"));
}

#[test]
fn a_record_listed_twice_is_read_once() {
    let data = [run(4, 4), run(60, 4)];
    for (second, contradiction) in [(0, false), (1, false), (2, true)] {
        let mut volume = Volume::new(4, 32);
        let mut bitmap_entry = list_entry(BITMAP, 0, 3);
        put64(&mut bitmap_entry, 0x10, reference(3, second));
        let entries = [list_entry(DATA, 4, 3), bitmap_entry].concat();
        volume.record(
            &data,
            0,
            RecordBuilder::new()
                .resident(ATTRIBUTE_LIST, "", &entries)
                .non_resident(DATA, "", extent(0, &data[..1], 8 * CLUSTER)),
        );
        volume.record(
            &data,
            3,
            RecordBuilder::new()
                .base(reference(0, 1))
                .non_resident(DATA, "", extent(4, &data[1..], 0))
                .non_resident(BITMAP, "", extent(0, &[run(1000, 1)], 4)),
        );
        if contradiction {
            assert!(refused(&volume).contains("record 3"));
            continue;
        }
        assert_eq!(volume.load().unwrap().runs, data);
        let reads = volume.disk.reads.lock().unwrap();
        let of_record_3 = reads
            .iter()
            .filter(|&&(at, _)| at == 4 * CLUSTER + 3 * RECORD);
        assert_eq!(of_record_3.count(), 1);
    }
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

        let plan = plan_reads(&layout, &geometry).unwrap();

        let mut covered = vec![0u32; records as usize];
        let mut read_up_to = 0;
        for chunk in &plan.chunks {
            assert!(chunk.records > 0, "case {case}");
            let len = chunk.byte_len(&geometry);
            assert!(len <= 4 * MIB, "case {case}");
            assert_eq!(chunk.disk_offset % sector, 0, "case {case}");
            assert_eq!(len % sector, 0, "case {case}");
            // In disk order, and nothing is read twice.
            assert!(chunk.disk_offset >= read_up_to, "case {case}");
            read_up_to = chunk.disk_offset + len;

            // The bytes read are those of the records, in order.
            let stream = chunk.first_record * record;
            assert!(chunk.first_record + u64::from(chunk.records) <= records);
            assert!(len >= u64::from(chunk.records) * record, "case {case}");
            assert!(len < u64::from(chunk.records) * record + sector);
            for offset in (0..len).step_by(512) {
                assert_eq!(
                    chunk.disk_offset + offset,
                    disk_of(&runs, cluster, stream + offset),
                    "case {case}"
                );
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
        for part in &plan.split {
            split += 1;
            assert!(in_use(part.record), "case {case}");
            covered[part.record as usize] += 1;
            let mut stream = part.record * record;
            for extent in &part.parts {
                assert!(extent.len > 0, "case {case}");
                assert_eq!(extent.disk_offset % sector, 0, "case {case}");
                assert_eq!(extent.len % sector, 0, "case {case}");
                for offset in (0..extent.len).step_by(512) {
                    let at = disk_of(&runs, cluster, stream);
                    assert_eq!(extent.disk_offset + offset, at, "case {case}");
                    stream += 512;
                }
            }
            assert_eq!(stream, (part.record + 1) * record, "case {case}");
            assert!(part.parts.len() > 1, "case {case}");
        }

        // A short free stretch is never skipped: two reads of one stretch of
        // the disk are apart because of the gap, or the first one is full.
        let unit = record.max(sector);
        let per_unit = unit / record;
        for pair in plan.chunks.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let apart = (b.first_record.wrapping_sub(a.first_record)).wrapping_mul(record);
            let contiguous = b.first_record > a.first_record
                && (0..=apart).step_by(512).all(|at| {
                    disk_of(&runs, cluster, a.first_record * record + at) == a.disk_offset + at
                });
            if !contiguous || a.byte_len(&geometry) == 4 * MIB {
                continue;
            }
            let last = (a.first_record..a.first_record + u64::from(a.records))
                .rfind(|&i| in_use(i))
                .unwrap();
            let next = (b.first_record..records).find(|&i| in_use(i)).unwrap();
            assert!(
                (next / per_unit - last / per_unit - 1) * unit > 256 * KIB,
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

    let data = attribute_runs(&buf, 0, DATA, "").unwrap();
    assert_eq!(data.len(), 1);
    assert_eq!(data[0].start_vcn, 5);
    assert_eq!(data[0].runs, [run(30, 2), run(3, 1)]);
    // Only the first extent of an attribute has its sizes.
    assert_eq!((data[0].real, data[0].initialized), (0, 0));
    assert_eq!(
        attribute_runs(&buf, 0, DATA, "Bad").unwrap()[0].runs,
        [run(7, 1)]
    );
    let bad = attribute_runs(&buf, 0, DATA, "Bad").unwrap();
    assert_eq!((bad[0].real, bad[0].initialized), (10, 10));
    assert!(
        attribute_runs(&buf, 0, INDEX_ALLOCATION, "")
            .unwrap()
            .is_empty()
    );
    // A resident attribute has no runs to give.
    assert!(attribute_runs(&buf, 0, BITMAP, "").is_err());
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
        let plan = plan_reads(&layout, &geometry).unwrap();
        println!(
            "{name}: {:?}, {} chunks",
            start.elapsed(),
            plan.chunks.len()
        );
    }
}
