//! Carries out a reviewed plan. [`run`] checks each item against the scan right before moving
//! it; what is added here is what only this disk can tell, the archive of a folder to be zipped
//! and another look at a duplicate and at a copy of it that stays.

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::fs::OpenOptionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use gigasift_actions::{
    Action, Ending, Failure, FinalPlan, Guard, Intent, Irrevocable, Item, ItemWarning, Journal,
    Ledger, Outcome, Place, Plan, Platform, Prepared, Status, Ticket, Verdict, run,
};
use gigasift_archive::{
    ErrorKind, Estimate, Facts, Options, Survey, check_unchanged, create, estimate, survey,
};
use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Group, Mismatch, Source, VerifyError, verify};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_SHARE_DELETE, FILE_SHARE_READ,
};

use super::hooks::{self, Step};
use super::item::{Grip, Held, Mark, Same, regrip};
use super::places::protected_places;
use super::{ArchivePlatform, DupeSource, Receipt, WinPlatform};
use crate::relative::{SHARE_ALL, reopen};
use crate::store::Store;
use crate::volume::QuietErrors;
use crate::walk::{join, os_name, verbatim};

#[cfg(test)]
mod tests;

mod begun;
mod forgood;
mod kept;
mod notes;
mod stays;

#[cfg(test)]
use forgood::delete_checked;
pub use forgood::{LostCopies, SecondReview, delete_for_good};

pub use begun::NotBegun;
use kept::free_with;
pub use kept::{Altered, Operated, Released, Unkept};
use kept::{
    Hold, Kept, Seen, Sight, Standing, Stood, grip, open_journal, plain, shown, sight_of,
    tell_of_the_log,
};
use notes::{Again, Entries, Noted};
use stays::{Archived, Looked, Stays};

/// The groups, by their place in the list, that the plan takes from and of which it leaves no
/// copy, folders chosen whole included. A group of which it takes nothing is not told, also if none
/// of its copies is there any more. If none is and it takes a member that was no copy either by
/// now, the group is told. A copy that is zipped stays in the archive; a folder out of which
/// something is chosen is no whole copy. Where something is taken that is no duplicate itself, but
/// holds one or lies in one, a copy that [`operate`] could never find on the disk does not stay
/// either: one that the tree has as in the cloud, or, where ids do not stay with their files, one
/// of no known date or with several names. For a folder one such file in it is enough, whatever is
/// taken.
///
/// Where ids stay with their files, a file that is a member is one under each name that the scan
/// saw: what takes any of them takes from the group, and the file stays while one of them does.
///
/// `platform` must be the one made for the tree of the plan. The groups must have been found in
/// that tree, else this fails with [`NotBegun::OtherSearch`]: after a new scan the duplicates have
/// to be searched for again.
///
/// The groups can be older than what was read again into the tree, as [`Outcome::rescan`] asks
/// for. A member stays only if the tree has it as the search saw it, which
/// [`Group::is_as_seen`] tells: one that was written to or replaced since is no copy any more, nor
/// is a folder with any change in it, nor, where ids do not stay with their files, what was moved
/// or renamed. Copies that came up since are only known after a new search. Written to with size
/// and date kept, to the second, a member is not told apart.
///
/// What lies in a Bin is no copy that stays, neither a member that was deleted since nor another
/// name of one: it goes when the Bin is emptied. So it is for all in a folder with the name of a
/// Bin, wherever that is, as a share does not tell where a volume starts.
pub fn left_without_copy(
    platform: &WinPlatform,
    plan: &Plan<'_>,
    groups: &[Group],
) -> io::Result<Vec<usize>> {
    let tree = plan.tree();
    check_searched(tree, groups)?;
    let parent_of = |node| tree.parent(node);
    let lasting = |file_id| platform.lasting_id(file_id);
    let mut entries = Entries::new(tree, lasting, platform.is_binned(), platform.is_shared());
    Ok(lost_groups(
        tree,
        plan.items(),
        groups,
        parent_of,
        &mut entries,
    ))
}

/// Refuses groups of duplicates that were not found in `tree`.
fn check_searched(tree: &Tree, groups: &[Group]) -> Result<(), NotBegun> {
    let of_tree = groups.iter().all(|group| group.tree == tree.number());
    of_tree.then_some(()).ok_or(NotBegun::OtherSearch)
}

/// The groups that `items` take from and of which no copy stays once these are gone. The parents
/// of folders are asked about once each. Once `entries` are stopped it goes no further.
fn lost_groups<L: Fn(u64) -> bool + Copy>(
    tree: &Tree,
    items: &[Item],
    groups: &[Group],
    parent_of: impl Fn(NodeId) -> Option<NodeId>,
    entries: &mut Entries<'_, L>,
) -> Vec<usize> {
    let go_on = entries.go_on();
    let mut over = Over::new(tree, items, parent_of);
    // Of each member, by its place, the name that the search told and the others.
    let mut names: Vec<(usize, NodeId, bool)> = Vec::new();
    let mut lost = |group: &Group| {
        let members = group.members.iter().copied().enumerate();
        let members = members.take_while(|_| go_on());
        names.clear();
        for (place, node) in members.filter(|&(_, node)| tree.contains(node)) {
            names.push((place, node, true));
            let others = entries.other_names(node).into_iter();
            names.extend(others.map(|name| (place, name, false)));
        }
        if !names.iter().any(|&(_, node, _)| over.touches(node)) {
            return false;
        }
        // What is a duplicate itself is read against its copy, whatever the tree tells of that.
        let mut needs_look = names.iter();
        let needs_look = needs_look.any(|&(_, node, told)| over.needs_look(node, told));
        !names.iter().any(|&(place, node, _)| {
            over.leaves(node)
                && !entries.is_in_a_bin(node)
                && entries.is_as_seen(group, place)
                && (!needs_look || entries.can_be_found(node))
        })
    };
    let groups = groups.iter().enumerate();
    groups
        .filter_map(|(index, group)| lost(group).then_some(index))
        .collect()
}

/// What items take of a tree, which has to have every node that is asked about.
struct Over<'a, F> {
    tree: &'a Tree,
    parent_of: F,
    /// The action of the nearest item at or above a node, as far as known. Of files that are no
    /// item nothing is noted: nothing else is looked up through them.
    nearest: HashMap<NodeId, Option<Action>>,
    /// The folders that hold an item.
    around: HashSet<NodeId>,
    /// Of these the ones that hold one that goes with no archive of its own.
    around_taken: HashSet<NodeId>,
    items: HashSet<NodeId>,
}

impl<'a, F: Fn(NodeId) -> Option<NodeId>> Over<'a, F> {
    fn new(tree: &'a Tree, items: &[Item], parent_of: F) -> Self {
        let nearest = items
            .iter()
            .map(|item| (item.node, Some(item.action)))
            .collect();
        let (mut around, mut around_taken) = (HashSet::new(), HashSet::new());
        for item in items {
            let taken = !matches!(item.action, Action::Zip { .. });
            let mut node = item.node;
            while let Some(parent) = parent_of(node) {
                let first = around.insert(parent);
                if !(taken && around_taken.insert(parent)) && !first {
                    break;
                }
                node = parent;
            }
        }
        Self {
            tree,
            parent_of,
            nearest,
            around,
            around_taken,
            items: items.iter().map(|item| item.node).collect(),
        }
    }

    /// Whether `member` stays as a whole. The copy of a zipped folder is in the archive.
    fn leaves(&mut self, member: NodeId) -> bool {
        !self.around.contains(&member)
            && matches!(self.action(member), None | Some(Action::Zip { .. }))
    }

    /// Whether an item takes of `member` without being it, and so without being read against a
    /// copy: one has to be found on the disk by what the tree tells of it. So it is for an item
    /// that is a member by another name than the one `told` by the search. What is zipped needs
    /// none.
    fn needs_look(&mut self, member: NodeId, told: bool) -> bool {
        let taken = !matches!(self.action(member), None | Some(Action::Zip { .. }));
        let read = told && self.items.contains(&member);
        self.around_taken.contains(&member) || (taken && !read)
    }

    /// The action of the item at or above `member`.
    fn action(&mut self, member: NodeId) -> Option<Action> {
        let mut way = Vec::new();
        let mut at = Some(member);
        let found = loop {
            let Some(node) = at else { break None };
            if let Some(&known) = self.nearest.get(&node) {
                break known;
            }
            if node != member || self.tree.flags(node).contains(Flags::DIRECTORY) {
                way.push(node);
            }
            at = (self.parent_of)(node);
        };
        self.nearest
            .extend(way.into_iter().map(|node| (node, found)));
        found
    }

    /// Whether an item is at, below or above `member`.
    fn touches(&mut self, member: NodeId) -> bool {
        self.around.contains(&member) || self.action(member).is_some()
    }
}

/// The log is kept around this many bytes.
const JOURNAL_LIMIT: u64 = 8 << 20;
/// The only name the log has, in whatever folder.
const LOG_NAME: &str = "operations.log";
/// The folder of the log in that of the program's data: one of its own, so that the folder above
/// the data may be a link or the root of a volume, as for the saved scans.
const LOG_FOLDER: &str = "journal";
/// How long a cancellation may take to reach a check that is going on.
const NOTICE: Duration = Duration::from_millis(20);

/// Why the check made before a move left an item where it was. It is the error of
/// [`Skip::Refused`](gigasift_actions::Skip::Refused).
#[derive(Debug)]
pub enum Withheld {
    /// A duplicate of which no other copy stays by this very plan: there are others, but each of
    /// them is chosen, or holds or lies in something that is. Leave one of them out of the plan.
    NoCopyStays,
    /// It holds a duplicate, or lies in one, and none of the copies that were to stay is still
    /// there as the tree has it. What takes them is to be reviewed again.
    CopyGone,
    /// As [`CopyGone`](Self::CopyGone), but this copy could not be looked at now and may still be
    /// as it was: it can be tried again. A copy with a folder that another program holds open, and
    /// could delete, is in use too, until that program closes it.
    CopyUnread { path: PathBuf, why: Altered },
    /// The duplicate could not be found to be the same as the others, or is no longer what the
    /// search for duplicates saw.
    Copy(Mismatch),
    /// The copy that was to stay could not be found to be the same as before.
    Kept(Mismatch),
    /// The group does not describe what was chosen.
    Group(VerifyError),
    /// The folder to be zipped could not be opened.
    Folder(Failure),
    /// A change to the folder while it is archived could not be ruled out, as on a network
    /// volume or on a disk that keeps no time of the last change.
    Unverifiable(String),
    /// The archive was not made.
    Zip(gigasift_archive::Error),
    /// The check stopped on an error of the program.
    Panicked(String),
    /// The archive could not be kept from being changed while the folder is moved.
    NotHeld(String),
    /// A check that panicked left an unfinished archive.
    Partial { file: PathBuf, why: Box<Withheld> },
    /// The archive was made and stays, and so does the original. The next archive of the folder
    /// needs the same name, so this one has to go first: after a new scan both can be chosen in
    /// one plan, this one for the Bin.
    ArchiveStays {
        archive: PathBuf,
        why: Box<Withheld>,
    },
}

impl fmt::Display for Withheld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCopyStays => f.write_str("no other copy of it would stay"),
            Self::CopyGone => f.write_str(
                "the copy that was to stay of what it takes is no longer there as it was: \
                 review it again",
            ),
            Self::CopyUnread { path, why } => write!(
                f,
                "the copy that was to stay of what it takes, {}, {why}: try it again",
                path.display()
            ),
            Self::Copy(why) => write!(f, "this copy {}", told(why)),
            Self::Kept(why) => write!(f, "the copy that would stay {}", told(why)),
            Self::Group(why) => write!(f, "its group of duplicates does not fit: {why:?}"),
            Self::Folder(why) => {
                let why = match why {
                    Failure::Missing => "it is missing",
                    Failure::InUse => "another program uses it",
                    Failure::Denied => "access is denied",
                    Failure::Other(why) => why,
                };
                write!(f, "the folder cannot be opened: {why}")
            }
            Self::Unverifiable(why) => f.write_str(why),
            Self::Zip(error) => write!(f, "{error}"),
            Self::Panicked(text) => write!(f, "the check failed: {text}"),
            Self::NotHeld(why) => {
                write!(f, "the archive cannot be kept from being changed: {why}")
            }
            Self::Partial { file, why } => {
                write!(f, "an unfinished archive {} is left: {why}", file.display())
            }
            Self::ArchiveStays { archive, why } => write!(
                f,
                "the archive {} was made and stays, and the original was not moved: {why}",
                archive.display()
            ),
        }
    }
}

impl Error for Withheld {}

fn told(why: &Mismatch) -> String {
    match why {
        Mismatch::Changed => "is not the same as when the duplicates were found".to_owned(),
        Mismatch::Missing => "is missing".to_owned(),
        Mismatch::Io(error) => format!("cannot be read: {error}"),
        Mismatch::ExtraData => "holds data that the comparison does not cover".to_owned(),
        Mismatch::Listing => "does not hold the same names as when it was scanned".to_owned(),
    }
}

/// `%LOCALAPPDATA%\Gigasift\journal\operations.log`, beside the saved scans, where [`operate`],
/// [`free`] and [`delete_for_good`] write; `None` if Windows does not say where that is. Read it with
/// [`read_journal`](gigasift_actions::read_journal).
pub fn journal_path() -> Option<PathBuf> {
    Some(log_folder().ok()?.join(LOG_NAME))
}

/// Writes in the log of operations that a program, by its name, is about to be removed. The log is
/// not held meanwhile: an uninstaller can stay open for long.
pub fn log_uninstall(name: &str, size: u64) -> io::Result<Ticket> {
    log_uninstall_in(&log_folder()?, name, size)
}

/// How what [`log_uninstall`] wrote ended.
pub fn log_uninstalled(ticket: Ticket, ending: &Ending) -> io::Result<()> {
    log_uninstalled_in(&log_folder()?, ticket, ending)
}

fn log_uninstall_in(folder: &Path, name: &str, size: u64) -> io::Result<Ticket> {
    let (_held, mut journal) = open_journal(folder, |_| Ok(()))?;
    let ticket = journal.intend(&Intent {
        path: &[name.as_bytes()],
        action: Action::Uninstall,
        size,
    })?;
    journal.finish()?;
    Ok(ticket)
}

fn log_uninstalled_in(folder: &Path, ticket: Ticket, ending: &Ending) -> io::Result<()> {
    let (_held, mut journal) = open_journal(folder, |_| Ok(()))?;
    journal.settle(ticket, ending)?;
    journal.finish()
}

pub(super) fn log_folder() -> io::Result<PathBuf> {
    log_folder_of(Store::for_user())
}

/// The log in `folder`, and what holds it there.
pub(super) fn open_log(folder: &Path) -> io::Result<(impl Sized, Journal)> {
    open_journal(folder, |_| Ok(()))
}

/// The folder of the log beside the saved scans of `store`.
fn log_folder_of(store: Option<Store>) -> io::Result<PathBuf> {
    let data = store.as_ref().and_then(|store| store.dir.parent());
    data.map(log_folder_in).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Windows does not say where the data of the program go",
        )
    })
}

/// The folder of the log in `data`, the folder of the program's data.
fn log_folder_in(data: &Path) -> PathBuf {
    data.join(LOG_FOLDER)
}

/// Carries out a reviewed plan on the disk it was made for. Each item is checked against the
/// scan right before it is moved to the Bin; the folder of a zip is archived beside it first. Of
/// the chosen items that are in one of `kept_copies`, the groups of duplicates, each is moved
/// only if a copy that stays is still the same; if one is in use or no longer the same, the next is
/// read. A chosen item that is in none but holds one of their members, or lies in one, is moved
/// only if a copy that stays is on the disk right before, as the tree has it; its content is not
/// read. What fails a check stays where it is.
///
/// Of the groups that [`left_without_copy`] tells of nothing is asked for, and what takes the last
/// copy goes, with one exception: a member chosen itself stays, with [`Withheld::NoCopyStays`],
/// while the tree has another one as the search saw it and only this plan takes that one too. So a
/// plan of the members alone never takes all of them at once.
///
/// Where ids stay with their files, another name of a file that is a member counts as that member:
/// an item that takes it needs a copy on the disk as above, and a member goes without being read
/// while another name of it stays, which is looked at. The other names of files inside a duplicate
/// folder are not followed: what takes one of these is moved with no look at the folder, and with
/// no word if by then the folder and its copies are gone.
///
/// A copy that is not read is not held either: another program can still change it between the look
/// and the move, and one that was rewritten with its size, date and id kept is not told apart.
///
/// `platform` must be the one made for the tree of the plan. `kept_copies` must be the groups that
/// were shown at the review, the ones [`left_without_copy`] was asked about: the plan does not
/// know them, and without them a duplicate is moved like any other item. They can be older than what
/// was read again into the tree, as there: a member that the tree no longer has as the search saw
/// it is no copy. If it was chosen itself it stays while there is another one that is, until a new
/// search tells what it is now. Groups of an earlier scan are refused: after a new scan the
/// duplicates have to be searched for again. What an operation moved is to be taken out of the
/// groups with [`remove_gone`](gigasift_dupes::remove_gone), before the tree is brought up to date
/// and the next one is planned: its number in the tree can go to a new entry, which would be taken
/// for a changed duplicate.
///
/// One group can lie in the copy of another that stays. Both are not to be carried out in one plan:
/// it takes one operation for each level, the outer group first, in the order of
/// [`Report::groups`](gigasift_dupes::Report::groups).
///
/// An item in a folder that is a member and changed since the search can by now have the content
/// of anything in the copy. So every file there that has the size of the item, or of a file in it,
/// has to be on the disk, each in any of the copies, and where these are many a whole copy. If
/// thousands of items are chosen one by one in such a folder, with thousands of files of one size,
/// that can take an hour, unless it is cancelled; after a new search it does not.
///
/// On a PC whose data folder for the program is on a disk that keeps no owner of a file (exFAT,
/// FAT32) no log opens, so nothing is moved.
///
/// The protected places are read anew at the start, and once more after the preparation, which can
/// take minutes. Nothing at all is done if one of them no longer allows an item of the plan, or if
/// an item has a warning by now that the plan did not show. They are not read again for each item:
/// a folder that becomes synced while the operation runs, also while it checks the first item, is
/// not noticed, and what is moved out of it goes in the cloud too. A warning names one synced
/// folder: if an item was shown with one that it holds, others in it are not told one by one, also
/// if they are synced only since.
///
/// What happened is in [`Operated::outcome`]: the reason of
/// [`Skip::Refused`](gigasift_actions::Skip::Refused) is a [`Withheld`], and it is stopped with a
/// [`Stop::Ledger`](gigasift_actions::Stop::Ledger) also if all was done and only the end of the log
/// may be missing. After a cancellation that is not told. The tree is brought up to date with
/// [`Tree::apply`](gigasift_core::tree::Tree::apply). What [`Outcome::rescan`] names is no longer
/// as the tree has it, and no function reads just that: on NTFS a refresh by
/// [`NtfsScanner`](crate::scanner::NtfsScanner) brings the tree up to date, and anything else takes
/// a new scan, after which the duplicates have to be searched for again.
///
/// Fails, with nothing done, if `platform` was made for another tree, also one of the same
/// folder, or the duplicates were found in another one, if an item is now protected or has another
/// warning, or the protected places cannot be read, or if the log cannot be written or lies in what
/// the plan moves. [`NotBegun::of`] tells which. The log is locked while it runs: another
/// operation of the user, in this process or another, fails with [`io::ErrorKind::WouldBlock`].
///
/// ```no_run
/// use std::path::Path;
///
/// use gigasift_actions::{Choice, Guard, Irrevocable, Plan, Request, Status};
/// use gigasift_core::scan::{Progress, Scanner};
/// use gigasift_dupes::remove_gone;
/// use gigasift_win::act::places::protected_places;
/// use gigasift_win::act::{WinPlatform, free, left_without_copy, operate};
/// use gigasift_win::walk::WalkScanner;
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
///
/// let protected = protected_places(&tree, root)?;
/// let guard = Guard::new(&tree, &protected.places)?;
/// // What the user chose, and the groups of duplicates it was chosen in, if any.
/// let requests: Vec<_> = tree
///     .children(tree.root())
///     .map(|node| Request { node, choice: Choice::Recycle })
///     .collect();
/// let plan = Plan::new(&guard, &requests);
/// let mut groups = Vec::new();
/// // Shown before anything is done, the items with their warnings.
/// for item in plan.items() {
///     println!("{:?} {:?}", tree.path(item.node), item.warnings);
/// }
/// for group in left_without_copy(&platform, &plan, &groups)? {
///     println!("No copy of the duplicates {group} would stay.");
/// }
/// if !yes("Move these to the Bin?")? {
///     return Ok(());
/// }
///
/// let operated = operate(&platform, &plan, &groups, &progress)?;
/// drop((plan, guard));
/// for done in &operated.outcome().results {
///     println!("{:?}", done.status);
/// }
/// // Of the duplicates first, while the tree still has what was moved.
/// let changes = &operated.outcome().changes;
/// remove_gone(&mut groups, &tree, &[], changes)?;
/// tree.apply(changes);
///
/// if !yes("Delete for good what is in the Bin now? Nothing brings it back.")? {
///     return Ok(());
/// }
/// let released = free(&platform, operated, Irrevocable::confirmed_by_user(), &progress);
/// let deleted = released
///     .results
///     .iter()
///     .filter(|done| matches!(done.status, Status::Deleted));
/// println!("{} deleted, {} bytes freed", deleted.count(), released.freed);
/// # Ok(())
/// # }
/// ```
pub fn operate(
    platform: &WinPlatform,
    plan: &Plan<'_>,
    kept_copies: &[Group],
    progress: &Progress,
) -> io::Result<Operated<Receipt>> {
    let folder = log_folder().map_err(NotBegun::Log)?;
    let source = DupeSource::new(platform, plan.tree());
    let parts = Parts {
        platform,
        source: &source,
        archive: &ArchivePlatform,
    };
    operate_checked(plan, &parts, kept_copies, places_now, &folder, progress)
}

/// Deletes for good what `operated` has just put in the Bin, and nothing else there, only while
/// the archive or the copy that stands for each item is as it was. What is refused stays in the
/// Bin, with the reason: an [`Unkept`] for what stands for it, and
/// [`Skip::NoReceipt`](gigasift_actions::Skip::NoReceipt) on a disk where an item cannot be found
/// there again, which the user empties by hand. So does a zipped folder that does not hold the same
/// as its archive, as when a file was away while the archive was made and back before the move.
///
/// A zipped folder also stays if anything in it has a stream or a reparse point, which its archive
/// lacks, or does not tell. That is a [`Status::Failed`](gigasift_actions::Status::Failed) that
/// names it, and nothing was deleted. If it came while the folder was being deleted, the item is
/// [`Status::Partial`](gigasift_actions::Status::Partial), and [`Released::lacking`] tells why.
///
/// A copy that [`operate`] looked at without reading it is looked at again. It may have gone to the
/// Bin itself, in a folder that was zipped after: then the archive stands for it, if it has that
/// copy as it was. In every other case the copy is looked for on the disk, also if there is an
/// archive. Such a copy is not held: another program can still change it after the look, while the
/// item is found and listed in the Bin and deleted, and one that was rewritten with its size, date
/// and id kept is not told apart.
///
/// `platform` must be of the same volume and folder as the one given to [`operate`], also one
/// made for a later scan.
///
/// If it is not, or the log cannot be written, nothing is deleted and everything stays in
/// [`Released::left`], which [`Released::stopped`] tells. The log is locked while it runs, and
/// while another operation of the user holds it that error is of the kind
/// [`io::ErrorKind::WouldBlock`].
pub fn free(
    platform: &WinPlatform,
    operated: Operated<Receipt>,
    consent: Irrevocable,
    progress: &Progress,
) -> Released<Receipt> {
    free_with(operated, consent, platform, log_folder(), progress)
}

/// Which disk, and from which folder of it, a platform was made for.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Origin {
    root_name: Vec<u8>,
    mark: Mark,
}

/// A platform that can tell which disk it is.
pub(crate) trait OnDisk: Platform {
    fn origin(&self) -> Origin;

    /// Whether `tree` is the one this platform was made for.
    fn made_for(&self, tree: &Tree) -> bool;

    /// Whether all that was scanned lies in a Bin.
    fn is_binned(&self) -> bool;

    /// Whether what was scanned is on a share.
    fn is_shared(&self) -> bool;
}

impl OnDisk for WinPlatform {
    fn origin(&self) -> Origin {
        Origin {
            root_name: self.root_name.clone(),
            mark: self.mark,
        }
    }

    fn made_for(&self, tree: &Tree) -> bool {
        tree.number() == self.tree_number
    }

    fn is_binned(&self) -> bool {
        self.binned
    }

    fn is_shared(&self) -> bool {
        self.shared
    }
}

/// [`operate_if`], for a plan that is of this disk and still allowed by the places as
/// `places` reads them now.
pub(crate) fn operate_checked<P: OnDisk, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    places: impl Fn(&Tree, &Path) -> io::Result<Vec<Place>>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Operated<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    check_searched(plan.tree(), kept_copies)?;
    let allowed = || allowed(parts.platform, plan.tree(), plan.items(), &places);
    allowed()?;
    // Asked again once all is prepared, which can take minutes.
    operate_if(plan, parts, kept_copies, allowed, folder, progress)
}

/// Refuses, before anything is done, a tree that the platform was not made for, and items of
/// which one is no longer allowed by the places as `places` reads them now, or allowed with
/// another warning than the one it was shown with.
fn allowed<P: OnDisk>(
    platform: &P,
    tree: &Tree,
    items: &[Item],
    places: impl Fn(&Tree, &Path) -> io::Result<Vec<Place>>,
) -> io::Result<()> {
    if !platform.made_for(tree) {
        return Err(NotBegun::OtherScan.into());
    }
    let root = PathBuf::from(os_name(tree.name(tree.root())));
    let places = places(tree, &root)?;
    let guard = Guard::new(tree, &places).map_err(io::Error::other)?;
    let mut warned = None;
    for item in items {
        let node = item.node;
        let path = || shown(&owned(&tree.path(node)));
        match guard.verdict(node) {
            Verdict::Refused(refusal) => {
                let path = path();
                return Err(NotBegun::Protected {
                    node,
                    path,
                    refusal,
                }
                .into());
            }
            Verdict::Warned(warning) if !item.warnings.contains(&ItemWarning::Guard(warning)) => {
                warned.get_or_insert_with(|| NotBegun::Warned {
                    node,
                    path: path(),
                    warning,
                });
            }
            _ => {}
        }
    }
    warned.map_or(Ok(()), |why| Err(why.into()))
}

/// The protected places as they are now.
pub(super) fn places_now(tree: &Tree, root: &Path) -> io::Result<Vec<Place>> {
    let found = protected_places(tree, root).map_err(io::Error::other)?;
    Ok(found.places)
}

/// What a plan is carried out with.
pub(crate) struct Parts<'a, P, S> {
    pub platform: &'a P,
    pub source: &'a S,
    pub archive: &'a dyn gigasift_archive::Platform,
}

/// Carries out `plan`, writing it down in the log in `folder`. Of the chosen items that are in
/// one of `kept_copies`, each is moved only if a copy that stays is still the same.
///
/// Fails, with nothing done, if the log cannot be written or lies in what the plan moves, or if
/// `allowed`, asked once all is prepared, says so.
fn operate_if<P: OnDisk, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    allowed: impl FnOnce() -> io::Result<()>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Operated<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let (_held, mut journal) =
        open_journal(folder, |log| check_outside(plan.tree(), plan.items(), log))
            .map_err(NotBegun::Log)?;
    let mut done = carry(plan, parts, kept_copies, allowed, &mut journal, progress)?;
    let outcome = &mut done.outcome;
    let statuses = outcome.results.iter().map(|done| &done.status);
    let finished = journal.finish();
    if outcome.stopped.is_some() {
        done.journal_finish_error = finished.err();
    } else {
        tell_of_the_log(&mut outcome.stopped, finished, statuses);
    }
    Ok(done)
}

/// [`operate_if`], with a plan that is allowed.
#[cfg(test)]
fn operate_with<P: OnDisk, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    folder: &Path,
    progress: &Progress,
) -> io::Result<Operated<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    operate_if(plan, parts, kept_copies, || Ok(()), folder, progress)
}

/// [`operate_if`], with any ledger.
fn carry<P: OnDisk, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    allowed: impl FnOnce() -> io::Result<()>,
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> io::Result<Operated<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let tree = plan.tree();
    let items = plan.items();
    let mut kept = Kept::default();
    let lasting = |file_id| parts.platform.lasting_id(file_id);
    let parent_of = |node| tree.parent(node);
    let hasher = kept.hasher.clone();
    // Shared, so that each folder is summed up once, and only if something asks about it.
    let platform = parts.platform;
    let mut entries = Entries::new(tree, lasting, platform.is_binned(), platform.is_shared());
    // Once cancelled each of these stops where it is: nothing is begun then, whatever they say.
    entries.stop_with(Some(progress));
    let mut copies = Copies::new(tree, items, kept_copies, &mut entries);
    let told = lost_groups(tree, items, kept_copies, parent_of, &mut entries);
    let told: HashSet<usize> = told.into_iter().collect();
    let groups = kept_copies.iter().enumerate();
    let untold = groups.filter_map(|(index, group)| (!told.contains(&index)).then_some(group));
    let untold = Noted::of(items, untold, parent_of, &mut entries);
    let taken = untold.find(items, &mut entries).taken;
    let mut stays = Stays::new(tree, items, taken, &mut entries, &hasher);
    // By the names of each folder to be zipped, the copies looked at in it: the item each was
    // looked at for, and its places in the list of that item.
    let mut in_zips: HashMap<Names, Vec<(Names, Vec<usize>)>> = items
        .iter()
        .filter(|item| matches!(item.action, Action::Zip { .. }))
        .map(|item| (owned(&tree.path(item.node)), Vec::new()))
        .collect();
    // Of these, the ones that the archive of the folder has.
    let mut archived: Vec<(NodeId, Archived)> = Vec::new();
    // The files that the archive of each folder left on the disk.
    let mut left: HashMap<NodeId, Left> = HashMap::new();
    // What was refused for not being as scanned.
    let mut unsure: Vec<Vec<Vec<u8>>> = Vec::new();
    // Names that were taken, by something the scan saw: a difference only if the plan has moved
    // that.
    let mut taken_by: Vec<(NodeId, Vec<Vec<u8>>)> = Vec::new();
    // What stands for the item being moved, until the next one or the end.
    let mut holding: Option<Hold<P::Held>> = None;
    let mut before = |item: &Item| {
        holding = None;
        let archives = Recorder {
            inner: parts.archive,
            temporary: Mutex::new(None),
            named: Mutex::new(None),
        };
        let names = owned(&tree.path(item.node));
        let mut partial = None;
        // The entry that is not as scanned, if that is why the check fails.
        let mut differs = None;
        let mut holds = None;
        let checked = caught(|| match item.action {
            Action::Zip { .. } => {
                let copies = in_zips.remove(&names).unwrap_or_default();
                let has = |survey: &Survey, ids: &[Option<u64>]| {
                    let looked = |item: &Names, place: usize| {
                        let looked = kept.looked.get(item)?.get(place)?;
                        Some(looked.as_ref())
                    };
                    Archived::new(survey, ids, &names, copies, looked, &hasher)
                };
                let made = zip(tree, item.node, parts, &archives, progress, has);
                let made = made.inspect_err(|why| {
                    if let Withheld::Zip(error) = why {
                        partial = error.leftover.clone();
                        differs = match &error.kind {
                            // The name was free when the folder was scanned.
                            ErrorKind::Exists(there) => {
                                let there = beside(&names, there);
                                match scanned(tree, item.node, &there) {
                                    Some(node) => {
                                        taken_by.push((node, there));
                                        None
                                    }
                                    None => Some(there),
                                }
                            }
                            ErrorKind::Changed(_)
                            | ErrorKind::Refused(_)
                            | ErrorKind::InUse(_)
                            | ErrorKind::Io { .. } => Some(names.clone()),
                            _ => None,
                        };
                    }
                    if let Withheld::Folder(_) = why {
                        differs = Some(names.clone());
                    }
                })?;
                holds = Some(made.all);
                archived.push((item.node, made));
                Ok(None)
            }
            _ => {
                let copy =
                    copies.check(tree, item.node, &mut stays, parts, progress, &mut unsure)?;
                // Last, and so right before the item goes.
                let mut looked = stays.check(item.node, parts.platform, progress, &mut unsure)?;
                looked.extend(copy.name);
                for (place, copy) in looked.iter().enumerate() {
                    let above = (1..=copy.names.len()).map(|length| &copy.names[..length]);
                    let zip = above.into_iter().find(|&names| in_zips.contains_key(names));
                    let Some(copies) = zip.and_then(|names| in_zips.get_mut(names)) else {
                        continue;
                    };
                    match copies.last_mut().filter(|(item, _)| *item == names) {
                        Some((_, places)) => places.push(place),
                        None => copies.push((names.clone(), vec![place])),
                    }
                }
                if !looked.is_empty() {
                    kept.looked.insert(names.clone(), looked);
                }
                Ok(Some((copy.stood, copy.holding)))
            }
        });
        unsure.extend(differs);

        let (made, temporary) = archives.finish();
        let archive = made.as_ref().map(|made| beside(&names, &made.path));
        let written = made.as_ref().map_or(0, |made| {
            fs::metadata(&made.path).map_or(0, |metadata| metadata.len())
        });
        let unfinished = temporary.filter(|_| made.is_none());
        let partial = partial.or_else(|| unfinished.clone());
        let partial = partial.as_deref().map(|file| beside(&names, file));
        let mut standing = None;
        let mut checked = checked.map(|copies| {
            if let Some((stood, hold)) = copies {
                standing = Some(match stood.is_empty() {
                    true => Standing::Plain,
                    false => Standing::Copy(stood),
                });
                holding = hold;
            }
        });
        // Kept also if the original then stays.
        if let (Some(made), Some(names)) = (made, &archive) {
            let seen = match made.held {
                Ok((file, sight)) => {
                    holding = Some(Hold {
                        around: Vec::new(),
                        open: vec![file],
                    });
                    Ok(sight)
                }
                Err(why) => {
                    if checked.is_ok() {
                        checked = Err(Withheld::NotHeld(why.clone()));
                    }
                    Err(why)
                }
            };
            standing = Some(Standing::Archive {
                file: Stood {
                    names: names.clone(),
                    seen: Seen::File(seen),
                },
                holds,
            });
        }
        if let Some(standing) = standing {
            kept.items.insert(names.clone(), standing);
        }
        let prepared = match checked {
            Ok(()) => Ok(Prepared { written }),
            // `run` then tells it as cancelled, whatever the check made of it. Not with an
            // unfinished archive still there: nothing but the refusal would say so.
            Err(_) if progress.is_cancelled() && partial.is_none() => Ok(Prepared { written }),
            Err(why) => Err(match (archive.as_ref(), unfinished) {
                (Some(archive), _) => Withheld::ArchiveStays {
                    archive: shown(archive),
                    why: Box::new(why),
                },
                (None, Some(file)) if matches!(why, Withheld::Panicked(_)) => Withheld::Partial {
                    file: plain(&file),
                    why: Box::new(why),
                },
                _ => why,
            }
            .into()),
        };
        left.insert(
            item.node,
            Left {
                written,
                archive,
                temporary: partial,
            },
        );
        prepared
    };
    allowed()?;
    let mut outcome = run(plan, parts.platform, &mut before, ledger, progress);
    drop(holding);
    let moved: HashSet<NodeId> = plan
        .items()
        .iter()
        .zip(&outcome.results)
        .filter(|(_, done)| matches!(done.status, Status::InBin))
        .map(|(item, _)| item.node)
        .collect();
    // Only now is it known which folders went to the Bin as their archives have them. A copy in
    // any other is looked for on the disk again.
    for (node, made) in archived.iter().filter(|(node, _)| moved.contains(node)) {
        let folder = Arc::new(owned(&tree.path(*node)));
        // Items share what was looked at, and so what became of it.
        let mut moved: HashMap<*const Looked, (Arc<Looked>, Arc<Looked>)> = HashMap::new();
        for (item, places) in &made.copies {
            for &place in places {
                let looked = kept.looked.get_mut(item);
                if let Some(copy) = looked.and_then(|looked| looked.get_mut(place)) {
                    let (_, now) = moved.entry(Arc::as_ptr(copy)).or_insert_with(|| {
                        let now = copy.archived_in(&folder);
                        (Arc::clone(copy), Arc::new(now))
                    });
                    *copy = Arc::clone(now);
                }
            }
        }
    }
    let taken_again = taken_by
        .into_iter()
        .filter(|(node, _)| moved.contains(node));
    unsure.extend(taken_again.map(|(_, names)| names));
    outcome.rescan.append(&mut unsure);
    let temporary_zips = tell_of(&mut outcome, plan, left);
    let set_aside: Vec<Item> = items
        .iter()
        .zip(&outcome.results)
        .filter(|(_, done)| matches!(done.status, Status::SetAside(_)))
        .map(|(item, _)| item.clone())
        .collect();
    // The tree is still the one of before. Also after a cancel all of it is noted, as a second
    // review of what was set aside by then goes by this alone.
    entries.stop_with(None);
    let noted = Noted::of(&set_aside, kept_copies, parent_of, &mut entries);
    Ok(Operated {
        noted,
        origin: parts.platform.origin(),
        outcome,
        kept,
        temporary_zips,
        journal_finish_error: None,
    })
}

#[derive(Default)]
struct Left {
    /// The size of the archive, zero if none was made.
    written: u64,
    archive: Option<Vec<Vec<u8>>>,
    temporary: Option<Vec<Vec<u8>>>,
}

/// Runs a check, telling what it panics with as the reason.
fn caught<T>(check: impl FnOnce() -> Result<T, Withheld>) -> Result<T, Withheld> {
    catch_unwind(AssertUnwindSafe(check))
        .unwrap_or_else(|panic| Err(Withheld::Panicked(message(&*panic))))
}

fn owned(path: &[&[u8]]) -> Vec<Vec<u8>> {
    path.iter().map(|name| name.to_vec()).collect()
}

/// `run` counts an archive only if the check that made it passed, and names no new file.
fn tell_of<R>(
    outcome: &mut Outcome<R>,
    plan: &Plan<'_>,
    mut left: HashMap<NodeId, Left>,
) -> HashMap<usize, Vec<Vec<u8>>> {
    let mut temporary = HashMap::new();
    for (index, (item, done)) in plan.items().iter().zip(&mut outcome.results).enumerate() {
        if let Some(left) = left.remove(&item.node) {
            done.written = left.written;
            outcome.rescan.extend(left.archive);
            if let Some(path) = left.temporary {
                outcome.rescan.push(path.clone());
                temporary.insert(index, path);
            }
        }
    }
    let written = outcome.results.iter().map(|done| done.written);
    outcome.written = written.fold(0, u64::saturating_add);
    temporary
}

/// The path on the disk of the names of an item, the root first, with every name as it is.
pub fn disk_path<N: AsRef<[u8]>>(names: &[N]) -> PathBuf {
    let mut names = names.iter().map(|name| os_name(name.as_ref()));
    let root: OsString = names.next().unwrap_or_default();
    let root = verbatim(Path::new(&root));
    PathBuf::from(names.fold(root, |folder, name| join(&folder, &name)))
}

/// How large [`operate`] would expect the zip of a folder to be, with the names of its path, the
/// root first. It only reads, and fails as making the zip would for what a zip cannot keep.
pub fn estimate_zip<N: AsRef<[u8]>>(
    folder: &[N],
    progress: &Progress,
) -> Result<Estimate, gigasift_archive::Error> {
    estimate_zip_at(&disk_path(folder), progress)
}

pub(crate) fn estimate_zip_at(
    folder: &Path,
    progress: &Progress,
) -> Result<Estimate, gigasift_archive::Error> {
    let survey = survey(folder, &ArchivePlatform, progress)?;
    estimate(&survey, progress)
}

/// Makes the archive of a folder, and looks once more that the folder is still what is in it.
/// `has` is then told what that is, and which file each content was read from.
fn zip<P: Platform, S, T>(
    tree: &Tree,
    node: NodeId,
    parts: &Parts<'_, P, S>,
    archives: &Recorder<'_>,
    progress: &Progress,
    has: impl FnOnce(&Survey, &[Option<u64>]) -> T,
) -> Result<T, Withheld> {
    // While it is held, the folders on the way cannot be exchanged for others.
    let _held = parts
        .platform
        .open(&tree.path(node))
        .map_err(Withheld::Folder)?;
    let folder = disk_path(&tree.path(node));
    let made = cancellable(progress, |progress| {
        let survey = survey(&folder, archives, progress)?;
        let estimate = estimate(&survey, progress)?;
        // A counter of its own: what the estimate read does not count for the archive.
        let made = cancellable(progress, |progress| {
            create(&survey, &estimate, &Options::default(), archives, progress)
        });
        archives.hold_named();
        let made = made?;
        check_unchanged(&survey, archives, progress)?;
        Ok(has(&survey, &made.ids))
    });
    made.map_err(|error: gigasift_archive::Error| match &error.kind {
        // One with a partial file left behind stays as it is, to name it.
        ErrorKind::Io { source, .. }
            if source.kind() == io::ErrorKind::Unsupported && error.leftover.is_none() =>
        {
            Withheld::Unverifiable(source.to_string())
        }
        _ => {
            let leftover = error.leftover.as_deref().map(plain);
            Withheld::Zip(gigasift_archive::Error { leftover, ..error })
        }
    })
}

/// The duplicates among what the plan takes, and the copies of each that stay.
struct Copies<'a> {
    groups: &'a [Group],
    /// The groups that each chosen node is a member of.
    of: HashMap<NodeId, Vec<Chosen>>,
    /// For each of those groups, found once as it can have any number of members.
    keepers: HashMap<usize, Keepers>,
    /// The other names of a chosen file that keep its content.
    names: HashMap<NodeId, Vec<NodeId>>,
}

/// The copies of a group that stay.
struct Keepers {
    /// The one suggested first, if it stays. Of a file each of its names that stays. One that was
    /// not as the search saw it, or could not be read, is taken out.
    nodes: VecDeque<NodeId>,
    /// The only one of those taken out that is tried again for each item once all are: with `true`
    /// one that could not be read, and may still be the same.
    again: Option<(NodeId, bool)>,
    /// How many members the tree has as the search saw them and out of the Bin, whatever the plan
    /// does with them.
    seen: usize,
}

impl Keepers {
    /// Whether the tree has another copy than an item, which itself was `counted` as one or not.
    fn others(&self, counted: bool) -> bool {
        self.seen > usize::from(counted)
    }
}

/// A group that an item is a member of.
struct Chosen {
    /// Its place in the list.
    group: usize,
    /// Whether the item is no longer as the search saw it.
    changed: bool,
    /// Whether it is one of those [`Keepers::seen`] counts.
    counted: bool,
}

/// What stands for an item that is about to go.
struct Checked<H> {
    /// The entries of the copies that it was read against.
    stood: Vec<Stood>,
    /// What holds these.
    holding: Option<Hold<H>>,
    /// Whether it was read at all.
    read: bool,
    /// Another name of its file that was looked at.
    name: Option<Arc<Looked>>,
}

impl<'a> Copies<'a> {
    fn new<L: Fn(u64) -> bool + Copy>(
        tree: &Tree,
        items: &[Item],
        groups: &'a [Group],
        entries: &mut Entries<'_, L>,
    ) -> Self {
        let taken: HashSet<NodeId> = items.iter().map(|item| item.node).collect();
        let mut over = Over::new(tree, items, |node| tree.parent(node));
        let mut of: HashMap<NodeId, Vec<Chosen>> = HashMap::new();
        let mut keepers = HashMap::new();
        let mut names = HashMap::new();
        let go_on = entries.go_on();
        for (index, group) in groups.iter().enumerate() {
            let members = || {
                let members = group.members.iter().copied().enumerate();
                members.take_while(|_| go_on())
            };
            let mut chosen = false;
            for (place, member) in members().filter(|(_, member)| taken.contains(member)) {
                chosen = true;
                let changed = !entries.is_as_seen(group, place);
                let mut others = entries.other_names(member);
                of.entry(member).or_default().push(Chosen {
                    group: index,
                    changed,
                    counted: !changed && (!others.is_empty() || !entries.is_in_a_bin(member)),
                });
                names.entry(member).or_insert_with(|| {
                    others.retain(|&name| over.leaves(name));
                    others
                });
            }
            if !chosen {
                continue;
            }
            let mut found = Keepers {
                nodes: VecDeque::new(),
                again: None,
                seen: 0,
            };
            for (place, member) in members() {
                if !tree.contains(member) || !entries.is_as_seen(group, place) {
                    continue;
                }
                let mut names = entries.other_names(member);
                if !entries.is_in_a_bin(member) {
                    names.insert(0, member);
                }
                if names.is_empty() {
                    continue;
                }
                found.seen += 1;
                // Whether the whole of it is where it was once the plan is carried out.
                names.retain(|&node| !over.touches(node));
                let first = found.nodes.len();
                found.nodes.extend(names);
                if member == group.keep {
                    found.nodes.rotate_left(first);
                }
            }
            keepers.insert(index, found);
        }
        Self {
            groups,
            of,
            keepers,
            names,
        }
    }

    /// Makes sure that a copy of a chosen duplicate stays: a look at another name of its file, or
    /// else a copy that is held from before both are read. Nothing is asked of what is no chosen
    /// duplicate, nor of the last copy that the tree has: the user was told of that one. `differs`
    /// gets what is not as scanned.
    fn check<P: Platform, S: Source, L: Fn(u64) -> bool + Copy>(
        &mut self,
        tree: &Tree,
        node: NodeId,
        stays: &mut Stays<'_, '_, L>,
        parts: &Parts<'_, P, S>,
        progress: &Progress,
        differs: &mut Vec<Names>,
    ) -> Result<Checked<P::Held>, Withheld>
    where
        P::Held: AsRef<Held>,
    {
        let mut done = Checked {
            stood: Vec::new(),
            holding: None,
            read: false,
            name: None,
        };
        let Some(of) = self.of.get(&node) else {
            return Ok(done);
        };
        if of
            .iter()
            .any(|of| of.changed && self.keepers[&of.group].others(of.counted))
        {
            return Err(Withheld::Copy(Mismatch::Changed));
        }
        let names = &self.names[&node];
        let mut no_name = match stays.by_name(names, parts.platform, progress, differs) {
            Some(Ok(name)) => {
                done.name = Some(name);
                return Ok(done);
            }
            Some(Err(why)) => Some(why),
            None => None,
        };
        for &Chosen {
            group: index,
            counted,
            ..
        } in of
        {
            let keepers = self.keepers.get_mut(&index).expect("noted with the node");
            let group = &self.groups[index];
            let against = |keep| read_against(tree, node, keep, group, parts, progress);
            let found = keepers.first_that(tree, names, against, progress, differs)?;
            let Some((stood, held)) = found else {
                match no_name.take() {
                    Some(why) => {
                        differs.push(owned(&tree.path(node)));
                        return Err(why);
                    }
                    None if keepers.others(counted) => return Err(Withheld::NoCopyStays),
                    None => continue,
                }
            };
            done.read = true;
            done.stood.extend(stood);
            match &mut done.holding {
                Some(holding) => {
                    holding.around.extend(held.around);
                    holding.open.extend(held.open);
                }
                None => done.holding = Some(held),
            }
        }
        Ok(done)
    }
}

/// Why an item was not found to be the same as a copy.
enum Unlike {
    /// Because of the copy: another one can do.
    Copy(Mismatch),
    /// Whatever the copy. With the path of the item, if that is not as scanned.
    Item(Withheld, Option<Names>),
}

impl Keepers {
    /// What `against` makes of the first copy that is still the same, `None` if there is none to
    /// ask about. If none is the same, why the last one is not, or one that could not be read and
    /// may be tried again. `names`, the other names of the item, were looked at in vain.
    fn first_that<T>(
        &mut self,
        tree: &Tree,
        names: &[NodeId],
        against: impl Fn(NodeId) -> Result<T, Unlike>,
        progress: &Progress,
        differs: &mut Vec<Names>,
    ) -> Result<Option<T>, Withheld> {
        let mut failed = None;
        loop {
            // Another name stays in the list, for the next items: it may only have been in use.
            let next = self.nodes.iter().position(|copy| !names.contains(copy));
            let next = next.and_then(|at| self.nodes.remove(at));
            let copy = match (next, failed.take()) {
                (Some(copy), why) => {
                    failed = why;
                    copy
                }
                (None, Some(why)) => return Err(Withheld::Kept(why)),
                (None, None) => match self.again {
                    Some((copy, _)) if !names.contains(&copy) => copy,
                    _ => return Ok(None),
                },
            };
            let why = match against(copy) {
                Ok(done) => {
                    self.nodes.push_front(copy);
                    return Ok(Some(done));
                }
                Err(Unlike::Item(why, entry)) => {
                    self.nodes.push_front(copy);
                    differs.extend(entry);
                    return Err(why);
                }
                Err(Unlike::Copy(why)) => why,
            };
            if progress.is_cancelled() {
                return Err(Withheld::Kept(why));
            }
            differs.push(owned(&tree.path(copy)));
            let unread = matches!(why, Mismatch::Io(_));
            if unread || !matches!(self.again, Some((_, true))) {
                self.again = Some((copy, unread));
            }
            if unread || !matches!(failed, Some(Mismatch::Io(_))) {
                failed = Some(why);
            }
        }
    }
}

/// Reads a chosen duplicate and the copy of it at `keep`, which is held from before it is read.
/// Says what the entries of that copy are.
fn read_against<P: Platform, S: Source>(
    tree: &Tree,
    node: NodeId,
    keep: NodeId,
    group: &Group,
    parts: &Parts<'_, P, S>,
    progress: &Progress,
) -> Result<(Vec<Stood>, Hold<P::Held>), Unlike>
where
    P::Held: AsRef<Held>,
{
    // `verify` reads nothing of the other members, but would go through all of them.
    let pair = Group {
        tree: group.tree,
        kind: group.kind,
        members: vec![keep, node],
        // The tree was asked about both already.
        seen: Vec::new(),
        keep,
        reason: group.reason,
        recoverable: group.recoverable,
        digest: group.digest,
    };
    let entries = entries(tree, keep);
    let kinds = entries
        .iter()
        .map(|(names, listing)| (names.as_slice(), listing.is_some()));
    // What reads the copy then tells that it was cancelled.
    let kinds = kinds.take_while(|_| !progress.is_cancelled());
    let held = Hold::of(parts.platform, kinds).map_err(|(_, why)| Unlike::Copy(mismatch(why)))?;
    let checked = cancellable(progress, |progress| {
        verify(tree, parts.source, &pair, keep, &[node], progress)
    });
    let checked = checked.map_err(|error| match error {
        VerifyError::Keep(why) => Unlike::Copy(why),
        other => Unlike::Item(Withheld::Group(other), None),
    })?;
    for copy in checked {
        let item = || Some(owned(&tree.path(node)));
        let unlike = |why| Unlike::Item(Withheld::Copy(why), item());
        copy.outcome.map_err(unlike)?;
    }
    let mut stood = Vec::with_capacity(entries.len());
    for ((names, listing), file) in entries.into_iter().zip(&held.open) {
        let seen = match listing {
            Some(listing) => Seen::Folder {
                same: Same::of(file).map_err(|error| error.to_string()),
                listing,
            },
            None => Seen::File(sight_of(file).map_err(|error| error.to_string())),
        };
        stood.push(Stood { names, seen });
    }
    Ok((stood, held))
}

/// The names of an entry, the root first.
type Names = Vec<Vec<u8>>;

/// The names of every entry of the copy at `keep`, each folder before what it holds, with the
/// sorted names in it for a folder.
fn entries(tree: &Tree, keep: NodeId) -> Vec<(Names, Option<Vec<Vec<u8>>>)> {
    let mut nodes = vec![keep];
    let mut found = Vec::new();
    let mut next = 0;
    while let Some(&node) = nodes.get(next) {
        let listing = tree.flags(node).contains(Flags::DIRECTORY).then(|| {
            let mut names = Vec::new();
            for child in tree.children(node) {
                nodes.push(child);
                names.push(tree.name(child).to_vec());
            }
            names.sort_unstable();
            names
        });
        found.push((owned(&tree.path(node)), listing));
        next += 1;
    }
    found
}

fn mismatch(why: kept::Altered) -> Mismatch {
    match why {
        kept::Altered::Missing => Mismatch::Missing,
        kept::Altered::InUse => Mismatch::Io(io::ErrorKind::ResourceBusy.into()),
        kept::Altered::Unreadable(why) => Mismatch::Io(io::Error::other(why)),
        kept::Altered::Changed | kept::Altered::Untellable => Mismatch::Changed,
    }
}

#[cfg(test)]
thread_local! {
    /// The progress of the innermost work of this thread, for a test to wait until a cancel
    /// has reached it.
    static UNDER_WAY: std::cell::RefCell<std::sync::Weak<Progress>> = Default::default();
}

/// Runs `work` with a progress of its own, which is cancelled as soon as `outer` is.
fn cancellable<T>(outer: &Progress, work: impl FnOnce(&Progress) -> T) -> T {
    let inner = Arc::new(Progress::default());
    #[cfg(test)]
    UNDER_WAY.set(Arc::downgrade(&inner));
    if outer.is_cancelled() {
        inner.cancel();
    }
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if outer.is_cancelled() {
                    inner.cancel();
                    break;
                }
                thread::park_timeout(NOTICE);
            }
        });
        // Also when `work` panics, or the scope would wait for ever.
        let _end = End(&done, watcher.thread().clone());
        work(&inner)
    })
}

struct End<'a>(&'a AtomicBool, thread::Thread);

impl Drop for End<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
        self.1.unpark();
    }
}

/// Holds an archive from before it is checked until the folder is moved, and notes its names
/// before anything is done with them, whatever happens next.
struct Recorder<'a> {
    inner: &'a dyn gigasift_archive::Platform,
    /// The name it was written under, and the file, which nobody can write to while it is open
    /// here.
    temporary: Mutex<Option<(PathBuf, io::Result<File>)>>,
    named: Mutex<Option<(PathBuf, Named)>>,
}

enum Named {
    /// The rename was asked for and has not answered.
    Asked,
    /// It got its name, with this size.
    Done(io::Result<u64>),
    /// The archive under its name, or why it could not be held there.
    Held(Result<(File, Sight), String>),
}

/// The archive that has its name.
struct Made {
    path: PathBuf,
    held: Result<(File, Sight), String>,
}

impl Recorder<'_> {
    /// Holds the archive, if it got its name. Whoever renamed it must have closed it.
    fn hold_named(&self) {
        let mut named = self.named.lock().unwrap_or_else(PoisonError::into_inner);
        let temporary = self
            .temporary
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((path, state @ Named::Done(_))) = &mut *named {
            let Named::Done(size) = mem::replace(state, Named::Asked) else {
                return;
            };
            let written = temporary.as_ref().map(|(_, written)| written);
            *state = Named::Held(hold_published(path, written, size));
        }
    }

    /// The archive that got its name, and the unfinished one if it is still there.
    fn finish(self) -> (Option<Made>, Option<PathBuf>) {
        // If it panicked before.
        self.hold_named();
        let temporary = self.temporary.into_inner();
        let temporary = temporary.unwrap_or_else(PoisonError::into_inner);
        let named = self.named.into_inner();
        let named = named.unwrap_or_else(PoisonError::into_inner);
        let made = named.and_then(|(path, named)| {
            let held = match named {
                Named::Held(held) => held,
                // It panicked: the rename had happened if the file that was written has the
                // new name.
                Named::Asked | Named::Done(_) => {
                    let (_, written) = temporary.as_ref()?;
                    let there = read_at(&path).ok()?;
                    let ours = Same::of(written.as_ref().ok()?).ok()? == Same::of(&there).ok()?;
                    ours.then(|| Err("the rename did not finish".to_owned()))?
                }
            };
            Some(Made { path, held })
        });
        // Dropped here, so that a removal that waits for it happens.
        let temporary = temporary.map(|(path, _)| path);
        let there = |path: &PathBuf| fs::symlink_metadata(path).is_ok();
        (made, temporary.filter(there))
    }
}

/// The file that was written, held, if it is still at `to` with the size it had when it got this
/// name. It is noted only now, with the handle that renamed it closed: ReFS can change the
/// dates of a file at that moment.
fn hold_published(
    to: &Path,
    written: Option<&io::Result<File>>,
    size: io::Result<u64>,
) -> Result<(File, Sight), String> {
    let text = |error: &io::Error| error.to_string();
    let written = written.ok_or("it was not held while it was checked")?;
    let written = written.as_ref().map_err(text)?;
    let size = size.map_err(|error| text(&error))?;
    let held = grip(written, false, false);
    let held = held.map_err(|why| format!("it cannot be held: {why:?}"))?;
    // From here on it keeps the name it has.
    let there = read_at(to).map_err(|error| text(&error))?;
    let known = |file| Same::of(file).map_err(|error| text(&error));
    let same = known(&held)? == known(&there)?;
    let now = held.metadata().map_err(|error| text(&error))?.len();
    if !same || now != size {
        return Err("another file took its name".to_owned());
    }
    let sight = sight_of(&held).map_err(|error| text(&error))?;
    Ok((held, sight))
}

/// Opens the file at the path to read it, hindering nobody.
fn read_at(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL)
        .open(path)
}

/// The file that was written, and whether nobody else can write to it, rename or remove it from
/// here on. It is the file of the handle it was written through, never what has its name by now.
fn keep_written(file: File) -> (File, io::Result<()>) {
    let access = FILE_GENERIC_READ | DELETE;
    let _quiet = QuietErrors::new();
    let beside = match reopen(&file, FILE_GENERIC_READ, SHARE_ALL, FILE_OPEN_NO_RECALL) {
        Ok(beside) => beside,
        Err(error) => return (file, Err(error)),
    };
    // It writes, and what is still open for that changes its dates when it is closed.
    drop(file);
    hooks::reached(Step::WriterClosed);
    let alone = Grip {
        access,
        share: FILE_SHARE_READ,
    };
    match regrip(&beside, alone) {
        Ok(held) => (held, Ok(())),
        Err(why) => {
            let why = io::Error::other(format!("the archive cannot be held: {why:?}"));
            // To be renamed or removed all the same.
            let shared = reopen(&beside, access, SHARE_ALL, FILE_OPEN_NO_RECALL);
            (shared.unwrap_or(beside), Err(why))
        }
    }
}

impl gigasift_archive::Platform for Recorder<'_> {
    fn facts(&self, path: &Path, metadata: &Metadata) -> io::Result<Facts> {
        self.inner.facts(path, metadata)
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        self.inner.free_space(folder)
    }

    fn utc_offset(&self, unix_seconds: i64) -> i32 {
        self.inner.utc_offset(unix_seconds)
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        self.inner.remove(file, path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        self.inner.lasting_id(file)
    }

    fn written(&self, temporary: &Path, file: File) -> File {
        let note = |held| {
            let mut slot = self
                .temporary
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *slot = Some((temporary.to_owned(), held));
        };
        // For its name to be known also if this panics.
        note(Err(io::Error::other("it was not held")));
        let (file, alone) = keep_written(self.inner.written(temporary, file));
        // A handle of its own, which stays when that one is closed.
        let share = FILE_SHARE_READ | FILE_SHARE_DELETE;
        let beside = || reopen(&file, FILE_GENERIC_READ, share, FILE_OPEN_NO_RECALL);
        note(alone.and_then(|()| beside()));
        file
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        let note = |named| {
            let mut slot = self.named.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = named;
        };
        // One that others could have changed since it was checked gets no name.
        let temporary = self
            .temporary
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((_, Err(why))) = &*temporary {
            return Err(io::Error::new(why.kind(), why.to_string()));
        }
        drop(temporary);
        note(Some((to.to_owned(), Named::Asked)));
        let renamed = self.inner.rename_new(file, from, to);
        renamed.inspect_err(|_| note(None))?;
        let size = file.metadata().map(|metadata| metadata.len());
        note(Some((to.to_owned(), Named::Done(size))));
        Ok(())
    }
}

/// What lies beside the folder with these names, as an archive of it does.
fn beside(names: &[Vec<u8>], file: &Path) -> Vec<Vec<u8>> {
    let mut path = names[..names.len().saturating_sub(1)].to_vec();
    let name = file.file_name().map(|name| name.as_encoded_bytes());
    path.push(name.unwrap_or_default().to_vec());
    path
}

/// What the scan had beside `node` with the last of `names`.
fn scanned(tree: &Tree, node: NodeId, names: &[Vec<u8>]) -> Option<NodeId> {
    let siblings = tree.parent(node).into_iter();
    let mut siblings = siblings.flat_map(|folder| tree.children(folder));
    let name = names.last()?;
    siblings.find(|&sibling| tree.name(sibling) == name)
}

fn message(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
    text.or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "it stopped without saying why".to_owned())
}

/// Refuses a log that is inside something the plan takes away.
fn check_outside(tree: &Tree, items: &[Item], journal: &Path) -> io::Result<()> {
    let root = real(&PathBuf::from(os_name(tree.name(tree.root()))))?;
    let journal = real(&std::path::absolute(journal)?)?;
    let Ok(below) = journal.strip_prefix(&root) else {
        return Ok(());
    };
    // Without regard to case, which can only refuse more.
    let fold = |name: &[u8]| String::from_utf8_lossy(name).to_lowercase();
    let below: Vec<String> = below
        .components()
        .map(|part| fold(part.as_os_str().as_encoded_bytes()))
        .collect();
    let taken: HashSet<Vec<String>> = items
        .iter()
        // A link is moved itself: what it leads to stays.
        .filter(|item| !tree.flags(item.node).contains(Flags::LINK))
        .map(|item| {
            tree.path(item.node)
                .iter()
                .skip(1)
                .map(|name| fold(name))
                .collect()
        })
        .collect();
    if (1..=below.len()).any(|length| taken.contains(&below[..length])) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the log of operations is inside something that is to be removed",
        ));
    }
    Ok(())
}

/// The canonical path of `path`, which need not exist: that of the nearest folder around it
/// that does, and then the rest.
fn real(path: &Path) -> io::Result<PathBuf> {
    let mut missing = Vec::new();
    let mut there = path;
    loop {
        match fs::canonicalize(there) {
            Ok(found) => return Ok(found.join(missing.iter().rev().collect::<PathBuf>())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(above), Some(name)) = (there.parent(), there.file_name()) else {
                    return Err(error);
                };
                missing.push(name);
                there = above;
            }
            Err(error) => return Err(error),
        }
    }
}
