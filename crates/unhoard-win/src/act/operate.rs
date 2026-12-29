//! Carries out a reviewed plan. [`run`] checks each item against the scan right before moving
//! it; what is added here is what only this disk can tell, the archive of a folder to be zipped
//! and another look at a duplicate and at a copy of it that stays.

use std::any::Any;
use std::collections::{HashMap, HashSet};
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

use unhoard_actions::{
    Action, Failure, FinalPlan, Guard, Irrevocable, Item, Ledger, Outcome, Place, Plan, Platform,
    Prepared, Status, Verdict, run,
};
use unhoard_archive::{
    ErrorKind, Facts, Options, Survey, check_unchanged, create, estimate, survey,
};
use unhoard_core::record::Flags;
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Group, Mismatch, Source, VerifyError, verify};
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

mod forgood;
mod kept;
mod notes;
mod stays;

#[cfg(test)]
use forgood::delete_checked;
pub use forgood::{LostCopies, SecondReview, delete_for_good};

use kept::free_with;
pub use kept::{Altered, Operated, Released, Unkept};
use kept::{Hold, Kept, Seen, Sight, Standing, Stood, grip, open_journal, plain, shown, sight_of};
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
/// `platform` must be the one made for the tree of the plan.
///
/// The groups can be older than what was read again into the tree, as [`Outcome::rescan`] asks
/// for. A member stays only if the tree has it as the search saw it, which
/// [`Group::is_as_seen`] tells: one that was written to or replaced since is no copy any more, nor
/// is a folder with any change in it, nor, where ids do not stay with their files, what was moved
/// or renamed. Copies that came up since are only known after a new search. Written to with size
/// and date kept, to the second, a member is not told apart.
pub fn left_without_copy(platform: &WinPlatform, plan: &Plan<'_>, groups: &[Group]) -> Vec<usize> {
    let tree = plan.tree();
    let parent_of = |node| tree.parent(node);
    let lasting = |file_id| platform.lasting_id(file_id);
    let mut entries = Entries::new(tree, lasting);
    lost_groups(tree, plan.items(), groups, parent_of, &mut entries)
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
    let mut lost = |group: &Group| {
        let members = group.members.iter().copied().enumerate();
        let members = members.take_while(|_| go_on());
        let mut there = members.filter(|&(_, node)| tree.contains(node));
        if !there.clone().any(|(_, node)| over.touches(node)) {
            return false;
        }
        // What is a duplicate itself is read against its copy, whatever the tree tells of that.
        let needs_look = there.clone().any(|(_, node)| over.needs_look(node));
        !there.any(|(place, node)| {
            over.leaves(node)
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
    items: HashSet<NodeId>,
}

impl<'a, F: Fn(NodeId) -> Option<NodeId>> Over<'a, F> {
    fn new(tree: &'a Tree, items: &[Item], parent_of: F) -> Self {
        let nearest = items
            .iter()
            .map(|item| (item.node, Some(item.action)))
            .collect();
        let mut around = HashSet::new();
        for item in items {
            let mut node = item.node;
            while let Some(parent) = parent_of(node) {
                if !around.insert(parent) {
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
            items: items.iter().map(|item| item.node).collect(),
        }
    }

    /// Whether `member` stays as a whole. The copy of a zipped folder is in the archive.
    fn leaves(&mut self, member: NodeId) -> bool {
        !self.around.contains(&member)
            && matches!(self.action(member), None | Some(Action::Zip { .. }))
    }

    /// Whether an item takes of `member` without being it, and so without being read against a
    /// copy: one has to be found on the disk by what the tree tells of it.
    fn needs_look(&mut self, member: NodeId) -> bool {
        let taken = !matches!(self.action(member), None | Some(Action::Zip { .. }));
        self.around.contains(&member) || (taken && !self.items.contains(&member))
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
/// [`Skip::Refused`](unhoard_actions::Skip::Refused).
#[derive(Debug)]
pub enum Withheld {
    /// A duplicate of which no other copy stays: each of them is chosen, or holds or lies in
    /// something that is.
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
    Zip(unhoard_archive::Error),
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

/// `%LOCALAPPDATA%\Unhoard\journal\operations.log`, beside the saved scans, where [`operate`],
/// [`free`] and [`delete_for_good`] write; `None` if Windows does not say where that is. Read it with
/// [`read_journal`](unhoard_actions::read_journal).
pub fn journal_path() -> Option<PathBuf> {
    Some(log_folder().ok()?.join(LOG_NAME))
}

fn log_folder() -> io::Result<PathBuf> {
    log_folder_of(Store::for_user())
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
/// only if a copy that stays is still the same. A chosen item that is in none but holds one of
/// their members, or lies in one, is moved only if a copy that stays is on the disk right before,
/// as the tree has it; its content is not read. Neither is asked for in the groups that
/// [`left_without_copy`] tells of. What fails a check stays where it is.
///
/// A copy that is not read is not held either: another program can still change it between the look
/// and the move, and one that was rewritten with its size, date and id kept is not told apart.
///
/// `platform` must be the one made for the tree of the plan. `kept_copies` must be the groups that
/// were shown at the review, the ones [`left_without_copy`] was asked about: the plan does not
/// know them, and without them a duplicate is moved like any other item. They can be older than what
/// was read again into the tree, as there: a member that the tree no longer has as the search saw
/// it is no copy, and stays if it was chosen itself, until a new search tells what it is now. What
/// an operation moved is to be taken out of the groups with [`Group::remove`] before the next one:
/// its number in the tree can go to a new entry, which would be taken for a changed duplicate.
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
/// The protected places are read anew, and nothing at all is done if one of them no longer
/// allows an item of the plan. What happened is in
/// [`Operated::outcome`]: the reason of [`Skip::Refused`](unhoard_actions::Skip::Refused) is a
/// [`Withheld`]. The tree is brought up to date with
/// [`Tree::apply`](unhoard_core::tree::Tree::apply) and by reading again what
/// [`Outcome::rescan`] names.
///
/// Fails, with nothing done, if `platform` was made for another tree, also one of the same
/// folder, if an item is now protected or the protected places cannot be read, or if the log
/// cannot be written or lies in what the plan moves. The log is locked while it runs: another
/// operation of the user, in this process or another, fails with [`io::ErrorKind::WouldBlock`].
///
/// ```no_run
/// use std::path::Path;
///
/// use unhoard_actions::{Choice, Guard, Irrevocable, Plan, Request, Status};
/// use unhoard_core::scan::{Progress, Scanner};
/// use unhoard_win::act::places::protected_places;
/// use unhoard_win::act::{WinPlatform, free, left_without_copy, operate};
/// use unhoard_win::walk::WalkScanner;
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
/// let groups = Vec::new();
/// // Shown with the plan, before anything is done.
/// let _lost = left_without_copy(&platform, &plan, &groups);
///
/// let operated = operate(&platform, &plan, &groups, &progress)?;
/// drop((plan, guard));
/// for done in &operated.outcome().results {
///     println!("{:?}", done.status);
/// }
/// tree.apply(&operated.outcome().changes);
///
/// // Only after the user confirmed that there is no way back.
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
    let folder = log_folder()?;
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
/// [`Skip::NoReceipt`](unhoard_actions::Skip::NoReceipt) on a disk where an item cannot be found
/// there again, which the user empties by hand. So does a zipped folder that does not hold the same
/// as its archive, as when a file was away while the archive was made and back before the move.
///
/// A zipped folder also stays if anything in it has a stream or a reparse point, which its archive
/// lacks, or does not tell. That is a [`Status::Failed`](unhoard_actions::Status::Failed) that
/// names it, and nothing was deleted. If it came while the folder was being deleted, the item is
/// [`Status::Partial`](unhoard_actions::Status::Partial), and [`Released::lacking`] tells why.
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
}

/// [`operate_with`], for a plan that is of this disk and still allowed by the places as
/// `places` reads them now.
pub(crate) fn operate_checked<P: OnDisk, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    places: impl FnOnce(&Tree, &Path) -> io::Result<Vec<Place>>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<Operated<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    allowed(parts.platform, plan.tree(), plan.items(), places)?;
    operate_with(plan, parts, kept_copies, folder, progress)
}

/// Refuses, before anything is done, a tree that the platform was not made for, and items of
/// which one is no longer allowed by the places as `places` reads them now.
fn allowed<P: OnDisk>(
    platform: &P,
    tree: &Tree,
    items: &[Item],
    places: impl FnOnce(&Tree, &Path) -> io::Result<Vec<Place>>,
) -> io::Result<()> {
    if !platform.made_for(tree) {
        return Err(refused(
            "the plan is not of the scan that this platform was made for".to_owned(),
        ));
    }
    let root = PathBuf::from(os_name(tree.name(tree.root())));
    let places = places(tree, &root)?;
    let guard = Guard::new(tree, &places).map_err(io::Error::other)?;
    let now_refused = |item: &&Item| matches!(guard.verdict(item.node), Verdict::Refused(_));
    if let Some(item) = items.iter().find(now_refused) {
        let path = shown(&owned(&tree.path(item.node)));
        return Err(refused(format!(
            "{} is protected now, so the plan must be made again",
            path.display()
        )));
    }
    Ok(())
}

fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// The protected places as they are now.
fn places_now(tree: &Tree, root: &Path) -> io::Result<Vec<Place>> {
    let found = protected_places(tree, root).map_err(io::Error::other)?;
    Ok(found.places)
}

/// What a plan is carried out with.
pub(crate) struct Parts<'a, P, S> {
    pub platform: &'a P,
    pub source: &'a S,
    pub archive: &'a dyn unhoard_archive::Platform,
}

/// Carries out `plan`, writing it down in the log in `folder`. Of the chosen items that are in
/// one of `kept_copies`, each is moved only if a copy that stays is still the same.
///
/// Fails, with nothing done, if the log cannot be written or lies in what the plan moves.
pub(crate) fn operate_with<P: OnDisk, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    folder: &Path,
    progress: &Progress,
) -> io::Result<Operated<P::Receipt>>
where
    P::Held: AsRef<Held>,
{
    let (_held, mut journal) =
        open_journal(folder, |log| check_outside(plan.tree(), plan.items(), log))?;
    Ok(carry(plan, parts, kept_copies, &mut journal, progress))
}

/// [`operate_with`], with any ledger.
fn carry<P: OnDisk, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> Operated<P::Receipt>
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
    let mut entries = Entries::new(tree, lasting);
    // Once cancelled each of these stops where it is: nothing is begun then, whatever they say.
    entries.stop_with(Some(progress));
    let copies = Copies::new(tree, items, kept_copies, &mut entries);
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
                let copy = copies.check(tree, item.node, parts, progress);
                let copy = copy.map_err(|(why, entry)| {
                    differs = entry;
                    why
                })?;
                // Last, and so right before the item goes.
                let looked = stays.check(item.node, parts.platform, progress, &mut unsure)?;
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
                Ok(Some(copy))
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
        let found = Left {
            written,
            files: archive.iter().chain(&partial).cloned().collect(),
        };
        left.insert(item.node, found);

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
        match checked {
            Ok(()) => Ok(Prepared { written }),
            // `run` then tells it as cancelled, whatever the check made of it.
            Err(_) if progress.is_cancelled() => Ok(Prepared { written }),
            Err(why) => Err(match (archive, unfinished) {
                (Some(archive), _) => Withheld::ArchiveStays {
                    archive: shown(&archive),
                    why: Box::new(why),
                },
                (None, Some(file)) if matches!(why, Withheld::Panicked(_)) => Withheld::Partial {
                    file: plain(&file),
                    why: Box::new(why),
                },
                _ => why,
            }
            .into()),
        }
    };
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
    tell_of(&mut outcome, plan, &left);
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
    Operated {
        noted,
        origin: parts.platform.origin(),
        outcome,
        kept,
    }
}

#[derive(Default)]
struct Left {
    /// The size of the archive, zero if none was made.
    written: u64,
    /// The names of each, the root first.
    files: Vec<Vec<Vec<u8>>>,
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
fn tell_of<R>(outcome: &mut Outcome<R>, plan: &Plan<'_>, left: &HashMap<NodeId, Left>) {
    for (item, done) in plan.items().iter().zip(&mut outcome.results) {
        if let Some(left) = left.get(&item.node) {
            done.written = left.written;
            outcome.rescan.extend(left.files.iter().cloned());
        }
    }
    let written = outcome.results.iter().map(|done| done.written);
    outcome.written = written.fold(0, u64::saturating_add);
}

/// The path on the disk of the names of an item, the root first, with every name as it is.
fn disk_path<N: AsRef<[u8]>>(names: &[N]) -> PathBuf {
    let mut names = names.iter().map(|name| os_name(name.as_ref()));
    let root: OsString = names.next().unwrap_or_default();
    let root = verbatim(Path::new(&root));
    PathBuf::from(names.fold(root, |folder, name| join(&folder, &name)))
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
    made.map_err(|error: unhoard_archive::Error| match &error.kind {
        // One with a partial file left behind stays as it is, to name it.
        ErrorKind::Io { source, .. }
            if source.kind() == io::ErrorKind::Unsupported && error.leftover.is_none() =>
        {
            Withheld::Unverifiable(source.to_string())
        }
        _ => {
            let leftover = error.leftover.as_deref().map(plain);
            Withheld::Zip(unhoard_archive::Error { leftover, ..error })
        }
    })
}

/// The duplicates among what the plan takes, and the copy of each that stays.
struct Copies<'a> {
    groups: &'a [Group],
    /// The groups each chosen node is in.
    of: HashMap<NodeId, Vec<usize>>,
    /// For each of those groups, found once as it can have any number of members.
    keep: HashMap<usize, Option<NodeId>>,
    /// The chosen nodes that are no longer what the search found to be a duplicate.
    changed: HashSet<NodeId>,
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
        let mut of: HashMap<NodeId, Vec<usize>> = HashMap::new();
        let mut keep = HashMap::new();
        let mut changed = HashSet::new();
        let go_on = entries.go_on();
        for (index, group) in groups.iter().enumerate() {
            let members = || {
                let members = group.members.iter().copied().enumerate();
                members.take_while(|_| go_on())
            };
            for (place, member) in members().filter(|(_, member)| taken.contains(member)) {
                if !entries.is_as_seen(group, place) {
                    changed.insert(member);
                }
                of.entry(member).or_default().push(index);
                keep.entry(index).or_insert_with(|| {
                    // Whether the whole of it is where it was once the plan is carried out.
                    let mut stays = |&(place, node): &(usize, NodeId)| {
                        tree.contains(node)
                            && !over.touches(node)
                            && entries.is_as_seen(group, place)
                    };
                    // The one suggested, if it stays.
                    let suggested = members().find(|&(_, node)| node == group.keep);
                    let suggested = suggested.filter(&mut stays);
                    let copy = suggested.or_else(|| members().find(stays));
                    copy.map(|(_, node)| node)
                });
            }
        }
        Self {
            groups,
            of,
            keep,
            changed,
        }
    }

    /// Whether the node is an item that is checked as a duplicate.
    fn chosen(&self, node: NodeId) -> bool {
        self.of.contains_key(&node)
    }

    /// Reads a chosen duplicate and the copy of it that stays, which is held from before it
    /// is read. Says what the entries of that copy are, none for what is not a chosen
    /// duplicate. An error comes with the entry that is not as scanned, if that is why.
    fn check<P: Platform, S: Source>(
        &self,
        tree: &Tree,
        node: NodeId,
        parts: &Parts<'_, P, S>,
        progress: &Progress,
    ) -> Result<Checked<P::Held>, (Withheld, Option<Names>)>
    where
        P::Held: AsRef<Held>,
    {
        if self.changed.contains(&node) {
            return Err((Withheld::Copy(Mismatch::Changed), None));
        }
        let mut stood = Vec::new();
        let mut holding: Option<Hold<P::Held>> = None;
        for &index in self.of.get(&node).into_iter().flatten() {
            let group = &self.groups[index];
            let keep = self.keep.get(&index).copied().flatten();
            let keep = keep.ok_or((Withheld::NoCopyStays, None))?;
            // `verify` reads nothing of the other members, but would go through all of them.
            let pair = Group {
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
            let keeper = entries.first().map(|(names, _)| names.clone());
            let kinds = entries
                .iter()
                .map(|(names, listing)| (names.as_slice(), listing.is_some()));
            // What reads the copy then tells that it was cancelled.
            let kinds = kinds.take_while(|_| !progress.is_cancelled());
            let held = Hold::of(parts.platform, kinds)
                .map_err(|(_, why)| (Withheld::Kept(mismatch(why)), keeper.clone()))?;
            let checked = cancellable(progress, |progress| {
                verify(tree, parts.source, &pair, keep, &[node], progress)
            });
            let checked = checked.map_err(|error| match error {
                VerifyError::Keep(why) => (Withheld::Kept(why), keeper.clone()),
                other => (Withheld::Group(other), None),
            })?;
            for copy in checked {
                let item = || Some(owned(&tree.path(node)));
                copy.outcome.map_err(|why| (Withheld::Copy(why), item()))?;
            }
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
            match &mut holding {
                Some(holding) => {
                    holding.around.extend(held.around);
                    holding.open.extend(held.open);
                }
                None => holding = Some(held),
            }
        }
        Ok((stood, holding))
    }
}

/// The names of an entry, the root first.
type Names = Vec<Vec<u8>>;

/// The entries of the copy that stays, and what holds them.
type Checked<H> = (Vec<Stood>, Option<Hold<H>>);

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

/// Runs `work` with a progress of its own, which is cancelled as soon as `outer` is.
fn cancellable<T>(outer: &Progress, work: impl FnOnce(&Progress) -> T) -> T {
    let inner = Progress::default();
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
    inner: &'a dyn unhoard_archive::Platform,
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

impl unhoard_archive::Platform for Recorder<'_> {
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
