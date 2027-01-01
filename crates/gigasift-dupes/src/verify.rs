//! The last check before a deletion.

use std::collections::{HashMap, HashSet};
use std::{io, iter};

use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use crate::folders::{CONTENT, digests};
use crate::read::{BUFFER, Content, Failure, retry};
use crate::{Group, Kind, Source, Stamp};

/// What the check found for one copy that is to be deleted.
#[derive(Debug)]
pub struct Checked {
    pub node: NodeId,
    /// Only a copy that is `Ok` may be deleted.
    pub outcome: Result<(), Mismatch>,
}

/// Why a copy is not what its group says.
#[derive(Debug)]
pub enum Mismatch {
    /// The content differs, or changed while being checked.
    Changed,
    Missing,
    Io(io::Error),
    /// It holds data that the comparison does not cover.
    ExtraData,
    /// A folder has not the names it had when scanned.
    Listing,
}

/// Why nothing may be deleted.
#[derive(Debug)]
pub enum VerifyError {
    KeepNotMember,
    NothingDoomed,
    /// The node appears twice among the copies to delete.
    Repeated(NodeId),
    KeepDoomed,
    NotMember(NodeId),
    /// The node lies inside the copy to keep, or holds it.
    Nested(NodeId),
    Cancelled,
    /// The copy to keep failed its own check.
    Keep(Mismatch),
}

/// Reads again the copy to keep and those to delete, and says which of the
/// latter still have the content of the group. Stored fingerprints are not used.
///
/// `keep` is any member of the group, not only the suggested one. Call this
/// immediately before deleting, delete only the nodes whose outcome is `Ok`,
/// and go through the groups in the order of
/// [`Report::groups`](crate::Report::groups). An error means that nothing may be
/// deleted.
///
/// Once all are read, the names and stamps of every copy that passed are looked
/// at again, those of the copy to keep last. A change made after that last look,
/// and so anything after this returns, cannot be seen. Calls, each with the
/// deletions that follow it, must not run at the same time on one volume:
/// two of them could each delete what the other keeps.
///
/// `progress` must be new. Its total grows as each file is opened.
pub fn verify<S: Source>(
    tree: &Tree,
    source: &S,
    group: &Group,
    keep: NodeId,
    doomed: &[NodeId],
    progress: &Progress,
) -> Result<Vec<Checked>, VerifyError> {
    check_request(tree, group, keep, doomed)?;
    let mut checker = Checker {
        tree,
        source,
        progress,
        group,
        buffer: vec![0; BUFFER],
        planned: 0,
    };
    let kept = checker.member(keep, false)?;
    let mut checked = Vec::with_capacity(doomed.len());
    let mut passed = Vec::with_capacity(doomed.len());
    for &node in doomed {
        let outcome = match checker.member(node, true) {
            Ok(seen) => {
                passed.push((checked.len(), seen));
                Ok(())
            }
            Err(Stop::Refused(mismatch)) => Err(mismatch),
            Err(Stop::Cancelled) => return Err(VerifyError::Cancelled),
        };
        checked.push(Checked { node, outcome });
    }
    // Reading the later copies took time, in which an earlier one may have changed.
    for (index, seen) in passed {
        match checker.confirm(&seen) {
            Ok(()) => {}
            Err(Stop::Refused(mismatch)) => checked[index].outcome = Err(mismatch),
            Err(Stop::Cancelled) => return Err(VerifyError::Cancelled),
        }
    }
    // The copy to keep must still be there once all the others were read.
    checker.confirm(&kept)?;
    if progress.is_cancelled() {
        return Err(VerifyError::Cancelled);
    }
    Ok(checked)
}

/// Refuses, before reading anything, whatever could leave no copy.
fn check_request(
    tree: &Tree,
    group: &Group,
    keep: NodeId,
    doomed: &[NodeId],
) -> Result<(), VerifyError> {
    let members: HashSet<NodeId> = group
        .members
        .iter()
        .copied()
        .filter(|&member| tree.contains(member))
        .collect();
    if !members.contains(&keep) {
        return Err(VerifyError::KeepNotMember);
    }
    if doomed.is_empty() {
        return Err(VerifyError::NothingDoomed);
    }
    let above = |node| iter::successors(tree.parent(node), |&n| tree.parent(n));
    let around_keep: HashSet<NodeId> = above(keep).collect();
    let mut seen = HashSet::new();
    for &node in doomed {
        if !seen.insert(node) {
            return Err(VerifyError::Repeated(node));
        }
        if node == keep {
            return Err(VerifyError::KeepDoomed);
        }
        if !members.contains(&node) {
            return Err(VerifyError::NotMember(node));
        }
        if around_keep.contains(&node) || above(node).any(|n| n == keep) {
            return Err(VerifyError::Nested(node));
        }
    }
    Ok(())
}

enum Stop {
    Cancelled,
    Refused(Mismatch),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Refused(match failure {
            Failure::Stopped => return Self::Cancelled,
            Failure::Changed => Mismatch::Changed,
            Failure::Io(error) if error.kind() == io::ErrorKind::NotFound => Mismatch::Missing,
            Failure::Io(error) => Mismatch::Io(error),
        })
    }
}

/// Only for the copy to keep: the others get their mismatch in the result.
impl From<Stop> for VerifyError {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Cancelled => Self::Cancelled,
            Stop::Refused(mismatch) => Self::Keep(mismatch),
        }
    }
}

/// What must still hold of a copy after it was read.
struct Seen {
    folders: Vec<NodeId>,
    stamps: Vec<(NodeId, Stamp)>,
}

struct Checker<'a, S> {
    tree: &'a Tree,
    source: &'a S,
    progress: &'a Progress,
    group: &'a Group,
    buffer: Vec<u8>,
    planned: u64,
}

impl<S: Source> Checker<'_, S> {
    fn member(&mut self, node: NodeId, doomed: bool) -> Result<Seen, Stop> {
        let (folders, files) = self.entries(node);
        self.check_listings(&folders)?;
        let mut stamps = Vec::with_capacity(files.len());
        let mut digests_of_files = HashMap::with_capacity(files.len());
        for &file in &files {
            let (stamp, digest) = self.read(file)?;
            stamps.push((file, stamp));
            digests_of_files.insert(file, digest);
        }
        if doomed {
            for &entry in folders.iter().chain(&files) {
                self.check_cancelled()?;
                if retry(self.progress, || self.source.has_extra_data(entry))? {
                    return Err(Stop::Refused(Mismatch::ExtraData));
                }
            }
        }
        let digest = match self.group.kind {
            Kind::Files => digests_of_files.get(&node).copied(),
            Kind::Folders => digests(self.tree, &folders, CONTENT, |file| {
                digests_of_files.get(&file).copied()
            })
            .get(&node)
            .map(|folder| folder.digest),
        };
        if digest != Some(self.group.digest) {
            return Err(Stop::Refused(Mismatch::Changed));
        }
        let seen = Seen { folders, stamps };
        self.confirm(&seen)?;
        Ok(seen)
    }

    /// The folders of a copy, each before those it holds, and its files.
    fn entries(&self, node: NodeId) -> (Vec<NodeId>, Vec<NodeId>) {
        if self.group.kind == Kind::Files {
            return (Vec::new(), vec![node]);
        }
        let is_folder = |&n: &NodeId| self.tree.flags(n).contains(Flags::DIRECTORY);
        let mut folders: Vec<NodeId> = Some(node).into_iter().filter(is_folder).collect();
        let mut files = Vec::new();
        let mut next = 0;
        while let Some(&folder) = folders.get(next) {
            for child in self.tree.children(folder) {
                if is_folder(&child) {
                    folders.push(child);
                } else {
                    files.push(child);
                }
            }
            next += 1;
        }
        (folders, files)
    }

    fn read(&mut self, node: NodeId) -> Result<(Stamp, [u8; 32]), Stop> {
        self.check_cancelled()?;
        let file = retry(self.progress, || self.source.open(node))?;
        let stamp = retry(self.progress, || self.source.stamp(&file))?;
        self.planned = self.planned.saturating_add(stamp.size);
        self.progress.set_bytes_total(self.planned);
        let mut content = Content {
            file,
            buffer: &mut self.buffer,
            progress: self.progress,
        };
        let digest = content.whole(stamp.size)?;
        if retry(self.progress, || self.source.stamp(&content.file))? != stamp {
            return Err(Stop::Refused(Mismatch::Changed));
        }
        self.progress.add_items(1);
        Ok((stamp, digest))
    }

    /// The names and the stamps are those that were there while reading.
    fn confirm(&self, seen: &Seen) -> Result<(), Stop> {
        self.check_listings(&seen.folders)?;
        for &(node, stamp) in &seen.stamps {
            self.check_cancelled()?;
            let file = retry(self.progress, || self.source.open(node))?;
            if retry(self.progress, || self.source.stamp(&file))? != stamp {
                return Err(Stop::Refused(Mismatch::Changed));
            }
        }
        Ok(())
    }

    fn check_listings(&self, folders: &[NodeId]) -> Result<(), Stop> {
        for &folder in folders {
            self.check_cancelled()?;
            let mut found = retry(self.progress, || self.source.list(folder))?;
            found.sort_unstable();
            let mut expected: Vec<&[u8]> = self
                .tree
                .children(folder)
                .map(|child| self.tree.name(child))
                .collect();
            expected.sort_unstable();
            if !found.iter().map(Vec::as_slice).eq(expected) {
                return Err(Stop::Refused(Mismatch::Listing));
            }
        }
        Ok(())
    }

    fn check_cancelled(&self) -> Result<(), Stop> {
        if self.progress.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
