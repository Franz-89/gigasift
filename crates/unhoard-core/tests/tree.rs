use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::tree::{NodeId, Tree, TreeBuilder};

const ROOT: u64 = 5;

#[derive(Clone, Copy)]
struct Item {
    id: u64,
    parent: u64,
    name: &'static [u8],
    size: u64,
    flags: Flags,
}

fn file(id: u64, parent: u64, name: &'static [u8], size: u64) -> Item {
    Item {
        id,
        parent,
        name,
        size,
        flags: Flags::default(),
    }
}

fn dir(id: u64, parent: u64, name: &'static [u8]) -> Item {
    Item {
        flags: Flags::DIRECTORY,
        ..file(id, parent, name, 0)
    }
}

fn add(builder: &mut TreeBuilder, id: u64, links: &[Link<'_>], size: u64, flags: Flags) {
    builder.add(&Record {
        file_id: id,
        links,
        logical: size,
        allocated: size,
        modified: id as i64,
        flags,
    });
}

fn build(items: &[Item]) -> Tree {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    for item in items {
        let links = [Link {
            parent_id: item.parent,
            name: item.name,
        }];
        add(&mut builder, item.id, &links, item.size, item.flags);
    }
    builder.finish()
}

fn node(tree: &Tree, file_id: u64) -> NodeId {
    let nodes = tree.nodes_of(file_id);
    assert_eq!(nodes.len(), 1, "file id {file_id}");
    nodes[0]
}

#[test]
fn totals_are_summed_up_to_the_root_in_any_insertion_order() {
    let a = dir(10, ROOT, b"a");
    let b = file(11, 10, b"b.txt", 4096);
    let c = file(12, ROOT, b"c.txt", 8192);
    let orders = [
        [a, b, c],
        [a, c, b],
        [b, a, c],
        [b, c, a],
        [c, a, b],
        [c, b, a],
    ];
    for order in orders {
        let tree = build(&order);
        let root = tree.totals(tree.root());
        assert_eq!(root.allocated, 12288);
        assert_eq!(root.logical, 12288);
        assert_eq!(root.files, 2);
        assert_eq!(root.dirs, 2);
        assert_eq!(root.newest, 12);
        let a = tree.totals(node(&tree, 10));
        assert_eq!((a.allocated, a.files, a.dirs, a.newest), (4096, 1, 1, 11));
        assert_eq!(tree.len(), 4);
        assert_eq!(tree.orphans(), None);
        assert_eq!(tree.children(tree.root()).count(), 2);
        assert_eq!(tree.parent(tree.root()), None);
        assert_eq!(tree.parent(node(&tree, 11)), Some(node(&tree, 10)));
    }
}

#[test]
fn extra_names_count_once() {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let links = [
        Link {
            parent_id: 10,
            name: b"one",
        },
        Link {
            parent_id: 11,
            name: b"two",
        },
    ];
    add(&mut builder, 20, &links, 4096, Flags::default());
    for (id, name) in [(10, b"a"), (11, b"b")] {
        let links = [Link {
            parent_id: ROOT,
            name,
        }];
        add(&mut builder, id, &links, 0, Flags::DIRECTORY);
    }
    let tree = builder.finish();

    let root = tree.totals(tree.root());
    assert_eq!((root.files, root.allocated), (1, 4096));
    let names = tree.nodes_of(20);
    assert_eq!(names.len(), 2);
    let extra: Vec<_> = names
        .iter()
        .filter(|&&n| tree.flags(n).contains(Flags::EXTRA_NAME))
        .collect();
    assert_eq!(extra.len(), 1);
    let totals = tree.totals(*extra[0]);
    assert_eq!((totals.files, totals.logical, totals.allocated), (0, 0, 0));
    let a = tree.totals(node(&tree, 10)).allocated;
    let b = tree.totals(node(&tree, 11)).allocated;
    assert_eq!(a + b, 4096);
}

#[test]
fn a_file_listed_twice_counts_once() {
    let tree = build(&[file(20, ROOT, b"one", 4096), file(20, ROOT, b"two", 4096)]);
    let root = tree.totals(tree.root());
    assert_eq!((root.files, root.allocated), (1, 4096));
    assert_eq!(tree.nodes_of(20).len(), 2);
}

#[test]
fn a_directory_listed_twice_counts_once() {
    // A directory moved while the scan runs is seen at both places.
    let tree = build(&[
        dir(10, ROOT, b"old"),
        dir(10, ROOT, b"new"),
        file(11, 10, b"f", 4096),
        file(11, 10, b"f", 4096),
    ]);
    let root = tree.totals(tree.root());
    assert_eq!((root.files, root.dirs, root.allocated), (1, 2, 4096));
    for child in tree.nodes_of(11) {
        let parent = tree.parent(child).unwrap();
        assert!(!tree.flags(parent).contains(Flags::EXTRA_NAME));
    }
}

#[test]
fn missing_parent_goes_to_orphans() {
    let tree = build(&[file(10, 999, b"lost", 4096)]);
    let orphans = tree.orphans().expect("orphans node");
    assert_eq!(tree.parent(orphans), Some(tree.root()));
    assert!(tree.flags(orphans).contains(Flags::SYNTHETIC));
    assert!(tree.flags(orphans).contains(Flags::DIRECTORY));
    assert_eq!(tree.parent(node(&tree, 10)), Some(orphans));
    assert_eq!(tree.totals(orphans).allocated, 4096);
    let root = tree.totals(tree.root());
    // The synthetic node is not a directory on the disk.
    assert_eq!((root.allocated, root.files, root.dirs), (4096, 1, 1));
}

#[test]
fn a_parent_that_is_a_file_goes_to_orphans() {
    let tree = build(&[file(10, ROOT, b"f", 1), file(11, 10, b"g", 2)]);
    assert_eq!(tree.parent(node(&tree, 11)), tree.orphans());
    assert_eq!(tree.children(node(&tree, 10)).count(), 0);
    assert_eq!(tree.totals(tree.root()).allocated, 3);
}

#[test]
fn parent_cycle_goes_to_orphans() {
    let tree = build(&[
        dir(12, 10, b"below"),
        dir(10, 11, b"x"),
        dir(11, 10, b"y"),
        file(13, 12, b"f", 4096),
        dir(14, 14, b"self"),
    ]);
    let orphans = tree.orphans().expect("orphans node");
    for id in [10, 11, 14] {
        assert_eq!(tree.parent(node(&tree, id)), Some(orphans), "{id}");
    }
    // What hangs off a cycle keeps its own parent.
    assert_eq!(tree.parent(node(&tree, 12)), Some(node(&tree, 10)));
    let root = tree.totals(tree.root());
    assert_eq!((root.allocated, root.files, root.dirs), (4096, 1, 5));
}

#[test]
fn the_root_record_updates_the_root() {
    // The NTFS root record names itself as its parent.
    let tree = build(&[
        Item {
            size: 4096,
            flags: Flags::SYSTEM,
            ..dir(ROOT, ROOT, b".")
        },
        file(10, ROOT, b"f", 100),
    ]);
    assert_eq!(tree.len(), 2);
    assert_eq!(tree.orphans(), None);
    assert_eq!(tree.name(tree.root()), b"root");
    assert_eq!(tree.file_id(tree.root()), ROOT);
    assert_eq!(tree.nodes_of(ROOT), vec![tree.root()]);
    assert!(tree.flags(tree.root()).contains(Flags::SYSTEM));
    assert!(tree.flags(tree.root()).contains(Flags::DIRECTORY));
    let root = tree.totals(tree.root());
    assert_eq!((root.allocated, root.files, root.dirs), (4196, 1, 1));
}

#[test]
fn flags_owned_by_the_tree_are_ignored_on_input() {
    let tree = build(&[Item {
        flags: Flags::HIDDEN | Flags::EXTRA_NAME | Flags::SYNTHETIC,
        ..file(10, ROOT, b"f", 100)
    }]);
    assert_eq!(tree.flags(node(&tree, 10)), Flags::HIDDEN);
}

#[test]
fn non_unicode_names_survive() {
    let tree = build(&[file(10, ROOT, &[0xED, 0xA0, 0x80], 1)]);
    assert_eq!(tree.name(node(&tree, 10)), [0xED, 0xA0, 0x80]);
}

#[test]
fn path_lists_components_from_root() {
    let tree = build(&[
        file(12, 11, b"c.txt", 1),
        dir(11, 10, b"b"),
        dir(10, ROOT, b"a"),
    ]);
    let expected: [&[u8]; 4] = [b"root", b"a", b"b", b"c.txt"];
    assert_eq!(tree.path(node(&tree, 12)), expected);
    assert_eq!(tree.path(tree.root()), [b"root"]);
}

#[test]
fn oversized_values_do_not_overflow() {
    let tree = build(&[file(10, ROOT, b"a", u64::MAX), file(11, ROOT, b"b", 2)]);
    assert_eq!(tree.totals(tree.root()).allocated, u64::MAX);
}

#[test]
fn deep_trees_and_long_cycles_do_not_overflow_the_stack() {
    const DEPTH: u64 = 100_000;
    let chain = |top: u64| {
        let mut builder = TreeBuilder::new(ROOT, b"root");
        for i in (0..DEPTH).rev() {
            let links = [Link {
                parent_id: if i == 0 { top } else { 99 + i },
                name: b"d",
            }];
            add(&mut builder, 100 + i, &links, 1, Flags::DIRECTORY);
        }
        builder.finish()
    };

    let deep = chain(ROOT);
    assert_eq!(deep.totals(deep.root()).allocated, DEPTH);
    assert_eq!(deep.path(node(&deep, 99 + DEPTH)).len() as u64, DEPTH + 1);

    let cycle = chain(99 + DEPTH);
    let orphans = cycle.orphans().expect("orphans node");
    assert_eq!(cycle.children(orphans).count() as u64, DEPTH);
    assert_eq!(cycle.totals(cycle.root()).allocated, DEPTH);
}

#[test]
fn memory_stays_within_budget() {
    const FILES: u64 = 1_000_000;
    const PER_DIR: u64 = 50;
    let mut builder = TreeBuilder::new(ROOT, b"root");
    for i in 0..FILES {
        let parent_id = 2_000_000 + i / PER_DIR;
        if i % PER_DIR == 0 {
            let name = format!("directory-{:014}", i / PER_DIR);
            let links = [Link {
                parent_id: ROOT,
                name: name.as_bytes(),
            }];
            add(&mut builder, parent_id, &links, 0, Flags::DIRECTORY);
        }
        let name = format!("file-{i:019}");
        assert_eq!(name.len(), 24);
        let links = [Link {
            parent_id,
            name: name.as_bytes(),
        }];
        add(&mut builder, 100 + i, &links, 1, Flags::default());
    }
    let tree = builder.finish();

    assert_eq!(tree.len() as u64, FILES + FILES / PER_DIR + 1);
    assert_eq!(tree.totals(tree.root()).files, FILES);
    let per_entry = tree.heap_bytes() as f64 / tree.len() as f64;
    println!("bytes per entry: {per_entry:.1}");
    assert!(per_entry >= 24.0, "names alone take 24 bytes: {per_entry}");
    assert!(per_entry <= 120.0, "{per_entry} bytes per entry");
}
