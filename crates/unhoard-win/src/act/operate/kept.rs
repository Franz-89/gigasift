//! What stands for what was moved, the archive of a folder or the copy of a duplicate: it is
//! held, so that nothing changes it, while the original is moved and while it is deleted for
//! good, and it has to be as it was.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use unhoard_actions::{
    Action, Ending, Failure, Freeing, InBin, Intent, Irrevocable, Journal, Ledger, Outcome,
    Platform, Stop, Ticket, free_now,
};
use unhoard_core::scan::Progress;
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use super::{JOURNAL_LIMIT, disk_path};
use crate::act::archive::{
    recorded_change, reparse_holds_data, reparse_tag, standard_info, volume_of_file,
};
use crate::act::item::{basic_info, is_away};
use crate::relative::SHARE_ALL;
use crate::store::hold_private;
use crate::volume::QuietErrors;
use crate::walk::{Identity, identity_of, os_name};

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

/// Fails for what is only in the cloud, a link, or not of the kind expected.
fn check_kind(path: &Path, folder: bool) -> io::Result<()> {
    // Asked first, as nothing is to be read of what is only in the cloud.
    let asking = options(SHARE_ALL, FILE_FLAG_BACKUP_SEMANTICS)
        .access_mode(FILE_READ_ATTRIBUTES)
        .open(path)?;
    let attributes = basic_info(&asking)?.FileAttributes;
    if is_away(attributes) {
        return Err(io::Error::other("it is only in the cloud"));
    }
    let tag = reparse_tag(&asking, attributes)?;
    let is_folder = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    if is_folder != folder || reparse_holds_data(attributes, tag) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "it is no longer what it was",
        ));
    }
    Ok(())
}

/// Opens a file to read, letting others only read it: until dropped it cannot be written,
/// renamed or removed. Fails while another program writes to it.
pub(super) fn hold_file(path: &Path) -> io::Result<File> {
    let _quiet = QuietErrors::new();
    check_kind(path, false)?;
    // Without the flag for folders, which would let a backup right pass over the access list.
    options(FILE_SHARE_READ, 0).read(true).open(path)
}

/// As [`hold_file`], for a folder, which cannot be renamed or removed until dropped. What is
/// in it can still change: see its listing.
fn hold_folder(path: &Path) -> io::Result<File> {
    let _quiet = QuietErrors::new();
    check_kind(path, true)?;
    options(
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        FILE_FLAG_BACKUP_SEMANTICS,
    )
    .read(true)
    .open(path)
}

/// A file as it was at one moment.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(super) struct Sight {
    identity: Option<Identity>,
    size: u64,
    created: i64,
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
        identity: identity_of(file),
        size: u64::try_from(standard_info(file)?.EndOfFile)
            .map_err(|_| io::ErrorKind::InvalidData)?,
        created: basic.CreationTime,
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
        identity: Option<Identity>,
        /// The names in it, sorted.
        listing: Vec<Vec<u8>>,
    },
}

/// What keeps an archive or a copy as it is, until dropped.
#[derive(Debug)]
pub(super) struct Hold<H> {
    /// Keeps the folders above where they are.
    pub(super) around: Option<H>,
    /// Each file and folder, in the order they were given.
    pub(super) open: Vec<File>,
}

impl<H> Hold<H> {
    /// Holds what is at `entries`, each with whether it is a folder, the top one first and
    /// each folder before what it holds. No link is followed on the way. The error names the
    /// entry it is about.
    pub(super) fn of<'a, P: Platform<Held = H>>(
        platform: &P,
        entries: impl IntoIterator<Item = (&'a [Vec<u8>], bool)>,
    ) -> Result<Self, (&'a [Vec<u8>], Altered)> {
        let mut hold = Self {
            around: None,
            open: Vec::new(),
        };
        for (names, folder) in entries {
            if hold.around.is_none() {
                let path: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
                let around = platform.open(&path).map_err(|failure| {
                    let why = match failure {
                        Failure::Missing => Altered::Missing,
                        Failure::InUse => Altered::InUse,
                        Failure::Denied => Altered::Unreadable("access is denied".to_owned()),
                        Failure::Other(why) => Altered::Unreadable(why),
                    };
                    (names, why)
                })?;
                hold.around = Some(around);
            }
            let path = disk_path(names);
            let opened = match folder {
                true => hold_folder(&path),
                false => hold_file(&path),
            };
            hold.open
                .push(opened.map_err(|error| (names, Altered::from(error)))?);
        }
        Ok(hold)
    }
}

/// The names in a folder, sorted.
fn listing(path: &Path) -> io::Result<Vec<Vec<u8>>> {
    let mut names = fs::read_dir(path)?
        .map(|entry| Ok(entry?.file_name().into_encoded_bytes()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

/// Whether what is held is as it was noted.
fn unchanged(stood: &Stood, held: &File) -> Result<(), Altered> {
    match &stood.seen {
        Seen::File(then) => {
            let then = then.as_ref();
            let then = then.map_err(|why| Altered::Unreadable(why.clone()))?;
            let now = sight_of(held)?;
            if then.changed.is_none() || now.changed.is_none() {
                return Err(Altered::Untellable);
            }
            (now == *then).then_some(()).ok_or(Altered::Changed)
        }
        Seen::Folder {
            identity,
            listing: then,
        } => {
            let same =
                *identity == identity_of(held) && listing(&disk_path(&stood.names))? == *then;
            same.then_some(()).ok_or(Altered::Changed)
        }
    }
}

#[derive(Debug)]
pub(super) enum Standing {
    /// Nothing is needed to stand for it.
    Plain,
    Archive(Stood),
    /// Every entry of the copies that stayed.
    Copy(Vec<Stood>),
}

/// What stands for each item an operation moved.
#[derive(Debug, Default)]
pub(super) struct Kept {
    /// By the names of the item.
    pub(super) items: HashMap<Vec<Vec<u8>>, Standing>,
}

/// Why an item stays, and the entry it is about.
type Refusal = (Unkept, Option<Vec<Vec<u8>>>);

impl Kept {
    /// Holds what stands for the item, and looks that it is as it was.
    fn check<P: Platform>(
        &self,
        item: &InBin<P::Receipt>,
        platform: &P,
    ) -> Result<Option<Hold<P::Held>>, Refusal> {
        let zip = matches!(item.action(), Action::Zip { .. });
        let (stood, archive) = match self.items.get(item.path()) {
            Some(Standing::Plain) if !zip => return Ok(None),
            Some(Standing::Archive(stood)) if zip => (std::slice::from_ref(stood), true),
            Some(Standing::Copy(stood)) if !zip => (stood.as_slice(), false),
            _ => return Err((Unkept::Unknown, None)),
        };
        let refusal = |names: &[Vec<u8>], why| {
            let path = shown(names);
            let unkept = match archive {
                true => Unkept::Archive { path, why },
                false => Unkept::Copy { path, why },
            };
            (unkept, Some(names.to_vec()))
        };
        let entries = stood.iter().map(|stood| {
            let folder = matches!(stood.seen, Seen::Folder { .. });
            (stood.names.as_slice(), folder)
        });
        let hold = Hold::of(platform, entries).map_err(|(names, why)| refusal(names, why))?;
        for (stood, held) in stood.iter().zip(&hold.open) {
            unchanged(stood, held).map_err(|why| refusal(&stood.names, why))?;
        }
        Ok(Some(hold))
    }
}

/// The path as it is shown to people.
pub(super) fn shown(names: &[Vec<u8>]) -> PathBuf {
    let path = disk_path(names);
    let text = path.as_os_str().as_encoded_bytes();
    match text.strip_prefix(br"\\?\UNC\") {
        Some(share) => PathBuf::from(os_name(&[br"\\", share].concat())),
        None => match text.strip_prefix(br"\\?\") {
            Some(plain) => PathBuf::from(os_name(plain)),
            None => path,
        },
    }
}

/// What an operation did, with what stands for what it moved: the two go together, so that
/// nothing is deleted for good on the word of another operation.
#[derive(Debug)]
pub struct Operated<R> {
    pub(super) outcome: Outcome<R>,
    pub(super) kept: Kept,
}

impl<R> Operated<R> {
    pub fn outcome(&self) -> &Outcome<R> {
        &self.outcome
    }

    /// The archive made of the folder with these names, the root first, whether or not the
    /// folder was moved.
    pub fn archive<N: AsRef<[u8]>>(&self, item: &[N]) -> Option<PathBuf> {
        let names: Vec<Vec<u8>> = item.iter().map(|name| name.as_ref().to_vec()).collect();
        match self.kept.items.get(&names)? {
            Standing::Archive(archive) => Some(shown(&archive.names)),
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
    pub stopped: Option<Stop>,
    /// What kept an item in the Bin by not being as the operation left it.
    pub rescan: Vec<Vec<Vec<u8>>>,
    /// The operation with what is still in the Bin, to try again with a new consent.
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
#[derive(Debug)]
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
        write!(f, "{what} {} ", path.display())?;
        match why {
            Altered::Missing => f.write_str("is missing"),
            Altered::Changed => f.write_str("is not as it was"),
            Altered::InUse => f.write_str("is in use"),
            Altered::Untellable => f.write_str(
                "is on a disk that keeps no time of the last change, so it cannot be told",
            ),
            Altered::Unreadable(why) => write!(f, "cannot be checked: {why}"),
        }
    }
}

impl Error for Unkept {}

/// Deletes for good what an operation has just put in the Bin, as [`free_now`] does, and only
/// while what stands for each item is as it was. It is held and looked at for each item,
/// right before it, until the item is gone. What is refused stays in the Bin.
///
/// If the log cannot be written nothing is deleted, which [`Released::stopped`] tells.
pub(crate) fn free_with<P: Platform>(
    operated: Operated<P::Receipt>,
    consent: Irrevocable,
    platform: &P,
    journal: &Path,
    progress: &Progress,
) -> Released<P::Receipt> {
    let Operated { mut outcome, kept } = operated;
    let bin = outcome.bin;
    // An error would take `operated` with it, and what is in the Bin could not be freed any
    // more.
    let opened = journal
        .parent()
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
        .and_then(hold_private)
        .and_then(|held| Ok((held, Journal::open(journal, JOURNAL_LIMIT)?)));
    let mut holding = None;
    let mut rescan = Vec::new();
    let mut check = |item: &InBin<P::Receipt>| {
        // What was held for the last item is let go.
        holding = None;
        match kept.check(item, platform) {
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
        |ledger: &mut dyn Ledger| free_now(bin, consent, platform, &mut check, ledger, progress);
    let freed = match opened {
        Ok((_held, mut journal)) => free(&mut journal),
        Err(error) => free(&mut Unwritten(Some(error))),
    };
    outcome.bin = freed.bin;
    Released {
        results: freed.results,
        freed: freed.freed,
        stopped: freed.stopped,
        rescan,
        left: Operated { outcome, kept },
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
