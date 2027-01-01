#![cfg(windows)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use gigasift_app::host::{Host, HostError, OpenedScan, ScanSignals, ScanTarget, VolumeSkipReason};
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::{Tree, TreeBuilder};
use gigasift_win::app_host::WinHost;
use gigasift_win::scanner::Target;
use gigasift_win::store::{Opened, Stages, Store};
use gigasift_win::volume::{DriveKind, SkipReason, SkippedVolume, Volume, VolumeSurvey};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_BAD_UNIT, ERROR_CRC, ERROR_DEV_NOT_EXIST,
    ERROR_DEVICE_NOT_CONNECTED, ERROR_DEVICE_REMOVED, ERROR_DEVICE_UNREACHABLE, ERROR_FILE_INVALID,
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE, ERROR_INVALID_HANDLE, ERROR_INVALID_NAME,
    ERROR_MEDIA_CHANGED, ERROR_NETNAME_DELETED, ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_SUCH_DEVICE,
    ERROR_NOT_CONNECTED, ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, ERROR_UNRECOGNIZED_VOLUME,
    ERROR_WRONG_DISK,
};

fn volume(id: u64, kind: DriveKind) -> Volume {
    Volume {
        root: r"T:\".into(),
        label: "Disk".into(),
        file_system: "NTFS".into(),
        volume_id: id,
        total: 10_000,
        free: 2_000,
        kind,
        rotational: None,
    }
}

fn survey(volume: Volume) -> VolumeSurvey {
    VolumeSurvey {
        volumes: vec![volume],
        skipped: Vec::new(),
    }
}

fn store_at(dir: &Path) -> Store {
    Store {
        dir: dir.join("Gigasift").join("scans"),
    }
}

fn signals() -> (ScanSignals, Receiver<HostError>) {
    let (fallback, notices) = mpsc::channel();
    (
        ScanSignals {
            progress: Arc::new(Progress::default()),
            fallback,
        },
        notices,
    )
}

fn folder(path: &Path) -> ScanTarget {
    ScanTarget::Folder {
        path: path.as_os_str().as_encoded_bytes().to_vec(),
    }
}

fn chosen(host: &mut WinHost) -> ScanTarget {
    ScanTarget::Volume {
        key: host.volumes().volumes[0].key,
    }
}

#[test]
fn removal_refuses_a_replaced_folder_on_the_same_volume_before_review() {
    use gigasift_app::removal::{RemovalError, RemovalMode};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), b"original").unwrap();
    let mut host = WinHost::with_store(None);
    let mut opened = host.open_scan(&folder(&root), signals().0).unwrap();
    fs::rename(&root, temp.path().join("original")).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), b"replacement").unwrap();
    let result = host.remove(
        &mut opened,
        &[],
        &[],
        RemovalMode::Recycle,
        Arc::new(Progress::default()),
        &mut |_| panic!("a replaced source must not open a review"),
    );
    assert_eq!(result, Err(RemovalError::SourceChanged));
    assert_eq!(fs::read(root.join("file")).unwrap(), b"replacement");
}

#[test]
fn removal_refuses_a_replaced_volume_before_review() {
    use gigasift_app::removal::{RemovalError, RemovalMode};

    let replaced = Arc::new(AtomicBool::new(false));
    let read = Arc::clone(&replaced);
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        move |_| {
            Ok(volume(
                if read.load(Ordering::Relaxed) { 18 } else { 17 },
                DriveKind::Fixed,
            ))
        },
        |_| 8192,
        |_, _, _, _| Ok(opened(Method::FileIndex, false)),
    );
    let target = chosen(&mut host);
    let mut scan = host.open_scan(&target, signals().0).unwrap();
    replaced.store(true, Ordering::Relaxed);
    assert_eq!(
        host.remove(
            &mut scan,
            &[],
            &[],
            RemovalMode::Recycle,
            Arc::new(Progress::default()),
            &mut |_| panic!("a replaced volume must not open a review"),
        ),
        Err(RemovalError::SourceChanged)
    );
}

fn opened(method: Method, save_due: bool) -> Opened {
    Opened {
        outcome: ScanOutcome {
            tree: TreeBuilder::new(5, br"T:\").finish(),
            meta: SnapshotMeta {
                volume_id: 17,
                taken_at: 1,
                cursor: vec![1],
            },
            method,
            unreadable: 0,
            unreadable_folders: Vec::new(),
        },
        full_scan_reason: Some(FullScanReason::NoSnapshot),
        seconds: Stages::default(),
        save_due,
        save_error: None,
    }
}

#[test]
fn a_replaced_drive_is_not_the_chosen_volume() {
    let temp = tempfile::tempdir().unwrap();
    let dir = store_at(temp.path()).dir;
    for kind in [DriveKind::Fixed, DriveKind::Network, DriveKind::Removable] {
        for (replacement, expected) in [
            (Some(18), HostError::VolumeChanged),
            (None, HostError::NotFound),
        ] {
            let opens = Arc::new(AtomicUsize::new(0));
            let count = opens.clone();
            let mut host = WinHost::with_test_io(
                Some(Store { dir: dir.clone() }),
                move || survey(volume(17, kind)),
                |_| None,
                move |root| {
                    assert_eq!(root, Path::new(r"T:\"));
                    replacement
                        .map(|id| volume(id, kind))
                        .ok_or(ScanError::NotFound)
                },
                |_| 8192,
                move |_, _, _, _| {
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(opened(Method::FileIndex, true))
                },
            );
            let target = chosen(&mut host);

            assert_eq!(host.open_scan(&target, signals().0).unwrap_err(), expected);
            assert_eq!(opens.load(Ordering::Relaxed), 0);
            assert!(!dir.exists());
        }
    }
}

#[test]
fn a_drive_replaced_during_open_returns_no_scan() {
    let temp = tempfile::tempdir().unwrap();
    let store = store_at(temp.path());
    let dir = store.dir.clone();
    let swapped = Arc::new(AtomicBool::new(false));
    let during_open = swapped.clone();
    let mut host = WinHost::with_test_io(
        Some(store),
        || survey(volume(17, DriveKind::Removable)),
        |_| None,
        move |_| {
            let id = if swapped.load(Ordering::Relaxed) {
                18
            } else {
                17
            };
            Ok(volume(id, DriveKind::Removable))
        },
        |_| 8192,
        move |target, _, _, _| {
            assert!(matches!(target, Target::Volume(volume) if volume.volume_id == 17));
            during_open.store(true, Ordering::Relaxed);
            let mut result = opened(Method::Walk, false);
            result.outcome.meta.volume_id = 0;
            Ok(result)
        },
    );
    let target = chosen(&mut host);
    assert_eq!(
        host.open_scan(&target, signals().0).unwrap_err(),
        HostError::VolumeChanged
    );
    assert!(!dir.exists());
}

#[test]
fn used_space_is_read_once_after_the_second_check() {
    let reads = Arc::new(AtomicUsize::new(0));
    let volume_reads = reads.clone();
    let reads_at_open = reads.clone();
    let queries = AtomicUsize::new(0);
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        move |_| {
            let mut disk = volume(17, DriveKind::Fixed);
            disk.free += volume_reads.fetch_add(1, Ordering::Relaxed) as u64;
            Ok(disk)
        },
        move |disk| {
            assert_eq!(reads.load(Ordering::Relaxed), 2);
            assert_eq!(queries.fetch_add(1, Ordering::Relaxed), 0);
            disk.free
        },
        move |_, _, _, _| {
            assert_eq!(reads_at_open.load(Ordering::Relaxed), 1);
            Ok(opened(Method::FileIndex, true))
        },
    );
    let target = chosen(&mut host);
    let scan = host.open_scan(&target, signals().0).unwrap();
    assert_eq!(scan.used_bytes, Some(2001));
}

#[test]
fn a_changed_saved_volume_reason_keeps_the_new_scan() {
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        |_| Ok(volume(17, DriveKind::Fixed)),
        |_| 8192,
        |_, _, _, _| {
            let mut result = opened(Method::FileIndex, true);
            result.full_scan_reason = Some(FullScanReason::VolumeChanged);
            Ok(result)
        },
    );
    let target = chosen(&mut host);
    let scan = host.open_scan(&target, signals().0).unwrap();
    assert_eq!(scan.outcome.unwrap().meta.volume_id, 17);
    assert_eq!(scan.full_scan_reason, Some(FullScanReason::VolumeChanged));
}

#[test]
fn scan_serials_can_match_in_full_or_in_the_low_32_bits() {
    const LONG: u64 = 0x1234_5678_9abc_def0;
    const SHORT: u64 = 0x9abc_def0;
    for (chosen_id, scanned_id, matches) in [
        (LONG, LONG, true),
        (LONG, SHORT, true),
        (SHORT, LONG, true),
        (LONG, 0, true),
        (0, LONG, true),
        (SHORT, SHORT + 1, false),
        (SHORT + 1, LONG, false),
        (LONG, SHORT + 1, false),
        (LONG, LONG ^ (1 << 32), false),
    ] {
        let mut host = WinHost::with_test_io(
            None,
            move || survey(volume(chosen_id, DriveKind::Fixed)),
            |_| Some(r"\\?\Volume{test}\".into()),
            move |_| Ok(volume(chosen_id, DriveKind::Fixed)),
            |_| 8192,
            move |_, _, _, _| {
                let mut result = opened(Method::FileIndex, true);
                result.outcome.meta.volume_id = scanned_id;
                Ok(result)
            },
        );
        let target = chosen(&mut host);
        assert_eq!(
            host.open_scan(&target, signals().0)
                .map(|scan| scan.outcome.unwrap().meta.volume_id),
            if matches {
                Ok(scanned_id)
            } else {
                Err(HostError::VolumeChanged)
            },
            "chosen {chosen_id:#x}, scanned {scanned_id:#x}",
        );
    }
}

#[test]
fn a_walk_from_another_volume_returns_no_scan() {
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Removable)),
        |_| None,
        |_| Ok(volume(17, DriveKind::Removable)),
        |_| 8192,
        |_, _, _, _| {
            let mut result = opened(Method::Walk, false);
            result.outcome.meta.volume_id = 18;
            Ok(result)
        },
    );
    let target = chosen(&mut host);
    assert_eq!(
        host.open_scan(&target, signals().0).unwrap_err(),
        HostError::VolumeChanged
    );
}

#[test]
fn a_share_can_be_chosen_without_a_serial() {
    let share = || {
        let mut disk = volume(0, DriveKind::Network);
        disk.root = r"\\server\share\".into();
        disk
    };
    let mut host = WinHost::with_test_io(
        None,
        move || survey(share()),
        |_| None,
        move |root| {
            assert_eq!(root, Path::new(r"\\server\share\"));
            Ok(share())
        },
        |_| 8192,
        |target, _, _, _| {
            assert!(matches!(target, Target::Volume(disk) if disk.root == r"\\server\share\"));
            Ok(opened(Method::Walk, false))
        },
    );
    let target = chosen(&mut host);
    let scan = host.open_scan(&target, signals().0).unwrap();
    assert_eq!(scan.outcome.unwrap().method, Method::Walk);
}

#[test]
fn a_substituted_drive_has_no_used_space() {
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| Some(r"\??\C:\work".into()),
        |_| Ok(volume(17, DriveKind::Fixed)),
        |_| panic!("used space should not be read for a substituted drive"),
        |_, _, _, _| Ok(opened(Method::Walk, false)),
    );
    let target = chosen(&mut host);
    let scan = host.open_scan(&target, signals().0).unwrap();
    assert_eq!(scan.used_bytes, None);
}

#[test]
fn an_unmounted_folder_is_not_the_chosen_volume() {
    for unmount_after_open in [false, true] {
        let reads = AtomicUsize::new(0);
        let mut host = WinHost::with_test_io(
            None,
            || {
                let mut disk = volume(17, DriveKind::Fixed);
                disk.root = r"C:\mnt\data\".into();
                survey(disk)
            },
            |_| None,
            move |root| {
                assert_eq!(root, Path::new(r"C:\mnt\data\"));
                let mut disk = volume(17, DriveKind::Fixed);
                disk.root = if unmount_after_open && reads.fetch_add(1, Ordering::Relaxed) == 0 {
                    r"C:\mnt\data\"
                } else {
                    r"C:\"
                }
                .into();
                Ok(disk)
            },
            |_| 8192,
            move |_, _, _, _| {
                assert!(unmount_after_open, "the engine should stay closed");
                Ok(opened(Method::FileIndex, true))
            },
        );
        let target = chosen(&mut host);
        assert_eq!(
            host.open_scan(&target, signals().0).unwrap_err(),
            HostError::NotFound
        );
    }
}

#[test]
fn another_mount_with_the_same_serial_is_refused() {
    let reads = AtomicUsize::new(0);
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Removable)),
        move |_| {
            Some(OsString::from(
                reads.fetch_add(1, Ordering::Relaxed).to_string(),
            ))
        },
        |_| Ok(volume(17, DriveKind::Removable)),
        |_| 8192,
        |_, _, _, _| panic!("the engine should stay closed"),
    );
    let target = chosen(&mut host);
    assert_eq!(
        host.open_scan(&target, signals().0).unwrap_err(),
        HostError::VolumeChanged
    );
}

#[test]
fn a_folder_walk_is_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let files = temp.path().join(OsString::from_wide(&[0xD800]));
    let store = store_at(temp.path());
    let dir = store.dir.clone();
    fs::create_dir(&files).unwrap();
    fs::write(files.join("one"), b"a").unwrap();
    fs::write(files.join("two"), b"bc").unwrap();
    let mut host = WinHost::with_store(Some(store));
    let mut scan = host.open_scan(&folder(&files), signals().0).unwrap();
    let outcome = scan.outcome.as_ref().unwrap();
    let tree = &outcome.tree;
    assert_eq!(outcome.method, Method::Walk);
    assert_eq!(tree.totals(tree.root()).files, 2);
    assert!(!scan.save_due);
    assert!(!dir.exists());
    host.save_scan(&mut scan).unwrap();
    assert!(!dir.exists());
    assert_eq!(fs::read(files.join("one")).unwrap(), b"a");
    assert_eq!(fs::read(files.join("two")).unwrap(), b"bc");
}

#[test]
fn what_compressing_a_folder_would_save_is_only_read() {
    use gigasift_actions::{InPlacePlan, Way};
    use gigasift_app::shrink::ShrinkError;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("words");
    fs::write(&path, b"the same again. ".repeat(1 << 16)).unwrap();
    let mut host = WinHost::with_store(None);
    let scan = host.open_scan(&folder(temp.path()), signals().0).unwrap();
    let shrinker = host.shrinker(&scan).expect("a folder on NTFS");
    let tree = &scan.outcome.as_ref().unwrap().tree;
    let node = tree.children(tree.root()).next().unwrap();
    let places = shrinker.places(&scan).unwrap();
    let plan = InPlacePlan::new(tree, &places, Way::Compress, &[node]).unwrap();
    let item = &plan.items()[0];
    let stop = Progress::default();
    assert!(shrinker.expected(&plan, item, &stop).unwrap() < item.allocated / 2);
    assert!(shrinker.free_space().is_some());
    stop.cancel();
    assert_eq!(shrinker.expected(&plan, item, &stop), None);

    let other = host.open_scan(&folder(temp.path()), signals().0).unwrap();
    assert_eq!(shrinker.places(&other), Err(ShrinkError::Changed));
}

#[test]
fn a_folder_refresh_walks_the_same_folder_again() {
    let temp = tempfile::tempdir().unwrap();
    let files = temp.path().join("files");
    fs::create_dir(&files).unwrap();
    let store = store_at(temp.path());
    let dir = store.dir.clone();
    let mut host = WinHost::with_store(Some(store));
    let target = folder(&files);
    let mut scan = host.open_scan(&target, signals().0).unwrap();
    fs::write(files.join("new"), b"new file").unwrap();

    host.refresh_scan(&target, &mut scan, signals().0).unwrap();
    let outcome = scan.outcome.as_ref().unwrap();
    assert_eq!(outcome.method, Method::Walk);
    assert_eq!(outcome.tree.totals(outcome.tree.root()).files, 1);
    assert_eq!(scan.used_bytes, None);
    assert!(!scan.save_due);
    host.save_scan(&mut scan).unwrap();
    assert!(!dir.exists());
}

#[test]
fn a_walk_cannot_be_refreshed_as_another_target() {
    let temp = tempfile::tempdir().unwrap();
    let reads = AtomicUsize::new(0);
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        |_| panic!("a volume should not be read"),
        |_| panic!("a volume should not be measured"),
        move |target, _, _, _| {
            assert!(matches!(target, Target::Folder(_)));
            assert_eq!(reads.fetch_add(1, Ordering::Relaxed), 0);
            Ok(opened(Method::Walk, false))
        },
    )
    .with_test_index(refresh_only(|_, _, _| {
        panic!("the index should stay closed")
    }));
    let mut scan = host.open_scan(&folder(temp.path()), signals().0).unwrap();
    let target = chosen(&mut host);

    assert_eq!(
        host.refresh_scan(&target, &mut scan, signals().0),
        Err(HostError::VolumeChanged)
    );
    assert_eq!(scan.outcome.as_ref().unwrap().method, Method::Walk);
}

struct Index<R, S> {
    refresh: R,
    scan: S,
}

impl<R, S> Scanner for Index<R, S>
where
    R: Fn(&mut Tree, &mut SnapshotMeta, &Progress) -> Result<Refresh, ScanError>,
    S: Fn(&Progress) -> Result<ScanOutcome, ScanError>,
{
    fn scan(&self, progress: &Progress) -> Result<ScanOutcome, ScanError> {
        (self.scan)(progress)
    }

    fn refresh(
        &self,
        tree: &mut Tree,
        meta: &mut SnapshotMeta,
        progress: &Progress,
    ) -> Result<Refresh, ScanError> {
        (self.refresh)(tree, meta, progress)
    }
}

fn refresh_only(
    refresh: impl Fn(&mut Tree, &mut SnapshotMeta, &Progress) -> Result<Refresh, ScanError> + Send,
) -> impl Scanner + Send {
    Index {
        refresh,
        scan: |_: &Progress| panic!("a full scan should not run"),
    }
}

fn tree_with_files(files: u64, allocated: u64) -> Tree {
    let mut builder = TreeBuilder::new(5, br"T:\");
    for file in 0..files {
        builder.add(&Record {
            file_id: 24 + file,
            links: &[Link {
                parent_id: 5,
                name: file.to_string().as_bytes(),
            }],
            logical: allocated,
            allocated,
            modified: 0,
            flags: Flags::default(),
        });
    }
    builder.finish()
}

thread_local! {
    static WATCHED_NAME: Cell<*const u8> = const { Cell::new(std::ptr::null()) };
}

struct TreeDropWatch;

#[global_allocator]
static ALLOCATOR: TreeDropWatch = TreeDropWatch;

// SAFETY: Allocation and deallocation use System with the original arguments.
unsafe impl GlobalAlloc for TreeDropWatch {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        let _ = WATCHED_NAME.try_with(|name| {
            if name.get() == ptr.cast_const() {
                name.set(std::ptr::null());
            }
        });
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn live_host(
    volume_at: impl Fn(&Path) -> Result<Volume, ScanError> + Send + 'static,
    index: impl Scanner + Send + 'static,
) -> (WinHost, ScanTarget, OpenedScan) {
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        volume_at,
        |volume| volume.total - volume.free,
        |_, _, _, _| {
            let mut first = opened(Method::FileIndex, false);
            first.full_scan_reason = None;
            first.outcome.tree = tree_with_files(999, 1);
            first.outcome.meta.taken_at = now();
            Ok(first)
        },
    )
    .with_test_index(index);
    let target = chosen(&mut host);
    let scan = host.open_scan(&target, signals().0).unwrap();
    (host, target, scan)
}

#[test]
fn small_live_refreshes_add_up_and_keep_the_scan_due() {
    for changes in [[11, 0, 0], [5, 6, 0]] {
        let index = refresh_only(move |tree, meta, _| {
            assert_eq!(tree.len(), 1000);
            let cursor = meta.cursor[0];
            meta.cursor[0] += 1;
            meta.taken_at = now();
            tree.add_skipped(1);
            Ok(Refresh::Updated {
                changed: changes[usize::from(cursor - 1)],
            })
        });
        let (mut host, target, mut scan) = live_host(|_| Ok(volume(17, DriveKind::Fixed)), index);
        for (i, due) in [changes[0] > 10, true, true].into_iter().enumerate() {
            host.refresh_scan(&target, &mut scan, signals().0).unwrap();
            let outcome = scan.outcome.as_ref().unwrap();
            assert_eq!(outcome.meta.cursor, [i as u8 + 2]);
            assert_eq!(outcome.unreadable, i as u64 + 1);
            assert_eq!(scan.save_due, due);
        }
    }
}

#[test]
fn a_live_refresh_checks_the_age_of_the_saved_scan() {
    let index = refresh_only(|_, meta, _| {
        meta.taken_at = now();
        Ok(Refresh::Updated { changed: 0 })
    });
    let (mut host, target, mut scan) = live_host(|_| Ok(volume(17, DriveKind::Fixed)), index);
    let saved_at = now() - 6 * 60 * 60 - 1;
    scan.save_history.saved_at = Some(saved_at);

    host.refresh_scan(&target, &mut scan, signals().0).unwrap();

    assert!(scan.save_due);
    assert_eq!(scan.save_history.saved_at, Some(saved_at));
}

#[test]
fn lost_history_is_shown_after_a_full_scan() {
    let scans = Arc::new(AtomicUsize::new(0));
    let started = Arc::clone(&scans);
    let index = Index {
        refresh: |tree: &mut Tree, _: &mut SnapshotMeta, _: &Progress| {
            // The root name starts the tree's name allocation.
            WATCHED_NAME.set(tree.name(tree.root()).as_ptr());
            Ok(Refresh::FullScanNeeded(FullScanReason::HistoryLost))
        },
        scan: move |_: &Progress| {
            assert!(WATCHED_NAME.take().is_null(), "the old tree is still held");
            started.fetch_add(1, Ordering::Relaxed);
            let mut outcome = opened(Method::FileIndex, true).outcome;
            outcome.tree = tree_with_files(2, 4096);
            Ok(outcome)
        },
    };
    let reads = AtomicUsize::new(0);
    let (mut host, target, mut scan) = live_host(
        move |_| {
            let mut found = volume(17, DriveKind::Fixed);
            if reads.fetch_add(1, Ordering::Relaxed) == 3 {
                found.free = found.total - 8192;
            }
            Ok(found)
        },
        index,
    );
    scan.save_history.changed = 11;

    host.refresh_scan(&target, &mut scan, signals().0).unwrap();

    let tree = &scan.outcome.as_ref().unwrap().tree;
    assert_eq!(tree.totals(tree.root()).allocated, 8192);
    assert_eq!(scan.full_scan_reason, Some(FullScanReason::HistoryLost));
    assert_eq!(scan.used_bytes, Some(8192));
    assert_eq!(scans.load(Ordering::Relaxed), 1);
    assert!(scan.save_due);
    assert_eq!(scan.save_history.saved_at, None);
    assert_eq!(scan.save_history.changed, 0);
}

#[test]
fn an_index_volume_change_keeps_the_scan_without_scanning_again() {
    let reads = AtomicUsize::new(0);
    let (mut host, target, mut scan) = live_host(
        move |_| {
            assert!(reads.fetch_add(1, Ordering::Relaxed) < 3);
            Ok(volume(17, DriveKind::Fixed))
        },
        refresh_only(|_, _, _| Ok(Refresh::FullScanNeeded(FullScanReason::VolumeChanged))),
    );
    scan.save_due = true;
    scan.save_history.changed = 11;
    let old = scan.outcome.as_ref().unwrap();
    let number = old.tree.number();
    let meta = old.meta.clone();

    assert_eq!(
        host.refresh_scan(&target, &mut scan, signals().0),
        Err(HostError::VolumeChanged)
    );
    let outcome = scan.outcome.as_ref().unwrap();
    assert_eq!(outcome.tree.number(), number);
    assert_eq!(outcome.meta, meta);
    assert_eq!(scan.full_scan_reason, None);
    assert_eq!(scan.used_bytes, Some(8000));
    assert!(scan.save_due);
    assert_eq!(scan.save_history.saved_at, Some(meta.taken_at));
    assert_eq!(scan.save_history.changed, 11);
}

#[test]
fn cancelling_a_walk_or_cursorless_refresh_keeps_the_scan() {
    for (folder_target, method) in [
        (true, Method::Walk),
        (false, Method::Walk),
        (false, Method::FileIndex),
    ] {
        let opens = AtomicUsize::new(0);
        let mut host = WinHost::with_test_io(
            None,
            || survey(volume(17, DriveKind::Fixed)),
            |_| None,
            |_| Ok(volume(17, DriveKind::Fixed)),
            |_| 8192,
            move |_, _, progress, _| {
                if opens.fetch_add(1, Ordering::Relaxed) == 1 {
                    progress.cancel();
                }
                let mut result = opened(method, false);
                if method == Method::FileIndex {
                    result.outcome.meta.cursor.clear();
                }
                Ok(result)
            },
        )
        .with_test_index(refresh_only(|_, _, _| {
            panic!("the index should stay closed")
        }));
        let target = if folder_target {
            folder(Path::new(r"T:\folder"))
        } else {
            chosen(&mut host)
        };
        let mut scan = host.open_scan(&target, signals().0).unwrap();
        let number = scan.outcome.as_ref().unwrap().tree.number();
        scan.save_history.saved_at = Some(1);
        scan.save_history.changed = 11;

        assert_eq!(
            host.refresh_scan(&target, &mut scan, signals().0),
            Err(HostError::Cancelled)
        );
        assert_eq!(scan.outcome.as_ref().unwrap().tree.number(), number);
        assert_eq!(scan.save_history.saved_at, Some(1));
        assert_eq!(scan.save_history.changed, 11);

        host.refresh_scan(&target, &mut scan, signals().0).unwrap();
        assert_ne!(scan.outcome.as_ref().unwrap().tree.number(), number);
        assert_eq!(scan.save_history.saved_at, None);
        assert_eq!(scan.save_history.changed, 0);
    }
}

#[test]
fn a_failed_full_scan_keeps_no_discarded_tree() {
    let index = Index {
        refresh: |_: &mut Tree, _: &mut SnapshotMeta, _: &Progress| {
            Ok(Refresh::FullScanNeeded(FullScanReason::HistoryLost))
        },
        scan: |_: &Progress| Err(ScanError::AccessDenied),
    };
    let (mut host, target, mut scan) = live_host(|_| Ok(volume(17, DriveKind::Fixed)), index);
    let number = scan.outcome.as_ref().unwrap().tree.number();
    scan.save_due = true;

    assert_eq!(
        host.refresh_scan(&target, &mut scan, signals().0),
        Err(HostError::AccessDenied)
    );
    assert!(scan.outcome.is_none());
    assert!(!scan.save_due);
    assert_eq!(scan.used_bytes, None);
    assert_eq!(scan.full_scan_reason, Some(FullScanReason::HistoryLost));
    assert_eq!(scan.save_history.saved_at, None);

    host.refresh_scan(&target, &mut scan, signals().0).unwrap();
    assert_ne!(scan.outcome.as_ref().unwrap().tree.number(), number);
    assert_eq!(scan.used_bytes, Some(8000));
}

#[test]
fn cancellation_keeps_only_an_untouched_refresh() {
    for when in 0..3 {
        let calls = Arc::new(AtomicUsize::new(0));
        let ran = Arc::clone(&calls);
        let index = refresh_only(move |tree, _, progress| {
            ran.fetch_add(1, Ordering::Relaxed);
            if when == 1 {
                progress.cancel();
                return Err(ScanError::Cancelled);
            }
            tree.add_skipped(1);
            Ok(Refresh::Updated { changed: 1 })
        });
        let (signals, _) = signals();
        let progress = Arc::clone(&signals.progress);
        let reads = AtomicUsize::new(0);
        let (mut host, target, mut scan) = live_host(
            move |_| {
                if reads.fetch_add(1, Ordering::Relaxed) == 3 && when == 2 {
                    progress.cancel();
                    return Err(ScanError::NotFound);
                }
                Ok(volume(17, DriveKind::Fixed))
            },
            index,
        );
        scan.save_due = true;
        if when == 0 {
            signals.progress.cancel();
        }

        assert_eq!(
            host.refresh_scan(&target, &mut scan, signals),
            Err(HostError::Cancelled)
        );
        assert_eq!(calls.load(Ordering::Relaxed), usize::from(when != 0));
        assert_eq!(
            scan.outcome.as_ref().map(|outcome| outcome.tree.skipped()),
            (when != 2).then_some(0)
        );
        assert_eq!(scan.save_due, when != 2);
    }
}

#[test]
fn refresh_checks_for_a_changed_or_missing_volume_before_and_after() {
    for changed in [false, true] {
        for during in [false, true] {
            let reads = AtomicUsize::new(0);
            let calls = Arc::new(AtomicUsize::new(0));
            let ran = Arc::clone(&calls);
            let (mut host, target, mut scan) = live_host(
                move |_| match reads.fetch_add(1, Ordering::Relaxed) {
                    i if i < 2 + usize::from(during) => Ok(volume(17, DriveKind::Fixed)),
                    _ if changed => Ok(volume(18, DriveKind::Fixed)),
                    _ => Err(ScanError::NotFound),
                },
                refresh_only(move |tree, _, _| {
                    ran.fetch_add(1, Ordering::Relaxed);
                    tree.add_skipped(1);
                    Ok(Refresh::Updated { changed: 1 })
                }),
            );
            scan.save_due = true;
            let error = if changed {
                HostError::VolumeChanged
            } else {
                HostError::NotFound
            };
            assert_eq!(
                host.refresh_scan(&target, &mut scan, signals().0),
                Err(error)
            );
            assert_eq!(calls.load(Ordering::Relaxed), usize::from(during));
            assert_eq!(
                scan.outcome.as_ref().map(|outcome| outcome.tree.skipped()),
                (!during).then_some(0)
            );
            assert_eq!(scan.save_due, !during);
        }
    }
}

#[test]
fn a_folder_target_can_name_a_volume_root() {
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        |_| panic!("a folder does not need volume revalidation"),
        |_| 8192,
        |target, _, _, _| {
            assert!(matches!(target, Target::Folder(path) if path == Path::new(r"T:\")));
            Ok(opened(Method::Walk, false))
        },
    );
    host.volumes();
    host.open_scan(&folder(Path::new(r"T:\")), signals().0)
        .unwrap();
}

#[test]
fn invalid_paths_are_refused_before_opening() {
    for path in [
        b"relative".as_slice(),
        br"T:",
        br"T:rel",
        br"\rel",
        b"T:\\\xff",
        b"T:\\a\0b",
    ] {
        assert_invalid_folder(&ScanTarget::Folder {
            path: path.to_vec(),
        });
    }
}

#[test]
fn separately_encoded_surrogates_are_invalid() {
    let target = ScanTarget::Folder {
        path: b"T:\\\xed\xa0\x80\xed\xb0\x80".to_vec(),
    };
    assert_invalid_folder(&target);
}

fn assert_invalid_folder(target: &ScanTarget) {
    let mut host = WinHost::with_test_io(
        None,
        || panic!("no listing is needed"),
        |_| panic!("no volume is needed"),
        |_| panic!("no volume is needed"),
        |_| 8192,
        |_, _, _, _| {
            Err(ScanError::Unsupported(
                "the engine opened the folder".into(),
            ))
        },
    );
    assert_eq!(
        host.open_scan(target, signals().0).unwrap_err(),
        HostError::InvalidPath,
        "{target:?}"
    );
}

#[test]
fn invalid_prefixes_never_reach_the_engine() {
    for path in [
        r"\\server",
        r"\\?\UNC\server\",
        r"\\.\PhysicalDrive0",
        r"\\?\relative",
    ] {
        assert_invalid_folder(&folder(Path::new(path)));
    }
}

#[test]
fn lossy_names_never_reach_the_engine() {
    for path in [r"T:\old.", r"T:\old \file", r"\\server\share\old."] {
        assert_invalid_folder(&folder(Path::new(path)));
    }
}

#[test]
fn shares_and_verbatim_folders_keep_their_names() {
    for path in [
        r"\\?\T:\old.",
        r"\\server\share",
        r"\\server\share\dir",
        r"\\?\UNC\server\share\dir",
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\dir",
    ] {
        let mut host = WinHost::with_test_io(
            None,
            || panic!("no listing is needed"),
            |_| panic!("no volume is needed"),
            |_| panic!("no volume is needed"),
            |_| 8192,
            move |target, _, _, _| {
                let Target::Folder(root) = target else {
                    panic!("expected a folder");
                };
                assert_eq!(root.as_os_str(), path);
                Ok(opened(Method::Walk, false))
            },
        );
        host.open_scan(&folder(Path::new(path)), signals().0)
            .unwrap();
    }
}

#[test]
fn a_cancelled_start_does_not_read_or_open_the_volume() {
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        |_| panic!("the volume should not be read"),
        |_| 8192,
        |_, _, _, _| panic!("the engine should stay closed"),
    );
    let target = chosen(&mut host);
    let (signals, _) = signals();
    signals.progress.cancel();
    assert_eq!(
        host.open_scan(&target, signals).unwrap_err(),
        HostError::Cancelled
    );
}

#[test]
fn cancellation_wins_over_a_volume_check_error() {
    for cancel_after_open in [false, true] {
        let (signals, _) = signals();
        let progress = signals.progress.clone();
        let reads = AtomicUsize::new(0);
        let mut host = WinHost::with_test_io(
            None,
            || survey(volume(17, DriveKind::Fixed)),
            |_| None,
            move |_| {
                if cancel_after_open && reads.fetch_add(1, Ordering::Relaxed) == 0 {
                    return Ok(volume(17, DriveKind::Fixed));
                }
                progress.cancel();
                Err(ScanError::Io(io::Error::from_raw_os_error(
                    ERROR_CRC as i32,
                )))
            },
            |_| 8192,
            move |_, _, _, _| {
                assert!(cancel_after_open, "the engine should stay closed");
                Ok(opened(Method::FileIndex, true))
            },
        );
        let target = chosen(&mut host);
        assert_eq!(
            host.open_scan(&target, signals).unwrap_err(),
            HostError::Cancelled
        );
    }
}

#[test]
fn cancellation_wins_over_an_open_error() {
    let mut host = WinHost::with_test_io(
        None,
        || panic!("no listing is needed"),
        |_| panic!("no volume is needed"),
        |_| panic!("no volume is needed"),
        |_| 8192,
        |_, _, progress, _| {
            progress.cancel();
            Err(ScanError::Io(io::Error::from_raw_os_error(
                ERROR_CRC as i32,
            )))
        },
    );
    assert_eq!(
        host.open_scan(&folder(Path::new(r"T:\")), signals().0)
            .unwrap_err(),
        HostError::Cancelled
    );
}

#[test]
fn cancellation_wins_over_a_successful_open() {
    let reads = AtomicUsize::new(0);
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Removable)),
        |_| None,
        move |_| {
            assert_eq!(reads.fetch_add(1, Ordering::Relaxed), 0);
            Ok(volume(17, DriveKind::Removable))
        },
        |_| 8192,
        |_, _, progress, _| {
            progress.cancel();
            Ok(opened(Method::Walk, false))
        },
    );
    let target = chosen(&mut host);
    assert_eq!(
        host.open_scan(&target, signals().0).unwrap_err(),
        HostError::Cancelled
    );
}

#[test]
fn errors_from_a_gone_drive_report_not_found() {
    for code in [
        ERROR_DEVICE_NOT_CONNECTED,
        ERROR_FILE_NOT_FOUND,
        ERROR_PATH_NOT_FOUND,
        ERROR_INVALID_DRIVE,
        ERROR_BAD_UNIT,
        ERROR_NOT_READY,
        ERROR_DEV_NOT_EXIST,
        ERROR_BAD_NETPATH,
        ERROR_BAD_NET_NAME,
        ERROR_INVALID_NAME,
        ERROR_DEVICE_UNREACHABLE,
        ERROR_NO_SUCH_DEVICE,
        ERROR_FILE_INVALID,
        ERROR_NO_MEDIA_IN_DRIVE,
        ERROR_DEVICE_REMOVED,
        ERROR_NOT_CONNECTED,
        ERROR_NETNAME_DELETED,
        ERROR_INVALID_HANDLE,
        ERROR_UNRECOGNIZED_VOLUME,
    ] {
        let error = move || io::Error::from_raw_os_error(code as i32);
        assert_eq!(open_io_error(error), HostError::NotFound, "{code}");
    }
    assert_eq!(
        open_io_error(|| io::ErrorKind::NotFound.into()),
        HostError::NotFound
    );
}

#[test]
fn changed_media_errors_report_volume_changed() {
    for code in [ERROR_MEDIA_CHANGED, ERROR_WRONG_DISK] {
        let error = move || io::Error::from_raw_os_error(code as i32);
        assert_eq!(open_io_error(error), HostError::VolumeChanged, "{code}");
    }
}

fn open_io_error(error: impl Fn() -> io::Error + Send + 'static) -> HostError {
    open_error(move || ScanError::Io(error()))
}

fn open_error(error: impl Fn() -> ScanError + Send + 'static) -> HostError {
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Removable)),
        |_| None,
        |_| Ok(volume(17, DriveKind::Removable)),
        |_| 8192,
        move |_, _, _, _| Err(error()),
    );
    let target = chosen(&mut host);
    host.open_scan(&target, signals().0).unwrap_err()
}

#[test]
fn cancellation_is_distinct_from_a_scan_failure() {
    assert_eq!(open_error(|| ScanError::Cancelled), HostError::Cancelled);
    let crc = || io::Error::from_raw_os_error(ERROR_CRC as i32);
    assert_eq!(open_io_error(crc), HostError::ReadFailed(crc().to_string()));
    assert_eq!(
        open_error(|| ScanError::AccessDenied),
        HostError::AccessDenied
    );
}

fn host_for_saving(store: Option<Store>, due: bool) -> WinHost {
    let expected_dir = store.as_ref().map(|store| store.dir.clone());
    WinHost::with_test_io(
        store,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        |_| Ok(volume(17, DriveKind::Fixed)),
        |_| 8192,
        move |_, store, _, _| {
            assert_eq!(store.map(|store| &store.dir), expected_dir.as_ref());
            Ok(opened(Method::FileIndex, due))
        },
    )
}

#[test]
fn saving_without_save_due_or_without_a_store_does_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let dir = store_at(temp.path()).dir;
    for (store, due) in [(Some(Store { dir: dir.clone() }), false), (None, true)] {
        let mut host = host_for_saving(store, due);
        let target = chosen(&mut host);
        let mut scan = host.open_scan(&target, signals().0).unwrap();
        assert!(!dir.exists());
        host.save_scan(&mut scan).unwrap();
        assert_eq!(scan.save_due, due);
        assert!(!dir.exists());
    }
}

#[test]
fn a_failed_save_reports_save_failed() {
    let temp = tempfile::tempdir().unwrap();
    let blocked = temp.path().join("blocked");
    fs::write(&blocked, b"file").unwrap();
    let store = Store {
        dir: blocked.join("scans"),
    };
    let mut host = host_for_saving(Some(store), true);
    let target = chosen(&mut host);
    let mut scan = host.open_scan(&target, signals().0).unwrap();
    scan.save_history.changed = 11;
    assert!(matches!(
        host.save_scan(&mut scan),
        Err(HostError::SaveFailed(_))
    ));
    assert!(scan.save_due);
    assert_eq!(scan.save_history.changed, 11);
    assert_eq!(scan.save_history.saved_at, None);
}

#[test]
fn a_due_scan_is_written_only_by_save_to_the_given_store() {
    let temp = tempfile::tempdir().unwrap();
    let store = store_at(temp.path());
    let dir = store.dir.clone();
    let mut host = host_for_saving(Some(store), true);
    let target = chosen(&mut host);
    let mut scan = host.open_scan(&target, signals().0).unwrap();
    assert_eq!(scan.used_bytes, Some(8192));
    assert!(scan.save_due);
    assert!(!dir.exists());
    scan.save_history.changed = 11;
    let taken_at = scan.outcome.as_ref().unwrap().meta.taken_at;

    host.save_scan(&mut scan).unwrap();
    assert!(!scan.save_due);
    assert_eq!(scan.save_history.changed, 0);
    assert_eq!(scan.save_history.saved_at, Some(taken_at));

    let (_, meta) = Store { dir }.load(17).unwrap();
    assert_eq!(meta, scan.outcome.unwrap().meta);
}

#[test]
fn the_fallback_cause_arrives_before_the_scan_finishes() {
    let (signals, notices) = signals();
    let mut host = WinHost::with_test_io(
        None,
        || survey(volume(17, DriveKind::Fixed)),
        |_| None,
        |_| Ok(volume(17, DriveKind::Fixed)),
        |_| 8192,
        move |_, _, _, fallback| {
            fallback(&ScanError::Unsupported("bad\x1b\u{202e} index".into()));
            assert_eq!(
                notices.try_recv().unwrap(),
                HostError::Unsupported("bad<U+001B><U+202E> index".into())
            );
            let mut result = opened(Method::Walk, false);
            result.outcome.unreadable = 3;
            Ok(result)
        },
    );
    let target = chosen(&mut host);
    let scan = host.open_scan(&target, signals).unwrap();
    let outcome = scan.outcome.unwrap();
    assert_eq!(outcome.method, Method::Walk);
    assert_eq!(outcome.unreadable, 3);
    assert_eq!(scan.full_scan_reason, Some(FullScanReason::NoSnapshot));
}

#[test]
fn a_listed_volume_keeps_its_key_until_it_disappears() {
    let listings = AtomicUsize::new(0);
    let mut host = WinHost::with_test_io(
        None,
        move || {
            let mut found = volume(17, DriveKind::Fixed);
            match listings.fetch_add(1, Ordering::Relaxed) {
                1 => {
                    found.label = "Renamed".into();
                    found.free = 3000;
                }
                2 => {
                    return VolumeSurvey {
                        volumes: Vec::new(),
                        skipped: Vec::new(),
                    };
                }
                _ => {}
            }
            survey(found)
        },
        |_| Some("mount".into()),
        |_| Ok(volume(17, DriveKind::Fixed)),
        |_| 8192,
        |_, _, _, _| Ok(opened(Method::Walk, false)),
    );
    let target = chosen(&mut host);
    let mut scan = host.open_scan(&target, signals().0).unwrap();

    assert_eq!(chosen(&mut host), target);
    host.refresh_scan(&target, &mut scan, signals().0).unwrap();

    assert!(host.volumes().volumes.is_empty());
    assert_eq!(
        host.refresh_scan(&target, &mut scan, signals().0),
        Err(HostError::NotFound)
    );
    assert_ne!(chosen(&mut host), target);
}

#[test]
fn an_old_key_never_opens_another_volume() {
    let listings = AtomicUsize::new(0);
    let reads = Arc::new(AtomicUsize::new(0));
    let volume_reads = reads.clone();
    let mut host = WinHost::with_test_io(
        None,
        move || {
            survey(volume(
                17 + listings.fetch_add(1, Ordering::Relaxed) as u64,
                DriveKind::Network,
            ))
        },
        |_| None,
        move |_| {
            volume_reads.fetch_add(1, Ordering::Relaxed);
            Ok(volume(18, DriveKind::Network))
        },
        |_| 8192,
        |target, _, _, _| {
            assert!(matches!(target, Target::Volume(volume) if volume.volume_id == 18));
            let mut result = opened(Method::Walk, false);
            result.outcome.meta.volume_id = 18;
            Ok(result)
        },
    );
    let old = chosen(&mut host);
    let new = chosen(&mut host);
    let error = host.open_scan(&old, signals().0).unwrap_err();
    assert_eq!(reads.load(Ordering::Relaxed), 0);
    assert_eq!(error, HostError::NotFound);
    host.open_scan(&new, signals().0).unwrap();
}

#[test]
fn the_listing_shows_skipped_roots_and_makes_disk_text_visible() {
    let mut host = WinHost::with_test_io(
        None,
        || {
            let mut disk = volume(17, DriveKind::Network);
            disk.root = "\\\\server\\a\u{202e}\\".into();
            disk.label = "Disk\x1b".into();
            disk.file_system = "FS\u{200b}".into();
            VolumeSurvey {
                volumes: vec![disk],
                skipped: vec![SkippedVolume {
                    root: "\\\\server\\b\u{202e}\\".into(),
                    reason: SkipReason::NotResponding,
                }],
            }
        },
        |_| None,
        |root| {
            assert_eq!(root, Path::new("\\\\server\\a\u{202e}\\"));
            Err(ScanError::NotFound)
        },
        |_| 8192,
        |_, _, _, _| panic!("the engine should stay closed"),
    );
    let list = host.volumes();
    let disk = &list.volumes[0];
    assert_eq!(disk.root, r"\\server\a<U+202E>\");
    assert_eq!(disk.label, "Disk<U+001B>");
    assert_eq!(disk.file_system, "FS<U+200B>");
    assert_eq!(list.skipped[0].root, r"\\server\b<U+202E>\");
    assert_eq!(list.skipped[0].reason, VolumeSkipReason::NotResponding);
    let target = ScanTarget::Volume { key: disk.key };
    assert_eq!(
        host.open_scan(&target, signals().0).unwrap_err(),
        HostError::NotFound
    );
}
