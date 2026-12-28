//! What is asked before anything is done: that the plan and the freeing are those of this disk,
//! and that the protected places still allow the plan.

use unhoard_actions::{Place, PlaceKind};

use super::*;

/// Two folders with the same in them, each as a disk of its own.
fn two() -> (Disk, Disk) {
    let files = [("p/dir/a", "aaaa"), ("q/x", "xxxx")];
    (Disk::new(&files), Disk::new(&files))
}

fn checked(
    disk: &Disk,
    plan: &Plan<'_>,
    stand: &Stand<'_>,
    places: io::Result<Vec<Place>>,
) -> io::Result<Operated<PathBuf>> {
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let folder = disk.data();
    operate_checked(
        plan,
        &parts,
        &[],
        |_, _| places,
        &folder,
        &Progress::default(),
    )
}

fn in_the_bin(disk: &Disk) -> usize {
    fs::read_dir(disk.temp.path().join("bin")).unwrap().count()
}

/// Nothing moved, and nothing made for the log.
#[track_caller]
fn nothing_done(disk: &Disk) {
    assert!(disk.at("p/dir/a").exists() && disk.at("q/x").exists());
    assert_eq!(in_the_bin(disk), 0);
    assert!(!disk.temp.path().join("data/Unhoard").exists());
}

#[test]
fn a_plan_of_another_disk_is_refused() {
    let (disk, other) = two();
    let plan = disk.plan(&["p/dir"], &[]);

    let error = checked(&disk, &plan, &other.stand(&[], &[]), Ok(Vec::new())).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    nothing_done(&disk);
    nothing_done(&other);
}

#[test]
fn a_place_that_is_protected_now_refuses_the_whole_operation() {
    let (disk, _) = two();
    let plan = disk.plan(&["q/x", "p/dir"], &[]);
    let place = Place {
        node: disk.node("p"),
        kind: PlaceKind::Locked,
    };

    let error = checked(&disk, &plan, &disk.stand(&[], &[]), Ok(vec![place])).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    let path = disk.at("p").join("dir");
    assert!(
        error.to_string().contains(path.to_str().unwrap()),
        "{error}"
    );
    nothing_done(&disk);
}

#[test]
fn places_that_cannot_be_read_refuse() {
    let (disk, _) = two();
    let plan = disk.plan(&["p/dir"], &[]);

    let why = io::Error::other("Windows does not say");
    let error = checked(&disk, &plan, &disk.stand(&[], &[]), Err(why)).unwrap_err();

    assert_eq!(error.to_string(), "Windows does not say");
    nothing_done(&disk);
}

#[test]
fn a_place_that_only_warns_now_does_not_stop() {
    let (disk, _) = two();
    let plan = disk.plan(&["p/dir"], &[]);
    let place = Place {
        node: disk.node("p"),
        kind: PlaceKind::Synced,
    };

    let done = checked(&disk, &plan, &disk.stand(&[], &[]), Ok(vec![place])).unwrap();

    assert_eq!(in_bin(done.outcome()), 1);
}

#[test]
fn what_another_disk_put_in_its_bin_is_not_freed() {
    let (disk, other) = two();
    let operated = disk.operated(&disk.plan(&["p/dir"], &[]), &[]);
    let logged = fs::read(disk.journal()).unwrap();

    let released = disk.free_on(operated, &other.stand(&[], &[]));

    let Some(Stop::Ledger { error, .. }) = &released.stopped else {
        panic!("{:?}", released.stopped);
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    assert_eq!(released.freed, 0);
    assert!(matches!(released.results[0].status, Status::NotReached));
    assert_eq!(released.left.outcome().bin.items().len(), 1);
    assert_eq!(in_the_bin(&disk), 1);
    assert_eq!(fs::read(disk.journal()).unwrap(), logged);
    // By the one that put it there it is freed all the same.
    let freed = disk.free(released.left);
    assert!(matches!(freed.results[0].status, Status::Deleted));
}

#[test]
fn without_a_folder_for_the_log_nothing_is_freed_and_the_reason_is_told() {
    let (disk, _) = two();
    let operated = disk.operated(&disk.plan(&["p/dir"], &[]), &[]);
    let missing = log_folder_of(None).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);

    let stand = disk.stand(&[], &[]);
    let consent = Irrevocable::confirmed_by_user();
    let released = free_with(
        operated,
        consent,
        &stand,
        Err(missing),
        &Progress::default(),
    );

    let Some(Stop::Ledger { error, .. }) = &released.stopped else {
        panic!("{:?}", released.stopped);
    };
    assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
    assert_eq!(in_the_bin(&disk), 1);
}

#[test]
fn a_plan_of_an_earlier_scan_of_the_same_folder_is_refused() {
    let (disk, _) = two();
    let plan = disk.plan(&["p/dir"], &[]);
    let (_tree, win) = disk.scanned_again();
    let mut stand = disk.stand(&[], &[]);
    stand.win = &win;

    let error = checked(&disk, &plan, &stand, Ok(Vec::new())).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    nothing_done(&disk);
}

#[test]
fn the_same_tree_brought_up_to_date_is_still_acted_on() {
    let (mut disk, _) = two();
    let first = disk.operated(&disk.plan(&["q/x"], &[]), &[]);
    let changes = first.outcome().changes.clone();
    disk.tree.apply(&changes);
    let plan = disk.plan(&["p/dir"], &[]);

    let done = checked(&disk, &plan, &disk.stand(&[], &[]), Ok(Vec::new())).unwrap();

    assert_eq!(in_bin(done.outcome()), 1);
    assert!(!disk.at("p/dir").exists());
}

#[test]
fn what_was_put_in_the_bin_is_freed_after_the_folder_is_scanned_again() {
    let (disk, other) = two();
    let operated = disk.operated(&disk.plan(&["p/dir"], &[]), &[]);
    let (_tree, win) = disk.scanned_again();

    let refused = disk.free_on(operated, &other.stand(&[], &[]));
    assert!(matches!(refused.stopped, Some(Stop::Ledger { .. })));
    assert_eq!(in_the_bin(&disk), 1);

    let mut stand = disk.stand(&[], &[]);
    stand.win = &win;
    let released = disk.free_on(refused.left, &stand);

    assert!(released.stopped.is_none(), "{:?}", released.stopped);
    assert!(matches!(released.results[0].status, Status::Deleted));
    assert_eq!(in_the_bin(&disk), 0);
}
