//! Deleting for good what the Bin did not take, after the user has reviewed it again: the same
//! start and the same checks of the copies as for the Bin.

use std::cell::RefCell;
use std::ops::ControlFlow;

use unhoard_actions::{Deletion, Entry, NoBin, RecycleError, Size, State};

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

/// A group of duplicates of which the second review takes a copy and leaves none.
#[derive(PartialEq, Eq, Debug)]
pub struct LostCopies {
    /// The paths of the items of the plan that take from the group, the root first.
    pub items: Vec<Vec<Vec<u8>>>,
}

/// Deletes for good the items of a second review, which nothing brings back: those that
/// [`review_set_aside`](unhoard_actions::review_set_aside) made a plan of, out of what the Bin
/// did not take. Each is checked against the scan right before it is deleted. An item that is a
/// duplicate is deleted only if a copy that stays is still the same, and that copy is kept from
/// being changed until the item is gone. What fails a check stays where it is.
///
/// A duplicate file that is written to while or after it is read for this check stays too, also
/// if its size and date are put back: the file that is deleted has to be the one that was read,
/// with no change since. A write is not seen on a volume that keeps neither a journal nor a time
/// of the last change, as FAT and exFAT, nor for a file inside a duplicate folder: there the
/// content is as read at the check, and only size and date are compared after it.
///
/// `first` is the operation that set the items aside, and it knows which of them are duplicates,
/// of the groups given to it: they are found again in the tree of the plan by their paths, and
/// taken for the same only if they are as they were then. An item that has changed since is
/// refused, as one of which no copy stays. As [`operate`] does, this verifies the items that are
/// members of a group; an item inside a folder that is one is not checked for a copy, and only
/// [`left_without_copy_for_good`] tells of it.
///
/// `platform` must be the one made for the tree of the plan: that of `first`, brought up to date
/// with its changes and with what its `rescan` names read again, or that of a new scan of the
/// same folder.
///
/// The protected places are read anew, and the log is that of [`operate`]. Nothing at all is
/// done in the cases in which [`operate`] does nothing, nor if the plan holds an item that
/// `first` did not set aside, or `first` was carried out on another volume or folder. What
/// happened is in the returned [`Outcome`], of which nothing is in the Bin: the reason of
/// [`Skip::Refused`](unhoard_actions::Skip::Refused) is a [`Withheld`], and the tree is brought
/// up to date as after [`operate`].
///
/// ```no_run
/// use std::path::Path;
///
/// use unhoard_actions::{Choice, Guard, Irrevocable, Plan, Request, review_set_aside};
/// use unhoard_core::scan::{Progress, Scanner};
/// use unhoard_win::act::places::protected_places;
/// use unhoard_win::act::{
///     WinPlatform, delete_for_good, left_without_copy, left_without_copy_for_good, operate,
/// };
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
/// let second = review_set_aside(&guard, &operated.outcome().set_aside, &platform);
/// for item in second.items() {
///     println!("{:?}", tree.path(item.node));
/// }
/// for group in left_without_copy_for_good(&second, &operated)? {
///     println!("No copy of the duplicates would stay of {:?}.", group.items);
/// }
/// if !yes("Delete these for good? Nothing brings them back.")? {
///     return Ok(());
/// }
///
/// let consent = Irrevocable::confirmed_by_user();
/// let deleted = delete_for_good(&platform, second, consent, &operated, &progress)?;
/// drop(guard);
/// tree.apply(&deleted.changes);
/// println!("{} bytes freed", deleted.freed);
/// # Ok(())
/// # }
/// ```
pub fn delete_for_good(
    platform: &WinPlatform,
    plan: FinalPlan<'_>,
    consent: Irrevocable,
    first: &Operated<Receipt>,
    progress: &Progress,
) -> io::Result<Outcome<Receipt>> {
    let folder = log_folder()?;
    let source = DupeSource::new(platform, plan.tree());
    let parts = Parts {
        platform,
        source: &source,
        archive: &ArchivePlatform,
    };
    delete_checked(plan, consent, &parts, first, places_now, &folder, progress)
}

/// The groups of duplicates of which the second review takes a copy and leaves none, as
/// [`left_without_copy`] tells for the first. A group of which the plan takes nothing is not
/// listed, and one whose chosen file is no longer as it was at the first operation is.
///
/// The groups are those given to `first`, the operation that set the items of the plan aside.
/// Which of their copies are taken goes by their paths; a copy stays only if the tree of the plan
/// has it as it was. It tells only what that tree tells: nothing of what changed on the disk
/// since it was last read.
///
/// Fails if the plan holds an item that `first` did not set aside: nothing can be said of it.
pub fn left_without_copy_for_good<R>(
    plan: &FinalPlan<'_>,
    first: &Operated<R>,
) -> io::Result<Vec<LostCopies>> {
    let tree = plan.tree();
    set_aside_by(first, tree, plan.items())?;
    let again = first.noted.find(tree, plan.items());
    let path = |&item: &usize| owned(&tree.path(plan.items()[item].node));
    let lost = again.lost.iter();
    Ok(lost
        .map(|items| LostCopies {
            items: items.iter().map(path).collect(),
        })
        .collect())
}

/// Refuses items of which one was not set aside by `first`.
fn set_aside_by<R>(first: &Operated<R>, tree: &Tree, items: &[Item]) -> io::Result<()> {
    let set_aside = first.outcome.set_aside.iter();
    let set_aside: HashSet<Vec<&[u8]>> = set_aside
        .map(|item| item.path().iter().map(Vec::as_slice).collect())
        .collect();
    let other = |item: &&Item| !set_aside.contains(&tree.path(item.node));
    match items.iter().find(other) {
        Some(item) => Err(refused(format!(
            "{} was not set aside by that operation",
            shown(&owned(&tree.path(item.node))).display()
        ))),
        None => Ok(()),
    }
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
    plan: FinalPlan<'_>,
    consent: Irrevocable,
    parts: &Parts<'_, P, S>,
    first: &Operated<P::Receipt>,
    places: impl FnOnce(&Tree, &Path) -> io::Result<Vec<Place>>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Outcome<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let tree = plan.tree();
    allowed(parts.platform, tree, plan.items(), places)?;
    if first.origin != parts.platform.origin() {
        return Err(refused(
            "the first operation was carried out on another disk or folder".to_owned(),
        ));
    }
    // Only what is checked as below.
    if plan
        .items()
        .iter()
        .any(|item| item.action != Action::DeleteForGood)
    {
        return Err(refused(
            "the plan holds more than what is to be deleted".to_owned(),
        ));
    }
    set_aside_by(first, tree, plan.items())?;
    // The plan is given away below, while the folder of the log is still held.
    let items = plan.items().to_vec();
    let (_held, mut journal) = open_journal(folder, |log| check_outside(tree, &items, log))?;

    let Again {
        groups, changed, ..
    } = first.noted.find(tree, &items);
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
                let read = parts.source.read_as(item.node);
                let read = read.ok_or(Withheld::Copy(Mismatch::Changed))?;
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
    Ok(outcome)
}
