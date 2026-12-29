//! What stands for what was moved, the archive of a folder or the copy of a duplicate: it is
//! held, so that nothing changes it, while the original is moved and while it is deleted for
//! good, and it has to be as it was.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::hash::RandomState;
use std::io;
use std::mem;
use std::ops::ControlFlow;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use unhoard_actions::{
    Action, Ending, Failure, Freeing, InBin, Intent, Irrevocable, Journal, Ledger, Outcome,
    Platform, Status, Stop, Ticket, free_now,
};
use unhoard_core::scan::Progress;
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    READ_CONTROL,
};

use super::forgood::Unchanged;
use super::stays::{Looked, Sum, look};
use super::{JOURNAL_LIMIT, LOG_NAME, Names, Noted, OnDisk, Origin, disk_path};
use crate::act::archive::{
    recorded_change, reparse_holds_data, reparse_tag, standard_info, volume_of_file,
};
use crate::act::hooks::{self, Step};
use crate::act::item::{
    FOLDER_ACCESS, Grip, Held, Same, basic_info, io_error, is_away, list, listed, regrip,
};
use crate::relative::{SHARE_ALL, SHARE_FOLDER, open_at};
use crate::store::{find_private, hold_private, owned_by_user};
use crate::volume::QuietErrors;
use crate::walk::{BUFFER_WORDS, os_name};

/// Makes a disk that keeps no time of the last change, for this thread, until dropped.
#[cfg(test)]
pub(super) mod fault {
    use std::cell::Cell;

    thread_local! {
        static WITHOUT: Cell<bool> = const { Cell::new(false) };
    }

    pub struct Without;

    pub fn no_change_time() -> Without {
        WITHOUT.set(true);
        Without
    }

    impl Drop for Without {
        fn drop(&mut self) {
            WITHOUT.set(false);
        }
    }

    pub fn is_without() -> bool {
        WITHOUT.get()
    }
}

/// Opens what is at the path itself, a link too, and downloads nothing.
fn options(share: u32, flags: u32) -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .share_mode(share)
        .custom_flags(flags | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL);
    options
}

/// Fails for what is only in the cloud, a link, or not of the kind expected. `away` is what
/// the folder of the item said of the cloud.
fn check_kind(item: &File, away: bool, folder: bool) -> Result<(), Altered> {
    let attributes = basic_info(item)?.FileAttributes;
    if away || is_away(attributes, 0) {
        return Err(cloud_only());
    }
    let tag = reparse_tag(item, attributes)?;
    if is_away(attributes, tag) {
        return Err(cloud_only());
    }
    let is_folder = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    if is_folder != folder || reparse_holds_data(attributes, tag) {
        return Err(Altered::Changed);
    }
    Ok(())
}

fn cloud_only() -> Altered {
    Altered::Unreadable("it is not all on this disk: in the cloud, or marked as offline".to_owned())
}

/// Opens once more what `asking` is a handle of, to keep it as it is until dropped. A file is
/// read and can only be read by others: not written, renamed or removed, and this fails while
/// another program writes to it. A folder is listed and cannot be renamed or removed; what is
/// in it can still change.
pub(super) fn grip(asking: &File, away: bool, folder: bool) -> Result<File, Altered> {
    // Asked first, as nothing is to be read of what is only in the cloud.
    check_kind(asking, away, folder)?;
    let grip = match folder {
        true => Grip {
            access: FOLDER_ACCESS,
            share: SHARE_FOLDER,
        },
        // Without the rights of a backup, which would pass over the access list.
        false => Grip {
            access: FILE_GENERIC_READ,
            share: FILE_SHARE_READ,
        },
    };
    hooks::reached(Step::KindAsked);
    let held = regrip(asking, grip)?;
    // What it is can change in place until it is held.
    check_kind(&held, away, folder)?;
    Ok(held)
}

/// The entry `name` of a held folder, held as [`grip`] does.
fn entry_in(folder: &File, name: &[u8], is_folder: bool) -> Result<File, Altered> {
    let name = os_name(name);
    // Asked first, as only the folder tells all about the cloud.
    let told = listed(&anew(folder)?, &name)?;
    if is_away(told.attributes, told.tag) {
        return Err(cloud_only());
    }
    let asking = open_at(
        folder,
        &name,
        FILE_READ_ATTRIBUTES,
        SHARE_ALL,
        FILE_OPEN_NO_RECALL,
    )?;
    grip(&asking, false, is_folder)
}

/// A file as it was at one moment.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(super) struct Sight {
    same: Same,
    size: u64,
    modified: i64,
    /// `None` where the disk keeps no time of the last change: size and date can be put back
    /// there, so nothing but reading tells whether it is still the same.
    changed: Option<i64>,
}

pub(super) fn sight_of(file: &File) -> io::Result<Sight> {
    let basic = basic_info(file)?;
    let changed = recorded_change(basic.ChangeTime, &volume_of_file(file)?.name);
    #[cfg(test)]
    let changed = changed.filter(|_| !fault::is_without());
    Ok(Sight {
        same: Same::of(file)?,
        size: u64::try_from(standard_info(file)?.EndOfFile)
            .map_err(|_| io::ErrorKind::InvalidData)?,
        modified: basic.LastWriteTime,
        changed,
    })
}

/// One entry of a copy that stays, or an archive.
#[derive(Debug)]
pub(super) struct Stood {
    /// Its names, the root first.
    pub(super) names: Vec<Vec<u8>>,
    pub(super) seen: Seen,
}

#[derive(Debug)]
pub(super) enum Seen {
    /// `Err` says why it could not be looked at when it was to be noted.
    File(Result<Sight, String>),
    Folder {
        /// As for a file.
        same: Result<Same, String>,
        /// The names in it, sorted.
        listing: Vec<Vec<u8>>,
    },
}

/// What keeps an archive or a copy as it is, until dropped.
#[derive(Debug)]
pub(super) struct Hold<H> {
    /// What was opened as the platform opens items: it keeps the folders above where they are.
    pub(super) around: Vec<H>,
    /// Each file and folder, in the order they were given.
    pub(super) open: Vec<File>,
}

impl<H: AsRef<Held>> Hold<H> {
    /// Holds what is at `entries`, each with whether it is a folder, the top one of each copy
    /// first and each folder before what it holds. No link is followed on the way. The error
    /// names the entry it is about.
    pub(super) fn of<'a, P: Platform<Held = H>>(
        platform: &P,
        entries: impl IntoIterator<Item = (&'a [Vec<u8>], bool)>,
    ) -> Result<Self, (&'a [Vec<u8>], Altered)> {
        let _quiet = QuietErrors::new();
        let mut hold = Self {
            around: Vec::new(),
            open: Vec::new(),
        };
        // Where in `open` each folder is.
        let mut folders: HashMap<&[Vec<u8>], usize> = HashMap::new();
        for (names, folder) in entries {
            let parent = names
                .split_last()
                .and_then(|(name, above)| Some((*folders.get(above)?, name)));
            let opened = match parent {
                Some((at, name)) => entry_in(&hold.open[at], name, folder),
                None => {
                    let path: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
                    let reached = platform.open(&path).map_err(Altered::from);
                    reached.and_then(|reached| {
                        let held = reached.as_ref();
                        let file = grip(held.item(), held.away, folder)?;
                        hold.around.push(reached);
                        Ok(file)
                    })
                }
            };
            let file = opened.map_err(|why| (names, why))?;
            if folder {
                folders.insert(names, hold.open.len());
            }
            hold.open.push(file);
        }
        Ok(hold)
    }
}

/// Another handle on a held folder: the first listing of a handle settles what all the later
/// ones can give.
fn anew(folder: &File) -> Result<File, Failure> {
    regrip(folder, Grip::LISTING)
}

/// The names in a held folder, sorted.
fn listing(folder: &File) -> Result<Vec<Vec<u8>>, Altered> {
    let mut names = Vec::new();
    let mut buffer = vec![0u64; BUFFER_WORDS];
    _ = list(&anew(folder)?, &mut buffer, &mut |entry| {
        names.push(entry.name.as_encoded_bytes().to_vec());
        Ok(ControlFlow::Continue(()))
    })?;
    names.sort_unstable();
    Ok(names)
}

/// Whether what is held is as it was noted.
pub(super) fn unchanged(seen: &Seen, held: &File) -> Result<(), Altered> {
    let unread = |why: &String| Altered::Unreadable(why.clone());
    match seen {
        Seen::File(then) => {
            let then = then.as_ref().map_err(unread)?;
            let now = sight_of(held)?;
            if then.changed.is_none() || now.changed.is_none() {
                return Err(Altered::Untellable);
            }
            (now == *then).then_some(()).ok_or(Altered::Changed)
        }
        Seen::Folder {
            same: then,
            listing: listed,
        } => {
            let then = then.as_ref().map_err(unread)?;
            let same = Same::of(held)? == *then && listing(held)? == *listed;
            same.then_some(()).ok_or(Altered::Changed)
        }
    }
}

#[derive(Debug)]
pub(super) enum Standing {
    /// Nothing is needed to stand for it.
    Plain,
    Archive {
        file: Stood,
        /// Over what is in it, `None` if the check of the folder then failed.
        holds: Option<Sum>,
    },
    /// Every entry of the copies that stayed.
    Copy(Vec<Stood>),
}

/// What stands for each item an operation moved.
#[derive(Debug, Default)]
pub(super) struct Kept {
    /// By the names of the item.
    pub(super) items: HashMap<Vec<Vec<u8>>, Standing>,
    /// The copies that were found, right before each item went, of what it takes from groups that
    /// it is no member of itself. By the names of the item too.
    pub(super) looked: HashMap<Vec<Vec<u8>>, Vec<Arc<Looked>>>,
    /// Of the sums in `looked`.
    pub(super) hasher: RandomState,
}

/// Why an item stays, and the entry it is about.
type Refusal = (Unkept, Option<Vec<Vec<u8>>>);

impl Kept {
    /// Holds what stands for the item, and looks that it is as it was.
    fn check<P: Platform>(
        &self,
        item: &InBin<P::Receipt>,
        platform: &P,
        progress: &Progress,
    ) -> Result<Vec<Hold<P::Held>>, Refusal>
    where
        P::Held: AsRef<Held>,
    {
        let zip = matches!(item.action(), Action::Zip { .. });
        let mut holding = Vec::new();
        // One archive can stand for any number of copies.
        let mut archives: HashSet<&Names> = HashSet::new();
        match self.items.get(item.path()) {
            Some(Standing::Plain) if !zip => {}
            Some(Standing::Archive {
                file,
                holds: Some(_),
            }) if zip => holding.push(held_archive(platform, file, progress)?),
            Some(Standing::Copy(stood)) if !zip => {
                let copy = |path, why| Unkept::Copy { path, why };
                holding.push(held_as_it_was(platform, stood, copy, progress)?);
            }
            _ => return Err((Unkept::Unknown, None)),
        }
        // Last, and so right before the item goes.
        for then in self.looked.get(item.path()).into_iter().flatten() {
            if let Some(folder) = &then.archived {
                let Some(Standing::Archive { file, .. }) = self.items.get(&**folder) else {
                    return Err((Unkept::Unknown, None));
                };
                if archives.insert(folder) {
                    holding.push(held_archive(platform, file, progress)?);
                }
                continue;
            }
            let now = look(platform, &then.names, &self.hasher, progress, |_, _| true);
            let same = now.and_then(|now| now.same(then).then_some(()).ok_or(Altered::Changed));
            match same {
                // What asked for this then tells it as cancelled.
                _ if progress.is_cancelled() => break,
                Ok(()) => {}
                Err(why) => {
                    let path = shown(&then.names);
                    return Err((Unkept::Copy { path, why }, Some(then.names.clone())));
                }
            }
        }
        Ok(holding)
    }

    /// What the archive of the item holds, if it has one.
    fn in_archive(&self, item: &[Vec<u8>]) -> Option<Sum> {
        match self.items.get(item)? {
            Standing::Archive { holds, .. } => *holds,
            Standing::Plain | Standing::Copy(_) => None,
        }
    }
}

fn held_archive<P: Platform>(
    platform: &P,
    stood: &Stood,
    progress: &Progress,
) -> Result<Hold<P::Held>, Refusal>
where
    P::Held: AsRef<Held>,
{
    let archive = |path, why| Unkept::Archive { path, why };
    held_as_it_was(platform, std::slice::from_ref(stood), archive, progress)
}

/// Holds the entries, if they are as they were noted. Once cancelled it goes no further, and what
/// asked for this then tells it as cancelled.
fn held_as_it_was<P: Platform>(
    platform: &P,
    stood: &[Stood],
    unkept: fn(PathBuf, Altered) -> Unkept,
    progress: &Progress,
) -> Result<Hold<P::Held>, Refusal>
where
    P::Held: AsRef<Held>,
{
    let refusal = |names: &[Vec<u8>], why| (unkept(shown(names), why), Some(names.to_vec()));
    let go_on = |_: &_| !progress.is_cancelled();
    let entries = stood.iter().take_while(go_on).map(|stood| {
        let folder = matches!(stood.seen, Seen::Folder { .. });
        (stood.names.as_slice(), folder)
    });
    let hold = Hold::of(platform, entries).map_err(|(names, why)| refusal(names, why))?;
    for (stood, held) in stood.iter().take_while(go_on).zip(&hold.open) {
        unchanged(&stood.seen, held).map_err(|why| refusal(&stood.names, why))?;
    }
    Ok(hold)
}

/// The path as it is shown to people.
pub(super) fn shown(names: &[Vec<u8>]) -> PathBuf {
    plain(&disk_path(names))
}

/// A path without what only the system reads at its start.
pub(super) fn plain(path: &Path) -> PathBuf {
    let text = path.as_os_str().as_encoded_bytes();
    match text.strip_prefix(br"\\?\UNC\") {
        Some(share) => PathBuf::from(os_name(&[br"\\", share].concat())),
        None => match text.strip_prefix(br"\\?\") {
            Some(plain) => PathBuf::from(os_name(plain)),
            None => path.to_owned(),
        },
    }
}

/// What an operation did, with what stands for what it moved: the two go together, so that
/// nothing is deleted for good on the word of another operation.
#[derive(Debug)]
pub struct Operated<R> {
    pub(super) outcome: Outcome<R>,
    pub(super) kept: Kept,
    pub(super) origin: Origin,
    /// For a second review of what was set aside.
    pub(super) noted: Noted,
}

impl<R> Operated<R> {
    pub fn outcome(&self) -> &Outcome<R> {
        &self.outcome
    }

    /// The archive made of the folder with these names, the root first, whether or not the
    /// folder was moved.
    ///
    /// If it was not, the folder can only be zipped again once this one is gone, as another is
    /// given no other name. After a new scan both can be chosen in one plan, this one for the Bin,
    /// which goes first.
    pub fn archive<N: AsRef<[u8]>>(&self, item: &[N]) -> Option<PathBuf> {
        let names: Vec<Vec<u8>> = item.iter().map(|name| name.as_ref().to_vec()).collect();
        match self.kept.items.get(&names)? {
            Standing::Archive { file, .. } => Some(shown(&file.names)),
            Standing::Plain | Standing::Copy(_) => None,
        }
    }
}

/// What became of the items of the Bin.
#[derive(Debug)]
pub struct Released<R> {
    /// One for each item that was in the Bin, in the same order.
    pub results: Vec<Freeing>,
    /// Disk space freed, estimated from the scan.
    pub freed: u64,
    /// [`Stop::Ledger`] also if all was done and only the end of the log may be missing. After a
    /// cancellation that is not told.
    pub stopped: Option<Stop>,
    /// What kept an item in the Bin by not being as the operation left it.
    pub rescan: Vec<Vec<Vec<u8>>>,
    /// The items that are [`Status::Partial`](unhoard_actions::Status::Partial) because something
    /// in them got a stream or a reparse point while they were deleted, which their archive does
    /// not have: where each was, and what has it. That is still in the Bin, and what had gone by
    /// then is in the archive.
    pub lacking: Vec<(Vec<Vec<u8>>, String)>,
    /// The operation with what is still in the Bin, to try again with a new consent. Of its
    /// [`outcome`](Operated::outcome) `bin` and `in_bin` tell what is there now, where an item
    /// deleted in part counts with all its space; all the rest is as the operation left it,
    /// `results` with what was in the Bin then.
    pub left: Operated<R>,
}

/// Why an item stays in the Bin. It is the error of
/// [`Skip::Refused`](unhoard_actions::Skip::Refused).
#[derive(Debug)]
pub enum Unkept {
    /// What is kept says nothing of this item.
    Unknown,
    /// The archive of the folder.
    Archive { path: PathBuf, why: Altered },
    /// A file of the copy of the duplicate.
    Copy { path: PathBuf, why: Altered },
}

/// How what was to stand for an item fails to.
#[derive(Clone, Debug)]
pub enum Altered {
    Missing,
    /// Written to, or another file is there.
    Changed,
    InUse,
    /// The disk keeps no time of the last change, so nobody can tell whether it is as it was.
    Untellable,
    /// Whether it is as it was cannot be told.
    Unreadable(String),
}

impl From<Failure> for Altered {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Missing => Self::Missing,
            Failure::InUse => Self::InUse,
            Failure::Denied => Self::Unreadable("access is denied".to_owned()),
            Failure::Other(why) => Self::Unreadable(why),
        }
    }
}

impl From<io::Error> for Altered {
    fn from(error: io::Error) -> Self {
        let shared = [ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION];
        let code = error.raw_os_error().map(|code| code as u32);
        match error.kind() {
            _ if code.is_some_and(|code| shared.contains(&code)) => Self::InUse,
            io::ErrorKind::ResourceBusy => Self::InUse,
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::InvalidData => Self::Changed,
            _ => Self::Unreadable(error.to_string()),
        }
    }
}

impl fmt::Display for Unkept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (what, path, why) = match self {
            Self::Unknown => return f.write_str("nothing is known to stand for it"),
            Self::Archive { path, why } => ("the archive", path, why),
            Self::Copy { path, why } => ("the copy that stayed", path, why),
        };
        write!(f, "{what} {} {why}", path.display())
    }
}

/// Said of what it is about.
impl fmt::Display for Altered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("is missing"),
            Self::Changed => f.write_str("is not as it was"),
            Self::InUse => f.write_str("is in use"),
            Self::Untellable => f.write_str(
                "is on a disk that keeps no time of the last change, so it cannot be told",
            ),
            Self::Unreadable(why) => write!(f, "cannot be checked: {why}"),
        }
    }
}

impl Error for Unkept {}

/// Deletes for good what an operation has just put in the Bin, as [`free_now`] does, and only
/// while what stands for each item is as it was. It is held and looked at for each item,
/// right before it, until the item is gone. What is refused stays in the Bin.
///
/// If the log cannot be written, or `platform` is not of the same volume and folder as the one
/// the operation was made with, nothing is deleted, which [`Released::stopped`] tells.
pub(crate) fn free_with<P: OnDisk>(
    operated: Operated<P::Receipt>,
    consent: Irrevocable,
    platform: &P,
    folder: io::Result<PathBuf>,
    progress: &Progress,
) -> Released<P::Receipt>
where
    P::Held: AsRef<Held>,
{
    let Operated {
        mut outcome,
        kept,
        origin,
        noted,
    } = operated;
    let bin = outcome.bin;
    // An error would take `operated` with it, and what is in the Bin could not be freed any
    // more.
    let folder = match origin == platform.origin() {
        true => folder,
        false => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "what is in the Bin was put there from another disk or folder",
        )),
    };
    let opened = folder.and_then(|folder| open_journal(&folder, |_| Ok(())));
    let mut holding = Vec::new();
    let mut rescan = Vec::new();
    let mut lacking = Vec::new();
    // The item at hand.
    let mut path = Vec::new();
    let checked = Unchanged::new(platform, &kept.hasher);
    let mut check = |item: &InBin<P::Receipt>| {
        // What was held for the last item is let go.
        holding.clear();
        lacking.extend(checked.lacking().map(|why| (mem::take(&mut path), why)));
        path = item.path().to_vec();
        checked.expect(kept.in_archive(item.path()));
        match kept.check(item, platform, progress) {
            Ok(hold) => {
                holding = hold;
                Ok(())
            }
            Err((why, entry)) => {
                rescan.extend(entry);
                Err(why.into())
            }
        }
    };
    let free =
        |ledger: &mut dyn Ledger| free_now(bin, consent, &checked, &mut check, ledger, progress);
    let freed = match opened {
        Ok((_held, mut journal)) => {
            let mut freed = free(&mut journal);
            let statuses = freed.results.iter().map(|freeing| &freeing.status);
            tell_of_the_log(&mut freed.stopped, journal.finish(), statuses);
            freed
        }
        Err(error) => free(&mut Unwritten(Some(error))),
    };
    lacking.extend(checked.lacking().map(|why| (path, why)));
    outcome.bin = freed.bin;
    let items = outcome.bin.items().iter().map(InBin::space);
    let shared = outcome.bin.shared().iter().map(|shared| shared.allocated);
    outcome.in_bin = items.chain(shared).fold(0, u64::saturating_add);
    Released {
        results: freed.results,
        freed: freed.freed,
        stopped: freed.stopped,
        rescan,
        lacking,
        left: Operated {
            outcome,
            kept,
            origin,
            noted,
        },
    }
}

/// Has a log that may lack its last lines after a loss of power told, unless something else
/// stopped the run: of one that was cancelled this is told nowhere. `statuses` are those of its
/// items.
pub(super) fn tell_of_the_log<'s>(
    stopped: &mut Option<Stop>,
    finished: io::Result<()>,
    statuses: impl IntoIterator<Item = &'s Status>,
) {
    let (None, Err(error)) = (&stopped, finished) else {
        return;
    };
    let begun = |status: &Status| !matches!(status, Status::NotReached);
    *stopped = Some(Stop::Ledger {
        error,
        unrecorded: statuses.into_iter().any(begun),
    });
}

/// The log in `folder`, a folder of the program's own, which is held with it. `accept` is asked
/// about the path of the log before anything is made, and again about where the folder that is
/// held turns out to be. The log is opened by the name of its volume: a letter can be given to
/// another one meanwhile.
pub(super) fn open_journal<A>(
    folder: &Path,
    accept: A,
) -> io::Result<(impl Sized + use<A>, Journal)>
where
    A: Fn(&Path) -> io::Result<()>,
{
    // Told without following anything that can lead to a server, which whatever asks about a
    // path would.
    let found = find_private(folder)?;
    check_log(&found)?;
    accept(&found.join(LOG_NAME))?;
    let (held, by_volume) = hold_private(folder)?;
    hooks::reached(Step::LogFolderHeld);
    accept(&by_volume.join(LOG_NAME))?;
    check_log(&by_volume)?;
    let journal = Journal::open_exact(&by_volume.join(LOG_NAME), JOURNAL_LIMIT)?;
    Ok((held, journal))
}

/// [`check_own`], of each file of the journal in `folder`.
fn check_log(folder: &Path) -> io::Result<()> {
    check_own(&folder.join(LOG_NAME))?;
    check_own(&folder.join(format!("{LOG_NAME}.lock")))
}

/// Refuses what has the name of a file of the journal and is something else, or another file
/// too: the journal would write to that, or lock it.
fn check_own(path: &Path) -> io::Result<()> {
    let found = options(SHARE_ALL, FILE_FLAG_BACKUP_SEMANTICS)
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .open(path);
    let found = match found {
        Ok(found) => found,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let attributes = basic_info(&found)?.FileAttributes;
    let tag = reparse_tag(&found, attributes)?;
    if is_away(attributes, tag) || is_listed_away(path)? {
        return Err(io::Error::other(format!(
            "{} is not all on this disk, so no log is written",
            plain(path).display()
        )));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        || reparse_holds_data(attributes, tag)
        || standard_info(&found)?.NumberOfLinks != 1
    {
        return Err(io::Error::other(format!(
            "{} is not a plain file of its own, so no log is written",
            plain(path).display()
        )));
    }
    if !owned_by_user(&found)? {
        return Err(io::Error::other(format!(
            "{} belongs to another user, so no log is written",
            plain(path).display()
        )));
    }
    Ok(())
}

/// What the folder of the file says of the cloud, as a handle does not tell all of it.
fn is_listed_away(path: &Path) -> io::Result<bool> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(false);
    };
    let folder = options(SHARE_ALL, FILE_FLAG_BACKUP_SEMANTICS)
        .access_mode(FOLDER_ACCESS)
        .open(folder)?;
    match listed(&folder, name) {
        Ok(entry) => Ok(is_away(entry.attributes, entry.tag)),
        Err(Failure::Missing) => Ok(false),
        Err(why) => Err(io_error(why)),
    }
}

/// The ledger of a log that could not be opened: it says why, and so nothing is touched.
struct Unwritten(Option<io::Error>);

impl Ledger for Unwritten {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        Err(self.0.take().unwrap_or_else(|| io::ErrorKind::Other.into()))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        Ok(())
    }
}
