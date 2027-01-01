//! The archive of a folder: made, refused, and what is left when it goes wrong.

use std::sync::Weak;
use std::time::Instant;

use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;

use super::*;
use crate::act::operate::UNDER_WAY;
use crate::act::{at, forget};
use crate::walk::identity_of;

#[test]
fn an_archive_with_no_room_is_not_started() {
    let disk = folder();
    let archive = Archives {
        free: 1000,
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(error.kind, gigasift_archive::ErrorKind::NoSpace { free: 1000, .. })),
        "{why}"
    );
    untouched(&disk, false);
    assert_eq!(outcome.written, 0);
}

#[test]
fn a_disk_that_fills_up_leaves_no_partial_archive() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, _, _| Err(io::ErrorKind::StorageFull.into())),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(error.kind, gigasift_archive::ErrorKind::DiskFull)),
        "{why}"
    );
    untouched(&disk, false);
}

#[test]
fn a_partial_archive_that_cannot_be_removed_is_told() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, _, _| Err(io::ErrorKind::StorageFull.into())),
        remove: Box::new(|_, _| Err(io::ErrorKind::PermissionDenied.into())),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    let Withheld::Zip(error) = why else {
        panic!("{why}");
    };
    // As every other path that is told, without the prefix that lifts the length limit.
    let leftover = error.leftover.as_ref().unwrap().to_string_lossy();
    assert!(!leftover.starts_with(r"\\?\"), "{leftover}");
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip.0.gigasift-partial"]);
}

/// As a scanner of new files may, which keeps the file from being renamed and removed.
#[test]
fn an_archive_that_somebody_opened_without_sharing_its_deletion_is_told() {
    let disk = folder();
    let partial = disk.at("p/dir.zip.0.gigasift-partial");
    let open = Rc::new(RefCell::new(None));
    let (path, opened) = (partial.clone(), Rc::clone(&open));
    at(Step::WriterClosed, move || {
        let mut options = OpenOptions::new();
        let sharing = options
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        *opened.borrow_mut() = Some(sharing.open(path).unwrap());
    });
    let plan = disk.plan(&[], &["p/dir"]);
    let operated = disk.operated_on(&plan, &[], &disk.stand(&[], &[]), &Archives::default());

    assert!(open.borrow().is_some());
    let outcome = operated.outcome();
    let why = withheld(outcome, 0);
    let leftover = match why {
        Withheld::Zip(error) => error.leftover.as_ref(),
        _ => None,
    };
    let named = leftover.is_some_and(|file| file.ends_with("dir.zip.0.gigasift-partial"));
    assert!(named, "{why}");
    assert!(partial.exists() && !disk.at("p/dir.zip").exists());
    assert_eq!(
        names_of(&operated.temporary_zips[&0]),
        "p/dir.zip.0.gigasift-partial"
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert!(
        left.contains(&"p/dir.zip.0.gigasift-partial".to_owned()),
        "{left:?}"
    );
}

/// Whoever may delete it could also rename it, or let others write to it.
#[test]
fn an_archive_that_could_not_be_held_does_not_get_its_name() {
    let disk = folder();
    let other = Mutex::new(None);
    let archive = Archives {
        written: Box::new(|temporary| {
            let mut options = OpenOptions::new();
            let deleting = options.access_mode(DELETE).share_mode(SHARE_ALL);
            *other.lock().unwrap() = Some(deleting.open(temporary)?);
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("cannot be held"), "{why}");
    drop(archive);
    drop(other);
    untouched(&disk, false);
    assert_eq!(outcome.written, 0);
}

#[test]
fn an_archive_whose_exchange_of_handles_panics_is_told() {
    let disk = folder();
    let archive = Archives {
        written: Box::new(|_| panic!("while it is exchanged")),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Partial { file, .. } if file.ends_with("dir.zip.0.gigasift-partial")),
        "{why}"
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip.0.gigasift-partial"]);
}

#[test]
fn a_partial_archive_left_by_a_late_refusal_is_told_too() {
    let disk = folder();
    let archive = Archives {
        // Refuses once the partial file is there.
        facts: Box::new(|_| match disk.names("p").len() {
            1 => Ok(()),
            _ => Err(io::Error::new(io::ErrorKind::Unsupported, "no longer told")),
        }),
        remove: Box::new(|_, _| Err(io::ErrorKind::PermissionDenied.into())),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(
        left,
        ["p/dir", "p/dir.zip.0.gigasift-partial"],
        "{:?}",
        outcome.results
    );
}

#[test]
fn a_taken_name_is_told_and_the_other_file_is_left_alone() {
    let disk = Disk::new(&[("p/dir/a", "aaaa"), ("p/dir.zip", "mine")]);
    let outcome = disk.zip_with("p/dir", &Archives::default(), &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(error.kind, gigasift_archive::ErrorKind::Exists(_))),
        "{why}"
    );
    assert_eq!(fs::read_to_string(disk.at("p/dir.zip")).unwrap(), "mine");
    assert_eq!((outcome.written, outcome.rescan.len()), (0, 0));
}

#[test]
fn a_file_open_for_writing_is_told_as_in_use() {
    let disk = folder();
    let _writer = OpenOptions::new()
        .append(true)
        .open(disk.at("p/dir/a"))
        .unwrap();
    let outcome = disk.zip_with("p/dir", &Archives::default(), &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(&error.kind, gigasift_archive::ErrorKind::InUse(path) if path.ends_with("a"))),
        "{why}"
    );
    untouched(&disk, false);
}

#[test]
fn a_disk_where_changes_cannot_be_ruled_out_is_told_as_such() {
    let disk = folder();
    let archive = Archives {
        facts: Box::new(|_| {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a network volume",
            ))
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Unverifiable(text) if text == "a network volume"),
        "{why}"
    );
    untouched(&disk, false);
}

#[test]
fn no_archive_is_made_of_what_the_bin_does_not_take() {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&["dir"], &[]);
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );

    assert!(matches!(
        outcome.results[0].status,
        Status::Skipped(Skip::NoBin(NoBin::TooLarge))
    ));
    untouched(&disk, false);
}

#[test]
fn an_archive_whose_original_changed_stays_and_is_reported() {
    let disk = folder();
    let late = disk.at("p/dir/late");
    let archive = Archives {
        rename: Box::new(|file, from, to| {
            ArchivePlatform.rename_new(file, from, to)?;
            fs::write(&late, "late")
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    let Withheld::ArchiveStays { archive, why } = why else {
        panic!("{why}");
    };
    assert!(archive.ends_with("dir.zip"), "{archive:?}");
    assert!(
        matches!(&**why, Withheld::Zip(error)
            if matches!(error.kind, gigasift_archive::ErrorKind::Changed(_))),
        "{why}"
    );
    untouched(&disk, true);
    // What the log keeps names the archive too.
    let history = read_journal(&disk.journal()).unwrap();
    assert!(
        matches!(&history.operations[0].ending,
            Some(Ending::Skipped(Skip::Refused(text))) if text.to_string().contains("dir.zip")),
        "{:?}",
        history.operations
    );
    let length = fs::metadata(disk.at("p/dir.zip")).unwrap().len();
    assert_eq!(
        (outcome.results[0].written, outcome.written),
        (length, length)
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir", "p/dir.zip"]);
}

#[test]
fn a_move_that_fails_after_the_archive_leaves_both_and_says_so() {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &["dir"]);
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );

    assert!(matches!(
        outcome.results[0].status,
        Status::Failed(Failure::InUse)
    ));
    untouched(&disk, true);
    assert!(outcome.written > 0);
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir", "p/dir.zip"]);
}

/// Cancels, and returns once the work under way has been told, or `false` if it never was. No
/// length of sleep would be sure to be enough for that on a busy PC.
fn cancel_the_work(progress: &Progress) -> bool {
    progress.cancel();
    let work = UNDER_WAY
        .with_borrow(Weak::upgrade)
        .expect("work under way");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !work.is_cancelled() && Instant::now() < deadline {
        thread::yield_now();
    }
    work.is_cancelled()
}

/// Zips `p/dir` and then `q/dir`, and cancels once the unfinished archive of the first is there.
fn cancelled_halfway(disk: &Disk, remove: OnRemove<'_>) -> Outcome<PathBuf> {
    let progress = Progress::default();
    let once = AtomicBool::new(false);
    let passed_on = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            if disk.names("p").len() == 2 && !once.swap(true, Ordering::Relaxed) {
                passed_on.store(cancel_the_work(&progress), Ordering::Relaxed);
            }
            Ok(())
        }),
        remove,
        ..Archives::default()
    };
    let plan = disk.plan(&[], &["p/dir", "q/dir"]);
    let stand = disk.stand(&[], &[]);
    let outcome = disk.operate_on(&plan, &stand, &archive, &[], &progress);

    // Not inside `facts`, where the code under test catches a panic.
    assert!(
        passed_on.load(Ordering::Relaxed),
        "the cancel did not reach the archive"
    );
    assert!(matches!(outcome.results[1].status, Status::NotReached));
    assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
    assert_eq!(outcome.written, 0);
    outcome
}

#[test]
fn cancelling_while_the_archive_is_made_leaves_nothing_behind() {
    let disk = Disk::new(&[("p/dir/a", "aaaa"), ("q/dir/a", "aaaa")]);
    let remove = Box::new(|file: &fs::File, path: &Path| ArchivePlatform.remove(file, path));
    let outcome = cancelled_halfway(&disk, remove);

    assert!(
        matches!(outcome.results[0].status, Status::Skipped(Skip::Cancelled)),
        "{:?}",
        outcome.results
    );
    assert_eq!(disk.names("p"), ["dir"]);
}

/// As when a virus scanner holds it at that instant.
#[test]
fn a_cancel_that_cannot_remove_the_unfinished_archive_tells_of_it() {
    let disk = Disk::new(&[("p/dir/a", "aaaa"), ("q/dir/a", "aaaa")]);
    let remove = Box::new(|_: &fs::File, _: &Path| Err(io::ErrorKind::PermissionDenied.into()));
    let outcome = cancelled_halfway(&disk, remove);

    let why = withheld(&outcome, 0);
    let Withheld::Zip(error) = why else {
        panic!("{why}");
    };
    assert!(
        matches!(error.kind, gigasift_archive::ErrorKind::Cancelled),
        "{why}"
    );
    let left = error.leftover.as_ref().unwrap();
    assert!(left.ends_with("dir.zip.0.gigasift-partial"), "{why}");
    assert_eq!(disk.names("p"), ["dir", "dir.zip.0.gigasift-partial"]);
    assert_eq!(fs::read_to_string(disk.at("p/dir/a")).unwrap(), "aaaa");
    let rescan: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(rescan, ["p/dir.zip.0.gigasift-partial"]);
    let history = read_journal(&disk.journal()).unwrap();
    assert!(
        matches!(&history.operations[0].ending,
            Some(Ending::Skipped(Skip::Refused(text)))
                if text.to_string().contains("dir.zip.0.gigasift-partial")),
        "{:?}",
        history.operations
    );
}

#[test]
fn cancelling_once_the_archive_has_its_name_keeps_it_and_the_original() {
    let disk = folder();
    let progress = Progress::default();
    let archive = Archives {
        rename: Box::new(|file, from, to| {
            ArchivePlatform.rename_new(file, from, to)?;
            progress.cancel();
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &progress);

    assert!(
        matches!(outcome.results[0].status, Status::Skipped(Skip::Cancelled)),
        "{:?}",
        outcome.results
    );
    untouched(&disk, true);
    assert!(outcome.written > 0);
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip"]);
}

#[test]
fn a_panic_after_the_archive_has_its_name_still_tells_of_it() {
    let disk = folder();
    let named = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            assert!(!named.load(Ordering::Relaxed), "the second look went wrong");
            Ok(())
        }),
        rename: Box::new(|file, from, to| {
            ArchivePlatform.rename_new(file, from, to)?;
            named.store(true, Ordering::Relaxed);
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::ArchiveStays { why, .. } if matches!(**why, Withheld::Panicked(_))),
        "{why}"
    );
    untouched(&disk, true);
    assert!(outcome.written > 0);
}

#[test]
fn the_folders_around_are_held_while_the_archive_is_made() {
    let disk = folder();
    let moved = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            if fs::rename(disk.at("p"), disk.at("elsewhere")).is_ok() {
                moved.store(true, Ordering::Relaxed);
                fs::rename(disk.at("elsewhere"), disk.at("p"))?;
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    assert!(!moved.load(Ordering::Relaxed));
}

#[test]
fn no_archive_is_made_when_one_of_what_is_taken_out_stays() {
    let disk = Disk::new(&[("p/dir/x", "x"), ("p/dir/y", "y"), ("p/dir/z", "z")]);
    let plan = disk.plan(&["p/dir/x", "p/dir/y"], &["p/dir"]);
    let stand = disk.stand(&[], &["y"]);

    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );

    assert!(matches!(outcome.results[0].status, Status::InBin));
    assert!(matches!(outcome.results[1].status, Status::Failed(_)));
    assert!(matches!(
        outcome.results[2].status,
        Status::Skipped(Skip::NotCleared)
    ));
    assert_eq!(disk.names("p"), ["dir"]);
    assert_eq!(disk.names("p/dir"), ["y", "z"]);
}

#[test]
fn the_archive_cannot_be_changed_from_the_moment_it_is_checked() {
    let disk = folder();
    let seen = Mutex::new(BTreeMap::new());
    let archive = Archives {
        facts: Box::new(|_| {
            for name in ["p/dir.zip.0.gigasift-partial", "p/dir.zip"] {
                let path = disk.at(name);
                if path.exists() {
                    seen.lock().unwrap().insert(name, open_to_change(&path));
                }
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    drop(archive);
    let seen = seen.into_inner().unwrap();
    let expected = [
        ("p/dir.zip", vec![]),
        ("p/dir.zip.0.gigasift-partial", vec![]),
    ];
    assert_eq!(seen, BTreeMap::from(expected));
}

#[test]
fn an_archive_cannot_be_swapped_for_another_while_it_is_checked() {
    let disk = folder();
    let tried = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            let partial = disk.at("p/dir.zip.0.gigasift-partial");
            if partial.exists() {
                tried.store(true, Ordering::Relaxed);
                assert!(fs::rename(&partial, disk.at("p/aside")).is_err());
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    assert!(tried.load(Ordering::Relaxed));
    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    assert_eq!(disk.names("p"), ["dir.zip"]);
}

/// For a moment after it got its name it is not held.
#[test]
fn an_archive_swapped_for_another_right_after_it_got_its_name_is_not_taken() {
    let disk = folder();
    let (named, aside) = (disk.at("p/dir.zip"), disk.at("p/aside"));
    at(Step::KindAsked, move || {
        let metadata = fs::metadata(&named).unwrap();
        fs::rename(&named, &aside).unwrap();
        fs::write(&named, "z".repeat(metadata.len() as usize)).unwrap();
        let other = OpenOptions::new().write(true).open(&named).unwrap();
        other.set_modified(metadata.modified().unwrap()).unwrap();
    });
    let outcome = disk.zip_with("p/dir", &Archives::default(), &Progress::default());

    assert!(!forget(Step::KindAsked));
    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("another file took its name"), "{why}");
    assert!(disk.at("p/dir/a").exists(), "{why}");
}

/// The disk gives no ids, and what takes the name is a copy of the archive.
#[test]
fn a_copy_of_an_archive_is_not_taken_for_it() {
    let disk = folder();
    let (named, aside) = (disk.at("p/dir.zip"), disk.at("p/aside"));
    at(Step::KindAsked, move || {
        fs::rename(&named, &aside).unwrap();
        fs::copy(&aside, &named).unwrap();
        hooks::forget_ids(100);
    });
    let outcome = disk.zip_with("p/dir", &Archives::default(), &Progress::default());

    hooks::forget_ids(0);
    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("another file took its name"), "{why}");
    assert!(disk.at("p/dir/a").exists(), "{why}");
}

#[test]
fn a_rename_that_panics_after_it_still_tells_of_the_archive() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|file, from, to| {
            ArchivePlatform.rename_new(file, from, to)?;
            panic!("after the rename");
        }),
        remove: Box::new(|_, _| Err(io::ErrorKind::PermissionDenied.into())),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::ArchiveStays { archive, .. } if archive.ends_with("dir.zip")),
        "{why}"
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip"]);
    assert!(outcome.written > 0);
}

/// The archive of the first try has the name that the second one needs.
#[test]
fn a_folder_whose_move_failed_is_zipped_again_with_its_old_archive_for_the_bin() {
    let mut disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &["dir"]);
    let failed = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );
    assert!(matches!(failed.results[0].status, Status::Failed(_)));
    drop((plan, stand));
    (disk.tree, disk.win) = disk.scanned_again();

    let alone = disk.operate(&disk.plan(&[], &["p/dir"]), &[]);
    assert!(withheld(&alone, 0).to_string().contains("already exists"));
    untouched(&disk, true);

    let both = disk.operate(&disk.plan(&["p/dir.zip"], &["p/dir"]), &[]);
    assert_eq!(in_bin(&both), 2, "{:?}", both.results);
    assert_eq!(disk.names("p"), ["dir.zip"]);
}

#[test]
fn a_rename_that_panics_after_it_leaves_no_archive_that_can_be_removed() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|file, from, to| {
            ArchivePlatform.rename_new(file, from, to)?;
            panic!("after the rename");
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Panicked(_)), "{why}");
    untouched(&disk, false);
    assert_eq!((outcome.written, outcome.rescan.len()), (0, 0));
}

#[test]
fn a_rename_that_panics_before_it_tells_of_what_is_left() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, _, _| panic!("before the rename")),
        remove: Box::new(|_, _| Err(io::ErrorKind::PermissionDenied.into())),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("dir.zip.0.gigasift-partial"), "{why}");
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip.0.gigasift-partial"]);
}

#[test]
fn the_archive_is_the_file_that_was_written_whatever_takes_its_temporary_name() {
    let disk = folder();
    let number = |path: &Path| identity_of(&fs::File::open(path).unwrap()).unwrap();
    let written = Mutex::new(None);
    let archive = Archives {
        written: Box::new(|temporary| {
            *written.lock().unwrap() = Some(number(temporary));
            let aside = temporary.with_extension("aside");
            fs::rename(temporary, &aside)?;
            fs::copy(&aside, temporary)?;
            Ok(())
        }),
        ..Archives::default()
    };

    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    // What took the name of the archive stays where it is, and the archive is the one written.
    assert_eq!(disk.names("p"), ["dir.zip", "dir.zip.0.gigasift-partial"]);
    assert_eq!(
        *written.lock().unwrap(),
        Some(number(&disk.at("p/dir.zip")))
    );
}

#[test]
fn an_archive_somebody_else_put_there_is_not_told_as_that_of_the_operation() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, _, to| {
            fs::write(to, "of somebody else")?;
            panic!("before the rename");
        }),
        ..Archives::default()
    };

    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Panicked(_)), "{why}");
    assert_eq!(outcome.written, 0);
    assert!(disk.at("p/dir.zip").exists());
}

#[test]
fn a_partial_archive_is_named_as_people_write_its_path() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, _, _| panic!("before the rename")),
        remove: Box::new(|_, _| Err(io::ErrorKind::PermissionDenied.into())),
        ..Archives::default()
    };

    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    let Withheld::Partial { file, .. } = why else {
        panic!("{why}");
    };
    assert!(!file.to_string_lossy().starts_with(r"\\?\"), "{file:?}");
}

/// Files exchanged while the archive is made, and put back before the folder is looked at for the
/// last time, get a folder moved with an archive that does not have them all. It is not deleted
/// for good then.
#[test]
fn a_folder_whose_archive_has_other_files_than_it_stays_in_the_bin() {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let (dir, a, aside) = (disk.at("p/dir"), disk.at("p/dir/a"), disk.at("p/aside"));
    let other = disk.at("p/dir/other");
    let stand = disk.stand(&[], &[]);
    let mut opened = 0;
    *stand.opening.borrow_mut() = Some(Box::new(|path: &Path| {
        if !path.ends_with("p/dir") {
            return;
        }
        opened += 1;
        match opened {
            // Held to be zipped.
            2 => {
                fs::rename(&a, &aside).unwrap();
                fs::write(&other, "not reviewed").unwrap();
            }
            // Looked at once more, before it is moved.
            3 => {
                fs::remove_file(&other).unwrap();
                fs::rename(&aside, &a).unwrap();
            }
            _ => {}
        }
    }));
    let done = disk.operated_on(&plan, &[], &stand, &ArchivePlatform);
    drop((plan, stand));
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);
    let zipped = fs::read(dir.with_extension("zip")).unwrap();
    assert!(zipped.windows(5).any(|name| name == b"other"));

    let freed = disk.free(done);

    let bin = disk.temp.path().join("bin/0");
    assert!(bin.join("a").exists(), "{:?}", freed.results);
    assert!(bin.join("sub/b").exists(), "{:?}", freed.results);
    assert!(
        matches!(&freed.results[0].status, Status::Failed(Failure::Other(why))
            if why == "it does not hold the same as its archive"),
        "{:?}",
        freed.results
    );
}
