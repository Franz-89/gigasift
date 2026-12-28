//! Which entry is which member of a group of duplicates, noted when an operation starts, so that
//! the operation and a second review find it. A place in the tree says nothing about which file is
//! in it: a member is told by its path, and by what was there.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::ops::Deref;

use unhoard_actions::{Action, Item, Kind, State};
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::Group;

use super::{Names, Over, owned, still_there};

/// A tree that is asked for the way up from a node here alone, so that the tests can count it.
#[derive(Clone, Copy)]
struct Counted<'a>(&'a Tree);

#[cfg(test)]
thread_local! {
    /// How often this thread asked for a way up.
    pub(super) static WAYS_UP: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Counted<'_> {
    fn is_unplaced(self, node: NodeId) -> bool {
        #[cfg(test)]
        WAYS_UP.set(WAYS_UP.get() + 1);
        self.0.is_unplaced(node)
    }
}

impl Deref for Counted<'_> {
    type Target = Tree;

    fn deref(&self) -> &Tree {
        self.0
    }
}

/// The groups that some items take from.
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
}

/// What an entry is, as far as the tree tells.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Entry {
    kind: Kind,
    /// The size of a file, also where the tree gives it to another of its names.
    logical: u64,
    /// Of a file.
    modified: i64,
    /// The id of its file, where that stays with it.
    id: Option<u64>,
    /// How many entries a folder holds, and one sum over all of them.
    pub(super) holds: (u64, u64),
}

impl Entry {
    /// Whether this is what the disk has there, but for what a folder holds. What is only in the
    /// cloud by now is not.
    pub(super) fn is(&self, found: &State) -> bool {
        let same_id = self.id.is_none_or(|id| id == found.file_id);
        let file = (self.logical, self.modified) == (found.logical, found.modified);
        !found.cloud && self.kind == found.kind && same_id && (self.kind != Kind::File || file)
    }
}

/// Tells entries of a tree, each folder and the names of each file gone through once.
pub(super) struct Entries<'a, L> {
    tree: Counted<'a>,
    lasting: L,
    pub(super) hasher: &'a RandomState,
    /// `None` for a folder that holds an entry that cannot be known again.
    folders: HashMap<NodeId, Option<(u64, u64)>>,
    /// Of those, the ones that hold something only in the cloud.
    away: HashSet<NodeId>,
    /// The sizes of the files with several names, by their ids.
    linked: HashMap<u64, u64>,
}

impl<'a, L: Fn(u64) -> bool> Entries<'a, L> {
    pub(super) fn new(tree: &'a Tree, lasting: L, hasher: &'a RandomState) -> Self {
        Self {
            tree: Counted(tree),
            lasting,
            hasher,
            folders: HashMap::new(),
            away: HashSet::new(),
            linked: HashMap::new(),
        }
    }

    /// Whether the look at the disk before an item goes can find `node` at all. What the tree says
    /// is only in the cloud, or cannot be known again, or has no place, is never found, so it does
    /// not count as a copy that stays for what needs that look: the user is told, and decides.
    pub(super) fn can_be_found(&mut self, node: NodeId) -> bool {
        let known = !self.tree.is_unplaced(node) && self.of(node).is_some();
        known && !self.is_away(node)
    }

    /// Whether `node`, whose folder was gone through, is or holds something only in the cloud.
    fn is_away(&self, node: NodeId) -> bool {
        self.tree.flags(node).contains(Flags::CLOUD) || self.away.contains(&node)
    }

    pub(super) fn of(&mut self, node: NodeId) -> Option<Entry> {
        let mut entry = self.own(node)?;
        if entry.kind == Kind::Directory {
            entry.holds = self.holds(node)?;
        }
        Some(entry)
    }

    /// All but what a folder holds.
    pub(super) fn own(&mut self, node: NodeId) -> Option<Entry> {
        let flags = self.tree.flags(node);
        let kind = match flags {
            _ if flags.contains(Flags::LINK) => Kind::Link,
            _ if flags.contains(Flags::DIRECTORY) => Kind::Directory,
            _ => Kind::File,
        };
        let file_id = self.tree.file_id(node);
        let mut entry = Entry {
            kind,
            logical: 0,
            modified: 0,
            id: (self.lasting)(file_id).then_some(file_id),
            holds: (0, 0),
        };
        // The size and date of folders and links say nothing.
        if kind != Kind::File {
            return Some(entry);
        }
        let own = self.tree.own(node);
        let linked = self.linked_size(file_id);
        entry.modified = own.modified;
        entry.logical = linked.unwrap_or(own.logical);
        // Without an id, neither a name of a file that has others nor one of no known date could
        // be told from another file.
        let told = entry.id.is_some() || (linked.is_none() && own.modified != i64::MIN);
        told.then_some(entry)
    }

    /// The size of a file with several names, of which only one carries it in the tree.
    fn linked_size(&mut self, file_id: u64) -> Option<u64> {
        if let Some(&known) = self.linked.get(&file_id) {
            return Some(known);
        }
        let names = self.tree.nodes_of(file_id);
        if names.len() < 2 {
            return None;
        }
        let sizes = names.iter().map(|&name| self.tree.own(name).logical);
        let size = sizes.fold(0, u64::saturating_add);
        self.linked.insert(file_id, size);
        Some(size)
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
                if self.is_away(child) {
                    self.away.insert(node);
                }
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

/// What the items of a plan take of the noted groups.
pub(super) struct Again {
    /// The noted groups, of the members that are found as noted.
    pub(super) groups: Vec<Group>,
    /// Items at the path of a member that are no longer as noted.
    pub(super) changed: HashSet<NodeId>,
    /// The groups of which something is taken.
    pub(super) taken: Vec<TakenGroup>,
    /// How many folders were listed for it.
    #[cfg(test)]
    pub(super) listed: usize,
}

pub(super) struct TakenGroup {
    /// The places in the plan of the items that take from it.
    pub(super) items: Vec<usize>,
    /// Of these the ones that hold a member or lie in one, but for folders to be zipped, whose
    /// archive is a copy. Each with where in the member it lies: nowhere if it holds the whole.
    pub(super) needs: Vec<(usize, Names)>,
    /// The members that stay as far as the tree tells, and if there are any `needs` can be found on
    /// the disk, the suggested one first. Those in a folder to be zipped come last: that is done
    /// after all the rest.
    pub(super) stays: Vec<NodeId>,
    /// Nothing stays, or what is taken is no longer as noted.
    pub(super) lost: bool,
}

impl Noted {
    /// Of `groups`, those with a member at, below or above one of `items`. `parent_of` is asked
    /// about each folder once or twice.
    pub(super) fn of<'g, L: Fn(u64) -> bool>(
        items: &[Item],
        groups: impl IntoIterator<Item = &'g Group>,
        parent_of: impl Fn(NodeId) -> Option<NodeId>,
        entries: &mut Entries<'_, L>,
    ) -> Self {
        let tree = entries.tree;
        let mut noted = Vec::new();
        let mut over = Over::new(tree.0, items, &parent_of);
        // Nothing takes from any group.
        let groups = groups.into_iter().take_while(|_| !items.is_empty());
        for group in groups {
            let there = |&node: &NodeId| still_there(&tree, group, node);
            let mut members = group.members.iter().copied().filter(there);
            if !members.any(|member| over.touches(member)) {
                continue;
            }
            let mut found = Vec::new();
            let mut keep = None;
            let placed = |&node: &NodeId| there(&node) && !tree.is_unplaced(node);
            for node in group.members.iter().copied().filter(placed) {
                if node == group.keep {
                    keep = Some(found.len());
                }
                found.push(Member {
                    path: owned(&tree.path(node)),
                    seen: entries.of(node),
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
        Self {
            groups: noted,
            hasher: entries.hasher.clone(),
        }
    }

    /// What finds the noted entries in `tree`. `lasting` tells whether an id stays with its file.
    pub(super) fn entries<'a, L: Fn(u64) -> bool>(
        &'a self,
        tree: &'a Tree,
        lasting: L,
    ) -> Entries<'a, L> {
        Entries::new(tree, lasting, &self.hasher)
    }

    /// How many groups are noted, and how many members.
    #[cfg(test)]
    pub(super) fn len(&self) -> (usize, usize) {
        let members = self.groups.iter().map(|group| group.members.len());
        (self.groups.len(), members.sum())
    }

    /// The noted members as the tree of `entries` has them now, and what `items` take of the
    /// groups. What is taken goes by path alone; what stays is only what is found as noted.
    /// `entries` has to be of the same hasher.
    pub(super) fn find<L: Fn(u64) -> bool>(
        &self,
        items: &[Item],
        entries: &mut Entries<'_, L>,
    ) -> Again {
        let tree = entries.tree.0;
        let taken = Paths::of(tree, items);
        let zipped = |item: usize| matches!(items[item].action, Action::Zip { .. });
        let mut folders = Folders::new(tree);
        let mut again = Again {
            groups: Vec::new(),
            changed: HashSet::new(),
            taken: Vec::new(),
            #[cfg(test)]
            listed: 0,
        };
        for noted in &self.groups {
            let mut members = Vec::new();
            let mut takes = Vec::new();
            let mut needs = Vec::new();
            let mut stays = Vec::new();
            let mut stays_zipped = Vec::new();
            let mut changed = false;
            for (index, member) in noted.members.iter().enumerate() {
                let over = taken.over(&member.path);
                takes.extend(over.nearest);
                takes.extend_from_slice(over.below);
                needs.extend(
                    over.nearest
                        .filter(|_| !over.itself)
                        .map(|n| (n, Vec::new())),
                );
                needs.extend(over.below.iter().map(|&item| {
                    let path = tree.path(items[item].node);
                    (item, owned(&path[member.path.len()..]))
                }));
                if !over.below.is_empty() {
                    // Out of which something is taken: it is no whole copy.
                    continue;
                }
                let found = folders.find(&member.path);
                let found =
                    found.filter(|&node| member.seen.is_some() && entries.of(node) == member.seen);
                match (found, over.nearest) {
                    (None, None) => {}
                    (None, Some(item)) => {
                        changed = true;
                        if over.itself {
                            again.changed.insert(items[item].node);
                        }
                    }
                    (Some(node), nearest) => {
                        let first = noted.keep == Some(index);
                        let kept = match nearest {
                            None => Some(&mut stays),
                            Some(item) => zipped(item).then_some(&mut stays_zipped),
                        };
                        for list in kept.into_iter().chain([&mut members]) {
                            list.insert(if first { 0 } else { list.len() }, node);
                        }
                    }
                }
            }
            stays.append(&mut stays_zipped);
            if !takes.is_empty() {
                takes.sort_unstable();
                takes.dedup();
                needs.retain(|&(item, _)| !zipped(item));
                needs.sort_unstable();
                needs.dedup();
                if !needs.is_empty() {
                    stays.retain(|&node| entries.can_be_found(node));
                }
                again.taken.push(TakenGroup {
                    items: takes,
                    needs,
                    lost: changed || stays.is_empty(),
                    stays,
                });
            }
            if let Some(&keep) = members.first() {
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
    /// The nearest item at the path or above it.
    nearest: Option<usize>,
    /// Whether that one has exactly this path.
    itself: bool,
    /// The items below the path.
    below: &'a [usize],
}

impl Paths {
    fn of(tree: &Tree, items: &[Item]) -> Self {
        let mut steps = vec![Step::default()];
        for (index, item) in items.iter().enumerate() {
            let mut at = 0;
            for name in tree.path(item.node) {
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
        let mut nearest = None;
        for name in path {
            let Some(&next) = step.next.get(name) else {
                return Taken {
                    nearest,
                    itself: false,
                    below: &[],
                };
            };
            step = &self.steps[next];
            nearest = step.item.or(nearest);
        }
        Taken {
            nearest,
            itself: step.item.is_some(),
            below: &step.below,
        }
    }
}

/// Entries found by their names, each folder listed once.
pub(super) struct Folders<'a> {
    tree: Counted<'a>,
    listed: HashMap<NodeId, HashMap<&'a [u8], Option<NodeId>>>,
}

impl<'a> Folders<'a> {
    pub(super) fn new(tree: &'a Tree) -> Self {
        Self {
            tree: Counted(tree),
            listed: HashMap::new(),
        }
    }

    fn find(&mut self, path: &[Vec<u8>]) -> Option<NodeId> {
        let (root, names) = path.split_first()?;
        let top = self.tree.root();
        let at_root = self.tree.name(top) == root;
        at_root.then(|| self.below(top, names))?
    }

    /// What lies at `names` below `folder`.
    pub(super) fn below(&mut self, folder: NodeId, names: &[Vec<u8>]) -> Option<NodeId> {
        let mut names = names.iter();
        names.try_fold(folder, |folder, name| self.child(folder, name))
    }

    /// `None` also where two entries have one name.
    pub(super) fn child(&mut self, folder: NodeId, name: &[u8]) -> Option<NodeId> {
        let tree = self.tree;
        let listed = self.listed.entry(folder).or_insert_with(|| {
            let mut listed = HashMap::new();
            // What has no place is all below one child of the root.
            let children = tree.children(folder);
            for child in children.filter(|&child| Some(child) != tree.orphans()) {
                listed
                    .entry(tree.0.name(child))
                    .and_modify(|found| *found = None)
                    .or_insert(Some(child));
            }
            listed
        });
        listed.get(name).copied().flatten()
    }
}
