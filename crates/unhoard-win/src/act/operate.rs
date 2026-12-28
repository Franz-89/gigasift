//! Carries out a reviewed plan. [`run`] checks each item against the scan right before moving
//! it; what is added here is what only this disk can tell, the archive of a folder to be zipped
//! and another look at a duplicate and at a copy of it that stays.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::iter;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use unhoard_actions::{
    Action, Failure, Item, Journal, Ledger, Outcome, Plan, Platform, Prepared, run,
};
use unhoard_archive::{ErrorKind, Facts, Options, check_unchanged, create, estimate, survey};
use unhoard_core::record::Flags;
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Group, Mismatch, Source, Stamp, VerifyError, verify};

use crate::store::{Store, hold_private};
use crate::walk::{join, os_name, verbatim};

#[cfg(test)]
mod tests;

mod kept;

#[cfg_attr(
    not(test),
    expect(
        unused_imports,
        reason = "nothing public runs it until the Bin is there"
    )
)]
pub(crate) use kept::free_with;
pub use kept::{Altered, Kept, Unkept};
use kept::{Standing, Stood, shown, sight};

/// The log is kept around this many bytes.
const JOURNAL_LIMIT: u64 = 8 << 20;
/// How long a cancellation may take to reach a check that is going on.
const NOTICE: Duration = Duration::from_millis(20);

/// Why the check made before a move left an item where it was. It is the error of
/// [`Skip::Refused`](unhoard_actions::Skip::Refused).
#[derive(Debug)]
pub enum Withheld {
    /// A duplicate of which no other copy stays: each of them is chosen, or holds or lies in
    /// something that is.
    NoCopyStays,
    /// The duplicate could not be found to be the same as the others.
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
    /// The archive was made and stays, and so does the original.
    ArchiveStays {
        archive: PathBuf,
        why: Box<Withheld>,
    },
}

impl fmt::Display for Withheld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCopyStays => f.write_str("no other copy of it would stay"),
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

/// `%LOCALAPPDATA%\Unhoard\operations.log`, in the folder of the saved scans; `None` if Windows
/// does not say where that is.
pub fn journal_path() -> Option<PathBuf> {
    let scans = Store::for_user()?.dir;
    Some(scans.parent()?.join("operations.log"))
}

/// What an operation did, and what stands for what it moved.
#[derive(Debug)]
pub struct Operated<R> {
    pub outcome: Outcome<R>,
    pub kept: Kept,
}

/// What a plan is carried out with.
pub(crate) struct Parts<'a, P, S> {
    pub platform: &'a P,
    pub source: &'a S,
    pub archive: &'a dyn unhoard_archive::Platform,
}

/// Carries out `plan`, writing it down in the log at `journal`. Of the chosen items that are in
/// one of `kept_copies`, each is moved only if a copy that stays is still the same.
///
/// Fails, with nothing done, if the log cannot be written or lies in what the plan moves.
pub(crate) fn operate_with<P: Platform, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    journal: &Path,
    progress: &Progress,
) -> io::Result<Operated<P::Receipt>> {
    check_outside(plan, journal)?;
    let folder = journal.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let _held = hold_private(folder)?;
    let mut journal = Journal::open(journal, JOURNAL_LIMIT)?;
    Ok(carry(plan, parts, kept_copies, &mut journal, progress))
}

/// [`operate_with`], with any ledger.
fn carry<P: Platform, S: Source>(
    plan: &Plan<'_>,
    parts: &Parts<'_, P, S>,
    kept_copies: &[Group],
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> Operated<P::Receipt> {
    let copies = Copies::new(plan, kept_copies);
    let mut kept = Kept::default();
    // The files that the archive of each folder left on the disk.
    let mut left: HashMap<NodeId, Left> = HashMap::new();
    let mut before = |item: &Item| {
        let archives = Recorder {
            inner: parts.archive,
            made: Mutex::new(None),
        };
        let mut partial = None;
        let tree = plan.tree();
        let checked = catch_unwind(AssertUnwindSafe(|| match item.action {
            Action::Zip { .. } => zip(tree, item.node, parts, &archives, progress)
                .inspect_err(|why| {
                    if let Withheld::Zip(error) = why {
                        partial = error.leftover.clone();
                    }
                })
                .map(|()| None),
            _ => copies
                .check(tree, item.node, parts.source, progress)
                .map(Some),
        }))
        .unwrap_or_else(|panic| Err(Withheld::Panicked(message(&*panic))));

        let names = owned(&tree.path(item.node));
        let made = archives.made.into_inner();
        let made = made.unwrap_or_else(PoisonError::into_inner);
        // Beside the folder, as is anything left of it.
        let beside = |file: &Path| {
            let mut path = names[..names.len().saturating_sub(1)].to_vec();
            let name = file.file_name().map(|name| name.as_encoded_bytes());
            path.push(name.unwrap_or_default().to_vec());
            path
        };
        let archive = made.as_ref().map(|(file, _)| beside(file));
        let written = made.as_ref().map_or(0, |(file, _)| {
            fs::metadata(file).map_or(0, |metadata| metadata.len())
        });
        let partial = partial.as_deref().map(beside);
        let found = Left {
            written,
            files: archive.iter().chain(&partial).cloned().collect(),
        };
        left.insert(item.node, found);
        let (checked, mut standing) = match checked {
            Ok(Some(copies)) if copies.is_empty() => (Ok(()), Some(Standing::Plain)),
            Ok(Some(copies)) => (Ok(()), Some(Standing::Copy(copies))),
            other => (other.map(drop), None),
        };
        // Kept also if the original then stays.
        if let (Some((_, sight)), Some(names)) = (made, &archive) {
            let names = names.clone();
            standing = Some(Standing::Archive(Stood { names, sight }));
        }
        if let Some(standing) = standing {
            kept.items.insert(names.clone(), standing);
        }
        match checked {
            Ok(()) => Ok(Prepared { written }),
            // `run` then tells it as cancelled, whatever the check made of it.
            Err(_) if progress.is_cancelled() => Ok(Prepared { written }),
            Err(why) => Err(match archive {
                Some(archive) => Withheld::ArchiveStays {
                    archive: shown(&archive),
                    why: Box::new(why),
                },
                None => why,
            }
            .into()),
        }
    };
    let mut outcome = run(plan, parts.platform, &mut before, ledger, progress);
    tell_of(&mut outcome, plan, &left);
    Operated { outcome, kept }
}

#[derive(Default)]
struct Left {
    /// The size of the archive, zero if none was made.
    written: u64,
    /// The names of each, the root first.
    files: Vec<Vec<Vec<u8>>>,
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
fn zip<P: Platform, S>(
    tree: &Tree,
    node: NodeId,
    parts: &Parts<'_, P, S>,
    archives: &Recorder<'_>,
    progress: &Progress,
) -> Result<(), Withheld> {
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
        cancellable(progress, |progress| {
            create(&survey, &estimate, &Options::default(), archives, progress)
        })?;
        check_unchanged(&survey, archives, progress)
    });
    made.map_err(|error| match &error.kind {
        // One with a partial file left behind stays as it is, to name it.
        ErrorKind::Io { source, .. }
            if source.kind() == io::ErrorKind::Unsupported && error.leftover.is_none() =>
        {
            Withheld::Unverifiable(source.to_string())
        }
        _ => Withheld::Zip(error),
    })
}

/// The duplicates among what the plan takes, and the copy of each that stays.
struct Copies<'a> {
    groups: &'a [Group],
    /// The groups each chosen node is in.
    of: HashMap<NodeId, Vec<usize>>,
    /// For each of those groups, found once as it can have any number of members.
    keep: HashMap<usize, Option<NodeId>>,
}

impl<'a> Copies<'a> {
    fn new(plan: &Plan<'_>, groups: &'a [Group]) -> Self {
        let tree = plan.tree();
        let taken: HashSet<NodeId> = plan.items().iter().map(|item| item.node).collect();
        let mut around = HashSet::new();
        for &node in &taken {
            let mut at = node;
            while let Some(parent) = tree.parent(at) {
                if !around.insert(parent) {
                    break;
                }
                at = parent;
            }
        }
        // Whether the whole of a node is where it was once the plan is carried out.
        let stays = |node: NodeId| {
            tree.contains(node)
                && !around.contains(&node)
                && !iter::successors(Some(node), |&n| tree.parent(n)).any(|n| taken.contains(&n))
        };

        let mut of: HashMap<NodeId, Vec<usize>> = HashMap::new();
        let mut keep = HashMap::new();
        for (index, group) in groups.iter().enumerate() {
            let chosen = group.members.iter().filter(|member| taken.contains(member));
            for &member in chosen {
                of.entry(member).or_default().push(index);
                keep.entry(index).or_insert_with(|| {
                    let mut staying = group.members.iter().copied().filter(|&n| stays(n));
                    // The one suggested, if it stays.
                    let first = staying.next()?;
                    let suggested = first == group.keep || staying.any(|n| n == group.keep);
                    Some(if suggested { group.keep } else { first })
                });
            }
        }
        Self { groups, of, keep }
    }

    /// Reads a chosen duplicate and the copy of it that stays, and says what the files of that
    /// copy were then. Nothing for what is not a chosen duplicate.
    fn check<S: Source>(
        &self,
        tree: &Tree,
        node: NodeId,
        source: &S,
        progress: &Progress,
    ) -> Result<Vec<Stood>, Withheld> {
        let mut stood = Vec::new();
        for &index in self.of.get(&node).into_iter().flatten() {
            let group = &self.groups[index];
            let keep = self.keep.get(&index).copied().flatten();
            let keep = keep.ok_or(Withheld::NoCopyStays)?;
            // Only the two: `verify` goes through all the members it is given.
            let pair = Group {
                kind: group.kind,
                members: vec![keep, node],
                keep,
                reason: group.reason,
                recoverable: group.recoverable,
                digest: group.digest,
            };
            let reading = Recording {
                inner: source,
                stamps: Mutex::new(HashMap::new()),
            };
            let checked = cancellable(progress, |progress| {
                verify(tree, &reading, &pair, keep, &[node], progress)
            });
            let checked = checked.map_err(|error| match error {
                VerifyError::Keep(why) => Withheld::Kept(why),
                other => Withheld::Group(other),
            })?;
            for copy in checked {
                copy.outcome.map_err(Withheld::Copy)?;
            }
            let stamps = reading.stamps.into_inner();
            let stamps = stamps.unwrap_or_else(PoisonError::into_inner);
            note(tree, keep, &stamps, &mut stood)?;
        }
        Ok(stood)
    }
}

/// Adds every file of the copy at `keep`, which must still be as `stamps` say it was read.
fn note(
    tree: &Tree,
    keep: NodeId,
    stamps: &HashMap<NodeId, Stamp>,
    stood: &mut Vec<Stood>,
) -> Result<(), Withheld> {
    let mut to_visit = vec![keep];
    while let Some(node) = to_visit.pop() {
        if tree.flags(node).contains(Flags::DIRECTORY) {
            to_visit.extend(tree.children(node));
            continue;
        }
        let names = owned(&tree.path(node));
        let sight = sight(&disk_path(&names)).map_err(|why| Withheld::Kept(Mismatch::Io(why)))?;
        let read = stamps.get(&node);
        if read.is_none_or(|read| {
            (read.size, read.modified, read.changed) != (sight.size, sight.modified, sight.changed)
        }) {
            return Err(Withheld::Kept(Mismatch::Changed));
        }
        stood.push(Stood {
            names,
            sight: Ok(sight),
        });
    }
    Ok(())
}

/// The source of the duplicates, noting the last stamp it gave of each file.
struct Recording<'a, S> {
    inner: &'a S,
    stamps: Mutex<HashMap<NodeId, Stamp>>,
}

struct Noted<F> {
    node: NodeId,
    file: F,
}

impl<F: Read> Read for Noted<F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl<F: Seek> Seek for Noted<F> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

impl<S: Source> Source for Recording<'_, S> {
    type File = Noted<S::File>;

    fn open(&self, node: NodeId) -> io::Result<Self::File> {
        let file = self.inner.open(node)?;
        Ok(Noted { node, file })
    }

    fn stamp(&self, noted: &Self::File) -> io::Result<Stamp> {
        let stamp = self.inner.stamp(&noted.file)?;
        let mut stamps = self.stamps.lock().unwrap_or_else(PoisonError::into_inner);
        stamps.insert(noted.node, stamp);
        Ok(stamp)
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.inner.list(node)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        self.inner.has_extra_data(node)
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

/// Notes the name an archive is given, whatever happens next.
struct Recorder<'a> {
    inner: &'a dyn unhoard_archive::Platform,
    /// The archive, and what it was when it got its name.
    made: Mutex<Option<(PathBuf, Result<kept::Sight, String>)>>,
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

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename_new(from, to)?;
        let seen = sight(to).map_err(|error| error.to_string());
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        *made = Some((to.to_owned(), seen));
        Ok(())
    }
}

fn message(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
    text.or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "it stopped without saying why".to_owned())
}

/// Refuses a log that is inside something the plan takes away.
fn check_outside(plan: &Plan<'_>, journal: &Path) -> io::Result<()> {
    let tree = plan.tree();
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
    let taken: HashSet<Vec<String>> = plan
        .items()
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
