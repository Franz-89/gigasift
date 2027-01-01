//! Items that are no duplicates themselves, but hold one or lie in one: a copy that stays has to
//! be on the disk right before each goes, whatever the tree says.

use std::os::windows::fs::OpenOptionsExt;
use std::time::SystemTime;

use gigasift_core::change::{OwnedLink, OwnedRecord};

use super::forgood::{carry_out, delete, lost, place_of, review, review_of, set_aside, with};
use super::*;

/// Folders, none of them a duplicate, that hold a copy of one file each. The last copy is the
/// suggested one.
pub(super) fn holders(folders: &[&str]) -> (Disk, Vec<Group>) {
    let mut files = Vec::new();
    for folder in folders {
        files.push((format!("{folder}/dir/x"), TEXT.to_owned()));
        files.push((format!("{folder}/dir/own"), format!("only in {folder}")));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    let disk = Disk::new(&files);
    let mut groups = disk.groups();
    assert_eq!(groups.len(), 1);
    groups[0].keep = disk.node(&format!("{}/dir/x", folders.last().unwrap()));
    (disk, groups)
}

/// That the item was left because no copy of what it takes was found.
#[track_caller]
pub(super) fn no_copy_found<R>(outcome: &Outcome<R>, index: usize) {
    let why = withheld(outcome, index).to_string();
    assert!(why.contains("no longer there"), "{why}");
}

pub(super) fn rescanned(rescan: &[Vec<Vec<u8>>]) -> Vec<String> {
    let mut paths: Vec<String> = rescan.iter().map(|path| names_of(path)).collect();
    paths.sort();
    paths
}

#[test]
fn two_operations_with_a_review_each_do_not_take_both_copies() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let one = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
    let two = set_aside(&mut disk, &groups, &["q/dir"], &["dir"]);
    let (p, q) = (review(&disk, &one), review(&disk, &two));
    assert!(lost(&p).is_empty() && lost(&q).is_empty());
    let progress = Progress::default();

    let first = delete(&disk, p, with(&disk, &progress)).unwrap();
    let second = delete(&disk, q, with(&disk, &progress)).unwrap();

    assert!(matches!(first.results[0].status, Status::Deleted));
    assert!(disk.at("q/dir/x").exists(), "{:?}", second.results);
    no_copy_found(&second, 0);
    assert_eq!(rescanned(&second.rescan), ["p/dir/x", "q/dir"]);
}

#[test]
fn a_review_of_a_tree_that_was_not_updated_does_not_take_the_last_copy() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let one = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
    let two = set_aside(&mut disk, &groups, &["q/dir"], &["dir"]);
    let progress = Progress::default();
    let first = delete(&disk, review(&disk, &one), with(&disk, &progress)).unwrap();
    assert!(matches!(first.results[0].status, Status::Deleted));

    let q = review(&disk, &two);
    assert!(lost(&q).is_empty(), "the tree still has the other one");
    let second = delete(&disk, q, with(&disk, &progress)).unwrap();

    assert!(disk.at("q/dir/x").exists(), "{:?}", second.results);
    no_copy_found(&second, 0);
}

#[test]
fn an_operation_between_the_review_and_the_deletion_leaves_one_copy() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let one = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
    let p = review(&disk, &one);
    let two = carry_out(&disk, &groups, &["q/dir"], &disk.stand(&[], &[]));
    assert_eq!(in_bin(two.outcome()), 1);
    let progress = Progress::default();

    let done = delete(&disk, p, with(&disk, &progress)).unwrap();
    let freed = disk.free(two);

    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    assert!(disk.at("p/dir/x").exists(), "{:?}", done.results);
    no_copy_found(&done, 0);
}

#[test]
fn of_two_reviews_of_one_operation_the_second_leaves_the_last_copy() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let first = set_aside(&mut disk, &groups, &["p/dir", "q/dir"], &["dir"]);
    let one = |path| review_of(&disk, &first, &[place_of(&first, path)]).unwrap();
    let (p, q) = (one("p/dir"), one("q/dir"));
    assert!(lost(&p).is_empty() && lost(&q).is_empty());
    let progress = Progress::default();

    let done = delete(&disk, p, with(&disk, &progress)).unwrap();
    assert!(matches!(done.results[0].status, Status::Deleted));
    let done = delete(&disk, q, with(&disk, &progress)).unwrap();

    assert!(disk.at("q/dir/x").exists(), "{:?}", done.results);
    no_copy_found(&done, 0);
}

/// Told that no copy stays, and carried out all the same.
#[test]
fn what_was_told_as_lost_goes_without_a_look() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let first = set_aside(&mut disk, &groups, &["p/dir", "q/dir"], &["dir"]);
    let both = review(&disk, &first);
    assert_eq!(lost(&both), [["p/dir", "q/dir"]]);
    let progress = Progress::default();

    let done = delete(&disk, both, with(&disk, &progress)).unwrap();

    assert!(!disk.at("p/dir").exists() && !disk.at("q/dir").exists());
    assert!(done.rescan.is_empty());

    let (disk, groups) = holders(&["p", "q"]);
    let plan = disk.plan(&["p/dir", "q/dir"], &[]);
    assert_eq!(left_without_copy(&disk.win, &plan, &groups).unwrap(), [0]);
    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);
    assert_eq!(deleted(&disk.free(done)), 2);
}

/// Another file with the size and the date of the one at the path takes its place.
fn replace(path: &Path) {
    let before = fs::metadata(path).unwrap();
    let other = path.with_extension("other");
    fs::write(&other, "y".repeat(before.len() as usize)).unwrap();
    let file = OpenOptions::new().write(true).open(&other).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
    drop(file);
    fs::rename(&other, path).unwrap();
}

/// Other bytes of the same length, with a date of their own.
fn write_later(path: &Path) {
    let length = fs::metadata(path).unwrap().len() as usize;
    fs::write(path, "x".repeat(length)).unwrap();
    let file = OpenOptions::new().write(true).open(path).unwrap();
    let date = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    file.set_modified(date).unwrap();
}

const HARMS: [Harm; 5] = [
    ("removed", |path| fs::remove_file(path).unwrap()),
    ("renamed", |path| {
        fs::rename(path, path.with_extension("away")).unwrap();
    }),
    ("its folder renamed", |path| {
        let folder = path.parent().unwrap();
        fs::rename(folder, folder.with_extension("away")).unwrap();
    }),
    ("replaced", replace),
    ("rewritten", write_later),
];

#[test]
fn an_item_stays_once_the_copy_that_was_to_stay_is_not_as_reviewed() {
    for (name, harm) in HARMS {
        let (disk, groups) = holders(&["p", "q"]);
        let plan = disk.plan(&["p/dir"], &[]);
        harm(&disk.at("q/dir/x"));
        let outcome = disk.operate(&plan, &groups);
        assert!(disk.at("p/dir/x").exists(), "{name}: {outcome:?}");
        no_copy_found(&outcome, 0);
        assert_eq!(rescanned(&outcome.rescan), ["p/dir", "q/dir/x"], "{name}");

        let (mut disk, groups) = holders(&["p", "q"]);
        let first = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
        let plan = review(&disk, &first);
        harm(&disk.at("q/dir/x"));
        let progress = Progress::default();
        let outcome = delete(&disk, plan, with(&disk, &progress)).unwrap();
        assert!(disk.at("p/dir/x").exists(), "{name}: {outcome:?}");
        no_copy_found(&outcome, 0);
        assert_eq!(rescanned(&outcome.rescan), ["p/dir", "q/dir/x"], "{name}");
    }
}

/// `p` holds a folder that is `q/two` once more, and something of its own.
pub(super) fn holder_of_a_folder() -> (Disk, Vec<Group>) {
    let mut disk = Disk::new(&[("p/own", "own"), ("p/one/data", TEXT), ("q/two/data", TEXT)]);
    for folder in ["p/one/empty", "q/two/empty"] {
        fs::create_dir(disk.at(folder)).unwrap();
    }
    (disk.tree, disk.win) = disk.scanned_again();
    let groups = disk.groups();
    assert_eq!(groups.len(), 1, "{groups:?}");
    let twin = disk.node("q/two");
    assert!(groups[0].members.contains(&twin) || groups[0].members.contains(&disk.node("q")));
    (disk, groups)
}

#[test]
fn a_folder_that_was_to_stay_must_have_every_entry_and_no_more() {
    for (name, harm) in FOLDER_HARMS {
        let (disk, groups) = holder_of_a_folder();
        let plan = disk.plan(&["p"], &[]);
        harm(&disk.at("q/two"));
        let outcome = disk.operate(&plan, &groups);
        assert!(disk.at("p/own").exists(), "{name}: {outcome:?}");
        no_copy_found(&outcome, 0);

        let (mut disk, groups) = holder_of_a_folder();
        let first = set_aside(&mut disk, &groups, &["p"], &["p"]);
        let plan = review(&disk, &first);
        assert!(lost(&plan).is_empty(), "{name}");
        harm(&disk.at("q/two"));
        let progress = Progress::default();
        let outcome = delete(&disk, plan, with(&disk, &progress)).unwrap();
        assert!(disk.at("p/own").exists(), "{name}: {outcome:?}");
        no_copy_found(&outcome, 0);
        assert_eq!(rescanned(&outcome.rescan), ["p", "q/two"], "{name}");
    }
}

#[test]
fn another_copy_stands_in_for_the_suggested_one() {
    let (disk, groups) = holders(&["p", "q", "r"]);
    let plan = disk.plan(&["p/dir"], &[]);
    fs::remove_file(disk.at("r/dir/x")).unwrap();
    let outcome = disk.operate(&plan, &groups);
    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    assert!(disk.at("q/dir/x").exists());
    assert_eq!(rescanned(&outcome.rescan), ["r/dir/x"]);

    let (mut disk, groups) = holders(&["p", "q", "r"]);
    let first = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
    let plan = review(&disk, &first);
    fs::remove_file(disk.at("r/dir/x")).unwrap();
    let progress = Progress::default();
    let outcome = delete(&disk, plan, with(&disk, &progress)).unwrap();
    assert!(matches!(outcome.results[0].status, Status::Deleted));
    assert!(disk.at("q/dir/x").exists());
    assert_eq!(rescanned(&outcome.rescan), ["r/dir/x"]);
}

#[test]
fn a_copy_taken_back_out_of_the_bin_stays_again() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let first = set_aside(&mut disk, &groups, &["p/dir", "q/dir"], &["q/dir"]);
    assert_eq!(lost(&review(&disk, &first)), [["q/dir"]]);
    fs::rename(disk.temp.path().join("bin/0"), disk.at("p/dir")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();

    let plan = review(&disk, &first);
    assert!(lost(&plan).is_empty(), "{:?}", lost(&plan));
    let progress = Progress::default();
    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(
        matches!(done.results[0].status, Status::Deleted),
        "{done:?}"
    );
    assert!(disk.at("p/dir/x").exists() && !disk.at("q/dir").exists());
}

/// The folder that a deletion could not take is taken again, and what is in it cannot be known
/// for what was noted any more.
#[test]
fn a_folder_that_a_deletion_left_still_takes_from_the_group_inside_it() {
    let files = [("a/one", TEXT), ("b/dir/two", TEXT), ("b/dir/own", "own")];
    let mut disk = Disk::new(&files);
    disk.win.forget_lasting();
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["b/dir"], &["dir"]);
    let progress = Progress::default();
    let folder = disk.at("b/dir");
    let held = Cell::new(None);
    let given = with(&disk, &progress);
    *given.stand.deleting.borrow_mut() = Some(Box::new(|| {
        let mut open = OpenOptions::new();
        // A folder opened so that nobody can remove it.
        let open = open.read(true).share_mode(1).custom_flags(0x0200_0000);
        held.set(Some(open.open(&folder).unwrap()));
    }));
    let done = delete(&disk, review(&disk, &first), given).unwrap();
    drop(held.take());
    assert!(
        matches!(done.results[0].status, Status::Failed(_)),
        "{:?}",
        done.results
    );
    assert!(disk.at("b/dir/two").exists());
    fs::hard_link(disk.at("b/dir/two"), disk.at("0")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    disk.win.forget_lasting();

    let plan = review(&disk, &first);

    assert_eq!(plan.plan().items().len(), 1);
    assert_eq!(lost(&plan), [["b/dir"]]);
}

/// A folder that is `q/two` once more, out of which items are chosen one by one.
#[test]
fn an_item_inside_a_duplicate_folder_needs_its_like_in_the_other() {
    // What is not the like of the item does not matter.
    for (harmed, goes) in [("q/two/f", false), ("q/two/sub/g", true)] {
        let mut disk = Disk::new(&[
            ("p/one/f", TEXT),
            ("p/one/sub/g", "another file"),
            ("p/own", "own"),
            ("q/two/f", TEXT),
            ("q/two/sub/g", "another file"),
        ]);
        let groups = disk.groups();
        assert_eq!(groups.len(), 1);
        let first = set_aside(&mut disk, &groups, &["p/one/f"], &["f"]);
        let plan = review(&disk, &first);
        fs::remove_file(disk.at(harmed)).unwrap();
        let progress = Progress::default();

        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

        assert_eq!(!disk.at("p/one/f").exists(), goes, "{harmed}: {done:?}");
        if !goes {
            no_copy_found(&done, 0);
            assert_eq!(rescanned(&done.rescan), ["p/one/f", "q/two/f"]);
        }
    }
}

/// How often each path is opened while `chosen` go to the Bin.
pub(super) fn opened(disk: &Disk, groups: &[Group], chosen: &[&str]) -> BTreeMap<String, usize> {
    let opened = RefCell::new(BTreeMap::new());
    let root = disk.temp.path().join("scan");
    let stand = disk.stand(&[], &[]);
    *stand.opening.borrow_mut() = Some(Box::new(|path| {
        let below = path.strip_prefix(&root).unwrap().to_str().unwrap();
        let below = below.replace('\\', "/");
        *opened.borrow_mut().entry(below).or_default() += 1;
    }));
    let done = carry_out(disk, groups, chosen, &stand);
    let outcome = done.outcome();
    assert_eq!(in_bin(outcome), chosen.len(), "{:?}", outcome.results);
    drop(stand);
    opened.into_inner()
}

#[test]
fn a_folder_with_many_duplicates_looks_once_per_group() {
    const FILES: usize = 30;
    let mut files = vec![("p/own".to_owned(), "own".to_owned())];
    for number in 0..FILES {
        let content = format!("the content of number {number}");
        files.push((format!("p/{number}"), content.clone()));
        files.push((format!("q/{number}"), content.clone()));
        files.push((format!("r/{number}/copy"), content));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    let disk = Disk::new(&files);
    let groups = disk.groups();
    assert_eq!(groups.len(), FILES);

    let opened = opened(&disk, &groups, &["p"]);

    let copies = opened.iter().filter(|(path, _)| *path != "p");
    assert_eq!(copies.map(|(_, times)| times).sum::<usize>(), FILES);
    assert!(opened.values().all(|&times| times == 1), "{opened:?}");
}

/// Each item out of a folder looks at its like alone, not at the whole of the other folder.
#[test]
fn many_items_out_of_a_duplicate_folder_look_at_one_entry_each() {
    const FILES: usize = 30;
    let mut files = vec![("p/own".to_owned(), "own".to_owned())];
    for number in 0..FILES {
        for folder in ["p/one", "q/two"] {
            files.push((format!("{folder}/{number}"), format!("content {number}")));
        }
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    let disk = Disk::new(&files);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    let chosen: Vec<String> = (0..FILES).map(|number| format!("p/one/{number}")).collect();
    let chosen: Vec<&str> = chosen.iter().map(String::as_str).collect();

    let opened = opened(&disk, &groups, &chosen);

    assert!(!opened.contains_key("q/two"), "{opened:?}");
    let likes = opened.iter().filter(|(path, _)| path.starts_with("q/two/"));
    assert_eq!(likes.map(|(_, times)| times).sum::<usize>(), FILES);
}

/// Not even a copy that is not as it was is looked at once for each item that takes from it.
#[test]
fn a_copy_that_failed_once_is_not_looked_at_again() {
    let (disk, groups) = holders(&["a", "b", "c", "r"]);
    let looks = Cell::new(0);
    let stand = disk.stand(&[], &[]);
    *stand.opening.borrow_mut() = Some(Box::new(|path| {
        looks.set(looks.get() + usize::from(path.ends_with(r"r\dir\x")));
    }));
    fs::remove_file(disk.at("r/dir/x")).unwrap();

    let done = carry_out(&disk, &groups, &["a/dir", "b/dir"], &stand);

    assert_eq!(in_bin(done.outcome()), 2);
    assert_eq!(looks.get(), 1);
    assert_eq!(rescanned(&done.outcome().rescan), ["r/dir/x"]);
}

/// Of the group, one file goes to the Bin with its folder and the other into an archive.
#[test]
fn a_copy_in_a_folder_that_is_zipped_after_stands_for_the_item() {
    let (disk, groups) = holders(&["p", "q"]);
    let plan = disk.plan(&["p/dir"], &["q/dir"]);
    assert!(
        left_without_copy(&disk.win, &plan, &groups)
            .unwrap()
            .is_empty()
    );

    let done = disk.operated(&plan, &groups);

    assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);
    let freed = disk.free(done);
    assert_eq!(deleted(&freed), 2, "{:?}", freed.results);

    let (disk, groups) = holders(&["p", "q"]);
    let plan = disk.plan(&["p/dir"], &["q/dir"]);
    fs::remove_file(disk.at("q/dir/x")).unwrap();
    let done = disk.operate(&plan, &groups);
    assert!(disk.at("p/dir/x").exists(), "{:?}", done.results);
    no_copy_found(&done, 0);
}

#[test]
fn nothing_is_freed_once_the_archive_with_the_last_copy_is_gone() {
    let (disk, groups) = holders(&["p", "q"]);
    let plan = disk.plan(&["p/dir"], &["q/dir"]);
    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);
    fs::remove_file(disk.at("q/dir.zip")).unwrap();

    let freed = disk.free(done);

    assert_eq!(deleted(&freed), 0, "{:?}", freed.results);
    assert_eq!(rescanned(&freed.rescan), ["q/dir.zip", "q/dir.zip"]);
}

#[test]
fn an_archive_with_many_copies_is_held_once_for_each_item() {
    const FILES: usize = 20;
    let mut files = vec![("p/own".to_owned(), "own".to_owned())];
    for number in 0..FILES {
        let content = format!("the content of number {number}");
        files.push((format!("p/{number}"), content.clone()));
        files.push((format!("q/dir/{number}/copy"), content));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    let disk = Disk::new(&files);
    let groups = disk.groups();
    assert_eq!(groups.len(), FILES);
    let plan = disk.plan(&["p"], &["q/dir"]);
    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);

    let held = Cell::new(0);
    let stand = disk.stand(&[], &[]);
    *stand.opening.borrow_mut() = Some(Box::new(|path| {
        held.set(held.get() + usize::from(path.ends_with("dir.zip")));
    }));
    let freed = disk.free_on(done, &stand);

    assert_eq!(deleted(&freed), 2, "{:?}", freed.results);
    assert_eq!(
        held.get(),
        2,
        "once for the copies and once for its own folder"
    );
}

/// Has something done right before the folder whose path ends so is opened for the time given: a
/// folder to be zipped is opened for the first check, for the archive, and for the check right
/// before the move.
fn at_opening<'a>(stand: &Stand<'a>, end: &'static str, time: usize, harm: impl Fn() + 'a) {
    let mut opened = 0;
    *stand.opening.borrow_mut() = Some(Box::new(move |path| {
        opened += usize::from(path.ends_with(end));
        if opened == time && path.ends_with(end) {
            harm();
        }
    }));
}

/// Carries out the plan with something done to the folder `end` once it was checked, before it is
/// listed for its archive.
fn harmed_before_the_archive<'a>(
    disk: &'a Disk,
    plan: &Plan<'_>,
    groups: &[Group],
    end: &'static str,
    harm: impl Fn() + 'a,
) -> Operated<PathBuf> {
    let stand = disk.stand(&[], &[]);
    at_opening(&stand, end, 2, harm);
    disk.operated_on(plan, groups, &stand, &ArchivePlatform)
}

/// That the item, the first of the plan, is still in the Bin for want of the copy at `path`.
#[track_caller]
fn kept_for_want_of(freed: &Released<PathBuf>, path: &Path) {
    let status = &freed.results[0].status;
    assert!(!matches!(status, Status::Deleted), "{:?}", freed.results);
    match unkept(status) {
        Unkept::Copy { path: found, .. } => assert_eq!(found, path),
        other => panic!("{other:?}"),
    }
}

/// The archive has what was written since the copy was looked at, and nothing has what it was.
#[test]
fn an_archive_does_not_stand_for_a_copy_that_was_rewritten_before_it_was_made() {
    let (disk, groups) = holders(&["p", "q"]);
    let plan = disk.plan(&["p/dir"], &["q/dir"]);
    let harm = || write_later(&disk.at("q/dir/x"));
    let done = harmed_before_the_archive(&disk, &plan, &groups, r"q\dir", harm);
    assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
    assert!(disk.at("q/dir.zip").exists() && disk.at("q/dir").exists());

    let freed = disk.free(done);

    kept_for_want_of(&freed, &disk.at("q/dir/x"));
}

/// A folder that has lost an entry since the scan is still zipped, and its archive lacks it.
#[test]
fn an_archive_does_not_stand_for_a_copy_that_was_removed_before_it_was_made() {
    let (disk, groups) = holders(&["p", "q"]);
    let plan = disk.plan(&["p/dir"], &["q/dir"]);
    let harm = || fs::remove_file(disk.at("q/dir/x")).unwrap();
    let done = harmed_before_the_archive(&disk, &plan, &groups, r"q\dir", harm);
    assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);

    let freed = disk.free(done);

    kept_for_want_of(&freed, &disk.at("q/dir/x"));
    assert_eq!(deleted(&freed), 1, "the archive has all of the other");
}

#[test]
fn an_archive_stands_for_a_folder_only_with_every_entry_of_it() {
    for harmed in [None, Some("q/two/data"), Some("q/two/empty")] {
        let (disk, groups) = holder_of_a_folder();
        let plan = disk.plan(&["p"], &["q"]);
        let harm = || match harmed.map(|path| disk.at(path)) {
            Some(path) if path.is_dir() => fs::remove_dir(path).unwrap(),
            Some(path) => fs::remove_file(path).unwrap(),
            None => {}
        };
        let done = harmed_before_the_archive(&disk, &plan, &groups, r"scan\q", harm);
        assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);

        let freed = disk.free(done);

        let expected = if harmed.is_some() { 1 } else { 2 };
        assert_eq!(deleted(&freed), expected, "{harmed:?}: {:?}", freed.results);
        assert!(matches!(freed.results[1].status, Status::Deleted));
    }
}

/// The archive tells dates finer than a scan does, and counts them from elsewhere.
#[test]
fn an_archive_stands_for_a_copy_of_any_date() {
    let day = Duration::from_secs(24 * 60 * 60);
    let dates = [
        SystemTime::UNIX_EPOCH - Duration::from_millis(1_500),
        SystemTime::UNIX_EPOCH - 130_000 * day,
        SystemTime::UNIX_EPOCH + 20_000 * day + Duration::from_millis(999),
    ];
    for date in dates {
        let (mut disk, mut groups) = holders(&["p", "q"]);
        let file = OpenOptions::new().write(true).open(disk.at("q/dir/x"));
        file.unwrap().set_modified(date).unwrap();
        (disk.tree, disk.win) = disk.scanned_again();
        groups[0].members = vec![disk.node("p/dir/x"), disk.node("q/dir/x")];
        disk.as_found(&mut groups);
        groups[0].keep = groups[0].members[1];
        let plan = disk.plan(&["p/dir"], &["q/dir"]);
        let done = disk.operated(&plan, &groups);
        assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);

        let freed = disk.free(done);

        assert_eq!(deleted(&freed), 2, "{date:?}: {:?}", freed.results);
    }
}

/// The folder stays because of what is new in it: its copy is on the disk, whatever becomes of
/// the archive.
#[test]
fn a_copy_in_a_folder_that_was_archived_and_stays_is_looked_for_on_the_disk() {
    let (disk, groups) = holders(&["p", "q"]);
    let plan = disk.plan(&["p/dir"], &["q/dir"]);
    let harm = || fs::write(disk.at("q/dir/new"), "new").unwrap();
    let done = harmed_before_the_archive(&disk, &plan, &groups, r"q\dir", harm);
    assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
    fs::remove_file(disk.at("q/dir.zip")).unwrap();

    let freed = disk.free(done);

    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    assert!(disk.at("q/dir/x").exists());
}

/// A file that is away while the folder is archived, or another in its place, and that is back
/// before the folder is moved, is in the Bin alone: neither the folder nor the other copy goes.
/// The other can have its size and date.
#[test]
fn what_was_away_while_its_folder_was_archived_is_only_in_the_bin() {
    let cases = [
        (None, false),
        (None, true),
        (Some("other"), true),
        (Some("alike"), true),
    ];
    for (other, comes_back) in cases {
        let (disk, groups) = holders(&["p", "q"]);
        let plan = disk.plan(&["p/dir"], &["q/dir"]);
        let (there, away) = (disk.at("q/dir/x"), disk.at("away"));
        let mut opened = 0;
        let stand = disk.stand(&[], &[]);
        *stand.opening.borrow_mut() = Some(Box::new(|path| {
            if !path.ends_with(r"q\dir") {
                return;
            }
            opened += 1;
            // For the first check, for the archive, and for the check right before the move.
            match opened {
                2 => {
                    fs::rename(&there, &away).unwrap();
                    if let Some(other) = other {
                        fs::write(&there, other).unwrap();
                    }
                    if other == Some("alike") {
                        let away = fs::metadata(&away).unwrap();
                        let file = OpenOptions::new().write(true).open(&there).unwrap();
                        file.set_len(away.len()).unwrap();
                        file.set_modified(away.modified().unwrap()).unwrap();
                    }
                }
                3 if comes_back => fs::rename(&away, &there).unwrap(),
                _ => {}
            }
        }));
        let done = disk.operated_on(&plan, &groups, &stand, &ArchivePlatform);
        assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);
        let in_the_bin = disk.temp.path().join("bin/1/x");
        assert_eq!(in_the_bin.exists(), comes_back);

        let freed = disk.free(done);

        kept_for_want_of(&freed, &there);
        assert_eq!(in_the_bin.exists(), comes_back);
        match &freed.results[1].status {
            Status::Deleted => assert!(!comes_back),
            Status::Failed(Failure::Other(why)) => assert!(comes_back && why.contains("archive")),
            other => panic!("{other:?}"),
        }
    }
}

/// Changes what the tree says of the file at `path`, and nothing on the disk.
pub(super) fn retold(disk: &mut Disk, path: &str, change: impl FnOnce(&mut OwnedRecord)) {
    let node = disk.node(path);
    let (own, tree) = (disk.tree.own(node), &disk.tree);
    let mut record = OwnedRecord {
        file_id: tree.file_id(node),
        links: vec![OwnedLink {
            parent_id: tree.file_id(tree.parent(node).unwrap()),
            name: tree.name(node).to_vec(),
        }],
        logical: own.logical,
        allocated: own.allocated,
        modified: own.modified,
        flags: tree.flags(node),
    };
    change(&mut record);
    disk.tree.apply(&[Change::Set(record)]);
}

type Retold = (&'static str, fn(&mut Disk, &str));

/// Why the look before an item goes can never find a copy, whatever is on the disk.
const NEVER_FOUND: [Retold; 4] = [
    ("only in the cloud", |disk, path| {
        retold(disk, path, |record| {
            record.flags = record.flags | Flags::CLOUD
        });
    }),
    ("of no known date", |disk, path| {
        disk.win.forget_lasting();
        retold(disk, path, |record| record.modified = i64::MIN);
    }),
    ("with several names", |disk, path| {
        fs::hard_link(disk.at(path), disk.at("another-name")).unwrap();
        (disk.tree, disk.win) = disk.scanned_again();
        disk.win.forget_lasting();
    }),
    (
        "with several names, the others without its size",
        |disk, path| {
            fs::hard_link(disk.at(path), disk.at(&format!("{path}-too"))).unwrap();
            (disk.tree, disk.win) = disk.scanned_again();
            disk.win.forget_lasting();
            assert_ne!(disk.tree.totals(disk.node(path)).logical, 0);
        },
    ),
];

/// There is no way to have such a copy found, so the user is told, and decides.
#[test]
fn a_copy_that_can_never_be_found_is_told_as_lost_and_the_item_goes() {
    for (name, change) in NEVER_FOUND {
        let (mut disk, mut groups) = holders(&["p", "q"]);
        change(&mut disk, "q/dir/x");
        groups[0].members = vec![disk.node("p/dir/x"), disk.node("q/dir/x")];
        disk.as_found(&mut groups);
        groups[0].keep = groups[0].members[1];
        let plan = disk.plan(&["p/dir"], &[]);
        assert_eq!(
            left_without_copy(&disk.win, &plan, &groups).unwrap(),
            [0],
            "{name}"
        );
        let done = disk.operate(&plan, &groups);
        assert_eq!(in_bin(&done), 1, "{name}: {:?}", done.results);

        let (mut disk, mut groups) = holders(&["p", "q"]);
        disk.win.forget_lasting();
        disk.as_found(&mut groups);
        let first = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
        change(&mut disk, "q/dir/x");
        let plan = review(&disk, &first);
        assert_eq!(lost(&plan), [["p/dir"]], "{name}");
        let progress = Progress::default();
        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();
        let status = &done.results[0].status;
        assert!(matches!(status, Status::Deleted), "{name}: {status:?}");
    }
}

/// One entry of it that can never be found is enough for a folder.
#[test]
fn a_folder_with_something_only_in_the_cloud_does_not_stay_as_a_copy() {
    let (mut disk, groups) = holder_of_a_folder();
    let first = set_aside(&mut disk, &groups, &["p"], &["p"]);
    let cloud = |record: &mut OwnedRecord| record.flags = record.flags | Flags::CLOUD;
    retold(&mut disk, "q/two/data", cloud);

    let plan = disk.plan(&["p"], &[]);
    assert_eq!(left_without_copy(&disk.win, &plan, &groups).unwrap(), [0]);
    assert_eq!(lost(&review(&disk, &first)), [["p"]]);
}

/// A duplicate that is chosen itself is read against its copy, which needs none of that.
#[test]
fn a_copy_of_no_known_date_still_stands_for_a_duplicate_that_is_read() {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT)]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("a/one");
    disk.win.forget_lasting();
    retold(&mut disk, "a/one", |record| record.modified = i64::MIN);
    disk.as_found(&mut groups);

    let plan = disk.plan(&["b/two"], &[]);

    assert_eq!(
        left_without_copy(&disk.win, &plan, &groups).unwrap(),
        [0; 0]
    );
}

/// Trying again helps only if the copy could not be looked at.
#[test]
fn a_copy_that_cannot_be_read_now_is_told_apart_from_one_that_is_gone() {
    let failures = [
        (Failure::InUse, "in use"),
        (Failure::Denied, "access is denied"),
        (Failure::Missing, "no longer there"),
    ];
    for (failure, expected) in failures {
        let (disk, groups) = holders(&["a", "b", "c"]);
        let plan = disk.plan(&["a/dir", "b/dir"], &[]);
        let mut stand = disk.stand(&[], &[]);
        stand.closed = Some((r"c\dir\x", failure));

        let done = disk.operated_on(&plan, &groups, &stand, &ArchivePlatform);

        // Also for the second one, for which nothing is looked at any more.
        for index in 0..2 {
            let why = withheld(done.outcome(), index).to_string();
            assert!(why.contains(expected), "{why}");
            assert_eq!(
                why.contains("review it again"),
                expected == "no longer there"
            );
        }
    }
}

#[test]
fn one_copy_that_cannot_be_read_now_is_told_before_one_that_is_gone() {
    let (disk, groups) = holders(&["p", "q", "r"]);
    fs::remove_file(disk.at("r/dir/x")).unwrap();
    let mut stand = disk.stand(&[], &[]);
    stand.closed = Some((r"q\dir\x", Failure::InUse));
    let plan = disk.plan(&["p/dir"], &[]);

    let done = disk.operated_on(&plan, &groups, &stand, &ArchivePlatform);

    let why = withheld(done.outcome(), 0).to_string();
    assert!(why.contains("in use"), "{why}");
}

fn unkept(status: &Status) -> &Unkept {
    match status {
        Status::Skipped(Skip::Refused(error)) => error.downcast_ref().unwrap(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_folder_stays_in_the_bin_once_the_copy_of_what_it_holds_is_not_as_it_was() {
    for (name, harm) in HARMS {
        let (disk, groups) = holders(&["p", "q"]);
        let plan = disk.plan(&["p/dir"], &[]);
        let done = disk.operated(&plan, &groups);
        assert_eq!(in_bin(done.outcome()), 1);
        harm(&disk.at("q/dir/x"));

        let freed = disk.free(done);

        assert_eq!(deleted(&freed), 0, "{name}: {:?}", freed.results);
        let why = unkept(&freed.results[0].status);
        assert!(matches!(why, Unkept::Copy { .. }), "{name}: {why:?}");
        assert_eq!(rescanned(&freed.rescan), ["q/dir/x"], "{name}");
        assert!(disk.temp.path().join("bin/0/x").exists(), "{name}");
    }
    let replaced: Harm = ("a file replaced", |kept| replace(&kept.join("data")));
    for (name, harm) in FOLDER_HARMS.into_iter().chain([replaced]) {
        let (disk, groups) = holder_of_a_folder();
        let plan = disk.plan(&["p"], &[]);
        let done = disk.operated(&plan, &groups);
        harm(&disk.at("q/two"));

        let freed = disk.free(done);

        assert_eq!(deleted(&freed), 0, "{name}: {:?}", freed.results);
    }
}

/// The first operation looked at the copy that the second one then moves. Whichever is freed
/// first, only one of the two goes.
#[test]
fn after_two_operations_only_one_of_the_two_copies_is_freed() {
    for told in [true, false] {
        for first_goes_first in [true, false] {
            let (mut disk, groups) = holders(&["p", "q"]);
            let first = set_aside(&mut disk, &groups, &["p/dir"], &[]);
            let bins = ["bin", "first-bin"].map(|name| disk.temp.path().join(name));
            // The stand-in would number what it moves from zero again.
            fs::rename(&bins[0], &bins[1]).unwrap();
            fs::create_dir(&bins[0]).unwrap();
            // Told that no copy stays, or after a new search, which finds no group any more.
            let groups = if told { groups } else { disk.groups() };
            assert_eq!(groups.len(), usize::from(told));
            let plan = disk.plan(&["q/dir"], &[]);
            assert_eq!(
                left_without_copy(&disk.win, &plan, &groups).unwrap().len(),
                groups.len()
            );
            let second = disk.operated(&plan, &groups);
            assert_eq!(in_bin(first.outcome()) + in_bin(second.outcome()), 2);

            let free = |operated, which: usize| {
                let mut stand = disk.stand(&[], &[]);
                stand.bin = bins[which].clone();
                deleted(&disk.free_on(operated, &stand))
            };
            let (one, two) = if first_goes_first {
                (free(first, 1), free(second, 0))
            } else {
                let two = free(second, 0);
                (free(first, 1), two)
            };

            assert_eq!((one, two), (0, 1), "{told} {first_goes_first}");
            assert!(bins[1].join("0/x").exists());
        }
    }
}
