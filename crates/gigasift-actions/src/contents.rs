//! What an item should be and hold, from the tree, against what the disk has.
//!
//! An entry is approved only if the tree has it at the same place and it looks
//! the same. What the disk no longer has is no problem: less is then taken than
//! was approved, never more.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::platform::{Entry, Kind, Size, State};

/// Logical sizes of files with several names, by file id, so that the names of
/// each are gone through once.
pub(crate) type LinkedSizes = HashMap<u64, u64>;

/// The state the scan saw of a node.
pub(crate) fn scanned(tree: &Tree, node: NodeId, linked: &mut LinkedSizes) -> State {
    let flags = tree.flags(node);
    let file_id = tree.file_id(node);
    let own = tree.own(node);
    // Only one name of a file carries its size.
    let logical = if flags.contains(Flags::EXTRA_NAME) {
        *linked.entry(file_id).or_insert_with(|| {
            let names = tree.nodes_of(file_id).into_iter();
            names
                .map(|name| tree.own(name).logical)
                .fold(0, u64::saturating_add)
        })
    } else {
        own.logical
    };
    let kind = if flags.contains(Flags::LINK) {
        Kind::Link
    } else if flags.contains(Flags::DIRECTORY) {
        Kind::Directory
    } else {
        Kind::File
    };
    State {
        file_id,
        kind,
        logical,
        modified: own.modified,
        cloud: flags.contains(Flags::CLOUD),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Difference {
    /// Another item is there.
    Replaced,
    /// The same file, written to.
    Changed,
}

/// How what was found differs from what was scanned. The size and date of
/// folders and links are not compared, as they change by themselves or say
/// nothing about the content.
pub(crate) fn difference(
    scanned: &State,
    found: &State,
    lasting_id: impl Fn(u64) -> bool,
) -> Option<Difference> {
    if scanned.kind != found.kind
        || (lasting_id(scanned.file_id) && scanned.file_id != found.file_id)
    {
        return Some(Difference::Replaced);
    }
    // What was on this disk and is not any more was changed by someone.
    let sent_away = found.cloud && !scanned.cloud;
    let written = scanned.logical != found.logical || scanned.modified != found.modified;
    // With neither a date nor an id, another file of this size would pass.
    let nameless = scanned.modified == i64::MIN && !lasting_id(scanned.file_id);
    let file_changed = scanned.kind == Kind::File && (written || nameless);
    (sent_away || file_changed).then_some(Difference::Changed)
}

/// Finds entries that share their name with another in the same folder, as a
/// damaged or altered saved scan can have: a protected node could then have a
/// double that is not protected. Each folder is gone through once.
#[derive(Default)]
pub(crate) struct Doubles {
    checked: HashSet<NodeId>,
    doubled: HashSet<NodeId>,
}

impl Doubles {
    /// Whether the node or any folder around it has a double.
    pub(crate) fn on_path(&mut self, tree: &Tree, node: NodeId) -> bool {
        let mut at = node;
        while let Some(parent) = tree.parent(at) {
            if self.checked.insert(parent) {
                let mut named = HashMap::new();
                // The synthetic node is no entry of the disk, and a real one can
                // have its name.
                let children = tree.children(parent);
                for child in children.filter(|&child| Some(child) != tree.orphans()) {
                    if let Some(first) = named.insert(tree.name(child), child) {
                        self.doubled.extend([first, child]);
                    }
                }
            }
            if self.doubled.contains(&at) {
                return true;
            }
            at = parent;
        }
        false
    }
}

/// Everything the tree has below one folder, each known by a hash of its path.
/// The key is new every time, so that names cannot be made to collide.
pub(crate) struct Expected {
    hasher: RandomState,
    entries: HashMap<u64, State>,
}

impl Expected {
    /// The nodes of `left_out` and what they hold are not expected. `None` if
    /// two entries have one path, as in a damaged saved scan: which of them the
    /// disk has could not be told.
    pub(crate) fn new(
        tree: &Tree,
        folder: NodeId,
        left_out: &HashSet<NodeId>,
        linked: &mut LinkedSizes,
    ) -> Option<Self> {
        let hasher = RandomState::new();
        let mut entries = HashMap::new();
        let mut to_visit = vec![(folder, 0)];
        while let Some((folder, path)) = to_visit.pop() {
            for child in tree.children(folder) {
                if left_out.contains(&child) {
                    continue;
                }
                let path = hasher.hash_one((path, tree.name(child)));
                if entries.insert(path, scanned(tree, child, linked)).is_some() {
                    return None;
                }
                to_visit.push((child, path));
            }
        }
        Some(Self { hasher, entries })
    }

    /// How many entries the tree has below the folder.
    pub(crate) fn len(&self) -> u64 {
        self.entries.len() as u64
    }
}

/// Why an entry on the disk is not approved.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mismatch {
    /// The tree has nothing there.
    Unexpected,
    /// The tree has something else there.
    Changed,
}

/// Checks the entries of one listing, in its order, and measures them.
pub(crate) struct Walk<'a> {
    expected: &'a Expected,
    /// Of the entries approved, as the disk has them.
    summary: Summary,
    /// The same with the ids the scan gave, to compare with another tree.
    as_scanned: Summary,
    /// By the number of the entry: the path hash and length of the folders
    /// approved, `None` for anything else.
    folders: Vec<Option<(u64, u64)>>,
    size: Size,
}

impl<'a> Walk<'a> {
    /// `top` is the state of the folder itself.
    pub(crate) fn new(expected: &'a Expected, top: &State) -> Self {
        Self {
            expected,
            summary: Summary::new(expected.hasher.clone()),
            as_scanned: Summary::new(expected.hasher.clone()),
            folders: vec![Some((0, 0))],
            size: Size {
                logical: top.logical,
                entries: 1,
                longest: 0,
                cloud: top.cloud,
            },
        }
    }

    /// Every entry of the listing must be given, approved or not, as later ones
    /// name their folder by its number.
    pub(crate) fn check(
        &mut self,
        entry: &Entry<'_>,
        lasting_id: impl Fn(u64) -> bool,
    ) -> Result<(), Mismatch> {
        let folder = usize::try_from(entry.folder).ok();
        let folder = folder.and_then(|at| self.folders.get(at).copied().flatten());
        self.folders.push(None);
        let (above, length) = folder.ok_or(Mismatch::Unexpected)?;
        let path = self.expected.hasher.hash_one((above, entry.name));
        let scanned = self.expected.entries.get(&path);
        let scanned = scanned.ok_or(Mismatch::Unexpected)?;
        if difference(scanned, &entry.state, &lasting_id).is_some() {
            return Err(Mismatch::Changed);
        }

        let separator = u64::from(entry.folder != 0);
        let length = length + separator + entry.name.len() as u64;
        if entry.state.kind == Kind::Directory
            && let Some(last) = self.folders.last_mut()
        {
            *last = Some((path, length));
        }
        self.size.logical = self.size.logical.saturating_add(entry.state.logical);
        self.size.entries += 1;
        self.size.cloud |= entry.state.cloud;
        self.size.longest = self.size.longest.max(length);
        let found = self.summary.entry(path, &entry.state, &lasting_id);
        self.summary.add(found, entry.state.cloud);
        let as_scanned = State {
            file_id: scanned.file_id,
            ..entry.state
        };
        let as_scanned = self.summary.entry(path, &as_scanned, lasting_id);
        self.as_scanned.add(as_scanned, false);
        Ok(())
    }

    pub(crate) fn summary(&self) -> &Summary {
        &self.summary
    }

    pub(crate) fn as_scanned(&self) -> &Summary {
        &self.as_scanned
    }

    /// Of the folder and the entries approved.
    pub(crate) fn size(&self) -> Size {
        self.size
    }
}

/// All a folder holds, in little room and whatever the order it is listed in: to
/// tell later whether it is still the same. Of an entry it keeps the path, the
/// kind, the id where it lasts, and the size and date of a file: those of folders
/// and links change by themselves or say nothing about the content.
#[derive(Clone, Debug)]
pub(crate) struct Summary {
    /// New every time, so that names cannot be made to collide.
    key: RandomState,
    sum: u64,
    count: u64,
    /// Entries only in the cloud.
    cloud: u64,
}

impl Summary {
    fn new(key: RandomState) -> Self {
        Self {
            key,
            sum: 0,
            count: 0,
            cloud: 0,
        }
    }

    /// One number for all that is compared of an entry at a path.
    fn entry(&self, path: u64, state: &State, lasting_id: impl Fn(u64) -> bool) -> u64 {
        let id = lasting_id(state.file_id).then_some(state.file_id);
        let file = (state.kind == Kind::File).then_some((state.logical, state.modified));
        self.key.hash_one((path, state.kind, id, file))
    }

    fn add(&mut self, entry: u64, cloud: bool) {
        self.sum = self.sum.wrapping_add(entry);
        self.count += 1;
        self.cloud += u64::from(cloud);
    }

    /// How many entries it was taken of.
    pub(crate) fn count(&self) -> u64 {
        self.count
    }

    /// Whether two listings of the disk gave the same.
    fn same_listing(&self, other: &Self) -> bool {
        (self.sum, self.count, self.cloud) == (other.sum, other.count, other.cloud)
    }

    /// Whether the tree has below this folder what the summary was taken of.
    /// What is only in the cloud is left out: the flag of a scan means something
    /// else.
    pub(crate) fn matches_tree(
        &self,
        tree: &Tree,
        folder: NodeId,
        lasting_id: impl Fn(u64) -> bool,
        linked: &mut LinkedSizes,
    ) -> bool {
        let mut now = Self::new(self.key.clone());
        let mut to_visit = vec![(folder, 0)];
        while let Some((folder, above)) = to_visit.pop() {
            for child in tree.children(folder) {
                let path = self.key.hash_one((above, tree.name(child)));
                let state = scanned(tree, child, linked);
                now.add(now.entry(path, &state, &lasting_id), false);
                to_visit.push((child, path));
            }
        }
        (now.sum, now.count) == (self.sum, self.count)
    }
}

/// The entries of one listing or deletion of a folder whose summary was taken.
struct Numbered {
    /// By the number of the entry: the path hash of the folders accepted, `None`
    /// for anything else.
    folders: Vec<Option<u64>>,
}

impl Numbered {
    fn new() -> Self {
        Self {
            folders: vec![Some(0)],
        }
    }

    /// Every entry must be given, as later ones name their folder by its number.
    fn take(
        &mut self,
        summary: &Summary,
        entry: &Entry<'_>,
        lasting_id: impl Fn(u64) -> bool,
        accept: impl FnOnce(u64) -> bool,
    ) -> bool {
        let folder = usize::try_from(entry.folder).ok();
        let above = folder.and_then(|at| self.folders.get(at).copied().flatten());
        let number = self.folders.len();
        self.folders.push(None);
        let Some(above) = above else {
            return false;
        };
        let path = summary.key.hash_one((above, entry.name));
        let accepted = accept(summary.entry(path, &entry.state, lasting_id));
        if accepted && entry.state.kind == Kind::Directory {
            self.folders[number] = Some(path);
        }
        accepted
    }
}

/// Compares a folder with the summary taken of it, and then approves only what
/// the comparison saw.
pub(crate) struct Again<'a> {
    before: &'a Summary,
    now: Summary,
    /// Each entry listed, with whether it was only in the cloud.
    seen: HashSet<(u64, bool)>,
    listing: Numbered,
    deletion: Numbered,
}

impl<'a> Again<'a> {
    pub(crate) fn new(before: &'a Summary) -> Self {
        Self {
            before,
            now: Summary::new(before.key.clone()),
            seen: HashSet::new(),
            listing: Numbered::new(),
            deletion: Numbered::new(),
        }
    }

    /// Takes an entry of the listing. `false` if it names a folder that was not
    /// listed.
    pub(crate) fn list(&mut self, entry: &Entry<'_>, lasting_id: impl Fn(u64) -> bool) -> bool {
        let (now, seen) = (&mut self.now, &mut self.seen);
        let cloud = entry.state.cloud;
        self.listing.take(self.before, entry, lasting_id, |found| {
            seen.insert((found, cloud));
            now.add(found, cloud);
            true
        })
    }

    /// Whether the listing gave what the summary was taken of, no more and no
    /// less.
    pub(crate) fn same(&self) -> bool {
        self.now.same_listing(self.before)
    }

    /// Takes an entry about to be deleted: whether the listing saw it.
    pub(crate) fn approve(&mut self, entry: &Entry<'_>, lasting_id: impl Fn(u64) -> bool) -> bool {
        let (seen, cloud) = (&self.seen, entry.state.cloud);
        self.deletion.take(self.before, entry, lasting_id, |found| {
            seen.contains(&(found, cloud))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_listings_with_one_sum_and_different_counts_are_not_the_same() {
        let mut one = Summary::new(RandomState::new());
        let mut two = one.clone();
        one.add(5, false);
        two.add(2, false);
        two.add(3, false);

        assert!(!one.same_listing(&two));
    }
}
