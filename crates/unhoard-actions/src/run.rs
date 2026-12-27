//! Carries out a plan: one item at a time, each checked on the disk right before
//! it is moved. Nothing here deletes for good.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io;
use std::ops::ControlFlow;
use std::sync::Arc;

use unhoard_core::change::{Change, OwnedLink, OwnedRecord};
use unhoard_core::record::Flags;
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};

use crate::contents::{
    Difference, Doubles, Expected, LinkedSizes, Mismatch, Walk, difference, scanned,
};
use crate::plan::{Action, Item, Plan};
use crate::platform::{Failure, Kind, NoBin, Platform, RecycleError, Size, State};

#[cfg(test)]
mod tests;

/// Where each operation is written down, so that an interruption leaves a trace.
pub trait Ledger {
    /// Called before an item is touched. If it fails, it is not.
    fn intend(&mut self, intent: &Intent<'_>) -> io::Result<Ticket>;
    /// Called once the fate of the item is known.
    fn settle(&mut self, ticket: Ticket, ending: &Ending) -> io::Result<()>;
}

/// What is about to be done.
#[derive(Clone, Copy, Debug)]
pub struct Intent<'a> {
    /// The names of the path, the root first.
    pub path: &'a [&'a [u8]],
    pub action: Action,
    /// Logical size of the item, as in [`Item::logical`].
    pub size: u64,
}

/// Ties an ending to its intent. The ledger chooses the value.
#[derive(PartialEq, Eq, Debug)]
pub struct Ticket(pub u64);

/// What became of an item, for the ledger.
#[derive(Clone, Debug)]
pub enum Ending {
    InBin,
    SetAside(NoBin),
    Skipped(Skip),
    /// As in [`Status::Failed`].
    Failed(Failure),
}

/// Why an item was left alone. The disk is as it was, except for an archive
/// already made: see [`Done::written`].
#[derive(Clone, Debug)]
pub enum Skip {
    /// Nothing is at its path.
    Missing,
    /// Something else is there, a link in place of a file or folder included.
    Replaced,
    /// The file was written to since the scan.
    Changed,
    /// The folder holds something the scan did not see.
    Unexpected,
    /// Something in the folder is not as the scan saw it.
    ContentChanged,
    /// The tree has two entries with one path, at the item, around it or in it:
    /// they cannot be told apart.
    Ambiguous,
    /// The content of the folder could not be listed.
    Unreadable(Failure),
    /// What had to go to the Bin first, [`Item::after`], did not.
    NotCleared,
    /// The check of the caller refused.
    Refused(Arc<dyn Error + Send + Sync>),
    /// For a zip: the Bin does not take the original, which stays.
    NoBin(NoBin),
    /// Cancelled before the move.
    Cancelled,
}

/// The check of the caller, run on each item before the last one on the disk.
/// For a zip it makes the archive.
pub type Before<'a> = dyn FnMut(&Item) -> Result<Prepared, Box<dyn Error + Send + Sync>> + 'a;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Prepared {
    /// Size of the archive just made; zero for a plain check.
    pub written: u64,
}

/// How an item was found, kept after the tree has changed.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Identity {
    path: Vec<Vec<u8>>,
    state: State,
}

/// An item now in the Bin.
#[derive(Debug)]
pub struct InBin<R> {
    identity: Identity,
    receipt: Option<R>,
}

impl<R> InBin<R> {
    pub fn path(&self) -> &[Vec<u8>] {
        &self.identity.path
    }

    /// `None` if the item could not be found in the Bin again.
    pub fn receipt(&self) -> Option<&R> {
        self.receipt.as_ref()
    }
}

/// An item the Bin does not take. It is where it was, for the user to decide.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SetAside {
    identity: Identity,
    why: NoBin,
}

impl SetAside {
    pub fn path(&self) -> &[Vec<u8>] {
        &self.identity.path
    }

    pub fn why(&self) -> NoBin {
        self.why
    }
}

#[derive(Debug)]
pub enum Status<R> {
    InBin(InBin<R>),
    SetAside(SetAside),
    Skipped(Skip),
    /// The system gave an error. If it came from the move itself, it is not
    /// known whether the item moved: see [`Outcome::rescan`].
    Failed(Failure),
    /// The operation stopped before it.
    NotReached,
}

/// What happened to one item of the plan.
#[derive(Debug)]
pub struct Done<R> {
    pub status: Status<R>,
    /// Size of the archive made for it, zero if none. The archive stays even if
    /// the original then did too: it is never deleted here.
    pub written: u64,
}

/// Why the operation did not go through the whole plan, or could not write it
/// down.
#[derive(Debug)]
pub enum Stop {
    Cancelled,
    Ledger {
        error: io::Error,
        /// The ending of the last item acted on was not written.
        unrecorded: bool,
    },
}

#[derive(Debug)]
pub struct Outcome<R> {
    /// One for each item of the plan, in the same order.
    pub results: Vec<Done<R>>,
    /// Disk space of what is now in the Bin: it is not free yet. It is an
    /// estimate from the scan, which counts what had already vanished from the
    /// items.
    pub in_bin: u64,
    /// Bytes of the archives made.
    pub written: u64,
    /// What [`Tree::apply`] needs to show what was taken away.
    pub changes: Vec<Change>,
    /// Paths, as of [`Tree::path`], where the disk is not as the tree says or it
    /// is not known what is left. Read what is at each, or, if nothing is there,
    /// the nearest folder that still exists. Read the folder of a zip whose [`Done::written`] is not zero
    /// too: the archive is new.
    pub rescan: Vec<Vec<Vec<u8>>>,
    pub stopped: Option<Stop>,
}

/// Moves the items of a plan to the Bin, and zips those that ask for it.
///
/// An error on one item does not stop the others. Cancelling `progress` stops at
/// any point before the move of an item, never during it; `progress` counts the
/// items dealt with and their logical size.
///
/// Takes time linear in the items, what they hold and the folders around them,
/// plus the length of the path of each item, which systems limit.
pub fn run<P: Platform>(
    plan: &Plan<'_>,
    platform: &P,
    before: &mut Before<'_>,
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> Outcome<P::Receipt> {
    let tree = plan.tree();
    let items = plan.items();
    let mut results: Vec<Done<P::Receipt>> = Vec::with_capacity(items.len());
    let mut rescan = Vec::new();
    let mut stopped = None;
    let mut linked = LinkedSizes::new();
    let mut doubles = Doubles::default();

    for item in items {
        if stopped.is_none() && progress.is_cancelled() {
            stopped = Some(Stop::Cancelled);
        }
        if stopped.is_some() {
            break;
        }

        // Those for the Bin come before the zips they are taken out of.
        let cleared = item.after.iter().all(|&first| {
            let status = results.get(first).map(|done| &done.status);
            matches!(status, Some(Status::InBin(_)))
        });
        let path = tree.path(item.node);
        let intent = Intent {
            path: &path,
            action: item.action,
            size: item.logical,
        };
        let ticket = match ledger.intend(&intent) {
            Ok(ticket) => ticket,
            Err(error) => {
                stopped = Some(Stop::Ledger {
                    error,
                    unrecorded: false,
                });
                break;
            }
        };
        let done = if cleared {
            let left_out = item.after.iter().map(|&first| items[first].node).collect();
            let doubled = doubles.on_path(tree, item.node);
            let target = Target::new(tree, item.node, &path, doubled, &left_out, &mut linked);
            act(item, target, platform, before, progress)
        } else {
            Done {
                status: Status::Skipped(Skip::NotCleared),
                written: 0,
            }
        };
        if let Err(error) = ledger.settle(ticket, &done.status.ending()) {
            stopped = Some(Stop::Ledger {
                error,
                unrecorded: true,
            });
        }

        if done.status.disk_differs() {
            rescan.push(owned(&path));
        }
        if matches!(done.status, Status::Skipped(Skip::Cancelled)) && stopped.is_none() {
            stopped = Some(Stop::Cancelled);
        }
        progress.add_items(1);
        progress.add_bytes(item.logical);
        results.push(done);
    }

    results.resize_with(items.len(), || Done {
        status: Status::NotReached,
        written: 0,
    });
    let gone = |item: usize| matches!(results[item].status, Status::InBin(_));
    let taken = (0..items.len()).filter(|&item| gone(item));
    let shared = plan.shared().iter();
    let shared = shared.filter(|group| group.items.iter().all(|&item| gone(item)));
    let in_bin = taken
        .clone()
        .map(|item| items[item].space)
        .chain(shared.map(|group| group.allocated))
        .fold(0, u64::saturating_add);
    let written = results.iter().map(|done| done.written);
    let written = written.fold(0, u64::saturating_add);
    let changes = changes(tree, taken.map(|item| items[item].node));

    Outcome {
        results,
        in_bin,
        written,
        changes,
        rescan,
        stopped,
    }
}

impl<R> Status<R> {
    /// Only for an item that was dealt with.
    fn ending(&self) -> Ending {
        match self {
            Self::InBin(_) => Ending::InBin,
            Self::SetAside(aside) => Ending::SetAside(aside.why),
            Self::Skipped(skip) => Ending::Skipped(skip.clone()),
            Self::Failed(failure) => Ending::Failed(failure.clone()),
            Self::NotReached => Ending::Skipped(Skip::Cancelled),
        }
    }

    fn disk_differs(&self) -> bool {
        match self {
            Self::Failed(_) => true,
            Self::Skipped(skip) => matches!(
                skip,
                Skip::Missing
                    | Skip::Replaced
                    | Skip::Changed
                    | Skip::Unexpected
                    | Skip::ContentChanged
                    | Skip::Ambiguous
                    | Skip::Unreadable(_)
            ),
            Self::InBin(_) | Self::SetAside(_) | Self::NotReached => false,
        }
    }
}

fn owned(path: &[&[u8]]) -> Vec<Vec<u8>> {
    path.iter().map(|name| name.to_vec()).collect()
}

/// What an item has to be for it to be acted on.
struct Target<'p> {
    path: &'p [&'p [u8]],
    /// The path does not name one entry of the tree.
    doubled: bool,
    state: State,
    /// For a folder; `None` also if its entries cannot be told apart.
    content: Option<Expected>,
}

impl<'p> Target<'p> {
    fn new(
        tree: &Tree,
        node: NodeId,
        path: &'p [&'p [u8]],
        doubled: bool,
        left_out: &HashSet<NodeId>,
        linked: &mut LinkedSizes,
    ) -> Self {
        let state = scanned(tree, node, linked);
        let content = match state.kind {
            Kind::Directory => Expected::new(tree, node, left_out, linked),
            Kind::File | Kind::Link => None,
        };
        Self {
            path,
            doubled,
            state,
            content,
        }
    }

    fn identity(&self) -> Identity {
        Identity {
            path: owned(self.path),
            state: self.state,
        }
    }
}

/// Why an item does not get to the Bin.
enum Problem {
    Skip(Skip),
    Failed(Failure),
    NoBin(NoBin),
}

fn act<P: Platform>(
    item: &Item,
    target: Target<'_>,
    platform: &P,
    before: &mut Before<'_>,
    progress: &Progress,
) -> Done<P::Receipt> {
    let zip = matches!(item.action, Action::Zip { .. });
    let mut written = 0;
    let mut attempt = || {
        // So that no archive is made of what would not be acted on anyway.
        if zip {
            drop(verify(&target, platform, progress)?);
        }
        let prepared = before(item).map_err(|error| Problem::Skip(Skip::Refused(error.into())))?;
        written = prepared.written;
        let go_on = || match progress.is_cancelled() {
            true => Err(Problem::Skip(Skip::Cancelled)),
            false => Ok(()),
        };
        go_on()?;
        // The last thing before the move: the check of the caller can be long.
        let held = verify(&target, platform, progress)?;
        go_on()?;
        platform.recycle(held).map_err(|error| match error {
            RecycleError::NoBin(why) => Problem::NoBin(why),
            RecycleError::Failed(failure) => Problem::Failed(failure),
        })
    };
    let status = match attempt() {
        Ok(receipt) => Status::InBin(InBin {
            identity: target.identity(),
            receipt,
        }),
        // Offering to delete for good a folder the user wanted to keep in an
        // archive would be wrong.
        Err(Problem::NoBin(why)) if zip => Status::Skipped(Skip::NoBin(why)),
        Err(Problem::NoBin(why)) => Status::SetAside(SetAside {
            identity: target.identity(),
            why,
        }),
        Err(Problem::Skip(skip)) => Status::Skipped(skip),
        Err(Problem::Failed(failure)) => Status::Failed(failure),
    };
    Done { status, written }
}

/// Opens the item and checks it against the scan and the Bin. What is returned
/// is what was checked.
fn verify<P: Platform>(
    target: &Target<'_>,
    platform: &P,
    progress: &Progress,
) -> Result<P::Held, Problem> {
    let problem = |failure| match failure {
        Failure::Missing => Problem::Skip(Skip::Missing),
        failure => Problem::Failed(failure),
    };
    if target.doubled {
        return Err(Problem::Skip(Skip::Ambiguous));
    }
    let lasting_id = |file_id| platform.lasting_id(file_id);
    let held = platform.open(target.path).map_err(problem)?;
    let found = platform.state(&held).map_err(problem)?;
    match difference(&target.state, &found, lasting_id) {
        Some(Difference::Replaced) => return Err(Problem::Skip(Skip::Replaced)),
        Some(Difference::Changed) => return Err(Problem::Skip(Skip::Changed)),
        None => {}
    }

    let size = if target.state.kind == Kind::Directory {
        let expected = target.content.as_ref();
        let expected = expected.ok_or(Problem::Skip(Skip::Ambiguous))?;
        let mut walk = Walk::new(expected, &found);
        let mut wrong = None;
        let listed = platform.contents(&held, &mut |entry| {
            if wrong.is_none() {
                wrong = if progress.is_cancelled() {
                    Some(Skip::Cancelled)
                } else {
                    walk.check(entry, lasting_id).err().map(Skip::from)
                };
            }
            match wrong {
                Some(_) => ControlFlow::Break(()),
                None => ControlFlow::Continue(()),
            }
        });
        if let Some(skip) = wrong {
            return Err(Problem::Skip(skip));
        }
        listed.map_err(|failure| Problem::Skip(Skip::Unreadable(failure)))?;
        walk.size()
    } else {
        Size {
            logical: found.logical,
            entries: 1,
            longest: 0,
            cloud: found.cloud,
        }
    };
    platform.bin_accepts(&held, &size).map_err(Problem::NoBin)?;
    Ok(held)
}

impl From<Mismatch> for Skip {
    fn from(mismatch: Mismatch) -> Self {
        match mismatch {
            Mismatch::Unexpected => Self::Unexpected,
            Mismatch::Changed => Self::ContentChanged,
        }
    }
}

/// The changes that take away the given nodes with everything below them.
fn changes(tree: &Tree, taken: impl Iterator<Item = NodeId>) -> Vec<Change> {
    let mut gone = HashSet::new();
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let mut to_visit: Vec<NodeId> = taken.collect();
    while let Some(node) = to_visit.pop() {
        if gone.insert(node) {
            let id = tree.file_id(node);
            if seen.insert(id) {
                ids.push(id);
            }
            to_visit.extend(tree.children(node));
        }
    }

    // Files are judged once all names taken are known: they can be split between
    // items.
    let mut changes = Vec::new();
    let mut kept = Vec::new();
    for file_id in ids {
        let all = tree.nodes_of(file_id);
        let left: Vec<NodeId> = all.iter().copied().filter(|n| !gone.contains(n)).collect();
        if left.is_empty() {
            changes.push(Change::Remove { file_id });
        } else {
            kept.push((all, left));
        }
    }

    // The first link carries the sizes: the name that had them if it stays, or
    // else the one with the smallest path, as a scan would choose.
    let is_extra = |n: NodeId| tree.flags(n).contains(Flags::EXTRA_NAME);
    let orphaned: Vec<NodeId> = kept
        .iter()
        .filter(|(_, left)| left.iter().all(|&n| is_extra(n)))
        .flat_map(|(_, left)| left.iter().copied())
        .collect();
    let order = path_order(tree, &orphaned);
    for (all, mut left) in kept {
        left.sort_by_key(|n| (is_extra(*n), order.get(n).copied()));
        let Some(&first) = left.first() else {
            continue;
        };
        let size = |of: fn(&Tree, NodeId) -> u64| {
            let sizes = all.iter().map(|&n| of(tree, n));
            sizes.fold(0, u64::saturating_add)
        };
        let links = left.iter().filter_map(|&n| {
            let parent = tree.parent(n)?;
            let parent_id = tree.adopted_parent_id(n);
            Some(OwnedLink {
                parent_id: parent_id.unwrap_or_else(|| tree.file_id(parent)),
                name: tree.name(n).to_vec(),
            })
        });
        changes.push(Change::Set(OwnedRecord {
            file_id: tree.file_id(first),
            links: links.collect(),
            logical: size(|tree, n| tree.own(n).logical),
            allocated: size(|tree, n| tree.own(n).allocated),
            modified: tree.own(first).modified,
            flags: tree.flags(first),
        }));
    }
    changes
}

/// The place of each node among their paths, compared name by name. Every
/// folder around them is gone through once, however many names lie below it.
fn path_order(tree: &Tree, nodes: &[NodeId]) -> HashMap<NodeId, usize> {
    let mut children: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    let mut listed = HashSet::new();
    for &node in nodes {
        let mut at = node;
        while let Some(parent) = tree.parent(at) {
            if !listed.insert(at) {
                break;
            }
            children.entry(parent).or_default().push(at);
            at = parent;
        }
    }
    let wanted: HashSet<NodeId> = nodes.iter().copied().collect();
    let mut order = HashMap::new();
    let mut to_visit = vec![tree.root()];
    while let Some(node) = to_visit.pop() {
        if wanted.contains(&node) {
            order.insert(node, order.len());
        }
        if let Some(mut below) = children.remove(&node) {
            // Backwards, as the last one is taken first.
            below.sort_by(|&a, &b| tree.name(b).cmp(tree.name(a)));
            to_visit.extend(below);
        }
    }
    order
}
