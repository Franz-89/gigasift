//! Which items may be taken away, given the places to protect.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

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
///
/// A protection set on one name of a folder listed twice applies to all its
/// names, so that it is the reason given for the folder whichever is asked
/// about.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PlaceKind {
    /// The folder and everything below it.
    Locked,
    /// The folder itself; its content is free.
    RootOnly,
    /// An installed program, with everything below: its uninstaller removes it.
    Program,
    /// The profile of another user, with everything below.
    OtherProfile,
    /// The data of Gigasift, with everything below.
    OwnData,
    /// A folder synced elsewhere: allowed with a warning, like all below it.
    Synced,
    /// Exception: the content is free, the folder itself is not.
    FreeInside,
    /// Exception: the folder and its content are free.
    Free,
}

/// A place on a node that is not in the tree, or has no known position on the
/// disk. It is not ignored, as that would drop a protection without a word:
/// whatever lies around such a node would stay open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UnknownPlace(pub Place);

impl fmt::Display for UnknownPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let node = self.0.node.0;
        write!(
            f,
            "the protected place at node {node} is not in the tree, \
             or has no known position on the disk"
        )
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
    /// innermost is named. Here and in [`Holds`](Self::Holds) the node may be
    /// another name of the folder the caller gave, if that is listed twice.
    Protected(Place),
    /// This place lies inside it. Of several places of one kind, the first in
    /// the list given to [`Guard::new`] is named.
    Holds(Place),
    /// It is, lies inside or holds a folder the tree lists twice, having moved
    /// during the scan: which position is real, and so what lies around its
    /// content, is not known.
    ListedTwice,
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

/// Set in [`Kinds`] on each name of a folder listed twice.
const TWICE: u16 = 1 << 8;

/// The kinds set on one node, one bit each, and [`TWICE`].
#[derive(Clone, Copy, Default)]
struct Kinds(u16);

impl Kinds {
    fn has(self, kind: PlaceKind) -> bool {
        self.0 & (1 << kind as u16) != 0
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
    listed_twice: bool,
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
        self.listed_twice |= kinds.0 & TWICE != 0;
        self
    }
}

/// No zone: the id names no node.
const UNREACHED: u32 = u32::MAX;

/// Judges the nodes of one tree against the protected places.
///
/// A verdict is about actions that take the item away: moving it to the Bin,
/// zipping it in place of the original, deleting it. For compressing it where it is
/// see [`InPlacePlan`](crate::InPlacePlan). When in doubt, the verdict is a refusal.
pub struct Guard<'t> {
    tree: &'t Tree,
    zones: Vec<Zone>,
    /// Index in `zones` of each node id.
    zone_of: Vec<u32>,
    places: HashMap<NodeId, Kinds>,
    /// Folders with a protected place inside, and the one to report.
    holds: HashMap<NodeId, Place>,
    holds_synced: HashMap<NodeId, NodeId>,
    /// Every folder around a name of a folder listed twice.
    around_twice: HashMap<NodeId, ()>,
}

impl<'t> Guard<'t> {
    /// Takes time linear in the size of the tree and the number of places.
    ///
    /// Node ids hold only until the tree changes: after every [`Tree::apply`]
    /// the nodes of the places must be looked up again. When the path of a
    /// protected place goes through a junction, the caller must pass its target
    /// as a place too: links are not followed here.
    pub fn new(tree: &'t Tree, places: &[Place]) -> Result<Self, UnknownPlace> {
        if let Some(&place) = places.iter().find(|p| !tree.contains(p.node)) {
            return Err(UnknownPlace(place));
        }
        let twice = listed_twice_folders(tree);
        let spread = spread_over_names(tree, places, &twice);

        let mut kinds: HashMap<NodeId, Kinds> = HashMap::new();
        for place in &spread {
            kinds.entry(place.node).or_default().0 |= 1 << place.kind as u16;
        }

        let mut around_twice = HashMap::new();
        for &name in twice.values().flatten() {
            kinds.entry(name).or_default().0 |= TWICE;
            mark_ancestors(tree, name, (), &mut around_twice);
        }

        let mut holds = HashMap::new();
        for kind in HOLDING {
            for &place in spread.iter().filter(|place| place.kind == kind) {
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

        // Only the zones know this without a climb for every place.
        let unplaced = |place: &&Place| {
            let zone = zones.get(zone_of[place.node.0 as usize] as usize);
            zone.is_some_and(|zone| zone.unplaced)
        };
        if let Some(&place) = places.iter().find(unplaced) {
            return Err(UnknownPlace(place));
        }

        Ok(Self {
            tree,
            zones,
            zone_of,
            places: kinds,
            holds,
            holds_synced,
            around_twice,
        })
    }

    pub(crate) fn tree(&self) -> &'t Tree {
        self.tree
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
        if zone.listed_twice || self.around_twice.contains_key(&node) {
            return Verdict::Refused(Refusal::ListedTwice);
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

/// Whether the node is a folder that can hold entries.
fn is_folder(tree: &Tree, node: NodeId) -> bool {
    let flags = tree.flags(node);
    flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK)
}

/// Every name of each folder that has more than one, by file id.
fn listed_twice_folders(tree: &Tree) -> HashMap<u64, Vec<NodeId>> {
    let mut names = HashMap::new();
    for node in (0..tree.id_limit() as u32).map(NodeId) {
        let further = tree.contains(node)
            && is_folder(tree, node)
            && tree.flags(node).contains(Flags::EXTRA_NAME);
        if further {
            // Once for each folder, however many names it has.
            names.entry(tree.file_id(node)).or_insert_with_key(|&id| {
                let mut all = tree.nodes_of(id);
                all.retain(|&name| is_folder(tree, name));
                all
            });
        }
    }
    names
}

/// The places, with each protection of a folder listed twice repeated on all its
/// names. The order of the list is kept, the node given before the others.
fn spread_over_names(
    tree: &Tree,
    places: &[Place],
    twice: &HashMap<u64, Vec<NodeId>>,
) -> Vec<Place> {
    let mut spread = Vec::with_capacity(places.len());
    let mut done = HashSet::new();
    for &place in places {
        // An exception or a warning changes nothing on a folder that is refused.
        let protects = !matches!(
            place.kind,
            PlaceKind::Free | PlaceKind::FreeInside | PlaceKind::Synced
        );
        let id = tree.file_id(place.node);
        match twice.get(&id) {
            Some(names) if protects && is_folder(tree, place.node) => {
                // A further place of this kind on this folder adds nothing, and
                // repeating it would not be linear.
                if done.insert((id, place.kind)) {
                    spread.push(place);
                    let others = names.iter().filter(|&&name| name != place.node);
                    let kind = place.kind;
                    spread.extend(others.map(|&node| Place { node, kind }));
                }
            }
            _ => spread.push(place),
        }
    }
    spread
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
