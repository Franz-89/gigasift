//! Deleting for good what the Bin did not take, after the user has reviewed it again: the same
//! start and the same checks of the copies as for the Bin.

use super::*;

/// Deletes for good the items of a second review, which nothing brings back: those that
/// [`review_set_aside`](unhoard_actions::review_set_aside) made a plan of, out of what the Bin
/// did not take. Each is checked against the scan right before it is deleted. Of those that are
/// in one of `kept_copies`, the groups of duplicates, each is deleted only if a copy that stays
/// is still the same, and that copy is kept from being changed until the item is gone. What
/// fails a check stays where it is.
///
/// `platform` must be the one made for the tree of the plan, which is the one of the first
/// operation brought up to date. `kept_copies` must be the groups that were shown at the review,
/// the ones [`left_without_copy_for_good`] was asked about.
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
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let root = Path::new(r"C:\Users\me\Downloads");
/// let progress = Progress::default();
/// let scan = WalkScanner { root: root.to_path_buf(), threads: 4 }.scan(&progress)?;
/// let mut tree = scan.tree;
/// let platform = WinPlatform::new(root, &tree, scan.meta.volume_id, scan.method)?;
/// let groups = Vec::new();
///
/// let protected = protected_places(&tree, root)?;
/// let guard = Guard::new(&tree, &protected.places)?;
/// let requests: Vec<_> = tree
///     .children(tree.root())
///     .map(|node| Request { node, choice: Choice::Recycle })
///     .collect();
/// let plan = Plan::new(&guard, &requests);
/// let _lost = left_without_copy(&plan, &groups);
/// let operated = operate(&platform, &plan, &groups, &progress)?;
/// drop((plan, guard));
///
/// // The tree as the disk is now, and what `rescan` names read again.
/// tree.apply(&operated.outcome().changes);
///
/// // What the Bin did not take, reviewed once more.
/// let protected = protected_places(&tree, root)?;
/// let guard = Guard::new(&tree, &protected.places)?;
/// let second = review_set_aside(&guard, &operated.outcome().set_aside, &platform);
/// let _lost = left_without_copy_for_good(&second, &groups);
/// for item in second.items() {
///     println!("{:?}", tree.path(item.node));
/// }
///
/// // Only after the user confirmed that there is no way back.
/// let consent = Irrevocable::confirmed_by_user();
/// let deleted = delete_for_good(&platform, second, consent, &groups, &progress)?;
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
        kept_copies,
        places_now,
        &folder,
        progress,
    )
}

/// The groups, by their place in the list, of which the second review takes a copy and leaves
/// none, as [`left_without_copy`] tells for the first. A group of which the plan takes nothing
/// is not listed.
///
/// With the tree brought up to date with the changes of the first operation, the copies that it
/// has moved count as gone, the one in an archive too. It tells only what the tree tells:
/// nothing of what changed on the disk since. And it must be asked before anything is read
/// again into the tree, or with groups found again: a new entry can take the id of a removed
/// one, and then passes for the copy that was there.
pub fn left_without_copy_for_good(plan: &FinalPlan<'_>, groups: &[Group]) -> Vec<usize> {
    let tree = plan.tree();
    let mut lost = without_copy(tree, plan.items(), groups);
    let taken: HashSet<NodeId> = plan.items().iter().map(|item| item.node).collect();
    let mut around: HashSet<NodeId> = HashSet::new();
    for &item in &taken {
        let mut node = item;
        while let Some(parent) = tree.parent(node) {
            if !around.insert(parent) {
                break;
            }
            node = parent;
        }
    }
    // At, around or below an item.
    let touched = |member: NodeId| {
        tree.contains(member)
            && (around.contains(&member)
                || iter::successors(Some(member), |&n| tree.parent(n)).any(|n| taken.contains(&n)))
    };
    lost.retain(|&group| groups[group].members.iter().copied().any(touched));
    lost
}

/// [`delete_for_good`], with what it is carried out with.
pub(crate) fn delete_checked<P: OnDisk, S: Source>(
    plan: FinalPlan<'_>,
    consent: Irrevocable,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    places: impl FnOnce(&Tree, &Path) -> io::Result<Vec<Place>>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Outcome<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let tree = plan.tree();
    allowed(parts.platform, tree, plan.items(), places)?;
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

    let copies = Copies::new(tree, &items, kept_copies);
    let mut unsure = Vec::new();
    // The copy that stands for the item being deleted, until the next one or the end.
    let mut holding: Option<Hold<P::Held>> = None;
    let mut before = |item: &Item| {
        holding = None;
        let mut differs = None;
        let checked = caught(|| {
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
        parts.platform,
        &mut before,
        &mut journal,
        progress,
    );
    drop(holding);
    outcome.rescan.append(&mut unsure);
    Ok(outcome)
}
