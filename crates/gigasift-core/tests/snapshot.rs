use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::snapshot::{
    MAX_CURSOR_BYTES, SnapshotError, SnapshotMeta, load, load_sized, save,
};
use gigasift_core::tree::{NodeId, Own, Totals, Tree, TreeBuilder};

const ROOT: u64 = 5;

// Offsets in a saved scan, for crafting files that pass the checksum.
const VERSION: usize = 4;
const CURSOR_LEN: usize = 24;
const NODE_SIZE: usize = 42;

fn add(builder: &mut TreeBuilder, id: u64, links: &[(u64, &[u8])], size: u64, flags: Flags) {
    let links: Vec<Link<'_>> = links
        .iter()
        .map(|&(parent_id, name)| Link { parent_id, name })
        .collect();
    builder.add(&Record {
        file_id: id,
        links: &links,
        logical: size,
        allocated: size * 2,
        modified: id as i64,
        flags,
    });
}

/// Nested directories, a file with two names, a link and two unplaced entries.
/// Children come before their parents, so saving has to reorder the nodes.
fn sample() -> Tree {
    let mut builder = TreeBuilder::new(ROOT, b"C:");
    add(
        &mut builder,
        12,
        &[(11, b"deep.bin")],
        100,
        Flags::default(),
    );
    add(&mut builder, 11, &[(10, b"inner")], 7, Flags::DIRECTORY);
    add(&mut builder, 10, &[(ROOT, b"outer")], 3, Flags::DIRECTORY);
    let two_names: [(u64, &[u8]); 2] = [(10, b"first"), (ROOT, b"second\xff")];
    add(&mut builder, 13, &two_names, 50, Flags::HIDDEN);
    add(
        &mut builder,
        14,
        &[(ROOT, b"junction")],
        0,
        Flags::DIRECTORY | Flags::LINK,
    );
    add(&mut builder, 15, &[(999, b"lost")], 9, Flags::default());
    add(&mut builder, 16, &[(998, b"lost dir")], 0, Flags::DIRECTORY);
    add(&mut builder, 17, &[(16, b"below lost")], 4, Flags::SYSTEM);
    // A record without a name is skipped, and counted.
    add(&mut builder, 18, &[], 1, Flags::default());
    builder.finish()
}

fn meta() -> SnapshotMeta {
    SnapshotMeta {
        volume_id: 0x0123_4567_89ab_cdef,
        taken_at: -42,
        cursor: vec![1, 2, 3],
    }
}

fn bytes_of(tree: &Tree, meta: &SnapshotMeta) -> Vec<u8> {
    let mut bytes = Vec::new();
    save(tree, meta, &mut bytes).expect("saving to memory");
    bytes
}

fn load_bytes(bytes: &[u8]) -> Result<(Tree, SnapshotMeta), SnapshotError> {
    load(&mut &bytes[..])
}

/// Everything the tree tells about one node, by path so that ids may change.
#[derive(Debug, PartialEq)]
struct Seen {
    path: Vec<Vec<u8>>,
    file_id: u64,
    flags: Flags,
    own: Own,
    totals: Totals,
    adopted_parent_id: Option<u64>,
    unplaced: bool,
    names_of_file: usize,
}

/// Every node, parents before children and siblings in the order of the tree.
fn seen(tree: &Tree) -> Vec<Seen> {
    let mut queue: Vec<NodeId> = vec![tree.root()];
    let mut next = 0;
    while let Some(&id) = queue.get(next) {
        for child in tree.children(id) {
            assert_eq!(tree.parent(child), Some(id));
            queue.push(child);
        }
        next += 1;
    }
    queue
        .into_iter()
        .map(|id| Seen {
            path: tree.path(id).iter().map(|name| name.to_vec()).collect(),
            file_id: tree.file_id(id),
            flags: tree.flags(id),
            own: tree.own(id),
            totals: tree.totals(id),
            adopted_parent_id: tree.adopted_parent_id(id),
            unplaced: tree.is_unplaced(id),
            names_of_file: tree.nodes_of(tree.file_id(id)).len(),
        })
        .collect()
}

/// Rewrites the checksum after a change, as a deliberate forger would.
fn seal(bytes: &mut [u8]) {
    let body = bytes.len() - 4;
    let crc = crc32fast::hash(&bytes[..body]);
    bytes[body..].copy_from_slice(&crc.to_le_bytes());
}

struct Layout {
    nodes: usize,
    node_count: usize,
    by_file_id: usize,
    adopted: usize,
}

fn layout(bytes: &[u8]) -> Layout {
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let counts = CURSOR_LEN + 4 + word(CURSOR_LEN);
    let node_count = word(counts);
    let orphans = word(counts + 4);
    let nodes = counts + 20;
    let by_file_id = nodes + node_count * NODE_SIZE;
    let listed = node_count - usize::from(orphans != u32::MAX as usize);
    Layout {
        nodes,
        node_count,
        by_file_id,
        adopted: by_file_id + listed * 4,
    }
}

/// Offset of one field of one node: 0 file id, 8 logical, 32 parent, 36 name
/// length, 40 flags.
fn field(bytes: &[u8], node: usize, offset: usize) -> usize {
    layout(bytes).nodes + node * NODE_SIZE + offset
}

fn patched(at: usize, value: &[u8]) -> Result<(Tree, SnapshotMeta), SnapshotError> {
    let mut bytes = bytes_of(&sample(), &meta());
    bytes[at..at + value.len()].copy_from_slice(value);
    seal(&mut bytes);
    load_bytes(&bytes)
}

fn assert_corrupt(result: Result<(Tree, SnapshotMeta), SnapshotError>, what: &str) {
    match result {
        Err(SnapshotError::Corrupt) => {}
        Err(other) => panic!("{what}: {other:?}"),
        Ok(_) => panic!("{what}: loaded"),
    }
}

/// Index in the saved order of the only node with this name.
fn saved_index(name: &[u8]) -> usize {
    let tree = sample();
    let found: Vec<usize> = seen(&tree)
        .iter()
        .enumerate()
        .filter(|(_, node)| node.path.last().is_some_and(|last| last == name))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(found.len(), 1);
    found[0]
}

#[test]
fn round_trip_keeps_tree_and_meta() {
    let tree = sample();
    let (loaded, loaded_meta) = load_bytes(&bytes_of(&tree, &meta())).unwrap();
    assert_eq!(loaded_meta, meta());
    assert_eq!(seen(&loaded), seen(&tree));
    assert_eq!(loaded.len(), tree.len());
    assert_eq!((loaded.skipped(), tree.skipped()), (1, 1));
    let root = loaded.totals(loaded.root());
    // 100 + 7 + 3 + 50 + 9 + 4, the second name weighing nothing.
    assert_eq!((root.logical, root.allocated, root.files), (173, 346, 4));
    let orphans = loaded.orphans().expect("orphans");
    assert_eq!(loaded.children(orphans).count(), 2);
    assert_eq!(loaded.nodes_of(13).len(), 2);
    // A second trip changes nothing.
    assert_eq!(bytes_of(&loaded, &loaded_meta), bytes_of(&tree, &meta()));
}

#[test]
fn a_tree_with_only_its_root_round_trips() {
    let tree = TreeBuilder::new(ROOT, b"").finish();
    let empty = SnapshotMeta {
        volume_id: 0,
        taken_at: 0,
        cursor: Vec::new(),
    };
    let (loaded, loaded_meta) = load_bytes(&bytes_of(&tree, &empty)).unwrap();
    assert_eq!(loaded_meta, empty);
    assert_eq!(seen(&loaded), seen(&tree));
}

#[test]
fn truncated_at_every_length_is_an_error() {
    let bytes = bytes_of(&sample(), &meta());
    for length in 0..bytes.len() {
        assert!(load_bytes(&bytes[..length]).is_err(), "length {length}");
    }
}

#[test]
fn any_flipped_byte_is_an_error() {
    let bytes = bytes_of(&sample(), &meta());
    for at in 0..bytes.len() {
        for mask in [0x01, 0x80, 0xff] {
            let mut flipped = bytes.clone();
            flipped[at] ^= mask;
            assert!(load_bytes(&flipped).is_err(), "byte {at} mask {mask}");
        }
    }
}

#[test]
fn bytes_after_the_checksum_are_corrupt() {
    let mut bytes = bytes_of(&sample(), &meta());
    bytes.push(0);
    assert_corrupt(load_bytes(&bytes), "trailing byte");
}

#[test]
fn a_foreign_file_is_not_a_snapshot() {
    for bytes in [&b""[..], b"UNH", b"PK\x03\x04 and more"] {
        assert!(matches!(
            load_bytes(bytes),
            Err(SnapshotError::NotASnapshot)
        ));
    }
}

#[test]
fn newer_version_is_unsupported() {
    assert!(matches!(
        patched(VERSION, &2u32.to_le_bytes()),
        Err(SnapshotError::UnsupportedVersion(2))
    ));
}

#[test]
fn valid_crc_with_out_of_range_index_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let at = layout(&bytes);
    let count = (at.node_count as u32).to_le_bytes();
    let parent = field(&bytes, 1, 32);
    assert_corrupt(patched(parent, &count), "parent");
    assert_corrupt(patched(at.by_file_id, &count), "file id order");
    assert_corrupt(patched(at.adopted, &count), "adopted node");
    // The orphans index follows the node count.
    assert_corrupt(patched(at.nodes - 16, &count), "orphans");
}

#[test]
fn valid_crc_with_cycle_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let outer = saved_index(b"outer");
    let inner = saved_index(b"inner");
    let parent = field(&bytes, outer, 32);
    assert_corrupt(patched(parent, &(inner as u32).to_le_bytes()), "two nodes");
    assert_corrupt(patched(parent, &(outer as u32).to_le_bytes()), "own parent");
    let root_parent = field(&bytes, 0, 32);
    assert_corrupt(patched(root_parent, &0u32.to_le_bytes()), "root");
}

#[test]
fn valid_crc_with_impossible_parents_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let below_lost = field(&bytes, saved_index(b"below lost"), 32);
    for name in [&b"junction"[..], b"lost"] {
        let parent = saved_index(name) as u32;
        assert_corrupt(patched(below_lost, &parent.to_le_bytes()), "parent");
    }
    let second_root = field(&bytes, 1, 32);
    assert_corrupt(patched(second_root, &u32::MAX.to_le_bytes()), "no parent");
}

#[test]
fn valid_crc_with_impossible_flags_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let deep = saved_index(b"deep.bin");
    let synthetic = Flags::SYNTHETIC.0.to_le_bytes();
    let at = field(&bytes, deep, 40);
    assert_corrupt(patched(at, &synthetic), "second synthetic node");
    let root = field(&bytes, 0, 40);
    assert_corrupt(patched(root, &0u16.to_le_bytes()), "root is a file");
    let orphans = field(&bytes, saved_index(b"<orphans>"), 40);
    let plain = Flags::DIRECTORY.0.to_le_bytes();
    assert_corrupt(patched(orphans, &plain), "orphans not synthetic");
}

#[test]
fn valid_crc_with_a_file_counted_twice_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let second = field(&bytes, saved_index(b"second\xff"), 40);
    assert_corrupt(patched(second, &Flags::HIDDEN.0.to_le_bytes()), "two names");
    // A further name must weigh nothing.
    let size = field(&bytes, saved_index(b"second\xff"), 8);
    assert_corrupt(patched(size, &1u64.to_le_bytes()), "heavy extra name");
}

#[test]
fn valid_crc_with_a_wrong_file_id_order_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let at = layout(&bytes).by_file_id;
    let first = bytes[at..at + 4].to_vec();
    assert_corrupt(patched(at + 4, &first), "repeated node");
    let id = field(&bytes, 1, 0);
    assert_corrupt(patched(id, &u64::MAX.to_le_bytes()), "unsorted");
}

#[test]
fn valid_crc_with_unverified_lengths_is_an_error() {
    let bytes = bytes_of(&sample(), &meta());
    let counts = layout(&bytes).nodes - 20;
    let huge = (u32::MAX - 1).to_le_bytes();
    assert_corrupt(patched(counts, &huge), "node count");
    assert_corrupt(patched(counts + 8, &huge), "adopted count");
    assert_corrupt(patched(field(&bytes, 1, 36), &huge), "name length");
    assert_corrupt(
        patched(CURSOR_LEN, &(MAX_CURSOR_BYTES as u32 + 1).to_le_bytes()),
        "cursor",
    );
    assert_corrupt(patched(counts, &0u32.to_le_bytes()), "no root");
}

#[test]
fn totals_are_recomputed_from_the_nodes() {
    let bytes = bytes_of(&sample(), &meta());
    let size = field(&bytes, saved_index(b"deep.bin"), 8);
    let (tree, _) = patched(size, &1000u64.to_le_bytes()).unwrap();
    assert_eq!(tree.totals(tree.root()).logical, 1073);
}

#[test]
fn a_cursor_over_the_limit_is_not_saved() {
    assert_eq!(MAX_CURSOR_BYTES, 64 * 1024);
    let tree = sample();
    let mut too_long = meta();
    too_long.cursor = vec![7; MAX_CURSOR_BYTES + 1];
    let error = save(&tree, &too_long, &mut Vec::new()).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    too_long.cursor.truncate(MAX_CURSOR_BYTES);
    let (_, loaded) = load_bytes(&bytes_of(&tree, &too_long)).unwrap();
    assert_eq!(loaded.cursor, too_long.cursor);
}

#[test]
fn read_errors_are_passed_on() {
    struct Failing;
    impl std::io::Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
    }
    match load(&mut Failing) {
        Err(SnapshotError::Io(error)) => {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        }
        _ => panic!("expected the read error"),
    }
}

#[test]
fn a_snapshot_of_many_blocks_survives_short_reads() {
    /// Hands out a few thousand bytes at a time, never the same amount twice.
    struct Trickle<'a>(&'a [u8], usize);
    impl std::io::Read for Trickle<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.1 = self.1 % 8191 + 1;
            let now = self.1.min(buffer.len()).min(self.0.len());
            buffer[..now].copy_from_slice(&self.0[..now]);
            self.0 = &self.0[now..];
            Ok(now)
        }
    }

    let mut builder = TreeBuilder::new(ROOT, b"root");
    for id in 100..30_100u64 {
        let name = format!("{id:0100}");
        add(
            &mut builder,
            id,
            &[(ROOT, name.as_bytes())],
            1,
            Flags::default(),
        );
    }
    let tree = builder.finish();
    let bytes = bytes_of(&tree, &meta());
    assert!(bytes.len() > 4 << 20);
    let (loaded, loaded_meta) = load(&mut Trickle(&bytes, 0)).unwrap();
    assert_eq!(bytes_of(&loaded, &loaded_meta), bytes);
    assert_eq!(loaded.totals(loaded.root()).logical, 30_000);
    let last = loaded.nodes_of(30_099)[0];
    assert_eq!(loaded.name(last), format!("{:0100}", 30_099).as_bytes());
}

// Offsets from the first of the header counts.
const NODE_COUNT: usize = 0;
const ORPHANS: usize = 4;
const ADOPTED_COUNT: usize = 8;

fn counts(bytes: &[u8]) -> usize {
    layout(bytes).nodes - 20
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// Offset and length of the name of one node.
fn name_of(bytes: &[u8], node: usize) -> (usize, usize) {
    let adopted = word(bytes, counts(bytes) + ADOPTED_COUNT) as usize;
    let length = |i| word(bytes, field(bytes, i, 36)) as usize;
    let start = layout(bytes).adopted + adopted * 12;
    (start + (0..node).map(length).sum::<usize>(), length(node))
}

/// A sealed copy of the sample in which one node has another name.
fn renamed(node: usize, name: &[u8]) -> Vec<u8> {
    let mut bytes = bytes_of(&sample(), &meta());
    let (at, length) = name_of(&bytes, node);
    let name_len = field(&bytes, node, 36);
    put(&mut bytes, name_len, name.len() as u32);
    bytes.splice(at..at + length, name.iter().copied());
    seal(&mut bytes);
    bytes
}

/// Loads an input that fails once `prefix` is used up: `Corrupt` means that the
/// loader needed nothing more to refuse it.
fn assert_refused_within(prefix: &[u8], what: &str) {
    assert_corrupt(load(&mut Then(prefix)), what);
}

struct Then<'a>(&'a [u8]);

impl std::io::Read for Then<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.0.is_empty() {
            return Err(std::io::Error::other("read past the bad entry"));
        }
        std::io::Read::read(&mut self.0, buffer)
    }
}

/// A directory with two names and something in it.
fn linked_directory() -> Tree {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let names: [(u64, &[u8]); 2] = [(ROOT, b"one"), (ROOT, b"two")];
    add(&mut builder, 20, &names, 5, Flags::DIRECTORY);
    add(&mut builder, 21, &[(20, b"inside")], 6, Flags::default());
    builder.finish()
}

#[test]
fn a_directory_with_two_names_round_trips() {
    let tree = linked_directory();
    let (loaded, _) = load_bytes(&bytes_of(&tree, &meta())).unwrap();
    assert_eq!(seen(&loaded), seen(&tree));
}

#[test]
fn a_tree_scanned_from_a_link_round_trips() {
    let mut builder = TreeBuilder::new(ROOT, b"C:\\link/");
    add(&mut builder, ROOT, &[], 0, Flags::DIRECTORY | Flags::LINK);
    add(&mut builder, 10, &[(ROOT, b"a")], 1, Flags::default());
    let tree = builder.finish();
    let (loaded, _) = load_bytes(&bytes_of(&tree, &meta())).unwrap();
    assert_eq!(seen(&loaded), seen(&tree));
}

#[test]
fn valid_crc_with_a_file_without_a_primary_name_is_corrupt() {
    let mut bytes = bytes_of(&sample(), &meta());
    let deep = saved_index(b"deep.bin");
    let sizes = field(&bytes, deep, 8);
    bytes[sizes..sizes + 16].fill(0);
    let flags = field(&bytes, deep, 40);
    bytes[flags..flags + 2].copy_from_slice(&Flags::EXTRA_NAME.0.to_le_bytes());
    seal(&mut bytes);
    assert_corrupt(load_bytes(&bytes), "no primary name");
}

#[test]
fn valid_crc_with_children_under_a_further_name_is_corrupt() {
    let tree = linked_directory();
    let nodes = seen(&tree);
    let index = |name: &[u8]| {
        nodes
            .iter()
            .position(|node| node.path.last().is_some_and(|last| last == name))
            .unwrap()
    };
    let mut bytes = bytes_of(&tree, &meta());
    let parent = field(&bytes, index(b"inside"), 32);
    put(&mut bytes, parent, index(b"two") as u32);
    seal(&mut bytes);
    assert_corrupt(load_bytes(&bytes), "child of an extra name");
}

#[test]
fn valid_crc_with_an_adopted_node_without_its_parent_id_is_corrupt() {
    let mut bytes = bytes_of(&sample(), &meta());
    let at = counts(&bytes) + ADOPTED_COUNT;
    put(&mut bytes, at, 1);
    let first = layout(&bytes).adopted;
    bytes.drain(first..first + 12);
    seal(&mut bytes);
    assert_corrupt(load_bytes(&bytes), "one parent id short");
}

#[test]
fn valid_crc_with_an_empty_orphans_node_is_corrupt() {
    let mut bytes = bytes_of(&sample(), &meta());
    for name in [&b"lost"[..], b"lost dir"] {
        let parent = field(&bytes, saved_index(name), 32);
        put(&mut bytes, parent, 0);
    }
    let at = counts(&bytes) + ADOPTED_COUNT;
    put(&mut bytes, at, 0);
    let first = layout(&bytes).adopted;
    bytes.drain(first..first + 24);
    seal(&mut bytes);
    assert_corrupt(load_bytes(&bytes), "empty orphans node");
}

#[test]
fn valid_crc_with_a_renamed_orphans_node_is_corrupt() {
    let bytes = renamed(saved_index(b"<orphans>"), b"Windows");
    assert_corrupt(load_bytes(&bytes), "orphans name");
}

#[test]
fn a_name_that_is_not_one_component_is_corrupt() {
    let inner = saved_index(b"inner");
    for name in [&b""[..], b".", b"..", b"a\0b", b"a/b", b"/"] {
        assert_corrupt(load_bytes(&renamed(inner, name)), &format!("{name:?}"));
    }
    for name in [&b"a\\b"[..], b"...", b"..a", b".a"] {
        let (tree, _) = load_bytes(&renamed(inner, name)).unwrap();
        assert!(
            seen(&tree)
                .iter()
                .any(|node| node.path.last().unwrap() == name)
        );
    }
    // The root is named by whoever chose what to scan.
    for name in [&b""[..], b"/", b".."] {
        let (tree, _) = load_bytes(&renamed(0, name)).unwrap();
        assert_eq!(tree.name(tree.root()), name);
    }
}

#[test]
fn a_scan_that_met_refused_names_is_still_saved() {
    let mut builder = TreeBuilder::new(ROOT, b"/");
    for (id, name) in [(10, &b""[..]), (11, b"."), (12, b".."), (13, b"a\0b")] {
        add(&mut builder, id, &[(ROOT, name)], 1, Flags::DIRECTORY);
        add(
            &mut builder,
            id + 10,
            &[(id, b"below")],
            2,
            Flags::default(),
        );
    }
    add(
        &mut builder,
        30,
        &[(ROOT, b"a/b"), (ROOT, b"fine")],
        4,
        Flags::default(),
    );
    let tree = builder.finish();
    assert_eq!(tree.skipped(), 5);

    let (loaded, _) = load_bytes(&bytes_of(&tree, &meta())).unwrap();
    assert_eq!(seen(&loaded), seen(&tree));
    assert_eq!(loaded.skipped(), 5);
    assert_eq!(loaded.totals(loaded.root()).files, 5);
}

#[test]
fn counts_that_cannot_go_together_are_refused_from_the_header() {
    let bytes = bytes_of(&sample(), &meta());
    let at = counts(&bytes);
    let nodes = word(&bytes, at + NODE_COUNT);
    let cases: [&[(usize, u32)]; 7] = [
        &[(NODE_COUNT, 0)],
        &[
            (NODE_COUNT, u32::MAX),
            (ORPHANS, u32::MAX),
            (ADOPTED_COUNT, 0),
        ],
        &[(ORPHANS, u32::MAX)],
        &[(ORPHANS, nodes)],
        &[(ORPHANS, 0)],
        &[(ADOPTED_COUNT, 0)],
        &[(ADOPTED_COUNT, nodes - 1)],
    ];
    for case in cases {
        let mut forged = bytes.clone();
        for &(offset, value) in case {
            put(&mut forged, at + offset, value);
        }
        assert_refused_within(&forged[..layout(&bytes).nodes], &format!("{case:?}"));
    }
}

#[test]
fn each_entry_is_checked_as_it_arrives() {
    let bytes = bytes_of(&sample(), &meta());
    let at = layout(&bytes);
    let names = name_of(&bytes, 0).0;

    let mut forged = bytes.clone();
    put(&mut forged, at.by_file_id, at.node_count as u32);
    assert_refused_within(&forged[..at.by_file_id + 4], "file id order");

    let mut forged = bytes.clone();
    put(&mut forged, at.adopted, 0);
    assert_refused_within(&forged[..at.adopted + 12], "adopted node");

    // One parent id fewer than the orphans node has children.
    let mut forged = bytes.clone();
    put(&mut forged, counts(&bytes) + ADOPTED_COUNT, 1);
    assert_refused_within(&forged[..at.by_file_id], "adopted count");

    let inner = saved_index(b"inner");
    let (start, length) = name_of(&bytes, inner);
    assert!(start > names);
    let mut forged = bytes.clone();
    forged[start] = b'/';
    assert_refused_within(&forged[..start + length], "name");
}

#[test]
fn valid_crc_with_a_linked_root_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let flags = (Flags::DIRECTORY | Flags::LINK).0.to_le_bytes();
    assert_corrupt(patched(field(&bytes, 0, 40), &flags), "linked root");
}

fn owned(id: u64, links: &[(u64, &str)], size: u64, flags: Flags) -> OwnedRecord {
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
        allocated: size * 2,
        modified: id as i64,
        flags,
    }
}

fn built(records: &[OwnedRecord]) -> Tree {
    let mut builder = TreeBuilder::new(ROOT, b"C:");
    for record in records {
        record.with_record(|r| builder.add(r));
    }
    builder.finish()
}

/// Sorted, for trees whose children are in a different order.
fn seen_in_any_order(tree: &Tree) -> Vec<Seen> {
    let mut all = seen(tree);
    all.sort_by(|a, b| (&a.path, a.file_id).cmp(&(&b.path, b.file_id)));
    all
}

#[test]
fn a_tree_changed_in_place_round_trips_and_takes_more_changes() {
    let dir = |id, parent, name| owned(id, &[(parent, name)], 0, Flags::DIRECTORY);
    let file = |id, parent, name, size| owned(id, &[(parent, name)], size, Flags::default());
    let linked = |id, links, size| owned(id, links, size, Flags::default());

    let mut tree = built(&[
        dir(10, ROOT, "a"),
        dir(11, 10, "b"),
        file(12, 11, "gone", 1),
        file(13, 10, "renamed", 2),
        linked(14, &[(10, "first"), (11, "second")], 3),
        file(15, ROOT, "gone too", 4),
        file(16, ROOT, "also gone", 5),
        file(21, ROOT, "gone three", 6),
        file(22, ROOT, "gone four", 7),
        file(23, ROOT, "gone five", 8),
        file(24, ROOT, "last", 9),
    ]);
    tree.apply(&[
        Change::Remove { file_id: 12 },
        Change::Remove { file_id: 15 },
        Change::Remove { file_id: 16 },
        Change::Remove { file_id: 21 },
        Change::Remove { file_id: 22 },
        Change::Remove { file_id: 23 },
        Change::Set(file(13, 11, "a longer new name", 20)),
        // The first name goes, and the one left carries the size.
        Change::Set(file(14, 11, "second", 30)),
        // The primary name is deeper than the other, so it is saved after it.
        Change::Set(linked(17, &[(11, "deep"), (ROOT, "shallow")], 40)),
        Change::Set(file(18, 999, "lost", 50)),
    ]);
    // The changes in the order a fresh scan would list them.
    let mut disk = vec![
        dir(10, ROOT, "a"),
        dir(11, 10, "b"),
        file(13, 11, "a longer new name", 20),
        file(14, 11, "second", 30),
        linked(17, &[(11, "deep"), (ROOT, "shallow")], 40),
        file(18, 999, "lost", 50),
        file(24, ROOT, "last", 9),
    ];
    assert!(tree.dead_name_bytes() > 0);
    assert_eq!(seen_in_any_order(&tree), seen_in_any_order(&built(&disk)));
    let highest = seen_ids(&tree).into_iter().max().unwrap();
    assert!(highest as usize >= tree.len(), "no free slot left behind");

    let (mut loaded, _) = load_bytes(&bytes_of(&tree, &meta())).unwrap();
    assert_eq!(seen(&loaded), seen(&tree));
    assert_eq!(loaded.len(), tree.len());
    assert_eq!(loaded.skipped(), tree.skipped());
    assert_eq!(loaded.dead_name_bytes(), 0);
    let positions = seen(&loaded);
    let position = |name: &[u8]| {
        positions
            .iter()
            .position(|node| node.path.last().is_some_and(|last| last == name))
            .unwrap()
    };
    assert!(position(b"shallow") < position(b"deep"));

    loaded.apply(&[
        Change::Remove { file_id: 18 },
        Change::Set(dir(19, 11, "new")),
        Change::Set(file(17, 19, "moved", 41)),
        Change::Set(file(20, 998, "lost later", 60)),
    ]);
    disk.retain(|record| ![17, 18].contains(&record.file_id));
    disk.extend([
        dir(19, 11, "new"),
        file(17, 19, "moved", 41),
        file(20, 998, "lost later", 60),
    ]);
    assert_eq!(seen_in_any_order(&loaded), seen_in_any_order(&built(&disk)));
    let (again, _) = load_bytes(&bytes_of(&loaded, &meta())).unwrap();
    assert_eq!(seen(&again), seen(&loaded));
}

/// Node numbers, which after changes can go beyond the number of nodes.
fn seen_ids(tree: &Tree) -> Vec<u32> {
    let mut queue: Vec<NodeId> = vec![tree.root()];
    let mut next = 0;
    while let Some(&id) = queue.get(next) {
        queue.extend(tree.children(id));
        next += 1;
    }
    queue.into_iter().map(|id| id.0).collect()
}

#[test]
fn files_in_several_records_with_refused_names_keep_one_primary_name_and_are_saved() {
    type Names = Vec<(u64, &'static [u8])>;
    let dir = |id, name: &'static [u8]| (id, vec![(ROOT, name)], Flags::DIRECTORY);
    let file = |id, links: Names| (id, links, Flags::default());
    let records: [(u64, Names, Flags); 9] = [
        dir(10, b"a"),
        dir(11, b"b"),
        // Its refused first link does not make the next one a further link.
        file(30, vec![(ROOT, b".."), (11, b"later")]),
        file(30, vec![(10, b"earliest"), (ROOT, b"")]),
        file(30, vec![(ROOT, b"a/b")]),
        // Below a name that sorts first, and listed twice.
        dir(12, b"0"),
        dir(12, b"1"),
        file(31, vec![(12, b"below"), (ROOT, b".")]),
        file(31, vec![(10, b"beside")]),
    ];
    let mut reversed = records.clone();
    reversed[2..5].reverse();
    reversed[7..].reverse();

    for records in [records, reversed] {
        let mut builder = TreeBuilder::new(ROOT, b"C:");
        for (id, links, flags) in &records {
            add(&mut builder, *id, links, 8, *flags);
        }
        let tree = builder.finish();
        assert_eq!(tree.skipped(), 4);
        for (file_id, primary) in [(30, &b"earliest"[..]), (31, b"below")] {
            let names = tree.nodes_of(file_id);
            assert_eq!(names.len(), 2);
            let counted: Vec<&[u8]> = names
                .iter()
                .filter(|&&n| !tree.flags(n).contains(Flags::EXTRA_NAME))
                .map(|&n| tree.name(n))
                .collect();
            assert_eq!(counted, [primary]);
        }
        let (loaded, _) = load_bytes(&bytes_of(&tree, &meta())).unwrap();
        assert_eq!(seen(&loaded), seen(&tree));
        assert_eq!(loaded.skipped(), 4);
    }
}

#[test]
fn an_orphans_name_of_the_wrong_length_is_refused_before_it_is_read() {
    let bytes = bytes_of(&sample(), &meta());
    let mut forged = bytes.clone();
    let name_len = field(&bytes, saved_index(b"<orphans>"), 36);
    put(&mut forged, name_len, 1_000_000_000);
    assert_refused_within(&forged[..layout(&bytes).by_file_id], "orphans name length");
}

#[test]
fn a_saved_scan_loads_with_its_length() {
    // The second is the smallest there can be: one node without a name.
    for tree in [sample(), TreeBuilder::new(ROOT, b"").finish()] {
        let bytes = bytes_of(&tree, &meta());
        let (loaded, _) = load_sized(&mut &bytes[..], bytes.len() as u64).unwrap();
        assert_eq!(seen(&loaded), seen(&tree));
    }
}

#[test]
fn a_node_count_the_length_cannot_hold_is_refused_at_once() {
    let mut bytes = bytes_of(&sample(), &meta());
    let length = bytes.len() as u64;
    let at = counts(&bytes);
    // Every node takes its own bytes and four in the order by file id.
    put(&mut bytes, at, (length / 46 + 1) as u32);
    let header = &bytes[..layout(&bytes).nodes];
    assert_corrupt(load_sized(&mut Then(header), length), "node count");
}

#[test]
fn names_the_length_cannot_hold_are_refused_before_they_are_read() {
    let mut bytes = bytes_of(&sample(), &meta());
    let length = bytes.len() as u64;
    let (names, _) = name_of(&bytes, 0);
    let name_len = field(&bytes, 1, 36);
    put(&mut bytes, name_len, u32::MAX - 1);
    assert_corrupt(load_sized(&mut Then(&bytes[..names]), length), "names");
}

#[test]
fn valid_crc_with_an_undefined_flag_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let at = field(&bytes, saved_index(b"deep.bin"), 40);
    for bit in 8..16 {
        assert_corrupt(patched(at, &(1u16 << bit).to_le_bytes()), "flag");
    }
}

#[test]
fn valid_crc_with_a_file_that_is_also_a_directory_is_corrupt() {
    let bytes = bytes_of(&sample(), &meta());
    let directory = Flags::HIDDEN | Flags::DIRECTORY;
    let first = field(&bytes, saved_index(b"first"), 40);
    assert_corrupt(patched(first, &directory.0.to_le_bytes()), "primary only");
    let second = field(&bytes, saved_index(b"second\xff"), 40);
    let extra = directory | Flags::EXTRA_NAME;
    assert_corrupt(patched(second, &extra.0.to_le_bytes()), "extra only");
}

#[test]
fn valid_crc_with_a_further_name_of_the_root_is_corrupt() {
    let mut builder = TreeBuilder::new(ROOT, b"root");
    let names: [(u64, &[u8]); 2] = [(ROOT, b"a"), (ROOT, b"b")];
    add(&mut builder, 10, &names, 5, Flags::default());
    let tree = builder.finish();
    let extra = seen(&tree)
        .iter()
        .position(|node| node.flags.contains(Flags::EXTRA_NAME))
        .unwrap();
    let mut bytes = bytes_of(&tree, &meta());
    let file_id = field(&bytes, extra, 0);
    bytes[file_id..file_id + 8].copy_from_slice(&ROOT.to_le_bytes());
    // The order by file id follows the change.
    let order = layout(&bytes).by_file_id;
    for (i, node) in [0, extra, 3 - extra].into_iter().enumerate() {
        put(&mut bytes, order + 4 * i, node as u32);
    }
    seal(&mut bytes);
    assert_corrupt(load_bytes(&bytes), "root id");
}

#[test]
fn a_saved_scan_loaded_twice_gives_two_trees() {
    let tree = TreeBuilder::new(1, b"root").finish();
    let saved = bytes_of(&tree, &meta());

    let [first, second] = [(), ()].map(|()| load_bytes(&saved).unwrap().0);

    assert_ne!(first.number(), second.number());
    assert_ne!(first.number(), tree.number());
}
