//! The archive of a folder: made, refused, and what is left when it goes wrong.

use super::*;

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
            if matches!(error.kind, unhoard_archive::ErrorKind::NoSpace { free: 1000, .. })),
        "{why}"
    );
    untouched(&disk, false);
    assert_eq!(outcome.written, 0);
}

#[test]
fn a_disk_that_fills_up_leaves_no_partial_archive() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, _| Err(io::ErrorKind::StorageFull.into())),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(error.kind, unhoard_archive::ErrorKind::DiskFull)),
        "{why}"
    );
    untouched(&disk, false);
}

#[test]
fn a_partial_archive_that_cannot_be_removed_is_told() {
    let disk = folder();
    let held = Mutex::new(None);
    let archive = Archives {
        rename: Box::new(|from, _| {
            // Without sharing deletion, so that it cannot be removed.
            let file = OpenOptions::new().read(true).share_mode(1).open(from)?;
            *held.lock().unwrap() = Some(file);
            Err(io::ErrorKind::StorageFull.into())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error) if error.leftover.is_some()),
        "{why}"
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip.0.unhoard-partial"]);
}

#[test]
fn a_partial_archive_left_by_a_late_refusal_is_told_too() {
    let disk = folder();
    let held = Mutex::new(None);
    let archive = Archives {
        // Refuses once the partial file is there, and keeps it from being removed.
        facts: Box::new(|_| {
            let Some(partial) = disk.names("p").into_iter().find(|name| name != "dir") else {
                return Ok(());
            };
            let partial = disk.at("p").join(partial);
            let file = OpenOptions::new().read(true).share_mode(3).open(partial)?;
            *held.lock().unwrap() = Some(file);
            Err(io::Error::new(io::ErrorKind::Unsupported, "no longer told"))
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(
        left,
        ["p/dir", "p/dir.zip.0.unhoard-partial"],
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
            if matches!(error.kind, unhoard_archive::ErrorKind::Exists(_))),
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
            if matches!(&error.kind, unhoard_archive::ErrorKind::InUse(path) if path.ends_with("a"))),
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
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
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
            if matches!(error.kind, unhoard_archive::ErrorKind::Changed(_))),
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

#[test]
fn cancelling_while_the_archive_is_made_leaves_nothing_behind() {
    let disk = Disk::new(&[("p/dir/a", "aaaa"), ("q/dir/a", "aaaa")]);
    let progress = Progress::default();
    let once = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            if !once.swap(true, Ordering::Relaxed) {
                progress.cancel();
                // For the cancellation to reach the archive.
                thread::sleep(Duration::from_millis(300));
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let plan = disk.plan(&[], &["p/dir", "q/dir"]);
    let stand = disk.stand(&[], &[]);
    let outcome = disk.operate_on(&plan, &stand, &archive, &[], &progress);

    assert!(
        matches!(outcome.results[0].status, Status::Skipped(Skip::Cancelled)),
        "{:?}",
        outcome.results
    );
    assert!(matches!(outcome.results[1].status, Status::NotReached));
    assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
    assert_eq!(disk.names("p"), ["dir"]);
    assert_eq!(outcome.written, 0);
}

#[test]
fn cancelling_once_the_archive_has_its_name_keeps_it_and_the_original() {
    let disk = folder();
    let progress = Progress::default();
    let archive = Archives {
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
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
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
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
            for name in ["p/dir.zip.0.unhoard-partial", "p/dir.zip"] {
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
    // Under its temporary name it has to stay free to be renamed, and so could be swapped
    // for another file: see below.
    let expected = [
        ("p/dir.zip", vec![]),
        ("p/dir.zip.0.unhoard-partial", vec!["removing"]),
    ];
    assert_eq!(seen, BTreeMap::from(expected));
}

#[test]
fn an_archive_swapped_for_another_while_it_is_checked_is_not_taken() {
    let disk = folder();
    let swapped = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            let partial = disk.at("p/dir.zip.0.unhoard-partial");
            if partial.exists() && !swapped.swap(true, Ordering::Relaxed) {
                let metadata = fs::metadata(&partial)?;
                fs::rename(&partial, disk.at("p/aside"))?;
                fs::write(&partial, "z".repeat(metadata.len() as usize))?;
                let other = OpenOptions::new().write(true).open(&partial)?;
                other.set_modified(metadata.modified()?)?;
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("another file took its name"), "{why}");
    assert!(disk.at("p/dir/a").exists(), "{why}");
}

#[test]
fn a_rename_that_panics_after_it_still_tells_of_the_archive() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
            panic!("after the rename");
        }),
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

#[test]
fn a_rename_that_panics_before_it_tells_of_what_is_left() {
    let disk = folder();
    let held = Mutex::new(None);
    let archive = Archives {
        rename: Box::new(|from, _| {
            // As a program that reads it would, which keeps it from being removed.
            let open = OpenOptions::new().read(true).share_mode(1).open(from)?;
            *held.lock().unwrap_or_else(PoisonError::into_inner) = Some(open);
            panic!("before the rename");
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("dir.zip.0.unhoard-partial"), "{why}");
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip.0.unhoard-partial"]);
}

#[test]
fn the_archive_is_the_file_that_was_written_whatever_takes_its_temporary_name() {
    let disk = folder();
    let archive = Archives {
        written: Box::new(|temporary| {
            let aside = temporary.with_extension("aside");
            fs::rename(temporary, &aside)?;
            fs::copy(&aside, temporary)?;
            Ok(())
        }),
        ..Archives::default()
    };

    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    assert_eq!(in_bin(&outcome), 0, "{:?}", outcome.results);
    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::ArchiveStays { why, .. } if matches!(**why, Withheld::NotHeld(_))),
        "{why}"
    );
}

#[test]
fn an_archive_somebody_else_put_there_is_not_told_as_that_of_the_operation() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, to| {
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
    let held = Mutex::new(None);
    let archive = Archives {
        rename: Box::new(|from, _| {
            let open = OpenOptions::new().read(true).share_mode(1).open(from)?;
            *held.lock().unwrap_or_else(PoisonError::into_inner) = Some(open);
            panic!("before the rename");
        }),
        ..Archives::default()
    };

    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    let Withheld::Partial { file, .. } = why else {
        panic!("{why}");
    };
    assert!(!file.to_string_lossy().starts_with(r"\\?\"), "{file:?}");
}
