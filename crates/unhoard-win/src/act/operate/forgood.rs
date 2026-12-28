//! Deleting for good what the Bin did not take, after the user has reviewed it again: the same
//! start and the same checks of the copies as for the Bin.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;
use std::sync::{MutexGuard, PoisonError};

use unhoard_actions::{Deletion, Entry, NoBin, RecycleError, Size, State, review_set_aside};

use super::super::item::Stamped;
use super::notes::Again;
use super::*;

/// A [`Source`] that tells what each file was while it was read through it.
pub(crate) trait Reading: Source {
    /// From here on notes what the file of `node` is while it is read.
    fn watch(&self, node: NodeId);

    /// `None` if the file of `node`, which is watched, was not read, or was not the same all
    /// along.
    fn read_as(&self, node: NodeId) -> Option<Stamped>;
}

impl Reading for DupeSource<'_> {
    fn watch(&self, node: NodeId) {
        DupeSource::watch(self, node);
    }

    fn read_as(&self, node: NodeId) -> Option<Stamped> {
        DupeSource::read_as(self, node)
    }
}

/// What has been deleted for good of what one operation set aside.
#[derive(Default, Debug)]
pub(super) struct Deleted {
    /// How often something was about to be deleted.
    times: u64,
    /// The paths of what was deleted, may have been, or is about to be, with how often.
    paths: HashMap<Names, u32>,
}

/// A second review of items that one operation set aside, to be shown and then given to
/// [`delete_for_good`]. It is made by [`Operated::review_again`] alone, so what is deleted is
/// checked against the duplicates of the very operation that set it aside.
pub struct SecondReview<'t, 'o, R> {
    plan: FinalPlan<'t>,
    operated: &'o Operated<R>,
    again: Again,
    /// Of the platform it was made with.
    origin: Origin,
    /// [`Deleted::times`] when it was made.
    times: u64,
}

impl<'t, R> SecondReview<'t, '_, R> {
    /// What is to be shown: the items, and those that are no longer there or have changed.
    pub fn plan(&self) -> &FinalPlan<'t> {
        &self.plan
    }

    /// The groups of duplicates of which this takes a copy and leaves none, as
    /// [`left_without_copy`] tells for the first review. A group of which nothing is taken is not
    /// listed, and one whose chosen file is no longer as it was at the first operation is.
    ///
    /// The groups are those given to [`operate`]. Which of their copies are taken goes by their
    /// paths. A copy stays only if the tree of the plan has it as it was, and neither the
    /// operation has moved it nor [`delete_for_good`] has deleted it since: these count as gone,
    /// also once taken back out of the Bin. A copy that went away since by other hands, in a tree
    /// that was not read again, is not seen.
    pub fn left_without_copy(&self) -> Vec<LostCopies> {
        let tree = self.plan.tree();
        let path = |&item: &usize| owned(&tree.path(self.plan.items()[item].node));
        let lost = self.again.lost.iter();
        lost.map(|items| LostCopies {
            items: items.iter().map(path).collect(),
        })
        .collect()
    }
}

impl<R> Operated<R> {
    fn deleted(&self) -> MutexGuard<'_, Deleted> {
        self.deleted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reviews once more those of the items set aside that are `chosen`, by their place in
    /// [`Outcome::set_aside`], as [`review_set_aside`] does, with the duplicates that this
    /// operation noted.
    ///
    /// The tree of the guard is that of the operation, brought up to date with its changes and
    /// with what its `rescan` names read again, or that of a new scan of the same folder made
    /// after it, and `platform` is the one made for it.
    ///
    /// Fails, with nothing done, if `platform` is of another volume or folder than the
    /// operation, or was not made for the tree, or if a place is not in the list.
    pub fn review_again<'t, 'o>(
        &'o self,
        guard: &Guard<'t>,
        platform: &WinPlatform,
        chosen: &[usize],
    ) -> io::Result<SecondReview<'t, 'o, R>> {
        self.review_with(guard, platform, chosen)
    }

    pub(crate) fn review_with<'t, 'o, P: OnDisk>(
        &'o self,
        guard: &Guard<'t>,
        platform: &P,
        chosen: &[usize],
    ) -> io::Result<SecondReview<'t, 'o, R>> {
        let origin = platform.origin();
        if origin != self.origin {
            return Err(refused(
                "the operation was carried out on another disk or folder".to_owned(),
            ));
        }
        let chosen: BTreeSet<usize> = chosen.iter().copied().collect();
        let set_aside = &self.outcome.set_aside;
        let chosen = chosen
            .into_iter()
            .map(|place| set_aside.get(place).cloned());
        let chosen: Option<Vec<_>> = chosen.collect();
        let chosen = chosen
            .ok_or_else(|| refused("the operation did not set aside as many items".to_owned()))?;
        let plan = review_set_aside(guard, &chosen, platform);
        if !platform.made_for(plan.tree()) {
            return Err(refused(
                "the tree is not that of the scan that this platform was made for".to_owned(),
            ));
        }
        let deleted = self.deleted();
        let lasting = |file_id| platform.lasting_id(file_id);
        let gone = deleted.paths.keys();
        let again = self.noted.find(plan.tree(), plan.items(), lasting, gone);
        let times = deleted.times;
        drop(deleted);
        Ok(SecondReview {
            plan,
            operated: self,
            again,
            origin,
            times,
        })
    }
}

/// A group of duplicates of which the second review takes a copy and leaves none.
#[derive(PartialEq, Eq, Debug)]
pub struct LostCopies {
    /// The paths of the items of the plan that take from the group, the root first.
    pub items: Vec<Vec<Vec<u8>>>,
}

/// Deletes for good the items of a second review, which nothing brings back: what
/// [`Operated::review_again`] made of what the Bin did not take. Each is checked against the scan
/// right before it is deleted. An item that is a duplicate is deleted only if a copy that stays is
/// still the same, and that copy is kept from being changed until the item is gone. What fails a
/// check stays where it is.
///
/// A duplicate file that is written to while or after it is read for this check stays too, also
/// if its size and date are put back: the file that is deleted has to be the one that was read,
/// with no change since. A write is not seen on a volume that keeps neither a journal nor a time
/// of the last change, as FAT and exFAT, nor for a file inside a duplicate folder: there the
/// content is as read at the check, and only size and date are compared after it.
///
/// The duplicates are found again in the tree of the review by their paths, and taken for the
/// same only if they are as they were at the operation. A chosen item that has changed since is
/// refused. As [`operate`] does, this verifies the items that are members of a group; an item
/// inside a folder that is one is not checked for a copy, and only
/// [`SecondReview::left_without_copy`] tells of it.
///
/// `platform` must be the one the review was made with.
///
/// The protected places are read anew, and the log is that of [`operate`]. Nothing at all is
/// done in the cases in which [`operate`] does nothing, nor if `platform` is another one, nor if
/// something else was deleted from the same operation since the review was made, which is then to
/// be made once more. What happened is in the returned [`Outcome`], of which nothing is in the
/// Bin: the reason of [`Skip::Refused`](unhoard_actions::Skip::Refused) is a [`Withheld`], and
/// the tree is brought up to date as after [`operate`].
///
/// ```no_run
/// use std::path::Path;
///
/// use unhoard_actions::{Choice, Guard, Irrevocable, Plan, Request};
/// use unhoard_core::scan::{Progress, Scanner};
/// use unhoard_win::act::places::protected_places;
/// use unhoard_win::act::{WinPlatform, delete_for_good, left_without_copy, operate};
/// use unhoard_win::walk::WalkScanner;
///
/// /// Whether the user answers yes, and nothing else.
/// fn yes(question: &str) -> std::io::Result<bool> {
///     println!("{question} Type yes to go on.");
///     let mut answer = String::new();
///     std::io::stdin().read_line(&mut answer)?;
///     Ok(answer.trim() == "yes")
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let root = Path::new(r"C:\Users\me\Downloads");
/// let progress = Progress::default();
/// let scan = WalkScanner { root: root.to_path_buf(), threads: 4 }.scan(&progress)?;
/// let tree = scan.tree;
/// let platform = WinPlatform::new(root, &tree, scan.meta.volume_id, scan.method)?;
/// let groups = Vec::new(); // The duplicates that were found, if any.
///
/// let protected = protected_places(&tree, root)?;
/// let guard = Guard::new(&tree, &protected.places)?;
/// let requests: Vec<_> = tree
///     .children(tree.root())
///     .map(|node| Request { node, choice: Choice::Recycle })
///     .collect();
/// let plan = Plan::new(&guard, &requests);
/// for item in plan.items() {
///     println!("{:?}", tree.path(item.node));
/// }
/// for group in left_without_copy(&plan, &groups) {
///     println!("No copy of the duplicates {group} would stay.");
/// }
/// if !yes("Move these to the Bin?")? {
///     return Ok(());
/// }
/// let operated = operate(&platform, &plan, &groups, &progress)?;
/// drop((plan, guard));
///
/// // The disk as it is now, scanned again, and what the Bin did not take reviewed once more.
/// let scan = WalkScanner { root: root.to_path_buf(), threads: 4 }.scan(&progress)?;
/// let mut tree = scan.tree;
/// let platform = WinPlatform::new(root, &tree, scan.meta.volume_id, scan.method)?;
/// let protected = protected_places(&tree, root)?;
/// let guard = Guard::new(&tree, &protected.places)?;
/// let all: Vec<_> = (0..operated.outcome().set_aside.len()).collect();
/// let second = operated.review_again(&guard, &platform, &all)?;
/// for item in second.plan().items() {
///     println!("{:?}", tree.path(item.node));
/// }
/// for group in second.left_without_copy() {
///     println!("No copy of the duplicates would stay of {:?}.", group.items);
/// }
/// if !yes("Delete these for good? Nothing brings them back.")? {
///     return Ok(());
/// }
///
/// let consent = Irrevocable::confirmed_by_user();
/// let deleted = delete_for_good(&platform, second, consent, &progress)?;
/// drop(guard);
/// tree.apply(&deleted.changes);
/// println!("{} bytes freed", deleted.freed);
/// # Ok(())
/// # }
/// ```
pub fn delete_for_good(
    platform: &WinPlatform,
    review: SecondReview<'_, '_, Receipt>,
    consent: Irrevocable,
    progress: &Progress,
) -> io::Result<Outcome<Receipt>> {
    let folder = log_folder()?;
    let source = DupeSource::new(platform, review.plan.tree());
    let parts = Parts {
        platform,
        source: &source,
        archive: &ArchivePlatform,
    };
    delete_checked(review, consent, &parts, places_now, &folder, progress)
}

/// What a plan is carried out on, refusing to show the state of an item that was read as a
/// duplicate and whose handle does not tell what the one it was read through told. The handle that
/// deletes compares what it sees with what was seen for that state, so what was read is what is
/// deleted.
struct Unchanged<'a, P> {
    platform: &'a P,
    /// Of the item at hand, if it was read as a duplicate.
    read: RefCell<Option<Stamped>>,
}

impl<P: Platform> Platform for Unchanged<'_, P>
where
    P::Held: AsRef<Held>,
{
    type Held = P::Held;
    type Receipt = P::Receipt;

    fn lasting_id(&self, file_id: u64) -> bool {
        self.platform.lasting_id(file_id)
    }

    fn open(&self, path: &[&[u8]]) -> Result<P::Held, Failure> {
        self.platform.open(path)
    }

    fn state(&self, held: &P::Held) -> Result<State, Failure> {
        let state = self.platform.state(held)?;
        let read = self.read.borrow();
        let seen = held.as_ref().seen.borrow();
        let now = seen.as_ref().map(|(seen, _)| seen.stamped());
        if read.is_some() && *read != now {
            return Err(Failure::Other(
                "it was written to since it was read as a duplicate".to_owned(),
            ));
        }
        Ok(state)
    }

    fn contents(
        &self,
        held: &P::Held,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        self.platform.contents(held, visit)
    }

    fn bin_accepts(&self, held: &P::Held, size: &Size) -> Result<(), NoBin> {
        self.platform.bin_accepts(held, size)
    }

    fn recycle(&self, held: P::Held) -> Result<Option<P::Receipt>, RecycleError> {
        self.platform.recycle(held)
    }

    fn open_recycled(&self, receipt: &P::Receipt) -> Result<P::Held, Failure> {
        self.platform.open_recycled(receipt)
    }

    fn delete(
        &self,
        held: P::Held,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        self.platform.delete(held, approve)
    }
}

/// [`delete_for_good`], with what it is carried out with.
pub(crate) fn delete_checked<P: OnDisk, S: Reading>(
    review: SecondReview<'_, '_, P::Receipt>,
    consent: Irrevocable,
    parts: &Parts<'_, P, S>,
    places: impl FnOnce(&Tree, &Path) -> io::Result<Vec<Place>>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Outcome<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let SecondReview {
        plan,
        operated,
        again: Again {
            groups, changed, ..
        },
        origin,
        times,
    } = review;
    let tree = plan.tree();
    allowed(parts.platform, tree, plan.items(), places)?;
    if origin != parts.platform.origin() {
        return Err(refused(
            "the review was made with a platform of another disk or folder".to_owned(),
        ));
    }
    // The plan is given away below, while the folder of the log is still held.
    let items = plan.items().to_vec();
    let paths: Vec<Names> = items
        .iter()
        .map(|item| owned(&tree.path(item.node)))
        .collect();
    // Under one lock, so that of two reviews made before either deletes only one gets through.
    // Counted as gone from here on, whatever stops this.
    {
        let mut deleted = operated.deleted();
        if deleted.times != times {
            return Err(refused(
                "something was deleted since this review was made: review it once more".to_owned(),
            ));
        }
        deleted.times += 1;
        for path in &paths {
            *deleted.paths.entry(path.clone()).or_default() += 1;
        }
    }
    let log = open_journal(folder, |log| check_outside(tree, &items, log));
    let (_held, mut journal) = match log {
        Ok(log) => log,
        Err(error) => {
            unrecord(&mut operated.deleted(), &paths);
            return Err(error);
        }
    };

    let copies = Copies::new(tree, &items, &groups);
    let platform = Unchanged {
        platform: parts.platform,
        read: RefCell::new(None),
    };
    let mut unsure = Vec::new();
    // The copy that stands for the item being deleted, until the next one or the end.
    let mut holding: Option<Hold<P::Held>> = None;
    let mut before = |item: &Item| {
        holding = None;
        platform.read.take();
        parts.source.watch(item.node);
        let mut differs = None;
        let checked = caught(|| {
            if changed.contains(&item.node) {
                differs = Some(owned(&tree.path(item.node)));
                return Err(Withheld::Copy(Mismatch::Changed));
            }
            let checked = copies.check(tree, item.node, parts, progress);
            let checked = checked.map_err(|(why, entry)| {
                differs = entry;
                why
            })?;
            // What is deleted has to be what was read. A folder's entries are looked at one by
            // one, and nothing is noted of them.
            if copies.chosen(item.node) && !tree.flags(item.node).contains(Flags::DIRECTORY) {
                let read = parts.source.read_as(item.node).ok_or_else(|| {
                    differs = Some(owned(&tree.path(item.node)));
                    Withheld::Copy(Mismatch::Changed)
                })?;
                platform.read.replace(Some(read));
            }
            Ok(checked)
        });
        unsure.extend(differs);
        match checked {
            Ok((_, hold)) => holding = hold,
            // `delete_for_good` then tells it as cancelled, whatever the check made of it.
            Err(_) if progress.is_cancelled() => {}
            Err(why) => return Err(why.into()),
        }
        Ok(Prepared { written: 0 })
    };
    let mut outcome = unhoard_actions::delete_for_good(
        plan,
        consent,
        &platform,
        &mut before,
        &mut journal,
        progress,
    );
    drop(holding);
    outcome.rescan.append(&mut unsure);
    let stayed = paths.into_iter().zip(&outcome.results).filter(|(_, done)| {
        !matches!(
            done.status,
            Status::Deleted | Status::Partial { .. } | Status::Failed(_)
        )
    });
    let stayed: Vec<Names> = stayed.map(|(path, _)| path).collect();
    unrecord(&mut operated.deleted(), &stayed);
    Ok(outcome)
}

/// Takes back that the paths were about to be deleted: they were not.
fn unrecord(deleted: &mut Deleted, paths: &[Names]) {
    for path in paths {
        if let Some(times) = deleted.paths.get_mut(path) {
            *times -= 1;
            if *times == 0 {
                deleted.paths.remove(path);
            }
        }
    }
}
