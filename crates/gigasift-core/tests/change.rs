use std::collections::{BTreeMap, HashSet};
use std::time::Instant;

use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::record::Flags;
use gigasift_core::snapshot::{self, SnapshotMeta};
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};

const ROOT: u64 = 5;

/// One of each kind of name that is not a single path component.
const REFUSED: [&str; 5] = ["", ".", "..", "a\0b", "a/b"];

fn record(id: u64, links: &[(u64, &str)], size: u64, flags: Flags) -> OwnedRecord {
    OwnedRecord {
        file_id: id,
        links: links
            .iter()
            .map(|&(parent_id, name)| OwnedLink {
                parent_id,
                name: name.as_bytes().to_vec(),
            })
            .collect(),
        logical: size,
        allocated: size,
        modified: id as i64,
        flags,
    }
}

fn file(id: u64, parent: u64, name: &str, size: u64) -> OwnedRecord {
    record(id, &[(parent, name)], size, Flags::default())
}

fn dir(id: u64, parent: u64, name: &str) -> OwnedRecord {
    record(id, &[(parent, name)], 0, Flags::DIRECTORY)
}

fn build_with(root: Option<&OwnedRecord>, records: &[OwnedRecord]) -> Tree {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    for entry in root.into_iter().chain(records) {
        entry.with_record(|r| builder.add(r));
    }
    builder.finish()
}

fn build(records: &[OwnedRecord]) -> Tree {
    build_with(None, records)
}

fn set(record: OwnedRecord) -> Change {
    Change::Set(record)
}

fn remove(file_id: u64) -> Change {
    Change::Remove { file_id }
}

fn node(tree: &Tree, file_id: u64) -> NodeId {
    let nodes = tree.nodes_of(file_id);
    assert_eq!(nodes.len(), 1, "file id {file_id}");
    nodes[0]
}

/// Allocated bytes, files and directories of one entry and everything below it.
fn sums(tree: &Tree, id: NodeId) -> (u64, u64, u64) {
    let totals = tree.totals(id);
    (totals.allocated, totals.files, totals.dirs)
}

fn sums_of(tree: &Tree, file_id: u64) -> (u64, u64, u64) {
    sums(tree, node(tree, file_id))
}

/// Everything a caller can see of every node, in an order that does not depend on node ids.
fn describe(tree: &Tree) -> Vec<String> {
    let mut all = Vec::new();
    let mut pending = vec![tree.root()];
    while let Some(id) = pending.pop() {
        pending.extend(tree.children(id));
        for child in tree.children(id) {
            assert_eq!(tree.parent(child), Some(id));
        }
        assert!(
            Some(id) == tree.orphans() || tree.nodes_of(tree.file_id(id)).contains(&id),
            "node missing from the file id index"
        );
        let own = tree.own(id);
        all.push(format!(
            "{:?} unplaced={} id={} flags={} totals={:?} own={:?} adopted={:?} names={}",
            tree.path(id)
                .iter()
                .map(|name| String::from_utf8_lossy(name))
                .collect::<Vec<_>>(),
            tree.is_unplaced(id),
            tree.file_id(id),
            tree.flags(id).0,
            tree.totals(id),
            own,
            tree.adopted_parent_id(id),
            tree.nodes_of(tree.file_id(id)).len(),
        ));
    }
    assert_eq!(all.len(), tree.len(), "unreachable nodes");
    all.sort();
    all
}

#[test]
fn grow_shrink_and_remove_update_every_ancestor() {
    let mut tree = build(&[
        dir(10, ROOT, "a"),
        dir(11, 10, "b"),
        file(12, 11, "f", 100),
        file(13, 10, "g", 1),
    ]);
    let all = |tree: &Tree| {
        [
            sums(tree, tree.root()),
            sums_of(tree, 10),
            sums_of(tree, 11),
        ]
    };

    tree.apply(&[set(file(12, 11, "f", 500))]);
    assert_eq!(all(&tree), [(501, 2, 3), (501, 2, 2), (500, 1, 1)]);

    let mut newer = file(12, 11, "f", 7);
    newer.modified = 1000;
    tree.apply(&[set(newer)]);
    assert_eq!(all(&tree), [(8, 2, 3), (8, 2, 2), (7, 1, 1)]);
    assert_eq!(tree.totals(tree.root()).newest, 1000);

    tree.apply(&[remove(12)]);
    assert_eq!(all(&tree), [(1, 1, 3), (1, 1, 2), (0, 0, 1)]);
    assert_eq!(tree.totals(tree.root()).newest, 13);
    assert!(tree.nodes_of(12).is_empty());
    assert_eq!(tree.len(), 4);
}

#[test]
fn move_directory_moves_its_totals() {
    let mut tree = build(&[
        dir(10, ROOT, "a"),
        dir(20, ROOT, "b"),
        dir(11, 10, "moved"),
        file(12, 11, "f", 4096),
    ]);
    let moved = node(&tree, 11);

    tree.apply(&[set(dir(11, 20, "renamed"))]);

    assert_eq!(node(&tree, 11), moved);
    assert_eq!(sums_of(&tree, 10), (0, 0, 1));
    assert_eq!(sums_of(&tree, 20), (4096, 1, 2));
    assert_eq!(sums(&tree, tree.root()), (4096, 1, 4));
    let expected: [&[u8]; 4] = [b"root", b"b", b"renamed", b"f"];
    assert_eq!(tree.path(node(&tree, 12)), expected);
    assert_eq!(tree.totals(node(&tree, 10)).newest, 10);
}

#[test]
fn child_listed_before_its_new_parent_is_attached() {
    let mut tree = build(&[]);
    tree.apply(&[set(file(11, 10, "f", 9)), set(dir(10, ROOT, "a"))]);
    assert_eq!(tree.orphans(), None);
    assert_eq!(tree.parent(node(&tree, 11)), Some(node(&tree, 10)));
    assert_eq!(sums(&tree, tree.root()), (9, 1, 2));
}

#[test]
fn adding_and_removing_an_extra_name_keeps_the_size_once() {
    let mut tree = build(&[
        dir(10, ROOT, "a"),
        dir(20, ROOT, "b"),
        file(30, 10, "one", 4096),
    ]);

    let both = record(30, &[(10, "one"), (20, "two")], 4096, Flags::default());
    tree.apply(&[set(both)]);
    assert_eq!(sums(&tree, tree.root()), (4096, 1, 3));
    assert_eq!(sums_of(&tree, 10), (4096, 1, 1));
    assert_eq!(sums_of(&tree, 20), (0, 0, 1));
    assert_eq!(tree.nodes_of(30).len(), 2);

    // The name that carried the size goes away.
    tree.apply(&[set(file(30, 20, "two", 4096))]);
    assert_eq!(sums(&tree, tree.root()), (4096, 1, 3));
    assert_eq!(sums_of(&tree, 10), (0, 0, 1));
    assert_eq!(sums_of(&tree, 20), (4096, 1, 1));
    assert_eq!(tree.flags(node(&tree, 30)), Flags::default());
}

#[test]
fn moving_a_directory_into_its_own_child_does_not_loop() {
    let mut tree = build(&[
        dir(10, ROOT, "a"),
        dir(11, 10, "b"),
        file(12, 11, "f", 4096),
    ]);

    tree.apply(&[set(dir(10, 11, "a"))]);

    let orphans = tree.orphans().expect("orphans node");
    assert_eq!(tree.parent(node(&tree, 10)), Some(orphans));
    assert_eq!(tree.parent(node(&tree, 11)), Some(orphans));
    assert_eq!(tree.adopted_parent_id(node(&tree, 10)), Some(11));
    assert_eq!(tree.adopted_parent_id(node(&tree, 11)), Some(10));
    assert_eq!(sums(&tree, orphans), (4096, 1, 2));
    assert_eq!(sums(&tree, tree.root()), (4096, 1, 3));

    // Breaking the cycle brings both back.
    tree.apply(&[set(dir(10, ROOT, "a"))]);
    assert_eq!(tree.orphans(), None);
    assert_eq!(tree.parent(node(&tree, 11)), Some(node(&tree, 10)));
    assert_eq!(sums_of(&tree, 10), (4096, 1, 2));
    assert_eq!(tree.len(), 4);
}

#[test]
fn children_of_a_removed_directory_wait_for_their_parent() {
    let mut tree = build(&[
        dir(10, ROOT, "a"),
        file(11, 10, "f", 3),
        dir(12, 10, "d"),
        file(13, 12, "g", 4),
    ]);

    tree.apply(&[remove(10)]);
    let orphans = tree.orphans().expect("orphans node");
    assert_eq!(tree.parent(node(&tree, 11)), Some(orphans));
    assert_eq!(tree.parent(node(&tree, 12)), Some(orphans));
    assert_eq!(tree.adopted_parent_id(node(&tree, 12)), Some(10));
    assert_eq!(sums(&tree, orphans), (7, 2, 1));
    assert_eq!(sums(&tree, tree.root()), (7, 2, 2));

    tree.apply(&[set(dir(10, ROOT, "back"))]);
    assert_eq!(tree.orphans(), None);
    assert_eq!(tree.adopted_parent_id(node(&tree, 12)), None);
    assert_eq!(sums_of(&tree, 10), (7, 2, 2));
    assert_eq!(tree.len(), 5);
}

#[test]
fn a_directory_that_becomes_a_link_or_a_file_holds_nothing() {
    for flags in [Flags::DIRECTORY | Flags::LINK, Flags::default()] {
        let mut tree = build(&[dir(10, ROOT, "a"), file(11, 10, "f", 3)]);
        tree.apply(&[set(record(10, &[(ROOT, "a")], 0, flags))]);
        assert_eq!(tree.children(node(&tree, 10)).count(), 0);
        assert_eq!(tree.parent(node(&tree, 11)), tree.orphans());

        tree.apply(&[set(dir(10, ROOT, "a"))]);
        assert_eq!(tree.orphans(), None);
        assert_eq!(sums_of(&tree, 10), (3, 1, 1));
    }
}

#[test]
fn the_last_change_of_a_file_wins() {
    let mut tree = build(&[file(10, ROOT, "f", 1)]);
    tree.apply(&[
        remove(10),
        set(file(10, ROOT, "g", 2)),
        set(file(11, ROOT, "h", 5)),
        remove(11),
        remove(999),
    ]);
    assert_eq!(tree.name(node(&tree, 10)), b"g");
    assert!(tree.nodes_of(11).is_empty());
    assert_eq!(sums(&tree, tree.root()), (2, 1, 1));
    assert_eq!(tree.len(), 2);
}

#[test]
fn a_record_without_names_removes_the_file_and_is_counted_as_skipped() {
    let nameless = |id| set(record(id, &[], 1, Flags::default()));
    let mut tree = build(&[file(10, ROOT, "f", 1)]);

    tree.apply(&[nameless(10)]);
    assert!(tree.nodes_of(10).is_empty());
    assert_eq!(sums(&tree, tree.root()), (0, 0, 1));
    assert_eq!(tree.skipped(), 1);

    // Unknown before or not, a record without names is left out.
    tree.apply(&[nameless(11)]);
    assert_eq!((tree.len(), tree.skipped()), (1, 2));

    // Only the last change of a file counts, and the root needs no name.
    tree.apply(&[nameless(12), remove(12), nameless(ROOT)]);
    assert_eq!(tree.skipped(), 2);

    // The counter only grows.
    tree.apply(&[set(file(10, ROOT, "f", 1))]);
    assert_eq!(tree.skipped(), 2);
}

#[test]
fn changes_that_add_nothing_reserve_nothing() {
    let records: Vec<OwnedRecord> = (0..1000)
        .map(|i| file(100 + i, ROOT, &format!("f{i}"), 1))
        .collect();
    let mut tree = build(&records);
    let reserved = tree.heap_bytes();

    tree.apply(&[]);
    assert_eq!(tree.heap_bytes(), reserved);

    tree.apply(&[set(file(100, ROOT, "f0", 2))]);
    assert_eq!(tree.heap_bytes(), reserved);
    assert_eq!(tree.totals(tree.root()).allocated, 1001);
}

#[test]
fn the_root_keeps_its_place_and_takes_new_values() {
    let mut tree = build(&[file(10, ROOT, "f", 1)]);
    tree.apply(&[remove(ROOT)]);
    assert_eq!(tree.len(), 2);

    let mut new = record(ROOT, &[(ROOT, ".")], 4096, Flags::SYSTEM | Flags::LINK);
    new.modified = 77;
    tree.apply(&[set(new)]);

    let own = tree.own(tree.root());
    assert_eq!((own.allocated, own.modified), (4096, 77));
    assert_eq!(tree.name(tree.root()), b"root");
    assert_eq!(tree.flags(tree.root()), Flags::SYSTEM | Flags::DIRECTORY);
    assert_eq!(sums(&tree, tree.root()), (4097, 1, 1));
    assert_eq!(tree.totals(tree.root()).newest, 77);
}

#[test]
fn saturated_totals_recover_when_an_entry_goes() {
    let mut tree = build(&[file(10, ROOT, "a", u64::MAX), file(11, ROOT, "b", 2)]);
    tree.apply(&[remove(10)]);
    assert_eq!(tree.totals(tree.root()).allocated, 2);
}

#[test]
fn freed_slots_are_reused_and_dead_name_bytes_are_reported() {
    let mut tree = build(&[file(10, ROOT, "abc", 1), file(11, ROOT, "keep", 1)]);
    let (old, kept) = (node(&tree, 10), node(&tree, 11));
    assert_eq!(tree.dead_name_bytes(), 0);

    tree.apply(&[remove(10)]);
    assert_eq!(tree.dead_name_bytes(), 3);
    tree.apply(&[set(file(12, ROOT, "new", 1))]);

    assert_eq!(node(&tree, 12), old);
    assert_eq!(node(&tree, 11), kept);
    assert_eq!(tree.len(), 3);

    tree.apply(&[set(file(11, ROOT, "kept", 2))]);
    assert_eq!(tree.dead_name_bytes(), 3 + 4);
    tree.apply(&[set(file(11, ROOT, "kept", 3))]);
    assert_eq!(tree.dead_name_bytes(), 3 + 4);
}

#[test]
fn the_builder_leaves_out_a_name_that_is_not_one_component() {
    for name in REFUSED {
        let tree = build(&[
            dir(10, ROOT, name),
            file(11, 10, "below", 1),
            file(12, ROOT, name, 2),
            record(13, &[(ROOT, name), (ROOT, "kept")], 4, Flags::default()),
        ]);
        assert_eq!(tree.skipped(), 3, "{name:?}");
        assert!(tree.nodes_of(10).is_empty() && tree.nodes_of(12).is_empty());
        // The child of the refused directory has no parent left.
        let below = node(&tree, 11);
        assert_eq!(tree.parent(below), tree.orphans(), "{name:?}");
        assert_eq!(tree.adopted_parent_id(below), Some(10));
        // The name that stays is the one that carries the size.
        let kept = node(&tree, 13);
        assert_eq!(tree.name(kept), b"kept");
        assert_eq!(tree.flags(kept), Flags::default());
        assert_eq!(sums(&tree, tree.root()), (5, 2, 1), "{name:?}");
    }
}

#[test]
fn apply_leaves_out_a_name_that_is_not_one_component() {
    for name in REFUSED {
        let before = [
            dir(10, ROOT, "a"),
            file(11, 10, "below", 1),
            file(12, ROOT, "f", 2),
            file(13, ROOT, "g", 4),
        ];
        let after = [
            dir(10, ROOT, name),
            file(12, ROOT, name, 2),
            record(13, &[(ROOT, name), (ROOT, "kept")], 4, Flags::default()),
            file(14, ROOT, name, 8),
        ];
        let mut tree = build(&before);
        tree.apply(&after.clone().map(set));

        let mut disk = after.to_vec();
        disk.push(before[1].clone());
        assert_eq!(describe(&tree), describe(&build(&disk)), "{name:?}");
        assert_eq!(tree.skipped(), 4, "{name:?}");
        assert_eq!(tree.parent(node(&tree, 11)), tree.orphans());
    }
}

/// The root is named by whoever chose what to scan.
#[test]
fn the_root_takes_any_name() {
    for name in REFUSED {
        let tree = TreeBuilder::new(ROOT, name.as_bytes()).finish();
        assert_eq!(tree.name(tree.root()), name.as_bytes());
        assert_eq!(tree.skipped(), 0);
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}

/// What the disk holds, from which a fresh scan would build the tree.
#[derive(Default)]
struct Disk {
    root: Option<OwnedRecord>,
    files: BTreeMap<u64, OwnedRecord>,
}

/// Few ids, so that moves often meet cycles, missing parents and reused ids.
const IDS: u64 = 40;

impl Disk {
    fn parent(&self, random: &mut Random) -> u64 {
        let dirs: Vec<u64> = self
            .files
            .values()
            .filter(|r| r.flags.contains(Flags::DIRECTORY))
            .map(|r| r.file_id)
            .collect();
        match random.below(10) {
            0 | 1 => ROOT,
            2 => 100 + random.below(IDS),
            _ if dirs.is_empty() => ROOT,
            _ => dirs[random.below(dirs.len() as u64) as usize],
        }
    }

    fn link(&self, random: &mut Random) -> OwnedLink {
        OwnedLink {
            parent_id: self.parent(random),
            name: match random.below(40) {
                at @ 0..5 => REFUSED[at as usize].as_bytes().to_vec(),
                _ => format!("n{}", random.below(12)).into_bytes(),
            },
        }
    }

    fn new_record(&self, random: &mut Random, id: u64) -> OwnedRecord {
        let flags = match random.below(12) {
            0..=4 => Flags::DIRECTORY,
            5 => Flags::DIRECTORY | Flags::LINK,
            6 => Flags::LINK,
            7 => Flags::HIDDEN,
            _ => Flags::default(),
        };
        let links = 1 + u64::from(random.below(8) == 0) + u64::from(random.below(16) == 0);
        let size = match random.below(30) {
            0 => u64::MAX,
            _ => random.below(10_000),
        };
        OwnedRecord {
            file_id: id,
            links: (0..links).map(|_| self.link(random)).collect(),
            logical: size,
            allocated: size / 2,
            modified: random.below(1000) as i64 - 100,
            flags,
        }
    }

    /// Changes the disk and returns what a journal would report about it.
    fn change(&mut self, random: &mut Random, changes: &mut Vec<Change>) {
        let id = 100 + random.below(IDS);
        if random.below(25) == 0 {
            let mut root = self.new_record(random, ROOT);
            root.links.clear();
            self.root = Some(root.clone());
            changes.push(set(root));
            return;
        }
        let Some(mut record) = self.files.get(&id).cloned() else {
            if random.below(10) == 0 {
                changes.push(remove(id));
            } else {
                let record = self.new_record(random, id);
                self.files.insert(id, record.clone());
                changes.push(set(record));
            }
            return;
        };
        let at = random.below(record.links.len() as u64) as usize;
        match random.below(10) {
            0 => {
                record.links[at].name = match random.below(6) {
                    0 => REFUSED[random.below(5) as usize].as_bytes().to_vec(),
                    _ => format!("r{}", random.below(12)).into_bytes(),
                }
            }
            1 | 2 => record.links[at].parent_id = self.parent(random),
            3 => record.links.push(self.link(random)),
            4 => {
                record.links.remove(at);
            }
            5 => record = self.new_record(random, id),
            6 => record.logical = random.below(10_000),
            7 => {
                // A whole directory, with what it holds listed too.
                let mut doomed = vec![id];
                let mut next = 0;
                while let Some(&parent) = doomed.get(next) {
                    for r in self.files.values() {
                        if r.links.iter().any(|l| l.parent_id == parent)
                            && !doomed.contains(&r.file_id)
                        {
                            doomed.push(r.file_id);
                        }
                    }
                    next += 1;
                }
                for id in doomed {
                    self.files.remove(&id);
                    changes.push(remove(id));
                }
                return;
            }
            // The entry alone, even if it still holds others.
            8 => record.links.clear(),
            // The journal names it, but none of its names could be read.
            _ => {
                record.links.clear();
                self.files.remove(&id);
                changes.push(set(record));
                return;
            }
        }
        if record.links.is_empty() {
            self.files.remove(&id);
            changes.push(remove(id));
        } else {
            self.files.insert(id, record.clone());
            changes.push(set(record));
        }
    }

    fn scan(&self) -> Tree {
        let records: Vec<OwnedRecord> = self.files.values().cloned().collect();
        build_with(self.root.as_ref(), &records)
    }
}

fn saved_and_loaded(tree: &Tree) -> Tree {
    let meta = SnapshotMeta {
        volume_id: 1,
        taken_at: 2,
        cursor: Vec::new(),
    };
    let mut bytes = Vec::new();
    snapshot::save(tree, &meta, &mut bytes).unwrap();
    snapshot::load(&mut &bytes[..]).unwrap().0
}

/// What the last change of each file in the batch leaves out: its refused
/// names, or the file itself if it comes without any.
fn left_out(changes: &[Change]) -> u64 {
    let mut seen = HashSet::new();
    let mut count = 0;
    for change in changes.iter().rev() {
        let (id, missing) = match change {
            Change::Set(record) if record.links.is_empty() => (record.file_id, 1),
            Change::Set(record) => {
                let refused = |link: &&OwnedLink| REFUSED.iter().any(|n| n.as_bytes() == link.name);
                let refused = record.links.iter().filter(refused).count();
                (record.file_id, refused as u64)
            }
            Change::Remove { file_id } => (*file_id, 0),
        };
        if seen.insert(id) && id != ROOT {
            count += missing;
        }
    }
    count
}

#[test]
fn applying_changes_equals_building_from_scratch() {
    for seed in 0..200u64 {
        // Shown only if the test fails.
        println!("seed {seed}");
        let mut random = Random(seed);
        let mut disk = Disk::default();
        for _ in 0..random.below(60) {
            disk.change(&mut random, &mut Vec::new());
        }
        let mut tree = disk.scan();
        let mut skipped = tree.skipped();
        let mut done = 0;
        while done < 500 {
            let batch = 1 + match random.below(3) {
                0 => random.below(3),
                1 => random.below(20),
                _ => random.below(80),
            };
            let mut changes = Vec::new();
            for _ in 0..batch {
                disk.change(&mut random, &mut changes);
            }
            done += batch;
            tree.apply(&changes);
            skipped += left_out(&changes);

            let fresh = disk.scan();
            assert_eq!(
                describe(&tree),
                describe(&fresh),
                "seed {seed}, after {done}"
            );
            assert_eq!(tree.orphans().is_some(), fresh.orphans().is_some());
            assert_eq!(tree.skipped(), skipped, "seed {seed}, after {done}");
            // Ids nothing has any more, and the one free slots hold.
            let gone = (100..100 + IDS).filter(|id| !disk.files.contains_key(id));
            for id in gone.chain([0]) {
                assert!(tree.nodes_of(id).is_empty(), "seed {seed}, id {id}");
            }
            // Every other run goes on from a saved copy of the changed tree.
            let loaded = saved_and_loaded(&tree);
            assert_eq!(
                describe(&loaded),
                describe(&tree),
                "seed {seed}, after {done}"
            );
            if seed % 2 == 1 {
                tree = loaded;
            }
        }
    }
}

/// `cargo test --release -p gigasift-core --test change -- --ignored --nocapture`
#[test]
#[ignore = "timing, meaningful only in release"]
fn large_batches_stay_fast() {
    const FILES: u64 = 1_000_000;
    const CHANGES: u64 = 200_000;
    let mut random = Random(1);

    for per_dir in [20, FILES] {
        let dirs = FILES / per_dir;
        let dir_id = |i: u64| 10_000_000 + i;
        let mut records: Vec<OwnedRecord> = (0..dirs)
            .map(|i| {
                let parent = if i < 100 { ROOT } else { dir_id(i / 100) };
                dir(dir_id(i), parent, &format!("d{i}"))
            })
            .collect();
        records.extend((0..FILES).map(|i| file(100 + i, dir_id(i / per_dir), &format!("f{i}"), 1)));
        let mut tree = build(&records);
        drop(records);

        // Distinct files spread over the whole disk: removed, grown, moved and new.
        let changes: Vec<Change> = (0..CHANGES)
            .map(|i| {
                let id = 100 + i * (FILES / CHANGES);
                match i % 4 {
                    0 => remove(id),
                    1 => set(file(
                        id,
                        dir_id((id - 100) / per_dir),
                        &format!("f{}", id - 100),
                        2,
                    )),
                    2 => set(file(id, dir_id(random.below(dirs)), "moved", 1)),
                    _ => set(file(FILES + 1000 + i, dir_id(random.below(dirs)), "new", 1)),
                }
            })
            .collect();
        let start = Instant::now();
        tree.apply(&changes);
        let elapsed = start.elapsed();
        println!("{CHANGES} changes, {per_dir} files per directory: {elapsed:?}");
        assert_eq!(tree.totals(tree.root()).files, FILES);
        assert!(elapsed.as_secs_f64() < 1.0);

        let start = Instant::now();
        tree.apply(&[remove(101)]);
        println!(
            "one removal, {per_dir} files per directory: {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn ids_of_removed_nodes_are_told_apart() {
    let mut tree = build(&[
        file(10, ROOT, "a", 1),
        dir(20, ROOT, "d"),
        file(21, 20, "b", 1),
    ]);
    let [a, d, b] = [10, 20, 21].map(|id| node(&tree, id));
    assert_eq!(tree.id_limit(), tree.len());

    tree.apply(&[remove(10)]);
    assert!(!tree.contains(a));
    assert!([tree.root(), d, b].iter().all(|&id| tree.contains(id)));
    assert_eq!((tree.len(), tree.id_limit()), (3, 4));
    assert!((b.0 as usize) < tree.id_limit());
    assert!(!tree.contains(NodeId(tree.id_limit() as u32)));

    // The slot is used again, here also by the orphans node.
    tree.apply(&[set(file(30, 999, "lost", 1))]);
    let live = (0..tree.id_limit() as u32).filter(|&n| tree.contains(NodeId(n)));
    assert_eq!(live.count(), tree.len());
    assert!(tree.orphans().is_some_and(|orphans| tree.contains(orphans)));
}
