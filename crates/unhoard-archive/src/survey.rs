//! Lists a folder and finds out whether all of it can be archived.
//!
//! No link is followed and no file is opened. Depth is unbounded, so the walk
//! keeps its own stack.

use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use unhoard_core::scan::Progress;

use crate::error::{Error, ErrorKind, entry_failure, io_failure};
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
    // Drops trailing separators, which would make a link be followed.
    let folder: PathBuf = folder.components().collect();
    let name = folder_name(&folder)?;
    let metadata = fs::symlink_metadata(&folder).map_err(|e| io_failure(&folder, e))?;
    let facts = platform
        .facts(&folder, &metadata)
        .map_err(|e| entry_failure(&folder, e))?;
    if !metadata.is_dir() && !metadata.is_symlink() && !facts.link {
        return Err(io_failure(&folder, io::ErrorKind::NotADirectory.into()));
    }

    let mut walk = Walk {
        folder: &folder,
        platform,
        progress,
        entries: Vec::new(),
        refusals: Refusals::default(),
        pending: Vec::new(),
        files: 0,
        bytes: 0,
    };
    walk.add(
        &folder,
        &metadata,
        &facts,
        names::check(&name).map(|name| format!("{name}/")),
    )?;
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
    entries: Vec<Entry>,
    refusals: Refusals,
    /// Archive names of the folders still to be listed.
    pending: Vec<String>,
    files: u64,
    bytes: u64,
}

impl Walk<'_> {
    fn list(&mut self, directory: &str) -> Result<(), Error> {
        let relative = directory.split_once('/').map_or("", |(_, below)| below);
        let path = below(self.folder, relative);
        let mut children = read_names(&path)?;
        // So that the same folder always reports the same refusals.
        children.sort_unstable();
        let mut siblings = Siblings::default();
        for child in children {
            self.check_cancelled()?;
            let path = path.join(&child);
            let metadata = fs::symlink_metadata(&path).map_err(|e| entry_failure(&path, e))?;
            let facts = self
                .platform
                .facts(&path, &metadata)
                .map_err(|e| entry_failure(&path, e))?;
            let name = names::check(&child).and_then(|name| {
                if !siblings.insert(name) {
                    return Err(Reason::AmbiguousName);
                }
                let slash = if metadata.is_dir() { "/" } else { "" };
                Ok(format!("{directory}{name}{slash}"))
            });
            self.add(&path, &metadata, &facts, name)?;
        }
        Ok(())
    }

    /// Records one entry, or why it is refused.
    fn add(
        &mut self,
        path: &Path,
        metadata: &Metadata,
        facts: &Facts,
        name: Result<String, Reason>,
    ) -> Result<(), Error> {
        self.check_cancelled()?;
        self.progress.add_items(1);
        let name = match refusal(metadata, facts).map_or(name, Err) {
            Ok(name) => name,
            Err(reason) => {
                self.refusals.add(path, reason);
                return Ok(());
            }
        };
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

    fn check_cancelled(&self) -> Result<(), Error> {
        if self.progress.is_cancelled() {
            Err(ErrorKind::Cancelled.into())
        } else {
            Ok(())
        }
    }

    fn finish(mut self) -> Result<Survey, Error> {
        self.check_cancelled()?;
        if self.refusals.total() > 0 {
            return Err(ErrorKind::Refused(self.refusals).into());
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

/// What the entry itself, apart from its name, forbids.
fn refusal(metadata: &Metadata, facts: &Facts) -> Option<Reason> {
    let kind = metadata.file_type();
    if facts.cloud {
        Some(Reason::Cloud)
    } else if kind.is_symlink() || facts.link {
        Some(Reason::Link)
    } else if !kind.is_dir() && !kind.is_file() {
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
}

fn read_names(directory: &Path) -> Result<Vec<OsString>, Error> {
    let failure = |e| entry_failure(directory, e);
    fs::read_dir(directory)
        .map_err(failure)?
        .map(|entry| entry.map(|entry| entry.file_name()).map_err(failure))
        .collect()
}
