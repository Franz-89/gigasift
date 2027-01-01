use std::cell::Cell;

use gigasift_core::change::Change;
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};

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
fn building_can_be_stopped_between_any_two_steps() {
    let builder = || {
        let mut builder = TreeBuilder::new(ROOT, b"root");
        let link = Link {
            parent_id: ROOT,
            name: b"a.txt",
        };
        add(&mut builder, 20, &[link], 10, Flags::default());
        builder
    };
    let steps = Cell::new(0);
    let tree = builder().try_finish(|| {
        steps.set(steps.get() + 1);
        Ok::<_, ()>(())
    });
    assert_eq!(tree.unwrap().len(), 2);
    assert!(steps.get() >= 4);

    for last in 1..=steps.get() {
        let asked = Cell::new(0);
        let result = builder().try_finish(|| {
            asked.set(asked.get() + 1);
            if asked.get() == last {
                Err(last)
            } else {
                Ok(())
            }
        });
        assert_eq!(result.err(), Some(last));
        assert_eq!(asked.get(), last);
    }
}

#[test]
fn a_file_listed_twice_counts_once() {
    let tree = build(&[file(20, ROOT, b"one", 4096), file(20, ROOT, b"two", 4096)]);
    let root = tree.totals(tree.root());
    assert_eq!((root.files, root.allocated), (1, 4096));
    assert_eq!(tree.nodes_of(20).len(), 2);
}

#[test]
fn the_builder_knows_what_it_has() {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let link = |name| Link {
        parent_id: ROOT,
        name,
    };
    add(
        &mut builder,
        11,
        &[link(b"a"), link(b"b")],
        1,
        Flags::default(),
    );
    assert_eq!(builder.file_ids().collect::<Vec<_>>(), [11, 11]);
    // The root is there from the start, but its record is not. What has no name never is.
    add(&mut builder, ROOT, &[], 1, Flags::DIRECTORY);
    add(&mut builder, 12, &[], 1, Flags::default());
    add(&mut builder, 10, &[link(b"c")], 1, Flags::default());
    assert_eq!(builder.file_ids().collect::<Vec<_>>(), [ROOT, 11, 11, 10]);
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
fn a_link_is_a_leaf() {
    let junction = Item {
        flags: Flags::DIRECTORY | Flags::LINK,
        ..file(10, ROOT, b"junction", 0)
    };
    let tree = build(&[junction, file(11, 10, b"file", 4096)]);
    assert_eq!(tree.children(node(&tree, 10)).count(), 0);
    assert_eq!(tree.totals(node(&tree, 10)).allocated, 0);
    assert_eq!(tree.parent(node(&tree, 11)), tree.orphans());
}

#[test]
fn the_root_never_carries_link() {
    // The scan root is what the user chose, so it is entered even if it is a link.
    let root = Item {
        flags: Flags::LINK,
        ..dir(ROOT, ROOT, b".")
    };
    let tree = build(&[root, file(10, ROOT, b"f", 1)]);
    assert_eq!(tree.parent(node(&tree, 10)), Some(tree.root()));
    assert!(!tree.flags(tree.root()).contains(Flags::LINK));
}

#[test]
fn a_record_without_names_is_counted_as_skipped() {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    add(&mut builder, 10, &[], 4096, Flags::default());
    let tree = builder.finish();
    assert_eq!((tree.len(), tree.skipped()), (1, 1));
    assert_eq!(tree.totals(tree.root()).allocated, 0);
}

#[test]
fn a_root_record_needs_no_name() {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    add(&mut builder, ROOT, &[], 4096, Flags::DIRECTORY);
    let tree = builder.finish();
    assert_eq!(
        (tree.skipped(), tree.totals(tree.root()).allocated),
        (0, 4096)
    );
}

#[test]
fn unplaced_entries_are_told_apart_from_real_ones_with_the_same_path() {
    // `<` is a legal character in a macOS name.
    let tree = build(&[
        dir(10, ROOT, b"<orphans>"),
        file(11, 10, b"report", 1),
        dir(12, 999, b"lost"),
        file(13, 12, b"deeper", 1),
        file(14, 999, b"report", 1),
    ]);
    assert_eq!(tree.path(node(&tree, 11)), tree.path(node(&tree, 14)));
    for id in [10, 11] {
        assert!(!tree.is_unplaced(node(&tree, id)), "{id}");
    }
    for id in [12, 13, 14] {
        assert!(tree.is_unplaced(node(&tree, id)), "{id}");
    }
    assert!(tree.is_unplaced(tree.orphans().unwrap()));
    assert!(!tree.is_unplaced(tree.root()));
}

#[test]
fn newest_invents_no_time_when_the_root_record_is_absent() {
    let empty = TreeBuilder::new(ROOT, b"root").finish();
    assert_eq!(empty.totals(empty.root()).newest, i64::MIN);

    let mut builder = TreeBuilder::new(ROOT, b"root");
    builder.add(&Record {
        file_id: 10,
        links: &[Link {
            parent_id: ROOT,
            name: b"old",
        }],
        logical: 1,
        allocated: 1,
        modified: -1,
        flags: Flags::default(),
    });
    let tree = builder.finish();
    assert_eq!(tree.totals(tree.root()).newest, -1);
}

#[test]
fn own_values_of_directories_stay_recoverable() {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let entries: [(u64, u64, u64, u64, i64, Flags); 4] = [
        (ROOT, ROOT, 7, 8, 50, Flags::DIRECTORY),
        (10, ROOT, u64::MAX, 4096, 100, Flags::DIRECTORY),
        (11, 10, 2, 512, 200, Flags::default()),
        (12, 999, 3, 1024, 300, Flags::DIRECTORY),
    ];
    for (file_id, parent_id, logical, allocated, modified, flags) in entries {
        builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id,
                name: b"n",
            }],
            logical,
            allocated,
            modified,
            flags,
        });
    }
    let tree = builder.finish();
    let own = |id: NodeId| {
        let own = tree.own(id);
        (own.logical, own.allocated, own.modified)
    };

    assert_eq!(own(tree.root()), (7, 8, 50));
    assert_eq!(own(node(&tree, 10)), (u64::MAX, 4096, 100));
    assert_eq!(own(node(&tree, 11)), (2, 512, 200));
    assert_eq!(own(node(&tree, 12)), (3, 1024, 300));
    assert_eq!(own(tree.orphans().unwrap()), (0, 0, i64::MIN));
    let directory = tree.totals(node(&tree, 10));
    assert_eq!((directory.newest, directory.logical), (200, u64::MAX));
}

#[test]
fn adopted_entries_keep_their_original_parent_id() {
    let tree = build(&[
        dir(10, 11, b"x"),
        dir(11, 10, b"y"),
        file(12, 999, b"lost", 1),
        file(13, 10, b"below", 1),
        file(14, 998, b"first", 1),
        file(14, 997, b"second", 1),
    ]);
    for (id, parent_id) in [(10, 11), (11, 10), (12, 999)] {
        assert_eq!(tree.adopted_parent_id(node(&tree, id)), Some(parent_id));
    }
    let names: Vec<_> = tree
        .nodes_of(14)
        .into_iter()
        .map(|n| tree.adopted_parent_id(n))
        .collect();
    assert_eq!(names, [Some(998), Some(997)]);
    assert_eq!(tree.adopted_parent_id(node(&tree, 13)), None);
    assert_eq!(tree.adopted_parent_id(tree.root()), None);
    assert_eq!(tree.adopted_parent_id(tree.orphans().unwrap()), None);
}

fn assert_memory_within_budget(name_len: usize, per_dir: u64) {
    const FILES: u64 = 1_000_000;
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let mut name_bytes = b"root".len();
    for i in 0..FILES {
        let parent_id = 2_000_000 + i / per_dir;
        if i % per_dir == 0 {
            let name = format!("{:0name_len$}", i / per_dir);
            let links = [Link {
                parent_id: ROOT,
                name: name.as_bytes(),
            }];
            add(&mut builder, parent_id, &links, 0, Flags::DIRECTORY);
            name_bytes += name.len();
        }
        let name = format!("{i:0name_len$}");
        let links = [Link {
            parent_id,
            name: name.as_bytes(),
        }];
        add(&mut builder, 100 + i, &links, 1, Flags::default());
        name_bytes += name.len();
    }
    let tree = builder.finish();

    assert_eq!(tree.len() as u64, FILES + FILES / per_dir + 1);
    assert_eq!(tree.totals(tree.root()).files, FILES);
    assert_eq!(tree.skipped(), 0);
    let per_entry = (tree.heap_bytes() - name_bytes) as f64 / tree.len() as f64;
    println!(
        "{name_len}-byte names, {per_dir} files per directory: {per_entry:.1} bytes per entry, names excluded"
    );
    assert!(per_entry <= 96.0, "{per_entry} bytes per entry");
}

#[test]
fn memory_stays_within_budget_with_24_byte_names() {
    assert_memory_within_budget(24, 50);
}

#[test]
fn memory_stays_within_budget_with_64_byte_names() {
    assert_memory_within_budget(64, 50);
}

#[test]
fn memory_stays_within_budget_with_five_files_per_directory() {
    assert_memory_within_budget(24, 5);
}

#[test]
fn memory_stays_within_budget_with_directories_only() {
    const DIRS: u64 = 1_000_000;
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let mut name_bytes = b"root".len();
    for i in 0..DIRS {
        let name = format!("{i:024}");
        let links = [Link {
            parent_id: ROOT,
            name: name.as_bytes(),
        }];
        add(&mut builder, 100 + i, &links, 1, Flags::DIRECTORY);
        name_bytes += name.len();
    }
    let tree = builder.finish();

    assert_eq!(tree.totals(tree.root()).dirs, DIRS + 1);
    let per_entry = (tree.heap_bytes() - name_bytes) as f64 / tree.len() as f64;
    println!("directories only: {per_entry:.1} bytes per entry, names excluded");
    assert!(per_entry <= 112.0, "{per_entry} bytes per entry");
}

/// Sizes of every folder, by path.
fn folder_sizes(tree: &Tree) -> Vec<(Vec<u8>, u64, u64)> {
    let mut sizes: Vec<_> = (0..tree.len() as u32)
        .map(NodeId)
        .filter(|&id| tree.flags(id).contains(Flags::DIRECTORY))
        .map(|id| {
            let totals = tree.totals(id);
            (tree.path(id).join(&b'/'), totals.allocated, totals.files)
        })
        .collect();
    sizes.sort();
    sizes
}

#[test]
fn shared_names_weigh_the_same_whatever_the_arrival_order() {
    let mut items = vec![
        dir(10, ROOT, b"b"),
        dir(11, ROOT, b"a"),
        dir(12, 10, b"deep"),
        dir(13, 11, b"z"),
        dir(14, ROOT, b"c"),
        // Separate records of the same files, as a listing of folders gives them.
        file(20, 12, b"one", 100),
        file(20, 14, b"one", 100),
        file(20, 13, b"two", 100),
        file(21, 14, b"x", 7),
        file(21, 10, b"y", 7),
        file(22, 14, b"q", 3),
        file(22, 14, b"p", 3),
    ];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut first = None;
    for _ in 0..100 {
        for i in (1..items.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            items.swap(i, (seed % (i as u64 + 1)) as usize);
        }
        let sizes = folder_sizes(&build(&items));
        assert_eq!(&sizes, first.get_or_insert_with(|| sizes.clone()));
    }
    let sizes = first.unwrap();
    let of = |path: &str| {
        let found = sizes.iter().find(|(p, ..)| p == path.as_bytes()).unwrap();
        (found.1, found.2)
    };
    // The smallest paths are a/z/two, b/y and c/p.
    assert_eq!(of("root/a/z"), (100, 1));
    assert_eq!(of("root/a"), (100, 1));
    assert_eq!(of("root/b/deep"), (0, 0));
    assert_eq!(of("root/b"), (7, 1));
    assert_eq!(of("root/c"), (3, 1));
}

#[test]
fn shared_names_are_compared_component_by_component() {
    // As one string "a.b\f" would come before "a\f"; as components "a" comes first.
    let tree = build(&[
        dir(10, ROOT, b"a.b"),
        dir(11, ROOT, b"a"),
        file(20, 10, b"f", 5),
        file(20, 11, b"f", 5),
    ]);
    let folder = |id| tree.totals(node(&tree, id)).allocated;

    assert_eq!((folder(11), folder(10)), (5, 0));
}

#[test]
fn a_record_with_several_links_keeps_its_first() {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let links = [
        Link {
            parent_id: ROOT,
            name: b"zzz",
        },
        Link {
            parent_id: ROOT,
            name: b"aaa",
        },
    ];
    add(&mut builder, 20, &links, 4096, Flags::default());
    let tree = builder.finish();
    let sizes: Vec<_> = tree
        .children(tree.root())
        .map(|id| (tree.name(id), tree.totals(id).allocated))
        .collect();

    assert_eq!(sizes, [(&b"zzz"[..], 4096), (&b"aaa"[..], 0)]);
}

#[test]
fn every_tree_built_has_a_number_of_its_own_which_an_update_keeps() {
    let mut first = TreeBuilder::new(1, b"root").finish();
    let second = TreeBuilder::new(1, b"root").finish();
    let number = first.number();
    assert_ne!(number, second.number());

    first.apply(&[Change::Remove { file_id: 9 }]);

    assert_eq!(first.number(), number);
}
