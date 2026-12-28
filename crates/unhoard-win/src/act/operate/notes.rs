//! Which entry is which member of a group of duplicates, noted by the first operation so that a
//! second review finds it again. A place in the tree says nothing about which file is in it: a
//! member is told by its path, and by what was there.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

use unhoard_actions::Item;
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::Group;

use super::{Names, Over, owned};

/// The groups that an item set aside takes from.
#[derive(Debug)]
pub(super) struct Noted {
    groups: Vec<NotedGroup>,
    /// Of what folders hold, the same when noting and when finding.
    hasher: RandomState,
}

#[derive(Debug)]
struct NotedGroup {
    /// As it was found, without its members: they were told by ids of the tree of that moment.
    group: Group,
    /// The place in `members` of the one to keep.
    keep: Option<usize>,
    members: Vec<Member>,
}

#[derive(Debug)]
struct Member {
    path: Names,
    /// `None` if the tree does not tell enough to know it again.
    seen: Option<Entry>,
    /// The operation has moved it, or a part of it, or may have.
    moved: bool,
}

/// What an entry is, as far as the tree tells.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Entry {
    folder: bool,
    link: bool,
    /// The size of a file, also where the tree gives it to another of its names.
    logical: u64,
    /// Of a file.
    modified: i64,
    /// The id of its file, where that stays with it.
    id: Option<u64>,
    /// How many entries a folder holds, and one sum over all of them.
    holds: (u64, u64),
}

/// Tells entries of a tree, each folder walked once.
struct Entries<'a, L> {
    tree: &'a Tree,
    lasting: L,
    hasher: &'a RandomState,
    /// `None` for a folder that holds an entry that cannot be known again.
    folders: HashMap<NodeId, Option<(u64, u64)>>,
}

impl<'a, L: Fn(u64) -> bool> Entries<'a, L> {
    fn new(tree: &'a Tree, lasting: L, hasher: &'a RandomState) -> Self {
        Self {
            tree,
            lasting,
            hasher,
            folders: HashMap::new(),
        }
    }

    fn of(&mut self, node: NodeId) -> Option<Entry> {
        let mut entry = self.own(node)?;
        if entry.folder && !entry.link {
            entry.holds = self.holds(node)?;
        }
        Some(entry)
    }

    /// All but what a folder holds.
    fn own(&self, node: NodeId) -> Option<Entry> {
        let flags = self.tree.flags(node);
        let folder = flags.contains(Flags::DIRECTORY);
        let link = flags.contains(Flags::LINK);
        let file_id = self.tree.file_id(node);
        let id = (self.lasting)(file_id).then_some(file_id);
        let mut entry = Entry {
            folder,
            link,
            logical: 0,
            modified: 0,
            id,
            holds: (0, 0),
        };
        // The size and date of folders and links say nothing.
        if folder || link {
            return Some(entry);
        }
        let own = self.tree.own(node);
        entry.modified = own.modified;
        entry.logical = own.logical;
        // Only one name of a file carries its size.
        let names = self.tree.nodes_of(file_id);
        let linked = names.len() > 1;
        if linked {
            let sizes = names.iter().map(|&name| self.tree.own(name).logical);
            entry.logical = sizes.fold(0, u64::saturating_add);
        }
        // Without an id, neither a name of a file that has others nor one of no known date could
        // be told from another file.
        let told = id.is_some() || (!linked && own.modified != i64::MIN);
        told.then_some(entry)
    }

    /// The sum of a folder is over the name of each entry, what it is and, for a folder, its own
    /// sum: it does not depend on the order in which the tree has them.
    fn holds(&mut self, folder: NodeId) -> Option<(u64, u64)> {
        if let Some(&known) = self.folders.get(&folder) {
            return known;
        }
        let tree = self.tree;
        let placed = |&node: &NodeId| Some(node) != tree.orphans();
        // Each folder before those it holds.
        let mut order = vec![folder];
        let mut next = 0;
        while let Some(&node) = order.get(next) {
            for child in tree.children(node).filter(placed) {
                let flags = tree.flags(child);
                if flags.contains(Flags::DIRECTORY) && !self.folders.contains_key(&child) {
                    order.push(child);
                }
            }
            next += 1;
        }
        for &node in order.iter().rev() {
            let mut sum = Some((0u64, 0u64));
            for child in tree.children(node).filter(placed) {
                let entry = self.own(child);
                let below = match tree.flags(child).contains(Flags::DIRECTORY) {
                    true => self.folders.get(&child).copied().flatten(),
                    false => Some((0, 0)),
                };
                sum = sum.zip(entry).zip(below).map(|((sum, mut entry), below)| {
                    entry.holds = below;
                    let hash = self.hasher.hash_one((tree.name(child), entry));
                    let count = sum.0 + 1 + below.0;
                    (count, sum.1.wrapping_add(hash))
                });
            }
            self.folders.insert(node, sum);
        }
        self.folders.get(&folder).copied().flatten()
    }
}

/// What a second review takes of the noted groups.
pub(super) struct Again {
    /// The noted groups, of the members that are found as noted.
    pub(super) groups: Vec<Group>,
    /// Items at the path of a member that are no longer as noted.
    pub(super) changed: HashSet<NodeId>,
    /// For each group of which something is taken and nothing stays, the places in the plan of
    /// the items that take from it.
    pub(super) lost: Vec<Vec<usize>>,
    /// How many folders were listed to find the members.
    #[cfg(test)]
    pub(super) listed: usize,
}

impl Noted {
    /// Of `groups`, those with a member at, below or above one of `set_aside`, with which of
    /// their members the items of `moved` take from. `lasting` tells whether an id stays with its
    /// file, and `parent_of` is asked about each folder once or twice.
    pub(super) fn of(
        tree: &Tree,
        set_aside: &[Item],
        moved: &[Item],
        groups: &[Group],
        lasting: impl Fn(u64) -> bool,
        parent_of: impl Fn(NodeId) -> Option<NodeId>,
    ) -> Self {
        let hasher = RandomState::new();
        let mut noted = Vec::new();
        if !set_aside.is_empty() {
            let mut over = Over::new(tree, set_aside, &parent_of);
            let mut gone = (!moved.is_empty()).then(|| Over::new(tree, moved, &parent_of));
            let mut entries = Entries::new(tree, lasting, &hasher);
            for group in groups {
                let mut members = group.members.iter().copied();
                if !members.any(|member| tree.contains(member) && over.touches(member)) {
                    continue;
                }
                let mut found = Vec::new();
                let mut keep = None;
                let placed = |&node: &NodeId| tree.contains(node) && !tree.is_unplaced(node);
                for node in group.members.iter().copied().filter(placed) {
                    if node == group.keep {
                        keep = Some(found.len());
                    }
                    found.push(Member {
                        path: owned(&tree.path(node)),
                        seen: entries.of(node),
                        moved: gone.as_mut().is_some_and(|gone| gone.touches(node)),
                    });
                }
                noted.push(NotedGroup {
                    group: Group {
                        members: Vec::new(),
                        ..group.clone()
                    },
                    keep,
                    members: found,
                });
            }
        }
        Self {
            groups: noted,
            hasher,
        }
    }

    /// How many groups are noted, and how many members.
    #[cfg(test)]
    pub(super) fn len(&self) -> (usize, usize) {
        let members = self.groups.iter().map(|group| group.members.len());
        (self.groups.len(), members.sum())
    }

    /// The noted members as `tree` has them now, and what `items` take of the groups. What is
    /// taken goes by path alone; what stays is only what is found as noted.
    pub(super) fn find<'n>(
        &self,
        tree: &Tree,
        items: &[Item],
        lasting: impl Fn(u64) -> bool,
        deleted: impl Iterator<Item = &'n Names>,
    ) -> Again {
        let taken = Paths::of(items.iter().map(|item| tree.path(item.node)));
        let deleted = Paths::of(deleted.map(|path| path.iter().map(Vec::as_slice).collect()));
        let mut entries = Entries::new(tree, lasting, &self.hasher);
        let mut folders = Folders::default();
        let mut again = Again {
            groups: Vec::new(),
            changed: HashSet::new(),
            lost: Vec::new(),
            #[cfg(test)]
            listed: 0,
        };
        for noted in &self.groups {
            let mut members = Vec::new();
            let mut keep = None;
            let mut takes = Vec::new();
            let mut stays = false;
            let mut changed = false;
            for (index, member) in noted.members.iter().enumerate() {
                let found = folders.find(tree, &member.path);
                let over = taken.over(&member.path);
                // An item of this plan stays one of the group whatever happened to it: it has to
                // be checked against the copies before it goes.
                let gone = over.itself.is_none()
                    && (member.moved || !deleted.over(&member.path).takes.is_empty());
                let same =
                    |&node: &NodeId| member.seen.is_some() && entries.of(node) == member.seen;
                let found = found.filter(same).filter(|_| !gone);
                takes.extend_from_slice(over.takes);
                stays |= found.is_some() && over.takes.is_empty();
                match found {
                    Some(node) => {
                        if noted.keep == Some(index) {
                            keep = Some(node);
                        }
                        members.push(node);
                    }
                    None if !gone => {
                        if let Some(item) = over.itself {
                            changed = true;
                            again.changed.insert(items[item].node);
                        }
                        changed |= over.above;
                    }
                    None => {}
                }
            }
            if !takes.is_empty() && (changed || !stays) {
                takes.sort_unstable();
                takes.dedup();
                again.lost.push(takes);
            }
            if let Some(keep) = keep.or_else(|| members.first().copied()) {
                again.groups.push(Group {
                    members,
                    keep,
                    ..noted.group.clone()
                });
            }
        }
        #[cfg(test)]
        {
            again.listed = folders.listed.len();
        }
        again
    }
}

/// A set of paths, name by name, each with its place in the order given.
struct Paths {
    steps: Vec<Step>,
}

#[derive(Default)]
struct Step {
    next: HashMap<Vec<u8>, usize>,
    /// The item with this path.
    item: Option<usize>,
    /// The items below it.
    below: Vec<usize>,
}

/// What the items of a plan take of one path.
struct Taken<'a> {
    /// The item with exactly this path.
    itself: Option<usize>,
    /// Whether the item is above the path.
    above: bool,
    /// The item at or above it, or those below.
    takes: &'a [usize],
}

impl Paths {
    fn of<'p>(paths: impl Iterator<Item = Vec<&'p [u8]>>) -> Self {
        let mut steps = vec![Step::default()];
        for (index, path) in paths.enumerate() {
            let mut at = 0;
            for name in path {
                steps[at].below.push(index);
                at = match steps[at].next.get(name) {
                    Some(&next) => next,
                    None => {
                        let next = steps.len();
                        steps.push(Step::default());
                        steps[at].next.insert(name.to_vec(), next);
                        next
                    }
                };
            }
            steps[at].item = Some(index);
        }
        Self { steps }
    }

    fn over(&self, path: &[Vec<u8>]) -> Taken<'_> {
        let mut step = &self.steps[0];
        for (depth, name) in path.iter().enumerate() {
            let Some(&next) = step.next.get(name) else {
                return Taken {
                    itself: None,
                    above: false,
                    takes: &[],
                };
            };
            step = &self.steps[next];
            if let Some(item) = &step.item {
                return Taken {
                    itself: (depth + 1 == path.len()).then_some(*item),
                    above: depth + 1 < path.len(),
                    takes: std::slice::from_ref(item),
                };
            }
        }
        Taken {
            itself: None,
            above: false,
            takes: &step.below,
        }
    }
}

/// Entries found by their paths, each folder listed once.
#[derive(Default)]
struct Folders<'a> {
    listed: HashMap<NodeId, HashMap<&'a [u8], Option<NodeId>>>,
}

impl<'a> Folders<'a> {
    /// `None` also where two entries have one name.
    fn find(&mut self, tree: &'a Tree, path: &[Vec<u8>]) -> Option<NodeId> {
        let (root, names) = path.split_first()?;
        if tree.name(tree.root()) != root {
            return None;
        }
        let mut node = tree.root();
        for name in names {
            let listed = self.listed.entry(node).or_insert_with(|| {
                let mut listed = HashMap::new();
                let children = tree.children(node);
                // What has no place is all below this one.
                for child in children.filter(|&child| Some(child) != tree.orphans()) {
                    listed
                        .entry(tree.name(child))
                        .and_modify(|found| *found = None)
                        .or_insert(Some(child));
                }
                listed
            });
            node = (*listed.get(name.as_slice())?)?;
        }
        Some(node)
    }
}
