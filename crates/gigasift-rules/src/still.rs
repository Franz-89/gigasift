//! Folders nothing has changed in for a year, worth zipping once what a tool
//! can make again is gone.
//!
//! A folder is still when every file in it is, and so is every folder's own
//! date: files extracted today keep old dates, and the folder's date protects
//! them. The regenerable folders left out of the archive do not count. The
//! folder holding one does, even if only the tool changed its date: a project
//! built lately is not left behind.
//!
//! Explorer leaves files of its own around: they keep no folder out, even as
//! system files, and the dates of those Windows rewrites by itself say nothing.

use std::cmp::Reverse;
use std::collections::HashSet;

use gigasift_core::record::Flags;
use gigasift_core::tree::NodeId;

use crate::engine::{Run, Zip};
use crate::pattern::matches;
use crate::types::RuleId;

/// Each open question makes the caller read a whole folder.
const ASKED_AT_MOST: usize = 200;

/// What a folder holds, without the folders removed before zipping it.
#[derive(Clone, Copy)]
struct Content {
    /// Nothing that an archive would refuse or that zipping would break.
    sound: bool,
    newest: i64,
    removed_bytes: u64,
}

struct Still {
    node: NodeId,
    bytes: u64,
    newest: i64,
    /// `None` until the size of the archive is answered.
    saving: Option<u64>,
}

pub(crate) fn still_folders(run: &mut Run<'_>) {
    let data: HashSet<NodeId> = run
        .regenerable
        .iter()
        .filter_map(|&(node, holds_data)| holds_data.then_some(node))
        .collect();
    let removed: HashSet<NodeId> = run
        .proposed_by(RuleId::Regenerable)
        .filter(|node| !data.contains(node))
        .collect();
    let contents = survey(run, &removed);
    let mut found = highest(run, &contents, &removed);
    found.sort_unstable_by_key(|still| (Reverse(still.bytes), still.node.0));

    let mut inner: Vec<(u32, NodeId)> = removed.iter().map(|&n| (run.span(n).start, n)).collect();
    inner.sort_unstable_by_key(|&(at, _)| at);
    let mut open = 0;
    for still in found {
        if still.saving.is_none() {
            if open == ASKED_AT_MOST {
                continue;
            }
            open += 1;
        }
        let span = run.span(still.node);
        let first = inner.partition_point(|&(at, _)| at < span.start);
        let after = inner[first..]
            .iter()
            .take_while(|&&(at, _)| at < span.end)
            .map(|&(_, n)| n)
            .collect();
        match still.saving {
            Some(saving) => run.zip(still.node, saving, still.newest, after),
            None => run.ask_zip(still.node, after),
        }
    }
}

fn recognised(run: &Run<'_>) -> HashSet<NodeId> {
    run.regenerable.iter().map(|&(node, _)| node).collect()
}

/// The children that stay: all but the folders removed beforehand.
fn kept<'a>(
    run: &'a Run<'_>,
    folder: NodeId,
    removed: &'a HashSet<NodeId>,
) -> impl Iterator<Item = NodeId> + 'a {
    run.tree.children(folder).filter(|c| !removed.contains(c))
}

/// One entry for each node id, filled for the nodes that would be archived.
fn survey(run: &Run<'_>, removed: &HashSet<NodeId>) -> Vec<Content> {
    let unreadable: HashSet<NodeId> = run.facts.unreadable.iter().copied().collect();
    let recognised = recognised(run);
    let none = Content {
        sound: false,
        newest: i64::MIN,
        removed_bytes: 0,
    };
    let mut contents = vec![none; run.tree.id_limit()];
    let mut order = vec![run.tree.root()];
    let mut next = 0;
    while let Some(&node) = order.get(next) {
        next += 1;
        let modified = run.tree.own(node).modified;
        let file = !run.tree.flags(node).contains(Flags::DIRECTORY);
        let name = run.tree.name(node);
        let rewritten = file && matches("desktop.ini|Thumbs.db", name);
        let explorers = rewritten || (file && matches("folder.jpg", name));
        let modified = if rewritten { None } else { Some(modified) };
        // A recognised folder that stays may not be what a rebuild would give.
        let sound = modified.is_none_or(|date| run.still_since(date).is_some())
            && !unreadable.contains(&node)
            && !recognised.contains(&node)
            && may_be_archived(run, node, explorers);
        contents[node.0 as usize] = Content {
            sound,
            newest: modified.unwrap_or(i64::MIN),
            removed_bytes: 0,
        };
        order.extend(kept(run, node, removed));
    }
    for &node in order.iter().rev() {
        let mut content = contents[node.0 as usize];
        for child in run.tree.children(node) {
            if removed.contains(&child) {
                let bytes = run.tree.totals(child).allocated;
                content.removed_bytes = content.removed_bytes.saturating_add(bytes);
            } else {
                let below = contents[child.0 as usize];
                content.sound &= below.sound;
                content.newest = content.newest.max(below.newest);
                content.removed_bytes = content.removed_bytes.saturating_add(below.removed_bytes);
            }
        }
        contents[node.0 as usize] = content;
    }
    contents
}

fn may_be_archived(run: &Run<'_>, node: NodeId, explorers: bool) -> bool {
    let flags = run.tree.flags(node);
    let program = !flags.contains(Flags::DIRECTORY) && matches("*.exe|*.dll", run.tree.name(node));
    !program && run.is_archivable(node, explorers)
}

/// The highest folders that qualify and are not rejected.
fn highest(run: &Run<'_>, contents: &[Content], removed: &HashSet<NodeId>) -> Vec<Still> {
    let thresholds = run.facts.thresholds;
    let recognised = recognised(run);
    let mut found = Vec::new();
    let mut stack = vec![run.tree.root()];
    while let Some(folder) = stack.pop() {
        for node in kept(run, folder, removed) {
            // A regenerable folder that stays is not to be taken apart.
            if !run.tree.flags(node).contains(Flags::DIRECTORY) || recognised.contains(&node) {
                continue;
            }
            let content = contents[node.0 as usize];
            let allocated = run.tree.totals(node).allocated;
            let bytes = allocated.saturating_sub(content.removed_bytes);
            let old = run
                .still_since(content.newest)
                .is_some_and(|age| age > run.seconds(thresholds.still_folder_days));
            let qualifies = content.sound
                && old
                && bytes >= thresholds.still_folder_bytes
                && run.may_be_zipped(node);
            let saving = match qualifies.then(|| run.zip_answer(node, bytes)) {
                Some(Zip::Unknown) => None,
                Some(Zip::Saves(saving)) => Some(saving),
                Some(Zip::Rejected) | None => {
                    stack.push(node);
                    continue;
                }
            };
            found.push(Still {
                node,
                bytes,
                newest: content.newest,
                saving,
            });
        }
    }
    found
}
