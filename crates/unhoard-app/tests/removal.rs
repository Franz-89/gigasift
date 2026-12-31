use unhoard_actions::{
    Action, Choice, Guard, ItemWarning, Place, PlaceKind, Plan, Reason, Refusal, Request, Shared,
    Warning,
};
use unhoard_app::removal::{describe_plan, has_all_names};
use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{Method, ScanOutcome};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::TreeBuilder;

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
