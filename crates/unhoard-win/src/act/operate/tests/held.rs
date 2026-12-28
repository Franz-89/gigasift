//! What stands for an original while it is moved.

use super::*;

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
    let done = operate_with(&plan, &parts, &[], &disk.journal(), &Progress::default()).unwrap();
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
