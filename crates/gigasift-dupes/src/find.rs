//! The search: which files have the same content.

use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use crate::folders::alike_folders;
use crate::groups::{Alike, arrange, shared_runs};
use crate::keep::KeepReason;
use crate::read::{Reader, Stopped};
use crate::select::Selection;
use crate::{Fingerprint, Options, Source, Sums, Unread};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Files,
    Folders,
}

/// Two or more nodes with the same content.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Group {
    /// The tree that was searched, by its [`Tree::number`]. The numbers below are those of this
    /// tree alone: after a new scan the duplicates have to be searched for again.
    pub tree: u64,
    pub kind: Kind,
    /// In node order. What an operation moved is to be taken out, with
    /// [`remove_gone`](crate::remove_gone).
    pub members: Vec<NodeId>,
    /// What the search saw of each member, in the same order, as [`Sums`] tells it.
    /// [`Group::is_as_seen`] compares it with a tree.
    pub seen: Vec<u64>,
    /// The member best left alone.
    pub keep: NodeId,
    pub reason: KeepReason,
    /// Bytes on disk of the other members.
    pub recoverable: u64,
    pub digest: [u8; 32],
}

#[derive(Debug, Default)]
pub struct Report {
    /// Delete in this order: a group may lie inside the kept copy of an earlier
    /// one, which must be compared while it is still whole. So one plan is not to
    /// take from both: it takes one operation for each level, the outer group
    /// first.
    pub groups: Vec<Group>,
    /// Sum over the groups.
    pub recoverable: u64,
    pub unread: Vec<Unread>,
    /// Replaces the fingerprints given to the search. Empty where no file id lasts.
    pub fingerprints: Vec<Fingerprint>,
}

/// The search stopped on request.
#[derive(Debug)]
pub struct Cancelled {
    /// Give these to the next search to resume. Empty where no file id lasts.
    pub fingerprints: Vec<Fingerprint>,
}

/// Searches the tree for files with the same content, reading them through
/// `source`. `known` spares reading the files that did not change: its entries
/// are matched by file id, which is unique only within a volume, so the caller
/// keeps one list per volume. Those whose id does not last, as
/// [`Source::lasting_id`] tells, are neither used nor given back.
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
        compare(tree, &selection, &mut reader, options).and_then(|mut groups| {
            note_seen(tree, source, &mut groups, progress)?;
            Ok(groups)
        })
    };
    let (fingerprints, unread) = reader.finish();
    match groups {
        Ok(groups) if !progress.is_cancelled() => Ok(Report {
            recoverable: groups
                .iter()
                .fold(0, |sum, group| sum.saturating_add(group.recoverable)),
            groups,
            unread,
            fingerprints,
        }),
        _ => Err(Cancelled { fingerprints }),
    }
}

fn compare<S: Source>(
    tree: &Tree,
    selection: &Selection,
    reader: &mut Reader<'_, S>,
    options: &Options<'_>,
) -> Result<Vec<Group>, Stopped> {
    let folders = alike_folders(tree, selection, reader, options.min_size)?;
    let files = alike_files(reader, selection.same_size())?;
    Ok(arrange(tree, options.transient, folders, files))
}

/// Notes what the tree tells of each member, now that their contents are known to be equal.
fn note_seen<S: Source>(
    tree: &Tree,
    source: &S,
    groups: &mut [Group],
    progress: &Progress,
) -> Result<(), Stopped> {
    let mut sums = Sums::new(tree, |file_id| source.lasting_id(file_id));
    sums.stop_with(Some(progress));
    for group in groups {
        // The tree has all members.
        let seen = group.members.iter().map(|&member| sums.of(member));
        group.seen = seen.collect::<Option<_>>().ok_or(Stopped)?;
    }
    Ok(())
}

/// Nodes with the value they are compared by.
type Keyed<K> = Vec<(K, NodeId)>;

/// Reads the ends of the candidates, then all of those whose ends match.
fn alike_files<S: Source>(
    reader: &mut Reader<'_, S>,
    candidates: &[(u64, NodeId)],
) -> Result<Vec<Alike>, Stopped> {
    let nodes: Vec<NodeId> = candidates.iter().map(|&(_, node)| node).collect();
    reader.edges(&nodes)?;
    let mut by_edges: Keyed<(u64, [u8; 16])> = candidates
        .iter()
        .filter_map(|&(size, node)| Some(((size, reader.print(node)?.edges), node)))
        .collect();
    let alike: Keyed<(u64, [u8; 16])> = shared_runs(&mut by_edges).flatten().copied().collect();
    let nodes: Vec<NodeId> = alike.iter().map(|&(_, node)| node).collect();
    reader.full(&nodes)?;
    let mut by_content: Keyed<(u64, [u8; 32])> = alike
        .iter()
        .filter_map(|&((size, _), node)| Some(((size, reader.print(node)?.full?), node)))
        .collect();
    Ok(shared_runs(&mut by_content)
        .map(|run| Alike {
            height: 0,
            digest: run[0].0.1,
            members: run.iter().map(|&(_, node)| node).collect(),
        })
        .collect())
}

#[cfg(test)]
mod folder_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod updated_tests;
