use std::cell::Cell;
use std::path::{Path, PathBuf};
use unhoard_actions::{
    Action, Choice, Guard, ItemWarning, Place, PlaceKind, Plan, Reason, Refusal, Request, Shared,
    Warning,
};

use unhoard_app::removal::{
    NoArchive, RemovalEngine, RemovalMode, ZipRefusal, describe_plan, has_all_names, prepare,
    zip_space_needed, zip_space_warnings,
};
use unhoard_archive::{Error, ErrorKind};
use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{Method, Progress, ScanOutcome};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::{NodeId, Tree, TreeBuilder};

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
    let engine = ZipEngine {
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

struct ZipEngine {
    free: Cell<u64>,
}

impl RemovalEngine for ZipEngine {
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
}
