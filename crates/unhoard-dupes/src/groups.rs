//! Turns nodes with equal content into groups that can be acted on: nothing is
//! counted twice, each group has a copy to keep, and the order is safe.

use std::cmp::Reverse;
use std::mem;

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

impl Group {
    /// Takes out the members that are `gone`, with what the search saw of them, once an operation
    /// moved them. Their numbers in the tree can go to new entries, which would then be taken for
    /// members that changed.
    ///
    /// A member in a folder that was moved is gone with it, though the operation names only the
    /// folder. Work out which are gone before the changes are applied to the tree: after that their
    /// numbers can be those of other entries.
    ///
    /// The group is to be kept also with one member left: only by it the user is told that the
    /// last copy goes. If the one to keep is taken out, or `tree` no longer has it, another of
    /// those that it has is suggested, with `transient` as in [`Options`](crate::Options); what the
    /// search kept or not around it does not count any more. `tree` is that of the group, brought
    /// up to date or not. `gone` is asked once about each member.
    pub fn remove(
        &mut self,
        tree: &Tree,
        transient: &[NodeId],
        mut gone: impl FnMut(NodeId) -> bool,
    ) {
        let mut sums = mem::take(&mut self.seen).into_iter();
        self.members.retain(|&member| {
            let sum = sums.next();
            let stays = !gone(member);
            self.seen.extend(sum.filter(|_| stays));
            stays
        });
        let there = self.members.iter().copied();
        let there: Vec<NodeId> = there.filter(|&member| tree.contains(member)).collect();
        if !there.contains(&self.keep) && !there.is_empty() {
            (self.keep, self.reason) = Places::new(tree, transient).choose(&there);
        }
        self.recoverable = recoverable(tree, self.kind, &there, self.keep).unwrap_or(0);
    }
}

/// What the members but `keep` take up on the disk, `None` if deleting them could gain nothing.
fn recoverable(tree: &Tree, kind: Kind, members: &[NodeId], keep: NodeId) -> Option<u64> {
    let others = members.iter().filter(|&&member| member != keep);
    let gains = others.filter(|&&member| kind == Kind::Folders || !has_several_names(tree, member));
    let sizes = gains.map(|&member| tree.totals(member).allocated);
    sizes.reduce(u64::saturating_add)
}

/// `None` if deleting a copy could gain nothing.
fn settle(tree: &Tree, places: &mut Places<'_>, kind: Kind, alike: Alike) -> Option<Group> {
    let mut members = alike.members;
    members.retain(|&member| !places.is_doomed(member));
    if members.len() < 2 {
        return None;
    }
    let (keep, reason) = places.choose(&members);
    let recoverable = recoverable(tree, kind, &members, keep)?;
    Some(Group {
        tree: tree.number(),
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
