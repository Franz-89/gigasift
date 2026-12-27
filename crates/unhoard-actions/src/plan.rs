//! The list of what an operation would do, for the user to review.

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;

use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Own, Tree};

use crate::guard::{Guard, Refusal, Verdict, Warning};

#[cfg(test)]
mod tests;

/// One thing the user selected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Request {
    pub node: NodeId,
    pub choice: Choice,
}

/// What the user asked for. Compressing a file where it is would be a further
/// variant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    /// Move to the Bin.
    Recycle,
    /// Zip, then move the originals to the Bin.
    Zip {
        /// Expected size of the archive.
        archive: u64,
    },
}

/// What will be done to an item. Compressing a file where it is would be a
/// further variant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Recycle,
    Zip {
        /// Expected size of the archive.
        archive: u64,
    },
}

impl Action {
    fn archive(self) -> u64 {
        match self {
            Self::Recycle => 0,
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
    /// What goes into the Bin: the logical size of every node of the item, each
    /// file once, whether or not other names of it stay.
    pub logical: u64,
    /// Files and folders in the item, itself included.
    pub entries: u64,
    pub warnings: Vec<ItemWarning>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemWarning {
    Guard(Warning),
    /// Some content is only in the cloud.
    CloudPlaceholder,
}

/// A selection that is left alone. What it holds is not covered by it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Refused {
    pub node: NodeId,
    pub reason: Reason,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Guard(Refusal),
    /// Both actions were asked for this one node.
    Conflict,
}

/// A selection that another item already takes care of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Included {
    pub node: NodeId,
    /// Index in [`Plan::items`].
    pub item: usize,
}

/// Space of files whose names are split between items: it is freed only when
/// all of these are gone.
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
#[derive(Clone, Debug)]
pub struct Plan<'t> {
    items: Vec<Item>,
    refused: Vec<Refused>,
    included: Vec<Included>,
    shared: Vec<Shared>,
    tree: PhantomData<&'t Tree>,
}

impl<'t> Plan<'t> {
    /// Takes time linear in the requests, what lies below them and the size of
    /// the tree.
    pub fn new(guard: &Guard<'t>, requests: &[Request]) -> Self {
        let tree = guard.tree();
        let (selected, refused) = judge(guard, requests);
        let regions = regions(tree, &selected);
        let governor = governors(&selected, &regions);

        // Everything for the Bin first, so that what is taken out of a zip is
        // gone before the archive is made.
        let mut items = Vec::new();
        let mut item_of = vec![0; selected.len()];
        for recycle in [true, false] {
            for (index, one) in selected.iter().enumerate() {
                if governor[index] == index && (one.action == Action::Recycle) == recycle {
                    item_of[index] = items.len();
                    items.push(Item {
                        node: one.node,
                        action: one.action,
                        space: 0,
                        logical: 0,
                        entries: 0,
                        warnings: match guard.verdict(one.node) {
                            Verdict::Warned(warning) => vec![ItemWarning::Guard(warning)],
                            _ => Vec::new(),
                        },
                    });
                }
            }
        }

        let included = (0..selected.len())
            .filter(|&index| governor[index] != index)
            .map(|index| Included {
                node: selected[index].node,
                item: item_of[governor[index]],
            })
            .collect();

        let mut cloud = vec![false; items.len()];
        for (region, &governor) in regions.iter().zip(&governor) {
            let item = item_of[governor];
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

        let owners = governor.iter().map(|&governor| item_of[governor]);
        let shared = count_names(tree, &regions, owners, &mut items);

        Self {
            items,
            refused,
            included,
            shared,
            tree: PhantomData,
        }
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

    /// Disk space the whole plan frees once everything is gone for good, less
    /// the expected archives. An archive larger than what its item frees saves
    /// nothing, but takes nothing from what the others save.
    pub fn space(&self) -> u64 {
        let mut total: u64 = 0;
        // The part of each archive that its own item does not make up for.
        let mut owed = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let archive = item.action.archive();
            total = total.saturating_add(item.space.saturating_sub(archive));
            owed.push(archive.saturating_sub(item.space));
        }
        // It comes out of what the item shares with others.
        for group in &self.shared {
            let mut left = group.allocated;
            for &item in &group.items {
                let paid = left.min(owed[item]);
                left -= paid;
                owed[item] -= paid;
            }
            total = total.saturating_add(left);
        }
        total
    }
}

/// A node that the guard lets go and that was asked for one action.
struct Selected {
    node: NodeId,
    action: Action,
}

/// Merges the requests for each node, in the order each node first appears.
fn judge(guard: &Guard<'_>, requests: &[Request]) -> (Vec<Selected>, Vec<Refused>) {
    let mut judged: Vec<(NodeId, Result<Action, Reason>)> = Vec::new();
    let mut seen = HashMap::new();
    for request in requests {
        let action = match request.choice {
            Choice::Recycle => Action::Recycle,
            Choice::Zip { archive } => Action::Zip { archive },
        };
        let index = *seen.entry(request.node).or_insert_with(|| {
            let first = match guard.verdict(request.node) {
                Verdict::Refused(refusal) => Err(Reason::Guard(refusal)),
                Verdict::Allowed | Verdict::Warned(_) => Ok(action),
            };
            judged.push((request.node, first));
            judged.len() - 1
        });
        let held = &mut judged[index].1;
        *held = match (*held, action) {
            (Ok(Action::Recycle), Action::Recycle) => Ok(Action::Recycle),
            // Of two claims of savings, the smaller one.
            (Ok(Action::Zip { archive: a }), Action::Zip { archive: b }) => {
                Ok(Action::Zip { archive: a.max(b) })
            }
            (Ok(_), _) => Err(Reason::Conflict),
            (Err(reason), _) => Err(reason),
        };
    }

    let mut selected = Vec::new();
    let mut refused = Vec::new();
    for (node, judged) in judged {
        match judged {
            Ok(action) => selected.push(Selected { node, action }),
            Err(reason) => refused.push(Refused { node, reason }),
        }
    }
    (selected, refused)
}

/// A selected node with what lies below it, down to the next selected nodes.
/// The sizes leave out files with several names.
#[derive(Default)]
struct Region {
    logical: u64,
    allocated: u64,
    entries: u64,
    cloud: bool,
    /// Nodes of files with several names.
    names: Vec<NodeId>,
    /// The selected nodes right below, as indices in the selection.
    nested: Vec<usize>,
}

/// Walks each node below the selection once, and never climbs.
fn regions(tree: &Tree, selected: &[Selected]) -> Vec<Region> {
    if selected.is_empty() {
        return Vec::new();
    }
    let index_of: HashMap<NodeId, usize> = selected
        .iter()
        .enumerate()
        .map(|(index, one)| (one.node, index))
        .collect();
    let several: HashSet<u64> = (0..tree.id_limit() as u32)
        .map(NodeId)
        .filter(|&node| tree.contains(node) && tree.flags(node).contains(Flags::EXTRA_NAME))
        .map(|node| tree.file_id(node))
        .collect();

    let mut to_visit = Vec::new();
    selected
        .iter()
        .map(|one| {
            let mut region = Region::default();
            to_visit.push(one.node);
            while let Some(node) = to_visit.pop() {
                region.entries += 1;
                region.cloud |= tree.flags(node).contains(Flags::CLOUD);
                if several.contains(&tree.file_id(node)) {
                    region.names.push(node);
                } else {
                    let own = own(tree, node);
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

/// [`Tree::own`] without its search where there is nothing below the node.
fn own(tree: &Tree, node: NodeId) -> Own {
    let directory = tree.flags(node).contains(Flags::DIRECTORY);
    if directory || tree.children(node).next().is_some() {
        return tree.own(node);
    }
    let totals = tree.totals(node);
    Own {
        logical: totals.logical,
        allocated: totals.allocated,
        modified: totals.newest,
    }
}

/// For each selected node, the one whose item takes it away: itself if it is an
/// item. Below an item for the Bin everything goes with it; below a zip only
/// what goes to the Bin stands on its own.
fn governors(selected: &[Selected], regions: &[Region]) -> Vec<usize> {
    let mut outermost = vec![true; selected.len()];
    for &nested in regions.iter().flat_map(|region| &region.nested) {
        outermost[nested] = false;
    }
    let mut governor: Vec<usize> = (0..selected.len()).collect();
    let mut to_visit: Vec<usize> = (0..selected.len()).filter(|&i| outermost[i]).collect();
    while let Some(above) = to_visit.pop() {
        let by = governor[above];
        for &index in &regions[above].nested {
            let apart =
                selected[by].action != Action::Recycle && selected[index].action == Action::Recycle;
            if !apart {
                governor[index] = by;
            }
            to_visit.push(index);
        }
    }
    governor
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
/// several items free together. `owners` gives the item of each region.
fn count_names(
    tree: &Tree,
    regions: &[Region],
    owners: impl Iterator<Item = usize>,
    items: &mut [Item],
) -> Vec<Shared> {
    let mut files: Vec<File> = Vec::new();
    let mut file_of = HashMap::new();
    for (region, item) in regions.iter().zip(owners) {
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
                    let own = own(tree, name);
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
