//! Scans of NTFS volumes that exist only in memory.

#![cfg(windows)]

// Only part of the builder is needed here.
#[allow(dead_code)]
#[path = "support/record_builder.rs"]
mod record_builder;
#[allow(dead_code)]
#[path = "support/test_volume.rs"]
mod test_volume;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gigasift_core::record::Flags;
use gigasift_core::scan::{FullScanReason, Method, Progress, Refresh, ScanError, Scanner};
use gigasift_core::tree::{NodeId, Tree};
use gigasift_win::ntfs::journal::Cursor;
use gigasift_win::ntfs::layout::{BlockSource, MAX_GAP_LEN};
use gigasift_win::ntfs::reader::{VolumeReader, open_volume};
use gigasift_win::scanner::{NtfsScanner, Target, method_for};
use gigasift_win::volume::{DriveKind, Volume};
use gigasift_win::walk::WalkScanner;
use record_builder::*;
use test_volume::*;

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
    assert!(outcome.meta.cursor.is_empty());

    let (scanner, _) = populated().scanner(None);
    let refresh = scanner
        .refresh(&mut outcome.tree, &mut outcome.meta, &Progress::default())
        .unwrap();
    assert_eq!(
        refresh,
        Refresh::FullScanNeeded(FullScanReason::NotSupported)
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
    // ERROR_DEVICE_NOT_CONNECTED and others that say that there is no disk any more.
    for code in [1167, 21, 55, 433, 1006, 1617] {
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

/// The cause of a panic that panics again when it is thrown away.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        // Twice at once would end the process.
        if !std::thread::panicking() {
            panic!("thrown away");
        }
    }
}

fn panic_with(bomb: bool) -> ! {
    if bomb {
        std::panic::panic_any(Bomb);
    }
    panic!("on purpose");
}

#[test]
fn a_reader_that_panics_is_an_error() {
    // In the table, and in its bitmap.
    let table = populated().offset(64 * 1024);
    for (failing, bomb) in [
        (table, false),
        (table, true),
        (2000 * CLUSTER, false),
        (2000 * CLUSTER, true),
    ] {
        let mut volume = populated();
        volume.disk.hook = Box::new(move |offset| {
            if (failing..failing + 16 * CLUSTER).contains(&offset) {
                panic_with(bomb);
            }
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

    fn for_one_scan(&self) -> Box<dyn VolumeReader + '_> {
        Box::new(Only(self))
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

/// The reads of the disk, sorted, and the bytes counted: of a scan, or of the reads alone.
fn asked(mut volume: TestVolume, read_only: bool) -> (Vec<u64>, u64, u64) {
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reads);
    volume.disk.hook = Box::new(move |offset| {
        seen.lock().unwrap().push(offset);
        Ok(())
    });
    let (scanner, _) = volume.scanner(None);
    let progress = Progress::default();
    if read_only {
        scanner.read_only(&progress).unwrap();
        assert_eq!(progress.items(), 0, "nothing is made of what was read");
    } else {
        scanner.scan(&progress).unwrap();
        assert!(progress.items() > 0);
    }
    let mut reads = reads.lock().unwrap().clone();
    reads.sort_unstable();
    (reads, progress.bytes_done(), progress.bytes_total())
}

/// Only for volumes with no record that a scan reads a second time: the reads alone leave
/// those out.
#[test]
fn reading_alone_reads_the_whole_table_as_a_scan_does() {
    // Records of four clusters, one of them in two stretches of the table.
    let split = || {
        let mut volume = TestVolume::with_layout(4096, 1024, &[(8, 101), (300, 27)], 32);
        let file = RecordBuilder::with_size(4096)
            .standard_information(FILETIME, 0)
            .file_name(root(), "split", WIN32)
            .resident(DATA, "", &[7; 3_000]);
        volume.put(25, file);
        volume
    };
    for volume in [&populated as &dyn Fn() -> TestVolume, &split] {
        let scan = asked(volume(), false);

        assert!(scan.1 > 0);
        assert_eq!(asked(volume(), true), scan);
    }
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

/// The entries below the root, without the table and what has no place.
fn placed(tree: &Tree) -> BTreeMap<String, (u64, u64)> {
    let mut entries = entries(tree);
    entries.retain(|path, _| path != "$MFT" && !path.starts_with("<orphans>"));
    entries
        .into_iter()
        .map(|(path, entry)| (path, (entry.0, entry.1)))
        .collect()
}

fn expected<const N: usize>(entries: [(&str, (u64, u64)); N]) -> BTreeMap<String, (u64, u64)> {
    entries
        .into_iter()
        .map(|(path, entry)| (path.to_string(), entry))
        .collect()
}

/// (allocated, entries) of what has no place in the tree.
fn orphaned(tree: &Tree) -> (u64, usize) {
    tree.orphans().map_or((0, 0), |id| {
        (tree.totals(id).allocated, tree.children(id).count())
    })
}

const WHOLE: [(&str, (u64, u64)); 3] = [
    ("one", (70_000, 5 * CLUSTER)),
    ("two", (0, 0)),
    ("three", (0, 0)),
];

#[test]
fn a_panic_ends_the_reads_that_are_stuck() {
    for bomb in [false, true] {
        panic_beside_a_stuck_read(bomb);
    }
}

fn panic_beside_a_stuck_read(bomb: bool) {
    let mut volume = populated();
    let [panics, stuck] = [volume.offset(64 * 1024), volume.offset(128 * 1024)];
    let released = Arc::new((Mutex::new(false), Condvar::new()));
    let is_stuck = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = Arc::clone(&released);
    let wait = |pair: &(Mutex<bool>, Condvar)| {
        let guard = pair.0.lock().unwrap();
        let patience = Duration::from_secs(5);
        let (guard, _) = pair
            .1
            .wait_timeout_while(guard, patience, |set| !*set)
            .unwrap();
        *guard
    };
    volume.disk.hook = Box::new(move |offset| {
        if (stuck..stuck + 16 * CLUSTER).contains(&offset) {
            *is_stuck.0.lock().unwrap() = true;
            is_stuck.1.notify_all();
            wait(&gate);
            return Err(io::Error::from_raw_os_error(995));
        }
        if (panics..panics + 16 * CLUSTER).contains(&offset) {
            wait(&is_stuck);
            panic_with(bomb);
        }
        Ok(())
    });
    let geometry = volume.geometry;
    let source = Arc::new(Cancellable {
        disk: volume.disk,
        released,
    });
    let scanner = NtfsScanner::with_source("T:\\", source.clone(), geometry, None);

    let started = Instant::now();
    let result = scanner.scan(&Progress::default());
    assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "never cancelled"
    );
    drop(scanner);
    assert_eq!(Arc::strong_count(&source), 1);
}

#[test]
fn an_extension_with_another_sequence_is_not_merged() {
    let mut volume = TestVolume::new();
    put_spread_file(&mut volume, 100, [30, 160]);
    // Record 160 was freed and used again for the same file: the list means the old one.
    let reused = RecordBuilder::new()
        .sequence(5)
        .base(reference(100, 7))
        .non_resident(DATA, "", NonResident::plain(3, 9_000));
    volume.put(160, reused);
    let outcome = volume.scan();

    // What the base holds itself is all that is certain.
    assert_eq!(placed(&outcome.tree), expected([("one", (0, 0))]));
    assert_eq!(outcome.unreadable, 1);
    assert_eq!(orphaned(&outcome.tree), (0, 0));
}

#[test]
fn a_file_that_changes_during_the_scan_is_read_again() {
    // The extension and the base were each read before the last change.
    for (number, old) in [
        (
            160,
            RecordBuilder::new()
                .sequence(3)
                .base(reference(100, 7))
                .non_resident(DATA, "", NonResident::plain(3, 9_000)),
        ),
        (160, RecordBuilder::new().sequence(4).unused()),
        (
            100,
            RecordBuilder::new()
                .sequence(7)
                .standard_information(FILETIME, 0)
                .resident(
                    ATTRIBUTE_LIST,
                    "",
                    &list_entry(FILE_NAME, 0, reference(30, 1)),
                )
                .file_name(root(), "old name", WIN32),
        ),
    ] {
        let old = old.build();
        for times in [1, 2] {
            let mut volume = TestVolume::new();
            put_spread_file(&mut volume, 100, [30, 160]);
            volume.put_before(number, old.clone(), times);
            let outcome = volume.scan();
            assert_eq!(placed(&outcome.tree), expected(WHOLE), "{number}, {times}");
            assert_eq!(outcome.unreadable, 0, "{number}, {times}");
        }
    }
}

#[test]
fn a_file_that_grew_after_it_was_read_is_counted_once() {
    let mut volume = TestVolume::new();
    put_spread_file(&mut volume, 100, [30, 160]);
    let before =
        named(root(), "one")
            .sequence(7)
            .non_resident(DATA, "", NonResident::plain(2, 5_000));
    volume.put_before(100, before.build(), 1);
    let outcome = volume.scan();

    // As it was when it was read. The parts that came later are not strays.
    let one = expected([("one", (5_000, 2 * CLUSTER))]);
    assert_eq!(placed(&outcome.tree), one);
    assert_eq!(outcome.unreadable, 0);
    assert_eq!(orphaned(&outcome.tree), (0, 0));
}

#[test]
fn a_file_deleted_during_the_scan_is_gone() {
    let mut volume = populated();
    put_spread_file(&mut volume, 120, [32, 170]);
    // Its parts were read before, one part and the base after.
    for (number, sequence) in [(120, 8), (32, 3), (170, 5)] {
        let bytes = RecordBuilder::new().sequence(sequence).unused().build();
        let old = {
            let at = volume.offset(number * 1024) as usize;
            volume.disk.bytes[at..at + 1024].to_vec()
        };
        volume.write(number, &bytes);
        if number != 32 {
            volume.put_before(number, old, 1);
        }
    }
    let outcome = volume.scan();
    assert_eq!(entries(&outcome.tree), populated_entries());
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn an_extension_its_file_does_not_name_is_kept_apart() {
    for number in [40, 170] {
        let mut volume = TestVolume::new();
        put_spread_file(&mut volume, 100, [30, 160]);
        // One stream the file has already, one it does not have.
        let stray = RecordBuilder::new()
            .base(reference(100, 7))
            .file_name(root(), "stale", WIN32)
            .non_resident(DATA, "", NonResident::plain(3, 9_000));
        volume.put(number, stray);
        let outcome = volume.scan();
        assert_eq!(placed(&outcome.tree), expected(WHOLE), "{number}");
        assert_eq!(outcome.unreadable, 1, "{number}");
        // Its space may be that of the stream of the file: it is not counted again.
        assert_eq!(orphaned(&outcome.tree), (0, 1), "{number}");
    }
}

#[test]
fn a_stray_extension_never_shows_up_in_a_folder() {
    let mut volume = populated();
    // `folder` is there, and says nothing of further records.
    let stray = RecordBuilder::new().base(reference(150, 3)).non_resident(
        BITMAP,
        "$I30",
        NonResident::plain(5, 20_000),
    );
    volume.put(40, stray);
    let outcome = volume.scan();
    let tree = &outcome.tree;

    let folder = tree.nodes_of(reference(150, 3))[0];
    let mut names: Vec<_> = tree.children(folder).map(|id| tree.name(id)).collect();
    names.sort_unstable();
    assert_eq!(names, [&b"first"[..], b"small"]);
    assert_eq!(orphaned(tree), (5 * CLUSTER, 1));
    assert_eq!(outcome.unreadable, 1);
}

/// A file whose attribute list is stored outside of its record, in cluster 2100.
fn put_file_with_outside_list(volume: &mut TestVolume, parts: [(u64, NonResident); 2]) {
    let own = reference(100, 7);
    let mut list = [
        list_entry(STANDARD_INFORMATION, 0, own),
        list_entry(FILE_NAME, 0, own),
    ]
    .concat();
    for (number, part) in parts {
        list.extend(list_entry(DATA, part.start_vcn, reference(number, 1)));
        let record = RecordBuilder::new().base(own).non_resident(DATA, "", part);
        volume.put(number, record);
    }
    let at = (2100 * CLUSTER) as usize;
    volume.disk.bytes[at..at + list.len()].copy_from_slice(&list);
    let extent = NonResident {
        allocated: CLUSTER,
        real: list.len() as u64,
        runs: encode_runs(&[(Some(2100), 1)]),
        ..NonResident::default()
    };
    volume.put(
        100,
        RecordBuilder::new()
            .sequence(7)
            .standard_information(FILETIME, 0)
            .non_resident(ATTRIBUTE_LIST, "", extent)
            .file_name(root(), "large", WIN32),
    );
}

/// Clusters `from..to` of a stream of ten.
fn part(from: u64, to: u64) -> NonResident {
    NonResident {
        start_vcn: from,
        last_vcn: to - 1,
        allocated: 10 * CLUSTER,
        real: 40_000,
        runs: encode_runs(&[(Some(1000 + from), to - from)]),
        ..NonResident::default()
    }
}

#[test]
fn a_stream_spread_over_records_must_join_up() {
    let mut volume = TestVolume::new();
    put_file_with_outside_list(&mut volume, [(30, part(0, 6)), (160, part(6, 10))]);
    let outcome = volume.scan();
    // The clusters of the stream and the one of the list.
    let whole = expected([("large", (40_000, 11 * CLUSTER))]);
    assert_eq!(placed(&outcome.tree), whole);
    assert_eq!(outcome.unreadable, 0);

    for (case, parts) in [
        ("starts twice", [(30, part(0, 6)), (160, part(0, 10))]),
        ("a hole", [(30, part(0, 6)), (160, part(7, 10))]),
        ("an overlap", [(30, part(0, 6)), (160, part(5, 10))]),
        ("no start", [(30, part(1, 6)), (160, part(6, 10))]),
        ("no end", [(30, part(0, 6)), (160, part(6, 9))]),
    ] {
        let mut volume = TestVolume::new();
        put_file_with_outside_list(&mut volume, parts);
        let outcome = volume.scan();
        let alone = expected([("large", (0, CLUSTER))]);
        assert_eq!(placed(&outcome.tree), alone, "{case}");
        assert_eq!(outcome.unreadable, 1, "{case}");
        assert_eq!(orphaned(&outcome.tree), (0, 0), "{case}");
    }
}

#[test]
fn a_list_outside_the_record_is_read_when_in_doubt() {
    let mut volume = TestVolume::new();
    put_file_with_outside_list(&mut volume, [(30, part(0, 6)), (160, part(6, 10))]);
    let old = RecordBuilder::new()
        .base(reference(100, 7))
        .non_resident(DATA, "", part(6, 8));
    volume.put_before(160, old.build(), 1);
    let outcome = volume.scan();
    let whole = expected([("large", (40_000, 11 * CLUSTER))]);
    assert_eq!(placed(&outcome.tree), whole);
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn lists_outside_the_records_are_not_read_without_end() {
    // A thousand files share a list of the greatest length, which holds nonsense.
    const FILES: u64 = 1_100;
    let mut volume = TestVolume::with_layout(1024, CLUSTER, &[(4, 300)], 1_200);
    volume.put(24, named(root(), "healthy").resident(DATA, "", &[1; 5]));
    let clusters = 256 * 1024 / CLUSTER;
    let list = NonResident {
        last_vcn: clusters - 1,
        allocated: clusters * CLUSTER,
        real: clusters * CLUSTER,
        runs: encode_runs(&[(Some(2100), clusters)]),
        ..NonResident::default()
    };
    for number in 0..FILES {
        let file = named(root(), &format!("file {number}"));
        let file = file.non_resident(ATTRIBUTE_LIST, "", list.clone());
        volume.put(64 + number, file);
    }
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    volume.disk.hook = Box::new(move |offset| {
        if offset == 2100 * CLUSTER {
            count.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    });
    let outcome = volume.scan();

    // 256 MiB of them.
    let reads = reads.load(Ordering::Relaxed);
    assert!(reads <= 1024, "{reads} reads");
    let files = placed(&outcome.tree);
    assert_eq!(files.len() as u64, FILES + 1);
    assert_eq!(files["healthy"], (5, 0));
    assert_eq!(files["file 0"], (0, clusters * CLUSTER));
    assert_eq!(outcome.unreadable, FILES);
}

const TERABYTE: u64 = 1 << 40;

/// Two clusters on the disk that say they are a terabyte.
fn inflated() -> [NonResident; 2] {
    [
        NonResident {
            allocated: TERABYTE,
            ..NonResident::plain(2, 5_000)
        },
        NonResident {
            compressed: TERABYTE,
            ..NonResident::with_holes(SPARSE, 32, 2, 100_000)
        },
    ]
}

#[test]
fn a_file_larger_than_its_clusters_is_damaged() {
    let beyond = NonResident::plain(TOTAL_CLUSTERS + 1, 5_000);
    let [plain, sparse] = inflated();
    for (case, data) in [plain, sparse, beyond].into_iter().enumerate() {
        let mut volume = populated();
        volume.put(33, named(root(), "inflated").non_resident(DATA, "", data));
        let outcome = volume.scan();
        assert_eq!(entries(&outcome.tree), populated_entries(), "{case}");
        assert_eq!(outcome.unreadable, 1, "{case}");
    }

    // As large as the volume and as its clusters is fine.
    let mut volume = TestVolume::new();
    let data = NonResident::plain(TOTAL_CLUSTERS, 5_000);
    volume.put(33, named(root(), "large").non_resident(DATA, "", data));
    let outcome = volume.scan();
    let large = expected([("large", (5_000, TOTAL_CLUSTERS * CLUSTER))]);
    assert_eq!(placed(&outcome.tree), large);
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn a_spread_file_larger_than_its_clusters_is_kept_by_its_base_alone() {
    let own = reference(100, 1);
    let list = [
        list_entry(STANDARD_INFORMATION, 0, own),
        list_entry(FILE_NAME, 0, own),
        list_entry(DATA, 0, own),
        named_list_entry(DATA, "extra", reference(30, 1)),
    ]
    .concat();
    let [_, inflated] = inflated();
    let healthy = NonResident::with_holes(SPARSE, 32, 2, 100_000);
    let both_large = NonResident::plain(TOTAL_CLUSTERS, 100_000);
    // The base has two clusters of its stream, whatever the extension has of another.
    for (case, data, extra, clusters, unreadable) in [
        ("healthy", healthy.clone(), healthy.clone(), 4, 0),
        ("the base", inflated.clone(), healthy.clone(), 2, 1),
        ("the extension", healthy, inflated, 2, 1),
        // Each fits the volume, but not with the other.
        ("both", both_large.clone(), both_large, TOTAL_CLUSTERS, 1),
    ] {
        let mut volume = TestVolume::new();
        let base = named(root(), "spread")
            .resident(ATTRIBUTE_LIST, "", &list)
            .non_resident(DATA, "", data);
        volume.put(100, base);
        let extension = RecordBuilder::new().base(own);
        volume.put(30, extension.non_resident(DATA, "extra", extra));
        let outcome = volume.scan();
        let spread = expected([("spread", (100_000, clusters * CLUSTER))]);
        assert_eq!(placed(&outcome.tree), spread, "{case}");
        assert_eq!(outcome.unreadable, unreadable, "{case}");
    }
}

#[test]
fn a_stream_of_a_stray_extension_takes_no_more_than_its_clusters() {
    let [_, inflated] = inflated();
    let more = NonResident {
        start_vcn: 32,
        last_vcn: 35,
        runs: encode_runs(&[(Some(3_000), 4)]),
        ..NonResident::default()
    };
    let mut volume = TestVolume::new();
    let part = |name: &str, data| {
        let extension = RecordBuilder::new().base(reference(100, 1));
        extension.non_resident(DATA, name, data)
    };
    volume.put(30, part("a", inflated));
    volume.put(31, part("b", NonResident::plain(3, 10_000)));
    // Where the first stream goes on.
    volume.put(32, part("a", more));
    let outcome = volume.scan();
    let tree = &outcome.tree;
    let taken = [30, 31, 32].map(|number| {
        let nodes = tree.nodes_of(reference(number, 1));
        assert_eq!(nodes.len(), 1, "{number}");
        tree.own(nodes[0]).allocated / CLUSTER
    });
    assert_eq!(taken, [2 + 4, 3, 0]);
    assert_eq!(outcome.unreadable, 3);
}

#[test]
fn the_bitmap_decides_whether_a_record_counts() {
    // Records 101 and 103 are read with the ones between them, and look like those of files.
    let mut volume = TestVolume::new();
    for number in [100, 102, 104] {
        volume.put(number, named(root(), &format!("file {number}")));
    }
    volume.write(101, &named(root(), "file 101").build());
    let stray = NonResident::plain(3, 10_000);
    let stray = RecordBuilder::new()
        .base(reference(100, 1))
        .non_resident(DATA, "", stray);
    volume.write(103, &stray.build());
    let outcome = volume.scan();
    let files = [100, 102, 104].map(|number| (format!("file {number}"), (0, 0)));
    assert_eq!(placed(&outcome.tree), BTreeMap::from(files));
    assert_eq!(orphaned(&outcome.tree), (0, 0));
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn a_stray_extension_does_not_bring_back_a_file_the_bitmap_does_not_have() {
    let mut volume = TestVolume::new();
    volume.write(101, &named(root(), "file 101").build());
    let data = NonResident::plain(3, 10_000);
    let stray = RecordBuilder::new().base(reference(101, 1));
    volume.put(103, stray.non_resident(DATA, "", data));
    let outcome = volume.scan();
    assert_eq!(placed(&outcome.tree), BTreeMap::new());
    assert_eq!(orphaned(&outcome.tree), (3 * CLUSTER, 1));
    assert_eq!(outcome.unreadable, 1);
}

#[test]
fn a_file_that_grows_after_the_bitmap_was_read_is_whole() {
    let mut read = Vec::new();
    for max_gap_len in [8 * 1024, MAX_GAP_LEN] {
        let mut volume = TestVolume::new();
        let own = reference(70, 1);
        // Record 90 is too far from the ones in use around it to be read with them by a disk
        // that does not seek. A disk that seeks reads it.
        let list = [
            list_entry(STANDARD_INFORMATION, 0, own),
            list_entry(FILE_NAME, 0, own),
            list_entry(DATA, 0, reference(72, 1)),
            list_entry(DATA, 6, reference(90, 1)),
        ]
        .concat();
        let base = named(root(), "growing").resident(ATTRIBUTE_LIST, "", &list);
        volume.put(70, base);
        let extension = |part| {
            let extension = RecordBuilder::new().base(own);
            extension.non_resident(DATA, "", part)
        };
        volume.put(72, extension(part(0, 6)));
        volume.write(90, &extension(part(6, 10)).build());
        volume.put(110, named(root(), "another"));

        let progress = Progress::default();
        let scanner = volume.scanner(None).0.with_gap_limit(max_gap_len);
        let outcome = scanner.scan(&progress).unwrap();
        let files = expected([("growing", (40_000, 10 * CLUSTER)), ("another", (0, 0))]);
        assert_eq!(placed(&outcome.tree), files, "{max_gap_len}");
        assert_eq!(orphaned(&outcome.tree), (0, 0), "{max_gap_len}");
        assert_eq!(outcome.unreadable, 0, "{max_gap_len}");
        read.push(progress.bytes_total());
    }
    assert!(read[0] + 30 * 1024 < read[1], "{read:?}");
}

#[test]
fn long_lists_can_be_read_at_every_attempt() {
    // Each file has a list of 240 KiB, for empty streams with long names.
    const FILES: u64 = 70;
    const STREAMS: usize = 1_058;
    const IN_A_RECORD: usize = 4;
    const LIST: u64 = 60;
    const LISTS: u64 = 10_000;
    const TOTAL: u64 = LISTS + FILES * LIST;
    const RECORDS: u64 = 24_000;
    let runs = [(4, 1_900), (LISTS - 4_100, 4_100)];
    let mut volume = TestVolume::with_layout(1024, CLUSTER, &runs, RECORDS);
    volume.disk.bytes.resize((TOTAL * CLUSTER) as usize, 0);
    volume.geometry.total_clusters = TOTAL;
    let names: Vec<String> = (0..STREAMS).map(|n| format!("{n:0103}")).collect();
    let mut number = 100;
    for file in 0..FILES {
        let own = reference(24 + file, 1);
        let first = number;
        let mut list = [
            list_entry(STANDARD_INFORMATION, 0, own),
            list_entry(FILE_NAME, 0, own),
            list_entry(DATA, 0, own),
        ]
        .concat();
        for names in names.chunks(IN_A_RECORD) {
            let mut extension = RecordBuilder::new().base(own);
            for name in names {
                extension = extension.resident(DATA, name, &[]);
                list.extend(named_list_entry(DATA, name, reference(number, 1)));
            }
            volume.put(number, extension);
            number += 1;
        }
        // Empty when it is read first, when it is looked at once more and at two attempts of three.
        volume.put_before(first, vec![0; 1024], 4);

        let lcn = LISTS + file * LIST;
        let at = (lcn * CLUSTER) as usize;
        volume.disk.bytes[at..at + list.len()].copy_from_slice(&list);
        let attribute = NonResident {
            last_vcn: LIST - 1,
            allocated: LIST * CLUSTER,
            real: list.len() as u64,
            runs: encode_runs(&[(Some(lcn), LIST)]),
            ..NonResident::default()
        };
        assert!(attribute.real > (LIST - 1) * CLUSTER);
        let base = named(root(), &format!("file {file}"));
        let base = base.non_resident(ATTRIBUTE_LIST, "", attribute);
        let data = NonResident::plain(3, 10_000);
        volume.put(24 + file, base.non_resident(DATA, "", data));
    }
    assert!(number <= RECORDS);

    let (scanner, disk) = volume.scanner(None);
    let outcome = scanner.scan(&Progress::default()).unwrap();
    let before = disk.before.lock().unwrap();
    assert!(before.iter().all(|(_, _, times)| *times == 0));
    let whole = (0..FILES).map(|n| (format!("file {n}"), (10_000, (LIST + 3) * CLUSTER)));
    assert_eq!(placed(&outcome.tree), whole.collect());
    assert_eq!(outcome.unreadable, 0);
}

/// Every record from 64 to 127 is a file named after its number, with one byte.
fn dense() -> (TestVolume, BTreeMap<String, (u64, u64)>) {
    let mut volume = TestVolume::new();
    let mut files = BTreeMap::new();
    for number in 64..128 {
        let name = number.to_string();
        volume.put(number, named(root(), &name).resident(DATA, "", &[1]));
        files.insert(name, (1, 0));
    }
    (volume, files)
}

#[test]
fn a_damaged_sector_costs_only_its_record() {
    for sector in [0, 1] {
        let (mut volume, mut files) = dense();
        volume.damage(77, sector);
        files.remove("77");
        let (scanner, disk) = volume.scanner(None);
        let outcome = scanner.scan(&Progress::default()).unwrap();
        assert_eq!(placed(&outcome.tree), files);
        assert_eq!(outcome.unreadable, 1);
        // Each can take a disk many seconds.
        let failed = disk.failed_reads.load(Ordering::Relaxed);
        assert!(failed <= 3, "{failed} failed reads");
    }
}

#[test]
fn damage_where_no_record_is_in_use_costs_nothing() {
    let mut volume = populated();
    // Between two records in use, near enough to be read with them.
    volume.put(28, named(root(), "near"));
    volume.damage(26, 0);
    let mut files = populated_entries();
    files.insert("near".to_string(), (0, 0, Flags::default()));
    let outcome = volume.scan();
    assert_eq!(entries(&outcome.tree), files);
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn a_damaged_sector_with_several_records_costs_them_all() {
    let (mut volume, mut files) = dense();
    volume.geometry.bytes_per_sector = 4096;
    let at = volume.offset(76 * 1024);
    volume.disk.bad.push((at..at + 4096, CRC));
    for number in 76..80 {
        files.remove(&number.to_string());
    }
    let outcome = volume.scan();
    assert_eq!(placed(&outcome.tree), files);
    assert_eq!(outcome.unreadable, 4);
}

#[test]
fn a_damaged_split_record_costs_only_itself() {
    let mut volume = TestVolume::with_layout(4096, 1024, &[(8, 101), (300, 27)], 32);
    for (number, name) in [(24, "before"), (25, "split"), (26, "after")] {
        let record = RecordBuilder::with_size(4096)
            .standard_information(FILETIME, 0)
            .file_name(root(), name, WIN32);
        volume.put(number, record);
    }
    // In its second part.
    volume.damage(25, 5);
    let outcome = volume.scan();
    let others = expected([("before", (0, 0)), ("after", (0, 0))]);
    assert_eq!(placed(&outcome.tree), others);
    assert_eq!(outcome.unreadable, 1);
}

#[test]
fn a_disk_with_too_much_damage_ends_the_scan() {
    let mut volume = TestVolume::with_layout(1024, CLUSTER, &[(4, 256)], 1024);
    for number in 16..1024 {
        volume.put(number, named(root(), &number.to_string()));
    }
    let at = volume.offset(16 * 1024);
    // ERROR_IO_DEVICE, as from a drive that no longer works.
    volume.disk.bad.push((at..at + 1008 * 1024, 1117));
    let (_folder, fallback) = fallback_folder();
    match volume.scanner(Some(fallback)).0.scan(&Progress::default()) {
        Err(ScanError::Io(error)) => assert_eq!(error.raw_os_error(), Some(1117)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn errors_keep_their_code_wherever_they_happen() {
    // Without record 0 and the bitmap there is nothing to go on with, whatever the reason.
    // Among the codes, "access denied" and "not ready".
    for at in [4 * CLUSTER, 2000 * CLUSTER] {
        for code in [5, 21, 1167] {
            let mut volume = populated();
            volume.disk.bad.push((at..at + 16 * CLUSTER, code));
            let (_folder, fallback) = fallback_folder();
            let scanner = volume.scanner(Some(fallback)).0;
            match scanner.scan(&Progress::default()) {
                Err(ScanError::Io(error)) => assert_eq!(error.raw_os_error(), Some(code)),
                other => panic!("{at} {code}: {other:?}"),
            }
        }
    }
}

#[test]
fn a_drive_that_is_not_there_is_an_error() {
    let missing = ('A'..='Z')
        .rev()
        .map(|letter| format!("{letter}:\\"))
        .find(|root| std::fs::metadata(root).is_err())
        .expect("a letter that is not in use");
    match open_volume(&missing).map(|_| ()) {
        Err(ScanError::Io(error)) => assert!(error.raw_os_error().is_some()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_question_at_the_start_can_be_cancelled() {
    let mut volume = populated();
    let progress = Arc::new(Progress::default());
    let released = Arc::new((Mutex::new(false), Condvar::new()));
    let (watched, gate) = (Arc::clone(&progress), Arc::clone(&released));
    volume.disk.query_hook = Box::new(move |question| {
        if question == "journal" {
            watched.cancel();
            let open = gate.0.lock().unwrap();
            let patience = Duration::from_secs(5);
            drop(gate.1.wait_timeout_while(open, patience, |open| !*open));
        }
    });
    let geometry = volume.geometry;
    let source = Arc::new(Cancellable {
        disk: volume.disk,
        released,
    });
    let scanner = NtfsScanner::with_source("T:\\", source.clone(), geometry, None);
    let started = Instant::now();
    let result = scanner.scan(&progress);
    assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "never cancelled"
    );
    assert!(!source.disk.asked.lock().unwrap().contains(&"read"));
}

#[test]
fn a_scan_cancelled_at_the_very_end_is_cancelled() {
    let mut volume = populated();
    let progress = Arc::new(Progress::default());
    let watched = Arc::clone(&progress);
    // Asked for once the tree is there.
    volume.disk.query_hook = Box::new(move |question| {
        if question == "volume id" {
            watched.cancel();
        }
    });
    let result = volume.scanner(None).0.scan(&progress);
    assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
}

#[test]
fn an_empty_slot_that_should_hold_a_record_is_unreadable() {
    let mut volume = populated();
    volume.set_in_use(33);
    // Deleted since the bitmap was read, which is how things go.
    volume.put(34, named(root(), "deleted").unused());
    let outcome = volume.scan();
    assert_eq!(entries(&outcome.tree), populated_entries());
    assert_eq!(outcome.unreadable, 1);
}

#[test]
fn a_record_that_was_just_being_written_is_read_again() {
    let mut torn = named(root(), "new").build();
    torn[510] ^= 1;
    for before in [vec![0; 1024], torn] {
        let mut volume = populated();
        volume.put(33, named(root(), "new"));
        volume.put_before(33, before, 1);
        let mut files = populated_entries();
        files.insert("new".to_string(), (0, 0, Flags::default()));
        let outcome = volume.scan();
        assert_eq!(entries(&outcome.tree), files);
        assert_eq!(outcome.unreadable, 0);
    }
}

#[test]
fn a_stray_extension_cannot_count_the_data_of_a_file_again() {
    let mut volume = populated();
    // `large` has its data in its own record.
    let stray = RecordBuilder::new().base(reference(100, 1)).non_resident(
        DATA,
        "",
        NonResident::plain(3, 10_000),
    );
    volume.put(40, stray);
    let outcome = volume.scan();
    assert_eq!(orphaned(&outcome.tree), (0, 1));
    assert_eq!(outcome.unreadable, 1);
}

#[test]
fn a_fallback_is_told_before_it_begins() {
    let mut volume = populated();
    volume.geometry.bytes_per_cluster = 3000;
    let told = Arc::new(Mutex::new(Vec::new()));
    let list = Arc::clone(&told);
    // Even if the folders cannot be scanned either.
    let folders = WalkScanner {
        root: fallback_folder().0.path().join("gone"),
        threads: 1,
    };
    let scanner = volume.scanner(Some(folders)).0.on_fallback(move |reason| {
        list.lock().unwrap().push(reason.to_string());
    });
    assert!(scanner.scan(&Progress::default()).is_err());
    let told = told.lock().unwrap();
    assert_eq!(told.len(), 1);
    assert!(told[0].starts_with("not supported"), "{told:?}");
}

/// ERROR_ACCESS_DENIED, ERROR_HANDLE_EOF, one that has no name, and less than was asked for.
const FAILURES: [Option<i32>; 5] = [Some(CRC), Some(5), Some(38), Some(9_999), None];

#[test]
fn a_read_that_fails_once_costs_nothing() {
    for code in FAILURES {
        let (mut volume, files) = dense();
        volume.damage_at_first(77, code, 1);
        let outcome = volume.scan();
        assert_eq!(placed(&outcome.tree), files, "{code:?}");
        assert_eq!(outcome.unreadable, 0, "{code:?}");
    }
}

#[test]
fn whatever_the_error_a_place_costs_only_its_record() {
    for code in FAILURES {
        let (mut volume, mut files) = dense();
        volume.damage_at_first(77, code, usize::MAX);
        files.remove("77");
        let outcome = volume.scan();
        assert_eq!(placed(&outcome.tree), files, "{code:?}");
        assert_eq!(outcome.unreadable, 1, "{code:?}");
    }
}

#[test]
fn a_split_record_is_tried_as_often_as_others() {
    for code in FAILURES {
        let mut volume = TestVolume::with_layout(4096, 1024, &[(8, 101), (300, 27)], 32);
        let record = RecordBuilder::with_size(4096)
            .standard_information(FILETIME, 0)
            .file_name(root(), "split", WIN32);
        volume.put(25, record);
        volume.damage_at_first(25, code, 1);
        let outcome = volume.scan();
        let files = expected([("split", (0, 0))]);
        assert_eq!(placed(&outcome.tree), files, "{code:?}");
        assert_eq!(outcome.unreadable, 0, "{code:?}");
    }
}

#[test]
fn cancelling_wins_over_the_errors_it_meets() {
    // While a damaged place is read again, and in the read that fails.
    for reads_before in [0, 1] {
        let (mut volume, _) = dense();
        let (at, end) = (volume.offset(64 * 1024), volume.offset(127 * 1024));
        let progress = Arc::new(Progress::default());
        let watched = Arc::clone(&progress);
        let reads = AtomicUsize::new(0);
        volume.disk.hook = Box::new(move |offset| {
            if !(at..end).contains(&offset) {
                return Ok(());
            }
            if reads.fetch_add(1, Ordering::Relaxed) == reads_before {
                // The rest of the table has been collected by then.
                std::thread::sleep(Duration::from_millis(100));
                watched.cancel();
            }
            Err(io::Error::from_raw_os_error(CRC))
        });
        let result = volume.scanner(None).0.scan(&progress);
        assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
    }
}

#[test]
fn a_record_named_in_a_list_elsewhere_must_be_there() {
    let mut volume = TestVolume::new();
    put_file_with_outside_list(&mut volume, [(30, part(0, 6)), (160, part(6, 10))]);
    add_to_outside_list(
        &mut volume,
        &named_list_entry(DATA, "extra", reference(40, 1)),
    );
    let outcome = volume.scan();
    // The streams that are there join up, but one is missing.
    assert_eq!(placed(&outcome.tree), expected([("large", (0, CLUSTER))]));
    assert_eq!(outcome.unreadable, 1);
}

/// Appends to the list of the file from [`put_file_with_outside_list`].
fn add_to_outside_list(volume: &mut TestVolume, entry: &[u8]) {
    let at = (2100 * CLUSTER) as usize;
    let end = at + 4 * 0x20;
    volume.disk.bytes[end..end + entry.len()].copy_from_slice(entry);
    let extent = NonResident {
        allocated: CLUSTER,
        real: (end - at + entry.len()) as u64,
        runs: encode_runs(&[(Some(2100), 1)]),
        ..NonResident::default()
    };
    let base = RecordBuilder::new()
        .sequence(7)
        .standard_information(FILETIME, 0)
        .non_resident(ATTRIBUTE_LIST, "", extent)
        .file_name(root(), "large", WIN32);
    volume.put(100, base);
}

#[test]
fn records_must_hold_what_the_list_says() {
    let own = reference(100, 7);
    let extension = || {
        RecordBuilder::new()
            .sequence(2)
            .base(own)
            .file_name(root(), "two", WIN32)
    };
    let stream = || NonResident::plain(1, 9);
    for (case, other) in [
        (
            "another name",
            extension()
                .file_name(root(), "three", WIN32)
                .non_resident(DATA, "other", stream()),
        ),
        (
            "another type",
            extension()
                .file_name(root(), "three", WIN32)
                .non_resident(BITMAP, "extra", stream()),
        ),
        ("one less", extension().file_name(root(), "three", WIN32)),
        (
            "one more",
            extension()
                .non_resident(DATA, "extra", stream())
                .non_resident(DATA, "more", stream()),
        ),
    ] {
        let other = other.build();
        let mut volume = TestVolume::new();
        put_spread_file(&mut volume, 100, [30, 160]);
        volume.put_before(30, other.clone(), 1);
        let outcome = volume.scan();
        assert_eq!(placed(&outcome.tree), expected(WHOLE), "{case}");
        assert_eq!(outcome.unreadable, 0, "{case}");

        let mut volume = TestVolume::new();
        put_spread_file(&mut volume, 100, [30, 160]);
        volume.put_before(30, other, usize::MAX);
        let outcome = volume.scan();
        let alone = expected([("one", (0, 0))]);
        assert_eq!(placed(&outcome.tree), alone, "{case}");
        assert_eq!(outcome.unreadable, 1, "{case}");
    }
}

#[test]
fn parts_must_start_where_the_list_says() {
    let mut volume = TestVolume::new();
    put_file_with_outside_list(&mut volume, [(30, part(0, 6)), (160, part(6, 10))]);
    // They join up, and yet are not those of the list.
    for (number, part) in [(30, part(0, 5)), (160, part(5, 10))] {
        let record = RecordBuilder::new()
            .base(reference(100, 7))
            .non_resident(DATA, "", part);
        volume.put(number, record);
    }
    let outcome = volume.scan();
    assert_eq!(placed(&outcome.tree), expected([("large", (0, CLUSTER))]));
    assert_eq!(outcome.unreadable, 1);
}

#[test]
fn a_file_that_can_be_read_in_the_end_is_whole() {
    // The base, and one of the others: each is lost at first.
    for lost in [100, 30, 160] {
        let mut volume = TestVolume::new();
        put_spread_file(&mut volume, 100, [30, 160]);
        // The read of its stretch, and the one of the record alone.
        volume.damage_at_first(lost, Some(CRC), 2);
        let outcome = volume.scan();
        assert_eq!(placed(&outcome.tree), expected(WHOLE), "{lost}");
        assert_eq!(orphaned(&outcome.tree), (0, 0), "{lost}");
        assert_eq!(outcome.unreadable, 0, "{lost}");
    }
}

/// A disk that several scans share. The reads of a scan that has been cancelled end; those of
/// the others wait until that has happened.
struct Shared {
    disk: Disk,
    /// The scans that have begun to read.
    reading: Mutex<BTreeSet<usize>>,
    /// Whether each scan has been cancelled.
    cancelled: Mutex<Vec<bool>>,
    changed: Condvar,
}

struct OneOfThem<'a>(&'a Shared, usize);

impl BlockSource for Shared {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.disk.read_at(offset, buf)
    }
}

impl BlockSource for OneOfThem<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let Self(shared, own) = self;
        shared.reading.lock().unwrap().insert(*own);
        let patience = Duration::from_secs(5);
        let none = |cancelled: &mut Vec<bool>| !cancelled.contains(&true);
        let cancelled = shared.cancelled.lock().unwrap();
        let (cancelled, _) = shared
            .changed
            .wait_timeout_while(cancelled, patience, none)
            .unwrap();
        if cancelled[*own] {
            return Err(io::Error::from_raw_os_error(995));
        }
        drop(cancelled);
        shared.disk.read_at(offset, buf)
    }
}

impl VolumeReader for OneOfThem<'_> {
    fn volume_id(&self) -> u64 {
        VOLUME_ID
    }

    fn journal_position(&self) -> Option<Cursor> {
        None
    }

    fn cancel_reads(&self) {
        self.0.cancelled.lock().unwrap()[self.1] = true;
        self.0.changed.notify_all();
    }

    fn for_one_scan(&self) -> Box<dyn VolumeReader + '_> {
        self.0.for_one_scan()
    }
}

impl VolumeReader for Shared {
    fn volume_id(&self) -> u64 {
        VOLUME_ID
    }

    fn journal_position(&self) -> Option<Cursor> {
        None
    }

    fn cancel_reads(&self) {
        self.cancelled.lock().unwrap().fill(true);
        self.changed.notify_all();
    }

    fn for_one_scan(&self) -> Box<dyn VolumeReader + '_> {
        let mut cancelled = self.cancelled.lock().unwrap();
        cancelled.push(false);
        Box::new(OneOfThem(self, cancelled.len() - 1))
    }
}

#[test]
fn a_volume_serves_several_scans_and_each_is_cancelled_alone() {
    let volume = populated();
    let geometry = volume.geometry;
    let shared = Arc::new(Shared {
        disk: volume.disk,
        reading: Mutex::default(),
        cancelled: Mutex::default(),
        changed: Condvar::new(),
    });
    let scan = |progress: Arc<Progress>| {
        let source = Arc::clone(&shared) as Arc<dyn VolumeReader>;
        let scanner = NtfsScanner::with_source("T:\\", source, geometry, None);
        std::thread::spawn(move || scanner.scan(&progress))
    };
    let progress = Arc::new(Progress::default());
    let (one, other) = (scan(Arc::clone(&progress)), scan(Arc::default()));
    while shared.reading.lock().unwrap().len() < 2 {
        std::thread::sleep(Duration::from_millis(1));
    }
    let started = Instant::now();
    progress.cancel();
    assert!(matches!(one.join().unwrap(), Err(ScanError::Cancelled)));
    let outcome = other.join().unwrap().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "never cancelled"
    );
    assert_eq!(entries(&outcome.tree), populated_entries());
}
