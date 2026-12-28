//! Turns nodes with equal content into groups that can be acted on: nothing is
//! counted twice, each group has a copy to keep, and the order is safe.

use std::cmp::Reverse;

use unhoard_core::tree::{NodeId, Tree};

use crate::keep::{DOOMED, KEPT, Places, has_several_names};
use crate::{Group, Kind};

/// Nodes with the same content, in node order.
pub(crate) struct Alike {
    /// Zero for files; folders with the same content have the same height.
    pub(crate) height: u32,
    pub(crate) digest: [u8; 32],
    pub(crate) members: Vec<NodeId>,
}

/// Folder groups come first, the tallest first, and then file groups.
pub(crate) fn arrange(
    tree: &Tree,
    transient: &[NodeId],
    mut folders: Vec<Alike>,
    files: Vec<Alike>,
) -> Vec<Group> {
    let mut places = Places::new(tree, transient);
    // What a group dooms must be known before any group inside it is formed.
    folders.sort_unstable_by_key(|alike| Reverse(alike.height));
    let mut outer = Vec::new();
    for alike in folders {
        let height = alike.height;
        let Some(group) = settle(tree, &mut places, Kind::Folders, alike) else {
            continue;
        };
        for &member in &group.members {
            let mark = if member == group.keep { KEPT } else { DOOMED };
            places.mark(member, mark);
        }
        outer.push((height, group));
    }
    outer.sort_unstable_by_key(|(height, group)| {
        (
            Reverse(*height),
            Reverse(group.recoverable),
            group.members[0].0,
        )
    });
    let mut inner: Vec<Group> = files
        .into_iter()
        .filter_map(|alike| settle(tree, &mut places, Kind::Files, alike))
        .collect();
    inner.sort_unstable_by_key(|group| (Reverse(group.recoverable), group.members[0].0));
    outer
        .into_iter()
        .map(|(_, group)| group)
        .chain(inner)
        .collect()
}

/// `None` if deleting a copy could gain nothing.
fn settle(tree: &Tree, places: &mut Places<'_>, kind: Kind, alike: Alike) -> Option<Group> {
    let mut members = alike.members;
    members.retain(|&member| !places.is_doomed(member));
    if members.len() < 2 {
        return None;
    }
    let (keep, reason) = places.choose(&members);
    let mut gains = false;
    let mut recoverable: u64 = 0;
    for &member in members.iter().filter(|&&member| member != keep) {
        if kind == Kind::Folders || !has_several_names(tree, member) {
            gains = true;
            recoverable = recoverable.saturating_add(tree.totals(member).allocated);
        }
    }
    gains.then_some(Group {
        kind,
        members,
        // Only once all groups are known.
        seen: Vec::new(),
        keep,
        reason,
        recoverable,
        digest: alike.digest,
    })
}

/// Sorts by key and then by node, and returns the runs of two or more.
pub(crate) fn shared_runs<K: Ord + Copy>(
    items: &mut [(K, NodeId)],
) -> impl Iterator<Item = &[(K, NodeId)]> {
    items.sort_unstable_by_key(|&(key, node)| (key, node.0));
    items
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|run| run.len() > 1)
}
