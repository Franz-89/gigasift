//! Which duplicates are shown first, and which groups one operation can take from.

mod preview;
mod seek;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::iter::successors;

use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Group, Report};

pub use preview::{CopyFile, CopyId, Picture, Previewer};
pub(crate) use preview::{NoPreviewer, Previews, Wanted};
pub use seek::{
    Blocked, DuplicateRow, Duplicates, DuplicatesId, DuplicatesPage, DuplicatesSummary, FindStep,
    Finder, SearchNotes, Sought,
};
pub(crate) use seek::{End, Found, NoFinder, Seen, Shown, is_folder, run};

/// The groups to show, those that give back the most first. The order of the report is the
/// one in which copies can be deleted, so it is left as it is.
pub fn shown(report: &Report, top: usize) -> Vec<&Group> {
    let mut groups: Vec<&Group> = report.groups.iter().collect();
    groups.sort_by_key(|group| Reverse(group.recoverable));
    groups.truncate(top);
    groups
}

/// The paths of a group, the copy proposed to stay first and the others in their order: that
/// of the ids can change from one scan to the next. `path` writes one as the system does.
pub fn ordered(group: &Group, path: impl Fn(NodeId) -> String) -> Vec<(NodeId, String)> {
    let others = group.members.iter().filter(|&&node| node != group.keep);
    let mut copies: Vec<(NodeId, String)> = others.map(|&node| (node, path(node))).collect();
    copies.sort_unstable_by(|a, b| a.1.cmp(&b.1));
    copies.insert(0, (group.keep, path(group.keep)));
    copies
}

/// The groups from which copies go. One operation cannot take from a folder and also from what
/// lies in it.
#[derive(Default)]
pub struct Taken {
    members: HashSet<NodeId>,
    /// The folders around them.
    around: HashSet<NodeId>,
}

impl Taken {
    /// Whether a copy of `group` is, lies in or holds one of the groups taken from.
    pub fn overlaps(&self, tree: &Tree, group: &Group) -> bool {
        group.members.iter().any(|&member| {
            self.around.contains(&member)
                || above(tree, member).any(|node| self.members.contains(&node))
        })
    }

    pub fn take(&mut self, tree: &Tree, group: &Group) {
        for &member in &group.members {
            self.members.insert(member);
            self.around.extend(above(tree, member).skip(1));
        }
    }
}

/// `node` and every folder around it.
fn above(tree: &Tree, node: NodeId) -> impl Iterator<Item = NodeId> {
    successors(Some(node), |&node| tree.parent(node))
}

#[cfg(test)]
mod tests;
