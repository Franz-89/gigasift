//! The tree after an operation against that of a new scan.

use super::*;

#[test]
fn a_mixed_selection_goes_and_the_updated_tree_is_that_of_a_new_scan() {
    let mut disk = Disk::new(&[
        ("old.iso", "an image"),
        ("cache/a/1", "one"),
        ("docs/big/report", "report report report"),
        ("docs/big/build/out", "output"),
        ("copies/one", TEXT),
        ("copies/two", TEXT),
        ("stays/file", "stays"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(
        &["old.iso", "cache", "docs/big/build", "copies/two"],
        &["docs/big"],
    );
    let outcome = disk.operate(&plan, &groups);
    drop(plan);

    assert_eq!(in_bin(&outcome), 5, "{:?}", outcome.results);
    assert!(outcome.stopped.is_none());
    assert_eq!(disk.names("copies"), ["one"]);
    assert_eq!(disk.names("docs"), ["big.zip"]);
    let archive = fs::metadata(disk.at("docs/big.zip")).unwrap().len();
    assert_eq!(outcome.results[4].written, archive);
    assert_eq!(outcome.written, archive);
    let unsure: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(unsure, ["docs/big.zip"]);

    disk.tree.apply(&outcome.changes);
    let fresh = scan(&disk.temp.path().join("scan")).tree;
    assert_eq!(
        listing(&disk.tree, &outcome.rescan),
        listing(&fresh, &outcome.rescan)
    );
    assert_eq!(
        listing(&fresh, &[]).len(),
        listing(&disk.tree, &[]).len() + 1
    );

    let history = read_journal(&disk.journal()).unwrap();
    assert_eq!((history.operations.len(), history.damaged), (5, 0));
    let ended = |logged: &gigasift_actions::Logged| matches!(logged.ending, Some(Ending::InBin));
    assert!(history.operations.iter().all(ended));
}

/// The tree with the changes of the operation is that of a new scan, but for what is to be
/// read again.
fn assert_agrees(disk: &mut Disk, outcome: &Outcome<PathBuf>, unsure: &[&str]) {
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    for path in unsure {
        assert!(
            left.iter().any(|left| left == path),
            "{path} not in {left:?}"
        );
    }
    disk.tree.apply(&outcome.changes);
    let fresh = scan(&disk.temp.path().join("scan")).tree;
    assert_eq!(
        listing(&disk.tree, &outcome.rescan),
        listing(&fresh, &outcome.rescan)
    );
}

#[test]
fn what_is_refused_for_not_being_as_scanned_is_to_be_read_again() {
    for (harmed, unsure) in [("a/one", "a/one"), ("b/two", "b/two")] {
        let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
        let mut groups = disk.groups();
        groups[0].keep = disk.node("a/one");
        let plan = disk.plan(&["b/two"], &[]);
        fs::write(disk.at(harmed), "longer than it was, and by far").unwrap();
        let outcome = disk.operate(&plan, &groups);
        drop(plan);

        assert_eq!(in_bin(&outcome), 0);
        assert_agrees(&mut disk, &outcome, &[unsure]);
    }

    let (mut disk, groups) = folder_and_its_twin();
    let plan = disk.plan(&["b"], &[]);
    fs::write(disk.at("a/empty/new"), "new").unwrap();
    let outcome = disk.operate(&plan, &groups);
    drop(plan);
    assert_agrees(&mut disk, &outcome, &["a"]);

    let mut disk = folder();
    let late = disk.at("p/dir/late");
    let archive = Archives {
        rename: Box::new(|file, from, to| {
            ArchivePlatform.rename_new(file, from, to)?;
            fs::write(&late, "late")
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());
    assert_agrees(&mut disk, &outcome, &["p/dir", "p/dir.zip"]);
}

/// What is to be read again after zipping `p/dir`.
fn read_again(disk: &Disk, archive: &Archives<'_>, progress: &Progress) -> Vec<String> {
    let outcome = disk.zip_with("p/dir", archive, progress);
    assert_eq!(in_bin(&outcome), 0, "{:?}", outcome.results);
    outcome.rescan.iter().map(|path| names_of(path)).collect()
}

#[test]
fn an_archive_that_was_not_scanned_is_to_be_read() {
    let disk = folder();
    fs::write(disk.at("p/dir.zip"), "from after the scan").unwrap();

    let left = read_again(&disk, &Archives::default(), &Progress::default());

    assert_eq!(left, ["p/dir.zip"]);
}

#[test]
fn a_folder_with_something_being_written_is_to_be_read_again() {
    let disk = folder();
    let writing = OpenOptions::new()
        .write(true)
        .open(disk.at("p/dir/a"))
        .unwrap();

    let left = read_again(&disk, &Archives::default(), &Progress::default());

    assert_eq!(left, ["p/dir"]);
    drop(writing);
}

#[test]
fn a_difference_found_is_not_forgotten_when_the_operation_is_cancelled() {
    let disk = folder();
    let progress = Progress::default();
    let archive = Archives {
        rename: Box::new(|_, _, _| {
            progress.cancel();
            Err(io::Error::other("the disk went away"))
        }),
        ..Archives::default()
    };

    let left = read_again(&disk, &archive, &progress);

    assert_eq!(left, ["p/dir"]);
}

#[test]
fn an_archive_made_again_after_the_plan_moved_it_is_to_be_read() {
    let mut disk = Disk::new(&[("p/dir/a", "aaaa"), ("p/dir.zip", "from before")]);
    let plan = disk.plan(&["p/dir.zip"], &["p/dir"]);
    let there = disk.at("p/dir.zip");
    let archive = Archives {
        // Asked while the folder is surveyed, after the move of the old archive.
        facts: Box::new(|_| match there.exists() {
            true => Ok(()),
            false => fs::write(&there, "of somebody else"),
        }),
        ..Archives::default()
    };
    let stand = disk.stand(&[], &[]);

    let outcome = disk.operate_on(&plan, &stand, &archive, &[], &Progress::default());
    drop(plan);
    drop(stand);

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    assert_eq!(fs::read_to_string(&there).unwrap(), "of somebody else");
    assert_agrees(&mut disk, &outcome, &["p/dir.zip"]);
}
