//! Saving a scan and reopening it, on volumes that exist only in memory and in temporary
//! folders.

#![cfg(windows)]

#[allow(dead_code)]
#[path = "support/record_builder.rs"]
mod record_builder;
#[allow(dead_code)]
#[path = "support/test_volume.rs"]
mod test_volume;

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use record_builder::*;
use test_volume::*;
use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{
    FullScanReason, Method, PreparedRefresh, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::snapshot::{self, SnapshotMeta};
use unhoard_core::tree::{Tree, TreeBuilder};
use unhoard_win::ntfs::journal::Cursor;
use unhoard_win::scanner::{NtfsScanner, Target, choose_scanner};
use unhoard_win::store::{Opened, Store, open, reopen};
use unhoard_win::volume::{DriveKind, Volume};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
use windows_sys::Win32::System::Ioctl::{USN_REASON_CLOSE, USN_REASON_FILE_CREATE};

/// Records of files that are only there to make a volume large.
const BALLAST: std::ops::Range<u64> = 200..460;
const HOUR: i64 = 3600;

fn a_volume() -> Volume {
    Volume {
        root: "T:\\".to_string(),
        label: String::new(),
        file_system: "NTFS".to_string(),
        volume_id: VOLUME_ID,
        total: 1 << 30,
        free: 1 << 29,
        kind: DriveKind::Fixed,
        rotational: Some(false),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// A volume with `files` named `file N`, from record 24 up.
fn disk(files: u64) -> TestVolume {
    let mut volume = TestVolume::new();
    for number in 24..24 + files {
        let record = named(root(), &format!("file {number}")).resident(DATA, "", &[1; 10]);
        volume.put(number, record);
    }
    volume
}

fn large_disk() -> TestVolume {
    let runs = [(4, 48), (900, 48), (300, 32)];
    let mut volume = TestVolume::with_layout(1024, CLUSTER, &runs, 512);
    for number in BALLAST {
        let record = named(root(), &format!("file {number}")).resident(DATA, "", &[1; 10]);
        volume.put(number, record);
    }
    volume
}

/// One entry of the journal, version 2.
fn created(usn: i64, number: u64) -> (i64, Vec<u8>) {
    let mut bytes = vec![0; 64];
    put32(&mut bytes, 0, 64);
    put16(&mut bytes, 4, 2);
    put64(&mut bytes, 8, reference(number, 1));
    put64(&mut bytes, 16, root());
    put64(&mut bytes, 24, usn as u64);
    put32(&mut bytes, 40, USN_REASON_FILE_CREATE | USN_REASON_CLOSE);
    put16(&mut bytes, 56, 2);
    put16(&mut bytes, 58, 60);
    put16(&mut bytes, 60, u16::from(b'x'));
    (usn, bytes)
}

/// The volume after these records were created.
fn after(mut volume: TestVolume, numbers: &[u64]) -> TestVolume {
    for (i, &number) in numbers.iter().enumerate() {
        let record = named(root(), &format!("new {number}")).resident(DATA, "", &[1; 10]);
        volume.put(number, record);
        volume.disk.entries.push(created(5_000 + i as i64, number));
    }
    volume.disk.journal = Some(Cursor {
        journal_id: 77,
        next_usn: 10_000,
    });
    volume
}

fn open_disk(
    disk: TestVolume,
    store: Option<&Store>,
    force_full: bool,
) -> Result<Opened, ScanError> {
    let scanner = disk.scanner(None).0;
    reopen(
        &a_volume(),
        &scanner,
        store,
        force_full,
        &Progress::default(),
    )
}

/// Opens and saves, as `open` does.
fn open_and_save(disk: TestVolume, store: &Store) -> Opened {
    let mut opened = open_disk(disk, Some(store), false).unwrap();
    opened.save(store);
    assert!(opened.save_error.is_none(), "{:?}", opened.save_error);
    opened
}

fn names(tree: &Tree) -> Vec<String> {
    let mut names: Vec<_> = tree
        .children(tree.root())
        .map(|id| String::from_utf8_lossy(tree.name(id)).into_owned())
        .filter(|name| !name.starts_with('$'))
        .collect();
    names.sort();
    names
}

fn temporary() -> (tempfile::TempDir, Store) {
    let folder = tempfile::TempDir::new().unwrap();
    let store = Store {
        dir: folder.path().join("Unhoard").join("scans"),
    };
    (folder, store)
}

fn saved_file(store: &Store) -> PathBuf {
    store.dir.join(format!("{VOLUME_ID:016x}.unhd"))
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A tree of the root and one file, with a chosen root and file id.
fn small_tree(root_name: &str) -> Tree {
    let mut builder = TreeBuilder::new(5, root_name.as_bytes());
    builder.add(&Record {
        file_id: 24,
        links: &[Link {
            parent_id: 5,
            name: b"one",
        }],
        logical: 10,
        allocated: 4096,
        modified: 0,
        flags: Flags::default(),
    });
    builder.finish()
}

fn meta(volume_id: u64) -> SnapshotMeta {
    SnapshotMeta {
        volume_id,
        taken_at: now(),
        cursor: Cursor {
            journal_id: 77,
            next_usn: 4_096,
        }
        .to_bytes(),
    }
}

/// Answers as told, for what a volume in memory cannot show.
struct Fake {
    method: Method,
    volume_id: u64,
    unreadable: u64,
    cursor: bool,
    gone: bool,
    scanned: fn(&Progress),
    prepared: fn(&Progress),
    /// What was asked of it, in this order.
    asked: RefCell<Vec<&'static str>>,
}

impl Fake {
    fn new() -> Self {
        Self {
            method: Method::FileIndex,
            volume_id: VOLUME_ID,
            unreadable: 0,
            cursor: true,
            gone: false,
            scanned: |_| {},
            prepared: |_| {},
            asked: RefCell::default(),
        }
    }
}

impl Fake {
    fn answer(&self, progress: &Progress) -> Result<Refresh, ScanError> {
        (self.scanned)(progress);
        if self.gone {
            return Err(ScanError::NotFound);
        }
        Ok(Refresh::Updated { changed: 0 })
    }
}

impl Scanner for Fake {
    fn scan(&self, progress: &Progress) -> Result<ScanOutcome, ScanError> {
        self.asked.borrow_mut().push("scan");
        (self.scanned)(progress);
        let mut meta = meta(self.volume_id);
        if !self.cursor {
            meta.cursor.clear();
        }
        Ok(ScanOutcome {
            tree: small_tree("T:\\"),
            meta,
            method: self.method,
            unreadable: self.unreadable,
        })
    }

    fn prepare(&self, progress: &Progress) -> Option<Box<dyn PreparedRefresh + '_>> {
        self.asked.borrow_mut().push("prepare");
        (self.prepared)(progress);
        Some(Box::new(FakePrepared(self)))
    }

    fn refresh(
        &self,
        _tree: &mut Tree,
        _meta: &mut SnapshotMeta,
        progress: &Progress,
    ) -> Result<Refresh, ScanError> {
        self.asked.borrow_mut().push("refresh");
        self.answer(progress)
    }
}

struct FakePrepared<'a>(&'a Fake);

impl PreparedRefresh for FakePrepared<'_> {
    fn refresh(
        self: Box<Self>,
        _tree: &mut Tree,
        _meta: &mut SnapshotMeta,
        progress: &Progress,
    ) -> Result<Refresh, ScanError> {
        self.0.asked.borrow_mut().push("prepared_refresh");
        self.0.answer(progress)
    }
}

impl Drop for FakePrepared<'_> {
    fn drop(&mut self) {
        self.0.asked.borrow_mut().push("release");
    }
}

fn open_fake(fake: &Fake, store: &Store) -> Result<Opened, ScanError> {
    reopen(&a_volume(), fake, Some(store), false, &Progress::default())
}

#[test]
fn second_open_refreshes_instead_of_scanning() {
    let (_folder, store) = temporary();

    let first = open_and_save(disk(30), &store);
    assert_eq!(first.full_scan_reason, Some(FullScanReason::NoSnapshot));
    assert!(first.save_due);
    assert!(first.seconds.scan.is_some() && first.seconds.save.is_some());
    assert!(first.seconds.refresh.is_none());

    let second = open_disk(after(disk(30), &[60]), Some(&store), false).unwrap();
    assert_eq!(second.full_scan_reason, None);
    assert_eq!(second.outcome.method, Method::FileIndex);
    let found = names(&second.outcome.tree);
    assert_eq!(found.len(), 31);
    assert!(found.contains(&"new 60".to_string()), "{found:?}");
    assert!(second.seconds.load.is_some() && second.seconds.refresh.is_some());
    assert!(second.seconds.scan.is_none());
    // One entry in a handful is more than 1%.
    assert!(second.save_due);
}

#[test]
fn only_a_saved_scan_has_the_refresh_prepared() {
    let (_folder, store) = temporary();
    let asked = |store, force_full| {
        let fake = Fake::new();
        reopen(&a_volume(), &fake, store, force_full, &Progress::default()).unwrap();
        fake.asked.into_inner()
    };
    assert_eq!(asked(None, false), ["scan"]);
    assert_eq!(asked(Some(&store), false), ["scan"]);
    open_and_save(disk(30), &store);
    assert_eq!(
        asked(Some(&store), false),
        ["prepare", "prepared_refresh", "release"]
    );
    assert_eq!(asked(Some(&store), true), ["scan"]);
}

#[test]
fn what_was_prepared_is_released_before_a_full_scan() {
    let (_folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    let good = fs::read(saved_file(&store)).unwrap();
    let saved = |root_name, volume_id| {
        let mut bytes = Vec::new();
        snapshot::save(&small_tree(root_name), &meta(volume_id), &mut bytes).unwrap();
        bytes
    };
    for unusable in [
        b"not a saved scan".to_vec(),
        saved("T:\\", VOLUME_ID + 1),
        saved("U:\\", VOLUME_ID),
    ] {
        fs::write(saved_file(&store), unusable).unwrap();
        let fake = Fake::new();
        open_fake(&fake, &store).unwrap();
        assert_eq!(fake.asked.into_inner(), ["prepare", "release", "scan"]);
    }

    fs::write(saved_file(&store), good).unwrap();
    let mut fake = Fake::new();
    fake.prepared = Progress::cancel;
    let result = open_fake(&fake, &store);
    assert!(matches!(result, Err(ScanError::Cancelled)));
    assert_eq!(fake.asked.into_inner(), ["prepare", "release"]);
}

#[test]
fn what_was_prepared_for_an_unusable_scan_is_not_used_later() {
    let (_folder, store) = temporary();
    open_and_save(disk(3), &store);
    let times_read = |bad: Option<&[u8]>| {
        fs::write(saved_file(&store), bad.unwrap_or_default()).unwrap();
        // A file that cannot be read has a prepared refresh done again without what was prepared.
        let mut now = disk(3);
        now.disk.bad_records = vec![(24, CRC)];
        let (scanner, disk) = now.scanner(None);
        let store = bad.map(|_| &store);
        let progress = Progress::default();
        let opened = reopen(&a_volume(), &scanner, store, false, &progress).unwrap();
        let ScanOutcome {
            mut tree, mut meta, ..
        } = opened.outcome;
        disk.record_reads.lock().unwrap().clear();
        scanner.refresh(&mut tree, &mut meta, &progress).unwrap();
        let read = disk.record_reads.lock().unwrap();
        read.iter().filter(|&&number| number == 24).count()
    };
    assert_eq!(times_read(None), 3);
    assert_eq!(times_read(Some(b"not a saved scan")), 3);
}

#[test]
fn a_volume_no_longer_mounted_in_its_folder_is_not_an_empty_one() {
    let (folder, store) = temporary();
    // What is left of the place it was mounted in.
    let mounted = folder.path().join("mounted");
    fs::create_dir(&mounted).unwrap();
    let mut volume = a_volume();
    volume.root = format!("{}\\", mounted.display());
    store
        .save(&small_tree(&volume.root), &meta(VOLUME_ID))
        .unwrap();

    for store in [None, Some(&store)] {
        let told = Arc::new(AtomicBool::new(false));
        let tell = Arc::clone(&told);
        let scanner =
            NtfsScanner::new(&volume).on_fallback(move |_| tell.store(true, Ordering::Relaxed));
        let result = reopen(&volume, &scanner, store, false, &Progress::default());
        let result = result.map(|opened| (opened.outcome.method, opened.outcome.tree.len()));
        assert!(matches!(result, Err(ScanError::NotFound)), "{result:?}");
        assert!(!told.load(Ordering::Relaxed));
    }
}

/// Without an administrator, and on anything but NTFS, a volume is scanned folder by folder.
#[test]
fn a_volume_no_longer_mounted_is_not_an_empty_one_to_the_walk_either() {
    let (folder, store) = temporary();
    let mounted = folder.path().join("mounted");
    fs::create_dir(&mounted).unwrap();
    let mut volume = a_volume();
    volume.root = format!("{}\\", mounted.display());
    volume.file_system = "exFAT".to_string();
    let target = Target::Volume(volume);

    let opened = open(&target, Some(&store), false, &Progress::default());
    let opened = opened.map(|opened| opened.outcome.tree.len());
    assert!(matches!(opened, Err(ScanError::NotFound)), "{opened:?}");
    let scanned = choose_scanner(&target).scan(&Progress::default());
    let scanned = scanned.map(|outcome| outcome.tree.len());
    assert!(matches!(scanned, Err(ScanError::NotFound)), "{scanned:?}");

    // The same folder chosen as a folder is just an empty one.
    let chosen = choose_scanner(&Target::Folder(mounted));
    let outcome = chosen.scan(&Progress::default()).unwrap();
    assert_eq!(outcome.tree.len(), 1);
}

#[test]
fn a_small_change_is_not_saved_again() {
    let (_folder, store) = temporary();
    open_and_save(large_disk(), &store);
    let before = fs::read(saved_file(&store)).unwrap();

    let mut unchanged = open_disk(after(large_disk(), &[40]), Some(&store), false).unwrap();
    assert_eq!(unchanged.full_scan_reason, None);
    assert!(!unchanged.save_due);
    unchanged.save(&store);
    assert_eq!(fs::read(saved_file(&store)).unwrap(), before);
    assert!(unchanged.seconds.save.is_none());

    let numbers = [40, 41, 42];
    let many = open_disk(after(large_disk(), &numbers), Some(&store), false).unwrap();
    assert_eq!(many.full_scan_reason, None);
    assert!(many.save_due);
}

#[test]
fn an_old_saved_scan_is_saved_again() {
    let (_folder, store) = temporary();
    let first = open_and_save(large_disk(), &store);
    for (age, due) in [(5 * HOUR, false), (7 * HOUR, true), (-HOUR, true)] {
        let mut meta = first.outcome.meta.clone();
        meta.taken_at = now() - age;
        store.save(&first.outcome.tree, &meta).unwrap();

        let second = open_disk(large_disk(), Some(&store), false).unwrap();

        assert_eq!(second.full_scan_reason, None);
        assert_eq!(second.save_due, due, "{age}");
    }
}

#[test]
fn corrupt_file_leads_to_full_scan() {
    let (_folder, store) = temporary();
    open_and_save(disk(3), &store);
    let good = fs::read(saved_file(&store)).unwrap();
    let mut flipped = good.clone();
    flipped[good.len() / 2] ^= 1;
    let mut version = good.clone();
    version[4] = 9;
    let longer = [&good[..], &[0]].concat();

    for bad in [
        &b""[..],
        b"not a saved scan",
        &good[..good.len() - 1],
        &flipped,
        &version,
        &longer,
    ] {
        fs::write(saved_file(&store), bad).unwrap();

        let opened = open_disk(disk(3), Some(&store), false).unwrap();

        assert_eq!(
            opened.full_scan_reason,
            Some(FullScanReason::SnapshotUnusable),
            "{} bytes",
            bad.len()
        );
        assert_eq!(
            names(&opened.outcome.tree),
            ["file 24", "file 25", "file 26"]
        );
        assert!(opened.save_due);
    }

    fs::remove_file(saved_file(&store)).unwrap();
    fs::create_dir(saved_file(&store)).unwrap();
    let opened = open_disk(disk(3), Some(&store), false).unwrap();
    assert_eq!(
        opened.full_scan_reason,
        Some(FullScanReason::SnapshotUnusable)
    );
}

#[test]
fn a_file_too_large_for_its_volume_is_not_read() {
    let (_folder, store) = temporary();
    open_and_save(disk(3), &store);
    let file = OpenOptions::new()
        .write(true)
        .open(saved_file(&store))
        .unwrap();
    // More than the volume of 1 GiB could hold; a sparse length costs no space to set.
    file.set_len(2 << 30).unwrap();
    drop(file);

    let opened = open_disk(disk(3), Some(&store), false).unwrap();

    assert_eq!(
        opened.full_scan_reason,
        Some(FullScanReason::SnapshotUnusable)
    );
}

#[test]
fn snapshot_of_another_volume_is_ignored() {
    let (_folder, store) = temporary();
    open_and_save(disk(3), &store);

    for (root_name, volume_id) in [("T:\\", VOLUME_ID + 1), ("U:\\", VOLUME_ID)] {
        let mut bytes = Vec::new();
        snapshot::save(&small_tree(root_name), &meta(volume_id), &mut bytes).unwrap();
        fs::write(saved_file(&store), bytes).unwrap();

        let opened = open_disk(disk(3), Some(&store), false).unwrap();

        assert_eq!(
            opened.full_scan_reason,
            Some(FullScanReason::VolumeChanged),
            "{root_name} {volume_id:x}"
        );
        assert_eq!(
            names(&opened.outcome.tree),
            ["file 24", "file 25", "file 26"]
        );
    }
}

#[test]
fn the_case_of_a_drive_letter_does_not_matter() {
    let (_folder, store) = temporary();
    store.save(&small_tree("t:\\"), &meta(VOLUME_ID)).unwrap();

    let opened = open_fake(&Fake::new(), &store).unwrap();

    assert_eq!(opened.full_scan_reason, None);
}

#[test]
fn a_failed_refresh_leads_to_a_full_scan() {
    let (_folder, store) = temporary();
    open_and_save(disk(3), &store);
    let mut broken = after(disk(3), &[40]);
    broken.disk.journal_error = Some(ERROR_ACCESS_DENIED);

    let opened = open_disk(broken, Some(&store), false).unwrap();

    assert_eq!(opened.full_scan_reason, Some(FullScanReason::HistoryLost));
    assert_eq!(names(&opened.outcome.tree).len(), 4);
    assert!(opened.save_due);
}

#[test]
fn failed_scan_keeps_the_previous_file() {
    let (_folder, store) = temporary();
    open_and_save(disk(3), &store);
    let before = fs::read(saved_file(&store)).unwrap();

    let mut broken = after(disk(3), &[40]);
    broken.disk.journal_error = Some(ERROR_ACCESS_DENIED);
    broken.disk.hook = Box::new(|_| Err(io::Error::other("unplugged")));
    let error = open_disk(broken, Some(&store), false).err().unwrap();

    assert!(matches!(error, ScanError::Io(_)), "{error:?}");
    assert_eq!(fs::read(saved_file(&store)).unwrap(), before);
    assert_eq!(files_in(&store.dir).len(), 1);
}

#[test]
fn cancelling_stops_between_the_stages() {
    let (_folder, store) = temporary();
    let scanner = disk(3).scanner(None).0;
    let progress = Progress::default();
    progress.cancel();
    let result = reopen(&a_volume(), &scanner, Some(&store), false, &progress);
    assert!(matches!(result, Err(ScanError::Cancelled)));

    // A stage that ends without noticing is not followed by the next.
    let fake = Fake {
        scanned: |progress| progress.cancel(),
        ..Fake::new()
    };
    for saved in [false, true] {
        if saved {
            store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
        }
        let result = open_fake(&fake, &store);
        assert!(matches!(result, Err(ScanError::Cancelled)), "{saved}");
    }
}

#[test]
fn a_forced_full_scan_ignores_the_saved_one_and_replaces_it() {
    let (_folder, store) = temporary();
    open_and_save(disk(3), &store);

    let opened = open_disk(disk(4), Some(&store), true).unwrap();

    assert_eq!(opened.full_scan_reason, Some(FullScanReason::Requested));
    assert!(opened.seconds.load.is_none());
    assert!(opened.save_due);
    assert_eq!(names(&opened.outcome.tree).len(), 4);

    let mut opened = opened;
    opened.save(&store);
    assert!(opened.save_error.is_none(), "{:?}", opened.save_error);
    let (saved, _) = store.load(VOLUME_ID).map_err(|r| format!("{r:?}")).unwrap();
    assert_eq!(names(&saved).len(), 4);
}

#[test]
fn a_drive_that_is_gone_ends_the_opening() {
    let (_folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    let fake = Fake {
        gone: true,
        ..Fake::new()
    };

    let result = open_fake(&fake, &store);

    assert!(matches!(result, Err(ScanError::NotFound)));
}

#[test]
fn only_refreshable_scans_are_saved() {
    let (_folder, store) = temporary();

    for fake in [
        Fake {
            method: Method::Walk,
            ..Fake::new()
        },
        Fake {
            volume_id: 0,
            ..Fake::new()
        },
        // A volume without a change journal.
        Fake {
            cursor: false,
            ..Fake::new()
        },
    ] {
        let opened = open_fake(&fake, &store).unwrap();
        assert!(!opened.save_due);
    }
}

#[test]
fn a_folder_is_neither_loaded_nor_saved() {
    let (folder, store) = temporary();
    let scanned = folder.path().join("scanned");
    fs::create_dir(&scanned).unwrap();
    fs::write(scanned.join("data"), [1; 10]).unwrap();

    for (force_full, reason) in [
        (false, FullScanReason::NotSupported),
        (true, FullScanReason::Requested),
    ] {
        let target = Target::Folder(scanned.clone());
        let opened = open(&target, Some(&store), force_full, &Progress::default()).unwrap();
        assert_eq!(opened.full_scan_reason, Some(reason));
        assert_eq!(
            opened.outcome.tree.totals(opened.outcome.tree.root()).files,
            1
        );
        assert!(!opened.save_due);
    }
    assert!(!store.dir.exists());
}

#[test]
fn what_could_not_be_read_is_still_counted_after_reopening() {
    let (_folder, store) = temporary();
    let fake = Fake {
        unreadable: 3,
        ..Fake::new()
    };

    let mut first = open_fake(&fake, &store).unwrap();
    assert_eq!(first.outcome.unreadable, 3);
    first.save(&store);
    let second = open_fake(&fake, &store).unwrap();

    assert_eq!(second.full_scan_reason, None);
    assert_eq!(second.outcome.unreadable, 3);
}

#[test]
fn failed_save_still_returns_the_scan() {
    let (folder, _) = temporary();
    let file = folder.path().join("a file");
    fs::write(&file, "kept").unwrap();
    let store = Store {
        dir: file.join("scans"),
    };

    let mut opened = open_disk(disk(3), Some(&store), false).unwrap();
    opened.save(&store);

    assert!(opened.save_error.is_some());
    assert_eq!(names(&opened.outcome.tree).len(), 3);
    assert_eq!(fs::read(&file).unwrap(), b"kept");
}

#[test]
fn a_save_that_fails_keeps_the_old_file_and_leaves_nothing_behind() {
    let (_folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    let before = fs::read(saved_file(&store)).unwrap();
    // Held without sharing deletion, so it cannot be replaced.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(saved_file(&store))
        .unwrap();

    let result = store.save(&small_tree("U:\\"), &meta(VOLUME_ID));

    drop(held);
    assert!(result.is_err());
    assert_eq!(fs::read(saved_file(&store)).unwrap(), before);
    assert_eq!(files_in(&store.dir).len(), 1);

    // A name the format refuses fails while writing.
    let odd = TreeBuilder::new(5, b"T:\\").finish();
    let mut meta = meta(VOLUME_ID);
    meta.cursor = vec![0; snapshot::MAX_CURSOR_BYTES + 1];
    assert!(store.save(&odd, &meta).is_err());
    assert_eq!(files_in(&store.dir).len(), 1);
}

#[test]
fn saves_at_the_same_time_do_not_harm_each_other() {
    let (_folder, store) = temporary();
    let dir = store.dir.clone();

    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let store = Store { dir: dir.clone() };
                for _ in 0..25 {
                    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
                    // Readers meet the writers too.
                    store.load(VOLUME_ID).map(|_| ()).unwrap();
                }
            });
        }
    });

    assert_eq!(files_in(&store.dir), [format!("{VOLUME_ID:016x}.unhd")]);
}

#[test]
fn only_old_provisional_files_of_our_own_are_removed() {
    let (_folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    let name = format!("{VOLUME_ID:016x}.unhd");
    let old = format!("{name}.12-34-0.tmp");
    let fresh = format!("{name}.12-35-0.tmp");
    let others = [
        "notes.tmp".to_string(),
        format!("{name}.tmp"),
        format!("{name}.12-x-0.tmp"),
        format!("{name}.12-34-0.tmp.bak"),
        "0123.unhd.12-34-0.tmp".to_string(),
    ];
    let age = |name: &str, days: u64| {
        let file = File::create(store.dir.join(name)).unwrap();
        let then = SystemTime::now() - Duration::from_secs(days * 24 * 3600 + 60);
        file.set_modified(then).unwrap();
    };
    age(&old, 1);
    age(&fresh, 0);
    for other in &others {
        age(other, 3);
    }

    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();

    let mut kept = others.to_vec();
    kept.extend([fresh, name]);
    kept.sort();
    assert_eq!(files_in(&store.dir), kept);
}

#[test]
fn a_save_waits_for_a_file_that_is_held_for_a_moment() {
    let (_folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(saved_file(&store))
        .unwrap();

    thread::scope(|scope| {
        scope.spawn(move || {
            thread::sleep(Duration::from_millis(600));
            drop(held);
        });
        store.save(&small_tree("U:\\"), &meta(VOLUME_ID)).unwrap();
    });

    let (tree, _) = store.load(VOLUME_ID).map_err(|r| format!("{r:?}")).unwrap();
    assert_eq!(tree.name(tree.root()), b"U:\\");
}

/// The access list of a file or folder, as text.
fn access_list(path: &Path) -> String {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = ptr::null_mut();
    // SAFETY: `path` is null-terminated, `descriptor` is writable and the rest is not wanted.
    let error = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(error, 0);
    let mut text = ptr::null_mut();
    let mut len = 0;
    // SAFETY: `descriptor` was just returned and the outputs are writable.
    let converted = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            &mut len,
        )
    };
    assert_ne!(converted, 0);
    // SAFETY: the call above returned `len` units at `text`.
    let units = unsafe { std::slice::from_raw_parts(text, len as usize) };
    let result = String::from_utf16_lossy(units)
        .trim_end_matches('\0')
        .to_string();
    // SAFETY: both were allocated by the calls above.
    unsafe {
        LocalFree(text.cast());
        LocalFree(descriptor);
    }
    result
}

fn assert_private(path: &Path) {
    let list = access_list(path);
    let (flags, entries) = list.split_once('(').unwrap();
    // Protected: nothing is inherited from above.
    assert!(flags.starts_with("D:P"), "{list}");
    let trustees: Vec<&str> = entries
        .trim_end_matches(')')
        .split(")(")
        .map(|entry| {
            assert!(entry.starts_with("A;"), "{list}");
            assert!(!entry.contains(";ID;"), "{list}");
            assert!(entry.contains(";FA;"), "{list}");
            entry.rsplit(';').next().unwrap()
        })
        .collect();
    assert!(trustees.contains(&"SY"), "{list}");
    assert!(trustees.contains(&"BA"), "{list}");
    // The user, by id or, for the built-in accounts, by abbreviation; none if it is the
    // system that runs this.
    let users: Vec<_> = trustees
        .iter()
        .filter(|&&t| t != "SY" && t != "BA")
        .collect();
    assert!(users.len() <= 1, "{list}");
    for user in users {
        assert!(user.starts_with("S-1-") || *user == "LA", "{list}");
    }
}

#[test]
fn file_is_private_to_the_user() {
    let (_folder, store) = temporary();
    // A folder that was already there, open to whoever its parent lets in.
    fs::create_dir_all(&store.dir).unwrap();

    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();

    assert_private(&store.dir);
    assert_private(&saved_file(&store));
}

fn junction(at: &Path, to: &Path) {
    let mut command = Command::new("cmd");
    command.args([OsString::from("/c"), "mklink".into(), "/J".into()]);
    let status = command.arg(at).arg(to).output().unwrap().status;
    assert!(status.success());
}

/// Whether a symbolic link could be made: that takes a right that not every account has.
fn symlink(made: io::Result<()>) -> bool {
    // ERROR_PRIVILEGE_NOT_HELD
    if let Err(error) = &made {
        assert_eq!(error.raw_os_error(), Some(1314), "{error}");
        eprintln!("no right to make symbolic links: not tested");
    }
    made.is_ok()
}

fn assert_refused(store: &Store, why: &str) {
    let error = store
        .save(&small_tree("T:\\"), &meta(VOLUME_ID))
        .unwrap_err();
    assert!(error.to_string().contains(why), "{error}");
    assert_eq!(
        store.load(VOLUME_ID).map(|_| ()),
        Err(FullScanReason::SnapshotUnusable),
        "{why}"
    );
}

#[test]
fn a_junction_above_the_folder_is_followed() {
    let folder = tempfile::TempDir::new().unwrap();
    let elsewhere = folder.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    // As when a profile has been moved to another disk, twice.
    junction(&folder.path().join("first"), &elsewhere);
    junction(&folder.path().join("moved"), &folder.path().join("first"));
    let store = Store {
        dir: folder.path().join("moved").join("Unhoard").join("scans"),
    };

    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();

    let real = elsewhere.join("Unhoard").join("scans");
    assert_eq!(files_in(&real), [format!("{VOLUME_ID:016x}.unhd")]);
    assert_private(&real);
    assert!(store.load(VOLUME_ID).is_ok());
    fs::remove_dir(folder.path().join("moved")).unwrap();
    fs::remove_dir(folder.path().join("first")).unwrap();
}

#[test]
fn a_folder_that_is_a_link_is_refused() {
    let folder = tempfile::TempDir::new().unwrap();
    let elsewhere = folder.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join("scans")).unwrap();
    // A saved scan is waiting there: it must not be read either.
    let mut bytes = Vec::new();
    snapshot::save(&small_tree("T:\\"), &meta(VOLUME_ID), &mut bytes).unwrap();
    let planted = elsewhere
        .join("scans")
        .join(format!("{VOLUME_ID:016x}.unhd"));
    fs::write(&planted, &bytes).unwrap();
    // The folder itself, and the one above it.
    fs::create_dir(folder.path().join("Unhoard")).unwrap();
    let linked = folder.path().join("Unhoard").join("scans");
    junction(&linked, &elsewhere.join("scans"));
    fs::create_dir(folder.path().join("base")).unwrap();
    let above = folder.path().join("base").join("Unhoard");
    junction(&above, &elsewhere);

    for dir in [linked.clone(), above.join("scans")] {
        assert_refused(&Store { dir }, "is a link");
    }
    assert_eq!(fs::read(&planted).unwrap(), bytes);
    assert_eq!(files_in(&elsewhere.join("scans")).len(), 1);
    fs::remove_dir(linked).unwrap();
    fs::remove_dir(above).unwrap();
}

#[test]
fn a_saved_file_that_is_a_link_is_refused() {
    let (folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    let real = folder.path().join("real");
    fs::rename(saved_file(&store), &real).unwrap();
    let bytes = fs::read(&real).unwrap();

    junction(&saved_file(&store), folder.path());
    assert_refused(&store, "is not a file of this user");
    fs::remove_dir(saved_file(&store)).unwrap();

    if symlink(std::os::windows::fs::symlink_file(
        &real,
        saved_file(&store),
    )) {
        assert_refused(&store, "is not a file of this user");
    }
    assert_eq!(fs::read(&real).unwrap(), bytes);
}

#[test]
fn a_folder_at_the_name_of_the_saved_file_is_not_replaced() {
    let (_folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    fs::remove_file(saved_file(&store)).unwrap();
    fs::create_dir(saved_file(&store)).unwrap();

    assert_refused(&store, "is not a file of this user");

    assert!(saved_file(&store).is_dir());
    assert_eq!(files_in(&store.dir).len(), 1);
}

#[test]
fn a_file_made_just_now_is_kept_whatever_its_name_says() {
    let (_folder, store) = temporary();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    // The time in the name is long past.
    let name = format!("{VOLUME_ID:016x}.unhd.1-0-0.tmp");
    fs::write(store.dir.join(&name), "new").unwrap();

    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();

    assert_eq!(fs::read(store.dir.join(name)).unwrap(), b"new");
}

#[test]
fn a_name_that_is_not_a_plain_entry_is_refused() {
    let folder = tempfile::TempDir::new().unwrap();
    // Only this spelling keeps `..` and `/` as the name of an entry.
    let verbatim = fs::canonicalize(folder.path()).unwrap();
    let verbatim = verbatim.to_str().unwrap();

    for dir in [
        folder
            .path()
            .join("Unhoard")
            .join("scans::$INDEX_ALLOCATION"),
        folder.path().join("Unhoard").join(":stream"),
        PathBuf::from(format!(r"{verbatim}\Unhoard\..")),
        PathBuf::from(format!(r"{verbatim}\Unhoard\a/b")),
        PathBuf::from(format!(r"{verbatim}\..\scans")),
    ] {
        let store = Store { dir: dir.clone() };
        let error = store
            .save(&small_tree("T:\\"), &meta(VOLUME_ID))
            .unwrap_err();
        assert_eq!(
            error.kind(),
            io::ErrorKind::InvalidInput,
            "{dir:?}: {error}"
        );
        assert_eq!(files_in(folder.path()), [""; 0], "{dir:?}");
    }
}

#[test]
fn nothing_is_made_above_the_folder_of_the_program() {
    let folder = tempfile::TempDir::new().unwrap();
    let missing = folder.path().join("missing");
    let store = Store {
        dir: missing.join("Unhoard").join("scans"),
    };

    assert!(store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).is_err());

    assert!(!missing.exists());
    assert_eq!(
        store.load(VOLUME_ID).map(|_| ()),
        Err(FullScanReason::NoSnapshot)
    );
}

#[test]
fn a_network_path_is_refused() {
    // The name cannot exist, should anything try to reach it all the same.
    let share = r"\\server.invalid\share";
    assert_refused(
        &Store {
            dir: PathBuf::from(share).join("Unhoard").join("scans"),
        },
        "network",
    );

    let folder = tempfile::TempDir::new().unwrap();
    let link = folder.path().join("link");
    if !symlink(std::os::windows::fs::symlink_dir(share, &link)) {
        return;
    }
    assert_refused(
        &Store {
            dir: link.join("Unhoard").join("scans"),
        },
        "network",
    );
    fs::remove_dir(link).unwrap();
}

#[test]
fn paths_over_260_characters_work() {
    let folder = tempfile::TempDir::new().unwrap();
    let mut base = folder.path().to_path_buf();
    for _ in 0..5 {
        base.push("n".repeat(60));
    }
    fs::create_dir_all(&base).unwrap();
    let dir = base.join("Unhoard").join("scans");
    assert!(base.as_os_str().len() > 260);
    let store = Store { dir };

    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();
    store.save(&small_tree("T:\\"), &meta(VOLUME_ID)).unwrap();

    let (tree, saved) = store.load(VOLUME_ID).map_err(|r| format!("{r:?}")).unwrap();
    assert_eq!((tree.len(), saved.volume_id), (2, VOLUME_ID));
}

/// A tree as a scan of NTFS may give it, with one more file of this name.
fn tree_naming(root_file_id: u64, name: &str) -> Tree {
    let mut builder = TreeBuilder::new(root_file_id, b"T:\\");
    builder.add(&Record {
        file_id: reference(24, 1),
        links: &[Link {
            parent_id: root_file_id,
            name: name.as_bytes(),
        }],
        logical: 10,
        allocated: 4096,
        modified: 0,
        flags: Flags::default(),
    });
    builder.finish()
}

fn reloaded(tree: &Tree) -> Result<usize, FullScanReason> {
    let (_folder, store) = temporary();
    store.save(tree, &meta(VOLUME_ID)).unwrap();
    store.load(VOLUME_ID).map(|(tree, _)| tree.len())
}

#[test]
fn a_name_ntfs_does_not_allow_makes_a_saved_scan_unusable() {
    // The limit is in UTF-16 units, whatever their length in the file.
    let longest = [
        "a".repeat(255),
        "\u{e9}".repeat(255),
        "\u{4e00}".repeat(255),
        format!("{}a", "\u{1f600}".repeat(127)),
    ];
    for name in &longest {
        assert_eq!(reloaded(&tree_naming(root(), name)), Ok(2), "{name}");
    }
    let too_long = longest.map(|name| name + "a");
    for name in too_long.iter().map(String::as_str).chain([r"a\b"]) {
        assert_eq!(
            reloaded(&tree_naming(root(), name)),
            Err(FullScanReason::SnapshotUnusable),
            "{name}"
        );
    }
}

#[test]
fn a_saved_scan_starts_at_the_root_folder_of_ntfs() {
    assert_eq!(reloaded(&tree_naming(root(), "a")), Ok(2));
    for record in [0, 6, 1 << 32] {
        assert_eq!(
            reloaded(&tree_naming(reference(record, 5), "a")),
            Err(FullScanReason::SnapshotUnusable),
            "record {record}"
        );
    }
}

/// The folder a volume is mounted on, of exactly `units` UTF-16 units.
fn mounted_at(units: usize) -> String {
    let path = r"C:\mounts\".to_string() + &"folder\\".repeat(units / 7);
    path[..units].to_string()
}

fn reloaded_bytes(root_name: &[u8], name: &[u8]) -> Result<usize, FullScanReason> {
    let mut builder = TreeBuilder::new(root(), root_name);
    builder.add(&Record {
        file_id: reference(24, 1),
        links: &[Link {
            parent_id: root(),
            name,
        }],
        logical: 10,
        allocated: 4096,
        modified: 0,
        flags: Flags::default(),
    });
    reloaded(&builder.finish())
}

/// Surrogates as WTF-8 has them when they stand alone.
const HIGH: &[u8] = b"\xed\xa0\x80";
const LOW: &[u8] = b"\xed\xb0\x80";

#[test]
fn a_lone_surrogate_is_one_unit_of_a_name() {
    for name in [
        HIGH.repeat(255),
        LOW.repeat(255),
        [LOW, HIGH].concat(),
        [HIGH, b"a", LOW].concat(),
        [&[b'a'; 254][..], HIGH].concat(),
    ] {
        assert_eq!(reloaded_bytes(b"T:\\", &name), Ok(2), "{name:x?}");
    }
    for name in [HIGH.repeat(256), [&[b'a'; 255][..], LOW].concat()] {
        assert_eq!(
            reloaded_bytes(b"T:\\", &name),
            Err(FullScanReason::SnapshotUnusable),
            "{name:x?}"
        );
    }
}

/// Bytes no name of NTFS turns into.
fn not_wtf8() -> [Vec<u8>; 7] {
    [
        // Continuation bytes alone would count as no units at all.
        vec![0x80],
        vec![0x80; 100_000],
        vec![0xff],
        vec![b'a', 0xc3],
        vec![0xc0, 0xaf],
        vec![0xf4, 0x90, 0x80, 0x80],
        // A pair is one character of four bytes.
        [HIGH, LOW].concat(),
    ]
}

#[test]
fn a_name_that_is_not_wtf8_makes_a_saved_scan_unusable() {
    for bytes in not_wtf8() {
        let start = &bytes[..bytes.len().min(8)];
        assert_eq!(
            reloaded_bytes(b"T:\\", &bytes),
            Err(FullScanReason::SnapshotUnusable),
            "name {start:x?}"
        );
        assert_eq!(
            reloaded_bytes(&bytes, b"a"),
            Err(FullScanReason::SnapshotUnusable),
            "root {start:x?}"
        );
    }
}

#[test]
fn the_root_of_a_saved_scan_may_be_as_long_as_a_path() {
    for root_name in [mounted_at(300), mounted_at(32_767)] {
        assert_eq!(reloaded_bytes(root_name.as_bytes(), b"a"), Ok(2));
    }
    for root_name in [mounted_at(32_768), mounted_at(200_000)] {
        assert_eq!(
            reloaded_bytes(root_name.as_bytes(), b"a"),
            Err(FullScanReason::SnapshotUnusable),
            "{}",
            root_name.len()
        );
    }
}
