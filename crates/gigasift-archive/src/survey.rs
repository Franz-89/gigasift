//! Lists a folder and finds out whether all of it can be archived.
//!
//! No link is followed and no file is opened. Depth is unbounded, so the walk
//! keeps its own stack.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use gigasift_core::scan::Progress;

use crate::error::{Error, ErrorKind, check_cancelled, entry_failure, io_failure};
use crate::estimate::{Estimate, estimate};
use crate::names::{self, Siblings};
use crate::platform::{Facts, Platform};
use crate::refusal::{Reason, Refusals};

/// One file or folder. There can be millions, so only the archive name is kept
/// and the paths are derived from it.
#[derive(Debug)]
pub struct Entry {
    name: Box<str>,
    size: u64,
    modified: SystemTime,
    changed: i64,
}

impl Entry {
    /// `<folder>/a/b`, with a trailing `/` for folders.
    pub fn archive_name(&self) -> &str {
        &self.name
    }

    /// The path below the chosen folder, `/` separated; empty for the folder itself.
    pub fn relative_path(&self) -> &str {
        let below = self.name.split_once('/').map_or("", |(_, below)| below);
        below.strip_suffix('/').unwrap_or(below)
    }

    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }

    /// Zero for folders.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn modified(&self) -> SystemTime {
        self.modified
    }

    /// The stamp [`Facts::changed`] had.
    pub fn changed(&self) -> i64 {
        self.changed
    }
}

/// Everything inside a folder that can be archived as a whole.
#[derive(Debug)]
pub struct Survey {
    folder: PathBuf,
    entries: Vec<Entry>,
    files: u64,
    bytes: u64,
}

impl Survey {
    /// The chosen folder.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// In archive name order, so parents come before their contents. The first
    /// one is the chosen folder.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn path(&self, entry: &Entry) -> PathBuf {
        below(&self.folder, entry.relative_path())
    }

    pub fn files(&self) -> u64 {
        self.files
    }

    /// The chosen folder included.
    pub fn directories(&self) -> u64 {
        self.entries.len() as u64 - self.files
    }

    /// Total size of the files.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// Lists `folder`, an absolute path, and everything in it. Fails with
/// [`ErrorKind::Refused`] if any entry cannot be archived faithfully.
pub fn survey(
    folder: &Path,
    platform: &dyn Platform,
    progress: &Progress,
) -> Result<Survey, Error> {
    walk(folder, &[], platform, progress, true)
}

/// Like [`survey`], for a second look: `progress` only serves to cancel, as its
/// items were counted the first time.
pub(crate) fn survey_uncounted(
    folder: &Path,
    platform: &dyn Platform,
    progress: &Progress,
) -> Result<Survey, Error> {
    walk(folder, &[], platform, progress, false)
}

/// Estimates the archive of `folder` as it will be once the folders in `without`,
/// absolute paths below it, are gone. They are skipped entirely: not listed,
/// counted or refused for anything inside them.
///
/// Fails if one of them is not a folder strictly below `folder`, lies inside
/// another of them, or is not found.
///
/// Only the estimate comes out. The partial survey behind it must never reach
/// [`create`](crate::create), whose archive would lack what was left out, and
/// with the originals moved away it would be lost. Survey the folder again, in
/// full, once the folders are gone.
pub fn estimate_without(
    folder: &Path,
    without: &[PathBuf],
    platform: &dyn Platform,
    progress: &Progress,
) -> Result<Estimate, Error> {
    let partial = walk(folder, without, platform, progress, true)?;
    estimate(&partial, progress)
}

fn walk(
    folder: &Path,
    without: &[PathBuf],
    platform: &dyn Platform,
    progress: &Progress,
    counted: bool,
) -> Result<Survey, Error> {
    // Drops trailing separators, which would make a link be followed.
    let folder: PathBuf = folder.components().collect();
    let name = folder_name(&folder)?;
    let left_out = left_out(&folder, without)?;
    let mut walk = Walk {
        folder: &folder,
        platform,
        progress,
        counted,
        left_out,
        entries: Vec::new(),
        refusals: Refusals::default(),
        pending: Vec::new(),
        files: 0,
        bytes: 0,
    };
    walk.root(&name)?;
    while let Some(directory) = walk.pending.pop() {
        walk.list(&directory)?;
    }
    walk.finish()
}

fn folder_name(folder: &Path) -> Result<OsString, Error> {
    let invalid =
        |message| io_failure(folder, io::Error::new(io::ErrorKind::InvalidInput, message));
    if !folder.is_absolute() {
        return Err(invalid("the folder path must be absolute"));
    }
    folder
        .file_name()
        .map(OsString::from)
        .ok_or_else(|| invalid("a volume root or a path ending in `..` has no name to archive"))
}

/// The folders to skip, which have to be below `folder`, none inside another.
fn left_out(folder: &Path, without: &[PathBuf]) -> Result<HashSet<PathBuf>, Error> {
    let paths: HashSet<PathBuf> = without.iter().cloned().collect();
    let strictly_below = |path: &Path| {
        path.strip_prefix(folder).is_ok_and(|below| {
            let mut parts = below.components().peekable();
            parts.peek().is_some() && parts.all(|part| matches!(part, Component::Normal(_)))
        })
    };
    for path in &paths {
        let nested = path.ancestors().skip(1).any(|above| paths.contains(above));
        if !strictly_below(path) || nested {
            return Err(not_left_out(path));
        }
    }
    Ok(paths)
}

fn not_left_out(path: &Path) -> Error {
    let message = "only separate folders below the chosen one can be left out";
    io_failure(path, io::Error::new(io::ErrorKind::InvalidInput, message))
}

/// Joined part by part: verbatim Windows paths do not accept `/`.
fn below(folder: &Path, relative: &str) -> PathBuf {
    let mut path = folder.to_owned();
    path.extend(relative.split('/').filter(|part| !part.is_empty()));
    path
}

struct Walk<'a> {
    folder: &'a Path,
    platform: &'a dyn Platform,
    progress: &'a Progress,
    counted: bool,
    /// Folders to skip that have not been met yet.
    left_out: HashSet<PathBuf>,
    entries: Vec<Entry>,
    refusals: Refusals,
    /// Archive names of the folders still to be listed.
    pending: Vec<String>,
    files: u64,
    bytes: u64,
}

impl Walk<'_> {
    /// The chosen folder, which has no directory listing to be looked up in.
    fn root(&mut self, name: &OsStr) -> Result<(), Error> {
        check_cancelled(self.progress)?;
        self.count();
        let folder = self.folder;
        // Before any lookup: Windows would drop a trailing dot or space.
        let name = match names::check(name) {
            Ok(name) => name,
            Err(reason) => {
                self.refusals.add(folder, reason);
                return Ok(());
            }
        };
        let metadata = fs::symlink_metadata(folder).map_err(|e| io_failure(folder, e))?;
        let facts = self
            .platform
            .facts(folder, &metadata)
            .map_err(|e| entry_failure(folder, e))?;
        if !metadata.is_dir() && !metadata.is_symlink() && !facts.link {
            return Err(io_failure(folder, io::ErrorKind::NotADirectory.into()));
        }
        self.add(folder, &metadata, &facts, format!("{name}/"))
    }

    fn list(&mut self, directory: &str) -> Result<(), Error> {
        let relative = directory.split_once('/').map_or("", |(_, below)| below);
        let path = below(self.folder, relative);
        let mut siblings = Siblings::default();
        for child in self.read(&path)? {
            check_cancelled(self.progress)?;
            let file_name = child.file_name();
            let path = path.join(&file_name);
            if self.left_out.remove(&path) {
                // From the listing, which opens nothing.
                let kind = child.file_type().map_err(|e| entry_failure(&path, e))?;
                if !kind.is_dir() {
                    return Err(not_left_out(&path));
                }
                continue;
            }
            self.count();
            // Before any lookup: Windows would drop a trailing dot or space.
            let name = names::check(&file_name).and_then(|name| {
                if siblings.insert(name) {
                    Ok(name)
                } else {
                    Err(Reason::AmbiguousName)
                }
            });
            let name = match name {
                Ok(name) => name,
                Err(reason) => {
                    self.refusals.add(&path, reason);
                    continue;
                }
            };
            let listed = child.metadata().map_err(|e| entry_failure(&path, e))?;
            let facts = self
                .platform
                .facts(&path, &listed)
                .map_err(|e| entry_failure(&path, e))?;
            // Opening a placeholder could download it.
            if let Some(reason) = unopenable(&listed, &facts) {
                self.refusals.add(&path, reason);
                continue;
            }
            // The listing may hold stale sizes and dates.
            let metadata = fs::symlink_metadata(&path).map_err(|e| entry_failure(&path, e))?;
            let slash = if metadata.is_dir() { "/" } else { "" };
            self.add(
                &path,
                &metadata,
                &facts,
                format!("{directory}{name}{slash}"),
            )?;
        }
        Ok(())
    }

    /// The listing of a folder, in name order so that the same folder always
    /// reports the same refusals.
    fn read(&self, directory: &Path) -> Result<Vec<DirEntry>, Error> {
        let failure = |e| entry_failure(directory, e);
        let mut children = Vec::new();
        for child in fs::read_dir(directory).map_err(failure)? {
            check_cancelled(self.progress)?;
            children.push(child.map_err(failure)?);
        }
        children.sort_by_cached_key(DirEntry::file_name);
        Ok(children)
    }

    /// Records one entry, or why it is refused.
    fn add(
        &mut self,
        path: &Path,
        metadata: &Metadata,
        facts: &Facts,
        name: String,
    ) -> Result<(), Error> {
        let reason = names::check_length(&name)
            .err()
            .or_else(|| refusal(metadata, facts));
        if let Some(reason) = reason {
            self.refusals.add(path, reason);
            return Ok(());
        }
        let modified = metadata.modified().map_err(|e| io_failure(path, e))?;
        let size = if metadata.is_dir() {
            self.pending.push(name.clone());
            0
        } else {
            self.files += 1;
            metadata.len()
        };
        self.bytes = self.bytes.saturating_add(size);
        self.entries.push(Entry {
            name: name.into_boxed_str(),
            size,
            modified,
            changed: facts.changed,
        });
        Ok(())
    }

    fn count(&self) {
        if self.counted {
            self.progress.add_items(1);
        }
    }

    fn finish(mut self) -> Result<Survey, Error> {
        check_cancelled(self.progress)?;
        if self.refusals.total() > 0 {
            return Err(ErrorKind::Refused(self.refusals).into());
        }
        if let Some(missing) = self.left_out.iter().min() {
            return Err(ErrorKind::Changed(missing.clone()).into());
        }
        self.entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(Survey {
            folder: self.folder.to_owned(),
            entries: self.entries,
            files: self.files,
            bytes: self.bytes,
        })
    }
}

/// What shows that an entry must not even be opened.
fn unopenable(metadata: &Metadata, facts: &Facts) -> Option<Reason> {
    if facts.cloud {
        Some(Reason::Cloud)
    } else if metadata.is_symlink() || facts.link {
        Some(Reason::Link)
    } else {
        None
    }
}

/// What the entry itself, apart from its name, forbids.
fn refusal(metadata: &Metadata, facts: &Facts) -> Option<Reason> {
    let kind = metadata.file_type();
    unopenable(metadata, facts).or_else(|| {
        if !kind.is_dir() && !kind.is_file() {
            Some(Reason::Special)
        } else if facts.encrypted {
            Some(Reason::Encrypted)
        } else if facts.extra_streams {
            Some(Reason::ExtraStreams)
        } else if kind.is_file() && facts.names > 1 {
            Some(Reason::SeveralNames)
        } else {
            None
        }
    })
}
