//! What stands for an original while it is moved.

use std::rc::Rc;

use super::*;
use crate::act::hooks::forget;
use crate::act::item::Same;
use crate::act::{Step, at, forget_ids};
use crate::junction::turn_into_junction;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES};

/// The same scenarios as `zipped` and `deduplicated`, with `during` run right before the move.
fn moved_while(during: impl Fn(&Path) + Copy) {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stands = disk.at("p/dir.zip");
    let stand = disk.stand(&[], &[]);
    *stand.moving.borrow_mut() = Some(Box::new(|| during(&stands)));
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );
    assert!(stand.moving.borrow().is_none(), "{:?}", outcome.results);

    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    let stands = disk.at("a/one");
    let stand = disk.stand(&[], &[]);
    *stand.moving.borrow_mut() = Some(Box::new(|| during(&stands)));
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &groups,
        &Progress::default(),
    );
    assert!(stand.moving.borrow().is_none(), "{:?}", outcome.results);
}

#[test]
fn what_stands_for_an_item_cannot_be_changed_while_the_item_is_moved() {
    moved_while(|stands| assert_eq!(open_to_change(stands), [""; 0], "{stands:?}"));
}

#[test]
fn what_stands_for_an_item_cannot_be_changed_while_the_item_is_deleted() {
    for Moved { disk, done, stands } in [zipped(), deduplicated()] {
        let seen = RefCell::new(None);
        let stand = disk.stand(&[], &[]);
        *stand.deleting.borrow_mut() = Some(Box::new(|| {
            *seen.borrow_mut() = Some(open_to_change(&stands));
        }));

        let freed = disk.free_on(done, &stand);

        assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
        assert_eq!(seen.take(), Some(Vec::new()), "{stands:?}");
    }
}

#[test]
fn a_file_that_came_in_after_the_last_listing_stays_in_the_bin() {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &[]);
    let late = disk.at("p/dir/late");
    *stand.moving.borrow_mut() = Some(Box::new(|| fs::write(late, "late").unwrap()));
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let done = operate_with(&plan, &parts, &[], &disk.data(), &Progress::default()).unwrap();
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);

    let freed = disk.free(done);

    assert!(
        matches!(
            freed.results[0].status,
            Status::Skipped(Skip::ContentChanged)
        ),
        "{:?}",
        freed.results
    );
    assert!(disk.temp.path().join("bin/0/late").exists());
}

#[test]
fn the_folders_of_a_copy_that_stays_are_held_while_the_other_is_moved() {
    let (disk, groups) = folder_and_its_twin();
    let removed = Cell::new(None);
    let empty = disk.at("a/empty");
    let stand = disk.stand(&[], &[]);
    *stand.moving.borrow_mut() = Some(Box::new(|| {
        removed.set(Some(fs::remove_dir(&empty).is_ok()));
    }));
    let plan = disk.plan(&["b"], &[]);
    disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &groups,
        &Progress::default(),
    );

    assert_eq!(removed.get(), Some(false));
}

/// `dir2` moved out of the scan, with a junction to it in its place.
fn behind_a_junction(disk: &Disk) {
    let (there, elsewhere) = (disk.at("dir2"), disk.temp.path().join("elsewhere"));
    fs::rename(&there, &elsewhere).unwrap();
    fs::create_dir(&there).unwrap();
    turn_into_junction(&there, &elsewhere);
}

/// `b` moved as a duplicate of a group that keeps `dir1`, and of one that keeps `dir2`.
fn kept_by_two(disk: &Disk, item: &str, keepers: [&str; 2]) {
    let found = disk.groups();
    let of_item = found
        .iter()
        .find(|group| group.members.contains(&disk.node(item)))
        .unwrap();
    let mut groups: Vec<Group> = keepers
        .iter()
        .map(|keeper| Group {
            members: vec![disk.node(keeper), disk.node(item)],
            keep: disk.node(keeper),
            ..of_item.clone()
        })
        .collect();
    disk.as_found(&mut groups);
    let plan = disk.plan(&[item], &[]);
    let done = disk.operated(&plan, &groups);
    drop(plan);
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);
    behind_a_junction(disk);

    let freed = disk.free(done);

    assert_eq!(deleted(&freed), 0, "{:?}", freed.results);
    assert!(
        matches!(&freed.results[0].status, Status::Skipped(Skip::Refused(why))
            if matches!(why.downcast_ref(), Some(Unkept::Copy { .. }))),
        "{:?}",
        freed.results
    );
}

#[test]
fn the_file_every_group_keeps_is_reached_with_no_link_on_the_way() {
    let disk = Disk::new(&[("dir1/one", TEXT), ("dir2/three", TEXT), ("b/two", TEXT)]);
    kept_by_two(&disk, "b/two", ["dir1/one", "dir2/three"]);
}

#[test]
fn the_folder_every_group_keeps_is_reached_with_no_link_on_the_way() {
    let disk = Disk::new(&[
        ("dir1/x/data", TEXT),
        ("dir2/x/data", TEXT),
        ("b/data", TEXT),
    ]);
    kept_by_two(&disk, "b", ["dir1/x", "dir2/x"]);
}

#[test]
fn a_folder_without_an_id_is_not_taken_for_another_one() {
    let temp = TempDir::new().unwrap();
    let (first, second) = (temp.path().join("first"), temp.path().join("second"));
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let open = |path: &Path| {
        let mut options = OpenOptions::new();
        options.read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        options.open(path).unwrap()
    };
    forget_ids(2);
    let noted = Seen::Folder {
        same: Same::of(&open(&first)).map_err(|error| error.to_string()),
        listing: Vec::new(),
    };

    let other = kept::unchanged(&noted, &open(&second));

    assert!(matches!(other, Err(Altered::Changed)), "{other:?}");
}

#[test]
fn what_is_held_is_asked_what_it_is_once_more() {
    let temp = TempDir::new().unwrap();
    let (empty, elsewhere) = (temp.path().join("empty"), temp.path().join("elsewhere"));
    fs::create_dir(&empty).unwrap();
    fs::create_dir(&elsewhere).unwrap();
    let mut options = OpenOptions::new();
    options
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    let asking = options.open(&empty).unwrap();
    at(Step::KindAsked, move || {
        turn_into_junction(&empty, &elsewhere)
    });

    let held = kept::grip(&asking, false, true);

    assert!(matches!(held, Err(Altered::Changed)), "{held:?}");
}

/// A copy can hold very many entries, and each is opened.
#[test]
fn cancel_is_answered_while_a_copy_is_held() {
    const FILES: usize = 10;
    let files: Vec<(String, String)> = (0..FILES)
        .flat_map(|number| {
            ["a", "b"].map(|folder| (format!("{folder}/{number}"), number.to_string()))
        })
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (&**p, &**c)).collect();
    let cancel_at_the_third = || {
        let progress = Rc::new(Progress::default());
        let cancel = Rc::clone(&progress);
        at(Step::KindAsked, || ());
        at(Step::KindAsked, || ());
        at(Step::KindAsked, move || cancel.cancel());
        at(Step::KindAsked, || ());
        progress
    };
    let disk = Disk::new(&files);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    let stays = groups[0].keep == disk.node("a");
    let chosen = if stays { "b" } else { "a" };
    let plan = disk.plan(&[chosen], &[]);
    let stand = disk.stand(&[], &[]);

    let progress = cancel_at_the_third();
    let outcome = disk.operate_on(&plan, &stand, &Archives::default(), &groups, &progress);

    assert!(forget(Step::KindAsked));
    let status = &outcome.results[0].status;
    let cancelled = matches!(status, Status::Skipped(Skip::Cancelled));
    assert!(cancelled, "{status:?}");
    assert!(disk.at(chosen).exists());

    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
    let progress = cancel_at_the_third();
    let consent = Irrevocable::confirmed_by_user();
    let freed = free_with(done, consent, &stand, Ok(disk.data()), &progress);

    assert!(forget(Step::KindAsked));
    let status = &freed.results[0].status;
    let cancelled = matches!(status, Status::Skipped(Skip::Cancelled));
    assert!(cancelled, "{status:?}");
    // It is still in the Bin.
    assert_eq!(deleted(&disk.free(freed.left)), 1);
}
