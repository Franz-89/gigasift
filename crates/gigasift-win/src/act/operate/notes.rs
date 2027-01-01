//! Which entry is which member of a group of duplicates, noted when an operation starts, so that
//! the operation and a second review find it. A place in the tree says nothing about which file is
//! in it: a member is told by its path, and by what was there.

use std::collections::{HashMap, HashSet};
use std::iter;
use std::ops::Deref;
use std::sync::Arc;

use gigasift_actions::{Action, Item, Kind, State};
use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Group, Sums};

use super::{Names, Over, owned};
use crate::act::bin::is_taken_for_a_bin;
use crate::act::hooks::{Step as Reached, reached};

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
}

#[derive(Debug)]
struct NotedGroup {
    /// Its place in the list that it was noted from.
    index: usize,
    /// As it was found, without its members: they were told by ids of the tree of that moment.
    group: Group,
    /// The place in `members` of the one to keep.
    keep: Option<usize>,
    members: Vec<Member>,
}

#[derive(Debug)]
struct Member {
    path: Names,
    /// Where else its file is, by the other names of it that [`Entries::other_names`] tells.
    others: Vec<Names>,
    /// What it was when noted, as [`Sums`] tells it. `None` if the tree does not tell enough to
    /// know it again.
    seen: Option<u64>,
    /// Whether it was then still what the search saw, and so a copy.
    copy: bool,
}

/// What an entry is, as far as the tree tells.
#[derive(Clone, Copy, Debug)]
pub(super) struct Entry {
    kind: Kind,
    /// The size of a file, also where the tree gives it to another of its names.
    logical: u64,
    /// Of a file.
    modified: i64,
    /// The id of its file, where that stays with it.
    id: Option<u64>,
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

/// Tells entries of a tree, each folder gone through once.
pub(super) struct Entries<'a, L> {
    tree: Counted<'a>,
    lasting: L,
    until: Option<&'a Progress>,
    sums: Sums<'a, L>,
    /// How many entries each holds, `None` if one of them cannot be known again.
    folders: HashMap<NodeId, Option<u64>>,
    /// Of those, the ones that hold something only in the cloud.
    away: HashSet<NodeId>,
    /// Whether all of the tree lies in a Bin.
    all_binned: bool,
    /// Whether it is on a share.
    shared: bool,
    /// The folders asked about so far, each with whether it lies in a Bin.
    binned: HashMap<NodeId, bool>,
}

impl<'a, L: Fn(u64) -> bool + Copy> Entries<'a, L> {
    /// `all_binned` is whether what was scanned lies in a Bin itself, `shared` whether it is on
    /// a share.
    pub(super) fn new(tree: &'a Tree, lasting: L, all_binned: bool, shared: bool) -> Self {
        Self {
            tree: Counted(tree),
            lasting,
            until: None,
            sums: Sums::new(tree, lasting),
            folders: HashMap::new(),
            away: HashSet::new(),
            all_binned,
            shared,
            binned: HashMap::new(),
        }
    }

    /// From now on, whoever goes through these entries stops where it is once `progress` is
    /// cancelled, and an entry not told by then is one that nobody knows. With `None` here all goes
    /// to the end again.
    pub(super) fn stop_with(&mut self, progress: Option<&'a Progress>) {
        self.until = progress;
        self.sums.stop_with(progress);
    }

    /// Whether to go on, as it is each time this is asked.
    pub(super) fn go_on(&self) -> impl Fn() -> bool + Copy + use<'a, L> {
        let until = self.until;
        move || !until.is_some_and(Progress::is_cancelled)
    }

    /// Whether the tree still has the member at `place` as the search saw it. This alone says so,
    /// for all who ask which copies stay.
    pub(super) fn is_as_seen(&mut self, group: &Group, place: usize) -> bool {
        group.is_as_seen(place, &mut self.sums)
    }

    /// Whether `node` is or lies in a Bin, and so is no copy that stays, for all who ask: the Bin
    /// can be emptied any time, by Windows or by a network disk. Any folder with the name of one is
    /// taken for it, as nobody tells where in a share a volume starts.
    pub(super) fn is_in_a_bin(&mut self, node: NodeId) -> bool {
        if self.all_binned {
            return true;
        }
        let tree = self.tree;
        let mut way = Vec::new();
        let mut at = Some(node);
        let found = loop {
            let Some(node) = at else { break false };
            if let Some(&known) = self.binned.get(&node) {
                break known;
            }
            if tree.flags(node).contains(Flags::DIRECTORY) {
                way.push(node);
                if is_taken_for_a_bin(tree.name(node), self.shared) {
                    break true;
                }
            }
            at = tree.parent(node);
        };
        self.binned
            .extend(way.into_iter().map(|node| (node, found)));
        found
    }

    /// The other names of the file at `node` that keep its content if this one goes, and that the
    /// look at the disk can find. Where ids do not last there are none: there a name says nothing
    /// about which file it is.
    pub(super) fn other_names(&mut self, node: NodeId) -> Vec<NodeId> {
        let tree = self.tree;
        let flags = tree.flags(node);
        let file_id = tree.file_id(node);
        if flags.contains(Flags::DIRECTORY) || flags.contains(Flags::LINK) {
            return Vec::new();
        }
        let mut names = tree.nodes_of(file_id);
        names.retain(|&name| name != node);
        if names.is_empty() || !(self.lasting)(file_id) {
            return Vec::new();
        }
        names.retain(|&name| {
            !tree.is_unplaced(name)
                && !tree.flags(name).contains(Flags::CLOUD)
                && !self.is_in_a_bin(name)
        });
        names
    }

    /// What says whether another tree has the same at the same path. `None` if this one does not
    /// tell enough to know it again.
    fn known_by(&mut self, node: NodeId) -> Option<u64> {
        self.below(node)?;
        self.sums.of(node)
    }

    /// Whether the look at the disk before an item goes can find `node` at all. What the tree says
    /// is only in the cloud, or cannot be known again, or has no place, is never found, so it does
    /// not count as a copy that stays for what needs that look: the user is told, and decides.
    pub(super) fn can_be_found(&mut self, node: NodeId) -> bool {
        let known = !self.tree.is_unplaced(node) && self.below(node).is_some();
        known && !self.is_away(node)
    }

    /// Whether `node`, whose folder was gone through, is or holds something only in the cloud.
    fn is_away(&self, node: NodeId) -> bool {
        self.tree.flags(node).contains(Flags::CLOUD) || self.away.contains(&node)
    }

    /// How many entries lie below `node`, `None` if it or one of them cannot be known again, or if
    /// it was stopped.
    pub(super) fn below(&mut self, node: NodeId) -> Option<u64> {
        match self.own(node)?.kind {
            Kind::Directory => self.holds(node),
            Kind::File | Kind::Link => Some(0),
        }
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
        };
        // The size and date of folders and links say nothing.
        if kind != Kind::File {
            return Some(entry);
        }
        entry.modified = self.tree.own(node).modified;
        entry.logical = self.sums.size(node);
        // Without an id, neither a name of a file that has others nor one of no known date could
        // be told from another file. All its names but one are marked, so only that one asks for
        // the others.
        let others = || flags.contains(Flags::EXTRA_NAME) || self.tree.nodes_of(file_id).len() > 1;
        let told = entry.id.is_some() || (entry.modified != i64::MIN && !others());
        told.then_some(entry)
    }

    fn holds(&mut self, folder: NodeId) -> Option<u64> {
        if let Some(&known) = self.folders.get(&folder) {
            return known;
        }
        let tree = self.tree;
        let go_on = self.go_on();
        let placed = |&node: &NodeId| Some(node) != tree.orphans();
        // Each folder before those it holds.
        let mut order = vec![folder];
        let mut next = 0;
        while let Some(&node) = order.get(next) {
            if !go_on() {
                return None;
            }
            for child in tree.children(node).filter(placed) {
                // One folder can hold millions of files itself.
                if !go_on() {
                    return None;
                }
                let flags = tree.flags(child);
                if flags.contains(Flags::DIRECTORY) && !self.folders.contains_key(&child) {
                    order.push(child);
                }
            }
            next += 1;
        }
        for &node in order.iter().rev() {
            if !go_on() {
                return None;
            }
            let mut count = Some(0u64);
            for child in tree.children(node).filter(placed) {
                if !go_on() {
                    return None;
                }
                if self.is_away(child) {
                    self.away.insert(node);
                }
                let entry = self.own(child);
                let below = match tree.flags(child).contains(Flags::DIRECTORY) {
                    true => self.folders.get(&child).copied().flatten(),
                    false => Some(0),
                };
                let below = entry.and(below);
                count = count.zip(below).map(|(count, below)| count + 1 + below);
            }
            self.folders.insert(node, count);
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
    /// How many files of copies were sorted by size for it.
    #[cfg(test)]
    pub(super) sized: usize,
}

/// How many files of a copy an item in a changed folder needs one by one at most: of more, it needs
/// the whole copy. It bounds the memory too, for each item and group and not for all items together:
/// at most this many references to lists of names until the item goes, and to what was found until
/// the operation is let go. The names and the finds themselves are there once for all.
pub(super) const LIKES: usize = 100;

pub(super) struct TakenGroup {
    /// The place of the group in the list that it was noted from.
    pub(super) index: usize,
    /// The places in the plan of the items that take from it.
    pub(super) items: Vec<usize>,
    /// The paths of the members that they are, hold or lie in. Only of a group that is lost.
    pub(super) members: Vec<Names>,
    /// Of the items the ones that hold a member or lie in one, or are another name of one, but for
    /// folders to be zipped, whose archive is a copy. Each with where in the copy its like is, or
    /// all that may be: nowhere if it needs the whole. These may be found in different copies: each
    /// content stays somewhere, and nobody promised a folder that has them together.
    pub(super) needs: Vec<(usize, Arc<[Names]>)>,
    /// The members that stay as far as the tree tells, and if there are any `needs` can be found on
    /// the disk, the suggested one first. Those in a folder to be zipped come last: that is done
    /// after all the rest. A file is there once for each of its names that stays.
    pub(super) stays: Vec<NodeId>,
    /// Nothing stays, or what is taken is no longer as noted.
    pub(super) lost: bool,
}

impl Noted {
    /// Of `groups`, those with a member at, below or above one of `items`, by any name of it.
    /// `parent_of` is asked about each folder once or twice. Once `entries` are stopped it goes no
    /// further.
    pub(super) fn of<'g, L: Fn(u64) -> bool + Copy>(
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
        let go_on = entries.go_on();
        let groups = groups.take_while(|_| go_on());
        for (index, group) in groups.enumerate() {
            // What a changed member is part of is taken from too, though it is no copy.
            let members = group.members.iter().copied().enumerate();
            let there = members.filter(|&(_, node)| tree.contains(node));
            let mut touched = |node| {
                let mut others = || entries.other_names(node);
                over.touches(node) || others().into_iter().any(|name| over.touches(name))
            };
            let mut asked = there.clone().take_while(|_| go_on());
            if !asked.any(|(_, member)| touched(member)) {
                continue;
            }
            let mut found = Vec::new();
            let mut keep = None;
            let there = there.take_while(|_| go_on());
            for (place, node) in there.filter(|&(_, node)| !tree.is_unplaced(node)) {
                if node == group.keep {
                    keep = Some(found.len());
                }
                let others = entries.other_names(node).into_iter();
                found.push(Member {
                    path: owned(&tree.path(node)),
                    others: others.map(|name| owned(&tree.path(name))).collect(),
                    seen: entries.known_by(node),
                    copy: entries.is_as_seen(group, place),
                });
            }
            noted.push(NotedGroup {
                index,
                group: Group {
                    members: Vec::new(),
                    seen: Vec::new(),
                    ..group.clone()
                },
                keep,
                members: found,
            });
        }
        Self { groups: noted }
    }

    /// How many groups are noted, and how many members.
    #[cfg(test)]
    pub(super) fn len(&self) -> (usize, usize) {
        let members = self.groups.iter().map(|group| group.members.len());
        (self.groups.len(), members.sum())
    }

    /// The noted members as the tree of `entries` has them now, and what `items` take of the
    /// groups. What is taken goes by path alone; what stays is only what is found as noted. Once
    /// `entries` are stopped it goes no further, and what it returns is of no use.
    pub(super) fn find<L: Fn(u64) -> bool + Copy>(
        &self,
        items: &[Item],
        entries: &mut Entries<'_, L>,
    ) -> Again {
        let go_on = entries.go_on();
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
            #[cfg(test)]
            sized: 0,
        };
        let whole: Arc<[Names]> = Arc::new([Vec::new()]);
        for noted in self.groups.iter().take_while(|_| go_on()) {
            let mut members = Vec::new();
            let mut seen = Vec::new();
            let mut takes = Vec::new();
            let mut needs = Vec::new();
            // Items in a member that is not as the search saw it.
            let mut loose = Vec::new();
            let mut stays = Vec::new();
            let mut stays_zipped = Vec::new();
            let mut changed = false;
            // The paths that something is taken of.
            let mut parts = Vec::new();
            // Items at the path of a member that they no longer are, and whether any member is
            // still there as noted.
            let mut no_longer = Vec::new();
            let mut any_there = false;
            let named = noted
                .members
                .iter()
                .enumerate()
                .flat_map(|(index, member)| {
                    let others = member
                        .others
                        .iter()
                        .map(move |path| (index, member, path, false));
                    iter::once((index, member, &member.path, true)).chain(others)
                });
            // The last member that is in `members`, by the first of its names that was found.
            let mut last = None;
            for (index, member, path, recorded) in named.take_while(|_| go_on()) {
                let over = taken.over(path);
                takes.extend(over.nearest);
                takes.extend_from_slice(over.below);
                if over.nearest.is_some() || !over.below.is_empty() {
                    parts.push(path);
                }
                // Chosen by the name that the search told it is read against a copy.
                let read = over.itself && recorded;
                needs.extend(
                    over.nearest
                        .filter(|_| !read)
                        .map(|n| (n, Arc::clone(&whole))),
                );
                // In a folder that is as the search saw it, the item is what its like in the copy
                // is. In any other its name says nothing about its content. A change after the
                // operation does not matter: a second review only has the items that are still
                // what they were then.
                match member.copy {
                    true => needs.extend(over.below.iter().take_while(|_| go_on()).map(|&item| {
                        let inside = tree.path(items[item].node);
                        let like = owned(&inside[path.len()..]);
                        (item, Arc::from([like]))
                    })),
                    false => loose.extend_from_slice(over.below),
                }
                let found = folders.find(path);
                let found = found.zip(member.seen);
                let found = found.filter(|&(node, seen)| entries.known_by(node) == Some(seen));
                let found = found.filter(|&(node, _)| recorded || entries.can_be_found(node));
                // Out of which something is taken: it is no whole copy.
                let whole = over.below.is_empty();
                match (found, over.nearest) {
                    (None, _) if !whole => {}
                    (None, None) => {}
                    (None, Some(item)) => {
                        changed = true;
                        if read {
                            no_longer.push(items[item].node);
                        }
                    }
                    // Of the content of the group nothing goes with it, but it was chosen as one of
                    // its copies.
                    (Some((node, _)), _) if !member.copy => {
                        if read && whole {
                            changed = true;
                            no_longer.push(node);
                        }
                    }
                    (Some((node, sum)), nearest) => {
                        // Still what an item can be, but no copy that stays.
                        let binned = entries.is_in_a_bin(node);
                        any_there |= !binned;
                        let first = noted.keep == Some(index);
                        let kept = match nearest {
                            _ if !whole || binned => None,
                            None => Some(&mut stays),
                            Some(item) => zipped(item).then_some(&mut stays_zipped),
                        };
                        if let Some(list) = kept {
                            list.insert(if first { 0 } else { list.len() }, node);
                        }
                        if last.replace(index) != Some(index) {
                            members.insert(if first { 0 } else { members.len() }, node);
                            seen.insert(if first { 0 } else { seen.len() }, sum);
                            // Names that the file was given since.
                            let mut new = entries.other_names(node);
                            new.retain(|&name| {
                                let path = owned(&tree.path(name));
                                let over = taken.over(&path);
                                let known = path == member.path || member.others.contains(&path);
                                !known && over.nearest.is_none()
                            });
                            stays.extend(new);
                        }
                    }
                }
            }
            // With none of the others there it is the last of what the search found, and refused
            // for its change it could never go.
            if any_there {
                again.changed.extend(no_longer);
            }
            stays.append(&mut stays_zipped);
            if !takes.is_empty() {
                takes.sort_unstable();
                takes.dedup();
                needs.retain(|&(item, _)| !zipped(item));
                loose.retain(|&item| !zipped(item));
                // A copy with anything only in the cloud is no whole one, also if it is not what
                // the item needs: at worst the user is told of a loss that is none.
                if !needs.is_empty() || !loose.is_empty() {
                    stays.retain(|&node| entries.can_be_found(node));
                }
                if let Some(&copy) = stays.first().filter(|_| !loose.is_empty()) {
                    // The copies are all as the search saw them, and so have the same.
                    let mut sizes = BySize::new(tree, copy, entries);
                    #[cfg(test)]
                    {
                        again.sized += sizes.files.values().map(Vec::len).sum::<usize>();
                    }
                    for item in loose.into_iter().take_while(|_| go_on()) {
                        match sizes.likes(tree, items[item].node, entries) {
                            Some(likes) => needs.extend(likes.into_iter().map(|same| (item, same))),
                            None => needs.push((item, Arc::clone(&whole))),
                        }
                        reached(Reached::NeedNoted);
                    }
                }
                needs.sort_unstable();
                needs.dedup();
                let lost = changed || stays.is_empty();
                again.taken.push(TakenGroup {
                    index: noted.index,
                    items: takes,
                    members: parts.into_iter().filter(|_| lost).cloned().collect(),
                    needs,
                    lost,
                    stays,
                });
            }
            if let Some(&keep) = members.first() {
                again.groups.push(Group {
                    tree: tree.number(),
                    members,
                    seen,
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

/// The files of a copy by their size.
struct BySize {
    copy: NodeId,
    files: HashMap<u64, Vec<NodeId>>,
    /// Where in the copy those of one size are, for all items that ask for it.
    places: HashMap<u64, Arc<[Names]>>,
}

impl BySize {
    fn new<L: Fn(u64) -> bool + Copy>(
        tree: &Tree,
        copy: NodeId,
        entries: &mut Entries<'_, L>,
    ) -> Self {
        let mut files: HashMap<u64, Vec<NodeId>> = HashMap::new();
        let go_on = entries.go_on();
        for file in files_of(tree, copy).take_while(|_| go_on()) {
            files.entry(entries.sums.size(file)).or_default().push(file);
            reached(Reached::CopySorted);
        }
        Self {
            copy,
            files,
            places: HashMap::new(),
        }
    }

    /// Where in the copy the files are that can have the content of a file of `item`: what still
    /// has a content that the search saw has the size of its like. With an empty file nothing is
    /// lost. One list for each size, `None` if they are too many.
    fn likes<L: Fn(u64) -> bool + Copy>(
        &mut self,
        tree: &Tree,
        item: NodeId,
        entries: &mut Entries<'_, L>,
    ) -> Option<Vec<Arc<[Names]>>> {
        let go_on = entries.go_on();
        let sizes: HashSet<u64> = files_of(tree, item)
            .take_while(|_| go_on())
            .map(|file| entries.sums.size(file))
            .filter(|size| *size > 0 && self.files.contains_key(size))
            .collect();
        let files: usize = sizes.iter().map(|size| self.files[size].len()).sum();
        if files > LIKES {
            return None;
        }
        let above = tree.path(self.copy).len();
        let below = |&like: &NodeId| owned(&tree.path(like)[above..]);
        let lists = sizes.into_iter().map(|size| {
            let list = self.places.entry(size);
            Arc::clone(list.or_insert_with(|| self.files[&size].iter().map(below).collect()))
        });
        Some(lists.collect())
    }
}

/// The files at and below a node.
fn files_of(tree: &Tree, top: NodeId) -> impl Iterator<Item = NodeId> {
    let mut left = vec![top];
    iter::from_fn(move || {
        while let Some(node) = left.pop() {
            let flags = tree.flags(node);
            if flags.contains(Flags::DIRECTORY) {
                left.extend(tree.children(node));
            } else if !flags.contains(Flags::LINK) {
                return Some(node);
            }
        }
        None
    })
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
