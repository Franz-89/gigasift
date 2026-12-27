//! Which items may be taken away, given the places to protect.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::error::Error;
use std::fmt;

use unhoard_core::tree::{NodeId, Tree};

#[cfg(test)]
mod tests;

/// A node of the tree and how it is protected. A link is protected, and judged,
/// where it is: what it leads to plays no part.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Place {
    pub node: NodeId,
    pub kind: PlaceKind,
}

/// A place on the root of the tree applies like any other: the scan may have
/// started inside a protected folder.
///
/// The two exceptions lift [`Locked`](Self::Locked) and
/// [`Program`](Self::Program) set above them, never anything else. A protection
/// set on the same node or below an exception holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlaceKind {
    /// The folder and everything below it.
    Locked,
    /// The folder itself; its content is free.
    RootOnly,
    /// An installed program, with everything below: its uninstaller removes it.
    Program,
    /// The profile of another user, with everything below.
    OtherProfile,
    /// The data of Unhoard, with everything below.
    OwnData,
    /// A folder synced elsewhere: allowed with a warning, like all below it.
    Synced,
    /// Exception: the content is free, the folder itself is not.
    FreeInside,
    /// Exception: the folder and its content are free.
    Free,
}

/// A place that names no node. It is not ignored, as that would drop a
/// protection without a word.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UnknownPlace(pub Place);

impl fmt::Display for UnknownPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let node = self.0.node.0;
        write!(f, "the protected place at node {node} is not in the tree")
    }
}

impl Error for UnknownPlace {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Allowed,
    Warned(Warning),
    Refused(Refusal),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Warning {
    /// It is, or lies inside, this synced folder.
    InSynced(NodeId),
    /// This synced folder lies inside it.
    HoldsSynced(NodeId),
}

/// Why an item stays. Where several reasons apply, the first one listed here is
/// given, and among protections the order is [`PlaceKind::OwnData`],
/// [`Locked`](PlaceKind::Locked), [`OtherProfile`](PlaceKind::OtherProfile),
/// [`Program`](PlaceKind::Program), [`RootOnly`](PlaceKind::RootOnly),
/// [`FreeInside`](PlaceKind::FreeInside).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    NotInTree,
    /// The root of the tree.
    Root,
    /// It has no position on the disk: see [`Tree::is_unplaced`].
    Unplaced,
    /// It is this place or lies inside it. Of nested places of one kind, the
    /// innermost is named.
    Protected(Place),
    /// This place lies inside it. Of several places of one kind, the first in
    /// the list given to [`Guard::new`] is named.
    Holds(Place),
}

/// The kinds that keep the folders around them, the strongest first.
const HOLDING: [PlaceKind; 6] = [
    PlaceKind::OwnData,
    PlaceKind::Locked,
    PlaceKind::OtherProfile,
    PlaceKind::Program,
    PlaceKind::RootOnly,
    PlaceKind::FreeInside,
];

/// The kinds set on one node, one bit each.
#[derive(Clone, Copy, Default)]
struct Kinds(u8);

impl Kinds {
    fn has(self, kind: PlaceKind) -> bool {
        self.0 & (1 << kind as u8) != 0
    }
}

/// What a node gets from itself and from the folders around it: for each kind,
/// the innermost place that applies.
#[derive(Clone, Copy, Default, PartialEq)]
struct Zone {
    own_data: Option<NodeId>,
    locked: Option<NodeId>,
    other_profile: Option<NodeId>,
    program: Option<NodeId>,
    synced: Option<NodeId>,
    unplaced: bool,
}

impl Zone {
    /// The zone of a node with these kinds in a folder of this zone.
    fn enter(mut self, node: NodeId, kinds: Kinds) -> Self {
        // Exceptions first, so that a protection on the same node wins.
        if kinds.has(PlaceKind::Free) || kinds.has(PlaceKind::FreeInside) {
            self.locked = None;
            self.program = None;
        }
        let set = |kind, above| if kinds.has(kind) { Some(node) } else { above };
        self.own_data = set(PlaceKind::OwnData, self.own_data);
        self.locked = set(PlaceKind::Locked, self.locked);
        self.other_profile = set(PlaceKind::OtherProfile, self.other_profile);
        self.program = set(PlaceKind::Program, self.program);
        self.synced = set(PlaceKind::Synced, self.synced);
        self
    }
}

/// No zone: the id names no node.
const UNREACHED: u32 = u32::MAX;

/// Judges the nodes of one tree against the protected places.
///
/// A verdict is about actions that take the item away: moving it to the Bin,
/// zipping it in place of the original, deleting it. Compressing it where it is
/// needs rules of its own. When in doubt, the verdict is a refusal.
pub struct Guard<'t> {
    tree: &'t Tree,
    zones: Vec<Zone>,
    /// Index in `zones` of each node id.
    zone_of: Vec<u32>,
    places: HashMap<NodeId, Kinds>,
    /// Folders with a protected place inside, and the one to report.
    holds: HashMap<NodeId, Place>,
    holds_synced: HashMap<NodeId, NodeId>,
}

impl<'t> Guard<'t> {
    /// Takes time linear in the size of the tree and the number of places.
    pub fn new(tree: &'t Tree, places: &[Place]) -> Result<Self, UnknownPlace> {
        let mut kinds: HashMap<NodeId, Kinds> = HashMap::new();
        for &place in places {
            if !tree.contains(place.node) {
                return Err(UnknownPlace(place));
            }
            kinds.entry(place.node).or_default().0 |= 1 << place.kind as u8;
        }

        let mut holds = HashMap::new();
        for kind in HOLDING {
            for &place in places.iter().filter(|place| place.kind == kind) {
                mark_ancestors(tree, place.node, place, &mut holds);
            }
        }
        let mut holds_synced = HashMap::new();
        for place in places.iter().filter(|p| p.kind == PlaceKind::Synced) {
            mark_ancestors(tree, place.node, place.node, &mut holds_synced);
        }

        // Top down and without recursion, as depth is not bounded.
        let mut zones = vec![Zone::default()];
        let mut zone_of = vec![UNREACHED; tree.id_limit()];
        let mut to_visit = vec![(tree.root(), 0)];
        while let Some((node, above)) = to_visit.pop() {
            let outer = zones[above as usize];
            let mut zone = match kinds.get(&node) {
                Some(&kinds) => outer.enter(node, kinds),
                None => outer,
            };
            zone.unplaced |= tree.orphans() == Some(node);
            // At most one zone per node, so the index stays below `UNREACHED`.
            let index = if zone == outer {
                above
            } else {
                zones.push(zone);
                (zones.len() - 1) as u32
            };
            zone_of[node.0 as usize] = index;
            to_visit.extend(tree.children(node).map(|child| (child, index)));
        }

        Ok(Self {
            tree,
            zones,
            zone_of,
            places: kinds,
            holds,
            holds_synced,
        })
    }

    /// Takes constant time. Any id may be asked about.
    pub fn verdict(&self, node: NodeId) -> Verdict {
        let zone = self.zone_of.get(node.0 as usize);
        let Some(&zone) = zone.and_then(|&index| self.zones.get(index as usize)) else {
            return Verdict::Refused(Refusal::NotInTree);
        };
        if node == self.tree.root() {
            return Verdict::Refused(Refusal::Root);
        }
        if zone.unplaced {
            return Verdict::Refused(Refusal::Unplaced);
        }
        if let Some(place) = self.protection(node, zone) {
            return Verdict::Refused(Refusal::Protected(place));
        }
        if let Some(&place) = self.holds.get(&node) {
            return Verdict::Refused(Refusal::Holds(place));
        }
        if let Some(synced) = zone.synced {
            return Verdict::Warned(Warning::InSynced(synced));
        }
        match self.holds_synced.get(&node) {
            Some(&synced) => Verdict::Warned(Warning::HoldsSynced(synced)),
            None => Verdict::Allowed,
        }
    }

    /// The strongest place that protects the node itself.
    fn protection(&self, node: NodeId, zone: Zone) -> Option<Place> {
        let around = [
            (zone.own_data, PlaceKind::OwnData),
            (zone.locked, PlaceKind::Locked),
            (zone.other_profile, PlaceKind::OtherProfile),
            (zone.program, PlaceKind::Program),
        ];
        let around = around
            .into_iter()
            .find_map(|(at, kind)| at.map(|node| Place { node, kind }));
        around.or_else(|| {
            let kinds = *self.places.get(&node)?;
            [PlaceKind::RootOnly, PlaceKind::FreeInside]
                .into_iter()
                .find(|&kind| kinds.has(kind))
                .map(|kind| Place { node, kind })
        })
    }
}

/// Puts `value` on every folder around `node` that has none yet. A folder that
/// has one already has one on all the folders around it too, so the climb stops
/// there: all the calls on one map take linear time together, and the first
/// value wins.
fn mark_ancestors<T>(tree: &Tree, node: NodeId, value: T, marked: &mut HashMap<NodeId, T>)
where
    T: Copy,
{
    let mut at = node;
    while let Some(parent) = tree.parent(at) {
        let Entry::Vacant(free) = marked.entry(parent) else {
            break;
        };
        free.insert(value);
        at = parent;
    }
}
