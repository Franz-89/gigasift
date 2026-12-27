use std::time::Instant;

use unhoard_core::change::{Change, OwnedLink, OwnedRecord};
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
        self.add_as(FIRST_ID + u64::from(self.nodes), parent_id, flags)
    }

    fn add_as(&mut self, file_id: u64, parent_id: u64, flags: Flags) -> NodeId {
        let node = NodeId(self.nodes);
        self.nodes += 1;
        let name = node.0.to_string();
        self.builder.add(&Record {
            file_id,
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

    /// The same folder listed again, as when it moves during the scan.
    fn twin(&mut self, of: NodeId, parent: NodeId) -> NodeId {
        let file_id = FIRST_ID + u64::from(of.0);
        let parent_id = FIRST_ID + u64::from(parent.0);
        self.add_as(file_id, parent_id, Flags::DIRECTORY)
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
    let guard = guard(&tree, &[]);
    for node in [orphans, lost] {
        assert_eq!(guard.verdict(node), Verdict::Refused(Refusal::Unplaced));
    }
}

#[test]
fn a_place_with_no_position_is_an_error() {
    let mut disk = Disk::new();
    let folder = disk.dir(ROOT);
    let lost = disk.lost_file();
    let tree = disk.finish();
    let orphans = tree.orphans().expect("the file has no folder");
    for kind in ALL_KINDS {
        for node in [orphans, lost] {
            let unplaced = place(node, kind);
            let result = Guard::new(&tree, &[place(folder, Locked), unplaced]);
            assert_eq!(result.err(), Some(UnknownPlace(unplaced)));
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
    assert!(error.to_string().contains("no known position"));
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

#[test]
fn free_and_free_inside_on_one_folder_leave_the_folder_refused() {
    let c = chain();
    for places in [
        [place(c.middle, Free), place(c.middle, FreeInside)],
        [place(c.middle, FreeInside), place(c.middle, Free)],
    ] {
        let guard = guard(&c.tree, &places);
        assert_eq!(guard.verdict(c.middle), protected(c.middle, FreeInside));
        assert_eq!(guard.verdict(c.top), holds(c.middle, FreeInside));
        assert_eq!(guard.verdict(c.leaf), Verdict::Allowed);
    }
}

const TWICE: Verdict = Verdict::Refused(Refusal::ListedTwice);

/// `before/folder/{inner/leaf}` and `after/twin`, the twin being `folder` again.
struct Twins {
    tree: Tree,
    before: NodeId,
    folder: NodeId,
    inner: NodeId,
    leaf: NodeId,
    after: NodeId,
    twin: NodeId,
}

fn twins() -> Twins {
    let mut disk = Disk::new();
    let before = disk.dir(ROOT);
    let folder = disk.dir(before);
    let inner = disk.dir(folder);
    let leaf = disk.file(inner);
    let after = disk.dir(ROOT);
    let twin = disk.twin(folder, after);
    let tree = disk.finish();
    assert!(
        tree.flags(twin)
            .contains(Flags::DIRECTORY | Flags::EXTRA_NAME)
    );
    Twins {
        tree,
        before,
        folder,
        inner,
        leaf,
        after,
        twin,
    }
}

#[test]
fn a_folder_listed_twice_keeps_its_names_its_content_and_the_folders_around_it() {
    let t = twins();
    let guard = guard(&t.tree, &[]);
    for node in [t.before, t.folder, t.inner, t.leaf, t.after, t.twin] {
        assert_eq!(guard.verdict(node), TWICE);
    }
}

#[test]
fn a_protection_around_the_second_name_leaves_the_content_of_the_first_refused() {
    let t = twins();
    for kind in SUBTREE_BLOCKS.into_iter().chain([Synced]) {
        let guard = guard(&t.tree, &[place(t.after, kind)]);
        for node in [t.folder, t.inner, t.leaf] {
            assert_eq!(guard.verdict(node), TWICE, "{kind:?}");
        }
    }
}

#[test]
fn own_data_inside_a_folder_listed_twice_keeps_both_names() {
    let t = twins();
    let guard = guard(&t.tree, &[place(t.inner, OwnData)]);
    for node in [t.before, t.folder] {
        assert_eq!(guard.verdict(node), holds(t.inner, OwnData));
    }
    for node in [t.after, t.twin] {
        assert_eq!(guard.verdict(node), TWICE);
    }
    assert_eq!(guard.verdict(t.leaf), protected(t.inner, OwnData));
}

#[test]
fn a_lock_on_either_name_of_a_folder_locks_its_content() {
    let t = twins();
    for on in [t.folder, t.twin] {
        let guard = guard(&t.tree, &[place(on, Locked)]);
        assert_eq!(guard.verdict(t.folder), protected(t.folder, Locked));
        assert_eq!(guard.verdict(t.twin), protected(t.twin, Locked));
        assert_eq!(guard.verdict(t.leaf), protected(t.folder, Locked));
        assert_eq!(guard.verdict(t.before), holds(t.folder, Locked));
        assert_eq!(guard.verdict(t.after), holds(t.twin, Locked));
    }
}

#[test]
fn an_exception_stays_on_the_name_it_was_set_on() {
    let t = twins();
    let places = [place(ROOT, Locked), place(t.twin, Free)];
    let guard = guard(&t.tree, &places);
    assert_eq!(guard.verdict(t.leaf), protected(ROOT, Locked));
}

#[test]
fn listed_twice_comes_before_a_warning() {
    let t = twins();
    let guard = guard(&t.tree, &[place(t.twin, Synced)]);
    for node in [t.before, t.folder, t.leaf, t.after, t.twin] {
        assert_eq!(guard.verdict(node), TWICE);
    }
}

#[test]
fn further_names_of_files_and_links_are_not_folders_listed_twice() {
    let mut disk = Disk::new();
    let folder = disk.dir(ROOT);
    let file = disk.file(folder);
    let parent_id = FIRST_ID + u64::from(folder.0);
    let other_file = disk.add_as(FIRST_ID + u64::from(file.0), parent_id, Flags::default());
    let link = disk.add(parent_id, Flags::DIRECTORY | Flags::LINK);
    let file_id = FIRST_ID + u64::from(link.0);
    let other_link = disk.add_as(file_id, parent_id, Flags::DIRECTORY | Flags::LINK);
    let tree = disk.finish();
    let guard = guard(&tree, &[place(file, Locked)]);
    assert_eq!(guard.verdict(other_file), Verdict::Allowed);
    assert_eq!(guard.verdict(link), Verdict::Allowed);
    assert_eq!(guard.verdict(other_link), Verdict::Allowed);
}

fn set(node: u32, parent: NodeId, flags: Flags) -> Change {
    Change::Set(OwnedRecord {
        file_id: FIRST_ID + u64::from(node),
        links: vec![OwnedLink {
            parent_id: FIRST_ID + u64::from(parent.0),
            name: format!("changed {node}").into_bytes(),
        }],
        logical: 1,
        allocated: 1,
        modified: 0,
        flags,
    })
}

fn remove(node: NodeId) -> Change {
    let file_id = FIRST_ID + u64::from(node.0);
    Change::Remove { file_id }
}

#[test]
fn a_removed_node_is_not_in_the_tree() {
    let mut c = chain();
    c.tree.apply(&[remove(c.beside_top)]);
    let gone = place(c.beside_top, Locked);
    assert_eq!(Guard::new(&c.tree, &[gone]).err(), Some(UnknownPlace(gone)));
    let guard = guard(&c.tree, &[]);
    assert_eq!(
        guard.verdict(c.beside_top),
        Verdict::Refused(Refusal::NotInTree)
    );
}

#[test]
fn a_reused_slot_is_judged_as_the_new_node() {
    let mut c = chain();
    c.tree.apply(&[remove(c.beside_top)]);
    c.tree.apply(&[set(50, c.middle, Flags::default())]);
    let new = c.tree.nodes_of(FIRST_ID + 50);
    assert_eq!(
        new,
        [c.beside_top],
        "the slot was expected to be used again"
    );
    let guard = guard(&c.tree, &[place(c.middle, Locked)]);
    assert_eq!(guard.verdict(c.beside_top), protected(c.middle, Locked));
}

/// What [`Guard`] should answer, worked out the slow and plain way.
struct Naive<'a> {
    tree: &'a Tree,
    places: &'a [Place],
}

impl Naive<'_> {
    fn all(&self) -> impl Iterator<Item = NodeId> + '_ {
        let ids = (0..self.tree.id_limit() as u32).map(NodeId);
        ids.filter(|&node| self.tree.contains(node))
    }

    fn folder(&self, node: NodeId) -> bool {
        let flags = self.tree.flags(node);
        flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK)
    }

    /// The other names of a folder listed twice; nothing for any other node.
    fn twins(&self, node: NodeId) -> Vec<NodeId> {
        if !self.folder(node) {
            return Vec::new();
        }
        let id = self.tree.file_id(node);
        let names: Vec<NodeId> = self
            .all()
            .filter(|&n| self.folder(n) && self.tree.file_id(n) == id)
            .collect();
        let twice = names
            .iter()
            .any(|&n| self.tree.flags(n).contains(Flags::EXTRA_NAME));
        if twice { names } else { Vec::new() }
    }

    /// Where a place takes effect, its own node first.
    fn spread(&self, set: &Place) -> Vec<NodeId> {
        let mut nodes = vec![set.node];
        if !matches!(set.kind, Free | FreeInside) {
            nodes.extend(self.twins(set.node));
        }
        nodes
    }

    fn below(&self, inner: NodeId, outer: NodeId) -> bool {
        let mut up = self.tree.parent(inner);
        while up.is_some_and(|at| at != outer) {
            up = up.and_then(|at| self.tree.parent(at));
        }
        up.is_some()
    }

    fn unknown(&self) -> Option<Place> {
        let places = self.places.iter();
        let mut missing = places.clone().filter(|p| !self.tree.contains(p.node));
        let mut unplaced =
            places.filter(|p| self.tree.contains(p.node) && self.tree.is_unplaced(p.node));
        missing.next().or_else(|| unplaced.next()).copied()
    }

    fn verdict(&self, node: NodeId) -> Verdict {
        let tree = self.tree;
        if !tree.contains(node) {
            return Verdict::Refused(Refusal::NotInTree);
        }
        if node == tree.root() {
            return Verdict::Refused(Refusal::Root);
        }
        if tree.is_unplaced(node) {
            return Verdict::Refused(Refusal::Unplaced);
        }
        let on = |node, kind| {
            let mut set = self.places.iter().filter(|p| p.kind == kind);
            set.any(|p| self.spread(p).contains(&node))
        };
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
        let inside = |kind| {
            let mut set = self.places.iter().filter(move |p| p.kind == kind);
            set.find_map(|p| {
                let nodes = self.spread(p).into_iter();
                nodes.into_iter().find(|&n| self.below(n, node))
            })
        };
        for kind in [OwnData, Locked, OtherProfile, Program, RootOnly, FreeInside] {
            if let Some(at) = inside(kind) {
                return holds(at, kind);
            }
        }
        let mut twins = self.all().filter(|&n| !self.twins(n).is_empty());
        if twins.any(|n| n == node || self.below(n, node) || self.below(node, n)) {
            return TWICE;
        }
        if let Some(at) = synced {
            return Verdict::Warned(Warning::InSynced(at));
        }
        match inside(Synced) {
            Some(at) => Verdict::Warned(Warning::HoldsSynced(at)),
            None => Verdict::Allowed,
        }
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

/// Moves, adds, lists twice and removes some entries.
fn random_changes(dice: &mut Dice, tree: &mut Tree) {
    let ids = tree.id_limit() as u32 + 4;
    let changes: Vec<Change> = (0..1 + dice.below(6))
        .map(|_| {
            // Never the root, which changes do not move.
            let file_id = FIRST_ID + u64::from(1 + dice.below(ids));
            if dice.below(4) == 0 {
                return Change::Remove { file_id };
            }
            let flags = match dice.below(6) {
                0 => Flags::default(),
                1 => Flags::DIRECTORY | Flags::LINK,
                _ => Flags::DIRECTORY,
            };
            let links = (0..1 + dice.below(5) / 4)
                .map(|i| OwnedLink {
                    parent_id: FIRST_ID + u64::from(dice.below(ids)),
                    name: format!("{file_id} {i}").into_bytes(),
                })
                .collect();
            Change::Set(OwnedRecord {
                file_id,
                links,
                logical: 1,
                allocated: 1,
                modified: 0,
                flags,
            })
        })
        .collect();
    tree.apply(&changes);
}

fn random_tree(dice: &mut Dice) -> Tree {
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
        match dice.below(9) {
            0 => {
                disk.lost_file();
            }
            1 | 2 => {
                disk.file(parent);
            }
            3 if folders.len() > 1 => {
                let of = folders[1 + dice.below(folders.len() as u32 - 1) as usize];
                disk.twin(of, parent);
            }
            _ => folders.push(disk.dir(parent)),
        }
    }
    let mut tree = disk.finish();
    for _ in 0..dice.below(3) {
        random_changes(dice, &mut tree);
    }
    tree
}

#[test]
fn random_trees_agree_with_the_plain_reference() {
    let mut dice = Dice(1);
    let mut judged = 0;
    for round in 0..6000 {
        let tree = random_tree(&mut dice);
        let nodes = tree.id_limit() as u32;
        let mut places: Vec<Place> = (0..dice.below(9))
            .map(|_| {
                let kind = ALL_KINDS[dice.below(8) as usize];
                place(NodeId(dice.below(nodes)), kind)
            })
            .collect();
        let naive = Naive {
            tree: &tree,
            places: &places,
        };
        if let Some(unknown) = naive.unknown() {
            let result = Guard::new(&tree, &places);
            assert_eq!(result.err(), Some(UnknownPlace(unknown)), "round {round}");
            // The rest of the round goes on with the places that have a position.
            places.retain(|p| tree.contains(p.node) && !tree.is_unplaced(p.node));
        }
        judged += 1;
        let naive = Naive {
            tree: &tree,
            places: &places,
        };
        let forward = guard(&tree, &places);
        for node in (0..=nodes).map(NodeId) {
            assert_eq!(
                forward.verdict(node),
                naive.verdict(node),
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
    assert_eq!(judged, 6000);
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

#[test]
fn a_million_names_of_one_folder_take_linear_time() {
    let mut disk = Disk::new();
    let folder = disk.dir(ROOT);
    let inner = disk.file(folder);
    let first = disk.nodes;
    for _ in 0..MILLION {
        disk.twin(folder, ROOT);
    }
    let tree = disk.finish();
    let places: Vec<Place> = (first..first + MILLION)
        .step_by(5)
        .map(|n| place(NodeId(n), ALL_KINDS[n as usize / 5 % 8]))
        .collect();
    let start = Instant::now();
    let guard = guard(&tree, &places);
    for node in (first..first + MILLION).map(NodeId) {
        assert!(class(guard.verdict(node)) == 2);
    }
    assert!(class(guard.verdict(inner)) == 2);
    assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
}
