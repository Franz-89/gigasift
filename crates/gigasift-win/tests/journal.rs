//! Refreshing a scan from the change journal, on volumes that exist only in memory and with a
//! made-up source of changes.

#![cfg(windows)]

#[allow(dead_code)]
#[path = "support/record_builder.rs"]
mod record_builder;
#[allow(dead_code)]
#[path = "support/test_volume.rs"]
mod test_volume;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gigasift_core::change::{OwnedLink, OwnedRecord};
use gigasift_core::record::{Flags, Record};
use gigasift_core::scan::{FullScanReason, Progress, Refresh, ScanError, ScanOutcome, Scanner};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::{NodeId, Own, Totals, Tree, TreeBuilder};
use gigasift_win::ntfs::journal::{ChangeSource, Cursor, Found, JournalInfo, refresh_tree};
use gigasift_win::ntfs::layout::BlockSource;
use gigasift_win::ntfs::reader::VolumeReader;
use gigasift_win::scanner::NtfsScanner;
use record_builder::*;
use test_volume::*;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DEV_NOT_EXIST, ERROR_FILE_INVALID, ERROR_INVALID_FUNCTION,
    ERROR_INVALID_PARAMETER, ERROR_NOT_READY,
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, USN_REASON_CLOSE,
    USN_REASON_DATA_EXTEND, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_HARD_LINK_CHANGE, USN_REASON_NAMED_DATA_EXTEND, USN_REASON_RENAME_NEW_NAME,
    USN_REASON_RENAME_OLD_NAME, USN_REASON_REPARSE_POINT_CHANGE,
};

const GREW: u32 = USN_REASON_DATA_EXTEND | USN_REASON_CLOSE;
const CREATED: u32 = USN_REASON_FILE_CREATE | USN_REASON_CLOSE;
const DELETED: u32 = USN_REASON_FILE_DELETE | USN_REASON_CLOSE;
/// Records of the files that are there only so that the others are not among the largest.
const BALLAST: std::ops::Range<u64> = 200..460;

fn entry(
    version: u16,
    usn: i64,
    file: u64,
    parent: u64,
    reason: u32,
    name: &str,
) -> (i64, Vec<u8>) {
    let (parent_at, reason_at, name_at, header) = match version {
        2 => (16, 40, 56, 60),
        _ => (24, 56, 72, 76),
    };
    let name: Vec<u8> = utf16(name).iter().flat_map(|u| u.to_le_bytes()).collect();
    let length = (header + name.len()).next_multiple_of(8);
    let mut bytes = vec![0; length];
    put32(&mut bytes, 0, length as u32);
    put16(&mut bytes, 4, version);
    put64(&mut bytes, 8, file);
    put64(&mut bytes, parent_at, parent);
    put64(&mut bytes, reason_at - 16, usn as u64);
    put32(&mut bytes, reason_at, reason);
    put16(&mut bytes, name_at, name.len() as u16);
    put16(&mut bytes, name_at + 2, header as u16);
    bytes[header..header + name.len()].copy_from_slice(&name);
    (usn, bytes)
}

/// A volume large enough to have files that only the journal can point to.
fn volume() -> TestVolume {
    let runs = [(4, 48), (900, 48), (300, 32)];
    let mut volume = TestVolume::with_layout(1024, CLUSTER, &runs, 512);
    for number in BALLAST {
        let record = named(root(), &format!("ballast {number}")).non_resident(
            DATA,
            "",
            NonResident::plain(100, 100 * CLUSTER),
        );
        volume.put(number, record);
    }
    volume
}

fn folder(number: u64, sequence: u16, parent: u64, name: &str, index: u64) -> (u64, RecordBuilder) {
    let record = RecordBuilder::new()
        .sequence(sequence)
        .directory()
        .standard_information(FILETIME, 0)
        .file_name(parent, name, WIN32)
        .non_resident(
            INDEX_ALLOCATION,
            "$I30",
            NonResident::plain(index, index * CLUSTER),
        );
    (number, record)
}

fn put_folder(volume: &mut TestVolume, (number, record): (u64, RecordBuilder)) {
    volume.put(number, record);
}

/// Everything a tree says about each entry, by its path.
type Entry = (u64, Own, Flags, Totals, Option<u64>);

fn everything(tree: &Tree) -> BTreeMap<String, Entry> {
    let mut all = BTreeMap::new();
    let mut pending = vec![tree.root()];
    while let Some(id) = pending.pop() {
        let names = tree.path(id).into_iter().skip(1);
        let path: Vec<_> = names.map(String::from_utf8_lossy).collect();
        let entry = (
            tree.file_id(id),
            tree.own(id),
            tree.flags(id),
            tree.totals(id),
            tree.adopted_parent_id(id),
        );
        assert!(
            all.insert(path.join("/"), entry).is_none(),
            "one path twice"
        );
        pending.extend(tree.children(id));
    }
    assert_eq!(all.len(), tree.len(), "entries out of reach of the root");
    all
}

/// Refreshes `old` against the volume as it is in `now`, with these journal entries.
fn refresh(
    old: &mut ScanOutcome,
    mut now: TestVolume,
    entries: Vec<(i64, Vec<u8>)>,
) -> Result<Refresh, ScanError> {
    now.disk.entries = entries;
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    let scanner = now.scanner(None).0.with_refresh_limits(NO_PAUSES, MANY);
    scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default())
}

/// The refreshes of the tests do not wait between two looks at a file.
const NO_PAUSES: [Duration; 2] = [Duration::ZERO; 2];
/// More records read again than any test needs.
const MANY: usize = 20_000;

fn cursor(meta: &SnapshotMeta) -> (u64, i64) {
    let cursor = Cursor::from_bytes(&meta.cursor).unwrap();
    (cursor.journal_id, cursor.next_usn)
}

#[test]
fn create_grow_rename_move_delete_match_a_full_scan() {
    let docs = reference(150, 3);
    let other = reference(151, 1);
    let gone = reference(152, 1);

    let before = || {
        let mut v = volume();
        put_folder(&mut v, folder(150, 3, root(), "docs", 1));
        put_folder(&mut v, folder(151, 1, root(), "other", 1));
        put_folder(&mut v, folder(152, 1, docs, "gone", 1));
        v.put(24, named(docs, "grows").resident(DATA, "", &[1; 100]));
        v.put(25, named(docs, "old name").resident(DATA, "", &[1; 5]));
        v.put(26, named(docs, "moves").resident(DATA, "", &[1; 6]));
        v.put(27, named(docs, "doomed").resident(DATA, "", &[1; 7]));
        v.put(28, named(gone, "doomed too").resident(DATA, "", &[1; 8]));
        v.put(
            29,
            named(docs, "kept link").file_name(other, "lost link", WIN32),
        );
        put_spread_file(&mut v, 100, [30, 160]);
        v
    };
    let after = || {
        let mut v = volume();
        // One entry more has grown the index of this folder.
        put_folder(&mut v, folder(150, 3, root(), "docs", 2));
        put_folder(&mut v, folder(151, 1, root(), "other", 3));
        v.put(
            24,
            named(docs, "grows").non_resident(DATA, "", NonResident::plain(4, 15_000)),
        );
        v.put(25, named(docs, "new name").resident(DATA, "", &[1; 5]));
        v.put(26, named(other, "moves").resident(DATA, "", &[1; 6]));
        v.put(29, named(docs, "kept link"));
        v.put(40, named(docs, "created").resident(DATA, "", &[1; 9]));
        put_folder(&mut v, folder(41, 1, other, "made", 1));
        v.put(
            42,
            named(reference(41, 1), "inside").resident(DATA, "", &[1; 10]),
        );
        put_spread_file(&mut v, 100, [30, 160]);
        // The part with the size is the one that changed.
        v.put(
            160,
            RecordBuilder::new()
                .sequence(4)
                .base(reference(100, 7))
                .non_resident(DATA, "", NonResident::with_holes(COMPRESSED, 48, 6, 90_000)),
        );
        v
    };
    let (old, new) = (reference(25, 1), reference(29, 1));
    let entries = vec![
        entry(2, 5_000, reference(24, 1), docs, GREW, "grows"),
        entry(3, 5_001, old, docs, USN_REASON_RENAME_OLD_NAME, "old name"),
        entry(3, 5_002, old, docs, USN_REASON_RENAME_NEW_NAME, "new name"),
        entry(
            2,
            5_003,
            reference(26, 1),
            docs,
            USN_REASON_RENAME_OLD_NAME,
            "moves",
        ),
        entry(
            2,
            5_004,
            reference(26, 1),
            other,
            USN_REASON_RENAME_NEW_NAME,
            "moves",
        ),
        entry(3, 5_005, reference(27, 1), docs, DELETED, "doomed"),
        entry(2, 5_006, reference(28, 1), gone, DELETED, "doomed too"),
        entry(2, 5_007, gone, docs, DELETED, "gone"),
        entry(
            2,
            5_008,
            new,
            other,
            USN_REASON_HARD_LINK_CHANGE,
            "lost link",
        ),
        entry(3, 5_009, reference(40, 1), docs, CREATED, "created"),
        entry(2, 5_010, reference(41, 1), other, CREATED, "made"),
        entry(
            2,
            5_011,
            reference(42, 1),
            reference(41, 1),
            CREATED,
            "inside",
        ),
        entry(2, 5_012, reference(100, 7), root(), GREW, "one"),
        // Made and deleted between the two scans.
        entry(2, 5_013, reference(43, 1), docs, CREATED, "brief"),
        entry(2, 5_014, reference(43, 1), docs, DELETED, "brief"),
    ];

    let mut old = before().scan();
    let expected = after().scan();
    let refreshed = refresh(&mut old, after(), entries).unwrap();

    // Twelve files, and two more folders that are only named as the parent of one.
    assert!(
        matches!(refreshed, Refresh::Updated { changed: 14 }),
        "{refreshed:?}"
    );
    assert_eq!(everything(&old.tree), everything(&expected.tree));
    assert_eq!(cursor(&old.meta), (77, 10_000));
}

#[test]
fn a_file_that_gained_an_attribute_list_outside_its_record_is_put_together() {
    let before = || {
        let mut v = volume();
        v.put(24, named(root(), "file").resident(DATA, "", &[1; 10]));
        v
    };
    let after = || {
        let mut v = volume();
        let own = reference(24, 1);
        let list = [
            list_entry(STANDARD_INFORMATION, 0, own),
            list_entry(FILE_NAME, 0, own),
            list_entry(DATA, 0, reference(170, 1)),
        ]
        .concat();
        let at = 3_000 * CLUSTER as usize;
        v.disk.bytes[at..at + list.len()].copy_from_slice(&list);
        let attribute = NonResident {
            last_vcn: 0,
            allocated: CLUSTER,
            real: list.len() as u64,
            runs: encode_runs(&[(Some(3_000), 1)]),
            ..NonResident::default()
        };
        v.put(
            24,
            named(root(), "file").non_resident(ATTRIBUTE_LIST, "", attribute),
        );
        v.put(
            170,
            RecordBuilder::new()
                .base(own)
                .non_resident(DATA, "", NonResident::plain(7, 25_000)),
        );
        v
    };
    let mut old = before().scan();
    let expected = after().scan();
    let entries = vec![entry(2, 5_000, reference(24, 1), root(), GREW, "file")];
    refresh(&mut old, after(), entries).unwrap();

    let all = everything(&old.tree);
    assert_eq!(all, everything(&expected.tree));
    assert_eq!(all["file"].1.logical, 25_000);
}

/// File 24 with its attribute list in cluster 3,000, which names `named` as the record with its
/// data. Records 170 and 171 both say they are that, with sizes of their own.
fn listed_outside(listed: u64) -> TestVolume {
    let mut v = volume();
    let list = list_naming(listed);
    let at = 3_000 * CLUSTER as usize;
    v.disk.bytes[at..at + list.len()].copy_from_slice(&list);
    let attribute = NonResident {
        last_vcn: 0,
        allocated: CLUSTER,
        real: list.len() as u64,
        runs: encode_runs(&[(Some(3_000), 1)]),
        ..NonResident::default()
    };
    v.put(
        24,
        named(root(), "file").non_resident(ATTRIBUTE_LIST, "", attribute),
    );
    for (number, size) in [(170, 25_000), (171, 90_000)] {
        let data = NonResident::plain(size / CLUSTER + 1, size);
        let extension = RecordBuilder::new().base(reference(24, 1));
        v.put(number, extension.non_resident(DATA, "", data));
    }
    v
}

fn list_naming(extension: u64) -> Vec<u8> {
    let own = reference(24, 1);
    [
        list_entry(STANDARD_INFORMATION, 0, own),
        list_entry(FILE_NAME, 0, own),
        list_entry(DATA, 0, reference(extension, 1)),
    ]
    .concat()
}

/// A scan of file 24 before it grew, prepared and refreshed against `now`, whose journal ends
/// at 10,000 when the refresh is prepared. Returns the size the file has then.
fn prepared_refresh(mut now: TestVolume, entry_at: i64) -> (u64, (u64, i64), Arc<Disk>) {
    let mut before = volume();
    before.put(24, named(root(), "file").resident(DATA, "", &[1; 10]));
    let mut old = before.scan();
    now.disk.entries = vec![entry(2, entry_at, reference(24, 1), root(), GREW, "file")];
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    // The boot sector is handed out at once, and the next read is the one that waits.
    now.disk.hook = Box::new(|offset| {
        assert_ne!(offset, 0);
        Ok(())
    });
    // Long enough to notice that one was made.
    let pauses = [Duration::from_secs(20); 2];
    let (scanner, disk) = now.scanner(None);
    let scanner = scanner.with_refresh_limits(pauses, MANY);
    let progress = Progress::default();
    let started = Instant::now();
    let prepared = scanner.prepare(&progress).unwrap();
    assert_eq!(*disk.asked.lock().unwrap(), ["journal", "read"]);
    let result = prepared.refresh(&mut old.tree, &mut old.meta, &progress);
    assert_eq!(result.unwrap(), Refresh::Updated { changed: 1 });
    assert!(started.elapsed() < Duration::from_secs(20));
    let file = old.tree.own(node(&old.tree, reference(24, 1)));
    (file.logical, cursor(&old.meta), disk)
}

fn times_read(disk: &Disk, record: u64) -> usize {
    let read = disk.record_reads.lock().unwrap();
    read.iter().filter(|&&number| number == record).count()
}

#[test]
fn a_prepared_refresh_reads_each_file_once() {
    let (size, cursor, disk) = prepared_refresh(listed_outside(171), 5_000);
    assert_eq!((size, cursor), (90_000, (77, 10_000)));
    assert_eq!((times_read(&disk, 24), times_read(&disk, 171)), (1, 1));
}

#[test]
fn a_list_that_changed_since_the_preparation_is_read_again() {
    let now = listed_outside(171);
    // Not written to the disk yet, although the journal tells of it. What the old list says is
    // still true of the records.
    let stale = (3_000 * CLUSTER, list_naming(170), 1);
    *now.disk.before.lock().unwrap() = vec![stale];
    let (size, cursor, _) = prepared_refresh(now, 10_500);
    assert_eq!((size, cursor), (90_000, (77, 10_501)));
}

#[test]
fn what_does_not_fit_after_a_preparation_is_read_again_without_a_pause() {
    let mut now = listed_outside(171);
    free(&mut now, 170);
    let stale = (3_000 * CLUSTER, list_naming(170), 1);
    *now.disk.before.lock().unwrap() = vec![stale];
    let (size, cursor, _) = prepared_refresh(now, 5_000);
    assert_eq!((size, cursor), (90_000, (77, 10_000)));
}

/// Refreshes a scan as a saved one is, and says whether that could be prepared.
fn refresh_preparing(
    scanner: &NtfsScanner,
    old: &mut ScanOutcome,
    progress: &Progress,
) -> (bool, Result<Refresh, ScanError>) {
    match scanner.prepare(progress) {
        Some(prepared) => {
            let result = prepared.refresh(&mut old.tree, &mut old.meta, progress);
            (true, result)
        }
        None => {
            let result = scanner.refresh(&mut old.tree, &mut old.meta, progress);
            (false, result)
        }
    }
}

#[test]
fn a_preparation_that_fails_or_is_cancelled_changes_nothing() {
    let refreshed = |change: fn(&mut TestVolume), cancel: bool| {
        let mut old = listed_outside(170).scan();
        let mut now = listed_outside(170);
        change(&mut now);
        let (scanner, _) = now.scanner(None);
        let progress = Progress::default();
        if cancel {
            progress.cancel();
        }
        let (prepared, result) = refresh_preparing(&scanner, &mut old, &progress);
        assert!(!prepared);
        result
    };
    let no_journal = refreshed(|v| v.disk.journal = None, false);
    let needed = Refresh::FullScanNeeded(FullScanReason::NotSupported);
    assert_eq!(no_journal.unwrap(), needed);

    let damaged = refreshed(|v| v.disk.bad = vec![(0..5 * CLUSTER, CRC)], false);
    assert_eq!(damaged.unwrap(), Refresh::Updated { changed: 0 });

    let cancelled = refreshed(|_| (), true);
    assert!(matches!(cancelled, Err(ScanError::Cancelled)));
}

type ControlHook = Box<dyn Fn(u32) -> io::Result<()> + Send + Sync>;

/// A volume with a new file, whose `broken` control codes fail with `error`, or panic without
/// one: always, or only until the volume is asked for its id a second time, as it is when it is
/// opened anew.
fn failing(broken: &'static [u32], error: Option<u32>, always: bool) -> TestVolume {
    let mut now = volume();
    now.put(24, named(root(), "new").resident(DATA, "", &[1; 5]));
    now.disk.entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "new")];
    let times_opened = Arc::new(AtomicUsize::new(0));
    let opened = Arc::clone(&times_opened);
    now.disk.query_hook = Box::new(move |what| {
        if what == "volume id" {
            opened.fetch_add(1, Ordering::Relaxed);
        }
    });
    let hook: ControlHook = Box::new(move |code| {
        if broken.contains(&code) && (always || times_opened.load(Ordering::Relaxed) < 2) {
            let error = error.expect("a panic that was asked for");
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        Ok(())
    });
    now.disk.control_hook = hook;
    now
}

/// What a handle that is of no use any more can answer, or a bug.
const FAILURES: [Option<u32>; 7] = [
    Some(ERROR_NOT_READY),
    Some(ERROR_FILE_INVALID),
    Some(ERROR_DEV_NOT_EXIST),
    Some(ERROR_INVALID_FUNCTION),
    Some(ERROR_INVALID_PARAMETER),
    Some(ERROR_ACCESS_DENIED),
    None,
];
const CONTROLS: [&[u32]; 4] = [
    &[FSCTL_QUERY_USN_JOURNAL],
    &[FSCTL_READ_USN_JOURNAL],
    &[FSCTL_GET_NTFS_FILE_RECORD],
    &[
        FSCTL_QUERY_USN_JOURNAL,
        FSCTL_READ_USN_JOURNAL,
        FSCTL_GET_NTFS_FILE_RECORD,
    ],
];

#[test]
fn a_prepared_volume_that_stops_answering_is_opened_anew() {
    let expected = failing(&[], None, false).scan();
    for broken in CONTROLS {
        for error in FAILURES {
            let scanner = failing(broken, error, false).scanner(None).0;
            let mut old = volume().scan();
            let (prepared, result) = refresh_preparing(&scanner, &mut old, &Progress::default());
            assert!(prepared);
            // The file and its folder.
            assert_eq!(result.unwrap(), Refresh::Updated { changed: 2 });
            assert_eq!(everything(&old.tree), everything(&expected.tree));
            assert_eq!(old.tree.nodes_of(reference(24, 1)).len(), 1);
        }
    }
}

#[test]
fn a_volume_that_is_gone_after_the_preparation_fails_as_without_one() {
    for broken in CONTROLS {
        for error in FAILURES {
            let scanner = failing(broken, error, true).scanner(None).0;
            let mut old = volume().scan();
            let before = (everything(&old.tree), old.meta.clone());
            let (prepared, result) = refresh_preparing(&scanner, &mut old, &Progress::default());
            assert!(prepared);
            assert_eq!((everything(&old.tree), old.meta.clone()), before);

            let scanner = failing(broken, error, true).scanner(None).0;
            let plain = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());
            assert!(!matches!(plain, Ok(Refresh::Updated { .. })), "{plain:?}");
            assert_eq!(format!("{result:?}"), format!("{plain:?}"));
            if error == Some(ERROR_NOT_READY) && broken != CONTROLS[2] {
                assert!(matches!(result, Err(ScanError::NotFound)), "{result:?}");
            }
        }
    }
}

#[test]
fn reused_record_number_removes_the_old_file() {
    let docs = reference(150, 3);
    let before = || {
        let mut v = volume();
        put_folder(&mut v, folder(150, 3, root(), "docs", 1));
        v.put(25, named(docs, "victim").resident(DATA, "", &[1; 5]));
        v
    };
    let after = || {
        let mut v = volume();
        put_folder(&mut v, folder(150, 3, root(), "docs", 1));
        v.put(
            25,
            named(root(), "successor")
                .sequence(2)
                .resident(DATA, "", &[1; 6]),
        );
        v
    };
    let entries = vec![
        entry(2, 5_000, reference(25, 1), docs, DELETED, "victim"),
        entry(2, 5_001, reference(25, 2), root(), CREATED, "successor"),
    ];
    let mut old = before().scan();
    let expected = after().scan();
    refresh(&mut old, after(), entries).unwrap();

    assert_eq!(everything(&old.tree), everything(&expected.tree));
    assert_eq!(old.tree.nodes_of(reference(25, 1)), []);
    assert_eq!(old.tree.nodes_of(reference(25, 2)).len(), 1);
}

/// What a refresh that only a full scan can answer must say, and leave alone.
fn assert_full_scan(change: impl FnOnce(&mut TestVolume), reason: FullScanReason) {
    let mut old = volume().scan();
    let before = (everything(&old.tree), old.meta.clone());
    let mut now = volume();
    now.put(24, named(root(), "new").resident(DATA, "", &[1; 5]));
    now.disk.entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "new")];
    change(&mut now);
    let scanner = now.scanner(None).0;
    let result = scanner
        .refresh(&mut old.tree, &mut old.meta, &Progress::default())
        .unwrap();
    assert_eq!(result, Refresh::FullScanNeeded(reason));
    assert_eq!((everything(&old.tree), old.meta), before);
}

#[test]
fn other_journal_id_is_history_lost() {
    assert_full_scan(
        |now| {
            now.disk.journal = Some(Cursor {
                journal_id: 78,
                next_usn: 10_000,
            });
        },
        FullScanReason::HistoryLost,
    );
}

#[test]
fn trimmed_journal_is_history_lost() {
    // The scan left off at 4096.
    assert_full_scan(
        |now| now.disk.first_usn = 4_097,
        FullScanReason::HistoryLost,
    );
    // A journal that ends before that position is not the one that was read.
    assert_full_scan(
        |now| {
            now.disk.entries = Vec::new();
            now.disk.journal = Some(Cursor {
                journal_id: 77,
                next_usn: 100,
            });
        },
        FullScanReason::HistoryLost,
    );
    // Trimmed between the question and the read.
    assert_full_scan(
        |now| now.disk.journal_error = Some(1181),
        FullScanReason::HistoryLost,
    );
}

#[test]
fn entries_this_program_does_not_know_are_history_lost() {
    let good = entry(2, 5_000, reference(24, 1), root(), CREATED, "new").1;
    let spoil = |spoil: fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        spoil(&mut bytes);
        assert_full_scan(
            |now| now.disk.entries = vec![(5_000, bytes)],
            FullScanReason::HistoryLost,
        );
    };
    spoil(|bytes| put16(bytes, 4, 4));
    spoil(|bytes| put32(bytes, 0, 0));
    spoil(|bytes| put32(bytes, 0, 4_000));
    spoil(|bytes| put16(bytes, 56, 500));
    spoil(|bytes| put16(bytes, 58, 4));
    // A version 3 id that does not fit the 64 bits of NTFS.
    let mut wide = entry(3, 5_000, reference(24, 1), root(), CREATED, "new").1;
    put64(&mut wide, 16, 1);
    assert_full_scan(
        |now| now.disk.entries = vec![(5_000, wide)],
        FullScanReason::HistoryLost,
    );
}

#[test]
fn a_journal_replaced_while_it_is_read_is_history_lost() {
    // The new one ends before the position the scan left off at.
    assert_full_scan(
        |now| {
            now.disk.entries = Vec::new();
            now.disk.replaced_by = Some(Cursor {
                journal_id: 78,
                next_usn: 500,
            });
        },
        FullScanReason::HistoryLost,
    );
    // Same range, another journal.
    assert_full_scan(
        |now| {
            now.disk.replaced_by = Some(Cursor {
                journal_id: 78,
                next_usn: 20_000,
            });
        },
        FullScanReason::HistoryLost,
    );
}

#[test]
fn a_journal_read_that_does_not_advance_is_history_lost() {
    for at in [4_096, 0, -1] {
        assert_full_scan(
            |now| now.disk.stuck_at = Some(at),
            FullScanReason::HistoryLost,
        );
    }
}

/// Refreshes a volume with a new file, after `change`, and returns the error, having checked
/// that nothing changed.
fn refresh_error(change: impl FnOnce(&mut TestVolume)) -> ScanError {
    let mut old = volume().scan();
    let before = (everything(&old.tree), old.meta.clone());
    let mut now = volume();
    now.put(24, named(root(), "new").resident(DATA, "", &[1; 5]));
    now.disk.entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "new")];
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    change(&mut now);
    let scanner = now.scanner(None).0;
    let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());
    assert_eq!((everything(&old.tree), old.meta), before);
    result.expect_err("a refresh that fails")
}

fn assert_invalid_data(error: ScanError) {
    let ScanError::Io(error) = error else {
        panic!("{error}");
    };
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
}

#[test]
fn a_record_reply_of_the_wrong_length_is_an_error() {
    // Cut short, too short to hold what it states, and stating another length.
    for (written, stated) in [
        (12 + 512, 1024),
        (12 + 512, 512),
        (12 + 1024, 4096),
        (5, 1024),
    ] {
        assert_invalid_data(refresh_error(|now| {
            now.disk.reply = Some((24, written, stated))
        }));
    }
}

#[test]
fn a_journal_answer_that_cannot_be_right_is_an_error() {
    let answer = |first: i64, next: i64, lowest: i64| {
        let fields = [77, first, next, lowest, i64::MAX, 1, 1];
        fields
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect::<Vec<u8>>()
    };
    for bytes in [
        answer(i64::MIN, 10_000, -1),
        answer(0, -1, 0),
        answer(-1, 10_000, 0),
        answer(0, 10_000, -1),
        answer(20_000, 10_000, 0),
        answer(0, 10_000, 20_000),
        answer(0, 10_000, 0)[..48].to_vec(),
    ] {
        assert_invalid_data(refresh_error(|now| now.disk.journal_answer = Some(bytes)));
    }
}

/// The attribute list of a file in record 24, made by `named`, whose sizes are in record 170.
fn sizes_in_170() -> Vec<u8> {
    let own = reference(24, 1);
    [
        list_entry(STANDARD_INFORMATION, 0, own),
        list_entry(FILE_NAME, 0, own),
        list_entry(DATA, 0, reference(170, 1)),
    ]
    .concat()
}

#[test]
fn a_base_a_scan_could_not_read_is_looked_at_with_its_parts() {
    let base = || named(root(), "file").resident(ATTRIBUTE_LIST, "", &sizes_in_170());
    let after = || {
        let mut v = volume();
        v.put(24, base());
        v.put(
            170,
            RecordBuilder::new().base(reference(24, 1)).non_resident(
                DATA,
                "",
                NonResident::plain(5, 20_000),
            ),
        );
        v
    };
    let damaged = || {
        let mut v = after();
        let at = v.offset(24 * 1024) as usize;
        v.disk.bytes[at + 510] ^= 1;
        v
    };
    let mut old = damaged().scan();
    assert!(old.tree.orphans().is_some());
    assert_eq!(old.tree.nodes_of(reference(24, 1)), []);
    refresh(&mut old, after(), Vec::new()).unwrap();

    assert!(old.tree.orphans().is_none());
    assert_eq!(everything(&old.tree), everything(&after().scan().tree));
}

/// Scans `before`, refreshes it against `after` and compares with a scan of `after`.
fn assert_matches_a_full_scan(
    before: impl Fn() -> TestVolume,
    after: impl Fn() -> TestVolume,
    entries: Vec<(i64, Vec<u8>)>,
) {
    let mut old = before().scan();
    let expected = after().scan();
    assert_ne!(
        everything(&old.tree),
        everything(&expected.tree),
        "no change to see"
    );
    refresh(&mut old, after(), entries).unwrap();
    assert_eq!(everything(&old.tree), everything(&expected.tree));
}

#[test]
fn folders_renamed_and_moved_into_one_another() {
    let (a, b, c) = (reference(150, 1), reference(151, 1), reference(152, 1));
    let tree = |first: &'static str, parent_of_b: u64, parent_of_c: u64| {
        move || {
            let mut v = volume();
            put_folder(&mut v, folder(150, 1, root(), first, 1));
            put_folder(&mut v, folder(151, 1, parent_of_b, "b", 1));
            put_folder(&mut v, folder(152, 1, parent_of_c, "c", 1));
            v.put(24, named(b, "inside").resident(DATA, "", &[1; 5]));
            v
        }
    };
    let renamed = vec![
        entry(2, 5_000, a, root(), USN_REASON_RENAME_OLD_NAME, "a"),
        entry(2, 5_001, a, root(), USN_REASON_RENAME_NEW_NAME, "z"),
    ];
    assert_matches_a_full_scan(
        tree("a", root(), root()),
        tree("z", root(), root()),
        renamed,
    );

    // b goes into c, which goes into a.
    let moved = vec![
        entry(2, 5_000, b, root(), USN_REASON_RENAME_OLD_NAME, "b"),
        entry(2, 5_001, b, c, USN_REASON_RENAME_NEW_NAME, "b"),
        entry(2, 5_002, c, root(), USN_REASON_RENAME_OLD_NAME, "c"),
        entry(2, 5_003, c, a, USN_REASON_RENAME_NEW_NAME, "c"),
    ];
    assert_matches_a_full_scan(tree("a", root(), root()), tree("a", c, a), moved);
}

#[test]
fn a_hard_link_a_stream_and_a_reparse_point_are_seen() {
    let docs = reference(150, 1);
    let tree = |link: bool, stream: u64, reparse: bool| {
        move || {
            let mut v = volume();
            let (number, mut record) = folder(150, 1, root(), "docs", 1);
            if reparse {
                record = record.reparse_point(0xA000_0003);
            }
            v.put(number, record);
            let mut file = named(root(), "file");
            if link {
                file = file.file_name(root(), "again", WIN32);
            }
            v.put(
                24,
                file.non_resident(DATA, "more", NonResident::plain(stream, 1)),
            );
            v
        }
    };
    let file = reference(24, 1);
    for (after, entry) in [
        (
            (true, 1, false),
            entry(2, 5_000, file, root(), USN_REASON_HARD_LINK_CHANGE, "again"),
        ),
        (
            (false, 9, false),
            entry(2, 5_000, file, root(), USN_REASON_NAMED_DATA_EXTEND, "file"),
        ),
        (
            (false, 1, true),
            entry(
                2,
                5_000,
                docs,
                root(),
                USN_REASON_REPARSE_POINT_CHANGE,
                "docs",
            ),
        ),
    ] {
        let (link, stream, reparse) = after;
        assert_matches_a_full_scan(
            tree(false, 1, false),
            tree(link, stream, reparse),
            vec![entry],
        );
    }
}

#[test]
fn a_file_that_no_longer_needs_an_attribute_list_is_read_on_its_own() {
    let before = || {
        let mut v = volume();
        put_spread_file(&mut v, 100, [30, 160]);
        v
    };
    let after = || {
        let mut v = volume();
        v.put(
            100,
            named(root(), "one")
                .sequence(7)
                .resident(DATA, "", &[1; 10]),
        );
        v
    };
    let entries = vec![entry(2, 5_000, reference(100, 7), root(), GREW, "one")];
    assert_matches_a_full_scan(before, after, entries);
}

#[test]
fn records_are_read_in_the_order_of_their_numbers() {
    let (mut tree, mut meta, mut source) = told(40);
    // The sequence number is above the record number in an id.
    source.changed = vec![
        reference(3_000, 1),
        reference(2_000, 9),
        reference(2_500, 2),
    ];
    for &id in &source.changed {
        source.records.insert(id, None);
    }
    refresh_tree(&source, &mut tree, &mut meta).unwrap();

    let order = source.order.lock().unwrap();
    let numbers: Vec<u64> = order.iter().map(|id| id & 0xFFFF_FFFF_FFFF).collect();
    assert!(numbers.is_sorted(), "{numbers:?}");
    assert_eq!(numbers.len(), 44);
}

#[test]
fn a_reader_that_panics_stops_the_others() {
    let (mut tree, mut meta, mut source) = told(20_000);
    source.changed = (1_000..3_000).collect();
    source.panics_on = Some(1_000);
    let before = meta.clone();
    let result = refresh_tree(&source, &mut tree, &mut meta);

    assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");
    assert_eq!(meta, before);
    // None of the others gets past its first record before the panic has ended its thread.
    let read = source.order.lock().unwrap().len();
    let readers = source.most_readers();
    assert!(read <= readers, "{read} records read by {readers} readers");
}

#[test]
fn a_volume_that_lost_its_journal_or_was_replaced_needs_a_full_scan() {
    assert_full_scan(|now| now.disk.journal = None, FullScanReason::NotSupported);

    let mut old = volume().scan();
    for (cursor, volume_id, reason) in [
        (Vec::new(), VOLUME_ID, FullScanReason::NotSupported),
        (vec![1; 5], VOLUME_ID, FullScanReason::SnapshotUnusable),
        (old.meta.cursor.clone(), 1, FullScanReason::VolumeChanged),
    ] {
        let mut meta = SnapshotMeta {
            cursor,
            volume_id,
            ..old.meta.clone()
        };
        let scanner = volume().scanner(None).0;
        let result = scanner.refresh(&mut old.tree, &mut meta, &Progress::default());
        assert_eq!(result.unwrap(), Refresh::FullScanNeeded(reason));
    }
}

#[test]
fn the_journal_is_read_page_by_page_and_no_further_than_needed() {
    let mut old = volume().scan();
    let many = |count: u64| {
        let ids = (0..count).map(|i| reference(BALLAST.start + i, 1));
        let entries = ids.zip(5_000..);
        entries
            .map(|(id, usn)| entry(2, usn, id, root(), GREW, "ballast"))
            .collect::<Vec<_>>()
    };
    let limit = old.tree.len() as u64 / 10;
    for (count, too_many) in [(limit, false), (200, true)] {
        let mut now = volume();
        now.disk.entries = many(count);
        now.disk.page = 2;
        now.disk.journal = Some(Cursor {
            journal_id: 77,
            next_usn: 10_000,
        });
        let (scanner, disk) = now.scanner(None);
        let mut meta = old.meta.clone();
        let result = scanner
            .refresh(&mut old.tree, &mut meta, &Progress::default())
            .unwrap();
        let reads = disk
            .journal_reads
            .load(std::sync::atomic::Ordering::Relaxed);
        if too_many {
            assert_eq!(
                result,
                Refresh::FullScanNeeded(FullScanReason::TooManyChanges)
            );
            assert_eq!(reads, limit / 2 + 1);
        } else {
            assert_eq!(result, Refresh::Updated { changed: count });
            assert_eq!(reads, count.div_ceil(2));
        }
    }
}

#[test]
fn file_changed_during_refresh_is_seen_next_time() {
    let with = |late: bool| {
        let mut v = volume();
        v.put(24, named(root(), "first").resident(DATA, "", &[1; 5]));
        if late {
            v.put(25, named(root(), "late").resident(DATA, "", &[1; 6]));
        }
        v
    };
    let mut old = volume().scan();
    let mut now = with(false);
    now.disk.entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "first")];
    now.disk.late = Mutex::new(vec![entry(
        2,
        12_000,
        reference(25, 1),
        root(),
        CREATED,
        "late",
    )]);
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    let (scanner, disk) = now.scanner(None);
    let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());
    assert!(matches!(result, Ok(Refresh::Updated { .. })), "{result:?}");
    // The position is the one from before any record was read.
    assert_eq!(cursor(&old.meta), (77, 10_000));
    assert_eq!(disk.asked.lock().unwrap()[0], "journal");
    assert_eq!(old.tree.nodes_of(reference(25, 1)), []);

    let late = vec![entry(2, 12_000, reference(25, 1), root(), CREATED, "late")];
    let mut now = with(true);
    now.disk.entries = late;
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 13_000,
    });
    let scanner = now.scanner(None).0;
    scanner
        .refresh(&mut old.tree, &mut old.meta, &Progress::default())
        .unwrap();
    assert_eq!(everything(&old.tree), everything(&with(true).scan().tree));
}

#[test]
fn a_cancelled_or_unreadable_refresh_changes_nothing() {
    let mut old = volume().scan();
    let before = (everything(&old.tree), old.meta.clone());
    let now = || {
        let mut now = volume();
        now.put(24, named(root(), "new").resident(DATA, "", &[1; 5]));
        now.disk.entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "new")];
        now.disk.journal = Some(Cursor {
            journal_id: 77,
            next_usn: 10_000,
        });
        now
    };
    let progress = Progress::default();
    progress.cancel();
    let result = now()
        .scanner(None)
        .0
        .refresh(&mut old.tree, &mut old.meta, &progress);
    assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");

    let mut broken = now();
    broken.disk.bad_records = vec![(24, DEVICE_NOT_READY)];
    let scanner = broken.scanner(None).0;
    let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());
    assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");

    assert_eq!((everything(&old.tree), old.meta), before);
}

#[test]
fn a_damaged_record_keeps_its_entry_and_is_read_again_next_time() {
    let with_file = || {
        let mut v = volume();
        v.put(24, named(root(), "file").resident(DATA, "", &[1; 5]));
        v
    };
    let damaged = || {
        let mut v = with_file();
        let at = v.offset(24 * 1024) as usize;
        v.disk.bytes[at + 0x14] = 0xFF;
        v
    };
    let mut old = with_file().scan();
    let before = everything(&old.tree);
    let entries = || vec![entry(2, 5_000, reference(24, 1), root(), GREW, "file")];
    refresh(&mut old, damaged(), entries()).unwrap();

    assert_eq!(everything(&old.tree), before);
    assert_eq!(old.tree.skipped(), 1);
    assert_eq!(cursor(&old.meta), (77, 4_096));

    // The same record, not one more.
    refresh(&mut old, damaged(), entries()).unwrap();
    assert_eq!(old.tree.skipped(), 1);
    assert_eq!(cursor(&old.meta), (77, 4_096));
}

#[test]
fn a_size_that_cannot_be_true_keeps_the_entry() {
    let with = |data: NonResident| {
        let mut v = volume();
        v.put(24, named(root(), "file").non_resident(DATA, "", data));
        v
    };
    let mut old = with(NonResident::plain(2, 5_000)).scan();
    let before = everything(&old.tree);
    let inflated = NonResident {
        allocated: 1 << 40,
        ..NonResident::plain(2, 5_000)
    };
    let too_large = NonResident::plain(TOTAL_CLUSTERS + 1, 5_000);
    for data in [inflated, too_large] {
        refresh(&mut old, with(data), grew(24)).unwrap();
        assert_eq!(everything(&old.tree), before);
        assert_eq!(old.tree.skipped(), 1);
        assert_eq!(cursor(&old.meta), (77, 4_096));
    }
}

#[test]
fn directory_moved_during_scan_has_no_cycle() {
    let (a, b) = (reference(150, 1), reference(151, 1));
    // The scan saw one folder before the move and the other after it.
    let caught = || {
        let mut v = volume();
        put_folder(&mut v, folder(150, 1, b, "a", 1));
        put_folder(&mut v, folder(151, 1, a, "b", 1));
        v
    };
    let after = || {
        let mut v = volume();
        put_folder(&mut v, folder(150, 1, b, "a", 1));
        put_folder(&mut v, folder(151, 1, root(), "b", 1));
        v
    };
    let mut old = caught().scan();
    assert!(old.tree.orphans().is_some());
    let expected = after().scan();
    refresh(&mut old, after(), Vec::new()).unwrap();

    assert!(old.tree.orphans().is_none());
    assert_eq!(everything(&old.tree), everything(&expected.tree));
}

#[test]
fn what_a_scan_could_not_place_is_looked_at_again() {
    // The scan read a part of a file before the file itself was there.
    let caught = || {
        let mut v = volume();
        v.put(
            170,
            RecordBuilder::new().base(reference(24, 1)).non_resident(
                DATA,
                "",
                NonResident::plain(5, 20_000),
            ),
        );
        v
    };
    let after = || {
        let mut v = caught();
        v.put(
            24,
            named(root(), "file").resident(ATTRIBUTE_LIST, "", &sizes_in_170()),
        );
        v
    };
    let mut old = caught().scan();
    assert!(old.tree.orphans().is_some());
    let entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "file")];
    refresh(&mut old, after(), entries).unwrap();

    assert!(old.tree.orphans().is_none());
    assert_eq!(everything(&old.tree), everything(&after().scan().tree));
}

#[test]
fn a_file_made_while_the_volume_is_scanned_comes_with_the_next_refresh() {
    let before = || {
        let mut v = volume();
        v.put(168, named(root(), "neighbour"));
        v.put(172, named(root(), "other neighbour"));
        v
    };
    let after = || {
        let mut v = before();
        v.put(170, named(root(), "made").resident(DATA, "", &[1; 5]));
        v
    };
    // The bitmap was read before the file was there, its record after that.
    let mut during = before();
    during.write(170, &named(root(), "made").build());
    let mut old = during.scan();
    assert!(!everything(&old.tree).contains_key("made"));
    let entries = vec![entry(2, 5_000, reference(170, 1), root(), CREATED, "made")];
    refresh(&mut old, after(), entries).unwrap();
    assert_eq!(everything(&old.tree), everything(&after().scan().tree));
}

/// Changes told by hand.
struct Told {
    journal: Option<JournalInfo>,
    changed: Vec<u64>,
    /// `None` for a file that is gone; a file not listed cannot be read.
    records: BTreeMap<u64, Option<OwnedRecord>>,
    read: Mutex<BTreeSet<u64>>,
    order: Mutex<Vec<u64>>,
    /// The reader of this record panics, and all others wait until its thread has ended.
    panics_on: Option<u64>,
    panicked: Arc<AtomicBool>,
}

/// Set when the thread that holds it ends, which is after everything in it has unwound.
struct SetAtTheEnd(Arc<AtomicBool>);

impl Drop for SetAtTheEnd {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

thread_local! {
    static AT_THE_END: RefCell<Option<SetAtTheEnd>> = const { RefCell::new(None) };
}

impl ChangeSource for Told {
    fn journal(&self) -> Result<Option<JournalInfo>, ScanError> {
        Ok(self.journal)
    }

    fn changed_since(&self, _cursor: &Cursor) -> Result<Vec<u64>, ScanError> {
        Ok(self.changed.clone())
    }

    fn read_record(&self, file_id: u64) -> Result<Found, ScanError> {
        self.read.lock().unwrap().insert(file_id);
        self.order.lock().unwrap().push(file_id);
        if self.panics_on == Some(file_id) {
            AT_THE_END.set(Some(SetAtTheEnd(self.panicked.clone())));
            panic!("as asked");
        }
        while self.panics_on.is_some() && !self.panicked.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let record = self.records.get(&file_id).cloned();
        let record = record.map(Found::from);
        record.ok_or_else(|| ScanError::Io(std::io::Error::other("unreadable")))
    }
}

const TOLD_ROOT: u64 = 5;

fn told_record(file_id: u64, size: u64) -> OwnedRecord {
    OwnedRecord {
        file_id,
        links: vec![OwnedLink {
            parent_id: TOLD_ROOT,
            name: format!("file {file_id}").into_bytes(),
        }],
        logical: size,
        allocated: size,
        modified: 0,
        flags: Flags::default(),
    }
}

/// A tree of `files` files, the one with id `1000 + n` of size `n`, and a source that says
/// each is as it was.
fn told(files: u64) -> (Tree, SnapshotMeta, Told) {
    let mut builder = TreeBuilder::new(TOLD_ROOT, b"T:\\");
    let mut records = BTreeMap::new();
    for n in 0..files {
        let record = told_record(1_000 + n, n);
        record.with_record(|record: &Record<'_>| builder.add(record));
        records.insert(record.file_id, Some(record));
    }
    let root = OwnedRecord {
        links: vec![OwnedLink {
            parent_id: TOLD_ROOT,
            name: b".".to_vec(),
        }],
        flags: Flags::DIRECTORY,
        ..told_record(TOLD_ROOT, 0)
    };
    records.insert(TOLD_ROOT, Some(root));
    let cursor = Cursor {
        journal_id: 1,
        next_usn: 10,
    };
    let meta = SnapshotMeta {
        volume_id: 1,
        taken_at: 0,
        cursor: cursor.to_bytes(),
    };
    let source = Told {
        journal: Some(JournalInfo {
            id: 1,
            first_usn: 0,
            next_usn: 20,
        }),
        changed: Vec::new(),
        records,
        read: Mutex::new(BTreeSet::new()),
        order: Mutex::new(Vec::new()),
        panics_on: None,
        panicked: Arc::default(),
    };
    (builder.finish(), meta, source)
}

fn node(tree: &Tree, file_id: u64) -> NodeId {
    tree.nodes_of(file_id)[0]
}

#[test]
fn eleven_percent_changed_is_too_many() {
    // A hundred entries, the root among them.
    let (mut tree, mut meta, mut source) = told(99);
    source.changed = (1_000..1_011).collect();
    let before = (everything(&tree), meta.clone());
    let result = refresh_tree(&source, &mut tree, &mut meta).unwrap();
    assert_eq!(
        result,
        Refresh::FullScanNeeded(FullScanReason::TooManyChanges)
    );
    assert_eq!((everything(&tree), meta.clone()), before);
    assert!(source.read.lock().unwrap().is_empty());

    source.changed.truncate(10);
    let result = refresh_tree(&source, &mut tree, &mut meta).unwrap();
    assert_eq!(result, Refresh::Updated { changed: 10 });
}

#[test]
fn large_open_file_is_updated_without_a_journal_entry() {
    let (mut tree, mut meta, mut source) = told(400);
    // The largest has grown, and so has one of the smallest.
    source
        .records
        .insert(1_399, Some(told_record(1_399, 5_000)));
    source
        .records
        .insert(1_003, Some(told_record(1_003, 5_000)));
    let result = refresh_tree(&source, &mut tree, &mut meta).unwrap();

    assert_eq!(result, Refresh::Updated { changed: 0 });
    assert_eq!(tree.own(node(&tree, 1_399)).allocated, 5_000);
    assert_eq!(tree.own(node(&tree, 1_003)).allocated, 3);
    let read = source.read.lock().unwrap();
    let largest: BTreeSet<u64> = (1_144..1_400).chain([TOLD_ROOT]).collect();
    assert_eq!(*read, largest);
}

/// [`told`] with 400 files and these further ones, of no size, each with the id of its parent.
fn told_with(entries: impl Iterator<Item = (u64, u64, Flags)>) -> (Tree, SnapshotMeta, Told) {
    let (_, meta, mut source) = told(400);
    let mut builder = TreeBuilder::new(TOLD_ROOT, b"T:\\");
    for (file_id, parent_id, flags) in entries {
        let mut record = told_record(file_id, 0);
        record.links[0].parent_id = parent_id;
        record.flags = flags;
        source.records.insert(file_id, Some(record));
    }
    for record in source.records.values().flatten() {
        if record.file_id != TOLD_ROOT {
            record.with_record(|record: &Record<'_>| builder.add(record));
        }
    }
    (builder.finish(), meta, source)
}

#[test]
fn what_is_in_a_folder_without_a_place_is_not_read_every_time() {
    const EXTEND: u64 = 11;
    const LOST: u64 = 9_999;
    let folder = [
        (EXTEND, TOLD_ROOT, Flags::DIRECTORY),
        (3_000, EXTEND, Flags::DIRECTORY),
        (3_001, 3_000, Flags::default()),
        (2_000, LOST, Flags::DIRECTORY),
        (2_001, 2_000, Flags::DIRECTORY),
    ];
    let files = (2_002..2_050).map(|id| (id, 2_000 + id % 2, Flags::default()));
    let (mut tree, mut meta, mut source) = told_with(folder.into_iter().chain(files));
    source.records.insert(LOST, None);
    assert_eq!(tree.children(tree.orphans().unwrap()).count(), 1);
    let result = refresh_tree(&source, &mut tree, &mut meta).unwrap();

    assert_eq!(result, Refresh::Updated { changed: 0 });
    let lost = tree.orphans().unwrap();
    assert_eq!((tree.len(), tree.totals(lost).files), (455, 48));
    let read = source.read.lock().unwrap();
    let largest = 1_144..1_400;
    let others = [TOLD_ROOT, EXTEND, 3_000, 3_001, 2_000, LOST];
    let expected: BTreeSet<u64> = largest.chain(others).collect();
    assert_eq!(*read, expected);
}

#[test]
fn too_many_files_without_a_place_need_a_full_scan() {
    // The largest files and a tenth of all are read in any case.
    for (lost, enough) in [(150, true), (400, false)] {
        let files = (0..lost).map(|n| (2_000 + n, 9_999, Flags::default()));
        let (mut tree, mut meta, mut source) = told_with(files);
        source.records.insert(9_999, None);
        let result = refresh_tree(&source, &mut tree, &mut meta).unwrap();
        let expected = match enough {
            true => Refresh::Updated { changed: 0 },
            false => Refresh::FullScanNeeded(FullScanReason::TooManyChanges),
        };
        assert_eq!(result, expected, "{lost}");
        assert_eq!(source.read.lock().unwrap().is_empty(), !enough, "{lost}");
    }
}

#[test]
fn failed_refresh_leaves_cursor_unchanged() {
    let (mut tree, mut meta, mut source) = told(50);
    source.changed = vec![1_001, 1_002];
    source.records.insert(1_001, None);
    source.records.remove(&1_002);
    let before = (everything(&tree), meta.clone());
    let result = refresh_tree(&source, &mut tree, &mut meta);

    assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");
    assert_eq!((everything(&tree), meta), before);
}

const CRC: i32 = 23;
const DEVICE_NOT_READY: i32 = 21;

/// Takes a record out of use.
fn free(volume: &mut TestVolume, number: u64) {
    let bytes = RecordBuilder::new().sequence(9).unused().build();
    volume.write(number, &bytes);
}

/// The spread file of record 100, its sizes in record 160, with `size` bytes.
fn spread(size: u64) -> TestVolume {
    let mut v = volume();
    put_spread_file(&mut v, 100, [30, 160]);
    v.put(
        160,
        RecordBuilder::new()
            .sequence(4)
            .base(reference(100, 7))
            .non_resident(DATA, "", NonResident::with_holes(COMPRESSED, 48, 6, size)),
    );
    v
}

fn named_entry() -> Vec<(i64, Vec<u8>)> {
    vec![entry(2, 5_000, reference(100, 7), root(), GREW, "one")]
}

/// Ways for the record with the sizes not to be the one the list names.
fn breakages() -> [fn(&mut TestVolume); 4] {
    [
        |v| free(v, 160),
        |v| {
            let at = v.offset(160 * 1024) as usize;
            v.disk.bytes[at + 0x14] = 0xFF;
        },
        |v| {
            let other = RecordBuilder::new()
                .sequence(5)
                .base(reference(100, 7))
                .non_resident(DATA, "", NonResident::plain(3, 9_000));
            v.put(160, other);
        },
        |v| v.disk.bad_records = vec![(160, CRC)],
    ]
}

#[test]
fn a_file_whose_parts_do_not_fit_keeps_its_entry_and_is_read_again_next_time() {
    for (case, breakage) in breakages().into_iter().enumerate() {
        let mut old = spread(70_000).scan();
        let before = everything(&old.tree);
        let mut now = spread(90_000);
        breakage(&mut now);
        let result = refresh(&mut old, now, named_entry()).unwrap();

        assert_eq!(result, Refresh::Updated { changed: 1 }, "{case}");
        assert_eq!(everything(&old.tree), before, "{case}");
        assert_eq!(old.tree.skipped(), 1, "{case}");
        // The journal is read from the same place again.
        assert_eq!(cursor(&old.meta), (77, 4_096), "{case}");

        refresh(&mut old, spread(90_000), named_entry()).unwrap();
        assert_eq!(
            everything(&old.tree),
            everything(&spread(90_000).scan().tree),
            "{case}"
        );
        assert_eq!(cursor(&old.meta), (77, 10_000), "{case}");
    }
}

#[test]
fn a_file_the_journal_did_not_name_does_not_hold_the_cursor() {
    let mut old = spread(70_000).scan();
    let before = everything(&old.tree);
    let mut now = spread(90_000);
    free(&mut now, 160);
    refresh(&mut old, now, Vec::new()).unwrap();

    assert_eq!(everything(&old.tree), before);
    assert_eq!(cursor(&old.meta), (77, 10_000));
}

#[test]
fn a_new_file_whose_parts_do_not_fit_is_added_by_its_base_alone() {
    for (case, breakage) in breakages().into_iter().enumerate() {
        let mut old = volume().scan();
        let now = || {
            let mut v = spread(90_000);
            breakage(&mut v);
            v
        };
        let mut scanned = now();
        // What a full scan reads from the disk has to fail for it too.
        if case == 3 {
            scanned.damage(160, 0);
        }
        let expected = scanned.scan();
        refresh(&mut old, now(), named_entry()).unwrap();

        assert_eq!(everything(&old.tree), everything(&expected.tree), "{case}");
        assert_eq!(old.tree.skipped(), 1, "{case}");
        assert_eq!(cursor(&old.meta), (77, 4_096), "{case}");
    }
}

#[test]
fn an_extension_listed_under_two_sequences_is_not_counted_twice() {
    let now = || {
        let mut v = volume();
        let own = reference(24, 1);
        let list = [
            list_entry(FILE_NAME, 0, reference(170, 0)),
            list_entry(DATA, 0, reference(170, 1)),
        ]
        .concat();
        v.put(
            24,
            named(root(), "file").resident(ATTRIBUTE_LIST, "", &list),
        );
        v.put(
            170,
            RecordBuilder::new()
                .base(own)
                .file_name(root(), "more", WIN32)
                .non_resident(DATA, "", NonResident::plain(5, 20_000)),
        );
        v
    };
    let mut old = volume().scan();
    let entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "file")];
    refresh(&mut old, now(), entries).unwrap();

    assert_eq!(everything(&old.tree), everything(&now().scan().tree));
    assert_eq!(
        old.tree.totals(old.tree.root()).files,
        volume().scan().tree.totals(old.tree.root()).files + 1
    );
}

#[test]
fn a_record_that_is_changing_is_read_again() {
    for times in [1, 2] {
        let mut old = spread(70_000).scan();
        let mut now = spread(90_000);
        let early = RecordBuilder::new()
            .sequence(3)
            .base(reference(100, 7))
            .non_resident(DATA, "", NonResident::plain(3, 9_000));
        now.disk.early_records = Mutex::new(vec![(160, early.build(), times)]);
        refresh(&mut old, now, named_entry()).unwrap();

        let expected = spread(90_000).scan();
        assert_eq!(everything(&old.tree), everything(&expected.tree), "{times}");
        assert_eq!(cursor(&old.meta), (77, 10_000), "{times}");
    }
}

#[test]
fn an_attribute_list_elsewhere_that_cannot_be_used_keeps_the_entry() {
    let file = || {
        let mut v = volume();
        v.put(24, named(root(), "file").resident(DATA, "", &[1; 10]));
        v
    };
    let attribute = |runs: &[(Option<u64>, u64)], real| NonResident {
        allocated: CLUSTER,
        real,
        runs: encode_runs(runs),
        ..NonResident::default()
    };
    let listed = |attribute: NonResident| {
        let mut v = file();
        v.put(
            24,
            named(root(), "file").non_resident(ATTRIBUTE_LIST, "", attribute),
        );
        v
    };
    // Garbage, a list with a hole, one too long, and one on a damaged place.
    let garbled = listed(attribute(&[(Some(3_000), 1)], 64));
    let sparse = listed(attribute(&[(None, 1)], 64));
    let long = listed(attribute(&[(Some(3_000), 1)], 1 << 30));
    let mut damaged = listed(attribute(&[(Some(3_000), 1)], 64));
    damaged.disk.hook = Box::new(|offset| {
        if offset == 3_000 * CLUSTER {
            return Err(std::io::Error::from_raw_os_error(CRC));
        }
        Ok(())
    });
    for (case, now) in [garbled, sparse, long, damaged].into_iter().enumerate() {
        let mut old = file().scan();
        let before = everything(&old.tree);
        let entries = vec![entry(2, 5_000, reference(24, 1), root(), GREW, "file")];
        let result = refresh(&mut old, now, entries);

        assert!(result.is_ok(), "{case}: {result:?}");
        assert_eq!(everything(&old.tree), before, "{case}");
        assert_eq!(cursor(&old.meta), (77, 4_096), "{case}");
    }
}

#[test]
fn a_stray_extension_stays_apart() {
    let now = || {
        let mut v = spread(70_000);
        let stray = RecordBuilder::new().base(reference(100, 7)).non_resident(
            DATA,
            "",
            NonResident::plain(3, 9_000),
        );
        v.put(40, stray);
        v
    };
    let mut old = now().scan();
    assert!(old.tree.orphans().is_some());
    assert_eq!(old.unreadable, 1);
    refresh(&mut old, now(), Vec::new()).unwrap();
    assert_eq!(everything(&old.tree), everything(&now().scan().tree));
    assert_eq!(old.tree.skipped(), 1);
}

#[test]
fn a_record_on_a_damaged_place_keeps_its_entry_and_a_new_one_is_not_added() {
    let file = || {
        let mut v = volume();
        v.put(24, named(root(), "file").resident(DATA, "", &[1; 5]));
        v
    };
    let entries = || vec![entry(2, 5_000, reference(24, 1), root(), GREW, "file")];
    for (old_volume, case) in [(file(), "known"), (volume(), "new")] {
        let mut old = old_volume.scan();
        let before = everything(&old.tree);
        let mut now = file();
        now.disk.bad_records = vec![(24, CRC)];
        refresh(&mut old, now, entries()).unwrap();

        assert_eq!(everything(&old.tree), before, "{case}");
        assert_eq!(old.tree.skipped(), 1, "{case}");
        assert_eq!(cursor(&old.meta), (77, 4_096), "{case}");
    }
}

#[test]
fn a_device_that_is_gone_or_a_volume_that_reads_nothing_is_an_error() {
    for code in [DEVICE_NOT_READY, CRC] {
        let error = refresh_error(|now| now.disk.all_records_fail = Some(code));
        let ScanError::Io(error) = error else {
            panic!("{error}");
        };
        assert_eq!(error.raw_os_error(), Some(code));
    }
    let error = refresh_error(|now| now.disk.bad_records = vec![(24, DEVICE_NOT_READY)]);
    assert!(matches!(error, ScanError::Io(_)), "{error}");
}

#[test]
fn a_geometry_that_makes_no_sense_needs_a_full_scan() {
    let spoils: [fn(&mut TestVolume); 5] = [
        |v| v.geometry.bytes_per_sector = 0,
        |v| v.geometry.bytes_per_cluster = 0,
        |v| v.geometry.bytes_per_record = 0,
        |v| v.geometry.bytes_per_record = u32::MAX,
        |v| v.geometry.total_clusters = 0,
    ];
    for spoil in spoils {
        assert_full_scan(spoil, FullScanReason::NotSupported);
    }
}

#[test]
fn a_refresh_that_is_already_cancelled_says_so() {
    let mut old = volume().scan();
    let progress = Progress::default();
    progress.cancel();
    for (cursor, volume_id) in [(Vec::new(), VOLUME_ID), (old.meta.cursor.clone(), 1)] {
        let mut meta = SnapshotMeta {
            cursor,
            volume_id,
            ..old.meta.clone()
        };
        let scanner = volume().scanner(None).0;
        let result = scanner.refresh(&mut old.tree, &mut meta, &progress);
        assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
    }
}

#[test]
fn a_read_that_is_stuck_is_cancelled() {
    let mut old = volume().scan();
    let before = (everything(&old.tree), old.meta.clone());
    let mut now = volume();
    now.put(24, named(root(), "new").resident(DATA, "", &[1; 5]));
    now.disk.entries = vec![entry(2, 5_000, reference(24, 1), root(), CREATED, "new")];
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    let released = Arc::new(AtomicBool::new(false));
    let waited_out = Arc::new(AtomicBool::new(false));
    let is_stuck = Arc::new(AtomicBool::new(false));
    let (gate, out, stuck) = (released.clone(), waited_out.clone(), is_stuck.clone());
    now.disk.record_hook = Box::new(move |number| {
        if number != 24 {
            return Ok(());
        }
        stuck.store(true, Ordering::Relaxed);
        let started = Instant::now();
        while !gate.load(Ordering::Relaxed) {
            if started.elapsed() > Duration::from_secs(3) {
                out.store(true, Ordering::Relaxed);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // ERROR_OPERATION_ABORTED, what a cancelled request answers.
        Err(std::io::Error::from_raw_os_error(995))
    });
    let geometry = now.geometry;
    let source = Arc::new(Releases {
        disk: now.disk,
        released,
    });
    let scanner = NtfsScanner::with_source("T:\\", source, geometry, None);
    let progress = Progress::default();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !is_stuck.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            progress.cancel();
        });
        scanner.refresh(&mut old.tree, &mut old.meta, &progress)
    });
    assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
    assert!(!waited_out.load(Ordering::Relaxed), "never cancelled");
    assert_eq!((everything(&old.tree), old.meta), before);
}

/// A volume whose reads in progress end when they are cancelled.
struct Releases {
    disk: Disk,
    released: Arc<AtomicBool>,
}

impl BlockSource for Releases {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.disk.read_at(offset, buf)
    }
}

impl VolumeReader for Releases {
    fn volume_id(&self) -> u64 {
        self.disk.volume_id()
    }

    fn journal_position(&self) -> Option<Cursor> {
        self.disk.journal_position()
    }

    fn cancel_reads(&self) {
        self.released.store(true, Ordering::Relaxed);
    }

    fn for_one_scan(&self) -> Box<dyn VolumeReader + '_> {
        Box::new(Only(self))
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u8]) -> std::io::Result<usize> {
        self.disk.control(code, input, output)
    }
}

/// A volume with 100 large files, each of which lists a record that is not there.
fn many_broken() -> TestVolume {
    let mut v = volume();
    for number in 24..124 {
        let list = list_entry(DATA, 0, reference(500, 1));
        let size = NonResident::plain(200, 200 * CLUSTER);
        v.put(
            number,
            named(root(), &format!("broken {number}"))
                .resident(ATTRIBUTE_LIST, "", &list)
                .non_resident(DATA, "", size),
        );
    }
    v
}

#[test]
fn many_broken_files_do_not_each_cost_their_own_wait() {
    let mut old = many_broken().scan();
    let before = everything(&old.tree);
    let scanner = many_broken().scanner(None).0;
    let started = Instant::now();
    let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());

    let taken = started.elapsed();
    // The pauses of the two further rounds are half a second together, and a wait for each file
    // would be 50 seconds: the limit is far from both, however busy the PC is.
    assert!(taken < Duration::from_secs(20), "{taken:?}");
    assert_eq!(result.unwrap(), Refresh::Updated { changed: 0 });
    assert_eq!(everything(&old.tree), before);
}

#[test]
fn a_volume_that_fails_every_read_is_reported_after_one_look_at_each_file() {
    let mut old = volume().scan();
    let mut now = volume();
    now.disk.all_records_fail = Some(CRC);
    let (scanner, disk) = now.scanner(None);
    let result = scanner.with_refresh_limits(NO_PAUSES, MANY).refresh(
        &mut old.tree,
        &mut old.meta,
        &Progress::default(),
    );

    assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");
    let mut asked = disk.record_reads.lock().unwrap().clone();
    let reads = asked.len();
    asked.sort_unstable();
    asked.dedup();
    assert_eq!(reads, asked.len());
}

#[test]
fn too_many_failed_reads_or_records_read_again_need_a_full_scan() {
    // 200 damaged records, three looks each.
    let damaged = || {
        let mut v = volume();
        v.disk.bad_records = (200..400).map(|number| (number, CRC)).collect();
        v
    };
    for (before_it, now, again) in [
        (volume(), damaged(), MANY),
        (many_broken(), many_broken(), 10),
    ] {
        let mut old = before_it.scan();
        let before = (everything(&old.tree), old.meta.clone());
        let scanner = now.scanner(None).0.with_refresh_limits(NO_PAUSES, again);
        let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());

        let reason = FullScanReason::TooManyChanges;
        assert_eq!(result.unwrap(), Refresh::FullScanNeeded(reason), "{again}");
        assert_eq!((everything(&old.tree), old.meta), before, "{again}");
    }
}

#[test]
fn a_file_found_through_an_extension_counts_as_named_by_the_journal() {
    let mut old = volume().scan();
    let mut now = volume();
    now.put(24, in_parts(24, "file", &[("a", 170), ("b", 171)]));
    now.put(170, part(reference(24, 1), "a", 5));
    // The record that keeps the file from being whole is not the one in the journal.
    now.disk.bad_records = vec![(171, CRC)];
    let entries = vec![entry(2, 5_000, reference(170, 1), root(), GREW, "file")];
    refresh(&mut old, now, entries).unwrap();

    assert_eq!(cursor(&old.meta), (77, 4_096));
}

/// A refresh in which the read of record 250 is stuck until it is cancelled, and `then`
/// happens while another thread reads record 400. Returns the result and whether the stuck
/// read had to give up on its own.
fn with_a_stuck_read(then: fn() -> std::io::Result<()>) -> (Result<Refresh, ScanError>, bool) {
    let mut old = volume().scan();
    let before = (everything(&old.tree), old.meta.clone());
    let mut now = volume();
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    let released = Arc::new(AtomicBool::new(false));
    let waited_out = Arc::new(AtomicBool::new(false));
    let is_stuck = Arc::new(AtomicBool::new(false));
    let (gate, out, stuck) = (released.clone(), waited_out.clone(), is_stuck.clone());
    let wait = |flag: &AtomicBool| {
        let started = Instant::now();
        while !flag.load(Ordering::Relaxed) {
            if started.elapsed() > Duration::from_secs(3) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    };
    now.disk.record_hook = Box::new(move |number| match number {
        250 => {
            stuck.store(true, Ordering::Relaxed);
            if !wait(&gate) {
                out.store(true, Ordering::Relaxed);
            }
            Err(std::io::Error::from_raw_os_error(995))
        }
        400 => {
            wait(&stuck);
            then()
        }
        _ => Ok(()),
    });
    let geometry = now.geometry;
    let source = Arc::new(Releases {
        disk: now.disk,
        released,
    });
    let scanner = NtfsScanner::with_source("T:\\", source, geometry, None);
    let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());
    assert_eq!((everything(&old.tree), old.meta), before);
    (result, waited_out.load(Ordering::Relaxed))
}

#[test]
fn a_fatal_error_cancels_the_reads_that_are_stuck() {
    let (result, waited_out) =
        with_a_stuck_read(|| Err(std::io::Error::from_raw_os_error(DEVICE_NOT_READY)));
    assert!(!waited_out, "never cancelled");
    let Err(ScanError::Io(error)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(error.raw_os_error(), Some(DEVICE_NOT_READY));
}

#[test]
fn a_panic_cancels_the_reads_that_are_stuck() {
    let (result, waited_out) = with_a_stuck_read(|| panic!("on purpose"));
    assert!(!waited_out, "never cancelled");
    assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");
}

#[test]
fn a_volume_that_goes_away_after_many_damaged_records_is_an_error() {
    let gone = || std::io::Error::from_raw_os_error(DEVICE_NOT_READY);
    let nonsense = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    for then in [gone as fn() -> std::io::Error, nonsense] {
        let mut old = volume().scan();
        let before = (everything(&old.tree), old.meta.clone());
        let mut now = volume();
        // The 256 largest files, read twice, use up all but one of the failures a volume can
        // have.
        let failed = AtomicUsize::new(0);
        now.disk.record_hook = Box::new(move |number| {
            if number < 204 {
                return Ok(());
            }
            if failed.fetch_add(1, Ordering::Relaxed) < 511 {
                return Err(std::io::Error::from_raw_os_error(CRC));
            }
            Err(then())
        });
        let result = refresh(&mut old, now, Vec::new());

        let Err(ScanError::Io(error)) = result else {
            panic!("{result:?}");
        };
        assert_eq!(error.kind(), then().kind());
        assert_eq!((everything(&old.tree), old.meta), before);
    }
}

/// A volume with file 24, whose sizes are in record 170.
fn in_two_records() -> TestVolume {
    let mut v = volume();
    v.put(
        24,
        named(root(), "file").resident(ATTRIBUTE_LIST, "", &sizes_in_170()),
    );
    v.put(
        170,
        RecordBuilder::new().base(reference(24, 1)).non_resident(
            DATA,
            "",
            NonResident::plain(5, 20_000),
        ),
    );
    v
}

fn grew(number: u64) -> Vec<(i64, Vec<u8>)> {
    vec![entry(2, 5_000, reference(number, 1), root(), GREW, "file")]
}

#[test]
fn an_extension_of_a_file_that_cannot_be_read_is_not_an_entry_of_its_own() {
    for (old_volume, named_by_the_journal) in [
        (in_two_records(), 170),
        (in_two_records(), 24),
        (volume(), 170),
    ] {
        let mut old = old_volume.scan();
        let before = everything(&old.tree);
        let mut now = in_two_records();
        now.disk.bad_records = vec![(24, CRC)];
        refresh(&mut old, now, grew(named_by_the_journal)).unwrap();

        assert_eq!(everything(&old.tree), before, "{named_by_the_journal}");
        assert_eq!(cursor(&old.meta), (77, 4_096), "{named_by_the_journal}");
    }
}

/// [`in_two_records`] as scanned while record 24 could not be read: its sizes are apart.
fn scanned_without_the_base() -> ScanOutcome {
    let mut v = in_two_records();
    let at = v.offset(24 * 1024) as usize;
    v.disk.bytes[at + 0x14] = 0xFF;
    v.scan()
}

#[test]
fn a_file_that_can_be_read_again_takes_its_extension_back_once() {
    let mut old = scanned_without_the_base();
    assert!(old.tree.orphans().is_some());
    let mut now = in_two_records();
    let failed = AtomicUsize::new(0);
    now.disk.record_hook = Box::new(move |number| {
        if number == 24 && failed.fetch_add(1, Ordering::Relaxed) < 2 {
            return Err(std::io::Error::from_raw_os_error(CRC));
        }
        Ok(())
    });
    refresh(&mut old, now, grew(24)).unwrap();

    let expected = in_two_records().scan();
    assert_eq!(everything(&old.tree), everything(&expected.tree));
    assert_eq!(cursor(&old.meta), (77, 10_000));
}

#[test]
fn a_file_read_before_it_listed_its_extension_is_read_again() {
    let mut old = scanned_without_the_base();
    let mut now = in_two_records();
    // The first read of record 24, which is its own, finds it without the list.
    let early = named(root(), "file");
    now.disk.early_records = Mutex::new(vec![(24, early.build(), 1)]);
    let asked = AtomicBool::new(false);
    now.disk.record_hook = Box::new(move |number| {
        if number == 24 {
            asked.store(true, Ordering::Relaxed);
        }
        if number == 170 {
            while !asked.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    });
    refresh(&mut old, now, grew(24)).unwrap();

    let expected = in_two_records().scan();
    assert_eq!(everything(&old.tree), everything(&expected.tree));
}

/// An extension of `base` with a stream of so many clusters.
fn part(base: u64, stream: &str, clusters: u64) -> RecordBuilder {
    let content = NonResident::plain(clusters, clusters * CLUSTER);
    RecordBuilder::new()
        .base(base)
        .non_resident(DATA, stream, content)
}

/// A file in record `number` with 100 bytes of its own, and these streams in the extensions
/// with these numbers.
fn in_parts(number: u64, name: &str, streams: &[(&str, u64)]) -> RecordBuilder {
    let own = reference(number, 1);
    let mut list = vec![
        list_entry(STANDARD_INFORMATION, 0, own),
        list_entry(FILE_NAME, 0, own),
        list_entry(DATA, 0, own),
    ];
    for &(stream, extension) in streams {
        list.push(named_list_entry(DATA, stream, reference(extension, 1)));
    }
    let file = named(root(), name);
    let file = match streams {
        [] => file,
        _ => file.resident(ATTRIBUTE_LIST, "", &list.concat()),
    };
    file.resident(DATA, "", &[1; 100])
}

/// Counts the reads of each record: the first has number 1.
fn counted() -> impl Fn(u64) -> usize + Send + Sync + 'static {
    let counts = Mutex::new(BTreeMap::new());
    move |number| {
        let mut counts = counts.lock().unwrap();
        let count = counts.entry(number).or_insert(0);
        *count += 1;
        *count
    }
}

fn unreadable() -> std::io::Error {
    std::io::Error::from_raw_os_error(CRC)
}

/// The clusters of everything in the tree that is not there to fill the volume.
fn clusters(tree: &Tree) -> u64 {
    let entries = everything(tree);
    let others = entries.iter().filter(|(path, entry)| {
        !path.starts_with("ballast")
            && !path.starts_with('$')
            && !entry.2.contains(Flags::DIRECTORY)
    });
    others.map(|(_, entry)| entry.1.allocated / CLUSTER).sum()
}

#[test]
fn an_extension_that_heals_between_two_looks_is_counted_once() {
    let mut old = scanned_without_the_base();
    let before = everything(&old.tree);
    assert_eq!(clusters(&old.tree), 5);
    let mut now = in_two_records();
    let read = counted();
    now.disk.record_hook = Box::new(move |number| match number {
        170 if read(number) <= 5 => Err(unreadable()),
        _ => Ok(()),
    });
    refresh(&mut old, now, grew(24)).unwrap();

    // It was not readable in any of the three rounds.
    assert_eq!(clusters(&old.tree), 5);
    assert_eq!(everything(&old.tree), before);
    assert_eq!(cursor(&old.meta), (77, 4_096));
}

#[test]
fn a_second_extension_that_heals_later_is_not_left_out() {
    let after = || {
        let mut v = volume();
        v.put(24, in_parts(24, "file", &[("a", 170), ("b", 171)]));
        v.put(170, part(reference(24, 1), "a", 10));
        v.put(171, part(reference(24, 1), "b", 20));
        v
    };
    let mut old = {
        let mut v = volume();
        v.put(24, in_parts(24, "file", &[]));
        v.scan()
    };
    let mut now = after();
    // Record 24 is written in three steps: without a list, with one extension, and with both
    // once record 171, which does not read at first, does.
    let early = in_parts(24, "file", &[]).build();
    let halfway = in_parts(24, "file", &[("a", 170)]).build();
    let healed = Arc::new(AtomicBool::new(false));
    let has_healed = healed.clone();
    let read = counted();
    now.disk.record_now = Box::new(move |number| match number {
        24 if read(24) == 1 => Some(early.clone()),
        24 if !has_healed.load(Ordering::Relaxed) => Some(halfway.clone()),
        _ => None,
    });
    let read = counted();
    now.disk.record_hook = Box::new(move |number| {
        if number == 171 {
            if read(171) == 1 {
                return Err(unreadable());
            }
            healed.store(true, Ordering::Relaxed);
        }
        Ok(())
    });
    let entries =
        [24, 170, 171].map(|n| entry(2, 5_000 + n as i64, reference(n, 1), root(), GREW, "file"));
    refresh(&mut old, now, entries.to_vec()).unwrap();

    assert_eq!(clusters(&old.tree), 30);
    assert_eq!(everything(&old.tree), everything(&after().scan().tree));
    assert_eq!(cursor(&old.meta), (77, 10_000));
}

#[test]
fn an_extension_its_file_does_not_name_yet_is_counted_once() {
    // The extension comes first in the table, and is looked at first.
    let after = || {
        let mut v = volume();
        v.put(170, in_parts(170, "file", &[("extra", 24)]));
        v.put(24, part(reference(170, 1), "extra", 10));
        v
    };
    let known = || {
        let mut v = volume();
        v.put(170, in_parts(170, "file", &[]));
        v
    };
    // The file was there, or is as new as its extension.
    for (old_volume, early) in [
        (known(), in_parts(170, "file", &[]).build()),
        (volume(), RecordBuilder::new().unused().build()),
    ] {
        let mut old = old_volume.scan();
        let mut now = after();
        let read = counted();
        now.disk.record_now = Box::new(move |number| match number {
            170 if read(170) == 1 => Some(early.clone()),
            _ => None,
        });
        let entries =
            [24, 170].map(|n| entry(2, 5_000 + n as i64, reference(n, 1), root(), GREW, "file"));
        refresh(&mut old, now, entries.to_vec()).unwrap();

        assert_eq!(clusters(&old.tree), 10);
        assert_eq!(everything(&old.tree), everything(&after().scan().tree));
        assert_eq!(cursor(&old.meta), (77, 10_000));
    }
}

#[test]
fn an_extension_of_a_file_in_doubt_that_did_not_name_it_holds_the_cursor() {
    // One of the largest files, which are read without being named by the journal.
    let own = || in_parts(170, "file", &[]).non_resident(DATA, "own", NonResident::plain(300, 1));
    let mut old = {
        let mut v = volume();
        v.put(170, own());
        v.scan()
    };
    let before = everything(&old.tree);
    let mut now = volume();
    now.put(170, in_parts(170, "file", &[("extra", 24), ("more", 25)]));
    now.put(24, part(reference(170, 1), "extra", 10));
    now.disk.bad_records = vec![(25, CRC)];
    let early = own().build();
    let read = counted();
    now.disk.record_now = Box::new(move |number| match number {
        170 if read(170) == 1 => Some(early.clone()),
        _ => None,
    });
    refresh(&mut old, now, grew(24)).unwrap();

    assert_eq!(everything(&old.tree), before);
    assert_eq!(cursor(&old.meta), (77, 4_096));
}

#[test]
fn a_stray_is_not_settled_with_a_file_read_later() {
    // Record 40 is a stray of the file in the first two rounds. In the third one record 160
    // heals, and by then 40 has been freed.
    let file = |streams: &'static [(&'static str, u64)]| in_parts(24, "file", streams);
    let mut old = {
        let mut v = volume();
        v.put(24, file(&[]));
        v.scan()
    };
    let before = everything(&old.tree);
    let mut now = volume();
    now.put(24, file(&[]));
    now.put(40, part(reference(24, 1), "gone", 7));
    now.put(160, part(reference(24, 1), "late", 9));
    let free = RecordBuilder::new().sequence(2).unused().build();
    let last = file(&[("late", 160)]).build();
    let healed = Arc::new(AtomicBool::new(false));
    let has_healed = healed.clone();
    now.disk.record_now = Box::new(move |number| match number {
        24 if has_healed.load(Ordering::Relaxed) => Some(last.clone()),
        40 if has_healed.load(Ordering::Relaxed) => Some(free.clone()),
        _ => None,
    });
    let read = counted();
    now.disk.record_hook = Box::new(move |number| {
        if number == 160 {
            if read(160) <= 2 {
                return Err(unreadable());
            }
            healed.store(true, Ordering::Relaxed);
        }
        Ok(())
    });
    let entries =
        [24, 40, 160].map(|n| entry(2, 5_000 + n as i64, reference(n, 1), root(), GREW, "file"));
    refresh(&mut old, now, entries.to_vec()).unwrap();

    assert_eq!(everything(&old.tree), before);
    assert_eq!(cursor(&old.meta), (77, 4_096));
}

#[test]
fn a_file_with_a_stray_found_in_the_last_round_stays_as_it_was() {
    let with = |clusters: u64| {
        let content = NonResident::plain(clusters, clusters * CLUSTER);
        let mut v = volume();
        v.put(24, named(root(), "file").non_resident(DATA, "", content));
        v
    };
    let mut old = with(2).scan();
    let before = everything(&old.tree);
    let mut now = with(3);
    now.put(40, part(reference(24, 1), "more", 7));
    let read = counted();
    now.disk.record_hook = Box::new(move |number| match number {
        40 if read(40) <= 2 => Err(unreadable()),
        _ => Ok(()),
    });
    let entries = [24, 40].map(|n| entry(2, 5_000, reference(n, 1), root(), GREW, "file"));
    refresh(&mut old, now, entries.to_vec()).unwrap();

    assert_eq!(everything(&old.tree), before);
    assert_eq!(cursor(&old.meta), (77, 4_096));
}

#[test]
fn an_extension_that_a_damaged_file_claims_too_is_counted_once() {
    let parts = |v: &mut TestVolume| {
        v.put(24, in_parts(24, "damaged", &[]));
        v.put(170, part(reference(28, 1), "a", 5));
    };
    let mut old = {
        let mut v = volume();
        parts(&mut v);
        v.scan()
    };
    assert_eq!(clusters(&old.tree), 5);
    let mut now = volume();
    parts(&mut now);
    now.put(28, in_parts(28, "found", &[("a", 170)]));
    now.put(24, in_parts(24, "damaged", &[("a", 170)]));
    let entries = [24, 28].map(|n| entry(2, 5_000, reference(n, 1), root(), GREW, "file"));
    refresh(&mut old, now, entries.to_vec()).unwrap();

    assert_eq!(clusters(&old.tree), 5);
    assert_eq!(everything(&old.tree)["found"].1.allocated, 5 * CLUSTER);
    assert_eq!(cursor(&old.meta), (77, 4_096));
}

/// How many reads of each of the records 24, 40, 100, 160, 170 and 171 fail at first.
type Damage = [usize; 6];

/// The journal of a volume in which files have gained and lost extensions, in this order.
fn told_in(order: &[usize]) -> Vec<(i64, Vec<u8>)> {
    let files = [24, 100, 28, 29, 170, 160, 40, 171];
    let files = order.iter().map(|&at| reference(files[at], 1));
    let entries = files.zip(5_000..);
    entries
        .map(|(file, usn)| entry(2, usn, file, root(), GREW, "file"))
        .collect()
}

fn refresh_with_damage(damage: Damage, order: &[usize]) -> ScanOutcome {
    let mut old = {
        let mut v = volume();
        v.put(24, in_parts(24, "grows", &[]));
        v.put(100, in_parts(100, "shrinks", &[("lost", 40)]));
        v.put(40, part(reference(100, 1), "lost", 3));
        // Without its file, which could not be read.
        v.put(171, part(reference(29, 1), "b", 8));
        v.scan()
    };
    let mut now = changed_files();
    let read = counted();
    now.disk.record_hook = Box::new(move |number| {
        let damaged = [24, 40, 100, 160, 170, 171];
        match damaged.iter().position(|&n| n == number) {
            Some(at) if read(number) <= damage[at] => Err(unreadable()),
            _ => Ok(()),
        }
    });
    refresh(&mut old, now, told_in(order)).unwrap();
    old
}

fn changed_files() -> TestVolume {
    let mut v = volume();
    v.put(24, in_parts(24, "grows", &[("a", 170), ("b", 160)]));
    v.put(170, part(reference(24, 1), "a", 5));
    v.put(160, part(reference(24, 1), "b", 6));
    v.put(100, in_parts(100, "shrinks", &[]));
    // Now a part of a new file.
    v.put(40, part(reference(28, 1), "c", 4).sequence(2));
    let list = [
        list_entry(STANDARD_INFORMATION, 0, reference(28, 1)),
        list_entry(FILE_NAME, 0, reference(28, 1)),
        named_list_entry(DATA, "c", reference(40, 2)),
    ];
    v.put(
        28,
        named(root(), "new").resident(ATTRIBUTE_LIST, "", &list.concat()),
    );
    v.put(29, in_parts(29, "found", &[("b", 171)]));
    v.put(171, part(reference(29, 1), "b", 8));
    v
}

#[test]
fn neither_the_order_of_the_journal_nor_when_a_record_heals_matters() {
    let healthy = everything(&changed_files().scan().tree);
    let mut random = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move |limit: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random % limit as u64) as usize
    };
    for case in 0..40 {
        // Three failures are one in every round.
        let worst = if case % 2 == 0 { 3 } else { 4 };
        let damage: Damage = std::array::from_fn(|_| next(worst));
        let mut order: Vec<usize> = (0..8).collect();
        let first = refresh_with_damage(damage, &order);
        let heals = damage.iter().all(|&times| times < 3);
        let expected = (everything(&first.tree), cursor(&first.meta));
        assert_eq!(
            expected.1.1,
            if heals { 10_000 } else { 4_096 },
            "{damage:?}"
        );
        for _ in 0..5 {
            for last in (1..order.len()).rev() {
                order.swap(last, next(last + 1));
            }
            let shuffled = refresh_with_damage(damage, &order);
            let found = (everything(&shuffled.tree), cursor(&shuffled.meta));
            assert_eq!(found, expected, "{damage:?} {order:?}");
        }
        // What did not heal in time is put right by the next refresh.
        let mut last = first;
        if !heals {
            refresh(&mut last, changed_files(), told_in(&order)).unwrap();
        }
        assert_eq!(everything(&last.tree), healthy, "{damage:?}");
        assert_eq!(cursor(&last.meta), (77, 10_000), "{damage:?}");
    }
}

fn refresh_counting_reads(now: TestVolume, records_again: usize) -> (Refresh, Vec<u64>, Tree) {
    let mut old = volume().scan();
    let mut now = now;
    now.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    let (scanner, disk) = now.scanner(None);
    let scanner = scanner.with_refresh_limits(NO_PAUSES, records_again);
    let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());
    let reads = disk.record_reads.lock().unwrap().clone();
    (result.unwrap(), reads, old.tree)
}

#[test]
fn only_what_belongs_to_a_file_leads_further() {
    // From record 24 on, each file lists the next one.
    let mut files = volume();
    // And here each extension says it is a part of the next one.
    let mut extensions = volume();
    for number in 24..180 {
        files.put(
            number,
            in_parts(number, &format!("file {number}"), &[("a", number + 1)]),
        );
        extensions.put(number, part(reference(number + 1, 1), "a", 1));
    }
    for mut now in [files, extensions] {
        now.disk.entries = grew(24);
        let (result, reads, _) = refresh_counting_reads(now, MANY);
        assert_eq!(result, Refresh::Updated { changed: 1 });
        assert!(!reads.contains(&26), "{reads:?}");
    }
}

#[test]
fn lists_full_of_senseless_numbers_need_a_full_scan() {
    const LISTED: u64 = 8_000;
    let mut now = volume();
    for file in 0..15 {
        let first = 10_000 + file * LISTED;
        let list: Vec<u8> = (first..first + LISTED)
            .flat_map(|number| list_entry(DATA, 0, reference(number, 1)))
            .collect();
        let clusters = (list.len() as u64).div_ceil(CLUSTER);
        let lcn = 3_000 + file * clusters;
        let at = (lcn * CLUSTER) as usize;
        now.disk.bytes[at..at + list.len()].copy_from_slice(&list);
        let attribute = NonResident {
            last_vcn: clusters - 1,
            allocated: clusters * CLUSTER,
            real: list.len() as u64,
            runs: encode_runs(&[(Some(lcn), clusters)]),
            ..NonResident::default()
        };
        let name = format!("file {file}");
        now.put(
            24 + file,
            named(root(), &name).non_resident(ATTRIBUTE_LIST, "", attribute),
        );
    }
    now.disk.entries = (24..39).flat_map(grew).collect();
    let (result, reads, _) = refresh_counting_reads(now, MANY);

    let reason = FullScanReason::TooManyChanges;
    assert_eq!(result, Refresh::FullScanNeeded(reason));
    assert!(reads.len() < 90_000, "{} of 120,000 read", reads.len());
}

#[test]
fn a_reference_that_does_not_belong_is_charged_once_for_each_look() {
    // Record 170 is another file. In the first round it is one record read for nothing. In each
    // of the other two it is read again, and so is record 24.
    for (enough, again) in [(true, 5), (false, 4)] {
        let mut now = volume();
        now.put(24, in_parts(24, "file", &[("a", 170)]));
        now.put(170, named(root(), "other"));
        now.disk.entries = grew(24);
        let (result, ..) = refresh_counting_reads(now, again);
        let expected = match enough {
            true => Refresh::Updated { changed: 1 },
            false => Refresh::FullScanNeeded(FullScanReason::TooManyChanges),
        };
        assert_eq!(result, expected, "{again}");
    }
}

#[test]
fn attribute_lists_with_too_many_entries_need_a_full_scan() {
    // One file has its list in its record, with three entries for itself and one for each of two
    // extensions. The other has a list elsewhere, which counts by its length.
    let len = 3_200;
    let needed = 3 + 1 + len / 0x1A;
    for (limit, enough) in [(needed, true), (needed - 1, false)] {
        let mut now = volume();
        now.put(24, in_parts(24, "file", &[("a", 100), ("b", 101)]));
        now.put(100, part(reference(24, 1), "a", 2));
        now.put(101, part(reference(24, 1), "b", 3));
        let own = reference(25, 1);
        let mut last = list_entry(FILE_NAME, 0, own);
        last.resize(len - 0x20, 0);
        put16(&mut last, 4, len as u16 - 0x20);
        let list = [list_entry(STANDARD_INFORMATION, 0, own), last].concat();
        let at = (3_000 * CLUSTER) as usize;
        now.disk.bytes[at..at + list.len()].copy_from_slice(&list);
        let attribute = NonResident {
            allocated: CLUSTER,
            real: len as u64,
            runs: encode_runs(&[(Some(3_000), 1)]),
            ..NonResident::default()
        };
        let other = named(root(), "other").non_resident(ATTRIBUTE_LIST, "", attribute);
        now.put(25, other);
        now.disk.entries = [24, 25].into_iter().flat_map(grew).collect();
        now.disk.journal = Some(Cursor {
            journal_id: 77,
            next_usn: 10_000,
        });
        let mut old = volume().scan();
        let scanner = now.scanner(None).0.with_list_limit(limit);
        // Without a second look, which would count again.
        let scanner = scanner.with_refresh_limits(NO_PAUSES, 0);
        let result = scanner.refresh(&mut old.tree, &mut old.meta, &Progress::default());
        let expected = match enough {
            true => Refresh::Updated { changed: 2 },
            false => Refresh::FullScanNeeded(FullScanReason::TooManyChanges),
        };
        assert_eq!(result.unwrap(), expected, "{limit}");
    }
}

#[test]
fn the_extensions_a_file_really_has_are_never_too_many() {
    let mut now = volume();
    let streams: Vec<String> = (0..12).map(|n| format!("{n}")).collect();
    let parts: Vec<(&str, u64)> = streams.iter().map(String::as_str).zip(100..).collect();
    now.put(24, in_parts(24, "file", &parts));
    for &(stream, number) in &parts {
        now.put(number, part(reference(24, 1), stream, 2));
    }
    now.disk.entries = grew(24);
    let (result, _, tree) = refresh_counting_reads(now, 0);

    assert_eq!(result, Refresh::Updated { changed: 1 });
    assert_eq!(clusters(&tree), 24);
}

#[test]
fn an_extension_whose_number_was_read_for_an_older_file_is_still_of_the_round() {
    // Record 170 was a file, and is now an extension of file 24. Both grow after the first
    // round. In the second one only a damaged file that also lists record 170 is read again.
    let mut old = {
        let mut v = volume();
        v.put(170, in_parts(170, "older", &[]));
        v.put(24, in_parts(24, "file", &[]));
        v.scan()
    };
    let file = |number: u64, name: &str, clusters: u64| {
        let own = reference(number, 1);
        let list = [
            list_entry(STANDARD_INFORMATION, 0, own),
            list_entry(FILE_NAME, 0, own),
            named_list_entry(DATA, "a", reference(170, 2)),
            named_list_entry(DATA, "b", own),
        ];
        named(root(), name)
            .resident(ATTRIBUTE_LIST, "", &list.concat())
            .non_resident(DATA, "b", NonResident::plain(clusters, clusters * CLUSTER))
    };
    let extension = |clusters| part(reference(24, 1), "a", clusters).sequence(2);
    let mut now = volume();
    now.put(24, file(24, "file", 30));
    now.put(170, extension(9));
    now.put(99, file(99, "damaged", 1));
    let early = [file(24, "file", 10).build(), extension(5).build()];
    let read = counted();
    now.disk.record_now = Box::new(move |number| match number {
        24 if read(24) == 1 => Some(early[0].clone()),
        170 if read(170) == 1 => Some(early[1].clone()),
        _ => None,
    });
    let read = counted();
    now.disk.record_hook = Box::new(move |number| match number {
        99 if read(99) == 1 => Err(unreadable()),
        _ => Ok(()),
    });
    let entries = [170, 24, 99].map(|n| entry(2, 5_000, reference(n, 1), root(), GREW, "file"));
    refresh(&mut old, now, entries.to_vec()).unwrap();

    let after = everything(&old.tree);
    assert!(!after.contains_key("older"));
    assert_eq!(after["file"].1.allocated, 39 * CLUSTER);
}
