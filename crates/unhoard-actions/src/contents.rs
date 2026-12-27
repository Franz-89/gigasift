//! What an item should be and hold, from the tree, against what the disk has.
//!
//! An entry is approved only if the tree has it at the same place and it looks
//! the same. What the disk no longer has is no problem: less is then taken than
//! was approved, never more.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};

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
        if difference(scanned, &entry.state, lasting_id).is_some() {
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
        Ok(())
    }

    /// Of the folder and the entries approved.
    pub(crate) fn size(&self) -> Size {
        self.size
    }
}
