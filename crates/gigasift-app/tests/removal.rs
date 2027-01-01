#[path = "support/removal_fixture.rs"]
mod removal_fixture;

use std::cell::Cell;
use std::path::PathBuf;

use removal_fixture::{Disk, TestEngine};

use gigasift_actions::{
    Action, Choice, Guard, Irrevocable, ItemWarning, Kind, Place, PlaceKind, Plan, Reason, Refusal,
    Request, Shared, Status, Warning,
};

use gigasift_app::removal::{
    ItemFate, RemovalConsent, RemovalEngine, RemovalLocation, RemovalMode, RemovalResult,
    ZipRefusal, describe_final, describe_plan, execute_final, execute_review, has_all_names,
    item_status, prepare, review_set_aside, zip_space_needed, zip_space_warnings,
};
use gigasift_archive::ErrorKind;
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::{Method, Progress, ScanOutcome};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::TreeBuilder;
use gigasift_dupes::Group;

#[test]
fn cancel_keeps_the_window_responsive_and_stops_before_the_next_item() {
    let mut builder = TreeBuilder::new(1, b"root");
    for (id, name) in [(2, &b"binned"[..]), (3, b"aside"), (4, b"third")] {
        builder.add(&Record {
            file_id: id,
            links: &[Link { parent_id: 1, name }],
            flags: if id == 3 {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            allocated: Disk::state(id).logical,
            logical: Disk::state(id).logical,
            modified: 0,
        });
    }
    let scan = ScanOutcome {
        tree: builder.finish(),
        meta: SnapshotMeta {
            volume_id: 1,
            taken_at: 0,
            cursor: vec![],
        },
        method: Method::Walk,
        unreadable: 0,
        unreadable_folders: vec![],
    };
    let requests = [2, 3, 4].map(|id| Request {
        node: scan.tree.nodes_of(id)[0],
        choice: Choice::Recycle,
    });
    let (preparing, second) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let progress = std::sync::Arc::new(Progress::default());
    let worker_progress = progress.clone();
    let worker = std::thread::spawn(move || {
        let disk = Disk {
            moves: Cell::new(0),
            deletes: Cell::new(0),
            ..Disk::default()
        };
        let engine = TestEngine {
            before_item: Some(&|at| {
                if at == 1 {
                    preparing.send(disk.moves.get()).unwrap();
                    resume.recv().unwrap();
                }
            }),
            ..TestEngine::default()
        };
        let result = gigasift_app::removal::run_window_removal(
            &engine,
            &disk,
            &scan,
            &[],
            &requests,
            &[],
            RemovalMode::Recycle,
            &worker_progress,
            &mut |_| Some(RemovalConsent::confirmed_by_user()),
            &mut None,
        )
        .unwrap()
        .unwrap();
        (result, disk.moves.get(), disk.deletes.get())
    });
    assert_eq!(
        second
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap(),
        1
    );
    progress.cancel();
    release.send(()).unwrap();
    let (result, moved, deleted) = worker.join().unwrap();
    assert_eq!(
        (
            moved,
            deleted,
            result.completed,
            result.undone,
            result.cancelled
        ),
        (1, 0, 1, 2, true)
    );
}

#[test]
fn shared_outcome_keeps_the_bin_and_freed_space_apart() {
    let mut builder = TreeBuilder::new(1, b"root");
    for (id, parent_id, name) in [(2, 1, &b"binned"[..]), (3, 1, b"aside"), (4, 3, b"child")] {
        let state = Disk::state(id);
        builder.add(&Record {
            file_id: id,
            links: &[Link { parent_id, name }],
            flags: if state.kind == Kind::Directory {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            allocated: state.logical,
            logical: state.logical,
            modified: state.modified,
        });
    }
    let tree = builder.finish();
    let guard = Guard::new(&tree, &[]).unwrap();
    let engine = TestEngine {
        free: Cell::new(0),
        ..TestEngine::default()
    };
    let progress = Progress::default();
    let requests = [2, 3].map(|id| Request {
        node: tree.nodes_of(id)[0],
        choice: Choice::Recycle,
    });
    let review = prepare(
        &engine,
        &guard,
        &requests,
        RemovalMode::Recycle,
        &progress,
        |_, _, _| unreachable!(),
        |_, _| unreachable!(),
    )
    .unwrap();
    let executed = execute_review(
        &engine,
        &Disk::default(),
        review,
        &[],
        RemovalConsent::confirmed_by_user(),
        &progress,
    )
    .unwrap();

    let mut result = RemovalResult::default();
    result.moved(&executed.operated);
    assert_eq!((result.in_bin, result.freed), (8192, 0));
    let fates = [0, 1].map(|at| ItemFate::of(item_status(&executed.operated, at)).location);
    assert_eq!(fates, [RemovalLocation::InBin, RemovalLocation::SetAside]);

    let released = engine.free(
        &Disk::default(),
        executed.operated,
        Irrevocable::confirmed_by_user(),
        &progress,
    );
    assert!(matches!(released.results.as_slice(), [row] if
        row.path.last().unwrap() == b"binned" && matches!(row.status, Status::Deleted)));
    result.released(&released, released.left.in_bin, true);
    assert_eq!((result.in_bin, result.freed), (0, 8192));

    let review = review_set_aside(
        &engine,
        &released.left,
        &guard,
        &Disk::default(),
        &[],
        &progress,
        |_| unreachable!(),
    )
    .unwrap();
    let description = describe_final(review.plan(&engine));
    assert_eq!((description.items.len(), description.space), (1, 4096));
    assert_eq!(description.items[0].path.last().unwrap(), b"aside");
    let deleted = execute_final(
        &engine,
        &Disk::default(),
        review,
        Irrevocable::confirmed_by_user(),
        &progress,
    )
    .unwrap();
    result.deleted(&deleted, false);
    assert!(matches!(deleted.results.as_slice(), [row] if
        matches!(row.status, Status::Partial { left: 1 })));
    let fate = ItemFate::of(&deleted.results[0].status);
    assert!(fate.touched && fate.undone);
    assert_eq!(
        (result.in_bin, result.freed, result.freed_at_most),
        (0, 8192, false)
    );
}

#[test]
fn plan_description_keeps_included_refused_and_shared_rows() {
    let mut builder = TreeBuilder::new(1, b"root");
    let mut add = |file_id, links: &[Link<'_>], flags, allocated| {
        builder.add(&Record {
            file_id,
            links,
            flags,
            allocated,
            logical: allocated,
            modified: 0,
        });
    };
    let link = |parent_id, name| Link { parent_id, name };
    add(2, &[link(1, b"folder")], Flags::DIRECTORY, 0);
    add(3, &[link(2, b"child\xff")], Flags::default(), 1024);
    add(4, &[link(1, b"locked")], Flags::DIRECTORY, 0);
    add(
        5,
        &[link(1, b"first"), link(1, b"second")],
        Flags::default(),
        4096,
    );
    let tree = builder.finish();
    let node = |file_id| tree.nodes_of(file_id)[0];
    let locked = Place {
        node: node(4),
        kind: PlaceKind::Locked,
    };
    let synced = Place {
        node: node(2),
        kind: PlaceKind::Synced,
    };
    let guard = Guard::new(&tree, &[locked, synced]).unwrap();
    let zip = Choice::Zip { archive: 512 };
    let plan = Plan::new(
        &guard,
        &[node(3), locked.node, synced.node].map(|node| Request { node, choice: zip }),
    );

    let review = describe_plan(&plan, false);
    assert!(!review.all_names);
    assert_eq!(review.items.len(), 1);
    let item = &review.items[0];
    assert_eq!(item.path, [b"root".to_vec(), b"folder".to_vec()]);
    assert_eq!(item.action, Action::Zip { archive: 512 });
    assert!(item.is_directory);
    assert_eq!(item.files, Some(1));
    assert_eq!(item.space, 1024);
    assert_eq!(
        item.warnings,
        [ItemWarning::Guard(Warning::InSynced(synced.node))]
    );
    assert_eq!(
        review.included,
        [(
            vec![b"root".to_vec(), b"folder".to_vec(), b"child\xff".to_vec()],
            0
        )]
    );
    assert_eq!(
        review.refused,
        [(
            Some(vec![b"root".to_vec(), b"locked".to_vec()]),
            Reason::Guard(Refusal::Protected(locked))
        )]
    );
    assert!(review.shared.is_empty());
    assert_eq!((review.gross_space, review.net_space), (1024, 512));

    let names = tree.nodes_of(5);
    let name = |wanted: &[u8]| {
        *names
            .iter()
            .find(|&&node| tree.name(node) == wanted)
            .unwrap()
    };
    let requests = [name(b"second"), name(b"first")].map(|node| Request {
        node,
        choice: Choice::Recycle,
    });
    let review = describe_plan(&Plan::new(&guard, &requests), true);
    assert!(review.all_names);
    assert_eq!(review.items.len(), 2);
    assert_eq!(review.items[0].path[1], b"second");
    assert_eq!(review.items[1].path[1], b"first");
    assert!(review.items.iter().all(|item| item.space == 0));
    assert_eq!(
        review.shared,
        [Shared {
            allocated: 4096,
            items: vec![0, 1]
        }]
    );
    assert_eq!((review.gross_space, review.net_space), (4096, 4096));
}

#[test]
fn has_all_names_requires_a_readable_file_index() {
    let mut outcome = ScanOutcome {
        tree: TreeBuilder::new(1, b"root").finish(),
        meta: SnapshotMeta {
            volume_id: 1,
            taken_at: 0,
            cursor: vec![],
        },
        method: Method::FileIndex,
        unreadable: 0,
        unreadable_folders: vec![],
    };
    assert!(has_all_names(&outcome));
    outcome.unreadable = 1;
    assert!(!has_all_names(&outcome));
    outcome.method = Method::Walk;
    outcome.unreadable = 0;
    assert!(!has_all_names(&outcome));
}

#[test]
fn zip_preflight_preserves_refusals_unknowns_and_space() {
    let mut builder = TreeBuilder::new(1, b"root");
    for (file_id, parent_id, name, flags, bytes) in [
        (2, 1, &b"outer"[..], Flags::DIRECTORY, 0),
        (3, 1, &b"OUTER.ZIP"[..], Flags::default(), 0),
        (4, 2, &b"inner"[..], Flags::DIRECTORY, 0),
        (5, 4, &b"data"[..], Flags::default(), 524_288),
        (6, 1, &b"other"[..], Flags::DIRECTORY, 0),
        (7, 1, &b"separate"[..], Flags::DIRECTORY, 0),
    ] {
        builder.add(&Record {
            file_id,
            links: &[Link { parent_id, name }],
            flags,
            allocated: bytes,
            logical: bytes,
            modified: 0,
        });
    }
    let tree = builder.finish();
    let guard = Guard::new(&tree, &[]).unwrap();
    let [outer, inner, other, separate] = [2, 4, 6, 7].map(|id| tree.nodes_of(id)[0]);
    let requests = [outer, inner, other, separate].map(|node| Request {
        node,
        choice: Choice::Recycle,
    });
    let engine = TestEngine {
        free: Cell::new(537_971_915),
        ..TestEngine::default()
    };
    let mut refused = Vec::new();
    let mut estimated = Vec::new();
    let review = prepare(
        &engine,
        &guard,
        &requests,
        RemovalMode::Zip,
        &Progress::default(),
        |engine, folder, progress| {
            estimated.push(folder.to_owned());
            engine.estimate(folder, progress)
        },
        |node, reason| refused.push((node, reason)),
    )
    .unwrap();

    assert!(matches!(refused.as_slice(), [(node, ZipRefusal::Exists)] if *node == outer));
    assert_eq!(estimated, ["other", "separate", "inner"].map(PathBuf::from));
    assert_eq!(
        review
            .plan
            .items()
            .iter()
            .map(|item| item.node)
            .collect::<Vec<_>>(),
        [inner, other, separate]
    );
    assert!(
        matches!(review.zip_estimate(inner), Some(Err(error)) if matches!(error.kind, ErrorKind::InUse(_)))
    );
    assert_eq!(
        review.plan.items()[0].action,
        Action::Zip { archive: 524_288 }
    );
    assert_eq!(zip_space_needed(1_048_576), 537_971_916);
    let warnings = zip_space_warnings(&engine, [&review]);
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].root, "volume");
    assert_eq!(warnings[0].free, 537_971_915);
    assert_eq!(warnings[0].needed, 537_971_916);

    engine.free.set(537_971_916);
    assert!(zip_space_warnings(&engine, [&review]).is_empty());
}

#[test]
fn what_would_leave_no_copy_is_refused_in_the_review() {
    let mut builder = TreeBuilder::new(1, b"root");
    for (id, parent_id, name) in [
        (2, 1, &b"one"[..]),
        (3, 1, b"folder"),
        (4, 3, b"two"),
        (5, 1, b"other"),
        (6, 5, b"three"),
        (7, 1, b"apart"),
    ] {
        builder.add(&Record {
            file_id: id,
            links: &[Link { parent_id, name }],
            flags: if [3, 5].contains(&id) {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            allocated: 4096,
            logical: 4096,
            modified: 0,
        });
    }
    let scan = ScanOutcome {
        tree: builder.finish(),
        meta: SnapshotMeta {
            volume_id: 1,
            taken_at: 0,
            cursor: vec![],
        },
        method: Method::Walk,
        unreadable: 0,
        unreadable_folders: vec![],
    };
    let node = |id| scan.tree.nodes_of(id)[0];
    // What goes and what is refused, by file number.
    let reviewed = |requests: &[u64], copies: &[u64]| {
        let members: Vec<_> = copies.iter().map(|&id| node(id)).collect();
        let group = Group {
            tree: scan.tree.number(),
            kind: gigasift_dupes::Kind::Files,
            seen: vec![0; members.len()],
            keep: members[0],
            members,
            reason: gigasift_dupes::KeepReason::Oldest,
            recoverable: 4096,
            digest: [0; 32],
        };
        let requests: Vec<_> = requests
            .iter()
            .map(|&id| Request {
                node: node(id),
                choice: Choice::Recycle,
            })
            .collect();
        let mut seen = (Vec::new(), Vec::new());
        let result = gigasift_app::removal::run_window_removal(
            &TestEngine::default(),
            &Disk::default(),
            &scan,
            &[],
            &requests,
            &[group],
            RemovalMode::Recycle,
            &Progress::default(),
            &mut |review| {
                let items = review.prepared.plan.items().iter();
                seen.0 = items.map(|item| scan.tree.file_id(item.node)).collect();
                let last = review.last_copies.iter();
                seen.1 = last.map(|&node| scan.tree.file_id(node)).collect();
                None
            },
            &mut None,
        );
        assert!(result.unwrap().is_none());
        seen
    };

    // One stays by itself.
    assert_eq!(reviewed(&[2, 7], &[2, 4]), (vec![2, 7], vec![]));
    // The copy that was chosen stays, and the folder with the other one goes.
    assert_eq!(reviewed(&[2, 3, 7], &[2, 4]), (vec![3, 7], vec![2]));
    // With a folder around each of them, neither goes.
    assert_eq!(reviewed(&[3, 5, 7], &[4, 6]), (vec![7], vec![3, 5]));
}
