#![cfg(windows)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};

use unhoard_app::host::{Host, HostError, ScanSignals, ScanTarget, VolumeSkipReason};
use unhoard_core::scan::{FullScanReason, Method, Progress, ScanError, ScanOutcome};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::TreeBuilder;
use unhoard_win::app_host::WinHost;
use unhoard_win::scanner::Target;
use unhoard_win::store::{Opened, Stages, Store};
use unhoard_win::volume::{DriveKind, SkipReason, SkippedVolume, Volume, VolumeSurvey};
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
        dir: dir.join("Unhoard").join("scans"),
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
    assert_eq!(scan.outcome.meta.volume_id, 17);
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
                .map(|scan| scan.outcome.meta.volume_id),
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
    assert_eq!(scan.outcome.method, Method::Walk);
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
    let scan = host.open_scan(&folder(&files), signals().0).unwrap();
    let tree = &scan.outcome.tree;
    assert_eq!(scan.outcome.method, Method::Walk);
    assert_eq!(tree.totals(tree.root()).files, 2);
    assert!(!scan.save_due);
    assert!(!dir.exists());
    host.save_scan(&scan).unwrap();
    assert!(!dir.exists());
    assert_eq!(fs::read(files.join("one")).unwrap(), b"a");
    assert_eq!(fs::read(files.join("two")).unwrap(), b"bc");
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
        let scan = host.open_scan(&target, signals().0).unwrap();
        assert!(!dir.exists());
        host.save_scan(&scan).unwrap();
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
    let scan = host.open_scan(&target, signals().0).unwrap();
    assert!(matches!(
        host.save_scan(&scan),
        Err(HostError::SaveFailed(_))
    ));
}

#[test]
fn a_due_scan_is_written_only_by_save_to_the_given_store() {
    let temp = tempfile::tempdir().unwrap();
    let store = store_at(temp.path());
    let dir = store.dir.clone();
    let mut host = host_for_saving(Some(store), true);
    let target = chosen(&mut host);
    let scan = host.open_scan(&target, signals().0).unwrap();
    assert_eq!(scan.used_bytes, Some(8192));
    assert!(scan.save_due);
    assert!(!dir.exists());

    host.save_scan(&scan).unwrap();

    let (_, meta) = Store { dir }.load(17).unwrap();
    assert_eq!(meta, scan.outcome.meta);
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
    assert_eq!(scan.outcome.method, Method::Walk);
    assert_eq!(scan.outcome.unreadable, 3);
    assert_eq!(scan.full_scan_reason, Some(FullScanReason::NoSnapshot));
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
