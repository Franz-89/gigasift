//! Deleting for good what was moved.

use super::*;
use crate::act::{Step, forget, hooks};
use crate::reparse_point::set_reparse;

/// Why an item of the Bin was not deleted.
fn unkept(status: &Status) -> &Unkept {
    match status {
        Status::Skipped(Skip::Refused(error)) => error.downcast_ref().unwrap(),
        other => panic!("{other:?}"),
    }
}

fn delete_it(path: &Path) {
    fs::remove_file(path).unwrap();
}

/// Another file of the same size, with the same date, takes its place.
fn replace_it(path: &Path) {
    let metadata = fs::metadata(path).unwrap();
    let other = path.with_extension("other");
    fs::write(&other, "y".repeat(metadata.len() as usize)).unwrap();
    let file = OpenOptions::new().write(true).open(&other).unwrap();
    file.set_modified(metadata.modified().unwrap()).unwrap();
    drop(file);
    fs::rename(&other, path).unwrap();
}

fn move_it(path: &Path) {
    fs::rename(path, path.with_extension("moved")).unwrap();
}

fn make_it_a_folder(path: &Path) {
    fs::remove_file(path).unwrap();
    fs::create_dir(path).unwrap();
}

type Harm = (&'static str, fn(&Path), fn(&Altered) -> bool);

const HARMS: [Harm; 5] = [
    ("turned into a folder", make_it_a_folder, |why| {
        matches!(why, Altered::Changed)
    }),
    ("deleted", delete_it, |why| matches!(why, Altered::Missing)),
    ("replaced", replace_it, |why| {
        matches!(why, Altered::Changed)
    }),
    ("rewritten", rewrite, |why| matches!(why, Altered::Changed)),
    ("moved", move_it, |why| matches!(why, Altered::Missing)),
];

#[test]
fn what_was_moved_is_freed_while_what_stands_for_it_is_there() {
    let disk = Disk::new(&[
        ("old", "old"),
        ("p/dir/a", "aaaa"),
        ("copies/one", TEXT),
        ("copies/two", TEXT),
        ("copies/more", "more"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["old", "copies/two"], &["p/dir"]);
    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(&done.outcome), 3, "{:?}", done.outcome.results);

    let freed = disk.free(done);

    assert_eq!(deleted(&freed), 3, "{:?}", freed.results);
    assert!(freed.left.outcome().bin.items().is_empty());
    assert_eq!(
        fs::read_dir(disk.temp.path().join("bin")).unwrap().count(),
        0
    );
    let history = read_journal(&disk.journal()).unwrap();
    let from_bin = history.operations.iter();
    let from_bin = from_bin.filter(|logged| matches!(logged.action, Action::DeleteFromBin));
    assert_eq!(from_bin.count(), 3);
}

#[test]
fn nothing_is_freed_once_its_archive_is_not_as_it_was_made() {
    for (name, harm, expected) in HARMS {
        let Moved { disk, done, stands } = zipped();
        harm(&stands);

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(why, Unkept::Archive { why, .. } if expected(why)),
            "{name}: {why:?}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1, "{name}");
        assert!(disk.temp.path().join("bin/0/a").exists(), "{name}");
    }
}

#[test]
fn nothing_is_freed_once_the_copy_that_stayed_is_not_as_it_was_read() {
    for (name, harm, expected) in HARMS {
        let Moved { disk, done, stands } = deduplicated();
        harm(&stands);

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(why, Unkept::Copy { why, .. } if expected(why)),
            "{name}: {why:?}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1, "{name}");
        assert!(disk.temp.path().join("bin/0").exists(), "{name}");
    }
}

#[test]
fn an_item_stays_in_the_bin_while_what_stands_for_it_is_being_written() {
    for Moved { disk, done, stands } in [zipped(), deduplicated()] {
        let writer = OpenOptions::new().append(true).open(&stands).unwrap();
        let freed = disk.free(done);
        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(
                why,
                Unkept::Archive {
                    why: Altered::InUse,
                    ..
                } | Unkept::Copy {
                    why: Altered::InUse,
                    ..
                }
            ),
            "{why:?}"
        );
        drop(writer);

        // Nothing about it has changed, so it can be tried again.
        let freed = disk.free(freed.left);
        assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    }
}

#[test]
fn an_item_stays_in_the_bin_without_a_clear_answer() {
    for Moved { disk, done, stands } in [zipped(), deduplicated()] {
        let closed = Closed::to(stands, "(RD)");

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(
                why,
                Unkept::Archive {
                    why: Altered::Unreadable(_),
                    ..
                } | Unkept::Copy {
                    why: Altered::Unreadable(_),
                    ..
                }
            ),
            "{why:?}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1);
        drop(closed);
    }
}

#[test]
fn a_copy_that_stands_for_two_items_is_looked_at_before_each() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let groups = disk.groups();
    let names = ["a/one", "b/two", "c/three"];
    let keep = names
        .iter()
        .find(|path| disk.node(path) == groups[0].keep)
        .unwrap();
    let chosen: Vec<&str> = names.iter().copied().filter(|path| path != keep).collect();
    let plan = disk.plan(&chosen, &[]);
    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(&done.outcome), 2, "{:?}", done.outcome.results);

    let stand = disk.stand(&[], &[]);
    let kept_file = disk.at(keep);
    // What holds the copy for the first has been let go by then.
    *stand.reopening.borrow_mut() = Some(Box::new(move || delete_it(&kept_file)));
    let freed = disk.free_on(done, &stand);

    assert!(matches!(freed.results[0].status, Status::Deleted));
    let why = unkept(&freed.results[1].status);
    assert!(
        matches!(
            why,
            Unkept::Copy {
                why: Altered::Missing,
                ..
            }
        ),
        "{why:?}"
    );
}

#[test]
fn a_copy_that_went_in_a_later_operation_no_longer_stands() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("a/one");
    let plan = disk.plan(&["b/two"], &[]);
    let first = disk.operated(&plan, &groups);
    // The same stand-in would number what it moves from zero again.
    fs::rename(
        disk.temp.path().join("bin"),
        disk.temp.path().join("first-bin"),
    )
    .unwrap();
    fs::create_dir(disk.temp.path().join("bin")).unwrap();
    groups[0].keep = disk.node("c/three");
    let plan = disk.plan(&["a/one"], &[]);
    let second = disk.operated(&plan, &groups);
    assert_eq!(in_bin(&first.outcome) + in_bin(&second.outcome), 2);

    let freed = disk.free(second);
    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    let freed = disk.free(first);

    let why = unkept(&freed.results[0].status);
    assert!(
        matches!(
            why,
            Unkept::Copy {
                why: Altered::Missing,
                ..
            }
        ),
        "{why:?}"
    );
}

#[test]
fn every_file_of_a_folder_that_stayed_is_looked_at() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/sub/y", "second file"),
        ("b/x", TEXT),
        ("b/sub/y", "second file"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["b"], &[]);
    let done = disk.operated(&plan, &groups);
    rewrite(&disk.at("a/sub/y"));

    let freed = disk.free(done);

    let why = unkept(&freed.results[0].status);
    assert!(
        matches!(why, Unkept::Copy { path, why: Altered::Changed } if path.ends_with("y")),
        "{why:?}"
    );
}

#[test]
fn the_archive_of_an_item_can_be_asked_of_what_is_kept() {
    let Moved { disk, done, stands } = zipped();
    let item = disk.tree.path(disk.node("p/dir"));
    assert_eq!(done.archive(&item), Some(stands.clone()));
    let moved = done.outcome.bin.items()[0].path();
    assert_eq!(done.archive(moved), Some(stands));

    // Also when the original stayed.
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &["dir"]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let done = operate_with(&plan, &parts, &[], &disk.data(), &Progress::default()).unwrap();
    let item = disk.tree.path(disk.node("p/dir"));
    assert_eq!(done.archive(&item), Some(disk.at("p/dir.zip")));

    // Also when the check that followed the archive refused.
    let disk = folder();
    let late = disk.at("p/dir/late");
    let archive = Archives {
        rename: Box::new(|file, from, to| {
            ArchivePlatform.rename_new(file, from, to)?;
            fs::write(&late, "late")
        }),
        ..Archives::default()
    };
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &archive,
    };
    let done = operate_with(&plan, &parts, &[], &disk.data(), &Progress::default()).unwrap();
    let item = disk.tree.path(disk.node("p/dir"));
    assert_eq!(done.archive(&item), Some(disk.at("p/dir.zip")));

    let Moved { disk, done, .. } = deduplicated();
    assert_eq!(done.archive(&disk.tree.path(disk.node("b/two"))), None);
}

#[test]
fn the_copy_of_each_group_is_kept_for_a_duplicate_in_two() {
    for gone in ["a/one", "c/three"] {
        let disk = Disk::new(&[
            ("a/one", TEXT),
            ("b/two", TEXT),
            ("b/more", "more"),
            ("c/three", TEXT),
            ("c/other", "other"),
        ]);
        let found = disk.groups().remove(0);
        let [one, two, three] = ["a/one", "b/two", "c/three"].map(|path| disk.node(path));
        let mut groups = [(one, two), (three, two)].map(|(keep, chosen)| Group {
            members: vec![keep, chosen],
            keep,
            ..found.clone()
        });
        disk.as_found(&mut groups);
        let plan = disk.plan(&["b/two"], &[]);
        let done = disk.operated(&plan, &groups);
        delete_it(&disk.at(gone));

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(why, Unkept::Copy { path, .. } if path == &disk.at(gone)),
            "{why:?}"
        );
    }
}

#[test]
fn every_reason_can_be_told() {
    let io = || io::Error::other("no");
    let zip = gigasift_archive::Error {
        kind: gigasift_archive::ErrorKind::DiskFull,
        leftover: None,
    };
    let told = [
        (Withheld::NoCopyStays, "no other copy of it would stay"),
        (
            Withheld::Copy(Mismatch::Changed),
            "this copy is not the same as when the duplicates were found",
        ),
        (
            Withheld::Kept(Mismatch::Missing),
            "the copy that would stay is missing",
        ),
        (
            Withheld::Copy(Mismatch::Io(io())),
            "this copy cannot be read: no",
        ),
        (
            Withheld::Copy(Mismatch::ExtraData),
            "this copy holds data that the comparison does not cover",
        ),
        (
            Withheld::Kept(Mismatch::Listing),
            "the copy that would stay does not hold the same names as when it was scanned",
        ),
        (
            Withheld::Group(gigasift_dupes::VerifyError::KeepNotMember),
            "its group of duplicates does not fit: KeepNotMember",
        ),
        (
            Withheld::Folder(Failure::Other("gone".to_owned())),
            "the folder cannot be opened: gone",
        ),
        (
            Withheld::Folder(Failure::InUse),
            "the folder cannot be opened: another program uses it",
        ),
        (
            Withheld::Unverifiable("on a share".to_owned()),
            "on a share",
        ),
        (Withheld::Zip(zip), "the disk is full"),
        (Withheld::Panicked("oh".to_owned()), "the check failed: oh"),
        (
            Withheld::ArchiveStays {
                archive: PathBuf::from("a.zip"),
                why: Box::new(Withheld::NoCopyStays),
            },
            "the archive a.zip was made and stays, and the original was not moved: \
             no other copy of it would stay",
        ),
    ];
    for (why, text) in told {
        assert_eq!(why.to_string(), text);
    }
    let path = PathBuf::from("a.zip");
    let told = [
        (Unkept::Unknown, "nothing is known to stand for it"),
        (
            Unkept::Archive {
                path: path.clone(),
                why: Altered::Missing,
            },
            "the archive a.zip is missing",
        ),
        (
            Unkept::Archive {
                path: path.clone(),
                why: Altered::Changed,
            },
            "the archive a.zip is not as it was",
        ),
        (
            Unkept::Copy {
                path: path.clone(),
                why: Altered::InUse,
            },
            "the copy that stayed a.zip is in use",
        ),
        (
            Unkept::Copy {
                path,
                why: Altered::Unreadable("denied".to_owned()),
            },
            "the copy that stayed a.zip cannot be checked: denied",
        ),
    ];
    for (why, text) in told {
        assert_eq!(why.to_string(), text);
    }
}

#[test]
fn what_is_in_the_bin_can_be_freed_later_when_the_journal_fails() {
    let Moved { disk, done, .. } = zipped();
    fs::remove_file(disk.journal()).unwrap();
    fs::create_dir(disk.journal()).unwrap();

    let freed = disk.free(done);

    assert!(matches!(freed.results[0].status, Status::NotReached));
    assert!(matches!(freed.stopped, Some(Stop::Ledger { .. })));
    fs::remove_dir(disk.journal()).unwrap();
    let freed = disk.free(freed.left);
    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
}

#[test]
fn each_operation_frees_only_what_it_moved() {
    let disk = Disk::new(&[("a", TEXT), ("b", TEXT)]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("b");
    let first = disk.operated(&disk.plan(&["a"], &[]), &groups);
    fs::write(disk.at("a"), "something else").unwrap();
    let again = scan(&disk.temp.path().join("scan"));
    let win = WinPlatform::new(
        &disk.temp.path().join("scan"),
        &again.tree,
        again.meta.volume_id,
        again.method,
    )
    .unwrap();
    let later = Disk {
        temp: disk.temp,
        tree: again.tree,
        win,
    };
    let stand = later.stand(&[], &[]);
    // Its numbers go on after those of the first.
    stand.moves.set(1);
    let source = DupeSource::new(&later.win, &later.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let plan = later.plan(&["a"], &[]);
    let second = operate_with(&plan, &parts, &[], &later.data(), &Progress::default()).unwrap();
    assert_eq!(in_bin(&second.outcome), 1, "{:?}", second.outcome.results);
    fs::remove_file(later.at("b")).unwrap();

    // The first needs `b`; the second needs nothing, and takes only its own.
    let freed = later.free(first);
    assert_eq!(deleted(&freed), 0, "{:?}", freed.results);
    let freed = later.free(second);
    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    assert!(later.temp.path().join("bin/0").exists());
}

#[test]
fn a_folder_that_stayed_must_have_its_folders_when_its_twin_is_freed() {
    for (name, harm) in FOLDER_HARMS {
        let (disk, groups) = folder_and_its_twin();
        let done = disk.operated(&disk.plan(&["b"], &[]), &groups);
        assert_eq!(
            in_bin(&done.outcome),
            1,
            "{name}: {:?}",
            done.outcome.results
        );
        harm(&disk.at("a"));

        let freed = disk.free(done);

        assert_eq!(deleted(&freed), 0, "{name}");
        assert!(disk.temp.path().join("bin/0/data").exists(), "{name}");
    }
}

/// Also of a file with a name in two items, whose space goes with the last of them.
#[test]
fn what_is_left_tells_the_space_that_is_still_in_the_bin() {
    let long = "z".repeat(5000);
    let mut disk = Disk::new(&[("one", &long), ("two", &long), ("p/a", &long), ("q/b", "b")]);
    fs::hard_link(disk.at("p/a"), disk.at("q/a")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    let plan = disk.plan(&["one", "two", "p", "q"], &[]);
    let done = disk.operated(&plan, &[]);
    let space = |path| {
        plan.items()
            .iter()
            .find(|item| item.node == disk.node(path))
            .unwrap()
            .space
    };
    let [shared] = plan.shared() else {
        panic!("{:?}", plan.shared());
    };
    let folders = space("p") + space("q") + shared.allocated;
    assert!(shared.allocated > 0 && space("one") > 0);
    assert_eq!(done.outcome().in_bin, space("one") + space("two") + folders);
    let in_use = |number: usize| {
        let items = done.outcome().bin.items();
        fs::File::open(items[number].receipt().unwrap()).unwrap()
    };
    let place = |path| {
        plan.items()
            .iter()
            .position(|item| item.node == disk.node(path))
            .unwrap()
    };
    let two = in_use(place("two"));

    let freed = disk.free(done);

    assert_eq!(freed.freed, space("one") + folders, "{:?}", freed.results);
    assert_eq!(freed.left.outcome().in_bin, space("two"));
    let freed = disk.free(freed.left);
    assert_eq!(
        (freed.freed, freed.left.outcome().in_bin),
        (0, space("two"))
    );
    drop(two);
    let freed = disk.free(freed.left);
    assert_eq!(
        (freed.freed, freed.left.outcome().in_bin),
        (space("two"), 0)
    );
    let freed = disk.free(freed.left);
    assert_eq!((freed.results.len(), freed.left.outcome().in_bin), (0, 0));
}

/// Writes a stream beside the content of a file or folder, and puts the date of a file back.
fn add_stream(path: &Path, name: &str) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    let mut stream = path.as_os_str().to_os_string();
    stream.push(name);
    fs::write(PathBuf::from(stream), "kept nowhere else").unwrap();
    if path.is_file() {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }
}

/// [`zipped_and_changed`], by a stream.
fn zipped_and_added_to(path: &str, stream: &'static str) -> (Disk, Operated<PathBuf>) {
    zipped_and_changed(path, move |added| add_stream(added, stream))
}

/// `p/dir` zipped, and what is at the path changed once its archive was made.
fn zipped_and_changed(path: &str, change: impl Fn(&Path)) -> (Disk, Operated<PathBuf>) {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &[]);
    let added = disk.at(path);
    *stand.moving.borrow_mut() = Some(Box::new(move || change(&added)));
    let done = disk.operated_on(&plan, &[], &stand, &ArchivePlatform);
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);
    drop((plan, stand));
    (disk, done)
}

#[test]
fn a_folder_with_a_stream_that_its_archive_does_not_have_stays_in_the_bin_whole() {
    for path in ["p/dir", "p/dir/a", "p/dir/sub", "p/dir/sub/b"] {
        let (disk, done) = zipped_and_added_to(path, ":notes");

        let freed = disk.free(done);

        let bin = disk.temp.path().join("bin/0");
        assert!(
            bin.join("a").exists() && bin.join("sub/b").exists(),
            "{path}"
        );
        match &freed.results[0].status {
            Status::Failed(Failure::Other(why)) => {
                assert!(why.contains("archive"), "{path}: {why}");
            }
            other => panic!("{path}: {other:?}"),
        }
        assert_eq!(freed.left.outcome().bin.items().len(), 1);
    }
    // The survey passes over this one too.
    let (disk, done) = zipped_and_added_to("p/dir/sub/b", ":Zone.Identifier");
    let freed = disk.free(done);
    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
}

/// One that is no link: the file is listed as any other, and the point may be all there is to it.
#[test]
fn a_folder_with_a_reparse_point_that_its_archive_does_not_have_stays_in_the_bin_whole() {
    for path in ["p/dir/a", "p/dir/sub/b"] {
        let (disk, done) = zipped_and_changed(path, |file| set_reparse(file, 0x42));

        let freed = disk.free(done);

        let bin = disk.temp.path().join("bin/0");
        for file in ["a", "sub/b"] {
            assert!(fs::symlink_metadata(bin.join(file)).is_ok(), "{path}");
        }
        match &freed.results[0].status {
            Status::Failed(Failure::Other(why)) => {
                assert!(why.contains("has a reparse point"), "{path}: {why}");
            }
            other => panic!("{path}: {other:?}"),
        }
        assert_eq!(freed.left.outcome().bin.items().len(), 1);
    }
}

#[test]
fn what_gets_a_reparse_point_at_the_last_moment_stays_and_is_told() {
    let Moved { disk, done, .. } = zipped();
    let file = disk.temp.path().join("bin/0/sub/b");
    let changed = file.clone();
    let stand = disk.stand(&[], &[]);
    *stand.deleting.borrow_mut() = Some(Box::new(move || {
        hooks::at(Step::EntryListed, move || set_reparse(&changed, 0x42));
    }));

    let freed = disk.free_on(done, &stand);

    assert!(!forget(Step::EntryListed));
    assert!(fs::symlink_metadata(&file).is_ok(), "{:?}", freed.results);
    let status = &freed.results[0].status;
    assert!(matches!(status, Status::Partial { left: 3 }), "{status:?}");
    let [(item, why)] = &freed.lacking[..] else {
        panic!("{:?}", freed.lacking);
    };
    assert_eq!(names_of(item), "p/dir");
    assert!(why.starts_with("b has a reparse point"), "{why}");
}

/// While the folder is deleted, once it was found to have none.
#[test]
fn what_gets_a_stream_at_the_last_moment_stays_and_is_told() {
    for (path, left) in [("sub/b", 3), ("sub", 2), ("", 1)] {
        let Moved { disk, done, .. } = zipped();
        let bin = disk.temp.path().join("bin/0");
        let added = bin.join(path);
        let stand = disk.stand(&[], &[]);
        *stand.deleting.borrow_mut() = Some(Box::new(move || {
            hooks::at(Step::EntryListed, move || {
                let added = added.to_str().unwrap().trim_end_matches(['/', '\\']);
                add_stream(Path::new(added), ":notes");
            });
        }));

        let freed = disk.free_on(done, &stand);

        assert!(!forget(Step::EntryListed));
        assert!(!bin.join("a").exists(), "{path}");
        assert!(bin.join(path).exists(), "{path}: {:?}", freed.results);
        let status = &freed.results[0].status;
        assert!(
            matches!(status, Status::Partial { left: found } if *found == left),
            "{status:?}"
        );
        let [(item, why)] = &freed.lacking[..] else {
            panic!("{path}: {:?}", freed.lacking);
        };
        assert_eq!(names_of(item), "p/dir");
        let name = match path {
            // Its name in the Bin is one that nobody knows.
            "" => "the folder itself",
            path => path.rsplit('/').next().unwrap(),
        };
        assert!(why.starts_with(&format!("{name} has a stream")), "{why}");
    }
}

#[test]
fn a_log_that_may_lack_its_end_is_told_if_nothing_else_stopped_the_run() {
    let ran = || vec![Status::Deleted, Status::NotReached];
    let after_run = |mut stopped, finished: io::Result<()>, statuses: Vec<Status>| {
        kept::tell_of_the_log(&mut stopped, finished, &statuses);
        match stopped {
            Some(Stop::Ledger { error, unrecorded }) => format!("{error} {unrecorded}"),
            other => format!("{other:?}"),
        }
    };
    let after = |stopped, finished| after_run(stopped, finished, ran());
    let failed = || Err(io::Error::other("late"));
    let before = || {
        Some(Stop::Ledger {
            error: io::Error::other("before"),
            unrecorded: false,
        })
    };
    assert_eq!(after(None, Ok(())), "None");
    assert_eq!(after(None, failed()), "late true");
    assert_eq!(after(Some(Stop::Cancelled), Ok(())), "Some(Cancelled)");
    assert_eq!(after(Some(Stop::Cancelled), failed()), "Some(Cancelled)");
    assert_eq!(after(before(), failed()), "before false");
    // Nothing was begun, so nothing can be missing.
    for statuses in [vec![], vec![Status::NotReached]] {
        assert_eq!(after_run(None, failed(), statuses), "late false");
    }
}

#[test]
fn nothing_that_needs_standing_for_is_freed_where_no_change_can_be_ruled_out() {
    for Moved { disk, done, .. } in [zipped(), deduplicated()] {
        let without = kept::fault::no_change_time();

        let freed = disk.free(done);

        drop(without);
        let why = unkept(&freed.results[0].status);
        assert!(
            why.to_string().contains("keeps no time of the last change"),
            "{why}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1);
    }
}
