//! Which folders of programs and games are worth compressing where they are.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use gigasift_actions::{InPlaceItem, InPlacePlan, LeftFiles, Place, UnknownPlace, Way};
use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::settings::nodes_at;

/// How long the estimates may take together: past it no further one begins.
const TIME: Duration = Duration::from_secs(60);
/// How far below the root the folders of the stores are looked for.
const DEEPEST_STORE: usize = 4;
/// Folders that hold a game in each of theirs, wherever the user has put them.
const STORES: [&str; 5] = [
    "Epic Games",
    "GOG Games",
    "XboxGames",
    "EA Games",
    "Ubisoft Games",
];

/// From where on a folder is worth it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Least {
    /// What its files take on the disk.
    pub bytes: u64,
    /// What they would save, of that.
    pub percent: u64,
}

impl Default for Least {
    fn default() -> Self {
        Self {
            bytes: 1 << 30,
            percent: 15,
        }
    }
}

/// Where to look.
#[derive(Clone, Copy, Debug, Default)]
pub struct Within<'a> {
    /// What is protected there.
    pub places: &'a [Place],
    /// The full paths of folders that hold a program in each of theirs.
    pub program_folders: &'a [String],
    /// The folders of the programs that are installed.
    pub programs: &'a [NodeId],
    /// Neither they, nor what they hold, nor what holds them.
    pub ignored: &'a [NodeId],
}

/// A folder that is worth it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Advised {
    pub node: NodeId,
    pub files: u64,
    /// What the files take now, and what they would take.
    pub before: u64,
    pub expected: u64,
    pub left: LeftFiles,
}

impl Advised {
    pub fn saving(&self) -> u64 {
        self.before.saturating_sub(self.expected)
    }

    fn of(item: &InPlaceItem, expected: u64) -> Self {
        Self {
            node: item.node,
            files: item.files.len() as u64,
            before: item.allocated,
            expected: expected.min(item.allocated),
            left: item.left.clone(),
        }
    }

    fn is_worth_it(&self, least: Least) -> bool {
        let saved = u128::from(self.saving()) * 100;
        self.saving() > 0 && saved >= u128::from(self.before) * u128::from(least.percent)
    }
}

/// What is told of the search as it goes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// Which folder is estimated, and out of how many.
    Estimating {
        number: u64,
        of: u64,
    },
    Found(Advised),
}

/// Whether one of the two is the other, or lies in it.
pub(crate) fn overlap(tree: &Tree, one: NodeId, other: NodeId) -> bool {
    lies_in(tree, one, other) || lies_in(tree, other, one)
}

fn lies_in(tree: &Tree, node: NodeId, folder: NodeId) -> bool {
    std::iter::successors(Some(node), |&at| tree.parent(at)).any(|at| at == folder)
}

fn folders_in(tree: &Tree, folder: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    tree.children(folder).filter(|&node| {
        let flags = tree.flags(node);
        flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK)
    })
}

/// The folders of the stores that keep each game in a folder of its own.
fn stores(tree: &Tree) -> Vec<NodeId> {
    let named = |node, name: &str| tree.name(node).eq_ignore_ascii_case(name.as_bytes());
    let mut found = Vec::new();
    let mut level = vec![tree.root()];
    for _ in 0..DEEPEST_STORE {
        let mut below = Vec::new();
        for above in level {
            let steam = named(above, "steamapps");
            for folder in folders_in(tree, above) {
                let store = STORES.iter().any(|name| named(folder, name));
                if store || steam && named(folder, "common") {
                    found.push(folder);
                }
                below.push(folder);
            }
        }
        level = below;
    }
    found
}

/// The largest first. None lies in another.
fn candidates(tree: &Tree, within: &Within<'_>, least: Least) -> Result<Vec<NodeId>, UnknownPlace> {
    let holders = within.program_folders.iter();
    let holders = holders
        .flat_map(|path| nodes_at(tree, path))
        // A scan that begins inside one of them is not of all of it.
        .filter(|&node| node != tree.root())
        .chain(stores(tree));
    let size = |node| tree.totals(node).allocated;
    let is_ignored = |node| (within.ignored.iter()).any(|&other| overlap(tree, node, other));
    let mut known = HashSet::new();
    let large: Vec<_> = holders
        .flat_map(|holder| folders_in(tree, holder))
        .chain(within.programs.iter().copied())
        .filter(|&node| node != tree.root() && size(node) >= least.bytes)
        .filter(|&node| known.insert(node) && !is_ignored(node))
        .collect();
    let mut nodes = InPlacePlan::allowed(tree, within.places, &large)?;
    let depth = |node| std::iter::successors(Some(node), |&at| tree.parent(at)).count();
    nodes.sort_by_key(|&node| Reverse(depth(node)));
    let mut chosen: Vec<NodeId> = Vec::new();
    for node in nodes {
        let inner = chosen.iter().filter(|&&inner| lies_in(tree, inner, node));
        let held: u64 = inner.map(|&inner| size(inner)).sum();
        // The games rather than the store that holds them, but a whole program rather than a
        // small part of it.
        if held < size(node).div_ceil(2) {
            chosen.retain(|&inner| !lies_in(tree, inner, node));
            chosen.push(node);
        }
    }
    chosen.sort_by_key(|&node| Reverse(size(node)));
    Ok(chosen)
}

/// Estimates what each folder would save, and tells those that are worth it. `expected` is what
/// the files of one would take, or `None` if it was stopped. Returns how many were not estimated.
pub fn advise(
    tree: &Tree,
    within: &Within<'_>,
    least: Least,
    mut expected: impl FnMut(&InPlacePlan<'_>, &InPlaceItem) -> Option<u64>,
    mut tell: impl FnMut(Step),
    now: impl Fn() -> Instant,
) -> Result<u64, UnknownPlace> {
    let chosen = candidates(tree, within, least)?;
    let plan = InPlacePlan::new(tree, within.places, Way::Compress, &chosen)?;
    // What was compressed already is less than the folder takes, or has little left to save.
    let items = plan.items().iter();
    let items: Vec<_> = items.filter(|item| item.allocated >= least.bytes).collect();
    let (of, until) = (items.len() as u64, now() + TIME);
    for (done, item) in (0..).zip(items) {
        if now() >= until {
            return Ok(of - done);
        }
        let number = done + 1;
        tell(Step::Estimating { number, of });
        let Some(expected) = expected(&plan, item) else {
            return Ok(of - done);
        };
        let advised = Advised::of(item, expected);
        if advised.is_worth_it(least) {
            tell(Step::Found(advised));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests;
