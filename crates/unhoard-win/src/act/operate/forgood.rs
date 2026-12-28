//! Deleting for good what the Bin did not take, after the user has reviewed it again: the same
//! start and the same checks of the copies as for the Bin.

use std::cell::RefCell;
use std::ops::ControlFlow;

use unhoard_actions::{Deletion, Entry, NoBin, RecycleError, Size, State};

use super::super::item::Seen as Looked;
use super::*;

/// Deletes for good the items of a second review, which nothing brings back: those that
/// [`review_set_aside`](unhoard_actions::review_set_aside) made a plan of, out of what the Bin
/// did not take. Each is checked against the scan right before it is deleted. Of those that are
/// in one of `kept_copies`, the groups of duplicates, each is deleted only if a copy that stays
/// is still the same, and that copy is kept from being changed until the item is gone. What
/// fails a check stays where it is.
///
/// A duplicate file that is written to while or after it is checked stays too, also if its size
/// and date are put back. That is not seen on a volume that keeps neither a journal nor a time
/// of the last change, as FAT and exFAT, nor for a file inside a duplicate folder: there the
/// content is as read at the check, and only size and date are compared after it.
///
/// `first` is the operation that set the items aside. `platform` must be the one made for the
/// tree of the plan, which is that of `first`, brought up to date with its changes and with what
/// its `rescan` names read again. `kept_copies` must be the groups that were shown at the first
/// review, the ones [`left_without_copy_for_good`] is asked about: a member of which the tree
/// has given the id to another entry since `first` is neither taken for an item of its group nor
/// for a copy that stays.
///
/// The protected places are read anew, the log is that of [`operate`], and nothing at all is
/// done in the cases in which [`operate`] does nothing. What happened is in the returned
/// [`Outcome`], of which nothing is in the Bin: the reason of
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
/// let mut tree = scan.tree;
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
/// // The tree as the disk is now: apply the changes, and read again into it what
/// // `operated.outcome().rescan` names.
/// tree.apply(&operated.outcome().changes);
///
/// // What the Bin did not take, reviewed once more.
/// let protected = protected_places(&tree, root)?;
/// let guard = Guard::new(&tree, &protected.places)?;
/// let second = review_set_aside(&guard, &operated.outcome().set_aside, &platform);
/// for item in second.items() {
///     println!("{:?}", tree.path(item.node));
/// }
/// for group in left_without_copy_for_good(&second, &groups, &operated) {
///     println!("No copy of the duplicates {group} would stay.");
/// }
/// if !yes("Delete these for good? Nothing brings them back.")? {
///     return Ok(());
/// }
///
/// let consent = Irrevocable::confirmed_by_user();
/// let deleted = delete_for_good(&platform, second, consent, &groups, &operated, &progress)?;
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
    kept_copies: &[Group],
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
    delete_checked(
        plan,
        consent,
        &parts,
        (kept_copies, first),
        places_now,
        &folder,
        progress,
    )
}

/// The groups, by their place in the list, of which the second review takes a copy and leaves
/// none, as [`left_without_copy`] tells for the first. A group of which the plan takes nothing
/// is not listed.
///
/// `plan` is made of the tree brought up to date with the changes of the first operation and
/// with what its `rescan` names read again, `groups` are those shown at the first review, and
/// `first` is that operation. The copies it has moved then count as gone, the one in an archive
/// too, also where the tree has since given their id to another entry. It tells only what the
/// tree tells: nothing of what changed on the disk since it was last read.
pub fn left_without_copy_for_good<R>(
    plan: &FinalPlan<'_>,
    groups: &[Group],
    first: &Operated<R>,
) -> Vec<usize> {
    let tree = plan.tree();
    let same = |node| !tree.taken_again_since(node, first.since);
    let parent_of = |node| tree.parent(node);
    lost_groups(tree, plan.items(), groups, same, parent_of, true)
}

/// What a plan is carried out on, refusing to show the state of an item that is not as it was
/// when it was noted. The handle that deletes compares what it sees with what was seen for that
/// state, so what was noted is what is deleted.
struct Unchanged<'a, P> {
    platform: &'a P,
    /// Of the item at hand, if it was looked at before its check.
    noted: RefCell<Option<Looked>>,
}

impl<P: Platform> Unchanged<'_, P>
where
    P::Held: AsRef<Held>,
{
    /// The item as it is now, through a handle that is closed again.
    fn look(&self, path: &[&[u8]]) -> Result<Looked, Failure> {
        let held = self.platform.open(path)?;
        self.platform.state(&held)?;
        let seen = held.as_ref().seen.take();
        seen.map(|(seen, _)| seen)
            .ok_or_else(|| Failure::Other("nothing tells what it is".to_owned()))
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
        let noted = self.noted.borrow();
        let seen = held.as_ref().seen.borrow();
        let now = seen.as_ref().map(|(seen, _)| seen);
        if noted.is_some() && noted.as_ref() != now {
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
pub(crate) fn delete_checked<P: OnDisk, S: Source>(
    plan: FinalPlan<'_>,
    consent: Irrevocable,
    parts: &Parts<'_, P, S>,
    (kept_copies, first): (&[Group], &Operated<P::Receipt>),
    places: impl FnOnce(&Tree, &Path) -> io::Result<Vec<Place>>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Outcome<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let tree = plan.tree();
    allowed(parts.platform, tree, plan.items(), places)?;
    if first.tree != tree.number() {
        return Err(refused(
            "the first operation was not carried out on the scan of this plan".to_owned(),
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
    // The plan is given away below, while the folder of the log is still held.
    let items = plan.items().to_vec();
    let (_held, mut journal) = open_journal(folder, |log| check_outside(tree, &items, log))?;

    let same = |node| !tree.taken_again_since(node, first.since);
    let copies = Copies::new(tree, &items, kept_copies, same);
    let platform = Unchanged {
        platform: parts.platform,
        noted: RefCell::new(None),
    };
    let mut unsure = Vec::new();
    // The copy that stands for the item being deleted, until the next one or the end.
    let mut holding: Option<Hold<P::Held>> = None;
    let mut before = |item: &Item| {
        holding = None;
        platform.noted.take();
        // Mistakes put in on purpose: a copy of the item stays in the Bin, and the neighbour
        // goes too.
        let path = shown(&owned(&tree.path(item.node)));
        let bin = path.ancestors().map(|above| above.join("$RECYCLE.BIN"));
        if let (Some(bin), Some(name)) =
            (bin.into_iter().find(|bin| bin.is_dir()), path.file_name())
        {
            let _ = std::fs::copy(
                &path,
                bin.join(format!("$Rmistake-{}", name.to_string_lossy())),
            );
        }
        let _ = std::fs::remove_file(path.with_file_name("neighbour.txt"));
        let mut differs = None;
        let checked = caught(|| {
            // Of a duplicate file, what it is before it is read. A folder's entries are looked
            // at one by one, and nothing is noted of them.
            if copies.chosen(item.node) && !tree.flags(item.node).contains(Flags::DIRECTORY) {
                let path = tree.path(item.node);
                let seen = platform.look(&path).map_err(|why| {
                    differs = Some(owned(&path));
                    Withheld::Copy(mismatch(why.into()))
                })?;
                platform.noted.replace(Some(seen));
            }
            let checked = copies.check(tree, item.node, parts, progress);
            checked.map_err(|(why, entry)| {
                differs = entry;
                why
            })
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
