use std::time::Instant;

use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::tree::{NodeId, Tree, TreeBuilder};

use super::PlaceKind::*;
use super::*;

const ROOT: NodeId = NodeId(0);
/// File ids are the node index plus this, so that a parent is easy to name.
const FIRST_ID: u64 = 100;
const ALL_KINDS: [PlaceKind; 8] = [
    Locked,
    RootOnly,
    Program,
    OtherProfile,
    OwnData,
    Synced,
    FreeInside,
    Free,
];
const SUBTREE_BLOCKS: [PlaceKind; 4] = [Locked, Program, OtherProfile, OwnData];

struct Disk {
    builder: TreeBuilder,
    nodes: u32,
}

impl Disk {
    fn new() -> Self {
        Self {
            builder: TreeBuilder::new(FIRST_ID, b"root"),
            nodes: 1,
        }
    }

    fn add(&mut self, parent_id: u64, flags: Flags) -> NodeId {
        let node = NodeId(self.nodes);
        self.nodes += 1;
        let name = node.0.to_string();
        self.builder.add(&Record {
            file_id: FIRST_ID + u64::from(node.0),
            links: &[Link {
                parent_id,
                name: name.as_bytes(),
            }],
            logical: 1,
            allocated: 1,
            modified: 0,
            flags,
        });
        node
    }

    fn dir(&mut self, parent: NodeId) -> NodeId {
        self.add(FIRST_ID + u64::from(parent.0), Flags::DIRECTORY)
    }

    fn file(&mut self, parent: NodeId) -> NodeId {
        self.add(FIRST_ID + u64::from(parent.0), Flags::default())
    }

    /// A file whose folder the scan never saw.
    fn lost_file(&mut self) -> NodeId {
        self.add(1, Flags::default())
    }

    fn finish(self) -> Tree {
        self.builder.finish()
    }
}

/// `top/middle/bottom/leaf`, and a file beside `top` and beside `middle`.
struct Chain {
    tree: Tree,
    top: NodeId,
    middle: NodeId,
    bottom: NodeId,
    leaf: NodeId,
    beside_top: NodeId,
    beside_middle: NodeId,
}

fn chain() -> Chain {
    let mut disk = Disk::new();
    let top = disk.dir(ROOT);
    let middle = disk.dir(top);
    let bottom = disk.dir(middle);
    let leaf = disk.file(bottom);
    let beside_top = disk.file(ROOT);
    let beside_middle = disk.file(top);
    Chain {
        tree: disk.finish(),
        top,
        middle,
        bottom,
        leaf,
        beside_top,
        beside_middle,
    }
}

fn place(node: NodeId, kind: PlaceKind) -> Place {
    Place { node, kind }
}

fn guard<'t>(tree: &'t Tree, places: &[Place]) -> Guard<'t> {
    Guard::new(tree, places).expect("every place is in the tree")
}

fn protected(node: NodeId, kind: PlaceKind) -> Verdict {
    Verdict::Refused(Refusal::Protected(place(node, kind)))
}

fn holds(node: NodeId, kind: PlaceKind) -> Verdict {
    Verdict::Refused(Refusal::Holds(place(node, kind)))
}

#[test]
fn with_no_places_everything_but_the_root_is_allowed() {
    let c = chain();
    let guard = guard(&c.tree, &[]);
    assert_eq!(guard.verdict(ROOT), Verdict::Refused(Refusal::Root));
    for node in [c.top, c.middle, c.bottom, c.leaf, c.beside_top] {
        assert_eq!(guard.verdict(node), Verdict::Allowed);
    }
}

#[test]
fn a_blocking_place_refuses_itself_its_content_and_its_ancestors() {
    let c = chain();
    for kind in SUBTREE_BLOCKS {
        let guard = guard(&c.tree, &[place(c.middle, kind)]);
        assert_eq!(guard.verdict(c.top), holds(c.middle, kind));
        for node in [c.middle, c.bottom, c.leaf] {
            assert_eq!(guard.verdict(node), protected(c.middle, kind));
        }
        assert_eq!(guard.verdict(c.beside_top), Verdict::Allowed);
        assert_eq!(guard.verdict(c.beside_middle), Verdict::Allowed);
        assert_eq!(guard.verdict(ROOT), Verdict::Refused(Refusal::Root));
    }
}

#[test]
fn root_only_refuses_the_folder_and_its_ancestors_but_not_its_content() {
    let c = chain();
    let guard = guard(&c.tree, &[place(c.middle, RootOnly)]);
    assert_eq!(guard.verdict(c.top), holds(c.middle, RootOnly));
    assert_eq!(guard.verdict(c.middle), protected(c.middle, RootOnly));
    assert_eq!(guard.verdict(c.bottom), Verdict::Allowed);
    assert_eq!(guard.verdict(c.leaf), Verdict::Allowed);
}

#[test]
fn the_content_of_root_only_keeps_what_comes_from_above() {
    let c = chain();
    let places = [place(c.top, Locked), place(c.middle, RootOnly)];
    let guard = guard(&c.tree, &places);
    assert_eq!(guard.verdict(c.middle), protected(c.top, Locked));
    assert_eq!(guard.verdict(c.bottom), protected(c.top, Locked));
}

#[test]
fn a_synced_place_warns_on_itself_its_content_and_its_ancestors() {
    let c = chain();
    let guard = guard(&c.tree, &[place(c.middle, Synced)]);
    let inside = Verdict::Warned(Warning::InSynced(c.middle));
    assert_eq!(
        guard.verdict(c.top),
        Verdict::Warned(Warning::HoldsSynced(c.middle))
    );
    for node in [c.middle, c.bottom, c.leaf] {
        assert_eq!(guard.verdict(node), inside);
    }
    assert_eq!(guard.verdict(c.beside_middle), Verdict::Allowed);
}

#[test]
fn free_inside_frees_the_content_but_not_the_folder_or_its_ancestors() {
    let c = chain();
    let guard = guard(&c.tree, &[place(c.middle, FreeInside)]);
    assert_eq!(guard.verdict(c.top), holds(c.middle, FreeInside));
    assert_eq!(guard.verdict(c.middle), protected(c.middle, FreeInside));
    assert_eq!(guard.verdict(c.bottom), Verdict::Allowed);
}

#[test]
fn free_frees_the_folder_and_its_content() {
    let c = chain();
    for kind in [Locked, Program] {
        let places = [place(c.top, kind), place(c.middle, Free)];
        let guard = guard(&c.tree, &places);
        assert_eq!(guard.verdict(c.top), protected(c.top, kind));
        assert_eq!(guard.verdict(c.beside_middle), protected(c.top, kind));
        for node in [c.middle, c.bottom, c.leaf] {
            assert_eq!(guard.verdict(node), Verdict::Allowed);
        }
    }
}

#[test]
fn a_free_place_is_not_held_by_its_ancestors() {
    let c = chain();
    let guard = guard(&c.tree, &[place(c.middle, Free)]);
    assert_eq!(guard.verdict(c.top), Verdict::Allowed);
}

#[test]
fn a_folder_free_inside_a_lock_frees_only_its_content() {
    let c = chain();
    let places = [place(c.top, Locked), place(c.middle, FreeInside)];
    let guard = guard(&c.tree, &places);
    assert_eq!(guard.verdict(c.middle), protected(c.middle, FreeInside));
    assert_eq!(guard.verdict(c.bottom), Verdict::Allowed);
}

#[test]
fn exceptions_never_free_another_profile_own_data_or_a_synced_folder() {
    let c = chain();
    for exception in [Free, FreeInside] {
        for kind in [OtherProfile, OwnData] {
            let places = [place(c.top, kind), place(c.middle, exception)];
            let guard = guard(&c.tree, &places);
            for node in [c.middle, c.bottom, c.leaf] {
                assert_eq!(guard.verdict(node), protected(c.top, kind));
            }
        }
        let places = [place(c.top, Synced), place(c.middle, exception)];
        let guard = guard(&c.tree, &places);
        assert_eq!(
            guard.verdict(c.bottom),
            Verdict::Warned(Warning::InSynced(c.top))
        );
    }
}

#[test]
fn an_exception_clears_every_lock_and_program_above_it() {
    let c = chain();
    let places = [
        place(ROOT, Locked),
        place(c.top, Program),
        place(c.middle, Locked),
        place(c.bottom, Free),
    ];
    let guard = guard(&c.tree, &places);
    assert_eq!(guard.verdict(c.bottom), Verdict::Allowed);
    assert_eq!(guard.verdict(c.leaf), Verdict::Allowed);
}

#[test]
fn a_protection_inside_an_exception_protects_again() {
    let c = chain();
    let places = [
        place(c.top, Locked),
        place(c.middle, Free),
        place(c.bottom, Program),
    ];
    let guard = guard(&c.tree, &places);
    assert_eq!(guard.verdict(c.middle), holds(c.bottom, Program));
    assert_eq!(guard.verdict(c.bottom), protected(c.bottom, Program));
    assert_eq!(guard.verdict(c.leaf), protected(c.bottom, Program));
}

#[test]
fn on_the_same_node_the_protection_wins_over_the_exception() {
    let c = chain();
    for exception in [Free, FreeInside] {
        for kind in SUBTREE_BLOCKS {
            for places in [
                [place(c.middle, kind), place(c.middle, exception)],
                [place(c.middle, exception), place(c.middle, kind)],
            ] {
                let guard = guard(&c.tree, &places);
                assert_eq!(guard.verdict(c.middle), protected(c.middle, kind));
                assert_eq!(guard.verdict(c.leaf), protected(c.middle, kind));
            }
        }
    }
}

#[test]
fn several_reasons_are_reported_in_a_fixed_order() {
    let c = chain();
    let order = [OwnData, Locked, OtherProfile, Program, RootOnly, FreeInside];
    for (strongest, &kind) in order.iter().enumerate() {
        // Every kind from this one on, the weakest listed first.
        let places: Vec<Place> = order[strongest..]
            .iter()
            .rev()
            .map(|&kind| place(c.middle, kind))
            .collect();
        let guard = guard(&c.tree, &places);
        assert_eq!(guard.verdict(c.middle), protected(c.middle, kind));
        assert_eq!(guard.verdict(c.top), holds(c.middle, kind));
    }
}

#[test]
fn the_nearest_marker_of_a_kind_is_the_one_named() {
    let c = chain();
    let places = [place(c.middle, Locked), place(c.top, Locked)];
    let guard = guard(&c.tree, &places);
    assert_eq!(guard.verdict(c.leaf), protected(c.middle, Locked));
    assert_eq!(guard.verdict(c.beside_middle), protected(c.top, Locked));
}

#[test]
fn a_folder_holding_places_of_equal_strength_names_the_first_listed() {
    let mut disk = Disk::new();
    let folder = disk.dir(ROOT);
    let one = disk.dir(folder);
    let two = disk.dir(folder);
    let tree = disk.finish();
    for (first, second) in [(one, two), (two, one)] {
        let places = [place(first, Locked), place(second, Locked)];
        assert_eq!(guard(&tree, &places).verdict(folder), holds(first, Locked));
        let places = [place(first, Synced), place(second, Synced)];
        assert_eq!(
            guard(&tree, &places).verdict(folder),
            Verdict::Warned(Warning::HoldsSynced(first))
        );
    }
}

#[test]
fn a_refusal_comes_before_a_warning() {
    let c = chain();
    let places = [place(c.top, Synced), place(c.bottom, Locked)];
    let guard = guard(&c.tree, &places);
    assert_eq!(guard.verdict(c.middle), holds(c.bottom, Locked));
    assert_eq!(guard.verdict(c.leaf), protected(c.bottom, Locked));
}

#[test]
fn a_place_on_the_root_applies_to_all_the_content() {
    let c = chain();
    for kind in SUBTREE_BLOCKS {
        let guard = guard(&c.tree, &[place(ROOT, kind)]);
        assert_eq!(guard.verdict(c.leaf), protected(ROOT, kind));
        assert_eq!(guard.verdict(c.beside_top), protected(ROOT, kind));
        assert_eq!(guard.verdict(ROOT), Verdict::Refused(Refusal::Root));
    }
}

#[test]
fn what_has_no_position_is_refused() {
    let mut disk = Disk::new();
    let lost = disk.lost_file();
    let tree = disk.finish();
    let orphans = tree.orphans().expect("the file has no folder");
    for places in [vec![], vec![place(lost, Free)]] {
        let guard = guard(&tree, &places);
        for node in [orphans, lost] {
            assert_eq!(guard.verdict(node), Verdict::Refused(Refusal::Unplaced));
        }
    }
}

#[test]
fn a_node_that_is_not_in_the_tree_is_refused() {
    let c = chain();
    let guard = guard(&c.tree, &[]);
    for node in [NodeId(c.tree.id_limit() as u32), NodeId(u32::MAX)] {
        assert_eq!(guard.verdict(node), Verdict::Refused(Refusal::NotInTree));
    }
}

#[test]
fn a_place_that_is_not_in_the_tree_is_an_error() {
    let c = chain();
    let missing = place(NodeId(u32::MAX), Locked);
    let result = Guard::new(&c.tree, &[place(c.top, Free), missing]);
    let error = result.err().expect("the place is not in the tree");
    assert_eq!(error, UnknownPlace(missing));
    assert!(error.to_string().contains("not in the tree"));
}

#[test]
fn a_link_is_judged_where_it_is() {
    let mut disk = Disk::new();
    let system = disk.dir(ROOT);
    let link = disk.add(FIRST_ID, Flags::LINK | Flags::DIRECTORY);
    let tree = disk.finish();
    let guard = guard(&tree, &[place(system, Locked)]);
    assert_eq!(guard.verdict(link), Verdict::Allowed);
}

/// What [`Guard`] should answer, worked out the slow and plain way.
fn naive(tree: &Tree, places: &[Place], node: NodeId) -> Verdict {
    if !tree.contains(node) {
        return Verdict::Refused(Refusal::NotInTree);
    }
    if node == tree.root() {
        return Verdict::Refused(Refusal::Root);
    }
    if tree.is_unplaced(node) {
        return Verdict::Refused(Refusal::Unplaced);
    }
    let on = |node, kind| places.contains(&place(node, kind));
    let mut down = vec![node];
    while let Some(parent) = tree.parent(down[down.len() - 1]) {
        down.push(parent);
    }
    let (mut own_data, mut locked, mut profile, mut program, mut synced) =
        (None, None, None, None, None);
    for &at in down.iter().rev() {
        if on(at, Free) || on(at, FreeInside) {
            locked = None;
            program = None;
        }
        let here = |kind| on(at, kind).then_some(at);
        own_data = here(OwnData).or(own_data);
        locked = here(Locked).or(locked);
        profile = here(OtherProfile).or(profile);
        program = here(Program).or(program);
        synced = here(Synced).or(synced);
    }
    for (found, kind) in [
        (own_data, OwnData),
        (locked, Locked),
        (profile, OtherProfile),
        (program, Program),
    ] {
        if let Some(at) = found {
            return protected(at, kind);
        }
    }
    for kind in [RootOnly, FreeInside] {
        if on(node, kind) {
            return protected(node, kind);
        }
    }
    let below = |inner: NodeId| {
        let mut up = tree.parent(inner);
        while up.is_some_and(|at| at != node) {
            up = up.and_then(|at| tree.parent(at));
        }
        up.is_some()
    };
    for kind in [OwnData, Locked, OtherProfile, Program, RootOnly, FreeInside] {
        if let Some(found) = places.iter().find(|p| p.kind == kind && below(p.node)) {
            return Verdict::Refused(Refusal::Holds(*found));
        }
    }
    if let Some(at) = synced {
        return Verdict::Warned(Warning::InSynced(at));
    }
    match places.iter().find(|p| p.kind == Synced && below(p.node)) {
        Some(found) => Verdict::Warned(Warning::HoldsSynced(found.node)),
        None => Verdict::Allowed,
    }
}

/// Small deterministic generator, so that a failure can be repeated.
struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((self.0 >> 32) % u64::from(limit)) as u32
    }
}

fn class(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::Allowed => 0,
        Verdict::Warned(_) => 1,
        Verdict::Refused(_) => 2,
    }
}

#[test]
fn random_trees_agree_with_the_plain_reference() {
    let mut dice = Dice(1);
    for round in 0..3000 {
        let mut disk = Disk::new();
        let mut folders = vec![ROOT];
        for _ in 0..2 + dice.below(20) {
            // Recent folders are favored, to get some depth.
            let recent = folders.len().saturating_sub(3);
            let parent = if dice.below(2) == 0 {
                folders[recent + dice.below((folders.len() - recent) as u32) as usize]
            } else {
                folders[dice.below(folders.len() as u32) as usize]
            };
            match dice.below(8) {
                0 => {
                    disk.lost_file();
                }
                1 | 2 => {
                    disk.file(parent);
                }
                _ => folders.push(disk.dir(parent)),
            }
        }
        let tree = disk.finish();
        let nodes = tree.id_limit() as u32;
        let mut places: Vec<Place> = (0..dice.below(9))
            .map(|_| {
                let kind = ALL_KINDS[dice.below(8) as usize];
                place(NodeId(dice.below(nodes)), kind)
            })
            .collect();
        let forward = guard(&tree, &places);
        for node in (0..=nodes).map(NodeId) {
            assert_eq!(
                forward.verdict(node),
                naive(&tree, &places, node),
                "round {round}, {node:?}, {places:?}"
            );
        }
        let mut reversed = places.clone();
        reversed.reverse();
        let half = places.len() / 2;
        places.rotate_left(half);
        for other in [reversed, places] {
            let other = guard(&tree, &other);
            for node in (0..nodes).map(NodeId) {
                assert_eq!(class(other.verdict(node)), class(forward.verdict(node)));
            }
        }
    }
}

const MILLION: u32 = 1_000_000;

#[test]
fn a_million_folders_deep_with_many_places_takes_linear_time() {
    let mut disk = Disk::new();
    let mut deepest = ROOT;
    for _ in 0..MILLION {
        deepest = disk.dir(deepest);
    }
    let tree = disk.finish();
    // Deepest first is the worst order for marking the ancestors.
    let places: Vec<Place> = (1..=MILLION)
        .rev()
        .map(|n| place(NodeId(n), ALL_KINDS[n as usize % 8]))
        .collect();
    let start = Instant::now();
    let guard = guard(&tree, &places);
    for node in (0..=MILLION).map(NodeId) {
        let verdict = guard.verdict(node);
        assert!(node == deepest || class(verdict) == 2);
    }
    assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
}

#[test]
fn a_million_entries_wide_with_many_places_takes_linear_time() {
    let mut disk = Disk::new();
    let folder = disk.dir(ROOT);
    let first = disk.nodes;
    for _ in 0..MILLION {
        disk.file(folder);
    }
    let tree = disk.finish();
    let places: Vec<Place> = (first..first + MILLION)
        .step_by(5)
        .map(|n| place(NodeId(n), ALL_KINDS[n as usize / 5 % 8]))
        .chain((0..100_000).map(|_| place(folder, Synced)))
        .collect();
    let start = Instant::now();
    let guard = guard(&tree, &places);
    for node in (first..first + MILLION).map(NodeId) {
        std::hint::black_box(guard.verdict(node));
    }
    assert!(class(guard.verdict(folder)) == 2);
    assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
}
