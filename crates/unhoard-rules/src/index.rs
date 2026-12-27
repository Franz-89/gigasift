//! What every node inherits from its ancestors and holds below itself, found in
//! one walk down and one up, so that no rule has to climb or search the tree.

use std::ops::Range;

use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};

use crate::pattern::matches;
use crate::types::{Answer, Facts, PlaceKind};

/// Inherited from the ancestors.
pub(crate) const IGNORED: u16 = 1 << 0;
pub(crate) const UNPLACED: u16 = 1 << 1;
/// The node is, is below or holds a synced folder.
pub(crate) const SYNCED: u16 = 1 << 2;
/// The node is or holds something ignored or a protected place.
pub(crate) const BARRIER: u16 = 1 << 3;
/// The node is or holds a cloud placeholder.
pub(crate) const CLOUD: u16 = 1 << 4;
/// The node is or holds something whose age cannot be proven: an unknown date
/// or a folder not read completely.
pub(crate) const UNKNOWN_AGE: u16 = 1 << 5;
/// The node is a place of any kind.
pub(crate) const PLACE: u16 = 1 << 6;
/// The node is or holds a place with a role other than temporary files.
pub(crate) const OTHER_ROLE: u16 = 1 << 7;
/// The node is or holds something known to be open.
pub(crate) const IN_USE: u16 = 1 << 8;
/// The node is a Profile place.
const PROFILE: u16 = 1 << 9;
/// Inherited: the node is or is below something hidden, a program or the
/// private folders of a profile, where no file is the user's to sort out.
pub(crate) const NOT_OWN: u16 = 1 << 10;
/// The node is or holds a folder not read completely.
pub(crate) const UNREAD: u16 = 1 << 11;

#[derive(Clone, Copy, Default)]
pub(crate) struct Mark {
    /// Position in a walk where every folder is followed by its content.
    start: u32,
    /// Nodes in the subtree.
    count: u32,
    /// The closest place, except that another profile wins over all.
    pub(crate) zone: Option<PlaceKind>,
    pub(crate) bits: u16,
    /// Bytes below that deleting would not free: files with other names.
    pub(crate) shared: u64,
}

impl Mark {
    pub(crate) fn span(&self) -> Range<u32> {
        self.start..self.start.saturating_add(self.count)
    }

    pub(crate) fn has(&self, bit: u16) -> bool {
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
    let mut marks = vec![Mark::default(); tree.len()];
    apply_places(tree, facts, &mut marks);
    for &id in facts.ignored {
        set(&mut marks, id, IGNORED | BARRIER);
    }
    for &id in facts.unreadable {
        set(&mut marks, id, UNKNOWN_AGE | UNREAD);
    }
    for &Answer::InUse(id, used) in facts.answers {
        if used {
            set(&mut marks, id, IN_USE);
        }
    }
    let order = walk_down(tree, &mut marks);
    walk_up(tree, &order, &mut marks);
    marks
}

/// The caller's nodes may not belong to this tree.
fn set(marks: &mut [Mark], id: NodeId, bits: u16) {
    if let Some(mark) = marks.get_mut(id.0 as usize) {
        mark.bits |= bits;
    }
}

/// Leaves on each place node the strictest of its kinds.
fn apply_places(tree: &Tree, facts: &Facts<'_>, marks: &mut [Mark]) {
    let rank = |kind: PlaceKind| {
        let other = kind == PlaceKind::OtherProfile;
        (other, is_protected(kind), kind != PlaceKind::Temp)
    };
    for place in facts.places {
        let Some(mark) = marks.get_mut(place.node.0 as usize) else {
            continue;
        };
        if tree.flags(place.node).contains(Flags::LINK) {
            continue;
        }
        mark.bits |= PLACE;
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
fn walk_down(tree: &Tree, marks: &mut [Mark]) -> Vec<NodeId> {
    let mut order = Vec::with_capacity(tree.len());
    let mut stack = vec![tree.root()];
    while let Some(id) = stack.pop() {
        let mut mark = marks[id.0 as usize];
        mark.start = order.len() as u32;
        if let Some(parent) = tree.parent(id) {
            let above = marks[parent.0 as usize];
            mark.bits |= above.bits & (IGNORED | UNPLACED | SYNCED | NOT_OWN);
            if is_set_apart(tree, id, mark.bits, above.bits, marks) {
                mark.bits |= NOT_OWN;
            }
            if above.zone == Some(PlaceKind::OtherProfile) || mark.zone.is_none() {
                mark.zone = above.zone;
            }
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

/// Whether the node, not the root, starts something that is not the user's.
fn is_set_apart(tree: &Tree, id: NodeId, bits: u16, above: u16, marks: &[Mark]) -> bool {
    let flags = tree.flags(id);
    if flags.contains(Flags::HIDDEN) || flags.contains(Flags::SYSTEM) {
        return true;
    }
    if !flags.contains(Flags::DIRECTORY) {
        return false;
    }
    let private = above & PROFILE != 0 && matches(".*|AppData", tree.name(id));
    // A folder with a role, like Downloads, may hold a lone installer.
    private || (bits & PLACE == 0 && holds_program(tree, id, marks))
}

/// Programs lie in the folder itself, or in a folder for binaries up to two
/// levels below it. Nothing is looked for beyond a place.
fn holds_program(tree: &Tree, folder: NodeId, marks: &[Mark]) -> bool {
    let inside = |folder| {
        tree.children(folder)
            .filter(|c| !marks[c.0 as usize].has(PLACE))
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
        if flags.contains(Flags::CLOUD) {
            mark.bits |= CLOUD;
        }
        if own.modified == i64::MIN {
            mark.bits |= UNKNOWN_AGE;
        }
        if !flags.contains(Flags::DIRECTORY) && linked.binary_search(&tree.file_id(id)).is_ok() {
            mark.shared = mark.shared.saturating_add(own.allocated);
        }
        let below = *mark;
        if let Some(parent) = tree.parent(id) {
            let above = &mut marks[parent.0 as usize];
            above.count = above.count.saturating_add(below.count);
            let up = SYNCED | BARRIER | CLOUD | UNKNOWN_AGE | OTHER_ROLE | IN_USE | UNREAD;
            above.bits |= below.bits & up;
            above.shared = above.shared.saturating_add(below.shared);
        }
    }
}

/// Sorted file ids.
fn files_with_other_names(tree: &Tree) -> Vec<u64> {
    let mut ids: Vec<u64> = (0..tree.len() as u32)
        .map(NodeId)
        .filter(|&id| tree.flags(id).contains(Flags::EXTRA_NAME))
        .map(|id| tree.file_id(id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}
