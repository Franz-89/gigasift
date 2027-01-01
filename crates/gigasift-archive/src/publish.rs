//! The temporary file and the final name, which is never taken from another file.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{Error, ErrorKind, io_failure};
#[cfg(windows)]
use crate::files::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use crate::platform::Platform;

const SUFFIX: &str = "gigasift-partial";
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
    /// Open since the file was made, as another one can have the name by now.
    /// `None` while the platform exchanges it, and once the file has its final name.
    file: Option<File>,
    platform: &'a dyn Platform,
}

impl<'a> Temporary<'a> {
    pub(crate) fn create(
        folder: &Path,
        name: &str,
        platform: &'a dyn Platform,
    ) -> Result<Self, Error> {
        let stem = &name[..name.floor_char_boundary(STEM_LIMIT)];
        let mut path = folder.to_owned();
        for number in 0..100 {
            path = folder.join(format!("{stem}.{number}.{SUFFIX}"));
            match make_new(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        platform,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io_failure(&path, e)),
            }
        }
        Err(ErrorKind::Exists(path).into())
    }

    pub(crate) fn file(&self) -> io::Result<&File> {
        let closed = || io::Error::other("the archive is no longer open");
        self.file.as_ref().ok_or_else(closed)
    }

    /// The archive is all written.
    pub(crate) fn written(&mut self) {
        // Kept nowhere else meanwhile: an open handle that writes can stand in the
        // way of one that keeps others from it.
        if let Some(file) = self.file.take() {
            self.file = Some(self.platform.written(&self.path, file));
        }
    }

    /// Removes the file, or returns its path if that fails.
    pub(crate) fn discard(mut self) -> Option<PathBuf> {
        self.remove()
    }

    fn remove(&mut self) -> Option<PathBuf> {
        // Closed at the end, which on Windows is when the file goes.
        let file = self.file.take()?;
        match self.platform.remove(&file, &self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Some(self.path.clone()),
            _ => None,
        }
    }

    /// Gives the file its final name, never taking it from another file.
    pub(crate) fn publish(&mut self, to: &Path) -> Result<(), Error> {
        let renamed = self
            .file()
            .and_then(|file| self.platform.rename_new(file, &self.path, to));
        renamed.map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => ErrorKind::Exists(to.to_owned()).into(),
            _ => io_failure(to, e),
        })?;
        self.file = None;
        Ok(())
    }
}

/// A new file to write, read back, rename and remove through one handle. On
/// Windows nobody else can write to it.
fn make_new(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const DELETE: u32 = 0x1_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const GENERIC_READ: u32 = 0x8000_0000;
        options
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    }
    options.open(path)
}

impl Drop for Temporary<'_> {
    /// Still has something to remove only when unwinding.
    fn drop(&mut self) {
        self.remove();
    }
}

/// Makes the new name survive a power failure where the system allows it.
pub(crate) fn sync_folder(folder: &Path) {
    #[cfg(unix)]
    let _ = File::open(folder).and_then(|folder| folder.sync_all());
    #[cfg(not(unix))]
    let _ = folder;
}
