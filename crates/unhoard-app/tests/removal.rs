use std::cell::Cell;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use unhoard_actions::{
    Action, Choice, Deletion, Ending, Entry, Failure, FinalPlan, Guard, Intent, Irrevocable,
    ItemWarning, Kind, Ledger, NoBin, Outcome, Place, PlaceKind, Plan, Prepared, Reason,
    RecycleError, Refusal, Request, Shared, Size, State, Status, Ticket, Warning,
};

use unhoard_app::removal::{
    ItemFate, LostCopies, NoArchive, Released, RemovalConsent, RemovalEngine, RemovalLocation,
    RemovalMode, RemovalResult, ZipRefusal, describe_final, describe_plan, execute_final,
    execute_review, has_all_names, item_status, prepare, review_set_aside, zip_space_needed,
    zip_space_warnings,
};
use unhoard_archive::{Error, ErrorKind};
use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{Method, Progress, ScanOutcome};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::{NodeId, Tree, TreeBuilder};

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
    let engine = TestEngine { free: Cell::new(0) };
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
        &Disk,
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
        &Disk,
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
        &Disk,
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
        &Disk,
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

struct TestEngine {
    free: Cell<u64>,
}

impl RemovalEngine for TestEngine {
    type Platform = Disk;
    type Receipt = u64;
    type Operated = Outcome<u64>;
    type Second<'t> = FinalPlan<'t>;

    fn unopenable(&self, _: &Tree, _: NodeId) -> Option<String> {
        None
    }

    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf {
        String::from_utf8_lossy(tree.name(node)).as_ref().into()
    }

    fn zip_name_key(&self, name: &[u8]) -> String {
        String::from_utf8_lossy(name).to_lowercase()
    }

    fn zip_exists(&self, _: &Path) -> bool {
        false
    }

    fn no_archive(&self, _: &Path) -> Option<NoArchive> {
        None
    }

    fn zip_volume(&self, folder: &Path) -> Option<(String, u64)> {
        let root = if folder == Path::new("separate") {
            "separate"
        } else {
            "volume"
        };
        Some((root.to_owned(), self.free.get()))
    }

    fn estimate(&self, folder: &Path, _: &Progress) -> Result<u64, Error> {
        if folder == Path::new("inner") {
            Err(ErrorKind::InUse(folder.to_owned()).into())
        } else {
            Ok(524_288)
        }
    }

    fn left_without_copy_by(
        &self,
        _: &Disk,
        _: &Plan<'_>,
        _: &[unhoard_dupes::Group],
    ) -> io::Result<Vec<usize>> {
        Ok(Vec::new())
    }

    fn finds_again(&self, _: &Disk) -> bool {
        true
    }

    fn has_bin(&self, _: &Disk) -> bool {
        true
    }

    fn archive(&self, _: &Outcome<u64>, _: &[&[u8]]) -> Option<PathBuf> {
        None
    }

    fn operate(
        &self,
        disk: &Disk,
        plan: &Plan<'_>,
        groups: &[unhoard_dupes::Group],
        _: RemovalConsent,
        progress: &Progress,
    ) -> io::Result<Outcome<u64>> {
        assert!(groups.is_empty());
        Ok(unhoard_actions::run(
            plan,
            disk,
            &mut |_| Ok(Prepared::default()),
            &mut Paper,
            progress,
        ))
    }

    fn outcome<'o>(&self, operated: &'o Outcome<u64>) -> &'o Outcome<u64> {
        operated
    }

    fn free(
        &self,
        disk: &Disk,
        operated: Outcome<u64>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> Released<Outcome<u64>> {
        let freed = unhoard_actions::free_now(
            operated.bin,
            consent,
            disk,
            &mut |_| Ok(()),
            &mut Paper,
            progress,
        );
        let remaining = freed.bin.items().iter().map(|item| item.space()).sum();
        Released {
            results: freed.results,
            freed: freed.freed,
            stopped: freed.stopped,
            rescan: Vec::new(),
            lacking: Vec::new(),
            left: Outcome {
                bin: freed.bin,
                in_bin: remaining,
                ..operated
            },
        }
    }

    fn review_again<'t>(
        &self,
        operated: &Outcome<u64>,
        guard: &Guard<'t>,
        disk: &Disk,
        chosen: &[usize],
        _: &Progress,
    ) -> io::Result<FinalPlan<'t>> {
        let items: Vec<_> = chosen
            .iter()
            .map(|&at| operated.set_aside[at].clone())
            .collect();
        Ok(unhoard_actions::review_set_aside(guard, &items, disk))
    }

    fn plan<'s, 't>(&self, second: &'s Self::Second<'t>) -> &'s FinalPlan<'t> {
        second
    }

    fn left_without_copy(&self, _: &FinalPlan<'_>) -> Vec<LostCopies> {
        Vec::new()
    }

    fn delete_for_good(
        &self,
        disk: &Disk,
        second: FinalPlan<'_>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> io::Result<Outcome<u64>> {
        Ok(unhoard_actions::delete_for_good(
            second,
            consent,
            disk,
            &mut |_| Ok(Prepared::default()),
            &mut Paper,
            progress,
        ))
    }
}

struct Paper;

impl Ledger for Paper {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        Ok(Ticket(0))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        Ok(())
    }
}

struct Disk;

impl Disk {
    fn state(file_id: u64) -> State {
        let (kind, logical) = match file_id {
            2 => (Kind::File, 8192),
            3 => (Kind::Directory, 0),
            4 => (Kind::File, 4096),
            _ => unreachable!(),
        };
        State {
            file_id,
            kind,
            logical,
            modified: 0,
            cloud: false,
        }
    }
}

impl unhoard_actions::Platform for Disk {
    type Held = u64;
    type Receipt = u64;

    fn lasting_id(&self, _: u64) -> bool {
        true
    }

    fn open(&self, path: &[&[u8]]) -> Result<u64, Failure> {
        match path {
            [b"root", b"binned"] => Ok(2),
            [b"root", b"aside"] => Ok(3),
            _ => Err(Failure::Missing),
        }
    }

    fn state(&self, &file_id: &u64) -> Result<State, Failure> {
        Ok(Self::state(file_id))
    }

    fn contents(
        &self,
        &file_id: &u64,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        assert_eq!(file_id, 3);
        _ = visit(&Entry {
            folder: 0,
            name: b"child",
            state: Self::state(4),
        });
        Ok(())
    }

    fn bin_accepts(&self, &file_id: &u64, _: &Size) -> Result<(), NoBin> {
        if file_id == 3 {
            Err(NoBin::TooLarge)
        } else {
            Ok(())
        }
    }

    fn recycle(&self, file_id: u64) -> Result<Option<u64>, RecycleError> {
        Ok(Some(file_id))
    }

    fn open_recycled(&self, &receipt: &u64) -> Result<u64, Failure> {
        Ok(receipt)
    }

    fn delete(
        &self,
        file_id: u64,
        _: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        Ok(if file_id == 3 {
            Deletion::Partial { left: 1 }
        } else {
            Deletion::Whole
        })
    }
}
