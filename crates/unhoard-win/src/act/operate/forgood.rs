//! Deleting for good what the Bin did not take, after the user has reviewed it again: the same
//! start and the same checks of the copies as for the Bin.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::hash::RandomState;
use std::ops::ControlFlow;
use std::sync::Arc;

use unhoard_actions::{Deletion, Entry, NoBin, RecycleError, Size, State, review_set_aside};

use super::super::item::Stamped;
use super::notes::Entries;
use super::stays::{Sum, Summing};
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

/// A second review of items that one operation set aside, to be shown and then given to
/// [`delete_for_good`]. It is made by [`Operated::review_again`] alone, so what is deleted is
/// checked against the duplicates of the very operation that set it aside.
pub struct SecondReview<'t> {
    plan: FinalPlan<'t>,
    again: Again,
    /// Of the platform it was made with.
    origin: Origin,
}

impl<'t> SecondReview<'t> {
    /// What is to be shown: the items, and those that are no longer there or have changed.
    pub fn plan(&self) -> &FinalPlan<'t> {
        &self.plan
    }

    /// The groups of duplicates of which this takes a copy and leaves none, as
    /// [`left_without_copy`] tells for the first review. A group of which nothing is taken is not
    /// listed, and one whose chosen file is no longer as it was at the first operation is.
    ///
    /// The groups are those given to [`operate`]. Which of their copies are taken goes by their
    /// paths, and a copy stays if the tree of the plan has it as it was then. So a tree that was
    /// not brought up to date can leave a warning out: [`delete_for_good`] then finds no copy on
    /// the disk, and the item stays. What is told of here goes once it is confirmed, but for a
    /// duplicate chosen itself while the tree still has another copy as it was: if this plan takes
    /// that one too, it stays with [`Withheld::NoCopyStays`], and if the chosen one is no longer as
    /// it was, with [`Withheld::Copy`].
    pub fn left_without_copy(&self) -> Vec<LostCopies> {
        let tree = self.plan.tree();
        let path = |&item: &usize| owned(&tree.path(self.plan.items()[item].node));
        let lost = self.again.taken.iter().filter(|group| group.lost);
        lost.map(|group| LostCopies {
            group: group.index,
            items: group.items.iter().map(path).collect(),
            members: group.members.clone(),
        })
        .collect()
    }
}

impl<R> Operated<R> {
    /// Reviews once more those of the items set aside that are `chosen`, by their place in
    /// [`Outcome::set_aside`], as [`review_set_aside`] does, with the duplicates that this
    /// operation noted.
    ///
    /// The tree of the guard is that of the operation, brought up to date with its changes, or that
    /// of a new scan of the same folder made after it, and `platform` is the one made for it. What
    /// the `rescan` of the operation names is not as that tree has it: on NTFS a refresh by
    /// [`NtfsScanner`](crate::scanner::NtfsScanner) brings the tree up to date, and anything else
    /// takes a new scan.
    ///
    /// The new scan has to be of the same kind of scanner:
    /// [`WalkScanner`](crate::walk::WalkScanner) makes up the ids of folders, and
    /// [`NtfsScanner`](crate::scanner::NtfsScanner) has those of the disk. After one of the other
    /// kind nothing is deleted that should stay, but an item that is a folder with folders in it is
    /// not known again and has to be chosen anew.
    ///
    /// The duplicates are those given to [`operate`]. Groups found after it are not known here: an
    /// item that takes from one of them is to be chosen anew, in a new plan with those groups.
    ///
    /// Fails, with nothing done, if `platform` is of another volume or folder than the
    /// operation, or was not made for the tree, or if a place is not in the list. Fails with
    /// [`io::ErrorKind::Interrupted`] if `progress` is cancelled.
    pub fn review_again<'t>(
        &self,
        guard: &Guard<'t>,
        platform: &WinPlatform,
        chosen: &[usize],
        progress: &Progress,
    ) -> io::Result<SecondReview<'t>> {
        self.review_with(guard, platform, chosen, progress)
    }

    pub(crate) fn review_with<'t, P: OnDisk>(
        &self,
        guard: &Guard<'t>,
        platform: &P,
        chosen: &[usize],
        progress: &Progress,
    ) -> io::Result<SecondReview<'t>> {
        let origin = platform.origin();
        if origin != self.origin {
            return Err(NotBegun::OtherDisk.into());
        }
        let chosen: BTreeSet<usize> = chosen.iter().copied().collect();
        let set_aside = &self.outcome.set_aside;
        let chosen = chosen
            .into_iter()
            .map(|place| set_aside.get(place).cloned());
        let chosen: Option<Vec<_>> = chosen.collect();
        let chosen = chosen.ok_or_else(|| {
            let why = "the operation did not set aside as many items";
            io::Error::new(io::ErrorKind::InvalidInput, why)
        })?;
        let plan = review_set_aside(guard, &chosen, platform);
        if !platform.made_for(plan.tree()) {
            return Err(NotBegun::OtherScan.into());
        }
        let lasting = |file_id| platform.lasting_id(file_id);
        let (binned, shared) = (platform.is_binned(), platform.is_shared());
        let mut entries = Entries::new(plan.tree(), lasting, binned, shared);
        entries.stop_with(Some(progress));
        let again = self.noted.find(plan.items(), &mut entries);
        // It may lack the loss of a copy, which nobody would be told of.
        if progress.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(SecondReview {
            plan,
            again,
            origin,
        })
    }
}

/// A group of duplicates of which the second review takes a copy and leaves none.
#[derive(PartialEq, Eq, Debug)]
pub struct LostCopies {
    /// The place of the group in the list that was given to [`operate`].
    pub group: usize,
    /// The paths of the items of the plan that take from the group, the root first.
    pub items: Vec<Vec<Vec<u8>>>,
    /// The paths of the members that they take, or take something of.
    pub members: Vec<Vec<Vec<u8>>>,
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
/// refused while another of them is there. As for [`operate`], of what an item takes without being a
/// duplicate itself a copy that stays has to be on the disk right before, as the tree has it, unless
/// [`SecondReview::left_without_copy`] told that there is none. That copy is neither read nor held:
/// another program can still change it between the look and the deletion, and one that was rewritten
/// with its size, date and id kept is not told apart.
///
/// `platform` must be the one the review was made with. If the disk was scanned again for the
/// review, that has to be with the same kind of scanner as for the operation, for the reason that
/// [`Operated::review_again`] gives.
///
/// The protected places are read anew at the start and once more after the preparation, but not for
/// each item: a folder that becomes synced while this runs is not noticed, and what is deleted in
/// it goes in the cloud too. The log is that of [`operate`]. Nothing at all is done in the cases in
/// which [`operate`] does nothing, a warning that the review did not show among them, nor if
/// `platform` is another one; [`NotBegun::of`] tells which it is. What happened is in the returned
/// [`Outcome`], of which nothing is in the Bin: the reason of
/// [`Skip::Refused`](unhoard_actions::Skip::Refused) is a [`Withheld`], and the tree is brought up
/// to date as after [`operate`].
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
/// for group in left_without_copy(&platform, &plan, &groups)? {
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
/// let second = operated.review_again(&guard, &platform, &all, &progress)?;
/// for item in second.plan().items() {
///     println!("{:?}", tree.path(item.node));
/// }
/// for group in second.left_without_copy() {
///     println!("No copy would stay of {:?}.", group.members);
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
    review: SecondReview<'_>,
    consent: Irrevocable,
    progress: &Progress,
) -> io::Result<Outcome<Receipt>> {
    let folder = log_folder().map_err(NotBegun::Log)?;
    let source = DupeSource::new(platform, review.plan.tree());
    let parts = Parts {
        platform,
        source: &source,
        archive: &ArchivePlatform,
    };
    delete_checked(review, consent, &parts, places_now, &folder, progress)
}

/// What something is deleted for good on, refusing to show an item that is not what the check
/// right before found to have something that stands for it. The handle that deletes compares what
/// it sees with what was shown, so that is what is deleted.
pub(super) struct Unchanged<'a, P> {
    platform: &'a P,
    /// Of the item at hand, if it was read as a duplicate: its handle has to tell what the one it
    /// was read through told.
    read: RefCell<Option<Stamped>>,
    /// What the archive of the item at hand holds, if it has one, and what the folder was last
    /// listed to hold: something can have been away while the archive was made, and back before the
    /// move.
    archived: Cell<Option<Sum>>,
    listed: Cell<Option<Sum>>,
    /// Why the last item was deleted only in part, if that is for what its archive does not have.
    lacking: RefCell<Option<String>>,
    hasher: &'a RandomState,
}

impl<'a, P> Unchanged<'a, P> {
    /// `hasher` is that of the sums.
    pub(super) fn new(platform: &'a P, hasher: &'a RandomState) -> Self {
        Self {
            platform,
            read: RefCell::new(None),
            archived: Cell::new(None),
            listed: Cell::new(None),
            lacking: RefCell::new(None),
            hasher,
        }
    }

    /// From here on what is deleted has to hold the same as its archive, if it has one.
    pub(super) fn expect(&self, archived: Option<Sum>) {
        self.archived.set(archived);
        self.listed.set(None);
    }

    /// Why something of the item of the last [`expect`](Self::expect) stayed after the rest had
    /// gone, if that is for what its archive does not have.
    pub(super) fn lacking(&self) -> Option<String> {
        self.lacking.take()
    }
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
        if self.archived.get().is_none() {
            return self.platform.contents(held, visit);
        }
        let mut found = Summing::new(self.hasher);
        self.platform.contents(held, &mut |entry| {
            found.add(self.platform, entry);
            visit(entry)
        })?;
        self.listed.set(Some(found.sum));
        Ok(())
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
        // Not in the listing, where what has changed in the Bin has yet to be told as that.
        if self.archived.get().is_some() && self.listed.get() != self.archived.get() {
            return Err(Failure::Other(
                "it does not hold the same as its archive".to_owned(),
            ));
        }
        if self.archived.get().is_none() {
            return self.platform.delete(held, approve);
        }
        let lacking = Arc::default();
        _ = held.as_ref().bare.set(Arc::clone(&lacking));
        let done = self.platform.delete(held, approve)?;
        self.lacking.replace(lacking.get().cloned());
        Ok(done)
    }
}

/// [`delete_for_good`], with what it is carried out with.
pub(crate) fn delete_checked<P: OnDisk, S: Reading>(
    review: SecondReview<'_>,
    consent: Irrevocable,
    parts: &Parts<'_, P, S>,
    places: impl Fn(&Tree, &Path) -> io::Result<Vec<Place>>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Outcome<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let SecondReview {
        plan,
        again,
        origin,
    } = review;
    let Again {
        groups,
        changed,
        taken,
        ..
    } = again;
    let tree = plan.tree();
    allowed(parts.platform, tree, plan.items(), &places)?;
    if origin != parts.platform.origin() {
        return Err(NotBegun::OtherDisk.into());
    }
    // The plan is given away below, while the folder of the log is still held.
    let items = plan.items().to_vec();
    let (_held, mut journal) =
        open_journal(folder, |log| check_outside(tree, &items, log)).map_err(NotBegun::Log)?;

    let untold = taken.into_iter().filter(|group| !group.lost);
    let lasting = |file_id| parts.platform.lasting_id(file_id);
    let hasher = RandomState::new();
    let platform = parts.platform;
    let mut entries = Entries::new(tree, lasting, platform.is_binned(), platform.is_shared());
    entries.stop_with(Some(progress));
    let mut copies = Copies::new(tree, &items, &groups, &mut entries);
    let mut stays = Stays::new(tree, &items, untold, &mut entries, &hasher);
    let platform = Unchanged::new(parts.platform, &hasher);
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
            let checked =
                copies.check(tree, item.node, &mut stays, parts, progress, &mut unsure)?;
            // What is deleted has to be what was read. A folder's entries are looked at one by
            // one, and nothing is noted of them.
            if checked.read && !tree.flags(item.node).contains(Flags::DIRECTORY) {
                let read = parts.source.read_as(item.node).ok_or_else(|| {
                    differs = Some(owned(&tree.path(item.node)));
                    Withheld::Copy(Mismatch::Changed)
                })?;
                platform.read.replace(Some(read));
            }
            // Last, and so right before the item goes.
            stays.check(item.node, parts.platform, progress, &mut unsure)?;
            Ok(checked)
        });
        unsure.extend(differs);
        match checked {
            Ok(checked) => holding = checked.holding,
            // `delete_for_good` then tells it as cancelled, whatever the check made of it.
            Err(_) if progress.is_cancelled() => {}
            Err(why) => return Err(why.into()),
        }
        Ok(Prepared { written: 0 })
    };
    // Again, now that all is prepared.
    allowed(parts.platform, tree, &items, &places)?;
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
    let statuses = outcome.results.iter().map(|done| &done.status);
    tell_of_the_log(&mut outcome.stopped, journal.finish(), statuses);
    Ok(outcome)
}
