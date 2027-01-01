//! Where each copy sits, and which one of a group is worth keeping.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::iter;

use gigasift_core::tree::{NodeId, Tree};

/// Why a copy is the one to keep: the criterion that ruled out the last other
/// one. They apply in this order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeepReason {
    /// It lies inside a folder that is already being kept.
    InsideKept,
    /// The file has further names, so deleting it would free nothing.
    SeveralNames,
    /// It is not in a place for passing files, such as the downloads.
    OutsideTransient,
    Oldest,
    /// Fewer folders to go through, or else the shorter name, in characters, as a copy tends
    /// to be given a longer one; or else the first in name order.
    ShortestPath,
}

/// Marks that pass down to everything below the node they are put on.
pub(crate) const KEPT: u8 = 1 << 0;
pub(crate) const DOOMED: u8 = 1 << 1;
pub(crate) const TRANSIENT: u8 = 1 << 2;

#[derive(Clone, Copy, Default)]
struct Place {
    marks: u8,
    depth: u32,
}

/// What the comparison of the copies looks at.
#[derive(Clone, Copy)]
struct Candidate {
    node: NodeId,
    place: Place,
    several_names: bool,
}

pub(crate) struct Places<'a> {
    tree: &'a Tree,
    /// Marks put on a node itself.
    marked: HashMap<NodeId, u8>,
    /// Places of ancestors already looked up. Folders are marked from the
    /// tallest to the lowest, so an ancestor gets no mark after it is here.
    ancestors: HashMap<NodeId, Place>,
}

impl<'a> Places<'a> {
    pub(crate) fn new(tree: &'a Tree, transient: &[NodeId]) -> Self {
        Self {
            tree,
            marked: transient
                .iter()
                .filter(|&&id| tree.contains(id))
                .map(|&id| (id, TRANSIENT))
                .collect(),
            ancestors: HashMap::new(),
        }
    }

    pub(crate) fn mark(&mut self, node: NodeId, mark: u8) {
        *self.marked.entry(node).or_default() |= mark;
    }

    /// Whether the node is, or lies in, one that will be deleted.
    pub(crate) fn is_doomed(&mut self, node: NodeId) -> bool {
        self.place(node).marks & DOOMED != 0
    }

    /// The copy to keep among at least one, and why.
    pub(crate) fn choose(&mut self, members: &[NodeId]) -> (NodeId, KeepReason) {
        let candidates: Vec<Candidate> = members
            .iter()
            .map(|&node| Candidate {
                node,
                place: self.place(node),
                several_names: has_several_names(self.tree, node),
            })
            .collect();
        let mut best = candidates[0];
        for &other in &candidates[1..] {
            if self.compare(other, best).0.is_lt() {
                best = other;
            }
        }
        // The last one ruled out is the one that got furthest down the list.
        let reason = candidates
            .iter()
            .filter(|other| other.node != best.node)
            .map(|&other| self.compare(best, other).1)
            .max_by_key(|&reason| reason as u8)
            .unwrap_or(KeepReason::ShortestPath);
        (best.node, reason)
    }

    fn place(&mut self, node: NodeId) -> Place {
        let missing: Vec<NodeId> =
            iter::successors(self.tree.parent(node), |&n| self.tree.parent(n))
                .take_while(|n| !self.ancestors.contains_key(n))
                .collect();
        for &ancestor in missing.iter().rev() {
            let place = self.below_parent(ancestor);
            self.ancestors.insert(ancestor, place);
        }
        self.below_parent(node)
    }

    /// The parent must be among the ancestors already.
    fn below_parent(&self, node: NodeId) -> Place {
        let above = self.tree.parent(node).map(|parent| {
            let place = self.ancestors[&parent];
            Place {
                depth: place.depth + 1,
                ..place
            }
        });
        let mut place = above.unwrap_or_default();
        place.marks |= self.marked.get(&node).copied().unwrap_or(0);
        place
    }

    /// Less is better. The reason is the criterion that told them apart.
    fn compare(&self, a: Candidate, b: Candidate) -> (Ordering, KeepReason) {
        let outside = |copy: Candidate, mark| copy.place.marks & mark == 0;
        let order = outside(a, KEPT).cmp(&outside(b, KEPT));
        if order.is_ne() {
            return (order, KeepReason::InsideKept);
        }
        let order = b.several_names.cmp(&a.several_names);
        if order.is_ne() {
            return (order, KeepReason::SeveralNames);
        }
        let order = outside(b, TRANSIENT).cmp(&outside(a, TRANSIENT));
        if order.is_ne() {
            return (order, KeepReason::OutsideTransient);
        }
        // An unknown date is the lowest number, yet says nothing about age.
        let age = |node| {
            let newest = self.tree.totals(node).newest;
            (newest == i64::MIN, newest)
        };
        let order = age(a.node).cmp(&age(b.node));
        if order.is_ne() {
            return (order, KeepReason::Oldest);
        }
        let length = |node| characters(self.tree.name(node));
        let order = (a.place.depth.cmp(&b.place.depth))
            .then_with(|| length(a.node).cmp(&length(b.node)))
            .then_with(|| self.compare_paths(a.node, b.node))
            .then_with(|| a.node.0.cmp(&b.node.0));
        (order, KeepReason::ShortestPath)
    }

    /// Name by name from the root, for two nodes of the same depth.
    fn compare_paths(&self, mut a: NodeId, mut b: NodeId) -> Ordering {
        let mut order = Ordering::Equal;
        // Going up, each difference found outweighs those below it.
        while a != b {
            order = self.tree.name(a).cmp(self.tree.name(b)).then(order);
            let (Some(up_a), Some(up_b)) = (self.tree.parent(a), self.tree.parent(b)) else {
                break;
            };
            (a, b) = (up_a, up_b);
        }
        order
    }
}

/// The characters of a name, which is UTF-8 but for what Windows allows beyond it: the bytes
/// that do not continue one.
fn characters(name: &[u8]) -> usize {
    name.iter().filter(|&&byte| byte & 0xC0 != 0x80).count()
}

/// Deleting one of several names of a file frees nothing.
pub(crate) fn has_several_names(tree: &Tree, node: NodeId) -> bool {
    tree.nodes_of(tree.file_id(node)).len() > 1
}
