//! What every node inherits from its ancestors and holds below itself, found in
//! one walk down and one up, so that no rule has to climb or search the tree.

use std::collections::HashSet;
use std::ops::Range;

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::pattern::matches;
use crate::projects::project_internals;
use crate::types::{Answer, Facts, PlaceKind};

/// Inherited from the ancestors.
pub(crate) const IGNORED: u32 = 1 << 0;
pub(crate) const UNPLACED: u32 = 1 << 1;
/// The node is, is below or holds a synced folder.
pub(crate) const SYNCED: u32 = 1 << 2;
/// The node is or holds something ignored or a protected place.
pub(crate) const BARRIER: u32 = 1 << 3;
/// The node is or holds a cloud placeholder.
pub(crate) const CLOUD: u32 = 1 << 4;
/// The node is or holds something whose age cannot be proven: an unknown date
/// or a folder not read completely.
pub(crate) const UNKNOWN_AGE: u32 = 1 << 5;
/// The node is a place of any kind.
pub(crate) const PLACE: u32 = 1 << 6;
/// The node is or holds a place with a role other than temporary files.
pub(crate) const OTHER_ROLE: u32 = 1 << 7;
/// The node is or holds something known to be open.
pub(crate) const IN_USE: u32 = 1 << 8;
/// The node is a Profile place.
const PROFILE: u32 = 1 << 9;
/// Inherited: the node is or is below something hidden.
const HIDDEN: u32 = 1 << 10;
/// The node is or holds a folder not read completely.
pub(crate) const UNREAD: u32 = 1 << 11;
/// Inherited, like the two below: the node is or is below a system entry,
pub(crate) const SYSTEM: u32 = 1 << 12;
/// a hidden or application folder of a profile,
pub(crate) const PRIVATE: u32 = 1 << 13;
/// or an installed program.
pub(crate) const PROGRAM: u32 = 1 << 14;
/// The node is or holds a `.git` entry.
pub(crate) const GIT: u32 = 1 << 15;
/// The node is a file with other names.
pub(crate) const LINKED: u32 = 1 << 16;
/// The node is or holds a place of any kind.
pub(crate) const HOLDS_PLACE: u32 = 1 << 17;
/// Inherited: the node is or is below a system, program, application data,
/// temporary, recycle bin or other profile place. No place inside opens it.
pub(crate) const CLOSED: u32 = 1 << 18;
/// Whoever acts would refuse to remove the node. Said of the node alone.
pub(crate) const KEPT: u32 = 1 << 19;
/// The name a zip of the folder would take is taken: none would be made.
pub(crate) const ZIPPED: u32 = 1 << 20;
/// Where no file is the user's to sort out.
pub(crate) const NOT_OWN: u32 = HIDDEN | SYSTEM | PRIVATE | PROGRAM | CLOSED;

#[derive(Clone, Copy, Default)]
pub(crate) struct Mark {
    /// Position in a walk where every folder is followed by its content.
    start: u32,
    /// Nodes in the subtree.
    count: u32,
    /// The closest place, except that another profile wins over all.
    pub(crate) zone: Option<PlaceKind>,
    pub(crate) bits: u32,
    /// Bytes below that deleting would not free: files with other names.
    pub(crate) shared: u64,
}

impl Mark {
    pub(crate) fn span(&self) -> Range<u32> {
        self.start..self.start.saturating_add(self.count)
    }

    pub(crate) fn has(&self, bit: u32) -> bool {
        self.bits & bit != 0
    }
}

pub(crate) fn is_protected(kind: PlaceKind) -> bool {
    use PlaceKind::*;
    matches!(
        kind,
        OtherProfile | Windows | Programs | SharedData | LocalData | RoamingData
    )
}

/// One mark for each node of the tree.
pub(crate) fn marks(tree: &Tree, facts: &Facts<'_>) -> Vec<Mark> {
    let mut marks = vec![Mark::default(); tree.id_limit()];
    apply_places(tree, facts, &mut marks);
    for &id in facts.ignored {
        set(tree, &mut marks, id, IGNORED | BARRIER);
    }
    for &id in facts.kept {
        set(tree, &mut marks, id, KEPT);
    }
    for &id in facts.unreadable {
        set(tree, &mut marks, id, UNKNOWN_AGE | UNREAD);
    }
    for &answer in facts.answers {
        if let Answer::InUse(id, true) = answer {
            set(tree, &mut marks, id, IN_USE);
        }
    }
    let built: HashSet<NodeId> = project_internals(tree).into_iter().collect();
    let order = walk_down(tree, &built, &mut marks);
    walk_up(tree, &order, &mut marks);
    mark_zipped(tree, &order, &mut marks);
    marks
}

/// Names are compared in any spelling, as Windows does. Linear: each folder is listed twice.
fn mark_zipped(tree: &Tree, folders: &[NodeId], marks: &mut [Mark]) {
    let lower = |node| String::from_utf8_lossy(tree.name(node)).to_lowercase();
    for &folder in folders {
        let zips: HashSet<String> = tree
            .children(folder)
            .filter_map(|child| lower(child).strip_suffix(".zip").map(str::to_owned))
            .collect();
        if zips.is_empty() {
            continue;
        }
        for child in tree.children(folder) {
            if tree.flags(child).contains(Flags::DIRECTORY) && zips.contains(&lower(child)) {
                marks[child.0 as usize].bits |= ZIPPED;
            }
        }
    }
}

/// The caller's ids may name no node of this tree.
fn set(tree: &Tree, marks: &mut [Mark], id: NodeId, bits: u32) {
    if tree.contains(id) {
        marks[id.0 as usize].bits |= bits;
    }
}

/// Leaves on each place node the strictest of its kinds.
fn apply_places(tree: &Tree, facts: &Facts<'_>, marks: &mut [Mark]) {
    let rank = |kind: PlaceKind| {
        let other = kind == PlaceKind::OtherProfile;
        (other, is_protected(kind), kind != PlaceKind::Temp)
    };
    for place in facts.places {
        if !tree.contains(place.node) || tree.flags(place.node).contains(Flags::LINK) {
            continue;
        }
        let mark = &mut marks[place.node.0 as usize];
        mark.bits |= PLACE | HOLDS_PLACE;
        // Synced says nothing about what the folder is for.
        if place.kind == PlaceKind::Synced {
            mark.bits |= SYNCED;
            continue;
        }
        if place.kind == PlaceKind::Profile {
            mark.bits |= PROFILE;
        }
        if place.kind != PlaceKind::Temp {
            mark.bits |= OTHER_ROLE;
        }
        if mark.zone.is_none_or(|kind| rank(place.kind) > rank(kind)) {
            mark.zone = Some(place.kind);
        }
        if is_protected(place.kind) {
            mark.bits |= BARRIER;
        }
    }
}

/// Passes on what is inherited and returns the nodes, parents first.
fn walk_down(tree: &Tree, built: &HashSet<NodeId>, marks: &mut [Mark]) -> Vec<NodeId> {
    let mut order = Vec::with_capacity(tree.len());
    let mut stack = vec![tree.root()];
    while let Some(id) = stack.pop() {
        let mut mark = marks[id.0 as usize];
        mark.start = order.len() as u32;
        if let Some(parent) = tree.parent(id) {
            let above = marks[parent.0 as usize];
            mark.bits |= above.bits & (IGNORED | UNPLACED | SYNCED | NOT_OWN);
            mark.bits |= set_apart(tree, id, mark.bits, above.bits, built, marks);
            if above.zone == Some(PlaceKind::OtherProfile) || mark.zone.is_none() {
                mark.zone = above.zone;
            }
        }
        let closes =
            |kind| is_protected(kind) || matches!(kind, PlaceKind::Temp | PlaceKind::RecycleBin);
        if mark.has(PLACE) && mark.zone.is_some_and(closes) {
            mark.bits |= CLOSED;
        }
        if Some(id) == tree.orphans() {
            mark.bits |= UNPLACED;
        }
        marks[id.0 as usize] = mark;
        order.push(id);
        stack.extend(tree.children(id));
    }
    order
}

/// What the node, not the root, starts that is not the user's.
fn set_apart(
    tree: &Tree,
    id: NodeId,
    bits: u32,
    above: u32,
    built: &HashSet<NodeId>,
    marks: &[Mark],
) -> u32 {
    let flags = tree.flags(id);
    let mut apart = 0;
    if flags.contains(Flags::HIDDEN) {
        apart |= HIDDEN;
    }
    if flags.contains(Flags::SYSTEM) {
        apart |= SYSTEM;
    }
    if !flags.contains(Flags::DIRECTORY) {
        return apart;
    }
    if above & PROFILE != 0 && matches(".*|AppData", tree.name(id)) {
        apart |= PRIVATE;
    }
    // A folder with a role, like Downloads, may hold a lone installer.
    if bits & PLACE == 0 && holds_program(tree, id, built, marks) {
        apart |= PROGRAM;
    }
    apart
}

/// Programs lie in the folder itself, or in a folder for binaries up to two
/// levels below it. Nothing is looked for beyond a place, nor in what a
/// developer's tool built.
fn holds_program(tree: &Tree, folder: NodeId, built: &HashSet<NodeId>, marks: &[Mark]) -> bool {
    let inside = |folder| {
        tree.children(folder)
            .filter(|c| !marks[c.0 as usize].has(PLACE) && !built.contains(c))
    };
    let binaries = |folder| {
        matches("bin|binaries|x64|x86|win64|win32", tree.name(folder))
            && has_executable(tree, folder)
    };
    has_executable(tree, folder)
        || inside(folder).any(|child| binaries(child) || inside(child).any(binaries))
}

fn has_executable(tree: &Tree, folder: NodeId) -> bool {
    tree.children(folder)
        .any(|c| !tree.flags(c).contains(Flags::DIRECTORY) && matches("*.exe|*.dll", tree.name(c)))
}

/// Sums what each node holds, the deepest first.
fn walk_up(tree: &Tree, order: &[NodeId], marks: &mut [Mark]) {
    let linked = files_with_other_names(tree);
    for &id in order.iter().rev() {
        let flags = tree.flags(id);
        let own = tree.own(id);
        let mark = &mut marks[id.0 as usize];
        mark.count = mark.count.saturating_add(1);
        if tree.name(id).eq_ignore_ascii_case(b".git") {
            mark.bits |= GIT;
        }
        if flags.contains(Flags::CLOUD) {
            mark.bits |= CLOUD;
        }
        if own.modified == i64::MIN {
            mark.bits |= UNKNOWN_AGE;
        }
        if !flags.contains(Flags::DIRECTORY) && linked.binary_search(&tree.file_id(id)).is_ok() {
            mark.shared = mark.shared.saturating_add(own.allocated);
            mark.bits |= LINKED;
        }
        let below = *mark;
        if let Some(parent) = tree.parent(id) {
            let above = &mut marks[parent.0 as usize];
            above.count = above.count.saturating_add(below.count);
            let up = SYNCED
                | BARRIER
                | CLOUD
                | UNKNOWN_AGE
                | OTHER_ROLE
                | IN_USE
                | UNREAD
                | GIT
                | HOLDS_PLACE;
            above.bits |= below.bits & up;
            above.shared = above.shared.saturating_add(below.shared);
        }
    }
}

/// Every node, in the order of the ids.
pub(crate) fn nodes(tree: &Tree) -> impl Iterator<Item = NodeId> + '_ {
    (0..tree.id_limit() as u32)
        .map(NodeId)
        .filter(|&id| tree.contains(id))
}

/// Sorted file ids.
fn files_with_other_names(tree: &Tree) -> Vec<u64> {
    let mut ids: Vec<u64> = nodes(tree)
        .filter(|&id| tree.flags(id).contains(Flags::EXTRA_NAME))
        .map(|id| tree.file_id(id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}
