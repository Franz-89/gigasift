//! The search: which files have the same content.

use std::cmp::Reverse;

use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};

use crate::read::{Reader, Stopped};
use crate::select::Selection;
use crate::{Fingerprint, Options, Source, Unread};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Files,
    Folders,
}

/// Two or more nodes with the same content.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Group {
    pub kind: Kind,
    pub members: Vec<NodeId>,
    pub digest: [u8; 32],
}

#[derive(Debug)]
pub struct Report {
    pub groups: Vec<Group>,
    pub unread: Vec<Unread>,
    /// Replaces the fingerprints given to the search.
    pub fingerprints: Vec<Fingerprint>,
}

/// The search stopped on request.
#[derive(Debug)]
pub struct Cancelled {
    /// Give these to the next search to resume.
    pub fingerprints: Vec<Fingerprint>,
}

/// Searches the tree for files with the same content, reading them through
/// `source`. `known` spares reading the files that did not change: its entries
/// are matched by file id, which is unique only within a volume, so the caller
/// keeps one list per volume.
///
/// `progress` must be new. Its total bytes are an upper bound of what will be
/// read, and grow when a further pass over some files turns out to be needed.
/// Each file counts once among the items.
pub fn find<S: Source>(
    tree: &Tree,
    source: &S,
    options: &Options<'_>,
    known: &[Fingerprint],
    progress: &Progress,
) -> Result<Report, Cancelled> {
    let mut reader = Reader::new(tree, source, options.readers, known, progress);
    let groups = if progress.is_cancelled() {
        Err(Stopped)
    } else {
        let selection = Selection::new(tree, options);
        file_groups(&mut reader, selection.same_size())
    };
    let (fingerprints, unread) = reader.finish();
    match groups {
        Ok(groups) if !progress.is_cancelled() => Ok(Report {
            groups,
            unread,
            fingerprints,
        }),
        _ => Err(Cancelled { fingerprints }),
    }
}

/// Nodes with the value they are compared by.
type Keyed<K> = Vec<(K, NodeId)>;

/// Reads the ends of the candidates, then all of those whose ends match.
fn file_groups<S: Source>(
    reader: &mut Reader<'_, S>,
    candidates: &[(u64, NodeId)],
) -> Result<Vec<Group>, Stopped> {
    let nodes: Vec<NodeId> = candidates.iter().map(|&(_, node)| node).collect();
    reader.edges(&nodes)?;
    let mut by_edges: Keyed<(u64, [u8; 16])> = candidates
        .iter()
        .filter_map(|&(size, node)| Some(((size, reader.print(node)?.edges), node)))
        .collect();
    let alike: Keyed<(u64, [u8; 16])> = shared_runs(&mut by_edges).flatten().copied().collect();
    let nodes: Vec<NodeId> = alike.iter().map(|&(_, node)| node).collect();
    reader.full(&nodes)?;
    // The largest first.
    let mut by_content: Keyed<(Reverse<u64>, [u8; 32])> = alike
        .iter()
        .filter_map(|&((size, _), node)| Some(((Reverse(size), reader.print(node)?.full?), node)))
        .collect();
    let mut groups: Vec<(Reverse<u64>, Group)> = shared_runs(&mut by_content)
        .map(|run| {
            let ((size, digest), _) = run[0];
            let group = Group {
                kind: Kind::Files,
                members: run.iter().map(|&(_, node)| node).collect(),
                digest,
            };
            (size, group)
        })
        .collect();
    groups.sort_unstable_by_key(|(size, group)| (*size, group.members[0].0));
    Ok(groups.into_iter().map(|(_, group)| group).collect())
}

/// Sorts by key and then by node, and returns the runs of two or more.
fn shared_runs<K: Ord + Copy>(items: &mut [(K, NodeId)]) -> impl Iterator<Item = &[(K, NodeId)]> {
    items.sort_unstable_by_key(|&(key, node)| (key, node.0));
    items
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|run| run.len() > 1)
}

#[cfg(test)]
mod tests;
