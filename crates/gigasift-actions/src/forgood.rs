//! The only two ways to delete for good: what the Bin did not take, once the
//! user has reviewed it again, and what one operation has just put in the Bin.
//! Each asks for an [`Irrevocable`] of its own.

use std::collections::HashMap;
use std::error::Error;

use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use crate::contents::{Again, LinkedSizes, scanned};
use crate::guard::Guard;
use crate::plan::{Action, Choice, Included, Item, Plan, Refused, Request, Shared};
use crate::platform::{Failure, Kind, NoBin, Platform, State};
use crate::run::{
    Before, Binned, Book, Identity, InBin, Intent, Ledger, Outcome, SetAside, Skip, Status, Stop,
    carry_out, list,
};

#[cfg(test)]
mod tests;

/// The word of the user that something may be deleted for good. Each deletion
/// takes one away, so each needs its own.
#[must_use]
pub struct Irrevocable {
    _private: (),
}

impl Irrevocable {
    /// Call this only when the user has just answered yes to a question that
    /// shows what is going to be deleted and says that it cannot be undone.
    pub fn confirmed_by_user() -> Self {
        Self { _private: () }
    }
}

/// What deleting set aside items would do now, for the user to review. Like a
/// [`Plan`], it borrows the tree it was made from.
pub struct FinalPlan<'t> {
    /// Never handed out whole.
    plan: Plan<'t>,
    lost: Vec<Lost>,
}

impl<'t> FinalPlan<'t> {
    /// The tree the plan was made from.
    pub fn tree(&self) -> &'t Tree {
        self.plan.tree()
    }

    /// Each has the action [`Action::DeleteForGood`].
    pub fn items(&self) -> &[Item] {
        self.plan.items()
    }

    /// What is protected now.
    pub fn refused(&self) -> &[Refused] {
        self.plan.refused()
    }

    /// Set aside items that are now inside another one.
    pub fn included(&self) -> &[Included] {
        self.plan.included()
    }

    pub fn shared(&self) -> &[Shared] {
        self.plan.shared()
    }

    /// Disk space the deletion would free. Too high if another name of a file is
    /// outside the scanned folder or already in the Bin.
    pub fn space(&self) -> u64 {
        self.plan.space()
    }

    /// Set aside items that the tree no longer has as they were.
    pub fn lost(&self) -> &[Lost] {
        &self.lost
    }
}

/// A set aside item that is left out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Lost {
    pub path: Vec<Vec<u8>>,
    pub why: Loss,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Loss {
    /// The tree has nothing at the path, or two entries that cannot be told
    /// apart.
    NotFound,
    /// The tree has there another item, a file written to since, or a folder
    /// that does not hold what it held when set aside.
    Changed,
}

/// Finds the set aside items in the tree of the guard, which may have been
/// updated or scanned again since, and judges them as it is now. A folder must
/// hold what it held on the disk when it was set aside: a tree that still has
/// what had vanished by then is to be refreshed first. A tree whose ids are of
/// another kind than those of the first scan, the disk's own against numbered by
/// the scan, makes a folder with folders inside [`Loss::Changed`], to be
/// selected again.
///
/// Takes time linear in the items with their paths, the folders around them,
/// what they hold and the size of the tree.
pub fn review_set_aside<'t, P: Platform>(
    guard: &Guard<'t>,
    items: &[SetAside],
    platform: &P,
) -> FinalPlan<'t> {
    let tree = guard.tree();
    let mut names = Names::default();
    let mut linked = LinkedSizes::new();
    let mut requests = Vec::new();
    let mut lost = Vec::new();
    let mut cloudy = Vec::new();
    let lasting_id = |file_id| platform.lasting_id(file_id);
    for item in items {
        let why = match names.find(tree, &item.identity.path) {
            None => Loss::NotFound,
            Some(node) => {
                let now = scanned(tree, node, &mut linked);
                let content = item.identity.content.as_ref();
                if still(&item.identity, &now, platform)
                    && (now.kind != Kind::Directory
                        || content.is_some_and(|content| {
                            content.matches_tree(tree, node, lasting_id, &mut linked)
                        }))
                {
                    if item.why() == NoBin::CloudOnly {
                        cloudy.push(node);
                    }
                    requests.push(Request {
                        node,
                        choice: Choice::Recycle,
                    });
                    continue;
                }
                Loss::Changed
            }
        };
        lost.push(Lost {
            path: item.identity.path.clone(),
            why,
        });
    }
    let mut plan = Plan::new(guard, &requests).for_good();
    plan.warn_cloud(&cloudy);
    FinalPlan { plan, lost }
}

/// Whether what the tree has now is the item set aside: kind, and for a file
/// size and date; ids where both are the disk's own.
fn still<P: Platform>(set_aside: &Identity, now: &State, platform: &P) -> bool {
    let then = &set_aside.state;
    let both = platform.lasting_id(then.file_id) && platform.lasting_id(now.file_id);
    let same_file = then.logical == now.logical
        && then.modified == now.modified
        // With neither a date nor an id, another file of this size would pass.
        && (both || then.modified != i64::MIN);
    then.kind == now.kind
        && (!both || then.file_id == now.file_id)
        && (then.kind != Kind::File || same_file)
}

/// The children of the folders on the way, by name, each listed once. `None` for
/// a name two of them have.
#[derive(Default)]
struct Names<'t> {
    folders: HashMap<NodeId, HashMap<&'t [u8], Option<NodeId>>>,
}

impl<'t> Names<'t> {
    fn find(&mut self, tree: &'t Tree, path: &[Vec<u8>]) -> Option<NodeId> {
        let (root, names) = path.split_first()?;
        if tree.name(tree.root()) != root.as_slice() {
            return None;
        }
        names.iter().try_fold(tree.root(), |folder, name| {
            let children = self.folders.entry(folder).or_insert_with(|| {
                let mut named = HashMap::new();
                // The synthetic node is no entry of the disk.
                let children = tree.children(folder);
                for child in children.filter(|&child| Some(child) != tree.orphans()) {
                    named
                        .entry(tree.name(child))
                        .and_modify(|found| *found = None)
                        .or_insert(Some(child));
                }
                named
            });
            children.get(name.as_slice()).copied().flatten()
        })
    }
}

/// Deletes for good the items of the plan, each checked on the disk right before,
/// in the same steps as [`run`](crate::run). Nothing brings them back.
///
/// Cancelling `progress` stops before the deletion of an item, never during it.
///
/// `before` must check again what it checked for the Bin, such as the copy to
/// keep of a duplicate. The nodes of the items it is given belong to the tree of
/// the [`FinalPlan`], not to the one of the first plan.
pub fn delete_for_good<P: Platform>(
    plan: FinalPlan<'_>,
    consent: Irrevocable,
    platform: &P,
    before: &mut Before<'_>,
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> Outcome<P::Receipt> {
    let Irrevocable { _private: () } = consent;
    carry_out(&plan.plan, platform, before, ledger, progress)
}

/// The check of the caller before an item of the Bin is deleted: an archive or
/// the copy to keep of a duplicate must still be there.
pub type Check<'a, R> = dyn FnMut(&InBin<R>) -> Result<(), Box<dyn Error + Send + Sync>> + 'a;

/// What happened to one item of the Bin.
#[derive(Debug)]
pub struct Freeing {
    /// Where the item was before the Bin.
    pub path: Vec<Vec<u8>>,
    /// [`Status::Deleted`], [`Status::Partial`], [`Status::Skipped`],
    /// [`Status::Failed`] or [`Status::NotReached`].
    pub status: Status,
}

#[derive(Debug)]
pub struct Freed<R> {
    /// One for each item given, in the same order.
    pub results: Vec<Freeing>,
    /// Disk space freed, estimated from the scan. What was deleted in part is not
    /// counted.
    pub freed: u64,
    /// What is still in the Bin, to try again with a new consent. An item deleted
    /// in part is no longer as it was moved: it stays in the Bin and can only be
    /// removed by emptying it.
    pub bin: Binned<R>,
    pub stopped: Option<Stop>,
}

/// Deletes for good what one operation has just put in the Bin, each item only if
/// the Bin still has it exactly as it was moved there.
pub fn free_now<P: Platform>(
    bin: Binned<P::Receipt>,
    consent: Irrevocable,
    platform: &P,
    check: &mut Check<'_, P::Receipt>,
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> Freed<P::Receipt> {
    let Irrevocable { _private: () } = consent;
    let mut book = Book::new(ledger, progress);
    let mut results = Vec::with_capacity(bin.items.len());
    for item in &bin.items {
        let names: Vec<&[u8]> = item.path.iter().map(Vec::as_slice).collect();
        let intent = Intent {
            path: &names,
            action: Action::DeleteFromBin,
            size: item.logical,
        };
        let status = match book.begin(&intent) {
            Some(ticket) => {
                let status = free(item, platform, check, progress);
                book.end(ticket, &status, item.logical);
                status
            }
            None => Status::NotReached,
        };
        results.push(Freeing {
            path: item.path.clone(),
            status,
        });
    }
    let (freed, bin) = rest(bin, &results);
    Freed {
        results,
        freed,
        bin,
        stopped: book.stopped,
    }
}

fn free<P: Platform>(
    item: &InBin<P::Receipt>,
    platform: &P,
    check: &mut Check<'_, P::Receipt>,
    progress: &Progress,
) -> Status {
    let mut attempt = || {
        let receipt = item.receipt.as_ref().ok_or(Skip::NoReceipt)?;
        check(item).map_err(|error| Skip::Refused(error.into()))?;
        let go_on = || match progress.is_cancelled() {
            true => Err(Skip::Cancelled),
            false => Ok(()),
        };
        go_on()?;
        let problem = |failure| match failure {
            Failure::Missing => Status::Skipped(Skip::Missing),
            failure => Status::Failed(failure),
        };
        let lasting_id = |file_id| platform.lasting_id(file_id);
        let held = platform.open_recycled(receipt).map_err(problem)?;
        let found = platform.state(&held).map_err(problem)?;
        let moved = &item.moved;
        if found.kind != moved.kind {
            return Err(Skip::Replaced.into());
        }
        let id = |state: &State| lasting_id(state.file_id).then_some(state.file_id);
        // As for the scan, the size and date of folders and links say nothing.
        let written = found.cloud != moved.cloud
            || (found.kind == Kind::File
                && (found.logical, found.modified) != (moved.logical, moved.modified));
        if written || id(&found) != id(moved) {
            return Err(Skip::Changed.into());
        }
        let mut again = item.content.as_ref().map(Again::new);
        if found.kind == Kind::Directory {
            let again = again.as_mut().ok_or(Skip::ContentChanged)?;
            list(platform, &held, progress, |entry| {
                let listed = again.list(entry, lasting_id);
                listed.then_some(()).ok_or(Skip::ContentChanged)
            })?;
            // What is gone counts too: someone has been at it.
            if !again.same() {
                return Err(Skip::ContentChanged.into());
            }
        }
        go_on()?;
        let deletion = platform.delete(held, &mut |entry| {
            let again = again.as_mut();
            again.is_some_and(|again| again.approve(entry, lasting_id))
        });
        deletion.map(Status::from).map_err(Status::Failed)
    };
    attempt().unwrap_or_else(|status| status)
}

impl From<Skip> for Status {
    fn from(skip: Skip) -> Self {
        Self::Skipped(skip)
    }
}

/// The space freed, and what is left in the Bin.
fn rest<R>(bin: Binned<R>, results: &[Freeing]) -> (u64, Binned<R>) {
    let deleted = |item: usize| matches!(results[item].status, Status::Deleted);
    let gone = |item: usize| matches!(results[item].status, Status::Skipped(Skip::Missing));
    let mut left_at = HashMap::new();
    let mut freed: u64 = 0;
    let mut items = Vec::new();
    for (index, item) in bin.items.into_iter().enumerate() {
        if deleted(index) {
            freed = freed.saturating_add(item.space);
        } else if !gone(index) {
            left_at.insert(index, items.len());
            items.push(item);
        }
    }
    let mut shared = Vec::new();
    for group in bin.shared {
        if group.items.iter().all(|&item| deleted(item)) {
            freed = freed.saturating_add(group.allocated);
        } else if !group.items.iter().any(|&item| gone(item)) {
            // Those already deleted no longer hold it back.
            let left = group.items.iter().filter_map(|item| left_at.get(item));
            shared.push(Shared {
                allocated: group.allocated,
                items: left.copied().collect(),
            });
        }
    }
    (freed, Binned { items, shared })
}
