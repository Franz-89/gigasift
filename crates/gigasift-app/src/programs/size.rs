//! How much space the programs take.

use std::collections::HashMap;

use gigasift_core::tree::{NodeId, Tree};

use super::{Program, Space};
use crate::settings::nodes_at;

/// The space of each program, in the same order, from a scan that is already there. What is not
/// in the scan keeps the size that it says.
pub fn measure(programs: &[Program], tree: &Tree) -> Vec<Space> {
    measure_with(programs, |folder| {
        folder_node(tree, folder).map(|node| tree.totals(node).allocated)
    })
}

/// [`measure`] with the space that `size_of` finds in each folder, asked once for each. A folder
/// that two programs have is counted for neither, and what a program has inside the folder of
/// another is counted for the inner one only.
pub fn measure_with(
    programs: &[Program],
    mut size_of: impl FnMut(&str) -> Option<u64>,
) -> Vec<Space> {
    let folders = || {
        programs
            .iter()
            .filter_map(|program| program.folder.as_deref())
    };
    let mut owners: HashMap<&str, usize> = HashMap::new();
    for folder in folders() {
        *owners.entry(folder).or_default() += 1;
    }
    let sizes: HashMap<&str, u64> = owners
        .keys()
        .filter_map(|&folder| Some((folder, size_of(folder)?)))
        .collect();
    // What the folders right inside each one take.
    let mut inner: HashMap<&str, u64> = HashMap::new();
    for (&folder, &size) in &sizes {
        let around = sizes.keys().filter(|&&other| is_inside(folder, other));
        if let Some(&nearest) = around.max_by_key(|other| other.len()) {
            *inner.entry(nearest).or_default() += size;
        }
    }
    programs
        .iter()
        .map(|program| {
            let folder = program
                .folder
                .as_deref()
                .filter(|folder| owners[folder] == 1);
            match folder.and_then(|folder| Some((folder, sizes.get(folder)?))) {
                Some((folder, size)) => {
                    let inner = inner.get(folder).copied().unwrap_or_default();
                    Space::Measured(size.saturating_sub(inner))
                }
                None => program.declared.map_or(Space::Unknown, Space::Declared),
            }
        })
        .collect()
}

/// Both are spelled as on the disk.
pub(super) fn is_inside(folder: &str, other: &str) -> bool {
    folder
        .strip_prefix(other)
        .is_some_and(|rest| rest.starts_with(std::path::MAIN_SEPARATOR))
}

/// Not the root: a program around all that was scanned is not seen whole.
fn folder_node(tree: &Tree, path: &str) -> Option<NodeId> {
    match nodes_at(tree, path)[..] {
        [node] if node != tree.root() => Some(node),
        _ => None,
    }
}
