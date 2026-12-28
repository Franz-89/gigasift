//! Deleting for good what the Bin did not take, after the second review.

use unhoard_actions::{FinalPlan, Logged, Place, PlaceKind, review_set_aside};

use super::*;

/// Carries out a plan of `chosen` on a Bin that takes none of those in `refused`, and brings the
/// tree up to date.
fn set_aside(disk: &mut Disk, chosen: &[&str], refused: &[&str]) -> Outcome<PathBuf> {
    let plan = disk.plan(chosen, &[]);
    let stand = disk.stand(refused, &[]);
    let done = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );
    drop((plan, stand));
    assert_eq!(done.set_aside.len(), refused.len(), "{:?}", done.results);
    disk.tree.apply(&done.changes);
    done
}

fn review<'d>(disk: &'d Disk, first: &Outcome<PathBuf>) -> FinalPlan<'d> {
    let guard = Guard::new(&disk.tree, &[]).unwrap();
    review_set_aside(&guard, &first.set_aside, &disk.stand(&[], &[]))
}

/// What to do the deletion with, besides the plan.
struct With<'a> {
    stand: Stand<'a>,
    groups: &'a [Group],
    places: Vec<Place>,
    folder: PathBuf,
    progress: &'a Progress,
}

fn with<'a>(disk: &'a Disk, groups: &'a [Group], progress: &'a Progress) -> With<'a> {
    With {
        stand: disk.stand(&[], &[]),
        groups,
        places: Vec::new(),
        folder: disk.data(),
        progress,
    }
}

fn delete(disk: &Disk, plan: FinalPlan<'_>, with: With<'_>) -> io::Result<Outcome<PathBuf>> {
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &with.stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    delete_checked(
        plan,
        Irrevocable::confirmed_by_user(),
        &parts,
        with.groups,
        |_, _| Ok(with.places),
        &with.folder,
        with.progress,
    )
}

/// A file and a folder that the Bin does not take, beside one that is left alone.
fn too_large() -> (Disk, Outcome<PathBuf>) {
    let mut disk = Disk::new(&[
        ("p/dir/a", "aaaa"),
        ("p/dir/sub/b", "bbbb"),
        ("q/x", "xxxx"),
        ("stays", "s"),
    ]);
    let chosen = ["q/x", "p/dir"];
    let first = set_aside(&mut disk, &chosen, &["x", "dir"]);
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

    let done = delete(&disk, plan, with(&disk, &[], &progress)).unwrap();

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
fn duplicate() -> (Disk, Vec<Group>, Outcome<PathBuf>) {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT)]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("a/one");
    let first = set_aside(&mut disk, &["b/two"], &["two"]);
    (disk, groups, first)
}

#[test]
fn a_copy_that_changed_keeps_its_item() {
    let (disk, groups, first) = duplicate();
    let plan = review(&disk, &first);
    rewrite(&disk.at("a/one"));
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &groups, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::Kept(_)), "{why:?}");
    assert!(disk.at("b/two").exists());
    assert_eq!(done.freed, 0);
    let left: Vec<String> = done.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["a/one"]);
}

#[test]
fn a_copy_that_is_gone_keeps_its_item() {
    let (mut disk, groups, first) = duplicate();
    fs::remove_file(disk.at("a/one")).unwrap();
    let gone = disk.tree.file_id(disk.node("a/one"));
    disk.tree.apply(&[Change::Remove { file_id: gone }]);
    let plan = review(&disk, &first);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &groups, &progress)).unwrap();

    let why = withheld(&done, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why:?}");
    assert!(disk.at("b/two").exists());
}

#[test]
fn the_copy_cannot_be_written_to_while_the_item_is_deleted() {
    let (disk, groups, first) = duplicate();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let kept = disk.at("a/one");
    let seen = Cell::new(None);
    let with = with(&disk, &groups, &progress);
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
    let mut with = with(&disk, &[], &progress);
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
    let mut with = with(&disk, &[], &progress);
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

    delete(&disk, plan, with(&disk, &[], &progress)).unwrap_err();

    whole(&disk);
}

#[test]
fn a_log_inside_what_is_deleted_is_refused() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let mut with = with(&disk, &[], &progress);
    with.folder = disk.at("p/dir");

    let error = delete(&disk, plan, with).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    assert_eq!(disk.names("p/dir"), ["a", "sub"]);
}

#[test]
fn cancelled_after_the_first_the_rest_stays() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    let progress = Progress::default();
    let with = with(&disk, &[], &progress);
    *with.stand.then.borrow_mut() = Some(Box::new(|| progress.cancel()));

    let done = delete(&disk, plan, with).unwrap();

    assert!(
        matches!(done.stopped, Some(Stop::Cancelled)),
        "{:?}",
        done.stopped
    );
    assert!(matches!(done.results[0].status, Status::Deleted));
    assert!(matches!(done.results[1].status, Status::NotReached));
    let left = [disk.at("q/x"), disk.at("p").join("dir")];
    assert_eq!(left.iter().filter(|path| path.exists()).count(), 1);
}

#[test]
fn an_item_changed_since_the_review_stays() {
    let (disk, first) = too_large();
    let plan = review(&disk, &first);
    fs::write(disk.at("q/x"), "written since the review").unwrap();
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &[], &progress)).unwrap();

    let statuses: Vec<_> = done.results.iter().map(|item| &item.status).collect();
    let changed = |status: &&Status| matches!(status, Status::Skipped(Skip::Changed));
    assert_eq!(
        statuses.iter().copied().filter(changed).count(),
        1,
        "{statuses:?}"
    );
    assert!(disk.at("q/x").exists() && !disk.at("p/dir").exists());
}

#[test]
fn a_copy_that_the_first_operation_moved_counts_as_lost() {
    let text = "another text that is there twice";
    let mut disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("d/first", text),
        ("d/second", text),
    ]);
    let groups = disk.groups();
    let of_one = disk.node("a/one");
    let index = |groups: &[Group]| groups.iter().position(|g| g.members.contains(&of_one));
    let lost_group = index(&groups).unwrap();
    // The other group goes whole, and the second review is not about it.
    let chosen = ["a/one", "b/two", "d/first", "d/second"];
    let first = set_aside(&mut disk, &chosen, &["two"]);

    let plan = review(&disk, &first);

    assert_eq!(left_without_copy_for_good(&plan, &groups), [lost_group]);
}

#[test]
fn a_copy_that_stays_is_not_lost_with_the_second_review() {
    let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("c/three", TEXT)]);
    let groups = disk.groups();
    let first = set_aside(&mut disk, &["a/one", "b/two"], &["two"]);

    let plan = review(&disk, &first);

    assert!(left_without_copy_for_good(&plan, &groups).is_empty());
}
