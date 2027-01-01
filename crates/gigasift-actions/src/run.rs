//! Carries out a plan: one item at a time, each checked on the disk right before
//! it is acted on. [`run`] only moves to the Bin; what deletes for good goes
//! through the same steps, from [`crate::delete_for_good`].

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io;
use std::ops::ControlFlow;
use std::sync::Arc;

use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use crate::contents::{
    Difference, Doubles, Expected, LinkedSizes, Mismatch, Summary, Walk, difference, scanned,
};
use crate::plan::{Action, Item, Plan, Shared};
use crate::platform::{Deletion, Entry, Failure, Kind, NoBin, Platform, RecycleError, Size, State};

#[cfg(test)]
pub(crate) mod tests;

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
    Deleted,
    /// As in [`Status::Partial`].
    Partial {
        left: u64,
    },
    SetAside(NoBin),
    Skipped(Skip),
    /// The files took this much on the disk, and take this much now: all or part of them were
    /// compressed where they are, or brought back.
    Resized {
        before: u64,
        after: u64,
    },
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
    /// Cancelled before it was acted on.
    Cancelled,
    /// From the Bin: the item could not be found there again.
    NoReceipt,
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
#[derive(Clone, Debug)]
pub(crate) struct Identity {
    pub(crate) path: Vec<Vec<u8>>,
    /// As the scan saw it.
    pub(crate) state: State,
    /// What a folder held on the disk at the last check.
    pub(crate) content: Option<Summary>,
}

/// An item now in the Bin.
#[derive(Debug)]
pub struct InBin<R> {
    pub(crate) path: Vec<Vec<u8>>,
    pub(crate) action: Action,
    pub(crate) space: u64,
    pub(crate) logical: u64,
    pub(crate) receipt: Option<R>,
    /// The item as it was on the disk right before the move.
    pub(crate) moved: State,
    /// What a folder held then.
    pub(crate) content: Option<Summary>,
}

impl<R> InBin<R> {
    /// Where it was.
    pub fn path(&self) -> &[Vec<u8>] {
        &self.path
    }

    /// What was done: a zip has an archive, which the caller knows.
    pub fn action(&self) -> Action {
        self.action
    }

    /// As [`Item::space`].
    pub fn space(&self) -> u64 {
        self.space
    }

    /// As [`Item::logical`].
    pub fn logical(&self) -> u64 {
        self.logical
    }

    /// `None` if the item could not be found in the Bin again.
    pub fn receipt(&self) -> Option<&R> {
        self.receipt.as_ref()
    }
}

/// What one operation put in the Bin, and nothing else: only this can be freed
/// right away, with [`free_now`](crate::free_now).
#[derive(Debug)]
pub struct Binned<R> {
    pub(crate) items: Vec<InBin<R>>,
    /// As [`Plan::shared`], with indices in the items here.
    pub(crate) shared: Vec<Shared>,
}

impl<R> Binned<R> {
    pub fn items(&self) -> &[InBin<R>] {
        &self.items
    }

    /// Space of files split between items: freed only when all of these are.
    pub fn shared(&self) -> &[Shared] {
        &self.shared
    }
}

/// An item the Bin does not take. It is where it was, for the user to decide:
/// see [`review_set_aside`](crate::review_set_aside).
#[derive(Clone, Debug)]
pub struct SetAside {
    pub(crate) identity: Identity,
    pub(crate) why: NoBin,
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
pub enum Status {
    InBin,
    /// Deleted for good, the whole of it.
    Deleted,
    /// Only part of it was deleted for good: how much was freed is not known.
    Partial {
        /// Files, folders and links left, the item included.
        left: u64,
    },
    SetAside(NoBin),
    Skipped(Skip),
    /// The system gave an error. If it came from the action itself, it is not
    /// known whether the item was moved or deleted: see [`Outcome::rescan`].
    Failed(Failure),
    /// The operation stopped before it.
    NotReached,
}

/// What happened to one item of the plan.
#[derive(Debug)]
pub struct Done {
    pub status: Status,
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
    pub results: Vec<Done>,
    /// What was moved to the Bin.
    pub bin: Binned<R>,
    /// What the Bin does not take.
    pub set_aside: Vec<SetAside>,
    /// Disk space of what is now in the Bin: it is not free yet. It is an
    /// estimate from the scan, which counts what had already vanished from the
    /// items.
    pub in_bin: u64,
    /// Disk space of what was deleted for good, estimated in the same way. What
    /// was deleted in part is not counted. Too high if another name of a file is
    /// outside the scanned folder or already in the Bin.
    pub freed: u64,
    /// Bytes of the archives made.
    pub written: u64,
    /// What [`Tree::apply`] needs to show what was taken away.
    pub changes: Vec<Change>,
    /// Paths, as of [`Tree::path`], where the disk is not as the tree says or it
    /// is not known what is left, a set aside folder that had lost something
    /// included. The tree has these right again only after a refresh, if the
    /// scanner has one, or a new scan. That also shows the new archive of a zip
    /// whose [`Done::written`] is not zero.
    pub rescan: Vec<Vec<Vec<u8>>>,
    pub stopped: Option<Stop>,
}

/// Writes each item down before and after, and says when to stop.
pub(crate) struct Book<'a> {
    ledger: &'a mut dyn Ledger,
    progress: &'a Progress,
    pub(crate) stopped: Option<Stop>,
}

impl<'a> Book<'a> {
    pub(crate) fn new(ledger: &'a mut dyn Ledger, progress: &'a Progress) -> Self {
        Self {
            ledger,
            progress,
            stopped: None,
        }
    }

    /// `None` if the item must not be touched, nor any after it.
    pub(crate) fn begin(&mut self, intent: &Intent<'_>) -> Option<Ticket> {
        if self.stopped.is_none() && self.progress.is_cancelled() {
            self.stopped = Some(Stop::Cancelled);
        }
        if self.stopped.is_some() {
            return None;
        }
        let ticket = self.ledger.intend(intent);
        ticket
            .map_err(|error| {
                self.stopped = Some(Stop::Ledger {
                    error,
                    unrecorded: false,
                });
            })
            .ok()
    }

    pub(crate) fn end(&mut self, ticket: Ticket, status: &Status, size: u64) {
        if let Err(error) = self.ledger.settle(ticket, &status.ending()) {
            self.stopped = Some(Stop::Ledger {
                error,
                unrecorded: true,
            });
        }
        if matches!(status, Status::Skipped(Skip::Cancelled)) && self.stopped.is_none() {
            self.stopped = Some(Stop::Cancelled);
        }
        self.progress.add_items(1);
        self.progress.add_bytes(size);
    }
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
    carry_out(plan, platform, before, ledger, progress)
}

/// Does to each item what its action says.
pub(crate) fn carry_out<P: Platform>(
    plan: &Plan<'_>,
    platform: &P,
    before: &mut Before<'_>,
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> Outcome<P::Receipt> {
    let tree = plan.tree();
    let items = plan.items();
    let mut results: Vec<Done> = Vec::with_capacity(items.len());
    let mut bin = Vec::new();
    // For each item in the Bin, where it is in `bin`.
    let mut bin_index = HashMap::new();
    let mut set_aside = Vec::new();
    let mut rescan = Vec::new();
    let mut book = Book::new(ledger, progress);
    let mut linked = LinkedSizes::new();
    let mut doubles = Doubles::default();

    for (index, item) in items.iter().enumerate() {
        // Those for the Bin come before the zips they are taken out of.
        let cleared = item.after.iter().all(|&first| {
            let status = results.get(first).map(|done| &done.status);
            matches!(status, Some(Status::InBin))
        });
        let path = tree.path(item.node);
        let intent = Intent {
            path: &path,
            action: item.action,
            size: item.logical,
        };
        let Some(ticket) = book.begin(&intent) else {
            break;
        };
        let done = if cleared {
            let left_out = item.after.iter().map(|&first| items[first].node).collect();
            let doubled = doubles.on_path(tree, item.node);
            let target = Target::new(tree, item.node, &path, doubled, &left_out, &mut linked);
            let (done, moved, content) = act(item, &target, platform, before, progress);
            if let Some(moved) = moved {
                bin_index.insert(index, bin.len());
                bin.push(moved);
            }
            if let Status::SetAside(why) = done.status {
                // Something had vanished from it: without a fresh tree the
                // second review would not find it as it was.
                let seen = content.as_ref().map(Summary::count);
                if seen < target.content.as_ref().map(Expected::len) {
                    rescan.push(owned(&path));
                }
                set_aside.push(SetAside {
                    identity: target.identity(content),
                    why,
                });
            }
            done
        } else {
            Done {
                status: Status::Skipped(Skip::NotCleared),
                written: 0,
            }
        };
        book.end(ticket, &done.status, item.logical);
        if done.status.disk_differs() {
            rescan.push(owned(&path));
        }
        results.push(done);
    }

    results.resize_with(items.len(), || Done {
        status: Status::NotReached,
        written: 0,
    });
    let deleted = |item: usize| matches!(results[item].status, Status::Deleted);
    let space = |gone: &dyn Fn(usize) -> bool| {
        let taken = (0..items.len()).filter(|&item| gone(item));
        let shared = plan.shared().iter();
        let shared = shared.filter(|group| group.items.iter().all(|&item| gone(item)));
        taken
            .map(|item| items[item].space)
            .chain(shared.map(|group| group.allocated))
            .fold(0, u64::saturating_add)
    };
    let in_bin = space(&|item| bin_index.contains_key(&item));
    let freed = space(&deleted);
    // A group with a name that stayed behind can never be freed from the Bin.
    let shared = plan.shared().iter().filter_map(|group| {
        let items = group.items.iter().map(|item| bin_index.get(item).copied());
        Some(Shared {
            allocated: group.allocated,
            items: items.collect::<Option<_>>()?,
        })
    });
    let shared = shared.collect();
    let written = results.iter().map(|done| done.written);
    let written = written.fold(0, u64::saturating_add);
    let taken = (0..items.len()).filter(|&item| bin_index.contains_key(&item) || deleted(item));
    let changes = removal_changes(tree, taken.map(|item| items[item].node));

    Outcome {
        results,
        bin: Binned { items: bin, shared },
        set_aside,
        in_bin,
        freed,
        written,
        changes,
        rescan,
        stopped: book.stopped,
    }
}

impl Status {
    /// Only for an item that was dealt with.
    fn ending(&self) -> Ending {
        match self {
            Self::InBin => Ending::InBin,
            Self::Deleted => Ending::Deleted,
            Self::Partial { left } => Ending::Partial { left: *left },
            Self::SetAside(why) => Ending::SetAside(*why),
            Self::Skipped(skip) => Ending::Skipped(skip.clone()),
            Self::Failed(failure) => Ending::Failed(failure.clone()),
            Self::NotReached => Ending::Skipped(Skip::Cancelled),
        }
    }

    fn disk_differs(&self) -> bool {
        match self {
            Self::Failed(_) | Self::Partial { .. } => true,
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
            Self::InBin | Self::Deleted | Self::SetAside(_) | Self::NotReached => false,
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

    fn identity(&self, content: Option<Summary>) -> Identity {
        Identity {
            path: owned(self.path),
            state: self.state,
            content,
        }
    }
}

/// Why an item is not acted on.
enum Problem {
    Skip(Skip),
    Failed(Failure),
    NoBin(NoBin),
}

/// What happened to the item, what is now in the Bin, and what a folder held at
/// the last check as the scan would number it.
fn act<P: Platform>(
    item: &Item,
    target: &Target<'_>,
    platform: &P,
    before: &mut Before<'_>,
    progress: &Progress,
) -> (Done, Option<InBin<P::Receipt>>, Option<Summary>) {
    let zip = matches!(item.action, Action::Zip { .. });
    let mut written = 0;
    let mut moved = None;
    let mut as_scanned = None;
    let mut attempt = || {
        // So that no archive is made of what would not be acted on anyway.
        if zip {
            let checked = verify(target, platform, progress)?;
            accepted(platform, &checked)?;
        }
        let prepared = before(item).map_err(|error| Problem::Skip(Skip::Refused(error.into())))?;
        written = prepared.written;
        let go_on = || match progress.is_cancelled() {
            true => Err(Problem::Skip(Skip::Cancelled)),
            false => Ok(()),
        };
        go_on()?;
        // The last thing before the action: the check of the caller can be long.
        let checked = verify(target, platform, progress)?;
        if item.action == Action::DeleteForGood {
            go_on()?;
            return delete(target, platform, checked);
        }
        as_scanned = checked.as_scanned.clone();
        accepted(platform, &checked)?;
        go_on()?;
        let receipt = platform
            .recycle(checked.held)
            .map_err(|error| match error {
                RecycleError::NoBin(why) => Problem::NoBin(why),
                RecycleError::Failed(failure) => Problem::Failed(failure),
            })?;
        moved = Some(InBin {
            path: owned(target.path),
            action: item.action,
            space: item.space,
            logical: item.logical,
            receipt,
            moved: checked.found,
            content: checked.content,
        });
        Ok(Status::InBin)
    };
    let status = match attempt() {
        Ok(status) => status,
        // Offering to delete for good a folder the user wanted to keep in an
        // archive would be wrong.
        Err(Problem::NoBin(why)) if zip => Status::Skipped(Skip::NoBin(why)),
        Err(Problem::NoBin(why)) => Status::SetAside(why),
        Err(Problem::Skip(skip)) => Status::Skipped(skip),
        Err(Problem::Failed(failure)) => Status::Failed(failure),
    };
    (Done { status, written }, moved, as_scanned)
}

/// An item found as the scan saw it.
struct Checked<H> {
    held: H,
    found: State,
    size: Size,
    content: Option<Summary>,
    as_scanned: Option<Summary>,
}

/// Opens the item and checks it against the scan. What is returned is what was
/// checked.
fn verify<P: Platform>(
    target: &Target<'_>,
    platform: &P,
    progress: &Progress,
) -> Result<Checked<P::Held>, Problem> {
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

    let (size, content, as_scanned) = if target.state.kind == Kind::Directory {
        let expected = target.content.as_ref();
        let expected = expected.ok_or(Problem::Skip(Skip::Ambiguous))?;
        let mut walk = Walk::new(expected, &found);
        list(platform, &held, progress, |entry| {
            walk.check(entry, lasting_id).map_err(Skip::from)
        })
        .map_err(Problem::Skip)?;
        let content = Some(walk.summary().clone());
        (walk.size(), content, Some(walk.as_scanned().clone()))
    } else {
        let size = Size {
            logical: found.logical,
            entries: 1,
            longest: 0,
            cloud: found.cloud,
        };
        (size, None, None)
    };
    Ok(Checked {
        held,
        found,
        size,
        content,
        as_scanned,
    })
}

/// Lists a folder until the check of an entry says why to stop, or the
/// operation is cancelled.
pub(crate) fn list<P: Platform>(
    platform: &P,
    held: &P::Held,
    progress: &Progress,
    mut check: impl FnMut(&Entry<'_>) -> Result<(), Skip>,
) -> Result<(), Skip> {
    let mut wrong = None;
    let listed = platform.contents(held, &mut |entry| {
        if wrong.is_none() {
            wrong = if progress.is_cancelled() {
                Some(Skip::Cancelled)
            } else {
                check(entry).err()
            };
        }
        match wrong {
            Some(_) => ControlFlow::Break(()),
            None => ControlFlow::Continue(()),
        }
    });
    match wrong {
        Some(skip) => Err(skip),
        None => listed.map_err(Skip::Unreadable),
    }
}

fn accepted<P: Platform>(platform: &P, checked: &Checked<P::Held>) -> Result<(), Problem> {
    let accepted = platform.bin_accepts(&checked.held, &checked.size);
    accepted.map_err(Problem::NoBin)
}

/// Deletes the checked item for good, entry by entry: each must still be as the
/// tree has it.
fn delete<P: Platform>(
    target: &Target<'_>,
    platform: &P,
    checked: Checked<P::Held>,
) -> Result<Status, Problem> {
    let lasting_id = |file_id| platform.lasting_id(file_id);
    let expected = target.content.as_ref();
    let mut walk = expected.map(|expected| Walk::new(expected, &checked.found));
    let deletion = platform.delete(checked.held, &mut |entry| {
        let walk = walk.as_mut();
        walk.is_some_and(|walk| walk.check(entry, lasting_id).is_ok())
    });
    deletion.map(Status::from).map_err(Problem::Failed)
}

impl From<Deletion> for Status {
    fn from(deletion: Deletion) -> Self {
        match deletion {
            Deletion::Whole => Self::Deleted,
            Deletion::Partial { left } => Self::Partial { left },
        }
    }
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
pub fn removal_changes(tree: &Tree, taken: impl Iterator<Item = NodeId>) -> Vec<Change> {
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
