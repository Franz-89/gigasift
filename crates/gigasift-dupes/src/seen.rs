//! What an entry of a tree is in one short number, to tell later whether it is still what a
//! search saw.

use std::collections::HashMap;

use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use crate::Group;

impl Group {
    /// Whether the member at `place` in the list is still what the search saw there, as far as
    /// the tree of `sums` tells: the tree of the search, whatever was read again into it since.
    ///
    /// A member that is not may have any other content by now, and is no copy. One that is can
    /// still have been written to with its size and date kept, to the second, which no tree tells.
    /// `false` also for a place that the list does not have.
    pub fn is_as_seen<L: Fn(u64) -> bool>(&self, place: usize, sums: &mut Sums<'_, L>) -> bool {
        match (self.members.get(place), self.seen.get(place)) {
            (Some(&member), Some(&seen)) => sums.of(member) == Some(seen),
            _ => false,
        }
    }
}

/// Tells in one number each what the entries of a tree are, going through each folder once.
///
/// A file is its size and date, and its id where that lasts; without one, its path. A folder is
/// the names, structure and files of all it holds, in whatever order the tree has them, and its
/// path if one of these files has no id that lasts. The ids of folders say nothing: a scan may
/// have made them up. So the numbers are the same in every tree of one state of a disk, and in
/// every run of the program.
///
/// A link counts in its folder by its name alone, and all links asked about themselves are the
/// same. What has no place, which the tree keeps in a folder of its own, counts in the root.
pub struct Sums<'a, L> {
    tree: &'a Tree,
    lasting: L,
    until: Option<&'a Progress>,
    folders: HashMap<NodeId, Sum>,
    /// The paths of folders, each as one number.
    ways: HashMap<NodeId, u64>,
    /// The sizes of the files with several names, by their ids.
    linked: HashMap<u64, u64>,
}

#[derive(Clone, Copy)]
struct Sum {
    value: u64,
    /// Whether it says too little without the path.
    by_path: bool,
}

/// No member is a link or holds one when it is found, so it matters only that this is one.
const A_LINK: Sum = Sum {
    value: 0,
    by_path: false,
};

/// First in what is digested, so that nothing of one sort is taken for another.
const FILE: u8 = 0;
const FOLDER: u8 = 1;
const LINK: u8 = 2;
const STEP: u8 = 3;
const PLACED: u8 = 4;

impl<'a, L: Fn(u64) -> bool> Sums<'a, L> {
    /// `lasting` answers as [`Source::lasting_id`](crate::Source::lasting_id) did at the search.
    pub fn new(tree: &'a Tree, lasting: L) -> Self {
        Self {
            tree,
            lasting,
            until: None,
            folders: HashMap::new(),
            ways: HashMap::new(),
            linked: HashMap::new(),
        }
    }

    /// From now on [`of`](Self::of) answers `None` once `progress` is cancelled, also in the middle
    /// of a folder. With `None` here it goes to the end again.
    pub fn stop_with(&mut self, progress: Option<&'a Progress>) {
        self.until = progress;
    }

    fn is_stopped(&self) -> bool {
        self.until.is_some_and(Progress::is_cancelled)
    }

    /// `None` if the tree does not have the node.
    pub fn of(&mut self, node: NodeId) -> Option<u64> {
        let there = self.tree.contains(node) && !self.is_stopped();
        there.then(|| self.sum(node))?
    }

    /// `None` if it was stopped. The tree must have the node.
    fn sum(&mut self, node: NodeId) -> Option<u64> {
        let sum = match kind(self.tree, node) {
            FOLDER => self.folder(node)?,
            LINK => A_LINK,
            _ => self.file(node),
        };
        if !sum.by_path {
            return Some(sum.value);
        }
        let above = self.tree.parent(node).map_or(0, |folder| self.way(folder));
        let way = step(above, self.tree.name(node));
        Some(digest(PLACED, |hasher| {
            hasher.update(&sum.value.to_le_bytes());
            hasher.update(&way.to_le_bytes());
        }))
    }

    fn file(&mut self, node: NodeId) -> Sum {
        let file_id = self.tree.file_id(node);
        let size = self.size(node);
        let id = (self.lasting)(file_id).then_some(file_id);
        let value = digest(FILE, |hasher| {
            hasher.update(&size.to_le_bytes());
            hasher.update(&self.tree.totals(node).newest.to_le_bytes());
            if let Some(id) = id {
                hasher.update(&id.to_le_bytes());
            }
        });
        Sum {
            value,
            by_path: id.is_none(),
        }
    }

    /// The size of a file, also where the tree gives it to another of its names. The tree must
    /// have the node.
    pub fn size(&mut self, node: NodeId) -> u64 {
        let tree = self.tree;
        if !tree.flags(node).contains(Flags::EXTRA_NAME) {
            return tree.totals(node).logical;
        }
        let file_id = tree.file_id(node);
        *self.linked.entry(file_id).or_insert_with(|| {
            let names = tree.nodes_of(file_id).into_iter();
            let mut sized = names.filter(|&name| !tree.flags(name).contains(Flags::EXTRA_NAME));
            sized.next().map_or(0, |name| tree.totals(name).logical)
        })
    }

    /// `None` if it was stopped. What was summed up by then is kept.
    fn folder(&mut self, folder: NodeId) -> Option<Sum> {
        if let Some(&known) = self.folders.get(&folder) {
            return Some(known);
        }
        let tree = self.tree;
        // Each folder before those it holds.
        let mut order = vec![folder];
        let mut next = 0;
        while let Some(&node) = order.get(next) {
            next += 1;
            if self.is_stopped() {
                return None;
            }
            if self.folders.contains_key(&node) {
                continue;
            }
            // One folder can hold millions of files itself, so each entry asks.
            for child in tree.children(node) {
                if self.is_stopped() {
                    return None;
                }
                if kind(tree, child) == FOLDER {
                    order.push(child);
                }
            }
        }
        let mut entries: Vec<(&[u8], u8, u64)> = Vec::new();
        for &node in order.iter().rev() {
            if self.folders.contains_key(&node) {
                continue;
            }
            entries.clear();
            let mut by_path = false;
            for child in tree.children(node) {
                if self.is_stopped() {
                    return None;
                }
                let kind = kind(tree, child);
                let sum = match kind {
                    FOLDER => self.folders[&child],
                    LINK => A_LINK,
                    _ => self.file(child),
                };
                by_path |= sum.by_path;
                entries.push((tree.name(child), kind, sum.value));
            }
            if self.is_stopped() {
                return None;
            }
            entries.sort_unstable();
            let value = digest(FOLDER, |hasher| {
                for &(name, kind, value) in &entries {
                    hasher.update(&(name.len() as u64).to_le_bytes());
                    hasher.update(name);
                    hasher.update(&[kind]);
                    hasher.update(&value.to_le_bytes());
                }
            });
            self.folders.insert(node, Sum { value, by_path });
        }
        self.folders.get(&folder).copied()
    }

    /// The path of a folder.
    fn way(&mut self, folder: NodeId) -> u64 {
        let mut below = Vec::new();
        let mut at = Some(folder);
        let mut way = 0;
        while let Some(node) = at {
            if let Some(&known) = self.ways.get(&node) {
                way = known;
                break;
            }
            below.push(node);
            at = self.tree.parent(node);
        }
        for node in below.into_iter().rev() {
            way = step(way, self.tree.name(node));
            self.ways.insert(node, way);
        }
        way
    }
}

fn kind(tree: &Tree, node: NodeId) -> u8 {
    let flags = tree.flags(node);
    match flags {
        _ if flags.contains(Flags::LINK) => LINK,
        _ if flags.contains(Flags::DIRECTORY) => FOLDER,
        _ => FILE,
    }
}

fn step(above: u64, name: &[u8]) -> u64 {
    digest(STEP, |hasher| {
        hasher.update(&above.to_le_bytes());
        hasher.update(name);
    })
}

fn digest(sort: u8, content: impl FnOnce(&mut blake3::Hasher)) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[sort]);
    content(&mut hasher);
    let mut short = [0; 8];
    short.copy_from_slice(&hasher.finalize().as_bytes()[..8]);
    u64::from_le_bytes(short)
}

#[cfg(test)]
mod tests;
