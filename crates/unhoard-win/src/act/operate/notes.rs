//! Which entry is which member of a group of duplicates, noted by the first operation so that a
//! second review finds it again. A place in the tree says nothing about which file is in it: a
//! member is told by its path, and by what was there.

use std::collections::{HashMap, HashSet};

use unhoard_actions::Item;
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::Group;

use super::{Names, Over, owned};
use crate::walk::INVENTED_MIN;

/// The groups that an item set aside takes from.
#[derive(Debug)]
pub(super) struct Noted {
    groups: Vec<NotedGroup>,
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
    seen: Entry,
    /// The id of its file, where that stays with it.
    id: Option<u64>,
}

/// What an entry is, as far as the tree tells.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Entry {
    folder: bool,
    link: bool,
    /// The size of a file, or of all that a folder holds.
    logical: u64,
    /// Of a file.
    modified: i64,
    /// How many files and folders a folder holds.
    holds: (u64, u64),
}

impl Entry {
    fn of(tree: &Tree, node: NodeId) -> Self {
        let totals = tree.totals(node);
        let flags = tree.flags(node);
        let folder = flags.contains(Flags::DIRECTORY);
        Self {
            folder,
            link: flags.contains(Flags::LINK),
            logical: totals.logical,
            modified: if folder { 0 } else { totals.newest },
            holds: match folder {
                true => (totals.files, totals.dirs),
                false => (0, 0),
            },
        }
    }
}

impl Member {
    /// Whether what the tree has at its path is it.
    fn is(&self, tree: &Tree, node: NodeId) -> bool {
        let now = Entry::of(tree, node);
        let file_id = tree.file_id(node);
        let id = self.id.filter(|_| file_id < INVENTED_MIN);
        // Without an id, a file of no known date could be any other of its size.
        let told = id.is_some() || now.folder || now.modified != i64::MIN;
        !tree.is_unplaced(node) && now == self.seen && id.is_none_or(|id| id == file_id) && told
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
}

impl Noted {
    /// Of `groups`, those with a member at, below or above one of `set_aside`. `lasting` tells
    /// whether an id stays with its file, and `parent_of` is asked about each folder once.
    pub(super) fn of(
        tree: &Tree,
        set_aside: &[Item],
        groups: &[Group],
        lasting: impl Fn(u64) -> bool,
        parent_of: impl Fn(NodeId) -> Option<NodeId>,
    ) -> Self {
        if set_aside.is_empty() {
            return Self { groups: Vec::new() };
        }
        let mut over = Over::new(tree, set_aside, parent_of);
        let mut noted = Vec::new();
        for group in groups {
            let mut members = group.members.iter().copied();
            if !members.any(|member| tree.contains(member) && over.touches(member)) {
                continue;
            }
            let mut found = Vec::new();
            let mut keep = None;
            for &node in group.members.iter().filter(|&&node| tree.contains(node)) {
                if node == group.keep {
                    keep = Some(found.len());
                }
                let file_id = tree.file_id(node);
                found.push(Member {
                    path: owned(&tree.path(node)),
                    seen: Entry::of(tree, node),
                    id: lasting(file_id).then_some(file_id),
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
        Self { groups: noted }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.groups.len()
    }

    /// The noted members as `tree` has them now, and what `items` take of the groups. What is
    /// taken goes by path alone; what stays is only what is found as noted.
    pub(super) fn find(&self, tree: &Tree, items: &[Item]) -> Again {
        let taken = Paths::of(tree, items);
        let mut folders = Folders::default();
        let mut again = Again {
            groups: Vec::new(),
            changed: HashSet::new(),
            lost: Vec::new(),
        };
        for noted in &self.groups {
            let mut members = Vec::new();
            let mut keep = None;
            let mut takes = Vec::new();
            let mut stays = false;
            let mut changed = false;
            for (index, member) in noted.members.iter().enumerate() {
                let found = folders.find(tree, &member.path);
                let found = found.filter(|&node| member.is(tree, node));
                let over = taken.over(&member.path);
                takes.extend_from_slice(over.takes);
                stays |= found.is_some() && over.takes.is_empty();
                match found {
                    Some(node) => {
                        if noted.keep == Some(index) {
                            keep = Some(node);
                        }
                        members.push(node);
                    }
                    None => {
                        if let Some(item) = over.itself {
                            changed = true;
                            again.changed.insert(items[item].node);
                        }
                    }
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
        again
    }
}

/// The paths of the items of a plan, name by name.
struct Paths {
    steps: Vec<Step>,
}

#[derive(Default)]
struct Step {
    next: HashMap<Vec<u8>, usize>,
    /// The item with this path, by its place in the plan.
    item: Option<usize>,
    /// The items below it.
    below: Vec<usize>,
}

/// What the items of a plan take of one path.
struct Taken<'a> {
    /// The item with exactly this path.
    itself: Option<usize>,
    /// The item at or above it, or those below.
    takes: &'a [usize],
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
        for (depth, name) in path.iter().enumerate() {
            let Some(&next) = step.next.get(name) else {
                return Taken {
                    itself: None,
                    takes: &[],
                };
            };
            step = &self.steps[next];
            if let Some(item) = &step.item {
                return Taken {
                    itself: (depth + 1 == path.len()).then_some(*item),
                    takes: std::slice::from_ref(item),
                };
            }
        }
        Taken {
            itself: None,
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
                for child in children.filter(|&child| !tree.is_unplaced(child)) {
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
