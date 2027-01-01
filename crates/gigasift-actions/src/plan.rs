//! The list of what an operation would do, for the user to review.

use std::collections::{HashMap, HashSet};

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::guard::{Guard, Refusal, Verdict, Warning};

#[cfg(test)]
mod tests;

/// One thing the user selected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Request {
    pub node: NodeId,
    pub choice: Choice,
}

/// What the user asked for. Compressing where it is has a plan of its own, an
/// [`InPlacePlan`](crate::InPlacePlan).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    /// Move to the Bin.
    Recycle,
    /// Zip, then move the originals to the Bin.
    ///
    /// The archive has the names, the contents and the dates of the last change. It does not
    /// have who owns a file, who may open it, and whether it is read-only or hidden: say so
    /// before the user chooses this.
    Zip {
        /// Expected size of the archive of the folder, without what is nested
        /// in it for the Bin.
        archive: u64,
    },
}

/// What will be done to an item.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Recycle,
    Zip {
        /// Expected size of the archive, as in [`Choice::Zip`].
        archive: u64,
    },
    /// Only in a [`FinalPlan`](crate::FinalPlan): no [`Choice`] asks for it.
    DeleteForGood,
    /// Deletion of what an operation put in the Bin. Only in the
    /// [`Intent`](crate::Intent) of [`free_now`](crate::free_now), whose path is
    /// where the item was before the Bin: no plan has it.
    DeleteFromBin,
    /// Removal of a program by its own uninstaller or by the system. Only in an
    /// [`Intent`](crate::Intent), whose path is the name of the program: no plan has it. It ends as
    /// deleted, or as skipped and cancelled if the program is still there.
    Uninstall,
    /// Of the files in a folder, where they are. Only in an [`Intent`](crate::Intent), as
    /// for [`Decompress`](Self::Decompress): see [`run_in_place`](crate::run_in_place).
    Compress,
    Decompress,
}

impl Action {
    fn archive(self) -> u64 {
        match self {
            Self::Recycle
            | Self::DeleteForGood
            | Self::DeleteFromBin
            | Self::Uninstall
            | Self::Compress
            | Self::Decompress => 0,
            Self::Zip { archive } => archive,
        }
    }
}

/// One file or folder to act on. Its figures leave out what a nested item takes
/// away first.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Item {
    pub node: NodeId,
    pub action: Action,
    /// Disk space freed once this item alone is gone for good. A file with
    /// several names counts only if the item holds all of them: see [`Shared`].
    pub space: u64,
    /// What goes into the Bin: the logical size of every node of the item,
    /// whether or not other names of a file stay. A file counts once per item,
    /// so one split between items appears in each.
    pub logical: u64,
    /// Files and folders in the item, itself included.
    pub entries: u64,
    pub warnings: Vec<ItemWarning>,
    /// For a zip, the items taken out of it, as indices in [`Plan::items`]:
    /// they must be gone before the archive is made. Empty for the Bin.
    pub after: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemWarning {
    Guard(Warning),
    /// Some content is not on this disk, or the scan could not tell that it is:
    /// see [`Flags::CLOUD`].
    CloudPlaceholder,
}

/// A selection that nothing will be done to. It covers nothing itself: what is
/// selected below it is judged by what lies above it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Refused {
    pub node: NodeId,
    pub reason: Reason,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Guard(Refusal),
    /// Both actions were asked for this one node, and no item holds it.
    Conflict,
    CannotZip(NoZip),
}

/// Why a zip would not keep what it is given. Where several reasons apply, the
/// first one listed here is given. What goes to the Bin first does not count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoZip {
    /// The selection itself is not a folder.
    NotAFolder,
    /// It is or holds a link.
    Link,
    /// It holds a file with several names.
    SeveralNames,
    /// As [`ItemWarning::CloudPlaceholder`].
    Cloud,
}

/// A selection that another item already takes care of. What was asked for it
/// may differ from what happens, and the interface has to show that: a zip
/// inside a folder for the Bin leaves no archive.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Included {
    pub node: NodeId,
    /// Index in [`Plan::items`].
    pub item: usize,
}

/// Space of files whose names are split between items: it is freed only when
/// all of these are gone. They are all items for the Bin.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Shared {
    pub allocated: u64,
    /// Indices in [`Plan::items`], ascending.
    pub items: Vec<usize>,
}

/// What a selection amounts to. It borrows the tree, so that the tree cannot
/// change between the review and the action.
///
/// The sizes are what the scan saw. A file that also has a name outside the
/// scanned folder looks like it has one name less, which can make the space
/// too high. Sums stop at `u64::MAX`.
#[derive(Clone)]
pub struct Plan<'t> {
    items: Vec<Item>,
    refused: Vec<Refused>,
    included: Vec<Included>,
    shared: Vec<Shared>,
    tree: &'t Tree,
}

impl<'t> Plan<'t> {
    /// Takes time linear in the requests, what lies below them and the size of
    /// the tree.
    pub fn new(guard: &Guard<'t>, requests: &[Request]) -> Self {
        let tree = guard.tree();
        let asked = judge(guard, requests);
        let regions = regions(tree, &asked);
        let fates = fates(tree, &asked, &regions);

        // Everything for the Bin first, so that what is taken out of a zip is
        // gone before the archive is made.
        let mut items = Vec::new();
        let mut item_of = vec![0; asked.len()];
        for recycle in [true, false] {
            for (index, (&(node, ref ask), fate)) in asked.iter().zip(&fates).enumerate() {
                let (&Ok(Some(action)), Fate::Item { .. }) = (ask, fate) else {
                    continue;
                };
                if (action == Action::Recycle) != recycle {
                    continue;
                }
                item_of[index] = items.len();
                items.push(Item {
                    node,
                    action,
                    space: 0,
                    logical: 0,
                    entries: 0,
                    warnings: match guard.verdict(node) {
                        Verdict::Warned(warning) => vec![ItemWarning::Guard(warning)],
                        _ => Vec::new(),
                    },
                    after: Vec::new(),
                });
            }
        }

        let mut refused = Vec::new();
        let mut included = Vec::new();
        // The item of each region that has one.
        let mut owned = Vec::new();
        for (index, fate) in fates.iter().enumerate() {
            let node = asked[index].0;
            match *fate {
                Fate::Item { out_of } => {
                    let item = item_of[index];
                    if let Some(zip) = out_of {
                        items[item_of[zip]].after.push(item);
                    }
                    owned.push((&regions[index], item));
                }
                Fate::Included(by) => {
                    let item = item_of[by];
                    included.push(Included { node, item });
                    owned.push((&regions[index], item));
                }
                Fate::Refused(reason) => refused.push(Refused { node, reason }),
            }
        }

        let mut cloud = vec![false; items.len()];
        for &(region, item) in &owned {
            cloud[item] |= region.cloud;
            let item = &mut items[item];
            item.space = item.space.saturating_add(region.allocated);
            item.logical = item.logical.saturating_add(region.logical);
            item.entries += region.entries;
        }
        for (item, cloud) in items.iter_mut().zip(cloud) {
            if cloud {
                item.warnings.push(ItemWarning::CloudPlaceholder);
            }
        }
        let shared = count_names(tree, &owned, &mut items);

        Self {
            items,
            refused,
            included,
            shared,
            tree,
        }
    }

    /// Turns a plan of items for the Bin into one that deletes them for good.
    pub(crate) fn for_good(mut self) -> Self {
        for item in &mut self.items {
            item.action = Action::DeleteForGood;
        }
        self
    }

    /// Warns of the cloud on the item that takes each of these nodes.
    pub(crate) fn warn_cloud(&mut self, nodes: &[NodeId]) {
        let items = self.items.iter().enumerate();
        let covering: HashMap<NodeId, usize> = items
            .map(|(index, item)| (item.node, index))
            .chain(self.included.iter().map(|held| (held.node, held.item)))
            .collect();
        for node in nodes {
            let Some(&index) = covering.get(node) else {
                continue;
            };
            let warnings = &mut self.items[index].warnings;
            if !warnings.contains(&ItemWarning::CloudPlaceholder) {
                warnings.push(ItemWarning::CloudPlaceholder);
            }
        }
    }

    /// The tree the plan was made from.
    pub fn tree(&self) -> &'t Tree {
        self.tree
    }

    /// All the items for the Bin, then all the zips, each in the order of the
    /// requests.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// In the order of the requests, each node once.
    pub fn refused(&self) -> &[Refused] {
        &self.refused
    }

    /// In the order of the requests, each node once.
    pub fn included(&self) -> &[Included] {
        &self.included
    }

    pub fn shared(&self) -> &[Shared] {
        &self.shared
    }

    /// Updates the archive sizes without changing which requests the plan covers.
    pub fn set_zip_sizes(&mut self, mut size: impl FnMut(&Item) -> u64) {
        for item in &mut self.items {
            if matches!(item.action, Action::Zip { .. }) {
                item.action = Action::Zip {
                    archive: size(item),
                };
            }
        }
    }

    /// Disk space the whole plan frees once everything is gone for good, less
    /// the expected archives. Zero if the archives take as much or more.
    pub fn space(&self) -> u64 {
        self.space_totals().1
    }

    /// Gross and net disk space recovered, before and after the expected archives.
    pub fn space_totals(&self) -> (u64, u64) {
        let items = self.items.iter().map(|item| item.space);
        let gross = items
            .chain(self.shared.iter().map(|group| group.allocated))
            .fold(0, u64::saturating_add);
        let archives = self
            .items
            .iter()
            .map(|item| item.action.archive())
            .fold(0, u64::saturating_add);
        (gross, gross.saturating_sub(archives))
    }
}

/// A requested node: what the guard says against it, or the one action asked
/// for it, `None` if both were.
type Asked = (NodeId, Result<Option<Action>, Refusal>);

/// Merges the requests for each node, in the order each node first appears.
fn judge(guard: &Guard<'_>, requests: &[Request]) -> Vec<Asked> {
    let mut asked: Vec<Asked> = Vec::new();
    let mut seen = HashMap::new();
    for request in requests {
        let action = match request.choice {
            Choice::Recycle => Action::Recycle,
            Choice::Zip { archive } => Action::Zip { archive },
        };
        let index = *seen.entry(request.node).or_insert_with(|| {
            let first = match guard.verdict(request.node) {
                Verdict::Refused(refusal) => Err(refusal),
                Verdict::Allowed | Verdict::Warned(_) => Ok(Some(action)),
            };
            asked.push((request.node, first));
            asked.len() - 1
        });
        if let Ok(held) = &mut asked[index].1 {
            *held = match (*held, action) {
                (Some(Action::Recycle), Action::Recycle) => Some(Action::Recycle),
                // Of two claims of savings, the smaller one.
                (Some(Action::Zip { archive: a }), Action::Zip { archive: b }) => {
                    Some(Action::Zip { archive: a.max(b) })
                }
                _ => None,
            };
        }
    }
    asked
}

/// A requested node with what lies below it, down to the next requested nodes
/// that the guard lets go. The sizes leave out files with several names.
#[derive(Default)]
struct Region {
    logical: u64,
    allocated: u64,
    entries: u64,
    link: bool,
    cloud: bool,
    /// Nodes of files with several names.
    names: Vec<NodeId>,
    /// The requested nodes right below, as indices in the requested ones.
    nested: Vec<usize>,
}

/// Walks each node below the requested ones once, and never climbs. A node the
/// guard keeps gets an empty region.
fn regions(tree: &Tree, asked: &[Asked]) -> Vec<Region> {
    let index_of: HashMap<NodeId, usize> = asked
        .iter()
        .enumerate()
        .filter(|(_, (_, ask))| ask.is_ok())
        .map(|(index, &(node, _))| (node, index))
        .collect();
    if index_of.is_empty() {
        return asked.iter().map(|_| Region::default()).collect();
    }
    let several: HashSet<u64> = (0..tree.id_limit() as u32)
        .map(NodeId)
        .filter(|&node| tree.contains(node) && tree.flags(node).contains(Flags::EXTRA_NAME))
        .map(|node| tree.file_id(node))
        .collect();

    let mut to_visit = Vec::new();
    asked
        .iter()
        .map(|(start, ask)| {
            let mut region = Region::default();
            to_visit.extend(ask.is_ok().then_some(*start));
            while let Some(node) = to_visit.pop() {
                region.entries += 1;
                region.link |= tree.flags(node).contains(Flags::LINK);
                region.cloud |= tree.flags(node).contains(Flags::CLOUD);
                if several.contains(&tree.file_id(node)) {
                    region.names.push(node);
                } else {
                    let own = tree.own(node);
                    region.logical = region.logical.saturating_add(own.logical);
                    region.allocated = region.allocated.saturating_add(own.allocated);
                }
                for child in tree.children(node) {
                    match index_of.get(&child) {
                        Some(&nested) => region.nested.push(nested),
                        None => to_visit.push(child),
                    }
                }
            }
            region
        })
        .collect()
}

/// What becomes of a requested node.
#[derive(Clone, Copy)]
enum Fate {
    /// An item of its own. `out_of` is the zip it is taken out of.
    Item {
        out_of: Option<usize>,
    },
    /// Taken care of by the item of this other one.
    Included(usize),
    Refused(Reason),
}

/// Decides top down: below an item for the Bin everything goes with it; below a
/// zip only what goes to the Bin stands on its own. A node that is refused
/// holds nothing.
fn fates(tree: &Tree, asked: &[Asked], regions: &[Region]) -> Vec<Fate> {
    // Each requested node comes after the one that holds it.
    let mut outermost = vec![true; asked.len()];
    for &nested in regions.iter().flat_map(|region| &region.nested) {
        outermost[nested] = false;
    }
    let mut order: Vec<usize> = (0..asked.len()).filter(|&i| outermost[i]).collect();
    let mut next = 0;
    while let Some(&index) = order.get(next) {
        order.extend(&regions[index].nested);
        next += 1;
    }

    // What a zip of each node would hold, gathered bottom up.
    let recycled = |index: usize| asked[index].1 == Ok(Some(Action::Recycle));
    let mut held = vec![Held::default(); asked.len()];
    for &index in order.iter().rev() {
        let region = &regions[index];
        let mut all = Held {
            link: region.link,
            several_names: !region.names.is_empty(),
            cloud: region.cloud,
        };
        for &nested in region.nested.iter().filter(|&&i| !recycled(i)) {
            all.link |= held[nested].link;
            all.several_names |= held[nested].several_names;
            all.cloud |= held[nested].cloud;
        }
        held[index] = all;
    }

    // The requested node whose item holds each one from above.
    let mut above: Vec<Option<usize>> = vec![None; asked.len()];
    let mut fates = vec![Fate::Refused(Reason::Conflict); asked.len()];
    for &index in &order {
        let (node, ask) = asked[index];
        let over = above[index];
        let zipped = over.filter(|&by| !recycled(by));
        let fate = match (ask, over) {
            (Err(refusal), _) => Fate::Refused(Reason::Guard(refusal)),
            (Ok(Some(Action::Recycle)), Some(_)) if zipped.is_some() => {
                Fate::Item { out_of: zipped }
            }
            (Ok(_), Some(by)) => Fate::Included(by),
            (Ok(None), None) => Fate::Refused(Reason::Conflict),
            (
                Ok(Some(
                    Action::Recycle
                    | Action::DeleteForGood
                    | Action::DeleteFromBin
                    | Action::Uninstall
                    | Action::Compress
                    | Action::Decompress,
                )),
                None,
            ) => Fate::Item { out_of: None },
            (Ok(Some(Action::Zip { .. })), None) => match no_zip(tree, node, held[index]) {
                Some(why) => Fate::Refused(Reason::CannotZip(why)),
                None => Fate::Item { out_of: None },
            },
        };
        fates[index] = fate;
        let by = match fate {
            Fate::Item { .. } => Some(index),
            Fate::Included(by) => Some(by),
            Fate::Refused(_) => over,
        };
        for &nested in &regions[index].nested {
            above[nested] = by;
        }
    }
    fates
}

#[derive(Clone, Copy, Default)]
struct Held {
    link: bool,
    several_names: bool,
    cloud: bool,
}

fn no_zip(tree: &Tree, node: NodeId, held: Held) -> Option<NoZip> {
    if !tree.flags(node).contains(Flags::DIRECTORY) {
        Some(NoZip::NotAFolder)
    } else if held.link {
        Some(NoZip::Link)
    } else if held.several_names {
        Some(NoZip::SeveralNames)
    } else {
        held.cloud.then_some(NoZip::Cloud)
    }
}

/// A file with several names, and the items that take some of them.
struct File {
    names: usize,
    logical: u64,
    allocated: u64,
    /// The item of each name taken.
    taken: Vec<usize>,
}

/// Adds the files with several names to the items, and returns those that only
/// several items free together. `owned` pairs each region with its item.
fn count_names(tree: &Tree, owned: &[(&Region, usize)], items: &mut [Item]) -> Vec<Shared> {
    let mut files: Vec<File> = Vec::new();
    let mut file_of = HashMap::new();
    for &(region, item) in owned {
        for &node in &region.names {
            let id = tree.file_id(node);
            let index = *file_of.entry(id).or_insert_with(|| {
                // Once for each file: only one of its names carries the sizes.
                let names = tree.nodes_of(id);
                let mut file = File {
                    names: names.len(),
                    logical: 0,
                    allocated: 0,
                    taken: Vec::new(),
                };
                for name in names {
                    let own = tree.own(name);
                    file.logical = file.logical.saturating_add(own.logical);
                    file.allocated = file.allocated.saturating_add(own.allocated);
                }
                files.push(file);
                files.len() - 1
            });
            files[index].taken.push(item);
        }
    }

    let mut shared: Vec<Shared> = Vec::new();
    let mut group_of: HashMap<Vec<usize>, usize> = HashMap::new();
    for mut file in files {
        let all_taken = file.taken.len() == file.names;
        file.taken.sort_unstable();
        file.taken.dedup();
        for &item in &file.taken {
            items[item].logical = items[item].logical.saturating_add(file.logical);
        }
        if !all_taken {
            continue;
        }
        if let [item] = file.taken[..] {
            items[item].space = items[item].space.saturating_add(file.allocated);
            continue;
        }
        let group = *group_of.entry(file.taken).or_insert_with_key(|taken| {
            shared.push(Shared {
                allocated: 0,
                items: taken.clone(),
            });
            shared.len() - 1
        });
        shared[group].allocated = shared[group].allocated.saturating_add(file.allocated);
    }
    shared
}
