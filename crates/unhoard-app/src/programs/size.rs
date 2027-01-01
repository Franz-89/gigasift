//! How much space the programs take, from a scan that is already there.

use unhoard_core::tree::{NodeId, Tree};

use super::{Program, Space};
use crate::settings::nodes_at;

/// The space of each program, in the same order. A folder that two programs have is counted for
/// neither, and what a program has inside the folder of another is counted for the inner one only.
/// What is not in the scan keeps the size that it says.
pub fn measure(programs: &[Program], tree: &Tree) -> Vec<Space> {
    let folders: Vec<Option<NodeId>> = programs
        .iter()
        .map(|program| folder_node(tree, program.folder.as_deref()?))
        .collect();
    let owners = |node: NodeId| {
        let same = folders.iter().filter(|&&folder| folder == Some(node));
        same.count()
    };
    // The nearest folder of a program around each one, where the inner space is taken from.
    let mut inner = vec![0u64; programs.len()];
    let mut counted: Vec<NodeId> = Vec::new();
    for &node in folders.iter().flatten() {
        if counted.contains(&node) {
            continue;
        }
        counted.push(node);
        let mut above = tree.parent(node);
        while let Some(folder) = above {
            if let Some(outer) = folders.iter().position(|&other| other == Some(folder)) {
                inner[outer] += tree.totals(node).allocated;
                break;
            }
            above = tree.parent(folder);
        }
    }
    let spaces = programs.iter().zip(&folders).zip(inner);
    spaces
        .map(|((program, &folder), inner)| match folder {
            Some(node) if owners(node) == 1 => {
                Space::Measured(tree.totals(node).allocated.saturating_sub(inner))
            }
            _ => program.declared.map_or(Space::Unknown, Space::Declared),
        })
        .collect()
}

/// Not the root: a program around all that was scanned is not seen whole.
fn folder_node(tree: &Tree, path: &str) -> Option<NodeId> {
    match nodes_at(tree, path)[..] {
        [node] if node != tree.root() => Some(node),
        _ => None,
    }
}
