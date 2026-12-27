//! The temporary file and the final name, which is never taken from another file.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::create::Hooks;
use crate::error::{Error, ErrorKind, io_failure};
use crate::platform::Platform;

const SUFFIX: &str = "unhoard-partial";
/// Keeps the temporary name within what file systems accept.
const STEM_LIMIT: usize = 200;

pub(crate) fn check_free(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(ErrorKind::Exists(path.to_owned()).into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_failure(path, e)),
    }
}

/// The archive while it is being written, removed unless it gets its final name.
pub(crate) struct Temporary<'a> {
    path: PathBuf,
    hooks: &'a dyn Hooks,
    armed: bool,
}

impl<'a> Temporary<'a> {
    pub(crate) fn create(
        folder: &Path,
        name: &str,
        hooks: &'a dyn Hooks,
    ) -> Result<(Self, File), Error> {
        let stem = &name[..name.floor_char_boundary(STEM_LIMIT)];
        let mut path = folder.to_owned();
        for number in 0..100 {
            path = folder.join(format!("{stem}.{number}.{SUFFIX}"));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    let temporary = Self {
                        path,
                        hooks,
                        armed: true,
                    };
                    return Ok((temporary, file));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io_failure(&path, e)),
            }
        }
        Err(ErrorKind::Exists(path).into())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the file, or returns its path if that fails.
    pub(crate) fn discard(mut self) -> Option<PathBuf> {
        self.armed = false;
        self.remove()
    }

    fn remove(&self) -> Option<PathBuf> {
        match self.hooks.remove(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Some(self.path.clone()),
            _ => None,
        }
    }

    /// Gives the file its final name, never taking it from another file.
    pub(crate) fn publish(&mut self, to: &Path, platform: &dyn Platform) -> Result<(), Error> {
        platform
            .rename_new(&self.path, to)
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => ErrorKind::Exists(to.to_owned()).into(),
                _ => io_failure(to, e),
            })?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for Temporary<'_> {
    /// Only reached armed when unwinding.
    fn drop(&mut self) {
        if self.armed {
            self.remove();
        }
    }
}

/// Makes the new name survive a power failure where the system allows it.
pub(crate) fn sync_folder(folder: &Path) {
    #[cfg(unix)]
    let _ = File::open(folder).and_then(|folder| folder.sync_all());
    #[cfg(not(unix))]
    let _ = folder;
}
