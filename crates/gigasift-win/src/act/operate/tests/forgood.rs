//! Deleting for good what the Bin did not take, after the second review.

use gigasift_actions::{Logged, Place, PlaceKind};
use gigasift_core::change::{OwnedLink, OwnedRecord};

use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use gigasift_dupes::Stamp;

use super::super::forgood::{Reading, SecondReview};
use super::super::notes::{Entries, Noted, WAYS_UP};
use crate::act::DupeFile;
use crate::act::item::Stamped;

use super::*;

/// Carries out a plan of `chosen`, out of the duplicates in `groups`, on a Bin that takes none
/// of those in `refused`, and leaves the tree as it was.
pub(super) fn carry_out(
    disk: &Disk,
    groups: &[Group],
    chosen: &[&str],
    stand: &Stand<'_>,
) -> Operated<PathBuf> {
    let plan = disk.plan(chosen, &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    operate_with(&plan, &parts, groups, &disk.data(), &Progress::default()).unwrap()
}

/// [`carry_out`], and brings the tree up to date.
pub(super) fn set_aside(
    disk: &mut Disk,
    groups: &[Group],
    chosen: &[&str],
    refused: &[&str],
) -> Operated<PathBuf> {
    let done = carry_out(disk, groups, chosen, &disk.stand(refused, &[]));
    let outcome = done.outcome();
    let set_aside = outcome.set_aside.len();
    assert!(set_aside >= refused.len(), "{:?}", outcome.results);
    disk.tree.apply(&outcome.changes);
    done
}

pub(super) type Review<'t> = SecondReview<'t>;

/// The review of those set aside that are `chosen`.
pub(super) fn review_of<'t>(
    disk: &'t Disk,
    first: &Operated<PathBuf>,
    chosen: &[usize],
) -> io::Result<Review<'t>> {
    let guard = Guard::new(&disk.tree, &[]).unwrap();
    first.review_again(&guard, &disk.win, chosen, &Progress::default())
}

/// The review of all that was set aside.
pub(super) fn review<'t>(disk: &'t Disk, first: &Operated<PathBuf>) -> Review<'t> {
    let all: Vec<usize> = (0..first.outcome().set_aside.len()).collect();
    review_of(disk, first, &all).unwrap()
}

/// The place of `path` among what was set aside.
pub(super) fn place_of(first: &Operated<PathBuf>, path: &str) -> usize {
    let mut set_aside = first.outcome().set_aside.iter();
    set_aside
        .position(|item| names_of(item.path()) == path)
        .unwrap_or_else(|| panic!("{path}"))
}

/// What to do the deletion with, besides the review.
pub(super) struct With<'a> {
    pub(super) stand: Stand<'a>,
    places: Vec<Place>,
    /// Those that are there too when the places are read again.
    later: Vec<Place>,
    folder: PathBuf,
    progress: &'a Progress,
}

pub(super) fn with<'a>(disk: &'a Disk, progress: &'a Progress) -> With<'a> {
    With {
        stand: disk.stand(&[], &[]),
        places: Vec::new(),
        later: Vec::new(),
        folder: disk.data(),
        progress,
    }
}

pub(super) fn delete(
    disk: &Disk,
    review: Review<'_>,
    with: With<'_>,
) -> io::Result<Outcome<PathBuf>> {
    let source = DupeSource::new(&disk.win, &disk.tree);
    delete_from(review, with, &source)
}

fn delete_from<S: Reading>(
    review: Review<'_>,
    with: With<'_>,
    source: &S,
) -> io::Result<Outcome<PathBuf>> {
    let parts = Parts {
        platform: &with.stand,
        source,
        archive: &ArchivePlatform,
    };
    let asked = Cell::new(false);
    let places = |_: &Tree, _: &Path| {
        let mut places = with.places.clone();
        if asked.replace(true) {
            places.extend(&with.later);
        }
        Ok(places)
    };
    delete_checked(
        review,
        Irrevocable::confirmed_by_user(),
        &parts,
        places,
        &with.folder,
        with.progress,
    )
}

/// The groups that the review lists, each by the items that take from it.
pub(super) fn lost(review: &Review<'_>) -> Vec<Vec<String>> {
    review
        .left_without_copy()
        .iter()
        .map(|group| {
            let mut items: Vec<String> = group.items.iter().map(|path| names_of(path)).collect();
            items.sort();
            items
        })
        .collect()
}

/// Removes a file or folder from the disk and from the tree.
fn remove(disk: &mut Disk, path: &str) {
    let at = disk.at(path);
    match at.is_dir() {
        true => fs::remove_dir_all(at).unwrap(),
        false => fs::remove_file(at).unwrap(),
    }
    let file_id = disk.tree.file_id(disk.node(path));
    disk.tree.apply(&[Change::Remove { file_id }]);
}

/// A file and a folder that the Bin does not take, beside one that is left alone.
fn too_large() -> (Disk, Operated<PathBuf>) {
    let mut disk = Disk::new(&[
        ("p/dir/a", "aaaa"),
        ("p/dir/sub/b", "bbbb"),
        ("q/x", "xxxx"),
        ("stays", "s"),
    ]);
    let chosen = ["q/x", "p/dir"];
    let first = set_aside(&mut disk, &[], &chosen, &["x", "dir"]);
    (disk, first)
}

fn whole(disk: &Disk) {
    for path in ["p/dir/a", "p/dir/sub/b", "q/x", "stays"] {
        assert!(disk.at(path).exists(), "{path}");
    }
}

fn logged(disk: &Disk) -> Vec<Logged> {
    read_journal(&disk.journal()).unwrap().operations
}

#[test]
fn a_file_and_a_folder_are_deleted_and_written_down() {
    let (mut disk, first) = too_large();
    let before = logged(&disk).len();
    let plan = review(&disk, &first);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(done.stopped.is_none());
    assert_eq!(done.results.len(), 2);
    for item in &done.results {
        assert!(matches!(item.status, Status::Deleted), "{item:?}");
    }
    assert!(!disk.at("p/dir").exists() && !disk.at("q/x").exists());
    assert!(disk.at("stays").exists());
    assert!(done.freed > 0 && done.rescan.is_empty());
    let entries = logged(&disk);
    let mut told: Vec<_> = entries[before..]
        .iter()
        .map(|entry| {
            assert!(entry.ended.is_some());
            assert_eq!(entry.action, Action::DeleteForGood);
            assert!(matches!(entry.ending, Some(Ending::Deleted)), "{entry:?}");
            names_of(&entry.path)
        })
        .collect();
    told.sort();
    assert_eq!(told, ["p/dir", "q/x"]);
    disk.tree.apply(&done.changes);
    let fresh = scan(&disk.temp.path().join("scan")).tree;
    assert_eq!(listing(&disk.tree, &[]), listing(&fresh, &[]));
}

/// `b/two` set aside; `a/one` stands for it.
fn duplicate() -> (Disk, Operated<PathBuf>) {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT)]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("a/one");
    let first = set_aside(&mut disk, &groups, &["b/two"], &["two"]);
    (disk, first)
}

#[test]
fn a_copy_that_changed_keeps_its_item() {
    let (disk, first) = duplicate();
    let plan = review(&disk, &first);
    rewrite(&disk.at("a/one"));
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::Kept(_)), "{why:?}");
    assert!(disk.at("b/two").exists());
    assert_eq!(done.freed, 0);
    let left: Vec<String> = done.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["a/one"]);
    let entries = logged(&disk);
    let last = entries.last().unwrap();
    assert_eq!(names_of(&last.path), "b/two");
    assert_eq!(last.action, Action::DeleteForGood);
    assert!(last.ended.is_some());
    assert!(
        matches!(last.ending, Some(Ending::Skipped(Skip::Refused(_)))),
        "{last:?}"
    );
}

/// It is no duplicate any more, and refused each time nobody could ever delete it.
#[test]
fn an_item_whose_copies_are_all_gone_is_told_as_lost_and_goes() {
    let (mut disk, first) = duplicate();
    remove(&mut disk, "a/one");
    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [["b/two"]]);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(matches!(done.results[0].status, Status::Deleted));
    assert!(!disk.at("b/two").exists());
}

/// Out of the review the plan alone decides whether one copy stays.
#[test]
fn a_second_review_does_not_take_all_copies_at_once() {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("c/three", TEXT)]);
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["a/one", "b/two"], &["one", "two"]);
    remove(&mut disk, "c/three");
    let both = review(&disk, &first);
    assert_eq!(lost(&both), [["a/one", "b/two"]]);
    let progress = Progress::default();

    let done = delete(&disk, both, with(&disk, &progress)).unwrap();

    for index in 0..2 {
        let why = withheld(&done, index);
        assert!(matches!(why, Withheld::NoCopyStays), "{why:?}");
    }
    let one = review_of(&disk, &first, &[0]).unwrap();
    let done = delete(&disk, one, with(&disk, &progress)).unwrap();
    assert!(matches!(done.results[0].status, Status::Deleted));
}

/// The plan takes the other copy too, by a file in it.
#[test]
fn a_second_review_does_not_take_a_copy_and_a_part_of_the_other() {
    let files = ["a/x", "b/x", "c/x"].map(|path| (path, TEXT));
    let others = ["a/y", "b/y", "c/y"].map(|path| (path, "y"));
    let mut disk = Disk::new(&[files, others].concat());
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["a", "b/x"], &["a", "x"]);
    remove(&mut disk, "c");
    let both = review(&disk, &first);
    assert_eq!(both.plan().items().len(), 2);
    let whole = place_of(&first, "a");
    let progress = Progress::default();

    let done = delete(&disk, both, with(&disk, &progress)).unwrap();

    let why = withheld(&done, whole);
    assert!(matches!(why, Withheld::NoCopyStays), "{why:?}");
    assert!(disk.at("a/x").exists() && disk.at("a/y").exists());
}

/// Of a group of which nothing else is there, a file read again since goes as well.
#[test]
fn a_chosen_item_that_changed_is_refused_only_while_another_copy_is_there() {
    for copy_stays in [true, false] {
        let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT)]);
        disk.win.forget_lasting();
        let groups = disk.groups();
        let first = set_aside(&mut disk, &groups, &["b/two"], &["two"]);
        fs::hard_link(disk.at("b/two"), disk.at("0")).unwrap();
        if !copy_stays {
            fs::remove_file(disk.at("a/one")).unwrap();
        }
        (disk.tree, disk.win) = disk.scanned_again();
        disk.win.forget_lasting();
        let plan = review(&disk, &first);
        assert_eq!(plan.plan().items().len(), 1);
        assert_eq!(lost(&plan), [["b/two"]]);
        let progress = Progress::default();

        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

        assert_eq!(disk.at("b/two").exists(), copy_stays, "{done:?}");
    }
}

#[test]
fn a_lost_group_is_told_with_its_place_and_the_members_that_go() {
    let mut disk = Disk::new(&[
        ("a/one", TEXT),
        ("a/own", "a"),
        ("b/two", TEXT),
        ("b/own", "bb"),
        ("c/dir/x", "another text"),
        ("c/dir/own", "ccc"),
        ("d/y", "another text"),
        ("d/own", "dddd"),
    ]);
    let groups = disk.groups();
    let node = disk.node("d/y");
    let group = groups
        .iter()
        .position(|group| group.members.contains(&node));
    let first = set_aside(&mut disk, &groups, &["c/dir", "a/own"], &["dir", "own"]);
    remove(&mut disk, "d/y");

    let told = review(&disk, &first).left_without_copy();

    assert_eq!(told.len(), 1);
    assert_eq!(Some(told[0].group), group);
    let names = |paths: &[Names]| -> Vec<String> { paths.iter().map(|p| names_of(p)).collect() };
    assert_eq!(names(&told[0].items), ["c/dir"]);
    assert_eq!(names(&told[0].members), ["c/dir/x"]);
}

#[test]
fn the_copy_cannot_be_written_to_while_the_item_is_deleted() {
    let (disk, first) = duplicate();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let kept = disk.at("a/one");
    let seen = Cell::new(None);
    let with = with(&disk, &progress);
    *with.stand.deleting.borrow_mut() = Some(Box::new(|| {
        seen.set(Some(open_to_change(&kept)));
    }));

    let done = delete(&disk, plan, with).unwrap();

    assert!(matches!(done.results[0].status, Status::Deleted));
    assert_eq!(seen.take(), Some(Vec::new()));
    assert!(!disk.at("b/two").exists());
    assert_eq!(open_to_change(&kept), ["writing", "removing"]);
}

#[test]
fn a_place_protected_since_refuses_everything() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    assert_eq!(plan.plan().items().len(), 2);
    let logged_before = fs::read(disk.journal()).unwrap();
    let progress = Progress::default();
    let mut with = with(&disk, &progress);
    with.places = vec![Place {
        node: disk.node("q"),
        kind: PlaceKind::Locked,
    }];

    let error = delete(&disk, plan, with).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    assert!(error.to_string().contains("protected now"), "{error}");
    whole(&disk);
    assert_eq!(fs::read(disk.journal()).unwrap(), logged_before);
}

#[test]
fn a_warning_that_the_second_review_did_not_show_refuses_everything() {
    // Or that is there only right before the first item goes.
    for later in [false, true] {
        let (disk, first) = too_large();
        let plan = review(&disk, &first);
        let progress = Progress::default();
        let mut with = with(&disk, &progress);
        let places = if later {
            &mut with.later
        } else {
            &mut with.places
        };
        places.push(Place {
            node: disk.node("q"),
            kind: PlaceKind::Synced,
        });

        let error = delete(&disk, plan, with).unwrap_err();

        let why = NotBegun::of(&error);
        let warned =
            matches!(why, Some(NotBegun::Warned { node, .. }) if *node == disk.node("q/x"));
        assert!(warned, "{error:?}");
        whole(&disk);
    }
}

#[test]
fn a_final_plan_of_another_tree_is_refused() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    let (_tree, win) = disk.scanned_again();
    let progress = Progress::default();
    let mut with = with(&disk, &progress);
    with.stand.win = &win;

    let error = delete(&disk, plan, with).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    whole(&disk);
}

#[test]
fn without_a_log_nothing_is_deleted() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    fs::remove_file(disk.journal()).unwrap();
    fs::create_dir(disk.journal()).unwrap();
    let progress = Progress::default();

    delete(&disk, plan, with(&disk, &progress)).unwrap_err();

    whole(&disk);
}

#[test]
fn a_log_inside_what_is_deleted_is_refused() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let mut with = with(&disk, &progress);
    with.folder = disk.at("p/dir");

    let error = delete(&disk, plan, with).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    assert_eq!(disk.names("p/dir"), ["a", "sub"]);
}

#[test]
fn cancelled_after_the_first_the_rest_stays() {
    let (disk, first) = too_large();
    let before = logged(&disk).len();
    let plan = review(&disk, &first);
    let items: Vec<String> = plan
        .plan()
        .items()
        .iter()
        .map(|item| names_of(&owned(&disk.tree.path(item.node))))
        .collect();
    let progress = Progress::default();
    let with = with(&disk, &progress);
    *with.stand.then.borrow_mut() = Some(Box::new(|| progress.cancel()));

    let done = delete(&disk, plan, with).unwrap();

    assert!(
        matches!(done.stopped, Some(Stop::Cancelled)),
        "{:?}",
        done.stopped
    );
    assert!(matches!(done.results[0].status, Status::Deleted));
    assert!(matches!(done.results[1].status, Status::NotReached));
    assert!(!disk.at(&items[0]).exists(), "{items:?}");
    assert!(disk.at(&items[1]).exists(), "{items:?}");
    let entries = logged(&disk);
    assert_eq!(entries.len(), before + 1);
    let last = entries.last().unwrap();
    assert_eq!(names_of(&last.path), items[0]);
    assert!(matches!(last.ending, Some(Ending::Deleted)), "{last:?}");
}

#[test]
fn an_item_changed_since_the_review_stays() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    fs::write(disk.at("q/x"), "written since the review").unwrap();
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    let statuses: Vec<_> = done.results.iter().map(|item| &item.status).collect();
    let changed = |status: &&Status| matches!(status, Status::Skipped(Skip::Changed));
    assert_eq!(
        statuses.iter().copied().filter(changed).count(),
        1,
        "{statuses:?}"
    );
    assert!(disk.at("q/x").exists() && !disk.at("p/dir").exists());
}

/// Three of a kind, of which two are chosen and the second is set aside.
fn three() -> (Disk, Operated<PathBuf>) {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("c/three", TEXT)]);
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["a/one", "b/two"], &["two"]);
    (disk, first)
}

#[test]
fn a_copy_that_the_first_operation_moved_counts_as_lost() {
    let (mut disk, first) = three();
    remove(&mut disk, "c/three");

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["b/two"]]);
}

#[test]
fn a_copy_that_stays_is_not_lost_with_the_second_review() {
    let (disk, first) = three();

    let plan = review(&disk, &first);

    assert!(lost(&plan).is_empty());
}

/// Tells the tree of the files at `paths`, as a scan finds them now.
pub(super) fn found(disk: &mut Disk, paths: &[&str]) {
    let fresh = scan(&disk.temp.path().join("scan")).tree;
    let changes: Vec<Change> = paths
        .iter()
        .map(|path| {
            let node = path.split('/').fold(fresh.root(), |parent, name| {
                let mut children = fresh.children(parent);
                children
                    .find(|&child| fresh.name(child) == name.as_bytes())
                    .unwrap_or_else(|| panic!("{path}"))
            });
            let (above, name) = path.rsplit_once('/').unwrap_or(("", path));
            let parent = match above {
                "" => disk.tree.root(),
                above => disk.node(above),
            };
            let own = fresh.own(node);
            Change::Set(OwnedRecord {
                file_id: fresh.file_id(node),
                links: vec![OwnedLink {
                    parent_id: disk.tree.file_id(parent),
                    name: name.as_bytes().to_vec(),
                }],
                logical: own.logical,
                allocated: own.allocated,
                modified: own.modified,
                flags: fresh.flags(node),
            })
        })
        .collect();
    disk.tree.apply(&changes);
}

/// A small folder with a twin and a big one with the other twin, the first moved and the second
/// set aside, and the id that the moved twin had.
fn twins() -> (Disk, Operated<PathBuf>, NodeId) {
    let mut disk = Disk::new(&[("p/a/twin", TEXT), ("p/b/twin", TEXT), ("p/b/big", "big")]);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    let small = disk.node("p/a/twin");
    assert!(groups[0].members.contains(&small));
    let first = set_aside(&mut disk, &groups, &["p/a", "p/b"], &["b"]);
    (disk, first, small)
}

#[test]
fn a_twin_whose_id_was_given_to_a_stranger_does_not_stay() {
    let (mut disk, first, gone) = twins();
    for (stranger, content) in [("one", "stranger"), ("two", "another stranger")] {
        fs::write(disk.at(stranger), content).unwrap();
    }
    found(&mut disk, &["one", "two"]);
    assert!(disk.tree.contains(gone), "not taken again");

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["p/b"]]);
}

/// What takes the id of the moved twin is a file of the folder that goes, read again.
#[test]
fn a_stranger_in_the_slot_of_the_moved_twin_inside_the_folder_does_not_stay() {
    let (mut disk, first, gone) = twins();
    let file_id = disk.tree.file_id(disk.node("p/b/big"));
    disk.tree.apply(&[Change::Remove { file_id }]);
    fs::write(disk.at("filler"), "filler").unwrap();
    found(&mut disk, &["filler"]);
    found(&mut disk, &["p/b/big"]);
    assert_eq!(disk.node("p/b/big"), gone);

    let plan = review(&disk, &first);

    assert_eq!(plan.plan().items().len(), 1);
    assert_eq!(lost(&plan), [["p/b"]]);
}

/// A copy is found by its path, whatever place the tree has given it since.
#[test]
fn a_copy_that_truly_stays_in_another_slot_is_no_loss() {
    let (mut disk, first) = three();
    let before = disk.node("c/three");
    let file_id = disk.tree.file_id(before);
    disk.tree.apply(&[Change::Remove { file_id }]);
    fs::write(disk.at("filler"), "filler").unwrap();
    found(&mut disk, &["filler"]);
    found(&mut disk, &["c/three"]);
    assert_ne!(disk.node("c/three"), before);
    let plan = review(&disk, &first);
    assert!(lost(&plan).is_empty());
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(
        matches!(done.results[0].status, Status::Deleted),
        "{:?}",
        done.results
    );
    assert!(!disk.at("b/two").exists() && disk.at("c/three").exists());
}

/// The chosen file is read again into the place it had, and its twin is then gone.
#[test]
fn a_duplicate_read_again_into_its_own_place_is_still_one() {
    let (mut disk, first) = duplicate();
    let before = disk.node("b/two");
    let file_id = disk.tree.file_id(before);
    disk.tree.apply(&[Change::Remove { file_id }]);
    found(&mut disk, &["b/two"]);
    assert_eq!(disk.node("b/two"), before);
    remove(&mut disk, "a/one");
    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [["b/two"]]);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(matches!(done.results[0].status, Status::Deleted));
}

/// Where ids do not stay, a file with one more name cannot be known again, though the review of
/// the actions finds it by its size and date.
#[test]
fn a_chosen_item_that_cannot_be_known_again_stays() {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("c/three", TEXT)]);
    disk.win.forget_lasting();
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["a/one", "b/two"], &["two"]);
    assert!(lost(&review(&disk, &first)).is_empty());
    fs::hard_link(disk.at("b/two"), disk.at("0")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    disk.win.forget_lasting();
    let plan = review(&disk, &first);
    assert_eq!(plan.plan().items().len(), 1);
    assert_eq!(lost(&plan), [["b/two"]]);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why:?}");
    assert!(disk.at("b/two").exists());
}

#[test]
fn a_folder_above_a_member_that_cannot_be_known_again_takes_from_its_group() {
    let files = [("a/one", TEXT), ("b/dir/two", TEXT), ("b/dir/own", "own")];
    let mut disk = Disk::new(&files);
    disk.win.forget_lasting();
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["b/dir"], &["dir"]);
    assert!(lost(&review(&disk, &first)).is_empty());
    fs::hard_link(disk.at("b/dir/two"), disk.at("0")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    disk.win.forget_lasting();

    let plan = review(&disk, &first);

    assert_eq!(plan.plan().items().len(), 1);
    assert_eq!(lost(&plan), [["b/dir"]]);
}

/// Only the operation that noted the duplicates tells of them, and no other can be paired with
/// its review.
#[test]
fn a_review_is_of_the_operation_that_makes_it() {
    let mut disk = Disk::new(&[("b/two", TEXT), ("x", "x")]);
    let earlier = set_aside(&mut disk, &[], &["b/two"], &["two"]);
    fs::create_dir(disk.at("a")).unwrap();
    fs::write(disk.at("a/one"), TEXT).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    let groups = disk.groups();
    let latest = set_aside(&mut disk, &groups, &["b/two"], &["two"]);
    remove(&mut disk, "a/one");

    assert!(lost(&review(&disk, &earlier)).is_empty());
    let plan = review(&disk, &latest);
    assert_eq!(lost(&plan), [["b/two"]]);
}

#[test]
fn a_place_that_was_not_set_aside_is_refused() {
    let (disk, first) = too_large();

    let Err(error) = review_of(&disk, &first, &[0, 2]) else {
        panic!("reviewed");
    };

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
}

#[test]
fn two_reviews_of_one_operation_take_what_each_was_given() {
    let (disk, first) = too_large();
    let file = place_of(&first, "q/x");

    let one = review_of(&disk, &first, &[file, file]).unwrap();
    let both = review(&disk, &first);

    assert_eq!(one.plan().items().len(), 1);
    assert_eq!(both.plan().items().len(), 2);
}

/// Two folders, neither of them a duplicate, that hold the only two copies of a file.
fn one_copy_in_each() -> (Disk, Operated<PathBuf>) {
    let files = [
        ("p/dir/x", TEXT),
        ("p/dir/own", "own"),
        ("q/dir/x", TEXT),
        ("q/dir/other", "another"),
    ];
    let mut disk = Disk::new(&files);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    let chosen = ["p/dir", "q/dir"];
    let first = set_aside(&mut disk, &groups, &chosen, &["dir"]);
    (disk, first)
}

/// Two at once: whoever has the log goes, and the other is refused, or finds no copy after it.
#[test]
fn of_two_threads_with_reviews_of_one_operation_one_leaves_its_copy() {
    for _ in 0..10 {
        let (disk, first) = one_copy_in_each();
        let reviews = [0, 1].map(|place| review_of(&disk, &first, &[place]).unwrap());
        assert!(reviews.iter().all(|review| lost(review).is_empty()));
        let start = Barrier::new(2);

        let results = thread::scope(|scope| {
            let threads = reviews.map(|review| {
                let (start, disk) = (&start, &disk);
                scope.spawn(move || {
                    let progress = Progress::default();
                    let given = with(disk, &progress);
                    start.wait();
                    delete(disk, review, given)
                        .map(|outcome| matches!(outcome.results[0].status, Status::Deleted))
                        .map_err(|error| error.kind())
                })
            });
            threads.map(|thread| thread.join().unwrap())
        });

        let gone = results.iter().filter(|result| **result == Ok(true));
        assert_eq!(gone.count(), 1, "{results:?}");
        let locked = |result: &Result<bool, _>| *result == Err(io::ErrorKind::WouldBlock);
        assert!(
            results
                .iter()
                .all(|result| result.is_ok() || locked(result)),
            "{results:?}"
        );
        assert!(disk.at("p/dir/x").exists() != disk.at("q/dir/x").exists());
    }
}

#[test]
fn what_was_skipped_does_not_count_as_deleted() {
    let (disk, first) = one_copy_in_each();
    let place = place_of(&first, "p/dir");
    let p = review_of(&disk, &first, &[place]).unwrap();
    fs::write(disk.at("p/dir/new"), "new").unwrap();
    let progress = Progress::default();

    let done = delete(&disk, p, with(&disk, &progress)).unwrap();

    assert!(
        matches!(done.results[0].status, Status::Skipped(_)),
        "{:?}",
        done.results
    );
    let q = review_of(&disk, &first, &[place_of(&first, "q/dir")]).unwrap();
    assert!(lost(&q).is_empty());
}

/// What a deletion could not finish is still checked as the duplicate that it is when it is taken
/// again.
#[test]
fn an_item_that_a_deletion_left_is_still_checked_against_its_copies() {
    let mut disk = Disk::new(&[("a/dir/f", TEXT), ("b/dir/f", TEXT), ("b/x", "x")]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("a/dir");
    let first = set_aside(&mut disk, &groups, &["b/dir"], &["dir"]);
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let inside = disk.at("b/dir/f");
    let held = Cell::new(None);
    let given = with(&disk, &progress);
    *given.stand.deleting.borrow_mut() = Some(Box::new(|| {
        let mut open = OpenOptions::new();
        held.set(Some(open.read(true).share_mode(1).open(&inside).unwrap()));
    }));
    let done = delete(&disk, plan, given).unwrap();
    drop(held.take());
    assert!(
        matches!(
            done.results[0].status,
            Status::Partial { .. } | Status::Failed(_)
        ),
        "{:?}",
        done.results
    );
    assert!(disk.at("b/dir/f").exists());
    remove(&mut disk, "a/dir");

    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [["b/dir"]]);
}

/// The tree is the one of before the operation, and still has what it moved: nothing is told, and
/// the item stays.
#[test]
fn what_the_operation_moved_does_not_stand_for_an_item_whatever_the_tree_says() {
    let files = [
        ("a/dir/one", TEXT),
        ("a/dir/own", "own"),
        ("b/kept/two", TEXT),
        ("b/kept/other", "another"),
    ];
    let disk = Disk::new(&files);
    let groups = disk.groups();
    let stand = disk.stand(&["kept"], &[]);
    let first = carry_out(&disk, &groups, &["a/dir", "b/kept"], &stand);
    assert!(!disk.at("a/dir").exists());

    let plan = review(&disk, &first);
    assert!(lost(&plan).is_empty());
    let progress = Progress::default();
    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::CopyGone), "{why:?}");
    assert!(disk.at("b/kept/two").exists());
}

/// Whatever its move failed with, the copy stays if it is where it was.
#[test]
fn a_copy_whose_move_failed_stands_for_an_item_while_it_is_there() {
    let failures = [
        Failure::InUse,
        Failure::Denied,
        Failure::Missing,
        Failure::Other("unknown".to_owned()),
    ];
    for failure in failures {
        for there in [true, false] {
            let files = [
                ("a/one", TEXT),
                ("b/dir/two", TEXT),
                ("b/dir/own", "own"),
                ("c/three", TEXT),
            ];
            let mut disk = Disk::new(&files);
            let groups = disk.groups();
            let mut stand = disk.stand(&["dir"], &["one"]);
            stand.failure = failure.clone();
            let first = carry_out(&disk, &groups, &["a/one", "b/dir"], &stand);
            drop(stand);
            disk.tree.apply(&first.outcome().changes);
            remove(&mut disk, "c/three");
            let plan = review(&disk, &first);
            assert!(lost(&plan).is_empty(), "{failure:?}");
            if !there {
                fs::remove_file(disk.at("a/one")).unwrap();
            }
            let progress = Progress::default();

            let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

            let gone = !disk.at("b/dir").exists();
            assert_eq!(gone, there, "{failure:?}: {:?}", done.results);
        }
    }
}

/// `b/two` set aside, with `c/three` to stand for it.
fn keeper_with_one_more_name(name: &str) -> (Disk, Operated<PathBuf>) {
    let (mut disk, first) = three();
    fs::hard_link(disk.at(name), disk.at("0")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    (disk, first)
}

/// The tree gives the size of a file to one of its names, which can be the new one.
#[test]
fn one_more_name_takes_nothing_from_a_copy_or_an_item() {
    for name in ["c/three", "b/two"] {
        let (disk, first) = keeper_with_one_more_name(name);
        assert_eq!(disk.tree.totals(disk.node(name)).logical, 0, "{name}");
        let plan = review(&disk, &first);
        assert!(lost(&plan).is_empty(), "{name}");
        let progress = Progress::default();

        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

        assert!(
            matches!(done.results[0].status, Status::Deleted),
            "{name}: {:?}",
            done.results
        );
        assert!(!disk.at("b/two").exists() && disk.at("c/three").exists());
    }
}

#[test]
fn one_more_name_of_a_file_takes_nothing_from_its_folder() {
    let (mut disk, groups) = twin_folders();
    let first = set_aside(&mut disk, &groups, &["q/two/f"], &["f"]);
    fs::hard_link(disk.at("p/one/f"), disk.at("0")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();

    let plan = review(&disk, &first);

    assert!(lost(&plan).is_empty());
}

#[test]
fn a_folder_in_which_a_file_was_changed_is_no_copy() {
    let (mut disk, groups) = twin_folders();
    let first = set_aside(&mut disk, &groups, &["q/two/f"], &["f"]);
    fs::write(disk.at("p/one/f"), TEXT.to_uppercase()).unwrap();
    let file = OpenOptions::new().write(true).open(disk.at("p/one/f"));
    let before = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    file.unwrap().set_modified(before).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["q/two/f"]]);
}

/// Reads as the disk does, and then cannot tell what it read.
struct Untold<'a>(DupeSource<'a>);

impl Source for Untold<'_> {
    type File = DupeFile;

    fn open(&self, node: NodeId) -> io::Result<DupeFile> {
        self.0.open(node)
    }

    fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
        self.0.stamp(file)
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        self.0.modified(stamp)
    }

    fn lasting_id(&self, file_id: u64) -> bool {
        self.0.lasting_id(file_id)
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.0.list(node)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        self.0.has_extra_data(node)
    }
}

impl Reading for Untold<'_> {
    fn watch(&self, _: NodeId) {}

    fn read_as(&self, _: NodeId) -> Option<Stamped> {
        None
    }
}

#[test]
fn a_duplicate_of_which_the_read_tells_nothing_stays_and_is_read_again() {
    let (disk, first) = duplicate();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let source = Untold(DupeSource::new(&disk.win, &disk.tree));

    let done = delete_from(plan, with(&disk, &progress), &source).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why:?}");
    let left: Vec<String> = done.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["b/two"]);
    assert!(disk.at("b/two").exists());
}

#[test]
fn a_new_scan_of_the_folder_serves_as_well() {
    let (mut disk, first) = three();
    fs::remove_file(disk.at("c/three")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["b/two"]]);
}

#[test]
fn after_a_new_scan_the_copy_that_stays_lets_the_item_go() {
    let (mut disk, first) = three();
    (disk.tree, disk.win) = disk.scanned_again();
    let plan = review(&disk, &first);
    assert!(lost(&plan).is_empty());
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(
        matches!(done.results[0].status, Status::Deleted),
        "{:?}",
        done.results
    );
    assert!(!disk.at("b/two").exists() && disk.at("c/three").exists());
}

#[test]
fn an_item_that_is_no_duplicate_is_deleted_whatever_became_of_the_moved_ones() {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("x", "no duplicate")]);
    let groups = disk.groups();
    let moved = disk.node("a/one");
    let first = set_aside(&mut disk, &groups, &["a/one", "x"], &["x"]);
    let file_id = disk.tree.file_id(disk.node("x"));
    disk.tree.apply(&[Change::Remove { file_id }]);
    fs::write(disk.at("filler"), "filler").unwrap();
    found(&mut disk, &["filler"]);
    found(&mut disk, &["x"]);
    assert_eq!(disk.node("x"), moved);
    let plan = review(&disk, &first);
    assert!(lost(&plan).is_empty());
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(
        matches!(done.results[0].status, Status::Deleted),
        "{:?}",
        done.results
    );
    assert!(!disk.at("x").exists() && disk.at("b/two").exists());
}

#[test]
fn a_file_with_the_id_of_a_moved_copy_does_not_stand_for_the_item() {
    let (mut disk, first) = three();
    let moved = disk.node("c/three");
    remove(&mut disk, "c/three");
    fs::write(disk.at("stranger"), TEXT).unwrap();
    found(&mut disk, &["stranger"]);
    assert_eq!(disk.node("stranger"), moved);

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["b/two"]]);
}

#[test]
fn a_platform_of_another_folder_or_scan_is_refused() {
    let (disk, first) = too_large();
    let (other, _) = too_large();
    let guard = Guard::new(&disk.tree, &[]).unwrap();

    // Of another folder, and of another scan than the tree's.
    for platform in [&other.win, &disk.scanned_again().1] {
        let Err(error) = first.review_again(&guard, platform, &[0], &Progress::default()) else {
            panic!("reviewed");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    }

    let plan = review(&disk, &first);
    let progress = Progress::default();
    let mut given = with(&disk, &progress);
    given.stand = other.stand(&[], &[]);

    let error = delete(&disk, plan, given).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    whole(&disk);
}

#[test]
fn a_duplicate_written_to_after_its_check_stays() {
    let (disk, first) = duplicate();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let item = disk.at("b/two");
    let with = with(&disk, &progress);
    // At the first opening of the item after the copy that stays was: the check is over.
    let mut kept = false;
    let mut written = false;
    *with.stand.opening.borrow_mut() = Some(Box::new(|path| {
        kept |= path.ends_with("one");
        if kept && !written && path.ends_with("two") {
            rewrite(&item);
            written = true;
        }
    }));

    let done = delete(&disk, plan, with).unwrap();

    let Status::Failed(Failure::Other(why)) = &done.results[0].status else {
        panic!("{:?}", done.results);
    };
    assert!(why.contains("since it was read"), "{why}");
    assert_eq!(
        fs::read_to_string(disk.at("b/two")).unwrap().len(),
        TEXT.len()
    );
    assert_eq!(done.freed, 0);
    let left: Vec<String> = done.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["b/two"]);
}

#[test]
fn only_the_groups_that_are_touched_are_noted_and_each_folder_is_asked_for_once() {
    const DEPTH: usize = 40;
    const GROUPS: usize = 40;
    let deep = format!("p{}", "/a".repeat(DEPTH));
    let paths: Vec<String> = (0..2 * GROUPS).map(|n| format!("{deep}/{n}")).collect();
    let files: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), TEXT)).collect();
    let mut disk = Disk::new(&files);
    let group = disk.groups().remove(0);
    // Something with no place in the tree, which one group names too.
    let parent_id = 0x7777_0000_0001;
    disk.tree.apply(&[Change::Set(OwnedRecord {
        file_id: 0x7777_0000_0002,
        links: vec![OwnedLink {
            parent_id,
            name: b"lost".to_vec(),
        }],
        logical: 1,
        allocated: 1,
        modified: 0,
        flags: Flags::default(),
    })]);
    let orphans = disk.tree.orphans().expect("an orphan");
    let orphan = disk.tree.children(orphans).next().unwrap();
    let nodes: Vec<NodeId> = paths.iter().map(|path| disk.node(path)).collect();
    let mut groups: Vec<Group> = nodes
        .chunks(2)
        .map(|pair| Group {
            members: pair.to_vec(),
            keep: pair[1],
            ..group.clone()
        })
        .collect();
    groups[0].members.push(orphan);
    disk.as_found(&mut groups);
    let plan = disk.plan(&[paths[0].as_str()], &[]);
    let asked = Cell::new(0);
    WAYS_UP.set(0);

    let parent_of = |node| {
        asked.set(asked.get() + 1);
        disk.tree.parent(node)
    };
    let mut entries = Entries::new(&disk.tree, |_| true, false, false);
    let noted = Noted::of(plan.items(), &groups, parent_of, &mut entries);

    assert_eq!(noted.len(), (1, 2));
    // Each file once, and each folder once or twice.
    assert!(asked.get() <= 2 * GROUPS + 3 * DEPTH, "{}", asked.get());
    // Each folder on the way to the members is listed once, and no other.
    let again = noted.find(plan.items(), &mut entries);
    assert_eq!(again.listed, DEPTH + 2);
    // The way up from each member of the group, when it was noted and as one that stays.
    assert!(WAYS_UP.get() <= 4, "{}", WAYS_UP.get());
}

#[test]
fn a_folder_chosen_whole_that_holds_the_last_copy_is_told() {
    let mut disk = Disk::new(&[("p/dir/a", TEXT), ("p/dir/own", "own"), ("q/b", TEXT)]);
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
    remove(&mut disk, "q/b");

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["p/dir"]]);
}

/// Two folders that hold the same, the first of them in a folder with more.
fn twin_folders() -> (Disk, Vec<Group>) {
    let other = "and something else in both folders";
    let disk = Disk::new(&[
        ("p/one/f", TEXT),
        ("p/one/g", other),
        ("p/own", "own"),
        ("q/two/f", TEXT),
        ("q/two/g", other),
    ]);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1, "only the folders are a group");
    (disk, groups)
}

#[test]
fn a_folder_with_an_entry_taken_inside_it_is_no_copy() {
    let (mut disk, groups) = twin_folders();
    let first = set_aside(&mut disk, &groups, &["p", "q/two/f"], &["two/f"]);

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["q/two/f"]]);
}

/// The folder that the items are in is no longer the one that was noted, and they take from the
/// group all the same.
#[test]
fn items_inside_a_member_folder_that_changed_still_take_from_its_group() {
    let (mut disk, groups) = twin_folders();
    let chosen = ["p", "q/two/g", "q/two/f"];
    let first = set_aside(&mut disk, &groups, &chosen, &["two/f"]);

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["q/two/f"]]);
}

#[test]
fn items_inside_a_member_folder_lose_nothing_while_the_other_stays() {
    let (mut disk, groups) = twin_folders();
    let first = set_aside(&mut disk, &groups, &["q/two/g", "q/two/f"], &["two/f"]);

    let plan = review(&disk, &first);

    assert!(lost(&plan).is_empty());
}

#[test]
fn a_member_folder_out_of_which_something_was_moved_is_no_whole_copy() {
    let (mut disk, groups) = twin_folders();
    let first = set_aside(&mut disk, &groups, &["p", "q/two/g"], &["p"]);
    assert!(!disk.at("q/two/g").exists());

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan), [["p"]]);
}

#[test]
fn several_items_of_one_group_list_it_once() {
    let files = [
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("c/three", TEXT),
        ("d/four", TEXT),
    ];
    let mut disk = Disk::new(&files);
    let groups = disk.groups();
    let chosen = ["a/one", "b/two", "c/three"];
    let first = set_aside(&mut disk, &groups, &chosen, &["one", "two", "three"]);
    remove(&mut disk, "d/four");

    let plan = review(&disk, &first);

    assert_eq!(plan.plan().items().len(), 3);
    assert_eq!(lost(&plan), [chosen]);
}

/// The disk as it is read, but `folder` takes the place of `there` when `item` is opened, and
/// stays there.
struct Swapped<'a> {
    inner: DupeSource<'a>,
    item: NodeId,
    there: PathBuf,
    folder: PathBuf,
    swapped: &'a AtomicBool,
}

impl Source for Swapped<'_> {
    type File = DupeFile;

    fn open(&self, node: NodeId) -> io::Result<DupeFile> {
        if node == self.item && !self.swapped.load(Ordering::Relaxed) {
            fs::rename(&self.there, self.there.with_extension("away"))?;
            fs::rename(&self.folder, &self.there)?;
            self.swapped.store(true, Ordering::Relaxed);
        }
        self.inner.open(node)
    }

    fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
        self.inner.stamp(file)
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        self.inner.modified(stamp)
    }

    fn lasting_id(&self, file_id: u64) -> bool {
        self.inner.lasting_id(file_id)
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.inner.list(node)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        self.inner.has_extra_data(node)
    }
}

impl Reading for Swapped<'_> {
    fn watch(&self, node: NodeId) {
        self.inner.watch(node);
    }

    fn read_as(&self, node: NodeId) -> Option<Stamped> {
        self.inner.read_as(node)
    }
}

/// Where ids do not stay with their files, size and date are all that tells which file is read
/// as a duplicate.
#[test]
fn what_is_read_as_the_duplicate_is_what_is_deleted() {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT)]);
    disk.win.forget_lasting();
    let mut groups = disk.groups();
    groups[0].keep = disk.node("a/one");
    let first = set_aside(&mut disk, &groups, &["b/two"], &["two"]);
    // A true duplicate in a folder of its own, with the date of the item, which then holds
    // something else under the same size and date.
    let folder = disk.temp.path().join("other");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("two"), TEXT).unwrap();
    let written = fs::metadata(disk.at("b/two")).unwrap().modified().unwrap();
    let file = OpenOptions::new().write(true).open(folder.join("two"));
    file.unwrap().set_modified(written).unwrap();
    let plan = review(&disk, &first);
    rewrite(&disk.at("b/two"));
    let progress = Progress::default();
    let swapped = AtomicBool::new(false);
    let there = disk.at("b");
    let back = Cell::new(false);
    let with = with(&disk, &progress);
    let source = Swapped {
        inner: DupeSource::new(&disk.win, &disk.tree),
        item: disk.node("b/two"),
        there: disk.at("b"),
        folder: folder.clone(),
        swapped: &swapped,
    };
    // Back before the item is opened to be deleted.
    *with.stand.opening.borrow_mut() = Some(Box::new(|path| {
        if !back.get() && path.ends_with("two") && swapped.load(Ordering::Relaxed) {
            fs::rename(&there, &folder).unwrap();
            fs::rename(there.with_extension("away"), &there).unwrap();
            back.set(true);
        }
    }));

    let done = delete_from(plan, with, &source).unwrap();

    assert!(swapped.load(Ordering::Relaxed));
    assert!(back.get(), "{:?}", done.results);
    let Status::Failed(Failure::Other(why)) = &done.results[0].status else {
        panic!("{:?}", done.results);
    };
    assert!(why.contains("since it was read"), "{why}");
    assert!(disk.at("b/two").exists() && folder.join("two").exists());
    assert_eq!(done.freed, 0);
}
