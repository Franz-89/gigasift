//! A platform whose answers the tests choose by file name.

#![allow(dead_code, reason = "each test binary uses its own part")]

use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use gigasift_archive::{Facts, Platform};
use gigasift_core::scan::Progress;

pub const PLAIN: Facts = Facts {
    names: 1,
    link: false,
    encrypted: false,
    cloud: false,
    extra_streams: false,
    changed: 7,
};

/// What happens when the facts of a given name are asked for.
pub enum Answer<'a> {
    Facts(Facts),
    Fail(io::ErrorKind),
    Cancel(&'a Progress),
    /// Deletes the path, then gives these facts.
    Remove(PathBuf, Facts),
}

#[derive(Default)]
pub struct Fake<'a> {
    pub answers: HashMap<String, Answer<'a>>,
    pub offset: i32,
    /// Unlimited if absent.
    pub free: Option<u64>,
}

impl<'a> Fake<'a> {
    pub fn new(name: &str, answer: Answer<'a>) -> Self {
        Self {
            answers: HashMap::from([(name.to_owned(), answer)]),
            ..Self::default()
        }
    }
}

impl Platform for Fake<'_> {
    fn facts(&self, path: &Path, _: &Metadata) -> io::Result<Facts> {
        let name = path.file_name().and_then(|name| name.to_str());
        match name.and_then(|name| self.answers.get(name)) {
            Some(Answer::Facts(facts)) => return Ok(*facts),
            Some(Answer::Fail(kind)) => return Err((*kind).into()),
            Some(Answer::Cancel(progress)) => progress.cancel(),
            Some(Answer::Remove(path, facts)) => {
                if path.is_dir() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
                return Ok(*facts);
            }
            None => {}
        }
        Ok(PLAIN)
    }

    fn free_space(&self, _: &Path) -> io::Result<u64> {
        Ok(self.free.unwrap_or(u64::MAX))
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        check_leads(from, file)?;
        fs::hard_link(from, to)?;
        fs::remove_file(from)
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        check_leads(path, file)?;
        fs::remove_file(path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        number(&file.metadata().ok()?)
    }

    fn utc_offset(&self, _: i64) -> i32 {
        self.offset
    }
}

/// Device and inode, which `std` does not tell on Windows.
fn place(metadata: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// `std` tells no number of a file on Windows.
fn number(metadata: &Metadata) -> Option<u64> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::MetadataExt::ino(metadata));
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// Fails if another file has the name by now, where that can be told.
fn check_leads(path: &Path, file: &File) -> io::Result<()> {
    if place(&fs::symlink_metadata(path)?) == place(&file.metadata()?) {
        Ok(())
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
}
