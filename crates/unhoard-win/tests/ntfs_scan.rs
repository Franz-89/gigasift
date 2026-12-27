//! Scans of NTFS volumes that exist only in memory.

#![cfg(windows)]

// Only part of the builder is needed here.
#[allow(dead_code)]
#[path = "support/record_builder.rs"]
mod record_builder;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use record_builder::*;
use unhoard_core::record::Flags;
use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::ntfs::journal::Cursor;
use unhoard_win::ntfs::layout::{BlockSource, Geometry};
use unhoard_win::ntfs::reader::VolumeReader;
use unhoard_win::scanner::{NtfsScanner, Target, method_for};
use unhoard_win::volume::{DriveKind, Volume};
use unhoard_win::walk::WalkScanner;

const FILETIME: u64 = (1_000_000_000 + 11_644_473_600) * 10_000_000;
const CLUSTER: u64 = 4096;
const TOTAL_CLUSTERS: u64 = 4096;
const VOLUME_ID: u64 = 0x1234_5678_9ABC_DEF0;
/// Three stretches of 64 records, not in the order they have on the disk.
const TABLE: [(u64, u64); 3] = [(4, 16), (900, 16), (300, 16)];
const RECORDS: u64 = 192;

type Hook = Box<dyn Fn(u64) -> io::Result<()> + Send + Sync>;

/// A volume in memory that refuses what an unbuffered handle would refuse.
struct Disk {
    bytes: Vec<u8>,
    journal: Option<Cursor>,
    /// Told the offset of every read before it is done.
    hook: Hook,
    /// "journal" and "read", in the order they were asked for.
    asked: Mutex<Vec<&'static str>>,
    cancels: AtomicU64,
}

impl BlockSource for Disk {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert_eq!(offset % 512, 0, "unaligned offset");
        assert_eq!(buf.len() % 512, 0, "unaligned length");
        self.asked.lock().unwrap().push("read");
        (self.hook)(offset)?;
        let start = offset as usize;
        buf.copy_from_slice(&self.bytes[start..start + buf.len()]);
        Ok(())
    }
}

impl VolumeReader for Disk {
    fn volume_id(&self) -> u64 {
        VOLUME_ID
    }

    fn journal_position(&self) -> Option<Cursor> {
        self.asked.lock().unwrap().push("journal");
        self.journal
    }

    fn cancel_reads(&self) {
        self.cancels.fetch_add(1, Ordering::Relaxed);
    }
}

struct TestVolume {
    disk: Disk,
    geometry: Geometry,
    runs: Vec<(u64, u64)>,
    in_use: BTreeSet<u64>,
}

fn root() -> u64 {
    reference(5, 5)
}

fn named(parent: u64, name: &str) -> RecordBuilder {
    RecordBuilder::new()
        .standard_information(FILETIME, 0)
        .file_name(parent, name, WIN32)
}

impl TestVolume {
    /// Holds `$MFT` and the root, which every volume has.
    fn new() -> Self {
        Self::with_layout(1024, CLUSTER, &TABLE, RECORDS)
    }

    fn with_layout(record: usize, cluster: u64, runs: &[(u64, u64)], records: u64) -> Self {
        let mut volume = Self {
            disk: Disk {
                bytes: vec![0; (TOTAL_CLUSTERS * cluster) as usize],
                journal: Some(Cursor {
                    journal_id: 77,
                    next_usn: 4_096,
                }),
                hook: Box::new(|_| Ok(())),
                asked: Mutex::new(Vec::new()),
                cancels: AtomicU64::new(0),
            },
            geometry: Geometry {
                bytes_per_cluster: cluster as u32,
                bytes_per_record: record as u32,
                bytes_per_sector: 512,
                mft_start_lcn: runs[0].0,
                mft_valid_len: records * record as u64,
                total_clusters: TOTAL_CLUSTERS,
            },
            runs: runs.to_vec(),
            in_use: BTreeSet::new(),
        };
        let extent = |runs: &[(u64, u64)], real: u64| {
            let clusters: u64 = runs.iter().map(|run| run.1).sum();
            let runs: Vec<_> = runs.iter().map(|&(lcn, n)| (Some(lcn), n)).collect();
            NonResident {
                last_vcn: clusters - 1,
                allocated: clusters * cluster,
                real,
                runs: encode_runs(&runs),
                ..NonResident::default()
            }
        };
        let table = extent(runs, records * record as u64);
        volume.put(
            0,
            RecordBuilder::with_size(record)
                .standard_information(FILETIME, 6)
                .file_name(root(), "$MFT", WIN32_AND_DOS)
                .non_resident(DATA, "", table)
                .non_resident(BITMAP, "", extent(&[(2000, 1)], records.div_ceil(8))),
        );
        volume.put(
            5,
            RecordBuilder::with_size(record)
                .sequence(5)
                .directory()
                .standard_information(FILETIME, 6)
                .file_name(root(), ".", WIN32_AND_DOS),
        );
        volume
    }

    fn put(&mut self, number: u64, record: RecordBuilder) {
        self.write(number, &record.build());
        self.set_in_use(number);
    }

    fn set_in_use(&mut self, number: u64) {
        self.in_use.insert(number);
        let at = 2000 * u64::from(self.geometry.bytes_per_cluster) + number / 8;
        self.disk.bytes[at as usize] |= 1 << (number % 8);
    }

    fn write(&mut self, number: u64, bytes: &[u8]) {
        for (i, sector) in bytes.chunks(512).enumerate() {
            let at = number * bytes.len() as u64 + i as u64 * 512;
            let at = self.offset(at) as usize;
            self.disk.bytes[at..at + 512].copy_from_slice(sector);
        }
    }

    /// Where a byte of the table is on the disk.
    fn offset(&self, stream: u64) -> u64 {
        let cluster = u64::from(self.geometry.bytes_per_cluster);
        let mut start = 0;
        for &(lcn, clusters) in &self.runs {
            if stream < start + clusters * cluster {
                return lcn * cluster + (stream - start);
            }
            start += clusters * cluster;
        }
        panic!("beyond the table");
    }

    fn scanner(self, fallback: Option<WalkScanner>) -> (NtfsScanner, Arc<Disk>) {
        let disk = Arc::new(self.disk);
        let scanner = NtfsScanner::with_source(
            "T:\\",
            Arc::clone(&disk) as Arc<dyn VolumeReader>,
            self.geometry,
            fallback,
        );
        (scanner, disk)
    }

    fn scan(self) -> ScanOutcome {
        self.scanner(None).0.scan(&Progress::default()).unwrap()
    }
}

fn path(tree: &Tree, id: NodeId) -> String {
    let names = tree.path(id).into_iter().skip(1);
    names
        .map(|name| String::from_utf8_lossy(name))
        .collect::<Vec<_>>()
        .join("/")
}

/// (own logical, own allocated, flags) of every entry below the root, by its path.
fn entries(tree: &Tree) -> BTreeMap<String, (u64, u64, Flags)> {
    let mut entries = BTreeMap::new();
    let mut pending: Vec<NodeId> = tree.children(tree.root()).collect();
    while let Some(id) = pending.pop() {
        let own = tree.own(id);
        let old = entries.insert(path(tree, id), (own.logical, own.allocated, tree.flags(id)));
        assert!(old.is_none(), "two entries with one path");
        pending.extend(tree.children(id));
    }
    entries
}

fn list_entry(kind: u32, start_vcn: u64, reference: u64) -> Vec<u8> {
    let mut entry = vec![0; 0x20];
    put32(&mut entry, 0, kind);
    put16(&mut entry, 4, 0x20);
    entry[7] = 0x1A;
    put64(&mut entry, 0x08, start_vcn);
    put64(&mut entry, 0x10, reference);
    entry
}

/// A volume whose files are spread over the three stretches of its table.
fn populated() -> TestVolume {
    let mut volume = TestVolume::new();
    let folder = reference(150, 3);
    volume.put(
        150,
        RecordBuilder::new()
            .sequence(3)
            .directory()
            .standard_information(FILETIME, 0)
            .file_name(root(), "folder", WIN32)
            .non_resident(INDEX_ALLOCATION, "$I30", NonResident::plain(1, 4096)),
    );
    volume.put(24, named(folder, "small").resident(DATA, "", &[1; 100]));
    volume.put(
        100,
        named(root(), "large").non_resident(DATA, "", NonResident::plain(3, 10_000)),
    );
    volume.put(
        101,
        named(folder, "first")
            .file_name(root(), "second", WIN32)
            .non_resident(DATA, "", NonResident::plain(2, 5_000)),
    );
    volume
}

fn populated_entries() -> BTreeMap<String, (u64, u64, Flags)> {
    // The clusters of the table and the one of its bitmap.
    let table = (RECORDS * 1024, 49 * CLUSTER, Flags::SYSTEM | Flags::HIDDEN);
    [
        ("$MFT", table),
        ("folder", (0, 4096, Flags::DIRECTORY)),
        ("folder/small", (100, 0, Flags::default())),
        ("folder/first", (5_000, 8_192, Flags::default())),
        ("second", (0, 0, Flags::EXTRA_NAME)),
        ("large", (10_000, 12_288, Flags::default())),
    ]
    .into_iter()
    .map(|(path, entry)| (path.to_string(), entry))
    .collect()
}

#[test]
fn small_volume_builds_the_expected_tree() {
    let (scanner, disk) = populated().scanner(None);
    let progress = Progress::default();
    let outcome = scanner.scan(&progress).unwrap();
    let tree = &outcome.tree;

    assert_eq!(entries(tree), populated_entries());
    assert_eq!(tree.name(tree.root()), b"T:\\");
    assert_eq!((outcome.method, outcome.unreadable), (Method::FileIndex, 0));
    let totals = tree.totals(tree.root());
    assert_eq!((totals.files, totals.dirs), (4, 2));
    assert_eq!(totals.newest, 1_000_000_000);
    assert!(tree.orphans().is_none());

    // The ids are the 64-bit references of the file system.
    assert_eq!(tree.file_id(tree.root()), root());
    assert_eq!(tree.nodes_of(reference(150, 3)).len(), 1);
    assert_eq!(tree.nodes_of(reference(101, 1)).len(), 2);

    assert_eq!(outcome.meta.volume_id, VOLUME_ID);
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    assert!((now - 600..=now + 600).contains(&outcome.meta.taken_at));
    let cursor = Cursor::from_bytes(&outcome.meta.cursor).unwrap();
    assert_eq!((cursor.journal_id, cursor.next_usn), (77, 4_096));
    // Taken later, it would miss what changes in between.
    assert_eq!(disk.asked.lock().unwrap()[0], "journal");

    // The names of the entries, and the one the root has for itself.
    assert_eq!(progress.items(), 7);
    assert_eq!(progress.bytes_done(), progress.bytes_total());
    assert!(progress.bytes_total() >= 3 * 1024);
}

#[test]
fn a_volume_without_a_journal_has_no_cursor() {
    let mut volume = populated();
    volume.disk.journal = None;
    let mut outcome = volume.scan();
    assert_eq!(outcome.meta.cursor, []);

    let (scanner, _) = populated().scanner(None);
    let refresh = scanner
        .refresh(&mut outcome.tree, &mut outcome.meta, &Progress::default())
        .unwrap();
    assert_eq!(
        refresh,
        Refresh::FullScanNeeded(FullScanReason::NotSupported)
    );
}

/// A file whose base is record `base` and whose names and size are in two others.
fn put_spread_file(volume: &mut TestVolume, base: u64, extensions: [u64; 2]) {
    let own = reference(base, 7);
    let [names, sizes] = extensions;
    let list = [
        list_entry(STANDARD_INFORMATION, 0, own),
        list_entry(FILE_NAME, 0, own),
        list_entry(FILE_NAME, 0, reference(names, 2)),
        list_entry(DATA, 0, reference(sizes, 4)),
    ]
    .concat();
    volume.put(
        base,
        RecordBuilder::new()
            .sequence(7)
            .standard_information(FILETIME, 0)
            .resident(ATTRIBUTE_LIST, "", &list)
            .file_name(root(), "one", WIN32),
    );
    volume.put(
        names,
        RecordBuilder::new()
            .sequence(2)
            .base(own)
            .file_name(root(), "two", WIN32)
            .file_name(root(), "three", WIN32)
            .non_resident(DATA, "extra", NonResident::plain(1, 9)),
    );
    volume.put(
        sizes,
        RecordBuilder::new().sequence(4).base(own).non_resident(
            DATA,
            "",
            NonResident::with_holes(COMPRESSED, 32, 4, 70_000),
        ),
    );
}

#[test]
fn extension_records_are_merged() {
    // Before the base and after it, and each in a read of its own.
    for (base, extensions) in [(100, [30, 160]), (30, [160, 100]), (160, [100, 30])] {
        let mut volume = TestVolume::new();
        put_spread_file(&mut volume, base, extensions);
        let outcome = volume.scan();
        let tree = &outcome.tree;

        let mut entries = entries(tree);
        entries.remove("$MFT");
        // The first name of the base carries the sizes.
        let expected = [
            ("one", (70_000, 5 * CLUSTER, Flags::COMPRESSED)),
            ("two", (0, 0, Flags::COMPRESSED | Flags::EXTRA_NAME)),
            ("three", (0, 0, Flags::COMPRESSED | Flags::EXTRA_NAME)),
        ];
        let expected = expected.map(|(path, entry)| (path.to_string(), entry));
        assert_eq!(entries, BTreeMap::from(expected), "base {base}");
        assert_eq!(outcome.unreadable, 0);
        assert_eq!(tree.nodes_of(reference(base, 7)).len(), 3);
        let one = tree.nodes_of(reference(base, 7))[0];
        assert_eq!(tree.own(one).modified, 1_000_000_000);
    }
}

#[test]
fn extensions_without_a_base_are_counted_and_keep_their_space() {
    let mut volume = populated();
    let extension = |base| {
        RecordBuilder::new()
            .base(base)
            .non_resident(DATA, "", NonResident::plain(5, 20_000))
    };
    // No such record, and a record used again for another file since.
    volume.put(40, extension(reference(90, 1)));
    volume.put(41, extension(reference(101, 9)));
    let outcome = volume.scan();
    let tree = &outcome.tree;

    assert_eq!(outcome.unreadable, 2);
    let orphans = tree.orphans().expect("a place for what has none");
    assert_eq!(tree.totals(orphans).allocated, 2 * 5 * CLUSTER);
    assert_eq!(tree.children(orphans).count(), 2);
    let mut entries = entries(tree);
    entries.retain(|path, _| !path.starts_with("<orphans>"));
    assert_eq!(entries, populated_entries());
}

#[test]
fn records_without_a_name() {
    let mut volume = populated();
    // NTFS keeps these for itself: in use, and with nothing in them.
    for number in 12..16 {
        volume.put(number, RecordBuilder::new().resident(DATA, "", &[]));
    }
    let nameless = RecordBuilder::new()
        .standard_information(FILETIME, 0)
        .non_resident(DATA, "", NonResident::plain(5, 20_000));
    volume.put(40, nameless);
    let outcome = volume.scan();
    let tree = &outcome.tree;

    assert_eq!(outcome.unreadable, 1);
    let orphans = tree.orphans().expect("a place for what has none");
    assert_eq!(tree.totals(orphans).allocated, 5 * CLUSTER);
    assert_eq!(tree.children(orphans).count(), 1);
}

#[test]
fn corrupt_record_is_skipped_and_counted() {
    let mut volume = populated();
    volume.put(30, named(root(), "damaged"));
    let at = volume.offset(30 * 1024) as usize;
    volume.disk.bytes[at + 510] ^= 1;
    // Never used, so what is there means nothing.
    volume.write(31, &[0xAB; 1024]);
    let outcome = volume.scan();

    assert_eq!(outcome.unreadable, 1);
    assert_eq!(entries(&outcome.tree), populated_entries());
}

#[test]
fn split_records_are_put_together() {
    // Records of four clusters; the first stretch ends inside record 25.
    let mut volume = TestVolume::with_layout(4096, 1024, &[(8, 101), (300, 27)], 32);
    let file = |name: &str, size: usize| {
        RecordBuilder::with_size(4096)
            .standard_information(FILETIME, 0)
            .file_name(root(), name, WIN32)
            .resident(DATA, "", &vec![7; size])
    };
    volume.put(24, file("before", 1));
    volume.put(25, file("split", 3_000));
    volume.put(26, file("after", 2));
    let outcome = volume.scan();

    assert_eq!(outcome.unreadable, 0);
    let sizes: BTreeMap<_, _> = entries(&outcome.tree)
        .into_iter()
        .map(|(path, entry)| (path, entry.0))
        .filter(|(path, _)| path != "$MFT")
        .collect();
    let expected = [("before", 1), ("split", 3_000), ("after", 2)];
    let expected = expected.map(|(path, size)| (path.to_string(), size));
    assert_eq!(sizes, BTreeMap::from(expected));
}

#[test]
fn reads_may_end_in_any_order() {
    let mut volume = populated();
    put_spread_file(&mut volume, 120, [32, 170]);
    let expected = {
        let mut entries = populated_entries();
        entries.insert("one".to_string(), (70_000, 5 * CLUSTER, Flags::COMPRESSED));
        for name in ["two", "three"] {
            let flags = Flags::COMPRESSED | Flags::EXTRA_NAME;
            entries.insert(name.to_string(), (0, 0, flags));
        }
        entries
    };
    // The stretch that comes first on the disk ends last: it waits for the other two.
    let seen = Arc::new((Mutex::new([false; 2]), Condvar::new()));
    let first = volume.offset(0);
    let others = [volume.offset(64 * 1024), volume.offset(128 * 1024)];
    let started = AtomicUsize::new(0);
    let shared = Arc::clone(&seen);
    volume.disk.hook = Box::new(move |offset| {
        let (seen, changed) = &*shared;
        let within = |start: u64| (start..start + 16 * CLUSTER).contains(&offset);
        if let Some(stretch) = others.iter().position(|&other| within(other)) {
            seen.lock().unwrap()[stretch] = true;
            changed.notify_all();
        } else if within(first) && started.fetch_add(1, Ordering::Relaxed) >= 2 {
            // The first two found the layout and the root, before all others.
            let patience = Duration::from_secs(20);
            let (seen, _) = changed
                .wait_timeout_while(seen.lock().unwrap(), patience, |seen| *seen != [true; 2])
                .unwrap();
            assert_eq!(*seen, [true; 2], "the reads are not outstanding together");
        }
        Ok(())
    });
    let outcome = volume.scan();

    assert_eq!(*seen.0.lock().unwrap(), [true; 2]);
    assert_eq!(entries(&outcome.tree), expected);
    assert_eq!(outcome.unreadable, 0);
}

fn fallback_folder() -> (tempfile::TempDir, WalkScanner) {
    let folder = tempfile::TempDir::new().unwrap();
    std::fs::write(folder.path().join("only"), [0; 10]).unwrap();
    let scanner = WalkScanner {
        root: folder.path().to_path_buf(),
        threads: 1,
    };
    (folder, scanner)
}

#[test]
fn read_error_midway_returns_io_error() {
    // ERROR_DEVICE_NOT_CONNECTED, and one that Rust would take for a lack of rights.
    for code in [1167, 5] {
        let mut volume = populated();
        let failing = volume.offset(64 * 1024);
        volume.disk.hook = Box::new(move |offset| {
            if (failing..failing + 16 * CLUSTER).contains(&offset) {
                Err(io::Error::from_raw_os_error(code))
            } else {
                Ok(())
            }
        });
        let (_folder, fallback) = fallback_folder();
        let (scanner, _) = volume.scanner(Some(fallback));

        match scanner.scan(&Progress::default()) {
            Err(ScanError::Io(error)) => assert_eq!(error.raw_os_error(), Some(code)),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_reader_that_panics_is_an_error() {
    // In the table, and in its bitmap.
    for failing in [populated().offset(64 * 1024), 2000 * CLUSTER] {
        let mut volume = populated();
        volume.disk.hook = Box::new(move |offset| {
            let hit = (failing..failing + 16 * CLUSTER).contains(&offset);
            assert!(!hit, "on purpose");
            Ok(())
        });

        let (scanner, _) = volume.scanner(None);
        let result = scanner.scan(&Progress::default());
        assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");
    }
}

#[test]
fn cancel_midway_returns_cancelled() {
    let volume = populated();
    // In the table, and in the bitmap that tells which of its records to read.
    for stuck in [volume.offset(64 * 1024), 2000 * CLUSTER] {
        let mut volume = populated();
        let progress = Arc::new(Progress::default());
        let released = Arc::new((Mutex::new(false), Condvar::new()));
        let (watched, gate) = (Arc::clone(&progress), Arc::clone(&released));
        volume.disk.hook = Box::new(move |offset| {
            if (stuck..stuck + 16 * CLUSTER).contains(&offset) {
                watched.cancel();
                // Ends only when it is cancelled, as on a drive that no longer answers.
                let (open, changed) = &*gate;
                let open = open.lock().unwrap();
                let patience = Duration::from_secs(5);
                let (open, _) = changed
                    .wait_timeout_while(open, patience, |open| !*open)
                    .unwrap();
                assert!(*open, "the read was not cancelled");
                return Err(io::Error::from_raw_os_error(995));
            }
            Ok(())
        });
        let geometry = volume.geometry;
        let source = Arc::new(Cancellable {
            disk: volume.disk,
            released,
        });
        let (_folder, fallback) = fallback_folder();
        let scanner = NtfsScanner::with_source("T:\\", source.clone(), geometry, Some(fallback));

        let started = Instant::now();
        let result = scanner.scan(&progress);
        assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(source.disk.cancels.load(Ordering::Relaxed) > 0);
        // Every read has ended: nothing else holds the source.
        drop(scanner);
        assert_eq!(Arc::strong_count(&source), 1);
    }
}

/// A disk whose stuck read ends when it is cancelled.
struct Cancellable {
    disk: Disk,
    released: Arc<(Mutex<bool>, Condvar)>,
}

impl BlockSource for Cancellable {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.disk.read_at(offset, buf)
    }
}

impl VolumeReader for Cancellable {
    fn volume_id(&self) -> u64 {
        self.disk.volume_id()
    }

    fn journal_position(&self) -> Option<Cursor> {
        self.disk.journal_position()
    }

    fn cancel_reads(&self) {
        self.disk.cancel_reads();
        *self.released.0.lock().unwrap() = true;
        self.released.1.notify_all();
    }
}

#[test]
fn cancel_before_the_start_reads_nothing() {
    let progress = Progress::default();
    progress.cancel();
    let (scanner, disk) = populated().scanner(None);
    assert!(matches!(scanner.scan(&progress), Err(ScanError::Cancelled)));
    assert!(!disk.asked.lock().unwrap().contains(&"read"));
}

#[test]
fn a_table_that_cannot_be_trusted_falls_back_to_the_folders() {
    let broken: [fn(&mut TestVolume); 3] = [
        // A size no volume has.
        |volume| volume.geometry.bytes_per_cluster = 3000,
        // Record 0 is not there.
        |volume| volume.write(0, &[0; 1024]),
        // The root is a file.
        |volume| volume.put(5, named(root(), "not a folder")),
    ];
    for (case, damage) in broken.into_iter().enumerate() {
        let mut volume = populated();
        damage(&mut volume);
        let (_folder, fallback) = fallback_folder();
        let outcome = volume
            .scanner(Some(fallback))
            .0
            .scan(&Progress::default())
            .unwrap();
        assert_eq!(outcome.method, Method::Walk, "{case}");
        assert_eq!(outcome.tree.len(), 2, "{case}");

        let mut volume = populated();
        damage(&mut volume);
        let result = volume.scanner(None).0.scan(&Progress::default());
        assert!(matches!(result, Err(ScanError::Unsupported(_))), "{case}");
    }
}

fn volume(file_system: &str, kind: DriveKind) -> Target {
    Target::Volume(Volume {
        root: "T:\\".to_string(),
        label: String::new(),
        file_system: file_system.to_string(),
        volume_id: 1,
        total: 0,
        free: 0,
        kind,
        rotational: None,
    })
}

#[test]
fn whole_ntfs_volumes_use_the_index() {
    for kind in [DriveKind::Fixed, DriveKind::Removable] {
        assert_eq!(method_for(&volume("NTFS", kind), true), Method::FileIndex);
    }
}

#[test]
fn folder_target_uses_walk() {
    let folder = Target::Folder(PathBuf::from("C:\\Windows"));
    assert_eq!(method_for(&folder, true), Method::Walk);
}

#[test]
fn non_elevated_uses_walk() {
    let target = volume("NTFS", DriveKind::Fixed);
    assert_eq!(method_for(&target, false), Method::Walk);
}

#[test]
fn other_file_systems_and_the_network_use_walk() {
    for target in [
        volume("exFAT", DriveKind::Fixed),
        volume("ReFS", DriveKind::Fixed),
        volume("NTFS", DriveKind::Network),
    ] {
        assert_eq!(method_for(&target, true), Method::Walk);
    }
}

#[test]
fn cursors_survive_being_saved() {
    let cursor = Cursor {
        journal_id: u64::MAX - 1,
        next_usn: 1 << 40,
    };
    let bytes = cursor.to_bytes();
    assert_eq!(Cursor::from_bytes(&bytes), Some(cursor));

    assert_eq!(Cursor::from_bytes(&[]), None);
    assert_eq!(Cursor::from_bytes(&bytes[1..]), None);
    assert_eq!(Cursor::from_bytes(&[&bytes[..], &[0]].concat()), None);
    // No journal has a position before its start.
    let negative = Cursor {
        next_usn: -1,
        ..cursor
    };
    assert_eq!(Cursor::from_bytes(&negative.to_bytes()), None);
}
