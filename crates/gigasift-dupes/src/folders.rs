//! Folders with the same names, structure and content.

use std::collections::HashMap;

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::Source;
use crate::bits::Bits;
use crate::groups::{Alike, shared_runs};
use crate::keep::has_several_names;
use crate::read::{Reader, Stopped};
use crate::select::Selection;

/// Keeps folder digests apart from file digests and from one another.
const SHAPE: &str = "gigasift-dupes 2026-12-27 folder shape";
const EDGES: &str = "gigasift-dupes 2026-12-27 folder edges";
pub(crate) const CONTENT: &str = "gigasift-dupes 2026-12-27 folder content";

#[derive(Clone, Copy)]
pub(crate) struct Folder {
    pub(crate) digest: [u8; 32],
    /// One more than the tallest folder inside.
    height: u32,
}

/// Every list of folders here goes from each folder towards what it holds, so
/// reading it backwards meets the content of a folder before the folder.
pub(crate) fn alike_folders<S: Source>(
    tree: &Tree,
    selection: &Selection,
    reader: &mut Reader<'_, S>,
    min_size: u64,
) -> Result<Vec<Alike>, Stopped> {
    let (folders, bytes) = whole_folders(tree, selection);
    // Names are hashed only where sizes and counts already match.
    let mut by_totals: Vec<_> = folders
        .iter()
        .map(|&node| (node, tree.totals(node), bytes[&node]))
        .filter(|&(_, _, bytes)| bytes >= min_size.max(1))
        .map(|(node, totals, bytes)| ((bytes, totals.files, totals.dirs), node))
        .collect();
    let likely = shared_nodes(&mut by_totals);
    let shapes = digests(
        tree,
        &with_content(tree, &folders, &likely),
        SHAPE,
        |file| {
            let mut size = [0; 32];
            size[..8].copy_from_slice(&tree.totals(file).logical.to_le_bytes());
            Some(size)
        },
    );
    let mut by_shape: Vec<_> = likely
        .iter()
        .filter_map(|&node| Some((shapes.get(&node)?.digest, node)))
        .collect();
    let same_shape = shared_nodes(&mut by_shape);

    // The ends of the files rule out most folders before any is read in full.
    let below = with_content(tree, &folders, &same_shape);
    reader.edges(&files_with_content(tree, &below))?;
    let ends = digests(tree, &below, EDGES, |file| {
        if tree.totals(file).logical == 0 {
            return Some([0; 32]);
        }
        let mut value = [0; 32];
        value[..16].copy_from_slice(&reader.print(file)?.edges);
        Some(value)
    });
    let mut by_ends: Vec<_> = same_shape
        .iter()
        .filter_map(|&node| Some((ends.get(&node)?.digest, node)))
        .collect();
    let alike = shared_nodes(&mut by_ends);

    let below = with_content(tree, &folders, &alike);
    reader.full(&files_with_content(tree, &below))?;
    let contents = digests(tree, &below, CONTENT, |file| {
        if tree.totals(file).logical == 0 {
            return Some(*blake3::hash(b"").as_bytes());
        }
        reader.print(file)?.full
    });

    let mut by_content: Vec<_> = alike
        .iter()
        .filter_map(|&node| Some((contents.get(&node)?.digest, node)))
        .collect();
    Ok(shared_runs(&mut by_content)
        .map(|run| Alike {
            height: contents[&run[0].1].height,
            digest: run[0].0,
            members: run.iter().map(|&(_, node)| node).collect(),
        })
        .collect())
}

/// The nodes whose key another one has too.
fn shared_nodes<K: Ord + Copy>(keyed: &mut [(K, NodeId)]) -> Vec<NodeId> {
    shared_runs(keyed)
        .flatten()
        .map(|&(_, node)| node)
        .collect()
}

/// The files directly in these folders that have something to read.
fn files_with_content(tree: &Tree, folders: &[NodeId]) -> Vec<NodeId> {
    folders
        .iter()
        .flat_map(|&folder| tree.children(folder))
        .filter(|&child| !is_folder(tree, child) && tree.totals(child).logical > 0)
        .collect()
}

fn is_folder(tree: &Tree, node: NodeId) -> bool {
    tree.flags(node).contains(Flags::DIRECTORY)
}

/// The folders that could be deleted as a whole, since nothing in them is left
/// out of the search or has a further name somewhere, and the bytes of the files
/// below each. A folder's own size differs between identical ones.
fn whole_folders(tree: &Tree, selection: &Selection) -> (Vec<NodeId>, HashMap<NodeId, u64>) {
    let mut folders = selection.folders(tree);
    let mut bytes: HashMap<NodeId, u64> = HashMap::new();
    'folders: for &folder in folders.iter().rev() {
        if selection.holds_ineligible(folder) {
            continue;
        }
        let mut sum: u64 = 0;
        for child in tree.children(folder) {
            let size = if is_folder(tree, child) {
                bytes.get(&child).copied()
            } else {
                (!has_several_names(tree, child)).then(|| tree.totals(child).logical)
            };
            let Some(size) = size else {
                continue 'folders;
            };
            sum = sum.saturating_add(size);
        }
        bytes.insert(folder, sum);
    }
    folders.retain(|folder| bytes.contains_key(folder));
    (folders, bytes)
}

/// The `chosen` folders and all those inside them, each once.
fn with_content(tree: &Tree, folders: &[NodeId], chosen: &[NodeId]) -> Vec<NodeId> {
    let mut wanted = Bits::new(tree.id_limit());
    for &folder in chosen {
        wanted.insert(folder);
    }
    let mut found = Vec::new();
    for &folder in folders {
        let inside = tree.parent(folder).is_some_and(|p| wanted.contains(p));
        if inside {
            wanted.insert(folder);
        }
        if wanted.contains(folder) {
            found.push(folder);
        }
    }
    found
}

/// A digest of each folder over the names, kinds and values of what it holds.
/// A folder has none if one of its files has no value.
pub(crate) fn digests(
    tree: &Tree,
    folders: &[NodeId],
    context: &str,
    file: impl Fn(NodeId) -> Option<[u8; 32]>,
) -> HashMap<NodeId, Folder> {
    let mut done: HashMap<NodeId, Folder> = HashMap::new();
    let mut entries: Vec<(&[u8], bool, [u8; 32])> = Vec::new();
    'folders: for &folder in folders.iter().rev() {
        entries.clear();
        let mut height = 1;
        for child in tree.children(folder) {
            let is_folder = is_folder(tree, child);
            let value = if is_folder {
                done.get(&child).map(|inner| {
                    height = height.max(inner.height.saturating_add(1));
                    inner.digest
                })
            } else {
                file(child)
            };
            let Some(value) = value else {
                continue 'folders;
            };
            entries.push((tree.name(child), is_folder, value));
        }
        entries.sort_unstable();
        let mut hasher = blake3::Hasher::new_derive_key(context);
        for &(name, is_folder, value) in &entries {
            hasher.update(&(name.len() as u64).to_le_bytes());
            hasher.update(name);
            hasher.update(&[u8::from(is_folder)]);
            hasher.update(&value);
        }
        let digest = *hasher.finalize().as_bytes();
        done.insert(folder, Folder { digest, height });
    }
    done
}
