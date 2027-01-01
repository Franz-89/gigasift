//! What is asked before anything is done: that the plan and the freeing are those of this disk,
//! and that the protected places still allow the plan.

use gigasift_actions::{Place, PlaceKind, Warning};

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
    checked_with(disk, plan, stand, &[], places)
}

fn checked_with(
    disk: &Disk,
    plan: &Plan<'_>,
    stand: &Stand<'_>,
    groups: &[Group],
    places: io::Result<Vec<Place>>,
) -> io::Result<Operated<PathBuf>> {
    let places = || match &places {
        Ok(places) => Ok(places.clone()),
        Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
    };
    checked_by(disk, plan, stand, groups, places)
}

fn checked_by(
    disk: &Disk,
    plan: &Plan<'_>,
    stand: &Stand<'_>,
    groups: &[Group],
    places: impl Fn() -> io::Result<Vec<Place>>,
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
        groups,
        |_, _| places(),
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
    assert!(!disk.temp.path().join("data/Gigasift").exists());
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
    let why = NotBegun::of(&error);
    let protected = matches!(why, Some(NotBegun::Protected { node, .. })
        if *node == disk.node("p/dir"));
    assert!(protected, "{error:?}");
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

fn synced(disk: &Disk, path: &str) -> Place {
    Place {
        node: disk.node(path),
        kind: PlaceKind::Synced,
    }
}

/// The plan of `p/dir`, shown with what `places` say of it.
fn shown_with<'t>(disk: &'t Disk, places: &[Place]) -> Plan<'t> {
    let request = Request {
        node: disk.node("p/dir"),
        choice: Choice::Recycle,
    };
    Plan::new(&Guard::new(&disk.tree, places).unwrap(), &[request])
}

/// What was deleted there is deleted everywhere, and nobody was told.
#[test]
fn a_warning_that_the_plan_did_not_show_refuses_the_whole_operation() {
    let (disk, _) = two();
    let shown: [&[Place]; 2] = [&[], &[synced(&disk, "p")]];
    for (shown, now) in shown.into_iter().zip(["p", "p/dir"]) {
        let plan = shown_with(&disk, shown);
        let stand = disk.stand(&[], &[]);

        let places = Ok(vec![synced(&disk, now)]);
        let error = checked(&disk, &plan, &stand, places).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        let Some(NotBegun::Warned {
            node,
            path,
            warning,
        }) = NotBegun::of(&error)
        else {
            panic!("{error:?}");
        };
        assert_eq!(*node, disk.node("p/dir"));
        assert_eq!(*path, disk.at("p").join("dir"));
        assert_eq!(*warning, Warning::InSynced(disk.node(now)));
        nothing_done(&disk);
    }
}

/// To look at the duplicates among a million items takes a while.
#[test]
fn a_place_that_is_new_when_the_first_item_is_about_to_go_refuses_the_whole_operation() {
    for kind in [PlaceKind::Synced, PlaceKind::Locked] {
        let (disk, _) = two();
        let plan = shown_with(&disk, &[]);
        let asked = Cell::new(0);
        let places = || {
            asked.set(asked.get() + 1);
            // Which is what the plan is prepared after.
            let begun = disk.journal().exists();
            let place = Place {
                node: disk.node("p"),
                kind,
            };
            Ok(if begun { vec![place] } else { Vec::new() })
        };

        let error = checked_by(&disk, &plan, &disk.stand(&[], &[]), &[], places)
            .map(|done| done.outcome)
            .unwrap_err();

        let why = NotBegun::of(&error);
        let told = match kind {
            PlaceKind::Synced => matches!(why, Some(NotBegun::Warned { .. })),
            _ => matches!(why, Some(NotBegun::Protected { .. })),
        };
        assert!(told, "{error:?}");
        assert!(disk.at("p/dir/a").exists());
        assert_eq!((in_the_bin(&disk), asked.get()), (0, 2));
        assert!(read_journal(&disk.journal()).unwrap().operations.is_empty());
    }
}

#[test]
fn a_warning_that_was_shown_or_is_gone_stops_nothing() {
    for now in [true, false] {
        let (disk, _) = two();
        let place = synced(&disk, "p");
        let plan = shown_with(&disk, &[place]);
        let places = if now { vec![place] } else { Vec::new() };

        let done = checked(&disk, &plan, &disk.stand(&[], &[]), Ok(places)).unwrap();

        assert_eq!(in_bin(done.outcome()), 1);
    }
}

/// By their numbers its members would be other entries of this tree.
#[test]
fn duplicates_found_in_another_tree_are_refused() {
    let mut disk = Disk::new(&[("p/dir/a", TEXT), ("q/x", TEXT)]);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    (disk.tree, disk.win) = disk.scanned_again();
    let plan = disk.plan(&["q/x"], &[]);

    let told = left_without_copy(&disk.win, &plan, &groups).unwrap_err();
    let stand = disk.stand(&[], &[]);
    let begun = checked_with(&disk, &plan, &stand, &groups, Ok(Vec::new()));

    for error in [told, begun.unwrap_err()] {
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        let why = NotBegun::of(&error);
        assert!(matches!(why, Some(NotBegun::OtherSearch)), "{error:?}");
    }
    nothing_done(&disk);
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
