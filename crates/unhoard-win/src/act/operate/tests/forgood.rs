//! Deleting for good what the Bin did not take, after the second review.

use unhoard_actions::{FinalPlan, Logged, Place, PlaceKind, review_set_aside};
use unhoard_core::change::{OwnedLink, OwnedRecord};

use std::sync::atomic::{AtomicBool, Ordering};

use unhoard_dupes::Stamp;

use super::super::forgood::Reading;
use super::super::notes::Noted;
use crate::act::DupeFile;
use crate::act::item::Stamped;

use super::*;

/// Carries out a plan of `chosen`, out of the duplicates in `groups`, on a Bin that takes none
/// of those in `refused`, and brings the tree up to date.
fn set_aside(
    disk: &mut Disk,
    groups: &[Group],
    chosen: &[&str],
    refused: &[&str],
) -> Operated<PathBuf> {
    let plan = disk.plan(chosen, &[]);
    let stand = disk.stand(refused, &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let done = operate_with(&plan, &parts, groups, &disk.data(), &Progress::default()).unwrap();
    drop((plan, stand, source));
    let outcome = done.outcome();
    let set_aside = outcome.set_aside.len();
    assert!(set_aside >= refused.len(), "{:?}", outcome.results);
    disk.tree.apply(&outcome.changes);
    done
}

fn review<'d>(disk: &'d Disk, first: &Operated<PathBuf>) -> FinalPlan<'d> {
    let guard = Guard::new(&disk.tree, &[]).unwrap();
    review_set_aside(&guard, &first.outcome().set_aside, &disk.stand(&[], &[]))
}

/// What to do the deletion with, besides the plan.
struct With<'a> {
    stand: Stand<'a>,
    first: &'a Operated<PathBuf>,
    places: Vec<Place>,
    folder: PathBuf,
    progress: &'a Progress,
}

fn with<'a>(disk: &'a Disk, first: &'a Operated<PathBuf>, progress: &'a Progress) -> With<'a> {
    With {
        stand: disk.stand(&[], &[]),
        first,
        places: Vec::new(),
        folder: disk.data(),
        progress,
    }
}

fn delete(disk: &Disk, plan: FinalPlan<'_>, with: With<'_>) -> io::Result<Outcome<PathBuf>> {
    let source = DupeSource::new(&disk.win, &disk.tree);
    delete_from(plan, with, &source)
}

fn delete_from<S: Reading>(
    plan: FinalPlan<'_>,
    with: With<'_>,
    source: &S,
) -> io::Result<Outcome<PathBuf>> {
    let parts = Parts {
        platform: &with.stand,
        source,
        archive: &ArchivePlatform,
    };
    delete_checked(
        plan,
        Irrevocable::confirmed_by_user(),
        &parts,
        with.first,
        |_, _| Ok(with.places),
        &with.folder,
        with.progress,
    )
}

/// The groups that the second review lists, each by the items that take from it.
fn lost(plan: &FinalPlan<'_>, first: &Operated<PathBuf>) -> Vec<Vec<String>> {
    let groups = left_without_copy_for_good(plan, first).unwrap();
    groups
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

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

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

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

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

#[test]
fn a_copy_that_is_gone_keeps_its_item() {
    let (mut disk, first) = duplicate();
    fs::remove_file(disk.at("a/one")).unwrap();
    let gone = disk.tree.file_id(disk.node("a/one"));
    disk.tree.apply(&[Change::Remove { file_id: gone }]);
    let plan = review(&disk, &first);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why:?}");
    assert!(disk.at("b/two").exists());
}

#[test]
fn the_copy_cannot_be_written_to_while_the_item_is_deleted() {
    let (disk, first) = duplicate();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let kept = disk.at("a/one");
    let seen = Cell::new(None);
    let with = with(&disk, &first, &progress);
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
    assert_eq!(plan.items().len(), 2);
    let logged_before = fs::read(disk.journal()).unwrap();
    let progress = Progress::default();
    let mut with = with(&disk, &first, &progress);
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
fn a_final_plan_of_another_tree_is_refused() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    let (_tree, win) = disk.scanned_again();
    let progress = Progress::default();
    let mut with = with(&disk, &first, &progress);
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

    delete(&disk, plan, with(&disk, &first, &progress)).unwrap_err();

    whole(&disk);
}

#[test]
fn a_log_inside_what_is_deleted_is_refused() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let mut with = with(&disk, &first, &progress);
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
        .items()
        .iter()
        .map(|item| names_of(&owned(&disk.tree.path(item.node))))
        .collect();
    let progress = Progress::default();
    let with = with(&disk, &first, &progress);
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

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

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

    assert_eq!(lost(&plan, &first), [["b/two"]]);
}

#[test]
fn a_copy_that_stays_is_not_lost_with_the_second_review() {
    let (disk, first) = three();

    let plan = review(&disk, &first);

    assert!(lost(&plan, &first).is_empty());
}

/// Tells the tree of the files at `paths`, as a scan finds them now.
fn found(disk: &mut Disk, paths: &[&str]) {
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

    assert_eq!(lost(&plan, &first), [["p/b"]]);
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

    assert_eq!(plan.items().len(), 1);
    assert_eq!(lost(&plan, &first), [["p/b"]]);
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
    assert!(lost(&plan, &first).is_empty());
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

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
    assert_eq!(lost(&plan, &first), [["b/two"]]);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why:?}");
    assert!(disk.at("b/two").exists());
}

/// Written to since the first operation, and set aside again as it is now: it is not the
/// duplicate that the first one noted, also while another copy stays.
#[test]
fn a_duplicate_that_is_no_longer_as_noted_stays() {
    let (mut disk, first) = three();
    fs::write(disk.at("b/two"), "not the same any more, and longer too").unwrap();
    let file_id = disk.tree.file_id(disk.node("b/two"));
    disk.tree.apply(&[Change::Remove { file_id }]);
    found(&mut disk, &["b/two"]);
    let again = set_aside(&mut disk, &[], &["b/two"], &["two"]);
    let plan = review(&disk, &again);
    assert_eq!(plan.items().len(), 1);
    assert_eq!(lost(&plan, &first), [["b/two"]]);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why:?}");
    assert!(disk.at("b/two").exists());
}

#[test]
fn another_operation_on_the_same_tree_is_refused() {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("x", "x"), ("y", "y")]);
    let groups = disk.groups();
    let earlier = set_aside(&mut disk, &groups, &["x"], &["x"]);
    let first = set_aside(&mut disk, &groups, &["b/two"], &["two"]);
    let later = set_aside(&mut disk, &groups, &["y"], &["y"]);

    for other in [&earlier, &later] {
        let plan = review(&disk, &first);
        let error = left_without_copy_for_good(&plan, other).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        let progress = Progress::default();

        let error = delete(&disk, plan, with(&disk, other, &progress)).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(disk.at("b/two").exists());
    }
}

#[test]
fn a_new_scan_of_the_folder_serves_as_well() {
    let (mut disk, first) = three();
    fs::remove_file(disk.at("c/three")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan, &first), [["b/two"]]);
}

#[test]
fn after_a_new_scan_the_copy_that_stays_lets_the_item_go() {
    let (mut disk, first) = three();
    (disk.tree, disk.win) = disk.scanned_again();
    let plan = review(&disk, &first);
    assert!(lost(&plan, &first).is_empty());
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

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
    assert!(lost(&plan, &first).is_empty());
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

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
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &first, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why:?}");
    assert!(disk.at("b/two").exists());
}

#[test]
fn the_first_operation_of_another_folder_is_refused() {
    let (disk, first) = too_large();
    let (_other, another) = too_large();
    let plan = review(&disk, &first);
    let progress = Progress::default();

    let error = delete(&disk, plan, with(&disk, &another, &progress)).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    whole(&disk);
}

#[test]
fn a_duplicate_written_to_after_its_check_stays() {
    let (disk, first) = duplicate();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let item = disk.at("b/two");
    let with = with(&disk, &first, &progress);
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
    let disk = Disk::new(&files);
    let group = disk.groups().remove(0);
    let nodes: Vec<NodeId> = paths.iter().map(|path| disk.node(path)).collect();
    let groups: Vec<Group> = nodes
        .chunks(2)
        .map(|pair| Group {
            members: pair.to_vec(),
            keep: pair[1],
            ..group.clone()
        })
        .collect();
    let plan = disk.plan(&[paths[0].as_str()], &[]);
    let asked = Cell::new(0);

    let parent_of = |node| {
        asked.set(asked.get() + 1);
        disk.tree.parent(node)
    };
    let noted = Noted::of(&disk.tree, plan.items(), &groups, |_| true, parent_of);

    assert_eq!(noted.len(), 1);
    // Each file once, and each folder once or twice.
    assert!(asked.get() <= 2 * GROUPS + 3 * DEPTH, "{}", asked.get());
}

#[test]
fn a_folder_chosen_whole_that_holds_the_last_copy_is_told() {
    let mut disk = Disk::new(&[("p/dir/a", TEXT), ("p/dir/own", "own"), ("q/b", TEXT)]);
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
    remove(&mut disk, "q/b");

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan, &first), [["p/dir"]]);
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

    assert_eq!(lost(&plan, &first), [["q/two/f"]]);
}

/// The folder that the items are in is no longer the one that was noted, and they take from the
/// group all the same.
#[test]
fn items_inside_a_member_folder_that_changed_still_take_from_its_group() {
    let (mut disk, groups) = twin_folders();
    let chosen = ["p", "q/two/g", "q/two/f"];
    let first = set_aside(&mut disk, &groups, &chosen, &["two/f"]);

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan, &first), [["q/two/f"]]);
}

#[test]
fn items_inside_a_member_folder_lose_nothing_while_the_other_stays() {
    let (mut disk, groups) = twin_folders();
    let first = set_aside(&mut disk, &groups, &["q/two/g", "q/two/f"], &["two/f"]);

    let plan = review(&disk, &first);

    assert!(lost(&plan, &first).is_empty());
}

#[test]
fn a_member_folder_out_of_which_something_was_moved_is_no_whole_copy() {
    let (mut disk, groups) = twin_folders();
    let first = set_aside(&mut disk, &groups, &["p", "q/two/g"], &["p"]);
    assert!(!disk.at("q/two/g").exists());

    let plan = review(&disk, &first);

    assert_eq!(lost(&plan, &first), [["p"]]);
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

    assert_eq!(plan.items().len(), 3);
    assert_eq!(lost(&plan, &first), [chosen]);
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
    let (mut disk, first) = duplicate();
    disk.win.forget_lasting();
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
    let mut back = false;
    let with = with(&disk, &first, &progress);
    let source = Swapped {
        inner: DupeSource::new(&disk.win, &disk.tree),
        item: disk.node("b/two"),
        there: disk.at("b"),
        folder: folder.clone(),
        swapped: &swapped,
    };
    // Back before the item is opened to be deleted.
    *with.stand.opening.borrow_mut() = Some(Box::new(|path| {
        if !back && path.ends_with("two") && swapped.load(Ordering::Relaxed) {
            fs::rename(&there, &folder).unwrap();
            fs::rename(there.with_extension("away"), &there).unwrap();
            back = true;
        }
    }));

    let done = delete_from(plan, with, &source).unwrap();

    assert!(swapped.load(Ordering::Relaxed));
    assert!(disk.at("b/two").exists(), "{:?}", done.results);
    assert!(folder.join("two").exists(), "{:?}", done.results);
    assert_eq!(done.freed, 0);
}
