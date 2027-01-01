//! The items that the user chose to ignore, kept as full paths.

use std::path::MAIN_SEPARATOR;

use unhoard_core::tree::{NodeId, Tree};

/// The full path of an item, spelled as in the tree. `None` if it is not all text, so that it
/// could not be found again from the settings.
pub(crate) fn path_of(tree: &Tree, node: NodeId) -> Option<String> {
    let mut path = String::new();
    for name in tree.path(node) {
        if !path.is_empty() && !path.ends_with(MAIN_SEPARATOR) {
            path.push(MAIN_SEPARATOR);
        }
        path.push_str(std::str::from_utf8(name).ok()?);
    }
    Some(path)
}

/// What is at `path` in the tree, or the root if that is or lies in it. More than one where
/// names are doubled, as in a tree read while a folder was being replaced.
pub(crate) fn nodes_at(tree: &Tree, path: &str) -> Vec<NodeId> {
    let separator = MAIN_SEPARATOR as u8;
    let root = tree.name(tree.root());
    let path = path.as_bytes();
    if below(root, path, separator).is_some() {
        return vec![tree.root()];
    }
    let Some(rest) = below(path, root, separator) else {
        return Vec::new();
    };
    let mut nodes = vec![tree.root()];
    for name in rest.split(|&byte| byte == separator) {
        nodes = nodes
            .iter()
            .flat_map(|&folder| tree.children(folder))
            .filter(|&child| tree.name(child) == name)
            .collect();
    }
    nodes
}

/// What follows `folder` in `path`, empty if they are the same.
fn below<'a>(path: &'a [u8], folder: &[u8], separator: u8) -> Option<&'a [u8]> {
    let rest = path.strip_prefix(folder)?;
    if rest.is_empty() || folder.ends_with(&[separator]) {
        return Some(rest);
    }
    rest.strip_prefix(&[separator])
}
